//! **起子进程只有一个入口。**
//!
//! 为什么要有这个文件：`main.rs` 顶上那条 `windows_subsystem = "windows"`（发布版没有控制台
//! 附属）意味着进程自己是 GUI 子系统 —— 于是**每起一个命令行程序，Windows 就给它新分配一个
//! 控制台窗口**。不传 `CREATE_NO_WINDOW` 的话，用户看到的就是：窗口闪一下、关掉、又闪一下。
//! 而这套代码里起子进程的地方有几十处（`git` 快照每轮六次、`run_command` 每次一条、机器资源
//! 采样、OfficeCLI、任务清理…），只要有一处漏了，那条路径就一直闪。
//!
//! 所以：**不要在别的地方写 `Command::new(`**。测试 `every_spawn_goes_through_this_module`
//! 扫源码钉住这一条。
//!
//! ⚠️ 这里只管「不要弹窗口」，不管命令本身该怎么跑：`cwd`、重定向、进程组都由调用方自己定。
//!    终端面板那条路（`pty.rs`，ConPTY）不经过本模块 —— 它本来就是「要给用户看的屏」，
//!    而且 ConPTY 自己走 headless conhost，不产生窗口。

use std::process::Command;

/// `CreateProcessW` 的 `CREATE_NO_WINDOW`：子进程不分配控制台。
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 同步起进程（取个版本号、清任务、`git` 快照这类）。
pub fn cmd<S: AsRef<std::ffi::OsStr>>(program: S) -> Command {
    let mut c = Command::new(program);
    hide_console(&mut c);
    c
}

/// 异步起进程（跑 CLI 客户端、`run_command`、MCP 子进程）。
pub fn tok_cmd<S: AsRef<std::ffi::OsStr>>(program: S) -> tokio::process::Command {
    let mut c = tokio::process::Command::new(program);
    hide_console_tok(&mut c);
    c
}

#[cfg(windows)]
fn hide_console(c: &mut Command) {
    use std::os::windows::process::CommandExt;
    c.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_console(_c: &mut Command) {}

#[cfg(windows)]
fn hide_console_tok(c: &mut tokio::process::Command) {
    c.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_console_tok(_c: &mut tokio::process::Command) {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    /// 全仓扫一遍：**除本文件以外不许有 `Command::new(`**。
    ///
    /// 漏一处的后果不是「功能坏」，是 Windows 上某个角落一直在闪控制台窗口 —— 这种问题
    /// 在 mac 上完全看不出来，所以只能靠源码扫钉住（和 `toolLabels` 那张覆盖率测试同一个思路）。
    #[test]
    fn every_spawn_goes_through_this_module() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut offenders: Vec<String> = Vec::new();
        let mut stack = vec![root];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let p = entry.unwrap().path();
                if p.is_dir() {
                    stack.push(p);
                    continue;
                }
                if p.extension().map(|e| e != "rs").unwrap_or(true) {
                    continue;
                }
                if p.file_name().map(|n| n == "spawn.rs").unwrap_or(false) {
                    continue;
                }
                let text = std::fs::read_to_string(&p).unwrap();
                for (i, line) in text.lines().enumerate() {
                    if line.contains("Command::new(") {
                        offenders.push(format!("{}:{}", p.display(), i + 1));
                    }
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "起子进程要经 `crate::spawn`（Windows 上少传一次 `CREATE_NO_WINDOW` 就是一个闪窗）：\n{}",
            offenders.join("\n")
        );
    }

    /// 两个入口在 mac/linux 上必须原样透传：调用方设的参数、目录、重定向都不受影响。
    #[test]
    fn entries_pass_through_what_the_caller_set() {
        let out = cmd("sh")
            .arg("-c")
            .arg("echo hi")
            .current_dir(PathBuf::from(env!("CARGO_MANIFEST_DIR")))
            .output()
            .unwrap();
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "hi");
    }
}
