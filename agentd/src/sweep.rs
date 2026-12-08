//! 无人值守的**状态扫描**。
//!
//! 2026-10-28 用户拍板：待办不是事件流，是「我的任务」此刻的状态。
//! 事件只做唤醒（`runner` 收到任务类事件就提前跑一次扫描），真正「该不该干」看这里：
//! 每 [`SWEEP_INTERVAL`] 拉一次云端任务列表 → 按 [`UnattendedScope`] 的勾选项挑**一条** →
//! 交给 `runner::dispatch` 在承接会话里跑。
//!
//! 为什么不在本地记账：任务状态自己就是处理记录（待办 → 进行中 → 待评审都是云端真值），
//! 再存一份「干过没」只会跟云端漂移。这里只记**该不该再试**（[`Ledger`]）：
//! 同一条任务跑过一轮却没推动状态，半小时内不再重试；连挂 [`FAILS_STOP`] 次就停手；
//! 认得出的「重试也没用」的失败（额度用完 / 工作区没信任 / 没登录）直接暂停整条。
//! ⚠️ 这份账**落盘**，连接重载和 agentd 重启都不清（原因见 [`Ledger`] 那段的注释）。

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use reqwest::Client;
use serde::{Deserialize, Serialize};

use crate::config::{AssistantSettings, Connection};
use crate::runner::{Event, dispatch_with};
use crate::status::Status;

/// 两次扫描的间隔。事件到达时会提前跑（见 `runner` 的循环），这里只管「没事件也别忘了».
pub const SWEEP_INTERVAL: Duration = Duration::from_secs(60);
/// 同一条任务两轮之间的最小间隔（分钟；上一轮没推动状态时的退避）。
const MEMO_MINS: i64 = 30;
/// 同一条任务连挂几次就停手（等用户处理，或者任务被改动过）。
pub const FAILS_STOP: u32 = 3;
/// 一次扫描只挑一条 —— 一轮对话同时处理几个任务由 agent 自己决定，这里不并发。
const FETCH_LIMIT: u32 = 100;

#[derive(Debug, Deserialize)]
struct Page<T> {
    data: T,
}

#[derive(Debug, Deserialize)]
struct TaskPage {
    #[serde(default)]
    items: Vec<TaskItem>,
}

/// 云端「我的任务」一行 —— 只取扫描要用的字段（判据在后端，这里不重算）。
#[derive(Debug, Clone, Deserialize)]
pub struct TaskItem {
    pub task_key: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub project_key: Option<String>,
    #[serde(default)]
    pub status_name: Option<String>,
    /// todo / active / review / done / canceled
    #[serde(default)]
    pub status_category: Option<String>,
    #[serde(default)]
    pub blocked_by_open_count: i64,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Todo,
    Active,
    Review,
}

impl Kind {
    fn event_type(self) -> &'static str {
        match self {
            Kind::Todo => "unattended.todo",
            Kind::Active => "unattended.active",
            Kind::Review => "unattended.review",
        }
    }
}

/// 交给模型的指令（也是界面上这一轮卡片的标题）。
fn brief(kind: Kind, t: &TaskItem) -> String {
    let head = format!(
        "【无人值守】{}{}《{}》",
        t.task_key,
        t.status_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|s| format!("（{s}）"))
            .unwrap_or_default(),
        if t.title.trim().is_empty() {
            "未命名任务"
        } else {
            t.title.trim()
        }
    );
    let tail = match kind {
        Kind::Todo => {
            "它在待办里、前置依赖都已完成。先把它推进到进行中，按任务要求做完，完成后推进到待评审，并在任务里写清这轮做了什么。"
        }
        Kind::Active => {
            "它处于进行中、当前没人推进。接手继续做完，完成后推进到待评审，并在任务里写清这轮做了什么。"
        }
        Kind::Review => {
            "它已提交评审、你是评审人。看变更和交接单给出结论：通过就推进到完成，打回就退回进行中，并把理由写在任务里。"
        }
    };
    format!("{head}。{tail}")
}

