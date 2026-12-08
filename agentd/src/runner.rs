//! 事件循环：每个 connection 一条长轮询，命中规则就把 agent 命令拉起来。
//!
//! **它不是 MCP 服务** —— 不监听端口、不碰 MCP。agent 自己按 stdio 接 `projecty-mcp`，
//! 「以什么身份操作」由那个 agent 的 MCP 配置决定。

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::assistant::local::Access;
use crate::config::{AssistantSettings, Connection, OnStart};
use crate::status::{Artifact, RunRecord, Status, Trigger};

#[derive(Debug, Deserialize)]
struct Envelope<T> {
    data: T,
}

#[derive(Debug, Deserialize)]
struct EventsPage {
    events: Vec<Event>,
    cursor: Option<Uuid>,
    /// 当前后端自身版本。skip（空字符串 = dev）也能 parse。
    #[serde(default)]
    server_version: Option<String>,
    /// 后端对 agentd 的最低版本要求。
    #[serde(default)]
    min_projecty_version: Option<String>,
    /// 是否强制更新（后端加了破坏性变更）。
    #[serde(default)]
    force_update: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub id: Uuid,
    pub kind: String,
    pub event_type: Option<String>,
    /// 「我在这条任务里的角色」：`assignee` / `reviewer` / `reporter` / `other`。
    /// 告警类无任务角色 ⇒ `None`。
    #[serde(default)]
    pub recipient_role: Option<String>,
    /// 文档类事件（`doc.mentioned`）的深链目标；任务 / 告警类为 `None`。
    pub wiki_id: Option<Uuid>,
    pub project_key: Option<String>,
    pub task_key: Option<String>,
    pub actor_name: String,
    pub summary: String,
}

/// 已处理事件 id 的记忆上限 —— 只为「同一事件被重投时不重复开工」，不需要无限大。
const SEEN_CAP: usize = 2000;
/// 请求出错后的退避。
const ERROR_BACKOFF: Duration = Duration::from_secs(15);

/// 执行状态的字面量 —— 内存、磁盘历史、界面三处认的都是这几个值。
/// ⚠️ 加新状态要同时看 `ui-app` 的 `runState`（`api/types.ts`，界面判状态的入口）。
const RUNNING: &str = "running";
const OK: &str = "ok";
const FAILED: &str = "failed";
const STOPPED: &str = "stopped";

/// 人在工作台发一条消息触发的执行（其余都是定时任务 / 群机器人 / 无人值守）。
const MANUAL_EVENT: &str = "manual.run";

/// 定时任务到点触发的执行。`schedules.rs` 造 `Trigger` 时写它，这里据此改拼提示词。
pub const SCHEDULE_EVENT: &str = "schedule.run";

/// 定时任务触发时钉在正文前的固定上下文：调度节奏已由Projecty设好，agent 不许再造一套。
///
/// 2026-11-22 用户实测：Cursor 收到「帮我建一个每天拉 hacknews 的定时任务」后，真去建了
/// 一个 `sleep 24h` 常驻 shell 再 watch 它，prompt 永远收不到结束信号 ⇒ run 挂死。
/// 只靠「不喂任务标题」挡不住——用户自己写的 prompt 里就有「定时任务」四个字。
/// 放在 `builtin_prompt_with` 这一处，内置助手 / ACP、首轮 / 复用会话的续接轮全覆盖
/// （`command_for_with` 用它构造初始 prompt，`model_prompt_with` 也走它）。
const SCHEDULE_TASK_PREAMBLE: &str = "这是一条定时任务触发，执行节奏已由Projecty设定，不要创建任何定时任务、循环脚本或 cron，只做下面这一件事：";

/// 「停止执行」发出 TERM 之后等多久补 KILL。
const STOP_GRACE: Duration = Duration::from_secs(5);

/// ACP 静默看门狗：连续这么久没有任何新输出（也没有人在审批卡上等）才判这一轮死了。
///
/// ⚠️ 不是「执行超时」—— 只要 agent 还在吐任何一行（正文 / 思考 / 工具 / 错误）就重置；
///    绝不抢在慢思考 / 慢工具前面宣布结束（用户否决过抢话兜底）。专治 agent 内部已经
///    放弃、却既不回 `stopReason` 也不报错的静默挂死（2026-11-22 opencode 免费额度耗尽）。
const ACP_SILENCE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// 心跳检查间隔：比超时短得多即可，别跟着每行输出跑。
const ACP_SILENCE_POLL: Duration = Duration::from_secs(2);

/// 单轮超时到点时这一轮还没挂上进程（`Starting`），多久后再补一次停止。
const WATCHDOG_RETRY: Duration = Duration::from_secs(2);

/// 承接会话被人占着时，无人值守最多等多久（每 [`USER_BUSY_POLL`] 看一眼）。
///
/// 2026-10-28 用户：「人进入会话的时候无人值守不能执行（排队）」。等不到就走人 ——
/// 任务类事件有状态池兜底（任务还在待办里，下一拍还会派），不该一直堵在这儿。
const USER_BUSY_WAIT: Duration = Duration::from_secs(300);
const USER_BUSY_POLL: Duration = Duration::from_secs(5);

/// 活动流一次最多拉多少条（后端上限 200）。
const ACTIVITY_LIMIT: u64 = 200;
/// 有执行在跑时的轮询间隔 —— 用户在盯着界面看，要「实时」。
const ACTIVITY_FAST: Duration = Duration::from_secs(2);
/// 空闲时的轮询间隔 —— 只是让游标别落后太多，没必要 2 秒一次。
const ACTIVITY_IDLE: Duration = Duration::from_secs(15);

/// 去重表：集合 + 插入顺序，超上限时淘汰最老的。
struct Seen {
    set: HashSet<Uuid>,
    order: VecDeque<Uuid>,
}

impl Seen {
    fn new() -> Self {
        Self {
            set: HashSet::new(),
            order: VecDeque::new(),
        }
    }
    /// 返回 true = 第一次见（该处理）；false = 重复投递（跳过）。
    fn insert(&mut self, id: Uuid) -> bool {
        if !self.set.insert(id) {
            return false;
        }
        self.order.push_back(id);
        while self.order.len() > SEEN_CAP {
            if let Some(old) = self.order.pop_front() {
                self.set.remove(&old);
            }
        }
        true
    }
}

pub async fn run_connection(
    conn: Connection,
    default_api_url: String,
    status: Arc<Status>,
    assistant: AssistantSettings,
) -> Result<()> {
    // ⚠️ 唯一出口：连接级 `api_url` 优先，否则回落**顶层**（见 `config::resolve_api_url`）。
    let base = crate::config::resolve_api_url(&conn, &default_api_url).to_owned();
    let events_url = format!("{base}/api/v1/agent/events");

    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        "X-API-Key",
        reqwest::header::HeaderValue::from_str(conn.api_key.trim())
            .with_context(|| format!("connection「{}」的 api_key 含非法字符", conn.name))?,
    );
    let client = Client::builder()
        .default_headers(headers)
        // 长轮询最长挂 55s，客户端超时必须更大，否则自己把自己掐断。
        .timeout(Duration::from_secs(120))
        .build()?;

    // 并发用**两层**信号量实现（先全局、再连接，走 `status.run_slot` —— 拿票的唯一出口）；
    // 许可在**拉起命令前**获取 ⇒ 拉满时轮询会停下等，自然形成背压
    // （不推进游标 = 事件不会丢，只是晚一点处理）。
    // ⚠️⚠️ 信号量**不是这里新建的** —— 与工作台会话 / 定时任务 / 群机器人**共用同一份
    //     额度**。各建一个就等于各有一份，「最多同时跑几个 agent」就不成立了。

    let cursor_path = cursor_file(&conn.name);
    let mut cursor: Option<Uuid> = match conn.on_start {
        OnStart::Now => None,
        OnStart::Resume => read_cursor(&cursor_path),
    };
    if !conn.enabled {
        tracing::warn!(connection = %conn.name, "该连接已暂停自动执行：事件照收，但不跑命令");
    }
    tracing::info!(
        connection = %conn.name,
        url = %events_url,
        on_start = ?conn.on_start,
        cursor = ?cursor,
        enabled = conn.enabled,
        "开始监听"
    );

    let mut seen = Seen::new();
    // 版本警告节流：每次 poll 都打 warn 会刷屏，所以只在状态变化时打一条
    let mut warned_need_update = false;
    // 无人值守扫描的节流：上次扫描时间。
    // ⚠️「这条任务刚跑过」的退避**不在这里** —— 它在 `sweep::Ledger`（进程级 + 落盘）：
    //    原来放这个栈上，而每次保存配置都会重建 `run_connection` ⇒ 退避被清空 ⇒
    //    26 秒后又挑中同一条任务（2026-10-29 实测，见 `sweep.rs` 那段注释）。
    let mut last_sweep: Option<std::time::Instant> = None;
    // 先当「版本未知」：第一次成功轮询（带版本信息）之后才允许扫描干活。
    let mut blocked_by_version = true;

    loop {
        // 状态扫描先跑：长轮询一挂就是 25s，只有事件到达才提前醒 ——
        // 待办不该等事件（事件只是「更快知道」，不是「唯一入口」）。
        if conn.enabled && !blocked_by_version {
            let due = last_sweep
                .map(|t| t.elapsed() >= crate::sweep::SWEEP_INTERVAL)
                .unwrap_or(true);
            if due {
                last_sweep = Some(std::time::Instant::now());
                crate::sweep::run(&conn, &client, &base, &status, &assistant).await;
            }
        }
        match poll_once(&client, &events_url, cursor, conn.wait_secs).await {
            Ok(page) => {
                status.online(&conn.name);

                // 把后端版本信息落进 Status —— UI 里马上就能看到。
                status.update_version(crate::status::VersionInfo {
                    server_version: page.server_version.clone(),
                    min_projecty_version: page.min_projecty_version.clone(),
                    force_update: page.force_update,
                });

                // ── 版本比对（piggyback 在 poll 响应里，零额外请求） ──
                let update_block = check_update(&page, &mut warned_need_update, &conn.name, &base);
                blocked_by_version = update_block;

                if !page.events.is_empty() {
                    tracing::info!(connection = %conn.name, count = page.events.len(), "收到事件");
                }
                // 收到任务类事件 = 「状态可能变了」⇒ 这一拍结束后立刻扫一次，
                // 不用等下一个 60 秒（该不该动手仍由扫描按状态/冷静期决定）。
                let mut wake = false;
                for ev in &page.events {
                    if !seen.insert(ev.id) {
                        tracing::debug!(connection = %conn.name, id = %ev.id, "事件已处理过，跳过");
                        continue;
                    }
                    // 手动模式（`enabled=false`，默认）：事件照收、游标照常推进，
                    // 但**不自动跑** —— 只给提示音，人在消息通知面板里看到它（拖进输入框 / `@` 引用）。
                    // ⚠️ 2026-10-18：本地「待确认队列」整条删除（`Status::pending` /
                    //    `/api/pending/dismiss` / 界面上的待办区块）。通知的真相在后端通知表里，
                    //    agentd 再存一份就是两份真相。
                    if !conn.enabled {
                        tracing::info!(
                            connection = %conn.name,
                            event = ?ev.event_type,
                            task = ?ev.task_key,
                            "手动模式：不自动执行（只提醒）"
                        );
                        // 出声走 GUI 事件（`gui::event_heard`）：跟完成 / 等人答共用
                        // 「窗口不在前台才响」这一道闸 —— 以前在这条线程直接出声，
                        // 正看着窗口也被吵（2026-11-15 用户：提示音的范围跟描述对不上）。
                        // `--no-ui` 没有窗口 ⇒ 静默，跟那两处一样。
                        crate::gui::event_heard();
                        continue;
                    }
                    // 版本落后：跳过 dispatch，事件照收不误（游标照常推进，避免重复投递时被认为是新的）。
                    if update_block {
                        tracing::warn!(
                            connection = %conn.name,
                            event = %ev.event_type.clone().unwrap_or_default(),
                            task_key = ?ev.task_key,
                            "因版本落后暂不执行；升级Projecty Agent后自动恢复"
                        );
                        continue;
                    }
                    // 事件按「有没有状态可扫」分流（2026-10-28 用户拍板：无人值守 = 状态驱动，
                    // 事件只做唤醒）：
                    //  - 任务状态类 ⇒ 只叫醒扫描，跑不跑由 `sweep` 按勾选项 + 冷静期决定；
                    //  - 任务里 @我 / 文档提及批注 ⇒ 没有「状态池」可扫，勾了就直接处理；
                    //  - 其余（里程碑 / 变更待审批…）⇒ 只留通知，不跑。
                    match ev.event_type.as_deref() {
                        Some("doc.mentioned" | "doc.annotated") => {
                            if conn.unattended_scope.docs {
                                dispatch(&conn, ev, &status, &assistant, &base).await;
                            } else {
                                tracing::debug!(connection = %conn.name, "文档类事件：未勾选，不处理");
                            }
                        }
                        Some("task.mentioned") => {
                            if conn.unattended_scope.mentions {
                                dispatch(&conn, ev, &status, &assistant, &base).await;
                            } else {
                                tracing::debug!(connection = %conn.name, "任务 @我：未勾选，不处理");
                            }
                        }
                        Some(
                            "task.assigned"
                            | "task.review_requested"
                            | "task.status_changed"
                            | "task.unblocked"
                            | "task.parent_ready",
                        ) => wake = true,
                        other => {
                            tracing::debug!(
                                connection = %conn.name,
                                event = ?other,
                                "这类事件只留通知，不自动执行"
                            );
                        }
                    }
                }
                if conn.enabled && !update_block && (wake || last_sweep.is_none()) {
                    last_sweep = Some(std::time::Instant::now());
                    crate::sweep::run(&conn, &client, &base, &status, &assistant).await;
                }
                if let Some(c) = page.cursor {
                    cursor = Some(c);
                    if conn.on_start == OnStart::Resume {
                        write_cursor(&cursor_path, c);
                    }
                }
            }
            Err(e) => {
                let msg = format!("{e:#}");
                status.error(&conn.name, msg.clone());
                tracing::warn!(
                    connection = %conn.name,
                    error = %msg,
                    "拉取失败，{:?} 后重试",
                    ERROR_BACKOFF
                );
                tokio::time::sleep(ERROR_BACKOFF).await;
            }
        }
    }
}

/// 拉一次（长轮询：后端没有新事件时会挂住 `wait_secs` 秒）。
async fn poll_once(
    client: &Client,
    url: &str,
    cursor: Option<Uuid>,
    wait_secs: u64,
) -> Result<EventsPage> {
    let mut req = client.get(url).query(&[("wait", wait_secs.to_string())]);
    if let Some(c) = cursor {
        req = req.query(&[("since", c.to_string())]);
    }
    let resp = req.send().await.context("请求事件通道失败")?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        bail!("事件通道返回 {}：{}", status, body.trim());
    }
    let env: Envelope<EventsPage> = resp.json().await.context("解析事件响应失败")?;
    Ok(env.data)
}

/// 每次 poll 后比对版本：后端说 min_projecty_version > 本地 VERSION →
/// 需要升级；force_update=true → 必须升级、否则拒绝执行新事件。
///
/// 返回 true = **阻塞执行**（skip dispatch 但继续 poll）。
fn check_update(page: &EventsPage, warned: &mut bool, conn_name: &str, base: &str) -> bool {
    let Some(min_required) = page.min_projecty_version.as_deref() else {
        // 老后端（没有这个字段）或 dev 版本后端：跳过比对
        return false;
    };

    let local = crate::version::VERSION;
    let server_v = page.server_version.as_deref().unwrap_or("?");
    let force = page.force_update.unwrap_or(false);

    if crate::version::is_at_least(local, min_required) {
        // 版本够，恢复告警节流标志（下次落后再 warn）
        *warned = false;
        return false;
    }

    // 版本不够：打一次 warn（节流，不刷屏）
    if !*warned {
        let hint = if force {
            "强制更新"
        } else {
            "建议更新"
        };
        // 升级命令按本机平台给：Windows 走 PowerShell，别让用户再去开 Git Bash。
        // ⚠️ 必须用 `base`（服务器地址），不能拿 `server_v`（版本号）拼 URL；
        //    路径也要和后端 `routes.rs` 一致 —— 早期这两处都错过，提示照抄会 404。
        let upgrade = if cfg!(target_os = "windows") {
            format!("irm {base}/api/v1/agent-skills/projecty/install.ps1 | iex")
        } else {
            format!("curl -fsSL {base}/api/v1/agent-skills/projecty/install.sh | sh")
        };
        tracing::warn!(
            connection = %conn_name,
            local = local,
            server = server_v,
            min_required = min_required,
            "Projecty Agent版本落后（{hint}）。请升级后恢复执行：{upgrade}"
        );
        *warned = true;
    }

    // 强更 → 阻塞执行（只收不跑）；非强更 → 只警告不阻塞
    force
}

/// 事件 → 拉起命令。
///
/// ⚠️ **这里不做任何事件名过滤。** 能走到这里的每一条都是后端筛过的「轮到我」，
/// 收到就做（见 `agent_channel::service::actionable_notification`）。运行器里既不配
/// 角色、也不配事件 —— 那是「我是谁 / 我该管哪些事」，一把 API Key 已经说清了。
pub(crate) async fn dispatch(
    conn: &Connection,
    ev: &Event,
    status: &Arc<Status>,
    assistant: &AssistantSettings,
    base: &str,
) {
    dispatch_with(conn, ev, status, assistant, base, None).await;
}

/// [`dispatch`] 的本体。`claim = Some` 表示调用方**已经**占住了这条会话
/// （`sweep::fire` 先占再 spawn —— 占位失败就不该记退避，见那里）。
pub(crate) async fn dispatch_with(
    conn: &Connection,
    ev: &Event,
    status: &Arc<Status>,
    assistant: &AssistantSettings,
    base: &str,
    claim: Option<crate::status::ThreadClaim>,
) {
    // ⚠️ 只做「有没有对外事件名」这个判断，不接住它的值：事件类型由 `run_proactive`
    //    从 `trigger_of(ev)` 里取（三种自动化共用那一条链，这里再存一份就是两份真值）。
    if ev.event_type.is_none() {
        // 里程碑到期 / 周期开关这类「没有对外事件名」的通知会走到这里，跳过是对的。
        tracing::debug!(connection = %conn.name, kind = %ev.kind, "事件没有对外事件名，跳过");
        return;
    }

    // ── 承接会话：无人值守的一切属性都从它来（2026-10-23 用户拍板）──
    // 用户在「消息通知」面板里开无人值守时挑的那条会话（`Connection::unattended_thread`）。
    // 客户端 = `Thread.client`、工作目录 = `Thread.workdir`、上文 = 它的历史记录 ——
    // 不再有「按连接派生的会话 id」「连接上另存一个客户端」这两层。跟定时任务一个形状：
    // **一条自动化条目绑一条会话，会话说它用什么跑**。
    //
    // ⚠️ 没选 / 选的那条被删了 ⇒ **不跑，也不重建**：重建会造出「删了又回来」的会话。
    //    面板上 `problem` 会说明，用户重选即可 —— 事件本身在通知表里，不会丢。
    let Some(thread) = conn
        .unattended_thread
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|id| crate::threads::find(&conn.name, id))
    else {
        tracing::warn!(
            connection = %conn.name,
            thread = ?conn.unattended_thread,
            "无人值守没有可用的承接会话（没选或已被删除），这条事件不跑"
        );
        return;
    };
    let client = crate::clients::client_of(thread.client.as_deref()).to_owned();
    // 目录：会话自己的 → 连接的（会话可能是「没设目录」建的，跟定时任务同一套兜底）。
    let dir = crate::config::filled(thread.workdir.as_deref())
        .or_else(|| crate::config::filled(conn.workdir.as_deref()))
        .map(std::path::PathBuf::from);
    let thread_id = thread.id.clone();

    // 人在用这条会话 ⇒ 排队等（2026-10-28 用户：「人进入会话的时候无人值守不能执行，
    // 排队」）。判据含 `idle`：CLI 答完停在输入框时那条 PTY 还活着，管道这时候跑就是
    // 两个进程持有同一个 CLI 会话（交互进程内存里是旧副本，它下一次写会把这一轮覆盖掉）。
    if !wait_thread_idle(&status, &conn.name, &thread_id).await {
        tracing::info!(
            connection = %conn.name,
            thread = %thread_id,
            event = ?ev.event_type,
            "承接会话一直有人在用，这一轮跳过"
        );
        return;
    }

    // 同一会话同时只跑一轮 —— 全局约束（2026-10-28 用户）。这里拿的是**占位凭证**，
    // 不是「查一眼」：查询和拉起之间还要拿并发票、拼上文，两个触发同时查完就会并行两轮
    // （见 `Status::try_claim_thread`）。凭证带进下面那条任务，这一轮结束才放回。
    //
    // ⚠️ 承接会话**只能有一条**（`Connection::unattended_thread`），永远不做会话池 ——
    //    无人值守也是「一个人」，上下文必须连成一条（理由写在那个字段的文档里）。
    //    所以这里的语义是「这一条事件等一等 / 跳过」，不是「另找一条空闲会话跑」。
    //
    // 正在跑就跳过这一条：任务类事件由状态扫描兜底（任务还在待办/评审里，下一拍自然会
    // 看到），不需要排队；任务 @我 / 文档事件这类没有状态池的，跳过就是这条不处理
    // （人还在通知里看得到）。
    let claim = match claim {
        Some(c) => c,
        None => match status.try_claim_thread(&conn.name, &thread_id) {
            Some(c) => c,
            None => {
                tracing::info!(
                    connection = %conn.name,
                    thread = %thread_id,
                    event = ?ev.event_type,
                    "承接会话正在执行，这条先跳过"
                );
                return;
            }
        },
    };

    // 权限：**跟着承接会话走**（2026-10-23 用户：「无人值守本身是跟着会话来的，
    // 本来也是可配置的」）—— 那条会话在界面底栏是什么档，自动执行就是什么档；
    // 没存过（老会话 / 没在界面里跑过）⇒ 默认权限。碰到要授权的（敏感文件 / 目录外 / 删东西 / 丢改动）
    // 由 `approval::ensure_allowed` 直接拒 —— 无人值守没人可问（下面已 `mark_unattended`）。
    let conn_access = thread.access.unwrap_or_default();

    // 两层票（先全局、再连接）拿不到就一直等（见上面关于背压的说明）。
    let slot = status.run_slot(&conn.name, conn.max_concurrent).await;

    let conn2 = conn.clone();
    let conn_name = conn.name.clone();
    // 单轮时间预算（无人值守限定的那个分钟数；`0` = 用户明确关了上限）。
    let max_minutes = conn.unattended_scope.max_minutes;
    let trigger = trigger_of(ev);
    let status = status.clone();
    let assistant = assistant.clone();
    let base = base.to_owned();
    tokio::spawn(async move {
        let _slot = slot;
        // 凭证跟这一轮**同生共死**：放到这里而不是 dispatch 返回就丢。
        let _claim = claim;
        let run_id = Uuid::now_v7().to_string();
        // 无人值守：要授权的操作直接拒，不挂 600 秒等人（见 `assistant::approval`）。
        status.mark_unattended(&run_id);
        // ── 单轮时间预算 ──
        // 没人看着的时候最怕「一直不结束」：CLI 卡在交互提示、工具 / 网络挂住，这一轮会
        // 永远停在运行中；而同一会话同时只跑一轮 ⇒ 后面的任务全排死。到点走「停止执行」
        // 同一条路径（CLI 杀进程树、内置助手置停止意图），结束原因写清楚是超时。
        // `0` = 用户明确关掉上限，不启 watchdog。
        if max_minutes > 0 {
            let st = status.clone();
            let rid = run_id.clone();
            let cn = conn_name.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(max_minutes.saturating_mul(60))).await;
                let reason = format!("无人值守单轮超时（已跑 {max_minutes} 分钟）");
                // ⚠️ 到点时这一轮可能还停在 `Starting`（拼上文 / 连 MCP / 起进程）：
                //    那时 `request_stop_with_reason` 只置意图、没 pid 可发信号，返回 `None`。
                //    停不成就等它挂上进程再补一次 —— 一次就放弃的话，超时等于没发生。
                loop {
                    match stop_run_with_reason(&st, &rid, &reason) {
                        Ok(()) => {
                            // 停住了再落这一句：撞上超时的轮次，界面 / 会话里得看得到原因。
                            // （反过来先落行的话，这一轮已经结束的情况下会在内存里凭空多一个
                            //   live buffer。）
                            st.push_live_line(
                                &rid,
                                crate::stream::LiveLine::new(
                                    crate::stream::KIND_TEXT,
                                    format!(
                                        "已跑 {max_minutes} 分钟，先停下"
                                    ),
                                ),
                            );
                            tracing::warn!(
                                connection = %cn,
                                run = %rid,
                                minutes = max_minutes,
                                "无人值守单轮超时，停止执行"
                            );
                            break;
                        }
                        Err(_) if st.is_live(&rid) => {
                            // 还在准备阶段：意图已置下，等进程起来再来一次。
                            tokio::time::sleep(WATCHDOG_RETRY).await;
                        }
                        // 已经结束了：watchdog 无事可做（最常见的正常结局）。
                        Err(_) => {
                            tracing::debug!(connection = %cn, run = %rid, "watchdog：这一轮已经结束");
                            break;
                        }
                    }
                }
            });
        }
        // 推一下 `updated_at` / `turns`（跟定时任务 `tick_once` 里那一句同义）。
        // ⚠️ 会话上面已经 `find` 过 ⇒ 这里不可能新建；`None` = 不碰客户端。
        if let Err(e) = crate::threads::ensure(&conn_name, &thread_id, None, "", None) {
            tracing::warn!(connection = %conn_name, error = %format!("{e:#}"), "无人值守会话推时间失败");
        }

        // ── 执行：跟定时任务 / 群派活**同一条链**（`run_proactive` 内部再按客户端分流）──
        // ⚠️ 2026-10-23 用户：「无人值守所有的执行都是连接身份下的一个会话，数据本体上跟
        //    定时任务、群机器人没有任何区别」。原来这里自己 if/else 分流，内置那支**直接**
        //    调 `spawn_run_builtin` ⇒ 绕过 `run_proactive` 里的上文拼装，于是「事件执行看不见
        //    这条会话之前聊过什么」—— 那是分流分出来的 bug，不是设计。
        //    现在一律走 `run_proactive`：上文 / 快照 / 会话续接 / 无人值守拦截都在那一处。
        // ⚠️ `prompt` 传空串：事件本身就是指令，`run_proactive` 会拿 `ev` 拼
        //    （`builtin_prompt_with`）。传拼好的进去会拼两遍。
        run_proactive(
            conn2,
            &client,
            dir,
            String::new(),
            Vec::new(),
            Vec::new(),
            None,
            conn_access,
            None,
            status,
            run_id,
            thread_id,
            assistant,
            base,
            Some(trigger),
            // 无人值守（事件通道）不是群机器人会话 —— 不接 IM。
            None,
        )
        .await;
    });
}

