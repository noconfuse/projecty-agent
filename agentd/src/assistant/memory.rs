//! 内置助手的记忆分两层：**会话记忆**跟着这条会话走，**连接记忆**跟着这个身份走。
//!
//! - **会话记忆**：`<状态目录>/memory/<连接名>/sessions/<会话 id>.md`
//!   左栏每一条会话各自一份，换会话就看不到上一条会话攒的东西。会话本身就是短期的，
//!   所以它只有**一份文件**，不再分「当天记录 / 长期记忆」两层。
//! - **连接记忆**：`<状态目录>/memory/<连接名>/`（一个连接一个目录，设置页的「打开目录」
//!   打开的就是它）—— 里面 `MEMORY.md` 是核心（每轮注入）、`topics/` 是按需读的主题卡、
//!   `daily/YYYY-MM-DD.md` 是当天素材。同一个连接下所有会话共用；一条会话里攒出来、
//!   以后还管用的结论，由 `organize_memory` 合并上来。老版本的 `memory/<连接名>.md`
//!   第一次被用到时自动搬进这个目录。
//!
//! ## 核心 / 主题 / 素材 三层
//!
//! 这套分层参考了 Claude Code 的 `CLAUDE.md`（小而精的常驻索引 + 按需读的子文件）、
//! Letta/MemGPT 的 core memory（有固定预算，压力到了就整理）、Mem0 的写入时去重：
//!
//! - **核心**（连接 `MEMORY.md` / 会话文件）：每轮**整段注入**，所以有硬预算
//!   （[`CORE_HARD_LIMIT`] 字）。只放「每轮都该知道」的长期约定、环境坑、偏好。
//! - **主题**（`topics/<名字>.md`）：**不注入**，需要细节时 `read_memory(topic="…")` 现取。
//!   核心超预算就把细节挪进来 —— 「精简」是结构性的，不靠模型自己想起来。
//! - **素材**（`daily/YYYY-MM-DD.md`）：`write_memory` 追加的原始流水，不进提示；
//!   `organize_memory` 把它合并进核心 / 主题，原始记录保留（要追溯时还能翻）。
//!
//! 三种形态各归其位：**一套做法去技能**（按场景触发、跟目录走）、**一条事实的展开去主题卡**
//! （跟连接走、按需要）、**未整理的流水留在 daily**。核心只是索引，不是唯一的库。
//!
//! `write_memory` 只追加素材（完全重复的自动跳过）；`organize_memory` 才重写核心 + 主题。
//! 核心到软阈值就提醒整理，到硬上限拒绝再写；注入另按模型上下文窗口限流。
//!
//! 两层的开关在 `[assistant.memory]`：关掉的一层既不注入，也不注册可写工具。

use std::path::{Path, PathBuf};
use std::sync::{Mutex as SyncMutex, OnceLock};
use tokio::sync::{Mutex, MutexGuard};

/// 连接改名来自同步的保存配置回调，不能对 tokio Mutex 调 `blocking_lock()`：
/// 在 Tokio 当前线程里那会直接 panic。这里只做同目录 rename，用一把独立的同步短锁；
/// 长期记忆的异步读改写仍走下面的 `write_gate()`，两种锁不交叉等待。
fn rename_gate() -> &'static SyncMutex<()> {
    static GATE: OnceLock<SyncMutex<()>> = OnceLock::new();
    GATE.get_or_init(|| SyncMutex::new(()))
}

use rig::message::ToolName;
use rig::tool::{DynamicTool, ToolExecutionError, ToolOutput};
use serde::Serialize;
use serde_json::{Value, json};

use super::local;
use super::prompts;

/// 核心记忆（连接 `MEMORY.md` / 会话文件）：会被**整段注入**，所以按「看得见」的量定上限。
/// 软阈值 = 该整理了；硬上限 = 不再接受新正文。
pub const CORE_SOFT_LIMIT: usize = 2_400;
pub const CORE_HARD_LIMIT: usize = 3_000;
/// 主题卡不注入、按需读，单张可以比核心长一些。
pub const TOPIC_SOFT_LIMIT: usize = 2_400;
pub const TOPIC_HARD_LIMIT: usize = 4_000;
/// 会话记忆：这条会话的临时底稿，跟核心一个口径（它也会被整段注入）。
pub const SESSION_SOFT_LIMIT: usize = 2_400;
pub const SESSION_HARD_LIMIT: usize = 3_000;
const MEMORY_WRITE_MAX: usize = 1_000;
const DAILY_HARD_LIMIT: usize = 32_000;
const DAILY_LIST_MAX: usize = 90;
const DAILY_READ_MAX: usize = 48_000;
/// 每轮注入记忆的 token 预算上限（窗口的 1/16，夹在 800..8000）。
/// 8000 ≈ 两段 3000 字的核心 + 主题清单，够放下「该看见的东西」。
const INJECTION_MAX_TOKENS: usize = 8_000;
const INJECTION_MIN_TOKENS: usize = 800;
/// 主题卡一次注入/读取的清单里最多列这么多行（防止清单本身吃掉预算）。
const TOPIC_LIST_MAX: usize = 40;

/// 记忆的两层。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryScope {
    /// 这条会话自己攒的（按 `thread_id` 分文件）。
    Session,
    /// 这个连接（一个身份）攒的，跨会话共用。
    Connection,
}

impl MemoryScope {
    pub fn parse(raw: &str) -> Result<Self, ToolExecutionError> {
        match raw.trim() {
            "session" => Ok(Self::Session),
            "connection" => Ok(Self::Connection),
            _ => Err(ToolExecutionError::invalid_args(
                "scope 只能是 session（这条会话）或 connection（这个连接）",
            )),
        }
    }

    /// 说人话的范围名，进工具返回和注入小标题。
    fn label(self) -> &'static str {
        match self {
            Self::Session => "会话",
            Self::Connection => "连接",
        }
    }
}

/// 一轮执行里可用的记忆层。工具注册和注入都用它，避免两处判断漂移。
#[derive(Debug, Clone, Copy)]
pub struct MemoryAccess {
    pub session: bool,
    pub connection: bool,
}

impl MemoryAccess {
    pub fn any(self) -> bool {
        self.session || self.connection
    }

    fn enabled(self, scope: MemoryScope) -> bool {
        match scope {
            MemoryScope::Session => self.session,
            MemoryScope::Connection => self.connection,
        }
    }

    /// 模型没写 `scope` 时落在哪层：先会话、再连接。
    ///
    /// 会话是默认工作区 —— 一条会话里冒出来的东西先记在它自己名下，值得长期留的
    /// 再显式写 `scope="connection"`（或整理时合并上去）。
    fn default_scope(self) -> Option<MemoryScope> {
        if self.session {
            Some(MemoryScope::Session)
        } else if self.connection {
            Some(MemoryScope::Connection)
        } else {
            None
        }
    }
}

/// 本进程的写闸。agentd 可能有手动对话、群聊、定时任务同时往一个连接里写；读-改-写
/// 与临时文件名都必须经过它。跨进程不假装提供事务：文件是 agentd 自己的状态。
fn write_gate() -> &'static Mutex<()> {
    static GATE: OnceLock<Mutex<()>> = OnceLock::new();
    GATE.get_or_init(|| Mutex::new(()))
}

async fn lock_writes() -> MutexGuard<'static, ()> {
    write_gate().lock().await
}

/// 连接的长期记忆（跨会话共用），就放在这个连接自己的目录里。
///
/// 一个连接一个目录：`MEMORY.md`（长期）+ `daily/`（当天素材）+ `sessions/`（各条会话）。
/// 设置页的「打开目录」打开的就是这个目录，所以长期记忆必须在自己目录里，
/// 否则用户点开只看到 daily / sessions，会以为长期记忆丢了。
pub fn memory_path(conn_name: &str) -> PathBuf {
    conn_dir(conn_name).join("MEMORY.md")
}

