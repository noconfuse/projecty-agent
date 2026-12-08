//! 企业微信机器人**监督任务**：主程序把长连接当普通连接一样 spawn 的就是它。
//!
//! 职责：挂上事件长连接（`ws::run`，永不返回，断线自己重连）→ **一条链路**
//! （2026-10-23 「@ 即会话」改造后）：
//!
//! - **@ 即会话**：群里 @ 机器人 → 把消息追加进这条群的**长期 AI 会话**
//!   （`im-<hash(chat)>`）→ 起一轮完整 agent run，agent 自己决定怎么回
//!   （`ask_user` 发选项卡）。跑完 agentd 把结果**主动**发到群里
//!   （`send_text`，不再走 reply_text 被动回复）。
//!
//! 摘要 / 提炼 / 确认卡 / 定时播报这些**硬编码中转层全删了** —— agent 想确认
//! 自己调 `ask_user`，想定时播报自己 `schedule_create`。
//!
//! ⚠️ 企微没有「拉群历史」REST ⇒ prompt 里**不带**上下文（飞书侧带 20 条），
//!    agent 想看历史调 `im_fetch_history` 也拿不到（企微侧恒回空）—— 这是平台
//!    能力差异，不是没实现。
//!
//! 启停完全由 `main::load_config` 的热加载管（同飞书侧）：配置里每条 enabled 的
//! `[[wecom]]` 各 spawn 一个本任务、改配置保存后 abort 重 spawn —— 不做配置监听。

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::config::{AssistantSettings, Connection, WecomConfig};
use crate::im::ask_card::{self, AskCard, Redraw};
use crate::im::flow::{self, SINGLE_CHAT_GUIDE, short_of};
use crate::im::run;
use crate::im::seen::Seen;
use crate::im::state::ImState;
use crate::status::Status;

use super::ws::{self, WsEvent};

/// 跑企微机器人，永不返回（除非任务被 abort）。`state` 按 `wecom:{bot_id}` 分键
/// 报状态（见 `ws::state_key`）。`conn` + `api_url` = bot 干活的身份：派活时用
/// 这把 key 起 agent，bot 能做的事 = 你能做的事。
///
/// 定时播报**已删**（2026-10-23 用户拍板）：「@ 即会话」之后由 agent 通过
/// `schedule_create` 自建定时任务。跑完发回群走 `schedules::deliver_to_origin`
/// —— 发到哪个群记在 `Job.origin`（群会话里建的任务才带）。
pub async fn run_bot(
    cfg: WecomConfig,
    conn: Connection,
    api_url: String,
    assistant: AssistantSettings,
    state: Arc<ImState>,
    status: Arc<Status>,
) {
    let bot_key = ws::state_key(&cfg.bot_id);
    // 「当前在线句柄」槽仍要传给 ws::run（认证上架/断开下架是它内部的机制）——
    // 只是播报这条消费方没了，槽留着不碍事。
    let slot: ws::HandleSlot = Arc::new(Mutex::new(None));
    let seen = Arc::new(Seen::new());
    let flow = flow::Flow {
        state: state.clone(),
        status: status.clone(),
        conn: conn.clone(),
        api_url: api_url.clone(),
        assistant: assistant.clone(),
    };
    ws::run(cfg.clone(), &state, slot, move |ev, handle| {
        let (cfg, flow, seen, key) = (
            cfg.clone(),
            flow.clone(),
            Arc::clone(&seen),
            bot_key.clone(),
        );
        async move {
            // 断线重投的事件带同一个 msgid —— 见过了直接丢。
            // ⚠️ 卡片事件万一带空 msgid，改用 `task_id + event_key` 当键（`Seen` 对空键
            //    一律放行，但空键放行等于不去重，这里能给个真键就别浪费）。
            let msgid = match &ev {
                WsEvent::Mention(m) => m.msgid.clone(),
                WsEvent::Card(c) if c.msgid.is_empty() => {
                    format!("card:{}:{}", c.task_id, c.event_key)
                }
                WsEvent::Card(c) => c.msgid.clone(),
            };
            if !seen.first(&msgid) {
                return;
            }
            match ev {
                // spawn 即返：`flow::mention` 自己回话给触发人，不抱着长连接等模型。
                WsEvent::Mention(m) => {
                    // 企微没有「拉群列表」REST：群绑定下拉靠被动发现 —— 绑定与否都先记下
                    //（配置面板 `note_chat` 内存态，重启清零，再 @ 一次就有）。
                    if m.chattype == "group" {
                        flow.state.note_chat(&key, &m.chat_id);
                    }
                    tokio::spawn(handle_mention(flow, handle, cfg, key, m));
                }
                WsEvent::Card(c) => {
                    // 卡片回调只可能是「ask_user 选项卡」—— 认出 qid 就 resolve，
                    // 认不出当老卡片丢。handle 要传下去：答完得把那张卡**改成已选状态**
                    // （`aibot_respond_update_msg` 只能挂在这次事件回调的 req_id 上）。
                    tokio::spawn(handle_ask_callback(
                        flow.state.clone(),
                        flow.status.clone(),
                        handle,
                        c,
                    ));
                }
            }
        }
    })
    .await
}

