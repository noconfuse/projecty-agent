//! 把 `projecty` 这条 MCP server 写进各 AI 客户端的配置文件 —— 装完 `agentd` 就不用手动配了。
//!
//! 只做**配置文件位置确定**的 12 个客户端（都在用户目录下）：Claude Desktop、Claude Code、
//! Codex CLI、Cursor、OpenCode、Kimi Code、Windsurf、Trae、WorkBuddy
//! （桌面版与 CLI 各一条，见 [`Spec`] 的说明）。
//!
//! ## 还有一个「内置」的：Projecty Agent（`assistant`）
//!
//! 它**没有外部配置文件、没有 CLI** —— agentd 自己跑 agent loop（Rig）。选它不依赖
//! 本机装了什么，所以它在 SPECS 里排第一、`detected` / `configured` / `interactive`
//! 恒为真（`statuses()` 特判）。它的 `Headless` 只是「能力判据」的占位
//! （配置校验 / 界面分组 / 工作台都用它们说「能跑」）—— 真正怎么跑见 `runner` 的
//! `is_builtin` 分支，**永远不要**拿那个 program 去起进程。
//!
//! VS Code **不做**：它的 MCP 配置是**项目级**的（`.vscode/mcp.json`），用户级那份在
//! 「用户 profile 目录」下、磁盘绝对路径官方没给死（随 profile 变）⇒ 运行器定位不到，
//! 写错地方比不写更糟。产品引导页里已经把 VS Code 整条去掉了（2026-10-11）。
//!
//! ## 条目形状（已对官方文档核过，**分四种、别照抄**）
//!
//! - **`mcpServers` 系**（Claude / Cursor / Kimi / Windsurf / Trae / WorkBuddy）：容器键恒为
//!   `mcpServers`，条目恒为 `{"command": …, "env": {…}}`。⚠️ **Trae 也是 `mcpServers`，不是
//!   `servers`**（`servers` 是 VS Code 的键）。
//! - **Codex**（TOML）：`[mcp_servers.projecty]` + `[mcp_servers.projecty.env]`。
//! - **OpenCode**：容器键是 **`mcp`**（既不是 `mcpServers`，也**不是** `mcp.servers` ——
//!   引导页原来写成 `mcp.servers` 是错的，2026-10-11 已修），条目是
//!   `{"type": "local", "command": [<路径>], "environment": {…}}`：`command` 是**数组**、
//!   环境变量键叫 **`environment`**。全局配置在 `~/.config/opencode/`（文件候选
//!   `.jsonc` → `.json` → `config.json`，**`.jsonc` 优先**）。
//! ⚠️ **Trae 的用户级路径也写不死**：它不是 `~/.trae/mcp.json`（那是**项目级**的
//! `<项目>/.trae/mcp.json` 多加了 `~`），而是 VS Code 系的
//! `<app support>/<产品名>/User/mcp.json`，产品名有 `Trae CN` / `TRAE SOLO CN` /
//! `TRAE Work CN` 几种 ⇒ 只能扫一遍按名字认（`trae_path`）。
//!
//! ## 三条铁律
//!
//! 1. **只 merge、不覆盖**：用户那些文件里可能已经配了别的 MCP server，只动 `projecty`
//!    这一条；TOML 走 `toml_edit`，连注释都不丢。
//! 2. **写前备份**：原文件先复制成 `<原名>.bak`，写坏了用户自己能还原。
//! 3. **解析不了就不动**：现有文件不是合法 JSON / TOML 时直接报错返回，绝不「帮你重写一份」。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;
use serde_json::{Value, json};

/// MCP Adapter 该落在哪 —— **全仓唯一出口**（`ui.rs` 的「安装 / 覆盖」也调它）。
///
/// 界面一般会传真实路径过来（它从 `/api/mcp` 拿到了），这只是兜底。
///
/// 所有平台都装进 `~/.projecty/bin/`（和 OfficeCLI 同一层目录）：
/// - **必须用户可写**：适配器要能原地替换自己（见 `mcp-adapter/src/selfupdate.rs`）。
///   系统目录是 root 所有 ⇒ 客户端每次拉起都换不了，等于没有更新通道。
/// - **顺便也不提权**：安装脚本不会写系统目录，Agent 界面也不会弹 UAC / `pkexec`。
/// - 前端接入指南和 agentd 写客户端配置时都用这条真实路径，不依赖任何系统目录软链。
///
/// ⚠️ 后缀必须是 `.exe`，否则 Windows 起不来（`CreateProcess` 不会自己补）。
/// ⚠️⚠️ 改这里必须**同步 `agentd/install.sh` 与 `agentd/install.ps1` 的安装段、
///   前端引导页 `AgentGuideModal.svelte`** —— 三处一个口径，否则「装到 A、配置里写 B」。
pub fn mcp_dest() -> PathBuf {
    mcp_dest_for(cfg!(target_os = "windows"), crate::home_dir())
}

/// 上面那条规则的**纯逻辑版本** —— 两个平台分支在任何主机上都能单测（照 `main::home_from` 的做法）。
fn mcp_dest_for(windows: bool, home: PathBuf) -> PathBuf {
    let name = if windows {
        "projecty-mcp.exe"
    } else {
        "projecty-mcp"
    };
    home.join(".projecty").join("bin").join(name)
}

/// Office 能力（OfficeCLI）装在哪 —— **全仓唯一出口**。
///
/// 和 [`mcp_dest`] 同一层目录 `~/.projecty/bin/`：都在用户目录下，都不需要提权。
/// 对 OfficeCLI 来说这点尤其重要 —— 34MB、**按需**才装，为了它弹一次授权框不值。
///
/// 装这儿还有个副作用是对的：`~/.projecty/bin` 通常不在 PATH 里，所以用户不会莫名其妙
/// 在终端敲到它；我们靠绝对路径调（见 `assistant::effective_mcp_servers`）。
///
/// ⚠️ 后缀必须是 `.exe`，否则 Windows 起不来（`CreateProcess` 不会自己补）。
pub fn office_dest() -> PathBuf {
    office_dest_for(cfg!(target_os = "windows"), crate::home_dir())
}

/// 上面那条的**纯逻辑版本** —— 两个平台分支在任何主机上都能单测（照 `mcp_dest_for`）。
fn office_dest_for(windows: bool, home: PathBuf) -> PathBuf {
    let name = if windows {
        "officecli.exe"
    } else {
        "officecli"
    };
    home.join(".projecty").join("bin").join(name)
}

/// 界面/用户没给路径时用哪个 —— 空白 ⇒ 本平台默认。
///
/// ⚠️ 原来空串直接落一条 POSIX 字面量：Windows 上写进客户端配置的就是
/// 一条起不来的命令（而且界面上看不出哪儿不对）。
fn mcp_or_default(mcp_path: &str) -> String {
    let m = mcp_path.trim();
    if m.is_empty() {
        mcp_dest().display().to_string()
    } else {
        m.to_owned()
    }
}




// ── 客户端清单 ──────────────────────────────────────────────────────

/// 每个客户端的配置文件格式。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// `{"mcpServers": {"projecty": {"command": …, "env": {…}}}}`
    Json,
    /// `{"mcp": {"projecty": {"type": "local", "command": [<路径>], "environment": {…}}}}`（OpenCode）
    OpencodeJson,
    /// `[mcp_servers.projecty]` + `[mcp_servers.projecty.env]`（Codex，TOML）
    CodexToml,
    /// **内置客户端**（Projecty Agent）：没有外部配置文件 —— agentd 自己跑 agent loop，
    /// 「接入」对它只是回一句「本来就是内置的」。判据见 [`is_builtin`]。
    Builtin,
    /// **原生 ACP 客户端、但没有Projecty要写的配置文件**（如 Qoder CLI)：工具靠 `session/new`
    /// 的 `mcpServers` 动态注入（docs/32），本地配置/登录归 agent 自己管。
    /// 「接入」对它恒真、不弹配置写入窗；`headless` 只用于「程序在不在」探测。
    AcpAdapter,
}

/// 一个「能被命令行拉起来干活」的入口。
///
/// ⚠️ **有它才谈得上「自动执行」** —— 事件来了，agentd 得真的能拉起一个进程。GUI 客户端
/// （Claude Desktop / Windsurf / Trae / WorkBuddy 桌面版）没有这个，只能写配置。
///
/// ⚠️ 注意「写配置」和「跑命令」用的**不一定是同一份文件**：同一个产品可能有桌面版和命令行版
/// 两个入口，各读各的（Claude Desktop ↔ Claude Code、WorkBuddy 桌面版 ↔ `codebuddy`）。
/// 所以这里出现两条 Spec 是正常的，`label` 要能把它们分开。
pub struct Headless {
    /// 可执行文件名 —— 在 `PATH` / 常见安装目录 / 客户端 App 包里找它。
    pub program: &'static str,
    /// 参数模板；`{prompt}` 会被换成 agentd 拼好的指令（见 `runner::builtin_prompt`）。
    pub args: &'static [&'static str],
}

/// 一家 CLI 的 **ACP server 启动方式**（docs/32 §5.2）。
///
/// 与 [`Headless`] 的关键差别：ACP 的 prompt **走 `session/prompt`**，不进 argv —— 所以
/// `args` 里没有 `{prompt}` 占位符，起完进程握手后由 `AcpConnection::prompt` 送指令。
///
/// ACP-only 后它是外部 agent 的唯一启动形态；`headless` 仅保留给配置探测/自定义命令。
pub struct AcpLaunch {
    /// 可执行文件名（原生 ACP 的 CLI 本体；adapter 形态会是 `npx` + 包名）。
    pub program: &'static str,
    /// 启动参数，让该 CLI 进入 ACP server 模式。**不含 prompt**。
    pub args: &'static [&'static str],
    /// 出处 / 实测状态 —— 界面「接入前确认」照实显示，不猜（docs/32 §4.2）。
    /// 阶段 1 还没接那个弹窗，先标预留；能力探针（阶段 2）也会用它。
    #[allow(dead_code)]
    pub source: &'static str,
    /// 启动时要注入的**额外环境变量**（普通 ACP 客户端都是空）。
    /// 运行时才能确定的 env（如 codex 的 CODEX_PATH）不走这里 —— 走 `codex_acp::launch()`。
    pub env: &'static [(&'static str, &'static str)],
}

struct Spec {
    id: &'static str,
    label: &'static str,
    /// 配置文件位置。`None` = 这个平台拿不到。
    path: fn() -> Option<PathBuf>,
    kind: Kind,
    /// **这个路径是怎么定下来的**（人话，给界面「接入前确认」那个弹窗看）。
    ///
    /// 用户 2026-10-20 问「怎么确保找到的是切实有效的」—— 这就是答案的一半：
    /// 每条都写清出处（官方文档 / 客户端自己的源码 / 包内自带文档），
    /// 另一半是写入前的三道检查（能解析才写、写前备份、写后回读确认），见 [`plan`] / [`configure`]。
    source: &'static str,
    /// 写入后要做什么才生效。
    reload: &'static str,
    /// 能不能自动执行。`None` = 只能写配置（GUI 客户端，没有命令行入口）。
    headless: Option<Headless>,
    /// 能不能以 ACP server 身份被拉起（docs/32）。`None` = 这家没有 ACP，只能走老路。
    /// 迁移期由 `acp_enabled` 开关决定优先走它还是 `headless`。
    acp: Option<AcpLaunch>,
    /// 历史资料里的「能开交互终端」标记。ACP-only 后只用于状态展示，不参与执行路由。
    interactive: bool,
    /// 桌面形态的 **App 名字候选**（按顺序取第一个真装了的）。`&[]` = 没有桌面形态。
    ///
    /// 用来回答「选了它、但 agentd 跑不了它」时能不能**唤起**它 —— 见 `app_bundle_of`。
    /// ⚠️ 名字要按**优先级**排：本机同时装了 `Trae.app` 和 `Trae CN.app`，先写想要的那个。
    apps: &'static [&'static str],
    /// 「程序找到了」≠「终端起得来」—— 这一家**额外**的可用性判据（纯路径判断，不跑进程）。
    ///
    /// `None` = 找到了就能开终端（绝大多数）。`Some(f)` = 只有 `f(program)` 为真才开 PTY，
    /// 否则 [route](crate::runner::route) 退回管道 + 事件流。
    ///
    /// ## 为什么要有这个字段（2026-10-25 从 `interactive_usable` 里的那句 `if id != …` 收上来）
    /// 只有 WorkBuddy CLI 需要它：`codebuddy` 有**两种分发**，npm 独立版带完整
    /// `dist/`（TUI 起得来），桌面版 App 包里那份 `app.asar.unpacked/cli/bin/codebuddy`
    /// **不带 `dist/codebuddy.js`**（2026-10-14 实测两处都没有），而 launcher 的默认分支
    /// 就是 `require('../dist/codebuddy')` ⇒ 开终端只会往 PTY 里抛一坨
    /// `Cannot find module './dist/codebuddy'` 的 Node 堆栈给用户看。
    /// 2026-10-25 起Projecty**不再主动发现**App 包里那个可执行文件（见 `EXTRA_DIRS`），正常路径
    /// 碰不到；留着是防「用户自己把它指进 PATH」。桌面版的正路是 `app_bundle_of` 唤起 App。
    tui_probe: Option<fn(&std::path::Path) -> bool>,
}