/// 拼「上文」时最多往回翻多少条历史（再按内置 + 同目录的判据筛）。
/// 多读一些是故意的：中间夹几条外部 CLI 的执行也不该把上下文打断。
const THREAD_SCAN: usize = 60;

/// 主动发起一轮执行。**三种自动化（定时任务 / 群机器人 / 无人值守）和界面聊天共用它** ——
/// 「谁让它跑的」只由 `trigger_override` 表达，执行链本身只有这一条。
///
/// - 内置助手：这里拼上文（`model_prompt_with`）后跑 agent loop（`spawn_run_builtin`）；
/// - 外部 CLI：`command_for_with` 解析命令 → 管道执行（`spawn_run`），并按会话续接。
///
/// Agent 通过自己的 MCP 工具去Projecty建任务 / 推进状态 —— 所以「任务」由它自己落地，
/// 这里只负责用所选客户端把它拉起来、并把这次执行记进历史。
/// `trigger_override = None` 时事件字段用合成的 `manual.run`（界面里人开口那种）。
///
/// `run_id` 由界面层生成并回传 —— 界面「发起任务」之后要直接进执行视图，响应里得带 id。
pub async fn run_proactive(
    conn: Connection,
    // 这条会话用哪个客户端跑（会话级：调用方已按「会话存的 → 请求带的 → 内置助手」兜底）。
    client: &str,
    dir: Option<PathBuf>,
    prompt: String,
    // 这次要一并送给模型的图片（界面聊天里传上来的；空 = 只有文字）。
    // ⚠️ 只有内置助手这条路收图片 —— 外部 CLI 那一路是「把指令喂给一个子进程」，
    //    图片得由那个 CLI 自己去读文件，agentd 插不上手。
    images: Vec<crate::assistant::ImagePart>,
    // 这一轮附带的文件（相对工作目录，按用户放置的顺序）—— **只落进记录给界面画 chip**，
    // 模型拿到的仍然是 prompt 里的裸路径。外部 CLI 那一路为空。
    attachments: Vec<String>,
    // 输入框里**原样**的文字 + chip（只落进记录，气泡按它回显）。
    // ⚠️ 跟 `prompt` 不是一回事：`prompt` 里 chip 已经展开成路径 / 行号 / 附录了。
    display: Option<crate::status::RunDisplay>,
    // 这次会话的文件访问档位（三档，见 `assistant::local::Access`）—— 人在界面上跑的
    // 这一条由界面底栏那个开关映射（会话维度）；三种自动化各自可配（2026-10-23 用户）：
    // `dispatch` 传承接会话的档位、`tick_once` 传 `Job.access`、`im::run::go` 传机器人的 `access`。
    access: Access,
    // 云端写权限档位的**可选覆盖**（docs/36 C7）：定时任务只有只读 / 放开两档，
    // `None` = 跟随这条会话的配置（工作台手动 / 群会话 / 无人值守都传 None）。
    cloud_mode: Option<crate::assistant::cloud_access::CloudMode>,
    status: Arc<Status>,
    run_id: String,
    // 这条执行属于哪条会话（`crate::threads`）—— **必填**。
    // 2026-11-02 起盘上的轮次按会话分文件（`history/<连接名>/<会话 id>.jsonl`），
    // 一条轮次必须归属某条会话：人在界面发的由 SPA 建 id、定时任务一条、一个群一条、
    // 无人值守一条 —— 没有「先挂在连接上、等以后归会话」这种中间态。
    thread_id: String,
    assistant: AssistantSettings,
    default_api_url: String,
    // 触发来源覆盖：`Some` = 不是人开口（定时任务），事件类型和流程起点都用它；
    // `None` = 现有行为（`manual.run`，人在工作台发一条消息）。
    trigger_override: Option<Trigger>,
    // IM 运行状态（群机器人那一路传 `Some` —— `ask_user` 桥 / `im_fetch_history`
    // 反查「这轮 run 是哪个群」用；工作台 / 定时任务传 `None`）。
    im: Option<Arc<crate::im::ImState>>,
) {
    // 有没有人在看：`trigger_override` 有值 = 定时任务 / 群机器人发起的（无人值守），
    // 这时**绝不能开交互式终端**（TUI 答完不退出 ⇒ 这一轮永远「运行中」）。
    // ⚠️ 必须在下面那个 `match` 之前取 —— 它会把 `trigger_override` move 走。
    //
    // `manual` = **人开口**（工作台发的一条消息）。跟 `allow_terminal` 是同一个判据，
    // 但用途不同：下面拼给外部 CLI 的「补充指令」要看它 —— 手动发起时 `ev.summary`
    // **就是**用户原话，再当补充指令传一次会拼成「原话 + 补充指令：原话」，终端里
    // 会看到两遍（2026-10-24 用户问「带附件进终端发消息」时发现的）。
    let manual = trigger_override.is_none();
    let allow_terminal = manual;
    // 定时任务走**同一条执行链**，只是「谁让它跑的」不同：`ev` 也跟着换，
    // 否则喂给模型的指令里会写着「我」而不是「定时任务」。
    let (event_type, ev, trigger) = match trigger_override {
        Some(t) => {
            let ev = Event {
                id: Uuid::now_v7(),
                // `kind` 只用于日志：这里是「不是人开口」的那一类（定时任务 / 无人值守 / 群派活）。
                kind: "schedule".to_owned(),
                event_type: Some(t.event_type.clone()),
                recipient_role: None,
                // ⚠️ 任务 / 文档 / 项目上下文**必须带上**：外部 CLI 那一路的指令是
                //    `builtin_prompt_with(&ev, "")` 拼的，缺了 task_key 就少一句
                //    「先调用 get_task 看 X 的详情」（无人值守的事件正带着它）。
                wiki_id: t.wiki_id.as_deref().and_then(|s| Uuid::parse_str(s).ok()),
                project_key: t.project_key.clone(),
                task_key: t.task_key.clone(),
                actor_name: t.actor_name.clone(),
                summary: t.summary.clone(),
            };
            (t.event_type.clone(), ev, t)
        }
        None => {
            let ev = Event {
                id: Uuid::now_v7(),
                kind: "manual".to_owned(),
                event_type: Some(MANUAL_EVENT.to_owned()),
                recipient_role: None,
                wiki_id: None,
                project_key: None,
                task_key: None,
                actor_name: "我".to_owned(),
                summary: prompt.trim().to_owned(),
            };
            let t = trigger_of(&ev);
            (MANUAL_EVENT.to_owned(), ev, t)
        }
    };
    // 用户原话（界面的「上文回显」要它，喂模型的是拼过上文的整段）。
    // ⚠️ 事件自动执行（无人值守）没有「我说过什么」⇒ 空串落成 `None`，
    //    别在界面上留一条空白的回显。
    let user_prompt = if prompt.trim().is_empty() {
        None
    } else {
        Some(prompt.clone())
    };
    // ⚠️ 内置客户端：不拉子进程、不开终端，agentd 自己跑 agent loop。
    if crate::clients::is_builtin(client) {
        // 触发来源在函数头上已经定好（人开口 / 定时任务），这里不再自己推。
        // 身份跟连接走：生效 url = 连接级覆盖顶层（`resolve_api_url` 唯一出口）。
        let identity = crate::assistant::AgentIdentity {
            api_key: conn.api_key.clone(),
            api_url: crate::config::resolve_api_url(&conn, &default_api_url).to_owned(),
        };
        // ── 会话级档位覆盖（思考强度 / 上下文档位，2026-11-16 用户拍板绑会话）──
        // 这条会话上存了覆盖就**先套再走**：`prepare`（上文 / 压缩判据）、`spawn_run_builtin`
        // （agent loop）、记录里的模型名，全都吃同一份生效设置 —— 一个口子，下游无感。
        // 没有覆盖（含新建会话）= 原样（跟全局），正好是「新会话继承全局默认」。
        let thread = crate::threads::find(&conn.name, &thread_id);
        let assistant = crate::assistant::effective_settings(&assistant, thread.as_ref());

        // ── 先把这一轮登记成「运行中」：气泡立刻上屏，别让起跑前的压缩把界面晾着 ──
        // ⚠️ 排在压缩**之前**（2026-11-23 用户报「消息像被吞了」）：起跑前压缩是一次
        //    真实的模型调用（那次 7 秒）。原来登记排在压缩之后 ⇒ 那几秒 `/api/runs`
        //    一直 404，前端 `waitForRun` 只等 5 秒就放弃 ⇒ 输入框空了、中栏没新一轮，
        //    看着像消息没发出去（其实后台正在压缩）。跟 2026-11-01「回车等 1 秒」
        //    把登记挪到快照前同一个道理 —— 凡是慢的开工前步骤都不能挡登记。
        // `live` 是存活凭证，必须活到整轮结束（drop 即销账），所以交给
        // `spawn_run_builtin` 持有；`rec` 同理，收尾时用它构造终态，别在两处各建一份。
        let started = crate::status::now();
        let mut rec = RunSeed {
            id: run_id.clone(),
            at: started,
            event_type: event_type.clone(),
            task_key: ev.task_key.clone(),
            trigger: Some(trigger.clone()),
            thread_id: thread_id.clone(),
            program: crate::assistant::PROGRAM_LABEL.to_owned(),
            builtin: true,
            model: Some(crate::assistant::caps::effective_model(&assistant)),
            terminal: false,
            acp: false,
            workdir: dir.as_ref().map(|p| p.display().to_string()),
            full_access: access.is_full(),
            prompt: user_prompt.clone(),
            attachments: attachments.clone(),
            display: display.clone(),
            folded: None,
        };
        let live = status.begin_run(&conn.name, &run_id, Some(thread_id.as_str()));
        status.start_run(&conn.name, rec.starting(None));

        // ── 上文：同一条会话链（见 build_thread_for，链是唯一真源） ──
        // ⚠️ 不带的话，在历史会话里「接着说」时模型对之前聊过什么一无所知（每条消息都是
        //    一次全新执行）—— 2026-10-16 用户报「发消息会产生新的会话」的另一半根因。
        // ⚠️⚠️ **只带这条会话自己的上文**（2026-10-20 用户报「新开的会话，发消息却把
        //    另外对话的历史弄过来了」）：2026-11-02 重做后文件就是按会话分的 ⇒ 读
        //    `history/<连接>/<会话>.jsonl` 天生只有这一条线，不用再在内存里筛一遍。
        // ⚠️ 多读一些（`THREAD_SCAN`）：撞上有效输入预算 85% 那条线时，摘要点之前的轮次换成**一份
        //    主线摘要**（不是砍头、不是丢轮，见 `assistant::compaction`）。
        let recent =
            crate::history::load_recent(&conn.name, &thread_id, THREAD_SCAN).unwrap_or_default();
        // ③：上文只按连接组装 —— 一个连接可能换过工作目录，换目录的轮次照样连着，
        //    并会在上文里标注它当时在哪个目录。
        // ⚠️ 窗口 = 用户在设置里给这个模型填的那个数，**没有就是没有** ⇒ 这一轮落一条
        //    失败记录并点名去哪填（不猜预算，见 `assistant::context_window_of`）。
        // ⚠️ `prepare` 里含**起跑前的一次压缩**（撞上有效输入预算 85% 那条线才压，见 `assistant::compaction`）：
        //    那一次模型调用失败 ⇒ 这一轮**不带着砍过的原文硬跑**，照实落一条失败记录。
        //    它也是真实的一次模型调用（可能好几秒）⇒ 瀑布图记一段（登记提前后它挂在
        //    已存在的 run 上，`trace_take` 收尾时一样搬得走）。
        status.trace_begin(&run_id, "compact", "起跑前压缩");
        let last_ask = if prompt.trim().is_empty() {
            ev.summary.as_str()
        } else {
            prompt.as_str()
        };
        let prepared = crate::assistant::compaction::prepare(
            &recent, &conn.name, &thread_id, last_ask, &assistant,
        )
        .await;
        status.trace_end_kind(&run_id, "compact");
        let crate::assistant::compaction::Prepared { context, folded } = match prepared
            .map_err(|e| {
                let msg = format!("{e:#}");
                tracing::warn!(connection = %conn.name, error = %msg, "内置 agent 起跑前：上文没准备好");
                msg
            })
        {
            Ok(v) => v,
            Err(msg) => {
                // 这一轮**已经登记成 running**（气泡已上屏）⇒ 必须就地收尾成 failed，
                // 不能再用 `record_precheck_failed`（那是 insert 语义，会留下两条同 id）。
                // `finish_run` 用 upsert 覆盖同一条，并推终帧让界面收流、红条就地显示。
                live.end();
                status.finish_run(
                    &conn.name,
                    rec.done(RunDone {
                        state: FAILED,
                        ok: false,
                        detail: msg,
                        snapshot_end: None,
                        cli_session_id: None,
                        input_tokens: 0,
                        output_tokens: 0,
                        cached_input_tokens: 0,
                        peak_input_tokens: 0,
                        compressed: None,
                    }),
                    crate::history::RunOutput {
                        stdout: None,
                        stderr: None,
                    },
                );
                return;
            }
        };
        // 起跑前现压出来的那一份落进 rec，界面据此画「上下文已压缩」；点开看摘要。
        // `folded` 本身就是 `Option`（没到压缩线时是 None）。
        rec.folded = folded;
        let model_prompt = model_prompt_with(&context, &ev, &prompt);
        spawn_run_builtin(
            conn.name.clone(),
            event_type.to_owned(),
            // 用户自己说的那一句（不带拼好的上文）—— 轮内压缩摘要末尾要**原样**复述它。
            last_ask.to_owned(),
            model_prompt,
            dir,
            access,
            cloud_mode,
            images,
            assistant,
            identity,
            status,
            run_id,
            thread_id.clone(),
            // 提前建好的登记底稿 + 存活凭证：整轮只登记一次，收尾用同一份 rec。
            rec,
            live,
            im,
        )
        .await;
        return;
    }
    // ── 会话续接：「多次执行复用一个会话」的唯一依据 ──
    // 这条会话之前跑过、并且已经认领到 CLI 自己的会话 id ⇒ 这一轮接着那个会话跑。
    // 没有 ⇒ 当**第一轮**：不钉死 id，跑完由 `spawn_run_pipe` 从事件流里抠出来落回会话
    // （判据是「每次执行前现看一眼 `Thread.cli_session_id`」，不是「任务创建后的第一次」）。
    // ⚠️ **不钉死** `--session-id`：会话 id 一律跑完从事件流里抠（`stream::extract_session_id`），
    //    重复传可能报「already exists」⇒ 定时任务的重跑 / 立即运行会立刻炸。
    let session = crate::threads::find(&conn.name, &thread_id)
        .and_then(|t| crate::threads::resumable_session(&t).map(str::to_owned));
    // ⚠️ 第三参是「补充指令」，**必须传 `&prompt`**：原来这里写死空串，于是
    //    「定时任务的 prompt / 群里的那句话」在外部 CLI 那一路被整个丢掉，模型只看到
    //    事件标题。内置那一路一直是 `builtin_prompt_with(&ev, &prompt)`，两边该一致。
    // ⚠️ 但**手动发起时不能传**：`ev.summary` 就是用户原话，再传一次会拼成
    //    「原话\n\n补充指令：原话」（定时任务 / 群派活的 summary 是事件描述或标题，
    //    跟 prompt 是两段，那边才需要）。
    let extra = if manual { "" } else { prompt.as_str() };
    let mut launch = match command_for_with(client, &ev, extra, dir, session.as_deref(), allow_terminal) {
        Ok(a) => a,
        Err(e) => {
            tracing::error!(connection = %conn.name, error = %format!("{e:#}"), "主动发起：命令解析失败");
            // 命令都没解析出来 ⇒ 进程没起，没有工作目录可言；新会话不该在左栏留下
            // （`allow_terminal` = 人在工作台发的那一条，见函数注释）。
            record_precheck_failed(
                &conn.name,
                &status,
                &RunSeed {
                    id: run_id,
                    at: crate::status::now(),
                    event_type,
                    trigger: Some(trigger),
                    thread_id,
                    program: "—".to_owned(),
                    ..RunSeed::default()
                },
                format!("命令解析失败：{e:#}"),
                allow_terminal,
            );
            return;
        }
    };
    // ACP 多轮上下文分两种（2026-11-20 改成 session/load 续接后）：
    // - 首轮（thread 还没原生 acp_session_id）⇒ 走 `session/new`，agent 不记得上文 ⇒
    //   把Projecty这条会话之前的历史（可能来自内置助手 / PTY）拼进 prompt 带过去。
    // - 后续轮（已有 acp_session_id）⇒ 走 `session/load` 续接同一条原生会话，agent 自己
    //   记得说过什么 ⇒ **不再拼历史**（拼了等于把同样的上文喂两遍）。
    // 判据在握手前就能读（thread 数据已在磁盘），不必等 load 的结果；万一 load 失败回退
    // new，那一轮 agent 会短暂失忆，收尾会记一条红字说明（极少见，见 spawn_run_acp）。
    let Launch::Acp { prompt: acp_prompt, .. } = &mut launch;
    let has_session = crate::threads::acp_session_id(&conn.name, &thread_id).is_some();
    if !has_session {
        let recent =
            crate::history::load_recent(&conn.name, &thread_id, THREAD_SCAN).unwrap_or_default();
        // ⚠️ 第三参必须是 `extra`（手动发起时为空），不能传 `&prompt`：
        //    手动发起时 `ev.summary` **就是**用户原话，再传一次会拼成
        //    「hi\n\n补充指令：hi」（2026-11-21 kimi 实测：新会话发 hi，它回
        //    「看你补充的指令也是 hi」，还把会话标题写成「hi 补充指令：hi」）。
        //    定时任务 / 群派活的 summary 是事件标题，prompt 才是诉求，那边才需要。
        *acp_prompt = model_prompt_with(&acp_thread_context(&recent), &ev, extra);
    }
    spawn_run(
        conn.name.clone(),
        event_type.to_owned(),
        None,
        Some(trigger),
        launch,
        status.clone(),
        run_id,
        thread_id,
        user_prompt,
        attachments,
        display,
        crate::config::resolve_api_url(&conn, &default_api_url).to_owned(),
        conn.api_key.clone(),
    )
    .await;
}

/// 这一轮**根本没跑起来**（命令解析失败 / 配置缺一件事）⇒ 直接落一条 `failed` 记录。
///
/// 为什么要专门落这一条：不落的话按完回车界面上**什么都没发生**，用户只能猜
/// （2026-11-02 定下的口径：缺配置就当场报错，别静默）。落盘 = 左栏那条会话上
/// 顶着一句人话的失败原因，点开就是 `detail`。
///
/// 进程没起 ⇒ 没有 stdout / stderr / 快照 / token，一律 `None` / 0。
///
/// ⚠️ **绝不删会话**（2026-11-21 用户截图后定的铁律，预检失败这条之前漏改了）：
/// 错误的唯一落点是这一轮会话现场的红条（`detail`）—— 会话被撤掉后前端 `waitForRun`
/// 拿不到这一轮（history 文件随会话一起没了），只能弹一个居中框「这一轮执行没有出现在
/// 列表里」把错误重演一遍，还把用户刚发的会话弄没了。`spawn_run_acp` 收尾早就按这条
/// 铁律不删了（见 1973 行注释），预检失败必须同口径。`discard_thread` 参数保留是为了
/// 不动两处调用点，但现在忽略它 —— 任何失败都把会话留在原地、红条就地显示。
fn record_precheck_failed(
    conn_name: &str,
    status: &Status,
    seed: &RunSeed,
    detail: String,
    _discard_thread: bool,
) {
    let mut rec = seed.done(RunDone {
        state: FAILED,
        ok: false,
        detail,
        snapshot_end: None,
        cli_session_id: None,
        input_tokens: 0,
        output_tokens: 0,
        cached_input_tokens: 0,
        peak_input_tokens: 0,
        compressed: None,
    });
    // 预检失败不走 `finish_run`（没有 running 记录可收尾）⇒ 内存里的瀑布段在这儿
    // 自己搬（起跑前压缩没成的那几秒就在里面 —— 「为什么秒败」要看它）。
    rec.trace = status.trace_take(&seed.id, false);
    status.record_run(conn_name, rec);
}

