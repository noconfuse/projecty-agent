//! 上下文压缩 —— 一句话：**有效输入预算用掉 85% 才压；压 = 一次模型调用把主线折成一段摘要；
//! 摘要 + 最近几轮原文 = 下一轮的上文。**
//!
//! 为什么要有这个模块：每条消息都是一次**全新执行**（新 `run_id`、新 agent loop），
//! 上文靠重新组装撑着。会话越聊越长，早先那些轮次不可能全带原文 ——
//! 但「按轮砍一半长度」「超过多少个字符就掐头」那种做法会**逐字吃掉事实**
//! （路径、id、数值、用户说过的硬约束），2026-11-03 用户否掉，这里整套删干净。
//!
//! ⚠️ 三条规矩，别再加第四层裁剪：
//! · **一个阈值**：有效输入预算（模型窗口减去回复预留，见 [`super::context_window_of`]）的 85%（[`THRESHOLD_PCT`]）。
//! · **一次调用**：压 = 让模型重写一份主线摘要，不是在原文上做减法。
//! · **一份原文尾巴**：摘要之后最近几轮**一字不动**带着，尾巴最多占窗口 30%
//!   （[`TAIL_PCT`]）—— 轮数从这里算出来，不是写死一个「带 16 轮」。
//!
//! **两个触发点**（同一条线、同一份摘要，只是「什么时候回头看一眼」不同）：
//! · **跨轮** [`prepare`]：下一条消息开跑**之前**（上文 = 会话历史，摘要存进会话）。
//! · **轮内** [`fold_run`]：一次执行走满一段时（[`next_segment`]），在 rig 交还历史的
//!   那个检查点上压（上文 = 这一轮已经走过的步骤，摘要只活在这次执行里）。
//!
//! 再加**一道救援**（2026-11-14 用户拍板）：服务商明确回「上下文超长」时，段界那道判据
//! 已经来不及了（请求在发出前就被打回）⇒ 调 [`fold_run`] 折一次摘要再原样重发
//! （`assistant::run` 里那段，只救一次）。它不按 85% 判，只认服务商那句原话。
//!
//! ⚠️ **压不动就明说**：摘要那次调用失败 ⇒ 这一轮直接失败并报原因，
//! 绝不退回「把原文砍短再发一次」（2026-11-03 用户：不要掩盖式兜底）。

use anyhow::{Context as _, Result};
use rig::completion::message::AssistantContent;
use rig::completion::{GenerationOptions, OnUnsupported, Reasoning};
use rig::message::{Message, UserContent};
use serde::{Deserialize, Serialize};

use super::Settings;
use super::TokenCounts;
use super::retry;
use crate::status::RunRecord;

/// 压缩点：有效输入预算的 85%（**写死**，不是配置项 —— 一个产品里同件事只有一个数）。
pub const THRESHOLD_PCT: usize = 85;

/// 原文尾巴上限：有效输入预算的 30%。剩下的（系统提示 + 工具定义 + 这轮的指令和回复）留给模型自己用。
pub const TAIL_PCT: usize = 30;

/// 撞上这条线就该压（token）。
pub fn threshold(window: usize) -> usize {
    window * THRESHOLD_PCT / 100
}

/// 尾巴给多少 token。
pub fn tail_budget(window: usize) -> usize {
    window * TAIL_PCT / 100
}

/// 一份折好的主线摘要，**存在会话上**（重启后还在，下一轮接着用）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Compaction {
    /// 摘要正文（六段 + 最近一条请求原样复述，见 [`summarize`]）。
    pub summary: String,
    /// 已经折进摘要的**最后一轮**的 run id —— 尾巴从它之后开始接原文。
    ///
    /// ⚠️ 认这个而不是认时间：历史文件按 `THREAD_SCAN` 只读最近几十轮，摘要点那一轮
    ///    可能被挤出读取窗口 ⇒ 找不到就当它不存在（全部按原文重排，见 [`plan`]）。
    pub through_run: String,
    /// 压的时刻（ISO8601，只进日志和界面提示，不参与判定）。
    pub at: String,
}

/// 上文里的**一轮原文**（`我：… / AI：…`，换过工作目录才标注一次）。
#[derive(Debug, Clone, PartialEq)]
pub struct Turn {
    pub id: String,
    pub text: String,
}

/// 这条会话的上文怎么拼 —— 一次算清楚，[`super::build_thread_for`] 和 `runner` 用的是同一份判据。
#[derive(Debug, Clone)]
pub struct Plan {
    /// 这个连接（这条会话）的内置轮次，**旧到新**。
    turns: Vec<Turn>,
    /// 旧摘要覆盖到哪儿之后的第一轮（摘要没覆盖到的从这里开始算）。
    start: usize,
    /// 原文尾巴的第一轮下标（`[start, tail_start)` = 这次要新折进摘要的）。
    tail_start: usize,
    /// 会话上**已存的摘要**（`None` = 还没压过）。
    ///
    /// ⚠️ 它决定 [`Plan::dropped`] 说什么：没摘要 ⇒ 这次上文是**全原文**，一轮都没少 ——
    /// 就算判据已经说「该压了」也不能报成「压过了」。[`Plan::pending_fold`] 只是**待办**。
    prior: Option<Compaction>,
}

impl Plan {
    /// 这次要**新**折进摘要的轮次（旧摘要盖住的那些不在这里，它们已经不在原文里了）。
    ///
    /// ⚠️ 只是「该折的这些」—— 真折没折看 [`Plan::dropped`]：没人调 [`summarize`] 之前，
    /// 它们照样按原文带着（[`Plan::render`]）。
    pub fn pending_fold(&self) -> &[Turn] {
        &self.turns[self.start..self.tail_start]
    }

    /// 这次上文**实际**带着原文的轮次：摘要点之后的一切。
    ///
    /// ⚠️ 比 [`Plan::tail`] 宽是有意的：还没压过的轮次**绝不因为「预算装不下」就凭空消失**
    ///    —— 那正是 2026-11-03 拆掉的旧毛病。少了原文只有这一种合法途径：它进了摘要。
    pub fn verbatim(&self) -> &[Turn] {
        &self.turns[self.start..]
    }

    /// 有几轮没带原文（都在摘要里）。**只在会话上已经有摘要时**才非零。
    pub fn dropped(&self) -> usize {
        if self.prior.is_some() { self.start } else { 0 }
    }

