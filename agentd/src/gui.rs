//! 配置界面的**真窗口** + 托盘图标（**编 macOS 与 Windows**）。
//!
//! 为什么要有这个文件（2026-10-12 用户拍板的形态）：
//!
//! > 双击打开，配置完成，关闭仅仅是最小化，用户在任务栏退出才是真正的退出（不再看有没有活）
//!
//! 也就是标准的「托盘应用」：
//!   · 双击图标 → 出窗口
//!   · **关窗口 = 最小化** —— 藏起来，事件循环照常跑、活照常接；**托盘图标常驻**，点它拉回窗口
//!   · 托盘图标里点「退出」= **真正退出**
//!
//! ⚠️ 为什么不用「浏览器 `--app=` 开个应用窗口」省事：那样 agentd **控制不了那个窗口**
//!    ——「关窗口 = 最小化、托盘还能把它弹回来」要求程序自己知道窗口被关了、并能控制它的显隐，
//!    而 `--app` 每次调用都是**新开**一个窗口、不复用。所以必须自己建窗口。
//!
//! ── 两个平台各处不一样的地方 ────────────────────────────────────────
//!
//! | | macOS（WKWebView） | Windows（WebView2 / Chromium） |
//! |---|---|---|
//! | 标题栏 | 系统标题栏做透明 + 三色灯浮进内容 | **保留原生标题栏**（自绘三键要 `DwmExtendFrameIntoClientArea`，tao/wry 没现成 API） |
//! | 前端样式 | `plat-mac-projecty`（靠 UA 里的 `Mac OS X` 判定） | **不加这个类** —— Windows 的 UA 里没有 `Mac OS X`，那条增量层自动不生效 |
//! | 编辑快捷键 | 必须给 NSApp 装「编辑」菜单，否则 ⌘C/⌘V 全灭 | 不需要：Chromium 自己认 Ctrl+C/V |
//! | 拖窗 | topbar `mousedown` → IPC → `drag_window()` | 抓原生标题栏，不需要 |
//! | 退全屏再藏 | 要等 `NSWindowDidExitFullScreenNotification` 的动画 | 没有独立 Space，直接藏 |
//! | 托盘图标 | 单色模板图（跟着菜单栏变色） | 彩色 logo（菜单栏那套深色/浅色自适应 Windows 不认） |
//!
//! ⚠️ Windows 上这套**要求目标机装了 WebView2 运行时**（Win11 自带；老 Win10 / LTSC 要装
//!    Evergreen 运行时）。建不出 webview 时 `run()` 返回 `Err`，`main` 照旧退回「打开浏览器」。
//!
//! ⚠️⚠️ **`run()` 必须在主线程调用**：macOS 的 AppKit（NSApplication / NSWindow / NSStatusItem）
//!    硬要求在主线程，Windows 的 WebView2 同样绑死在创建它的那个线程（UI 线程）；`tao` 的
//!    `EventLoop::run` 也是「占住主线程直到进程结束」。所以 `main.rs` 把 tokio 挪到后台线程，
//!    主线程留给这里。
//!
//! ⚠️ **窗口/托盘起不来不该让运行器死掉**：`run()` 在真正进事件循环之前都是可失败的，
//!    失败就返回 `Err`，由 `main` 退回「打开浏览器」——接活才是正事，界面只是入口。

use std::sync::OnceLock;

use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget};
use tao::window::{Window, WindowBuilder};
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIconBuilder};
use wry::WebViewBuilder;

#[cfg(target_os = "macos")]
use tao::platform::macos::{ActivationPolicy, EventLoopWindowTargetExtMacOS};
#[cfg(target_os = "macos")]
use tao::platform::macos::{WindowBuilderExtMacOS, WindowExtMacOS};
#[cfg(target_os = "macos")]
use tray_icon::menu::Submenu;
#[cfg(target_os = "macos")]
use wry::WebViewBuilderExtDarwin;

/// 前端点外部链接时发给 Rust 的 IPC 消息前缀（见 `app.html` 的 click 守卫）。
/// 拼在后面的就是**已经过前端 scheme 校验**的绝对 URL。
const OPEN_URL_IPC: &str = "projecty-open-url:";

/// 托盘菜单项 id。和 `MenuEvent::id()` 比对时用字符串字面量（`MenuId: PartialEq<&str>`）。
const MENU_OPEN: &str = "projecty-open";
const MENU_SETTINGS: &str = "projecty-settings";
const MENU_QUIT: &str = "projecty-quit";

/// 托盘图标（macOS：单色模板图，44×44，跟着菜单栏深浅色自动反色）。
/// 生成脚本：`agentd/assets/make-tray-icon.py`。
#[cfg(target_os = "macos")]
const ICON_PNG: &[u8] = include_bytes!("../assets/tray-icon.png");

/// 托盘图标（Windows：彩色 logo，32×32）。**不能复用上面那张** —— 模板图是纯黑字形，
/// Windows 不认「模板」这个概念，深色任务栏上会黑成一片看不见。
/// 生成脚本：`agentd/assets/make-win-icons.sh`（Windows 那三件图标一次生成）。
#[cfg(target_os = "windows")]
const ICON_PNG: &[u8] = include_bytes!("../assets/tray-icon-win.png");

/// 窗口标题栏 + 任务栏按钮的图标（Windows，64×64）。
/// **不复用托盘那张 32×32**：任务栏按钮在 150% 缩放下要 36px，32 放大回去是糊的。
/// ⚠️ 它管的是**正开着的那个窗口**；Explorer 里的 exe、开始菜单快捷方式、手动「固定到任务栏」
///    那几处走的是 exe 资源段里的 `.ico`（`build.rs::embed_windows_icon` 编进去），两枚都要。
/// 生成脚本同 `make-win-icons.sh`。
#[cfg(target_os = "windows")]
const WINDOW_ICON_PNG: &[u8] = include_bytes!("../assets/window-icon-win.png");

/// Dock 图标用的 logo（用户 2026-10-18 指定）。生成脚本：`agentd/assets/make-app-icon.swift`。
/// 内嵌进二进制：进程可能从终端裸跑
/// （没有 .app 上下文，系统只会给默认「exec」图标），运行时用 `setApplicationIconImage` 换上它。
#[cfg(target_os = "macos")]
const APP_ICON_PNG: &[u8] = include_bytes!("../assets/app-icon.png");
/// 右栏内置浏览器的元素拾取探针。**必须注入所有 frame**（`for_main_frame_only=false`）：
/// 右栏浏览器是跨域 iframe，SPA 的 JS 读不到它的 DOM，原生 user script 是唯一通道。
/// 探针在主 frame 里自己 return，只服务子 frame。
const BROWSER_PROBE_JS: &str = include_str!("../assets/browser-probe.js");

/// 生产包里禁掉 WKWebView 的原生右键菜单（2026-11-18 用户报：空白处右键弹出系统菜单，
/// 只有一项 "Reload"，客户看着以为出错）。**只在 release 注入**（`#[cfg(not(debug_assertions))]`）：
/// 本地 `cargo run` 是 debug 构建，wry 此时也开着 `open_devtools`，右键菜单必须留着才能
/// 「检查元素」调试；两者用同一个开关，免得又出现「开发时开不了控制台」。
///   · 捕获阶段 + preventDefault 只吃掉「弹原生菜单」这一默认行为，不拦事件传播 ⇒
///     文件树 / 会话列表自己的 oncontextmenu 菜单照常弹。
///   · 只注入主 frame：右栏内置浏览器（跨域 iframe）里右键仍走 WebKit 默认，复制等可用。
///   · 复制粘贴走 ⌘C/⌘V（install_app_menu）与 Ctrl+C/V，不依赖右键菜单。
#[cfg(not(debug_assertions))]
const CONTEXT_MENU_GUARD_JS: &str = r#"
document.addEventListener('contextmenu', function (e) { e.preventDefault(); }, true);
"#;

