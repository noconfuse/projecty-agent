//! 把各客户端 CLI 的**事件流**解析成「AI 说了什么」。
//!
//! 界面执行视图左侧要的是 **AI 的实时输出**（它在说什么、在想什么），**不是命令执行日志**。
//! 这两样东西在同一条 stdout 里：所以每个能自动执行的客户端都得开它的「非交互 + 结构化事件流」
//! 开关（见 `clients::SPECS` 的 `args`），agentd 再把 JSONL 逐行认出来。
//!
//! ## 八个客户端的事件名（2026-10-13 / 10-14 逐个核过，出处见 `clients.rs` 的注释）
//!
//! | 客户端 | 开关 | 事件形状 |
//! |---|---|---|
//! | Claude Code | `--output-format stream-json --include-partial-messages --verbose` | `system` / `stream_event` / `assistant` / `user` / `result` |
//! | WorkBuddy CLI | `--output-format stream-json --include-partial-messages` | 同 Claude Code（同源分支） |
//! | Cursor | `-p --output-format stream-json --stream-partial-output` | `system` / `user` / `assistant` / `tool_call` / `result` |
//! | Codex CLI | `exec --json` | `thread.started` / `turn.started` / `item.started` / `item.completed` / `turn.completed` / `error` |
//! | OpenCode | `run --format json --thinking` | `step_start` / `text` / `reasoning` / `tool_use` / `step_finish` / `error` |
//! | Gemini CLI | `-p … --output-format stream-json` | `init` / `message`（`role`+`content`+`delta`）/ `tool_use`（`tool_name`+`parameters`）/ `tool_result` / `error` / `result` |
//!
//! ## 三条设计决定
//!
//! 1. **认形状，不认程序名。** 只按事件本身的字段判断，不按「这是 claude 还是 codex」分支
//!    —— 客户端的版本会变、事件名会加，按形状认才能一个分支吃到多个客户端（Cursor 的
//!    `assistant` 和 Claude 的一模一样，就没必要写两遍）。
//! 2. **不认识的 JSON 当原文（`raw`）露出来，不丢。** 宁可多显示一行，也不能把 AI 的话
//!    静默吃掉 —— 客户端加个新事件名，界面就瞎了，这种 bug 最难发现。
//! 3. **同一条消息被拆成多次投递时，按 `id` 只补差额。** 有的客户端会对**同一个
//!    message id** 陆续吐出「部分内容 / 带 usage 的标记」几帧。正文要按
//!    「同一 id、新文本以旧文本开头 ⇒ 只显示多出来的那一截」处理，否则每帧都整段
//!    显示一遍，界面里同一句话会重复出现。
//! 4. **逐字增量与整段消息要去重。** Claude 开了 `--include-partial-messages` 之后，
//!    `stream_event` 里已经一个字一个字给过了，后面那条完整的 `assistant` 是**同一段话**
//!    ⇒ 见过增量就不再收整段（否则界面里每句话都会出现两遍）。
//!    Cursor 的 `--stream-partial-output` 同理：带 `model_call_id` 的那条是「调用工具前的
//!    补发」、带 `timestamp_ms` 的才是新内容（官方文档明说前者要 skip）。

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::json;

/// 界面左侧一行的种类 —— **加新种类要同时改 `ui-app` 的渲染**（`ChatPanel.svelte` 按 `kind` 分支）。
pub const KIND_TEXT: &str = "text"; // AI 说的话（正文）
pub const KIND_THINK: &str = "think"; // AI 的思考过程
pub const KIND_TOOL: &str = "tool"; // 工具调用（用户点名的「命令执行日志」，默认折叠）
pub const KIND_RAW: &str = "raw"; // 没认出形状的原文（含自定义命令的普通输出）
pub const KIND_ERR: &str = "err"; // stderr / 事件流里的 error
/// 这一轮「上下文压了一次」：界面在**它发生的那个位置**画一条阶段横栏，
/// `text` 装的是压出来的**阶段总结**，横栏下面直接摊开给用户看。
///
/// ⚠️ 不复用 `think`：思考是过程行，跑完要被整段折叠收起来；压缩是阶段边界，
///    得脱离过程容器一直看得见，之后的 agent 执行流从横栏下方接着走。
pub const KIND_COMPACT: &str = "compact";
/// 「压缩刚开始」的**实时信号**：界面在流里当场画一条带 loading 的阶段横栏。
///
/// ⚠️ 它只活在 SSE 增量里，不是历史事实 —— [`crate::status::LiveBuf::full_lines`]
///    会把这一行滤掉，终帧和落盘都只留压完的那条 [`KIND_COMPACT`]。于是压缩失败、
///    被停止、或重启回显，界面上都不会挂着一条永远转圈的「压缩中」。
///    （SSE 是只增不删的，收口只能放在「终态那份」和界面判据两侧。）
pub const KIND_COMPACTING: &str = "compacting";

/// 「模型调用失败、正在退避等几秒重试」的**实时信号**：界面在流里当场画一条
/// 带 loading 的状态行（`text` 是给用户看的原因 + 第几次 / 等几秒）。
///
/// ⚠️ 跟 [`KIND_COMPACTING`] 同一条规矩（2026-11-16 用户）：它只活在 SSE 增量里，
///    是「这一刻正在等」的状态、不是发生过的事实 —— [`crate::status::LiveBuf::full_lines`]
///    把它滤掉，终帧和落盘都不留。重试成功模型接着吐字、或被停 / 跑完，界面上都不会
///    挂着一条永远转圈的「重试中」。子代理的重试走自己的 `sub_tx`，用同一个 kind 名。
pub const KIND_RETRYING: &str = "retrying";

/// 界面左侧的一行。
///
/// ⚠️ 要能 `Deserialize`：跑完会把这一整份**渲染后**的时间线单独落盘
///    （`history::save_lines`），重启后回显直接读它，不再反解析被裁过的 stdout。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveLine {
    pub kind: String,
    pub text: String,
    /// `text` / `think` 的 **markdown 渲染结果**（HTML）。
    ///
    /// ⚠️ 由 `Status::run_detail` 在**读**的时候补（见 `status::with_markdown`）——
    ///    一次执行有几百次增量推送，渲染只该发生在 `/api/runs` 那一拍。
    /// ⚠️ 工具行 / 原始行 / 错误行**没有**它：那是日志，不是文档。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,
}

impl LiveLine {
    pub fn new(kind: &str, text: impl Into<String>) -> Self {
        Self {
            kind: kind.to_owned(),
            text: text.into(),
            html: None,
        }
    }
}

/// 单行工具调用的显示上限 —— 工具参数（比如整段命令、整个文件路径）可能很长，
/// 界面上只给一行，超了砍掉。正文（`text` / `think`）不砍，那是用户真正要看的东西。
const TOOL_HINT_MAX: usize = 160;

/// 解析一行得到的结果：新起一行，还是接到上一行后面。
///
/// 「接上去」是**必须的**：开了逐字增量的客户端一行一个 token，
/// 不合并的话界面左侧会变成几千行、每行一个词。
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Push(LiveLine),
    Append(String),
}

