//! AI 动手前的**人工确认**。
//!
//! # 只在五件事上问
//!
//! - 碰**敏感文件**（`.env` / `*.pem` / `id_rsa`…，判据在 [`crate::sensitive`]）：
//!   `read_file` / `edit_file` / `write_file` 各一次，`run_command` **在指向那个文件时**也算
//!   （先剥掉脚本正文再按名字的歧义度判，见 [`crate::sensitive::command_touches`]：
//!   代码里的 `e.key`、grep 的搜索词 `credentials` 不算，`cat .env` / `cat server.key` 算）；
//! - 路径在工作目录**之外**（`local::gate_outside`）；
//! - **删东西 / 把改动丢掉**（[`command_deletes`] + [`command_discards`]）：只有 `run_command`
//!   能做出这两件事 —— 工具清单里没有「删除文件」这个工具，所以这道门就挂在命令上。
//!   2026-11-06 用户：「默认权限时，有人会话时，通过 run_command 执行的删除需要授权，
//!   无人值守下默认权限直接拒绝」；同日补「`git checkout` 也算」⇒ `git restore` /
//!   `git reset --hard` / `git checkout -- <路径>` / `git checkout -f` / `git stash drop`
//!   走同一个门，删除那一边补上 `trash` / `git branch -D` / `git worktree remove --force`。
//! - 改**用户级技能**（`skills::gate_write_skill`）—— 它会进以后每一轮的上下文，
//!   不止这一条会话；
//! - 定时任务**抬高权限**（`schedule_tools::gate_privileged`）：改成完全访问、或把目录
//!   指到当前会话工作目录之外 —— 它到点无人值守跑，落盘之后没人能再拦一次。
//! - 就这样。没碰上这五件 ⇒ 直接执行。
//!
//! 权限档（[`crate::assistant::local::Access`] 那张表）只管**前三件**：`full_access` 连敏感文件、
//! 越界、删东西和丢改动都不问，`read_only` 连问都不问直接拒。后两件是另一类风险（改的是「以后每一轮」或
//! 「无人值守的那一轮」），不跟着这条表免 —— 只有会话本身已经是 `full_access` 时
//! 定时任务那半句（抬到完全访问）不问，因为底栏那枚开关就是用户自己点的。
//! 档位是**会话维度**的（工作台里由输入框底栏的开关定，无人值守用连接上的默认）。
//!
//! # 为什么没有「只读命令白名单」
//!
//! 2026-10-17 用户拍板去掉：不要靠一张命令表猜「这条安不安全」。白名单永远不全 ——
//! `sed '1w out'`、`find -exec`、`FOO=bar sh -c …` 都是口子；而且每漏一个就误拦一次
//! 正常操作（`pnpm -v 2>/dev/null` 被误拦过两次，用户两次都提了）。
//!
//! 社区主流也不这么干：
//!
//! - **OpenCode**：`bash` 默认 `allow`，没有内置危险命令表；要拦得自己写 pattern
//!   （`"bash": { "*": "ask", "git *": "allow" }`）。它默认设成 `ask` 的只有两项 ——
//!   `external_directory`（越界）和 `doom_loop`（同一次调用重复 3 次）。
//! - **Pi**（`@mariozechner/pi`）：连权限弹窗都没有，四个工具（Read/Write/Edit/Bash）直接跑。
//!
//! 工作目录内的兜底是**快照 + 撤回**：每轮动手前 `crate::snapshot` 落一次工作区快照，
//! 界面上一条「撤回」能退回任意一轮 —— 删掉的文件和被 `git checkout` 覆盖掉的内容都在里面。
//! 这一族额外再问一次（上面第三条）—— 但问的是「要不要由你点头」，不是「这条命令危不危险」：
//! 判据只认命令原文里的删除 / 丢弃动作（`rm` / `trash-put` / `-delete` / `git clean` /
//! `git branch -D` / `git reset --hard` / `git checkout -f` / `git stash drop` 这些），
//! 变量拼出来的和脚本里的 API 认不出来。
//!
//! ⚠️ 所以这道门**不是安全边界**，别当边界用：判据只看命令原文，**动词没写在原文里就认不出来**
//!    （`$CMD -rf x`、`bash clean.sh`、`python -c "os.remove(...)"`）。
//!    目录外那一半更没有第二道兜底 —— 快照只覆盖工作目录，认出来了会问人，
//!    **没认出来就撤不回来**。
//!
//! # 其它边界
//!
//! - 「不再问」只在**内存**里，重启即忘；也没有落审计库（决定只作为一行 tool 记录进
//!   AI 输出）。要做持久化规则 + 审计表，是完整档的事。
//! - 覆盖内置助手自己那批工具（`local` 通用工具 + `write_skill` + `schedule_*`）；
//!   Projecty MCP 那套（操作任务/wiki）有后端自己的鉴权。
//! - **等不到人的场景一律不等**（2026-10-26 收口，别再退回「挂满十分钟」）：
//!   · 定时任务 / 事件自动执行 / CLI 群机器人 ⇒ `Status::is_unattended`，直接拒；
//!   · 群机器人 + 内置助手 ⇒ `Status::is_no_approver`，授权直接拒（群里没有审批通道），
//!     但 `ask_user` 的问答照等（群里、Projecty里都能答）。
//!   原则没变：**宁可它干不成，也不能不问就干**。

use std::path::{Path, PathBuf};
use std::time::Duration;

use rig::tool::ToolExecutionError;
use tokio::sync::oneshot;

use crate::status::Status;

/// 「哪些事要授权」那一串 —— 两处拒绝文案（无人值守 / 群里没人能批）**共用一份**。
///
/// ⚠️ 加了新的一类风险就改这里，别在文案里各写一遍：写过两次就会有一次漏改，
///    模型收到的那句和模块头那张表就不是一回事了。
const NEEDS_APPROVAL: &str = "敏感文件 / 目录外 / 删东西 / 丢改动都要授权";

/// `ask_user` 的一个选项：**一行标签 + 一行可选描述**。
///
/// 2026-10-26 用户纠正：「选项需要描述，title 层级不需要 desc，他是 options 中的」——
/// 所以描述挂在**选项**上（为什么推荐它 / 选完会怎样），标题只留那一句问题。
///
/// 群里那两家（企微 / 飞书）的按钮塞不下一行描述 ⇒ 由各自的 `build_ask_card` 降级成
/// 「序号按钮 + 卡片里列全」；Projecty客户端按 label + desc 两行画（分割线式 action sheet）。
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct AskOption {
    /// 按钮上那行字（≤10 字；企微按钮只有 20 字节，长了会被平台截成半句）。
    pub label: String,
    /// 按钮下面那行小字，可空。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub desc: String,
}

impl AskOption {
    pub fn new(label: impl Into<String>, desc: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            desc: desc.into(),
        }
    }
}

/// 界面确认框 / 记录里用的一件待确认操作。
#[derive(Debug, Clone, serde::Serialize)]
pub struct ApprovalInfo {
    pub id: String,
    /// 哪一种：`read_sensitive` / `write_sensitive` / `run_command` / `outside_workdir` /
    /// `write_skill` / `schedule_privileged` / `ask_user`（全仓就这几个字面量，别再造新的）。
    /// 另有 `acp_permission`（ACP 工具授权）/ `acp_elicitation`（ACP 原生表单问答）：
    /// 两者都带 options ⇒ 前端跟 `ask_user` 一样渲染成选项卡，不按 kind 分支。
    pub kind: String,
    /// 对象：命令原文 / 文件相对路径（「不再问」按它认）。
    pub key: String,
    /// **标题**：一句话说清在问什么（`ask_user` 就是问题本身；越界/敏感文件是「要写入 ~/.x」）。
    /// 只管**短** —— 解释在每个选项自己的 [`AskOption::desc`] 上，标题这层没有描述。
    pub summary: String,
    /// **有值 = 这是 `ask_user` 的「问答题」**：渲染成选项卡（标题 = summary，这些是可点的选项），
    /// 不是「允许/拒绝」确认框。空/无 = 老的确认框。
    /// 答题走 `/api/ask/resolve`（返回选中的 label），不走 `approvals/resolve` 的 bool。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<AskOption>,
    /// **有值 = 这道题挂着一份要人看的文档**（先立方案范式的「方案全文」）：前端渲染成
    /// 可点的一行，点了在右栏工作区打开。存的是模型给的路径原文 —— 相对/绝对都收，
    /// 归一成相对工作目录是前端的事（和工具行上的文件地址同一条路）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
    /// **有值 = 这是一张「拆需求计划」卡**：前端在浮层里渲染拆解图让人改成员 / 依赖，
    /// 确认后前端先落库、再走 `POST /api/ask/resolve` 唤醒挂起的工具。
    /// 存整份 `propose_decomposition` 的返回（project_key / plan / validated / url）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<serde_json::Value>,
    /// **有值 = 这是一张「云端写门阀」卡**：`查看` 展开人话变更预览
    /// （操作中文名 + 字段表 + 可选清单），不是给模型看的原始协议。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<serde_json::Value>,
    /// RFC3339。
    pub at: String,
}

/// 挂上条目之后**等回复**的唯一出口：`max` 到点、或用户点了停止 ⇒ `None`。
/// `max = None` = **不判死**（题卡）：只有用户答 / 点 × / 点停止才离开等待。
///
/// ⚠️ **停止意图也要能打断这次等待**：内置助手没有子进程，「停止」只是一面旗子
///    （`Status::request_stop` 置意图，执行循环自己读）。只对着 `rx` 干等的话，
///    用户正对着确认框 / 题卡点「停止」，这一轮得挂到超时才收尾 —— 界面上就是
///    「点了停止还在转」（2026-10-24 用户报的形态）。每 200ms 看一眼旗子，跟执行循环
///    同一个节拍。
///
/// `max` 只给确实自带时限的调用方（如浏览器指令的短超时）。授权卡 / 选项卡一律
/// 传 `None` —— 不判死、没有倒计时，人什么时候答什么时候放行。
/// 挂着的只是一个 tokio task + 一条表记录，不烧 token、不占子进程 —— 常驻不贵。
///
/// `None` 之后把表里那条摘掉的收尾留给调用方 —— 确认框、题卡、浏览器指令是三张表。
pub(crate) async fn wait_reply<T>(
    status: &Status,
    run_id: &str,
    rx: oneshot::Receiver<T>,
    max: Option<Duration>,
) -> Option<T> {
    let deadline = max.map(|d| tokio::time::Instant::now() + d);
    tokio::select! {
        r = rx => r.ok(),
        _ = async {
            loop {
                tokio::time::sleep(Duration::from_millis(200)).await;
                if status.stop_requested(run_id)
                    || deadline.is_some_and(|d| tokio::time::Instant::now() >= d)
                {
                    break;
                }
            }
        } => None,
    }
}

