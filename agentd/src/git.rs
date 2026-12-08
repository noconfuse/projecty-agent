//! 用户**自己**仓库的变更 —— 右栏「代码变更」看的就是这个。
//!
//! ⚠️ 别和 [`crate::snapshot`] 混：那是 agentd 自己建的私有 git 仓库
//!    （`<工作目录>/.projecty/snapshots/`），用来「撤回这一轮」和「审阅本次修改」。
//!    这里读的是用户仓库本身（`git status` / `git diff`），两套基准互不相干：
//!      · 快照对拍答的是「这个会话动了什么」，包含被 `.gitignore` 的文件；
//!      · 这里答的是「我的仓库现在是什么状态」，只看用户版本控制里的东西。
//!
//! 面板下拉里每一项就是一组基准（[`Scope`]）—— 除了「最后一轮」（走
//! `/api/runs/{id}/diff`，是快照口径，在 `ui.rs` 里），其余四个都在这里：
//!
//! | 下拉项 | 比的是 |
//! |---|---|
//! | 未提交 | `HEAD` → 工作区（含未跟踪） |
//! | 未暂存 | `index` → 工作区（含未跟踪） |
//! | 已暂存 | `HEAD` → `index` |
//! | 已提交 | 上游 → `HEAD`（当前分支**还没推上去**的那几个 commit） |
//!
//! 读 diff 时只读：**绝不改用户的 index**（不用 `git add -N` 去让未跟踪文件进 diff，
//! 改成对每个未跟踪文件跑一次 `git diff --no-index`）。
//! 只有用户点「提交」时才会动 index 和工作区之外的 `HEAD`（[`commit`]）。
//!
//! 变更范围是整个仓库（`--show-toplevel`），不是会话工作目录 —— 用户看的是
//! 「我的仓库」，提交也是仓库级的。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::Serialize;

/// 永不进 diff 的路径：agentd 自己在工作目录里建的快照 / 上传 / 导出目录，
/// 用户没把它加进版本管理时会被 `git status` 当成一堆未跟踪文件。
const EXCLUDE: &str = ":(exclude).projecty";

/// 未跟踪文件最多展开这么多个（每个要单独跑一次 `git diff --no-index`，实测 ~5.5ms）。
/// 面板可见时 3 秒轮询一次 ⇒ 40 个大约 220ms，别再往上调。
const MAX_UNTRACKED: usize = 40;

/// 单文件上限：超过就不展开正文（`git diff --no-index` 会把它整份读出来）。
const MAX_FILE: u64 = 2 * 1024 * 1024;

/// 面板下拉选的那组基准。「最后一轮」不在这里 —— 它走快照（`/api/runs/{id}/diff`）。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Scope {
    /// 未提交：`HEAD` → 工作区（含未跟踪）。用户仓库最常用的那个。
    #[default]
    Work,
    /// 未暂存：`index` → 工作区（含未跟踪）。
    Unstaged,
    /// 已暂存：`HEAD` → `index`。
    Staged,
    /// 已提交：上游 → `HEAD`，即「当前分支还没推上去的那几个 commit」合起来改了什么。
    /// 没配上游就是空 —— 界面据此提示「还没有上游分支」。
    Head,
}

impl Scope {
    /// 前端传的 `scope=`。不认识就 `None` —— 调用方报 400，别默默当默认值，
    /// 否则打错一个字母就静默看错一份数据。
    pub fn parse(s: &str) -> Option<Scope> {
        Some(match s {
            "work" => Scope::Work,
            "unstaged" => Scope::Unstaged,
            "staged" => Scope::Staged,
            "head" => Scope::Head,
            _ => return None,
        })
    }
}

