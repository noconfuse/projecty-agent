//! 飞书机器人**监督任务**：主程序把长连接当普通连接一样 spawn 的就是它。
//!
//! 职责：验明正身（bot/v3/info，带重试）→ 挂上事件长连接（`ws::run`，永不返回，
//! 断线自己重连）→ **一条链路**（2026-10-23 「@ 即会话」改造后）：
//!
//! - **@ 即会话**：群里 @ 机器人 → 把消息追加进这条群的**长期 AI 会话**
//!   （`im-<hash(chat)>`）→ 起一轮完整 agent run，agent 自己决定怎么回
//!   （`im_send_text` / `im_send_card` / `ask_user` 发选项卡）。跑完 agentd
//!   把结果**主动**发到群里（不再走 reply_text 被动回复）。
//!
//! 摘要 / 提炼 / 确认卡 / 定时播报这些**硬编码中转层全删了** —— agent 想看群历史
//! 自己调 `im_fetch_history`，想确认自己调 `ask_user`，想定时播报自己 `schedule_create`。
//!
//! 启停完全由 `main::load_config` 的热加载管：配置里每条 enabled 的 `[[feishu]]`
//! 各 spawn 一个本任务、改配置保存后 abort 重 spawn —— 这里**不做**任何配置监听。

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::config::{AssistantSettings, Connection, FeishuConfig};
use crate::im::ask_card::{self, AskCard, Redraw};
use crate::im::flow::{self, short_of};
use crate::im::reconnect;
use crate::im::run;
use crate::im::seen::Seen;
use crate::im::state::ImState;
use crate::status::Status;

use super::FeishuApi;
use super::api::ChatMessage;
use super::ws::{self, WsEvent};

/// 喂给 agent 的「@ 之前的群历史」条数：够它接住「总结一下讨论」这种话，又不至于
/// 把 prompt 吹爆。agent 想看更早的自己调 `im_fetch_history`。
const CONTEXT_HISTORY_SIZE: u32 = 20;
/// 喂模型的 transcript 字符上限（从最新往前收，装不下丢最老的）——
/// 防刷屏群 20 条长文把 prompt 吹爆。
const TRANSCRIPT_CAP: usize = 12_000;

