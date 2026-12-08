//! 会话消息链 —— 上下文的**唯一真源**。
//!
//! 为什么单独一份：`RunRecord` 是作业记录（调度 / 审计 / UI / 撤回快照），一轮一行、
//! 工具结果只留**短预览**（见 `status.rs::ToolCallRecord::result`），而且 `history::OUTPUT_CAP`
//! 会把原始输出掐到 64KB。拿它当上下文真源，等于把「回显用的摘要」当「模型读过的事实」。
//! 所以 RunRecord 只干作业的活，上下文一律从这条链读（`compaction::turns_from_chain`）。
//!
//! ⚠️ 2026-11-14 迁移完成：`prepare` / 界面占用都从链读，不再兼容轮记录拼上文的旧路。
//!    链落盘失败仍然只 WARN 不影响终态，但那轮的**过程**将进不了后文上下文 ——
//!    所以 WARN 必须盯着。
//!
//! 落法：`~/.projecty/projecty/sessions/<连接名>/<会话 id>.jsonl`，一行一条事件。
//! - `run_proactive` 是四条执行路（界面 / 定时 / 群机器人 / 无人值守）的唯一入口，
//!   `Status::finish_run` 是唯一收尾点 ⇒ 挂载只在一处（[`append_from_finish`]）。
//! - **外部 CLI 会话不建链**：它自己的 messages 链由那个 CLI 持有，我们只在
//!   `Thread.cli_session_id` 记一个续接引用（2026-10-23 用户拍板）。这类轮在这里
//!   只落一条 `external_ref`，便于回放时验证分流没串。
//! - 一轮的所有事件**一次 `write_all` 写完**：同一会话若并发收尾，两次写之间被插进
//!   别的轮 ⇒ 一轮的事件被撕成两段，配对检查就失效了（同 `history::append` 那个坑）。
//!
//! 完整性约束（接 `prepare` 前必须逐条兑现）：
//! - `complete: true` = 工具结果是模型当年收到的**完整原文**（`ToolCallRecord::full_result`，
//!   2026-11-14 迁移第①步起写入）。`false` = 只有回显短预览（迁移前的老链 / 超长
//!   未存 / 被停止的占位），当原文用之前必须检查这个标志。
//! - 每个 `tool_call` 必有且仅有一个同 `call_id` 的 `tool_result`（被停止的轮补
//!   `aborted: true`）—— 否则下一轮会带进未配对的 tool_use，API 直接 400。
//! - 每轮第一条必须是 `user`（校验见 `SessionReport::misordered_starts`）。轮记录与
//!   工具记录的时区表示不同（本地 / UTC），排序只能按绝对时刻；落盘前统一成本地时区。
//! - `plan` / `mcp_errors` / `snapshot` / `compressed_summary` 属于作业轨，不进这条链。

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::status::RunRecord;

/// 同一进程里串行化会话链文件的读-改-写。
///
/// ⚠️ 锁内部只调**不加锁**的 `load_inner` / `rewrite_inner` —— `Mutex` 不可重入，
///    嵌套一次就死锁（`history.rs` 的文件头把这个坑写得很清楚）。
static GATE: Mutex<()> = Mutex::new(());

fn gate() -> MutexGuard<'static, ()> {
    GATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// 一条会话链里的事件种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionKind {
    /// 用户这一轮的原话。
    User,
    /// 执行中插的话（只记 `applied` 的，没生效的不该进上下文）。
    Steer,
    /// 模型发起的一次工具调用。
    ToolCall,
    /// 那次调用的结果。**每个 ToolCall 必有且仅有一条配对的 ToolResult。**
    ToolResult,
    /// 模型这一轮的最终回复。
    Assistant,
    /// 一轮的边界：终态、token、是否压过。撤回按它前面的 `run_id` 截链。
    RunEnd,
    /// 外部 CLI 会话：链不归我们管，这里只记续接引用。
    ExternalRef,
}

/// 一行事件。字段刻意稀疏：不相关的种类不落键，回放时一眼看得出这行是什么。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionEvent {
    /// 关联到 `RunRecord.id`（双轨的接线柱）。
    pub run_id: String,
    /// 归属会话（文件也按它分，两者必须一致）。
    pub thread_id: String,
    /// 轮内序号，排序后从 0 连续递增。
    #[serde(default)]
    pub seq: u32,
    /// 事件时刻（RFC3339）。排序键。
    pub at: String,
    pub kind: SessionKind,
    /// User / Steer / Assistant / ToolResult / RunEnd 的正文。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// ToolCall / ToolResult 的配对键（= `ToolCallRecord.id`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    /// 工具名。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// 工具**完整入参 JSON**。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Value>,
    /// RunEnd / ExternalRef 的终态（ok / failed / stopped）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// ExternalRef 的续接句柄（CLI 自己的 `ses_…`）。没认领到就是 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_session_id: Option<String>,
    /// ToolResult 是否是**完整字节**（`ToolCallRecord::full_result` 有货 ⇒ true）。
    /// false = 只有回显短预览（老链 / 超长未存 / 被停止的占位），接真源前不许当原文用。
    #[serde(default, skip_serializing_if = "is_false")]
    pub complete: bool,
    /// ToolResult 是补的占位（这步被停止 / 没等到结果），不是真实结果。
    #[serde(default, skip_serializing_if = "is_false")]
    pub aborted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    /// 这一轮起跑前压过一次（边界事件，摘要正文在会话上，不重复进链）。
    #[serde(default, skip_serializing_if = "is_false")]
    pub compressed: bool,
    /// 这一轮的工作目录（挂在 `user` 事件上）。上文里「换了目录要标注」靠它 ——
    /// 链是上下文唯一真源之后，这个信息只存在这里，轮记录不再参与拼上文。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workdir: Option<String>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// 造一条「字段全空」的底，后面用 `..blank()` 覆盖需要的几个。