/// 老版本把长期记忆直接摊在 `memory/<连接名>.md`；第一次用到时搬进连接目录。
fn legacy_memory_path(conn_name: &str) -> PathBuf {
    crate::projecty_dir()
        .join("memory")
        .join(format!("{}.md", safe_name(conn_name)))
}

/// 把老布局（`memory/<连接名>.md`）搬进 `memory/<连接名>/MEMORY.md`。
///
/// 幂等：目标已存在就什么都不做；同一文件系统内 `rename` 不复制内容，不会拖慢启动。
async fn ensure_layout(conn_name: &str) -> Result<(), ToolExecutionError> {
    let dir = conn_dir(conn_name);
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| ToolExecutionError::other(format!("建不了记忆目录 {}：{e}", dir.display())))?;
    let old = legacy_memory_path(conn_name);
    let new = memory_path(conn_name);
    if !old.exists() || new.exists() {
        return Ok(());
    }
    tokio::fs::rename(&old, &new).await.map_err(|e| {
        ToolExecutionError::other(format!(
            "把旧记忆 {} 搬进 {} 失败：{e}",
            old.display(),
            new.display()
        ))
    })?;
    // `.bak` 一起搬：否则旧备份永远留在 memory/ 根下，看起来像另一份记忆。
    let old_bak = old.with_extension("md.bak");
    if old_bak.exists() {
        let _ = tokio::fs::rename(&old_bak, new.with_extension("md.bak")).await;
    }
    Ok(())
}

/// 某个连接的状态目录：`memory/<连接名>/`（下面挂 `daily/` 和 `sessions/`）。
fn conn_dir(conn_name: &str) -> PathBuf {
    crate::projecty_dir()
        .join("memory")
        .join(safe_name(conn_name))
}

/// 一条会话自己的记忆文件。
pub fn session_memory_path(conn_name: &str, thread_id: &str) -> PathBuf {
    conn_dir(conn_name)
        .join("sessions")
        .join(format!("{}.md", safe_name(thread_id)))
}

/// 连接记忆的当天素材目录。
fn daily_dir(conn_name: &str) -> PathBuf {
    conn_dir(conn_name).join("daily")
}

/// 主题卡目录：不注入、按需读（`read_memory(topic="…")`）。
fn topics_dir(conn_name: &str) -> PathBuf {
    conn_dir(conn_name).join("topics")
}

