//! ACP（Agent Client Protocol）的 **JSON-RPC 帧循环**（阶段 0 骨架，不接任何真实 agent）。
//!
//! 设计文档：`docs/32-ACP协议接入与终端下线设计.md` §2 / §5.1 / §7 阶段 0。
//!
//! ## 为什么手写而不是引 `agent-client-protocol` crate
//!
//! 1. 项目在 MCP 上已定「手写 JSON-RPC 不引 SDK」，保持一致；ACP 协议本身很小。
//! 2. SDK 的传输层会自己起子进程，绕开 `crate::spawn::tok_cmd`（Windows 闪窗铁律，
//!    有 `every_spawn_goes_through_this_module` 测试钉着）。本模块只做「给一对字节流，
//!    在上面跑协议」，进程由上层用 `spawn::tok_cmd` 起了之后把 stdio 交进来。
//! 3. Cargo.lock 里没有 ACP crate，引它要下新依赖，破坏离线构建。
//!
//! ## 这个模块解决的核心问题（§2.4）
//!
//! stdio 是**一条**连接，但同时跑两个方向：我们发给 agent 的请求，和 agent 发回来的
//! 通知 / 反向请求（最典型是 `session/request_permission`）。如果「发完 prompt 就同步
//! 等响应」，agent 中途的权限反问就没人理，双方死锁。
//!
//! 所以读写**必须分两个 task**：
//! - writer：只从 mpsc 取帧写 stdin；
//! - reader：一直读 stdout，按 `id` 分派 —— 反向请求就地应答、通知转事件流、
//!   匹配到 pending 的响应唤醒等待方。
//!
//! 本模块把这对 task 封装成 [`AcpConnection`]，上层只需 `request` / `notify` / `prompt`。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

use crate::json;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

/// ACP 主协议版本（initialize 时协商；agent 回的版本不兼容由上层判）。
const PROTOCOL_VERSION: u32 = 1;

/// 权限决策点（§5.5）：判据是「发起方有没有人看着」，而不是路由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionPolicy {
    /// 无人值守：自动批准全部。安全边界由 API Key 身份 + 工作区快照 + 审计兜底。
    AutoApprove,
    /// 人工会话：把 request_permission 挂起等前端问答；`cancel` 时统一回 cancelled。
    ///
    /// ⚠️ 阶段 0 还没有前端问答通道，这个策略下权限请求会一直 pending，
    ///    直到 [`AcpConnection::cancel`] 把它们全部答成 `cancelled`（协议要求）。
    AskUser,
}

/// 一步工具调用的状态（对应 ACP 的 `tool_call` / `tool_call_update.status`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolStatus {
    Pending,
    InProgress,
    Completed,
    Failed,
    Cancelled,
}

impl ToolStatus {
    fn parse(s: &str) -> Self {
        match s {
            "in_progress" => Self::InProgress,
            "completed" | "ok" => Self::Completed,
            "failed" | "error" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => Self::Pending,
        }
    }
}

/// 一轮 turn 的停止原因（§2.2）。
///
/// ⚠️ `Unknown` 不能省：早期 `_ => EndTurn` 会把 agent 新加的（或拼错的）停止原因
/// 当成"正常结束"，于是底层明明异常、界面却报 ok（2026-11-21 质疑）。宁可如实
/// 显示未知原因，也不误报成功。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
    EndTurn,
    MaxTokens,
    MaxTurnRequests,
    Refusal,
    Cancelled,
    /// agent 回了协议没定义的值 —— 原文留着给人看。
    Unknown(String),
}

impl StopReason {
    fn parse(s: &str) -> Self {
        match s {
            "end_turn" => Self::EndTurn,
            "max_tokens" => Self::MaxTokens,
            "max_turn_requests" => Self::MaxTurnRequests,
            "refusal" => Self::Refusal,
            "cancelled" => Self::Cancelled,
            other => Self::Unknown(other.to_owned()),
        }
    }
}

/// ACP `mcpServers` 里的一条 stdio server（`McpServerStdio`，协议 v1）。
///
/// ⚠️ `env` 是 **数组** `[{name, value}]`，不是 object map —— 这是 ACP 与各家
/// 配置文件（`{"env": {"KEY": "VALUE"}}`）最容易写错的一处。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AcpMcpServer {
    #[serde(rename = "type")]
    pub kind: String,
    pub name: String,
    pub command: String,
    // ⚠️ args / env 即使为空也**必须发出空数组**，不能 `skip_serializing_if`。
    // codex-acp / cursor 等 adapter 的 zod 校验把 stdio 变体的 `args` 当必填：
    // 字段缺失 ⇒ 整条 mcpServers 被 Invalid params 拒收（报的却是 url/headers/type 那套
    // 别的变体的错，极具误导性），agentd 随即 fallback 空数组 ⇒ 这轮根本没注入工具。
    // 2026-11-21 真机 frame 探针实测：带 "args":[] 通过，缺 args 复现同样的拒收错误。
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: Vec<AcpEnvVar>,
}

impl AcpMcpServer {
    /// Projecty MCP 的 stdio 注入项：`name = "projecty"`，命令走全仓唯一出口
    /// [`crate::clients::mcp_dest()`]（由调用方传进来）。
    pub fn stdio(name: &str, command: &str, env: Vec<(String, String)>) -> Self {
        Self {
            kind: "stdio".to_owned(),
            name: name.to_owned(),
            command: command.to_owned(),
            args: Vec::new(),
            env: env
                .into_iter()
                .map(|(name, value)| AcpEnvVar { name, value })
                .collect(),
        }
    }
}

/// ACP `EnvVariable`：`{"name": ..., "value": ...}`。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AcpEnvVar {
    pub name: String,
    pub value: String,
}

/// ACP `configOptions` 里的一个候选项（模型 / 思考档 / 模式通用）。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AcpConfigChoice {
    /// 传给 `session/set_config_option` 的值，例如 `opencode/big-pickle`。
    pub value: String,
    /// 界面上给人看的名字，例如 `OpenCode/Big Pickle`。
    pub name: String,
}

/// agent 经 `configOptions` 报来的**一档**可配置项（model / thought_level / mode …
/// 都归一成这个形状）。切换统一走 `session/set_config_option(configId=id, value=…)`。
///
/// 为什么不再只抽 `model`：实测各家报的不一样（2026-11-21）——
/// opencode 报 `model` + `mode`；有的 agent 报 `model` + `thought_level`（思考档，set 真生效）；
/// cursor 报 `model` + `mode`。只认 `model` 就把思考档丢了。全收下来，前端按 id 取用。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AcpConfigOption {
    /// `session/set_config_option` 的 `configId`，如 `model` / `thought_level`。
    pub id: String,
    /// 界面标题，如 `Model` / `Thinking`。空则用 id。
    pub name: String,
    /// 这一档的类别，如 `model` / `thought_level` / `mode`。
    pub category: String,
    /// agent 当前在用的值（没被Projecty覆盖时显示它）。
    pub current: String,
    pub options: Vec<AcpConfigChoice>,
}