/// 「@ 即会话」入口。骨架（门禁 / 登记 / spawn / 记一条）在 [`flow::mention`]；
/// 企微特有的只有：**单聊回引导话术**、prompt 里不带群历史（没有拉历史的 REST）。
async fn handle_mention(
    flow: flow::Flow,
    handle: ws::WecomHandle,
    cfg: WecomConfig,
    bot_key: String,
    m: ws::MentionEvent,
) {
    let rid = format!("wecom-{}", m.msgid);
    let platform_handle = crate::im::PlatformHandle::Wecom(handle.clone());
    let turn = flow::Turn {
        bot_key: bot_key.clone(),
        chat_id: m.chat_id.clone(),
        rid: rid.clone(),
        text: m.text.trim().to_owned(),
        asker: m.from_userid.clone(),
        trigger: flow::TriggerRef {
            chat_id: m.chat_id.clone(),
            reply_to: m.req_id.clone(),
            is_group: m.chattype == "group",
            ..Default::default()
        },
    };
    flow::mention(flow, platform_handle.clone(), turn, move || async move {
        // 单聊没有「群绑项目」可落，回句引导把人带到正确用法上。
        if m.chattype != "group" {
            handle.reply_text(&m.req_id, SINGLE_CHAT_GUIDE).await?;
            return Ok(flow::Step::Handled("单聊 · 回了引导话术".to_owned()));
        }
        // 没绑定的群只听不干活 —— 配置字段上白纸黑字的承诺（同飞书侧），这里别破例。
        let Some(binding) = flow::find_binding(&cfg.group, &m.chat_id) else {
            tracing::info!(chat_id = %m.chat_id, from = %m.from_userid, "企微 @ 来自未绑定的群，按约定不响应");
            return Ok(flow::Step::Ignore);
        };
        let who = short_of(&m.from_userid, 12);
        let prompt = flow::mention_prompt("", &who, &m.text, &binding.project_id);

        Ok(flow::Step::Run(run::Ask {
            platform: "wecom",
            app: bot_key,
            chat_id: m.chat_id.clone(),
            title: flow::title_of(&m.text),
            prompt,
            actor: flow::actor_of(&who),
            rid,
            client: cfg.client.clone(),
            // 权限档跟着机器人配置走（同飞书侧，不许有差异）。
            access: cfg.access,
            handle: platform_handle,
            // 企微的流式消息挂在**这次回调的 req_id** 上（后续更新都复用它）——
            // 「@ 即会话」之后 agent 的输出走流式卡回群，没这个 id 流式起不来。
            req_id: Some(m.req_id.clone()),
        }))
    })
    .await;
}

