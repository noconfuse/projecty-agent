//! 运行状态：运行器写、界面读。
//!
//! 内存里的「此刻」：每个连接保留最近 20 条在 RAM（表格展示快）；
//! 同时历史**永久落盘** —— 轮次一行一条，按会话分文件放在
//! `~/.projecty/projecty/history/<连接名>/<会话 id>.jsonl`，原始输出另存
//! `~/.projecty/projecty/logs/<执行 id>.json`（见 history.rs）。
//! 重启后从磁盘把每条会话的最近若干条重新加载回来。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::Serialize;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, broadcast, oneshot};

use crate::history::RunOutput;
use crate::stream::{
    KIND_COMPACT, KIND_COMPACTING, KIND_RETRYING, KIND_TEXT, KIND_THINK, LiveLine, Step,
};

// `impl Status` 按职责拆在三个子模块里，公开接口不变（Rust 允许跨模块 impl 同一类型）。
mod lifecycle;
mod live;
mod queries;

/// 每个连接**内存里**保留多少条（表格展示上限）。磁盘上永久保留 2000 条。
const RUNS_KEPT_MEM: usize = 20;

/// 每次执行最多留多少行「AI 输出」—— 防某个 agent 一次吐几十万行把内存吃掉。
/// 超了**从最前面丢**（用户看的是最新的那一头），并立 `truncated` 旗子。
pub const LIVE_LINES_MAX: usize = 400;

/// 「AI 输出」的总字数上限（一条超长消息也能撑爆内存，所以还得有个字数闸）。
pub const LIVE_CHARS_MAX: usize = 512 * 1024;

/// **落盘那份**回显的上限：界面只留最近 [`LIVE_CHARS_MAX`]，但存盘要的是从头到尾。
/// 被界面挤掉的行另存一份（见 `LiveBuf::spilled`），只有失控 agent 才会撞到这个闸。
pub const PERSIST_CHARS_MAX: usize = 2 * 1024 * 1024;

/// 每个连接**待确认**（手动模式收到、等人点执行）的上限 —— 防堆积。

/// live 增量广播的缓冲格子。界面没开 SSE 时这些事件无人收（`send` 直接丢），
/// 开了也就一两个订阅者 —— 512 足够吸收「订阅者刚连上、还没来得及读」那一小段。
const LIVE_CH: usize = 512;

/// 「已经占了 run id、还没起跑」的存活项最多挂多久（见 `prune`）。
///
/// 正常路径几百毫秒内就会挂上进程 / 终端；超过这个时长还没起跑的，只可能是
/// 「标了无人值守但最终没跑」的残留 —— 留着会让这条 run id 永远算「活着」。
const PENDING_TTL: Duration = Duration::from_secs(120);

/// 每次执行最多留多少张产物卡片 —— 防某个 agent 失控刷出几千条把界面拖垮。
/// 超了会**明说**「仅显示前 N 条」（见 `ArtifactSet::truncated`），不静默丢。
pub const ARTIFACTS_PER_RUN: usize = 200;

/// 每个连接的「动态」流最多留多少条，超了从最旧的丢（跟 `ARTIFACTS_PER_RUN` 一个用意）。
const FEED_MAX: usize = 200;
/// 每条会话保留多少个轮次起点。够右栏往回点十几轮，又不至于无限长。
const TURN_MARKS: usize = 60;

/// 一次执行的「一次工具调用」：内置助手在 agent loop 里调的每一步（含 MCP 读写、本地命令）。
///
/// 从工具返回的 JSON 字符串里抠 `diff` 字段（对话流变更卡片显示对比用）。
///
/// 工具成功的返回是 JSON 字符串，形如 `{"replaced":1,"diff":"--- a/x\n+++ b/x\n..."}`。
/// 也可能被 rig 包在 `content` 的 text 里 —— 调用方已经把各段 text 拼好了，这里只管解析。
/// 解析不出来 / 没 `diff` 字段 ⇒ `None`（不是错误，只是「这一步没有可显示的对比」）。
pub(crate) fn extract_diff(json_text: &str) -> Option<String> {
    // 只解析**开头那一个** JSON 值，它后面跟着什么一律放过：动作类工具的返回尾巴上现在搭了
    // 一行这一轮的进度（`ToolCtx::with_progress`），那不是工具说的话，更不该顺手把「变更卡片」
    // 弄没 —— 上游形状变了，下游的认法要跟着改，不能留着老判据当场露馅。
    let v = serde_json::Deserializer::from_str(json_text)
        .into_iter::<serde_json::Value>()
        .next()?
        .ok()?;
    let diff = v.get("diff")?.as_str()?.trim();
    if diff.is_empty() {
        return None;
    }
    // `unified_diff` 在「改动跨过 N 行」时只给一句中文说明（见 `assistant/edit.rs`）——
    // 那不是可比对的 diff，别当变更内容（前端会退回用参数现拼）。真正的 unified diff
    // 一定以 `--- a/<path>` 开头。
    if !diff.starts_with("--- ") {
        return None;
    }
    Some(diff.to_string())
}

/// 群卡的执行进度：只保留工具名、已经截断的 hint 和状态；与正文共用同一条时间线。
/// 结构化记录按顺序匹配，避免同名工具重复调用时状态串位。
pub(crate) fn progress_text(lines: &[LiveLine], calls: &[ToolCallRecord]) -> String {
    let mut used = vec![false; calls.len()];
    let mut out = Vec::new();
    for line in lines {
        match line.kind.as_str() {
            KIND_TEXT => out.push(line.text.clone()),
            k if k == crate::stream::KIND_TOOL => {
                let found = calls.iter().enumerate().find_map(|(i, c)| {
                    (!used[i]
                        && (line.text == c.name
                            || line.text.starts_with(&format!("{} · ", c.name))))
                    .then_some(i)
                });
                let (name, hint, state) = if let Some(i) = found {
                    used[i] = true;
                    let c = &calls[i];
                    let state = match c.is_error {
                        None => "调用中",
                        Some(false) => "完成",
                        Some(true) => "失败",
                    };
                    (c.name.as_str(), c.hint.as_str(), state)
                } else {
                    let (name, hint) = line.text.split_once(" · ").unwrap_or((&line.text, ""));
                    (name, hint, "调用中")
                };
                let label = if name == "edit_file" || name == "write_file" {
                    "编辑文件"
                } else {
                    name
                };
                let hint = hint.trim();
                out.push(if hint.is_empty() {
                    format!("{label} · {state}")
                } else {
                    format!("{label} · {hint} · {state}")
                });
            }
            _ => {}
        }
    }
    out.join("\n\n")
}

/// 跟 [`Artifact`] 是两路数据：`Artifact` 是「动了Projecty**实体**」（后端 operation_logs，
/// 只有写操作有）；这个是「**调了什么工具**」（agentd 进程内 rig 流直接给的，读写都有）。
/// 流程图把两路都画上，用户才能看到「这轮它到底干了什么」的完整轨迹 —— 纯读/查的活
/// 没有 Artifact，但有一串 ToolCallRecord（2026-10-18 用户报「MCP 一调用流程图就没了」）。
/// 链里工具结果完整原文的存盘上限（字符数）。
///
/// 工具结果本来就是模型上下文的一部分，正常上限远够不着；这是给失控输出（把整个
/// 目录树 cat 进来之类）的保险丝。撞线 ⇒ 不存完整版，链标 `complete=false`。
pub(crate) const TOOL_RESULT_FULL_MAX: usize = 64_000;

#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct ToolCallRecord {
    /// rig 给的调用 id（`ToolResult.call` 回标成败靠它对上）。
    pub id: String,
    /// 工具名（`get_task` / `run_command` / `create_task` / …）。
    pub name: String,
    /// 参数预览（单行、截断过；跟左栏工具行一个待遇）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub hint: String,
    /// **完整参数 JSON**（`run_command` 的整条 command、`edit_file` 的路径+内容、…）。
    /// `hint` 截成 60 字单行看不清，2026-10-21 用户：「这些工具我想看看它实际的执行命令但目前点击无法展开」。
    /// 界面默认不显示，点工具行展开的就是它（pretty-print）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<serde_json::Value>,
    /// 工具结果的短预览（成功 / 失败都有；长结果按字符截断）。默认折叠，点开工具行再看。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    /// 工具结果的**完整原文**（成功与失败都是）。只有会话链用（2026-11-14 迁移第①步）：
    /// 模型当年收到的就是完整字节，链真源里也得是 —— `result` 那 2000 字只够界面回显。
    ///
    /// `skip_serializing`：序列化（前端载荷 / history 落盘）一律**不带**，只有内存里的
    /// 这一份给会话链用；`default` 让老记录照常反序列化。超过 [`TOOL_RESULT_FULL_MAX`]
    /// 字符的极长结果**不存**：链侧退回短预览并标 `complete=false` —— 宁可诚实地
    /// 说「这条不完整」，也不让真源悄悄变成另一个截断版。
    #[serde(skip_serializing, default)]
    pub full_result: Option<String>,
    /// 分类（`None` = 普通工具）：`Some("file")` = 这步在**改本地文件**（`edit_file` / `write_file`），
    /// 前端据此在对话流里把它画成「变更卡片」（带 diff 占位），不是一行徽章（2026-10-18 用户：
    /// 「每一次工具调用的变更（文件修改/创建）是在对话中显示」）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// 这一步产生的 **unified diff**（只有文件写类、成了才有）：对话流变更卡片里直接显示对比
    ///（2026-10-18 用户：「对话中文件变更的对比是要在对话内部显示」）。从工具结果里抠出来的，
    /// `edit_file` / `write_file` 成功时返回的 JSON 里带 `diff` 字段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
    /// 结果回来了吗、成了吗：`None` = 还在跑 / 没回；`Some(false)` = 成；`Some(true)` = 败。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    /// 败了的话，错误原文（**只有败了才有**）：对话流里工具行标红 + 点击展开的就是它，
    /// 不再单独铺一条大错误行（2026-10-21 用户：「工具出错没必要用这么明显的条目显示错误」）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// 调用发起时刻（RFC3339，UTC）。
    pub at: String,
    /// 结果回来时刻（RFC3339，UTC）。`None` = 还在跑 / 没等到结果。
    ///
    /// ⚠️ 跟 `at` 成对：有它才能算出**单个工具**花了多久，把「模型慢」和「工具慢」
    ///    分开。外部 CLI 的 [`ToolEvent`] 早就有 `duration_ms`，内置工具以前没有。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    /// 从发起到结果回来多少毫秒（`finished_at - at`）。只在结果回来那一刻算一次。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// 这一步的工具结果里**带着一张图**（`read_file` 读到图片 → 多模态工具结果）。
    ///
    /// 2026-11-14 用户：「如果截图 / 读取了图片，完全看不到，只能有路径吗？」
    /// 以前结果里的图片块在写进记录时被丢掉了（`result` 只收 `as_text()` 那几段），
    /// 界面就只剩一句「图片 xxx 已随本次工具结果提供」—— 用户既看不到图，也不知道截得对不对。
    /// 现在只记**指针**（路径 + mime），图本身不落库：`GET /api/runs/media` 现读现给。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<ToolImage>,
}

/// 一步工具结果里带出来的那张图（见 [`ToolCallRecord::image`]）。
///
/// ⚠️ `path` 是**工具当时看到的那一条**（相对工作目录或绝对），只由后端写。
///    界面拿图只能走 `GET /api/runs/media?…&call=<id>`，那条接口只认这里记下的路径，
///    不接受调用方传路径 —— 否则就成了「随手拿 token 读全盘」。
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct ToolImage {
    pub path: String,
    /// `image/png` 这类。取不到（不认识的扩展名）就是空串，界面按路径自己判。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub mime: String,
}

/// 瀑布图的一根条（诊断面板「执行详情」）：一次模型调用 / 一段上下文压缩 / 一段重试退避。
///
/// 工具调用**不**在这里 —— [`ToolCallRecord`] 已经记了精确的起止（`at` / `duration_ms`），
/// 瀑布图把两份拼在一起：`trace` 补「模型在干嘛」，`tool_calls` 补「工具在干嘛」，
/// 合起来才是这一轮完整的时间轴。
///
/// ⚠️ 跑的过程中在内存（`Status::traces`）边跑边记，收尾时 `finish_run` 搬进记录落盘 ——
///    老记录回看也画得出（跟 `tool_calls` 同一个生命周期）。
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct TraceSpan {
    /// `model`（等模型 / 生成）/ `compact`（上下文压缩，也是一次真实模型调用）/
    /// `retry`（失败后的退避等待）。界面按 kind 选颜色和名字。
    pub kind: String,
    /// 人话标签：`上下文压缩`、`退避 4s`…。`model` 段留空 —— 「第几次调用」界面自己数。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    /// 开始时刻（RFC3339，UTC）。⚠️ 可能**早于** `RunRecord.at`：起跑前的压缩发生在
    /// 落「运行中」之前，界面上把偏移钳到 0 就行。
    pub at: String,
    /// 结束时刻。`None` = 还开着（正在跑的那段，瀑布图上画到「现在」）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    /// 这段多少毫秒。只在结束那一刻算一次。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// 这次模型调用报回来的用量（`CompletionCall`，rig 每次调用报一笔）——
    /// 每根「模型」条都能标自己的花费，瀑布图才知道慢的那根烧了多少 token。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_input_tokens: Option<u64>,
    /// 这段模型调用**失败了**（失败的那根标红，后面通常跟一根 `retry` 条）。
    #[serde(default, skip_serializing_if = "is_false")]
    pub failed: bool,
}