/// 跑飞书机器人，永不返回（除非任务被 abort）。`state` 用来给机器人页报「连上没」，
/// 按 app_id 分键（多机器人并存，谁是谁分得清）。`assistant` = 本机 `[assistant]` 段的
/// 模型配置 —— 内置助手跑 agent 用它（机器人不设自己的模型，见 `FeishuConfig` 模块头注释）。
/// `conn` + `api_url` = bot 干活的身份：派活时用这把 key 起 agent，
/// bot 能做的事 = 你能做的事（见 `FeishuConfig.connection`）。
pub async fn run_bot(
    cfg: FeishuConfig,
    conn: Connection,
    api_url: String,
    assistant: AssistantSettings,
    state: Arc<ImState>,
    status: Arc<Status>,
) {
    let api = FeishuApi::new(&cfg);
    // ImState 的分键：飞书 = 裸 app_id（另两家带 `wecom:` / `dingtalk:` 前缀）。
    // ⚠️ 读写两侧都必须过 `ws::state_key`（含 `trim`）—— 不一致就会算出两条会话 id，
    //    机器人页和左栏群会话各说各话（同 2026-10-26 企微那次）。
    let key = ws::state_key(&cfg.app_id);
    // 登记句柄：定时任务跑完要「发回当初派活的那个群」，那一刻手上只有 bot_key
    // （见 `ImState::handles`）。飞书句柄就是个 API 客户端，建好就能登记。
    state.set_handle(&key, crate::im::PlatformHandle::Feishu(api.clone()));
    // bot_info 是「凭证对不对」的第一道关：app_id / app_secret 错了在这儿就会
    // 反复失败。别进 ws::run 才炸 —— 那时用户看到的会是「连上了又秒断」，误导。
    // 退避表跟长连接同一张（`reconnect::Backoff`）。
    let info = {
        let mut backoff = reconnect::Backoff::new();
        loop {
            state.set_connecting(&key);
            match api.bot_info().await {
                Ok(info) => break info,
                Err(e) => {
                    let why = format!("{e:#}");
                    tracing::warn!(
                        bot = %cfg.app_id,
                        error = %why,
                        backoff = ?backoff.cur(),
                        "查机器人信息失败，稍后重试"
                    );
                    state.set_error(&key, format!("查机器人身份失败：{why}"));
                    backoff.sleep_and_advance().await;
                }
            }
        }
    };
    tracing::info!(bot = %info.app_name, app_id = %cfg.app_id, open_id = %info.open_id, "飞书机器人已验明正身");
    // ⚠️ 不把 `info.app_name` 写进状态（2026-10-23 用户拍板）：机器人名一律以配置里用户
    //    自己填的为准，代码不去平台侧「偷」名字 —— 飞书/企微在这条上不许有差异（企微没有
    //    名字可读，飞书也不许有）。`bot_name` 字段保留只为兼容 `/api/im/status` 的形状。

    // 定时播报**已删**（2026-10-23 用户拍板）：「@ 即会话」之后由 agent 通过 `schedule_create`
    // 自建定时任务。跑完发回群走 `schedules::deliver_to_origin` —— 发到哪个群记在
    // `Job.origin`（群会话里建的任务才带）。

    // 事件去重：断线重投的事件带同一个 event_id，见过了直接丢。
    let seen = Arc::new(Seen::new());
    let flow = flow::Flow {
        state: state.clone(),
        status: status.clone(),
        conn: conn.clone(),
        api_url: api_url.clone(),
        assistant: assistant.clone(),
    };
    ws::run(cfg.clone(), info.open_id, &state, move |ev| {
        let (api, cfg, flow, seen) = (api.clone(), cfg.clone(), flow.clone(), Arc::clone(&seen));
        async move {
            match ev {
                WsEvent::Mention(m) => {
                    if seen.first(&m.event_id) {
                        // spawn 出去立刻返回：ack 先发，别抱着长连接等模型 ——
                        // 飞书等不到 ack 会重投（见 ws 模块头）。失败由 `flow::mention`
                        // 统一回话给触发人，不靠重投重试。
                        tokio::spawn(handle_mention(flow, api, cfg, m));
                    }
                }
                WsEvent::Card(c) => {
                    if seen.first(&c.event_id) {
                        // 卡片回调只可能是「ask_user 选项卡」—— 认出 qid 就 resolve，
                        // 认不出当老卡片丢。api 要传下去：答完得 PATCH 那张卡**改成已选状态**。
                        tokio::spawn(handle_ask_callback(
                            flow.state.clone(),
                            flow.status.clone(),
                            api.clone(),
                            c,
                        ));
                    }
                }
            }
        }
    })
    .await
}

/// 「@ 即会话」入口。门禁 / 登记 / spawn / 记一条执行记录的共同骨架在 [`flow::mention`]；
/// 这里只做飞书特有的两件事：**拉 @ 之前的群历史当上下文**、凑这一轮的 [`run::Ask`]。
async fn handle_mention(flow: flow::Flow, api: FeishuApi, cfg: FeishuConfig, m: ws::MentionEvent) {
    let rid = format!("feishu-{}", m.message_id);
    let handle = crate::im::PlatformHandle::Feishu(api.clone());
    let turn = flow::Turn {
        bot_key: ws::state_key(&cfg.app_id),
        chat_id: m.chat_id.clone(),
        rid: rid.clone(),
        text: m.text.trim().to_owned(),
        asker: m.sender_open_id.clone(),
        trigger: flow::TriggerRef {
            chat_id: m.chat_id.clone(),
            reply_to: m.message_id.clone(),
            ..Default::default()
        },
    };
    flow::mention(flow, handle.clone(), turn, move || async move {
        // 没绑定的群只听不干活 —— 配置字段上白纸黑字的承诺
        // （「先把凭证配上跑起来，群绑定后补」是正常路径），这里别破例。
        let Some(binding) = flow::find_binding(&cfg.group, &m.chat_id) else {
            tracing::info!(chat_id = %m.chat_id, "@ 来自未绑定的群，按约定不响应");
            return Ok(flow::Step::Ignore);
        };

        // 拉 @ 之前的群历史当上下文 —— agent 接住「总结一下讨论」这种话就靠它。
        // 拉不到（权限不够 / 群刚建没几条）不阻塞，agent 裸跑也行。
        let context = match api.history(&m.chat_id, CONTEXT_HISTORY_SIZE).await {
            Ok(msgs) => {
                let (transcript, count) = transcript_of(&msgs);
                if count == 0 {
                    String::new()
                } else {
                    format!("群里最近 {count} 条讨论：\n{transcript}\n\n")
                }
            }
            Err(e) => {
                tracing::debug!(chat_id = %m.chat_id, error = %format!("{e:#}"), "拉群历史失败，agent 裸跑");
                String::new()
            }
        };

        let who = short_of(&m.sender_open_id, 12);
        let prompt = flow::mention_prompt(&context, &who, &m.text, &binding.project_id);

        Ok(flow::Step::Run(run::Ask {
            platform: "feishu",
            app: ws::state_key(&cfg.app_id),
            chat_id: m.chat_id.clone(),
            title: flow::title_of(&m.text),
            prompt,
            actor: flow::actor_of(&who),
            rid,
            client: cfg.client.clone(),
            // 权限档跟着机器人配置走（2026-10-23：三种自动化都可配）。
            access: cfg.access,
            handle,
            // 飞书的流式卡不挂回调帧（CardKit 自己管 card_id）⇒ 不需要 req_id。
            req_id: None,
        }))
    })
    .await;
}

