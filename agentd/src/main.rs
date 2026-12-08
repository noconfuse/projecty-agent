//! `agentd` —— Projecty 的**本地运行器**。
//!
//! 只做一件事：以配置里的身份**长轮询**后端事件，命中规则就把 agent 命令拉起来。
//!
//! ⚠️ **它不是 MCP 服务**：不监听端口给别人连、不碰 MCP。agent 进程自己按 stdio 接
//! `projecty-mcp`。所以「**什么时候、跑哪个 agent**」由这里决定；「**以什么身份操作**」
//! 由那个 agent 自己的 MCP 配置决定。两边用同一把 Key 才不会串身份。
//!
//! 直接跑 `agentd` 会**打开配置界面**（只监听 127.0.0.1）。macOS 上是一个自己的窗口
//! + 菜单栏图标（见 `gui.rs`）：**关窗口 = 最小化**，菜单栏里点「退出」才真的退。
//! 想当后台服务用：`agentd --no-ui`，交给 systemd / launchd 托管。
//!
//! ```bash
//! agentd                    # 起运行器 + 打开配置界面
//! agentd --no-ui            # 只跑事件循环（后台服务）
//! agentd --check            # 只校验配置，不连后端
//! agentd --quit             # 让正在跑的那个退出（Linux / Windows 上就靠它）
//! ```
//!
//! ⚠️ 日志**同时**写 stdout 和 `~/.projecty/agentd.log`：双击启动的形态都没有终端
//! （macOS 的 `.app`、Linux 的 `.desktop`、Windows 的开始菜单快捷方式），只写 stdout
//! 的话「双击了没反应」根本没法查。
//!
//! ⚠️⚠️ **主线程是留给界面的**：macOS 的 AppKit 和 Windows 的 WebView2 都要求窗口与事件循环
//! 在主线程，所以 tokio 运行时被放到后台线程（`core`），主线程跑 `gui::run`。
//! 没有界面时（`--no-ui` / 非 macOS / 窗口起不来）主线程就 `park` 着。

// Windows 的 release 构建走 **GUI 子系统**：双击不弹控制台黑框。
// ⚠️ 代价是那种构建里 `println!` 没有终端可写 —— 所以「给人看的那句话」一律走 `say()`
//    （它同时落 `agentd.log`），别直接 `println!`。
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::OnceLock;

use anyhow::Result;
use clap::Parser;

mod acp;
/// 本地 agent 的统一适配层：各家差异（启动 / 身份注入 / 事件形状 / 工具名）只在这里声明一次（docs/39）。
mod agent_adapter;
mod assistant;
mod background;
mod codex_acp;
mod clients;
mod config;
#[cfg(test)]
mod contracts;
mod files;
mod git;
/// 有「真窗口」的平台：macOS（WKWebView）+ Windows（WebView2）。
/// Linux 不在里面 —— wry 在 Linux 要 webkit2gtk 的 dev 库，交叉编不出来（见
/// `Cargo.toml` 那段警告），那边继续走「打开浏览器」。
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod gui;
/// 无窗口平台（Linux）：真 `gui` 编不进来，但 `runner` / `status` 层有三处通知函数是
/// 裸调用（`crate::gui::xxx()`）—— 挂一份 no-op 过去，让这些调用点一行 cfg 都不用带。
/// 窗口 / 托盘本身在 Linux 走「打开浏览器」，调用点已自带 cfg（见 `main` / `ui::activate`）。
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
#[path = "gui_noop.rs"]
mod gui;
mod history;
mod hostinfo;
mod im;
mod json;
mod net;
mod office;
mod picker;
mod pty;
mod reaper;
mod runner;
mod scratch;
mod schedules;
mod sensitive;
#[cfg(test)]
mod sensitive_cases;
mod sessions;
mod snapshot;
mod spawn;
mod status;
mod stream;
mod sweep;
mod text;
mod threads;
mod ui;
mod updater;
mod version;

#[derive(Debug, Parser)]
#[command(
    name = "projecty",
    about = "Projecty Agent：接住事件、手动确认、主动发起，把 Agent 跑起来"
)]
struct Cli {
    /// 配置文件路径（默认 `~/.projecty/projecty.toml`）。
    #[arg(long, env = "PROJECTY_CONFIG")]
    config: Option<PathBuf>,
    /// 只校验配置并打印摘要，不连后端。
    #[arg(long)]
    check: bool,
    /// 不启动配置界面（给 systemd / launchd 托管时用）。
    #[arg(long, env = "PROJECTY_NO_UI")]
    no_ui: bool,
    /// 配置界面端口。被占用时自动退到系统随机端口。
    #[arg(long, env = "PROJECTY_UI_PORT", default_value_t = 7861)]
    ui_port: u16,
    /// 让正在运行的 projecty 退出（不启动新实例）。
    ///
    /// Linux / Windows 上没有菜单栏图标，界面里那个「退出自动执行」按钮背后就是这条路。
    #[arg(long)]
    quit: bool,
}

/// 用户主目录（配置、游标状态、临时下载、**各客户端的配置文件**都挂在它下面）。
///
/// ⚠️ **Windows 上 `HOME` 经常是空的**（PowerShell / cmd 都不设它），而 Node 的
/// `os.homedir()` 在那边取的是 `USERPROFILE` —— 各客户端的配置路径要跟它对齐。
/// 另外 Git Bash 虽然会设 `HOME`，但值是 MSYS 风格（`/c/Users/x`），Windows 上
/// `Path::is_absolute()` 判它**不是**绝对路径 ⇒ 所以 Windows 优先 `USERPROFILE`。
///
/// 顺序：Windows = `USERPROFILE` → `HOME`；其它平台 = `HOME` → `USERPROFILE`；
/// 都没有再退 `HOMEDRIVE` + `HOMEPATH`；最后才 `.`（取不到就宁可让调用方拒绝写入）。
pub fn home_dir() -> PathBuf {
    home_from(|k| std::env::var_os(k))
}

