//! 系统原生选择框 —— 「新建会话」挑工作目录、技能中心挑 zip 技能包用。
//!
//! ## ⚠️⚠️ 为什么这件事只能由 agentd（这个 Rust 进程）来做
//!
//! 浏览器里看起来「选目录」是有原生框的（`<input type="file" webkitdirectory>`），
//! 但 **JS 拿不到绝对路径**：选完目录给到的是 `File` 对象数组，每个只有 `name` 和
//! `webkitRelativePath`（形如 `my-repo/src/a.rs`）—— 绝对路径被浏览器的安全策略剥掉了，
//! 因为一个绝对路径会泄露用户名 + 整棵目录树。`file.path` 是 Electron 的非标准扩展，
//! 浏览器 / WKWebView 里是 `undefined`。
//!
//! 而我们的界面跑在 wry / WKWebView 里，`runOpenPanelWith` 也没暴露给 Rust
//! ⇒ **想让用户看到一个系统原生的目录框，只有 agentd 自己调平台命令这一条路。**
//!
//! ## 为什么挑 zip 也走这里
//!
//! 界面上的 `<input type="file">` 在 WKWebView 里弹出的是同一个系统服务面板，
//! 语言同样只认**宿主进程在磁盘上的 .app** —— Projecty的开发版是裸二进制 ⇒ 面板全英文。
//! 所以技能包也走 helper（`--file` 模式，只让选 .zip），不再靠 HTML 文件框。
//!
//! ## 三个平台：两条起子进程、一条不调子进程
//!
//! - macOS   优先**内嵌 helper**（`picker_helper.m`，首次用时用系统 clang 编成最小 .app
//!   缓存到 `~/.projecty/bin/`）：面板由系统服务进程绘制，语言只认磁盘上的真 bundle，
//!   osascript 是裸二进制 ⇒ `choose folder` 弹出来一半是英文；helper 的 .app 带
//!   `CFBundleLocalizations` 中文声明，面板就跟系统语言走了。
//!   编不出来（没装 Xcode CLT）退 osascript（面板英文但能用）。
//! - Linux   `zenity`，没有就退 `kdialog`
//! - Windows **进程内**调 `IFileOpenDialog`（资源管理器同款那个框）—— 见 [`win`]，
//!   这里不 fork PowerShell。
//!
//! ## 三条出路都要有交代
//!
//! - 选好了 ⇒ [`Picked::Path`]
//! - **用户点了取消** ⇒ [`Picked::Cancelled`]：**不是错误**，界面安静收场，不要弹红框
//! - **这个平台调不起来**（Linux 没装 zenity/kdialog、Windows 的 COM 起不来）⇒
//!   [`Picked::Unavailable`] 带上原因，界面**退回手输框**并把原因显示出来
//!
//! ⚠️ 起子进程那两条路的 argv 构造都是**纯函数**（`macos_argv` / `linux_argv` 及各自的 zip
//!    版），在**任意平台**上都能单测到 —— 「弹框」本身在测试里跑不了（会挂住等人点），
//!    所以能钉住的只有命令构造 + 错误路径。
//!
//! ⚠️ fork 子进程的那两条路只用 `std::process`；Windows 那份 COM 依赖挂在
//!    `[target.'cfg(target_os = "windows")'.dependencies]` 上 —— `scripts/release.sh` 要在
//!    一台 Mac 上交叉编出 4 个平台，**平台特有的依赖必须按平台限定**，不然 Linux 那份编挂。

use std::path::PathBuf;
// 下面这些只服务「fork 一个系统命令去弹框」那两条路（macOS / Linux）；
// Windows 在进程内调 COM，既不起进程也不等超时。
#[cfg(not(target_os = "windows"))]
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_os = "windows"))]
use std::time::{Duration, Instant};

/// 界面文案：目录框的标题（macOS/Linux 的命令行参数、Windows 的 `SetTitle` 都用这一句）。
pub(crate) const DIR_TITLE: &str = "选择这个会话的工作目录";
/// 界面文案：技能包文件框的标题 + 过滤器（`显示名` / `模式` 一对）。
pub(crate) const ZIP_TITLE: &str = "选择一个技能包（.zip）";
pub(crate) const ZIP_FILTER: (&str, &str) = ("技能包 (*.zip)", "*.zip");
/// 界面文案：输入框「＋」添附件时，多选文件框的标题。
pub(crate) const FILES_TITLE: &str = "选择要添加的文件";

/// fork 出子进程的那两条路（macOS/Linux）：框开着最长等多久，超时把它杀掉，免得请求永远挂着。
/// 5 分钟：够用户翻到任意深的目录，又不至于把界面卡死。
/// ⚠️ Windows 不走这条 —— 进程内的框是模态的，没有「杀掉一个隐形子进程」这件事可做（见 [`win`]）。
#[cfg(not(target_os = "windows"))]
const PICK_TIMEOUT: Duration = Duration::from_secs(300);

/// 同一时刻只许有一个系统框开着 —— 不然连点几下会叠出好几个系统框。
static PICKING: AtomicBool = AtomicBool::new(false);

/// 「只有一个框开着」这把门：拿到就占住，**离开作用域自动放开**（框里出错、被 panic 打断
/// 都不许把门永久占死）。fork 子进程和 Windows 进程内那条路共用这一把。
struct Gate;

impl Drop for Gate {
    fn drop(&mut self) {
        PICKING.store(false, Ordering::SeqCst);
    }
}

/// 占门；已经被占 ⇒ 返回那句「先把它处理掉」（调用方原样交给界面，不叠第二个框）。
fn gate(busy: &str) -> Result<Gate, String> {
    if PICKING.swap(true, Ordering::SeqCst) {
        return Err(busy.to_owned());
    }
    Ok(Gate)
}

/// 选目录的结果。
#[derive(Debug, Clone, PartialEq)]
pub enum Picked {
    /// 选好了（绝对路径）。
    Path(String),
    /// 用户点了取消 —— 不是错误。
    Cancelled,
    /// 这个平台上调不起来，附原因（界面据此退回手输框）。
    Unavailable(String),
}

impl Picked {
    /// 给界面的 JSON。
    ///
    /// - 选好 ⇒ `{"path": "/x/y"}`
    /// - 取消 ⇒ `{"cancelled": true}`
    /// - 调不起来 ⇒ `{"reason": "…"}`
    ///
    /// ⚠️ 三者都走 **200**（见 `ui::pick_dir`）—— 取消不是错误，回 4xx 只会让前端
    ///    把「用户自己点了取消」也弹成红框。
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            Picked::Path(p) => serde_json::json!({ "path": p }),
            Picked::Cancelled => serde_json::json!({ "cancelled": true }),
            Picked::Unavailable(why) => serde_json::json!({ "reason": why }),
        }
    }
}

/// 选文件（zip 技能包）的结果。三个出路与 [`Picked`] 一一对应。
#[derive(Debug, Clone, PartialEq)]
pub enum PickedFile {
    /// 选好了（绝对路径）。
    Path(String),
    /// 用户点了取消 —— 不是错误。
    Cancelled,
    /// 这个平台上调不起来，附原因（界面据此退回浏览器文件框）。
    Unavailable(String),
}