/// 主题名 → 文件路径。名字就是文件名（中文保留），所以必须先挡住路径分隔符和 `..`。
fn topic_path(conn_name: &str, name: &str) -> Result<PathBuf, ToolExecutionError> {
    let raw = name.trim();
    if raw.is_empty() {
        return Err(ToolExecutionError::invalid_args("主题名不能是空的"));
    }
    if raw.chars().count() > 64 {
        return Err(ToolExecutionError::invalid_args("主题名最多 64 字"));
    }
    if raw == "." || raw == ".." || raw.contains('/') || raw.contains('\\') {
        return Err(ToolExecutionError::invalid_args(
            "主题名不能带路径分隔符，也不能是 . / ..",
        ));
    }
    Ok(topics_dir(conn_name).join(format!("{}.md", safe_name(raw))))
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct TopicEntry {
    pub name: String,
    pub chars: usize,
}

/// 主题卡清单（只列名字和字数，不读正文）。
async fn list_topics(conn_name: &str) -> Vec<TopicEntry> {
    let dir = topics_dir(conn_name);
    let mut rd = match tokio::fs::read_dir(&dir).await {
        Ok(rd) => rd,
        Err(_) => return Vec::new(),
    };
    let mut out = Vec::new();
    while let Ok(Some(ent)) = rd.next_entry().await {
        let name = ent.file_name().to_string_lossy().to_string();
        let Some(stem) = name.strip_suffix(".md") else {
            continue;
        };
        if stem.is_empty() || !ent.file_type().await.map(|t| t.is_file()).unwrap_or(false) {
            continue;
        }
        let chars = read_text(&ent.path())
            .await
            .map(|t| t.chars().count())
            .unwrap_or(0);
        out.push(TopicEntry {
            name: stem.to_owned(),
            chars,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

fn valid_date(date: &str) -> bool {
    chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .map(|d| d.format("%Y-%m-%d").to_string() == date)
        .unwrap_or(false)
}

/// 连接名 / 会话 id → 文件名：中文保留，路径分隔符等不安全字符替换；不能让 `../` 越出 memory。
fn safe_name(conn: &str) -> String {
    let cleaned: String = conn
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '-' | '_' | '.') || (c as u32) > 0x2E80 {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = if cleaned.trim_matches('.').is_empty() {
        format!("_{cleaned}")
    } else {
        cleaned
    };
    let out: String = cleaned.chars().take(64).collect();
    if out.is_empty() {
        "conn".to_owned()
    } else {
        out
    }
}

/// 会话记忆必须知道是哪条会话；拿不到就直说，别落到别人的文件上。
fn require_thread(thread_id: Option<&str>) -> Result<&str, ToolExecutionError> {
    thread_id
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| {
            ToolExecutionError::invalid_args(
                "这条会话还没有会话 id，写不了会话记忆；要留长期约定请用 scope=\"connection\"",
            )
        })
}

fn scope_path(
    conn_name: &str,
    thread_id: Option<&str>,
    scope: MemoryScope,
) -> Result<PathBuf, ToolExecutionError> {
    match scope {
        MemoryScope::Connection => Ok(memory_path(conn_name)),
        MemoryScope::Session => Ok(session_memory_path(conn_name, require_thread(thread_id)?)),
    }
}

/// 只有连接记忆有「按天的原始记录」；会话记忆就一份文件。
fn daily_dir_for(conn_name: &str, scope: MemoryScope) -> Option<PathBuf> {
    match scope {
        MemoryScope::Connection => Some(daily_dir(conn_name)),
        MemoryScope::Session => None,
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DailyEntry {
    pub date: String,
    pub chars: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct MemoryInfo {
    pub connection: String,
    pub content: String,
    pub chars: usize,
    pub soft_limit: usize,
    pub hard_limit: usize,
    pub needs_compaction: bool,
    pub daily: Vec<DailyEntry>,
    /// 连接记忆的主题卡清单（会话记忆没有这一层，永远是空的）。
    pub topics: Vec<TopicEntry>,
}

/// 每层的「软阈值 / 硬上限」—— 别在别处各写一份数字。
fn caps(scope: MemoryScope) -> (usize, usize) {
    match scope {
        MemoryScope::Session => (SESSION_SOFT_LIMIT, SESSION_HARD_LIMIT),
        MemoryScope::Connection => (CORE_SOFT_LIMIT, CORE_HARD_LIMIT),
    }
}

async fn read_text(path: &Path) -> Result<String, ToolExecutionError> {
    match tokio::fs::read_to_string(path).await {
        Ok(s) => Ok(s),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(ToolExecutionError::other(format!(
            "读不了记忆文件 {}：{e}",
            path.display()
        ))),
    }
}

/// 确保这个范围的记忆**目录**存在，返回目录（设置页「打开目录」用）。
///
/// 只建目录、不预建文件：设置是**配置界面**，用户来这里只是想看看文件长什么样。
///   · 连接记忆 → `memory/<连接名>/`（MEMORY.md / daily / sessions 都在里面）
///   · 会话记忆 → `memory/<连接名>/sessions/`（每条会话一份 `<会话 id>.md`）
///
/// ⚠️ 会话记忆这里**不要求会话 id** —— 配置界面没有「当前会话」这回事，不该逼用户
///    先在左边栏选一条会话；`sessions/` 本来就是所有会话共用的那一层。
pub async fn ensure_dir(
    conn_name: &str,
    scope: MemoryScope,
) -> Result<PathBuf, ToolExecutionError> {
    if conn_name.trim().is_empty() {
        return Err(ToolExecutionError::invalid_args("连接名不能是空的"));
    }
    ensure_layout(conn_name).await?;
    let dir = match scope {
        MemoryScope::Session => conn_dir(conn_name).join("sessions"),
        MemoryScope::Connection => conn_dir(conn_name),
    };
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| ToolExecutionError::other(format!("建不了记忆目录 {}：{e}", dir.display())))?;
    Ok(dir)
}

/// 每日文件只列日期和大小；正文按需读，避免打开设置就把多年历史全拉进浏览器。
async fn daily_entries_for_scope(
    conn_name: &str,
    scope: MemoryScope,
) -> Result<Vec<DailyEntry>, ToolExecutionError> {
    let Some(dir) = daily_dir_for(conn_name, scope) else {
        return Ok(Vec::new());
    };
    let mut rd = match tokio::fs::read_dir(&dir).await {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(ToolExecutionError::other(format!(
                "读不了每日记忆目录 {}：{e}",
                dir.display()
            )));
        }
    };
    let mut out = Vec::new();
    while let Some(ent) = rd
        .next_entry()
        .await
        .map_err(|e| ToolExecutionError::other(format!("读每日记忆目录失败：{e}")))?
    {
        let name = ent.file_name().to_string_lossy().to_string();
        let Some(date) = name.strip_suffix(".md").filter(|d| valid_date(d)) else {
            continue;
        };
        if !ent.file_type().await.map(|t| t.is_file()).unwrap_or(false) {
            continue;
        }
        let content = read_text(&ent.path()).await?;
        out.push(DailyEntry {
            date: date.to_owned(),
            chars: content.chars().count(),
        });
    }
    out.sort_by(|a, b| b.date.cmp(&a.date));
    out.truncate(DAILY_LIST_MAX);
    Ok(out)
}

#[cfg(test)]
pub async fn daily_entries(conn_name: &str) -> Result<Vec<DailyEntry>, ToolExecutionError> {
    daily_entries_for_scope(conn_name, MemoryScope::Connection).await
}

async fn read_daily_for_scope(
    conn_name: &str,
    date: &str,
    scope: MemoryScope,
) -> Result<String, ToolExecutionError> {
    if !valid_date(date) {
        return Err(ToolExecutionError::invalid_args("日期格式应为 YYYY-MM-DD"));
    }
    let Some(dir) = daily_dir_for(conn_name, scope) else {
        return Err(ToolExecutionError::invalid_args(
            "会话记忆没有按天的原始记录，只有一份会话文件",
        ));
    };
    let content = read_text(&dir.join(format!("{date}.md"))).await?;
    if content.chars().count() > DAILY_READ_MAX {
        return Err(ToolExecutionError::other(
            "这一天的记忆过大，请先用助手整理",
        ));
    }
    Ok(content)
}

pub async fn read_daily(conn_name: &str, date: &str) -> Result<String, ToolExecutionError> {
    read_daily_for_scope(conn_name, date, MemoryScope::Connection).await
}

async fn info_for_scope(
    conn_name: &str,
    thread_id: Option<&str>,
    scope: MemoryScope,
) -> Result<MemoryInfo, ToolExecutionError> {
    let _ = ensure_layout(conn_name).await;
    let content = read_text(&scope_path(conn_name, thread_id, scope)?).await?;
    let chars = content.chars().count();
    let (soft_limit, hard_limit) = caps(scope);
    Ok(MemoryInfo {
        connection: match scope {
            MemoryScope::Connection => conn_name.to_owned(),
            MemoryScope::Session => thread_id.unwrap_or_default().to_owned(),
        },
        content,
        chars,
        soft_limit,
        hard_limit,
        needs_compaction: chars >= soft_limit,
        daily: daily_entries_for_scope(conn_name, scope).await?,
        topics: match scope {
            MemoryScope::Connection => list_topics(conn_name).await,
            MemoryScope::Session => Vec::new(),
        },
    })
}

pub async fn info(conn_name: &str) -> Result<MemoryInfo, ToolExecutionError> {
    info_for_scope(conn_name, None, MemoryScope::Connection).await
}

/// 原子写一个记忆文件：先备份 `.bak`，再写临时文件 + rename —— 不会留下半截正文。
async fn write_atomic(path: &Path, content: &str) -> Result<(), ToolExecutionError> {
    let parent = path
        .parent()
        .ok_or_else(|| ToolExecutionError::other("记忆路径无效"))?;
    tokio::fs::create_dir_all(parent).await.map_err(|e| {
        ToolExecutionError::other(format!("建不了记忆目录 {}：{e}", parent.display()))
    })?;
    if path.exists() {
        let bak = path.with_extension("md.bak");
        tokio::fs::copy(path, &bak)
            .await
            .map_err(|e| ToolExecutionError::other(format!("备份原记忆失败：{e}")))?;
    }
    let tmp = path.with_extension(format!("md.tmp-{}", std::process::id()));
    tokio::fs::write(&tmp, content)
        .await
        .map_err(|e| ToolExecutionError::other(format!("写入记忆失败：{e}")))?;
    tokio::fs::rename(&tmp, path)
        .await
        .map_err(|e| ToolExecutionError::other(format!("保存记忆失败：{e}")))?;
    Ok(())
}

/// 核心正文的长度检查 —— 写之前只检查一次，别等写盘了才拒。
fn check_core(scope: MemoryScope, content: &str) -> Result<(), ToolExecutionError> {
    let chars = content.chars().count();
    let (_, hard) = caps(scope);
    if chars <= hard {
        return Ok(());
    }
    let hint = match scope {
        MemoryScope::Connection => {
            "核心只留每轮都要知道的东西；把细节拆成主题卡（organize_memory 的 topics）"
        }
        MemoryScope::Session => "合并重复项、删掉已被取代的中间结论，别只删旧的",
    };
    Err(ToolExecutionError::invalid_args(format!(
        "{}记忆最多 {hard} 字，现在有 {chars} 字。{hint}",
        scope.label()
    )))
}

/// 原子替换**核心**正文；保留上一份 `.bak`。连接记忆的细节请走主题卡，别塞进核心。
async fn replace_scope(
    conn_name: &str,
    thread_id: Option<&str>,
    scope: MemoryScope,
    content: &str,
) -> Result<MemoryInfo, ToolExecutionError> {
    check_core(scope, content)?;
    ensure_layout(conn_name).await?;
    let path = scope_path(conn_name, thread_id, scope)?;
    write_atomic(&path, content).await?;
    info_for_scope(conn_name, thread_id, scope).await
}

pub async fn replace_for_ui(
    conn_name: &str,
    content: &str,
) -> Result<MemoryInfo, ToolExecutionError> {
    if conn_name.trim().is_empty() {
        return Err(ToolExecutionError::invalid_args("连接名不能是空的"));
    }
    let _guard = lock_writes().await;
    replace_scope(conn_name, None, MemoryScope::Connection, content.trim()).await
}

pub async fn clear_for_ui(conn_name: &str) -> Result<(), ToolExecutionError> {
    let _guard = lock_writes().await;
    ensure_layout(conn_name).await?;
    let path = memory_path(conn_name);
    if path.exists() {
        let bak = path.with_extension("md.bak");
        tokio::fs::copy(&path, &bak)
            .await
            .map_err(|e| ToolExecutionError::other(format!("备份原长期记忆失败：{e}")))?;
        tokio::fs::remove_file(&path)
            .await
            .map_err(|e| ToolExecutionError::other(format!("清空长期记忆失败：{e}")))?;
    }
    // 主题卡也是长期记忆：整目录改名成 topics.bak（可恢复），别静默留在原地。
    let topics = topics_dir(conn_name);
    if topics.exists() {
        let bak = conn_dir(conn_name).join("topics.bak");
        if bak.exists() {
            let _ = tokio::fs::remove_dir_all(&bak).await;
        }
        if let Err(e) = tokio::fs::rename(&topics, &bak).await {
            tracing::warn!(path = %topics.display(), error = %e, "清空长期记忆：主题卡搬不移");
        }
    }
    Ok(())
}

fn organize_hint(scope: MemoryScope) -> &'static str {
    match scope {
        MemoryScope::Session => {
            "会话记忆已到整理阈值：请 read_memory 后用 organize_memory（scope=\"session\"）合并重复项、删掉已被取代的中间结论；这次会话里以后还管用的，整理进 connection。"
        }
        MemoryScope::Connection => {
            "核心记忆已到整理阈值：请 read_memory 后用 organize_memory（scope=\"connection\"）**精简核心** —— 只留每轮都要知道的长期约定/环境坑/偏好，细节拆成主题卡（topics）。原始每日记录不用删。"
        }
    }
}

/// 执行前只注入**核心**正文（+ 主题清单），不把当天流水再重复塞进提示。
async fn load_scope(
    conn_name: &str,
    thread_id: Option<&str>,
    scope: MemoryScope,
    budget_tokens: usize,
) -> Option<String> {
    let _ = ensure_layout(conn_name).await;
    let text = read_text(&scope_path(conn_name, thread_id, scope).ok()?)
        .await
        .ok()?;
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let chars = text.chars().count();
    let (soft, hard) = caps(scope);
    let mut out = clip_for_prompt(text, budget_tokens);
    // 核心之外只注入一张**清单**：名字 + 字数。正文留在磁盘上，要细节现取。
    if scope == MemoryScope::Connection {
        let topics = list_topics(conn_name).await;
        if !topics.is_empty() {
            out.push_str("\n\n主题卡（需要细节时 read_memory(topic=\"名字\")，不要凭空猜）：\n");
            for t in topics.iter().take(TOPIC_LIST_MAX) {
                out.push_str(&format!("- {}（{} 字）\n", t.name, t.chars));
            }
            if topics.len() > TOPIC_LIST_MAX {
                out.push_str(&format!("…… 还有 {} 张\n", topics.len() - TOPIC_LIST_MAX));
            }
        }
    }
    if chars >= soft {
        out.push_str("\n\n");
        out.push_str(organize_hint(scope));
    }
    if chars > hard {
        out.push_str("\n……（核心已超过硬上限：先整理，把细节挪进主题卡再继续写）");
    }
    Some(out)
}

#[cfg(test)]
pub async fn load(conn_name: &str, context_window: usize) -> Option<String> {
    load_scope(
        conn_name,
        None,
        MemoryScope::Connection,
        prompt_budget_tokens(context_window),
    )
    .await
}

/// 一轮执行前把已开启那几层的记忆拼进提示；两层都开时各分一半预算，避免叠加后翻倍。
pub async fn load_for_run(
    conn_name: &str,
    thread_id: Option<&str>,
    context_window: usize,
    access: MemoryAccess,
) -> Option<String> {
    if !access.any() {
        return None;
    }
    // 预算不是平均分：连接记忆是「长期、该完整看见」的那一份，拿 2/3；会话是临时底稿，拿 1/3。
    // （只有一层开着时，它拿全部。）
    let total = prompt_budget_tokens(context_window);
    let (session_budget, conn_budget) = if access.session && access.connection {
        let one_third = (total / 3).max(1);
        (one_third, total - one_third)
    } else {
        (total, total)
    };
    let mut parts = Vec::new();
    if access.session {
        if let Some(mem) = load_scope(conn_name, thread_id, MemoryScope::Session, session_budget).await {
            parts.push(format!(
                "## 会话记忆（这条会话自己攒的，换会话就看不到）\n{mem}"
            ));
        }
    }
    if access.connection {
        if let Some(mem) = load_scope(conn_name, None, MemoryScope::Connection, conn_budget).await {
            parts.push(format!(
                "## 连接记忆（连接「{conn_name}」，跨会话共用）\n{mem}"
            ));
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n\n"))
    }
}

fn prompt_budget_tokens(context_window: usize) -> usize {
    (context_window / 16).clamp(INJECTION_MIN_TOKENS, INJECTION_MAX_TOKENS)
}

/// 按行收缩，优先保留文件末尾新整理的内容；不截断 UTF-8 或半条约定。
fn clip_for_prompt(text: &str, budget_tokens: usize) -> String {
    const NOTICE: &str = "……（记忆超过本轮预算，仅带末尾部分；请用 read_memory 查看并整理）\n";
    if super::estimate_tokens(text) <= budget_tokens {
        return text.to_owned();
    }
    let mut kept: Vec<&str> = Vec::new();
    for line in text.lines().rev() {
        let mut candidate = vec![line];
        candidate.extend(kept.iter().copied());
        let with_notice = format!("{NOTICE}{}", candidate.join("\n"));
        if super::estimate_tokens(&with_notice) > budget_tokens && !kept.is_empty() {
            break;
        }
        kept = candidate;
    }
    if kept.is_empty() {
        return NOTICE.trim_end().to_owned();
    }
    format!("{NOTICE}{}", kept.join("\n"))
}

/// 一次追加的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppendOutcome {
    /// 这个范围**核心**现在多少字（注入看的是它，不是当天的流水）。
    pub chars: usize,
    /// 到软阈值了，该整理。
    pub needs_organize: bool,
    /// 完全一样的一条已经在记忆里 —— 没有重复写入。
    pub duplicate: bool,
}

/// 去掉空白和常见标点，只比「意思」的骨架（写入时挡完全重复，不做语义去重）。
fn normalized(s: &str) -> String {
    s.chars()
        .filter(|c| {
            !c.is_whitespace()
                && !matches!(
                    c,
                    '，' | '。' | '；' | '：' | '、' | ',' | '.' | ';' | ':' | '!' | '！' | '?' | '？'
                )
        })
        .flat_map(char::to_lowercase)
        .collect()
}

/// 一行记忆的正文：`- [2026-11-12 10:00:00] 结论` / `- 结论` / `结论` 都 → `结论`。
fn entry_text(line: &str) -> &str {
    let line = line.trim();
    let line = line.strip_prefix("- ").unwrap_or(line);
    match line.strip_prefix('[') {
        Some(rest) => rest.split_once("] ").map(|(_, text)| text).unwrap_or(line),
        None => line,
    }
}

fn already_recorded(haystack: &str, text: &str) -> bool {
    let want = normalized(text);
    !want.is_empty()
        && haystack
            .lines()
            .any(|line| normalized(entry_text(line)) == want)
}

/// 追加一条素材（完全重复的不写）。
///
/// 连接记忆追加进当天的原始记录（等 `organize_memory` 合并成长期记忆）；
/// 会话记忆直接追加进那条会话的文件 —— 会话本身就是短期的，再分「当天 / 长期」是套娃。
async fn append_for_scope(
    conn_name: &str,
    thread_id: Option<&str>,
    scope: MemoryScope,
    text: &str,
) -> Result<AppendOutcome, ToolExecutionError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(ToolExecutionError::invalid_args(
            "要写点东西（text 不能是空的）",
        ));
    }
    let len = text.chars().count();
    if len > MEMORY_WRITE_MAX {
        return Err(ToolExecutionError::invalid_args(format!(
            "一次最多写 {MEMORY_WRITE_MAX} 字（这条有 {len} 字）。只写一条结论或一个踩坑"
        )));
    }
    ensure_layout(conn_name).await?;
    let _guard = lock_writes().await;
    let path = match scope {
        MemoryScope::Connection => daily_dir(conn_name).join(format!("{}.md", today())),
        MemoryScope::Session => session_memory_path(conn_name, require_thread(thread_id)?),
    };
    let previous = read_text(&path).await?;
    let core = match scope {
        MemoryScope::Connection => read_text(&memory_path(conn_name)).await?,
        MemoryScope::Session => String::new(),
    };
    // 写入时去重（Mem0 的「相同事实不再存一份」）：完全重复的直接跳过，别让素材先膨胀。
    if already_recorded(&previous, text) || already_recorded(&core, text) {
        let (chars, needs) = match scope {
            MemoryScope::Connection => {
                let c = core.chars().count();
                (c, c >= CORE_SOFT_LIMIT)
            }
            MemoryScope::Session => {
                let c = previous.chars().count();
                (c, c >= SESSION_SOFT_LIMIT)
            }
        };
        return Ok(AppendOutcome {
            chars,
            needs_organize: needs,
            duplicate: true,
        });
    }
    let line = format!(
        "- [{}] {}\n",
        crate::status::now(),
        text.replace(['\n', '\r'], " ")
    );
    let written = previous.chars().count() + line.chars().count();
    // 连接记忆的当天素材上限更宽（一天能攒很多条）；会话记忆一份文件到底，按它自己的硬上限卡。
    let (soft, hard) = caps(scope);
    let limit = match scope {
        MemoryScope::Connection => DAILY_HARD_LIMIT,
        MemoryScope::Session => hard,
    };
    if written > limit {
        return Err(ToolExecutionError::other(format!(
            "{}记忆已到 {limit} 字上限。先 read_memory，再 organize_memory 合并有效结论",
            scope.label()
        )));
    }
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(|e| {
            ToolExecutionError::other(format!("建不了记忆目录 {}：{e}", parent.display()))
        })?;
    }
    use tokio::io::AsyncWriteExt;
    let mut f = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .await
        .map_err(|e| {
            ToolExecutionError::other(format!("打不开记忆文件 {}：{e}", path.display()))
        })?;
    f.write_all(line.as_bytes())
        .await
        .map_err(|e| ToolExecutionError::other(format!("写记忆失败：{e}")))?;
    f.flush()
        .await
        .map_err(|e| ToolExecutionError::other(format!("写记忆失败：{e}")))?;
    let (chars, needs) = match scope {
        // 连接记忆看的是**核心**有没有到阈值，不是当天素材。
        MemoryScope::Connection => {
            let c = core.chars().count();
            (c, c >= soft)
        }
        MemoryScope::Session => (written, written >= soft),
    };
    Ok(AppendOutcome {
        chars,
        needs_organize: needs,
        duplicate: false,
    })
}

#[cfg(test)]
pub async fn append(conn_name: &str, text: &str) -> Result<AppendOutcome, ToolExecutionError> {
    append_for_scope(conn_name, None, MemoryScope::Connection, text).await
}

fn scope_arg(access: MemoryAccess, args: &Value) -> Result<MemoryScope, ToolExecutionError> {
    let scope = match args.get("scope").and_then(Value::as_str) {
        Some(raw) => MemoryScope::parse(raw)?,
        None => access
            .default_scope()
            .ok_or_else(|| ToolExecutionError::invalid_args("记忆已在设置里关闭"))?,
    };
    if !access.enabled(scope) {
        return Err(ToolExecutionError::invalid_args(format!(
            "{}记忆已在设置里关闭",
            scope.label()
        )));
    }
    Ok(scope)
}

fn scope_label(scope: MemoryScope, conn_name: &str) -> String {
    match scope {
        MemoryScope::Session => "这条会话".to_owned(),
        MemoryScope::Connection => format!("连接「{conn_name}」"),
    }
}

fn scope_schema() -> Value {
    json!({
        "type": "string",
        "enum": ["session", "connection"],
        "description": "session=这条会话（默认）；connection=这个连接，跨会话共用。省略时使用已开启的默认范围。"
    })
}

pub fn write_memory_tool(ctx: local::ToolCtx, access: MemoryAccess) -> DynamicTool {
    DynamicTool::new(
        ToolName::new("write_memory").expect("工具名非空"),
        prompts::DESC_WRITE_MEMORY,
        json!({
            "type": "object",
            "properties": {
                "text": { "type": "string", "description": "值得留下的一个结论、决定或踩坑（1000 字以内）" },
                "scope": scope_schema()
            },
            "required": ["text"]
        }),
        move |args: Value| {
            let ctx = ctx.clone();
            Box::pin(async move {
                ctx.ensure_writable("写记忆")?;
                let scope = scope_arg(access, &args)?;
                let out = append_for_scope(
                    &ctx.conn,
                    ctx.thread_id.as_deref(),
                    scope,
                    crate::json::text(&args, "text"),
                )
                .await?;
                let what = match scope {
                    MemoryScope::Connection => "核心",
                    MemoryScope::Session => "记忆",
                };
                if out.duplicate {
                    return Ok(ToolOutput::text(format!(
                        "这条已经记在{}记忆里了，没有重复写入（{what}现在共 {} 字）。",
                        scope.label(),
                        out.chars
                    )));
                }
                let mut msg = format!(
                    "已记入{}（{what}现在共 {} 字）。",
                    scope_label(scope, &ctx.conn),
                    out.chars
                );
                if out.needs_organize {
                    msg.push_str(&format!(
                        "{}记忆已到整理阈值（{} 字）：请 read_memory 后用 organize_memory 精简核心、把细节拆成主题卡；原始记录会保留。",
                        scope.label(),
                        caps(scope).0
                    ));
                }
                Ok(ToolOutput::text(msg))
            })
        },
    )
}

/// 给模型已开启那几层的正文与原始记录。只在它主动整理时读，不每轮重复注入。
async fn read_for_agent_scope(
    conn_name: &str,
    thread_id: Option<&str>,
    scope: MemoryScope,
) -> Result<String, ToolExecutionError> {
    let body = read_text(&scope_path(conn_name, thread_id, scope)?).await?;
    let shown = if body.trim().is_empty() {
        "（空）"
    } else {
        body.trim()
    };
    match scope {
        MemoryScope::Session => Ok(format!(
            "### 会话记忆（{} / {} 字）\n{}\n",
            body.chars().count(),
            SESSION_HARD_LIMIT,
            shown
        )),
        MemoryScope::Connection => {
            let mut out = format!(
                "### 核心记忆（{} / {} 字）\n{}\n",
                body.chars().count(),
                CORE_HARD_LIMIT,
                shown
            );
            let topics = list_topics(conn_name).await;
            if !topics.is_empty() {
                out.push_str("\n### 主题卡（要细节就 read_memory(topic=\"名字\")）\n");
                for t in topics.iter().take(TOPIC_LIST_MAX) {
                    out.push_str(&format!("- {}（{} 字）\n", t.name, t.chars));
                }
            }
            out.push_str("\n### 每日原始记录\n");
            let entries = daily_entries_for_scope(conn_name, scope).await?;
            let mut budget = 32_000usize;
            for entry in entries.iter().take(30) {
                let text = read_daily_for_scope(conn_name, &entry.date, scope).await?;
                if text.chars().count() > budget {
                    out.push_str("\n……（更早的原始记录本轮未展开；它们仍保存在磁盘上）\n");
                    break;
                }
                budget -= text.chars().count();
                out.push_str(&format!("\n#### {}\n{}", entry.date, text));
            }
            if entries.is_empty() {
                out.push_str("（空）\n");
            }
            Ok(out)
        }
    }
}

/// 只展开连接记忆里的一张主题卡（核心一起带上，免得模型丢了上下文）。
async fn read_topic_for_agent(
    conn_name: &str,
    name: &str,
) -> Result<String, ToolExecutionError> {
    let path = topic_path(conn_name, name)?;
    let body = read_text(&path).await?;
    if body.trim().is_empty() {
        return Err(ToolExecutionError::invalid_args(format!(
            "没有叫「{name}」的主题卡（用 read_memory 看清单）"
        )));
    }
    let core = read_text(&memory_path(conn_name)).await?;
    Ok(format!(
        "### 核心记忆（{} 字）\n{}\n\n### 主题卡「{}」（{} 字）\n{}\n",
        core.chars().count(),
        if core.trim().is_empty() { "（空）" } else { core.trim() },
        name,
        body.chars().count(),
        body.trim()
    ))
}

async fn read_for_agent(
    conn_name: &str,
    thread_id: Option<&str>,
    access: MemoryAccess,
    topic: Option<&str>,
) -> Result<String, ToolExecutionError> {
    if let Some(name) = topic {
        if !access.connection {
            return Err(ToolExecutionError::invalid_args(
                "主题卡只在连接记忆里；连接记忆已在设置里关闭",
            ));
        }
        return read_topic_for_agent(conn_name, name).await;
    }
    let mut out = String::new();
    if access.session {
        out.push_str("## 会话记忆（这条会话自己攒的，换会话就看不到）\n");
        out.push_str(&read_for_agent_scope(conn_name, thread_id, MemoryScope::Session).await?);
    }
    if access.connection {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(&format!("## 连接记忆（连接「{conn_name}」，跨会话共用）\n"));
        out.push_str(&read_for_agent_scope(conn_name, None, MemoryScope::Connection).await?);
    }
    if out.is_empty() {
        out.push_str("（记忆已在设置里关闭）");
    }
    Ok(out)
}

pub fn read_memory_tool(ctx: local::ToolCtx, access: MemoryAccess) -> DynamicTool {
    DynamicTool::new(
        ToolName::new("read_memory").expect("工具名非空"),
        prompts::DESC_READ_MEMORY,
        json!({
            "type": "object",
            "properties": {
                "topic": {
                    "type": "string",
                    "description": "连接记忆里的一张主题卡名字。省略 = 核心 + 主题清单 + 每日原始记录；传了就只展开那一张（核心一起带上）。"
                }
            }
        }),
        move |args: Value| {
            let ctx = ctx.clone();
            Box::pin(async move {
                let topic = args
                    .get("topic")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|t| !t.is_empty());
                read_for_agent(&ctx.conn, ctx.thread_id.as_deref(), access, topic)
                    .await
                    .map(ToolOutput::text)
            })
        },
    )
}

