//! Projecty Agent —— **内置 agent**：agentd 自己跑 agent loop（Rig），不拉任何外部 CLI。
//!
//! 这是 agentd 的**第一个 agent 内核**。外部客户端（claude / codex / …）是「拉个子进程、
//! 读它 stdout 上的事件流」；内置助手是**进程内**的：Rig 直接吐 `MultiTurnStreamItem`，
//! 我们把它**翻译成 stream-json 行**喂给现成的 `crate::stream::Parser` —— 界面左栏、
//! 停止按钮、执行记录**一行都不用改**（跟外部 CLI 那一路吃的是同一份解析器）。
//!
//! ⚠️⚠️ **翻译出来的行是「伪造的事件流」，不是真实 stdout**：外部 CLI 的每一行都是
//!    JSON（stream.rs 先 `serde_json::from_str`，不是 JSON 就当自定义命令的原文）。
//!    所以这里吐给 `Parser::feed` 的**必须**也是 JSON 行，形状照 Gemini CLI 那份抄
//!    （`{"type":"message","role":"assistant","content":…,"delta":true}`）—— 那是
//!    已经核过的「逐字增量」形状，`Parser` 会把同一句话的碎片接成一行。
//!
//! **工具从哪来**：`[assistant]` 段里的 `[[assistant.mcp_servers]]` 列表 —— 跟通用 agent
//! 配置里的 `mcpServers` 一个意思。agentd 对每条起一个 stdio 客户端连上（rmcp），把它们的
//! 工具汇进 agent 的工具集（rig-rmcp 把每个 MCP 工具包成 Rig 的 `DynamicTool`）。Projecty自己的
//! `projecty-mcp` 就是其中一条，**不走任何特殊代码路径**；用户也能往里加别的 MCP server。
//! 一条都连不上（或列表是空的）⇒ 退回「只回答问题」模式，preamble 带上没工具的兜底。
//!
//! **能力面**（2026-10-18 起，四样）：Projecty MCP（自动注入）+ 通用工具（锚在工作目录内，
//! 见 `local`）+ **技能**（渐进披露，见 `skills`）+ **记忆文件**（按连接一份，见 `memory`）。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use base64::Engine as _;
use rig::agent::{Agent, AgentBuilder, AgentRunner, MultiTurnStreamItem};
use rig::completion::message::turn_delivered_no_answer;
use rig::completion::{GenerationOptions, OnUnsupported, PromptError, Reasoning};
use rig::message::{ImageMediaType, Message, MimeType, UserContent};
use rig::providers::{anthropic, openai};
use rig::streaming::{Item, StreamEvent};
use rmcp::RoleClient;
use rmcp::service::RunningService;
use rmcp::transport::child_process::TokioChildProcess;
use rmcp::transport::streamable_http_client::{
    StreamableHttpClientTransport, StreamableHttpClientTransportConfig,
};
use serde::Serialize;
use serde_json::json;

use crate::config::McpServerSettings;
use crate::json;
use crate::status::{RunRecord, RunStep, Status, ToolCallRecord};
use crate::stream::{
    KIND_COMPACT, KIND_ERR, KIND_RETRYING, KIND_TEXT, KIND_THINK, LiveLine, Parser, Step,
};

/// 助手端**所有静态提示词**的唯一出处（系统提示 / 群聊处境说明 / 工具描述）。
///
/// ⚠️ 只放静态文案；动态拼接的在各自模块（`context_note` / `discover_text` / 上文）。
pub mod prompts;

/// 工具**产物声明**：工具在结果里附结构化块说「我造了个文件」，界面据此出预览
///（2026-11-16 起取代「按工具名匹配结果文案首行」那套硬编码）。
mod artifact;

/// **上下文压缩**：有效输入预算 85% 一条线 + 一次模型调用折出主线摘要 + 最近几轮原文尾巴。
///
/// 上文怎么拼（`build_thread_for`）判不判得压（`ContextUsage::needs_compaction`）都从这模块出。
pub mod compaction;

/// 「原地打转」检测：同一个工具 + 同一份参数反复调就提前停（见文件头）。
pub mod stall;

/// 模型调用的**重试**：429 / 5xx / 超时 / 连接被掐断时原样再发一次（见文件头）。
pub mod retry;

/// 模型发出不存在的工具调用（典型：`chart` 围栏误当工具）时纠正重发，别整轮作废。
mod invalid_tool;

/// 模型服务商错误 → 人话（**全应用唯一出口**）。
///
/// 弹窗里不许再出现 `ProviderResponseError: status 402 … {"error":{…}}` 这种东西。
/// 只按「HTTP 状态码 + 语义关键词」认，**不按厂商分支** —— 以后接任何新模型都不用改代码。
pub mod errors;

/// 内置助手的**通用工具**（读写文件 / 跑命令，锚定在工作目录内）。
///
/// ⚠️ `pub`：档位枚举 [`local::Access`] 定义在这里，`schedules` 与 `runner` 都要用；
///    `schedule_tools` 也要拿 [`local::ToolCtx`]。
pub mod local;

/// 内置助手的**定时任务工具**（对话里建 / 查 / 改 / 试跑 / 删），见 `docs/26` §6。
pub mod schedule_tools;

/// 内置助手的**生图 / 改图**（`generate_image` / `edit_image` 工具）—— 生成类模型不进对话、只被工具调用。
///
/// 为什么：生图模型走 `/chat/completions` 直接 400（2026-11-16 实测 Agnes），
/// 对话模型当大脑、生图是工具 —— agent 执行流里「生成 → 读回 → 再生成」天然成立。
pub mod image_gen;

/// 内置助手的**生视频**（`generate_video` / `check_video` 工具）—— 异步任务制
/// （提交 → 轮询 → 下载 mp4），配置在全局段 `[assistant.video_gen]`，形状同 `image_gen`。
pub mod video_gen;

/// 内置助手的**技能**（skills：内置 5 条 + 用户级 + 项目级，渐进披露）。
pub mod skills;

/// 内置助手的**记忆文件**（按连接一份，不跨连接）。
pub mod memory;
mod mcp_setup;
pub(crate) use mcp_setup::*;

/// 内置助手的**模型能力表**（这个模型能不能读图片）—— 唯一出口，见模块头。
pub mod caps;

/// 模型能力**目录**（上下文窗口 / 输出上限，按模型 id 查）—— 纯数据，由脚本生成，
/// 查询逻辑在 `caps`。
pub mod catalog;

/// **思考强度**：界面上的一个档位 → 各家请求里的字段（`reasoning_effort` /
/// `thinking.type` / `thinking_budget` …）。
pub mod effort;

/// 内置助手的**人工确认**（动手前的允许/拒绝）+ **human-in-the-loop 问答**（`ask_user`）。
pub mod approval;
pub mod ask;
/// 云端写操作权限门阀（docs/36）—— 独立于本地文件权限的一套（2026-11-23）。
pub mod cloud_access;
/// 本机 companion 审批服务：给外部 MCP 客户端的云端写门阀（docs/38）。
pub mod companion;
pub mod edit;

/// 群机器人会话**专属**的 IM 工具（`im_fetch_history`），只对 `im-` 开头的会话注册。
pub mod im_tools;

/// 内置助手的**联网读取**（`web_fetch` 工具）：抓网页 → 剥标签 → 给模型一段正文。
///
/// 为什么不靠 `run_command curl`：原始 HTML 会吃掉整个上下文、参数每次要拼对、
/// 而且挡不住「抓本机接口」这条注入路径。见模块头。
pub mod web;

/// 内置助手的**只读搜索子代理**（`search_agent`）：把「翻很多文件」那一段挪出主上文。
///
/// 空白上下文起第二个 agent、只有三件读工具、十几步封顶。见模块头。
pub mod subagent;

/// 内置 agent 的模型设置 —— 就是 agentd.toml 里 `[assistant]` 那一段（`config::AssistantSettings`）。
pub use crate::config::AssistantSettings as Settings;

/// 连上一个 MCP server 后握着的「连接把手」—— `RunningService` 带 DropGuard，
/// 一旦 drop 就把那条 stdio 连接关了。所以 `run()` 得把它们**全部持有到流式循环结束**，
/// 不然 agent 调到一半工具就断了。
type McpHandle = RunningService<RoleClient, ()>;

/// 这次执行「以什么身份操作Projecty」—— **跟着当前连接走**。
///
/// 内置助手可能服务多个连接（每个连接一把拉事件的 key）。`[[assistant.mcp_servers]]` 只描述
/// 「连哪些 server、怎么起」，**身份不写进配置**：拉起 agent 时由 agentd 把「这次执行属于哪个
/// 连接」的 key/url 注进 MCP server 的子进程环境（`PROJECTY_API_KEY` / `PROJECTY_API_URL`）。
/// 这样 A 连接触发的执行拿 A 的身份、B 拿 B 的 —— 多连接才不会串身份。
pub struct AgentIdentity {
    /// 当前连接那把 API Key（`PROJECTY_API_KEY`）。
    pub api_key: String,
    /// 生效的后端地址（`PROJECTY_API_URL`，连接级覆盖顶层后的那个）。
    pub api_url: String,
}

/// 这次执行的所有输入。
pub struct RunInput {
    /// 用户的那句话（或事件拼出来的指令）。
    pub prompt: String,
    /// 这一轮**用户自己说的**那一句（不带上面拼好的历史）。
    ///
    /// 轮内压缩（[`compaction::fold_run`]）要求摘要最后一行把这句**原样**复述 ——
    /// 摘要会重写一切，唯独这句不能变形。`prompt` 是喂给模型的整段（可能带着上文），
    /// 拿它当「最近请求」会把半页历史抄进摘要末尾。
    pub ask: String,
    /// 在哪个目录里干活：既进系统提示，也是**通用工具（读写文件 / 跑命令）的根**。
    /// ⚠️ `None` ⇒ 一个通用工具都不给（没有根就无从划边界，见 `assistant::local` 模块头）。
    pub workdir: Option<PathBuf>,
    /// 文件访问档位（三档，见 [`local::Access`]）：工具侧按它决定「敏感文件问不问」、
    /// 「能不能写」。人在工作台里跑 ⇒ 由输入框底栏那枚开关映射（关 = `workdir_write`）；
    /// 定时任务 ⇒ 直接是 `schedules::Job::access`。
    pub access: local::Access,
    /// 云端写权限（docs/36）—— 跟上面的本地 `access` 正交：这套管Projecty MCP 的云端写工具。
    /// 由 `capped_mcp_tool` 在工具执行前判定 allow / audit / deny。
    pub cloud_access: cloud_access::CloudAccess,
    /// 模型配置（provider / model / api_key / host / base_path / mcp_servers）。
    pub settings: Settings,
    /// 这次执行的身份（跟连接走）。注进每个 MCP server 的子进程环境。
    pub identity: AgentIdentity,
    /// 这次执行属于**哪个连接**：记忆文件按它寻址（按连接存、不跨连接，见 `assistant::memory`）。
    pub conn_name: String,
    /// 这次要**一并送给模型**的图片（空 = 只有文字）。
    ///
    /// ⚠️ 图片不是「附件路径」：以前附件只把**路径**写进 prompt，模型得自己去 `read_file`，
    ///    而 `read_file` 拒读二进制 ⇒ 图片**从来没送进模型过**（2026-10-15 查实）。
    ///    现在在 `ui::run_manual` 那一层就把字节读出来、base64 好，这里直接进消息体。
    pub images: Vec<ImagePart>,
    /// 这条会话的 id（`im-` 开头 = 群机器人那条长期会话）—— `im_fetch_history` 按它
    /// 决定要不要注册（普通工作台会话 `None` / 别的 id 不给）。
    pub thread_id: Option<String>,
    /// IM 运行状态（`ask_user` 桥 / `im_fetch_history` 反查用）。`None` = 没接 IM
    /// （普通工作台会话、定时任务都传 `None`；只有群机器人那一路 `Some`）。
    pub im: Option<std::sync::Arc<crate::im::ImState>>,
}

/// 一张要送给模型的图片：**已经 base64 好的**字节 + 它的类型。
///
/// ⚠️ `media_type` 是**类型化**的、不是字符串：`image/bmp` 这种 rig 带不动的格式
///    在边界上（`ui::run_manual`）就被拒掉了，不会走到这里 —— 免得 rig 内部
///    `media_url` 拿不到 mime、把图片**静默**变成一句「unsendable」。
/// ⚠️ `data` 是**不带** `data:` 前缀的裸 base64（前缀由 rig 自己拼）。
pub struct ImagePart {
    pub media_type: ImageMediaType,
    pub data: String,
}

impl std::fmt::Debug for ImagePart {
    /// 手写 `Debug`：**绝不打印 base64 正文**。
    /// 派生出来的那个会把几 MB 的字符串整段塞进日志和 `unwrap_err` 的报错里。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImagePart")
            .field("media_type", &self.media_type)
            .field("data", &format_args!("<base64 {} 字节>", self.data.len()))
            .finish()
    }
}

/// 把「一句话 + 若干张图」拼成一条 user 消息 —— **纯函数，可单测**。
///
/// ⚠️ 没图时**必须跟以前一模一样**（`Message::User { vec![text] }`，也就是
///    `String::into()` 的结果）：加图片这条路不能顺手把老行为改了。
/// 有图时先文字、再逐张 `UserContent::Image` —— rig 的 OpenAI 与 Anthropic 两条 wire
/// 都按 `data:{mime};base64,{data}` 编出去（见各自 wire 的 `media_url` / `image_source`）。
pub fn build_message(prompt: &str, images: &[ImagePart]) -> Message {
    let mut content = Vec::with_capacity(1 + images.len());
    content.push(UserContent::text(prompt));
    for img in images {
        content.push(UserContent::image_base64(
            img.data.clone(),
            Some(img.media_type.clone()),
            None,
        ));
    }
    Message::User { content }
}

/// 单张图片的大小上限。
///
/// ⚠️ 图片要 base64 进请求体（体积 ×4/3），一张几十 MB 的原图会把整轮执行拖垮、
///    多半还会被模型端点拒掉 —— 与其让它慢慢传完再报错，不如当场说清。
const IMAGE_MAX: u64 = 8 * 1024 * 1024;

/// 把工作目录里的一张图片读成能送给模型的 `ImagePart`。
///
/// ⚠️ 路径判据走 `files::resolve` —— 界面右侧栏能读什么、模型能读什么永远是同一个集合
///    （越界一律拒），不在这里另写一份。
/// ⚠️ 只收 rig 带得动的格式（`ImageMediaType` 认的那几种）。别的**明确报错**，
///    绝不静默丢 —— 静默丢的话模型只会说「我没看到图」，用户一头雾水（见 `ImagePart`）。
pub fn load_image(root: &Path, rel: &str) -> Result<ImagePart, String> {
    let path = crate::files::resolve(root, rel)?;
    load_image_at(&path, rel)
}

