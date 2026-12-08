//! PTY 会话管理：执行视图内嵌终端的后端。
//!
//! 内置客户端的执行不再只是「拉根管道读 stream-json」——交互式 CLI（claude 等）
//! 跑在一个真终端（PTY）里，前端 xterm.js 通过 WebSocket 接上，人随时可以接管纠偏。
//!
//! 进程杀法与管道模式一致：unix 下 PTY 子进程 `setsid` 是进程组组长（pgid == pid），
//! `runner::stop_run` 的 `kill -TERM -<pgid>` 整组杀逻辑原样适用。

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{Context, Result};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde::Serialize;
use tokio::sync::{broadcast, watch};

/// 输出广播通道容量（chunk 数）。消费端长期落后会收到 `Lagged`，由它自己全量重同步。
const OUTPUT_CHAN_CAP: usize = 512;
/// 滚动缓冲上限：WS 连上 / 页面刷新时回放这一段，让人看到之前的输出。
const SCROLLBACK_MAX: usize = 512 * 1024;
/// 读循环单次读取大小。
const READ_BUF: usize = 8192;

/// **后台同时挂着的终端上限**（LRU）。点一条任务拉起一个 CLI 终端、切走不销毁（「后台挂起、
/// 秒切回」，2026-10-22 用户拍板）⇒ 频繁切换会一路堆积 opencode 进程（每个都占内存、占一个
/// 进程号）。超过这个数就把**最久没被碰**的那个 `remove` 掉 —— 会话数据在 CLI 自己的库里，
/// 切回去随时能用 `cli_session_id` 冷启动重开，不丢东西。
const MAX_LIVE_SESSIONS: usize = 3;

pub const DEFAULT_COLS: u16 = 120;
pub const DEFAULT_ROWS: u16 = 32;

/// 子进程的退出结果（读线程在 EOF 后 `wait` 回来）。
#[derive(Debug, Clone, Copy)]
pub struct ExitInfo {
    pub code: Option<u32>,
}

/// 一条活的 PTY 会话。`PtyManager` 表里的共享句柄，克隆便宜。
pub struct PtySession {
    /// 子进程 pid == 进程组 pgid（setsid）。停止/清理都按进程组杀。
    pid: u32,
    /// 键盘输入从这里写进 PTY。
    writer: Mutex<Box<dyn Write + Send>>,
    /// resize 要走 master（TIOCSWINSZ）。
    master: Mutex<Box<dyn MasterPty + Send>>,
    scrollback: Mutex<Scrollback>,
    /// 实时输出广播（原始字节流，含 ANSI 转义）。
    output_tx: broadcast::Sender<Arc<[u8]>>,
    /// 进程退出通知（读线程在 EOF 后置位）。
    exit_tx: watch::Sender<bool>,
    /// **最后一次收到真实输出的时刻**（只有读线程收到子进程字节才刷新）——
    /// 「答完停在输入框等你」靠它判（见 `idle_secs`）。
    /// ⚠️ 跟 `last_seen` **分开**：「有人切回来看一眼」（`touch`）会刷 `last_seen`，
    ///    但**不能**刷这里 —— 看一眼 ≠ AI 在干活（2026-10-23 用户：「仅打开终端进入会话
    ///    不算任务在跑，只有 AI 在回复/调用工具时才算跑」）。
    last_out: Mutex<Instant>,
    /// 累计收到的字节 / 批次（只增）—— 诊断面板用两拍差值算吞吐。
    bytes_out: AtomicU64,
    chunks_out: AtomicU64,
    /// 浏览器消费落后、被迫全量重同步的次数（只增）。刷屏时这个数会涨。
    lagged: AtomicU64,
    /// **最后一次被人碰的时刻**（`touch`：切回来看 / 连上 WS）—— 只喂 LRU 回收。
    last_seen: Mutex<Instant>,
    exited: AtomicBool,
    /// 退出结果；`exited` 之前是 `None`。
    exit: Mutex<Option<ExitInfo>>,
}

impl PtySession {
    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn exited(&self) -> bool {
        self.exited.load(Ordering::Acquire)
    }

    /// 退出结果；还没退出是 `None`。
    pub fn exit_info(&self) -> Option<ExitInfo> {
        *self.exit.lock().expect("pty exit 锁中毒")
    }

    /// 滚动缓冲整段快照（Lagged 重同步 / 落历史记录用）。
    pub fn scrollback_snapshot(&self) -> Vec<u8> {
        self.scrollback
            .lock()
            .expect("pty scrollback 锁中毒")
            .snapshot()
    }

