//! Codex 走 ACP 的桥接层。
//!
//! Codex CLI（ChatGPT 客户端装的 codex-cli）**本体不讲 ACP** —— 它的 `--help` 里只有
//! `app-server` / `exec-server`，没有 `acp` 子命令。要让它像 opencode 那样在Projecty里以
//! 结构化 ACP 会话对话，中间必须有协议翻译器：`@agentclientprotocol/codex-acp`。
//!
//! ## 为什么是这个形态（2026-11-20 定案）
//!
//! - **adapter 自带**：官方包 `dist/index.js` 是 bundle 好的单文件（2.1M，只依赖 node
//!   内置模块），编译期 `include_bytes!` 编进 agentd 二进制、运行期落到 `~/.projecty/`
//!   缓存目录。用户不用装 OpenFilm、不用 npx 联网拉包（npx 首次拉包慢正是之前 120s
//!   握手超时的根因）。
//! - **codex 探测**：本机装法五花八门 —— ChatGPT.app 内置、CodexCLI.app、`~/.codex/plugins/**`、
//!   npm 全局、PATH。这里按「codex 家族特征」通配扫，**不写死任何第三方客户端名**
//!   （用户的诉求：Projecty探测本机装了哪些 agent 就支持哪些，与哪个 App 顺带装的无关）。
//! - **认证复用**：codex 读 `~/.codex/auth.json`（用户已在 ChatGPT 客户端登录过），
//!   Projecty不碰认证、只把 `CODEX_PATH` 指过去，用户不用在Projecty里重新登录。
//!
//! ## 启动形状
//!
//! ```text
//! argv = [node, <落盘的 adapter.js>]
//! env  = { CODEX_PATH: <探测到的 codex 可执行文件>,
//!          DISABLE_MCP_CONFIG_FILTERING: "true", ... }
//! ```
//!
//! adapter 代码里是 `process.env["CODEX_PATH"] ?? "codex"` —— 设了它就用外部 codex，
//! 不去找 bundle 里那份（bundle 的 `@openai/codex` 在 asar 里常常解析不到）。

use std::path::{Path, PathBuf};

/// `clients.rs` 里 codex 的 `AcpLaunch.program` 伪标记 —— runner 见它走本模块的
/// 运行时探测（真实启动命令不是静态的 node 路径 + adapter 落盘路径）。
pub const PROGRAM_MARKER: &str = "codex-acp";

/// vendor 进来的官方 adapter（`assets/codex-acp.js`，@agentclientprotocol/codex-acp 2.8.0）。
/// `include_bytes!` 让它编译期进二进制 —— 用户机器上没有这个文件也能跑。
const ADAPTER_JS: &[u8] = include_bytes!("../assets/codex-acp.js");

/// adapter 版本（落盘目录 stamp 的一部分；升级换包时改这里即可强制重铺）。
const ADAPTER_VERSION: &str = "2.8.0";

/// 缓存根：`~/.projecty/codex-acp/`。落盘失败时 agentd 只是这条 ACP 不可用，
/// 不影响别的客户端 —— 调用方 `launch()` 返回 `None` 并记 warn。
fn cache_root() -> PathBuf {
    crate::home_dir().join(".projecty").join("codex-acp")
}

/// 内容 hash（前 12 位 hex）—— 换包内容必变，落盘目录随版本自动切换，旧的留着无害。
fn adapter_stamp() -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    ADAPTER_JS.hash(&mut h);
    format!("{}-{:016x}", ADAPTER_VERSION, h.finish())
        .chars()
        .take(ADAPTER_VERSION.len() + 1 + 12)
        .collect()
}