/// 这条命令会不会**删东西**？命中返回「哪一下」，确认框要说清为什么问。
///
/// 判据是命令原文里的**删除动作**，三种形态（token 化复用 [`crate::sensitive::command_tokens`]，
/// 和敏感文件那条同一个 tokenizer）：
///
/// - **删除动词**单独成一个 token：`rm` / `rmdir` / `unlink` / `del` / `erase` / `shred` /
///   `trash` / `trash-put`。带路径前缀也算（`/bin/rm`、`C:\\…\\del`），大小写都算
///   （Windows 的 `RM` / `DEL`）。
///   ⇒ 顺带盖住 `sudo rm`、`xargs rm`、`find -exec rm`、`bash -c "rm -rf …"`、`docker rm`。
/// - **删除开关**：`find … -delete`、`rsync --delete`、`git push … --delete`。
/// - **`git` 后面这一族**（[`git_deletes`]）：`git rm` / `git clean` / `git branch -d` /
///   `git worktree remove --force`。裸 `clean` 不算 —— `cargo clean`、`mvn clean` 每轮构建
///   都敲，清的是构建产物，每次都问就成了纯噪音；`git branch` 不带删除开关也不算。
///
/// ⚠️ 这是**提醒**，不是安全边界（模块头那条警告说的是同一件事）：判据只看命令原文，
///    **动词没写在原文里就认不出来** —— `$CMD -rf x`、`bash clean.sh`、
///    `python -c "os.remove(...)"` 都是。认得出的是「老老实实敲了一条删除命令」，
///    而那正是模型实际写出来的形态。
pub fn command_deletes(cmd: &str) -> Option<String> {
    const WORDS: [&str; 8] = [
        "rm",
        "rmdir",
        "unlink",
        "del",
        "erase",
        "shred",
        "trash",
        "trash-put",
    ];
    const FLAGS: [&str; 2] = ["-delete", "--delete"];
    let toks: Vec<&str> = crate::sensitive::command_tokens(cmd)
        .filter(|t| !t.is_empty())
        .collect();
    for (i, t) in toks.iter().enumerate() {
        if FLAGS.contains(&t) {
            return Some(t.to_string());
        }
        // token 的最后一段才是命令名：`/bin/rm`、`src\\rm` 跟直接敲 `rm` 是同一件事
        let w = token_word(t);
        if !t.starts_with('-') && WORDS.contains(&w.as_str()) {
            return Some(w);
        }
        if w == "git" {
            if let Some(hit) = git_deletes(&toks[i + 1..]) {
                return Some(hit);
            }
        }
    }
    None
}

/// `git` 后面那段里有没有删除动作。
///
/// 子命令名本身不够 —— `branch` / `worktree remove` 得看它带没带**删除开关**；而且这两个
/// 子命令平时是「列一下」和「摘掉一个干净的目录」，动不到没保存的东西。
fn git_deletes(rest: &[&str]) -> Option<String> {
    let sub = rest.first().map(|t| token_word(t)).unwrap_or_default();
    // 紧跟子命令的那串开关（碰到第一个非开关就停）：`git branch -D foo` 只认那个 `-D`
    let del_flag = |ts: &[&str]| {
        ts.iter()
            .copied()
            .take_while(|t| t.starts_with('-'))
            .any(|f| matches!(f, "-d" | "-D" | "--delete" | "-f" | "--force"))
    };
    match sub.as_str() {
        "rm" | "clean" => Some(format!("git {sub}")),
        "branch" if del_flag(&rest[1..]) => Some("git branch -D".to_owned()),
        "worktree"
            if rest.get(1).map(|t| token_word(t)).as_deref() == Some("remove")
                && del_flag(&rest[2..]) =>
        {
            Some("git worktree remove --force".to_owned())
        }
        _ => None,
    }
}

/// token 的**命令名**那一截：去掉路径前缀、大小写归一（Windows 的 `RM` = `rm`）。
fn token_word(t: &str) -> String {
    t.rsplit(['/', '\\'])
        .next()
        .unwrap_or(t)
        .to_ascii_lowercase()
}

/// 这条命令会不会**丢掉未提交的改动**（文件还在，内容被上一个提交覆盖回来）？
///
/// 补这一族是因为在人的感受里它和 `rm` 是同一件事 —— 「我刚写的那一版没了」；各家清单里
/// `git reset --hard` 从来和 `rm` 并列。判据同样只认命令原文（模块头那条警告说的是同一件事）。
///
/// 只认这几条，且都带**形状**判断 —— 光看子命令名没法当判据：
///
/// - `git restore`：任何形态都算，它干的就是「把工作区内容拿回来覆盖掉」。
/// - `git reset --hard`：只带 `--soft` / `--mixed` / 不带 flag 的 `reset` 只动指针、不碰文件 ⇒ 不问。
/// - `git checkout`：**参数里出现路径形态**（`--`、`.`、`./…`、`src/a.ts` 这种带扩展名的）
///   或**带强制开关**（`-f` / `--force`）才算。`git checkout main`、`git checkout -b feature/login`
///   是切分支，每轮都敲，每次都问就是纯噪音；而 `git checkout -f main` 明说了「本地改动不要了」。
///   ⇒ 代价写在测试里：`git checkout v1.2.3` 这种带点的标签会被多问一次（有「不再问」，认了）。
/// - `git stash drop` / `git stash clear`：收进 stash 的那一版本被扔掉 —— `git stash` 本身不算，
///   它只是把改动挪个地方，还能拿回来。
///
/// 按 `&&` / `||` / `;` / `|` 切开逐段判，免得 `git checkout main && ./deploy.sh` 里那个
/// `./deploy.sh` 被当成 `checkout` 的参数。
pub fn command_discards(cmd: &str) -> Option<String> {
    for seg in cmd.split(['&', ';', '|']) {
        let toks: Vec<&str> = crate::sensitive::command_tokens(seg)
            .filter(|t| !t.is_empty())
            .collect();
        // `sudo git …`、`/usr/bin/git …` 和直接敲 `git` 是同一件事
        let Some(g) = toks.iter().position(|t| token_word(t) == "git") else {
            continue;
        };
        let sub = toks.get(g + 1).map(|t| token_word(t)).unwrap_or_default();
        let after = &toks[(g + 2).min(toks.len())..];
        match sub.as_str() {
            "restore" => return Some("git restore".to_owned()),
            "reset" if after.iter().any(|t| *t == "--hard") => {
                return Some("git reset --hard".to_owned())
            }
            "checkout"
                if after.iter().any(|t| is_pathspec(t) || matches!(*t, "-f" | "--force")) =>
            {
                return Some("git checkout".to_owned())
            }
            "stash"
                if after
                    .first()
                    .map(|t| token_word(t))
                    .is_some_and(|w| w == "drop" || w == "clear") =>
            {
                return Some("git stash drop".to_owned())
            }
            _ => {}
        }
    }
    None
}

/// `git checkout` 的一个参数像不像**路径**（而不是分支名 / 选项）。
fn is_pathspec(t: &str) -> bool {
    let raw = t.trim_matches(|c| c == '"' || c == '\'' || c == '`');
    if raw == "--" || raw == "." || raw == "./" {
        return true;
    }
    if raw.starts_with(".\\")
        || raw.starts_with("./")
        || raw.starts_with("..\\")
        || raw.starts_with("../")
    {
        return true;
    }
    // 最后一段带 `.` ⇒ 像个文件名（`src/a.ts`、`Cargo.toml`）；分支名基本不会这么写
    !raw.starts_with('-') && raw.rsplit(['/', '\\']).next().unwrap_or(raw).contains('.')
}

/// 默认权限下，这条命令要问人时**那句理由怎么写**。
///
/// 三件事都可能同时命中（`rm .env`）⇒ 合成**一段**话，确认框和工具说明共用它，
/// 别在两处各写一份说法。判据全在上面 [`command_deletes`] / [`command_discards`] /
/// [`crate::sensitive::command_touches`] —— 这里只负责措辞，不加新判据。
#[cfg(test)]
pub fn command_concern(cmd: &str) -> Option<String> {
    let why = command_concerns(cmd, None);
    (!why.is_empty()).then(|| why.join("，还会"))
}

fn command_concerns(cmd: &str, scratch: Option<&Path>) -> Vec<String> {
    let mut why: Vec<String> = Vec::new();
    // ⚠️ 每条只写**后果**，不写工具名（`rm` / `git restore`）—— 命令原文就在下面一行，
    //    再复述一遍动词只会让这句话变成「运行命令（会删东西 · rm）：…」那种绕口令
    //    （2026-11-14 用户：「授权中的文本都是"运行命令"然后加括号说明，这也很奇怪」）。
    if command_deletes(cmd).is_some() {
        // 只在**本会话的临时目录**里删 ⇒ 那是草稿纸，不问（2026-11-14 用户：
        // 「如果这个目录无关紧要，是不是不应该被门禁」）。
        if !scratch.is_some_and(|s| only_in_scratch(s, cmd)) {
            why.push("会删除文件".to_owned());
        }
    }
    if command_discards(cmd).is_some() {
        why.push("会丢弃未提交的改动".to_owned());
    }
    if let Some(f) = crate::sensitive::command_touches(cmd) {
        why.push(format!("会读取敏感文件 {f}"));
    }
    why
}

