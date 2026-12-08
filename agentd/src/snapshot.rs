//! 每轮执行前的**工作区快照** —— 撤回时把文件整批退回去。
//!
//! # 为什么不用 `.bak` 堆文件
//!
//! 原来 `edit_file` / `write_file` 每次动手前把整份文件 copy 到
//! `<工作目录>/.projecty/edits/`，永不清理；`latest.json` 又只记「每个文件最近一次」
//! ⇒ 一个文件只能退一步，磁盘还随对话线性涨。2026-10-17 用户：「如果对话越来越多，
//! 那么备份文件越来越多？是这样吗」—— 是的，所以换成快照。
//!
//! # 做法（对齐 opencode 的 snapshot）
//!
//! 在工作目录的 `.projecty/snapshots/` 建一个**私有 git 仓库**（`--git-dir` 指它、
//! `--work-tree` 指工作目录）：每轮执行**开始前** `git add -A` + `git write-tree`
//! 拿一个 tree hash，记进那轮的 `RunRecord.snapshot`。撤回 = `read-tree --reset -u`
//! 回到那个 tree。
//!
//! - **不依赖工作目录本身是 git 仓库**，也不会碰你项目里的 `.git`；
//! - git 按内容寻址 ⇒ 同一份内容只存一份，不会随轮数线性膨胀；
//! - 能退到**任意一轮**（不再只退一步）。
//!
//! ⚠️ 快照**不读工作区的 `.gitignore`**（2026-10-17 用户拍板）。对齐 VS Code /
//!    JetBrains 的本地历史 —— 那些工具按文件存副本、跟版本控制无关，自然也不认
//!    `.gitignore`，所以 `.env` / `local.db` 这类被 ignore 的文件删了能撤回。
//!    真正排除的只有 [`SKIP_DIRS`]（依赖 / 构建产物 / `.git` / 自己）和单文件超过
//!    [`MAX_FILE`] 的。
//!
//! ⚠️ 快照失败**绝不拦着执行**：机器上没装 git、目录没权限、盘满了…… 都只是
//!    「这一轮退不回去」，不能因此让助手干不了活。所有对外函数都返回 `Option` / 把错
//!    吞成一句提示。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// 私有仓库放哪儿（相对工作目录）。
const SNAP_DIR: &str = ".projecty/snapshots";

/// 快照**永不跟进**的目录。自己（套自己会无限递归）、依赖、构建产物、git 元数据。
///
/// ⚠️ 这份表是**唯一出口**：`info/exclude` 由它生成，`add -f` 的 pathspec 也由它生成。
///    `add -f` 会连 `info/exclude` 一起绕过，光写 exclude 文件是拦不住的。
const SKIP_DIRS: &[&str] = &[
    ".projecty",
    ".git",
    "node_modules",
    "target",
    "dist",
    "build",
    "out",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".venv",
    "venv",
    "__pycache__",
    ".cache",
    "coverage",
    // 其它生态的依赖 / 缓存目录（现在 `.gitignore` 不再帮我们挡了，得自己列）
    "vendor",
    "Pods",
    "DerivedData",
    ".gradle",
    ".terraform",
    ".tox",
    ".mypy_cache",
    ".pytest_cache",
    ".pnpm-store",
    ".parcel-cache",
    ".turbo",
    "bower_components",
];

/// 单文件上限：超过就不进快照。
///
/// VS Code 的本地历史也是这条线（`workbench.localHistory.maxFileSize` 默认 256 KB）。
/// 不设的话，被 ignore 的 `local.db`、几 MB 的日志会每轮被 hash 一遍。
const MAX_FILE: u64 = 256 * 1024;

/// `info/exclude` 的内容 —— 由 [`SKIP_DIRS`] 生成，别另写一份。
fn excludes_text() -> String {
    let mut s = String::from("# 快照自己的排除表 —— 由 snapshot.rs 的 SKIP_DIRS 生成\n");
    for d in SKIP_DIRS {
        s.push_str(&format!("/{d}/\n"));
    }
    s
}

fn repo_git(workdir: &Path) -> PathBuf {
    workdir.join(SNAP_DIR).join(".git")
}

/// 同一个工作目录的 git 操作必须**串行**。
///
/// ⚠️ `index.lock` 是仓库级的：两个连接指向同一个工作目录、或者无人值守和
///    工作台会话同时开跑，`git add` 会直接 `fatal: Unable to create ... index.lock`
///    ⇒ `snap()` 返回 `None` ⇒ 那一轮**静默失去撤回能力**（不报错、不提示）。
///    2026-10-17 实测：4 个并发里 3 个失败。
///
/// 进程内用一把按目录分的锁；进程外（另一个 agentd 实例）靠 [`git_retry`] 退避重试。
fn gate(workdir: &Path) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    let map = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    // 锁中毒不影响正确性（我们保护的只是「别并发跑 git」）⇒ 直接拿回来用
    let mut g = map.lock().unwrap_or_else(|e| e.into_inner());
    g.entry(workdir.to_path_buf())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

/// 带退避重试地跑 git —— 专门对付 `index.lock` 被别人占着。
///
/// 只重试这一种错：其它错误（路径不存在、不是仓库）重试多少次都一样。
fn git_retry(workdir: &Path, args: &[&str]) -> Result<String, String> {
    let mut last = String::new();
    for attempt in 0..6 {
        match git(workdir, args) {
            Ok(v) => return Ok(v),
            Err(e) => {
                if !e.contains("index.lock") {
                    return Err(e);
                }
                last = e;
                // 50ms → 100ms → 200ms …：锁通常只被持有几十毫秒
                std::thread::sleep(std::time::Duration::from_millis(50 << attempt));
            }
        }
    }
    Err(last)
}

