//! 三家长连接的**重连骨架**：退避表、抖动、被踢下线这个错误、断开后该说什么。
//!
//! 以前飞书 / 企微 / 钉钉各抄一份 `run()` 尾巴（`RECONNECT_MIN/MAX` 三份、`rand01()` 两份、
//! `struct Kicked` 两份），改一处就会漏两处 —— 2026-10-29 给钉钉补心跳时，
//! 「断开要把原因写进 [`ImState`]」这条就只有两家有。
//!
//! 这里只管**一次连接结束之后怎么办**。一次连接**里面**的事（握手拿地址、认证帧、
//! protobuf / JSON / XML 各自的收帧）留在各家 `ws.rs` —— 那是真协议差异。

use std::time::Duration;

use anyhow::Result;

use crate::im::ImState;

/// 重连退避的起点：断网 / 换网场景 1s 就够再试一次。
pub const MIN: Duration = Duration::from_secs(1);
/// 退避的封顶：翻倍到这里为止。
///
/// 服务端有时会要求自己客户端「迁移请等 120 秒」（飞书的 `ReconnectInterval`）—— 那是
/// **服务端整体迁移**的节奏，不是本机掉线的节奏；桌面客户端断网了等 2 分钟才试一次，
/// 用户只会看到机器人一直「连接中」。三家统一 30s。
pub const MAX: Duration = Duration::from_secs(30);

/// 「这么久**一帧都没收到**就算连接已死」= 心跳周期的几倍。
///
/// 容一次丢包 + 一次调度延迟，又不至于让人等太久才看到「重连中」。三家以前各写一套：
/// 钉钉写死 90s（正好是 30s 心跳 × 3）、飞书自己乘 3 —— 自己定阈值的两家现在都走这里。
/// 企微是唯一的例外，它跟着官方 SDK 数「连续 2 次心跳没回包」（见 `wecom::ws::MAX_MISSED_PONG`）：
/// 那是厂商文档里的协议事实，不是拍脑袋的数字，所以不并进来。
pub const IDLE_FACTOR: u32 = 3;

/// 按心跳周期算出空闲阈值。
pub fn idle_limit(ping_every: Duration) -> Duration {
    ping_every * IDLE_FACTOR
}

/// 被另一条长连接顶下线 —— `once()` 用它告诉外层「别重连」。
///
/// 三家同一个类型：飞书 / 企微 / 钉钉都只允许**一个宿主**接事件，两台机器（或同机两条
/// 配置）配同一份凭证会互踢；重连只会把对方踢下去再被踢回来，永久挂起才对。
#[derive(Debug)]
pub struct Kicked;

impl std::fmt::Display for Kicked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("被另一条长连接顶下线（这个机器人在别处又上线了）")
    }
}

impl std::error::Error for Kicked {}

/// 一次连接结束后的统一处理：写状态、记日志、睡退避。
///
/// **被踢则永久挂起**（不返回）—— 任务还活着、机器人页还查得到原因，等配置热加载
/// abort 重 spawn。各家 `run()` 因此只剩「连一次 → 交回来」两行。
///
/// - `conn_kind`：这种连接叫什么（只用于日志和人话：「钉钉长连接断开」）；
/// - `key`：[`ImState`] 的分键（`state_key(...)` 算出来的，飞书裸 app_id / 企微 `wecom:` /
///   钉钉 `dingtalk:`）—— 日志里的 `bot` 字段就用它，比裸凭证多带一层平台，认人更清楚。
pub async fn retry_after(
    state: &ImState,
    key: &str,
    conn_kind: &str,
    backoff: &mut Backoff,
    outcome: Result<()>,
) {
    match outcome {
        Ok(()) => {
            tracing::info!(bot = %key, "{conn_kind}正常结束（不该发生），立即重连");
        }
        Err(e) => {
            if e.downcast_ref::<Kicked>().is_some() {
                tracing::warn!(bot = %key, "{conn_kind}被另一条连接顶下线，不再自动重连");
                state.set_error(key, Kicked.to_string());
                std::future::pending::<()>().await;
            }
            let why = format!("{e:#}");
            tracing::warn!(
                bot = %key,
                error = %why,
                backoff = ?backoff.cur(),
                "{conn_kind}断开，稍后重连"
            );
            state.set_error(key, why);
        }
    }
    backoff.sleep_and_advance().await;
}

/// 「失败就等一会儿再试」的那一会儿：1s 起步翻倍、封顶 [`MAX`]，每次带 ±50% 抖动。
///
/// 不止长连接用 —— 查机器人信息（凭证对不对的第一道关）失败也是同一张表，
/// 以前那种循环里自己写一遍 `backoff * 2`。
#[derive(Debug, Clone)]
pub struct Backoff {
    cur: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Self::new()
    }
}

impl Backoff {
    pub fn new() -> Self {
        Self { cur: MIN }
    }

    /// 成功过一回 ⇒ 清零（只有稳定连上过才配从零开始）。
    pub fn reset(&mut self) {
        self.cur = MIN;
    }

    /// 本次准备睡多久（日志用）。
    pub fn cur(&self) -> Duration {
        self.cur
    }

    /// 睡「本次 + 抖动」，然后把下次推到 `cur × 2`（封顶 [`MAX`]）。
    ///
    /// 抖动是给「多条连接同时断（换网、服务端重启）」准备的：不齐刷刷撞回去。
    pub async fn sleep_and_advance(&mut self) {
        let jitter = Duration::from_millis((rand01() * self.cur.as_millis() as f64) as u64);
        tokio::time::sleep(self.cur + jitter).await;
        self.cur = next(self.cur);
    }
}

/// 下一次退避：翻倍，封顶 [`MAX`]。抽成纯函数只为它能被单测钉住。
fn next(cur: Duration) -> Duration {
    (cur * 2).min(MAX)
}

/// 0.0–1.0 的伪随机：不想为这点抖动引 rand —— uuid 本来就是随机的，取前 8 字节。
fn rand01() -> f64 {
    let b = uuid::Uuid::new_v4().into_bytes();
    u64::from_be_bytes(b[..8].try_into().unwrap()) as f64 / u64::MAX as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 退避翻倍但封顶：断一晚上也不会涨成几分钟才试一次。
    #[test]
    fn backoff_doubles_and_caps() {
        let mut d = MIN;
        let mut seen = Vec::new();
        for _ in 0..8 {
            seen.push(d);
            d = next(d);
        }
        assert_eq!(
            seen.iter().map(|d| d.as_secs()).collect::<Vec<_>>(),
            vec![1, 2, 4, 8, 16, 30, 30, 30]
        );
    }

    /// 被踢的人话：三家一份（以前钉钉「顶下线 / Client ID」、企微「踢下线 / Bot」两种说法）。
    #[test]
    fn kicked_says_why_in_one_voice() {
        let s = Kicked.to_string();
        assert!(s.contains("顶下线"), "{s}");
        assert!(s.contains("别处又上线"), "{s}");
    }

    /// 空闲阈值跟着心跳周期走：钉钉的 90s 就是 30s × 3，跟飞书同一个规矩。
    #[test]
    fn idle_limit_follows_the_heartbeat() {
        assert_eq!(idle_limit(Duration::from_secs(30)), Duration::from_secs(90));
        assert_eq!(
            idle_limit(Duration::from_secs(10)),
            Duration::from_secs(30),
            "倍数挪了这里就是唯一一处，三家跟着走"
        );
        // 企微是**故意**不跟这个倍数的（它数「连续几次心跳没回包」，跟的是官方 SDK），
        // 所以这里只钉两家自己拍的空闲阈值：30s 心跳 ⇒ 90s 判死。
    }
}
