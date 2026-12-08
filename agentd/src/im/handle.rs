//! 平台句柄：把「给群里发消息 / 发卡 / 拉历史」收口到一个枚举。
//!
//! 上层（`ask_user` 桥、定时任务跑完发结果、流式管道）只跟它打交道，
//! 不再 `match platform` —— 新增一个平台（钉钉）只要在这儿加一个变体 +
//! 一份 `impl`，调用方零改动。
//!
//! 返回值口径：飞书侧 API 返回 message_id；企微侧 websocket ack 不给 id
//! （企微的 message id 在发送回包里，目前 SDK 没解），统一回 `Ok(String)`，
//! 企微那就是空串 —— 调用方只把它当「发没发出去」的信号，不依赖 id 做
//! 后续动作（更新卡片 / 流式 push 用的是**另一个** id，见各自平台实现）。

use std::time::Duration;

use anyhow::{Context, Result};

use super::dingtalk::DingtalkApi;
use super::feishu::FeishuApi;
use super::feishu::api::ChatMessage;
use super::wecom::ws::WecomHandle;

#[derive(Clone)]
pub enum PlatformHandle {
    Feishu(FeishuApi),
    Wecom(WecomHandle),
    Dingtalk(DingtalkApi),
}

// 两个平台 Handle 内部都揣着 reqwest 客户端 / websocket 通道，Debug 没法看 ——
// 打印个平台名够了（日志里知道是哪一家就行）。
impl std::fmt::Debug for PlatformHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.platform())
    }
}

