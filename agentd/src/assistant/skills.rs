//! 内置助手的**技能**（skills）—— 特定场景的做法规范，**渐进披露**。
//!
//! 三个来源，同名时项目级覆盖用户级、用户级覆盖内置：
//! 1. **内置**：编译进二进制（`agentd/skills/*/`，见 `build.rs`），首次用时原样落盘到
//!    `~/.projecty/builtin-skills/<stamp>/`；
//! 2. **用户级**：`~/.projecty/skills/`（跨项目）；
//! 3. **项目级**：`<工作目录>/.projecty/skills/`（跟项目走）。
//!
//! ⚠️ **三档是同一个形状**：一个技能一个目录，目录里 `SKILL.md`（必需）+ 可选
//!    `scripts/` / `references/` / `assets/` —— 业界规范的技能包结构。内置的只是
//!    「随二进制发布、这一层只读」，扫描、预览、复制走的是和磁盘技能完全同一套代码，
//!    所以往 `agentd/skills/<key>/` 里放一个 `references/foo.md`，界面上立刻看得见。
//!
//! **渐进披露**：提示里只放「名字 + 一句话」的紧凑清单（有预算，见 `discover_text`），
//! 正文由模型用 `read_skill` 按需读。⇒ 技能可以有很多，不烧每次对话的上下文。
//! 目录每次执行现扫 ⇒ 新加的技能下次执行就生效，不用重启。

use std::io::{Cursor, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use rig::message::ToolName;
use rig::tool::{DynamicTool, ToolExecutionError, ToolOutput};
use serde_json::{Value, json};

use super::local;
use super::prompts;
use crate::json;

/// 内置技能包：**编译进二进制的整棵目录树**（`<技能目录>/<文件>` → 内容）+ 内容哈希。
/// 由 `build.rs` 扫 `agentd/skills/` 生成。
mod builtin_assets {
    include!(concat!(env!("OUT_DIR"), "/builtin_skills.rs"));
}
use builtin_assets::{BUILTIN_SKILL_FILES, BUILTIN_SKILLS_STAMP};

/// 提示里技能清单的预算（字符）：清单是**每次执行都带**的，超了就开始丢（见 `discover_text`）。
const SKILL_LIST_MAX: usize = 3072;

/// 清单里每条 description 截到多少字符（技能正文里的自述上限另见 `skill-authoring`）。
const SKILL_DESC_MAX: usize = 120;

/// `read_skill` 一次最多回多少字节。
const SKILL_READ_MAX: usize = 64 * 1024;

/// 解析 frontmatter 只读文件前 8KB（正文可以很大，frontmatter 在最前面）。
const FRONT_MAX: usize = 8 * 1024;

/// 技能从哪来（同显示顺序：内置 → 用户级 → 项目级）。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Tier {
    Builtin = 0,
    User = 1,
    Project = 2,
}

/// 一条技能：名字（`read_skill` 的入参）、一句话描述（进清单）、技能目录。
#[derive(Clone, Debug)]
pub struct Skill {
    /// 磁盘上的**目录名**（三档都一样，内置的是落盘后的目录名）。名字可以被 frontmatter
    /// 改，但它不会变，所以界面用它当稳定主键（写操作只按 `tier + id` 找，
    /// **不接受客户端传路径**）。
    pub id: String,
    pub name: String,
    /// 界面上的展示名：正文第一个一级标题；没有就退回 `name`。
    /// 内置技能的 `name` 是 `/` 面板里的调用键（`progress-review` 这种），
    /// 直接当标题显示是英文 slug，跟正文里的中文标题也对不上。
    pub title: String,
    pub description: String,
    pub tier: Tier,
    /// 技能目录（一个技能一个目录 —— 内置的也先落盘再扫，见 `materialize_builtins`）。
    pub dir: PathBuf,
    /// `SKILL.md` frontmatter 里的 `internal: true`：**只给模型自动读**（比如
    /// `unattended` —— 用户手打 `/unattended` 本身就推翻了它的触发条件）。
    /// 仍然进系统提示的技能清单，只是输入框 `/` 面板不列它。
    pub internal: bool,
    /// 用户在技能中心里拨的开关。`false` = 不进系统提示、`read_skill` 拒读、`/` 面板不列。
    /// 落盘在 `<projecty_dir>/skills-disabled.json`（按 `name` 去重后的名字）。
    pub enabled: bool,
}

impl Tier {
    /// 界面/接口里的字符串（`builtin` / `user` / `project`）。
    pub fn key(self) -> &'static str {
        match self {
            Tier::Builtin => "builtin",
            Tier::User => "user",
            Tier::Project => "project",
        }
    }

    /// `key` 的反向解析；认不出 ⇒ `None`。
    pub fn parse(s: &str) -> Option<Tier> {
        match s.trim() {
            "builtin" => Some(Tier::Builtin),
            "user" => Some(Tier::User),
            "project" => Some(Tier::Project),
            _ => None,
        }
    }
}

/// 扫三个来源，出去重（同名保留高优先级）后的清单。
pub async fn scan(workdir: Option<&Path>) -> Vec<Skill> {
    let mut out: Vec<Skill> = Vec::new();
    // 项目级优先：先扫进去，去重时它排在最前 ⇒ 同名它赢。
    if let Some(wd) = workdir {
        scan_dir(
            &wd.join(".projecty").join("skills"),
            Tier::Project,
            &mut out,
        )
        .await;
    }
    scan_dir(&user_skills_dir(), Tier::User, &mut out).await;
    // 内置：先把编译进来那棵树铺到磁盘（进程内只做一次），再和别的档一样扫目录。
    if let Some(dir) = materialize_builtins().await {
        scan_dir(&dir, Tier::Builtin, &mut out).await;
    }
    // 同名去重：保留先插进来的（项目 > 用户 > 内置）。
    let mut seen = std::collections::HashSet::new();
    out.retain(|s| seen.insert(s.name.clone()));
    // 展示顺序：内置在前（最通用），项目级在后（最贴近当前这摊活）。
    out.sort_by_key(|s| s.tier);
    // 用户拨过的开关：禁用集合按 `name` 存，去重后的 `name` 就是稳定主键。
    let disabled = load_disabled().await;
    for s in &mut out {
        s.enabled = !disabled.contains(&s.name);
    }
    tracing::debug!(skills = out.len(), disabled = disabled.len(), "扫描技能");
    out
}

/// 用户级技能目录：`<agentd 状态目录>/../skills` = `~/.projecty/skills`。
/// 走 `projecty_dir()` 而不直接拼 home —— 测试里 `TEST_PROJECTY_DIR` 覆盖时它也一起走 temp。
fn user_skills_dir() -> PathBuf {
    let base = crate::projecty_dir();
    base.parent().unwrap_or(&base).join("skills")
}

/// 内置技能落盘根：`~/.projecty/builtin-skills/`（下面按 stamp 一个目录）。
fn builtin_store_root() -> PathBuf {
    let base = crate::projecty_dir();
    base.parent().unwrap_or(&base).join("builtin-skills")
}

/// 技能开关的落盘路径：`<projecty_dir>/skills-disabled.json`。
/// 里面是一个字符串数组（被禁用的技能 `name`，跟 `scan` 去重用的 key 一致）。
fn disabled_path() -> PathBuf {
    crate::projecty_dir().join("skills-disabled.json")
}

/// 读磁盘上的禁用集合；文件不存在 / 解析失败 ⇒ 空集（第一次用 / 文件坏了都当「全开」）。
async fn load_disabled() -> std::collections::HashSet<String> {
    let p = disabled_path();
    let bytes = match tokio::fs::read(&p).await {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Default::default(),
        Err(e) => {
            tracing::warn!(path = %p.display(), error = %e, "读技能开关失败，按全启用处理");
            return Default::default();
        }
    };
    match serde_json::from_slice::<Vec<String>>(&bytes) {
        Ok(v) => v.into_iter().collect(),
        Err(e) => {
            tracing::warn!(path = %p.display(), error = %e, "技能开关格式不对，按全启用处理");
            Default::default()
        }
    }
}

/// 把禁用集合写回磁盘（原子：先写临时文件再 rename，避免写到一半被读）。
async fn save_disabled(set: &std::collections::HashSet<String>) -> Result<(), String> {
    let p = disabled_path();
    if let Some(parent) = p.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("建不了 {}：{e}", parent.display()))?;
    }
    let bytes = serde_json::to_vec(set).map_err(|e| format!("序列化失败：{e}"))?;
    let tmp = p.with_extension(".json.tmp");
    tokio::fs::write(&tmp, &bytes)
        .await
        .map_err(|e| format!("写不了 {tmp}：{e}", tmp = tmp.display()))?;
    tokio::fs::rename(&tmp, &p)
        .await
        .map_err(|e| format!("挪不上去：{e}"))
}

/// 切换一个技能的启用状态（按 `name` 找 —— 跟 `scan` 去重用的 key 一致，
/// 同名不同档只保留最高优先级的那一个，所以 `name` 就是稳定主键）。
pub async fn set_enabled(name: &str, enabled: bool) -> Result<Vec<String>, String> {
    let mut set = load_disabled().await;
    if enabled {
        set.remove(name);
    } else {
        set.insert(name.to_string());
    }
    save_disabled(&set).await?;
    Ok(set.into_iter().collect())
}

/// 把编译进来的技能树原样铺到 `~/.projecty/builtin-skills/<stamp>/`，返回那个目录。
///
/// 为什么落盘而不直接读内存：技能是**一个目录**（`scripts/` / `references/`），界面要
/// 列文件、模型要按路径读、用户要能「复制到我的技能」—— 落盘之后这三件事和磁盘技能
/// 用的是同一套代码，内置不再是特例。
///
/// 落盘是**全有或全无**：先写同级临时目录，全部成功再整目录 `rename` 上去（半截的包不会被扫到）；
/// 铺成功后清掉旧 stamp 的目录。stamp 是内容哈希 ⇒ 升级换了技能自动重铺。
/// 这一层**只读**：`tier_dir(Builtin)` 给 `None`，写/删一律拒。
async fn materialize_builtins() -> Option<PathBuf> {
    let root = builtin_store_root();
    let target = root.join(BUILTIN_SKILLS_STAMP);
    // `.ready` 只在整个目录 rename 之后才存在 ⇒ 看到它就说明这一份是齐的。
    // 每次扫都验一遍（就一次 stat）：另一个进程清目录时把它带走了也能自己长回来。
    if tokio::fs::metadata(target.join(READY_MARK)).await.is_ok() {
        return Some(target);
    }
    match write_builtin_tree(&root, &target).await {
        Ok(()) => {
            prune_old_builtin_dirs(&root, BUILTIN_SKILLS_STAMP).await;
            tracing::info!(stamp = BUILTIN_SKILLS_STAMP, dir = %target.display(), "铺内置技能");
            Some(target)
        }
        Err(e) => {
            // 铺不上（盘满了 / 家目录不可写）⇒ 内置这一档这次没有，不影响磁盘技能。
            tracing::warn!(error = %e, "内置技能落盘失败，本次只用磁盘技能");
            None
        }
    }
}

