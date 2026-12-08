//! 会话（thread）—— 左栏那一行**真正对应的东西**。
//!
//! 为什么需要它：在它出现之前，左栏一行是「同一个工作目录下所有 run 的聚合」
//! （旧界面按 `workdir` 归组）⇒ 标题只能是目录名、一个目录只能有一条会话、
//! 副标题只能是最后一次执行的状态。用户 2026-10-18 要的是「多条会话 + 每条有自己的标题」。
//!
//! 存法：`~/.projecty/agentd/threads/<连接名>.jsonl`，一行一条，只存**元信息**；
//! 消息本体仍在 `history` 的 run 记录里，靠 `RunRecord.thread_id` 关联。
//!
//! ⚠️⚠️ **没有「完成状态」**（用户 2026-10-18：「完成状态是啥，为什么要判定这玩意，
//!    我不是说不要完成状态吗」）：会话是一条能一直聊下去的线程，只有「最近活动时间」。
//!    别再加 `status` 字段 —— 状态是**单次执行**的事，在 `RunRecord.status` 里。
//!
//! ⚠️ 老记录（thread 出现之前落的）没有 `thread_id` ⇒ 界面按「同目录一组」回落显示，
//!    不迁移、不改写历史文件（改历史的风险远大于收益）。

use std::collections::HashSet;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::Mutex;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// 同一进程里串行化 threads 文件的读-改-写。
///
/// ⚠️ 多个 run 会并发收尾（并发上限 > 1），每次收尾都要 `touch` 一下会话的
///    `updated_at` —— 不加锁就是典型的读-改-写竞争，后写的会把先写的整份盖掉。
static GATE: Mutex<()> = Mutex::new(());

/// 标题最多多少个字符（按 `char` 数，中文一个字算一个）。
const TITLE_MAX: usize = 24;

/// 标题为空时的兜底（用户发的是空白 / 纯符号时）。
const TITLE_FALLBACK: &str = "新会话";

/// 聊多少轮之后让模型重估一次标题（用户 2026-10-18：「之后可以看情况更新标题」）。
///
/// ⚠️ 重估 = **一次额外的模型调用**，所以门槛别调小：一轮就重估等于每条消息多花一次钱，
///    而且连着两句「改一下」会把标题改成没意义的东西。
pub const RETITLE_EVERY: u32 = 3;

/// 一条会话。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Thread {
    pub id: String,
    /// 对话主题 —— 第一次发消息时从那条消息生成，之后可以改（`rename`）。
    pub title: String,
    /// 这条会话在哪个目录里跑（起会话时连接上的 `workdir`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workdir: Option<String>,
    /// 这条会话用哪个客户端跑（`clients.rs` 的 id；起会话时定下的，之后**不许改** ——
    /// 客户端跟着会话走：连接换客户端不影响已在的会话，定时任务的专属会话也不受牵连，
    /// 2026-10-22 用户）。`None` = 老会话没存过 ⇒ 读时回落连接的 `client`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    /// 这条会话的**文件访问档位**（`assistant::local::Access`）—— 无人值守就是读它
    /// （2026-10-23 用户：「无人值守本身是跟着会话来的，本来也是可配置的」）。
    ///
    /// 落库时机：**人在这条会话里发消息时**，把它当轮用的档位同步进来（界面底栏那枚
    /// 开关就是「这条会话的权限」）。`None` = 还没在界面里跑过 / 老会话 ⇒ 读时按
    /// `Access::default()`（默认权限）。
    /// ⚠️ 它跟 `client` 不一样：**允许改**（用户随手换个开关就该生效）——
    ///    客户端跟着会话锁死是因为「换家等于换一个人的会话 id」，权限没有这个包袱。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<crate::assistant::local::Access>,
    /// 这条会话的**云端写权限**（docs/36）—— 跟上面的本地 `access` 正交的两套：
    /// 本地管本机文件 / 命令，这套管云端实体写操作。三档总闸 + 实体×动作配表。
    /// `None` = 没配过 / 老会话 ⇒ 读时按 `CloudAccess::guarded_default()`（受控、全审核）。
    /// ⚠️ 只有内置助手用得上（外部 CLI 不经过 agentd 的 MCP 包装层）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_access: Option<crate::assistant::cloud_access::CloudAccess>,
    /// 这条会话的**模型覆盖**（`provider` + `model`，2026-11-16 用户拍板绑会话）：
    /// 模型 / 思考强度 / 上下文档位是**一整套**（强度档位是模型的能力、预算的分母是
    /// 模型的窗口）⇒ 会话里换模型时这套一起换。`None` = 跟全局
    /// （`[assistant] active_provider / active_model`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// 这条会话在 **ACP 外部 agent**（opencode 等）里选的模型 value（如
    /// `opencode/big-pickle`）—— 跟上面的内置助手 `model` 字段**刻意分开**：
    /// 两套模型体系（内置的配置 key vs agent 自己的 provider/model）不能混。
    /// `None` = 没切过 ⇒ 每轮 `session/new` 用 agent 自己的默认模型。
    /// 每轮 prompt 前由 runner 读它、发 `session/set_config_option`（docs/32 §模型切换）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_model: Option<String>,
    /// 这条会话在 ACP agent 里的**思考强度** value（如 `high`）—— agent 报了
    /// thought_level 那档才有意义。`None` = 没切过 ⇒ 用 agent 默认。
    /// `acp_effort_id` 记这一档的真实 configId（agent 报 `thought_level` 等），每轮
    /// `set_config_option(id, value)` 用它，别硬编码名字。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_effort_value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_effort_id: Option<String>,
    /// 其余 ACP 配置档的会话级覆盖：`configId -> value`，如 codex 的权限档
    /// `mode -> agent-full-access`、协作档 `collaboration_mode -> plan`。
    /// model / 思考档各有专用字段（见上），其它一律进这里；每轮 prompt 前
    /// runner 连同它们一起 `set_config_option`（否则界面切了不生效，2026-11-21 用户报）。
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub acp_overrides: std::collections::HashMap<String, String>,
    /// 这条会话在 ACP agent（opencode 等）里的**原生 session id**（`ses_…`）。
    /// 跟 `cli_session_id` 刻意分开：那条是 PTY `--resume` 那套，这条是 ACP
    /// `session/load` 那套（协议不同、坑不同）。第一轮 `session/new` 拿到后存这里，
    /// 后续轮 `session/load` 复用同一个 id —— 不复用就会在 agent 那边每轮堆一条会话、
    /// 且 agent 自己记不住上文（2026-11-20 用户：「底层 opencode 会话会越来越多，
    /// 肯定要同一个 session id，这是最基本的要求」）。
    /// `None` = 还没起过 ACP 会话 / 老会话 ⇒ 这一轮走 `session/new`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_session_id: Option<String>,
    /// 这条会话的**思考强度档位**（`off` / `low` / … / `max`）—— 跟着会话的模型走。
    /// `None` = 跟全局（`[assistant] reasoning_effort`）；有值 = 这条会话钉死这一档。
    /// ⚠️ 会话里**换模型**时这一项会被清掉 —— 强度是按旧模型的能力选的。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// 这条会话的**上下文档位**（有效输入预算，token）—— 跟着会话的模型走
    /// （分母是模型的窗口）。⚠️ `0` 是一个**明确的值**：「用满」（把全局 / 模型预算
    /// 盖掉）；`None` = 跟全局。⚠️ 会话里换模型时同样被清掉（按旧窗口选的）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ctx_budget: Option<usize>,
    pub created_at: String,
    /// 最近活动时间 —— 列表就按它倒序（**不是**完成时间，会话没有完成态）。
    pub updated_at: String,
    /// 这条会话发过多少轮（每次 `ensure` +1）。自动重估标题按它算节拍（见 `retitle_due`）。
    /// `#[serde(default)]`：老文件里没有这个字段 ⇒ 当 0，照常读。
    #[serde(default)]
    pub turns: u32,
    /// 用户在界面上自己改过标题 ⇒ **不再自动重估**（别跟人抢）。
    #[serde(default)]
    pub manual: bool,
    /// 这条会话的**外部 CLI 会话 id**（`ses_…`）—— 只对「本机 CLI 会话」有意义。
    ///
    /// ⚠️ 它属于**整条会话**，不属于哪一轮：一次拉起 opencode 不是「一轮对话」，
    ///    只是「进入那个终端」的一次操作（2026-10-23 用户）。所以存这里，不藏在某条
    ///    run 的 `cli_session_id` 里 —— 「点进来重开终端」直接从这里取，不去翻 run。
    ///    `None` = 内置助手会话 / 还没认领到。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_session_id: Option<String>,
    /// 上面那个 id 是**哪家客户端**建出来的（`clients.rs` 的 id）—— 跟它**成对写、成对读**。
    ///
    /// ⚠️ 光记 id 不记出处是有洞的：客户端一旦被换掉（约定上不许改，但代码不保证），
    ///    拿着 A 家的 `ses_…` 去 `B --resume` 只会得到一句「session not found」。
    ///    读的时候两边对不上就当没有 id（见 [`resumable_session`]）。
    ///    `None` = 这对字段之前落的（2026-10-23 之前没记）⇒ 当它可信，别把老会话的续接废掉。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_client: Option<String>,
    /// 这条会话**当前带着的主线摘要**（上下文压缩的产物，见 `assistant::compaction`）。
    ///
    /// ⚠️ 存这里而不是每条 run 里：压缩是**会话级**的一件事 —— 下一轮的上文要接着
    ///    这一轮的摘要继续折（增量压），重启后还得找得回来。
    ///    `None` = 还没压过 ⇒ 上文全按原文带着。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction: Option<crate::assistant::compaction::Compaction>,
    /// 有**跑完了的轮次**，而人还没打开过这条会话 ⇒ 左栏条目上一颗橙点（2026-11-06 用户：
    /// 「人没有打开这个会话，它新的执行完成，右侧有一个橙点告诉用户它有新的未读的对话完成了」）。
    ///
    /// 只有一个盖标点：[`crate::status::Status::finish_run`] —— 三条执行路（内置 / 管道 / PTY）
    /// 和无人值守、定时任务、群派活都从那儿收尾。**成功、失败、被停都盖**（用户拍板：
    /// 判据就一条「结束了而你没看」，跑砸了恰恰是最不能漏的那种）。
    /// 只有一个清标点：[`mark_read`] —— 界面打开这条会话时调（`POST /api/threads/read`）。
    ///
    /// ⚠️ 它不是「会话的事实」，是「你看没看的事实」。仍然存后端而不是浏览器：这个 app
    ///    只有一个观众，而存后端才做得到**重启、换窗口都还在**（通知红点早就这么办了）。
    /// ⚠️ 盖它 / 清它都**不动 `updated_at`**：左栏按那个倒序，「看一眼」不该让会话跳到顶上。
    #[serde(default)]
    pub unread: bool,
}