/// 同 [`load_image`]，但调用方已经拿到了**解析好的绝对路径**（目录外授权那一路）。
///
/// `shown` 只用于报错时给人看的名字；内网/绝对路径别原样甩进错误里，传相对路径即可。
/// 图片 → `ImagePart` 的判据只有这一份：大小上限、mime、rig 认不认这个格式。
pub fn load_image_at(path: &Path, shown: &str) -> Result<ImagePart, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("读不了这个文件（{shown}）：{e}"))?;
    if meta.is_dir() {
        return Err(format!("{shown} 是个目录，不是图片"));
    }
    if meta.len() > IMAGE_MAX {
        return Err(format!(
            "{shown} 有 {}，太大了 —— 单张图片最多 {}",
            crate::files::human_size(meta.len()),
            crate::files::human_size(IMAGE_MAX)
        ));
    }
    let mime = crate::files::raw_mime(path);
    if !mime.starts_with("image/") {
        return Err(format!(
            "{shown} 不是图片（{mime}）—— 图片这条路只收 PNG / JPEG / GIF / WebP / HEIC / SVG"
        ));
    }
    let media_type = ImageMediaType::from_mime_type(mime).ok_or_else(|| {
        format!(
            "{shown} 是 {mime}，模型那边收不了这种图片（能收：PNG / JPEG / GIF / WebP / HEIC / SVG）"
        )
    })?;
    let bytes = std::fs::read(path).map_err(|e| format!("读不了这个文件（{shown}）：{e}"))?;
    if bytes.is_empty() {
        return Err(format!("{shown} 是个空文件"));
    }
    Ok(ImagePart {
        media_type,
        // ⚠️ 裸 base64，**不带** `data:` 前缀 —— 前缀由 rig 自己拼（见 `ImagePart`）。
        data: base64::engine::general_purpose::STANDARD.encode(&bytes),
    })
}

/// 一次模型调用（或一次内部摘要调用）实际花掉的 token。
///
/// ⚠️ `input` **包含**缓存命中和缓存写入（rig 的 `Usage::input_tokens` 就是这个口径），
///    `cached` 只是其中「读缓存」那一块 —— 展示时拆开，别让人把累计输入当成上下文大小。
///    `output` 包含思考 token。模型没报的格子是 0。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenCounts {
    pub input: u64,
    pub output: u64,
    pub cached: u64,
}

impl TokenCounts {
    pub fn of(usage: &rig::completion::Usage) -> Self {
        Self {
            input: usage.input_tokens.unwrap_or(0),
            output: usage.output_tokens.unwrap_or(0),
            cached: usage.cached_input_tokens.unwrap_or(0),
        }
    }

    pub fn add(&mut self, other: Self) {
        self.input += other.input;
        self.output += other.output;
        self.cached += other.cached;
    }
}

/// 跑完带回来的东西 —— 界面执行记录 / 流程图要的都在这儿。
pub struct RunOutcome {
    /// 这次执行总共调了几次工具（流程图上「用了 N 个工具」那一行）。
    pub tool_calls: usize,
    /// 是不是**撞了单轮的某道上限**停的（步数 `MAX_TURNS` 或 token 预算 `RUN_TOKEN_BUDGET`）。
    /// true ⇒ 不是「失败」，是「干到一半被预算拦下」——界面据此说一句「已跑 N 轮先停在这」，
    /// 而不是标红「执行出错」。是哪一道撞的只在过程流那句人话里分开（用户看得见就够）。
    pub max_turns_hit: bool,
    /// 是不是**检测到原地打转**停的（同一个工具同参数反复调，见 [`stall`]）。
    /// 跟 `max_turns_hit` 同一个性质：提前拦下，不算失败。
    pub stalled: bool,
    /// 这次一共用了多少输入 / 输出 token（模型没报 = 0）。
    ///
    /// 按**每次模型调用**累加（`CompletionCall` 给的是那一次的用量）；一次执行可能调
    /// 十几轮模型，用户看到的钱是这些加起来，不是最后一轮。
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// 上面那笔输入里有多少是**读缓存**（模型商报的；没报 = 0）。
    pub cached_input_tokens: u64,
    /// 这一轮**最后一次发出去的那次请求**吃了多少输入 token —— 上下文占用进度条要的是它。
    ///
    /// 一次调用会调十几轮模型，每轮的输入 = 当时的全部历史：不压缩的话历史只会越滚越长，
    /// 所以最后一次请求就是「这个会话现在有多满」。累计那个数是账单，不是占用。
    /// ⚠️ 中途压过一次 ⇒ 峰值归零重测（见段界那一拍）：旧峰值说的不再是「现在有多满」。
    pub peak_input_tokens: u64,
    /// 这一轮**中途**压出来的那一份（`None` = 没到线）。
    ///
    /// ⚠️ 跟起跑前那一道（`RunSeed.folded`）是两个时刻：界面上「上下文已压缩」点开要看的
    ///    是**最后**那份摘要，所以 runner 落记录时有这一格就用它。
    pub compressed: Option<compaction::Folded>,
}

/// agent loop 的**总轮数预算**（一次执行从头到尾最多走几步模型）。
///
/// ⚠️ 单位是**一次模型调用**，不是一次工具调用：同一轮里模型发出的多个工具调用会被
///    **批量执行**，结果在下一轮喂回去（见 rig `agent/engine.rs` 的 `CallModel { turn }`）。
///    所以「需要 5 次串行决策」的活 ≈ 6 轮（5 轮拿结果 + 最后 1 轮收尾说话）。
///
/// ⚠️ 2026-11-03 起它**不是** rig 那一格的参数：rig 每次请求只拿到一段
///    （[`compaction::SEGMENT_START`] 起步，之后按余量算），为的是在段界上有个能安全
///    换上文的地方（见 `compaction` 模块头「两个触发点」）。总账由 `run` 自己数着，
///    数满这么多步才走软着陆。
///
/// 为什么 200（2026-11-14 用户拍板，从 50 提到 200）：横向看市面上 agent 的轮次上限 ——
/// Cursor / Claude Code 交互模式 / OpenAI Responses **不设**用户可感知的硬上限
/// （Claude Code 的 `--max-turns` 只在 `-p` 跑批时生效，文档原话「No limit by default」），
/// Cline 默认 20（到量软暂停），OpenAI Agents SDK 的 `max_turns` 可传 `None` 关掉，
/// LangGraph `recursion_limit` 默认 25、文档还写着「complex graphs may hit the default
/// limit naturally」。
///
/// 我们本地实测（`~/.projecty/projecty` 那批内置轮次，16 轮有工具调用的）：
/// 每轮工具调用数中位数 15、最大 76、>40 的有 3 轮 —— 一次模型调用通常只带一个工具，
/// 所以**重活一轮 40~80 步是常态**。50 恰好卡在「正常干活」的上沿，长任务屡屡被砍断。
/// 200 ≈ 那次最长实测（76）的 2.6 倍，正常干活碰不到上限。
///
/// ⚠️ 它仍然存在（而不是彻底删掉）：兜底的维度是「别无限烧 token / 别跑一整天」。
///    真跑满 200 步说明这活该拆成几条任务；触顶时走 `run` 里的软着陆（人话提示），
///    不再甩一句英文硬报错。
const MAX_TURNS: usize = 200;

/// 一轮能烧掉多少 token（输入 + 输出，**按模型报回来的真数累计**）——
/// 步数之外的另一道闸，管的是**钱**（2026-11-14 用户拍板定 20M）。
///
/// 为什么步数之外还要一道：一步的输入 ≈ 当前整份上文（每次都重发一遍），所以
/// **步数根本代理不了成本**。本机实测 21 轮内置记录：每步 10,961 ~ 190,143 token，
/// 中位 70,181 —— 同样 200 步，按中位是 14M，按最贵那档是 38M。一步读进一个 500KB
/// 的日志，轮数还没动、钱已经花完了。
///
/// 为什么 20M：200 步 × 每步 100K（我们认定的「正常每步上限」）= 20M；同时是本机
/// 最长那轮成功任务（77 步 / 11,044,248 token）的 1.8 倍 ⇒ 正常干活碰不到，上下文
/// 异常巨大时约 105 步被拦。**别往下调**：10M 会把那轮实测里成功的长任务拦掉
/// （`budget_is_at_least_the_longest_real_run` 钉着这条）。
///
/// 口径：累计含**缓存命中**。各家缓存折扣从 0.1 到 0.5 不等，我们暂不建价格模型 ——
/// 「送进送出多少 token」这个数好解释、好核对，也不会因为换了家厂商就失真。
const RUN_TOKEN_BUDGET: u64 = 20_000_000;

/// 这一轮的累计消耗撞上 token 预算了没有。
///
/// 抽成纯函数为的是能钉测试：判据只有一处，别在段界里再写一遍加减法。
fn over_token_budget(input_tokens: u64, output_tokens: u64) -> bool {
    input_tokens.saturating_add(output_tokens) >= RUN_TOKEN_BUDGET
}

/// 给用户看的 token 数（`11044248` → `11.0M`、`820_000` → `820K`）。
///
/// 只用在「撞预算」那两句人话里：那里不需要精确值，一位小数足够说明「花了多少」。
fn human_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{}K", n / 1_000)
    } else {
        n.to_string()
    }
}


/// 组装一个能跑的 `Agent`。
///
/// 返回 `(Agent, 连上的 MCP 把手列表, 工具总数)`：把手得由 `run()` 持有到流式循环结束，
///
/// 工具数用来决定 preamble 要不要带「没工具」的兜底（也用来给界面一句提示）。
///
/// 工具来自两处：
/// ① `settings.mcp_servers` 列出的每一条 MCP server —— 逐个连、把工具汇总；
/// ② `workdir`（这次会话的工作目录）里的**通用工具**（读写文件 / 跑命令，见 `local`）。
/// **一条 MCP 连不上只跳过它**（记日志），不拖垮整轮；两处都没有 ⇒ 退回「只回答问题」。
/// `identity` 是「这次执行以什么身份操作Projecty」（跟连接走），注进每条 server 的子进程环境。
/// 按 `[assistant]` 段造一个模型（provider 分支**只有这一处**）。
///
/// ⚠️ 单独抽出来是给「起会话标题」用的：那件事只要一个模型 —— 不要 MCP、不要工具、
///    不要 agent loop（见 `summarize_title`）。
fn build_model(s: &Settings) -> Result<rig::DynModel<rig::operation::Completion>> {
    // 哪个 provider：`active_provider` 填了用它，没填用第一套已配 key 的（`effective_provider`）。
    let provider = caps::effective_provider(s)
        .context("还没配任何模型提供方 —— 在配置文件 [assistant.keys.<provider>] 段填上 api_key")?;
    let key = s
        .keys
        .get(&provider)
        .map(|k| k.api_key.trim())
        .filter(|k| !k.is_empty())
        .with_context(|| format!("provider `{provider}` 的 api_key 是空的"))?;
    let anthropic_style = caps::is_anthropic_style(&provider);
    let host = caps::provider_host(s, &provider)
        .with_context(|| format!("provider `{provider}` 没配 host（自定义端点必须手填）"))?;
    let model_name = caps::effective_model(s);

    // 按 provider 分支构造模型。AgentBuilder::new 接受 impl Into<DynModel<Completion>>，
    // 两种 provider 的 Model 都能转 ⇒ 统一喂给同一个 builder。
    let model: rig::DynModel<rig::operation::Completion> = if anthropic_style {
        // Anthropic：base_url 是裸 host（rig 内部拼 {base_url}/v1/messages，且
        // `normalize_base_url` 会自动剥掉用户多写的 /v1、/messages 尾巴）。
        // 鉴权头是 x-api-key + anthropic-version（不是 Authorization: Bearer）。
        let cfg = anthropic::AnthropicConfig::new(key).with_base_url(&host);
        cfg.client().completion(&model_name).into()
    } else {
        // OpenAI 兼容端点：base_url 原样用用户填的（**版本段由用户在地址里带**，
        // 官方默认也都带 `/v1` —— 代码不再硬拼，否则用户填了 …/v3 会被拼成
        // …/v3/v1/…，2026-10-22 用户报的 404）。
        // ⚠️ 必须用 `.chat()` 不能用 `.completion()` —— rig 0.44 的 OPENAI 方言
        //    `completion_route` 默认走 `/responses`（OpenAI 新 API），但 DeepSeek /
        //    Moonshot / 通义千问等兼容端点根本没有这个端点，会打到 404。
        //    `/chat/completions` 是所有兼容端点都支持的标准路径，流式逐 token。
        //
        // 方言先设、host 后覆盖：`with_dialect` 会把地址也换回那家的默认值，
        // 顺序反了用户手填的地址就被吞了。
        let mut cfg = openai::OpenAIConfig::new(key);
        if let Some(dialect) = caps::provider_dialect(&provider) {
            cfg = cfg.with_dialect(dialect);
        }
        cfg.with_base_url(&host).client().chat(&model_name).into()
    };
    Ok(model)
}

/// 让模型把「这条会话里用户说过的话」概括成一个短标题。
///
/// 只在 `threads::retitle_due` 判定该重估时调用（每几轮一次）—— 会话聊久了主题会偏，
/// 首条消息定的标题就不准了（用户 2026-10-18：「之后可以看情况更新标题」）。
/// ⚠️ 这是**额外的一次模型调用**（几百 token、几秒），所以：轮数门槛在 `threads` 那边，
///    失败也**不报给用户** —— 标题保持原样就行，不值得为它弹窗。
/// ⚠️ 返回的原文不洗（可能带引号 / 句号 / 换行）：洗的活归 `threads::retitle`。
pub async fn summarize_title(settings: &Settings, prompts: &[String]) -> Result<String> {
    let model = build_model(settings)?;
    let list = prompts
        .iter()
        .enumerate()
        .map(|(i, p)| format!("{}. {}", i + 1, one_line(p, 80)))
        .collect::<Vec<_>>()
        .join("\n");
    // 起标题**不值得思考**：明确要求别想。模型关不掉思考时 rig 会跳过这一项
    // （`OnUnsupported::Ignore`），请求照发。
    let no_think = GenerationOptions::default()
        .reasoning(Reasoning::Off)
        .on_unsupported(OnUnsupported::Ignore);
    let req = rig::completion::CompletionRequest::new(format!(
        "用户在这条会话里依次说过：\n{list}\n\n\
         用不超过 12 个字概括这段对话在做什么。\
         只输出标题本身：不要引号、不要句号、不要解释。"
    ))
    .preamble("你给工作台里的会话起标题，只输出一个短标题。")
    .temperature(0.0)
    .max_tokens(64u64)
    .options(no_think);
    let resp = model
        .call(req)
        .await
        .map_err(|e| anyhow::anyhow!("模型没回话：{}", errors::friendly(&e.to_string()).message))?;
    let text: String = resp
        .choice
        .iter()
        .filter_map(|c| match c {
            rig::completion::AssistantContent::Text(t) => Some(t.text.as_str()),
            _ => None,
        })
        .collect();
    if text.trim().is_empty() {
        bail!("模型没给标题");
    }
    Ok(text)
}