fn blank(run_id: &str, thread_id: &str) -> SessionEvent {
    SessionEvent {
        run_id: run_id.to_owned(),
        thread_id: thread_id.to_owned(),
        seq: 0,
        at: String::new(),
        kind: SessionKind::User,
        text: None,
        call_id: None,
        tool: None,
        args: None,
        status: None,
        cli_session_id: None,
        complete: false,
        aborted: false,
        input_tokens: None,
        output_tokens: None,
        compressed: false,
        workdir: None,
    }
}

/// 排序键：能解析成 RFC3339 的用**绝对时刻**（不同 offset 也能比），解析不了的按
/// 原字符串排在后面（单测里的假时间不该被当成 1970 年塞到最前面）。
fn sort_instant(s: &str) -> (u8, i64, &str) {
    match chrono::DateTime::parse_from_rfc3339(s) {
        Ok(d) => (
            0,
            d.timestamp() * 1_000_000_000 + i64::from(d.timestamp_subsec_nanos()),
            "",
        ),
        Err(_) => (1, 0, s),
    }
}

/// 一条轮次 → 一组有序事件。纯函数：不碰盘、不调模型，便于单测与真实记录回放。
///
/// ⚠️ 排序用**稳定排序**（`slice::sort_by` 是稳定的）：`tool_call` 与没有
///    `finished_at` 的 `tool_result` 时刻相同，生成顺序保证调用在结果前面。
pub fn events_for_run(rec: &RunRecord) -> Vec<SessionEvent> {
    let base = blank(&rec.id, &rec.thread_id);
    let started = rec.at.clone();
    let ended = rec.finished_at.clone().unwrap_or_else(|| started.clone());

    // 分流：用了外部 CLI ⇒ 链在它自己手里，我们只认领一个 session id。
    // 这是产品约定（threads.rs:77-84，2026-10-23 用户），不是「待合并的分支」。
    if !rec.builtin {
        return vec![SessionEvent {
            at: ended,
            kind: SessionKind::ExternalRef,
            cli_session_id: rec.cli_session_id.clone(),
            status: rec.status.clone(),
            text: Some("外部 CLI 持有这条会话的消息链，这里只记续接引用".to_owned()),
            ..base
        }];
    }

    let mut out: Vec<SessionEvent> = Vec::new();

    // ① 用户原话。prompt 是「我说过什么」，不是喂模型的整段指令；工作目录挂在这一条上
    //    （上文「换目录标注」从链渲染，轮记录不参与拼上文）。
    let said = rec
        .prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("（这一轮没有留下原话）");
    out.push(SessionEvent {
        at: started,
        kind: SessionKind::User,
        text: Some(said.to_owned()),
        workdir: rec.workdir.clone(),
        ..base.clone()
    });

    // ② 执行中插的话：只有模型真听到了的才是对话内容。
    for s in &rec.steers {
        if !s.applied {
            continue;
        }
        out.push(SessionEvent {
            at: s.at.clone(),
            kind: SessionKind::Steer,
            text: Some(s.text.clone()),
            ..base.clone()
        });
    }

    // ③ 工具调用 + **必有**的配对结果。
    for c in &rec.tool_calls {
        out.push(SessionEvent {
            at: c.at.clone(),
            kind: SessionKind::ToolCall,
            call_id: Some(c.id.clone()),
            tool: Some(c.name.clone()),
            args: c.args.clone(),
            text: if c.hint.is_empty() {
                None
            } else {
                Some(c.hint.clone())
            },
            ..base.clone()
        });

        let answered = c.is_error.is_some()
            || c.result.is_some()
            || c.error.is_some()
            || c.finished_at.is_some();
        // 链真源优先 `full_result`（迁移第①步，2026-11-14）：那是模型当年收到的
        // **完整原文** —— 失败轮里它就是错误原文本身，不用再分叉。没有它（迁移前
        // 落盘的老链 / 超长未存 / 被停止的占位）才退回短预览，并诚实标 `complete=false`。
        let (text, complete) = if let Some(full) = c.full_result.as_deref() {
            (full.to_owned(), true)
        } else {
            (
                c.error
                    .clone()
                    .or_else(|| c.result.clone())
                    .unwrap_or_else(|| "（这一步被停止 / 没等到结果）".to_owned()),
                false,
            )
        };
        out.push(SessionEvent {
            at: c.finished_at.clone().unwrap_or_else(|| c.at.clone()),
            kind: SessionKind::ToolResult,
            call_id: Some(c.id.clone()),
            tool: Some(c.name.clone()),
            text: Some(text),
            complete,
            aborted: !answered,
            ..base.clone()
        });
    }

    // ④ 最终回复。空回复不造一条空 assistant —— 将来接 prepare 时空消息块会报错。
    if let Some(reply) = rec.reply.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        out.push(SessionEvent {
            at: ended.clone(),
            kind: SessionKind::Assistant,
            text: Some(reply.to_owned()),
            ..base.clone()
        });
    }

    // ⑤ 轮边界。detail 是当时的终态说明，回放定位用；接 prepare 时整条 RunEnd 会被跳过。
    out.push(SessionEvent {
        at: ended,
        kind: SessionKind::RunEnd,
        status: rec.status.clone(),
        text: if rec.detail.is_empty() {
            None
        } else {
            Some(rec.detail.clone())
        },
        input_tokens: rec.input_tokens,
        output_tokens: rec.output_tokens,
        compressed: rec.compressed_dropped.is_some(),
        ..base.clone()
    });

    // ⚠️ 轮记录（rec.at / finished_at）是本地时区（+08:00），工具记录是 UTC（+00:00）。
    //    排序必须按绝对时刻，不能按字符串比大小，否则 "20:13+08" 会排在 "12:13Z"
    //    之后 ⇒ 用户原话被挤到所有工具调用后面，模型就成了「先干活、后听见指令」。
    out.sort_by(|a, b| sort_instant(&a.at).cmp(&sort_instant(&b.at)));

    // 落盘前把时刻统一成**同一种表示**（系统本地时区）：同一份文件里混两种 offset
    // 排序不受影响（上面按绝对时刻比），但翻文件 / 肉眼对时间线会别扭。解析不了的
    // （测试里的假时间）保持原样。
    for e in &mut out {
        if let Ok(d) = chrono::DateTime::parse_from_rfc3339(&e.at) {
            e.at = d.with_timezone(&chrono::Local).to_rfc3339();
        }
    }
    for (i, e) in out.iter_mut().enumerate() {
        e.seq = i as u32;
    }
    out
}

