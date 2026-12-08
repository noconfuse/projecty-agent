//! IM 长连接的**运行状态**：机器人页轮询 `/api/im/status` 就靠它告诉用户
//! 「机器人现在连上没」。状态由长连接任务（`<平台>::ws` / `<平台>::bot`）写、
//! 界面接口读，跨任务共享所以包在 `Arc` 里传来传去。
//!
//! **多机器人**：一条 `[[feishu]]` / `[[wecom]]` / `[[dingtalk]]` = 一个机器人 = 一条
//! 长连接，状态按机器人键分键（2026-10-21 重构：原来全进程只有一条，一个快照就够）。
//!
//! 设计口径：**宁粗勿细** —— 用户只关心「连上没 / 为啥没连上」，重连第几次、
//! 退避多少秒这种内部细节进 tracing 日志，不进状态。
//!
//! 另外还挂着**执行记录**（`ImRun`）：每次 @ 派活记一条（摘要 / 播报那几条短链路
//! 2026-10-23 已删，只剩 `run` 一种）。内存环形缓冲（每机器人 [`RUNS_CAP`] 条）+
//! **jsonl 落盘**（跟对话历史同目录、同思路：一行一条、append、启动回填）—— 重启后
//! 记录还在，「执行记录」tab 才有「这个机器人一直干得怎么样」的观察价值。它是事件粒度
//! 的执行轨迹（一句话一条），跟对话 run 的会话粒度历史（`history.rs`，能点进去看详情）
//! 不是一回事，各管各的。

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::time::Instant;

/// 长连接当前处于哪个阶段。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ImConnState {
    /// 没启用 / 没配置 —— 机器人页显示「未开启」。
    #[default]
    Off,
    /// 正在连（含断线重连的等待间隙）。
    Connecting,
    /// 长连接在线，事件能推下来。
    Online,
    /// 最近一次连接尝试失败的原因（人话）。连上后会被 `Online` 盖掉。
    Error(String),
}

/// 一个机器人状态的一份快照 —— `/api/im/status` 按键（飞书 app_id / 企微 `wecom:bot_id`）
/// 把它序列化吐给前端。
#[derive(Debug, Clone, Default)]
pub struct ImSnapshot {
    pub state: ImConnState,
    /// 机器人叫什么（bot/v3/info 查到的 app_name），连上后才有。
    pub bot_name: Option<String>,
    /// 企微群下拉的数据源：收到过 @ 的群（最新在前）。企微没有飞书那种「拉群列表」
    /// REST，只能靠事件被动发现；内存态不落盘（重启清零，再 @ 一次就有）。
    pub seen_chats: VecDeque<String>,
}

/// 每个机器人留多少条执行记录在内存：够翻最近一阵的，又不至于把内存吃成无底洞。
const RUNS_CAP: usize = 50;
/// 「被动发现的群」留多少个：下拉兜底用，20 个够翻了。
const SEEN_CHATS_CAP: usize = 20;

/// 落盘文件的硬上限（行）：超出在**启动加载时**截掉最老的重写 —— 跟 history.rs
/// 每连接 2000 条一个思路。记录很轻（一行两百来字节），2000 行也就几百 KB。
const MAX_RUN_LINES: usize = 2000;

/// 执行记录文件：跟对话历史同目录（`projecty_dir()/history/`，测试下自动隔离到临时目录）。
fn runs_file() -> PathBuf {
    crate::projecty_dir().join("history").join("im-runs.jsonl")
}

/// 群名缓存落在哪：`(bot, chat_id) → 群名`。
///
/// ⚠️ **不写进 `config.toml`**：那是用户手写的配置，产品自动往里塞东西得先弹窗同意
///    （见 `MEMORY.md` 的铁律）；而这个纯粹是缓存 —— 丢了只是左栏回落成会话标题，
///    下次那个群有消息就补回来。
fn chats_file() -> PathBuf {
    crate::projecty_dir().join("im-chats.json")
}

/// 缓存 key。用 `\u{1}` 拼而不是冒号：企微的状态键本身就是 `wecom:<bot_id>`，
/// 用冒号拼会和别的 `(bot, chat_id)` 撞在一起。
pub fn chat_key(bot: &str, chat_id: &str) -> String {
    format!("{}\u{1}{}", bot.trim(), chat_id.trim())
}

/// 记一个群名（同一 `(bot, chat_id)` 后写的覆盖先写的）。
///
/// 写方：钉钉收到群消息（`conversationTitle`）、飞书拉群列表（`ChatInfo.name`）、
/// 设置面板里手填（企微只能走这条 —— 官方回调里根本没有群名）。
pub fn remember_chat_name(bot: &str, chat_id: &str, name: &str) {
    let name = name.trim();
    if name.is_empty() || bot.trim().is_empty() || chat_id.trim().is_empty() {
        return;
    }
    let _g = file_gate();
    let mut all = read_chat_names();
    let k = chat_key(bot, chat_id);
    // 没变就不写盘 —— 钉钉每条群消息都会走一次这条路
    if all.get(&k).map(String::as_str) == Some(name) {
        return;
    }
    all.insert(k, name.to_owned());
    let p = chats_file();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if let Ok(s) = serde_json::to_string_pretty(&all) {
        let _ = std::fs::write(&p, s);
    }
}

/// 全部群名（key 见 [`chat_key`]）。读方是 `ui::list_threads`（填 `im_items[].chat_name`）。
///
/// 读不出来就当没有 —— 左栏回落显示会话标题，不能因为这个文件坏了让整个列表 500。
pub fn chat_names() -> std::collections::HashMap<String, String> {
    let _g = file_gate();
    read_chat_names()
}