/// 外部 CLI 经 mcp-adapter 上报的一次工具调用（start / end 两帧合并成一条）。
///
/// 跟 [`Artifact`] 的区别：Artifact 来自后端审计（**只有写操作**）；这个是本机适配器
/// 直接推来的（**读写都有**、开始就能显示）。右栏「动态」把两路按时间合并 ——
/// 用户要的是「这一轮它到底调了什么、结果是什么」，只读查询也算。
#[derive(Debug, Clone, Default, Serialize, serde::Deserialize)]
pub struct ToolEvent {
    /// 适配器生成的调用 id（start / end 两帧靠它合并）。
    pub id: String,
    /// 发起时刻（RFC3339）。
    pub at: String,
    /// 结果回来时刻；`None` = 还在跑。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    pub tool: String,
    /// 参数 JSON 预览（适配器截断过的字符串）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<String>,
    /// `None` = 还在跑 / `false` = 成 / `true` = 败。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    /// 结果预览（截断）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// 哪条会话发起的（agentd 拉起终端时注入；空 = 认不出）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
}

/// 一个终端会话的归属：哪条连接、哪条会话。外部工具上报靠它挂到正确的位置。
#[derive(Debug, Clone, Default)]
pub struct TermBinding {
    pub connection: Option<String>,
    pub thread_id: Option<String>,
}

/// 一次执行的「产物」：agent 在本次执行期间对后端做的**一次实体变更**。
///
/// 数据来自后端 `GET /agent/activity` —— 也就是 `operation_logs` 里
/// `api_key_id` = 本连接那把 Key 的行。agent 改实体**不经过 agentd**
/// （它自己按 stdio 接 `projecty-mcp` 打后端），所以这是唯一能看到「它干了什么」的口子。
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct Artifact {
    /// `operation_logs.id`。
    pub id: String,
    /// 发生时刻（RFC3339，UTC）。
    pub at: String,
    /// `module.action`，如 `task.update`。
    pub action: String,
    /// `task` / `wiki` / `project` / `comment` / …
    pub target_type: String,
    /// 卡片标题（后端已 resolve 的人话），如「ALT3-3 子任务 #2」。
    pub label: String,
    /// 一句话人话描述，如「Agent 更新了任务 ALT3-3 "…"」。
    pub human_summary: String,
    /// 状态流转的「从」（只有改状态的行才有）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_status_name: Option<String>,
    /// 状态流转的「到」。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_status_name: Option<String>,
    /// 详情弹窗的原始载荷（`diff` / `snapshot` / `diff_display` / `risk_flags`…）。
    /// 后端 `OperationLogView` 原样留着，界面照着审计页那套渲染。
    pub detail: serde_json::Value,
}

/// 「这一段变更值是给人读的正文」的**唯一判据**（要不要给它渲染 markdown）。
///
/// 按后端 `field_label` 给中文标签筛：`body`→「内容」（评论）、`description`→「描述」
/// （任务/项目正文）。这两个字段产品上就是 markdown（`comment_task` 的说明写着「纯文本或
/// Markdown」）。其余字段 —— 状态、负责人、日期、标题、开关 —— 是**标签值**，
/// 走一遍 markdown 只是白折腾，`2026-11-04` 还可能被当列表吃掉。
fn is_prose_diff(label: &str) -> bool {
    matches!(label, "内容" | "描述")
}

/// 给「动态」里**正文类**的变更字段补上 markdown 渲染结果（就地写进 `diff_display[].html`）。
///
/// ⚠️ 放在**读**的时候（`ui::get_feed`）而不是入库的时候：渲染是展示不是数据 —— 渲染器以后
///    改了，历史跟着变好，而不是留一份渲染坏了的在盘上（和 `with_markdown` 同一套道理）。
/// ⚠️ 只给正文渲染（判据 `is_prose_diff`），其余字段是标签值：`进行中 → 已完成` 走一遍
///    markdown 是白折腾，`2026-11-04` 这种还可能被吃成列表。
/// ⚠️ 渲染器就是全产品那一份 `files::md_to_html`（丢掉原始 HTML、剥掉危险 scheme ⇒ 界面才敢
///    `{@html}`）；这里**不自己解析 `旧 → 新`** —— 一段正文里出现箭头太常见，拆了就是切坏。
pub(crate) fn render_feed_prose(items: &mut [Artifact]) {
    for it in items {
        let Some(arr) = it
            .detail
            .get_mut("diff_display")
            .and_then(|v| v.as_array_mut())
        else {
            continue;
        };
        for d in arr.iter_mut() {
            let Some(obj) = d.as_object_mut() else { continue };
            let label = obj.get("label").and_then(|v| v.as_str()).unwrap_or("");
            if !is_prose_diff(label) {
                continue;
            }
            // 值不是字符串（老数据 / 后端换了形态）⇒ 不动：渲染个空串上去，界面会画一个
            // 空正文，比「没有 html、退回纯文本」更糟。
            let Some(value) = obj.get("value").and_then(|v| v.as_str()) else {
                continue;
            };
            obj.insert(
                "html".to_owned(),
                serde_json::Value::String(crate::files::md_to_html(value)),
            );
        }
    }
}

/// 触发这次执行的原始事件 —— 流程图的**起点**。
#[derive(Debug, Clone, PartialEq, Serialize, serde::Deserialize)]
pub struct Trigger {
    pub event_type: String,
    /// 定时任务触发时是哪个 job（`schedules::Job::id`）；人开口 / 事件来的为 `None`。
    /// `#[serde(default)]`：老记录没有这个字段，照常读。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wiki_id: Option<String>,
    #[serde(default)]
    pub actor_name: String,
    #[serde(default)]
    pub summary: String,
}

/// 「上文」里的**一轮**：一次内置执行 + 那一轮的 AI 输出。
///
/// 界面打开一条历史会话时，把它所在线程里**之前的每一轮**摆出来（`run.prompt` 是
/// 我那句原话，`lines` 是那一轮 AI 说过的话）—— 2026-10-16 用户报「点历史会话，
/// 之前的对话记录没有回显」，缺的就是这条路。
#[derive(Debug, Clone, Serialize)]
pub struct ThreadTurn {
    pub run: RunRecord,
    pub lines: Vec<LiveLine>,
    /// 这一轮 agent 调的工具（含入参/出参/diff）—— 回显时工具行可展开、文件可点右侧打开、
    /// 变更数可展开 diff。来自落盘的 `run.tool_calls`（2026-10-21：不再只给最后一轮）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCallRecord>,
    /// 诊断面板「执行详情」的瀑布图需要哪几段：来自落盘的 `run.trace`（2026-11-15 起）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trace: Vec<TraceSpan>,
}

/// 「执行视图」要的一整包：这次执行的记录 + 它的产物卡片 + AI 的实时输出。
///
/// ⚠️ 产物**只在内存**，所以只能通过这里（`/api/runs`）拿 —— `/api/status` 是
/// 5 秒一次的高频轮询，把几百 KB 的产物塞进去不值当。
#[derive(Debug, Clone, Serialize)]
pub struct RunDetail {
    #[serde(flatten)]
    pub run: RunRecord,
    pub artifacts: Vec<Artifact>,
    /// 产物超过 `ARTIFACTS_PER_RUN` 被截断过 —— 界面要**明说**，不能静默丢。
    pub artifacts_truncated: bool,
    /// 这次执行里 agent 调的每一步工具（含 MCP 读写、本地命令；`Artifact` 只有实体变更）。
    /// 流程图把它和产物一起画上，纯读/查的活也有完整轨迹。只在内存（跟产物一个待遇）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCallRecord>,
    /// 瀑布图的每一段（诊断面板「执行详情」）：内存优先（正在跑的实时），回落落盘。
    /// 小结构，瘦轮询也带得动 ⇒ 不跟 `with_tool_calls` 挂钩。
    pub trace: Vec<TraceSpan>,
    /// **AI 的实时输出**：界面执行视图左侧那一栏。
    ///
    /// 来源有两条，界面不用关心是哪条：
    /// - 还在跑（或本次进程跑完还没被挤掉）⇒ 内存里那份**边收边解析**的缓冲（`Status::live`）；
    /// - 重启后从 jsonl 加载回来的老记录 ⇒ 拿落盘的 `stdout` 现解析一遍（`stream::parse_lines`）。
    pub lines: Vec<LiveLine>,
    /// `lines` 被上限截断过（只留了最新的一段）。
    pub lines_truncated: bool,
    /// `lines` 的**版本号**：每往 live buffer 推一步 +1。SSE 增量推送靠它对账 ——
    /// 前端收到的版本不连续 ⇒ 丢弃本地副本全量重拉，杜绝「悄悄丢一段」。
    pub lines_version: u64,
    /// 这次执行里**等用户确认**的操作（AI 想动手、人还没答）。
    /// 工具协程挂在这些条目上；用户在界面点了允许/拒绝才放行（见 `assistant::approval`）。
    pub approvals: Vec<crate::assistant::approval::ApprovalInfo>,
    /// 这个工作目录下**还在跑 / 刚跑完**的常驻进程（助手 `run_command` 起的 dev server 之类）。
    /// 界面收在输入框**底栏**那枚「后台任务」胶囊里，点开才是列表（见 `crate::background`）。
    #[serde(default)]
    pub background: Vec<crate::background::TaskInfo>,
    /// 助手 `open_browser` 工具推来的、这一拍要右侧浏览器面板打开的地址（drain：取过就清空）。
    /// 界面按端口各开一个浏览器 tab。空 = 没有待打开的（`skip_serializing_if` 不序列化空 vec）。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub web_urls: Vec<String>,
    /// 终端类执行：**距最后一次输出过了多少秒**（`None` = 不是终端执行 / 终端已经收掉了）。
    /// 界面用它显示「空闲 Y 秒」；`>= IDLE_SECS` 时 `run.status` 已经是 `idle` 了。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idle_secs: Option<u64>,
    /// 这条会话所在的**线程**（同连接 + 同工作目录的内置会话）：选中这条之前的每一轮，
    /// **最后一轮就是它自己**。空 = 没带 `?thread=1`、或这条就是第一轮（没有上文）。
    /// ⚠️ **只含同一条会话**（`thread_id` 相同）—— 另开一条会话时，别的会话聊过的
    ///    内容不会混进来（2026-10-20 用户报的串会话）。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub thread: Vec<ThreadTurn>,
    /// **上下文占用**（内置会话）：最近一次真的发出去的那次请求吃了多少 token（模型
    /// 提供方报的）、用户给这个模型配的窗口多大、这次组装是否压缩过。
    /// 界面输入框旁边那条进度读它 —— 进度条只认这里，没有第二份数。
    /// 只在带 `?thread=1` 那一拍给（线程是静态的，占用跟着线程走，没必要每拍重算）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<crate::assistant::ContextUsage>,
    /// **会话级上下文摘要**（`Thread.compaction`）—— 跟模型实际读的是同一份真源，
    /// 不属于任何一轮：撤回某一轮不会让它消失（除非摘要点那批轮被撤，见 `rewind_run`）。
    /// 界面右上角「会话信息」chip 展开后读它，而不是读轮级那份 `compressed_summary`
    /// （那份随轮走，撤回产生压缩的那一轮就跟着没了，用户会以为压缩没了）。
    /// 只在带 `?thread=1` 那一拍给（跟 `context` 同源：算占用时已经读过它，零额外成本）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_summary: Option<SessionSummary>,
}

/// 会话级摘要给界面的视图（`RunDetail.context_summary`）。
/// 正文用后端唯一的 `md_to_html` 现渲，前端不另写 md 渲染。
#[derive(Debug, Clone, Serialize)]
pub struct SessionSummary {
    /// 摘要正文（六段 + 最近一条请求原样复述）。
    pub summary: String,
    /// `summary` 的 HTML（后端现渲，读时生成、不落盘）。
    pub summary_html: String,
    /// 折进摘要的最后一轮 run id（"折到哪为止"）—— 只给界面判断用，不参与展示。
    pub through_run: String,
    /// 压的时刻（ISO8601）。
    pub at: String,
}