/// 增量解析器：喂一行原文，吐出要往缓冲里做的事。
///
/// 有状态（`saw_delta` / `last`），所以**必须一路喂到底**：同一路输出用一个实例。
#[derive(Debug, Default)]
pub struct Parser {
    /// 已经收到过逐字增量 ⇒ 后面的整段 `assistant` 是重复的，别再收。
    saw_delta: bool,
    /// 上一次吐出去的种类 —— 只有它和这次相同、且都是正文/思考时，才「接上去」。
    last: Option<&'static str>,
    /// 一个事件里带了多段（正文 + 工具调用…）：`feed` 一次只回一段，其余在这儿排队，
    /// 由调用方 `drain()` 取走。
    pending: std::collections::VecDeque<(&'static str, String)>,
}

impl Parser {
    pub fn new() -> Self {
        Self::default()
    }

    /// 喂一行。返回 `None` = 这一行没有可显示的内容（心跳 / 元信息 / 空行）。
    pub fn feed(&mut self, raw_line: &str) -> Option<Step> {
        let line = raw_line.trim_end_matches(['\r', '\n']).trim();
        if line.is_empty() {
            return None;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            // 不是 JSON ⇒ 自定义命令的普通文本输出，原样露出来。
            return Some(self.emit(KIND_RAW, line.to_owned()));
        };
        let mut parts = self.classify(&v, line);
        if parts.is_empty() {
            // 认出来了、但这一行本来就没内容（system / step_start 之类）——
            // ⚠️ 这里**不能**动 `last`：否则正文会被元信息打断，一段话被切成好几块。
            return None;
        }
        let (kind, text) = parts.remove(0);
        // 一个事件带多段（比如 assistant 消息里既有正文又有工具调用）：先吐第一段，
        // 剩下的按顺序接在后面 —— 调用方连着 `feed` 会自然处理，这里只把多余的塞进队列。
        for extra in parts {
            self.pending.push_back(extra);
        }
        Some(self.emit(kind, text))
    }

    /// 事件里剩下的那几段（`feed` 一次只回一段，其余排队）。
    pub fn drain(&mut self) -> Vec<Step> {
        let rest: Vec<_> = self.pending.drain(..).collect();
        rest.into_iter().map(|(k, t)| self.emit(k, t)).collect()
    }

    /// 落一行：同种类的正文/思考接在上一行后面，其余新起一行。
    fn emit(&mut self, kind: &'static str, text: String) -> Step {
        let join = matches!(kind, KIND_TEXT | KIND_THINK) && self.last == Some(kind);
        self.last = Some(kind);
        if join {
            Step::Append(text)
        } else {
            Step::Push(LiveLine::new(kind, text))
        }
    }

