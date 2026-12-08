//! 飞书通道：`api` = OpenAPI 薄封装（token / 发消息 / 拉历史 / 卡片），
//! `ws` = 事件长连接（@机器人 / 卡片回调的入口）；`bot` = 编排入口（「@ 即会话」：
//! 群里 @ 机器人 → 起一轮完整 agent run）。
//!
//! 定时播报**已删**（2026-10-23 用户拍板）：由 agent 通过 `schedule_create` 自建。

pub mod api;
pub mod bot;
pub mod ws;

pub use api::FeishuApi;
pub use bot::run_bot;
