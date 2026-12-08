//! 模型调用的**重试** —— 429 / 5xx / 超时 / 连接被掐断时，原样再发一次。
//!
//! 为什么要有这一层（2026-11-10 用户）：中转和官方端点抽风是常态，限流和网关超时
//! 经常只持续一两秒。以前任何一次报错都直接判这一轮失败，用户得自己重敲一遍「继续说」，
//! 前面跑过的步骤看着像白干。
//!
//! 三条规矩（都是**产品判断**，不是通用网络库的默认值）：
//!   1. **只重试「服务端 / 网络那一侧」的失败**：限流、5xx、超时、连接被重置、流被截断。
//!      Key 错、额度用完、上下文超长、参数被拒 —— 同一份请求再发一百次也一样，
//!      直接报人话，别让用户白等（判据就是 [`errors`] 那张语义表，不另写一份）。
//!      ⚠️ 「上下文超长」在 `assistant::run` 里有一道**超长救援**（先折一次摘要再发，
//!      见 [`super::compaction`]）—— 那是换了一份请求，不是把这一份原样重发。
//!   2. **服务商让等多久就等多久**（`Retry-After`，只认秒数形式），没有就指数退避
//!      2 / 4 / 8 / 16 秒。单机客户端不做抖动 —— 没有「一大群客户端同时回来」的问题。
//!   3. **一条流吐过东西就不再重开它**（调用方按「吐过没有」自己判）：模型已经流出的正文、
//!      已经执行过的工具，重来一遍会把副作用做第二遍、界面上还会重复一遍。那种失败照实报。
//!
//! 重试是**同一份请求**再发一次：不改参数、不换模型、不砍上文 —— 那三样都是
//! 「掩盖式兜底」，2026-11-03 已经拆过一次（见 [`super::compaction`] 模块头）。

use std::time::Duration;

use futures_util::StreamExt;
use rig::agent::{MultiTurnStreamItem, StreamingResult};
use rig::completion::PromptError;
use rig::error::ProviderError;

use super::errors;

/// 一段连续失败最多**原样再发几次**（不含第一次）。
///
/// 4 次 ≈ 最长等 2+4+8+16 秒；限流那种「几秒就好」的情况够用，又不会让用户对着
/// 一个已经挂掉的端点干等好几分钟。
pub const MAX_RETRIES: u32 = 4;

/// 单次等待的上限：服务商的 `Retry-After` 再大也不干等。
const MAX_WAIT: Duration = Duration::from_secs(30);

/// 一条流**静默多久算死了**。
///
/// 传输层没有总超时 —— 长回复本来就要几分钟，一刀切会把正常的长回答掐断。但「一个字节
/// 都不来」是另一回事：多半连接已经死了，以前只能一直转圈等用户自己点停止。
/// 3 分钟足够 1M 上文那种大 prefill 起步，又不至于让人对着一个挂掉的连接干等。
pub const IDLE: Duration = Duration::from_secs(180);

/// 流守卫：只有**在等模型说话**的时候才计静默时间。
///
/// 工具执行期间流里一个字都不会来（`run_command` 前台能跑两分钟、`ask_user` 和
/// 目录外授权可能在等一个人几分钟后才回来）—— 那不是超时，不能算死。
pub struct Idle {
    tools_running: usize,
    idle: Duration,
}

impl Default for Idle {
    fn default() -> Self {
        Self {
            tools_running: 0,
            idle: IDLE,
        }
    }
}

impl Idle {
    /// 一条工具调用发出去了：从现在起暂停计时，直到它的结果回来。
    pub fn tool_call(&mut self) {
        self.tools_running += 1;
    }

    /// 一条工具结果回来了（并行调用时按条数对减）。
    pub fn tool_result(&mut self) {
        self.tools_running = self.tools_running.saturating_sub(1);
    }

    /// 现在还有几个工具没回结果 —— 诊断面板用它判「这一轮是工具还是等模型」。
    pub fn tools_running(&self) -> usize {
        self.tools_running
    }