    /// 认一个事件，返回要显示的若干段（空 = 这行不用显示）。
    fn classify(&mut self, v: &Value, raw: &str) -> Vec<(&'static str, String)> {
        let ty = json::text(v, "type");
        match ty {
            // ── Kimi Code（`--output-format stream-json`，2026-10-24 解包本机 2.3.1 核过）──
            // ⚠️ 它**不用 `type` 判别事件**，走 OpenAI 聊天补全那套 `role` ⇒ 进来的 `ty` 是空串：
            //   助手整段：{"role":"assistant","content":"…","tool_calls":[{"type":"function",
            //              "id":…,"function":{"name":…,"arguments":"<JSON 字符串>"}}]}
            //   工具结果：{"role":"tool","tool_call_id":…,"content":…}
            //   元信息：  {"role":"meta","type":"system.version"|"session.resume_hint"|"turn.step.retrying"}
            // ⚠️ `PromptJsonWriter.writeThinkingDelta()` 是**空函数** ⇒ 这家没有思考块可显示；
            //    正文只在 `flushAssistant()` 时**整段**给一次（没有逐字增量）⇒ 别设 `saw_delta`。
            // ⚠️ `arguments` 是**一段 JSON 字符串**，要解析出来才好挑工具提示。
            "" if json::opt_text(v, "role") == Some("assistant") => {
                let mut out: Vec<(&'static str, String)> = Vec::new();
                if let Some(text) = str_content(v, &["content"]) {
                    out.push((KIND_TEXT, text));
                }
                for call in v
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let f = call.get("function").unwrap_or(&Value::Null);
                    let name = str_of(f, &["name"]).unwrap_or_else(|| "工具".to_owned());
                    let hint = f
                        .get("arguments")
                        .and_then(Value::as_str)
                        .and_then(|s| serde_json::from_str::<Value>(s).ok())
                        .as_ref()
                        .and_then(tool_arg);
                    out.push((KIND_TOOL, tool_line(&name, hint)));
                }
                out
            }
            // 工具结果回显：和 Claude 系一致**不显示**（成功的每跑一个工具就多一行，会把正文冲没）；
            // 这家也不分成功失败，统一丢。
            "" if json::opt_text(v, "role") == Some("tool") => Vec::new(),

            // ── 逐字增量（Claude Code / WorkBuddy CLI 的 `--include-partial-messages`）──
            // 事件长这样：{"type":"stream_event","event":{"type":"content_block_delta",
            //              "delta":{"type":"text_delta","text":"你"}}}
            "stream_event" => {
                let ev = v.get("event").unwrap_or(&Value::Null);
                let delta = ev.get("delta").unwrap_or(&Value::Null);
                match json::opt_text(delta, "type") {
                    Some("text_delta") => {
                        self.saw_delta = true;
                        str_content(delta, &["text"]).map(|s| vec![(KIND_TEXT, s)]).unwrap_or_default()
                    }
                    Some("thinking_delta") => {
                        self.saw_delta = true;
                        str_content(delta, &["thinking", "text"]).map(|s| vec![(KIND_THINK, s)]).unwrap_or_default()
                    }
                    // 工具参数的增量：那是「命令执行日志」，不进 AI 输出栏
                    _ => Vec::new(),
                }
            }

            // ── 整段消息（Claude Code / WorkBuddy CLI / Cursor）──
            // {"type":"assistant","message":{"role":"assistant","content":[{"type":"text",…}]}}
            "assistant" => self.content_blocks(v.get("message").unwrap_or(&Value::Null)),

            // ── Cursor 的工具调用：{"type":"tool_call","subtype":"completed",
            //     "tool_call":{"readToolCall":{"args":{…}}}} ──
            "tool_call" => {
                if json::opt_text(v, "subtype") == Some("started") {
                    return Vec::new(); // 和 completed 成对，只要后者（带结果）
                }
                let call = v.get("tool_call").unwrap_or(&Value::Null);
                let name = call
                    .as_object()
                    .and_then(|o| o.keys().next())
                    .map(|k| k.trim_end_matches("ToolCall").to_owned())
                    .unwrap_or_else(|| "工具".to_owned());
                vec![(KIND_TOOL, tool_line(&name, tool_arg(call)))]
            }

            // ── Codex：{"type":"item.completed","item":{"type":"agent_message","text":…}} ──
            "item.completed" | "item.started" => {
                let item = v.get("item").unwrap_or(&Value::Null);
                match json::text(item, "type") {
                    "agent_message" => {
                        str_content(item, &["text"]).map(|s| vec![(KIND_TEXT, s)]).unwrap_or_default()
                    }
                    "reasoning" => {
                        str_content(item, &["text", "summary"]).map(|s| vec![(KIND_THINK, s)]).unwrap_or_default()
                    }
                    // `item.started` 只报「开始跑」、没有结果，`completed` 才是完整的一条
                    _ if ty == "item.started" => Vec::new(),
                    "command_execution" => {
                        vec![(KIND_TOOL, tool_line("命令", str_of(item, &["command"])))]
                    }
                    "mcp_tool_call" => {
                        let name = str_of(item, &["name", "tool"]).unwrap_or_else(|| "工具".to_owned());
                        vec![(KIND_TOOL, tool_line(&name, str_of(item, &["arguments", "arguments_preview"])))]
                    }
                    "file_change" => vec![(KIND_TOOL, tool_line("改文件", str_of(item, &["path", "file"])))],
                    "web_search" => vec![(KIND_TOOL, tool_line("联网搜索", str_of(item, &["query"])))],
                    "plan_update" => Vec::new(),
                    other if other.is_empty() => Vec::new(),
                    other => vec![(KIND_TOOL, tool_line(other, str_of(item, &["text", "command"])))],
                }
            }

            // ── OpenCode：{"type":"text","part":{"type":"text","text":…}} ──
            "text" => str_content(v, &["part", "text"])
                .or_else(|| str_content(v.get("part").unwrap_or(&Value::Null), &["text"]))
                .map(|s| vec![(KIND_TEXT, s)])
                .unwrap_or_default(),
            // ⚠️⚠️ 两种形状都得认：
            //    {"type":"reasoning","part":{"text":…}}（OpenCode）
            //    {"type":"reasoning","text":…}（**内置助手**自己译的那一行，见 assistant/mod.rs）
            //    原来只读 `part.text` ⇒ 内置助手的思考**整行被静默丢掉**
            //    （用户 2026-10-15 报的「思考过程不显示」就是它）。
            "reasoning" => str_content(v.get("part").unwrap_or(&Value::Null), &["text"])
                .or_else(|| str_content(v, &["text", "summary"]))
                .map(|s| vec![(KIND_THINK, s)])
                .unwrap_or_default(),
            // {"type":"tool_use","part":{"tool":"get_task","state":{"status":"completed"}}}
            // ⚠️ Gemini CLI **同名不同形**、且没有 `part`：
            //    {"type":"tool_use","tool_name":"run_shell_command","tool_id":"…","parameters":{…}}
            //    （解包 @google/gemini-cli@0.64.0 的 emitEvent 原文）
            "tool_use" if v.get("part").is_none() => {
                let name = str_of(v, &["tool_name", "name"]).unwrap_or_else(|| "工具".to_owned());
                // ⚠️ Gemini 用 `parameters`，**内置助手**用 `arguments`（assistant/mod.rs 自己译的）
                //    —— 只读前者的话内置助手的工具调用**看不到参数**。
                let hint = tool_arg(v.get("parameters").unwrap_or(&Value::Null))
                    .or_else(|| tool_arg(v.get("arguments").unwrap_or(&Value::Null)));
                vec![(KIND_TOOL, tool_line(&name, hint))]
            }
            "tool_use" => {
                let part = v.get("part").unwrap_or(&Value::Null);
                let name = str_of(part, &["tool"]).unwrap_or_else(|| "工具".to_owned());
                let hint = part
                    .get("state")
                    .and_then(|s| str_of(s, &["title"]))
                    .or_else(|| part.get("state").and_then(|s| tool_arg(s.get("input").unwrap_or(&Value::Null))));
                vec![(KIND_TOOL, tool_line(&name, hint))]
            }

            // ── message_update / tool_execution_* 系 JSONL（历史 `--mode json` 事件格式，2026-10-14 实测）──
            // 逐字增量：{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"你"}}
            "message_update" => {
                let ev = v.get("assistantMessageEvent").unwrap_or(&Value::Null);
                match json::opt_text(ev, "type") {
                    Some("text_delta") => {
                        self.saw_delta = true;
                        str_content(ev, &["delta"]).map(|s| vec![(KIND_TEXT, s)]).unwrap_or_default()
                    }
                    // 思考增量（`reasoning: true` 的模型才有）
                    Some("thinking_delta") => {
                        self.saw_delta = true;
                        str_content(ev, &["delta", "text"]).map(|s| vec![(KIND_THINK, s)]).unwrap_or_default()
                    }
                    // text_start / text_end / toolcall_* 的中间态：没内容
                    _ => Vec::new(),
                }
            }
            // 整条消息：user 的提示词回显不显示；assistant 的**出错**必须露出来；
            // 否则走 Claude 那套 content_blocks（见过的逐字增量会自动去重）。
            "message_start" | "message_end" => {
                let m = v.get("message").unwrap_or(&Value::Null);
                if json::opt_text(m, "role") != Some("assistant") {
                    return Vec::new(); // user 的回显，界面上本来就知道
                }
                // ⚠️ 出错只带 `errorMessage`、`content` 是空的 ⇒ 不说的话用户只看到「没输出」
                if let Some(err) = str_of(m, &["errorMessage"]) {
                    return vec![(KIND_ERR, err)];
                }
                if ty == "message_end" {
                    self.content_blocks(m)
                } else {
                    Vec::new() // message_start 可能是部分内容，等 message_end 的全文
                }
            }
            // {"type":"tool_execution_start","toolCallId":"…","toolName":"bash","args":{"command":"ls"}}
            "tool_execution_start" => {
                let name = str_of(v, &["toolName", "name"]).unwrap_or_else(|| "工具".to_owned());
                let hint = tool_arg(v.get("args").unwrap_or(&Value::Null));
                vec![(KIND_TOOL, tool_line(&name, hint))]
            }


            // ── Gemini CLI（2026-10-14 解包 @google/gemini-cli@0.64.0 源码核过）──
            // 助手正文：{"type":"message","timestamp":…,"role":"assistant","content":"…","delta":true}
            // ⚠️ 包里 6 处 emitEvent **全带** `delta:true` ⇒ 进来的就是片段，照单全收。
            //    仍留 `delta` 不为真那条路（万一以后补一条整段的，别和片段重复显示）。
            "message" => {
                if json::opt_text(v, "role") != Some("assistant") {
                    return Vec::new(); // role:"user" = 提示词回显，界面上本来就知道
                }
                let Some(text) = str_content(v, &["content"]) else {
                    return Vec::new();
                };
                let is_delta = json::flag(v, "delta", true);
                if is_delta {
                    self.saw_delta = true;
                    vec![(KIND_TEXT, text)]
                } else if self.saw_delta || self.last.is_some() {
                    Vec::new()
                } else {
                    vec![(KIND_TEXT, text)]
                }
            }
            // 工具结果：{"type":"tool_result","tool_id":…,"status":"success"|"error","output":…,"error":{…}}
            // ⚠️ 成功的**不显示** —— 和 Claude 一致（它的 tool_result 也在 `user` 那一支里被丢掉），
            //    每跑一个工具就多一行会把正文冲没。失败的必须露，否则用户只看到「调了个工具」。
            "tool_result" => {
                if json::opt_text(v, "status") != Some("error") {
                    return Vec::new();
                }
                let msg = v
                    .get("error")
                    .and_then(|e| str_of(e, &["message", "detail"]))
                    .or_else(|| str_of(v, &["output"]))
                    .unwrap_or_else(|| raw.to_owned());
                vec![(KIND_ERR, msg)]
            }

            // ── 终局结果：只在「一句正文都没收到」时兜底用（否则会和上面重复一遍）──
            "result" => {
                // ⚠️ Gemini 的终局失败长这样：
                //    {"type":"result","status":"error","error":{"type":…,"message":…},"stats":{…}}
                //    它**没有** `result` 正文 ⇒ 不特判就整条被丢，用户只看到「没输出」。
                //    （Claude 的 result 带 `subtype`、没有 `status`，不受影响。）
                if json::opt_text(v, "status") == Some("error") {
                    if let Some(e) =
                        v.get("error").and_then(|e| str_of(e, &["message", "detail", "text"]))
                    {
                        return vec![(KIND_ERR, e)];
                    }
                }
                if self.saw_delta || self.last.is_some() {
                    Vec::new()
                } else {
                    str_content(v, &["result"]).map(|s| vec![(KIND_TEXT, s)]).unwrap_or_default()
                }
            }

            "error" => {
                let msg = str_of(v, &["message", "error", "text", "detail"]).unwrap_or_else(|| raw.to_owned());
                vec![(KIND_ERR, msg)]
            }

            // ── 明确没有可显示内容的元信息 ──
            // system / user（用户提示词回显，界面上本来就知道）/ 各种 started / completed 计数
            // Gemini 的 `init`（带 session_id / model）也属于「只有元信息」
            // Kimi Code 的三种 meta（`system.version` / `session.resume_hint` /
            // `turn.step.retrying`）：只有版本号、一句「这样挂回会话」和重试计数，
            // 都不是 AI 的输出。（真出错走 stderr，`runner.rs` 原样转给界面。）
            "system" | "user" | "init" | "thread.started" | "turn.started" | "turn.completed"
            | "turn.failed" | "step_start" | "step_finish"
            | "system.version" | "session.resume_hint" | "turn.step.retrying"
            // 生命周期 / 队列 / 压缩 / 重试 / 结算类元事件（旧 `--mode json` 格式，见 docs/json.md）
            | "session" | "agent_start" | "agent_end" | "agent_settled"
            | "turn_start" | "turn_end" | "queue_update"
            | "compaction_start" | "compaction_end"
            | "auto_retry_start" | "auto_retry_end"
            | "summarization_retry_scheduled" | "summarization_retry_attempt_start"
            | "summarization_retry_finished"
            // `tool_execution_end` 带结果 —— `_start` 那行已经报过了，别再报一遍
            | "tool_execution_end" | "tool_execution_update" => Vec::new(),

            // ── 没见过的形状：原样露出来，别把 AI 的话静默吃掉 ──
            _ => vec![(KIND_RAW, raw.to_owned())],
        }
    }