/// 上面那套顺序的纯逻辑版本（方便单测，不碰真环境变量）。
fn home_from(get: impl Fn(&str) -> Option<std::ffi::OsString>) -> PathBuf {
    let keys: [&str; 2] = if cfg!(target_os = "windows") {
        ["USERPROFILE", "HOME"]
    } else {
        ["HOME", "USERPROFILE"]
    };
    for k in keys {
        if let Some(v) = get(k).filter(|v| !v.is_empty()) {
            return PathBuf::from(v);
        }
    }
    match (get("HOMEDRIVE"), get("HOMEPATH")) {
        (Some(d), Some(h)) if !d.is_empty() && !h.is_empty() => PathBuf::from(d).join(h),
        _ => PathBuf::from("."),
    }
}

/// agentd 的**状态目录**：`~/.projecty/agentd`（历史 / 待办都在它下面）。
///
/// ⚠️ 只收口这一层 —— `home_dir()` 还被「找各客户端配置文件」用着，别一起换掉。
/// ⚠️⚠️ **测试下会被换到临时目录**（见下面 `TEST_PROJECTY_DIR`）：`cargo test` 里
///     `finish_run` / `record_run` 会**真的落盘**，不换的话每跑一次测试都往用户真实的
///     `~/.projecty/agentd/history/` 里灌一批 `{"id":"a",…}`。
///     2026-10-14 实测：用户盘上的 `c1.jsonl` 已经被灌满 6.7 KB 这种测试数据。
pub fn projecty_dir() -> PathBuf {
    #[cfg(test)]
    {
        return TEST_PROJECTY_DIR
            .get_or_init(test_projecty_dir_init)
            .clone();
    }
    #[cfg(not(test))]
    {
        home_dir().join(".projecty").join("projecty")
    }
}

/// 测试专用：进程内**唯一**的状态目录覆盖。
///
/// ⚠️ 用 `OnceLock` 而不是环境变量 —— `std::env::set_var` 在多线程测试里是 UB，
///    而 `OnceLock::get_or_init` 天生线程安全（谁先到谁建，其余拿到同一个值）。
/// ⚠️ **懒建**：第一次访问 `projecty_dir()` 时才建 ⇒「读历史」和「写历史」都跑在它后面，
///    不存在「先写进真实目录」的窗口。
#[cfg(test)]
static TEST_PROJECTY_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

