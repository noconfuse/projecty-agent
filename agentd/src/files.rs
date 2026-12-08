//! 工作目录的**浏览与预览** —— 界面右侧栏「工作空间」那一栏的数据源。
//!
//! 只有两件事：
//!   - [`list`]    列**一层**目录（树按需展开，不递归 —— 大仓库一次性铺开会卡死）
//!   - [`preview`] 把一个文件转成「能在窗口里显示的东西」
//!
//! ⚠️ **路径判据只有一条**（[`resolve`]）：界面能读什么、内置助手的 `read_file` 能读什么，
//!    永远是同一个集合 —— 两边都锚在同一个工作目录里，越界一律拒。`assistant::local`
//!    的 `safe_join` 就是转调这里，不是各写一份。
//!
//! ⚠️ **docx / xlsx 浏览器自己打不开**，这里在服务端转成 HTML 再给界面。转出来的 HTML
//!    只由本文件生成、所有文本一律 [`esc`] 转义 —— **不透传任何原始标记**（markdown 渲染
//!    也把 `Event::Html` 丢掉），所以界面可以安全地直接 innerHTML。

use std::io::{BufRead, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use serde::Serialize;

/// 列目录一次最多给多少条（超了界面提示「还有更多」）。
const LIST_MAX: usize = 2000;
/// 搜索一次最多回多少条（超了界面提示「还有更多」）。
const FIND_MAX: usize = 200;
/// 搜索最多往下走几层（防止超深目录把 IO 拖死）。
const FIND_MAX_DEPTH: usize = 12;
/// 界面文件树里**不展示**的目录：`.projecty/` 是 agentd 自己的状态（快照 / 附件 / 技能），
/// 不是用户的工作内容 —— 列出来用户会当成源码去改（2026-10-18 用户问「这个要展示吗」）。
///
/// ⚠️ 只是**不列出来**，不封读写：快照（撤回的底）、附件落盘、技能目录都靠它，
///    在这里封权限会把整条链弄断。
const HIDE_DIRS: &[&str] = &[".projecty"];

/// 搜索永远不进的目录 —— 这些是「几万个文件、跟源码无关」的坑。
const FIND_SKIP_DIRS: &[&str] = &[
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
    ".projecty",
    ".idea",
    ".vscode",
];
/// 文本预览最多给多少字节。
const TEXT_MAX: usize = 512 * 1024;
/// docx 最大读多大（再大就不是「看一眼」了，读进来只会把内存吃掉）。
const DOCX_MAX: u64 = 32 * 1024 * 1024;
/// 表格预览最多渲染多少行。
const SHEET_ROWS_MAX: usize = 2000;
/// 表格预览最多渲染多少列。
const SHEET_COLS_MAX: usize = 64;

/// CSV / TSV 预览上限（原文件大小）。再大就别在右栏解析了。
const TABLE_MAX: u64 = 16 * 1024 * 1024;

/// 上传的文件落在工作目录里的哪个子目录。
///
/// ⚠️ 放在 `.projecty/` 下面（跟 `~/.projecty` 一个品牌口径），**不散在项目根**：
///    内置助手的工具根就是工作目录，用相对路径 `.projecty/uploads/xxx` 能直接读到。
pub const UPLOAD_DIR: &str = ".projecty/uploads";

// ───────────────────────── 路径 ─────────────────────────

/// 把界面/模型给的相对路径锚进工作目录。**越界一律拒**（绝对路径 / `..` 爬出去）。
///
/// 这是全仓唯一一条「相对路径 → 真实路径」的判据（见模块头）。
pub fn resolve(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let rel = rel.trim();
    if rel.is_empty() {
        return Ok(root.to_path_buf());
    }
    let p = Path::new(rel);
    if p.is_absolute() {
        return Err(format!("只接受工作目录里的相对路径，不要给绝对路径：{rel}"));
    }
    let mut out = root.to_path_buf();
    for c in p.components() {
        match c {
            Component::Normal(s) => out.push(s),
            Component::CurDir => {}
            _ => return Err(format!("路径不能跑出工作目录（不许 `..`）：{rel}")),
        }
    }
    Ok(out)
}

/// 一个路径落在工作目录的里面还是外面。
///
/// 用户 2026-10-17：「完全访问也不要放开工作目录边界，访问工作目录外需要授权」
/// —— 所以越界不再是「直接拒」，而是「标出来，让调用方去问人」。
pub enum Located {
    /// 工作目录里（正常情况，直接放行）。
    #[allow(dead_code)] // 生产代码只判「里 / 外」，路径本身是给调用方和测试用的
    Inside(PathBuf),
    /// 工作目录外 —— **必须授权**才能碰，`full_access` 也不例外。
    Outside(PathBuf),
}

/// 工具侧专用：越界不直接拒，标出来交给调用方决定要不要问人。
///
/// ⚠️ **`resolve` 的契约不变**（界面文件树 / 编辑器仍然越界即拒）—— 只有内置助手
///    的文件工具走这里，因为只有它有人可以问。
/// ⚠️ 判断一律在 `normalize` 之后做：软链和 `..` 都化掉再比，
///    否则 `a/../..` 能骗过 `starts_with`，工作目录里指出去的软链也能。
pub fn locate(root: &Path, rel: &str) -> Result<Located, String> {
    let rel = rel.trim();
    if rel.is_empty() {
        return Ok(Located::Inside(root.to_path_buf()));
    }
    let root_c = normalize(root);
    // 先按正常路径试：没越界就是 Inside（`..` / 绝对路径会在这里被拒）
    if let Ok(p) = resolve(root, rel) {
        let real = normalize(&p);
        // 软链指到外面 ⇒ 跟直接给绝对路径一样，要问人
        if real.starts_with(&root_c) {
            return Ok(Located::Inside(p));
        }
        return Ok(Located::Outside(real));
    }
    // 越界：绝对路径原样用；相对路径从工作目录展开（`..` 往上退一层）
    let given = Path::new(rel);
    let out = if given.is_absolute() {
        given.to_path_buf()
    } else {
        let mut p = root.to_path_buf();
        for c in given.components() {
            match c {
                Component::Normal(s) => p.push(s),
                Component::ParentDir => {
                    p.pop();
                }
                _ => {}
            }
        }
        p
    };
    // 规范化：软链 / `..` 都化掉再判边界。
    let out = normalize(&out);
    if out.starts_with(&root_c) {
        return Ok(Located::Inside(out));
    }
    Ok(Located::Outside(out))
}

/// 把路径化到「能比」的形态：能 `canonicalize` 就 `canonicalize`（软链 + `..` 一起化掉）；
/// 化不了（路径还不存在）就找**最近一个存在的祖先** `canonicalize`，剩下的组件按字面叠上去。
///
/// ⚠️ 不能「化不了就用原样」：macOS 上 `temp_dir()` 给的是 `/var/...`，而 `canonicalize`
///    出来是 `/private/var/...`。一边化一边不化，前缀永远比不相等 —— 2026-10-17 就是
///    这样把 `a/../b.txt`（`a` 不存在）判成了越界。
pub(crate) fn normalize(p: &Path) -> PathBuf {
    if let Ok(c) = p.canonicalize() {
        return c;
    }
    let comps: Vec<Component> = p.components().collect();
    let mut head: Option<(usize, PathBuf)> = None;
    for i in (0..comps.len()).rev() {
        let prefix: PathBuf = comps[..i].iter().collect();
        if let Ok(c) = prefix.canonicalize() {
            head = Some((i, c));
            break;
        }
    }
    let (at, mut out) = match head {
        Some(v) => v,
        None => return p.to_path_buf(),
    };
    for c in &comps[at..] {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(s) => out.push(s),
            _ => {}
        }
    }
    out
}