/// 一次执行的「AI 输出」缓冲。
#[derive(Debug, Clone, Default)]
struct LiveBuf {
    lines: Vec<LiveLine>,
    /// 这一轮**说过的正文**，只跟着正文长 —— 下面那份 `lines` 会被上限裁头，这一份不会。
    ///
    /// ⚠️ 为什么要单独攒：撞轮次上限那一次的收尾是三段话（已经做完的 / 停在哪儿 / 还剩什么），
    ///    一轮几十次调用之后 `lines` 早就从最前面丢过一轮，「说了什么」恰恰在被丢的那一段里
    ///    ⇒ 用户看到的回答从半句开始（2026-11-05 实测：整段正文 900 字，① 那一段整段没了）。
    prose: String,
    /// `lines` 里的总字节数 —— 维护着走，别每次重算（逐字增量时这里被调得很勤）。
    chars: usize,
    truncated: bool,
    /// 从 `lines` 头上被挤出去的行 —— 界面不看了，**回显要从头开始**，所以留着落盘。
    ///
    /// ⚠️ 只会从头挤，而 `stream::apply` 只往最后一行续字 ⇒ 被挤出去的行已经定型，
    ///    存下来之后不会再变。这样不用为落盘再维护一份完整副本，正常执行零额外开销。
    spilled: Vec<LiveLine>,
    spilled_chars: usize,
    /// 连落盘那份也撞了 [`PERSIST_CHARS_MAX`]（只有失控 agent 才可能）。
    spilled_truncated: bool,
    /// 推进行数 —— SSE 增量的「版本号」（每步 +1，前端据此发现丢事件）。
    version: u64,
}

impl LiveBuf {
    /// 收一步（`Step::Push` 新起一行 / `Step::Append` 接到上一行后面）。
    fn push(&mut self, step: Step) {
        self.version += 1;
        let before_len = self.lines.len();
        let before_last = self.lines.last().map_or(0, |l| l.text.len());
        self.keep_prose(&step);
        crate::stream::apply(&mut self.lines, step);
        if self.lines.len() > before_len {
            self.chars += self.lines.last().map_or(0, |l| l.text.len());
        } else {
            let after_last = self.lines.last().map_or(0, |l| l.text.len());
            self.chars += after_last.saturating_sub(before_last);
        }
        // ⚠️ 超上限**从最前面丢**：用户盯着看的是最新那一头，砍尾巴等于把界面砍空了。
        //    只裁 `lines`（那是「过程」那一栏）；`prose` 是有边的东西，不裁。
        while self.lines.len() > LIVE_LINES_MAX
            || (self.chars > LIVE_CHARS_MAX && self.lines.len() > 1)
        {
            let dropped = self.lines.remove(0);
            self.chars = self.chars.saturating_sub(dropped.text.len());
            self.truncated = true;
            self.keep_spilled(dropped);
        }
    }

    /// 界面挤掉的行收进「落盘那份」。上限比界面高一个量级 —— 真撞了就从最前面丢，
    /// 并立 `spilled_truncated`，让界面至少知道开头没存全。
    fn keep_spilled(&mut self, line: LiveLine) {
        self.spilled_chars += line.text.len();
        self.spilled.push(line);
        while self.spilled_chars > PERSIST_CHARS_MAX && self.spilled.len() > 1 {
            let dropped = self.spilled.remove(0);
            self.spilled_chars = self.spilled_chars.saturating_sub(dropped.text.len());
            self.spilled_truncated = true;
        }
    }

    /// 这一轮**从头到尾**的渲染后时间线（界面那份 + 被挤出去的那些）。
    ///
    /// ⚠️ `html` 一律不带：那是读的时候现渲染的（`with_markdown`），存下来既占地方
    ///    又会变成过期快照。
    fn full_lines(&self) -> (Vec<LiveLine>, bool) {
        // 「压缩中」/「重试中」是给正在看的人的一帧实时状态，不是这一轮发生过的事实：
        // 压完会有 `KIND_COMPACT` 顶上；重试成功模型接着吐正文，压失败 / 被停则事实都不成立。
        // 终帧和落盘都只留事实，免得回看时挂着一条永远转圈的 loading。
        let keep = |l: &LiveLine| l.kind != KIND_COMPACTING && l.kind != KIND_RETRYING;
        let mut all = Vec::with_capacity(self.spilled.len() + self.lines.len());
        all.extend(
            self.spilled
                .iter()
                .filter(|l| keep(l))
                .map(|l| LiveLine::new(&l.kind, l.text.as_str())),
        );
        all.extend(
            self.lines
                .iter()
                .filter(|l| keep(l))
                .map(|l| LiveLine::new(&l.kind, l.text.as_str())),
        );
        (all, self.spilled_truncated)
    }

    /// 这一步是不是正文，是的话照 `apply` 的同一套规矩攒进 `prose`。
    ///
    /// ⚠️ 判据必须跟 [`crate::stream::apply`] 一致：它只在上一行是正文/思考时把增量接上去，
    ///    否则另起一行 —— 这里跟着它走，两份东西才不会各说各话。
    fn keep_prose(&mut self, step: &Step) {
        match step {
            Step::Push(line) if line.kind == KIND_TEXT => self.push_prose(&line.text),
            Step::Append(delta) => match self.lines.last() {
                // 接在正文行尾巴上：连着走，不补换行。
                Some(last) if last.kind == KIND_TEXT => self.prose.push_str(delta),
                // 接在思考行尾巴上（思考不进正文）—— 一个字都不攒。
                Some(last) if last.kind == KIND_THINK => {}
                _ => self.push_prose(delta),
            },
            _ => {}
        }
    }

    fn push_prose(&mut self, text: &str) {
        if !self.prose.is_empty() {
            // 一段正文被工具调用打断时会分成几行，行间补一个换行 —— 跟卡片上的段落分隔同一个。
            self.prose.push('\n');
        }
        self.prose.push_str(text);
    }

    /// 最后一行是正文时，把它的 **markdown 渲染结果**拿出来。
    ///
    /// ⚠️ **每帧都渲染、不再防抖**：以前这里有个 120ms 窗口，窗口内的 append 帧 `h=None`，
    ///    界面只能显示 120ms 前那份 html，逐字累加的 text 被盖住 ⇒ 正文「一段一段蹦」，
    ///    而思考行没有 html 走纯文本反而是逐字的（2026-11-21 用户报）。
    ///    当初防的是「每 token 重建整块 DOM 打死主线程」，但 2026-11-15 的前端 rAF 帧泵
    ///    已把一帧内的 append 合并成一次、且只重建尾块（`htmlBlocks` 稳定前缀），防抖的
    ///    必要性没了，只剩副作用。pulldown-cmark 渲染一行几百字是微秒级，不是瓶颈。
    /// ⚠️ 思考 / 工具 / 原始行**没有** html（与 `with_markdown` 同一判据）。
    fn html_now(&self) -> Option<String> {
        let last = self.lines.last()?;
        (last.kind == KIND_TEXT).then(|| crate::files::md_to_html(&last.text))
    }
}

/// 子代理的一步**增量** —— 独立 SSE（`/api/runs/subagent-stream`）推给右栏「子代理」。
///
/// ⚠️ 不混进主回复的 `LiveEvent`：子代理逐字吐，混进去等于给中栏订阅端每 token
///    塞一条它立刻要丢的帧，还可能把正文帧挤出 512 格的广播缓冲。落盘仍然是
///    `Recorder` 按 400 字攒一批（历史回看读那份），这里只管「现在看到了什么」。
#[derive(Debug, Clone, Serialize)]
pub struct SubStepEvent {
    pub run_id: String,
    /// 哪一次子代理（`sub-3`），前端按它归堆。
    pub id: String,
    pub task: String,
    /// `task` / `text` / `think` / `tool` / `err`。
    pub kind: String,
    pub text: String,
}

/// live buffer 的一步**增量** —— SSE（`/api/runs/stream`）推给界面的东西。
///
/// 前端持有同一份 `lines` 副本：`append=false` 新起一行，`true` 接到最后一行后面
/// （判据与 `stream::apply` 同一个）；`v` 必须正好是本地版本 +1，否则全量重拉。
#[derive(Debug, Clone, Serialize)]
pub struct LiveEvent {
    /// 哪次执行。
    pub run_id: String,
    /// 推送后的版本号。
    pub v: u64,
    /// 推送后 `lines` 的总行数（前端比它多 ⇒ 从行头裁：服务端刚裁过上限）。
    pub n: usize,
    /// 接到最后一行后面（true）还是新起一行（false）。
    pub append: bool,
    /// 种类（`text` / `think` / `tool` / `raw` / `err`；`tool-result` 是「该补详情」的信号）。
    pub k: String,
    /// 这一片的原文。
    pub t: String,
    /// 正文行的 markdown 渲染结果（只有正文、且过了防抖窗口才有）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub h: Option<String>,
    /// **终帧**：这一轮说完了，`lines` 是终态正文的整份快照（不是增量）。
    ///
    /// 为什么需要它：增量的版本号只在「一帧接一帧」时能对账，流什么时候断、断在
    /// 哪一帧之后，客户端完全无从得知 —— 于是「说没说完」只能靠事后拉一次详情去猜
    /// （比对字数 / 覆盖回退）。终帧把这个判断变成确定事件：收到 = 正文到此为止，
    /// 客户端整份覆盖即可收流；收不到 = 这条流不算走完，才走兜底。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end: Option<EndBody>,
}

/// 终帧的载荷（见 `LiveEvent::end`）。
#[derive(Debug, Clone, Serialize)]
pub struct EndBody {
    /// 终态正文，整份。
    pub lines: Vec<crate::stream::LiveLine>,
    pub truncated: bool,
}

/// 一条**等用户确认/回答**的操作：工具协程挂在 `tx` 上，用户在界面点了才放行/答。
struct ApprovalPending {
    /// 哪次执行（决定往它的 AI 输出里记一行）。
    run_id: String,
    /// 工作区根 —— 「不再问」记忆按工作区 + 类型 + 对象认，换个目录要重新问。
    root: PathBuf,
    info: crate::assistant::approval::ApprovalInfo,
    /// 老确认框（允许/拒绝）⇒ 收到 `"true"`/`"false"`；`ask_user` 问答题 ⇒ 选中选项的原文。
    /// 用 String 一个类型通吃，bool 那边 `"true".parse()` 即还原。
    tx: oneshot::Sender<String>,
}

/// 全局「等你答」队列里的一条：确认框 / 题卡本身，**加上它挂在哪一轮、哪条会话**。
///
/// 为什么要带这份上下文（2026-11-01）：待答条目是**进程级**的一张表，可界面只在
/// 「当前选中的那一轮」上画确认框 —— 用户在看别的会话、别的 hub 时，卡住的那条完全隐形。
/// 「在钉钉群里安排了任务，一直没回复，打开Projecty才发现原来在等授权」就是这件事。
#[derive(Debug, Clone, Serialize)]
pub struct PendingAsk {
    /// `id` / `kind` / `summary` / `options` / `at` 原样摊平（界面一份形状）。
    #[serde(flatten)]
    pub info: crate::assistant::approval::ApprovalInfo,
    /// 哪条连接 —— 跳过去要先切连接（答复本身不要连接：`/api/approvals/resolve` 只认 id）。
    pub connection: String,
    pub run_id: String,
    /// 这一轮所在的会话；`None` = 这一轮还没落成会话（新会话的第一轮），界面只答不跳。
    pub thread_id: Option<String>,
    /// 那一轮在干什么（用户那句话的开头）—— 浮层得说清「是哪件事在等你」。
    pub session: String,
}

/// 浮层上那句「哪件事在等你」：用户在那一轮的原话开头（40 字以内）。
/// 没有原话（定时任务 / 事件自动执行那些）⇒ 空串，界面退回连接名去说。
fn session_label(r: &RunRecord) -> String {
    let raw = r.prompt.clone().unwrap_or_default();
    let s = raw.trim();
    let cut: String = s.chars().take(40).collect();
    if s.chars().count() > 40 {
        format!("{cut}…")
    } else {
        cut
    }
}