/// 一段话压成一行、最多 `max` 个字（起标题只喂摘要，别把整段需求塞进去）。
fn one_line(s: &str, max: usize) -> String {
    let joined = s
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let mut out = String::new();
    for (i, ch) in joined.chars().enumerate() {
        if i >= max {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

/// [`build_agent`] 的产出。
///
/// `wrap` 是**撞轮次上限时收尾**用的那一份：同一套 preamble、同一份思考强度，区别只有
/// 「一件工具都没挂」——模型看不到入口，只能把已经做过的写下来（见 [`prompts::WRAP_UP_AT_CAP`]，
/// 子代理那一路是同一个办法，见 [`subagent`]）。平时不发请求，建它只花一次结构体构造。
struct Built {
    agent: Agent,
    wrap: Agent,
    handles: Vec<McpHandle>,
}

/// 按同一套口径建一个 agent：preamble、思考强度、并行工具照 [`effort::Plan`]，`tools` 给什么用什么。
///
/// 一轮里**允许**并行发多个工具：以前这个字段我们从没下发过 ⇒ 能不能并行由服务端默认决定，
/// 模型在这条路上就养成了一轮只发一个的习惯，而一轮是一次模型往返，预算直接花在等待上
///（2026-11-04 实测：55 次调用摊在 50 轮里）。引擎本来就支持（一轮的状态机是
/// `ExecutingTools(Vec<PendingToolCall>)`），这里只是把话说明白给模型。
/// ⚠️ `parallel_tool_calls` 必须排在 `.options(…)` **之后**：`AgentBuilder::options` 是整体
///    替换（rig-agent builder.rs:278），先设的这一个字段会被思考强度那份抹掉。
/// ⚠️ 也**不是每家都吃**这个字段：见 [`caps::accepts_parallel_tool_calls`]（DeepSeek 那四家
///    会让我们在请求出门之前就整轮失败）。`provider` 传的是这次实际用的那一家。
fn make_agent(
    model: rig::DynModel<rig::operation::Completion>,
    preamble: String,
    tools: Vec<rig::tool::DynamicTool>,
    strength: &effort::Plan,
    provider: &str,
    turns: usize,
) -> Agent {
    let mut builder = AgentBuilder::new(model)
        .dynamic_tools(tools)
        .preamble(preamble)
        // ⚠️ `turns` 给的是**一段**的步数，不是总预算（`MAX_TURNS` 由 `run` 自己数）：rig 走满
        //    一段就把历史和没发出去的那条 prompt 原样交还，那是唯一能安全换上文的时刻
        //    （见 `compaction` 模块头）。总预算兜在每次请求的 `.max_turns(…)` 上。
        .default_max_turns(turns)
        // 无效工具调用（尤其把 `chart` 围栏误当工具）交给 hook 纠正重发，
        // 不再让一步幻觉废掉整轮 —— 见 `invalid_tool` 模块头。
        .add_hook(invalid_tool::RecoveryHook::default());
    if let Some(options) = strength.options.clone() {
        builder = builder.options(options);
    }
    if caps::accepts_parallel_tool_calls(provider) {
        builder = builder.parallel_tool_calls(true);
    }
    if let Some(extra) = strength.extra.clone() {
        return builder.additional_params(extra).build();
    }
    builder.build()
}

async fn build_agent(
    s: &Settings,
    identity: &AgentIdentity,
    workdir: Option<&Path>,
    access: local::Access,
    cloud_access: &cloud_access::CloudAccess,
    conn_name: &str,
    status: &std::sync::Arc<Status>,
    run_id: &str,
    thread_id: Option<&str>,
    im: Option<&std::sync::Arc<crate::im::ImState>>,
) -> Result<Built> {
    let model = build_model(s)?;

    // ── Projecty MCP **自动注入** ──
    // 内置助手必须开箱就能操作Projecty（用户的预期：「选内置助手就有工具」）。
    // 路径走全仓唯一出口 `clients::mcp_dest()`（各平台都是 ~/.projecty/bin/projecty-mcp）。
    // ⚠️ 用户自己配了（command 含 projecty-mcp，或 name = projecty）⇒ 尊重他的，不重复加。
    // ⚠️ 没装 MCP Adapter 也不怕：连不上只跳过（下面已有容错），整轮照跑 ——
    //    但**会在这一轮顶上留下一行「MCP 没连上」**，少一套工具这件事不许静默。
    let mut specs = effective_mcp_servers(&s.mcp_servers);
    drop_anonymous_projecty(&mut specs, &s.mcp_servers, identity);

    // ── 连 MCP servers，把它们的工具汇总 ──
    let mut tools: Vec<rig::tool::DynamicTool> = Vec::new();
    // ── 通用工具（读写文件 / 跑命令）── 锚定在**这次会话的工作目录**里。
    // ⚠️ 没有工作目录 ⇒ 一个都不给：没有根就无从划边界，宁可不给，
    //    也不能让它在 agentd 自己的目录里乱动（见 `local` 模块头）。
    if let Some(dir) = workdir {
        tools.extend(local::tools(
            dir,
            status.clone(),
            run_id,
            access,
            conn_name,
            thread_id,
            im,
            // 联网配置（`[assistant.web]`）：决定注册不注册 `web_search` / `web_fetch`。
            &s.web,
        ));
    }
    // ── MCP 连接**并行** ──
    // 每条 server 都要起子进程 + 走一遍 initialize 握手（本机 exa / projecty / office
    // 三条加起来实测约 1.3 秒）。原来 for 里逐条 `.await`，这段耗时**整段挡在模型
    // 开跑之前** —— 前端连着 SSE 却没有首字，等到模型开口、流帧早推完，用户看到
    // 「先空白、再整轮冒出来」。并行后这段压到最慢那一条的时间，首字来得更早。
    // 汇总按 specs 原顺序做（tools / notes 顺序稳定，系统提示不会因并发乱序）。
    let mut handles: Vec<McpHandle> = Vec::new();
    // ── 生图：某把 key 勾了生图模型 ⇒ 注册 `generate_image` + `edit_image`──
    //    有工作目录图存工作目录（agent 的文件工具够得着）；没有存会话调试目录。
    //    谁都没勾 ⇒ 不注册，工具集里就没有这件事（模型看不到入口）。
    //    改图跟生图共用一段配置 / 同一把 key —— 端点不支持会在工具里明确报错。
    if let Some(target) = image_gen::pick_target(s) {
        let scene = thread_id
            .map(str::to_owned)
            .unwrap_or_else(|| run_id.to_owned());
        tools.push(image_gen::tool(
            target.clone(),
            workdir.map(std::path::Path::to_path_buf),
            scene.clone(),
        ));
        tools.push(image_gen::edit_tool(
            target,
            workdir.map(std::path::Path::to_path_buf),
            scene,
        ));
    }
    // ── 生视频：`[assistant.video_gen]` 配了 ⇒ 注册 `generate_video` + `check_video`──
    //    异步任务制：提交要等一两分钟出片，超时把 video_id 交还模型、让它稍后查询。
    if let Some(target) = video_gen::pick_target(s) {
        let scene = thread_id
            .map(str::to_owned)
            .unwrap_or_else(|| run_id.to_owned());
        tools.push(video_gen::gen_tool(
            target.clone(),
            workdir.map(std::path::Path::to_path_buf),
            scene.clone(),
        ));
        tools.push(video_gen::check_tool(
            target,
            workdir.map(std::path::Path::to_path_buf),
            scene,
        ));
    }
    // 各条 server 自己报的使用说明（见 `connect_mcp_server`），拼成一段进系统提示。
    let mut mcp_notes = String::new();
    // 连不上的那些，一条一句 —— 界面上那一行读它（见下面 `set_run_mcp_errors`）。
    let mut mcp_failed: Vec<String> = Vec::new();
    // 先备好每条要连的 server（停用的跳过）+ 它的上报入口，再一次性并行连接。
    // ingest 必须在这里就算好并移进 future：它是 Vec，不能在借用里跨 await。
    let connecting: Vec<_> = specs
        .iter()
        .enumerate()
        .filter(|(_, spec)| !spec.disabled)
        .map(|(idx, spec)| {
            // 只有Projecty这一条拿到上报入口（判据与安全边界见 `is_projecty_server`）。内置助手起
            // 的这个子进程没有终端，`term` 给空串 —— 归属全靠 env 里的 connection / thread。
            // ⚠️ 少了这一段，界面右栏「动态」对内置助手永远是空的（2026-11-04 用户报）：
            //    事件是适配器自己 POST 回来的，它没入口就一声不吭。
            let ingest = if is_projecty_server(spec) {
                let mut v = status.ingest_env(conn_name, thread_id, "");
                // 内置助手已在 Rig 包装层（`mcp_setup::capped_mcp_tool`）做了云端写门阀；
                // 不让这条 MCP 再叠一层 companion 钩子，否则同一笔写会问两次人（docs/38）。
                // 外部 MCP 客户端（Cursor / ACP）的进程拿不到这个 env，照旧走钩子。
                v.push((
                    "PROJECTY_TOOL_POLICY_DISABLED".to_owned(),
                    "1".to_owned(),
                ));
                v
            } else {
                Vec::new()
            };
            // 工具门阀现场：只给Projecty自己那条 MCP（别的 server 不该弹我们的卡）。
            // ⚠️ 无人值守也拿 gate —— 云端写权限门阀（docs/36）在**执行前**就要判 allow/audit/deny，
            //    无人值守下的 audit 会就地转 deny（内部已有 is_unattended 检查，不会挂没人答的卡）。
            //    拆需求挂起（ask_decomposition）内部同样自带 is_unattended 检查。
            let gate = if is_projecty_server(spec) {
                Some(local::ToolCtx {
                    root: workdir.unwrap_or_else(|| std::path::Path::new("")).to_path_buf(),
                    status: status.clone(),
                    run_id: run_id.to_owned(),
                    conn: conn_name.to_owned(),
                    access,
                    cloud_access: cloud_access.clone(),
                    thread_id: thread_id.map(str::to_owned),
                    im: im.cloned(),
                })
            } else {
                None
            };
            async move {
                let res = connect_mcp_server(spec, identity, workdir, &ingest, gate).await;
                (idx, res)
            }
        })
        .collect();
    let connected = futures_util::future::join_all(connecting).await;
    // 按 specs 原顺序汇总，tools / notes 顺序稳定；失败照旧逐条记并跳过。
    for (idx, res) in connected {
        let spec = &specs[idx];
        match res {
            Ok((mut ts, notes, handle)) => {
                tools.append(&mut ts);
                mcp_notes.push_str(&notes);
                handles.push(handle);
            }
            // 一条连不上只跳过它：别的 server 可能好好的，整轮还能跑（只是少一套工具）。
            //
            // ⚠️ 但「少了这一套」不能只留在日志里（2026-11-04 用户：「内置 agent 根本不调用
            //    Projecty mcp 工具了，这是为什么」—— 那几天每一轮都在 WARN，界面上一切正常）：
            //    写进这一轮那条记录，轮次顶上画一行「MCP 没连上」，点开才是这句原文。
            Err(e) => {
                tracing::warn!(
                    server = ?spec.name,
                    command = ?spec.command,
                    url = ?spec.url,
                    error = %format!("{e:#}"),
                    "内置助手连这条 MCP server 失败，跳过"
                );
                // 原文本身就写了是哪条 server、要起什么命令、OS 报的是什么 —— 前面别再拼一遍。
                mcp_failed.push(format!("{e:#}"));
            }
        }
    }
    status.set_run_mcp_errors(conn_name, run_id, &mcp_failed);

    // ── 技能（渐进披露）+ 记忆 ──
    // 技能：提示里只放「名字 + 一句话」的紧凑清单，正文由模型用 `read_skill` 按需读 ——
    //       内置 5 条编译进二进制；用户级 `~/.projecty/skills/`、项目级
    //       `<workdir>/.projecty/skills/` 每次执行现扫 ⇒ 新加的技能下次执行就生效。
    // 记忆：`write_memory` 让模型把结论追加进这个连接的记忆文件（读入在 `run` 里）。
    // ⚠️ 这两个工具**无条件注册**（都不依赖工作目录）⇒「一个工具都没有」不再可达。
    let skills = std::sync::Arc::new(skills::scan(workdir).await);
    // 用户在技能中心拨过的开关：禁用的不进系统提示、`read_skill` 也找不到它。
    let active_skills: Vec<skills::Skill> = skills.iter().filter(|s| s.enabled).cloned().collect();
    let active_skills = std::sync::Arc::new(active_skills);
    tools.push(skills::read_skill_tool(active_skills.clone()));
    // 「能问人 + 认权限档」的那几件工具共用一个现场：`ask_user` / `write_skill` /
    // `write_memory`。没有工作目录时 root 是空路径（它们都不靠 root 定位，
    // 只有用户级技能的授权记忆键会用到）。
    let memory_access = memory::MemoryAccess {
        session: s.memory.session_enabled,
        connection: s.memory.connection_enabled,
    };
    let tool_ctx = local::ToolCtx {
        root: workdir
            .unwrap_or_else(|| std::path::Path::new(""))
            .to_path_buf(),
        status: status.clone(),
        run_id: run_id.to_owned(),
        conn: conn_name.to_owned(),
        access,
        cloud_access: cloud_access.clone(),
        thread_id: thread_id.map(str::to_owned),
        im: im.cloned(),
    };
    // `write_skill`：改已有技能（迭代，只许用户级/项目级、改前备份、写回覆盖）。
    // 需要 workdir 找项目级技能；用户级不需要 —— 传 `workdir` 即可（没有就 None）。
    tools.push(skills::write_skill_tool(
        tool_ctx.clone(),
        workdir.map(|p| p.to_path_buf()),
    ));
    // 两个范围都关掉时连工具都不注册：模型不会看到“能写记忆但写不进去”的假入口。
    if memory_access.any() {
        tools.push(memory::write_memory_tool(tool_ctx.clone(), memory_access));
        tools.push(memory::read_memory_tool(tool_ctx.clone(), memory_access));
        tools.push(memory::organize_memory_tool(
            tool_ctx.clone(),
            memory_access,
        ));
    }
    tools.push(skills::create_skill_tool(
        tool_ctx.clone(),
        workdir.map(|p| p.to_path_buf()),
    ));

    // ── 只读搜索子代理（`search_agent`）──
    // 只有**给了工作目录**才给：它整套意义就是「在这个目录里翻文件」，没有根就无从划边界
    // （跟上面 `local::tools` 同一条边界）。权限档跟着这次执行走，不另开一档。
    if workdir.is_some() {
        tools.push(subagent::tool(
            tool_ctx.clone(),
            std::sync::Arc::new(s.clone()),
        ));
    }

    // ── human-in-the-loop：`ask_user` —— 开工前澄清「这一轮要执行的任务」的上下文，
    //    不是普通提问通道、也不是收尾问卷（判据只在 `prompts.rs`，别在这儿另立一套）。
    // ⚠️ **只在工作台有人看时注册**：无人值守（定时任务/自动执行）没人会答，给了也是
    //    白挂一张卡——跟 `schedule_tools` 同一条边界（没人看的工具不注册）。
    if !status.is_unattended(run_id) {
        tools.push(ask::tool(tool_ctx));
    }

    // 群机器人会话（`im-` 开头）追加处境说明；工作台 / 定时任务不加。
    let im_note = match thread_id {
        Some(t) if t.starts_with("im-") => prompts::IM_CHAT_NOTE,
        _ => "",
    };
    // 「到点自动跑」这一轮**不能**给「用户说要周期执行就建一条任务」那条铁律 ——
    // 它这一轮的输入本来就带着调度描述（任务标题「每 30 分钟汇报 X」），照着建必错
    // （2026-10-28 用户报：定时任务里模型反复回「我建不了，你手动加一条」）。
    // 判据跟 `schedule_tools::tools` 同一个：无人值守 = 没给 `schedule_*`。
    let run_note = if status.is_unattended(run_id) {
        prompts::AUTO_RUN_NOTE
    } else {
        prompts::SCHEDULE_HINT
    };
    // 本次会话的**调试目录** —— 一个固定位置的家，见 `scratch` 模块头。
    // 只在给了文件工具的那一路建：没有工作目录 ⇒ 读写和命令工具一个都不给，也就没东西往里写。
    // 建不出来（临时盘真出问题）就不把地址写进提示 —— 不能让模型照着一条不存在的路径写。
    let scratch = workdir.and_then(|_dir| {
        let dir = crate::scratch::session_dir(thread_id.unwrap_or(run_id));
        match std::fs::create_dir_all(&dir) {
            Ok(()) => Some(dir),
            Err(e) => {
                tracing::warn!(path = %dir.display(), error = %e, "调试目录建不出来，本轮不告诉模型这个位置");
                None
            }
        }
    });
    let ctx = context_note(
        workdir,
        scratch.as_deref(),
        specs.iter().any(is_office_server),
    );
    // 「回复里可以画图」给**桌面工作台**和**群聊**：
    //   · 桌面 —— `ui-app/src/lib/chart.ts` + `Chart.svelte` 画成真图；
    //   · 群聊 —— IM 出站口 `im::chart_text::to_plain` 把围栏翻成「· 标签 数值」的文字表格
    //     （2026-10-29 加的：三家 IM 的图片消息都要先上传 `media_id`，钉钉更只认公网
    //      `photoURL`，本地桌面应用发不了图 —— 详见 `chart_text` 顶部）。
    // 无人值守**不给**：那条路的结果还会走邮件 / 站内通知 / webhook，那几处不经过
    // `to_plain`，围栏只会显示成一坨 JSON（见 `prompts::CHART_HINT`）。
    let chart_note = if status.is_unattended(run_id) {
        ""
    } else {
        prompts::CHART_HINT
    };
    let preamble = format!(
        "{}\n\n{}{chart_note}{im_note}{run_note}{mcp_notes}{ctx}",
        prompts::PREAMBLE,
        skills::discover_text(&active_skills)
    );
    // 思考强度：界面档位 → 各家字段。没配就一个字都不发（走厂家默认）。
    // 两处出口二选一：有方言的交给 rig 的跨家映射，没有的（通义 / 自建网关）走
    // `additional_params` 原样并进请求体。
    let provider = caps::effective_provider(s).unwrap_or_default();
    let strength = effort::plan(
        &provider,
        &caps::effective_model(s),
        effort::level_from(s.reasoning_effort.as_deref()),
    );
    let wrap_model = model.clone();
    let agent = make_agent(
        model,
        preamble.clone(),
        tools,
        &strength,
        &provider,
        compaction::SEGMENT_START,
    );
    // 撞顶收尾那一份：同一张 preamble，工具一件不挂、只给一步。子代理那一路也是这么收的
    //（见 [`subagent::search`] 里 `Drain::Failed(PromptError::MaxTurns { .. })` 那一支）。
    let wrap = make_agent(wrap_model, preamble, Vec::new(), &strength, &provider, 1);
    Ok(Built {
        agent,
        wrap,
        handles,
    })
}

/// 系统提示末尾的「环境说明」：本次会话的工作目录 + 调试目录 + Office 工具怎么用。
///
/// 这三样模型**猜不出来**，猜错的代价还很直接 —— 2026-10-27 用户报
/// 「让 agent 改一份 word，它好像不太会用工具」，四条报错全在这里：
///   ① 它把路径自己拼成 `<工作目录>/文件名.docx`（丢掉子目录）⇒ `File not found`；
///   ② OfficeCLI 的工具说明要求先跑 `load_skill word`，它却调了我们自己的 `read_skill`；
///   ③ 批量改动用 `batch` 时往 stdin 里喂 JSON ⇒ MCP 下 stdin 是 JSON-RPC 通道，必失败；
///   ④ 参数写错就换一句再试，不先 `help <命令>` 看签名。
/// 调试目录那条是 2026-11-06 补的：它自己起名字往 `$TMPDIR` 里撒，一次自测留一个目录，
/// 下一轮读到旧截图当成现状重新「验证」一遍（真实数据里有三条这样的会话）。
/// 项目约定文件：从工作目录往上找最近的一份 `AGENTS.md`，注入系统提示当规矩。
///
/// 为什么只读最近一份就停（2026-11-16 用户拍板）：行业里嵌套 AGENTS.md 是「离被改文件最近的生效」，
/// 但我们按**会话工作目录**定位、不是按每个文件定位，往上叠多层只会把规矩搅成一锅。要分层再说。
/// 用户当面那句话优先级最高（AGENTS.md 标准的通行口径），注入文案里写清。
///
/// 太大不整份塞：`AGENTS_MD_MAX` 之外的截断，并告诉模型完整版在哪、需要更多自己读 ——
/// 一份几万字的规范不该每轮都占着上下文。读不出来 / 空白文件 ⇒ 一句都不注入。
const AGENTS_MD_MAX: usize = 12_000;

fn agents_md_note(workdir: Option<&Path>) -> String {
    let Some(workdir) = workdir else {
        return String::new();
    };
    let Some(path) = workdir
        .ancestors()
        .map(|dir| dir.join("AGENTS.md"))
        .find(|p| p.is_file())
    else {
        return String::new();
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "项目约定文件读不出来，本轮不注入");
            return String::new();
        }
    };
    let text = text.trim();
    if text.is_empty() {
        return String::new();
    }

    let full = path.display();
    let count = text.chars().count();
    if count > AGENTS_MD_MAX {
        let clipped: String = text.chars().take(AGENTS_MD_MAX).collect();
        let rest = count - AGENTS_MD_MAX;
        format!(
            "\n\n## 项目约定（AGENTS.md）\n`{full}` 写了这个项目的规矩：除用户这句话明确要求的外，照它办。\n{clipped}\n（还有 {rest} 个字符没收录，完整版在 `{full}`，需要更多规矩时自己读。）"
        )
    } else {
        format!(
            "\n\n## 项目约定（AGENTS.md）\n`{full}` 写了这个项目的规矩：除用户这句话明确要求的外，照它办。\n{text}"
        )
    }
}

fn context_note(workdir: Option<&Path>, scratch: Option<&Path>, has_office: bool) -> String {
    let mut out = String::new();
    if let Some(dir) = workdir {
        out.push_str(&format!(
            "\n\n本次会话的工作目录是 `{}`。所有相对路径都相对它 —— 文件工具和 officecli 都认这个根，\
             直接用相对路径就行，**别自己拼绝对路径**。",
            dir.display()
        ));
    }
    if let Some(dir) = scratch {
        out.push_str(&format!(
            "\n\n本次会话的**调试目录**是 `{}`：调试、自测产生的一次性东西（截图、脚本、日志、\
             无头浏览器的 profile）默认写这里，**别随手写进用户的项目**（那会把他的 `git status` 弄脏）。\
             例外：项目自己的约定明确给一次性产物指定了去处、且声明不入库（README / contributing \
             这类写明「放哪、不进版本库」），照项目的办 —— 说得含糊就仍走调试目录。\
             这个目录 7 天没再写就会被清掉，也不是给产物安家 —— 他要留档的东西仍然写项目里。",
            dir.display()
        ));
    }
    if has_office {
        out.push_str(
            "\n\n改 Office 文档（docx / xlsx / pptx）用 `officecli` 工具：动手前先跑它的 \
             `load_skill word|excel|pptx` 拿该格式的规矩 —— 那是 officecli 的一条命令，\
             **不是** `read_skill`；批量改动用 `batch --commands '<json>'`，别往 stdin 里喂\
             （MCP 下 stdin 是协议通道）；它报参数错误时先 `help <命令>` 看签名，别换一句反复试。",
        );
    }
    out.push_str(&agents_md_note(workdir));
    out
}

/// 跑一轮内置 agent，把过程实时推进 `Status`（界面左栏的 AI 输出）。
///
/// - `run_id`：这次执行在 `Status` 里的身份（`push_live` / 执行记录靠它）。
/// - `on_line`：每翻译出一行 stream-json 就回调一次 —— `runner` 靠它把「原文」也存进
///   执行记录的 `stdout`（跟外部 CLI 那一路的 `RAW_KEEP` 一个待遇）。
///
/// 工具有几个决定它能不能「动手」：一个都没有 ⇒ Rig 只走「问 → 答」一圈，界面也提示
/// 「现在只能回答问题」；接上了 ⇒ 走完整 agent loop（调工具 → 回填 → 下一轮）。
/// 「等模型」阶段 + 瀑布图开一根「模型」条：**所有**要发模型请求的入口都走这一个，
/// 别在某个分支自己另调 `set_phase("model")` —— 漏一处，瀑布图就少一根条。
///
/// 每根「模型」条的结束点：
/// - 正常：`CompletionCall`（rig 每次调用报一笔用量）⇒ [`Status::trace_model_end`]；
/// - 失败转重试：先 `trace_model_end(failed=true)`，再开一根 `retry` 条；
/// - 都没走到（整轮失败 / 停止）：`finish_run` 兜底关掉并按 run 成败标色。
fn phase_model(status: &Arc<Status>, run_id: &str) {
    status.set_phase(run_id, "model");
    status.trace_begin(run_id, "model", "");
}

pub async fn run(
    input: RunInput,
    status: &Arc<Status>,
    run_id: &str,
    // 这一轮的真实用量，**边跑边记**：成功时 `RunOutcome` 带的是同一份；
    // 中途失败 / 被停止时也靠它把已经花掉的 token 落进记录（尾部报错会丢掉返回值）。
    usage: &Arc<std::sync::Mutex<TokenCounts>>,
    on_line: impl Fn(&str),
) -> Result<RunOutcome> {
    // ⚠️ 第一件事就是定窗口：所有预算（上文、记忆注入）都从它算。
    //    用户没给这个模型填窗口 ⇒ 这一轮直接失败，报一句「去哪填」，
    //    绝不拿猜出来的数去跑（2026-11-02 用户：「一切以用户填写的为准」）。
    let window = context_window_of(&input.settings)?;
    let Built {
        agent,
        wrap,
        handles: _mcp_handles,
    } = build_agent(
        &input.settings,
        &input.identity,
        input.workdir.as_deref(),
        input.access,
        &input.cloud_access,
        &input.conn_name,
        status,
        run_id,
        input.thread_id.as_deref(),
        input.im.as_ref(),
    )
    .await?;

    // 这一轮的起点（右栏「动态」按它把调用切成一轮一条）。CLI 那一路在 `runner` / 终端回车时标，
    // 内置助手过去没有对应的一拍 ⇒ 整条会话的调用全挤在同一个窗口里。
    // ⚠️ 放在 MCP 连接**之后**：连不上就整轮报错，不该在动态里凭空多出一个空轮次盖住上一轮。
    if let Some(t) = input.thread_id.as_deref() {
        status.mark_turn(t, &crate::status::now());
    }

    // 工作目录既进系统提示（模型得知道「我在哪」），也是 `local` 那套通用工具的根。
    let dir_note = input
        .workdir
        .as_ref()
        .map(|d| format!("（我在 {} 这个目录里干活）", d.display()))
        .unwrap_or_default();
    // ── 记忆（会话层 + 连接层）：执行前读进来，跟「上文」一个待遇 ──
    // 执行中要攒记忆，模型用 `write_memory` 工具（见 `assistant::memory`）。
    let mut head = String::new();
    let memory_access = memory::MemoryAccess {
        session: input.settings.memory.session_enabled,
        connection: input.settings.memory.connection_enabled,
    };
    if let Some(mem) = memory::load_for_run(
        &input.conn_name,
        input.thread_id.as_deref(),
        window,
        memory_access,
    )
    .await
    {
        head.push_str("记忆（助手以前攒下的经验，按下面的范围使用）：\n");
        head.push_str(&mem);
        head.push_str("\n\n");
    }
    head.push_str(&dir_note);
    let prompt = format!("{head}{}", input.prompt);

    let mut parser = Parser::new();
    let mut tool_calls = 0usize;
    let mut max_turns_hit = false;
    // 撞顶是哪一道闸撞的：false = 步数（`MAX_TURNS`），true = 本轮 token 预算
    // （`RUN_TOKEN_BUDGET`）。两者走**同一条**软着陆，只有说给用户的话不一样 ——
    // 「步数用完了」和「钱花到预算了」是两件事，别混成一句（2026-11-14）。
    let mut capped_by_budget = false;
    // 撞顶那一次交回来的（已经走过的历史, 那批还没发出去的工具结果）。只有 `max_turns_hit`
    // 时才有；收尾那一次就发它们 + 那句要求，不重跑任何工具 —— 那是历史，不是重新执行。
    let mut wrap_open: Option<(Vec<Message>, Message)> = None;
    let mut stalled = false;
    let mut input_tokens = 0u64;
    let mut output_tokens = 0u64;
    let mut cached_input_tokens = 0u64;
    let mut peak_input_tokens = 0u64;
    // **最近发出去的那次请求**吃了多少输入（压过一次就得归零重测，见段界那一拍）。
    let mut last_input = 0u64;
    let mut stall = stall::StallGuard::new();
    // ── 段式续跑（见 `compaction` 模块头「两个触发点」的第二处）──────
    // 一次执行不是一口气跑满 `MAX_TURNS` 步：一段一段走，段界上才动上文。
    // `turns_used` = 这次执行**累计**走了几步（总预算靠它数，rig 只数自己那一段）；
    // `seg_calls` / `seg_peak_at_start` 用来量「每步涨多少」，段长从这里算出来。
    let mut turns_used = 0usize;
    let mut seg_calls = 0usize;
    let mut seg_peak_at_start = 0u64;
    // 这次执行里压出来的最新那一份摘要（只活在这儿；会话上那份是起跑前压的，不动它）。
    let mut run_folded: Option<compaction::Folded> = None;
    // 这一段「怎么开」：`AgentRunner` 自己拿着 prompt / 历史 / 步数预算。
    // ⚠️ 不只是一次性的构造参数：**重试要按同一份请求再开一条流**（见 `retry` 模块头），
    //    所以它得活在流外面，换段 / 重试都从这里 clone 一份 `.stream()`。
    // 这一段要发的那条 prompt / 这一段手头的历史：`seg` 内部把它们拿着、外面取不回来，
    // 而「模型说上文超长」时得按原样重开一条流（见下面那道救援）⇒ 各留一份。
    let mut carry = build_message(&prompt, &input.images);
    let mut carry_history: Vec<Message> = Vec::new();
    let mut seg = agent
        .prompt(carry.clone())
        .max_turns(compaction::SEGMENT_START);
    // 超长救援只做一次：折完还塞不进去就是压不动，照实报，别拿模型调用白转第二圈。
    let mut overflow_rescued = false;
    // 这条流**已经吐出过东西没有**：吐过就不再重开这一段（工具副作用不能重跑一遍）。
    let mut emitted = false;
    // 这一段已经重试了几次（换段清零）。
    let mut retries = 0u32;
    // 出 while 之后要换一条流：`None` = 这条流是自然走完的；`Some(wait)` = 先等这么久再开。
    // 段界换段是 `Some(0s)`，重试是 `Some(退避时间)`。
    // ⚠️ `stream` **不能**在 `while let Some(item) = stream.next()` 的循环体里重新赋值：
    //    那句法里 `stream` 的可变借用贯穿整个循环体。所以循环体里只写这个标记，出了 while 再换流。
    let mut reopen: Option<Duration> = None;
    // ── 「这一轮到底答了没有」────────
    // 只有 `FinalResponse` 那一站说得上话：末轮**一个正文都没有**（全是思考）时置真，
    // 跑完带同一份转录续问一次（见下面 `nudged`）。
    // 撞轮次上限 / 原地打转那两条路自己会留一句正文，不算「没答」。
    let mut no_answer_turn;
    let mut transcript: Vec<Message> = Vec::new();
    let mut nudged = false;

    // 诊断面板看的是**真实阶段**：从这一刻起在等模型（拿流 / prefill / 首字）。
    phase_model(status, run_id);
    let mut stream = seg.clone().stream();
    // 流的静默守卫：等模型说话超过 3 分钟没有任何数据 ⇒ 当成超时（可重试）；
    // 工具执行期间不计时 —— 那时候流里本来就没有东西（见 `retry::Idle`）。
    let mut idle = retry::Idle::default();
    // ── 流间隔观测 ──
    // 「回复卡住 → 过一会儿一股脑出来」有两个候选来源：模型/网络真的停了（TCP 上
    // 一段时间没数据），或者事件一直在到、只是界面没画（工具参数增量被 `_ => {}`
    // 吞掉那一类）。这里给**每一个**流事件（含被丢弃的 Arguments 增量）记到达时间：
    // 相邻两个之间隔太久就写日志。日志里有长间隔 = 停顿在模型/网络侧；查不到长间隔
    // 而界面照样卡 = 停顿在展示层。工具执行期间不算（那时流里本来就没东西）。
    let mut last_stream_at = Instant::now();
    loop {
        no_answer_turn = false;
        while let Some(item) = idle.next(&mut stream).await {
            let item = match item {
                Ok(i) => {
                    emitted = true;
                    i
                }
                Err(e) => {
                    // ── 段界：这一段走完了，rig 把「已经走过的历史」和「那条还没发出去的
                    //    prompt」原样交还（`PromptError::MaxTurns`）。这是**唯一**一个能安全
                    //    换上文的时刻 —— 往历史中间插一刀会把「工具调用 / 它的返回」切断。
                    //    总预算（`MAX_TURNS`）还没用完 ⇒ 在这儿看一眼上下文：撞线就折一次摘要，
                    //    没撞线就带着原文接着走下一步。用完了才是老那条软着陆（不是失败，
                    //    是「干到一半被预算拦下」，见下面那句人话）。
                    if let PromptError::MaxTurns {
                        chat_history,
                        prompt: pending,
                        ..
                    } = &e
                    {
                        turns_used += seg_calls.max(1);
                        let limit = compaction::threshold(window);
                        // 现在有多满：**认模型报回来的那个真数**，而且认**最近发出去的那次**
                        // （不是这一轮的峰值 —— 中途压过一次之后，峰值说的就不是「现在有多满」了）；
                        // 一次都没报过才用估算。跟界面上那条进度同一个口径（`ContextUsage`）。
                        let mut used = if last_input > 0 {
                            last_input as usize
                        } else {
                            compaction::estimate_messages(chat_history)
                        };
                        // 两道闸管两件不同的事：步数管**决策次数**（模型一小步一小步磨），
                        // token 预算管**钱**（一步读进大文件，上下文巨大）。任何一道撞上都
                        // 走同一条软着陆（收尾给结论），只是说给用户的话不一样 —— 只留一道，
                        // 就有一种失控方式没人管（2026-11-14 用户拍板两道都留）。
                        let hit_budget = over_token_budget(input_tokens, output_tokens);
                        if turns_used >= MAX_TURNS || hit_budget {
                            max_turns_hit = true;
                            capped_by_budget = hit_budget;
                            // 上限本身不产结论：把这一轮已经走过的历史**和那批还没发出去的工具
                            // 结果**一起留下，出了循环再要一次收尾（见下面「撞顶收尾」）。
                            wrap_open = Some((chat_history.clone(), pending.clone()));
                            // ⚠️ 两种撞顶说的话必须分开：撞 token 时还喊「步数用完了」是假话，
                            //    用户会以为是模型磨蹭，实际是自己这一步把上下文撑爆了。
                            let why = if hit_budget {
                                format!(
                                    "这一轮已经花掉约 {} token（预算 {}），我先把做过的和还剩的理清楚再说。",
                                    human_tokens(input_tokens + output_tokens),
                                    human_tokens(RUN_TOKEN_BUDGET)
                                )
                            } else {
                                "这一轮的步数用完了，我先把做过的和还剩的理清楚再说。".to_owned()
                            };
                            status.push_live_line(run_id, LiveLine::new(KIND_THINK, why));
                            break;
                        }
                        // 要压的时候单独标一个阶段：摘要本身也是一次模型调用（几秒）。
                        let compacting = used >= limit;
                        if compacting {
                            status.begin_compaction(run_id);
                            status.trace_begin(run_id, "compact", "上下文压缩");
                        }
                        let folded = if compacting {
                            match compaction::fold_run(
                                chat_history,
                                run_folded.as_ref().map(|f| f.summary.as_str()),
                                &input.ask,
                                &input.settings,
                                window,
                            )
                            .await
                            {
                                Ok(v) => v,
                                // ⚠️ 摘要那一次没成 ⇒ **停在这里，报真实原因**（`bail` 出去由
                                //    runner 落一条失败记录）：绝不「把历史砍短再发一次」——
                                //    那正是 2026-11-03 拆掉的掩盖式兜底。
                                Err(err) => {
                                    let msg = format!("{err:#}");
                                    tracing::warn!(
                                        run = %run_id,
                                        error = %msg,
                                        window,
                                        "内置 agent 轮内压缩没成 —— 这一轮就此停下"
                                    );
                                    bail!("{msg}");
                                }
                            }
                        } else {
                            None
                        };
                        if compacting {
                            // 压完就回到「等模型」：下一段请求马上要发出去。
                            status.trace_end_kind(run_id, "compact");
                            phase_model(status, run_id);
                        }
                        let history = match folded {
                            Some(r) => {
                                // 摘要也是一次真实模型调用 —— 它的用量并进这一轮，别让
                                // 「真实消耗」漏掉压缩这几笔。
                                let compact_usage = r.folded.usage;
                                input_tokens += compact_usage.input;
                                output_tokens += compact_usage.output;
                                cached_input_tokens += compact_usage.cached;
                                if let Ok(mut g) = usage.lock() {
                                    g.add(compact_usage);
                                }
                                tracing::info!(
                                    run = %run_id,
                                    folded = r.folded.turns,
                                    used,
                                    window,
                                    "这一轮中途把走过的步骤压成了摘要"
                                );
                                // 流里留一条阶段边界（界面另外会从记录上那一格再认一次）：
                                // 界面画成一条横栏，压完直接摊开这份 `text` 摘要。
                                // ⚠️ 不用 `KIND_THINK`：思考是过程行，跑完要被整段折叠收起来；
                                //    压缩是「这一轮的上文被重写过」，得一直看得见。
                                status.push_live_line(
                                    run_id,
                                    LiveLine::new(KIND_COMPACT, r.folded.summary.clone()),
                                );
                                // 压完多大只能先估算：下一次真报数才认得准（`used` 只用来定段长）。
                                used = compaction::estimate_messages(&r.history);
                                // ⚠️ 压过一道 ⇒ 之前那个数说的不再是「现在有多满」：归零重测。
                                //    记录上那一格（界面占用条读的）要的是**最后一次发出去**多大。
                                peak_input_tokens = 0;
                                last_input = 0;
                                run_folded = Some(r.folded);
                                r.history
                            }
                            // 没撞线（或只剩尾巴，压也压不出空间）⇒ 原样带着，一个字不改。
                            None => chat_history.clone(),
                        };
                        // 每步涨多少 = 这一段里「最近那次请求」涨了多少 ÷ 走了几步。
                        // 基线是 0（这一段没报过数，或刚压过一道）⇒ 当没测出来，先用起步段长。
                        let growth = if seg_calls > 0
                            && seg_peak_at_start > 0
                            && last_input > seg_peak_at_start
                        {
                            Some(((last_input - seg_peak_at_start) as usize) / seg_calls)
                        } else {
                            None
                        };
                        let next = compaction::next_segment(used, limit, growth)
                            .min(MAX_TURNS - turns_used)
                            .max(1);
                        // 插话：段界是**唯一**能安全换上文的时刻 —— 把用户执行中说的话
                        // 取出来追加到这条没发出去的 prompt 尾巴上（`wrap_ask` 同款手法，
                        // 不切断工具调用/结果配对）。当前工具动作做完才生效，不打断。
                        let steers = status.drain_steers(&input.conn_name, run_id);
                        let pending = if steers.is_empty() {
                            pending.clone()
                        } else {
                            wrap_ask(pending.clone(), &steer_note(&steers))
                        };
                        // 下一段怎么开：带上（可能刚压过的）上文 + 那条还没发出去的 prompt + 给几步。
                        // 段界是新的开始：段计数与重试计数都清零（上一段的账不该带到下一段）。
                        carry = pending.clone();
                        carry_history = history.clone();
                        seg = agent
                            .prompt(carry.clone())
                            .history(history)
                            .max_turns(next);
                        seg_calls = 0;
                        seg_peak_at_start = last_input;
                        retries = 0;
                        reopen = Some(Duration::ZERO);
                        break;
                    }
                    // ── 模型 / API 出错：先看值不值得**原样再发一次** ──────────────
                    // 限流 / 5xx / 超时 / 连接被掐断（见 `retry` 模块头）：等一会儿再发，
                    // 这一轮不至于因为对方抽风两秒就整轮失败。
                    // ⚠️ 只在这一段**一个字都没吐**时才重开：吐过正文 / 跑过工具之后再来一遍，
                    //    等于把副作用做第二遍、界面上的过程也重复一遍 —— 那种失败照实报。
                    if !emitted && !status.stop_requested(run_id) {
                        if let Some((wait, note)) = retry::plan(&e, retries + 1) {
                            retries += 1;
                            tracing::warn!(
                                run = %run_id,
                                retry = retries,
                                wait_secs = wait.as_secs(),
                                error = %e,
                                "内置 agent 调用模型失败 —— 按退避重试同一份请求"
                            );
                            // 瞬时「重试中」信号：只活在 SSE 里、不落盘（见 KIND_RETRYING）。
                            status.push_live_line(run_id, LiveLine::new(KIND_RETRYING, note));
                            // 这根「模型」条是败的（没等到用量）⇒ 标红，跟着一根退避条。
                            status.trace_model_end(run_id, None, true);
                            status.trace_begin(
                                run_id,
                                "retry",
                                format!("退避 {}s", wait.as_secs()),
                            );
                            reopen = Some(wait);
                            break;
                        }
                    }
                    // ── 上下文超长：模型那头已经明说「塞不进去」─────────────────────
                    // 段长是按「每步涨多少」估出来的（见 `compaction::next_segment`），一步读进个
                    // 大文件就能把估出来的余量一口吞掉 —— 那种暴涨根本等不到段界那一道判据
                    //（请求在发出前就被服务商打回）。所以这里补第三道兜底：把历史折一次摘要，
                    // 然后按原样（折叠后的历史 + 那条还没发出去的 prompt）重发。
                    //
                    // ⚠️⚠️ 已知的诚实代价：折的只是 `carry_history`（**段起点**快照）。rig 的
                    //    FinalResponse 是整段最后一个事件，中途报超长时流已死，**本段已完成的
                    //    步骤拿不回来** ⇒ 折叠后的上文缺了段内进展，模型会重新规划、**可能重跑
                    //    已执行过的工具**（重复命令 = 真实副作用）。`seg_calls > 1` 时在压缩行里
                    //    明说这一点，别让用户看着它重复干活以为是正常流程。段界压缩用的是 rig
                    //    检查点交还的新鲜历史，救援位置没有对应物 —— 这是 rig 错误路径不吐
                    //    history 的库限制；根治要从流事件累积段内消息（待办）。
                    // ⚠️ 只救一次（`overflow_rescued`）：折完还超 ⇒ 连尾巴都塞不进去，照实报。
                    // ⚠️ 没东西可折（`fold_run` 回 `None`）不硬救 —— 白烧一次模型调用还是一样超。
                    // ⚠️ 重发**按定义**不是重试（`retry` 模块头）：这是换了一份请求，不是同一份原样重发。
                    if !overflow_rescued
                        && !status.stop_requested(run_id)
                        && errors::prompt_is_too_long(&e)
                    {
                        overflow_rescued = true;
                        // 报超长的那次模型调用是败的（标红）⇒ 接一根压缩条（救援也是真调用）。
                        status.trace_model_end(run_id, None, true);
                        status.begin_compaction(run_id);
                        status.trace_begin(run_id, "compact", "超长救援压缩");
                        let rescued = compaction::fold_run(
                            &carry_history,
                            run_folded.as_ref().map(|f| f.summary.as_str()),
                            &input.ask,
                            &input.settings,
                            window,
                        )
                        .await;
                        // 压缩结束（成 / 败都关）：成了的话下一段从「等模型」重新开条。
                        status.trace_end_kind(run_id, "compact");
                        match rescued {
                            Ok(Some(r)) => {
                                // 摘要也是一次真实模型调用 —— 用量并进这一轮，别漏账。
                                let compact_usage = r.folded.usage;
                                input_tokens += compact_usage.input;
                                output_tokens += compact_usage.output;
                                cached_input_tokens += compact_usage.cached;
                                if let Ok(mut g) = usage.lock() {
                                    g.add(compact_usage);
                                }
                                turns_used += seg_calls.max(1);
                                tracing::warn!(
                                    run = %run_id,
                                    folded = r.folded.turns,
                                    window,
                                    "模型报上文超长 —— 把这一轮走过的步骤折了一次摘要，原样重发"
                                );
                                // 段内已经走过步 ⇒ 它们的上文没进折叠（见上面那段诚实代价），
                                // 明说「可能重做」，别让用户看着重复的工具调用以为是正常流程。
                                let redo_note = (seg_calls > 1).then(|| {
                                    format!(
                                        "\n\n（超长发生前这一段已走过 {n} 步，它们的上下文没能进摘要 \
                                         —— 接下来可能出现重复的工具调用，属救援的已知代价，不是卡住了。）",
                                        n = seg_calls - 1
                                    )
                                });
                                status.push_live_line(
                                    run_id,
                                    LiveLine::new(
                                        KIND_COMPACT,
                                        format!("{}{}", r.folded.summary, redo_note.unwrap_or_default()),
                                    ),
                                );
                                // 压过一道 ⇒ 「现在有多满」那个数得重新测（跟段界同一口径）。
                                peak_input_tokens = 0;
                                last_input = 0;
                                run_folded = Some(r.folded);
                                carry_history = r.history;
                                seg = agent
                                    .prompt(carry.clone())
                                    .history(carry_history.clone())
                                    .max_turns(compaction::SEGMENT_START);
                                seg_calls = 0;
                                seg_peak_at_start = 0;
                                retries = 0;
                                reopen = Some(Duration::ZERO);
                                break;
                            }
                            Ok(None) => tracing::warn!(
                                run = %run_id,
                                "报的是上文超长，但这一段没有可折的步骤 —— 照实报错"
                            ),
                            Err(err) => tracing::warn!(
                                run = %run_id,
                                error = %format!("{err:#}"),
                                "超长救援那一次压缩没成 —— 照实报原始错误"
                            ),
                        }
                    }
                    // 模型/API 出错：别静默吞掉 —— 界面左栏得看到一句「为什么停了」。
                    //
                    // ⚠️ 给用户看的是**人话**（`errors::friendly_prompt_error`），原始错误只进日志。
                    //    这里以前直接把 rig 的 Display 甩出去，额度用完时弹窗里是一整段
                    //    `ProviderResponseError: status 402 … {"error":{…}}`（2026-10-31 用户报）。
                    let friendly = errors::friendly_prompt_error(&e);
                    tracing::warn!(
                        run = %run_id,
                        error = %e,
                        detail = friendly.detail.as_deref().unwrap_or(""),
                        "内置 agent 调用模型失败"
                    );
                    // 原始错误只进 stdout（排查 / 老日志反解析）；渲染行的 err 由 runner
                    // 的失败出口统一落，这里再推一条就是双写（2026-11-16 治理）。
                    record_error_stdout(&friendly.message, &on_line);
                    // 这轮就此失败：那根开着的「模型」条标红（finish_run 也会兜底，这里先关
                    // 是让失败原因和红条在同一拍出现，别等收尾）。
                    status.trace_model_end(run_id, None, true);
                    bail!("{}", friendly.message);
                }
            };
            // ── 流间隔观测（见上面变量处的说明）───────────────────────────
            // 工具执行期间（ToolCall 已发、ToolResult 未回）流里本来就没东西，那段间隔
            // 是工具在干活，不算停顿；其余任何事件之间隔太久都值得记一笔。
            let now = Instant::now();
            let gap = now.duration_since(last_stream_at);
            last_stream_at = now;
            if gap >= Duration::from_secs(3) && idle.tools_running() == 0 {
                tracing::warn!(
                    run = %run_id,
                    gap_ms = gap.as_millis() as u64,
                    kind = stream_gap_kind(&item),
                    "流事件间隔偏长 —— 停顿发生在模型/网络侧（本地拿到事件就转发，不攒批）"
                );
            }
            match item {
                // ── 正文 / 思考的逐字增量 ──
                // 译成 Gemini 那份「message + delta」形状：Parser 会把同一句话的碎片接成一行。
                MultiTurnStreamItem::StreamAssistantItem(Item::Event(StreamEvent::Text {
                    text,
                    ..
                })) => {
                    let line =
                        json!({"type":"message","role":"assistant","content": text,"delta": true})
                            .to_string();
                    feed_line(&mut parser, status, run_id, &line, &on_line);
                }
                MultiTurnStreamItem::StreamAssistantItem(Item::Event(StreamEvent::Reasoning {
                    text,
                    ..
                })) => {
                    let line = json!({"type":"reasoning","text": text}).to_string();
                    feed_line(&mut parser, status, run_id, &line, &on_line);
                }
                // ── 工具调用 / 结果（现在没有工具 ⇒ 走不到；先译好，接上 MCP 就能用）──
                MultiTurnStreamItem::ToolCall { tool_call } => {
                    tool_calls += 1;
                    idle.tool_call();
                    status.set_phase(run_id, "tool");
                    // 产出这次工具调用的那根「模型」条到这儿就结束了（调用已完整返回）。
                    // ⚠️ rig 的用量帧（`CompletionCall`）有时晚于工具事件到 ⇒ 这里只关不补，
                    //    用量由 `trace_model_end` 补到「最近那根没记用量的模型条」上，两种顺序都接得住。
                    status.trace_model_end(run_id, None, false);
                    let args = serde_json::Value::Object(tool_call.function.arguments.clone());
                    let name = tool_call.function.name.to_string();
                    // 「原地打转」检测：先记下这次调用，结果回来再配对判连续重复。
                    stall.on_call(&tool_call.id.to_string(), &name, &args);
                    // 流程图要画这一步 ⇒ 结构化记一笔（结果回来时再按 id 回标成败）。
                    // 文件写类（edit_file / write_file）额外标 kind="file" ⇒ 对话流里画成「变更卡片」
                    //（用户 2026-10-18：「每一次工具调用的变更（文件修改/创建）是在对话中显示」）。
                    status.push_tool_call(
                        run_id,
                        ToolCallRecord {
                            id: tool_call.id.to_string(),
                            name: name.clone(),
                            hint: tool_hint(&args),
                            args: Some(args.clone()),
                            result: None, // 结果回来后由 mark_tool_result 存短预览
                            full_result: None, // 结果回来后由 mark_tool_result 存完整原文（链真源用）
                            kind: (name == "edit_file" || name == "write_file")
                                .then(|| "file".to_string()),
                            diff: None, // 成了之后由 mark_tool_result 从工具返回里抠出来存
                            is_error: None,
                            error: None, // 败了之后由 mark_tool_result 存错误原文
                            at: chrono::Utc::now().to_rfc3339(),
                            finished_at: None, // 结果回来时由 mark_tool_result 补
                            duration_ms: None,
                            image: None,
                        },
                    );
                    let line = json!({
                        "type":"tool_use",
                        "name": name,
                        "arguments": args,
                    })
                    .to_string();
                    feed_line(&mut parser, status, run_id, &line, &on_line);
                }
                MultiTurnStreamItem::ToolResult { tool_result } => {
                    idle.tool_result();
                    // 并行工具：最后一个回来才算「工具阶段」结束，下一段是等模型。
                    if idle.tools_running() == 0 {
                        phase_model(status, run_id);
                    }
                    // 把返回的各段 text 拼成一段（`edit_file` 成功的返回是 JSON 字符串、含 `diff` 字段）。
                    let result_text = tool_result
                        .content
                        .iter()
                        .filter_map(|c| c.as_text().map(str::to_owned))
                        .collect::<Vec<_>>()
                        .join(" ");
                    // ⚠️ 失败**不再**单独推一条「工具出错：…」的 err 行（2026-10-21 用户：「工具出错
                    //    没必要用这么明显的条目显示错误，位置也莫名其妙」）—— 错误原文进
                    //    `ToolCallRecord.error`（见 `mark_tool_result`），前端把那个工具行标红 +
                    //    点击展开，跟出错的那次调用贴在一起，不飘到几行思考块后面。
                    // 流程图上把这一步标成「成了 / 败了」（按 rig 的调用 id 对上发起那笔）；
                    // 败了顺手存错误原文、文件写类成了的抠 diff 存（对话流变更卡片显示对比用）。
                    status.mark_tool_result(
                        run_id,
                        &tool_result.call.to_string(),
                        tool_result.is_error,
                        Some(result_text.as_str()),
                    );
                    // 工具**读**到的图（`read_file` 读图片 / 截图）：结果里有图片块，路径从入参取。
                    // `result_text` 只收 `as_text()`，图片块被丢掉了 —— 不记这一笔界面就只剩
                    // 一句「图已附上」（2026-11-14 用户：「截图 / 读取了图片完全看不到」）。
                    if tool_result
                        .content
                        .iter()
                        .any(|c| matches!(c, rig::message::ToolResultContent::Image(_)))
                    {
                        status.mark_tool_image(run_id, &tool_result.call.to_string());
                    }
                    // 工具**造**出来的文件（生图 / 生视频）：结果里带结构化「产物声明」块。
                    // 按 key 取路径，不认工具名、不解析文案（2026-11-16 用户嫌硬编码耦合）。
                    if let Some(path) = artifact::artifact_path(&tool_result.content) {
                        status.mark_tool_artifact(run_id, &tool_result.call.to_string(), &path);
                    }
                    // 同一个工具有同样的参数、连着来 ⇒ 别等 50 轮烧完再停。
                    if let Some(s) = stall.on_result(
                        &tool_result.call.to_string(),
                        &result_text,
                        tool_result.is_error,
                    ) {
                        stalled = true;
                        // 跟 max_turns 一样必须是 KIND_TEXT：它就是这一轮最后一句正文，
                        // 得跟着正文一起进群 / 进会话。
                        status.push_live_line(run_id, LiveLine::new(KIND_TEXT, stall_message(&s)));
                        break;
                    }
                }
                // 每次模型调用的用量：累加是这一轮的花费（一次执行会调很多轮），取最大是
                // 「最近一次请求真发了多大」—— 后者才是界面那个上下文占用条的事实源。
                // 顺手数这一段走了几步：总预算（`MAX_TURNS`）和「每步涨多少」都靠它。
                MultiTurnStreamItem::CompletionCall(call) => {
                    seg_calls += 1;
                    let counts = TokenCounts::of(&call.usage);
                    input_tokens += counts.input;
                    output_tokens += counts.output;
                    cached_input_tokens += counts.cached;
                    if let Ok(mut g) = usage.lock() {
                        g.add(counts);
                    }
                    peak_input_tokens = peak_input_tokens.max(counts.input);
                    last_input = counts.input;
                    // 瀑布图：这次调用的耗时 + 花费记到最近那根「模型」条上。
                    status.trace_model_end(run_id, Some(counts), false);
                }
                // ── 跑完了：这一轮到底**答没答**只在这儿判 ──
                // 用 rig 自己的规则 `turn_delivered_no_answer`（只有思考 / 空白文本 = 没答案），
                // 不在这里另发明一套「什么算正文」。顺手收下完整转录（含每步工具结果），
                // 续问那一次就吃它 —— 它是历史，不是重新执行工具。
                MultiTurnStreamItem::FinalResponse(resp) => {
                    no_answer_turn = turn_delivered_no_answer(resp.content());
                    transcript = resp.messages.clone();
                }
                // hook 判废重试：这一轮的增量是临时的，界面用不上，略过。
                _ => {}
            }
        }

        // ── 换流：段界（等 0 秒）/ 重试（等退避那几秒）都走这一处 ──
        // 上面那条 `break` 出来只有这一处能动 `stream`（循环体里 `stream` 一直被借用着）。
        if let Some(wait) = reopen.take() {
            if !wait.is_zero() {
                // 退避等待单独标出来：用户看到「重试等待 4s」比一个不动的「等模型」清楚。
                // （瀑布图的 retry 条在失败那拍已经开了 —— set_phase 只是同步面板阶段。）
                status.set_phase(run_id, "retry");
                tokio::time::sleep(wait).await;
            }
            emitted = false;
            // 换了一条流 ⇒ 静默守卫也从零算起（上一段留下的「工具在跑」计数不该带过来）。
            idle = retry::Idle::default();
            phase_model(status, run_id);
            stream = seg.clone().stream();
            continue;
        }

        // ── 末轮只有思考、没有正文 ⇒ 带同一份上文**续问一次**（2026-11-03 用户拍板）──
        // 上面那条 `turn_delivered_no_answer` 判出来的「没答」，原来一路当「正常结束」落库：
        // 记录是 ok、界面却只有一截思考，看着就像对话**突然中断**（用户当天报的那次：
        // 末轮 763 条 reasoning、0 条正文）。这里补一次：历史用第一次跑出来的完整转录
        // （prompt + 每一步工具结果都在里面），所以**不会**多跑一次工具 —— 那只是历史。
        if no_answer_turn && !max_turns_hit && !stalled && !nudged {
            nudged = true;
            tracing::warn!(run = %run_id, "内置 agent 末轮没有正文 —— 带同一份转录续问一次");
            // 这一句进「过程」，不进正文：它是对用户的一句交代，不是助手答的话；
            // 真答上来后面自然有正文，续问失败时它也跟着那一轮一起留下。
            status.push_live_line(
                run_id,
                LiveLine::new(
                    KIND_THINK,
                    "刚才那一轮只思考、没给出回答，我让它把要说的话补上。",
                ),
            );
            // 续问也算一段：段计数清零，走满照样回到上面那个段界（该压就压）。
            carry = build_message(prompts::NUDGE_FOR_ANSWER, &[]);
            let history = std::mem::take(&mut transcript);
            carry_history = history.clone();
            seg = agent
                .prompt(carry.clone())
                .history(history)
                .max_turns(compaction::SEGMENT_START);
            seg_calls = 0;
            seg_peak_at_start = last_input;
            retries = 0;
            emitted = false;
            // 换了一条流 ⇒ 静默守卫也从零算起（上一段留下的「工具在跑」计数不该带过来）。
            idle = retry::Idle::default();
            phase_model(status, run_id);
            stream = seg.clone().stream();
            continue;
        }

        // ── 插话竞态：刚要收尾，收件箱里还有没被听到的话 ⇒ 不落地 ──────────
        // 带着这一轮的完整转录再续一段（跟上面续问同一条路：转录是历史，不会重跑工具）。
        // 撞顶那一路的话在下面的收尾里一并带上；打转那一路来不及听，界面照实标「未生效」。
        // 点了停止就不续 —— 停止就是停止（没生效的话由 `finish_run` 丢弃）。
        if !max_turns_hit && !stalled && !status.stop_requested(run_id) {
            let steers = status.drain_steers(&input.conn_name, run_id);
            if !steers.is_empty() {
                carry = build_message(&steer_note(&steers), &[]);
                let history = std::mem::take(&mut transcript);
                carry_history = history.clone();
                seg = agent
                    .prompt(carry.clone())
                    .history(history)
                    .max_turns(compaction::SEGMENT_START);
                seg_calls = 0;
                seg_peak_at_start = last_input;
                retries = 0;
                emitted = false;
                idle = retry::Idle::default();
                phase_model(status, run_id);
                stream = seg.clone().stream();
                continue;
            }
        }
        break;
    }

    // 续问一次仍然是空的 ⇒ **认失败**：状态给说法、原因显示出来，别再留半屏思考糊弄人。
    // 原地打转那条自己留了一句正文、撞轮次上限那条走下面的收尾，都不算「没答」，不在这儿报错。
    if no_answer_turn && !max_turns_hit && !stalled {
        let msg = "模型这一轮只输出了思考、没有给出回答（已经带着这一轮的上文续问一次，仍然是空的）。\
                   再说一句「继续」让它接着讲，或者换一个模型试试。";
        tracing::warn!(run = %run_id, "内置 agent 续问一次后仍无正文");
        record_error_stdout(msg, &on_line); // 渲染行交给 runner 的失败出口，别双写
        bail!("{}", msg);
    }

    // ── 撞顶收尾：停之前必须有一段「做完了什么 / 停在哪 / 还剩什么」───────────
    // 2026-11-04 用户报的是「超过了 agent 有点强行结束的感觉，根本没讲已经做过的，用户根本
    // 不知道」。原来这里只有一句兜底话，做过的事全埋在「过程」折叠里 ⇒ 预算拦下了动作，
    // 却不产结论。办法跟子代理那一路同一个（`subagent::search` 里 `MaxTurns` 那一支）：
    // 拿这一轮走过的历史**再发一次，这次不挂任何工具** —— 模型看不到入口，只能把做过的写下来。
    // 代价：只在撞顶时多一次模型调用。
    if let Some((history, pending)) = wrap_open {
        let note = steps_note(&status.run_steps(&input.conn_name, run_id));
        // 撞顶前送进来、还没被听到的插话：收尾这一次一并带上（它也是这一轮的一部分，
        // 总结里得回应，不能静默丢）。
        let steers = status.drain_steers(&input.conn_name, run_id);
        let steer = if steers.is_empty() {
            String::new()
        } else {
            format!("\n\n{}", steer_note(&steers))
        };
        let ask = format!("{}{note}{steer}", prompts::WRAP_UP_AT_CAP);
        let runner = wrap
            .prompt(wrap_ask(pending, &ask))
            .history(history)
            .max_turns(1);
        let (wrapped, wrap_usage) = wrap_up(runner, &mut parser, status, run_id, &on_line).await;
        input_tokens += wrap_usage.input;
        output_tokens += wrap_usage.output;
        cached_input_tokens += wrap_usage.cached;
        // 收尾这一次就是「最后一次发出去的请求」—— 段界可能刚把峰值归零重测过，
        // 这儿不补，占用条在「压过一道又撞顶」的轮次里会凭空显示 0。
        peak_input_tokens = peak_input_tokens.max(wrap_usage.input);
        if let Ok(mut g) = usage.lock() {
            g.add(wrap_usage);
        }
        if wrapped {
            // 收尾成了 ⇒ 兜底那句不再需要，只补一句「怎么接着干」（正文是模型写的，这句是机制）。
            // ⚠️ 同样必须 KIND_TEXT，理由跟下面兜底那句一样。
            // ⚠️ 前半句按**哪道闸拦的**分开说（`capped_by_budget`）：撞 token 预算还说
            //    「步数用完」是假话 —— 用户会以为模型磨蹭，实际是这一步把上下文撑得太贵。
            let stop_note = if capped_by_budget {
                format!(
                    "已花约 {} token，到单轮预算（{}）。说「继续」接着干。",
                    human_tokens(input_tokens + output_tokens),
                    human_tokens(RUN_TOKEN_BUDGET)
                )
            } else {
                "步数用完了，说「继续」接着干。"
                    .to_owned()
            };
            status.push_live_line(run_id, LiveLine::new(KIND_TEXT, stop_note));
        } else {
            // 收尾没成 / 仍是空的 ⇒ 回到老那句兜底话，别让人对着一个空回答。
            // ⚠️ 这句必须是 **KIND_TEXT**（不是工具行）：它可能是这一轮的最后一句话，
            //    得跟着正文一起进群 / 进会话。
            //    2026-10-27 用户报：「agent 循环达到最大限制时 agent 结束了，但飞书群里
            //    没有任何消息」—— 原来它是 KIND_TOOL，群里的流式卡只吃正文
            //    （`Status::live_text` 只收 KIND_TEXT）⇒ 群里永远看不到这句话，
            //    界面上也只能在「过程」折叠里翻到。
            // ⚠️ 句子里**不报轮数 / 工具数**（2026-11-03 用户）：这两个数跟上面
            //    「过程 · 66 个工具 · 44 段思考」那条是两套计数器（这里只数模型
            //    调用轮和 `ToolCall` 事件，界面数的是渲染出来的过程行），摆在一起
            //    当场对不上 ⇒ 露馅。停了就停了，说清「为什么停 + 怎么接着干」。
            status.push_live_line(
                run_id,
                LiveLine::new(
                    KIND_TEXT,
                    if capped_by_budget {
                        "已到单轮预算，先停一下，说「继续」接着干。"
                    } else {
                        "已超出单轮工作量，先停一下，说「继续」接着干。"
                    },
                ),
            );
        }
    }

    Ok(RunOutcome {
        tool_calls,
        max_turns_hit,
        stalled,
        input_tokens,
        output_tokens,
        cached_input_tokens,
        peak_input_tokens,
        compressed: run_folded,
    })
}

/// 抽干**撞顶收尾**那一次的流：过程和正文照常进界面，回「它到底给出正文没有」+ 这一次的用量。
///
/// 那一次不报错出去：这一轮已经是「被预算拦下」，再叠一条失败记录只是把人要看的结论埋掉。
/// 没成（请求报错 / 只有思考）⇒ 交回 `false`，调用方落回那句兜底话；报错的原因照旧进界面。
async fn wrap_up(
    runner: AgentRunner,
    parser: &mut Parser,
    status: &Arc<Status>,
    run_id: &str,
    on_line: &impl Fn(&str),
) -> (bool, TokenCounts) {
    let mut text = String::new();
    let mut usage = TokenCounts::default();
    let mut retries = 0u32;
    loop {
        // 收尾就一次「问 → 答」，没有工具副作用 ⇒ 只要还没吐出正文，重开一次是安全的
        // （判据见 `retry` 模块头）。撞顶那一次常常正好赶上限流，重试比丢掉整段收尾强。
        phase_model(status, run_id);
        let mut stream = runner.clone().stream();
        // 这一次没有工具 ⇒ 静默守卫全程有效。
        let idle = retry::Idle::default();
        let mut emitted = false;
        let mut again = false;
        while let Some(item) = idle.next(&mut stream).await {
            match item {
                Ok(MultiTurnStreamItem::StreamAssistantItem(Item::Event(StreamEvent::Text {
                    text: t,
                    ..
                }))) => {
                    emitted = true;
                    text.push_str(&t);
                    let line =
                        json!({"type":"message","role":"assistant","content": t, "delta": true})
                            .to_string();
                    feed_line(parser, status, run_id, &line, on_line);
                }
                Ok(MultiTurnStreamItem::StreamAssistantItem(Item::Event(
                    StreamEvent::Reasoning { text: t, .. },
                ))) => {
                    emitted = true;
                    let line = json!({"type":"reasoning","text": t}).to_string();
                    feed_line(parser, status, run_id, &line, on_line);
                }
                // 收尾那一次调用的用量也要算进这一轮（否则撞顶时白烧一次模型调用）。
                Ok(MultiTurnStreamItem::CompletionCall(call)) => {
                    let counts = TokenCounts::of(&call.usage);
                    usage.add(counts);
                    // 瀑布图：收尾也是一次真实模型调用，记到它自己的那根条上。
                    status.trace_model_end(run_id, Some(counts), false);
                }
                // 那一次没有工具 ⇒ 走不到工具那几支；收尾就是一次「问 → 答」。
                Ok(_) => {}
                Err(e) => {
                    if !emitted && !status.stop_requested(run_id) {
                        if let Some((wait, note)) = retry::plan(&e, retries + 1) {
                            retries += 1;
                            tracing::warn!(
                                run = %run_id,
                                retry = retries,
                                wait_secs = wait.as_secs(),
                                error = %e,
                                "撞顶收尾那一次调用模型失败 —— 按退避重试同一份请求"
                            );
                            // 瞬时「重试中」信号：只活在 SSE 里、不落盘（见 KIND_RETRYING）。
                            status.push_live_line(run_id, LiveLine::new(KIND_RETRYING, note));
                            // 败的那根标红 + 一根退避条；下一圈 `phase_model` 自己开新条。
                            status.trace_model_end(run_id, None, true);
                            status.trace_begin(
                                run_id,
                                "retry",
                                format!("退避 {}s", wait.as_secs()),
                            );
                            status.set_phase(run_id, "retry");
                            tokio::time::sleep(wait).await;
                            again = true;
                            break;
                        }
                    }
                    let friendly = errors::friendly_prompt_error(&e);
                    tracing::warn!(run = %run_id, error = %e, "撞顶收尾那一次没成");
                    record_error_stdout(&friendly.message, on_line);
                    // 收尾失败不 bail ⇒ runner 的失败出口接不到，这里自己落**唯一**那条
                    // err 渲染行（仍不经解析器，理由见 `record_error_stdout`）。
                    status.push_live_line(
                        run_id,
                        LiveLine::new(KIND_ERR, friendly.message.clone()),
                    );
                    return (false, usage);
                }
            }
        }
        if !again {
            return (!text.trim().is_empty(), usage);
        }
    }
}

/// `steps_note` 里那一步的状态怎么说（`set_steps` 存的是 `todo` / `doing` / `done`）。
fn step_word(status: &str) -> &'static str {
    match status {
        "done" => "已完成",
        "doing" => "在做",
        _ => "还没开始",
    }
}

