//! 飞书事件**长连接**（WebSocket）：免公网域名的收事件通道 ——
//! 机器人被 @ 的消息、卡片按钮回调都从这里推下来，客户端不用挂公网回调地址。
//!
//! 协议是飞书自定义的 protobuf 帧（`pbbp2.proto`），官方没有 Rust SDK ——
//! 这里是按 lark-oapi-sdk（Go / Python）的行为抄的**最小实现**：
//! 1. POST `/callback/ws/endpoint`（body 带 app_id / app_secret，不需要 token）
//!    换 wss 地址 + 心跳间隔 —— 返回的 URL **已带全部接入参数**（device_id /
//!    service_id / access_key / ticket），原样拨号，**别拼**（拼重了服务端握手 400）；
//! 2. 连上后周期性发 ping 帧（method=control），服务端回 pong；
//! 3. 服务端推 method=data 的帧：header `type=event`（事件）/ `type=card`（卡片回调），
//!    **必须回 ack 帧**（同样的 message_id + `biz_rt` 耗时），否则飞书会反复重投；
//! 4. 断线重连：重新走第 1 步（wss 地址会过期），指数退避封顶 30s。
//!
//! ⚠️ **单宿主**：同一个 app 只允许一条长连接在线，第二条会把第一条挤下去 ——
//!    配置段注释里已经拦用户了（多台机器别配同一个 app_id），这里不再检测。
//! ⚠️ 长连接**不走系统代理**（tokio-tungstenite 不带代理协商）——国内直连飞书没问题，
//!    真要走代理的网络环境是后续的事，别在这里预埋。

use std::future::Future;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use prost::Message as _;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use crate::im::reconnect;
use crate::json;

// ── pbbp2.proto 的手写映射 ──────────────────────────────────────────
// 官方 proto（lark-oapi-sdk 仓库里的 pbbp2.proto）：
//   message Frame  { uint64 SeqID=1; uint64 LogID=2; int32 service=3; int32 method=4;
//                    repeated Header headers=5; string payload_encoding=6;
//                    string payload_type=7; bytes payload=8; string LogIDNew=9; }
//   message Header { string key=1; string value=2; }
#[derive(Clone, PartialEq, prost::Message)]
struct Frame {
    #[prost(uint64, tag = "1")]
    seq_id: u64,
    #[prost(uint64, tag = "2")]
    log_id: u64,
    #[prost(int32, tag = "3")]
    service: i32,
    #[prost(int32, tag = "4")]
    method: i32,
    #[prost(message, repeated, tag = "5")]
    headers: Vec<Header>,
    #[prost(string, tag = "6")]
    payload_encoding: String,
    #[prost(string, tag = "7")]
    payload_type: String,
    #[prost(bytes = "vec", tag = "8")]
    payload: Vec<u8>,
    #[prost(string, tag = "9")]
    log_id_new: String,
}

#[derive(Clone, PartialEq, prost::Message)]
struct Header {
    #[prost(string, tag = "1")]
    key: String,
    #[prost(string, tag = "2")]
    value: String,
}

impl Frame {
    fn header(&self, key: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|h| h.key == key)
            .map(|h| h.value.as_str())
    }
}

const METHOD_CONTROL: i32 = 0; // ping / pong
const METHOD_DATA: i32 = 1; // event / card

/// 长连接推下来、需要上层关心的东西。
#[derive(Debug)]
pub enum WsEvent {
    /// 群里有人 @ 了机器人（已过滤：非群聊、机器人自己发的、没 @ 我的都不会到这儿）。
    Mention(MentionEvent),
    /// 卡片按钮回调（card.action.trigger）。`raw` 是整个回调 JSON，action 的细拆在 bot 层做。
    Card(CardEvent),
}

/// 一条 @ 了机器人的群消息。
#[derive(Debug, Clone)]
pub struct MentionEvent {
    /// 飞书事件 id —— 去重靠它（断线重投会带同一个 event_id）。
    pub event_id: String,
    pub chat_id: String,
    pub message_id: String,
    pub sender_open_id: String,
    /// 剥掉 @ 标记后的正文（「@Projecty 总结一下」→「总结一下」）。
    /// 非 text 消息（富文本 / 图片 …）是 `[image]` 这类占位。
    pub text: String,
}

/// 一次卡片按钮回调。
#[derive(Debug, Clone)]
pub struct CardEvent {
    pub event_id: String,
    pub chat_id: String,
    pub message_id: String,
    pub operator_open_id: String,
    /// action.value —— 卡片按钮上挂的业务数据（派活就是
    /// `{action:"run", project, request, context, rid}`，见 bot::summary_card）。
    pub action_value: Value,
}