impl PlatformHandle {
    /// 平台标识 —— 落 `Thread.id` 前缀、日志、`thread_id_of` 反查用。
    pub fn platform(&self) -> &'static str {
        match self {
            Self::Feishu(_) => "feishu",
            Self::Wecom(_) => "wecom",
            Self::Dingtalk(_) => "dingtalk",
        }
    }

    /// 主动发一条纯文本到群里（不 reply，就是「机器人在群里说了一句话」）。
    ///
    /// ⚠️ 文本会先过 [`chart_text::to_plain`] —— IM 通道**不经过**前端的图表组件，
    ///    ` ```chart ` 围栏不翻掉的话群里看到的就是一坨 JSON。下同（四个出站口全收口）。
    pub async fn send_text(&self, chat_id: &str, text: &str) -> Result<String> {
        let text = super::chart_text::to_plain(text);
        let text = text.as_ref();
        match self {
            Self::Feishu(api) => api.send_text(chat_id, text).await,
            Self::Wecom(h) => {
                h.send_text(chat_id, text).await?;
                Ok(String::new())
            }
            Self::Dingtalk(api) => {
                api.send_text(chat_id, text).await?;
                Ok(String::new())
            }
        }
    }

    /// `ask_user` 的送达：有按钮卡的两家各自发一张；没有按钮的（钉钉默认 AI 卡模板）
    /// 回 [`AskSent::Inline`] —— 标题 + 选项由流式卡并进正文，群里只留一条消息。
    ///
    /// ⚠️ 2026-10-26 之前是 `ask.rs` 自己 `match platform`，钉钉落进 `_` 分支**借用企微的
    ///    卡片 JSON**（`sub_title` / `button_list` 碰巧对得上才没炸）。现在收口到这儿：
    ///    新增平台只加变体 + 一个 arm，上层零改动（跟本文件开头的口径一致）。
    pub async fn send_ask(
        &self,
        chat_id: &str,
        title: &str,
        options: &[crate::assistant::approval::AskOption],
        qid: &str,
    ) -> Result<AskSent> {
        match self {
            Self::Feishu(api) => {
                let card = super::feishu::bot::build_ask_card(title, options, qid);
                api.send_card(chat_id, &card).await?;
                Ok(AskSent::Card)
            }
            Self::Wecom(h) => {
                let card = super::wecom::bot::build_ask_card(title, options, qid);
                h.send_card(chat_id, card).await?;
                Ok(AskSent::Card)
            }
            Self::Dingtalk(_) => Ok(AskSent::Inline),
        }
    }

    /// 这家平台**没有**带按钮的问答卡 ⇒ 问题 + 选项得并进流式卡正文（`im::stream` 读）。
    pub fn ask_inline(&self) -> bool {
        matches!(self, Self::Dingtalk(_))
    }

    /// 「这一轮跑完了」的结论回话：一句话状态 + **agent 的正文**。
    ///
    /// 这是**流式卡起不来时**唯一的出口（占位卡发不出去 / 这条路本来就没流式），
    /// 所以正文的渲染得按平台各自最好的一面来：
    /// - 飞书：markdown 卡片（正文里全是 `**加粗**` / 列表 / 代码块，纯文本会原样露出来）；
    /// - 企微：纯文本（它那套卡片 schema 是另一套，而它自己的流式本来就通）。
    pub async fn send_reply(
        &self,
        chat_id: &str,
        head: &str,
        body: &str,
        ok: bool,
    ) -> Result<String> {
        // 正文里的 `chart` 围栏换成纯文本 —— 群里没人能画图，留着就是一段 JSON
        let head = super::chart_text::to_plain(head);
        let body = super::chart_text::to_plain(body);
        let (head, body) = (head.as_ref(), body.as_ref());
        match self {
            Self::Feishu(api) => {
                if body.trim().is_empty() {
                    return api.send_text(chat_id, head).await;
                }
                let card = super::feishu::bot::build_reply_card(head, body, ok);
                match api.send_card(chat_id, &card).await {
                    Ok(id) => Ok(id),
                    // 卡片发不出去（缺 interactive 消息权限 / 卡片 JSON 被拒）也别把话丢了：
                    // 这条路本来就是「最后一道回话」，退成纯文本至少人还能读到正文。
                    Err(e) => {
                        tracing::warn!(
                            chat_id = %chat_id,
                            error = %format!("{e:#}"),
                            "结论卡没发出去，退成纯文本"
                        );
                        api.send_text(chat_id, &format!("{head}\n\n{body}")).await
                    }
                }
            }
            Self::Wecom(h) => {
                let text = if body.trim().is_empty() {
                    head.to_owned()
                } else {
                    // ⚠️ 企微纯文本额度比飞书卡片小得多（见 `WECOM_TEXT_MAX_CHARS`）：
                    //    不截断的话长回答会被平台整条拒收 ⇒ 群里一句话都没有。
                    //    预算里先扣掉 `head`（标题那行也是正文的一部分）。
                    let room = crate::im::stream::WECOM_TEXT_MAX_CHARS
                        .saturating_sub(head.chars().count() + 2);
                    let body = crate::im::stream::tail_keep_n(body.to_owned(), room);
                    format!("{head}\n\n{body}")
                };
                h.send_text(chat_id, &text).await?;
                Ok(String::new())
            }
            Self::Dingtalk(api) => {
                if body.trim().is_empty() {
                    api.send_markdown(chat_id, head, head).await?;
                    return Ok(String::new());
                }
                // 群消息 msgParam 15000 字节；标题也算正文预算，按 3800 字符保守截尾。
                let room = 3800usize.saturating_sub(head.chars().count() + 2);
                let body = crate::im::stream::tail_keep_n(body.to_owned(), room);
                api.send_markdown(chat_id, head, &format!("{head}\n\n{body}"))
                    .await?;
                Ok(String::new())
            }
        }
    }

    /// 拉群历史（`limit` 条）。企微没有「拉群历史」REST ⇒ 恒回空，
    /// agent 收到「拉不到」的提示自己想办法（问用户要上下文 / 基于当前 @ 内容理解）。
    pub async fn fetch_history(&self, chat_id: &str, limit: u32) -> Result<Vec<ChatMessage>> {
        match self {
            Self::Feishu(api) => api.history(chat_id, limit).await,
            Self::Wecom(_) | Self::Dingtalk(_) => Ok(Vec::new()),
        }
    }

    // ───────────────────────── 流式输出（PR2） ─────────────────────────

    /// 开一条流式输出：群里**立刻**出现一张「正在思考…」的占位卡。
    ///
    /// `req_id` 只有企微要（流式帧挂在**触发回调的 req_id** 上，后续更新都复用它）；
    /// 飞书传 `None`。
    pub async fn stream_start(&self, chat_id: &str, req_id: Option<&str>) -> Result<StreamTarget> {
        match self {
            Self::Feishu(api) => {
                // 两步：先把卡片注册成实体拿到 card_id，再把它发进群（一个 card_id 只能发一次）。
                let card_id = api
                    .create_streaming_card("Projecty Agent", STREAM_PLACEHOLDER)
                    .await?;
                api.send_card_entity(chat_id, &card_id).await?;
                Ok(StreamTarget {
                    id: card_id,
                    element_id: STREAM_ELEMENT_ID.to_owned(),
                    // 飞书卡片实体有效 14 天，没有「单条流多久」的限制。
                    max_age: None,
                    req_id: None,
                    max_chars: None,
                })
            }
            Self::Dingtalk(api) => {
                let id = api.create_stream_card(chat_id, STREAM_PLACEHOLDER).await?;
                Ok(StreamTarget {
                    id,
                    element_id: String::new(),
                    // AI 卡没有「单条流多久」的硬限制。
                    max_age: None,
                    req_id: None,
                    // 官方限制：单帧 1K、累计 10K。留 1K 余量给状态 / 截断说明。
                    max_chars: Some(9000),
                })
            }
            Self::Wecom(h) => {
                let rid = req_id
                    .context("企微流式输出要触发回调的 req_id（流式帧挂在它上面）")?
                    .to_owned();
                let stream_id = h.stream_start(&rid, STREAM_PLACEHOLDER).await?;
                Ok(StreamTarget {
                    id: stream_id,
                    element_id: String::new(),
                    // 企微单条流有硬上限（官方约 5.5 分钟），到点必须 finish 收尾。
                    max_age: Some(STREAM_MAX_AGE),
                    req_id: Some(rid),
                    max_chars: None,
                })
            }
        }
    }

    /// 推**全量**文本（两家都吃全量：diff / 打字机效果在客户端那边算）。
    /// `sequence` 飞书要求**严格递增**（它靠这个保证时序）；企微不看这个数。
    pub async fn stream_push(
        &self,
        target: &StreamTarget,
        content: &str,
        sequence: u32,
    ) -> Result<()> {
        // 流式每一帧都是**全量替换**，所以这里翻掉围栏是安全的：模型刚打出半截 JSON 时
        // `to_plain` 会把整块藏起来，等围栏闭合了下一帧自然就带上表格了。
        let content = super::chart_text::to_plain(content);
        let content = content.as_ref();
        match self {
            Self::Feishu(api) => {
                api.update_streaming_text(&target.id, &target.element_id, content, sequence)
                    .await
            }
            Self::Wecom(h) => {
                let rid = target.req_id.as_deref().unwrap_or_default();
                h.stream_push(rid, &target.id, content).await
            }
            Self::Dingtalk(api) => api.stream_text(&target.id, content, false).await,
        }
    }

    /// 收尾：告诉平台「AI 说完了」—— 飞书关掉打字机效果，企微发 `finish=true`
    /// 的最后一帧（**必须带上最终全量文本**，企微不做 diff，就认这一帧）。
    pub async fn stream_close(
        &self,
        target: &StreamTarget,
        final_content: &str,
        sequence: u32,
    ) -> Result<()> {
        // 收尾这一帧是**最终全量文本**（企微不做 diff，就认这一帧）⇒ 同样要翻
        let final_content = super::chart_text::to_plain(final_content);
        let final_content = final_content.as_ref();
        match self {
            Self::Feishu(api) => api.close_streaming_card(&target.id, sequence).await,
            Self::Wecom(h) => {
                let rid = target.req_id.as_deref().unwrap_or_default();
                h.stream_finish(rid, &target.id, final_content).await
            }
            Self::Dingtalk(api) => {
                api.stream_text(&target.id, final_content, true).await?;
                api.finish_card(&target.id, final_content, "3").await
            }
        }
    }
}