/// 命令里**明显指向工作目录之外**的路径（绝对路径 / `~` / `$HOME`）。
///
/// ⚠️ 这是**保守识别**，不是安全边界：只认 token 里长得像路径的那几段，认不出的
///    （脚本里的 API、变量拼出来的路径）照旧不拦。会命中的典型形态：
///    `mkdir -p /Users/x/other`、`cp ~/a.txt ./`、`git -C ../other status`。
/// 系统目录（`/usr/bin`、`/etc`）和 agentd 自己的调试目录不拦 —— 前者是命令本体，
/// 后者本来就有例外（见 `local::gate_outside`）。
pub fn command_outside(root: &Path, cmd: &str) -> Option<String> {
    // 两边都规范化再比：macOS 的 `/tmp` 实际是 `/private/tmp`（`locate` 会化）。
    let home = crate::files::normalize(&crate::home_dir());
    let root_up = root.parent().map(crate::files::normalize);
    // ⚠️ 相对路径按**当前目录**展开，不是按工作目录根。命令自己 `cd` 过之后，`../x` 指的是
    //    新位置的上层 —— 2026-11-14 用户那条
    //    `cd <scratch>/proj && … && cd assets && zip ../assets.zip .`
    //    被报成「会访问 /Users/you/workspace/assets.zip」，那个文件根本不存在
    //    （真实产物在 `<scratch>/proj/`）。不跟 `cd` 就会凭空造出一个目录外的路径来问人。
    let mut base: PathBuf = root.to_path_buf();
    let mut want_cd = false;
    for raw in crate::sensitive::command_tokens(cmd) {
        let t = raw.trim_matches(|c: char| {
            c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '(' | ')' | '[' | ']' | '{' | '}' | ',')
        });
        if t.is_empty() {
            continue;
        }
        if matches!(t, "cd" | "pushd") {
            want_cd = true;
            continue;
        }
        // `cd -P /x`：开关不是目标，接着等下一个
        if want_cd && t.starts_with('-') {
            continue;
        }
        let is_cd = std::mem::take(&mut want_cd);
        if t.contains("://") {
            continue;
        }
        let p: PathBuf = if let Some(rest) = t.strip_prefix("~/") {
            home.join(rest)
        } else if let Some(rest) = t.strip_prefix("$HOME/") {
            home.join(rest)
        } else if let Some(rest) = t.strip_prefix("${HOME}/") {
            home.join(rest)
        } else if Path::new(t).is_absolute() {
            PathBuf::from(t)
        } else if t.contains('/') || t.contains('\\') {
            // 相对路径按当前目录展开：`cd` 过之后就不是工作目录根了。
            base.join(t)
        } else {
            // `cd 子目录` 能跟着走；`cd -` / `cd $X` 判不出来 ⇒ 退回工作目录根（保守）
            if is_cd {
                if t.starts_with('$') || t == "-" {
                    base = root.to_path_buf();
                } else {
                    base = base.join(t);
                }
            }
            continue;
        };
        if is_cd {
            // `cd` 的目标本身照旧要查（`cd ~/Documents && ls` 还是该问），
            // 同时它是后面所有相对路径的起点。
            base = p.clone();
        }
        let Ok(crate::files::Located::Outside(out)) =
            crate::files::locate(root, &p.to_string_lossy())
        else {
            continue;
        };
        if crate::scratch::owns(&out) {
            continue;
        }
        // 只对**用户自己的目录**发问：`/usr/bin/python`、`/etc/hosts` 这种系统路径
        // 不该因为命令里出现了一次就弹框（读它们也是常态）。
        let in_user_area = (!home.as_os_str().is_empty() && out.starts_with(&home))
            || root_up.as_ref().is_some_and(|up| out.starts_with(up));
        if in_user_area {
            return Some(out.display().to_string());
        }
    }
    None
}

/// 这条命令是不是**只在本会话的临时目录里折腾**（`scratch::session_dir`）。
///
/// 临时目录是会话的草稿纸（`crate::scratch`）—— `rm -rf <会话临时目录>/…` 删掉的永远是
/// 自己刚写出来的脚本 / 截图 / 中间产物，弹一次框等于让人审一遍自己的垃圾。
///
/// 判据：命令里**每个像路径的 token** 都落在 `dir` 里，且**至少有一个**真的落在里面。
/// 后者不能省：`cd $SCRATCH && rm -rf *` 这种抠不出路径的形态认不出来，就照旧问。
/// 纯相对名（`frames`、`capture.mjs`）不参与判断 —— 它跟着前面的 `cd` 走，由那条
/// 明确落在目录里的绝对路径兜住；反过来若同时出现 `/etc/x` 这种，一个不在就是不在。
fn only_in_scratch(dir: &Path, cmd: &str) -> bool {
    let dir = crate::files::normalize(dir);
    let toks: Vec<&str> = crate::sensitive::command_tokens(cmd).collect();
    // 「明确落在里面」只认**绝对路径**：`cd $SCRATCH` 这种抠不出路径的形态不算命中，
    // 否则 `cd $SCRATCH && rm -rf *` 会被当成「都在临时目录里」。
    let mut hit = false;
    for (i, raw) in toks.iter().enumerate() {
        let t = raw.trim_matches(|c: char| {
            c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '(' | ')' | '[' | ']' | '{' | '}' | ',')
        });
        if t.is_empty() || t.starts_with('-') || t.contains("://") {
            continue;
        }
        if t.contains('$') {
            // 变量拼出来的路径判不了。但**只有当它是删除动作的目标**时才拦 ——
            // `OUT=$PWD node x` 这种跟删东西无关的变量不值当让整条命令重新弹框。
            if right_after_delete(&toks, i) {
                return false;
            }
            continue;
        }
        let abs = Path::new(t).is_absolute();
        let p: PathBuf = if abs {
            PathBuf::from(t)
        } else if t.contains('/') || t.contains('\\') {
            // 相对路径按「就在这个目录下」展开：只用来确认它没往上跑出去。
            dir.join(t)
        } else {
            // 纯名字（`frames`、`capture.mjs`）不参与判断：它跟着前面的 `cd` 走。
            continue;
        };
        if !crate::files::normalize(&p).starts_with(&dir) {
            return false;
        }
        if abs {
            hit = true;
        }
    }
    hit
}

/// `toks[i]` 是不是某个删除动词直接带的参数（中间只隔开关）。
///
/// 只看**紧邻**那个，不跨 `&&` / `;` / `|`：`cd /x && rm -rf $T` 的目标是 `$T`，
/// 而 `rm -rf /x && node $PWD` 里的 `$PWD` 跟删除无关。
fn right_after_delete(toks: &[&str], i: usize) -> bool {
    for t in toks[..i].iter().rev() {
        if t.starts_with('-') {
            continue;
        }
        return matches!(
            token_word(t).as_str(),
            "rm" | "rmdir" | "unlink" | "del" | "erase" | "shred" | "trash" | "trash-put"
        );
    }
    false
}

/// 确认框上那**两行**：第一行为什么问你，第二行命令原文。
///
/// 别再拼成「运行命令（会删东西 · rm）：rm -rf build」—— 一层括号套在动词上、后面再缀
/// 一长串命令，读起来既不像人话，也看不出哪一截是原因哪一截是要执行的东西
/// （2026-11-14 用户：「授权中的文本都是'运行命令'然后加括号说明，这也很奇怪」）。
///
/// ⚠️ 只在这里拼一次：工具说明 [`crate::assistant::prompts::DESC_RUN_COMMAND`] 举的例子
///    就是这个函数的输出（测试 `run_command_summary_is_the_line_the_user_sees` 钉着），
///    改措辞时说明会跟着测试一起红，不会留下「弹框说 A、说明写 B」。
pub fn run_command_summary(root: &Path, scratch: &Path, cmd: &str) -> Option<String> {
    let mut why = command_concerns(cmd, Some(scratch));
    if let Some(p) = command_outside(root, cmd) {
        why.push(format!("会访问工作目录之外的路径 {p}"));
    }
    (!why.is_empty()).then(|| format!("{}\n{cmd}", why.join("，还会")))
}

/// 工具侧的统一入口：这件事要不要先问过人？
///
/// - 用户说过不再问（或这一件刚被放行过）⇒ 直接放行；
/// - 要问 ⇒ 挂起等人（没有时间上限），期间界面上弹出确认框。
///
/// ⚠️ `root` 参与记忆键：换个工作区要重新问，不共享「不再问」。
pub async fn ensure_allowed(
    status: &Status,
    root: &Path,
    run_id: &str,
    kind: &str,
    key: &str,
    summary: String,
) -> Result<(), ToolExecutionError> {
    if status.approval_allows(root, kind, key) {
        return Ok(());
    }
    // 无人值守（定时任务 / 事件自动执行）：界面上没人会来点「允许」⇒ **不进等待队列**，
    // 直接拒。挂在那里等人是最差的结果 —— 白等，还占着连接并发额度。
    if status.is_unattended(run_id) {
        return Err(ToolExecutionError::invalid_args(format!(
            "无人值守（定时任务 / 自动执行），{NEEDS_APPROVAL} ⇒ 没人能确认这一步，已跳过：{summary}"
        )));
    }
    // 群机器人（内置助手）：群里**没有审批通道**（只有 `ask_user` 有选项卡），
    // 越界 / 敏感文件同样只能拒。2026-10-26 用户：「在钉钉群里安排了任务一直没回复，
    // 打开Projecty才发现原来在等授权」—— 挂在那儿没人批，是最差的组合。
    // 直接拒 + 让模型自己换做法（写进工作目录 / 把命令写清楚让人自己跑）。
    if status.is_no_approver(run_id) {
        return Err(ToolExecutionError::invalid_args(format!(
            "群里没人能批（{NEEDS_APPROVAL}），这一步已跳过：{summary}。\
             换个不需要授权的做法（比如在工作目录内做、别删文件），或者把命令写清楚、让人自己在群里跑。"
        )));
    }
    let (id, rx) = status.request_approval(root, run_id, kind, key, summary.clone());
    // 没有人答也没有时间上限：只有人答 / 点了停止 / 条目被收掉（发送端没了）才离开等待。
    // 2026-11-25 用户拍板：连本机确认框也常驻，不再有十分钟到点按拒绝收单。
    let allowed = wait_reply(status, run_id, rx, None)
        .await
        .unwrap_or(false);
    if !allowed {
        status.resolve_approval(&id, false, false);
        // 插话顶卡时工具是被 `dismiss_pending_for_steer` 唤醒的：插话先存 inbox 再收卡，
        // 段界 drain 又在工具返回之后 ⇒ 此刻 `has_pending_steers` 为真。这跟「用户明确说
        // 不要」是两回事 —— 原先那句「用户已经明确说不要」在这里是事实错误，模型读到再
        // 撞上段界的「插话，优先照办」会打架。改成同向：没批准 ≠ 拒绝，照插话办。
        if status.has_pending_steers(run_id) {
            return Err(ToolExecutionError::invalid_args(format!(
                "这个操作的确认卡没答，用户而是插话说了别的（内容见紧接着注入的插话）：\
                 {summary}。这次是**当前这一轮**有人在场时没批，不是无人值守自动拒。\
                 没批不等于用户说不要 —— 别停在原操作上等答复，照插话办。"
            )));
        }
        return Err(ToolExecutionError::invalid_args(format!(
            "用户没有批准这个操作（已拒绝）：{summary}。\
             这次是**当前这一轮**有人在场时的审批没通过，不是无人值守自动拒 —— 别把它解释成\
             「无人值守没人能批」。\
             别换个办法绕（换成 run_command、拆成小步骤做的都是同一件事）—— \
             而且用户已经明确说不要。"
        )));
    }
    Ok(())
}