/// 从任意带 `configOptions` 数组的响应里抽出**所有** select 档。
///
/// 只收 `type == "select"` 且 `currentValue` / `options` 非空的档 —— 其它类型
/// （toggle / number）一期没有 UI，收了也不会用，没必要带过去。
pub fn config_options_from(value: &Value) -> Vec<AcpConfigOption> {
    let Some(options) = value.get("configOptions").and_then(Value::as_array) else {
        return Vec::new();
    };
    options
        .iter()
        .filter_map(|o| {
            if !json::text(o, "type").is_empty() && json::text(o, "type") != "select" {
                return None;
            }
            let current = json::text(o, "currentValue").to_owned();
            let choices: Vec<AcpConfigChoice> = o
                .get("options")
                .and_then(Value::as_array)?
                .iter()
                .filter_map(|opt| {
                    let value = json::text(opt, "value");
                    if value.is_empty() {
                        return None;
                    }
                    let raw_name = json::text(opt, "name");
                    Some(AcpConfigChoice {
                        value: value.to_owned(),
                        name: if raw_name.is_empty() {
                            value.to_owned()
                        } else {
                            raw_name.to_owned()
                        },
                    })
                })
                .collect();
            if current.is_empty() || choices.is_empty() {
                return None;
            }
            let id = json::text(o, "id").to_owned();
            if id.is_empty() {
                return None;
            }
            let name = {
                let n = json::text(o, "name");
                if n.is_empty() {
                    id.clone()
                } else {
                    n.to_owned()
                }
            };
            Some(AcpConfigOption {
                id,
                name,
                category: json::text(o, "category").to_owned(),
                current,
                options: choices,
            })
        })
        .collect()
}

/// 在档位列表里按 `id` 找一档（前端拿 `model` / `thought_level` 用）。
/// 主路径直接遍历 `Vec` 序列化给前端，这个按 id 取主要给测试用。
#[allow(dead_code)]
pub fn config_option<'a>(options: &'a [AcpConfigOption], id: &str) -> Option<&'a AcpConfigOption> {
    options.iter().find(|o| o.id == id)
}

/// 某个 `configId` 是不是「思考强度」那一档。各家命名不一，实测 pi 叫 `thought_level`；
/// 这里按 id/category 里是否含 thought/reasoning 判断，别硬编码单一名字（其它 agent
/// 将来报 `reasoning_effort` 之类也能认）。
pub fn is_effort_id(id_or_category: &str) -> bool {
    let s = id_or_category.to_ascii_lowercase();
    s.contains("thought") || s.contains("reasoning")
}