/// 把 adapter 落盘，返回它的绝对路径。
///
/// 已经落过且内容对（有 `.ready` 标记）就直接返回 —— 不每次都写 2.1M。
/// 用临时目录 + rename 保证并发/中断不留半截文件（跟内置技能落盘同款两阶段）。
pub fn adapter_path() -> Option<PathBuf> {
    let root = cache_root();
    let dir = root.join(adapter_stamp());
    let js = dir.join("index.js");
    let ready = dir.join(".ready");
    if ready.is_file() && js.is_file() && std::fs::metadata(&js).ok()?.len() == ADAPTER_JS.len() as u64
    {
        return Some(js);
    }
    std::fs::create_dir_all(&dir).ok()?;
    let tmp = dir.join("index.js.tmp");
    std::fs::write(&tmp, ADAPTER_JS).ok()?;
    std::fs::rename(&tmp, &js).ok()?;
    std::fs::write(&ready, adapter_stamp()).ok()?;
    Some(js)
}

/// 探测本机的 codex 可执行文件，返回绝对路径；没有就 `None`。
///
/// 覆盖的装法（按优先级）：
/// 1. `PATH` / 常见目录 / nvm / npm global（复用 `clients::program_path("codex")`，
///    里面已含 ChatGPT.app 那条 `EXTRA_DIRS`）；
/// 2. `/Applications/*/Contents/Resources/codex-cli/bin/codex`（任意桌面 App 内置，
///    不写死 ChatGPT / CodexCLI / OpenFilm 这些名字 —— 通配）；
/// 3. `~/.codex/plugins/**/codex-cli/bin/codex`（ChatGPT 客户端把 CLI 塞这儿的形态）；
/// 4. `~/.codex/packages/**/bin/codex`（app-server-daemon 自带那份）。
///
/// 每项都过 `is_runnable` 等价判据（普通文件 + unix 执行位），避免报「装了却起不来」。
pub fn codex_executable() -> Option<PathBuf> {
    // 1. 复用统一探测（PATH + EXTRA_DIRS 含 ChatGPT.app + nvm + home 各 bin 目录）。
    if let Some(p) = crate::clients::program_path("codex") {
        if runnable(&p) {
            return Some(p);
        }
    }
    let home = crate::home_dir();

    // 2. /Applications 下任意 App 内置的 codex-cli（App 名通配，不写死 ChatGPT/OpenFilm）。
    for apps in [PathBuf::from("/Applications"), home.join("Applications")] {
        if let Some(p) = find_app_codex(&apps) {
            return Some(p);
        }
    }

    // 3+4. ~/.codex 下两种已知布局，walkdir 通配扫（深度有限，防止误伤大目录）。
    let codex_home = home.join(".codex");
    if let Some(p) = find_codex_in_tree(&codex_home) {
        return Some(p);
    }
    None
}

/// 在 `~/.codex` 树下找名为 `codex` 的可执行文件，只认落在
/// `codex-cli/bin/` 或 `.../bin/` 下的（排除会话 jsonl、日志等同名干扰）。
fn find_codex_in_tree(root: &Path) -> Option<PathBuf> {
    use walkdir::WalkDir;
    if !root.is_dir() {
        return None;
    }
    let mut found: Vec<PathBuf> = WalkDir::new(root)
        .max_depth(8)
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file())
        .filter(|e| e.file_name() == "codex")
        .filter(|e| {
            let p = e.path();
            p.to_string_lossy().contains("/bin/")
        })
        .filter(|e| runnable(e.path()))
        .map(|e| e.into_path())
        .collect();
    // 路径短的优先（`plugins/.plugin-appserver/...` 比深层 releases 更可能是主入口），
    // 顺序确定，避免两次探测给出不同结果。
    found.sort_by_key(|p| (p.components().count(), p.clone()));
    found.into_iter().next()
}

/// 扫 `/Applications` 下任意 `<App>.app/Contents/Resources/codex-cli/bin/codex`。
/// App 名通配 —— ChatGPT.app / CodexCLI.app / 未来任何把 codex 塞进 Resources 的都能认。
fn find_app_codex(apps_root: &Path) -> Option<PathBuf> {
    use walkdir::WalkDir;
    if !apps_root.is_dir() {
        return None;
    }
    let mut found: Vec<PathBuf> = WalkDir::new(apps_root)
        .max_depth(6)
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file())
        .filter(|e| e.file_name() == "codex")
        .filter(|e| {
            let s = e.path().to_string_lossy();
            s.contains("codex-cli/bin/codex") && s.contains(".app/Contents/Resources/")
        })
        .filter(|e| runnable(e.path()))
        .map(|e| e.into_path())
        .collect();
    found.sort();
    found.into_iter().next()
}