    /// 最近 `max` 字节原始输出（含 ANSI）。后台任务条用它给一份尾巴，
    /// 不用为了 8KB 把 512KB 的滚动缓冲整段拷出来。
    pub fn tail(&self, max: usize) -> Vec<u8> {
        self.scrollback
            .lock()
            .expect("pty scrollback 锁中毒")
            .tail(max)
    }

    /// 杀掉整条会话的进程组并摘掉孤儿登记（幂等）。
    ///
    /// 后台任务用它停进程：`sh -c` 拉起的子进程在同一个进程组里，只杀 shell 会留下
    /// 孙进程（dev server 就是孙进程）。
    pub fn kill(&self) {
        if !self.exited() {
            #[cfg(unix)]
            crate::runner::signal_unix("KILL", self.pid);
            #[cfg(windows)]
            let _ = crate::spawn::cmd("taskkill")
                .args(["/PID", &self.pid.to_string(), "/T", "/F"])
                .status();
        }
        crate::reaper::unregister(self.pid);
    }

    /// 距最后一次收到输出过了多少秒。
    ///
    /// ⚠️⚠️ 交互式 CLI（codex / opencode 的 TUI）**答完不退出** —— 它停在输入框等你接着说。
    ///    只认「进程退没退」的话，这条执行会永远停在「运行中」，界面右侧那张流程图就永远
    ///    挂着「执行中…」。这个秒数就是把「在干活」和「等你输入」分开的**唯一依据**
    ///    （阈值见 `status::IDLE_SECS`）。
    pub fn idle_secs(&self) -> u64 {
        self.last_out
            .lock()
            .expect("pty last_out 锁中毒")
            .elapsed()
            .as_secs()
    }

    /// 累计收到的字节数（含 ANSI 转义；只增）。
    pub fn bytes_out(&self) -> u64 {
        self.bytes_out.load(Ordering::Relaxed)
    }

    /// 累计收到的输出批次数（只增）。
    pub fn chunks_out(&self) -> u64 {
        self.chunks_out.load(Ordering::Relaxed)
    }

    /// 当前滚动缓冲占了多少字节（上限 [`SCROLLBACK_MAX`]）。
    pub fn scrollback_bytes(&self) -> usize {
        self.scrollback
            .lock()
            .expect("pty scrollback 锁中毒")
            .bytes
    }

    /// 记一次「消费端落后 ⇒ 全量重同步」。只给诊断面板看，不参与任何逻辑。
    pub fn note_lagged(&self) {
        self.lagged.fetch_add(1, Ordering::Relaxed);
    }

    /// 累计重同步次数（只增）。
    pub fn lagged(&self) -> u64 {
        self.lagged.load(Ordering::Relaxed)
    }

    /// 最后被人碰的时刻 —— LRU 回收按它排「最久没人看」。
    fn last_active(&self) -> Instant {
        *self.last_seen.lock().expect("pty last_seen 锁中毒")
    }

    /// 现在有几条 WebSocket 挂在这条 PTY 上（0 = 没人看着）。
    ///
    /// LRU 回收**只动 0 的**：右栏那个 shell 里常常常驻 `npm run dev`，它跟 CLI 会话的
    /// 终端抢那 3 个名额，谁最久没打字就先被收掉 ⇒ 用户正看着的终端被别的会话挤死，
    /// 界面弹「已退出」（2026-10-26 用户报「终端无缘无故就这样了」，日志里是
    /// `终端数超上限，回收最久没碰的一个`）。有 WS 连着 = 有人正在用，一律不动。
    pub fn watchers(&self) -> usize {
        self.output_tx.receiver_count()
    }

    /// 「有人切回来看这个终端了」—— 刷新 `last_seen`，别让它在 LRU 里被误收成最旧的。
    /// ⚠️ **只刷 `last_seen`，不刷 `last_out`**：看一眼 ≠ AI 在干活，不能让 `idle_secs`
    ///    因此清零（否则「仅打开终端」就被误判成「在跑」，2026-10-23 用户否掉的判据）。
    pub fn touch(&self) {
        *self.last_seen.lock().expect("pty last_seen 锁中毒") = Instant::now();
    }

    pub fn exit_watch(&self) -> watch::Receiver<bool> {
        self.exit_tx.subscribe()
    }