/// 「ask_user 选项卡」回调：判题 / resolve / 重画卡全在 [`ask_card::handle`]，
/// 这里只把这家的「卡怎么更新」交出去。
///
/// 飞书跟企微不一样：长连接**没有**更新卡片的回帧通道，得走 REST
/// （`api.update_card` → `PATCH /im/v1/messages/:message_id`），
/// 所以两张卡都得带 `config.update_multi`。
async fn handle_ask_callback(
    state: Arc<ImState>,
    status: Arc<Status>,
    api: FeishuApi,
    c: ws::CardEvent,
) {
    let channel = FeishuAskCard {
        api,
        message_id: c.message_id.clone(),
        chat_id: c.chat_id.clone(),
    };
    ask_card::handle(
        &state,
        &status,
        channel,
        &c.action_value,
        &c.chat_id,
        &c.operator_open_id,
    )
    .await;
}

/// 飞书侧的重画：`PATCH` 触发消息那张卡；画不上就退回说一句话。
#[derive(Clone)]
struct FeishuAskCard {
    api: FeishuApi,
    message_id: String,
    chat_id: String,
}

#[allow(clippy::manual_async_fn)] // 显式 `+ Send`：这些 future 要 spawn 进长连接任务
impl AskCard for FeishuAskCard {
    fn redraw<'a>(
        &'a self,
        what: Redraw<'a>,
    ) -> impl std::future::Future<Output = anyhow::Result<()>> + Send + 'a {
        async move {
            let card = match what {
                Redraw::Answered { title, chosen, qid } => build_answered_card(title, chosen, qid),
                Redraw::Late { chosen, .. } => build_answered_late_card(chosen),
            };
            self.api.update_card(&self.message_id, &card).await
        }
    }

    fn say<'a>(
        &'a self,
        text: &'a str,
    ) -> impl std::future::Future<Output = anyhow::Result<()>> + Send + 'a {
        async move {
            if self.chat_id.is_empty() {
                return Ok(());
            }
            self.api.send_text(&self.chat_id, text).await?;
            Ok(())
        }
    }
}

/// 「这题答完了」的卡片：卡头变绿、正文一行「✅ 已选：X」、**只剩一个「✅ 已选」按钮**。
///
/// ⚠️ `config.update_multi` 必须为 true —— 更新接口要求前后两张卡都声明它。
fn build_answered_card(title: &str, chosen: &str, qid: &str) -> Value {
    json!({
        "config": { "wide_screen_mode": true, "update_multi": true },
        "header": {
            "title": { "tag": "plain_text", "content": title.trim() },
            "template": "green"
        },
        "elements": [
            {
                "tag": "div",
                "text": { "tag": "lark_md", "content": format!("**已选**：{}", chosen.trim()) }
            },
            {
                "tag": "action",
                "actions": [{
                    "tag": "button",
                    "text": { "tag": "plain_text", "content": "已选" },
                    "type": "default",
                    "value": ask_card::done_value(qid, chosen)
                }]
            }
        ]
    })
}