/// 「ask_user 选项卡」回调：判题 / resolve / 重画卡全在 [`ask_card::handle`]，
/// 这里只把这家的「卡怎么更新」交出去 —— 企微的更新必须挂在**这次事件帧的 req_id** 上
/// （`aibot_respond_update_msg` 的硬要求，且回调后 5 秒内有效）。
async fn handle_ask_callback(
    state: Arc<ImState>,
    status: Arc<Status>,
    handle: ws::WecomHandle,
    c: ws::CardEvent,
) {
    // 按钮 key 在 `event.template_card_event.event_key`，内容是发卡时塞的 JSON。
    // ⚠️ 认不出来时**别只记 debug**：点了没反应是最难查的一种（2026-10-26 用户报
    //    「点了选项只弹 ok，群里没下文」，查了半天是 key 读错字段、恒空）。
    let payload: Value = match serde_json::from_str(&c.event_key) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(
                chat_id = %c.chat_id,
                task_id = %c.task_id,
                event_key = %short_of(&c.event_key, 60),
                error = %e,
                "卡片回调的 key 不是 JSON（老卡片 / 字段变了？），忽略"
            );
            return;
        }
    };
    let channel = WecomAskCard {
        handle,
        req_id: c.req_id.clone(),
        chat_id: c.chat_id.clone(),
    };
    ask_card::handle(
        &state,
        &status,
        channel,
        &payload,
        &c.chat_id,
        &c.from_userid,
    )
    .await;
}

#[derive(Clone)]
struct WecomAskCard {
    handle: ws::WecomHandle,
    req_id: String,
    chat_id: String,
}

#[allow(clippy::manual_async_fn)] // 显式 `+ Send`：这些 future 要 spawn 进长连接任务
impl AskCard for WecomAskCard {
    fn redraw<'a>(
        &'a self,
        what: Redraw<'a>,
    ) -> impl std::future::Future<Output = anyhow::Result<()>> + Send + 'a {
        async move {
            let card = match what {
                Redraw::Answered { title, chosen, qid } => build_answered_card(title, chosen, qid),
                Redraw::Late { qid, chosen } => build_answered_late_card(qid, chosen),
            };
            self.handle.update_card(&self.req_id, card).await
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
            self.handle.send_text(&self.chat_id, text).await
        }
    }
}

/// 「这题答完了」的卡片：还是 `button_interaction`（官方「更新模板卡片」示例就是它），
/// 但**只剩一个「✅ 已选」按钮**，完整答案写在 `main_title.desc` 里。
///
/// 企微卡片不会自己变灰 —— 不换卡的话点完永远是一排可点的按钮（2026-10-27 用户报的）。
/// 按钮 text 受 20 字节限制，所以按钮只写「✅ 已选」，答案放 desc（不受这个限制）。
fn build_answered_card(title: &str, chosen: &str, qid: &str) -> Value {
    let mut card = json!({
        "card_type": "button_interaction",
        "task_id": qid,
        "main_title": { "title": title.trim() },
        "button_list": [{
            "text": "已选",
            // 这个 key 不再当选项：`handle_ask_callback` 的 `action == "done"` 分支只回话。
            "key": ask_card::done_value(qid, chosen).to_string(),
        }],
    });
    if !chosen.trim().is_empty()
        && let Some(o) = card["main_title"].as_object_mut()
    {
        o.insert(
            "desc".to_owned(),
            json!(format!("已选：{}", chosen.trim())),
        );
    }
    card
}

/// 再点一次 / 点晚了：原卡信息已经拿不到（条目被摘了）⇒ 只回一句人话。
fn build_answered_late_card(qid: &str, chosen: &str) -> Value {
    let desc = if chosen.trim().is_empty() {
        "这题已经答过了，我按第一次那个选择继续。想改就直接在群里 @ 我说一句。".to_owned()
    } else {
        format!(
            "这题已经答过了：{}。想改就直接在群里 @ 我说一句。",
            chosen.trim()
        )
    };
    json!({
        "card_type": "button_interaction",
        "task_id": qid,
        "main_title": { "title": "这道题已经答过了", "desc": desc },
        // 这张卡已经没什么可答的了：按钮只回「知道了」（`done` 分支会把同一张卡再画一遍）。
        "button_list": [{ "text": "知道了", "key": ask_card::done_value("", "").to_string() }],
    })
}

/// 企微 `button_interaction` 的按钮文字上限：**20 字节**（2 列布局 ⇒ 一行才 6 个汉字左右）。
/// 超了平台自己截，截出来是「先把 08 统…」这种半句话 —— 2026-10-26 用户报的就是这个
/// （「选项卡里的选项根本看不全」）。所以我们**自己**判断要不要换一种摆法。
const BTN_MAX_BYTES: usize = 20;