/// 调用方必须已经持有 [`FILE_LOCK`]。
fn read_chat_names() -> std::collections::HashMap<String, String> {
    std::fs::read_to_string(chats_file())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// jsonl 一行的线上格式：`bot` 在内存里是 map 的 key，落盘得平铺进行里。
/// `kind` 线上是裸字符串（`ImRun` 里是 `&'static str`，反序列化回不来）——
/// 读回来不校验，界面有兜底显示。
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct ImRunLine {
    bot: String,
    at_ms: i64,
    kind: String,
    detail: String,
    error: Option<String>,
    elapsed_ms: u64,
    // ── 2026-10-23 融合时间线新增：五个字段全可选（`default` 兼容旧行）──
    #[serde(default, skip_serializing_if = "Option::is_none")]
    chat_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    revoked: bool,
}

impl ImRunLine {
    fn of(bot: &str, r: &ImRun) -> Self {
        Self {
            bot: bot.to_owned(),
            at_ms: r.at_ms,
            kind: r.kind.to_owned(),
            detail: r.detail.clone(),
            error: r.error.clone(),
            elapsed_ms: r.elapsed_ms,
            chat_id: r.chat_id.clone(),
            rid: r.rid.clone(),
            run_id: r.run_id.clone(),
            thread_id: r.thread_id.clone(),
            revoked: r.revoked,
        }
    }

    fn into_parts(self) -> (String, ImRun) {
        (
            self.bot,
            ImRun {
                at_ms: self.at_ms,
                kind: match self.kind.as_str() {
                    "mention" => "mention",
                    "broadcast" => "broadcast",
                    "run" => "run",
                    // 认不出来的旧值/手改值归到 summary —— 显示层反正有兜底
                    _ => "summary",
                },
                detail: self.detail,
                error: self.error,
                elapsed_ms: self.elapsed_ms,
                chat_id: self.chat_id,
                rid: self.rid,
                run_id: self.run_id,
                thread_id: self.thread_id,
                revoked: self.revoked,
            },
        )
    }
}

/// 落盘写的进程内串行锁：多机器人并发 `record()` 时 O_APPEND 只保单次 write() 原子，
/// 而 `writeln!` 可能拆成多次写 —— 不串起来会写出两半拼接的烂行（读回时被当坏行跳过，
/// 记录就丢了）。截断重写同锁：跟 append 打起来会丢行。
static FILE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 拿写闸。**中毒也照用**（`unwrap_or_else(|e| e.into_inner())`）。
///
/// 跨线程 panic 把锁标成 poisoned，只说明「上一次持锁的线程炸了」，不说明文件坏了：
/// 这个闸是 `Mutex<()>`，一个字节状态都没有；文件本身的正确性靠「一次 write 写完一行」
/// 和读回时跳过坏行，跟闸有没有中毒无关。跟 `history::gate` / `sessions::gate` 同一个口径
/// （那两个的文件头也写着同一句），别在同一个文件里留两种态度
/// —— 2026-11-14 用户：「两套做法并存，出问题连查都难查」。
fn file_gate() -> std::sync::MutexGuard<'static, ()> {
    FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// append 一行。失败只 warn：落盘挂了不该把执行本身搞炸（跟 `status::record_run` 一个口径）。
fn append_line(path: &Path, line: &ImRunLine) {
    let Ok(text) = serde_json::to_string(line) else {
        return;
    };
    let _guard = file_gate();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    else {
        tracing::warn!(file = %path.display(), "执行记录文件打不开，这条只留在内存");
        return;
    };
    if let Err(e) = writeln!(f, "{text}") {
        tracing::warn!(file = %path.display(), error = %e, "执行记录落盘失败");
    }
}

/// 读全部行；坏行 warn 跳过（跟 history.rs 的 `for_each_record` 一个口径）。
/// 文件不存在 = 还没记过，不是错误。
fn read_lines(path: &Path) -> Vec<ImRunLine> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (i, line) in raw.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<ImRunLine>(line) {
            Ok(l) => out.push(l),
            Err(e) => {
                tracing::warn!(file = %path.display(), line = i + 1, error = %e, "执行记录行解析失败，跳过")
            }
        }
    }
    out
}

/// 超上限就留尾部 `max` 行重写文件。重写失败只 warn —— 下回启动还会再试。
fn truncate_to(path: &Path, lines: &[ImRunLine], max: usize) {
    let _guard = file_gate();
    let keep = &lines[lines.len().saturating_sub(max)..];
    let mut buf = String::new();
    for l in keep {
        if let Ok(text) = serde_json::to_string(l) {
            buf.push_str(&text);
            buf.push('\n');
        }
    }
    if let Err(e) = std::fs::write(path, buf) {
        tracing::warn!(file = %path.display(), error = %e, "执行记录截断重写失败");
    }
}

