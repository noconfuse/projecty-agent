//! 只读搜索**子代理**（`search_agent`）—— 主 agent 把「要翻很多文件才能定位」的活派出去，
//! 自己只收一份结论。
//!
//! 三条边界（2026-11-04 用户拍板）：
//!
//! · **空白上下文**：它看不到我们这轮的上文，只拿到派活那句话 + 一份固定提示词。
//!   省的就是主上文 —— 探索过程（几十次读文件、每次几万字符）留在它自己那一圈里。
//! · **只读**：工具集里**根本没有**写文件和跑命令那几件（见 [`local::search_tools`]）。
//!   「只读」不靠提示词劝 —— 模型看不到入口，就不存在劝不住。权限档跟派它的那次执行
//!   **同一个**：该问人的（敏感文件、目录外）照问，这里砍掉的只是「能改东西」。
//! · **不递归**：它的工具集里没有 `search_agent` 自己 ⇒ 物理上派不出第二层，
//!   所以没有「深度」这个概念要管，也不需要计数器。
//! · **走到头必须给结论**：步数花完（[`SUB_MAX_TURNS`]）不算跑完 —— 那一次 rig 只回
//!   `MaxTurns`，我们拿它带回来的历史**再要一次、这次不挂任何工具**，它只能作答
//!   （见 [`prompts::SUB_WRAP_UP`]）。代价是多一次请求，换的是主 agent 收到结论而不是报错。
//!
//! ⚠️ 代价要认：它是**从零重跑**一遍（重新探索、静态文件重新读），主 agent 拿到的是
//!    二手结论。一句 grep 就能查到的事派它纯亏 —— 这句写在工具描述里
//!    （[`prompts::DESC_SEARCH_AGENT`]）。**不**加「一次执行最多派 N 个」那种运行期闸门：
//!    那是静默能力上限（2026-11-04 用户明确不要），真出现滥用再拿证据定判据。
//!
//! 过程落在 `logs/<执行 id>-sub.jsonl`（[`crate::history::SubStep`]）：界面那一栏**每秒读它
//! 一次**，跑完也读它 —— 同一份文件、同一个出口，没有「实时一套、回看一套」两码事。
//! 时间线上它就是一行（`search_agent` 那次工具调用本身，转圈和耗时都是现成的），
//! 点开才是右侧那一栏。
//!
//! ⚠️ 这一档**不**给子代理做上文压缩（压缩长在 `run` 那一层，套两圈就是第二套机制）：
//!    它读大了会撞窗口，撞了就把真实原因照实写回工具结果，让主 agent 自己上。

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rig::agent::{AgentRunner, MultiTurnStreamItem};
use rig::completion::PromptError;
use rig::message::{Message, ToolName};
use rig::streaming::{Item, StreamEvent};
use rig::tool::{DynamicTool, ToolExecutionError, ToolOutput};
use serde_json::{Value, json};

use super::{Settings, build_model, caps, effort, errors, local, make_agent, one_line, prompts, retry};
use crate::history::{self, SubStep};
use crate::json;
use crate::stream::{KIND_ERR, KIND_RETRYING, KIND_TEXT, KIND_THINK, KIND_TOOL};

/// 子代理自己那一圈最多走几步（一轮 = 一次模型调用 + 它要的工具跑完）。
///
/// 主 agent 的总预算是 `MAX_TURNS = 50`（它要边问边改，用得了那么多）。这里原来是 12，
/// 实测太小（2026-11-04 隔离实例：「读一遍这个仓库」走到 12 轮就断了，界面上只留一个
/// `reached the max turns limit of 12`，主 agent 收到的是报错、不是结论）⇒ 30。
///
/// ⚠️ 上限本身不产结论：走到头还得靠 [`prompts::SUB_WRAP_UP`] 那一次**不给工具**的收尾，
///    否则数字调多大都只是把同一个错推后几轮。
pub const SUB_MAX_TURNS: usize = 30;

/// 收尾那一次只给一步：它没有工具，一次就该把那三段写完。
const WRAP_TURNS: usize = 1;

/// 存进过程文件的一行最多留多少字。
///
/// ⚠️ 必须有：`read_file` 一次能回 200 KB，原样存下去一次搜索就是几十 MB。这一栏是给
///    人扫一眼「它翻了哪些东西」的，不是给人复读全文的。
const STEP_MAX: usize = 4000;
/// 子代理的「派活」那一行（右栏标题）。只走实时通道，落盘时标题挂在每条 step 上。
const KIND_TASK: &str = "task";