/// ImState / 会话 id 的分键：飞书**就是裸 app_id**（企微 `wecom:` / 钉钉 `dingtalk:` 才带前缀）。
///
/// 跟另两家一样要 `trim`：配置里 `app_id = " cli_x "` 这种手抄多打空格，以前会算出
/// 两个键（连接状态一个、会话 id 一个）⇒ 机器人页永远显示没连上。
pub fn state_key(app_id: &str) -> String {
    app_id.trim().to_owned()
}

/// 跑长连接主循环 —— **永不返回**（断线内部重连），调用方把它 spawn 成后台任务。
///
/// `on_event` 是编排层（orchestra，T3+）的入口；ack 在 handler 返回后才发，
/// 所以 handler 里抛错 = 这条事件飞书会重投（天然的重试）。
/// `state` 给机器人页报「连上没」（按 [`state_key`] 分键）：连上 → Online，断开 → Connecting + 原因。
///
/// 「断开之后怎么办」全在 [`reconnect::retry_after`]。飞书没有「被顶下线」这一帧，
/// 同凭证互踢靠配置校验拦（见 `config::FeishuConfig` 的单宿主注释）。
pub async fn run<F, Fut>(
    cfg: crate::config::FeishuConfig,
    bot_open_id: String,
    state: &crate::im::ImState,
    mut on_event: F,
) -> !
where
    F: FnMut(WsEvent) -> Fut,
    Fut: Future<Output = ()>,
{
    let key = state_key(&cfg.app_id);
    let mut backoff = reconnect::Backoff::new();
    loop {
        state.set_connecting(&key);
        let outcome = once(&cfg, &bot_open_id, state, &key, &mut on_event, &mut backoff).await;
        reconnect::retry_after(state, &key, "飞书长连接", &mut backoff, outcome).await;
    }
}

/// 一次连接的生命周期：拿地址 → 握手 → 收发，直到出错 / 被关。
/// `backoff` 在握手成功后 [`reconnect::Backoff::reset`]（只有稳定连上过才配清零）。
async fn once<F, Fut>(
    cfg: &crate::config::FeishuConfig,
    bot_open_id: &str,
    state: &crate::im::ImState,
    key: &str,
    on_event: &mut F,
    backoff: &mut reconnect::Backoff,
) -> Result<()>
where
    F: FnMut(WsEvent) -> Fut,
    Fut: Future<Output = ()>,
{
    let host = crate::config::filled(cfg.host.as_deref())
        .unwrap_or(crate::im::feishu::api::DEFAULT_HOST)
        .trim_end_matches('/');
    let ep = fetch_endpoint(host, &cfg.app_id, &cfg.app_secret).await?;
    // endpoint 接口返回的 URL 已带全部接入参数（device_id / service_id / access_key / ticket）——
    // **原样拨号**：再拼一遍参数会重复，服务端握手直接 400（官方 Go/Python SDK 也是这么用的）。
    let (stream, _) = tokio_tungstenite::connect_async(&ep.url)
        .await
        .context("wss 握手失败")?;
    backoff.reset();
    let ping_every = Duration::from_secs(ep.ping_interval_secs.max(10));
    tracing::info!(bot = %cfg.app_id, ping_secs = ping_every.as_secs(), "飞书长连接已建立");
    state.set_online(key);

    let (mut sink, mut stream) = stream.split();
    // 写端只有一份（sink 不能克隆）⇒ 收 ack 帧和心跳都经由这个 channel 汇到写任务。
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(32);
    let writer = tokio::spawn(async move {
        while let Some(bytes) = rx.recv().await {
            if sink.send(Message::Binary(bytes.into())).await.is_err() {
                break;
            }
        }
    });
    {
        let tx = tx.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(ping_every);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                if tx.send(ping_frame(ep.service_id)).await.is_err() {
                    break;
                }
            }
        });
    }

    // 读循环：超过几个心跳周期没收到**任何**帧（pong 也算）= 连接已死。
    // 这是断网（wifi 掉了、合盖）唯一的可靠信号 —— TCP 自己可能几小时都不报错。
    // 倍数走三家统一口径（见 `reconnect::IDLE_FACTOR`），不再各家自己 `* 3`。
    let watchdog = reconnect::idle_limit(ping_every);
    let result = read_loop(
        &mut stream,
        &tx,
        ep.service_id,
        bot_open_id,
        on_event,
        watchdog,
    )
    .await;

    writer.abort();
    result
}

