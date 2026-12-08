//! 钉钉 **Stream Mode** 长连接：免公网回调和域名的收发通道。
//!
//! 协议（2026-10-26 核对官方文档 / connector 实现）：
//! 1. POST `/v1.0/gateway/connections/open` 换 `endpoint + ticket`；
//! 2. 连 `endpoint?ticket=…` WebSocket，服务端主动推回调帧；
//! 3. 每帧按 `headers.topic` 分流：`/v1.0/im/bot/messages/get`（@ / 单聊）、
//!    `/v1.0/card/instances/callback`（卡片按钮）、`ping`（心跳）；
//! 4. **每条 CALLBACK 都要回 ack**（同 messageId + topic），否则钉钉会重投；
//! 5. 服务端发 `disconnect` = 同 Client ID 在别处上线 —— 不自动重连（会互踢），
//!    报错挂起等配置热加载。
//!
//! ⚠️ 长连接不走系统代理（tokio-tungstenite 不带代理协商），跟飞书 / 企微同口径。

use std::future::Future;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

use crate::config::DingtalkConfig;
use crate::im::ImState;
use crate::im::reconnect;
use crate::json;

use super::api::DingtalkApi;

/// 客户端心跳：每 30 秒发一帧**协议级** `ping`（服务端必须回 `pong`）。
///
/// 钉钉自己也会推 `SYSTEM/ping`，但那是**服务端→客户端**的单向探活；它不发的时候
/// 我们这边就没有任何「对方还活着」的证据。半开连接（合盖、换网）在读上会永远挂着，
/// 以前就是死等 —— 没有读超时，也永远走不到重连（2026-10-29 审计）。
/// 30s 对齐企微的 `HEARTBEAT_EVERY`，压在两家的常规空闲断连阈值（约 60s）之下。
const PING_EVERY: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub enum WsEvent {
    Mention(MentionEvent),
    Card(CardEvent),
}