/// ⚠️ **顺序有意义**：界面按「能不能自动执行」分组渲染，组内按这里的先后 ⇒
/// 能自动执行的必须排在前面，别把 GUI 那几条插到中间。
///
/// ## 命令模板的真源（2026-10-13 逐个核过）
///
/// 每条都**必须**带「非交互 + 结构化事件流」开关 —— 界面执行视图左侧要显示 **AI 的实时输出**，
/// 那就得让 CLI 把事件流吐到 stdout 上（解析见 `crate::stream`）。不带开关只会拿到一段
/// 最终文本，中途什么也看不见。
///
/// | 客户端 | 命令 | 开关出处 |
/// |---|---|---|
/// | Claude Code | `claude -p … --output-format stream-json --include-partial-messages --verbose` | `docs.claude.com/en/docs/claude-code/mcp` + 输出格式文档；⚠️ `--verbose` 是 `--print` 下用 stream-json 的**硬要求**（否则报 `--output-format=stream-json requires --verbose`） |
/// | Codex CLI | `codex exec --json …` | 官方「非交互模式」：`--json` ⇒ stdout 变成 JSONL 事件流 |
/// | Cursor CLI | `cursor-agent -p … --output-format stream-json --stream-partial-output` | `cursor.com/docs/cli/reference/output-format`：`stream-json` 是 NDJSON；`--stream-partial-output` 才是**逐字**（不然一条消息一个事件）。⚠️⚠️ headless **只在「已被信任的目录」里跑** —— 没信任过就只打一句 `⚠ Workspace Trust Required` 然后退出码 1（见 SPEC 里的说明）；交互式 = `cursor-agent [prompt...]`（`--help` 原文 `prompt  Initial prompt for the agent`） |
/// | OpenCode | `opencode run --format json --thinking …` | `opencode run --help` 实测：`--format json` = "raw JSON events"，`--thinking` = 输出思考块 |
/// | WorkBuddy CLI | `codebuddy -p … --output-format stream-json --include-partial-messages` | CLI 自带 `--help`（`codebuddy-headless.js` 里那段 option 定义）；⚠️ **不加 `--verbose`** —— 它把 verbose 解释成「把日志级别调到 debug」，会往 stderr 灌一堆噪音。⚠️⚠️ 指 **npm 独立版** `@workbuddy/cli`：桌面版 App 包里自带的那个不在发现范围（2026-10-25，见 `EXTRA_DIRS`） |
/// | Kimi Code | `kimi -p … --output-format stream-json` | `kimi --help` 实测（本机 2.3.1，2026-10-24）：`-p, --prompt <prompt>` = "Run one prompt non-interactively and print the response."，`--output-format` 的 choices 只有 `text` / `stream-json`（**没有** `--include-partial-messages` 这类增量开关）；⚠️ 事件解析形状和别家都不同 —— 它走 OpenAI 聊天补全那套 `role`，见 `crate::stream` 的 Kimi 分支。交互式 = 裸启动 + prompt 当位置参数（默认就是 TUI） |
///
/// ⚠️ **Gemini CLI 曾经在表里，2026-10-24 删掉**（用户拍板「先不考虑」）：本机确实装着
///    `gemini`，但到 Google 网络不通（`fetch failed sending request`）、`--resume` 只吃
///    latest/序号不吃 id ⇒ 「按 id 挂回会话」这条路走不通，留着只是一个选了接不上的选项。
///    事件解析（`crate::stream`）里那些形状**没删** —— 解析器是按形状通吃的，而内置助手
///    自己发的就是 gemini 那个 `{"type":"message","role":"assistant","delta":true}` 形状。
const SPECS: &[Spec] = &[
    // ── Projecty Agent（内置，排第一：核心客户端，且恒亮） ───────────────────
    // ⚠️ 没有外部 CLI / 没有配置文件 ⇒ program 是空串（见 `Headless::program` 的警告）、
    //    `path` 恒 None。detected / configured / interactive 恒真是 `statuses()` 特判的。
    //    运行器见了它不走子进程，调内置 agent loop（`is_builtin` 分支）。
    Spec {
        id: ASSISTANT_ID,
        label: "内置",
        path: assistant_path,
        kind: Kind::Builtin,
        source: "内置客户端，Projecty自己跑 agent loop",
        reload: "内置客户端，模型配置保存后即生效",
        headless: Some(Headless {
            program: "",
            args: &[],
        }),
        acp: None,
        interactive: true,
        apps: &[],
        // 内置助手没有外部 CLI：会话就是 agentd 自己那条，没有「挂回」也没有「认领」。
        tui_probe: None,
    },
    Spec {
        id: "codex",
        label: "Codex CLI",
        path: codex_path,
        kind: Kind::CodexToml,
        source: "Codex CLI 的用户级配置：~/.codex/config.toml",
        reload: "重新打开 Codex 后生效",
        headless: Some(Headless {
            program: "codex",
            args: &["exec", "--json", "{prompt}"],
        }),
        // ACP：codex 本体不讲 ACP（只有 app-server），靠自带的 vendor adapter 翻译。
        // program 是伪标记 —— runner 见它调 `codex_acp::launch()` 拿真实的 [node, adapter.js]
        // + CODEX_PATH env（探测本机 codex，认证复用 ~/.codex/auth.json）。docs/32 §5.2。
        acp: Some(AcpLaunch {
            program: "codex-acp",
            args: &[],
            source: "自带 @agentclientprotocol/codex-acp 2.8.0，靠 adapter 翻译 app-server",
            env: &[],
        }),
        interactive: true,
        apps: &[],
        // `codex resume <id>`（`codex resume --help` 实测 2026-10-23：`resume [SESSION_ID] [PROMPT]`，
        // UUID 优先）⇒ 这里挂回的是**子命令**，不是开关。
        // codex 不按目录分文件夹，而是按日期：`~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl`
        // ⇒ 扫整个根目录，靠首行的 cwd 筛（`cli_sessions::codex_sessions_dir`）。
        tui_probe: None,
    },
    Spec {
        id: "cursor",
        label: "Cursor",
        path: cursor_path,
        kind: Kind::Json,
        source: "Cursor 的用户级 MCP 配置：~/.cursor/mcp.json",
        reload: "在 Cursor 里重新加载窗口后生效",
        headless: Some(Headless {
            program: "cursor-agent",
            args: &[
                "-p",
                "{prompt}",
                "--output-format",
                "stream-json",
                "--stream-partial-output",
            ],
        }),
        // ACP：`cursor-agent acp`（官方 cursor.com/docs/cli/acp，原生）。
        acp: Some(AcpLaunch {
            program: "cursor-agent",
            args: &["acp"],
            source: "Cursor 官方文档 cursor.com/docs/cli/acp：`cursor-agent acp`（多个独立来源一致）",
            env: &[],
        }),
        // ⚠️⚠️ 2026-10-25 补上交互式：**不是**为了好看，是为了「工作区信任」这道坎。
        //    Cursor 在**没被信任**的目录里拒绝执行 —— headless（`-p`）模式下没人可问，
        //    它只往 stderr 打一段 `⚠ Workspace Trust Required …` 然后退出码 1、stdout 一个字
        //    都没有（本机实测）。以前 `interactive: None` ⇒ 手动发起也走管道 ⇒ 用户永远
        //    看不到那句「要不要信任」，只看到「执行失败」（用户原话：「如果终端需要有确认，
        //    它应该给我选择是否信任啊」）。
        //    走 PTY 之后：Cursor 自己在终端里问，答完它把结果落在
        //    `~/.cursor/projects/<路径slug>/.workspace-trusted` ⇒ 之后 headless 也能跑。
        //    出处：`cursor-agent --help`（2026-10-25 实测）——
        //    `Usage: agent [options] [command] [prompt...]` / `prompt  Initial prompt for the agent`，
        //    不带 `-p` 就是交互式 TUI ⇒ 位置参数即首条消息。
        //    ⚠️ `--trust` 明确标注 "headless mode only" ⇒ 它救不了交互式，这里不需要。
        interactive: true,
        apps: &["Cursor"],
        // `cursor-agent --resume <chatId>`（`--help` 原文 "Select a session to resume"）。
        // ⚠️ 2026-10-25 本机实测：id **存在**时真续上（记暗号 → 换一轮再问，答得出）；id
        //    **不存在**时不报错、直接按那个 id 建一条新的 ⇒ 「挂不回去」是静默的，
        //    所以下面那条认领必须准。
        // `~/.cursor/projects/<路径 slug>/agent-transcripts/<chatId>/` —— 目录名就是 chatId，
        // 里面的 `store.db` 是 SQLite、blobs 还加密，读不了 ⇒ 只认目录名 + mtime。
        tui_probe: None,
    },
    Spec {
        id: "opencode",
        label: "OpenCode",
        path: opencode_path,
        kind: Kind::OpencodeJson,
        source: "OpenCode 自己的 globalConfigFile()：$XDG_CONFIG_HOME/opencode 下按 opencode.jsonc → opencode.json → config.json 取第一个存在的（macOS/Linux/Windows 同一套，不认 APPDATA）",
        reload: "重启 OpenCode 后生效",
        headless: Some(Headless {
            program: "opencode",
            args: &["run", "--format", "json", "--thinking", "{prompt}"],
        }),
        // ACP：`opencode acp`（官方 opencode.ai/docs/cli/acp，原生）。
        // ⚠️ 该文档明确：cwd 必须是**绝对路径**（相对路径报 invalid params）；version=1；
        //    loadSession=true、elicitation.form、session.compaction 都支持。
        acp: Some(AcpLaunch {
            program: "opencode",
            args: &["acp"],
            source: "OpenCode 官方文档 opencode.ai/docs/cli/acp：`opencode acp`（stdio NDJSON, protocol v1）",
            env: &[],
        }),
        interactive: true,
        apps: &[],
        // `opencode --session <id>`（`opencode --help` 实测：`-s, --session  session id to continue`）。
        // opencode 有自带的 `session list`（返回 `[{id, directory, created}]`）。
        // ⚠️ 它按**当前工作目录**过滤会话，不认 `--directory` ⇒ 认领时必须把子进程 cwd
        //    设成任务目录（见 `cli_sessions::claim_for_run`，2026-10-22 真机踩过）。
        tui_probe: None,
    },
    Spec {
        id: "kimi-code",
        label: "Kimi Code",
        path: kimi_code_path,
        kind: Kind::Json,
        source: "Kimi Code 的用户级 MCP 配置：$KIMI_CODE_HOME/mcp.json，默认 ~/.kimi-code/mcp.json（二进制里 resolveKimiHome()：env 优先、兜底 ~/.kimi-code）",
        reload: "重启 Kimi Code 后生效",
        headless: Some(Headless {
            program: "kimi",
            args: &["-p", "{prompt}", "--output-format", "stream-json"],
        }),
        // ACP：`kimi acp`（原生；ACP registry id=kimi）。
        // ⚠️ 少数来源写 `kimi --acp`；多数权威来源（registry 表 / PiDeck）写 `kimi acp`，
        //    取后者，阶段 1 实测时以 `kimi --help` 为准（docs/32 §4）。
        acp: Some(AcpLaunch {
            program: "kimi",
            args: &["acp"],
            source: "ACP registry / PiDeck 预设：`kimi acp`（少数来源写 --acp，待实测）",
            env: &[],
        }),
        // 历史标记：kimi 是本地 CLI，早期 PTY 路实测过裸启动 + 键入 prompt 才能进 TUI。
        // ACP-only 后执行不靠它；这里只保留状态展示口径。
        interactive: true,
        apps: &[],
        // 它确实有 `-S, --session [id]`（「With ID: resume that session」，2.3.1 `--help`），
        // 但那是**在 headless 模板里实测过**的；裸 TUI + `-S` 没实测 ⇒ 先不给「接着聊」入口。
        // ⚠️ 会话 id 从终局那行 `{"role":"meta","type":"session.resume_hint","session_id":…}`
        //    抠（`stream::extract_session_id` 认顶层 `session_id`，不用改）。
        // 还没核到它的会话库在哪（见 `cli_sessions::UNCLAIMED`）⇒ PTY 会话认领不到、
        // 点回去会报「挂不回去」。headless 那条路不受影响（id 从事件流里抠）。
        tui_probe: None,
    },
    // ── Qoder CLI CN（阿里，原生 ACP；2026-11-21 用户拍板接入） ─────────────
    // 跟 GLM 不同：Qoder 是**官方 agent 自己实现 ACP**（docs.qoder.cn/cli/acp 明写
    // 「Qoder CLI CN 实现了该协议标准」），不是第三方桥；`qodercn --acp` 原生。
    // 认证走 qodercn login（浏览器登录）或 QODERCN_PERSONAL_ACCESS_TOKEN（PAT），落盘归它自己管，
    // Projecty不碰 —— 用户 2026-11-21 明确「不加第三方依赖、保持Projecty干净」，这家正合。
    // ⚠️ 命令是 `qodercn`（国内版 Qoder CLI CN），**不是桌面 IDE、也不是国际版 `qoder`**：
    //    2026-11-21 实测本机装的是 Qoder CN 桌面 App（无 ACP）+ CLI `~/.qoder-cn/entry/qodercn`
    //    （v1.1.94，`qodercn --acp` 握手全通：protocolVersion 1 / loadSession / mcp http+sse）。
    //    探测目录见 program_path() 里的 `.qoder-cn/entry`（安装脚本只写 shell rc，桌面起读不到）。
    Spec {
        id: "qoder",
        label: "Qoder",
        path: qoder_path,
        kind: Kind::AcpAdapter,
        source: "Qoder CLI CN：`qodercn --acp`（原生 ACP，stdio NDJSON），MCP 由 session/new 动态注入",
        reload: "无需重启，下一轮对话用新版本",
        // Qoder 有 `-p` 非交互模式，但 ACP-only 后 headless 只用于「程序在不在」探测；
        // 真实执行全走 ACP（session/prompt），没有 {prompt} 占位符 ⇒ 测试按 AcpAdapter 跳过。
        headless: Some(Headless {
            program: "qodercn",
            args: &[],
        }),
        acp: Some(AcpLaunch {
            program: "qodercn",
            args: &["--acp"],
            source: "docs.qoder.cn/cli/acp：`qodercn --acp`（原生 ACP），标准输入输出",
            env: &[],
        }),
        interactive: false,
        apps: &[],
        tui_probe: None,
    },
];