/// 相对工作目录的路径 —— **永远正斜杠**（给界面和模型看的形态，Windows 上也一致）。
pub fn rel_of(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

// ───────────────────────── 列目录 ─────────────────────────

/// 一层目录里的一个条目。
#[derive(Serialize)]
pub struct Entry {
    pub name: String,
    /// 相对工作目录的路径（正斜杠）。
    pub path: String,
    pub dir: bool,
    pub size: u64,
    /// 修改时间（Unix 秒）。拿不到就是 `None`。
    pub mtime: Option<i64>,
}

/// 列一层目录：目录在前，然后按名字（大小写不敏感）。超过 [`LIST_MAX`] 截断。
///
/// 返回 `(条目, 是否被截断)`。
pub fn list(root: &Path, rel: &str) -> Result<(Vec<Entry>, bool), String> {
    let dir = resolve(root, rel)?;
    let rd = std::fs::read_dir(&dir)
        .map_err(|e| format!("读不了这个目录（{}）：{e}", rel_of(root, &dir)))?;

    let mut out: Vec<Entry> = Vec::new();
    let mut truncated = false;
    for ent in rd {
        // 单条坏条目（断链软链 / 权限）跳过，别毁掉整个列表。
        let Ok(ent) = ent else { continue };
        let Ok(meta) = ent.metadata() else { continue };
        if out.len() >= LIST_MAX {
            truncated = true;
            break;
        }
        let name = ent.file_name().to_string_lossy().to_string();
        // agentd 自己的状态目录（`.projecty/`）不摆到用户面前，见 [`HIDE_DIRS`]。
        if HIDE_DIRS.contains(&name.as_str()) {
            continue;
        }
        out.push(Entry {
            name,
            path: rel_of(root, &ent.path()),
            dir: meta.is_dir(),
            size: if meta.is_dir() { 0 } else { meta.len() },
            mtime: meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64),
        });
    }
    out.sort_by(|a, b| {
        b.dir
            .cmp(&a.dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok((out, truncated))
}

/// 按**文件名**递归搜（大小写不敏感），只回文件、不回目录。
///
/// 返回 `(命中, 是否被截断)`；`q` 为空 ⇒ 空结果（调用方不该发这种请求）。
/// ⚠️ 跳过 [`FIND_SKIP_DIRS`] 和超过 [`FIND_MAX_DEPTH`] 的层级 —— 大仓库里把
///    `node_modules` 走一遍要几十秒，搜索框不能这么卡。
pub fn find(root: &Path, q: &str) -> Result<(Vec<Entry>, bool), String> {
    let needle = q.trim().to_lowercase();
    if needle.is_empty() {
        return Ok((Vec::new(), false));
    }
    let mut out: Vec<Entry> = Vec::new();
    let mut truncated = false;
    // 显式栈（不用递归：目录深度不可控，递归有爆栈风险）。
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for ent in rd {
            // 单条坏条目（断链软链 / 权限）跳过，别毁掉整次搜索。
            let Ok(ent) = ent else { continue };
            let Ok(meta) = ent.metadata() else { continue };
            let name = ent.file_name().to_string_lossy().to_string();
            if meta.is_dir() {
                if FIND_SKIP_DIRS.contains(&name.as_str()) || depth + 1 > FIND_MAX_DEPTH {
                    continue;
                }
                stack.push((ent.path(), depth + 1));
                continue;
            }
            if !name.to_lowercase().contains(&needle) {
                continue;
            }
            if out.len() >= FIND_MAX {
                truncated = true;
                break;
            }
            out.push(Entry {
                name,
                path: rel_of(root, &ent.path()),
                dir: false,
                size: meta.len(),
                mtime: meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs() as i64),
            });
        }
        if truncated {
            break;
        }
    }
    // 名字短的排前面（更像用户要找的那个），再按路径字母序。
    out.sort_by(|a, b| {
        a.name
            .len()
            .cmp(&b.name.len())
            .then_with(|| a.path.to_lowercase().cmp(&b.path.to_lowercase()))
    });
    Ok((out, truncated))
}

// ───────────────────────── 搜索：文件名 + 内容 ─────────────────────────
//
// 右侧「工作区」侧栏的搜索框。**现扫，不建索引**：工作目录随时被 agent 改动，
// 索引一分钟就过期；带上限的流式扫描在万级文件量级是几十到一两百毫秒。
//
// 口径：
//   · 文件名命中 → 一定列出来（二进制文件也一样，搜 `logo` 得能找到 `logo.png`）；
//   · 内容命中 → 逐行流式搜，二进制（前 8KB 有 NUL）跳过；
//   · 跳过 `FIND_SKIP_DIRS` 和超过 `FIND_MAX_DEPTH` 的目录，跟文件名搜索同一套。

/// 一次搜索最多回多少个文件。
const SEARCH_MAX_FILES: usize = 60;
/// 一次搜索最多回多少行命中（到顶就停，前端提示「没列全」）。
const SEARCH_MAX_LINES: usize = 200;
/// 单个文件最多保留多少行（多出来的只报数量，避免一个大文件吃掉全部名额）。
const SEARCH_MAX_PER_FILE: usize = 20;
/// 一条命中片段最多显示多少字（超了围绕命中处截窗口）。
const SEARCH_LINE_MAX: usize = 300;
/// 单个文件**最多读多少字节**用来搜内容。
///
/// ⚠️ 没有这个闸，`search()` 会为了找 200 条命中把每个没命中的文本文件读到 EOF ——
///    仓库里一个 50 MB 的日志 / CSV / 生成物就能把一次按键拖成秒级 IO。
///    文件名命中不受影响（那一步只读前 8KB 判二进制）。
const SEARCH_MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
/// 一次搜索**总共**最多读多少字节（跨文件累计）。到顶就停，结果标 `truncated`。
///
/// 单个文件的上限防「一个大文件」，这个防「一万个中等文件」—— 两者都要有。
const SEARCH_MAX_TOTAL_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct HitLine {
    /// 行号（从 1 开始）。
    pub line: usize,
    /// 命中那一行的内容（长行围绕命中处截取，两端用 `…` 标）。
    pub text: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct FileHits {
    /// 相对工作目录的路径（正斜杠）。
    pub path: String,
    pub name: String,
    /// 所在目录（相对工作目录；根目录是空串）。
    pub dir: String,
    /// 文件名本身命中了。
    pub name_match: bool,
    /// 命中的行（最多 [`SEARCH_MAX_PER_FILE`] 条）。
    pub matches: Vec<HitLine>,
    /// 这个文件还有多少条命中没列出来。
    pub more: usize,
}

/// 最近一次搜索的**成本快照** —— 只给诊断面板看，不参与搜索本身。
///
/// 为什么单独存一份：`elapsed_ms` 是 HTTP 那层量的（`spawn_blocking` 往返 + 序列化），
/// 搜索函数自己不知道；而面板要回答「刚刚那次全盘扫描到底花了多久、读了多少字节」。
#[derive(Debug, Clone, Serialize)]
pub struct SearchStat {
    pub at: String,
    /// 搜索词（截断；诊断面板里一眼能对上「刚才搜的是什么」）。
    pub q: String,
    pub files: usize,
    pub lines: usize,
    pub scanned: usize,
    pub scanned_bytes: u64,
    pub elapsed_ms: u64,
    pub truncated: bool,
    pub cancelled: bool,
}

fn last_search_slot() -> &'static Mutex<Option<SearchStat>> {
    static LAST: OnceLock<Mutex<Option<SearchStat>>> = OnceLock::new();
    LAST.get_or_init(|| Mutex::new(None))
}

/// 记下最近一次搜索（覆盖式，只留一条 —— 诊断要的是「刚才那下」，不是历史）。
pub fn note_search(stat: SearchStat) {
    if let Ok(mut slot) = last_search_slot().lock() {
        *slot = Some(stat);
    }
}

/// 最近一次搜索的成本；还没搜过 ⇒ `None`。
pub fn last_search() -> Option<SearchStat> {
    last_search_slot().lock().ok().and_then(|s| s.clone())
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SearchResult {
    pub q: String,
    pub files: Vec<FileHits>,
    /// 撞到文件 / 行数上限，结果没列全。
    pub truncated: bool,
    /// 扫了多少个文件（给界面判断「搜索范围」是否异常，比如没配工作目录）。
    pub scanned: usize,
    /// 实际读了多少字节（内容搜索的成本；文件名搜索只算前 8KB 的头）。
    pub scanned_bytes: u64,
    /// 被调用方取消了（用户已经改了搜索词 / 关掉了请求）—— 结果是半截的，别当完整结果用。
    pub cancelled: bool,
}

/// 行内截窗口：命中位置太靠后时，别把命中词截没了。
///
/// `at_byte` 是命中在**原始行**里的字节位置；这里换算成字符再切，
/// 避免把中文 / emoji 切一半。
fn clip_hit_line(line: &str, at_byte: usize) -> String {
    let line = line.trim_end();
    let chars: Vec<char> = line.chars().collect();
    if chars.len() <= SEARCH_LINE_MAX {
        return line.to_owned();
    }
    let at = line
        .get(..at_byte.min(line.len()))
        .map(|s| s.chars().count())
        .unwrap_or(0);
    let mut start = at.saturating_sub(SEARCH_LINE_MAX / 3);
    let mut end = (start + SEARCH_LINE_MAX).min(chars.len());
    start = end.saturating_sub(SEARCH_LINE_MAX);
    end = (start + SEARCH_LINE_MAX).min(chars.len());
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(chars[start..end].iter());
    if end < chars.len() {
        out.push('…');
    }
    out
}

/// 在工作目录里搜文件名 + 内容。
///
/// `case_sensitive` / `regex` 只在界面开了对应开关时为 true；默认按**字面量、
/// 忽略大小写**搜 —— 用户输入 `a.b` 不该被当成正则。
#[cfg(test)]
pub fn search(
    root: &Path,
    q: &str,
    case_sensitive: bool,
    regex: bool,
    search_content: bool,
) -> Result<SearchResult, String> {
    search_cancellable(
        root,
        q,
        case_sensitive,
        regex,
        search_content,
        &AtomicBool::new(false),
    )
}

/// 同上，但可被调用方**中途叫停**。
///
/// HTTP 那层在请求被前端 `AbortController` 掐掉时把 `cancel` 置真：`spawn_blocking`
/// 里的扫描不会随 future 一起被 drop，只有这个标志能让它早点收工 —— 否则快速输入
/// 会在后台叠起一串全盘扫描，互相抢磁盘。
pub fn search_cancellable(
    root: &Path,
    q: &str,
    case_sensitive: bool,
    regex: bool,
    search_content: bool,
    cancel: &AtomicBool,
) -> Result<SearchResult, String> {
    let needle = q.trim();
    if needle.is_empty() {
        return Ok(SearchResult {
            q: String::new(),
            files: Vec::new(),
            truncated: false,
            scanned: 0,
            scanned_bytes: 0,
            cancelled: false,
        });
    }
    let pattern = if regex {
        needle.to_owned()
    } else {
        regex::escape(needle)
    };
    let re = regex::RegexBuilder::new(&pattern)
        .case_insensitive(!case_sensitive)
        .build()
        .map_err(|e| format!("这个正则我看不懂：{e}"))?;

    let mut files: Vec<FileHits> = Vec::new();
    let mut lines_total = 0usize;
    let mut scanned = 0usize;
    let mut scanned_bytes = 0u64;
    let mut truncated = false;
    let mut cancelled = false;

    'walk: for ent in walkdir::WalkDir::new(root)
        .max_depth(FIND_MAX_DEPTH)
        .into_iter()
        .filter_entry(|e| {
            e.depth() == 0
                || !(e.file_type().is_dir()
                    && FIND_SKIP_DIRS.contains(&e.file_name().to_string_lossy().as_ref()))
        })
    {
        // 每个文件开头看一眼取消标志：前端改了搜索词之后，旧扫描在这里收工。
        if cancel.load(Ordering::Relaxed) {
            cancelled = true;
            break;
        }
        let Ok(ent) = ent else { continue };
        if !ent.file_type().is_file() {
            continue;
        }
        let path = ent
            .path()
            .strip_prefix(root)
            .unwrap_or(ent.path())
            .to_string_lossy()
            .replace('\\', "/");
        let name = ent.file_name().to_string_lossy().to_string();
        let dir = path
            .rsplit_once('/')
            .map(|(d, _)| d.to_owned())
            .unwrap_or_default();
        scanned += 1;

        let name_match = re.is_match(&name);
        if !name_match && !search_content {
            continue;
        }

        // ── 二进制判定：前 8KB 有 NUL 就当二进制 ──
        // 文件名命中时仍然列出来（搜 `logo` 要能找到 `logo.png`），只是不搜内容。
        let Ok(mut file) = std::fs::File::open(ent.path()) else {
            continue;
        };
        let mut head = [0u8; 8192];
        let Ok(n) = file.read(&mut head) else {
            continue;
        };
        let binary = head[..n].contains(&0);
        if binary && !name_match {
            continue;
        }

        let mut matches: Vec<HitLine> = Vec::new();
        let mut hit_count = 0usize;
        if search_content && !binary {
            // ── 字节预算：单文件封顶 + 本次搜索总封顶 ──
            // 到顶不是「出错」，是「没搜完」—— `truncated` 让界面照实说。
            let remaining = SEARCH_MAX_TOTAL_BYTES.saturating_sub(scanned_bytes);
            if remaining == 0 {
                truncated = true;
                break;
            }
            let size = ent.metadata().map(|m| m.len()).unwrap_or(0);
            let cap = size.min(SEARCH_MAX_FILE_BYTES).min(remaining);
            if size > cap {
                truncated = true;
            }
            let mut reader = std::io::BufReader::new(
                std::io::Cursor::new(head[..n].to_vec())
                    .chain(file)
                    .take(cap),
            );
            let mut buf: Vec<u8> = Vec::with_capacity(1024);
            let mut lineno = 0usize;
            let mut file_bytes = 0u64;
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf) {
                    Ok(0) => break,
                    Ok(_) => {}
                    // 读到一半坏了：丢掉这个文件继续搜下一个。
                    Err(_) => break,
                }
                file_bytes = file_bytes.saturating_add(buf.len() as u64);
                lineno += 1;
                // 长文件每 64 行看一次取消标志（每行都 load 一下没必要，但也不能只看文件头：
                // 一个 2 MB 的单文件就能让「改了搜索词」等上好几秒）。
                if lineno % 64 == 0 && cancel.load(Ordering::Relaxed) {
                    cancelled = true;
                    break 'walk;
                }
                if buf.last() == Some(&b'\n') {
                    buf.pop();
                    if buf.last() == Some(&b'\r') {
                        buf.pop();
                    }
                }
                let line = String::from_utf8_lossy(&buf);
                let Some(m) = re.find(&line) else { continue };
                hit_count += 1;
                lines_total += 1;
                if matches.len() < SEARCH_MAX_PER_FILE {
                    matches.push(HitLine {
                        line: lineno,
                        text: clip_hit_line(&line, m.start()),
                    });
                }
                if lines_total >= SEARCH_MAX_LINES {
                    truncated = true;
                    // 当前文件已经收下，先把它带出去再停。
                    if name_match || !matches.is_empty() {
                        files.push(FileHits {
                            path,
                            name,
                            dir: dir.clone(),
                            name_match,
                            more: hit_count.saturating_sub(matches.len()),
                            matches,
                        });
                    }
                    break 'walk;
                }
            }
            scanned_bytes = scanned_bytes.saturating_add(file_bytes);
        }

        if !name_match && matches.is_empty() {
            continue;
        }
        if files.len() >= SEARCH_MAX_FILES {
            truncated = true;
            break;
        }
        files.push(FileHits {
            path,
            name,
            dir,
            name_match,
            more: hit_count.saturating_sub(matches.len()),
            matches,
        });
    }

    // 文件名命中排前面（用户敲的是名字时，那就是他要的），其余按路径排，保证每次结果稳定。
    files.sort_by(|a, b| {
        b.name_match
            .cmp(&a.name_match)
            .then_with(|| a.path.to_lowercase().cmp(&b.path.to_lowercase()))
    });
    Ok(SearchResult {
        q: needle.to_owned(),
        files,
        truncated,
        scanned,
        scanned_bytes,
        cancelled,
    })
}

// ───────────────────────── 右键菜单：新建 / 重命名 / 删除 ─────────────────────────
//
// 界面右侧目录树的右键菜单（用户 2026-10-17，参考 Trae / VSCode）：新建文件、新建文件夹、
// 重命名、删除。全都是**用户自己点的**，没有模型掺和 ⇒ 不弹授权框（助手那些工具才拦）。
// ⚠️ 但删是真的删，没有回收站 —— 界面必须先问过人，这里只负责把事办成。

/// 破坏性操作（删 / 改名）前的最后一道：目标**真实位置**必须还在工作目录里。
///
/// `resolve` 只是字面拼路径，工作目录里一个指向外面的软链它看不出来 ——
/// 跟着它删会把工作目录外的东西删掉，而快照只覆盖工作目录 ⇒ 撤不回来。
fn inside_real_root(root: &Path, path: &Path) -> Result<(), String> {
    let real_root = root
        .canonicalize()
        .map_err(|e| format!("工作目录看不了：{e}"))?;
    // 目标自己可能还不存在（新建 / 改名都这样）⇒ 从最近的**存在**的祖先开始规范化
    let mut cur = path.to_path_buf();
    for _ in 0..64 {
        if let Ok(c) = cur.canonicalize() {
            if c != real_root && !c.starts_with(&real_root) {
                return Err(format!(
                    "「{}」不在工作目录里（可能是指往外部的软链）",
                    path.display()
                ));
            }
            return Ok(());
        }
        match cur.parent() {
            Some(p) => cur = p.to_path_buf(),
            None => return Ok(()),
        }
    }
    Ok(())
}

/// 新建一个**空目录**，返回相对路径。已存在（文件或目录都算）就报错 —— 不覆盖。
pub fn mkdir(root: &Path, rel: &str) -> Result<String, String> {
    let rel = rel.trim();
    if rel.is_empty() {
        return Err("工作目录本身不用新建".to_owned());
    }
    let p = resolve(root, rel)?;
    if p.exists() {
        return Err(format!("「{rel}」已经存在了"));
    }
    std::fs::create_dir_all(&p).map_err(|e| format!("建不了目录：{e}"))?;
    Ok(rel.to_owned())
}

/// 新建一个**空文件**（父目录不在就顺手建）。已存在就报错 —— 不覆盖。
pub fn create_file(root: &Path, rel: &str) -> Result<String, String> {
    let rel = rel.trim();
    if rel.is_empty() {
        return Err("给个文件名".to_owned());
    }
    let p = resolve(root, rel)?;
    if p.exists() {
        return Err(format!("「{rel}」已经存在了"));
    }
    if let Some(par) = p.parent() {
        std::fs::create_dir_all(par).map_err(|e| format!("建不了父目录：{e}"))?;
    }
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&p)
        .map_err(|e| format!("建不了文件：{e}"))?;
    Ok(rel.to_owned())
}

/// 重命名。`to` 是**新名字**（不带路径）—— 这是重命名，不是移动。
/// 返回新的相对路径（界面要拿它把选中项挪过去）。
pub fn rename(root: &Path, rel: &str, to: &str) -> Result<String, String> {
    let rel = rel.trim();
    if rel.is_empty() {
        return Err("工作目录本身不能改名".to_owned());
    }
    let name = to.trim();
    if name.is_empty() {
        return Err("给个新名字".to_owned());
    }
    // 带分隔符 ⇒ 用户想「移动」。这条路只有重命名，明确拒掉，别悄悄按字面拼出一个怪路径。
    if name.contains('/') || name.contains('\\') || name.contains('\0') {
        return Err("这里只能改名字，不能带路径".to_owned());
    }
    let from = resolve(root, rel)?;
    if !from.exists() {
        return Err(format!("「{rel}」不在了"));
    }
    inside_real_root(root, &from)?;
    let par = match from.parent() {
        Some(p) => p.to_path_buf(),
        None => return Err(format!("「{rel}」没有父目录")),
    };
    let dest = par.join(&name);
    if dest == from {
        return Ok(rel.to_owned()); // 名字没变，别报错
    }
    if dest.exists() {
        return Err(format!("「{name}」已经存在了"));
    }
    inside_real_root(root, &dest)?;
    std::fs::rename(&from, &dest).map_err(|e| format!("改不了名字：{e}"))?;
    Ok(rel_of(root, &dest))
}

/// 删掉一个文件或目录（目录连带里面所有东西）。**没有回收站。**
pub fn remove(root: &Path, rel: &str) -> Result<(), String> {
    let rel = rel.trim();
    // 空串 / "." 经过 `resolve` 会变成工作目录本身 ⇒ 得单独拦
    if rel.is_empty() || rel == "." || rel == "./" {
        return Err("不能删工作目录本身".to_owned());
    }
    let p = resolve(root, rel)?;
    if !p.exists() {
        return Err(format!("「{rel}」已经不在了"));
    }
    inside_real_root(root, &p)?;
    let meta = std::fs::symlink_metadata(&p).map_err(|e| format!("看不了这个路径：{e}"))?;
    if meta.is_dir() {
        std::fs::remove_dir_all(&p).map_err(|e| format!("删不掉这个目录：{e}"))
    } else {
        std::fs::remove_file(&p).map_err(|e| format!("删不掉这个文件：{e}"))
    }
}

