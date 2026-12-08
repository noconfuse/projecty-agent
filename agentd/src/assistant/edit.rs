//! 内置助手的**代码编辑工具** —— 对标主流编码 agent 的改代码方式。
//!
//! 以前这个助手改代码只有一招：`write_file` 整份覆盖。那有三个实在的问题：
//! ① 模型要把整个文件读出来再原样拼回去，token 翻倍、还容易把没注意到的改动带上；
//! ② 上下文里只装得下小文件，大文件直接没法改；
//! ③ 改完没有任何地方告诉用户「到底改了哪几行」。
//!
//! 所以补上这一套（2026-10-16 用户：「内置 Agent 在代码编辑方面的能力……需要往更深处做吗」，
//! 「对标 Pi Agent 按理说需要做全套的」）：
//!
//! - **`edit_file`** —— `old_string → new_string` 精确替换。old 必须在文件里**恰好出现一次**
//!   （0 次告知「没找到 + 文件多少行」；多次列出**全部出现行号**让模型收窄），
//!   确实要全换才传 `replace_all`。返回一段 unified diff（模型自检 + 用户在执行记录里看得懂）。
//! - 回滚**不在这里**：每轮执行开始前由 `crate::snapshot` 打一个工作区快照，
//!   界面上的「撤回这一轮」把文件和对话一起退回去（2026-10-17 拆掉了旧的
//!   `.projecty/edits/*.bak` + `undo_edit` 那套）。
//! - **`grep`** —— 按正则搜工作目录（回 `路径:行号: 内容`），跳过 `.git` / `node_modules` /
//!   `target` 这些噪音目录。比让模型 `run_command` 敲 grep 稳：不是每台机器都有 rg。
//! - **`glob`** —— 按文件名模式找文件（`**/*.rs` 这种）。
//!
//! ⚠️ 全部锚定在工作目录内（越界一律拒，判据走 `files::resolve`，跟别的工具同一个出口）。
//! ⚠️ 逻辑都写成 `pub fn`/`pub async fn` 的普通函数，由 `local.rs` 的 `DynamicTool` 薄薄包
//!    一层 —— 边界与行为直接单测，不用驱动 rig 的调度器。

use std::io::{BufRead, Read};
use std::path::Path;

use rig::tool::ToolExecutionError;

use crate::files::{rel_of, resolve};

/// unified diff 的上下文行数（前后各这么多行）。
const DIFF_CTX: usize = 3;
/// 改动跨过的行数超过这个就不逐行贴 diff 了（省上下文：那种情况下 -全量 +全量没意义）。
const DIFF_MID_MAX: usize = 600;
/// grep 单行内容最多回多少字符（超了截断，别让一行 minified js 灌满上下文）。
const GREP_LINE_MAX: usize = 300;
/// glob / grep 遍历时直接跳过的目录名（`.projecty` 里有编辑备份，搜它没意义）。
const SKIP_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "dist",
    ".next",
    ".venv",
    "venv",
    ".projecty",
];

/// 一次编辑的结果（回给模型的文字里要用）。
#[derive(Debug)]
pub struct EditResult {
    /// 换了几处（`replace_all` 时是全部命中数）。
    pub replaced: usize,
    /// 给模型看的一段 unified diff。
    pub diff: String,
}