/// **欠条**：能起 PTY（有 `interactive`）却还没核到「按 id 挂回会话」命令的客户端。
///
/// 它们的 `resume` 写 `None` ⇒ 界面不给「接着聊」入口（不给点了没用的按钮）。
/// ⚠️ 不是垃圾桶：`resume: None` 又没在这儿登记的，[`clients` 的守卫单测]直接红 ——
/// 以前只有 `claim` 上了锁（`cli_sessions::UNCLAIMED`），`resume` / `session_resume`
/// 是空的没人管，那正是 qwen 这次翻车的同一类（漏一家不报错，只是功能静默没了）。
fn home() -> PathBuf {
    crate::home_dir()
}

fn codex_path() -> Option<PathBuf> {
    Some(home().join(".codex/config.toml"))
}

fn cursor_path() -> Option<PathBuf> {
    Some(home().join(".cursor/mcp.json"))
}

/// Cursor 的**工具级授权**白名单 —— 跟 MCP 配置（`~/.cursor/mcp.json`）是**两个文件**。
///
/// 2026-10-25 反编译 `~/.local/share/cursor-agent` 的 bundle + 本机实测确认：Cursor 的
/// MCP 授权是**两层**的 —— 服务器级（`mcp enable` / `--approve-mcps` 管的是这层）和
/// **工具级**。工具级在 `approvalMode: "allowlist"` 下逐条比对这里的 `permissions.allow`
/// （形如 `Mcp(<server>:<tool>)`），没命中就**每次调用都问**（交互式弹框 / headless 直接拒）。
/// 一个 server 几十个工具 ⇒ 不写这一条，用户就得逐个点「Allow always」。
fn cursor_permissions_path() -> Option<PathBuf> {
    Some(home().join(".cursor/cli-config.json"))
}

/// 往 `permissions.allow` 里并的那一条。
///
/// ⚠️ `*` 是**真的通配**，不是猜的：bundle 里 `matchesMcpPattern` 对冒号后半段做
/// `"*" === toolPattern || matchGlob(...)` ⇒ 恒真；Cursor 自己的团队策略也用
/// `${server}:*` 这个写法。而且它**只放开这一个 server** —— 同一份配置下
/// `Shell(whoami)` 照样被拒（本机实测）。
const MCP_ALLOW_ENTRY: &str = "Mcp(projecty:*)";

/// 某个客户端除了 MCP 配置文件之外，还要改的**授权文件**。
struct PermissionTarget {
    path: PathBuf,
    /// 要并进 `permissions.allow` 的那一条。
    entry: &'static str,
}

/// 哪些客户端有「工具级授权」这道闸、白名单写在哪儿。
///
/// 目前只有 Cursor —— 别家要么没有这道闸，要么放行方式不是配置文件
/// （Claude Code 的 `--allowedTools` 是命令行参数）。新增一家就在这里加一条。
fn permission_target(id: &str) -> Option<PermissionTarget> {
    match id {
        "cursor" => Some(PermissionTarget {
            path: cursor_permissions_path()?,
            entry: MCP_ALLOW_ENTRY,
        }),
        _ => None,
    }
}

/// `permissions.allow` 现在的状态（**只读**，`statuses()` / `plan` 用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AllowState {
    /// 已经放行了。
    Ok,
    /// 没有这一条（文件不在也算）。
    Missing,
    /// `permissions.deny` 里有 projecty 的条目 —— Cursor **先查 deny**，写 allow 也白写。
    Blocked,
    /// 文件不是合法 JSON（**不碰它**，交给用户）。
    Unparsable,
}

/// 读并解析一份 JSON 配置。`Ok(None)` = 文件不在 / 是空的。
///
/// ⚠️ 解析失败一律 `Err`，调用方**不写** —— 那是别人的配置（`cli-config.json` 里还有
///    authInfo、model、各种 cache），宁可不动也不能写坏。
fn read_json_config(path: &Path) -> Result<Option<Value>> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(anyhow!("读 {} 失败：{e}", path.display())),
    };
    if text.trim().is_empty() {
        return Ok(None);
    }
    let v: Value = serde_json::from_str(&text)
        .with_context(|| format!("{} 不是合法的 JSON，没有动它", path.display()))?;
    if !v.is_object() {
        bail!("{} 顶层不是 JSON 对象，没有动它", path.display());
    }
    Ok(Some(v))
}

/// `permissions.<key>` 里的字符串条目（去掉首尾空白）。
fn permission_list(root: &Value, key: &str) -> Vec<String> {
    root.get("permissions")
        .and_then(|p| p.get(key))
        .and_then(|a| a.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(|s| s.trim().to_owned()))
                .collect()
        })
        .unwrap_or_default()
}

/// `deny` 里有没有压着 projecty 的条目（`Mcp(projecty:…)`，或者一刀切的 `Mcp(*…`）。
fn deny_blocks_projecty(root: &Value) -> bool {
    permission_list(root, "deny").iter().any(|e| {
        let l = e.to_ascii_lowercase();
        l.starts_with("mcp(projecty:") || l.starts_with("mcp(*")
    })
}

fn allow_state(path: &Path, entry: &str) -> AllowState {
    match read_json_config(path) {
        Err(_) => AllowState::Unparsable,
        Ok(None) => AllowState::Missing,
        Ok(Some(root)) => {
            if deny_blocks_projecty(&root) {
                AllowState::Blocked
            } else if permission_list(&root, "allow").iter().any(|e| e == entry) {
                AllowState::Ok
            } else {
                AllowState::Missing
            }
        }
    }
}

/// [`ensure_allow`] 干了什么。
#[derive(Debug, PartialEq, Eq)]
enum AllowOutcome {
    Added,
    /// 本来就有 —— **不重写文件**（免得每次接入都改 mtime、多一份 .bak）。
    Already,
    Blocked,
    Unparsable,
}

/// 把 `entry` 并进 `permissions.allow`。**只动这一个键**，authInfo / model / 各种 cache
/// 原样带回去。
///
/// ⚠️ 键顺序也是原样保留的：`rig-core` 打开了 `serde_json/preserve_order`，feature 统一
///    到整个构建 ⇒ `Value` 底层是 `IndexMap`。哪天它不开了，这里就会开始把用户的键
///    按字母重排（`cli-config.json` 里几十个键，diff 会很难看，但功能不受影响）。
fn ensure_allow(path: &Path, entry: &str) -> Result<AllowOutcome> {
    let mut root = match read_json_config(path) {
        Ok(Some(v)) => v,
        Ok(None) => json!({}),
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "授权文件读不了，没动它");
            return Ok(AllowOutcome::Unparsable);
        }
    };
    if deny_blocks_projecty(&root) {
        return Ok(AllowOutcome::Blocked);
    }
    if permission_list(&root, "allow").iter().any(|e| e == entry) {
        return Ok(AllowOutcome::Already);
    }

    let obj = root
        .as_object_mut()
        .context("授权文件顶层不是 JSON 对象，没有动它")?;
    let perms = obj
        .entry("permissions")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .context("permissions 不是 JSON 对象，没有动它")?;
    let allow = perms
        .entry("allow")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .context("permissions.allow 不是数组，没有动它")?;
    allow.push(Value::String(entry.to_owned()));

    let mut out = serde_json::to_string_pretty(&root)?;
    out.push('\n');
    backup_then_write(path, out.as_bytes())?;
    Ok(AllowOutcome::Added)
}

/// **Kimi Code** 的用户级 MCP 配置 —— 顶层 `mcpServers`。
///
/// 路径出处 = 本机 `kimi` 2.3.1 二进制里的 `resolveKimiHome()`：**`$KIMI_CODE_HOME` 优先**，
/// 兜底 `~/.kimi-code`；用户级 MCP 文件就是 `<home>/mcp.json`（`user: join(resolveKimiHome(…),
/// "mcp.json")`，另有项目级 `<cwd>/.kimi-code/mcp.json` —— agentd 不碰）。
/// ⚠️ env 没设时才是 `~/.kimi-code/mcp.json`；设了就**以 env 为准**（和别家「写死家目录」
/// 不同，这里读一眼环境变量才准）。
fn kimi_code_path() -> Option<PathBuf> {
    Some(kimi_code_path_in(
        std::env::var_os("KIMI_CODE_HOME").map(PathBuf::from),
        home(),
    ))
}

/// 上面那条的**纯逻辑版本** —— 两个分支在任何主机上都能单测（照 `mcp_dest_for` 的做法），
/// 免得为了测它去动进程环境变量（测试并行跑，改 env 是 races）。
fn kimi_code_path_in(env: Option<PathBuf>, home: PathBuf) -> PathBuf {
    let root = env
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| home.join(".kimi-code"));
    root.join("mcp.json")
}

/// Qoder 没有Projecty要写的配置文件（工具靠 session/new 动态注入，登录态/凭据归 agent 自己管），
/// 但界面要显示它的「配置位置」⇒ 返回 Qoder CLI CN 自身的数据目录供展示。Projecty不读写它。
fn qoder_path() -> Option<PathBuf> {
    // 国内版 CLI CN 的配置目录是 ~/.qoder-cn（国际版才是 ~/.qoder）。
    Some(home().join(".qoder-cn"))
}

/// Kimi Code 的运行时配置（跟 `mcp.json` 同一个目录）。
///
/// ⚠️ 这份文件决定「能不能跑」：`kimi -p` 在没有 model 时**直接失败**
/// （`failed to run prompt: No model configured. …`，本机 2.3.1 实测 exit 1）。
fn kimi_config_path() -> Option<PathBuf> {
    kimi_code_path()?.parent().map(|d| d.join("config.toml"))
}

/// `config.toml` 里**一个实质内容都没有**（只有注释 / 空行）⇒ 还没登录。
///
/// 判据出处：那个文件自己的头注释就写着 `Login will populate managed Kimi provider and
/// model entries.`，报错也写着 `or set default_model in config.toml` ⇒「只有注释 = 没登录」
/// 是准的（本机现在就是这样：181 字节全是 `#`）。
///
/// ⚠️ 别改成去跑 `kimi provider list` 来判断：190MB 的二进制，本机实测 **0.57s/次**，
///    而 `statuses()` 是客户端列表每次刷新都调 —— 挂一个 0.57s 的子进程进去等于卡界面。
fn kimi_needs_login_in(config: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(config) else {
        return true; // 文件都没有 ⇒ 肯定没配过
    };
    !text
        .lines()
        .map(str::trim)
        .any(|l| !l.is_empty() && !l.starts_with('#'))
}

/// 内置客户端（Projecty Agent）没有外部配置文件 ⇒ 恒为 `None`。
fn assistant_path() -> Option<PathBuf> {
    None
}

/// OpenCode 的**全局**配置。
///
/// 路径真源 = npm 包 **`xdg-basedir`**（`@opencode-ai/core/src/global.ts` 里
/// `path.join(xdgConfig!, "opencode")`）。⚠️ 那个包**没有任何平台分支**：
/// `XDG_CONFIG_HOME` 优先，否则 `<home>/.config` —— **macOS / Linux / Windows 完全一样**，
/// 所以 Windows 上是 `%USERPROFILE%\.config\opencode\`，**不是** `%APPDATA%`。
///
/// 文件名真源 = `globalConfigFile()`（`packages/opencode/src/config/config.ts`）：候选顺序
/// **`opencode.jsonc` → `opencode.json` → `config.json`**，取第一个存在的；三个都没有就新建
/// **第一个**（`.jsonc`）。⚠️ **`.jsonc` 是优先的那个**（OpenCode 自己也往它写），
/// 别照着文档里那句「opencode.json」想当然。
///
/// ⚠️ 本模块只认**严格 JSON**（不引 JSONC 依赖）。挑中的那份如果带注释，`write_json` 会按
/// 「解析不了就不动」直接拒绝 —— 宁可让他手动粘，也不静默把注释吃掉。
fn opencode_path() -> Option<PathBuf> {
    Some(opencode_file_in(&xdg_config_home().join("opencode")))
}

/// `globalConfigFile()` 的候选顺序（照抄，别改）。
const OPENCODE_FILES: [&str; 3] = ["opencode.jsonc", "opencode.json", "config.json"];

/// 在 `dir` 下按官方候选顺序挑第一个存在的；都没有就返回**第一个候选**的路径（= 新建它）。
fn opencode_file_in(dir: &Path) -> PathBuf {
    OPENCODE_FILES
        .iter()
        .map(|name| dir.join(name))
        .find(|p| p.exists())
        .unwrap_or_else(|| dir.join(OPENCODE_FILES[0]))
}

/// OpenCode 的配置目录基准 —— 照抄 `xdg-basedir`：`XDG_CONFIG_HOME` 优先，否则 `<home>/.config`。
/// ⚠️ 相对路径的 `XDG_CONFIG_HOME` 按 XDG 规范**忽略**（`xdg-basedir` 自己不检查，但相对路径
/// 会让下面「不是绝对路径就不写」的兜底直接拒绝，不如这里就忽略干净）。
fn xdg_config_home() -> PathBuf {
    if let Some(v) = std::env::var_os("XDG_CONFIG_HOME") {
        let p = PathBuf::from(v);
        if !p.as_os_str().is_empty() && p.is_absolute() {
            return p;
        }
    }
    home().join(".config")
}

// ── 自动执行：用什么命令跑 ──────────────────────────────────────────

/// 这个客户端能不能自动执行；能的话给出它的命令模板。
///
/// `None` = 只能写配置（GUI 客户端）⇒ 调用方要给用户一句人话，别静默不干活。
pub fn headless_of(id: &str) -> Option<&'static Headless> {
    spec(id)?.headless.as_ref()
}

/// 这家能不能以 ACP server 身份被拉起（`None` = 表里没这家或没 ACP）。
/// 迁移期由 `acp_enabled` 开关决定优先走 ACP 还是 [`headless_of`]（docs/32）。
pub fn acp_of(id: &str) -> Option<&'static AcpLaunch> {
    spec(id)?.acp.as_ref()
}

fn spec(id: &str) -> Option<&'static Spec> {
    SPECS.iter().find(|s| s.id == id)
}