impl PickedFile {
    /// 给界面的 JSON：选好 ⇒ `{"path":"/x/y.zip"}`；取消 ⇒ `{"cancelled":true}`；
    /// 调不起来 ⇒ `{"reason":"…"}`。三者都走 **200**（理由同 [`Picked::to_json`]）。
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            PickedFile::Path(p) => serde_json::json!({ "path": p }),
            PickedFile::Cancelled => serde_json::json!({ "cancelled": true }),
            PickedFile::Unavailable(why) => serde_json::json!({ "reason": why }),
        }
    }
}

/// 选文件（输入框「＋」添附件）的结果：一次可以选多个，所以是**一组**路径。
#[derive(Debug, Clone, PartialEq)]
pub enum PickedFiles {
    /// 选好了（绝对路径，可能不止一个）。
    Paths(Vec<String>),
    /// 用户点了取消 —— 不是错误。
    Cancelled,
    /// 这个平台上调不起来，附原因（界面据此退回浏览器文件框）。
    Unavailable(String),
}

impl PickedFiles {
    // 没有 `to_json`：多选的结果不是一条 JSON —— 界面要的是「已经复制进 uploads 的
    // `{name,path,size}`」，由 `ui::fs_attach` 复制完自己拼（见那里的三条出路）。
}

/// 弹一个系统原生文件框，一次选多个文件（输入框「＋」添附件）。
///
/// **阻塞**调用 —— 调用方必须放到 `spawn_blocking` 里。
///
/// ⚠️ 为什么不沿用 `<input type="file">`：WKWebView 里那个框是 wry 弹的，Projecty是裸二进制
///    （不是 .app），面板顶不到最前（藏在应用窗口后面）+ 只有英文。跟「选择目录」收口到
///    同一个 helper 之后，两处的位置 / 语言 / 取消语义就一致了。
pub fn pick_files(default: Option<&str>) -> PickedFiles {
    let _gate = match gate("已经有一个系统选择框开着了，先把它处理掉再点") {
        Ok(g) => g,
        Err(why) => return PickedFiles::Unavailable(why),
    };
    // ⚠️ Windows 不在这里弹原生框：WebView2 自己的文件框本来就在最前、也跟系统语言，
    //    没有要修的东西；而 IFileOpenDialog 的多选结果要另外回收 `IObjectArray`，
    //    平白多一份没法在这台机器上验的 COM 代码。界面拿到 `Unavailable` 会回落到
    //    浏览器文件框 —— 那条路在 Windows 上本来就是对的。
    #[cfg(target_os = "windows")]
    {
        let _ = default;
        return PickedFiles::Unavailable(
            "Windows 上用回浏览器文件框（它本来就在最前）".to_owned(),
        );
    }
    #[cfg(not(target_os = "windows"))]
    {
        // macOS：helper 是唯一能「顶到最前 + 中文」的路；没编出来就回落浏览器文件框。
        #[cfg(target_os = "macos")]
        ensure_helper();
        match command_for_files(default) {
            Ok((prog, args)) => run_files(&prog, &args),
            Err(why) => PickedFiles::Unavailable(why),
        }
    }
}

/// 弹一个系统原生目录框，把选中的绝对路径交回来。
///
/// **阻塞**调用（用户不点就一直开着）—— 调用方必须放到 `spawn_blocking` 里。
pub fn pick_dir(default: Option<&str>) -> Picked {
    // 已经有一个框开着 ⇒ 直接说清，别再叠一个（用户连点两下很常见）。
    let _gate = match gate("已经有一个目录选择框开着了，先把它处理掉再点") {
        Ok(g) => g,
        Err(why) => return Picked::Unavailable(why),
    };
    #[cfg(target_os = "windows")]
    {
        win::dir(DIR_TITLE, default)
    }
    #[cfg(not(target_os = "windows"))]
    {
        // macOS：确保 helper 已经编出来（首次约几秒；编不出来就算了，command_for 会退 osascript）。
        #[cfg(target_os = "macos")]
        ensure_helper();
        match command_for(default) {
            Ok((prog, args)) => run(&prog, &args),
            Err(why) => Picked::Unavailable(why),
        }
    }
}

/// 弹一个系统原生文件框，选一个 .zip 技能包。
///
/// **阻塞**调用 —— 调用方必须放到 `spawn_blocking` 里。
pub fn pick_zip(default: Option<&str>) -> PickedFile {
    let _gate = match gate("已经有一个系统选择框开着了，先把它处理掉再点") {
        Ok(g) => g,
        Err(why) => return PickedFile::Unavailable(why),
    };
    #[cfg(target_os = "windows")]
    {
        win::file(ZIP_TITLE, default, ZIP_FILTER)
    }
    #[cfg(not(target_os = "windows"))]
    {
        #[cfg(target_os = "macos")]
        ensure_helper();
        match command_for_zip(default) {
            Ok((prog, args)) => run_file(&prog, &args),
            Err(why) => PickedFile::Unavailable(why),
        }
    }
}

/// 一次原生框子进程的**原始**结果：只认「吐出几行路径 / 取消 / 起不来」三件事。
///
/// 上层（[`run`] / [`run_file`] / [`run_files`]）各自把它翻成自己那个枚举 ——
/// 这样目录框、zip 框、多文件框共用同一份轮询 / 超时 / 取消判定，不会三份各说各话。
#[cfg(not(target_os = "windows"))]
enum RunOut {
    /// stdout 里的路径（一行一条，已去掉空行）。
    Lines(Vec<String>),
    Cancelled,
    Unavailable(String),
}

/// 起进程、等它退出，再按各平台的约定把 stdout 切成路径行。
///
/// ⚠️ **只有 fork 子进程的那两条路用它**（macOS / Linux）；Windows 在进程内弹框，走 [`win`]。
#[cfg(not(target_os = "windows"))]
fn run_process(prog: &str, args: &[String]) -> RunOut {
    let mut child = match crate::spawn::cmd(prog)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            return RunOut::Unavailable(format!(
                "调不起「{prog}」（{e}），没有可用的系统选择框"
            ));
        }
    };

    // ⚠️ 不用 `wait_with_output()` 一句到底：用户可能把框扔在一边不管，那样请求会永远挂着。
    //    自己轮询 + 超时杀掉。
    // ⚠️ 管道不会死锁：这几条命令的输出就是**几行路径**，塞不满管道缓冲；真要是哪条命令
    //    疯了一样吐输出，`try_wait` 就永远不返回 Some，走的是下面那条超时。
    let deadline = Instant::now() + PICK_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return RunOut::Unavailable(
                        "系统选择框开了 5 分钟没动静，已经关掉了".to_owned(),
                    );
                }
                std::thread::sleep(Duration::from_millis(120));
            }
            Err(e) => return RunOut::Unavailable(format!("等系统选择框时出错：{e}")),
        }
    }

    let out = match child.wait_with_output() {
        Ok(o) => o,
        Err(e) => return RunOut::Unavailable(format!("读系统选择框的输出失败：{e}")),
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
    let lines: Vec<String> = stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect();

    if out.status.success() {
        // 退出码 0 但一个字都没输出 ⇒ 也是「没选」。
        return if lines.is_empty() {
            RunOut::Cancelled
        } else {
            RunOut::Lines(lines)
        };
    }
    // 非 0：先看是不是「用户取消」——
    // · 退出码 3 + 没输出：**我们自己约定的取消**（macOS helper 这么退，见 `picker_helper.m`），
    //   哪怕 stderr 上有系统框架打的无害日志也不能算报错；
    // · 其余看各平台的取消措辞。
    if out.status.code() == Some(3) && lines.is_empty() {
        return RunOut::Cancelled;
    }
    if stderr.is_empty() || looks_like_cancel(&stderr) {
        return RunOut::Cancelled;
    }
    RunOut::Unavailable(format!("系统选择框报错：{stderr}"))
}