/// `edit_file` 的本体：把文件里**一段**文字换成另一段。
///
/// ⚠️ `old` 空串直接拒 —— 那是「整个文件重写」，请用 `write_file`。
/// ⚠️ 0 次命中 / 多次命中但没开 `replace_all`：都**明确报错**，绝不「将就着换第一处」——
///    模型记的文件内容和磁盘上不一样是常事（别人改过 / 它记岔了），将就换就是**改错地方**。
pub async fn apply_edit(
    root: &Path,
    rel: &str,
    old: &str,
    new: &str,
    replace_all: bool,
    // 已经问过人的越界路径（`local::gate_outside` 给的绝对路径）；`None` = 正常锚定。
    ok_outside: Option<&Path>,
) -> Result<EditResult, ToolExecutionError> {
    if rel.trim().is_empty() {
        return Err(ToolExecutionError::invalid_args("要给文件路径，不能是空"));
    }
    if old.is_empty() {
        return Err(ToolExecutionError::invalid_args(
            "old_string 不能为空 —— 要整个重写文件请用 write_file",
        ));
    }
    let path = match ok_outside {
        Some(p) => p.to_path_buf(),
        None => resolve(root, rel).map_err(ToolExecutionError::invalid_args)?,
    };
    let old_text = tokio::fs::read_to_string(&path).await.map_err(|e| {
        ToolExecutionError::other(format!(
            "读不了这个文件（{}）：{e}。图片 / 二进制文件不能用 edit_file。",
            rel_of(root, &path)
        ))
    })?;

    let hits: Vec<usize> = old_text
        .match_indices(old)
        .map(|(at, _)| old_text[..at].matches('\n').count() + 1)
        .collect();
    let n = hits.len();
    if n == 0 {
        return Err(ToolExecutionError::invalid_args(format!(
            "{} 里找不到要换的那段文字（文件共 {} 行）。\n\
             十有八九是文件内容跟你知道的不一样（别人改过 / 记岔了）—— \
             先 read_file 看一遍确切内容再来换。",
            rel_of(root, &path),
            old_text.lines().count()
        )));
    }
    if n > 1 && !replace_all {
        let lines: Vec<String> = hits.iter().map(|l| l.to_string()).collect();
        return Err(ToolExecutionError::invalid_args(format!(
            "{} 里那段文字出现了 {} 次（第 {} 行），我不确定你要换哪一处。\n\
             把 old_string 多带一些**上下文**（比如把所在的那行也放进去）再来；\
             确实要每一处都换，就传 replace_all=true。",
            rel_of(root, &path),
            n,
            lines.join("、")
        )));
    }

    let new_text = if replace_all {
        old_text.replace(old, new)
    } else {
        old_text.replacen(old, new, 1)
    };
    tokio::fs::write(&path, new_text.as_bytes())
        .await
        .map_err(|e| ToolExecutionError::other(format!("写不了这个文件：{e}")))?;

    let name = rel_of(root, &path);
    let diff = unified_diff(&old_text, &new_text, &name);
    Ok(EditResult {
        replaced: if replace_all { n } else { 1 },
        diff,
    })
}

/// 行级 unified diff（自带前后 `DIFF_CTX` 行上下文），给模型 / 执行记录看。
///
/// ⚠️ 先裁掉公共前后缀再跑 LCS —— 典型改动只碰一小段，裁剪完中间就几行，
///    DP 矩阵小到可以忽略；不裁剪的话 3000 行的文件要 900 万格内存。
pub fn unified_diff(old: &str, new: &str, name: &str) -> String {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let mut p = 0;
    while p < a.len() && p < b.len() && a[p] == b[p] {
        p += 1;
    }
    let mut s = 0;
    while s + p < a.len() && s + p < b.len() && a[a.len() - 1 - s] == b[b.len() - 1 - s] {
        s += 1;
    }
    let amid = &a[p..a.len() - s];
    let bmid = &b[p..b.len() - s];

    let mut out = format!("--- a/{name}\n+++ b/{name}\n");
    if amid.is_empty() && bmid.is_empty() {
        out.push_str("（没有实质改动）");
        return out;
    }
    if amid.len().max(bmid.len()) > DIFF_MID_MAX {
        out.push_str(&format!(
            "（改动跨过 {} 行，diff 太大不逐行贴了）",
            amid.len().max(bmid.len())
        ));
        return out;
    }

    // 前上下文
    let pre = a[p.saturating_sub(DIFF_CTX)..p].to_vec();
    for l in &pre {
        out.push_str(&format!(" {l}\n"));
    }
    // 中间：LCS 逐行 diff
    for (sign, line) in lcs_diff(amid, bmid) {
        let c = sign as char;
        out.push_str(&format!("{c}{line}\n"));
    }
    // 后上下文
    for l in &a[a.len() - s..(a.len() - s + DIFF_CTX).min(a.len())] {
        out.push_str(&format!(" {l}\n"));
    }
    out
}

