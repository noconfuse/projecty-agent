//! 会话的**调试目录**：一个固定位置，外加它到期清理。
//!
//! 为什么要给调试产物一个固定的家：铁律原来只说「调试、自测的临时文件写系统临时目录」，
//! 具体路径由模型自己编（2026-11-05 实测它编出 `$TMPDIR/pujie-moyu-guide/`）。三个麻烦都
//! 是这么长出来的：
//!
//!  · **清理只能猜名字** —— 我们不知道它会编什么，只能按「工作目录名起头」蒙；
//!  · **旧产物骗下一轮** —— 上一件事的脚本和这一件事的躺在同一个地方，模型自测前 `ls`
//!    一眼就去读旧脚本，把作废的现场当当前的（真发生过：围着 `verify-stats-layout.mjs`
//!    转了十几个工具调用）；
//!  · **路径漏进长期记忆** —— 那一轮最后一条 `write_memory` 里就存着那个临时路径。
//!
//! 规矩一条：**一条会话一个目录** `$TMPDIR/projecty-scratch/<会话 id>/`，开工就建、路径
//! 进提示词（见 [`crate::assistant::context_note`]）；启动时扫一层，删掉 [`MAX_AGE`] 内没再
//! 被写过的。不建名单、不落登记表 ⇒ 没有任何持久状态要跟 `$TMPDIR` 对齐（用户自己手动清
//! 了也不会错）。清理判据看的是**位置**，不再看名字。
//!
//! 根外面还认领 `projecty-` 前缀那一条：那是我们自己的运行时 / `cargo test` 直接漏在临时
//! 目录根上的（2026-11-06 实测一万三千多个空目录）。除此之外一个不碰 —— `$TMPDIR` 是全机
//! 共用，别的 app 的临时文件跟我们无关。

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// 一条调试产物从「最后一次被写」算起能活几天。
///
/// 7 天是「同一件事的自测不会拖到下周」和「别刚做完就消失、还能翻回去看」之间取的。
pub const MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);

/// 所有会话调试目录的根（在临时目录里）。
///
/// ⚠️ 不叫 `projecty`：那份 `$TMPDIR/projecty/` 是 WKWebView 自己的缓存（实测在），
///    混进去会把两边的事搅在一块儿。
pub(crate) const ROOT_NAME: &str = "projecty-scratch";

/// 我们直接散在临时目录根上的产物前缀（运行时 + 测试）。
const OWN: &str = "projecty-";

pub fn root() -> PathBuf {
    std::env::temp_dir().join(ROOT_NAME)
}

/// 跟 [`crate::files::normalize`] 同一个根（软链 / `/var`→`/private/var` 都化掉）。
///
/// 边界比对两边都得是这个形态，否则 macOS 上永远对不上。
fn real_root() -> PathBuf {
    crate::files::normalize(&root())
}

/// 这条会话的调试目录。**调用方负责建**（开工时建一次，路径才敢写进提示词）。
///
/// id 只留 `[A-Za-z0-9_-]`：会话 id 本来是 uuid / `im-<hash>`，但这是要进文件系统的，
/// 不把 `../` 这种直接吃进去。全被滤空了就用 `misc`，**绝不能塌回根本身**
/// （塌回去那条会话的产物就成了整个根，清理会连别人的一起扫掉）。
pub fn session_dir(id: &str) -> PathBuf {
    let slug: String = id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    root().join(if slug.is_empty() { "misc" } else { &slug })
}

/// 这个路径是不是落在我们的调试目录底下（授权门用它免掉一次弹框）。
///
/// 自己再走一遍 [`crate::files::normalize`]：软链、`/var`→`/private/var` 都化掉再比，
/// 穿过一条指向别处的软链冒充不到这个身份。根本身不算「底下」—— 那是所有会话共用的那一层。
///
/// ⚠️ 化完**还留着 `..`** 的一律不认领。normalize 对不存在的中间组件是按字面把尾巴接上去的
/// （`<调试目录>/x/../../别处` 里 `x` 不存在 ⇒ `..` 没被解掉），这时前缀匹配是假的，
/// 照着放行等于把目录外那道门开成了不设防。不认领 = 照旧去问人，宁可多问一次。
pub fn owns(path: &Path) -> bool {
    let p = crate::files::normalize(path);
    let r = real_root();
    p != r
        && p.starts_with(&r)
        && !p
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
}

