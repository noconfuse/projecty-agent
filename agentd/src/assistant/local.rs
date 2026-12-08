//! 内置助手的**通用工具** —— 在「这次会话的工作目录」里读文件、写文件、跑命令。
//!
//! 跟Projecty MCP 那一套（`connect_mcp_server`）是两回事：那些工具是「操作Projecty」，
//! 这些是「操作这台电脑上这个目录」。2026-10-15 用户定的边界：**读写 + 执行命令**，
//! 默认全部锚定在工作目录内；**目录外按权限档办**（`full_access` 放行、`workdir_write`
//! 要授权、`read_only` 拒），见 [`Access`] 上那张表。
//!
//! ⚠️ **没有工作目录 ⇒ 一个工具都不给**（`build_agent` 保证只在 `Some(dir)` 时调这里）：
//!    没有根就无从划边界，宁可不给，也不能让它在 agentd 自己的目录里乱动。
//!
//! 工具逻辑都写成 `*_in(root, …)` 的普通异步函数、由 `DynamicTool` 薄薄包一层 ——
//! 这样边界与行为能直接单测（不用去驱动 rig 的调度器）。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use super::prompts;
use crate::json;
use rig::message::{ToolName, ToolResultContent};
use rig::tool::{DynamicTool, ToolExecutionError, ToolOutput};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

// 路径判据与「人话大小」都收口在 `files` —— 界面右侧栏读什么、模型读什么，
// 永远是同一个集合（见 `files` 模块头）。
use crate::files::{human_size, rel_of};

/// 列目录一次最多给多少条 —— 别让一个 `node_modules` 把上下文灌满。
const LIST_MAX: usize = 200;
/// 读文件一次最多给多少**行**（不填 `lines` 时的默认，也是 `lines` 的封顶）。
const READ_MAX_LINES: usize = 2000;
/// 一次返回的字节上限 —— 行数挡不住「一行 500 KB 的压缩产物」，这条兜底。
/// 截在哪一行会照实说出来，并给回接着读的 `start_line`（不再闷头按字节切）。
const READ_MAX: usize = 200 * 1024;
/// 命令最长跑多久（到点连子进程一起收掉）。
const CMD_TIMEOUT: Duration = Duration::from_secs(120);

/// 这次执行能干多少 —— **三档**（`docs/26` §7）。
///
/// 来源三条（2026-10-23 用户拍板：三种自动化的权限**都可配**，无人值守跟着会话来）：
/// - 人在工作台里跑 ⇒ 输入框底栏那枚开关（`RunReq.full_access`，落进 `RunRecord.full_access`）；
///   开关只有两态，`false` = [`Access::WorkdirWrite`]（**默认权限**），`true` = [`Access::FullAccess`]。
/// - **定时任务 / 群机器人** ⇒ 各自配（`Job.access` / 机器人配置里的 `access`），建的时候定；
/// - **无人值守** ⇒ 承接会话的档位（`Thread.access`）——「跟着会话来，本来也是可配置的」，
///   不单独设旋钮：那条会话在界面上是什么档，自动执行就是什么档。
///
/// | access | 工作目录内 | 敏感文件（`.env` / `id_rsa` / `.pem` …） | 目录外 |
/// |---|---|---|---|
/// | `full_access` | 读写 | 不问 | 读写（不问） |
/// | `workdir_write`（默认权限） | 读写 | 要授权（无人值守 ⇒ 拒） | 要授权（无人值守 ⇒ 拒） |
/// | `read_only` | 只读（写类工具直接报错） | 拒 | 拒 |
///
/// ⚠️ 「要授权」的判据在 `approval::ensure_allowed`：有人在场是弹框问；**三种自动化
///    （定时任务 / 群机器人 / 无人值守）没人可问 ⇒ 一律拒**（2026-10-23 用户：
///    「这三种如果在各自的权限下碰到需要授权的都是拒绝就行了」）。
/// ⚠️ 它不是沙箱：`cat /etc/passwd`（文件名不在 `sensitive` 清单里）、
///    `python -c "open('…/id_rsa').read()"`（绕开文件名匹配）照样能跑 —— 防的是
///    「顺手 `cat .env`」和「被诱导直接读私钥」，不是对抗刻意绕过（后者要 OS 级
///    沙箱，是另一件事）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    /// 只读：读文件 / 列目录 / grep / glob 可以；写文件、跑命令、碰敏感文件、
    /// 出工作目录都不给（写类工具直接报错，后两项按「拒」处理）。
    ReadOnly,
    /// **默认权限**：工作目录内读写；敏感文件、目录外、删东西、丢掉未提交的改动都要授权
    /// （无人值守 ⇒ 拒）。
    WorkdirWrite,
    /// 完全访问：敏感文件不问，目录外也可读写，删东西 / 丢改动也不问。
    FullAccess,
}

impl Default for Access {
    /// 默认权限 = `workdir_write`（2026-10-23 用户：目录外 / 敏感文件要授权，
    /// 自动化里没人可问 ⇒ 拒）。
    fn default() -> Self {
        Access::WorkdirWrite
    }
}

impl Access {
    /// 存进 `RunRecord.full_access`（那是个老 bool 字段，落盘格式不动）。
    pub fn is_full(self) -> bool {
        matches!(self, Access::FullAccess)
    }

    /// 完整人话 —— 回执 / 列表 / 卡片悬停都用它。
    ///
    /// ⚠️ 「要授权」那半句必须带上：三种自动化没人守着 ⇒ 授权 = 拒绝
    ///    （2026-10-23 用户：「碰到需要授权的都是拒绝就行了」）。
    pub fn label(self) -> &'static str {
        match self {
            Access::ReadOnly => "只读（不能写文件、不能跑命令）",
            Access::WorkdirWrite => {
                "工作目录内读写，敏感文件 / 目录外 / 删东西 / 丢改动要授权（自动执行时会被拒）"
            }
            Access::FullAccess => "完全访问（敏感文件、目录外、删东西、丢改动都不问）",
        }
    }

    /// 两个字的短标签 —— 界面上那枚小 chip 用。
    pub fn short(self) -> &'static str {
        match self {
            Access::ReadOnly => "只读",
            Access::WorkdirWrite => "默认权限",
            Access::FullAccess => "完全访问",
        }
    }
}

/// 敏感文件那道门的方向 —— 读和写的档位表是同一张，只有提示词里的动词不同
/// （2026-10-29 批次13 收口：判据原来在读 / 改 / 写三处各抄了一份）。
#[derive(Clone, Copy)]
pub(super) enum SensitiveOp {
    /// 读敏感文件。`read_only` 档这条工具还开着，所以要**硬拒**。
    Read,
    /// 改 / 写敏感文件。`verb` 是确认框里那个动词（「修改」/「写入」）。
    ///
    /// ⚠️ 只读档走不到这里 —— 写类工具在 [`ToolCtx::ensure_writable`] 就先报错了。
    Write { verb: &'static str },
}

impl SensitiveOp {
    /// 审批类型 —— 同时是「不再问」记忆键的一部分（`approval::memory_key`），
    /// 这两个字面量别改，改了用户以前点过的「不再问」会失效。
    fn kind(self) -> &'static str {
        match self {
            SensitiveOp::Read => "read_sensitive",
            SensitiveOp::Write { .. } => "write_sensitive",
        }
    }

    fn verb(self) -> &'static str {
        match self {
            SensitiveOp::Read => "读取",
            SensitiveOp::Write { verb } => verb,
        }
    }
}

/// 工具执行现场：工作目录根 + 这次执行的上下文。
///
/// `status` / `run_id` 是给**授权确认**用的：AI 要碰敏感文件、或路径跑到工作目录外时，
/// 工具要把这件事挂到这次执行上、弹框等人答（见 `approval` 模块头）。
#[derive(Clone)]
pub struct ToolCtx {
    pub root: PathBuf,
    pub status: Arc<crate::status::Status>,
    pub run_id: String,
    /// **这条会话属于哪个连接**：`schedule_create` 用它把任务绑到这个连接上
    /// （一条定时任务只绑一个连接，见 `docs/26` §3）。
    pub conn: String,
    /// 文件访问档位，见 [`Access`]。
    pub access: Access,
    /// 云端写权限（docs/36）—— 跟 `access` 正交的一套，只管Projecty MCP 的写工具。
    pub cloud_access: crate::assistant::cloud_access::CloudAccess,
    /// 这条会话的 id（`im-` 开头 = 群机器人那条长期会话）。`im_fetch_history` 按它
    /// 决定要不要注册（2026-10-23 用户拍板：只有群机器人的会话才载入 IM 工具）。
    pub thread_id: Option<String>,
    /// IM 运行状态（`ask_user` 桥 / `im_fetch_history` 反查「这轮 run 是哪个群」用）。
    /// `None` = 没接 IM（普通工作台会话）。
    pub im: Option<Arc<crate::im::ImState>>,
}

impl ToolCtx {
    /// 只读档：写类工具**直接拒**，不靠提示词约束（`docs/26` §7.3）。
    ///
    /// `run_command` 在只读档下一并禁掉 —— 「只读」和「能跑任意命令」本来就互斥，
    /// 静态判断哪条命令只读是不可能的。
    ///
    /// `pub(super)`：`write_skill` / `write_memory` / `schedule_*` 不在这个模块里，
    /// 但它们是同一套权限档管的东西 —— 判据只留这一份（2026-10-28 收口）。
    pub(super) fn ensure_writable(&self, what: &str) -> Result<(), ToolExecutionError> {
        if self.access == Access::ReadOnly {
            return Err(ToolExecutionError::invalid_args(format!(
                "这条任务只有只读权限，不能{what}。要写就把权限档改成 workdir_write 或 full_access。"
            )));
        }
        Ok(())
    }

    /// 这一轮的步骤清单**现在**是什么样 —— 一行，搭在动作类工具的返回尾巴上。
    ///
    /// 为什么要搭：表是模型自己立的，立完它就一头扎进活里。2026-11-05 那轮 71 次调用只在
    /// 第 17 次发过 `set_steps`，界面挂着「0/6」而它实际做完 5 步 —— 工具描述里那句「每做完
    /// 一步就重发一次」只在它**想起**这件工具时才起作用，拦不住注意力跑回主线。
    /// 这一行不数它几次没更新、也不催（那要再引入一个阈值）：只把「我已经改了 3 个文件，
    /// 表上还写着 0/6」这个不一致摆在它每次动手都躲不开的地方 —— 不一致自己会说话。
    /// 没立过表 ⇒ 空串，一个字都不加：一句话答完的活不该看见进度。
    fn progress_line(&self) -> String {
        let steps = self.status.run_steps(&self.conn, &self.run_id);
        if steps.is_empty() {
            return String::new();
        }
        let done = steps.iter().filter(|s| s.status == "done").count();
        let cur = steps
            .iter()
            .find(|s| s.status == "doing")
            .map(|s| s.text.trim().to_owned())
            .unwrap_or_else(|| "没有标 doing 的一步".to_owned());
        format!("\n\n步骤 {done}/{} · 当前：{cur}", steps.len())
    }

    /// 动作类工具（改文件 / 写文件 / 跑命令 / 开浏览器 / 浏览器动手与自检）的返回：
    /// 工具原文 + [`progress_line`] 那一行。
    ///
    /// ⚠️ 只用在**成了**的那条路上：败了的返回是错误原文，再叠一行进度会让人分不清哪句是错。
    /// ⚠️ `set_steps` 自己的回执不走这里 —— 它已经报了「做完 X 步 / 当前」，同一件事不说两遍。
    /// 这行会跟工具原文一起进上文、也进界面那条工具行的展开：模型看到什么，记录里就留什么。
    fn with_progress(&self, text: impl Into<String>) -> ToolOutput {
        let note = self.progress_line();
        if note.is_empty() {
            return ToolOutput::text(text);
        }
        // 工具原文尾巴上那些空行先收掉：`run_command` 本来就回「…\n\n」，再叠一行会变成三段空行。
        ToolOutput::text(format!(
            "{}\n\n{}",
            text.into().trim_end(),
            note.trim_start_matches('\n')
        ))
    }

    /// 挂起等人批准 —— `(status, root, run_id)` 那三件套只在这一处拼。
    ///
    /// 判据（有人在场弹框 / 无人值守与群里直接拒 / 「不再问」放行）全在
    /// [`super::approval::ensure_allowed`]，这里只负责搬运；`kind` 是审批类型
    /// （进「不再问」的键，见 [`crate::assistant::approval`] 模块头那张清单），
    /// `key` 是对象本身（相对路径 / 命令原文），`summary` 是给人看的那一句。
    ///
    /// `pub(super)`：技能（`write_skill`）和定时任务（`schedule_privileged`）那两道门
    /// 跟通用工具那三道是同一件事 —— 别各写一份把手。
    pub(super) async fn ask(
        &self,
        kind: &str,
        key: &str,
        summary: impl Into<String>,
    ) -> Result<(), ToolExecutionError> {
        crate::assistant::approval::ensure_allowed(
            &self.status,
            &self.root,
            &self.run_id,
            kind,
            key,
            summary.into(),
        )
        .await
    }

    /// 碰到**敏感文件**怎么办 —— 读 / 改 / 写三个方向共用 [`Access`] 那张表：
    /// `full_access` 不问；`read_only` 直接拒（只有读会走到这条分支）；
    /// `workdir_write`（默认权限）问人 —— 有人在场弹框、无人值守直接拒。
    ///
    /// `asked_outside` = 越界那道门刚已经问过（确认框里带着完整路径）⇒ 不再叠第二个框。
    pub(super) async fn gate_sensitive(
        &self,
        rel: &str,
        asked_outside: bool,
        op: SensitiveOp,
    ) -> Result<(), ToolExecutionError> {
        if asked_outside || !crate::sensitive::is_sensitive(rel) {
            return Ok(());
        }
        match (self.access, op) {
            (Access::FullAccess, _) => return Ok(()),
            (Access::ReadOnly, SensitiveOp::Read) => {
                return Err(ToolExecutionError::invalid_args(format!(
                    "这条任务只有只读权限，不能读敏感文件：{rel}"
                )));
            }
            _ => {}
        }
        self.ask(op.kind(), rel, format!("{}敏感文件：{rel}", op.verb()))
            .await
    }
}