/// 一条执行记录：@ 摘要 / 派活 / 定时播报每跑一次记一条。
#[derive(Debug, Clone)]
pub struct ImRun {
    /// 发生时刻（Unix 毫秒，本地展示交给前端）。
    pub at_ms: i64,
    /// 哪种活：`summary`（@ 摘要）/ `mention`（@ 提炼）/ `run`（派活）/
    /// `broadcast`（老的定时播报，功能已删 —— 只为了还能读出升级前落的历史记录）。
    pub kind: &'static str,
    /// 一句话人话：「基于 42 条消息 · 可派活」「派活「整理清单」· 成功」「播报 · Projecty」。
    pub detail: String,
    /// 失败原因（人话）；`None` = 成功。
    pub error: Option<String>,
    /// 耗时毫秒。
    pub elapsed_ms: u64,
    // ── 融合时间线（2026-10-23）：定位 + 配对 + 撤回标记。摘要/播报只填 chat_id/rid，
    //    派活把 run_id/thread_id 也带上；全 `Option` 向后兼容旧记录（旧行没这些字段）。──
    /// 哪个群 —— 按群出时间线的分组键。
    pub chat_id: Option<String>,
    /// 摘要↔派活配对键：摘要卡片 `rid = <platform>-<msgid>`，派活的 `run_id = im-<rid>`。
    /// 同一次「@摘要→点执行」共享它 ⇒ 前端靠它把摘要贴到派活执行卡头上。
    pub rid: Option<String>,
    /// 派活那一轮的 run id（`im-<rid>`）—— 撤回要拿它找 `RunRecord`。
    pub run_id: Option<String>,
    /// 派活落进的那条会话 —— 「点开看会话」的定位键。
    pub thread_id: Option<String>,
    /// 这一轮已被撤回（`rewind_run` 顺手标的，按 run_id 反查）—— 时间线上画「已撤回」。
    pub revoked: bool,
}

impl ImRun {
    /// 从计时起点造一条记录：`at` 取现在、`elapsed` 从 `started` 算。
    /// 定位字段（chat_id/rid/…）默认空，由写方按 kind 用 `with_*` 补 ——
    /// 摘要/播报补 `with_chat`/`with_rid`，派活补 `with_run`。
    pub fn since(
        kind: &'static str,
        detail: String,
        error: Option<String>,
        started: Instant,
    ) -> Self {
        Self {
            at_ms: chrono::Local::now().timestamp_millis(),
            kind,
            detail,
            error,
            elapsed_ms: started.elapsed().as_millis() as u64,
            chat_id: None,
            rid: None,
            run_id: None,
            thread_id: None,
            revoked: false,
        }
    }

    /// 补「哪个群」（四种记录都该带 —— 按群出时间线）。
    pub fn with_chat(mut self, chat_id: impl Into<String>) -> Self {
        self.chat_id = Some(chat_id.into());
        self
    }

    /// 补「摘要↔派活配对键」（摘要 / 提炼记录带）。
    pub fn with_rid(mut self, rid: impl Into<String>) -> Self {
        self.rid = Some(rid.into());
        self
    }

    /// 补派活定位三件套（`run` 记录带）：撤回按 run_id 找记录、点开按 thread_id 进会话。
    pub fn with_run(mut self, run_id: impl Into<String>, thread_id: impl Into<String>) -> Self {
        self.run_id = Some(run_id.into());
        self.thread_id = Some(thread_id.into());
        self
    }
}

/// 跨任务共享的连接状态（**app_id → 快照**）。写方是各机器人的长连接任务，读方是界面接口。
///
/// ⚠️ 「没启用」的机器人**没有条目**（不存 `Off`）—— 热加载后 `retain` 会把配置里
///    已删掉/停用的机器人条目清掉，界面靠「查不到 = 未开启」判断。
#[derive(Debug, Default)]
pub struct ImState {
    inner: RwLock<HashMap<String, ImSnapshot>>,
    /// 执行记录（app_id → 环形缓冲，最新在尾）。跟连接状态同寿命（retain 一起清）。
    runs: RwLock<HashMap<String, VecDeque<ImRun>>>,
    /// **run_id → 这次的群 + 平台句柄**（`@ 即会话`之后要用）：
    /// - `approval::ask_user` 桥到群卡片时反查「这个 run 是哪个机器人哪个群的活」；
    /// - 定时任务**创建**时反查「这条任务是谁派的」（`schedule_tools::origin_of`），
    ///   跑完再按 `Job.origin` 找回该机器人的句柄发回群。
    /// `handle_run` 结束时 `run_unregister` 清掉 —— 内存态，不落盘，重启清零。
    pending_runs: RwLock<HashMap<String, RunCtx>>,
    /// **qid → run_id**：`ask_user` 发的选项卡回调时，按 qid 找回该 resolve 哪个 run。
    /// 卡片回调拿到 `qid + choice` ⇒ `question_take` ⇒ `status.resolve_question(run_id, choice)`。
    pending_questions: RwLock<HashMap<String, String>>,
    /// **qid → 题目上下文**：给「没有按钮的群」（钉钉默认 AI 卡）做文本答案兜底 ——
    /// 群里 @ 机器人回一句选项原文 / 序号，bot 层按 (bot_key, chat_id) 找回 qid。
    pending_question_chats: RwLock<HashMap<String, QuestionCtx>>,
    /// **bot_key → 平台句柄**：定时任务跑完要「发回当初派活的那个群」，而那一刻手上
    /// 只有 `Job.origin`（一串 bot_key + chat_id），没有句柄 —— 所以每个机器人连上时
    /// 把它登记在这儿，断开时清掉。
    ///
    /// ⚠️ 跟 `pending_runs` 不一样：那张表按 run 存、跑完就删；这张按机器人存，
    ///    活到进程退出 —— 定时任务可能在你重启 agentd 之后才到点。
    handles: RwLock<HashMap<String, crate::im::PlatformHandle>>,
}

/// 一道题在群里最多挂多久（**僵尸兜底，不是答题时限**）。
///
/// 题卡不再有 10 分钟判死（2026-11-15）：答之前一直有效，所以这张映射也得跟着留着 ——
/// 群里点卡片、回文字选项都要靠它反查 qid。
/// 但钉钉的「文字答选项」是**按 (bot_key, chat_id) 盲匹配**的，永久留着会把很久以后
/// 一条碰巧带选项原文的 @ 吃掉（2026-10-29 审计）⇒ 给一天做兜底清理。
const QUESTION_TTL: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

