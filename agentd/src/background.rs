//! 助手起的**常驻进程**（`npm run dev` / `vite` / `watch` 这类不会自己退出的命令）。
//!
//! 用户 2026-10-17：「如果助手启动了命令开启一些常驻任务，在输入框的上方吸附一个条幅，
//! 点击可以向上展开正在运行的后台任务」。
//!
//! ⚠️ 2026-11-01 位置改了：输入框**上方**那一摞只留给「有个问题在等你答、不答会超时」的
//!    审批 / 提问卡，后台任务不是问题 ⇒ 收进输入框**底栏**那枚「后台任务」胶囊
//!    （`ui-app/src/lib/components/BackgroundPill.svelte`），点开才是这份列表。
//!
//! 三条入口：
//! - `run_command` 带 `background: true` ⇒ 在 **PTY（真终端）里的交互式 shell** 起，工具立刻返回；
//!   右栏「终端」tab 能接上同一条会话接管（`/api/background/ws`）。因为背后留着 shell，
//!   按 Ctrl+C 只中断当前命令、退回提示符，人能接着敲（2026-12-09 用户）；
//! - 没带但跑满 `CMD_TIMEOUT` ⇒ **不再杀掉**，转后台（模型忘了传参也不丢进程）。
//!   这条路已经是个管道进程，没法再变成终端 ⇒ 只能只读看输出。
//! - 没带、命令**自己退出了**，但它拉起来的进程还在跑 ⇒ 按**进程组**登记一条
//!   「残留进程」任务（[`adopt_leftovers`]）。2026-11-03 用户报的那件事：助手起了个
//!   headless Chrome 验收页面，命令一退 Chrome 就查无此人，用户只听到机器在响。
//!   这类进程没有 stdout、也没有终端可接 ⇒ 界面那一行只有「停止」。
//!
//! ⚠️ 进程活在 agentd 进程里：agentd 退出就跟着没了（没做成守护进程）。
//!    唯一的例外是「残留进程」那一类 —— 它们本来就不是 agentd 的孩子（父 shell 已经退出、
//!    被 init 接走），agentd 退出它们照跑，只是这份表跟着没了、没人管得了它们。
//! ⚠️ 输出只留尾巴（[`TAIL_MAX`]）：条幅 / 只读接口看的是「最近发生了什么」，不是全量日志。
//!    PTY 任务另有一份 512KB 滚动缓冲，终端接上时由 WS 全量回放。

// 只有「残留进程」那一类要按程序名归堆（见 `format_procs`），而那一类只存在于 unix。
#[cfg(unix)]
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Child;

/// 每个流最多留多少字节。
const TAIL_MAX: usize = 64 * 1024;

/// 返回给界面的尾巴最多多少字节（比 [`TAIL_MAX`] 小得多：这条每秒都在轮询）。
const VIEW_MAX: usize = 8 * 1024;

/// 一个进程的两路输出（`stdout` / `stderr` 分开存 —— 前台执行要分开展示）。
#[derive(Default)]
pub struct Buffers {
    out: Mutex<String>,
    err: Mutex<String>,
}

impl Buffers {
    pub fn out(&self) -> String {
        self.out.lock().map(|g| g.clone()).unwrap_or_default()
    }
    pub fn err(&self) -> String {
        self.err.lock().map(|g| g.clone()).unwrap_or_default()
    }
    fn push(m: &Mutex<String>, b: &[u8]) {
        let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
        g.push_str(&String::from_utf8_lossy(b));
        if g.len() > TAIL_MAX {
            // 按字符边界裁，别切出半个汉字
            let mut cut = g.len() - TAIL_MAX;
            while cut < g.len() && !g.is_char_boundary(cut) {
                cut += 1;
            }
            g.replace_range(..cut, "");
        }
    }
}

/// 把一路输出接进 `buf`，直到进程关掉它（EOF）。
pub fn pump<R>(mut r: R, buf: Arc<Buffers>, to_stderr: bool)
where
    R: AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut chunk = [0u8; 8192];
        loop {
            match r.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let m = if to_stderr { &buf.err } else { &buf.out };
                    Buffers::push(m, &chunk[..n]);
                }
            }
        }
    });
}

/// 后台进程怎么跑的两种方式，外加一种「不是我们 spawn 的」。
enum Proc {
    /// 管道：stdout / stderr 分开抓（`run_command` 前台超时转后台的那条路）。
    Pipe {
        child: Arc<tokio::sync::Mutex<Child>>,
        buf: Arc<Buffers>,
    },
    /// 真终端（PTY）：跟右栏终端同一种，能接 WebSocket、能敲命令。
    Pty(Arc<crate::pty::PtySession>),
    /// **残留进程**：命令自己退出了，但它拉起来的子进程还在跑（headless Chrome 就是这么
    /// 隐身的）。按**进程组**一条，不是按 pid 一条 —— Chrome 一个实例就十几个子进程，
    /// 逐条登记会把列表刷屏，而「停止」本来就是整组收。
    /// ⚠️ 既没有 stdout（当初是管道跑的，句柄跟着父 shell 一起没了），也没有终端可接
    ///    ⇒ 界面那一行只有「停止」，点不开任何 tab。
    /// ⚠️ 只有 unix 会构造：Windows 没有 POSIX 进程组，等价物是 Job Object（见
    ///    [`adopt_leftovers`] 的 not(unix) 桩），没做 ⇒ 那边登记不出这一类。
    #[cfg_attr(not(unix), allow(dead_code))]
    Leftover {
        /// 进程号 == 当初那条命令的 pid（`process_group(0)` ⇒ 它就是组长）。
        pgid: u32,
        /// 这一组里现在还算数的成员，给人看的形态（`["Google Chrome ×9", …]`）。
        /// 存活轮询顺手刷新，见 [`spawn_group_watch`]。
        names: Mutex<Vec<String>>,
    },
}

