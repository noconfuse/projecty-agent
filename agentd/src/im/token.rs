//! OpenAPI **access token 的缓存**：三家（现在两家）同一个规矩。
//!
//! 飞书 / 钉钉的 token 接口有效期都是 2h，取一次要一发 HTTP；每条出站消息都去取一遍
//! 会被限流，掐着到期点换又会在边界上撞 401。所以：
//!
//! - **提前 5 分钟**算过期（`REFRESH_EARLY`）；
//! - 取 token 的临界区**抱着锁跨 `.await`** ⇒ 必须是 tokio 的 Mutex（std 的会把
//!   executor 线程堵死），顺带把并发刷新合成一次请求；
//! - 有效期最短也留 30 秒（`MIN_LIFE`）：服务端哪天返回个 `expireIn = 0`，
//!   不兜底就变成「每次调用都刷一遍 token」的死循环。
//!
//! 各家**怎么取**（域名、请求体、响应里哪个字段、错误怎么说）留在各家的 `api.rs` ——
//! 这里只管「缓存与到期」。

use std::future::Future;
use std::time::{Duration, Instant};

use anyhow::Result;
use tokio::sync::Mutex;

/// 提前这么久就换新 token（两家给的有效期都是 7200s，留 5 分钟余量）。
const REFRESH_EARLY: Duration = Duration::from_secs(300);

/// 一个 token 最少能用这么久 —— 防服务端给了个离谱的小有效期。
const MIN_LIFE: Duration = Duration::from_secs(30);

/// 服务端给的有效期下限（秒）：比这个还短就按这个算，别把 0 / 负数当「永不过期」。
const MIN_TTL_SECS: i64 = 60;

struct Cached {
    value: String,
    expires_at: Instant,
}

/// 一份 token 缓存。挂在各家的 `Inner` 里（`Arc` 克隆 client = 共享同一份）。
pub struct TokenCache {
    inner: Mutex<Option<Cached>>,
}

impl Default for TokenCache {
    fn default() -> Self {
        Self::new()
    }
}

impl TokenCache {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(None),
        }
    }

    /// 命中缓存直接给；快过期 / 没有就调 `fetch()` 现取并缓存。
    ///
    /// `fetch` 返回 `(token, 有效期秒数)` —— 各家从自己那张响应里抠出来，
    /// 「提前多久换、最少留多久」全在这里，不许各家再算一遍。
    pub async fn get_or<F, Fut>(&self, fetch: F) -> Result<String>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<(String, i64)>>,
    {
        let mut guard = self.inner.lock().await;
        if let Some(t) = guard.as_ref()
            && Instant::now() < t.expires_at
        {
            return Ok(t.value.clone());
        }
        let (value, ttl) = fetch().await?;
        *guard = Some(Cached {
            value: value.clone(),
            expires_at: Instant::now() + hold_for(ttl),
        });
        Ok(value)
    }
}

/// 一个 `ttl` 秒的 token 在本地**实际能活多久**。抽成纯函数只为它能被单测钉住。
fn hold_for(ttl: i64) -> Duration {
    Duration::from_secs(ttl.max(MIN_TTL_SECS) as u64)
        .saturating_sub(REFRESH_EARLY)
        .max(MIN_LIFE)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 常规的 7200s：提前 5 分钟换。
    #[test]
    fn refreshes_five_minutes_early() {
        assert_eq!(hold_for(7200), Duration::from_secs(6900));
    }

    /// 服务端给了离谱的小值：不能「一存就过期」，否则每条消息都刷一次 token。
    #[test]
    fn never_expires_instantly() {
        for ttl in [0, -1, 10, MIN_TTL_SECS] {
            assert_eq!(hold_for(ttl), MIN_LIFE, "ttl={ttl}");
        }
    }

    /// 缓存真的省掉了第二次请求。
    #[tokio::test]
    async fn second_call_hits_the_cache() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let calls = AtomicUsize::new(0);
        let cache = TokenCache::new();
        for _ in 0..3 {
            let token = cache
                .get_or(|| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    async { Ok(("tok".to_owned(), 7200)) }
                })
                .await
                .unwrap();
            assert_eq!(token, "tok");
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1, "三次取值只许请求一次");
    }

    /// 取失败**不入缓存**：下一次还得再请求（不能把失败记成「有效」）。
    #[tokio::test]
    async fn a_failed_fetch_is_not_cached() {
        let cache = TokenCache::new();
        let r = cache
            .get_or(|| async { Err(anyhow::anyhow!("凭证不对")) })
            .await;
        assert!(r.is_err());
        let ok = cache
            .get_or(|| async { Ok(("tok".to_owned(), 7200)) })
            .await
            .unwrap();
        assert_eq!(ok, "tok");
    }
}
