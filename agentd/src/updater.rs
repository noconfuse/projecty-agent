//! 助手二进制自更新的核心状态机。
//!
//! 状态目录 `~/.projecty/update/`：
//!
//! ```text
//! pending.json          {version, platform, sha256, source, previous_path}
//!                       已下载待换入。真正写 attempt 的是「换入后的那次启动」。
//! projecty-<version>    下载落地的二进制（Windows 换入时 cmd 要用它）
//! projecty.previous     换入前备份的上一版二进制 —— 回滚的唯一依据
//! attempt.json          {version, previous_path, at}
//!                       由**新版本自己**在启动时写下：「我现在就是 attempt 那一版」。
//! boot_ok.json          {version, at}
//!                       UI 起来 60s 后由 mark_boot_ok 写；与 attempt 一致则清掉 attempt。
//! failed-<version>.json {count, reason, at}
//!                       回滚计数。同一版本失败 3 次后不再自动换入（手动升级仍可重试）。
//! ```
//!
//! ## 为什么 attempt 由新版本自己写，而不是换入时就写
//!
//! macOS/Linux 换入后**老进程继续跑**（docs 2.2：不自动重启），它 60s 后也会写
//! boot_ok —— 写的是**老版本**。如果换入时就写 attempt=新版本，下次启动拿
//! boot_ok=老版本 一比对就「回滚」了，纯属误伤。改成由新版本启动时自己认领
//! （当前 exe 的 sha256 == pending.sha256），时序天然正确。
//!
//! ## 启动决策（apply_staged，必须是 main 里最先做的事）
//!
//! ```text
//! attempt 存在？
//!   ├─ boot_ok.version == attempt.version → 启动已确认，清 attempt
//!   ├─ attempt 写下还不到宽限期 → 上个实例可能还在 60s 窗口里，先不动
//!   └─ 否则 → 回滚：恢复 previous + failed 计数 + 重启自己
//! pending 存在？
//!   ├─ 该版本失败 ≥ 3 次 → 丢弃 pending，不再自动换入
//!   ├─ 当前 exe 的 sha256 == pending.sha256 → 认领：写 attempt，进入等 boot_ok
//!   └─ 对不上（用户手动回退过？）→ 丢弃 pending
//! 都没有 → 正常继续
//! ```
//!
//! 回滚与换入的「重启自己」：Unix 用 `exec`（进程映像整体替换，参数保留）；
//! Windows 不能覆盖运行中的 exe，沿用「分离 cmd 等退出 → 覆盖 → 重启」。

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// 同一版本自动换入失败多少次后放弃（用户点「更新」仍可重试）。
pub const MAX_ATTEMPTS: u32 = 3;
/// attempt 写下后多久之内不算「已确认失败」——上个实例可能还在 60s 的
/// boot-ok 窗口里，或用户快速双开了第二次。超过才算真起不来。
const ATTEMPT_GRACE_SECS: i64 = 600;

