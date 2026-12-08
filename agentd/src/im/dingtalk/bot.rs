//! 钉钉机器人监督任务：Stream 长连接 + 「@ 即会话」。
//!
//! 跟飞书 / 企微同一条链路：群里 @ 机器人 → 追加进这个群的长期 AI 会话
//! （`im-<hash>`）→ 跑一轮完整 agent → 输出用 AI 互动卡流式回群。
//!
//! 钉钉特有的差异：
//! - 没有群历史 / 群列表 API ⇒ `fetch_history` 恒空、群靠 @ 事件被动发现；
//! - 默认 AI 卡模板没有按钮 ⇒ `ask_user` 降级成 markdown 文字选项（直接 @ 回复）；
//! - 发送全部走 HTTP OpenAPI（access token），长连接只负责收。

use std::sync::Arc;

use serde_json::Value;

use crate::config::{AssistantSettings, Connection, DingtalkConfig};
use crate::im::PlatformHandle;
use crate::im::ask_card::{self, AskCard, Redraw};
use crate::im::flow::{self, SINGLE_CHAT_GUIDE, short_of};
use crate::im::run;
use crate::im::seen::Seen;
use crate::im::state::ImState;
use crate::status::Status;

use super::api::DingtalkApi;
use super::ws::{self, WsEvent};

/// 跑钉钉机器人，永不返回（除非被 abort）。
pub async fn run_bot(
    cfg: DingtalkConfig,
    conn: Connection,
    api_url: String,
    assistant: AssistantSettings,
    state: Arc<ImState>,
    status: Arc<Status>,
) {
    let api = DingtalkApi::new(&cfg);
    let key = ws::state_key(&cfg.client_id);
    // 登记句柄（同飞书）：定时任务跑完按 bot_key 找回它才能发回群。
    state.set_handle(&key, crate::im::PlatformHandle::Dingtalk(api.clone()));
    let seen = Arc::new(Seen::new());
    let flow = flow::Flow {
        state: state.clone(),
        status: status.clone(),
        conn: conn.clone(),
        api_url: api_url.clone(),
        assistant: assistant.clone(),
    };
    ws::run(cfg.clone(), api.clone(), &state, move |ev| {
        let (api, cfg, flow, seen, key) = (
            api.clone(),
            cfg.clone(),
            flow.clone(),
            Arc::clone(&seen),
            key.clone(),
        );
        async move {
            // 断线重投的事件带同一个 msgid —— 见过了直接丢。
            // ⚠️ 卡片事件万一带空 msgid，改用 `chat_id + response_code` 当键（`Seen` 对空键
            //    一律放行，但空键放行等于不去重，这里能给个真键就别浪费）。
            let msgid = match &ev {
                WsEvent::Mention(m) => m.msgid.clone(),
                WsEvent::Card(c) if c.msgid.is_empty() => {
                    format!("card:{}:{}", c.chat_id, c.response_code)
                }
                WsEvent::Card(c) => c.msgid.clone(),
            };
            if !seen.first(&msgid) {
                return;
            }
            match ev {
                WsEvent::Mention(m) => {
                    if m.is_group {
                        // 群发现：配置面板的「发现群」下拉靠这份被动记录。
                        flow.state.note_chat(&key, &m.chat_id);
                        // 顺手记群名：钉钉回调里自带 `conversationTitle`，三家平台里只有它
                        // 能白拿（企微 / 飞书的消息事件都没有）。左栏「这是哪个群」读它。
                        if !m.chat_name.is_empty() {
                            crate::im::state::remember_chat_name(&key, &m.chat_id, &m.chat_name);
                        }
                    }
                    tokio::spawn(handle_mention(flow, api, cfg, key, m));
                }
                WsEvent::Card(c) => {
                    tokio::spawn(handle_ask_callback(
                        flow.state.clone(),
                        flow.status.clone(),
                        api.clone(),
                        c,
                    ));
                }
            }
        }
    })
    .await
}

