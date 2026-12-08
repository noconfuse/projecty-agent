//! 飞书 OpenAPI 薄封装：`tenant_access_token` 管理 + 发消息 / 回复 / 拉群历史 / 群列表 / 发卡片 / 更新卡片。
//!
//! 统一信封 `{code, msg, data}`：`code != 0` 即错，报错直接把飞书的 `msg` 带上来
//! （「人话错误」的第一手来源，别吞）。
//!
//! 文档对照：
//! - token：POST `/open-apis/auth/v3/tenant_access_token/internal`（有效期约 2h，提前 5 分钟刷新）
//! - 发消息：POST `/open-apis/im/v1/messages?receive_id_type=chat_id`
//! - 回复：POST `/open-apis/im/v1/messages/{message_id}/reply`
//! - 拉历史：GET `/open-apis/im/v1/messages?container_id_type=chat&container_id=…`
//!   （需 `im:message.group_msg` 权限且机器人在群内）
//! - 更新卡片：PATCH `/open-apis/im/v1/messages/{message_id}`
//! - 群列表：GET `/open-apis/im/v1/chats`（需 `im:chat:readonly`，免审 —— 设置弹窗群下拉用它）
//! - **流式卡片**（CardKit v1，群机器人的 agent 输出走这条，需 `cardkit:card:write`）：
//!   - 建实体：POST `/open-apis/cardkit/v1/cards`（body = `{type:"card_json", data:"<转义的卡片 JSON>"}`）
//!   - 发进群：POST `/open-apis/im/v1/messages?receive_id_type=chat_id`
//!     （`msg_type:"interactive"`，content = `{"type":"card","data":{"card_id":…}}`）
//!   - 推文本：PUT `/open-apis/cardkit/v1/cards/{card_id}/elements/{element_id}/content`
//!     （body = `{content:"<全量文本>", sequence:<严格递增>}`）
//!   - 收尾：PATCH `/open-apis/cardkit/v1/cards/{card_id}/settings`
//!     （`{"settings":"{\"streaming_mode\":false}"}`）

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::config::FeishuConfig;
use crate::im::token::TokenCache;
use crate::json;

/// 流式卡片里那个 markdown 元素的 `element_id` —— 推文本时指着它。
/// （跟 `im::handle::STREAM_ELEMENT_ID` 同一个值；两边都 import 会成环，各写一份。）
pub(crate) const STREAM_ELEMENT_ID: &str = "md_body";

/// 官方域名；私有化部署用配置里的 `host` 覆盖。
/// （`pub`：长连接 ws.rs 换 wss 地址也要拿它当默认。）
pub const DEFAULT_HOST: &str = "https://open.feishu.cn";

/// token 的缓存与到期全在 `crate::im::token`（跟钉钉一份）；这里只管飞书那张响应怎么读。

/// 飞书 OpenAPI client。克隆它 = 共享同一份 token 缓存（`Arc`）。
#[derive(Clone)]
pub struct FeishuApi {
    inner: Arc<Inner>,
}

struct Inner {
    http: reqwest::Client,
    host: String,
    app_id: String,
    app_secret: String,
    token: TokenCache,
}

/// `bot/v3/info` 里要用的两个字段。
#[derive(Debug, Clone)]
pub struct BotInfo {
    pub open_id: String,
    pub app_name: String,
}

/// 一条群消息 —— 摘要链路（T3）的输入。只留「说人话」需要的字段。
#[derive(Debug, Clone)]
pub struct ChatMessage {
    /// 发送者 open_id；机器人发的（`sender_type == "app"`）是应用 id。
    pub sender_id: String,
    pub sender_type: String,
    /// 尽力提取的纯文本：text 类型取正文，其它类型给 `[图片]` 这类占位。
    pub text: String,
    pub create_time_ms: i64,
}

/// 机器人所在的一个群 —— 设置弹窗「群绑定」下拉的一项。
#[derive(Debug, Clone)]
pub struct ChatInfo {
    pub chat_id: String,
    /// 群名（飞书允许空名，界面显示时回落 chat_id）。
    pub name: String,
}