/// 助手让**右侧内置浏览器**干一件事、等界面把结果回投过来。
///
/// 形状照 `ApprovalPending`，但**是另一张表**：那张是「等人点头」，条目会渲染成确认框；
/// 这条是「等页面回话」，界面上没有任何要人按的东西 —— 混进去就是凭空一枚假确认框。
struct BrowserCmdPending {
    /// 哪次执行（决定往它的 AI 输出里记一行）。
    run_id: String,
    info: BrowserCmd,
    /// 界面投回来的**结果原文**：探针那段 JSON，或一句失败原因。
    tx: oneshot::Sender<String>,
}

/// 一条待执行的浏览器指令（也是 `GET /api/browser/cmds` 给界面的形状）。
#[derive(Debug, Clone, Serialize)]
pub struct BrowserCmd {
    pub id: String,
    /// 读：`inspect` = 按选择器取一份元素档案（盒 + 计算样式 + 文本 + HTML 片段）；
    /// `list` = 这个选择器命中几个、各是什么；`console` = 读页面攒下的报错。
    /// 动：`click` / `fill` / `press` / `scroll`（见 `assistant::local` 的 `browser_act`）。
    pub action: String,
    /// CSS 选择器。`console` 用不上 ⇒ 空串。
    pub selector: String,
    /// 动作要写进去的东西：`fill` = 文本，`press` = 按键名；其余动作与所有读动作留空串。
    pub value: String,
    /// 要在**哪个页面**上取。界面拿它认 tab（浏览器 tab 的 id 就是 `browser-open-<url>`），
    /// 所以这条必须跟界面上那个 iframe 的地址对得上 —— 对不上就没人执行，工具会超时。
    pub url: String,
    /// RFC3339。
    pub at: String,
}

/// 待确认条目的 id —— 进程内认条目用它，**同一个值还会被当成企微模板卡的 `task_id`**。
///
/// ⚠️ 企微要求 `task_id` 在**同一应用内永久唯一**（用过的不回收）：只按进程内自增
///    （`ap-1`、`ap-2`…）重启就重号，同一张卡第二次直接被拒 —— errcode 42014
///    「taskid has existed」。2026-10-31 用户实测：重启后群里再也收不到选项卡。
///    所以前缀带上进程启动时刻（毫秒），跨重启也不会撞。
fn next_approval_id() -> String {
    static N: AtomicU64 = AtomicU64::new(1);
    static BASE: std::sync::OnceLock<u128> = std::sync::OnceLock::new();
    let base = *BASE.get_or_init(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    });
    approval_id(base, N.fetch_add(1, Ordering::Relaxed))
}

/// [`next_approval_id`] 的纯逻辑部分 —— 只允许 `[0-9A-Za-z_-@]`、≤128 字节（企微的规矩）。
fn approval_id(base: u128, n: u64) -> String {
    format!("ap-{base}-{n}")
}

/// 一条执行的**运行时真值** —— 「这一轮还在不在跑」全进程只认这张表。
///
/// 以前这件事散在四处：`procs`（pid / 停止意图）、`unattended`（无人值守）、
/// `no_approver`（没人能批授权）、`claims`（会话占位）。四处各清各的，漏清一处就是
/// 「执行早就结束了，界面还转圈 / 这条会话永远删不掉」。现在合成一张表：
/// **建表在 `start_run` 之前，销表靠 [`RunGuard`] 的 Drop**，三种执行形态只是
/// [`LiveKind`] 不同的值。
struct LiveRun {
    conn: String,
    thread: Option<String>,
    kind: LiveKind,
    /// 人点过「停止执行」—— 进程退出后据此把结果写成 `stopped` 而不是 `failed`。
    stop_requested: bool,
    /// 为什么停的（「已手动停止」/「无人值守单轮超时…」）—— 结束状态里照抄，
    /// 别让 watchdog 停的轮次也显示成「手动停止」。
    stop_reason: Option<String>,
    /// 无人值守（定时任务 / 事件自动执行）：要授权的操作直接拒。
    unattended: bool,
    /// 没人能批授权（群机器人 + 内置助手）：`ask_user` 照等，授权直接拒。
    no_approver: bool,
    /// 建表时间 —— 只用来清「标了但一直没起跑」的残留（见 `prune`）。
    started: Instant,
}

impl LiveRun {
    fn pending() -> Self {
        Self {
            conn: String::new(),
            thread: None,
            kind: LiveKind::Starting,
            stop_requested: false,
            stop_reason: None,
            unattended: false,
            no_approver: false,
            started: Instant::now(),
        }
    }
}

/// 这一轮现在是**什么形态**在跑（决定「停止」怎么使劲、判活看哪张表）。
#[derive(Clone, Copy, PartialEq, Eq)]
enum LiveKind {
    /// 已占了 run id，还没挂上进程 / 终端（拼上文、拿并发票的那一段）。
    Starting,
    /// 进程内执行（内置助手）：没有子进程，停止靠协作式取消。
    Builtin,
    /// 外部子进程（ACP / 后台命令共用的 pid 形态）。
    Pipe(u32),
}

/// 「谁占着这条会话 / 这个定时任务」的**占位**，跟 [`LiveRun`] 同一张表、同一把锁。
///
/// ⚠️ 占位和「跑起来」之间隔着拿并发票、拼上文几百毫秒。分两张表查就有窗口：
///    两个触发同时查完、同时去拉起（2026-10-28 用户：同一会话同时只跑一轮）。
#[derive(Clone, PartialEq, Eq, Hash)]
enum LeaseKey {
    Thread(String, String),
    Job(String),
}

/// 运行时真值表：**还活着**（`runs`）+ **占了位还没跑**（`leases`）。
#[derive(Default)]
struct LiveTable {
    runs: HashMap<String, LiveRun>,
    leases: HashSet<LeaseKey>,
}

/// 某次执行的产物卡片集合。
#[derive(Debug, Clone, Default)]
struct ArtifactSet {
    items: Vec<Artifact>,
    /// 超过 `ARTIFACTS_PER_RUN` 被截断过。
    truncated: bool,
}

/// 输入框里的一枚 chip（只给界面回显气泡，**不喂模型**）。
///
/// ⚠️ 跟 `prompt` 里的文字分开存：`prompt` 是喂模型的整段（chip 已展开成路径 / 行号），
///    气泡要的是「输入框里长什么样」，所以这里只留画 chip 需要的那点信息。
#[derive(Debug, Clone, Default, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunChip {
    /// `file` / `dir` / `image` / `task` / `project` / `msg` / `el` / `console` / `term` / `skill` / `doc`
    pub kind: String,
    /// chip 上显示的字（文件名 / 「xxx · 第 3 页」/ 任务标题…）
    pub label: String,
    /// 相对工作目录的路径（file / dir / image / doc）—— 气泡里 hover 预览要用。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rel: Option<String>,
    /// 悬停预览用的其余字段（`text` / `at` / `lines` / `el` / `logs` / `size`…）原样透传。
    ///
    /// 这里只是**回显**，服务端一个字段都不读；前端 chip 以后再加内容，也不必回来改
    /// Rust 结构体 —— 不带着它们的话，气泡里的 hover 只能退回通用文件预览
    /// （pptx 之类拉不出正文，就只剩个文件名，2026-10-27 用户报）。
    #[serde(flatten)]
    pub extra: std::collections::BTreeMap<String, serde_json::Value>,
}

/// 用户输入框里的**原样**（气泡回显用）。
#[derive(Debug, Clone, Default, Serialize, serde::Deserialize)]
pub struct RunDisplay {
    /// 输入框里的文字；chip 处是占位符（`[文档 1]`、`[文件 1]`…）。
    pub text: String,
    /// 跟 `text` 里的占位符按类别顺序一一对应（同一类的第 N 个 ↔ 这一类第 N 枚 chip）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chips: Vec<RunChip>,
}

/// 这一轮**清单上的一步**（`set_steps` 报上来的，见 `assistant::local::set_steps_tool`）。
///
/// ⚠️ 它是**模型自己报的进度**，不是待办系统、也没人验证那步真做完了 ——
///    界面只把它当「这件事走到第几环」的坐标，措辞上也不许冒充成承诺（`STEPS_LABEL`）。
#[derive(Debug, Clone, Default, Serialize, serde::Deserialize)]
pub struct RunStep {
    /// 这一步要做什么（模型写的那句话，界面原样显示）。
    pub text: String,
    /// `todo` / `doing` / `done` 三态之一。别的值进不来（工具那侧先归一）。
    pub status: String,
}

/// 这一轮**执行中**用户插的一句话（`POST /api/runs/steer` 送进收件箱，
/// 执行循环在段界读到后注入上文，见 `assistant::run`）。
///
/// `applied` = 模型已经听到（注入发生的那一刻翻真）。跑完仍是 false 的 ⇒ 没生效
/// （撞顶 / 打转那一轮来不及听），界面照实说「未生效」，不静默丢。
/// **停止**那一轮例外：没生效的直接丢弃（停止就是停止，见 `finish_run`）。
#[derive(Debug, Clone, Default, Serialize, serde::Deserialize)]
pub struct RunSteer {
    /// 用户插的那句话（原样）。
    pub text: String,
    /// 送达时刻（RFC3339）。
    pub at: String,
    /// 模型听到了没有（段界注入时翻真）。
    #[serde(default)]
    pub applied: bool,
}