/// 文件当前的修改时间（Unix 秒）。拿不到就是 `None`。
pub fn mtime_of(root: &Path, rel: &str) -> Option<i64> {
    let p = resolve(root, rel).ok()?;
    std::fs::metadata(&p)
        .ok()?
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
}

/// 把整份内容写回工作目录里的一个文件（界面编辑器保存用）。返回写入后的新 mtime。
///
/// ⚠️ `expect_mtime` 是**打开文件时**拿到的修改时间：对不上就拒 —— 编辑期间
///    文件被别处（助手 / 别的编辑器）改过了，直接覆盖会**悄悄吞掉那些改动**。
///    界面拿到这个错要提示用户刷新，不是重试。
pub fn write(
    root: &Path,
    rel: &str,
    content: &str,
    expect_mtime: Option<i64>,
) -> Result<i64, String> {
    let p = resolve(root, rel)?;
    // `resolve` 只拼字面：工作目录里一个指向外面的软链它看不出来，顺着写就改了目录外的
    // 文件（快照只覆盖工作目录 ⇒ 撤不回来）。跟删 / 改名同一条红线。
    inside_real_root(root, &p)?;
    if p.is_dir() {
        return Err(format!("{rel} 是个目录，不能当文件写"));
    }
    if let Some(exp) = expect_mtime {
        if mtime_of(root, rel) != Some(exp) {
            return Err("这个文件在你编辑期间被改过了（可能是助手或别的编辑器）。\
                 刷新一下再改，别把别人的改动盖掉。"
                .to_string());
        }
    }
    // 界面保存不负责造目录：路径打错时别到处留空目录。
    if let Some(parent) = p.parent() {
        if !parent.is_dir() {
            return Err(format!("{rel} 所在的目录不存在"));
        }
    }
    std::fs::write(&p, content.as_bytes()).map_err(|e| format!("写不了 {rel}：{e}"))?;
    Ok(mtime_of(root, rel).unwrap_or(0))
}

/// 写**二进制**文件（`/api/fs/write-binary`，目前只有图表「导出 PNG」在用）。
///
/// 跟 [`write`] 的区别只有两点：
///   1. 内容是 `&[u8]`；
///   2. **会建目录** —— 导出目标（`.projecty/exports/`）是我们自己定的，第一次必然不存在。
///      界面保存那边「不负责造目录」是为了防手滑打错路径留一堆空目录，这里没有这个问题。
///
/// 安全边界一模一样：`resolve` 挡绝对路径和 `..`，`inside_real_root` 挡指到外面的软链。
pub fn write_bytes(root: &Path, rel: &str, bytes: &[u8]) -> Result<i64, String> {
    let p = resolve(root, rel)?;
    inside_real_root(root, &p)?;
    if p.is_dir() {
        return Err(format!("{rel} 是个目录，不能当文件写"));
    }
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("建不了目录：{e}"))?;
    }
    std::fs::write(&p, bytes).map_err(|e| format!("写不了 {rel}：{e}"))?;
    Ok(mtime_of(root, rel).unwrap_or(0))
}

// ───────────────────────── 预览 ─────────────────────────

/// 一个文件转成「能在窗口里显示的东西」。`kind` 是前端的判据。
#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Preview {
    /// 纯文本 / 代码 —— 原样给前端，`lang` 是扩展名（前端拿它做高亮提示）。
    Text {
        text: String,
        lang: String,
        truncated: bool,
    },
    /// Markdown：`html` 是渲染结果，`text` 是原文（前端可以切「看源码」）。
    Markdown {
        html: String,
        text: String,
        truncated: bool,
    },
    /// 服务端转好的 HTML（docx / xlsx）—— 前端直接 innerHTML。
    Html {
        html: String,
        note: Option<String>,
    },
    /// OfficeCLI **真渲染**出来的整页 HTML（docx / xlsx / pptx）—— 前端塞进 iframe。
    ///
    /// 跟 [`Preview::Html`] 的区别：`Html` 是我们自己抽的正文片段（字体/字号/对齐全丢，
    /// 塞进现有 DOM 就行）；这个是**自带 `<style>` 的完整页面**，里面有
    /// `* { margin: 0; padding: 0 }` 这种全局选择器 —— 直接 innerHTML 会把整个界面
    /// 的边距清零，所以**必须**隔离在 iframe 里。
    ///
    /// 拿不到真渲染时（二进制不在 / 起不来 / 产物过大）回落成 [`Preview::Html`]。
    Rendered {
        html: String,
    },
    /// CSV / TSV 转成的 HTML 表格 —— 前端 innerHTML 显示（跟 [`Preview::Html`] 一样
    /// 是我们自己生成的片段，不是整页）。`text` 是原文，给「看源码」那条路用
    /// （CSV 是可编辑的，不能因为加了表格视图就丢掉编辑能力）。
    Table {
        html: String,
        text: String,
        truncated: bool,
    },
    /// 浏览器自己就能显示（图片）—— 前端去 `/api/fs/raw` 取字节。
    Image {
        mime: String,
    },
    /// PDF —— 同上，前端用内嵌查看器。
    /// `entry` 只在「PDF 不在文件本体、而在 zip 容器肚子里」时有值（.pages 的 preview.pdf）：
    /// 前端拿它当 `/api/fs/raw` 的 query，后端从 zip 里抠这条出来。
    Pdf {
        #[serde(skip_serializing_if = "Option::is_none")]
        entry: Option<String>,
    },
    /// 音频 / 视频 —— 前端去 `/api/fs/raw` 取字节，用 <audio> / <video> 播。
    Audio {
        mime: String,
    },
    Video {
        mime: String,
    },
    /// HTML 页面 —— 给原文，前端用 sandbox iframe 渲染，也能切「看源码」（跟 md 一样）。
    HtmlPage {
        text: String,
        truncated: bool,
    },
    /// 真看不了的（压缩包 / 可执行文件 / 老版 .doc …）。
    Unsupported {
        note: String,
    },
}

/// 扩展名归到哪一类 —— **纯函数，可单测**。
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Kind {
    Text,
    Markdown,
    Image,
    Pdf,
    Audio,
    Video,
    HtmlPage,
    Docx,
    Pages,
    Sheet,
    Slides,
    Csv,
    Unknown,
}

fn classify(ext: &str) -> Kind {
    match ext {
        "md" | "markdown" | "mdx" => Kind::Markdown,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "avif" | "heic" => Kind::Image,
        "pdf" => Kind::Pdf,
        // .docm 也是 zip 容器，正文同样是 word/document.xml ⇒ 一起收。
        // ⚠️ 老版 `.doc` 是 OLE 复合文档，不是 zip，打不开（归 Unknown，给一句人话）。
        "docx" | "docm" | "dotx" => Kind::Docx,
        // .pages 也是 zip 容器，但正文是苹果私有格式 —— 只能抠它自带的预览图（见 pages_preview_html）。
        "pages" => Kind::Pages,
        "xlsx" | "xlsm" | "xlsb" | "xls" | "ods" | "xltx" => Kind::Sheet,
        // ⚠️ 只收 `pptx` / `pptm`：老 `.ppt` / `.pps` 是 OLE 复合文档，OfficeCLI 读不了；
        //    `.potx` / `.ppsx`（模板 / 放映）虽然是同一个 OOXML 容器，但它**按扩展名**拒
        //    （实测 `Unsupported file type: .potx`）⇒ 都归 Unknown，给一句人话。
        "pptx" | "pptm" => Kind::Slides,
        // CSV / TSV 不是 Office 格式（OfficeCLI 读不了、calamine 也不吃），自己解析成表格。
        // 以前归 Text ⇒ 右栏是一屏逗号（2026-10-27 用户：「CSV 好像预览也不对劲」）。
        "csv" | "tsv" => Kind::Csv,
        "mp3" | "wav" | "m4a" | "aac" | "ogg" | "oga" | "flac" | "opus" | "aiff" | "aif" => {
            Kind::Audio
        }
        "mp4" | "mov" | "webm" | "m4v" | "mkv" | "avi" => Kind::Video,
        // HTML 走渲染视图（前端 iframe sandbox 隔离，脚本够不着应用）；svg 仍留源码视图，避免脚本面
        "html" | "htm" | "xhtml" => Kind::HtmlPage,
        "txt" | "log" | "text" | "json" | "jsonc" | "json5" | "yaml" | "yml" | "toml" | "ini"
        | "cfg" | "conf" | "properties" | "env" | "rs" | "ts" | "tsx" | "js" | "jsx" | "mjs"
        | "cjs" | "svelte" | "vue" | "py" | "rb" | "go" | "java" | "kt" | "kts" | "swift" | "c"
        | "h" | "cc" | "cpp" | "hpp" | "cs" | "php" | "pl" | "lua" | "r" | "dart" | "scala"
        | "sh" | "bash" | "zsh" | "fish" | "ps1" | "bat" | "cmd" | "sql" | "graphql" | "gql"
        | "proto" | "css" | "scss" | "sass" | "less" | "xml" | "svg" | "diff" | "patch"
        | "lock" | "gitignore" | "dockerignore" | "editorconfig" | "makefile" | "dockerfile"
        | "justfile" => Kind::Text,
        _ => Kind::Unknown,
    }
}

/// 扩展名之外的**第二判据：文件名本身**。返回该拿什么当高亮提示（`env` / `gitignore` …）。
///
/// `classify` 只吃扩展名，可下面这几类名字根本给不出有意义的扩展名，以前一律落进
/// `Kind::Unknown` 被显示成「打不开」（用户报过：「重要的文件不支持打开，比如 `.env`、
/// `.example`」）：
///   · dotfile：`.env` / `.gitignore` 的 `Path::extension()` 是 `None`（整名就是「点+名」）；
///   · `.env.local` 的扩展名是 `local`、`.env.example` 是 `example`；
///   · 无扩展名：`Makefile` / `Dockerfile` / `LICENSE`。
///
/// 键取**小写、去掉前导点的整名**（`gitignore` / `env` / `dockerfile`），不中再用第一个点
/// 之前那段（`.env.local` → `env`）。`classify` 的 Text 分支里早就摆着 `gitignore` /
/// `makefile` / `env` 这些键 —— 这条路通了它们才真的能命中。
///
/// ⚠️ 只回答「按名字看是不是文本」：`classify` 认成别的类（`.png` 这种奇怪 dotfile）
///    不在这里猜，仍交给调用方按 Unknown 处理。
fn text_lang_by_name(name: &str) -> Option<String> {
    let key = name.trim_start_matches('.').to_lowercase();
    if key.is_empty() {
        return None;
    }
    let mut cands = vec![key.clone()];
    if let Some((head, _)) = key.split_once('.') {
        cands.push(head.to_owned());
    }
    cands
        .into_iter()
        .find(|c| matches!(classify(c), Kind::Text))
}

/// 扩展名和文件名都没说清时的**第三判据：看内容**（前 8 KB 有没有 NUL）。
///
/// `.env.example` / `.tmpl` / `LICENSE` / `*.service` 这类名字认不出来的纯文本，
/// 「认不出扩展名」不等于「打不开」—— 跟 [`read_text`] 的二进制判据同一口径。
fn probe_text(path: &Path) -> bool {
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut buf = [0u8; 8192];
    match f.read(&mut buf) {
        Ok(n) => !buf[..n].contains(&0),
        Err(_) => false,
    }
}

/// 扩展名 → MIME（只覆盖我们真的会当图片显示的那几种）。
fn image_mime(ext: &str) -> &'static str {
    match ext {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "avif" => "image/avif",
        "heic" => "image/heic",
        _ => "application/octet-stream",
    }
}

/// 扩展名 → MIME（音视频，`/api/fs/raw` 的 Content-Type 和 <audio>/<video> 都靠它）。
fn av_mime(ext: &str) -> &'static str {
    match ext {
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "m4a" | "aac" => "audio/mp4",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "flac" => "audio/flac",
        "aiff" | "aif" => "audio/aiff",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "avi" => "video/x-msvideo",
        _ => "application/octet-stream",
    }
}

/// 原始字节该报什么 Content-Type（`/api/fs/raw` 用 —— 浏览器靠它决定怎么显示）。
pub fn raw_mime(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    match classify(&ext) {
        Kind::Image => image_mime(&ext),
        Kind::Pdf => "application/pdf",
        Kind::Audio | Kind::Video => av_mime(&ext),
        _ => "application/octet-stream",
    }
}