#[derive(Debug, Clone)]
pub struct MentionEvent {
    pub msgid: String,
    pub chat_id: String,
    /// 群名 —— 回调里的 `conversationTitle`。
    ///
    /// 官方字段表的原话是「群聊时才有的会话标题」，单聊时为空串。左栏「这是哪个群」
    /// 就靠它（`im::state::remember_chat_name` 落盘缓存）。
    /// ⚠️ 钉钉是三家**唯一**能在回调里白拿群名的：企微 `aibot_msg_callback` 只有 `chatid`，
    ///    飞书群消息事件也只有 `chat_id`（得另调 `im/v1/chats`）。
    pub chat_name: String,
    pub is_group: bool,
    pub from_userid: String,
    pub from_name: String,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct CardEvent {
    pub msgid: String,
    pub chat_id: String,
    /// 按钮业务数据（`{action,qid,choice}` JSON 字符串）。
    pub response_code: String,
}

/// ImState 的分键：带 `dingtalk:` 前缀（飞书裸 app_id / 企微 `wecom:`）。
pub fn state_key(client_id: &str) -> String {
    format!("dingtalk:{}", client_id.trim())
}

/// 跑 Stream 长连接 —— **永不返回**（断线内部重连；被踢则永久挂起）。
///
/// 「断开之后怎么办」（状态、日志、退避、被踢不重连）全在 [`reconnect::retry_after`]。
pub async fn run<F, Fut>(
    cfg: DingtalkConfig,
    api: DingtalkApi,
    state: &ImState,
    mut on_event: F,
) -> !
where
    F: FnMut(WsEvent) -> Fut,
    Fut: Future<Output = ()>,
{
    let key = state_key(&cfg.client_id);
    let mut backoff = reconnect::Backoff::new();
    loop {
        state.set_connecting(&key);
        let outcome = once(&api, state, &key, &mut on_event, &mut backoff).await;
        reconnect::retry_after(state, &key, "钉钉长连接", &mut backoff, outcome).await;
    }
}

async fn once<F, Fut>(
    api: &DingtalkApi,
    state: &ImState,
    key: &str,
    on_event: &mut F,
    backoff: &mut reconnect::Backoff,
) -> Result<()>
where
    F: FnMut(WsEvent) -> Fut,
    Fut: Future<Output = ()>,
{
    let gw = api
        .open_connection()
        .await
        .context("换 Stream 接入点失败")?;
    let mut url = reqwest::Url::parse(&gw.endpoint)
        .with_context(|| format!("钉钉返回的接入点不是合法 URL：{}", gw.endpoint))?;
    url.query_pairs_mut().append_pair("ticket", &gw.ticket);
    let (stream, _) = tokio_tungstenite::connect_async(url.as_str())
        .await
        .context("钉钉 Stream wss 握手失败")?;
    let (mut sink, mut stream) = stream.split();
    backoff.reset();
    state.set_online(key);
    tracing::info!(key, "钉钉 Stream 已上线");

    // 这么久一帧都没收到 ⇒ 连接已死，断开重连；倍数走三家统一口径。
    let idle = reconnect::idle_limit(PING_EVERY);
    pump(&mut sink, &mut stream, PING_EVERY, idle, on_event).await
}

/// 收帧 + 心跳 + 读超时。抽成独立函数只为一件事：单测能塞假流，不用真连钉钉。
async fn pump<S, R, F, Fut>(
    sink: &mut S,
    stream: &mut R,
    ping_every: Duration,
    idle_max: Duration,
    on_event: &mut F,
) -> Result<()>
where
    S: futures_util::Sink<Message, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
    R: futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
    F: FnMut(WsEvent) -> Fut,
    Fut: Future<Output = ()>,
{
    // 心跳两条腿：我们主动发协议级 ping；对端推的 `SYSTEM/ping` 照旧 ack。
    // 收到任何一帧都算「活着」—— 只看**收到**，发送成功不代表网络通（可能只是进了缓冲）。
    let mut ping = tokio::time::interval(ping_every);
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ping.tick().await; // interval 的第一次 tick 立刻返回，先吃掉，别一上线就 ping
    let mut last_rx = tokio::time::Instant::now();

    loop {
        // 每轮重建：上次收到帧的时刻总在变，超时点得跟着挪（精确到「最后一帧 + idle_max」）。
        let idle = tokio::time::sleep_until(last_rx + idle_max);
        tokio::select! {
            _ = ping.tick() => {
                sink.send(Message::Ping(Vec::new().into()))
                    .await
                    .context("钉钉 Stream 发心跳失败")?;
            }
            _ = idle => {
                bail!(
                    "钉钉 Stream {idle_max:?} 一帧都没收到（心跳丢失，多半是断网/合盖）"
                );
            }
            msg = stream.next() => {
                last_rx = tokio::time::Instant::now();
                let Some(msg) = msg else {
                    bail!("钉钉 Stream 被对端关闭");
                };
                let msg = msg.context("钉钉 Stream 读帧失败")?;
                let Message::Text(text) = msg else {
                    // Pong / Ping / Close 已经算进 last_rx 了，正文不用管。
                    continue;
                };
                let Ok(frame) = serde_json::from_str::<Value>(&text) else {
                    tracing::debug!(raw = %text, "钉钉 Stream 推了一帧非 JSON，忽略");
                    continue;
                };
                let kind = json::text(&frame, "type");
                let topic = frame
                    .pointer("/headers/topic")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let message_id = frame
                    .pointer("/headers/messageId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let raw_data = frame_data_str(&frame);

                if kind == "SYSTEM" {
                    match topic {
                        "ping" => {
                            // 探活必须把 opaque 原样带回去，否则服务端认为连接已死。
                            ack(&mut *sink, message_id, "ping", &raw_data).await?;
                            continue;
                        }
                        // 被顶下线：交给 `reconnect::retry_after`，它认得这个类型 ⇒ 不再重连。
                        "disconnect" => return Err(reconnect::Kicked.into()),
                        _ => {
                            tracing::debug!(topic, "钉钉 Stream 系统帧（忽略）");
                            continue;
                        }
                    }
                }

                if kind != "CALLBACK" {
                    continue;
                }
                // 先 ack 再派活：业务可能跑很久，别让服务端等重投。
                ack(&mut *sink, message_id, topic, "{}").await?;

                let data = frame.get("data").cloned().unwrap_or(Value::Null);
                let data = parse_data(data);
                if topic.contains("/im/bot/messages") {
                    tracing::info!(
                        topic,
                        chat_id = json::text(&data, "conversationId"),
                        conversation_type = data
                            .get("conversationType")
                            .map(|v| v.to_string())
                            .unwrap_or_default(),
                        msg_type = json::text(&data, "msgtype"),
                        "钉钉收到机器人回调"
                    );
                    if let Some(ev) = parse_mention(&data) {
                        on_event(WsEvent::Mention(ev)).await;
                    } else {
                        tracing::warn!(topic, "钉钉机器人回调没有 conversationId，无法识别会话");
                    }
                } else if topic.contains("/card") {
                    tracing::info!(topic, "钉钉收到卡片回调");
                    if let Some(ev) = parse_card(&data) {
                        on_event(WsEvent::Card(ev)).await;
                    }
                } else {
                    tracing::warn!(kind, topic, "钉钉收到未识别的 Stream 回调");
                }
            }
        }
    }
}

/// 回 ack（钉钉按 messageId + contentType 对账；ping 还要原样回 data）。
async fn ack<S>(sink: &mut S, message_id: &str, topic: &str, data: &str) -> Result<()>
where
    S: futures_util::Sink<Message, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
{
    let frame = json!({
        "code": 200,
        "headers": {
            "messageId": message_id,
            "contentType": "application/json",
            // topic 不是响应必填项，但带上便于服务端日志排查。
            "topic": topic,
        },
        "message": "OK",
        "data": data,
    });
    sink.send(Message::Text(frame.to_string().into()))
        .await
        .context("钉钉 Stream 回 ack 失败")?;
    Ok(())
}

/// `data` 的线上形态：字符串原样返回（ping 的 opaque 要精确回显），对象则序列化。
fn frame_data_str(frame: &Value) -> String {
    match frame.get("data") {
        Some(Value::String(s)) => s.clone(),
        Some(v) => v.to_string(),
        None => String::new(),
    }
}

/// `data` 可能是对象，也可能是 JSON 字符串。
fn parse_data(data: Value) -> Value {
    match data {
        Value::String(s) => serde_json::from_str(&s).unwrap_or(Value::String(s)),
        v => v,
    }
}

fn parse_mention(data: &Value) -> Option<MentionEvent> {
    let chat_id = data
        .get("conversationId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)?;
    let msgid = data
        .get("msgId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("dt-{}", uuid::Uuid::new_v4().simple()));
    let is_group = match data.get("conversationType") {
        Some(Value::String(s)) => s == "2" || s.eq_ignore_ascii_case("group"),
        Some(Value::Number(n)) => n.as_u64() == Some(2),
        _ => true,
    };
    let from_userid = data
        .get("senderStaffId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| json::opt_text(data, "senderId"))
        .unwrap_or("")
        .to_owned();
    let from_name = json::text(data, "senderNick").to_owned();
    let text = data
        .pointer("/text/content")
        .and_then(Value::as_str)
        .or_else(|| json::opt_text(data, "content"))
        .unwrap_or("")
        .to_owned();
    // 群名：`conversationTitle`（单聊没有这个字段 ⇒ 空串）
    let chat_name = json::text(data, "conversationTitle").trim().to_owned();
    Some(MentionEvent {
        msgid,
        chat_id,
        chat_name,
        is_group,
        from_userid,
        from_name,
        text: strip_mentions(&text),
    })
}

fn parse_card(data: &Value) -> Option<CardEvent> {
    let msgid = data
        .get("outTrackId")
        .or_else(|| data.get("out_track_id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("dt-card-{}", uuid::Uuid::new_v4().simple()));
    let chat_id = json::text(data, "spaceId").to_owned();
    let content = data.get("content").cloned().unwrap_or(Value::Null);
    let content = parse_data(content);
    let mut out = String::new();
    find_response(&content, &mut out);
    Some(CardEvent {
        msgid,
        chat_id,
        response_code: out,
    })
}

/// 在卡片回调 JSON 里找按钮业务数据（`response_code` / `action`）。
fn find_response(v: &Value, out: &mut String) {
    if !out.is_empty() {
        return;
    }
    if let Some(s) = v.as_str() {
        if s.trim_start().starts_with('{')
            && let Ok(parsed) = serde_json::from_str::<Value>(s)
        {
            find_response(&parsed, out);
        }
        return;
    }
    if let Some(s) = json::opt_text(v, "response_code") {
        out.push_str(s);
        return;
    }
    if v.get("action").is_some() && v.get("qid").is_some() {
        *out = v.to_string();
        return;
    }
    if let Some(obj) = v.as_object() {
        for child in obj.values() {
            find_response(child, out);
            if !out.is_empty() {
                return;
            }
        }
    } else if let Some(arr) = v.as_array() {
        for child in arr {
            find_response(child, out);
            if !out.is_empty() {
                return;
            }
        }
    }
}

/// 去掉开头的 `@某人`（钉钉正文会带 @ 昵称；可能连续 @ 多个）。
fn strip_mentions(s: &str) -> String {
    let mut rest = s.trim();
    while let Some(stripped) = rest.strip_prefix('@') {
        match stripped.find(char::is_whitespace) {
            Some(i) => rest = stripped[i..].trim_start(),
            None => {
                rest = "";
                break;
            }
        }
    }
    rest.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_at_mentions() {
        assert_eq!(strip_mentions("@小朴 帮我建个任务"), "帮我建个任务");
        assert_eq!(strip_mentions("@小朴 @张三  看看这个"), "看看这个");
        assert_eq!(strip_mentions("@小朴"), "");
        assert_eq!(strip_mentions("没有 @"), "没有 @");
    }

    #[test]
    fn parses_group_mention() {
        let v = json!({
            "conversationId": "cid-1",
            "conversationType": "2",
            "conversationTitle": "  研发一群  ",
            "msgId": "m-1",
            "senderStaffId": "u-1",
            "senderNick": "张三",
            "text": { "content": "@小朴 干个活" }
        });
        let ev = parse_mention(&v).unwrap();
        assert_eq!(ev.chat_id, "cid-1");
        assert_eq!(ev.chat_name, "研发一群", "群名要 trim 掉两边的空格");
        assert!(ev.is_group);
        assert_eq!(ev.from_userid, "u-1");
        assert_eq!(ev.text, "干个活");
    }

    /// 单聊没有 `conversationTitle` ⇒ 群名是空串（不能是 `None` 让调用方 unwrap 炸）。
    #[test]
    fn single_chat_has_no_chat_name() {
        let v = json!({
            "conversationId": "cid-single",
            "conversationType": "1",
            "msgId": "m-2",
            "senderStaffId": "u-1",
            "senderNick": "张三",
            "text": { "content": "你好" }
        });
        let ev = parse_mention(&v).unwrap();
        assert_eq!(ev.chat_name, "");
        assert!(!ev.is_group);
    }

    /// 收下的帧都记下来，供断言「有没有发心跳」。
    #[derive(Default)]
    struct Recorder {
        sent: Vec<Message>,
    }

    impl futures_util::Sink<Message> for Recorder {
        type Error = tokio_tungstenite::tungstenite::Error;
        fn poll_ready(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn start_send(
            mut self: std::pin::Pin<&mut Self>,
            item: Message,
        ) -> Result<(), Self::Error> {
            self.sent.push(item);
            Ok(())
        }
        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn poll_close(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// 对端一直不吭声（半开连接就长这样）⇒ 必须自己断开，不能死等。
    #[tokio::test]
    async fn silent_peer_trips_the_idle_watchdog() {
        let mut sink = Recorder::default();
        let mut stream = futures_util::stream::pending();
        let mut on_event = |_: WsEvent| async {};
        let err = tokio::time::timeout(
            Duration::from_secs(5),
            pump(
                &mut sink,
                &mut stream,
                Duration::from_secs(60),
                Duration::from_millis(30),
                &mut on_event,
            ),
        )
        .await
        .expect("超时要自己触发，不能靠外层兜")
        .expect_err("对端一帧不发 ⇒ 必须报错断开");
        assert!(format!("{err:#}").contains("一帧都没收到"), "{err:#}");
    }

    /// 有帧进来时：不发超时，并且自己会定期发协议级 ping。
    #[tokio::test]
    async fn pings_periodically_and_any_frame_resets_the_watchdog() {
        let mut sink = Recorder::default();
        let mut stream = Box::pin(futures_util::stream::unfold((), |()| async {
            tokio::time::sleep(Duration::from_millis(15)).await;
            Some((
                Ok::<_, tokio_tungstenite::tungstenite::Error>(Message::Pong(Vec::new().into())),
                (),
            ))
        }));
        let mut on_event = |_: WsEvent| async {};
        let r = tokio::time::timeout(
            Duration::from_millis(150),
            pump(
                &mut sink,
                &mut stream,
                Duration::from_millis(10),
                Duration::from_millis(40),
                &mut on_event,
            ),
        )
        .await;
        assert!(
            r.is_err(),
            "pong 一直在回、idle_max 只有 40ms ⇒ 不该断开：{r:?}"
        );
        assert!(
            sink.sent.iter().any(|m| matches!(m, Message::Ping(_))),
            "该主动发心跳：{:?}",
            sink.sent
        );
    }
}