#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct RunRecord {
    /// 本次执行的唯一 id —— 界面「停止执行」靠它定位进程。
    /// ⚠️ 老记录（这个字段出现之前落的 jsonl）没有 ⇒ 空串。
    #[serde(default)]
    pub id: String,
    pub at: String,
    /// 结束时刻；还在跑时为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    /// `running` / `ok` / `failed` / `stopped`。
    /// ⚠️ 老记录没有 ⇒ `None`，界面按 `ok` 回推（见 `RunRecord::state`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    pub event_type: String,
    pub task_key: Option<String>,
    pub program: String,
    /// 这次执行在哪个目录里跑的（连接上的「工作目录」）。`None` = 没填，跟着 agentd 自己的目录。
    ///
    /// ⚠️ 落进记录里、而不是显示时去读配置：配置以后会被改，这条记录得留下**当时的事实**。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workdir: Option<String>,
    /// 这条会话的**文件访问档位**：`true` = 完全访问（敏感文件 / 目录外 / 删东西 / 丢改动都不问）。
    ///
    /// ⚠️ 跟 `workdir` 同一个理由 —— 落进记录、而不是显示时去读配置：配置以后会改，
    ///    这条会话得留下**当时的事实**。外部 CLI 跑的会话权限不由 agentd 管 ⇒ 恒 `false`。
    #[serde(default, skip_serializing_if = "is_false")]
    pub full_access: bool,
    pub ok: bool,
    pub detail: String,
    /// 这一轮 AI **说了什么**（从原始输出里捞出来的正文，`stream::KIND_TEXT` 那几行）。
    ///
    /// ⚠️ 为什么单独立一个字段，不让人去解析 `stdout`：正文外置在 `logs/<执行 id>.json`
    ///    之后，拼上文那一读只要「模型说过什么」，为它去打开几百个输出文件不值；
    ///    而且 `stdout` 是从中间截断的（`OUTPUT_CAP`），万一最后那句正文正好落在被砍掉的
    ///    那段里，这一轮的上文就整段没了 —— 正文必须在**收尾那一刻**单独存下来。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<String>,
    /// 触发这次执行的原始事件（流程图起点）。命令解析失败 / 老记录 ⇒ `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<Trigger>,
    /// 这次执行是在内嵌终端（PTY）里跑的 —— 界面左栏渲染终端，不是解析行。
    #[serde(default, skip_serializing_if = "is_false")]
    pub terminal: bool,
    /// 这次执行是 **ACP 协议**跑的（外部 CLI 的 ACP server，`acp_enabled` 开时）。
    ///
    /// ⚠️ 跟 `terminal` 互斥：ACP 把外部 CLI 的结构化输出喂进时间线（`lines` 有正文 /
    /// 思考 / 工具调用），表现跟内置助手一样，**不是**终端。界面必须按「消息列表 + 输入框」
    /// 渲染，而不是把这条会话当成「CLI 大终端」（否则 ACP 没有 PTY 可连 ⇒ 显示
    /// 「这条 CLI 已退出 · 挂回终端」，正文却是空的 —— 2026-11-20 用户实测）。
    /// 老记录没有这个字段 ⇒ `false`。
    #[serde(default, skip_serializing_if = "is_false")]
    pub acp: bool,
    /// 这次执行是**内置助手**（agentd 自己跑 agent loop，没有外部命令）跑的。
    /// 界面据此：不显示「命令」那一行（对它没意义），并给这条会话配一个「接着说」的输入框。
    /// 老记录没有这个字段 ⇒ `false`（外部 CLI 跑的）。
    #[serde(default, skip_serializing_if = "is_false")]
    pub builtin: bool,
    /// 这一轮**实际用的模型 id**：内置助手起跑时定；ACP 在 `session/new` 回报
    /// `configOptions` 后取 model 档的当前值补记（`set_run_model` → `finish_run` 继承）；
    /// 老记录 / 不报配置档的 agent ⇒ 缺省。
    ///
    /// ⚠️ 落进记录、而不是显示时去读配置：用户以后会换模型，这条记录得留下**当时的事实**
    ///    （跟 `workdir` / `full_access` 同一个理由）。界面上就是每条回复底部那枚模型名。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// 用户**原话**（只有内置助手的会话有）：这次执行是我敲了句什么跑起来的。
    ///
    /// ⚠️ 存「用户原话」而不是喂给模型的整段 prompt —— `runner::run_proactive` 会把事件
    ///    描述 / 补充指令拼进去，那是机器味；界面「上文回显」和模型续接都要的是「我说过什么」。
    /// ⚠️ 事件通道来的内置执行也写（内容是拼好的指令）—— 它同样是这条线程里的一轮。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// 这一轮**附带的文件**：相对工作目录的路径，按用户在输入框里放置的顺序。
    ///
    /// ⚠️ 给**界面**用的。`prompt` 里它们是裸路径（喂给模型的就是这个），气泡里却要把它们
    ///    还原成 chip（图标 + 文件名 + hover 预览）—— 光看 `prompt` 认不出哪段是附件、
    ///    哪段是用户自己打的字（`图片拼接.jpeg 帮我上传` 里只有前者是附件）。
    ///    老记录没有 ⇒ 空 vec，气泡退回纯文本（不迁移历史）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<String>,
    /// 输入框里**原样**的文字 + chip 列表（气泡按它回显，别再把喂模型的整段 prompt 摊给用户）。
    ///
    /// ⚠️ 老记录 / 外部 CLI 没有 ⇒ `None`，界面退回「`prompt` + `attachments`」的老口径。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<RunDisplay>,
    /// 这一轮**开始前**的工作区快照（`crate::snapshot` 打的 git tree hash）。
    ///
    /// ⚠️ 撤回靠它：没有这个字段（老记录 / 当时没装 git）就退不回去，界面据此
    ///    不显示撤回按钮 —— 不能给一个点了没用的按钮。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<String>,
    /// 这一轮**结束时**的工作区快照（同 `snapshot`，git tree hash）。
    ///
    /// 「本轮改动」卡片 / 「审阅」的右边界：有它 ⇒ diff 是 `snapshot → snapshot_end`
    /// **两棵树之间**的净变化，精确等于「这一轮引起的变更」；没有（老记录 / PTY 那种
    /// 没有明确结束时刻的路 / 当时没拍上）⇒ 回落 `snapshot → 当前工作区`，会把这一轮
    /// **之后**的改动也算进来 —— 2026-10-24 用户报的「每轮卡片一模一样、哪儿都在」
    /// 就是只有左边界没有右边界。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_end: Option<String>,
    /// 这条执行属于**哪条会话**（`crate::threads` 里的 id）—— **必填**。
    ///
    /// ⚠️ 2026-11-02 起它是**盘上的分文件单位**（`history/<连接名>/<会话 id>.jsonl`）：
    ///    一条轮次必须属于某条会话，没有「先挂在连接上、等以后归会话」这种中间态。
    ///    三种自动化都有自己那条会话（一条任务 / 一个群 / 无人值守各一条），人在界面上
    ///    发的每一条由 SPA 建会话时生成 id。
    pub thread_id: String,
    /// 这次执行里 agent 调的每一步工具（含**完整入参 `args`**、出参 `error`/`diff`）。
    ///
    /// 2026-10-21 用户：「工具调用的入参和出参最后都要能回显」—— 之前只放内存
    /// （`Status::tool_calls`），重启后回显拿不到 ⇒ 现在**落盘**。`finish_run` 落盘前从
    /// 内存搬进来。`#[serde(default)]`：老记录没有 ⇒ 空 vec（回显就只有工具名，没有可展开参数）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCallRecord>,
    /// 瀑布图的每一段（诊断面板「执行详情」）。过程中在内存，`finish_run` 搬进来落盘。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trace: Vec<TraceSpan>,
    /// 这次执行对应**外部 CLI 自己的那次会话**的原生 id（opencode 的 `ses_…`、
    /// claude 的 session uuid 等）。
    ///
    /// 「本机 CLI 会话 = 终端，回显 = 重新打开那个终端会话」（2026-10-22 用户拍板）：
    /// 有它才能用 `clients::resume_args` 拼出 `opencode --session <id>` 这类命令，
    /// 把这条执行挂回 CLI 自己的 TUI 接着聊 —— 而不是把 stdout 解析成我们的气泡。
    ///
    /// ⚠️ 管道模式从事件流里抠（`stream::extract_session_id`）；PTY 模式没有事件流，
    ///    由 `runner` 在结束时按 CLI 类型兜底（opencode 调 `session list`）。
    ///    内置助手恒 `None`；老记录没有这个字段 ⇒ `None`（界面不显示「接着聊」）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_session_id: Option<String>,
    /// 这一轮已被**撤回**（文件退回去了、对话轮次也截掉了）。
    ///
    /// ⚠️ 撤回会把这条 RunRecord 本身截掉，但机器人融合时间线要留一张「已撤回」的卡
    ///    （2026-10-23 用户：「撤回之后外部timeline中那个执行对应的卡片需要有revoke的状态」），
    ///    所以撤回时往历史里**补写一行同 id 的占位记录**（只带这个标记）。读侧同一 id 取
    ///    最后一条（`find` 的老口径）⇒ 占位行天然盖住被截掉的原记录。老记录没有 ⇒ false。
    #[serde(default, skip_serializing_if = "is_false")]
    pub revoked: bool,
    /// 这一轮**起跑前现压**进摘要的轮数（`None` = 这一轮没压）。
    ///
    /// `None` = 这一轮没压缩（或老记录）。界面拿它当「这一轮压过」的标记，在轮顶
    /// 画一条压缩阶段横栏；轮数不展示，用户要的是**时机**（2026-10-28 用户）。
    ///
    /// ⚠️ 必须**落进记录**，不能像 `ContextUsage` 那样读的时候现算：压缩是**当时**发生过
    ///    的一件事（之后历史还在长，同一轮今天打开和一周后打开算出来的数不一样）。
    ///    这里要的是当时的事实，同 `workdir` / `full_access`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compressed_dropped: Option<usize>,
    /// 这一轮压出来的那份**主线摘要正文**（压缩阶段横栏里摊开给用户看的）。
    ///
    /// ⚠️ 同 `compressed_dropped`：事件发生时的产物，必须落在轮次上。会话上那份
    ///    (`Thread.compaction`) 会被下一次压缩**覆盖**，翻旧轮次只能从这里读。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compressed_summary: Option<String>,
    /// `compressed_summary` 的 markdown 渲染结果（HTML），给轮顶那条落库压缩横栏用。
    ///
    /// ⚠️ 跟 `LiveLine.html` 同一套路：**读的时候现渲染、不落盘**。runner 构造时不填
    ///    （落盘 jsonl 里没有这一格），由 `run_detail` / `thread` / 群时间线出口补上。
    ///    这样渲染器改了，历史跟着变好，不存入已渲染的旧 HTML。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compressed_summary_html: Option<String>,
    /// 这一轮花掉的 **token**（输入 / 输出；一次执行所有模型调用的累计）。
    ///
    /// 只有内置助手有（模型提供方会报用量）；外部 CLI 不知道、老记录也没有 ⇒ `None`，
    /// 界面据此不显示这一项。`0` 也是有意义的（空回复），所以用 `Option` 区分「没报」。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    /// 上面那笔输入里有多少是**读缓存**（模型商报的；没报 = 缺省）。
    ///
    /// 跟 `input_tokens` 同一个口径：这是「真实用量」的一部分，不是另加一笔。
    /// 界面上拆开展示，别让人把累计输入当成上下文大小。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_input_tokens: Option<u64>,
    /// 这一轮**最后一次发出去的那次请求**吃了多少输入 token（模型提供方报的）——
    /// 「上下文已使用」那条进度的唯一事实源：一次请求真发了多大只有对面知道，估算不参与这件事。
    ///
    /// ⚠️ 别拿 `input_tokens`（累计）顶替：一轮调十次模型，累计是十次之和、能远超窗口；
    ///    单次那个才说明「上下文有多满」。历史只会越滚越长 ⇒ 平时「单次最大」就是「最后一次」；
    ///    中途压过一次则**从压之后重测**（见 `assistant::run` 的段界），旧峰值不再是现在的占用。
    ///    外部 CLI / 模型没报 ⇒ `None`，界面明说没数。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_input_tokens: Option<u64>,
    /// 这一轮**连不上的 MCP server**，一条一句：`名称（要起的命令）：错误原文`。
    ///
    /// ⚠️ 这件事必须摆在界面上，日志里那句 WARN 不算数（2026-11-04 用户：「内置 agent
    ///    根本不调用Projecty MCP 工具了，这是为什么」）—— 适配器路径不对 ⇒ 少 86 个工具，
    ///    而每一轮照跑、界面照旧「正常结束」，能力缺失对用户是**静默**的。
    /// 空 ⇒ 不落盘（老记录没有这个键，读回来同样是空）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_errors: Vec<String>,
    /// 这一轮的过程**没能写进会话链**时的原因（`sessions::append_from_finish` 报的）。
    ///
    /// ⚠️ 链是上下文唯一真源 ⇒ 没落上不是「这一轮失败了」，而是「**下一轮我不记得这一段**」。
    ///    只留后台 WARN 对用户等于静默（2026-11-14 用户：「链落盘失败只有后台 WARN、
    ///    界面无提示」）⇒ 记在轮次上，界面在那一轮挂一条黄条说明。
    /// 没失败 ⇒ `None`，不落盘（老记录也没有这个键）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chain_error: Option<String>,
    /// 这一轮的**步骤清单**（模型自己用 `set_steps` 报的），整张表、按它给的顺序。
    ///
    /// ⚠️ 只在长任务上才有：判据写在工具描述里（三步以上才建），所以**绝大多数轮这个是空的**
    ///    ⇒ 空不落盘、界面什么都不画，不给没清单的轮留位置。
    /// 它是「这件事的第几环」，不是「第几环做完了没有」：成败仍以那一轮的 `status` / `detail`
    /// 为准，这里只报进度。空 ⇒ 不落盘（老记录没这个键，读回来同样是空）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<RunStep>,
    /// 这一轮**执行中**用户插的话（按送达顺序）。空 ⇒ 不落盘。
    /// 跟 `steps` 一个待遇：跑的时候写内存那条，`finish_run` 继承落盘。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steers: Vec<RunSteer>,
}

/// serde 的 `skip_serializing_if` 要一个函数：false 就不落盘（老记录读起来默认 false）。
fn is_false(b: &bool) -> bool {
    !*b
}

/// 给输出行补上 **markdown 渲染结果**（**只有 `text`**）。
///
/// ⚠️ 放在**读**的时候（`run_detail`）而不是推送的时候：一次执行有几百次增量推送
///    （`Step::Append`），渲染只该发生在 `/api/runs` 那一拍。
/// ⚠️ 渲染器就是右侧栏文件预览用的那个（`files::md_to_html`）—— **全产品只有一份**
///    markdown 实现，顺带继承它「丢掉原始 HTML」的安全性（有测试钉住）。
/// ⚠️ **`think` 不渲染**（2026-10-15 用户报「思考的输出为什么没有空行」）：
///    思考是**模型的草稿纸**，不是给读者看的文档 —— 它常常是一段带换行的流水账，
///    走 markdown 会把段内换行折成空格、空行全没了。前端对 `think` 走 `white-space:pre-wrap`
///    原样保留换行。
/// ⚠️ 工具行 / 原始行 / 错误行**也不渲染**：那是日志，不是文档。
fn with_markdown(lines: Vec<crate::stream::LiveLine>) -> Vec<crate::stream::LiveLine> {
    lines
        .into_iter()
        .map(|mut l| {
            // 压缩摘要也是给人读的正文（阶段总结卡片里摊开），跟回答同一套 markdown 渲染。
            // 2026-11-16 用户：压缩结果里的列表 / 代码块得渲染，不能是裸的 `- ` / ```。
            if l.kind == crate::stream::KIND_TEXT || l.kind == crate::stream::KIND_COMPACT {
                // 正文 / 阶段总结照常渲染 markdown。站内链接由 agent 自己写
                // `[标题](/tasks/KEY)` / `[标题](/wiki/UUID)`，前端按 href 接到右栏；
                // 渲染器不扫裸任务号替它造链接。工具行 / 思考 / 错误行仍是纯文本。
                l.html = Some(crate::files::md_to_html(&l.text));
            }
            l
        })
        .collect()
}