#[cfg(test)]
fn test_projecty_dir_init() -> PathBuf {
    // 带 pid：同一台机器上并发跑两次 `cargo test` 不会互相踩。
    let d = std::env::temp_dir().join(format!("projecty-test-bucket-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&d);
    d
}

/// 日志文件：`~/.projecty/projecty.log`（和 `projecty.toml` 同目录）。
///
/// ⚠️ `pub(crate)`：设置界面的「查看客户端日志」要读它（`ui::get_logs`）——
/// 路径**只有这一处**，别在界面层再拼一遍。
pub(crate) fn log_file_path() -> PathBuf {
    crate::home_dir().join(".projecty").join("projecty.log")
}

/// 超过这个大小就轮换一次（只留上一份）。
const MAX_LOG_BYTES: u64 = 1024 * 1024;

/// 「重新读一次配置」的信号口。
///
/// ⚠️⚠️ **配置只在两个时候扫**：进程启动，和**客户端回到前台**（窗口重新聚焦 /
///     托盘里点开界面 / 界面页面被打开）。另加一条：界面里点了保存，改的就是它自己。
///
/// 以前是每 2 秒轮一次 mtime。那有两个毛病：
///  1. **会在毫不知情的情况下冲掉在跑的执行** —— 重载会把内存里没落盘的
///     「运行中」记录抹掉（现在 status.rs 已经改成并回来了，但轮询本身没必要）；
///  2. 手改完文件要等最多 2 秒，还白刷一堆无谓的重连。
///
/// 所以收口成这一个 channel：**谁都能发，只有 `supervise` 一个消费者**。
/// `--no-ui` 的后台服务没有「前台」可回 ⇒ 它只在启动时读一次 —— 想改配置就
/// 重启服务（systemd / launchd 的标准模型）。
static RELOAD_TX: OnceLock<tokio::sync::watch::Sender<()>> = OnceLock::new();

/// 发一个「重新读配置」的信号。没人在听（运行时还没起来）就静默丢掉 ——
/// 启动那一次读取是 `supervise` 自己做的，不依赖这个信号。
pub(crate) fn signal_config_reload() {
    if let Some(tx) = RELOAD_TX.get() {
        // 收端全掉了只会发生在进程正在退的时候 —— 那时也不需要读了。
        let _ = tx.send(());
    }
}

/// 给用户看的一句话：**终端和日志文件都写一份**。
///
/// Windows 的 release 构建是 GUI 子系统（不弹黑框），那种构建里没有终端可写 ——
/// 至少得落进 `agentd.log`，否则「双击了没反应」无从查起。
fn say(msg: &str) {
    println!("{msg}");
    tracing::info!("{msg}");
}

/// 日志同时写**终端**和**文件**。
///
/// 为什么要文件：双击启动（macOS 的 `.app` / Linux 的 `.desktop` / Windows 的开始菜单）
/// **没有终端**，stdout 直接丢掉。
/// 为什么要终端：从终端跑（`--check` / `--no-ui`）时，把日志藏进文件会让人多一步 `tail`。
struct LogWriter {
    inner: std::sync::Arc<std::sync::Mutex<LogFile>>,
}

impl LogWriter {
    fn new(path: PathBuf) -> Self {
        Self {
            inner: std::sync::Arc::new(std::sync::Mutex::new(LogFile::new(path, MAX_LOG_BYTES))),
        }
    }
}

/// 日志文件句柄 + 已写字节记账。
///
/// 为什么要在写的时候轮转、而不是只在启动时查一次：常驻服务一跑好几天，
/// 两次重启之间日志会无限长 —— 这里写一笔记一笔，超了就当场把当前文件挪成
/// `.log.1`（只留一份上一份）重开。
struct LogFile {
    f: Option<std::fs::File>,
    path: PathBuf,
    written: u64,
    max: u64,
}

impl LogFile {
    fn new(path: PathBuf, max: u64) -> Self {
        // ⚠️ 先建目录：全新安装时 `~/.projecty/` 可能还不存在，不建的话 `open` 直接失败，
        //    日志就静默只剩终端了（双击形态下等于**一个字都没有**）。
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // 启动兜底：上次退出前刚好写超了、或者更老的版本留下的超大文件，先挪走再开。
        if std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) > max {
            let _ = std::fs::rename(&path, path.with_extension("log.1"));
        }
        let f = Self::open(&path);
        if f.is_none() {
            // 打不开就只写终端 —— 日志不该让运行器起不来。
            eprintln!("⚠️ 日志文件打不开（{}），只写终端。", path.display());
        }
        // 没轮转过的话接着旧文件的长度记账，超了会在下一次写之前触发轮换。
        let written = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        Self {
            f,
            path,
            written,
            max,
        }
    }

    fn open(path: &std::path::Path) -> Option<std::fs::File> {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .ok()
    }

    /// 把当前文件挪成 `.log.1` 再重开。**先关句柄再改名**（Windows 上文件开着改不了名）；
    /// 重开失败就静默停写文件（`f = None`），与「日志绝不影响运行器」一致。
    fn rotate(&mut self) {
        drop(self.f.take());
        let _ = std::fs::rename(&self.path, self.path.with_extension("log.1"));
        self.f = Self::open(&self.path);
        self.written = 0;
    }
}

impl Write for LogFile {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.written.saturating_add(buf.len() as u64) > self.max {
            self.rotate();
        }
        match self.f.as_mut() {
            Some(f) => {
                let n = f.write(buf)?;
                self.written = self.written.saturating_add(n as u64);
                Ok(n)
            }
            // 文件开不了：假装写了（终端那份照常走），调用方不该感知。
            None => Ok(buf.len()),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        if let Some(f) = self.f.as_mut() {
            let _ = f.flush();
        }
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogWriter {
    type Writer = TeeWriter;
    fn make_writer(&'a self) -> Self::Writer {
        TeeWriter {
            log: self.inner.clone(),
            stdout: std::io::stdout(),
        }
    }
}

struct TeeWriter {
    log: std::sync::Arc<std::sync::Mutex<LogFile>>,
    stdout: std::io::Stdout,
}

impl Write for TeeWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Ok(mut log) = self.log.lock() {
            let _ = log.write_all(buf); // 文件写失败不影响终端
        }
        self.stdout.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        if let Ok(mut log) = self.log.lock() {
            let _ = log.flush();
        }
        self.stdout.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn home_dir_falls_back_when_home_is_missing() {
        // 什么都没设 ⇒ 老兜底（"." ⇒ 调用方会因「不是绝对路径」拒绝写入）
        assert_eq!(home_from(|_| None), PathBuf::from("."));
        // ⚠️ 空串等于没设 —— 原来 `var_os("HOME")` 拿到空串会返回空路径，
        //    等于悄悄把所有客户端路径都变成相对路径
        assert_eq!(home_from(|_| Some(OsString::new())), PathBuf::from("."));
        // 只有 HOME
        assert_eq!(
            home_from(|k| (k == "HOME").then(|| OsString::from("/home/x"))),
            PathBuf::from("/home/x")
        );
        // 只有 USERPROFILE —— Windows 的常态（HOME 根本没设）
        assert_eq!(
            home_from(|k| (k == "USERPROFILE").then(|| OsString::from("C:/Users/x"))),
            PathBuf::from("C:/Users/x")
        );
        // 两个都没有 ⇒ HOMEDRIVE + HOMEPATH
        let drive = |k: &str| match k {
            "HOMEDRIVE" => Some(OsString::from("C:")),
            "HOMEPATH" => Some(OsString::from("/Users/x")),
            _ => None,
        };
        assert_eq!(home_from(drive), PathBuf::from("C:").join("/Users/x"));
    }

    /// 造一个带唯一名字的临时日志路径（测试之间不互踩）。
    fn tmp_log_path(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("projecty-logtest-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.join("test.log")
    }

    #[test]
    fn log_file_rotates_while_running() {
        let path = tmp_log_path("rotate");
        let mut log = LogFile::new(path.clone(), 100);
        // 两笔各 60：第二笔写之前 60+60 > 100 ⇒ 当场轮转（不是等下次启动）。
        log.write_all(&[b'a'; 60]).unwrap();
        log.write_all(&[b'b'; 60]).unwrap();
        drop(log);
        // 旧内容挪进 .log.1（只留一份上一份），新文件里只有第二笔。
        assert_eq!(
            std::fs::read(path.with_extension("log.1")).unwrap(),
            vec![b'a'; 60]
        );
        assert_eq!(std::fs::read(&path).unwrap(), vec![b'b'; 60]);
    }

    #[test]
    fn log_file_boot_rotation_and_byte_bookkeeping() {
        // 预置 120B 已超阈值 ⇒ new 当场轮转走（启动兜底还在）。
        let path = tmp_log_path("boot");
        std::fs::write(&path, vec![b'x'; 120]).unwrap();
        drop(LogFile::new(path.clone(), 100));
        assert_eq!(
            std::fs::read(path.with_extension("log.1")).unwrap().len(),
            120
        );
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);

        // 预置 60B 没超 ⇒ 接着旧长度记账；再写 50（60+50>100）触发运行时轮转。
        let path = tmp_log_path("continue");
        std::fs::write(&path, vec![b'x'; 60]).unwrap();
        let mut log = LogFile::new(path.clone(), 100);
        log.write_all(&[b'y'; 50]).unwrap();
        drop(log);
        assert_eq!(
            std::fs::read(path.with_extension("log.1")).unwrap().len(),
            60
        );
        assert_eq!(std::fs::read(&path).unwrap(), vec![b'y'; 50]);
    }
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_writer(LogWriter::new(log_file_path()))
        .init();

    // 自更新状态机必须是 main 里最先做的事：
    // 「上次换入的版本起不来」的判定与回滚，晚于任何一步都可能永远轮不到 ——
    // 比如 UI 初始化就 panic 的版本，得在它 panic 之前把自己换回去。
    // 正常情况下这里最多写一条日志；换入 / 回滚时它可能 exec 走、不返回。
    updater::apply_staged();

    let cli = Cli::parse();
    let config_path = cli.config.unwrap_or_else(config::default_config_path);

    // `--quit`：不启动任何东西，只请端口上那个 agentd 退出。
    // ⚠️ 必须排在下面「单实例探测」**之前** —— 那个分支会 `return Ok(())` 把这条路挡死；
    //    也排在读配置之前，这样配置坏了照样能收工。
    if cli.quit {
        return match ui::ask_running_to_quit(cli.ui_port) {
            Ok(()) => {
                say("✅ 已通知正在运行的Projecty Agent退出。");
                Ok(())
            }
            Err(e) => {
                eprintln!("✗ {e}");
                tracing::warn!("{e}");
                std::process::exit(1);
            }
        };
    }

    // `--check`：只体检、不起任何东西 —— 所以排在读配置之前。
    // ⚠️⚠️ 这里**必须**走 `Config::check_or_default`（= `read` + `validate_connections`）。
    //    以前它复用下面那句 `load_or_default` —— 那个只 `read`、**不** `validate`，
    //    于是「配置里写个不存在的工作目录」照样打印「✅ 配置合法」，等真启动才炸。
    //    `check_or_default` 与界面里的「配置体检」是同一份，两边说法不会漂。
    if cli.check {
        let cfg = match config::Config::check_or_default(&config_path) {
            Ok(cfg) => cfg,
            Err(err) => {
                eprintln!("✗ {err:#}");
                tracing::warn!(error = %format!("{err:#}"), "配置体检未通过");
                std::process::exit(1);
            }
        };
        if cfg.connection.is_empty() {
            say(&format!(
                "配置为空（{}），以「本机」工作台运行",
                config_path.display()
            ));
            return Ok(());
        }
        for c in &cfg.connection {
            tracing::info!(name = %c.name, on_start = ?c.on_start, "connection 校验通过");
        }
        say(&format!(
            "✅ 配置合法：{} 个 connection",
            cfg.connection.len()
        ));
        // 工作目录被删 / 移走是外部状态变化，不是配置错误：只提示、不判失败
        // （2026-11-23 用户「删一个目录所有配置都坏了，太脆弱」）。
        for p in cfg.workdir_problems() {
            say(&format!(
                "⚠ connection「{}」的工作目录不可用（{}），去界面重选",
                p.connection, p.reason
            ));
        }
        return Ok(());
    }

    // 内置的 Office 能力：第一次启动把编进二进制的 OfficeCLI 解压出来，之后是 no-op。
    // 位置在 `--quit` / `--check` 之后 —— 那两条路一个字节都不该往磁盘写。
    // 放这么早是因为 `assistant::effective_mcp_servers` 建 Agent 时就要看它在不在；
    // 34MB 一次性写盘（几十毫秒），换掉「让用户点安装」这一步。
    if let Some(p) = office::ensure_installed() {
        tracing::debug!(path = %p, "OfficeCLI 已就位");
    }

    // 没连Projecty时，本地会话 / 终端 / 文件都落在「本机」工作目录里 —— 启动就建好，
    // 别让用户先挑目录才能用。建不出来只告警：聊天照常，文件类工具会各自报错。
    let local_dir = config::local_workspace();
    if let Err(e) = std::fs::create_dir_all(&local_dir) {
        tracing::warn!(dir = %local_dir.display(), error = %e, "建本机工作目录失败");
    }

    // ⚠️ 用 load_or_default 而不是 load：全新安装时配置文件还不存在，
    //    这时候更要能起来 —— 用户得先进界面把配置建出来。
    // ⚠️ 这里**故意只读不校验**（上面 `--check` 那次才校验）：配置里少个字段不该拦住
    //    界面 —— 用户得进得去才能改。但文件**读不出来**（语法坏 / 没权限）要当场报，
    //    别装模作样起一个空壳界面。真正的 `validate` 在 `core()` 里那次 `Config::load`。
    let boot_cfg = config::Config::load_or_default(&config_path)?;

    // ── 代理策略必须在**任何 HTTP client 被造出来之前**定下来 ────────────
    // 位置刚好：`--quit` / `--check` 两条路在上面就 return 了、都不造 client；
    // 下面的 `existing_instance` 用的是裸 `TcpStream`；而 tokio 运行时要到
    // `core()` 才起 ⇒ 此刻进程仍是单线程，改环境变量是安全的（见 `net` 模块头）。
    net::install_no_proxy(boot_cfg.use_system_proxy);

    // 先问问端口上是不是已经有一个 agentd —— 「双击第二次」不该起第二个实例。
    // 两个实例各拉一遍事件，会让**同一条任务被两个 agent 同时改**。
    // ⚠️ **三个平台都要做**：Linux / Windows 双击两次一样会起两个（端口被占会静默退到随机端口）。
    if !cli.no_ui {
        match ui::existing_instance(cli.ui_port) {
            Some(ui::Existing::Activated) => {
                tracing::info!(
                    port = cli.ui_port,
                    "已经有一个Projecty Agent在跑，已请它显示配置界面，本进程退出"
                );
                return Ok(());
            }
            Some(ui::Existing::Outdated) => {
                // 旧版没有 `/api/activate`，叫不动它。但**仍然不能起第二个** ——
                // 两个实例各拉一遍事件，同一条任务会被跑两遍。退回浏览器给个界面。
                tracing::warn!(
                    port = cli.ui_port,
                    "端口上已经有一个**旧版**Projecty Agent在跑（认不出 /api/activate）。\
                     先退出它再启动，否则两个实例会各拉一遍事件、同一条任务被跑两遍"
                );
                ui::open_browser(&format!("http://127.0.0.1:{}/app?v=2", cli.ui_port));
                return Ok(());
            }
            None => {}
        }
    }

    // 上次横死（kill -9 / 断电）可能留下一堆孤儿子进程（每个几百 MB）。
    // 位置刚好：上面单实例探测已过 ⇒ 不会误杀另一个**正在运行的** agentd 的孩子；
    // 下面还没拉起任何新子进程 ⇒ 不会把这一世代的进程当孤儿收掉。
    reaper::sweep_on_boot();

    // ── 自更新：boot-ok 看门狗 ──────────────────────────────────
    // UI 起来 60s 后记 boot_ok；没记上的版本，下次启动会被 updater 判为「起不来」
    // 并回滚到 previous。放到这里（过了 --quit / --check / 单实例探测的早退分支）
    // 才说明本进程真的会长期跑，写出来的 boot_ok 才作数。
    // 位置在 reaper 之后：确定这个世代要活下去了才该记账。
    std::thread::Builder::new()
        .name("updater-boot-ok".into())
        .spawn(|| {
            std::thread::sleep(updater::BOOT_OK_DELAY);
            updater::mark_boot_ok();
        })
        .ok();

    // 调试产物堆在临时目录里不走的代价不是占盘，是**骗到下一轮**：模型自测前 `ls` 一眼，
    // 看到几周前那个目录就去读里面的旧脚本，当成当前现场。到期就清（见 `scratch` 模块头）。
    // 放后台线程：全新一次可能要 stat 上万条（`cargo test` 自己漏的），别为这个推迟窗口。
    std::thread::Builder::new()
        .name("scratch-sweep".into())
        .spawn(scratch::sweep_on_boot)
        .ok();

    // macOS：后台先把目录选择框 helper 编出来（首次约几秒）—— 不挡启动，
    // 用户点「选择文件夹」时它已经好了；编不出来就算了，到时候退回 osascript。
    #[cfg(target_os = "macos")]
    std::thread::Builder::new()
        .name("dirpicker-helper".into())
        .spawn(picker::prewarm)
        .ok();

    // 状态名单从第一刻就是完整的：真连接（配置里那些）+ 「本机」。
    // ⚠️ 不能只种「本机」再等 supervise 后台补 —— 未授权时 supervise 曾整段不跑（11-21
    //    那个 bug），或者用户赶在 load_config 之前发消息，inner 就还是空的，按连接名
    //    登记 run 会静默丢。这里直接用已经读到的 boot_cfg 把名单铺好，后台 load_config
    //    再 reset 一次是幂等的（同名保留、活 run 空壳保留），不冲突。
    let boot_names: Vec<String> = boot_cfg
        .runtime_connections()
        .into_iter()
        .map(|c| c.name)
        .collect();
    let status = Arc::new(status::Status::new(&boot_names));

    // 界面端口在**主线程**先定下来：被占用时 `bind` 会退到系统随机端口，
    // 窗口得知道最终是哪个地址。
    let listener = if cli.no_ui {
        None
    } else {
        match ui::bind(cli.ui_port) {
            Ok(l) => Some(l),
            Err(e) => {
                tracing::error!(error = %e, "配置界面起不来，只跑事件循环");
                None
            }
        }
    };
    let url = listener
        .as_ref()
        .and_then(|l| l.local_addr().ok())
        // 桌面窗口打开新版 SPA(在 `/`)。`?v=` 是给 WKWebView 的 HTTP 缓存看的:
        // 早期 `/` 被缓存过旧页面,换个 query 就绕开(2026-10-19 踩到)。
        .map(|a| format!("http://{a}/?v=3"));

    // ── 接活那条线放后台线程 ────────────────────────────────────────
    // 它跟「界面由谁显示」无关：窗口 / 浏览器 / `--no-ui` 走的都是同一条。
    // macOS 那边主线程必须留给 AppKit，所以它只能待在后台。
    let core_path = config_path.clone();
    let core_status = status.clone();
    std::thread::Builder::new()
        .name("projecty-core".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("建 tokio 运行时失败");
            rt.block_on(core(core_path, core_status, listener));
        })?;

    // ── 主线程：显示配置界面 ────────────────────────────────────────
    if let Some(url) = url {
        tracing::info!(url = %url, "配置界面已启动（只监听本机）");
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            if let Err(e) = gui::run(url.clone()) {
                // 窗口 / 托盘起不来不该让运行器死掉 —— 退回浏览器，至少界面还能用。
                // Windows 上最常见的原因是**没装 WebView2 运行时**（Win11 自带，老 Win10 要装）。
                tracing::error!(error = %format!("{e:#}"), "窗口起不来，改用浏览器打开");
                ui::open_browser(&url);
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        ui::open_browser(&url);
    } else {
        tracing::info!("没有配置界面（--no-ui 或端口绑不上），只跑事件循环");
    }

    // 界面走的是「占住主线程、不返回」那条路；能走到这儿说明没有界面可显示，
    // 那就把主线程停住 —— 真正干活的是后台那条事件循环。
    // 退出走信号（见 `core` 里的 `ctrl_c`）或窗口 / 托盘那条路。
    loop {
        std::thread::park();
    }
}

/// 真正的活：起界面服务 + 盯着配置文件重启连接。**不返回**（要么一直跑，要么退出进程）。
async fn core(
    config_path: PathBuf,
    status: Arc<status::Status>,
    listener: Option<std::net::TcpListener>,
) {
    // 飞书长连接的实时状态：一份给界面（/api/im/status），一份给 supervise 里挂的 bot 任务。
    let im_state = Arc::new(im::ImState::default());
    // 执行记录落盘在 history/im-runs.jsonl，启动时回填，重启不丢。
    im_state.load_runs_from_disk();

    if let Some(listener) = listener {
        let ingest_token = Arc::new(random_token());
        // mcp-adapter 的本机上报口：地址取实际监听的那个（端口被占时会退到随机端口）。
        if let Ok(addr) = listener.local_addr() {
            let url = format!("http://{addr}/api/mcp/events");
            status.set_ingest(url.clone(), ingest_token.as_ref().clone());
            // 再落一份盘上的入口：外部 CLI（Cursor 等）会给 MCP 子进程清掉我们注入的
            // env，适配器读不到环境变量时按这个文件回连。
            // 默认连接名写进入口文件：外部 MCP 客户端拿不到 env，靠它把门阀卡归到
            // 这条连接最近一轮，输入框上方才显示（docs/38）。
            let default_conn = config::Config::check_or_default(&config_path)
                .ok()
                .and_then(|c| c.connection.first().map(|x| x.name.clone()));
            if let Err(e) =
                config::write_ingest_file(&url, ingest_token.as_ref(), default_conn.as_deref())
            {
                tracing::warn!(error = %format!("{e:#}"), "写本机上报入口失败，外部 CLI 的动态可能收不到");
            }
        }
        let state = ui::UiState {
            config_path: config_path.clone(),
            token: Arc::new(random_token()),
            status: status.clone(),
            im: im_state.clone(),
            ingest_token,
        };
        tokio::spawn(async move {
            if let Err(e) = ui::serve(listener, state).await {
                tracing::error!(error = %e, "配置界面退出");
            }
        });
    }

    // 「重新读配置」的信号口。⚠️ 必须在 `ui::serve` 起来**之前**注册：
    // 保存配置发的信号早于这里的注册就没人接了（那次保存要等下次前台才生效）。
    let (reload_tx, reload_rx) = tokio::sync::watch::channel(());
    let _ = RELOAD_TX.set(reload_tx);

    // ── 自更新：官方更新通道定期检查 ────────────────────────────
    // 启动 30s 首查，之后每 30 分钟。每轮重读配置 —— 客户改 channel /
    // manifest_url 下一轮就生效，不用重启。连不上官方发布源只记 debug：
    // 内网机器走不到这条路是常态，回落靠设置页的服务器通道。
    tokio::spawn(updater::vendor_check_loop(config_path.clone()));

    // 进行中的轮次：token 增量攒着，每秒落一次渲染后的时间线。
    // 没有这个后台拍子，用户卡在授权卡上直接退应用时，刚才说的话只活在内存里。
    {
        let s = status.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_millis(800));
            loop {
                tick.tick().await;
                s.flush_dirty_lines();
            }
        });
    }

    tokio::select! {
        // `supervise` 无条件跑：连接名单登记 / 额度 / 提示音 / 历史并回来都在里面，
        // 是界面和本地会话正常工作的前提。
        _ = supervise(config_path, status.clone(), im_state, reload_rx) => {}
        // 从终端跑的时候用 Ctrl-C 收工（`--no-ui`，或窗口起不来走了浏览器那条路）。
        _ = tokio::signal::ctrl_c() => tracing::info!("收到中断信号，退出"),
    }
    // 正常退出（信号 / supervise 返回）把还挂着的终端收掉 —— 别让 opencode 子进程变孤儿。
    // 强杀（kill -9）走不到这，那批孤儿由下次启动的僵尸回收 + 重新拉起兜底。
    status.pty.remove_all();
    // 游标是「每收到一条事件就落盘」（`runner::write_cursor`），直接退不会丢进度。
    std::process::exit(0);
}