/// 读一个文件，转成能在窗口里显示的东西。
pub fn preview(root: &Path, rel: &str) -> Result<Preview, String> {
    let path = resolve(root, rel)?;
    let meta = std::fs::metadata(&path)
        .map_err(|e| format!("看不了这个文件（{}）：{e}", rel_of(root, &path)))?;
    if meta.is_dir() {
        return Err("这是个目录，不是文件".to_owned());
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    // 扩展名认不出来时的第二判据（dotfile / 无扩展名，见 [`text_lang_by_name`]）：
    // 名字能说明是文本就按文本走，别掉进 Unknown 显示成「打不开」。
    let named_lang = if matches!(classify(&ext), Kind::Unknown) {
        path.file_name()
            .and_then(|n| n.to_str())
            .and_then(text_lang_by_name)
    } else {
        None
    };

    match if named_lang.is_some() {
        Kind::Text
    } else {
        classify(&ext)
    } {
        Kind::Image => Ok(Preview::Image {
            mime: image_mime(&ext).to_owned(),
        }),
        Kind::Pdf => Ok(Preview::Pdf { entry: None }),
        Kind::Audio => Ok(Preview::Audio {
            mime: av_mime(&ext).to_owned(),
        }),
        Kind::Video => Ok(Preview::Video {
            mime: av_mime(&ext).to_owned(),
        }),
        Kind::HtmlPage => {
            let (text, truncated) = read_text(&path, root)?;
            Ok(Preview::HtmlPage { text, truncated })
        }
        Kind::Docx => {
            if meta.len() > DOCX_MAX {
                return Ok(Preview::Unsupported {
                    note: format!(
                        "这个 Word 文件有 {}，太大了，不在这里打开（可以下载下来用本地程序看）。",
                        human_size(meta.len())
                    ),
                });
            }
            // 先试**真渲染**（保真排版，见 `office::render_html`）；拿不到才回落抽正文。
            // ⚠️ 只对 `docx` / `docm` 试：OfficeCLI **按扩展名**认格式，实测
            //    `.dotx`（模板）会被直接拒（`Unsupported file type: .dotx`）——
            //    让模板文件每次都白起一个进程再吃一次非零退出，纯浪费。
            if matches!(ext.as_str(), "docx" | "docm")
                && let Some(html) = crate::office::render_html(&path)
            {
                return Ok(Preview::Rendered { html });
            }
            let bytes = std::fs::read(&path)
                .map_err(|e| format!("读不了这个文件（{}）：{e}", rel_of(root, &path)))?;
            let html = docx_to_html(&bytes)?;
            Ok(Preview::Html { html, note: None })
        }
        Kind::Sheet => {
            // ⚠️ 只对 `xlsx` / `xlsm` 试真渲染：`.xls` / `.xlsb` / `.ods` 是别的格式
            //    （OLE 复合文档 / 二进制 / OpenDocument），`.xltx`（模板）OfficeCLI
            //    **按扩展名**直接拒 —— 这些每次都会白起一个进程再吃一个非零退出。
            if matches!(ext.as_str(), "xlsx" | "xlsm") && meta.len() <= DOCX_MAX {
                if let Some(html) = crate::office::render_html(&path) {
                    return Ok(Preview::Rendered { html });
                }
            }
            let html = sheet_to_html(&path)?;
            Ok(Preview::Html { html, note: None })
        }
        Kind::Slides => {
            // ⚠️ pptx **没有**「抽正文」的回落版本（不像 docx/xlsx 那样有 docx_to_html 兜底）：
            //    真渲染拿不到就只能老实说看不了。别以为这里漏写了 fallback。
            if meta.len() > DOCX_MAX {
                return Ok(Preview::Unsupported {
                    note: format!(
                        "这个演示文稿有 {}，太大了，不在这里打开（可以下载下来用本地程序看）。",
                        human_size(meta.len())
                    ),
                });
            }
            // 幻灯片用 `render_slides`（会藏掉 OfficeCLI 放映器的缩略图侧栏，见那边注释）
            match crate::office::render_slides(&path) {
                Some(html) => Ok(Preview::Rendered { html }),
                None => Ok(Preview::Unsupported {
                    note: "这个 PPT 现在打不开，可以下载下来用本地程序看。".to_owned(),
                }),
            }
        }
        Kind::Csv => {
            if meta.len() > TABLE_MAX {
                return Ok(Preview::Unsupported {
                    note: format!(
                        "这个表格文件有 {}，太大了，不在这里打开（可以下载下来用本地程序看）。",
                        human_size(meta.len())
                    ),
                });
            }
            let (html, text, truncated) = csv_to_html(&path, &ext)?;
            Ok(Preview::Table {
                html,
                text,
                truncated,
            })
        }
        Kind::Pages => {
            if meta.len() > DOCX_MAX {
                return Ok(Preview::Unsupported {
                    note: format!(
                        "这个 Pages 文件有 {}，太大了，不在这里打开（可以下载下来用 Pages 看）。",
                        human_size(meta.len())
                    ),
                });
            }
            let bytes = std::fs::read(&path)
                .map_err(|e| format!("读不了这个文件（{}）：{e}", rel_of(root, &path)))?;
            // 抠得出预览（整份 PDF 或第一页快照）就显示，抠不出就老实说看不了
            match pages_preview(&bytes) {
                Ok(p) => Ok(p),
                Err(note) => Ok(Preview::Unsupported { note }),
            }
        }
        Kind::Markdown => {
            let (text, truncated) = read_text(&path, root)?;
            Ok(Preview::Markdown {
                // 预览这份要**带行号锚**（`data-line`）：用户能在预览里选一段加进会话，
                // agent 拿行号去 `edit_file`。聊天消息那边仍用不带锚的 `md_to_html`。
                html: md_to_html_anchored(&text),
                text,
                truncated,
            })
        }
        Kind::Text => {
            let (text, truncated) = read_text(&path, root)?;
            Ok(Preview::Text {
                text,
                // dotfile / 无扩展名走名字那段当高亮提示（`env` / `gitignore` / `makefile`）；
                // 有扩展名的照旧用扩展名。
                lang: named_lang
                    .unwrap_or_else(|| if ext.is_empty() { "text".into() } else { ext }),
                truncated,
            })
        }
        Kind::Unknown => {
            // 第三道判据：名字也没说清，就看内容 —— 前 8 KB 没有 NUL 就按文本给
            // （`.env.example` / `LICENSE` / `*.service` 这类）。「认不出扩展名」不等于
            // 「打不开」，用户最常看的几个配置文件不该卡在这里。
            if probe_text(&path) {
                let (text, truncated) = read_text(&path, root)?;
                return Ok(Preview::Text {
                    text,
                    lang: "text".to_owned(),
                    truncated,
                });
            }
            Ok(Preview::Unsupported {
                note: if ext.is_empty() {
                    "这个文件没有扩展名，内容也不是文本，我不知道该拿它怎么办。".to_owned()
                } else {
                    format!("`.{ext}` 这种格式我打不开，可以下载下来用本地程序看。")
                },
            })
        }
    }
}

/// 读文本：超过 [`TEXT_MAX`] 截断；前 8KB 有 NUL 就当二进制（扩展名骗人时兜底）。
fn read_text(path: &Path, root: &Path) -> Result<(String, bool), String> {
    let bytes = std::fs::read(path)
        .map_err(|e| format!("读不了这个文件（{}）：{e}", rel_of(root, path)))?;
    let truncated = bytes.len() > TEXT_MAX;
    let slice = &bytes[..bytes.len().min(TEXT_MAX)];
    if slice[..slice.len().min(8192)].contains(&0) {
        return Err("这其实是个二进制文件（扩展名骗人），我读不了它的内容".to_owned());
    }
    Ok((String::from_utf8_lossy(slice).to_string(), truncated))
}

// ──────────────────── 文档正文（给 agent 的 read_file 用）────────────────────

/// 按扩展名把一份「二进制容器、正文其实是文本」的文档抽成纯文本 —— `read_file` 用。
///
/// 为什么需要它：`.docx` / `.xlsx` 都是 zip 容器（压缩流里有 NUL），
/// `assistant::local::read_file_in` 的二进制判据会把它们误杀 —— 用户 2026-10-24
/// 问的就是这个（「附件加 doc 文档，模型还处理不了吗」）。正文抽取复用右栏预览
/// 那套（[`docx_to_html`] / [`sheet_to_html`]），再把 HTML 剥成纯文本。
///
/// 返回 `None` = 不是这类文档（调用方照旧走「二进制读不了」那条路）。
/// ⚠️ `pptx` / `pdf` / 老 `.doc`（OLE）**不在这里** —— 还没有正文提取能力。
///    （右栏预览那条路走的是 OfficeCLI 真渲染，跟这里的抽正文是两套东西；
///      pptx 只做了预览，agent 读它仍要靠 `office` 那组工具。）
pub(crate) fn document_text(path: &Path, bytes: &[u8]) -> Option<Result<String, String>> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())?;
    match ext.as_str() {
        "docx" | "docm" | "dotx" => Some(docx_to_html(bytes).map(|h| html_to_text(&h))),
        "xlsx" | "xlsm" | "xlsb" | "xls" | "ods" | "xltx" => {
            Some(sheet_to_html(path).map(|h| html_to_text(&h)))
        }
        _ => None,
    }
}

/// HTML → 纯文本：剥标签、表格按 TSV 排、块级标签补换行、反转义。
///
/// 只服务上面那条路（`docx_to_html` / `sheet_to_html` 的产物），不追求通用 HTML 解析：
/// 它俩只会产出 `p` / `br` / `table` / `tr` / `td` / `h3` 和 HTML 实体。
fn html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut tag = String::new();
    let mut in_tag = false;
    for ch in html.chars() {
        if in_tag {
            if ch == '>' {
                in_tag = false;
                let closing = tag.starts_with('/');
                let name = tag
                    .trim_start_matches('/')
                    .split(|c: char| c.is_whitespace() || c == '/')
                    .next()
                    .unwrap_or("");
                if closing {
                    match name {
                        // 单元格之间给个 tab：表格剥完才不会连成一串（模型读 TSV 没问题）
                        "td" | "th" => out.push('\t'),
                        "p" | "tr" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "li" | "div" => {
                            if !out.ends_with('\n') {
                                out.push('\n');
                            }
                        }
                        _ => {}
                    }
                } else if name == "br" && !out.ends_with('\n') {
                    out.push('\n');
                }
                tag.clear();
            } else {
                tag.push(ch);
            }
        } else if ch == '<' {
            in_tag = true;
        } else {
            out.push(ch);
        }
    }
    // ⚠️ 只反转义**一次**：`ooxml_to_html` 已经把正文里的 `<` 编成 `&lt;`，
    //    这里还原回 `<` 是对的；再解一轮就会把原文里的 `&lt;` 吃掉。
    let text = out
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ");
    // 行尾空白去掉、连续空行压成一个（表格会有大量空单元格 ⇒ 全是 tab）
    let mut cleaned = String::with_capacity(text.len());
    for line in text.lines() {
        let line = line.trim_end();
        if line.is_empty() && (cleaned.is_empty() || cleaned.ends_with("\n\n")) {
            continue;
        }
        cleaned.push_str(line);
        cleaned.push('\n');
    }
    cleaned.trim_end().to_owned()
}

// ───────────────────────── docx → HTML ─────────────────────────

/// 从 docx（zip 容器）里抽出正文，转成一份朴素但可读的 HTML。
pub(crate) fn docx_to_html(bytes: &[u8]) -> Result<String, String> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|e| format!("这个 Word 文件打不开（不是有效的 docx？）：{e}"))?;
    let mut xml = String::new();
    {
        let mut f = zip
            .by_name("word/document.xml")
            .map_err(|_| "这个 Word 文件里没有正文（word/document.xml）".to_owned())?;
        f.read_to_string(&mut xml)
            .map_err(|e| format!("读 Word 正文失败：{e}"))?;
    }
    let body = ooxml_to_html(&xml);
    if body.trim().is_empty() {
        return Ok("<p class=\"fs-empty\">（这个文档没有正文）</p>".to_owned());
    }
    Ok(body)
}

/// 一个实体引用（`&lt;` / `&#38;`）对应的文本。
///
/// XML 只预定义了五个命名实体；`&#NN;` 这种数字引用交给 `resolve_char_ref`。
/// 认不出的（DOCTYPE 里自定义的实体）**不猜** —— 宁可少几个字，也不能把半个实体塞进正文。
fn entity_text(r: &quick_xml::events::BytesRef<'_>) -> Option<String> {
    if let Ok(Some(c)) = r.resolve_char_ref() {
        return Some(c.to_string());
    }
    let name = r.decode().ok()?;
    let c = match name.as_ref() {
        "lt" => '<',
        "gt" => '>',
        "amp" => '&',
        "quot" => '"',
        "apos" => '\'',
        _ => return None,
    };
    Some(c.to_string())
}

/// 把 `word/document.xml` 的正文抽成 HTML —— **纯函数，可单测**。
///
/// 只认「看一眼」需要的那几个标记：段落、换行、制表、表格、单元格。
/// 字体 / 颜色 / 页眉页脚 / 图片一概不管 —— 这里要的是**读到内容**，不是复刻排版。
fn ooxml_to_html(xml: &str) -> String {
    use quick_xml::Reader as XmlReader;
    use quick_xml::events::Event;

    let mut r = XmlReader::from_str(xml);
    let mut out = String::new();
    let mut in_text = false;
    let mut para_open = false;
    let mut cell_open = false;
    // 锚（1 起）：`data-p` 段序号、`data-tbl` 表序号、`data-r`/`data-c` 表内行列。
    // 用户在预览里选一段/一格时，前端靠这些给出「第 7 段」「表 1 · 第 2 行第 3 列」，
    // 否则 chip 只能带一段没有位置的原文，模型得自己去文档里猜（2026-10-26）。
    // ⚠️ 表格嵌套（单元格里再套表）会把外层的 row/cell 计数冲掉 —— 极罕见，先不管。
    let mut para_no = 0usize;
    let mut tbl_no = 0usize;
    let mut row_no = 0usize;
    let mut cell_no = 0usize;

    loop {
        match r.read_event() {
            Ok(Event::Start(e)) => match e.local_name().as_ref() {
                b"t" => in_text = true,
                b"p" => {
                    // 段落可能嵌在单元格里；嵌套时不再开一层 `<p>`。
                    if !para_open {
                        // 只数**真开出来的**段落，编号才跟预览里看到的段数对得上
                        para_no += 1;
                        out.push_str(&format!("<p data-p=\"{para_no}\">"));
                        para_open = true;
                    }
                }
                b"tc" => {
                    cell_no += 1;
                    out.push_str(&format!("<td data-c=\"{cell_no}\">"));
                    cell_open = true;
                }
                b"tr" => {
                    row_no += 1;
                    cell_no = 0;
                    out.push_str(&format!("<tr data-r=\"{row_no}\">"));
                }
                b"tbl" => {
                    tbl_no += 1;
                    row_no = 0;
                    cell_no = 0;
                    out.push_str(&format!("<table data-tbl=\"{tbl_no}\">"));
                }
                b"br" => out.push_str("<br>"),
                b"tab" => out.push(' '),
                _ => {}
            },
            // 自闭合：`<w:br/>` `<w:tab/>` 是这条路上最常见的两个。
            Ok(Event::Empty(e)) => match e.local_name().as_ref() {
                b"br" => out.push_str("<br>"),
                b"tab" => out.push(' '),
                b"p" => {
                    para_no += 1;
                    out.push_str(&format!("<p data-p=\"{para_no}\"></p>"));
                }
                _ => {}
            },
            Ok(Event::Text(t)) if in_text => {
                // ⚠️ 0.41 的 `BytesText` 没有 `unescape()`：`xml10_content()` 才是
                //    「解码 + 反转义」的那一个（`decode()` 只解码、不反转义）。
                if let Ok(s) = t.xml10_content() {
                    out.push_str(&esc(&s));
                }
            }
            // ⚠️⚠️ **实体是独立事件**：0.41 把 `&lt;` 这类从 Text 里**拆出来**单独发一个
            //    `GeneralRef`。不接它的话，正文里的 `<` `>` `&` 会**整段消失**
            //    （2026-10-15 单测抓到的：`含 <尖括号> 与 & 符号` 变成 `含 尖括号 与  符号`）。
            Ok(Event::GeneralRef(r)) if in_text => {
                if let Some(ch) = entity_text(&r) {
                    out.push_str(&esc(&ch));
                }
            }
            Ok(Event::End(e)) => match e.local_name().as_ref() {
                b"t" => in_text = false,
                b"p" => {
                    if para_open {
                        out.push_str("</p>");
                        para_open = false;
                    }
                }
                b"tc" => {
                    if cell_open {
                        out.push_str("</td>");
                        cell_open = false;
                    }
                }
                b"tr" => out.push_str("</tr>"),
                b"tbl" => out.push_str("</table>"),
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(_) => break, // 文档坏了也别炸：已经抽出来的照给
            _ => {}
        }
    }
    out
}

// ───────────────────────── pages → 预览图 ─────────────────────────

/// Pages 预览图最大读多少（base64 还要再胀 1/3，别把整个文档的内存吃进 HTML）。
const PAGES_IMG_MAX: u64 = 16 * 1024 * 1024;

/// .pages 是 zip 容器，但正文是苹果私有格式（`Index/Document.iwa`，protobuf + Snappy）
/// —— 不引依赖解不开。能做的是抠 Pages 保存时自带的预览，按完整度两档：
///   1. `preview.pdf` —— **整份文档**的 PDF 渲染（首选，前端 iframe 跟看 PDF 一样）；
///   2. `preview.jpg` 等 —— 只有第一页的静态快照（退而求其次）。
fn pages_preview(bytes: &[u8]) -> Result<Preview, String> {
    use base64::Engine as _;

    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|_| "这个 Pages 文件打不开（不是有效的 zip 容器）".to_owned())?;
    // 整份 PDF 不用在这里读出来 —— 前端拿 entry 去 `/api/fs/raw` 取（跟普通 PDF 一条路）
    if zip.by_name("preview.pdf").is_ok() {
        return Ok(Preview::Pdf {
            entry: Some("preview.pdf".to_owned()),
        });
    }
    // 退到静态快照：不同年代的 iWork 塞的位置不一样，按可能性挨个试
    for name in [
        "preview.jpg",
        "preview-web.jpg",
        "QuickLook/Thumbnail.jpg",
        "preview-micro.jpg",
    ] {
        let Ok(mut f) = zip.by_name(name) else {
            continue;
        };
        if f.size() > PAGES_IMG_MAX {
            continue; // 预览图大得离谱，别抠了
        }
        let mut buf = Vec::new();
        f.read_to_end(&mut buf)
            .map_err(|e| format!("读 Pages 预览图失败：{e}"))?;
        if buf.is_empty() {
            continue;
        }
        let b64 = base64::engine::general_purpose::STANDARD.encode(&buf);
        return Ok(Preview::Html {
            html: format!(
                "<img style=\"max-width:100%\" src=\"data:image/jpeg;base64,{b64}\" alt=\"Pages 预览\">"
            ),
            note: None,
        });
    }
    Err(
        "这个 Pages 文件没带预览，下载下来用 Pages 看。"
            .to_owned(),
    )
}

