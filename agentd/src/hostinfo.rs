//! **本机资源采样** —— 只服务两件事：运行面板上的机器状态、全局并发的「自动定档」。
//!
//! 为什么要有「自动定档」（2026-11-04 用户：「global_max_concurrent 真的有意义吗？
//! 可能需要针对用户电脑情况自适应」）：
//!
//! 每个 agent 都是一个真实进程（CLI 客户端几百 MB，内置助手同量级），所以并发上限
//! 本质是**内存预算**问题，不是 CPU 问题 —— 八成的等待都花在模型回包上，CPU 核数
//! 反而不是瓶颈。写死一个 10 对 8G 的机器太多（跑到第三个就开始 swap），
//! 对 64G 的机器又太少。所以默认值改成「按这台机器的规格推」。
//!
//! ⚠️ **只推一次，不做运行时动态调**：额度忽高忽低用户没法预期，而换闸的语义是
//!    「正在跑的不受影响、之后新起的按新额度」（见 `Status::set_global_limit`）——
//!    按负载反复换闸只会让额度账越算越乱。用户不满意可以在配置里写死。
//!
//! 采样成本：macOS/Linux 各 fork 一两个系统命令（几毫秒），Windows 一次 Win32 调用、
//! 不 fork（见下面 `windows_mem` 那条 ⚠️），所以结果缓存 [`TTL`]。
//! 拿不到（权限 / 非预期平台）就返回 `None` —— 面板不画那一块，定档回落保守值。

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// 采样结果缓存时长。面板轮询比这个快也没意义 —— 内存变化本来就不需要秒级精度。
const TTL: Duration = Duration::from_secs(3);

/// 一个 agent 进程的内存预算（字节）。
///
/// 实测口径：Node 系 CLI（claude / codex 这类）常驻 300–600 MB，跑起来带上上下文
/// 峰值会摸到 800 MB–1 GB；内置助手（rig + 一把工具）稍轻，但也不是几十 MB 的量级。
/// 取 1 GiB 当预算，宁可少排一个也不要让机器进 swap。
const AGENT_BUDGET: u64 = 1024 * 1024 * 1024;

/// 自动定档的硬上限。再多就不是「并行」而是「互相抢内存和 CPU 缓存」了。
///
/// ⚠️ 别把这条上限的理由写成「撞模型端点的速率限制」—— 不成立（2026-11-04 用户）：
///    会话可以选本地 CLI，连接也可以不配 API Key，速率限制根本不在这一层的视野里。
///    这里只有一个理由：**一台机器的内存**。
const AUTO_CAP: usize = 16;

#[derive(Debug, Clone, serde::Serialize)]
pub struct HostStats {
    /// 逻辑核数（`available_parallelism`，容器里也认）。
    pub cpu_cores: usize,
    /// 1 分钟平均负载。拿不到就是 `None`（Windows 没有这个概念，恒 `None`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub load1: Option<f32>,
    /// 物理内存总量 / 当前可用（字节）。
    pub mem_total: u64,
    pub mem_available: u64,
    /// 采样时刻（RFC3339，本地时区）—— 面板要能说清「这是几秒前的数」。
    pub sampled_at: String,
    /// 这个数是从哪来的：`auto` = 按本机推的，`config` = 用户写死的。
    /// 面板据此决定要不要显示「自动」小标。
    pub limit_auto: bool,
    /// 当前生效的全局并发额度（面板直接显示，不用前端再算一遍）。
    pub global_limit: usize,
}

#[derive(Debug, Clone, Copy)]
struct Raw {
    cpu_cores: usize,
    load1: Option<f32>,
    mem_total: u64,
    mem_available: u64,
}

fn cache() -> &'static Mutex<Option<(Instant, Option<Raw>)>> {
    static C: OnceLock<Mutex<Option<(Instant, Option<Raw>)>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(None))
}

/// 采一次（带缓存）。永远不失败 —— 拿不到就 `None`。
fn sample() -> Option<Raw> {
    let mut c = match cache().lock() {
        Ok(c) => c,
        Err(e) => e.into_inner(),
    };
    if let Some((at, raw)) = c.as_ref()
        && at.elapsed() < TTL
    {
        return *raw;
    }
    let raw = sample_uncached();
    *c = Some((Instant::now(), raw));
    raw
}