impl FeishuApi {
    pub fn new(cfg: &FeishuConfig) -> Self {
        let host = crate::config::filled(cfg.host.as_deref())
            .unwrap_or(DEFAULT_HOST)
            .trim_end_matches('/')
            .to_owned();
        Self {
            inner: Arc::new(Inner {
                http: reqwest::Client::builder()
                    .timeout(Duration::from_secs(30))
                    .build()
                    .expect("建 reqwest client 失败"),
                host,
                app_id: cfg.app_id.trim().to_owned(),
                app_secret: cfg.app_secret.trim().to_owned(),
                token: TokenCache::new(),
            }),
        }
    }

    /// 拿 tenant_access_token：命中缓存直接给，快过期 / 没有就现取并缓存（规矩在 `im::token`）。
    pub async fn tenant_token(&self) -> Result<String> {
        let inner = self.inner.clone();
        self.inner
            .token
            .get_or(move || {
                let inner = inner.clone();
                async move { request_token(&inner).await }
            })
            .await
    }

    /// 统一信封处理：`code != 0` ⇒ 错，把飞书的 msg 原样带上。
    /// 返回**整个响应体** —— `bot/v3/info` 这类异类的负载在顶层 `bot` 字段，没有 `data`。
    async fn call_checked(req: reqwest::RequestBuilder) -> Result<Value> {
        let resp = req.send().await.context("请求飞书失败（网络层）")?;
        let status = resp.status();
        let v: Value = resp
            .json()
            .await
            .with_context(|| format!("解析飞书响应失败（HTTP {status}）"))?;
        let code = json::int(&v, "code", -1);
        if code != 0 {
            let msg = v.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
            // 230027 = 缺权限：msg 里写明缺哪个 scope，翻成能照着做的指引 ——
            // 别让用户对着英文报错猜。「开通后要发版才生效」是最容易被漏掉的一步。
            if code == 230027 {
                match missing_scope_of(msg) {
                    Some(s) => {
                        bail!("机器人缺权限 {s}：到飞书开放平台 → 权限管理开通它，发布新版本后重试")
                    }
                    None => {
                        bail!("机器人缺权限（飞书没写明缺哪个）：到开放平台的权限管理核对后重试")
                    }
                }
            }
            bail!("飞书 API 报错：{msg}（code {code}）");
        }
        Ok(v)
    }

    /// 常规 `{code, msg, data}` 信封：只返回 `data`。
    async fn call(req: reqwest::RequestBuilder) -> Result<Value> {
        Ok(Self::call_checked(req)
            .await?
            .get("data")
            .cloned()
            .unwrap_or(Value::Null))
    }

    async fn authed(&self, method: reqwest::Method, path: &str) -> Result<reqwest::RequestBuilder> {
        let token = self.tenant_token().await?;
        Ok(self
            .inner
            .http
            .request(method, format!("{}{path}", self.inner.host))
            .bearer_auth(token))
    }