/// 逐行 LCS（输入已经裁过公共前后缀，规模很小）。输出 `(' '|'-'|'+', 行)`。
fn lcs_diff<'a>(a: &[&'a str], b: &[&'a str]) -> Vec<(u8, &'a str)> {
    let (n, m) = (a.len(), b.len());
    let mut dp = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if a[i] == b[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    let mut out = Vec::with_capacity(n + m);
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if a[i] == b[j] {
            out.push((b' ', a[i]));
            (i, j) = (i + 1, j + 1);
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            out.push((b'-', a[i]));
            i += 1;
        } else {
            out.push((b'+', b[j]));
            j += 1;
        }
    }
    while i < n {
        out.push((b'-', a[i]));
        i += 1;
    }
    while j < m {
        out.push((b'+', b[j]));
        j += 1;
    }
    out
}

// ───────────────────────── 撤销 ─────────────────────────
//
// ⚠️ 2026-10-17 撤掉了「每次编辑前 copy 一份 `.projecty/edits/*.bak`」那套：
//    它随对话线性膨胀、`latest.json` 又只记最近一次 ⇒ 只能退一步。
//    现在统一走 `crate::snapshot`（每轮开始前的 git tree），撤回是**整轮**退
//    （文件 + 对话一起），入口在界面上（`POST /api/runs/rewind`）。

// ───────────────────────── 搜索（grep / glob） ─────────────────────────

/// 文件名 / 路径通配匹配：`*` 不跨 `/`、`**` 跨、`?` 单字符（也不跨 `/`）。
///
/// ⚠️ 自己写的（项目里没有 globset，也不想为这点事引新依赖）。算法按 `/` 切段递归，
///    `**` 段吃掉任意多段 —— 够 `**/*.rs` / `src/**/*.ts` / `*.md` 这些常见写法。
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let pat: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let txt: Vec<&str> = text.split('/').filter(|s| !s.is_empty()).collect();
    match_segs(&pat, &txt)
}

fn match_segs(pat: &[&str], txt: &[&str]) -> bool {
    if pat.is_empty() {
        return txt.is_empty();
    }
    if pat[0] == "**" {
        // `**` 可以从 0 段吃到 txt.len() 段——每一档都试。
        for k in 0..=txt.len() {
            if match_segs(&pat[1..], &txt[k..]) {
                return true;
            }
        }
        return false;
    }
    if txt.is_empty() {
        return false;
    }
    match_one(pat[0], txt[0]) && match_segs(&pat[1..], &txt[1..])
}

/// 单个路径段内的 `*` / `?` 匹配（双指针，不跨 `/` —— 段里本来就没有 `/`）。
fn match_one(pat: &str, s: &str) -> bool {
    let (p, t) = (pat.as_bytes(), s.as_bytes());
    let (mut i, mut j) = (0usize, 0usize);
    // 记住最近一个 `*` 的位置和它之后匹配到哪，回溯用。
    let (mut star, mut mark) = (usize::MAX, 0usize);
    while j < t.len() {
        if i < p.len() && (p[i] == b'?' || p[i] == t[j]) {
            i += 1;
            j += 1;
        } else if i < p.len() && p[i] == b'*' {
            star = i;
            mark = j;
            i += 1;
        } else if star != usize::MAX {
            i = star + 1;
            mark += 1;
            j = mark;
        } else {
            return false;
        }
    }
    while i < p.len() && p[i] == b'*' {
        i += 1;
    }
    i == p.len()
}

/// 这个目录名要不要跳过（`.git` / `node_modules` 这些）。
fn skip_dir(name: &str) -> bool {
    SKIP_DIRS.contains(&name)
}

