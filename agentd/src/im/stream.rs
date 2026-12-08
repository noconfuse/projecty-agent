//! 群机器人的**流式输出管道** —— agent 边跑，群里的卡边变长。
//!
//! 一句话：`begin` 在群里放一张「正在思考…」的占位卡，`pump` 每隔一会儿把 agent
//! 到目前为止说过的正文**全量**推上去，跑完 `finish` 定稿。
//!
//! 两个设计选择，都是为了「别丢字」：
//!
//! 1. **轮询 `Status::live_text`，不订 `subscribe_live`。**
//!    那条广播通道（`LIVE_CH` 格）是给界面 SSE 用的，订阅者推卡有节流 ⇒ 高频增量下
//!    可能 `Lagged` **丢字**，而流式卡要的是全文。轮询当前快照 + 全量推送 ⇒
//!    丢一帧也不要紧（下一帧自带全文），还顺带把推送频率限死了。
//! 2. **`StreamCtx` 由泵任务独占，不放 `ImState` 注册表。**
//!    计划文档（A6）写的是 `pending_streams` 表，那是按「runner 每收到一个 token 就
//!    调一次 `stream_push(run_id, delta)`」设计的 —— 需要 run_id → ctx 反查。
//!    改成轮询后没有那个调用点了，注册表反而会引入「`finish` 取走 ctx、泵又把它
//!    写回去」的竞态。独占 ⇒ 无锁、无竞态。
//!
//! ⚠️ 只有**群机器人**这一路用（`im::run::go` 里 `im.is_some()` 时）；工作台 /
//!    定时任务不碰它。

use std::time::{Duration, Instant};

use tokio::sync::watch;

use super::PlatformHandle;
use super::handle::STREAM_PLACEHOLDER;
use crate::status::Status;

/// 多久捞一次 agent 的正文。飞书流式更新限频 50 次/秒、企微那边更矜持，
/// 250ms 一帧（4 帧/秒）在观感和调用量上都合适。
const PUMP_EVERY: Duration = Duration::from_millis(250);

/// 单次推送的文本上限 —— 两家都有限制（飞书 content 10 万字符 / 卡片 30KB），
/// 超长了保**尾部**（结论一般在最后，砍前面的过程）。
const PUSH_MAX_CHARS: usize = 12_000;

/// 企微**纯文本 / markdown 消息**的保守上限（字符数）。
///
/// 官方那档限制从 2048 字节起，中文一个字 3 字节 ⇒ 按字符收在 1200 更稳。
/// ⚠️ 只给「跑完兜底回话」（`im::handle::send_reply` 的企微分支）用：那条路发不出去
///    群里就**什么都没有**，宁可截断也得让话落地。流式帧仍走 `PUSH_MAX_CHARS`
///    （企微侧自己合并展示，真环境里长回答没出过事，别跟着改小）。
pub(crate) const WECOM_TEXT_MAX_CHARS: usize = 1200;

/// 砍过头时加在前面的那声说明。字数算在 `PUSH_MAX_CHARS` 里（见 `tail_keep`）。
const TRIM_NOTE: &str = "…（前面还有，略）\n";

/// 跑够这么久才开始标心跳。一分钟内答完的一轮不该出现「已 1 分钟」。
///
/// 2026-10-27 用户：「长任务的心跳在各大平台的群里似乎都没有，有时用户可能并不知道
/// 其实任务还在进行」—— 内置 agent 一轮跑五六分钟很常见，卡片一直停在上一次推的
/// 那句话上（或者干脆停在「正在思考…」），群里看着像死了。
const HEARTBEAT_AFTER: Duration = Duration::from_secs(60);

/// 流被平台强制收尾之后（企微单条流约 5 分钟上限），卡片再也改不动 ⇒ 改用普通消息
/// 每隔这么久报一次平安。3 分钟一条，长任务一小时也就 20 条，不吵。
const PING_EVERY: Duration = Duration::from_secs(180);