fn dir() -> PathBuf {
    // ⚠️ 走 `crate::projecty_dir()`（唯一出口）—— 测试下它被换到临时目录。
    crate::projecty_dir().join("threads")
}

fn file_for(name: &str) -> PathBuf {
    dir().join(format!("{}.jsonl", crate::history::safe_filename(name)))
}

/// 连接被**删掉**时，它那份会话文件跟着走。
///
/// ⚠️ 不删就成孤儿：以后新建一条同名连接会把旧会话全部「捡回来」—— 用户以为是
///    新连接，实际看到的是上一个的身份留下的东西（2026-11-08）。
pub fn delete_connection(name: &str) {
    let p = file_for(name);
    match std::fs::remove_file(&p) {
        Ok(()) => tracing::info!(path = %p.display(), "删除连接：会话文件已删除"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => tracing::warn!(path = %p.display(), error = %e, "删除连接：会话文件删不掉"),
    }
}

/// 连接**改名**时把会话文件跟着搬到新名字下。
///
/// ⚠️ 会话是按**连接名**分文件的（[`file_for`]），所以「改个名字」在磁盘上看就是
///    「这个连接的所有会话凭空消失」（2026-10-26 用户：「改连接名（其实并没有换连接），
///    然后所有会话都消失？这个问题很大呀」）。唯一出口是 `ui::put_config` 认出改名之后
///    调这里，把文件搬过去。
/// ⚠️ 只在**目标不存在**时搬：目标已经有会话说明新名字本来就有东西，硬覆盖 = 丢数据。
///    搬不动就返回 `false` —— 配置已经存下去了，不能因为搬文件失败把整次保存打回。
pub fn migrate_connection(old: &str, new: &str) -> bool {
    let (from, to) = (file_for(old), file_for(new));
    if old.trim() == new.trim() || !from.exists() || to.exists() {
        return false;
    }
    if let Some(parent) = to.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match std::fs::rename(&from, &to) {
        Ok(()) => {
            tracing::info!(from = %from.display(), to = %to.display(), "连接改名：会话文件已搬走");
            true
        }
        Err(e) => {
            tracing::warn!(from = %from.display(), to = %to.display(), error = %e,
                "连接改名：会话文件搬不动（会话会暂时看不见，改回原名即可恢复）");
            false
        }
    }
}

/// 读这个连接的全部会话（顺序不定，调用方自己排）。
pub fn load(name: &str) -> Vec<Thread> {
    let path = file_for(name);
    let Ok(fh) = std::fs::File::open(&path) else {
        return Vec::new();
    };
    let mut out: Vec<Thread> = Vec::new();
    for (i, line) in std::io::BufReader::new(fh).lines().enumerate() {
        let line = line.unwrap_or_default();
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<Thread>(&line) {
            Ok(t) => out.push(t),
            Err(e) => tracing::warn!(
                file = %path.display(),
                line = i + 1,
                error = %e,
                "会话行解析失败，跳过"
            ),
        }
    }
    out
}

/// 整份重写（会话数量远小于 run 记录，不值得为它设计增量追加）。
fn save_all(name: &str, list: &[Thread]) -> Result<()> {
    std::fs::create_dir_all(dir()).context("建 threads 目录")?;
    let path = file_for(name);
    let tmp = path.with_extension("tmp");
    {
        let mut f = std::fs::File::create(&tmp).with_context(|| format!("写 {}", tmp.display()))?;
        for t in list {
            writeln!(f, "{}", serde_json::to_string(t)?)?;
        }
        f.flush()?;
    }
    std::fs::rename(&tmp, &path).with_context(|| format!("落 {}", path.display()))?;
    Ok(())
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// 确保这条会话存在；已存在就只把 `updated_at` 推到现在。
///
/// `title_hint` 只在**首次创建**时用来生成标题 —— 之后标题归用户 / `rename` 管，
/// 不能每发一条消息就把人家改过的标题冲掉。
/// `workdir` / `client` 同样只在**首次创建**时落库（锁定语义：会话产生了就不许再改）。
pub fn ensure(
    name: &str,
    id: &str,
    workdir: Option<&str>,
    title_hint: &str,
    client: Option<&str>,
) -> Result<Thread> {
    let _g = GATE.lock();
    let mut list = load(name);
    let ts = now();
    if let Some(t) = list.iter_mut().find(|t| t.id == id) {
        t.updated_at = ts;
        t.turns = t.turns.saturating_add(1);
        if t.title.trim().is_empty() {
            t.title = title_from_prompt(title_hint);
        }
        let out = t.clone();
        save_all(name, &list)?;
        return Ok(out);
    }
    let t = Thread {
        id: id.to_owned(),
        title: title_from_prompt(title_hint),
        workdir: workdir.map(str::to_owned),
        client: client.map(str::to_owned),
        // 首轮就按这轮实际用的档位落库（无人值守要读它，见 `dispatch`）。
        access: None,
        // 云端写权限（docs/36）：新建 = 没配过，读时按受控全审核。
        cloud_access: None,
        // 会话级模型配置覆盖（2026-11-16 绑会话）：新建 = 没有覆盖，跟全局。
        model_provider: None,
        model: None,
        acp_model: None,
        acp_effort_value: None,
        acp_effort_id: None,
        acp_overrides: std::collections::HashMap::new(),
        acp_session_id: None,
        effort: None,
        ctx_budget: None,
        created_at: ts.clone(),
        updated_at: ts,
        turns: 1,
        manual: false,
        cli_session_id: None,
        cli_client: None,
        compaction: None,
        unread: false,
    };
    list.push(t.clone());
    save_all(name, &list)?;
    Ok(t)
}

/// 按 id 找一条会话（找不到 = `None`）。`run_manual` 拿它读任务级工作目录。
pub fn find(name: &str, id: &str) -> Option<Thread> {
    load(name).into_iter().find(|t| t.id == id)
}

/// 把刚压出来的主线摘要落到这条会话上（**覆盖**旧的 —— 摘要本来就是滚着更新的，
/// 下一轮在它基础上接着折，见 `assistant::compaction::prepare`）。返回 `false` = 没这条会话。
///
/// ⚠️ 存这里而不是存某一条 run：压缩是**会话级**的一件事，重启后下一轮还得找得回它。
pub fn set_compaction(
    name: &str,
    id: &str,
    c: &crate::assistant::compaction::Compaction,
) -> Result<bool> {
    let _g = GATE.lock();
    let mut list = load(name);
    let Some(t) = list.iter_mut().find(|t| t.id == id) else {
        return Ok(false);
    };
    t.compaction = Some(c.clone());
    save_all(name, &list)?;
    Ok(true)
}

/// 撤回时清掉这条会话上的摘要 —— 摘要折进去的那批轮被撤走了，留着就是「描述已经不
/// 存在的对话」的幽灵摘要，下一轮模型还会读它。返回 `false` = 没这条会话 / 本来就没摘要。
///
/// 跟 [`set_compaction`] 成对：一个写一清，都是会话级、重启后还在。
pub fn clear_compaction(name: &str, id: &str) -> Result<bool> {
    let _g = GATE.lock();
    let mut list = load(name);
    let Some(t) = list.iter_mut().find(|t| t.id == id) else {
        return Ok(false);
    };
    if t.compaction.is_none() {
        return Ok(false);
    }
    t.compaction = None;
    save_all(name, &list)?;
    Ok(true)
}

/// 这条会话能不能把 `cli_session_id` 当「**本家客户端**建的会话」拿去续接。
///
/// ⚠️ 成对读：`cli_client` 记着这个 id 是哪家建的，两边都在且不一致 ⇒ 当没有 id
///    （宁可重新开一轮，也别把 A 家的会话 id 塞给 B 家）。`cli_client` 是 `None`
///    = 这对字段之前落的 ⇒ 认它，别把老会话的续接废掉。
pub fn resumable_session(t: &Thread) -> Option<&str> {
    let id = t.cli_session_id.as_deref()?;
    match (t.cli_client.as_deref(), t.client.as_deref()) {
        (Some(made_by), Some(now)) if made_by != now => None,
        _ => Some(id),
    }
}

/// 这条会话是不是**系统自己派生出来的**专属会话 —— 左栏只放用户自己的会话，它们各有入口。
///
/// - 定时任务：id 被某条 job 占着（`schedule_threads` 由调用方拼好，`Job::thread_id`）；
/// - 群机器人：`im-<16hex>`（`crate::im::run::thread_id_of` 的派生）。
///
/// ⚠️ **无人值守的承接会话不在这里**（2026-10-23 用户拍板）：它是**用户自己挑的**一条普通
///    会话（`Connection::unattended_thread`），id 是 uuid、用户本来就在里面聊 —— 左栏该
///    看得见。以前它按连接派生 id 才需要剔（剔不掉就会有「删了又回来」的鬼），那批
///    `unattended-*` 旧会话如果还在，就当普通历史留着，不再单独特殊处理。
/// ⚠️ 用户自己建的会话 id 是 uuid v7，撞不上上面两个判据。
pub fn is_automation_thread(id: &str, schedule_threads: &HashSet<String>) -> bool {
    schedule_threads.contains(id) || id.starts_with("im-")
}

/// 改这条会话的客户端。**只给群机器人用**（`FeishuConfig.client` / `WecomConfig.client`）：
/// 真值在配置上，用户随时可能在卡片上换一家，每轮同步一次。
/// 其它路径（定时任务 / 无人值守 / 界面聊天）「客户端跟着会话走、建完不许改」那条规矩不变
/// —— 无人值守想换客户端 = 换一条承接会话（2026-10-23 用户）。
///
/// ⚠️ 换家之后 `cli_session_id` 那一对会自动失效（`resumable_session` 按 `cli_client` 比对）：
///    旧 CLI 会话本来就接不上了，正好当第一轮重新开。返回 `false` = 没这条会话。
pub fn set_client(name: &str, id: &str, client: &str) -> Result<bool> {
    let _g = GATE.lock();
    let mut list = load(name);
    let Some(t) = list.iter_mut().find(|t| t.id == id) else {
        return Ok(false);
    };
    if t.client.as_deref() == Some(client) {
        return Ok(true);
    }
    t.client = Some(client.to_owned());
    t.updated_at = now();
    save_all(name, &list)?;
    Ok(true)
}

/// 界面里「这条会话换一家 agent 跑」（2026-11-21 用户：`isCli` 去掉后，一个会话能随时换 agent，
/// 从下一轮生效）。跟群机器人那条 [`set_client`] 刻意分开 —— 那边的 client 真值在配置上、每轮同步；
/// 这里是人主动改会话，要顺带把**跟旧 agent 强绑定的字段全清掉**，否则下一轮会拿旧家的东西喂新家。
///
/// 清掉的字段（都是「上一家 agent 的私有状态」，换家后一律作废）：
/// - `acp_session_id`：原生 session id 是 agent 内部 id，拿 A 家的 `ses_…` 去 B 家 `session/load`
///   必然失败 / 静默建空会话 ⇒ 清掉后下一轮走 `session/new`。
/// - `acp_model` / `acp_effort_value` / `acp_effort_id` / `acp_overrides`：模型 value 与配置档
///   各家不同（pi 的 `thought_level` 值在 codex 那边不存在），留着会让 `set_config_option` 失败
///   ⇒ 清掉后下一轮用新 agent 的默认配置。UI 上 ACP 胶囊会重新探测成新家的档位。
/// - `cli_session_id` / `cli_client`：PTY 那套的成对方，同理作废。
///
/// **不动**：`id` / `title` / `workdir` / `access` / 内置助手的 `model/provider/effort/ctx_budget`
/// / 历史轮次 —— 用户明说「换 agent 仅仅是换 agent，会话还是那个会话，不要动」。
/// 内置助手的模型覆盖特意保留（它跨 agent 无关，且切回内置时用户上回的选择还在）。
/// 返回 `false` = 没这条会话；client 没变则什么都不做（幂等）。
pub fn switch_client(name: &str, id: &str, client: &str) -> Result<bool> {
    let _g = GATE.lock();
    let mut list = load(name);
    let Some(t) = list.iter_mut().find(|t| t.id == id) else {
        return Ok(false);
    };
    if t.client.as_deref() == Some(client) {
        return Ok(true);
    }
    t.client = Some(client.to_owned());
    t.acp_session_id = None;
    t.acp_model = None;
    t.acp_effort_value = None;
    t.acp_effort_id = None;
    t.acp_overrides.clear();
    t.cli_session_id = None;
    t.cli_client = None;
    t.updated_at = now();
    save_all(name, &list)?;
    Ok(true)
}

/// 改这条会话的工作目录（任务级目录：一个连接挂多个项目目录时用）。返回 `false` = 没这条会话。
pub fn set_workdir(name: &str, id: &str, workdir: &str) -> Result<bool> {
    let _g = GATE.lock();
    let mut list = load(name);
    let Some(t) = list.iter_mut().find(|t| t.id == id) else {
        return Ok(false);
    };
    t.workdir = Some(workdir.to_owned());
    t.updated_at = now();
    save_all(name, &list)?;
    Ok(true)
}

/// 把这条会话的**文件访问档位**记下来 —— 无人值守读的就是它（`runner::dispatch`）。
///
/// 跟 `client` 不一样，**允许改**：界面底栏那枚开关就是「这条会话的权限」，用户随手一换
/// 下一轮自动执行就该跟着换（2026-10-23 用户：「无人值守本身是跟着会话来的，
/// 本来也是可配置的」）。返回 `false` = 没这条会话。
pub fn set_access(name: &str, id: &str, access: crate::assistant::local::Access) -> Result<bool> {
    let _g = GATE.lock();
    let mut list = load(name);
    let Some(t) = list.iter_mut().find(|t| t.id == id) else {
        return Ok(false);
    };
    if t.access == Some(access) {
        return Ok(true);
    }
    t.access = Some(access);
    t.updated_at = now();
    save_all(name, &list)?;
    Ok(true)
}

/// 改这条会话的**云端写权限**（docs/36）。整份替换（配置表整体提交）。
/// `None` = 清掉，回到 `CloudAccess::guarded_default()`（受控全审核）。返回 `false` = 没这条会话。
pub fn set_cloud_access(
    name: &str,
    id: &str,
    cfg: Option<crate::assistant::cloud_access::CloudAccess>,
) -> Result<bool> {
    let _g = GATE.lock();
    let mut list = load(name);
    let Some(t) = list.iter_mut().find(|t| t.id == id) else {
        return Ok(false);
    };
    if t.cloud_access == cfg {
        return Ok(true);
    }
    t.cloud_access = cfg;
    t.updated_at = now();
    save_all(name, &list)?;
    Ok(true)
}

/// 会话级**模型覆盖**的一对 id（`POST /api/threads/overrides` 的 `model` 字段）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ModelRef {
    pub provider: String,
    pub model: String,
}

/// 改这条会话的**整套模型配置覆盖**（模型 / 思考强度 / 上下文档位，2026-11-16 用户
/// 拍板绑会话 —— 三者是一套：强度是模型的能力、预算的分母是模型的窗口）。
///
/// ⚠️ 双 Option 语义：没带 = 不动这一项；`Some(None)` = **清掉覆盖**（回到跟全局）。
/// ⚠️ **换模型会顺带清掉 `effort` / `ctx_budget`**：它们是按旧模型的能力 / 窗口选的，
///    换了模型继续留着就是在给新模型发旧模型的参数 —— 调档位的人自己再调一次。
/// 返回 `false` = 没这条会话。
#[allow(clippy::too_many_arguments)]
pub fn set_overrides(
    name: &str,
    id: &str,
    model: Option<Option<ModelRef>>,
    effort: Option<Option<String>>,
    ctx_budget: Option<Option<usize>>,
) -> Result<bool> {
    let _g = GATE.lock();
    let mut list = load(name);
    let Some(t) = list.iter_mut().find(|t| t.id == id) else {
        return Ok(false);
    };
    if let Some(m) = model {
        match m {
            Some(r) => {
                if t.model_provider.as_deref() != Some(r.provider.as_str())
                    || t.model.as_deref() != Some(r.model.as_str())
                {
                    // 真的换了模型 ⇒ 按旧模型选的强度 / 预算一并清掉（见函数注释）。
                    t.effort = None;
                    t.ctx_budget = None;
                }
                t.model_provider = Some(r.provider);
                t.model = Some(r.model);
            }
            None => {
                // 清模型覆盖：跟全局。强度 / 预算的覆盖**保留** —— 它们对全局模型
                // 一样有意义（用户可能就是想给这条会话钉个档）。
                t.model_provider = None;
                t.model = None;
            }
        }
    }
    if let Some(e) = effort {
        // 空串归一成 None（清除）：前端不传空串，这里兜一道，别存进一个说不清的值。
        t.effort = e.filter(|v| !v.trim().is_empty());
    }
    if let Some(b) = ctx_budget {
        t.ctx_budget = b;
    }
    t.updated_at = now();
    save_all(name, &list)?;
    Ok(true)
}

/// 改这条会话在 ACP agent 里某一档配置（`POST /api/threads/acp-model`）。
///
/// `config_id` 是协议里的真实 id（`model` / `thought_level` / `mode` / …）。模型存
/// `acp_model`；思考档存 `acp_effort_value` + `acp_effort_id`（后者记 id，每轮 set 时要用）；
/// 其余档（权限 `mode`、协作 `collaboration_mode` 等）存 `acp_overrides[config_id]`。
/// 双 Option 语义跟 [`set_overrides`] 一致：没带 = 不动；`Some(None)` = 清掉覆盖；
/// `Some(Some(v))` = 钉成 v。返回 `false` = 没这条会话。
pub fn set_acp_config(
    name: &str,
    id: &str,
    config_id: &str,
    value: Option<Option<String>>,
) -> Result<bool> {
    let _g = GATE.lock();
    let mut list = load(name);
    let Some(t) = list.iter_mut().find(|t| t.id == id) else {
        return Ok(false);
    };
    if let Some(v) = value {
        let v = v.filter(|s| !s.trim().is_empty());
        if config_id == "model" {
            t.acp_model = v;
        } else if crate::acp::is_effort_id(config_id) {
            t.acp_effort_value = v;
            t.acp_effort_id = Some(config_id.to_owned());
        } else if let Some(value) = v {
            t.acp_overrides.insert(config_id.to_owned(), value);
        } else {
            t.acp_overrides.remove(config_id);
        }
    }
    t.updated_at = now();
    save_all(name, &list)?;
    Ok(true)
}

/// 兼容旧调用：只改模型那档（保留给已有单测；主路径已改用 `set_acp_config`）。
#[allow(dead_code)]
pub fn set_acp_model(name: &str, id: &str, model: Option<Option<String>>) -> Result<bool> {
    set_acp_config(name, id, "model", model)
}

/// 读这条会话的 ACP 原生 session id（给 `session/load` 用）。
pub fn acp_session_id(name: &str, id: &str) -> Option<String> {
    find(name, id).and_then(|t| t.acp_session_id)
}

/// 落这条会话的 ACP 原生 session id（第一轮 `session/new` 拿到后调用）。
/// 返回 `false` = 没这条会话。
///
/// ⚠️ 跟 `set_cli_session_id` 不同，这里**允许覆盖**：agent 可能因为会话过期 / 被清
///    而给出新 id，硬留在旧 id 上会每轮 `session/load` 失败。谁在跑谁写最新值。
pub fn set_acp_session_id(name: &str, id: &str, session_id: &str) -> Result<bool> {
    let _g = GATE.lock();
    let mut list = load(name);
    let Some(t) = list.iter_mut().find(|t| t.id == id) else {
        return Ok(false);
    };
    t.acp_session_id = Some(session_id.to_owned());
    t.updated_at = now();
    save_all(name, &list)?;
    Ok(true)
}

/// 改标题（用户在界面上双击改）。返回 `false` = 没这条会话。
pub fn rename(name: &str, id: &str, title: &str) -> Result<bool> {
    let title = title.trim();
    if title.is_empty() {
        anyhow::bail!("标题不能为空");
    }
    let _g = GATE.lock();
    let mut list = load(name);
    let Some(t) = list.iter_mut().find(|t| t.id == id) else {
        return Ok(false);
    };
    t.title = title.chars().take(TITLE_MAX).collect();
    t.updated_at = now();
    // 用户自己起的名 ⇒ 以后不再自动重估（`retitle_due` 认这个标记）
    t.manual = true;
    save_all(name, &list)?;
    Ok(true)
}

/// 这一轮**跑完了** ⇒ 给会话盖上「有结果没看」（左栏那颗橙点，见 [`Thread::unread`]）。
///
/// 唯一的调用点是 `Status::finish_run`（三条执行路 + 无人值守 / 定时 / 群派活都从那儿收尾）——
/// 别在 runner 的三条路各写一遍。
///
/// ⚠️ **没有这条会话就一个字都不写**，绝不能在这里把它建回来：首轮就失败、被
///    `runner::discard_failed_first_turn` 收走的场合，会话已经不在了，盖标点复活它 =
///    「失败的新会话又回到左栏」（那正是 discard 要修的问题）。
pub fn mark_unread(name: &str, id: &str) -> Result<bool> {
    let _g = GATE.lock();
    let mut list = load(name);
    let Some(t) = list.iter_mut().find(|t| t.id == id) else {
        return Ok(false);
    };
    if t.unread {
        return Ok(true);
    }
    t.unread = true;
    save_all(name, &list)?;
    Ok(true)
}

/// 人打开了这条会话 ⇒ 橙点消掉。返回 `false` = 本来就没有标（多数时候是这样：
/// 每点一次会话都写一趟盘没道理）。
pub fn mark_read(name: &str, id: &str) -> Result<bool> {
    let _g = GATE.lock();
    let mut list = load(name);
    let Some(t) = list.iter_mut().find(|t| t.id == id) else {
        return Ok(false);
    };
    if !t.unread {
        return Ok(false);
    }
    t.unread = false;
    save_all(name, &list)?;
    Ok(true)
}

/// 删掉一条会话的**元信息**。返回 `false` = 本来就没有它。
///
/// ⚠️ 只删这一行不够：它那几轮记录还在 `history` 里，`thread_id` 又指不到任何会话
///    ⇒ 左栏会按「老记录」把它们画成一条「按目录归组」的假会话（2026-10-18 用户报
///    「删了会话它还在」）。所以删会话 = 这里 + `history::remove_thread`，一个都不能少。
pub fn remove(name: &str, id: &str) -> Result<bool> {
    let _g = GATE.lock();
    let mut list = load(name);
    let before = list.len();
    list.retain(|t| t.id != id);
    if list.len() == before {
        return Ok(false);
    }
    save_all(name, &list)?;
    Ok(true)
}

/// 这条会话现在该不该让模型重估标题。
///
/// 判据：用户没自己改过名（`manual`）+ 轮数是 [`RETITLE_EVERY`] 的整数倍。
/// ⚠️ 第 1 轮不重估 —— 标题本来就是从那一轮的话生成的。
pub fn retitle_due(t: &Thread) -> bool {
    !t.manual && t.turns > 1 && t.turns % RETITLE_EVERY == 0
}

/// 用模型给的标题替换（**自动重估**那条路，调用方是 `ui::run_manual` 里那个后台任务）。
///
/// 返回 `false` = 没写盘：会话不在 / 用户中途自己改过名 / 洗出来是空的 / 跟原来一样。
pub fn retitle(name: &str, id: &str, raw: &str) -> Result<bool> {
    let title = clean_title(raw);
    if title.is_empty() {
        return Ok(false);
    }
    let _g = GATE.lock();
    let mut list = load(name);
    let Some(t) = list.iter_mut().find(|t| t.id == id) else {
        return Ok(false);
    };
    // 模型回话这几秒里用户可能自己改过名 ⇒ 让他的留着
    if t.manual || t.title == title {
        return Ok(false);
    }
    t.title = title;
    t.updated_at = now();
    save_all(name, &list)?;
    Ok(true)
}

/// 把模型吐的标题洗成能上界面的样子：取第一行、剥掉引号 / 书名号 / 句号、按 `TITLE_MAX` 截断。
pub fn clean_title(raw: &str) -> String {
    let first = raw
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let s = first.trim_matches(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '"' | '\''
                    | '“'
                    | '”'
                    | '‘'
                    | '’'
                    | '「'
                    | '」'
                    | '《'
                    | '》'
                    | '。'
                    | '，'
                    | ','
                    | '.'
                    | '：'
                    | ':'
            )
    });
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= TITLE_MAX {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out.trim().to_owned()
}

