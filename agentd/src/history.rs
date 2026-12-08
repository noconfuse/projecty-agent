//! 运行历史：**每条会话一份 jsonl**，永久保留。
//!
//! - 轮次：`~/.projecty/projecty/history/<连接名>/<会话 id>.jsonl`
//!   一行 = 一轮（`RunRecord` 的序列化，**不带** `stdout` / `stderr`）
//! - 原始输出：`~/.projecty/projecty/logs/<执行 id>.json`（`RunOutput`，一轮一个文件）
//! - 渲染后时间线：`~/.projecty/projecty/logs/<执行 id>-lines.json`（一轮一个文件）
//!   —— **回显读这份**，不是拿被裁过的 stdout 反解析（2026-11-09 改，见 `save_lines`）。
//! - 两边名字里的特殊字符都换成 `_`（[`safe_filename`] 是唯一映射）
//!
//! ⚠️⚠️ **不留兼容层**（2026-11-02 用户拍板：「直接把历史对话数据删了，完全按照新的设计来」）：
//!    旧的「每连接一份、正文塞在行里」的 jsonl 不读、不迁、不认 —— 读不到就是没有。
//!    所以 `thread_id` 是**必填**的：一条轮次必须属于某条会话，没有「先挂在连接上、
//!    等以后归会话」这种中间态。
//! ⚠️ 不做自动清理 —— 用户自己删文件。
//! ℹ️ `history/im-runs.jsonl` 是 IM 的事件去重账本（`im/state.rs`），不是执行历史，别混。

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use anyhow::{Context, Result};

use crate::status::RunRecord;

/// 同一进程里串行化历史文件的**读-改-写**。
///
/// 为什么必须有这道闸：两条写路形状不一样 ——
/// - `append`：一条 `O_APPEND` 的 `write_all`，单行原子；
/// - `remove` / `remove_thread` / `truncate_from` / `clear` / `rewrite_thread`：
///   「读全量 → 改 → 临时文件 rename」。
///
/// 两者撞在一起时，夹在「读全量」和「rename」中间追加的那条会被重写后的文件**整份盖掉**
/// —— 那次执行静默消失（界面上看像从没跑过），而且盘上不会有任何损坏痕迹可查。
/// 加了这把锁，追加要么发生在读全量之前（被读进来、跟着一起写回），要么发生在
/// rename 之后（单独追加在新文件末尾），两种都丢不了。
///
/// ⚠️ 读侧**不需要**这把锁：rename 是原子的，读到的永远是某一版完整文件。
/// ⚠️ 同一线程里**不许嵌套**（`std::sync::Mutex` 不可重入）：下面的公开写函数里
///    互相只调不加锁的内部函数（`rewrite` / `for_each_record` / `load` / `count_lines`）。
static GATE: Mutex<()> = Mutex::new(());

/// 拿写闸。别的线程 panic 导致中毒不影响文件正确性（`()` 没有不变量）⇒ 照用。
fn gate() -> MutexGuard<'static, ()> {
    GATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// 单条输出的硬上限（字节）—— 防止某个 agent 失控吐几十万行把内存打爆。
/// 超出部分从**中间**砍掉（保留头尾，中间换成一行「……（中间 N 字节已省略…）」，见 [`truncate_output`]）。
pub const OUTPUT_CAP: usize = 64 * 1024; // 64 KB

/// 一条会话最多留几轮 —— jsonl 也不能无限长。
pub const MAX_TURNS_PER_THREAD: usize = 2000;

/// 一轮的**原始输出**（外置到 `logs/<执行 id>.json`，不进轮次行）。
///
/// 为什么单独一个文件：这两段占了历史文件体积的绝大部分（实测 73%），而只有「点开
/// 这一轮看回显」才用得到 —— 拼上文、列表翻页、时间线都不碰它。放在行里，每读一条
/// 会话都要把它们解析一遍。
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct RunOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr: Option<String>,
}

impl RunOutput {
    fn is_empty(&self) -> bool {
        self.stdout.is_none() && self.stderr.is_none()
    }
}

fn history_dir() -> PathBuf {
    // ⚠️ 走 `crate::projecty_dir()`（唯一出口）—— 测试下它被换到临时目录，否则
    //    `cargo test` 会往用户真实的 `~/.projecty/projecty/history/` 里灌测试数据。
    crate::projecty_dir().join("history")
}

fn logs_dir() -> PathBuf {
    crate::projecty_dir().join("logs")
}

/// 名字 → 安全的文件名（把 `/ \ : * ? " < > |` 全换成 `_`）。
///
/// ⚠️ `pub(crate)`：`threads` 也按连接名分文件，两边必须是**同一套**映射，
///    否则同一个连接的历史和会话会落到两个不同名字的文件里。会话 id / 执行 id 也过它。
pub(crate) fn safe_filename(name: &str) -> String {
    name.chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            _ => c,
        })
        .collect()
}

/// 一个连接的历史目录（下面每条会话一个 jsonl）。
fn conn_dir(conn: &str) -> PathBuf {
    history_dir().join(safe_filename(conn))
}

/// 某条会话的轮次文件。
fn file_for(conn: &str, thread_id: &str) -> PathBuf {
    conn_dir(conn).join(format!("{}.jsonl", safe_filename(thread_id)))
}

/// 某轮执行的原始输出文件。
fn log_for(run_id: &str) -> PathBuf {
    logs_dir().join(format!("{}.json", safe_filename(run_id)))
}

/// 把一轮的原始输出落盘；空的就把它**删掉**（这一轮没有输出，是事实而非损坏）。
///
/// ⚠️ 只有 `Status::finish_run` 调它 —— 轮次行（`append`）**碰不到**输出文件：
///    同一条 run 在终态之前还会落「运行中」「补上 CLI 会话 id」两行，那些行没有输出，
///    要是跟着删，就会把已经落好的正文抹掉。
pub fn save_output(run_id: &str, out: &RunOutput) -> Result<()> {
    let path = log_for(run_id);
    if out.is_empty() {
        let _ = std::fs::remove_file(&path);
        return Ok(());
    }
    let dir = logs_dir();
    std::fs::create_dir_all(&dir).with_context(|| format!("创建日志目录 {}", dir.display()))?;
    let text = serde_json::to_string(out)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

/// 读一轮的原始输出。文件不存在 ⇒ `Ok(None)`（这一轮没输出，或老数据被清过）。
pub fn read_output(run_id: &str) -> Result<Option<RunOutput>> {
    let path = log_for(run_id);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("读输出文件 {}", path.display())),
    };
    match serde_json::from_str::<RunOutput>(&text) {
        Ok(o) => Ok(Some(o)),
        Err(e) => {
            tracing::warn!(file = %path.display(), error = %e, "输出文件解析失败，当成没有");
            Ok(None)
        }
    }
}

// ───────────────────────── 子代理（`search_agent`）走过的每一步 ─────────────────────────

/// 某轮执行的**子代理过程**文件（跟 `logs/<执行 id>.json` 同一个目录、同一个 id）。
///
/// `pub(crate)` 是给单测的：它要往这个文件里塞半条 JSON，验「读的人扛不扛得住」。
pub(crate) fn sub_log_for(run_id: &str) -> PathBuf {
    logs_dir().join(format!("{}-sub.jsonl", safe_filename(run_id)))
}

/// 子代理走的一步 —— 一行一条，边跑边追加。
///
/// ⚠️ 为什么不塞进轮次行、也不进 `RunOutput.stdout`：这是**点开那一栏才看**的东西
///    （跟原始输出一个待遇，占历史文件体积的大头），而它比原始输出更需要**实时** ——
///    子代理跑十几轮，界面那一栏要跟着长。所以一条一行、写完就追加，读的人随时能读到
///    已经写下的那些；跑完不用收尾，进程被停掉也已经落下来了。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SubStep {
    /// 哪一次子代理（一次执行里可以派好几个），形如 `sub-3`。
    pub id: String,
    /// 派活时那句话（同一个 `id` 的每一行都带着）—— 界面上面那行标题读它。
    #[serde(default)]
    pub task: String,
    /// `task` / `think` / `text` / `tool` / `err`，跟界面那套种类同名（见 `stream::KIND_*`）。
    pub kind: String,
    pub text: String,
}

/// 一个子代理：一次派活的全部步骤（按 `id` 归堆，顺序 = 派活顺序）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct SubRun {
    pub id: String,
    pub task: String,
    pub steps: Vec<SubStep>,
}