/// 面板要的那一份（把原始的机器指标和「当前额度」拼起来）。
///
/// `global_limit` 由调用方给**已经算好的有效额度**（`Config::effective_global_limit`）——
/// 不在这儿重算：自动值有「不低于单连接额度」的地板，在这儿再算一遍就是两份口径。
pub fn snapshot(limit_auto: bool, global_limit: usize) -> Option<HostStats> {
    let raw = sample()?;
    Some(HostStats {
        cpu_cores: raw.cpu_cores,
        load1: raw.load1,
        mem_total: raw.mem_total,
        mem_available: raw.mem_available,
        sampled_at: crate::status::now(),
        limit_auto,
        global_limit,
    })
}

/// 某个进程当前驻留内存（RSS，字节）。拿不到 ⇒ `None`。
///
/// 只用 `ps`（unix）：诊断面板按秒看的时候 fork 一次几毫秒，比引一套平台专用
/// proc 绑定便宜。Windows 这一档先不采（面板明说没有），别为了一个数拉依赖。
pub fn rss_of(pid: u32) -> Option<u64> {
    #[cfg(unix)]
    {
        let out = crate::spawn::cmd("ps")
            .args(["-o", "rss=", "-p", &pid.to_string()])
            .output()
            .ok()?;
        let kb: u64 = String::from_utf8_lossy(&out.stdout).trim().parse().ok()?;
        Some(kb.saturating_mul(1024))
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        None
    }
}

/// agentd 自己占多少内存（诊断面板的「本体」一栏）。
pub fn self_rss() -> Option<u64> {
    rss_of(std::process::id())
}

/// 按本机规格推一个全局并发额度。
///
/// 两个约束取小：
/// - **内存**：把总内存的 1/3 分给 agent。剩下 2/3 留给系统、编辑器、浏览器 ——
///   开Projecty的时候机器上还有别的东西在跑。
/// - **CPU**：`核数 × 2`。绝大部分时间在等模型回包，超配两倍是合理的；再多就是
///   一堆进程抢缓存，纯亏。
///
/// ⚠️ **按总内存算，不按「当前可用」**：可用量跟着系统文件缓存和别的 App 剧烈波动
///    （实测 32G 机器上在 4–20 GB 之间跳），拿它定档会让额度一天变好几次，用户没法预期。
///    唯一例外是「已经快见底」—— 那种时候再多排一个就是让整台机器 swap 到卡死，直接压到 2。
///
/// 下限 2（一台能跑起Projecty的机器至少该能同时干两件事）；上限 [`AUTO_CAP`]。
pub fn auto_global_limit() -> usize {
    let Some(raw) = sample() else {
        // 采不到（罕见）：回落到「够用但不激进」的 4，和连接级默认值一致。
        return 4;
    };
    let by_mem = (raw.mem_total / 3) / AGENT_BUDGET;
    let by_cpu = raw.cpu_cores.saturating_mul(2) as u64;
    let mut n = by_mem.min(by_cpu) as usize;
    // 可用内存不到 1.5 GB：再多排一个就是让整台机器 swap。
    if raw.mem_available < 1536 * 1024 * 1024 {
        n = 2;
    }
    n.clamp(2, AUTO_CAP)
}

fn sample_uncached() -> Option<Raw> {
    let cpu_cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);

    #[cfg(target_os = "macos")]
    {
        let mem_total = sysctl_u64("hw.memsize").unwrap_or(0);
        let (used_free, page_size) = vm_stat()?;
        let available = used_free.saturating_mul(page_size);
        Some(Raw {
            cpu_cores,
            load1: loadavg(),
            mem_total,
            mem_available: available.min(mem_total),
        })
    }

    #[cfg(target_os = "linux")]
    {
        let (mem_total, mem_available) = proc_meminfo()?;
        Some(Raw {
            cpu_cores,
            load1: loadavg(),
            mem_total,
            mem_available,
        })
    }

    #[cfg(target_os = "windows")]
    {
        let (mem_total, mem_available) = windows_mem()?;
        Some(Raw {
            cpu_cores,
            load1: None,
            mem_total,
            mem_available,
        })
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = cpu_cores;
        None
    }
}

// ── macOS ─────────────────────────────────────────────────────────────