/// 「不再问」记忆键。按**工作区根 + 类型 + 对象**——三个里换个任何一个都要重新问。
pub fn memory_key(root: &Path, kind: &str, key: &str) -> String {
    format!("{}\u{1}{kind}\u{1}{key}", root.display())
}

/// `ask_user` 工具的统一入口：把**标题 + 选项**挂起来，**等用户选一个**。
/// 不设判死超时：题卡常驻，答之前一直有效（2026-11-15 产品判断）。
///
/// `title` = 一句话在问什么（卡片标题，短）；每个选项自带 `desc`（为什么推荐它 / 选完会怎样）
/// —— 2026-10-26 用户：「选项需要描述，title 层级不需要 desc」。
///
/// 返回用户选中的那个选项的原文（label）；用户点了 × / 停止 / 条目被收 ⇒ `None` ——
/// 工具把它当成「没答，停在这一步」，**不算错误**（问不到不该把整轮搞挂，
/// 但也不能替他拍板 —— 所以停，而不是自己往下做）。
///
/// ⚠️ 无人值守（定时任务/自动执行）没人会答 ⇒ **不进等待队列**，直接回 `None`
///    （题卡常驻等人，可没人会来答，白挂一条队列是最差结果）。
///
/// `on_queued` 在条目**挂上之后**立刻调一次（参数 = 这道题的 qid）—— 群机器人靠它
/// 把选项卡同步发到群里（`ask::tool` 里查 `ImState::run_lookup`）；普通工作台会话传个
/// 空闭包。发卡失败只记日志，不影响Projecty客户端那张选项卡照常等人答。
pub async fn ask_user(
    status: &Status,
    run_id: &str,
    title: &str,
    options: Vec<AskOption>,
    doc: Option<&str>,
    on_queued: impl FnOnce(String),
) -> Option<String> {
    if status.is_unattended(run_id) {
        return None;
    }
    let (id, rx) = status.request_question_doc(run_id, title, options, doc);
    on_queued(id.clone());
    let answered = wait_reply(status, run_id, rx, None).await;
    match answered {
        // 空串 = 用户在题卡上点了「×」（不答了）—— 跟没答同口径。**绝不能**把它当成
        // 「选了第一个」：界面没默认选任何一项，模型也就不该被告知选了谁。
        Some(v) if !v.trim().is_empty() => Some(v),
        // 点了 × / 被停止 / 条目被收（发送端没了）⇒ 顺手把表里那条摘掉。
        _ => {
            status.resolve_question(&id, String::new());
            None
        }
    }
}

/// 拆需求计划：MCP 工具产出计划后**挂在这里等人确认**，返回用户提交的结果 JSON 字符串。
///
/// 跟 [`ask_user`] 同一套挂起（approvals 表 + oneshot + 200ms 看停止旗）：
/// 工具协程 await 在这里，模型拿不到 tool result，就不会自作主张往下建任务 / 汇报「已完成」。
/// 浮层里人改完成员 / 依赖、点确认，前端先调后端落库再 `resolve_question(id, result)` 唤醒。
/// 空串 = 点 × / 停止 ⇒ 返回 `None`，工具如实告诉模型「人没确认，没建任务」。
///
/// 无人值守没人会答 ⇒ 直接 `None`，不挂一张永远没人答的卡。
/// 拆解图卡被拍板的结果。
///
/// ⚠️ 为什么要分三种（2026-11-24 用户：「卡片出现时我没有及时处理，它自己走到了取消」）：
///    以前统一返回 `Option<String>`，`None` 既表示「人点了取消」也表示「这一轮结束了」，
///    工具那边只能笼统说一句「人没有确认（取消 / 停止）」，模型转述出来就成了「已取消」——
///    人明明只是没来得及看。现在把「人明确取消」和「没等到人」分开，模型的说法才对得上事实。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecompAnswer {
    /// 人确认了，附落库回执（"已按你确认的计划建好 19 个任务（拆:v0.2…）"）。
    Confirmed(String),
    /// 人点了「取消」/ 右上角 ×，或者直接在输入框插话改了主意 —— 这张计划作废。
    Cancelled,
    /// 没等到人：这一轮被停止 / 执行循环被丢弃，卡还没人看就收了。
    Interrupted,
}

pub async fn ask_decomposition(
    status: &Status,
    run_id: &str,
    title: &str,
    plan: serde_json::Value,
) -> DecompAnswer {
    if status.is_unattended(run_id) {
        return DecompAnswer::Interrupted;
    }
    let (id, rx) = status.request_decomposition(run_id, title, plan);
    let answered = wait_reply(status, run_id, rx, None).await;
    // 留一条痕：下次再有人报「卡自己没了」，看日志就知道是「人点了取消」还是
    // 「这一轮被停了/插话顶掉了」—— 界面上一模一样，只有这里分得清。
    let outcome = match answered {
        Some(v) if !v.trim().is_empty() => DecompAnswer::Confirmed(v),
        // 空串 = 人明确点了取消（前端 `cancelDecomp` 就传空串），
        // 或者插话顶卡（`dismiss_pending_for_steer` 也按空串收）—— 两种都是「人不想按原计划建」。
        Some(_) => {
            status.resolve_question(&id, String::new());
            DecompAnswer::Cancelled
        }
        // `None` = `wait_reply` 没等到回话（停止 / 协程被丢弃）⇒ 人可能压根没看到这张卡。
        None => {
            status.resolve_question(&id, String::new());
            DecompAnswer::Interrupted
        }
    };
    tracing::info!(
        run = %run_id,
        stopped = status.stop_requested(run_id),
        live = status.is_live(run_id),
        outcome = ?outcome,
        "拆解图卡收单"
    );
    outcome
}

/// 云端写门阀的按钮原文 —— `Status::request_cloud_write` 和群卡桥接共用一份，
/// 免得卡上写「允许」、群里却按「放行」找 label（群里只认原文 label）。
///
/// 高风险动作不出现「始终允许」（docs/36）：删除 / 审批 / 回滚这类每回都要人点头。
pub const CLOUD_ALLOW_ONCE: &str = "允许";
pub const CLOUD_ALLOW_SESSION: &str = "始终允许";
pub const CLOUD_REJECT: &str = "拒绝";

/// 云端写门阀的选项：只有 label，没有描述小字（2026-11-26 用户：「选项卡里的描述
/// 是不是也可以去掉，感觉有点多余」）。这三行 desc 每次弹卡都一样、是套话，
/// 「允许 / 始终允许 / 拒绝」本身已自解释。`desc` 空串序列化时被跳过，
/// 前端那行 `{#if opt.desc}` 自然不渲染，不留兼容分支。
/// ⚠️ 只针对门阀卡：`ask_user` 工具那种选项卡的 desc 是模型针对具体问题写的，保留。
pub fn cloud_write_options(allow_remember: bool) -> Vec<AskOption> {
    let mut opts = vec![AskOption::new(CLOUD_ALLOW_ONCE, "")];
    if allow_remember {
        opts.push(AskOption::new(CLOUD_ALLOW_SESSION, ""));
    }
    opts.push(AskOption::new(CLOUD_REJECT, ""));
    opts
}

/// 人在云端门阀上点的那个选择。调用方用它决定「执不执行」和「记不记例外」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloudWriteDecision {
    AllowOnce,
    /// 放行，并把当前工具名记进本次会话的例外（高风险动作不会返回这个）。
    AllowSession,
    Reject,
}

impl CloudWriteDecision {
    pub fn allowed(self) -> bool {
        matches!(self, Self::AllowOnce | Self::AllowSession)
    }
}

