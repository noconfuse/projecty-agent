//! 钉钉 OpenAPI 薄封装：access token + Stream 接入点 + 群消息 / AI 互动卡。
//!
//! 文档对照（2026-10-26 核对）：
//! - token：POST `/v1.0/oauth2/accessToken`（body `appKey` / `appSecret`）
//! - Stream 接入点：POST `/v1.0/gateway/connections/open`
//! - 发群消息：POST `/v1.0/robot/groupMessages/send`
//! - 建 AI 卡：POST `/v1.0/card/instances`
//! - 投放到群：POST `/v1.0/card/instances/deliver`
//! - 流式更新：PUT `/v1.0/card/streaming`
//! - 更新卡片状态：PUT `/v1.0/card/instances`
//!
//! ⚠️ 钉钉机器人**没有群历史 / 群列表**接口，这里不提供（上层返回空）。
//! ⚠️ 群消息 / 卡片都用 `x-acs-dingtalk-access-token`，不是 query 参数。

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::config::DingtalkConfig;
use crate::im::token::TokenCache;

/// 官方域名。
pub const API_BASE: &str = "https://api.dingtalk.com";

/// AI 互动卡模板 —— 钉钉官方「AI 卡片」默认模板（connector 同款）。
const AI_CARD_TEMPLATE_ID: &str = "02fcf2f4-5e02-4a85-b672-46d1f715543e.schema";
/// 流式正文在模板里的字段名。
pub(crate) const STREAM_KEY: &str = "msgContent";
/// 卡片模板的响应式布局开关（官方 connector 同款）。
const CARD_CONFIG: &str = r#"{"autoLayout":true}"#;

/// token 的缓存与到期全在 `crate::im::token`（跟飞书一份）；这里只管钉钉那张响应怎么读。

#[derive(Clone)]
pub struct DingtalkApi {
    inner: Arc<Inner>,
}

struct Inner {
    http: reqwest::Client,
    client_id: String,
    client_secret: String,
    robot_code: String,
    token: TokenCache,
}

/// Stream 接入点。
#[derive(Debug, Clone)]
pub struct Gateway {
    pub endpoint: String,
    pub ticket: String,
}

impl DingtalkApi {
    pub fn new(cfg: &DingtalkConfig) -> Self {
        let client_id = cfg.client_id.trim().to_owned();
        let robot_code = crate::config::filled(cfg.robot_code.as_deref())
            .unwrap_or(&client_id)
            .to_owned();
        Self {
            inner: Arc::new(Inner {
                http: reqwest::Client::builder()
                    .timeout(Duration::from_secs(30))
                    .build()
                    .expect("建 reqwest client 失败"),
                client_id,
                client_secret: cfg.client_secret.trim().to_owned(),
                robot_code,
                token: TokenCache::new(),
            }),
        }
    }

    /// 拿 access token：命中缓存直接给，快过期 / 没有就现取并缓存（规矩在 `im::token`）。
    pub async fn access_token(&self) -> Result<String> {
        let inner = self.inner.clone();
        self.inner
            .token
            .get_or(move || {
                let inner = inner.clone();
                async move { request_token(&inner).await }
            })
            .await
    }

    /// 打开 Stream 接入点：返回长连接地址 + ticket。
    pub async fn open_connection(&self) -> Result<Gateway> {
        let token = self.access_token().await?;
        let resp = self
            .inner
            .http
            .post(format!("{API_BASE}/v1.0/gateway/connections/open"))
            .header("x-acs-dingtalk-access-token", token)
            .json(&json!({
                "clientId": self.inner.client_id,
                "clientSecret": self.inner.client_secret,
                "subscriptions": [
                    { "topic": "/v1.0/im/bot/messages/get", "type": "CALLBACK" },
                    { "topic": "/v1.0/card/instances/callback", "type": "CALLBACK" }
                ],
                "ua": "projecty-agentd/0.1",
                "localIp": "127.0.0.1",
            }))
            .send()
            .await
            .context("请求钉钉 Stream 接入点失败（网络层）")?;
        let status = resp.status();
        let text = resp.text().await.context("读钉钉 Stream 接入点响应失败")?;
        if !status.is_success() {
            bail!("钉钉 Stream 接入点 HTTP {status}：{}", snippet(&text));
        }
        let v: Value =
            serde_json::from_str(&text).context("钉钉 Stream 接入点响应不是合法 JSON")?;
        let endpoint = v
            .get("endpoint")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .context("钉钉 Stream 接入点响应里没有 endpoint")?
            .to_owned();
        let ticket = v
            .get("ticket")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .context("钉钉 Stream 接入点响应里没有 ticket")?
            .to_owned();
        Ok(Gateway { endpoint, ticket })
    }