/// 下拉里那三个计数（`未提交 85 / 未暂存 85 / 已暂存 0`）。
///
/// 一次 `git status` 就能全算出来 —— 别为了这三个数字跑三次 diff。
#[derive(Serialize, Default, Clone, Copy)]
pub struct Counts {
    /// 未提交：`HEAD` vs 工作区，按**文件**去重（同一个文件既暂存又改过只算一个）。
    pub work: u32,
    /// 未暂存：`index` vs 工作区（含未跟踪）。
    pub unstaged: u32,
    /// 已暂存：`HEAD` vs `index`。
    pub staged: u32,
}

#[derive(Serialize, Default)]
pub struct RepoState {
    /// 工作目录是不是在一个 git 仓库里。`false` 时界面给「初始化仓库」。
    pub is_repo: bool,
    pub toplevel: Option<String>,
    /// 当前分支；空仓库（还没有第一个 commit）也拿得到。
    pub branch: Option<String>,
    /// `origin/main` 这种；没配 upstream 就是 `None`。
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    /// 有没有 HEAD（至少一个 commit）。没有就谈不上「已提交」。
    pub has_head: bool,
    pub counts: Counts,
    /// 当前 scope 那一段 unified diff，前端 `splitDiff` 直接吃。
    pub diff: String,
    /// 有值 = 这次没看全（未跟踪文件太多）。
    pub note: Option<String>,
    /// 有值 = 读不出来（没装 git / 权限），界面原样显示。
    pub problem: Option<String>,
}

struct Out {
    code: i32,
    stdout: String,
    stderr: String,
}

fn git(dir: &Path, args: &[&str]) -> Result<Out, String> {
    let o = crate::spawn::cmd("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        // 认证类命令（push）不许弹密码框：`output()` 已经把 stdin 收到 null，
        // 再禁掉终端提示，不会卡在一个等输入的子进程上。
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        // 找不到命令是最常见的一种：这台机器没装 git。别的错（权限、盘满）照实说。
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => "这台机器上找不到 git 命令".to_owned(),
            _ => format!("跑不了 git：{e}"),
        })?;
    Ok(Out {
        code: o.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
    })
}

/// 跑一条 diff 命令，成功就取 stdout，失败当空（差异为空和跑失败在界面上是一回事：
/// 没有可看的行；真读不出来由 `problem` 那一路报）。
fn diff_of(dir: &Path, args: &[&str]) -> String {
    match git(dir, args) {
        Ok(o) if o.code == 0 => o.stdout,
        _ => String::new(),
    }
}

/// `git status --porcelain=v1 -z -uall` → (三个计数, 未跟踪文件清单)。
///
/// `-z` 下每条是 `XY<空格>PATH\0`，重命名/复制后面**再跟一条**原路径（也是 `\0` 结尾）——
/// 那条不是文件，得吃掉，否则会被当成一个叫「旧路径」的未跟踪文件。
fn parse_status(raw: &str) -> (Counts, Vec<String>) {
    let mut staged: BTreeSet<String> = BTreeSet::new();
    let mut unstaged: BTreeSet<String> = BTreeSet::new();
    let mut untracked: Vec<String> = Vec::new();

    let mut it = raw.split('\0');
    while let Some(rec) = it.next() {
        if rec.len() < 4 {
            continue;
        }
        let (code, rest) = rec.split_at(3);
        let path = rest.trim_start_matches(' ');
        if path.is_empty() {
            continue;
        }
        let mut cs = code.chars();
        let x = cs.next().unwrap_or(' ');
        let y = cs.next().unwrap_or(' ');

        if x == 'R' || x == 'C' {
            let _ = it.next(); // 下一条是原路径
        }
        // agentd 自己的目录（快照仓库就在工作目录里）不是用户的改动 —— 计数里也不能算，
        // 否则面板永远显示「未提交 1」，「提交」按钮点完还挂着。
        if path == ".projecty" || path.starts_with(".projecty/") {
            continue;
        }

        if x == '?' && y == '?' {
            untracked.push(path.to_owned());
            // 未跟踪的文件对「未暂存」而言也是改动（VS Code 也这么算）
            unstaged.insert(path.to_owned());
            continue;
        }
        if x != ' ' {
            staged.insert(path.to_owned());
        }
        if y != ' ' {
            unstaged.insert(path.to_owned());
        }
    }

    let work = staged.union(&unstaged).count() as u32;
    (
        Counts {
            work,
            unstaged: unstaged.len() as u32,
            staged: staged.len() as u32,
        },
        untracked,
    )
}