/// 撞顶收尾那一条**用户消息**：那批还没发出去的工具结果 + 收尾那句要求（要求排在最后）。
///
/// ⚠️ 为什么不能只 `.prompt("收尾那句")` 另起一条：历史末尾是助手发起的工具调用，那批结果
///    还压在 `pending` 里没发出去。只补一句文字 = 一串没有 `tool_result` 的 `tool_use`，
///    Anthropic 那一类接口**直接报错**（段界续跑那条路就是把 `pending` 原样发出去的，同一个理由）。
///    结果和「把结果讲清楚」本来就是同一件事，合在一条里发最稳。
fn wrap_ask(mut pending: Message, ask: &str) -> Message {
    if let Message::User { content } = &mut pending {
        content.push(UserContent::text(ask));
        return pending;
    }
    Message::User {
        content: vec![UserContent::text(ask)],
    }
}

/// 插话注入上文时的那句话（段界 / 收尾续段 / 撞顶收尾三处共用，别各写一份措辞）。
/// 多条按送达顺序拼 —— 用户连着纠正两次，后一条不该盖掉前一条。
fn steer_note(steers: &[String]) -> String {
    format!(
        "用户在你执行过程中插话（优先照办，据此调整方向）：\n{}",
        steers.join("\n")
    )
}