    /// 调一个需要 access token 的 OpenAPI。
    async fn call(&self, method: reqwest::Method, path: &str, body: Value) -> Result<Value> {
        let token = self.access_token().await?;
        let resp = self
            .inner
            .http
            .request(method, format!("{API_BASE}{path}"))
            .header("x-acs-dingtalk-access-token", token)
            .json(&body)
            .send()
            .await
            .with_context(|| format!("请求钉钉 {path} 失败（网络层）"))?;
        let status = resp.status();
        let text = resp.text().await.context("读钉钉响应失败")?;
        if !status.is_success() {
            bail!("钉钉 {path} HTTP {status}：{}", snippet(&text));
        }
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text).with_context(|| format!("钉钉 {path} 响应不是合法 JSON"))
    }

    /// 发一条 markdown 群消息。
    pub async fn send_markdown(&self, chat_id: &str, title: &str, text: &str) -> Result<()> {
        // 群消息 msgParam 上限 15000 字节；中文三字节，按 4000 字符保守截尾。
        let text = crate::im::stream::tail_keep_n(text.to_owned(), 4000);
        self.call(
            reqwest::Method::POST,
            "/v1.0/robot/groupMessages/send",
            json!({
                "robotCode": self.inner.robot_code,
                "openConversationId": chat_id,
                "msgKey": "sampleMarkdown",
                "msgParam": json!({
                    "title": title.chars().take(32).collect::<String>(),
                    "text": text,
                }).to_string(),
            }),
        )
        .await?;
        Ok(())
    }

    /// 发纯文本（钉钉没有单独的 text msgKey 语义差异，统一走 markdown）。
    pub async fn send_text(&self, chat_id: &str, text: &str) -> Result<()> {
        self.send_markdown(chat_id, "Projecty Agent", text).await
    }

    /// 单聊发一条 markdown（`userId` = 对方 staffId）。
    pub async fn send_o2o(&self, user_id: &str, text: &str) -> Result<()> {
        let text = crate::im::stream::tail_keep_n(text.to_owned(), 4000);
        self.call(
            reqwest::Method::POST,
            "/v1.0/robot/oToMessages/batchSend",
            json!({
                "robotCode": self.inner.robot_code,
                "userIds": [user_id],
                "msgKey": "sampleMarkdown",
                "msgParam": json!({
                    "title": "Projecty Agent",
                    "text": text,
                }).to_string(),
            }),
        )
        .await?;
        Ok(())
    }

    /// 建一张 AI 互动卡并投放到群里，返回 `outTrackId`。
    pub async fn create_stream_card(&self, chat_id: &str, initial: &str) -> Result<String> {
        let out_track_id = format!(
            "proj-{}-{}",
            chrono::Utc::now().timestamp_millis(),
            uuid::Uuid::new_v4().simple()
        );
        let card_param_map = json!({
            // 1 = 处理中；第一帧流式更新会自动切到 2 = 输入中。
            "flowStatus": "1",
            "msgContent": initial,
            "staticMsgContent": "",
            "sys_full_json_obj": json!({"order": [STREAM_KEY]}).to_string(),
            "config": CARD_CONFIG,
        });
        self.call(
            reqwest::Method::POST,
            "/v1.0/card/instances",
            json!({
                "cardTemplateId": AI_CARD_TEMPLATE_ID,
                "outTrackId": out_track_id,
                "cardData": { "cardParamMap": card_param_map },
                "callbackType": "STREAM",
                "imGroupOpenSpaceModel": { "supportForward": true },
                "imRobotOpenSpaceModel": { "supportForward": true },
            }),
        )
        .await?;

        self.call(
            reqwest::Method::POST,
            "/v1.0/card/instances/deliver",
            json!({
                "outTrackId": out_track_id,
                "userIdType": 1,
                "openSpaceId": format!("dtv1.card//IM_GROUP.{chat_id}"),
                "imGroupOpenDeliverModel": {
                    "robotCode": self.inner.robot_code,
                },
            }),
        )
        .await?;
        Ok(out_track_id)
    }

    /// 推**全量**文本到 AI 卡。单帧 / 总量上限由调用方截。
    pub async fn stream_text(
        &self,
        out_track_id: &str,
        content: &str,
        finalize: bool,
    ) -> Result<()> {
        // 钉钉 AI 卡的 markdown 渲染器不认普通 `\n` 换行，得转成 `<br>`
        // （官方 connector 同款处理）；未定稿帧去掉尾部空行，避免 `<br>` 闪烁。
        let normalized = normalize_for_card(content);
        let content = if finalize {
            normalized
        } else {
            normalized.trim_end_matches('\n').to_owned()
        };
        self.call(
            reqwest::Method::PUT,
            "/v1.0/card/streaming",
            json!({
                "outTrackId": out_track_id,
                "guid": uuid::Uuid::new_v4().simple().to_string(),
                "key": STREAM_KEY,
                "content": content,
                "isFull": true,
                "isFinalize": finalize,
                "isError": false,
            }),
        )
        .await?;
        Ok(())
    }

    /// 把卡片状态改成「输入中 / 已完成」，并落最终正文。
    pub async fn finish_card(
        &self,
        out_track_id: &str,
        content: &str,
        flow_status: &str,
    ) -> Result<()> {
        let content = normalize_for_card(content);
        self.call(
            reqwest::Method::PUT,
            "/v1.0/card/instances",
            json!({
                "outTrackId": out_track_id,
                "cardData": {
                    "cardParamMap": {
                        "flowStatus": flow_status,
                        "msgContent": content,
                        "staticMsgContent": "",
                        "sys_full_json_obj": json!({"order": [STREAM_KEY]}).to_string(),
                        "config": CARD_CONFIG,
                    }
                },
                "cardUpdateOptions": {
                    "updateCardDataByKey": true,
                    "updatePrivateDataByKey": true,
                },
            }),
        )
        .await?;
        Ok(())
    }
}

