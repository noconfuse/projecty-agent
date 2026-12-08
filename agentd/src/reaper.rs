//! 子进程「孤儿收割机」。
//!
//! agentd 被强杀（kill -9 / 断电）时，内存里的子进程表跟着没了，而那些 agent CLI
//! 子进程（每个几百 MB）就变孤儿一直挂着 —— 用户亲历过要 `sudo kill` 两个残留。
//! 这里把活着的子进程登记到磁盘（`~/.projecty/projecty/children.json`），下次启动
//! 由 `sweep_on_boot` 逐条核对、整组收掉。
//!
//! 正常路径下子进程一死就被摘登记，所以这份文件**常态是不存在的**；
//! 它只在「上次是横死」时才非空。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

/// pid → 登记信息。
///
/// ⚠️ **按 pid 寻址、不按 run_id**：「重开 CLI 终端」的 PTY 会话会被挂起复用
///    （`PtyManager::resume_terms`），生命周期独立于触发它的 run —— run 收尾时
///    会话可能还活着，按 run_id 登记会漏掉这批。
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
struct Entry {
    /// spawn 时的程序名/路径。sweep 时拿它跟进程实际命令名核对：
    /// pid 被系统复用给别人的话命令名对不上，**绝不能**误杀。
    program: String,
}

fn table_path() -> PathBuf {
    crate::projecty_dir().join("children.json")
}

/// 模块级锁：串行化 load-modify-save（spawn / 回收两条线都会动这张表）。
static LOCK: Mutex<()> = Mutex::new(());

fn load() -> HashMap<u32, Entry> {
    let Ok(text) = std::fs::read_to_string(table_path()) else {
        return HashMap::new();
    };
    // 文件坏了（写一半被横杀、手改坏了）就当空表 —— 最坏是漏杀几个孤儿，
    // 比「启动时被一份坏 JSON 卡住」好得多。
    serde_json::from_str(&text).unwrap_or_default()
}