/// 新会话的**第一轮**就没跑起来 ⇒ 把这条会话的元信息收掉，别在左栏留下一条「失败的会话」。
///
/// 2026-10-24 用户报：「虽然它报错了，但它还是在左侧创建了一个新的会话，这不太对」。
///
/// 三条边界：
/// - 只认**人在工作台发起**的那一轮（`event_type == manual.run`）—— 定时任务 / 群机器人 /
///   无人值守的会话是它们自己的落脚点，删了下一轮就没处写；
/// - 只认 `turns <= 1`：第二条消息起就是用户有意留下的对话，失败也该让他接着说；
/// - 只认「一个字都没说出来」：中途失败的那几轮已经有正文 / 工具行，删了等于吞掉用户
///   已经看到的东西。纯 stderr（比如命令根本没起来）不算说过话。
///
/// ⚠️ **只删会话元信息，不删这一轮的记录**：失败原因还得给人看（错误弹窗 + 中栏那一轮）。
///    前端见会话列表里找不到这个 id 就回到新会话态并把原话放回输入框
///    （`chat.svelte.ts::reloadRun`）。
fn discard_failed_first_turn(conn: &str, tid: &str, status: &Status, run_id: &str, out_text: &str) {
    let Some(t) = crate::threads::find(conn, tid) else {
        return;
    };
    if t.turns > 1 {
        return;
    }
    // 正文（live_text）或事件流里任何非错误行都算「说过话」。空 stderr 之外什么都没有 ⇒ 没跑起来。
    let spoke = !status.live_text(run_id).trim().is_empty()
        || crate::stream::parse_lines(out_text)
            .iter()
            .any(|l| l.kind != crate::stream::KIND_ERR);
    if spoke {
        return;
    }
    // 新会话第一轮压根没跑起来 ⇒ 三份一起撤，别留一个空会话链文件。
    let _ = crate::sessions::remove_thread(conn, tid);
    match crate::threads::remove(conn, tid) {
        Ok(true) => tracing::info!(
            connection = %conn,
            thread = %tid,
            run = %run_id,
            "新会话第一轮没跑起来（没有任何输出）⇒ 不在左栏留下这条会话"
        ),
        Ok(false) => {}
        Err(e) => tracing::warn!(
            connection = %conn,
            thread = %tid,
            error = %format!("{e:#}"),
            "新会话第一轮失败后收掉会话元信息失败"
        ),
    }
}

/// 一条执行在 `runner` 里的**底稿**：起跑那一刻定下、收尾原样带过去的那批字段。
///
/// 以前七处 `RunRecord { … }` 各列二十多个字段（[`RunRecord`] 一共 27 个），真正**因路而异**
/// 的只有这十几个；其余全由「起跑 / 收尾」两种形态定 —— 见 [`RunSeed::starting`] /
/// [`RunSeed::done`]。以后加字段只改这里，不用再七个地方一起补。
#[derive(Default)]
struct RunSeed {
    id: String,
    at: String,
    event_type: String,
    task_key: Option<String>,
    trigger: Option<Trigger>,
    thread_id: String,
    program: String,
    /// 内置助手（agentd 自己跑 agent loop，没有外部命令）。
    builtin: bool,
    /// 这一轮实际用的模型 id（内置助手才有；外部 CLI 留空）。
    model: Option<String>,
    /// 在内嵌终端（PTY）里跑。
    terminal: bool,
    /// 走 ACP 协议（结构化流，界面按消息列表渲染，不是终端）。
    acp: bool,
    workdir: Option<String>,
    full_access: bool,
    prompt: Option<String>,
    attachments: Vec<String>,
    display: Option<crate::status::RunDisplay>,
    /// 这一轮**起跑前现压**出来的那一份（`None` = 没到有效输入预算 85% 那条线）。
    /// 界面上那行「上下文已压缩」以及点开看到的摘要都从它来。
    folded: Option<crate::assistant::compaction::Folded>,
}

/// 收尾那一刻才知道的那几格（其余从 [`RunSeed`] 来）。
struct RunDone {
    state: &'static str,
    ok: bool,
    detail: String,
    snapshot_end: Option<String>,
    cli_session_id: Option<String>,
    /// 这一轮花掉的 token（只有内置助手知道；外部 CLI 传 0 = 不落盘）。
    /// `input_tokens` 是**累计**（这一轮调了几次模型就加几次，对得上账单）；
    /// `peak_input_tokens` 是**最后一次发出去的那次请求** —— 上下文占用进度条只认它
    /// （中途压过一道就从压之后重测，见 `assistant::run` 的段界）。
    input_tokens: u64,
    output_tokens: u64,
    /// 上面那笔输入里有多少是读缓存（模型商报的；没报 = 0）。
    cached_input_tokens: u64,
    peak_input_tokens: u64,
    /// 这一轮**中途**压出来的那一份（只有内置 agent 那一路有；外部 CLI / 预检失败传 `None`）。
    ///
    /// ⚠️ 界面上「上下文已压缩」点开看的是**最后**那份摘要 ⇒ 这一格有就盖掉起跑前那道
    ///    （[`RunSeed::folded`]）：中途压过一次之后，起跑前那份已经不是模型看到的东西了。
    compressed: Option<crate::assistant::compaction::Folded>,
}

impl RunSeed {
    /// 起跑：`running` 那条。**不落盘**，终态由 `finish_run` 写盘。
    fn starting(&self, snapshot: Option<String>) -> RunRecord {
        RunRecord {
            id: self.id.clone(),
            at: self.at.clone(),
            finished_at: None,
            status: Some(RUNNING.to_owned()),
            event_type: self.event_type.clone(),
            task_key: self.task_key.clone(),
            program: self.program.clone(),
            builtin: self.builtin,
            model: self.model.clone(),
            prompt: self.prompt.clone(),
            attachments: self.attachments.clone(),
            display: self.display.clone(),
            workdir: self.workdir.clone(),
            full_access: self.full_access,
            ok: false,
            detail: "运行中".to_owned(),
            reply: None,
            trigger: self.trigger.clone(),
            terminal: self.terminal,
            acp: self.acp,
            snapshot,
            snapshot_end: None,
            thread_id: self.thread_id.clone(),
            tool_calls: Vec::new(),
            trace: Vec::new(),
            cli_session_id: None,
            revoked: false,
            compressed_dropped: self.folded.as_ref().map(|f| f.turns),
            compressed_summary: self.folded.as_ref().map(|f| f.summary.clone()),
            compressed_summary_html: None,
            input_tokens: None,
            output_tokens: None,
            cached_input_tokens: None,
            peak_input_tokens: None,
            // 连不上的 MCP server 由 `assistant::build_agent` 现写进内存那条
            // （`Status::set_run_mcp_errors`），收尾时 `finish_run` 从内存继承。
            mcp_errors: Vec::new(),
            chain_error: None,
            // 步骤清单同理：跑的过程中由 `set_steps` 那件工具写进内存那条。
            steps: Vec::new(),
            // 插话同理：运行中由 `push_steer` 写进内存那条。
            steers: Vec::new(),
        }
    }

    /// 收尾。`snapshot` **故意留 `None`**：`Status::finish_run` 从内存里那条继承
    /// （撤回点不能丢）；`tool_calls` 同理（落盘前从内存搬）。
    fn done(&self, end: RunDone) -> RunRecord {
        // 中途压过 ⇒ 认**中途那份**（那才是模型最后真正看到的上文）；没压过才回落起跑前那一道。
        let folded = end.compressed.as_ref().or(self.folded.as_ref());
        // ⚠️ 账要加起来，不能跟着摘要二选一：起跑前压过一次、跑起来又压过一次，是两次真实调用。
        //    中途那笔已经由 `assistant::run` 并进 `end.input_tokens` 了，这里补起跑前那笔。
        let pre = self.folded.as_ref().map(|f| f.usage).unwrap_or_default();
        let input_tokens = end.input_tokens + pre.input;
        let output_tokens = end.output_tokens + pre.output;
        let cached_input_tokens = end.cached_input_tokens + pre.cached;
        RunRecord {
            id: self.id.clone(),
            at: self.at.clone(),
            finished_at: Some(crate::status::now()),
            status: Some(end.state.to_owned()),
            event_type: self.event_type.clone(),
            task_key: self.task_key.clone(),
            program: self.program.clone(),
            builtin: self.builtin,
            model: self.model.clone(),
            prompt: self.prompt.clone(),
            attachments: self.attachments.clone(),
            display: self.display.clone(),
            workdir: self.workdir.clone(),
            full_access: self.full_access,
            ok: end.ok,
            detail: end.detail,
            // 这一轮**说了什么**由 `Status::finish_run` 从原始输出里定下来（`reply`）；
            // 原始输出本身另落 `logs/<执行 id>.json`，都不进轮次行。
            reply: None,
            trigger: self.trigger.clone(),
            terminal: self.terminal,
            acp: self.acp,
            snapshot: None,
            snapshot_end: end.snapshot_end,
            thread_id: self.thread_id.clone(),
            tool_calls: Vec::new(),
            // 瀑布图同 `snapshot` / `tool_calls`：过程中写进内存那条，`Status::finish_run`
            // 关尾段并从内存继承，这里只给空数组。
            trace: Vec::new(),
            cli_session_id: end.cli_session_id,
            revoked: false,
            compressed_dropped: folded.map(|f| f.turns),
            compressed_summary: folded.map(|f| f.summary.clone()),
            compressed_summary_html: None,
            // 0 = 不知道（外部 CLI）⇒ 不落盘，界面也就不显示。
            input_tokens: (input_tokens > 0).then_some(input_tokens),
            output_tokens: (output_tokens > 0).then_some(output_tokens),
            cached_input_tokens: (cached_input_tokens > 0).then_some(cached_input_tokens),
            peak_input_tokens: (end.peak_input_tokens > 0).then_some(end.peak_input_tokens),
            // 同 `snapshot`：这一格是执行**过程中**写进内存那条的，
            // 由 `Status::finish_run` 从内存继承，这里只给空数组。
            mcp_errors: Vec::new(),
            chain_error: None,
            steps: Vec::new(),
            steers: Vec::new(),
        }
    }
}

/// 这一轮**开始前**的工作区快照（撤回的左边界）。
///
/// ⚠️ 失败不拦执行：没装 git / 没权限 ⇒ 只是这一轮退不回去，不能让助手干不了活。
/// ⚠️ 管道那支以前不拍（那时外部 CLI 只在有人在看时才跑，回退交给用户自己的终端）；
///    现在无人值守 / 定时任务也走管道 —— 它改了什么必须能退。
async fn snap_before(run_id: &str, dir: Option<&Path>) -> Option<String> {
    let dir = dir?.to_path_buf();
    let label = run_id.to_owned();
    tokio::task::spawn_blocking(move || crate::snapshot::snap(&dir, &label))
        .await
        .ok()
        .flatten()
}

/// 这一轮**结束时**再拍一棵树（「本轮改动」卡片的右边界）。
///
/// ⚠️ 只有开始那棵 ⇒ diff 只能「开始 → 当前工作区」：这一轮之后别的轮、用户自己的改动
///    都会涌进卡片，且每次打开还重算 ⇒ 2026-10-24 用户报的「每轮卡片一模一样」就是
///    这么来的。两棵树之间 diff 才是「这一轮引起的变更」。失败不拦收尾（同开始那棵）。
async fn snap_after(run_id: &str, workdir: Option<&str>) -> Option<String> {
    let dir = PathBuf::from(workdir?);
    let label = format!("{run_id} end");
    tokio::task::spawn_blocking(move || crate::snapshot::snap(&dir, &label))
        .await
        .ok()
        .flatten()
}

/// 执行一条命令并记录历史。自动（`dispatch`）与手动（`run_proactive`）共用。
///
/// **分两段落记录**：先落一条「运行中」（界面立刻看得到、也才有东西可点「停止」），
/// 进程退出后再落结果。这样「执行状态」是真的状态，而不是「跑完了才知道成没成」。
///
/// ⚠️ `run_id` 由**调用方**生成并传进来：界面点完「开始」之后要立刻打开这次会话，
///    那就得在 HTTP 响应里把 id 带回去 —— 让这里自己生成的话，响应发出时 id 还不存在。
async fn spawn_run(
    conn_name: String,
    event_type: String,
    task_key: Option<String>,
    trigger: Option<Trigger>,
    launch: Launch,
    status: Arc<Status>,
    run_id: String,
    thread_id: String,
    // 用户原话 / 附件 / 输入框原样：只有 ACP 这一支要落进 RunRecord —— 它跟内置助手一样
    // 在消息列表里画用户气泡，没有 prompt 这轮就只剩一个孤零零的 loading（2026-11-20 用户报）。
    user_prompt: Option<String>,
    attachments: Vec<String>,
    display: Option<crate::status::RunDisplay>,
    // 这一轮的身份（连接级 api_url 覆盖顶层，跟内置助手同一出口）—— 只给 ACP 那支
    // 随 session/new.mcpServers 注入Projecty MCP；pipe / PTY 靠各家自己的配置文件。
    api_url: String,
    api_key: String,
) {
    match launch {
        Launch::Acp {
            argv,
            env,
            cwd,
            client,
            policy,
            prompt,
        } => {
            spawn_run_acp(
                conn_name, event_type, task_key, trigger, argv, env, cwd, policy, prompt, status,
                run_id, thread_id, Some(client), user_prompt, attachments, display, api_url,
                api_key,
            )
            .await;
        }
    }
}

/// 内置 agent 执行：不拉子进程，agentd 自己跑 agent loop（`crate::assistant`）。
///
/// 与 `spawn_run_pipe` 只有「进程怎么起、输出从哪来」的差别：记录 / 停止 / 历史是同一套。
/// - 输出 = 内置 agent 译出来的 stream-json 行，喂给同一个 `crate::stream::Parser`。
/// - 没有 PID 可发信号 ⇒ 「停止执行」靠每 200ms 看一次 `stop_requested` 打断。
async fn spawn_run_builtin(
    conn_name: String,
    event_type: String,
    // 用户**自己说的那一句**（不带拼好的上文）—— 轮内压缩摘要末尾「最近请求」原样复述它。
    ask: String,
    // 喂给模型的整段（可能拼了上文）。
    prompt: String,
    dir: Option<PathBuf>,
    // 文件访问档位（三档）：决定工具侧「敏感文件问不问」「能不能写」。
    access: Access,
    // 云端写权限档位覆盖（docs/36 C7）：定时任务传只读 / 放开，其余传 None 跟随会话。
    cloud_mode: Option<crate::assistant::cloud_access::CloudMode>,
    // 要一并送给模型的图片（空 = 只有文字）。见 `crate::assistant::ImagePart`。
    images: Vec<crate::assistant::ImagePart>,
    settings: AssistantSettings,
    identity: crate::assistant::AgentIdentity,
    status: Arc<Status>,
    run_id: String,
    thread_id: String,
    // 起跑前就建好的登记底稿 + 存活凭证：这一轮在压缩**之前**就登记成 running 了
    // （气泡已上屏），这里接着往下跑，收尾用同一份 rec，全程只登记一次。
    rec: RunSeed,
    mut live: crate::status::RunGuard,
    // IM 运行状态（群机器人那一路 `Some` —— `ask_user` 桥 / `im_fetch_history` 反查用）。
    im: Option<Arc<crate::im::ImState>>,
) {
    tracing::info!(
        connection = %conn_name,
        event = %event_type,
        run = %run_id,
        "拉起内置 agent"
    );

    // ── 登记已在压缩之前完成（见 `run_proactive` 的 builtin 分支）──
    // ⚠️ 这里**不再** `begin_run` / `start_run`：气泡早已上屏，存活凭证 `live` 和底稿
    // `rec` 由调用方一路传下来。重复登记会在内存里留下两条同 id 记录（前端崩页）。

    // ── 这一轮**开始前**打个工作区快照（撤回要用，见 `crate::snapshot`）──
    // ⚠️ 仍然排在模型开跑**之前**：这棵树必须是「这一轮开始前」的状态，晚一拍拍就退不回
    //    本轮改的东西。失败的后果只是「这一轮退不回去」，不拦执行（界面无撤回点）。
    if let Some(tree) = snap_before(&run_id, dir.as_deref()).await {
        status.set_run_snapshot(&conn_name, &run_id, &tree);
    }
    // 「工具有没有接上」的提示挪进了 `assistant::run` —— 要等 MCP 握手结果出来才知道，
    // 在起 agent 之前先说「没工具」会跟「其实有工具」打架。

    // ── 2. 起 agent（进程内）──
    // ⚠️ 没有子进程 ⇒ 「停止执行」发不了信号，只能靠**协作式取消**：注册一个 pid=0 的
    //    哨兵让 `Status::request_stop_with_reason` 有地方落意图，执行循环每 200ms 读一次
    //    `stop_requested` 自己收尾（见下面的 `tick`）。
    //    ⚠️ 不注册的话 `request_stop_with_reason` 直接返回 `None` ⇒ `stop_run` 报「已经结束了」⇒
    //       路由 404 ⇒ 界面上的「停止」点了没反应（2026-10-15 用户报的）。
    live.attach_builtin();
    let sink: Arc<std::sync::Mutex<String>> = Arc::new(std::sync::Mutex::new(String::new()));
    let sink2 = sink.clone();
    let on_line = move |line: &str| {
        if let Ok(mut s) = sink2.lock()
            && s.len() < RAW_KEEP
        {
            s.push_str(line);
            s.push('\n');
        }
    };
    // 云端写权限（docs/36）：从这条会话读，跟本地 access 正交。没配过 ⇒ 受控全审核。
    // 无人值守 / 定时任务在 guarded 下需要审核的写会被门阀就地转 deny。
    let mut cloud_access = crate::threads::find(&conn_name, &thread_id)
        .and_then(|t| t.cloud_access)
        .unwrap_or_else(crate::assistant::cloud_access::CloudAccess::guarded_default);
    // 定时任务自带档位时覆盖会话那份（C7：只有只读 / 放开，受控在建任务时就被拒了）。
    if let Some(mode) = cloud_mode {
        cloud_access.mode = mode;
        cloud_access.allowed_tools.clear();
    }
    let input = crate::assistant::RunInput {
        prompt,
        ask,
        workdir: dir,
        access,
        cloud_access,
        // 记忆文件按连接寻址（按连接存、不跨连接，见 assistant::memory）。
        conn_name: conn_name.clone(),
        settings,
        identity,
        images,
        thread_id: Some(thread_id.clone()),
        im,
    };
    // (累计输入, 累计输出, 缓存命中, 最后一次请求的输入) —— 模型没报的那几格是 0。
    // `compressed` = 这一轮**中途**压出来的那一份（`None` = 没到线，起跑前那道另算）。
    // `usage` 由 `assistant::run` 边跑边记：成功时跟 `RunOutcome` 是同一份，
    // 失败 / 被停止时靠它把**已经花掉**的那几笔 token 也落进记录 —— 别一律记 0，
    // 那会让「真实消耗」在出错轮凭空少一段。
    let spent = Arc::new(std::sync::Mutex::new(
        crate::assistant::TokenCounts::default(),
    ));
    let spent_now = || spent.lock().map(|g| *g).unwrap_or_default();
    let (ok, state, detail, tokens, compressed) = {
        let agent = crate::assistant::run(input, &status, &run_id, &spent, on_line);
        tokio::pin!(agent);
        let mut tick = tokio::time::interval(Duration::from_millis(200));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                out = &mut agent => {
                    break match out {
                        Ok(outcome) => {
                            let tokens = (
                                outcome.input_tokens,
                                outcome.output_tokens,
                                outcome.cached_input_tokens,
                                outcome.peak_input_tokens,
                            );
                            if outcome.max_turns_hit {
                                // 撞轮次上限停的：不是「干完了」也不是「出错」，是「干到一半
                                // 被预算拦下」。标 ok（别吓用户），但 detail 说清楚是停在中途。
                                tracing::info!(connection = %conn_name, run = %run_id, tool_calls = outcome.tool_calls, "内置 agent 触顶轮次上限暂停");
                                (true, OK, "已到轮次上限，先停在这".to_owned(), tokens, outcome.compressed)
                            } else if outcome.stalled {
                                // 原地打转被提前拦下：同上，不是失败。
                                tracing::info!(connection = %conn_name, run = %run_id, tool_calls = outcome.tool_calls, "内置 agent 检测到重复调用，提前停下");
                                (true, OK, "重复调用，先停在这".to_owned(), tokens, outcome.compressed)
                            } else {
                                tracing::info!(connection = %conn_name, run = %run_id, tool_calls = outcome.tool_calls, "内置 agent 正常结束");
                                (true, OK, "正常结束".to_owned(), tokens, outcome.compressed)
                            }
                        }
                        Err(e) => {
                            let msg = format!("{e:#}");
                            tracing::warn!(connection = %conn_name, run = %run_id, error = %msg, "内置 agent 执行出错");
                            // 界面左栏得看到一句「为什么停了」，别只落历史。
                            status.push_live_line(
                                &run_id,
                                crate::stream::LiveLine::new(crate::stream::KIND_ERR, msg.clone()),
                            );
                            // 已经花掉的 token 照实落：失败轮也真的调过模型。
                            let u = spent_now();
                            (false, FAILED, msg, (u.input, u.output, u.cached, 0), None)
                        }
                    };
                }
                _ = tick.tick() => {
                    if status.stop_requested(&run_id) {
                        let reason = stop_detail(&status, &run_id);
                        tracing::info!(connection = %conn_name, run = %run_id, detail = %reason, "内置 agent 被停止");
                        // 同上：停止前已经调过的那几次模型调用也算这一轮花的钱。
                        let u = spent_now();
                        break (false, STOPPED, reason, (u.input, u.output, u.cached, 0), None);
                    }
                }
            }
        }
    };
    // 先销存活凭证、再写终态：让「停止」立刻摸不到已经结束的这一轮。
    live.end();

    // ── 3. 落结果（这一步才落盘）──
    // 原始输出（事件流原文，截到 `OUTPUT_CAP`）单独落 `logs/<执行 id>.json`，**只作排查**；
    // 界面回显那份完整渲染行由 `Status::finish_run` 另落 `logs/<执行 id>-lines.json`。
    // 「这一轮说了什么」由 `Status::finish_run` 从内存那份不裁的正文里存进轮次行的 `reply`。
    let out = crate::history::RunOutput {
        stdout: sink
            .lock()
            .map(|s| crate::history::truncate_output(&s))
            .ok(),
        stderr: None,
    };
    // 新会话第一轮就失败、且一个字都没说出来 ⇒ 左栏不留会话（见 `discard_failed_first_turn`）。
    // ⚠️ 必须在 `finish_run` **之前**：界面一看到 `failed` 就会去拉会话列表，
    //    晚一步收就会让它先看到那条会话、之后再也不会回头检查。
    if state == FAILED && event_type == MANUAL_EVENT {
        discard_failed_first_turn(
            &conn_name,
            &thread_id,
            &status,
            &run_id,
            out.stdout.as_deref().unwrap_or(""),
        );
    }
    // ── 2.5 这一轮**结束时**再拍一棵树（「本轮改动」卡片的右边界，见 `snap_after`）──
    let snapshot_end = snap_after(&run_id, rec.workdir.as_deref()).await;

    status.finish_run(
        &conn_name,
        rec.done(RunDone {
            state,
            ok,
            detail,
            snapshot_end,
            cli_session_id: None,
            input_tokens: tokens.0,
            output_tokens: tokens.1,
            cached_input_tokens: tokens.2,
            peak_input_tokens: tokens.3,
            compressed,
        }),
        out,
    );
}