/// `organize_memory` 的 `topics` 参数：`[{name, body}]`。body 传空 = 删掉这张。
fn topics_arg(args: &Value) -> Result<Vec<(String, String)>, ToolExecutionError> {
    let Some(raw) = args.get("topics") else {
        return Ok(Vec::new());
    };
    let Some(items) = raw.as_array() else {
        return Err(ToolExecutionError::invalid_args("topics 要是一个数组"));
    };
    let mut out = Vec::new();
    for item in items {
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        if name.is_empty() {
            return Err(ToolExecutionError::invalid_args(
                "topics 里每一项都要有 name（主题名）",
            ));
        }
        let body = item.get("body").and_then(Value::as_str).unwrap_or("");
        out.push((name, body.to_owned()));
    }
    Ok(out)
}

/// 写 / 删主题卡。细节写这里，核心才装得下；空 body = 删除（仍留 `.bak`）。
async fn write_topics(
    conn_name: &str,
    items: &[(String, String)],
) -> Result<(usize, usize), ToolExecutionError> {
    for (name, body) in items {
        let chars = body.chars().count();
        if chars > TOPIC_HARD_LIMIT {
            return Err(ToolExecutionError::invalid_args(format!(
                "主题「{name}」最多 {TOPIC_HARD_LIMIT} 字，现在有 {chars} 字 —— 再按更细的主题拆开"
            )));
        }
    }
    for (name, body) in items {
        let path = topic_path(conn_name, name)?;
        if body.trim().is_empty() {
            if path.exists() {
                let bak = path.with_extension("md.bak");
                let _ = tokio::fs::copy(&path, &bak).await;
                tokio::fs::remove_file(&path)
                    .await
                    .map_err(|e| ToolExecutionError::other(format!("删不掉主题卡：{e}")))?;
            }
        } else {
            write_atomic(&path, body.trim()).await?;
        }
    }
    let topics = list_topics(conn_name).await;
    let over_soft = topics.iter().filter(|t| t.chars > TOPIC_SOFT_LIMIT).count();
    Ok((topics.len(), over_soft))
}