    /// 取下一条事件；静默超时就**合成一条超时失败**，跟真超时走同一套判据。
    pub async fn next(
        &self,
        stream: &mut StreamingResult,
    ) -> Option<Result<MultiTurnStreamItem, PromptError>> {
        if self.tools_running > 0 {
            return stream.next().await;
        }
        match tokio::time::timeout(self.idle, stream.next()).await {
            Ok(item) => item,
            // ⚠️ 合成 `Provider` 而不是自定义错误类型：分类、人话、重试判据都按
            //    `PromptError` 那一条链走，不另开一套（文案里带 `timed out` 是有意的，
            //    `errors::classify` 认它）。
            Err(_) => Some(Err(PromptError::Provider(ProviderError::Provider(format!(
                "读取模型回复超时：{} 秒没收到任何数据（timed out）",
                self.idle.as_secs()
            ))))),
        }
    }
}

/// 这次失败值不值得再发一次；值得 ⇒ 等多久 + 一句给用户看的话。
///
/// `retry_no` 是**第几次重试**（从 1 起，不是总尝试次数）：退避按它翻倍，
/// 超过 [`MAX_RETRIES`] 就返回 `None`。
pub fn plan(e: &PromptError, retry_no: u32) -> Option<(Duration, String)> {
    if retry_no == 0 || retry_no > MAX_RETRIES {
        return None;
    }
    let why = match e {
        PromptError::Provider(p) => provider_why(p)?,
        // 流过总线的失败报告自己带「可重试」这个判断（rig 判的）。
        PromptError::Report(r) if r.retryable => "模型服务暂时不可用",
        // `MaxTurns` / `Cancelled` / `UnknownToolCall` / `Memory`：跟「服务端缓一缓」无关。
        _ => return None,
    };
    let wait = retry_after(e.provider_response_headers()).unwrap_or_else(|| backoff(retry_no));
    Some((wait, note(why, wait, retry_no)))
}

/// 单次请求那一路（压缩摘要）用的同一套判据，`model.call(...)` 报的是 [`ProviderError`]。
pub fn plan_provider(e: &ProviderError, retry_no: u32) -> Option<(Duration, String)> {
    if retry_no == 0 || retry_no > MAX_RETRIES {
        return None;
    }
    let why = provider_why(e)?;
    let wait = retry_after(e.provider_response_headers()).unwrap_or_else(|| backoff(retry_no));
    Some((wait, note(why, wait, retry_no)))
}

/// rig 说「可重试」时它不给原因，我们那张语义表能认出 429 / 5xx / 超时 / 连接断了；
/// 认不出（比如流被截断）就用一句统称。
fn provider_why(e: &ProviderError) -> Option<&'static str> {
    let raw = e.to_string();
    // 语义表说「再试也没用」⇒ 一票否决：rig 只看状态码，429 + 余额不足会被它判成可重试。
    if errors::hopeless(&raw) {
        return None;
    }
    let reason = errors::transient_reason(&raw);
    if reason.is_some() || e.is_retryable() {
        return Some(reason.unwrap_or("模型服务暂时不可用"));
    }
    None
}

/// 2 / 4 / 8 / 16 秒。
fn backoff(retry_no: u32) -> Duration {
    Duration::from_secs(2u64 << (retry_no.clamp(1, 4) - 1))
}

/// `Retry-After` —— **只认秒数**：HTTP-date 那一形式在中转里几乎见不到，认不出来就退回退避。
fn retry_after(headers: Option<&http::HeaderMap>) -> Option<Duration> {
    let raw = headers?.get(http::header::RETRY_AFTER)?.to_str().ok()?.trim();
    let secs: u64 = raw.parse().ok()?;
    Some(Duration::from_secs(secs).clamp(Duration::from_secs(1), MAX_WAIT))
}