/// 一条任务结束了没有、什么时候结束的、结束时是什么码。
///
/// ⚠️ `Ended { code: None }` 是「结束了，但**没有退出码可报**」：残留进程那一类不是
///    agentd 直接 spawn 的，`wait()` 不到，只知道这组空了。界面据此显示「已停止」。
/// ⚠️ `at` 是给「列表还显不显示」用的，不是给人看的 started_at。以前没有它，列表只能
///    一律把跑完的留 10 分钟 —— 一次性 `cargo test` 也跟着挂在那枚胶囊里（2026-11-15）。
#[derive(Debug, Clone, Copy, PartialEq)]
enum End {
    Running,
    Ended {
        code: Option<i32>,
        at: std::time::Instant,
    },
}

impl End {
    /// 抽成纯函数好测：列表口径不依赖「有没有真的起过进程」。
    fn visible(self) -> bool {
        match self {
            End::Running => true,
            End::Ended { at, .. } => at.elapsed() < SHOW_DONE,
        }
    }
}

struct Task {
    id: String,
    command: String,
    workdir: PathBuf,
    pid: u32,
    /// 给人看的启动时刻（RFC3339）。「什么时候结束的」在 `End::Ended` 里。
    started_at: String,
    proc: Proc,
    end: Mutex<End>,
}

impl Task {
    fn tail(&self, max: usize) -> String {
        match &self.proc {
            Proc::Pipe { buf, .. } => tail_of(buf, max),
            // 终端输出带 ANSI；这里只是给条幅/只读接口一份尾巴，界面正常是接 WS 看原文。
            Proc::Pty(s) => String::from_utf8_lossy(&s.tail(max)).to_string(),
            // 残留进程没有输出可给（句柄早就随父 shell 一起没了）。
            Proc::Leftover { .. } => String::new(),
        }
    }

    fn end(&self) -> End {
        *self.end.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn mark_ended(&self, code: Option<i32>) {
        *self.end.lock().unwrap_or_else(|e| e.into_inner()) = End::Ended {
            code,
            at: std::time::Instant::now(),
        };
    }

    /// 这该出现在「后台任务」列表里吗：还在跑的算；刚结束的再留一眨眼看退出码。
    /// 跑完超过 [`SHOW_DONE`] 的不再算 —— 一枚胶囊不是历史日志。
    fn visible(&self) -> bool {
        self.end().visible()
    }

    /// 是不是「残留进程」那一类，是的话把成员名单带出来。
    fn leftover(&self) -> Option<Vec<String>> {
        match &self.proc {
            Proc::Leftover { names, .. } => {
                Some(names.lock().unwrap_or_else(|e| e.into_inner()).clone())
            }
            _ => None,
        }
    }
}

/// 界面要的一条后台任务。
#[derive(Debug, Clone, serde::Serialize)]
pub struct TaskInfo {
    pub id: String,
    pub command: String,
    pub pid: u32,
    /// RFC3339。
    pub started_at: String,
    pub running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// `true` = 真终端（PTY）方式起的 ⇒ 右栏能接上去接管。`false` = 前台超时转后台的管道。
    pub pty: bool,
    /// `true` = 「命令已经退出、它留下的进程」（[`Proc::Leftover`]）⇒ **没有输出、没有终端**，
    /// 界面那一行点不开 tab，只有「停止」。
    pub leftover: bool,
    /// 残留进程都有谁（`["Google Chrome ×9", "chrome_crashpad_handler"]`）。
    /// 只有 `leftover` 为真才非空；⚠️ 别看它空不空来判断类别 —— 那一条停了以后名单就清空了。
    pub procs: Vec<String>,
    /// 最近一段输出（两路合在一起，最多 [`VIEW_MAX`]）。
    pub tail: String,
}

/// 一条任务 → 界面要的那份。`list` / `find` 共用，只差尾巴给多长。
fn info(t: &Task, tail_max: usize) -> TaskInfo {
    let end = t.end();
    let procs = t.leftover();
    TaskInfo {
        id: t.id.clone(),
        command: t.command.clone(),
        pid: t.pid,
        started_at: t.started_at.clone(),
        running: end == End::Running,
        exit_code: match end {
            End::Ended { code, .. } => code,
            End::Running => None,
        },
        pty: matches!(&t.proc, Proc::Pty(_)),
        leftover: procs.is_some(),
        procs: procs.unwrap_or_default(),
        tail: t.tail(tail_max),
    }
}

fn registry() -> &'static Mutex<Vec<Arc<Task>>> {
    static REG: OnceLock<Mutex<Vec<Arc<Task>>>> = OnceLock::new();
    REG.get_or_init(|| Mutex::new(Vec::new()))
}

fn tail_of(buf: &Buffers, max: usize) -> String {
    let mut s = buf.out();
    let e = buf.err();
    if !e.trim().is_empty() {
        s.push_str(&e);
    }
    if s.len() > max {
        let mut cut = s.len() - max;
        while cut < s.len() && !s.is_char_boundary(cut) {
            cut += 1;
        }
        s = s[cut..].to_string();
    }
    s
}

fn new_id(pid: u32) -> String {
    format!(
        "bg-{pid}-{}",
        chrono::Local::now()
            .timestamp_millis()
            .rem_euclid(1_000_000)
    )
}