fn dir_for(conn: &str) -> PathBuf {
    crate::projecty_dir()
        .join("sessions")
        .join(crate::history::safe_filename(conn))
}

fn file_for(conn: &str, thread_id: &str) -> PathBuf {
    dir_for(conn).join(format!(
        "{}.jsonl",
        crate::history::safe_filename(thread_id)
    ))
}

/// 读整条链。**不加锁**（调用方持锁），坏行跳过并留 WARN —— 一条写坏的行不该让
/// 整条会话链读不出来，更不能让 `finish_run` 因为读失败而炸掉。
fn load_inner(path: &Path) -> Result<Vec<SessionEvent>> {
    let fh = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("打开会话链 {}", path.display())),
    };
    let mut out = Vec::new();
    for (i, line) in std::io::BufReader::new(fh).lines().enumerate() {
        let line = line.unwrap_or_default();
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<SessionEvent>(&line) {
            Ok(e) => out.push(e),
            Err(e) => tracing::warn!(
                path = %path.display(),
                line = i + 1,
                error = %e,
                "会话链有一行读不出来，跳过"
            ),
        }
    }
    Ok(out)
}

/// 整份重写（临时文件 + rename，防中途断电留半截）。**不加锁**。
fn rewrite_inner(path: &Path, events: &[SessionEvent]) -> Result<()> {
    let mut text = String::new();
    for e in events {
        text.push_str(&serde_json::to_string(e)?);
        text.push('\n');
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("建会话链目录 {}", parent.display()))?;
    }
    let tmp = path.with_extension("jsonl.tmp");
    std::fs::write(&tmp, text).with_context(|| format!("写会话链临时文件 {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("落会话链 {}", path.display()))?;
    Ok(())
}

/// 读整条链（公开给回放 / 校验用）。
pub fn load(conn: &str, thread_id: &str) -> Result<Vec<SessionEvent>> {
    let _g = gate();
    load_inner(&file_for(conn, thread_id))
}

/// 收尾时把这一轮 append 进它所属会话的链。返回 `false` = 已经写过了（幂等）。
///
/// 幂等键就是 `run_id`：`persist_run` 对同一 id 会 append 多行「后写赢」，僵尸回收 / 补
/// CLI 会话 id 也可能再走一次收尾。链里同一轮出现两遍会直接毁掉配对检查。
///
/// ⚠️ 调用方必须吞掉 Err 并只留 WARN：落盘失败不该影响任何一轮的终态，
///    但链是上下文唯一真源 —— 这轮的过程将进不了后文上下文，WARN 必须盯着
///    （降级路径见 `error-matrix.md` 的「记忆存储」一行）。
pub fn append_run(conn: &str, thread_id: &str, rec: &RunRecord) -> Result<bool> {
    debug_assert_eq!(
        rec.thread_id, thread_id,
        "链落在哪份文件由参数定，两者必须一致"
    );
    let events = events_for_run(rec);
    if events.is_empty() {
        return Ok(false);
    }
    let _g = gate();
    let path = file_for(conn, thread_id);
    if load_inner(&path)?.iter().any(|e| e.run_id == rec.id) {
        return Ok(false);
    }
    // ⚠️ 一次 write_all 把整轮写完：见文件头「一轮被撕成两段」那个坑。
    let mut buf = String::new();
    for e in &events {
        buf.push_str(&serde_json::to_string(e)?);
        buf.push('\n');
    }
    std::fs::create_dir_all(dir_for(conn))
        .with_context(|| format!("建会话目录 {}", dir_for(conn).display()))?;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("追加会话链到 {}", path.display()))?;
    f.write_all(buf.as_bytes())
        .with_context(|| format!("写会话链 {}", path.display()))?;
    Ok(true)
}