/// 正文攒到这么多字落一行：一个字一行会把文件撑成几万行，全攒到最后又看不到「在跑」。
const FLUSH_AT: usize = 400;

/// 一次执行里第几个子代理（进程内全局递增，够唯一 —— 它只用来把步骤归堆）。
static SEQ: AtomicUsize = AtomicUsize::new(0);

/// `search_agent` 工具本体。
///
/// 参数只有 `task` 一件：子代理的根就是**这次会话的工作目录**，要它只看某个子目录，
/// 把话写进 `task` 里就行（「只看 src/ 下面」）。不另开一个 `path` 参数 ——
/// 那两个入口说的是同一件事。
pub fn tool(ctx: local::ToolCtx, settings: Arc<Settings>) -> DynamicTool {
    DynamicTool::new(
        ToolName::new("search_agent").expect("工具名非空"),
        prompts::DESC_SEARCH_AGENT,
        json!({
            "type": "object",
            "properties": {
                "task": {
                    "type": "string",
                    "description": "要它查什么（**它看不到我们这轮的上文**，要把背景一并写清楚）"
                }
            },
            "required": ["task"]
        }),
        move |args: Value| {
            let ctx = ctx.clone();
            let settings = settings.clone();
            Box::pin(async move {
                let task = json::text(&args, "task");
                if task.trim().is_empty() {
                    return Err(ToolExecutionError::invalid_args(
                        "要说清让子代理查什么 —— 它看不到这轮的上文，只认这句话",
                    ));
                }
                Ok(ToolOutput::text(search(&ctx, &settings, task.trim()).await))
            })
        },
    )
}

/// 跑一个子代理，回**给主 agent 的那段话**（结论 + 跑了多少）。
///
/// 失败不抛错、也不留空串：把原因照实写回工具结果里。空串会让主 agent 把「没跑成」
/// 答成「没有这个东西」，那是比失败更难查的一件事。
async fn search(ctx: &local::ToolCtx, settings: &Settings, task: &str) -> String {
    let id = format!("sub-{}", SEQ.fetch_add(1, Ordering::Relaxed));
    let mut rec = Recorder::new(&id, task, &ctx.run_id, ctx.status.clone());
    // 派活那句话先推过去：右栏标题不用等第一条正文/工具行落盘才出现。
    rec.notify(KIND_TASK, task);

    // 思考强度跟主会话**同一个口径**（界面上那个档位是唯一事实源，不能它设了、子代理不认）。
    let strength = effort::plan(
        caps::effective_provider(settings)
            .as_deref()
            .unwrap_or_default(),
        &caps::effective_model(settings),
        effort::level_from(settings.reasoning_effort.as_deref()),
    );
    let mut walk = Walk::default();
    let mut capped = false;

    let mut stop = match kick(settings, &strength, ctx, task, None, true, SUB_MAX_TURNS) {
        Err(msg) => {
            rec.push(KIND_ERR, &msg);
            return format!("子代理没跑成：{msg}");
        }
        Ok(runner) => drain(runner, &mut rec, ctx, &mut walk).await,
    };

    // 步数花完 ≠ 查完了：rig 这时只回一个 `MaxTurns`，里面带着它已经走过的全部历史 ⇒
    // 拿那份历史**再要一次回答，这一次一件工具都不挂**，它只能把翻到的写下来。
    if let Drain::Failed(PromptError::MaxTurns { chat_history, .. }) = stop {
        capped = true;
        walk.answer.clear();
        stop = match kick(
            settings,
            &strength,
            ctx,
            prompts::SUB_WRAP_UP,
            Some(chat_history),
            false,
            WRAP_TURNS,
        ) {
            Err(msg) => {
                // 收尾没起成：前面那 30 步是真的翻了东西，照实落到下面「没给出结论」那句里。
                rec.push(KIND_ERR, &format!("收尾那一步没起成：{msg}"));
                Drain::Ended
            }
            Ok(runner) => drain(runner, &mut rec, ctx, &mut walk).await,
        };
    }

    if let Drain::Stopped = stop {
        rec.push(KIND_ERR, "人被停掉了");
        return "（子代理被停掉了 —— 这轮是点了停止才断的，不是查完了。）".to_owned();
    }
    let head = format!(
        "（子代理走了 {} 步：读文件 {} 次、搜 {} 次、列目录 {} 次{}）\n",
        walk.turns,
        walk.n_read,
        walk.n_grep,
        walk.n_list,
        if capped {
            "，步数用完又补了一次收尾"
        } else {
            ""
        }
    );
    if let Drain::Failed(e) = stop {
        let friendly = errors::friendly_prompt_error(&e);
        tracing::warn!(run = %ctx.run_id, error = %e, "子代理调用模型失败");
        rec.push(KIND_ERR, &friendly.message);
        return format!(
            "子代理没跑成：{}\n（它已经翻过的东西在界面右侧「子代理」那一栏里。）",
            friendly.message
        );
    }

    if walk.answer.trim().is_empty() {
        // 跑完了却一句结论都没给 —— 这是失败，不能当成「它说没有」。
        rec.push(KIND_ERR, "跑完了，但没有结论");
        return format!(
            "{head}子代理跑完了却没给出结论（它翻过的东西在界面右侧「子代理」那一栏里）。\
             要判断这个仓库里到底有没有，别照这句下结论，自己 grep + read_file 再看一遍。"
        );
    }
    format!("{head}{}", walk.answer.trim())
}