/// 造这次会话的通用工具集（调用方保证 `workdir` 存在）。
pub fn tools(
    workdir: &Path,
    status: Arc<crate::status::Status>,
    run_id: &str,
    access: Access,
    conn: &str,
    thread_id: Option<&str>,
    im: Option<&Arc<crate::im::ImState>>,
    // 联网配置（`[assistant.web]`）—— 决定注册不注册 `web_search` / `web_fetch`。
    web: &crate::config::WebSettings,
) -> Vec<DynamicTool> {
    let ctx = ToolCtx {
        root: workdir.to_path_buf(),
        status,
        run_id: run_id.to_owned(),
        conn: conn.to_owned(),
        access,
        // 通用工具（文件 / 命令）不走云端门阀，给个默认即可；真正用的是 MCP 那条 gate。
        cloud_access: crate::assistant::cloud_access::CloudAccess::default(),
        thread_id: thread_id.map(str::to_owned),
        im: im.cloned(),
    };
    let mut out = vec![
        list_dir_tool(ctx.clone()),
        read_file_tool(ctx.clone()),
        edit_file_tool(ctx.clone()),
        grep_tool(ctx.clone()),
        glob_tool(ctx.clone()),
        // 整份覆盖放在精确替换后面 —— 描述里也劝它先 edit_file（见下）。
        write_file_tool(ctx.clone()),
        run_command_tool(ctx.clone()),
        open_browser_tool(ctx.clone()),
        browser_probe_tool(ctx.clone()),
        browser_act_tool(ctx.clone()),
        // 步骤清单：跟「有没有工作目录」无关（它不碰文件），但工具集本来就一起发，
        // 而且没目录的会话也干不了长活 —— 放在基础那一组里，不给它单独的门禁。
        set_steps_tool(ctx.clone()),
    ];
    // ── 联网：搜索默认开（自有服务优先，免费通道兜底），读网页按自己的开关注册 ──
    // 两者都**不受 `Access` 影响**：它们不碰本地文件，只读档也允许
    // （「只读」说的是不能写，不是不能看）。
    if web.fetch.enabled {
        out.push(web_fetch_tool(ctx.clone(), web.fetch.clone()));
    }
    if web.search_enabled {
        out.push(web_search_tool(web.search.clone()));
    }
    // 定时任务：在对话里直接建 / 查 / 改 / 试跑 / 删（`docs/26` §6）。
    // ⚠️ 跟上面那 8 个共用同一个 `ToolCtx` —— 「不填 workdir」默认就是这次会话的目录。
    out.extend(crate::assistant::schedule_tools::tools(ctx.clone()));
    // 群机器人会话（`im-` 开头的 thread_id）才给 IM 工具（`im_fetch_history`）——
    // 普通工作台会话给了也只会回「拉不到」（2026-10-23 用户拍板）。
    if ctx
        .thread_id
        .as_deref()
        .is_some_and(|t| t.starts_with("im-"))
    {
        out.push(crate::assistant::im_tools::fetch_history_tool(ctx));
    }
    out
}

// ───────────────────────── 工具定义（薄壳：解析参数 → 调下面的纯逻辑） ─────────────────────────

/// 子代理（`search_agent`）那一套工具：**只有三件读，没有写、没有跑命令**。
///
/// 「只读」不是靠提示词劝出来的，是**工具集里根本没有那几件** —— 模型看不到入口，
/// 就不存在劝不住。权限档跟派它的那次执行**同一个**（敏感文件、目录外照样该问人），
/// 这里砍掉的只是「能改东西」这一类能力。
pub fn search_tools(ctx: ToolCtx) -> Vec<DynamicTool> {
    vec![
        list_dir_tool(ctx.clone()),
        read_file_tool(ctx.clone()),
        grep_tool(ctx),
    ]
}

/// 一张清单最多几步。**一次执行不是项目排期** —— 二十步的表在界面上读不动，
/// 超了就让它合并着重发，而不是后端悄悄截掉（悄悄截 ⇒ 界面显示 12 步、模型以为
/// 报了 20 步，两边都以为对面看见的全）。
const STEPS_CAP: usize = 12;

/// 三态之外的那些写法翻成我们的三态（模型在别家 harness 用熟了 `pending` /
/// `in_progress` / `completed`，这里认一下；**认不出来的照旧报错**，不猜成 `todo`）。
fn norm_status(raw: &str) -> Option<&'static str> {
    match raw.trim() {
        "" | "todo" | "pending" => Some("todo"),
        "doing" | "in_progress" | "working" => Some("doing"),
        "done" | "completed" | "complete" => Some("done"),
        _ => None,
    }
}

/// 把 `steps` 收成整张表：每项要有 `text`，状态只认三态，最多 [`STEPS_CAP`] 步。
///
/// ⚠️ 入参不对就**当场报错让它重发**，不悄悄丢一项、不悄悄补一项 —— 这张表之后要
///    原样画到界面上，后端替它改过的每一个字都会变成「我没写过这一步」。
fn steps_from_args(args: &Value) -> Result<Vec<crate::status::RunStep>, String> {
    let raw = json::array(args, "steps");
    if raw.len() > STEPS_CAP {
        return Err(format!(
            "清单太长（{} 步），最多 {STEPS_CAP} 步 —— 把同类的合并成一步再发一次。",
            raw.len()
        ));
    }
    let mut out = Vec::with_capacity(raw.len());
    for item in raw {
        let Some(text) = json::opt_text(item, "text")
            .map(str::trim)
            .filter(|t| !t.is_empty())
        else {
            return Err("每一步都得写 `text`（一句话说清这一步做什么）。".to_owned());
        };
        let status = match json::opt_text(item, "status") {
            Some(s) => norm_status(s)
                .ok_or_else(|| format!("不认的状态「{s}」：只能写 todo / doing / done。"))?,
            None => "todo",
        };
        out.push(crate::status::RunStep {
            text: text.to_owned(),
            status: status.to_owned(),
        });
    }
    Ok(out)
}

/// 这一轮**自己的步骤清单**（`set_steps`）—— 中栏右上角那枚「步骤」chip 画的就是它。
///
/// ⚠️ 只做观测，不做门禁：它不改权限、不拦动作、也没有「上一步没做完就不许往下走」。
/// ⚠️ 每次交**整张表**（改一步也重发整张），后端不合并 —— 一份事实源、后写赢。
/// 子代理没有这件工具（[`search_tools`] 只有三件读）：它只查一件事，没有「第几环」可报。
pub fn set_steps_tool(ctx: ToolCtx) -> DynamicTool {
    DynamicTool::new(
        ToolName::new("set_steps").expect("工具名非空"),
        prompts::DESC_SET_STEPS,
        json!({
            "type": "object",
            "properties": {
                "steps": {
                    "type": "array",
                    "maxItems": STEPS_CAP as u32,
                    "description": "整张清单，按要做的顺序；改一步也要把整张重发一遍",
                    "items": {
                        "type": "object",
                        "properties": {
                            "text": { "type": "string", "description": "这一步做什么，一句话" },
                            "status": { "type": "string", "description": "todo 还没动 / doing 正在做 / done 已做完；不填按 todo" }
                        },
                        "required": ["text"]
                    }
                }
            },
            "required": ["steps"]
        }),
        move |args: Value| {
            let ctx = ctx.clone();
            Box::pin(async move {
                let steps = match steps_from_args(&args) {
                    Ok(s) => s,
                    Err(m) => return Err(ToolExecutionError::invalid_args(m)),
                };
                ctx.status.set_run_steps(&ctx.conn, &ctx.run_id, &steps);
                if steps.is_empty() {
                    return Ok(ToolOutput::text("清单已清掉。"));
                }
                let done = steps.iter().filter(|s| s.status == "done").count();
                // 回执里点一下「有没有正在做的那一步」：只在建清单时写一次、后面不更新的
                // 那个毛病，靠这句把它自己拽回来。
                let cur = steps
                    .iter()
                    .find(|s| s.status == "doing")
                    .map(|s| s.text.clone())
                    .unwrap_or_else(|| {
                        format!(
                            "没有标 doing 的一步 —— 正在做的那一步该标上（共 {} 步）",
                            steps.len()
                        )
                    });
                Ok(ToolOutput::text(format!(
                    "已记下 {} 步，做完 {done} 步。当前：{cur}",
                    steps.len()
                )))
            })
        },
    )
}

fn list_dir_tool(ctx: ToolCtx) -> DynamicTool {
    DynamicTool::new(
        ToolName::new("list_dir").expect("工具名非空"),
        prompts::DESC_LIST_DIR,
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "相对工作目录的路径，不填 = 工作目录本身" }
            }
        }),
        move |args: Value| {
            let ctx = ctx.clone();
            Box::pin(async move {
                let root = ctx.root.clone();
                let rel = json::text(&args, "path");
                let ok_outside = gate_outside(&ctx, rel).await?;
                list_dir_in(&root, rel, ok_outside.as_deref())
                    .await
                    .map(ToolOutput::text)
            })
        },
    )
}

fn read_file_tool(ctx: ToolCtx) -> DynamicTool {
    DynamicTool::new(
        ToolName::new("read_file").expect("工具名非空"),
        prompts::DESC_READ_FILE,
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "相对工作目录的文件路径" },
                "start_line": { "type": "integer", "description": "从第几行开始读（从 1 数）；不填 = 从第 1 行" },
                "lines": { "type": "integer", "description": "读多少行，默认 2000" }
            },
            "required": ["path"]
        }),
        move |args: Value| {
            let ctx = ctx.clone();
            Box::pin(async move {
                let root = ctx.root.clone();
                let rel = json::text(&args, "path");
                // 越界先问 —— 提示里带着完整路径，问过就不再叠一个「敏感文件」的框。
                let ok_outside = gate_outside(&ctx, rel).await?;
                // 敏感文件（`.env` / `*.pem` / `id_rsa`…）按档位办（2026-10-23 用户）：
                // 判据在 [`ToolCtx::gate_sensitive`]，三个方向共用一份。
                ctx.gate_sensitive(rel, ok_outside.is_some(), SensitiveOp::Read)
                    .await?;
                // 图片：直接把图本身放进工具结果（多模态），不走文本那条路。
                // 2026-11-10 用户：「我没有看图片的工具，read_file 读不了二进制」——
                // 模型已经在用 read_file 了，就别逼它先学会另一个工具名。
                if let Some(out) = read_media_in(&root, rel, ok_outside.as_deref()).await? {
                    return Ok(out);
                }
                // 没填 = 0，用 0 当「不限制这一头」的哨兵（`json::num` 只给默认值，不分「没填」）。
                let start = json::num(&args, "start_line", 0) as usize;
                let count = json::num(&args, "lines", 0) as usize;
                read_file_in(
                    &root,
                    rel,
                    (start > 0).then_some(start),
                    (count > 0).then_some(count),
                    ok_outside.as_deref(),
                )
                .await
                .map(ToolOutput::text)
            })
        },
    )
}

/// `edit_file` 的成功返回：JSON 字符串。
///
/// 对话流那张「变更卡片」的对比是从这里抠的（`status::extract_diff`）——
/// 给人看的「已换掉 N 处」那种句子它解析不了，卡片就永远没有 diff。
fn edit_result_text(replaced: usize, diff: &str) -> String {
    json!({ "replaced": replaced, "diff": diff }).to_string()
}

fn edit_file_tool(ctx: ToolCtx) -> DynamicTool {
    DynamicTool::new(
        ToolName::new("edit_file").expect("工具名非空"),
        prompts::DESC_EDIT_FILE,
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "相对工作目录的文件路径" },
                "old_string": { "type": "string", "description": "要被换掉的**原样**文字，跟文件里一字不差（缩进也要一样）" },
                "new_string": { "type": "string", "description": "换成的文字" },
                "replace_all": { "type": "boolean", "description": "确实要把每一处全换掉才传 true（默认 false = 只允许唯一命中）" }
            },
            "required": ["path", "old_string", "new_string"]
        }),
        move |args: Value| {
            let ctx = ctx.clone();
            Box::pin(async move {
                let root = ctx.root.clone();
                let rel = json::text(&args, "path");
                let old = json::text(&args, "old_string");
                let new = json::text(&args, "new_string");
                let all = json::flag(&args, "replace_all", false);
                ctx.ensure_writable("改文件")?;
                // 文件编辑**不再挂起等确认**（2026-10-17 用户拍板）：兜底是「每轮开始前的
                // 工作区快照 + 界面上的撤回」，见 `crate::snapshot` 与 `approval` 模块头。
                // 越界先问 —— 提示里带着完整路径，问过就不再叠一个「敏感文件」的框。
                let ok_outside = gate_outside(&ctx, rel).await?;
                // ⚠️ 例外：**敏感文件**要问 —— 改 `.env` 等于改密钥，不能和改代码同档。
                ctx.gate_sensitive(
                    rel,
                    ok_outside.is_some(),
                    SensitiveOp::Write { verb: "修改" },
                )
                .await?;
                let r = crate::assistant::edit::apply_edit(
                    &root,
                    rel,
                    old,
                    new,
                    all,
                    ok_outside.as_deref(),
                )
                .await?;
                Ok(ctx.with_progress(edit_result_text(r.replaced, &r.diff)))
            })
        },
    )
}

fn grep_tool(ctx: ToolCtx) -> DynamicTool {
    DynamicTool::new(
        ToolName::new("grep").expect("工具名非空"),
        prompts::DESC_GREP,
        json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string", "description": "正则表达式，例如 `fn\\s+grep`" },
                "path": { "type": "string", "description": "在哪个子目录里搜（相对路径），不填 = 整个工作目录" },
                "glob": { "type": "string", "description": "只搜这类文件，例如 *.rs 或 src/**/*.ts" },
                "ignore_case": { "type": "boolean", "description": "忽略大小写，默认 true" },
                "max_results": { "type": "integer", "description": "最多回多少条，默认 100，最大 500" }
            },
            "required": ["pattern"]
        }),
        move |args: Value| {
            let ctx = ctx.clone();
            Box::pin(async move {
                let root = ctx.root.clone();
                let pattern = json::text(&args, "pattern");
                let sub = json::text(&args, "path");
                let glob = json::opt_text(&args, "glob");
                let ic = json::flag(&args, "ignore_case", true);
                let max = json::num(&args, "max_results", 100) as usize;
                let ok_outside = gate_outside(&ctx, sub).await?;
                crate::assistant::edit::grep_in(
                    &root,
                    sub,
                    pattern,
                    glob,
                    ic,
                    max,
                    ctx.access.is_full(),
                    ok_outside.as_deref(),
                )
                .await
                .map(ToolOutput::text)
            })
        },
    )
}