    /// Claude 系 `message.content` 数组（也可能是字符串）。
    fn content_blocks(&mut self, message: &Value) -> Vec<(&'static str, String)> {
        let content = message.get("content").unwrap_or(&Value::Null);
        if let Some(s) = content.as_str() {
            // ⚠️ 见过逐字增量就不再收整段 —— 那是同一段话的第二遍。
            return if self.saw_delta || s.trim().is_empty() {
                Vec::new()
            } else {
                vec![(KIND_TEXT, s.to_owned())]
            };
        }
        // Cursor 的「工具调用前补发」：带 model_call_id 的那条是重复的，跳过。
        let is_flush = message.get("model_call_id").is_some()
            || message.get("modelCallId").is_some()
            || content
                .as_array()
                .is_some_and(|a| a.iter().any(|b| b.get("model_call_id").is_some()));
        let Some(blocks) = content.as_array() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for b in blocks {
            match json::text(b, "type") {
                "text" => {
                    if is_flush || self.saw_delta {
                        continue;
                    }
                    if let Some(t) = str_content(b, &["text"]) {
                        out.push((KIND_TEXT, t));
                    }
                }
                "thinking" | "reasoning" => {
                    if is_flush {
                        continue;
                    }
                    if let Some(t) = str_content(b, &["thinking", "text"]) {
                        out.push((KIND_THINK, t));
                    }
                }
                "tool_use" | "tool_call" => {
                    let name = str_of(b, &["name", "tool"]).unwrap_or_else(|| "工具".to_owned());
                    out.push((
                        KIND_TOOL,
                        tool_line(&name, tool_arg(b.get("input").unwrap_or(&Value::Null))),
                    ));
                }
                _ => {}
            }
        }
        out
    }
}

/// 取第一个存在且非空的字符串字段（`path` 支持 `a.b` 逐层下钻）。
fn str_of(v: &Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        let mut cur = v;
        let mut ok = true;
        for seg in k.split('.') {
            match cur.get(seg) {
                Some(n) => cur = n,
                None => {
                    ok = false;
                    break;
                }
            }
        }
        if !ok {
            continue;
        }
        let s = match cur {
            Value::String(s) => s.trim().to_owned(),
            Value::Number(n) => n.to_string(),
            Value::Array(a) => a
                .iter()
                .filter_map(|x| x.as_str())
                .collect::<Vec<_>>()
                .join(" ")
                .trim()
                .to_owned(),
            _ => continue,
        };
        if !s.is_empty() {
            return Some(s);
        }
    }
    None
}

/// 取一个**内容**字段（正文 / 思考 / 结果 / 工具结果原文）。
///
/// 和 [`str_of`] 的区别**只有一条：绝不动首尾空白**。
///
/// ⚠️⚠️ 为什么必须分开（2026-10-15 用户报的）：
///    模型是**逐词**吐的，分片形如 `" wants"`。这些内容以前也走 `str_of`（内部 `trim()`），
///    前导空格被吃掉 ⇒ 拼出来就是 `Theuserwantsme…` / `SomeAgent` / `macOSAppleSilicon` /
///    `read_filesays`。**中文不用空格，所以这个 bug 一直没暴露**，现有那批 delta 测试
///    也全是中文、还都不带首尾空格，一条都盖不住。
///    标识符 / 工具名 / 错误串**仍然用 `str_of`**（那里的 trim 是对的，见 `tool_line` 自己也会 trim）。
///
/// ⚠️ 判空用 `is_empty()` 而**不是** `trim().is_empty()`：一个**纯空格的分片**（`" "`）
///    是真实内容 —— 它就是把上一个词和下一个词隔开的那一格，丢掉就又把词粘一起了。
fn str_content(v: &Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        let mut cur = v;
        let mut ok = true;
        for seg in k.split('.') {
            match cur.get(seg) {
                Some(n) => cur = n,
                None => {
                    ok = false;
                    break;
                }
            }
        }
        if !ok {
            continue;
        }
        let s = match cur {
            Value::String(s) => s.to_owned(),
            Value::Number(n) => n.to_string(),
            Value::Array(a) => a
                .iter()
                .filter_map(|x| x.as_str())
                .collect::<Vec<_>>()
                .join(" "),
            _ => continue,
        };
        if !s.is_empty() {
            return Some(s);
        }
    }
    None
}

/// 工具参数里挑一个最有信息量的当提示（命令 / 文件 / 查询词 / 任务键…）。
///
/// ⚠️ 参数**不一定在顶层**：Cursor 是 `{"readToolCall":{"args":{…}}}`、
///    Codex 是 `{"arguments":"…"}`、OpenCode 是 `state.input` —— 先剥掉那层单键包装。
fn tool_arg(v: &Value) -> Option<String> {
    let mut cur = v;
    for _ in 0..3 {
        let Some(o) = cur.as_object() else { break };
        if o.contains_key("args") || o.contains_key("input") {
            break;
        }
        // 只有「单键、且值是对象」才敢往下剥 —— 多键对象本身就是参数表，别乱猜。
        if o.len() != 1 {
            break;
        }
        let only = o.values().next().expect("len == 1");
        if !only.is_object() {
            break;
        }
        cur = only;
    }
    let inner = cur.get("args").or_else(|| cur.get("input")).unwrap_or(cur);
    // 参数本身就是一段字符串（有的客户端直接传命令原文）
    if let Some(s) = inner.as_str().map(str::trim).filter(|s| !s.is_empty()) {
        return Some(s.to_owned());
    }
    str_of(
        inner,
        &[
            "command",
            "cmd",
            "file_path",
            "path",
            "file",
            "pattern",
            "query",
            "task_key",
            "task",
            "project_key",
            "title",
            "url",
            "description",
            "prompt",
        ],
    )
}