const READY_MARK: &str = ".ready";

async fn write_builtin_tree(root: &Path, target: &Path) -> Result<(), String> {
    tokio::fs::create_dir_all(root)
        .await
        .map_err(|e| format!("建不了 {}：{e}", root.display()))?;
    let tmp = root.join(format!(".new-{}-{}", std::process::id(), thread_hash()));
    let _ = tokio::fs::remove_dir_all(&tmp).await;
    tokio::fs::create_dir(&tmp)
        .await
        .map_err(|e| format!("建不了临时目录 {}：{e}", tmp.display()))?;

    for (rel, bytes) in BUILTIN_SKILL_FILES {
        let out = tmp.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
        if let Some(parent) = out.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| format!("建不了 {}：{e}", parent.display()))?;
        }
        if let Err(e) = tokio::fs::write(&out, bytes).await {
            let _ = tokio::fs::remove_dir_all(&tmp).await;
            return Err(format!("写不了 {rel}：{e}"));
        }
        // 脚本要能直接跑（`scripts/` 下的和 .sh/.py）；压缩包里的权限位没编进来，按扩展名给。
        #[cfg(unix)]
        if is_script(rel) {
            use std::os::unix::fs::PermissionsExt;
            let _ = tokio::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o755)).await;
        }
    }
    if let Err(e) = tokio::fs::write(tmp.join(READY_MARK), BUILTIN_SKILLS_STAMP).await {
        let _ = tokio::fs::remove_dir_all(&tmp).await;
        return Err(format!("写不了完成标记：{e}"));
    }
    match tokio::fs::rename(&tmp, &target).await {
        Ok(()) => Ok(()),
        Err(e) => {
            // 另一个进程（或另一个并发任务）已经铺好了 ⇒ 那份就是同一 stamp，用它的。
            if tokio::fs::metadata(target.join(READY_MARK)).await.is_ok() {
                let _ = tokio::fs::remove_dir_all(&tmp).await;
                return Ok(());
            }
            // 目标在那儿**却没有 `.ready`** ⇒ 它是上次跑到一半被杀留下的空壳
            // （子目录都铺了，完成标记没写）。`target` 只由 `rename` 创建，rename 是
            // 原子的 ⇒ 没有 `.ready` 就不可能是「别人正在用的那一份」，只能挪掉重来。
            // 不处理的话这个 stamp 从此永远铺不上：每次启动只剩一句 warn，
            // 内置技能整档失踪（2026-11-02 测试就是这么卡住的）。
            if tokio::fs::remove_dir_all(&target).await.is_ok()
                && tokio::fs::rename(&tmp, &target).await.is_ok()
            {
                tracing::warn!(dir = %target.display(), "内置技能目录是上次没铺完的空壳 ⇒ 已重铺");
                return Ok(());
            }
            let _ = tokio::fs::remove_dir_all(&tmp).await;
            Err(format!("铺好的技能目录挪不上去：{e}"))
        }
    }
}

#[cfg(unix)]
fn is_script(rel: &str) -> bool {
    rel.starts_with("scripts/")
        || matches!(
            rel.rsplit('.').next(),
            Some("sh") | Some("py") | Some("bash")
        )
}

/// 同一次调用里多个任务的标识（避免临时目录同名）。
fn thread_hash() -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    std::thread::current().id().hash(&mut h);
    h.finish()
}

/// 清掉旧版本铺的 stamp 目录（还有中途失败的 `.new-*`）。
async fn prune_old_builtin_dirs(root: &Path, keep: &str) {
    let mut rd = match tokio::fs::read_dir(root).await {
        Ok(r) => r,
        Err(_) => return,
    };
    while let Ok(Some(ent)) = rd.next_entry().await {
        let name = ent.file_name().to_string_lossy().to_string();
        if name == keep {
            continue;
        }
        let rm = ent.path();
        if name.starts_with('.') || ent.file_type().await.map(|t| t.is_dir()).unwrap_or(false) {
            let _ = tokio::fs::remove_dir_all(&rm).await;
        } else {
            let _ = tokio::fs::remove_file(&rm).await;
        }
    }
}

/// 扫一个技能目录：每个**子目录**是一个技能，入口 `SKILL.md`（`skill.md` 也认 ——
/// 用户在访达里手建很可能建成小写）。没有目录 / 读不动 = 这一层没技能，不是错误。
async fn scan_dir(dir: &Path, tier: Tier, out: &mut Vec<Skill>) {
    let mut rd = match tokio::fs::read_dir(dir).await {
        Ok(r) => r,
        Err(_) => return,
    };
    let mut names: Vec<String> = Vec::new();
    while let Ok(Some(ent)) = rd.next_entry().await {
        let name = ent.file_name().to_string_lossy().to_string();
        // 安装包的临时目录（`.import-*` / `.old-*`）不是技能；点目录一律不扫。
        if name.starts_with('.') {
            continue;
        }
        if ent.file_type().await.map(|t| t.is_dir()).unwrap_or(false) {
            names.push(name);
        }
    }
    names.sort(); // 顺序稳定（同名冲突时才看得到优先级）
    for n in names {
        let skill_dir = dir.join(&n);
        for cand in ["SKILL.md", "skill.md"] {
            let p = skill_dir.join(cand);
            if let Ok(bytes) = tokio::fs::read(&p).await {
                let head =
                    String::from_utf8_lossy(&bytes[..bytes.len().min(FRONT_MAX)]).to_string();
                let (name, desc) = parse_front(&head);
                let description = desc.unwrap_or_default();
                // 没有描述 = 进不了渐进披露清单（模型检索不到它）⇒ 当它不存在。
                if description.trim().is_empty() {
                    tracing::warn!(dir = %skill_dir.display(), "技能没有 description，跳过");
                    break;
                }
                out.push(Skill {
                    id: n.clone(),
                    title: title_of(&head).unwrap_or_else(|| n.clone()),
                    name: name.filter(|s| !s.is_empty()).unwrap_or(n),
                    description,
                    tier,
                    dir: skill_dir,
                    internal: parse_flag(&head, "internal"),
                    // 默认开；`scan()` 末尾会按 `skills-disabled.json` 统一覆盖。
                    enabled: true,
                });
                break;
            }
        }
    }
}

/// 内置这一档的技能（落盘后扫目录；铺不上就是空）。
async fn builtin_skills() -> Vec<Skill> {
    let mut out = Vec::new();
    if let Some(dir) = materialize_builtins().await {
        scan_dir(&dir, Tier::Builtin, &mut out).await;
    }
    out
}

/// 技能主文件最大多少字节（导入 / 预览共用）。
const SKILL_FILE_MAX: usize = 256 * 1024;

/// 一个技能包最多多少个文件（含子目录里的文件）。
const PACKAGE_FILES_MAX: usize = 200;

/// 技能包解压后的总量上限 —— 技能是做法规范 + 几个脚本，不是代码仓库。
const PACKAGE_TOTAL_MAX: u64 = 20 * 1024 * 1024;

/// 技能包里单个文件的上限。
const PACKAGE_ENTRY_MAX: u64 = 8 * 1024 * 1024;

/// 界面里预览一个文本文件的上限。
const PREVIEW_FILE_MAX: u64 = 256 * 1024;

/// 界面里预览一张图片的上限（跟技能包单文件上限对齐）。
const PREVIEW_RAW_MAX: u64 = 8 * 1024 * 1024;

/// 写操作能落到哪一层：内置那一层是程序铺的、只读 ⇒ `None`；项目级要工作目录。
pub fn tier_dir(workdir: Option<&Path>, tier: Tier) -> Option<PathBuf> {
    match tier {
        Tier::Builtin => None,
        Tier::User => Some(user_skills_dir()),
        Tier::Project => workdir.map(|wd| wd.join(".projecty").join("skills")),
    }
}

/// 按 `tier + id` 找技能。路径**只从扫盘结果里来** —— 客户端传的 id 不是路径。
pub async fn find_skill(workdir: Option<&Path>, tier: Tier, id: &str) -> Option<Skill> {
    let id = id.trim();
    scan(workdir)
        .await
        .into_iter()
        .find(|s| s.tier == tier && s.id == id)
}

/// 技能主文件的实际路径（磁盘技能才有）。`SKILL.md` 优先，其次用户手建的小写 `skill.md`。
pub async fn entry_path(dir: &Path) -> PathBuf {
    for cand in ["SKILL.md", "skill.md"] {
        let p = dir.join(cand);
        if tokio::fs::metadata(&p).await.is_ok() {
            return p;
        }
    }
    dir.join("SKILL.md")
}

/// 技能主文件的实际路径（三档都有 —— 内置的也已经在磁盘上）。
/// `SKILL.md` 优先，其次用户手建的小写 `skill.md`。
pub async fn path_of(s: &Skill) -> PathBuf {
    entry_path(&s.dir).await
}

/// 读主文件正文。
pub async fn read_entry(s: &Skill) -> Result<String, String> {
    let p = entry_path(&s.dir).await;
    tokio::fs::read_to_string(&p)
        .await
        .map_err(|e| format!("读不了 {}：{e}", p.display()))
}

/// 保存前的检查：不能太大，且必须解析得出非空 description
/// （没有描述的技能进不了渐进披露清单，等于存了个模型看不见的文件）。
pub fn validate_body(text: &str) -> Result<(), String> {
    if text.len() > SKILL_FILE_MAX {
        return Err(format!(
            "正文超过 {} KB，太长了 —— 技能是做法规范，不是代码仓库",
            SKILL_FILE_MAX / 1024
        ));
    }
    let (_, desc) = parse_front(text);
    if desc.is_some_and(|d| !d.trim().is_empty()) {
        Ok(())
    } else {
        Err("frontmatter 里要有非空的 description —— 模型靠它判断什么时候读这个技能".to_owned())
    }
}