/// 一道 `ask_user` 题的群上下文（文本答案兜底 + 身份校验用）。
#[derive(Debug, Clone)]
struct QuestionCtx {
    bot_key: String,
    chat_id: String,
    options: Vec<String>,
    /// 这道题是**谁 @ 出来的**（发起人的平台 id：飞书 open_id / 企微 userid / 钉钉 staffId）。
    /// 群里的选项卡只允许发起人拍板 —— 别人点了不能消费题目（2026-11-17 用户拍板）。
    /// 空串 = 没记到身份的兼容场景（见 [`asker_allows`]）。
    asker: String,
    /// 登记时刻 —— 判断是否过期（见 [`QUESTION_TTL`]）。
    at: Instant,
}

/// 一次答题里"答题人能不能代表发起人拍板"。
///
/// 只有**两边身份都拿到且对不上**时才拒（别人误触 / 抢答）。任一边空都放行：
/// 平台没给身份（钉钉卡片回调）、或老数据没记 asker 时，拒答会让题卡永远答不了 ——
/// 那比「路人能点」更糟。宁可在这类边缘场景保持旧行为，也不把答题通道堵死。
fn asker_allows(asker: &str, clicker: &str) -> bool {
    asker.is_empty() || clicker.is_empty() || asker == clicker
}

/// 卡片回调答一道题的结果（见 [`ImState::question_take`]）。
#[derive(Debug, PartialEq, Eq)]
pub enum TakeOutcome {
    /// 答上了：这是 run_id（查标题用）。题已从表里摘掉。
    Taken(String),
    /// 题还在，但点击的不是发起人 —— 别消费、别 resolve，回一句提示。
    NotAsker,
    /// 题不在表里（已答过 / 被收掉 / 过期 / 不是本机发的）。
    Gone,
}

/// 群里用文字答一道题的结果（见 [`ImState::question_take_for_chat`]）。
#[derive(Debug, PartialEq, Eq)]
pub enum ChatTake {
    /// 答上了：(qid, choice)，题已摘掉。
    Answered(String, String),
    /// 文字命中一道待答题，但答题人不是发起人 —— 题还在，别当新任务跑。
    NotAsker,
    /// 没命中任何待答题 —— 照常走新任务。
    NoQuestion,
}

/// `pending_runs` 里一条：这次 run 是在哪个机器人哪个群、用哪个平台句柄。
#[derive(Debug, Clone)]
pub struct RunCtx {
    /// 哪个机器人（飞书 `app_id` / 企微 `state_key` 的形态）。
    /// 读方：`ask.rs` 选平台；`schedule_tools::origin_of` 把它写进 `Job.origin`，
    /// 好让定时任务跑完按它找回该机器人的句柄发回群。
    pub bot_key: String,
    pub chat_id: String,
    pub handle: crate::im::PlatformHandle,
    /// 这一轮是谁 @ 出来的（发起人平台 id）—— `ask_user` 发到群里的题卡要用它校验答题人。
    pub asker: String,
}

impl ImState {
    /// `bot` = 那条 `[[feishu]]` 的 app_id。
    pub fn set_connecting(&self, bot: &str) {
        self.inner
            .write()
            .unwrap()
            .entry(bot.to_owned())
            .or_default()
            .state = ImConnState::Connecting;
    }

    pub fn set_online(&self, bot: &str) {
        self.inner
            .write()
            .unwrap()
            .entry(bot.to_owned())
            .or_default()
            .state = ImConnState::Online;
    }

    pub fn set_error(&self, bot: &str, why: String) {
        self.inner
            .write()
            .unwrap()
            .entry(bot.to_owned())
            .or_default()
            .state = ImConnState::Error(why);
    }

    /// 记下「这个机器人在哪个群被 @ 过」（最新在前，重复则提到最前）。
    /// 企微群列表没有 REST 可拉，配置面板的群下拉就靠这份被动发现 + 手动输入兜底。
    pub fn note_chat(&self, bot: &str, chat_id: &str) {
        let chat_id = chat_id.trim();
        if chat_id.is_empty() {
            return;
        }
        let mut snap = self.inner.write().unwrap();
        let q = &mut snap.entry(bot.to_owned()).or_default().seen_chats;
        q.retain(|c| c != chat_id);
        q.push_front(chat_id.to_owned());
        while q.len() > SEEN_CHATS_CAP {
            q.pop_back();
        }
    }

    /// 从「见过的群」里忘掉一个 —— 配置面板「发现群」弹窗的删除按钮用。
    /// 删完又被 @ 会经 `note_chat` 重新进来，不碍事。
    pub fn forget_chat(&self, bot: &str, chat_id: &str) {
        if let Some(snap) = self.inner.write().unwrap().get_mut(bot) {
            snap.seen_chats.retain(|c| c != chat_id);
        }
    }

    // ── run / question 反查表（`@ 即会话` 之后要用）──

    /// 登记一次 run 的归属：哪个机器人 + 哪个群 + 用哪个平台句柄。
    /// 调用方：`im/feishu/bot.rs::handle_run` / `im/wecom/bot.rs::handle_run` 起跑前。
    pub fn run_register(
        &self,
        run_id: &str,
        bot_key: &str,
        chat_id: &str,
        asker: &str,
        handle: crate::im::PlatformHandle,
    ) {
        self.pending_runs.write().unwrap().insert(
            run_id.to_owned(),
            RunCtx {
                bot_key: bot_key.to_owned(),
                chat_id: chat_id.to_owned(),
                handle,
                asker: asker.to_owned(),
            },
        );
    }

    /// 反查一次 run 的归属（`approval::ask_user` 桥 / 定时任务发结果用）。
    pub fn run_lookup(&self, run_id: &str) -> Option<RunCtx> {
        self.pending_runs.read().unwrap().get(run_id).cloned()
    }