/// 一条流式输出的全部状态。**由泵任务独占**（见模块头第 2 条）。
pub struct StreamCtx {
    /// 落点（飞书 card_id + element_id / 企微 stream id + 回调 req_id）。
    pub target: PlatformStream,
    /// 要发到哪个群（超时补发尾巴用）。
    pub chat_id: String,
    /// 平台句柄。
    pub handle: PlatformHandle,
    /// 已经推上去的整帧（正文 + 可能有的心跳尾巴）—— 拿来判「有没有新东西」，避免空转。
    pub pushed: String,
    /// 已经推上去的**正文**（不含心跳尾巴）—— `finish` 算补发尾巴要用它。
    pub pushed_body: String,
    /// 飞书要求 `sequence` 严格递增（企微 / 钉钉不看）。
    pub sequence: u32,
    /// 起流的时间（企微 5 分钟硬上限要用）。
    pub started: Instant,
    /// 已经被强制收尾过（超时 `finish`）⇒ 之后再也推不动了，只攒尾巴。
    pub closed: bool,
    /// 上一次发「还在跑」普通消息的时间（流收了尾之后才用得上，见 `closed_ping`）。
    last_ping: Option<Instant>,
}

impl StreamCtx {
    /// 流收了尾之后的心跳：卡片改不动了，隔一阵发一条普通消息报平安。
    /// 返回 `Some(文本)` = 这一拍该发。
    fn closed_ping(&mut self, elapsed: Duration) -> Option<String> {
        if elapsed < HEARTBEAT_AFTER {
            return None;
        }
        if let Some(t) = self.last_ping
            && t.elapsed() < PING_EVERY
        {
            return None;
        }
        self.last_ping = Some(Instant::now());
        Some(heartbeat_line(elapsed))
    }
}

/// 一句「还在跑」：`还在跑 · 已 3 分钟`。
/// 只到分钟（不是秒）—— 秒会让文案每一拍都变，等于每秒推一次，白烧平台调用量。
fn heartbeat_line(elapsed: Duration) -> String {
    format!("还在跑 · 已 {} 分钟", (elapsed.as_secs() / 60).max(1))
}

/// 这一帧要挂在正文后面的心跳尾巴；没到时候就是空串。
///
/// ⚠️ 心跳**不能**混进 `ctx.pushed` 里当正文用：`finish` 要拿「已经推上去的正文」
///    去算尾巴（`tail_to_send`），多一段心跳会把字符偏移算错，补发出半截乱码。
///    所以正文归 `pushed_body`，带心跳的整帧归 `pushed`，两个都记。
fn heartbeat_note(elapsed: Duration) -> String {
    if elapsed < HEARTBEAT_AFTER {
        return String::new();
    }
    format!("\n\n{}", heartbeat_line(elapsed))
}

/// 流式落点 —— 就是 `PlatformHandle::stream_start` 的返回值，包一层好命名。
pub type PlatformStream = super::handle::StreamTarget;

/// 在群里放一张占位卡。
///
/// 失败**不拦活**：回 `None`，调用方照常跑 agent，只是这一轮退化成 PR1 的
/// 「跑完发一句」—— 卡片发不出去（缺权限 / 网络抽风）不该让 agent 白跑。
pub async fn begin(
    handle: &PlatformHandle,
    chat_id: &str,
    req_id: Option<&str>,
) -> Option<StreamCtx> {
    let target = match handle.stream_start(chat_id, req_id).await {
        Ok(t) => t,
        Err(e) => {
            tracing::warn!(
                platform = %handle.platform(),
                chat_id = %chat_id,
                error = %format!("{e:#}"),
                "流式占位卡没发出去，这一轮退化成跑完一次性回话"
            );
            return None;
        }
    };
    Some(StreamCtx {
        target,
        chat_id: chat_id.to_owned(),
        handle: handle.clone(),
        pushed: STREAM_PLACEHOLDER.to_owned(),
        pushed_body: STREAM_PLACEHOLDER.to_owned(),
        sequence: 1,
        started: Instant::now(),
        closed: false,
        last_ping: None,
    })
}

/// 起泵任务。返回 `(JoinHandle, done 信号发端)`：
/// 调用方跑完 agent 后 `done.send(true)`，再 `await` 这个 handle —— 那一刻卡片已定稿。
///
/// 泵自己会停：`done` 一变就收尾退出（不依赖 run 状态查询，也就没有「查询和实际
/// 结束不同步」的空窗）。
pub fn spawn(
    status: std::sync::Arc<Status>,
    run_id: String,
    ctx: StreamCtx,
) -> (tokio::task::JoinHandle<()>, watch::Sender<bool>) {
    let (done_tx, done_rx) = watch::channel(false);
    let handle = tokio::spawn(pump(status, run_id, ctx, done_rx));
    (handle, done_tx)
}