/// 技能包里的一个文件（相对技能目录，`/` 分隔）。
pub struct SkillFile {
    pub path: String,
    pub size: u64,
}

/// 列出技能目录里的文件（三档同一套：目录树就是技能包本体）。
///
/// 只读展示用：目录层级靠路径前缀表达，不单独返回目录项；跳过点文件 / 软链。
pub async fn list_files(s: &Skill) -> Vec<SkillFile> {
    let dir = &s.dir;
    let mut out: Vec<SkillFile> = Vec::new();
    let mut stack: Vec<(PathBuf, String, usize)> = vec![(dir.clone(), String::new(), 0)];
    while let Some((d, prefix, depth)) = stack.pop() {
        if depth > 4 || out.len() >= PACKAGE_FILES_MAX {
            continue;
        }
        let Ok(mut rd) = tokio::fs::read_dir(&d).await else {
            continue;
        };
        let mut ents: Vec<(String, bool)> = Vec::new();
        while let Ok(Some(ent)) = rd.next_entry().await {
            let name = ent.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            let Ok(ft) = ent.file_type().await else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            ents.push((name, ft.is_dir()));
        }
        ents.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, is_dir) in ents {
            let rel = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            if is_dir {
                stack.push((d.join(&name), rel, depth + 1));
            } else {
                let size = tokio::fs::metadata(d.join(&name))
                    .await
                    .map(|m| m.len())
                    .unwrap_or(0);
                out.push(SkillFile { path: rel, size });
                if out.len() >= PACKAGE_FILES_MAX {
                    break;
                }
            }
        }
    }
    out.sort_by(|a, b| {
        (a.path != "SKILL.md")
            .cmp(&(b.path != "SKILL.md"))
            .then_with(|| a.path.cmp(&b.path))
    });
    out
}

/// 把 `rel` 落到技能目录里的真实文件；`..` / 绝对路径 / 软链跳出去一律拒，
/// 界面只能看技能自己的东西。
async fn resolve_file(s: &Skill, rel: &str) -> Result<(PathBuf, u64), String> {
    let rel = rel.trim().replace('\\', "/");
    if rel.is_empty() {
        return Err("文件路径不能空".to_owned());
    }
    let dir = &s.dir;
    let parts: Vec<&str> = rel.split('/').collect();
    if parts
        .iter()
        .any(|p| p.is_empty() || *p == "." || *p == "..")
    {
        return Err("文件路径不合法".to_owned());
    }
    let dir_c = dir
        .canonicalize()
        .map_err(|e| format!("技能目录不在：{e}"))?;
    let target_c = dir_c
        .join(parts.join("/"))
        .canonicalize()
        .map_err(|_| "找不到这个文件（可能刚被删了）".to_owned())?;
    if target_c == dir_c || !target_c.starts_with(&dir_c) {
        return Err("文件路径不合法".to_owned());
    }
    let meta = tokio::fs::metadata(&target_c)
        .await
        .map_err(|e| format!("读不了这个文件：{e}"))?;
    if !meta.is_file() {
        return Err("这不是一个文件".to_owned());
    }
    Ok((target_c, meta.len()))
}

/// 读技能目录里的一个文本文件（只读预览）。
///
/// `SKILL.md` 自己也要过路径检查（目录型技能）；二进制文件不给文本预览。
pub async fn read_file(s: &Skill, rel: &str) -> Result<String, String> {
    if rel
        .trim()
        .replace('\\', "/")
        .eq_ignore_ascii_case("SKILL.md")
    {
        return read_entry(s).await;
    }
    let (path, size) = resolve_file(s, rel).await?;
    if size > PREVIEW_FILE_MAX {
        return Err(format!(
            "文件超过 {} KB，界面上不预览；需要的话直接在访达里看",
            PREVIEW_FILE_MAX / 1024
        ));
    }
    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|e| format!("读不了这个文件：{e}"))?;
    if bytes[..bytes.len().min(4096)].contains(&0) {
        return Err("这是二进制文件，界面上不预览".to_owned());
    }
    String::from_utf8(bytes).map_err(|_| "这个文件不是 UTF-8 文本".to_owned())
}

/// 读图片素材的原始字节（`assets/` 里的图直接在界面上看）。
///
/// 只放行常见图片后缀 —— 其余类型不经过这个口子，免得把任意二进制当资源吐给界面。
pub async fn read_image(s: &Skill, rel: &str) -> Result<(Vec<u8>, &'static str), String> {
    let (path, size) = resolve_file(s, rel).await?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mime = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "svg" => "image/svg+xml",
        _ => return Err("这种文件不能预览；图片支持 png / jpg / gif / webp / svg".to_owned()),
    };
    if size > PREVIEW_RAW_MAX {
        return Err(format!(
            "图片超过 {} MB，界面上不预览",
            PREVIEW_RAW_MAX / 1024 / 1024
        ));
    }
    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|e| format!("读不了这个文件：{e}"))?;
    Ok((bytes, mime))
}

/// 这个调用名是不是某个内置技能（用来判断用户 / 项目级副本有没有盖住内置版本）。
pub async fn is_builtin_name(name: &str) -> bool {
    builtin_skills().await.iter().any(|s| s.name == name)
}