/// `session/update` 归一后的事件 —— 上层把它翻译成 `stream::Step` / `ToolCallRecord`
/// （文档 §5.4 的映射表）。本模块刻意不依赖 `Status`，好测。
#[derive(Debug, Clone, PartialEq)]
pub enum UpdateEvent {
    /// 正文 / 思考的一段。`append = true` 表示接到同 `message_id` 上一段后面。
    Chunk {
        id: Option<String>,
        kind: &'static str,
        text: String,
        append: bool,
    },
    /// 新建一步工具调用。
    ToolCall {
        id: String,
        title: String,
        kind: Option<String>,
        raw_input: Option<Value>,
    },
    /// 工具调用状态 / 结果更新。
    ToolUpdate {
        id: String,
        status: ToolStatus,
        result: Option<String>,
        is_error: bool,
    },
    /// `notice` / `plan` 之类要给用户看的一行（一期 plan 先归 think，见 §5.4）。
    Notice { kind: &'static str, text: String },
    /// agent 通过 `session/update` 主动报来的错误（`sessionUpdate` 以 `error` 开头）。
    /// 标准 ACP 没有这个类型，但部分 adapter 会用它；内容一律是 agent 的原文，不加工。
    Error { text: String },
    /// `usage_update` 之类不进时间线、但上层可能要记账的事件。
    Meta(Value),
}

/// 上层消费事件的出口。测试里换成收集器即可，不用起真实 agent。
pub trait UpdateSink: Send {
    fn on_update(&mut self, event: UpdateEvent);
}

impl<F: FnMut(UpdateEvent) + Send> UpdateSink for F {
    fn on_update(&mut self, event: UpdateEvent) {
        self(event);
    }
}

type RpcId = u64;
type PendingMap = Arc<Mutex<HashMap<RpcId, oneshot::Sender<Result<Value, String>>>>>;

/// 一个挂起中的权限请求：agent 给它的 id + 原始 params。
///
/// `params` 用来回 `cancelled` / `selected`，也用来把工具名 / option 清单渲染成前端
/// 问答（docs/32 §5.5）。
#[derive(Debug)]
struct PendingPermission {
    request_id: RpcId,
    params: Value,
}

/// 给前端展示的一个权限选项（从 ACP `options[]` 归一化）。
#[derive(Debug, Clone)]
pub struct PermissionOption {
    /// ACP 里 `optionId`，用户选中后原样回给 agent。
    pub id: String,
    /// 卡片上给人看的文字（`name`）。
    pub label: String,
    /// `allow_once` / `allow_always` / `reject_once` / `reject_always` …
    pub kind: String,
}

impl PermissionOption {
    /// 卡片上的 (标题, 副标题)。
    ///
    /// ACP 的 `optionId` / `kind` 是协议标准值（`allow_once` 之类），不是给人看的文案；
    /// 只在这几个标准值上翻中文，agent 自定义的 `name` / `kind` 一律原样透传、不猜。
    /// `id` 和 `kind` 都试 —— kimi 的 `optionId` 可能叫 `allow`，但 `kind` 是 `allow_once`。
    pub fn display(&self) -> (String, String) {
        fn zh(key: &str) -> Option<(&'static str, &'static str)> {
            match key {
                "allow_once" => Some(("允许这一次", "只放行这次工具调用")),
                "allow_always" => Some(("允许本会话", "本次会话内同类调用不再询问")),
                "reject_once" => Some(("拒绝这一次", "仅拒绝这次工具调用")),
                "reject_always" => Some(("始终拒绝", "本次会话内同类调用一律拒绝")),
                _ => None,
            }
        }
        match zh(&self.id).or_else(|| zh(&self.kind)) {
            Some((label, desc)) => (label.to_owned(), desc.to_owned()),
            None => (self.label.clone(), self.kind.clone()),
        }
    }
}

/// `AskUser` 策略下 reader 收到的一个权限请求 —— 经 channel 上报给 runner，
/// 由 runner 塞进 `Status.approvals` 让前端弹确认卡（docs/32 §5.5）。
#[derive(Debug, Clone)]
pub struct PermissionAsk {
    /// ACP 请求的 JSON-RPC id，应答时用它对齐。
    pub request_id: RpcId,
    /// 工具名 / 标题，卡片第一行。
    pub title: String,
    /// 权限请求原文里的补充说明（kimi 的 `display.detail` 等），卡片第二行。
    pub detail: String,
    pub options: Vec<PermissionOption>,
}

impl PermissionAsk {
    /// 从 `session/request_permission` 的 params 归一化出卡片所需字段。
    fn from_params(request_id: RpcId, params: &Value) -> Self {
        let tool = params.get("toolCall").unwrap_or(&Value::Null);
        let title = json::first_text(tool, &["title", "name"])
            .or_else(|| json::first_text(params, &["title", "toolName"]))
            .filter(|s| !s.is_empty())
            .unwrap_or("工具需要授权")
            .to_owned();
        let display = params.get("display").unwrap_or(&Value::Null);
        let detail = json::first_text(display, &["detail", "description", "message"])
            .or_else(|| json::first_text(params, &["description", "message"]))
            .unwrap_or("")
            .to_owned();
        let options = params
            .get("options")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|o| PermissionOption {
                        id: json::text(o, "optionId").to_owned(),
                        label: json::first_text(o, &["name", "label"])
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| json::text(o, "optionId"))
                            .to_owned(),
                        kind: json::text(o, "kind").to_owned(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            request_id,
            title,
            detail,
            options,
        }
    }
}

/// runner → 权限应答桥之间传权限 asks 的通道类型。
pub type PermissionAskTx = mpsc::UnboundedSender<PermissionAsk>;
pub type PermissionAskRx = mpsc::UnboundedReceiver<PermissionAsk>;
pub fn permission_ask_channel() -> (PermissionAskTx, PermissionAskRx) {
    mpsc::unbounded_channel()
}

/// ACP `elicitation/create` 的 form 字段类型（v1 只接 form，不接 url）。
#[derive(Debug, Clone)]
pub enum ElicitationFieldKind {
    Enum(Vec<String>),
    Boolean,
    Text,
    Number,
    Integer,
}

/// 一个 form 字段。ACP 的 requestedSchema 是扁平 object，这里逐字段问人。
#[derive(Debug, Clone)]
pub struct ElicitationField {
    pub name: String,
    pub title: String,
    pub kind: ElicitationFieldKind,
    /// schema 的必填标记：保留解析以守住协议保真度（逐字段问人时每字段都问，暂不据此跳过）。
    #[allow(dead_code)]
    pub required: bool,
    pub default: Option<Value>,
}

/// `elicitation/create` 反向请求 —— 经 channel 上报给 runner 转前端题卡。
#[derive(Debug, Clone)]
pub struct ElicitationAsk {
    pub request_id: RpcId,
    pub session_id: Option<String>,
    pub tool_call_id: Option<String>,
    pub message: String,
    pub fields: Vec<ElicitationField>,
}

impl ElicitationAsk {
    fn from_params(request_id: RpcId, params: &Value) -> Self {
        let required: Vec<String> = params
            .get("requestedSchema")
            .and_then(|s| s.get("required"))
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let fields = params
            .get("requestedSchema")
            .and_then(|s| s.get("properties"))
            .and_then(Value::as_object)
            .map(|props| {
                props
                    .iter()
                    .map(|(name, prop)| {
                        let enum_values: Vec<String> = prop
                            .get("enum")
                            .and_then(Value::as_array)
                            .map(|a| {
                                a.iter()
                                    .filter_map(Value::as_str)
                                    .map(str::to_owned)
                                    .collect()
                            })
                            .unwrap_or_default();
                        let kind = if !enum_values.is_empty() {
                            ElicitationFieldKind::Enum(enum_values)
                        } else {
                            match json::text(prop, "type") {
                                "boolean" => ElicitationFieldKind::Boolean,
                                "integer" => ElicitationFieldKind::Integer,
                                "number" => ElicitationFieldKind::Number,
                                _ => ElicitationFieldKind::Text,
                            }
                        };
                        ElicitationField {
                            name: name.clone(),
                            title: json::first_text(prop, &["title", "description"])
                                .unwrap_or(name)
                                .to_owned(),
                            kind,
                            required: required.iter().any(|r| r == name),
                            default: prop.get("default").cloned(),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        let sid = json::text(params, "sessionId");
        let tid = json::text(params, "toolCallId");
        Self {
            request_id,
            session_id: if sid.is_empty() { None } else { Some(sid.to_owned()) },
            tool_call_id: if tid.is_empty() { None } else { Some(tid.to_owned()) },
            message: json::first_text(params, &["message", "title"])
                .filter(|s| !s.is_empty())
                .unwrap_or("请补充信息")
                .to_owned(),
            fields,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElicitationAction {
    Accept,
    Decline,
    Cancel,
}

/// runner → elicitation 应答桥之间传问答请求的通道类型。
pub type ElicitationAskTx = mpsc::UnboundedSender<ElicitationAsk>;
pub type ElicitationAskRx = mpsc::UnboundedReceiver<ElicitationAsk>;
pub fn elicitation_ask_channel() -> (ElicitationAskTx, ElicitationAskRx) {
    mpsc::unbounded_channel()
}

#[derive(Debug, Clone)]
struct PendingElicitation {
    request_id: RpcId,
}

/// 挂在一条 ACP 连接上的完整帧循环。持有两个 task 的句柄，drop 时把它们 abort。
pub struct AcpConnection {
    out_tx: mpsc::Sender<Value>,
    /// ⚠️ 必须留一个 sender 在本 struct 里，否则 `new()` 一返回它就被 drop，
    ///    reader task 遇到 EOF 退出时通知流随之关闭，正在等的 `prompt` 会误报
    ///    「通知流提前关闭」而不是拿到真正的连接错误（测试抓到过这个回归）。
    ///    下划线只为免 dead_code 警告；它不传值，纯粹是 RAII 保活。
    _update_tx: mpsc::UnboundedSender<Value>,
    /// 通知（没有 id 的 `session/update`）从这里交给正在跑的 `prompt`。
    update_rx: Mutex<Option<mpsc::UnboundedReceiver<Value>>>,
    pending: PendingMap,
    next_id: AtomicU64,
    /// 挂起的权限请求（AskUser 策略下攒着，用户答完或 cancel 时回包）。
    pending_permissions: Arc<Mutex<HashMap<RpcId, PendingPermission>>>,
    /// 挂起的 ACP form elicitation（用户答完或 cancel 时回包）。
    pending_elicitations: Arc<Mutex<HashMap<RpcId, PendingElicitation>>>,
    permission_policy: PermissionPolicy,
    canceled: Arc<AtomicBool>,
    /// 这家 agent 的适配策略（工具名 / 事件形状 / 首帧占位）。默认标准 ACP。
    adapter: &'static dyn crate::agent_adapter::AgentAdapter,
    reader_task: JoinHandle<()>,
    writer_task: JoinHandle<()>,
}

impl AcpConnection {
    /// 在一对字节流上启动帧循环。`read` / `write` 通常是子进程的 stdout / stdin，
    /// 阶段 0 的测试里是 `tokio::io::duplex()` 的内存流。
    pub fn new<R, W>(read: R, write: W, permission_policy: PermissionPolicy) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self::new_inner(read, write, permission_policy, None, None, None)
    }

    /// 带权限上报通道的构造：AskUser 策略下 reader 把权限请求经 `ask_tx` 推给 runner，
    /// runner 塞进前端确认卡（docs/32 §5.5）。生产路由用 `with_host_ask_sink`；测试用这个。
    #[allow(dead_code)]
    pub fn with_ask_sink<R, W>(
        read: R,
        write: W,
        permission_policy: PermissionPolicy,
        ask_tx: PermissionAskTx,
    ) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self::new_inner(read, write, permission_policy, Some(ask_tx), None, None)
    }

    /// 生产路由：权限请求 + ACP 原生 form elicitation 都上报给 runner 转前端题卡。
    /// `client` 是 `clients.rs` 的 id，用来选这家 agent 的适配策略（工具名 / 事件形状）。
    pub fn with_host_ask_sink<R, W>(
        read: R,
        write: W,
        permission_policy: PermissionPolicy,
        ask_tx: PermissionAskTx,
        elicit_tx: ElicitationAskTx,
        client: &str,
    ) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self::new_inner(
            read,
            write,
            permission_policy,
            Some(ask_tx),
            Some(elicit_tx),
            Some(client),
        )
    }

    fn new_inner<R, W>(
        read: R,
        write: W,
        permission_policy: PermissionPolicy,
        ask_tx: Option<PermissionAskTx>,
        elicit_tx: Option<ElicitationAskTx>,
        client: Option<&str>,
    ) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (out_tx, out_rx) = mpsc::channel::<Value>(64);
        let (update_tx, update_rx) = mpsc::unbounded_channel::<Value>();
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let pending_permissions = Arc::new(Mutex::new(HashMap::new()));
        let pending_elicitations = Arc::new(Mutex::new(HashMap::new()));
        let canceled = Arc::new(AtomicBool::new(false));

        let reader_task = tokio::spawn(reader_loop(
            read,
            out_tx.clone(),
            update_tx.clone(),
            Arc::clone(&pending),
            Arc::clone(&pending_permissions),
            Arc::clone(&pending_elicitations),
            permission_policy,
            Arc::clone(&canceled),
            ask_tx.clone(),
            elicit_tx.clone(),
        ));
        let writer_task = tokio::spawn(writer_loop(write, out_rx));

        Self {
            out_tx,
            _update_tx: update_tx,
            update_rx: Mutex::new(Some(update_rx)),
            pending,
            next_id: AtomicU64::new(1),
            pending_permissions,
            pending_elicitations,
            permission_policy,
            canceled,
            adapter: client
                .and_then(crate::agent_adapter::adapter_for)
                .unwrap_or_else(crate::agent_adapter::standard),
            reader_task,
            writer_task,
        }
    }

    /// 阶段 1 的 `runner::route` 用它决定这家走 ACP 还是回退 Pipe。
    #[allow(dead_code)]
    pub fn policy(&self) -> PermissionPolicy {
        self.permission_policy
    }

    /// 发一个有 id 的请求，等 agent 的响应（响应由 reader 按 id 唤醒我们）。
    pub async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        let (_, rx) = self.send_request(method, params).await?;
        rx.await.map_err(|_| "ACP 连接已关闭，收不到响应".to_owned())?
    }

    /// 发请求但**不**等响应 —— `prompt` 要用它：一边等响应，一边收 update。
    async fn send_request(
        &self,
        method: &str,
        params: Value,
    ) -> Result<(RpcId, oneshot::Receiver<Result<Value, String>>), String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .map_err(|_| "pending 锁中毒".to_owned())?
            .insert(id, tx);
        let frame = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        if self.out_tx.send(frame).await.is_err() {
            self.pending
                .lock()
                .map_err(|_| "pending 锁中毒".to_owned())?
                .remove(&id);
            return Err("ACP writer 已退出".to_owned());
        }
        Ok((id, rx))
    }

    /// 发一个没有 id 的通知（如 `session/cancel`）。
    pub async fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        let frame = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        self.out_tx
            .send(frame)
            .await
            .map_err(|_| "ACP writer 已退出".to_owned())
    }

    /// `initialize`：显式带上我们支持的 capability 集合（§7 阶段 0 第 3 点），不靠默认值。
    /// fs / terminal / notices 不声明；elicitation 只声明 form（url 模式涉及安全导航，暂不接）。
    pub async fn initialize(&self) -> Result<InitializeResult, String> {
        let params = json!({
            "protocolVersion": PROTOCOL_VERSION,
            "clientCapabilities": {
                "elicitation": { "form": {} }
            },
            "clientInfo": {
                "name": "projecty-agentd",
                "title": "Projecty Agent",
                "version": env!("CARGO_PKG_VERSION"),
            },
        });
        let result = self.request("initialize", params).await?;
        Ok(InitializeResult {
            protocol_version: result
                .get("protocolVersion")
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32,
            load_session: result
                .get("agentCapabilities")
                .and_then(|c| c.get("loadSession"))
                .and_then(Value::as_bool)
                .unwrap_or(false),
            agent_name: result
                .get("agentInfo")
                .and_then(|i| i.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
        })
    }

    /// `session/new`：返回 agent 给的 sessionId（上层存进 Thread，§5.6）。
    ///
    /// `mcpServers` 是协议必填项：传空数组 = 不动态注入（agent 自己的配置文件仍然生效，
    /// 见 docs/32 §5.8）；传 [`AcpMcpServer`] = 这一轮随会话把Projecty工具带过去。
    pub async fn session_new(
        &self,
        cwd: &str,
        mcp_servers: &[AcpMcpServer],
    ) -> Result<(String, Vec<AcpConfigOption>), String> {
        let result = self
            .request(
                "session/new",
                json!({ "cwd": cwd, "mcpServers": mcp_servers }),
            )
            .await?;
        let sid = result
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| "session/new 没返回 sessionId".to_owned())?;
        // 顺手带回 agent 这份会话的当前配置档（含 model 的 currentValue）——
        // 每轮回复底部要显示「这轮实际用的什么模型」，用户没显式选时就是它。
        Ok((sid, config_options_from(&result)))
    }

    /// `session/load`：把 agent 那边已存在的会话接回来续接（同一条会话，不新建）。
    /// 每轮起新进程但复用同一个 session id 就靠它 —— 否则 agent 那边每轮堆一条会话、
    /// 且它自己记不住上文（2026-11-20 用户，实测 opencode `loadSession: true` 支持）。
    /// 响应里也会带 `configOptions`（该会话用过的模型等），这里只校验没报错。
    pub async fn session_load(
        &self,
        session_id: &str,
        cwd: &str,
        mcp_servers: &[AcpMcpServer],
    ) -> Result<Vec<AcpConfigOption>, String> {
        let result = self
            .request(
                "session/load",
                json!({ "sessionId": session_id, "cwd": cwd, "mcpServers": mcp_servers }),
            )
            .await;
        // ACP 规范要求 agent 在回 load 响应之前，把整条会话的历史用 `session/update`
        // 重放一遍（让客户端重建界面）。这些是Projecty这边**早就显示过**的旧消息，绝不能
        // 留在队列里被下一轮 `prompt` 收下 —— 否则旧回复会追到新消息后面、思考与正文
        // 按 messageId 聚合时还会串成一团（2026-11-21 kimi 实测：第一轮回复跑到第二轮
        // 后面、思考块混进两轮内容）。
        // reader 顺序读帧：load 响应回来时回放已全部入队，这里一次排空即可。
        self.drain_updates();
        result.map(|v| config_options_from(&v))
    }

    /// 排空当前累计的 `session/update` 通知 —— 用于**丢弃启动期的非本轮输出**：
    /// - `session/load` 之后的历史回放（agent 规范要求重放整条会话）；
    /// - `session/new` / `set_config_option` 之后 agent 推来的启动横幅（版本升级提示等
    ///   startupInfo，走 `agent_message_chunk` 和正文同形，留在队列里会被下一轮 prompt
    ///   当成正文，甚至冒充成唯一输出 ⇒ 假成功 + 误播完成音）。
    /// 只在 prompt **之前**调用；一旦 prompt 发出就绝不能调（会把本轮真实输出丢掉）。
    pub fn drain_updates(&self) {
        if let Ok(mut guard) = self.update_rx.lock() {
            if let Some(rx) = guard.as_mut() {
                while rx.try_recv().is_ok() {}
            }
        }
    }

    /// `session/new` 的响应里顺带带回可切换配置档（model / thought_level / mode …）。
    /// 跟 [`Self::session_new`] 各发各的请求：`session_new` 用于每轮握手、顺带记下这轮
    /// 实际用的模型；这个专门给界面探测配置档用（runner 的 `acp_probe_configs`）。
    pub async fn session_new_with_models(
        &self,
        cwd: &str,
        mcp_servers: &[AcpMcpServer],
    ) -> Result<(String, Vec<AcpConfigOption>), String> {
        let result = self
            .request("session/new", json!({ "cwd": cwd, "mcpServers": mcp_servers }))
            .await?;
        let sid = result
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| "session/new 没返回 sessionId".to_owned())?;
        Ok((sid, config_options_from(&result)))
    }