/// 追加一步。文件不存在就建（这条会话第一次派子代理）。
pub fn append_sub_step(run_id: &str, step: &SubStep) -> Result<()> {
    let _g = gate();
    let dir = logs_dir();
    std::fs::create_dir_all(&dir).with_context(|| format!("创建日志目录 {}", dir.display()))?;
    let path = sub_log_for(run_id);
    let mut fh = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("打开子代理过程文件 {}", path.display()))?;
    writeln!(fh, "{}", serde_json::to_string(step)?)
        .with_context(|| format!("写子代理过程文件 {}", path.display()))?;
    Ok(())
}

/// 这一轮的所有子代理，按派活顺序；没有就回空。
///
/// ⚠️ 认不了的那一行**跳过并记一句 warn**：追加写没有「写完再改名」那道原子性，
///    读到最后一行时可能正好撞上写了一半的半条 JSON。跳过它只是少看一步，
///    把整栏判成读不出来才是真把用户逼疯。
pub fn subs_of(run_id: &str) -> Result<Vec<SubRun>> {
    let path = sub_log_for(run_id);
    let fh = match std::fs::File::open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("读子代理过程文件 {}", path.display())),
    };
    let mut order: Vec<String> = Vec::new();
    let mut subs: std::collections::HashMap<String, SubRun> = Default::default();
    for line in BufReader::new(fh).lines() {
        let Ok(line) = line else { break };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let step: SubStep = match serde_json::from_str(line) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(file = %path.display(), error = %e, "子代理过程有一行读不出来，跳过");
                continue;
            }
        };
        if !subs.contains_key(&step.id) {
            order.push(step.id.clone());
            subs.insert(
                step.id.clone(),
                SubRun {
                    id: step.id.clone(),
                    task: step.task.clone(),
                    steps: Vec::new(),
                },
            );
        }
        subs.get_mut(&step.id).expect("刚插进去").steps.push(step);
    }
    Ok(order
        .into_iter()
        .filter_map(|id| subs.remove(&id))
        .collect())
}

/// 一轮的**渲染后时间线**：界面左侧那一行行长什么样，就原样存什么。
///
/// 为什么单独一份：原始 `stdout` 是事件流原文，落盘前会被 [`truncate_output`] 掐到
/// 64KB（中间换成一行「……已省略……」）。内置助手一个 token 一条 JSON，一轮长思考轻松
/// 几十万字节 ⇒ 重启后 `stream::parse_lines` 只能从被裁过的 stdout 重建，中间那几百 KB
/// 的过程行**永久丢失**，界面上还会多出一行省略标记。存渲染后的行就没这个问题：
/// 它已经是合并、去重之后的结果，体积比原文小，也不依赖解析器当时的状态。
///
/// `truncated` = 连这份也撞了上限（只有失控 agent 才可能），界面据此提示「开头没存全」。
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct RenderedLines {
    #[serde(default)]
    pub lines: Vec<crate::stream::LiveLine>,
    /// 这些行是不是从**最前面**被裁过（见 `status::PERSIST_CHARS_MAX`）。
    #[serde(default)]
    pub truncated: bool,
}

/// 某轮执行的渲染后时间线文件。跟 `logs/<执行 id>.json` 同目录、同 id 加后缀。
fn lines_for(run_id: &str) -> PathBuf {
    logs_dir().join(format!("{}-lines.json", safe_filename(run_id)))
}

/// 把一轮的渲染后时间线落盘（终态时一次写完，`tmp + rename` 保证不会读到半份）。
/// 空的时间线不落文件 —— 让回显退回解析 stdout（外部终端那一路就是这种情况）。
pub fn save_lines(run_id: &str, lines: &[crate::stream::LiveLine], truncated: bool) -> Result<()> {
    let path = lines_for(run_id);
    if lines.is_empty() {
        let _ = std::fs::remove_file(&path);
        return Ok(());
    }
    let dir = logs_dir();
    std::fs::create_dir_all(&dir).with_context(|| format!("创建日志目录 {}", dir.display()))?;
    let text = serde_json::to_string(&RenderedLines {
        lines: lines.to_vec(),
        truncated,
    })?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

/// 读一轮的渲染后时间线。文件不存在 / 坏掉 ⇒ `Ok(None)`，调用方回退解析 stdout
/// （兼容这次改动之前落下的老日志，那里没有这份文件）。
pub fn read_lines(run_id: &str) -> Result<Option<RenderedLines>> {
    let path = lines_for(run_id);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("读时间线文件 {}", path.display())),
    };
    match serde_json::from_str::<RenderedLines>(&text) {
        Ok(l) if !l.lines.is_empty() => Ok(Some(l)),
        Ok(_) => Ok(None),
        Err(e) => {
            tracing::warn!(file = %path.display(), error = %e, "时间线文件解析失败，当成没有");
            Ok(None)
        }
    }
}

/// 删掉几轮的原始输出（删轮次 / 撤回 / 删会话 / 裁上限时跟着清，别留孤儿文件）。
///
/// ⚠️ best-effort：这些文件没有任何索引能反查，删不掉只是占地方，不能让主流程失败。
fn drop_output(run_ids: &[String]) {
    for id in run_ids {
        let _ = std::fs::remove_file(log_for(id));
        let _ = std::fs::remove_file(lines_for(id));
        let _ = std::fs::remove_file(sub_log_for(id));
    }
}

/// 连接**改名**时把执行历史跟着搬（跟 `threads::migrate_connection` 同一套规矩：
/// 目标已存在就不动，搬不动只记 warn —— 配置已经存下去了，不能把整次保存打回）。
///
/// ⚠️ 历史是**一个目录**（目录里每条会话一份），搬的是目录；不搬的话改名之后
///    「会话还在、点进去每一轮都空白」，比全丢更费解。
pub fn migrate_connection(old: &str, new: &str) -> bool {
    let _g = gate();
    let (from, to) = (conn_dir(old), conn_dir(new));
    if old.trim() == new.trim() || !from.exists() || to.exists() {
        return false;
    }
    if let Some(parent) = to.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match std::fs::rename(&from, &to) {
        Ok(()) => {
            tracing::info!(from = %from.display(), to = %to.display(), "连接改名：历史目录已搬走");
            true
        }
        Err(e) => {
            tracing::warn!(from = %from.display(), to = %to.display(), error = %e,
                "连接改名：历史目录搬不动（会话点进去会是空的，改回原名即可恢复）");
            false
        }
    }
}

/// 逐行读一个轮次文件，**解析出一条就交给 `f`，不在内部囤**。
///
/// ⚠️ 为什么要流式：轮次行现在很瘦（正文外置了），但一条会话最多
///     [`MAX_TURNS_PER_THREAD`] 轮，加上工具调用记录照样能上几 MB；调用方多数只要尾上几轮。
fn for_each_record(path: &Path, mut f: impl FnMut(RunRecord)) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let fh =
        std::fs::File::open(path).with_context(|| format!("打开历史文件 {}", path.display()))?;
    for (i, line) in BufReader::new(fh).lines().enumerate() {
        let line = line.unwrap_or_default();
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<RunRecord>(&line) {
            Ok(rec) => f(rec),
            Err(e) => {
                tracing::warn!(file = %path.display(), line = i + 1, error = %e, "历史行解析失败，跳过")
            }
        }
    }
    Ok(())
}

/// 这个连接下有**哪几条会话**有轮次文件（会话 id，按名字排序）。
///
/// ⚠️ 只认 `<目录>/*.jsonl`：IM 的去重账本在 `history/` 根上，不在连接目录里。
pub fn threads_of(conn: &str) -> Result<Vec<String>> {
    let dir = conn_dir(conn);
    let rd = match std::fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("读会话目录 {}", dir.display())),
    };
    let mut out: Vec<String> = rd
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let p = e.path();
            if p.is_file() && p.extension().and_then(|x| x.to_str()) == Some("jsonl") {
                p.file_stem().and_then(|s| s.to_str()).map(str::to_owned)
            } else {
                None
            }
        })
        .collect();
    out.sort();
    Ok(out)
}

/// 从磁盘加载**某条会话**的全部轮次（旧 → 新）。
pub fn load(conn: &str, thread_id: &str) -> Result<Vec<RunRecord>> {
    let mut out = Vec::new();
    for_each_record(&file_for(conn, thread_id), |rec| out.push(rec))?;
    Ok(out)
}

/// 这个连接**全部会话**的轮次（旧 → 新，按会话名分组拼接）。
///
/// 只有两处真需要跨会话：会话列表翻页（`Status::run_page`）和启动时的僵尸回收。
/// 拼上文那条路**不许用它** —— 那是「只要这条会话最近几轮」的事，走 [`load_recent`]。
pub fn load_conn(conn: &str) -> Result<Vec<RunRecord>> {
    let mut out = Vec::new();
    for tid in threads_of(conn)? {
        out.extend(load(conn, &tid)?);
    }
    Ok(out)
}