/// `ask_user` 的送达结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskSent {
    /// 单独发了一张带按钮的卡（飞书 / 企微）。
    Card,
    /// 没有按钮卡 ⇒ 问题 + 选项并进流式卡正文（钉钉）。
    Inline,
}

/// 一条流式输出的落点。
#[derive(Debug, Clone)]
pub struct StreamTarget {
    /// 飞书 = 卡片实体 id（`card_id`）；企微 = 流式消息 id（`stream.id`）。
    pub id: String,
    /// 飞书卡片里那个 markdown 元素的 `element_id`（流式更新指着它）。企微用不到。
    pub element_id: String,
    /// 这条流的硬上限：企微单条流约 5.5 分钟，到点必须 `finish` 收尾；
    /// 飞书没有这个限制（卡片实体活 14 天）⇒ `None`。
    pub max_age: Option<Duration>,
    /// 企微的流式帧挂在**触发回调的 req_id** 上（后续更新都复用它）；飞书 `None`。
    pub req_id: Option<String>,
    /// 单帧 / 单条流的文本上限（字符数）。`None` = 用 `stream::PUSH_MAX_CHARS`。
    /// 钉钉 AI 卡累计 10K，单独收在 9000。
    pub max_chars: Option<usize>,
}

/// 占位卡上那句话 —— agent 还没开口时群成员看到的。
pub const STREAM_PLACEHOLDER: &str = "正在思考…";

/// 飞书流式卡片里那个 markdown 元素的 id（自己起的，卡片内唯一）。
pub const STREAM_ELEMENT_ID: &str = "md_body";

/// 企微单条流式消息的硬上限。官方文档写的是 5.5 分钟，留点余量到 5 分钟就收尾。
pub const STREAM_MAX_AGE: Duration = Duration::from_secs(300);