    /// 写入键盘输入。
    pub fn write_input(&self, bytes: &[u8]) -> Result<()> {
        let mut w = self.writer.lock().expect("pty writer 锁中毒");
        w.write_all(bytes)?;
        w.flush()?;
        Ok(())
    }

    /// 调整终端尺寸（前端 FitAddon 量出 cols/rows 后发过来）。
    pub fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        self.master
            .lock()
            .expect("pty master 锁中毒")
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .context("PTY resize 失败")?;
        Ok(())
    }

    /// 新 WS 连接接入：返回（滚动缓冲回放, 实时流接收端）。
    ///
    /// ⚠️ 必须先拿 scrollback 锁、在锁内 subscribe 再取快照：
    /// 读线程推数据也走同一把锁 —— 快照之后到达的输出只会从 receiver 里来，
    /// 不丢不重。
    pub fn subscribe(&self) -> (Vec<u8>, broadcast::Receiver<Arc<[u8]>>) {
        let sb = self.scrollback.lock().expect("pty scrollback 锁中毒");
        let rx = self.output_tx.subscribe();
        (sb.snapshot(), rx)
    }
}

/// 起一条**不登记在 `PtyManager` 表里**的 PTY 会话。
///
/// 后台任务用它：任务表归 `crate::background` 管，不能被终端的 LRU
/// （[`MAX_LIVE_SESSIONS`]）当成「最久没碰的终端」回收掉 —— 一个 dev server
/// 不该因为用户切换了几次终端就没了。
pub fn spawn_session(
    program: &str,
    args: &[String],
    cwd: Option<&Path>,
    env: &[(String, String)],
    cols: u16,
    rows: u16,
) -> Result<Arc<PtySession>> {
    let pair = native_pty_system()
        .openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .context("开 PTY 失败")?;

    let mut cmd = CommandBuilder::new(program);
    for a in args {
        cmd.arg(a);
    }
    // xterm.js 前端按 xterm-256color 渲染；不设置的话全屏 TUI 会降级甚至乱码。
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    for (k, v) in env {
        cmd.env(k, v);
    }
    if let Some(dir) = cwd {
        cmd.cwd(dir);
    }

    let child = pair
        .slave
        .spawn_command(cmd)
        .with_context(|| format!("启动 {program} 失败"))?;
    // slave 侧 fd 必须关掉：留着它，子进程退出后 master 永远读不到 EOF。
    drop(pair.slave);

    let pid = child.process_id().context("拿不到 PTY 子进程 pid")?;
    let reader = pair
        .master
        .try_clone_reader()
        .context("克隆 PTY reader 失败")?;
    let writer = pair.master.take_writer().context("拿 PTY writer 失败")?;

    let (output_tx, _) = broadcast::channel(OUTPUT_CHAN_CAP);
    let (exit_tx, _) = watch::channel(false);
    let session = Arc::new(PtySession {
        pid,
        writer: Mutex::new(writer),
        master: Mutex::new(pair.master),
        scrollback: Mutex::new(Scrollback::default()),
        last_out: Mutex::new(Instant::now()),
        bytes_out: AtomicU64::new(0),
        chunks_out: AtomicU64::new(0),
        lagged: AtomicU64::new(0),
        last_seen: Mutex::new(Instant::now()),
        output_tx,
        exit_tx,
        exited: AtomicBool::new(false),
        exit: Mutex::new(None),
    });

    // 读线程：master → 滚动缓冲 + 广播。阻塞读，EOF（子进程退出）后回收僵尸进程。
    // 用 std 线程而非 tokio：fd 是阻塞的，放进 runtime 会占住 worker。
    {
        let session = session.clone();
        std::thread::Builder::new()
            .name(format!("pty-read-{pid}"))
            .spawn(move || read_loop(&session, reader, child))
            .context("起 PTY 读线程失败")?;
    }

    // 落一份磁盘登记：agentd 横死（kill -9）时这批 PTY 子进程会变孤儿，
    // 下次启动的 sweep 靠它收尸。回收时在 `kill` / `read_loop` 摘掉。
    crate::reaper::register(pid, program);
    Ok(session)
}

/// run_id → 会话。
#[derive(Default)]
pub struct PtyManager {
    sessions: Mutex<HashMap<String, Arc<PtySession>>>,
    /// 「重开 CLI 终端」的裸 PTY：**thread_id → term id**。
    /// 一条 CLI 会话同一时刻只该有一个活终端 —— 重复点「重开」复用它，别拉起一堆。
    resume_terms: Mutex<HashMap<String, String>>,
}

