//! 进程的**代理策略** —— 唯一出口。
//!
//! ⚠️ 为什么是「启动时动环境变量」，而不是挨个 client 调 `.no_proxy()`：
//!    1. 内置助手连模型的那个 reqwest client 是 `rig` 自己造的，我们改不到；
//!    2. agentd 拉起来的**子进程**（MCP stdio server、agent CLI）会继承进程环境，
//!       它们连本机同样会被代理坑。
//!    `NO_PROXY` 是唯一「所有 client + 所有子进程通吃」的开关。
//!
//! ⚠️ 为什么需要它：`reqwest` 的 `system-proxy` 是 default feature，而且是
//!    **`rig` 那条依赖链打开的** —— agentd 自己在 `Cargo.toml` 里写
//!    `default-features = false` 也挡不住（Cargo 的 feature 是**并集**）。
//!    开了它之后 reqwest 会走 `hyper-util` 的 `Matcher::from_system()` 读系统代理，
//!    而在 macOS 上那套实现**只读 HTTP/HTTPS 的 host+port，完全不读系统设置里的
//!    `ExceptionsList`**（`hyper-util-0.1.20/src/client/proxy/matcher.rs` 的 `mod mac`，
//!    就 4 个 key）⇒ 用户在 ClashX / Surge 里把 `127.0.0.1` 加进例外，
//!    **对 reqwest 一点用都没有**。
//!
//!    2026-10-15 实测（真二进制 + 本机探针）：不设 `NO_PROXY` 时，agentd 连
//!    `http://localhost:5173` 的请求会被丢给 ClashX；ClashX 按 **IPv4** 去连
//!    `127.0.0.1:5173`，而 vite dev server 只监听 **IPv6** 的 `[::1]:5173`
//!    ⇒ 立刻回一个 body 为空的 `502 Bad Gateway`。日志看起来像「后端挂了」，
//!    其实后端一直好好的 —— 补上 `NO_PROXY` 之后，同一份配置、同一个二进制，
//!    502 立刻消失（而把探针故意关掉时报错会变成 `Connection refused (os error 61)`，
//!    证明请求真的从「交给代理」变回了「自己直连」）。
//!
//! ⚠️ `std::env::set_var` 在 edition 2024 里是 `unsafe`（多线程下 `setenv` 与
//!    `getenv` 并发是 UB）。这里的调用点在 `main` 里、**任何线程起来之前**
//!    （tokio 运行时与界面线程都在它后面）—— 正是它安全的场合。
//!    `main.rs` 里 `TEST_PROJECTY_DIR` 那段注释说的「多线程测试里是 UB」指的是测试场景，
//!    跟这里不冲突。

/// 环回地址 —— **不管开关怎么设，都不走代理**。
///
/// 本机地址走代理没有任何意义；而 macOS 上那套实现又不读例外清单（见模块头），
/// 不豁免的话「连 localhost」必然被丢给代理。
const LOOPBACK: [&str; 3] = ["localhost", "127.0.0.1", "::1"];

/// 定下进程的代理策略。**必须在造出任何 HTTP client 之前调用一次。**
///
/// - `use_system_proxy = false` ⇒ `NO_PROXY=*`：整个进程一个代理都不走。
/// - `use_system_proxy = true`  ⇒ 保留用户已有的条目，只**追加**环回地址。
pub fn install_no_proxy(use_system_proxy: bool) {
    let merged = merged_no_proxy(std::env::var("NO_PROXY").ok().as_deref(), use_system_proxy);
    // SAFETY: 调用点在 `main` 开头、进程此刻还是单线程（见模块头）。
    unsafe {
        // 两个大小写都写：reqwest / hyper-util 认大写那个，
        // 而子进程里的 curl 只认小写那个。
        std::env::set_var("NO_PROXY", &merged);
        std::env::set_var("no_proxy", &merged);
    }
    tracing::debug!(no_proxy = %merged, use_system_proxy, "代理策略已定下");
}

/// 算最终的 `NO_PROXY`（纯函数，方便单测）。
fn merged_no_proxy(existing: Option<&str>, use_system_proxy: bool) -> String {
    if !use_system_proxy {
        return "*".to_owned();
    }
    let mut parts: Vec<String> = existing
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    // 用户已经写了通配 ⇒ 环回本来就在里面，别再往里塞。
    if parts.iter().any(|p| p == "*") {
        return "*".to_owned();
    }
    for host in LOOPBACK {
        if !parts.iter().any(|p| p.eq_ignore_ascii_case(host)) {
            parts.push(host.to_owned());
        }
    }
    parts.join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_means_no_proxy_at_all() {
        assert_eq!(merged_no_proxy(None, false), "*");
        // 关掉代理时用户原来写什么都不重要 —— `*` 已经盖住了。
        assert_eq!(merged_no_proxy(Some("a.com,b.com"), false), "*");
    }

    #[test]
    fn on_keeps_loopback_out_of_the_proxy() {
        assert_eq!(merged_no_proxy(None, true), "localhost,127.0.0.1,::1");
    }

    #[test]
    fn on_keeps_what_the_user_wrote() {
        assert_eq!(
            merged_no_proxy(Some("corp.local, 10.0.0.0/8"), true),
            "corp.local,10.0.0.0/8,localhost,127.0.0.1,::1"
        );
    }

    #[test]
    fn on_does_not_duplicate_loopback() {
        // 大小写不敏感：用户写了 LOCALHOST 就不该再补一个小写的。
        assert_eq!(
            merged_no_proxy(Some("LOCALHOST,127.0.0.1"), true),
            "LOCALHOST,127.0.0.1,::1"
        );
    }

    #[test]
    fn on_respects_an_existing_wildcard() {
        assert_eq!(merged_no_proxy(Some("*"), true), "*");
        assert_eq!(merged_no_proxy(Some(" a.com , * "), true), "*");
    }

    #[test]
    fn blank_entries_are_dropped() {
        assert_eq!(
            merged_no_proxy(Some(" , ,a.com, "), true),
            "a.com,localhost,127.0.0.1,::1"
        );
    }
}