/// 未跟踪文件逐个造 diff（`git diff --no-index /dev/null <file>`）。
/// 返回 (diff 文本, 没看全时的提示)。
fn untracked_diff(top: &Path, untracked: &[String]) -> (String, Option<String>) {
    let mut diff = String::new();
    let mut done = 0usize;
    for path in untracked {
        if path == ".projecty" || path.starts_with(".projecty/") {
            continue;
        }
        let abs = top.join(path);
        match std::fs::metadata(&abs) {
            Ok(m) if m.is_file() && m.len() <= MAX_FILE => {}
            _ => continue,
        }
        if is_binary(&abs) {
            continue;
        }
        if done >= MAX_UNTRACKED {
            return (
                diff,
                Some(format!("未跟踪文件太多，只展开了前 {MAX_UNTRACKED} 个")),
            );
        }
        let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
        // ⚠️ 退出码 1 = 有差异，是正常结果。
        if let Ok(d) = git(top, &["diff", "--no-index", "--", null, path]) {
            if d.code == 1 {
                diff.push_str(&d.stdout);
                done += 1;
            }
        }
    }
    (diff, None)
}

/// 前 8KB 里有 NUL 就当二进制 —— `git diff --no-index` 对二进制只会吐
/// `Binary files differ`，画在面板上没意义。
fn is_binary(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(path) else {
        return true;
    };
    let mut buf = [0u8; 8192];
    let n = f.read(&mut buf).unwrap_or(0);
    buf[..n].contains(&0)
}

/// 一次提交的结果。`hash` 是短号（7 位左右），界面拿它拼「已提交 abc1234」。
#[derive(Serialize, Debug, Default)]
pub struct CommitResult {
    pub hash: String,
}

/// 提交工作区里的**全部**改动（`git add -A`，排除 agentd 自己的 `.projecty`）。
///
/// 面板没有逐文件勾选，所以语义就是「提交你现在看到的那一堆」—— 绝不能只提交
/// index 里已暂存的部分：用户看着「未提交 3」点提交，结果只提交了其中一个，是最糟的意外。
///
/// 空消息直接拒绝（不替用户编一条「update」），提交身份、钩子失败等原样翻译成一句人话。
pub fn commit(dir: &Path, message: &str) -> Result<CommitResult, String> {
    let msg = message.trim();
    if msg.is_empty() {
        return Err("提交说明不能为空".to_owned());
    }
    let top = toplevel(dir)?;
    let add =
        git(&top, &["add", "-A", "--", ".", EXCLUDE]).map_err(|e| format!("暂存失败：{e}"))?;
    if add.code != 0 {
        return Err(git_error(&add.stderr));
    }
    // `--quiet` 的约定：0 = 没有差异，1 = 有差异。
    let staged =
        git(&top, &["diff", "--cached", "--quiet"]).map_err(|e| format!("检查暂存区失败：{e}"))?;
    if staged.code == 0 {
        return Err("没有可提交的改动".to_owned());
    }
    let c = git(&top, &["commit", "-m", msg]).map_err(|e| format!("提交失败：{e}"))?;
    if c.code != 0 {
        return Err(commit_error(&c.stderr));
    }
    let h =
        git(&top, &["rev-parse", "--short", "HEAD"]).map_err(|e| format!("取提交号失败：{e}"))?;
    Ok(CommitResult {
        hash: h.stdout.trim().to_owned(),
    })
}