/// 内嵌终端的实时开销快照（诊断面板用）。
///
/// `bytes_out` / `chunks_out` 是**累计值**：面板拿两拍差值算吞吐，
/// 后端不必自己维护滑动窗口。`scrollback_bytes` 是当前驻留量（上限 512KB/会话）。
#[derive(Debug, Clone, Serialize, Default)]
pub struct PtyStats {
    pub sessions: usize,
    /// 挂在所有终端上的 WebSocket 总数。
    pub watchers: usize,
    pub scrollback_bytes: usize,
    pub bytes_out: u64,
    pub chunks_out: u64,
    /// 累计被迫全量重同步的次数（消费端落后 / 页面卡顿）。
    pub lagged: u64,
}

impl PtyManager {
    /// 所有内嵌终端的开销快照。只在诊断面板打开时按秒调用。
    pub fn stats(&self) -> PtyStats {
        let map = self.sessions.lock().expect("pty 表锁中毒");
        let mut out = PtyStats {
            sessions: map.len(),
            ..PtyStats::default()
        };
        for s in map.values() {
            out.watchers += s.watchers();
            out.scrollback_bytes += s.scrollback_bytes();
            out.bytes_out += s.bytes_out();
            out.chunks_out += s.chunks_out();
            out.lagged += s.lagged();
        }
        out
    }

    /// 起一个交互式进程并把会话登记进表（`id` 用 run_id）。
    ///
    /// `env` 是给子进程补的环境变量（`runner` 用它注入动态上报入口）。
    pub fn spawn(
        &self,
        id: &str,
        program: &str,
        args: &[String],
        cwd: Option<&Path>,
        env: &[(String, String)],
        cols: u16,
        rows: u16,
    ) -> Result<Arc<PtySession>> {
        let session = spawn_session(program, args, cwd, env, cols, rows)?;
        self.sessions
            .lock()
            .expect("pty 表锁中毒")
            .insert(id.to_owned(), session.clone());
        // 上限闸：点一条任务就拉起一个终端、切走不销毁 ⇒ 频繁切换会堆进程。超过上限把
        // 最久没被碰的收掉（会话在 CLI 自己的库里，切回去随时能冷启动重开）。
        // ⚠️ 只收**没人连着 WS** 的，见 `evict_lru`。
        self.evict_lru(id);
        Ok(session)
    }

    /// 超上限就回收「最久没被碰」的终端（**跳过刚插进来的这条**）。
    ///
    /// ⚠️ 两条硬约束：
    ///   ① 跳过刚插进来的这条 —— 它还没连上 WS（`watchers()==0`），否则一出生就被自己收掉；
    ///   ② **只收没人连着 WS 的**（`watchers()==0`）。有人看着 = 正在用，不参与淘汰；
    ///      全都有人看着就宁可超上限，也不杀用户眼前那个终端。
    fn evict_lru(&self, just_inserted: &str) {
        // 先在锁内挑出该收的 id（活着的、没人看的、最旧的、超过上限的那几个），再出锁 remove（remove 会杀进程）。
        let victims: Vec<String> = {
            let map = self.sessions.lock().expect("pty 表锁中毒");
            let live: Vec<(&String, &Arc<PtySession>)> = map
                .iter()
                .filter(|(k, s)| k.as_str() != just_inserted && !s.exited() && s.watchers() == 0)
                .collect();
            let excess = (map.len()).saturating_sub(MAX_LIVE_SESSIONS);
            if excess == 0 {
                return;
            }
            let mut by_age: Vec<(&String, Instant)> =
                live.iter().map(|(k, s)| (*k, s.last_active())).collect();
            by_age.sort_by_key(|(_, t)| *t);
            by_age
                .into_iter()
                .take(excess)
                .map(|(k, _)| k.clone())
                .collect()
        };
        for vid in victims {
            tracing::info!(run = %vid, "终端数超上限，回收最久没碰的一个（会话还在，切回去能重开）");
            self.remove(&vid);
        }
    }

    pub fn get(&self, id: &str) -> Option<Arc<PtySession>> {
        self.sessions.lock().expect("pty 表锁中毒").get(id).cloned()
    }