/// 给轮顶那条**落库压缩横栏**的摘要补 HTML（读时现渲，同 `with_markdown`）。
/// `RunRecord` 是从磁盘 / 内存取出来再下发的，字段 `#[serde(default)]` ⇒ 老记录也能填。
fn with_summary_html(mut run: RunRecord) -> RunRecord {
    if run.compressed_summary_html.is_none() {
        run.compressed_summary_html = run
            .compressed_summary
            .as_deref()
            .map(crate::files::md_to_html);
    }
    run
}

impl RunRecord {
    /// 界面用的状态。老记录没有 `status` 字段 ⇒ 按 `ok` 回推。
    pub fn state(&self) -> &str {
        self.status
            .as_deref()
            .unwrap_or(if self.ok { "ok" } else { "failed" })
    }

    /// 还在跑吗？
    pub fn is_running(&self) -> bool {
        self.state() == "running"
    }

    /// 还「占着连接」吗？`running`，或答完了停在终端里等人接着敲（`idle`）。
    ///
    /// ⚠️⚠️ 与前端 `ui-app` 的 `runState`（`api/types.ts`）是**同一判据**。`reset` / 历史重载
    ///    都靠它决定「哪些记录是活的、不能被覆盖掉」—— 见 `merge_disk_records`。
    pub fn is_active(&self) -> bool {
        let st = self.state();
        st == "running" || st == IDLE
    }
}

/// 交互式执行「答完停在输入框等你」的**判据**：输出停了多久。
///
/// ⚠️⚠️ 为什么非要有它：`runner::spawn_run_pty` 判「结束」的唯一依据是**进程退出**，
///     而 codex / opencode 这类 TUI **答完不退出**（它停在对话框等你接着聊 —— 这正是
///     「多轮对话」的来源）。⇒ 只要人不关终端，这条执行就永远停在「运行中」，
///     界面右侧的流程图永远挂着「执行中…」，连接卡上的转圈也永远不停。
/// ⚠️ 8 秒够用：这类 TUI 在干活时会**每秒重绘 spinner**（codex 那行 `Worked for 1m 58s`
///     就是它刷出来的）⇒ 「长时间一个字节都没有」基本只可能是停在输入框了。
/// ⚠️ **只在 `terminal` 的执行上判** —— 管道模式的 agent 本来就可能长时间不出声。
pub const IDLE_SECS: u64 = 8;

/// 状态字面量：交互式执行「进程还活着，但没在干活」。
/// ⚠️ 与 `runner.rs` 的 `RUNNING` / `OK` / `FAILED` / `STOPPED` 是同一套值，界面按它选文案。
pub const IDLE: &str = "idle";

/// 按 id 更新已存在的那条，没有就插到最前（列表约定「新的在最前」）。
///
/// ⚠️ 不能无脑 `insert(0, rec)`：`spawn_run` 先落「运行中」、结束再落一次，
/// 两次必须是**同一条**记录 —— 否则界面上一次执行会显示成两条。
fn upsert_run(runs: &mut Vec<RunRecord>, rec: RunRecord) {
    match runs.iter().position(|r| !r.id.is_empty() && r.id == rec.id) {
        Some(i) => runs[i] = rec,
        None => runs.insert(0, rec),
    }
}

impl ConnectionStatus {
    /// 空壳（连接第一次出现在配置里时用）。
    pub fn empty(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            online: false,
            last_poll_at: None,
            last_error: None,
            runs: Vec::new(),
        }
    }
}

/// 磁盘是 append-only：同一条 run 会落**多行**（起跑 running 落一行 → 认领到 CLI 会话
/// 补一行 → 终态再落一行，PTY 落盘链见 `save_run`）。`history::load*` 原样吐每一行，
/// 消费方在合并/筛选前必须先收拢：同一 id 只留**最后**那行（「同 id 后写赢」的读取侧）。
/// 漏了这步，同一个 run 会重复进列表 / 线程 —— 前端 keyed each 直接 `each_key_duplicate`
/// 崩整页（2026-10-22 真机：PTY 落盘链改成三行后，打开 CLI 会话历史就炸；resume 起的
/// 新轮也走这条链，所以「每 resume 一次历史就重复一截」）。
fn dedup_last_wins(recs: Vec<RunRecord>) -> Vec<RunRecord> {
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<RunRecord> = Vec::with_capacity(recs.len());
    for r in recs.into_iter().rev() {
        if seen.insert(r.id.clone()) {
            out.push(r);
        }
    }
    out.reverse();
    out
}

/// 落盘记录 + 内存里还活着的记录，合成一份给界面（新的在前，按 id 去重）。
///
/// ⚠️ **纯函数**，把「谁赢」钉死：
/// - 磁盘内部同 id 多行 ⇒ 先收拢成**最后**那行（`dedup_last_wins`，append-only 的代价）；
/// - 磁盘上有同 id 的 ⇒ **磁盘赢**（`finish_run` 落的更全：stdout / finished_at…）；
/// - 磁盘上没有的活记录（被 clear 清过、或还没写进来的 `running` / `idle`）⇒ 并进来；
/// - 内存里已结束的记录 ⇒ 丢弃（磁盘上一定有，别把更旧的副本又翻出来）；
/// - 排序按 `at` 降序、**稳定排序** —— 同一时刻的并列保持「磁盘在前」。
fn merge_disk_records(disk: Vec<RunRecord>, live: &[RunRecord]) -> Vec<RunRecord> {
    let mut out = dedup_last_wins(disk);
    for r in live.iter().filter(|r| r.is_active()) {
        if !r.id.is_empty() && out.iter().any(|d| d.id == r.id) {
            continue;
        }
        out.push(r.clone());
    }
    out.sort_by(|a, b| b.at.cmp(&a.at));
    out
}

/// 会话列表一页的默认条数。
pub const RUNS_PAGE_DEFAULT: usize = 20;

/// 一页最多给多少条 —— 界面传再大也不认，免得一条请求把整个历史拖出来。
pub const RUNS_PAGE_MAX: usize = 100;

/// 会话列表的**一页**（瘦记录：没有 `stdout` / `stderr`，也不带产物卡片）。
#[derive(Debug, Clone, Serialize)]
pub struct RunPage {
    pub items: Vec<RunRecord>,
    /// 下一页的游标；`None` = 到底了（界面据此停掉「滚到底加载更多」）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_before: Option<String>,
}

/// 会话列表的**排序键**：`(at, id)`。
///
/// ⚠️⚠️ 光按 `at` 排不够：`at` 是带毫秒的 RFC3339，理论上仍可能撞（同一毫秒起了两次）。
///     撞了的话「翻下一页」时并列的两条谁先谁后不稳 ⇒ 会**漏一条或重一条**。
///     带上 id（uuid，唯一）就是严格全序，游标才不重不漏。
fn list_key(r: &RunRecord) -> (String, String) {
    (r.at.clone(), r.id.clone())
}

/// 游标字符串：`<at>|<id>`（两个字段本身都不含 `|`）。
pub fn cursor_of(r: &RunRecord) -> String {
    format!("{}|{}", r.at, r.id)
}

/// 解析游标。格式不对 ⇒ `None` —— 界面层据此回 400，
/// **不能静默当成第一页**（那样用户滚到底会看到列表从头重来）。
pub fn parse_cursor(s: &str) -> Option<(String, String)> {
    let (at, id) = s.split_once('|')?;
    if at.is_empty() || id.is_empty() {
        return None;
    }
    Some((at.to_owned(), id.to_owned()))
}

/// 一页会话列表：**磁盘瘦记录 + 内存活记录**合并、按 `(at, id)` 降序，取游标之后的前 `limit` 条。
///
/// ⚠️ **纯函数** —— 排序与游标判据全钉在这里，测试直接喂数据，不用起服务器也不用碰磁盘。
/// ⚠️ 合并规则复用 `merge_disk_records`：同 id 磁盘赢（它更全）、磁盘上没有的活记录并进来。
fn page_records(
    disk: Vec<RunRecord>,
    live: &[RunRecord],
    thread: Option<&str>,
    before: Option<(String, String)>,
    limit: usize,
) -> RunPage {
    let mut all = merge_disk_records(disk, live);
    // 只要某条会话的那几轮（点开一条会话时用）。过滤在**排序之前**，游标语义不受影响。
    if let Some(t) = thread {
        all.retain(|r| r.thread_id == t);
    }
    // merge 出来是按 `at` 降序（稳定排序），这里再补上 id 那一维 —— 变成严格全序。
    all.sort_by(|a, b| list_key(b).cmp(&list_key(a)));
    let start = match &before {
        None => 0,
        // 第一处 `list_key < 游标` 就是下一页的开头（`unwrap_or(len)` = 游标已经是最旧那条）。
        Some(cur) => all
            .iter()
            .position(|r| list_key(r) < *cur)
            .unwrap_or(all.len()),
    };
    let items: Vec<RunRecord> = all[start..].iter().take(limit).cloned().collect();
    // ⚠️ 只有**后面还剩**才给游标。刚好取完也给的话，界面会白拉一次空页才知道到底了。
    let next_before = if all.len() > start + items.len() {
        items.last().map(cursor_of)
    } else {
        None
    };
    RunPage { items, next_before }
}

#[derive(Debug, Clone, Serialize)]
pub struct ConnectionStatus {
    pub name: String,
    pub online: bool,
    pub last_poll_at: Option<String>,
    pub last_error: Option<String>,
    pub runs: Vec<RunRecord>,
}

/// `/api/status` 里的**一条连接** —— 只带运行面板要的瘦记录。
///
/// ⚠️ 跟内存里的 [`ConnectionStatus`] 分两份，不是随手拆的：`/api/status` 是
///    2–10 秒一拍的高频轮询（`RunChip` 闲时也拉），而 `RunRecord` 带着 `reply`、
///    完整 `tool_calls`（含入参 / 2KB 结果 / diff）。连接一多、跑过几轮之后，
///    每拍都在序列化几百 KB 没人看的字段。运行面板只需要「谁在跑、跑到哪了」。
#[derive(Debug, Clone, Serialize)]
pub struct SnapshotConnection {
    pub name: String,
    pub online: bool,
    pub last_poll_at: Option<String>,
    pub last_error: Option<String>,
    pub runs: Vec<SnapshotRun>,
}

/// [`SnapshotConnection`] 里的一轮 —— 运行面板真正会读的字段。
///
/// 需要完整记录（工具体、入参出参、逐字输出）时走 `/api/runs`，
/// 别再把整条 `RunRecord` 塞进这个高频轮询里。
#[derive(Debug, Clone, Serialize)]
pub struct SnapshotRun {
    pub id: String,
    pub at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    pub ok: bool,
    pub event_type: String,
    pub thread_id: String,
    pub program: String,
    pub builtin: bool,
    /// 面板标题只用第一行 / 前 36 字，长 prompt 在这里截掉。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    pub detail: String,
    /// 这一轮说过什么（截断）。运行面板不展示，留着是让「重启后只剩瘦记录」
    /// 这条路仍能拿到正文 —— 完整正文走 `/api/runs`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply: Option<String>,
}

const SNAPSHOT_PROMPT_MAX: usize = 400;
const SNAPSHOT_DETAIL_MAX: usize = 400;
const SNAPSHOT_REPLY_MAX: usize = 2000;

impl SnapshotRun {
    /// 跟 [`RunRecord::state`] 同一判据（老记录没有 `status` ⇒ 按 `ok` 回推）。
    ///
    /// ⚠️ 界面目前直接读 `status` / `finished_at` 判活；这个方法是给测试和后续
    ///    诊断面板用的同一口径入口，别各自再写一份「什么算还在跑」。
    #[allow(dead_code)]
    pub fn state(&self) -> &str {
        self.status
            .as_deref()
            .unwrap_or(if self.ok { "ok" } else { "failed" })
    }
}

impl From<&RunRecord> for SnapshotRun {
    fn from(r: &RunRecord) -> Self {
        Self {
            id: r.id.clone(),
            at: r.at.clone(),
            finished_at: r.finished_at.clone(),
            status: r.status.clone(),
            ok: r.ok,
            event_type: r.event_type.clone(),
            thread_id: r.thread_id.clone(),
            program: r.program.clone(),
            builtin: r.builtin,
            prompt: r.prompt.as_deref().map(|s| crate::text::clip(s, SNAPSHOT_PROMPT_MAX)),
            detail: crate::text::clip(&r.detail, SNAPSHOT_DETAIL_MAX),
            reply: r.reply.as_deref().map(|s| crate::text::clip(s, SNAPSHOT_REPLY_MAX)),
        }
    }
}