// ───────────────────────── CSV / TSV → HTML ─────────────────────────

/// CSV / TSV 解析成 HTML 表格。返回 `(html, 原文, 是否截断)`。
///
/// 为什么自己解析：OfficeCLI 只认 docx/xlsx/pptx，calamine 也不吃 CSV ——
/// 两条现成的路都走不通，而 CSV 在右栏又必须有表格（当纯文本显示就是一屏逗号，
/// 2026-10-27 用户报「CSV 好像预览也不对劲」）。
///
/// `text` 是**原文**（给「看源码 / 改内容」那条路用）：CSV 本来就是文本，
/// 加个表格视图不该把编辑能力弄丢。
fn csv_to_html(path: &Path, ext: &str) -> Result<(String, String, bool), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("读不了这个文件：{e}"))?;
    // Excel 存 UTF-8 CSV 会带 BOM，不剥掉第一格会显示成「\u{feff}姓名」
    let text = decode_text(&bytes);
    let text = text.trim_start_matches('\u{feff}').to_owned();
    let rows = parse_csv_rows(&text, csv_delimiter(&text, ext));

    let mut out = String::new();
    out.push_str(&format!(
        "<table data-sheet=\"{}\">",
        esc(&sheet_label(path))
    ));
    let mut shown_rows = 0usize;
    let mut max_cols = 0usize;
    let mut truncated = false;
    for (ri, row) in rows.iter().enumerate() {
        if ri >= SHEET_ROWS_MAX {
            truncated = true;
            break;
        }
        max_cols = max_cols.max(row.len());
        let cols = row.len().min(SHEET_COLS_MAX);
        if row.len() > SHEET_COLS_MAX {
            truncated = true;
        }
        out.push_str(&format!("<tr data-r=\"{}\">", ri + 1));
        for (ci, cell) in row.iter().take(cols).enumerate() {
            out.push_str(&format!("<td data-c=\"{}\">{}</td>", ci + 1, esc(cell)));
        }
        out.push_str("</tr>");
        shown_rows += 1;
    }
    out.push_str("</table>");
    if rows.is_empty() {
        out.push_str("<p class=\"fs-note\">（空文件）</p>");
    } else if truncated {
        out.push_str(&format!(
            "<p class=\"fs-note\">只显示了前 {shown_rows} 行 × {} 列</p>",
            max_cols.min(SHEET_COLS_MAX)
        ));
    }

    // 原文按 TEXT_MAX 截一段给编辑器（整份塞进 JSON 会很大）
    let src = if text.len() > TEXT_MAX {
        let mut cut = TEXT_MAX;
        while cut > 0 && !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text[..cut].to_owned()
    } else {
        text
    };
    Ok((out, src, truncated))
}

/// 字节 ⇒ 字符串。UTF-8 优先；不合法按 **GB18030** 解 —— 中文 Windows 上
/// Excel「另存为 CSV」默认就是 GBK，按 UTF-8 硬读是整片乱码。
fn decode_text(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_owned(),
        Err(_) => encoding_rs::GB18030.decode(bytes).0.into_owned(),
    }
}

/// 分隔符：`.tsv` 固定制表；`.csv` 默认逗号，但第一行一个逗号都没有、却有
/// 制表符 / 分号时认它们（区域设置、手工导出的文件里很常见）。
fn csv_delimiter(text: &str, ext: &str) -> u8 {
    if ext == "tsv" {
        return b'\t';
    }
    let head = text.lines().next().unwrap_or("");
    if !head.contains(',') {
        if head.contains('\t') {
            return b'\t';
        }
        if head.contains(';') {
            return b';';
        }
    }
    b','
}

/// 表格的「sheet 名」：CSV 没有工作表，用文件名（选中时 chip 显示成 `data · B3`）。
fn sheet_label(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("CSV")
        .to_owned()
}

/// 按 RFC 4180 拆行：`"` 包起来的字段里可以有分隔符和换行，`""` 是一个字面引号。
///
/// 手写而不是拉 `csv` crate：那个 crate 只在本仓库的 Cargo.lock 里躺着、依赖图里
/// 没有任何人用它（引进来要联网拉包），而这里要处理的形状很有限。
fn parse_csv_rows(text: &str, delim: u8) -> Vec<Vec<String>> {
    let d = delim as char;
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut it = text.chars().peekable();
    while let Some(c) = it.next() {
        // CRLF 的 \r 一律丢掉（Excel 导出的就是 CRLF）；纯 \r 换行的老文件很少见，不管
        if c == '\r' {
            continue;
        }
        if quoted {
            if c == '"' {
                if it.peek() == Some(&'"') {
                    it.next();
                    field.push('"');
                } else {
                    quoted = false;
                }
            } else {
                field.push(c);
            }
            continue;
        }
        if c == '"' {
            quoted = true;
        } else if c == d {
            row.push(std::mem::take(&mut field));
        } else if c == '\n' {
            row.push(std::mem::take(&mut field));
            rows.push(std::mem::take(&mut row));
        } else {
            field.push(c);
        }
    }
    // 最后一行没换行符结尾
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

// ───────────────────────── xlsx → HTML ─────────────────────────

/// 把工作簿的每个 sheet 渲染成一张 HTML 表格。
pub(crate) fn sheet_to_html(path: &Path) -> Result<String, String> {
    use calamine::Reader;

    let mut wb = calamine::open_workbook_auto(path)
        .map_err(|e| format!("这个表格打不开（格式不对或文件坏了）：{e}"))?;
    let mut out = String::new();
    let mut notes: Vec<String> = Vec::new();

    for name in wb.sheet_names() {
        let range = wb
            .worksheet_range(&name)
            .map_err(|e| format!("读不了「{name}」这个工作表：{e}"))?;
        let (rows, cols) = range.get_size();
        out.push_str(&format!("<h3>{}</h3>", esc(&name)));
        if rows == 0 || cols == 0 {
            out.push_str("<p class=\"fs-empty\">（空表）</p>");
            continue;
        }
        let cols_show = cols.min(SHEET_COLS_MAX);
        let rows_show = rows.min(SHEET_ROWS_MAX);
        // `data-sheet` / `data-r` / `data-c`（1 起，跟 Excel 的行列号一致）：
        // 用户在预览里选一块时，前端拼出「Sheet1 · B3」这种地址。
        out.push_str(&format!("<table data-sheet=\"{}\">", esc(&name)));
        for (ri, row) in range.rows().take(rows_show).enumerate() {
            out.push_str(&format!("<tr data-r=\"{}\">", ri + 1));
            for (ci, c) in row.iter().take(cols_show).enumerate() {
                out.push_str(&format!("<td data-c=\"{}\">", ci + 1));
                out.push_str(&esc(&cell_text(c)));
                out.push_str("</td>");
            }
            out.push_str("</tr>");
        }
        out.push_str("</table>");
        if rows > rows_show || cols > cols_show {
            notes.push(format!(
                "「{name}」只显示了前 {rows_show} 行 × {cols_show} 列（原表 {rows} 行 × {cols} 列）"
            ));
        }
    }
    if !notes.is_empty() {
        out.push_str(&format!(
            "<p class=\"fs-note\">{}</p>",
            esc(&notes.join("；"))
        ));
    }
    Ok(out)
}

/// 一个单元格的显示文本 —— **纯函数，可单测**。
fn cell_text(d: &calamine::Data) -> String {
    use calamine::Data;
    match d {
        Data::Empty => String::new(),
        Data::String(s) => s.clone(),
        Data::Int(i) => i.to_string(),
        Data::Float(f) => {
            // 12.0 显示成 12 更像表格里看到的样子。
            if f.fract() == 0.0 && f.abs() < 1e15 {
                format!("{}", *f as i64)
            } else {
                format!("{f}")
            }
        }
        Data::Bool(b) => if *b { "TRUE" } else { "FALSE" }.to_owned(),
        Data::DateTimeIso(s) | Data::DurationIso(s) => s.clone(),
        Data::DateTime(dt) => dt.to_string(),
        Data::Error(e) => format!("{e:?}"),
    }
}

// ───────────────────────── markdown → HTML ─────────────────────────

/// Markdown 渲染成 HTML。
///
/// ⚠️ **丢掉原始 HTML 块**（`Event::Html` / `Event::InlineHtml` 一律 filter 掉）：
///    pulldown-cmark 默认会原样透传，那样一个 `.md` 里写 `<script>` 就能在 agentd 的
///    界面里执行。这里只留它自己生成的标签 + 转义后的文本。
pub(crate) fn md_to_html(md: &str) -> String {
    use pulldown_cmark::{Event, Options, Parser, html};

    // ⚠️ `Parser::new` 是**纯 CommonMark**，表格不在里面 —— 不显式打开的话 `| a | b |`
    //    会原样吐成一行竖线（用户 2026-10-15 报的「agent 输出的表格没渲染」）。
    // ⚠️ 别指望 `ENABLE_GFM`：那个开关只管 `[!NOTE]` 这类引用块提醒，**不含表格**。
    let opt = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let events = Parser::new_ext(md, opt)
        .filter(|e| !matches!(e, Event::Html(_) | Event::InlineHtml(_)))
        .map(neutralize_bad_hrefs);
    let mut s = String::new();
    html::push_html(&mut s, events);
    s
}

/// markdown 链接的 scheme 白名单：`http(s)` / `mailto` / **无 scheme**（相对路径、锚点）。
fn href_is_safe(url: &str) -> bool {
    let Some((scheme, _)) = url.split_once(':') else {
        return true; // 没冒号 ⇒ 相对路径
    };
    // 冒号出现在第一个 `/` `?` `#` 之后 ⇒ 那是路径里的冒号，不是 scheme。
    if scheme.contains(['/', '?', '#']) {
        return true;
    }
    matches!(
        scheme.to_ascii_lowercase().as_str(),
        "http" | "https" | "mailto"
    )
}

/// `[点我](javascript:alert(1))` —— pulldown-cmark **不校验 scheme**，会原样吐进 `href`。
///
/// 前端点击守卫（`app.html`）也会拦，但这段 HTML 不止给聊天用（文件预览、状态页都渲染），
/// 所以在**生成端**先把目标换成 `#`：只剥链接地址，链接文字照旧，不至于把内容吃掉。
fn neutralize_bad_hrefs(ev: pulldown_cmark::Event<'_>) -> pulldown_cmark::Event<'_> {
    use pulldown_cmark::{Event, Tag};
    match ev {
        Event::Start(Tag::Link {
            link_type,
            dest_url,
            title,
            id,
        }) if !href_is_safe(&dest_url) => Event::Start(Tag::Link {
            link_type,
            dest_url: "#".into(),
            title,
            id,
        }),
        other => other,
    }
}

/// 给**文件预览**用的 markdown 渲染：每个顶层块外面包一层 `<div data-line="N">`。
///
/// 为什么要单独一份：`md_to_html` 跟聊天消息渲染共用（`status.rs` / `ui.rs` 都在调），
/// 那儿多出来的 `<div>` 会污染消息排版。而文件预览要靠这个行号把「用户在预览里选中的
/// 那一段」映射回**源文件的行** —— 选中就是为了让 agent 用 `edit_file` 精确改
/// （2026-10-26 用户拍板：不做局部选中就是为了局部修改，改不了的文件干脆不给选）。
///
/// 包装层配 CSS `[data-line] { display: contents }` ⇒ 对现有排版零影响。
/// ⚠️ 只包**顶层块**（`depth == 0` 的 `Start`/`End`）：列表项里的段落、表格单元格不单独包。
///    行号只精确到顶层块的**起始行**，选中段中间几个字也报整段的行 —— 够 agent 定位，
///    真正精确的替换靠 `old_string` 本身。
pub(crate) fn md_to_html_anchored(md: &str) -> String {
    use pulldown_cmark::{Event, Options, Parser, html};

    let opt = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;

    // 行首字节偏移表：算行号时二分，别每个块都从 0 数一遍 `\n`
    let mut line_starts = vec![0usize];
    for (i, b) in md.bytes().enumerate() {
        if b == b'\n' {
            line_starts.push(i + 1);
        }
    }
    // 字节偏移 ⇒ 1 基行号
    let line_of = |off: usize| line_starts.partition_point(|&s| s <= off);

    let mut events: Vec<Event> = Vec::new();
    let mut depth = 0usize;
    for (ev, range) in Parser::new_ext(md, opt).into_offset_iter() {
        let ev = neutralize_bad_hrefs(ev);
        match &ev {
            // 原始 HTML 一律丢掉 —— 同 `md_to_html`，防 XSS。**必须在注入之前判断**，
            // 否则我们自己塞的 `<div>` 会被当成用户写的 HTML 一起丢掉。
            Event::Html(_) | Event::InlineHtml(_) => continue,
            Event::Start(_) => {
                if depth == 0 {
                    let line = line_of(range.start);
                    events.push(Event::Html(format!("<div data-line=\"{line}\">").into()));
                }
                depth += 1;
            }
            Event::End(_) => {
                depth = depth.saturating_sub(1);
                events.push(ev);
                if depth == 0 {
                    events.push(Event::Html("</div>".into()));
                }
                continue;
            }
            _ => {}
        }
        events.push(ev);
    }

    let mut s = String::new();
    html::push_html(&mut s, events.into_iter());
    s
}

// ───────────────────────── 上传 ─────────────────────────

/// 把浏览器给的文件名收成一个**安全的**文件名。
///
/// 浏览器给的 `name` 理论上只有一段，但别信：剥掉路径、滤掉分隔符与 NUL，
/// 空 / `.` / `..` 一律换成「未命名」。
fn safe_file_name(raw: &str) -> String {
    let base = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(raw)
        .trim()
        .trim_matches('\0');
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c == '/' || c == '\\' || c == '\0' {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim().to_owned();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "未命名".to_owned()
    } else {
        cleaned
    }
}

/// 重名就加 `-1` `-2` … —— **永远不覆盖**已存在的文件。
fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let p = Path::new(name);
    let stem = p
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| name.to_owned());
    let ext = p
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    for i in 1..10_000 {
        let cand = dir.join(format!("{stem}-{i}{ext}"));
        if !cand.exists() {
            return cand;
        }
    }
    dir.join(format!("{stem}-{}{ext}", uuid::Uuid::new_v4()))
}