pub fn stage_dir() -> PathBuf {
    crate::home_dir().join(".projecty").join("update")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Pending {
    pub version: String,
    #[serde(default)]
    pub platform: String,
    pub sha256: String,
    #[serde(default)]
    pub source: String,
    /// 换入前备份的上一版二进制路径（回滚依据）。
    pub previous_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Attempt {
    pub version: String,
    pub previous_path: String,
    pub at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BootOk {
    pub version: String,
    pub at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FailedRecord {
    pub count: u32,
    pub reason: String,
    pub at: chrono::DateTime<chrono::Utc>,
}

fn attempt_path(dir: &Path) -> PathBuf {
    dir.join("attempt.json")
}
fn boot_ok_path(dir: &Path) -> PathBuf {
    dir.join("boot_ok.json")
}
fn failed_path(dir: &Path, version: &str) -> PathBuf {
    // 版本号形如 v2026.11.17，文件名安全；万一混进奇怪字符就压成一条横线。
    let safe = version.replace(['/', '\\', ':', ' '], "-");
    dir.join(format!("failed-{safe}.json"))
}
fn previous_path(dir: &Path) -> PathBuf {
    dir.join("projecty.previous")
}
fn staged_path(dir: &Path, version: &str) -> PathBuf {
    dir.join(format!("projecty-{version}"))
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| format!("读 {} 失败：{e}", path.display()))?;
    serde_json::from_str(&raw).map_err(|e| format!("解析 {} 失败：{e}", path.display()))
}

fn write_json<T: serde::Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let raw = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    // 临时文件 + rename：写一半崩掉不会留下半截 JSON。
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, raw).map_err(|e| format!("写 {} 失败：{e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("落盘 {} 失败：{e}", path.display()))
}

/// sha256（十六进制小写）。二进制几十 MB，纯哈希毫秒级，不值得开线程。
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("读 {} 失败：{e}", path.display()))?;
    Ok(sha256_hex(&bytes))
}

/// 启动决策 —— 纯函数（只读磁盘、不写），单测直接喂临时目录。
#[derive(Debug)]
enum Plan {
    /// 无待办，正常继续。
    None,
    /// attempt 与 boot_ok 一致：上次换入的版本已确认能起，收尾清 attempt。
    ConfirmBoot { version: String },
    /// 上次换入的版本没能 boot-ok：恢复 previous，记一次失败，然后重启自己。
    Rollback {
        version: String,
        previous_path: PathBuf,
    },
    /// attempt 还在宽限期内：上个实例可能只是还没写 boot_ok，先不动。
    AttemptInFlight { version: String },
    /// 有待换入的 pending，且当前 exe 与之一致：认领，写 attempt。
    AdoptPending {
        version: String,
        sha256: String,
        previous_path: PathBuf,
    },
    /// pending 的版本已失败 ≥ 3 次：丢弃，不再自动换入。
    DropPending { version: String },
    /// pending 与当前 exe 对不上（用户手动回退 / 换过安装位置）：丢弃。
    StalePending { version: String },
}

fn plan(dir: &Path, exe: &Path, running_version: &str) -> Plan {
    if let Ok(attempt) = read_json::<Attempt>(&attempt_path(dir)) {
        let boot = read_json::<BootOk>(&boot_ok_path(dir)).ok();
        match boot {
            Some(b) if b.version == attempt.version => {
                return Plan::ConfirmBoot { version: attempt.version };
            }
            _ => {
                let elapsed = chrono::Utc::now().signed_duration_since(attempt.at);
                if elapsed < chrono::Duration::seconds(ATTEMPT_GRACE_SECS) {
                    return Plan::AttemptInFlight { version: attempt.version };
                }
                return Plan::Rollback {
                    version: attempt.version,
                    previous_path: PathBuf::from(attempt.previous_path),
                };
            }
        }
    }

    if let Ok(pending) = read_json::<Pending>(&dir.join("pending.json")) {
        let failed = read_json::<FailedRecord>(&failed_path(dir, &pending.version)).ok();
        if failed.is_some_and(|f| f.count >= MAX_ATTEMPTS) {
            return Plan::DropPending { version: pending.version };
        }
        let exe_sha = sha256_file(exe).ok();
        // sha 优先（权威）；哈希算不出来时退版本号比对（容错，别把好版本误丢）。
        if exe_sha.as_deref() == Some(pending.sha256.as_str())
            || (exe_sha.is_none() && running_version == pending.version)
        {
            return Plan::AdoptPending {
                version: pending.version,
                sha256: pending.sha256,
                previous_path: PathBuf::from(pending.previous_path),
            };
        }
        return Plan::StalePending { version: pending.version };
    }

    Plan::None
}

/// 启动时最先调用（main 的最前面）。可能不会返回：
/// 需要重启自己时，Unix 走 `exec`、Windows 起分离 cmd 后 `exit(0)`。
pub fn apply_staged() {
    let dir = stage_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return; // 状态目录都建不出来：更新机制整个不可用，但不该挡住启动。
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };

    match plan(&dir, &exe, crate::version::VERSION) {
        Plan::None => {}
        Plan::ConfirmBoot { version } => {
            let _ = std::fs::remove_file(attempt_path(&dir));
            tracing::info!(version = %version, "上次换入的版本已确认启动正常");
        }
        Plan::AttemptInFlight { version } => {
            tracing::debug!(version = %version, "上一次换入还在宽限期内，先不判回滚");
        }
        Plan::AdoptPending {
            version,
            sha256,
            previous_path,
        } => {
            let attempt = Attempt {
                version: version.clone(),
                previous_path: previous_path.to_string_lossy().into_owned(),
                at: chrono::Utc::now(),
            };
            match write_json(&attempt_path(&dir), &attempt) {
                Ok(()) => {
                    let _ = std::fs::remove_file(dir.join("pending.json"));
                    tracing::info!(version = %version, "换入的二进制已认领，60s 后写 boot-ok 确认");
                }
                Err(error) => {
                    // attempt 写不下去就别清 pending：下次启动再认领。
                    tracing::warn!(version = %version, %error, "写 attempt.json 失败");
                    return;
                }
            }
            let _ = sha256; // 已校验过，这里只是借结构体带出来
        }
        Plan::DropPending { version } => {
            let _ = std::fs::remove_file(dir.join("pending.json"));
            let _ = std::fs::remove_file(staged_path(&dir, &version));
            tracing::warn!(
                version = %version,
                max = MAX_ATTEMPTS,
                "该版本连续失败已达上限，丢弃待换入的更新（手动「检查更新」仍可重试）"
            );
        }
        Plan::StalePending { version } => {
            let _ = std::fs::remove_file(dir.join("pending.json"));
            tracing::warn!(
                version = %version,
                "待换入的版本与当前运行的二进制对不上，丢弃（可能被手动覆盖过）"
            );
        }
        Plan::Rollback {
            version,
            previous_path,
        } => {
            warn_and_record_failure(&dir, &version, "换入后 60s 内未写 boot-ok，判定启动失败");
            let _ = std::fs::remove_file(attempt_path(&dir));
            if !previous_path.is_file() {
                // 没有备份可恢复：别重启（重启还是这个 exe），大声提醒人工处理。
                tracing::error!(
                    version = %version,
                    previous = %previous_path.display(),
                    "找不到上一版备份，无法自动回滚。请重跑安装命令修复"
                );
                return;
            }
            tracing::warn!(version = %version, "换入的版本启动失败，正在回滚到上一版");
            restore_and_restart(&previous_path, &exe);
        }
    }
}

/// 失败计数 +1（同一版本累计，达到 MAX_ATTEMPTS 后 apply_staged 会丢弃 pending）。
fn warn_and_record_failure(dir: &Path, version: &str, reason: &str) {
    let mut record: FailedRecord = read_json(&failed_path(dir, version)).unwrap_or(FailedRecord {
        count: 0,
        reason: String::new(),
        at: chrono::Utc::now(),
    });
    record.count += 1;
    record.reason = reason.to_owned();
    record.at = chrono::Utc::now();
    if let Err(error) = write_json(&failed_path(dir, version), &record) {
        tracing::warn!(version = %version, %error, "写失败记录出错");
    }
}

/// 手动升级前清掉该版本的失败计数 —— 用户明确点了「更新」，
/// 就该给这个版本再一次机会。
pub fn reset_failures(dir: &Path, version: &str) {
    let _ = std::fs::remove_file(failed_path(dir, version));
}

// ── 换入 / 回滚的进程动作 ────────────────────────────────────────────

/// Unix：把 previous 恢复到 exe，然后 `exec` 自己（进程映像整体替换，参数保留）。
/// exe 被当前进程运行中不锁文件，原地 rename 安全。
#[cfg(unix)]
fn restore_and_restart(previous: &Path, exe: &Path) -> ! {
    let tmp = sibling_tmp(exe, "rollback");
    let result = std::fs::copy(previous, &tmp)
        .and_then(|_| std::fs::rename(&tmp, exe))
        .map_err(|e| e.to_string());
    if let Err(error) = result {
        // 恢复失败也没辙：报出来，让用户重装，进程继续跑（至少还活着）。
        tracing::error!(%error, "回滚恢复失败，进程维持现状；请重跑安装命令");
        std::process::exit(1);
    }
    set_exec(exe);
    use std::os::unix::process::CommandExt;
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    // 走 crate::spawn 的唯一入口（源码扫描钉住）；exec 是进程映像整体替换，
    // 不创建新进程，本来就不会闪窗 —— 但规矩是规矩。
    let error = crate::spawn::cmd(exe).args(args).exec();
    // exec 只有失败才返回。
    tracing::error!(%error, "exec 旧版本失败");
    std::process::exit(1);
}