/// `Status::finish_run` 的唯一挂载点。绝不把 Err 抛回主链路（写盘失败不该把一轮「完成」
/// 变成「失败」），但**把结果交回调用方**：`false` = 这轮的过程没进链，
/// 于是下一轮模型不记得这段 —— 调用方要把它记进轮次、让界面看得见。
pub fn append_from_finish(conn: &str, thread_id: &str, rec: &RunRecord) -> bool {
    if thread_id.is_empty() {
        return true;
    }
    match append_run(conn, thread_id, rec) {
        Ok(true) => {
            tracing::debug!(
                connection = %conn,
                thread = %thread_id,
                run = %rec.id,
                events = events_for_run(rec).len(),
                "会话链：本轮事件已落盘（上下文唯一真源）"
            );
            true
        }
        Ok(false) => true,
        Err(e) => {
            tracing::warn!(
                connection = %conn,
                thread = %thread_id,
                run = %rec.id,
                error = %format!("{e:#}"),
                "会话链落盘失败（不影响本轮结果，但这轮的过程进不了后文上下文）"
            );
            false
        }
    }
}

/// 撤回：**删掉这一轮及其之后的全部事件**，只留它前面的。返回截掉几条。
/// 跟 `history::truncate_from` 成对调用，否则「文件退回去了、上下文还留着」＝退了一半。
pub fn truncate_from(conn: &str, thread_id: &str, run_id: &str) -> Result<usize> {
    let _g = gate();
    let path = file_for(conn, thread_id);
    let events = load_inner(&path)?;
    let Some(pos) = events.iter().position(|e| e.run_id == run_id) else {
        return Ok(0);
    };
    rewrite_inner(&path, &events[..pos])?;
    Ok(events.len() - pos)
}

/// 删整条会话时跟着删链文件。返回 `false` = 本来就没有。
pub fn remove_thread(conn: &str, thread_id: &str) -> Result<bool> {
    let _g = gate();
    match std::fs::remove_file(file_for(conn, thread_id)) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).context("删会话链文件"),
    }
}

/// 链形状自检报告。回放 / 切真源前的门禁就用它。
#[derive(Debug, Default, Clone, Serialize)]
pub struct SessionReport {
    pub events: usize,
    pub runs: usize,
    pub external_refs: usize,
    /// 有 ToolCall 没有配对 ToolResult（或反过来）的 call_id。
    pub dangling_calls: Vec<String>,
    /// 轮内 seq 不连续的轮数。
    pub seq_gaps: usize,
    /// 同一 run 的事件在文件里被别的 run 插开（原子 append 失效）。
    pub interleaved_runs: bool,
    /// 外部 CLI 轮里混进了我们自己的消息事件（分流串了）。
    pub external_mixed: bool,
    /// 有 `user` 却没排在这一轮第一条的 run_id（时区混着比字符串就会这样）。
    pub misordered_starts: Vec<String>,
}

impl SessionReport {
    pub fn is_valid(&self) -> bool {
        self.dangling_calls.is_empty()
            && self.seq_gaps == 0
            && !self.interleaved_runs
            && !self.external_mixed
            && self.misordered_starts.is_empty()
    }
}

/// 校验一条会话链。纯读，不改盘（回放 / 单测的便捷入口；诊断端点走 `verify_events`
/// 以免同一份文件读两次）。
#[cfg(test)]
fn verify(conn: &str, thread_id: &str) -> Result<SessionReport> {
    let events = load(conn, thread_id)?;
    Ok(verify_events(&events))
}