impl From<&ConnectionStatus> for SnapshotConnection {
    fn from(c: &ConnectionStatus) -> Self {
        Self {
            name: c.name.clone(),
            online: c.online,
            last_poll_at: c.last_poll_at.clone(),
            last_error: c.last_error.clone(),
            runs: c.runs.iter().map(SnapshotRun::from).collect(),
        }
    }
}

/// 诊断面板的一轮（`GET /api/diagnostics`）。
///
/// 跟 [`SnapshotRun`] 的区别：那个服务运行面板（谁在跑），这个服务**性能归因**
/// （这一轮的耗时 / token / 当前卡在工具还是模型 / 进程内存）。只在面板打开时拉。
#[derive(Debug, Clone, Serialize)]
pub struct DiagRun {
    pub id: String,
    pub conn: String,
    pub thread_id: String,
    /// 面板上的短标题：用户原话 / 状态描述的第一行（截断）。
    pub title: String,
    pub at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    pub status: String,
    /// 从开始到现在（还在跑）或从开始到结束的毫秒数。
    pub elapsed_ms: u64,
    pub builtin: bool,
    pub program: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peak_input_tokens: Option<u64>,
    pub tool_count: usize,
    /// 还没回结果的工具数（>0 ⇒ 这一轮当前卡在工具上）。
    pub running_tools: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slowest_tool_ms: Option<u64>,
    /// `model` / `tool` / `retry` / `compact`（`assistant::run` 埋的真实阶段），
    /// 没有阶段记录（老执行 / 非内置）才回落到估算：工具在跑 = tool，否则 running = model。
    pub phase: String,
    /// 进入当前阶段多久了 —— 「等模型 12s」「压缩中 3.4s」。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// 这个进程当前 RSS（字节）。采不到就是 `None`（Windows / 进程刚退）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rss: Option<u64>,
}

/// 一次工具调用的耗时（诊断面板的「最近工具」）。
#[derive(Debug, Clone, Serialize)]
pub struct DiagTool {
    pub run_id: String,
    pub conn: String,
    pub name: String,
    pub at: String,
    /// 已结束 = 实际耗时；还在跑 = 已经等了多久。
    pub ms: u64,
    /// `None` = 还在跑；`Some(false)` = 成；`Some(true)` = 败。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    pub running: bool,
}

/// 一个工具的耗时画像（诊断面板「工具耗时画像」）。
///
/// 为什么是聚合不是单条排名：`run_command` 天然是最慢的工具（跑测试 / 装依赖都是几十秒），
/// 单条榜只会被它刷屏；按工具聚出「正常水平（P50）」和「慢的那一撮（P95）」，
/// **慢 = 比自己慢** 才成立。排序按 P95 ÷ P50 —— 越靠前越「忽快忽慢」，那才是异常。
#[derive(Debug, Clone, Serialize)]
pub struct DiagToolStat {
    pub name: String,
    /// 进样本的已完成调用次数（含失败的）。
    pub count: usize,
    /// 其中失败的次数 —— 失败往往比慢更值得看，榜上单独标出。
    pub failures: usize,
    /// 中位数（毫秒）：这个工具的「正常水平」。
    pub p50: u64,
    /// P95（毫秒）：比它还慢的调用只有 5%。
    pub p95: u64,
    /// 最慢一次（毫秒）。
    pub max: u64,
    /// 这批样本的耗时合计（毫秒）——「等你」那行显示总量用（人在里面的时间）。
    pub total_ms: u64,
    /// 这是等用户的工具（`ask_user`）：时长是人在思考，**不算工具慢**，
    /// 榜单把它单独列在「等你」一行，不进上面的排序（2026-11-15 讨论）。
    pub human_wait: bool,
}

/// 进度诊断的一次采样 —— 只给那个隐蔽面板，不进 `/api/status`。
#[derive(Debug, Clone, Serialize)]
pub struct Diagnostics {
    pub at: String,
    pub pid: u32,
    pub uptime_secs: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub self_rss: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<crate::hostinfo::HostStats>,
    pub slots: Slots,
    pub runs: Vec<DiagRun>,
    /// 还没回结果的工具（按已等时长降序，最多 15 条）。
    pub running_tools: Vec<DiagTool>,
    /// 工具耗时画像：按工具聚合的 P50 / P95 / 失败数（见 [`DiagToolStat`]）。
    pub tool_stats: Vec<DiagToolStat>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search: Option<crate::files::SearchStat>,
    pub pty: crate::pty::PtyStats,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct Snapshot {
    pub connections: Vec<SnapshotConnection>,
    /// 并发额度的占用情况 —— 运行面板的「运行 2/6」和每连接那一行读它。
    pub slots: Slots,
    /// 本机资源（CPU 核数 / 负载 / 内存）。采不到就是 `None`，面板不画那一块。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<crate::hostinfo::HostStats>,
    /// agentd 自身版本（编译时注入）。
    pub projecty_version: String,
    /// 后端服务器版本（每次 poll 回来更新一次；None = 还没 poll 过或 dev 后端）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_version: Option<String>,
    /// 后端对 agentd 最低版本要求。None = 没下发（dev 后端 / 老后端）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_projecty_version: Option<String>,
    /// 后端要求强制更新：旧版 agentd 拒绝执行新事件。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub force_update: Option<bool>,
    /// 简单判断：当前 agentd 是否需要更新（`min > local`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs_update: Option<bool>,
}

/// 并发额度的占用快照。两层闸（全局 / 每连接）都在这。
///
/// ⚠️ `used` 数的是 [`LiveTable::runs`]（**真在跑**的执行），不是「信号量发出去几张票」。
///    两者通常相等，但换闸那一刻（配置热重载）旧票握在别人手里、新闸是满的 ——
///    真值表才是唯一可信的答案（跟 `RunGuard` 里那句注释同一个道理）。
/// `waiting` 是另一回事：**已经决定要跑、但还没拿到票**的那些（见 [`Waiting`]）。
/// 两者合起来才说清「现在什么情况」——只有 `used` 时，`used == limit` 只能表达
/// 「满了」，说不出「后面还压着 3 个」。
#[derive(Debug, Clone, Serialize, Default)]
pub struct Slots {
    pub global_used: usize,
    /// 在全局闸前排队的执行数。
    pub global_waiting: usize,
    pub global_limit: usize,
    /// `global_limit` 是按本机规格推出来的（配置里写的是 `0` = 自动）。
    /// ⚠️ 自动值**不低于**单条连接配的 `max_concurrent`（见
    /// [`crate::config::Config::effective_global_limit`]）—— 所以它未必等于
    /// `hostinfo` 那个纯机器推算值，别在前端自己再算一遍。
    pub global_auto: bool,
    pub connections: Vec<SlotUsage>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct SlotUsage {
    pub name: String,
    pub used: usize,
    /// 在这条连接的闸前排队的执行数（全局闸前排队的不算在这里 —— 那是上一层）。
    pub waiting: usize,
    pub limit: usize,
}

/// 正在**等票**的执行数 —— 已经决定要跑、但还没拿到额度的那些。
///
/// 为什么单独记（2026-11-04 用户：「排队数可以做」）：`used == limit` 只说「满了」，
/// 说不出「后面还压着 2 个」。而这两件事对用户的意义完全不同 —— 一个是「再点会被拒」，
/// 另一个是「已经排上了，等前面跑完就轮到」。没有这个数，用户只会觉得「点了没反应」。
///
/// ⚠️ 只记**数**，不记队列：这里回答「几个在等」，不回答「谁先谁后」——
///    先后由信号量自己的 FIFO 决定，另存一份队列只会两边打架。
/// ⚠️ 登记点**只有一个**（[`Status::acquire_slot`]）；工作台的 `try_run_slot`
///    拿不到票就直接拒，不进这个数 —— 被拒不是排队。
#[derive(Debug, Default)]
struct Waiting {
    global: usize,
    per_conn: HashMap<String, usize>,
}

/// 这一轮**当前走到哪一步**（诊断面板的精确阶段，不是靠工具表反推）。
///
/// 只有 `assistant::run` 会写：等模型 / 工具 / 重试等待 / 压缩。
/// `since` 是进入这个阶段的时刻 —— 面板显示「等模型 12s」靠它。
#[derive(Debug, Clone)]
struct PhaseState {
    phase: String,
    since: Instant,
}

/// 「我在排队」的凭证：建出来 +1，drop 时 -1。
///
/// ⚠️ 必须靠 drop 销账。`schedules` 那条路是套在 `timeout` 里等票的，超时会把
///    future 整个丢掉 —— 手工在函数末尾减一的话，那条路每次超时都会漏一个，
///    面板上的排队数只涨不落，比不显示更坏。
struct WaitGuard<'a> {
    status: &'a Status,
    /// `None` = 排在全局闸前；`Some(name)` = 排在连接闸前。
    conn: Option<String>,
}

impl Drop for WaitGuard<'_> {
    fn drop(&mut self) {
        let mut w = match self.status.waiting.lock() {
            Ok(w) => w,
            Err(e) => e.into_inner(),
        };
        match &self.conn {
            None => w.global = w.global.saturating_sub(1),
            Some(name) => {
                let left = match w.per_conn.get_mut(name) {
                    Some(n) => {
                        *n = n.saturating_sub(1);
                        *n
                    }
                    None => 0,
                };
                // 归零就删掉：不然跑过几百条连接之后，这张表全是 0。
                if left == 0 {
                    w.per_conn.remove(name);
                }
            }
        }
    }
}

/// agentd 自身版本信息 —— 轮询时 piggyback 在 EventsResponse 里，Status 记住它。
#[derive(Debug, Clone, Default)]
pub struct VersionInfo {
    pub server_version: Option<String>,
    pub min_projecty_version: Option<String>,
    pub force_update: Option<bool>,
}