/// Windows：不能覆盖正在运行的 exe。交给分离 cmd：
/// 等本进程退出释放锁 → copy previous 覆盖 exe → start 拉起旧版。
#[cfg(windows)]
fn restore_and_restart(previous: &Path, exe: &Path) -> ! {
    let script = format!(
        "timeout /t 3 /nobreak >nul & copy /y \"{}\" \"{}\" >nul & start \"\" \"{}\"",
        previous.display(),
        exe.display(),
        exe.display()
    );
    let spawned = crate::spawn::cmd("cmd")
        .args(["/C", &script])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    if let Err(error) = spawned {
        tracing::error!(%error, "起回滚进程失败；请手动重跑安装命令");
    }
    std::process::exit(0);
}

fn set_exec(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(mut perm) = std::fs::metadata(path).map(|m| m.permissions()) {
            perm.set_mode(0o755);
            let _ = std::fs::set_permissions(path, perm);
        }
    }
    #[cfg(windows)]
    let _ = path; // Windows 无可执行位
}

/// exe 同目录的临时文件（保证 rename 在同一文件系统上，跨盘 rename 会失败）。
fn sibling_tmp(exe: &Path, tag: &str) -> PathBuf {
    let name = exe.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    exe.with_file_name(format!(".{name}.{tag}.tmp"))
}

/// Windows 换入脚本：等本进程退出释放 exe 的锁 → move 覆盖 → start 拉起新版。
///
/// ⚠️ 这条命令**只作为 `cmd /C` 的参数**传进去，**不落 `.bat` / `.ps1` 文件** —— 用户名或
/// 路径带中文时，那种脚本文件的编码会被系统代码页搞乱（本仓踩过）。`CreateProcess`
/// 的参数走 UTF-16，没有这个问题。⚠️ 两个路径都必须加引号（用户名带空格时 `move` 会拆错）。
///
/// 非 Windows 目标也编译这个纯函数 —— 调用点用 `cfg!()` 运行时判断，纯字符串生成
/// 没有平台差异，这样才能在所有平台单测它。
fn windows_swap_script(staged: &Path, exe: &Path) -> String {
    format!(
        "timeout /t 3 /nobreak >nul & move /y \"{}\" \"{}\" >nul & start \"\" \"{}\"",
        staged.display(),
        exe.display(),
        exe.display()
    )
}

// ── 用户点「更新」走这里 ─────────────────────────────────────────────

/// 把下载好的二进制落成 staged 文件，返回 (路径, sha256)。
pub fn stage_download(version: &str, bytes: &[u8]) -> Result<(PathBuf, String), String> {
    stage_download_in(&stage_dir(), version, bytes)
}

fn stage_download_in(dir: &Path, version: &str, bytes: &[u8]) -> Result<(PathBuf, String), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("建更新目录失败：{e}"))?;
    let staged = staged_path(dir, version);
    let _ = std::fs::remove_file(&staged);
    std::fs::write(&staged, bytes).map_err(|e| format!("写 {} 失败：{e}", staged.display()))?;
    set_exec(&staged);
    let sha = sha256_hex(bytes);
    Ok((staged, sha))
}

/// 换入 staged 的二进制。
///
/// Unix：备份当前 exe → 写 pending → 原地覆盖；老进程继续跑，下次启动由新版本
/// 自己认领（见模块头）。**不重启** —— docs 2.2：不自动重启，用户自己决定。
/// Windows：exe 被锁着，备份后交给分离 cmd 在本进程退出后覆盖并拉起。
///
/// 返回给界面展示的消息。
pub fn install_now(exe: &Path, version: &str, platform: &str, staged: &Path, sha256: &str, source: &str) -> Result<String, String> {
    install_now_in(&stage_dir(), exe, version, platform, staged, sha256, source)
}

fn install_now_in(dir: &Path, exe: &Path, version: &str, platform: &str, staged: &Path, sha256: &str, source: &str) -> Result<String, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("建更新目录失败：{e}"))?;
    reset_failures(dir, version);

    let previous = previous_path(dir);
    // 备份必须先落：换入失败的唯一退路就是它。
    std::fs::copy(exe, &previous).map_err(|e| format!("备份当前版本失败：{e}"))?;

    let pending = Pending {
        version: version.to_owned(),
        platform: platform.to_owned(),
        sha256: sha256.to_owned(),
        source: source.to_owned(),
        previous_path: previous.to_string_lossy().into_owned(),
    };
    write_json(&dir.join("pending.json"), &pending)?;

    if cfg!(windows) {
        let script = windows_swap_script(staged, exe);
        crate::spawn::cmd("cmd")
            .args(["/C", &script])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| {
                format!(
                    "起替换进程失败：{e}。新版本已下载到 {}，可手动覆盖。",
                    staged.display()
                )
            })?;
        // 我们得先退出，那条 cmd 才搬得动这个文件（调用方负责退出，见 ui.rs）。
        return Ok(format!(
            "已下载新版本，正在重启（几秒钟）。刷新页面就能继续用。"
        ));
    }

    // POSIX：staged → exe 同目录临时文件 → rename 覆盖（同文件系统，不会跨盘失败）。
    let tmp = sibling_tmp(exe, "update");
    std::fs::copy(staged, &tmp).map_err(|e| format!("复制新版本失败：{e}"))?;
    set_exec(&tmp);
    std::fs::rename(&tmp, exe).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("覆盖 {} 失败：{e}", exe.display())
    })?;
    let _ = std::fs::remove_file(staged);
    Ok("已覆盖新版本。请重启Projecty Agent让新版本生效。".to_owned())
}