    /// 有没有可压的东西：`pending_fold` 空 ⇒ 已经只剩尾巴了，再压也压不出空间。
    pub fn can_fold(&self) -> bool {
        !self.pending_fold().is_empty()
    }

    /// 摘要覆盖到的最后一轮（写进 [`Compaction::through_run`]）；没有可折的 ⇒ `None`。
    pub fn fold_through(&self) -> Option<&str> {
        self.pending_fold().last().map(|t| t.id.as_str())
    }

    /// 拼上文本：摘要（如果压过）+ 摘要点之后的原文。
    ///
    /// 空串 = 这条会话还没有上文（第一轮）⇒ 调用方照原样发起，别加废话。
    pub fn render(&self) -> String {
        if self.turns.is_empty() {
            return String::new();
        }
        let mut out = String::from(
            "前面是这条会话里已经发生过的对话（旧的在前）。更早的轮次压成了摘要，摘要之后按原文带着：",
        );
        if let Some(c) = &self.prior {
            out.push_str("\n\n## 更早几轮的摘要\n");
            out.push_str(c.summary.trim());
        }
        for t in self.verbatim() {
            out.push_str("\n\n");
            out.push_str(&t.text);
        }
        out
    }
}

/// 跟判据唯一入口：一轮原文由会话链渲染（[`turns_from_chain`]），这里只定摘要点、
/// 按尾巴预算切。`Turn.id` 必须是 `run_id`（`Compaction.through_run` 认这个键）。
pub fn plan_with(turns: Vec<Turn>, prior: Option<&Compaction>, window: usize) -> Plan {
    // 摘要覆盖到的那一轮之后的第一轮。找不到（被 `THREAD_SCAN` 挤出读取窗口 / 记录被清）
    // ⇒ 从 0 开始：宁可在原文里多带几轮，也不把没有摘要覆盖的轮次当成已经压过。
    let start = match prior.and_then(|c| turns.iter().position(|t| t.id == c.through_run)) {
        Some(i) => i + 1,
        None => 0,
    };
    // 尾巴：从最新往旧攒，估算超过 `tail_budget` 就停。**最新那一轮永远原文带着**
    // （它自己就超预算也一样 —— 砍掉离现在最近的对话等于把话题丢了）。
    let budget = tail_budget(window);
    let mut total = 0usize;
    let mut tail_start = turns.len();
    while tail_start > start {
        let i = tail_start - 1;
        let size = super::estimate_tokens(&turns[i].text);
        if tail_start < turns.len() && total + size > budget {
            break;
        }
        total += size;
        tail_start = i;
    }
    Plan {
        turns,
        start,
        tail_start,
        prior: prior.cloned(),
    }
}

/// 从**会话链**渲染上下文的轮正文 —— 上下文唯一的生产来源（2026-11-14 迁移完成，
/// 轮记录拼上文的旧路已删：`RunRecord` 只干作业的活，不再喂模型）。
///
/// 一轮按序带出真发生过的事：用户原话（含换目录标注）→ 执行中插的话 → 每次工具
/// 调用和它的结果 → 最终回复。`Turn.id` 用 `run_id`，跟 `Compaction.through_run`
/// 是同一个键；`RunEnd` 是边界不进正文，`ExternalRef` 那轮链不归我们管、整轮跳过。
///
/// ⚠️ `complete=false` 的工具结果只是回显短预览（迁移前落盘的老链 / 超长未存 /
///    被停止的占位），当完整原文用之前必须看这个标志。
pub fn turns_from_chain(events: &[crate::sessions::SessionEvent]) -> Vec<Turn> {
    use crate::sessions::SessionKind as K;
    let mut groups: Vec<(String, Vec<&crate::sessions::SessionEvent>)> = Vec::new();
    let mut index = std::collections::HashMap::<String, usize>::new();
    for e in events {
        if e.kind == K::ExternalRef {
            continue;
        }
        if let Some(&i) = index.get(&e.run_id) {
            groups[i].1.push(e);
        } else {
            index.insert(e.run_id.clone(), groups.len());
            groups.push((e.run_id.clone(), vec![e]));
        }
    }
    let mut out = Vec::with_capacity(groups.len());
    let mut prev_wd = String::new();
    for (run_id, g) in groups {
        let mut lines = chain_run_lines(&g);
        if lines.is_empty() {
            continue;
        }
        // 工作目录**只在变化时**标注一次（第一次出现也算变化）。信息来自链上
        // `user` 事件的 `workdir` —— 「一个目录都没出现过」落在 `rwd == prev_wd`，
        // 不标注；没变化标它是废话。
        let rwd = g
            .iter()
            .find(|e| e.kind == K::User)
            .and_then(|e| e.workdir.clone())
            .unwrap_or_default();
        if rwd != prev_wd {
            let note = if rwd.is_empty() {
                "（这轮起没有工作目录）".to_owned()
            } else {
                format!("（这轮起在 {rwd} 干活）")
            };
            lines.insert(1.min(lines.len()), note);
        }
        prev_wd = rwd;
        out.push(Turn {
            id: run_id,
            text: lines.join("\n"),
        });
    }
    out
}

/// 一轮的链事件 → 正文行。
fn chain_run_lines(g: &[&crate::sessions::SessionEvent]) -> Vec<String> {
    use crate::sessions::SessionKind as K;
    let mut lines: Vec<String> = Vec::new();
    for e in g {
        let text = e.text.as_deref().unwrap_or("").trim();
        match e.kind {
            K::User => lines.push(format!("我：{text}")),
            K::Steer => lines.push(format!("（执行中补充）{text}")),
            K::Assistant => lines.push(format!("AI：{text}")),
            K::ToolCall => {
                let tool = e.tool.as_deref().unwrap_or("?");
                let args = e
                    .args
                    .as_ref()
                    .map(ToString::to_string)
                    .unwrap_or_default();
                lines.push(format!("· 调用 {tool} {args}"));
            }
            K::ToolResult => {
                if e.aborted {
                    lines.push("· 结果：（这一步被停止，没等到结果）".to_owned());
                } else {
                    lines.push(format!("· 结果：{text}"));
                }
            }
            K::RunEnd | K::ExternalRef => {}
        }
    }
    lines
}