/// 目录框：`RunOut` → [`Picked`]（只取第一条路径，目录框本来就只能选一个）。
#[cfg(not(target_os = "windows"))]
fn run(prog: &str, args: &[String]) -> Picked {
    match run_process(prog, args) {
        RunOut::Lines(mut v) => Picked::Path(v.remove(0)),
        RunOut::Cancelled => Picked::Cancelled,
        RunOut::Unavailable(why) => Picked::Unavailable(why),
    }
}

/// 把 [`run`] 的三条出路翻成文件框的结果（翻译逻辑和目录框完全一致）。
#[cfg(not(target_os = "windows"))]
fn run_file(prog: &str, args: &[String]) -> PickedFile {
    match run(prog, args) {
        Picked::Path(p) => PickedFile::Path(p),
        Picked::Cancelled => PickedFile::Cancelled,
        Picked::Unavailable(why) => PickedFile::Unavailable(why),
    }
}

/// 多文件框：`RunOut` → [`PickedFiles`]（**全部**路径都留下）。
#[cfg(not(target_os = "windows"))]
fn run_files(prog: &str, args: &[String]) -> PickedFiles {
    match run_process(prog, args) {
        RunOut::Lines(v) => PickedFiles::Paths(v),
        RunOut::Cancelled => PickedFiles::Cancelled,
        RunOut::Unavailable(why) => PickedFiles::Unavailable(why),
    }
}

/// 这句 stderr 是不是「用户取消了」。
///
/// - macOS `osascript`：`execution error: User canceled. (-128)`（`-128` = `userCanceledErr`）
/// - zenity / kdialog：取消时**一个字都不输出**、只给非 0 退出码（`run` 里已经兜住）
///
/// ⚠️ 匹配的是 `user cancel` 前缀（不是完整的 `user canceled`）：各版本 / 各语言包在这句话上
///    写法不完全一样（`canceled` / `cancelled`），前缀能一起盖住。
fn looks_like_cancel(stderr: &str) -> bool {
    let s = stderr.to_ascii_lowercase();
    s.contains("user cancel") || s.contains("(-128)")
}

// ── 起子进程那两个平台的 argv 构造（纯函数：不读环境、不起进程）──────
//
// ⚠️ 全部**无条件编进来**（不挂 `#[cfg(target_os)]`）：这样在任意一台机器上都能把这几份
//    argv 单测一遍。当前平台只用到其中一份 ⇒ 其余会报 dead_code，显式 allow。
//    Windows 不在这儿 —— 它不 fork 命令，见下面的 [`win`]。

// ── macOS：内嵌 helper（picker_helper.m）────────────────────────────
//
// 为什么不用 osascript 了事：macOS 10.15+ 的面板由系统服务进程绘制，语言只认
// **弹窗进程在磁盘上的真 bundle**。`/usr/bin/osascript` 是裸 Mach-O（本地化声明只在
// 内嵌段里，服务进程枚举不到）⇒ 面板框架全英文。所以 helper 必须编成真正的最小 .app：
// `Contents/Info.plist`（picker_helper.plist）声明 `CFBundleLocalizations=[en, zh-Hans,
// zh-Hant]`，再加两个空的 .lproj 目录保险 ⇒ 面板跟随系统语言。
// ⚠️ 教训：2026-10-23 第一版只把 plist 用 -sectcreate 嵌进二进制（跟 osascript 同款），
//    实测面板依旧英文 —— 必须落盘成真 bundle。
//
// helper 在**首次用到时**用系统 clang 现编（几秒、一次性、按内容 hash 缓存）：
// - 没装 Xcode 命令行工具（`xcode-select -p` 失败）⇒ 编不了，退 osascript（面板英文但能用）
// - 编译失败 ⇒ 同样退 osascript；`Once` 保证只试一次，不会每次点都白等几秒
#[cfg(target_os = "macos")]
const HELPER_SRC: &str = include_str!("picker_helper.m");
#[cfg(target_os = "macos")]
const HELPER_PLIST: &str = include_str!("picker_helper.plist");

/// helper .app 的缓存路径：`~/.projecty/bin/dirpicker-helper-<hash>.app`。
///
/// hash 取源码 + plist 的内容指纹 —— 改了源码自动触发重编，不用手动维护版本号。
/// 放 `~/.projecty/bin/`：项目自己的 projecty-mcp 也放那儿，一处目录好交代。
#[cfg(target_os = "macos")]
fn helper_path() -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    HELPER_SRC.hash(&mut h);
    HELPER_PLIST.hash(&mut h);
    crate::home_dir()
        .join(".projecty/bin")
        .join(format!("dirpicker-helper-{:08x}.app", h.finish() as u32))
}

/// .app 里可执行文件的位置。
#[cfg(target_os = "macos")]
fn helper_exe(app: &std::path::Path) -> PathBuf {
    app.join("Contents/MacOS/dirpicker-helper")
}

/// helper 已经编好可用 ⇒ 可执行文件路径；不在 / 被动过手脚 ⇒ None（退 osascript）。
#[cfg(target_os = "macos")]
fn helper_bin() -> Option<String> {
    let exe = helper_exe(&helper_path());
    let meta = std::fs::metadata(&exe).ok()?;
    if !meta.is_file() {
        return None;
    }
    // 用户把执行位摘了（或替换成别的什么）就当它不存在 —— 不替用户做主，退 osascript。
    use std::os::unix::fs::PermissionsExt;
    if meta.permissions().mode() & 0o111 == 0 {
        return None;
    }
    Some(exe.display().to_string())
}