/// 本轮会话内「同类调用不再问」的授权记忆（ACP `allow_always` / `reject_always`）。
///
/// 为什么要有这一层：卡片上写着「本次会话内同类调用不再询问」，但 Kimi 实测收到
/// `approve_always` 后下一次 Bash 照样发 `request_permission`（2026-11-22 连弹 24 次）。
/// 既然承诺是我们写在界面上的，就由我们把承诺兑现 —— 按工具名记住用户的选择，
/// 后续同名工具的同类请求直接回包，不再打扰用户。一次性选项不记。
#[derive(Default)]
struct AcpSessionApprovals {
    by_tool: HashMap<String, (String, String)>,
}

impl AcpSessionApprovals {
    /// 这条请求能不能按记忆直接回包：必须同名工具、且同一个 optionId/kind 仍在选项里。
    fn remembered(&self, ask: &crate::acp::PermissionAsk) -> Option<&str> {
        let (id, kind) = self.by_tool.get(&ask.title)?;
        ask.options
            .iter()
            .any(|o| o.id == *id && o.kind == *kind)
            .then_some(id.as_str())
    }

    /// 只有「本会话一直允许 / 一直拒绝」才记；一次性选项不得扩大授权范围。
    fn remember(&mut self, ask: &crate::acp::PermissionAsk, option_id: &str) {
        let Some(o) = ask.options.iter().find(|o| o.id == option_id) else {
            return;
        };
        if o.kind != "allow_always" && o.kind != "reject_always" {
            return;
        }
        self.by_tool
            .insert(ask.title.clone(), (o.id.clone(), o.kind.clone()));
    }
}

/// ACP 静默等待：只要增量版本号在涨、或有审批卡在等人，就一直重置计时。
///
/// 用 `lines_version` 而不是 `lines.len()`：逐字流式只会往最后一行续字，行数不动。
/// 有审批卡时不计数 —— 那是**人在想**，不是 agent 死了（用户划过的红线）。
/// 只有连续 `timeout` 一点动静都没有才返回，调用方据此 cancel + 标 FAILED。
async fn acp_silent_for(status: &Status, run_id: &str, timeout: Duration, poll: Duration) {
    let mut last_v = status.live_version(run_id);
    let mut last_activity = Instant::now();
    loop {
        tokio::time::sleep(poll).await;
        let v = status.live_version(run_id);
        let human_busy = !status.approvals_for(run_id).is_empty();
        if v != last_v || human_busy {
            last_v = v;
            last_activity = Instant::now();
            continue;
        }
        if last_activity.elapsed() >= timeout {
            return;
        }
    }
}

/// ACP 执行：起一个讲 ACP 协议的子进程，握手后用 `session/prompt` 送指令、收结构化
/// `session/update`（docs/32）。生命周期与 `spawn_run_pipe` 对齐 —— 记录 / 快照 / 停止 /
/// 落盘全是同一套，只有「进程怎么起、输出从哪来」不同：
/// - 输出不是各家私有 JSONL，而是 ACP 的结构化通知 → [`AcpUpdateSink`] → `LiveBuf`；
/// - 工具调用第一次进时间线的同时**落 `ToolCallRecord`**（pipe 路没有，见 docs/32 §5.4）；
/// - 停止除了给 pid 发 TERM（兜底），还在 watchdog 里发协议级 `session/cancel`（优雅）。
async fn spawn_run_acp(
    conn_name: String,
    event_type: String,
    task_key: Option<String>,
    trigger: Option<Trigger>,
    argv: Vec<String>,
    extra_env: Vec<(String, String)>,
    cwd: Option<PathBuf>,
    policy: crate::acp::PermissionPolicy,
    prompt: String,
    status: Arc<Status>,
    run_id: String,
    thread_id: String,
    client: Option<String>,
    user_prompt: Option<String>,
    attachments: Vec<String>,
    display: Option<crate::status::RunDisplay>,
    api_url: String,
    api_key: String,
) {
    let (prog, args) = argv.split_first().expect("argv 来自 clients.acp，保证非空");
    // 记录里不存绝对路径：状态独白 / 详情用的都是这个短名（原来是
    // `/Users/.../bin/opencode正在飞速思考中`，2026-11-20 用户截图）。
    let program_label = client.clone().unwrap_or_else(|| prog.to_owned());
    let started = crate::status::now();
    let workdir = cwd.as_ref().map(|p| p.display().to_string());

    // 工具调用过程可视化：跟 PTY 路对齐（见 spawn_run_pty 同款三行）。
    // ACP agent 调 projecty MCP 工具时，mcp-adapter 靠这几个 env 把 start/end 事件
    // 上报给 agentd 的 /api/mcp/events，前端才能在对话区画出工具卡片。
    // - mark_turn：给这一轮打起点，工具事件按 thread 归轮次（没它就用第一条事件兜底，时间会错）。
    // - bind_term：某些 agent 起 MCP 子进程会清 env，靠 term/pid 祖先链反查归属的兜底。
    // - ingest_env：把 URL/token/conn/thread 注入 agent 进程，由它继承给 MCP 子进程。
    status.mark_turn(&thread_id, &started);
    status.bind_term(&run_id, Some(&conn_name), Some(&thread_id));
    let ingest = status.ingest_env(&conn_name, Some(&thread_id), &run_id);
    // ACP 动态注入：身份 + 上报入口一次给到 MCP server，不落用户本地配置文件。
    let mcp_servers = projecty_mcp_servers(&api_url, &api_key, &ingest);

    let mut live = status.begin_run(&conn_name, &run_id, Some(thread_id.as_str()));
    tracing::info!(
        connection = %conn_name,
        event = %event_type,
        client = ?client,
        program = %prog,
        cwd = ?cwd,
        run = %run_id,
        "拉起 agent (ACP)"
    );

    // ── 1. 先落「运行中」（不落盘，同 pipe）──
    // ⚠️ prompt / display 必须落：前端用户气泡的条件就是 `turn.run.prompt || display`。
    //    ACP 跟内置助手一样在消息列表里画对话，漏了这两格就只剩一个孤零零的 loading。
    let rec = RunSeed {
        id: run_id.clone(),
        at: started,
        event_type: event_type.clone(),
        task_key: task_key.clone(),
        trigger,
        thread_id: thread_id.clone(),
        program: program_label,
        workdir: workdir.clone(),
        acp: true,
        prompt: user_prompt,
        attachments,
        display,
        ..RunSeed::default()
    };
    status.start_run(&conn_name, rec.starting(None));

    // ── 2. 工作区快照（撤回要用）──
    if let Some(tree) = snap_before(&run_id, cwd.as_deref()).await {
        status.set_run_snapshot(&conn_name, &run_id, &tree);
    }

    // ── 3. 起进程：stdin/stdout piped（ACP 双向帧），stderr 另收（CLI 自己的错误/日志）──
    // ⚠️ 走 `spawn::tok_cmd`（Windows 不闪窗，有测试钉着）。
    let mut cmd = crate::spawn::tok_cmd(prog);
    cmd.args(args)
        .envs(ingest)
        .envs(extra_env)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    if let Some(dir) = &cwd {
        cmd.current_dir(dir);
    }
    #[cfg(unix)]
    cmd.process_group(0);

    let mut child_pid: Option<u32> = None;
    let (ok, state, detail, stdout, stderr) = match cmd.spawn() {
        Ok(mut child) => {
            if let Some(pid) = child.id() {
                live.attach_pid(pid);
                crate::reaper::register(pid, prog);
                child_pid = Some(pid);
            }
            let stdin = child
                .stdin
                .take()
                .expect("ACP 进程 stdin 已 piped");
            let stdout = child
                .stdout
                .take()
                .expect("ACP 进程 stdout 已 piped");
            let stderr_rx = child.stderr.take();

            // stderr 另起一个 task 收原文（ACP 协议帧只走 stdout）。
            let sink_err = Arc::new(std::sync::Mutex::new(String::new()));
            let err_task = stderr_rx.map(|mut r| {
                let sink = sink_err.clone();
                tokio::spawn(async move {
                    use tokio::io::AsyncReadExt;
                    let mut buf = Vec::new();
                    let _ = r.read_to_end(&mut buf).await;
                    if let Ok(mut s) = sink.lock() {
                        *s = String::from_utf8_lossy(&buf).into_owned();
                    }
                })
            });

            // ACP 连接：reader / writer 两个 task 由 new() 内部起好。
            // AskUser 时权限请求经 ask_rx 上报，由下面的桥接 task 塞进前端确认卡。
            let (ask_tx, ask_rx) = crate::acp::permission_ask_channel();
            let (elicit_tx, elicit_rx) = crate::acp::elicitation_ask_channel();
            let conn = Arc::new(crate::acp::AcpConnection::with_host_ask_sink(
                stdout, stdin, policy, ask_tx, elicit_tx, client.as_deref().unwrap_or(""),
            ));
            // ── 权限问答桥（docs/32 §5.5）───────────────────────────────
            // reader 把权限请求推到 ask_rx；这里逐条转成前端选项卡，等用户选完，
            // 再按 label → optionId 映射把 ACP 应答写回 agent，解除它的等待。
            // 没有这条桥时 AskUser 的请求会永久挂起（实测 kimi 调 projecty 工具卡死）。
            let bridge_conn = Arc::clone(&conn);
            let bridge_status = status.clone();
            let bridge_run = run_id.clone();
            let bridge_conn_name = conn_name.clone();
            let ask_bridge = tokio::spawn(async move {
                let mut ask_rx = ask_rx;
                let mut approvals = AcpSessionApprovals::default();
                while let Some(ask) = ask_rx.recv().await {
                    // 用户已经对同名工具点过「允许本会话 / 始终拒绝」⇒ 直接回包，不再弹卡。
                    // Kimi 不兑现 allow_always 的语义（实测连弹 24 次），这里替它兑现。
                    if let Some(known) = approvals.remembered(&ask).map(str::to_owned) {
                        let answered = bridge_conn
                            .resolve_permission(ask.request_id, &known)
                            .await;
                        tracing::info!(connection = %bridge_conn_name, run = %bridge_run,
                            request_id = ask.request_id, tool = %ask.title, option_id = %known,
                            answered, "ACP 权限按本会话授权自动回包（未再打扰用户）");
                        continue;
                    }
                    // label → optionId 映射：前端回传的是卡片上那行字（已经过 display() 中文化），
                    // 必须跟 cards 用同一个 label，否则用户点「允许这一次」查不到 id ⇒ 回 cancelled。
                    let label_to_id: std::collections::HashMap<String, String> = ask
                        .options
                        .iter()
                        .map(|o| (o.display().0, o.id.clone()))
                        .collect();
                    let cards: Vec<crate::assistant::approval::AskOption> = ask
                        .options
                        .iter()
                        .map(|o| {
                            // 标准 optionId/kind（allow_once 等）翻中文；agent 自定义文案原样透传。
                            // 底层给了 detail 就用它的原文，没有才用中文说明补上下文。
                            let (zh_label, zh_desc) = o.display();
                            let desc = if ask.detail.is_empty() {
                                zh_desc
                            } else {
                                ask.detail.clone()
                            };
                            crate::assistant::approval::AskOption::new(zh_label, desc)
                        })
                        .collect();
                    if cards.is_empty() {
                        // 没给选项：没法问，回 cancelled 解掉 agent 的等待。
                        let _ = bridge_conn.resolve_permission(ask.request_id, "").await;
                        continue;
                    }
                    let title = if ask.title.is_empty() {
                        "工具需要授权".to_owned()
                    } else {
                        ask.title.clone()
                    };
                    let (_card_id, reply) =
                        bridge_status.request_acp_permission(&bridge_run, &title, cards);
                    // 这张卡的应答：用户点 × / 停止 ⇒ rx 收到空串 ⇒ cancelled。
                    let chosen = reply.await.unwrap_or_default();
                    let option_id = label_to_id.get(&chosen).cloned().unwrap_or_default();
                    approvals.remember(&ask, &option_id);
                    let answered = bridge_conn
                        .resolve_permission(ask.request_id, &option_id)
                        .await;
                    tracing::info!(connection = %bridge_conn_name, run = %bridge_run,
                        request_id = ask.request_id, chosen = %chosen, option_id = %option_id,
                        answered, "ACP 权限问答已回包");
                }
            });
            // ACP 原生 form elicitation 桥：同一套前端选项卡，逐字段问人，收齐后按 schema 回 content。
            let elicit_conn = Arc::clone(&conn);
            let elicit_status = status.clone();
            let elicit_run = run_id.clone();
            let elicit_conn_name = conn_name.clone();
            let elicit_bridge = tokio::spawn(async move {
                let mut elicit_rx = elicit_rx;
                while let Some(ask) = elicit_rx.recv().await {
                    let mut content = serde_json::Map::new();
                    let mut canceled = false;
                    let total = ask.fields.len();
                    for field in ask.fields.iter() {
                        let options = elicitation_options(field);
                        if options.is_empty() {
                            canceled = true;
                            break;
                        }
                        let title = if total == 1 {
                            ask.message.clone()
                        } else {
                            format!("{} · {}", ask.message, field.title)
                        };
                        let (_card_id, reply) = elicit_status
                            .request_acp_elicitation(&elicit_run, &title, options);
                        let chosen = reply.await.unwrap_or_default();
                        let Some(value) = elicitation_value(field, &chosen) else {
                            canceled = true;
                            break;
                        };
                        content.insert(field.name.clone(), value);
                    }
                    let action = if canceled {
                        crate::acp::ElicitationAction::Cancel
                    } else {
                        crate::acp::ElicitationAction::Accept
                    };
                    let payload = if canceled {
                        None
                    } else {
                        Some(serde_json::Value::Object(content))
                    };
                    let answered = elicit_conn
                        .resolve_elicitation(ask.request_id, action, payload)
                        .await;
                    tracing::info!(connection = %elicit_conn_name, run = %elicit_run,
                        request_id = ask.request_id,
                        session_id = ?ask.session_id, tool_call_id = ?ask.tool_call_id,
                        canceled, answered,
                        "ACP form elicitation 已回包");
                }
            });
            // ⚠️ 握手必须带超时：agent 因启动前置鉴权卡住时，进程活着但永远不回
            //    initialize —— 没有超时这一轮就永久「运行中」、并发票也不还。
            //    超时按「该家 ACP 不可用」处理，走失败的收尾（docs/32 §8 风险清单）。
            const ACP_HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
            // 续接还是新建：thread 存过原生 session id、且 agent 声明支持 loadSession 就
            // `session/load` 接回同一条会话（agent 自己记得上文、那边也不会每轮堆会话）；
            // 否则 `session/new` 起一条新的（首轮 / 老会话 / agent 不支持 load）。
            let existing_sid = crate::threads::acp_session_id(&conn_name, &thread_id);
            let handshake = async {
                let init = conn.initialize().await?;
                tracing::info!(connection = %conn_name, run = %run_id, agent = %init.agent_name,
                    version = init.protocol_version, load_session = init.load_session,
                    "ACP 握手完成");
                // ACP 的 cwd 必须是绝对路径（opencode 文档明确，相对路径报 invalid params）。
                // workdir 是起进程时 set 的目录；没配工作目录就用 agentd 自己的当前目录。
                let abs_cwd = workdir.clone().unwrap_or_else(|| {
                    std::env::current_dir()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default()
                });
                // 动态 MCP 随会话走：先带 projecty，agent 拒收该字段就自动退空数组
                // （配置文件注入仍兜底，见 `new_session_with_fallback` 注释）。
                match existing_sid.filter(|_| init.load_session) {
                    Some(old) => match load_session_with_fallback(&conn, &old, &abs_cwd, &mcp_servers).await {
                        Ok(opts) => {
                            tracing::info!(connection = %conn_name, run = %run_id,
                                session = %old, "ACP 续接已有会话");
                            Ok((old, opts))
                        }
                        // load 失败（会话过期 / 被清 / agent 实现有洞）⇒ 回退新建，
                        // 让这一轮能继续；记红字说明这轮 agent 不记得上文。
                        Err(e) => {
                            let msg = format!("续接旧会话 {old} 失败（{e}），改用新会话：这一轮 agent 不记得上文");
                            tracing::warn!(connection = %conn_name, run = %run_id, error = %e,
                                session = %old, "ACP session/load 失败，回退 session/new");
                            status.push_live_line(&run_id,
                                crate::stream::LiveLine::new(crate::stream::KIND_ERR, msg));
                            new_session_with_fallback(&conn, &abs_cwd, &mcp_servers).await
                        }
                    },
                    None => new_session_with_fallback(&conn, &abs_cwd, &mcp_servers).await,
                }
            };
            let session = match tokio::time::timeout(ACP_HANDSHAKE_TIMEOUT, handshake).await {
                Err(_) => Err(format!(
                    "ACP 握手超时（{}s，命令：{}）",
                    ACP_HANDSHAKE_TIMEOUT.as_secs(), prog
                )),
                Ok(r) => r,
            };

            // stderr 原文：prompt 返回后就地收干（见下方），零输出分支据此带出 agent 原话。
            let mut err_text = String::new();
            let (ok, state, detail, acp_out) = match session {
                Err(e) => {
                    status.push_live_line(
                        &run_id,
                        crate::stream::LiveLine::new(
                            crate::stream::KIND_ERR,
                            format!("ACP 握手失败：{e}（命令：{prog}）"),
                        ),
                    );
                    (false, FAILED, format!("ACP 握手失败：{e}"), String::new())
                }
                Ok((sid, mut options)) => {
                    // 把（新建 / 续接得到的）原生 session id 存回 thread，下一轮据此 load。
                    // 覆盖写是故意的：load 回来的就是同一个 id（幂等），new 出来的则刷新旧值。
                    if let Err(e) = crate::threads::set_acp_session_id(&conn_name, &thread_id, &sid) {
                        tracing::warn!(connection = %conn_name, run = %run_id, error = %e,
                            "ACP session id 没能存回会话，下一轮可能退回新会话");
                    }
                    // ── ACP 配置覆盖（docs/32 §模型切换）：会话钉过就先 set 再 prompt ──
                    // 每轮都按 thread 上存的选择 set 一次：`session/new` 用 agent 默认值，
                    // `session/load` 会把该会话上次用的带回来，但用户在Projecty这边切过的才是
                    // 真源 ⇒ 一律以 thread 上的覆盖为准。没设过就不发，用 agent 默认。
                    // 模型走 `acp_model`（configId=model），思考档走 `acp_effort_value` +
                    // `acp_effort_id`（configId 是 agent 报来的真实 id，如 thought_level），
                    // 其余档（权限 mode、协作 collaboration_mode…）走 `acp_overrides` map。
                    // 非模型档切换失败只记红字继续；**模型切换失败要让本轮判 FAILED** ——
                    // 用户选的模型没用上，agent 拿默认模型答出来的东西不可信，不能假装成功
                    // （2026-11-21 某次模型失效：切换失败被吞 + 启动横幅冒充回答 + 误播完成音，
                    //  三重伪装）。只 model 走这条，其它档仍是非致命。
                    let mut model_switch_error: Option<String> = None;
                    // 用户显式选过的模型：切换成功它就是这一轮的事实。有的 agent 在
                    // set_config_option 响应里不回 configOptions（或回旧的），不能反过来
                    // 把它记错 —— 那比「没记」更糟。
                    let mut model_override: Option<String> = None;
                    let overrides: Vec<(String, String)> = crate::threads::find(&conn_name, &thread_id)
                        .map(|t| {
                            let mut v = Vec::new();
                            if let Some(m) = t.acp_model {
                                model_override = Some(m.clone());
                                v.push(("model".to_owned(), m));
                            }
                            if let (Some(id), Some(value)) = (t.acp_effort_id, t.acp_effort_value) {
                                v.push((id, value));
                            }
                            for (id, value) in t.acp_overrides {
                                v.push((id, value));
                            }
                            v
                        })
                        .unwrap_or_default();
                    for (config_id, value) in overrides {
                        let applied = tokio::time::timeout(
                            Duration::from_secs(15),
                            conn.set_config_option(&sid, &config_id, &value),
                        )
                        .await;
                        match applied {
                            Ok(Ok(updated)) => {
                                // agent 回报的 configOptions 里 current 才是**真正生效**的值
                                // （显式切过就是新值）。没回报就留 session/new 那份，别覆盖成空。
                                if !updated.is_empty() {
                                    options = updated;
                                }
                                tracing::info!(connection = %conn_name, run = %run_id,
                                    config_id = %config_id, value = %value, "ACP 会话配置已切换");
                            }
                            Ok(Err(e)) => {
                                let msg = format!("设置 {config_id}={value} 失败（{e}），这轮用 agent 默认");
                                status.push_live_line(&run_id,
                                    crate::stream::LiveLine::new(crate::stream::KIND_ERR, msg.clone()));
                                // 模型切换失败 ⇒ 本轮不是用户选的模型在答，如实标失败，不假装成功。
                                // 其余档（思考/权限）失败仍是非致命红字，不打断这一轮。
                                if config_id == "model" {
                                    model_switch_error = Some(msg);
                                }
                                tracing::warn!(connection = %conn_name, run = %run_id,
                                    config_id = %config_id, value = %value, error = %e,
                                    "ACP set_config_option 失败");
                            }
                            Err(_) => {
                                let msg = format!("设置 {config_id}={value} 超时，这轮用 agent 默认");
                                status.push_live_line(&run_id,
                                    crate::stream::LiveLine::new(crate::stream::KIND_ERR, msg.clone()));
                                if config_id == "model" {
                                    model_switch_error = Some(msg);
                                }
                            }
                        }
                    }
                    // 丢弃启动期的非本轮输出：有些 adapter 在 session/new 后用 `agent_message_chunk`
                    // 推启动横幅（版本升级提示等），与正文同形。上面的 set_config 请求跨了事件循环，
                    // 横幅的 setTimeout(0) 早已入队，这里一次排空。prompt 还没发，不会误删本轮正文；
                    // 横幅不再是「本轮唯一输出」⇒ 不会假成功、也不会误播完成音。
                    conn.drain_updates();
                    // 这一轮实际用的模型：显式选过且切换成功 ⇒ 就记那个值；否则取 agent
                    // 回报的 model 档 current（用户没选时就是 agent 默认，切换失败时也以
                    // agent 实际回报为准）。各家档 id 不都叫 model，按 category 兜一层。
                    // 空值不写，别把已有信息盖成空。
                    let model_used = if model_switch_error.is_none() {
                        model_override.clone()
                    } else {
                        None
                    }
                    .or_else(|| {
                        options
                            .iter()
                            .find(|o| o.id == "model" || o.category == "model")
                            .map(|o| o.current.clone())
                            .filter(|s| !s.is_empty())
                    });
                    if let Some(m) = model_used {
                        status.set_run_model(&conn_name, &run_id, &m);
                    }
                    // 停止 watchdog：人点停止（stop_requested）时发协议级 session/cancel，
                    // 让 agent 优雅回 cancelled、所有 pending 权限也被答掉（docs/32 §5.5）。
                    let watchdog_conn = conn.clone();
                    let watchdog_status = status.clone();
                    let watchdog_run = run_id.clone();
                    let watchdog_sid = sid.clone();
                    let watchdog = tokio::spawn(async move {
                        loop {
                            if watchdog_status.stop_requested(&watchdog_run) {
                                let _ = watchdog_conn.cancel(&watchdog_sid).await;
                                return;
                            }
                            tokio::time::sleep(Duration::from_millis(200)).await;
                        }
                    });

                    let mut sink = AcpUpdateSink {
                        status: status.clone(),
                        run_id: run_id.clone(),
                        // 模型切换失败注入 errors：复用现成的「有错 ⇒ FAILED」判据，
                        // 避免 agent 拿默认模型答出内容后被误判成 OK（假装成功）。
                        errors: model_switch_error.into_iter().collect(),
                        produced_output: false,
                    };
                    // 静默看门狗：agent 内部已经放弃却不回 stopReason 时，prompt 会永远挂着。
                    // 这里**不设执行超时**，只盯「增量心跳」；有任何输出 / 审批卡就重新计时。
                    let silent_status = status.clone();
                    let silent_conn = conn.clone();
                    let silent_run = run_id.clone();
                    let silent_sid = sid.clone();
                    let result = tokio::select! {
                        r = conn.prompt(&sid, &prompt, &mut sink) => r,
                        _ = acp_silent_for(&silent_status, &silent_run,
                                           ACP_SILENCE_TIMEOUT, ACP_SILENCE_POLL) => {
                            tracing::warn!(connection = %conn_name, run = %run_id,
                                silence_secs = ACP_SILENCE_TIMEOUT.as_secs(),
                                "ACP 长时间零增量，判为静默挂死（agent 内部可能已放弃）");
                            // 先协议级 cancel，让 agent 的等待有出口；这一轮仍按 FAILED 收尾。
                            let _ = silent_conn.cancel(&silent_sid).await;
                            Err(format!(
                                "ACP 静默超时（{} 分钟无新输出）",
                                ACP_SILENCE_TIMEOUT.as_secs() / 60
                            ))
                        }
                    }
                    .map(|reason| {
                        let text = match &reason {
                            crate::acp::StopReason::Cancelled => "已停止".to_owned(),
                            crate::acp::StopReason::MaxTokens => "达到长度上限".to_owned(),
                            crate::acp::StopReason::MaxTurnRequests => "达到轮次上限".to_owned(),
                            crate::acp::StopReason::Refusal => "agent 拒绝继续".to_owned(),
                            crate::acp::StopReason::EndTurn => "正常结束".to_owned(),
                            crate::acp::StopReason::Unknown(raw) => {
                                format!("agent 以未知原因结束：{raw}")
                            }
                        };
                        (reason, text)
                    });
                    watchdog.abort();
                    // prompt 已返回（agent 结束 / 取消 / 出错）：桥接 task 不该再等下去。
                    // 若此刻还有没答的权限卡，cancel 路径已回 cancelled；abort 只是收尾，
                    // 顺手把前端可能残留的卡清掉，免得用户看到一个永远点不动的确认框。
                    ask_bridge.abort();
                    elicit_bridge.abort();
                    status.cancel_pending_for(&run_id);

                    // prompt 已返回：此刻把 stderr 收干。**必须早于零输出判据** ——
                    // ACP 标准 `session/update` 没有 error 类型，agent 报错常只写在 stderr；
                    // 判完才读就把原因丢了（2026-11-21 用户质疑"底层异常为何不显示"）。
                    if let Some(h) = err_task
                        && tokio::time::timeout(Duration::from_secs(3), h)
                            .await
                            .is_err()
                    {
                        tracing::warn!(connection = %conn_name, run = %run_id,
                            "ACP 等 stderr 读线程超时，先继续");
                    }
                    err_text = sink_err.lock().map(|s| s.clone()).unwrap_or_default();

                    match result {
                        Ok((crate::acp::StopReason::Cancelled, _)) => {
                            let reason = stop_detail(&status, &run_id);
                            tracing::info!(connection = %conn_name, run = %run_id, detail = %reason,
                                "ACP 被取消");
                            (false, STOPPED, reason, sink.into_output())
                        }
                        Ok((crate::acp::StopReason::Unknown(_), text)) => {
                            // agent 回了不认识的 stopReason：如实显示原文、标失败，不再当"正常结束"。
                            status.push_live_line(
                                &run_id,
                                crate::stream::LiveLine::new(crate::stream::KIND_ERR, text.clone()),
                            );
                            tracing::warn!(connection = %conn_name, run = %run_id, detail = %text,
                                "ACP 以未知停止原因结束");
                            (false, FAILED, text, sink.into_output())
                        }
                        Ok((_, text)) => {
                            // agent 经 `session/update` **主动报来的**错误是它的原话，照实显示
                            // （这不是兜底 —— 兜底指 agent 什么都没说时 agentd 自己造话）。
                            for e in &sink.errors {
                                status.push_live_line(
                                    &run_id,
                                    crate::stream::LiveLine::new(crate::stream::KIND_ERR, e.clone()),
                                );
                            }
                            // agent 已回 stop_reason（这一轮**真的结束了**），却一个字都没吐、
                            // 也没报任何错 ⇒ 界面会全白，用户以为坏了（2026-11-21 kimi 空白）。
                            // ⚠️ 判据只在 stop_reason 之后生效：codex 降级重试那种「还在跑、
                            //    prompt 还没返回」根本走不到这里，绝不会抢在 agent 前面宣布结束
                            //    （那次纠偏仍成立）。agent 真有话（如降级 Warning 作为正文推来）
                            //    会置 produced_output，也不会触发。
                            let silent = !sink.produced_output && sink.errors.is_empty();
                            if silent {
                                let (fact, state) = acp_silent_finish(&err_text);
                                status.push_live_line(
                                    &run_id,
                                    crate::stream::LiveLine::new(crate::stream::KIND_ERR, fact.clone()),
                                );
                                tracing::warn!(connection = %conn_name, run = %run_id, detail = %fact,
                                    "ACP 一轮零输出（如实标失败，stderr 原话尽力带出）");
                                (false, state, fact, sink.into_output())
                            } else if !sink.errors.is_empty() {
                                // agent 经 error update 主动报错：界面已显示原话，状态也必须 failed
                                // —— 不能再写"正常结束"（2026-11-21 用户质疑状态/界面打架）。
                                let detail = sink.errors.join("；");
                                tracing::warn!(connection = %conn_name, run = %run_id, detail = %detail,
                                    "ACP agent 报错结束");
                                (false, FAILED, detail, sink.into_output())
                            } else {
                                tracing::info!(connection = %conn_name, run = %run_id, "ACP 正常结束");
                                (true, OK, text, sink.into_output())
                            }
                        }
                        Err(e) => {
                            status.push_live_line(
                                &run_id,
                                crate::stream::LiveLine::new(crate::stream::KIND_ERR, e.clone()),
                            );
                            (false, FAILED, e, sink.into_output())
                        }
                    }
                }
            };

            // stderr 已在 prompt 返回后、零输出判据之前收干（见上方）。
            (ok, state, detail, acp_out, err_text)
        }
        Err(e) => {
            tracing::error!(connection = %conn_name, run = %run_id, error = %e, "ACP agent 启动失败");
            status.push_live_line(
                &run_id,
                crate::stream::LiveLine::new(
                    crate::stream::KIND_ERR,
                    format!("启动失败：{e}（命令：{prog}）"),
                ),
            );
            (
                false,
                FAILED,
                format!("启动失败：{e}（命令：{prog}）"),
                String::new(),
                String::new(),
            )
        }
    };

    live.end();
    if let Some(pid) = child_pid {
        crate::reaper::unregister(pid);
    }

    // ── 4. 落结果（这一步才落盘）──
    let out = crate::history::RunOutput {
        stdout: Some(crate::history::truncate_output(&stdout)),
        stderr: Some(crate::history::truncate_output(&stderr)),
    };
    // ⚠️ ACP 路径**不撤首轮失败会话**（2026-11-21 用户定案）：错误要有"会话现场"这个
    // 落点 —— 红条挂在那一轮上，点开就在。以前跟随 PTY 路调 `discard_failed_first_turn`，
    // 会话被删后前端 `resetAfterVanishedThread` 找不到落点，只能弹一个居中错误框把红条
    // 的内容再演一遍，还把用户刚发的那条会话弄没了（用户："对话中的出错应该在会话现场
    // 留下；原来的会话还没了"）。PTY / pipe 路保留既有收尾口径，这里只改 ACP。
    let snapshot_end = snap_after(&run_id, rec.workdir.as_deref()).await;
    status.finish_run(
        &conn_name,
        rec.done(RunDone {
            state,
            ok,
            detail,
            snapshot_end,
            // ACP 的原生 session id 存的是 threads::acp_session_id（会话级，握手拿到就写），
            // 不走 run 的 cli_session_id —— 那是 PTY `--resume` 那套，两套刻意分开。
            cli_session_id: None,
            input_tokens: 0,
            output_tokens: 0,
            cached_input_tokens: 0,
            peak_input_tokens: 0,
            compressed: None,
        }),
        out,
    );
}

