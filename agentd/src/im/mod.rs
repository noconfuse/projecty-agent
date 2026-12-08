//! IM 群聊通道：让这台客户端以**用户自己的身份**入驻 IM 群（飞书 / 企微 / 钉钉）。
//!
//! 配置里一条 enabled 的 `[[feishu]]` / `[[wecom]]` / `[[dingtalk]]` = 一个机器人（可多个
//! 并存，状态按机器人键分键）—— 被 @ 时把消息接进这条群的**长期 AI 会话**
//! （`im-<hash(chat)>`），起一轮完整 agent run，agent 自己决定怎么回（`ask_user`）。
//! 身份 / 模型 / 权限全部复用本机已有配置，没有机器人服务账号。
//!
//! 分层（从上到下，每层只认下一层）：
//!
//! - `<平台>/ws.rs`、`<平台>/api.rs` —— **传输**：长连接收事件、HTTP 发消息，只管协议；
//! - `<平台>/bot.rs` —— **这家平台的判断**：群绑定、单聊、prompt 带不带群历史、这张卡
//!   能不能点按钮；判完凑成 [`flow::Step`] 交出去；
//! - [`flow`] —— **「@ 即会话」的唯一骨架**：门禁、回话、记录、登记 / 注销 run；
//! - [`ask_card`] —— **「ask 卡被点了」的唯一骨架**：取题、resolve、重画卡；
//! - [`run`] —— **真跑一轮**：两道幂等闸、并发闸、建会话、`no_approver`、spawn；
//! - [`handle`] —— **出站口**：发文本 / 发卡 / 拉历史 / 流式，一个枚举分派三家；
//! - [`stream`] —— 流式泵：占位卡 → 增量推进 → 定稿；
//! - [`reconnect`] —— 长连接**断开之后**怎么办：退避、抖动、被踢不再重连（三家一份）；
//! - [`token`] —— OpenAPI access token 的缓存与到期（各家只管「怎么取」）；
//! - [`state`] —— 内存态：连接状态、执行记录、候选群、待答题；
//! - [`seen`] —— 事件去重表（断线重投丢重）。
//!
//! 平台差异只许出现在 `<平台>/` 里和 [`handle`] 的 match 臂上；`flow.rs` / `run.rs` 里
//! 出现 `if platform == …` 就是分层破了。
//!
//! 「@ 即会话」（2026-10-23）之后，摘要 / 提炼 / 确认卡 / 定时播报这些**硬编码中转层
//! 全删了** —— agent 想看群历史自己调 `im_fetch_history`，想确认自己 `ask_user`，
//! 想定时播报自己 `schedule_create`。执行记录（[`ImState::record`]）只剩 `run` 一种。

pub mod ask_card;
pub mod chart_text;
pub mod dingtalk;
pub mod feishu;
pub mod flow;
pub mod handle;
pub mod reconnect;
pub mod run;
pub mod seen;
pub mod state;
pub mod stream;
pub mod token;
pub mod wecom;

pub use handle::PlatformHandle;
pub use state::{ImConnState, ImState};