/// 现编 helper。已经编好就直接返回路径；编不出来给出原因（只用于日志/诊断，界面不显示）。
#[cfg(target_os = "macos")]
fn compile_helper() -> Result<String, String> {
    if let Some(bin) = helper_bin() {
        return Ok(bin);
    }
    // 没装 CLT 时 /usr/bin/clang 是个会弹「安装命令行工具」窗口的桩，不能直接捅 —
    // 先用 xcode-select 探一下，探不到就老实退 osascript。
    let dev_dir = crate::spawn::cmd("xcode-select")
        .arg("-p")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("探不到 xcode-select：{e}"))?;
    if !dev_dir.success() {
        return Err("没装 Xcode 命令行工具，编不了目录框 helper（退 osascript）".to_owned());
    }

    let app = helper_path();
    let dir = app.parent().expect("helper_path 一定有父目录");
    std::fs::create_dir_all(dir).map_err(|e| format!("建不了 {}：{e}", dir.display()))?;

    // 在旁边的临时目录里拼好整个 .app 再 rename：半路被杀不会留下「看起来能用」的半个包。
    let name = app.file_name().expect("helper_path 一定有文件名");
    let tmp = dir.join(format!(".{}.tmp", name.to_string_lossy()));
    let _ = std::fs::remove_dir_all(&tmp); // 上次留下的残骸
    let macos_dir = tmp.join("Contents/MacOS");
    std::fs::create_dir_all(&macos_dir)
        .map_err(|e| format!("建不了 {}：{e}", macos_dir.display()))?;
    std::fs::write(tmp.join("Contents/Info.plist"), HELPER_PLIST)
        .map_err(|e| format!("写 Info.plist：{e}"))?;
    // 空的 .lproj 目录：有的系统版本枚举本地化时只认磁盘上真实存在的语言目录。
    for lang in ["zh-Hans", "zh-Hant"] {
        let lproj = tmp.join(format!("Contents/Resources/{lang}.lproj"));
        std::fs::create_dir_all(&lproj).map_err(|e| format!("建不了 {}：{e}", lproj.display()))?;
    }
    let src = tmp.join("dirpicker-helper.m");
    std::fs::write(&src, HELPER_SRC).map_err(|e| format!("写 {}：{e}", src.display()))?;

    let out = crate::spawn::cmd("clang")
        .args(["-fobjc-arc", "-O2", "-framework", "AppKit"])
        .arg("-o")
        .arg(helper_exe(&tmp))
        .arg(&src)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("起不了 clang：{e}"))?;
    if !out.status.success() {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(format!(
            "clang 编 helper 失败：{}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let _ = std::fs::remove_file(&src); // 源码只是编译原料，不用留在包里
    std::fs::rename(&tmp, &app).map_err(|e| format!("落盘 {}：{e}", app.display()))?;

    // 顺手清掉旧版本的 helper（hash 对不上的都是过期货；projecty-mcp 前缀不同，误伤不到）。
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let n = e.file_name();
            let n = n.to_string_lossy();
            if (n.starts_with("dirpicker-helper-") || n.starts_with(".dirpicker-helper-"))
                && e.path() != app
            {
                let _ = std::fs::remove_dir_all(e.path());
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    Ok(helper_exe(&app).display().to_string())
}

/// 只试一次：编好了缓存路径；失败静默（到时候 command_for 走 osascript 兜底）。
#[cfg(target_os = "macos")]
fn ensure_helper() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = compile_helper();
    });
}

/// 启动预热：后台线程先把 helper 编出来，用户点「选择目录 / 选择技能包」时不用等。
#[cfg(target_os = "macos")]
pub fn prewarm() {
    ensure_helper();
}

/// macOS：helper 在就用 helper（面板全中文），不在就退回 osascript（面板英文）。
///
/// ⚠️ helper 的标题和默认目录都走 **argv 直传**（不经任何脚本解析），引号 / 反斜杠 / 空格都安全；
///    默认目录只收绝对路径（相对路径说明调用方给错了，helper 那边也兜了一道）。
#[allow(dead_code)]
fn macos_command(helper: Option<&str>, default: Option<&str>) -> (String, Vec<String>) {
    if let Some(h) = helper {
        let mut args = vec![format!("--title={DIR_TITLE}")];
        if let Some(d) = default.map(str::trim).filter(|d| d.starts_with('/')) {
            args.push(d.to_owned());
        }
        return (h.to_owned(), args);
    }
    macos_argv(default)
}

/// macOS（兜底）：`osascript -e 'POSIX path of (choose folder …)'`。
#[allow(dead_code)]
fn macos_argv(default: Option<&str>) -> (String, Vec<String>) {
    let script = format!(
        "POSIX path of (choose folder with prompt \"{DIR_TITLE}\"){}",
        apple_script_location(default)
    );
    ("osascript".to_owned(), vec!["-e".to_owned(), script])
}

/// macOS（zip）：helper 在就走 `--file` 模式（只让选 .zip、面板中文），不在退 osascript。
#[allow(dead_code)]
fn macos_zip_command(helper: Option<&str>, default: Option<&str>) -> (String, Vec<String>) {
    if let Some(h) = helper {
        let mut args = vec!["--file".to_owned(), format!("--title={ZIP_TITLE}")];
        if let Some(d) = default.map(str::trim).filter(|d| d.starts_with('/')) {
            args.push(d.to_owned());
        }
        return (h.to_owned(), args);
    }
    macos_zip_argv(default)
}

/// macOS（zip 兜底）：`osascript -e 'POSIX path of (choose file … of type {"zip"})'`。
/// （`"zip"` 是 macOS 的 UTI，跟 [`ZIP_FILTER`] 那句给 Windows/Linux 看的显示名不是一回事。）
#[allow(dead_code)]
fn macos_zip_argv(default: Option<&str>) -> (String, Vec<String>) {
    let script = format!(
        "POSIX path of (choose file with prompt \"{ZIP_TITLE}\" of type {{\"zip\"}}{})",
        apple_script_location(default)
    );
    ("osascript".to_owned(), vec!["-e".to_owned(), script])
}

/// macOS（多文件）：helper 走 `--files` 模式（多选、任意类型、面板中文）。
#[allow(dead_code)]
fn macos_files_command(helper: &str, default: Option<&str>) -> (String, Vec<String>) {
    let mut args = vec!["--files".to_owned(), format!("--title={FILES_TITLE}")];
    if let Some(d) = default.map(str::trim).filter(|d| d.starts_with('/')) {
        args.push(d.to_owned());
    }
    (helper.to_owned(), args)
}

/// macOS 那句尾随的 ` default location POSIX file "…"`；不给默认位置 ⇒ 空串。
///
/// ⚠️ 路径里带 `"` 或 `\` 就**不塞**了：AppleScript 的转义规则和 Rust 的不一样，
///    硬塞会拼出一条语法坏掉的脚本（osascript 只会回一句没头没脑的 `(-2741)`）。
///    退成「不带默认位置」—— 用户自己点两下而已，比报错强。
#[allow(dead_code)]
fn apple_script_location(default: Option<&str>) -> String {
    let Some(d) = default.map(str::trim).filter(|d| !d.is_empty()) else {
        return String::new();
    };
    if d.contains('"') || d.contains('\\') {
        return String::new();
    }
    format!(" default location POSIX file \"{d}\"")
}

// ── Windows：进程内 `IFileOpenDialog`（资源管理器同款那个框）─────────────

#[cfg(target_os = "windows")]
mod win {
    //! 为什么这里不再是 PowerShell：
    //!
    //! 1. **慢**。以前每次点「选择目录」都要冷启一个 `powershell -STA` 进程、加载 .NET 和
    //!    WinForms 程序集，再去谈 COM —— 首次能等好几秒（2026-11-06 Windows 用户实测
    //!    「唤起选择目录弹窗花了很长时间」）。而且那不是「只有首次慢」：每次点都是新进程。
    //! 2. **弹出来的是 95 年代的旧框**。WinForms 的 `FolderBrowserDialog` 包的是
    //!    `SHBrowseForFolder` —— 一棵只能逐层点开的树，没有地址栏、没有搜索、不能打字进路径。
    //!    用户那句「这个样子的选择文件我是第一次见，是 windows 自带的吗」见的就是它：
    //!    确实是系统自带的，但是**自带的最老那一版**；Windows 早就换了现代框
    //!    （`IFileDialog` + `FOS_PICKFOLDERS`，资源管理器「选择文件夹」用的同一个），
    //!    WinForms 只是没把它做成一行代码的 API。
    //!
    //! 现在跟 [`crate::hostinfo`] 里的内存采样同一个路子：**一个 API 调用能拿到的数不起子进程**。
    //! 自研的代价是 COM 的初始化 / 反初始化 / 缓冲回收得自己管清楚（下面三处 `⚠️`）。
    //!
    //! ⚠️ COM **接口**不在 `windows-sys` 里（那一份只有常量和自由函数），要 `windows` 那个 crate。

