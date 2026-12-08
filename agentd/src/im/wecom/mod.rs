//! 企业微信通道：`ws` = 长连接（认证 / 心跳 / 重连 / 收发 JSON 帧）；
//! `bot` = 编排入口（「@ 即会话」：群里 @ 机器人 → 起一轮完整 agent run）。
//!
//! 跟飞书侧的能力差异（协议摸底结论，见 ws 模块头）：企微智能机器人**没有群历史
//! 消息接口**（只收得到 @ 它的那条）⇒ prompt 里不带上下文，agent 想看历史调
//! `im_fetch_history` 也拿不到（恒回空）；也没有「列出所在群」接口，群的 chatid
//! 靠被 @ 被动发现。
//!
//! 定时播报**已删**（2026-10-23 用户拍板）：由 agent 通过 `schedule_create` 自建。

pub mod bot;
pub mod ws;

pub use bot::run_bot;