/// 应用显示名（用户 2026-10-18：「应用名称应该叫Projecty Agent」），用于应用菜单标题。
/// ⚠️ 只有 macOS 用得到：Windows 没有「应用菜单栏」这套东西（Chromium 自己认 Ctrl+C/V），
///    窗口标题和托盘提示走的是另外两处字面量。
/// ⚠️ Dock 提示条的名字它管不了：实测当前 macOS 上 `CPSSetProcessName` 返回成功但不生效
/// （2026-10-18 python 对照实验实锤），终端裸跑时 Dock 名只能是可执行文件名；
/// 要显示这个名字得走 `install.sh` 装的 .app（CFBundleName/CFBundleDisplayName 已配成它）。
#[cfg(target_os = "macos")]
const APP_NAME: &str = "Projecty Agent";

/// 托盘菜单（和 macOS 的应用菜单）的点击得**回到事件循环里处理**：`muda` 的回调不在事件循环里，
/// 拿不到 `&Window`（窗口的显隐要在事件循环线程上做）。所以用 tao 的「自定义事件」送回来。
enum UserEvent {
    Menu(MenuId),
    /// 另一个实例请我们把窗口弹到前面来（见 `activate`）。
    Show,
    /// 全屏点关闭的接力：系统通知退全屏动画跑完了，把窗口藏掉。
    /// ⚠️ 只有 macOS 会构造（Windows 的全屏没有独立 Space，关窗口直接藏，见 `CloseRequested`）。
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    HideAfterExitFullscreen,
    /// 系统确认的「进入 / 退出全屏」（macOS 的 didEnter / didExit 通知）—— 推给前端，
    /// 替掉前端「窗口尺寸 ≈ 屏幕尺寸」那套判据（外接屏 / 缩放比例不等于 100% 时会猜错，
    /// 生产包踩过：全屏后三色灯让位空着、icon 不归位）。
    /// ⚠️ 只有 macOS 会构造；Windows 的全屏没有系统 Space 通知，仍走前端尺寸兜底。
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    FullscreenChanged(bool),
    /// 有一件事正**等用户答**（确认框 / 问答题刚挂上表）—— 见 `ask_attention`。
    /// 固定用「好了」音色；成没成分音色的是 `RunFinished`。
    Attention,
    /// 一轮执行**有了结果**（成功 / 失败，手动停止不算）—— 见 `run_finished`。
    /// 跟 `Attention` 同一道闸：窗口不在前台才响一声。`ok` = 成没成：
    /// **音色跟着它分两句**，别让跑砸的那轮听着像跑成了。
    RunFinished { ok: bool },
    /// 手动模式的连接收到事件（不自动跑，只提醒）—— 见 `event_heard`。
    /// 跟 `Attention` 同一道闸、同一个音色（事件本体在消息通知面板里，
    /// 拖进输入框 / `@` 引用）。
    EventHeard,
}

/// 事件循环的入口。`/api/activate` 收到请求时靠它把「显示窗口」送回事件循环线程
/// —— 窗口的显隐只能在事件循环线程上做。
static PROXY: OnceLock<EventLoopProxy<UserEvent>> = OnceLock::new();

/// 让**已经跑着的这个**实例把配置窗口弹到前面来。
///
/// 用在「双击第二次」：第二个进程发现端口上已经有 agentd（见 `ui::activate_existing`），
/// 就叫醒它、自己退出 —— 免得两个实例各拉一遍事件、**同一条任务被两个 agent 同时改**。
/// 事件循环还没起来（或已经退了）时 `PROXY` 是空的，那就没人可叫，忽略即可。
pub fn activate() {
    if let Some(proxy) = PROXY.get() {
        let _ = proxy.send_event(UserEvent::Show);
    }
}

/// 有一件事正**等用户答**（确认框 / 问答题刚挂上表）⇒ 窗口不在前台时自己吭一声。
///
/// ⚠️ 为什么在 Rust 侧、不在界面里：用户可能整分钟都不看这个窗口，而 WKWebView 在后台
///    会节流定时器；原生通知我们又用不了（裸二进制没有 bundle id，
///    `UNUserNotificationCenter` 的投递会被系统丢掉，见 `ui-app/src/lib/stores/notify.svelte.ts`）。
///    能用的就剩响一声（Dock 跳到用户点它为止那一下 2026-11-15 用户嫌过度设计，删了）。
/// 事件循环还没起来（GUI 没起 / 单测里）时 `PROXY` 是空的 ⇒ 没人可叫，忽略。
pub fn ask_attention() {
    if let Some(proxy) = PROXY.get() {
        let _ = proxy.send_event(UserEvent::Attention);
    }
}

/// 一轮执行有了结果 ⇒ 窗口不在前台时响一声，跟 `ask_attention` 同一条
/// 「看着就不吵」的规矩。结果本身有左栏橙点和通知列表兜着。
/// 事件循环没起来（`--no-ui` / 单测）时 `PROXY` 是空的 ⇒ 静默跳过。
///
/// `ok` = 这一轮成没成（判据在 `Status::rings_on_finish` 那边，只有 ok / failed 会叫到这里）
/// ⇒ 事件循环里按它挑音色：成了是那声「好了」，跑砸了是另一句更沉的。
pub fn run_finished(ok: bool) {
    if let Some(proxy) = PROXY.get() {
        let _ = proxy.send_event(UserEvent::RunFinished { ok });
    }
}

/// 手动模式的连接收到事件 ⇒ 窗口不在前台时响一声，跟 `run_finished` 同一条
/// 「正看着就不吵」的规矩。事件本体在消息通知面板里。
/// ⚠️ 以前 runner 线程拿到事件**直接出声、不看前台**，人在看着窗口也被吵
///    （2026-11-15 收进这道闸，三个场合从此一条规矩）；`--no-ui`（后台服务）
///    没有窗口、PROXY 为空 ⇒ 静默，跟完成 / 等人答两处一样靠日志兜底。
pub fn event_heard() {
    if let Some(proxy) = PROXY.get() {
        let _ = proxy.send_event(UserEvent::EventHeard);
    }
}