    use super::{Picked, PickedFile};
    use windows::Win32::Foundation::ERROR_CANCELLED;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::{
        Common::COMDLG_FILTERSPEC, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST,
        FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName,
        SIGDN_FILESYSPATH,
    };
    use windows::core::{HRESULT, PCWSTR, PWSTR};

    /// 「用户点了取消」那个码 = `HRESULT_FROM_WIN32(ERROR_CANCELLED)`（低 16 位是 win32 的
    /// 1223，上面盖 `0x8007` = severity:error + facility:WIN32）。
    /// ⚠️ **必须**和其余失败分开：混在一起就会把一次正常取消画成红框（界面那条路专门为此留了
    ///    [`Picked::Cancelled`]）。从常量**推**出来而不是抄一个十六进制数 —— 抄错一位就分不出来。
    const CANCELLED: HRESULT = HRESULT(((ERROR_CANCELLED.0 & 0xFFFF) | 0x8007_0000) as i32);

    /// `CoInitializeEx` 配 `CoUninitialize`：离开作用域自动反初始化（中途每条 `return` 都算）。
    struct Com;

    impl Drop for Com {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }

    /// Rust 的 `&str` → 以 0 结尾的 UTF-16 缓冲。
    ///
    /// ⚠️ [`PCWSTR`] 只**借**不拥有：那块 `Vec` 必须活到 FFI 调用结束。所以调用点一律先
    ///    `let t = wide(…);` 再 `PCWSTR(t.as_ptr())`，不能写成一句（临时量当场就被回收了）。
    fn wide(s: &str) -> Vec<u16> {
        let mut v: Vec<u16> = s.encode_utf16().collect();
        v.push(0);
        v
    }

    /// 弹一次框。`Ok(Some(路径))` = 选好了，`Ok(None)` = 用户取消，`Err(原因)` = 弹不起来。
    ///
    /// `folders` = true 选目录、false 选文件；`filter` 只有选文件时用（zip 那一处）。
    fn open(
        title: &str,
        default: Option<&str>,
        folders: bool,
        filter: Option<(&str, &str)>,
    ) -> Result<Option<String>, String> {
        // ⚠️ STA：这套对话框在非 STA 线程上会直接抛（以前那条 PowerShell 路也是靠 `-STA`）。
        //    我们这个调用一定跑在 `spawn_blocking` 的线程上（见 `pick_dir` 的注释），那条线程
        //    归 tokio 的阻塞池管、没人先初始化过 COM；真被别的库抢先初始化成了 MTA，这里拿到
        //    `RPC_E_CHANGED_MODE` ⇒ 如实说「弹不起来」，界面退回手输框，不在错的线程模型上硬弹。
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr.is_err() {
            return Err(format!(
                "系统选择框起不来（这个线程用不了系统组件：COM 初始化失败 {hr}）"
            ));
        }
        let _com = Com;

        let dialog: IFileOpenDialog =
            unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| format!("建不出系统选择框：{e}"))?;

        // `FOS_PICKFOLDERS` 是把「选文件」框换成「选目录」的那个开关；
        // `FOS_FORCEFILESYSTEM` 让它只认真实文件系统 —— 不然能选到「此电脑」「网络」这类虚拟
        // 节点，拿回来的不是一个能用的绝对路径。
        let options = if folders {
            FOS_PATHMUSTEXIST | FOS_FORCEFILESYSTEM | FOS_PICKFOLDERS
        } else {
            FOS_PATHMUSTEXIST | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST
        };
        unsafe { dialog.SetOptions(options) }.map_err(|e| format!("配置选择框失败：{e}"))?;

        let title_w = wide(title);
        unsafe { dialog.SetTitle(PCWSTR(title_w.as_ptr())) }
            .map_err(|e| format!("设选择框标题失败：{e}"))?;

        // 「只让选 .zip」那种过滤器。地址栏认不认扩展名由它自己管，这里只管列表里显示什么。
        if let Some((name, spec)) = filter {
            let name_w = wide(name);
            let spec_w = wide(spec);
            let filters = [COMDLG_FILTERSPEC {
                pszName: PCWSTR(name_w.as_ptr()),
                pszSpec: PCWSTR(spec_w.as_ptr()),
            }];
            unsafe { dialog.SetFileTypes(&filters) }
                .map_err(|e| format!("设文件类型过滤器失败：{e}"))?;
        }

        // 默认打开在会话现有的工作目录（界面会把上一条路径传过来）。
        // ⚠️ 这一步**坏了不当报错**：默认位置只是省两下点击，进不去就让它开在系统记着的上一次位置。
        if let Some(dir) = default.map(str::trim).filter(|d| !d.is_empty()) {
            let dir_w = wide(dir);
            if let Ok(item) = unsafe {
                SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(dir_w.as_ptr()), None)
            } {
                unsafe { dialog.SetDefaultFolder(&item) }.ok();
            }
        }

        // 没有 owner 窗口 —— 和以前 PowerShell 那句 `ShowDialog()`（也没给 owner）一个行为：
        // 系统自己把这个模态框顶到最前。
        match unsafe { dialog.Show(None) } {
            Ok(()) => {}
            Err(e) if e.code() == CANCELLED => return Ok(None),
            Err(e) => return Err(format!("系统选择框报错：{e}")),
        }

        let item: IShellItem = unsafe { dialog.GetResult() }
            .map_err(|e| format!("选择框说选好了，但结果拿不到：{e}"))?;
        absolute_path(&item).map(Some)
    }

    /// `IShellItem` → 绝对路径。
    ///
    /// `SIGDN_FILESYSPATH` 是三个显示名里唯一给 `D:\a\b` 这种**绝对文件系统路径**的
    /// （另外两个给「库」里的显示名和相对名）。
    /// ⚠️ 那块缓冲是 shell 用 `CoTaskMemAlloc` 给的，**归我们释放** —— 不回收就每次点一下
    ///    漏一块（`PWSTR` 只是个裸指针，不会自己掉 Drop）。
    fn absolute_path(item: &IShellItem) -> Result<String, String> {
        let pw: PWSTR = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }
            .map_err(|e| format!("选中的位置读不出路径：{e}"))?;
        let read = unsafe { pw.to_string() };
        unsafe { CoTaskMemFree(Some(pw.0 as *const core::ffi::c_void)) };
        read.map_err(|e| format!("选中的路径不是合法的文本：{e}"))
    }

    /// 目录框：三条出路和 macOS/Linux 那条 fork 子进程的路（[`super::Picked`]）一一对应。
    pub(super) fn dir(title: &str, default: Option<&str>) -> Picked {
        match open(title, default, true, None) {
            Ok(Some(path)) => Picked::Path(path),
            Ok(None) => Picked::Cancelled,
            Err(why) => Picked::Unavailable(why),
        }
    }

    /// 文件框（技能包 zip）：同上，只是结果换成 [`PickedFile`]。
    pub(super) fn file(title: &str, default: Option<&str>, filter: (&str, &str)) -> PickedFile {
        match open(title, default, false, Some(filter)) {
            Ok(Some(path)) => PickedFile::Path(path),
            Ok(None) => PickedFile::Cancelled,
            Err(why) => PickedFile::Unavailable(why),
        }
    }
}