/// 内置客户端（Projecty Agent）的 id —— **唯一**的内置客户端。
pub const ASSISTANT_ID: &str = "assistant";

/// 没填 / 空白 = **内置助手** —— 这条兜底全仓一处。
///
/// 界面发起、挂回终端、无人值守、定时任务、群派活以前各写一遍
/// `map(str::trim).filter(非空).unwrap_or(ASSISTANT_ID)`；`String`/`&str` 两种返回形态混着用，
/// 有的一份漏了 `trim`。取值**优先级**（会话的 > 请求的）由调用方自己 `.or_else` 串，这里只管兜底。
pub fn client_of(asked: Option<&str>) -> &'_ str {
    crate::config::filled(asked).unwrap_or(ASSISTANT_ID)
}

/// 内置客户端 = agentd 自己跑 agent loop：**不拉子进程、不写外部配置**。
///
/// 调用方（`runner` / `ui`）靠它把这些路径整个换掉。判据统一走这里，
/// 别在各处写 `== "assistant"` —— 那是字符串判据，加第二个内置客户端时必漏。
pub fn is_builtin(id: &str) -> bool {
    spec(id).is_some_and(|s| s.kind == Kind::Builtin)
}

/// 界面上显示的名字；未知 id 原样回（调用方都在拼人话，别 panic）。
pub fn label_of<'a>(id: &'a str) -> &'a str {
    spec(id).map(|s| s.label).unwrap_or(id)
}

/// 这个客户端在本机的**桌面 App 路径**。`None` = 没有桌面形态 / 没装 / 本平台不支持唤起。
///
/// ⚠️⚠️ **只在 macOS 上实现**。`open <bundle>` 是这里唯一**实测过**的唤起方式；
/// Windows（`start` 靠 App Paths 注册）和 Linux（`gio launch` 要 `.desktop` 文件）都能做，
/// 但没在真机上验过 ⇒ 返回 `None`，让界面直说「这个平台还不能唤起」。
/// 这与仓库里「别凭印象报命令名」是同一条规矩：宁可说做不到，也不要点了没反应。
pub fn app_bundle_of(id: &str) -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let cands = spec(id)?.apps;
    if cands.is_empty() {
        return None;
    }
    find_app_in(
        &[PathBuf::from("/Applications"), home().join("Applications")],
        cands,
    )
}

/// 在 `dirs` 里按候选名找 `<名字>.app`：**先按候选名的优先级**，同名再看目录顺序。
///
/// ⚠️ 纯函数（目录由调用方给）⇒ 单测拿临时目录就能测，不碰真机器、也不依赖本机装了什么。
fn find_app_in(dirs: &[PathBuf], candidates: &[&str]) -> Option<PathBuf> {
    for name in candidates {
        for d in dirs {
            let p = d.join(format!("{name}.app"));
            if p.is_dir() {
                return Some(p);
            }
        }
    }
    None
}

/// 唤起这个客户端的桌面 App（macOS `open <bundle>`）。成功返回被唤起的 bundle 路径。
///
/// 这是**桌面版客户端唯一的路**：Projecty不给它们跑子进程（它们要么没有命令行入口，要么像
/// WorkBuddy 桌面版自带 CLI 那样离了桌面版认证不了）⇒ 只负责写 MCP 配置 + 把它打开，
/// 人在客户端里人工用。见 `app_bundle_of` 的平台说明。
pub fn open_app(id: &str) -> anyhow::Result<PathBuf> {
    let bundle = app_bundle_of(id).ok_or_else(|| {
        let label = spec(id).map(|s| s.label).unwrap_or(id);
        anyhow::anyhow!("「{label}」没有可唤起的桌面版（没装 / 这个平台还不支持）")
    })?;
    let ok = crate::spawn::cmd("open")
        .arg(&bundle)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        anyhow::bail!("唤起失败：open {}", bundle.display());
    }
    Ok(bundle)
}

/// 「这个客户端为什么跑不了」—— **唯一出口**，`run_manual` 必须用它。
/// 返回 `None` = 能跑。
///
/// 客户端跟着会话走：调用方传进来的**必已解析出最终 id**（会话存的 → 请求带的 →
/// 内置助手兜底），所以这里只剩一种跑不了的情况 —— 选的客户端**没有命令行入口**。
pub fn cannot_run_reason(client: &str) -> Option<String> {
    let id = client.trim();
    if headless_of(id).is_some() {
        return None;
    }
    let label = spec(id).map(|s| s.label).unwrap_or(id);
    Some(format!(
        "选的「{label}」没有命令行入口，换一个能自动执行的客户端。"
    ))
}

/// 把一条已结束的执行**挂回 CLI 自己的会话**接着聊 —— 各家的 resume 命令拼法。
///
/// 「本机 CLI 会话 = 终端，回显 = 重新打开那个终端会话」（2026-10-22 用户拍板）：
/// 回显一条本机 CLI 的执行，不是把它的 stdout 解析成我们的气泡，而是用它自己的
/// 这条客户端会跑的命令行，**原样**给用户看（`{prompt}` 保留）。
///
/// 看到什么、跑的就是什么，不藏变量。⚠️ **别把 `{prompt}` 换成 `…` 之类**：
/// 它就是执行时真被替换的那个占位符，显示成别的就成了「看上去能改、改了跑不了」。
pub fn command_line(h: &Headless) -> String {
    format!("{} {}", h.program, h.args.join(" "))
}

/// 客户端自带 CLI 的固定位置 —— 这些**不在 `PATH` 上**。
///
/// ⚠️⚠️ 2026-10-25 决定：**桌面版 App 包里自带的 CLI 不当安装位置**（WorkBuddy 桌面版那条
///     已删）。理由：它离开桌面版跑不起来 —— 凭证加密存储、密钥在桌面版配套的 CBC 进程
///     手里（`AuthDoInitProbe` 实测 `hasAccessToken=false` ⇒ 起进程就报
///     `Authentication required`），而且 App 包只发 headless bundle、连交互式 TUI 都没有。
///     桌面版的正路是 `app_bundle_of` **唤起**（写 MCP 配置 + 人自己用）。
///
///     ChatGPT.app 里那条**保留**：`codex-cli` 凭证独立（`~/.codex/auth.json`，浏览器
///     OAuth，不依赖桌面版进程），2026-10-23 真机 `codex exec --json` 跑通过。
const EXTRA_DIRS: &[&str] = &[
    "/opt/homebrew/bin",
    "/usr/local/bin",
    "/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin",
];

/// 找可执行文件：先 `PATH`，再常见安装目录，最后客户端 App 包里自带的 CLI。
///
/// ⚠️ **不能只信 `PATH`**：agentd 可能被 launchd 拉起来（PATH 极窄），而且带 CLI 的客户端
/// 很多压根不往 `PATH` 里装。
pub fn program_path(program: &str) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    dirs.extend(EXTRA_DIRS.iter().map(PathBuf::from));
    for extra in [
        ".local/bin",
        ".bun/bin",
        ".npm-global/bin",
        ".kimi-code/bin",
        // Qoder CLI CN 安装脚本把入口 `qodercn` 放在这里、只写进 shell rc（~/.zshrc 等）。
        // agentd 从桌面窗口 / launchd 起时 PATH 极窄、读不到 ⇒ 必须显式探测这一处。
        ".qoder-cn/entry",
    ] {
        dirs.push(home().join(extra));
    }
    // nvm 装的 CLI：见 `nvm_bin_dirs`（桌面窗口 / launchd 起进程时 PATH 里一个都没有）
    dirs.extend(nvm_bin_dirs());
    program_path_in(&dirs, program)
}

/// 在候选目录里找可执行文件（按顺序取第一个命中的）。
fn program_path_in(dirs: &[PathBuf], program: &str) -> Option<PathBuf> {
    for d in dirs {
        let cand = d.join(program);
        if is_runnable(&cand) {
            return Some(cand);
        }
        if cfg!(windows) {
            let exe = d.join(format!("{program}.exe"));
            if is_runnable(&exe) {
                return Some(exe);
            }
        }
    }
    None
}

/// 「这个文件**真的能跑**吗」：是普通文件（软链跟到底），unix 上还必须有执行位。
///
/// ⚠️ 2026-10-20 用户问「怎么确保找到的是切实有效的」—— 只判 `is_file()` 不够：
///    解压出来忘了 `chmod +x`、npm 装坏、中途被杀留下的半截文件，都会留下一个**跑不起来的
///    同名文件**。界面照着它报「已装」、运行器一拉就是 `Permission denied`，用户看到的是
///    「明明装了却启动失败」。多判一个执行位，这类假阳性就没了。
fn is_runnable(p: &Path) -> bool {
    if !p.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p)
            .map(|m| m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        // Windows 没有执行位：`.exe` / `.cmd` / `.bat` 靠扩展名，`is_file()` 就是全部判据。
        true
    }
}

/// nvm 装出来的 CLI 在 `~/.nvm/versions/node/<版本>/bin` —— **必须专门列一遍**。
///
/// ⚠️⚠️ nvm 是 **shell 函数**（靠 `.zshrc` / `.bashrc` 里的钩子往 `PATH` 塞目录）：
///     从终端起 agentd 时 `PATH` 带着它；从**桌面窗口 / launchd** 起时 PATH 极窄、
///     一个 nvm 目录都不在 ⇒ 「明明装了却报未检测到」。
///     本机实测：npm 装的 CLI 就在
///     `~/.nvm/versions/node/v22.23.2/bin/` 下（npm 全局包装的软链）。
fn nvm_bin_dirs() -> Vec<PathBuf> {
    nvm_bin_dirs_in(&home().join(".nvm/versions/node"))
}

/// 按 **node 版本新的优先** 排（`v22.23.2` > `v20.11.1` > `v18.0.0`）——
/// 同一条命令可能在好几个 node 版本下都装过，取新不取旧，且顺序必须确定
/// （同一台机器两次 `statuses()` 不能给出不同的 `program_path`）。
fn nvm_bin_dirs_in(root: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path().join("bin"))
        .filter(|d| d.is_dir())
        .collect();
    dirs.sort_by(|a, b| nvm_version_key(b).cmp(&nvm_version_key(a)));
    dirs
}

/// `…/versions/node/v22.23.2` ⇒ `(22, 23, 2)`；解析不了的（乱七八糟的目录名）按 0。
fn nvm_version_key(dir: &Path) -> (u32, u32, u32) {
    let name = dir
        .parent()
        .and_then(|p| p.file_name())
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let nums: Vec<u32> = name
        .trim_start_matches('v')
        .split('.')
        .map(|x| x.parse::<u32>().unwrap_or(0))
        .collect();
    (
        nums.first().copied().unwrap_or(0),
        nums.get(1).copied().unwrap_or(0),
        nums.get(2).copied().unwrap_or(0),
    )
}

// ── 交互式入口可用性 ──────────────────────────────────────────────────────

/// 交互式入口**真的能开终端**吗？「程序找到了」不等于「终端起得来」。
///
/// 判据在 `SPECS` 每行的 `tui_probe` 字段；现在保留这家泛化机制（填了才额外判，没填默认能用），
/// 但当前 5 家 ACP 客户端都没填 ⇒ 恒真。
pub fn interactive_usable(id: &str, program: &std::path::Path) -> bool {
    spec(id)
        .and_then(|s| s.tui_probe)
        .map_or(true, |probe| probe(program))
}

// ── 已知失败：把 CLI 的原文翻成一句人话 ────────────────────────────────

/// 这次执行的 stderr 是不是在说「这个工作区还没被信任」⇒ 给一句能照着做的中文。
///
/// Cursor CLI 在**没被信任**的目录里不干活：headless 模式没人可问，它只往 stderr 打
/// ```
/// ⚠ Workspace Trust Required
///   Cursor Agent can execute code and access files in this directory.
///   Do you trust the contents of this directory?
///   To proceed, you can either:
///     • Run 'agent' interactively to decide
///     • Pass --trust, --yolo, or -f if you trust this directory
/// ```
/// 然后退出码 1、stdout **一个字都没有**（2026-10-25 本机实测）。
///
/// ⚠️ 不替用户加 `--trust`：那等于 agentd 自己替人签了「我信任这个目录、它可以随便改」。
///    信任是**人**的决定 —— 界面上让他去终端里答一次，答完 Cursor 自己把它记在
///    `~/.cursor/projects/<路径slug>/.workspace-trusted`，之后 headless 就能直接跑。
///
/// 判据用**原文里的那一句**（`Workspace Trust Required`），不看客户端 id：
/// 这段文字就是 Cursor 自己打的，谁打出来的都能认。
pub fn workspace_trust_hint(stderr: &str) -> Option<&'static str> {
    let lower = stderr.to_ascii_lowercase();
    if !lower.contains("workspace trust required") {
        return None;
    }
    Some(
        "这个目录还没被 Cursor 信任，在终端里跑一次 cursor-agent 并确认「信任此目录」",
    )
}

/// 这次 stderr 是不是在说「Kimi 还没登录（没有 model 可用）」⇒ 一句能照着做的中文。
///
/// 本机 2.3.1 实测（2026-10-25）：`kimi -p hi --output-format stream-json` ⇒
/// stdout 只有一行 `{"role":"meta","type":"system.version"}`、**退出码 1**，stderr 是
/// ```
/// error: failed to run prompt: No model configured. Run `kimi` and use /login to sign in,
/// then retry; or set default_model in config.toml.
/// ```
/// 而 `runner.rs` 把 stderr **逐行原样**灌进「AI 输出」，界面又会把第一行 err 当弹窗正文
/// ⇒ 用户看到的就是这句英文（2026-10-25 用户截图报的）。
///
/// ⚠️ 登录只能人自己做：`kimi provider` 那组子命令只有 `add/remove/list/catalog`，
///    **没有 login**（`kimi provider --help` 实测）⇒ 只能进 TUI 里 `/login`。
///    和 Cursor 的「工作区信任」同一条原则：不替用户签，只告诉他去哪签。
///
/// ⚠️ 必须给**解析出来的全路径**：`kimi` 常常不在 `PATH` 里（本机就是 `which kimi`
///    找不到，agentd 靠 `~/.kimi-code/bin` 才把它翻出来）—— 提示里写裸 `kimi`，
///    用户照着敲只会得到 `command not found`。
pub fn kimi_login_hint(stderr: &str) -> Option<String> {
    if !stderr.to_ascii_lowercase().contains("no model configured") {
        return None;
    }
    let cmd = program_path("kimi")
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "kimi".to_owned());
    Some(format!(
        "Kimi 还没登录，在终端里跑一次 {cmd} 并用 /login 登录"
    ))
}