/// 数一个轮次文件里有**几行**（= 几轮）。
///
/// ⚠️⚠️ 用它是为了**别为了数数把整份文件解析一遍**。
/// ⚠️ 只数**非空行**：每一行就是一条记录（我们写的时候不会跨行；就算某行被压坏成
///     非 JSON，它照样占一行，与「按记录数算上限」的意图一致）。
fn count_lines(path: &Path) -> usize {
    let Ok(fh) = std::fs::File::open(path) else {
        return 0; // 文件还不存在 = 0 条
    };
    BufReader::new(fh)
        .lines()
        .filter(|l| l.as_deref().map(|x| !x.trim().is_empty()).unwrap_or(false))
        .count()
}

/// 读某条会话**最近 `limit` 轮**。
///
/// ⚠️ 为什么不是 `load`：调用方（`runner` 拼「上文」）在**发送路径上**，只要尾上几轮；
///    `for_each_record` 是流式的，这里只留一个长度 `limit` 的环 ⇒ 内存与 `limit` 成正比。
/// ⚠️ 顺序与文件一致（旧 → 新），调用方自己按 `(at, id)` 排序。
pub fn load_recent(conn: &str, thread_id: &str, limit: usize) -> Result<Vec<RunRecord>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut ring: std::collections::VecDeque<RunRecord> = std::collections::VecDeque::new();
    for_each_record(&file_for(conn, thread_id), |rec| {
        if ring.len() == limit {
            ring.pop_front();
        }
        ring.push_back(rec);
    })?;
    Ok(ring.into())
}

/// 按 id 找**一条**记录（同一个 id 可能被追加过多次 —— 后写的更全，所以取最后一条）。
///
/// ⚠️ 扫的是这个连接名下**每条会话的文件**（行是瘦的，没有原始输出 ⇒ 一轮就一两行字），
///    找到就停。为什么不要求调用方给会话 id：「点开这一轮看回显」那条路上，
///    手里只有连接 + 执行 id（界面从 `/api/status` 那 20 条里点出来的），
///    为它再绕一圈会话 id 不值。拼上文那条路**不许**用它 —— 走 [`load_recent`]。
/// 在**指定会话**的文件里找一条执行（同 id 取最后一行）。
///
/// 跟 [`find`] 的区别：知道 `thread_id` 时只读一个文件，不用扫这个连接下的全部会话。
/// 打开老执行的热路径应当走这条 —— 界面手里本来就有会话 id。
pub fn find_in_thread(conn: &str, thread_id: &str, run_id: &str) -> Result<Option<RunRecord>> {
    let mut hit = None;
    for_each_record(&file_for(conn, thread_id), |rec| {
        if rec.id == run_id {
            hit = Some(rec);
        }
    })?;
    Ok(hit)
}

pub fn find(conn: &str, run_id: &str) -> Result<Option<RunRecord>> {
    for tid in threads_of(conn)? {
        let mut hit = None;
        for_each_record(&file_for(conn, &tid), |rec| {
            if rec.id == run_id {
                hit = Some(rec);
            }
        })?;
        // 一条 run 只属于一条会话 ⇒ 它在哪份文件里就在哪儿收尾
        if hit.is_some() {
            return Ok(hit);
        }
    }
    Ok(None)
}

/// 启动时把「上次退出时还在跑」的轮次收尾成 `interrupted`（2026-11-24）。
///
/// 为什么需要：`start_run` 现在会落一条 `running`（否则退出时正卡在授权卡上的那一轮
/// 连用户那句话都整段消失），但进程退出时那条 `oneshot` 通道已经断了，**没法续跑**。
/// 这里给同一 id 追加一条终版 —— 读侧「后写赢」，界面看到的是「已中断」而不是
/// 永远转圈的僵尸。已 `finish_run` 的轮次最后一条不是 running，不会被碰。
///
/// 正文兜底：跑的过程中 `Status::push_live` 已把渲染后的时间线节流写进
/// `logs/<id>-lines.json`，这里顺手把里面的 `text` 行拼回 `reply`（拼上下文用）。
///
/// 返回改写了几条。每个连接只在启动时调一次。
pub fn recover_running(conn: &str) -> Result<usize> {
    let mut final_rows: Vec<(String, RunRecord)> = Vec::new();
    for tid in threads_of(conn)? {
        // 同一 id 可能落过多行；只有**最后一行**是它的当前状态。
        let mut last: HashMap<String, RunRecord> = HashMap::new();
        for rec in load(conn, &tid)? {
            if !rec.id.is_empty() {
                last.insert(rec.id.clone(), rec);
            }
        }
        for (id, mut rec) in last {
            if rec.state() != "running" {
                continue;
            }
            if rec.reply.is_none() {
                if let Ok(Some(lines)) = read_lines(&id) {
                    let text = lines
                        .lines
                        .iter()
                        .filter(|l| l.kind == crate::stream::KIND_TEXT)
                        .map(|l| l.text.trim())
                        .filter(|t| !t.is_empty())
                        .collect::<Vec<_>>()
                        .join("\n");
                    if !text.is_empty() {
                        rec.reply = Some(text);
                    }
                }
            }
            rec.status = Some("interrupted".to_owned());
            rec.ok = false;
            rec.finished_at = Some(chrono::Utc::now().to_rfc3339());
            // 通用口径：任何 agent 在回复过程中都可能撞上退出，别假设它当时在等授权卡。
            rec.detail = "应用退出，这一轮未完成".to_owned();
            final_rows.push((tid.clone(), rec));
        }
    }
    let n = final_rows.len();
    for (tid, rec) in final_rows {
        append(conn, &tid, &rec)?;
        // 会话链是「下一轮我记得什么」的唯一真源。这一轮虽然没跑完，
        // 用户那句话和已经说出来的正文都该进链，否则重发时模型完全不记得刚才聊到哪。
        // `append_run` 按 run id 幂等，重复对账不会写两遍。
        if !crate::sessions::append_from_finish(conn, &tid, &rec) {
            tracing::warn!(connection = %conn, run = %rec.id, "中断轮没能补进会话链");
        }
    }
    Ok(n)
}

/// 删掉**一条**执行（同一个 id 可能落过**两行** —— 先「运行中」后「完成」，一起删）。
///
/// 返回 `false` = 这个连接里压根没有这个 id（界面据此说「它已经不在了」，而不是假装删成功）。
///
/// ⚠️ 走 `rewrite`（临时文件 + rename），中途断电不会留半截文件。
/// ⚠️ 只管磁盘。内存那半边见 `Status::forget_run` —— 只清盘不清内存的话，
///    5 秒一次的 `/api/status` 会把这一条又画回来。
pub fn remove(conn: &str, run_id: &str) -> Result<bool> {
    let _g = gate();
    let mut hit = false;
    for tid in threads_of(conn)? {
        let path = file_for(conn, &tid);
        let mut kept: Vec<RunRecord> = Vec::new();
        let mut found = false;
        for_each_record(&path, |rec| {
            if rec.id == run_id {
                found = true;
            } else {
                kept.push(rec);
            }
        })?;
        if found {
            rewrite(&path, &kept)?;
            hit = true;
            break;
        }
    }
    if hit {
        drop_output(&[run_id.to_owned()]);
    }
    Ok(hit)
}

/// 这条会话（`thread_id`）在盘上共有哪几轮 —— 只看不动盘。
///
/// 删整条会话前先拿它：① 逐条问 `Status::can_forget`（还在跑的不许删）；
/// ② 删完拿这些 id 去清内存（只清盘不清内存，5 秒一次的 `/api/status` 会把它们画回来）。
pub fn runs_of_thread(conn: &str, thread_id: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for_each_record(&file_for(conn, thread_id), |rec| out.push(rec.id))?;
    Ok(out)
}

/// 这条会话（`thread_id`）的**完整轮次记录**（盘上顺序 = 时间正序）——
/// 机器人融合时间线要用整条 `RunRecord`（时刻 / prompt / 成败 / 快照），不只是 id。
///
/// ⚠️ **只有测试用**。界面要的是「盘上 + 内存里还在跑的那一轮」，唯一出口是
///    `Status::records_of_thread_with_lines`（2026-10-26 收口）；这里只有盘上那份，
///    正在跑的那一轮会凭空消失。别拿它去画时间线。
#[cfg(test)]
pub fn records_of_thread(conn: &str, thread_id: &str) -> Result<Vec<RunRecord>> {
    load(conn, thread_id)
}

