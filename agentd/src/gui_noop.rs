//! 无窗口平台（Linux）的 `gui` 替身 —— 由 `main.rs` 用 `#[path]` 挂成 `gui` 模块。
//!
//! 真 `gui.rs` 只在 macOS / Windows 编（那边要 webkit2gtk / WebView2，Linux 交叉编不出来）。
//! 但通知函数（`run_finished` / `ask_attention` / `event_heard`）在 `runner` / `status` 层是
//! **裸调用**的：Linux 上没有窗口可响，本就该是空操作，模块却不能整个消失。
//! 挂这份 no-op 过去，`crate::gui::xxx()` 一行都不用带 cfg，以后新增调用也不会再炸
//! （2026-11-17：三处裸调用让 linux-amd64 交叉编报 E0433）。
//!
//! 窗口 / 托盘本身（`activate` / `run`）在 Linux 走「打开浏览器」，调用点自带 cfg、
//! Linux 下不会调到这儿 —— 这里保留空实现只是为了让模块接口跟真 `gui.rs` 对齐。

#![allow(dead_code)]

/// 见 `gui.rs::activate`：Linux 没有我们能控制的窗口，无可唤醒。
pub fn activate() {}

/// 见 `gui.rs::ask_attention`：Linux `--no-ui` 语义，没人等事件，静默跳过。
pub fn ask_attention() {}

/// 见 `gui.rs::run_finished`：Linux 无 Dock / 窗口可提示，静默跳过。
pub fn run_finished(_ok: bool) {}

/// 见 `gui.rs::event_heard`：同上，空操作。
pub fn event_heard() {}

/// 见 `gui.rs::run`：Linux 由 `main` 的 cfg 分支直接 `ui::open_browser`，不走这里。
pub fn run(_url: String) -> anyhow::Result<()> {
    Ok(())
}