/// 收下一个**已经在跑**的子进程，挂进后台表，返回它的 id。
///
/// 调用方负责先把 stdout / stderr 交给 [`pump`]（这里只接管进程本身），并且**已经让它
/// 自成一个进程组**（前台那条路是 `process_group(0)`）—— [`kill_task`] 按 `-<pid>` 整组收，
/// 组长不是它自己就会漏杀／错杀。
pub fn adopt(workdir: &Path, command: &str, child: Child, buf: Arc<Buffers>) -> String {
    let pid = child.id().unwrap_or(0);
    let id = new_id(pid);
    let child = Arc::new(tokio::sync::Mutex::new(child));
    let task = Arc::new(Task {
        id: id.clone(),
        command: command.to_string(),
        workdir: workdir.to_path_buf(),
        pid,
        started_at: chrono::Local::now().to_rfc3339(),
        proc: Proc::Pipe {
            child: child.clone(),
            buf,
        },
        end: Mutex::new(End::Running),
    });
    registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(task.clone());

    // 盯退出码。⚠️ 不能 `wait()` 等 —— 那会把 child 借走，`stop` 就杀不了了。
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(400)).await;
            let mut c = child.lock().await;
            match c.try_wait() {
                Ok(Some(st)) => {
                    task.mark_ended(Some(st.code().unwrap_or(-1)));
                    break;
                }
                Ok(None) => {}
                Err(_) => break,
            }
        }
    });
    id
}

/// 起一条后台任务：**真终端（PTY）里的交互式 shell**，右栏能接上去接管。
///
/// 返回 `(id, pid)`。`background: true` 的 `run_command` 和 e2e 注入都走这里。
///
/// ⚠️ 命令不是用 `sh -c` 跑，而是**喂给一个交互式 shell**。区别就在 Ctrl+C：
///    `sh -c "cmd"` 是非交互 shell、只为跑这一条，命令一被中断 shell 跟着退 ⇒ 整条任务
///    「已结束」，没处继续输入。交互式 shell 里 Ctrl+C 只打断当前前台命令，shell 退回
///    提示符，人能接着敲别的（2026-12-09 用户：想在一停服务后继续输命令）。
///
/// ⚠️ 但「任务结束」仍然按**那条命令**算，不是按 shell 算（2026-12-09 用户：Ctrl+C 之后
///    输入框上方那枚「后台任务」chip 还挂着，应该没有）。所以命令跑完/被中断时，同一行里
///    紧接着把退出码写进一个临时文件，[`watch_command_done`] 看到就 `mark_ended` ——
///    胶囊立刻消失，而 shell 还活着，右栏终端照样能敲。任务记录本身照旧留 [`KEEP_DONE`]，
///    已打开的 tab 还能接着用。
pub fn spawn_pty(workdir: &Path, command: &str) -> Result<(String, u32), String> {
    let (program, args) = shell_argv(command);
    let session = crate::pty::spawn_session(
        &program,
        &args,
        Some(workdir),
        &[],
        crate::pty::DEFAULT_COLS,
        crate::pty::DEFAULT_ROWS,
    )
    .map_err(|e| format!("起不来：{e}"))?;
    let pid = session.pid();
    let id = new_id(pid);
    // unix 是交互式 shell ⇒ 命令得当输入喂进去，还要先关作业控制：
    //   `set +m` 让后续命令留在 shell 自己的进程组里 —— 「停止」是按 `kill -<pgid>`
    //   整组收的（见 `kill_task`/`PtySession::kill`）。开着作业控制时前台命令会自成一个
    //   进程组，只杀 shell 那个组会漏掉它，dev server 变孤儿还占着端口。
    //   `cmd; printf … > 文件` 放在**同一行**：shell 先把整行解析完，命令的 stdin 读不到
    //   后面这句（不然 REPL 类命令会把它当输入吃掉）。tty 输入队列会把这一行存住，
    //   等 shell 初始化完再读，不会丢。
    // windows 的 `cmd /K` 直接把命令当参数，不用喂；也就没有这个完成探测（见 `shell_argv`）。
    #[cfg(not(windows))]
    {
        let done = done_marker_path(&id);
        let script = format!(
            "set +m\n{command}; printf '%s' \"$?\" > '{}'\n",
            done.display()
        );
        if let Err(e) = session.write_input(script.as_bytes()) {
            // 喂不进去就把刚起的 shell 收掉，别留一条没人登记的会话
            session.kill();
            return Err(format!("把命令写进终端失败：{e}"));
        }
        watch_command_done(id.clone(), session.clone(), done);
    }
    Ok((register_pty(workdir, command, session, id), pid))
}

/// 命令退出码的落点（见 [`spawn_pty`]）。按任务 id 唯一，跑完就删。
#[cfg(not(windows))]
fn done_marker_path(id: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("projecty-bg-{id}.code"))
}