/// 把内置技能**整个目录**复制一份到用户级 / 项目级（「复制到我的技能」）。
///
/// 目录名用内置的目录名（跟调用键一致），副本在同名去重里盖住内置版本；
/// 删掉副本，内置版本就重新出现 —— 这就是「还原内置」。
/// 把用户输入的名字变成目录名：字母数字（含中文）保留，空白/标点变 `-`。
fn slugify(name: &str) -> String {
    let mut out = String::new();
    for c in name.trim().chars() {
        if c.is_alphanumeric() || c == '_' {
            out.extend(c.to_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_matches('-');
    if out.is_empty() {
        "skill".to_owned()
    } else {
        out.to_owned()
    }
}

/// 压缩包里的技能目录名：保留中文 / 字母 / 数字，拒绝路径分隔符和控制字符。
fn dir_name_of(raw: &str) -> Result<String, String> {
    let name = raw.trim();
    if name.is_empty() || name == "." || name == ".." {
        return Err("技能目录名不能空".to_owned());
    }
    if name.chars().count() > 64 {
        return Err("技能目录名太长（上限 64 个字符）".to_owned());
    }
    if name.chars().any(|c| {
        c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
    }) {
        return Err(format!("技能目录名「{name}」里有不能用的字符"));
    }
    Ok(name.to_owned())
}

/// 从一个 zip 安装技能包。
///
/// 格式按业界常见的 skill 包约定：
/// ```text
/// my-skill/
///   SKILL.md        # 必须；frontmatter 里要有 description
///   scripts/…       # 可选
///   references/…    # 可选
/// ```
/// `SKILL.md` 也可以直接放在压缩包根上（不再套一层目录）。`__MACOSX` / `.DS_Store`
/// 这类 Finder 垃圾直接忽略；路径穿越、软链、超量文件、超大解压量一律拒。
/// 先解到同级临时目录、全部成功再换上去 —— 失败不会留下半截技能。
pub fn import_zip(
    workdir: Option<&Path>,
    tier: Tier,
    bytes: &[u8],
    replace: bool,
) -> Result<Skill, String> {
    if tier == Tier::Builtin {
        return Err("内置这一层不能安装技能".to_owned());
    }
    let root =
        tier_dir(workdir, tier).ok_or_else(|| "项目级技能要先把会话绑到一个工作目录".to_owned())?;

    struct Ent {
        idx: usize,
        rel: String,
        dir: bool,
        size: u64,
        mode: Option<u32>,
    }

    let mut zip =
        zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| format!("不是有效的 zip：{e}"))?;
    if zip.len() == 0 {
        return Err("压缩包是空的".to_owned());
    }
    if zip.len() > PACKAGE_FILES_MAX {
        return Err(format!("压缩包里文件太多（上限 {} 个）", PACKAGE_FILES_MAX));
    }

    let mut ents: Vec<Ent> = Vec::new();
    let mut total: u64 = 0;
    for i in 0..zip.len() {
        let f = zip
            .by_index(i)
            .map_err(|e| format!("压缩包第 {} 项读不了：{e}", i + 1))?;
        if f.name().is_empty() {
            continue;
        }
        let Some(path) = f.enclosed_name() else {
            return Err("压缩包里有不安全的路径（绝对路径或 ..），换一个包".to_owned());
        };
        let parts: Vec<String> = path
            .components()
            .filter_map(|c| match c {
                Component::Normal(s) => Some(s.to_string_lossy().to_string()),
                _ => None,
            })
            .collect();
        if parts.is_empty() {
            continue;
        }
        if parts[0] == "__MACOSX" || parts.last().is_some_and(|n| n == ".DS_Store") {
            continue;
        }
        let rel = parts.join("/");
        let dir = f.is_dir();
        let size = f.size();
        let mode = f.unix_mode();
        if mode.is_some_and(|m| m & 0o170000 == 0o120000) {
            return Err(format!("压缩包里不能有软链：{rel}"));
        }
        if !dir {
            if size > PACKAGE_ENTRY_MAX {
                return Err(format!(
                    "「{rel}」超过 {} MB，技能包不该这么大",
                    PACKAGE_ENTRY_MAX / 1024 / 1024
                ));
            }
            total = total.saturating_add(size);
            if total > PACKAGE_TOTAL_MAX {
                return Err(format!(
                    "解压后超过 {} MB，技能包不该这么大",
                    PACKAGE_TOTAL_MAX / 1024 / 1024
                ));
            }
        }
        ents.push(Ent {
            idx: i,
            rel,
            dir,
            size,
            mode,
        });
    }

    // 入口：必须恰好一个 SKILL.md，在包根或唯一的一层技能目录里。
    let entries: Vec<&Ent> = ents
        .iter()
        .filter(|e| {
            !e.dir
                && e.rel
                    .rsplit('/')
                    .next()
                    .is_some_and(|n| n.eq_ignore_ascii_case("skill.md"))
        })
        .collect();
    let entry = match entries.as_slice() {
        [one] => *one,
        [] => return Err("压缩包里没有 SKILL.md —— 技能目录至少要有一个入口文件".to_owned()),
        _ => return Err("压缩包里有多个 SKILL.md —— 一次只能装一个技能".to_owned()),
    };
    let prefix = entry
        .rel
        .rsplit_once('/')
        .map(|(p, _)| p.to_owned())
        .unwrap_or_default();
    if !prefix.is_empty() {
        let want = format!("{prefix}/");
        if ents
            .iter()
            .any(|e| e.rel != prefix && !e.rel.starts_with(&want))
        {
            return Err("压缩包里不止一个技能目录 —— 一次只能装一个技能".to_owned());
        }
    }
    let inside = |rel: &str| -> String {
        if prefix.is_empty() {
            rel.to_owned()
        } else {
            rel.strip_prefix(&format!("{prefix}/"))
                .unwrap_or(rel)
                .to_owned()
        }
    };

    // 先校验入口正文：frontmatter 决定调用名 / 描述，不通过就不落盘。
    let mut text = String::new();
    {
        let f = zip
            .by_index(entry.idx)
            .map_err(|e| format!("SKILL.md 读不了：{e}"))?;
        f.take(SKILL_FILE_MAX as u64 + 1)
            .read_to_string(&mut text)
            .map_err(|e| format!("SKILL.md 不是 UTF-8 文本：{e}"))?;
    }
    if text.len() > SKILL_FILE_MAX {
        return Err(format!("SKILL.md 超过 {} KB", SKILL_FILE_MAX / 1024));
    }
    validate_body(&text)?;
    let (name, desc) = parse_front(&text);
    let name = name.filter(|s| !s.trim().is_empty());
    let description = desc.unwrap_or_default().trim().to_owned();
    // 目录名跟调用名走：同名技能只会有一个目录，扫盘去重不会出现两套。
    let id = match name.as_deref() {
        Some(n) => slugify(n),
        None if !prefix.is_empty() => dir_name_of(prefix.rsplit('/').next().unwrap_or_default())?,
        None => "skill".to_owned(),
    };
    if id.chars().count() > 64 {
        return Err("frontmatter 里的 name 太长（目录名上限 64 个字符）".to_owned());
    }
    let target = root.join(&id);
    let exists = std::fs::symlink_metadata(&target).is_ok();
    if exists && !replace {
        return Err(format!(
            "已经有同名技能「{id}」了；勾选「覆盖同名技能」会整包替换（旧文件删除）"
        ));
    }

    std::fs::create_dir_all(&root)
        .map_err(|e| format!("建不了技能目录 {}：{e}", root.display()))?;
    let tmp = root.join(format!(
        ".import-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir(&tmp).map_err(|e| format!("建不了临时目录：{e}"))?;

    let mut extract = || -> Result<(), String> {
        let mut written: u64 = 0;
        for e in &ents {
            let rel = inside(&e.rel);
            if rel.is_empty() {
                continue;
            }
            let out = tmp.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
            if e.dir {
                std::fs::create_dir_all(&out).map_err(|err| format!("解压目录失败：{err}"))?;
                continue;
            }
            if let Some(parent) = out.parent() {
                std::fs::create_dir_all(parent).map_err(|err| format!("解压目录失败：{err}"))?;
            }
            let mut buf = Vec::with_capacity(e.size.min(PACKAGE_ENTRY_MAX) as usize);
            let f = zip
                .by_index(e.idx)
                .map_err(|err| format!("「{rel}」读不了：{err}"))?;
            f.take(PACKAGE_ENTRY_MAX + 1)
                .read_to_end(&mut buf)
                .map_err(|err| format!("「{rel}」解压失败：{err}"))?;
            if buf.len() as u64 > PACKAGE_ENTRY_MAX {
                return Err(format!(
                    "「{rel}」解压后超过 {} MB",
                    PACKAGE_ENTRY_MAX / 1024 / 1024
                ));
            }
            written = written.saturating_add(buf.len() as u64);
            if written > PACKAGE_TOTAL_MAX {
                return Err(format!(
                    "解压后超过 {} MB，技能包不该这么大",
                    PACKAGE_TOTAL_MAX / 1024 / 1024
                ));
            }
            std::fs::write(&out, &buf).map_err(|err| format!("写不了 {rel}：{err}"))?;
            #[cfg(unix)]
            if e.mode.is_some_and(|m| m & 0o111 != 0) {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o755));
            }
        }
        Ok(())
    };

    if let Err(e) = extract() {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(e);
    }

    // 覆盖：旧目录先挪到一边，新目录换上去；失败就把旧的挪回来。
    let trash = root.join(format!(".old-{id}-{}", std::process::id()));
    if exists && std::fs::rename(&target, &trash).is_err() {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err("旧技能目录挪不开，可能正被别的程序占用".to_owned());
    }
    if let Err(e) = std::fs::rename(&tmp, &target) {
        let _ = std::fs::remove_dir_all(&tmp);
        if exists {
            let _ = std::fs::rename(&trash, &target);
        }
        return Err(format!("装不进去：{e}"));
    }
    if exists {
        let _ = std::fs::remove_dir_all(&trash);
    }
    tracing::info!(tier = tier.key(), id = %id, files = ents.len(), "安装技能包");

    Ok(Skill {
        id: id.clone(),
        title: title_of(&text).unwrap_or_else(|| id.clone()),
        name: name.unwrap_or_else(|| id.clone()),
        description,
        tier,
        dir: target,
        internal: parse_flag(&text, "internal"),
        // 新装的默认开；`scan()` 会按 `skills-disabled.json` 统一覆盖。
        enabled: true,
    })
}

/// 删一个磁盘技能（内置只读）。只删「技能根目录的直接子目录」，
/// 软链解析后不在原位的一律拒 —— 界面里点删除，不能把别处的东西删了。
pub async fn delete_skill(workdir: Option<&Path>, tier: Tier, id: &str) -> Result<(), String> {
    if tier == Tier::Builtin {
        return Err("内置技能删不了（它跟着程序走）".to_owned());
    }
    let root =
        tier_dir(workdir, tier).ok_or_else(|| "项目级技能要先把会话绑到一个工作目录".to_owned())?;
    let s = find_skill(workdir, tier, id)
        .await
        .ok_or_else(|| "找不到这个技能（可能刚被删或改名），刷新一下".to_owned())?;
    let dir = &s.dir;
    let root_c = root
        .canonicalize()
        .map_err(|e| format!("技能根目录 {} 不在：{e}", root.display()))?;
    let dir_c = dir
        .canonicalize()
        .map_err(|e| format!("技能目录 {} 不在：{e}", dir.display()))?;
    if dir_c.parent() != Some(root_c.as_path()) {
        return Err("这个技能目录不在原位（可能是软链），不在界面里删".to_owned());
    }
    tokio::fs::remove_dir_all(&dir_c)
        .await
        .map_err(|e| format!("删不掉 {}：{e}", dir_c.display()))?;
    tracing::info!(tier = tier.key(), id = %s.id, "删除技能");
    Ok(())
}

/// frontmatter 块（两个定界符之间的内容）。没有 ⇒ `None`。
///
/// ⚠️⚠️ 判据要容忍**编辑器对 markdown 的就地改写**：2026-10-18 实测，用户的编辑器
///    保存时把行首 `---` 转义成了 `\---`、行尾加上硬换行空格 —— 原样按 `---` 匹配会
///    **静默解析失败**，然后拿「第一行」当技能名，产出一条 name 为 `\---` 的垃圾技能
///    混进每次对话的清单。所以：开头/结尾的定界符都认转义版，行尾空格在取值处 trim。
fn front_block(text: &str) -> Option<&str> {
    let t = text.trim_start();
    let rest = t.strip_prefix("---").or_else(|| t.strip_prefix("\\---"))?;
    let end = rest.find("\n---").or_else(|| rest.find("\n\\---"))?;
    Some(&rest[..end])
}

/// 去掉 frontmatter 之后的正文（技能中心渲染用）。
/// 没 frontmatter / frontmatter 没闭合 ⇒ 原样返回去掉前导空白的全文。
pub fn content_of(text: &str) -> &str {
    let t = text.trim_start();
    let Some(rest) = t.strip_prefix("---").or_else(|| t.strip_prefix("\\---")) else {
        return t;
    };
    let Some(end) = rest.find("\n---").or_else(|| rest.find("\n\\---")) else {
        return t;
    };
    let after = &rest[end..];
    let after = after
        .strip_prefix("\n---")
        .or_else(|| after.strip_prefix("\n\\---"))
        .unwrap_or(after);
    after.trim_start_matches(['\r', '\n']).trim_start()
}

/// 正文第一个一级标题：内置技能的界面标题（frontmatter 的 `name` 是调用键）。
fn title_of(text: &str) -> Option<String> {
    let line = content_of(text).lines().find(|l| !l.trim().is_empty())?;
    let title = line.trim().strip_prefix("# ")?.trim();
    (!title.is_empty()).then(|| title.to_owned())
}

/// 像样的值：非空、不是「光有横线 / 转义符」的残渣（`\---` 这类）。
fn sane(s: &str) -> bool {
    !s.trim().is_empty()
        && s.trim()
            .chars()
            .any(|c| !matches!(c, '-' | '\\' | ' ' | '\t'))
}

/// frontmatter 里的布尔开关（`internal: true`）。没有 frontmatter / 没写 = false。
fn parse_flag(text: &str, key: &str) -> bool {
    let Some(block) = front_block(text) else {
        return false;
    };
    block.lines().any(|line| {
        let Some((k, v)) = line.trim().split_once(':') else {
            return false;
        };
        k.trim() == key
            && matches!(
                v.trim()
                    .trim_matches(['"', '\''])
                    .trim()
                    .to_ascii_lowercase()
                    .as_str(),
                "true" | "yes" | "on" | "1"
            )
    })
}

/// 从技能正文取 `(name, description)`：有 frontmatter 按 frontmatter；
/// 没有就退到「首个非空行当名字、下一行非标题当描述」。
fn parse_front(text: &str) -> (Option<String>, Option<String>) {
    if let Some(block) = front_block(text) {
        let mut name = None;
        let mut desc = None;
        for line in block.lines() {
            let line = line.trim();
            let Some((k, v)) = line.split_once(':') else {
                continue;
            };
            let v = v.trim().trim_matches(['"', '\'']).trim();
            if !sane(v) {
                continue;
            }
            match k.trim() {
                "name" => name = Some(v.to_owned()),
                "description" => desc = Some(v.to_owned()),
                _ => {}
            }
        }
        if name.is_some() || desc.is_some() {
            return (name, desc);
        }
    }
    // 没有 frontmatter：第一行当名字（剥掉 markdown 标题符号），第一个非标题非空行当描述。
    let t = text.trim_start();
    let mut lines = t.lines().map(str::trim).filter(|l| !l.is_empty());
    let name = lines
        .next()
        .map(|l| l.trim_start_matches('#').trim().to_owned())
        .filter(|s| sane(s));
    let desc = lines
        .find(|l| !l.starts_with('#'))
        .map(str::to_owned)
        .filter(|s| sane(s));
    (name, desc)
}

/// 提示里的**紧凑清单**（渐进披露的「披露」那一半）。
///
/// 超预算就**从后往前丢**（项目级排最后，先丢它），并在末尾说明丢了多少 ——
/// 宁可少列，也不能让清单把上下文预算吃光。
pub fn discover_text(skills: &[Skill]) -> String {
    let mut out = String::from(
        "## 技能（skills）\n\
         带着几份「技能」—— 特定场景的做法规范。接到对应的活，先用 read_skill 把它的正文\
         读出来再动手；技能里的规则比我上面的通用说明更具体，冲突时以技能为准。\
         别一次读多份，用哪个读哪个。\n",
    );
    let mut skipped = 0usize;
    for s in skills {
        let tag = match s.tier {
            Tier::Builtin => "",
            Tier::User => "（用户级）",
            Tier::Project => "（项目级）",
        };
        let line = format!(
            "- {}{} —— {}\n",
            s.name,
            tag,
            clip(&s.description, SKILL_DESC_MAX)
        );
        if out.len() + line.len() > SKILL_LIST_MAX {
            skipped += 1;
            continue;
        }
        out.push_str(&line);
    }
    if skipped > 0 {
        out.push_str(&format!(
            "（还有 {skipped} 个技能这次没列进来 —— 上下文放不下。需要时可以问用户，或先读上面列出的）\n"
        ));
    }
    out
}

/// `read_skill` 工具：读一个技能的正文（主文件或同目录下的别的文件）。
pub fn read_skill_tool(skills: Arc<Vec<Skill>>) -> DynamicTool {
    DynamicTool::new(
        ToolName::new("read_skill").expect("工具名非空"),
        prompts::DESC_READ_SKILL,
        json!({
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "技能名（系统提示「技能」清单里的）" },
                "file": { "type": "string", "description": "同一技能目录下的某个文件（相对路径），不填 = 主文件 SKILL.md" }
            },
            "required": ["name"]
        }),
        move |args: Value| {
            let skills = skills.clone();
            Box::pin(async move {
                let name = json::text(&args, "name");
                let file = json::opt_text(&args, "file");
                read_skill_in(&skills, name, file)
                    .await
                    .map(ToolOutput::text)
            })
        },
    )
}