/// 云端写权限门阀（docs/36）：拦下一条要审核的写，挂选项卡问人。
///
/// 跟 [`ask_user`] 同一套挂起（approvals 表 + oneshot + 200ms 看停止旗）。选项卡形态是为了
/// 群会话也能点（`request_cloud_write` 用 options，群卡有现成回调）。无人值守没人答 ⇒ `Reject`
/// （不挂永远没人答的卡）。
///
/// `allow_remember = false`（高风险工具）时卡上只有允许 / 拒绝；即便群里有人手打「始终允许」
/// 也只按允许一次处理，不会记例外。
///
/// `im` 传这一轮的运行态：入队后同步把选项卡发到群里（飞书 / 企微真按钮卡、钉钉 inline），
/// 桌面端会话传 `None`。发卡失败不阻断桌面那张卡。
/// ⚠️⚠️ 所有授权卡 / 选项卡同一口径：**常驻、不判死、不画倒计时**。没有时间上限、
/// 没有提前收卡的中间态：人什么时候点「允许」，这一笔写就什么时候放行。
/// 收卡只由**人答 / 点停止 / 轮次结束**（`cancel_pending_for`）驱动。
///
/// 曾经有过 `max = HTTP 超时 - 30s` 和「请求断开就按拒绝收卡」两条提前收卡路径，
/// 结果是人没及时点时卡被收 / HTTP 先超时，后来点允许已经送不到，agent 拿到 timeout
/// （2026-11-25 用户报的就是这个）。HTTP handler 拿不到可靠的连接断开信号，
/// 所以那条路只可能是假兜底 —— 直接不实现。
pub async fn ask_cloud_write(
    status: &Status,
    run_id: &str,
    title: &str,
    detail: Option<&str>,
    im: Option<&crate::im::ImState>,
    allow_remember: bool,
    preview: Option<serde_json::Value>,
) -> CloudWriteDecision {
    if status.is_unattended(run_id) {
        return CloudWriteDecision::Reject;
    }
    let options = cloud_write_options(allow_remember);
    let (id, rx) = status.request_cloud_write(run_id, title, detail, allow_remember, preview);
    super::ask::bridge_question_to_im(im, run_id, &id, title, &options);
    let answered = wait_reply(status, run_id, rx, None).await;
    let decision = match answered.as_deref() {
        Some(CLOUD_ALLOW_ONCE) => CloudWriteDecision::AllowOnce,
        Some(CLOUD_ALLOW_SESSION) if allow_remember => CloudWriteDecision::AllowSession,
        // 「始终允许」被手动打进高风险题卡 ⇒ 只当这一回允许，不记例外。
        Some(CLOUD_ALLOW_SESSION) => CloudWriteDecision::AllowOnce,
        _ => CloudWriteDecision::Reject,
    };
    if decision == CloudWriteDecision::Reject {
        status.resolve_question(&id, String::new());
    }
    decision
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 云端写门阀（docs/36）：选项卡卡，允许才执行；「始终允许」单独回给调用方记例外；
    /// 拒绝 / 空答都不放行；高风险卡没有那个选项；无人值守直接拒不挂卡。
    #[tokio::test]
    async fn cloud_write_gate_only_passes_on_explicit_allow() {
        let s = std::sync::Arc::new(crate::status::Status::new(&["c".into()]));
        let s2 = s.clone();
        let handle = tokio::spawn(async move {
            ask_cloud_write(&s2, "run-1", "任务 · 新增", None, None, true, None).await
        });
        // 轮询等卡挂上（push_live_line 是异步的）。
        let mut card = None;
        for _ in 0..100 {
            if let Some(a) = s.approvals_for("run-1").first() {
                card = Some(a.clone());
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let card = card.expect("该挂一张门阀卡");
        assert_eq!(card.kind, "cloud_write");
        assert_eq!(card.options.len(), 3, "必须是选项卡（群会话才能点）");
        assert!(card.options.iter().any(|o| o.label == CLOUD_ALLOW_ONCE));
        assert!(card.options.iter().any(|o| o.label == CLOUD_ALLOW_SESSION));
        assert!(card.options.iter().any(|o| o.label == CLOUD_REJECT));
        assert!(
            card.options.iter().all(|o| o.desc.is_empty()),
            "门阀选项不画描述小字：label 已自解释（2026-11-26 用户）"
        );

        assert!(s.resolve_question(&card.id, CLOUD_ALLOW_SESSION.to_owned()));
        assert_eq!(
            handle.await.unwrap(),
            CloudWriteDecision::AllowSession,
            "点始终允许要单独回给调用方记例外"
        );
        assert!(s.approvals_for("run-1").is_empty(), "答完摘卡");
    }

    #[tokio::test]
    async fn cloud_write_gate_denies_on_reject_and_when_unattended() {
        let s = std::sync::Arc::new(crate::status::Status::new(&["c".into()]));
        let s2 = s.clone();
        let handle = tokio::spawn(async move {
            ask_cloud_write(&s2, "run-1", "任务 · 新增", None, None, true, None).await
        });
        let mut id = None;
        for _ in 0..100 {
            if let Some(a) = s.approvals_for("run-1").first() {
                id = Some(a.id.clone());
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(s.resolve_question(&id.expect("挂卡了"), CLOUD_REJECT.to_owned()));
        assert_eq!(handle.await.unwrap(), CloudWriteDecision::Reject);

        // 无人值守：直接拒，不挂卡
        let s3 = crate::status::Status::new(&["c".into()]);
        s3.mark_unattended("run-2");
        assert_eq!(
            ask_cloud_write(&s3, "run-2", "任务 · 新增", None, None, true, None).await,
            CloudWriteDecision::Reject
        );
        assert!(s3.approvals_for("run-2").is_empty(), "无人值守不挂卡");
    }

    /// 高风险动作：卡上只有允许 / 拒绝；手打「始终允许」也只当一次允许，调用方不会记例外。
    #[tokio::test]
    async fn high_risk_cloud_write_has_no_remember_option() {
        let s = std::sync::Arc::new(crate::status::Status::new(&["c".into()]));
        let s2 = s.clone();
        let handle = tokio::spawn(async move {
            ask_cloud_write(&s2, "run-3", "状态列 · 删除", None, None, false, None).await
        });
        let mut card = None;
        for _ in 0..100 {
            if let Some(a) = s.approvals_for("run-3").first() {
                card = Some(a.clone());
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let card = card.expect("该挂一张门阀卡");
        assert_eq!(card.options.len(), 2, "高风险不提供始终允许");
        assert!(!card.options.iter().any(|o| o.label == CLOUD_ALLOW_SESSION));
        assert!(s.resolve_question(&card.id, CLOUD_ALLOW_SESSION.to_owned()));
        assert_eq!(handle.await.unwrap(), CloudWriteDecision::AllowOnce);
    }

    /// 云端授权选项卡**常驻不判死**：跨过好几拍 200ms 轮询仍挂着，人过一会儿点
    /// 「允许」照样放行（2026-11-25 用户报「卡没及时点、后来点允许 agent 却是 timeout」）。
    /// 所有卡都不下发到期时刻、不画倒计时，这里钉住那条边界。
    #[tokio::test]
    async fn cloud_write_card_waits_indefinitely_until_answered() {
        let s = std::sync::Arc::new(crate::status::Status::new(&["c".into()]));
        let s2 = s.clone();
        let handle = tokio::spawn(async move {
            ask_cloud_write(&s2, "run-wait", "任务 · 新增", None, None, true, None).await
        });
        let mut card = None;
        for _ in 0..100 {
            if let Some(a) = s.approvals_for("run-wait").first() {
                card = Some(a.clone());
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let card = card.expect("该挂一张门阀卡");

        // 跨过好几拍 200ms 轮询（远超以前那个 80ms 的 max）：没人答也不许自己收卡。
        tokio::time::sleep(Duration::from_millis(450)).await;
        assert!(!handle.is_finished(), "人没点时不能自己到点收卡");
        assert_eq!(s.approvals_for("run-wait").len(), 1, "卡要一直挂着");

        // 过一会儿人点「允许」⇒ 照样放行。
        assert!(s.resolve_question(&card.id, CLOUD_ALLOW_ONCE.to_owned()));
        assert_eq!(handle.await.unwrap(), CloudWriteDecision::AllowOnce);
    }

    /// 轮次收尾后才有云端卡回话 ⇒ 只能往已落盘的时间线**追加**，
    /// 不能拿卡的两行把整轮 17 个工具调用覆盖掉（2026-11-25 实机回归）。
    #[tokio::test]
    async fn late_approval_lines_append_to_finished_timeline() {
        let s = crate::status::Status::new(&["c".into()]);
        let id = format!("late-approval-lines-{}", std::process::id());
        let old = vec![
            crate::stream::LiveLine::new(crate::stream::KIND_TEXT, "完整正文仍在"),
            crate::stream::LiveLine::new(crate::stream::KIND_TOOL, "MCP: tool {}"),
        ];
        crate::history::save_lines(&id, &old, false).expect("预置完整时间线");

        let late = crate::stream::LiveLine::new(
            crate::stream::KIND_TOOL,
            "等你审核云端操作：任务 · 新增",
        );
        s.push_live_line(&id, late.clone());
        s.flush_lines(&id);

        let got = crate::history::read_lines(&id).expect("读").expect("要有");
        assert_eq!(got.lines.len(), old.len() + 1);
        assert_eq!(&got.lines[..old.len()], &old[..], "原有正文 / 工具行不能丢");
        assert_eq!(got.lines[old.len()], late, "卡的新行要追加在末尾");
    }

    /// 同一轮连续两笔写：旧卡被新卡顶掉（按没答收单），界面上永远只有一张可点。
    #[tokio::test]
    async fn only_latest_cloud_write_card_survives() {
        let s = crate::status::Status::new(&["c".into()]);
        let (id1, rx1) = s.request_cloud_write("run-one", "任务 · 新增", None, true, None);
        let (id2, _rx2) = s.request_cloud_write("run-one", "任务 · 修改", None, true, None);
        assert_ne!(id1, id2, "每张卡有独立 id");
        assert_eq!(rx1.await.unwrap(), "", "旧卡的等待方按没答收单");
        let cards = s.approvals_for("run-one");
        assert_eq!(cards.len(), 1, "不能同时出现两张云端写卡");
        assert_eq!(cards[0].id, id2);
    }

    /// ⚠️⚠️ **默认权限下「命令里有没有删除动作」这张判据表**。
    ///
    /// 2026-11-06 用户拍板：`run_command` 的删除要授权（有人在场弹框、无人值守直接拒）。
    /// 判据是命令原文的 token，两半都得钉住：
    /// - **认得出的必须认出来**（漏一次 = 该问没问，用户以为有人看着）；
    /// - **认不出来的不许乱认**（`cargo clean` / `mvn clean` 每轮构建都敲，每次都问就成噪音）。
    /// 下半截那两条是**故意写进测试的已知盲区**：变量拼出来的、脚本里的 API。它们不是
    /// 回归，是这道门的能力边界（见模块头那条 ⚠️：这是提醒，不是安全边界）。
    #[test]
    fn command_deletes_matches_delete_actions_only() {
        for cmd in [
            "rm -rf build",
            "sudo rm -f ~/notes.txt",
            "/bin/rm a.txt",
            "RM -rf x",
            "del C:\\Users\\x\\a.txt",
            "rmdir old/",
            "unlink a.bin",
            "find . -name '*.log' -delete",
            "rsync -a --delete src/ dst/",
            "git clean -fdx",
            "bash -c \"rm -rf /tmp/a\"",
            "ls | xargs rm",
            "find . -exec rm {} ;",
            "echo hi && rm -rf out",
            "python -c 'import os; os.remove(\"a\")' ; rm b",
            // 变量拼出来的**也算认得出** —— 前提是动词本身写在命令原文里（`R=rm` 这一半）
            "R=rm; $R -rf x",
            // 进回收站也是删（用户看不见文件了，就是没了）
            "trash notes.txt",
            "trash-put ~/Desktop/a.png",
            "/usr/bin/trash-put build",
            // git 这一族：删除开关才算，光是子命令名不算
            "git branch -D old-feature",
            "git branch --delete unmerged-branch",
            "git worktree remove --force ../wt-login",
        ] {
            assert!(command_deletes(cmd).is_some(), "这条是删除，该问人：{cmd}");
        }

        for cmd in [
            "cargo clean",
            "mvn clean package",
            "cat .env",
            "ls -la",
            "mv a.txt b.txt",
            "git checkout -- a.txt",
            "tar -cf out.tar src",
            "cargo build -p projecty-agentd",
            // 列一下分支 / 摘掉一个干净的 worktree：什么都没删，别问
            "git branch",
            "git branch -a",
            "git branch --show-current",
            "git worktree remove ../wt-login",
            // 已知盲区 = **动词不在原文里**的那些（不是安全边界，模块头写了这条 ⚠️）：
            "$CMD -rf x",
            "python -c \"import os; os.remove('a')\"",
            "bash /tmp/cleanup.sh",
        ] {
            assert!(
                command_deletes(cmd).is_none(),
                "这条不该问，问了就是噪音 / 或超出文本判据的能力：{cmd}"
            );
        }

        // 认出来的那一下要能在框里说清「因为哪一下」：裸 `clean` 必须带着 `git` 才算删除。
        assert_eq!(command_deletes("git clean -fdx").as_deref(), Some("git clean"));
        assert_eq!(command_deletes("rm -rf build").as_deref(), Some("rm"));
        assert_eq!(
            command_deletes("git branch -D old").as_deref(),
            Some("git branch -D")
        );
        assert_eq!(
            command_deletes("trash-put a.png").as_deref(),
            Some("trash-put")
        );
    }

    /// 「丢掉未提交的改动」和「删文件」在人的感受里是同一件事（2026-11-06 用户：
    /// 「git checkout 也算吧」）。这一族**必须带形状判断** —— 子命令名本身不是判据：
    /// `git checkout main` 每轮都敲，每次都问就成了纯噪音。
    #[test]
    fn command_discards_matches_only_the_git_discard_shapes() {
        for cmd in [
            "git restore .",
            "git restore --source=HEAD~1 src/a.ts",
            "git reset --hard",
            "git reset HEAD~1 --hard",
            "sudo git reset --hard origin/main",
            "git checkout -- src/a.ts",
            "git checkout .",
            "git checkout ./tmp/a",
            "git checkout Cargo.toml",
            "git checkout HEAD -- notes.txt",
            // 带强制开关的 checkout：明说了「本地改动不要了」，不用路径也算
            "git checkout -f main",
            "git checkout --force origin/main",
            // 收进 stash 的那一版本被扔掉 = 拿不回来了
            "git stash drop",
            "git stash drop stash@{1}",
            "git stash clear",
            // 分段判：`&&` 后面那条才算，前一条的参数不能借过来
            "cd /tmp/repo && git checkout -- a.txt",
            "git status && git restore .",
            "/usr/local/bin/git checkout -- a.txt",
            // ⚠️ 已知误伤：带点的**标签**看着像文件名。多问一次，有「不再问」兜着 ——
            // 钉在这里是让下次改判据的人知道这条是**故意**留的，不是没测到。
            "git checkout v1.2.3",
        ] {
            assert!(
                command_discards(cmd).is_some(),
                "这条会丢掉未提交的改动，该问：{cmd}"
            );
        }

        for cmd in [
            // 切分支 / 建分支：内容一点没动
            "git checkout main",
            "git checkout -b feature/login",
            "git checkout origin/main",
            "git checkout HEAD~1",
            "git checkout -",
            // 只动指针、不碰文件
            "git reset",
            "git reset HEAD~1",
            "git reset --soft HEAD~1",
            "git reset --mixed HEAD~1",
            // 可逆、且高频
            "git stash",
            "git stash push -m wip",
            "git stash list",
            "git stash pop",
            // 归删除判据管，不该由这一条重复报
            "git clean -fdx",
            "rm -rf build",
            "git branch -D old",
            // 裸 `restore` 不是 git（shell 内建 / 备份工具），不猜
            "restore /etc/profile",
            "cargo clean",
            "ls -la",
        ] {
            assert!(
                command_discards(cmd).is_none(),
                "这条不该问，问了就是噪音：{cmd}"
            );
        }

        assert_eq!(
            command_discards("git reset --hard").as_deref(),
            Some("git reset --hard")
        );
        assert_eq!(
            command_discards("git checkout -- a.txt").as_deref(),
            Some("git checkout")
        );
        assert_eq!(
            command_discards("git stash clear").as_deref(),
            Some("git stash drop")
        );
    }

    /// 三件判据**同时命中**时（`rm .env`）理由怎么串：一条命令只弹一个框，
    /// 所以这里必须一句装得下三件，且顺序固定（删除 → 丢改动 → 敏感文件）。
    /// 确认框和工具说明共用这个函数 ⇒ 断言这里 = 断言两处。
    #[test]
    fn command_concern_merges_all_three_reasons_in_one() {
        assert_eq!(command_concern("rm -rf build").as_deref(), Some("会删除文件"));
        assert_eq!(
            command_concern("git restore .").as_deref(),
            Some("会丢弃未提交的改动")
        );
        let both = command_concern("rm -f a.txt && git checkout -- b.txt").unwrap();
        assert!(both.contains("会删除文件"), "{both}");
        assert!(both.contains("会丢弃未提交的改动"), "{both}");
        let all3 = command_concern("rm .env").unwrap();
        assert!(all3.contains("会删除文件"), "{all3}");
        assert!(all3.contains("会读取敏感文件 .env"), "{all3}");
        assert!(
            !all3.contains("丢弃"),
            "纯删除不该被说成丢改动：{all3}"
        );
        // 三件都不沾 ⇒ `None` = 不问（这条口径不许偷偷变成「有命令就问」）
        assert_eq!(command_concern("ls -la"), None);
        assert_eq!(command_concern("git status"), None);
    }

    /// `sensitive` 判据接到门禁上的**集成合同**：误报样本不该弹框，真读敏感文件的
    /// 必须在理由里点名那个文件。样本舱（`sensitive_cases`）锁纯函数，这条锁调用链 ——
    /// 哪天有人在 approval 里另写一套判据、或忘了调 `command_touches`，这里就红。
    #[test]
    fn sensitive_gate_contract() {
        // 放过：代码片段 / 搜索词 / 自然语言（这些误报会把真拦截一起废掉）
        for cmd in [
            r#"python3 -c "for e in events: print(e.key)""#,
            "python3 - <<'PY'\nfor e in d:\n    k = e.key\nPY",
            r#"grep -rn "credentials" agentd/src"#,
            r#"git commit -m "顺手把 .env 说明补上""#,
        ] {
            assert_eq!(command_concern(cmd), None, "误报不该弹框：{cmd}");
        }
        // 仍拦：理由必须点名文件，用户才知道「为什么问」
        for (cmd, file) in [
            ("cat .env", ".env"),
            ("cp .env /tmp", ".env"),
            ("cat tls/server.key", "tls/server.key"),
            ("openssl rsa -in server.pem", "server.pem"),
        ] {
            let why = command_concern(cmd).unwrap_or_else(|| panic!("{cmd} 该弹框"));
            assert!(
                why.contains(&format!("会读取敏感文件 {file}")),
                "{cmd} 的理由没点名 {file}：{why}"
            );
        }
    }

    /// 确认框那**两行**长什么样 —— 界面 `ApprovalBar` 原样显示 `summary`，第一行渲染成
    /// 一句人话（为什么问），第二行渲染成等宽的命令块。
    /// 工具说明 `DESC_RUN_COMMAND` 里举的例子必须由同一个函数生成，否则改了措辞两处会打架。
    #[test]
    fn run_command_summary_is_the_line_the_user_sees() {
        let root = Path::new("/tmp/projecty-approval-root");
        let scratch = Path::new("/tmp/projecty-approval-root/scratch");
        assert_eq!(
            run_command_summary(root, scratch, "rm -rf build").as_deref(),
            Some("会删除文件\nrm -rf build")
        );
        assert_eq!(
            run_command_summary(root, scratch, "git reset --hard").as_deref(),
            Some("会丢弃未提交的改动\ngit reset --hard")
        );
        assert_eq!(run_command_summary(root, scratch, "ls -la"), None);
        // 说明里那个例子就是这里生成的（测试直接吃 `prompts` 的常量，不另抄一份）
        let desc = crate::assistant::prompts::DESC_RUN_COMMAND.replace('`', "");
        let sample = run_command_summary(root, scratch, "rm -rf build").unwrap();
        let (why, cmd) = sample.split_once('\n').expect("两行：原因 + 命令");
        assert!(
            desc.contains(why) && desc.contains(cmd),
            "工具说明里的例子和实际弹框的句子打架了：说明里没有「{sample}」"
        );
    }

    /// 在**本会话的临时目录**里删东西不问 —— 那是草稿纸（2026-11-14 用户：
    /// 「如果这个目录无关紧要，是不是不应该被门禁」）。
    ///
    /// 实机形态就是那条把卡片撑爆的命令：`cd <scratch>/zb1 && … && rm -rf frames`。
    #[test]
    fn deleting_inside_the_session_scratch_does_not_ask() {
        let root = std::env::temp_dir().join("projecty-gate-root");
        let scratch = crate::scratch::session_dir("gate-test");
        let dir = scratch.join("zb1");

        // 典型形态：cd 进自己的临时目录 → 清掉自己的产物 → 重跑
        let ok = format!("cd {} && rm -rf frames && node capture.mjs", dir.display());
        assert_eq!(run_command_summary(&root, &scratch, &ok), None, "{ok}");

        // 绝对路径指着临时目录里的东西，同样不问
        let abs = format!("rm -rf {}/frames", dir.display());
        assert_eq!(run_command_summary(&root, &scratch, &abs), None, "{abs}");

        // 命令里还伸到别处 ⇒ 照旧问（豁免只对「全在临时目录里」成立）
        let mixed = format!("cd {} && rm -rf $HOME/Documents/x", dir.display());
        assert!(
            run_command_summary(&root, &scratch, &mixed).is_some(),
            "伸到临时目录外了还放行：{mixed}"
        );

        // 删除目标是变量拼的 ⇒ 判不了，宁可不豁免
        let vague = format!("cd {} && rm -rf $TARGETS", dir.display());
        assert!(
            run_command_summary(&root, &scratch, &vague).is_some(),
            "变量拼的删除目标不该被当成「在临时目录里」：{vague}"
        );

        // 只有变量拼出来的目录（抠不出路径）⇒ 不算命中，照旧问
        assert!(run_command_summary(&root, &scratch, "cd $SCRATCH && rm -rf *").is_some());

        // 实机那条：heredoc 改脚本 + 清 frames + 重跑。`OUT=$PWD` 这种跟删除无关的
        // 变量不许把豁免弄丢（2026-11-14 用户弹的那个框就是这条命令）。
        let real = format!(
            "cd {} && python3 - <<'PY'\nprint(1)\nPY\nrm -rf frames && OUT=$PWD node capture.mjs",
            dir.display()
        );
        assert_eq!(
            run_command_summary(&root, &scratch, &real),
            None,
            "实机那条长命令也该放行：{real}"
        );
    }

    /// `run_command` 里的**明显目录外路径**要问 —— 2026-11-12 用户那次 `mkdir -p
    /// ~/workspace/hn-digest` 没问就直接建出来了，模型因此以为“目录外可以写”。
    #[test]
    fn run_command_detects_obvious_outside_paths() {
        let base = std::env::temp_dir();
        let root = base.join("projecty-outside-root");
        let outside = base.join("projecty-outside-other/x");
        let inside = root.join("x");

        let out_cmd = format!("mkdir -p {}", outside.display());
        assert!(
            command_outside(&root, &out_cmd).is_some(),
            "工作目录外的绝对路径要命中：{out_cmd}"
        );
        let in_cmd = format!("mkdir -p {}", inside.display());
        assert_eq!(
            command_outside(&root, &in_cmd),
            None,
            "工作目录里的路径不该问：{in_cmd}"
        );
        assert_eq!(command_outside(&root, "cargo test -p projecty-agentd"), None);

        let redirect = format!("curl -o {} https://example.com", outside.display());
        assert!(
            command_outside(&root, &redirect).is_some(),
            "重定向式写目录外也要命中：{redirect}"
        );
    }

    /// 相对路径跟着 `cd` 走 —— 2026-11-14 用户那条
    /// `cd <scratch>/proj && … && cd assets && zip ../assets.zip .`
    /// 被报成「会访问 `/Users/you/workspace/assets.zip`」，
    /// 而那个文件根本不存在（真实产物在 `<scratch>/proj/`）。
    #[test]
    fn relative_paths_follow_cd() {
        let base = std::env::temp_dir().join(format!("projecty-cd-{}", std::process::id()));
        let root = base.join("work");
        let other = base.join("other");
        let scratch = crate::scratch::session_dir("cd-test");
        let dir = scratch.join("zb1");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::create_dir_all(&other).unwrap();

        // 实机那条：一路 cd 进临时目录，`../x.zip` 落在临时目录里 ⇒ 不问
        let real = format!(
            "cd {} && mkdir -p assets && cd assets && zip -q -r ../assets.zip . && cd ..",
            dir.display()
        );
        assert_eq!(command_outside(&root, &real), None, "{real}");

        // 工作目录里 `cd sub && cp a.txt ../b.txt`：`..` 回到 root 里面 ⇒ 不问
        let inside = format!("cd {} && cp a.txt ../b.txt", root.join("sub").display());
        assert_eq!(command_outside(&root, &inside), None, "{inside}");

        // cd 到工作目录外：cd 的目标本身还是要问
        let out_cd = format!("cd {} && ls", other.display());
        assert!(
            command_outside(&root, &out_cd).is_some(),
            "cd 到目录外要问：{out_cd}"
        );

        // cd 出去之后的相对路径，也是目录外
        let out_rel = format!("cd {} && cp a.txt ../x.txt", other.display());
        assert!(
            command_outside(&root, &out_rel).is_some(),
            "cd 出去再 `../x` 要问：{out_rel}"
        );
    }

    #[test]
    fn memory_key_is_scoped_by_root() {
        let a = Path::new("/tmp/ws-a");
        let b = Path::new("/tmp/ws-b");
        assert_eq!(
            memory_key(a, "run_command", "ls"),
            memory_key(a, "run_command", "ls")
        );
        assert_ne!(
            memory_key(a, "run_command", "ls"),
            memory_key(b, "run_command", "ls")
        );
        assert_ne!(
            memory_key(a, "run_command", "ls"),
            memory_key(a, "edit_file", "ls")
        );
    }

    #[tokio::test]
    async fn ensure_allowed_waits_then_passes() {
        let s = crate::status::Status::new(&["c".into()]);
        let root = Path::new("/tmp/ws");
        // 没有记忆 ⇒ 要问。挂起后在另一个任务里放行。
        let s2 = std::sync::Arc::new(s);
        let s3 = s2.clone();
        let handle = tokio::spawn(async move {
            ensure_allowed(
                &s3,
                root,
                "run-1",
                "edit_file",
                "a.txt",
                "改动文件 a.txt".into(),
            )
            .await
            .is_ok()
        });
        // 等条目挂上（轮询比 sleep 稳）
        for _ in 0..100 {
            if !s2.approvals_for("run-1").is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let list = s2.approvals_for("run-1");
        assert_eq!(list.len(), 1, "该挂起一条");
        assert_eq!(list[0].kind, "edit_file");
        assert!(s2.resolve_approval(&list[0].id, true, false), "该放行");
        assert!(handle.await.unwrap(), "放行后工具该继续");
        assert!(s2.approvals_for("run-1").is_empty(), "处理完表该空");
    }

    #[tokio::test]
    async fn remember_makes_the_next_one_pass_through() {
        let s = std::sync::Arc::new(crate::status::Status::new(&["c".into()]));
        let root = Path::new("/tmp/ws");
        let s3 = s.clone();
        let handle = tokio::spawn(async move {
            ensure_allowed(
                &s3,
                root,
                "run-1",
                "edit_file",
                "a.txt",
                "改动文件 a.txt".into(),
            )
            .await
            .is_ok()
        });
        for _ in 0..100 {
            if !s.approvals_for("run-1").is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let id = s.approvals_for("run-1")[0].id.clone();
        assert!(s.resolve_approval(&id, true, true), "放行并记住");
        assert!(handle.await.unwrap());
        // 第二件同样的事：直接过，不再挂起
        let s3 = s.clone();
        let again = tokio::spawn(async move {
            ensure_allowed(
                &s3,
                root,
                "run-2",
                "edit_file",
                "a.txt",
                "改动文件 a.txt".into(),
            )
            .await
            .is_ok()
        });
        assert!(again.await.unwrap(), "记住过的要直接放行");
        assert!(s.approvals_for("run-2").is_empty(), "不该再挂起");
    }

    #[tokio::test]
    async fn denial_blocks_the_tool() {
        let s = std::sync::Arc::new(crate::status::Status::new(&["c".into()]));
        let root = Path::new("/tmp/ws");
        let s3 = s.clone();
        let handle = tokio::spawn(async move {
            ensure_allowed(
                &s3,
                root,
                "run-1",
                "run_command",
                "rm -rf x",
                "运行命令：rm -rf x".into(),
            )
            .await
        });
        for _ in 0..100 {
            if !s.approvals_for("run-1").is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let id = s.approvals_for("run-1")[0].id.clone();
        assert!(s.resolve_approval(&id, false, false), "拒绝");
        let err = handle.await.unwrap().unwrap_err();
        assert!(
            err.message().contains("没有批准"),
            "错误要说明是被拒：{}",
            err.message()
        );
        // ⚠️ 这一句是**所有**审批闸门共用的（批次13 从 `read_file` 挪到这里）：
        // 被拒后模型的第一反应是换个工具再试一次（不让 `read_file` 就 `run_command cat`），
        // 那既绕开了审批，又让同一次拒绝在界面上叠两三个框。
        assert!(
            err.message().contains("别换个办法绕"),
            "回执要拦住它换路子重试：{}",
            err.message()
        );
    }

    /// 群机器人（内置助手）：授权**直接拒**、不进等待队列 —— 群里根本没有审批通道。
    /// 2026-10-26 用户：「在钉钉群里安排了任务，一直没回复，打开Projecty才发现原来在等授权」。
    #[tokio::test]
    async fn no_approver_denies_at_once_without_queueing() {
        let s = crate::status::Status::new(&["c".into()]);
        s.mark_no_approver("run-im");
        let err = tokio::time::timeout(
            Duration::from_secs(2),
            ensure_allowed(
                &s,
                Path::new("/tmp/ws"),
                "run-im",
                "outside_workdir",
                "/tmp/x.ts",
                "访问工作目录之外：/tmp/x.ts".into(),
            ),
        )
        .await
        .expect("不该挂起等人（挂起就会超时）")
        .unwrap_err();
        assert!(
            err.message().contains("群里没人能批"),
            "错误要说清为什么被拒：{}",
            err.message()
        );
        assert!(s.approvals_for("run-im").is_empty(), "不该进等待队列");
    }

    /// 无人值守（定时任务 / 事件自动执行）：和群里同一处置 —— **直接拒、不进等待队列**。
    /// 删除命令走的就是这道门（2026-11-06 用户：「无人值守下默认权限直接拒绝」），
    /// 所以这里钉的是「自动跑的那轮绝不会因为一条 `rm` 挂十分钟等人点按钮」。
    #[tokio::test]
    async fn unattended_denies_at_once_without_queueing() {
        let s = crate::status::Status::new(&["c".into()]);
        s.mark_unattended("run-cron");
        let err = tokio::time::timeout(
            Duration::from_secs(2),
            ensure_allowed(
                &s,
                Path::new("/tmp/ws"),
                "run-cron",
                "run_command",
                "rm -rf build",
                "运行命令（会删东西 · rm）：rm -rf build".into(),
            ),
        )
        .await
        .expect("不该挂起等人（挂起就会超时）")
        .unwrap_err();
        assert!(
            err.message().contains("没人能确认这一步"),
            "错误要说清为什么被拒：{}",
            err.message()
        );
        assert!(s.approvals_for("run-cron").is_empty(), "不该进等待队列");
    }

    /// 但 `ask_user` **照等**：群里能点选项卡、Projecty里也能点，这是唯一有人能回的通路。
    #[tokio::test]
    async fn no_approver_still_waits_for_ask_user() {
        let s = std::sync::Arc::new(crate::status::Status::new(&["c".into()]));
        s.mark_no_approver("run-im");
        let s2 = s.clone();
        let handle = tokio::spawn(async move {
            ask_user(
                &s2,
                "run-im",
                "选哪个？",
                vec![
                    AskOption::new("A", "先跑 A，快"),
                    AskOption::new("B", "先跑 B，稳"),
                ],
                None,
                |_| {},
            )
            .await
        });
        for _ in 0..100 {
            if !s.approvals_for("run-im").is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let q = s.approvals_for("run-im");
        assert_eq!(q.len(), 1, "问答题该挂上");
        assert_eq!(q[0].kind, "ask_user");
        assert!(s.resolve_question(&q[0].id, "B".to_owned()), "该能答");
        assert_eq!(handle.await.unwrap().as_deref(), Some("B"));
    }

    /// 「停止」要能打断**确认框**的等待 —— 跟题卡同一个出口（`wait_reply`）。
    /// 以前这里只对着 oneshot 干等：界面上点了停止，这一轮还得挂满十分钟。
    #[tokio::test]
    async fn stop_interrupts_an_approval_wait() {
        let s = std::sync::Arc::new(crate::status::Status::new(&["c".into()]));
        // 先给这次执行挂上存活凭证（`Builtin` 形态），否则「停止」没处使力。
        let mut live = s.begin_run("c", "run-1", None);
        live.attach_builtin();
        let s2 = s.clone();
        let handle = tokio::spawn(async move {
            ensure_allowed(
                &s2,
                Path::new("/tmp/ws"),
                "run-1",
                "outside_workdir",
                "/tmp/x.ts",
                "访问工作目录之外：/tmp/x.ts".into(),
            )
            .await
        });
        for _ in 0..100 {
            if !s.approvals_for("run-1").is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(s.approvals_for("run-1").len(), 1, "该挂起一条");
        assert!(
            s.request_stop_with_reason("run-1", "已手动停止").is_some(),
            "这次执行还在跑"
        );
        let err = tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("点了停止不该再干等")
            .unwrap()
            .unwrap_err();
        assert!(err.message().contains("没有批准"), "{}", err.message());
        assert!(s.approvals_for("run-1").is_empty(), "停止后表里那条该摘掉");
    }

    /// 题卡不判死：`max = None` 的等待不会自己到点收掉（2026-11-15 产品判断）。
    #[tokio::test]
    async fn question_wait_has_no_deadline() {
        let s = std::sync::Arc::new(crate::status::Status::new(&["c".into()]));
        let (tx, rx) = oneshot::channel::<String>();
        let s2 = s.clone();
        let handle = tokio::spawn(async move { wait_reply(&s2, "run-1", rx, None).await });
        // 跨过好几拍 200ms 轮询：没有 deadline 就只能还挂着。
        tokio::time::sleep(Duration::from_millis(450)).await;
        assert!(!handle.is_finished(), "题卡不该自己到点消失");
        assert!(tx.send("A".to_owned()).is_ok(), "挂着才收得到答案");
        assert_eq!(handle.await.unwrap().as_deref(), Some("A"));
    }

    /// 拆需求卡：带整份计划载荷、不判死；人确认后才唤醒工具（2026-11-23 用户拍板「跟 ask_user 一样在浮层里确认」）。
    /// 这是「先确认再落库」的回归保护：卡上没 plan 前端画不出拆解图；卡判死就没人能确认；
    /// 提前放开工具，模型就会自己接着建任务，用户看到的浮层形同虚设。
    #[tokio::test]
    async fn decomposition_card_carries_plan_and_waits_for_confirm() {
        let s = std::sync::Arc::new(crate::status::Status::new(&["c".into()]));
        let plan = serde_json::json!({
            "connection": "本地",
            "result": {
                "project_key": "p1",
                "plan": {
                    "requirement": "拆登录",
                    "nodes": [{ "local_id": "n1", "title": "前端" }]
                }
            }
        });
        let s2 = s.clone();
        let plan2 = plan.clone();
        let handle = tokio::spawn(async move {
            ask_decomposition(&s2, "run-1", "拆好了，等你确认", plan2).await
        });

        // 挂卡走 push_live_line（要 Tokio runtime），异步落表，轮询等它出现。
        let mut card = None;
        for _ in 0..100 {
            if let Some(c) = s.approvals_for("run-1").first() {
                card = Some(c.clone());
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let card = card.expect("该挂一张拆需求卡");
        assert_eq!(card.kind, "decomposition", "别混进 ask_user / 确认框，否则前端渲染成选项卡");
        assert_eq!(
            card.plan.as_ref(),
            Some(&plan),
            "整份计划要带到界面，前端才画得出拆解图"
        );
        assert!(card.options.is_empty(), "不是 A/B 选项卡，别渲染成按钮组");

        // 跨过好几拍 200ms 轮询：没人确认就得一直挂着，模型拿不到 tool result。
        tokio::time::sleep(Duration::from_millis(450)).await;
        assert!(!handle.is_finished(), "没确认前工具必须挂着，不能自己往下建任务");

        let receipt = "已按确认的计划建好 1 个任务";
        assert!(s.resolve_question(&card.id, receipt.to_owned()), "卡还在，答得上");
        assert_eq!(
            handle.await.unwrap(),
            DecompAnswer::Confirmed(receipt.to_owned())
        );
        assert!(s.approvals_for("run-1").is_empty(), "答完表里该摘掉");
    }

    /// 「人点了取消」和「这一轮结束了、人还没看」必须分得开（2026-11-24 用户报：
    /// 「卡片出现时我没有及时处理，它自己走到了取消」）。
    /// 以前两者都返回 `None`，工具只能笼统说「没确认（取消 / 停止）」，模型转述出来
    /// 就成了「已取消」—— 人明明只是没来得及看，这口锅不该人背。
    #[tokio::test]
    async fn decomposition_cancel_and_interrupt_are_told_apart() {
        // ① 人点了取消（前端 `cancelDecomp` 传空串）
        let s = std::sync::Arc::new(crate::status::Status::new(&["c".into()]));
        let s2 = s.clone();
        let handle = tokio::spawn(async move {
            ask_decomposition(&s2, "run-1", "拆好了，等你确认", serde_json::json!({})).await
        });
        let mut card = None;
        for _ in 0..100 {
            if let Some(c) = s.approvals_for("run-1").first() {
                card = Some(c.clone());
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let card = card.expect("该挂一张拆需求卡");
        assert!(s.resolve_question(&card.id, String::new()), "空串 = 人点了取消");
        assert_eq!(handle.await.unwrap(), DecompAnswer::Cancelled);

        // ② 这一轮被停止：卡还挂着，人可能压根没看到
        let s = std::sync::Arc::new(crate::status::Status::new(&["c".into()]));
        let mut live = s.begin_run("c", "run-2", None);
        live.attach_builtin();
        let s3 = s.clone();
        let handle = tokio::spawn(async move {
            ask_decomposition(&s3, "run-2", "拆好了，等你确认", serde_json::json!({})).await
        });
        for _ in 0..100 {
            if !s.approvals_for("run-2").is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(s.approvals_for("run-2").len(), 1, "该挂起一条");
        assert!(
            s.request_stop_with_reason("run-2", "已手动停止").is_some(),
            "这次执行还在跑"
        );
        let got = tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("点了停止不该再干等")
            .unwrap();
        assert_eq!(got, DecompAnswer::Interrupted, "没等到人 ≠ 人取消");
    }

    /// `wait_reply` 的 `max` 只留给确实自带时限的调用方（浏览器指令）。
    /// 授权卡 / 选项卡一律传 `None`；这条测试钉住 max 机制本身还在，别误删。
    #[tokio::test]
    async fn wait_reply_deadline_still_works_for_bounded_callers() {
        let s = crate::status::Status::new(&["c".into()]);
        let (_keep, rx) = oneshot::channel::<bool>();
        let got = wait_reply(&s, "run-1", rx, Some(Duration::from_millis(50))).await;
        assert_eq!(got, None, "到点该按拒绝收单");
    }

}