/// ACP `session/update` → 时间线 + 工具记录 的适配层（docs/32 §5.4 映射表）。
///
/// pipe 路的工具只以 `KIND_TOOL` 的 `LiveLine` 出现在时间线；ACP 路的 `tool_call` 还要落
/// `ToolCallRecord`，`tool_call_update` 按 id 回标结果 —— 这样执行详情里的工具瀑布图才有数据。
struct AcpUpdateSink {
    status: Arc<Status>,
    run_id: String,
    /// agent 通过 `session/update` 主动报来的错误**原文**（见 `acp::UpdateEvent::Error`）。
    /// 只收不猜：有什么显示什么。
    errors: Vec<String>,
    /// 本轮是否收到过**任何给用户看的内容**（非空正文/思考/工具/notice）。
    /// 只在 `session/prompt` 已回 `stop_reason`（agent 真的结束了）后才用来判零输出 ——
    /// 绝不在 agent 还在跑时抢话（2026-11-21 用户在 codex 降级重试那次的纠偏）。
    /// `Meta`（usage/session_info 等控制帧）与空 chunk 不算输出。
    produced_output: bool,
}

impl AcpUpdateSink {
    /// 把 sink 攒下的工具记录吐成 stdout 原文（落 `logs/<id>.json` 用，跟 pipe 路对齐）。
    fn into_output(self) -> String {
        String::new()
    }
}

impl crate::acp::UpdateSink for AcpUpdateSink {
    fn on_update(&mut self, event: crate::acp::UpdateEvent) {
        use crate::acp::UpdateEvent as E;
        match event {
            E::Chunk {
                kind, text, append, ..
            } => {
                // 非空正文/思考才算输出；纯控制性的空 chunk 不算。
                if !text.trim().is_empty() {
                    self.produced_output = true;
                }
                let step = if append {
                    crate::stream::Step::Append(text)
                } else {
                    crate::stream::Step::Push(crate::stream::LiveLine::new(kind, text))
                };
                self.status.push_live(&self.run_id, step);
            }
            E::ToolCall {
                id,
                title,
                kind,
                raw_input,
            } => {
                self.produced_output = true;
                let hint = raw_input
                    .as_ref()
                    .map(|v| v.to_string())
                    .unwrap_or_default();
                let rec = crate::status::ToolCallRecord {
                    id,
                    name: title,
                    hint: crate::history::truncate_output(&hint),
                    args: raw_input,
                    result: None,
                    full_result: None,
                    kind,
                    diff: None,
                    is_error: None,
                    error: None,
                    at: crate::status::now(),
                    finished_at: None,
                    duration_ms: None,
                    image: None,
                };
                self.status.push_tool_call(&self.run_id, rec.clone());
                // 跟 pipe 路同一口径：`名称 · 参数`。前端 `toolLineLabel` 按 ` · `
                // 切出名字再查中文表；以前这里用空格拼，整行被当名字，中文永远命中不了。
                let line_text = crate::stream::tool_line(&rec.name, Some(rec.hint.clone()));
                self.status.push_live_line(
                    &self.run_id,
                    crate::stream::LiveLine::new(crate::stream::KIND_TOOL, line_text),
                );
            }
            E::ToolUpdate {
                id,
                is_error,
                result,
                ..
            } => {
                self.status
                    .mark_tool_result(&self.run_id, &id, is_error, result.as_deref());
            }
            E::Notice { kind, text } => {
                if !text.trim().is_empty() {
                    self.produced_output = true;
                }
                self.status.push_live_line(
                    &self.run_id,
                    crate::stream::LiveLine::new(kind, text),
                );
            }
            E::Error { text } => {
                if !text.trim().is_empty() {
                    // 错误原文一律收下；由调用方在收尾时原样 push（不是兜底，是 agent 原话）。
                    self.errors.push(text);
                }
            }
            E::Meta(_) => {}
        }
    }
}

/// 这一轮随 `session/new` / `session/load` 注入的 MCP server（docs/32 §5.8）。
///
/// `session/new.mcpServers` 是 ACP 协议必填项，但「支持这个字段」因 agent 而异：
/// 这里我们给它带上Projecty MCP，agent 不接受时由 [`new_session_with_fallback`] /
/// [`load_session_with_fallback`] 自动退回空数组 —— 老路（写各家配置文件）仍兜底。
/// ⚠️ 环境变量除了身份（url / key），还要把 `PROJECTY_AGENTD_*` 那套上报入口一并给
/// MCP 子进程：有些 agent 起 MCP 时会清环境，只靠继承会丢工具卡片（2026-11-20）。
fn projecty_mcp_servers(
    api_url: &str,
    api_key: &str,
    ingest: &[(String, String)],
) -> Vec<crate::acp::AcpMcpServer> {
    if api_key.trim().is_empty() {
        // 本机作用域 / 没配 Key —— Projecty MCP 起不来，别注一条必然失败的命令。
        return Vec::new();
    }
    let command = crate::clients::mcp_dest();
    if !command.exists() {
        tracing::warn!(path = %command.display(), "projecty-mcp 没装，这一轮跳过 ACP 动态注入");
        return Vec::new();
    }
    let mut env = vec![
        ("PROJECTY_API_URL".to_owned(), api_url.to_owned()),
        ("PROJECTY_API_KEY".to_owned(), api_key.to_owned()),
    ];
    env.extend(ingest.iter().cloned());
    vec![crate::acp::AcpMcpServer::stdio(
        "projecty",
        &command.display().to_string(),
        env,
    )]
}

/// 先按动态注入建会话；agent 明确拒收 mcpServers 字段时，用空数组再试一次。
/// 拒绝 ≠ 没工具：老路写进各家配置文件的 projecty 仍在。
async fn new_session_with_fallback(
    conn: &crate::acp::AcpConnection,
    cwd: &str,
    mcp: &[crate::acp::AcpMcpServer],
) -> Result<(String, Vec<crate::acp::AcpConfigOption>), String> {
    match conn.session_new(cwd, mcp).await {
        Ok(ok) => Ok(ok),
        Err(e) if !mcp.is_empty() => {
            tracing::warn!(error = %e, "agent 拒收 session/new.mcpServers，退回配置文件注入");
            conn.session_new(cwd, &[]).await
        }
        Err(e) => Err(e),
    }
}

/// 同上，续接已有会话的那一路。
async fn load_session_with_fallback(
    conn: &crate::acp::AcpConnection,
    session_id: &str,
    cwd: &str,
    mcp: &[crate::acp::AcpMcpServer],
) -> Result<Vec<crate::acp::AcpConfigOption>, String> {
    match conn.session_load(session_id, cwd, mcp).await {
        Ok(opts) => Ok(opts),
        Err(e) if !mcp.is_empty() => {
            tracing::warn!(error = %e, "agent 拒收 session/load.mcpServers，退回配置文件注入");
            conn.session_load(session_id, cwd, &[]).await
        }
        Err(e) => Err(e),
    }
}

/// ACP form elicitation 字段 → 前端选项卡。
///
/// enum / bool 直接列选项；自由文本/数字给一枚占位按钮，用户点「其他…」自写答案。
fn elicitation_options(
    field: &crate::acp::ElicitationField,
) -> Vec<crate::assistant::approval::AskOption> {
    use crate::acp::ElicitationFieldKind as Kind;
    match &field.kind {
        Kind::Enum(values) => values
            .iter()
            .map(|v| crate::assistant::approval::AskOption::new(v.clone(), ""))
            .collect(),
        Kind::Boolean => vec![
            crate::assistant::approval::AskOption::new("是", ""),
            crate::assistant::approval::AskOption::new("否", ""),
        ],
        Kind::Text => vec![crate::assistant::approval::AskOption::new("填写", "")],
        Kind::Number | Kind::Integer => {
            vec![crate::assistant::approval::AskOption::new("填写数字", "")]
        }
    }
}

/// 前端返回的 label → ACP requestedSchema 期待的 JSON 值。空串/解析失败 = 取消。
fn elicitation_value(
    field: &crate::acp::ElicitationField,
    chosen: &str,
) -> Option<serde_json::Value> {
    use crate::acp::ElicitationFieldKind as Kind;
    if chosen.is_empty() {
        return None;
    }
    let typed = match &field.kind {
        Kind::Enum(values) => {
            return values
                .iter()
                .find(|v| v.as_str() == chosen)
                .map(|v| serde_json::Value::String(v.clone()));
        }
        Kind::Boolean => match chosen {
            "是" => return Some(serde_json::Value::Bool(true)),
            "否" => return Some(serde_json::Value::Bool(false)),
            _ => return None,
        },
        Kind::Text => serde_json::Value::String(chosen.to_owned()),
        Kind::Number => {
            if chosen == "填写数字" {
                field.default.clone().filter(|v| v.is_number())?
            } else {
                let n = chosen.parse::<f64>().ok()?;
                serde_json::Number::from_f64(n).map(serde_json::Value::Number)?
            }
        }
        Kind::Integer => {
            if chosen == "填写数字" {
                field.default.clone().filter(|v| v.is_number())?
            } else {
                serde_json::json!(chosen.parse::<i64>().ok()?)
            }
        }
    };
    Some(typed)
}

/// 落盘原文的闸门：一个 agent 能吐几百 MB，不能无上限地攒在内存里。
///
/// ⚠️ 这里只留**前** `RAW_KEEP` 字节（老实现是攒全量再 `truncate_output` 掐头去尾）。
///    对界面没有影响：默认显示的是**解析后的 AI 输出**（那份有独立的上限、且留的是最新的一段），
///    这里的原文只在「查看输出」和落盘历史里用。
const RAW_KEEP: usize = 1024 * 1024;

/// 从事件里抽「流程图起点」要的那几项。
fn trigger_of(ev: &Event) -> Trigger {
    Trigger {
        event_type: ev.event_type.clone().unwrap_or_default(),
        // 事件来的没有定时任务 id —— 只有 `schedules::tick_once` 会填。
        schedule_id: None,
        task_key: ev.task_key.clone(),
        project_key: ev.project_key.clone(),
        wiki_id: ev.wiki_id.map(|w| w.to_string()),
        actor_name: ev.actor_name.clone(),
        summary: ev.summary.clone(),
    }
}

/// 收尾时「为什么停的」：没人写原因 = 手动停的；watchdog 超时自己写好了原因。
///
/// ⚠️ 必须在 `live.end()` / `finish_run` **之前**读 —— 结束后这条登记就没了。
fn stop_detail(status: &Status, run_id: &str) -> String {
    status
        .stop_reason(run_id)
        .unwrap_or_else(|| "已手动停止".to_owned())
}

/// 人点了「停止执行」：给子进程发信号。
///
/// ⚠️ 为什么不是「把 tokio 任务 abort 掉」：abort 只停我们这一侧，**子进程会变成孤儿继续跑**
/// （agent 可能正在改数据）。必须真的把进程杀掉。
///
/// - Unix：子进程在**自己的进程组**里（spawn 时 `process_group(0)`）⇒ `kill -TERM -<pgid>`
///   连它拉起来的子进程一起收；`STOP_GRACE` 后还在就补一发 `-KILL`。
/// - Windows：`taskkill /T /F` 杀整棵树（agent CLI 常是 `.cmd` 包了一层）。
///
/// 返回 `Err` = 这次执行已经结束了（界面据此提示「刷新看看」，而不是假装停成功了）。
pub fn stop_run(status: &Arc<Status>, run_id: &str) -> Result<()> {
    stop_run_with_reason(status, run_id, "已手动停止")
}