/// 起窗口 + 托盘，然后**占住主线程**（不返回，进程结束才结束）。
///
/// 建窗口 / 内嵌浏览器 / 托盘任意一步失败都返回 `Err`，由调用方决定退路。
pub fn run(url: String) -> anyhow::Result<()> {
    let mut builder = EventLoopBuilder::<UserEvent>::with_user_event();
    let event_loop = builder.build();

    // ⚠️ 不设 Accessory（tao 默认就是 Regular 前台应用）：Accessory（LSUIElement）没有系统菜单栏，
    //    WKWebView 的 ⌘C/⌘V/⌘A 全靠菜单栏派发 ⇒ 设成 Accessory 会让这些快捷键全灭。
    //    改成「窗口显示时 Regular、窗口收起时 Accessory」—— 在下面事件循环里运行时切换。

    let proxy: EventLoopProxy<UserEvent> = event_loop.create_proxy();
    // 登记给 `/api/activate` 用（见 `activate`）。
    let _ = PROXY.set(proxy.clone());
    MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
        // 事件循环已经退了就没人接了，忽略即可。
        let _ = proxy.send_event(UserEvent::Menu(e.id));
    }));

    // ── 窗口（跨平台分支）──
    //
    // macOS：做成「无系统标题栏、三色灯浮在应用内容里」的形态 —— Linear / Raycast /
    // Zed / VSCode-insiders 都是这一套：
    //   · `with_titlebar_transparent(true)` + `with_title_hidden(true)` —
    //     系统标题栏变透明 + 不画标题字；
    //   · `with_fullsize_content_view(true)` — 内容 region 延到整窗（包括原来标题栏那 28pt）；
    //   · `with_movable_by_window_background(true)` — **topbar 拖窗靠它**：WKWebView 不处理
    //     `-webkit-app-region`（那是 Chrome/Electron 的概念），删了它 topbar 也拖不动
    //     （2026-10-21 用户报）。但它同时把整窗内容区也设成拖窗区 ⇒ 文字选中、分割线调栏宽
    //     会被系统抢。⇒ **前端配合**：文字/输入/分割线的 `mousedown` 阻止默认（globals.css
    //     的 `__pyGuard`），系统只在「没被前端吃掉」的 topbar 空白处拖窗。
    //   · 三色灯用 **wry 的** `with_traffic_light_inset`（不是 tao 的）挪进内容 —— wry 自己
    //     会把 `NSWindow.contentView` 换成它的 `WryWebViewParent`，tao 那个 inset 会被覆盖
    //     （wry 注释原话："build() overwrites the window's NSView"）。
    //
    //   前端在 `.plat-mac-projecty` 类下给左栏工具行加 `padding-left: 84px` 给三色灯让位
    //   （三个灯 52px + 边距 ≈ 20px + 安全间隙 ≈ 12px），并把那一行设为 `-webkit-app-region: drag`。
    //
    // Windows：也建**真窗口**（用户 2026-11-03 拍板「Windows 需要应用窗口」），但**保留系统原生
    // 标题栏** —— 要做出 mac 那种「内容顶到窗顶 + 自绘三键」得 `DwmExtendFrameIntoClientArea`
    // 加自己画 min/max/close，tao/wry 都没现成 API，不硬凑。窗口顶部那条原生标题栏就是拖窗区，
    // 所以前端 topbar 的 IPC 拖窗在 Windows 用不上（它本来就只在 `plat-mac-projecty` 下发起）。
    //
    // Linux：不进这个模块（没有真窗口，继续「打开浏览器」）—— wry 在 Linux 要 webkit2gtk 的
    // 系统 dev 库，`scripts/release.sh` 从 macOS 交叉编不出来（见 `Cargo.toml` 的警告）。
    #[cfg(target_os = "macos")]
    let window = {
        WindowBuilder::new()
            .with_title("Projecty Agent")
            .with_inner_size(LogicalSize::new(1440.0, 900.0))
            .with_min_inner_size(LogicalSize::new(960.0, 640.0))
            .with_titlebar_transparent(true)
            .with_title_hidden(true)
            .with_fullsize_content_view(true)
            .build(&event_loop)?
    };
    #[cfg(not(target_os = "macos"))]
    let window = {
        let mut builder = WindowBuilder::new()
            .with_title("Projecty Agent")
            .with_inner_size(LogicalSize::new(1440.0, 900.0))
            .with_min_inner_size(LogicalSize::new(960.0, 640.0));
        // 标题栏那枚 + 任务栏按钮那枚：运行期 `WM_SETICON`。
        // ⚠️ 这跟 exe **资源段**里的 `.ico`（`build.rs::embed_windows_icon`）是两件事：
        //    资源段管 Explorer 里的文件、开始菜单快捷方式、手动「固定到任务栏」；
        //    这里管正开着的这个窗口。少一枚就露一块系统默认图标（2026-11-07 用户两张都撞上了）。
        #[cfg(target_os = "windows")]
        {
            use tao::platform::windows::WindowBuilderExtWindows;
            builder = builder
                .with_window_icon(window_icon())
                .with_taskbar_icon(window_icon());
        }
        builder.build(&event_loop)?
    };

    // 拖窗和外链都要在 IPC 闭包里碰到窗口 ⇒ **两个平台都把窗口放进 `Rc`**（不拆成两份）。
    //
    // macOS 的拖窗（2026-10-21 用户报「点任何地方都拖窗口」）：
    //   WKWebView **不处理** CSS `-webkit-app-region`（那是 Chrome/Electron 的概念），
    //   而 `with_movable_by_window_background(true)` 会把**整窗**都设成系统拖窗区（文字选中、
    //   分割线调栏宽都被抢）。⇒ 正路：webview 加 IPC handler，前端 topbar 的 mousedown 发
    //   `window.ipc.postMessage('projecty-drag')`，这里收到立即 `window.drag_window()`
    //   —— **只在 topbar 拖窗**，内容区完全不拖（也不用 movable_by_…）。
    //   Windows 抓原生标题栏就够了，而前端那句 `postMessage('projecty-drag')` 本来就只在
    //   `plat-mac-projecty` 下才发（见 `app.html`），⇒ 这条分支在 Windows 上不会被触发；
    //   `drag_window()` 在 Windows 也是现成的（tao 发 `WM_NCLBUTTONDOWN`），不值得为它拆两份代码。
    //   ⚠️ `with_ipc_handler` 闭包只要 `Fn + 'static`（不要求 Send/Sync），可以捕获 `Rc<Window>`。
    let window = std::rc::Rc::new(window);
    let window_for_ipc = std::rc::Rc::clone(&window);

    // 界面本身还是那个本地网页（Svelte SPA，构建产物由 `build.rs` 编进二进制、由 axum 发出来）——
    // 这里只是把「谁来显示它」从浏览器换成自己的窗口，页面和那几条接口一行没动。
    // UA 里加 `-projecty/<版本>` 标识：页面 JS 靠它判断「跑在桌面窗口里」
    // （`scheduleExecRepaint` 的强制重排只在 WKWebView 里做，浏览器没那个布局缓存毛病）。
    // ⚠️ 两平台的 UA 底串不一样，这点**有功能性后果**：前端认「桌面 mac 窗口」是
    //    `UA 含 Mac OS X` + `含 -projecty/`（见 `+layout.svelte`），要是 Windows 也套上
    //    Safari 那串，Windows 就会被误染成 mac 形态（三色灯让位、透明标题栏那套增量样式）。
    //
    // macOS 另外带 `traffic_light_inset` —— wry 会拿自己的 `WryWebViewParent` 换掉
    // `NSWindow.contentView`，tao 那个 inset 会被它覆盖，所以要在 wry 这一侧再声明一次
    // （wry 注释：「This method has no effects if the WebView is injected via build_as_child()」，
    // 我们这里就是 build 不是 child，正合适）。inset (14, 14) 摆横向（灯区右缘 ≈64，
    // 左栏 `.left-tools` 让位 84px 对得上）。⚠️ y 挪不动灯：wry/tao 的 inset **只挪灯的 x、
    // y 只撑标题栏容器高、不挪灯的 y**。灯的垂直对齐要靠自己 `setFrameOrigin`
    // （`center_traffic_lights`，2026-10-21 起**暂未启用**，见事件循环）。
    // 编辑动作 macOS 交给 AppKit 的 responder chain（见 `install_app_menu`），Windows 交给
    // Chromium 自己认的 Ctrl+C/V —— 那边不需要装任何菜单。
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut wv = WebViewBuilder::new()
        .with_url(&url)
        .with_user_agent(&format!(
            "{} -projecty/{}",
            default_ua(),
            crate::version::VERSION
        ))
        // 元素拾取探针要进**所有 frame**（右栏内置浏览器是跨域 iframe）。wry 在 Windows 上
        // 本来就无视 `for_main_frame_only`、恒注入子 frame（`with_initialization_script_for_main_only`
        // 的文档原话），正好和我们要的一致的。
        .with_initialization_script_for_main_only(BROWSER_PROBE_JS, false);
    // 原生右键菜单拦截：只进 release 包。debug 构建（cargo run）不注入 ⇒ 右键菜单在，
    // 配合 wry debug 下开着的 open_devtools，「检查元素」能开控制台。理由见常量定义处。
    #[cfg(not(debug_assertions))]
    {
        wv = wv.with_initialization_script_for_main_only(CONTEXT_MENU_GUARD_JS, true);
    }
    #[cfg(target_os = "macos")]
    {
        wv = wv.with_traffic_light_inset(tao::dpi::LogicalPosition::new(14.0, 14.0));
    }
    let webview = wv
        .with_ipc_handler(move |req| {
            let body = req.body();
            if body == "projecty-drag" {
                // 前端 topbar mousedown 刚发生 ⇒ 此刻调 drag_window 才有效（tao 文档：必须
                // 紧接鼠标按下）。拖不动也只是这一次没反应，不影响别的。
                let _ = window_for_ipc.drag_window();
            } else if let Some(url) = body.strip_prefix(OPEN_URL_IPC) {
                // 外部链接（见 app.html 的捕获阶段 click 守卫）：**永远不在这个窗口里导航**，
                // 交给系统默认浏览器 / 邮件。scheme 白名单在 `open_external_link` 里再验一遍。
                if crate::ui::open_external_link(url) {
                    tracing::info!(url = %url, "外部链接交给系统默认程序打开");
                } else {
                    tracing::warn!(url = %url, "拒绝打开：不认识的链接 scheme");
                }
            }
        })
        // 兜底二：`window.open` / `target="_blank"` 走的是「新窗口请求」，不是上面的 click。
        // **一律不开新 webview**（那等于又一个能把应用顶掉、还脱离管理的窗口），改用系统浏览器。
        // 这一条对 iframe 里的 window.open 同样生效，且不影响 iframe 自己加载页面。
        .with_new_window_req_handler(|url, _features| {
            if crate::ui::open_external_link(&url) {
                tracing::info!(url = %url, "新窗口请求改为系统浏览器打开");
            }
            wry::NewWindowResponse::Deny
        })
        .build(window.as_ref())?;

    // ⚠️ 菜单**不能在这里装**：NSApplication 完成启动时会把 mainMenu 重置成默认空菜单，
    //    启动前装的会被顶掉（⌘V / ⌘A 等所有菜单快捷键全灭）。挪到事件循环的
    //    `NewEvents(Init)`（applicationDidFinishLaunching 完成后的第一个事件）里装。
    //    窗口激活同理 —— 从终端启动时本应用不是活跃应用，菜单栏切不过来快捷键就到不了。
    let menu = Menu::with_items(&[
        &MenuItem::with_id(MENU_OPEN, "打开主界面", true, None),
        &MenuItem::with_id(MENU_SETTINGS, "设置…", true, None),
        &PredefinedMenuItem::separator(),
        &MenuItem::with_id(MENU_QUIT, "退出", true, None),
    ])?;
    // 托盘：图标画法两平台不同（macOS 单色模板图跟着菜单栏反色 / Windows 彩色 logo，
    // 深色任务栏上纯黑字形会看不见 —— 见 `ICON_PNG` 那两份常量），`with_icon_templated`
    // 本身也是 macOS 专属 API。除此之外（菜单、tooltip、点击回报）两平台走同一条。
    let icon = tray_icon()?;
    #[cfg(target_os = "macos")]
    let _tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_icon_templated(icon)
        .with_tooltip("Projecty Agent")
        .build()?;
    #[cfg(not(target_os = "macos"))]
    let _tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_icon(icon)
        .with_tooltip("Projecty Agent")
        .build()?;
    tracing::info!("窗口与托盘图标就绪（关窗口 = 最小化，退出在托盘图标里）");

    let mut init_done = false;
    // 「全屏点关闭」的接力：**退全屏是异步动画**（系统 `toggleFullScreen:`），
    // 不能立刻 `set_visible(false)`（动画没跑完就藏，那个全屏 Space 还在晾着）。
    // tao 没把 `windowDidExitFullScreen` 暴露成公共 Event ⇒ 自己挂 NSNotificationCenter：
    // 全屏点关只「置标志 + 退全屏」，等系统通知动画跑完了再把窗口藏掉
    // —— 跟原生 Safari 全屏点红灯「先退回再关」一致。
    // 同一个观察者也负责把「进 / 出全屏」推给前端（替掉前端的尺寸猜测，见
    // `install_fullscreen_observers` 的注释）。
    // ⚠️ 只有 macOS 需要这套：Windows 的全屏就是「无边框铺满」，没有独立 Space，藏掉即可。
    #[cfg(target_os = "macos")]
    let hide_after_exit_fullscreen = std::rc::Rc::new(std::cell::Cell::new(false));
    #[cfg(target_os = "macos")]
    let hide_flag_for_notification = std::rc::Rc::clone(&hide_after_exit_fullscreen);
    #[cfg(target_os = "macos")]
    let _fullscreen_observers = unsafe {
        install_fullscreen_observers(window.ns_window(), move |entering: bool| {
            // 通知回调不在事件循环线程，拿不到 `&Window` / `&WebView` ⇒ 一律发自定义事件回去。
            if let Some(proxy) = PROXY.get() {
                // 退全屏动画真的跑完了：关窗接力（若标志置着），跟是否推前端状态无关。
                if !entering && hide_flag_for_notification.get() {
                    hide_flag_for_notification.set(false);
                    let _ = proxy.send_event(UserEvent::HideAfterExitFullscreen);
                }
                let _ = proxy.send_event(UserEvent::FullscreenChanged(entering));
            }
        })
    };
    event_loop.run(move |event, target, control_flow| {
        // 没活就睡，别空转烧 CPU。
        *control_flow = ControlFlow::Wait;
        if !init_done && matches!(event, Event::NewEvents(tao::event::StartCause::Init)) {
            // 第一次进事件循环 = 系统侧的启动已经跑完（macOS：`applicationDidFinishLaunching`
            // 之后，此时装菜单不会被 NSApplication 重置顶掉；Dock 图标同理）。
            #[cfg(target_os = "macos")]
            {
                if let Err(e) = install_app_menu() {
                    tracing::warn!("安装应用菜单栏失败（⌘ 快捷键将不可用）：{e}");
                }
                set_dock_identity();
                // 三色灯垂直挪到跟顶行 icon 居中对齐（wry 的 inset 只挪 x 不挪 y，得自己挪）。
                // 日志会打出 superview 高 + 每个灯的 frame —— 第一次跑从 `~/.projecty/agentd.log`
                // 读出来校准 `TARGET_CENTER_FROM_TOP`。
                use tao::platform::macos::WindowExtMacOS;
                unsafe { center_traffic_lights(window.ns_window()) };
            }
            // 从终端 / 开机自启拉起来时本进程不是前台程序 ⇒ 主动把自己拉到最前。
            raise(target, window.as_ref());
            init_done = true;
        }
        match event {
            // ⚠️ 关窗口 = 最小化，**不是退出**：藏起来，事件循环照常跑、活照常接。
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                // ⚠️ **macOS 全屏时得先退出全屏再藏**：全屏是给这个窗口单独开了一个 Space
                //    （虚拟桌面），直接 `set_visible(false)` 只藏窗口、**那个全屏 Space 还在**，
                //    系统不知道要收回它 ⇒ 用户被晾在一个「没有窗口的全屏黑 Space」里出不来
                //    （2026-10-22 用户：「全屏点关闭，整个屏幕一直黑，点 Dock 才回来」）。
                //    `set_fullscreen(None)` 走系统原生 `toggleFullScreen:`（带过渡动画），
                //    对齐 Safari/备忘录全屏点红灯的行为 —— 先平滑退回普通窗口、再最小化。
                #[cfg(target_os = "macos")]
                if window.fullscreen().is_some() {
                    // 异步动画：置标志，等系统「退全屏完成」通知到了再把窗口藏掉。
                    hide_after_exit_fullscreen.set(true);
                    window.set_fullscreen(None);
                } else {
                    window.set_visible(false);
                }
                // Windows 的全屏只是「无边框铺满工作区」，没有独立 Space ⇒ 直接藏。
                #[cfg(not(target_os = "macos"))]
                window.set_visible(false);
                // 窗口收起 ⇒ macOS **保持 Regular**：Dock 图标常驻，点它随时把窗口拉回来
                // （2026-10-21 用户：「点关闭为什么 dock 图标不见了」—— 之前退成 Accessory 去 Dock
                //    是「菜单栏应用」惯例，但用户要的是关窗后还能从 Dock 一眼找到它、点回来）。
                //    键盘快捷键：无窗时本就没焦点用不上；窗口一拉回（Reopen / 托盘）焦点回来即可用。
                //    ⚠️ 不再退 Accessory —— 那会让 Dock 图标消失。
            }
            // 点了 Dock 图标（`applicationShouldHandleReopen`）：窗口正藏着 ⇒ 拉回来。
            // 保持 Regular 后系统不会自动重开窗口，得自己监听这个事件（Windows 不会发这条）。
            Event::Reopen { .. } => raise(target, window.as_ref()),
            // 回到前台了（从别的程序切回来、或点了 Dock 图标）⇒ 手扯一次配置。
            // 配置文件是用户在外面手改的话（设置里那个「打开配置文件」），这一下才会生效。
            Event::WindowEvent {
                event: WindowEvent::Focused(true),
                ..
            } => {
                crate::signal_config_reload();
            }
            // ⚠️ 窗口尺寸变了（含全屏进出）⇒ macOS 会把三色灯重置回默认位，得重新挪。
            // 2026-10-21 用户：「全屏再取消全屏，三色灯又偏上了」。启动那次不够，resize 后补一刀。
            Event::WindowEvent {
                event: WindowEvent::Resized(_),
                ..
            } => {
                #[cfg(target_os = "macos")]
                {
                    use tao::platform::macos::WindowExtMacOS;
                    unsafe { center_traffic_lights(window.ns_window()) };
                }
            }
            // 只有 macOS 会发这条（退全屏动画完成的通知）；Windows 上这个分支不会被走到。
            Event::UserEvent(UserEvent::HideAfterExitFullscreen) => {
                // 退全屏动画**真的跑完了**（系统通知，不是 Resized 那种中段信号）⇒ 把窗口藏掉。
                tracing::info!("全屏关闭：退出全屏动画完成，隐藏窗口");
                window.set_visible(false);
            }
            // 系统确认的全屏状态变化 ⇒ 推给前端，替掉它那套尺寸猜测。
            // 前端把「证据等级」写进全局 setter：系统信号 > 尺寸兜底，外接屏 / 缩放下也对。
            Event::UserEvent(UserEvent::FullscreenChanged(entering)) => {
                if let Err(e) = webview.evaluate_script(&format!(
                    "window.__projectySetFullscreen && window.__projectySetFullscreen({entering});"
                )) {
                    tracing::warn!("把全屏状态推给前端失败：{e}");
                }
            }
            // 另一个实例请我们把窗口弹回来（`/api/activate` ⇒ `activate()`）。
            Event::UserEvent(UserEvent::Show) => {
                raise(target, window.as_ref());
                // 窗口正在被拉到最前 ⇒ 同样手扯一次配置。
                crate::signal_config_reload();
            }
            Event::UserEvent(UserEvent::Attention) => {
                // 用户正看着这个窗口 ⇒ 别吵：卡片就在他眼前，缺的是注意力不是提示音。
                if !window.is_focused() {
                    crate::runner::play_notify_sound(crate::runner::Tone::Done);
                }
            }
            Event::UserEvent(UserEvent::RunFinished { ok }) => {
                // 同一条规矩：正看着窗口就不响。
                // ⚠️ 音色跟成败走：跑砸了还响「好了」那一声，等于把最该被注意的那轮
                //    混进「又成了」，用户根本分不出来（2026-11-14 用户提出）。
                if !window.is_focused() {
                    let tone = if ok {
                        crate::runner::Tone::Done
                    } else {
                        crate::runner::Tone::Failed
                    };
                    crate::runner::play_notify_sound(tone);
                }
            }
            Event::UserEvent(UserEvent::EventHeard) => {
                // 同 `Attention`：正看着窗口就不响（消息通知面板是事件的主展示位）。
                if !window.is_focused() {
                    crate::runner::play_notify_sound(crate::runner::Tone::Done);
                }
            }
            // 托盘菜单 / 应用菜单点下来的项。
            Event::UserEvent(UserEvent::Menu(id)) => match id.as_ref() {
                MENU_OPEN => raise(target, window.as_ref()),
                MENU_SETTINGS => {
                    // 先把窗口弹到前面（跟「打开主界面」一样），再让前端把设置浮层打开。
                    raise(target, window.as_ref());
                    // 前端 `settings.svelte.ts` 挂在 `window.__projectyOpenSettings` 上（见那里）。
                    if let Err(e) = webview.evaluate_script(
                        "window.__projectyOpenSettings && window.__projectyOpenSettings();",
                    ) {
                        tracing::warn!("托盘「设置…」调前端打开设置浮层失败：{e}");
                    }
                }
                MENU_QUIT => {
                    tracing::info!("从托盘退出，停止接活");
                    // 游标是「每收到一条事件就落盘」的（`runner::write_cursor`），
                    // 所以这里直接退不会丢进度。
                    std::process::exit(0);
                }
                _ => {}
            },
            _ => {}
        }
    })
}