/// 泵：轮询 → 有增量就推；`done` 一响就定稿退出。
async fn pump(
    status: std::sync::Arc<Status>,
    run_id: String,
    mut ctx: StreamCtx,
    mut done: watch::Receiver<bool>,
) {
    let mut tick = tokio::time::interval(PUMP_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = tick.tick() => {
                let elapsed = ctx.started.elapsed();
                let note = heartbeat_note(elapsed);
                let text = kept_for(&ctx.target, with_ask(&ctx, &status, &run_id));
                // 正文一个字都还没有（一直在调工具）⇒ 用占位句撑着卡片，
                // 否则心跳没地方挂，卡片永远停在「正在思考…」。
                let text = if text.trim().is_empty() && !note.is_empty() {
                    STREAM_PLACEHOLDER.to_owned()
                } else {
                    text
                };
                // 超时硬上限（企微）：到点必须 finish，不然那条流就废了。
                // ⚠️ 先把这一帧的文本读出来再判超时 —— 顺序反了会把「刚好在超时前
                //    产生、还没推上去」的那段漏掉（第一版就栽在这）。
                if !ctx.closed
                    && let Some(max) = ctx.target.max_age
                    && elapsed > max
                {
                    force_close(&mut ctx, &text, &note).await;
                    continue; // 已经收了尾，再推只会失败；尾巴等 done 时补发
                }
                // 流已经收了尾：卡推不动了，只能靠普通消息报平安（不然长任务群里像死了）。
                if ctx.closed {
                    if let Some(ping) = ctx.closed_ping(elapsed)
                        && let Err(e) = ctx.handle.send_text(&ctx.chat_id, &ping).await
                    {
                        tracing::warn!(run = %run_id, error = %format!("{e:#}"), "心跳消息发失败");
                    }
                    continue;
                }
                if !text.is_empty() && format!("{text}{note}") != ctx.pushed {
                    push(&mut ctx, &text, &note).await;
                }
            }
            changed = done.changed() => {
                if changed.is_err() {
                    // 发端被丢（调用方 panic 了）—— 也收尾，别把卡片晾在「正在思考…」。
                    tracing::warn!(run = %run_id, "流式泵的 done 发端消失了，强行定稿");
                }
                break;
            }
        }
    }
    finish(&status, &run_id, &mut ctx).await;
}

/// 推一帧全量文本（正文 + 心跳尾巴）。失败只警告 —— 下一帧自带全文，丢一帧能补回来。
async fn push(ctx: &mut StreamCtx, body: &str, note: &str) {
    let text = format!("{body}{note}");
    ctx.sequence = ctx.sequence.saturating_add(1);
    if let Err(e) = ctx
        .handle
        .stream_push(&ctx.target, &text, ctx.sequence)
        .await
    {
        // ⚠️ 必须是 warn：这一帧推不上去，群里就看不到正文（卡片停在「正在思考…」）。
        //    2026-10-26 这条是 debug ⇒ 飞书那轮「群里一个字都没有」在日志里一点痕迹都没有。
        tracing::warn!(
            run = %ctx.target.id,
            error = %format!("{e:#}"),
            "流式推一帧失败（下一帧带全文，丢一帧能补回来）"
        );
        return;
    }
    ctx.pushed = text;
    ctx.pushed_body = body.to_owned();
}