fn note(why: &str, wait: Duration, retry_no: u32) -> String {
    format!(
        "{why}，等 {} 秒自动重试（第 {retry_no}/{MAX_RETRIES} 次）。",
        wait.as_secs()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::StatusCode;

    fn prompt(e: ProviderError) -> PromptError {
        PromptError::from(e)
    }

    /// 429 值得重试，而且服务商说了等 7 秒就等 7 秒（不是按退避的 2 秒）。
    #[test]
    fn a_rate_limit_honours_retry_after() {
        let mut headers = http::HeaderMap::new();
        headers.insert(http::header::RETRY_AFTER, "7".parse().unwrap());
        let e = ProviderError::from_http_response(StatusCode::TOO_MANY_REQUESTS, "{}")
            .with_response_headers(Some(headers));
        let (wait, why) = plan(&prompt(e), 1).expect("429 必须能重试");
        assert_eq!(wait, Duration::from_secs(7));
        assert!(why.contains("限流"), "{why}");
    }

    /// 没有 `Retry-After` 就按退避走：第 3 次＝8 秒。
    #[test]
    fn without_retry_after_it_backs_off() {
        let e = ProviderError::from_http_response(StatusCode::BAD_GATEWAY, "{}");
        let (wait, _) = plan(&prompt(e), 3).expect("5xx 必须能重试");
        assert_eq!(wait, Duration::from_secs(8));
        assert_eq!(backoff(5), Duration::from_secs(16), "退避封顶 16 秒");
    }

    /// 额度用完 / Key 错 / 上下文超长：同一份请求再发一遍也一样，别让用户白等。
    #[test]
    fn errors_that_cannot_heal_are_not_retried() {
        let no_credit = ProviderError::from_http_response(
            StatusCode::PAYMENT_REQUIRED,
            r#"{"error":{"message":"Insufficient Balance"}}"#,
        );
        assert!(plan(&prompt(no_credit), 1).is_none());
        let bad_key = ProviderError::from_http_response(StatusCode::UNAUTHORIZED, "{}");
        assert!(plan(&prompt(bad_key), 1).is_none());
        let too_long = ProviderError::from_http_response(
            StatusCode::BAD_REQUEST,
            r#"{"error":{"message":"maximum context length exceeded"}}"#,
        );
        assert!(plan(&prompt(too_long), 1).is_none());
    }

    /// 额度用完这条不是「不值得重试」的例外：429 + 余额不足 ⇒ 不重试（语义表先认额度）。
    #[test]
    fn a_429_that_means_no_credit_is_not_retried() {
        let e = ProviderError::from_http_response(
            StatusCode::TOO_MANY_REQUESTS,
            r#"{"error":{"message":"Insufficient Balance (request_id: x)"}}"#,
        );
        assert!(plan(&prompt(e), 1).is_none());
    }

    /// 重试次数有上限：用完就交回失败，别无限循环。
    #[test]
    fn retries_stop_at_the_cap() {
        let e = ProviderError::from_http_response(StatusCode::TOO_MANY_REQUESTS, "{}");
        assert!(plan(&prompt(e.clone()), MAX_RETRIES).is_some());
        assert!(plan(&prompt(e), MAX_RETRIES + 1).is_none());
    }

    /// 一条「一个字节都不来」的流：静默超时合成的那条失败要能走重试（跟真超时同一条链）。
    #[tokio::test]
    async fn a_silent_stream_becomes_a_retryable_timeout() {
        let mut stream: StreamingResult = Box::pin(futures_util::stream::pending());
        let idle = Idle {
            tools_running: 0,
            idle: Duration::from_millis(10),
        };
        let e = idle
            .next(&mut stream)
            .await
            .expect("超时也要交回一条失败")
            .expect_err("静默超时必须是失败");
        let (wait, why) = plan(&e, 1).expect("超时值得重试");
        assert!(why.contains("超时"), "{why}");
        assert_eq!(wait, Duration::from_secs(2));
    }

    /// 工具在跑的时候不计时：那时流里本来就没有东西（`ask_user` 可能在等人）。
    #[tokio::test]
    async fn a_tool_in_flight_suspends_the_idle_timer() {
        let mut stream: StreamingResult = Box::pin(futures_util::stream::empty());
        let mut idle = Idle {
            tools_running: 0,
            idle: Duration::from_millis(1),
        };
        idle.tool_call();
        assert!(idle.next(&mut stream).await.is_none(), "走完就交回 None");
    }

    /// DNS / 证书 / 代理配错，重试一万次也一样。
    #[test]
    fn a_broken_network_config_is_not_retried() {
        let e = ProviderError::Provider(
            "dns error: failed to lookup address information: nodename nor servname".to_owned(),
        );
        assert!(plan(&prompt(e), 1).is_none());
    }
}