/// 这次 stderr 是不是在说「Cursor 的 Agent 用量用完了」⇒ 一句能照着做的中文。
///
/// 原文长这样（2026-10-28 用户无人值守连挂 11 轮，界面上只有「退出码 1」）：
/// ```
/// ActionRequiredError: You've hit your usage limit. ...
/// ```
/// ⚠️ 判据只认那一句 `hit your usage limit`，不看客户端 id —— 但这句话目前只有 Cursor 会打，
///    所以文案里点名 Cursor 是安全的。
///
/// ⚠️ 用量是**套餐**的事，agentd 没有任何办法自己恢复（不能重试、不能降级、不能换模型）。
///    所以提示必须给出**两条人能做**的路：去官网看套餐，或者换一个客户端。
pub fn usage_limit_hint(text: &str) -> Option<&'static str> {
    if !text.to_ascii_lowercase().contains("hit your usage limit") {
        return None;
    }
    Some("Cursor 的 Agent 用量用完了，换成别的客户端或去 cursor.com 看套餐")
}

/// 已知失败模式的**统一入口**：各家 CLI 的原文 ⇒ 一句中文。
///
/// 新增一家就在这儿接一条 —— `runner.rs` 只认这个函数，别在运行器里散着 match 客户端 id
/// （运行器不该知道「Kimi 的登录长什么样」）。
pub fn known_failure_hint(text: &str) -> Option<String> {
    workspace_trust_hint(text)
        .map(str::to_owned)
        .or_else(|| kimi_login_hint(text))
        .or_else(|| usage_limit_hint(text).map(str::to_owned))
}

// ── 查询 ────────────────────────────────────────────────────────────

#[derive(Serialize)]
pub struct ClientStatus {
    pub id: String,
    pub label: String,
    /// 这个平台上的配置文件路径。
    pub path: String,
    /// 这个路径**是怎么定下来的**（出处 / 候选顺序）—— 界面「接入 MCP」确认弹窗里给用户看。
    pub source: String,
    /// 客户端装过（配置文件的上级目录在 —— 客户端跑过至少一次就会有）。
    pub detected: bool,
    /// 配置文件本身已经存在。
    pub exists: bool,
    /// 里面已经有 `projecty` 这一条了。
    pub configured: bool,
    /// 除了 MCP 配置之外还要改的**工具级授权**文件（Cursor 的 `~/.cursor/cli-config.json`）。
    /// `None` = 这家没有这道闸。
    pub permissions_path: Option<String>,
    /// 授权文件里已经放行 `Mcp(projecty:*)` 了。没有授权文件这回事的客户端恒 true。
    pub permissions_ok: bool,
    /// 现在跑必然失败的已知原因（`label` 当 badge、`hint` 当 tooltip）。
    /// `None` = 没有已知的拦路虎。
    pub setup: Option<ClientSetup>,
    pub reload: String,
    /// 能不能自动执行（有没有命令行入口）。
    pub headless: bool,
    /// 自动执行会跑的命令行（`{prompt}` 原样保留，可直接填进「自定义命令」框）。
    /// `None` = 不能自动执行。
    pub command: Option<String>,
    /// 找到的可执行文件绝对路径；`None` = 没找到（没装 / 不在 PATH 和常见目录里）。
    pub program_path: Option<String>,
    /// 桌面 App 的路径；`None` = 没有桌面形态 / 没装 / 本平台不支持唤起。
    /// 界面靠它决定「发起任务」是拉起命令还是唤起 App。
    pub app_path: Option<String>,
    /// 能开**可交互终端**吗（点「发起任务」时有人在 ⇒ 左栏换成真终端、能接着聊）。
    /// `false` = 只能一次性执行（headless 管道，跑完就完）。
    ///
    /// ⚠️ 与 `headless` 是两回事：WorkBuddy CLI 两者都真（能跑、但不能开终端）。
    pub interactive: bool,
}

/// 「这个客户端装过吗」的目录判据 —— 配置文件的**上级目录**在不在（客户端跑过至少一次就会有）。
///
/// ⚠️⚠️ 上级目录**不能是家目录本身**：Claude Code 的配置就是 `~/.claude.json`，它的上级
///     `~` 永远在 ⇒ 没装 Claude Code 的机器也会被报成「检测到了」，于是它一直出现在
///     下拉的「只能写配置」里（2026-10-14 实测：换到临时 HOME 也照样冒出来）。
///     那种情况下唯一可靠的信号是**文件本身在**（`exists` 那一支）。
fn config_dir_is_there(p: &Path) -> bool {
    p.parent()
        .is_some_and(|d| d.is_dir() && d != crate::home_dir().as_path())
}

/// 一个客户端「装好了、但现在跑必然失败」的已知原因。
///
/// 与 `permissions_ok` 的区别：那个是「要改配置才能全速跑」，这个是「**压根跑不起来**」。
#[derive(Serialize)]
pub struct ClientSetup {
    /// 一个词，界面当 badge 用（跟 `未接入` / `待放行` 一个长度）。
    pub label: &'static str,
    /// 怎么解决（完整一句，界面当 tooltip）。
    pub hint: String,
}

/// 这个客户端现在有没有拦路虎。
///
/// 目前只有 Kimi Code：`config.toml` 里一个 model 都没配 ⇒ 每次 `-p` 都直接
/// `No model configured`（本机实测 exit 1），而登录只有 TUI 里 `/login` 一条路。
fn setup_of(id: &str) -> Option<ClientSetup> {
    setup_of_in(id, kimi_config_path().as_deref())
}

/// [`setup_of`] 的纯逻辑版本（路径喂进来，单测才不用动真实家目录）。
fn setup_of_in(id: &str, kimi_config: Option<&Path>) -> Option<ClientSetup> {
    match id {
        "kimi-code" if kimi_config.is_none_or(kimi_needs_login_in) => Some(ClientSetup {
            label: "未登录",
            // ⚠️ 别再说「去本机终端」：2026-10-25 起 kimi 有了交互式模板，人开口的对话
            //    直接开内嵌终端，登录就在那个终端里做（`/login`）。
            hint: "Kimi 还没登录，在它的终端里敲 /login".to_owned(),
        }),
        _ => None,
    }
}

pub fn statuses() -> Vec<ClientStatus> {
    SPECS
        .iter()
        .map(|s| {
            // 内置客户端：没有外部 CLI / 外部配置 ⇒ 能力恒真；「跑它的进程」就是 agentd 自己
            // （`program_path` 报本进程的可执行文件，让「能自动执行」的能力判据照样说得通）。
            let builtin = s.kind == Kind::Builtin;
            let path = (s.path)();
            // 能不能自动执行，得看可执行文件在不在（配置目录在、但命令没装 = 跑不起来）。
            let resolved = if builtin {
                std::env::current_exe().ok()
            } else if s.id == "codex" {
                // codex 装法五花八门（ChatGPT.app / ~/.codex/plugins/** / npm），
                // 统一走通配探测，别只靠 program_path（它只覆盖 PATH + ChatGPT.app 一条）。
                crate::codex_acp::codex_executable()
                    .or_else(|| s.headless.as_ref().and_then(|h| program_path(h.program)))
            } else {
                s.headless.as_ref().and_then(|h| program_path(h.program))
            };
            // 交互式终端：程序在，还得「交互入口真的能用」（WorkBuddy 的 TUI bundle 坑）。
            let interactive = builtin
                || (s.interactive
                    && resolved
                        .as_ref()
                        .is_some_and(|p| interactive_usable(s.id, p)));
            let app = app_bundle_of(s.id);
            let (detected, exists, configured) = if builtin {
                // 没有外部配置 ⇒「装没装 / 配没配」不适用，恒亮（用户拍的「内置」）。
                (true, false, true)
            } else {
                match path.as_deref() {
                    Some(p) => {
                        let exists = p.exists();
                        // ⚠️ 桌面 App 在（`app.is_some()`）也算「装过」：有的产品只有桌面版，
                        //    既没写配置文件、也没装 CLI ⇒ 那两路信号都不亮，但用户**真的装了**。
                        let detected =
                            exists || config_dir_is_there(p) || resolved.is_some() || app.is_some();
                        // 接入状态跟"配置文件里有没有 projecty 条目"彻底脱钩（docs/39）：
                        // 身份由每轮动态注入，本地配置不再是身份来源。程序探测到 ⇒ 可接入；
                        // 唯一的额外闸门是下面的权限白名单（permissions_ok）。
                        let configured = detected;
                        (detected, exists, configured)
                    }
                    None => (resolved.is_some(), false, false),
                }
            };
            // 工具级授权（目前只有 Cursor）：没放行 ⇒ 界面点这个客户端时还得补一步，
            // 否则「接入了」但每调一个 MCP 工具都被问一次。
            let (permissions_path, permissions_ok) = match permission_target(s.id) {
                Some(t) => (
                    Some(t.path.display().to_string()),
                    allow_state(&t.path, t.entry) == AllowState::Ok,
                ),
                None => (None, true),
            };
            ClientStatus {
                id: s.id.to_owned(),
                label: s.label.to_owned(),
                path: path
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "—".to_owned()),
                source: s.source.to_owned(),
                detected,
                exists,
                configured,
                reload: s.reload.to_owned(),
                headless: s.headless.is_some(),
                // 内置客户端没有命令行 ⇒ 别拿空 program 拼一条假命令给用户看。
                command: if builtin {
                    None
                } else {
                    s.headless.as_ref().map(command_line)
                },
                program_path: resolved.as_ref().map(|p| p.display().to_string()),
                app_path: app.as_ref().map(|p| p.display().to_string()),
                interactive,
                permissions_path,
                permissions_ok,
                setup: setup_of(s.id),
            }
        })
        .collect()
}

/// OpenCode 会把 `config.json` / `opencode.json` / `opencode.jsonc` **三个都合并**加载
/// （`loadGlobal`，后者覆盖前者）⇒「配没配」得三个都看一眼，只看挑中的那份会漏报。
// ── 写入 ────────────────────────────────────────────────────────────

/// 「接入」一个本地 agent：现在**只做工具级授权**，绝不写 API Key。
///
/// ## 为什么不写 MCP 配置了（2026-11-25 架构改动，docs/39）
///
/// Projecty Agent是多连接、多线程的：同一时刻可能有好几条 codex / cursor 在跑，
/// 各自属于不同连接、持不同 API Key。而配置文件是**全局一份** —— 写进去的 key
/// 只可能属于某个时刻的某个连接，其他线程读到就是串号（codex 曾因此全部 401）。
///
/// 所以身份只有一个来源：每轮 `session/new.mcpServers` 由当前 run 的 connection
/// 动态注入（见 `runner::projecty_mcp_servers`）。这里不再往任何客户端配置文件
/// 写 `PROJECTY_API_URL` / `PROJECTY_API_KEY`，也不写 MCP server 条目。
///
/// 唯一仍需落盘的是 Cursor 的**工具白名单**（`permissions.allow`）—— 那是"允许
/// 调哪些工具"，不是身份，跟连接无关，可以安全地全局配置一次。
pub fn configure(id: &str, api_url: &str, api_key: &str, mcp_path: &str) -> Result<String> {
    let _ = (api_url, api_key, mcp_path); // 签名保留（端点不变），但身份一个字节都不写。
    let spec = SPECS
        .iter()
        .find(|s| s.id == id)
        .ok_or_else(|| anyhow!("未知的客户端：{id}"))?;

    if spec.kind == Kind::Builtin {
        return Ok(format!(
            "{}是Projecty内置的，不用写客户端配置。",
            spec.label
        ));
    }
    if spec.kind == Kind::AcpAdapter {
        return Ok(format!(
            "{} 原生支持 ACP、工具由Projecty按当前连接动态注入，不用写配置文件。认证归 agent 自己（如 `qodercn login`）。",
            spec.label
        ));
    }

    let mut notes: Vec<String> = Vec::new();
    if let Some(t) = permission_target(spec.id) {
        match ensure_allow(&t.path, t.entry)? {
            AllowOutcome::Added => notes.push(format!(
                "已在 {} 里放行 {}（只放开这一个 MCP server，shell / 写文件不动）。",
                t.path.display(),
                t.entry
            )),
            AllowOutcome::Already => {}
            AllowOutcome::Blocked => notes.push(format!(
                "⚠️ {} 的 permissions.deny 里有 projecty 条目，删掉后才能放行。",
                t.path.display()
            )),
            AllowOutcome::Unparsable => notes.push(format!(
                "⚠️ {} 不是合法 JSON，没动它，手动加一条 {}。",
                t.path.display(),
                t.entry
            )),
        }
    }
    if notes.is_empty() {
        notes.push(format!(
            "{} 的工具由Projecty按当前连接动态注入，不用写配置文件、也不用重启。",
            spec.label
        ));
    }
    Ok(notes.concat())
}

// ── 接入前的「预演」（界面那个确认弹窗的数据源） ─────────────────────