/// Linux：优先 `zenity`，退 `kdialog`；两个都没有就明说调不起来。
#[allow(dead_code)]
fn linux_argv(
    has_zenity: bool,
    has_kdialog: bool,
    default: Option<&str>,
) -> Result<(String, Vec<String>), String> {
    let d = default.map(str::trim).filter(|d| !d.is_empty());
    if has_zenity {
        let mut args = vec![
            "--file-selection".to_owned(),
            "--directory".to_owned(),
            format!("--title={DIR_TITLE}"),
        ];
        if let Some(dir) = d {
            // zenity 的 `--filename` 目录要带尾斜杠，否则会被当成文件名
            args.push(format!("--filename={}/", dir.trim_end_matches('/')));
        }
        return Ok(("zenity".to_owned(), args));
    }
    if has_kdialog {
        let mut args = vec!["--title".to_owned(), DIR_TITLE.to_owned()];
        if let Some(dir) = d {
            args.push(dir.to_owned());
        }
        args.push("--getexistingdirectory".to_owned());
        return Ok(("kdialog".to_owned(), args));
    }
    Err("这个系统上没找到 zenity 或 kdialog，弹不出系统目录框（装一个 zenity 就行）".to_owned())
}

/// Linux（zip）：zenity 只列 .zip，退 kdialog；都没有就说清调不起来。
#[allow(dead_code)]
fn linux_zip_argv(
    has_zenity: bool,
    has_kdialog: bool,
    default: Option<&str>,
) -> Result<(String, Vec<String>), String> {
    let d = default.map(str::trim).filter(|d| !d.is_empty());
    if has_zenity {
        let mut args = vec![
            "--file-selection".to_owned(),
            format!("--title={ZIP_TITLE}"),
            format!("--file-filter={} | {}", ZIP_FILTER.0, ZIP_FILTER.1),
        ];
        if let Some(dir) = d {
            args.push(format!("--filename={}/", dir.trim_end_matches('/')));
        }
        return Ok(("zenity".to_owned(), args));
    }
    if has_kdialog {
        let args = vec![
            "--title".to_owned(),
            ZIP_TITLE.to_owned(),
            "--getopenfilename".to_owned(),
            d.unwrap_or(".").to_owned(),
            ZIP_FILTER.1.to_owned(),
        ];
        return Ok(("kdialog".to_owned(), args));
    }
    Err("这个系统上没找到 zenity 或 kdialog，弹不出系统文件框（装一个 zenity 就行）".to_owned())
}

/// Linux（多文件）：zenity `--multiple`，退 kdialog `--multiple`；都没有就说清调不起来。
#[allow(dead_code)]
fn linux_files_argv(
    has_zenity: bool,
    has_kdialog: bool,
    default: Option<&str>,
) -> Result<(String, Vec<String>), String> {
    let d = default.map(str::trim).filter(|d| !d.is_empty());
    if has_zenity {
        let mut args = vec![
            "--file-selection".to_owned(),
            "--multiple".to_owned(),
            // zenity 默认拿 `|` 拼多选结果；换成换行，跟 macOS helper / kdialog 一个格式。
            "--separator=\n".to_owned(),
            format!("--title={FILES_TITLE}"),
        ];
        if let Some(dir) = d {
            args.push(format!("--filename={}/", dir.trim_end_matches('/')));
        }
        return Ok(("zenity".to_owned(), args));
    }
    if has_kdialog {
        let args = vec![
            "--title".to_owned(),
            FILES_TITLE.to_owned(),
            "--multiple".to_owned(),
            "--getopenfilename".to_owned(),
            d.unwrap_or(".").to_owned(),
        ];
        return Ok(("kdialog".to_owned(), args));
    }
    Err("这个系统上没找到 zenity 或 kdialog，弹不出系统文件框（装一个 zenity 就行）".to_owned())
}

/// 这个可执行文件在 `PATH` 里吗？
///
/// ⚠️ 故意不用 `which` 命令：那是个外部程序，在最小 `PATH` 下（桌面窗口 / launchd 起的
///    进程）可能压根没有。自己扫 `PATH` 更稳。
#[allow(dead_code)]
fn on_path(bin: &str) -> bool {
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|p| {
        let full: PathBuf = p.join(bin);
        full.is_file()
    })
}

/// 当前平台该跑哪条命令。`Err(原因)` = 这台机器上没有可用的原生目录框。
///
/// ⚠️ **Windows 不归这里管** —— 那条路不 fork 子进程，直接进 [`win`]。
#[cfg(not(target_os = "windows"))]
pub fn command_for(default: Option<&str>) -> Result<(String, Vec<String>), String> {
    #[cfg(target_os = "macos")]
    {
        Ok(macos_command(helper_bin().as_deref(), default))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        linux_argv(on_path("zenity"), on_path("kdialog"), default)
    }
}

/// 当前平台该跑哪条命令来选 zip 技能包。同样**不含 Windows**（见 [`win`]）。
#[cfg(not(target_os = "windows"))]
pub fn command_for_zip(default: Option<&str>) -> Result<(String, Vec<String>), String> {
    #[cfg(target_os = "macos")]
    {
        Ok(macos_zip_command(helper_bin().as_deref(), default))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        linux_zip_argv(on_path("zenity"), on_path("kdialog"), default)
    }
}