/// 推到当前分支的上游。**不带任何参数**：不猜 remote、不猜分支，更不 `--force`。
///
/// 没配上游就直接说（界面据此不摆「推送」按钮）；认证失败/被拒时挑 stderr 里
/// 最像原因的那一行 —— `git push` 的进度行太多，整段塞进浮层没人看。
pub fn push(dir: &Path) -> Result<(), String> {
    let top = toplevel(dir)?;
    let up = git(
        &top,
        &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"],
    )
    .map_err(|e| format!("推送失败：{e}"))?;
    if up.code != 0 || up.stdout.trim().is_empty() {
        return Err("当前分支还没有上游分支".to_owned());
    }
    let o = git(&top, &["push"]).map_err(|e| format!("推送失败：{e}"))?;
    if o.code == 0 {
        return Ok(());
    }
    Err(git_error(&o.stderr))
}

/// 工作目录 → 仓库根。提交/推送都在**仓库级**做（跟 diff 的范围一致）。
fn toplevel(dir: &Path) -> Result<PathBuf, String> {
    match git(dir, &["rev-parse", "--show-toplevel"]) {
        Ok(o) if o.code == 0 && !o.stdout.trim().is_empty() => Ok(PathBuf::from(o.stdout.trim())),
        Ok(_) => Err("这个目录还不是 git 仓库".to_owned()),
        Err(e) => Err(e),
    }
}

/// 挑一行能给用户看的 git 错误：优先 `fatal:` / `error:` / 被拒，其次第一行非空。
fn git_error(stderr: &str) -> String {
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    lines
        .iter()
        .find(|l| l.starts_with("fatal:") || l.starts_with("error:") || l.contains("[rejected]"))
        .or_else(|| lines.first())
        .map(|s| (*s).to_owned())
        .unwrap_or_else(|| "git 报错（没有输出）".to_owned())
}

/// 提交失败的翻译。最常见的两种情况其实用户能自己修，别让他去猜 git 的黑话。
fn commit_error(stderr: &str) -> String {
    if stderr.contains("Author identity unknown") || stderr.contains("tell me who you are") {
        return "还没配置 git 提交身份：先设置 user.name 和 user.email".to_owned();
    }
    if stderr.contains("pre-commit") || stderr.contains("hook") {
        return format!("提交钩子没过：{}", git_error(stderr));
    }
    git_error(stderr)
}