/// 真去钉钉取一发 access token：返回 `(token, 有效期秒)`，缓存与到期由 `im::token` 管。
async fn request_token(inner: &Inner) -> Result<(String, i64)> {
    #[derive(serde::Deserialize)]
    struct Resp {
        #[serde(rename = "accessToken")]
        access_token: Option<String>,
        #[serde(rename = "expireIn")]
        expire_in: Option<i64>,
    }
    let resp = inner
        .http
        .post(format!("{API_BASE}/v1.0/oauth2/accessToken"))
        .json(&json!({
            "appKey": inner.client_id,
            "appSecret": inner.client_secret,
        }))
        .send()
        .await
        .context("请求钉钉 access token 失败（网络层）")?;
    let status = resp.status();
    let text = resp.text().await.context("读钉钉 token 响应失败")?;
    if !status.is_success() {
        bail!("钉钉 token 接口 HTTP {status}：{}", snippet(&text));
    }
    let parsed: Resp = serde_json::from_str(&text).context("钉钉 token 响应不是合法 JSON")?;
    let token = parsed
        .access_token
        .filter(|s| !s.is_empty())
        .context("钉钉 token 响应里没有 accessToken")?;
    Ok((token, parsed.expire_in.unwrap_or(7200)))
}

/// AI 卡 markdown 预处理：补表格空行 + 单换行转 `<br>`。
///
/// 钉钉 AI 卡渲染器对普通文本不认 `\n`，只认 `<br>`；但列表 / 表格 / 标题 /
/// 代码块这些块级语法仍要靠 `\n` 分隔。官方 connector 也是这么处理的。
fn normalize_for_card(content: &str) -> String {
    let content = ensure_table_blank_lines(content);
    let lines: Vec<&str> = content.split('\n').collect();
    let mut out = String::with_capacity(content.len() + content.len() / 8);
    let mut in_code = false;
    for (i, line) in lines.iter().enumerate() {
        let fence = is_fence(line);
        let next_in_code = if fence { !in_code } else { in_code };
        out.push_str(line);
        if let Some(next) = lines.get(i + 1) {
            let keep = next_in_code
                || line.is_empty()
                || next.is_empty()
                || fence
                || is_fence(next)
                || line_kind(line) != line_kind(next)
                || line_kind(line) != LineKind::Para;
            out.push_str(if keep { "\n" } else { "<br>" });
        }
        in_code = next_in_code;
    }
    out
}