/// 当前平台该跑哪条命令来多选文件（输入框「＋」添附件）。同样**不含 Windows**（见 [`win`]）。
///
/// ⚠️ macOS **没有 osascript 兜底**：`choose file … with multiple selections allowed` 的
///    多选结果是一串 alias 的列表文本，解析起来比编一个 helper 还脆；helper 编不出来
///    （没装 Xcode 命令行工具）就直接说「调不起来」，界面回落到浏览器文件框 —— 那条路
///    虽然面板是英文、可能藏在窗口后面，但功能是好的。
#[cfg(not(target_os = "windows"))]
pub fn command_for_files(default: Option<&str>) -> Result<(String, Vec<String>), String> {
    #[cfg(target_os = "macos")]
    {
        match helper_bin() {
            Some(h) => Ok(macos_files_command(&h, default)),
            None => Err(
                "macOS 的系统文件框 helper 没编出来（要 Xcode 命令行工具），先用浏览器文件框"
                    .to_owned(),
            ),
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        linux_files_argv(on_path("zenity"), on_path("kdialog"), default)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 传给 macOS helper 的那个标题参数（`--title=<界面文案>`）。
    fn title_arg(title: &str) -> String {
        format!("--title={title}")
    }

    #[test]
    fn picked_serializes_the_three_ways_out() {
        assert_eq!(
            Picked::Path("/x/y".to_owned()).to_json(),
            serde_json::json!({ "path": "/x/y" })
        );
        assert_eq!(
            Picked::Cancelled.to_json(),
            serde_json::json!({ "cancelled": true })
        );
        let u = Picked::Unavailable("没装 zenity".to_owned()).to_json();
        assert_eq!(u["reason"], "没装 zenity");
        assert!(u.get("path").is_none(), "调不起来时不能给 path");
    }

    #[test]
    fn cancel_is_recognised_from_osascripts_wording() {
        assert!(looks_like_cancel("execution error: User canceled. (-128)"));
        assert!(looks_like_cancel("execution error: User cancelled. (-128)"));
        assert!(looks_like_cancel("User cancel"));
        assert!(!looks_like_cancel(
            "execution error: Can't get folder. (-1728)"
        ));
        assert!(!looks_like_cancel("something really broke"));
    }

    /// macOS：必须是 `osascript -e '…choose folder…'`，默认位置**只在安全时**才塞。
    #[test]
    fn macos_argv_guards_the_default_location() {
        let (prog, args) = macos_argv(None);
        assert_eq!(prog, "osascript");
        assert_eq!(args.len(), 2);
        assert_eq!(args[0], "-e");
        assert!(args[1].contains("choose folder"), "{}", args[1]);
        assert!(
            !args[1].contains("default location"),
            "没给默认位置就不该提它：{}",
            args[1]
        );

        let (_, args) = macos_argv(Some("/Users/me/code"));
        assert!(
            args[1].contains("default location POSIX file \"/Users/me/code\""),
            "{}",
            args[1]
        );

        // ⚠️ 带引号 / 反斜杠的路径**不能**硬塞进 AppleScript（转义规则不同，会拼出坏脚本）
        for bad in ["/tmp/a\"b", "/tmp/a\\b"] {
            let (_, args) = macos_argv(Some(bad));
            assert!(
                !args[1].contains("default location"),
                "危险路径 {bad:?} 不该被塞进脚本：{}",
                args[1]
            );
        }

        // 空 / 全空白 = 没给
        assert!(!macos_argv(Some("   ")).1[1].contains("default location"));
    }

    #[test]
    fn picked_file_serializes_the_three_ways_out() {
        assert_eq!(
            PickedFile::Path("/x/y.zip".to_owned()).to_json(),
            serde_json::json!({ "path": "/x/y.zip" })
        );
        assert_eq!(
            PickedFile::Cancelled.to_json(),
            serde_json::json!({ "cancelled": true })
        );
        assert_eq!(
            PickedFile::Unavailable("没有文件框".to_owned()).to_json(),
            serde_json::json!({ "reason": "没有文件框" })
        );
    }

    /// macOS zip：helper 在就 `--file` 模式（标题 argv 直传、只收绝对路径），
    /// 不在退 `choose file … of type {"zip"}`。
    #[test]
    fn macos_zip_prefers_the_helper_file_mode() {
        let (prog, args) = macos_zip_command(Some("/x/h"), Some("/Users/me/Downloads"));
        assert_eq!(prog, "/x/h");
        assert_eq!(
            args,
            vec![
                "--file".to_owned(),
                title_arg(ZIP_TITLE),
                "/Users/me/Downloads".to_owned()
            ]
        );

        for d in [Some("relative/dir"), Some("   "), None] {
            let (_, args) = macos_zip_command(Some("/x/h"), d);
            assert_eq!(
                args,
                vec!["--file".to_owned(), title_arg(ZIP_TITLE)],
                "{d:?} 不该带默认位置：{args:?}"
            );
        }

        let (prog, args) = macos_zip_command(None, Some("/Users/me/Downloads"));
        assert_eq!(prog, "osascript");
        assert!(args[1].contains("choose file"), "{}", args[1]);
        assert!(args[1].contains("of type {\"zip\"}"), "{}", args[1]);
        // 界面上那句话只有一个家：脚本里出现的必须是 [`ZIP_TITLE`] 本身
        assert!(args[1].contains(ZIP_TITLE), "{}", args[1]);
        assert!(
            args[1].contains("default location POSIX file \"/Users/me/Downloads\""),
            "{}",
            args[1]
        );
        // 危险路径同样不塞进 AppleScript
        assert!(
            !macos_zip_argv(Some("/tmp/a\"b")).1[1].contains("default location"),
            "带引号的路径不能塞进脚本"
        );
    }

    /// Linux zip：zenity 只列 zip；没有 zenity 退 kdialog；都没有要说清。
    #[test]
    fn linux_zip_restricts_to_zip() {
        let (prog, args) = linux_zip_argv(true, true, Some("/home/me/Downloads")).unwrap();
        assert_eq!(prog, "zenity");
        assert!(
            args.iter().any(|a| a.contains("*.zip")),
            "只该让选 zip：{args:?}"
        );
        assert!(
            args.iter().any(|a| a == "--filename=/home/me/Downloads/"),
            "{args:?}"
        );

        let (prog, args) = linux_zip_argv(false, true, None).unwrap();
        assert_eq!(prog, "kdialog");
        assert!(args.iter().any(|a| a == "--getopenfilename"));
        assert!(args.iter().any(|a| a == "*.zip"));

        let err = linux_zip_argv(false, false, None).unwrap_err();
        assert!(err.contains("zenity"), "{err}");
    }

    /// macOS：helper 在就用 helper（标题与默认目录 argv 直传，危险字符也安全），
    /// 不在退 osascript。
    #[test]
    fn macos_prefers_the_helper_and_falls_back_to_osascript() {
        let (prog, args) = macos_command(Some("/x/dirpicker-helper"), Some("/Users/me/code"));
        assert_eq!(prog, "/x/dirpicker-helper");
        assert_eq!(
            args,
            vec![title_arg(DIR_TITLE), "/Users/me/code".to_owned()]
        );

        // argv 直传不经任何脚本解析：引号 / 反斜杠 / 空格原样到（osascript 那条路就得扔掉）
        let (_, args) = macos_command(Some("/x/h"), Some("/tmp/a\"b\\c d"));
        assert_eq!(
            args,
            vec![title_arg(DIR_TITLE), "/tmp/a\"b\\c d".to_owned()]
        );

        // 相对路径 / 空白 / 没给 ⇒ 不传默认位置（helper 会用系统记着的上一次位置），标题照传
        for d in [Some("relative/dir"), Some("   "), None] {
            let (_, args) = macos_command(Some("/x/h"), d);
            assert_eq!(
                args,
                vec![title_arg(DIR_TITLE)],
                "{d:?} 不该传默认位置：{args:?}"
            );
        }

        // helper 不在 ⇒ 退回 osascript（行为和老路一模一样）
        let (prog, args) = macos_command(None, Some("/Users/me/code"));
        assert_eq!(prog, "osascript");
        assert!(args[1].contains("choose folder"), "{}", args[1]);
        assert!(args[1].contains(DIR_TITLE), "{}", args[1]);
    }

    /// helper 的缓存路径钉在 `~/.projecty/bin/` 下、是个带内容 hash 的 .app，且两次调用一致。
    #[cfg(target_os = "macos")]
    #[test]
    fn helper_path_is_stable_and_content_keyed() {
        let p = helper_path().display().to_string();
        assert!(p.contains(".projecty/bin/dirpicker-helper-"), "{p}");
        assert!(p.ends_with(".app"), "{p}");
        assert_eq!(
            helper_exe(std::path::Path::new(&p)).display().to_string(),
            format!("{p}/Contents/MacOS/dirpicker-helper")
        );
        assert_eq!(
            p,
            helper_path().display().to_string(),
            "同样的源码必须得到同一条路径"
        );
    }

    /// Linux：有 zenity 用 zenity（目录要带尾斜杠）、没有就 kdialog、都没有要说清为什么。
    #[test]
    fn linux_argv_prefers_zenity_then_kdialog_then_says_why() {
        let (prog, args) = linux_argv(true, true, Some("/home/me/code")).unwrap();
        assert_eq!(prog, "zenity", "两个都在时优先 zenity");
        assert!(args.iter().any(|a| a == "--directory"));
        assert!(
            args.iter().any(|a| a == &format!("--title={DIR_TITLE}")),
            "界面上那句话只有一个家：{args:?}"
        );
        assert!(
            args.iter().any(|a| a == "--filename=/home/me/code/"),
            "zenity 的目录要带尾斜杠：{args:?}"
        );

        let (prog, args) = linux_argv(false, true, Some("/home/me/code")).unwrap();
        assert_eq!(prog, "kdialog");
        assert!(args.iter().any(|a| a == "--getexistingdirectory"));
        assert!(args.iter().any(|a| a == "/home/me/code"));

        // 两个都没有 ⇒ 说清是哪两个、怎么办（界面靠这句话决定退回手输框）
        let err = linux_argv(false, false, None).unwrap_err();
        assert!(err.contains("zenity") && err.contains("kdialog"), "{err}");

        // 不给默认目录时不该凭空塞一个参数
        let (_, args) = linux_argv(true, false, None).unwrap();
        assert!(
            !args.iter().any(|a| a.starts_with("--filename")),
            "{args:?}"
        );
    }

    /// **四条出路**的翻译全用**假命令**钉死 —— 真弹框在测试里跑不了（会挂住等人点）。
    /// 这是 `run()` 唯一能验到的部分：退出码 / stdout / stderr 怎么变成 `Picked`。
    #[cfg(unix)]
    #[test]
    fn run_translates_every_outcome_without_popping_a_dialog() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("projecty-picker-run-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mk = |name: &str, body: &str| -> String {
            let p = dir.join(name);
            std::fs::write(&p, body).unwrap();
            let mut perms = std::fs::metadata(&p).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&p, perms).unwrap();
            p.display().to_string()
        };

        let ok = mk("ok.sh", "#!/bin/sh\nprintf '/Users/me/code\\n'\n");
        assert_eq!(
            run(&ok, &[]),
            Picked::Path("/Users/me/code".to_owned()),
            "退出 0 + 有输出 = 选好了（两头的空白要去掉）"
        );

        let quiet = mk("quiet.sh", "#!/bin/sh\nexit 1\n");
        assert_eq!(
            run(&quiet, &[]),
            Picked::Cancelled,
            "非 0 且一个字不说 = 用户取消"
        );

        let cancel = mk(
            "cancel.sh",
            "#!/bin/sh\necho 'execution error: User canceled. (-128)' 1>&2\nexit 1\n",
        );
        assert_eq!(
            run(&cancel, &[]),
            Picked::Cancelled,
            "osascript 那句取消要认得出来"
        );

        // 我们自己约定的取消码 3：stderr 上有系统框架的无害日志也不能误判成报错
        let noisy3 = mk(
            "noisy3.sh",
            "#!/bin/sh\necho '+[IMKClient subclass]: chose IMKClient_Modern' 1>&2\nexit 3\n",
        );
        assert_eq!(
            run(&noisy3, &[]),
            Picked::Cancelled,
            "exit 3 + 无输出 = 取消"
        );

        let boom = mk(
            "boom.sh",
            "#!/bin/sh\necho 'something really broke' 1>&2\nexit 1\n",
        );
        match run(&boom, &[]) {
            Picked::Unavailable(why) => assert!(why.contains("something really broke"), "{why}"),
            other => panic!("真报错该走 Unavailable：{other:?}"),
        }

        let empty = mk("empty.sh", "#!/bin/sh\nexit 0\n");
        assert_eq!(
            run(&empty, &[]),
            Picked::Cancelled,
            "退出 0 但一个字都没有 = 没选"
        );

        match run("/definitely/not/a/real/program-xyz", &[]) {
            Picked::Unavailable(why) => assert!(why.contains("调不起"), "{why}"),
            other => panic!("起不来该走 Unavailable：{other:?}"),
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// macOS 多文件：必须是 helper 的 `--files`（多选）+ 标题 argv 直传，
    /// 默认目录只收绝对路径（相对路径说明调用方给错了）。
    #[test]
    fn macos_files_mode_goes_through_the_helper() {
        let (prog, args) = macos_files_command("/x/h", Some("/Users/me/Downloads"));
        assert_eq!(prog, "/x/h");
        assert_eq!(args[0], "--files");
        assert_eq!(args[1], title_arg(FILES_TITLE));
        assert_eq!(args[2], "/Users/me/Downloads");
        assert!(
            !args.iter().any(|a| a == "--file"),
            "多文件别串到 zip 那一路：{args:?}"
        );

        // 不给 / 给相对路径 ⇒ 不传默认目录（helper 自己开在系统记着的位置）
        assert_eq!(macos_files_command("/x/h", None).1.len(), 2);
        assert_eq!(macos_files_command("/x/h", Some("rel/dir")).1.len(), 2);
    }

    /// Linux 多文件：zenity 要 `--multiple` + 换行分隔；两个都没有 ⇒ 明说调不起来。
    #[test]
    fn linux_files_cmd_asks_for_multiple_and_newline_separator() {
        let (prog, args) = linux_files_argv(true, true, Some("/work/dir/")).unwrap();
        assert_eq!(prog, "zenity");
        assert!(args.iter().any(|a| a == "--multiple"), "{args:?}");
        assert!(args.iter().any(|a| a == "--separator=\n"), "{args:?}");
        assert!(
            args.contains(&"--filename=/work/dir/".to_owned()),
            "{args:?}"
        );

        let (prog, args) = linux_files_argv(false, true, None).unwrap();
        assert_eq!(prog, "kdialog");
        assert!(args.iter().any(|a| a == "--multiple"), "{args:?}");
        assert!(args.iter().any(|a| a == "--getopenfilename"), "{args:?}");

        let why = linux_files_argv(false, false, None).unwrap_err();
        assert!(why.contains("zenity"), "{why}");
    }

    /// 多选输出是**一行一条**：全都要留下（不是只取第一条）。
    #[cfg(unix)]
    #[test]
    fn run_files_keeps_every_line() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("projecty-picker-files-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("multi.sh");
        std::fs::write(
            &p,
            "#!/bin/sh\nprintf '/a/一.png\\n\\n/a/二.pdf\\n' # 末尾空行\n",
        )
        .unwrap();
        let mut perms = std::fs::metadata(&p).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&p, perms).unwrap();

        assert_eq!(
            run_files(&p.display().to_string(), &[]),
            PickedFiles::Paths(vec!["/a/一.png".to_owned(), "/a/二.pdf".to_owned()]),
            "两行路径都要留下，空行要丢掉"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