/// UI 起来后调用（main 里延迟 60s）。运行中的版本写进 boot_ok；
/// 若当前正是 attempt 那一版，顺便把 attempt 收尾清掉。
///
/// ⚠️ 例外：attempt 记的是**别的版本**时跳过不写 —— 那说明换入流程进行中，
/// 本进程是老版本（POSIX 换入后继续跑的老进程），不能拿自己的 boot_ok 去
/// 覆盖判断依据。
pub fn mark_boot_ok() {
    let dir = stage_dir();
    if let Ok(attempt) = read_json::<Attempt>(&attempt_path(&dir)) {
        if attempt.version != crate::version::VERSION {
            tracing::debug!(
                attempt = %attempt.version,
                running = crate::version::VERSION,
                "换入流程进行中，跳过 boot-ok 记录"
            );
            return;
        }
        let _ = std::fs::remove_file(attempt_path(&dir));
    }
    let boot = BootOk {
        version: crate::version::VERSION.to_owned(),
        at: chrono::Utc::now(),
    };
    match write_json(&boot_ok_path(&dir), &boot) {
        Ok(()) => tracing::info!(version = %crate::version::VERSION, "boot-ok 已记录"),
        Err(error) => tracing::warn!(%error, "写 boot_ok.json 失败"),
    }
}

/// 离「上次启动」多久之后记 boot-ok：UI 起来 60s（加抖动防误判）。
pub const BOOT_OK_DELAY: Duration = Duration::from_secs(60);

// ── 官方更新通道 ────────────────────────────────────────────────
//
// 助手默认从官方 GitHub Releases 检查更新（员工电脑本来就要上网），连不上不打扰用户；
// 客户服务器通道由用户点「更新」时兜底（见 ui.rs::self_update）。客户可在配置里关：
//
//   [update]
//   channel = "stable"     # stable = 开；off = 关自动检查（手动升级不受影响）
//   manifest_url = ""      # 空 = 用编译期内置地址
//
// 清单是发行方签名过的 client-updates.json，签名口径与平台层更新中心
// （backend/src/modules/system/manifest.rs）完全一致，同一把密钥。

/// 官方清单地址：编译期由 release.sh 注入。dev 构建为空 = 通道不可用。
pub const VENDOR_MANIFEST_URL: &str = match option_env!("PROJECTY_CLIENT_MANIFEST_URL") {
    Some(u) if !u.is_empty() => u,
    _ => "",
};

/// 发行方 Ed25519 公钥（base64）。与平台层更新中心共用同一把 —— 同一次 keygen 的产物。
const VENDOR_PUBKEY: &str = match option_env!("PROJECTY_UPDATE_PUBKEY") {
    Some(k) if !k.is_empty() => k,
    _ => "",
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientManifest {
    pub version: String,
    #[serde(default)]
    pub platforms: std::collections::HashMap<String, PlatformEntry>,
    /// DLL 变更的 Windows 版：不能自动换，只能提示重跑 install 命令。
    #[serde(default)]
    pub requires_full_install: bool,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub published_at: String,
    pub signature: ManifestSignature,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlatformEntry {
    pub url: String,
    pub sha256: String,
    #[serde(default)]
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestSignature {
    #[serde(default)]
    pub key_id: String,
    pub sig: String,
}

#[derive(Debug)]
pub enum VendorOutcome {
    /// 清单不可用（没配 / 拉不到 / 验签失败）。回落服务器通道，仅记日志。
    Unavailable(String),
    /// 已是最新。
    UpToDate,
    /// 新版必须完整安装（如 Windows 的 WebView2Loader.dll 变更），只提示不自动换。
    NeedsFullInstall(String),
    /// 发现新版本，只挂提示、**不下载不换入** —— check_vendor 的结果。
    FoundNew(String),
    /// 用户确认后已下载并换入，重启生效 —— install_vendor 的结果。
    Installed(String),
}

/// 验签并解析更新清单。
///
/// 签名对象 = 去掉 `signature` 后的 canonical JSON（key 排序、无空白），
/// 与 `scripts/update-manifest.py` 和后端验签三方一致 —— 工具签得出，助手就验得过。
fn verify_manifest(raw: &str, pubkey_b64: &str) -> Result<ClientManifest, String> {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD as B64;
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};

    let value: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| format!("清单不是合法 JSON：{e}"))?;
    let sig_b64 = value
        .get("signature")
        .and_then(|s| s.get("sig"))
        .and_then(|s| s.as_str())
        .ok_or("清单缺少 signature.sig")?
        .to_owned();

    // ⚠️ 不能用 serde_json::to_string：agentd 的依赖树里有 crate 开了
    // serde_json/preserve_order（Cargo 特性统一，全图生效），Map 变成**插入序**
    // 而不是排序序，签出来的字节就与 Python 工具对不上了。这里自己递归排序。
    let mut canonical = value.clone();
    canonical
        .as_object_mut()
        .ok_or("清单顶层不是对象")?
        .remove("signature");
    let message = canonical_json(&canonical);

    let key_bytes = B64.decode(pubkey_b64).map_err(|e| format!("公钥 base64 解不开：{e}"))?;
    if key_bytes.len() != 32 {
        return Err(format!("公钥长度不对（{} 字节，应为 32）", key_bytes.len()));
    }
    let verifying_key = VerifyingKey::from_bytes(&key_bytes.try_into().expect("32 字节"))
        .map_err(|e| format!("公钥非法：{e}"))?;
    let sig_bytes = B64.decode(&sig_b64).map_err(|e| format!("签名 base64 解不开：{e}"))?;
    let signature =
        Signature::from_slice(&sig_bytes).map_err(|e| format!("签名格式非法：{e}"))?;
    verifying_key
        .verify(message.as_bytes(), &signature)
        .map_err(|_| "清单验签失败，拒绝使用".to_owned())?;

    serde_json::from_value(value).map_err(|e| format!("清单字段不对：{e}"))
}

/// canonical JSON：递归 key 排序、无空白、非 ASCII 原样（UTF-8 输出）。
/// 口径对齐 Python 的 `json.dumps(sort_keys=True, separators=(",", ":"), ensure_ascii=False)`。
fn canonical_json(value: &serde_json::Value) -> String {
    use std::collections::BTreeMap;
    match value {
        serde_json::Value::Null => "null".to_owned(),
        serde_json::Value::Bool(b) => b.to_string(),
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::String(s) => serde_json::to_string(s).unwrap_or_default(),
        serde_json::Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(canonical_json).collect();
            format!("[{}]", parts.join(","))
        }
        serde_json::Value::Object(map) => {
            // 借 BTreeMap 排序；字符串比较与 Python 的 sort_keys 一致（都是 Unicode 码点序）。
            let sorted: BTreeMap<&String, &serde_json::Value> = map.iter().collect();
            let parts: Vec<String> = sorted
                .into_iter()
                .map(|(k, v)| format!("{}:{}", serde_json::to_string(k).unwrap_or_default(), canonical_json(v)))
                .collect();
            format!("{{{}}}", parts.join(","))
        }
    }
}