/// 测试用：这条连接盘上共有**几行**轮次（所有会话文件加起来，不按执行 id 收拢）。
/// 断言「一个字都不许多写、一个字节都不许少删」用它；`load_conn` 已经把同 id 收敛成一条，
/// 数不出 PTY 那种「同 id 三行」。
#[cfg(test)]
pub fn line_count(conn: &str) -> usize {
    let _g = gate();
    threads_of(conn)
        .unwrap_or_default()
        .into_iter()
        .map(|t| {
            std::fs::read_to_string(file_for(conn, &t))
                .map(|s| s.lines().count())
                .unwrap_or(0)
        })
        .sum()
}

/// 删掉一条会话的**全部**轮次（连文件一起删）。返回删掉几轮（`0` = 盘上没有它的记录）。
///
/// ⚠️ 跟 `remove`（删单条执行）的区别：这是「删整条会话」，界面上会话行那个 ✕ 走它。
/// ⚠️ 文件删掉（不是留个空文件）：会话本身也没了，留个空壳只会让 `threads_of` 多认一条会话。
pub fn remove_thread(conn: &str, thread_id: &str) -> Result<usize> {
    let _g = gate();
    let path = file_for(conn, thread_id);
    let ids = {
        let mut out = Vec::new();
        for_each_record(&path, |rec| out.push(rec.id))?;
        out
    };
    if ids.is_empty() {
        return Ok(0);
    }
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("删会话文件 {}", path.display())),
    }
    drop_output(&ids);
    Ok(ids.len())
}

/// 撤回用：**删掉这条及其之后的全部轮次**，只留它前面的。
///
/// 返回删掉的**对话轮数**（`0` = 这个连接里没有这个 id）。盘上的行数不止这个数 ——
/// 撤回留下的 `revoked` 占位行也在截断范围里，但它不是「一轮对话」（对话流不画它），
/// 报给用户的数按 `count_from` 同一套判据来，两处不能一个说 1 一个说 2。
///
/// ⚠️ 跟 `remove` 的区别：`remove` 只摘一条（界面删单条执行），这里是从这条开始
///    **整段截断** —— 「对话和执行一起退」靠它（对话本来就是 record 序列）。
/// ⚠️ 同一个 id 可能落过两行（先「运行中」后「完成」），两行都在截断范围里。
/// ⚠️ 截断范围**天然只落在这一轮所属的那条会话里**（文件就是按会话分的）——
///    2026-10-23 那条「别把别人还没看完的对话一起抹掉」的保护，现在是结构保证。
pub fn truncate_from(conn: &str, run_id: &str) -> Result<usize> {
    let _g = gate();
    let Some(tid) = thread_of(conn, run_id)? else {
        return Ok(0);
    };
    let path = file_for(conn, &tid);
    let mut kept: Vec<RunRecord> = Vec::new();
    let mut dropping = false;
    let mut dropped_ids: Vec<String> = Vec::new();
    let mut turns = 0usize;
    for_each_record(&path, |rec| {
        if rec.id == run_id {
            dropping = true;
        }
        if dropping {
            dropped_ids.push(rec.id);
            if !rec.revoked {
                turns += 1;
            }
        } else {
            kept.push(rec);
        }
    })?;
    if !dropped_ids.is_empty() {
        rewrite(&path, &kept)?;
        drop_output(&dropped_ids);
    }
    Ok(turns)
}

/// 这一轮在**哪条会话**的文件里（`None` = 这个连接里没有这条执行）。
fn thread_of(conn: &str, run_id: &str) -> Result<Option<String>> {
    for tid in threads_of(conn)? {
        let mut hit = false;
        for_each_record(&file_for(conn, &tid), |rec| {
            if rec.id == run_id {
                hit = true;
            }
        })?;
        if hit {
            return Ok(Some(tid));
        }
    }
    Ok(None)
}

/// 撤回**预览**用：这条及其之后一共几**轮对话**（只看不动盘）。
///
/// 跟 `truncate_from` 是同一套判据，只是不写回 —— 界面要在用户点「确认」之前
/// 告诉他「这会删掉 N 轮对话」。
///
/// ⚠️ `revoked` 占位行**不算一轮**：它是上一次撤回留在盘上的「已撤回」记号，对话流
///    里根本不画（`chat.svelte.ts` 把它滤掉）。算进去就会出现「弹窗口径说删 2 轮、
///    实际只消失 1 轮」（2026-11-05 用户报）。两处口径必须一致。
pub fn count_from(conn: &str, run_id: &str) -> Result<usize> {
    let Some(tid) = thread_of(conn, run_id)? else {
        return Ok(0);
    };
    let mut dropping = false;
    let mut n = 0usize;
    for_each_record(&file_for(conn, &tid), |rec| {
        if rec.id == run_id {
            dropping = true;
        }
        if dropping && !rec.revoked {
            n += 1;
        }
    })?;
    Ok(n)
}

/// 撤回后往这条会话里**补一行同 id 的占位记录**：只带 `revoked: true` 和定位字段。
///
/// 为什么需要它：`truncate_from` 把被撤那轮的 RunRecord 截掉了，而机器人融合时间线
/// 要留一张「已撤回」的卡（不能整轮凭空消失 —— 2026-10-23 用户：撤回后时间线上那张
/// 执行卡要有 revoke 状态）。占位行同 id、后写 ⇒ `find` / 时间线读到的就是它
/// （读侧同一 id 取最后一条的老口径）。
///
/// ⚠️ 调用时序：`orig` 必须是**截断之前**读到的那条（撤回处理器一开始就 `find` 过一遍，
///    把它原样传进来）—— 截断之后才想起要读就找不到了。
pub fn mark_revoked(conn: &str, orig: &RunRecord) -> Result<()> {
    let mut stub = orig.clone();
    stub.revoked = true;
    stub.finished_at = None;
    stub.detail = "已撤回".to_owned();
    // 占位行不带正文：原输出属于「已经退掉的那轮」，留着既占地方又误导。
    stub.reply = None;
    stub.tool_calls = Vec::new();
    stub.snapshot = None; // 快照对应的状态已经退掉，别再给「撤回」按钮
    append(conn, &stub.thread_id, &stub)?;
    drop_output(&[orig.id.clone()]);
    Ok(())
}

/// 清空这个连接的**全部**会话历史（轮次文件 + 它们名下的原始输出）。
/// 返回 `false` = 本来就没有（目录不在 / 全是空文件）。
///
/// ⚠️ 正在跑的那条会落一行 `running`（2026-11-24 起），清盘会把它从盘上抹掉；
///    但它的真身在内存里，界面照常显示，跑完 `finish_run` 会再写一条终版。
/// ⚠️ 内存那半边见 `Status::forget_finished`。
pub fn clear(conn: &str) -> Result<bool> {
    let _g = gate();
    let mut ids: Vec<String> = Vec::new();
    for tid in threads_of(conn)? {
        for_each_record(&file_for(conn, &tid), |rec| ids.push(rec.id))?;
    }
    let had = !ids.is_empty();
    drop_output(&ids);
    match std::fs::remove_dir_all(conn_dir(conn)) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(e).with_context(|| format!("清历史目录 {}", conn_dir(conn).display()));
        }
    }
    Ok(had)
}