/// 让模型重写一份主线摘要。
///
/// ⚠️ **一次调用**（和起标题同一路子：只要模型，不要工具、不要 agent loop，
/// 见 `super::summarize_title`）。失败 ⇒ `Err`，**调用方决定怎么报**：这一轮不跑，
/// 绝不砍短原文重试。
///
/// - `prior`：上一份摘要。有 ⇒ 在它基础上把新增几轮并进去（旧事实一条不许丢）——
///   这就是「增量压缩」：摘要越压越紧，而不是每轮从头重写。
/// - `fold`：这次要折进去的轮次原文。
/// - `last_ask`：用户最近那条请求，要求**原样复述**（摘要会重写一切，唯独这句不能变形）。
pub async fn summarize(
    settings: &Settings,
    prior: Option<&str>,
    fold: &[Turn],
    last_ask: &str,
) -> Result<(String, TokenCounts)> {
    if fold.is_empty() {
        anyhow::bail!("没有要压进摘要的轮次");
    }
    let model = super::build_model(settings).context("压缩上文：没配出模型")?;
    let body = fold
        .iter()
        .map(|t| t.text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    let mut ask = String::from("把下面这段对话压成一份**接力摘要**，给接着干活的另一个自己看。\n");
    if let Some(p) = prior {
        ask.push_str(&format!(
            "\n已经有一份旧摘要（下面第一段）。把新增的那几轮**并进它**：旧摘要里的事实一条都不许丢，\
             冲突的以新增为准。\n\n## 旧摘要\n{}\n",
            p.trim()
        ));
    }
    ask.push_str(&format!(
        "\n## 要压进摘要的对话\n{body}\n\n\
         只写这六项，标题照抄，每项一到三行：\n\
         当前目标：\n\
         正在做哪一步：\n\
         已确认的事实：（路径 / id / 数值 / 结论，一条条列，别写成概括）\n\
         还没做完的：\n\
         被挡住的：（卡在哪、在等什么 —— 等授权 / 等命令 / 等回复；没有就写「无」）\n\
         用户的硬约束：（用户明确说过「必须 / 不要」的那些，原样保留）\n\n\
         最后一行单独把用户最近那条请求**原样抄一遍**，一个字都不许改：\n\
         最近请求：{last_ask}\n\n\
         只输出摘要本身，不要解释、不要额外标题。"
    ));
    // ⚠️ 摘要**不要思考**：这活是复述整理，不是解题，开着思考推理模型会把 max_tokens
    //    全花在想上、正文一个字不吐 ⇒ 撞 `bail!("模型没给出摘要")` ⇒ 整轮开不了工
    //    （2026-11-23 用户实测）。跟 `summarize_title` 同一个关法，模型关不掉就跳过。
    let no_think = GenerationOptions::default()
        .reasoning(Reasoning::Off)
        .on_unsupported(OnUnsupported::Ignore);
    let req = rig::completion::CompletionRequest::new(ask)
        .preamble("你在替一个干到一半的助手整理上下文，只输出摘要。")
        .temperature(0.0)
        .max_tokens(1024u64)
        .options(no_think);
    // 摘要也是一次模型调用，同样会被限流 / 超时打断：同一份请求按退避重发
    // （判据见 `retry` 模块头）。⚠️ 这里没有界面可以说话，重试只落日志 ——
    // 调用方那边看到的是「压缩多花了几秒」，比整轮失败好。
    let mut retries = 0u32;
    let resp = loop {
        match model.call(req.clone()).await {
            Ok(v) => break v,
            Err(e) => match retry::plan_provider(&e, retries + 1) {
                Some((wait, _)) => {
                    retries += 1;
                    tracing::warn!(
                        retry = retries,
                        wait_secs = wait.as_secs(),
                        error = %e,
                        "压缩上文那一次调用失败 —— 按退避重试同一份请求"
                    );
                    tokio::time::sleep(wait).await;
                }
                // ⚠️ 这里**只**报提供方那句人话，不再自加「压缩上文没成：」—— 哪一次压缩没成是
                //    调用方的话（跨轮 / 轮内各说各的），两处都盖一层就成了「压缩上文没成：压缩上文没成：…」。
                None => {
                    return Err(anyhow::anyhow!(
                        super::errors::friendly(&e.to_string()).message
                    ));
                }
            },
        }
    };
    let usage = TokenCounts::of(&resp.usage);
    let text: String = resp
        .choice
        .iter()
        .filter_map(|c| match c {
            rig::completion::AssistantContent::Text(t) => Some(t.text.as_str()),
            _ => None,
        })
        .collect();
    if text.trim().is_empty() {
        anyhow::bail!("模型没给出摘要");
    }
    Ok((text, usage))
}

/// 这一轮**现压**出来的那一份（落进执行记录：界面上那行「上下文已压缩」点开看的就是它）。
#[derive(Debug, Clone)]
pub struct Folded {
    /// 这次折进去几条（跨轮 = 会话轮次，轮内 = 走过的步骤）。
    pub turns: usize,
    /// 压好的摘要正文。
    pub summary: String,
    /// 这次摘要调用真实花掉的 token —— 并进这一轮，别让「真实消耗」漏掉压缩这笔。
    pub usage: TokenCounts,
}

/// 准备好的上文（`runner` 起跑前拿到的东西）。
pub struct Prepared {
    /// 发给模型的那段上文（摘要 + 原文尾巴；第一轮会话 = 空串）。
    pub context: String,
    /// 这一轮压了没有。
    pub folded: Option<Folded>,
}

/// 起跑前把这条会话的上文准备好 —— **该压就压一次**（2026-11-03 用户拍板的那版）。
///
/// 三步都收在这一处，界面上「压了没有」和真发出去的那份上口才对得上：
/// 1. 读会话上已存的摘要（`threads`，重启后还在）；
/// 2. 组装（[`super::build_thread_for`] —— 上文一律从会话链来）；
/// 3. 撞上 85% 这条线 ⇒ 现折一次摘要（**一次模型调用**），存回会话，再重新组装一遍。
///
/// ⚠️ **压不动就报错，绝不砍原文**：摘要那次调用失败 ⇒ `Err`（带真实原因）。
///    老那套「装不下就逐轮掐头」不许偷偷回来 —— 一条失败记录比一轮跑歪了好收拾。
/// ⚠️ 一次跑只压一道：压完还超线就让它去撞模型那头的报错，别在这里循环（越循环越糊）。
pub async fn prepare(
    recs: &[RunRecord],
    conn: &str,
    thread_id: &str,
    last_ask: &str,
    settings: &Settings,
) -> Result<Prepared> {
    let mut prior = crate::threads::find(conn, thread_id).and_then(|t| t.compaction);
    // ⚠️ 链**只读一次**：组装 / 判据 / 算可折范围 / 压完再组装，四步吃的是同一份链。
    //    以前每步各读一遍盘（`sessions::load` 全量 + 全量渲染，一次 `prepare` 读三遍），
    //    而这几步之间没有任何人写它 —— 纯粹白读（2026-11-14 收口）。
    let window = super::context_window_of(settings)?;
    let events = super::load_chain(conn, thread_id);
    let (context, usage) = super::build_thread_with(&events, recs, prior.as_ref(), window);
    if !usage.needs_compaction() {
        return Ok(Prepared {
            context,
            folded: None,
        });
    }
    // 折哪些 = 尾巴预算之外、摘要点之后的那几轮（和进度条读的是同一份链、同一份判据）。
    let p = plan_with(turns_from_chain(&events), prior.as_ref(), usage.max);
    if !p.can_fold() {
        // 只剩尾巴了：那一轮必须原样带着，再压也压不出空间。
        // ⚠️ 这时候真发出去多半会撞窗口 ⇒ 由模型侧「太长了」那条报错兜住，这里不硬编圆。
        tracing::warn!(
            connection = %conn,
            used = ?usage.used,
            window = usage.max,
            "该压了但只剩最新一轮，没有可折的（这一轮可能撞窗口）"
        );
        return Ok(Prepared {
            context,
            folded: None,
        });
    }
    let turns = p.pending_fold().len();
    let through_run = p.fold_through().context("压缩：算不出摘要点")?.to_owned();
    let fold = p.pending_fold().to_vec();
    drop(p);
    let old = prior.as_ref().map(|c| c.summary.clone());
    let (summary, fold_usage) = match summarize(settings, old.as_deref(), &fold, last_ask).await {
        Ok(v) => v,
        // 界面只说人话；真实原因（额度 / 限流 / 空正文…）落日志，排查时看那儿。
        Err(e) => {
            tracing::warn!(connection = %conn, folded = turns, error = %e, "压缩摘要那次调用失败，这一轮不开跑");
            anyhow::bail!("压缩摘要失败");
        }
    };
    let fresh = Compaction {
        summary,
        through_run,
        at: crate::status::now(),
    };
    // ⚠️ 存不回会话 ⇒ 这一轮**不开跑**：下一轮照样全原文，压了等于白压，别让这种事静悄悄。
    if !crate::threads::set_compaction(conn, thread_id, &fresh)? {
        anyhow::bail!("摘要压好了但这条会话已经不在了（被删了？）—— 这一轮不开跑");
    }
    tracing::info!(
        connection = %conn,
        folded = turns,
        used = ?usage.used,
        window = usage.max,
        "上文压好了，更早的轮次换成一份主线摘要"
    );
    prior = Some(fresh.clone());
    // 按新摘要**重新组装**一遍：这一回摘要点之前的原文才真的换成那一段摘要。
    // 占用那一格不在这里回话 —— 界面按同一份判据自己现读（`context_usage_for`）。
    // 链还是上面读的那一份（压摘要只改了会话上的 `Compaction`，没动链）。
    let (context, _) = super::build_thread_with(&events, recs, prior.as_ref(), window);
    Ok(Prepared {
        context,
        folded: Some(Folded {
            turns,
            summary: fresh.summary,
            usage: fold_usage,
        }),
    })
}

// ─────────────── 轮内：一次执行不是一口气跑满，是一段一段走 ───────────────
//
// 为什么要「段」：rig 的 agent loop 只在**预算用完**那一刻停下来，并把已经走过的历史
// 和那条还没发出去的 prompt 原样交还（`PromptError::MaxTurns`）。那是**唯一**一个能安全
// 动上文的时刻 —— 中间插一刀会把「工具调用」和「它的返回」切断，模型那头直接打回。
// 所以把原来的一口气 50 步切成几段：每段走到头看一眼上下文 —— 没到 85% 那条线就原样
// 接着走，到了就折一次摘要再接着走。总预算还是 50 步（我们自己数，见 `run`）。

/// 刚开始还没测出「每步涨多少」时，一段先给几步。
pub const SEGMENT_START: usize = 4;
/// 一段最少几步（快撞线了就每两步回头看一眼，别一口气冲过去）。
pub const SEGMENT_MIN: usize = 2;
/// 一段最多几步（再长就太久不给上下文留检查点，token 也烧得太猛）。
pub const SEGMENT_MAX: usize = 10;

/// 下一段给几步：**还剩多少窗口 ÷ 实测每步涨多少**，夹在 [`SEGMENT_MIN`]~[`SEGMENT_MAX`]。
///
/// 一句话：余量大就走几步再回头看，快撞线了就勤回头看 —— 段长是算出来的，不是拍出来的。
/// `growth = None`（还没测出涨幅，比如这是第一段）⇒ [`SEGMENT_START`]。
pub fn next_segment(used: usize, limit: usize, growth: Option<usize>) -> usize {
    let Some(per_step) = growth.filter(|g| *g > 0) else {
        return SEGMENT_START;
    };
    ((limit.saturating_sub(used)) / per_step).clamp(SEGMENT_MIN, SEGMENT_MAX)
}

/// 把 rig 那段历史摊成上文里的那些行（`我：… / 做：工具… / ⇒ 返回… / AI：…`）。
///
/// ⚠️ 轮内**只认这一份摊平**：判「该不该压」的估算、喂给摘要模型的正文都是它 ——
///    两处用两套算法，进度条就会跟真发出去的那份对不上。
pub fn render_messages(msgs: &[Message]) -> Vec<Turn> {
    msgs.iter()
        .enumerate()
        .map(|(i, m)| Turn {
            id: i.to_string(),
            text: render_message(m),
        })
        .collect()
}

/// [`render_messages`] 那一摊的总大小（token，估算）。
///
/// 只在模型**一次用量都没报**时用来判「该不该压」—— 报了就直接认那个真数
/// （跟 [`super::ContextUsage::needs_compaction`] 同一个口径）。
pub fn estimate_messages(msgs: &[Message]) -> usize {
    render_messages(msgs)
        .iter()
        .map(|t| super::estimate_tokens(&t.text))
        .sum()
}

fn render_message(m: &Message) -> String {
    let mut out: Vec<String> = Vec::new();
    match m {
        Message::System { content } => out.push(format!("系统：{}", content.trim())),
        Message::User { content } => {
            for c in content {
                match c {
                    UserContent::Text(t) => out.push(format!("我：{}", t.text.trim())),
                    UserContent::ToolResult(r) => {
                        let body = r
                            .content
                            .iter()
                            .filter_map(|c| c.as_text())
                            .collect::<Vec<_>>()
                            .join(" ");
                        out.push(format!(
                            "⇒ {} 返回：{}",
                            r.name,
                            if body.trim().is_empty() {
                                "（没有文字返回）"
                            } else {
                                body.trim()
                            }
                        ));
                    }
                    UserContent::Image(_) => out.push("（送过去的一张图片）".to_owned()),
                    _ => out.push("（别的附件）".to_owned()),
                }
            }
        }
        Message::Assistant(a) => {
            for b in &a.content {
                match b {
                    AssistantContent::Text(t) => out.push(format!("AI：{}", t.text.trim())),
                    AssistantContent::ToolCall(c) => out.push(format!(
                        "做：{} {}",
                        c.function.name,
                        // 参数是 `serde_json::Map`（没有 `Display`）；包回 `Value` 才是模型看得懂的 JSON。
                        serde_json::Value::Object(c.function.arguments.clone())
                    )),
                    // 思考也计费：它真占着上下文，估算不能当它不存在。
                    AssistantContent::Reasoning(r) => out.push(format!("思考：{}", r.text.trim())),
                    _ => out.push("（助手产出的别的附件）".to_owned()),
                }
            }
        }
    }
    out.join("\n")
}

/// 轮内：尾巴从第几条历史开始**一字不动带着**，前面的折进摘要。`0` ⇒ 没东西可折。
///
/// 尾巴预算跟跨轮那一道同一个（窗口 30%，[`tail_budget`]）—— 它同时也是**摘要那一次调用
/// 装得下**的保证：要折的只有剩下那不到 70%，压才不会反过来把窗口撑爆。
///
/// ⚠️ 两条不能破的规矩，都跟「工具配对」有关：
/// · 尾巴**不能**从一条「工具返回」开头剪 —— 发起它的那条 assistant 被折进摘要后，
///   模型会收到一条没人发起过的结果，请求当场被打回；
/// · 段界上那条**还没发出去**的 prompt 就是最新那次工具调用的结果 ⇒ 尾巴必须盖住
///   最后一条 assistant。
pub fn tail_start(msgs: &[Message], window: usize) -> usize {
    if msgs.is_empty() {
        return 0;
    }
    let turns = render_messages(msgs);
    let budget = tail_budget(window);
    let mut total = 0usize;
    let mut i = msgs.len();
    while i > 0 {
        let size = super::estimate_tokens(&turns[i - 1].text);
        // 最新那一条永远带着（它自己就超预算也一样 —— 砍掉离现在最近的步骤等于把活断了）。
        if i < msgs.len() && total + size > budget {
            break;
        }
        total += size;
        i -= 1;
    }
    // 落刀点不能停在「工具返回」上：往前挪到发起它的那条。
    while i > 0 && opens_with_tool_result(&msgs[i]) {
        i -= 1;
    }
    // 还没发出去的那次结果属于最后一条 assistant ⇒ 尾巴至少盖到它。
    if let Some(last) = last_assistant(msgs) {
        i = i.min(last);
    }
    i
}

fn opens_with_tool_result(m: &Message) -> bool {
    matches!(m, Message::User { content }
        if content.iter().any(|c| matches!(c, UserContent::ToolResult(_))))
}

fn last_assistant(msgs: &[Message]) -> Option<usize> {
    msgs.iter()
        .rposition(|m| matches!(m, Message::Assistant(_)))
}

/// 轮内压一次的结果：可以直接接着跑的新历史 + 这一道压掉的份数。
pub struct Refolded {
    /// 摘要那一条 + 尾巴原文（= 续跑要 `.history()` 的那一份）。
    pub history: Vec<Message>,
    /// 折了多少条、摘要正文（界面那行「上下文已压缩」点开就是它）。
    pub folded: Folded,
}

/// **轮内**压一次：把尾巴之前走过的步骤折成摘要，剩下原样带着。
///
/// `Ok(None)` ⇒ 整个历史都还在尾巴里，没东西可折 —— 调用方**原样续跑**，别砍原文。
/// 摘要那次调用失败 ⇒ `Err`（带真实原因）：这次执行停在这儿报出来，
/// 绝不「把历史砍短再发一次」（2026-11-03 用户：不要掩盖式兜底）。
///
/// ⚠️ 这份摘要**只活在这次执行里**：它不进会话（`Thread.compaction` 是跨轮那份，
///    中途压出来的塞进去会把下一轮的上文改掉）。这次执行的记录上留一份给界面看。
/// ⚠️ `prior` = 这次执行里**上一道**压出的摘要（一段跑多次才有）：在它基础上续压，
///    旧事实一条不许丢 —— 跟跨轮那一道同一个增量规矩。
pub async fn fold_run(
    history: &[Message],
    prior: Option<&str>,
    last_ask: &str,
    settings: &Settings,
    window: usize,
) -> Result<Option<Refolded>> {
    let cut = tail_start(history, window);
    if cut == 0 {
        return Ok(None);
    }
    let fold = render_messages(&history[..cut]);
    let (summary, usage) = match summarize(settings, prior, &fold, last_ask).await {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(folded = cut, error = %e, "轮内压缩摘要那次调用失败，这次执行停在这儿");
            anyhow::bail!("压缩摘要失败");
        }
    };
    let mut fresh = Vec::with_capacity(history.len() - cut + 1);
    fresh.push(Message::User {
        content: vec![UserContent::text(run_note(&summary))],
    });
    fresh.extend_from_slice(&history[cut..]);
    Ok(Some(Refolded {
        history: fresh,
        folded: Folded {
            turns: cut,
            summary,
            usage,
        },
    }))
}