    /// `session/set_config_option`：把会话的某个配置项钉成指定值。
    /// 模型 / 思考档都用它（`configId` 取 [`AcpConfigOption::id`]，`value` 取 options 里的 value）。
    /// agent 会在响应里回一份更新后的 `configOptions`，我们只认它没报错就算切成功。
    pub async fn set_config_option(
        &self,
        session_id: &str,
        config_id: &str,
        value: &str,
    ) -> Result<Vec<AcpConfigOption>, String> {
        // 响应里带回更新后的 configOptions —— 模型档切换成功后的 current 就是
        // 这一轮真正生效的模型，落进 run 记录（用户选了却没生效会按失败处理，不会记错）。
        self.request(
            "session/set_config_option",
            json!({ "sessionId": session_id, "configId": config_id, "value": value }),
        )
        .await
        .map(|v| config_options_from(&v))
    }

    /// `session/prompt`：发长请求，同时把并行推来的 `session/update` 喂给 sink，
    /// 直到 agent 回 prompt 的 result（`stopReason`）—— 这就是「一轮跑完」的判据。
    pub async fn prompt(
        &self,
        session_id: &str,
        prompt: &str,
        sink: &mut dyn UpdateSink,
    ) -> Result<StopReason, String> {
        self.canceled.store(false, Ordering::Release);
        let chunks = json!([{ "type": "text", "text": prompt }]);
        let (_, mut response) = self
            .send_request(
                "session/prompt",
                json!({ "sessionId": session_id, "prompt": chunks }),
            )
            .await?;

        // messageId → 是否已经 push 过首块。ACP 的 chunk 是增量 delta（§2.2），
        // 首块 Push、同 id 后续 Append —— 不复用 stream.rs::Parser（那是给各家 JSONL 的）。
        let mut seen_messages: HashMap<String, String> = HashMap::new();
        let mut seen_tools: HashSet<String> = HashSet::new();
        let adapter = self.adapter;
        let mut rx = self
            .update_rx
            .lock()
            .map_err(|_| "update_rx 锁中毒".to_owned())?
            .take()
            .ok_or_else(|| "prompt 只能跑一轮（update_rx 已被取走）".to_owned())?;

        let outcome = loop {
            tokio::select! {
                // agent 的反向请求由 reader 就地应答，不占这条通道；这里只收通知。
                maybe_update = rx.recv() => {
                    let Some(value) = maybe_update else {
                        return Err("ACP 通知流提前关闭".to_owned());
                    };
                    if let Some(event) = decode_update(adapter, &value, &mut seen_messages, &mut seen_tools) {
                        sink.on_update(event);
                    }
                }
                response = &mut response => {
                    let result = response.map_err(|_| "prompt 响应丢失".to_owned())?;
                    // agent 必须在回 prompt result 前发完本轮所有 update（协议要求），
                    // reader 又是顺序读的 —— 所以此刻还留在 update_rx 里的都是本轮的。
                    // select! 在两侧同时 ready 时会随机选分支：若不排空就 break，
                    // 队列里的 update 会被整段丢掉（测试抓到过 events=[]）。
                    while let Ok(value) = rx.try_recv() {
                        if let Some(event) = decode_update(adapter, &value, &mut seen_messages, &mut seen_tools) {
                            sink.on_update(event);
                        }
                    }
                    break result;
                }
            }
        };

        // 把 rx 还回去（下一轮 prompt 复用同一条连接）。
        *self
            .update_rx
            .lock()
            .map_err(|_| "update_rx 锁中毒".to_owned())? = Some(rx);

        let result = outcome?;
        Ok(match result.get("stopReason").and_then(Value::as_str) {
            Some(s) => StopReason::parse(s),
            // 协议里 stopReason 是必填；缺失也不能当成"正常结束"糊过去。
            None => StopReason::Unknown("(未提供)".to_owned()),
        })
    }