    /// 清掉一次 run 的登记（`handle_run` 结束时）。
    pub fn run_unregister(&self, run_id: &str) {
        self.pending_runs.write().unwrap().remove(run_id);
    }

    // ── 平台句柄表（定时任务跑完发结果用）──

    /// 登记这个机器人的平台句柄：三家 bot 拿到可用连接时调（飞书/钉钉建好 API 客户端、
    /// 企微长连接认证通过那一刻）。
    pub fn set_handle(&self, bot: &str, handle: crate::im::PlatformHandle) {
        let bot = bot.trim();
        if bot.is_empty() {
            return;
        }
        self.handles.write().unwrap().insert(bot.to_owned(), handle);
    }

    /// 取这个机器人的平台句柄。机器人没起过 / 已经断开 ⇒ `None`。
    pub fn handle_for(&self, bot: &str) -> Option<crate::im::PlatformHandle> {
        self.handles.read().unwrap().get(bot.trim()).cloned()
    }

    /// 机器人断开时清掉句柄 —— 留着会让定时任务往一条死连接上发。
    pub fn clear_handle(&self, bot: &str) {
        self.handles.write().unwrap().remove(bot.trim());
    }

    /// 同时登记「这道题属于哪个群」—— 给没有按钮的群（钉钉）做文本答案兜底。
    pub fn question_register_in_chat(
        &self,
        qid: &str,
        run_id: &str,
        bot_key: &str,
        chat_id: &str,
        asker: &str,
        options: &[String],
    ) {
        {
            let mut chats = self.pending_question_chats.write().unwrap();
            // 题只增不减的话，久置的上下文会一直堆着（这里顺手清一次）。
            self.sweep_questions_locked(&mut chats);
            chats.insert(
                qid.to_owned(),
                QuestionCtx {
                    bot_key: bot_key.to_owned(),
                    chat_id: chat_id.to_owned(),
                    options: options.to_vec(),
                    asker: asker.to_owned(),
                    at: Instant::now(),
                },
            );
        }
        self.pending_questions
            .write()
            .unwrap()
            .insert(qid.to_owned(), run_id.to_owned());
    }

    /// 清掉过期的待答题（两张表一起清）。调用方**已持有** `pending_question_chats` 的写锁
    /// —— 锁序跟 [`Self::question_take_for_chat`] 一致：先 chats 再 questions。
    fn sweep_questions_locked(&self, chats: &mut HashMap<String, QuestionCtx>) {
        let mut gone: Vec<String> = Vec::new();
        chats.retain(|qid, ctx| {
            let keep = ctx.at.elapsed() < QUESTION_TTL;
            if !keep {
                gone.push(qid.clone());
            }
            keep
        });
        if gone.is_empty() {
            return;
        }
        let mut q = self.pending_questions.write().unwrap();
        for qid in gone {
            q.remove(&qid);
        }
    }

    /// 群里用文字回答一道题：按 (bot_key, chat_id) 找最近未答的题，
    /// 匹配选项原文 / 序号（1-based）。命中且答题人是发起人（见 [`asker_allows`]）才取走
    /// （一道题只答一次）。文字命了题但人不对 ⇒ [`ChatTake::NotAsker`]，题留在表里，
    /// 调用方别把这句话当新任务跑。
    pub fn question_take_for_chat(
        &self,
        bot_key: &str,
        chat_id: &str,
        text: &str,
        clicker: &str,
    ) -> ChatTake {
        let mut g = self.pending_question_chats.write().unwrap();
        // 挂过一天的僵尸题先清掉：留着只会吃掉这条 @（run 本身可能还在等人答）。
        self.sweep_questions_locked(&mut g);
        let mut hit: Option<(String, String)> = None;
        for (qid, ctx) in g.iter() {
            if ctx.bot_key != bot_key || ctx.chat_id != chat_id {
                continue;
            }
            if let Some(choice) = match_option(&ctx.options, text) {
                if !asker_allows(&ctx.asker, clicker) {
                    tracing::info!(qid, asker = %ctx.asker, clicker, "群里文字答选项：答题人不是发起人，忽略");
                    return ChatTake::NotAsker;
                }
                hit = Some((qid.clone(), choice));
                break;
            }
        }
        let Some((qid, choice)) = hit else {
            return ChatTake::NoQuestion;
        };
        g.remove(&qid);
        self.pending_questions.write().unwrap().remove(&qid);
        ChatTake::Answered(qid, choice)
    }

    /// 卡片回调答一道题（见 [`TakeOutcome`]）。`clicker` = 点按钮的人的平台 id。
    /// 不是发起人的话 [`TakeOutcome::NotAsker`]：题**不摘**，`status` 那边也不动 —— 发起人
    /// 还能接着点。真答上了才 `take`（一道题只答一次，别留「答过了还能再答」的缝）。
    pub fn question_take(&self, qid: &str, clicker: &str) -> TakeOutcome {
        let asker = self
            .pending_question_chats
            .read()
            .unwrap()
            .get(qid)
            .map(|c| c.asker.clone());
        let Some(asker) = asker else {
            // 表里没这题：可能是Projecty客户端先答了（前端那条路不走这里），卡片回调晚到。
            return TakeOutcome::Gone;
        };
        if !asker_allows(&asker, clicker) {
            tracing::info!(qid, %asker, %clicker, "选项卡被非发起人点了，忽略");
            return TakeOutcome::NotAsker;
        }
        self.pending_question_chats.write().unwrap().remove(qid);
        match self.pending_questions.write().unwrap().remove(qid) {
            Some(run_id) => TakeOutcome::Taken(run_id),
            None => TakeOutcome::Gone,
        }
    }