/// 盯「那条命令」什么时候结束：临时文件一出现就 `mark_ended`。
///
/// ⚠️ 只结束**任务记录**，不动 shell —— 人还能在同一个终端里接着敲命令。
/// 250ms 一拍、只有物化在跑的后台任务才有（个位数），够轻。shell 先退了（用户敲 `exit`）
/// 就算没等到文件也收尾，别空转。
#[cfg(not(windows))]
fn watch_command_done(id: String, session: Arc<crate::pty::PtySession>, path: std::path::PathBuf) {
    tokio::spawn(async move {
        loop {
            if let Ok(raw) = std::fs::read_to_string(&path) {
                let code = raw.trim().parse::<i32>().ok();
                if let Some(t) = find_task(&id) {
                    t.mark_ended(code);
                }
                let _ = std::fs::remove_file(&path);
                return;
            }
            if session.exited() {
                let _ = std::fs::remove_file(&path);
                return;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    });
}

/// 后台任务用哪种 shell 起。
///
/// unix：`sh -i`（交互式）—— 命令由 [`spawn_pty`] 写进终端，而不是 `-c`。
/// windows：`cmd /K` 而不是 `/C` —— `/C` 跑完就关窗口，`/K` 会留在命令提示符。
/// ⚠️ Windows 没有 `printf > 文件` 这套完成探测，任务要等 cmd 自己退（用户敲 exit）
///    才算结束 —— 已知限制，macOS / Linux 才是主路径。
#[cfg(windows)]
fn shell_argv(command: &str) -> (String, Vec<String>) {
    ("cmd".to_owned(), vec!["/K".to_owned(), command.to_owned()])
}

#[cfg(not(windows))]
fn shell_argv(_command: &str) -> (String, Vec<String>) {
    ("sh".to_owned(), vec!["-i".to_owned()])
}

fn register_pty(
    workdir: &Path,
    command: &str,
    session: Arc<crate::pty::PtySession>,
    id: String,
) -> String {
    let pid = session.pid();
    let task = Arc::new(Task {
        id: id.clone(),
        command: command.to_string(),
        workdir: workdir.to_path_buf(),
        pid,
        started_at: chrono::Local::now().to_rfc3339(),
        proc: Proc::Pty(session.clone()),
        end: Mutex::new(End::Running),
    });
    registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(task.clone());

    // `wait_for` 在「订阅时就已经退出」的情况下立刻返回，起完就退的命令不会漏。
    // ⚠️ 只在**还没结束**时才改：命令结束那一路由 `watch_command_done` 先标好了
    //    （shell 之后才退），别用 shell 的退出码把「什么时候结束的」冲掉。
    let mut exit_rx = session.exit_watch();
    tokio::spawn(async move {
        let _ = exit_rx.wait_for(|v| *v).await;
        if task.end() != End::Running {
            return;
        }
        let code = session
            .exit_info()
            .and_then(|i| i.code)
            .map(|c| c as i32)
            .unwrap_or(-1);
        task.mark_ended(Some(code));
    });
    id
}

/// 命令**自己退出了**，但它拉起来的进程还在跑 ⇒ 按进程组登记一条「残留进程」任务。
///
/// 这就是 2026-11-03 那件事的兜底：助手起 headless Chrome 做验收，Chrome 是 `sh -c` 的
/// 子进程，命令一退 Chrome 就被 init 接走 —— 用户只听到机器在响、界面上什么都没有。
/// 现在它进 [`list`]，跟常驻任务同一枚「后台任务」胶囊里可见、可停。
///
/// ⚠️ 只在 unix 有意义：Windows 没有 POSIX 进程组，等价物是 Job Object
///    （`CreateJobObjectW` + `AssignProcessToJobObject`，得在 spawn 当时挂上去），
///    这里没做 ⇒ 直接返回 `None`，**不假装扫过**。
/// ⚠️ 抓不到主动 `setsid` 脱离进程组的孙子 —— 那是已知上限。
///
/// 返回 `Some(id)` = 登记了一条；`None` = 这一组里没别人了（常态，什么都不登记）。
#[cfg(unix)]
pub fn adopt_leftovers(workdir: &Path, command: &str, pgid: u32) -> Option<String> {
    // pgid == 0 是「拿不到 pid」的哨兵：`kill -TERM -0` 会打到**我们自己**整个进程组，
    // 绝不能登记（跟 reaper::register 同一道闸）。
    if pgid == 0 {
        return None;
    }
    let members = group_members(pgid);
    if members.is_empty() {
        return None;
    }
    let names = Mutex::new(format_procs(&members));
    let id = new_id(pgid);
    let task = Arc::new(Task {
        id: id.clone(),
        command: command.to_string(),
        workdir: workdir.to_path_buf(),
        pid: pgid,
        started_at: chrono::Local::now().to_rfc3339(),
        proc: Proc::Leftover { pgid, names },
        end: Mutex::new(End::Running),
    });
    registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(task.clone());
    tracing::info!(
        pgid,
        procs = ?task.leftover(),
        command,
        "命令退出了，但它拉起的进程还在跑：登记成后台任务"
    );
    spawn_group_watch(pgid, task);
    Some(id)
}

/// 非 unix：没有进程组可数 ⇒ 不登记（见上面 unix 版本的说明）。
#[cfg(not(unix))]
pub fn adopt_leftovers(_workdir: &Path, _command: &str, _pgid: u32) -> Option<String> {
    None
}

/// 这一组里还有哪些**还活着**的成员：`(pid, 程序名)`。
///
/// 没有「按 pgid 枚举」的现成接口（Linux 要遍历 `/proc`、macOS 要走 libproc），而这两个
/// 平台都自带 `ps` ⇒ 全表扫一遍挑 `pgid` 相同的。一次十来毫秒，只在「命令刚退出」和
/// 1.5 秒一次的存活轮询里跑，残留任务又是个数位数的量，不值当为它引 FFI 依赖。
#[cfg(unix)]
fn group_members(pgid: u32) -> Vec<(u32, String)> {
    let out = match crate::spawn::cmd("ps")
        .args(["-A", "-o", "pid=,pgid=,state=,comm="])
        .output()
    {
        Ok(o) if o.status.success() => o,
        _ => return Vec::new(),
    };
    parse_group(&String::from_utf8_lossy(&out.stdout), pgid)
}

/// 解析 `ps` 那份表：只留这一组、且不是僵尸的成员。抽成纯函数好测。
///
/// ⚠️ `comm` 必须放在**最后一列**：macOS 上它是可执行文件的完整路径，`/Applications/
///    Google Chrome.app/…/Google Chrome` 里带空格，按空白切成 token 会切成 `/Applications/Google`。
///    ⇒ 前三列（pid / pgid / state）本来就不含空格，切三刀，剩下整段原样留着当 comm。
#[cfg(unix)]
fn parse_group(text: &str, pgid: u32) -> Vec<(u32, String)> {
    let mut v = Vec::new();
    for line in text.lines() {
        let Some((pid_col, r)) = next_col(line) else {
            continue;
        };
        let Some((group_col, r)) = next_col(r) else {
            continue;
        };
        let Some((state_col, r)) = next_col(r) else {
            continue;
        };
        if state_col.starts_with('Z') || group_col.parse::<u32>().ok() != Some(pgid) {
            continue;
        }
        let Ok(pid) = pid_col.parse::<u32>() else {
            continue;
        };
        // basename 才是给人看的程序名（全路径又长又全是噪音）
        let comm = r.trim();
        let name = comm.rsplit(['/', '\\']).next().unwrap_or(comm).trim();
        if !name.is_empty() {
            v.push((pid, name.to_owned()));
        }
    }
    v
}

/// 取走开头那一列（一个不含空格的 token），返回 (这一列, 剩下的整段)。
#[cfg(unix)]
fn next_col(s: &str) -> Option<(&str, &str)> {
    let s = s.trim_start();
    if s.is_empty() {
        return None;
    }
    let end = s.find(char::is_whitespace).unwrap_or(s.len());
    Some((&s[..end], &s[end..]))
}

/// 组内成员 → 给人看的名单：按程序名归堆、个数多的排前面，最多列 4 种。
/// 形如 `["Google Chrome ×9", "chrome_crashpad_handler"]`（只有一份时不带 ×N）。
#[cfg(unix)]
fn format_procs(members: &[(u32, String)]) -> Vec<String> {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for (_, name) in members {
        *counts.entry(name).or_default() += 1;
    }
    let mut sorted: Vec<(&str, usize)> = counts.into_iter().collect();
    sorted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    let mut out: Vec<String> = sorted
        .iter()
        .take(4)
        .map(|(n, c)| {
            if *c > 1 {
                format!("{n} ×{c}")
            } else {
                (*n).to_owned()
            }
        })
        .collect();
    let rest = sorted.len().saturating_sub(4);
    if rest > 0 {
        out.push(format!("等 {rest} 种"));
    }
    out
}

/// 盯这一组还剩谁：还有人 ⇒ 刷新名单，空了 ⇒ 标「已停止」。
///
/// 1.5 秒一次 `ps` —— 这些进程不是 agentd 直接 spawn 的，`wait()` 不到，只能轮询发现
/// 它们什么时候没了。两个出口自己收：组空了、记录被摘了。
#[cfg(unix)]
fn spawn_group_watch(pgid: u32, task: Arc<Task>) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            if !listed(&task.id) {
                // 记录已经被摘掉（用户点了删除 / 收尾中）⇒ 没人在看这一条，别空转
                break;
            }
            let members = group_members(pgid);
            if members.is_empty() {
                task.mark_ended(None);
                break;
            }
            if let Proc::Leftover { names, .. } = &task.proc {
                *names.lock().unwrap_or_else(|e| e.into_inner()) = format_procs(&members);
            }
        }
    });
}