/// 收尾那句后面附的「清单最后一次是什么样」。
///
/// 为什么要单独把它摆回去（2026-11-04 用户：「任务 plan 的进度也不对」）：清单是模型自己
/// `set_steps` 报上来的，它常常在跑到一半后就再没更新过 —— 界面上还挂着第 1 条「在做」，
/// 而它其实已经做到第 4 条。收尾时把最后那份**原样**摊回它眼前，要求逐条对上，界面那一格
/// 和用户读到的结论才是同一件事。没立过清单 ⇒ 空串，一个字都不加。
///
/// ⚠️ 这里**不再**要它「讲清清单为什么没跟上」（2026-11-05 用户：「摆到它面前不是要它交代，
///    是把任务表更新这才对」）：那句话是给「跑的过程中没人管这张表」打的补丁 —— 现在每次
///    动作的返回尾巴上都摆着这张表的现状（`ToolCtx::progress_line`），过期是当场就该纠正的
///    事，不该攒到收尾再道一次歉。
fn steps_note(steps: &[RunStep]) -> String {
    if steps.is_empty() {
        return String::new();
    }
    let mut out = String::from("\n\n你之前给这件事立的清单，最后一次更新是这样：\n");
    for (i, s) in steps.iter().enumerate() {
        out.push_str(&format!(
            "{}. [{}] {}\n",
            i + 1,
            step_word(&s.status),
            s.text.trim()
        ));
    }
    out.push_str(
        "把上面这几条跟你写的三段逐条对上：还挂着「在做 / 还没开始」的，就是没做完的那部分，一条都不许漏；\
         实际做过的比这份清单更远，就照你实际做过的说。",
    );
    out
}