/// 这一圈走过的东西：步数、各件工具用了几次、最后一轮的正文。
#[derive(Default)]
struct Walk {
    turns: usize,
    n_read: usize,
    n_grep: usize,
    n_list: usize,
    /// 最后一轮的正文才是结论：每次工具调用前那段是过场话，清掉。
    answer: String,
}

/// 一次「子代理」调用起手：`with_tools` = 挂那三件只读工具，`history` = 接着往下走的上文。
///
/// 收尾那一次 `with_tools = false` ⇒ 传一份**空工具集**（rig 在 tools 为空时整个字段不放进
/// 请求，见 `openai/wire/chat.rs`）—— 不是劝它别调，是它看不到入口。
/// 每次现取模型：`kick` 把 model 移交给 builder，第二次没有可复用的那一份。
///
/// agent 本体走主 agent 同一个 [`make_agent`]：思考强度、`parallel_tool_calls` 该不该发、
/// `.options(…)` 与它的先后顺序 —— 这些规矩只许住在一个地方。
fn kick(
    settings: &Settings,
    strength: &effort::Plan,
    ctx: &local::ToolCtx,
    prompt: &str,
    history: Option<Vec<Message>>,
    with_tools: bool,
    turns: usize,
) -> Result<AgentRunner, String> {
    let model = build_model(settings).map_err(|e| format!("{e:#}"))?;
    let tools: Vec<DynamicTool> = if with_tools {
        local::search_tools(ctx.clone())
    } else {
        Vec::new()
    };
    let provider = caps::effective_provider(settings).unwrap_or_default();
    let agent = make_agent(
        model,
        prompts::sub_preamble(SUB_MAX_TURNS),
        tools,
        strength,
        &provider,
        turns,
    );
    let mut runner = agent.prompt(prompt).max_turns(turns);
    if let Some(h) = history {
        runner = runner.history(h);
    }
    // ⚠️ 交回 runner 而不是 `.stream()`：`drain` 要在限流 / 超时的时候**按同一份请求**
    //    重开一条流（见 `retry` 模块头），流是一次性的、clone 不了。
    Ok(runner)
}

/// 一条流为什么停了。
enum Drain {
    /// 模型自己说完了。
    Ended,
    /// 人按了主运行那个停止按钮。
    Stopped,
    /// 流里报错（触顶 `MaxTurns` 也走这支）。
    Failed(PromptError),
}