/// 读一次仓库状态 + 指定基准的 diff。**同步**函数：调用方放 `spawn_blocking` 里。
pub fn state(dir: &Path, scope: Scope) -> RepoState {
    let mut st = RepoState::default();
    let top = match git(dir, &["rev-parse", "--show-toplevel"]) {
        Ok(o) if o.code == 0 && !o.stdout.trim().is_empty() => PathBuf::from(o.stdout.trim()),
        // 不是仓库不是错误：界面要据此给「初始化仓库」。
        Ok(_) => return st,
        Err(e) => {
            st.problem = Some(e);
            return st;
        }
    };
    st.is_repo = true;
    st.toplevel = Some(top.display().to_string());

    // 分支：`symbolic-ref` 在空仓库（还没有第一个 commit）也能给出名字。
    if let Ok(o) = git(&top, &["symbolic-ref", "--short", "-q", "HEAD"]) {
        if o.code == 0 {
            let b = o.stdout.trim().to_owned();
            if !b.is_empty() {
                st.branch = Some(b);
            }
        }
    }

    st.has_head = git(&top, &["rev-parse", "--verify", "HEAD"])
        .map(|o| o.code == 0)
        .unwrap_or(false);

    // upstream / 领先落后：没配 upstream 时 `rev-list` 会 fatal，静默当 0。
    if let Ok(o) = git(
        &top,
        &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"],
    ) {
        if o.code == 0 {
            let up = o.stdout.trim().to_owned();
            if !up.is_empty() {
                st.upstream = Some(up);
                if let Ok(c) = git(
                    &top,
                    &["rev-list", "--left-right", "--count", "@{u}...HEAD"],
                ) {
                    if c.code == 0 {
                        let mut it = c.stdout.split_whitespace();
                        st.behind = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
                        st.ahead = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
                    }
                }
            }
        }
    }

    // status 只跑一次：三个计数和未跟踪清单都从它出来。
    let (counts, untracked) = match git(&top, &["status", "--porcelain=v1", "-z", "-uall"]) {
        Ok(o) if o.code == 0 => parse_status(&o.stdout),
        _ => (Counts::default(), Vec::new()),
    };
    st.counts = counts;

    st.diff = match scope {
        // 未提交：已暂存 + 未暂存一起，对 HEAD。空仓库没有 HEAD ⇒ 全靠下面的未跟踪。
        Scope::Work => {
            let mut d = if st.has_head {
                diff_of(&top, &["diff", "HEAD", "--", ".", EXCLUDE])
            } else {
                String::new()
            };
            let (u, note) = untracked_diff(&top, &untracked);
            st.note = note;
            d.push_str(&u);
            d
        }
        // 未暂存：index → 工作区。未跟踪文件还没进 index，也算在内。
        Scope::Unstaged => {
            let mut d = diff_of(&top, &["diff", "--", ".", EXCLUDE]);
            let (u, note) = untracked_diff(&top, &untracked);
            st.note = note;
            d.push_str(&u);
            d
        }
        // 已暂存：HEAD → index。空仓库也能用（git 拿空树当基准）。
        Scope::Staged => diff_of(&top, &["diff", "--cached", "--", ".", EXCLUDE]),
        // 已提交：`@{u}...HEAD` = 上游到当前分支的合并基 → HEAD，正好是「还没推上去的那几个」。
        // 没配上游就没有可比的基（`rev-list` 会 fatal），静默当空。
        Scope::Head => {
            if st.upstream.is_none() {
                String::new()
            } else {
                diff_of(&top, &["diff", "@{u}...HEAD", "--", ".", EXCLUDE])
            }
        }
    };

    st
}