/// 再点一次 / 点晚了：原卡信息已经拿不到（条目被摘了）⇒ 只回一句人话。
fn build_answered_late_card(chosen: &str) -> Value {
    let md = if chosen.trim().is_empty() {
        "这题已经答过了，我按**第一次**那个选择继续。想改就直接在群里 @ 我说一句。".to_owned()
    } else {
        format!(
            "这题已经答过了：{}。想改就直接在群里 @ 我说一句。",
            chosen.trim()
        )
    };
    json!({
        "config": { "wide_screen_mode": true, "update_multi": true },
        "header": {
            "title": { "tag": "plain_text", "content": "这道题已经答过了" },
            "template": "grey"
        },
        "elements": [
            { "tag": "div", "text": { "tag": "lark_md", "content": md } },
            {
                "tag": "action",
                "actions": [{
                    "tag": "button",
                    "text": { "tag": "plain_text", "content": "知道了" },
                    "type": "default",
                    "value": { "action": "done" }
                }]
            }
        ]
    })
}

/// 把群消息排成喂模型的 transcript：`[01-02 14:32] 用户1: …` 一行一条。
///
/// - 机器人自己发的（`sender_type == "app"`）跳过 —— 上次的摘要卡片别喂回来循环摘要；
/// - 发言人只有 open_id，匿名成「用户1 / 用户2…」（出现顺序编号），模型够用来归属观点；
/// - 超 `TRANSCRIPT_CAP` 时从**最新**往前收，丢最老的。
///
/// 返回 `(transcript, 收进去的消息条数)`。
fn transcript_of(msgs: &[ChatMessage]) -> (String, usize) {
    // 第一遍：从最新往前收，过滤 + 控总量（发言人先记原始 open_id，编号第二遍再排）。
    let mut kept: Vec<&ChatMessage> = Vec::new();
    let mut size = 0usize;
    for msg in msgs.iter().rev() {
        let text = msg.text.trim();
        if msg.sender_type == "app" || text.is_empty() {
            continue;
        }
        size += text.len() + 24; // 24 ≈ 时间戳 + 发言人前缀的富余
        if size > TRANSCRIPT_CAP {
            if kept.is_empty() {
                // 最新一条自己就把上限撑爆了：截断也得收 —— 不然会误报「没有能摘要的消息」。
                kept.push(msg);
            }
            break;
        }
        kept.push(msg);
    }
    kept.reverse();
    // 第二遍：按**时间正序**给发言人编号（用户1 = 最先开口的），再排版。
    let mut names: HashMap<&str, String> = HashMap::new();
    let mut lines: Vec<String> = Vec::with_capacity(kept.len());
    for msg in kept {
        let text = strip_mentions(msg.text.trim());
        // 只 @ 了一下、没说话的，别当成一条讨论（不然模型会读到「用户1: 」这种空行）。
        if text.is_empty() {
            continue;
        }
        let n = names.len() + 1;
        let who = names
            .entry(msg.sender_id.as_str())
            .or_insert_with(|| format!("用户{n}"));
        let ts = chrono::DateTime::from_timestamp_millis(msg.create_time_ms)
            .map(|t| {
                t.with_timezone(&chrono::Local)
                    .format("%m-%d %H:%M")
                    .to_string()
            })
            .unwrap_or_default();
        let text: String = text.chars().take(TRANSCRIPT_CAP).collect();
        lines.push(format!("[{ts}] {who}: {text}"));
    }
    (lines.join("\n"), lines.len())
}

/// 剥掉飞书的 @ 占位符 `@_user_1` / `@_user_12`（history 接口返回的原始正文里带着）。
///
/// ⚠️ 不剥的话模型会以为群里有个叫 `_user_1` 的人在发言 —— 2026-10-22 实测的 transcript
/// 里就有一整行是 `用户1: @_user_1`（用户只 @ 了机器人、没说话）。
fn strip_mentions(s: &str) -> String {
    const MARK: &str = "@_user_";
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find(MARK) {
        out.push_str(&rest[..i]);
        let tail = &rest[i + MARK.len()..];
        // 占位符后面跟的是编号，吃掉它；不是数字（万一是人打的一模一样的字）就原样留着。
        let digits = tail.chars().take_while(char::is_ascii_digit).count();
        if digits == 0 {
            out.push_str(MARK);
            rest = tail;
        } else {
            rest = &tail[digits..];
        }
    }
    out.push_str(rest);
    out.trim().to_owned()
}