/// 对已在内存里的一组事件做同样的校验 —— 诊断端点 / 回放只该读一次盘。
pub fn verify_events(events: &[SessionEvent]) -> SessionReport {
    let mut report = SessionReport {
        events: events.len(),
        ..SessionReport::default()
    };

    // 轮次分组：按文件顺序，出现新 run 就开一组；之后再见到旧 run ⇒ 被插开了。
    let mut groups: Vec<(String, Vec<&SessionEvent>)> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut closed: HashSet<String> = HashSet::new();
    for e in events {
        if let Some(&i) = index.get(&e.run_id) {
            if closed.contains(&e.run_id) {
                report.interleaved_runs = true;
            }
            groups[i].1.push(e);
        } else {
            for (id, _) in &groups {
                if *id != e.run_id {
                    closed.insert(id.clone());
                }
            }
            index.insert(e.run_id.clone(), groups.len());
            groups.push((e.run_id.clone(), vec![e]));
        }
    }
    report.runs = groups.len();

    for (rid, group) in &groups {
        // 有 User 却不在第一条 ⇒ 顺序坏了（本地 +08 与 UTC Z 直接比字符串那次就是）。
        // 外部 CLI 组只有一条 ExternalRef，压根没有 User，跳过。
        let has_user = group.iter().any(|e| e.kind == SessionKind::User);
        let starts_with_user = matches!(group.first(), Some(e) if e.kind == SessionKind::User);
        if has_user && !starts_with_user {
            report.misordered_starts.push(rid.clone());
        }
        for (i, e) in group.iter().enumerate() {
            if e.seq as usize != i {
                report.seq_gaps += 1;
                break;
            }
        }
        let calls: HashMap<&str, usize> = group
            .iter()
            .filter(|e| e.kind == SessionKind::ToolCall)
            .filter_map(|e| e.call_id.as_deref())
            .fold(HashMap::new(), |mut m, id| {
                *m.entry(id).or_insert(0) += 1;
                m
            });
        let results: HashMap<&str, usize> = group
            .iter()
            .filter(|e| e.kind == SessionKind::ToolResult)
            .filter_map(|e| e.call_id.as_deref())
            .fold(HashMap::new(), |mut m, id| {
                *m.entry(id).or_insert(0) += 1;
                m
            });
        let mut ids: HashSet<&str> = calls.keys().copied().collect();
        ids.extend(results.keys().copied());
        let mut bad: Vec<String> = ids
            .into_iter()
            .filter(|id| {
                calls.get(id).copied().unwrap_or(0) != 1
                    || results.get(id).copied().unwrap_or(0) != 1
            })
            .map(str::to_owned)
            .collect();
        bad.sort();
        report.dangling_calls.extend(bad);

        let has_ref = group
            .iter()
            .any(|e| e.kind == SessionKind::ExternalRef);
        if has_ref {
            report.external_refs += 1;
            if group.len() != 1 {
                report.external_mixed = true;
            }
        }
    }
    report.misordered_starts.sort();
    report.misordered_starts.dedup();
    report
}

#[cfg(test)]
// ⚠️ 时区相关用例按 Asia/Shanghai 编写；本地跑用 `TZ=Asia/Shanghai cargo test`，
//    CI 已固定该时区（见 .github/workflows/ci.yml）。
mod tests {
    use super::*;
    use serde_json::json;

    /// 用 JSON 造 RunRecord：字段增减时不用跟着改一堆字面量。
    fn rec(extra: Value) -> RunRecord {
        let mut v = json!({
            "at": "2026-11-14T10:00:00.000Z",
            "finished_at": "2026-11-14T10:01:00.000Z",
            "status": "ok",
            "event_type": "manual.run",
            "task_key": null,
            "program": "Projecty Agent",
            "ok": true,
            "detail": "完成",
            "thread_id": "t1",
            "builtin": true
        });
        if let (Some(base), Some(add)) = (v.as_object_mut(), extra.as_object()) {
            for (k, val) in add {
                base.insert(k.clone(), val.clone());
            }
        }
        serde_json::from_value(v).expect("构造 RunRecord")
    }

    /// 要落盘的轮次：thread_id 必须跟 `append_run` 的第二个参数一致
    /// （生产里那道 `debug_assert_eq!` 是双轨的接线护栏，不许在测试里绕过）。
    fn rec_in(thread_id: &str, extra: Value) -> RunRecord {
        let mut r = rec(extra);
        r.thread_id = thread_id.to_owned();
        r
    }

    fn conn() -> String {
        format!("sessions-test-{}", std::process::id())
    }

    fn cleanup(c: &str, t: &str) {
        let _ = remove_thread(c, t);
    }

    fn kinds(events: &[SessionEvent]) -> Vec<SessionKind> {
        events.iter().map(|e| e.kind).collect()
    }

    /// 内置一轮：用户 → 工具调用/配对结果 → 终回复 → 边界，seq 连续。
    #[test]
    fn builtin_run_builds_a_paired_chain() {
        let r = rec(json!({
            "id": "run-1",
            "prompt": "修一下构建",
            "reply": "改好了，构建通过",
            "tool_calls": [{
                "id": "call-1",
                "name": "run_command",
                "hint": "cargo test",
                "args": {"command": "cargo test"},
                "result": "ok",
                "is_error": false,
                "at": "2026-11-14T10:00:10.000Z",
                "finished_at": "2026-11-14T10:00:20.000Z"
            }]
        }));
        let e = events_for_run(&r);
        assert_eq!(
            kinds(&e),
            [
                SessionKind::User,
                SessionKind::ToolCall,
                SessionKind::ToolResult,
                SessionKind::Assistant,
                SessionKind::RunEnd,
            ]
        );
        assert!(e.iter().enumerate().all(|(i, x)| x.seq as usize == i));
        assert!(e.iter().all(|x| x.run_id == "run-1" && x.thread_id == "t1"));
        assert_eq!(e[1].call_id.as_deref(), Some("call-1"));
        assert_eq!(e[2].call_id.as_deref(), Some("call-1"));
        assert!(!e[2].aborted);
        assert!(!e[2].complete, "短预览不许冒充完整字节");
        assert_eq!(e[4].text.as_deref(), Some("完成"));
        assert_eq!(e[4].status.as_deref(), Some("ok"));
    }