// ── 退避账本（落盘） ────────────────────────────────────────────────────
//
// ⚠️⚠️ 为什么必须落盘（2026-10-29 实测）：原来这份退避是 `runner::run_connection`
// 栈上的一个 `HashMap`，而**每次保存配置都会 abort 所有连接任务、重建
// `run_connection`**（`main.rs::signal_config_reload`）⇒ 退避被清空 ⇒ 26 秒后又挑中
// 同一条任务。日志实证：同一条 PJ-41 连挂 20 轮、最短间隔 26 秒。
// 挪到进程级 `OnceLock` + 落盘：连接重载不清、agentd 重启也记得。
//
// 只记「该不该再试」，不记「干过没」—— 任务状态自己就是处理记录（见模块头）。

/// 一条任务的记账。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Note {
    /// 上次把它拉起来的时刻。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    at: Option<DateTime<Utc>>,
    /// 连续失败次数（成功一轮清零）。
    #[serde(default)]
    fails: u32,
}

/// 无人值守**上一轮**的结果 —— 界面顶栏那颗红点 / 浮层里「上次失败：…」全靠它。
///
/// ⚠️ 存在账本里、而不是 `/api/unattended` 去读历史找「承接会话最后一轮」：那个端点
///    30 秒轮询一次，读一次历史就是解析整份 `history/<连接>.jsonl`（实测 57 条 = 4MB）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LastRun {
    /// 结束时刻（RFC3339）。
    pub at: String,
    pub ok: bool,
    /// 结果说明（`RunRecord.detail`）—— 失败时它就是「为什么」。
    pub detail: String,
}

/// 一条连接的账本。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Ledger {
    #[serde(default)]
    tasks: BTreeMap<String, Note>,
    /// 整条无人值守暂停的原因 —— 只放「重试也不会变」的失败（额度用完 / 工作区没信任 /
    /// 没登录，见 `clients::known_failure_hint`）。`None` = 正常跑。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    paused: Option<String>,
    /// 上一轮的结果（给界面画红点；`None` = 还没跑过）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last: Option<LastRun>,
}

static LEDGERS: OnceLock<Mutex<BTreeMap<String, Ledger>>> = OnceLock::new();

fn cache() -> &'static Mutex<BTreeMap<String, Ledger>> {
    LEDGERS.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// `~/.projecty/projecty-state/sweep-<连接名>.json`（跟 CLI 游标同目录）。
fn ledger_path(conn: &str) -> PathBuf {
    let safe: String = conn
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
        .join(format!("sweep-{safe}.json"))
}