    /// 从「发消息 / 回复」的响应里取 message_id（卡片更新、群回复都要拿它指代那条消息）。
    fn message_id_of(data: &Value) -> Result<String> {
        data.get("message_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .context("响应里没有 message_id")
    }

    /// 查机器人自己的信息 —— 长连接要用 `open_id` 在 @列表里认自己；
    /// `app_name` 纯粹是给人看的（设置弹窗状态行显示「在线 · 机器人 xx」）。
    pub async fn bot_info(&self) -> Result<BotInfo> {
        // ⚠️ 这个接口的响应是 `{code, msg, bot:{...}}` —— 负载在顶层 `bot`，
        //    没有 `data` 信封，必须走 `call_checked` 拿整个响应体。
        let v = Self::call_checked(
            self.authed(reqwest::Method::GET, "/open-apis/bot/v3/info")
                .await?,
        )
        .await?;
        let bot = v.get("bot").cloned().unwrap_or(Value::Null);
        let open_id = bot
            .get("open_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .context("bot/v3/info 响应里没有 open_id")?
            .to_owned();
        let app_name = json::text(&bot, "app_name").to_owned();
        Ok(BotInfo { open_id, app_name })
    }

    /// 回复指定消息（线程式气泡，比再发一条更不打断群聊）。返回新消息的 message_id。
    pub async fn reply_text(&self, message_id: &str, text: &str) -> Result<String> {
        let data = Self::call(
            self.authed(
                reqwest::Method::POST,
                &format!("/open-apis/im/v1/messages/{message_id}/reply"),
            )
            .await?
            .json(&json!({
                "msg_type": "text",
                "content": json!({"text": text}).to_string(),
            })),
        )
        .await?;
        Self::message_id_of(&data)
    }

    /// 主动发一条纯文本到群里（不 reply）。返回 message_id。
    ///
    /// 跟 `reply_text` 的差别：不挂在任何线程下，就是「机器人在群里说了一句话」。
    /// 群机器人 @ 即会话之后，agent 的输出主要通过它（或流式卡）回群。
    pub async fn send_text(&self, chat_id: &str, text: &str) -> Result<String> {
        let data = Self::call(
            self.authed(
                reqwest::Method::POST,
                "/open-apis/im/v1/messages?receive_id_type=chat_id",
            )
            .await?
            .json(&json!({
                "receive_id": chat_id,
                "msg_type": "text",
                "content": json!({"text": text}).to_string(),
            })),
        )
        .await?;
        Self::message_id_of(&data)
    }

    /// 发一张交互卡片（`card` 是完整的卡片 JSON）。返回 message_id。
    pub async fn send_card(&self, chat_id: &str, card: &Value) -> Result<String> {
        let data = Self::call(
            self.authed(
                reqwest::Method::POST,
                "/open-apis/im/v1/messages?receive_id_type=chat_id",
            )
            .await?
            .json(&json!({
                "receive_id": chat_id,
                "msg_type": "interactive",
                "content": card.to_string(),
            })),
        )
        .await?;
        Self::message_id_of(&data)
    }

    /// **更新**一张已经发出去的卡片（`PATCH /im/v1/messages/:message_id`）。
    ///
    /// 卡片回调之后把那张卡换成「✅ 已选」用。飞书长连接**没有**「更新卡片」的回帧通道
    /// （企微有 `aibot_respond_update_msg`），只能走这条 REST。
    ///
    /// ⚠️ 更新**前后**两张卡都必须在 `config` 里写 `"update_multi": true`，否则接口直接拒
    ///    （见 `bot::build_ask_card` / `bot::build_answered_card`）。
    /// ⚠️ 只能改 14 天内、应用自己发的、没撤回的卡片；单条消息 5 QPS、卡片 ≤ 30KB。
    pub async fn update_card(&self, message_id: &str, card: &Value) -> Result<()> {
        Self::call(
            self.authed(
                reqwest::Method::PATCH,
                &format!("/open-apis/im/v1/messages/{message_id}"),
            )
            .await?
            .json(&json!({ "content": card.to_string() })),
        )
        .await?;
        Ok(())
    }

    /// 拉群历史（按创建时间**升序**，最多 `page_size` 条；上限 50）。
    ///
    /// ⚠️ 需要 `im:message.group_msg` 权限且机器人在群内，缺哪个飞书都在 msg 里写明。
    /// 拉这个群**最近**的 `page_size` 条消息，**按时间升序**返回（老的在前）。
    ///
    /// ⚠️⚠️ 必须 `ByCreateTimeDesc`：飞书这个接口默认按创建时间**升序**、从群里**最早**的
    /// 消息开始分页，而我们只取第一页、不翻页 —— 写成 Asc 就永远是「几个月前那批」。
    /// 2026-10-22 用户实测踩到：刚在群里发的任务完全读不到，摘要里全是 6 月的已删除占位，
    /// 模型据此得出「群消息均已过期，无实质内容」。
    ///
    /// 拿到 Desc（新 → 老）之后再 `reverse()` 回升序 —— 调用方 `transcript_of` 里
    /// 「从最新往前收、装不下丢最老的」那套逻辑是按升序写的，别去动它。
    pub async fn history(&self, chat_id: &str, page_size: u32) -> Result<Vec<ChatMessage>> {
        let size = page_size.clamp(1, 50).to_string();
        let data = Self::call(
            self.authed(reqwest::Method::GET, "/open-apis/im/v1/messages")
                .await?
                .query(&[
                    ("container_id_type", "chat"),
                    ("container_id", chat_id),
                    ("sort_type", "ByCreateTimeDesc"),
                    ("page_size", size.as_str()),
                ]),
        )
        .await?;
        let items = data
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut out: Vec<ChatMessage> = items.iter().filter_map(parse_message).collect();
        out.reverse();
        Ok(out)
    }

    // ───────────────────────── 流式卡片（CardKit v1） ─────────────────────────
    //
    // 群机器人「@ 即会话」之后 agent 的输出全靠它回群：先建一张占位卡实体、
    // 发进群，然后每攒一段就把**全量文本**推上去（飞书自己算 diff、做打字机），
    // 跑完关掉 `streaming_mode` 定稿。字段口径见飞书开放平台
    // 「流式更新文本」/「更新卡片设置」两篇（2026-10-23 核对）。

    /// 卡片 JSON 2.0 的流式占位卡：一个 markdown 元素 + `streaming_mode`。
    ///
    /// ⚠️ `schema` 必须是 `"2.0"`（CardKit 只认 2.0）；`update_multi` 不能是 `false`；
    /// ⚠️ 元素必须放 `body.elements` 下（放顶层会 `parse card json error`）。
    fn streaming_card_json(title: &str, initial: &str, element_id: &str) -> Value {
        json!({
            "schema": "2.0",
            "header": { "title": { "tag": "plain_text", "content": title } },
            "config": {
                "streaming_mode": true,
                "update_multi": true,
                "summary": { "content": "" },
            },
            "body": {
                "elements": [
                    { "tag": "markdown", "element_id": element_id, "content": initial }
                ]
            }
        })
    }

    /// 建一张流式卡片实体，返回 `card_id`。
    ///
    /// ⚠️ 一个 `card_id` **只能发一次**，有效期 14 天 —— 所以建和发必须紧挨着，
    ///    别把建出来的 id 存起来复用。
    pub async fn create_streaming_card(&self, title: &str, initial: &str) -> Result<String> {
        let data = Self::call(
            self.authed(reqwest::Method::POST, "/open-apis/cardkit/v1/cards")
                .await?
                .json(&json!({
                    "type": "card_json",
                    // `data` 要的是**转义后的字符串**，不是嵌套对象。
                    "data": Self::streaming_card_json(title, initial, STREAM_ELEMENT_ID)
                        .to_string(),
                })),
        )
        .await?;
        data.get("card_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .context("飞书没返回 card_id")
    }

    /// 把卡片实体发进群（一个 `card_id` 只能成功一次）。
    pub async fn send_card_entity(&self, chat_id: &str, card_id: &str) -> Result<()> {
        Self::call(
            self.authed(
                reqwest::Method::POST,
                "/open-apis/im/v1/messages?receive_id_type=chat_id",
            )
            .await?
            .json(&json!({
                "receive_id": chat_id,
                "msg_type": "interactive",
                "content": json!({"type": "card", "data": {"card_id": card_id}}).to_string(),
            })),
        )
        .await?;
        Ok(())
    }

    /// 流式推**全量**文本（`sequence` 必须严格递增，飞书靠它保证时序）。
    ///
    /// 新文本是旧文本的前缀时客户端做打字机追加；前缀不同就整篇上屏。
    /// 单次上限 10 万字符、卡片整体 30KB —— agent 输出超长时由调用方截。
    pub async fn update_streaming_text(
        &self,
        card_id: &str,
        element_id: &str,
        content: &str,
        sequence: u32,
    ) -> Result<()> {
        Self::call(
            self.authed(
                reqwest::Method::PUT,
                &format!("/open-apis/cardkit/v1/cards/{card_id}/elements/{element_id}/content"),
            )
            .await?
            .json(&json!({
                "content": content,
                "sequence": sequence.max(1),
            })),
        )
        .await?;
        Ok(())
    }

    /// 收尾：关掉打字机效果（不调的话卡片一直显示「正在输入」的视觉提示）。
    ///
    /// ⚠️ `sequence` 是**必填**（跟流式帧共用一个版本号空间，得比上一次大）。
    ///    2026-10-26 实测漏了它 ⇒ `99992402 field validation failed`
    ///    （`field_violations: sequence is required`），卡片永远收不了尾。
    pub async fn close_streaming_card(&self, card_id: &str, sequence: u32) -> Result<()> {
        Self::call(
            self.authed(
                reqwest::Method::PATCH,
                &format!("/open-apis/cardkit/v1/cards/{card_id}/settings"),
            )
            .await?
            .json(&json!({
                // `settings` 又是**转义后的字符串**（跟建卡时一个套路）。
                "settings": json!({"streaming_mode": false}).to_string(),
                "sequence": sequence.max(1),
            })),
        )
        .await?;
        Ok(())
    }
    /// 机器人所在的群列表（设置弹窗「群绑定」chat_id 下拉的数据源）。
    ///
    /// 需要 `im:chat:readonly` 权限（免审）。一页 100 个 —— 自建应用的机器人进的群
    /// 到不了这个数，不翻页。解析不动的项丢掉，宁少勿错。
    pub async fn list_chats(&self) -> Result<Vec<ChatInfo>> {
        let data = Self::call(
            self.authed(reqwest::Method::GET, "/open-apis/im/v1/chats")
                .await?
                .query(&[("page_size", "100")]),
        )
        .await?;
        let items = data
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(items
            .iter()
            .filter_map(|v| {
                let chat_id = json::opt_text(v, "chat_id")?.to_owned();
                let name = json::text(v, "name").to_owned();
                Some(ChatInfo { chat_id, name })
            })
            .collect())
    }
}

/// 真去飞书取一发 tenant_access_token：返回 `(token, 有效期秒)`，
/// 缓存与到期由 `im::token` 管（跟钉钉同一套规矩）。
async fn request_token(inner: &Inner) -> Result<(String, i64)> {
    #[derive(serde::Deserialize)]
    struct Resp {
        code: i64,
        msg: String,
        tenant_access_token: Option<String>,
        expire: Option<i64>,
    }
    let resp: Resp = inner
        .http
        .post(format!(
            "{}/open-apis/auth/v3/tenant_access_token/internal",
            inner.host
        ))
        .json(&json!({"app_id": inner.app_id, "app_secret": inner.app_secret}))
        .send()
        .await
        .context("请求 tenant_access_token 失败（网络层）")?
        .json()
        .await
        .context("解析 tenant_access_token 响应失败")?;
    if resp.code != 0 {
        // app_id / app_secret 错是最常见的 —— msg 里飞书会写明，原样抛上去。
        bail!(
            "获取 tenant_access_token 失败：{}（code {}）",
            resp.msg,
            resp.code
        );
    }
    let value = resp
        .tenant_access_token
        .filter(|s| !s.is_empty())
        .context("响应里没有 tenant_access_token")?;
    Ok((value, resp.expire.unwrap_or(7200)))
}

/// 从 230027 的英文 msg（`Lack of necessary permissions, ext=need scope: xxx`）里抠 scope。
fn missing_scope_of(msg: &str) -> Option<&str> {
    msg.split("need scope:")
        .nth(1)?
        .trim()
        .split([',', ';', ' ', '，'])
        .next()
        .filter(|s| !s.is_empty())
}

/// 「已删除 / 超出保留期」的占位文案。飞书对这类消息**不一定**给 `deleted: true`，
/// 有时只在正文里留一句这个（两种都见过）—— 所以两条判据都要。
const PLACEHOLDER_MARKS: [&str; 3] = ["超出保留期", "已被删除", "消息已删除"];

/// 把飞书返回的一条 message 收成 [`ChatMessage`]。**没有实际内容的一律丢**：
/// 系统提示、已删除的占位、空正文、结构又变了的 —— 宁少勿错。
///
/// ⚠️ 为什么要在这儿丢而不是留给模型：占位消息被当成真实讨论喂进去，模型会一本正经地
/// 总结出「群内可见记录均为系统提示，无实质内容」（2026-10-22 用户实测）。
/// 少几条真消息只是摘要薄一点，多几条假消息会让整段摘要跑偏。
fn parse_message(v: &Value) -> Option<ChatMessage> {
    // ① 已删除：飞书的显式字段。
    if json::flag(v, "deleted", false) {
        return None;
    }
    let msg_type = json::text(v, "msg_type");
    // ② 系统提示（「xxx 加入群聊」）：content 是模板不是人话。没有 msg_type 的也当坏的丢。
    if msg_type.is_empty() || msg_type == "system" {
        return None;
    }
    let sender = v.get("sender").cloned().unwrap_or(Value::Null);
    let content = v
        .get("body")
        .and_then(|b| b.get("content"))
        .and_then(Value::as_str)
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .unwrap_or(Value::Null);
    let text = match msg_type {
        "text" => json::text(&content, "text").to_owned(),
        // 富文本 / 图片 / 文件这些 T3 摘要用不上细节，给个占位让模型知道「这有一条非文本」。
        other => format!("[{other}]"),
    };
    let text = text.trim();
    // ③ 空正文 / 只剩占位文案的，都是没内容的。
    if text.is_empty() || PLACEHOLDER_MARKS.iter().any(|m| text.contains(m)) {
        return None;
    }
    Some(ChatMessage {
        sender_id: json::text(&sender, "id").to_owned(),
        sender_type: json::text(&sender, "sender_type").to_owned(),
        text: text.to_owned(),
        create_time_ms: v
            .get("create_time")
            .and_then(Value::as_str)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0),
    })
}

#[cfg(test)]
mod tests {
    use super::{FeishuApi, STREAM_ELEMENT_ID, missing_scope_of, parse_message};
    use serde_json::json;

    /// 流式占位卡的 JSON 2.0 形状 —— 这三条是飞书**硬要求**，错一个整条流式就废：
    /// `schema` 必须是 2.0、元素必须在 `body.elements` 下、`update_multi` 不能是 false。
    #[test]
    fn streaming_card_json_is_the_shape_cardkit_demands() {
        let card = FeishuApi::streaming_card_json("Projecty Agent", "正在思考…", STREAM_ELEMENT_ID);
        assert_eq!(card["schema"], "2.0", "CardKit 只认 2.0");
        assert_eq!(
            card["config"]["streaming_mode"], true,
            "不开 streaming_mode 就没有打字机效果"
        );
        assert_ne!(
            card["config"]["update_multi"], false,
            "流式更新要求 update_multi 不为 false"
        );
        // 元素必须在 body.elements 下 —— 放顶层飞书直接 parse card json error。
        let elements = card["body"]["elements"].as_array().expect("body.elements");
        assert_eq!(elements.len(), 1, "占位卡就一个 markdown 元素");
        let el = &elements[0];
        assert_eq!(el["tag"], "markdown");
        assert_eq!(el["element_id"], STREAM_ELEMENT_ID, "推文本时指着它");
        assert_eq!(el["content"], "正在思考…");
        assert_eq!(card["header"]["title"]["content"], "Projecty Agent");
    }

    /// 一条飞书 `im/v1/messages` 里最普通的那种消息。
    fn msg(msg_type: &str, body: &str, sender_type: &str) -> serde_json::Value {
        json!({
            "msg_type": msg_type,
            "sender": { "id": "ou_a", "sender_type": sender_type },
            "create_time": "1729600000000",
            "body": { "content": body },
        })
    }

    #[test]
    fn text_message_is_parsed() {
        let m = msg(
            "text",
            r#"{"text":"今天能不能把摸鱼的任务汇报给我"}"#,
            "user",
        );
        let got = parse_message(&m).expect("正常文本不该被丢");
        assert_eq!(got.text, "今天能不能把摸鱼的任务汇报给我");
        assert_eq!(got.sender_id, "ou_a");
        assert_eq!(got.create_time_ms, 1_729_600_000_000);
    }

    #[test]
    fn non_text_gets_a_placeholder_so_the_model_knows_it_exists() {
        let got = parse_message(&msg("image", r#"{"image_key":"img_x"}"#, "user"))
            .expect("图片该留个占位");
        assert_eq!(got.text, "[image]");
    }

    #[test]
    fn deleted_messages_are_dropped() {
        let mut m = msg("text", r#"{"text":"老消息"}"#, "user");
        m["deleted"] = json!(true);
        assert!(parse_message(&m).is_none(), "deleted:true 的不该喂给模型");
    }

    #[test]
    fn expired_placeholder_text_is_dropped() {
        // 飞书对超出保留期的消息不一定置 deleted，只在正文里留一句占位。
        let m = msg("text", r#"{"text":"消息已超出保留期并被删除"}"#, "user");
        assert!(parse_message(&m).is_none(), "占位文案不该当讨论");
    }

    #[test]
    fn system_and_empty_messages_are_dropped() {
        assert!(
            parse_message(&msg("system", r#"{"template":"{from}加入了群聊"}"#, "user")).is_none()
        );
        assert!(parse_message(&msg("text", r#"{"text":"   "}"#, "user")).is_none());
        assert!(parse_message(&msg("", "{}", "user")).is_none());
    }

    #[test]
    fn missing_scope_is_picked_out_of_the_english_message() {
        assert_eq!(
            missing_scope_of("Lack of necessary permissions, ext=need scope: im:message.group_msg"),
            Some("im:message.group_msg")
        );
        // 后面还带尾巴的也别吞进去。
        assert_eq!(
            missing_scope_of(
                "Lack of necessary permissions, ext=need scope: im:chat:readonly, please grant"
            ),
            Some("im:chat:readonly")
        );
        assert_eq!(missing_scope_of("some other error"), None);
        assert_eq!(missing_scope_of("need scope:"), None);
    }
}