/// 一次「接入 MCP」会做什么 —— **只读**，一个字节都不写。
///
/// 界面点「接入 MCP」先问它，把「改哪个文件 / 新建还是合并 / 现在能不能解析 / 写进去什么 /
/// 路径怎么定下来的」一次摆给用户看，点确认才走 [`configure`]。
#[derive(Serialize)]
pub struct McpPlan {
    pub client: String,
    pub label: String,
    /// 要改的配置文件（绝对路径）。
    pub path: String,
    /// 这个路径**是怎么定下来的**（出处 / 候选顺序）。
    pub source: String,
    /// 配置文件现在就在。
    pub exists: bool,
    /// 会**新建**这个文件（原来没有）。
    pub will_create: bool,
    /// 上级目录也没有 ⇒ 会连目录一起建出来。
    pub creates_dir: bool,
    /// 现有内容能解析（不能解析就**不写**，只报错）。
    pub parse_ok: bool,
    /// 不能解析的原因（`parse_ok = false` 时才有）。
    pub parse_error: Option<String>,
    /// 里面已经有 `projecty` 这一条了。
    pub configured: bool,
    /// 原文件会先备份到这儿（`exists` 才有）。
    pub backup: Option<String>,
    /// 要写进配置的适配器路径。
    pub mcp_path: String,
    /// 那个路径上真的有东西吗（没有也照样能写，但界面要提醒）。
    pub mcp_exists: bool,
    /// 将写入的片段（预览用，跟真写的是同一套构造函数）。
    pub snippet: String,
    /// 生效方式（「重启 XX 后生效」）。
    pub reload: String,
    /// 本机找到的命令行（`None` = 没找到；界面据此说「这个客户端跑不起来」）。
    pub program_path: Option<String>,
    /// 还会改的**工具级授权**文件（Cursor 的 `~/.cursor/cli-config.json`）。
    /// `None` = 这家没有这道闸。
    pub permissions_path: Option<String>,
    /// 要并进 `permissions.allow` 的那一条。
    pub permissions_entry: Option<String>,
    /// 授权文件里已经放行了。没有授权文件这回事的恒 true。
    pub permissions_ok: bool,
}

pub fn plan(id: &str, api_url: &str, api_key: &str, mcp_path: &str) -> Result<McpPlan> {
    let _ = (api_url, api_key); // 身份不落盘；签名保留给前端端点。
    let spec = SPECS
        .iter()
        .find(|s| s.id == id)
        .ok_or_else(|| anyhow!("未知的客户端：{id}"))?;
    if spec.kind == Kind::Builtin {
        bail!("{}是内置客户端，没有要改的配置文件。", spec.label);
    }
    if spec.kind == Kind::AcpAdapter {
        bail!("{}没有配置文件可预演（工具由Projecty动态注入），不需要接入这一步。", spec.label);
    }
    let path = (spec.path)().ok_or_else(|| anyhow!("这个平台拿不到 {} 的配置路径", spec.label))?;
    if !path.is_absolute() {
        bail!("配置路径不是绝对路径，为安全起见不写：{}", path.display());
    }
    plan_at(spec, path, &mcp_or_default(mcp_path), permission_target(spec.id))
}

/// [`plan`] 的纯核心：路径已经定好了，只算「会发生什么」。
/// 测试直接喂临时路径（家目录在单测里换不掉）。
fn plan_at(
    spec: &Spec,
    path: PathBuf,
    mcp: &str,
    perm: Option<PermissionTarget>,
) -> Result<McpPlan> {
    let exists = path.exists();
    // 授权文件（Cursor 才有）—— 现在唯一可能落盘的东西。
    let (permissions_path, permissions_entry, permissions_ok) = match &perm {
        Some(t) => (
            Some(t.path.display().to_string()),
            Some(t.entry.to_owned()),
            allow_state(&t.path, t.entry) == AllowState::Ok,
        ),
        None => (None, None, true),
    };
    // MCP 条目不再写入：`configured = true` 让前端弹窗跳过"会改 MCP 配置"项，
    // 只显示真正的授权项。身份由每轮动态注入（docs/39）。
    Ok(McpPlan {
        client: spec.id.to_owned(),
        label: spec.label.to_owned(),
        path: path.display().to_string(),
        source: spec.source.to_owned(),
        exists,
        will_create: false,
        creates_dir: false,
        parse_ok: true,
        parse_error: None,
        configured: true,
        backup: None,
        mcp_exists: Path::new(mcp).exists(),
        mcp_path: mcp.to_owned(),
        snippet: String::new(),
        permissions_path,
        permissions_entry,
        permissions_ok,
        reload: String::new(),
        program_path: spec
            .headless
            .as_ref()
            .and_then(|h| program_path(h.program))
            .map(|p| p.display().to_string()),
    })
}

/// Codex（TOML）那段预览：跟 `write_codex` 写出来的是同一个形状。
/// 那条 entry 的形状。**故意只有 `command` + `env`** —— 多写客户端不认识的字段，
/// 轻则被忽略、重则整条被判为无效条目（Pi 就是这么说的）。
/// OpenCode 那条 entry：`command` 是**数组**，环境变量键叫 `environment`（官方字段表）。
/// 同样只给必需字段，别塞 `enabled` 之类它没要求的。
fn backup_name(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(".bak");
    PathBuf::from(s)
}