/// 「@ 即会话」入口。骨架在 [`flow::mention`]；钉钉特有的三件事：
/// 单聊回引导、**群里回一句选项原文就算答了 ask_user**（默认 AI 卡没有按钮）、
/// prompt 里不带群历史（没有拉历史的 API）。
async fn handle_mention(
    flow: flow::Flow,
    api: DingtalkApi,
    cfg: DingtalkConfig,
    bot_key: String,
    m: ws::MentionEvent,
) {
    let rid = format!("dingtalk-{}", m.msgid);
    let platform_handle = PlatformHandle::Dingtalk(api.clone());
    // `flow` 下面整体交给 `mention`，闭包里还要用它的两张表 ⇒ 先留一份。
    let step_flow = flow.clone();
    let turn = flow::Turn {
        bot_key: bot_key.clone(),
        chat_id: m.chat_id.clone(),
        rid: rid.clone(),
        text: m.text.trim().to_owned(),
        asker: m.from_userid.clone(),
        trigger: flow::TriggerRef {
            reply_to: String::new(),
            user_id: m.from_userid.clone(),
            is_group: m.is_group,
            chat_id: m.chat_id.clone(),
        },
    };
    flow::mention(flow, platform_handle.clone(), turn, move || async move {
        if !m.is_group {
            // 单聊不能用群消息接口，走 oToMessages。
            if m.from_userid.is_empty() {
                tracing::info!(chat_id = %m.chat_id, "钉钉单聊消息没有 senderStaffId，跳过引导回复");
            } else {
                api.send_o2o(&m.from_userid, SINGLE_CHAT_GUIDE).await?;
            }
            return Ok(flow::Step::Handled("单聊 · 回了引导话术".to_owned()));
        }
        // 钉钉默认 AI 卡没有按钮：群里直接 @ 机器人回选项原文 / 序号，算答了那道 ask_user。
        // 答题人按 from_userid 校验：不是发起人的，题留在表里，也别把这句话当新任务跑。
        match step_flow.state.question_take_for_chat(
            &bot_key,
            &m.chat_id,
            m.text.trim(),
            &m.from_userid,
        ) {
            crate::im::state::ChatTake::Answered(qid, choice) => {
                if step_flow.status.resolve_question(&qid, choice.clone()) {
                    api.send_text(&m.chat_id, &format!("已选择：{choice}"))
                        .await?;
                    return Ok(flow::Step::Handled(format!(
                        "已答「{}」",
                        short_of(&choice, 20)
                    )));
                }
                api.send_text(&m.chat_id, "这道题已经过期了（或已在别处答过），不用再答。")
                    .await?;
                return Ok(flow::Step::Handled("答了一道已过期的题".to_owned()));
            }
            crate::im::state::ChatTake::NotAsker => {
                api.send_text(&m.chat_id, "这道题是发起人提问的，请 TA 本人来回选项。")
                    .await?;
                return Ok(flow::Step::Handled("非发起人答选项，已提示".to_owned()));
            }
            crate::im::state::ChatTake::NoQuestion => {}
        }
        let Some(binding) = flow::find_binding(&cfg.group, &m.chat_id) else {
            tracing::info!(chat_id = %m.chat_id, from = %m.from_userid, "钉钉 @ 来自未绑定的群，按约定不响应");
            return Ok(flow::Step::Ignore);
        };
        let who = if m.from_name.trim().is_empty() {
            short_of(&m.from_userid, 12)
        } else {
            short_of(&m.from_name, 20)
        };
        // 钉钉没有拉群历史的 API ⇒ prompt 里不带历史。
        let prompt = flow::mention_prompt("", &who, &m.text, &binding.project_id);
        Ok(flow::Step::Run(run::Ask {
            platform: "dingtalk",
            app: bot_key,
            chat_id: m.chat_id.clone(),
            title: flow::title_of(&m.text),
            prompt,
            actor: flow::actor_of(&who),
            rid,
            client: cfg.client.clone(),
            access: cfg.access,
            handle: platform_handle,
            // 钉钉流式卡按 outTrackId 更新，不依赖回调帧 id。
            req_id: None,
        }))
    })
    .await;
}

/// 卡片回调：判题 / resolve / 回话全在 [`ask_card::handle`]。
///
/// 钉钉默认 AI 卡没有按钮，这条路径只在「以后有人接了带按钮的模板」时才会走到 ——
/// 所以「重画卡」就是**再发一条文字**（没有可更新的卡）。
async fn handle_ask_callback(
    state: Arc<ImState>,
    status: Arc<Status>,
    api: DingtalkApi,
    c: ws::CardEvent,
) {
    let payload: Value = match serde_json::from_str(&c.response_code) {
        Ok(v) => v,
        Err(_) => {
            tracing::debug!(chat_id = %c.chat_id, "钉钉卡片回调不是 JSON，忽略");
            return;
        }
    };
    let channel = DingtalkAskCard {
        api,
        chat_id: c.chat_id.clone(),
    };
    // 钉钉默认 AI 卡没有按钮，这条按钮回调路径实际不走；CardEvent 也没带点击者身份，
    // 传空串 ⇒ ask_card 里的 asker_allows 放行（真答题在文字兜底那条路上校验）。
    ask_card::handle(&state, &status, channel, &payload, &c.chat_id, "").await;
}

#[derive(Clone)]
struct DingtalkAskCard {
    api: DingtalkApi,
    chat_id: String,
}

#[allow(clippy::manual_async_fn)] // 显式 `+ Send`：这些 future 要 spawn 进长连接任务
impl AskCard for DingtalkAskCard {
    fn redraw<'a>(
        &'a self,
        what: Redraw<'a>,
    ) -> impl std::future::Future<Output = anyhow::Result<()>> + Send + 'a {
        async move {
            // 没有可更新的卡：把「答上了什么」再说一遍；重复点击就不必再喊一次。
            let Redraw::Answered { chosen, .. } = what else {
                return Ok(());
            };
            if self.chat_id.is_empty() {
                return Ok(());
            }
            self.api
                .send_text(&self.chat_id, &format!("已选择：{chosen}"))
                .await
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
            self.api.send_text(&self.chat_id, text).await
        }
    }
}