/// 跑一条 git 命令（`--git-dir` / `--work-tree` 都显式给，不依赖 cwd）。
///
/// ⚠️ `-c core.quotePath=false` 必须带：默认 `true` 时 git 把**非 ASCII 字节**
///    （中文文件名的高字节）按八进制转义输出——`池朝朋PPT.pptx` 变成
///    `\346\261\240\351\202\254PPT.pptx`，界面拿到直接渲染就是乱码（2026-10-28
///    用户：审阅卡片里中文名显示不对）。关掉后 git 原样输出 UTF-8 字节，
///    `String::from_utf8_lossy` 一接就是正确的中文。改动所有走 `git()` 的调用
///    （`stat` / `preview_*` / `restore`），不改路径里的反斜杠/引号转义规则
///    （那种路径仍会被 git 包 `"..."` 并 `\` 转义，但中文场景下不会再踩到）。
fn git(workdir: &Path, args: &[&str]) -> Result<String, String> {
    let out = crate::spawn::cmd("git")
        .arg("-c")
        .arg("core.quotePath=false")
        .arg("--git-dir")
        .arg(repo_git(workdir))
        .arg("--work-tree")
        .arg(workdir)
        .args(args)
        .output()
        .map_err(|e| format!("调不动 git：{e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            format!(
                "git {} 失败（退出码 {:?}）",
                args.join(" "),
                out.status.code()
            )
        } else {
            err
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// 确保私有仓库存在（第一次用时建）。
///
/// ⚠️ 用 `git init <目录>` 而不是 `--separate-git-dir`：后者会在**你的项目根**
///    放一个 `.git` 文件，等于污染工作目录。
fn ensure(workdir: &Path) -> Result<(), String> {
    // 先确认外层仓库不报我们（放在 `gd.is_dir()` 那个短路**之前**：已经建过快照的
    //    仓库同样需要这一步，不然老目录永远修不上）。
    ignore_self_in_outer_repo(workdir);
    let dir = workdir.join(SNAP_DIR);
    let gd = repo_git(workdir);
    if gd.is_dir() {
        return Ok(());
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("建不了 {}：{e}", dir.display()))?;
    let out = crate::spawn::cmd("git")
        .arg("init")
        .arg("-q")
        .arg(&dir)
        .output()
        .map_err(|e| format!("调不动 git：{e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git init 失败：{}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    // 忽略规则写进 info/exclude（不碰用户可能存在的 .gitignore）
    std::fs::write(gd.join("info").join("exclude"), excludes_text())
        .map_err(|e| format!("写不了忽略规则：{e}"))?;
    // 提交身份：快照是内部行为，不该依赖用户配没配 git
    let _ = git(
        workdir,
        &["config", "user.email", "snapshot@projecty.local"],
    );
    let _ = git(workdir, &["config", "user.name", "projecty"]);
    // 未跟踪文件的缓存：让下一轮的 `add -A` 少扫一遍（大仓库能快一个量级）
    let _ = git(workdir, &["config", "core.untrackedCache", "true"]);
    Ok(())
}

/// 外层那份**用户的**仓库里要盖住的条目：整个 `.projecty/`，不只是 [`SNAP_DIR`]
/// （那底下还挂着会话状态，全都是我们写的、跟他项目无关的东西）。
const OUTER_ENTRY: &str = "/.projecty/";

/// 让**用户自己那份仓库**别再在 `git status` 里报 `.projecty/`。
///
/// 快照的排除表写在我们自己那份私有仓库里（[`repo_git`]），管不到外层：外层仓库没
/// ignore `.projecty/` 时，它一直挂在 `git status --short` 的 `??` 里 —— 模型每轮看
/// 仓库状态都多一条噪声，还可能被 `git add -A` 顺手提交进他的仓库（2026-11-05 实测：
/// deerclaw 的 `git status` 第 26 行就是它；pujie 侥幸没事，靠的是用户自己
/// `.gitignore` 第 3 行）。
///
/// 只写 `.git/info/exclude`：**只在这台机器生效、不提交、不进 PR** —— git 给「我自己的
/// 目录，别问我」留的就是这一格。用户的 `.gitignore` 是他的文件，不替他改。
///
/// 一条都不写的两种情况：外层根本不是 git 仓库；`git check-ignore` 说已经被**任何一层**
/// 规则盖住了（他的 `.gitignore` / 全局 excludes / 这份 `info/exclude` 自己）。判据交给
/// git 算，不在这儿重实现一遍 ignore 规则。
fn ignore_self_in_outer_repo(workdir: &Path) {
    // 一个进程里一个目录只问一次：`ensure` 每轮开工都跑，两次 git 子进程不必反复花。
    static DONE: OnceLock<Mutex<HashMap<PathBuf, bool>>> = OnceLock::new();
    let done = DONE.get_or_init(|| Mutex::new(HashMap::new()));
    {
        let mut g = done.lock().unwrap_or_else(|e| e.into_inner());
        if g.insert(workdir.to_path_buf(), true).is_some() {
            return;
        }
    }
    let Some(gitdir) = outer_git_dir(workdir) else {
        return; // 不是 git 仓库：没有 `git status` 可污染，什么也不做
    };
    if outer_ignores_self(workdir) != Some(false) {
        return; // 已经盖住了，或者判不出来 ⇒ 宁可多留一条 `??`，不往他仓库写东西
    }
    let exclude = gitdir.join("info").join("exclude");
    if let Some(dir) = exclude.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut text = std::fs::read_to_string(&exclude).unwrap_or_default();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&format!(
        "# Projecty Agent在这个目录里放的状态（快照 / 会话），只在本机生效、不提交\n{OUTER_ENTRY}\n"
    ));
    match std::fs::write(&exclude, text) {
        Ok(_) => tracing::info!(
            file = %exclude.display(),
            entry = OUTER_ENTRY,
            "往这个仓库的本机排除表里加了一条 /.projecty/（不提交、不改你的 .gitignore）"
        ),
        Err(e) => tracing::warn!(file = %exclude.display(), error = %e, "本机排除表写不进去"),
    }
}

/// 外层**用户那份**仓库的 git 目录。
///
/// worktree / 子模块下它不是 `<workdir>/.git` 而是一个 `gitdir:` 指过去的文件，
/// 所以问 git 自己，不猜路径。不是仓库 ⇒ `None`。
fn outer_git_dir(workdir: &Path) -> Option<PathBuf> {
    let out = crate::spawn::cmd("git")
        .arg("-C")
        .arg(workdir)
        .args(["rev-parse", "--absolute-git-dir"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (!s.is_empty()).then_some(PathBuf::from(s))
}

/// 外层仓库是不是已经把 `.projecty/` 盖住了：`Some(true)` 是、`Some(false)` 否、
/// `None` 判不出来（退出码不是 0/1）。
fn outer_ignores_self(workdir: &Path) -> Option<bool> {
    let out = crate::spawn::cmd("git")
        .arg("-C")
        .arg(workdir)
        .args(["check-ignore", "--no-index", "-q", ".projecty/"])
        .output()
        .ok()?;
    match out.status.code() {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    }
}

/// 上一轮发现「太大、不进快照」的文件（相对路径，一行一个）。
fn oversize_path(workdir: &Path) -> PathBuf {
    workdir.join(SNAP_DIR).join("oversize.txt")
}

fn oversize_list(workdir: &Path) -> Vec<String> {
    std::fs::read_to_string(oversize_path(workdir))
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

/// `git add` 的 pathspec：整个工作目录，减掉 [`SKIP_DIRS`] 和已知的超大文件。
fn pathspecs(workdir: &Path) -> Vec<String> {
    let mut v = vec![".".to_string()];
    for d in SKIP_DIRS {
        v.push(format!(":(exclude,glob)**/{d}/**"));
        v.push(format!(":(exclude,literal){d}"));
    }
    for p in oversize_list(workdir) {
        v.push(format!(":(exclude,literal){p}"));
    }
    v
}

/// 本进程临时用的 pathspec 清单文件（快照私有目录，已被 `SKIP_DIRS` 排除 ⇒ 不会进快照；
/// 带标签 + PID 避免同一进程里 `add` / `rm` 两处、以及两个 agentd 进程互相覆盖）。
fn pathspec_file(workdir: &Path, tag: &str) -> PathBuf {
    workdir
        .join(SNAP_DIR)
        .join(format!(".pathspec-{tag}-{}", std::process::id()))
}

/// 把 pathspec 清单 NUL 分隔写成文件，返回给 git 的 `--pathspec-from-file=…` 参数。
///
/// 走文件而非命令行参数是为了绕开 `ARG_MAX`（见 `sync_index` 的注释）。
fn write_pathspecs(workdir: &Path, tag: &str, specs: &[String]) -> Result<String, String> {
    let pf = pathspec_file(workdir, tag);
    let mut body = Vec::new();
    for p in specs {
        body.extend_from_slice(p.as_bytes());
        body.push(0);
    }
    std::fs::write(&pf, &body).map_err(|e| format!("写 git pathspec 清单失败：{e}"))?;
    pf.to_str()
        .map(|s| format!("--pathspec-from-file={s}"))
        .ok_or_else(|| "git pathspec 清单路径不是 UTF-8".to_string())
}

/// 把工作区同步进 index —— **包括被 `.gitignore` 忽略的文件**。
///
/// `-f` 是关键：没有它 `add -A` 会读工作区里的 `.gitignore`，`.env` 这类文件永远
/// 进不了快照，删了就撤不回来。绕开 `.gitignore` 的代价是 `info/exclude` 也一起失效，
/// 所以依赖 / 构建目录必须由 [`pathspecs`] 显式排掉。
///
/// ⚠️ pathspec 走**文件**而不是命令行参数（2026-11-22 用户报「同步工作区失败：
///    调不动 git：Argument list too long (os error 7)」）：排除清单里每个已知超大文件
///    一条 pathspec，工作区里大文件一多（视频 / 图片 / 数据库），参数总长就会超过
///    `ARG_MAX`（各平台不同，本机 1MB）⇒ `execve` 直接 E2BIG，快照整个失败、撤回入口全丢。
///    `git add --pathspec-from-file` 从文件读清单，长度不受命令行限制；文件放在
///    `.projecty/snapshots/`（已在 SKIP_DIRS 里），不会把自己加进快照。
fn sync_index(workdir: &Path) -> Result<(), String> {
    let ps = pathspecs(workdir);
    let spec_arg = write_pathspecs(workdir, "add", &ps)?;
    let args = [
        "add",
        "-A",
        "-f",
        "--ignore-errors",
        "--pathspec-file-nul",
        &spec_arg,
    ];
    let r = git_retry(workdir, &args);
    // 清单是每次重写的临时物，成败都删掉，别在快照目录里留垃圾。
    let _ = std::fs::remove_file(pathspec_file(workdir, "add"));
    r.map(|_| ())
}

/// 把超过 [`MAX_FILE`] 的文件从树里摘掉，返回新的 tree。
///
/// 摘掉的路径记进 `oversize.txt`，下一轮由 [`pathspecs`] 直接排除 —— 否则每轮都要
/// 重新 hash 一遍那个大文件。
fn drop_oversize(workdir: &Path, tree: &str) -> Result<String, String> {
    let out = git_retry(workdir, &["ls-tree", "-r", "-l", tree])?;
    let mut big: Vec<String> = Vec::new();
    for line in out.lines() {
        let Some((meta, path)) = line.split_once('\t') else {
            continue;
        };
        let size = meta
            .rsplit(' ')
            .next()
            .unwrap_or("")
            .parse::<u64>()
            .unwrap_or(0);
        if size > MAX_FILE {
            big.push(path.to_string());
        }
    }
    if big.is_empty() {
        return Ok(tree.to_string());
    }
    let mut list = oversize_list(workdir);
    for p in &big {
        if !list.contains(p) {
            list.push(p.clone());
        }
    }
    list.sort();
    std::fs::write(oversize_path(workdir), list.join("\n") + "\n")
        .map_err(|e| format!("记不下超大文件清单：{e}"))?;
    // 同样走文件：big 一多（几千个大文件），命令行 pathspec 就会 E2BIG。
    let spec_arg = write_pathspecs(workdir, "rm", &big)?;
    let args = [
        "rm",
        "--cached",
        "-f",
        "--ignore-unmatch",
        "--pathspec-file-nul",
        &spec_arg,
    ];
    let r = git_retry(workdir, &args);
    let _ = std::fs::remove_file(pathspec_file(workdir, "rm"));
    r?;
    git_retry(workdir, &["write-tree"])
}

/// 打一个快照，返回 tree hash。失败 ⇒ `None`（**不拦执行**，见模块头）。
///
/// `label` 只进 commit message，方便 `git log` 里认（调试用，不参与逻辑）。
pub fn snap(workdir: &Path, label: &str) -> Option<String> {
    if !workdir.is_dir() {
        return None;
    }
    // ⚠️ `Arc` 必须先绑到变量：`gate(x).lock()` 里的 `Arc` 是临时值，
    //    语句结束就释放，而 `MutexGuard` 还借着它 ⇒ E0716。
    let arc = gate(workdir);
    let _held = arc.lock().unwrap_or_else(|e| e.into_inner());
    ensure(workdir).ok()?;
    sync_index(workdir).ok()?;
    let mut tree = git_retry(workdir, &["write-tree"]).ok()?;
    if tree.is_empty() {
        return None;
    }
    // 超大文件摘掉；这一步失败不能把整次快照废掉，退回原来的树就行
    if let Ok(t) = drop_oversize(workdir, &tree) {
        tree = t;
    }
    // ⚠️ 必须落成一个 commit：只有 tree 的话，`git gc` 会把没人引用的对象回收掉，
    //    几轮之后撤回就找不到那棵树了。commit 挂在 HEAD 上 ⇒ 一直活着。
    let msg = format!("snapshot {label}");
    let _ = git(workdir, &["commit", "-q", "--allow-empty", "-m", &msg]);
    Some(tree)
}

/// 把工作区恢复到某个快照。
///
/// 返回**动了多少个文件**（给界面说「退回了 N 个文件」）。
///
/// ⚠️ `read-tree --reset -u`：index 和工作区一起重置。**凡是快照里没有、而现在
///    工作区里有的文件都会被删掉** —— 包括「这一轮开始之后才出现的文件」。
///
///    这是「退回这一轮开始之前」的字面语义（那一刻它确实不存在），但要知道代价：
///    助手在跑的那几分钟里用户自己新建的草稿文件，撤回时也会一起消失
///    （2026-10-17 实测：`scratch.txt` 被删）。见 `docs`/汇报里的取舍说明。
pub fn restore(workdir: &Path, tree: &str) -> Result<usize, String> {
    require_repo(workdir)?;
    // ⚠️ `Arc` 必须先绑到变量：`gate(x).lock()` 里的 `Arc` 是临时值，
    //    语句结束就释放，而 `MutexGuard` 还借着它 ⇒ E0716。
    let arc = gate(workdir);
    let _held = arc.lock().unwrap_or_else(|e| e.into_inner());
    // ⚠️ 这里调 `preview_locked` 而不是 `preview`：锁已经拿着了，再进去拿一次
    //    会自死锁（`std::sync::Mutex` 不可重入）。
    let plan = preview_locked(workdir, tree)?;
    git_retry(workdir, &["read-tree", "--reset", "-u", tree])
        .map_err(|e| format!("恢复失败：{e}"))?;
    Ok(plan.restore.len() + plan.remove.len())
}

/// 撤回**会动哪些文件** —— `restore` 自己用它算「动了几个文件」。
///
/// 用户 2026-10-17：「撤回就把新建的文件删除我觉得没问题，但撤回的时候请告知
/// 哪些文件会被撤回」。给用户看的那份清单走 [`preview_changes`]（带 diff 和行数），
/// 这里只剩 `restore` 内部那一步。
///
/// ⚠️ `preview_locked` 会 `add -A` 同步一次 index（跟 `restore` 第一步一样）。
///    这是**读**语义上的轻微副作用：只动快照仓库自己的 index，不碰工作区和用户的 `.git`。
#[derive(Debug, Default, Clone, serde::Serialize)]
pub struct Preview {
    /// 会被还原 / 重建的（快照里有：改过的、删掉的）。
    pub restore: Vec<String>,
    /// 会被**删掉**的（快照里没有、现在有 —— 这一轮开始之后才出现的）。
    pub remove: Vec<String>,
}

/// 相对某棵快照树，工作区现在改了什么（unified diff，给右栏「代码变更」面板）。
///
/// ⚠️ 跟 `preview_locked` 同一套前置：必须先把工作区同步进 index，否则**新建**的文件
///    不会出现在 diff 里（`git diff <tree>` 比的是 tree 与 index/工作区）。
pub fn patch(workdir: &Path, tree: &str, end: Option<&str>) -> Result<String, String> {
    require_repo(workdir)?;
    let arc = gate(workdir);
    let _held = arc.lock().unwrap_or_else(|e| e.into_inner());
    // 同 `stat`：两树之间 diff 不需要同步 index。
    if end.is_none() {
        sync_index(workdir).map_err(|e| format!("同步工作区失败：{e}"))?;
    }
    diff_locked(workdir, tree, end)
}

/// 调用方**必须已经持有 `gate`**；`end` 为 `None`（树 vs 当前工作区）时还必须
/// `sync_index` 过了。
///
/// 抽出来是给 [`preview_changes`] 用的：撤回预览要「清单 + diff」两样，
/// 各自进去锁一次就要跑两遍 `git add -A`（大仓库上是真慢）。
fn diff_locked(workdir: &Path, tree: &str, end: Option<&str>) -> Result<String, String> {
    let mut args: Vec<&str> = vec!["diff", "--no-color", "--no-ext-diff", tree];
    if let Some(e) = end {
        args.push(e);
    }
    let out = git_retry(workdir, &args).map_err(|e| format!("算不出改动：{e}"))?;
    // 超大 diff 传回去也没人看得完，还容易把页面卡死 ⇒ 截断并明说。
    const MAX: usize = 400 * 1024;
    if out.len() > MAX {
        let mut cut = MAX;
        while cut > 0 && !out.is_char_boundary(cut) {
            cut -= 1;
        }
        return Ok(format!(
            "{}\n\n…（改动太大，只显示前 {} KB）",
            &out[..cut],
            MAX / 1024
        ));
    }
    Ok(out)
}

/// 相对某棵快照树，工作区现在改了**哪些文件、各多少行** —— 对话流末尾的「本轮改动」清单。
///
/// 跟 `patch` 同一个基准（`RunRecord.snapshot` = 那一轮**开始前**的 tree），所以它看到的是
/// **目录级的真实改动**，不挑工具：`edit_file` / `write_file`、`run_command` 里的重定向、
/// 脚手架命令、MCP 工具下载、模型自己落盘的文件 —— 只要落在工作目录里就都算。
///
/// ⚠️ 两条边界（调用方要如实告诉用户，别把「没列出来」说成「没改」）：
///    - [`SKIP_DIRS`]（`node_modules` / `vendor` / `dist` / `build` / `.cache`…）永不跟进；
///    - 单文件超过 [`MAX_FILE`] 的不进快照（`drop_oversize` 会把它从树里摘掉）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct FileStat {
    /// 相对工作目录的路径。改名按「删旧的 + 加新的」两条算（见下面的 `--no-renames`）。
    pub path: String,
    /// `A` 新增 / `M` 修改 / `D` 删除。
    pub status: char,
    /// 加了 / 删了多少行（二进制文件是 0/0，看 `binary`）。
    pub add: usize,
    pub del: usize,
    /// numstat 给 `-` ⇒ 二进制，行数没意义。
    pub binary: bool,
}

pub fn stat(workdir: &Path, tree: &str, end: Option<&str>) -> Result<Vec<FileStat>, String> {
    require_repo(workdir)?;
    // ⚠️ `Arc` 必须先绑到变量：`gate(x).lock()` 里的 `Arc` 是临时值，
    //    语句结束就释放，而 `MutexGuard` 还借着它 ⇒ E0716。
    let arc = gate(workdir);
    let _held = arc.lock().unwrap_or_else(|e| e.into_inner());
    // 同 `patch`：不同步 index 就看不到「快照之后新建」的文件。
    // ⚠️ 有 `end`（两棵树之间 diff）时**不用**同步：两边都是 git 对象，
    //    白搭一次全量 `add -A`（大仓库上是真慢）。
    if end.is_none() {
        sync_index(workdir).map_err(|e| format!("同步工作区失败：{e}"))?;
    }
    stat_locked(workdir, tree, end)
}

/// 调用方**必须已经持有 `gate`**；`end` 为 `None`（树 vs 当前工作区）时还必须
/// `sync_index` 过了（[`preview_changes`] 一次同步算两样）。
///
/// `end` = 这一轮**结束时**的快照树 ⇒ 两树 diff（「本轮改动」的精确口径）。
fn stat_locked(workdir: &Path, tree: &str, end: Option<&str>) -> Result<Vec<FileStat>, String> {
    // ⚠️ `--no-renames` 是必须的：默认的 `R100` 在 `--name-status` 里给
    //    `R100\told\tnew`（两个路径），在 `--numstat` 里给 `0\t0\told => new`（一个怪字符串）
    //    ⇒ 两边 path 对不上，行数就丢了。拆成「删旧的 + 加新的」两条反而更直白。
    let mut name_args: Vec<&str> = vec!["diff", "--name-status", "--no-renames", tree];
    let mut num_args: Vec<&str> = vec!["diff", "--numstat", "--no-renames", tree];
    if let Some(e) = end {
        name_args.push(e);
        num_args.push(e);
    }
    let names = git_retry(workdir, &name_args).map_err(|e| format!("算不出改了哪些文件：{e}"))?;
    let nums = git_retry(workdir, &num_args).map_err(|e| format!("算不出改了多少行：{e}"))?;

    let mut by_path: HashMap<String, FileStat> = HashMap::new();
    for line in names.lines() {
        let mut it = line.split('\t');
        let st = it.next().unwrap_or("").trim();
        let path = it.next().unwrap_or("").trim();
        if path.is_empty() {
            continue;
        }
        by_path.insert(
            path.to_string(),
            FileStat {
                path: path.to_string(),
                status: st.chars().next().unwrap_or('M'),
                add: 0,
                del: 0,
                binary: false,
            },
        );
    }
    for line in nums.lines() {
        let mut it = line.split('\t');
        let a = it.next().unwrap_or("").trim();
        let d = it.next().unwrap_or("").trim();
        let path = it.next().unwrap_or("").trim();
        if let Some(f) = by_path.get_mut(path) {
            // 二进制文件 numstat 给的是 `-\t-`，`parse` 会失败 ⇒ 走 `unwrap_or(0)`，同时标上。
            f.binary = a == "-" || d == "-";
            f.add = a.parse().unwrap_or(0);
            f.del = d.parse().unwrap_or(0);
        }
    }
    let mut out: Vec<FileStat> = by_path.into_values().collect();
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// 撤回**会撤回什么** —— 文件清单 + 整段 unified diff（给确认框看的那一份）。
///
/// 用户 2026-10-23：「先要给用户提示，哪些修改会撤回，给用户 diff 看，类似 git」。
/// 基准跟 [`restore`] 完全一致（`RunRecord.snapshot` = 那一轮**开始前**的 tree），
/// 所以**这份 diff 就是撤回会抹掉的全部内容** —— 不是另算一份，不会出现
/// 「清单上有、diff 里没有」。
///
/// 状态字母（`--no-renames` ⇒ 改名会拆成 `D` + `A` 两条）：
/// - `A` 新增 ⇒ 撤回时**删掉**；
/// - `M` / `T` 改过 ⇒ 撤回时**还原**；
/// - `D` 删了 ⇒ 撤回时**重建**。
#[derive(Debug, Clone, serde::Serialize)]
pub struct ChangePreview {
    pub files: Vec<FileStat>,
    /// unified diff 原文（`git diff <tree>`）。可能被截断（见 [`diff_locked`]）。
    pub diff: String,
}

pub fn preview_changes(workdir: &Path, tree: &str) -> Result<ChangePreview, String> {
    require_repo(workdir)?;
    // ⚠️ `Arc` 必须先绑到变量（同 `snap`）：临时值在语句结束就释放，`MutexGuard` 还借着它 ⇒ E0716。
    let arc = gate(workdir);
    let _held = arc.lock().unwrap_or_else(|e| e.into_inner());
    // ⚠️ 只同步一次：`stat_locked` / `diff_locked` 都假定 index 已经是最新工作区。
    sync_index(workdir).map_err(|e| format!("同步工作区失败：{e}"))?;
    Ok(ChangePreview {
        files: stat_locked(workdir, tree, None)?,
        diff: diff_locked(workdir, tree, None)?,
    })
}

/// 两棵快照树之间的「清单 + diff」——「本轮改动」/「审阅」的精确口径
/// （`RunRecord.snapshot` → `RunRecord.snapshot_end`）。
///
/// 跟 [`preview_changes`] 的差别只在右边界：那个比的是「树 vs 当前工作区」（撤回
/// 要的语义 —— 退到这一轮开始前，轮后改动一起退）；这个比的是**两棵树之间**，
/// 所以「审阅」看到的正好是这一轮引起的变更，之后别的轮 / 用户自己改了什么
/// 都不影响它（2026-10-24 用户报的「每轮卡片一模一样」的修复面）。
///
/// ⚠️ 两棵都是 git 对象 ⇒ **不需要** `sync_index`（省一次全量 `add -A`）。
pub fn preview_between(workdir: &Path, start: &str, end: &str) -> Result<ChangePreview, String> {
    require_repo(workdir)?;
    let arc = gate(workdir);
    let _held = arc.lock().unwrap_or_else(|e| e.into_inner());
    Ok(ChangePreview {
        files: stat_locked(workdir, start, Some(end))?,
        diff: diff_locked(workdir, start, Some(end))?,
    })
}

/// 相对**最早的**快照，工作区现在改了什么 —— 整个会话从「第一次跑 agent」起的所有变更。
///
/// 用户 2026-10-18：「右侧的代码变更是整个目录仓库的所有变更」。`patch` 的基准是
/// 「这一轮」的快照（看单轮改动）；这个的基准是**第一个 commit**（看整条会话累计的）。
/// 一条会话多轮执行，每轮开始前各打一个快照 ⇒ 最后一个快照已经吃掉了前几轮的改动，
/// 只有「最早那棵」才是「会话开始之前」。
pub fn patch_since_beginning(workdir: &Path) -> Result<String, String> {
    require_repo(workdir)?;
    let arc = gate(workdir);
    let _held = arc.lock().unwrap_or_else(|e| e.into_inner());
    let base = base_commit(workdir)?;
    sync_index(workdir).map_err(|e| format!("同步工作区失败：{e}"))?;
    let out = git_retry(workdir, &["diff", "--no-color", "--no-ext-diff", &base])
        .map_err(|e| format!("算不出改动：{e}"))?;
    const MAX: usize = 400 * 1024;
    if out.len() > MAX {
        let mut cut = MAX;
        while cut > 0 && !out.is_char_boundary(cut) {
            cut -= 1;
        }
        return Ok(format!(
            "{}\n\n…（改动太大，只显示前 {} KB）",
            &out[..cut],
            MAX / 1024
        ));
    }
    Ok(out)
}

/// 最早那棵快照（根 commit）—— 「整个会话的变更」（面板上的「AI 变更」）都以它为基准。
///
/// ⚠️ **不加锁**（调用方自己 `gate`）：`patch_since_beginning` 是先锁再算的，
///    这里再锁一次同一个 `Arc<Mutex>` 会死锁。
pub fn base_commit(workdir: &Path) -> Result<String, String> {
    require_repo(workdir)?;
    // `rev-list --max-parents=0 HEAD` = 根 commit（没有父提交的那一个，就是第一条快照）。
    let out = git_retry(workdir, &["rev-list", "--max-parents=0", "HEAD"])
        .map_err(|e| format!("找不到最早的快照：{e}"))?;
    let base = out.lines().next().unwrap_or("").trim().to_string();
    if base.is_empty() {
        return Err("还没有任何快照".to_string());
    }
    Ok(base)
}

fn require_repo(workdir: &Path) -> Result<(), String> {
    if repo_git(workdir).is_dir() {
        Ok(())
    } else {
        Err("这个工作目录还没有快照（当时可能没装 git）".to_string())
    }
}

/// 调用方**必须已经持有 `gate`**。
fn preview_locked(workdir: &Path, tree: &str) -> Result<Preview, String> {
    // ⚠️ 必须先把当前工作区同步进 index：`read-tree -u` 只会删「index 里有、tree 里没有」
    //    的文件，而快照之后**新建**的文件压根没进过 index —— 不同步的话它会被留下来，
    //    撤回就撤不干净（2026-10-17 测试抓到）。`preview` 也要同步，否则清单里漏掉新增文件。
    sync_index(workdir).map_err(|e| format!("同步工作区失败：{e}"))?;
    let out = git_retry(workdir, &["diff", "--name-status", tree])
        .map_err(|e| format!("算不出要动哪些文件：{e}"))?;
    Ok(parse_name_status(&out))
}

/// 解析 `git diff --name-status` 的输出。
///
/// 状态字母的含义（方向是 **tree → 工作区**）：
/// - `A` 工作区新增 ⇒ 撤回时**删掉**；
/// - `M` / `T` 改过（内容 / 类型）⇒ 撤回时**还原**；
/// - `D` 工作区删了、tree 里还有 ⇒ 撤回时**重建**；
/// - `R100 old\tnew` 改名 ⇒ 撤回时 old 重建 + new 删掉。
fn parse_name_status(out: &str) -> Preview {
    let mut p = Preview::default();
    for line in out.lines() {
        let mut it = line.split('\t');
        let st = it.next().unwrap_or("").trim();
        let first = it.next().unwrap_or("").trim();
        if first.is_empty() {
            continue;
        }
        match st.chars().next() {
            Some('A') => p.remove.push(first.to_string()),
            // 改名：两个路径都跟着变
            Some('R') | Some('C') => {
                let second = it.next().unwrap_or("").trim();
                p.restore.push(first.to_string());
                if !second.is_empty() {
                    p.remove.push(second.to_string());
                }
            }
            _ => p.restore.push(first.to_string()),
        }
    }
    p.restore.sort();
    p.remove.sort();
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let p =
                std::env::temp_dir().join(format!("projecty-snap-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).expect("建临时目录");
            Self(p)
        }
        fn path(&self) -> &Path {
            &self.0
        }
        fn write(&self, rel: &str, body: &str) {
            let p = self.0.join(rel);
            if let Some(d) = p.parent() {
                std::fs::create_dir_all(d).unwrap();
            }
            std::fs::write(p, body).unwrap();
        }
        fn read(&self, rel: &str) -> String {
            std::fs::read_to_string(self.0.join(rel)).unwrap_or_default()
        }
        fn exists(&self, rel: &str) -> bool {
            self.0.join(rel).exists()
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// 改了文件、又新建了一个文件，退回快照：改动复原 + 新文件消失。
    #[test]
    fn restore_puts_files_back_and_drops_new_ones() {
        let t = TempDir::new("basic");
        t.write("a.txt", "v1\n");
        let tree = snap(t.path(), "t1").expect("该打得出快照");
        // 改 + 新建
        t.write("a.txt", "v2\n");
        t.write("new.txt", "brand new\n");
        assert_eq!(t.read("a.txt"), "v2\n");
        restore(t.path(), &tree).expect("该能恢复");
        assert_eq!(t.read("a.txt"), "v1\n", "改动要复原");
        assert!(!t.exists("new.txt"), "快照之后新建的文件要删掉");
    }

    /// 改动清单（对话流末尾「本轮改动」）：改 / 增 / 删 三种都认得出，行数也对。
    ///
    /// 这是 `stat` 唯一的回归网 —— 它靠 `--name-status` 和 `--numstat` 两份输出按路径拼，
    /// 少一边（比如改名时 path 对不上）就会静默丢行数。
    #[test]
    fn stat_lists_added_modified_deleted_with_line_counts() {
        let t = TempDir::new("stat");
        t.write("keep.txt", "a\nb\nc\n");
        t.write("gone.txt", "x\n");
        let tree = snap(t.path(), "s1").expect("该打得出快照");
        // 改 keep.txt（一行换一行）、删 gone.txt、新建 new.txt
        t.write("keep.txt", "a\nB\nc\n");
        std::fs::remove_file(t.path().join("gone.txt")).unwrap();
        t.write("new.txt", "n1\nn2\n");

        let got = stat(t.path(), &tree, None).expect("该算得出来");
        assert_eq!(got.len(), 3, "三条：改 / 删 / 增");
        let by: HashMap<&str, &FileStat> = got.iter().map(|f| (f.path.as_str(), f)).collect();

        let keep = by.get("keep.txt").expect("keep.txt 要在");
        assert_eq!(keep.status, 'M');
        assert_eq!((keep.add, keep.del), (1, 1), "换一行 = 加一删一");

        let gone = by.get("gone.txt").expect("gone.txt 要在");
        assert_eq!(gone.status, 'D');
        assert_eq!((gone.add, gone.del), (0, 1), "删文件 = 删掉它所有行");

        let new = by.get("new.txt").expect("new.txt 要在");
        assert_eq!(new.status, 'A');
        assert_eq!((new.add, new.del), (2, 0), "新文件 = 全是新增行");
    }

    /// 「本轮改动」的右边界：两棵树之间 diff 只算**这一轮**的净变化。
    ///
    /// 老口径（开始 → 当前工作区）会把这一轮之后的改动也算进来，且每次打开还重算
    /// ⇒ 2026-10-24 用户报的「每轮卡片一模一样」。
    #[test]
    fn stat_between_two_trees_counts_only_that_turn() {
        let t = TempDir::new("between");
        t.write("a.txt", "one\n");
        let start = snap(t.path(), "t1").expect("该打得出快照");
        // 这一轮：改 a.txt + 新建 b.txt
        t.write("a.txt", "one\ntwo\n");
        t.write("b.txt", "new\n");
        let end = snap(t.path(), "t2").expect("该打得出快照");
        // 这一轮**之后**又有人动了工作区（下一轮 / 用户自己）—— 不许算进来
        t.write("a.txt", "one\ntwo\nthree\n");
        t.write("c.txt", "later\n");

        let got = stat(t.path(), &start, Some(&end)).expect("该算得出来");
        let by: HashMap<&str, &FileStat> = got.iter().map(|f| (f.path.as_str(), f)).collect();
        assert_eq!(got.len(), 2, "只有这一轮的两个文件：{got:?}");
        assert_eq!(by["a.txt"].add, 1, "a.txt 这一轮只加了一行");
        assert_eq!(by["b.txt"].add, 1, "b.txt 是这一轮新建的");
        assert!(!by.contains_key("c.txt"), "轮后新建的 c.txt 不算这一轮的");
    }

    /// 能退到**任意一轮**（不是只退一步）：两个快照各自可回。
    #[test]
    fn can_rewind_to_any_snapshot() {
        let t = TempDir::new("multi");
        t.write("a.txt", "one\n");
        let s1 = snap(t.path(), "s1").unwrap();
        t.write("a.txt", "two\n");
        let s2 = snap(t.path(), "s2").unwrap();
        t.write("a.txt", "three\n");
        restore(t.path(), &s2).unwrap();
        assert_eq!(t.read("a.txt"), "two\n", "退到第二个快照");
        restore(t.path(), &s1).unwrap();
        assert_eq!(t.read("a.txt"), "one\n", "再退到第一个");
    }

    /// 依赖目录不进快照（否则大仓库每次 add 都是灾难）。
    #[test]
    fn heavy_dirs_are_excluded() {
        let t = TempDir::new("excl");
        t.write("src/a.rs", "fn a() {}\n");
        t.write("node_modules/pkg/index.js", "x\n");
        t.write("target/debug/junk", "x\n");
        let tree = snap(t.path(), "t").unwrap();
        let out = git(t.path(), &["ls-tree", "-r", "--name-only", tree.as_str()]).unwrap();
        assert!(out.contains("src/a.rs"), "{out}");
        assert!(!out.contains("node_modules"), "依赖不该进快照：{out}");
        assert!(!out.contains("target"), "构建产物不该进快照：{out}");
    }

    /// 用户的 `.gitignore` 不该影响快照 —— `.env` 删了要能撤回。
    #[test]
    fn gitignored_files_are_snapshotted() {
        let t = TempDir::new("gitignore");
        t.write(".gitignore", ".env\n*.log\n");
        t.write(".env", "SECRET=1\n");
        t.write("app.log", "log\n");
        t.write("a.txt", "a\n");
        let tree = snap(t.path(), "t0").unwrap();
        std::fs::remove_file(t.path().join(".env")).unwrap();
        std::fs::remove_file(t.path().join("app.log")).unwrap();
        restore(t.path(), &tree).unwrap();
        assert_eq!(
            std::fs::read_to_string(t.path().join(".env")).unwrap(),
            "SECRET=1\n",
            "被 ignore 的 .env 应该能撤回"
        );
        assert!(
            t.path().join("app.log").is_file(),
            "被 ignore 的 app.log 也该回来"
        );
    }

    /// 超过 MAX_FILE 的不进快照，免得每轮 hash 一个几百 MB 的文件。
    #[test]
    fn oversize_files_stay_out_of_the_snapshot() {
        let t = TempDir::new("oversize");
        t.write(".gitignore", "*.db\n");
        std::fs::write(
            t.path().join("local.db"),
            vec![b'x'; (MAX_FILE + 1024) as usize],
        )
        .unwrap();
        t.write("a.txt", "a\n");
        let tree = snap(t.path(), "t0").unwrap();
        let out = git(t.path(), &["ls-tree", "-r", "--name-only", &tree]).unwrap();
        assert!(out.contains("a.txt"), "{out}");
        assert!(!out.contains("local.db"), "超大文件不该进快照：{out}");
        // 也不该被后续的撤回删掉（它不在 index 里）
        restore(t.path(), &tree).unwrap();
        assert!(
            t.path().join("local.db").is_file(),
            "超大文件不该被撤回删掉"
        );
    }

    /// 超大文件清单很长时（工作区里几千个大文件），快照仍要成功。
    ///
    /// 2026-11-22 用户报「同步工作区失败：调不动 git：Argument list too long (os error 7)」：
    /// 之前每个超大文件一条 pathspec 直接塞命令行，清单总长一旦超过 ARG_MAX（本机 1MB）
    /// ⇒ `execve` E2BIG，快照整个失败。修法是把清单写进文件走 `--pathspec-from-file`。
    /// 这里造 1.6 万条长路径（清单 1.6MB、远超命令行上限，但不必真建那些文件）钉住修复。
    #[test]
    fn many_oversize_paths_do_not_exceed_git_arg_limit() {
        let t = TempDir::new("manyoversize");
        t.write("a.txt", "a\n");
        let mut big = String::new();
        // 长一点的路径 + 1.6 万条 ⇒ 清单超 2MB（本机 ARG_MAX 1MB），模拟素材/日志巨多的仓库。
        for i in 0..16000 {
            big.push_str(&format!(
                "assets/project/material_with_a_very_long_name_{i:05}/season_01/episode_{i:05}/scene_{i:05}_final_render.mp4\n"
            ));
        }
        std::fs::create_dir_all(t.path().join(SNAP_DIR)).unwrap();
        std::fs::write(t.path().join(oversize_path(t.path())), &big).unwrap();
        // 清单字节数要真的超过 ARG_MAX（本机 getconf ARG_MAX = 1MB），否则测不到 E2BIG。
        assert!(big.len() > 1024 * 1024, "清单得够长才测得到：{}", big.len());
        let tree = snap(t.path(), "many").expect("超大清单也不该让快照失败");
        let out = git(t.path(), &["ls-tree", "-r", "--name-only", &tree]).unwrap();
        assert!(out.contains("a.txt"), "正常文件还要在：{out}");
        assert!(!out.contains(".pathspec"), "临时清单文件不能进快照：{out}");
    }

    /// 同一个目录并发打快照不能互相踩 `index.lock`。
    ///
    /// 2026-10-17 实测：不加串行闸时 4 个并发里 3 个 fatal 失败，`snap()` 静默返回
    /// `None` ⇒ 那几轮没有撤回入口。这条测试就是钉住那个修复。
    #[test]
    fn concurrent_snapshots_do_not_collide() {
        let t = TempDir::new("conc");
        for i in 0..200 {
            t.write(&format!("f{i}.txt"), "x\n");
        }
        let dir = t.path().to_path_buf();
        let handles: Vec<_> = (0..4)
            .map(|i| {
                let d = dir.clone();
                std::thread::spawn(move || snap(&d, &format!("c{i}")))
            })
            .collect();
        for (i, h) in handles.into_iter().enumerate() {
            let got = h.join().expect("线程不该 panic");
            assert!(
                got.is_some(),
                "第 {i} 个并发快照失败了（index.lock 又踩上了）"
            );
        }
    }

    /// 撤回前的清单要分清「会被还原」和「会被删除」，而且 diff 就是会抹掉的内容。
    ///
    /// 用户 2026-10-17：「撤回的时候请告知哪些文件会被撤回」；
    /// 2026-10-23：「给用户 diff 看，类似 git」—— 这条测试钉住那份清单和 diff 的口径。
    #[test]
    fn preview_changes_lists_files_and_diff() {
        let t = TempDir::new("prev");
        t.write("keep.txt", "same\n");
        t.write("edited.txt", "v1\n");
        t.write("doomed.txt", "will be removed\n");
        let tree = snap(t.path(), "p1").unwrap();

        t.write("edited.txt", "v2\n"); // 改
        std::fs::remove_file(t.path().join("doomed.txt")).unwrap(); // 删
        t.write("brand-new.txt", "fresh\n"); // 新增

        let p = preview_changes(t.path(), &tree).unwrap();
        assert_eq!(p.files.len(), 3, "三条：改 / 删 / 增");
        let by: HashMap<&str, &FileStat> = p.files.iter().map(|f| (f.path.as_str(), f)).collect();

        assert_eq!(by["edited.txt"].status, 'M', "改过 ⇒ 还原");
        assert_eq!(by["doomed.txt"].status, 'D', "工作区删了 ⇒ 重建");
        assert_eq!(by["brand-new.txt"].status, 'A', "工作区新增 ⇒ 删掉");
        assert!(!by.contains_key("keep.txt"), "没动的不该进清单");

        // diff 就是「撤回会抹掉的内容」：新增的行、被删的行都得在里面
        assert!(p.diff.contains("+v2"), "改动要出现在 diff 里：{}", p.diff);
        assert!(
            p.diff.contains("+fresh"),
            "新增文件要出现在 diff 里：{}",
            p.diff
        );
        assert!(
            p.diff.contains("-will be removed"),
            "删除要出现在 diff 里：{}",
            p.diff
        );

        // 预览不能真的动盘
        assert_eq!(t.read("edited.txt"), "v2\n", "preview 不许改文件");
        assert!(t.exists("brand-new.txt"), "preview 不许删文件");
    }

    /// `--name-status` 的解析：A/M/D/R 各自落到哪一边。
    #[test]
    fn parse_name_status_routes_each_letter() {
        let p = parse_name_status("M\tedit.rs\nA\tnew.rs\nD\tgone.rs\nR100\told.rs\trenamed.rs\n");
        assert_eq!(p.restore, vec!["edit.rs", "gone.rs", "old.rs"]);
        assert_eq!(p.remove, vec!["new.rs", "renamed.rs"]);
    }

    /// 没建过快照的目录：restore 要明确报错，不能假装成功。
    #[test]
    fn restore_without_repo_says_so() {
        let t = TempDir::new("norepo");
        let e = restore(t.path(), "deadbeef").unwrap_err();
        assert!(e.contains("还没有快照"), "{e}");
    }

    /// 在测试目录里起一份**用户的**仓库（外层那份），用来验 `.git/info/exclude`。
    fn init_outer_repo(t: &TempDir) {
        let out = crate::spawn::cmd("git")
            .arg("-C")
            .arg(t.path())
            .args(["init", "-q"])
            .output()
            .expect("调不动 git");
        assert!(
            out.status.success(),
            "git init 失败：{:?}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn outer_status(t: &TempDir) -> String {
        let out = crate::spawn::cmd("git")
            .arg("-C")
            .arg(t.path())
            .args(["status", "--short"])
            .output()
            .expect("调不动 git");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// 外层是 git 仓库、而它没 ignore `.projecty/` ⇒ 打一次快照就要替本机补上排除，
    /// 之后 `git status` 里不再挂着我们的目录（2026-11-05 实测 deerclaw 第 26 行是它）。
    #[test]
    fn snapshot_hides_our_dir_from_the_users_repo() {
        let t = TempDir::new("outer-exclude");
        init_outer_repo(&t);
        t.write("a.txt", "v1\n");
        // 负对照：先把我们的目录摆出来 —— 这一版 git 的 `??` 里要看不见它，
        // 这个测试就什么也没证明（前提得当场钉住，不能只信那句报告）。
        t.write(".projecty/snapshots/keep", "x");
        assert!(
            outer_status(&t).contains(".projecty"),
            "前提不成立：没补排除之前 `git status` 就该报我们：{}",
            outer_status(&t)
        );
        snap(t.path(), "t-outer").expect("该打得出快照");
        let exclude = t.read(".git/info/exclude");
        assert_eq!(
            exclude.matches(OUTER_ENTRY).count(),
            1,
            "本机排除表里恰好一条，写两遍就是脏：{exclude}"
        );
        assert!(
            !outer_status(&t).contains(".projecty"),
            "补完排除后 `git status` 不该再报我们：{}",
            outer_status(&t)
        );
        assert!(
            !t.exists(".gitignore"),
            "不许为了让它安静就新建用户的 .gitignore"
        );
    }

    /// 用户自己的 `.gitignore` 已经盖住了 ⇒ 一个字都不写：那条规则是他的，判据也是他的。
    #[test]
    fn leaves_the_repo_alone_when_he_already_ignored_it() {
        let t = TempDir::new("outer-ignored");
        init_outer_repo(&t);
        t.write(".gitignore", ".projecty/\n");
        t.write("a.txt", "v1\n");
        snap(t.path(), "t-ignored").expect("该打得出快照");
        assert!(
            !t.read(".git/info/exclude").contains(OUTER_ENTRY),
            "已经 ignore 了还写一份 = 往他仓库里塞冗余行"
        );
        assert_eq!(
            t.read(".gitignore"),
            ".projecty/\n",
            "他的 .gitignore 不许动"
        );
    }

    /// 外层不是 git 仓库：没有 `git status` 可污染，也不该凭空造一个 `.git`。
    #[test]
    fn nothing_happens_outside_a_git_repo() {
        let t = TempDir::new("outer-none");
        t.write("a.txt", "v1\n");
        snap(t.path(), "t-none").expect("不是仓库也要能快照");
        assert!(
            !t.exists(".git"),
            "我们只建自己那份私有的，不碰他的目录结构"
        );
    }
}