pub struct Status {
    inner: Mutex<Vec<ConnectionStatus>>,
    /// run_id → 这条执行真正挂在哪条连接下（运行时归属索引）。
    ///
    /// ⚠️ 为什么需要：`inner` 是**按连接名索引**的，而连接名单跟着配置加载 / 重载走，
    ///    跟一次执行的生命周期不同步（2026-11-21 实锤：inner 里只有「本机」，前端却用
    ///    「总裁」发起了一轮 ⇒ `start_run` 写不进任何连接、/api/runs 全程 404，中栏空白
    ///    直到这一轮结束才整轮突现）。所有「按 run_id 找记录」的读写一律先查这张表，
    ///    调用方传来的连接名只当兜底 —— 不能再让它成为唯一寻址依据。
    run_home: Arc<Mutex<HashMap<String, String>>>,
    version: Mutex<VersionInfo>,
    /// 每次执行的产物卡片。**只在内存** —— 不落盘（history jsonl 会瞬间变胖），
    /// 也不进 `/api/status`（那是 5 秒一次的高频轮询）。要看得走 `/api/runs`。
    artifacts: Mutex<HashMap<String, ArtifactSet>>,
    /// 每个连接的「动态」流：这条连接（这把 API Key）在Projecty侧造成的实体变更，
    /// **按发生顺序**平铺（新的在尾），cap `FEED_MAX`。只在内存。
    ///
    /// 跟 `artifacts` 的区别：那个按 run 分组（「这一轮改了什么」，靠时间窗匹配挂
    /// 上去，匹配不上就丢）；这个是**连接级**的扁平时间线 —— 右栏「动态」面板
    /// （2026-10-22 用户：执行视图回归原始设计 = 实时展示Projecty侧数据变更，改名
    /// 「动态」）。匹配不上任何 run 的（起步灌底的历史、CLI/IM 机器人用同一把
    /// Key 改的）也照收 —— 变更是变更，跟「哪次执行引起的」无关。
    feeds: Mutex<HashMap<String, Vec<Artifact>>>,
    /// 外部 CLI（mcp-adapter）上报的工具调用，按连接分组、cap `FEED_MAX`。
    /// 跟 `feeds` 分开存：一个来自后端审计（写操作），一个来自本机适配器（读写都有）。
    tool_events: Mutex<HashMap<String, Vec<ToolEvent>>>,
    /// 「每一轮从什么时候开始」：thread_id → 起点列表（RFC3339，升序，cap `TURN_MARKS`）。
    ///
    /// 右栏「动态」按**轮**分栏（2026-10-25 用户：右侧列表按轮、左侧看那一轮的调用链），
    /// 只留「当前这一轮」的起点画不出历史轮次 ⇒ 留一小段历史。终端里按 Enter /
    /// 重开终端 / 内置助手起跑时追加；最后一项就是当前这一轮。
    turns: Mutex<HashMap<String, Vec<String>>>,
    /// term id → 归属（连接 / 会话）：终端里按 Enter 时用它定位是哪条会话的新一轮；
    /// 外部 CLI 的 MCP 调用被拔掉环境变量时，也靠它（或 pid 反查出来的 term）归连接。
    term_bindings: Mutex<HashMap<String, TermBinding>>,
    /// mcp-adapter 上报地址 + 专属 token（启动时装配；`--no-ui` 时没有）。
    ingest: Mutex<Option<(String, String)>>,
    /// 每次执行的**工具调用记录**。跟产物一个待遇：只在内存、只走 `/api/runs`。
    tool_calls: Mutex<HashMap<String, Vec<ToolCallRecord>>>,
    /// 每次执行的 **AI 实时输出**。内存里是「边跑边看」的那份；
    /// 同时**节流落** `logs/<id>-lines.json`（2026-11-24：退出时正卡在授权卡上，
    /// 重启后这一轮以前整段消失）——只写这一份渲染后的时间线，不碰 jsonl。
    live: Mutex<HashMap<String, LiveBuf>>,
    /// 有增量还没写盘的执行 id。`push_live` 每推一步标记一次，
    /// 后台每秒 flush 一拍；`Step::Push`（工具行 / 授权提示）当场 flush。
    dirty_lines: Mutex<std::collections::HashSet<String>>,
    /// live buffer 的**增量广播**：`push_live` 每推一步往这里发一份，
    /// `/api/runs/stream`（SSE）订阅它 —— 界面左栏因此逐字刷新，
    /// 不用等 `/api/runs` 一秒一轮的轮询。没人订阅时事件直接丢，无代价。
    live_tx: broadcast::Sender<LiveEvent>,
    /// 子代理步骤的实时广播。跟 `live_tx` 分开的理由见 [`SubStepEvent`]。
    sub_tx: broadcast::Sender<SubStepEvent>,
    /// **等用户确认**的操作表：id → 待定事项。工具协程挂在 `tx` 上等，
    /// 界面 `/api/approvals/resolve` 收到「允许/拒绝」才放行（见 `assistant::approval`）。
    approvals: Mutex<HashMap<String, ApprovalPending>>,
    /// 「这个工作区里、这一件操作以后不再问」—— 用户在确认框上勾过的那批。
    /// ⚠️ 只在内存：重启即忘（最小档不做持久化，见 `approval` 模块头）。
    approval_memory: Mutex<HashSet<String>>,
    /// 云端写门阀上点过「始终允许」的 `(连接·会话 → 工具名)`（docs/36）。
    /// ⚠️ 只在内存：本次会话有效，重启助手即忘；改档位时清掉（见 `set_thread_cloud_access`）。
    cloud_allow: Mutex<HashMap<String, HashSet<String>>>,
    /// 这一轮（连接·会话·run）已经建了几张任务。用来在模型连着 `create_task` 时当场提醒
    /// 它先出整体计划（2026-11-23 实测：技能里写清楚了，它还是会一口气建六张）。
    /// ⚠️ 只在内存，按 run 分键，跑完就没人再看。
    task_creates: Mutex<HashMap<String, u32>>,
    /// **等右侧内置浏览器回话**的指令表：id → 指令 + 通道。内置助手的 `browser_probe`
    /// 工具挂在这里，界面 `GET /api/browser/cmds` 领活、`POST /api/browser/resolve` 交活。
    /// 跟 `approvals` 分开：那张贴着「等你确认」的卡片，这张什么都不显示。
    browser_cmds: Mutex<HashMap<String, BrowserCmdPending>>,
    /// 每个连接一个**并发闸**：这个连接最多同时跑几个 agent。
    ///
    /// ⚠️⚠️ **自动执行与工作台里的会话共用同一个**（见 `semaphore_for`）——
    ///     「这个连接最多同时跑几个 agent」是一个事实，不该分两套：自动执行占满了，
    ///     工作台点「开始」就该被挡住；反过来也一样。
    /// ⚠️ `run_connection` 启动时安装、`run_manual` 取用；`reset()` 整份清空
    ///     （配置重载 ⇒ `max_concurrent` 可能变了，必须换一个新的额度）。
    sems: Mutex<HashMap<String, Arc<Semaphore>>>,
    /// 全局并发闸：**所有连接合计**最多同时跑几个 agent（配置 `global_max_concurrent`）。
    ///
    /// 连接闸（`sems`）管「这条连接」，这道管「整台机器」—— 连接一多，
    /// Σ 各连接额度就能把机器拉满（每个 agent 都是几百 MB 的进程）。两道都要过，
    /// **先全局、再连接**（获取顺序固定，防死锁）。
    ///
    /// ⚠️ 元组 = (额度, 懒建的闸)。启动 / 保存配置时 `set_global_limit` 换闸
    ///    （正在跑的握**旧**票，不受影响 —— 跟 `reset` 换连接闸一个道理）。
    ///    没安装前额度 = `Semaphore::MAX_PERMITS`（等于没闸：主要是测试不用关心它）。
    global: Mutex<(usize, Option<Arc<Semaphore>>)>,
    /// 助手 `open_browser` 工具推来的、**待右侧浏览器面板打开**的地址。
    ///
    /// 「要不要开浏览器、开哪个地址」是 agent 自己的判断（它知道起的是前端还是后端），
    /// 后端不再扫输出瞎猜。界面 `/api/runs` 每秒轮询时**取走并清空**（drain）——
    /// 一次性信号，不是状态。只在内存，重启即忘。
    pending_web_urls: Mutex<Vec<String>>,
    /// **无人值守**的执行：定时任务、事件自动执行。碰到要授权的操作时**直接拒**，
    /// 不进等待队列（`assistant::approval`）—— 没人会来点「允许」，挂 600 秒只是白等。
    ///
    /// ⚠️ 这是 [`LiveRun`] 上的一个**字段**（跟 `stop_requested` 同一个性质：都是
    ///    「这次执行的外部约束」），不再单开一张表 —— 单开就得有人记得清，漏清就是
    ///    「这次执行早结束了，它还一直被当无人值守」。
    /// **没人能批授权**的执行（群机器人 + 内置助手）同理，见 `LiveRun::no_approver`：
    /// `ask_user` 的问答**照等**（群里能点选项卡、Projecty里也能点），「允许 / 拒绝」直接拒。
    /// 内嵌终端（PTY）会话表：交互式执行（`runner::Launch::Pty`）的 run id → 会话。
    /// 界面的 WebSocket 按 run id 接上来；生命周期由 runner 管（起 run 建、收 run 删）。
    ///
    /// ⚠️ 它只负责**终端 IO**（字节流 / 尺寸 / 订阅）；「这一轮还在不在跑」一律以
    ///    [`LiveTable`] 为准 —— 两者由同一条 [`RunGuard`] 同生共死，但判活只认后者。
    pub pty: crate::pty::PtyManager,
    /// **运行时真值**：谁还活着 + 谁占了位还没跑。见 [`LiveTable`]。
    ///
    /// ⚠️ 用 `Arc` 是为了让 [`RunGuard`] / [`Lease`] 能直接持有它在 Drop 里销账 ——
    ///    「谁建谁销」跟作用域绑死，不靠每个分支记得手工清。
    liveness: Arc<Mutex<LiveTable>>,
    /// 正在等票的执行数（见 [`Waiting`]）。纯观测用，不参与调度。
    waiting: Mutex<Waiting>,
    /// run id → 当前阶段（见 [`PhaseState`]）。只在诊断面板里展示；不参与调度。
    phases: Mutex<HashMap<String, PhaseState>>,
    /// run id → 瀑布图已记下的每一段（[`TraceSpan`]）。过程中在内存，`finish_run`
    /// 搬进记录落盘；[`Self::prune`] 按存活 run 清理（跟 `tool_calls` 同一条命）。
    traces: Mutex<HashMap<String, Vec<TraceSpan>>>,
    /// 本进程起于何时 —— 诊断面板的「已运行多久」。
    started: Instant,
}

/// 两层并发闸的一张「票」：全局 + 连接各一张许可，**都拿到才算数**。
/// 持到执行结束，drop 即把两层额度都还回去（drop 顺序无关 —— 归还不会死锁）。
///
/// ⚠️ 拿票的**唯一**途径是 [`Status::try_run_slot`] / [`Status::run_slot`] ——
///    获取顺序被固定成「先全局、再连接」，任何入口不许自己颠倒着拿两张票。
#[derive(Debug)]
pub struct RunSlot {
    _global: OwnedSemaphorePermit,
    _conn: OwnedSemaphorePermit,
}

/// 一条会话「这一轮归我」的占位凭证（见 [`Status::try_claim_thread`]）。
///
/// 持到这一轮结束，drop 即放回。**不要**只停留在调用处：无人值守把它 move 进真正
/// 执行的那条任务，否则「凭证先回来、执行才开始」又变成竞态。
pub struct ThreadClaim {
    liveness: Arc<Mutex<LiveTable>>,
    key: LeaseKey,
}

impl Drop for ThreadClaim {
    fn drop(&mut self) {
        let mut t = self.liveness.lock().unwrap_or_else(|e| e.into_inner());
        t.leases.remove(&self.key);
    }
}

/// 一条执行的**存活凭证** —— 建它 = 在真值表里登记「这一轮活着」，drop = 销账。
///
/// 三种执行形态共用一个：起跑前先建（`Starting`），挂上进程 / 内置执行后升级形态
/// （`attach_pid` / `attach_builtin`），结束时随作用域消失。
///
/// ⚠️ **判活的唯一依据是它在不在表里**，不是执行记录里的 `status` —— 记录可能因为
///    重启残留、写盘失败停在 `running`，表却只有本进程真正拉起的那几条。
pub struct RunGuard {
    liveness: Arc<Mutex<LiveTable>>,
    /// 跟 [`Status::run_home`] 同一张表：执行结束时一并销账（见 `end` / `Drop`）。
    home: Option<Arc<Mutex<HashMap<String, String>>>>,
    run_id: String,
    done: bool,
}

impl RunGuard {
    fn forget_home(&mut self) {
        if let Some(home) = self.home.as_ref()
            && let Ok(mut m) = home.lock()
        {
            m.remove(&self.run_id);
        }
    }

    pub fn attach_builtin(&mut self) {
        let mut t = self.liveness.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = t.runs.get_mut(&self.run_id) {
            e.kind = LiveKind::Builtin;
        }
    }

    pub fn attach_pid(&mut self, pid: u32) {
        let mut t = self.liveness.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = t.runs.get_mut(&self.run_id) {
            e.kind = LiveKind::Pipe(pid);
        }
    }

    /// 正常收尾：**在写终态记录之前**销账 —— 让「停止」立刻摸不到一个已经退出的
    /// 进程，避免误伤复用了 pid 的别人。
    pub fn end(mut self) {
        self.done = true;
        self.forget_home();
        let mut t = self.liveness.lock().unwrap_or_else(|e| e.into_inner());
        t.runs.remove(&self.run_id);
    }
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        self.forget_home();
        let mut t = self.liveness.lock().unwrap_or_else(|e| e.into_inner());
        t.runs.remove(&self.run_id);
    }
}

/// 定时任务「这一轮归我」的占位凭证 —— Drop 即放回，跟 [`ThreadClaim`] 同一个机制。
pub struct JobClaim {
    liveness: Arc<Mutex<LiveTable>>,
    key: LeaseKey,
}

impl Drop for JobClaim {
    fn drop(&mut self) {
        let mut t = self.liveness.lock().unwrap_or_else(|e| e.into_inner());
        t.leases.remove(&self.key);
    }
}

/// [`Status::try_run_slot`] 撞墙了：哪一层满的、上限是多少（报错文案要用）。
#[derive(Debug)]
pub enum SlotFull {
    /// 全局闸满：**所有连接合计**到顶了。参数 = 全局上限。
    Global(usize),
    /// 连接闸满：这条连接自己到顶了。参数 = (连接名, 这条连接的上限)。
    Connection(String, usize),
}


pub fn now() -> String {
    chrono::Local::now().to_rfc3339()
}

/// 两个 RFC3339 时刻差多少毫秒（瀑布图一条 `at` → 结束时刻）。解析不动（老数据 /
/// 时钟异样）就给 `None`，调用方退回 0 —— 别让一根条把整张图撑爆。
pub fn rfc_diff_ms(from: &str, to: &str) -> Option<u64> {
    let a = chrono::DateTime::parse_from_rfc3339(from).ok()?;
    let b = chrono::DateTime::parse_from_rfc3339(to).ok()?;
    u64::try_from((b - a).num_milliseconds()).ok()
}

#[cfg(test)]
mod run_lifecycle_tests;