/// 读一个技能的正文。纯逻辑（工具壳见 `read_skill_tool`），可单测。
pub async fn read_skill_in(
    skills: &[Skill],
    name: &str,
    file: Option<&str>,
) -> Result<String, ToolExecutionError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(ToolExecutionError::invalid_args("要给技能名（name）"));
    }
    let Some(s) = skills.iter().find(|s| s.name == name) else {
        let have: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
        // 后半句是给「调错工具」兜底的：2026-10-27 用户报 agent 把文档名当技能名塞进来
        // （OfficeCLI 的工具说明要求先跑 `load_skill word`，它调成了我们这个 `read_skill`）。
        return Err(ToolExecutionError::invalid_args(format!(
            "没有叫「{name}」的技能。现在有的：{}。\
             ⚠️ 读**文件内容**用 `read_file`；读 Office 文档（docx/xlsx/pptx）的处理规范用 \
             `officecli` 工具里的 `load_skill word|excel|pptx` —— 那是它的一条命令，不是这个工具。",
            if have.is_empty() {
                "（一个都没有）".to_owned()
            } else {
                have.join("、")
            }
        )));
    };
    let rel = file
        .map(str::trim)
        .filter(|f| !f.is_empty())
        .unwrap_or("SKILL.md");
    let path = skill_file_in(&s.dir, rel)?;
    let bytes = tokio::fs::read(&path).await.map_err(|e| {
        ToolExecutionError::other(format!("读不了 {rel}（{}）：{e}", path.display()))
    })?;
    let truncated = bytes.len() > SKILL_READ_MAX;
    let slice = &bytes[..bytes.len().min(SKILL_READ_MAX)];
    if slice[..slice.len().min(8192)].contains(&0) {
        return Err(ToolExecutionError::other(format!(
            "{rel} 是二进制文件，读不了。技能目录里放文本（.md / .txt / 代码）。"
        )));
    }
    let mut text = String::from_utf8_lossy(slice).to_string();
    if truncated {
        text.push_str(&format!(
            "\n\n……（文件比 {SKILL_READ_MAX} 字节大，只给了前面一截）"
        ));
    }
    Ok(format!("{rel} 的内容：\n{text}"))
}

/// 技能目录内的文件定位：**只认这个技能自己目录里的相对路径**。
///
/// ⚠️ 这里**故意不走 `files::resolve`**：用户级技能（`~/.projecty/skills`）本来就在
///    工作目录外，按工作目录划边界会把所有用户级技能挡在授权框后面，技能机制直接废掉。
///    代价是技能内容不过「敏感文件」那一问 —— 技能是用户自己放的文档，跟代码同档，
///    不按密钥防。边界由「必须 canonicalize 后仍在该技能目录内」保证。
fn skill_file_in(dir: &Path, rel: &str) -> Result<PathBuf, ToolExecutionError> {
    let p = Path::new(rel);
    if p.is_absolute() || rel.contains("..") {
        return Err(ToolExecutionError::invalid_args(format!(
            "{rel} 不在技能目录里（只接受这个技能自己目录下的相对路径）"
        )));
    }
    let base = dir
        .canonicalize()
        .map_err(|e| ToolExecutionError::other(format!("技能目录 {} 不在：{e}", dir.display())))?;
    let full = dir
        .join(p)
        .canonicalize()
        .map_err(|e| ToolExecutionError::other(format!("技能里没有 {rel} 这个文件：{e}")))?;
    if !full.starts_with(&base) {
        return Err(ToolExecutionError::invalid_args(format!(
            "{rel} 指向技能目录之外（软链逃逸），不读"
        )));
    }
    Ok(full)
}

/// `create_skill`：新建一个技能目录与 SKILL.md。与更新工具共用层级、权限和正文校验；
/// 原子创建，目标已存在或已有同名可见技能时拒绝，不留下半成品。
pub fn create_skill_tool(ctx: local::ToolCtx, workdir: Option<PathBuf>) -> DynamicTool {
    DynamicTool::new(
        ToolName::new("create_skill").expect("工具名非空"),
        prompts::DESC_CREATE_SKILL,
        json!({
            "type": "object",
            "properties": {
                "tier": { "type": "string", "description": "user（跨项目）或 project（当前工作目录）" },
                "id": { "type": "string", "description": "技能目录名，如 review-helper；与 frontmatter 的 name 一致" },
                "body": { "type": "string", "description": "完整 SKILL.md，含 name 和非空 description" }
            },
            "required": ["tier", "id", "body"]
        }),
        move |args: Value| {
            let ctx = ctx.clone();
            let workdir = workdir.clone();
            Box::pin(async move {
                let tier = json::text(&args, "tier");
                let id = json::text(&args, "id");
                let body = json::text(&args, "body");
                gate_write_skill(&ctx, tier, id).await?;
                create_skill_in(workdir.as_deref(), tier, id, body)
                    .await
                    .map(ToolOutput::text)
            })
        },
    )
}

pub async fn create_skill_in(
    workdir: Option<&Path>,
    tier: &str,
    id: &str,
    body: &str,
) -> Result<String, ToolExecutionError> {
    let tier = Tier::parse(tier)
        .filter(|t| *t != Tier::Builtin)
        .ok_or_else(|| {
            ToolExecutionError::invalid_args("tier 只认 user / project（内置技能只读）")
        })?;
    let id = dir_name_of(id).map_err(ToolExecutionError::invalid_args)?;
    if id == "skill" || id.starts_with('.') {
        return Err(ToolExecutionError::invalid_args(
            "技能 id 不能是 skill、点目录或空目录名",
        ));
    }
    validate_body(body).map_err(ToolExecutionError::invalid_args)?;
    let (name, _) = parse_front(body);
    if name.as_deref().map(str::trim) != Some(id.as_str()) {
        return Err(ToolExecutionError::invalid_args(
            "frontmatter 的 name 必须和 id 完全一致，避免调用名与目录名对不上",
        ));
    }
    if scan(workdir).await.iter().any(|s| s.name == id) {
        return Err(ToolExecutionError::invalid_args(format!(
            "已经有叫「{id}」的技能了。要迭代它请用 write_skill，别另建同名副本"
        )));
    }
    let root = tier_dir(workdir, tier).ok_or_else(|| {
        ToolExecutionError::invalid_args("项目级技能需要工作目录；当前会话没有工作目录")
    })?;
    let target = root.join(&id);
    if tokio::fs::symlink_metadata(&target).await.is_ok() {
        return Err(ToolExecutionError::invalid_args(format!(
            "「{id}」目录已经存在，未覆盖它"
        )));
    }
    let tmp = root.join(format!(
        ".create-{id}-{}-{}",
        std::process::id(),
        thread_hash()
    ));
    if tokio::fs::symlink_metadata(&tmp).await.is_ok() {
        return Err(ToolExecutionError::other(
            "上次创建留下了临时目录，请重试前先检查它",
        ));
    }
    tokio::fs::create_dir_all(&tmp).await.map_err(|e| {
        ToolExecutionError::other(format!("建不了技能临时目录 {}：{e}", tmp.display()))
    })?;
    if let Err(e) = tokio::fs::write(tmp.join("SKILL.md"), body).await {
        let _ = tokio::fs::remove_dir_all(&tmp).await;
        return Err(ToolExecutionError::other(format!(
            "写入 SKILL.md 失败：{e}"
        )));
    }
    // `rename` 不会覆盖一个非空目录；已存在目录时明确回滚我们的临时目录。
    if let Err(e) = tokio::fs::rename(&tmp, &target).await {
        let _ = tokio::fs::remove_dir_all(&tmp).await;
        let msg = if tokio::fs::symlink_metadata(&target).await.is_ok() {
            format!("「{id}」目录已经存在，未覆盖它")
        } else {
            format!("技能目录创建失败：{e}")
        };
        return Err(ToolExecutionError::other(msg));
    }
    Ok(format!(
        "已新建「{id}」（{} 级，{}）。下次执行生效。",
        tier.key(),
        target.join("SKILL.md").display()
    ))
}