async fn read_loop<F, Fut>(
    stream: &mut futures_util::stream::SplitStream<
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
    >,
    tx: &mpsc::Sender<Vec<u8>>,
    service_id: i32,
    bot_open_id: &str,
    on_event: &mut F,
    watchdog: Duration,
) -> Result<()>
where
    F: FnMut(WsEvent) -> Fut,
    Fut: Future<Output = ()>,
{
    loop {
        let msg = match tokio::time::timeout(watchdog, stream.next()).await {
            Ok(Some(Ok(m))) => m,
            Ok(Some(Err(e))) => bail!("wss 读失败：{e}"),
            Ok(None) => bail!("wss 被对端关闭"),
            Err(_) => bail!("{watchdog:?} 没收到任何帧（心跳丢失，多半是断网/合盖）"),
        };
        // 飞书推的都是二进制帧（protobuf）；文本/控制帧一律忽略 —— 但**留痕**，
        // 否则「推了但我们没看见」和「没推」在日志上分不出来。
        let Message::Binary(bytes) = msg else {
            tracing::info!(is_text = msg.is_text(), "收到非二进制 ws 帧，忽略");
            continue; // Ping/Pong tungstenite 自己回了
        };
        let frame = Frame::decode(bytes.as_ref()).context("protobuf 帧解码失败")?;
        match frame.method {
            METHOD_CONTROL => {
                // 目前只有 pong 会来；ping 是客户端发的。
                tracing::trace!("收到 control 帧：{:?}", frame.header("type"));
            }
            METHOD_DATA => {
                handle_data_frame(&frame, tx, service_id, bot_open_id, on_event).await;
            }
            other => tracing::info!(method = other, "未知 method 的帧，忽略"),
        }
    }
}

/// 处理一帧 data：解析 → 回调 → ack。**无论解析成败都 ack**（不 ack 飞书会重投到怀疑人生）。
async fn handle_data_frame<F, Fut>(
    frame: &Frame,
    tx: &mpsc::Sender<Vec<u8>>,
    service_id: i32,
    bot_open_id: &str,
    on_event: &mut F,
) where
    F: FnMut(WsEvent) -> Fut,
    Fut: Future<Output = ()>,
{
    let started = Instant::now();
    let frame_type = frame.header("type").unwrap_or("").to_owned();

    // ⚠️ 每一帧都留痕（info，不是 debug）。
    // 「飞书没推」和「推了但 header.type 不是我们认的那个值」在日志里长得一模一样 ——
    // 之前排查卡片回调超时，就因为这条在 debug 级别上，日志里一条痕迹都没有，
    // 只能靠猜。data 帧本来就稀疏（一次 @ / 一次点击才一帧），info 不吵。
    tracing::info!(
        method = frame.method,
        service = frame.service,
        frame_type = %frame_type,
        payload_len = frame.payload.len(),
        payload_type = %frame.payload_type,
        payload_encoding = %frame.payload_encoding,
        headers = ?frame.headers.iter().map(|h| h.key.as_str()).collect::<Vec<_>>(),
        preview = %payload_preview(&frame.payload),
        "收到 data 帧"
    );

    // 飞书把大 payload 拆成多帧推（header `sum` > 1，按 `seq` 拼）。我们没做重组 ——
    // 真碰上就说明这条 payload 解析不全，留个痕，别静默丢。
    if frame
        .header("sum")
        .and_then(|s| s.parse::<u32>().ok())
        .is_some_and(|n| n > 1)
    {
        tracing::warn!(
            sum = frame.header("sum").unwrap_or(""),
            seq = frame.header("seq").unwrap_or(""),
            "多帧消息（sum>1）没做重组，这条内容可能不完整"
        );
    }

    // ⚠️⚠️ 这一帧是「事件」还是「卡片回调」，**两个地方都得看**：
    // ① 帧 header 的 `type`（飞书文档写的是 `event` / `card`）；
    // ② payload 里的 `header.event_type`。
    // 实测 2026-10-22：卡片回调是 **帧 type=event + payload
    // `event_type=card.action.trigger`** 推下来的 —— 只认 ① 就会把它当普通事件，
    // 在 `parse_receive_event` 里静默丢掉，用户端表现就是
    // 「目标回调服务超时未响应」（帧到了、ack 也发了，但发的是事件口径的
    // `{"code":200}`，飞书按回调响应体解析 ⇒ 非法）。
    let event_type = payload_event_type(&frame.payload);
    let card = is_card_frame(&frame_type, &event_type);

    if card {
        match parse_card_event(&frame.payload) {
            Ok(ev) => {
                if ev.message_id.is_empty() || ev.chat_id.is_empty() {
                    // 拿不到消息 id 就回不了话，拿不到群 id 派活会撞到同一条会话。
                    tracing::warn!(operator = %ev.operator_open_id, "卡片回调缺 context（群/消息 id 不全）");
                }
                // 先绑局部变量：`tracing!` 宏里 `Value` 会被解析成 `field::Value` 这个 trait
                let act = json::text(&ev.action_value, "action");
                tracing::info!(
                    message_id = %ev.message_id,
                    chat_id = %ev.chat_id,
                    operator = %ev.operator_open_id,
                    action = %act,
                    "收到卡片回调"
                );
                on_event(WsEvent::Card(ev)).await;
            }
            Err(e) => tracing::warn!(error = %format!("{e:#}"), "卡片回调解析失败（仍 ack）"),
        }
    } else if frame_type == "event" {
        match parse_receive_event(&frame.payload, bot_open_id) {
            Ok(Some(ev)) => {
                tracing::info!(chat_id = %ev.chat_id, sender = %ev.sender_open_id, "收到 @机器人 消息");
                on_event(WsEvent::Mention(ev)).await;
            }
            Ok(None) => {} // 跟我无关的事件（别的群、没 @ 我），静默
            Err(e) => tracing::warn!(error = %format!("{e:#}"), "事件解析失败（仍 ack）"),
        }
    } else {
        tracing::info!(frame_type = %frame_type, event_type = %event_type, "未知 data 帧类型，忽略");
    }

    // ack 的 payload 跟帧类型有关（卡片回调必须带 base64 响应体，见 `ack_payload`）：
    // `card` 既决定**分派**，也决定 ack 里带不带 `data`。
    let ack = ack_frame(
        frame,
        service_id,
        started.elapsed(),
        ack_payload(card).as_bytes(),
    );
    if tx.send(ack).await.is_err() {
        tracing::warn!("ack 发不出去（写端已死），读循环马上也会退出重连");
    }
}