    /// `session/cancel`：置取消标志 + 发通知；所有挂起的权限请求按协议回 `cancelled`
    /// （§2.3 / §5.5），否则 agent 会一直等批准，prompt 的响应也回不来。
    pub async fn cancel(&self, session_id: &str) -> Result<(), String> {
        self.canceled.store(true, Ordering::Release);
        let pending: Vec<PendingPermission> = {
            self.pending_permissions
                .lock()
                .map_err(|_| "权限表锁中毒".to_owned())?
                .drain()
                .map(|(_, p)| p)
                .collect()
        };
        for p in pending {
            let frame = json!({
                "jsonrpc": "2.0",
                "id": p.request_id,
                "result": { "outcome": { "outcome": "cancelled" } },
            });
            let _ = self.out_tx.send(frame).await;
        }
        let eliciting: Vec<PendingElicitation> = {
            self.pending_elicitations
                .lock()
                .map_err(|_| "elicitation 表锁中毒".to_owned())?
                .drain()
                .map(|(_, p)| p)
                .collect()
        };
        for e in eliciting {
            let frame = json!({
                "jsonrpc": "2.0",
                "id": e.request_id,
                "result": { "action": "cancel" },
            });
            let _ = self.out_tx.send(frame).await;
        }
        self.notify("session/cancel", json!({ "sessionId": session_id }))
            .await
    }