/// 一行工具调用：`名称 · 提示`。提示可能很长，砍到一行。
pub(crate) fn tool_line(name: &str, hint: Option<String>) -> String {
    let name = name.trim();
    let name = if name.is_empty() { "工具" } else { name };
    match hint.map(|h| h.trim().to_owned()).filter(|h| !h.is_empty()) {
        Some(h) => {
            let h = if h.chars().count() > TOOL_HINT_MAX {
                let cut: String = h.chars().take(TOOL_HINT_MAX).collect();
                format!("{cut}…")
            } else {
                h
            };
            format!("{name} · {}", h.replace('\n', " "))
        }
        None => name.to_owned(),
    }
}

/// 整段文本一次解析（用于**已经结束**、只剩 stdout 的那些执行）。
pub fn parse_lines(text: &str) -> Vec<LiveLine> {
    let mut p = Parser::new();
    let mut out: Vec<LiveLine> = Vec::new();
    for line in text.lines() {
        let mut steps: Vec<Step> = p.feed(line).into_iter().collect();
        steps.extend(p.drain());
        for st in steps {
            apply(&mut out, st);
        }
    }
    out
}

/// 把一步落到缓冲上：`Append` 接到最后一条同种类的正文后面。
pub fn apply(out: &mut Vec<LiveLine>, step: Step) {
    match step {
        Step::Push(l) => out.push(l),
        Step::Append(t) => match out.last_mut() {
            Some(last) if last.kind == KIND_TEXT || last.kind == KIND_THINK => {
                last.text.push_str(&t)
            }
            // 理论上到不了（`emit` 只在种类相同时才 Append）；真到了就当新行，别丢字。
            _ => out.push(LiveLine::new(KIND_TEXT, t)),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `--mode json` 事件流的真机抓取（见 `real_json_capture_from_this_machine`）。
    const CAP: [&str; 16] = [
        r#"{"type":"session","version":3,"id":"ID","timestamp":"TS","cwd":"/tmp"}"#,
        r#"{"type":"agent_start"}"#,
        r#"{"type":"turn_start"}"#,
        r#"{"type":"message_start","message":{"role":"user","content":[{"type":"text","text":"请把这件事办一下"}],"timestamp":1}}"#,
        r#"{"type":"message_end","message":{"role":"user","content":[{"type":"text","text":"请把这件事办一下"}],"timestamp":1}}"#,
        r#"{"type":"message_start","message":{"role":"assistant","content":[{"type":"text","text":"收到，"}],"stopReason":"pending","timestamp":2}}"#,
        r#"{"type":"message_update","assistantMessageEvent":{"type":"text_start","contentIndex":0,"partial":{"role":"assistant","content":[{"type":"text","text":"收到，"}]}},"message":{"role":"assistant","content":[{"type":"text","text":"收到，"}],"stopReason":"pending"}}"#,
        r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"收到，","partial":{"role":"assistant","content":[{"type":"text","text":"收到，"}]}},"message":{"role":"assistant","content":[{"type":"text","text":"收到，"}],"stopReason":"pending"}}"#,
        r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"我先把","partial":{"role":"assistant","content":[{"type":"text","text":"收到，我先把"}]}},"message":{"role":"assistant","content":[{"type":"text","text":"收到，我先把"}],"stopReason":"pending"}}"#,
        r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"这件事","partial":{"role":"assistant","content":[{"type":"text","text":"收到，我先把这件事"}]}},"message":{"role":"assistant","content":[{"type":"text","text":"收到，我先把这件事"}],"stopReason":"pending"}}"#,
        r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"办一下。","partial":{"role":"assistant","content":[{"type":"text","text":"收到，我先把这件事办一下。"}]}},"message":{"role":"assistant","content":[{"type":"text","text":"收到，我先把这件事办一下。"}],"stopReason":"pending"}}"#,
        r#"{"type":"message_update","assistantMessageEvent":{"type":"text_end","contentIndex":0,"content":"收到，我先把这件事办一下。","partial":{"role":"assistant","content":[{"type":"text","text":"收到，我先把这件事办一下。"}]}},"message":{"role":"assistant","content":[{"type":"text","text":"收到，我先把这件事办一下。"}],"stopReason":"stop"}}"#,
        r#"{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"收到，我先把这件事办一下。"}],"stopReason":"stop","timestamp":3}}"#,
        r#"{"type":"turn_end","message":{"role":"assistant","content":[{"type":"text","text":"收到，我先把这件事办一下。"}],"stopReason":"stop"},"toolResults":[]}"#,
        r#"{"type":"agent_end","messages":[{"role":"user","content":[{"type":"text","text":"请把这件事办一下"}]},{"role":"assistant","content":[{"type":"text","text":"收到，我先把这件事办一下。"}]}],"willRetry":false}"#,
        r#"{"type":"agent_settled"}"#,
    ];

    /// 出错那轮的形状（`stopReason:"error"` + `errorMessage`，content 是空的）。
    const ERR_EV: &str = r#"{"type":"message_start","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":"400: think value \"medium\" is not supported for this model"}}"#;
    const ERR_TEXT: &str = r#"400: think value "medium" is not supported for this model"#;

    fn kinds(lines: &[LiveLine]) -> Vec<(&str, &str)> {
        lines
            .iter()
            .map(|l| (l.kind.as_str(), l.text.as_str()))
            .collect()
    }

    /// ⚠️⚠️ **流式分片的首尾空格一个字都不能动**。
    ///
    /// 2026-10-15 用户报的：思考 / 正文里的英文单词全粘在一起 —— `Theuserwantsme…`、
    /// `SomeAgent`、`macOSAppleSilicon`、`read_filesays`。根因是 `str_of` 对**内容字段**
    /// 也 `trim()` 了：模型是**逐词**吐的（每个分片形如 `" wants"`），前导空格被吃掉，
    /// 拼接起来就没有词间空格了。**中文不用空格 ⇒ 这个 bug 一直没被发现**，
    /// 现有那批 delta 测试也全是中文、还都不带首尾空格，一条都盖不住。
    #[test]
    fn streaming_fragments_keep_their_spaces() {
        // ① 外部 CLI 的逐字增量（Claude Code）
        let a = parse_lines(concat!(
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"Hello"}}}"#,
            "\n",
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":" world"}}}"#,
            "\n",
        ));
        assert_eq!(
            kinds(&a),
            [("text", "Hello world")],
            "词间空格被吃了：{:?}",
            kinds(&a)
        );

        // ② 内置助手自己译的那一路（`message` + `delta:true`）
        let b = parse_lines(concat!(
            r#"{"type":"message","role":"assistant","content":"read_file","delta":true}"#,
            "\n",
            r#"{"type":"message","role":"assistant","content":" says images/binary","delta":true}"#,
            "\n",
        ));
        assert_eq!(
            kinds(&b),
            [("text", "read_file says images/binary")],
            "{:?}",
            kinds(&b)
        );

        // ③ 思考走的是同一条取字符串的路，同样不能丢空格
        let c = parse_lines(concat!(
            r#"{"type":"reasoning","text":"The user"}"#,
            "\n",
            r#"{"type":"reasoning","text":" wants me"}"#,
            "\n",
        ));
        assert_eq!(
            kinds(&c),
            [("think", "The user wants me")],
            "{:?}",
            kinds(&c)
        );
    }

    /// 自定义命令（或没开结构化开关的老命令）的普通文本输出：**一行都不能丢**。
    #[test]
    fn plain_text_output_survives_as_raw() {
        let lines = parse_lines("正在思考…\n\n好了，建完了\n");
        assert_eq!(
            kinds(&lines),
            [("raw", "正在思考…"), ("raw", "好了，建完了")]
        );
    }

    /// Claude Code / WorkBuddy CLI：整段 assistant 消息取正文，工具调用单独一行。
    #[test]
    fn claude_style_assistant_message() {
        // ⚠️ 事件是**一行一个 JSON**（JSONL），所以测试里也得写成一行 ——
        //    多行 JSON 逐行读进来只会被当成「不是 JSON」，退化成原文。
        let ev = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"我先看看这条任务。"},{"type":"tool_use","name":"get_task","input":{"task_key":"ALT3-3"}}]}}"#;
        let lines = parse_lines(&format!(
            "{ev}\n{}",
            r#"{"type":"result","result":"我先看看这条任务。"}"#
        ));
        assert_eq!(
            kinds(&lines),
            [
                ("text", "我先看看这条任务。"),
                ("tool", "get_task · ALT3-3")
            ],
            "result 是同一段话的第二遍，不能重复显示"
        );
    }

    /// ⚠️ 开了逐字增量之后，后面那条完整的 assistant 是**同一段话**，不能再收一遍。
    #[test]
    fn streaming_deltas_win_over_the_full_message() {
        let text = [
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"你"}}}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"好"}}}"#,
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"你好"}]}}"#,
            r#"{"type":"result","result":"你好"}"#,
        ]
        .join("\n");
        let lines = parse_lines(&text);
        assert_eq!(
            kinds(&lines),
            [("text", "你好")],
            "逐字增量要合并成一行、且不与整段重复"
        );
    }

    /// 思考过程单独一类 —— 用户要的是「AI 的实时输出」，思考也算，但要能一眼分开。
    #[test]
    fn thinking_is_its_own_kind() {
        let text = [
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"先看项目"}}}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"好"}}}"#,
        ]
        .join("\n");
        assert_eq!(
            kinds(&parse_lines(&text)),
            [("think", "先看项目"), ("text", "好")]
        );
    }

    /// ⚠️⚠️ **内置助手自己译出来的那几种形状**（`assistant/mod.rs::feed_line` 发出去的）。
    ///
    /// 用户 2026-10-15 报「思考过程不显示」：`reasoning` 那一支原来**只读 `part.text`**
    /// （OpenCode 的形状），内置助手发的 `text` 在顶层 ⇒ 整行被**静默丢掉**。
    /// 工具调用则是参数丢了（原来只读 Gemini 的 `parameters`，内置助手发的是 `arguments`）。
    #[test]
    fn the_builtin_assistants_own_shapes_are_understood() {
        let text = [
            // 正文（逐字增量）
            r#"{"type":"message","role":"assistant","content":"我看看","delta":true}"#,
            // 思考：**顶层 text，没有 part**
            r#"{"type":"reasoning","text":"先列一下项目"}"#,
            // 工具调用：**arguments**（不是 Gemini 的 parameters）
            r#"{"type":"tool_use","name":"get_task","arguments":{"task_key":"ALT3-3"}}"#,
            // 子代理那一行：参数只有 `task`，那一句话就是「它在找什么」，行上得露出来
            r#"{"type":"tool_use","name":"search_agent","arguments":{"task":"找登录接口在哪"}}"#,
            r#"{"type":"error","error":"模型不给力"}"#,
        ]
        .join("\n");
        assert_eq!(
            kinds(&parse_lines(&text)),
            [
                ("text", "我看看"),
                ("think", "先列一下项目"),
                ("tool", "get_task · ALT3-3"),
                ("tool", "search_agent · 找登录接口在哪"),
                ("err", "模型不给力"),
            ]
        );
    }

    /// Cursor：`tool_call` 只认 completed；带 `model_call_id` 的补发要跳过（官方文档明说）。
    #[test]
    fn cursor_tool_calls_and_partial_flushes() {
        let text = [
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"读一下"}],"model_call_id":"m1"}}"#,
            r#"{"type":"tool_call","subtype":"started","tool_call":{"readToolCall":{"args":{"path":"README.md"}}}}"#,
            r#"{"type":"tool_call","subtype":"completed","tool_call":{"readToolCall":{"args":{"path":"README.md"}}}}"#,
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"读完了"}]}}"#,
        ]
        .join("\n");
        assert_eq!(
            kinds(&parse_lines(&text)),
            [("tool", "read · README.md"), ("text", "读完了")],
            "补发的那条（model_call_id）要跳过，started 只报开始、没有内容"
        );
    }

    /// Codex：`item.completed` 里按 `item.type` 分流；`turn.completed` 这种计数不进输出栏。
    #[test]
    fn codex_items() {
        let text = [
            r#"{"type":"thread.started","thread_id":"t1"}"#,
            r#"{"type":"turn.started"}"#,
            r#"{"type":"item.started","item":{"id":"i1","type":"command_execution","command":"bash -lc ls","status":"in_progress"}}"#,
            r#"{"type":"item.completed","item":{"id":"i2","type":"reasoning","text":"先列目录"}}"#,
            r#"{"type":"item.completed","item":{"id":"i3","type":"command_execution","command":"bash -lc ls"}}"#,
            r#"{"type":"item.completed","item":{"id":"i4","type":"agent_message","text":"目录里有 docs。"}}"#,
            r#"{"type":"turn.completed","usage":{"input_tokens":1}}"#,
        ]
        .join("\n");
        assert_eq!(
            kinds(&parse_lines(&text)),
            [
                ("think", "先列目录"),
                ("tool", "命令 · bash -lc ls"),
                ("text", "目录里有 docs。")
            ]
        );
    }

    /// OpenCode：`text` / `reasoning` / `tool_use` 三种，元信息（step_*）不进输出栏。
    #[test]
    fn opencode_events() {
        let text = [
            r#"{"type":"step_start","timestamp":1,"sessionID":"s"}"#,
            r#"{"type":"reasoning","part":{"type":"reasoning","text":"想一下"}}"#,
            r#"{"type":"text","part":{"type":"text","text":"好，我来建项目。"}}"#,
            r#"{"type":"tool_use","part":{"tool":"projecty_create_project","state":{"status":"completed","title":"新建项目 商机系统"}}}"#,
            r#"{"type":"step_finish","part":{"type":"step-finish"}}"#,
        ]
        .join("\n");
        assert_eq!(
            kinds(&parse_lines(&text)),
            [
                ("think", "想一下"),
                ("text", "好，我来建项目。"),
                ("tool", "projecty_create_project · 新建项目 商机系统")
            ]
        );
    }

    /// 没见过的事件形状 ⇒ 原文露出来。客户端加了新事件名，界面不能变瞎。
    #[test]
    fn unknown_event_shapes_are_shown_not_dropped() {
        let lines = parse_lines(r#"{"type":"brand.new.thing","payload":{"x":1}}"#);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].kind, "raw");
        assert!(lines[0].text.contains("brand.new.thing"));
    }

    /// stderr 那种「不是 JSON 的一行」和事件流里的 error 都要能显示。
    #[test]
    fn errors_are_visible() {
        assert_eq!(
            kinds(&parse_lines(r#"{"type":"error","message":"额度用完了"}"#)),
            [("err", "额度用完了")]
        );
        let raw = parse_lines("zsh: command not found: claude");
        assert_eq!(raw[0].kind, "raw");
    }

    /// 工具提示里可能是一整段命令 —— 只留一行、砍到上限。
    #[test]
    fn long_tool_hints_are_clipped_to_one_line() {
        let long = "x".repeat(400);
        let ev = format!(
            r#"{{"type":"tool_call","subtype":"completed","tool_call":{{"runToolCall":{{"args":{{"command":"{long}"}}}}}}}}"#
        );
        let lines = parse_lines(&ev);
        assert_eq!(lines.len(), 1);
        assert!(
            lines[0].text.chars().count() < 200,
            "太长：{}",
            lines[0].text.len()
        );
        assert!(lines[0].text.ends_with('…'));
    }

    /// 空行 / 纯空白不吃掉 `last`，否则一段话会被空行切成好几块。
    #[test]
    fn blank_lines_do_not_break_coalescing() {
        let text = [
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"甲"}}}"#,
            "",
            "   ",
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"乙"}}}"#,
        ]
        .join("\n");
        assert_eq!(kinds(&parse_lines(&text)), [("text", "甲乙")]);
    }

    /// 一个 assistant 事件里同时有正文和工具调用 ⇒ 两行都要出来（不能只取第一段）。
    #[test]
    fn multiple_parts_in_one_event_all_come_out() {
        let ev = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"查一下"},{"type":"tool_use","name":"get_task","input":{"task_key":"A-1"}},{"type":"tool_use","name":"list_comments","input":{}}]}}"#;
        let mut p = Parser::new();
        let mut steps: Vec<Step> = p.feed(ev).into_iter().collect();
        steps.extend(p.drain());
        let mut out = Vec::new();
        for s in steps {
            apply(&mut out, s);
        }
        assert_eq!(
            kinds(&out),
            [
                ("text", "查一下"),
                ("tool", "get_task · A-1"),
                ("tool", "list_comments")
            ]
        );
    }

    /// **真机抓下来的一轮**（2026-10-13，本机 `opencode run --format json --thinking`）。
    ///
    /// 上面那些用例是按文档构造的；这一条是**实测原文**（只把 id / 时间戳换成了占位符）——
    /// 客户端升级换了字段名的话，这条会先红。别再手写形状，照真输出抄。
    #[test]
    fn real_opencode_capture_from_this_machine() {
        let text = [
            r#"{"type":"step_start","timestamp":1,"sessionID":"ses_x","part":{"id":"prt_a","type":"step-start","messageID":"msg_a","sessionID":"ses_x"}}"#,
            r#"{"type":"reasoning","timestamp":2,"sessionID":"ses_x","part":{"id":"prt_b","type":"reasoning","text":"The user is asking me to only respond with \"收到\" and not call any tools.","time":{"start":1,"end":2},"messageID":"msg_a","sessionID":"ses_x"}}"#,
            r#"{"type":"text","timestamp":3,"sessionID":"ses_x","part":{"id":"prt_c","type":"text","text":"收到","time":{"start":1,"end":3},"messageID":"msg_a","sessionID":"ses_x"}}"#,
            r#"{"type":"step_finish","timestamp":3,"sessionID":"ses_x","part":{"id":"prt_d","reason":"stop","type":"step-finish","messageID":"msg_a","sessionID":"ses_x"}}"#,
        ]
        .join("\n");
        let lines = parse_lines(&text);
        assert_eq!(
            kinds(&lines),
            [
                (
                    "think",
                    "The user is asking me to only respond with \"收到\" and not call any tools."
                ),
                ("text", "收到")
            ],
            "真机这一轮只有 reasoning + text，step_start / step_finish 不该进输出栏"
        );
    }

    /// ⚠️ 真机那一轮里 `tool_use` 是**另一种形状**：`part.state.title` 才是人话
    /// （本机实测 `{"part":{"tool":"projecty_create_project","state":{"status":"completed","title":"新建项目 商机系统"}}}`）。
    #[test]
    fn real_opencode_tool_use_shape() {
        let ev = r#"{"type":"tool_use","timestamp":1,"sessionID":"ses_x","part":{"id":"prt_e","type":"tool","tool":"projecty_create_project","callID":"call_1","state":{"status":"completed","title":"新建项目 商机系统","input":{"project_key":"SHANGJI"},"output":"ok"}}}"#;
        assert_eq!(
            kinds(&parse_lines(ev)),
            [("tool", "projecty_create_project · 新建项目 商机系统")]
        );
    }

    /// 增量解析器和整段解析必须给出**一模一样**的结果（两条路共用一套规则）。
    #[test]
    fn incremental_and_batch_agree() {
        let text = [
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"甲"}}}"#,
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"乙"}}"#,
            "不是 JSON 的一行",
            r#"{"type":"text","part":{"type":"text","text":"丙"}}"#,
        ]
        .join("\n");

        let batch = parse_lines(&text);

        let mut p = Parser::new();
        let mut inc: Vec<LiveLine> = Vec::new();
        for line in text.lines() {
            let mut steps: Vec<Step> = p.feed(line).into_iter().collect();
            steps.extend(p.drain());
            for s in steps {
                apply(&mut inc, s);
            }
        }
        assert_eq!(batch, inc);
    }

    /// **真机抓下来的一轮**（2026-10-14，本机 `--mode json -p ...`）。
    ///
    /// ⚠️ 当时的 provider 是本地假 openai 端点（本机 ollama 那个模型在报 500，拿不到稳定输出）
    ///    —— 事件形状与真 provider 一致，差异只在 `message` 里的 api/provider/model/usage 字段。
    ///
    /// 要钉死三件事：① 逐字增量拼成**一行**（不是四行）；② `message_end` 的全文**不重复显示**；
    /// ③ user 的提示词回显和各种生命周期事件一行都不占。
    #[test]
    fn real_json_capture_from_this_machine() {
        let text = CAP.join("\n");
        let lines = parse_lines(&text);
        assert_eq!(
            kinds(&lines),
            [("text", "收到，我先把这件事办一下。")],
            "这一轮只该有一行正文：增量接起来、message_end 去重、user 回显不显示"
        );
        // 增量路径和整段路径必须给出同一个结果
        let mut p = Parser::new();
        let mut inc: Vec<LiveLine> = Vec::new();
        for line in text.lines() {
            let mut steps: Vec<Step> = p.feed(line).into_iter().collect();
            steps.extend(p.drain());
            for s in steps {
                apply(&mut inc, s);
            }
        }
        assert_eq!(lines, inc, "逐行喂和整段喂必须一致");
    }

    /// `message_start` / `message_end` 里 **user 那条是提示词回显** ——
    /// 界面上本来就知道用户让它干什么，再占一行就是噪音。
    #[test]
    fn user_prompt_echo_is_not_shown() {
        let text = [
            r#"{"type":"message_start","message":{"role":"user","content":[{"type":"text","text":"请把这件事办一下"}],"timestamp":1}}"#,
            r#"{"type":"message_end","message":{"role":"user","content":[{"type":"text","text":"请把这件事办一下"}],"timestamp":1}}"#,
        ]
        .join("\n");
        assert_eq!(
            parse_lines(&text),
            Vec::<LiveLine>::new(),
            "user 的回显不该进输出栏"
        );
    }

    /// 出错那一轮：`content` 是空的、话在 `errorMessage` 里 —— 不露出来用户只看到「没输出」。
    /// （本机实测：模型不认 thinking 等级时报 `400: ... think value "medium" is not supported`）
    #[test]
    fn error_message_is_visible() {
        let ev = ERR_EV;
        assert_eq!(kinds(&parse_lines(ev)), [("err", ERR_TEXT)]);
    }

    /// 不开增量的 provider：没有 `text_delta`，全文在 `message_end` 里 —— 也得显示，
    /// 且只显示一次（`message_start` 那次也可能带部分内容）。
    #[test]
    fn full_message_without_deltas_is_shown_once() {
        let text = [
            r#"{"type":"message_start","message":{"role":"assistant","content":[],"stopReason":"pending"}}"#,
            r#"{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"一句话就答完了。"}],"stopReason":"stop"}}"#,
            r#"{"type":"agent_settled"}"#,
        ]
        .join("\n");
        assert_eq!(kinds(&parse_lines(&text)), [("text", "一句话就答完了。")]);
    }

    /// 工具调用：`tool_execution_start` 报一行（名字 + 最有信息量的参数），
    /// `tool_execution_end` 带结果但**不再报一遍**（否则每个工具出两行）。
    #[test]
    fn tool_execution_start_shows_one_line() {
        let start = r#"{"type":"tool_execution_start","toolCallId":"c1","toolName":"bash","args":{"command":"ls -la /tmp"}}"#;
        let end = r#"{"type":"tool_execution_end","toolCallId":"c1","toolName":"bash","args":{"command":"ls -la /tmp"},"result":{"output":"..."},"isError":false}"#;
        assert_eq!(kinds(&parse_lines(start)), [("tool", "bash · ls -la /tmp")]);
        assert_eq!(
            parse_lines(end),
            Vec::<LiveLine>::new(),
            "_end 不该再报一遍"
        );
        // 读文件那类：提示取 path
        let read = r#"{"type":"tool_execution_start","toolCallId":"c2","toolName":"read","args":{"path":"/tmp/a.rs"}}"#;
        assert_eq!(kinds(&parse_lines(read)), [("tool", "read · /tmp/a.rs")]);
    }

    /// 不认识的事件（版本升级加了新类型）=> 原样露出来，不静默吃掉。
    #[test]
    fn unknown_events_survive_as_raw() {
        let ev = r#"{"type":"some_future_event","whatever":1}"#;
        assert_eq!(kinds(&parse_lines(ev)), [("raw", ev)]);
    }

    // ── Gemini CLI（`-p … --output-format stream-json`，2026-10-14 解包 0.64.0 核过）──
    //
    // ⚠️ 下面这几条是**按包里的 emitEvent 原文构造**的（不是真机抓的）—— npm 在本机被
    //    沙箱挡着装不上，抓不到真输出。字段名与 `JsonStreamEventType` 一一对应，
    //    Gemini 改形状时这几条会先红。

    /// 助手正文是**逐片**来的：`{"type":"message","role":"assistant","content":…,"delta":true}`
    /// ⇒ 拼成一行；`role:"user"` 的提示词回显和 `init` 一行都不占。
    #[test]
    fn gemini_message_deltas_are_joined_and_user_echo_is_dropped() {
        let text = [
            r#"{"type":"init","timestamp":"t","session_id":"s","model":"gemini-2.5-pro"}"#,
            r#"{"type":"message","timestamp":"t","role":"user","content":"帮我看看 PROJ-12"}"#,
            r#"{"type":"message","timestamp":"t","role":"assistant","content":"好","delta":true}"#,
            r#"{"type":"message","timestamp":"t","role":"assistant","content":"的","delta":true}"#,
            r#"{"type":"message","timestamp":"t","role":"assistant","content":"，我去看。","delta":true}"#,
        ]
        .join("\n");
        assert_eq!(kinds(&parse_lines(&text)), [("text", "好的，我去看。")]);
    }

    /// 工具调用：Gemini 的 `tool_use` **没有 `part`**（OpenCode 才有），提示取 `parameters`。
    /// 工具结果成功的**不显示**（每跑一个工具就一行会把正文冲没）；失败的必须露。
    #[test]
    fn gemini_tool_use_and_only_failing_tool_results() {
        let use_ev = r#"{"type":"tool_use","timestamp":"t","tool_name":"run_shell_command","tool_id":"c1","parameters":{"command":"ls -la /tmp"}}"#;
        assert_eq!(
            kinds(&parse_lines(use_ev)),
            [("tool", "run_shell_command · ls -la /tmp")]
        );
        let ok = r#"{"type":"tool_result","timestamp":"t","tool_id":"c1","status":"success","output":"total 0"}"#;
        assert_eq!(
            parse_lines(ok),
            Vec::<LiveLine>::new(),
            "成功的工具结果不该占一行"
        );
        let bad = r#"{"type":"tool_result","timestamp":"t","tool_id":"c1","status":"error","output":"","error":{"type":"TOOL_EXECUTION_ERROR","message":"command not found: foo"}}"#;
        assert_eq!(
            kinds(&parse_lines(bad)),
            [("err", "command not found: foo")]
        );
    }

    /// ⚠️⚠️ Gemini 的**终局失败**只有 `status:"error"` + `error.message`、**没有 `result` 正文**
    /// ⇒ 不特判就整条被丢，用户只看到「没输出」。
    #[test]
    fn gemini_terminal_error_result_is_visible() {
        let ev = r#"{"type":"result","timestamp":"t","status":"error","error":{"type":"FatalError","message":"API key not valid"},"stats":{"total_tokens":0}}"#;
        assert_eq!(kinds(&parse_lines(ev)), [("err", "API key not valid")]);
        // 成功的 result 只有 stats，一个字都不该冒出来
        let ok =
            r#"{"type":"result","timestamp":"t","status":"success","stats":{"total_tokens":10}}"#;
        assert_eq!(parse_lines(ok), Vec::<LiveLine>::new());
    }

    /// 事件流里的 `error`（Gemini 带 `severity`）要能显示。
    #[test]
    fn gemini_error_event_is_visible() {
        let ev = r#"{"type":"error","timestamp":"t","severity":"error","message":"模型返回 429"}"#;
        assert_eq!(kinds(&parse_lines(ev)), [("err", "模型返回 429")]);
    }

    /// Gemini 还没见过的形状照样原样露出来（别的客户端升级加事件名时同理）。
    #[test]
    fn gemini_unknown_events_survive_as_raw() {
        let ev = r#"{"type":"citation","timestamp":"t","uri":"https://x"}"#;
        assert_eq!(kinds(&parse_lines(ev)), [("raw", ev)]);
    }

}