/// 卡片回传交互的回调类型（放在 payload 的 `header.event_type` 里）。
const CARD_EVENT_TYPE: &str = "card.action.trigger";

/// 这一帧是不是卡片回调：帧 header 的 `type` 带 card，**或** payload 的
/// `event_type` 是 `card.action.trigger` —— 飞书实测两种形态都出现过。
///
/// ⚠️ 分派和 ack 必须共用这一个判据，否则会出现「当事件处理了、却按卡片回 ack」
/// （或反过来）这种只错一半的鬼状态。
fn is_card_frame(frame_type: &str, event_type: &str) -> bool {
    frame_type.contains("card") || event_type == CARD_EVENT_TYPE
}

/// payload 里的 `header.event_type`（**不是**帧 header）。解析不出来就是空串 ——
/// 这条路上什么都不能 panic，卡片帧解析失败也得照常 ack。
fn payload_event_type(payload: &[u8]) -> String {
    serde_json::from_slice::<Value>(payload)
        .ok()
        .and_then(|v| {
            v.pointer("/header/event_type")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default()
}

/// 帧 payload 的单行预览（诊断日志用）—— 截断 + 换行压成空格，别让一条日志刷满屏。
/// 按字符边界截，中文不会切出半个字（`&s[..n]` 会在 UTF-8 边界上 panic）。
fn payload_preview(payload: &[u8]) -> String {
    const CAP: usize = 600;
    let text = String::from_utf8_lossy(payload);
    let text = text.replace(['\n', '\r'], " ");
    if text.len() <= CAP {
        return text;
    }
    let mut cut = 0usize;
    for (i, ch) in text.char_indices() {
        if i + ch.len_utf8() > CAP {
            break;
        }
        cut = i + ch.len_utf8();
    }
    format!("{}…（共 {} 字节）", &text[..cut], payload.len())
}

/// ack 帧的 payload —— 飞书长连接的**网关响应体**。
///
/// 两种帧口径不一样，差别就在 `data`：
///
/// - **事件帧**（@消息 …）：`{"code":200}` 就够，飞书只要「收到了」。
/// - **卡片回调帧**：`data` 必须带**响应体**（base64 的 JSON）。客户端要拿这个 body
///   来决定卡片怎么变，光有 ack 它会一直等到 3 秒超时 ⇒ 弹「目标回调服务超时未响应」
///   （错误码 200341）并把卡片**回滚**到点击前。
///
/// 编码照官方 Node SDK（`ws-client/index.ts::handleEventData`）：
/// `data = Buffer.from(JSON.stringify(result)).toString("base64")`；
/// Go SDK 的 `Response.Data []byte` 经 `json.Marshal` 同样落成 base64。
///
/// 响应体用 `{}`（=「交互成功、卡片内容不变」）：真正的换卡走 HTTP `update_card`
/// （`PATCH /im/v1/messages/:id`，它同时改服务端和所有人看到的卡片），
/// ack 只负责「这次交互成了」。官方文档里 `toast` / `card` 两个字段都是非必填。
///
/// ⚠️⚠️ 2026-10-22 实测四轮才定位：回裸 `{}`（没 code 外壳）⇒ 判「响应体格式不正确」；
/// 回 `{"code":200}` 但不带 `data` ⇒ 判「超时未响应」。两个都会让卡片回滚。
fn ack_payload(is_card: bool) -> String {
    if is_card {
        let body = base64::engine::general_purpose::STANDARD.encode("{}");
        format!(r#"{{"code":200,"data":"{}"}}"#, body)
    } else {
        r#"{"code":200}"#.to_owned()
    }
}

/// ack 帧：**原样回显入帧**，只换 payload、并追加 `biz_rt`（本次处理耗时）。
///
/// 官方 Go SDK 的做法是「把入帧改一改再发回去」——`event.frame.Headers = event.headers`
/// 之后 `event.frame.Marshal()`，即 seq_id / log_id / service / method /
/// payload_encoding / payload_type / log_id_new **全部沿用入帧**，headers 也照抄。
///
/// ⚠️⚠️ 2026-10-22 实测踩坑：之前是「新建一个 ack 帧」，`service` 取 endpoint URL 里的
/// `service_id`、headers 只带 message_id / trace_id / biz_rt ⇒ **飞书匹配不上这一帧、
/// 直接丢弃** ⇒ 客户端 3 秒后弹「目标回调服务超时未响应」（错误码 200341），卡片回滚。
/// 症状跟「payload 格式不对」几乎一样，但根因在帧壳子上，改 payload 怎么改都没用。
fn ack_frame(req: &Frame, service_id: i32, took: Duration, payload: &[u8]) -> Vec<u8> {
    let mut headers: Vec<Header> = req
        .headers
        .iter()
        .filter(|h| h.key != "biz_rt")
        .cloned()
        .collect();
    headers.push(Header {
        key: "biz_rt".to_owned(),
        value: took.as_millis().to_string(),
    });
    Frame {
        seq_id: req.seq_id,
        log_id: req.log_id,
        // 入帧的 service 才是这条连接上的「频道号」；为 0 才退回 endpoint 给的
        service: if req.service != 0 {
            req.service
        } else {
            service_id
        },
        method: req.method,
        headers,
        payload_encoding: req.payload_encoding.clone(),
        payload_type: req.payload_type.clone(),
        payload: payload.to_vec(),
        log_id_new: req.log_id_new.clone(),
    }
    .encode_to_vec()
}

fn ping_frame(service_id: i32) -> Vec<u8> {
    Frame {
        seq_id: 0,
        log_id: 0,
        service: service_id,
        method: METHOD_CONTROL,
        headers: vec![Header {
            key: "type".to_owned(),
            value: "ping".to_owned(),
        }],
        payload_encoding: String::new(),
        payload_type: String::new(),
        payload: Vec::new(),
        log_id_new: String::new(),
    }
    .encode_to_vec()
}

/// `/callback/ws/endpoint` 的应答里我们关心的部分。
struct Endpoint {
    url: String,
    service_id: i32,
    ping_interval_secs: u64,
}

/// 拿 wss 接入地址。这个接口**不要 token**，凭证在 body 里（app_id / app_secret）。
async fn fetch_endpoint(host: &str, app_id: &str, app_secret: &str) -> Result<Endpoint> {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .context("建 reqwest client 失败")?;
    let v: Value = http
        .post(format!("{host}/callback/ws/endpoint"))
        .json(&serde_json::json!({"AppID": app_id.trim(), "AppSecret": app_secret.trim()}))
        .send()
        .await
        .context("请求 /callback/ws/endpoint 失败（网络层）")?
        .json()
        .await
        .context("解析 /callback/ws/endpoint 响应失败")?;
    let code = json::int(&v, "code", -1);
    if code != 0 {
        let msg = v.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
        bail!("获取长连接地址失败：{msg}（code {code}）");
    }
    let data = v.get("data").context("响应里没有 data")?;
    let url = data
        .get("URL")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .context("响应里没有 wss 地址（data.URL）")?
        .to_owned();
    // service_id 在 URL query 里（新版响应不再单独给 data.ServiceID），ping/ack 帧要带它。
    let service_id = query_param(&url, "service_id")
        .and_then(|s| s.parse().ok())
        .or_else(|| {
            data.get("ServiceID")
                .and_then(Value::as_i64)
                .map(|n| n as i32)
        })
        .context("wss 地址里没有 service_id")?;
    Ok(Endpoint {
        url,
        service_id,
        ping_interval_secs: data
            .get("ClientConfig")
            .and_then(|c| c.get("PingInterval"))
            .and_then(Value::as_u64)
            .unwrap_or(120),
    })
}

/// 从 URL query 里取一个参数的值（`?a=1&b=2` 这种简单形态，不做百分号解码 ——
/// 飞书给的接入参数都是纯数字/UUID，没有编码需求）。
fn query_param<'a>(url: &'a str, key: &str) -> Option<&'a str> {
    let q = url.split_once('?')?.1;
    q.split('&')
        .filter_map(|kv| kv.split_once('='))
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v)
}