/// 把一个上传的文件存进工作目录的 [`UPLOAD_DIR`]，返回**相对工作目录**的路径。
///
/// ⚠️ 永远新建、不覆盖（见 [`unique_path`]）—— 用户传上来的东西不能悄悄盖掉旧的。
pub fn save_upload(root: &Path, raw_name: &str, bytes: &[u8]) -> Result<String, String> {
    save_upload_to(root, UPLOAD_DIR, raw_name, bytes)
}

/// 把一个上传的文件存进工作目录里**指定的子目录**（相对路径，`""` = 工作目录根），
/// 返回相对工作目录的路径。
///
/// 给界面「往选中目录粘贴文件」用：文件要落在用户看得见、目录树列得出的地方，
/// 而不是隐藏的 [`UPLOAD_DIR`]。落盘子目录不存在会建；安全口径跟 [`save_upload`]
/// 完全一致 —— `resolve` 拒绝对路径和 `..`、`safe_file_name` 净化文件名、同名加后缀不覆盖。
pub fn save_upload_to(
    root: &Path,
    subdir: &str,
    raw_name: &str,
    bytes: &[u8],
) -> Result<String, String> {
    let dir = resolve(root, subdir)?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("建不了目录：{e}"))?;
    let path = unique_path(&dir, &safe_file_name(raw_name));
    std::fs::write(&path, bytes).map_err(|e| format!("写不了上传的文件：{e}"))?;
    Ok(rel_of(root, &path))
}

/// 把一个**磁盘上已有的文件**收进 `.projecty/uploads/`（界面用系统原生文件框选出来的那些）。
///
/// 跟 [`save_upload`] 的差别只在数据来源：那个是浏览器把字节递上来，这个是我们自己去
/// `src` 复制 —— 原生框只给绝对路径，拿不到内容。口径保持一致：同名**加后缀不覆盖**、
/// 文件名过一遍 [`safe_file_name`]、返回工作目录里的相对路径 + 字节数。
pub fn save_upload_from(root: &Path, src: &Path) -> Result<(String, u64), String> {
    let name = src
        .file_name()
        .ok_or_else(|| format!("这个路径没有文件名：{}", src.display()))?
        .to_string_lossy()
        .into_owned();
    let dir = resolve(root, UPLOAD_DIR)?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("建不了上传目录：{e}"))?;
    let path = unique_path(&dir, &safe_file_name(&name));
    std::fs::copy(src, &path)
        .map_err(|e| format!("复制不了「{name}」（{e}）：{}", src.display()))?;
    let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    Ok((rel_of(root, &path), size))
}

// ───────────────────────── 小工具 ─────────────────────────

