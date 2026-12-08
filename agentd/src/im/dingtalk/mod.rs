//! 钉钉群机器人通道：Stream Mode 长连接 + AI 互动卡流式输出。
//!
//! 对外只暴露三样：
//! - [`DingtalkApi`]：发消息 / 发卡（`PlatformHandle::Dingtalk`）；
//! - [`run_bot`]：`main` 热加载时 spawn 的监督任务；
//! - [`ws::state_key`]：`ImState` 的状态键（`dingtalk:<client_id>`）。

pub mod api;
mod bot;
pub mod ws;

pub use api::DingtalkApi;
pub use bot::run_bot;