/// 追加一轮到它所属会话的文件末尾。同时维护条数上限（超出就从文件头裁掉旧的）。
///
/// ⚠️ 这一条**只管轮次行**，原始输出是 [`save_output`] 另一件事 —— 同一条 run 结束前
///    还会落「运行中」「补 CLI 会话 id」这些行，它们没有输出，不许顺手把已落好的输出删掉。
pub fn append(conn: &str, thread_id: &str, rec: &RunRecord) -> Result<()> {
    let _g = gate();
    debug_assert_eq!(
        rec.thread_id, thread_id,
        "轮次行落在哪份文件由参数定，两者必须一致"
    );
    let dir = conn_dir(conn);
    std::fs::create_dir_all(&dir).with_context(|| format!("创建历史目录 {}", dir.display()))?;
    let path = file_for(conn, thread_id);

    // ⚠️ 先**只数行数**判断要不要裁 —— 不裁就直接 append（常见路径）。
    if count_lines(&path) >= MAX_TURNS_PER_THREAD {
        // 到上限了：这时才真读一遍，裁掉最旧的、重写整个文件（简单粗暴但够用）。
        let existing = load(conn, thread_id)?;
        let keep_from = existing.len().saturating_sub(MAX_TURNS_PER_THREAD - 1);
        let dropped: Vec<String> = existing
            .iter()
            .take(keep_from)
            .map(|r| r.id.clone())
            .collect();
        let mut merged: Vec<RunRecord> = existing.into_iter().skip(keep_from).collect();
        merged.push(rec.clone());
        rewrite(&path, &merged)?;
        drop_output(&dropped);
    } else {
        // ⚠️⚠️ **一次 `write_all` 把「正文 + 换行」写完**，不能写成 `writeln!(f, "{line}")` ——
        //    那是 `write_fmt`，内部会分**两次** `write`（先正文、再 `\n`）。同一条会话并发收尾
        //    （`max_concurrent > 1`，或活动轮询的 `record_run` 撞上 `finish_run`）时，两次写的
        //    中间会被另一条记录插进来 ⇒ 两行挤成一行、那一行 JSON 整条报废。
        //    2026-10-14 在用户盘上实测到过：第 13 行就是两个 JSON 连在一起。
        //    `write_all` 只发一次 `write` 系统调用，配 `O_APPEND` 是原子的。
        let line = serde_json::to_string(rec)?;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("追加历史到 {}", path.display()))?;
        f.write_all(format!("{line}\n").as_bytes())?;
    }
    Ok(())
}