/// 启动时那一遍。
///
/// ⚠️ **必须在 `--quit` / `--check` 之后**调（那两条路一个字节都不该往磁盘写），
///    以及确认本进程是唯一实例之后 —— 另一个正在跑的 agentd 的调试产物不该由我们删。
pub fn sweep_on_boot() {
    let now = SystemTime::now();
    report(
        "会话调试目录",
        // 一个空前缀 = 这一整层都是我们的（每个条目就是一条会话的目录），不按名字筛。
        sweep(real_root().as_path(), &[String::new()], MAX_AGE, now),
    );
    report(
        "临时目录",
        sweep(
            std::env::temp_dir().as_path(),
            &[OWN.to_owned()],
            MAX_AGE,
            now,
        ),
    );
}

/// 一次扫描的结果，只为落那一行日志。
#[derive(Debug)]
pub struct Report {
    /// 删掉的条目名（相对被扫的那一层）。
    pub removed: Vec<String>,
    /// 连里面的文件一起释放的字节数。
    pub freed: u64,
    /// 归我们、但还没到期、留在原地的条目数（说明「为什么没删」时用得上）。
    pub kept: usize,
}

fn report(subject: &str, r: Report) {
    if r.removed.is_empty() {
        tracing::debug!(subject, kept = r.kept, "没有过期的调试产物");
        return;
    }
    tracing::info!(
        subject,
        count = r.removed.len(),
        freed_bytes = r.freed,
        kept = r.kept,
        "清掉了过期没再写的调试产物"
    );
}

/// 扫 `dir` 的**一层**，删掉过期且被 `prefixes` 认领的条目。
///
/// 只扫一层、只删认领得到的：递归比对整张临时目录的时间会把别的 app 也扫一遍，
/// 而要删的从来不是「某个深处的文件」，是一整个调试目录。
/// `prefixes` 里给一条空串 = 这一整层都认领，不按名字筛（见 [`sweep_on_boot`]）。
///
/// ⚠️ [`ROOT_NAME`] 那一条**永远不删**：`projecty-` 前缀会盖到调试目录根本身，而根的
/// mtime 只记「最后一次有新会话进来」，照它删 = 把里面还活着的会话目录连锅端。
/// 根底下归第一遍逐条按会话自己的 mtime 清 —— 按位置，不按名字。
pub fn sweep(dir: &Path, prefixes: &[String], max_age: Duration, now: SystemTime) -> Report {
    let mut r = Report {
        removed: Vec::new(),
        freed: 0,
        kept: 0,
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return r; // 目录读不了（不存在 / 没权限）⇒ 什么都不动
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ROOT_NAME {
            continue;
        }
        if !prefixes.iter().any(|p| name.starts_with(p.as_str())) {
            continue;
        }
        // `symlink_metadata` = 不跟着链走：一条指向日记目录的软链，顺着删等于删到对面。
        let Ok(md) = std::fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if !expired(&md, max_age, now) {
            r.kept += 1;
            continue;
        }
        let is_dir = md.is_dir();
        // 只数我们自己的字节：软链的 `len()` 是它存的那条目标路径的字符串长度，不是内容。
        let freed = if is_dir {
            size_dir(&entry.path())
        } else if md.is_file() {
            md.len()
        } else {
            0
        };
        let gone = if is_dir {
            std::fs::remove_dir_all(entry.path())
        } else {
            std::fs::remove_file(entry.path())
        };
        match gone {
            Ok(_) => {
                r.freed += freed;
                r.removed.push(name);
            }
            // 删不掉就留在原地、不重试：这是清理，不是必须完成的任务。
            Err(e) => tracing::debug!(name, error = %e, "过期调试产物删不掉，留着"),
        }
    }
    r
}

/// 「最后一次被写」超过 `max_age` 才算过期 —— **只看 mtime，不看 atime**。
///
/// 这条是有意的：让我们头疼的正是「被反复翻出来看」的那批旧目录，读它会把 atime 顶到
/// 当下，让 atime 参与判据等于**每看一次续一次命**，永远清不掉（而这台机器上读文件
/// 压根不更新 atime，拿它当判据更是空的）。mtime 只会被写动：还在往里东西的目录天然
/// 活着，被读了一百遍的旧目录照样到期。
fn expired(md: &std::fs::Metadata, max_age: Duration, now: SystemTime) -> bool {
    match md.modified().ok() {
        // 时间取不到（平台不支持 / 文件系统没记）⇒ 当作**没过期**：宁可留一条垃圾，
        // 不能删一个还在用的目录。
        None => false,
        Some(t) => now.duration_since(t).map(|d| d > max_age).unwrap_or(false),
    }
}