/// 这条记录还在表里吗（[`spawn_group_watch`] 的退出条件）。
#[cfg(unix)]
fn listed(id: &str) -> bool {
    registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|t| t.id == id)
}

/// 整组收掉：先 TERM 给个体面退出，宽限一拍还活着就 KILL。
/// 返回 `false` = 这一组本来就没人（已经自己退了 / 早被收过）。
#[cfg(unix)]
async fn kill_group(pgid: u32) -> bool {
    if group_members(pgid).is_empty() {
        return false;
    }
    // `signal_unix` 发的是 `-<pgid>`（负号 = 整个进程组），跟 runner / reaper 同一个写法。
    crate::runner::signal_unix("TERM", pgid);
    tokio::time::sleep(Duration::from_millis(600)).await;
    if !group_members(pgid).is_empty() {
        crate::runner::signal_unix("KILL", pgid);
        // KILL 落地到进程表消失有一小段时间；等一下再让调用方复核，界面上那条
        // 才不会「点了停止、还显示在跑」。
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    true
}

/// Windows：没有进程组这个概念，而这类任务在 Windows 上根本不会登记
/// （见 not(unix) 版的 [`adopt_leftovers`]）。这个桩只为 `Proc::Leftover` 那条分支编得过。
#[cfg(not(unix))]
async fn kill_group(_pgid: u32) -> bool {
    false
}

/// 按 id 找到一条后台任务的 PTY 会话（只有真终端方式起的才有）。
/// 右栏终端接后台任务时用它 —— 管道任务没有可接的终端。
pub fn session(id: &str) -> Option<Arc<crate::pty::PtySession>> {
    let t = registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|t| t.id == id)?
        .clone();
    match &t.proc {
        Proc::Pty(s) => Some(s.clone()),
        Proc::Pipe { .. } => None,
        // 残留进程：命令早退了，连管道都没了，谈不上「接一个终端」。
        Proc::Leftover { .. } => None,
    }
}

/// 跑完的任务**从列表里**消失得多快：只留一眨眼看退出码，不当历史日志挂十分钟。
const SHOW_DONE: Duration = Duration::from_secs(20);

/// 记录**本体**跑完留多久：右栏已经打开的 tab 还要按 id 读输出 / 接终端。
/// 跟 [`SHOW_DONE`] 是两件事 —— 以前把这两个数混成一个，列表才堆满跑完的一次性命令。
const KEEP_DONE: Duration = Duration::from_secs(600);