/// [`stop_run`] 的带原因版：无人值守单轮超时由 watchdog 调 —— 结束状态里要写清
/// 「超时停的」，别显示成用户手动停的（`Status::stop_reason`）。
pub fn stop_run_with_reason(status: &Arc<Status>, run_id: &str, reason: &str) -> Result<()> {
    let Some(pid) = status.request_stop_with_reason(run_id, reason) else {
        bail!("这次执行已经结束了，刷新看最新状态。");
    };
    // ⚠️⚠️ `pid == 0` 是**进程内执行**（内置助手）的哨兵，它没有子进程可发信号：
    //    停止全靠上面 `request_stop_with_reason` 刚置下的那个意图，执行循环自己会读。
    //    **绝不能往下走 signal** —— `kill(0, SIGTERM)` 打的是**整个进程组**，
    //    会把 agentd 自己和别的会话一起带走。
    if pid == 0 {
        tracing::info!(run = %run_id, "进程内执行：只置停止意图，不发信号");
        return Ok(());
    }
    tracing::info!(run = %run_id, pid, "收到停止请求，给子进程发信号");

    #[cfg(unix)]
    {
        signal_unix("TERM", pid);
        // 有的 CLI 会忽略 TERM、或在收尾时卡住 ⇒ 给一个宽限期再补 KILL。
        let status = status.clone();
        let run_id = run_id.to_owned();
        tokio::spawn(async move {
            tokio::time::sleep(STOP_GRACE).await;
            // ⚠️ 只有「还登记着」才补刀：正常退出时 `spawn_run` 已经注销了，这里读不到就
            //    说明不用再管（否则会误杀一个已经被系统回收、pid 可能又被别人复用了的进程）。
            if status.stop_requested(&run_id) {
                tracing::warn!(run = %run_id, pid, "停止超时，改用 KILL");
                signal_unix("KILL", pid);
            }
        });
    }
    #[cfg(windows)]
    {
        // `/T` = 连子进程一起；`/F` = 强制。
        if let Err(e) = crate::spawn::cmd("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .status()
        {
            tracing::warn!(pid, error = %e, "taskkill 失败");
        }
    }
    #[cfg(not(any(unix, windows)))]
    let _ = pid;

    Ok(())
}

/// 给**整个进程组**发信号。
///
/// 用系统的 `kill` 而不是引 `libc`：本仓已经有一堆「调系统自带命令」的先例
/// （`afplay` / `osascript` / `pkexec` / `open`），为一次信号拖一坨 unsafe FFI 进来不值当。
///
/// ⚠️ 参数顺序不能反：`kill -TERM -<pgid>` —— 负号表示「进程组」，不是选项。
///    实测 `/bin/kill -TERM -<pid>` 对 `process_group(0)` 起的子进程 rc=0 且整组收到。
#[cfg(unix)]
pub(crate) fn signal_unix(sig: &str, pid: u32) {
    let target = format!("-{pid}");
    match crate::spawn::cmd("kill")
        .args([format!("-{sig}"), target])
        .status()
    {
        // 进程已经没了是**正常**的（用户点得慢、或它自己先退了）—— 不当错误。
        Ok(st) if !st.success() => tracing::debug!(pid, sig, "发信号返回非 0（进程可能已经退出）"),
        Err(e) => tracing::warn!(pid, sig, error = %e, "发信号失败"),
        Ok(_) => {}
    }
}

/// 提示音总开关的**运行期副本**：配置加载 / 重载时由 `main::load_config` 写入
/// （`set_notify_sound`），事实源始终是 `projecty.toml` 的 `notify_sound`。
/// 默认开 —— 配置还没读到（启动第一拍 / 单测）时不该哑着。
static NOTIFY_SOUND: AtomicBool = AtomicBool::new(true);

/// 配置重载时同步提示音开关（唯一写入点：`main::load_config`）。
pub(crate) fn set_notify_sound(on: bool) {
    NOTIFY_SOUND.store(on, Ordering::Relaxed);
}

/// 探测某家 ACP agent 的可切换配置档（model / thought_level / mode …，docs/32 §模型切换）。
///
/// 起一个**短命**进程：握手 → `session/new`（响应里带 `configOptions`）→ 收下所有
/// select 档 → 直接 kill。为什么要起进程：配置档是 agent 自己的配置（provider / 登录
/// 状态）决定的，agentd 没法凭空知道，只能问它本人。
///
/// ⚠️ 缓存 60 秒：下拉每点开一次就起一个 opencode 要 1~2s、还可能在启动鉴权时卡住；
///    缓存后重复点开是瞬时的。改了 agent 自己的配置最多等一分钟刷新。
pub async fn acp_probe_configs(
    client: &str,
    cwd: Option<std::path::PathBuf>,
) -> Result<Vec<crate::acp::AcpConfigOption>, String> {
    use std::sync::Mutex as StdMutex;
    use std::time::{Duration as StdDuration, Instant};

    static CACHE: StdMutex<Option<(String, Instant, Vec<crate::acp::AcpConfigOption>)>> =
        StdMutex::new(None);
    const TTL: StdDuration = StdDuration::from_secs(60);

    let key = format!("{client}|{}", cwd.as_ref().map(|p| p.display().to_string()).unwrap_or_default());
    if let Ok(g) = CACHE.lock()
        && let Some((k, at, v)) = g.as_ref()
        && k == &key
        && at.elapsed() < TTL
    {
        return Ok(v.clone());
    }

    let spec = crate::clients::acp_of(client)
        .ok_or_else(|| format!("客户端 {client} 不支持 ACP"))?;
    // codex 是自带 adapter 桥接：用运行时探测的 [node, adapter.js] + CODEX_PATH。
    let (argv, extra_env): (Vec<String>, Vec<(String, String)>) =
        if spec.program == crate::codex_acp::PROGRAM_MARKER {
            crate::codex_acp::launch()
                .ok_or_else(|| "找不到本机 codex / node，无法探测 Codex 模型".to_owned())?
        } else {
            let program = crate::clients::program_path(spec.program)
                .ok_or_else(|| format!("找不到 {} 命令", spec.program))?;
            let mut argv = vec![program.display().to_string()];
            argv.extend(spec.args.iter().map(|s| (*s).to_owned()));
            (argv, Vec::new())
        };

    let (program, args) = argv.split_first().ok_or_else(|| "ACP 启动命令为空".to_owned())?;
    let mut cmd = crate::spawn::tok_cmd(program);
    cmd.args(args)
        .envs(extra_env)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    if let Some(dir) = &cwd
        && dir.is_dir()
    {
        cmd.current_dir(dir);
    }
    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动 {} 失败：{e}", spec.program))?;
    let pid = child.id();
    let stdin = child.stdin.take().ok_or_else(|| "ACP 进程 stdin 不可用".to_owned())?;
    let stdout = child.stdout.take().ok_or_else(|| "ACP 进程 stdout 不可用".to_owned())?;
    let conn = crate::acp::AcpConnection::new(stdout, stdin, crate::acp::PermissionPolicy::AutoApprove);

    let result = async {
        let _init = conn.initialize().await?;
        let abs_cwd = cwd
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| std::env::current_dir().map(|p| p.display().to_string()).unwrap_or_default());
        // 探测配置档用不到工具，空 mcpServers 即可（少起一个 MCP 子进程）。
        let (_, options) = conn.session_new_with_models(&abs_cwd, &[]).await?;
        if options.is_empty() {
            Err("这家 agent 没通过 ACP 报出可切换配置档".to_owned())
        } else {
            Ok(options)
        }
    };
    let out = match tokio::time::timeout(std::time::Duration::from_secs(15), result).await {
        Err(_) => Err("探测配置档超时（15s）".to_owned()),
        Ok(r) => r,
    };

    // 短命进程：无论成败都收掉（进程组，防孙进程漏网）。
    drop(conn);
    if let Some(pid) = pid {
        crate::reaper::register(pid, spec.program);
        #[cfg(unix)]
        signal_unix("TERM", pid);
        #[cfg(not(unix))]
        let _ = child.kill();
        crate::reaper::unregister(pid);
    }
    let _ = child.wait().await;

    if let Ok(v) = &out
        && let Ok(mut g) = CACHE.lock()
    {
        *g = Some((key, Instant::now(), v.clone()));
    }
    out
}

/// 提示音的音色 —— 两种情形用两句话，别让人靠猜。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Tone {
    /// **有了结果 / 有件事在等人答**：执行成功、`ask_user` 卡片挂上表、手动模式收到事件。
    Done,
    /// **执行失败中断**。换一个更沉的音色 —— 跟「成了」同一个声音等于没提醒
    /// （2026-11-14 用户：「agent 执行如果由于某些原因失败中断，需要有另外一种提示音」）。
    Failed,
}

/// 全进程**唯一**的提示音 —— 三个场合用它：执行完成（`gui::run_finished`）、
/// 有一件事在等人答（`gui::ask_attention`）、手动模式收到事件（`gui::event_heard`）。
/// **三处都经 GUI 事件循环、都过同一道闸**：窗口在前台（用户正看着）一律不响。
/// **三平台**各用系统自带的声音，尽量零依赖。
///
/// 音色按 [`Tone`] 分两句：成功 / 提醒用系统默认那一声，失败换更沉的一两声。
/// `notify_sound = false` ⇒ 一起哑（一个开关管一类，别处不再各判各的）。
/// 播不出声**不该**影响运行器（静默忽略）：环境里没有播放命令 / 没有声卡都别报错，
/// 消息通知面板里的列表始终是兜底提示。
pub(crate) fn play_notify_sound(tone: Tone) {
    if !NOTIFY_SOUND.load(Ordering::Relaxed) {
        return;
    }
    #[cfg(target_os = "macos")]
    {
        // afplay 系统提示音（一次性进程）。两句话都从系统自带那套里挑，不随包发音频：
        // 成了 = Glass（清脆一声），没成 = Basso（低沉一声，一听就知道不是好消息）。
        let file = match tone {
            Tone::Done => "/System/Library/Sounds/Glass.aiff",
            Tone::Failed => "/System/Library/Sounds/Basso.aiff",
        };
        let _ = crate::spawn::cmd("afplay").arg(file).spawn();
    }

    #[cfg(target_os = "windows")]
    {
        // PowerShell 控制台 beep：零依赖，任何 Windows 都能响。
        // ⚠️ release 是 GUI 子系统（没有控制台窗口），但 `[console]::beep` 走的是
        //    kernel32 `Beep`（经声音设备发声），不依赖控制台窗口，照常能响。
        // 成了 = 一短高音；没成 = 两个递降的短音（听感上就是「咚、咚」的往下走）。
        let script = match tone {
            Tone::Done => "[console]::beep(880,220)",
            Tone::Failed => "[console]::beep(440,180); [console]::beep(330,260)",
        };
        let _ = crate::spawn::cmd("powershell")
            .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", script])
            .spawn();
    }

    #[cfg(target_os = "linux")]
    {
        // 依次试常见播放器：paplay（PulseAudio）→ aplay（ALSA）→ canberra-gtk-play（libcanberra）。
        // 哪个命令存在就用哪个；一个都没有就放弃 —— 至少消息通知面板兜底。
        // ⚠️ 显式 `[..]` 切成 slice：几个字面量长度不一，不做 coercion 会有类型错误。
        let candidates: [&[&str]; 3] = match tone {
            Tone::Done => [
                &["paplay", "/usr/share/sounds/freedesktop/stereo/bell.oga"][..],
                &["aplay", "/usr/share/sounds/alsa/Front_Center.wav"][..],
                &["canberra-gtk-play", "-i", "bell"][..],
            ],
            // freedesktop 那套声音主题里 error 是「不行了」那一句，warning 作退路。
            Tone::Failed => [
                &["paplay", "/usr/share/sounds/freedesktop/stereo/dialog-error.oga"][..],
                &["canberra-gtk-play", "-i", "dialog-error"][..],
                &["aplay", "/usr/share/sounds/alsa/Front_Center.wav"][..],
            ],
        };
        for argv in candidates {
            // spawn 成功 ≈ 命令存在（播放本身是异步子进程，播没播出不好同步检测，忽略）。
            if crate::spawn::cmd(argv[0])
                .args(&argv[1..])
                .spawn()
                .is_ok()
            {
                break;
            }
        }
    }
}

/// 怎么拉起这条命令。ACP-only（用户拍板 2026-11-20）：只有一种拉法。
#[derive(Debug)]
pub enum Launch {
    /// ACP server：起一个讲 ACP 协议的子进程，握手后用 `session/prompt` 送指令、
    /// 收 `session/update`（docs/32）。`argv` 是启动命令，**不含 prompt**。
    ///
    /// 会话续接：首轮 `session/new` 拿到原生 session id 存进 `Thread.acp_session_id`，
    /// 后续轮 `session/load` 复用同一条（agent 自己记得上文、那边也不堆会话，2026-11-20）。
    /// agent 不支持 `loadSession` 或 load 失败时才退回 `session/new` + 拼历史兜底。
    Acp {
        argv: Vec<String>,
        /// 启动时注入的额外环境变量（codex 桥接用它传 CODEX_PATH；普通 ACP 为空）。
        env: Vec<(String, String)>,
        cwd: Option<PathBuf>,
        /// 这次跑的是哪家（`clients.rs` id），只为记日志 / 埋点。
        client: String,
        /// 权限策略：有人看着 → AskUser，无人值守 → AutoApprove（docs/32 §5.5）。
        policy: crate::acp::PermissionPolicy,
        /// 要发给 agent 的指令文本（ACP 走 `session/prompt`，不进 argv）。
        prompt: String,
    },
}

/// 这次执行走哪条路。**纯函数** —— 「程序在不在」由调用方查好传进来。
///
/// ACP-only（用户拍板 2026-11-20）：agent 执行一律走 ACP，Projecty侧才有真实的结构化会话记录。
/// 没有可用 ACP（这家没入口 / 程序没找到）就返回 `NoCommand`，**绝不**静默退回 PTY / 管道。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    /// ACP server：结构化协议（docs/32）。这家有 ACP 入口且程序在。
    Acp,
    /// 没有可用 ACP —— 调用方按「有没有模板 / 程序在不在」说准话。
    NoCommand,
}

fn route(has_acp: bool, acp_program_found: bool) -> Route {
    if has_acp && acp_program_found {
        Route::Acp
    } else {
        Route::NoCommand
    }
}

/// 收到事件 / 主动发起后到底跑什么 —— 按**所选客户端**内置的模板拼：
/// 用户只要选「用哪个客户端」，不用懂命令、也不用懂变量。
///
/// ACP-only：这家有 ACP 入口且程序在 ⇒ 返回 `Launch::Acp`；否则给一句人话报错。
///
/// ⚠️ `client` 与 `dir` 都由调用方**显式**给（客户端跟着会话走，连接上已没有这些字段）；
///    补充指令 `extra` 拼进 prompt 的末尾。
///
/// ACP 的会话续接不走这里的 `_session`（那是老 CLI 认领链路的残留）：首轮 `session/new`
/// 拿到的原生 session id 存进 `Thread.acp_session_id`，后续轮 `session/load` 复用。
fn command_for_with(
    client: &str,
    ev: &Event,
    extra: &str,
    dir: Option<PathBuf>,
    _session: Option<&str>,
    // 有人看着（工作台手动发起）⇒ AskUser；无人值守（定时任务 / 群机器人）⇒ AutoApprove。
    allow_terminal: bool,
) -> Result<Launch> {
    // 这次执行在哪个目录里干活 —— 管道与 PTY 两条路都要带上，所以在这儿收一次。
    let cwd = dir;
    // ⚠️ 目录不存在就别往下走了：`Command::spawn` 对「**工作目录**不存在」和「可执行文件不存在」
    //    给的是**同一句** `No such file or directory (os error 2)`（2026-10-25 用 rustc 实测：
    //    `cmd.current_dir("/nope/…")` 就报这句）。用户看到只会以为「命令没装」，
    //    于是去重装 CLI —— 完全修不对。在这儿拦一句准话，比事后猜便宜得多。
    if let Some(d) = &cwd
        && !d.is_dir()
    {
        bail!("工作目录不存在：{}，换一个目录再试", d.display());
    }

    let id = client;
    // ⚠️ 内置客户端（Projecty Agent）不拉子进程 —— agentd 自己跑 agent loop。
    //    `run_connection` / `run_proactive` 在进这里**之前**已经分流去 `spawn_run_builtin`，
    //    所以正常走不到这句；真走到说明哪条路径漏了判断，给一句准话比「找不到 命令」强。
    if crate::clients::is_builtin(id) {
        bail!(
            "「{}」是内置 agent，不能走外部命令。",
            crate::clients::label_of(id)
        );
    }

    // ACP-only：直接查这家有没有 ACP 入口（无开关回退）。
    let acp = crate::clients::acp_of(id);
    // codex 是「自带 adapter」形态：program 是伪标记 `codex-acp`，真实启动命令（node +
    // vendor adapter.js + CODEX_PATH env）由 `codex_acp::launch()` 运行时探测拼出。
    // 一处算出、后面判定与构造共用，别查两遍。
    let acp_bridge = crate::agent_adapter::adapter_for(id)
        .and_then(|a| a.launch())
        .map(|spec| (spec.argv, spec.env));
    let acp_prog = match acp {
        Some(a) if a.program == crate::codex_acp::PROGRAM_MARKER => {
            acp_bridge.as_ref().map(|(argv, _)| PathBuf::from(&argv[0]))
        }
        Some(a) => crate::clients::program_path(a.program),
        None => None,
    };
    let prompt = builtin_prompt_with(ev, extra);
    match route(acp.is_some(), acp_prog.is_some()) {
        Route::Acp => {
            // 开关开 + 这家有 ACP 模板 + 程序在。ACP 的 prompt 走 session/prompt，不进 argv。
            let a = acp.expect("route 说走 ACP 就一定有 ACP 模板");
            // codex 桥接：用运行时探测出的 [node, adapter.js] + CODEX_PATH，不用静态 program/args。
            let (argv, extra_env): (Vec<String>, Vec<(String, String)>) =
                if a.program == crate::codex_acp::PROGRAM_MARKER {
                    acp_bridge.expect("route 说走 ACP 就一定探到了 codex 桥接")
                } else {
                    let program = acp_prog.expect("route 说走 ACP 就一定找到了程序");
                    let mut argv = vec![program.display().to_string()];
                    argv.extend(a.args.iter().map(|s| (*s).to_owned()));
                    let env = a
                        .env
                        .iter()
                        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                        .collect();
                    (argv, env)
                };
            Ok(Launch::Acp {
                argv,
                env: extra_env,
                cwd,
                client: id.to_owned(),
                // allow_terminal = 人开口 ⇒ 有人看着 ⇒ AskUser；无人值守 ⇒ AutoApprove。
                policy: if allow_terminal {
                    crate::acp::PermissionPolicy::AskUser
                } else {
                    crate::acp::PermissionPolicy::AutoApprove
                },
                prompt,
            })
        }
        Route::NoCommand => {
            // ACP-only（用户拍板 agent 执行都走 ACP）：这家没 ACP 入口、或 ACP 启动程序没找到。
            // 不静默退回 PTY / 管道 —— 那样Projecty侧就没有真实会话记录了。给一句准话。
            if let Some(a) = acp {
                // codex 是自带 adapter 桥接：没探到 codex / node / adapter 落盘失败都会到这。
                if a.program == crate::codex_acp::PROGRAM_MARKER {
                    return Err(anyhow!(
                        "找不到本机的 codex / node，先装好 Codex CLI 和 Node.js"
                    ));
                }
                // 有 ACP 模板，只是启动程序没找到（如 npx / opencode 不在 PATH）。
                return Err(anyhow!(
                    "找不到 {} 命令（「{}」的 ACP 入口）",
                    a.program,
                    crate::clients::label_of(id)
                ));
            }
            Err(anyhow!(
                "「{}」没有 ACP 入口，换一个支持 ACP 的客户端",
                crate::clients::label_of(id)
            ))
        }
    }
}

/// 内置指令：从事件本身拼出「哪条任务 / 哪个文档、该干什么」。
///
/// 用户不用写、也不用懂变量 —— 事件里本来就有 `summary` / `task_key` / `wiki_id` /
/// `project_key`。这也是「命令为什么不该由用户配」的答案：事件已经说清了要干什么，
/// 剩下的只是措辞。
#[cfg(test)]
fn builtin_prompt(ev: &Event) -> String {
    builtin_prompt_with(ev, "")
}

/// `builtin_prompt` + 一段**补充指令**（`extra`）。非空时以「补充指令：」小节追加在末尾，
/// 让 agent 明确知道「这是我额外要求的」，而不是混进事件描述里。
fn builtin_prompt_with(ev: &Event, extra: &str) -> String {
    // ⚠️ **定时任务：正文前钉一条固定上下文，明确告诉 agent「调度已设好、别再造一套」。**
    //    `ev.summary` 是任务标题（「每 30 分钟汇报 X」），那是**给人看的调度描述**，
    //    拼进去模型会读成「用户要求每 30 分钟做一次」，于是回头找 `schedule_create`
    //    （2026-10-28 用户报过：定时任务会话里它每轮都回「我建不了，你手动加」）。
    //    但只「不拼标题」还不够（2026-11-22 Cursor 把用户 prompt 里「建个每天拉 HN 的
    //    定时任务」当真，建了 sleep 24h 常驻 shell + watch ⇒ prompt 挂死）⇒ 主动说清楚。
    //    「补充指令：」这个前缀同理 —— 定时任务没有「谁补充了一句」这回事。
    if is_schedule_run(ev) {
        let ask = extra.trim();
        let body = if ask.is_empty() {
            ev.summary.as_str()
        } else {
            ask
        };
        return format!("{SCHEDULE_TASK_PREAMBLE}\n\n{body}");
    }
    let tail = if let Some(k) = ev.task_key.as_deref().filter(|k| !k.is_empty()) {
        format!("先调用 get_task 看 {k} 的完整详情，再按你的角色规范推进。")
    } else if let Some(w) = ev.wiki_id {
        if ev.event_type.as_deref() == Some("doc.annotated") {
            // 批注事件：summary 里已有锚点引用 + 批注正文摘要，引导 agent 拿完整批注列表
            // （可能不止一条未解决），改完文档后顺手解决批注，闭环。
            format!(
                "先用 wiki_list_annotations 查看文档 {w} 上的批注，按批注内容修改文档，完成后用 wiki_resolve_annotation 解决对应批注。"
            )
        } else {
            format!("先读文档 {w}，再按你的角色规范处理。")
        }
    } else if let Some(p) = ev.project_key.as_deref().filter(|k| !k.is_empty()) {
        format!("先看项目 {p} 的情况，再按你的角色规范处理。")
    } else {
        String::new()
    };
    let prompt = if tail.is_empty() {
        ev.summary.clone()
    } else {
        format!("{}\n\n{tail}", ev.summary)
    };
    let extra = extra.trim();
    if extra.is_empty() {
        prompt
    } else {
        format!("{prompt}\n\n补充指令：{extra}")
    }
}

/// 内置助手这一轮真正喂给模型的整段：上文（可能为空）+ 这一轮的诉求。
///
/// ⚠️ 诉求**恒为** `builtin_prompt_with(ev, prompt)` —— 事件提示（「刚刚发生了什么」+
///    「先看 X 的详情」）在**续跑时也不能丢**：无人值守每轮讲的都是事件本身，丢了它
///    模型只剩一句「接着上文」，根本不知道这轮要处理什么。定时任务也顺带受益
///    （任务标题不再被上文吞掉）。2026-10-23 修的就是这条 —— 之前非空上文分支只放
///    裸 `prompt`，无人值守因此「看不见事件」。
fn model_prompt_with(context: &str, ev: &Event, prompt: &str) -> String {
    let ask = builtin_prompt_with(ev, prompt);
    if context.is_empty() {
        ask
    } else if is_schedule_run(ev) {
        // 定时任务的「上文」是它自己前几次执行，不是跟谁的对话 —— 别用「我说」这种口吻，
        // 那会让模型以为屏幕前有个人在接着聊。
        format!("{context}\n\n这次要做的事：\n{ask}")
    } else {
        format!("{context}\n\n接着上文的对话，现在轮到我说：\n{ask}")
    }
}

/// ACP 专用的「Projecty会话上文」拼装：阶段 1 每轮 `session/new`，agent 自己没有记忆，
/// 只能靠我们把这条会话之前说过的话一并喂给它（跟内置助手 `model_prompt_with` 同一入口）。
///
/// 只认落盘记录里的 `prompt`（用户原话）+ `reply`（这一轮的正文）—— 工具过程不进去，
/// 免得把 agent 自己的内部流水当成人话反复喂。外 CLI 老记录没有 `prompt` 就跳过那一轮。
fn acp_thread_context(recs: &[RunRecord]) -> String {
    let parts: Vec<String> = recs
        .iter()
        .rev()
        .take(20)
        .rev()
        .filter(|r| !r.revoked)
        .filter_map(|r| {
            let said = r.prompt.as_deref().unwrap_or("").trim();
            let answered = r.reply.as_deref().unwrap_or("").trim();
            if said.is_empty() && answered.is_empty() {
                return None;
            }
            // 单轮正文封顶：外部 CLI 没有我们的 token 预算口径，别把长回复整段塞进去。
            let answered: String = answered.chars().take(4000).collect();
            Some(format!("用户：{said}\n助手：{answered}"))
        })
        .collect();
    parts.join("\n\n")
}

/// 等这条会话没人用（最多 [`USER_BUSY_WAIT`]）。
///
/// 判据是 [`Status::live_thread_states`] 里有没有这条会话 —— `running` 和 `idle` 都算：
/// `idle` = CLI 答完停在输入框等你输入，那条 PTY 还活着，管道这时候跑就是两个进程持有
/// 同一个 CLI 会话。`running` 也要等（内置助手 / 首次发起的 PTY 正在跑）。
///
/// 返回 `true` = 等到了 / 本来就没人在用；`false` = 超时还在用。
async fn wait_thread_idle(status: &Status, name: &str, thread_id: &str) -> bool {
    wait_thread_idle_with(status, name, thread_id, USER_BUSY_WAIT, USER_BUSY_POLL).await
}

/// [`wait_thread_idle`] 的本体：超时 / 轮询间隔可传，测试才跑得动。
async fn wait_thread_idle_with(
    status: &Status,
    name: &str,
    thread_id: &str,
    wait: Duration,
    poll: Duration,
) -> bool {
    let deadline = Instant::now() + wait;
    loop {
        let busy = status
            .live_thread_states(name)
            .iter()
            .any(|(t, _)| t == thread_id);
        if !busy {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(poll).await;
    }
}

/// 这一轮是不是「定时任务到点」。
///
/// ⚠️ 判据用 `event_type` 而不是 `trigger_override.is_some()`：群机器人 / 无人值守事件
///    也会带 trigger，但它们没有「一条已经存在的调度」这回事。
fn is_schedule_run(ev: &Event) -> bool {
    ev.event_type.as_deref() == Some(SCHEDULE_EVENT)
}

/// `text` 里第一行有内容的，最多 `max` 个字（超了补 `…`）。
///
/// ⚠️ 按**字符**截、不按字节 —— stderr 里常有中文和全角标点，按字节切会切在 UTF-8
///    中间那个字节上，直接 panic。
fn first_line(text: &str, max: usize) -> Option<String> {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let mut out: String = line.chars().take(max).collect();
    if line.chars().count() > max {
        out.push('…');
    }
    Some(out)
}

/// ACP 一轮零输出（agent 已回 stop_reason，却没吐任何正文/思考/工具/错误）时的收尾。
///
/// ACP 标准 `session/update` 里没有 error 类型，agent 报错常只落在自己的 stderr；
/// PTY 路失败时早就取 stderr 首行显示（见上方 `first_line(&err_text, 120)`），
/// ACP 路以前抓了 stderr 却在零输出分支扔掉 —— 这里对齐。
/// 同时标 `FAILED`：界面红条 / run 状态 / 完成提示音三处口径必须一致，
/// 不能"底层异常了、界面说没内容、状态却报 ok"（2026-11-21 用户质疑）。
fn acp_silent_finish(err_text: &str) -> (String, &'static str) {
    let base = "本轮结束，但没有返回任何内容。";
    let fact = crate::clients::known_failure_hint(err_text)
        .or_else(|| first_line(err_text, 120))
        .map(|line| format!("{base}stderr：{line}"))
        .unwrap_or_else(|| base.to_owned());
    (fact, FAILED)
}

/// `~/.projecty/agentd-state/<name>.cursor`
fn cursor_file(name: &str) -> PathBuf {
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    crate::home_dir()
        .join(".projecty")
        .join("projecty-state")
        .join(format!("{safe}.cursor"))
}

fn read_cursor(path: &Path) -> Option<Uuid> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| Uuid::parse_str(s.trim()).ok())
}