#[cfg(target_os = "macos")]
fn sysctl_u64(key: &str) -> Option<u64> {
    let out = crate::spawn::cmd("sysctl")
        .arg("-n")
        .arg(key)
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

#[cfg(target_os = "macos")]
fn loadavg() -> Option<f32> {
    // `{ 3.42 3.10 2.85 }` —— 第一个数是 1 分钟平均。
    let out = crate::spawn::cmd("sysctl")
        .args(["-n", "vm.loadavg"])
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .find_map(|w| w.trim_matches(|c: char| !c.is_ascii_digit() && c != '.').parse().ok())
}

/// 读 `vm_stat`，返回 (**可回收页数**, 页大小)。
///
/// 口径对着「活动监视器」：free + inactive + speculative 都算可用 —— inactive 是被
/// 缓存住、需要时随时能回收的页。`wired` / `occupied by compressor` 不算（那是真占着）。
#[cfg(target_os = "macos")]
fn vm_stat() -> Option<(u64, u64)> {
    let out = crate::spawn::cmd("vm_stat").output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut page_size = 4096u64;
    let mut pages = 0u64;
    for line in text.lines() {
        if line.contains("page size of") {
            if let Some(n) = line
                .split("page size of")
                .nth(1)
                .and_then(|s| s.split_whitespace().next())
                .and_then(|s| s.parse::<u64>().ok())
            {
                page_size = n;
            }
            continue;
        }
        let Some((key, val)) = line.split_once(':') else {
            continue;
        };
        let k = key.trim();
        if !matches!(k, "Pages free" | "Pages inactive" | "Pages speculative") {
            continue;
        }
        if let Some(n) = val
            .trim()
            .trim_end_matches('.')
            .parse::<u64>()
            .ok()
        {
            pages = pages.saturating_add(n);
        }
    }
    (pages > 0).then_some((pages, page_size))
}

// ── Linux ─────────────────────────────────────────────────────────────

#[cfg(target_os = "linux")]
fn proc_meminfo() -> Option<(u64, u64)> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let mut total = 0u64;
    let mut avail = 0u64;
    for line in text.lines() {
        let (key, rest) = line.split_once(':')?;
        let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
        match key {
            "MemTotal" => total = kb.saturating_mul(1024),
            "MemAvailable" => avail = kb.saturating_mul(1024),
            _ => {}
        }
    }
    (total > 0).then_some((total, avail))
}

#[cfg(target_os = "linux")]
fn loadavg() -> Option<f32> {
    let text = std::fs::read_to_string("/proc/loadavg").ok()?;
    text.split_whitespace().next()?.parse().ok()
}

// ── Windows ───────────────────────────────────────────────────────────
//
// 直接问内核（`GlobalMemoryStatusEx`），**不 fork 任何进程**。
//
// ⚠️ 这里以前是起一个 PowerShell 去查 CIM：慢（几百毫秒）还在**每次采样时弹一个控制台窗口**
//    —— 本程序是 GUI 子系统（见 `main.rs` 的 `windows_subsystem`），Windows 会给每个命令行
//    子进程新分配一个控制台，于是面板每 [`TTL`] 闪一次黑框，用户没法操作（2026-11-06 反馈）。
//    收口到 [`crate::spawn`] 后不再弹了，但那条路本身就没有存在的理由：这是一个一次调用就能
//    拿到的数。**起子进程取系统信息**这件事，在 Windows 上要当成有代价的操作看待。
//
// `load1`  Windows 上给不了（系统没有这个概念），面板那一格不画。

#[cfg(target_os = "windows")]
fn windows_mem() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    let mut st: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    // 这个 API 靠 `dwLength` 认结构体版本，不填必失败
    st.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    if unsafe { GlobalMemoryStatusEx(&mut st) } == 0 {
        return None;
    }
    (st.ullTotalPhys > 0).then_some((st.ullTotalPhys, st.ullAvailPhys))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 定档永远落在 [2, AUTO_CAP]（采不到机器信息也不能给出 0 / 天文数字）。
    #[test]
    fn auto_limit_is_sane() {
        let n = auto_global_limit();
        assert!(n >= 2 && n <= AUTO_CAP, "自动额度越界：{n}");
    }

    /// 采样要么给出一份自洽的数据，要么明确 `None` —— 不能给出「总量为 0」这种。
    #[test]
    fn sample_is_consistent() {
        if let Some(raw) = sample() {
            assert!(raw.mem_total > 0, "内存总量为 0");
            assert!(raw.mem_available <= raw.mem_total, "可用内存大于总量");
            assert!(raw.cpu_cores > 0, "核数为 0");
        }
    }
}