/// 起连接，然后**睡到有信号为止**（`signal_config_reload`）。
///
/// ⚠️⚠️ **故意不轮询配置文件的 mtime**：2026-10-13 实测到，每 2 秒一次的轮询会在
///     用户毫无感知的情况下把在跑的执行状态冲掉（`/api/runs` 404
///     「这次执行已经不在列表里了」）。现在只在**启动**和**客户端回前台 / 保存配置**
///     时读一次，没人打扰就一个字节的 CPU 都不花。
async fn supervise(
    config_path: PathBuf,
    status: Arc<status::Status>,
    im_state: Arc<im::ImState>,
    mut reload: tokio::sync::watch::Receiver<()>,
) {
    // 哨兵：第一次进入一定不等于任何真实 mtime ⇒ 启动必然读一次
    // （用 None 当哨兵不行 —— 配置文件不存在时 mtime 也是 None，会被误判成「没变」）。
    let mut last_mtime = Some(std::time::UNIX_EPOCH);
    let mut handles: Vec<tokio::task::JoinHandle<()>> = Vec::new();

    load_config(
        &config_path,
        &status,
        &im_state,
        &mut handles,
        &mut last_mtime,
    );

    // 定时任务：**进程内一条**，不跟连接绑 —— 连接停用（`enabled=false`）只代表
    // 「不自动接事件」，不代表定时任务也停。它每次触发自己读配置取当下的连接，
    // 所以不放进 `handles`（那批会随配置重载被 abort 重起）。
    tokio::spawn(schedules::run_ticker(
        status.clone(),
        config_path.clone(),
        im_state.clone(),
    ));

    // 之后全靠信号。`changed()` 在通道断开时返回 Err（进程正在退）⇒ 循环自然结束。
    while reload.changed().await.is_ok() {
        load_config(
            &config_path,
            &status,
            &im_state,
            &mut handles,
            &mut last_mtime,
        );
    }
}