/// 摘要那一条消息的正文（说清「下面这些是原文，上面那段是压过的」）。
fn run_note(summary: &str) -> String {
    format!(
        "前面是这一轮已经走过的步骤（旧的在前）：更早的那些折成了下面这份摘要，摘要之后按原文带着。\n\n## 这一轮做到一半的摘要\n{}\n",
        summary.trim()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 一条完整的内置轮：user → assistant。轮正文只认链，测试直接造事件。
    fn one_turn(id: &str, said: &str, reply: &str) -> Vec<crate::sessions::SessionEvent> {
        vec![
            ev(id, "user", said, serde_json::json!({})),
            ev(id, "assistant", reply, serde_json::json!({})),
        ]
    }

    /// 三轮、每轮回复 40 个「答」（≈47 token 一轮）。
    fn three_turns() -> Vec<crate::sessions::SessionEvent> {
        ["t1", "t2", "t3"]
            .iter()
            .flat_map(|id| one_turn(id, "说一句", &"答".repeat(40)))
            .collect()
    }

    /// 生产路径的最小复刻：链事件 → 轮正文 → 判据。
    fn plan_of(
        events: &[crate::sessions::SessionEvent],
        prior: Option<&Compaction>,
        window: usize,
    ) -> Plan {
        plan_with(turns_from_chain(events), prior, window)
    }

    fn prior(through: &str) -> Compaction {
        Compaction {
            summary: "（旧摘要）".to_owned(),
            through_run: through.to_owned(),
            at: "2026-11-03T09:09:00+08:00".to_owned(),
        }
    }

    fn ev(
        run: &str,
        kind: &str,
        text: &str,
        extra: serde_json::Value,
    ) -> crate::sessions::SessionEvent {
        let mut v = serde_json::json!({
            "run_id": run, "thread_id": "会话", "seq": 0,
            "at": "2026-11-14T10:00:00Z", "kind": kind, "text": text
        });
        if let (Some(a), Some(b)) = (v.as_object_mut(), extra.as_object()) {
            for (k, val) in b {
                a.insert(k.clone(), val.clone());
            }
        }
        serde_json::from_value(v).expect("测试事件必须能反序列化")
    }

    #[test]
    fn chain_turns_carry_a_whole_run_in_order() {
        let events = vec![
            ev("r1", "user", "修一下构建", serde_json::json!({})),
            ev(
                "r1",
                "tool_call",
                "cargo test",
                serde_json::json!({
                    "call_id": "c1", "tool": "run_command",
                    "args": {"command": "cargo test"}
                }),
            ),
            ev(
                "r1",
                "tool_result",
                "ok",
                serde_json::json!({"call_id": "c1", "tool": "run_command"}),
            ),
            ev("r1", "assistant", "改好了", serde_json::json!({})),
            ev(
                "r1",
                "run_end",
                "正常结束",
                serde_json::json!({"status": "ok"}),
            ),
            ev(
                "r2",
                "external_ref",
                "链不归我们管",
                serde_json::json!({"cli_session_id": "ses_1"}),
            ),
        ];
        let turns = turns_from_chain(&events);
        assert_eq!(turns.len(), 1, "外部 CLI 轮整轮跳过");
        assert_eq!(turns[0].id, "r1", "Turn.id 必须是 run_id");
        let t = &turns[0].text;
        let a = t.find("我：修一下构建").expect("用户原话");
        let b = t.find("· 调用 run_command").expect("工具调用");
        let c = t.find("· 结果：ok").expect("工具结果");
        let d = t.find("AI：改好了").expect("最终回复");
        assert!(a < b && b < c && c < d, "轮内顺序不能乱");
        assert!(t.contains("\"command\":\"cargo test\""), "工具入参要带全");
        assert!(!t.contains("正常结束"), "RunEnd 是边界、不进正文");
    }

    #[test]
    fn an_aborted_result_is_marked_not_silently_dropped() {
        let events = vec![
            ev("r1", "user", "干活", serde_json::json!({})),
            ev(
                "r1",
                "tool_call",
                "",
                serde_json::json!({"call_id": "c1", "tool": "run_command"}),
            ),
            ev(
                "r1",
                "tool_result",
                "（这一步被停止 / 没等到结果）",
                serde_json::json!({"call_id": "c1", "tool": "run_command", "aborted": true}),
            ),
        ];
        let t = &turns_from_chain(&events)[0].text;
        assert!(t.contains("这一步被停止，没等到结果"));
    }

    #[test]
    fn plan_with_keeps_the_same_budget_and_anchor() {
        let events = three_turns();
        let window = 2_000;
        let p = plan_of(&events, None, window);
        assert_eq!(p.verbatim().len(), 3, "判据按窗口走，轮数不受别处影响");

        // 链轮文本的 id 就是 run_id ⇒ 摘要点照样认得出来
        let chain_turns: Vec<Turn> = turns_from_chain(&events)
            .into_iter()
            .map(|t| Turn {
                text: "链路文本".to_owned(),
                ..t
            })
            .collect();
        let anchored = plan_with(chain_turns, Some(&prior("t1")), window);
        assert_eq!(anchored.dropped(), 1);
        assert!(!anchored.can_fold(), "t1 之后只剩尾巴，没有可折的");
    }

    /// 真实数据上的链上下文预览（opt-in，默认跳过）：
    /// `PROJECTY_CHAIN_PREVIEW=<sessions jsonl> cargo test preview_real_chain_context -- --nocapture`
    ///
    /// ⚠️ 只读：不写链、不打印任何正文（对话里可能有凭据 / PII），
    ///    只给轮数 / 事件数 / 上文的估算厚度。
    #[test]
    fn preview_real_chain_context() {
        let Ok(chain) = std::env::var("PROJECTY_CHAIN_PREVIEW") else {
            return;
        };
        let events: Vec<crate::sessions::SessionEvent> = std::fs::read_to_string(&chain)
            .unwrap_or_else(|e| panic!("读链 {chain}: {e}"))
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).expect("每行都是事件"))
            .collect();
        let report = crate::sessions::verify_events(&events);
        assert!(report.is_valid(), "链得先是好的: {report:?}");

        let window = 200_000; // 只看形状，不是这条会话真实填的窗口
        let turns = turns_from_chain(&events);
        let p = plan_with(turns.clone(), None, window);
        let tokens = crate::assistant::estimate_tokens(&p.render());
        println!(
            "链上下文预览: events={} turns={} 上文估算 {} token, 尾巴 {} 轮, 撞线={}",
            events.len(),
            turns.len(),
            tokens,
            p.verbatim().len(),
            tokens >= threshold(window)
        );
        assert!(!turns.is_empty(), "链上应该渲染得出轮正文");
    }

    #[test]
    fn threshold_and_tail_come_from_the_window() {
        assert_eq!(threshold(200_000), 170_000);
        assert_eq!(tail_budget(200_000), 60_000);
        // 0 窗口不该出现（`context_window_of` 挡在门外），但不能算出负数或 panic。
        assert_eq!(threshold(0), 0);
    }

    /// 折到第几轮**从预算算出来**：一轮长就少留，一轮短就多留 —— 没有写死的「带 16 轮」。
    #[test]
    fn the_fold_boundary_is_sized_by_the_budget() {
        let events = three_turns();
        // 窗口 200 ⇒ 尾巴预算 60 token ⇒ 只装得下最新那一轮，前两轮进待折清单。
        let small = plan_of(&events, None, 200);
        assert_eq!(
            small.pending_fold().len(),
            2,
            "一轮 ≈47 token，两轮就超预算：{small:?}"
        );
        assert_eq!(small.verbatim().len(), 3, "还没压过 ⇒ 原文一轮不少");
        assert!(small.can_fold());
        assert_eq!(
            small.fold_through(),
            Some("t2"),
            "摘要点 = 折进去的最后一轮"
        );
        // 窗口够大 ⇒ 三轮全在预算内，没什么可折。
        let big = plan_of(&events, None, 200_000);
        assert!(big.verbatim().len() == 3 && big.pending_fold().is_empty());
        assert!(!big.can_fold());
    }

    /// ⚠️ 核心那条：**还没压过 ⇒ 上文一轮都不许少**。
    /// 预算只说「该折这些」，真折之前它们照样按原文带着 —— 装不下是**去压**，不是**去砍**。
    #[test]
    fn nothing_drops_from_the_context_before_a_summary_exists() {
        let events = three_turns();
        let p = plan_of(&events, None, 200);
        assert_eq!(p.dropped(), 0, "没摘要就报「压过」是假话");
        assert_eq!(p.verbatim().len(), 3);
        assert_eq!(p.pending_fold().len(), 2, "预算确实说这两轮该折，但…");
        let text = p.render();
        assert_eq!(
            text.matches("AI：答").count(),
            3,
            "…没压之前一轮都不许少：{text}"
        );
        assert!(
            !text.contains("## 更早几轮的摘要"),
            "没摘要就别假装压过：{text}"
        );
    }

    /// 已有摘要 ⇒ 只折「摘要点之后、尾巴之外」的新轮次（增量压，不从头重写）；
    /// 摘要点之前的原文不再重复付费，改成那一段摘要。
    #[test]
    fn a_prior_summary_only_folds_what_came_after_it() {
        let mut events = Vec::new();
        for (i, id) in ["t1", "t2", "t3"].iter().enumerate() {
            events.extend(one_turn(
                id,
                &format!("第{}句", i + 1),
                &"答".repeat(40),
            ));
        }
        let p = plan_of(&events, Some(&prior("t1")), 200);
        assert_eq!(
            p.pending_fold()
                .iter()
                .map(|t| t.id.as_str())
                .collect::<Vec<_>>(),
            vec!["t2"],
            "t1 已经在摘要里，只折 t2"
        );
        assert_eq!(p.verbatim().len(), 2, "摘要点之后 t2、t3 都还带着原文");
        assert_eq!(p.dropped(), 1, "t1 只剩摘要里那一份");
        let text = p.render();
        assert!(
            text.contains("## 更早几轮的摘要") && text.contains("（旧摘要）"),
            "{text}"
        );
        assert!(text.contains("我：第3句"), "{text}");
        assert!(
            !text.contains("我：第1句"),
            "摘要点之前的不重复带原文：{text}"
        );
    }

    /// 摘要点那一轮被 `THREAD_SCAN` 挤出读取窗口 ⇒ 认不出来，退回「从最早读到的那轮起全原文」，
    /// 而不是把没覆盖的轮次当成已经压过（宁可多带，不能瞎丢）。
    #[test]
    fn a_missing_anchor_falls_back_to_verbatim_from_the_start() {
        let events = one_turn("t9", "只剩这一句", "答");
        let p = plan_of(&events, Some(&prior("t1")), 200_000);
        assert_eq!(p.verbatim().len(), 1);
        assert!(p.pending_fold().is_empty());
        assert_eq!(p.dropped(), 0);
    }

    /// 上文本体：摘要段在前、原文在后，带「旧在前」的说明；第一轮会话 ⇒ 空串。
    #[test]
    fn render_puts_the_summary_before_the_original_turns() {
        let events = [
            one_turn("t1", "第一句", "答一"),
            one_turn("t2", "第二句", "答二"),
        ]
        .concat();
        let text = plan_of(&events, None, 200_000).render();
        assert!(text.starts_with("前面是这条会话里"), "{text}");
        assert!(
            text.find("我：第一句").unwrap() < text.find("我：第二句").unwrap(),
            "旧的在前：{text}"
        );
        assert!(
            plan_of(&[], None, 200_000).render().is_empty(),
            "第一轮没有上文"
        );
    }

    /// 换工作目录的轮次标注当时在哪儿（信息来自链上 `user` 事件的 `workdir`），
    /// 「从有到无」也标；全程没目录不标（废话）。
    #[test]
    fn workdir_changes_are_annotated_once() {
        let events = [
            ev("t1", "user", "有目录", serde_json::json!({"workdir": "/tmp/had"})),
            ev("t1", "assistant", "答", serde_json::json!({})),
            ev("t2", "user", "目录清空", serde_json::json!({})),
            ev("t2", "assistant", "答", serde_json::json!({})),
        ];
        let text = plan_of(&events, None, 200_000).render();
        assert!(text.contains("（这轮起在 /tmp/had 干活）"), "{text}");
        assert!(text.contains("（这轮起没有工作目录）"), "{text}");

        let none = [
            one_turn("n1", "没目录", "答"),
            one_turn("n2", "还是没目录", "答"),
        ]
        .concat();
        let text2 = plan_of(&none, None, 200_000).render();
        assert!(
            !text2.contains("（这轮起"),
            "一个目录都没出现过就没什么可标：{text2}"
        );
    }

    /// 外部 CLI 的轮次只有一条 `external_ref`，不产出轮正文。
    #[test]
    fn only_live_builtin_turns_count() {
        let events = vec![ev(
            "c1",
            "external_ref",
            "外部 CLI 持有这条会话的消息链",
            serde_json::json!({"cli_session_id": "ses_x"}),
        )];
        let p = plan_of(&events, None, 200_000);
        assert!(p.verbatim().is_empty());
        assert!(p.render().is_empty());
    }

    /// `summarize` 拒绝空清单：调用方算错了要当场说，不许发一次「压了个寂寞」的模型调用。
    #[tokio::test]
    async fn summarizing_nothing_is_an_error_not_a_call() {
        let s = crate::assistant::test_settings(200_000);
        let e = summarize(&s, None, &[], "说一句").await.unwrap_err();
        assert!(format!("{e:#}").contains("没有要压进摘要的轮次"), "{e:#}");
    }

    // ─────────────── 轮内那半 ───────────────

    use rig::message::{AssistantMessage, CallId, ToolName};

    /// 一条「用户说了句话」的历史消息（`答` × 40 ⇒ 一轮 ≈42 token，好算）。
    fn msg(text: &str) -> Message {
        Message::user(format!("我：{text}"))
    }

    fn big_msg(n: usize) -> Message {
        Message::user(format!("我：{}", "答".repeat(n)))
    }

    fn call(id: &str, name: &str) -> Message {
        Message::Assistant(AssistantMessage::new(vec![AssistantContent::tool_call(
            id,
            ToolName::new(name).expect("测试里的工具名不为空"),
            serde_json::json!({ "path": "a.txt" }),
        )]))
    }

    fn result(id: &str, name: &str, text: &str) -> Message {
        Message::tool_result(
            CallId::from_wire(id),
            ToolName::new(name).expect("测试里的工具名不为空"),
            text,
        )
    }

    /// 段长是从「还剩多少窗口 ÷ 每步涨多少」算出来的，不是写死的：余量大走得多、快撞线就勤回头看。
    #[test]
    fn the_segment_length_comes_from_the_headroom() {
        // 还没测出涨幅（第一段）⇒ 先走 `SEGMENT_START` 步。
        assert_eq!(next_segment(1_000, 18_000, None), SEGMENT_START);
        // 余 17000、每步涨 1000 ⇒ 还够走 17 步，封顶 `SEGMENT_MAX`。
        assert_eq!(next_segment(1_000, 18_000, Some(1_000)), SEGMENT_MAX);
        // 余 17000、每步涨 10000 ⇒ 只能走 1 步，抬到下限。
        assert_eq!(next_segment(1_000, 18_000, Some(10_000)), SEGMENT_MIN);
        // 已经撞线了 ⇒ 不是「0 步」，是「每两步回头看一眼」（压不压由调用方判）。
        assert_eq!(next_segment(18_000, 18_000, Some(100)), SEGMENT_MIN);
        // 涨 0（模型没报用量）当没测出来处理，别除出个天量。
        assert_eq!(next_segment(1_000, 18_000, Some(0)), SEGMENT_START);
    }

    /// 摊平要认出工具：谁发起的、返回了什么，摘要模型才分得清「做过」和「听说的」。
    #[test]
    fn a_transcript_renders_tools_and_results() {
        let text = render_message(&call("c1", "read_file"));
        assert!(text.contains("做：read_file"), "{text}");
        assert!(
            text.contains("a.txt"),
            "参数得带着，摘要才留得下路径：{text}"
        );
        let text = render_message(&result("c1", "read_file", "文件内容在这里"));
        assert!(text.contains("⇒ read_file 返回：文件内容在这里"), "{text}");
    }

    /// 尾巴按预算切（跟跨轮那一道同一个 30%）；整个历史装得下 ⇒ 没东西可折。
    #[test]
    fn the_in_run_tail_is_sized_by_the_budget() {
        let hist = [
            big_msg(40),
            big_msg(40),
            big_msg(40),
            Message::assistant("收尾"),
        ];
        // 窗口 200 ⇒ 尾巴预算 60：最后那条收尾的话 + 一条 42 token 的还装得下（46），
        // 第二条就超 ⇒ 尾巴从下标 2 起。
        assert_eq!(tail_start(&hist, 200), 2, "按预算攒，攒不下就停");
        // 窗口够大 ⇒ 全留在尾巴里 ⇒ 折无可折。
        assert_eq!(tail_start(&hist, 200_000), 0);
        // 最新那一条**永远**带着，哪怕它自己就超预算。
        assert_eq!(tail_start(&[big_msg(400)], 200), 0);
    }

    /// ⚠️ 落刀不能切在「工具调用 / 它的返回」中间：尾巴宁可多背一步，
    /// 也不能让模型收到一条没人发起过的结果（那种请求 provider 当场打回）。
    #[test]
    fn the_tail_never_cuts_between_a_call_and_its_result() {
        // [0] 用户 [1] 助手发起 read_file [2] 那条的返回。预算只装得下 [2] 一条。
        let hist = [
            big_msg(40),
            call("c1", "read_file"),
            result("c1", "read_file", &"答".repeat(40)),
        ];
        let cut = tail_start(&hist, 200);
        assert_eq!(cut, 1, "落刀点被往前挪到发起那次调用之前：{cut}");
        assert!(
            !opens_with_tool_result(&hist[cut]),
            "尾巴开头不能是一条返回：{cut}"
        );
    }

    /// 段界上那条**还没发出去**的 prompt = 最新那次工具调用的结果 ⇒ 尾巴必须盖住最后一条助手。
    #[test]
    fn the_tail_covers_the_assistant_turn_the_pending_results_belong_to() {
        // 尾巴预算很大，但最后两步是「助手发起 → 返回」；落刀点在 [1] 之前也不许越过 [1]。
        let hist = [big_msg(400), big_msg(400), call("c9", "run_command")];
        let cut = tail_start(&hist, 400);
        assert_eq!(
            cut, 2,
            "最后那条助手（挂着没回来的调用）必须原样带着：{cut}"
        );
    }

    /// 折无可折 ⇒ `Ok(None)`，**一次模型调用都不发**（调用方原样续跑，不砍原文）。
    #[tokio::test]
    async fn folding_a_run_that_still_fits_makes_no_call() {
        let hist = [msg("说一句"), Message::assistant("答一句")];
        let s = crate::assistant::test_settings(200_000);
        let r = fold_run(&hist, None, "说一句", &s, 200_000)
            .await
            .expect("没到线不该报错");
        assert!(r.is_none(), "整个历史都在尾巴里 ⇒ 不压");
    }
}