/// 解析 `im.message.receive_v1`：只有「群聊里、真人发的、@ 了我」才产出一个
/// [`MentionEvent`]，其余情况 `Ok(None)`（私聊、机器人互喊、纯路过）。
fn parse_receive_event(payload: &[u8], bot_open_id: &str) -> Result<Option<MentionEvent>> {
    let v: Value = serde_json::from_slice(payload).context("事件不是合法 JSON")?;
    if v.pointer("/header/event_type").and_then(Value::as_str) != Some("im.message.receive_v1") {
        // ⚠️ 这里以前是**静默** return —— 如果飞书把卡片回调按 `type=event` 推下来，
        // 就会在这儿被无声丢掉，日志上跟「压根没推」完全一样。留一条痕。
        // （先绑局部变量：`tracing!` 宏里 `Value` 会被解析成 `field::Value` 这个 trait）
        let kind = v
            .pointer("/header/event_type")
            .and_then(Value::as_str)
            .unwrap_or("");
        tracing::info!(event_type = %kind, "收到不关心的事件类型（忽略）");
        return Ok(None); // 别的事件类型（进群、已读 …）T2 不关心
    }
    let event_id = v
        .pointer("/header/event_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let sender_type = v
        .pointer("/event/sender/sender_type")
        .and_then(Value::as_str)
        .unwrap_or("");
    if sender_type != "user" {
        return Ok(None); // 机器人发的 —— 防止两个机器人互相 @ 到死循环
    }
    let message = v.pointer("/event/message").cloned().unwrap_or(Value::Null);
    if json::opt_text(&message, "chat_type") != Some("group") {
        return Ok(None); // 私聊 P1 再说（审批私聊化）
    }
    // @ 了我吗？mentions 里得有条 id.open_id == 机器人自己。
    let mentions = message
        .get("mentions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mentioned_keys: Vec<String> = mentions
        .iter()
        .filter(|m| m.pointer("/id/open_id").and_then(Value::as_str) == Some(bot_open_id))
        .filter_map(|m| json::opt_text(m, "key").map(str::to_owned))
        .collect();
    if mentioned_keys.is_empty() {
        return Ok(None);
    }
    let msg_type = json::text(&message, "message_type").to_owned();
    let content = message
        .get("content")
        .and_then(Value::as_str)
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .unwrap_or(Value::Null);
    let mut text = match msg_type.as_str() {
        "text" => json::text(&content, "text").to_owned(),
        other => format!("[{other}]"),
    };
    // 剥掉 @ 标记（飞书在正文里塞的是 `@_user_1` 这种占位符）。
    for key in &mentioned_keys {
        text = text.replace(key, "");
    }
    let text = text.trim().to_owned();

    Ok(Some(MentionEvent {
        event_id,
        chat_id: json::text(&message, "chat_id").to_owned(),
        message_id: json::text(&message, "message_id").to_owned(),
        sender_open_id: v
            .pointer("/event/sender/sender_id/open_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        text,
    }))
}

/// 解析 `card.action.trigger` 卡片回调（长连接推的 2.0 格式）。
fn parse_card_event(payload: &[u8]) -> Result<CardEvent> {
    let v: Value = serde_json::from_slice(payload).context("卡片回调不是合法 JSON")?;
    let ev = v.get("event").cloned().unwrap_or(Value::Null);
    Ok(CardEvent {
        event_id: v
            .pointer("/header/event_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        chat_id: ev
            .pointer("/context/open_chat_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        message_id: ev
            .pointer("/context/open_message_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        operator_open_id: ev
            .pointer("/operator/open_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        action_value: ev.pointer("/action/value").cloned().unwrap_or(Value::Null),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOT: &str = "ou_bot";

    fn sample_payload(text: &str, with_mention: bool) -> Vec<u8> {
        let mentions = if with_mention {
            serde_json::json!([{
                "key": "@_user_1",
                "id": {"union_id": "on_x", "user_id": "b", "open_id": BOT},
                "name": "Projecty", "tenant_key": "tk"
            }])
        } else {
            serde_json::json!([])
        };
        serde_json::json!({
            "schema": "2.0",
            "header": {
                "event_id": "ev_1", "event_type": "im.message.receive_v1",
                "create_time": "1", "token": "t", "app_id": "cli_a", "tenant_key": "tk"
            },
            "event": {
                "sender": {
                    "sender_id": {"union_id": "u", "user_id": "x", "open_id": "ou_user"},
                    "sender_type": "user", "tenant_key": "tk"
                },
                "message": {
                    "message_id": "om_1", "root_id": "", "parent_id": "",
                    "create_time": "1700000000000", "chat_id": "oc_1",
                    "chat_type": "group", "message_type": "text",
                    "content": serde_json::json!({"text": text}).to_string(),
                    "mentions": mentions
                }
            }
        })
        .to_string()
        .into_bytes()
    }

    /// @ 了我的群消息：剥掉占位符，剩下正文。
    #[test]
    fn mention_in_group_is_picked_up_and_stripped() {
        let ev = parse_receive_event(
            &sample_payload("@_user_1 帮我总结一下今天讨论的", true),
            BOT,
        )
        .unwrap()
        .expect("@ 了机器人就该产出一个 Mention");
        assert_eq!(ev.chat_id, "oc_1");
        assert_eq!(ev.message_id, "om_1");
        assert_eq!(ev.sender_open_id, "ou_user");
        assert_eq!(ev.text, "帮我总结一下今天讨论的", "@ 占位符要被剥掉");
        assert_eq!(ev.event_id, "ev_1");
    }

    /// 没 @ 我 = 跟我无关，别打扰编排层。
    #[test]
    fn group_message_without_mention_is_ignored() {
        assert!(
            parse_receive_event(&sample_payload("随便聊聊", false), BOT)
                .unwrap()
                .is_none(),
            "没 @ 机器人不该产出事件"
        );
    }

    /// 机器人发的消息（哪怕 @ 了我）不处理 —— 机器人互 @ 会死循环。
    #[test]
    fn message_from_another_bot_is_ignored() {
        let mut payload: Value =
            serde_json::from_slice(&sample_payload("@_user_1 hi", true)).unwrap();
        payload["event"]["sender"]["sender_type"] = Value::from("app");
        assert!(
            parse_receive_event(payload.to_string().as_bytes(), BOT)
                .unwrap()
                .is_none()
        );
    }

    /// 私聊（p2p）P1 才做，现在别理。
    #[test]
    fn p2p_message_is_ignored() {
        let mut payload: Value =
            serde_json::from_slice(&sample_payload("@_user_1 hi", true)).unwrap();
        payload["event"]["message"]["chat_type"] = Value::from("p2p");
        assert!(
            parse_receive_event(payload.to_string().as_bytes(), BOT)
                .unwrap()
                .is_none()
        );
    }

    /// protobuf 帧编解码往返 —— 手写的 pbbp2 映射得跟飞书对得上，自洽是底线。
    #[test]
    fn frame_round_trips_through_protobuf() {
        let ping = ping_frame(42);
        let f = Frame::decode(ping.as_slice()).unwrap();
        assert_eq!(f.method, METHOD_CONTROL);
        assert_eq!(f.service, 42);
        assert_eq!(f.header("type"), Some("ping"));

        // ack 是「入帧改一改发回去」：壳子和 header 都得原样沿用，只换 payload + 补 biz_rt。
        let req = Frame {
            seq_id: 7,
            log_id: 8,
            service: 9,
            method: METHOD_DATA,
            headers: vec![
                Header {
                    key: "message_id".into(),
                    value: "m1".into(),
                },
                Header {
                    key: "trace_id".into(),
                    value: "t1".into(),
                },
                Header {
                    key: "sum".into(),
                    value: "1".into(),
                },
                Header {
                    key: "seq".into(),
                    value: "0".into(),
                },
            ],
            ..Frame::default()
        };
        let ack = Frame::decode(
            ack_frame(
                &req,
                42,
                Duration::from_millis(3),
                ack_payload(false).as_bytes(),
            )
            .as_slice(),
        )
        .unwrap();
        assert_eq!(ack.seq_id, 7, "ack 要带来帧的 seq_id，飞书靠它对账");
        assert_eq!(ack.log_id, 8);
        assert_eq!(ack.method, METHOD_DATA);
        assert_eq!(ack.service, 9, "service 用入帧的，别用 endpoint 里那个");
        assert_eq!(ack.header("message_id"), Some("m1"));
        assert_eq!(ack.header("trace_id"), Some("t1"));
        assert_eq!(
            ack.header("sum"),
            Some("1"),
            "入帧 header 要照抄，飞书靠 sum/seq 对账"
        );
        assert_eq!(ack.header("seq"), Some("0"));
        assert!(
            ack.header("biz_rt").is_some(),
            "biz_rt = 业务处理耗时，飞书要看"
        );
        assert_eq!(ack.payload, br#"{"code":200}"#.to_vec());
    }

    /// ack 的外壳是飞书的**网关响应体**（带 `code`）；卡片回调还必须带 `data`
    /// —— 那是 base64 的响应体，不带就一直等到 3 秒超时（见 `ack_payload`）。
    #[test]
    fn ack_payload_carries_a_base64_body_only_for_card_callbacks() {
        let ev: Value = serde_json::from_str(&ack_payload(false)).expect("ack 必须是合法 JSON");
        assert_eq!(ev["code"], 200, "飞书靠 code 判这次回调成不成");
        assert!(ev.get("data").is_none(), "事件帧不需要响应体");

        let card: Value = serde_json::from_str(&ack_payload(true)).expect("ack 必须是合法 JSON");
        assert_eq!(card["code"], 200);
        let raw = card["data"].as_str().expect("卡片回调的 ack 必须带 data");
        let body = base64::engine::general_purpose::STANDARD
            .decode(raw)
            .expect("data 必须是合法 base64（Node SDK 就是这么编的）");
        let body: Value = serde_json::from_slice(&body).expect("解出来得是合法响应体");
        assert!(
            body.get("card").is_none() && body.get("toast").is_none(),
            "空响应体 = 交互成功、卡片不变；换卡走 HTTP update_card"
        );
    }

    /// 卡片回调的**两种**帧形态都得认出来 —— 尤其是实测那种
    /// 「帧 type=event + payload event_type=card.action.trigger」。
    #[test]
    fn card_frames_are_recognised_by_either_header() {
        assert!(is_card_frame("card", ""), "帧 header 直接写 card");
        assert!(is_card_frame("card_action", ""), "别认死一个 type 值");
        assert!(
            is_card_frame("event", "card.action.trigger"),
            "⚠️ 实测形态：帧 type=event，真类型在 payload 里（漏了这条就是「卡片回调永远收不到」）"
        );
        assert!(!is_card_frame("event", "im.message.receive_v1"));
        assert!(!is_card_frame("event", ""), "普通事件不能被误判成卡片");
    }

    /// payload 里的 event_type 读得出来；非 JSON / 没这个字段都返回空串，不 panic。
    #[test]
    fn payload_event_type_reads_the_header_not_the_frame() {
        let payload = serde_json::json!({
            "schema": "2.0",
            "header": {"event_id": "ev_c", "event_type": "card.action.trigger"},
            "event": {"action": {"value": {"action": "run"}}}
        })
        .to_string();
        assert_eq!(
            payload_event_type(payload.as_bytes()),
            "card.action.trigger"
        );
        assert_eq!(payload_event_type(b"not json"), "");
        assert_eq!(payload_event_type(b"{}"), "");
    }

    /// 诊断预览：超长要截、且不能在中文中间切（`&s[..n]` 会 panic）。
    #[test]
    fn payload_preview_truncates_on_a_char_boundary() {
        let long = format!("{{\"text\":\"{}\"}}", "摸鱼".repeat(400));
        let out = payload_preview(long.as_bytes());
        assert!(out.ends_with('）'), "截断了得说明原文多大：{out}");
        assert!(out.len() < long.len(), "超长必须截");
        assert_eq!(payload_preview(b"{\"a\":1}"), "{\"a\":1}", "短的原样返回");
        assert_eq!(
            payload_preview(b"a\nb"),
            "a b",
            "换行压成空格，一条日志一行"
        );
    }

    /// 卡片回调：chat / message / 操作人 / action.value 各就各位。
    #[test]
    fn card_event_fields_are_extracted() {
        let payload = serde_json::json!({
            "schema": "2.0",
            "header": {"event_id": "ev_c", "event_type": "card.action.trigger"},
            "event": {
                "operator": {"open_id": "ou_pm"},
                "action": {"tag": "button", "value": {"draft_id": "d1", "action": "confirm"}},
                "context": {"open_message_id": "om_card", "open_chat_id": "oc_1"}
            }
        })
        .to_string();
        let ev = parse_card_event(payload.as_bytes()).unwrap();
        assert_eq!(ev.chat_id, "oc_1");
        assert_eq!(ev.message_id, "om_card");
        assert_eq!(ev.operator_open_id, "ou_pm");
        assert_eq!(ev.action_value["action"], "confirm");
        assert_eq!(ev.action_value["draft_id"], "d1");
    }
}