    /// 迁移第①步：记录带 `full_result` ⇒ 链事件标 `complete=true`、正文就是完整原文
    ///（优先于短预览，也优先于错误短文 —— 失败轮的 full_result 本身就是错误原文）。
    #[test]
    fn full_result_becomes_complete_chain_text() {
        let r = rec(json!({
            "id": "run-full",
            "prompt": "看看这个文件",
            "reply": "看完了",
            "tool_calls": [
                {
                    "id": "call-ok",
                    "name": "read_file",
                    "hint": "a.rs",
                    "result": "fn main() {}（这是 2000 字内的短预览）",
                    "full_result": "fn main() {\n    // 这里有完整字节，比预览长得多\n}",
                    "is_error": false,
                    "at": "2026-11-14T10:00:10.000Z",
                    "finished_at": "2026-11-14T10:00:11.000Z"
                },
                {
                    "id": "call-err",
                    "name": "run_command",
                    "hint": "cargo build",
                    "result": "error[E0308]…（短预览）",
                    "error": "error[E0308]…（600 字错误短文）",
                    "full_result": "error[E0308]: mismatched types\n完整错误原文，一行不截",
                    "is_error": true,
                    "at": "2026-11-14T10:00:20.000Z",
                    "finished_at": "2026-11-14T10:00:21.000Z"
                },
                {
                    "id": "call-old",
                    "name": "get_task",
                    "hint": "A-1",
                    "result": "老记录没有 full_result",
                    "is_error": false,
                    "at": "2026-11-14T10:00:30.000Z",
                    "finished_at": "2026-11-14T10:00:31.000Z"
                }
            ]
        }));
        let e = events_for_run(&r);
        let results: Vec<&SessionEvent> = e
            .iter()
            .filter(|x| x.kind == SessionKind::ToolResult)
            .collect();
        assert_eq!(results.len(), 3);
        // 完整原文优先于一切短预览；成功与失败都一样。
        assert!(results[0].complete);
        assert!(results[0]
            .text
            .as_deref()
            .unwrap()
            .contains("比预览长得多"));
        assert!(results[1].complete);
        assert!(results[1].text.as_deref().unwrap().contains("一行不截"));
        // 没有 full_result 的老记录：退回短预览，诚实标 false。
        assert!(!results[2].complete);
        assert_eq!(results[2].text.as_deref(), Some("老记录没有 full_result"));
    }

    /// 真实跑出来的链里发现的坑：轮记录用 `+08:00`、工具记录用 `+00:00`。
    /// 按字符串排会把用户原话挤到工具调用之后（20:13+08 > 12:13Z），按绝对时刻
    /// 排必须仍是 user → tool_call → tool_result → assistant → run_end；
    /// 且落盘前统一成同一时区表示（全本地），同一份文件里不许混两种 offset。
    #[test]
    fn mixed_timezones_keep_user_first() {
        let r = rec(json!({
            "id": "run-tz",
            "at": "2026-11-14T20:13:22.008472+08:00",
            "finished_at": "2026-11-14T20:19:52.706526+08:00",
            "prompt": "干活",
            "reply": "干完了",
            "tool_calls": [{
                "id": "call-tz",
                "name": "run_command",
                "result": "ok",
                "at": "2026-11-14T12:13:23.268335+00:00",
                "finished_at": "2026-11-14T12:13:23.850649+00:00"
            }]
        }));
        let e = events_for_run(&r);
        assert_eq!(
            kinds(&e),
            [
                SessionKind::User,
                SessionKind::ToolCall,
                SessionKind::ToolResult,
                SessionKind::Assistant,
                SessionKind::RunEnd,
            ]
        );
        assert!(verify_events(&e).is_valid());
        // 时刻没变（只换表示）：12:13:23Z ≡ 20:13:23+08
        let offsets: Vec<&str> = e.iter().map(|x| &x.at[x.at.len() - 6..]).collect();
        assert!(
            offsets.iter().all(|o| *o == offsets[0]),
            "同一份链里不许混 offset: {offsets:?}"
        );
        let call_at = &e[1].at;
        assert!(
            call_at.contains("T20:13:23"),
            "UTC 工具时刻应换成等值的本地表示: {call_at}"
        );
    }

    /// 顺序错了不许还报 valid —— 校验本身要能抓到「user 不在第一条」。
    #[test]
    fn verify_flags_a_misordered_start() {
        let r = rec(json!({
            "id": "run-bad",
            "prompt": "干活",
            "reply": "干完了",
            "tool_calls": [{
                "id": "c1", "name": "grep", "result": "ok",
                "at": "2026-11-14T10:00:10.000Z"
            }]
        }));
        let mut e = events_for_run(&r);
        e.rotate_left(1); // 把 user 挪到工具后面，只错在顺序上
        for (i, x) in e.iter_mut().enumerate() {
            x.seq = i as u32;
        }
        let report = verify_events(&e);
        assert!(!report.is_valid());
        assert_eq!(report.misordered_starts, vec!["run-bad".to_owned()]);
    }