/// 停滞检测命中时的那句人话（点名工具和重复次数，给用户一个下一步）。
fn stall_message(s: &stall::Stalled) -> String {
    if s.same_result {
        format!(
            "`{}` 用同样的参数连着调了 {} 次，结果一样，先停下来。",
            s.tool, s.count
        )
    } else {
        format!(
            "`{}` 用同样的参数连着调了 {} 次，先停下来。",
            s.tool, s.count
        )
    }
}

/// 流间隔观测日志里给事件起短名：隔了许久才来的下一个事件是什么，
/// 一眼看出「停顿发生在哪一段生成里」（思考前 / 参数流中 / 工具结果后…）。
fn stream_gap_kind(item: &MultiTurnStreamItem) -> &'static str {
    use MultiTurnStreamItem as M;
    match item {
        M::StreamAssistantItem(Item::Event(StreamEvent::Start { .. })) => "start",
        M::StreamAssistantItem(Item::Event(StreamEvent::Text { .. })) => "text",
        M::StreamAssistantItem(Item::Event(StreamEvent::Reasoning { .. })) => "think",
        M::StreamAssistantItem(Item::Event(StreamEvent::Arguments { .. })) => "args",
        M::StreamAssistantItem(Item::Event(StreamEvent::End { .. })) => "end",
        M::StreamAssistantItem(_) => "item",
        M::ToolCall { .. } => "tool_call",
        M::ToolResult { .. } => "tool_result",
        M::CompletionCall(_) => "usage",
        M::FinalResponse(_) => "final",
        _ => "other",
    }
}