/// 抽干一条流：过程逐步落盘、计数、正文攒进 `walk`；停止只有一个入口 —— 人按了主运行那个
/// 停止按钮这里就跟着收手（不另设「停子代理」的第二个按钮，两个停止说不清差别）。
async fn drain(
    runner: AgentRunner,
    rec: &mut Recorder,
    ctx: &local::ToolCtx,
    walk: &mut Walk,
) -> Drain {
    // 这一段已经重试了几次（见 `retry` 模块头）。
    let mut retries = 0u32;
    loop {
        // 限流 / 超时重试要**原样再发一次** ⇒ 每次从同一个 runner 重开一条流。
        let mut stream = runner.clone().stream();
        // 静默守卫：等模型说话超过 3 分钟没有任何数据 ⇒ 当成超时；工具执行期间不计时。
        let mut idle = retry::Idle::default();
        // 这一条流吐过东西没有：吐过就不再从头重放（界面上会重复、步数也会多算一遍）。
        let mut emitted = false;
        // 这一条流是因为「要重试」才 break 的，不是走完了。
        let mut again = false;
        while let Some(item) = idle.next(&mut stream).await {
            if ctx.status.stop_requested(&ctx.run_id) {
                rec.flush();
                return Drain::Stopped;
            }
            if item.is_ok() {
                emitted = true;
            }
            match item {
                Err(e) => {
                    rec.flush();
                    // 只读工具没有副作用，但过程会重复落一遍 —— 所以仍然只在「一个字都没吐」
                    // 时才重开这一段。撞顶（`MaxTurns`）不会被判成可重试。
                    if !emitted {
                        if let Some((wait, note)) = retry::plan(&e, retries + 1) {
                            retries += 1;
                            // 瞬时「重试中」：只走 SSE、不落盘（见 KIND_RETRYING）。
                            // 限流 / 超时这段等待最容易让人以为卡死了 —— 右栏当场画 spinner，
                            // 重试成功模型接着吐字就消失。
                            rec.notify(KIND_RETRYING, &note);
                            tokio::time::sleep(wait).await;
                            again = true;
                            break;
                        }
                    }
                    return Drain::Failed(e);
                }
                Ok(MultiTurnStreamItem::StreamAssistantItem(Item::Event(StreamEvent::Text {
                    text,
                    ..
                }))) => {
                    rec.say(KIND_TEXT, &text);
                    walk.answer.push_str(&text);
                }
                Ok(MultiTurnStreamItem::StreamAssistantItem(Item::Event(StreamEvent::Reasoning {
                    text,
                    ..
                }))) => {
                    rec.say(KIND_THINK, &text);
                }
                Ok(MultiTurnStreamItem::ToolCall { tool_call }) => {
                    idle.tool_call();
                    walk.answer.clear();
                    let name = tool_call.function.name.to_string();
                    let args = Value::Object(tool_call.function.arguments.clone());
                    match name.as_str() {
                        "read_file" => walk.n_read += 1,
                        "grep" => walk.n_grep += 1,
                        "list_dir" => walk.n_list += 1,
                        _ => {}
                    }
                    rec.push(KIND_TOOL, &format!("{name} {}", step_hint(&args)));
                }
                Ok(MultiTurnStreamItem::ToolResult { tool_result }) => {
                    idle.tool_result();
                    let text = tool_result
                        .content
                        .iter()
                        .filter_map(|c| c.as_text().map(str::to_owned))
                        .collect::<Vec<_>>()
                        .join(" ");
                    rec.push(
                        KIND_TOOL,
                        &format!(
                            "↳ {}",
                            if tool_result.is_error {
                                format!("这一步失败：{}", one_line(&text, 200))
                            } else {
                                one_line(&text, 200)
                            }
                        ),
                    );
                }
                Ok(MultiTurnStreamItem::CompletionCall(_)) => {
                    walk.turns += 1;
                }
                Ok(_) => {}
            }
        }
        if !again {
            rec.flush();
            return Drain::Ended;
        }
    }
}

/// 这一步在过程栏里显示成什么：挑参数里最能说明事的那一个。
fn step_hint(args: &Value) -> String {
    let picked = ["path", "pattern", "glob", "task"]
        .iter()
        .map(|k| json::text(args, k))
        .find(|s| !s.trim().is_empty())
        .unwrap_or_default();
    one_line(&picked, 120)
}

/// 往 `logs/<执行 id>-sub.jsonl` 追加步骤：正文按种类攒着，换种类或攒够一段就落一行。
struct Recorder {
    id: String,
    task: String,
    run_id: String,
    status: Arc<crate::status::Status>,
    kind: Option<&'static str>,
    buf: String,
}

impl Recorder {
    fn new(id: &str, task: &str, run_id: &str, status: Arc<crate::status::Status>) -> Self {
        Self {
            id: id.to_owned(),
            task: task.to_owned(),
            run_id: run_id.to_owned(),
            status,
            kind: None,
            buf: String::new(),
        }
    }

    /// 推一步给右栏：落盘按 [`FLUSH_AT`] 攒批，界面不能跟着攒 —— 每收到一个模型片段
    /// 就推一条，跟主回复的逐字增量同一体感（2026-11-16 用户：「子代理输出一行一行的，很怪」）。
    fn notify(&self, kind: &'static str, text: &str) {
        self.status
            .notify_sub_step(&self.run_id, &self.id, &self.task, kind, text);
    }

    /// 逐字增量。
    fn say(&mut self, kind: &'static str, text: &str) {
        if self.kind != Some(kind) {
            self.flush();
            self.kind = Some(kind);
        }
        self.buf.push_str(text);
        self.notify(kind, text);
        if self.buf.chars().count() >= FLUSH_AT {
            self.flush();
        }
    }