fn backup_then_write(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("创建 {} 失败", dir.display()))?;
    }
    if path.exists() {
        let bak = backup_name(path);
        std::fs::copy(path, &bak).with_context(|| format!("备份到 {} 失败", bak.display()))?;
    }
    // ⚠️ 先删再写：就地截断会保留旧文件的扩展属性（macOS 的 `com.apple.quarantine` 之类）。
    let _ = std::fs::remove_file(path);
    std::fs::write(path, bytes).with_context(|| format!("写入 {} 失败", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir() -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "projecty-clients-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn only_acp_capable_clients_are_listed() {
        // ACP-only（2026-11-21 用户拍板）：无 ACP 的 6 家 + 不支持 MCP 的 pi 已从 SPECS
        // 整段删除；同日短暂接入的 GLM（npm 第三方 adapter）也按用户要求移除（改走 ZCode）。
        // 后接入原生 ACP 的 Qoder（官方 CLI，无第三方桥）⇒ 现在是内置助手 + 5 家 ACP。
        // 这里钉死清单，防止哪家被误加回来。
        let list = statuses();
        let ids: Vec<&str> = list.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["assistant", "codex", "cursor", "opencode", "kimi-code", "qoder"]);
        for gone in ["claude-code", "workbuddy-cli", "claude", "windsurf", "trae", "workbuddy", "pi", "glm"] {
            assert!(spec(gone).is_none(), "{gone} 不该还在 SPECS 里");
        }
    }

    #[test]
    fn spec_table_lists_the_verified_clients() {
        let ids: Vec<&str> = SPECS.iter().map(|s| s.id).collect();
        assert_eq!(
            ids,
            ["assistant", "codex", "cursor", "opencode", "kimi-code", "qoder"]
        );
        let toml: Vec<&str> = SPECS
            .iter()
            .filter(|s| s.kind == Kind::CodexToml)
            .map(|s| s.id)
            .collect();
        assert_eq!(toml, ["codex"], "只有 Codex 是 TOML");
        let oc: Vec<&str> = SPECS
            .iter()
            .filter(|s| s.kind == Kind::OpencodeJson)
            .map(|s| s.id)
            .collect();
        assert_eq!(oc, ["opencode"], "只有 OpenCode 走顶层 `mcp` 键");
        let builtin: Vec<&str> = SPECS
            .iter()
            .filter(|s| s.kind == Kind::Builtin)
            .map(|s| s.id)
            .collect();
        assert_eq!(builtin, ["assistant"], "内置客户端只有Projecty Agent");
        for s in SPECS {
            if let Some(p) = (s.path)() {
                assert!(
                    p.is_absolute(),
                    "{} 的路径不是绝对路径：{}",
                    s.id,
                    p.display()
                );
            }
        }
    }

    /// ⚠️ 界面按 SPECS 顺序**分组**渲染（能自动执行的排前面）⇒ 这个顺序不能乱。
    #[test]
    fn headless_specs_come_first_and_are_the_expected_six() {
        let h: Vec<&str> = SPECS
            .iter()
            .filter(|s| s.headless.is_some())
            .map(|s| s.id)
            .collect();
        assert_eq!(h, ["assistant", "codex", "cursor", "opencode", "kimi-code", "qoder"]);
        // 前 N 条必须全是能自动执行的（不能中间插一条 GUI 的）
        let n = h.len();
        assert!(
            SPECS.iter().take(n).all(|s| s.headless.is_some()),
            "能自动执行的必须连续排在前面，否则界面的分组会看起来是乱的"
        );
    }

    /// MCP 落地点：所有平台都在用户家目录下的 `~/.projecty/bin/`（可写 ⇒ 能自更新），
    /// Windows 额外带 `.exe`。写死 POSIX 路径 ⇒ Windows 上「安装 MCP」和「写客户端配置」
    /// 两处都会指向一个不存在的文件。
    #[test]
    fn mcp_dest_is_platform_aware() {
        assert_eq!(
            mcp_dest_for(false, PathBuf::from("/home/x")),
            PathBuf::from("/home/x/.projecty/bin/projecty-mcp"),
            "macOS / Linux 装进用户目录（/usr/local/bin 是 root 所有，适配器换不了自己）"
        );
        let win = mcp_dest_for(true, PathBuf::from("C:/Users/x"));
        // ⚠️ 必须与安装脚本第 3 节的落点一致。
        assert_eq!(win, PathBuf::from("C:/Users/x/.projecty/bin/projecty-mcp.exe"));
        // ⚠️ 后缀必须是 .exe —— 少了它 Windows 起不来（CreateProcess 不会自己补）。
        assert!(win.to_string_lossy().ends_with(".exe"), "{}", win.display());
        // 且不能落在 POSIX 目录里。
        assert!(
            !win.to_string_lossy().contains("/usr/local"),
            "{}",
            win.display()
        );
    }

    /// 空路径要落到**本平台**的默认，不能落成写死的 POSIX 字面量。
    #[test]
    fn blank_mcp_path_falls_back_to_the_platform_default() {
        assert_eq!(mcp_or_default("   "), mcp_dest().display().to_string());
        assert_eq!(mcp_or_default("/opt/x/mcp"), "/opt/x/mcp");
        assert_eq!(mcp_or_default("  /opt/x/mcp  "), "/opt/x/mcp");
    }

    /// 每个能自动执行的客户端都得给得出 `program`，且参数模板里有 `{prompt}` 占位符 ——
    /// 漏了占位符就等于「拉起 agent 却不告诉它要干什么」。
    #[test]
    fn every_headless_spec_carries_a_prompt_placeholder() {
        for s in SPECS {
            // ⚠️ 内置客户端的 program 恒为空串（它没有 CLI）⇒ 判据不适用。
            // ⚠️ 原生 ACP 客户端（Qoder）的 headless 只用于「程序在不在」探测、真实执行走
            //    session/prompt，没有 {prompt} 这种一次性文本模式 ⇒ 判据也不适用。
            if s.kind == Kind::Builtin || s.kind == Kind::AcpAdapter {
                continue;
            }
            let Some(hd) = &s.headless else { continue };
            assert!(!hd.program.is_empty(), "{} 的 program 为空", s.id);
            assert!(
                hd.args.iter().any(|a| a.contains("{prompt}")),
                "{} 的 args 里没有 {{prompt}} 占位符：{:?}",
                s.id,
                hd.args
            );
        }
    }

    #[test]
    fn headless_of_knows_who_can_auto_run() {
        for id in ["assistant", "codex", "cursor", "opencode", "kimi-code", "qoder"] {
            assert!(headless_of(id).is_some(), "{id} 应该能自动执行");
        }
        // 无 ACP 的 6 家 + pi + glm 已整段删除 ⇒ 既不能自动执行、也不在表里
        for id in ["claude-code", "workbuddy-cli", "claude", "windsurf", "trae", "workbuddy", "pi", "glm"] {
            assert!(headless_of(id).is_none(), "{id} 不该被认为能自动执行");
        }
        assert!(headless_of("不存在的客户端").is_none());
    }

    /// 界面上「自定义命令」框里预填的那条命令 —— 钉死每个客户端跑的是哪条，
    /// 且 `{prompt}` **必须原样留着**（换成 `…` 用户就改不回来了）。
    #[test]
    fn command_line_shows_the_program_and_args() {
        let d = |id: &str| command_line(headless_of(id).unwrap());
        assert_eq!(d("codex"), "codex exec --json {prompt}");
        assert_eq!(
            d("cursor"),
            "cursor-agent -p {prompt} --output-format stream-json --stream-partial-output"
        );
        assert_eq!(
            d("opencode"),
            "opencode run --format json --thinking {prompt}"
        );
        assert_eq!(
            d("kimi-code"),
            "kimi -p {prompt} --output-format stream-json"
        );
    }

    /// ⚠️ 每条能自动执行的命令都**必须**带结构化输出开关。
    ///
    /// 界面执行视图左侧显示的是「AI 的实时输出」，那是从 CLI 的事件流里解析出来的
    /// （`crate::stream`）。哪天有人把开关删了，界面不会报错 —— 它会**静默**退化成
    /// 「只有一个最终结果」，而且只有真跑一次才看得出来。所以在这里钉死。
    #[test]
    fn every_headless_command_asks_for_a_structured_event_stream() {
        for s in SPECS {
            // ⚠️ 内置客户端没有命令行（agentd 自己跑）⇒ 判据不适用。
            // ⚠️ 原生 ACP 客户端（Qoder）的事件流走 ACP 的 session/update，不是 stream.rs
            //    解析 headless stdout ⇒ 不需要 --json 这类开关（它的 headless 只用于探测）。
            if s.kind == Kind::Builtin || s.kind == Kind::AcpAdapter {
                continue;
            }
            let Some(hd) = &s.headless else { continue };
            let args = hd.args.join(" ");
            assert!(
                args.contains("stream-json")
                    || args.contains("--format json")
                    || args.contains("--json"),
                "{} 的命令没开结构化输出，界面左侧就拿不到 AI 的实时输出：{args}",
                s.id
            );
        }
    }

    #[test]
    fn opencode_path_is_absolute_and_under_opencode_dir() {
        let p = opencode_path().expect("OpenCode 路径应当总能拿到");
        assert!(p.is_absolute(), "{}", p.display());
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        assert!(OPENCODE_FILES.contains(&name.as_str()), "{name}");
        assert!(p.parent().unwrap().ends_with("opencode"), "{}", p.display());
    }

    #[test]
    fn opencode_file_in_prefers_jsonc_then_json_then_config() {
        let d = tmpdir();
        // 三个都没有 → 返回第一个候选（= 新建 .jsonc），与官方 `globalConfigFile()` 一致
        assert_eq!(
            opencode_file_in(&d),
            d.join("opencode.jsonc"),
            "默认要挑 .jsonc"
        );
        std::fs::write(d.join("opencode.json"), "{}").unwrap();
        assert_eq!(
            opencode_file_in(&d),
            d.join("opencode.json"),
            "只有 .json 就用 .json"
        );
        std::fs::write(d.join("opencode.jsonc"), "{}").unwrap();
        assert_eq!(
            opencode_file_in(&d),
            d.join("opencode.jsonc"),
            "⚠️ .jsonc 优先于 .json"
        );
        std::fs::remove_file(d.join("opencode.jsonc")).unwrap();
        std::fs::remove_file(d.join("opencode.json")).unwrap();
        std::fs::write(d.join("config.json"), "{}").unwrap();
        assert_eq!(
            opencode_file_in(&d),
            d.join("config.json"),
            "只有 config.json 就用它"
        );
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn unknown_client_is_rejected_but_empty_key_is_irrelevant() {
        assert!(configure("nope", "", "", "").is_err());
        // 身份不落盘：空 key / 空 url 不再阻止"接入"，因为没什么要写进去。
        assert!(configure("cursor", "", "", "").is_ok());
    }

    /// 历史「能开交互终端」标记只保留给状态展示，名单不许漂移。
    #[test]
    fn interactive_capability_marker_is_unchanged() {
        let i: Vec<&str> = SPECS
            .iter()
            .filter(|s| s.interactive)
            .map(|s| s.id)
            .collect();
        assert_eq!(
            i,
            ["assistant", "codex", "cursor", "opencode", "kimi-code"],
            "交互式能力标记变了？确认不是误改，ACP-only 后它只影响状态展示"
        );
    }

    /// `⚠ Workspace Trust Required` 那段 stderr 要能翻成一句照着能做的中文。
    #[test]
    fn workspace_trust_banner_becomes_a_hint() {
        let stderr = "⚠ Workspace Trust Required\n\n  Cursor Agent can execute code and access \
                      files in this directory.\n  Do you trust the contents of this directory?\n";
        let hint = workspace_trust_hint(stderr).expect("认得出这是「没信任」");
        assert!(hint.contains("信任"), "{hint}");
        assert!(hint.contains("cursor-agent"), "得告诉人去哪儿答：{hint}");
        // 别的失败不许被误认成「没信任」（参数写错 / 空 stderr）
        assert!(workspace_trust_hint("error: unknown option '--nope'").is_none());
        assert!(workspace_trust_hint("").is_none());
    }


    /// Kimi Code 的 headless：`-p` 拿 prompt（**不是**位置参数），`--output-format stream-json`
    /// 拿事件流。`kimi --help` 本机 2.3.1 实测的原文：
    /// `-p, --prompt <prompt>  Run one prompt non-interactively and print the response.`
    /// `--output-format <format>  Output format for prompt mode.`（choices: text / stream-json）
    #[test]
    fn kimi_headless_uses_the_prompt_flag_and_stream_json() {
        let h = headless_of("kimi-code").expect("Kimi Code 能自动执行");
        assert_eq!(h.program, "kimi");
        assert_eq!(h.args, ["-p", "{prompt}", "--output-format", "stream-json"]);
        assert_eq!(
            command_line(h),
            "kimi -p {prompt} --output-format stream-json"
        );
    }

    /// Kimi 的用户级 MCP 文件：`$KIMI_CODE_HOME` 优先，兜底 `~/.kimi-code/mcp.json`。
    #[test]
    fn kimi_writes_to_its_own_mcp_file() {
        assert_eq!(
            kimi_code_path_in(None, PathBuf::from("/home/x")),
            PathBuf::from("/home/x/.kimi-code/mcp.json")
        );
        assert_eq!(
            kimi_code_path_in(Some(PathBuf::from("/opt/kimi")), PathBuf::from("/home/x")),
            PathBuf::from("/opt/kimi/mcp.json"),
            "设了 KIMI_CODE_HOME 就以它为准"
        );
        // 空串按「没设」算（`var_os` 拿到 Some("") 是真会有的）
        assert_eq!(
            kimi_code_path_in(Some(PathBuf::from("")), PathBuf::from("/home/x")),
            PathBuf::from("/home/x/.kimi-code/mcp.json")
        );
        assert!(kimi_path_is_absolute());
    }

    /// 真机那条也必须是绝对路径（`spec_table_lists_the_verified_clients` 会兜这一条，
    /// 这里再钉一次 Kimi 自己的落点）。
    fn kimi_path_is_absolute() -> bool {
        kimi_code_path().is_some_and(|p| p.is_absolute())
    }

    /// nvm 目录：**版本新的优先**，且顺序确定（同一条命令装在多个 node 版本下时）。
    #[test]
    fn nvm_bin_dirs_pick_the_newest_node_version_first() {
        let root = tmpdir();
        for v in ["v18.0.0", "v22.23.2", "v20.11.1", "not-a-version"] {
            std::fs::create_dir_all(root.join(v).join("bin")).unwrap();
        }
        assert_eq!(
            nvm_bin_dirs_in(&root),
            vec![
                root.join("v22.23.2/bin"),
                root.join("v20.11.1/bin"),
                root.join("v18.0.0/bin"),
                // 解析不出版本号的按 0 处理，排最后（有 bin 就算，别把用户装的东西漏了）
                root.join("not-a-version/bin"),
            ]
        );
        // 没有 `bin` 子目录的版本不算
        let d = tmpdir();
        std::fs::create_dir_all(d.join("v22.0.0")).unwrap();
        assert_eq!(nvm_bin_dirs_in(&d), Vec::<PathBuf>::new());
        // 压根没有 nvm
        assert_eq!(nvm_bin_dirs_in(&tmpdir()), Vec::<PathBuf>::new());
    }

    /// 从**桌面窗口**起 agentd 时 PATH 里没有 nvm 目录 ⇒ program_path 得自己找过去。
    /// 临时目录里造一个**真能跑**的假可执行文件（unix 上补执行位）。
    fn fake_exec(p: &Path) {
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(p, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn program_path_in_covers_nvm_dirs() {
        let root = tmpdir();
        let nvm = root.join(".nvm/versions/node/v22.23.2/bin");
        fake_exec(&nvm.join("some-npm-cli"));
        let dirs = vec![root.join(".local/bin"), nvm.clone()];
        assert_eq!(program_path_in(&dirs, "some-npm-cli"), Some(nvm.join("some-npm-cli")));
        assert_eq!(program_path_in(&dirs, "no-such-cli"), None);
        assert_eq!(program_path_in(&[], "some-npm-cli"), None);
    }

    /// 「文件在」不等于「能跑」：没有执行位的同名文件不算找到（用户 2026-10-20
    /// 要「确保找到的是切实有效的」）。
    #[cfg(unix)]
    #[test]
    fn program_path_in_skips_files_without_the_exec_bit() {
        let root = tmpdir();
        let d = root.join("bin");
        std::fs::create_dir_all(&d).unwrap();
        let broken = d.join("claude");
        std::fs::write(&broken, "#!/bin/sh\n").unwrap(); // 默认 0644，没有 +x
        assert!(!is_runnable(&broken), "没执行位 ⇒ 不算能跑");
        assert_eq!(
            program_path_in(&[d.clone()], "claude"),
            None,
            "别把它报成已装"
        );
        // 补上执行位 ⇒ 认
        fake_exec(&broken);
        assert_eq!(program_path_in(&[d.clone()], "claude"), Some(broken));
        // 目录也不行（`is_file()` 那一关）
        assert!(!is_runnable(&d), "目录不是可执行文件");
    }

    /// 本机实测（2026-11-21）：装了 Qoder CLI CN 后，`program_path("qodercn")` 必须能命中
    /// `~/.qoder-cn/entry/qodercn` —— 它不在 shell 交互式 PATH 那样的大环境里也能找到，
    /// 靠的是 program_path() 里显式加的 `.qoder-cn/entry`。`#[ignore]` 因为依赖本机安装。
    #[test]
    #[ignore = "本机实测：依赖已安装 Qoder CLI CN"]
    fn program_path_finds_installed_qodercn() {
        let found = program_path("qodercn");
        assert!(found.is_some(), "本机装了 qodercn，探测却没找到");
        let p = found.unwrap();
        assert!(
            p.to_string_lossy().contains(".qoder-cn/entry"),
            "应从 Qoder CLI CN 的 entry 目录命中，实际是 {}",
            p.display()
        );
    }

    /// 接入预演只预览授权文件；内置 / 未知客户端没有这一步。
    /// URL / Key 不再校验 —— 身份根本不落盘，空着也无处可写（docs/39）。
    #[test]
    fn plan_refuses_builtin_and_unknown_but_not_empty_key() {
        assert!(
            plan("assistant", "", "", "").is_err(),
            "内置不该有接入这一步"
        );
        assert!(plan("nope", "", "", "").is_err(), "未知客户端");
        // 空 url / key 不再拒：预演里没有任何要写进去的身份信息。
        assert!(plan("cursor", "  ", "  ", "").is_ok());
    }

    /// 「检测到了吗」不能把**家目录本身**算成「上级目录在」—— Claude Code 的配置就是
    /// `~/.claude.json`，上级 `~` 永远在 ⇒ 没装也会被报成检测到、一直赖在下拉里。
    #[test]
    fn detected_does_not_count_the_home_dir_itself() {
        let h = crate::home_dir();
        assert!(
            !config_dir_is_there(&h.join(".claude.json")),
            "配置直接躺在家目录里：上级是家目录，永远在 ⇒ 不能算「装过」"
        );
        // 真有子目录 ⇒ 算（其余客户端的配置都在子目录里）
        let d = tmpdir();
        std::fs::create_dir_all(d.join("sub")).unwrap();
        assert!(config_dir_is_there(&d.join("sub/mcp.json")));
        // 目录不在 ⇒ 不算
        assert!(!config_dir_is_there(&d.join("nope/mcp.json")));
    }

    /// 桌面 App 名只该出现在**真有桌面形态**的客户端上；纯命令行的填了就等于去 `open`
    /// 没有桌面 App 的客户端 ⇒ `open_app` 报错说清，**不 spawn `open`**（否则会去打开
    /// 一个不存在的东西，用户看到的是「点了没反应」）。
    #[test]
    fn open_app_refuses_a_client_with_no_desktop_app() {
        // codex 是纯命令行（`apps` 空）⇒ 必然走不到 spawn 那一步。
        let e = open_app("codex").unwrap_err();
        assert!(e.to_string().contains("没有可唤起的桌面版"), "{e}");
    }

    /// 一个不存在的东西（用户看到的是「点了没反应」）。
    #[test]
    fn app_candidates_are_declared_only_where_a_desktop_app_exists() {
        // ACP-only 后只有 Cursor 还留着桌面 App 名（工作区信任那道坎需要）；
        // 其余各家都是纯命令行 / 内置 ⇒ apps 空、不可唤起。
        assert_eq!(spec("cursor").unwrap().apps, ["Cursor"]);
        for id in ["assistant", "codex", "opencode", "kimi-code"] {
            assert!(
                spec(id).unwrap().apps.is_empty(),
                "{id} 是纯命令行 / 内置，不该有桌面 App"
            );
            assert!(app_bundle_of(id).is_none(), "{id} 不该能唤起");
        }
    }

    /// 认领顺序：**先按候选名的优先级**，同名再看目录顺序。
    #[test]
    fn find_app_in_prefers_earlier_candidates_then_earlier_dirs() {
        let a = tmpdir();
        let b = tmpdir();
        std::fs::create_dir_all(b.join("Trae CN.app")).unwrap();
        std::fs::create_dir_all(a.join("Trae.app")).unwrap();
        let dirs = [a.clone(), b.clone()];
        assert_eq!(
            find_app_in(&dirs, &["Trae", "Trae CN"]),
            Some(a.join("Trae.app")),
            "候选名 Trae 排前面 ⇒ 该选它"
        );
        // 第一个候选没有 ⇒ 退到第二个
        std::fs::remove_dir_all(a.join("Trae.app")).unwrap();
        assert_eq!(
            find_app_in(&dirs, &["Trae", "Trae CN"]),
            Some(b.join("Trae CN.app")),
            "Trae 没装 ⇒ 该退到 Trae CN"
        );
        // 同名在两个目录都有 ⇒ 取目录里排前面的
        std::fs::create_dir_all(a.join("Trae.app")).unwrap();
        assert_eq!(find_app_in(&dirs, &["Trae"]), Some(a.join("Trae.app")));
        // 一个候选都不给 ⇒ 什么都不返回（别 panic）
        assert_eq!(find_app_in(&dirs, &[]), None);
        let _ = std::fs::remove_dir_all(&a);
        let _ = std::fs::remove_dir_all(&b);
    }

    /// `.app` 必须是**目录**：同名文件不算（否则会去 `open` 一个文本文件）。
    #[test]
    fn find_app_in_needs_a_real_directory_not_just_a_name() {
        let a = tmpdir();
        std::fs::write(a.join("Trae.app"), b"x").unwrap();
        assert_eq!(find_app_in(&[a.clone()], &["Trae"]), None);
        let _ = std::fs::remove_dir_all(&a);
    }

    /// 「跑不了」只剩一种情况：选了**没有命令行入口**的客户端 —— 报错必须说清是哪个客户端。
    #[test]
    fn cannot_run_reason_only_when_the_client_has_no_cli() {
        // 表里 5 家全都能自动执行（内置 + 4 家 ACP）⇒ 没有「跑不了」的。
        for id in ["assistant", "codex", "opencode", "cursor", "kimi-code"] {
            assert_eq!(cannot_run_reason(id), None, "{id} 应该能跑");
        }
        // 已删除的无 ACP 客户端 / 未知 id ⇒ 报「没有命令行入口」
        let e = cannot_run_reason("trae").unwrap();
        assert!(e.contains("没有命令行入口"), "{e}");
        assert!(cannot_run_reason("不存在的客户端").is_some());
    }

    // ── 内置客户端（Projecty Agent） ────────────────────────────────────

    /// 没配客户端 = 内置助手 —— 群派活 / 定时任务 / 无人值守 / 界面发起共用这一条兜底
    /// （以前四处各写一份，有的一份漏了 `trim`）。
    #[test]
    fn empty_client_falls_back_to_the_builtin_assistant() {
        assert_eq!(client_of(None), ASSISTANT_ID);
        assert_eq!(client_of(Some("")), ASSISTANT_ID);
        assert_eq!(client_of(Some("   ")), ASSISTANT_ID, "全空白也算没填");
        assert_eq!(client_of(Some(" codex ")), "codex", "两边空白要去掉");
    }

    /// 内置判据与「接入」：没有外部配置文件，「接入」只是回一句准话、**不写任何文件**。
    #[test]
    fn assistant_is_builtin_and_needs_no_config_file() {
        assert_eq!(ASSISTANT_ID, "assistant");
        assert!(is_builtin(ASSISTANT_ID), "Projecty Agent是内置客户端");
        for id in ["claude-code", "codex", "cursor", "claude", "trae"] {
            assert!(!is_builtin(id), "{id} 是外部客户端");
        }
        let msg = configure(ASSISTANT_ID, "http://h", "k", "").expect("内置客户端不需要写配置");
        assert!(msg.contains("内置"), "要说清它是内置的：{msg}");
        assert!(!msg.contains("已写入"), "内置客户端不写任何文件：{msg}");
    }

    /// 「永远亮着」：detected / configured / interactive 恒真，没有 App、没有命令行可显示，
    /// 且排在下拉最前（用户 2026-10-15：内置是核心客户端）。
    #[test]
    fn assistant_status_claims_full_capability() {
        let ids: Vec<&str> = SPECS.iter().map(|s| s.id).collect();
        assert_eq!(ids[0], ASSISTANT_ID, "Projecty Agent必须排在下拉最前面");
        let s = statuses()
            .into_iter()
            .find(|c| c.id == ASSISTANT_ID)
            .expect("客户端列表里必须有Projecty Agent");
        assert_eq!(s.label, "内置");
        assert!(s.detected, "内置客户端不存在「没装」");
        assert!(s.configured, "内置客户端不存在「未接入」");
        assert!(s.headless, "能自动执行");
        assert!(s.interactive, "能进工作台");
        assert!(s.program_path.is_some(), "跑它的进程就是Projecty Agent自己");
        assert!(s.command.is_none(), "没有命令行 ⇒ 别拼一条假命令给用户看");
        assert!(s.app_path.is_none(), "没有桌面形态");
    }

    /// 选内置客户端时启动校验放行（`headless_of` 说它能自动执行）。
    #[test]
    fn assistant_passes_the_auto_run_validation() {
        assert!(
            headless_of(ASSISTANT_ID).is_some(),
            "能自动执行才会通过启动校验"
        );
        assert_eq!(cannot_run_reason(ASSISTANT_ID), None);
    }

    // ── 工具级授权（Cursor 的 `permissions.allow`） ──────────────────────

    /// 只有 Cursor 有「工具级授权」这道闸 —— 别家不许凭空多出一个要改的文件。
    #[test]
    fn only_cursor_has_a_tool_permission_file() {
        assert!(permission_target("cursor").is_some(), "Cursor 必须有");
        for id in ["claude-code", "codex", "opencode"] {
            assert!(permission_target(id).is_none(), "{id} 不该有授权文件");
        }
        // 通配是**真的**（bundle 里 `"*" === toolPattern` 恒真），别改成单条工具名
        assert_eq!(MCP_ALLOW_ENTRY, "Mcp(projecty:*)");
    }

    /// 接入时要把 `Mcp(projecty:*)` 并进去，**而且不能碰别人的键**。
    ///
    /// `cli-config.json` 里还有 authInfo / model / 各种 cache —— 只写坏一个键，
    /// 用户的 Cursor 就得重新登录。
    #[test]
    fn ensure_allow_adds_the_entry_and_keeps_everything_else() {
        let root = tmpdir();
        let cfg = root.join("cli-config.json");
        std::fs::write(
            &cfg,
            r#"{"authInfo":{"email":"a@b.c"},"model":{"modelId":"default"},
                "permissions":{"allow":["Shell(ls)"],"deny":[]},"version":1}"#,
        )
        .unwrap();

        assert_eq!(allow_state(&cfg, MCP_ALLOW_ENTRY), AllowState::Missing);
        assert_eq!(
            ensure_allow(&cfg, MCP_ALLOW_ENTRY).unwrap(),
            AllowOutcome::Added
        );
        assert_eq!(allow_state(&cfg, MCP_ALLOW_ENTRY), AllowState::Ok);

        let v: Value = serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
        // 原来的条目还在，新条目并进去了
        assert_eq!(v["permissions"]["allow"][0], "Shell(ls)");
        assert_eq!(v["permissions"]["allow"][1], MCP_ALLOW_ENTRY);
        assert_eq!(v["permissions"]["deny"].as_array().unwrap().len(), 0);
        // 别的键一个都不能丢
        assert_eq!(v["authInfo"]["email"], "a@b.c");
        assert_eq!(v["model"]["modelId"], "default");
        assert_eq!(v["version"], 1);
        // 原文件备份出来（跟 mcp.json 一个规矩）
        assert!(root.join("cli-config.json.bak").exists(), "写前要备份");
    }

    /// 已经放行了就**不重写** —— 否则每点一次「接入」都改 mtime、堆一份 .bak。
    #[test]
    fn an_already_allowlisted_entry_is_not_rewritten() {
        let root = tmpdir();
        let cfg = root.join("cli-config.json");
        std::fs::write(
            &cfg,
            format!(r#"{{"permissions":{{"allow":["{MCP_ALLOW_ENTRY}"]}}}}"#),
        )
        .unwrap();
        let before = std::fs::read_to_string(&cfg).unwrap();

        assert_eq!(
            ensure_allow(&cfg, MCP_ALLOW_ENTRY).unwrap(),
            AllowOutcome::Already
        );
        assert_eq!(std::fs::read_to_string(&cfg).unwrap(), before, "不许重写");
        assert!(!root.join("cli-config.json.bak").exists(), "没写就不用备份");
    }

    /// `deny` 压着的时候 Cursor **先查 deny**（bundle 里 `isMcpExplicitlyDenied` 在最前面）
    /// ⇒ 写 allow 是白写，必须如实报「没放行」，别回一句「已写入」骗人。
    #[test]
    fn a_deny_entry_is_reported_instead_of_written() {
        let root = tmpdir();
        let cfg = root.join("cli-config.json");
        let original = r#"{"permissions":{"allow":[],"deny":["Mcp(projecty:delete_task)"]}}"#;
        std::fs::write(&cfg, original).unwrap();

        assert_eq!(allow_state(&cfg, MCP_ALLOW_ENTRY), AllowState::Blocked);
        assert_eq!(
            ensure_allow(&cfg, MCP_ALLOW_ENTRY).unwrap(),
            AllowOutcome::Blocked
        );
        assert_eq!(
            std::fs::read_to_string(&cfg).unwrap(),
            original,
            "压着 deny 时不要动文件"
        );
    }

    /// 授权文件坏了就**一个字都不改**（那是别人的配置，宁可不动）。
    #[test]
    fn a_broken_permission_file_is_left_alone() {
        let root = tmpdir();
        let cfg = root.join("cli-config.json");
        std::fs::write(&cfg, "{ 这不是 json").unwrap();

        assert_eq!(allow_state(&cfg, MCP_ALLOW_ENTRY), AllowState::Unparsable);
        assert_eq!(
            ensure_allow(&cfg, MCP_ALLOW_ENTRY).unwrap(),
            AllowOutcome::Unparsable
        );
        assert_eq!(std::fs::read_to_string(&cfg).unwrap(), "{ 这不是 json");
    }

    /// 文件不存在时**建一份最小的**（只有 permissions.allow），别写一堆没用的默认值。
    #[test]
    fn a_missing_permission_file_gets_a_minimal_one() {
        let root = tmpdir();
        let cfg = root.join("sub/cli-config.json");
        assert_eq!(allow_state(&cfg, MCP_ALLOW_ENTRY), AllowState::Missing);
        assert_eq!(
            ensure_allow(&cfg, MCP_ALLOW_ENTRY).unwrap(),
            AllowOutcome::Added
        );
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
        assert_eq!(v["permissions"]["allow"][0], MCP_ALLOW_ENTRY);
        assert_eq!(v.as_object().unwrap().len(), 1, "只建 permissions 一个键");
    }

    /// 预演必须把「还要改授权文件」说出来 —— 只报 mcp.json 等于瞒了一半。
    // ── Kimi Code「还没登录」 ──────────────────────────────────────────

    /// 本机 2.3.1 实测的原文要能认出来，并翻成一句照着能做的中文。
    ///
    /// ⚠️ 这条必须挂在 **stderr** 上（不像 Cursor 的 MCP 授权是 exit 0）：
    ///    `kimi -p` 没登录时是 **exit 1** + 这句 stderr，stdout 只有一行 meta。
    #[test]
    fn kimi_no_model_banner_becomes_a_login_hint() {
        let stderr = "error: failed to run prompt: No model configured. Run `kimi` and use /login \
                      to sign in, then retry; or set default_model in config.toml.\n\
                      See log: /Users/x/.kimi-code/logs/kimi-code.log";
        let hint = kimi_login_hint(stderr).expect("认得出这是「没登录」");
        assert!(hint.contains("登录"), "{hint}");
        assert!(hint.contains("/login"), "得告诉人具体敲什么：{hint}");
        // 别的失败不许被误认
        assert!(kimi_login_hint("error: unknown command 'hi'").is_none());
        assert!(kimi_login_hint("").is_none());
    }

    /// 统一入口要能分发到各家，认不出的原样返回 `None`（别乱猜）。
    #[test]
    fn known_failure_hint_dispatches_per_client() {
        assert!(known_failure_hint("⚠ Workspace Trust Required").is_some());
        assert!(known_failure_hint("No model configured").is_some());
        assert!(known_failure_hint("退出码 1").is_none());
    }

    // ── Cursor「用量用完了」 ──────────────────────────────────────────

    /// 2026-10-28 无人值守连挂 11 轮的那句原文（`~/.projecty/projecty/history/总裁.jsonl`
    /// 里 11 条 failed 的 stderr 头一行）。
    #[test]
    fn usage_limit_becomes_a_plan_hint() {
        let stderr = "ActionRequiredError: You've hit your usage limit. \
                      Upgrade to Cursor Pro to continue.";
        let hint = usage_limit_hint(stderr).expect("认得出这是「额度用完」");
        assert!(hint.contains("Cursor"), "{hint}");
        // 必须给出人能做的那两条路，否则等于只说了「你跑不了了」
        assert!(hint.contains("cursor.com"), "得告诉人去哪看：{hint}");
        assert!(hint.contains("换成别的"), "得给出替代路：{hint}");
        // 别的失败不许被误认
        assert!(usage_limit_hint("⚠ Workspace Trust Required").is_none());
        assert!(usage_limit_hint("").is_none());
        // 大小写不敏感：同一句原文大小写可能不一样
        assert!(usage_limit_hint("YOU'VE HIT YOUR USAGE LIMIT").is_some());
    }

    /// 「只有注释 / 空行」= 没登录 —— 判据来自文件自己的头注释和报错原文。
    #[test]
    fn kimi_config_with_only_comments_means_not_logged_in() {
        let root = tmpdir();

        // 本机现在的样子（181 字节全是注释）
        let bare = root.join("bare.toml");
        std::fs::write(
            &bare,
            "# ~/.kimi-code/config.toml\n# Runtime settings for Kimi Code.\n\n# Login will \
             populate managed Kimi provider and model entries.\n",
        )
        .unwrap();
        assert!(kimi_needs_login_in(&bare), "只有注释 ⇒ 没登录");

        // 登录/手配过之后就有实质内容了
        let done = root.join("done.toml");
        std::fs::write(&done, "default_model = \"kimi-k2\"\n").unwrap();
        assert!(!kimi_needs_login_in(&done), "配过 model ⇒ 能跑");

        // 文件都不在 ⇒ 肯定没配过
        assert!(kimi_needs_login_in(&root.join("nope.toml")));
    }

    /// 只有 Kimi 有这道闸，而且只有「没登录」时才报。
    #[test]
    fn only_kimi_reports_a_setup_blocker() {
        let root = tmpdir();
        let not_logged = root.join("a.toml");
        std::fs::write(&not_logged, "# 空\n").unwrap();
        let logged = root.join("b.toml");
        std::fs::write(&logged, "default_model = \"kimi-k2\"\n").unwrap();

        let s = setup_of_in("kimi-code", Some(&not_logged)).expect("没登录要报");
        assert_eq!(s.label, "未登录");
        assert!(s.hint.contains("/login"), "{}", s.hint);
        assert!(setup_of_in("kimi-code", Some(&logged)).is_none());
        assert!(
            setup_of_in("kimi-code", None).is_some(),
            "连文件都没有 ⇒ 没登录"
        );

        for id in ["claude-code", "cursor", "codex"] {
            assert!(
                setup_of_in(id, Some(&not_logged)).is_none(),
                "{id} 不该有这道闸"
            );
        }
    }
}