/// 某个工作目录下**还在跑**的后台任务（新的在前）。刚结束的会短暂留着显示退出码。
pub fn list(workdir: Option<&str>) -> Vec<TaskInfo> {
    list_with(workdir, VIEW_MAX)
}

/// 只要任务状态、**不带输出尾巴**：5 秒轮询的瘦身版用。
///
/// 条幅只看 command / running / pty / exit_code；真正的输出由 `/api/background/log`
/// 或终端 WS 单独取。每拍给每个任务带 8KB tail 纯属浪费。
pub fn list_brief(workdir: Option<&str>) -> Vec<TaskInfo> {
    list_with(workdir, 0)
}

fn list_with(workdir: Option<&str>, tail_max: usize) -> Vec<TaskInfo> {
    let Some(w) = workdir else {
        return Vec::new();
    };
    let w = Path::new(w);
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    // 记录本体的清理按「什么时候结束的」算，不按「什么时候起的」：跑了二十分钟的
    // dev server 一停就被清掉的话，右栏正开着的 tab 会突然查无此人。
    reg.retain(|t| match t.end() {
        End::Running => true,
        End::Ended { at, .. } => at.elapsed() < KEEP_DONE,
    });
    let mut v: Vec<TaskInfo> = reg
        .iter()
        // 列表只给活的（外加刚结束看退出码的）。已退出的一次性命令不冒充后台任务。
        .filter(|t| t.workdir == w && t.visible())
        .map(|t| info(t, tail_max))
        .collect();
    v.reverse();
    v
}

/// 按 id 找一条（不分工作目录），并把**全量**尾巴（最多 [`TAIL_MAX`]）带上。
///
/// 管道任务（前台超时转后台）的只读回退视图用它；PTY 任务正常接 WebSocket 看原文。
/// ⚠️ 找不到就返回 `None` —— 老任务会被 `list()` 顺手清掉（见那里的 `retain`），
///    界面据此说「已经收掉了」，而不是画一块空白。
pub fn find(id: &str) -> Option<TaskInfo> {
    let t = registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|t| t.id == id)?
        .clone();
    Some(info(&t, TAIL_MAX))
}

/// e2e 注入用：起一条**真的** shell 命令当后台任务（`sh -c <command>`，PTY）。
///
/// ⚠️ 只被 `PROJECTY_E2E=1` 才挂的 debug 接口调到，正式二进制里那条路由根本不存在
///    （见 `ui.rs` 里 `e2e_background_spawn` 的 cfg 闸）。
pub fn spawn_shell(workdir: &Path, command: &str) -> Result<String, String> {
    spawn_pty(workdir, command).map(|(id, _)| id)
}

/// 收掉一条任务的进程（不管记录留不留）。
/// 返回 `false` = 本来就没人活着（已经自己退了 / 早被收过）。
///
/// ⚠️ 三类都按**进程组**收，不是只收那个句柄：`sh -c` 的孙进程（dev server、headless
///    Chrome）在同一个组里，只杀 shell 等于当场再造一批残留进程 —— 「停止」不能自己制造
///    它要防的东西。两条 spawn 路都让它们当组长（PTY 走 `setsid`，前台管道走
///    `process_group(0)`），所以 `pid == pgid`，`kill -TERM -<pid>` 正好整组。
async fn kill_task(t: &Task) -> bool {
    match &t.proc {
        Proc::Pipe { child, .. } => {
            #[cfg(unix)]
            {
                let killed = kill_group(t.pid).await;
                // 组长（`sh`）自己也要收掉：`start_kill` 顺手 `wait` 回收，不留僵尸。
                let _ = child.lock().await.start_kill();
                return killed;
            }
            #[cfg(not(unix))]
            child.lock().await.start_kill().is_ok()
        }
        Proc::Pty(s) => {
            let live = !s.exited();
            // `PtySession::kill` 自己就是按进程组杀的
            s.kill();
            live
        }
        Proc::Leftover { pgid, .. } => {
            let had = kill_group(*pgid).await;
            #[cfg(unix)]
            if had && group_members(*pgid).is_empty() {
                // 当场确认收干净了 ⇒ 立刻标「已停止」，不用等下一拍轮询（1.5 秒）才翻过来
                t.mark_ended(None);
            }
            had
        }
    }
}

/// 停掉一条。`false` = 没这条（或已经退了）。
pub async fn stop(id: &str) -> bool {
    let t = find_task(id);
    match t {
        Some(t) => kill_task(&t).await,
        None => false,
    }
}

/// 删掉一条：还在跑就先杀掉，然后**从表里摘掉**。`false` = 本来就没这条。
///
/// ⚠️ 跟 [`stop`] 的区别不是「杀不杀」，是**记录留不留**：`stop` 只杀进程，记录留着让
///    列表短暂显示「已停止 / 退出 N」（见 [`SHOW_DONE`]）、右栏 tab 还能读输出。
///    而条幅上那个删除 icon 的语义是「这条我不要了」—— 只 stop 不摘的话，下一拍
///    `/api/threads` 一刷它又冒出来（2026-10-26 用户：点删除就要它消失）。
pub async fn remove(id: &str) -> bool {
    let Some(t) = find_task(id) else {
        return false;
    };
    // 先杀再摘：反过来摘完就找不到 Proc 了，进程会变成孤儿
    kill_task(&t).await;
    registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|x| x.id != id);
    true
}

/// 全部停掉（agentd 退出时用）。
pub async fn stop_all() {
    let all: Vec<Arc<Task>> = registry().lock().unwrap_or_else(|e| e.into_inner()).clone();
    for t in all {
        kill_task(&t).await;
    }
}