fn is_fence(line: &str) -> bool {
    line.trim_start().starts_with("```")
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum LineKind {
    Para,
    List,
    Table,
    Heading,
    Rule,
    Quote,
}

fn line_kind(line: &str) -> LineKind {
    let t = line.trim_start();
    if t.starts_with('|') {
        return LineKind::Table;
    }
    if t.starts_with('>') {
        return LineKind::Quote;
    }
    if t.starts_with('#') {
        return LineKind::Heading;
    }
    if is_rule(t) {
        return LineKind::Rule;
    }
    if t.starts_with("- ") || t.starts_with("* ") || t.starts_with("+ ") || ordered_list(t) {
        return LineKind::List;
    }
    LineKind::Para
}

fn ordered_list(t: &str) -> bool {
    let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 {
        return false;
    }
    let rest = &t[digits..];
    rest.starts_with(". ") || rest.starts_with(") ")
}

fn is_rule(t: &str) -> bool {
    let compact: String = t.chars().filter(|c| !c.is_whitespace()).collect();
    compact.len() >= 3
        && (compact.chars().all(|c| c == '-')
            || compact.chars().all(|c| c == '*')
            || compact.chars().all(|c| c == '_'))
}

/// 表格表头前缺空行时补一行；否则钉钉会把表格渲染成普通文本。
fn ensure_table_blank_lines(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut out: Vec<&str> = Vec::with_capacity(lines.len() + 4);
    for (i, line) in lines.iter().enumerate() {
        let next = lines.get(i + 1).copied().unwrap_or("");
        if is_table_row(line)
            && is_table_divider(next)
            && i > 0
            && !lines[i - 1].trim().is_empty()
            && !is_table_row(lines[i - 1])
        {
            out.push("");
        }
        out.push(line);
    }
    out.join("\n")
}

fn is_table_row(line: &str) -> bool {
    !line.trim().is_empty() && line.contains('|')
}

fn is_table_divider(line: &str) -> bool {
    let t = line.trim();
    t.contains('|')
        && t.chars().any(|c| c == '-')
        && t.chars()
            .all(|c| c == '|' || c == '-' || c == ':' || c.is_whitespace())
}

/// 错误里带上平台响应体，方便直接看出「哪条权限没开」（最多 500 字）。
///
/// ⚠️ 实现只有一份（[`crate::text::clip`]）。
fn snippet(s: &str) -> String {
    crate::text::clip(s, 500)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_text_uses_br_for_plain_line_breaks() {
        assert_eq!(normalize_for_card("第一行\n第二行"), "第一行<br>第二行");
        assert_eq!(
            normalize_for_card("第一段\n\n第二段"),
            "第一段\n\n第二段",
            "段落分隔保留空行"
        );
    }

    #[test]
    fn card_text_keeps_block_markdown_line_breaks() {
        assert_eq!(
            normalize_for_card("- 甲\n- 乙\n\n正文"),
            "- 甲\n- 乙\n\n正文"
        );
        assert_eq!(
            normalize_for_card("```rust\nlet a = 1;\nlet b = 2;\n```"),
            "```rust\nlet a = 1;\nlet b = 2;\n```",
            "代码块内不转换"
        );
    }

    #[test]
    fn card_text_inserts_blank_line_before_table_header() {
        let got = normalize_for_card("前言\n| 列 | 值 |\n| --- | --- |\n| a | 1 |\n后文");
        assert!(
            got.starts_with("前言\n\n| 列 | 值 |"),
            "表头前要有空行：{got:?}"
        );
        assert!(got.ends_with("后文"), "表格后的正文不能被吞：{got:?}");
    }

    #[test]
    fn card_normalization_is_idempotent() {
        let once = normalize_for_card("甲\n乙\n\n- 一\n- 二");
        assert_eq!(normalize_for_card(&once), once);
    }
}