/// 目录里所有**普通文件**的字节数（软链不跟着走，也不按链的长度计数）。
fn size_dir(path: &Path) -> u64 {
    let mut sum = 0;
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    for entry in entries.flatten() {
        let Ok(md) = std::fs::symlink_metadata(entry.path()) else {
            continue;
        };
        sum += if md.is_dir() {
            size_dir(&entry.path())
        } else if md.is_file() {
            md.len()
        } else {
            0
        };
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Read;

    const DAY: Duration = Duration::from_secs(86_400);
    /// 「2023 年这一刻」当假时钟：造过期 / 没过期的条目都相对它算，不用真等 7 天。
    const FAKE: u64 = 1_700_000_000;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new(tag: &str) -> Self {
            let d =
                std::env::temp_dir().join(format!("projecty-scratch-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(&d).expect("建测试临时目录");
            Self(d)
        }

        /// 造一条「`now` 往前 `age` 被写过」的目录（里面放一个 1 KB 文件，方便查释放字节数）。
        ///
        /// ⚠️ 时间基准用传进来的 `now`，不拿 `UNIX_EPOCH` 硬凑：凑出来的绝对时间跟
        ///    「1 天前」这个意图差好几岁，测试看着像过了其实全都过期。
        fn entry(&self, name: &str, age: Duration, now: SystemTime) -> PathBuf {
            let p = self.0.join(name);
            fs::create_dir_all(&p).expect("建调试目录");
            fs::write(p.join("a.bin"), [7u8; 1024]).unwrap();
            let at = (now - age).min(SystemTime::now());
            set_old_mtime(&p.join("a.bin"), at);
            set_old_mtime(&p, at);
            p
        }

        /// 往目录里**新写**一个文件 —— 这会顶新目录自己的 mtime（= 还在用）。
        fn written_into(&self, name: &str) {
            fs::write(self.0.join(name).join("b.txt"), "fresh").unwrap();
        }

        /// 把目录里的文件**读一遍** —— 只动 atime，目录 mtime 停在原地（= 翻旧账）。
        fn read_from(&self, name: &str) {
            let mut buf = Vec::new();
            fs::File::open(self.0.join(name).join("a.bin"))
                .unwrap()
                .read_to_end(&mut buf)
                .unwrap();
        }

        /// 整层认领（`sweep_on_boot` 扫调试目录根时用的就是这个形态）。
        fn sweep_all(&self, now: SystemTime) -> Report {
            sweep(self.0.as_path(), &[String::new()], MAX_AGE, now)
        }
    }

    /// 只改 mtime（判据就只看它）。
    ///
    /// 只读打开：目录不能以写方式打开（`EISDIR`），而 `futimens` 认的是 fd，不是写权限。
    fn set_old_mtime(path: &Path, at: SystemTime) {
        let times = fs::FileTimes::new().set_modified(at);
        let f = fs::File::open(path).expect("开条目改时间");
        f.set_times(times).expect("改时间");
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn one_dir_per_session_under_one_root() {
        let p = session_dir("8baf37fe-4d1e-4c4c-be65-37e1b7b1fd06");
        assert_eq!(p, root().join("8baf37fe-4d1e-4c4c-be65-37e1b7b1fd06"));
        assert!(p.starts_with(std::env::temp_dir()), "根在临时目录里：{p:?}");
    }

    #[test]
    fn an_id_cannot_walk_out_of_the_root() {
        // 会话 id 是要进文件系统的：`../../x` 那种一个字都不许吃进去。
        let p = session_dir("../../etc/passwd");
        assert_eq!(p, root().join("etcpasswd"), "{p:?}");
        // 全被滤空也不能塌回根本身（塌回去这条会话就成了整个根）。
        assert_eq!(session_dir("///"), root().join("misc"));
    }

    #[test]
    fn owns_only_paths_under_the_scratch_root() {
        // `owns` 只接 `files::locate` 那种**已经 normalize 过**的路径（macOS 上
        // `temp_dir()` 是 `/var/…`，canonicalize 出来是 `/private/var/…`，一边化一边不化
        // 前缀永远对不上）⇒ 测试也拿同一个形态喂它。
        let r = crate::files::normalize(&root());
        assert!(owns(&r.join("8baf37fe")));
        assert!(!owns(&r), "根本身是所有会话共用的那一层，不算某条会话的");
        assert!(!owns(&r.join("..").join("别的目录")));
        // 中间那一截不存在 ⇒ normalize 解不掉 `..`，前缀看着对、其实是假的。
        assert!(!owns(&r.join("nope").join("..").join("..").join("secrets")));
        assert!(!owns(Path::new("/Users/me/workspace/pujie/tmp")));
    }

    #[test]
    fn expired_session_dirs_go_fresh_ones_stay() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(FAKE);
        let fx = Fixture::new("root-layer");
        let old = fx.entry("8baf37fe", DAY * 30, now);
        let fresh = fx.entry("im-2f3e1c01", DAY, now);
        let r = fx.sweep_all(now);
        assert_eq!(
            r.removed,
            vec!["8baf37fe".to_owned()],
            "整层都归我们，按到期分即可"
        );
        assert_eq!(r.freed, 1024);
        assert_eq!(r.kept, 1);
        assert!(!old.exists() && fresh.exists());
    }

    #[test]
    fn loose_ones_at_the_temp_root_need_the_prefix() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(FAKE);
        let fx = Fixture::new("own-prefix");
        let ours = fx.entry("projecty-clients-1", DAY * 30, now);
        let theirs = fx.entry("other-app-cache", DAY * 30, now);
        let r = sweep(&fx.0, &[OWN.to_owned()], MAX_AGE, now);
        assert_eq!(r.removed, vec!["projecty-clients-1".to_owned()]);
        assert!(
            !ours.exists() && theirs.exists(),
            "别人家的临时文件一个不碰"
        );
    }

    /// `projecty-` 这条前缀会盖到调试目录**根**自己，而根的 mtime 只记「最后一次有新会话
    /// 进来」——照它删就把里面还活着的会话连锅端了。根底下归第一遍逐条按会话自己的时间清。
    #[test]
    fn the_scratch_root_is_never_a_cleanup_target() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(FAKE);
        let fx = Fixture::new("keep-root");
        let rootish = fx.entry(ROOT_NAME, DAY * 30, now);
        fs::write(rootish.join("还在用.txt"), "昨天才建进来的会话").unwrap();
        let r = sweep(&fx.0, &[OWN.to_owned()], MAX_AGE, now);
        assert!(r.removed.is_empty(), "根不是垃圾：{r:?}");
        assert!(rootish.join("还在用.txt").exists());
    }

    #[test]
    fn writing_into_it_keeps_it() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(FAKE);
        let fx = Fixture::new("writing");
        let p = fx.entry("8baf37fe", DAY * 30, now);
        fx.written_into("8baf37fe");
        let r = fx.sweep_all(now);
        assert!(r.removed.is_empty() && r.kept == 1, "刚被写过的不许当垃圾");
        assert!(p.exists());
    }

    /// 被翻出来读了一遍（模型 `ls` 完又 `cat` 了里面的旧脚本）**不算还在用** ——
    /// 只看 atime 的话每看一次续一次命，这批目录就永远清不掉，而这正是它惹的祸。
    #[test]
    fn reading_it_does_not_save_it() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(FAKE);
        let fx = Fixture::new("reading");
        let p = fx.entry("8baf37fe", DAY * 30, now);
        fx.read_from("8baf37fe");
        let r = fx.sweep_all(now);
        assert_eq!(
            r.removed,
            vec!["8baf37fe".to_owned()],
            "只被读过 ⇒ 照样到期"
        );
        assert!(!p.exists());
    }

    #[test]
    fn deletes_loose_files_too() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(FAKE);
        let fx = Fixture::new("loose");
        let p = fx.0.join("shot.png");
        fs::write(&p, [0u8; 2048]).unwrap();
        set_old_mtime(&p, now - DAY * 30);
        let r = fx.sweep_all(now);
        assert_eq!(r.removed, vec!["shot.png".to_owned()]);
        assert_eq!(r.freed, 2048, "散文件按它自己的大小算");
        assert!(!p.exists());
    }

    #[test]
    fn a_symlink_is_unlinked_not_walked() {
        // 一条指向真实目录的软链：只能拔掉链本身，绝不能顺着它删到对面。
        // 「过期」用把 `now` 推到未来来造，不改链自己的时间（改它就得跟着链走）。
        let fx = Fixture::new("symlink");
        let target = fx.0.join("target");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("keep.txt"), "别动我").unwrap();
        let link = fx.0.join("projecty-link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &link).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&target, &link).unwrap();
        let r = sweep(
            &fx.0,
            &[OWN.to_owned()],
            MAX_AGE,
            SystemTime::now() + DAY * 30,
        );
        assert_eq!(
            r.removed,
            vec!["projecty-link".to_owned()],
            "认领到的只有那条链（`target` 没被前缀认领）"
        );
        assert_eq!(r.freed, 0, "软链按 0 算：它不是自己的内容");
        assert!(!link.exists(), "链拔掉了");
        assert!(target.join("keep.txt").exists(), "被指的那边一个字没动");
    }

    #[test]
    fn unreadable_dir_reports_nothing() {
        let r = sweep(
            Path::new("/definitely-not-here-projecty"),
            &[OWN.to_owned()],
            MAX_AGE,
            SystemTime::now(),
        );
        assert!(r.removed.is_empty() && r.kept == 0 && r.freed == 0);
    }
}