fn find_task(id: &str) -> Option<Arc<Task>> {
    registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|t| t.id == id)
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffers_keep_the_tail_and_cut_on_a_char_boundary() {
        let b = Buffers::default();
        // 造一段超过 TAIL_MAX 的中文
        let chunk = "测试".repeat(1024);
        for _ in 0..40 {
            Buffers::push(&b.out, chunk.as_bytes());
        }
        let out = b.out();
        assert!(out.len() <= TAIL_MAX, "{}", out.len());
        assert!(out.chars().count() > 0);
        // 裁过之后仍然能正常解码（没切出半个汉字）
        assert!(std::str::from_utf8(out.as_bytes()).is_ok());
    }

    #[test]
    fn list_is_scoped_by_workdir() {
        // 没有登记过任何任务 ⇒ 空；给 None 也空
        assert!(list(None).is_empty());
        assert!(list(Some("/tmp/definitely-not-a-real-workdir")).is_empty());
    }

    /// `ps` 那张表：前三列切三刀，第四列（可执行文件全路径，**带空格**）整段留着。
    #[cfg(unix)]
    #[test]
    fn parse_group_keeps_one_group_and_skips_zombies() {
        let table = concat!(
            "    1     1 Ss   /sbin/launchd\n",
            "  900   900 S    /Applications/Google Chrome.app/Contents/MacOS/Google Chrome\n",
            "  901   900 S    /Applications/Google Chrome.app/Contents/Frameworks/Google Chrome Helper (Renderer).app/Contents/MacOS/Google Chrome Helper (Renderer)\n",
            "  902   900 Z    /bin/sh\n",
            "  903   903 S    /bin/sleep\n",
        );
        let got = parse_group(table, 900);
        assert_eq!(
            got.len(),
            2,
            "僵尸（902）和别的组（901→903）都不算：{got:?}"
        );
        assert_eq!(got[0].1, "Google Chrome");
        // 路径里带空格 ⇒ 按空白切 token 会切成「Google」，这一条就是防它
        assert_eq!(got[1].1, "Google Chrome Helper (Renderer)");
    }

    #[cfg(unix)]
    #[test]
    fn format_procs_counts_by_name_and_caps_the_list() {
        let m: Vec<(u32, String)> = (1..=9u32)
            .map(|i| (i, "Google Chrome".to_owned()))
            .chain((10..=14).map(|i| (i, format!("helper-{i}"))))
            .collect();
        let v = format_procs(&m);
        assert_eq!(v[0], "Google Chrome ×9", "最多的排最前");
        assert_eq!(v.len(), 5, "列 4 种 + 一句「等 N 种」：{v:?}");
        assert_eq!(v[4], "等 2 种");
        // 只剩一份时不带 ×1（列表里读着像噪音）
        assert_eq!(
            format_procs(&[(7, "sleep".to_owned())]),
            ["sleep".to_owned()]
        );
    }

    /// 命令**自己退出了、子进程还在** ⇒ 抓到、登记、并且「停止」真能整组收掉。
    ///
    /// 这是这一版的全部意义：2026-11-03 用户报的「助手起了个 headless Chrome，界面上
    /// 什么都没有、机器却响了起来」就是这么来的。
    #[cfg(unix)]
    #[tokio::test]
    async fn leftovers_of_a_finished_command_are_captured_and_stoppable() {
        // 别的测试也会真起子进程并动 reaper 的表；串行跑，别互踩
        let _g = crate::reaper::test_guard();
        use std::os::unix::process::CommandExt;
        let dir = std::env::temp_dir().join(format!("projecty-bg-lo-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建临时目录");

        // `sleep 12 &` 是 sh 的孩子、同一个进程组；sh 立刻退出 ⇒ 剩下 sleep 没人管
        let mut child = crate::spawn::cmd("sh")
            .args(["-c", "sleep 12 & exit 0"])
            .current_dir(&dir)
            // 跟 `run_command` 前台那条路同一个设置：组长 = 这条命令的 pid
            .process_group(0)
            .spawn()
            .expect("起 sh");
        let pid = child.id();
        child.wait().expect("等 sh 退出");

        let id = adopt_leftovers(&dir, "sleep 12 & exit 0", pid).expect("留下的 sleep 该被抓到");
        let w = dir.to_str().expect("临时路径是 UTF-8").to_owned();
        let row = list(Some(&w))
            .into_iter()
            .find(|t| t.id == id)
            .expect("登记好了就该在列表里");
        assert!(
            row.leftover && !row.pty,
            "这一类既不是终端也不是管道：{row:?}"
        );
        assert!(
            row.procs.iter().any(|p| p.contains("sleep")),
            "名单里该有 sleep：{:?}",
            row.procs
        );
        assert!(row.tail.is_empty(), "残留进程没有输出可给");
        assert!(row.running, "刚登记时它还活着");

        assert!(stop(&id).await, "停一条活着的残留任务该返回 true");
        if crate::reaper::signals_deliverable() {
            assert!(
                group_members(pid).is_empty(),
                "「停止」必须连组里的 sleep 一起收掉，不能只改记录"
            );
            // 记录仍然留着（stop ≠ remove），但界面那一行当场就该说「已停止」
            let after = find(&id).expect("stop 不该把记录摘掉");
            assert!(!after.running, "整组收干净了 ⇒ 不用等轮询就该翻成已停止");
            assert_eq!(
                after.exit_code, None,
                "残留进程没有退出码可报，界面画「已停止」而不是「退出 -1」"
            );
        } else {
            // 拦信号的环境里收不掉：12s 后自然寿终，不留永久孤儿
            eprintln!("⚠️ 当前环境拦截信号投递（沙箱？），只断言登记，跳过「整组收掉」");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 列表口径：**还在跑的**才算后台任务；刚结束的留一眨眼看退出码，跑完的立刻退场。
    /// 以前用「启动后 10 分钟」当保留期，一次性 `cargo test` 也跟着挂在那枚胶囊里
    /// （2026-11-15 用户：界面上全是不像后台任务的后台任务）。
    #[test]
    fn list_only_shows_living_tasks_and_ones_that_just_ended() {
        let now = std::time::Instant::now();
        assert!(End::Running.visible());
        assert!(
            (End::Ended {
                code: Some(0),
                at: now - Duration::from_secs(5)
            })
            .visible(),
            "刚结束的留一眨眼看退出码"
        );
        assert!(
            !(End::Ended {
                code: None,
                at: now - SHOW_DONE - Duration::from_secs(1)
            })
            .visible(),
            "跑完超过 SHOW_DONE 的不进列表；KEEP_DONE 只管记录本体"
        );
    }

    /// 列表退场 ≠ 记录被删：右栏还开着的 tab 要按 id 继续读输出。
    #[tokio::test]
    async fn a_finished_task_leaves_the_bar_but_keeps_its_record() {
        let dir = std::env::temp_dir().join(format!("projecty-bg-visible-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建临时目录");
        let (id, _pid) = spawn_pty(&dir, "sleep 30").expect("起后台任务");
        let w = dir.to_str().expect("临时路径是 UTF-8").to_owned();
        assert!(
            list(Some(&w)).iter().any(|t| t.id == id),
            "刚起的应该在列表里"
        );

        let t = find_task(&id).expect("记录在");
        *t.end.lock().unwrap_or_else(|e| e.into_inner()) = End::Ended {
            code: Some(0),
            at: std::time::Instant::now() - SHOW_DONE - Duration::from_secs(1),
        };
        assert!(
            !list(Some(&w)).iter().any(|t| t.id == id),
            "跑完的不再占那枚胶囊"
        );
        assert!(find_task(&id).is_some(), "记录本体还在，右栏 tab 读得到输出");

        remove(&id).await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ctrl+C 只中断当前命令，交互式 shell 退回提示符 —— 人能接着敲（2026-12-09 用户）。
    ///
    /// 以前跑的是 `sh -c "cmd"`：命令一被中断，非交互 shell 跟着退，整条任务直接
    /// 「已结束」，没处继续输入。这条测试锁住新语义：中断后 shell 还活着，敲 `exit` 才真的结束。
    #[cfg(unix)]
    #[tokio::test]
    async fn ctrl_c_returns_to_the_prompt_instead_of_ending_the_task() {
        let _g = crate::reaper::test_guard();
        let dir = std::env::temp_dir().join(format!("projecty-bg-ctrlc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建临时目录");
        let (id, _pid) = spawn_pty(&dir, "sleep 30").expect("起后台任务");
        let s = session(&id).expect("会话在");
        // 等 shell 起来、`sleep 30` 真的跑起来（提示符 / echo / `set +m` 都走 PTY）
        tokio::time::sleep(Duration::from_millis(900)).await;

        s.write_input(b"\x03").expect("写 Ctrl+C");
        tokio::time::sleep(Duration::from_millis(900)).await;
        assert!(
            !s.exited(),
            "Ctrl+C 之后交互式 shell 应当留在提示符，而不是整条任务结束"
        );

        // 拦信号的环境里 sleep 不会被打断，随后敲的 exit 也读不到 —— 只断言「还活着」就收尾
        if crate::reaper::signals_deliverable() {
            // 命令被中断 ⇒ **任务**标记为结束（输入框上方那枚 chip 该消失），
            // 但 **shell 还活着**（上面已断言），终端照样能敲。
            let mut ended = false;
            for _ in 0..30 {
                if find(&id).map(|t| !t.running).unwrap_or(false) {
                    ended = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            assert!(ended, "命令被中断后，任务该结束（shell 仍活着）");
            s.write_input(b"exit\n").expect("写 exit");
            let mut rx = s.exit_watch();
            let _ = tokio::time::timeout(Duration::from_secs(5), rx.wait_for(|v| *v)).await;
            assert!(s.exited(), "敲 exit 之后任务该结束");
        } else {
            eprintln!("⚠️ 当前环境拦截信号投递（沙箱？），只断言 Ctrl+C 后 shell 还活着");
        }
        remove(&id).await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `remove` 必须**连记录一起摘掉**，不能只杀进程。
    ///
    /// 只 `stop` 的话，列表还会短暂显示「已停止 / 退出 N」（[`SHOW_DONE`]）——
    /// 条幅上点了删除、下一拍 `/api/threads` 一刷它又冒出来（2026-10-26 用户要求删除即消失）。
    #[tokio::test]
    async fn remove_drops_the_record_not_just_the_process() {
        let dir = std::env::temp_dir().join(format!("projecty-bg-remove-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建临时目录");
        let (id, _pid) = spawn_pty(&dir, "sleep 30").expect("起后台任务");
        let w = dir.to_str().expect("临时路径是 UTF-8").to_owned();
        assert!(
            list(Some(&w)).iter().any(|t| t.id == id),
            "刚起的任务应该在列表里"
        );

        assert!(remove(&id).await, "第一次删应该返回 true");
        assert!(
            !list(Some(&w)).iter().any(|t| t.id == id),
            "删完列表里不该再有"
        );
        assert!(find(&id).is_none(), "删完按 id 也查不到");
        assert!(!remove(&id).await, "删过的再删返回 false");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