pub fn organize_memory_tool(ctx: local::ToolCtx, access: MemoryAccess) -> DynamicTool {
    DynamicTool::new(
        ToolName::new("organize_memory").expect("工具名非空"),
        prompts::DESC_ORGANIZE_MEMORY,
        json!({
            "type": "object",
            "properties": {
                "body": {
                    "type": "string",
                    "description": "整理后的**核心**正文（会被整段注入）：只留每轮都要知道的长期约定/环境坑/偏好，最多 3000 字；细节放进 topics。"
                },
                "topics": {
                    "type": "array",
                    "description": "要写入/覆盖的主题卡（不注入，按需读）。body 传空字符串 = 删除这张卡。",
                    "items": {
                        "type": "object",
                        "properties": {
                            "name": { "type": "string", "description": "主题名，如「zb 项目基线」（最多 64 字）" },
                            "body": { "type": "string", "description": "这张卡的正文，最多 4000 字；空字符串 = 删除" }
                        },
                        "required": ["name", "body"]
                    }
                },
                "scope": scope_schema()
            },
            "required": ["body"]
        }),
        move |args: Value| {
            let ctx = ctx.clone();
            Box::pin(async move {
                ctx.ensure_writable("整理记忆")?;
                let scope = scope_arg(access, &args)?;
                let body = crate::json::text(&args, "body");
                let topics = topics_arg(&args)?;
                if !topics.is_empty() && scope != MemoryScope::Connection {
                    return Err(ToolExecutionError::invalid_args(
                        "主题卡只属于连接记忆；会话记忆只有一份正文",
                    ));
                }
                check_core(scope, &body)?;
                let _guard = lock_writes().await;
                let (topic_count, over_soft) = if topics.is_empty() {
                    (0, 0)
                } else {
                    write_topics(&ctx.conn, &topics).await?
                };
                let saved =
                    replace_scope(&ctx.conn, ctx.thread_id.as_deref(), scope, body).await?;
                let tail = if topics.is_empty() {
                    String::new()
                } else if over_soft > 0 {
                    format!(
                        "主题卡现在共 {topic_count} 张（其中 {over_soft} 张超过 {TOPIC_SOFT_LIMIT} 字，建议再拆细）。"
                    )
                } else {
                    format!("主题卡现在共 {topic_count} 张。")
                };
                Ok(ToolOutput::text(format!(
                    "已整理{}（核心 {} 字）。{tail}原始记录仍保留；下一次执行生效。",
                    scope_label(scope, &ctx.conn),
                    saved.chars
                )))
            })
        },
    )
}