fn rewrite(path: &Path, recs: &[RunRecord]) -> Result<()> {
    // ⚠️ 空集合要写成**空文件**，不能是「一个裸换行」—— `clear` 之后盘上留一行空行很脏。
    let text = if recs.is_empty() {
        String::new()
    } else {
        recs.iter()
            .map(|r| serde_json::to_string(r))
            .collect::<std::result::Result<Vec<_>, _>>()?
            .join("\n")
            + "\n"
    };
    // 先写临时文件再 rename，防中途断电丢数据
    let tmp = path.with_extension("jsonl.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// 整份重写某条会话的轮次（先读全量、逐条过 `f`、再写回）。
///
/// ACP-only 后生产链路不再整份改写历史；这里只保留给写闸并发回归测试用。
/// 常规追加仍走 `append`（一次 `write_all` 原子落一行）。返回「改动了几行」。
#[cfg(test)]
pub fn rewrite_thread(
    conn: &str,
    thread_id: &str,
    mut f: impl FnMut(&mut RunRecord),
) -> Result<usize> {
    let _g = gate();
    let path = file_for(conn, thread_id);
    if !path.exists() {
        return Ok(0);
    }
    let mut recs = load(conn, thread_id)?;
    let mut changed = 0;
    for r in recs.iter_mut() {
        let before = serde_json::to_string(&*r).unwrap_or_default();
        f(r);
        if serde_json::to_string(&*r).unwrap_or_default() != before {
            changed += 1;
        }
    }
    if changed > 0 {
        rewrite(&path, &recs)?;
    }
    Ok(changed)
}

/// 截断输出到 `OUTPUT_CAP`：留头、留尾，**中间那一段整段扔掉**换成一行标记。
///
/// ⚠️ 两处切口都必须落在**字符边界**上 —— 按字节硬砍会把中文劈成半个，
/// `&s[..n]` 当场 panic。能贴到换行就贴（别把一行拦腰砍），贴不到也照样是安全的。
pub fn truncate_output(s: &str) -> String {
    if s.len() <= OUTPUT_CAP {
        return s.to_owned();
    }
    let half = OUTPUT_CAP / 2;

    // 前半终点：先退到字符边界，再往前贴到整行结尾；贴过去要少留半截以上就别贴。
    let mut head_end = half;
    while !s.is_char_boundary(head_end) {
        head_end -= 1;
    }
    if let Some(nl) = s[..head_end].rfind('\n').filter(|nl| *nl >= half / 2) {
        head_end = nl + 1;
    }

    // 后半起点：先进到字符边界，再往后贴到下一行开头；跳过去要吃掉半截以上就别跳。
    let mut tail_start = s.len() - half;
    while !s.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    if let Some(nl) = s[tail_start..].find('\n').filter(|nl| *nl <= half / 2) {
        tail_start += nl + 1;
    }

    // 头已经收在整行结尾 ⇒ 别再补空行
    let mut lead = String::new();
    if !s[..head_end].ends_with('\n') {
        lead.push('\n');
    }
    format!(
        "{}{}……（中间 {} 字节已省略，只留了头尾各 {} 字节）……\n{}",
        &s[..head_end],
        lead,
        tail_start - head_end,
        half,
        &s[tail_start..]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试用的会话 id：轮次现在必须归属某条会话。
    const T: &str = "t1";

    #[test]
    fn safe_filename_replaces_special_chars() {
        assert_eq!(safe_filename("我的连接"), "我的连接");
        assert_eq!(safe_filename("a/b:c*d"), "a_b_c_d");
        assert_eq!(safe_filename("连接 1"), "连接 1");
    }

    /// 长输出 ⇒ **中间真的被扔掉**（老实现把砍下来的那段又拼回结果里，等于从没截断过），
    /// 而且两处切口都落在整行上：出现的每一行都是原样的一整行，没有半行。
    #[test]
    fn truncate_output_drops_the_middle_and_keeps_whole_lines() {
        let mut s = String::new();
        for i in 0..4000 {
            s.push_str(&format!("row-{i:04}-{}\n", "x".repeat(80)));
        }
        assert!(s.len() > OUTPUT_CAP * 2, "样例得真的超额度：{}", s.len());

        let out = truncate_output(&s);
        assert!(
            out.len() <= OUTPUT_CAP + 200,
            "额度 + 一行标记之内：{}",
            out.len()
        );
        assert!(out.starts_with("row-0000-"), "开头要留住");
        assert!(
            out.ends_with(&format!("row-3999-{}\n", "x".repeat(80))),
            "结尾要留住"
        );
        assert!(out.contains("已省略"), "得明说中间省了多少");
        assert!(!out.contains("row-2000-"), "正中间那段该整个消失");
        for l in out.lines() {
            if l.starts_with('…') {
                continue; // 省略标记那一行
            }
            assert_eq!(l.len(), 89, "拦腰砍出半行了：{l}");
        }
    }

    /// **一个换行都没有**的多字节长输出：老实现按字节硬砍，正好劈在汉字中间 ⇒ panic。
    #[test]
    fn truncate_output_never_splits_a_multibyte_char() {
        let s = "汉".repeat(OUTPUT_CAP); // 一行到底，196608 字节
        let out = truncate_output(&s);
        assert!(out.len() < s.len(), "没截断：{}", out.len());
        assert!(out.starts_with('汉') && out.ends_with('汉'));
        assert!(!out.contains(char::REPLACEMENT_CHARACTER));
    }

    #[test]
    fn truncate_output_short_string_unchanged() {
        let s = "hello world";
        assert_eq!(truncate_output(s), s);
    }

    /// 渲染后时间线单独落盘：读回来跟写进去一样、不带 html，清轮次时跟着删。
    #[test]
    fn rendered_lines_round_trip_and_follow_cleanup() {
        let id = "lines-roundtrip";
        let lines = vec![
            crate::stream::LiveLine::new(crate::stream::KIND_TEXT, "第一段回答"),
            crate::stream::LiveLine::new(crate::stream::KIND_TOOL, "get_task · PJ-1"),
        ];
        save_lines(id, &lines, false).expect("落时间线");
        let got = read_lines(id).expect("读").expect("要有");
        assert_eq!(got.lines, lines);
        assert!(!got.truncated);
        assert!(got.lines.iter().all(|l| l.html.is_none()), "html 是读时现渲染的，别存");
        assert!(read_lines("lines-absent").expect("读").is_none(), "没这个文件就是没有");

        drop_output(&[id.to_owned()]);
        assert!(read_lines(id).expect("读").is_none(), "删轮次要连时间线一起删");
    }

    /// 空时间线不落文件 ⇒ 回显退回解析 stdout（外部终端那一路）。
    #[test]
    fn empty_rendered_lines_do_not_shadow_stdout() {
        save_lines("lines-empty", &[], false).expect("空的不算错");
        assert!(read_lines("lines-empty").expect("读").is_none());
    }

    /// ⚠️⚠️ **轮次行里不许有原始输出**（这是这次改版的全部动机）：
    /// 实测老文件 73% 的体积是 `stdout`/`stderr`，而拼上文只要正文。
    /// 输出在 `logs/<id>.json`，点开那一轮才读。
    #[test]
    fn turn_line_is_lean_and_the_output_lives_in_its_own_file() {
        let conn = "瘦身";
        let path = file_for(conn, T);
        let _ = std::fs::remove_file(&path);
        let mut r = rec("lean-1");
        r.reply = Some("改好了".to_owned());
        let out = RunOutput {
            stdout: Some("x".repeat(4096)),
            stderr: Some("y".repeat(4096)),
        };
        append(conn, T, &r).expect("落盘");
        save_output("lean-1", &out).expect("落输出");

        let line = std::fs::read_to_string(&path).expect("读轮次文件");
        assert!(!line.contains("xxxx"), "stdout 不许进轮次行");
        assert!(!line.contains("yyyy"), "stderr 不许进轮次行");
        assert!(
            line.contains("改好了"),
            "正文（reply）要在行里 —— 拼上文靠它"
        );

        let got = read_output("lean-1")
            .expect("读输出")
            .expect("输出文件得在");
        assert_eq!(got.stdout.as_deref().map(str::len), Some(4096));
        assert_eq!(got.stderr.as_deref().map(str::len), Some(4096));

        // 读回来的轮次记录本来就带 reply，不需要再去碰输出文件
        let back = load(conn, T).expect("读轮次");
        assert_eq!(back[0].reply.as_deref(), Some("改好了"));
    }

    /// 空的输出 ⇒ **不建**文件；已经有过输出、这一轮收尾时报「没有输出」⇒ 删掉它。
    ///
    /// ⚠️ 只有 `save_output`（= `finish_run` 那一次）能删；轮次行本身碰不到输出文件 ——
    ///    同一条 run 结束前落的「运行中」「补 CLI 会话 id」那两行没有输出，
    ///    跟着删会把已经落好的正文抹掉。
    #[test]
    fn save_output_writes_no_file_when_empty_and_clears_it_the_other_way() {
        let conn = "空输出";
        let _ = std::fs::remove_file(file_for(conn, T));
        append(conn, T, &rec("e1")).expect("落盘");
        assert!(
            read_output("e1").expect("读").is_none(),
            "没落输出就不该有文件"
        );

        save_output(
            "e2",
            &RunOutput {
                stdout: Some("有东西".to_owned()),
                stderr: None,
            },
        )
        .expect("落输出");
        assert!(read_output("e2").expect("读").is_some());
        save_output("e2", &RunOutput::default()).expect("落一次空的");
        assert!(
            read_output("e2").expect("读").is_none(),
            "报「没有输出」⇒ 文件该跟着没"
        );

        // 轮次行不管输出：补一行「运行中」也不能把已落的输出抹掉
        save_output(
            "e3",
            &RunOutput {
                stdout: Some("正文".to_owned()),
                stderr: None,
            },
        )
        .expect("落输出");
        append(conn, T, &rec("e3")).expect("再落一行");
        assert!(
            read_output("e3").expect("读").is_some(),
            "落轮次行不许动输出"
        );
    }

    /// 同一个 id 被追加过两次（先「运行中」后「完成」）⇒ `find` 要拿**后写的那条**。
    #[test]
    fn find_returns_the_last_record_for_an_id() {
        let conn = "按 id 找";
        let _ = std::fs::remove_file(file_for(conn, T));
        let mut first = rec("dup");
        first.detail = "运行中".to_owned();
        let mut second = rec("dup");
        second.detail = "完成".to_owned();
        append(conn, T, &first).expect("落盘 1");
        append(conn, T, &second).expect("落盘 2");
        append(conn, T, &rec("别的")).expect("落盘 3");

        assert_eq!(
            find(conn, "dup").unwrap().unwrap().detail,
            "完成",
            "取后写的那条"
        );
        assert!(find(conn, "不存在").unwrap().is_none());
        // `find` 按**连接**扫（它手上只有执行 id，不知道会话），换个连接就找不到。
        assert!(find("别的连接", "dup").unwrap().is_none());
    }

    /// 知道会话 id 时只读那一个文件；别的会话里的同名 id 不该被翻出来。
    #[test]
    fn find_in_thread_reads_only_that_thread() {
        let conn = "按会话找";
        let a = "thread-a";
        let b = "thread-b";
        for (tid, id) in [(a, "ra"), (b, "rb")] {
            let mut r = rec(id);
            r.thread_id = tid.to_owned();
            append(conn, tid, &r).expect("落盘");
        }
        assert_eq!(
            find_in_thread(conn, b, "rb").unwrap().unwrap().id,
            "rb",
            "指定会话里能找到"
        );
        assert!(
            find_in_thread(conn, a, "rb").unwrap().is_none(),
            "不能跑到别的会话文件里找"
        );
    }

    /// 两条会话各落各的文件，互不掺和；`threads_of` 就是那份名单。
    #[test]
    fn each_thread_gets_its_own_file() {
        let conn = "两条会话";
        let _ = clear_conn(conn);
        for (tid, id) in [("t1", "a"), ("t2", "b"), ("t1", "c")] {
            let mut r = rec(id);
            r.thread_id = tid.to_owned();
            append(conn, tid, &r).expect("落盘");
        }
        assert_eq!(threads_of(conn).expect("名单"), ["t1", "t2"]);
        let t1: Vec<String> = load(conn, "t1")
            .expect("读 t1")
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(t1, ["a", "c"], "只读到自己那两轮，顺序旧→新");
        assert_eq!(load(conn, "t2").expect("读 t2").len(), 1);
        // 跨会话的全量（列表翻页用）
        let all: Vec<String> = load_conn(conn)
            .expect("读全连接")
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(all, ["a", "c", "b"], "按会话名分组拼接");
    }

    /// `load_recent`：只留**最近 `limit` 轮**（发送路径上拼上文的那一读）。
    #[test]
    fn load_recent_keeps_only_the_tail() {
        let conn = "最近几轮";
        let _ = std::fs::remove_file(file_for(conn, T));
        for i in 0..5 {
            let mut r = rec(&format!("r{i}"));
            r.reply = Some(format!("第 {i} 轮的回复"));
            append(conn, T, &r).expect("落盘");
        }

        let got = load_recent(conn, T, 2).expect("读最近 2 轮");
        assert_eq!(got.len(), 2, "只留最近 2 轮");
        assert_eq!(got[0].id, "r3", "旧的那条在前（与文件顺序一致）");
        assert_eq!(got[1].id, "r4");
        assert_eq!(
            got[1].reply.as_deref(),
            Some("第 4 轮的回复"),
            "正文必须还在"
        );
        assert!(load_recent(conn, T, 0).expect("limit=0").is_empty());
    }

    /// 删一条：同一个 id 落过两行时**两行一起删**，别人的记录一行都不能少；
    /// 连它名下的原始输出一起删（不留孤儿文件）。
    #[test]
    fn remove_drops_every_line_of_that_id_and_its_output() {
        let conn = "删一条";
        let _ = std::fs::remove_file(file_for(conn, T));
        for id in ["rm-a", "rm-b", "rm-b", "rm-c"] {
            let r = rec(id);
            append(conn, T, &r).expect("落盘");
            save_output(
                &r.id,
                &RunOutput {
                    stdout: Some(format!("{id} 的输出")),
                    stderr: None,
                },
            )
            .expect("落输出");
        }
        assert_eq!(count_lines(&file_for(conn, T)), 4);

        assert!(remove(conn, "rm-b").expect("删 b"), "删到了要返回 true");
        let left: Vec<String> = load(conn, T)
            .expect("读回")
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(
            left,
            ["rm-a", "rm-c"],
            "rm-b 的两行都要没、别人的一行都不能少"
        );
        assert!(
            read_output("rm-b").expect("读").is_none(),
            "b 的输出文件也要跟着删"
        );
        assert!(
            read_output("rm-a").expect("读").is_some(),
            "别人的输出不许动"
        );

        assert!(
            !remove(conn, "rm-b").expect("再删一次"),
            "已经没有 b 了 ⇒ false"
        );
        assert_eq!(count_lines(&file_for(conn, T)), 2, "删不到不该动文件");

        // 删空 ⇒ 留一个**空文件**（0 条），不是把文件删掉。
        assert!(remove(conn, "rm-a").expect("删 a"));
        assert!(remove(conn, "rm-c").expect("删 c"));
        assert_eq!(count_lines(&file_for(conn, T)), 0);
        assert!(load(conn, T).expect("空文件也要读得动").is_empty());
    }

    /// 删整条会话：它名下每一轮连文件带原始输出一起没，**别的会话一根汗毛都不动**。
    #[test]
    fn remove_thread_drops_the_whole_file_and_nothing_else() {
        let conn = "删整条会话";
        let _ = clear_conn(conn);
        for (tid, id) in [
            ("t1", "rt-a"),
            ("t2", "rt-b"),
            ("t1", "rt-c"),
            ("t1", "rt-c"),
        ] {
            let r = rec_of(id, tid);
            append(conn, tid, &r).expect("落盘");
            save_output(
                &r.id,
                &RunOutput {
                    stdout: Some(format!("{id} 的输出")),
                    stderr: None,
                },
            )
            .expect("落输出");
        }
        assert_eq!(
            runs_of_thread(conn, "t1").expect("先数一遍"),
            ["rt-a", "rt-c", "rt-c"],
            "只看不动盘：这条会话的三行都要数出来"
        );
        assert_eq!(count_lines(&file_for(conn, "t1")), 3, "数一遍不许改盘");

        assert_eq!(remove_thread(conn, "t1").expect("删会话"), 3);
        assert!(!file_for(conn, "t1").exists(), "会话文件整个删掉");
        assert!(
            read_output("rt-a").expect("读").is_none(),
            "a 的输出要跟着删"
        );
        assert!(
            read_output("rt-c").expect("读").is_none(),
            "c 的输出要跟着删"
        );
        assert!(
            read_output("rt-b").expect("读").is_some(),
            "t2 的输出不许动"
        );
        assert_eq!(
            threads_of(conn).expect("名单"),
            ["t2"],
            "名单里也不再认识 t1"
        );
        assert_eq!(
            remove_thread(conn, "t1").expect("再删一次"),
            0,
            "已经没有了 ⇒ 0 轮"
        );
    }

    /// 撤回占位行：同 id 后写 ⇒ `find` / 按会话读到的就是它（revoked），
    /// 但**原来的正文不能复活**（reply/tool_calls 清空）、定位字段（prompt/快照）要抄对。
    #[test]
    fn mark_revoked_appends_a_stub_that_wins_reads() {
        let conn = "撤回占位";
        let _ = std::fs::remove_file(file_for(conn, "im-deadbeef"));
        let mut r = rec_of("run-1", "im-deadbeef");
        r.prompt = Some("把首页改成蓝色".to_owned());
        r.reply = Some("改好了".to_owned());
        r.snapshot = Some("abc123".to_owned());
        append(conn, "im-deadbeef", &r).expect("落盘");
        save_output(
            "run-1",
            &RunOutput {
                stdout: Some("改好了".to_owned()),
                stderr: None,
            },
        )
        .expect("落输出");
        // 撤回：先截掉（truncate_from 干的事），再补占位行（orig 用截断前读到的那条）。
        let orig = find(conn, "run-1").expect("截断前读").expect("得在");
        assert_eq!(truncate_from(conn, "run-1").expect("截掉"), 1);
        mark_revoked(conn, &orig).expect("补占位");

        let got = find(conn, "run-1").expect("读回").expect("得读得到");
        assert!(got.revoked, "读到的必须是 revoked 占位");
        assert_eq!(got.thread_id, "im-deadbeef", "会话归属不能丢");
        assert_eq!(
            got.prompt.as_deref(),
            Some("把首页改成蓝色"),
            "用户原话留着"
        );
        assert!(got.reply.is_none(), "正文不许复活");
        assert!(got.snapshot.is_none(), "快照必须清掉（别再给撤回按钮）");
        assert!(
            read_output("run-1").expect("读").is_none(),
            "被撤那轮的原始输出也要删掉"
        );

        let thread = records_of_thread(conn, "im-deadbeef").expect("按会话读");
        assert_eq!(thread.len(), 1, "这条会话只剩一张已撤回的卡");
        assert!(thread[0].revoked);
    }

    /// 撤回的截断：这条及其之后全删，之前的留着；它名下每一轮的原始输出也删干净。
    #[test]
    fn truncate_from_drops_this_turn_and_everything_after() {
        let conn = "撤回截断";
        let _ = std::fs::remove_file(file_for(conn, T));
        for id in ["tf-a", "tf-b", "tf-c", "tf-d", "tf-e"] {
            let r = rec(id);
            append(conn, T, &r).expect("落盘");
            save_output(
                &r.id,
                &RunOutput {
                    stdout: Some(format!("{id} 的输出")),
                    stderr: None,
                },
            )
            .expect("落输出");
        }

        // 预览的数跟真删的数必须一致
        assert_eq!(count_from(conn, "tf-c").expect("先数"), 3, "c/d/e 三轮");
        assert_eq!(count_lines(&file_for(conn, T)), 5, "数一遍不许改盘");

        assert_eq!(truncate_from(conn, "tf-c").expect("撤回"), 3);
        let left: Vec<String> = load(conn, T)
            .expect("读回")
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(left, ["tf-a", "tf-b"]);
        for id in ["tf-c", "tf-d", "tf-e"] {
            assert!(
                read_output(id).expect("读").is_none(),
                "{id} 的输出要跟着删"
            );
        }
        assert!(
            read_output("tf-a").expect("读").is_some(),
            "留下的那两轮输出不许动"
        );
    }

    /// 「会删 N 轮对话」报的是**对话里看得见的轮数**。
    ///
    /// 上一次撤回留下的 `revoked` 占位行也在截断范围里（它就在那些轮后面），但它不是
    /// 一轮对话 —— 对话流把它滤掉了。算进去就成了「弹窗口径说删 2 轮、点下去只消失
    /// 1 轮」（2026-11-05 用户报）。预览（`count_from`）和真撤（`truncate_from`）必须
    /// 同一个数，而且**盘上照样截干净**。
    #[test]
    fn rewind_counts_skip_revoked_placeholders() {
        let conn = "撤回数轮";
        let _ = std::fs::remove_file(file_for(conn, T));
        for id in ["rw-a", "rw-b"] {
            append(conn, T, &rec(id)).expect("落盘");
        }
        // 撤掉 b，留下同 id 的「已撤回」占位行，然后用户又走了 c 这一轮
        let orig = find(conn, "rw-b").expect("读").expect("得在");
        truncate_from(conn, "rw-b").expect("先撤掉 b");
        mark_revoked(conn, &orig).expect("补占位");
        append(conn, T, &rec("rw-c")).expect("再走一轮");
        assert_eq!(count_lines(&file_for(conn, T)), 3, "a + 占位 + c 三行在盘上");

        assert_eq!(
            count_from(conn, "rw-a").expect("预览"),
            2,
            "a / c 两轮，占位行不算一轮"
        );
        assert_eq!(truncate_from(conn, "rw-a").expect("真撤"), 2, "和预览同一个数");
        assert_eq!(
            count_lines(&file_for(conn, T)),
            0,
            "报几轮是一回事，盘上那三行（含占位）照样全截掉"
        );
    }

    /// 清空：这个连接一条不剩、别人的连接一根汗毛都不动；本来就空的返回 `false`。
    #[test]
    fn clear_wipes_this_connection_only_and_says_so() {
        let conn = "清空";
        let other = "清空-别动";
        let _ = clear_conn(conn);
        assert!(!clear(conn).expect("目录都不在 ⇒ false"));

        append(conn, T, &rec("cl-a")).expect("落盘");
        append(conn, "t2", &rec_of("cl-b", "t2")).expect("落盘");
        append(other, T, &rec("cl-z")).expect("别的连接先来一条");

        assert!(clear(conn).expect("清空"));
        assert!(load_conn(conn).expect("读回").is_empty());
        assert!(!clear(conn).expect("已经空了 ⇒ false"));
        assert_eq!(
            load_conn(other).expect("别的连接").len(),
            1,
            "别的连接不许动"
        );
    }

    /// ⚠️⚠️ **并发落盘不许把两行挤成一行**。
    ///
    /// `append` 必须**一次 `write_all`** 把「正文 + 换行」写完。老写法 `writeln!(f, "{line}")`
    /// 走的是 `write_fmt` —— 它内部是**两次** `write`（先正文、再 `\n`）。同一条会话并发收尾
    /// （`max_concurrent > 1`，或活动轮询的 `record_run` 撞上 `finish_run`）时，两次写的中间
    /// 会被另一条记录插进来 ⇒ 两行挤成一行、那一行 JSON 整条报废。
    /// 2026-10-14 在用户真实盘上实测到过。
    #[test]
    fn concurrent_appends_never_merge_two_records_into_one_line() {
        const THREADS: usize = 8;
        const PER_THREAD: usize = 40;
        let conn = "并发落盘测试";
        let path = file_for(conn, T);
        let _ = std::fs::remove_file(&path); // 防上一条命令的残留

        std::thread::scope(|s| {
            for t in 0..THREADS {
                s.spawn(move || {
                    for i in 0..PER_THREAD {
                        append(conn, T, &rec(&format!("t{t}-{i}"))).expect("落盘不该失败");
                    }
                });
            }
        });

        let text = std::fs::read_to_string(&path).expect("读回历史");
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        assert_eq!(
            lines.len(),
            THREADS * PER_THREAD,
            "行数对不上 ⇒ 有记录被合并或吞掉"
        );
        for (i, line) in lines.iter().enumerate() {
            serde_json::from_str::<RunRecord>(line).unwrap_or_else(|e| {
                panic!(
                    "第 {} 行不是一条完整 JSON（两行挤一起了？）：{e}\n{line}",
                    i + 1
                )
            });
        }
    }

    /// ⚠️⚠️ **追加撞上整份重写，一条都不许丢**。
    ///
    /// `rewrite_thread` 是「读全量 → 改 → 临时文件 rename」。夹在读和 rename 中间的那次
    /// `append` 会被重写后的文件整份盖掉 —— 那一轮执行静默消失（界面像从没跑过），
    /// 盘上还看不出损坏。两条写路共用 [`GATE`] 之后，追加要么被读进重写里、要么落在
    /// rename 之后，两种都保得住。
    #[test]
    fn appends_survive_a_concurrent_rewrite() {
        use std::sync::atomic::{AtomicBool, Ordering};

        const TOTAL: usize = 200;
        let conn = "追加撞上重写";
        let path = file_for(conn, T);
        let _ = std::fs::remove_file(&path);
        append(conn, T, &rec("seed")).expect("先落一条种子");

        let done = AtomicBool::new(false);
        let mut rewrites = 0usize;
        std::thread::scope(|s| {
            s.spawn(|| {
                for i in 0..TOTAL {
                    append(conn, T, &rec(&format!("a{i}"))).expect("落盘不该失败");
                }
                done.store(true, Ordering::Release);
            });
            // 一直整份重写到追加结束（`500` 只是防它比追加还慢时的死循环）。
            while !done.load(Ordering::Acquire) && rewrites < 500 {
                rewrite_thread(conn, T, |r| r.detail.push('·')).expect("整份重写");
                rewrites += 1;
            }
        });

        assert!(rewrites >= 1, "重写一遍都没跑，这个测试就没意义了");
        assert_eq!(
            count_lines(&path),
            TOTAL + 1,
            "行数少了 ⇒ 有追加被整份重写盖掉了"
        );
        let mut ids: Vec<String> = load(conn, T)
            .expect("读回历史")
            .into_iter()
            .map(|r| r.id)
            .collect();
        ids.sort();
        let mut want: Vec<String> = std::iter::once("seed".to_owned())
            .chain((0..TOTAL).map(|i| format!("a{i}")))
            .collect();
        want.sort();
        assert_eq!(ids, want, "追加的记录必须在重写之后仍然完整");
    }

    /// 写闸必须罩住**两条**写路：只罩 `append` 不罩整份重写，等于没罩。
    ///
    /// 先在主线程把闸攥住，再看两条写路是不是都卡着 —— 哪条没卡住它就会先把结果
    /// 送回来。这比压力测试更确定：不靠调度运气，锁漏了必然红。
    #[test]
    fn the_write_gate_covers_both_append_and_rewrite() {
        use std::sync::mpsc::{self, RecvTimeoutError};

        let conn = "写闸覆盖两条写路";
        let path = file_for(conn, T);
        let _ = std::fs::remove_file(&path);
        append(conn, T, &rec("seed")).expect("先落一条种子");

        let held = gate();
        let (tx, rx) = mpsc::channel();
        std::thread::scope(|s| {
            let t = tx.clone();
            s.spawn(move || {
                let r = append(conn, T, &rec("blocked-append"));
                let _ = t.send(("append", r));
            });
            let t = tx.clone();
            s.spawn(move || {
                let r = rewrite_thread(conn, T, |r| r.detail.push('·')).map(|_| ());
                let _ = t.send(("rewrite", r));
            });
            drop(tx);

            match rx.recv_timeout(std::time::Duration::from_millis(400)) {
                Err(RecvTimeoutError::Timeout) => {}
                Ok((who, _)) => panic!("{who} 没等写闸就先动了"),
                Err(e) => panic!("通道坏了：{e}"),
            }
            drop(held);

            let mut finished = Vec::new();
            for _ in 0..2 {
                let (who, r) = rx
                    .recv_timeout(std::time::Duration::from_secs(10))
                    .expect("放下写闸后两条写路都该立刻走完");
                r.unwrap_or_else(|e| panic!("{who} 失败：{e:#}"));
                finished.push(who);
            }
            finished.sort_unstable();
            assert_eq!(finished, ["append", "rewrite"]);
        });

        let ids: Vec<String> = load(conn, T)
            .expect("读回历史")
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert!(
            ids.iter().any(|id| id == "blocked-append"),
            "卡住的那条最后要落盘"
        );
    }

    /// 到上限 ⇒ 从**头部**裁，裁掉的每一轮把原始输出一起带走；新的那轮照样落进去。
    #[test]
    fn append_enforces_the_per_thread_cap_and_drops_the_oldest_outputs() {
        let conn = "条数上限";
        let path = file_for(conn, T);
        let _ = std::fs::remove_file(&path);
        // 铺到**正好上限**（铺底直接写文件，不走 `append` 的裁头）⇒ 再落一条才越界
        let mut seed: Vec<RunRecord> = (0..MAX_TURNS_PER_THREAD)
            .map(|i| rec(&format!("cp-s{i}")))
            .collect();
        for r in seed.iter_mut() {
            r.reply = None; // 这些行只是占位，正文不需要
        }
        std::fs::create_dir_all(conn_dir(conn)).expect("建目录");
        rewrite(&path, &seed).expect("铺底");
        assert_eq!(count_lines(&path), MAX_TURNS_PER_THREAD);
        // 最旧那条配一份输出 ⇒ 裁掉它时这个文件要跟着走
        save_output(
            "cp-s0",
            &RunOutput {
                stdout: Some("s0 的输出".to_owned()),
                stderr: None,
            },
        )
        .expect("落输出");

        let fresh = rec("cp-新的一条");
        append(conn, T, &fresh).expect("落盘");
        save_output(
            &fresh.id,
            &RunOutput {
                stdout: Some("有输出".to_owned()),
                stderr: None,
            },
        )
        .expect("落输出");
        let got = load(conn, T).expect("读回");
        assert_eq!(got.len(), MAX_TURNS_PER_THREAD, "还是封顶这么多轮");
        assert_eq!(
            got.first().unwrap().id,
            "cp-s1",
            "最旧那条（cp-s0）被裁掉了"
        );
        assert_eq!(got.last().unwrap().id, "cp-新的一条");
        assert!(
            read_output("cp-s0").expect("读").is_none(),
            "被裁那轮的输出要删掉"
        );
    }

    /// 连接改名 ⇒ 搬的是**目录**（下面每条会话的文件跟着走）。
    #[test]
    fn migrate_connection_moves_the_whole_directory() {
        let (from, to) = ("改名前", "改名后");
        let _ = clear_conn(from);
        let _ = clear_conn(to);
        append(from, T, &rec("mg-a")).expect("落盘");
        append(from, "t2", &rec_of("mg-b", "t2")).expect("落盘");

        assert!(migrate_connection(from, to), "搬得动要返回 true");
        assert!(!conn_dir(from).exists(), "老目录不该留下");
        assert_eq!(threads_of(to).expect("名单"), ["t1", "t2"]);
        assert_eq!(load_conn(to).expect("读回").len(), 2);

        // 目标已存在 ⇒ 不动（配置已经存下去了，不能让历史把整次保存打回）
        assert!(!migrate_connection(to, to));
        assert_eq!(load_conn(to).expect("还在").len(), 2);
    }

    /// 只给必填的几项，其余靠 `#[serde(default)]`。
    fn rec(id: &str) -> RunRecord {
        rec_of(id, T)
    }

    fn rec_of(id: &str, thread_id: &str) -> RunRecord {
        serde_json::from_str(&format!(
            r#"{{"id":"{id}","at":"2026-10-14T00:00:00Z","event_type":"task.assigned",
                 "task_key":null,"program":"claude","ok":true,"detail":"并发落盘",
                 "thread_id":"{thread_id}"}}"#
        ))
        .expect("测试记录必须能反序列化")
    }

    /// 把一个连接的历史目录清干净（测试之间互不干扰）。
    fn clear_conn(conn: &str) -> Result<bool> {
        let dir = conn_dir(conn);
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }
}