/// `ask_user` 选项卡的卡片 JSON —— agent 干到一半停下来问人时用。
///
/// 按钮 value 塞 `{action:"ask", qid, choice}` —— 回调时按 qid 找回该 resolve 哪个 run。
/// 卡片本身无状态（agentd 不用记得这张卡），qid 是唯一柄。
///
/// 选项自带说明（`desc`）时：飞书按钮只有一行字、装不下第二行 ⇒ 上面加一段
/// `**1. label** / 说明`，按钮只放序号（2026-10-26 用户：「选项需要描述，title 层级不需要 desc」）。
pub fn build_ask_card(
    title: &str,
    options: &[crate::assistant::approval::AskOption],
    qid: &str,
) -> Value {
    let numbered = options.iter().any(|o| !o.desc.trim().is_empty());
    let buttons: Vec<Value> = options
        .iter()
        .enumerate()
        .map(|(i, opt)| {
            let label = if numbered {
                (i + 1).to_string()
            } else {
                opt.label.trim().to_owned()
            };
            json!({
                "tag": "button",
                "text": { "tag": "plain_text", "content": label },
                "type": if i == 0 { "primary" } else { "default" },
                "value": ask_card::ask_value(qid, &opt.label),
            })
        })
        .collect();
    // 选项说明清单：编号 + 标签一行，说明一行（按钮上放不下第二行）。
    let mut elements: Vec<Value> = Vec::new();
    if numbered {
        let mut lines = String::new();
        for (i, o) in options.iter().enumerate() {
            if i > 0 {
                lines.push('\n');
            }
            lines.push_str(&format!("**{}. {}**", i + 1, o.label.trim()));
            if !o.desc.trim().is_empty() {
                lines.push('\n');
                lines.push_str(o.desc.trim());
            }
        }
        elements.push(json!({ "tag": "div", "text": { "tag": "lark_md", "content": lines } }));
    }
    elements.push(json!({ "tag": "hr" }));
    elements.push(json!({ "tag": "action", "actions": buttons }));
    json!({
        // `update_multi` 是**硬要求**：点完要 PATCH 成「✅ 已选」，前后两张卡都得声明它，
        // 少一处飞书就拒更新（`230027` / 参数错）。
        "config": { "wide_screen_mode": true, "update_multi": true },
        "header": {
            "title": { "tag": "plain_text", "content": title.trim() },
            "template": "orange"
        },
        "elements": elements
    })
}