/// 把窗口拉到用户眼前 —— 托盘「打开主界面」、Dock 重开、`/api/activate` 三条路共用这一份。
///
/// ⚠️ 窗口的显隐只能在**事件循环线程**上做 ⇒ 调用方都得在 `event_loop.run` 的闭包里，
/// 并把 `target` 递进来。
fn raise(target: &EventLoopWindowTarget<UserEvent>, window: &Window) {
    // macOS：切成前台应用（Dock 图标 + 系统菜单栏回来了，⌘ 快捷键才走得到网页）。
    #[cfg(target_os = "macos")]
    target.set_activation_policy_at_runtime(ActivationPolicy::Regular);
    // Windows 没有「前台应用 / Dock 图标」这套概念，显示 + 聚焦就是全部。
    #[cfg(not(target_os = "macos"))]
    let _ = target;
    window.set_visible(true);
    window.set_focus();
}

/// 浏览器默认 UA 的近似值 —— 只用于「在后面挂 `-projecty/<版本>`」的场景，精确值无所谓。
///
/// ⚠️ 两个内核都是**整串替换**我们给的 UA（不是追加），所以底串要抄得像那个平台自己的：
///    前端靠「UA 里有 `Mac OS X`」+「有 `-projecty/`」判定 mac 桌面窗口（见 `+layout.svelte`），
///    Windows 要是套上这串 Safari UA，就会被误染成 mac 形态（透明标题栏那套增量样式）。
#[cfg(target_os = "macos")]
fn default_ua() -> String {
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.6 Safari/605.1.15".into()
}