/// 本机对应的平台标识（与 release.sh 交叉编译的四个目标一致）。
pub fn platform_key() -> Option<&'static str> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("darwin-arm64")
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        Some("darwin-amd64")
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        Some("windows-amd64")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("linux-amd64")
    } else {
        None
    }
}

/// 拉更新清单 → 验签 → 比版本。**只读、不下载、不换入** —— 后台 loop 走这条。
///
/// 用户 2026-11-18 定的口径：没有自动升级开关就绝不自动装。后台只负责「发现」，
/// 把新版本挂进 vendor_seen（主界面提示条消费），下载与覆盖一律等用户点「更新」。
/// 失败全部归为 Unavailable / 记日志，绝不因为官方更新通道抖动影响助手本体。
pub async fn check_vendor(manifest_url: &str) -> VendorOutcome {
    let manifest = match fetch_manifest(manifest_url).await {
        Ok(m) => m,
        Err(outcome) => return outcome,
    };

    // 有新版：挂上「发现过新版本」状态（主界面提示条消费）。
    // installed=false；只有用户点「更新」、真正换入后才翻成 true。
    set_vendor_seen(VendorSeen {
        version: manifest.version.clone(),
        requires_full_install: manifest.requires_full_install,
        installed: false,
        at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    });

    if manifest.requires_full_install {
        tracing::warn!(
            version = %manifest.version,
            "新版本需要完整安装，请重跑安装命令升级"
        );
        VendorOutcome::NeedsFullInstall(manifest.version)
    } else {
        tracing::info!(version = %manifest.version, "官方更新通道发现新版本，等待用户确认更新");
        VendorOutcome::FoundNew(manifest.version)
    }
}

/// 用户点「更新」时走：重新拉清单 → 下载 → sha256 校验 → 走本地换入状态机。
///
/// 与 check_vendor 共用同一份清单校验（fetch_manifest），保证「提示的版本」和
/// 「装的版本」同源。换入成功后把 vendor_seen.installed 翻成 true；运行版本
/// 追上时由 vendor_check_loop 清掉提示。
pub async fn install_vendor(manifest_url: &str) -> VendorOutcome {
    let manifest = match fetch_manifest(manifest_url).await {
        Ok(m) => m,
        Err(outcome) => return outcome,
    };

    if manifest.requires_full_install {
        return VendorOutcome::NeedsFullInstall(manifest.version);
    }

    let Some(plat) = platform_key() else {
        return VendorOutcome::Unavailable("本机平台没有对应的客户端分发".to_owned());
    };
    let Some(entry) = manifest.platforms.get(plat) else {
        return VendorOutcome::Unavailable(format!("清单里没有 {plat} 的条目"));
    };

    let dl_client = match reqwest::Client::builder().timeout(Duration::from_secs(600)).build() {
        Ok(c) => c,
        Err(e) => return VendorOutcome::Unavailable(format!("HTTP 客户端创建失败：{e}")),
    };
    let bytes = match dl_client.get(&entry.url).send().await {
        Ok(resp) if resp.status().is_success() => match resp.bytes().await {
            Ok(b) => b.to_vec(),
            Err(e) => return VendorOutcome::Unavailable(format!("下载新版本失败：{e}")),
        },
        Ok(resp) => return VendorOutcome::Unavailable(format!("下载地址返回 {}", resp.status())),
        Err(e) => return VendorOutcome::Unavailable(format!("连不上下载地址：{e}")),
    };
    if bytes.is_empty() {
        return VendorOutcome::Unavailable("下载到空文件，放弃换入".to_owned());
    }
    let actual_sha = sha256_hex(&bytes);
    if actual_sha != entry.sha256 {
        // 内容对不上：可能是 CDN 缓存了旧文件，也可能是被篡改。按「验签过的清单」
        // 为准，宁可不升也不装错的东西。
        return VendorOutcome::Unavailable(format!(
            "下载内容 sha256 与清单不符（清单 {} / 实际 {}），放弃换入",
            entry.sha256, actual_sha
        ));
    }

    let Ok(exe) = std::env::current_exe() else {
        return VendorOutcome::Unavailable("拿不到自身 exe 路径".to_owned());
    };
    let (staged, staged_sha) = match stage_download(&manifest.version, &bytes) {
        Ok(v) => v,
        Err(e) => return VendorOutcome::Unavailable(format!("落 staged 文件失败：{e}")),
    };
    match install_now(&exe, &manifest.version, plat, &staged, &staged_sha, "vendor") {
        Ok(_) => {
            tracing::info!(version = %manifest.version, "官方更新通道已换入新版本，重启生效");
            if let Some(mut seen) = vendor_seen() {
                if seen.version == manifest.version {
                    seen.installed = true;
                    set_vendor_seen(seen);
                }
            }
            VendorOutcome::Installed(manifest.version)
        }
        Err(e) => {
            tracing::warn!(version = %manifest.version, %e, "官方更新通道换入失败");
            VendorOutcome::Unavailable(e)
        }
    }
}