fn load_from_disk(conn: &str) -> Ledger {
    std::fs::read_to_string(ledger_path(conn))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// 读一份账本（内存里有就用内存的，没有才读盘）。
fn read(conn: &str) -> Ledger {
    let mut g = cache().lock().unwrap_or_else(|e| e.into_inner());
    g.entry(conn.to_owned())
        .or_insert_with(|| load_from_disk(conn))
        .clone()
}

/// 改一份账本并落盘。`f` 里**别做 IO** —— 锁是进程级的，扫一拍和跑完记账会撞。
fn update(conn: &str, f: impl FnOnce(&mut Ledger)) {
    let snap = {
        let mut g = cache().lock().unwrap_or_else(|e| e.into_inner());
        let l = g
            .entry(conn.to_owned())
            .or_insert_with(|| load_from_disk(conn));
        f(l);
        l.clone()
    };
    let path = ledger_path(conn);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    match serde_json::to_string_pretty(&snap) {
        Ok(text) => {
            if let Err(e) = std::fs::write(&path, text) {
                tracing::warn!(connection = %conn, error = %e, "退避账本落盘失败");
            }
        }
        Err(e) => tracing::warn!(connection = %conn, error = %e, "退避账本序列化失败"),
    }
}

/// 整条无人值守是否已暂停（有原因 = 「重试也没用」，等人处理）。
pub fn paused_reason(conn: &str) -> Option<String> {
    read(conn).paused
}

/// 无人值守上一轮的结果（没跑过 ⇒ `None`）。
pub fn last_run(conn: &str) -> Option<LastRun> {
    read(conn).last
}

/// 这条任务现在该不该跳过（`Some` = 跳过的原因，只用于日志）。
///
/// 三条判据，顺序不能换：
/// 1. 连挂 [`FAILS_STOP`] 次 ⇒ 停手（哪怕早就过了退避窗口）；
/// 2. 任务被改动过（`updated_at` 晚于上次拉起）⇒ 当新情况重新试 —— 用户动过就是新信号；
/// 3. 上次拉起不到 [`MEMO_MINS`] 分钟 ⇒ 先缓缓。
fn skip_reason_in(l: &Ledger, task: &TaskItem) -> Option<String> {
    let n = l.tasks.get(&task.task_key)?;
    if n.fails >= FAILS_STOP {
        return Some(format!("连续失败 {} 次，已停手", n.fails));
    }
    let at = n.at?;
    if task.updated_at > at {
        return None;
    }
    let waited = Utc::now().signed_duration_since(at);
    if waited < ChronoDuration::minutes(MEMO_MINS) {
        return Some(format!("{} 分钟前刚跑过", waited.num_minutes().max(0)));
    }
    None
}

/// `fire` 拉起来之后记一笔「刚跑过」。
pub fn note_fired(conn: &str, task_key: &str) {
    update(conn, |l| {
        l.tasks.entry(task_key.to_owned()).or_default().at = Some(Utc::now());
    });
}

/// 一轮跑完记结果：成功清零、失败累加、认得出的失败直接暂停整条。
///
/// ⚠️ 判「认得出的失败」走 `clients::known_failure_hint`（额度用完 / 工作区没信任 /
/// 没登录）—— 这三类**人不去处理就永远失败**，继续每 30 分钟烧一轮毫无意义。
pub fn note_outcome(conn: &str, task_key: &str, ok: bool, stderr: Option<&str>, detail: &str) {
    let hint = crate::clients::known_failure_hint(stderr.unwrap_or(""))
        .or_else(|| crate::clients::known_failure_hint(detail));
    update(conn, |l| {
        l.last = Some(LastRun {
            at: Utc::now().to_rfc3339(),
            ok,
            detail: detail.to_owned(),
        });
        let n = l.tasks.entry(task_key.to_owned()).or_default();
        if ok {
            n.fails = 0;
            l.paused = None;
            return;
        }
        n.fails = n.fails.saturating_add(1);
        if let Some(h) = hint {
            l.paused = Some(h);
        }
    });
}

/// 整条从头来：清暂停、失败计数、退避和「上次失败」（红点一并灭）。
///
/// 两个调用方，语义完全一样 —— 都是「之前那些不算数了，重新开始挑任务」：
/// - 用户点「继续」；
/// - 换了承接会话（额度跟着会话用的模型走，旧会话上那些失败 / 退避跟新会话无关）。
///
/// ⚠️ 不给 ✕ 这种「只关提示」的细粒度操作：失败情况太多，一种配一套处置是长尾。
pub fn reset(conn: &str) {
    update(conn, |l| *l = Ledger::default());
}

/// 只给测试用：把内存缓存丢掉，模拟「进程重启」。
#[cfg(test)]
fn forget_cache(conn: &str) {
    if let Ok(mut g) = cache().lock() {
        g.remove(conn);
    }
}

/// 按勾选项从一批任务里挑候选（调用方保证顺序 = 优先级/到期）。
fn candidates(
    tasks: &[TaskItem],
    kind: Kind,
    settle: Duration,
    now: DateTime<Utc>,
) -> Option<TaskItem> {
    let want = match kind {
        Kind::Todo => "todo",
        Kind::Active => "active",
        Kind::Review => "review",
    };
    tasks
        .iter()
        .filter(|t| t.status_category.as_deref() == Some(want))
        // 被前置任务卡着的先不动 —— 等它自己解锁（那时是个待办态，照样会被扫到）。
        .filter(|t| t.blocked_by_open_count <= 0)
        // 冷静期：最后变更还在窗口内 ⇒ 再看一会儿，别把误操作当真。
        .filter(|t| {
            settle.is_zero()
                || now
                    .signed_duration_since(t.updated_at)
                    .to_std()
                    .map(|d| d >= settle)
                    .unwrap_or(false)
        })
        .cloned()
        .next()
}

async fn fetch(client: &Client, base: &str, scope: &str) -> Result<Vec<TaskItem>> {
    let page_size = FETCH_LIMIT.to_string();
    let url = crate::config::join_url(
        base,
        &["api", "v1", "tasks"],
        &[
            ("scope", scope),
            ("page", "1"),
            ("page_size", &page_size),
            ("blocked", "false"),
        ],
    )
    .map_err(anyhow::Error::msg)?;
    let shown = url.as_str().to_owned();
    let resp = client
        .get(url)
        // 扫描不该拖住事件轮询：后端慢就跳过这一拍，下一拍再来。
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .with_context(|| format!("拉我的任务失败：{shown}"))?;
    if !resp.status().is_success() {
        anyhow::bail!("拉我的任务失败：HTTP {}", resp.status().as_u16());
    }
    let page: Page<TaskPage> = resp.json().await.context("我的任务返回格式不对")?;
    Ok(page.data.items)
}

/// 跑一拍扫描。拿不到任务 / 没勾任何状态类 / 会话正在跑 ⇒ 直接返回（下一次再看）。
pub async fn run(
    conn: &Connection,
    client: &Client,
    base: &str,
    status: &Arc<Status>,
    assistant: &AssistantSettings,
) {
    if !conn.enabled {
        return;
    }
    // 整条已经暂停（额度用完 / 工作区没信任 / 没登录）⇒ 别再拉任务白试一遍。
    if let Some(why) = paused_reason(&conn.name) {
        tracing::info!(connection = %conn.name, reason = %why, "无人值守已暂停，这一拍不挑任务");
        return;
    }
    // 同一会话同时只跑一轮（2026-10-28 用户：这是全局约束）。
    // 这里先粗筛一刀（省一次拉任务），真正的占位在 `fire` 之前原子地拿
    // （`Status::try_claim_thread`）—— 事件驱动那条路同样走它。
    let Some(thread_id) = conn
        .unattended_thread
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    if status
        .running_thread_ids(&conn.name)
        .iter()
        .any(|t| t == thread_id)
    {
        return;
    }

    let scope = &conn.unattended_scope;
    if !(scope.todo || scope.active || scope.review) {
        return;
    }
    let settle = Duration::from_secs(scope.settle_mins.saturating_mul(60));
    let now = Utc::now();

    // 账本是落盘的（见 `Ledger` 那段）：连接重载 / 重启都不会把它清空。
    let ledger = read(&conn.name);

    // 我负责的（待办 / 进行中）一次拉完，挑的顺序：进行中优先（半成品先收尾）。
    if scope.active || scope.todo {
        let tasks = match fetch(client, base, "assignee").await {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(connection = %conn.name, error = %format!("{e:#}"), "无人值守扫描：拉任务失败");
                return;
            }
        };
        let pick = [Kind::Active, Kind::Todo]
            .into_iter()
            .filter(|k| match k {
                Kind::Active => scope.active,
                Kind::Todo => scope.todo,
                Kind::Review => false,
            })
            .find_map(|k| {
                candidates(&tasks, k, settle, now)
                    .filter(|t| skip_reason_in(&ledger, t).is_none())
                    .map(|t| (k, t))
            });
        if let Some((kind, task)) = pick {
            if fire(&base, conn, &thread_id, kind, &task, status, assistant) {
                note_fired(&conn.name, &task.task_key);
            }
            return;
        }
    }

    // 我评审的：只挑「评审中」的。
    if scope.review {
        let tasks = match fetch(client, base, "reviewer").await {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(connection = %conn.name, error = %format!("{e:#}"), "无人值守扫描：拉评审任务失败");
                return;
            }
        };
        if let Some(task) = candidates(&tasks, Kind::Review, settle, now)
            .filter(|t| skip_reason_in(&ledger, t).is_none())
            && fire(
                &base,
                conn,
                &thread_id,
                Kind::Review,
                &task,
                status,
                assistant,
            )
        {
            note_fired(&conn.name, &task.task_key);
        }
    }
}