    /// 用户在前端确认卡上做了选择 → 把应答写回 agent。
    ///
    /// `option_id` 是 ACP 的 `optionId` 原文（allow/reject 各项）；空串或不在该请求的
    /// options 里 ⇒ 当「没答」回 `cancelled`（跟点 × 一个语义）。
    /// 返回 `false` = 这条权限请求已经不在了（被 cancel / 重复提交），调用方当无事发生。
    pub async fn resolve_permission(&self, request_id: RpcId, option_id: &str) -> bool {
        let pending = self
            .pending_permissions
            .lock()
            .map_err(|_| ())
            .ok()
            .and_then(|mut m| m.remove(&request_id));
        let Some(p) = pending else {
            return false;
        };
        // 校验 optionId 确实在这条请求的 options 里，防前端传来伪造/过期的值。
        let valid = option_id.is_empty()
            || p.params
                .get("options")
                .and_then(Value::as_array)
                .map(|os| os.iter().any(|o| json::text(o, "optionId") == option_id))
                .unwrap_or(false);
        let frame = if valid && !option_id.is_empty() {
            json!({
                "jsonrpc": "2.0",
                "id": request_id,
                "result": { "outcome": { "outcome": "selected", "optionId": option_id } },
            })
        } else {
            json!({
                "jsonrpc": "2.0",
                "id": request_id,
                "result": { "outcome": { "outcome": "cancelled" } },
            })
        };
        let _ = self.out_tx.send(frame).await;
        true
    }

    /// 用户答完 ACP form elicitation → 按协议回 accept/decline/cancel。
    /// `content` 只在 accept 时有意义；返回 `false` = 请求已被取消/重复提交。
    pub async fn resolve_elicitation(
        &self,
        request_id: RpcId,
        action: ElicitationAction,
        content: Option<Value>,
    ) -> bool {
        let pending = self
            .pending_elicitations
            .lock()
            .map_err(|_| ())
            .ok()
            .and_then(|mut m| m.remove(&request_id));
        if pending.is_none() {
            return false;
        }
        let result = match action {
            ElicitationAction::Accept => match content {
                Some(Value::Object(_)) => json!({ "action": "accept", "content": content }),
                _ => json!({ "action": "accept" }),
            },
            ElicitationAction::Decline => json!({ "action": "decline" }),
            ElicitationAction::Cancel => json!({ "action": "cancel" }),
        };
        let frame = json!({ "jsonrpc": "2.0", "id": request_id, "result": result });
        let _ = self.out_tx.send(frame).await;
        true
    }