/// 定稿 + 遇到「平台说有人在同时改」时退避重试。
///
/// 企微的模板卡更新**带版本号**：上一帧还没落地就又来一帧 ⇒
/// `errcode 6000 more than one callers at the same time, data version conflict`。
/// 泵是 250ms 一帧，收尾那一帧几乎必然撞上 ⇒ 不重试的话群里那张卡永远停在「正在输出」
/// （2026-10-26 实测：`流式定稿失败 … errcode 6000`，内容其实早推完了，只是没收尾）。
async fn close_with_retry(
    handle: &PlatformHandle,
    target: &PlatformStream,
    content: &str,
    sequence: u32,
) -> anyhow::Result<()> {
    let mut wait = 200u64;
    for attempt in 1..=3 {
        match handle.stream_close(target, content, sequence).await {
            Ok(()) => return Ok(()),
            Err(e) => {
                let msg = format!("{e:#}");
                // 只重试「版本冲突 / 平台限流」这一类；真错（没权限 / 流过期）重试也没用。
                // ⚠️ 别只匹配 `"6000"`：那个数字在 run_id / chat_id 里都可能出现，
                //    误判成冲突会白等 600ms 再失败一次。认 `errcode 6000` 这个完整形状。
                let retryable = msg.contains("errcode 6000")
                    || msg.contains("data version conflict")
                    || msg.contains("QpsLimit");
                if !retryable || attempt == 3 {
                    return Err(e);
                }
                tracing::info!(run = %target.id, attempt, "平台说卡在冲突 / 限流，退避重试定稿");
                tokio::time::sleep(Duration::from_millis(wait)).await;
                wait *= 2;
            }
        }
    }
    Ok(())
}

/// 超时强制收尾：把**这一帧最新的**文本推上去，再 `finish`。
async fn force_close(ctx: &mut StreamCtx, body: &str, note: &str) {
    tracing::info!(run = %ctx.target.id, "流式输出超过平台硬上限，强制定稿");
    if !body.is_empty() && body != ctx.pushed_body {
        push(ctx, body, note).await;
    }
    // 定稿用**不带心跳**的那份：卡片最后一行不该停在「还在跑 · 已 5 分钟」。
    if let Err(e) =
        close_with_retry(&ctx.handle, &ctx.target, &ctx.pushed_body, ctx.sequence + 1).await
    {
        tracing::warn!(run = %ctx.target.id, error = %format!("{e:#}"), "流式强制定稿失败");
    }
    // 卡刚定稿过（里面就是最新正文）⇒ 别下一拍就补一条「还在跑」，从这一刻重新计时。
    ctx.last_ping = Some(Instant::now());
    ctx.closed = true;
}

/// 定稿：补最后一帧 + 收尾；被超时收过的，把没推完的尾巴用普通消息补发。
async fn finish(status: &std::sync::Arc<Status>, run_id: &str, ctx: &mut StreamCtx) {
    let text = kept_for(&ctx.target, status.live_text_with_progress(run_id));
    if ctx.closed {
        // 超时已经 finish 过了，流推不动 ⇒ 尾巴走普通消息（不然群成员看不到结论）。
        if let Some(tail) = tail_to_send(&text, &ctx.pushed_body)
            && let Err(e) = ctx.handle.send_text(&ctx.chat_id, tail).await
        {
            tracing::warn!(run = %run_id, error = %format!("{e:#}"), "流式超时后补发尾巴失败");
        }
        return;
    }
    // agent 一个字都没说 ⇒ 卡片停在「正在思考…」不好看，给个明说的定稿。
    let final_text = if text.is_empty() {
        format!("{STREAM_PLACEHOLDER}\n\n（这一轮跑完了，但没有文字输出）")
    } else {
        text
    };
    push(ctx, &final_text, "").await;
    if ctx.pushed != final_text {
        // 最后一帧没推上去（平台拒收 / 网断）⇒ 别让群成员对着半张卡发呆，
        // 普通消息补一发。（这正好是 PR1 那条路，留着当兜底不亏。）
        tracing::warn!(run = %run_id, "流式最后一帧没推上去，退回普通消息发结论");
        if let Err(e) = ctx.handle.send_text(&ctx.chat_id, &final_text).await {
            tracing::warn!(run = %run_id, error = %format!("{e:#}"), "流式兜底消息也发失败了");
        }
    }
    if let Err(e) = close_with_retry(&ctx.handle, &ctx.target, &ctx.pushed, ctx.sequence + 1).await
    {
        tracing::warn!(run = %run_id, error = %format!("{e:#}"), "流式定稿失败");
    }
}