fn write_cursor(path: &Path, id: Uuid) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = std::fs::write(path, id.to_string()) {
        tracing::warn!(path = %path.display(), error = %e, "游标落盘失败");
    }
}

// ── 活动流：agent 到底干了什么 ───────────────────────────────────────
//
// agent 改实体**不经过 agentd**（它自己按 stdio 接 `projecty-mcp` 打后端）⇒ 想「实时看到它
// 创建了文档 / 改了任务」只能去问后端要 `operation_logs`。后端为此开了
// `GET /api/v1/agent/activity`：按**游标**增量给「这把 API Key 干过的事」。
//
// ⚠️ 为什么不用 `page/page_size`：`operation_logs` 按 `created_at DESC` 排、新数据从「新」端
//    插进来 ⇒ 翻页时窗口里的行会变，**只翻两页就停 = 永久漏掉一批**。游标锚在「上一条的 id」
//    上（`id > cursor`，而 id 是 uuid v7 时间有序）就不漂、不重、不漏。

#[derive(Debug, Deserialize)]
struct ActivityPage {
    items: Vec<ActivityRow>,
    cursor: Option<Uuid>,
}

/// 后端 `OperationLogView` 里我们要用的那几个字段；其余整行原样留在 `detail` 里
/// （详情弹窗要用 `diff` / `snapshot` / `diff_display` / `risk_flags`）。
#[derive(Debug, Deserialize)]
struct ActivityRow {
    id: Uuid,
    module: String,
    action: String,
    target_type: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    human_summary: String,
    #[serde(default)]
    task_key: Option<String>,
    #[serde(default)]
    task_title: Option<String>,
    #[serde(default)]
    project_name: Option<String>,
    #[serde(default)]
    from_status_name: Option<String>,
    #[serde(default)]
    to_status_name: Option<String>,
    created_at: chrono::DateTime<chrono::Utc>,
    /// 没在上面点名的字段（`diff` / `snapshot` / `diff_display` / `request_source`…）
    /// 全部原样收着 —— 详情弹窗直接照审计页那套渲染。
    #[serde(flatten)]
    detail: serde_json::Map<String, serde_json::Value>,
}

impl ActivityRow {
    /// 转成界面要的产物卡片。
    fn into_artifact(self) -> Artifact {
        // 卡片标题：优先「任务短键 + 标题」，其次项目名，最后退回实体类型。
        let label = match (self.task_key.as_deref(), self.task_title.as_deref()) {
            (Some(k), Some(t)) if !t.is_empty() => format!("{k} {t}"),
            (Some(k), _) => k.to_owned(),
            (None, Some(t)) if !t.is_empty() => t.to_owned(),
            _ => self
                .project_name
                .clone()
                .unwrap_or_else(|| self.target_type.clone()),
        };
        Artifact {
            id: self.id.to_string(),
            at: self.created_at.to_rfc3339(),
            action: format!("{}.{}", self.module, self.action),
            target_type: self.target_type,
            label,
            human_summary: if self.human_summary.is_empty() {
                self.summary
            } else {
                self.human_summary
            },
            from_status_name: self.from_status_name,
            to_status_name: self.to_status_name,
            detail: serde_json::Value::Object(self.detail),
        }
    }
}

/// 每个连接一条：把「这个连接（这把 API Key）干过的事」实时挂到对应那次执行上。
///
/// 为什么独立于事件长轮询（`run_connection`）：那条一次能挂 55 秒，等它回来界面早过时了。
pub async fn run_activity_poller(
    conn: Connection,
    default_api_url: String,
    status: Arc<Status>,
) -> Result<()> {
    // ⚠️ 唯一出口：连接级 `api_url` 优先，否则回落**顶层**（见 `config::resolve_api_url`）。
    let base = crate::config::resolve_api_url(&conn, &default_api_url).to_owned();
    let url = format!("{base}/api/v1/agent/activity");

    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        "X-API-Key",
        reqwest::header::HeaderValue::from_str(conn.api_key.trim())
            .with_context(|| format!("connection「{}」的 api_key 含非法字符", conn.name))?,
    );
    let client = Client::builder()
        .default_headers(headers)
        .timeout(Duration::from_secs(30))
        .build()?;

    // ── 起步：只把游标定位到「现在」，**不灌历史** ──
    // 「动态」按轮次展示（这一轮调了什么、结果是什么）。启动时把后端最近 N 条灌进来，
    // 会让面板一打开就是不知道哪一轮的旧数据 —— 用户实测踩到（2026-10-25）。
    // 这里只拿游标：之后的增量才会进 feed；历史要看去别处（执行记录 / 审计）。
    //
    // ⚠️ 拿不到游标（`None`）只有一个原因：这把 Key 在 `operation_logs` 里**一条都没有**
    //    （后端在没有 since_id 时给的是「最近 N 条」，有记录就一定给得出游标）
    //    —— 那本来就没有历史可补，直接从空游标起步是对的。
    let mut warned = false;
    let mut cursor: Option<Uuid> = loop {
        match fetch_activity(&client, &url, None, 20).await {
            Ok(page) => break page.cursor,
            Err(e) => {
                // ⚠️ 只 warn 一次：后端偏旧（没有这条路由）时会一直失败，每 15 秒刷一条
                //    warn 会把日志淹掉。
                if !warned {
                    warned = true;
                    tracing::warn!(
                        connection = %conn.name,
                        error = %format!("{e:#}"),
                        "活动流暂时拉不到，产物卡片会自动重试"
                    );
                }
                tokio::time::sleep(ERROR_BACKOFF).await;
            }
        }
    };
    tracing::info!(connection = %conn.name, cursor = ?cursor, "开始采集执行产物");

    loop {
        let wait = if status.has_running(&conn.name) {
            ACTIVITY_FAST
        } else {
            ACTIVITY_IDLE
        };
        tracing::debug!(
            connection = %conn.name,
            wait_secs = wait.as_secs(),
            cursor = ?cursor,
            has_running = status.has_running(&conn.name),
            "等待下一轮采集"
        );
        tokio::time::sleep(wait).await;

        match fetch_activity(&client, &url, cursor, ACTIVITY_LIMIT).await {
            Ok(page) => {
                warned = false;
                if !page.items.is_empty() {
                    tracing::info!(
                        connection = %conn.name,
                        count = page.items.len(),
                        cursor = ?cursor,
                        new_cursor = ?page.cursor,
                        "收到活动"
                    );
                }
                for row in page.items {
                    let art = row.into_artifact();
                    tracing::debug!(
                        connection = %conn.name,
                        artifact = %art.id,
                        action = %art.action,
                        at = %art.at,
                        "收到产物"
                    );
                    status.push_artifact(&conn.name, art);
                }
                if let Some(c) = page.cursor {
                    cursor = Some(c);
                }
            }
            Err(e) => {
                // ⚠️ 采集失败**不该**打扰用户：事件照收、命令照跑，只是产物卡片暂时空着。
                //    所以第一次 warn、之后降级成 debug（和上面起步那段同样的理由）。
                if !warned {
                    warned = true;
                    tracing::warn!(
                        connection = %conn.name,
                        error = %format!("{e:#}"),
                        "活动流拉取失败，产物卡片会自动重试"
                    );
                } else {
                    tracing::debug!(connection = %conn.name, error = %format!("{e:#}"), "活动流拉取失败");
                }
            }
        }
    }
}