/// 合成一条「和事件同形」的触发，走同一条执行链（`dispatch_with` → `run_proactive`）。
/// 这样记录里的事件名 / task_key / 界面卡片标题跟事件驱动那条路完全一致。
///
/// 返回 `true` = 这一轮确实拉起来了（调用方才记退避）。占位在**这里、spawn 之前**拿：
/// 拿不到说明会话正在跑别的，这条下拍再挑，不该被记 30 分钟退避。
///
/// ⚠️ 必须 spawn：`dispatch` 里拿并发许可（`run_slot`）可能等很久，扫这一拍不该被它堵住；
///    真正的 agent 执行也是它内部再 spawn 的，这里只是把那一轮**拉起来**。
fn fire(
    base: &str,
    conn: &Connection,
    thread_id: &str,
    kind: Kind,
    task: &TaskItem,
    status: &Arc<Status>,
    assistant: &AssistantSettings,
) -> bool {
    let Some(claim) = status.try_claim_thread(&conn.name, thread_id) else {
        tracing::info!(
            connection = %conn.name,
            thread = %thread_id,
            event = kind.event_type(),
            "承接会话正在执行，这条先跳过"
        );
        return false;
    };
    let ev = Event {
        id: uuid::Uuid::now_v7(),
        kind: "sweep".to_owned(),
        event_type: Some(kind.event_type().to_owned()),
        recipient_role: None,
        wiki_id: None,
        project_key: task.project_key.clone(),
        task_key: Some(task.task_key.clone()),
        actor_name: "无人值守".to_owned(),
        summary: brief(kind, task),
    };
    tracing::info!(
        connection = %conn.name,
        event = kind.event_type(),
        task = %task.task_key,
        "无人值守扫描挑中一条任务"
    );
    let conn = conn.clone();
    let status = status.clone();
    let assistant = assistant.clone();
    let base = base.to_owned();
    tokio::spawn(async move {
        dispatch_with(&conn, &ev, &status, &assistant, &base, Some(claim)).await;
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(key: &str, cat: &str, blocked: i64, mins_ago: i64) -> TaskItem {
        TaskItem {
            task_key: key.to_owned(),
            title: format!("{key} 的标题"),
            project_key: Some("PROJ".to_owned()),
            status_name: Some(cat.to_owned()),
            status_category: Some(cat.to_owned()),
            blocked_by_open_count: blocked,
            updated_at: Utc::now() - ChronoDuration::minutes(mins_ago),
        }
    }

    /// 冷静期：刚改过的任务先不碰；过去就好了。
    #[test]
    fn recent_change_is_deferred_by_settle_window() {
        let tasks = vec![item("A", "todo", 0, 1)];
        assert!(
            candidates(&tasks, Kind::Todo, Duration::from_secs(300), Utc::now()).is_none(),
            "1 分钟前刚变的，不该在 5 分钟冷静期内动手"
        );
        assert!(
            candidates(
                &tasks,
                Kind::Todo,
                Duration::from_secs(300),
                Utc::now() + ChronoDuration::minutes(10)
            )
            .is_some(),
            "冷静期过了就该轮到它"
        );
        assert!(
            candidates(&tasks, Kind::Todo, Duration::ZERO, Utc::now()).is_some(),
            "冷静期 0 = 不等"
        );
    }

    /// 只看对应状态；被前置卡着的、已完成的不挑。
    #[test]
    fn picks_only_matching_unblocked_status() {
        let tasks = vec![
            item("BLOCKED", "todo", 2, 60),
            item("DONE", "done", 0, 60),
            item("ACTIVE", "active", 0, 60),
            item("OK", "todo", 0, 60),
        ];
        let pick = candidates(&tasks, Kind::Todo, Duration::ZERO, Utc::now()).expect("有一条能挑");
        assert_eq!(pick.task_key, "OK");
        let pick =
            candidates(&tasks, Kind::Active, Duration::ZERO, Utc::now()).expect("进行中那条");
        assert_eq!(pick.task_key, "ACTIVE");
        assert!(
            candidates(&tasks, Kind::Review, Duration::ZERO, Utc::now()).is_none(),
            "没有评审中的就不挑"
        );
    }

    /// 顺序跟后端一致（优先级/到期由后端排），这里不重排。
    #[test]
    fn keeps_backend_order() {
        let tasks = vec![item("FIRST", "todo", 0, 60), item("SECOND", "todo", 0, 60)];
        let pick = candidates(&tasks, Kind::Todo, Duration::ZERO, Utc::now()).unwrap();
        assert_eq!(pick.task_key, "FIRST");
    }

    /// 真打一次 `/api/v1/tasks`：scope 传对、`blocked=false` 生效、`updated_at` 能解析。
    /// （扫描最怕的是「请求形状对不上后端」，单测 candidates 覆盖不到这一层。）
    #[tokio::test]
    async fn fetch_passes_scope_and_parses_items() {
        use axum::Json;
        use axum::extract::Query;
        use axum::routing::get;

        let app = axum::Router::new().route(
            "/api/v1/tasks",
            get(
                |Query(q): Query<std::collections::HashMap<String, String>>| async move {
                    assert_eq!(q.get("scope").map(String::as_str), Some("reviewer"));
                    assert_eq!(q.get("blocked").map(String::as_str), Some("false"));
                    Json(serde_json::json!({
                        "data": { "items": [{
                            "task_key": "PROJ-1", "title": "支付回调重试",
                            "project_key": "PROJ", "status_name": "待评审",
                            "status_category": "review", "blocked_by_open_count": 0,
                            "updated_at": "2026-10-28T04:00:00Z"
                        }] }
                    }))
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let items = fetch(&Client::new(), &format!("http://{addr}"), "reviewer")
            .await
            .expect("拉任务");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].task_key, "PROJ-1");
        assert_eq!(items[0].status_category.as_deref(), Some("review"));
        let want = DateTime::parse_from_rfc3339("2026-10-28T04:00:00Z").unwrap();
        assert_eq!(items[0].updated_at, want.with_timezone(&Utc));
    }

    /// 给模型的指令必须点名任务，并写清「推进到什么状态」。
    #[test]
    fn brief_names_task_and_next_status() {
        let t = item("PROJ-7", "todo", 0, 60);
        let b = brief(Kind::Todo, &t);
        assert!(b.contains("PROJ-7"), "{b}");
        assert!(b.contains("待评审"), "{b}");
        let b = brief(Kind::Review, &t);
        assert!(b.contains("评审人"), "{b}");
    }

    // ── 退避账本（落盘） ────────────────────────────────────────────────

    /// 三条判据的顺序：连挂停手 > 任务被改动 > 30 分钟退避。
    ///
    /// ⚠️ 用专属连接名 + 测完删文件：账本落在真的 `~/.projecty/projecty-state/` 下
    ///    （跟 `schedules` 的测试共用真实目录一个口径），别污染用户的账。
    #[test]
    fn fails_stop_after_three_and_a_changed_task_is_retried() {
        let conn = "__sweep_test_fails";
        let _ = std::fs::remove_file(ledger_path(conn));

        let t = item("PROJ-9", "todo", 0, 60);
        assert!(skip_reason_in(&read(conn), &t).is_none(), "没记过 ⇒ 该试");

        note_fired(conn, "PROJ-9");
        assert!(skip_reason_in(&read(conn), &t).is_some(), "刚跑过 ⇒ 先缓缓");
        // ⚠️⚠️ 这条是本次改动的**核心**：账本必须真的落到盘上，而且「重启」之后还在。
        //    原来它在 `run_connection` 的栈上 ⇒ 每次保存配置（连接重载）就清空 ⇒
        //    26 秒后又挑中同一条任务（2026-10-29 日志实证）。
        let on_disk = std::fs::read_to_string(ledger_path(conn)).expect("账本要真的落到盘上");
        assert!(on_disk.contains("PROJ-9"), "盘上得有这条任务：{on_disk}");
        forget_cache(conn); // 模拟 agentd 重启：内存那份没了
        assert!(
            skip_reason_in(&read(conn), &t).is_some(),
            "重启后盘上还得记得「刚跑过」"
        );

        // 用户动过这条任务 ⇒ 当新情况，立刻再试（哪怕刚跑过）
        let mut touched = t.clone();
        touched.updated_at = Utc::now() + ChronoDuration::seconds(1);
        assert!(
            skip_reason_in(&read(conn), &touched).is_none(),
            "任务被改动过 ⇒ 当新情况重新试"
        );

        for _ in 0..FAILS_STOP {
            note_outcome(conn, "PROJ-9", false, None, "退出码 1");
        }
        assert!(
            skip_reason_in(&read(conn), &t).is_some(),
            "连挂 {FAILS_STOP} 次 ⇒ 停手"
        );
        assert!(
            skip_reason_in(&read(conn), &touched).is_some(),
            "停手优先于「任务被改动」—— 否则用户随便点一下又开烧"
        );

        reset(conn);
        assert!(
            skip_reason_in(&read(conn), &touched).is_none(),
            "点「继续」之后要能重新试"
        );
        let _ = std::fs::remove_file(ledger_path(conn));
    }

    /// 认得出的「重试也没用」的失败（额度用完）⇒ 暂停整条无人值守，不是只停这一条任务。
    #[test]
    fn a_known_dead_end_failure_pauses_the_whole_connection() {
        let conn = "__sweep_test_pause";
        let _ = std::fs::remove_file(ledger_path(conn));

        assert!(paused_reason(conn).is_none(), "一开始没暂停");
        note_outcome(
            conn,
            "PJ-41",
            false,
            Some("ActionRequiredError: You've hit your usage limit. Upgrade to Cursor Pro."),
            "退出码 1",
        );
        let why = paused_reason(conn).expect("额度用完 ⇒ 整条暂停");
        assert!(why.contains("Cursor"), "原因要能看懂：{why}");

        // 上一轮的结果也要落进账本 —— 界面那颗红点读的是它（不是历史）。
        let last = last_run(conn).expect("记过结果");
        assert!(!last.ok, "这一轮是失败的");
        assert_eq!(last.detail, "退出码 1");
        assert!(!last.at.is_empty(), "得有时间");

        // 普通的失败（认不出的）只累加次数，不该暂停整条
        reset(conn);
        note_outcome(
            conn,
            "PJ-42",
            false,
            Some("error: unknown option '--nope'"),
            "退出码 1",
        );
        assert!(paused_reason(conn).is_none(), "认不出的失败只算次数");

        // 成功一轮 ⇒ 计数清零、暂停解除
        note_outcome(conn, "PJ-42", true, None, "正常结束");
        assert!(paused_reason(conn).is_none());
        let _ = std::fs::remove_file(ledger_path(conn));
    }

    /// 「继续」/ 换承接会话 = 整条重置：暂停、失败计数、退避、上次结果一起清。
    /// ⚠️ 退避也要清 —— 换会话就是因为旧会话那套不行，留着 30 分钟退避等于换了个寂寞。
    #[test]
    fn reset_clears_everything() {
        let conn = "__sweep_test_reset";
        let _ = std::fs::remove_file(ledger_path(conn));

        let t = item("PJ-1", "todo", 0, 5);
        note_fired(conn, "PJ-1");
        note_outcome(
            conn,
            "PJ-1",
            false,
            Some("ActionRequiredError: You've hit your usage limit."),
            "退出码 1",
        );
        assert!(skip_reason_in(&read(conn), &t).is_some(), "刚跑过 ⇒ 缓缓");
        assert!(paused_reason(conn).is_some(), "额度用完 ⇒ 暂停");

        reset(conn);
        assert!(paused_reason(conn).is_none(), "暂停要清");
        assert!(last_run(conn).is_none(), "红点要灭");
        assert!(
            skip_reason_in(&read(conn), &t).is_none(),
            "退避和失败计数也要清 —— 重置后立刻能再挑"
        );
        let _ = std::fs::remove_file(ledger_path(conn));
    }
}