/// `write_skill` 工具：**改一个已有技能**的主文件。只许改 **用户级 / 项目级**，
/// 内置技能只读、不让 agent 迭代（2026-10-26 用户拍板）。
///
/// 流程（用户要的「改前备份、改完覆盖、不留同名第二份」）：
///   1. 按 `tier + id` 找到技能（路径只从扫盘结果来，**不信客户端传路径**）；
///   2. 把现在的 `SKILL.md` 备份成 `SKILL.md.bak`（改坏了能还）；
///   3. `validate_body` 校验（description 非空、没超大小）；
///   4. 整个正文**一次性写回原路径**（覆盖原技能，目录每次执行现扫 ⇒ 下次执行生效）。
///
/// ⚠️ 为什么是新工具而不是让模型用普通文件工具直接改 `~/.projecty/skills/...`：那条路
///    失控 —— 能写进内置层、没校验、没备份。这个工具把「只许写哪两层、改前要备份、
///    写完要能通过校验」都钉死在后端。
///
/// 权限（2026-10-28 收口）：只读档不给写；**用户级要授权** —— 它在 `~/.projecty/skills`，
/// 既在工作目录之外（快照救不回来），改完还会进**每条连接**的系统提示，等于往以后
/// 每一次对话里塞话。项目级在工作目录里、有快照兜底，不问。
pub fn write_skill_tool(ctx: local::ToolCtx, workdir: Option<PathBuf>) -> DynamicTool {
    DynamicTool::new(
        ToolName::new("write_skill").expect("工具名非空"),
        prompts::DESC_WRITE_SKILL,
        json!({
            "type": "object",
            "properties": {
                "tier": { "type": "string", "description": "技能层级：user（跨项目）或 project（跟当前工作目录）。内置 builtin 只读，传它会报错。" },
                "id": { "type": "string", "description": "技能的目录名（技能中心里那条的稳定 id）" },
                "body": { "type": "string", "description": "SKILL.md 的完整新正文（含 frontmatter）" }
            },
            "required": ["tier", "id", "body"]
        }),
        move |args: Value| {
            let ctx = ctx.clone();
            let workdir = workdir.clone();
            Box::pin(async move {
                let tier = json::text(&args, "tier");
                let id = json::text(&args, "id");
                let body = json::text(&args, "body");
                gate_write_skill(&ctx, tier, id).await?;
                write_skill_in(workdir.as_deref(), tier, id, body)
                    .await
                    .map(ToolOutput::text)
            })
        },
    )
}

/// 写技能之前的那道门（权限档 + 用户级要授权）。工具壳走它，单测也走它 ——
/// 判据只有这一份。
async fn gate_write_skill(
    ctx: &local::ToolCtx,
    tier: &str,
    id: &str,
) -> Result<(), ToolExecutionError> {
    ctx.ensure_writable("改技能")?;
    if Tier::parse(tier) == Some(Tier::User) {
        ctx.ask(
            "write_skill",
            id,
            format!("改写用户级技能「{id}」—— 所有连接、以后的每一轮都会看到它"),
        )
        .await?;
    }
    Ok(())
}

/// 改一个已有技能的主文件。纯逻辑（工具壳见 `write_skill_tool`），可单测。
pub async fn write_skill_in(
    workdir: Option<&Path>,
    tier: &str,
    id: &str,
    body: &str,
) -> Result<String, ToolExecutionError> {
    // ── 层级：内置只读，不让 agent 迭代；只认 user / project ──
    let tier = Tier::parse(tier).ok_or_else(|| {
        ToolExecutionError::invalid_args("tier 只认 user / project（内置技能只读，不能改）")
    })?;
    if tier == Tier::Builtin {
        return Err(ToolExecutionError::invalid_args(
            "内置技能是只读的，不让改 —— 要改先把它复制成用户级副本，改那份",
        ));
    }

    // ── 找技能（tier + id；路径只从扫盘来）──
    let id = id.trim();
    if id.is_empty() {
        return Err(ToolExecutionError::invalid_args("要给技能 id（目录名）"));
    }
    let s = find_skill(workdir, tier, id).await.ok_or_else(|| {
        ToolExecutionError::invalid_args(format!("{} 层级里没有 id 为「{id}」的技能", tier.key()))
    })?;

    // ── 校验新正文（description 非空、没超大小）—— 先校验再动备份，别为了一个存不进去的
    //    正文把原来的备份也覆盖了 ──
    validate_body(body).map_err(ToolExecutionError::invalid_args)?;

    // ── 备份现在的主文件 → SKILL.md.bak（改坏了能还）──
    let entry = entry_path(&s.dir).await;
    let backup = s.dir.join("SKILL.md.bak");
    if tokio::fs::metadata(&entry).await.is_ok() {
        tokio::fs::copy(&entry, &backup)
            .await
            .map_err(|e| ToolExecutionError::other(format!("备份现在的 SKILL.md 失败：{e}")))?;
    }

    // ── 写回原路径（覆盖；目录每次执行现扫 ⇒ 下次生效）──
    tokio::fs::write(&entry, body)
        .await
        .map_err(|e| ToolExecutionError::other(format!("写 {} 失败：{e}", entry.display())))?;

    Ok(format!(
        "已改「{}」（{} 级）。原文件备份在 {}；目录每次执行现扫，下次执行生效。",
        s.name,
        tier.key(),
        backup.display()
    ))
}