#[cfg(target_os = "windows")]
fn default_ua() -> String {
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0".into()
}

/// Dock 图标（主线程，NSApplication 启动完成后调用）。
///
/// 从终端裸跑时这个进程**不在任何 .app 里**，macOS 只会给默认的「exec」终端图标，
/// 所以运行时用 `setApplicationIconImage`（公开 API，任何进程都能换自己的 Dock 图标）换上 logo。
/// 名字不在这里设：`CPSSetProcessName` 在当前 macOS 上已失效（返回 0 但名字不变，
/// 2026-10-18 python 对照实验实锤），Dock 提示条的名字只能靠 .app 的 CFBundleName。
/// 从 .app 双击进来时 Bundle 信息本来就在，再设一遍图标结果一致、无副作用。
#[cfg(target_os = "macos")]
fn set_dock_identity() {
    use objc2::AnyThread;
    use objc2_app_kit::NSImage;
    use objc2_foundation::{MainThreadMarker, NSData};

    let mtm = unsafe { MainThreadMarker::new_unchecked() };
    let app = objc2_app_kit::NSApplication::sharedApplication(mtm);

    let data = NSData::with_bytes(APP_ICON_PNG);
    match NSImage::initWithData(NSImage::alloc(), &data) {
        Some(image) => unsafe { app.setApplicationIconImage(Some(&image)) },
        None => tracing::warn!("内嵌 logo 不是合法图片，Dock 图标保持默认"),
    }
}