/// 读一次配置，按它重启所有连接。**mtime 没变就什么都不做** —— 回前台时文件没被动过，
/// 就不该白刷一轮重连（每轮都要 abort + 重建长轮询）。
///
/// ⚠️ 读不通（手改坏了）就**保持现状**：绝不把正在跑的连接停掉，也绝不碰执行状态
///    （「不冲掉在跑的执行」由 `status::reset` / `load_history_from_disk` 保证）。
fn load_config(
    config_path: &std::path::Path,
    status: &Arc<status::Status>,
    im_state: &Arc<im::ImState>,
    handles: &mut Vec<tokio::task::JoinHandle<()>>,
    last_mtime: &mut Option<std::time::SystemTime>,
) {
    let mtime = std::fs::metadata(config_path)
        .and_then(|m| m.modified())
        .ok();
    if mtime == *last_mtime {
        tracing::debug!("配置文件没变，跳过重载");
        return;
    }
    *last_mtime = mtime;
    match config::Config::load(config_path) {
        Ok(cfg) => {
            for h in handles.drain(..) {
                h.abort();
            }
            // ⚠️ 名单走 `runtime_connections`：真连接 + 「本机」。本机不跑自动执行，
            //    但本地会话的执行 / 逐字输出一样要在这份状态里（否则 `/api/runs` 404、
            //    界面等到这一轮结束才一次性出现 —— 2026-11-05 用户报）。
            let names: Vec<String> = cfg
                .runtime_connections()
                .into_iter()
                .map(|c| c.name)
                .collect();
            // ⚠️ reset 会把「不在新配置里、但还有执行在跑」的连接留成空壳；
            //    load_history 会把内存里没落盘的活执行并回来 —— 两者合起来才保证
            //    「扫配置不会把正在执行的任务清掉」。
            status.reset(&names);
            // 全局并发额度也按新配置换闸（连接级那批在 reset 里已经换了）。
            // ⚠️ 走 `effective_global_limit`：配置里 `0` 是「自动定档」，直接塞给
            //    `set_global_limit` 会被当成零额度 —— 那是永久卡死（2026-11-04）。
            status.set_global_limit(cfg.effective_global_limit());
            // 提示音开关跟着配置走：保存设置会发重载信号，这里同步到播放闸。
            runner::set_notify_sound(cfg.notify_sound);
            // 上次退出时还在跑的轮次：先收尾成 `interrupted`，再灌进内存。
            // 顺序反了的话内存里会先装进一条 running，界面看着像还在转。
            for n in &names {
                match crate::history::recover_running(n) {
                    Ok(0) => {}
                    Ok(k) => tracing::info!(connection = %n, count = k, "已把上次未完成的轮次标为中断"),
                    Err(e) => tracing::warn!(connection = %n, error = %format!("{e:#}"), "未完成轮次对账失败"),
                }
            }
            status.load_history_from_disk();

            // 状态登记完成（名单 / 额度 / 提示音 / 历史），下面启动派活任务。
            let default_api_url = cfg.api_url.clone();
            let assistant = cfg.assistant.clone();
            let mut conn_count = 0usize;
            for conn in cfg.connection.iter().cloned() {
                conn_count += 1;
                // 每个连接**两条独立任务**：
                //   1) 事件长轮询 —— 「该我动手了」（`run_connection`）
                //   2) 活动流轮询 —— 「我动了什么」（`run_activity_poller`，执行视图的产物卡片）
                // ⚠️ 必须分开：事件那条一次长轮询能挂 55 秒，等它回来执行视图早就过时了。
                let api_url = default_api_url.clone();
                let name = conn.name.clone();

                let ev_conn = conn.clone();
                let ev_url = api_url.clone();
                let ev_status = status.clone();
                let ev_name = name.clone();
                let ev_assistant = assistant.clone();
                handles.push(tokio::spawn(async move {
                    if let Err(e) = runner::run_connection(ev_conn, ev_url, ev_status, ev_assistant)
                        .await
                    {
                        tracing::error!(connection = %ev_name, error = %format!("{e:#}"), "connection 退出");
                    }
                }));

                let act_status = status.clone();
                handles.push(tokio::spawn(async move {
                    if let Err(e) = runner::run_activity_poller(conn, api_url, act_status).await {
                        tracing::error!(connection = %name, error = %format!("{e:#}"), "活动流采集退出");
                    }
                }));
            }

            // 飞书群机器人：跟普通连接同等待遇 —— 每条 enabled 的 [[feishu]] 各 spawn 一个
            // bot 进 handles（重载时随上面 drain 一起 abort 重起）；状态按各家
            // `ws::state_key` 分键（三家都走那一个函数，含 trim），
            // 配置里删掉/停用的机器人条目用 retain 清掉（查不到 = 未开启）。
            let mut live_bots = std::collections::HashSet::new();
            for f in cfg.feishu.iter().filter(|f| f.enabled) {
                live_bots.insert(im::feishu::ws::state_key(&f.app_id));
                // bot 干活的身份 = 它绑定的连接（派活时用这把 key 起 agent）。
                // 配置校验保证指名的连接存在，这里找不到只可能是校验漏了 —— 记错跳过，不 panic。
                let Some(bot_conn) = cfg
                    .connection
                    .iter()
                    .find(|c| c.name == f.connection.trim())
                else {
                    tracing::error!(bot = %f.app_id, connection = %f.connection, "机器人指名的连接不存在，跳过启动");
                    continue;
                };
                let bot_url = config::resolve_api_url(bot_conn, &cfg.api_url).to_owned();
                // 这条机器人自己选的模型覆盖全局（2026-10-24 用户：机器人也要能选模型）。
                // 配置重载会重跑这段 ⇒ 界面上改完立刻对所有新派活生效。
                let ast = assistant
                    .clone()
                    .with_model_override(f.provider.as_deref(), f.model.as_deref());
                let (fc, cn, url, st, rs) = (
                    f.clone(),
                    bot_conn.clone(),
                    bot_url,
                    im_state.clone(),
                    status.clone(),
                );
                handles.push(tokio::spawn(async move {
                    im::feishu::run_bot(fc, cn, url, ast, st, rs).await;
                }));
            }

            // 企微智能机器人：跟飞书同等待遇。状态分键带 `wecom:` 前缀
            // （见 `wecom::ws::state_key`），retain / 界面过滤全走这一个 key。
            for w in cfg.wecom.iter().filter(|w| w.enabled) {
                live_bots.insert(im::wecom::ws::state_key(&w.bot_id));
                // 同飞书：配置校验保证指名的连接存在，找不到只可能是校验漏了。
                let Some(bot_conn) = cfg
                    .connection
                    .iter()
                    .find(|c| c.name == w.connection.trim())
                else {
                    tracing::error!(bot = %w.bot_id, connection = %w.connection, "企微机器人指名的连接不存在，跳过启动");
                    continue;
                };
                let bot_url = config::resolve_api_url(bot_conn, &cfg.api_url).to_owned();
                // 同飞书：这条机器人自己选的模型覆盖全局。
                let ast = assistant
                    .clone()
                    .with_model_override(w.provider.as_deref(), w.model.as_deref());
                let (wc, cn, url, st, rs) = (
                    w.clone(),
                    bot_conn.clone(),
                    bot_url,
                    im_state.clone(),
                    status.clone(),
                );
                handles.push(tokio::spawn(async move {
                    im::wecom::run_bot(wc, cn, url, ast, st, rs).await;
                }));
            }

            // 钉钉群机器人：Stream Mode 长连接。状态键带 `dingtalk:` 前缀
            // （见 `dingtalk::ws::state_key`），retain / 界面过滤全走这一个 key。
            for d in cfg.dingtalk.iter().filter(|d| d.enabled) {
                live_bots.insert(im::dingtalk::ws::state_key(&d.client_id));
                let Some(bot_conn) = cfg
                    .connection
                    .iter()
                    .find(|c| c.name == d.connection.trim())
                else {
                    tracing::error!(bot = %d.client_id, connection = %d.connection, "钉钉机器人指名的连接不存在，跳过启动");
                    continue;
                };
                let bot_url = config::resolve_api_url(bot_conn, &cfg.api_url).to_owned();
                let ast = assistant
                    .clone()
                    .with_model_override(d.provider.as_deref(), d.model.as_deref());
                let (dc, cn, url, st, rs) = (
                    d.clone(),
                    bot_conn.clone(),
                    bot_url,
                    im_state.clone(),
                    status.clone(),
                );
                handles.push(tokio::spawn(async move {
                    im::dingtalk::run_bot(dc, cn, url, ast, st, rs).await;
                }));
            }
            im_state.retain(&live_bots);

            tracing::info!(
                connections = conn_count,
                tasks = handles.len(),
                "已按配置启动连接"
            );
        }
        Err(e) => {
            // 配置读不了（比如手改坏了）就保持现状，别把正在跑的连接停掉。
            tracing::error!(error = %format!("{e:#}"), "配置读不了，保持现有连接");
        }
    }
}

/// 本地界面的防跨站凭据。不引 rand：两个 uuid v7 拼起来已经有 148 位随机。
fn random_token() -> String {
    format!(
        "{}{}",
        uuid::Uuid::now_v7().simple(),
        uuid::Uuid::now_v7().simple()
    )
}