    /// 从某个外部进程（MCP 子进程）沿父进程链往上找，命中的是哪个 PTY 会话 id。
    ///
    /// 为什么要这样找：agentd 拉终端时会注入 `PROJECTY_AGENTD_TERM`，但 Cursor 这类
    /// CLI 起 MCP 子进程时会把我们的 env 全清掉（只留 mcp.json 里的那几条）。子进程
    /// 手里只剩自己的 pid —— 顺着 `ppid` 往上走，撞到某个活 PTY 的根进程就知道
    /// 「这次调用是哪条终端的」，动态才能挂对连接 / 会话。
    ///
    /// `pid` 是**上报方自己的** pid，不是 PTY 根进程的 pid。
    #[cfg(unix)]
    pub fn id_of_descendant(&self, pid: u32) -> Option<String> {
        let live: Vec<(String, u32)> = self
            .sessions
            .lock()
            .ok()?
            .iter()
            .filter(|(_, s)| !s.exited())
            .map(|(k, s)| (k.clone(), s.pid()))
            .collect();
        if live.is_empty() {
            return None;
        }
        let mut cur = pid;
        // 上限 32 层：正常进程链远比这浅，纯粹防坏数据把这里带成死循环。
        for _ in 0..32 {
            let ppid = parent_pid(cur)?;
            if ppid == 0 || ppid == cur {
                return None;
            }
            if let Some((id, _)) = live.iter().find(|(_, p)| *p == ppid) {
                return Some(id.clone());
            }
            cur = ppid;
        }
        None
    }

    /// Windows 没有 `ps`；眼下只要能认就不误挂 —— 返回 `None` 走「丢弃」分支。
    #[cfg(windows)]
    pub fn id_of_descendant(&self, _pid: u32) -> Option<String> {
        None
    }

    /// 哪些会话的**裸 PTY 还活着**，值是「最近有没有真实输出」。
    ///
    /// `true` = 正在干活（AI 在回复 / 调工具）；`false` = 进程还在，但闲着等你敲字。
    /// 界面要区分「进行中 / 等你输入」两个状态时用它 —— 只问「有没有活 PTY」是分不出来的。
    ///
    /// ⚠️ 锁顺序：先取登记快照出锁，再逐条 `get`（锁 `sessions`）——
    ///    别嵌套持锁。
    pub fn live_resume_threads(&self, idle_max: u64) -> Vec<(String, bool)> {
        let snapshot: Vec<(String, String)> = self
            .resume_terms
            .lock()
            .expect("pty resume 表锁中毒")
            .iter()
            .map(|(t, i)| (t.clone(), i.clone()))
            .collect();
        snapshot
            .into_iter()
            .filter_map(|(tid, id)| {
                let s = self.get(&id)?;
                if s.exited() {
                    return None;
                }
                Some((tid, s.idle_secs() < idle_max))
            })
            .collect()
    }

    /// 删掉一条会话**之前**：把它那条裸 PTY 停掉、摘掉登记。
    ///
    /// ⚠️ 这是「删除会话」的**收尾，不是门槛**。调用方必须先确认这条会话真的能删
    ///    （没有执行在跑），再调这里 —— 反过来会「删除被拒，但终端已经被杀掉」。
    ///    返回 `true` = 真有条活终端被收了（记日志用）。
    pub fn kill_resume_term(&self, thread_id: &str) -> bool {
        // 先摘登记出锁，再 remove（锁 sessions）—— 不嵌套。
        let id = self
            .resume_terms
            .lock()
            .expect("pty resume 表锁中毒")
            .remove(thread_id);
        let Some(id) = id else { return false };
        let live = self.get(&id).map(|s| !s.exited()).unwrap_or(false);
        self.remove(&id);
        live
    }

    /// 移出表并兜底杀进程组（run 收尾 / 清理时用）。已退出的会话这里什么都不做。
    pub fn remove(&self, id: &str) {
        let Some(session) = self.sessions.lock().expect("pty 表锁中毒").remove(id) else {
            return;
        };
        session.kill();
    }

    /// 应用**正常退出**时把还挂着的终端**全收掉**（`/api/quit` / ctrl-c 那条路）。
    ///
    /// ⚠️ 只管「正常退出」：强杀（kill -9）走不到这里，那些子进程会变孤儿残留 ——
    ///    那由「下次启动的僵尸回收 + 重新拉起」兜底，这里救不了。
    pub fn remove_all(&self) {
        let ids: Vec<String> = self
            .sessions
            .lock()
            .expect("pty 表锁中毒")
            .keys()
            .cloned()
            .collect();
        if !ids.is_empty() {
            tracing::info!(count = ids.len(), "退出前收掉所有挂着的终端");
        }
        for id in ids {
            self.remove(&id);
        }
    }
}