    /// 外部 CLI 轮：只一条引用，绝不建我们的链。
    #[test]
    fn external_cli_run_is_only_a_reference() {
        let r = rec(json!({
            "id": "run-cli",
            "builtin": false,
            "cli_session_id": "ses_opencode_1",
            "prompt": "看看构建",
            "reply": "看了",
            "tool_calls": [{
                "id": "call-x", "name": "grep", "at": "2026-11-14T10:00:10.000Z"
            }]
        }));
        let e = events_for_run(&r);
        assert_eq!(kinds(&e), [SessionKind::ExternalRef]);
        assert_eq!(e[0].cli_session_id.as_deref(), Some("ses_opencode_1"));
        assert_eq!(e[0].seq, 0);
    }

    /// 被停止的轮：没等到结果的工具调用也必须补一条配对的 aborted 结果，
    /// 否则下一轮会带进 dangling tool_use（opencode issue #5750 的 API 400）。
    #[test]
    fn stopped_run_never_leaves_a_dangling_tool_call() {
        let r = rec(json!({
            "id": "run-stopped",
            "status": "stopped",
            "ok": false,
            "prompt": "继续",
            "tool_calls": [{
                "id": "call-hang", "name": "run_command",
                "at": "2026-11-14T10:00:30.000Z"
            }]
        }));
        let e = events_for_run(&r);
        let results: Vec<&SessionEvent> = e
            .iter()
            .filter(|x| x.kind == SessionKind::ToolResult)
            .collect();
        assert_eq!(results.len(), 1);
        assert!(results[0].aborted);
        assert_eq!(results[0].call_id.as_deref(), Some("call-hang"));
        assert!(e
            .iter()
            .all(|x| x.kind != SessionKind::Assistant), "没有正文就不造空 assistant");
    }

    /// 幂等：同一 run_id 再 append 一次，链里不能出现两轮。
    #[test]
    fn append_run_is_idempotent() {
        let (c, t) = (conn(), "t-idem");
        cleanup(&c, t);
        let r = rec_in(t, json!({"id": "run-a", "prompt": "第一句", "reply": "答一句"}));
        assert!(append_run(&c, t, &r).expect("第一次写"));
        assert!(!append_run(&c, t, &r).expect("第二次应跳过"));
        let report = verify(&c, t).expect("校验");
        assert_eq!(report.runs, 1);
        assert_eq!(report.events, 3, "user + assistant + run_end");
        assert!(report.is_valid(), "{report:?}");
        cleanup(&c, t);
    }

    /// 并发收尾：两轮各自一次性写入，事件不交错、配对不串。
    #[test]
    fn concurrent_appends_keep_each_run_atomic() {
        use std::thread;
        let (c, t) = (conn(), "t-concurrent");
        cleanup(&c, t);
        let mut handles = Vec::new();
        for i in 0..8 {
            let c = c.clone();
            let t = t.to_owned();
            handles.push(thread::spawn(move || {
                let r = rec_in(&t, json!({
                    "id": format!("run-{i}"),
                    "prompt": format!("第 {i} 句"),
                    "reply": format!("答 {i}"),
                    "tool_calls": [{
                        "id": format!("call-{i}"), "name": "grep",
                        "result": "ok", "is_error": false,
                        "at": "2026-11-14T10:00:10.000Z"
                    }]
                }));
                append_run(&c, &t, &r).expect("并发写")
            }));
        }
        for h in handles {
            h.join().expect("线程没崩");
        }
        let report = verify(&c, t).expect("校验");
        assert_eq!(report.runs, 8);
        assert_eq!(report.events, 8 * 5, "每轮 user/call/result/assistant/end");
        assert!(report.is_valid(), "{report:?}");
        cleanup(&c, t);
    }

    /// 轮内时间排序：用户最早、结果跟在调用后、边界最后。
    #[test]
    fn events_are_ordered_by_time_with_stable_pairs() {
        let r = rec(json!({
            "id": "run-order",
            "prompt": "开始",
            "reply": "结束",
            "steers": [{"text": "顺便看下日志", "at": "2026-11-14T10:00:25.000Z", "applied": true},
                       {"text": "没听到的", "at": "2026-11-14T10:00:26.000Z", "applied": false}],
            "tool_calls": [{
                "id": "call-1", "name": "grep",
                "result": "ok", "is_error": false,
                "at": "2026-11-14T10:00:10.000Z",
                "finished_at": "2026-11-14T10:00:30.000Z"
            }]
        }));
        let e = events_for_run(&r);
        assert_eq!(
            kinds(&e),
            [
                SessionKind::User,
                SessionKind::ToolCall,
                SessionKind::Steer,
                SessionKind::ToolResult,
                SessionKind::Assistant,
                SessionKind::RunEnd,
            ]
        );
        assert_eq!(e.iter().filter(|x| x.kind == SessionKind::Steer).count(), 1);
    }

    /// 撤回：截掉这一轮及其之后的事件，前面的原样保留。
    #[test]
    fn truncate_from_drops_the_run_and_everything_after() {
        let (c, t) = (conn(), "t-rewind");
        cleanup(&c, t);
        for id in ["run-1", "run-2", "run-3"] {
            let r = rec_in(t, json!({"id": id, "prompt": id, "reply": "答"}));
            assert!(append_run(&c, t, &r).expect("写"));
        }
        assert_eq!(truncate_from(&c, t, "run-2").expect("撤回"), 6);
        let report = verify(&c, t).expect("校验");
        assert_eq!(report.runs, 1);
        assert_eq!(report.events, 3);
        assert!(report.is_valid(), "{report:?}");
        let left = load(&c, t).expect("读");
        assert!(left.iter().all(|e| e.run_id == "run-1"));
        assert_eq!(truncate_from(&c, t, "不存在的轮").expect("没找到"), 0);
        cleanup(&c, t);
    }