/// `glob` 的本体：按文件名模式列工作目录里的文件。
///
/// `path` 是**起始子目录**（相对，不填 = 整个工作目录）；`pattern` 匹配的是
/// 相对 `path` 的路径。模式里不带 `/` 时（`*.rs`）只对**文件名**匹配，含 `/` 时
/// 对相对路径匹配（`agentd/src/**/*.rs`）—— 符合大家平时的写法直觉。
pub async fn glob_in(
    root: &Path,
    sub: &str,
    pattern: &str,
    // 已经问过人的越界搜索根；`None` = 正常锚定在工作目录里。
    ok_outside: Option<&Path>,
) -> Result<String, ToolExecutionError> {
    if pattern.trim().is_empty() {
        return Err(ToolExecutionError::invalid_args("要给文件名模式，不能是空"));
    }
    let base = match ok_outside {
        Some(p) => p.to_path_buf(),
        None => resolve(root, sub).map_err(ToolExecutionError::invalid_args)?,
    };
    let full = pattern.contains('/');
    // 闭包要 'static —— 借来的 &str 先转成自己的再 move 进去。
    let pattern_owned = pattern.to_string();
    let sub_owned = sub.to_string();
    // 同步遍历包在 blocking 里 —— walkdir 是同步 API，别占着 async 线程。
    let (found, (total, overflow)) = tokio::task::spawn_blocking(move || {
        let mut found: Vec<String> = Vec::new();
        let mut total = 0usize;
        let mut overflow = false;
        for ent in walkdir::WalkDir::new(&base)
            .max_depth(12)
            .into_iter()
            .filter_entry(|e| e.depth() == 0 || !skip_dir(&e.file_name().to_string_lossy()))
        {
            let Ok(ent) = ent else { continue };
            if !ent.file_type().is_file() {
                continue;
            }
            let Ok(rel) = ent.path().strip_prefix(&base) else {
                continue;
            };
            let rel_s = rel.to_string_lossy().replace('\\', "/");
            let fname = rel
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let hit = if full {
                glob_match(&pattern_owned, &rel_s)
            } else {
                match_one(&pattern_owned, &fname)
            };
            if !hit {
                continue;
            }
            total += 1;
            if found.len() < LIST_MAX {
                let shown = if sub_owned.trim().is_empty() {
                    rel_s
                } else {
                    format!("{}/{}", sub_owned.trim().trim_end_matches('/'), rel_s)
                };
                found.push(shown);
            } else {
                overflow = true;
            }
        }
        (found, (total, overflow))
    })
    .await
    .map_err(|e| ToolExecutionError::other(format!("遍历目录失败：{e}")))?;
    Ok(format_glob(&found, total, overflow, pattern))
}

fn format_glob(found: &[String], total: usize, overflow: bool, pattern: &str) -> String {
    let mut out = format!("「{pattern}」匹配到 {total} 个文件：\n");
    for f in found {
        out.push_str(&format!("  {f}\n"));
    }
    if overflow {
        out.push_str(&format!("（还有更多，只列了前 {LIST_MAX} 个）\n"));
    }
    out
}