    /// 测试辅助：当前挂起的权限请求数（AskUser 策略下 cancel 前应为 0/1）。
    #[cfg(test)]
    pub(crate) fn pending_permission_count(&self) -> usize {
        self.pending_permissions.lock().unwrap().len()
    }
}

impl Drop for AcpConnection {
    fn drop(&mut self) {
        self.reader_task.abort();
        self.writer_task.abort();
    }
}

#[derive(Debug, Clone)]
pub struct InitializeResult {
    pub protocol_version: u32,
    /// agent 支不支持 `session/load` —— 决定这一轮能不能复用同一个 session id
    /// （docs/32 §5.6）。不支持就退回每轮 `session/new` + 拼历史兜底。
    pub load_session: bool,
    pub agent_name: String,
}

/// writer task：只管写，绝不等响应（§2.4）。
async fn writer_loop<W: AsyncWrite + Unpin>(mut write: W, mut rx: mpsc::Receiver<Value>) {
    while let Some(frame) = rx.recv().await {
        let Ok(mut line) = serde_json::to_string(&frame) else {
            continue;
        };
        line.push('\n');
        if write.write_all(line.as_bytes()).await.is_err() || write.flush().await.is_err() {
            break;
        }
    }
}

/// reader task：一直读，按帧形状分派。坏帧跳过、不断连（§4.1 的 banner 坑）。
async fn reader_loop<R: AsyncRead + Unpin + Send + 'static>(
    read: R,
    out_tx: mpsc::Sender<Value>,
    update_tx: mpsc::UnboundedSender<Value>,
    pending: PendingMap,
    pending_permissions: Arc<Mutex<HashMap<RpcId, PendingPermission>>>,
    pending_elicitations: Arc<Mutex<HashMap<RpcId, PendingElicitation>>>,
    policy: PermissionPolicy,
    canceled: Arc<AtomicBool>,
    ask_tx: Option<PermissionAskTx>,
    elicit_tx: Option<ElicitationAskTx>,
) {
    let mut lines = BufReader::new(read).lines();
    loop {
        let line = match lines.next_line().await {
            Ok(Some(line)) => line,
            Ok(None) => break, // EOF
            Err(_) => break,
        };
        let frame: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(_) => {
                // 非 JSON 的 banner / 半帧：跳过，不把这轮连接搞死。
                continue;
            }
        };
        if !frame.get("jsonrpc").and_then(Value::as_str).eq(&Some("2.0")) {
            continue;
        }

        let id = frame.get("id").and_then(Value::as_u64);
        let method = frame.get("method").and_then(Value::as_str);

        match (id, method) {
            // agent → 我们的反向请求：权限问答（baseline，必须处理）。
            (Some(rid), Some("session/request_permission")) => {
                let params = frame.get("params").cloned().unwrap_or_else(|| json!({}));
                let answer = if canceled.load(Ordering::Acquire) {
                    Some(permission_outcome(rid, &params, Cancellation::Cancelled))
                } else {
                    match policy {
                        PermissionPolicy::AutoApprove => {
                            Some(permission_outcome(rid, &params, Cancellation::Active))
                        }
                        PermissionPolicy::AskUser => {
                            // 存进 map 等应答；同时经 channel 上报给 runner → 前端确认卡。
                            // 没有 ask_tx（测试/未接前端）时保持老行为：挂起等 cancel。
                            if let Some(tx) = &ask_tx {
                                let _ = tx.send(PermissionAsk::from_params(rid, &params));
                            }
                            pending_permissions.lock().unwrap().insert(
                                rid,
                                PendingPermission {
                                    request_id: rid,
                                    params,
                                },
                            );
                            None
                        }
                    }
                };
                if let Some(frame) = answer {
                    let _ = out_tx.send(frame).await;
                }
            }
            // agent → our client：ACP 原生 form elicitation（我们只声明 form）。
            (Some(rid), Some("elicitation/create")) => {
                let params = frame.get("params").cloned().unwrap_or_else(|| json!({}));
                let answer = if json::text(&params, "mode") != "form" {
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": rid,
                        "error": {
                            "code": -32602,
                            "message": format!(
                                "未声明 elicitation 模式: {}（只声明 form）",
                                json::text(&params, "mode")
                            ),
                        },
                    }))
                } else if canceled.load(Ordering::Acquire) {
                    Some(elicitation_outcome(rid, ElicitationAction::Cancel, None))
                } else {
                    match policy {
                        PermissionPolicy::AutoApprove => {
                            // 无人值守没人能填表 ⇒ 明确 decline，绝不编造内容。
                            Some(elicitation_outcome(rid, ElicitationAction::Decline, None))
                        }
                        PermissionPolicy::AskUser => {
                            let ask = ElicitationAsk::from_params(rid, &params);
                            if ask.fields.is_empty() || elicit_tx.is_none() {
                                Some(elicitation_outcome(rid, ElicitationAction::Decline, None))
                            } else {
                                if let Some(tx) = &elicit_tx {
                                    let _ = tx.send(ask);
                                }
                                pending_elicitations
                                    .lock()
                                    .unwrap()
                                    .insert(rid, PendingElicitation { request_id: rid });
                                None
                            }
                        }
                    }
                };
                if let Some(frame) = answer {
                    let _ = out_tx.send(frame).await;
                }
            }
            // agent → 我们的其他反向请求：我们没声明那些 capability，如实回 method not found。
            (Some(rid), Some(method)) => {
                let _ = out_tx
                    .send(json!({
                        "jsonrpc": "2.0",
                        "id": rid,
                        "error": { "code": -32601, "message": format!("未声明的能力: {method}") },
                    }))
                    .await;
            }
            // 我们发出的请求的响应：按 id 唤醒等待方。
            (Some(rid), None) => {
            let reply = if let Some(error) = frame.get("error") {
                // JSON-RPC error = {"code":..,"message":".."}。整坨 JSON 甩给用户
                // 等于没说 ⇒ 取 agent 给的 message 原文；确实没有才回退整坨。
                let msg = error.get("message").and_then(Value::as_str);
                Err(match msg {
                    Some(m) if !m.trim().is_empty() => m.to_owned(),
                    _ => error.to_string(),
                })
            } else {
                    Ok(frame.get("result").cloned().unwrap_or_else(|| json!({})))
                };
                if let Some(tx) = pending.lock().unwrap().remove(&rid) {
                    let _ = tx.send(reply);
                }
            }
            // 通知：`session/update` 转事件流，其余忽略。
            (None, Some("session/update")) => {
                if let Some(params) = frame.get("params") {
                    let _ = update_tx.send(params.clone());
                }
            }
            _ => {}
        }
    }

    // 连接断了：把所有还在等的人唤醒成错误，别让它们挂死。
    if let Ok(mut map) = pending.lock() {
        for (_, tx) in map.drain() {
            let _ = tx.send(Err("ACP 连接已关闭".to_owned()));
        }
    }
}

enum Cancellation {
    Active,
    Cancelled,
}

fn elicitation_outcome(rid: RpcId, action: ElicitationAction, content: Option<Value>) -> Value {
    let result = match action {
        ElicitationAction::Accept => match content {
            Some(Value::Object(_)) => json!({ "action": "accept", "content": content }),
            _ => json!({ "action": "accept" }),
        },
        ElicitationAction::Decline => json!({ "action": "decline" }),
        ElicitationAction::Cancel => json!({ "action": "cancel" }),
    };
    json!({ "jsonrpc": "2.0", "id": rid, "result": result })
}

/// 从 permission 请求的 options 里挑一个 allow 项回 `selected`；取消回 `cancelled`。
fn permission_outcome(rid: RpcId, params: &Value, cancel: Cancellation) -> Value {
    let outcome = match cancel {
        Cancellation::Cancelled => json!({ "outcome": "cancelled" }),
        Cancellation::Active => {
            let options = params
                .get("options")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let chosen = options
                .iter()
                .find(|o| {
                    o.get("kind")
                        .and_then(Value::as_str)
                        .map(|k| k.starts_with("allow"))
                        .unwrap_or(false)
                })
                .or_else(|| options.first());
            match chosen.and_then(|o| o.get("optionId")).and_then(Value::as_str) {
                Some(option_id) => json!({ "outcome": "selected", "optionId": option_id }),
                None => json!({ "outcome": "cancelled" }),
            }
        }
    };
    json!({
        "jsonrpc": "2.0",
        "id": rid,
        "result": { "outcome": outcome },
    })
}