/// 强制定稿之后还要补发的「尾巴」——**只有真内容才补**。
///
/// 两条边界都是踩出来的（2026-10-26 用户：「为何机器人就输出了一个句号」）：
/// - 上一帧之后常常只差一个句号 / 空白 ⇒ 单独发一条「。」过去，比不补更像 bug；
/// - 上一帧是**按字符**截的，`&text[pushed.len()..]` 可能切在半个汉字里 ⇒ panic。
///   所以用 `get`：拿不到（不是字符边界）就干脆不发，卡片里已经推上去的内容够看。
fn tail_to_send<'a>(text: &'a str, pushed: &str) -> Option<&'a str> {
    let tail = text.get(pushed.len()..)?;
    tail.chars().any(char::is_alphanumeric).then_some(tail)
}

/// 钉钉这类**没有按钮卡**的平台：把挂起的 `ask_user` 问题 + 选项拼到正文末尾，
/// 让流式卡自己长出「问题 + 1./2./3.」。飞书 / 企微有真按钮卡 ⇒ 原样返回。
///
/// 为什么不另发一条消息：2026-10-26 用户报「问一句它发来两条」（正文卡 + 选项 markdown），
/// 群里看着像机器人把话说了一遍半。
fn with_ask(ctx: &StreamCtx, status: &Status, run_id: &str) -> String {
    let mut text = status.live_text_with_progress(run_id);
    if !ctx.handle.ask_inline() {
        return text;
    }
    // 判据是「带 options 的选项卡」，不是某个具体 kind —— 全仓口径见 ApprovalBar /
    // ask_card.rs：ask_user / cloud_write（云端写门阀，docs/36）/ acp_elicitation 都能群里点。
    let Some(q) = status
        .approvals_for(run_id)
        .into_iter()
        .find(|a| !a.options.is_empty())
    else {
        return text;
    };
    if !text.trim().is_empty() {
        text.push_str("\n\n");
    }
    text.push_str(&ask_note(&q));
    text
}

/// 「标题 + 编号选项（每个选项带一行说明）+ 怎么答」那一段（钉钉卡正文用）。
///
/// 形状跟按钮卡对齐：**标题**（`summary`）→ 选项（`label` + 缩进的 `desc`）。
/// 2026-10-26 用户：「选项需要描述，title 层级不需要 desc」。
fn ask_note(q: &crate::assistant::approval::ApprovalInfo) -> String {
    let mut out = String::with_capacity(q.summary.len() + 64);
    out.push_str(q.summary.trim());
    out.push_str("\n\n");
    for (i, o) in q.options.iter().enumerate() {
        out.push_str(&format!("{}. {}\n", i + 1, o.label.trim()));
        if !o.desc.trim().is_empty() {
            out.push_str(&format!("   {}\n", o.desc.trim()));
        }
    }
    out.push_str("\n请直接 @我 回复选项（文字或序号都行）。");
    out
}

/// 按落点自己的额度截断（钉钉 AI 卡累计只有 10K，单独收在 9000）。
fn kept_for(target: &PlatformStream, text: String) -> String {
    match target.max_chars {
        Some(max) => tail_keep_n(text, max),
        None => tail_keep(text),
    }
}

/// 超长文本保尾部：结论一般在最后，砍前面的过程，并留一声「砍过」的说明。
///
/// ⚠️ 提示语的字数**算在上限里** —— 上限本来就是为平台的 content 长度限制设的，
///    加了提示就超出去等于白限（第一版就栽在这，被测试逮住）。
///
/// ⚠️ `pub(crate)`：流式卡和「跑完兜底回话」（`im::run::reply_body`）都受同一个上限约束 ——
///    两边各写一份迟早不一致，而且 `TRIM_NOTE` 也会两份措辞。
pub(crate) fn tail_keep(text: String) -> String {
    tail_keep_n(text, PUSH_MAX_CHARS)
}