/// 把三色灯**垂直**挪到跟顶行 icon 居中对齐。
///
/// 为什么不能靠 `traffic_light_inset` 的 y：wry/tao 的 `inset_traffic_lights` 只挪灯的 **x**，
/// y 只用来撑标题栏容器高度，**灯的 y 永远贴标题栏顶**（2026-10-21 实测：inset y 14→17 灯心只动 1px，
/// 用户：「三色灯依然没有和 icon 垂直对齐」）。要真正挪 y 得自己 `setFrameOrigin`。
///
/// 顶行高 40px、icon 中心 y≈23（用户截图实测，不是 20），灯高 12px ⇒ 要让灯心也对到 23，
/// 灯 top 应该是 17（距窗顶）。macOS 灯 frame 的 origin.y 是**自底向上**的（窗顶在 contentView 高处），
/// 所以逐个读出灯当前 frame，把 origin.y 调成「窗顶往下 17px」对应的值。
#[cfg(target_os = "macos")]
unsafe fn center_traffic_lights(ns_window: *mut std::ffi::c_void) {
    use objc2_app_kit::{NSWindow, NSWindowButton};

    let window: &NSWindow = unsafe { &*(ns_window as *const NSWindow) };
    // 目标：灯心距窗顶 **20px**（40px 顶行的 icon 垂直中心）。2026-10-21 日志实测：灯 superview
    // 高 30、灯 h16、原 y6（灯心 14）；之前用 23 是从「截图顶部不是窗顶 0」的图里量的、偏大 3px，
    // 挪完灯偏下（用户：「三色灯有点偏下了」）。40px 行 icon 居中就是 20，对到 20。
    const TARGET_CENTER_FROM_TOP: f64 = 20.0;
    for btn_kind in [
        NSWindowButton::CloseButton,
        NSWindowButton::MiniaturizeButton,
        NSWindowButton::ZoomButton,
    ] {
        let Some(btn) = window.standardWindowButton(btn_kind) else {
            continue;
        };
        let frame = objc2_app_kit::NSView::frame(&btn);
        // 灯当前中心（自底向上坐标）：origin.y + height/2。
        // 窗顶在 superview 的 maxY；「距窗顶 23px」对应的 origin.y = superview 高 − 23 − 灯高/2 …
        // 但 superview（标题栏容器）高度本身被 inset 撑过、不是定值。更稳：直接读 superview 的 bounds 高。
        let Some(superview) = (unsafe { objc2_app_kit::NSView::superview(&btn) }) else {
            continue;
        };
        let sb = objc2_app_kit::NSView::bounds(&superview);
        // superview 顶 = 标题栏容器顶 = 窗顶（标题栏容器贴窗顶）。灯心要到「容器顶往下 23px」：
        // origin.y = 容器高 − 23 − 灯高/2。
        let new_y = sb.size.height - TARGET_CENTER_FROM_TOP - frame.size.height / 2.0;
        tracing::info!(
            "center_traffic_lights: kind={:?} superview高={:.1} 灯frame=(x{:.1} y{:.1} w{:.1} h{:.1}) ⇒ 新y={:.1}",
            btn_kind,
            sb.size.height,
            frame.origin.x,
            frame.origin.y,
            frame.size.width,
            frame.size.height,
            new_y
        );
        let mut origin = frame.origin;
        origin.y = new_y;
        objc2_app_kit::NSView::setFrameOrigin(&btn, origin);
    }
}