    /// 全部机器人的快照（状态键 → 快照）—— `/api/im/status` 用它。
    pub fn snapshot_all(&self) -> HashMap<String, ImSnapshot> {
        self.inner.read().unwrap().clone()
    }

    /// 热加载后清场：只留 `keep` 里这些 app_id 的条目（配置里删掉/停用的机器人，
    /// 状态跟着消失 —— 不然界面会看到一个配置里不存在的「幽灵机器人」）。
    pub fn retain(&self, keep: &HashSet<String>) {
        self.inner.write().unwrap().retain(|k, _| keep.contains(k));
        self.runs.write().unwrap().retain(|k, _| keep.contains(k));
    }

    /// 记一条执行：内存 push（超容量丢最老的）+ 落盘 append。
    /// 写方是摘要 / 提炼 / 派活 / 播报四条链路。
    pub fn record(&self, bot: &str, run: ImRun) {
        {
            let mut g = self.runs.write().unwrap();
            let q = g.entry(bot.to_owned()).or_default();
            if q.len() >= RUNS_CAP {
                q.pop_front();
            }
            q.push_back(run.clone());
        }
        append_line(&runs_file(), &ImRunLine::of(bot, &run));
    }

    /// 启动时从磁盘回填执行记录（每机器人仍只留最新 [`RUNS_CAP`] 条在内存；
    /// 全文件超 [`MAX_RUN_LINES`] 行就先截掉最老的重写）。读/截断失败都只 warn ——
    /// 记录是观察窗，不该挡住启动。
    pub fn load_runs_from_disk(&self) {
        let path = runs_file();
        let lines = read_lines(&path);
        if lines.is_empty() {
            return;
        }
        if lines.len() > MAX_RUN_LINES {
            truncate_to(&path, &lines, MAX_RUN_LINES);
        }
        let skip = lines.len().saturating_sub(MAX_RUN_LINES);
        let mut g = self.runs.write().unwrap();
        for line in lines.into_iter().skip(skip) {
            let (bot, run) = line.into_parts();
            let q = g.entry(bot).or_default();
            if q.len() >= RUNS_CAP {
                q.pop_front();
            }
            q.push_back(run);
        }
    }

    /// 撤回一轮派活后，把对应的 `run` 记录标成「已撤回」（按 run_id 反查）。
    ///
    /// 只改内存：执行记录是观察窗，标 revoked 是给界面画的；落盘的 jsonl 不回头改
    /// （重启后这条会从磁盘原样读回、revoked 丢失 —— 可接受：撤回本身极少，且
    /// `RunRecord` 已删，界面按 run_id 查不到记录同样会显示「已撤回」兜底）。
    pub fn mark_revoked(&self, run_id: &str) {
        let mut g = self.runs.write().unwrap();
        for q in g.values_mut() {
            for r in q.iter_mut() {
                if r.run_id.as_deref() == Some(run_id) {
                    r.revoked = true;
                }
            }
        }
    }

    /// 某个机器人的执行记录，**最新在前**。
    pub fn runs_of(&self, bot: &str) -> Vec<ImRun> {
        self.runs
            .read()
            .unwrap()
            .get(bot)
            .map(|q| q.iter().rev().cloned().collect())
            .unwrap_or_default()
    }

    /// **全部**机器人的执行记录合并（最新在前，带机器人标识）——
    /// 「执行记录」tab 的统一视图数据源。
    pub fn runs_all(&self) -> Vec<(String, ImRun)> {
        let g = self.runs.read().unwrap();
        let mut all: Vec<(String, ImRun)> = g
            .iter()
            .flat_map(|(bot, q)| q.iter().map(move |r| (bot.clone(), r.clone())))
            .collect();
        all.sort_by(|a, b| b.1.at_ms.cmp(&a.1.at_ms));
        all
    }
}