/// 同 [`tail_keep`]，但上限自己给 —— 企微纯文本比飞书卡片的额度小得多，见
/// [`WECOM_TEXT_MAX_CHARS`]。
pub(crate) fn tail_keep_n(text: String, max: usize) -> String {
    let total = text.chars().count();
    if total <= max {
        return text;
    }
    let keep = max.saturating_sub(TRIM_NOTE.chars().count());
    let tail: String = text.chars().skip(total - keep).collect();
    format!("{TRIM_NOTE}{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 长任务的心跳：一分钟以内不打扰，之后每一分钟变一次；正文空着也得推。
    #[test]
    fn heartbeat_starts_after_a_minute_and_is_minute_grained() {
        assert_eq!(
            heartbeat_note(Duration::from_secs(59)),
            "",
            "一分钟以内不打扰"
        );
        assert_eq!(
            heartbeat_note(Duration::from_secs(61)),
            "\n\n还在跑 · 已 1 分钟",
            "心跳挂在正文后面（单独一段）"
        );
        // 只到分钟：同一分钟内文案不变（否则 250ms 一拍就成了每秒推一次）。
        assert_eq!(
            heartbeat_line(Duration::from_secs(125)),
            heartbeat_line(Duration::from_secs(179)),
        );
        // 正文空着时靠占位句撑着（见 `pump` 里那段），心跳本身不负责占位。
        assert!(heartbeat_note(Duration::from_secs(200)).contains("已 3 分钟"));
    }

    /// 超长输出保尾部：结论一般在最后，砍前面的过程，并且要**说一声**砍过。
    #[test]
    fn overlong_text_keeps_the_tail_and_says_it_was_trimmed() {
        let short = "短话".to_owned();
        assert_eq!(tail_keep(short.clone()), short, "没超长就原样");

        let long = "字".repeat(PUSH_MAX_CHARS + 500);
        let kept = tail_keep(long);
        assert!(
            kept.starts_with('…'),
            "砍过必须留个记号，不然群成员以为话从半句开始：{kept:?}"
        );
        assert!(
            kept.ends_with('字'),
            "保的是尾部（结论在最后）：{:?}",
            kept.chars().rev().take(3).collect::<String>()
        );
        // 截断后仍在上限之内（加了提示语也不能超）。
        assert!(kept.chars().count() <= PUSH_MAX_CHARS + 8);
    }

    /// 钉钉卡里的「问题 + 编号选项」：序号要 1-based、选项要换行、结尾要告诉人怎么答。
    #[test]
    fn ask_note_numbers_options() {
        let q = crate::assistant::approval::ApprovalInfo {
            id: "q1".to_owned(),
            kind: "ask_user".to_owned(),
            key: "选哪个".to_owned(),
            summary: "选哪个".to_owned(),
            options: vec![
                crate::assistant::approval::AskOption::new("甲", "快但糙"),
                crate::assistant::approval::AskOption::new("乙", ""),
            ],
            doc: None,
            plan: None,
            preview: None,
            at: "2026-10-26T00:00:00Z".to_owned(),
        };
        let n = ask_note(&q);
        assert!(
            n.starts_with("选哪个\n\n1. 甲\n   快但糙\n2. 乙\n"),
            "{n:?}"
        );
        assert!(
            n.ends_with("请直接 @我 回复选项（文字或序号都行）。"),
            "{n:?}"
        );
    }

    /// 强制定稿之后补发的尾巴：只补真内容，别单独发一条「。」。
    #[test]
    fn tail_to_send_skips_punctuation_only_and_respects_char_boundary() {
        assert_eq!(tail_to_send("干完了", "干完了"), None, "一样长就不补");
        assert_eq!(tail_to_send("干完了。", "干完了"), None, "只剩句号不补");
        assert_eq!(tail_to_send("干完了。\n", "干完了。"), None, "只剩空白不补");
        assert_eq!(
            tail_to_send("干完了。结论是 A", "干完了。"),
            Some("结论是 A"),
            "有正文就补"
        );
        // `pushed` 比 text 长 / 不在字符边界（按字节硬切会 panic）⇒ 不发。
        assert_eq!(tail_to_send("中文", "中文了"), None, "pushed 更长，不补");
        assert_eq!(tail_to_send("中文", "中x"), None, "切在半个汉字里，不补");
    }

    /// 轮询间隔：飞书流式更新限频 50 次/秒，250ms（4 帧/秒）在观感和调用量上都合适。
    #[test]
    fn pump_interval_is_well_under_the_platform_rate_limit() {
        assert!(PUMP_EVERY >= Duration::from_millis(200), "别把平台限频打爆");
        assert!(
            PUMP_EVERY <= Duration::from_millis(500),
            "太久就没有「边跑边长」的观感"
        );
    }
}