/// 挂 macOS 的全屏状态观察者：`didEnter` / `didExit` 各一个，回调参数是「现在是否全屏」。
///
/// 为什么要这两个而不是让前端猜尺寸：前端原来用 `innerWidth ≈ screen.width` 判全屏，
/// 客户机外接显示器 / 缩放不等于 100% 时 `screen` 报主屏、`inner` 报窗口所在屏，等式不成立
/// ⇒ 全屏后三色灯让位的 84px 空着、icon 不归位（2026-11-18 生产包反馈，本地 debug 单屏复现不出）。
/// 这两个通知是系统明确说「动画跑完、状态已落定」，是权威信号。
///
/// 同时保留原 `NSWindowDidExitFullScreenNotification` 的用法：退全屏动画**真的跑完**才
/// `set_visible(false)`，才不会把用户晾在「没窗口的全屏黑 Space」里（2026-10-22 用户报过）。
/// 为什么不用 `Resized`：那是「尺寸开始变化」的中段信号，此刻窗口可能还在全屏 Space 里。
///
/// 返回两个 observer token —— 必须在事件循环里一直持有，掉了就收不到通知。
#[cfg(target_os = "macos")]
unsafe fn install_fullscreen_observers(
    ns_window: *mut std::ffi::c_void,
    callback: impl Fn(bool) + 'static,
) -> (
    objc2::rc::Retained<objc2::runtime::ProtocolObject<dyn objc2_foundation::NSObjectProtocol>>,
    objc2::rc::Retained<objc2::runtime::ProtocolObject<dyn objc2_foundation::NSObjectProtocol>>,
) {
    use objc2_app_kit::{
        NSWindow, NSWindowDidEnterFullScreenNotification, NSWindowDidExitFullScreenNotification,
    };
    use objc2_foundation::NSNotificationCenter;

    let window: &NSWindow = unsafe { &*(ns_window as *const NSWindow) };
    let center = NSNotificationCenter::defaultCenter();
    // `StackBlock::new` 要 `Clone`，但 `impl Fn(bool)` 不保证 ⇒ 包一层 Rc，两个通知共用。
    let callback = std::rc::Rc::new(callback);
    let observe = |name: &objc2_foundation::NSNotificationName, entering: bool| {
        let cb = std::rc::Rc::clone(&callback);
        let block = block2::StackBlock::new(
            move |_notif: std::ptr::NonNull<objc2_foundation::NSNotification>| {
                cb(entering);
            },
        );
        let block = block.copy();
        unsafe {
            center.addObserverForName_object_queue_usingBlock(
                Some(name),
                Some(window),
                None,
                &block,
            )
        }
    };
    // extern static 的读取要显式 unsafe（2024 edition 起）。
    (
        observe(unsafe { NSWindowDidEnterFullScreenNotification }, true),
        observe(unsafe { NSWindowDidExitFullScreenNotification }, false),
    )
}

/// 给 NSApp 装一个最小菜单栏。
///
/// 存在的唯一理由：**没有「编辑」菜单，WKWebView 里的 ⌘C / ⌘V / ⌘A 全都不好使**，
/// 而配置界面第一件事就是让用户粘贴 API Key。
/// Windows / Linux **不装**：Chromium 自己认 Ctrl+C/V，那套「快捷键由菜单栏驱动」是 AppKit 的机制。
#[cfg(target_os = "macos")]
fn install_app_menu() -> anyhow::Result<()> {
    let app = Submenu::with_items(
        APP_NAME,
        true,
        &[
            &PredefinedMenuItem::about(None, None),
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::hide(None),
            &PredefinedMenuItem::hide_others(None),
            &PredefinedMenuItem::separator(),
            // 用系统的 `quit`（自带 ⌘Q）。它不走上面那个「退出」菜单项，
            // 但两者结果一样：进程结束。游标已经落盘，不存在丢进度。
            &PredefinedMenuItem::quit(None),
        ],
    )?;
    // ⚠️ 「编辑」子菜单**不用 muda 建**，全部交给 `install_edit_menu`（裸 objc）。
    //    原因见那个函数的注释：muda 的两种菜单项都缺一半（一个没快捷键、一个有快捷键但
    //    action 是自定义的没人响应）。
    let menu = Menu::with_items(&[&app])?;
    install_edit_menu(&menu);
    menu.init_for_nsapp();
    // ⚠️ 不能让它 drop：`Drop for Menu` 会调 `PlatformMenu::destroy`，那个函数发现自己是
    //    `NSApp.mainMenu` 就把主菜单设回 None —— 菜单栏整个消失（连 ⌘ 一起没）。
    //    菜单栏本来就要活到进程结束，直接 leak。
    std::mem::forget(menu);
    Ok(())
}

/// 往主菜单栏挂一个「编辑」子菜单，7 项全是**标准编辑动作**。
///
/// 每一项都满足三个条件，缺一个 ⌘ 快捷键就用不了：
///   1. `action` = 标准 selector（`copy:` / `paste:` / `cut:` / `selectAll:` / `undo:` / `redo:`）
///   2. `target` = nil ⇒ AppKit 沿 responder chain 找响应者（WKWebView 内部的 `WKContentView`
///      实现了这些，**原生执行**：富文本、图片、撤销栈全是系统行为，页面 JS 一行不掺和）
///   3. `keyEquivalent` = `"c"` / `"v"` / … + `NSEventModifierFlagCommand` ⇒ 键盘 ⌘ 由**菜单**
///      匹配后触发 action
///
/// ⚠️ 第 3 条是 macOS 的硬机制：编辑快捷键**由菜单栏的 key equivalent 驱动**，不是 WebView
///    自己处理的（Safari 也是因为有「编辑」菜单才支持 ⌘C）。所以「菜单项不绑快捷键、键盘交给
///    WebKit」是错的 —— 2026-10-19 实测：鼠标点菜单能用、键盘全灭。
///
/// ⚠️ 为什么不用 muda 的两种现成项（都试过）：
///    · `PredefinedMenuItem::copy()` → selector 对、target=nil，但**没有 accelerator 参数**
///      （`muda-0.21.2/src/items/predefined.rs:69`），生成的 `NSMenuItem.keyEquivalent` 是空串
///      ⇒ 菜单能点、⌘C 匹配不上；
///    · `MenuItem::with_id(…, Some(Accelerator))` → 有 ⌘C，但 action 是 `customAction:`，
///      responder chain 上没人实现 ⇒ 按键被菜单吃掉、什么也不发生（「⌘ 全灭」的真身）。
///    自己建 NSMenuItem 才能同时拿到这三条。
#[cfg(target_os = "macos")]
fn install_edit_menu(menu: &Menu) {
    use objc2::runtime::{AnyObject, Sel};
    use objc2::{MainThreadOnly, sel};
    use objc2_app_kit::{NSEventModifierFlags, NSMenu, NSMenuItem};
    use objc2_foundation::{MainThreadMarker, NSString};
    use tray_icon::menu::ContextMenu;

    let mtm = unsafe { MainThreadMarker::new_unchecked() };
    // muda 的顶层 `Menu` 在 `new()` 时就建好了 NSMenu（`PlatformMenu::new`），指针恒有效。
    let main: &NSMenu = unsafe { &*(menu.ns_menu() as *mut NSMenu) };

    let edit = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("编辑"));
    // 和 muda 顶层菜单保持一致（`PlatformMenu::new` 里也是关的）：不交给 AppKit 自动
    // 启用/禁用，否则它会按「当前有没有响应者」把项灰掉，灰掉的项连快捷键都不响应。
    edit.setAutoenablesItems(false);

    fn add(menu: &NSMenu, mtm: MainThreadMarker, title: &str, action: Sel, key: &str, shift: bool) {
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(title),
                Some(action),
                &NSString::from_str(key),
            )
        };
        let mut mask = NSEventModifierFlags::Command;
        if shift {
            mask |= NSEventModifierFlags::Shift;
        }
        unsafe {
            // target=nil ⇒ 走 responder chain，别设成任何具体对象。
            item.setTarget(None::<&AnyObject>);
            item.setKeyEquivalentModifierMask(mask);
            menu.addItem(&item);
        }
    }

    add(&edit, mtm, "撤销", sel!(undo:), "z", false);
    add(&edit, mtm, "重做", sel!(redo:), "z", true);
    edit.addItem(&NSMenuItem::separatorItem(mtm));
    add(&edit, mtm, "剪切", sel!(cut:), "x", false);
    add(&edit, mtm, "复制", sel!(copy:), "c", false);
    add(&edit, mtm, "粘贴", sel!(paste:), "v", false);
    add(&edit, mtm, "全选", sel!(selectAll:), "a", false);

    // 子菜单挂进主菜单栏（排在 App 菜单后面）。
    let edit_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str("编辑"),
            None,
            &NSString::from_str(""),
        )
    };
    edit_item.setSubmenu(Some(&edit));
    main.addItem(&edit_item);
}