/// `grep` 的本体：在工作目录里按正则搜文本，回 `路径:行号: 内容`。
///
/// ⚠️ 跳过 `.git` / `node_modules` / `target` 这些噪音目录和二进制文件 —— 不然一条搜索
///    能把上下文炸飞。命中上限默认 100 条（`max_results` 可调，上限 500）。
///    **文件多大都搜**：逐行流式读，不再有「超过 1 MB 就不搜」那道静默闸门
///    （2026-11-04 用户否掉了「跳过并说明」那种补丁 —— 见下面的读文件处）。
pub async fn grep_in(
    root: &Path,
    sub: &str,
    pattern: &str,
    glob: Option<&str>,
    ignore_case: bool,
    max_results: usize,
    // 完全访问档 = 连敏感文件也搜（不问就没理由藏）。默认档才跳过。
    full_access: bool,
    // 已经问过人的越界搜索根；`None` = 正常锚定在工作目录里。
    ok_outside: Option<&Path>,
) -> Result<String, ToolExecutionError> {
    let re = regex::RegexBuilder::new(pattern)
        .case_insensitive(ignore_case)
        .build()
        .map_err(|e| ToolExecutionError::invalid_args(format!("这个正则我看不懂：{e}")))?;
    let base = match ok_outside {
        Some(p) => p.to_path_buf(),
        None => resolve(root, sub).map_err(ToolExecutionError::invalid_args)?,
    };
    let glob_owned = glob.unwrap_or("").to_owned();
    let max = max_results.clamp(1, 500);

    let (hits, total, skipped) = tokio::task::spawn_blocking(move || {
        let mut hits: Vec<String> = Vec::new();
        let mut total = 0usize;
        // 敏感文件**整份跳过**：grep 是遍历式搜索，每个都弹框会把用户逼疯，
        // 而「搜到一半」用户也没法判断该不该放行。跳过 + 报个数最诚实。
        let mut skipped = 0usize;
        'outer: for ent in walkdir::WalkDir::new(&base)
            .max_depth(12)
            .into_iter()
            .filter_entry(|e| e.depth() == 0 || !skip_dir(&e.file_name().to_string_lossy()))
        {
            let Ok(ent) = ent else { continue };
            if !ent.file_type().is_file() {
                continue;
            }
            let rel = ent
                .path()
                .strip_prefix(&base)
                .unwrap_or(ent.path())
                .to_string_lossy()
                .replace('\\', "/");
            if !full_access && crate::sensitive::is_sensitive(&rel) {
                skipped += 1;
                continue;
            }
            if !glob_owned.trim().is_empty() {
                let g = &glob_owned;
                let ok = if g.contains('/') {
                    glob_match(g, &rel)
                } else {
                    match_one(g, rel.rsplit('/').next().unwrap_or(&rel))
                };
                if !ok {
                    continue;
                }
            }
            // ── 逐行流式读，不整份进内存 ──
            // 以前是 `fs::read` 整份读，所以必须配一道 1 MB 上限；那道上限是**静默**的：
            // 一个 2 MB 的源码文件根本不搜，而模型只知道「没命中」，于是它会说
            // 「仓库里没有这个函数」。限制去掉以后，没有东西需要解释了。
            let Ok(mut file) = std::fs::File::open(ent.path()) else {
                continue;
            };
            let mut head = [0u8; 8192];
            let Ok(n) = file.read(&mut head) else {
                continue;
            };
            // 二进制判据：前 8KB 里有 NUL 就当二进制（文本文件不会有）。
            if head[..n].contains(&0) {
                continue;
            }
            // 已经读走的那 8KB 接回开头，剩下的接着读 —— 行号要从第 1 行数起。
            let mut reader =
                std::io::BufReader::new(std::io::Cursor::new(head[..n].to_vec()).chain(file));
            let mut buf: Vec<u8> = Vec::with_capacity(1024);
            let mut lineno = 0usize;
            'file: loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf) {
                    Ok(0) => break 'file,
                    Ok(_) => {}
                    // 读到一半坏了：丢掉这个文件继续搜下一个，别把整条搜索判死。
                    Err(_) => continue 'outer,
                }
                lineno += 1;
                if buf.last() == Some(&b'\n') {
                    buf.pop();
                    if buf.last() == Some(&b'\r') {
                        buf.pop();
                    }
                }
                let line = String::from_utf8_lossy(&buf);
                if !re.is_match(&line) {
                    continue;
                }
                total += 1;
                if hits.len() == max {
                    break 'outer; // 到这个数就不再往下搜了（format_grep 会说明「没列全」）
                }
                let shown = if line.chars().count() > GREP_LINE_MAX {
                    let s: String = line.chars().take(GREP_LINE_MAX).collect();
                    format!("{s}…")
                } else {
                    line.to_string()
                };
                hits.push(format!("{rel}:{lineno}: {shown}"));
            }
        }
        (hits, total, skipped)
    })
    .await
    .map_err(|e| ToolExecutionError::other(format!("搜索失败：{e}")))?;
    Ok(format_grep(&hits, total, skipped, pattern))
}

fn format_grep(hits: &[String], total: usize, skipped: usize, _pattern: &str) -> String {
    let mut out = format!("找到 {total} 处匹配：\n");
    for h in hits {
        out.push_str(&format!("  {h}\n"));
    }
    if total > hits.len() {
        out.push_str(&format!("（更多命中没列全，只列了前 {} 条）\n", hits.len()));
    }
    if skipped > 0 {
        // 必须说出来：不说的话模型会以为「真的没有」，然后据此下错结论。
        out.push_str(&format!(
            "（跳过了 {skipped} 个敏感文件没搜：.env / 密钥这类。需要读请用 read_file。）\n"
        ));
    }
    out
}