/// 文本答案 → 选项：先认序号（1-based），再认去空白后的原文。
fn match_option(options: &[String], text: &str) -> Option<String> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    if let Ok(n) = t.parse::<usize>()
        && n >= 1
        && n <= options.len()
    {
        return Some(options[n - 1].clone());
    }
    options.iter().find(|o| o.trim() == t).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(detail: &str) -> ImRun {
        ImRun {
            at_ms: 0,
            kind: "summary",
            detail: detail.to_owned(),
            error: None,
            elapsed_ms: 0,
            chat_id: None,
            rid: None,
            run_id: None,
            thread_id: None,
            revoked: false,
        }
    }

    #[test]
    fn mark_revoked_flags_only_the_matching_run() {
        let st = ImState::default();
        st.record("bot", run("摘要").with_chat("c1").with_rid("feishu-1"));
        st.record(
            "bot",
            run("派活甲").with_chat("c1").with_run("im-feishu-1", "t-1"),
        );
        st.record(
            "bot",
            run("派活乙").with_chat("c1").with_run("im-feishu-2", "t-1"),
        );
        st.mark_revoked("im-feishu-1");
        let runs = st.runs_of("bot");
        let flagged: Vec<_> = runs.iter().filter(|r| r.revoked).collect();
        assert_eq!(flagged.len(), 1, "只有 run_id 对上的那条标 revoked");
        assert_eq!(flagged[0].detail, "派活甲");
        // 没 run_id 的摘要、run_id 不同的派活都不受影响
        assert!(!runs.iter().find(|r| r.detail == "摘要").unwrap().revoked);
        assert!(!runs.iter().find(|r| r.detail == "派活乙").unwrap().revoked);
    }

    #[test]
    fn timeline_fields_roundtrip_through_disk_line() {
        // 定位字段进 ImRunLine ⇒ 落盘再读回不丢（撤回/点开/配对全靠它们）。
        let r = run("派活")
            .with_chat("chat-9")
            .with_rid("feishu-9")
            .with_run("im-feishu-9", "thread-9");
        let line = ImRunLine::of("bot", &r);
        let text = serde_json::to_string(&line).unwrap();
        let back = serde_json::from_str::<ImRunLine>(&text).unwrap();
        let (_, r2) = back.into_parts();
        assert_eq!(r2.chat_id.as_deref(), Some("chat-9"));
        assert_eq!(r2.rid.as_deref(), Some("feishu-9"));
        assert_eq!(r2.run_id.as_deref(), Some("im-feishu-9"));
        assert_eq!(r2.thread_id.as_deref(), Some("thread-9"));
        assert!(!r2.revoked);
        // 旧行（没这些字段）反序列化得兼容成全 None/false —— 不能 400。
        let old: ImRunLine = serde_json::from_str(
            r#"{"bot":"b","at_ms":1,"kind":"run","detail":"d","error":null,"elapsed_ms":1}"#,
        )
        .unwrap();
        let (_, ro) = old.into_parts();
        assert_eq!(
            ro.kind, "run",
            "补上 run 的 kind 映射后，旧派活行不再被误归成 summary"
        );
        assert!(ro.chat_id.is_none() && ro.run_id.is_none() && !ro.revoked);
    }

    #[test]
    fn runs_come_back_newest_first() {
        let st = ImState::default();
        st.record("bot_a", run("第一条"));
        st.record("bot_a", run("第二条"));
        st.record("bot_b", run("别人的"));
        let runs = st.runs_of("bot_a");
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].detail, "第二条", "最新的得排最前");
        assert_eq!(runs[1].detail, "第一条");
        assert!(
            st.runs_of("没见过的").is_empty(),
            "查不到给空数组，不给幽灵"
        );
    }

    #[test]
    fn record_evicts_oldest_over_cap() {
        let st = ImState::default();
        for i in 0..RUNS_CAP + 10 {
            st.record("bot", run(&format!("第{i}条")));
        }
        let runs = st.runs_of("bot");
        assert_eq!(runs.len(), RUNS_CAP, "容量得封住");
        assert_eq!(runs[0].detail, format!("第{}条", RUNS_CAP + 9));
        assert_eq!(runs[RUNS_CAP - 1].detail, "第10条", "最老的十条得被挤掉");
    }

    #[test]
    fn retain_clears_runs_too() {
        let st = ImState::default();
        st.record("活着的", run("x"));
        st.record("删掉的", run("y"));
        st.retain(&HashSet::from(["活着的".to_owned()]));
        assert_eq!(st.runs_of("活着的").len(), 1);
        assert!(
            st.runs_of("删掉的").is_empty(),
            "配置里删了的机器人记录得跟着清"
        );
    }

    #[test]
    fn runs_all_merges_bots_newest_first() {
        let st = ImState::default();
        let at = |ms: i64, bot: &str, detail: &str| {
            let mut r = run(detail);
            r.at_ms = ms;
            st.record(bot, r);
        };
        at(100, "甲", "甲-旧");
        at(300, "乙", "乙-新");
        at(200, "甲", "甲-新");
        let all = st.runs_all();
        assert_eq!(all.len(), 3);
        let order: Vec<(&str, &str)> = all
            .iter()
            .map(|(b, r)| (b.as_str(), r.detail.as_str()))
            .collect();
        assert_eq!(
            order,
            vec![("乙", "乙-新"), ("甲", "甲-新"), ("甲", "甲-旧")],
            "得跨机器人按时间倒序"
        );
    }

    #[test]
    fn note_chat_dedups_and_caps() {
        let st = ImState::default();
        st.note_chat("bot", "  ");
        assert!(
            st.snapshot_all().get("bot").is_none(),
            "空 chat_id 不能记出条目"
        );
        st.note_chat("bot", "群一");
        st.note_chat("bot", "群二");
        st.note_chat("bot", "群一");
        let snap = st.snapshot_all();
        let seen: Vec<&str> = snap["bot"].seen_chats.iter().map(String::as_str).collect();
        assert_eq!(seen, vec!["群一", "群二"], "重复出现得提到最前，不能留两份");
        for i in 0..SEEN_CHATS_CAP + 5 {
            st.note_chat("bot", &format!("群{i}"));
        }
        let snap = st.snapshot_all();
        assert_eq!(snap["bot"].seen_chats.len(), SEEN_CHATS_CAP, "容量得封住");
        assert_eq!(
            snap["bot"].seen_chats[0],
            format!("群{}", SEEN_CHATS_CAP + 4),
            "最新的得在最前"
        );
    }

    /// 落盘三件套用**独立临时文件**测（不碰共享的 `runs_file()` —— 测试并发写同一个文件会互相踩）。
    fn temp_file(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "projecty-imruns-{tag}-{}.jsonl",
            std::process::id()
        ))
    }

    #[test]
    fn append_then_read_roundtrip_and_bad_line_skipped() {
        let path = temp_file("roundtrip");
        let _ = std::fs::remove_file(&path);
        append_line(&path, &ImRunLine::of("bot", &run("能解析的")));
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all("{这不是 json}\n".as_bytes())
            .unwrap();
        let lines = read_lines(&path);
        assert_eq!(lines.len(), 1, "坏行得跳过，不能拖垮整份文件");
        assert_eq!(lines[0].detail, "能解析的");
        let (bot, r) = lines.into_iter().next().unwrap().into_parts();
        assert_eq!(bot, "bot");
        assert_eq!(r.kind, "summary");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn truncate_keeps_the_tail() {
        let path = temp_file("truncate");
        let _ = std::fs::remove_file(&path);
        let lines: Vec<ImRunLine> = (0..10)
            .map(|i| ImRunLine::of("bot", &run(&format!("第{i}条"))))
            .collect();
        for l in &lines {
            append_line(&path, l);
        }
        truncate_to(&path, &read_lines(&path), 3);
        let kept = read_lines(&path);
        assert_eq!(kept.len(), 3);
        assert_eq!(kept[0].detail, "第7条", "截断得留最新的尾部");
        assert_eq!(kept[2].detail, "第9条");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn record_persists_and_reload_brings_it_back() {
        // 走真实 `runs_file()`（测试下 projecty_dir 已隔离到临时目录）：
        // 共享文件里可能有别的测试的记录 —— 断言「包含自己的」，别断言「等于全部」。
        let st = ImState::default();
        st.record("落盘集成-bot", run("重启前记的"));
        let st2 = ImState::default();
        assert!(st2.runs_of("落盘集成-bot").is_empty(), "新实例内存里不该有");
        st2.load_runs_from_disk();
        let runs = st2.runs_of("落盘集成-bot");
        assert!(
            runs.iter().any(|r| r.detail == "重启前记的"),
            "重启（新实例 + 回填）后记录得还在"
        );
    }

    #[test]
    fn text_answer_takes_option_by_name_or_index_once() {
        let st = ImState::default();
        let opts = vec!["A 方案".to_owned(), "B 方案".to_owned()];
        st.question_register_in_chat("q1", "run-1", "dingtalk:bot", "chat-1", "u_asker", &opts);
        assert_eq!(
            st.question_take_for_chat("dingtalk:bot", "chat-2", "A 方案", "u_asker"),
            ChatTake::NoQuestion,
            "别的群不能答这道题"
        );
        assert_eq!(
            st.question_take_for_chat("dingtalk:bot", "chat-1", "2", "u_asker"),
            ChatTake::Answered("q1".to_owned(), "B 方案".to_owned())
        );
        assert_eq!(
            st.question_take_for_chat("dingtalk:bot", "chat-1", "A 方案", "u_asker"),
            ChatTake::NoQuestion,
            "答过就从表里清掉"
        );
        assert_eq!(st.question_take("q1", "u_asker"), TakeOutcome::Gone);
    }

    /// 群里选项卡 / 文字答题，只认发起人：别人点了题留在表里，发起人还能接着答。
    #[test]
    fn only_asker_can_take_a_question_in_chat() {
        let st = ImState::default();
        let opts = vec!["A 方案".to_owned(), "B 方案".to_owned()];

        // 卡片回调：路人点 ⇒ NotAsker，题没被消费；本人点 ⇒ 答上。
        st.question_register_in_chat("qc", "run-c", "bot", "chat-1", "u_asker", &opts);
        assert_eq!(
            st.question_take("qc", "u_stranger"),
            TakeOutcome::NotAsker,
            "路人点卡不能消费题"
        );
        assert_eq!(
            st.question_take("qc", "u_asker"),
            TakeOutcome::Taken("run-c".to_owned()),
            "发起人再点才答上"
        );

        // 文字兜底：路人答选项 ⇒ NotAsker（题还在，别当新任务）；本人答 ⇒ 答上。
        st.question_register_in_chat("qt", "run-t", "dingtalk:bot", "chat-1", "u_asker", &opts);
        assert_eq!(
            st.question_take_for_chat("dingtalk:bot", "chat-1", "A 方案", "u_stranger"),
            ChatTake::NotAsker,
            "路人回选项不能答，题要留在表里"
        );
        assert_eq!(
            st.question_take_for_chat("dingtalk:bot", "chat-1", "A 方案", "u_asker"),
            ChatTake::Answered("qt".to_owned(), "A 方案".to_owned())
        );
    }

    /// 任一边拿不到身份时放行 —— 否则钉钉卡片回调（没身份字段）会让题永远答不了。
    #[test]
    fn missing_identity_fails_open() {
        let st = ImState::default();
        let opts = vec!["A".to_owned()];
        st.question_register_in_chat("q1", "run-1", "bot", "chat-1", "", &opts);
        assert_eq!(
            st.question_take("q1", "u_any"),
            TakeOutcome::Taken("run-1".to_owned()),
            "没记 asker 的老题：谁都能答（兼容）"
        );
        st.question_register_in_chat("q2", "run-2", "bot", "chat-1", "u_asker", &opts);
        assert_eq!(
            st.question_take("q2", ""),
            TakeOutcome::Taken("run-2".to_owned()),
            "拿不到点击者身份（钉钉按钮回调）：放行"
        );
    }

    /// 过期的题不能再吃 @：超过 [`QUESTION_TTL`] 就该自动消失，两张表一起清。
    #[test]
    fn stale_questions_expire_instead_of_eating_a_later_mention() {
        let st = ImState::default();
        let opts = vec!["A 方案".to_owned()];
        st.question_register_in_chat("old", "run-1", "dingtalk:bot", "chat-1", "u_asker", &opts);
        {
            let mut g = st.pending_question_chats.write().unwrap();
            g.get_mut("old").expect("刚登记").at =
                Instant::now() - QUESTION_TTL - std::time::Duration::from_secs(1);
        }
        assert_eq!(
            st.question_take_for_chat("dingtalk:bot", "chat-1", "A 方案", "u_asker"),
            ChatTake::NoQuestion,
            "过期题不该再把这条 @ 当答案吃掉"
        );
        assert!(
            st.pending_question_chats.read().unwrap().is_empty(),
            "上下文清了"
        );
        assert!(
            st.pending_questions.read().unwrap().is_empty(),
            "run 映射也要一起清"
        );
    }
}