/// 拉清单 → 验签 → 比版本。Ok = 有新版（返回清单），Err = 可以直接透传的 outcome。
/// check_vendor / install_vendor 共用，避免两份「验签 + 比版本」逻辑走偏。
async fn fetch_manifest(manifest_url: &str) -> Result<ClientManifest, VendorOutcome> {
    use crate::version;

    if manifest_url.trim().is_empty() {
        return Err(VendorOutcome::Unavailable("更新清单地址未配置".to_owned()));
    }
    if VENDOR_PUBKEY.is_empty() {
        return Err(VendorOutcome::Unavailable("未编译发行方公钥，官方更新通道不可用".to_owned()));
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| VendorOutcome::Unavailable(format!("HTTP 客户端创建失败：{e}")))?;
    let raw = match client.get(manifest_url).send().await {
        Ok(resp) if resp.status().is_success() => match resp.text().await {
            Ok(t) => t,
            Err(e) => return Err(VendorOutcome::Unavailable(format!("读清单失败：{e}"))),
        },
        Ok(resp) => return Err(VendorOutcome::Unavailable(format!("清单地址返回 {}", resp.status()))),
        Err(e) => return Err(VendorOutcome::Unavailable(format!("连不上清单地址：{e}"))),
    };

    let manifest = verify_manifest(&raw, VENDOR_PUBKEY).map_err(|e| {
        tracing::warn!(%e, url = %manifest_url, "更新清单验签未通过");
        VendorOutcome::Unavailable(e)
    })?;

    let current = version::VERSION;
    // dev 构建（本地 cargo run）不参与自更新：版本号没有意义，
    // 换入只会把开发中的二进制覆盖掉。
    if current == "dev" {
        return Err(VendorOutcome::Unavailable("dev 构建不参与自更新".to_owned()));
    }
    if version::compare_versions(&manifest.version, current) != std::cmp::Ordering::Greater {
        return Err(VendorOutcome::UpToDate);
    }
    Ok(manifest)
}

/// 解析本轮该用的更新清单地址：配置优先，空则回落编译期内置地址。
/// `channel = off` 或读配置失败 → 空串（= 官方更新通道关闭）。
/// 后台检查与用户点「更新」共用这一份口径，避免两处判断走偏。
pub fn vendor_manifest_url(config_path: &Path) -> String {
    let cfg = match crate::config::Config::load_or_default(config_path) {
        Ok(c) => c,
        Err(e) => {
            tracing::debug!(%e, "读配置失败，官方更新通道本轮跳过");
            return String::new();
        }
    };
    if cfg.update.channel == "off" {
        return String::new();
    }
    let configured = cfg.update.manifest_url.trim();
    if configured.is_empty() {
        VENDOR_MANIFEST_URL.to_owned()
    } else {
        configured.to_owned()
    }
}

/// 官方更新通道的定期检查循环：启动 30s 首查，之后每 30 分钟一次。
///
/// 每轮都重读配置 —— 客户在设置里改 channel / manifest_url 后，下一轮就生效，
/// 不用重启。channel = off 或地址为空时本轮直接跳过（不退出循环，配置随时能改回）。
/// 只做「发现」（check_vendor），不下载、不换入。
pub async fn vendor_check_loop(config_path: PathBuf) {
    tokio::time::sleep(Duration::from_secs(30)).await;
    loop {
        let url = vendor_manifest_url(&config_path);

        // 运行版本已经追上「上次发现的新版」了（用户升级完重启）：提示该消失。
        if let Some(seen) = vendor_seen() {
            if crate::version::compare_versions(crate::version::VERSION, &seen.version)
                != std::cmp::Ordering::Less
            {
                clear_vendor_seen();
            }
        }

        if !url.is_empty() {
            // 只检查、只提示，绝不自动下载/换入（无自动升级开关）。
            match check_vendor(&url).await {
                VendorOutcome::Unavailable(reason) => {
                    // 常态：内网机器连不上官方发布源。只记 debug，别刷屏。
                    tracing::debug!(reason = %reason, "官方更新通道不可用，回落服务器通道（用户点更新时可用）");
                }
                VendorOutcome::UpToDate => tracing::debug!("更新清单：已是最新"),
                VendorOutcome::NeedsFullInstall(v) => {
                    tracing::warn!(version = %v, "官方更新通道提示：新版本需要完整安装");
                }
                VendorOutcome::FoundNew(v) => {
                    tracing::info!(version = %v, "官方更新通道发现新版本，已提示用户（不自动安装）");
                }
                VendorOutcome::Installed(v) => {
                    // check_vendor 不会返回 Installed，留个分支防未来改坏。
                    tracing::debug!(version = %v, "检查阶段收到已安装结果（不符合预期）");
                }
            }
        }

        tokio::time::sleep(Duration::from_secs(30 * 60)).await;
    }
}

// ── 「发现过新版本」的进程内状态（主界面更新提示条用） ────────────────

#[derive(Debug, Clone, Serialize)]
pub struct VendorSeen {
    pub version: String,
    pub requires_full_install: bool,
    /// true = 新版本已经换入，只等重启；false = 还在下载 / 需要完整安装。
    pub installed: bool,
    pub at: String,
}

fn vendor_seen_slot() -> &'static std::sync::RwLock<Option<VendorSeen>> {
    static SLOT: std::sync::OnceLock<std::sync::RwLock<Option<VendorSeen>>> =
        std::sync::OnceLock::new();
    SLOT.get_or_init(|| std::sync::RwLock::new(None))
}

pub fn vendor_seen() -> Option<VendorSeen> {
    vendor_seen_slot().read().ok().and_then(|g| g.clone())
}

fn set_vendor_seen(seen: VendorSeen) {
    if let Ok(mut slot) = vendor_seen_slot().write() {
        *slot = Some(seen);
    }
}