fn save(table: &HashMap<u32, Entry>) {
    let path = table_path();
    if table.is_empty() {
        // 空表 = 删文件：让「常态没有这份文件」成立。
        let _ = std::fs::remove_file(path);
        return;
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let Ok(json) = serde_json::to_string(table) else {
        return;
    };
    // 临时文件 + rename：写一半被杀了，下次启动读到的还是上一份完整的。
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, json).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

/// 登记一个刚 spawn 的子进程。
///
/// `pid == 0` 是内置助手（在 agentd 进程内跑、**没有子进程**）的哨兵，不落表
/// —— 否则 sweep 会对它发信号，而 `kill(0, …)` 会打到**自己整个进程组**。
pub(crate) fn register(pid: u32, program: &str) {
    if pid == 0 {
        return;
    }
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut t = load();
    t.insert(
        pid,
        Entry {
            program: program.to_owned(),
        },
    );
    save(&t);
}

/// 子进程已回收（正常退出 / 被我们杀掉）⇒ 摘登记。幂等：摘不存在的 pid 是 no-op。
pub(crate) fn unregister(pid: u32) {
    if pid == 0 {
        return;
    }
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut t = load();
    if t.remove(&pid).is_some() {
        save(&t);
    }
}

/// 测试隔离锁：`children.json` 是**进程级共享**的（测试里落在同一个临时目录），
/// 任何会真起子进程 / 读写这张表的测试都得先拿它，否则会和收割机测试互踩。
#[cfg(test)]
pub(crate) fn test_guard() -> std::sync::MutexGuard<'static, ()> {
    static TEST_LOCK: Mutex<()> = Mutex::new(());
    TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// 启动时收割上次横死留下的孤儿。
///
/// ⚠️ **必须在「确认本进程是唯一实例」之后、拉起任何新子进程之前**调（main 早期）：
///    - 晚于单实例探测 ⇒ 不会误杀另一个**正在运行的** agentd 的孩子；
///    - 早于任何新登记 ⇒ 不会把这一世代刚拉起的进程当孤儿收掉、或把新登记清掉。
pub(crate) fn sweep_on_boot() {
    let table = {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let t = load();
        if !t.is_empty() {
            // 先清表再动手：无论杀没杀成，同一条记录都不留到下次启动再杀一遍
            // （这一世代的新登记会重新写这份文件）。
            save(&HashMap::new());
        }
        t
    };
    for (pid, entry) in &table {
        sweep_one(*pid, entry);
    }
}

fn sweep_one(pid: u32, entry: &Entry) {
    if pid == 0 {
        return;
    }
    if !alive(pid) {
        return; // 已经死了：记录随表清空，无事发生。
    }
    // pid 复用防护：原来的孩子死了、pid 被系统发给了别人 —— 命令名对不上就绝不是
    // 我们的孩子，**只清记录绝不动手**。
    match process_name(pid) {
        Some(name) if names_match(&name, &entry.program) => {
            tracing::warn!(pid, program = %entry.program, "发现上次横死残留的子进程，整组收掉");
            kill_tree(pid);
        }
        other => {
            tracing::info!(pid, program = %entry.program, actual = ?other, "登记的 pid 已被复用（命令名对不上），只清记录");
        }
    }
}

/// 比对两个「命令名」：只看 basename、忽略 `.exe` 后缀和大小写（Windows 形态）。
///
/// 已知局限：unix 的 `comm` 是内核里的命令名、超过 15 字符会被截断，超长的程序名
/// 会核对不上 ⇒ **漏杀**。漏杀是保守方向（顶多残留，不会误杀），可接受。
fn names_match(actual: &str, registered: &str) -> bool {
    fn norm(p: &str) -> String {
        let p = p.trim();
        let base = p.rsplit(['/', '\\']).next().unwrap_or(p);
        base.to_ascii_lowercase()
            .trim_end_matches(".exe")
            .to_owned()
    }
    !actual.trim().is_empty() && norm(actual) == norm(registered)
}

#[cfg(unix)]
fn alive(pid: u32) -> bool {
    // kill -0：不发信号、只探存在性。EPERM（别的用户的进程）也归「死了」——
    // 没权发信号的本来也杀不掉，归哪边都一样。
    crate::spawn::cmd("kill")
        .args(["-0", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(unix)]
fn process_name(pid: u32) -> Option<String> {
    let out = crate::spawn::cmd("ps")
        .args(["-o", "comm=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let name = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (!name.is_empty()).then_some(name)
}

/// 整组收掉：先 TERM 给个体面退出的机会，宽限一拍还活就 KILL。
/// （子进程都是进程组组长 —— 管道模式 `process_group(0)`、PTY 模式 setsid，
///   `signal_unix` 发的是 `-<pgid>` 整组信号。）
#[cfg(unix)]
fn kill_tree(pid: u32) {
    crate::runner::signal_unix("TERM", pid);
    std::thread::sleep(std::time::Duration::from_millis(800));
    if alive(pid) {
        crate::runner::signal_unix("KILL", pid);
    }
}

#[cfg(windows)]
fn process_name(pid: u32) -> Option<String> {
    let out = crate::spawn::cmd("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    // 形如 `"codex.exe","12345","Console","1","100,000 K"`；查无此 pid 时是「信息: 没有运行的任务…」。
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().next()?;
    let name = line.split(',').next()?.trim_matches('"');
    (!name.is_empty()).then(|| name.to_owned())
}

#[cfg(windows)]
fn alive(pid: u32) -> bool {
    process_name(pid).is_some()
}

#[cfg(windows)]
fn kill_tree(pid: u32) {
    // /T = 连子树一起，/F = 强制。
    let _ = crate::spawn::cmd("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .status();
}

/// 探测本环境能不能给「自己拉起的进程组组长」投递信号（生产路径 `signal_unix` 的同款发法）。
/// 能 ⇒ true；被沙箱拦 ⇒ false。探针不论死活都会很快消失。
///
/// ⚠️ 放在**模块层**而不是 `mod tests` 里：`background` 的测试也要它，而私有模块的名字
///    在别的模块里点不到（`crate::reaper::tests::…` 不合法）。
#[cfg(all(unix, test))]
pub(crate) fn signals_deliverable() -> bool {
    use std::os::unix::process::CommandExt;
    let Ok(mut probe) = crate::spawn::cmd("sleep")
        .arg("5")
        .process_group(0)
        .spawn()
    else {
        return false;
    };
    let p = probe.id();
    crate::runner::signal_unix("TERM", p);
    std::thread::sleep(std::time::Duration::from_millis(300));
    let gone = !alive(p);
    if gone {
        let _ = probe.wait(); // 已死，只收僵尸
    } // 收不掉就撒手：5s 后自然寿终
    gone
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_match_compares_basenames() {
        assert!(names_match("codex", "codex"));
        assert!(names_match("/usr/local/bin/codex", "codex"));
        assert!(names_match("codex", "/opt/homebrew/bin/codex"));
        assert!(names_match("CODEX.EXE", "codex")); // Windows 形态
        assert!(names_match(r"C:\tools\codex.exe", "codex"));
        // pid 复用到别的程序 ⇒ 不匹配（绝不能误杀）
        assert!(!names_match("chrome", "codex"));
        assert!(!names_match("codex-helper", "codex"));
        assert!(!names_match("", "codex"));
    }

    /// 登记表读写 + sweep 真实收割。
    ///
    /// ⚠️ 全程串行在**一个**测试里，并且先拿 [`test_guard`]：children.json 是进程级
    ///    共享单例（`TEST_PROJECTY_DIR`），别的测试也会往里登记真子进程（如 pty 那条），
    ///    并行跑起来「表必须清空」这类断言就会被邻居的登记踩到。
    #[cfg(unix)]
    #[test]
    fn registry_roundtrip_and_sweep() {
        let _g = test_guard();
        // ── 读写 roundtrip ──
        register(424242, "codex");
        register(424243, "/usr/local/bin/claude");
        {
            let t = load();
            assert_eq!(t.get(&424242).unwrap().program, "codex");
            // ⚠️ 存的是**原样**（可能是全路径）—— 比对那一步才归一化到 basename
            // （`names_match`：只看 basename、忽略 .exe 和大小写）。别在这儿期待 `claude`。
            assert_eq!(t.get(&424243).unwrap().program, "/usr/local/bin/claude");
        }
        unregister(424242);
        {
            let t = load();
            assert!(!t.contains_key(&424242), "摘掉的就不该还在");
            assert!(t.contains_key(&424243));
        }
        // pid==0 是内置助手哨兵：绝不落表（否则 sweep 会 signal 到自己整个进程组）
        register(0, "builtin");
        assert!(!load().contains_key(&0));
        // 清场，下面专心测 sweep
        unregister(424243);
        assert!(load().is_empty());

        // ── sweep：死掉的登记只清表；活着且命令名对得上的整组收掉 ──
        use std::os::unix::process::CommandExt;
        let mut dead = crate::spawn::cmd("true").spawn().unwrap();
        dead.wait().unwrap();
        let dead_pid = dead.id(); // 已回收 ⇒ kill -0 必失败 ⇒ 只清表不动手
        register(dead_pid, "true");

        let mut child = crate::spawn::cmd("sleep")
            .arg("60")
            // 跟 runner 一致：自己当进程组组长，sweep 按 `-<pgid>` 整组发信号
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id();
        register(pid, "sleep");

        // pid 复用防护：拿当前测试进程自己当「占用了这个 pid 的别人」—— 它被登记成
        // `sleep` 但真名对不上，sweep 后它必须还活着（本测试还能继续跑就是证据，显式断言）。
        let me = std::process::id();
        register(me, "sleep");

        // 有的沙箱环境会拦截「向自己拉起的进程组投递信号」（kill -0 探活和 ps 查名
        // 都放行、唯独信号投递 EPERM）——那种环境下收割动作注定是 no-op，先探测一下。
        let can_signal = signals_deliverable();

        sweep_on_boot();

        assert!(
            load().is_empty(),
            "sweep 后表必须清空（杀没杀成都不留到下次）"
        );
        if can_signal {
            assert!(!alive(pid), "活着的孤儿 sleep 应被整组收掉");
            let _ = child.wait(); // 进程已被 sweep 杀掉，这里只收僵尸
        } else {
            // 拦信号的环境里这条 sleep 收不掉：60s 后自然寿终，不留永久孤儿。
            eprintln!("⚠️ 当前环境拦截信号投递（沙箱？），跳过「收割」这一条断言，其余照常");
        }
        assert!(alive(me), "命令名对不上就绝不能杀（pid 复用防护）");
    }
}