/// `ask_user` 选项卡的卡片 JSON —— agent 干到一半停下来问人时用（企微 template_card 版）。
///
/// 两段：`main_title` = **标题**（`title`）、按钮 = 选项；每个选项的说明（`desc`）装不进
/// 按钮（20 字节 ≈ 6 个汉字）⇒ **只要有一个选项带说明或标签超长**，整排按钮换成序号，
/// 完整内容编号列进 `sub_title_text`。2026-10-26 用户：「选项需要描述，title 层级不需要 desc」。
///
/// 按钮 key 塞 `{action:"ask", qid, choice}` 的 JSON —— 回调时 `event_key` 原样带回。
/// 卡片本身无状态（agentd 不用记得这张卡），qid 是唯一柄。
pub fn build_ask_card(
    title: &str,
    options: &[crate::assistant::approval::AskOption],
    qid: &str,
) -> Value {
    // 按钮装不下一行说明 ⇒ 换序号摆法（否则平台上永远是一排「先把 08 统…」）。
    let numbered = options
        .iter()
        .any(|o| !o.desc.trim().is_empty() || o.label.trim().len() > BTN_MAX_BYTES);
    let mut sub = String::new();
    if numbered {
        for (i, o) in options.iter().enumerate() {
            if i > 0 {
                sub.push('\n');
            }
            sub.push_str(&format!("{}. {}", i + 1, o.label.trim()));
            if !o.desc.trim().is_empty() {
                sub.push_str(&format!("（{}）", o.desc.trim()));
            }
        }
    }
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
                "text": label,
                // `choice` 永远是**原文 label**（不是按钮上那个序号）—— 模型拿到的是完整选项，
                // 群里用文字答也是按 label 匹配的（`im::state::match_option`）。
                "key": ask_card::ask_value(qid, &opt.label).to_string(),
            })
        })
        .collect();
    let mut card = json!({
        "card_type": "button_interaction",
        // task_id：企微要求同一应用内不重复、≤128 字节、只允许 `[0-9A-Za-z_-@]`。
        // 缺了直接回 errcode 42014「taskid has existed or empty or exceed max len」
        // —— 2026-10-26 实测：企微的 ask 卡一直发不出去（日志 `ask_user 选项卡发群失败`）
        // 就是这一条，qid 天生唯一（`ap-N`），拿它当任务 id 正好。
        "task_id": qid,
        "main_title": { "title": title.trim() },
        "button_list": buttons,
    });
    // 二级文本的字段名是 `sub_title_text`（不是 `sub_title`，官方参数表里没有后者）。
    // 没有描述时**整个字段不出现**（空串一样会被平台判非法）。
    if !sub.is_empty()
        && let Some(o) = card.as_object_mut()
    {
        o.insert("sub_title_text".to_owned(), json!(sub));
    }
    card
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(v["card_type"], "button_interaction");
        // 标题就是模型给的 title，不再是写死的「机器人想确认一下」。
        assert_eq!(v["main_title"]["title"], "选哪条路？");
        // 没描述、选项也放得下 ⇒ 副标题整个不出现（空串会被平台判非法）。
        assert!(v.get("sub_title_text").is_none(), "{v:?}");
        // 企微硬要求：没有 task_id 直接 42014，卡片发不出去。
        assert_eq!(v["task_id"], "q-123");
        let buttons = v["button_list"].as_array().unwrap();
        assert_eq!(buttons.len(), 2);
        assert_eq!(buttons[0]["text"], "A 方案（推荐）");
        let key: Value =
            serde_json::from_str(buttons[0]["key"].as_str().unwrap()).expect("按钮 key 得是 JSON");
        assert_eq!(key["action"], "ask");
        assert_eq!(key["qid"], "q-123");
        assert_eq!(key["choice"], "A 方案（推荐）");
        assert_eq!(buttons[1]["text"], "B 方案");
    }

    /// 选项带说明 / 太长（超过按钮那 20 字节）⇒ 按钮只放序号，标签 + 说明编号列进副标题。
    /// 2026-10-26 用户：「选项卡里的选项根本看不全」（截图里全是「先把 08 统…」）。
    #[test]
    fn long_options_fall_back_to_numbered_buttons() {
        let opts = vec![
            crate::assistant::approval::AskOption::new("先把 08 统完再做 06 和 09", "代码已提交"),
            crate::assistant::approval::AskOption::new("开 06 小说线", ""),
            crate::assistant::approval::AskOption::new("做技术债", ""),
            crate::assistant::approval::AskOption::new("直接进 09", ""),
        ];
        let v = build_ask_card("你想先推哪个？", &opts, "q-9");
        let sub = v["sub_title_text"].as_str().unwrap();
        assert!(sub.starts_with("1. 先把 08 统完再做 06 和 09"), "{sub:?}");
        assert!(
            sub.contains("（代码已提交）"),
            "选项的说明得跟着列出来：{sub:?}"
        );
        assert!(sub.contains("4. 直接进 09"), "{sub:?}");
        let buttons = v["button_list"].as_array().unwrap();
        let labels: Vec<&str> = buttons
            .iter()
            .map(|b| b["text"].as_str().unwrap())
            .collect();
        assert_eq!(
            labels,
            vec!["1", "2", "3", "4"],
            "按钮只放序号，别让平台截半句"
        );
        // 点下去带回来的必须是**原文**，不是序号。
        let key: Value =
            serde_json::from_str(buttons[0]["key"].as_str().unwrap()).expect("按钮 key 得是 JSON");
        assert_eq!(key["choice"], "先把 08 统完再做 06 和 09");
    }

    /// 答完之后的卡：只剩一个「✅ 已选」按钮，答案在 desc 里，task_id 还是 qid
    /// （更新卡片时平台按它认是哪张卡）。
    #[test]
    fn answered_card_collapses_to_one_done_button() {
        let v = build_answered_card("这轮想先推进哪条？", "2. 先清技术债", "ap-7");
        assert_eq!(v["card_type"], "button_interaction");
        assert_eq!(v["task_id"], "ap-7");
        assert_eq!(v["main_title"]["title"], "这轮想先推进哪条？");
        assert_eq!(v["main_title"]["desc"], "已选：2. 先清技术债");
        let buttons = v["button_list"].as_array().unwrap();
        assert_eq!(buttons.len(), 1, "答完只剩一个按钮，其余选项必须消失");
        assert_eq!(buttons[0]["text"], "已选");
        let key: Value =
            serde_json::from_str(buttons[0]["key"].as_str().unwrap()).expect("按钮 key 得是 JSON");
        assert_eq!(key["action"], "done", "别再当 ask 选项处理");
        assert_eq!(key["choice"], "2. 先清技术债", "再点一次要说清选的是哪个");
    }

    /// 再点一次 / 点晚了：不知道选了什么也得回一张人话卡（不能静默 ⇒ 静默就是又弹个 ok）。
    #[test]
    fn late_card_says_already_answered() {
        let v = build_answered_late_card("ap-8", "");
        assert_eq!(v["main_title"]["title"], "这道题已经答过了");
        assert!(
            v["main_title"]["desc"]
                .as_str()
                .unwrap()
                .contains("第一次那个选择"),
            "{v:?}"
        );
        let with_choice = build_answered_late_card("ap-8", "先不动");
        assert!(
            with_choice["main_title"]["desc"]
                .as_str()
                .unwrap()
                .contains("已经答过了：先不动"),
            "{with_choice:?}"
        );
    }

    /// 选项都放得下、也没带说明 ⇒ 不出副标题，按钮直接用原文（不要多余的一串编号）。
    #[test]
    fn short_options_stay_plain() {
        let v = build_ask_card(
            "选哪条？",
            &[
                crate::assistant::approval::AskOption::new("甲", ""),
                crate::assistant::approval::AskOption::new("乙", ""),
            ],
            "q-1",
        );
        assert!(v.get("sub_title_text").is_none(), "{v:?}");
        assert_eq!(v["button_list"][0]["text"], "甲");
    }
}