    /// 单独一行（工具调用、错误）。
    fn push(&mut self, kind: &'static str, text: &str) {
        self.flush();
        self.write(kind, text);
        self.notify(kind, text);
    }

    /// 把攒着的正文落一行。
    fn flush(&mut self) {
        let Some(kind) = self.kind.take() else {
            self.buf.clear();
            return;
        };
        let text = std::mem::take(&mut self.buf);
        if !text.trim().is_empty() {
            self.write(kind, &text);
        }
    }

    /// 落一行。**存不下不影响跑**：那一栏少一步，比整次搜索失败好，但要记一句。
    fn write(&self, kind: &'static str, text: &str) {
        let mut text = text.trim_end().to_owned();
        if text.chars().count() > STEP_MAX {
            let cut = text
                .char_indices()
                .nth(STEP_MAX)
                .map(|(i, _)| i)
                .unwrap_or(text.len());
            text.truncate(cut);
            text.push_str("…（这一行太长，只存了前面这些）");
        }
        if let Err(e) = history::append_sub_step(
            &self.run_id,
            &SubStep {
                id: self.id.clone(),
                task: self.task.clone(),
                kind: kind.to_owned(),
                text,
            },
        ) {
            tracing::warn!(run = %self.run_id, error = %format!("{e:#}"), "子代理的过程有一步没存下来");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    /// 过程文件按 `id` 归堆、按派活顺序回；认不了的半行跳过（追加写没有 rename 兜底）。
    #[test]
    fn steps_group_by_sub_id_in_order() {
        let run = format!("sub-group-test-{}", std::process::id());
        let s = |id: &str, kind: &str, text: &str| SubStep {
            id: id.to_owned(),
            task: "找鉴权绕过点".to_owned(),
            kind: kind.to_owned(),
            text: text.to_owned(),
        };
        history::append_sub_step(&run, &s("sub-1", KIND_TOOL, "grep auth")).unwrap();
        history::append_sub_step(&run, &s("sub-2", KIND_TEXT, "第二个子代理")).unwrap();
        history::append_sub_step(&run, &s("sub-1", KIND_TEXT, "结论")).unwrap();
        // 半条 JSON（正好撞上写了一半被读到）
        std::fs::OpenOptions::new()
            .append(true)
            .open(crate::history::sub_log_for(&run))
            .unwrap()
            .write_all(b"{\"id\":\"sub-1\",\"kind\":\"te")
            .unwrap();

        let subs = history::subs_of(&run).unwrap();
        assert_eq!(subs.len(), 2, "两个子代理，按派活顺序");
        assert_eq!(subs[0].id, "sub-1");
        assert_eq!(subs[0].steps.len(), 2, "半行被跳过，剩下的两步都在");
        assert_eq!(subs[0].task, "找鉴权绕过点");
        assert_eq!(subs[1].id, "sub-2");

        std::fs::remove_file(crate::history::sub_log_for(&run)).unwrap();
        assert!(
            history::subs_of(&run).unwrap().is_empty(),
            "没有文件就是没有"
        );
    }

    /// 落盘攒批，但界面必须逐字收到：每个模型片段一条广播，不等 400 字那道闸。
    #[test]
    fn recorder_notifies_every_delta_not_every_disk_batch() {
        let run = format!("sub-delta-test-{}", std::process::id());
        let status = Arc::new(crate::status::Status::new(&[]));
        let mut rx = status.subscribe_sub_steps();
        let mut rec = Recorder::new("sub-9", "查一下", &run, status);
        rec.notify(KIND_TASK, "查一下");
        rec.say(KIND_TEXT, "你");
        rec.say(KIND_TEXT, "好");
        let got: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert_eq!(got.len(), 3, "派活标题 + 两个增量片段");
        assert_eq!(got[0].kind, KIND_TASK);
        assert_eq!(format!("{}{}", got[1].text, got[2].text), "你好");
    }

    /// 一行太长要砍，别把磁盘写爆。
    #[test]
    fn long_step_is_capped() {
        let run = format!("sub-cap-test-{}", std::process::id());
        let rec = Recorder::new("sub-1", "任务", &run, Arc::new(crate::status::Status::new(&[])));
        rec.write(KIND_TEXT, &"啊".repeat(STEP_MAX + 500));
        let subs = history::subs_of(&run).unwrap();
        let text = &subs[0].steps[0].text;
        assert!(text.contains("只存了前面这些"), "{text}");
        assert!(text.chars().count() <= STEP_MAX + 40);
        std::fs::remove_file(crate::history::sub_log_for(&run)).unwrap();
    }
}