/// 从第一条用户消息生成会话标题。
///
/// ⚠️ 故意**不调模型**：这一刻用户正等着回话，多一次请求就是多一秒空白，
///    而且首条消息本身就写着主题（"修复登录超时"）。要更准的标题，
///    走 `rename`（用户改）或以后再加「聊过若干轮后重估」。
pub fn title_from_prompt(prompt: &str) -> String {
    let first = prompt
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let mut s = first.trim();
    // 客套前缀：去掉以后剩下的才是主题（"帮我看看登录超时" ⇒ "看看登录超时"）。
    for p in [
        "可以帮我",
        "能不能帮我",
        "你帮我",
        "帮我",
        "帮忙",
        "请你",
        "请",
        "麻烦你",
        "麻烦",
        "我需要你",
        "我想让你",
        "我要你",
    ] {
        if let Some(rest) = s.strip_prefix(p) {
            s = rest.trim_start();
            break;
        }
    }
    // 前缀后面常常紧跟一个标点（"帮我：看看…"），一并吃掉。
    let s = s
        .trim_start_matches(|c: char| {
            c.is_whitespace() || matches!(c, '，' | ',' | '：' | ':' | '、')
        })
        .trim();
    if s.is_empty() {
        return TITLE_FALLBACK.to_owned();
    }
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= TITLE_MAX {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ACP 会话模型的读写：双 Option 语义 + 跟内置助手 model 字段互不影响。
    #[test]
    fn acp_model_is_per_thread_and_independent_of_builtin_model() {
        let conn = "acp-model-测试";
        let _ = std::fs::remove_file(file_for(conn));
        let t = ensure(conn, "t-acp", None, "ACP 会话", None).expect("造会话");
        assert_eq!(t.acp_model, None, "新建会话默认没有 ACP 模型覆盖");

        // 钉成某模型
        assert!(set_acp_model(conn, "t-acp", Some(Some("opencode/big-pickle".to_owned()))).unwrap());
        let got = find(conn, "t-acp").unwrap();
        assert_eq!(got.acp_model.as_deref(), Some("opencode/big-pickle"));
        assert_eq!(got.model, None, "ACP 模型不该写进内置助手的 model 字段");

        // 没带 = 不动
        assert!(set_acp_model(conn, "t-acp", None).unwrap());
        assert_eq!(find(conn, "t-acp").unwrap().acp_model.as_deref(), Some("opencode/big-pickle"));

        // Some(None) = 清掉
        assert!(set_acp_model(conn, "t-acp", Some(None)).unwrap());
        assert_eq!(find(conn, "t-acp").unwrap().acp_model, None);
        let _ = std::fs::remove_file(file_for(conn));
    }

    /// ACP 思考档：存 value + 真实 configId，与模型互不影响。
    #[test]
    fn acp_effort_stores_value_and_real_config_id() {
        let conn = "acp-effort-测试";
        let _ = std::fs::remove_file(file_for(conn));
        ensure(conn, "t-eff", None, "ACP 思考档", None).expect("造会话");
        assert_eq!(find(conn, "t-eff").unwrap().acp_effort_value, None);

        // agent 报的 id 是 thought_level，value 是 high —— id 要原样记下供每轮 set 用。
        assert!(set_acp_config(conn, "t-eff", "thought_level", Some(Some("high".to_owned()))).unwrap());
        let got = find(conn, "t-eff").unwrap();
        assert_eq!(got.acp_effort_value.as_deref(), Some("high"));
        assert_eq!(got.acp_effort_id.as_deref(), Some("thought_level"));
        assert_eq!(got.acp_model, None, "思考档不该写进 acp_model");

        // 清掉覆盖：value 空，id 留着无妨（下一轮 overrides 要 value+id 都有才发）。
        assert!(set_acp_config(conn, "t-eff", "thought_level", Some(None)).unwrap());
        let got = find(conn, "t-eff").unwrap();
        assert_eq!(got.acp_effort_value, None);
        let _ = std::fs::remove_file(file_for(conn));
    }

    /// ACP 权限 / 协作档：存通用 map（configId -> value），与 model/effort 互不影响。
    #[test]
    fn acp_other_configs_store_in_overrides_map() {
        let conn = "acp-cfg-测试";
        let _ = std::fs::remove_file(file_for(conn));
        ensure(conn, "t-cfg", None, "ACP 其它档", None).expect("造会话");

        // codex 权限档 mode -> agent-full-access，协作档 collaboration_mode -> plan
        assert!(set_acp_config(conn, "t-cfg", "mode", Some(Some("agent-full-access".to_owned()))).unwrap());
        assert!(set_acp_config(conn, "t-cfg", "collaboration_mode", Some(Some("plan".to_owned()))).unwrap());
        let got = find(conn, "t-cfg").unwrap();
        assert_eq!(got.acp_overrides.get("mode").map(String::as_str), Some("agent-full-access"));
        assert_eq!(got.acp_overrides.get("collaboration_mode").map(String::as_str), Some("plan"));
        assert_eq!(got.acp_model, None, "权限档不该写进 acp_model");
        assert_eq!(got.acp_effort_value, None, "权限档不该写进 acp_effort");

        // Some(None) = 清掉这一档，其它档保留
        assert!(set_acp_config(conn, "t-cfg", "mode", Some(None)).unwrap());
        let got = find(conn, "t-cfg").unwrap();
        assert_eq!(got.acp_overrides.get("mode"), None);
        assert_eq!(got.acp_overrides.get("collaboration_mode").map(String::as_str), Some("plan"));
        let _ = std::fs::remove_file(file_for(conn));
    }

    /// ACP 原生 session id：可写可读、允许刷新、跟 PTY 的 cli_session_id 互不影响。
    #[test]
    fn acp_session_id_is_stored_and_independent_of_cli_session_id() {
        let conn = "acp-sid-测试";
        let _ = std::fs::remove_file(file_for(conn));
        let t = ensure(conn, "t-acp-sid", None, "ACP 会话", None).expect("造会话");
        assert_eq!(t.acp_session_id, None, "新建会话默认没有 ACP session id");
        assert_eq!(acp_session_id(conn, "t-acp-sid"), None);

        // 首轮 new 拿到 id → 落库
        assert!(set_acp_session_id(conn, "t-acp-sid", "ses_abc").unwrap());
        assert_eq!(acp_session_id(conn, "t-acp-sid").as_deref(), Some("ses_abc"));

        // 允许覆盖（agent 换了 id 时能以最新为准）
        assert!(set_acp_session_id(conn, "t-acp-sid", "ses_def").unwrap());
        assert_eq!(acp_session_id(conn, "t-acp-sid").as_deref(), Some("ses_def"));

        assert_eq!(acp_session_id(conn, "t-acp-sid").as_deref(), Some("ses_def"));

        // 不存在的会话返回 false / None
        assert!(!set_acp_session_id(conn, "nope", "ses_x").unwrap());
        assert_eq!(acp_session_id(conn, "nope"), None);
        let _ = std::fs::remove_file(file_for(conn));
    }

    /// 会话内切换 agent：换 client，同时清掉旧 agent 的私有状态；会话身份 / 标题 / 内置模型档位不动。
    #[test]
    fn switch_client_clears_agent_bound_state_but_keeps_the_thread() {
        let conn = "switch-client-测试";
        let _ = std::fs::remove_file(file_for(conn));
        let mut t = ensure(conn, "t-switch", None, "切 agent 的会话", Some("opencode")).expect("造会话");
        // 塞满旧 agent 的私有状态
        t.acp_session_id = Some("ses_old".to_owned());
        t.acp_model = Some("opencode/big-pickle".to_owned());
        t.acp_effort_value = Some("high".to_owned());
        t.acp_effort_id = Some("thought_level".to_owned());
        t.acp_overrides.insert("mode".to_owned(), "agent-full-access".to_owned());
        t.cli_session_id = Some("ses_cli".to_owned());
        t.cli_client = Some("opencode".to_owned());
        // 内置助手侧的档位与 title 不该被动
        t.model = Some("gpt-x".to_owned());
        {
            let _g = GATE.lock();
            let mut list = load(conn);
            if let Some(x) = list.iter_mut().find(|x| x.id == "t-switch") {
                *x = t;
            }
            save_all(conn, &list).unwrap();
        }

        assert!(switch_client(conn, "t-switch", "kimi-code").unwrap());
        let after = find(conn, "t-switch").unwrap();
        assert_eq!(after.client.as_deref(), Some("kimi-code"));
        assert_eq!(after.title, "切 agent 的会话");
        assert_eq!(after.acp_session_id, None, "旧 agent 的 session id 必须清掉");
        assert_eq!(after.acp_model, None);
        assert_eq!(after.acp_effort_value, None);
        assert_eq!(after.acp_effort_id, None);
        assert!(after.acp_overrides.is_empty());
        assert_eq!(after.cli_session_id, None);
        assert_eq!(after.cli_client, None);
        assert_eq!(after.model.as_deref(), Some("gpt-x"), "内置模型档位不动");

        // 幂等：换成同一个 client 什么都不动
        assert!(switch_client(conn, "t-switch", "kimi-code").unwrap());
        assert!(!switch_client(conn, "nope", "codex").unwrap());
        let _ = std::fs::remove_file(file_for(conn));
    }

    /// 左栏只放「用户自己的会话」：系统派生出来的那两种各有入口，都不进来。
    ///
    /// ⚠️ 无人值守**必须留在左栏**（2026-10-23 用户）：它绑的是用户自己挑的普通会话。
    #[test]
    fn left_bar_hides_only_derived_threads() {
        let mut jobs = HashSet::new();
        jobs.insert("0199c8f0-1111-7000-8000-000000000001".to_owned());

        assert!(
            is_automation_thread("0199c8f0-1111-7000-8000-000000000001", &jobs),
            "定时任务专属会话（被 job 占着）"
        );
        assert!(
            is_automation_thread("im-0123456789abcdef", &jobs),
            "群机器人的会话"
        );
        // 用户自己建的（uuid v7）要留着 —— 无人值守的承接会话就是这种
        assert!(!is_automation_thread(
            "0199c8f0-2222-7000-8000-000000000002",
            &jobs
        ));
        // 没有定时任务时，uuid 也不能被误剔
        assert!(!is_automation_thread(
            "0199c8f0-1111-7000-8000-000000000001",
            &HashSet::new()
        ));
    }

    /// 连接改名 = 会话文件跟着搬。不搬的话改名之后左栏空空如也
    /// （2026-10-26 用户：「改连接名（其实并没有换连接），然后所有会话都消失？这个问题很大呀」）。
    #[test]
    fn renaming_a_connection_carries_the_thread_file() {
        // 用带前缀的名字，免得跟别的测试抢同一份文件（测试共用一份临时目录）
        let old = "改名测试-老";
        let new = "改名测试-新";
        let _ = std::fs::remove_file(file_for(old));
        let _ = std::fs::remove_file(file_for(new));
        ensure(old, "t1", None, "会话标题", None).expect("先造一份老名字下的会话");

        assert!(
            migrate_connection(old, new),
            "老文件在、新文件没有 ⇒ 应该搬"
        );
        assert_eq!(load(new).len(), 1, "搬过去之后新名字下就读得到");
        assert!(!file_for(old).exists(), "老文件要搬走，不能留一份");

        // 目标已经有会话 ⇒ 一个字节都不许动（覆盖 = 丢数据）
        ensure(old, "t2", None, "另一条", None).expect("再造一份老名字下的会话");
        assert!(!migrate_connection(old, new), "目标已存在 ⇒ 不搬");
        assert_eq!(load(new).len(), 1, "新名字下的会话没被冲掉");

        let _ = std::fs::remove_file(file_for(old));
        let _ = std::fs::remove_file(file_for(new));
    }

    #[test]
    fn title_drops_polite_prefix() {
        assert_eq!(title_from_prompt("帮我看看登录超时"), "看看登录超时");
        assert_eq!(
            title_from_prompt("麻烦你：修复一下重试逻辑"),
            "修复一下重试逻辑"
        );
        assert_eq!(
            title_from_prompt("  请你 把构建脚本改成一键  "),
            "把构建脚本改成一键"
        );
    }

    #[test]
    fn title_takes_first_line_only() {
        assert_eq!(
            title_from_prompt("修复登录超时\n\n第二段细节不该进标题"),
            "修复登录超时"
        );
    }

    #[test]
    fn title_is_capped_with_ellipsis() {
        let long = "一".repeat(TITLE_MAX + 10);
        let t = title_from_prompt(&long);
        assert_eq!(t.chars().count(), TITLE_MAX + 1, "超出要截断并加省略号");
        assert!(t.ends_with('…'));
        // 正好等于上限时不加省略号
        let exact = "二".repeat(TITLE_MAX);
        assert_eq!(title_from_prompt(&exact), exact);
    }

    #[test]
    fn blank_prompt_falls_back() {
        assert_eq!(title_from_prompt("   \n\t "), TITLE_FALLBACK);
        assert_eq!(title_from_prompt("帮我"), TITLE_FALLBACK);
    }

    #[test]
    fn ensure_is_idempotent_and_keeps_user_title() {
        let conn = format!("threads-test-{}", std::process::id());
        let a = ensure(&conn, "t1", Some("/tmp"), "帮我修登录", Some("assistant")).expect("建会话");
        assert_eq!(a.title, "修登录");
        assert_eq!(a.workdir.as_deref(), Some("/tmp"));
        assert_eq!(a.client.as_deref(), Some("assistant"));

        // 第二次：只推 updated_at，标题不跟着新消息变；workdir/client 也不被覆盖（锁定语义）
        let b = ensure(
            &conn,
            "t1",
            Some("/tmp"),
            "完全不同的另一件事",
            Some("opencode"),
        )
        .expect("再来一条");
        assert_eq!(b.title, "修登录", "已存在的会话标题不该被后续消息冲掉");
        assert_eq!(
            b.client.as_deref(),
            Some("assistant"),
            "客户端跟着会话走，落库后不许改"
        );
        assert_eq!(b.created_at, a.created_at);

        // 用户改名后，再发消息也不会被冲掉
        assert!(rename(&conn, "t1", "登录超时排查").expect("改名"));
        let c = ensure(&conn, "t1", Some("/tmp"), "又一句话", None).expect("再发");
        assert_eq!(c.title, "登录超时排查");

        assert_eq!(load(&conn).len(), 1, "同一个 id 只该有一条");
        let _ = std::fs::remove_file(file_for(&conn));
    }

    /// 轮数每次发消息 +1；节拍到了才重估，用户改过名就再也不重估。
    #[test]
    fn retitle_cadence_follows_turns_and_stops_after_manual_rename() {
        let conn = format!("threads-test-cadence-{}", std::process::id());
        let mut t = ensure(&conn, "t1", Some("/tmp"), "帮我修登录", None).expect("建会话");
        assert_eq!(t.turns, 1);
        assert!(!retitle_due(&t), "第一轮不该重估 —— 标题就是从它来的");

        t = ensure(&conn, "t1", Some("/tmp"), "看看构建", None).expect("第 2 轮");
        assert_eq!(t.turns, 2);
        assert!(!retitle_due(&t), "{} 轮才重估一次", RETITLE_EVERY);

        t = ensure(&conn, "t1", Some("/tmp"), "再跑一遍测试", None).expect("第 3 轮");
        assert_eq!(t.turns, 3);
        assert!(retitle_due(&t), "第 {} 轮该重估了", RETITLE_EVERY);

        // 自动重估：写盘、标题换掉
        assert!(retitle(&conn, "t1", "\u{300c}构建提速\u{300d}。").expect("重估"));
        let got = load(&conn)
            .into_iter()
            .find(|x| x.id == "t1")
            .expect("还在");
        assert_eq!(got.title, "构建提速", "引号书名号句号都要洗掉");
        assert!(!got.manual, "自动重估不该把会话标成「用户改过名」");

        // 用户自己改名 ⇒ 打上 manual，之后到点也不重估
        assert!(rename(&conn, "t1", "我的名字").expect("改名"));
        let got = load(&conn)
            .into_iter()
            .find(|x| x.id == "t1")
            .expect("还在");
        assert!(got.manual);
        ensure(&conn, "t1", Some("/tmp"), "第 4 轮", None).expect("第 4 轮");
        ensure(&conn, "t1", Some("/tmp"), "第 5 轮", None).expect("第 5 轮");
        let t = ensure(&conn, "t1", Some("/tmp"), "第 6 轮", None).expect("第 6 轮");
        assert!(!retitle_due(&t), "用户改过名就不再自动重估");
        assert!(!retitle(&conn, "t1", "模型想说啥").expect("不该报错"));
        assert_eq!(
            load(&conn)
                .into_iter()
                .find(|x| x.id == "t1")
                .unwrap()
                .title,
            "我的名字",
            "用户的名字不能被自动重估冲掉"
        );
        let _ = std::fs::remove_file(file_for(&conn));
    }

    #[test]
    fn clean_title_takes_first_line_and_caps() {
        assert_eq!(clean_title("  修复登录超时  "), "修复登录超时");
        assert_eq!(clean_title("「登录超时排查」"), "登录超时排查");
        assert_eq!(clean_title("第一行\n第二行"), "第一行");
        assert_eq!(clean_title("   \n  "), "");
        let long = "一".repeat(TITLE_MAX + 5);
        assert_eq!(clean_title(&long).chars().count(), TITLE_MAX + 1);
    }

    /// 删会话只摘这一条，别的会话一条不动；没这条就返回 `false`（界面据此说「它已经不在了」）。
    #[test]
    fn remove_drops_only_that_thread() {
        let conn = format!("threads-test-remove-{}", std::process::id());
        ensure(&conn, "t1", Some("/tmp"), "修登录", None).expect("建 t1");
        ensure(&conn, "t2", Some("/tmp"), "看看构建", None).expect("建 t2");

        assert!(remove(&conn, "t1").expect("删 t1"));
        let left: Vec<String> = load(&conn).into_iter().map(|t| t.id).collect();
        assert_eq!(left, ["t2"], "别的会话不能被连坐");

        assert!(
            !remove(&conn, "t1").expect("再删一次"),
            "已经没有了 ⇒ false"
        );
        assert_eq!(load(&conn).len(), 1, "删不到不该动文件");
        let _ = std::fs::remove_file(file_for(&conn));
    }

    #[test]
    fn rename_unknown_thread_reports_false() {
        let conn = format!("threads-test-miss-{}", std::process::id());
        assert!(!rename(&conn, "nope", "随便").expect("改名不该报错"));
    }

}