fn glob_tool(ctx: ToolCtx) -> DynamicTool {
    DynamicTool::new(
        ToolName::new("glob").expect("工具名非空"),
        prompts::DESC_GLOB,
        json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string", "description": "文件名模式，例如 **/*.rs" },
                "path": { "type": "string", "description": "从哪个子目录开始找（相对路径），不填 = 整个工作目录" }
            },
            "required": ["pattern"]
        }),
        move |args: Value| {
            let ctx = ctx.clone();
            Box::pin(async move {
                let root = ctx.root.clone();
                let pattern = json::text(&args, "pattern");
                let sub = json::text(&args, "path");
                let ok_outside = gate_outside(&ctx, sub).await?;
                crate::assistant::edit::glob_in(&root, sub, pattern, ok_outside.as_deref())
                    .await
                    .map(ToolOutput::text)
            })
        },
    )
}

fn write_file_tool(ctx: ToolCtx) -> DynamicTool {
    DynamicTool::new(
        ToolName::new("write_file").expect("工具名非空"),
        prompts::DESC_WRITE_FILE,
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "相对工作目录的文件路径" },
                "content": { "type": "string", "description": "要写入的完整内容" }
            },
            "required": ["path", "content"]
        }),
        move |args: Value| {
            let ctx = ctx.clone();
            Box::pin(async move {
                let root = ctx.root.clone();
                let rel = json::text(&args, "path");
                let content = json::text(&args, "content");
                ctx.ensure_writable("写文件")?;
                // 越界先问 —— 提示里带着完整路径，问过就不再叠一个「敏感文件」的框。
                let ok_outside = gate_outside(&ctx, rel).await?;
                // 同 edit_file：不再确认，靠快照 + 撤回兜底 —— 敏感文件除外。
                ctx.gate_sensitive(
                    rel,
                    ok_outside.is_some(),
                    SensitiveOp::Write { verb: "写入" },
                )
                .await?;
                write_file_in(&root, rel, content, ok_outside.as_deref())
                    .await
                    .map(|t| ctx.with_progress(t))
            })
        },
    )
}

/// 默认权限下，这条命令要不要先问人。返回确认框那**一整句**，`None` = 直接跑。
///
/// 只有 `workdir_write`（默认权限）问：`full_access` 是用户自己把底栏那枚开关拨到「完全访问」，
/// `read_only` 连命令都跑不了（[`ToolCtx::ensure_writable`] 先拒）。**有人在场 ⇒ 弹框；
/// 无人值守 / 群里没人能批 ⇒ 同一个门直接拒**（分叉在 `approval::ensure_allowed` 里，判据只一份）。
///
/// 措辞和判据都不在这里 —— 收在 [`crate::assistant::approval::run_command_summary`]，
/// 工具说明 `DESC_RUN_COMMAND` 举的例子共用它（一处改了另一处会被测试钉住）。
fn run_command_ask(
    access: Access,
    root: &std::path::Path,
    scratch: &std::path::Path,
    cmd: &str,
) -> Option<String> {
    if access != Access::WorkdirWrite {
        return None;
    }
    crate::assistant::approval::run_command_summary(root, scratch, cmd)
}

fn run_command_tool(ctx: ToolCtx) -> DynamicTool {
    DynamicTool::new(
        ToolName::new("run_command").expect("工具名非空"),
        prompts::DESC_RUN_COMMAND,
        json!({
            "type": "object",
            "properties": {
                "command": { "type": "string", "description": "要执行的命令，例如 `cargo test -p projecty-agentd`" },
                "background": { "type": "boolean", "description": "只给**不会自己退出**的命令传 true（dev server / watch / headless Chrome 这类常驻的）：起完立刻返回，在「后台任务」里看输出或停掉。会退出的命令（构建 / 测试 / 搜索）保持默认 false，等它退出并回退出码。跟命令快慢无关，别按「可能耗时长」来选。" }
            },
            "required": ["command"]
        }),
        move |args: Value| {
            let ctx = ctx.clone();
            Box::pin(async move {
                let root = ctx.root.clone();
                let command = json::text(&args, "command");
                ctx.ensure_writable("执行命令")?;
                // 命令「危不危险」不猜（2026-10-17 去掉只读白名单，见 `approval` 模块头），
                // 但三件事要先问过人：**碰到敏感文件**（否则 `cat .env` 就是绕开 read_file
                // 的后门）、**要删东西**、**要丢掉未提交的改动**（2026-11-06 用户两次拍板；
                // 无人值守走同一个门 ⇒ 直接拒）。
                // 自己的会话临时目录（`scratch::session_dir`）：在里面删东西不该弹框。
                let scene = ctx.thread_id.as_deref().unwrap_or(ctx.run_id.as_str());
                let scratch = crate::scratch::session_dir(scene);
                if let Some(summary) = run_command_ask(ctx.access, &root, &scratch, command) {
                    ctx.ask("run_command", command, summary).await?;
                }
                let bg = json::flag(&args, "background", false);
                run_command_in(&root, command, bg)
                    .await
                    .map(|t| ctx.with_progress(t))
            })
        },
    )
}

/// 读一个网页的正文（`web_fetch`）。
///
/// 实现在 `assistant::web`（纯逻辑可单测）；这里只做「参数 → 错误种类」的映射：
/// 地址不合法 / 指向内网 ⇒ `invalid_args`（模型该改参数），
/// 连不上 / 非 2xx / 类型不支持 ⇒ `other`（模型该换路子）。
///
/// `cfg` 是**这次生效**的读网页配置 —— 开没开在 `tools` 里已经判过了，
/// 这里只用得上 Reader 那两项（绕不绕 Reader、拿什么 key）。
fn web_fetch_tool(_ctx: ToolCtx, cfg: crate::config::FetchSettings) -> DynamicTool {
    DynamicTool::new(
        ToolName::new("web_fetch").expect("工具名非空"),
        prompts::DESC_WEB_FETCH,
        json!({
            "type": "object",
            "properties": {
                "url": { "type": "string", "description": "要读的网页地址（http / https），例如 `https://doc.rust-lang.org/std/vec/struct.Vec.html`" }
            },
            "required": ["url"]
        }),
        move |args: Value| {
            let cfg = cfg.clone();
            Box::pin(async move {
                let url = json::text(&args, "url");
                match crate::assistant::web::fetch_with(&cfg, url).await {
                    Ok(text) => Ok(ToolOutput::text(text)),
                    Err(e) => Err(match e {
                        crate::assistant::web::FetchError::BadUrl(m) => {
                            ToolExecutionError::invalid_args(m)
                        }
                        crate::assistant::web::FetchError::Failed(m) => {
                            ToolExecutionError::other(m)
                        }
                    }),
                }
            })
        },
    )
}

/// 搜网页（`web_search`）—— 默认就有，没配自己的服务时走免费通道。
///
/// 为什么工具描述里要强调「搜到了要再 `web_fetch` 抓原文」：搜索结果只是标题 +
/// 两三行摘要，拿它当答案就是让模型照着二手转述编 —— 真要看内容必须抓原文。
fn web_search_tool(cfg: Option<crate::config::SearchSettings>) -> DynamicTool {
    DynamicTool::new(
        ToolName::new("web_search").expect("工具名非空"),
        prompts::DESC_WEB_SEARCH,
        json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "搜索词。一句话或几个关键词都行，别把整段需求或 URL 塞进来" }
            },
            "required": ["query"]
        }),
        move |args: Value| {
            let cfg = cfg.clone();
            Box::pin(async move {
                let q = json::text(&args, "query");
                match crate::assistant::web::search(cfg.as_ref(), q).await {
                    Ok(text) => Ok(ToolOutput::text(text)),
                    Err(e) => Err(match e {
                        crate::assistant::web::FetchError::BadUrl(m) => {
                            ToolExecutionError::invalid_args(m)
                        }
                        crate::assistant::web::FetchError::Failed(m) => {
                            ToolExecutionError::other(m)
                        }
                    }),
                }
            })
        },
    )
}

/// 在工作台右侧的浏览器面板里打开一个地址。
///
/// ⚠️ **只有「前端页面」才该开**：起了 dev server（vite / next / 一个能看的网页）→ 开；
///    纯后端 API（flask / fastapi / 一个只回 JSON 的服务）→ **别开**，浏览器打开一片空白没意义。
///    这条判断只有 agent 自己做得准（它知道起的是什么），所以做成工具由它主动调 ——
///    后端不扫命令输出瞎猜（2026-10-19 拆掉了 `find_local_url` 自动顶出那套）。
fn open_browser_tool(ctx: ToolCtx) -> DynamicTool {
    DynamicTool::new(
        ToolName::new("open_browser").expect("工具名非空"),
        prompts::DESC_OPEN_BROWSER,
        json!({
            "type": "object",
            "properties": {
                "url": { "type": "string", "description": "要打开的地址，例如 `http://localhost:5173`。可以是任意 http(s) 地址，不限本机。" }
            },
            "required": ["url"]
        }),
        move |args: Value| {
            let ctx = ctx.clone();
            Box::pin(async move {
                let url = json::text(&args, "url");
                open_browser_in(&ctx.status, url).map(|t| ctx.with_progress(t))
            })
        },
    )
}

// ───────────────────────── browser_probe / browser_act ─────────────────────────

/// 等界面回话的上限。比界面那侧的 12s 长 —— **让界面先判超时**，它才知道页面到底怎么了；
/// 这里只是兜底，别让一轮执行挂在一个不回来的 tab 上。
const GUI_WAIT: Duration = Duration::from_secs(25);

/// 右侧浏览器那一问一答的**共同通道**：挂单 → 等回话 → 没人应答就撤单并把原因还给模型。
///
/// ⚠️ 本进程**读不到那个 iframe**：它是跨域的，而且桌面端的内嵌浏览器没有 CDP 那样的调试通道
///    （2026-11-01 用户拍板走原生注入，不引无头浏览器）。所以两条工具（`browser_probe` 读、
///    `browser_act` 动）都走这里：命令挂进 `Status::browser_cmds`，界面（SPA → `BrowserPanel`）
///    经探针脚本执行，结果由 `POST /api/browser/resolve` 送回这个 oneshot。
///    逻辑跟 `ask_user` 同一套，失败说法也只留这一份。
async fn gui_roundtrip(
    ctx: &ToolCtx,
    action: &str,
    selector: &str,
    value: &str,
    url: &str,
) -> Result<String, ToolExecutionError> {
    let (id, rx) = ctx
        .status
        .request_browser_cmd(&ctx.run_id, action, selector, value, url);
    match crate::assistant::approval::wait_reply(&ctx.status, &ctx.run_id, rx, Some(GUI_WAIT)).await {
        Some(text) => Ok(text),
        None => {
            ctx.status.cancel_browser_cmd(&id);
            Err(ToolExecutionError::other(format!(
                "右侧浏览器没有回话（{id}）。\
                 多半是这一页现在没在右侧开着 —— 先 `open_browser` 打开 {url}，\
                 等页面出来再试；外网地址不开放，只能取本机 / 内网的页面。"
            )))
        }
    }
}

/// 一次 `check` 最多带几条判定（见 [`checks_payload`]）。
///
/// 这条工具的全部理由是「一次模型往返验完一批」；二十条已经盖得住一份验收清单，再多就
/// 该把同类判据合并 —— 而且回话越长，结论越容易被现场细节埋掉。
const CHECKS_CAP: usize = 20;

/// 一条判定 = 「在哪」（`sel`）+ 至少一个「该是什么样」（这些判据键）。整页只有一条
/// `errors_max` 时可以不给 `sel`。
const CHECK_KEYS: &[&str] = &[
    "sel",
    "present",
    "count",
    "text",
    "value",
    "style",
    "visible",
    "errors_max",
];
const CHECK_JUDGMENTS: &[&str] = &[
    "present",
    "count",
    "text",
    "value",
    "style",
    "visible",
    "errors_max",
];

/// 校验 `checks` 并原样序列化成一串，交给页面里的探针跑（判据本身在探针那边，见
/// `assets/browser-probe.js`）。
///
/// ⚠️ 入参不对就**当场报错**，不悄悄丢一条、不悄悄补一条：回话里那条 `第 n 项` 要对得上
///    它发出去的顺序，漏一项模型就会把「没过」读成「没验」。
/// ⚠️ 这一串走的是指令通道里 `value` 那一格：通道只有 `action` / `selector` / `value` 三个
///    字段（`Status::BrowserCmd` → 前端 `BrowserPanel` → 探针），为 check 加第四个字段要动
///    三处，而 check 用得上的就是「带一份结构化的东西」这一件事。
fn checks_payload(args: &Value) -> Result<String, ToolExecutionError> {
    let raw = json::array(args, "checks");
    if raw.is_empty() {
        return Err(ToolExecutionError::invalid_args(
            "`check` 要带 `checks`：至少一条判定（`sel` + 一个判据，例如 `{\"sel\":\"#save\",\"present\":true}`）。",
        ));
    }
    if raw.len() > CHECKS_CAP {
        return Err(ToolExecutionError::invalid_args(format!(
            "checks 太长（{} 条），一次最多 {CHECKS_CAP} 条 —— 把同类判据合并，或者分两批验。",
            raw.len()
        )));
    }
    let mut out = Vec::with_capacity(raw.len());
    for (i, item) in raw.iter().enumerate() {
        let n = i + 1;
        let Some(obj) = item.as_object() else {
            return Err(ToolExecutionError::invalid_args(format!(
                "checks 第 {n} 条不是对象：要写成 `{{\"sel\":\"#save\",\"present\":true}}` 这样。"
            )));
        };
        if let Some(k) = obj.keys().find(|k| !CHECK_KEYS.contains(&k.as_str())) {
            return Err(ToolExecutionError::invalid_args(format!(
                "checks 第 {n} 条里有不认的键「{k}」。只认：{}。",
                CHECK_KEYS.join(" / ")
            )));
        }
        if !CHECK_JUDGMENTS.iter().any(|k| obj.contains_key(*k)) {
            return Err(ToolExecutionError::invalid_args(format!(
                "checks 第 {n} 条只写了在哪，没写该是什么样：至少要带一个判据（{}）。",
                CHECK_JUDGMENTS.join(" / ")
            )));
        }
        // 类型在这里就判掉：探针那边拿到的是它自己写的形状，报错回不到第几条。
        for key in ["present", "visible"] {
            if let Some(v) = obj.get(key)
                && !v.is_boolean()
            {
                return Err(ToolExecutionError::invalid_args(format!(
                    "checks 第 {n} 条的 `{key}` 要写 true / false，收到的是 `{v}`。"
                )));
            }
        }
        for key in ["count", "errors_max"] {
            if let Some(v) = obj.get(key)
                && !v.is_u64()
            {
                return Err(ToolExecutionError::invalid_args(format!(
                    "checks 第 {n} 条的 `{key}` 要写非负整数（命中几个 / 报错几条），收到的是 `{v}`。"
                )));
            }
        }
        for key in ["text", "value"] {
            if let Some(v) = obj.get(key)
                && !v.is_string()
            {
                return Err(ToolExecutionError::invalid_args(format!(
                    "checks 第 {n} 条的 `{key}` 要写一串文本，收到的是 `{v}`。"
                )));
            }
        }
        // `value: ""` **是**一条判定（「这一格清空了没」），`text: ""` 不是 —— 任何文本都「含」空串，
        // 那条永远过，等于没验。
        if let Some(v) = obj.get("text").and_then(|v| v.as_str())
            && v.trim().is_empty()
        {
            return Err(ToolExecutionError::invalid_args(format!(
                "checks 第 {n} 条的 `text` 是空的：要写「该含哪几个字」，例如 `{{\"sel\":\"h2\",\"text\":\"已保存\"}}`。"
            )));
        }
        if let Some(v) = obj.get("style") {
            let ok = v.as_object().is_some_and(|m| {
                !m.is_empty()
                    && m.values()
                        .all(|x| x.is_string() || x.is_number() || x.is_boolean())
            });
            if !ok {
                return Err(ToolExecutionError::invalid_args(format!(
                    "checks 第 {n} 条的 `style` 要写成非空的「属性: 期望值」，例如 `{{\"display\":\"flex\"}}`。"
                )));
            }
        }
        let sel = json::opt_text(item, "sel").unwrap_or("").trim();
        if sel.is_empty() && !obj.contains_key("errors_max") {
            return Err(ToolExecutionError::invalid_args(format!(
                "checks 第 {n} 条没有 `sel`：除了整页的 `errors_max`，每条判定都要指一个 CSS 选择器。"
            )));
        }
        // 只把 `sel` 抹掉首尾空白，其余原样带过去（改一个字节都会让「第 n 条」对不上）。
        let mut one = obj.clone();
        if obj.contains_key("sel") {
            one.insert("sel".to_owned(), Value::String(sel.to_owned()));
        }
        out.push(Value::Object(one));
    }
    serde_json::to_string(&out).map_err(|e| {
        ToolExecutionError::invalid_args(format!("checks 编不成一条指令（这轮没发出去）：{e}"))
    })
}

/// 从右侧浏览器那一页取一份事实（盒 / 样式 / 报错 / 一组断言）—— 见 `prompts::DESC_BROWSER_PROBE`。
fn browser_probe_tool(ctx: ToolCtx) -> DynamicTool {
    DynamicTool::new(
        ToolName::new("browser_probe").expect("工具名非空"),
        prompts::DESC_BROWSER_PROBE,
        json!({
            "type": "object",
            "properties": {
                "url": { "type": "string", "description": "要取的那一页，必须**就是右侧浏览器里开着的地址**（一般是刚 `open_browser` 的那个）。" },
                "action": { "type": "string", "enum": ["inspect", "list", "console", "check"], "description": "`inspect`=按选择器取一份元素档案；`list`=这个选择器命中什么；`console`=读页面报错；`check`=一次验一组断言（要验好几样就用它，别一条条 `inspect`）。" },
                "selector": { "type": "string", "description": "CSS 选择器，例如 `#save-btn`、`.card > h2`。`inspect` / `list` 必填；`console` / `check` 不用填。" },
                "checks": {
                    "type": "array",
                    "maxItems": CHECKS_CAP as u32,
                    "description": "`check` 要带的判定，一次最多 20 条；每条 = `sel`（在哪）+ 至少一个判据，页面里跑完，回话只报「几条过、哪几条没过 + 那几条的现场」。",
                    "items": {
                        "type": "object",
                        "properties": {
                            "sel": { "type": "string", "description": "CSS 选择器；除 `errors_max` 外每条必填。" },
                            "present": { "type": "boolean", "description": "true=这个选择器要命中；false=必须一个都命中不了（弹窗关掉了就验 false）。" },
                            "count": { "type": "integer", "description": "命中数量正好等于几（非负整数）。" },
                            "text": { "type": "string", "description": "第一个命中的可见文本**包含**这段（首尾空白和换行不算，超长会被裁）。" },
                            "value": { "type": "string", "description": "输入框 / textarea / 可编辑区当前的值**等于**这串（传空串=必须是空的）。" },
                            "style": { "type": "object", "description": "计算样式逐项相等，例如 `{\"display\":\"flex\",\"position\":\"fixed\"}`；写 `background-color` 或 `backgroundColor` 都认。" },
                            "visible": { "type": "boolean", "description": "true=看得见（盒子有尺寸、display 不是 none、visibility 不是 hidden、opacity>0）；false=不该占地方。" },
                            "errors_max": { "type": "integer", "description": "整页攒下的报错不超过几条（0=一条都不许有）；这条不用 `sel`。" }
                        }
                    }
                }
            },
            "required": ["url", "action"]
        }),
        move |args: Value| {
            let ctx = ctx.clone();
            Box::pin(async move {
                browser_probe_in(&ctx, &args)
                    .await
                    .map(|t| ctx.with_progress(t))
            })
        },
    )
}

/// `browser_probe` 那一次调用**全部校验都在挂单之前**：地址、动作、选择器、判定表，
/// 任一样不对就当场回错 —— 往队列里丢一条界面根本不该执行的活，模型只能等满 25 秒。
async fn browser_probe_in(ctx: &ToolCtx, args: &Value) -> Result<String, ToolExecutionError> {
    let url = require_http_url(json::text(args, "url"))?;
    let action = json::text(args, "action").trim();
    if !matches!(action, "inspect" | "list" | "console" | "check") {
        return Err(ToolExecutionError::invalid_args(format!(
            "action 只认 inspect / list / console / check，收到的是：{action}"
        )));
    }
    let selector = json::text(args, "selector").trim();
    if action != "console" && action != "check" && selector.is_empty() {
        return Err(ToolExecutionError::invalid_args(format!(
            "`{action}` 需要 selector（CSS 选择器，例如 `#save-btn`）"
        )));
    }
    // 判定整份走 `value` 那一格（理由见 [`checks_payload`]）；其余动作这格是空的。
    let checks = if action == "check" {
        checks_payload(args)?
    } else {
        String::new()
    };
    gui_roundtrip(ctx, action, selector, &checks, url).await
}

/// 在右侧浏览器那一页上做一个动作 —— 见 `prompts::DESC_BROWSER_ACT`。
fn browser_act_tool(ctx: ToolCtx) -> DynamicTool {
    DynamicTool::new(
        ToolName::new("browser_act").expect("工具名非空"),
        prompts::DESC_BROWSER_ACT,
        json!({
            "type": "object",
            "properties": {
                "url": { "type": "string", "description": "要动的那一页，必须**就是右侧浏览器里开着的地址**（一般是刚 `open_browser` 的那个）。" },
                "action": { "type": "string", "enum": ["click", "fill", "press", "scroll", "reload"], "description": "`click`=点它；`fill`=往里写字；`press`=敲一个键；`scroll`=滚进视野；`reload`=重新加载这一页。" },
                "selector": { "type": "string", "description": "CSS 选择器，例如 `#save-btn`。`click` / `fill` / `scroll` 必填；`press` 可以不填（不填就敲在当前正聚焦的元素上）；`reload` 不用填。" },
                "value": { "type": "string", "description": "`fill` = 要写进去的文本（传空串就是清空）；`press` = 按键名，例如 `Enter` / `Escape` / `ArrowDown`；`click` / `scroll` / `reload` 不用填。" }
            },
            "required": ["url", "action"]
        }),
        move |args: Value| {
            let ctx = ctx.clone();
            Box::pin(async move {
                let url = json::text(&args, "url");
                let action = json::text(&args, "action");
                let selector = json::text(&args, "selector");
                let value = json::text(&args, "value");
                browser_act_in(&ctx, url, action, selector, value)
                    .await
                    .map(|t| ctx.with_progress(t))
            })
        },
    )
}

async fn browser_act_in(
    ctx: &ToolCtx,
    url: &str,
    action: &str,
    selector: &str,
    value: &str,
) -> Result<String, ToolExecutionError> {
    let url = require_http_url(url)?;
    let action = action.trim();
    if !matches!(action, "click" | "fill" | "press" | "scroll" | "reload") {
        return Err(ToolExecutionError::invalid_args(format!(
            "action 只认 click / fill / press / scroll / reload，收到的是：{action}"
        )));
    }
    let selector = selector.trim();
    let value = value.trim();
    // `press` 没有按键名就什么也不是；`fill` 的空串是「清空这一格」，是有意的一动作。
    if action == "press" && value.is_empty() {
        return Err(ToolExecutionError::invalid_args(
            "press 需要 value（按键名，例如 `Enter` / `Escape` / `ArrowDown`）",
        ));
    }
    // `reload` 整页就一个目标，两格都不占。
    if action != "press" && action != "reload" && selector.is_empty() {
        return Err(ToolExecutionError::invalid_args(format!(
            "`{action}` 需要 selector（CSS 选择器，例如 `#save-btn`）"
        )));
    }
    gui_roundtrip(ctx, action, selector, value, url).await
}

// ───────────────────────── 纯逻辑（可单测） ─────────────────────────
/// 校验地址、推进待打开队列。**只有前端页面才该走到这**（判据写在工具描述里，靠 agent 自己把守）。
fn open_browser_in(
    status: &crate::status::Status,
    url: &str,
) -> Result<String, ToolExecutionError> {
    let url = require_http_url(url)?;
    status.push_web_url(url);
    Ok(format!(
        "已让右侧浏览器面板打开 {url}（它跟着下一次界面刷新出现）。"
    ))
}

/// `http(s)://` 前缀 + 非空 —— 右侧浏览器那三条工具（`open_browser` / `browser_probe` /
/// `browser_act`）对地址的同一套要求，判据只留一份（2026-11-01）。返回去掉首尾空白的原文。
fn require_http_url(url: &str) -> Result<&str, ToolExecutionError> {
    let url = url.trim();
    if url.is_empty() {
        return Err(ToolExecutionError::invalid_args("url 不能为空"));
    }
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(ToolExecutionError::invalid_args(format!(
            "url 要带 http(s):// 前缀，收到的是：{url}"
        )));
    }
    Ok(url)
}

/// 把模型给的相对路径锚进工作目录。**越界一律拒**（绝对路径 / `..` 爬出去）。
///
/// ⚠️ 判据只有一条：转调 `files::resolve`。界面右侧栏能读什么、模型能读什么，
///    永远是同一个集合 —— 不是各写一份。
fn safe_join(root: &Path, rel: &str) -> Result<PathBuf, ToolExecutionError> {
    crate::files::resolve(root, rel).map_err(ToolExecutionError::invalid_args)
}

/// 已经问过人的越界路径直接用它；没问过就按正常判据锚。
fn join_with(
    root: &Path,
    rel: &str,
    ok_outside: Option<&Path>,
) -> Result<PathBuf, ToolExecutionError> {
    match ok_outside {
        Some(p) => Ok(p.to_path_buf()),
        None => safe_join(root, rel),
    }
}

/// 路径在工作目录外怎么办 —— **按权限档分流**（2026-10-23 用户拍板）：
///
/// - `full_access`：直接放行，回一个能用的绝对路径（「full_access 也是支持目录外读写的」）；
/// - `workdir_write`（默认）：**要授权** —— 有人在场弹框问，无人值守没人可问 ⇒ 拒；
///   唯一例外是本机的**调试目录**（`scratch` 模块）：它由我们建、只在临时盘、7 天必清，
///   拿它当「目录外」反复问一遍不值钱（2026-11-06 用户拍板开这一条例外）。
/// - `read_only`：硬拒，问都不问 —— 调试目录也是写，照拒。
///
/// 放行了才给 `Some(绝对路径)`；`None` = 路径在界内，按正常判据锚。
async fn gate_outside(ctx: &ToolCtx, rel: &str) -> Result<Option<PathBuf>, ToolExecutionError> {
    match crate::files::locate(&ctx.root, rel).map_err(ToolExecutionError::invalid_args)? {
        crate::files::Located::Inside(_) => Ok(None),
        crate::files::Located::Outside(p) => match ctx.access {
            Access::FullAccess => Ok(Some(p)),
            Access::ReadOnly => Err(ToolExecutionError::invalid_args(format!(
                "这条任务只有只读权限，不能访问工作目录之外：{}",
                p.display()
            ))),
            Access::WorkdirWrite if crate::scratch::owns(&p) => Ok(Some(p)),
            Access::WorkdirWrite => {
                let shown = p.display().to_string();
                ctx.ask(
                    "outside_workdir",
                    &shown,
                    format!("访问工作目录之外：{shown}"),
                )
                .await?;
                Ok(Some(p))
            }
        },
    }
}

pub async fn list_dir_in(
    root: &Path,
    rel: &str,
    ok_outside: Option<&Path>,
) -> Result<String, ToolExecutionError> {
    let dir = join_with(root, rel, ok_outside)?;
    let mut rd = tokio::fs::read_dir(&dir).await.map_err(|e| {
        ToolExecutionError::other(format!("读不了这个目录（{}）：{e}", rel_of(root, &dir)))
    })?;

    // 先全收进来再排序：目录在前、然后按名字 —— 顺序稳定，模型才好接着引用。
    let mut rows: Vec<(bool, String, u64)> = Vec::new();
    let mut more = false;
    while let Some(ent) = rd
        .next_entry()
        .await
        .map_err(|e| ToolExecutionError::other(format!("读目录读一半失败了：{e}")))?
    {
        if rows.len() >= LIST_MAX {
            more = true;
            break;
        }
        let name = ent.file_name().to_string_lossy().to_string();
        // 隐藏文件（.git 之类）照样列出来 —— 用户自己看得见，模型也该看得见。
        let meta = match ent.metadata().await {
            Ok(m) => m,
            Err(_) => continue, // 断链的软链之类：跳过，别让一条坏条目毁掉整个列表
        };
        rows.push((
            meta.is_dir(),
            name,
            if meta.is_dir() { 0 } else { meta.len() },
        ));
    }
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let where_ = if rel.trim().is_empty() {
        "."
    } else {
        rel.trim()
    };
    let mut out = format!("{}（{} 项）\n", where_, rows.len());
    for (is_dir, name, size) in &rows {
        if *is_dir {
            out.push_str(&format!("  {name}/\n"));
        } else {
            out.push_str(&format!("  {name}  ({})\n", human_size(*size)));
        }
    }
    if more {
        out.push_str(&format!("（还有更多，只列了前 {LIST_MAX} 项）\n"));
    }
    Ok(out)
}

/// 按行范围裁一份文本，并**照实说给了哪几行、还剩多少**。
///
/// 为什么按行、不按字节：按字节切会把「这文件其实还有多少没看到」糊掉 —— 模型拿到
/// 前 200 KB 就以为读完了，据此下结论（和上下文压缩那边「正文按头截、结论先丢」
/// 是同一个坑，2026-11-04 用户拍板修掉）。这里每一句都是能核对的事实：
/// 共几行、这次给了第几到第几行、从哪一行接着读。
///
/// `label` 只是措辞差别：纯文本叫「内容」，docx/xlsx 抽出来的叫「正文」。
fn slice_lines(
    name: &str,
    label: &str,
    text: &str,
    start_line: Option<usize>,
    lines: Option<usize>,
) -> Result<String, ToolExecutionError> {
    let all: Vec<&str> = text.lines().collect();
    let total = all.len();
    if total == 0 {
        return Ok(format!("{name} 是空文件（0 行）。"));
    }
    let from = start_line.unwrap_or(1).max(1);
    if from > total {
        return Err(ToolExecutionError::invalid_args(format!(
            "{name} 一共只有 {total} 行，没有第 {from} 行。"
        )));
    }
    let want = lines.unwrap_or(READ_MAX_LINES).clamp(1, READ_MAX_LINES);
    let mut body = String::new();
    let mut bytes = 0usize;
    let mut shown = 0usize;
    let mut cut_by_bytes = false;
    for line in &all[from - 1..] {
        if shown == want {
            break;
        }
        let cost = line.len() + 1;
        if shown > 0 && bytes + cost > READ_MAX {
            cut_by_bytes = true;
            break;
        }
        // 一行就能超上限（压缩产物、base64 那种）：这一行也按字节裁，并且**说清是这一行
        // 本身被裁** —— 不这么挡的话，一行 50 MB 就能整份灌进上下文（旧代码的字节上限
        // 是对整次返回生效的，这条不能因为改成按行而丢掉）。
        if shown == 0 && cost > READ_MAX {
            body.push_str(head_bytes(line, READ_MAX));
            body.push('\n');
            return Ok(format!(
                "{name} 的{label}（共 {total} 行，这里是第 {from} 行的开头）：\n{body}\n\
                 ……第 {from} 行本身就有 {} 字节，超过 {READ_MAX} 字节上限，只给了这一行的开头。\n\
                 这一行按行读不动：要定位内容用 grep（它会回行号），别反复整读。",
                line.len()
            ));
        }
        body.push_str(line);
        body.push('\n');
        bytes += cost;
        shown += 1;
    }
    let last = from + shown - 1;
    let mut out = format!("{name} 的{label}（共 {total} 行，这里是第 {from}–{last} 行）：\n{body}");
    if cut_by_bytes {
        out.push_str(&format!(
            "\n\n……这一段到 {READ_MAX} 字节上限了，只给到第 {last} 行；接着看带 start_line={} 再读。",
            last + 1
        ));
    } else if last < total {
        out.push_str(&format!(
            "\n\n……后面还有 {} 行；接着看带 start_line={} 再读。",
            total - last,
            last + 1
        ));
    }
    Ok(out)
}

/// 取一段文本的前 `max` 字节，**按 char 边界回退** —— 别把多字节字切两半。
fn head_bytes(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut cut = max;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    &text[..cut]
}

/// 图片直接进上下文：返回 `Some(多模态工具结果)`，不是图片就 `None`（按普通文本继续读）。
///
/// 市面上的 Read 工具（Claude Code / Codex 的 `view_image`）都是这个形状：
/// 模型拿到的是**图本身**，不是一句「这是二进制」的拒绝。`read_file` 认图片之后，
/// agent 不用再绕去猜 / 找别的视觉工具（2026-11-10 用户报的那一轮）。
pub async fn read_media_in(
    root: &Path,
    rel: &str,
    ok_outside: Option<&Path>,
) -> Result<Option<ToolOutput>, ToolExecutionError> {
    let path = join_with(root, rel, ok_outside)?;
    let mime = crate::files::raw_mime(&path);
    if !mime.starts_with("image/") {
        return Ok(None);
    }
    let shown = rel_of(root, &path);
    let part = crate::assistant::load_image_at(&path, &shown)
        .map_err(ToolExecutionError::other)?;
    let note = format!("图片 {shown}（{mime}）已随本次工具结果提供。");
    let out = ToolOutput::content(vec![
        ToolResultContent::text(note),
        ToolResultContent::image_base64(part.data, Some(part.media_type), None),
    ])
    .map_err(|e| ToolExecutionError::other(e.to_string()))?;
    Ok(Some(out))
}

pub async fn read_file_in(
    root: &Path,
    rel: &str,
    start_line: Option<usize>,
    lines: Option<usize>,
    ok_outside: Option<&Path>,
) -> Result<String, ToolExecutionError> {
    if rel.trim().is_empty() {
        return Err(ToolExecutionError::invalid_args("要给文件路径，不能是空"));
    }
    let path = join_with(root, rel, ok_outside)?;
    let bytes = tokio::fs::read(&path).await.map_err(|e| {
        ToolExecutionError::other(format!("读不了这个文件（{}）：{e}", rel_of(root, &path)))
    })?;

    // ── 文档（docx / xlsx）：**zip 容器里有 NUL**，下面的二进制判据会误杀 ──
    //    正文抽取复用右栏预览那套（`files::document_text`），再剥成纯文本喂给模型
    //    （2026-10-24 用户：「附件加 doc 文档，模型还处理不了吗」）。
    //    ⚠️ 只认这几种；pptx / pdf / 老 `.doc` 仍走下面的二进制拒绝（还没有提取能力）。
    //    抽出来的也是按行的纯文本 ⇒ 和纯文本走**同一个**范围裁法，不开第二套。
    if let Some(parsed) = crate::files::document_text(&path, &bytes) {
        let text = parsed.map_err(|e| {
            ToolExecutionError::other(format!("{} 打不开：{e}", rel_of(root, &path)))
        })?;
        return slice_lines(&rel_of(root, &path), "正文", &text, start_line, lines);
    }

    // 二进制判据：前 8KB 里有 NUL 就当二进制（文本文件不会有）。
    let head = &bytes[..bytes.len().min(8192)];
    if head.contains(&0) {
        return Err(ToolExecutionError::other(format!(
            "{} 是二进制文件（压缩包 / 视频 / 其它非图片格式），我读不了它的原始内容。\
             图片（png / jpg / webp / gif）用 read_file 能直接看 —— 这条不是图片。",
            rel_of(root, &path)
        )));
    }
    let text = String::from_utf8_lossy(&bytes).to_string();
    slice_lines(&rel_of(root, &path), "内容", &text, start_line, lines)
}

/// 这些扩展名是**容器 / 二进制**格式：纯文本写进去整份就毁了（docx/xlsx/pptx 里是
/// zip + XML，pdf 是交叉引用表）。`write_file` 一律拒。
///
/// ⚠️ `read_file` 能读 docx/xlsx 的**正文**（`files::document_text`），但「读得到」不等于
///    「写得回」—— 2026-10-26 加了「在预览里选一段加进会话」之后，用户很自然会说
///    「把这段改一下」，模型被 `edit_file` 拒掉后**很可能改用 `write_file` 硬写**，
///    那就把用户的 Word 文件写成一堆乱码了。这里提前挡死。
fn refuse_container_write(rel: &str) -> Result<(), ToolExecutionError> {
    const BIN: &[&str] = &[
        // Office / iWork
        "docx", "docm", "dotx", "doc", "xlsx", "xlsm", "xlsb", "xls", "ods", "xltx", "pptx", "pptm",
        "ppsx", "potx", "pages", "numbers", "key", // 其它容器
        "pdf", "zip", "gz", "tar",
        "7z", // 媒体（`svg` **不在**名单里：那是纯文本 XML，模型建个图标很正常）
        "png", "jpg", "jpeg", "gif", "webp", "heic", "mp3", "mp4", "mov",
    ];
    let ext = Path::new(rel)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if BIN.contains(&ext.as_str()) {
        return Err(ToolExecutionError::invalid_args(format!(
            "{rel} 是 {ext} 这种**容器格式**，不是纯文本 —— 直接写会把文件写坏。\n\
             · docx / xlsx / pptx：用 `office` 那组工具改（OfficeCLI 的 set / add / remove，\
             路径寻址如 `/Sheet1/B3`、`/body/p[3]`）。工具列表里没有 `office` ⇒ \
             这一版助手没带 Office 能力（二进制由打包内置，界面上没有开关），\
             如实告诉用户这个文件改不了，别自己想办法硬写。\n\
             · pdf / 压缩包 / 图片 / 音视频：确实改不了，别硬试。"
        )));
    }
    Ok(())
}

pub async fn write_file_in(
    root: &Path,
    rel: &str,
    content: &str,
    ok_outside: Option<&Path>,
) -> Result<String, ToolExecutionError> {
    if rel.trim().is_empty() {
        return Err(ToolExecutionError::invalid_args("要给文件路径，不能是空"));
    }
    refuse_container_write(rel)?;
    let path = join_with(root, rel, ok_outside)?;
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(|e| {
            ToolExecutionError::other(format!("建不了目录 {}：{e}", parent.display()))
        })?;
    }
    // 写之前先读旧内容（不存在 = 空）：变更面板要的是**这一笔改了什么**。
    // 光回一句「已写入 N 字节」下游抠不出 diff（`status::extract_diff` 只认 JSON 的 `diff`），
    // 于是「写文件」这一行永远没有 +N/−M（2026-11-10 用户报）。
    let old = tokio::fs::read_to_string(&path).await.unwrap_or_default();
    tokio::fs::write(&path, content.as_bytes())
        .await
        .map_err(|e| {
            ToolExecutionError::other(format!("写不了这个文件（{}）：{e}", rel_of(root, &path)))
        })?;
    let diff = crate::assistant::edit::unified_diff(&old, content, &rel_of(root, &path));
    Ok(json!({
        "written": content.len(),
        "diff": diff,
    })
    .to_string())
}

/// 跑一条命令。`background = true` ⇒ 起完就返回，进程留在后台（见 `crate::background`）。
///
/// 前台命令跑满 [`CMD_TIMEOUT`] 也**不再杀掉**，而是转后台 —— 模型忘了传 `background`
/// 时（`npm run dev` 这类）至少进程还在，用户能在条幅里看到并手动停。
///
/// 前台命令**正常退出**后还要再数一遍它的进程组：还活着的（它 spawn 出去的子进程）登记成
/// 一条「残留进程」任务 —— 命令一退就查无此进程，是「助手让机器莫名其妙响起来」的根因。
pub async fn run_command_in(
    root: &Path,
    command: &str,
    background: bool,
) -> Result<String, ToolExecutionError> {
    let command = command.trim();
    if command.is_empty() {
        return Err(ToolExecutionError::invalid_args("命令不能是空的"));
    }

    // 常驻任务走真终端（PTY）：右栏点开就能接上同一条会话接管，不是只读日志。
    if background {
        let (id, pid) =
            crate::background::spawn_pty(root, command).map_err(ToolExecutionError::other)?;
        return Ok(format!(
            "已在后台的真终端里运行（{id}，pid {pid}）。\
             要看输出 / 敲命令 / 停掉，点输入框上方那枚「后台任务」，会在右侧终端里接上它。"
        ));
    }

    let mut cmd = if cfg!(windows) {
        let mut c = crate::spawn::tok_cmd("cmd");
        c.arg("/C").arg(command);
        c
    } else {
        let mut c = crate::spawn::tok_cmd("sh");
        c.arg("-c").arg(command);
        c
    };
    // ⚠️ 没有 stdin：交互式命令会直接失败，而不是把整轮执行挂死。
    cmd.current_dir(root)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        // 超时那一刻 future 被 drop ⇒ 顺手把子进程收掉（不然会留着孤儿进程）。
        .kill_on_drop(true);
    // unix：让这条命令自成一个**进程组**（组长 = 它的 pid）。两个用处：
    //   ① 命令退出后按 pgid 数得出它留下的进程（见 `background::adopt_leftovers`）；
    //   ② 「停止」发 `kill -TERM -<pgid>` 整组收，不会只杀掉最外面那个 shell。
    // Windows 没有 POSIX 进程组（等价物是 Job Object，得在 spawn 当时挂），没做 ⇒
    // 那边这两件事都不发生，不是「做了但不管用」。
    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = cmd
        .spawn()
        .map_err(|e| ToolExecutionError::other(format!("起不了这条命令：{e}")))?;
    let pid = child.id().unwrap_or(0);
    // 两路输出接进同一个缓冲区：前台要分开报。
    let buf = std::sync::Arc::new(crate::background::Buffers::default());
    if let Some(o) = child.stdout.take() {
        crate::background::pump(o, buf.clone(), false);
    }
    if let Some(e) = child.stderr.take() {
        crate::background::pump(e, buf.clone(), true);
    }

    let status = match tokio::time::timeout(CMD_TIMEOUT, child.wait()).await {
        Ok(r) => r.map_err(|e| ToolExecutionError::other(format!("命令跑挂了：{e}")))?,
        Err(_) => {
            // 不杀：交给后台表，用户能在条幅里看到它、也能停。
            // ⚠️ 这已经是管道进程了，做不成终端 ⇒ 右栏只能只读看输出。
            let id = crate::background::adopt(root, command, child, buf);
            return Ok(format!(
                "这条命令跑了 {} 秒还没结束，已经转到后台继续跑（{id}，pid {pid}）。\
                 它是管道进程，右栏只能看输出、不能敲命令；要停掉用输入框上方那枚「后台任务」。\
                 停的时候按进程组整组收，它拉起来的子进程（dev server 之类）会一起停掉。",
                CMD_TIMEOUT.as_secs()
            ));
        }
    };
    // 给读取协程一点时间把尾巴刷完（它们读到 EOF 才退）
    tokio::time::sleep(Duration::from_millis(100)).await;

    // 命令退了，**它拉起来的进程未必跟着退**（`chrome --headless &`、`node x.js &`、
    // npm 内部起的服务……）。那些进程会被 init 接走，从此没人管 —— 2026-11-03 用户
    // 亲历的「助手莫名其妙让机器响了起来」就是它。按进程组登记成一条后台任务，
    // 用户在「后台任务」里看得见、停得掉。
    let leftover = crate::background::adopt_leftovers(root, command, pid);

    let code = status
        .code()
        .map(|c| c.to_string())
        .unwrap_or_else(|| "（被信号杀掉）".to_owned());
    let stdout = crate::history::truncate_output(&buf.out());
    let stderr = crate::history::truncate_output(&buf.err());
    let mut s = format!("退出码 {code}\n");
    if !stdout.trim().is_empty() {
        s.push_str(&format!("── stdout ──\n{stdout}\n"));
    }
    if !stderr.trim().is_empty() {
        s.push_str(&format!("── stderr ──\n{stderr}\n"));
    }
    if stdout.trim().is_empty() && stderr.trim().is_empty() {
        s.push_str("（没有任何输出）");
    }
    if let Some(id) = leftover {
        s.push_str(&format!(
            "\n── 残留进程 ──\n这条命令自己退出了，但它拉起来的进程还在跑（{id}），已经登记进\
             「后台任务」（输入框上方那枚胶囊）。那一类只能停掉、看不到输出 —— 它们不是\
             这条命令的 stdout，没有句柄可接。别把它们当成这条命令的结果来解读；\
             不需要的话让它们停着别管，或提醒用户去停。"
        ));
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **默认权限下 `run_command` 的删除 / 丢改动要问人**（2026-11-06 用户两次拍板），三档各是什么样：
    /// - `workdir_write`（默认）⇒ 删东西、把未提交改动丢掉、碰敏感文件都要问，
    ///   几样都占只问一次（合成一句）；
    ///   普通命令不问 —— 问了就把「不猜命令危不危险」那条口径破了；
    /// - `full_access` ⇒ 都不问（用户自己拨的开关）；
    /// - `read_only` ⇒ 这儿返回 `None` **不是放行**：命令根本跑不到这一步，
    ///   [`ToolCtx::ensure_writable`] 在同一个工具里先拒了（判据别两头各写一份）。
    ///
    /// 这一条只管**哪一档问**；那句话怎么写（三件事同时命中串成一句）在
    /// `approval::command_concern` 那边测，两处不重复。
    ///
    /// 无人值守那一半（定时任务 / 自动执行 / 群里派活）不在这里判 ——
    /// 它返回「要问」之后，`approval::ensure_allowed` 按 `is_unattended` / `is_no_approver`
    /// 直接拒。一条出口，两种下场。
    #[test]
    fn default_access_asks_before_deleting_or_discarding_from_a_command() {
        let root = std::env::temp_dir();
        // 会话临时目录（这条只管档位；「临时目录里删东西不问」在 `approval` 那边测）
        let scratch = crate::scratch::session_dir("gate-ask");
        // 弹框那一句原样长什么样（`approval` 拼整句，这里只认档位）
        assert_eq!(
            run_command_ask(Access::WorkdirWrite, &root, &scratch, "rm -rf build").as_deref(),
            Some("会删除文件\nrm -rf build"),
            "默认权限下删东西要先问人"
        );
        // 2026-11-06 用户补的：「git checkout 也算吧」—— 覆盖掉未提交的改动同属一问。
        assert_eq!(
            run_command_ask(Access::WorkdirWrite, &root, &scratch, "git restore .").as_deref(),
            Some("会丢弃未提交的改动\ngit restore ."),
            "默认权限下丢改动要先问人"
        );
        assert_eq!(
            run_command_ask(Access::WorkdirWrite, &root, &scratch, "git checkout main"),
            None,
            "切分支没动内容 ⇒ 别把它变成噪音"
        );
        assert!(
            run_command_ask(Access::WorkdirWrite, &root, &scratch, "cat .env").is_some(),
            "敏感文件照旧要问"
        );
        assert_eq!(
            run_command_ask(Access::WorkdirWrite, &root, &scratch, "ls -la"),
            None,
            "不删东西、不丢改动也不碰敏感文件 ⇒ 直接跑"
        );

        for cmd in ["rm -rf build", "cat .env", "git restore ."] {
            assert_eq!(
                run_command_ask(Access::FullAccess, &root, &scratch, cmd),
                None,
                "完全访问不该问：{cmd}"
            );
            assert_eq!(
                run_command_ask(Access::ReadOnly, &root, &scratch, cmd),
                None,
                "只读档由 ensure_writable 直接拒，不在这里问：{cmd}"
            );
        }
    }

    /// 「只读」是**靠工具集**保证的，不是靠提示词劝 —— 那就得有东西守着它。
    /// 以后谁往 [`search_tools`] 里加一件能改东西的工具，这条当场红。
    #[test]
    fn search_tools_has_only_the_three_reads() {
        let ctx = ToolCtx {
            root: PathBuf::from("/tmp"),
            status: Arc::new(crate::status::Status::new(&[])),
            run_id: "t-run".to_owned(),
            conn: "t-conn".to_owned(),
            access: Access::WorkdirWrite,
            cloud_access: Default::default(),
            thread_id: None,
            im: None,
        };
        let names: Vec<String> = search_tools(ctx)
            .iter()
            .map(|t| t.name().to_string())
            .collect();
        assert_eq!(names, ["list_dir", "read_file", "grep"], "{names:?}");
    }

    /// `set_steps` 收整张表：三态归一、缺省算 `todo`；**看不认的一律当场报错**，
    /// 不悄悄丢一步、不悄悄补一步、不把超长那张砍到 12 步（砍了就是界面和模型各看一份）。
    #[test]
    fn set_steps_normalizes_or_refuses() {
        let ok = steps_from_args(&json!({"steps": [
            {"text": "  找到原因  ", "status": "completed"},
            {"text": "让原因进记录", "status": "in_progress"},
            {"text": "界面画出来"}
        ]}))
        .unwrap();
        assert_eq!(
            ok.iter()
                .map(|s| (s.text.as_str(), s.status.as_str()))
                .collect::<Vec<_>>(),
            [
                ("找到原因", "done"),
                ("让原因进记录", "doing"),
                ("界面画出来", "todo"),
            ],
            "顺序按模型给的，trim 掉两头空白，别家 harness 的写法认一下"
        );

        // 空数组 = 清掉，是合法动作，不是错误。
        assert!(steps_from_args(&json!({"steps": []})).unwrap().is_empty());

        let bad = steps_from_args(&json!({"steps": [{"text": "一步", "status": "maybe"}]}))
            .err()
            .unwrap();
        assert!(bad.contains("maybe"), "把不认的那个值原样报回去：{bad}");
        let notext = steps_from_args(&json!({"steps": [{"status": "done"}]}))
            .err()
            .unwrap();
        assert!(
            notext.contains("text"),
            "少 text 就报错，不补一个空步骤：{notext}"
        );
        let too_many = json!({"steps": (0..13).map(|i| json!({"text": format!("第 {i} 步")})).collect::<Vec<_>>()});
        let long = steps_from_args(&too_many).err().unwrap();
        assert!(long.contains("13 步"), "报的是它真的发了多少步：{long}");
    }

    /// 状态三态是**闭合**的一套：别名认，别的一概不认（界面上只有这三种画法）。
    #[test]
    fn step_status_has_three_states_and_a_few_aliases() {
        for alias in ["", "todo", "pending"] {
            assert_eq!(norm_status(alias), Some("todo"), "{alias}");
        }
        for alias in ["doing", "in_progress", "working"] {
            assert_eq!(norm_status(alias), Some("doing"), "{alias}");
        }
        for alias in ["done", "completed", "complete"] {
            assert_eq!(norm_status(alias), Some("done"), "{alias}");
        }
        assert_eq!(norm_status("skipped"), None, "第四态不存在");
    }

    /// 每次测试用一个独立的临时目录，结束自己收掉。
    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let p =
                std::env::temp_dir().join(format!("projecty-local-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).expect("建临时目录");
            Self(p)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// 测试用的工具现场：状态表每次新建（审批、无人值守都记在它上面）。
    fn ctx_for(t: &TempDir, access: Access, run_id: &str) -> ToolCtx {
        ToolCtx {
            root: t.path().to_path_buf(),
            status: std::sync::Arc::new(crate::status::Status::new(&[])),
            run_id: run_id.to_owned(),
            conn: "c".to_owned(),
            access,
            cloud_access: Default::default(),
            thread_id: None,
            im: None,
        }
    }

    /// 越界要「问过才给」，不是「直接拒」：没给 `ok_outside` 照旧拒，
    /// 给了就用那个绝对路径（`gate_outside` 放行之后传下来的）。
    #[tokio::test]
    async fn outside_path_works_only_after_approval() {
        let t = TempDir::new("outside");
        let outside =
            std::env::temp_dir().join(format!("projecty-outside-{}.txt", std::process::id()));
        std::fs::write(&outside, "outside-body\n").unwrap();

        assert!(
            read_file_in(t.path(), "whatever", None, None, None)
                .await
                .is_err(),
            "没问过人时越界必须拒"
        );
        let got = read_file_in(t.path(), "whatever", None, None, Some(&outside))
            .await
            .expect("放行之后该读得到");
        assert!(got.contains("outside-body"), "{got}");

        let _ = std::fs::remove_file(&outside);
    }

    /// 目录外怎么办 = **按权限档分流**（2026-10-23 用户拍板）：
    /// `full_access` 直接放行、`read_only` 硬拒、`workdir_write` 要授权
    /// （无人值守没人可问 ⇒ 拒）。三条各钉一边，少一边就等于档位失效。
    #[tokio::test]
    async fn gate_outside_follows_the_access_tier() {
        let t = TempDir::new("gate");
        let outside =
            std::env::temp_dir().join(format!("projecty-gate-{}.txt", std::process::id()));
        std::fs::write(&outside, "outside-body\n").unwrap();
        // root 在 temp_dir 下，目标也在 temp_dir 下但不在 root 里 ⇒ 一条 `../` 爬出去。
        let rel = format!("../{}", outside.file_name().unwrap().to_string_lossy());

        // ① 完全访问：不问，直接给能用的绝对路径（用户：「full_access 也是支持目录外读写的」）
        // ⚠️ macOS 上 `normalize` 会 canonicalize（`/var` → `/private/var`）⇒ 期望值也走一遍。
        let want = std::fs::canonicalize(&outside).expect("临时文件要在");
        let got = gate_outside(&ctx_for(&t, Access::FullAccess, "r1"), &rel)
            .await
            .expect("完全访问该放行目录外");
        assert_eq!(got, Some(want), "{got:?}");

        // ② 只读：硬拒，问都不问
        let e = gate_outside(&ctx_for(&t, Access::ReadOnly, "r2"), &rel)
            .await
            .unwrap_err();
        assert!(e.message().contains("只读"), "{}", e.message());

        // ③ 默认权限：要授权 ⇒ 标了无人值守（没人可问）就该拒
        let status = std::sync::Arc::new(crate::status::Status::new(&[]));
        status.mark_unattended("r3");
        let mut c = ctx_for(&t, Access::WorkdirWrite, "r3");
        c.status = status;
        let e = gate_outside(&c, &rel).await.unwrap_err();
        assert!(
            e.message().contains("无人值守") || e.message().contains("跳过"),
            "{}",
            e.message()
        );

        let _ = std::fs::remove_file(&outside);
    }

    /// 调试目录是目录外那道门**唯一**的例外（2026-11-06 用户拍板）：
    /// 它由我们建、只在临时盘、7 天必清，默认档不该为它反复弹框，无人值守也能写。
    ///
    /// 例外窄到只有一个根 —— 换个目录（哪怕同一个临时目录里的兄弟条目）照样问；
    /// 只读档不跟着松，那也是写。
    #[tokio::test]
    async fn only_the_scratch_root_bypasses_the_outside_gate() {
        let t = TempDir::new("scratchgate");
        let dir = crate::scratch::session_dir("thread-scratch-gate");
        std::fs::create_dir_all(&dir).unwrap();
        let inside = dir.join("shot.png");
        std::fs::write(&inside, "png\n").unwrap();
        // 模型拿到的是绝对地址（`context_note` 里就这么写的）；相对 `..` 那条也一起验。
        let abs = inside.to_string_lossy().to_string();
        let rel = format!(
            "../{}/{}/shot.png",
            crate::scratch::ROOT_NAME,
            "thread-scratch-gate"
        );

        // ① 默认档 + 无人值守（没人可问）：绝对路径和 `..` 两条都放行
        let status = std::sync::Arc::new(crate::status::Status::new(&[]));
        status.mark_unattended("k1");
        let mut c = ctx_for(&t, Access::WorkdirWrite, "k1");
        c.status = status.clone();
        assert_eq!(
            gate_outside(&c, &abs).await.unwrap(),
            Some(crate::files::normalize(&inside)),
            "调试目录不该问人"
        );
        assert!(
            gate_outside(&c, &rel).await.is_ok(),
            "相对路径爬进调试目录也一样放行"
        );

        // ② 同一个临时目录、根外面一点 ⇒ 照旧要授权（例外的边界）
        let sibling =
            std::env::temp_dir().join(format!("projecty-sibling-{}.txt", std::process::id()));
        std::fs::write(&sibling, "x\n").unwrap();
        let e = gate_outside(&c, &sibling.to_string_lossy())
            .await
            .expect_err("根外面一个字不能松");
        assert!(
            e.message().contains("无人值守") || e.message().contains("跳过"),
            "{}",
            e.message()
        );

        // ③ 只读档：调试目录也拒（它是写）
        let e = gate_outside(&ctx_for(&t, Access::ReadOnly, "k2"), &abs)
            .await
            .unwrap_err();
        assert!(e.message().contains("只读"), "{}", e.message());

        let _ = std::fs::remove_file(&sibling);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 敏感文件那道门 = **同一张档位表**（批次13 把读 / 改 / 写三处判据收成
    /// [`ToolCtx::gate_sensitive`] 一份）：`full_access` 不问、`read_only` 读硬拒、
    /// `workdir_write` 要授权。两个短路也钉住 —— 文件根本不敏感、
    /// 或越界那道门刚已经问过（不给人叠第二个框）。
    #[tokio::test]
    async fn gate_sensitive_follows_the_access_tier() {
        let t = TempDir::new("sensitive");
        std::fs::write(t.path().join(".env"), "SECRET=1\n").unwrap();

        // ① 完全访问：敏感文件不问
        ctx_for(&t, Access::FullAccess, "s1")
            .gate_sensitive(".env", false, SensitiveOp::Read)
            .await
            .expect("完全访问不该问");

        // ② 只读：读敏感文件**硬拒**（`read_file` 在这档还开着，不像写类工具那样先报错）
        let e = ctx_for(&t, Access::ReadOnly, "s2")
            .gate_sensitive(".env", false, SensitiveOp::Read)
            .await
            .unwrap_err();
        assert!(e.message().contains("只读"), "{}", e.message());

        // ③ 默认权限 + 无人值守 ⇒ 没人可问，拒（走的是和越界同一个把手）
        let status = std::sync::Arc::new(crate::status::Status::new(&[]));
        status.mark_unattended("s3");
        let mut c = ctx_for(&t, Access::WorkdirWrite, "s3");
        c.status = status;
        let e = c
            .gate_sensitive(".env", false, SensitiveOp::Write { verb: "修改" })
            .await
            .unwrap_err();
        assert!(
            e.message().contains("无人值守") || e.message().contains("跳过"),
            "{}",
            e.message()
        );

        // ④ 两个短路：普通文件不问；越界刚问过的不再叠第二个框
        c.gate_sensitive("src/main.rs", false, SensitiveOp::Read)
            .await
            .expect("普通文件不该弹框");
        c.gate_sensitive(".env", true, SensitiveOp::Read)
            .await
            .expect("越界已经问过了，别再叠一个敏感文件的框");
    }

    /// 没问过人时，越界必须拒：绝对路径、`..` 爬出去。
    #[test]
    fn safe_join_rejects_escapes() {
        let root = Path::new("/tmp/work");
        assert_eq!(safe_join(root, "").unwrap(), PathBuf::from("/tmp/work"));
        assert_eq!(
            safe_join(root, "a/b.txt").unwrap(),
            PathBuf::from("/tmp/work/a/b.txt")
        );
        assert_eq!(
            safe_join(root, "./a").unwrap(),
            PathBuf::from("/tmp/work/a")
        );
        assert!(safe_join(root, "/etc/passwd").is_err());
        assert!(safe_join(root, "../outside").is_err());
        assert!(safe_join(root, "a/../../outside").is_err());
    }

    #[tokio::test]
    async fn write_then_list_then_read_round_trip() {
        let t = TempDir::new("roundtrip");
        let msg = write_file_in(t.path(), "sub/hello.txt", "你好", None)
            .await
            .unwrap();
        assert!(msg.contains("sub/hello.txt"), "{msg}");

        let listed = list_dir_in(t.path(), "sub", None).await.unwrap();
        assert!(listed.contains("hello.txt"), "{listed}");

        let read = read_file_in(t.path(), "sub/hello.txt", None, None, None)
            .await
            .unwrap();
        assert!(read.contains("你好"), "{read}");
    }

    /// `edit_file` 的返回必须是 JSON、`diff` 能原样抠出来 —— 对话流那张「变更卡片」
    /// 就靠 `status::extract_diff` 从工具返回里解析（2026-10-29：以前回的是
    /// 「已换掉 N 处。\n<diff>」这种给人看的句子，解析不出来，卡片一直空着）。
    #[tokio::test]
    async fn edit_file_result_carries_a_machine_readable_diff() {
        let t = TempDir::new("edit-diff");
        std::fs::write(t.path().join("a.txt"), "one\ntwo\n").unwrap();
        let r = crate::assistant::edit::apply_edit(t.path(), "a.txt", "two", "three", false, None)
            .await
            .expect("该换得掉");
        let text = edit_result_text(r.replaced, &r.diff);
        let v: serde_json::Value = serde_json::from_str(&text).expect("返回要是 JSON");
        assert_eq!(v["replaced"], 1, "{text}");
        let diff = crate::status::extract_diff(&text).expect("变更卡片该抠得到 diff");
        assert!(diff.contains("+three"), "{diff}");
    }

    /// 那一行进度：**立过表就带，没立过表一个字不加**；数字是「做完/总数」，当前是标 doing 那条。
    ///
    /// 最后那三条断言钉的是下游：进度行搭在工具原文**后面**，所以原文仍是「开头那一个 JSON 值」，
    /// 变更卡片抠 diff 必须照旧抠得到（2026-11-05 收口时就差点把这个弄没）。
    #[test]
    fn progress_line_mirrors_the_list_or_stays_silent() {
        let t = TempDir::new("progress");
        // 清单只写得进**正在跑的那条记录**（`set_run_steps` 只动内存，不落盘）⇒ 先把 run 挂上。
        let status = std::sync::Arc::new(crate::status::Status::new(&["c".to_owned()]));
        let rec: crate::status::RunRecord = serde_json::from_str(
            r#"{"id":"run-1","at":"2026-11-05T10:00:00+08:00","event_type":"manual.run",
               "program":"内置","ok":true,"detail":"d","status":"running","thread_id":"t-1"}"#,
        )
        .expect("测试记录");
        status.start_run("c", rec);
        let ctx = ToolCtx {
            root: t.path().to_path_buf(),
            status,
            run_id: "run-1".to_owned(),
            conn: "c".to_owned(),
            access: Access::WorkdirWrite,
            cloud_access: Default::default(),
            thread_id: None,
            im: None,
        };
        assert_eq!(ctx.progress_line(), "", "没立过表 ⇒ 一个字都不该加");

        ctx.status.set_run_steps(
            "c",
            "run-1",
            &[
                crate::status::RunStep {
                    text: "存储层加字段".to_owned(),
                    status: "done".to_owned(),
                },
                crate::status::RunStep {
                    text: "新建引导卡片".to_owned(),
                    status: "doing".to_owned(),
                },
                crate::status::RunStep {
                    text: "补样式".to_owned(),
                    status: "todo".to_owned(),
                },
            ],
        );
        assert_eq!(ctx.progress_line(), "\n\n步骤 1/3 · 当前：新建引导卡片");

        let raw = r#"{"replaced":1,"diff":"--- a\n+++ b\n+three"}"#;
        let out = ctx.with_progress(raw);
        let text = out.as_text().expect("一行文本").to_owned();
        assert!(text.starts_with(raw), "工具原文得排在最前：{text}");
        assert!(text.ends_with("步骤 1/3 · 当前：新建引导卡片"), "{text}");
        assert_eq!(
            crate::status::extract_diff(&text).expect("搭了进度行，变更卡片也得照旧抠得到 diff"),
            "--- a\n+++ b\n+three"
        );
    }

    /// **动作类**工具的成返回必须都接上那一行进度，**只读**那几件必须不接。
    ///
    /// 扫源码而不是逐个跑一遍：新增一件动作工具忘了接，这里当场红 —— 这一类的规矩是「整类一个样」，
    /// 靠人记得住就又会变成「四处各打一个补丁」。
    #[test]
    fn only_action_tools_carry_the_progress_line() {
        let src = include_str!("local.rs");
        let lines: Vec<&str> = src.split('\n').collect();
        let starts: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter(|(_, l)| {
                ["fn ", "async fn ", "pub fn ", "pub(super) fn ", "pub(crate) fn "]
                    .iter()
                    .any(|p| l.starts_with(p))
            })
            .map(|(i, _)| i)
            .collect();
        let body = |name: &str| -> String {
            let at = starts
                .iter()
                .find(|&&i| lines[i].contains(&format!("fn {name}")))
                .unwrap_or_else(|| panic!("找不到 `{name}`"));
            let end = starts
                .iter()
                .find(|&&i| i > *at)
                .copied()
                .unwrap_or(lines.len());
            lines[*at..end].join("\n")
        };
        for name in [
            "edit_file_tool",
            "write_file_tool",
            "run_command_tool",
            "open_browser_tool",
            "browser_probe_tool",
            "browser_act_tool",
        ] {
            assert!(
                body(name).contains("with_progress"),
                "`{name}` 是动作类，它的成返回没搭那一行进度"
            );
        }
        // 只读那几件不推进任务 ⇒ 不该把进度塞进它们的返回（一句话答完的活不该看见进度）。
        // `set_steps` 自己的回执已经报了「做完 X 步 / 当前」，同一件事不说两遍。
        for name in [
            "list_dir_tool",
            "read_file_tool",
            "grep_tool",
            "glob_tool",
            "set_steps_tool",
        ] {
            assert!(
                !body(name).contains("with_progress"),
                "`{name}` 是只读 / 自带回执，不该搭进度行"
            );
        }
    }

    /// 目录排在文件前面、目录名带 `/` —— 模型据此判断能不能继续往里走。
    #[tokio::test]
    async fn list_dir_puts_directories_first() {
        let t = TempDir::new("order");
        std::fs::create_dir_all(t.path().join("zdir")).unwrap();
        std::fs::write(t.path().join("afile.md"), "x").unwrap();
        let out = list_dir_in(t.path(), "", None).await.unwrap();
        let dir_at = out.find("zdir/").expect("目录要在");
        let file_at = out.find("afile.md").expect("文件要在");
        assert!(dir_at < file_at, "目录必须排在文件前面：{out}");
    }

    /// docx / xlsx 是 zip 容器（压缩流里有 NUL）⇒ 老判据会当二进制拒掉。
    /// 2026-10-24 用户问「附件加 doc 文档，模型还处理不了吗」—— 现在走正文抽取。
    #[tokio::test]
    async fn read_file_reads_docx_as_text() {
        use std::io::Write as _;
        let t = TempDir::new("docx-read");
        let mut buf = Vec::new();
        {
            let mut w = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            w.start_file("word/document.xml", opts).unwrap();
            w.write_all(
                r#"<?xml version="1.0"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>季度营收 120 万</w:t></w:r></w:p></w:body></w:document>"#
                    .as_bytes(),
            )
            .unwrap();
            w.finish().unwrap();
        }
        std::fs::write(t.path().join("报告.docx"), &buf).unwrap();

        let out = read_file_in(t.path(), "报告.docx", None, None, None)
            .await
            .expect("docx 该能读出正文");
        assert!(out.contains("季度营收 120 万"), "{out}");
        assert!(!out.contains("二进制"), "不该再走二进制拒绝：{out}");
    }

    /// 非图片的二进制文件要**明确拒绝**（而不是塞一堆乱码进上下文）。
    /// 图片走 `read_media_in`，不经过这条；这里用 `.bin` 钉住「其它二进制」那半边。
    #[tokio::test]
    async fn read_file_refuses_binary() {
        let t = TempDir::new("binary");
        std::fs::write(t.path().join("a.bin"), [0x00, 0x01, 0x02, 0x03]).unwrap();
        let e = read_file_in(t.path(), "a.bin", None, None, None)
            .await
            .unwrap_err();
        assert!(e.message().contains("二进制"), "{}", e.message());
    }

    /// 图片不走文本那条路：`read_file` 直接回一个多模态结果（文本说明 + 图本身）。
    /// 2026-11-10 用户报的那一轮：模型反复说「read_file 读不了二进制」，然后到处找工具。
    #[tokio::test]
    async fn read_file_hands_images_to_the_model() {
        let t = TempDir::new("image");
        std::fs::write(
            t.path().join("shot.png"),
            [0x89, 0x50, 0x4e, 0x47, 0x00, 0x01],
        )
        .unwrap();
        let out = read_media_in(t.path(), "shot.png", None)
            .await
            .expect("读图片不该出错")
            .expect("png 应该走多模态");
        let blocks = out.as_content();
        assert!(
            blocks
                .iter()
                .any(|b| matches!(b, ToolResultContent::Image(_))),
            "图片块没进工具结果：{blocks:?}"
        );
        assert!(
            blocks
                .iter()
                .filter_map(|b| b.as_text())
                .any(|s| s.contains("已随本次工具结果提供")),
            "缺少给模型看的文字说明：{blocks:?}"
        );
    }

    /// 要哪一段就给哪一段 —— 2026-11-04 加行范围的初衷：以前只有一个「按头截 200 KB」，
    /// 模型想读第 3000 行根本没有办法，只能整读然后拿到前面一截。
    #[tokio::test]
    async fn read_file_returns_the_asked_line_range() {
        let t = TempDir::new("range");
        let body: String = (1..=100).map(|i| format!("第{i}行\n")).collect();
        std::fs::write(t.path().join("lines.txt"), body).unwrap();

        let out = read_file_in(t.path(), "lines.txt", Some(40), Some(3), None)
            .await
            .expect("按行范围读");
        assert!(out.contains("共 100 行，这里是第 40–42 行"), "{out}");
        assert!(out.contains("第40行") && out.contains("第42行"), "{out}");
        assert!(
            !out.contains("第39行") && !out.contains("第43行"),
            "范围外的一行都不该给：{out}"
        );
        // 读到第 42 行就停了，还剩 58 行 —— 必须说清，别让模型以为读完了。
        assert!(out.contains("后面还有 58 行"), "{out}");
        assert!(out.contains("start_line=43"), "{out}");
    }

    /// 不给范围时的默认口径：2000 行封顶，并**报出还剩多少、从哪行接着读**。
    #[tokio::test]
    async fn read_file_says_what_is_left_over() {
        let t = TempDir::new("default-range");
        let body: String = (1..=3000).map(|i| format!("line {i}\n")).collect();
        std::fs::write(t.path().join("big.txt"), body).unwrap();

        let out = read_file_in(t.path(), "big.txt", None, None, None)
            .await
            .expect("默认读前 2000 行");
        assert!(out.contains("共 3000 行，这里是第 1–2000 行"), "{out}");
        assert!(out.contains("后面还有 1000 行"), "{out}");
        assert!(out.contains("start_line=2001"), "{out}");
        assert!(out.contains("line 2000"), "{out}");
        assert!(
            !out.contains("line 2001"),
            "第 2001 行属于「还没给」那一头：{out}"
        );
    }

    /// 行号超到文件外面要说清「一共几行」，而不是回一段空正文。
    #[tokio::test]
    async fn read_file_line_past_eof_is_an_error() {
        let t = TempDir::new("eof");
        std::fs::write(t.path().join("three.txt"), "a\nb\nc\n").unwrap();
        let e = read_file_in(t.path(), "three.txt", Some(9), None, None)
            .await
            .unwrap_err();
        assert!(e.message().contains("一共只有 3 行"), "{}", e.message());
    }

    /// 一行就能超字节上限（压缩产物、base64 那种）：第一行**照样给**，
    /// 然后按行说清截在哪、从哪行接着读 —— 不再出现「给了半行乱码」。
    #[tokio::test]
    async fn read_file_caps_one_giant_line() {
        let t = TempDir::new("huge-line");
        std::fs::write(
            t.path().join("min.css"),
            format!("{}\n第二行\n", "x".repeat(READ_MAX + 1000)),
        )
        .unwrap();

        let out = read_file_in(t.path(), "min.css", None, None, None)
            .await
            .expect("超长那一行也该给个头");
        assert!(out.contains("共 2 行，这里是第 1 行的开头"), "{out}");
        assert!(
            out.contains(&format!("第 1 行本身就有 {} 字节", READ_MAX + 1000)),
            "{out}"
        );
        assert!(out.contains("要定位内容用 grep"), "{out}");
        assert!(
            out.len() < READ_MAX + 4096,
            "返回 {} 字节，字节上限没挡住",
            out.len()
        );
        assert!(!out.contains("第二行"), "第二行属于「还没给」那一头：{out}");
    }

    /// 裁字节不能把多字节字切两半（ panic 在工具层会被包成「执行失败」，很难查）。
    #[test]
    fn head_bytes_cuts_on_a_char_boundary() {
        let s = "啊".repeat(10); // 30 字节，每个字 3 字节
        assert_eq!(head_bytes(&s, 8), "啊啊"); // 8 落在第三个字中间 ⇒ 退到 6
        assert_eq!(head_bytes(&s, 30), s);
        assert_eq!(head_bytes(&s, 100), s);
        assert_eq!(head_bytes(&s, 0), "");
    }

    /// 越界读也要拒（走的是同一个 `safe_join`）。
    #[tokio::test]
    async fn read_file_refuses_escapes() {
        let t = TempDir::new("escape");
        assert!(
            read_file_in(t.path(), "../x", None, None, None)
                .await
                .is_err()
        );
        assert!(
            read_file_in(t.path(), "/etc/hosts", None, None, None)
                .await
                .is_err()
        );
        assert!(write_file_in(t.path(), "../x", "y", None).await.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_command_returns_output_and_exit_code() {
        let t = TempDir::new("cmd");
        let ok = run_command_in(t.path(), "echo hi", false).await.unwrap();
        assert!(ok.contains("退出码 0"), "{ok}");
        assert!(ok.contains("hi"), "{ok}");

        let bad = run_command_in(t.path(), "exit 3", false).await.unwrap();
        assert!(bad.contains("退出码 3"), "{bad}");
    }

    /// 命令真的在**工作目录里**跑（不是 agentd 自己的目录）。
    #[cfg(unix)]
    #[tokio::test]
    async fn run_command_runs_inside_the_workdir() {
        let t = TempDir::new("cwd");
        std::fs::write(t.path().join("marker.txt"), "x").unwrap();
        let out = run_command_in(t.path(), "ls", false).await.unwrap();
        assert!(out.contains("marker.txt"), "{out}");
    }

    /// 常驻任务：`background: true` 立刻返回，进程进后台表（真终端），能停掉。
    #[tokio::test]
    async fn background_command_shows_up_and_can_be_stopped() {
        let t = TempDir::new("bg");
        let msg = run_command_in(t.path(), "sleep 30", true).await.unwrap();
        assert!(msg.contains("后台"), "{msg}");
        let dir = t.path().to_string_lossy().to_string();
        let list = crate::background::list(Some(&dir));
        assert_eq!(list.len(), 1, "{list:?}");
        assert!(list[0].running, "刚起就该是 running");
        assert!(list[0].pty, "background:true 该走真终端");
        assert!(list[0].command.contains("sleep 30"));
        assert!(
            crate::background::session(&list[0].id).is_some(),
            "右栏终端该能接上这条会话"
        );
        assert!(crate::background::stop(&list[0].id).await, "该能停掉");
    }

    /// `open_browser`：合法地址推进待打开队列，空 / 没带 http(s):// 前缀的拒。
    #[test]
    fn open_browser_pushes_valid_url_and_rejects_bad_ones() {
        let status = crate::status::Status::new(&[]);
        // 合法 http / https 都收
        assert!(open_browser_in(&status, "http://localhost:5173").is_ok());
        assert!(open_browser_in(&status, " https://example.com/x ").is_ok()); // 首尾空白容错
        // 空 / 没前缀 / 别的协议都拒
        assert!(open_browser_in(&status, "").is_err());
        assert!(open_browser_in(&status, "   ").is_err());
        assert!(open_browser_in(&status, "localhost:5173").is_err());
        assert!(open_browser_in(&status, "ftp://x").is_err());
        // drain：取走两个、取过就清空
        let got = status.drain_web_urls();
        assert_eq!(got, vec!["http://localhost:5173", "https://example.com/x"]);
        assert!(status.drain_web_urls().is_empty(), "取过就该空了");
    }

    /// `open_browser` 真的注册进了 agent 的工具集（和读写 / 命令并列）。
    #[test]
    fn open_browser_is_registered_among_the_tools() {
        let t = TempDir::new("tools");
        let status = crate::status::Status::new(&[]);
        let set = tools(
            t.path(),
            std::sync::Arc::new(status),
            "run_x",
            Access::WorkdirWrite,
            "conn-x",
            None,
            None,
            &crate::config::WebSettings::default(),
        );
        let names: Vec<String> = set.iter().map(|tl| tl.name().to_string()).collect();
        for want in [
            "list_dir",
            "read_file",
            "edit_file",
            "write_file",
            "grep",
            "glob",
            "run_command",
            "open_browser",
            // 看一眼右侧浏览器（2026-11-01）—— 和 `open_browser` 并列，不受 `Access` 影响。
            "browser_probe",
            // 动一下右侧浏览器（2026-11-01）：点 / 填 / 按键 / 滚 —— 同样不受 `Access` 影响，
            // 它默认不开授权框：这一档权限本来就能改文件、跑任意命令，点自己起的 dev 页更低。
            "browser_act",
            // 联网读取（2026-10-28）—— 不受 `Access` 影响，任何档位都在。
            "web_fetch",
        ] {
            assert!(names.iter().any(|n| n == want), "缺工具 {want}：{names:?}");
        }
        // 普通会话（`thread_id: None`）**不许**带 IM 工具 —— 只有群机器人那条会话才载入。
        assert!(
            !names.iter().any(|n| n == "im_fetch_history"),
            "非 IM 会话不该有 im_fetch_history：{names:?}"
        );
    }

    /// `browser_probe` / `browser_act` 的校验都发生在**挂单之前**：动作不认识、该带选择器却没带、
    /// `press` 没给按键名、地址没带 `http(s)://` —— 这几种当场回错，而不是往队列里丢一条
    /// 界面永远不该去领的活。（`fill` 传空串**是**一个动作 = 清空这一格，不在这儿拒。）
    #[tokio::test]
    async fn browser_tools_reject_bad_args_before_queuing() {
        let t = TempDir::new("probe");
        let ctx = ctx_for(&t, Access::WorkdirWrite, "r-probe");
        let url = "http://localhost:5173";
        async fn probe(ctx: &ToolCtx, args: Value) -> Result<String, ToolExecutionError> {
            browser_probe_in(ctx, &args).await
        }
        assert!(
            probe(
                &ctx,
                json!({ "url": "", "action": "inspect", "selector": "#a" })
            )
            .await
            .is_err(),
            "空地址要拒"
        );
        assert!(
            probe(
                &ctx,
                json!({ "url": "localhost:5173", "action": "inspect", "selector": "#a" })
            )
            .await
            .is_err(),
            "没带 http(s):// 要拒"
        );
        assert!(
            probe(
                &ctx,
                json!({ "url": url, "action": "screenshot", "selector": "#a" })
            )
            .await
            .is_err(),
            "读的动作不在册要拒"
        );
        assert!(
            probe(
                &ctx,
                json!({ "url": url, "action": "inspect", "selector": "  " })
            )
            .await
            .is_err(),
            "inspect 没给选择器要拒"
        );
        // `check` 也一样：没带判定就得在挂单前挡掉（每条判定本身怎么错，见
        // [`checks_are_validated_before_queuing`]）。
        assert!(
            probe(&ctx, json!({ "url": url, "action": "check", "checks": [] }))
                .await
                .is_err(),
            "check 没带判定要拒"
        );
        assert!(
            browser_act_in(&ctx, url, "type", "#a", "x").await.is_err(),
            "动的动作不在册要拒"
        );
        assert!(
            browser_act_in(&ctx, url, "click", "", "").await.is_err(),
            "click 没给选择器要拒"
        );
        assert!(
            browser_act_in(&ctx, url, "press", "", " ").await.is_err(),
            "press 没给按键名要拒"
        );
        assert!(
            browser_act_in(&ctx, "localhost:5173", "click", "#a", "")
                .await
                .is_err(),
            "动作也要带 http(s)://"
        );
        assert!(
            ctx.status.pending_browser_cmds().is_empty(),
            "校验失败不该留下待办"
        );
    }

    /// `check` 那份判定表在挂单之前**逐条**过一遍：不认的键、只有选择器没有判据、类型不对、
    /// 超过 20 条 —— 全部当场回错，并说清是第几条。
    ///
    /// ⚠️ 不许「悄悄丢掉那条不对的」：回话里的「第 n 项」要对得上它发出去的顺序，
    ///    漏一项模型就会把「没验」读成「过了」。
    #[test]
    fn checks_are_validated_before_queuing() {
        let ok = json!({ "checks": [
            { "sel": "  #save  ", "present": true },
            { "sel": ".card", "count": 3 },
            { "sel": "h2", "text": "已保存" },
            { "sel": "input[name=q]", "value": "" },
            { "sel": ".list", "style": { "display": "flex" } },
            { "sel": ".mask", "visible": false },
            { "errors_max": 0 }
        ] });
        let payload = checks_payload(&ok).expect("这七条都该收");
        // 只抹 `sel` 的首尾空白，其余原样带过去。
        assert!(
            payload.contains("\"sel\":\"#save\""),
            "sel 该 trim：{payload}"
        );
        assert!(
            payload.contains("\"errors_max\":0"),
            "整页那条该原样带过去：{payload}"
        );

        for (why, args) in [
            ("一条都没有", json!({ "checks": [] })),
            ("不是对象", json!({ "checks": ["#save"] })),
            (
                "不认的键",
                json!({ "checks": [{ "sel": "#a", "color": "red" }] }),
            ),
            ("只有 sel、没写判据", json!({ "checks": [{ "sel": "#a" }] })),
            (
                "present 不是布尔",
                json!({ "checks": [{ "sel": "#a", "present": "yes" }] }),
            ),
            (
                "count 是负数",
                json!({ "checks": [{ "sel": "#a", "count": -1 }] }),
            ),
            (
                "style 是空表",
                json!({ "checks": [{ "sel": "#a", "style": {} }] }),
            ),
            (
                "text 是空串（任何文本都「含」它）",
                json!({ "checks": [{ "sel": "#a", "text": "  " }] }),
            ),
            (
                "没 sel 又不是整页判定",
                json!({ "checks": [{ "text": "x" }] }),
            ),
        ] {
            assert!(checks_payload(&args).is_err(), "该拒「{why}」");
        }

        let many: Vec<Value> = (0..21)
            .map(|i| json!({ "sel": format!("#c{i}"), "present": true }))
            .collect();
        assert!(
            checks_payload(&json!({ "checks": many })).is_err(),
            "21 条要明着拒，不悄悄裁到 20"
        );
    }

    /// 一份 `check` 走完全程：挂单时判定表原样搭在 `value` 那一格，界面（这里由测试代演）
    /// 交回来的**结论原文**就是工具回给模型的那句话。
    ///
    /// ⚠️ 这条盯的是通道形状，不是判据本身：check 挤不进 `selector`，也不能为它给通道加
    ///    第四个字段（`Status::BrowserCmd` → `BrowserPanel` → 探针三处都要改）。
    ///    界面那边一条判据过没过，见 `assets/browser-probe.js` 的 `runCheck`。
    #[tokio::test]
    async fn check_round_trip_carries_the_verdict_back() {
        let t = TempDir::new("probe-roundtrip");
        let ctx = ctx_for(&t, Access::WorkdirWrite, "r-probe-roundtrip");
        let status = std::sync::Arc::clone(&ctx.status);
        let args = json!({
            "url": "http://localhost:5173",
            "action": "check",
            "checks": [{ "sel": "#save", "present": true }, { "errors_max": 0 }]
        });
        let call = tokio::spawn(async move { browser_probe_in(&ctx, &args).await });
        // 界面是 2 秒一轮领活的；这里直接领了再交活。
        let cmd = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Some(c) = status.pending_browser_cmds().pop() {
                    return c;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("5 秒内该挂上这条待办");
        assert_eq!(cmd.action, "check", "动作要原样过去");
        assert_eq!(cmd.selector, "", "check 不占选择器那一格");
        assert!(
            cmd.value.contains("\"sel\":\"#save\""),
            "判定表该整套带过去：{}",
            cmd.value
        );
        assert!(
            cmd.value.contains("\"errors_max\":0"),
            "整页那条也要在：{}",
            cmd.value
        );

        // 判据里带 `#`（选择器），所以这份原文用 `r##` —— `r#` 会在 `"#save"` 那儿提前收尾。
        let verdict = r##"{"action":"check","total":2,"passed":1,"failed":1,"items":[{"n":1,"sel":"#save","ok":true},{"n":2,"sel":"","ok":false,"why":["页面报错 ≤ 0"],"got":["现有 3 条，最近一条：boom"]}]}"##;
        assert!(
            status.resolve_browser_cmd(&cmd.id, verdict.to_owned()),
            "交活该被认领"
        );
        let text = call.await.expect("工具协程没崩").expect("页面回了话");
        assert_eq!(text, verdict, "结论原文要一字不改地交回模型");
        assert!(status.pending_browser_cmds().is_empty(), "交完活不该留待办");
    }

    /// `reload` 也一样在挂单前过一遍：整页就一个目标，`selector` / `value` 两格都不占，
    /// 但地址照样得带 `http(s)://`（不然没人去领这条活，只能等满 25 秒）。
    #[tokio::test]
    async fn reload_queues_without_selector_or_value() {
        let t = TempDir::new("act-reload");
        let ctx = ctx_for(&t, Access::WorkdirWrite, "r-reload");
        let status = std::sync::Arc::clone(&ctx.status);
        let call = tokio::spawn(async move {
            browser_act_in(&ctx, "http://localhost:5173", "reload", "", "").await
        });
        let cmd = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Some(c) = status.pending_browser_cmds().pop() {
                    return c;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("5 秒内该挂上这条待办");
        assert_eq!(cmd.action, "reload");
        assert!(
            cmd.selector.is_empty() && cmd.value.is_empty(),
            "两格都不该占：{cmd:?}"
        );
        let fresh = r#"{"action":"reload","url":"http://localhost:5173/","errors_before":2}"#;
        assert!(status.resolve_browser_cmd(&cmd.id, fresh.to_owned()));
        assert_eq!(
            call.await.expect("工具协程没崩").expect("页面回了话"),
            fresh
        );

        let t2 = TempDir::new("act-reload-bad");
        let ctx2 = ctx_for(&t2, Access::WorkdirWrite, "r-reload-bad");
        assert!(
            browser_act_in(&ctx2, "localhost:5173", "reload", "", "")
                .await
                .is_err(),
            "reload 也要带 http(s)://"
        );
        assert!(
            ctx2.status.pending_browser_cmds().is_empty(),
            "校验失败不该留下待办"
        );
    }

    /// 定时任务那 5 个工具也在同一个集合里（对话里能建 / 查 / 改 / 试跑 / 删）。
    #[test]
    fn schedule_tools_are_registered_too() {
        let t = TempDir::new("tools-sched");
        let status = crate::status::Status::new(&[]);
        let set = tools(
            t.path(),
            std::sync::Arc::new(status),
            "run_x",
            Access::WorkdirWrite,
            "conn-x",
            None,
            None,
            &crate::config::WebSettings::default(),
        );
        let names: Vec<String> = set.iter().map(|tl| tl.name().to_string()).collect();
        for want in [
            "schedule_create",
            "schedule_list",
            "schedule_update",
            "schedule_run_now",
            "schedule_delete",
        ] {
            assert!(names.iter().any(|n| n == want), "缺工具 {want}：{names:?}");
        }
    }

    /// 零配置也有 `web_search`（免费兜底）；两个联网工具各有独立关闭开关。
    #[test]
    fn web_tools_follow_the_config() {
        let t = TempDir::new("tools-web");
        let names_with = |web: &crate::config::WebSettings| -> Vec<String> {
            tools(
                t.path(),
                std::sync::Arc::new(crate::status::Status::new(&[])),
                "run_x",
                Access::default(),
                "conn-x",
                None,
                None,
                web,
            )
            .iter()
            .map(|tl| tl.name().to_string())
            .collect()
        };

        // 默认：两个工具都有；搜索自己的服务缺省时走免费通道。
        let plain = names_with(&crate::config::WebSettings::default());
        assert!(plain.iter().any(|n| n == "web_fetch"), "{plain:?}");
        assert!(plain.iter().any(|n| n == "web_search"), "{plain:?}");

        // 配了 Tavily ⇒ `web_search` 出现。
        let with_search = crate::config::WebSettings {
            search: Some(crate::config::SearchSettings {
                kind: "tavily".into(),
                api_key: Some("tvly-x".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let got = names_with(&with_search);
        assert!(got.iter().any(|n| n == "web_search"), "{got:?}");

        // 关掉读网页 ⇒ `web_fetch` 也不该有（企业内网 / 不想让模型出网）。
        let off = crate::config::WebSettings {
            search_enabled: false,
            fetch: crate::config::FetchSettings {
                enabled: false,
                ..Default::default()
            },
            ..Default::default()
        };
        let got = names_with(&off);
        assert!(
            !got.iter().any(|n| n == "web_fetch"),
            "关掉了就不该有 web_fetch：{got:?}"
        );
        assert!(
            !got.iter().any(|n| n == "web_search"),
            "关掉了就不该有 web_search：{got:?}"
        );
    }

    /// 群机器人那条会话（`im-` 前缀）才载入 `im_fetch_history`；别的会话一律没有。
    ///
    /// 这是「工具按会话来源加载」的唯一判据（2026-10-23 用户拍板），所以钉住两边：
    /// `im-` 有、`thread-` 没有 —— 少一边就等于判据失效。
    #[test]
    fn im_history_tool_only_for_im_threads() {
        let t = TempDir::new("tools-im");
        let names_of = |thread_id: Option<&str>| -> Vec<String> {
            tools(
                t.path(),
                std::sync::Arc::new(crate::status::Status::new(&[])),
                "run_x",
                Access::default(),
                "conn-x",
                thread_id,
                None,
                &crate::config::WebSettings::default(),
            )
            .iter()
            .map(|tl| tl.name().to_string())
            .collect()
        };
        let im = names_of(Some("im-0123456789abcdef"));
        assert!(
            im.iter().any(|n| n == "im_fetch_history"),
            "群机器人会话该有 im_fetch_history：{im:?}"
        );
        let plain = names_of(Some("thread-abc"));
        assert!(
            !plain.iter().any(|n| n == "im_fetch_history"),
            "普通会话不该有 im_fetch_history：{plain:?}"
        );
        let none = names_of(None);
        assert!(
            !none.iter().any(|n| n == "im_fetch_history"),
            "没有 thread_id 更不该有 im_fetch_history：{none:?}"
        );
    }
}