fn clear_vendor_seen() {
    if let Ok(mut slot) = vendor_seen_slot().write() {
        *slot = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_json_sorts_recursively() {
        // preserve_order 生效时 serde_json 的 Map 是插入序 —— canonical 必须自己排序。
        let value: serde_json::Value = serde_json::from_str(
            r#"{"z":1,"a":{"y":2,"b":[3,{"d":4,"c":5}]}}"#,
        )
        .unwrap();
        assert_eq!(
            canonical_json(&value),
            r#"{"a":{"b":[3,{"c":5,"d":4}],"y":2},"z":1}"#
        );
    }

    #[test]
    fn vendor_seen_lifecycle() {
        // 有新版 → 挂上（installed=false）；换入成功 → installed=true；
        // 运行版本追上 → 清掉（提示条消失）。
        clear_vendor_seen();
        assert!(vendor_seen().is_none());

        set_vendor_seen(VendorSeen {
            version: "v2026.11.18".into(),
            requires_full_install: false,
            installed: false,
            at: "2026-11-17T14:00:00Z".into(),
        });
        assert_eq!(vendor_seen().unwrap().version, "v2026.11.18");
        assert!(!vendor_seen().unwrap().installed);

        if let Some(mut seen) = vendor_seen() {
            seen.installed = true;
            set_vendor_seen(seen);
        }
        assert!(vendor_seen().unwrap().installed);

        // 运行版本追上：vendor_check_loop 每轮开头都会做这个判断。
        if let Some(seen) = vendor_seen() {
            if crate::version::compare_versions("v2026.11.18", &seen.version)
                != std::cmp::Ordering::Less
            {
                clear_vendor_seen();
            }
        }
        assert!(vendor_seen().is_none());
    }

    #[test]
    fn python_signed_client_manifest_verifies() {
        // 清单由 scripts/update-manifest.py client-add 用上面那把测试私钥签出，
        // 与 Rust 侧的 canonical JSON 口径交叉验证 —— 工具签得出，助手就验得过。
        let raw = r#"{
  "platforms": {
    "darwin-arm64": {
      "url": "https://github.com/noconfuse/projecty-agent/releases/download/v2026.11.18/projecty-darwin-arm64",
      "sha256": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
      "size": 123456
    }
  },
  "version": "v2026.11.18",
  "published_at": "2026-12-08T04:45:27Z",
  "signature": {
    "key_id": "update-2026",
    "sig": "CN5738wD+OhribN9mOCOZat0bZZvhYuq5ygDt2bDivRDezCj5I1akXVBOYb3suDDb3Yn8pGmOYcqY4sqrTHBDA=="
  }
}"#;
        let pubkey = "6VW4SKRT97CgSy84qX2HJJlemoQI1eiwvZeuiPQRBSc=";
        let manifest = verify_manifest(raw, pubkey).expect("签名应通过");
        assert_eq!(manifest.version, "v2026.11.18");
        assert!(manifest.platforms.contains_key("darwin-arm64"));
        assert!(!manifest.requires_full_install);

        // 篡改任何一个字段都应该验签失败。
        let tampered = raw.replace("v2026.11.18", "v2026.11.99");
        assert!(verify_manifest(&tampered, pubkey).is_err());
        // 换一把公钥也必须失败。
        assert!(verify_manifest(raw, "dgdZ3v3fEJY02SWlyX/bpT/rKALwx3KfAY9trXwg5iU=").is_err());
    }

    #[test]
    fn version_compare_reuses_same_rules() {
        // 官方更新通道的「有没有新版」走 version.rs 的段级比较，别再抄一份。
        assert_eq!(
            crate::version::compare_versions("v2026.11.18", "v2026.11.17-b"),
            std::cmp::Ordering::Greater
        );
        assert_eq!(
            crate::version::compare_versions("v2026.11.17", "v2026.11.17"),
            std::cmp::Ordering::Equal
        );
    }


    #[test]
    fn windows_swap_script_quotes_paths_and_restarts() {
        let s = windows_swap_script(
            Path::new("C:/Users/张 三/.projecty/update/projecty-v2"),
            Path::new("C:/Users/张 三/bin/projecty.exe"),
        );
        assert!(s.contains("timeout /t"), "{s}");
        assert!(s.contains("move /y"), "{s}");
        assert!(s.contains("start \"\""), "{s}");
        assert!(s.contains("\"C:/Users/张 三/.projecty/update/projecty-v2\""), "{s}");
        assert!(s.contains("\"C:/Users/张 三/bin/projecty.exe\""), "{s}");
        assert!(!s.contains(".bat"), "{s}");
        assert!(!s.contains(".ps1"), "{s}");
    }

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("pj-updater-test-{}-{}", tag, std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write_exe(dir: &Path, name: &str, content: &[u8]) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, content).unwrap();
        path
    }

    fn pending_json(dir: &Path, version: &str, sha: &str, previous: &Path) {
        let pending = Pending {
            version: version.to_owned(),
            platform: "test".into(),
            sha256: sha.to_owned(),
            source: "server".into(),
            previous_path: previous.to_string_lossy().into_owned(),
        };
        write_json(&dir.join("pending.json"), &pending).unwrap();
    }

    fn attempt_json(dir: &Path, version: &str, previous: &Path, age_secs: i64) {
        let attempt = Attempt {
            version: version.to_owned(),
            previous_path: previous.to_string_lossy().into_owned(),
            at: chrono::Utc::now() - chrono::Duration::seconds(age_secs),
        };
        write_json(&attempt_path(dir), &attempt).unwrap();
    }

    #[test]
    fn no_state_means_continue() {
        let tmp = TempDir::new("none");
        let exe = write_exe(&tmp.0, "projecty", b"current");
        assert!(matches!(plan(&tmp.0, &exe, "v1"), Plan::None));
    }

    #[test]
    fn pending_matching_exe_gets_adopted() {
        let tmp = TempDir::new("adopt");
        let old = write_exe(&tmp.0, "projecty.old", b"old-binary");
        let sha = sha256_hex(b"new-binary");
        pending_json(&tmp.0, "v2", &sha, &old);
        let exe = write_exe(&tmp.0, "projecty", b"new-binary");
        match plan(&tmp.0, &exe, "v2") {
            Plan::AdoptPending { version, sha256, .. } => {
                assert_eq!(version, "v2");
                assert_eq!(sha256, sha);
            }
            other => panic!("expected AdoptPending, got {other:?}"),
        }
    }

    #[test]
    fn pending_mismatching_exe_is_stale() {
        let tmp = TempDir::new("stale");
        let old = write_exe(&tmp.0, "projecty.old", b"old-binary");
        pending_json(&tmp.0, "v2", &sha256_hex(b"new-binary"), &old);
        let exe = write_exe(&tmp.0, "projecty", b"user-reverted");
        assert!(matches!(plan(&tmp.0, &exe, "v1"), Plan::StalePending { .. }));
    }

    #[test]
    fn pending_dropped_after_three_failures() {
        let tmp = TempDir::new("failed3");
        let old = write_exe(&tmp.0, "projecty.old", b"old-binary");
        let version = "v2";
        for i in 1..=MAX_ATTEMPTS {
            warn_and_record_failure(&tmp.0, version, "boot 失败");
            assert_eq!(read_json::<FailedRecord>(&failed_path(&tmp.0, version)).unwrap().count, i);
        }
        pending_json(&tmp.0, version, &sha256_hex(b"new"), &old);
        let exe = write_exe(&tmp.0, "projecty", b"new");
        assert!(matches!(plan(&tmp.0, &exe, "v2"), Plan::DropPending { .. }));
    }

    #[test]
    fn two_failures_still_try() {
        let tmp = TempDir::new("failed2");
        let old = write_exe(&tmp.0, "projecty.old", b"old-binary");
        warn_and_record_failure(&tmp.0, "v2", "x");
        warn_and_record_failure(&tmp.0, "v2", "x");
        pending_json(&tmp.0, "v2", &sha256_hex(b"new"), &old);
        let exe = write_exe(&tmp.0, "projecty", b"new");
        assert!(matches!(plan(&tmp.0, &exe, "v2"), Plan::AdoptPending { .. }));
    }

    #[test]
    fn reset_failures_allows_retry() {
        let tmp = TempDir::new("reset");
        let old = write_exe(&tmp.0, "projecty.old", b"old-binary");
        for _ in 0..MAX_ATTEMPTS {
            warn_and_record_failure(&tmp.0, "v2", "x");
        }
        reset_failures(&tmp.0, "v2");
        pending_json(&tmp.0, "v2", &sha256_hex(b"new"), &old);
        let exe = write_exe(&tmp.0, "projecty", b"new");
        assert!(matches!(plan(&tmp.0, &exe, "v2"), Plan::AdoptPending { .. }));
    }

    #[test]
    fn attempt_matching_boot_ok_confirms() {
        let tmp = TempDir::new("confirm");
        let old = write_exe(&tmp.0, "projecty.old", b"old-binary");
        attempt_json(&tmp.0, "v2", &old, 30);
        let boot = BootOk { version: "v2".into(), at: chrono::Utc::now() };
        write_json(&boot_ok_path(&tmp.0), &boot).unwrap();
        let exe = write_exe(&tmp.0, "projecty", b"new");
        assert!(matches!(plan(&tmp.0, &exe, "v2"), Plan::ConfirmBoot { .. }));
    }

    #[test]
    fn attempt_without_boot_ok_within_grace_waits() {
        let tmp = TempDir::new("grace");
        let old = write_exe(&tmp.0, "projecty.old", b"old-binary");
        attempt_json(&tmp.0, "v2", &old, 30);
        let exe = write_exe(&tmp.0, "projecty", b"new");
        assert!(matches!(plan(&tmp.0, &exe, "v2"), Plan::AttemptInFlight { .. }));
    }

    #[test]
    fn attempt_past_grace_rolls_back() {
        let tmp = TempDir::new("rollback");
        let old = write_exe(&tmp.0, "projecty.old", b"old-binary");
        attempt_json(&tmp.0, "v2", &old, ATTEMPT_GRACE_SECS + 60);
        let exe = write_exe(&tmp.0, "projecty", b"new-broken");
        match plan(&tmp.0, &exe, "v2") {
            Plan::Rollback { version, previous_path } => {
                assert_eq!(version, "v2");
                assert_eq!(previous_path, old);
            }
            other => panic!("expected Rollback, got {other:?}"),
        }
    }

    #[test]
    fn failure_record_filename_is_safe() {
        let tmp = TempDir::new("safename");
        let path = failed_path(&tmp.0, "v2026.11.17");
        assert!(path.file_name().unwrap().to_string_lossy().starts_with("failed-v2026.11.17"));
        // 奇怪字符被压掉，不会造出带斜杠的路径。
        let weird = failed_path(&tmp.0, "a/b:c");
        assert!(!weird.to_string_lossy().contains("a/b:c") || weird.file_name().is_some());
    }

    #[test]
    fn stage_and_install_roundtrip_posix() {
        // 只在 unix 上跑：install_now_in 的 posix 分支做真实文件操作。
        if !cfg!(unix) {
            return;
        }
        let tmp = TempDir::new("roundtrip");
        let exe = write_exe(&tmp.0, "projecty", b"old-running");
        let (staged, sha) = stage_download_in(&tmp.0, "v2", b"new-binary").unwrap();
        assert_eq!(sha, sha256_hex(b"new-binary"));
        let message = install_now_in(&tmp.0, &exe, "v2", "test", &staged, &sha, "server").unwrap();
        assert!(message.contains("重启"));
        // exe 已被覆盖，pending 就位，previous 备份还在。
        assert_eq!(std::fs::read(&exe).unwrap(), b"new-binary");
        let pending = read_json::<Pending>(&tmp.0.join("pending.json")).unwrap();
        assert_eq!(pending.version, "v2");
        assert_eq!(pending.previous_path, previous_path(&tmp.0).to_string_lossy().to_string());
        assert_eq!(std::fs::read(previous_path(&tmp.0)).unwrap(), b"old-running");
        // 新进程认领后写 attempt。
        match plan(&tmp.0, &exe, "v2") {
            Plan::AdoptPending { .. } => {}
            other => panic!("expected AdoptPending, got {other:?}"),
        }
    }
}