    /// 删整条会话：链文件跟着走，重复删不报错。
    #[test]
    fn remove_thread_drops_the_chain_file() {
        let (c, t) = (conn(), "t-remove");
        cleanup(&c, t);
        let r = rec_in(t, json!({"id": "run-1", "prompt": "一句", "reply": "答"}));
        append_run(&c, t, &r).expect("写");
        assert!(remove_thread(&c, t).expect("删"));
        assert!(!remove_thread(&c, t).expect("再删"));
        assert!(load(&c, t).expect("读空链").is_empty());
    }

    /// 坏行容错：一行写坏了不该让整条链读不出来。
    #[test]
    fn a_corrupt_line_is_skipped_not_fatal() {
        let (c, t) = (conn(), "t-corrupt");
        cleanup(&c, t);
        let r = rec_in(t, json!({"id": "run-1", "prompt": "一句", "reply": "答"}));
        append_run(&c, t, &r).expect("写");
        let path = file_for(&c, t);
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("打开");
        f.write_all(b"{not json}\n").expect("塞一行坏数据");
        let report = verify(&c, t).expect("校验");
        assert_eq!(report.events, 3);
        assert!(report.is_valid(), "{report:?}");
        cleanup(&c, t);
    }

    /// 空输入：没有 prompt / reply / 工具也不许炸，链至少要有 user + 边界。
    #[test]
    fn sparse_run_still_has_a_valid_boundary() {
        let r = rec(json!({"id": "run-sparse", "at": "2026-11-14T10:00:00.000Z",
                          "finished_at": "2026-11-14T10:00:01.000Z", "detail": ""}));
        let e = events_for_run(&r);
        assert_eq!(kinds(&e), [SessionKind::User, SessionKind::RunEnd]);
        assert_eq!(e[0].text.as_deref(), Some("（这一轮没有留下原话）"));
        assert!(!e[1].compressed);
    }

    /// 外部 CLI 轮和内置轮混在同一条会话里：分流不串、校验通过。
    #[test]
    fn mixed_providers_on_one_thread_verify_clean() {
        let (c, t) = (conn(), "t-mixed");
        cleanup(&c, t);
        let builtin = rec_in(t, json!({"id": "run-b", "prompt": "内置", "reply": "答"}));
        let external = rec_in(t, json!({"id": "run-c", "builtin": false,
                                        "cli_session_id": "ses_x"}));
        assert!(append_run(&c, t, &builtin).expect("写内置"));
        assert!(append_run(&c, t, &external).expect("写外部"));
        let report = verify(&c, t).expect("校验");
        assert_eq!(report.external_refs, 1);
        assert_eq!(report.runs, 2);
        assert!(report.is_valid(), "{report:?}");
        cleanup(&c, t);
    }

    /// 真实历史回放（opt-in，默认跳过）：
    /// `PROJECTY_REPLAY_HISTORY=<history/<连接>/<会话>.jsonl> cargo test replay_real_history -- --nocapture`
    ///
    /// ⚠️ **只读**：不写任何链文件、不打印任何正文（对话里可能有凭据 / PII），
    ///    只统计事件种类与校验报告。用来回答「这套 schema 在真实长会话上是什么形状」。
    #[test]
    fn replay_real_history_when_env_is_set() {
        let Ok(path) = std::env::var("PROJECTY_REPLAY_HISTORY") else {
            return;
        };
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("读 {path}: {e}"));
        let mut all: Vec<SessionEvent> = Vec::new();
        let mut per_run: Vec<(String, usize, bool)> = Vec::new();
        let mut unparsed = 0usize;
        for line in text.lines() {
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<RunRecord>(line) {
                Ok(r) => {
                    let e = events_for_run(&r);
                    per_run.push((
                        r.id.clone(),
                        e.len(),
                        e.iter().any(|x| x.kind == SessionKind::ExternalRef),
                    ));
                    all.extend(e);
                }
                Err(_) => unparsed += 1,
            }
        }
        let report = verify_events(&all);
        let kinds = all.iter().fold(std::collections::BTreeMap::new(), |mut m, e| {
            let k = format!("{:?}", e.kind);
            *m.entry(k).or_insert(0usize) += 1;
            m
        });
        println!("回放文件: {path}");
        println!("轮次: {}（读不出的行 {unparsed}）", per_run.len());
        for (id, n, external) in &per_run {
            println!("  {id}: {n} 条事件{}", if *external { " [外部 CLI 引用]" } else { "" });
        }
        println!("事件种类: {kinds:?}");
        println!(
            "校验: {:?} valid={} 未配对调用={} 短预览结果={}",
            report,
            report.is_valid(),
            report.dangling_calls.len(),
            all.iter()
                .filter(|e| e.kind == SessionKind::ToolResult && !e.complete)
                .count()
        );
        assert!(!all.is_empty(), "回放文件里一轮都没解析出来");
        assert!(report.is_valid(), "真实历史回放校验不过: {report:?}");
    }
}