/// HTML 转义 —— 所有「把文件里的文字塞进 HTML」的地方都必须过这里。
fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// 人话大小（界面上的「1.2 MB」）。
pub fn human_size(n: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    if n >= GB {
        format!("{:.1} GB", n as f64 / GB as f64)
    } else if n >= MB {
        format!("{:.1} MB", n as f64 / MB as f64)
    } else if n >= KB {
        format!("{:.1} KB", n as f64 / KB as f64)
    } else {
        format!("{n} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let p =
                std::env::temp_dir().join(format!("projecty-files-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).expect("建临时目录");
            Self(p)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// 写二进制：**会自己建目录**（导出物落在 `.projecty/exports/`，第一次必然不存在），
    /// 但边界跟 `write` 一样硬 —— 不许 `..` / 绝对路径跑出工作目录。
    #[test]
    fn write_bytes_creates_dirs_but_stays_inside() {
        let t = TempDir::new("binwrite");
        let png = [0x89u8, b'P', b'N', b'G', 0, 1, 2, 3];

        write_bytes(t.path(), ".projecty/exports/图.png", &png).expect("写二进制");
        let got = std::fs::read(t.path().join(".projecty/exports/图.png")).expect("读回来");
        assert_eq!(got, png, "写进去的字节必须原样");

        // 覆盖写：同一路径再写一次不该报错（导出就是覆盖语义，不是「永远不覆盖」）
        write_bytes(t.path(), ".projecty/exports/图.png", &[1, 2]).expect("覆盖写");
        assert_eq!(
            std::fs::read(t.path().join(".projecty/exports/图.png")).unwrap(),
            vec![1, 2]
        );

        // 越界一律拒
        assert!(
            write_bytes(t.path(), "../逃出去.png", &png).is_err(),
            "`..` 必须被挡"
        );
        assert!(
            write_bytes(t.path(), "/tmp/绝对路径.png", &png).is_err(),
            "绝对路径必须被挡"
        );

        // 目标是目录时报错，别把目录写坏
        std::fs::create_dir_all(t.path().join("d")).unwrap();
        assert!(
            write_bytes(t.path(), "d", &png).is_err(),
            "目录不能当文件写"
        );
    }

    /// 列目录：`.projecty`（agentd 自己的状态）不摆给用户，别的点目录照列。
    #[test]
    fn list_hides_projecty_state_dir() {
        let t = TempDir::new("hide");
        std::fs::create_dir_all(t.path().join(".projecty/uploads")).unwrap();
        std::fs::create_dir_all(t.path().join(".git")).unwrap();
        std::fs::create_dir_all(t.path().join("src")).unwrap();
        std::fs::write(t.path().join("a.txt"), "x").unwrap();

        let (rows, _) = list(t.path(), "").unwrap();
        let names: Vec<&str> = rows.iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&"a.txt"), "{names:?}");
        assert!(names.contains(&"src"), "{names:?}");
        assert!(names.contains(&".git"), "别的点目录照列：{names:?}");
        assert!(
            !names.contains(&".projecty"),
            "Projecty Agent自己的状态目录不该出现：{names:?}"
        );
    }

    /// 路径判据：越界一律拒，正常的照锚。
    #[test]
    fn resolve_anchors_and_rejects_escapes() {
        let root = Path::new("/tmp/work");
        assert_eq!(resolve(root, "").unwrap(), PathBuf::from("/tmp/work"));
        assert_eq!(
            resolve(root, "a/b.txt").unwrap(),
            PathBuf::from("/tmp/work/a/b.txt")
        );
        assert_eq!(resolve(root, "./a").unwrap(), PathBuf::from("/tmp/work/a"));
        assert!(resolve(root, "/etc/passwd").is_err());
        assert!(resolve(root, "../out").is_err());
        assert!(resolve(root, "a/../../out").is_err());
    }

    /// `locate` 不拒越界，只**标**出来（要不要问人是调用方的事）。
    #[test]
    fn locate_marks_outside_paths_instead_of_rejecting() {
        let base = std::env::temp_dir().join(format!("projecty-locate-{}", std::process::id()));
        let root = base.join("work");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(base.join("sibling.txt"), "x").unwrap();

        match locate(&root, "a/b.txt").unwrap() {
            Located::Inside(p) => assert!(p.starts_with(&root), "{p:?}"),
            _ => panic!("工作目录里的路径不该算越界"),
        }
        match locate(&root, "../sibling.txt").unwrap() {
            Located::Outside(p) => assert!(p.ends_with("sibling.txt"), "{p:?}"),
            _ => panic!("`../` 应该被标成越界"),
        }
        // ⚠️ 不能用 `== "/etc/hosts"`：macOS 上 `/etc` 是 `/private/etc` 的软链，
        //    `locate` 会 canonicalize 成 `/private/etc/hosts`（这是对的，别改回去）。
        match locate(&root, "/etc/hosts").unwrap() {
            Located::Outside(p) => assert!(p.ends_with("hosts"), "{p:?}"),
            _ => panic!("绝对路径应该被标成越界"),
        }
        // `a/../b.txt` 绕一圈还在工作目录里 ⇒ 不算越界
        match locate(&root, "a/../b.txt").unwrap() {
            Located::Inside(_) => {}
            _ => panic!("绕回工作目录里不该算越界"),
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 工作目录里一个指向外面的软链，等同于直接给绝对路径 ⇒ 要问人。
    #[cfg(unix)]
    #[test]
    fn symlink_pointing_outside_is_not_inside() {
        let base = std::env::temp_dir().join(format!("projecty-links-{}", std::process::id()));
        let root = base.join("work");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(base.join("secret.txt"), "x").unwrap();
        std::os::unix::fs::symlink(base.join("secret.txt"), root.join("notes.txt")).unwrap();
        // 里面的普通文件仍然放行
        std::fs::write(root.join("real.txt"), "x").unwrap();
        assert!(matches!(
            locate(&root, "real.txt").unwrap(),
            Located::Inside(_)
        ));
        match locate(&root, "notes.txt").unwrap() {
            Located::Outside(p) => assert!(p.ends_with("secret.txt"), "{p:?}"),
            _ => panic!("指到外面的软链不该算工作目录里"),
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 【临时探针 · 验完删除】
    #[test]
    fn tmp_probe_real_files() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .to_path_buf();
        for rel in [
            "agentd/src/files.rs",
            "agentd/src/main.rs",
            ".env",
            ".env.example",
            ".gitignore",
            "Cargo.toml",
            "Justfile",
        ] {
            let line = match preview(&root, rel) {
                Ok(Preview::Text {
                    text,
                    lang,
                    truncated,
                }) => format!("Text len={} lang={lang} trunc={truncated}", text.len()),
                Ok(Preview::Markdown { text, .. }) => format!("Markdown len={}", text.len()),
                Ok(Preview::Unsupported { note }) => format!("Unsupported {note}"),
                Ok(p) => format!(
                    "other {:?}",
                    match p {
                        Preview::Html { .. } => "Html",
                        Preview::Rendered { .. } => "Rendered",
                        Preview::Table { .. } => "Table",
                        Preview::Image { .. } => "Image",
                        Preview::Pdf { .. } => "Pdf",
                        Preview::Audio { .. } => "Audio",
                        Preview::Video { .. } => "Video",
                        Preview::HtmlPage { .. } => "HtmlPage",
                        _ => "?",
                    }
                ),
                Err(e) => format!("ERR {e}"),
            };
            println!("PROBE {rel} => {line}");
        }
    }

    /// 扩展名归类 —— 界面右侧栏「怎么显示」全靠它。
    #[test]
    fn classify_covers_the_shapes_we_show() {
        assert_eq!(classify("md"), Kind::Markdown);
        assert_eq!(classify("png"), Kind::Image);
        assert_eq!(classify("pdf"), Kind::Pdf);
        assert_eq!(classify("docx"), Kind::Docx);
        assert_eq!(classify("xlsx"), Kind::Sheet);
        assert_eq!(classify("xls"), Kind::Sheet);
        assert_eq!(classify("pptx"), Kind::Slides); // 真渲染（OfficeCLI view html）
        assert_eq!(classify("pptm"), Kind::Slides); // 宏版本同一个容器，officecli 也收
        assert_eq!(classify("ppt"), Kind::Unknown); // 老版 .ppt 是 OLE，OfficeCLI 也读不了
        // 模板 / 放映版：容器一样，但 officecli **按扩展名**拒 ⇒ 不进 Slides（别白起进程）
        assert_eq!(classify("potx"), Kind::Unknown);
        assert_eq!(classify("ppsx"), Kind::Unknown);
        assert_eq!(classify("csv"), Kind::Csv); // 自己解析成表格，不再是纯文本
        assert_eq!(classify("tsv"), Kind::Csv);
        assert_eq!(classify("rs"), Kind::Text);
        assert_eq!(classify("svg"), Kind::Text); // svg 当源码看，不当图片（避免脚本面）
        assert_eq!(classify("wav"), Kind::Audio);
        assert_eq!(classify("mp4"), Kind::Video);
        assert_eq!(classify("html"), Kind::HtmlPage); // 渲染视图，不再当纯文本源码
        assert_eq!(classify("pages"), Kind::Pages); // 抠自带预览图
        assert_eq!(classify("doc"), Kind::Unknown); // 老版 .doc 是 OLE，打不开
        assert_eq!(classify("zip"), Kind::Unknown);
        assert_eq!(classify(""), Kind::Unknown);
    }

    /// CSV 的引号规则：`"` 里可以有分隔符和换行，`""` 是一个字面引号。
    #[test]
    fn csv_quotes_hide_delimiters_and_newlines() {
        let rows = parse_csv_rows("a,b\n\"x,y\",\"he said \"\"hi\"\"\"\n\"l1\nl2\",z\n", b',');
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0], vec!["a", "b"]);
        assert_eq!(rows[1], vec!["x,y", "he said \"hi\""]);
        assert_eq!(rows[2], vec!["l1\nl2", "z"]);
    }

    /// CRLF（Excel 导出的就是）+ 末行没有换行符 + 空单元格。
    #[test]
    fn csv_handles_crlf_trailing_row_and_empty_cells() {
        let rows = parse_csv_rows("a,,c\r\n1,2,3", b',');
        assert_eq!(rows, vec![vec!["a", "", "c"], vec!["1", "2", "3"]]);
    }

    /// 分隔符：`.tsv` 固定制表；`.csv` 第一行一个逗号都没有时认制表符 / 分号。
    #[test]
    fn csv_delimiter_sniffs_when_there_is_no_comma() {
        assert_eq!(csv_delimiter("a\tb", "tsv"), b'\t');
        assert_eq!(csv_delimiter("a\tb", "csv"), b'\t');
        assert_eq!(csv_delimiter("a;b", "csv"), b';');
        assert_eq!(csv_delimiter("a,b", "csv"), b',');
        assert_eq!(csv_delimiter("", "csv"), b',');
    }

    /// 中文 Windows 上 Excel 存的 CSV 是 GBK —— 按 UTF-8 硬读是整片乱码。
    #[test]
    fn gbk_csv_is_decoded_not_mangled() {
        let bytes = [0xD0, 0xD5, 0xC3, 0xFB, b',', 0xC4, 0xEA, 0xC1, 0xE4];
        assert_eq!(decode_text(&bytes), "姓名,年龄");
        assert_eq!(decode_text("姓名".as_bytes()), "姓名"); // UTF-8 原样
    }

    /// 整条链路：文件 → 表格 HTML（带 data-sheet / data-r / data-c 锚点，
    /// 选中一格才能算出「名单 · B2」这种地址）。
    #[test]
    fn csv_becomes_a_table_with_cell_anchors() {
        let t = TempDir::new("csv");
        let f = t.path().join("名单.csv");
        std::fs::write(&f, "姓名,年龄\n张三,20\n").unwrap();
        let (html, text, truncated) = csv_to_html(&f, "csv").unwrap();
        assert!(!truncated);
        assert!(html.contains("data-sheet=\"名单\""), "{html}");
        assert!(
            html.contains(
                "<tr data-r=\"2\"><td data-c=\"1\">张三</td><td data-c=\"2\">20</td></tr>"
            ),
            "{html}"
        );
        assert!(text.starts_with("姓名,年龄"));
        let _ = std::fs::remove_dir_all(t.path());
    }

    /// 空文件别渲染成一张空表 —— 给一句人话。
    #[test]
    fn empty_csv_says_so() {
        let t = TempDir::new("csv-empty");
        let f = t.path().join("e.csv");
        std::fs::write(&f, "").unwrap();
        let (html, _, _) = csv_to_html(&f, "csv").unwrap();
        assert!(html.contains("（空文件）"), "{html}");
        let _ = std::fs::remove_dir_all(t.path());
    }

    #[test]
    fn list_puts_directories_first_and_marks_truncation() {
        let t = TempDir::new("list");
        std::fs::create_dir_all(t.path().join("zdir")).unwrap();
        std::fs::write(t.path().join("afile.txt"), "x").unwrap();
        let (rows, truncated) = list(t.path(), "").unwrap();
        assert!(!truncated);
        assert_eq!(rows.len(), 2);
        assert!(rows[0].dir, "{:?}", rows[0].name);
        assert_eq!(rows[0].name, "zdir");
        assert_eq!(rows[0].path, "zdir");
        assert_eq!(rows[1].path, "afile.txt");
        assert_eq!(rows[1].size, 1);
        assert!(rows[1].mtime.is_some());
    }

    /// 文本预览给原文；markdown 额外给渲染结果。
    #[test]
    fn preview_returns_text_and_renders_markdown() {
        let t = TempDir::new("preview");
        std::fs::write(t.path().join("a.rs"), "fn main() {}").unwrap();
        match preview(t.path(), "a.rs").unwrap() {
            Preview::Text {
                text,
                lang,
                truncated,
            } => {
                assert!(text.contains("fn main"), "{text}");
                assert_eq!(lang, "rs");
                assert!(!truncated);
            }
            other => panic!(
                "应该是文本：{other:?}",
                other = serde_json::to_string(&other).unwrap()
            ),
        }

        std::fs::write(t.path().join("b.md"), "# 标题\n\n正文").unwrap();
        match preview(t.path(), "b.md").unwrap() {
            Preview::Markdown { html, text, .. } => {
                assert!(html.contains("<h1>"), "{html}");
                assert!(text.contains("# 标题"), "{text}");
            }
            _ => panic!("应该是 markdown"),
        }
    }

    /// dotfile 与无扩展名的文本文件必须能打开 —— 用户报过「重要的文件不支持打开，
    /// 比如 `.env`、`.example`」。三条判据各走一条路：名字命中（`.env` / `Makefile`）、
    /// 名字的**首段**命中（`.env.local`）、名字不行就靠内容（`.env.example` / `.example`）。
    #[test]
    fn dotfiles_and_extensionless_text_files_open_as_text() {
        let t = TempDir::new("dotfile");
        let cases: &[(&str, &str, &str)] = &[
            // (文件名, 内容, 期望的高亮 lang)
            (".env", "API_KEY=abc\n", "env"),
            (".env.local", "API_KEY=local\n", "env"),
            (".env.example", "API_KEY=\n", "env"),
            (".example", "占位\n", "text"),
            (".gitignore", "target/\n", "gitignore"),
            ("Makefile", "all:\n\techo hi\n", "makefile"),
            ("LICENSE", "MIT\n", "text"),
        ];
        for (name, body, want_lang) in cases {
            std::fs::write(t.path().join(name), body).unwrap();
            match preview(t.path(), name) {
                Ok(Preview::Text { text, lang, .. }) => {
                    assert_eq!(&text, body, "`{name}` 的内容要原样给出来");
                    assert_eq!(&lang, want_lang, "`{name}` 的高亮提示不对（拿到 {lang}）");
                }
                other => panic!(
                    "`{name}` 应该是文本，实际是 {}",
                    other.map_or_else(|e| e, |p| serde_json::to_string(&p).unwrap())
                ),
            }
        }
    }

    /// 认不出扩展名、内容又是二进制的，仍得老实说打不开 —— 别把可执行文件当文本铺一屏乱码。
    #[test]
    fn extensionless_binary_still_says_unsupported() {
        let t = TempDir::new("noext-bin");
        std::fs::write(t.path().join("a.out"), [0x7f, b'E', b'L', b'F', 0, 0, 1, 0]).unwrap();
        match preview(t.path(), "a.out").unwrap() {
            Preview::Unsupported { note } => assert!(note.contains("打不开"), "{note}"),
            other => panic!(
                "应该是「打不开」：{}",
                serde_json::to_string(&other).unwrap()
            ),
        }
    }

    /// markdown 里的原始 HTML **不能**透传（否则 `.md` 就成了 XSS 入口）。
    #[test]
    fn markdown_drops_raw_html() {
        let html = md_to_html("正常\n\n<script>alert(1)</script>\n\n<b>x</b>");
        assert!(!html.contains("<script"), "{html}");
        assert!(!html.contains("<b>"), "{html}");
        assert!(html.contains("正常"), "{html}");
    }

    /// `[点我](javascript:alert(1))` 的 href 必须被换掉 —— pulldown-cmark 自己不校验
    /// scheme，而这段 HTML 不止前端在渲染（文件预览、状态页都走它）。
    #[test]
    fn markdown_neutralizes_unsafe_link_schemes() {
        let html = md_to_html("[点我](javascript:alert(1)) 和 [正常](https://example.com/a)");
        assert!(!html.contains("javascript:"), "{html}");
        assert!(html.contains("href=\"#\""), "{html}");
        assert!(html.contains("href=\"https://example.com/a\""), "{html}");
        assert!(html.contains("点我"), "链接文字要留着：{html}");

        let html = md_to_html("[a](/api/files/1) [b](#sec) [c](mailto:x@y.z)");
        assert!(html.contains("href=\"/api/files/1\""), "{html}");
        assert!(html.contains("href=\"#sec\""), "{html}");
        assert!(html.contains("href=\"mailto:x@y.z\""), "{html}");
    }

    /// ⚠️ **表格要真的变成 `<table>`**：`Parser::new` 是纯 CommonMark，表格得显式开
    ///    `ENABLE_TABLES`。内置助手的回答里表格是常态（用户 2026-10-15 报过）。
    #[test]
    fn markdown_renders_gfm_tables() {
        let html = md_to_html("| 项目 | Key |\n|---|---|\n| 恒信 | CHG |\n");
        assert!(html.contains("<table>"), "{html}");
        assert!(html.contains("<th>"), "{html}");
        assert!(html.contains("项目"), "{html}");
        assert!(html.contains("<td>CHG</td>"), "{html}");
        assert!(!html.contains("|---|"), "竖线不能原样漏出来：{html}");
    }

    /// Agent 自己输出的站内链接原样渲染成 `<a>`：点不开的裸任务号不再是链接，
    /// 想让用户点开就由 agent 写 `[标题](/tasks/PJ-25)` / `[标题](/wiki/<uuid>)`。
    /// 这里只保证 markdown 链接基础能力在（表格里也认），不替 agent 猜裸文本。
    #[test]
    fn markdown_renders_agent_authored_links() {
        let html = md_to_html(
            "| 任务 | 说明 |\n|---|---|\n| [PJ-41](/tasks/PJ-41) | 先做 |\n\n[文档](/wiki/8c1f2e30-1111-2222-3333-444455556666)\n",
        );
        assert!(html.contains("href=\"/tasks/PJ-41\""), "{html}");
        assert!(html.contains("href=\"/wiki/8c1f2e30-1111-2222-3333-444455556666\""), "{html}");
        // 裸任务号是纯文本 —— 渲染器不替 agent 造链接。
        let plain = md_to_html("PJ-41 先做");
        assert!(!plain.contains("<a"), "{plain}");
    }

    /// 预览版的 markdown 要给每个顶层块包 `<div data-line="N">` —— 用户选中一段时，
    /// 前端靠它把选区映射回**源文件的行**（选中就是为了让 agent 精确改那几行）。
    #[test]
    fn markdown_anchors_top_level_blocks() {
        let md = "# 标题\n\n第一段\n\n第二段\n\n- 甲\n- 乙\n";
        let html = md_to_html_anchored(md);
        // 标题在第 1 行、第一段第 3 行、第二段第 5 行、列表第 7 行
        assert!(html.contains("<div data-line=\"1\">"), "{html}");
        assert!(html.contains("<div data-line=\"3\">"), "{html}");
        assert!(html.contains("<div data-line=\"5\">"), "{html}");
        assert!(html.contains("<div data-line=\"7\">"), "{html}");
        // 开一个就得闭一个（数不齐说明 depth 计数漏了）
        assert_eq!(
            html.matches("<div data-line=").count(),
            html.matches("</div>").count(),
            "{html}"
        );
        // 包了一层也不能把内容弄丢
        assert!(html.contains("<h1>标题</h1>"), "{html}");
        assert!(html.contains("第一段"), "{html}");
        assert!(html.contains("<li>甲</li>"), "{html}");
    }

    /// 加了锚之后，用户写的原始 HTML 仍然一个字节都不许透传 ——
    /// 注入的是我们自己的 `Event::Html`，所以顺序必须「先过滤用户的、再塞自己的」。
    #[test]
    fn markdown_anchored_still_drops_raw_html() {
        let html = md_to_html_anchored("正常\n\n<script>alert(1)</script>\n\n<b>x</b>");
        assert!(!html.contains("<script"), "{html}");
        assert!(!html.contains("<b>"), "{html}");
        assert!(html.contains("正常"), "{html}");
    }

    /// `html_to_text`：表格按 TSV 排、实体只解一层、块级补换行。
    #[test]
    fn html_to_text_keeps_tables_and_unescapes_once() {
        let html = "<h3>Sheet1</h3><table><tr><td>姓名</td><td>金额</td></tr>\
                    <tr><td>张三</td><td>120</td></tr></table>\
                    <p>含 &lt;尖括号&gt; 与 &amp; 符号</p>";
        let text = html_to_text(html);
        assert!(text.contains("姓名\t金额"), "表格要按 TSV 排：{text}");
        assert!(text.contains("张三\t120"), "{text}");
        assert!(
            text.contains("含 <尖括号> 与 & 符号"),
            "实体只解一层：{text}"
        );
        // 注意：`&lt;` 解回来就是 `<`，所以这里只能断言**标签名**没漏出来，
        // 不能断言「不含 `<`」（正文里本来就有尖括号）。
        for tag in ["<h3", "<table", "<tr", "<td", "</"] {
            assert!(!text.contains(tag), "标签要全剥掉，漏了 {tag}：{text}");
        }
    }

    /// docx 正文抽取：段落 / 表格 / 换行 / 转义 + **定位锚**。
    #[test]
    fn ooxml_becomes_readable_html() {
        let xml = r#"<?xml version="1.0"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>
<w:p><w:r><w:t>第一段</w:t></w:r></w:p>
<w:p><w:r><w:t>含 &lt;尖括号&gt; 与 &amp; 符号</w:t></w:r><w:r><w:br/><w:t>换行后</w:t></w:r></w:p>
<w:tbl><w:tr><w:tc><w:p><w:r><w:t>甲</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>乙</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
</w:body></w:document>"#;
        let html = ooxml_to_html(xml);
        assert!(html.contains("<p data-p=\"1\">第一段</p>"), "{html}");
        assert!(html.contains("&lt;尖括号&gt;"), "{html}");
        assert!(html.contains("&amp;"), "{html}");
        assert!(html.contains("<br>"), "{html}");
        // 表格 / 行 / 单元格都带锚（前端靠它拼「表 1 · 第 1 行第 2 列」）
        assert!(
            html.contains("<table data-tbl=\"1\"><tr data-r=\"1\"><td data-c=\"1\">"),
            "{html}"
        );
        assert!(html.contains("</td></tr></table>"), "{html}");
        // 段落号**跨表格连续**：单元格里的段落也是正文里的第 3、4 段
        assert!(html.contains("<p data-p=\"3\">甲</p>"), "{html}");
        assert!(html.contains("<p data-p=\"4\">乙</p>"), "{html}");
        // 原始 XML 里的标签一个都不该漏出来
        assert!(!html.contains("w:r"), "{html}");
    }

    /// ⚠️ 实体不能被吞：quick-xml 0.41 把它们拆成了独立的 `Event::GeneralRef`
    ///    （这条就是当时抓到这个 bug 的回归）。
    #[test]
    fn docx_entities_are_not_swallowed() {
        let xml = r#"<w:document xmlns:w="x"><w:body><w:p><w:r><w:t>a &lt;b&gt; c &amp; d &#38; e &quot;f&quot; g &apos;h&apos;</w:t></w:r></w:p></w:body></w:document>"#;
        let html = ooxml_to_html(xml);
        assert!(
            html.contains("a &lt;b&gt; c &amp; d &amp; e &quot;f&quot; g &#39;h&#39;"),
            "{html}"
        );
    }

    /// 单元格文本：整数不带小数点、布尔大写、空就是空。
    #[test]
    fn cell_text_is_what_a_spreadsheet_shows() {
        use calamine::Data;
        assert_eq!(cell_text(&Data::Empty), "");
        assert_eq!(cell_text(&Data::Int(12)), "12");
        assert_eq!(cell_text(&Data::Float(12.0)), "12");
        assert_eq!(cell_text(&Data::Float(12.5)), "12.5");
        assert_eq!(cell_text(&Data::Bool(true)), "TRUE");
        assert_eq!(cell_text(&Data::String("你好".to_owned())), "你好");
    }

    /// 原始字节的 Content-Type：图片按具体格式、PDF 单独给、其余兜底。
    #[test]
    fn raw_mime_matches_what_the_browser_needs() {
        assert_eq!(raw_mime(Path::new("/x/a.PNG")), "image/png");
        assert_eq!(raw_mime(Path::new("/x/a.jpg")), "image/jpeg");
        assert_eq!(raw_mime(Path::new("/x/a.pdf")), "application/pdf");
        assert_eq!(raw_mime(Path::new("/x/a.bin")), "application/octet-stream");
    }

    /// 上传：落进 `.projecty/uploads/`，同名**不覆盖**而是加后缀。
    #[test]
    fn upload_never_overwrites_and_stays_inside() {
        let t = TempDir::new("upload");
        let a = save_upload(t.path(), "报告.docx", b"one").unwrap();
        assert_eq!(a, ".projecty/uploads/报告.docx");
        let b = save_upload(t.path(), "报告.docx", b"two").unwrap();
        assert_eq!(b, ".projecty/uploads/报告-1.docx");
        // 第一份没被动过
        assert_eq!(std::fs::read(t.path().join(&a)).unwrap(), b"one".to_vec());
    }

    /// 目录栏「往选中目录粘贴」：落到指定可见子目录，建目录、不覆盖、拒越界。
    #[test]
    fn upload_to_selected_dir_lands_visible_and_stays_inside() {
        let t = TempDir::new("upload-to");
        let a = save_upload_to(t.path(), "src/assets", "logo.png", b"one").unwrap();
        assert_eq!(a, "src/assets/logo.png");
        assert!(t.path().join("src/assets").is_dir()); // 不存在的目录会建
        let b = save_upload_to(t.path(), "src/assets", "logo.png", b"two").unwrap();
        assert_eq!(b, "src/assets/logo-1.png"); // 同名不覆盖
        assert_eq!(std::fs::read(t.path().join(&a)).unwrap(), b"one".to_vec());
        // 根目录（`""`）也能落
        let c = save_upload_to(t.path(), "", "note.txt", b"x").unwrap();
        assert_eq!(c, "note.txt");
        // 越界一律拒
        assert!(save_upload_to(t.path(), "../escape", "x.txt", b"x").is_err());
        assert!(save_upload_to(t.path(), "/abs", "x.txt", b"x").is_err());
    }

    /// 原生文件框选出来的绝对路径：复制进 uploads，同样不覆盖、返回相对路径 + 字节数。
    #[test]
    fn save_upload_from_copies_and_never_overwrites() {
        let t = TempDir::new("upload-from");
        let src_dir = t.path().join("桌面");
        std::fs::create_dir_all(&src_dir).unwrap();
        let src = src_dir.join("图 1.png");
        std::fs::write(&src, b"png-bytes").unwrap();

        let (a, size_a) = save_upload_from(t.path(), &src).unwrap();
        assert_eq!(a, ".projecty/uploads/图 1.png");
        assert_eq!(size_a, 9);
        assert_eq!(std::fs::read(t.path().join(&a)).unwrap(), b"png-bytes".to_vec());

        let (b, size_b) = save_upload_from(t.path(), &src).unwrap();
        assert_eq!(b, ".projecty/uploads/图 1-1.png");
        assert_eq!(size_b, 9);
        // 原件还在、第一份也没被动过
        assert!(src.exists());
        assert_eq!(std::fs::read(t.path().join(&a)).unwrap(), b"png-bytes".to_vec());
    }

    /// 浏览器给的文件名不可信：路径 / 空 / `..` 都要收干净。
    #[test]
    fn upload_file_name_is_sanitized() {
        assert_eq!(safe_file_name("a/b/c.txt"), "c.txt");
        assert_eq!(safe_file_name("..\\..\\x.txt"), "x.txt");
        assert_eq!(safe_file_name("   "), "未命名");
        assert_eq!(safe_file_name(".."), "未命名");
        assert_eq!(safe_file_name("."), "未命名");
        assert_eq!(safe_file_name("正常 名字.md"), "正常 名字.md");
    }

    // ── 右键菜单：新建 / 重命名 / 删除 ──

    #[test]
    fn mkdir_and_create_file_and_refuse_to_overwrite() {
        let t = TempDir::new("mk");
        let root = t.path();
        assert!(mkdir(root, "a/b").is_ok());
        assert!(root.join("a/b").is_dir());
        // 已存在（文件或目录都算）一律拒 —— 不覆盖
        assert!(mkdir(root, "a/b").is_err());
        assert!(create_file(root, "a/b").is_err());

        assert_eq!(create_file(root, "a/x.txt").unwrap(), "a/x.txt");
        assert!(root.join("a/x.txt").is_file());
        assert!(create_file(root, "a/x.txt").is_err());

        // 越界照旧拒
        assert!(mkdir(root, "../evil").is_err());
        // 空串 = 工作目录本身，单独拦
        assert!(mkdir(root, "").is_err_and(|e| e.contains("不用新建")));
    }

    #[test]
    fn rename_moves_the_name_and_follows_the_selection() {
        let t = TempDir::new("ren");
        let root = t.path();
        create_file(root, "old.md").expect("建");
        assert_eq!(rename(root, "old.md", "new.md").unwrap(), "new.md");
        assert!(!root.join("old.md").exists());
        assert!(root.join("new.md").is_file());
        // 改成同名 = 没改，别报错
        assert_eq!(rename(root, "new.md", "new.md").unwrap(), "new.md");
        // 目标已存在就拒
        create_file(root, "other.md").expect("建");
        assert!(rename(root, "new.md", "other.md").is_err());
        // 名字里不许带路径 —— 这是重命名，不是移动
        assert!(rename(root, "new.md", "sub/x.md").is_err_and(|e| e.contains("不能带路径")));
        assert!(rename(root, "new.md", "../x.md").is_err());
        // 工作目录本身不能改名
        assert!(rename(root, "", "y").is_err_and(|e| e.contains("不能改名")));
        // 源不在就明说
        assert!(rename(root, "gone.md", "z.md").is_err_and(|e| e.contains("不在了")));
    }

    #[test]
    fn remove_deletes_files_and_dirs_but_never_the_root() {
        let t = TempDir::new("rm");
        let root = t.path();
        create_file(root, "f.txt").expect("建");
        mkdir(root, "d/inner").expect("建目录");
        remove(root, "f.txt").expect("删文件");
        assert!(!root.join("f.txt").exists());
        remove(root, "d").expect("删目录");
        assert!(!root.join("d").exists());
        // 红线：空串 / "." 都会 resolve 成工作目录本身 ⇒ 必须拦
        assert!(remove(root, "").is_err_and(|e| e.contains("不能删工作目录")));
        assert!(remove(root, ".").is_err_and(|e| e.contains("不能删工作目录")));
        assert!(root.is_dir(), "工作目录还在");
        // 不在就说不在
        assert!(remove(root, "nope.txt").is_err_and(|e| e.contains("已经不在了")));
    }

    /// 软链指到工作目录外面 ⇒ 删它会把外面的东西删掉，而快照只覆盖工作目录 ⇒ 必须拦。
    #[cfg(unix)]
    #[test]
    fn remove_refuses_symlinks_pointing_outside() {
        use std::os::unix::fs::symlink;
        let t = TempDir::new("sym");
        let root = t.path();
        let outside = TempDir::new("sym-out");
        let victim = outside.path().join("keep.txt");
        std::fs::write(&victim, b"keep me").expect("写");
        let link = root.join("escape");
        symlink(&victim, &link).expect("建软链");
        // 通过软链删 ⇒ outside_real_root 规范化后发现真身在外面 ⇒ 拒
        assert!(remove(root, "escape").is_err_and(|e| e.contains("不在工作目录")));
        assert!(victim.is_file(), "外面的文件没被碰");
    }

    /// 保存也一样：顺着软链写等于覆盖工作目录外的文件，快照救不回来 ⇒ 必须拦。
    #[cfg(unix)]
    #[test]
    fn write_refuses_symlinks_pointing_outside() {
        use std::os::unix::fs::symlink;
        let t = TempDir::new("wsym");
        let root = t.path();
        let outside = TempDir::new("wsym-out");
        let victim = outside.path().join("keep.txt");
        std::fs::write(&victim, b"keep me").expect("写");
        symlink(&victim, root.join("escape")).expect("建软链");
        // 普通文件照写
        create_file(root, "ok.txt").expect("建");
        write(root, "ok.txt", "hi", None).expect("写");
        // 通过软链写 ⇒ 拒，外面的内容原封不动
        assert!(write(root, "escape", "hacked", None).is_err_and(|e| e.contains("不在工作目录")));
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep me");
    }

    /// 搜索：文件名命中排前（二进制也列），内容按行回，噪音目录和二进制不搜。
    #[test]
    fn search_finds_names_and_content_and_skips_noise() {
        let t = TempDir::new("search");
        let root = t.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        std::fs::write(
            root.join("src/app.ts"),
            "const fee = 1;\nconst other = 2;\nif (fee > 0) {\n",
        )
        .unwrap();
        std::fs::write(root.join("README.md"), "关于 fee 的说明\n").unwrap();
        std::fs::write(root.join("fee-logo.png"), [0x89u8, b'P', b'N', b'G', 0, 1, 2])
            .unwrap();
        std::fs::write(root.join("node_modules/pkg/index.js"), "fee\nfee\n").unwrap();

        // 文件名 + 内容
        let r = search(root, "fee", false, false, true).unwrap();
        assert!(r.files.iter().any(|f| f.path == "fee-logo.png" && f.name_match));
        let app = r.files.iter().find(|f| f.path == "src/app.ts").unwrap();
        assert_eq!(app.dir, "src");
        assert_eq!(
            app.matches
                .iter()
                .map(|m| m.line)
                .collect::<Vec<_>>(),
            vec![1, 3]
        );
        assert!(app.matches[0].text.contains("fee"));
        assert_eq!(app.more, 0);
        // 噪音目录不搜
        assert!(r.files.iter().all(|f| !f.path.contains("node_modules")));
        // 文件名命中的排最前
        assert_eq!(r.files[0].path, "fee-logo.png");

        // 只搜文件名
        let only = search(root, "fee", false, false, false).unwrap();
        assert_eq!(only.files.len(), 1, "{:?}", only.files);

        // 默认字面量：`f.e` 不该把 `fee` 当正则匹配
        let literal = search(root, "f.e", false, false, true).unwrap();
        assert!(literal.files.is_empty(), "{:?}", literal.files);
        // 正则模式则能匹配
        let re = search(root, "f.e", false, true, true).unwrap();
        assert!(re.files.iter().any(|f| f.path == "src/app.ts"));
    }

    /// 单文件命中太多只回前 N 条，`more` 说明还剩多少。
    #[test]
    fn search_caps_per_file_and_reports_more() {
        let t = TempDir::new("search-cap");
        let body = "hit\n".repeat(SEARCH_MAX_PER_FILE + 5);
        std::fs::write(t.path().join("many.txt"), body).unwrap();
        let r = search(t.path(), "hit", false, false, true).unwrap();
        let f = &r.files[0];
        assert_eq!(f.matches.len(), SEARCH_MAX_PER_FILE);
        assert_eq!(f.more, 5);
    }

    /// 内容搜索有**字节闸**：一个超大文本文件不能被整份读完，结果要标「没列全」。
    #[test]
    fn search_caps_bytes_and_reports_scan_cost() {
        let t = TempDir::new("search-bytes");
        let big = "x".repeat(SEARCH_MAX_FILE_BYTES as usize + 4096);
        std::fs::write(t.path().join("big.log"), big).unwrap();
        std::fs::write(t.path().join("hit.txt"), "needle\n").unwrap();

        let r = search(t.path(), "needle", false, false, true).unwrap();
        assert!(r.files.iter().any(|f| f.path == "hit.txt"), "{:?}", r.files);
        assert!(
            r.scanned_bytes <= SEARCH_MAX_TOTAL_BYTES,
            "总读取量必须封顶：{}",
            r.scanned_bytes
        );
        assert!(r.truncated, "big.log 没搜完，界面要能说「没列全」");
    }

    /// 请求被前端掐掉 ⇒ 扫描在文件边界收工，结果是半截的（`cancelled`）。
    #[test]
    fn search_stops_when_cancelled() {
        let t = TempDir::new("search-cancel");
        std::fs::write(t.path().join("a.txt"), "needle\n").unwrap();
        let cancel = AtomicBool::new(true);
        let r =
            search_cancellable(t.path(), "needle", false, false, true, &cancel).unwrap();
        assert!(r.cancelled, "取消标志要落到结果上");
        assert!(r.files.is_empty(), "取消后不该再收文件：{:?}", r.files);
    }
}