/// 截到 `max` 个字符（按 char 数，别把 UTF-8 拦腰砍爆），超了加省略号。
///
/// ⚠️ 实现只有一份（[`crate::text::clip`]）—— 这里留着这个薄包装只因为调用点在本模块
/// 的若干处读起来更短；**别再往这里加逻辑**，要改去 `text.rs` 改。
fn clip(s: &str, max: usize) -> String {
    crate::text::clip(s, max)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("projecty-skill-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    /// `write_skill` 的那道门：只读档一律拒；用户级要授权（无人值守 ⇒ 拒）；
    /// 项目级在工作目录里、有快照兜底 ⇒ 不问。
    #[tokio::test]
    async fn gate_write_skill_follows_access_and_tier() {
        let dir = tmp("gate");
        let ctx_for = |access: local::Access, run_id: &str| local::ToolCtx {
            root: dir.clone(),
            status: std::sync::Arc::new(crate::status::Status::new(&[])),
            run_id: run_id.to_owned(),
            conn: "c".to_owned(),
            access,
            cloud_access: Default::default(),
            thread_id: None,
            im: None,
        };

        // ① 只读：写类工具直接拒，问都不问
        let e = gate_write_skill(&ctx_for(local::Access::ReadOnly, "r1"), "project", "x")
            .await
            .unwrap_err();
        assert!(e.message().contains("只读"), "{}", e.message());

        // ② 用户级：要授权 ⇒ 无人值守（没人可答）就该拒
        let ctx = ctx_for(local::Access::WorkdirWrite, "r2");
        ctx.status.mark_unattended("r2");
        let e = gate_write_skill(&ctx, "user", "x").await.unwrap_err();
        assert!(
            e.message().contains("无人值守") || e.message().contains("跳过"),
            "{}",
            e.message()
        );

        // ③ 项目级：不问，直接过（同一个无人值守现场）
        assert!(gate_write_skill(&ctx, "project", "x").await.is_ok());
    }

    /// frontmatter 解析：有按 frontmatter，没有退到标题 + 首行。
    #[test]
    fn parse_front_reads_frontmatter_or_falls_back() {
        let (n, d) = parse_front("---\nname: a-b\ndescription: 什么时候读我\n---\n\n正文");
        assert_eq!(n.as_deref(), Some("a-b"));
        assert_eq!(d.as_deref(), Some("什么时候读我"));

        let (n, d) = parse_front("# 标题名\n\n这是描述一行\n\n正文");
        assert_eq!(n.as_deref(), Some("标题名"));
        assert_eq!(d.as_deref(), Some("这是描述一行"));

        assert_eq!(parse_front(""), (None, None));

        // ⚠️ 编辑器就地改写：行首 `---` 被转义成 `\---`、行尾硬换行空格 —— 也要解析对，
        //    否则会静默产出一条 name 为 `\---` 的垃圾技能（2026-10-18 实测踩到）。
        let (n, d) = parse_front("\\---  \nname: esc  \ndescription: 转义也行  \n\\---\n正文");
        assert_eq!(n.as_deref(), Some("esc"));
        assert_eq!(d.as_deref(), Some("转义也行"));
        // 解析不出来时名字不能是横线残渣（宁可没有，也不能给个 `\---` 进清单）
        let (n, _) = parse_front("\\---  \n坏掉的 frontmatter");
        assert!(
            n.is_none() || !n.as_deref().unwrap().starts_with('\\'),
            "{n:?}"
        );

        // 布尔开关（internal: true ⇒ 只给模型自动读、不进 / 面板）
        assert!(parse_flag(
            "---\nname: a\ninternal: true\n---\n正文",
            "internal"
        ));
        assert!(parse_flag(
            "---\nname: a\ninternal: \"yes\"\n---\n",
            "internal"
        ));
        assert!(!parse_flag("---\nname: a\n---\n正文", "internal"));
        assert!(!parse_flag("没有 frontmatter", "internal"));
    }

    /// 正文剥离 frontmatter：普通 / 转义 / 没闭合三种形态；标题取第一个一级标题。
    #[test]
    fn content_of_strips_frontmatter() {
        assert_eq!(
            content_of("---\nname: a\n---\n\n# 标题\n正文"),
            "# 标题\n正文"
        );
        assert_eq!(content_of("\\---  \nname: a\n\\---\n\n# 标题"), "# 标题");
        assert_eq!(content_of("没有 frontmatter"), "没有 frontmatter");
        assert_eq!(
            content_of("---\nname: a\n没有闭合"),
            "---\nname: a\n没有闭合"
        );
        assert_eq!(
            title_of("---\nname: a\n---\n\n# 中文标题\n正文"),
            Some("中文标题".into())
        );
        assert_eq!(title_of("---\nname: a\n---\n正文"), None);
    }

    /// 扫一个技能目录：子目录 = 技能；没 SKILL.md 的跳过；非目录条目跳过；大小写入口都认。
    #[tokio::test]
    async fn scan_dir_picks_up_subdirs_only() {
        let root = tmp("scan");
        let a = root.join("alpha");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::write(
            a.join("SKILL.md"),
            "---\nname: alpha\ndescription: 甲技能\ninternal: true\n---\n正文",
        )
        .unwrap();
        let b = root.join("beta");
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(b.join("skill.md"), "# beta\n\n乙技能").unwrap();
        std::fs::create_dir_all(root.join("gamma")).unwrap(); // 没有入口文件
        std::fs::write(root.join("stray.md"), "不在子目录里，不算").unwrap();
        let extra = a.join("notes.md");
        std::fs::write(&extra, "附加文件").unwrap();

        let mut out = Vec::new();
        scan_dir(&root, Tier::Project, &mut out).await;
        assert_eq!(out.len(), 2, "{out:?}");
        assert_eq!(out[0].id, "alpha", "id 是目录名");
        assert_eq!(out[0].name, "alpha");
        assert_eq!(out[0].description, "甲技能");
        assert!(out[0].internal, "frontmatter internal: true 要读出来");
        assert_eq!(out[1].name, "beta", "小写入口也认");
        assert_eq!(out[1].title, "beta", "没有一级标题就退回 name");
        assert_eq!(out[1].description, "乙技能");
        assert!(!out[1].internal, "没写就是 false");

        let _ = std::fs::remove_dir_all(&root);
    }

    /// 内置 3 条全部带描述（没描述的进不了清单，等于白编译）。
    /// ⚠️ `scan(None)` 还会带上用户级目录里的（测试机 `/tmp/skills` 之类）⇒ 只断言内置这一档。
    #[tokio::test]
    async fn builtin_skills_all_have_descriptions() {
        let all = scan(None).await;
        let builtins: Vec<&Skill> = all.iter().filter(|s| s.tier == Tier::Builtin).collect();
        assert_eq!(builtins.len(), 3, "{builtins:?}");
        for s in &builtins {
            assert!(!s.description.trim().is_empty(), "{} 没有描述", s.name);
            assert!(
                s.description.chars().count() <= 200,
                "{} 描述太长：{}",
                s.name,
                s.description
            );
            // 内置也是磁盘上的一个**目录**（和磁盘技能同一形状）：入口在里面，且能列出文件。
            assert!(
                s.dir.is_dir(),
                "{} 该是一个落盘的目录：{}",
                s.name,
                s.dir.display()
            );
            assert!(entry_path(&s.dir).await.is_file(), "{} 主文件不在", s.name);
        }
        // 内置技能都该出现在输入框 `/` 面板里；`internal: true` 的只给模型读，目前没有。
        let internal: Vec<&str> = builtins
            .iter()
            .filter(|s| s.internal)
            .map(|s| s.id.as_str())
            .collect();
        assert!(internal.is_empty(), "{internal:?}");
        // 内置的调用键是英文 slug，界面标题取正文一级标题（中文），两套各司其职。
        // 顺序 = 目录名排序（`scan_dir` 定的），不再是代码里那个常量表。
        let titles: Vec<&str> = builtins.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["进度复盘", "需求切片", "自己造技能"]);
        let text = discover_text(&all);
        for s in &builtins {
            assert!(
                text.contains(s.name.as_str()),
                "清单里没有 {}：{text}",
                s.name
            );
        }
    }

    /// 内置技能是**行业方法论**，不是助手的使用手册。
    ///
    /// 2026-11-23 用户原话：「技能不应该和 mcp 工具耦合太多，这个技能的设计仅仅是项目
    /// 管理上的方法论，是行业守则和规范，而不是Projecty Agent的规则」。所以技能里可以讲怎么切、
    /// 怎么验收、看哪些数，但**不能编排调用顺序**（「先调 X 再调 Y」），也不能把查询参数
    /// 写进技能（「带 project_key 和日期范围才看得到别人在动」）—— 那属于工具描述的事。
    ///
    /// 名单是**挑着来的**，不是 MCP 全量注册表：只收「一出现就说明技能在写调用」的那批。
    /// 新增工具往技能里钻时，照着往这里补一条。
    #[test]
    fn builtin_skills_do_not_choreograph_mcp_calls() {
        const BANNED: &[&str] = &[
            // 写 / 编排类
            "create_task",
            "create_subtask",
            "create_task_chain",
            "propose_decomposition",
            // 查询类：技能该说「看什么」，不该说「调哪个工具拿」
            "get_project_summary",
            "get_project_efficiency",
            "list_work_logs",
            "search_tasks",
            "list_task_dependencies",
            "list_handovers",
            "get_project",
            "get_task",
        ];
        for (rel, bytes) in BUILTIN_SKILL_FILES {
            let text = std::str::from_utf8(bytes).unwrap_or_default();
            for tool in BANNED {
                assert!(
                    !text.contains(tool),
                    "{rel} 里出现了工具名「{tool}」：技能讲方法论，调用顺序归工具描述管"
                );
            }
        }
    }

    /// 反过来也要钉住：去掉工具名之后，方法论本身不能跟着被删空。
    #[test]
    fn requirement_slicing_keeps_the_methodology() {
        let (_, bytes) = BUILTIN_SKILL_FILES
            .iter()
            .find(|(rel, _)| *rel == "requirement-slicing/SKILL.md")
            .expect("内置技能里没有需求切片");
        let text = std::str::from_utf8(bytes).expect("SKILL.md 是 UTF-8");
        for kw in ["一两天能闭环", "先摆开，再落", "验收标准", "负责人", "依赖"] {
            assert!(text.contains(kw), "需求切片漏了方法论要点「{kw}」：{text}");
        }
    }

    /// 内置树落盘：每个文件都在、内容一致；旧 stamp 的目录会被清掉。
    #[tokio::test]
    async fn builtins_materialize_and_prune_stale() {
        let dir = materialize_builtins().await.expect("内置技能要能落盘");
        assert_eq!(
            dir.file_name().unwrap().to_string_lossy(),
            BUILTIN_SKILLS_STAMP
        );
        for (rel, bytes) in BUILTIN_SKILL_FILES {
            let got = tokio::fs::read(dir.join(rel))
                .await
                .unwrap_or_else(|e| panic!("内置技能 {rel} 没铺上去（{}）：{e}", dir.display()));
            assert_eq!(got.as_slice(), *bytes, "{rel} 内容和二进制里的不一致");
        }
        // `.ready` 是完成标记，`.old-*` 那种旧 stamp 不该留下。
        assert!(dir.join(READY_MARK).is_file());
        // 内置包不只是 SKILL.md：子目录里的资源同样铺上去、同样列得出来。
        assert!(
            BUILTIN_SKILL_FILES
                .iter()
                .any(|(rel, _)| *rel == "skill-authoring/references/package-layout.md"),
            "二进制里没编进 references/：{:?}",
            BUILTIN_SKILL_FILES
                .iter()
                .map(|(rel, _)| *rel)
                .collect::<Vec<_>>()
        );
        let authoring = builtin_skills()
            .await
            .into_iter()
            .find(|s| s.id == "skill-authoring")
            .expect("skill-authoring 要在内置里");
        let paths: Vec<String> = list_files(&authoring)
            .await
            .into_iter()
            .map(|f| f.path)
            .collect();
        assert!(
            paths.contains(&"references/package-layout.md".to_owned()),
            "内置技能的文件树列不出子目录：{paths:?}"
        );
        let stale = builtin_store_root().join("0.0.0-deadbeef");
        std::fs::create_dir_all(stale.join("ghost")).unwrap();
        std::fs::write(stale.join("ghost/SKILL.md"), "---\ndescription: x\n---\n").unwrap();
        prune_old_builtin_dirs(&builtin_store_root(), BUILTIN_SKILLS_STAMP).await;
        assert!(!stale.exists(), "旧 stamp 目录要清掉");
        assert!(dir.exists(), "当前 stamp 不能顺手删了");
    }

    /// 清单预算：塞一堆超长技能 ⇒ 超预算的被丢掉，并说明丢了多少。
    #[test]
    fn discover_text_respects_budget_and_clips() {
        let skills: Vec<Skill> = (0..40)
            .map(|i| Skill {
                id: format!("s{i}"),
                name: format!("s{i}"),
                title: format!("s{i}"),
                description: "描".repeat(SKILL_DESC_MAX + 50),
                tier: Tier::User,
                dir: PathBuf::from(format!("s{i}")),
                internal: false,
                enabled: true,
            })
            .collect();
        let text = discover_text(&skills);
        assert!(
            text.chars().count() <= SKILL_LIST_MAX + 60,
            "预算要守住：{}",
            text.chars().count()
        );
        assert!(text.contains("没列进来"), "{text}");
        assert!(
            text.contains("s0") && !text.contains("s39"),
            "从后往前丢：{text}"
        );
    }

    /// read_skill：读主文件和同目录下的别的文件；不存在的名字报错并列出有的；
    /// `..` / 绝对路径 / 逃逸软链一律拒。内置技能和磁盘技能走的是同一条路。
    #[tokio::test]
    async fn read_skill_reads_inside_and_rejects_escapes() {
        let dir = tmp("read");
        std::fs::write(
            dir.join("SKILL.md"),
            "---\nname: disk\ndescription: 磁盘技能\n---\n正文在这",
        )
        .unwrap();
        std::fs::write(dir.join("extra.md"), "附加正文").unwrap();
        std::fs::create_dir_all(dir.join("references")).unwrap();
        std::fs::write(dir.join("references/notes.md"), "参考资料").unwrap();
        let skills = vec![Skill {
            id: "disk".to_owned(),
            name: "disk".to_owned(),
            title: "disk".to_owned(),
            description: "x".to_owned(),
            tier: Tier::Project,
            dir: dir.clone(),
            internal: false,
            enabled: true,
        }];

        let got = read_skill_in(&skills, "disk", None).await.unwrap();
        assert!(got.contains("正文在这"), "{got}");
        let got = read_skill_in(&skills, "disk", Some("extra.md"))
            .await
            .unwrap();
        assert!(got.contains("附加正文"), "{got}");
        let got = read_skill_in(&skills, "disk", Some("references/notes.md"))
            .await
            .unwrap();
        assert!(got.contains("参考资料"), "{got}");

        let e = read_skill_in(&skills, "nope", None).await.unwrap_err();
        assert!(
            e.message().contains("没有叫") && e.message().contains("disk"),
            "{}",
            e.message()
        );
        let e = read_skill_in(&skills, "disk", Some("../outside.md"))
            .await
            .unwrap_err();
        assert!(e.message().contains("不在技能目录里"), "{}", e.message());
        assert!(
            read_skill_in(&skills, "disk", Some("/etc/hosts"))
                .await
                .is_err()
        );
        assert!(read_skill_in(&skills, "", None).await.is_err());

        // 内置技能：和磁盘技能同一条读文件路径 —— 主文件和子目录里的资源都读得到。
        let builtins = builtin_skills().await;
        assert!(!builtins.is_empty(), "内置技能没扫到");
        let authoring = builtins
            .iter()
            .find(|s| s.id == "skill-authoring")
            .expect("skill-authoring 要在内置里");
        let got = read_skill_in(&builtins, &authoring.name, None)
            .await
            .unwrap();
        assert!(got.contains("SKILL.md 的内容"), "{got}");
        let got = read_skill_in(
            &builtins,
            &authoring.name,
            Some("references/package-layout.md"),
        )
        .await
        .unwrap();
        assert!(
            got.contains("技能包的目录结构"),
            "内置技能读不了子目录文件：{got}"
        );
        let files: Vec<String> = list_files(authoring)
            .await
            .into_iter()
            .map(|f| f.path)
            .collect();
        assert!(
            files.contains(&"references/package-layout.md".to_owned()),
            "内置技能列不出文件：{files:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 二进制附加文件明确拒（不塞乱码进上下文）。
    #[tokio::test]
    async fn read_skill_refuses_binary() {
        let dir = tmp("bin");
        std::fs::write(dir.join("SKILL.md"), "---\nname: b\ndescription: d\n---\nx").unwrap();
        std::fs::write(dir.join("pic.png"), [0x89, 0x50, 0x4e, 0x47, 0x00]).unwrap();
        let skills = vec![Skill {
            id: "b".to_owned(),
            name: "b".to_owned(),
            title: "b".to_owned(),
            description: "d".to_owned(),
            tier: Tier::User,
            dir: dir.clone(),
            internal: false,
            enabled: true,
        }];
        let e = read_skill_in(&skills, "b", Some("pic.png"))
            .await
            .unwrap_err();
        assert!(e.message().contains("二进制"), "{}", e.message());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 内存里拼一个 zip（Stored，不压缩 —— 测试只关心结构和路径）。
    fn zip_bytes(files: &[(&str, &[u8])]) -> Vec<u8> {
        use std::io::Write as _;
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, data) in files {
            w.start_file(*name, opts).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    /// 安装 zip：目录包 / 文件清单 / 只读读取 / 冲突覆盖 / 各种坏包。
    #[tokio::test]
    async fn import_zip_installs_package() {
        let wd = tmp("import");
        let md =
            "---\nname: review-helper\ndescription: 代码审查时读我\n---\n\n# 代码审查\n\n正文\n";
        let zipf = zip_bytes(&[
            ("review-helper/SKILL.md", md.as_bytes()),
            ("review-helper/scripts/run.sh", b"#!/bin/sh\necho hi\n"),
            ("review-helper/references/notes.md", b"# notes\n"),
            ("__MACOSX/._junk", b"junk"),
            ("review-helper/.DS_Store", b"junk"),
        ]);
        let s = import_zip(Some(&wd), Tier::Project, &zipf, false).unwrap();
        assert_eq!(s.id, "review-helper");
        assert_eq!(s.name, "review-helper");
        assert_eq!(s.description, "代码审查时读我");
        assert_eq!(s.title, "代码审查");
        let dir = wd.join(".projecty/skills/review-helper");
        assert!(dir.join("SKILL.md").is_file());
        assert!(dir.join("scripts/run.sh").is_file());
        assert!(!dir.join("__MACOSX").exists());
        assert!(!dir.join(".DS_Store").exists());

        let files = list_files(&s).await;
        let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["SKILL.md", "references/notes.md", "scripts/run.sh"]);
        assert_eq!(
            read_file(&s, "scripts/run.sh").await.unwrap(),
            "#!/bin/sh\necho hi\n"
        );
        assert!(
            read_file(&s, "SKILL.md")
                .await
                .unwrap()
                .contains("代码审查")
        );
        assert!(read_file(&s, "../Cargo.toml").await.is_err());
        assert!(read_file(&s, "/etc/passwd").await.is_err());

        // 同层同名 ⇒ 拒；replace 才覆盖。
        assert!(import_zip(Some(&wd), Tier::Project, &zipf, false).is_err());
        let again = import_zip(Some(&wd), Tier::Project, &zipf, true).unwrap();
        assert_eq!(again.id, "review-helper");

        // 没有入口 / 没有描述 / 路径穿越 / 多个技能目录 —— 都拒。
        let no_entry = zip_bytes(&[("x/readme.md", b"x")]);
        assert!(import_zip(Some(&wd), Tier::Project, &no_entry, false).is_err());
        let no_desc = zip_bytes(&[("SKILL.md", b"---\nname: x\n---\n\n# x\n")]);
        assert!(import_zip(Some(&wd), Tier::Project, &no_desc, false).is_err());
        let escape = zip_bytes(&[("../evil/SKILL.md", md.as_bytes())]);
        assert!(import_zip(Some(&wd), Tier::Project, &escape, false).is_err());
        let two = zip_bytes(&[("a/SKILL.md", md.as_bytes()), ("b/SKILL.md", md.as_bytes())]);
        assert!(import_zip(Some(&wd), Tier::Project, &two, false).is_err());

        // 根上直接放 SKILL.md 也认（目录名由 frontmatter 的 name 生成）。
        let flat_md = "---\nname: flat skill\ndescription: 根上只有入口\n---\n\n# 扁平包\n";
        let flat = zip_bytes(&[("SKILL.md", flat_md.as_bytes())]);
        let flat_skill = import_zip(Some(&wd), Tier::Project, &flat, false).unwrap();
        assert_eq!(flat_skill.title, "扁平包");
        assert!(
            wd.join(".projecty/skills/flat-skill/SKILL.md").is_file(),
            "id 来自名字 slug"
        );
        let _ = std::fs::remove_dir_all(&wd);
    }

    /// 新建与更新是两条路：新建落目录、拒绝重名与不一致的 frontmatter；已有技能仍能
    /// 按原路径更新并留备份。
    #[tokio::test]
    async fn create_skill_creates_once_without_overwriting() {
        let wd = tmp("create");
        let body = "---\nname: review-helper\ndescription: 代码审查时读我\n---\n\n# 代码审查\n";
        let msg = create_skill_in(Some(&wd), "project", "review-helper", body)
            .await
            .unwrap();
        assert!(msg.contains("已新建"), "{msg}");
        let dir = wd.join(".projecty/skills/review-helper");
        assert_eq!(std::fs::read_to_string(dir.join("SKILL.md")).unwrap(), body);
        assert!(
            create_skill_in(Some(&wd), "project", "review-helper", body)
                .await
                .is_err()
        );
        assert!(
            create_skill_in(Some(&wd), "project", "../evil", body)
                .await
                .is_err()
        );
        assert!(
            create_skill_in(
                Some(&wd),
                "project",
                "other",
                "---\nname: different\ndescription: 名称不一致\n---\n正文"
            )
            .await
            .is_err()
        );
        assert!(
            create_skill_in(
                Some(&wd),
                "builtin",
                "other",
                "---\nname: other\ndescription: 内置不能写\n---\n正文"
            )
            .await
            .is_err()
        );
        let updated = "---\nname: review-helper\ndescription: 更新后的触发说明\n---\n新正文\n";
        write_skill_in(Some(&wd), "project", "review-helper", updated)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("SKILL.md.bak")).unwrap(),
            body
        );
        let _ = std::fs::remove_dir_all(&wd);
    }

    /// write_skill：改前备份、写回覆盖原文件；内置 / 找不到的 / 坏正文都拒。
    #[tokio::test]
    async fn write_skill_backs_up_and_overwrites() {
        let wd = tmp("write");
        let dir = wd.join(".projecty/skills/review-helper");
        std::fs::create_dir_all(&dir).unwrap();
        let old = "---\nname: review-helper\ndescription: 旧的描述\n---\n旧正文\n";
        std::fs::write(dir.join("SKILL.md"), old).unwrap();

        // 改：写回原路径、覆盖旧正文，且留了 .bak 备份。
        let new = "---\nname: review-helper\ndescription: 新的描述\n---\n新正文\n";
        let msg = write_skill_in(Some(&wd), "project", "review-helper", new)
            .await
            .unwrap();
        assert!(msg.contains("备份"), "{msg}");
        assert_eq!(std::fs::read_to_string(dir.join("SKILL.md")).unwrap(), new);
        assert_eq!(
            std::fs::read_to_string(dir.join("SKILL.md.bak")).unwrap(),
            old
        );

        // 内置层：拒（只读，不让 agent 迭代）。
        assert!(
            write_skill_in(Some(&wd), "builtin", "review-helper", new)
                .await
                .is_err()
        );
        // tier 乱写：拒。
        assert!(
            write_skill_in(Some(&wd), "nope", "review-helper", new)
                .await
                .is_err()
        );
        // 找不到的技能：拒。
        assert!(
            write_skill_in(Some(&wd), "project", "ghost", new)
                .await
                .is_err()
        );
        // 正文没 description：拒（存进去模型也看不见）。
        assert!(
            write_skill_in(Some(&wd), "project", "review-helper", "---\nname: x\n---\n")
                .await
                .is_err()
        );

        let _ = std::fs::remove_dir_all(&wd);
    }
}