/// `git init`。用户点按钮才走这里 —— 会在他的目录里建 `.git`。
pub fn init(dir: &Path) -> Result<(), String> {
    let o = git(dir, &["init"])?;
    if o.code == 0 {
        return Ok(());
    }
    let msg = o.stderr.lines().next().unwrap_or("").trim().to_owned();
    Err(if msg.is_empty() {
        "git init 失败".to_owned()
    } else {
        msg
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("projecty-git-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn run(dir: &Path, args: &[&str]) {
        let o = crate::spawn::cmd("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("测试需要本机装 git");
        assert!(o.status.success(), "git {args:?} 失败");
    }

    fn commit_once(dir: &Path, msg: &str) {
        run(
            dir,
            &[
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "commit",
                "-qm",
                msg,
            ],
        );
    }

    #[test]
    fn non_repo_reports_not_a_repo_without_problem() {
        let dir = tmp("nonrepo");
        let st = state(&dir, Scope::Work);
        assert!(!st.is_repo, "普通目录不能报成仓库");
        assert!(st.problem.is_none(), "不是仓库不是错误：{:?}", st.problem);
        assert!(st.diff.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn init_then_state_shows_untracked_then_modified() {
        let dir = tmp("flow");
        assert!(!state(&dir, Scope::Work).is_repo);

        init(&dir).expect("git init 要成功");
        let st = state(&dir, Scope::Work);
        assert!(st.is_repo);
        // macOS 的 `/var` 是 `/private/var` 的软链，git 会回真实路径 ⇒ 比规范化后的。
        assert_eq!(
            std::fs::canonicalize(st.toplevel.as_deref().unwrap()).unwrap(),
            std::fs::canonicalize(&dir).unwrap()
        );
        assert!(st.branch.is_some(), "空仓库也要有分支名");
        assert!(st.upstream.is_none(), "没配 upstream 不能瞎报");
        assert!(!st.has_head, "还没提交过");

        std::fs::write(dir.join("a.txt"), "hello\n").unwrap();
        let st = state(&dir, Scope::Work);
        assert!(
            st.diff.contains("new file mode") && st.diff.contains("+hello"),
            "未跟踪文件要展开成新增 diff：{}",
            st.diff
        );
        assert_eq!(st.counts.work, 1, "未跟踪算一个未提交文件");

        run(&dir, &["add", "-A"]);
        commit_once(&dir, "init");
        let st = state(&dir, Scope::Work);
        assert!(st.diff.is_empty(), "提交干净后不该还有 diff");
        assert_eq!(st.counts.work, 0);
        assert!(st.has_head);

        std::fs::write(dir.join("a.txt"), "hello\nworld\n").unwrap();
        let st = state(&dir, Scope::Work);
        assert!(st.diff.contains("+world"), "工作区改动要出现：{}", st.diff);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn projecty_dir_and_binary_are_skipped() {
        let dir = tmp("skip");
        init(&dir).unwrap();
        std::fs::create_dir_all(dir.join(".projecty/snapshots")).unwrap();
        std::fs::write(dir.join(".projecty/snapshots/x"), "内部快照").unwrap();
        std::fs::write(dir.join("bin.dat"), [0u8, 1, 2, 3]).unwrap();
        std::fs::write(dir.join("ok.txt"), "看得见\n").unwrap();

        let st = state(&dir, Scope::Work);
        assert!(
            !st.diff.contains(".projecty"),
            "agentd 自己的目录不该进变更"
        );
        assert!(!st.diff.contains("bin.dat"), "二进制不该进变更");
        assert!(st.diff.contains("ok.txt"), "普通文本要出现");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 三个工作区口径各看各的：同一个文件在「未提交」里出现，在「已暂存」里不出现。
    #[test]
    fn scopes_split_staged_and_unstaged() {
        let dir = tmp("scopes");
        init(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        run(&dir, &["add", "-A"]);
        commit_once(&dir, "init");

        // a.txt 改在工作区（未暂存），b.txt 加进 index（已暂存），c.txt 没跟踪
        std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(dir.join("b.txt"), "staged\n").unwrap();
        run(&dir, &["add", "b.txt"]);
        std::fs::write(dir.join("c.txt"), "untracked\n").unwrap();

        let work = state(&dir, Scope::Work);
        assert!(work.diff.contains("+two"), "未提交要含工作区改动");
        assert!(work.diff.contains("+staged"), "未提交要含已暂存");
        assert!(work.diff.contains("+untracked"), "未提交要含未跟踪");
        assert_eq!(work.counts.work, 3, "三个文件：{}", work.counts.work);

        let unstaged = state(&dir, Scope::Unstaged);
        assert!(unstaged.diff.contains("+two"));
        assert!(
            !unstaged.diff.contains("+staged"),
            "已暂存的不该出现在未暂存里"
        );
        assert!(unstaged.diff.contains("+untracked"), "未跟踪算未暂存");
        assert_eq!(unstaged.counts.unstaged, 2);

        let staged = state(&dir, Scope::Staged);
        assert!(staged.diff.contains("+staged"));
        assert!(!staged.diff.contains("+two"), "工作区改动不该出现在已暂存");
        assert!(!staged.diff.contains("+untracked"), "未跟踪还没暂存");
        assert_eq!(staged.counts.staged, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 已提交：只有一次提交的仓库也要看得到（跟上游比，而不是跟 `HEAD~1`）。
    #[test]
    fn head_scope_works_with_single_commit() {
        let dir = tmp("head");
        let remote = tmp("head-remote");
        init(&dir).unwrap();
        run(
            &dir,
            &["init", "--bare", "-q", remote.to_string_lossy().as_ref()],
        );
        std::fs::write(dir.join("only.txt"), "唯一一次提交\n").unwrap();
        run(&dir, &["add", "-A"]);
        commit_once(&dir, "first");
        run(
            &dir,
            &["remote", "add", "origin", remote.to_string_lossy().as_ref()],
        );

        // 没配上游 ⇒ 空：没有「领先上游」这回事。
        assert!(state(&dir, Scope::Head).diff.is_empty());

        run(&dir, &["push", "-q", "-u", "origin", "HEAD"]);
        std::fs::write(dir.join("second.txt"), "第二次\n").unwrap();
        run(&dir, &["add", "-A"]);
        commit_once(&dir, "second");

        let st = state(&dir, Scope::Head);
        assert_eq!(st.ahead, 1);
        assert!(
            st.diff.contains("+第二次"),
            "领先上游的那次提交要看得到：{}",
            st.diff
        );
        assert!(
            !st.diff.contains("+唯一一次提交"),
            "已经推上去的提交不该再出现"
        );

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&remote);
    }

    /// 提交：把工作区全部改动一次收进去，agentd 自己的 `.projecty` 不能跟着进仓库。
    #[test]
    fn commit_takes_everything_but_projecty() {
        let dir = tmp("commit");
        init(&dir).unwrap();
        run(&dir, &["config", "user.email", "t@t"]);
        run(&dir, &["config", "user.name", "t"]);
        std::fs::write(dir.join("staged.txt"), "已暂存\n").unwrap();
        run(&dir, &["add", "staged.txt"]);
        std::fs::write(dir.join("work.txt"), "还没暂存\n").unwrap();
        std::fs::create_dir_all(dir.join(".projecty/snapshots")).unwrap();
        std::fs::write(dir.join(".projecty/snapshots/x"), "内部快照").unwrap();

        let r = commit(&dir, "  一次提交  ").unwrap();
        assert!(!r.hash.is_empty(), "要回一个短号");

        let tracked = git(&dir, &["ls-files"]).unwrap().stdout;
        assert!(tracked.contains("staged.txt"));
        assert!(tracked.contains("work.txt"), "没暂存的改动也要一起提交");
        assert!(
            !tracked.contains(".projecty"),
            "内部目录不许进仓库：{tracked}"
        );
        assert!(
            state(&dir, Scope::Work).diff.is_empty(),
            "提交完工作区应该干净"
        );

        // 没有改动时别造一个空提交。
        assert_eq!(commit(&dir, "再来一次").unwrap_err(), "没有可提交的改动");
        assert_eq!(commit(&dir, "   ").unwrap_err(), "提交说明不能为空");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 推送：推到上游之后「领先」归零；没配上游时直说，不瞎猜 remote。
    #[test]
    fn push_moves_ahead_to_zero() {
        let dir = tmp("push");
        let remote = tmp("push-remote");
        init(&dir).unwrap();
        run(
            &dir,
            &["init", "--bare", "-q", remote.to_string_lossy().as_ref()],
        );
        run(&dir, &["config", "user.email", "t@t"]);
        run(&dir, &["config", "user.name", "t"]);
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();

        assert_eq!(push(&dir).unwrap_err(), "当前分支还没有上游分支");

        run(
            &dir,
            &["remote", "add", "origin", remote.to_string_lossy().as_ref()],
        );
        commit(&dir, "init").unwrap();
        run(&dir, &["push", "-q", "-u", "origin", "HEAD"]);

        std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        commit(&dir, "ahead").unwrap();
        assert_eq!(state(&dir, Scope::Head).ahead, 1);

        push(&dir).unwrap();
        assert_eq!(state(&dir, Scope::Head).ahead, 0, "推完就不领先了");

        let log = git(&remote, &["log", "--oneline"]).unwrap().stdout;
        assert_eq!(log.lines().count(), 2, "远端要收到两次提交：{log}");

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&remote);
    }
}