/// 流程图上一步工具调用的「参数预览」：挑最认得出这步在干嘛的那个字段
/// （命令原文 / 任务短键 / 文件路径 / 标题…），单行、截断。跟左栏工具行一个思路
/// （`stream.rs` 的 `tool_arg`），但那套是喂文本 parser 的私有件，这里要的是结构化 `hint`。
fn tool_hint(args: &serde_json::Value) -> String {
    const KEYS: &[&str] = &[
        "command",
        "cmd",
        "task_key",
        "task",
        "project_key",
        "path",
        "file_path",
        "file",
        "pattern",
        "query",
        "title",
        "url",
        "description",
        "prompt",
        "status",
        "name",
    ];
    let raw = json::first_text(args, KEYS).unwrap_or("");
    // 单行 + 砍长（流程图卡片就那么大）
    let one_line = raw.replace('\n', " ");
    const MAX: usize = 60;
    if one_line.chars().count() > MAX {
        format!("{}…", one_line.chars().take(MAX).collect::<String>())
    } else {
        one_line
    }
}

/// 错误原文只落 `stdout`（排查用；老日志缺 `lines.json` 时 `lines_of` 反解析也靠它）。
///
/// ⚠️ **不经过解析器推渲染行**：`err` LiveLine 有唯一出口 —— 致命失败由 `runner` 的
///    Err 分支落，非致命失败（撞顶收尾）由调用方自己落一条。以前这里走 `feed_line`，
///    致命失败会在时间线里写两条一模一样的 err（2026-11-16 治理）。
fn record_error_stdout(msg: &str, on_line: &impl Fn(&str)) {
    on_line(&json!({"type":"error","error": msg}).to_string());
}

/// 把一行（伪造的）stream-json 喂给解析器，把吐出来的 Step 推进 `Status`、原文交给回调。
///
/// ⚠️ **先回调原文、再推 Step**：`runner` 的回调把它拼进执行记录的 `stdout`，
///    跟外部 CLI 那一路的「原文 + 解析后」双轨一致。
fn feed_line(
    parser: &mut Parser,
    status: &Arc<Status>,
    run_id: &str,
    line: &str,
    on_line: &impl Fn(&str),
) {
    on_line(line);
    let mut steps: Vec<Step> = parser.feed(line).into_iter().collect();
    steps.extend(parser.drain());
    for st in steps {
        status.push_live(run_id, st);
    }
}

/// 给 `runner` 拼「程序名」那一栏：外部 CLI 显示的是 `claude` / `codex`，内置助手显示这个。
pub const PROGRAM_LABEL: &str = "内置";

/// 一段文字**大约**多少 token。
///
/// 判据（粗，但方向对）：中日韩字符一个约等于一个 token，其余（英文 / 数字 / 符号）
/// 约四个字符一个。没有真 tokenizer（不引 tiktoken 那几百 KB 的分词表进二进制），
/// 这是个**估算**。只管两件事，都不碰「发出去多少」：
/// · 原文尾巴切到第几轮（`compaction::plan`：按预算从最新往旧攒）；
/// · 这条会话**一个真实数都没报过**时，给压缩判据兜第一跳。
/// ⚠️ 界面上那条「上下文已使用」不用它：那个数要的是模型报回来的真实用量。
pub fn estimate_tokens(text: &str) -> usize {
    let mut cjk = 0usize;
    let mut other = 0usize;
    for c in text.chars() {
        let u = c as u32;
        // CJK 统一表意（含扩展 A）、兼容表意、CJK 符号与标点、全角字符。
        let is_cjk = (0x2E80..=0x9FFF).contains(&u)
            || (0xF900..=0xFAFF).contains(&u)
            || (0x3000..=0x303F).contains(&u)
            || (0xFF00..=0xFFEF).contains(&u);
        if is_cjk {
            cjk += 1;
        } else {
            other += 1;
        }
    }
    cjk + other.div_ceil(4)
}