/// 父进程 pid（拿不到 ⇒ `None`）。用 `ps` 而不是平台专用 API：这活一分钟至多几次，
/// 一次 fork 远比多引一套 libc/proc 绑定划算。
#[cfg(unix)]
fn parent_pid(pid: u32) -> Option<u32> {
    let out = crate::spawn::cmd("ps")
        .args(["-o", "ppid=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

fn read_loop(
    session: &PtySession,
    mut reader: Box<dyn Read + Send>,
    mut child: Box<dyn Child + Send + Sync>,
) {
    let mut buf = [0u8; READ_BUF];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                // 先记「刚有输出」再往下发 —— 空闲判据（`idle_secs`）读的就是它。
                *session.last_out.lock().expect("pty last_out 锁中毒") = Instant::now();
                session.bytes_out.fetch_add(n as u64, Ordering::Relaxed);
                session.chunks_out.fetch_add(1, Ordering::Relaxed);
                let chunk: Arc<[u8]> = Arc::from(&buf[..n]);
                session
                    .scrollback
                    .lock()
                    .expect("pty scrollback 锁中毒")
                    .push(chunk.clone());
                // 没有订阅者时 send 会 Err —— 正常，输出已经在 scrollback 里。
                let _ = session.output_tx.send(chunk);
            }
            // unix 下子进程退出后 master 读出 EIO —— 当 EOF 处理。
            Err(_) => break,
        }
    }
    session.exited.store(true, Ordering::Release);
    // 回收僵尸进程，退出结果留给 run 生命周期判定（ok / failed）。
    let info = child.wait().ok().map(|st| ExitInfo {
        code: Some(st.exit_code()),
    });
    *session.exit.lock().expect("pty exit 锁中毒") = info;
    let _ = session.exit_tx.send(true);
    // 自然退出的也要从孤儿登记表上摘掉（挂起复用的会话没有 run 收尾来走 `remove`）。
    crate::reaper::unregister(session.pid());
}

/// 追加式环形缓冲：整段输出留一份，WS 重连时回放。
#[derive(Default)]
struct Scrollback {
    chunks: VecDeque<Arc<[u8]>>,
    bytes: usize,
}

impl Scrollback {
    fn push(&mut self, chunk: Arc<[u8]>) {
        self.bytes += chunk.len();
        self.chunks.push_back(chunk);
        while self.bytes > SCROLLBACK_MAX {
            match self.chunks.pop_front() {
                Some(front) => self.bytes -= front.len(),
                None => break,
            }
        }
    }

    fn snapshot(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.bytes);
        for c in &self.chunks {
            out.extend_from_slice(c);
        }
        out
    }

    /// 只取最后 `max` 字节，从后往前找，不拷贝整段滚动缓冲。
    fn tail(&self, max: usize) -> Vec<u8> {
        let mut picked: Vec<&[u8]> = Vec::new();
        let mut total = 0;
        for chunk in self.chunks.iter().rev() {
            if total >= max {
                break;
            }
            let take = chunk.len().min(max - total);
            picked.push(&chunk[chunk.len() - take..]);
            total += take;
        }
        let mut out = Vec::with_capacity(total);
        for c in picked.into_iter().rev() {
            out.extend_from_slice(c);
        }
        out
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// 祖先链反查：PTY 里跑的 shell 再 fork 出来的进程，也要能认回是哪条终端。
    ///
    /// 这是 Cursor 这类 CLI 把注入 env 清掉之后**唯一**的归属线索（子进程只剩自己的 pid）。
    #[test]
    fn descendant_resolves_to_the_pty_session() {
        // PTY 子进程会登记进进程级共享的 children.json —— 跟收割机测试串行，别互踩。
        let _g = crate::reaper::test_guard();
        let mgr = PtyManager::default();
        let session = mgr
            .spawn("term-test", "/bin/sh", &[], None, &[], 80, 24)
            .expect("起 sh");
        session
            .write_input(b"/bin/sleep 5 & echo pid=$!\n")
            .expect("写命令");
        let pid = (0..100)
            .find_map(|_| {
                std::thread::sleep(std::time::Duration::from_millis(50));
                let raw = session.scrollback_snapshot();
                String::from_utf8_lossy(&raw)
                    .lines()
                    .find_map(|l| l.trim().strip_prefix("pid=")?.parse::<u32>().ok())
            })
            .expect("从终端输出里读出 sleep 的 pid");
        assert_eq!(mgr.id_of_descendant(pid).as_deref(), Some("term-test"));
        mgr.remove("term-test");
    }
}