/// 手改配置文件里的连接名时，长期记忆和整个状态目录（daily + sessions）一起搬。
/// 目标已有内容则不动，绝不覆盖。
pub fn migrate_connection(old: &str, new: &str) -> bool {
    let _guard = rename_gate().lock().unwrap_or_else(|e| e.into_inner());
    let mut moved = false;
    // 目录里装着长期记忆 / daily / sessions，搬目录就够了；老布局的 `memory/<名>.md` 单独搬。
    for (from, to) in [
        (conn_dir(old), conn_dir(new)),
        (legacy_memory_path(old), legacy_memory_path(new)),
    ] {
        if old.trim() == new.trim() || !from.exists() || to.exists() {
            continue;
        }
        if let Some(parent) = to.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match std::fs::rename(&from, &to) {
            Ok(()) => moved = true,
            Err(e) => tracing::warn!(from = %from.display(), to = %to.display(), error = %e,
                "连接改名：记忆搬不动，改回原名即可恢复"),
        }
    }
    moved
}

/// 连接被**删掉**时，它那份长期记忆（整个状态目录 + 老布局那份 .md）一起清掉。
///
/// ⚠️ 记忆是「这个连接是谁」的一部分：留着的话，同名再建一条连接会把上一份记忆
///    直接接上，模型以为还认识这个人（2026-11-08）。
pub fn delete_connection(conn_name: &str) -> bool {
    let _guard = rename_gate().lock().unwrap_or_else(|e| e.into_inner());
    let mut removed = false;
    let dir = conn_dir(conn_name);
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => removed = true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => tracing::warn!(path = %dir.display(), error = %e, "删除连接：记忆目录删不掉"),
    }
    let legacy = legacy_memory_path(conn_name);
    for p in [legacy.clone(), legacy.with_extension("md.bak")] {
        match std::fs::remove_file(&p) {
            Ok(()) => removed = true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => tracing::warn!(path = %p.display(), error = %e, "删除连接：旧记忆文件删不掉"),
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(tag: &str) -> String {
        format!("记忆测试{tag}-{}", std::process::id())
    }
    async fn cleanup(conn: &str) {
        // memory_path 现在就在 conn_dir 里，删目录就够；老布局的文件也顺手清掉。
        let _ = tokio::fs::remove_dir_all(conn_dir(conn)).await;
        let _ = tokio::fs::remove_file(legacy_memory_path(conn)).await;
        let _ = tokio::fs::remove_file(legacy_memory_path(conn).with_extension("md.bak")).await;
    }

    #[test]
    fn safe_name_keeps_chinese_and_neutralizes_traversal() {
        assert_eq!(safe_name("总裁"), "总裁");
        assert_eq!(safe_name("my-conn_1.2"), "my-conn_1.2");
        assert_eq!(safe_name("../evil"), ".._evil");
        assert_eq!(safe_name(".."), "_..");
        assert_eq!(safe_name(""), "_");
        for conn in ["..", ".", "../x", "/etc/passwd", ""] {
            assert!(memory_path(conn).starts_with(crate::projecty_dir().join("memory")));
            assert!(
                session_memory_path(conn, "../../x")
                    .starts_with(crate::projecty_dir().join("memory"))
            );
        }
        assert!(valid_date("2026-10-29"));
        assert!(!valid_date("../../x"));
        assert!(!valid_date("2026-02-30"));
    }

    #[tokio::test]
    async fn daily_and_long_term_are_separate_and_isolated() {
        let a = name("A");
        let b = name("B");
        cleanup(&a).await;
        cleanup(&b).await;
        append(&a, "部署入口是 ./build.sh").await.unwrap();
        assert!(
            load(&a, 128_000).await.is_none(),
            "每日流水不能直接当长期记忆注入"
        );
        let saved = replace_for_ui(&a, "## 部署\n- 用 ./build.sh")
            .await
            .unwrap();
        assert_eq!(saved.daily.len(), 1);
        assert!(load(&a, 128_000).await.unwrap().contains("build.sh"));
        assert!(read_daily(&a, &today()).await.unwrap().contains("build.sh"));
        assert!(load(&b, 128_000).await.is_none());
        assert!(daily_entries(&b).await.unwrap().is_empty());
        cleanup(&a).await;
    }

    #[tokio::test]
    async fn replace_backs_up_and_enforces_hard_limit_without_touching_daily() {
        let conn = name("Limit");
        cleanup(&conn).await;
        append(&conn, "原始记录不能因整理消失").await.unwrap();
        replace_for_ui(&conn, &"旧".repeat(CORE_SOFT_LIMIT))
            .await
            .unwrap();
        let too_long = "新".repeat(CORE_HARD_LIMIT + 1);
        assert!(
            replace_for_ui(&conn, &too_long)
                .await
                .unwrap_err()
                .message()
                .contains("3000")
        );
        let prompted = load(&conn, 1_000_000).await.unwrap();
        assert_eq!(prompted.matches('旧').count(), CORE_SOFT_LIMIT);
        assert!(prompted.contains("organize_memory"));
        replace_for_ui(&conn, "整理后的有效约定").await.unwrap();
        assert!(memory_path(&conn).with_extension("md.bak").exists());
        assert!(
            read_daily(&conn, &today())
                .await
                .unwrap()
                .contains("原始记录")
        );
        clear_for_ui(&conn).await.unwrap();
        assert!(load(&conn, 128_000).await.is_none());
        assert!(
            read_daily(&conn, &today())
                .await
                .unwrap()
                .contains("原始记录")
        );
        cleanup(&conn).await;
    }

    #[tokio::test]
    async fn append_rejects_empty_and_oversized() {
        let conn = name("Args");
        cleanup(&conn).await;
        assert!(append(&conn, "  ").await.is_err());
        assert!(
            append(&conn, &"字".repeat(MEMORY_WRITE_MAX + 1))
                .await
                .is_err()
        );
        assert!(daily_entries(&conn).await.unwrap().is_empty());
    }

    /// 会话记忆只属于那条会话；连接记忆跨会话共用；两层开关互不影响。
    #[tokio::test]
    async fn session_and_connection_memory_are_separate_layers() {
        let conn = name("两层");
        let s1 = "thread-a";
        let s2 = "thread-b";
        cleanup(&conn).await;

        // 会话 A 攒一条，会话 B 看不到
        append_for_scope(
            &conn,
            Some(s1),
            MemoryScope::Session,
            "这条会话在用 freecad 导出",
        )
        .await
        .unwrap();
        let only_session = MemoryAccess {
            session: true,
            connection: false,
        };
        assert!(
            load_for_run(&conn, Some(s1), 128_000, only_session)
                .await
                .unwrap()
                .contains("freecad")
        );
        assert!(
            load_for_run(&conn, Some(s2), 128_000, only_session)
                .await
                .is_none()
        );
        // 没有会话 id 时读不到会话记忆，也不会串到别人的文件
        assert!(
            load_for_run(&conn, None, 128_000, only_session)
                .await
                .is_none()
        );

        // 连接记忆跨会话共用
        replace_scope(
            &conn,
            None,
            MemoryScope::Connection,
            "## 部署\n- 用 ./build.sh",
        )
        .await
        .unwrap();
        let only_conn = MemoryAccess {
            session: false,
            connection: true,
        };
        assert!(
            load_for_run(&conn, Some(s2), 128_000, only_conn)
                .await
                .unwrap()
                .contains("build.sh")
        );
        assert!(
            load_for_run(&conn, None, 128_000, only_conn)
                .await
                .unwrap()
                .contains("build.sh")
        );

        // 两层都开：各分一半预算，两段都在
        let both = MemoryAccess {
            session: true,
            connection: true,
        };
        let text = load_for_run(&conn, Some(s1), 128_000, both).await.unwrap();
        assert!(text.contains("## 会话记忆"));
        assert!(text.contains("## 连接记忆"));
        assert!(text.contains("freecad") && text.contains("build.sh"));

        // 两层都关：什么都不注入
        let off = MemoryAccess {
            session: false,
            connection: false,
        };
        assert!(load_for_run(&conn, Some(s1), 128_000, off).await.is_none());

        // 会话记忆没有「按天的原始记录」
        assert!(
            daily_entries_for_scope(&conn, MemoryScope::Session)
                .await
                .unwrap()
                .is_empty()
        );
        cleanup(&conn).await;
    }

    /// 老布局（`memory/<连接名>.md`）第一次被用到就搬进连接目录：内容不丢、旧文件不留、幂等。
    #[tokio::test]
    async fn legacy_memory_file_moves_into_connection_dir() {
        let conn = name("迁移");
        cleanup(&conn).await;
        let old = legacy_memory_path(&conn);
        if let Some(p) = old.parent() {
            tokio::fs::create_dir_all(p).await.unwrap();
        }
        tokio::fs::write(&old, "## 老记忆\n- 部署前先备份")
            .await
            .unwrap();

        let dir = ensure_dir(&conn, MemoryScope::Connection).await.unwrap();
        assert_eq!(dir, conn_dir(&conn), "连接记忆的目录必须就是连接目录");
        assert!(!old.exists(), "旧文件要搬走，不能在 memory/ 根下留一份");
        let text = tokio::fs::read_to_string(memory_path(&conn)).await.unwrap();
        assert!(text.contains("部署前先备份"), "搬完内容不能丢：{text}");

        // 幂等：再调一次不能覆盖已经写进去的新内容
        tokio::fs::write(memory_path(&conn), "## 新\n- 后来的决定")
            .await
            .unwrap();
        ensure_dir(&conn, MemoryScope::Connection).await.unwrap();
        let text = tokio::fs::read_to_string(memory_path(&conn)).await.unwrap();
        assert!(text.contains("后来的决定"), "重复调用不能回滚：{text}");

        // 会话记忆的目录是 sessions/；**不需要会话 id 也能开**（配置界面没有「当前会话」）
        let sdir = ensure_dir(&conn, MemoryScope::Session).await.unwrap();
        assert_eq!(sdir, conn_dir(&conn).join("sessions"));
        assert!(sdir.is_dir(), "目录要真的建出来");

        cleanup(&conn).await;
    }

    /// 写会话记忆必须带会话 id；但「打开目录」不需要 —— 它开的是所有会话共用的那一层。
    #[tokio::test]
    async fn session_writes_need_thread_but_dir_does_not() {
        let conn = name("无会话");
        cleanup(&conn).await;
        assert!(
            append_for_scope(&conn, None, MemoryScope::Session, "x")
                .await
                .is_err()
        );
        // 目录反过来不需要会话 id —— 设置页「打开目录」正是在没有具体会话时用的
        assert!(ensure_dir(&conn, MemoryScope::Session).await.is_ok());
        cleanup(&conn).await;
    }

    #[tokio::test]
    async fn rename_moves_daily_sessions_and_never_overwrites_destination() {
        let old = name("旧名");
        let new = name("新名");
        cleanup(&old).await;
        cleanup(&new).await;
        append(&old, "改名后仍能追溯").await.unwrap();
        append_for_scope(&old, Some("t-1"), MemoryScope::Session, "会话里攒的")
            .await
            .unwrap();
        replace_for_ui(&old, "旧连接的长期约定").await.unwrap();
        assert!(migrate_connection(&old, &new));
        assert!(load(&old, 128_000).await.is_none());
        assert!(daily_entries(&old).await.unwrap().is_empty());
        assert!(
            load(&new, 128_000)
                .await
                .unwrap()
                .contains("旧连接的长期约定")
        );
        assert!(
            read_daily(&new, &today())
                .await
                .unwrap()
                .contains("改名后仍能追溯")
        );
        let session = read_text(&session_memory_path(&new, "t-1")).await.unwrap();
        assert!(session.contains("会话里攒的"));

        append(&old, "旧目录里的另一条").await.unwrap();
        replace_for_ui(&old, "不能覆盖目标").await.unwrap();
        replace_for_ui(&new, "目标已有内容").await.unwrap();
        assert!(!migrate_connection(&old, &new));
        assert!(load(&new, 128_000).await.unwrap().contains("目标已有内容"));
        assert!(
            read_daily(&new, &today())
                .await
                .unwrap()
                .contains("改名后仍能追溯")
        );
        assert!(load(&old, 128_000).await.unwrap().contains("不能覆盖目标"));
        cleanup(&old).await;
        cleanup(&new).await;
    }

    /// 核心 + 主题卡：注入只带核心和清单；细节按需读；主题名不能越界。
    #[tokio::test]
    async fn topics_are_listed_not_injected_and_names_cannot_escape() {
        let conn = name("主题");
        cleanup(&conn).await;
        replace_for_ui(&conn, "## 约定\n- 部署用 ./build.sh")
            .await
            .unwrap();
        let (count, over) = write_topics(
            &conn,
            &[
                ("zb".to_owned(), "# ZB\n- 8 张卡 ZB-1..ZB-8".to_owned()),
                ("记忆".to_owned(), "核心不要超过 2400 字".to_owned()),
            ],
        )
        .await
        .unwrap();
        assert_eq!((count, over), (2, 0));

        let loaded = load(&conn, 128_000).await.unwrap();
        assert!(loaded.contains("build.sh"), "核心要注入：{loaded}");
        assert!(loaded.contains("- zb"), "清单要有主题名：{loaded}");
        assert!(loaded.contains("记忆"));
        assert!(!loaded.contains("ZB-1"), "主题正文不能每轮注入：{loaded}");

        let listed = list_topics(&conn).await;
        assert_eq!(listed.len(), 2);
        assert_eq!(
            listed.iter().find(|t| t.name == "zb").unwrap().chars,
            "# ZB\n- 8 张卡 ZB-1..ZB-8".chars().count()
        );

        let one = read_for_agent(
            &conn,
            None,
            MemoryAccess {
                session: false,
                connection: true,
            },
            Some("zb"),
        )
        .await
        .unwrap();
        assert!(one.contains("ZB-1") && one.contains("build.sh"), "{one}");

        for bad in ["../x", "..", "/etc/passwd", "a/b", ""] {
            assert!(topic_path(&conn, bad).is_err(), "主题名 {bad:?} 必须被挡住");
        }
        // 空 body = 删除
        write_topics(&conn, &[("zb".to_owned(), String::new())])
            .await
            .unwrap();
        assert!(list_topics(&conn).await.iter().all(|t| t.name != "zb"));
        cleanup(&conn).await;
    }

    /// 完全重复的一条不再记第二遍（标点/空白差异也算同一条）。
    #[tokio::test]
    async fn duplicate_material_is_skipped() {
        let conn = name("去重");
        cleanup(&conn).await;
        assert!(!append(&conn, "部署前先跑 npm test").await.unwrap().duplicate);
        assert!(
            append(&conn, " 部署前先跑 npm test。")
                .await
                .unwrap()
                .duplicate
        );
        let daily = read_daily(&conn, &today()).await.unwrap();
        assert_eq!(daily.matches("npm test").count(), 1, "{daily}");

        // 已经在核心里的结论，也不再往素材里追加一份
        tokio::fs::remove_file(daily_dir(&conn).join(format!("{}.md", today())))
            .await
            .unwrap();
        replace_for_ui(&conn, "- 部署前先跑 npm test").await.unwrap();
        assert!(append(&conn, "部署前先跑 npm test").await.unwrap().duplicate);
        cleanup(&conn).await;
    }

    #[test]
    fn injection_budget_tracks_context_window_and_keeps_valid_utf8() {
        assert!(prompt_budget_tokens(16_000) < prompt_budget_tokens(128_000));
        let text = (0..100)
            .map(|i| format!("- 第{i}条：部署约定"))
            .collect::<Vec<_>>()
            .join("\n");
        let small = clip_for_prompt(&text, 50);
        let large = clip_for_prompt(&text, 500);
        assert!(small.contains("本轮预算"));
        assert!(small.len() < large.len());
        assert!(small.ends_with("部署约定"));
    }
}