/// 拉一页活动（增量）。`since` 为 `None` = 后端给「最近 `limit` 条」。
async fn fetch_activity(
    client: &Client,
    url: &str,
    since: Option<Uuid>,
    limit: u64,
) -> Result<ActivityPage> {
    let mut req = client.get(url).query(&[("limit", limit.to_string())]);
    if let Some(c) = since {
        req = req.query(&[("since_id", c.to_string())]);
    }
    let resp = req.send().await.context("请求活动流失败")?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        bail!("活动流返回 {}：{}", status, body.trim());
    }
    let env: Envelope<ActivityPage> = resp.json().await.context("解析活动流响应失败")?;
    Ok(env.data)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acp_ask(title: &str, options: Vec<crate::acp::PermissionOption>) -> crate::acp::PermissionAsk {
        crate::acp::PermissionAsk {
            request_id: 1,
            title: title.to_owned(),
            detail: String::new(),
            options,
        }
    }

    fn acp_option(id: &str, kind: &str) -> crate::acp::PermissionOption {
        crate::acp::PermissionOption {
            id: id.to_owned(),
            label: id.to_owned(),
            kind: kind.to_owned(),
        }
    }

    /// 用户点了「允许本会话」⇒ 同名工具的后续请求直接回包；一次性选项不得被记住。
    #[test]
    fn acp_session_approval_remembers_only_always_and_only_same_tool() {
        let bash = || {
            acp_ask(
                "Bash",
                vec![
                    acp_option("approve_once", "allow_once"),
                    acp_option("approve_always", "allow_always"),
                    acp_option("reject", "reject_once"),
                ],
            )
        };
        let mut remembered = AcpSessionApprovals::default();

        remembered.remember(&bash(), "approve_once");
        assert_eq!(remembered.remembered(&bash()), None, "一次性授权不能被记住");

        remembered.remember(&bash(), "approve_always");
        assert_eq!(
            remembered.remembered(&bash()),
            Some("approve_always"),
            "同名工具应按记忆自动回包"
        );
        assert_eq!(
            remembered.remembered(&acp_ask("Edit", bash().options)),
            None,
            "别的工具要重新问"
        );
        // 选项变了（该 id 不再可选）就不能拿旧记忆回包，否则 agent 会判非法 optionId。
        let changed = acp_ask("Bash", vec![acp_option("approve_once", "allow_once")]);
        assert_eq!(remembered.remembered(&changed), None);
    }

    /// 「始终拒绝」也一样记住，别让用户在同一个工具上反复点拒绝。
    #[test]
    fn acp_session_approval_remembers_reject_always() {
        let ask = acp_ask(
            "Bash",
            vec![
                acp_option("reject_always", "reject_always"),
                acp_option("approve_once", "allow_once"),
            ],
        );
        let mut remembered = AcpSessionApprovals::default();
        remembered.remember(&ask, "reject_always");
        assert_eq!(remembered.remembered(&ask), Some("reject_always"));
    }

    /// 没有任何新行 ⇒ 静默看门狗到点返回（不会误判还在慢慢吐字的轮次）。
    #[tokio::test]
    async fn acp_silence_watchdog_fires_when_nothing_happens() {
        let s = Status::new(&[]);
        s.push_live_line("r", crate::stream::LiveLine::new(crate::stream::KIND_TEXT, "hi"));
        tokio::time::timeout(
            Duration::from_secs(1),
            acp_silent_for(&s, "r", Duration::from_millis(60), Duration::from_millis(10)),
        )
        .await
        .expect("静默到点必须返回");
    }

    /// 增量版本号一直在涨（逐字续写也算）⇒ 看门狗必须一直重置，直到停了才到点。
    #[tokio::test]
    async fn acp_silence_watchdog_resets_on_appends() {
        let s = Arc::new(Status::new(&[]));
        let watcher = {
            let s = s.clone();
            tokio::spawn(async move {
                acp_silent_for(
                    &s,
                    "r",
                    Duration::from_millis(70),
                    Duration::from_millis(10),
                )
                .await
            })
        };
        for _ in 0..10 {
            tokio::time::sleep(Duration::from_millis(25)).await;
            s.push_live("r", crate::stream::Step::Append("字".to_owned()));
        }
        assert!(!watcher.is_finished(), "一直在续字就不该判静默挂死");
        tokio::time::timeout(Duration::from_secs(1), watcher)
            .await
            .expect("停止输出后看门狗应当到点")
            .unwrap();
    }

    /// 审批卡挂着 = 人在想，不是 agent 死了 ⇒ 看门狗要让位，不能把人的思考判成失败。
    #[tokio::test]
    async fn acp_silence_watchdog_waits_for_human_on_approval_card() {
        let s = Arc::new(Status::new(&[]));
        let (id, _reply) = s.request_acp_permission(
            "r",
            "Bash",
            vec![crate::assistant::approval::AskOption::new("允许".to_owned(), "".to_owned())],
        );
        let watcher = {
            let s = s.clone();
            tokio::spawn(async move {
                acp_silent_for(
                    &s,
                    "r",
                    Duration::from_millis(60),
                    Duration::from_millis(10),
                )
                .await
            })
        };
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(!watcher.is_finished(), "审批卡在等人时不该判静默");
        s.resolve_approval(&id, true, false);
        tokio::time::timeout(Duration::from_secs(1), watcher)
            .await
            .expect("卡答完后仍静默就该到点")
            .unwrap();
    }

    fn sample() -> Event {
        Event {
            id: Uuid::parse_str("0199c8f0-0000-7000-8000-000000000000").unwrap(),
            kind: "assigned".to_owned(),
            event_type: Some("task.assigned".to_owned()),
            recipient_role: Some("assignee".to_owned()),
            wiki_id: None,
            project_key: Some("PROJ".to_owned()),
            task_key: Some("PROJ-12".to_owned()),
            actor_name: "小明".to_owned(),
            summary: "小明 将 PROJ-12「修个 bug」分配给你".to_owned(),
        }
    }

    /// 收尾落账：**起跑前**压过一次的那笔用量也要并进这一轮，不能只留摘要、把账丢掉。
    #[test]
    fn done_adds_pre_run_compaction_tokens() {
        let seed = RunSeed {
            id: "r1".to_owned(),
            at: "2026-11-15T10:00:00+08:00".to_owned(),
            thread_id: "t1".to_owned(),
            builtin: true,
            model: Some("deepseek-chat".to_owned()),
            folded: Some(crate::assistant::compaction::Folded {
                turns: 3,
                summary: "主线摘要".to_owned(),
                usage: crate::assistant::TokenCounts {
                    input: 100,
                    output: 20,
                    cached: 40,
                },
            }),
            ..RunSeed::default()
        };
        let rec = seed.done(RunDone {
            state: OK,
            ok: true,
            detail: "正常结束".to_owned(),
            snapshot_end: None,
            cli_session_id: None,
            input_tokens: 10,
            output_tokens: 5,
            cached_input_tokens: 3,
            peak_input_tokens: 7,
            compressed: None,
        });
        assert_eq!(rec.input_tokens, Some(110), "压缩那次的输入要并进来");
        assert_eq!(rec.output_tokens, Some(25), "压缩那次的输出要并进来");
        assert_eq!(rec.cached_input_tokens, Some(43), "缓存命中也要并进来");
        assert_eq!(rec.peak_input_tokens, Some(7), "峰值不跟着压缩涨");
        assert_eq!(
            rec.model.as_deref(),
            Some("deepseek-chat"),
            "这一轮用的模型要落进记录（界面底部那行要显示它）"
        );
    }

    /// 内置客户端（Projecty Agent）走 `command_for_with` 必须报「不该走外部命令」——
    /// 这是防御：正常路径在 `dispatch` / `run_proactive` 里已经分流去 `spawn_run_builtin`，
    /// 真走到这里说明哪条路径漏了判断。
    #[test]
    fn builtin_client_never_goes_through_command_for_with() {
        let e = command_for_with("assistant", &sample(), "", None, None, true).unwrap_err();
        assert!(format!("{e:#}").contains("内置 agent"), "{e:#}");
    }

    /// 提示音总开关写进播放闸：`main::load_config` 是唯一写入点，
    /// 存的就是配置里的值（事实源在 TOML，这里只是运行期副本）。
    #[test]
    fn notify_sound_switch_reaches_the_play_gate() {
        let before = NOTIFY_SOUND.load(Ordering::Relaxed);
        set_notify_sound(false);
        assert!(!NOTIFY_SOUND.load(Ordering::Relaxed), "关了就得哑");
        set_notify_sound(true);
        assert!(NOTIFY_SOUND.load(Ordering::Relaxed), "开了就得能响");
        set_notify_sound(before);
    }

    // ── 工作目录（「让 agent 在某个目录里干活」）──────────────────────────

    /// ACP 路要带上目录（会话自己的目录），没给就 None。
    #[test]
    fn acp_launch_carries_the_dir() {
        let dir = Some(std::path::PathBuf::from("/tmp"));
        match command_for_with("codex", &sample(), "", dir.clone(), None, true) {
            Ok(Launch::Acp { cwd, .. }) => assert_eq!(cwd, dir, "ACP 要带 cwd"),
            Err(e) => assert!(
                format!("{e:#}").contains("找不到") || format!("{e:#}").contains("没有 ACP"),
                "{e:#}"
            ),
        }
        // 没给目录 ⇒ cwd 是 None（跟运行器自己的目录）
        match command_for_with("codex", &sample(), "", None, None, true) {
            Ok(Launch::Acp { cwd, .. }) => assert_eq!(cwd, None, "没给目录 ⇒ 跟运行器自己的"),
            Err(e) => assert!(
                format!("{e:#}").contains("找不到") || format!("{e:#}").contains("没有 ACP"),
                "{e:#}"
            ),
        }
    }

    /// 工作目录不存在 ⇒ 必须给一句准话。
    ///
    /// ⚠️ 不拦的话，`Command::spawn` 报的是 `No such file or directory (os error 2)` ——
    ///    跟「可执行文件不存在」**一模一样**（std 对 `current_dir` 不存在就是这个错），
    ///    用户会去重装 CLI，而真正该做的是换个目录。
    #[test]
    fn missing_workdir_says_so_instead_of_os_error_2() {
        let dir = std::path::PathBuf::from("/nope/definitely/not/here-projecty");
        let e = command_for_with("codex", &sample(), "", Some(dir), None, true).unwrap_err();
        let msg = format!("{e:#}");
        assert!(msg.contains("工作目录不存在"), "{msg}");
        assert!(!msg.contains("os error"), "别把 os error 甩给用户：{msg}");
    }

    /// ACP 每轮新 session，历史得由我们拼进 prompt；只带用户原话 + 正文，跳过撤回轮。
    #[test]
    fn acp_context_carries_prior_turns_in_order() {
        let recs: Vec<crate::status::RunRecord> = serde_json::from_value(serde_json::json!([
            {
                "id": "r1", "at": "2026-11-20T10:00:00+08:00",
                "finished_at": "2026-11-20T10:00:05+08:00", "status": "ok",
                "event_type": MANUAL_EVENT, "program": "opencode", "ok": true,
                "detail": "正常结束", "thread_id": "t-acp",
                "prompt": "第一句", "reply": "第一答"
            },
            {
                "id": "r2", "at": "2026-11-20T10:01:00+08:00",
                "finished_at": "2026-11-20T10:01:05+08:00", "status": "ok",
                "event_type": MANUAL_EVENT, "program": "opencode", "ok": true,
                "detail": "正常结束", "thread_id": "t-acp",
                "prompt": "第二句", "reply": "第二答"
            },
            {
                "id": "r3", "at": "2026-11-20T10:02:00+08:00",
                "finished_at": "2026-11-20T10:02:05+08:00", "status": "ok",
                "event_type": MANUAL_EVENT, "program": "opencode", "ok": true,
                "detail": "正常结束", "thread_id": "t-acp",
                "prompt": "撤回的", "reply": "不该出现", "revoked": true
            }
        ]))
        .expect("测试记录必须能反序列化");
        let ctx = acp_thread_context(&recs);
        assert!(ctx.find("第一句").unwrap() < ctx.find("第二句").unwrap(), "{ctx}");
        assert!(ctx.contains("助手：第一答"), "{ctx}");
        assert!(!ctx.contains("撤回的"), "{ctx}");
    }

    /// 内置指令：拿事件的 summary 开头，并告诉 agent 先去看任务详情。
    #[test]
    fn builtin_prompt_points_at_the_task() {
        let p = builtin_prompt(&sample());
        assert!(p.starts_with("小明 将 PROJ-12"), "{p}");
        assert!(p.contains("get_task"), "要告诉 agent 先去看任务详情：{p}");
        assert!(p.contains("PROJ-12"), "{p}");
    }

    /// 没有任务键时逐级回退：文档 → 项目。
    #[test]
    fn builtin_prompt_falls_back_to_wiki_then_project() {
        let mut e = sample();
        e.task_key = None;
        e.wiki_id = Some(Uuid::now_v7());
        let p = builtin_prompt(&e);
        assert!(p.contains("先读文档"), "{p}");
        assert!(!p.contains("get_task"), "没任务键就不该提 get_task：{p}");

        let mut e2 = sample();
        e2.task_key = None;
        e2.wiki_id = None;
        let p2 = builtin_prompt(&e2);
        assert!(p2.contains("先看项目 PROJ"), "{p2}");
    }

    /// 续跑时「这一轮要处理什么」不能丢 —— 无人值守每轮讲的都是事件本身。
    ///
    /// 2026-10-23 的真 bug：非空上文分支只放裸 `prompt`，而无人值守的 `prompt` 是空串
    /// （事件本身就是指令）⇒ 模型只看到「接着上文的对话」，完全不知道刚发生了什么。
    #[test]
    fn model_prompt_keeps_the_event_even_when_there_is_context() {
        let e = sample();
        // 有上文 + 事件自动执行（prompt 空）：事件提示必须在
        let p = model_prompt_with("（前几轮）", &e, "");
        assert!(p.starts_with("（前几轮）"), "{p}");
        assert!(p.contains("小明 将 PROJ-12"), "事件摘要丢了：{p}");
        assert!(p.contains("get_task"), "该带的动作提示丢了：{p}");
        assert!(!p.contains("补充指令："), "没有指令就不该出现那四个字：{p}");

        // 有上文 + 定时任务（prompt = 用户写的指令）：两样都在
        let q = model_prompt_with("（前几轮）", &e, "只看 src/ 下的改动");
        assert!(q.contains("小明 将 PROJ-12"), "事件摘要丢了：{q}");
        assert!(q.contains("补充指令：只看 src/ 下的改动"), "{q}");

        // 没上文 ⇒ 就是 `builtin_prompt_with` 本身（一个字不多）
        assert_eq!(model_prompt_with("", &e, ""), builtin_prompt_with(&e, ""));
    }

    /// ACP 首轮拼 prompt 不能把用户原话当「补充指令」再拼一遍（2026-11-21 kimi）。
    /// 手动发起时 `ev.summary` 已经是原话，第三参必须用 `extra`（此时为空串）。
    #[test]
    fn acp_first_turn_does_not_repeat_the_users_own_words_as_extra() {
        let mut e = sample();
        e.summary = "hi".to_owned(); // 手动发起：summary 就是用户原话
        // 这正是 spawn_run 里 `extra = if manual { "" } else { prompt }` 手动那支
        let extra = "";
        let p = model_prompt_with("（前几轮）", &e, extra);
        assert!(!p.contains("补充指令"), "不该把原话再当补充指令拼一遍：{p}");
        assert_eq!(p.matches("hi").count(), 1, "用户原话只该出现一次：{p}");

        // 对照：无人值守（定时任务）只喂正文（prompt），不带标题也不加「补充指令：」前缀
        let mut sched = sample();
        sched.event_type = Some(SCHEDULE_EVENT.to_owned());
        sched.summary = "每 30 分钟汇报 X".to_owned();
        let q = model_prompt_with("", &sched, "只看 src/");
        assert!(q.ends_with("只看 src/"), "正文要在末尾：{q}");
        assert!(q.contains(SCHEDULE_TASK_PREAMBLE), "定时任务要钉调度上下文：{q}");
        assert!(!q.contains("每 30 分钟"), "任务标题不该进提示词：{q}");
    }

    /// 定时任务这一轮：正文前钉「调度已设好、别再造一套」，不拼任务标题，也不出现「补充指令：」。
    ///
    /// 2026-10-28 用户报：定时任务会话里模型每轮都回「这条定时任务我依然建不了，
    /// 你手动加一条」。根因是标题被当成主诉求喂了进去 ——「每 30 分钟汇报 X」正好
    /// 命中 PREAMBLE 那句「每隔 N 分钟 = 他要一条定时任务」，而这一轮又没给
    /// `schedule_create`（无人值守不注册），它只能报「建不了」。
    /// 2026-11-22 用户报 Cursor 把用户 prompt 里的「建个定时任务」当真，建了 sleep 24h
    /// 常驻 shell 再 watch 它 ⇒ prompt 挂死。所以现在主动说清楚，不让 agent 自己解读。
    #[test]
    fn schedule_run_feeds_only_the_task_body() {
        let mut e = sample();
        e.event_type = Some(SCHEDULE_EVENT.to_owned());
        e.summary = "每 30 分钟汇报 MOYU 项目进度".to_owned();
        let body = "做一次只读进度巡检，然后给群里发一份简报。";
        let expected = format!("{SCHEDULE_TASK_PREAMBLE}\n\n{body}");

        let p = builtin_prompt_with(&e, body);
        assert_eq!(p, expected, "调度上下文 + 正文");
        assert!(!p.contains("每 30 分钟"), "标题不该进提示词：{p}");
        assert!(!p.contains("补充指令："), "没有「谁补充了一句」这回事：{p}");

        // 续跑：上文是它自己前几次执行，不是跟谁的对话；调度上下文照样要钉
        let q = model_prompt_with("（前几次执行）", &e, body);
        assert!(q.starts_with("（前几次执行）"), "{q}");
        assert!(q.ends_with(&format!("这次要做的事：\n{expected}")), "{q}");
        assert!(!q.contains("现在轮到我说"), "别用对话口吻：{q}");

        // 空 prompt 是异常路径（建任务时校验过非空）：回落标题，别喂一句空的
        assert_eq!(
            builtin_prompt_with(&e, ""),
            format!("{SCHEDULE_TASK_PREAMBLE}\n\n{}", e.summary)
        );
    }

    /// 没人在用 ⇒ 立刻放行。防的是查询写错在这儿死等 5 分钟（无人值守整轮卡住）。
    #[tokio::test]
    async fn wait_thread_idle_lets_an_unused_thread_through() {
        let s = Status::new(&["c1".to_owned()]);
        let ok = wait_thread_idle_with(
            &s,
            "c1",
            "t1",
            Duration::from_millis(50),
            Duration::from_millis(5),
        )
        .await;
        assert!(ok, "没人占的会话不该等");
    }

    /// 认不出的失败也要带上 stderr 第一行有内容的那句 —— 只写「退出码 1」等于什么都没说。
    ///
    /// ⚠️ 按字符截：stderr 里常有中文，按字节切会 panic 在 UTF-8 中间那个字节上。
    #[test]
    fn first_line_skips_blanks_and_cuts_by_char() {
        let stderr = "\n  \nActionRequiredError: You've hit your usage limit.\n第二行不要";
        assert_eq!(
            first_line(stderr, 120).as_deref(),
            Some("ActionRequiredError: You've hit your usage limit.")
        );
        // 全是空白 ⇒ 没有可用的一行
        assert!(first_line("\n \n\t\n", 120).is_none());
        assert!(first_line("", 120).is_none());
        // 截断按字符数：5 个汉字截到 3 个字 + 省略号
        assert_eq!(first_line("一二三四五", 3).as_deref(), Some("一二三…"));
        // 正好等于上限时不补省略号
        assert_eq!(first_line("一二三", 3).as_deref(), Some("一二三"));
    }

    /// ACP 零输出：没 stderr 时只留纯事实；有 stderr 时把 agent 自己打的原因带出来；
    /// 两种情况状态都必须是 failed（界面红条 / run 状态 / 提示音三处一致）。
    #[test]
    fn acp_silent_finish_reports_stderr_and_failed() {
        let (fact, state) = acp_silent_finish("");
        assert_eq!(fact, "本轮结束，但没有返回任何内容。");
        assert_eq!(state, FAILED, "零输出不能报 ok");

        let (fact, state) = acp_silent_finish("\n  provider.api_error: 模型配置错误\n第二行不要");
        assert!(fact.starts_with("本轮结束，但没有返回任何内容。"), "{fact}");
        assert!(fact.contains("provider.api_error: 模型配置错误"), "{fact}");
        assert!(!fact.contains("第二行不要"), "{fact}");
        assert_eq!(state, FAILED);
    }

    /// 用所选客户端内置的 program + args，并把拼好的指令塞进 `{prompt}`。
    ///
    /// ACP-only：选中 codex 后，要么走 `Launch::Acp`（client 字段是 codex、prompt 带任务上下文），
    /// 要么因为本机没装而报「找不到」。
    #[test]
    fn acp_launch_uses_the_selected_client() {
        match command_for_with("codex", &sample(), "", None, None, true) {
            Ok(Launch::Acp { client, prompt, .. }) => {
                assert_eq!(client, "codex", "选哪家就记哪家");
                assert!(prompt.contains("get_task"), "任务上下文要进 prompt：{prompt}");
            }
            Err(e) => assert!(
                format!("{e:#}").contains("找不到"),
                "只允许「找不到命令」这一种失败：{e:#}"
            ),
        }
    }

    /// 定时任务复用原生会话时 `spawn_run` 不重拼 prompt（880 行只在首轮拼）——
    /// 续接轮的 prompt 来自 `command_for_with`，所以那里就必须已经钉好调度上下文。
    #[test]
    fn acp_schedule_launch_carries_the_no_new_schedule_context() {
        let mut e = sample();
        e.event_type = Some(SCHEDULE_EVENT.to_owned());
        e.summary = "每 30 分钟汇报 X".to_owned();
        match command_for_with("codex", &e, "拉一次 HN 清单", None, None, false) {
            Ok(Launch::Acp { prompt, .. }) => {
                assert!(
                    prompt.contains(SCHEDULE_TASK_PREAMBLE),
                    "续接轮也要有调度上下文：{prompt}"
                );
                assert!(prompt.contains("拉一次 HN 清单"), "{prompt}");
                assert!(!prompt.contains("每 30 分钟"), "任务标题不该进 prompt：{prompt}");
            }
            Err(err) => assert!(
                format!("{err:#}").contains("找不到"),
                "只允许「找不到命令」这一种失败：{err:#}"
            ),
        }
    }

    /// ACP-only 路由（纯函数，不依赖本机装了什么）：有 ACP 入口且程序在 ⇒ ACP，
    /// 否则 NoCommand —— 绝不静默降级到 PTY / 管道（那样Projecty侧没有结构化会话记录）。
    #[test]
    fn route_is_acp_only() {
        // 有 ACP + 程序在 ⇒ ACP
        assert_eq!(route(true, true), Route::Acp);
        // 有 ACP 模板但程序没装 ⇒ 报准话，不降级
        assert_eq!(route(true, false), Route::NoCommand);
        // 这家压根没 ACP ⇒ 报准话
        assert_eq!(route(false, false), Route::NoCommand);
        assert_eq!(route(false, true), Route::NoCommand);
    }

    /// ACP-only：有 ACP 入口的客户端只可能走 Acp 或报「找不到命令」；
    /// 没有 ACP 入口的（claude-code / workbuddy-cli 等）一律报「没有 ACP 入口」，
    /// 绝不静默退回 PTY / 管道。
    #[test]
    fn clients_without_acp_are_rejected_instead_of_dropping_to_a_terminal() {
        for id in ["claude-code", "workbuddy-cli", "trae"] {
            let e = command_for_with(id, &sample(), "", None, None, true).unwrap_err();
            assert!(
                format!("{e:#}").contains("没有 ACP 入口"),
                "{id} 该报「没有 ACP 入口」：{e:#}"
            );
        }
        // 有 ACP 入口的：装了走 Acp，没装报「找不到」，两种都不是错。
        for id in ["codex", "cursor", "opencode", "kimi-code", "qoder"] {
            match command_for_with(id, &sample(), "", None, None, true) {
                Ok(Launch::Acp { .. }) => {}
                Err(e) => assert!(
                    format!("{e:#}").contains("找不到"),
                    "{id} 只允许「找不到命令」这一种失败：{e:#}"
                ),
            }
        }
    }

    /// 没有 ACP 入口的 GUI 客户端 ⇒ 明确报错，别静默不干活。
    #[test]
    fn gui_client_is_an_error() {
        let e = command_for_with("trae", &sample(), "", None, None, true).unwrap_err();
        assert!(format!("{e:#}").contains("没有 ACP 入口"), "{e:#}");
    }

    #[test]
    fn seen_dedups_then_evicts_oldest() {
        let mut s = Seen::new();
        let a = Uuid::now_v7();
        assert!(s.insert(a), "第一次应视为新事件");
        assert!(!s.insert(a), "重复投递应被跳过");

        // 塞满到超过上限，最老的 a 被淘汰 ⇒ 又能当「新事件」插入。
        for _ in 0..SEEN_CAP {
            let _ = s.insert(Uuid::now_v7());
        }
        assert!(s.insert(a), "被淘汰后应可重新插入");
        assert!(s.order.len() <= SEEN_CAP);
    }

    /// 流程图起点要从事件里带出「谁、哪条任务、什么事」。
    #[test]
    fn trigger_of_carries_the_event_into_the_flow_start() {
        let t = trigger_of(&sample());
        assert_eq!(t.event_type, "task.assigned");
        assert_eq!(t.task_key.as_deref(), Some("PROJ-12"));
        assert_eq!(t.project_key.as_deref(), Some("PROJ"));
        assert_eq!(t.actor_name, "小明");
        assert!(t.summary.contains("PROJ-12"));
        assert_eq!(t.wiki_id, None, "任务类事件没有文档 id");
    }

    /// 后端的活动行 → 界面卡片。字段映射错位的话界面会把别人的活显示成自己的。
    #[test]
    fn activity_row_becomes_an_artifact() {
        let line = r#"{
            "id": "01a13398-c7b8-7b20-9d32-e6dd19929273",
            "module": "task", "action": "update", "target_type": "task",
            "summary": "更新任务 ALT3-3",
            "human_summary": "Agent 更新了任务 ALT3-3",
            "task_key": "ALT3-3", "task_title": "子任务 #2",
            "project_name": "Agent全链路测试",
            "from_status_name": "待办", "to_status_name": "进行中",
            "request_source": "mcp",
            "diff_display": [{"label": "标题", "value": "子任务 #2"}],
            "created_at": "2026-10-13T04:00:10Z"
        }"#;
        let row: ActivityRow = serde_json::from_str(line).unwrap();
        let a = row.into_artifact();
        assert_eq!(a.id, "01a13398-c7b8-7b20-9d32-e6dd19929273");
        assert_eq!(a.action, "task.update", "module + action 要拼起来");
        assert_eq!(a.target_type, "task");
        assert_eq!(a.label, "ALT3-3 子任务 #2", "标题是「短键 + 标题」");
        assert_eq!(a.from_status_name.as_deref(), Some("待办"));
        assert_eq!(a.to_status_name.as_deref(), Some("进行中"));
        assert!(a.at.starts_with("2026-10-13T04:00:10"), "{}", a.at);
        // 没点名的字段要原样留在 detail 里 —— 详情弹窗就靠它
        assert_eq!(a.detail["request_source"], "mcp");
        assert_eq!(a.detail["diff_display"][0]["label"], "标题");
        assert!(
            a.detail.get("human_summary").is_none(),
            "点过名的字段不该重复进 detail"
        );
    }

    /// 没有任务（比如建文档）时退回实体类型；没有 human_summary 就退回 summary。
    #[test]
    fn activity_row_falls_back_when_fields_are_missing() {
        let line = r#"{
            "id": "01a13398-0000-7000-8000-000000000000",
            "module": "wiki", "action": "create", "target_type": "wiki",
            "summary": "创建文档《部署手册》",
            "created_at": "2026-10-13T04:00:11Z"
        }"#;
        let a = serde_json::from_str::<ActivityRow>(line)
            .unwrap()
            .into_artifact();
        assert_eq!(a.label, "wiki", "没有任务/项目名就退回实体类型");
        assert_eq!(
            a.human_summary, "创建文档《部署手册》",
            "没有人话摘要就用 summary"
        );
        assert_eq!(a.from_status_name, None);
    }

    // ── 新会话第一轮失败 ⇒ 左栏不留会话（`discard_failed_first_turn`）──

    /// 测试用收尾：这类失败一轮**一个字都没输出** ⇒ 没有原始输出文件可落。
    fn finish_no_output(status: &Status, conn: &str, rec: crate::status::RunRecord) {
        status.finish_run(
            conn,
            rec,
            crate::history::RunOutput {
                stdout: None,
                stderr: None,
            },
        );
    }

    fn failed_record(id: &str, thread_id: &str) -> crate::status::RunRecord {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "at": "2026-10-24T10:00:00+08:00",
            "finished_at": "2026-10-24T10:00:01+08:00",
            "status": FAILED,
            "event_type": MANUAL_EVENT,
            "program": "codebuddy",
            "ok": false,
            "detail": "退出码 1",
            "thread_id": thread_id,
        }))
        .expect("测试记录必须能反序列化")
    }

    /// 第一轮就失败、一个字都没说出来 ⇒ 只收会话元信息；**运行记录留着**（界面还得解释原因）。
    #[test]
    fn silent_failed_first_turn_drops_the_thread_but_keeps_the_run() {
        let conn = format!("runner-discard-a-{}", std::process::id());
        let status = Status::new(&[]);
        finish_no_output(&status, &conn, failed_record("r-a", "t-a"));
        crate::threads::ensure(&conn, "t-a", None, "你好", Some("codebuddy")).expect("建会话");

        discard_failed_first_turn(&conn, "t-a", &status, "r-a", "");

        assert!(
            crate::threads::find(&conn, "t-a").is_none(),
            "第一轮没跑起来的会话不该留在左栏"
        );
        assert!(
            crate::history::find(&conn, "r-a").unwrap().is_some(),
            "失败那一轮的记录要留着 —— 用户还得知道为什么失败"
        );
        let _ = crate::history::remove(&conn, "r-a");
    }

    /// 预检失败（命令找不到 / 配置缺一件）**绝不删会话**（2026-11-21 用户截图后铁律）。
    /// 这条之前漏改：预检失败走 `record_precheck_failed`，它当年会调 `discard_failed_first_turn`
    /// 把首轮会话撤掉 ⇒ 前端 `waitForRun` 查不到这一轮，弹「这一轮执行没有出现在列表里」的
    /// 居中框，错误没有就地落点。修后错误留在会话红条上，会话本身也在。
    #[test]
    fn precheck_failure_keeps_the_thread_and_the_error() {
        let conn = format!("runner-precheck-a-{}", std::process::id());
        let status = Status::new(&[]);
        crate::threads::ensure(&conn, "t-p", None, "你好", Some("codex")).expect("建会话");
        let seed = RunSeed {
            id: "r-p".to_owned(),
            at: crate::status::now(),
            event_type: MANUAL_EVENT.to_owned(),
            thread_id: "t-p".to_owned(),
            program: "codex".to_owned(),
            ..RunSeed::default()
        };
        // 即便传 `true`（旧签名里=人在工作台发起的首轮），也不许删会话。
        record_precheck_failed(&conn, &status, &seed, "找不到 qodercn 命令".to_owned(), true);

        assert!(
            crate::threads::find(&conn, "t-p").is_some(),
            "预检失败也要把会话留在左栏 —— 错误就地红条是唯一落点"
        );
        let hit = crate::history::find(&conn, "r-p").unwrap().expect("失败记录要落盘");
        assert_eq!(hit.state(), FAILED, "记录是失败态");
        assert!(
            hit.detail.contains("qodercn"),
            "失败原因写在 detail 里就地显示"
        );
        let _ = crate::threads::remove(&conn, "t-p");
        let _ = crate::history::remove(&conn, "r-p");
    }

    /// 已经聊过（`turns > 1`）⇒ 失败也留着：那是用户有意接着聊的会话。
    #[test]
    fn failure_after_the_first_turn_keeps_the_thread() {
        let conn = format!("runner-discard-b-{}", std::process::id());
        let status = Status::new(&[]);
        crate::threads::ensure(&conn, "t-b", None, "你好", Some("codebuddy")).expect("建会话");
        crate::threads::ensure(&conn, "t-b", None, "再试一次", Some("codebuddy")).expect("第二轮");
        finish_no_output(&status, &conn, failed_record("r-b", "t-b"));

        discard_failed_first_turn(&conn, "t-b", &status, "r-b", "");

        assert!(
            crate::threads::find(&conn, "t-b").is_some(),
            "第二轮的失败不该把整条会话收掉"
        );
        let _ = crate::threads::remove(&conn, "t-b");
        let _ = crate::history::remove(&conn, "r-b");
    }

    /// 第一轮失败前已经说过话（有正文行）⇒ 也留着 —— 删了等于吞掉用户已经看到的内容。
    #[test]
    fn failed_first_turn_that_already_spoke_keeps_the_thread() {
        let conn = format!("runner-discard-c-{}", std::process::id());
        let status = Status::new(&[]);
        finish_no_output(&status, &conn, failed_record("r-c", "t-c"));
        crate::threads::ensure(&conn, "t-c", None, "你好", Some("codebuddy")).expect("建会话");
        status.push_live_line(
            "r-c",
            crate::stream::LiveLine::new(crate::stream::KIND_TEXT, "我先看一下代码"),
        );

        discard_failed_first_turn(&conn, "t-c", &status, "r-c", "");

        assert!(
            crate::threads::find(&conn, "t-c").is_some(),
            "已经说出来的话不能因为后来失败就被抹掉"
        );
        let _ = crate::threads::remove(&conn, "t-c");
        let _ = crate::history::remove(&conn, "r-c");
    }

    // ── 一轮跑完 ⇒ 左栏那颗橙点（`Thread::unread`，2026-11-06 用户）──

    /// 盖标点只有 `Status::finish_run` 一个出口，**成功和被停都盖**（判据只有一条：
    /// 结束了而人没打开看过）；清标点只有 `mark_read`，而且不许动排序键。
    #[test]
    fn finishing_a_run_marks_the_thread_unread_until_it_is_opened() {
        let conn = format!("runner-unread-{}", std::process::id());
        let status = Status::new(&[]);
        crate::threads::ensure(&conn, "t-u", None, "你好", Some("codebuddy")).expect("建会话");
        assert!(
            !crate::threads::find(&conn, "t-u").unwrap().unread,
            "刚发起一轮时还没有「跑完」这回事"
        );

        finish_no_output(&status, &conn, failed_record("r-u", "t-u"));
        assert!(
            crate::threads::find(&conn, "t-u").unwrap().unread,
            "跑完一轮就该盖上（这里用的就是失败那条记录：失败同样要提醒）"
        );

        let before = crate::threads::find(&conn, "t-u").unwrap();
        assert!(
            crate::threads::mark_read(&conn, "t-u").expect("清标"),
            "打开这条会话就该把点消掉"
        );
        let after = crate::threads::find(&conn, "t-u").unwrap();
        assert!(!after.unread);
        assert_eq!(
            after.updated_at, before.updated_at,
            "看一眼不许把会话顶到列表最上面"
        );
        assert!(
            !crate::threads::mark_read(&conn, "t-u").expect("再清一次"),
            "本来就没有标 ⇒ 不写第二趟盘"
        );

        // 被停止的一轮同样盖标（`finish_run` 是所有终态的出口，不在三条路各写一遍）。
        let mut stopped = failed_record("r-u2", "t-u");
        stopped.status = Some(STOPPED.to_owned());
        finish_no_output(&status, &conn, stopped);
        assert!(
            crate::threads::find(&conn, "t-u").unwrap().unread,
            "人叫停的那一轮也「有结果没看」"
        );

        let _ = crate::threads::remove(&conn, "t-u");
        let _ = crate::history::remove(&conn, "r-u");
        let _ = crate::history::remove(&conn, "r-u2");
    }

    /// 首轮失败、会话已经被 `discard_failed_first_turn` 收走 ⇒ 橙点**不许把它凭空建回来**
    /// （盖标点只认已存在的会话；否则「失败的新会话又回到左栏」这个老问题会复发）。
    #[test]
    fn the_unread_mark_never_resurrects_a_discarded_thread() {
        let conn = format!("runner-unread-gone-{}", std::process::id());
        let status = Status::new(&[]);
        finish_no_output(&status, &conn, failed_record("r-g", "t-g"));
        assert!(
            crate::threads::find(&conn, "t-g").is_none(),
            "没有这条会话就一个字都不写"
        );
        let _ = crate::history::remove(&conn, "r-g");
    }

    /// agent 推来的 error update 要被 sink 原样收下（收尾时原样显示，不是兜底）。
    #[test]
    fn acp_sink_collects_error_update_verbatim() {
        use crate::acp::UpdateEvent as E;
        use crate::acp::UpdateSink as _;
        let mut sink = AcpUpdateSink {
            status: std::sync::Arc::new(Status::new(&[])),
            run_id: "r-err".to_owned(),
            errors: Vec::new(),
            produced_output: false,
        };
        sink.on_update(E::Error {
            text: "model not found: foo".to_owned(),
        });
        assert_eq!(sink.errors, vec!["model not found: foo"]);
        assert!(!sink.produced_output, "错误原文不是正文，不算本轮说过话");
    }

    /// 零输出判据：只有非空的正文/思考/工具/notice 才算「本轮有输出」，
    /// Meta（usage/session_info 控制帧）和空 chunk 不算 —— 免得 codex 那种
    /// 只推控制帧的轮次被误判成「说过话」而漏掉空输出提示。
    #[test]
    fn acp_sink_produced_output_tracks_real_content_only() {
        use crate::acp::UpdateEvent as E;
        use crate::acp::UpdateSink as _;
        let mut sink = AcpUpdateSink {
            status: std::sync::Arc::new(Status::new(&[])),
            run_id: "r-zero".to_owned(),
            errors: Vec::new(),
            produced_output: false,
        };
        sink.on_update(E::Meta(serde_json::json!({"type":"usage_update"})));
        sink.on_update(E::Chunk {
            id: None,
            kind: crate::stream::KIND_TEXT,
            text: "   ".to_owned(),
            append: false,
        });
        assert!(!sink.produced_output, "控制帧 + 空 chunk 仍算零输出");
        sink.on_update(E::Chunk {
            id: None,
            kind: crate::stream::KIND_TEXT,
            text: "你好".to_owned(),
            append: false,
        });
        assert!(sink.produced_output, "有非空正文就算说过话");
    }
}