/// glob / grep 一次最多列多少条（跟 `local::LIST_MAX` 同一个量级，别灌满上下文）。
pub const LIST_MAX: usize = 200;

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let p =
                std::env::temp_dir().join(format!("projecty-edit-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).expect("建临时目录");
            Self(p)
        }
        fn path(&self) -> &Path {
            &self.0
        }
        fn write(&self, rel: &str, body: &str) {
            let p = self.0.join(rel);
            if let Some(dir) = p.parent() {
                std::fs::create_dir_all(dir).unwrap();
            }
            std::fs::write(p, body).unwrap();
        }
        fn read(&self, rel: &str) -> String {
            std::fs::read_to_string(self.0.join(rel)).unwrap()
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// 唯一命中：换得动，diff 里有 -旧 +新 和上下文。
    #[tokio::test]
    async fn edit_replaces_the_only_occurrence() {
        let t = TempDir::new("edit-ok");
        t.write("a.txt", "hello world\nsecond line\n");
        let r = apply_edit(t.path(), "a.txt", "world", "there", false, None)
            .await
            .expect("该换成功");
        assert_eq!(r.replaced, 1);
        assert_eq!(t.read("a.txt"), "hello there\nsecond line\n");
        assert!(r.diff.contains("-hello world"), "diff 要带旧行：{}", r.diff);
        assert!(r.diff.contains("+hello there"), "diff 要带新行：{}", r.diff);
        assert!(
            r.diff.contains(" second line"),
            "diff 要带上下文：{}",
            r.diff
        );
    }

    /// 0 命中：明确报错，并且告诉它文件多少行（让它知道该 read_file 重看）。
    #[tokio::test]
    async fn edit_refuses_zero_match() {
        let t = TempDir::new("edit-zero");
        t.write("a.txt", "one\ntwo\nthree\n");
        let e = apply_edit(t.path(), "a.txt", "nowhere", "x", false, None)
            .await
            .unwrap_err();
        assert!(e.message().contains("找不到"), "{}", e.message());
        assert!(e.message().contains('3'), "要交代文件行数：{}", e.message());
        assert_eq!(t.read("a.txt"), "one\ntwo\nthree\n", "不许动文件");
    }

    /// 多次命中：列出**全部**行号让模型收窄，不许「将就换第一处」。
    #[tokio::test]
    async fn edit_refuses_ambiguous_and_lists_lines() {
        let t = TempDir::new("edit-amb");
        t.write("a.txt", "x = 1\nfoo\nx = 1\nbar\n");
        let e = apply_edit(t.path(), "a.txt", "x = 1", "x = 2", false, None)
            .await
            .unwrap_err();
        let m = e.message();
        assert!(m.contains("第 1、3 行"), "要把全部命中行号列出来：{m}");
        assert_eq!(t.read("a.txt"), "x = 1\nfoo\nx = 1\nbar\n", "不许动文件");
    }

    /// replace_all：每一处都换，replaced 是总命中数。
    #[tokio::test]
    async fn replace_all_changes_every_occurrence() {
        let t = TempDir::new("edit-all");
        t.write("a.txt", "dup\ndup\nkeep\n");
        let r = apply_edit(t.path(), "a.txt", "dup", "done", true, None)
            .await
            .unwrap();
        assert_eq!(r.replaced, 2);
        assert_eq!(t.read("a.txt"), "done\ndone\nkeep\n");
    }

    /// 空 old 是 write_file 的活，edit_file 要拒。
    #[tokio::test]
    async fn edit_refuses_empty_old_string() {
        let t = TempDir::new("edit-empty");
        t.write("a.txt", "x\n");
        let e = apply_edit(t.path(), "a.txt", "", "y", false, None)
            .await
            .unwrap_err();
        assert!(e.message().contains("write_file"), "{}", e.message());
    }

    /// 越界照旧拒（跟别的工具同一个出口）。
    #[tokio::test]
    async fn edit_rejects_escapes() {
        let t = TempDir::new("edit-escape");
        assert!(
            apply_edit(t.path(), "../x", "a", "b", false, None)
                .await
                .is_err()
        );
        assert!(
            apply_edit(t.path(), "/etc/hosts", "a", "b", false, None)
                .await
                .is_err()
        );
    }

    /// grep：搜得到，格式是 `路径:行号: 内容`；噪音目录（.git / node_modules）里的不算。
    #[tokio::test]
    async fn grep_finds_and_skips_noise() {
        let t = TempDir::new("grep");
        t.write("src/lib.rs", "fn alpha() {}\nfn beta() {}\n");
        t.write("src/deep/mod.rs", "// alpha lives here\n");
        t.write(".git/config", "alpha in noise\n");
        t.write("node_modules/pkg/index.js", "alpha in deps\n");
        let out = grep_in(t.path(), "", "alpha", None, true, 100, false, None)
            .await
            .unwrap();
        assert!(out.contains("src/lib.rs:1:"), "{out}");
        assert!(out.contains("src/deep/mod.rs:1:"), "{out}");
        assert!(!out.contains(".git"), "噪音目录不该出现：{out}");
        assert!(!out.contains("node_modules"), "依赖目录不该出现：{out}");
    }

    /// 大文件也要搜得到 —— 2026-11-04 把「超过 1 MB 就静默跳过」那道闸门删了：
    /// 它会让模型把「没搜」讲成「仓库里没有」，而且不告诉任何人。现在逐行流式读，
    /// 多大都扫，行号还得数得对（跨过前 8KB 那一眼二进制判据的边界）。
    #[tokio::test]
    async fn grep_searches_past_the_old_size_cap() {
        let t = TempDir::new("grep-huge");
        let pad = "int main() { return 0; }\n".repeat(60_000);
        assert!(pad.len() > 1024 * 1024, "这份铺垫得比旧的 1 MB 上限大");
        t.write("big.c", &format!("{pad}needle_in_a_big_file\n"));
        let out = grep_in(
            t.path(),
            "",
            "needle_in_a_big_file",
            None,
            true,
            100,
            false,
            None,
        )
        .await
        .unwrap();
        assert!(out.contains("big.c:60001:"), "{out}");
    }

    /// grep 的 glob 过滤：只在自己要的那类文件里搜。
    #[tokio::test]
    async fn grep_glob_filters_by_name() {
        let t = TempDir::new("grep-glob");
        t.write("a.rs", "needle\n");
        t.write("a.md", "needle\n");
        let out = grep_in(
            t.path(),
            "",
            "needle",
            Some("*.rs"),
            false,
            100,
            false,
            None,
        )
        .await
        .unwrap();
        assert!(out.contains("a.rs:1:"), "{out}");
        assert!(!out.contains("a.md"), "md 不该被搜进来：{out}");
    }

    /// glob：`**` 跨目录、不含 `/` 时只对文件名。
    #[test]
    fn glob_patterns() {
        assert!(glob_match("**/*.rs", "projecty/src/main.rs"));
        assert!(glob_match("**/*.rs", "main.rs"));
        assert!(!glob_match("*.md", "docs/a.md"), "段内 * 不跨 /");
        assert!(glob_match("*.md", "README.md"));
        assert!(glob_match("src/**/*.ts", "src/a/b/c.ts"));
        assert!(glob_match("src/**/*.ts", "src/c.ts"), "** 可以吃 0 段");
        assert!(!glob_match("src/**/*.ts", "lib/c.ts"));
        assert!(match_one("a?c.rs", "abc.rs"));
        assert!(!match_one("a?c.rs", "abbc.rs"));
    }

    /// 真 glob 列文件：数得对、路径相对工作目录。
    #[tokio::test]
    async fn glob_lists_files() {
        let t = TempDir::new("glob");
        t.write("x/a.rs", "1");
        t.write("x/sub/b.rs", "1");
        t.write("x/c.md", "1");
        let out = glob_in(t.path(), "", "**/*.rs", None).await.unwrap();
        assert!(out.contains("x/a.rs"), "{out}");
        assert!(out.contains("x/sub/b.rs"), "{out}");
        assert!(!out.contains("c.md"), "{out}");
        assert!(out.contains('2'), "要报总数：{out}");
    }

    /// diff：大改动不逐行贴（否则一次 diff 把上下文吃光）。
    #[test]
    fn unified_diff_folds_huge_changes() {
        let old: String = (0..800).map(|i| format!("line {i}\n")).collect();
        let new: String = (500..1300).map(|i| format!("line {i}\n")).collect();
        let d = unified_diff(&old, &new, "big.txt");
        assert!(d.contains("不逐行"), "{d}");
        assert!(d.len() < 400, "diff 本身要短：{}", d.len());
    }
}