/// 解内嵌的托盘图标（`ICON_PNG` 按平台各一张，见那两个常量）。
fn tray_icon() -> anyhow::Result<Icon> {
    let (buf, w, h) = rgba(ICON_PNG)?;
    Icon::from_rgba(buf, w, h).map_err(|e| anyhow::anyhow!("托盘图标不合法：{e:?}"))
}

/// 内嵌 PNG → 裸 RGBA 字节 + 宽高。托盘、Windows 的窗口/任务栏图标、资产自检三处共用。
///
/// ⚠️ 必须是 **8 位 RGBA**：`Icon::from_rgba` 要的就是裸 RGBA 字节，
///    颜色类型不对会解出一片错位的花屏（而不是报错），所以这里显式校验。
fn rgba(png: &[u8]) -> anyhow::Result<(Vec<u8>, u32, u32)> {
    // `png::Decoder` 要 `BufRead + Seek` —— 内嵌的 `&[u8]` 只能读不能跳，套个 Cursor。
    let mut reader = png::Decoder::new(std::io::Cursor::new(png)).read_info()?;
    let mut buf = vec![
        0u8;
        reader
            .output_buffer_size()
            .ok_or_else(|| anyhow::anyhow!("图标尺寸异常"))?
    ];
    let info = reader.next_frame(&mut buf)?;
    anyhow::ensure!(
        info.color_type == png::ColorType::Rgba && info.bit_depth == png::BitDepth::Eight,
        "图标必须是 8 位 RGBA 的 PNG —— 跑 agentd/assets/make-tray-icon.py|.sh、\
         make-win-icons.sh 重新生成"
    );
    buf.truncate(info.buffer_size());
    Ok((buf, info.width, info.height))
}

/// Windows 的窗口图标（标题栏那枚 + 任务栏按钮那枚，同一个图）。
///
/// 解不出来只 warn 后继续：没图标难看，但不该为此把整个桌面窗口关掉
/// （`run()` 返 `Err` 等于退回「打开浏览器」，那是更大的退化）。真出问题用户一眼就看见
/// 任务栏还是系统默认图，日志里那句是给他解释「为什么」。
#[cfg(target_os = "windows")]
fn window_icon() -> Option<tao::window::Icon> {
    let built = rgba(WINDOW_ICON_PNG).and_then(|(buf, w, h)| {
        tao::window::Icon::from_rgba(buf, w, h).map_err(|e| anyhow::anyhow!("图标不合法：{e:?}"))
    });
    match built {
        Ok(icon) => Some(icon),
        Err(e) => {
            // 不为一张图把桌面窗口关掉（`run()` 返 `Err` = 退回「打开浏览器」，那是更大的退化）。
            tracing::warn!("窗口/任务栏图标没换上，还是系统默认那张：{e}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 内嵌的图标 PNG 全都得是 **8 位 RGBA**、边长 ≥16。
    ///
    /// 颜色类型不对时 `png` **不报错**，解出来是一片错位的花屏（Windows 那两张由 `sips` 生成，
    /// 最容易在这点上翻车）⇒ 颜色校验放在 `rgba` 里，这里再补一刀边长。
    /// mac 上跑这条测试顺带把 Windows 那两张也验了（文件在仓库里，`include_bytes!` 拿得到）。
    #[test]
    fn every_embedded_icon_is_8bit_rgba() {
        for (what, bytes) in [
            ("macOS 托盘模板图", ICON_PNG),
            (
                "Windows 托盘彩色 logo",
                include_bytes!("../assets/tray-icon-win.png"),
            ),
            (
                "Windows 窗口/任务栏",
                include_bytes!("../assets/window-icon-win.png"),
            ),
        ] {
            rgba(bytes).unwrap_or_else(|e| panic!("{what} 不合法：{e}"));
            // 走和生产代码同一条 API 拿到宽高（`next_frame` 回的是 `OutputInfo`）。
            let mut reader = png::Decoder::new(std::io::Cursor::new(bytes))
                .read_info()
                .unwrap_or_else(|e| panic!("{what} 读不出 PNG 头：{e}"));
            let mut buf = vec![0u8; reader.output_buffer_size().expect("读不出缓冲大小")];
            let info = reader
                .next_frame(&mut buf)
                .unwrap_or_else(|e| panic!("{what} 解不出像素：{e}"));
            assert!(
                info.width >= 16 && info.height >= 16,
                "{what} 边长太小：{}×{}",
                info.width,
                info.height
            );
        }
    }

    /// **exe 里那枚图标**（Explorer、快捷方式、固定到任务栏用的）结构得对。
    ///
    /// 它是 `build.rs` 拿 `assets/app-icon.ico` 过 windres 编进资源段的，链接期只认「能不能编」，
    /// 里面的偏移写歪了照样链得过 —— 到用户机器上才变成一张坏图标。这里按 ICO 的字节口径
    /// 逐条核：条目指向的位置真是一个 PNG，且那个 PNG 的宽高和条目声明的一致（256 写成 0）。
    #[test]
    fn exe_icon_resource_matches_its_entries() {
        let ico = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/assets/app-icon.ico"
        ))
        .expect("缺 assets/app-icon.ico —— 跑 agentd/assets/make-win-icons.sh");
        let slice = |i: usize, n: usize| -> &[u8] {
            ico.get(i..i + n)
                .unwrap_or_else(|| panic!("ICO 只有 {} 字节，读不到第 {i}", ico.len()))
        };
        let le16 = |i: usize| u16::from_le_bytes(slice(i, 2).try_into().unwrap()) as usize;
        let le32 = |i: usize| u32::from_le_bytes(slice(i, 4).try_into().unwrap()) as usize;
        let side = |raw: u8| if raw == 0 { 256 } else { raw as usize };
        assert_eq!(le16(0), 0, "ICO 保留字段必须是 0");
        assert_eq!(le16(2), 1, "ICO 类型必须是 1（图标）");
        let count = le16(4);
        // 少了尺寸档，Explorer 会在不认识的档位上退化成默认图标。
        assert!(count >= 5, "ICO 里只有 {count} 张，太小（要 16/24/32/48/…）");
        for i in 0..count {
            let e = 6 + 16 * i;
            let (w, h) = (side(slice(e, 1)[0]), side(slice(e + 1, 1)[0]));
            let (len, off) = (le32(e + 8), le32(e + 12));
            assert_eq!(
                slice(off, 8),
                b"\x89PNG\r\n\x1a\n",
                "第 {i} 条（{w}×{h}）指向的位置不是 PNG 头"
            );
            let iw = u32::from_be_bytes(slice(off + 16, 4).try_into().unwrap()) as usize;
            let ih = u32::from_be_bytes(slice(off + 20, 4).try_into().unwrap()) as usize;
            assert_eq!((iw, ih), (w, h), "第 {i} 条声明 {w}×{h}，PNG 实际 {iw}×{ih}");
            assert!(off + len <= ico.len(), "第 {i} 条越界");
        }
    }
}