/// 把一条 `session/update` 的 params 翻译成 [`UpdateEvent`]。
/// 这就是文档 §5.4 那张映射表的代码形态。
///
/// `seen_tools` 记住已经画过时间线的 toolCallId：Cursor 首帧是泛称，要等 update 带真名
/// 才画；其他 agent 首帧就是真名，直接画。两种情况都只画一次。
fn decode_update(
    adapter: &dyn crate::agent_adapter::AgentAdapter,
    params: &Value,
    seen_messages: &mut HashMap<String, String>,
    seen_tools: &mut HashSet<String>,
) -> Option<UpdateEvent> {
    let update = params.get("update")?;
    let kind = update.get("sessionUpdate")?.as_str()?;
    match kind {
        "agent_message_chunk" | "agent_thought_chunk" => {
            let lane = if kind == "agent_message_chunk" {
                crate::stream::KIND_TEXT
            } else {
                crate::stream::KIND_THINK
            };
            let text = update
                .get("content")
                .and_then(|c| c.get("text"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let mid = update
                .get("messageId")
                .and_then(Value::as_str)
                .unwrap_or("");
            // 没有 messageId 的 agent 各家不一：按 lane 归组，至少同一路能 Append。
            if text.is_empty() {
                return None;
            }
            // lane 必须进 key：kimi 等 adapter 会让思考块与正文共用同一个 messageId，
            // 只按 mid 归组会把思考并进正文（或反之），界面上就是「思考丢失/内容错乱」。
            // 同一 lane 内的多个 chunk 仍用同一 key，Append 行为不变。
            let key = if mid.is_empty() {
                lane.to_owned()
            } else {
                format!("{lane}:{mid}")
            };
            let append = seen_messages.contains_key(&key);
            // ACP 路径不经过 `stream::Parser::feed` 的 trim：Codex 把思考标题当独立
            // chunk 发，前面挂 `\n\n`（落盘实测三个标题块都是这个形状）。前导空行
            // 原样进 live line，展开时被渲染成幽灵空行。新起一行时统一削掉，
            // 别按 agent 名字逐个打补丁。Append 的后续 chunk 不动，保住流式内容。
            let text = if append {
                text
            } else {
                let trimmed = text.trim_start_matches(['\r', '\n']);
                if trimmed.is_empty() {
                    // 纯换行 chunk 没有内容，也别占 key：下一个 chunk 仍应新起一行。
                    return None;
                }
                trimmed
            };
            seen_messages.insert(key, String::new());
            Some(UpdateEvent::Chunk {
                id: if mid.is_empty() { None } else { Some(mid.to_owned()) },
                kind: lane,
                text: text.to_owned(),
                append,
            })
        }
        "tool_call" => {
            let id = json::text(update, "toolCallId").to_owned();
            let raw_input = update.get("rawInput").cloned();
            let title = json::text(update, "title");
            if !adapter.tool_call_shape().usable_now(title, raw_input.as_ref()) {
                return None; // Cursor 占位首帧：等 update 带真名来画
            }
            let parsed = adapter
                .tool_call_shape()
                .parse(title, raw_input.as_ref())
                .unwrap_or_else(|| crate::agent_adapter::ParsedTool {
                    // 非 MCP 工具（如 codex 的 Guardian Review）：裸名原样给回。
                    name: title.trim().to_owned(),
                    args: raw_input.clone(),
                });
            seen_tools.insert(id.clone());
            Some(UpdateEvent::ToolCall {
                id,
                title: parsed.name,
                kind: json::opt_text(update, "kind").map(str::to_owned),
                raw_input: parsed.args,
            })
        }
        "tool_call_update" => {
            let id = json::text(update, "toolCallId").to_owned();
            let raw_input = update.get("rawInput").cloned();
            // 首帧没画（Cursor 占位）时，真名在这一帧到。同一套归一，不按客户端分支。
            if !seen_tools.contains(&id) {
                let shape = adapter.tool_call_shape();
                let title = json::text(update, "title");
                if shape.usable_now(title, raw_input.as_ref()) {
                    if let Some(parsed) = shape.parse(title, raw_input.as_ref()) {
                        seen_tools.insert(id.clone());
                        return Some(UpdateEvent::ToolCall {
                            id,
                            title: parsed.name,
                            kind: None,
                            raw_input: parsed.args,
                        });
                    }
                }
            }
            let status = ToolStatus::parse(json::text(update, "status"));
            let content = update.get("content").and_then(Value::as_array);
            let result = content.and_then(|blocks| {
                blocks
                    .iter()
                    .filter_map(|b| {
                        b.get("content")
                            .or(Some(b))
                            .and_then(|c| c.get("text"))
                            .and_then(Value::as_str)
                    })
                    .collect::<Vec<_>>()
                    .join("")
                    .into()
            });
            Some(UpdateEvent::ToolUpdate {
                id,
                status,
                result: result.filter(|s| !s.is_empty()),
                is_error: matches!(status, ToolStatus::Failed),
            })
        }
        "plan" => {
            let entries = update.get("entries").and_then(Value::as_array);
            let text = entries
                .map(|es| {
                    es.iter()
                        .filter_map(|e| e.get("content").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            Some(UpdateEvent::Notice {
                kind: crate::stream::KIND_THINK, // 一期 plan 先归 think（§5.4）
                text,
            })
        }
        "notice" => {
            let desc = json::first_text(update, &["description", "title", "message"])
                .unwrap_or("");
            Some(UpdateEvent::Notice {
                kind: crate::stream::KIND_TEXT,
                text: desc.to_owned(),
            })
        }
        "usage_update" | "current_mode_update" | "config_option_update"
        | "session_info_update" | "available_commands_update" => Some(UpdateEvent::Meta(
            update.clone(),
        )),
        "compaction_update" | "compaction_summary_chunk" => Some(UpdateEvent::Notice {
            kind: crate::stream::KIND_COMPACT,
            text: json::text(update, "text").to_owned(),
        }),
        // 部分 adapter 用 `sessionUpdate: "error"`（或 `*_error`）把底层错误推过来。
        // 这不是 ACP 标准类型，但只要推了就是 agent 原文 ⇒ 收下、原样交给上层显示。
        u if u.starts_with("error") || u.ends_with("_error") => {
            let text = json::first_text(update, &["message", "text", "description", "error"])
                .unwrap_or("");
            Some(UpdateEvent::Error {
                text: text.to_owned(),
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests;