/// 「这一轮跑完了」的结论卡 —— **流式卡起不来时的兜底**（2026-10-25 用户报：
/// 飞书应用没开 `cardkit:card:write` ⇒ 群里只剩「跑着」和「干完了」两句话）。
///
/// 为什么不发纯文本：agent 的正文里全是 `**加粗**` / 列表 / 代码块，飞书纯文本会把
/// 星号和井号原样露出来，看着像乱码。用 `lark_md` 才和客户端里看到的一致。
///
/// ⚠️ 这里用 **schema 1.0**（`config.wide_screen_mode` + 顶层 `elements`）—— 跟
///    `build_ask_card` 同一套，是**在群里实测能用**的形状。CardKit 那套 2.0
///    （`schema:"2.0"` / `body.elements`）只有 `/cardkit/...` 接口认，`im/v1/messages`
///    发 2.0 会 parse 失败 —— 别拿 `streaming_card_json` 的形状往这儿套。
pub fn build_reply_card(head: &str, body: &str, ok: bool) -> Value {
    json!({
        "config": { "wide_screen_mode": true },
        "header": {
            "title": { "tag": "plain_text", "content": head },
            "template": if ok { "blue" } else { "red" },
        },
        "elements": [
            { "tag": "div", "text": { "tag": "lark_md", "content": body } }
        ]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(sender: &str, sender_type: &str, text: &str, ts_ms: i64) -> ChatMessage {
        ChatMessage {
            sender_id: sender.to_owned(),
            sender_type: sender_type.to_owned(),
            text: text.to_owned(),
            create_time_ms: ts_ms,
        }
    }

    #[test]
    fn transcript_skips_bot_messages_and_empty_text() {
        let msgs = vec![
            msg("ou_a", "user", "今晚发版吗", 1_000),
            msg("app_1", "app", "讨论摘要：……", 2_000), // 机器人自己的，得丢
            msg("ou_b", "user", "   ", 3_000),          // 空消息，得丢
            msg("ou_b", "user", "发，九点前", 4_000),
        ];
        let (t, n) = transcript_of(&msgs);
        assert_eq!(n, 2);
        assert!(t.contains("用户1: 今晚发版吗"), "transcript: {t}");
        assert!(t.contains("用户2: 发，九点前"), "transcript: {t}");
        assert!(!t.contains("讨论摘要"), "机器人自己的消息不能回喂：{t}");
    }

    #[test]
    fn transcript_numbers_speakers_by_first_appearance() {
        let msgs = vec![
            msg("ou_a", "user", "一", 1_000),
            msg("ou_b", "user", "二", 2_000),
            msg("ou_a", "user", "三", 3_000),
        ];
        let (t, _) = transcript_of(&msgs);
        let lines: Vec<&str> = t.lines().collect();
        assert!(lines[0].contains("用户1: 一"));
        assert!(lines[1].contains("用户2: 二"));
        assert!(lines[2].contains("用户1: 三"), "同一个人编号得稳定");
    }

    #[test]
    fn transcript_over_cap_drops_oldest() {
        let long = "长".repeat(TRANSCRIPT_CAP);
        let msgs = vec![
            msg("ou_a", "user", &long, 1_000),
            msg("ou_a", "user", "最新的一条", 2_000),
        ];
        let (t, n) = transcript_of(&msgs);
        assert_eq!(n, 1, "超上限只留最新的");
        assert!(t.contains("最新的一条"));
    }

    #[test]
    fn strip_mentions_removes_feishu_placeholders() {
        assert_eq!(strip_mentions("@_user_1 今天发版吗"), "今天发版吗");
        assert_eq!(strip_mentions("@_user_12@_user_3 走起"), "走起");
        assert_eq!(strip_mentions("没有 at 的一句话"), "没有 at 的一句话");
        // 人打的一模一样的字（后面不跟数字）不能被误吃。
        assert_eq!(strip_mentions("@_user_ 留着"), "@_user_ 留着");
    }

    #[test]
    fn transcript_drops_a_message_that_is_only_a_mention() {
        let msgs = vec![
            msg("ou_a", "user", "今天能不能把摸鱼的任务汇报给我", 1_000),
            msg("ou_a", "user", "@_user_1", 2_000), // 只 @ 了一下，没说话
        ];
        let (t, n) = transcript_of(&msgs);
        assert_eq!(n, 1, "纯 @ 的不算一条讨论：{t}");
        assert!(t.contains("摸鱼"));
        assert!(!t.contains("_user_1"), "占位符不能进 transcript：{t}");
    }

    #[test]
    fn ask_card_carries_qid_and_each_option_as_a_button() {
        let v = build_ask_card(
            "选哪条路？",
            &[
                crate::assistant::approval::AskOption::new("A 方案（推荐）", ""),
                crate::assistant::approval::AskOption::new("B 方案", ""),
            ],
            "q-123",
        );
        // 标题进卡头；选项没带说明 ⇒ 直接分隔线 + 按钮。
        assert_eq!(v["header"]["title"]["content"], "选哪条路？");
        assert_eq!(v["elements"][0]["tag"], "hr");
        let actions = &v["elements"][1]["actions"];
        assert_eq!(actions.as_array().unwrap().len(), 2);
        assert_eq!(actions[0]["text"]["content"], "A 方案（推荐）");
        assert_eq!(actions[0]["type"], "primary", "第一个选项是推荐项，主按钮");
        assert_eq!(actions[0]["value"]["action"], "ask");
        assert_eq!(actions[0]["value"]["qid"], "q-123");
        assert_eq!(actions[0]["value"]["choice"], "A 方案（推荐）");
        assert_eq!(actions[1]["text"]["content"], "B 方案");
        assert_eq!(actions[1]["type"], "default");
    }

    /// 选项带说明 ⇒ 上面多一段「编号 + 标签 + 说明」，按钮只放序号；
    /// 没说明 ⇒ 不留空 div（空 div 在飞书里是一块空白），直接分隔线 + 按钮。
    #[test]
    fn ask_card_lists_option_descs_when_present() {
        let v = build_ask_card(
            "选哪条？",
            &[
                crate::assistant::approval::AskOption::new("甲", "先跑甲，快"),
                crate::assistant::approval::AskOption::new("乙", ""),
            ],
            "q-1",
        );
        assert_eq!(v["elements"][0]["tag"], "div", "有说明就先来一段清单");
        let md = v["elements"][0]["text"]["content"].as_str().unwrap();
        assert!(md.contains("**1. 甲**"), "{md:?}");
        assert!(md.contains("先跑甲，快"), "{md:?}");
        assert_eq!(v["elements"][2]["tag"], "action");
        assert_eq!(v["elements"][2]["actions"][0]["text"]["content"], "1");
        assert_eq!(v["elements"][2]["actions"][0]["value"]["choice"], "甲");
    }

    /// 选项都没说明 ⇒ 按钮直接用 label，不插一段多余清单。
    #[test]
    fn ask_card_without_desc_starts_with_the_rule() {
        let v = build_ask_card(
            "选哪条？",
            &[
                crate::assistant::approval::AskOption::new("甲", ""),
                crate::assistant::approval::AskOption::new("乙", ""),
            ],
            "q-1",
        );
        assert_eq!(v["elements"][0]["tag"], "hr", "没说明就直接分隔线");
        assert_eq!(v["elements"][1]["tag"], "action");
        assert_eq!(v["elements"][1]["actions"][1]["text"]["content"], "乙");
    }

    /// 答完之后的卡：绿头 + 「✅ 已选：X」+ 只剩一个按钮；`update_multi` 必须声明
    /// （不然 PATCH 会被飞书拒）。
    #[test]
    fn answered_card_is_green_with_a_single_done_button() {
        let v = build_answered_card("这轮想先推进哪条？", "2. 先清技术债", "ap-7");
        assert_eq!(v["config"]["update_multi"], true, "更新接口硬要求");
        assert_eq!(v["header"]["template"], "green");
        assert_eq!(v["header"]["title"]["content"], "这轮想先推进哪条？");
        assert_eq!(
            v["elements"][0]["text"]["content"],
            "**已选**：2. 先清技术债"
        );
        let actions = v["elements"][1]["actions"].as_array().unwrap();
        assert_eq!(actions.len(), 1, "答完只剩一个按钮");
        assert_eq!(actions[0]["text"]["content"], "已选");
        assert_eq!(actions[0]["value"]["action"], "done", "别再当 ask 选项处理");
        assert_eq!(actions[0]["value"]["choice"], "2. 先清技术债");
    }

    /// 再点一次 / 点晚了：不知道选了什么也得回一张人话卡。
    #[test]
    fn late_card_says_already_answered() {
        let v = build_answered_late_card("");
        assert_eq!(v["config"]["update_multi"], true);
        assert_eq!(v["header"]["title"]["content"], "这道题已经答过了");
        assert!(
            v["elements"][0]["text"]["content"]
                .as_str()
                .unwrap()
                .contains("第一次"),
            "{v:?}"
        );
        let with_choice = build_answered_late_card("先不动");
        assert!(
            with_choice["elements"][0]["text"]["content"]
                .as_str()
                .unwrap()
                .contains("已经答过了：先不动"),
            "{with_choice:?}"
        );
    }

    /// 选项卡卡片也必须带 `update_multi` —— 点完要靠 PATCH 换卡。
    #[test]
    fn ask_card_declares_update_multi() {
        let v = build_ask_card(
            "选哪条？",
            &[
                crate::assistant::approval::AskOption::new("甲", ""),
                crate::assistant::approval::AskOption::new("乙", ""),
            ],
            "q-1",
        );
        assert_eq!(v["config"]["update_multi"], true, "少了它 PATCH 会被拒");
    }

    /// 结论卡必须是 **schema 1.0**（顶层 `elements`）—— `im/v1/messages` 只认这套。
    /// CardKit 那套 2.0（`schema:"2.0"` + `body.elements`）发过去会 parse 失败，
    /// 而两套长得像，最容易「顺手抄错」。这条用例就是拦这个。
    #[test]
    fn reply_card_is_schema_1_0_and_renders_markdown() {
        let v = build_reply_card("干完了", "**5 个完成** / 1 个进行中", true);
        assert!(v.get("schema").is_none(), "1.0 没有 schema 字段");
        assert!(v.get("body").is_none(), "1.0 的元素在顶层，不在 body 下");
        assert_eq!(
            v["elements"][0]["text"]["tag"], "lark_md",
            "正文要按 markdown 渲染"
        );
        assert_eq!(
            v["elements"][0]["text"]["content"],
            "**5 个完成** / 1 个进行中"
        );
        assert_eq!(v["header"]["title"]["content"], "干完了");
        assert_eq!(v["header"]["template"], "blue");
        assert_eq!(
            build_reply_card("没干成", "炸了", false)["header"]["template"],
            "red",
            "失败要换个颜色，别和成功一个样"
        );
    }
}