fn runnable(p: &Path) -> bool {
    if !p.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p)
            .map(|m| m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// 构造 codex ACP 的启动命令。返回 `None` = 本机缺 node / 没探到 codex / adapter 落盘失败。
///
/// `argv[0]` 是 node 的绝对路径，`argv[1]` 是 adapter.js；env 里带 `CODEX_PATH`。
pub fn launch() -> Option<(Vec<String>, Vec<(String, String)>)> {
    let node = crate::clients::program_path("node")?;
    let adapter = adapter_path()?;
    let codex = codex_executable()?;
    let argv = vec![
        node.display().to_string(),
        adapter.display().to_string(),
    ];
    // vendor adapter 默认开启「同名 MCP server 去重」：Codex 本地配置里若已有 `projecty`
    // （用户早先手工加的，API Key 可能早就失效），它会把 session/new 动态注入的那条
    // 过滤掉，沿用本地旧 key ⇒ 所有Projecty工具 401。关掉这个过滤后，adapter 合并配置时
    // 动态项在后面展开（`{...localServers, ...configs}`），正好覆盖同名本地项，
    // 用上当前连接的正确 key。不同名的本地 MCP 仍原样保留，不影响用户自己的配置。
    let env = vec![
        ("CODEX_PATH".to_owned(), codex.display().to_string()),
        (
            "DISABLE_MCP_CONFIG_FILTERING".to_owned(),
            "true".to_owned(),
        ),
    ];
    Some((argv, env))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adapter_is_embedded_and_stamp_is_stable() {
        assert!(ADAPTER_JS.len() > 1_000_000, "adapter 应完整编进二进制");
        assert_eq!(adapter_stamp(), adapter_stamp(), "stamp 必须确定");
        assert!(adapter_stamp().starts_with(ADAPTER_VERSION));
    }

    #[test]
    fn runnable_rejects_missing_and_dirs() {
        assert!(!runnable(Path::new("/nonexistent/codex")));
        assert!(!runnable(Path::new("/")));
    }

    #[test]
    fn launch_returns_none_or_consistent_pair() {
        // 本机没装齐时允许 None；有值时 argv 必须是 [node, adapter]、env 带 CODEX_PATH。
        if let Some((argv, env)) = launch() {
            assert_eq!(argv.len(), 2, "argv = [node, adapter.js]");
            assert!(argv[1].ends_with("index.js"));
            assert!(Path::new(&argv[1]).is_file(), "adapter 必须已落盘");
            let cp = env
                .iter()
                .find(|(k, _)| k == "CODEX_PATH")
                .map(|(_, v)| v)
                .expect("env 带 CODEX_PATH");
            assert_eq!(Path::new(cp), codex_executable().unwrap());
            // 同名 MCP 去重必须关：否则本地 config.toml 里的旧 projecty（失效 key）
            // 会顶掉动态注入的那条，工具全部 401。见 `launch()` 里的说明。
            assert!(
                env.iter().any(|(k, v)| k == "DISABLE_MCP_CONFIG_FILTERING" && v == "true"),
                "env 必须关掉 adapter 的同名 MCP 过滤"
            );
        }
    }

    /// 本机装了 codex + node 时，探测与桥接必须真的能拼出可用命令。
    /// 没装的机器（CI）上 skip —— 用门禁条件而非 `#[ignore]`，免得真机上跑成空测。
    #[test]
    fn bridge_is_usable_when_codex_is_installed() {
        if codex_executable().is_none() || crate::clients::program_path("node").is_none() {
            return; // 没装齐，本机不适用这条
        }
        let (argv, env) = launch().expect("装了 codex + node 就该拼得出启动命令");
        assert!(Path::new(&argv[0]).is_file(), "node 路径应存在");
        assert!(Path::new(&argv[1]).is_file(), "adapter 应已落盘");
        assert!(env.iter().any(|(k, v)| k == "CODEX_PATH" && Path::new(v).is_file()));
    }
}