/// 「上文」组装的结论 —— 界面上「上下文已使用」那条进度、以及压缩提示都读它。
#[derive(Debug, Clone, Copy, Serialize)]
pub struct ContextUsage {
    /// **最近一次真的发出去的那次请求**吃了多少输入 token —— 模型提供方报的数。
    ///
    /// ⚠️ 没有 `None` 之外的第二种「不知道」：这条会话还没跑出用量（新会话、外部 CLI、
    ///    端点不报）⇒ 界面明说「还没数出来」，**不拿估算顶上**。一个进度条只能有一个
    ///    事实源，估出来的和报出来的混在同一个位置上，用户就没法信它了（2026-11-02）。
    pub used: Option<usize>,
    /// **有效输入预算**（token）= 用户填的模型窗口 − 回复预留（见 `context_window_of`）。
    /// 进度条的分母、压缩线都按它算；模型原始窗口不再直接当成可用输入。
    pub max: usize,
    /// 这份上文**带着摘要**：有更早的轮次只以摘要的形式在，没有原文。
    pub compressed: bool,
    /// 没带原文的轮数（都在摘要里；`compressed = false` 时为 0）。
    pub dropped: usize,
    /// 压缩线在**有效输入预算**的百分之几 —— **后端给**（`compaction::THRESHOLD_PCT`）。
    ///
    /// ⚠️ 界面上那根进度条要在这条线上画一道刻度。判据只有一个事实源：前端再抄一个
    ///    数字，将来改阈值时进度条上的刻度就和真判据错开，用户看到的「还没到」是假的。
    pub threshold_pct: usize,
    /// **原始**窗口（`model_contexts`，预算盖顶之前的那个数）。
    ///
    /// 会话里调档位（上下文预算）的滑块按它算 50% / 25% —— 按预算算就是「50% 的 50%」，
    /// 拖两次档位就归零了（2026-11-15 用户）。没配窗口 = 0，界面自己兜到 `max`。
    pub window: usize,
    /// 这次拼出来的上文**估算**多少 token。
    ///
    /// 只在「这条会话从来没报过真实用量」时给压缩判据兜一次底（见 [`ContextUsage::needs_compaction`]）；
    /// ⚠️ **不进界面**（`serde(skip)`）—— 进度条上只许出现模型报回来的那一个数。
    #[serde(skip)]
    pub estimate: usize,
}

impl ContextUsage {
    /// 该压了没有：这条会话「有多满」撞上了有效输入预算 85% 那条线（`compaction::threshold`）。
    ///
    /// 「有多满」优先用**模型报回来的真实数** —— 它含系统提示和工具定义，是这次请求
    /// 真正的尺寸；一条都没报过（新端点 / 端点不返 usage）⇒ 退回对上文长度的估算，
    /// **只兜这第一跳**，跑出一轮就有真数了。
    pub fn needs_compaction(&self) -> bool {
        self.used.unwrap_or(self.estimate) >= compaction::threshold(self.max)
    }
}

/// 这条会话**最近一次报数的请求**实际吃了多少输入 token（`RunRecord.peak_input_tokens`）。
///
/// 一次请求真发了多大，只有模型提供方知道：历史越滚越长，所以最近那次就代表「现在有多满」。
/// 一条都没报 ⇒ `None`（界面明说没数），估算不参与这个位置。
fn last_reported_request(recs: &[RunRecord]) -> Option<usize> {
    recs.iter()
        .filter(|r| r.builtin && !r.revoked && r.peak_input_tokens.is_some())
        .max_by_key(|r| (r.at.as_str(), r.id.as_str()))
        .and_then(|r| r.peak_input_tokens)
        .map(|t| t as usize)
}

/// 给模型回复预留的 token 上界。
///
/// 主循环没有显式设 `max_tokens`（走 provider 默认），所以不能拿 `model_outputs`
/// 里那个「模型最大输出」（可能是 393K）直接扣 —— 那会把输入预算算得过小。
/// 16K 是保守的一次长回答 + 工具参数余量；用户配置了更小的输出上限就按更小的来。
const OUTPUT_RESERVE_MAX: usize = 16_384;

/// 上下文窗口（**有效输入预算**，token）——
/// 用户给这个模型填的窗口减去回复预留（`min(model_outputs, OUTPUT_RESERVE_MAX)`），
/// 再用该模型的**上下文预算**（`model_budgets`）盖一道顶；没填预算 = 用满窗口。
///
/// **唯一事实源：用户在配置里给这个模型填的两个数**
/// （`assistant.keys.<provider>.model_contexts.<model>` 必填、`model_budgets.<model>` 选填）。
/// 窗口是输入 + 输出共享的，回复至少要留一截；不预留的话，进度条到 100% 时
/// 已经没有地方放回复了。
///
/// ⚠️ 预算**按模型**算，不是按供应商：同一个 key 下 1M 模型可以只要 200K，
///    128K 模型可以照样用满。窗口跟预算不是线性关系 ⇒ 一个百分比表达不了这件事。
/// ⚠️ 这里**没有任何兜底**：不查默认常量、不查全局那一项、不在运行期查目录。
///    压缩点、进度条、记忆注入预算必须是同一个数 —— 用户配的是哪个数，行为就是哪个数。
///    没填窗口 ⇒ 报错点名「去设置里给这个模型填」，绝不估（2026-11-02 用户第二次提出这条）。
pub fn context_window_of(settings: &Settings) -> Result<usize> {
    let model = caps::effective_model(settings);
    let provider = caps::effective_provider(settings).with_context(|| {
        format!("没配任何模型供应商（设置 → 模型），拿不到 {model} 的上下文窗口")
    })?;
    let key = settings.keys.get(&provider);
    let w = *key
        .and_then(|k| k.model_contexts.get(&model))
        .filter(|w| **w > 0)
        .with_context(|| {
            format!(
                "模型 {provider} / {model} 没填上下文窗口：设置 → {provider} → 该模型 → 「上下文窗口」必填"
            )
        })?;
    // 最大输出是选填：没填就不预留（不猜）；填了就按实际值预留，但封顶 16K。
    let reserve = key
        .and_then(|k| k.model_outputs.get(&model))
        .copied()
        .unwrap_or(0)
        .min(OUTPUT_RESERVE_MAX);
    let ceiling = w.saturating_sub(reserve).max(1);
    // 上下文预算（选填，绝对 token 数）：用户愿意让这个模型每步最多带多少上文。
    // 没填 = 用满（ceiling）；填得比窗口还大就夹回窗口 —— 那是手填的偏好，夹正比报错有用。
    Ok(key
        .and_then(|k| k.model_budgets.get(&model))
        .copied()
        .filter(|b| *b > 0)
        .map_or(ceiling, |b| b.min(ceiling)))
}

/// 拼「上文」+ 给出上下文占用：把这条会话已经发生过的轮次整理成一段能喂给模型的文字。
///
/// 为什么需要：每条消息都是一次新的执行（新 `run_id`、新的 agent loop），模型对上一轮
/// 自己说过什么一无所知 —— 在历史会话里「接着说」时它会从零开始答。
/// 2026-10-16 用户报「在历史会话中发送消息会产生新的会话」，另一半根因在这儿。
///
/// 上文的形状（2026-11-03 定，2026-11-14 换真源）：**一份主线摘要 + 最近几轮的原文**。
/// 摘要在会话上存着（`Compaction`），由调用方在**起跑前**按判据决定是否现压；
/// 组装只按那份摘要进行，自己不调模型。**轮正文一律来自会话链**（`compaction::turns_from_chain`）
/// —— 链是唯一真源：用户原话、插话、每次工具调用和完整结果、最终回复都在上面；
/// `RunRecord` 只干作业的活（调度 / 审计 / UI），不再参与拼上文。
///
/// - `prior`：会话上已存的摘要（`None` = 还没压过 ⇒ 全部按原文带着）。
/// - `settings`：定上下文窗口（用户在配置里填的那一个，见 `context_window_of`）。
///
/// 外部 CLI 的会话不走内置助手这条路（链上只有 `external_ref`，不产出轮正文）。
/// 返回空串 = 没有上文（这是这条会话的第一轮）⇒ 调用方照原样发起，别加废话。
///
/// ⚠️ **装不下才算失败**：模型没配上下文窗口 ⇒ `Err`（一句人话，点名去哪填）。
///    这一轮不该带着一个猜出来的预算跑。
///
/// ⚠️ **这里没有任何按轮砍长度的兜底**：老那套「上文占半个窗口 + 一轮掐到 2000 字 +
///    更早的压成一行『问过什么』」2026-11-03 整套删了 —— 它逐字吃掉路径 / id / 数值
///    这些必须原样传下去的事实。装不下 ⇒ `usage.needs_compaction()` 为真，
///    调用方去压（`compaction::summarize`），压不动就报错，不许砍原文。
pub fn build_thread_for(
    recs: &[RunRecord],
    conn: &str,
    thread_id: &str,
    prior: Option<&compaction::Compaction>,
    settings: &Settings,
) -> Result<(String, ContextUsage)> {
    let window = context_window_of(settings)?;
    let events = load_chain(conn, thread_id);
    let (text, mut usage) = build_thread_with(&events, recs, prior, window);
    // 滑块档位要按**原始**窗口算 50% / 25% —— 按预算算就是「50% 的 50%」，拖两下归零。
    usage.window = raw_window_of(settings);
    Ok((text, usage))
}

/// 模型**原始**上下文窗口（`model_contexts`，预算盖顶之前）。没配 = 0（界面兜到 `max`）。
fn raw_window_of(settings: &Settings) -> usize {
    let Some(provider) = caps::effective_provider(settings) else {
        return 0;
    };
    settings
        .keys
        .get(&provider)
        .and_then(|k| k.model_contexts.get(&caps::effective_model(settings)))
        .copied()
        .unwrap_or(0)
}

/// 把**会话级模型配置覆盖**（`threads::Thread` 的 `model_provider` / `model` /
/// `effort` / `ctx_budget`，2026-11-16 用户拍板「整套绑会话」）套到一份设置上，
/// 返回**克隆**。
///
/// ⚠️ 在入口处盖好、下游无感：执行链（模型选择 / `context_window_of` / effort 翻译 /
/// 压缩判据）到处拿的都是 `&Settings`，逐个穿参会漏 —— 克隆一份盖好，一个口子就完事。
///
/// - 模型覆盖：顶掉 `active_provider` / `active_model`；
/// - `effort`：有值就顶掉全局那份；`None` = 不动；
/// - `ctx_budget`：`0` = **用满**（把模型预算删掉，哪怕全局 / 模型配了预算）；
///   `>0` = 盖成这个数；`None` = 不动。
pub fn effective_settings(
    settings: &Settings,
    thread: Option<&crate::threads::Thread>,
) -> Settings {
    let Some(t) = thread else {
        return settings.clone();
    };
    let mut s = settings.clone();
    if let (Some(p), Some(m)) = (&t.model_provider, &t.model) {
        s.active_provider = Some(p.clone());
        s.active_model = Some(m.clone());
    }
    if let Some(e) = &t.effort {
        s.reasoning_effort = Some(e.clone());
    }
    if let Some(b) = t.ctx_budget {
        let model = caps::effective_model(&s);
        if let Some(key) = caps::effective_provider(&s).and_then(|p| s.keys.get_mut(&p)) {
            if b == 0 {
                key.model_budgets.remove(&model);
            } else {
                key.model_budgets.insert(model, b);
            }
        }
    }
    s
}

/// 读这条会话的**链**（上下文唯一真源）。
///
/// 读不动 ⇒ 空（这一轮没有上文，照常起跑），WARN 必须盯着：不再有无记录版兜底。
pub(crate) fn load_chain(conn: &str, thread_id: &str) -> Vec<crate::sessions::SessionEvent> {
    match crate::sessions::load(conn, thread_id) {
        Ok(ev) => {
            tracing::info!(connection = %conn, thread = %thread_id, events = ev.len(), "上文来自会话链");
            ev
        }
        Err(e) => {
            tracing::warn!(connection = %conn, thread = %thread_id, error = %e, "会话链读不动，这一轮按无上文起跑");
            Vec::new()
        }
    }
}

/// 从**已经读好的链**组装上文 + 占用。
///
/// 为什么单独拆出来：`compaction::prepare` 撞线时要「组装 → 看判据 → 算可折范围 →
/// 压完再组装」四步，全用同一份链。以前每一步各读一遍盘（`sessions::load` 全量 +
/// `turns_from_chain` 全量渲染，一次 `prepare` 读三遍），中间还没人写，白读。
/// ⇒ 读盘只在上游做一次，这里只吃内存里那份。
pub(crate) fn build_thread_with(
    events: &[crate::sessions::SessionEvent],
    recs: &[RunRecord],
    prior: Option<&compaction::Compaction>,
    window: usize,
) -> (String, ContextUsage) {
    let plan = compaction::plan_with(compaction::turns_from_chain(events), prior, window);
    assemble(plan, recs, window)
}

/// 一份 `Plan` → 上文 + 占用。唯一出口，判据不会分叉。
fn assemble(plan: compaction::Plan, recs: &[RunRecord], window: usize) -> (String, ContextUsage) {
    let text = plan.render();
    let estimate = estimate_tokens(&text);
    (
        text,
        ContextUsage {
            used: last_reported_request(recs),
            max: window,
            compressed: plan.dropped() > 0,
            dropped: plan.dropped(),
            threshold_pct: compaction::THRESHOLD_PCT,
            // 原始窗口先按有效预算填；`build_thread_for` 有 settings 在手，会用真值盖回来。
            window,
            estimate,
        },
    )
}

/// 测试用的上文组装（不带摘要 = 全原文）。**只给测试用**：直接喂链事件，
/// 跟生产路径 `build_thread_for` 只差「读盘」那一步。
#[cfg(test)]
pub fn thread_context(events: &[crate::sessions::SessionEvent]) -> String {
    let settings = test_settings(640_000);
    let window = context_window_of(&settings).unwrap();
    let plan = compaction::plan_with(
        compaction::turns_from_chain(events),
        None,
        window,
    );
    assemble(plan, &[], window).0
}

/// 测试用的配置：只有一个供应商、一个模型、一个窗口数 —— 就是「用户填了」的样子。
#[cfg(test)]
pub(crate) fn test_settings(window: usize) -> Settings {
    let mut key = crate::config::ProviderKey::default();
    key.models = vec!["test-model".to_owned()];
    key.model_contexts.insert("test-model".to_owned(), window);
    Settings {
        active_provider: Some("test".to_owned()),
        active_model: Some("test-model".to_owned()),
        keys: std::collections::HashMap::from([("test".to_owned(), key)]),
        ..Settings::default()
    }
}

/// 界面读占用的入口 —— 跟起跑前发出去的上文**同一条链、同一份判据**。
///
/// ⚠️ 不能让界面和执行各算各的：进度条说的「有多满」必须就是模型收到的那份东西。
pub fn context_usage_for(
    recs: &[RunRecord],
    conn: &str,
    thread_id: &str,
    prior: Option<&compaction::Compaction>,
    settings: &Settings,
) -> Result<ContextUsage> {
    Ok(build_thread_for(recs, conn, thread_id, prior, settings)?.1)
}

#[cfg(test)]
mod tests;
