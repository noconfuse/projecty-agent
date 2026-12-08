//! 企业微信智能机器人**长连接**（WebSocket）：免公网域名的收发通道 ——
//! 群里 @ 机器人的消息、卡片按钮回调从这里推下来；回复 / 主动播报也从这里发出去。
//!
//! 协议是官方 `wecom-aibot-sdk`（Python / Node）那套 JSON 帧，没有 Rust SDK ——
//! 这里是照 Python SDK 0.1.7 的行为抄的**最小实现**：
//! 1. 拨 `wss://openws.work.weixin.qq.com`，发 `aibot_subscribe`（body = bot_id + secret）
//!    认证，回包 `errcode == 0` 才算上线（**认证成功后才启心跳**）；
//! 2. 心跳 30s 一帧 `ping`（req_id = `ping_<毫秒>`），回包同 req_id 前缀；
//!    连续 [`MAX_MISSED_PONG`] 次没回 = 连接已死（断网/合盖时 TCP 自己几小时都不报错）；
//! 3. 收：`aibot_msg_callback`（消息）/ `aibot_event_callback`（事件，含卡片按钮
//!    `template_card_event` 与被踢下线的 `disconnected_event`）；
//! 4. 发：被动回复 `aibot_respond_msg`（**复用回调帧的 req_id**，5s 内等 ack）；
//!    主动发送 `aibot_send_msg`（自生成 req_id，body 带 chatid）—— 定时播报走这条；
//! 5. `disconnected_event` = 被新连接踢下线 —— **不自动重连**（重连 = 互踢死循环），
//!    状态报错后挂起，等配置热加载（abort → 重 spawn）来救。
//!
//! ⚠️ **单宿主**：一个 Bot 只许一条长连接在线（新连接把旧的踢下去）—— 配置段注释
//!    已经拦用户（多台机器别配同一个 bot_id），这里不再检测。
//! ⚠️ 长连接**不走系统代理**（tokio-tungstenite 不带代理协商），同飞书侧的口径。
//! ⚠️ **同一回调的多条回复必须顺序 await，不许并发** —— 被动回复复用回调帧的
//!    req_id，ack 按 req_id 对账，并发两条会让 pending 表互相覆盖（官方 SDK 为此
//!    给同 req_id 建了串行队列；我们这里编排层本来就是顺序处理一条消息，不引队列）。

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;

use crate::im::reconnect;
use crate::json;

/// 企微智能机器人的长连接地址（固定，不像飞书要拿凭证换接入点）。
const WS_URL: &str = "wss://openws.work.weixin.qq.com";

/// 心跳周期（官方 SDK 默认 30s）。
const HEARTBEAT_EVERY: Duration = Duration::from_secs(30);
/// 连续几次心跳没回 = 连接已死（官方 SDK 同款 = 2）。
///
/// 这是**故意**不跟 [`reconnect::IDLE_FACTOR`]（=3）并的：那两家是自己拍的空闲阈值，
/// 这个数字是厂商 SDK 文档里的协议事实。
const MAX_MISSED_PONG: u32 = 2;
/// 发送帧等 ack 的超时（官方 SDK = 5s）。
const ACK_TIMEOUT: Duration = Duration::from_secs(5);

/// 长连接推下来、需要上层关心的东西。
#[derive(Debug)]
pub enum WsEvent {
    /// 有人 @ 了机器人（群聊）或直接跟它说话（单聊）—— 智能机器人只推这两种。
    Mention(MentionEvent),
    /// 模板卡片按钮点击（template_card_event）。
    Card(CardEvent),
}

/// 一条发给机器人的消息。
#[derive(Debug, Clone)]
pub struct MentionEvent {
    /// 消息 id —— 去重靠它（断线重投会带同一个 msgid）。
    pub msgid: String,
    /// 群聊的 chatid；单聊为空串。
    pub chat_id: String,
    /// `single`（单聊）/ `group`（群聊）。
    pub chattype: String,
    /// 发送者的 userid。
    pub from_userid: String,
    /// 正文。text / voice（语音已转文字）取内容；image / file / mixed 是 `[image]` 这类占位。
    pub text: String,
    /// 回调帧的 req_id —— 被动回复（`aibot_respond_msg`）必须原样带上。
    pub req_id: String,
}

/// 一次模板卡片按钮点击。
#[derive(Debug, Clone)]
pub struct CardEvent {
    /// 事件帧的 msgid —— 去重靠它。
    pub msgid: String,
    pub chat_id: String,
    /// 点按钮的人的 userid（`from.userid`）—— 群里选项卡只认发起人答，用它校验。
    pub from_userid: String,
    /// 按钮的 key（发卡时 `button_list[].key` 挂的业务数据）。
    ///
    /// ⚠️⚠️ 官方事件体是**两层嵌套**：`event.eventtype = "template_card_event"`，
    ///    按钮 key 在 `event.template_card_event.event_key` 里。
    ///    2026-10-26 之前这里读的是 `event.response_code`（那个字段只在「主动回复 URL」
    ///    场景里有）⇒ key 恒空 ⇒ 群里点选项只看到企微弹个 ok，agent 那边一直等到超时。
    pub event_key: String,
    /// 卡片的 `task_id`（我们发卡时塞的就是 qid）—— key 认不出来时兜底 / 打日志用。
    pub task_id: String,
    /// **事件回调帧**的 `req_id` —— 更新卡片（`aibot_respond_update_msg`）必须原样带上，
    /// 且只能用于 `template_card_event`（普通消息走的是 `aibot_msg_callback` 那个 req_id）。
    /// 官方要求事件回调后 **5 秒内**发，超时就没法改卡了。
    pub req_id: String,
}

/// 发送句柄：bot 层拿它回消息 / 发播报。读任务把 ack 按 req_id 对账回来。
///
/// 实现：写端只有一个（ws sink 不能克隆）⇒ 所有发送都过 mpsc 汇到写任务；
/// ack 等待表 `pending`（req_id → oneshot）由读任务在收到回包时 resolve。
#[derive(Clone)]
pub struct WecomHandle {
    tx: mpsc::Sender<Value>,
    pending: Arc<Mutex<HashMap<String, oneshot::Sender<Result<Value, String>>>>>,
}

/// 「当前在线句柄」槽：认证成功填入、断开清空。给时钟驱动的定时播报用 ——
/// 句柄平时只随事件回调出现，播报要发消息时得有个地方拿到活着的它。
/// 取到 `None` = 机器人不在线（长连接还没接上 / 掉了），播报按失败记。
pub type HandleSlot = Arc<Mutex<Option<WecomHandle>>>;

impl WecomHandle {
    /// 发一帧并等 ack（[`ACK_TIMEOUT`] 超时）。`cmd` + `req_id` + `body` 组帧。
    async fn call(&self, cmd: &str, req_id: String, body: Value) -> Result<Value> {
        let (ack_tx, ack_rx) = oneshot::channel();
        // 先注册再发：写任务发出去的下一瞬回包就可能到读任务，顺序反了会丢 ack。
        self.pending.lock().unwrap().insert(req_id.clone(), ack_tx);
        let frame = json!({ "cmd": cmd, "headers": { "req_id": req_id }, "body": body });
        if self.tx.send(frame).await.is_err() {
            self.pending.lock().unwrap().remove(&req_id);
            bail!("长连接写端已关闭（正在重连？），消息发不出去");
        }
        match tokio::time::timeout(ACK_TIMEOUT, ack_rx).await {
            Ok(Ok(Ok(v))) => Ok(v),
            Ok(Ok(Err(why))) => bail!("企微回绝：{why}"),
            Ok(Err(_)) => bail!("长连接断了（ack 通道被丢），消息发不出去"),
            Err(_) => {
                // 超时的 entry 得清掉：失败路径常拿同一个 req_id 再发一帧
                // （比如换卡失败后补一句文本），残留 entry 会让迟到的旧 ack 串到新等待上。
                self.pending.lock().unwrap().remove(&req_id);
                bail!("等企微 ack 超时（{ACK_TIMEOUT:?}）")
            }
        }
    }

    /// 被动回复一条消息（文本/markdown）。复用回调帧的 req_id。
    pub async fn reply_text(&self, req_id: &str, content: &str) -> Result<()> {
        self.call(
            "aibot_respond_msg",
            req_id.to_owned(),
            json!({ "msgtype": "markdown", "markdown": { "content": content } }),
        )
        .await?;
        Ok(())
    }

    /// **替换**触发回调的那张模板卡片（`template_card_event` 专用）。
    ///
    /// `req_id` 必须是**事件回调帧**里那个；普通消息的 req_id 走 [`Self::reply_text`]，别混用。
    /// 只有这条命令能让「点过的选项卡」变样 —— 不更新的话企微只会弹一个 `ok`，
    /// 卡片照旧一排可点按钮，人看不出这题已经答了（2026-10-27 用户报的）。
    pub async fn update_card(&self, req_id: &str, card: Value) -> Result<()> {
        self.call(
            "aibot_respond_update_msg",
            req_id.to_owned(),
            json!({ "response_type": "update_template_card", "template_card": card }),
        )
        .await?;
        Ok(())
    }

    /// **主动发送**（不依附任何回调）—— 定时播报走这条。chatid 群聊填 chatid、
    /// 单聊填 userid。
    pub async fn send_markdown(&self, chatid: &str, content: &str) -> Result<()> {
        self.call(
            "aibot_send_msg",
            req_id("aibot_send_msg"),
            json!({ "chatid": chatid, "msgtype": "markdown", "markdown": { "content": content } }),
        )
        .await?;
        Ok(())
    }

    /// **主动发送**一条文本（`PlatformHandle::send_text` 的企微实现）。
    /// 就是 `send_markdown` 的别名 —— 企微没有独立 text 类型，markdown 就是它的文本。
    pub async fn send_text(&self, chatid: &str, content: &str) -> Result<()> {
        self.send_markdown(chatid, content).await
    }

    /// **主动发送**一张模板卡片（`PlatformHandle::send_card` 的企微实现）。
    pub async fn send_card(&self, chatid: &str, card: Value) -> Result<()> {
        self.call(
            "aibot_send_msg",
            req_id("aibot_send_msg"),
            json!({ "chatid": chatid, "msgtype": "template_card", "template_card": card }),
        )
        .await?;
        Ok(())
    }

    // ───────────────────────── 流式消息（msgtype=stream） ─────────────────────────
    //
    // 群机器人「@ 即会话」之后 agent 的输出靠它回群：第一次回一帧 stream（带自生成的
    // `stream.id`）⇒ 群里立刻出现「正在思考…」；之后把**全量文本**一帧帧推上去，
    // 最后一帧 `finish=true` 定稿。
    //
    // ⚠️⚠️ **待复核（2026-10-23）**：长连接模式下「主动推送流式更新」具体走哪条命令，
    //     官方文档只说了「不再有流式刷新回调，开发者需主动推送流式更新内容，直到
    //     finish=true」，没给长连接形态的帧例。这里按最自然的解读实现：**后续更新复用
    //     触发回调的 req_id**、命令仍是 `aibot_respond_msg`（跟 `reply_text` 同一条），
    //     飞书侧已按官方文档逐字段核对，企微这条要有真环境才算数。
    //
    // 另外两个已核对的点：`stream.id` 由**我们自己生成**（首次回复时设定，后续复用）；
    // `content` 传**全量**文本（企微侧合并展示，不做 diff）。

    /// 起一条流式回复：给这次回调回一帧 `msgtype=stream`，群里立刻出现占位。
    /// 返回自生成的 `stream.id`。
    ///
    /// ⚠️ 形参叫 `cb_req_id` 而不是 `req_id`：后者是同文件里的**req_id 生成函数**，
    ///    参数同名会把函数遮住（`req_id("stream")` 直接编译不过）。
    pub async fn stream_start(&self, cb_req_id: &str, initial: &str) -> Result<String> {
        let id = req_id("stream");
        self.call(
            "aibot_respond_msg",
            cb_req_id.to_owned(),
            stream_frame(&id, initial, false),
        )
        .await?;
        Ok(id)
    }

    /// 推一帧全量文本（不等 ack —— 见 `send_frame` 的说明）。
    pub async fn stream_push(&self, req_id: &str, stream_id: &str, content: &str) -> Result<()> {
        self.send_frame(
            "aibot_respond_msg",
            req_id,
            stream_frame(stream_id, content, false),
        )
        .await
    }

    /// 收尾：`finish=true` + **最终全量文本**，卡片定稿。
    /// 这一帧等 ack（整条流只发一次，值得确认）。
    pub async fn stream_finish(&self, req_id: &str, stream_id: &str, content: &str) -> Result<()> {
        self.call(
            "aibot_respond_msg",
            req_id.to_owned(),
            stream_frame(stream_id, content, true),
        )
        .await?;
        Ok(())
    }

    /// 发一帧**不等 ack**。
    ///
    /// 为什么流式推送要它：ack 表按 `req_id` 对账，而同一条流的所有帧复用**同一个**
    /// req_id —— 等 ack 的话每帧都要赌一次「企微到底还认不认这个 req_id」，
    /// 不认就白等 5 秒（`ACK_TIMEOUT`），几百毫秒一帧的节奏直接被拖死。
    /// 丢一帧不要紧：推的是**全量**文本，下一帧自然把内容补回来。
    async fn send_frame(&self, cmd: &str, req_id: &str, body: Value) -> Result<()> {
        let frame = json!({ "cmd": cmd, "headers": { "req_id": req_id }, "body": body });
        self.tx
            .send(frame)
            .await
            .map_err(|_| anyhow::anyhow!("长连接写端已关闭（正在重连？），流式帧发不出去"))
    }
}

/// 一帧流式消息的 body。
fn stream_frame(stream_id: &str, content: &str, finish: bool) -> Value {
    json!({
        "msgtype": "stream",
        "stream": { "id": stream_id, "finish": finish, "content": content }
    })
}

/// req_id 生成：`{prefix}_{uuid前16位}`（官方 SDK 同款格式）。
fn req_id(prefix: &str) -> String {
    format!("{prefix}_{:.16}", uuid::Uuid::new_v4().simple().to_string())
}

/// 跑长连接主循环 —— **永不返回**（断线内部重连；被踢则永久挂起），
/// 调用方把它 spawn 成后台任务。`state` 给机器人页报「连上没」（按 bot_id 分键，
/// key 带 `wecom:` 前缀跟飞书的 app_id 区分开）。
///
/// 「断开之后怎么办」（含「被 [`reconnect::Kicked`] 就别再重连」）全在
/// [`reconnect::retry_after`]。
pub async fn run<F, Fut>(
    cfg: crate::config::WecomConfig,
    state: &crate::im::ImState,
    handle_slot: HandleSlot,
    mut on_event: F,
) -> !
where
    F: FnMut(WsEvent, WecomHandle) -> Fut,
    Fut: Future<Output = ()>,
{
    let key = state_key(&cfg.bot_id);
    let mut backoff = reconnect::Backoff::new();
    loop {
        state.set_connecting(&key);
        let outcome = once(&cfg, state, &handle_slot, &mut on_event, &mut backoff).await;
        reconnect::retry_after(state, &key, "企微长连接", &mut backoff, outcome).await;
    }
}

/// ImState 的分键：带 `wecom:` 前缀，跟飞书的裸 app_id（`cli_` 前缀）区分开 ——
/// 状态、执行记录、界面的机器人过滤下拉全走这一个 key。
pub fn state_key(bot_id: &str) -> String {
    format!("wecom:{}", bot_id.trim())
}

/// 一次连接的生命周期：握手 → 认证 → 收发，直到出错 / 被关 / 被踢。
/// `backoff` 在认证成功后 [`reconnect::Backoff::reset`]（只有稳定上线过才配清零）。
async fn once<F, Fut>(
    cfg: &crate::config::WecomConfig,
    state: &crate::im::ImState,
    handle_slot: &HandleSlot,
    on_event: &mut F,
    backoff: &mut reconnect::Backoff,
) -> Result<()>
where
    F: FnMut(WsEvent, WecomHandle) -> Fut,
    Fut: Future<Output = ()>,
{
    let (stream, _) = tokio_tungstenite::connect_async(WS_URL)
        .await
        .context("wss 握手失败")?;
    let (mut sink, mut stream) = stream.split();

    // 写端只有一份 ⇒ 心跳、业务发送、认证帧全经这个 channel 汇到写任务。
    let (tx, mut rx) = mpsc::channel::<Value>(32);
    let writer = tokio::spawn(async move {
        while let Some(frame) = rx.recv().await {
            if sink
                .send(Message::Text(frame.to_string().into()))
                .await
                .is_err()
            {
                break;
            }
        }
    });

    // 认证：连上立刻发 aibot_subscribe（先让读循环跑起来再发，回包才有人收）。
    let auth_req = req_id("aibot_subscribe");
    tx.send(json!({
        "cmd": "aibot_subscribe",
        "headers": { "req_id": auth_req },
        "body": { "bot_id": cfg.bot_id.trim(), "secret": cfg.secret.trim() },
    }))
    .await
    .context("认证帧发不出去")?;

    let pending: Arc<Mutex<HashMap<String, oneshot::Sender<Result<Value, String>>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let handle = WecomHandle {
        tx: tx.clone(),
        pending: pending.clone(),
    };
    let key = state_key(&cfg.bot_id);

    // 读循环：认证回包到了才启心跳、置 Online；之后心跳/ack/事件各就各位。
    let mut authed = false;
    let mut heartbeat: Option<tokio::task::JoinHandle<()>> = None;
    let mut missed_pong = 0u32;
    // 心跳帧多久没来回包算丢：发完 ping 后等 HEARTBEAT_EVERY 再检查（官方同款：
    // 每周期发前清点，连续 MAX_MISSED_PONG 次 = 死）。这里用「读超时」实现 ——
    // 一个心跳周期内**任何帧都没来**才计一次 miss（有流量 = 连接活着）。
    let result: Result<()> = loop {
        let msg = match tokio::time::timeout(HEARTBEAT_EVERY, stream.next()).await {
            Ok(Some(Ok(m))) => m,
            Ok(Some(Err(e))) => break Err(anyhow::anyhow!("wss 读失败：{e}")),
            Ok(None) => break Err(anyhow::anyhow!("wss 被对端关闭")),
            Err(_) => {
                if !authed {
                    break Err(anyhow::anyhow!("{HEARTBEAT_EVERY:?} 没等到认证回包"));
                }
                missed_pong += 1;
                if missed_pong >= MAX_MISSED_PONG {
                    break Err(anyhow::anyhow!(
                        "连续 {MAX_MISSED_PONG} 个心跳周期没有任何帧（心跳丢失，多半是断网/合盖）"
                    ));
                }
                continue;
            }
        };
        let Message::Text(text) = msg else { continue }; // Ping/Pong/Binary 不关心
        let Ok(frame) = serde_json::from_str::<Value>(&text) else {
            tracing::debug!(raw = %text, "企微推了一帧非 JSON，忽略");
            continue;
        };
        // 有流量 = 连接活着，miss 清零（ping 回包只是其中一种流量）。
        missed_pong = 0;

        let frame_req_id = frame_req_id(&frame);
        // 发送帧的 ack：按 req_id 对账，resolve 掉等待中的 call。
        if !frame_req_id.is_empty() {
            if let Some(ack_tx) = pending.lock().unwrap().remove(&frame_req_id) {
                let errcode = json::int(&frame, "errcode", 0);
                let r = if errcode == 0 {
                    Ok(frame.get("body").cloned().unwrap_or(Value::Null))
                } else {
                    let errmsg = frame
                        .get("errmsg")
                        .and_then(Value::as_str)
                        .unwrap_or("未知错误");
                    Err(format!("{errmsg}（errcode {errcode}）"))
                };
                let _ = ack_tx.send(r);
                continue;
            }
        }

        match classify(&frame, &frame_req_id) {
            Incoming::Authed => {
                authed = true;
                backoff.reset();
                tracing::info!(bot = %cfg.bot_id, "企微长连接已上线");
                state.set_online(&key);
                // 句柄上架：定时任务跑完要「发回当初派活的那个群」，那一刻手上只有
                // bot_key（`Job.origin`）⇒ 句柄得挂到 `ImState` 上。
                *handle_slot.lock().unwrap() = Some(handle.clone());
                state.set_handle(&key, crate::im::PlatformHandle::Wecom(handle.clone()));
                // 认证成功后才启心跳（官方同款）：周期发 ping，写端死了心跳任务自己退出。
                let hb_tx = tx.clone();
                heartbeat = Some(tokio::spawn(async move {
                    let mut tick = tokio::time::interval(HEARTBEAT_EVERY);
                    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    loop {
                        tick.tick().await;
                        let ping =
                            json!({ "cmd": "ping", "headers": { "req_id": req_id("ping") } });
                        if hb_tx.send(ping).await.is_err() {
                            break;
                        }
                    }
                }));
            }
            Incoming::AuthFailed(why) => break Err(anyhow::anyhow!("认证失败：{why}")),
            Incoming::Pong => {}
            Incoming::Kicked => break Err(reconnect::Kicked.into()),
            Incoming::ChatSeen(cid) => {
                tracing::info!(bot = %cfg.bot_id, chat_id = %cid, "发现群（进群事件）");
                state.note_chat(&key, &cid);
            }
            Incoming::Event(ev) => {
                // 回调立刻交出去（编排层自己会 spawn）—— 读循环别被业务拖住，
                // 心跳回包 / 发送 ack 还在路上。
                on_event(ev, handle.clone()).await;
            }
            Incoming::Ignore => {}
        }
    };

    if let Some(h) = heartbeat {
        h.abort();
    }
    writer.abort();
    // 断线时把等 ack 的 call 全部放掉（oneshot 直接 drop，call 侧报「连接断了」）。
    pending.lock().unwrap().clear();
    // 句柄下架：槽里不留死句柄（旧 handle 的 tx 随 writer 死亡已发不出去）。
    handle_slot.lock().unwrap().take();
    state.clear_handle(&key);
    result
}

/// 帧上 req_id 的提取：`headers.req_id` 优先，顶层 `req_id` 兜底（官方 SDK 同款）。
fn frame_req_id(frame: &Value) -> String {
    frame
        .pointer("/headers/req_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| json::opt_text(frame, "req_id"))
        .unwrap_or("")
        .to_owned()
}

/// 一帧非 ack 的下行流量归到哪类（ack 已经在读循环里先按 req_id 对账掉了）。
enum Incoming {
    /// 认证成功。
    Authed,
    /// 认证失败（errmsg 带上）。
    AuthFailed(String),
    /// 心跳回包。
    Pong,
    /// 被新连接踢下线。
    Kicked,
    /// 被动发现了一个群的 chatid（进群 / 进入会话事件）—— 不用走编排层，
    /// 读循环顺手记进 seen_chats 就行（配置面板的「发现群」靠它）。
    ChatSeen(String),
    /// 业务事件（消息 / 卡片按钮）。
    Event(WsEvent),
    /// 跟咱无关，静默。
    Ignore,
}

fn classify(frame: &Value, req_id: &str) -> Incoming {
    // 认证回包：req_id 前缀 aibot_subscribe。
    if req_id.starts_with("aibot_subscribe") {
        return if frame.get("errcode").and_then(Value::as_i64) == Some(0) {
            Incoming::Authed
        } else {
            let errmsg = frame
                .get("errmsg")
                .and_then(Value::as_str)
                .unwrap_or("未知错误");
            Incoming::AuthFailed(errmsg.to_owned())
        };
    }
    // 心跳回包：req_id 前缀 ping。
    if req_id.starts_with("ping") {
        return Incoming::Pong;
    }

    let body = frame.get("body").cloned().unwrap_or(Value::Null);
    let msgtype = json::text(&body, "msgtype");

    if msgtype == "event" {
        let event = body.get("event").cloned().unwrap_or(Value::Null);
        // 官方字段是 eventtype，兼容旧的 event_type。
        let event_type = event
            .get("eventtype")
            .or_else(|| event.get("event_type"))
            .and_then(Value::as_str)
            .unwrap_or("");
        return match event_type {
            "disconnected_event" => Incoming::Kicked,
            "template_card_event" => {
                // 按钮 key 在**下一层**：`event.template_card_event.event_key`
                // （官方 EventPayload 就是这么套的）。`event_key` / `response_code`
                // 在 event 这一层也认，兜住老写法 / 别家 SDK 的字段名。
                let card = event.get("template_card_event");
                let pick = |k: &str| -> String {
                    card.and_then(|c| c.get(k))
                        .or_else(|| event.get(k))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned()
                };
                Incoming::Event(WsEvent::Card(CardEvent {
                    msgid: json::text(&body, "msgid").to_owned(),
                    chat_id: json::text(&body, "chatid").to_owned(),
                    from_userid: from_userid(&body),
                    event_key: pick("event_key"),
                    task_id: pick("task_id"),
                    req_id: req_id.to_owned(),
                }))
            }
            // add_to_chat（被拉进群）/ enter_chat：事件里带 chatid —— 企微没有
            // 「列出所在群」接口，这就是配置面板「发现群」的数据源，别丢。
            "add_to_chat" | "enter_chat" => {
                let chatid = json::text(&event, "chatid");
                if chatid.is_empty() {
                    Incoming::Ignore
                } else {
                    Incoming::ChatSeen(chatid.to_owned())
                }
            }
            // feedback_event 等：现在用不上，静默。
            other => {
                tracing::debug!(event_type = other, "企微事件（暂不处理）");
                Incoming::Ignore
            }
        };
    }

    if matches!(msgtype, "text" | "image" | "voice" | "file" | "mixed") {
        let text = match msgtype {
            "text" => body
                .pointer("/text/content")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            "voice" => body
                .pointer("/voice/content")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            other => format!("[{other}]"),
        };
        return Incoming::Event(WsEvent::Mention(MentionEvent {
            msgid: json::text(&body, "msgid").to_owned(),
            chat_id: json::text(&body, "chatid").to_owned(),
            chattype: json::text(&body, "chattype").to_owned(),
            from_userid: from_userid(&body),
            text,
            req_id: req_id.to_owned(),
        }));
    }

    Incoming::Ignore
}

/// 发送者 userid：`from.userid`（官方文档形态）优先，`from_userid` 平铺兜底。
fn from_userid(body: &Value) -> String {
    body.pointer("/from/userid")
        .and_then(Value::as_str)
        .or_else(|| json::opt_text(body, "from_userid"))
        .unwrap_or("")
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 一帧流式消息的形状：`msgtype=stream` + `stream.{id,finish,content}`。
    /// `id` 由我们自己生成（首次回复设定、后续复用），`content` 是**全量**文本
    /// （企微侧合并展示，不做 diff）—— 这两条是协议的骨头，钉住。
    #[test]
    fn stream_frame_carries_id_finish_and_full_content() {
        let mid = stream_frame("stream_abc", "已经想了一半", false);
        assert_eq!(mid["msgtype"], "stream");
        assert_eq!(mid["stream"]["id"], "stream_abc");
        assert_eq!(mid["stream"]["finish"], false);
        assert_eq!(mid["stream"]["content"], "已经想了一半");

        let last = stream_frame("stream_abc", "全部想完了", true);
        assert_eq!(last["stream"]["finish"], true, "最后一帧必须 finish");
        assert_eq!(
            last["stream"]["content"], "全部想完了",
            "finish 那帧要带最终全文（企微不做 diff）"
        );
    }

    /// 组一帧下行 JSON。
    fn frame(cmd: &str, req_id: &str, body: Value) -> Value {
        json!({ "cmd": cmd, "headers": { "req_id": req_id }, "body": body })
    }

    /// 群里 @ 机器人的文本消息：各字段落位，req_id 留给被动回复用。
    #[test]
    fn group_text_message_is_parsed_as_mention() {
        let f = frame(
            "aibot_msg_callback",
            "req_42",
            json!({
                "msgid": "m1", "aibotid": "bot_a", "chattype": "group",
                "from": { "userid": "zhangsan" }, "msgtype": "text",
                "chatid": "wr_1", "create_time": 1700000000,
                "text": { "content": "帮我建个任务：周五前发版" }
            }),
        );
        let Incoming::Event(WsEvent::Mention(m)) = classify(&f, &frame_req_id(&f)) else {
            panic!("群文本消息该产出 Mention");
        };
        assert_eq!(m.msgid, "m1");
        assert_eq!(m.chat_id, "wr_1");
        assert_eq!(m.chattype, "group");
        assert_eq!(m.from_userid, "zhangsan");
        assert_eq!(m.text, "帮我建个任务：周五前发版");
        assert_eq!(m.req_id, "req_42", "被动回复就靠这个 req_id");
    }

    /// 非文本消息给占位（对齐飞书侧的 `[image]` 口径）。
    #[test]
    fn image_message_gets_a_placeholder() {
        let f = frame(
            "aibot_msg_callback",
            "req_1",
            json!({
                "msgid": "m2", "chattype": "group", "from": { "userid": "u" },
                "msgtype": "image", "chatid": "wr_1",
                "image": { "url": "https://x", "aeskey": "k" }
            }),
        );
        let Incoming::Event(WsEvent::Mention(m)) = classify(&f, &frame_req_id(&f)) else {
            panic!("图片消息也该产出 Mention（占位文本）");
        };
        assert_eq!(m.text, "[image]");
    }

    /// 语音消息取转写文本。
    #[test]
    fn voice_message_uses_transcribed_text() {
        let f = frame(
            "aibot_msg_callback",
            "req_1",
            json!({
                "msgid": "m3", "chattype": "single", "from": { "userid": "u" },
                "msgtype": "voice", "voice": { "content": "明天上午开个会" }
            }),
        );
        let Incoming::Event(WsEvent::Mention(m)) = classify(&f, &frame_req_id(&f)) else {
            panic!("语音消息该产出 Mention");
        };
        assert_eq!(m.text, "明天上午开个会");
        assert_eq!(m.chattype, "single");
        assert_eq!(m.chat_id, "", "单聊没有 chatid");
    }

    /// 卡片按钮点击：按钮 key 在 `event.template_card_event.event_key`（**两层嵌套**）。
    #[test]
    fn template_card_event_is_parsed() {
        let f = frame(
            "aibot_event_callback",
            "req_99",
            json!({
                "msgid": "ev_1", "msgtype": "event", "aibotid": "bot_a",
                "from": { "userid": "lisi" }, "chattype": "group", "chatid": "wr_1",
                "event": {
                    "eventtype": "template_card_event",
                    "template_card_event": {
                        "card_type": "button_interaction",
                        "task_id": "task_1",
                        "event_key": "{\"action\":\"ask\",\"qid\":\"ap-1\",\"choice\":\"A\"}"
                    }
                }
            }),
        );
        let Incoming::Event(WsEvent::Card(c)) = classify(&f, &frame_req_id(&f)) else {
            panic!("template_card_event 该产出 Card");
        };
        assert_eq!(
            c.event_key, "{\"action\":\"ask\",\"qid\":\"ap-1\",\"choice\":\"A\"}",
            "key 必须从嵌套那层取（读 response_code 就是恒空）"
        );
        assert_eq!(c.task_id, "task_1");
        assert_eq!(c.chat_id, "wr_1");
        assert_eq!(c.from_userid, "lisi", "点按钮的人要解析出来给选项卡校验身份");
        // 更新卡片要用**这一帧**的 req_id（不是自己生成的），必须带出来。
        assert_eq!(c.req_id, "req_99");
    }

    /// 被新连接踢下线 = Kicked（外层不重连）。
    #[test]
    fn disconnected_event_means_kicked() {
        let f = frame(
            "aibot_event_callback",
            "req_1",
            json!({ "msgid": "ev_2", "msgtype": "event",
                    "event": { "eventtype": "disconnected_event" } }),
        );
        assert!(matches!(classify(&f, &frame_req_id(&f)), Incoming::Kicked));
        // 旧字段名 event_type 也认。
        let f2 = frame(
            "aibot_event_callback",
            "req_1",
            json!({ "msgid": "ev_3", "msgtype": "event",
                    "event": { "event_type": "disconnected_event" } }),
        );
        assert!(matches!(
            classify(&f2, &frame_req_id(&f2)),
            Incoming::Kicked
        ));
    }

    /// 认证回包：errcode 0 = 上线；非 0 = 报出 errmsg。
    #[test]
    fn subscribe_reply_is_classified_by_errcode() {
        let ok = json!({ "headers": { "req_id": "aibot_subscribe_1" }, "errcode": 0 });
        assert!(matches!(
            classify(&ok, &frame_req_id(&ok)),
            Incoming::Authed
        ));

        let bad = json!({ "headers": { "req_id": "aibot_subscribe_2" }, "errcode": 40001,
                          "errmsg": "invalid secret" });
        let Incoming::AuthFailed(why) = classify(&bad, &frame_req_id(&bad)) else {
            panic!("认证失败该报 AuthFailed");
        };
        assert_eq!(why, "invalid secret");
    }

    /// 心跳回包归 Pong；feedback_event 这类暂不处理的事件归 Ignore。
    #[test]
    fn pong_and_unhandled_events_are_sorted() {
        let pong = json!({ "headers": { "req_id": "ping_1" }, "errcode": 0 });
        assert!(matches!(
            classify(&pong, &frame_req_id(&pong)),
            Incoming::Pong
        ));

        let fb = frame(
            "aibot_event_callback",
            "req_1",
            json!({ "msgid": "ev_4", "msgtype": "event", "event": { "eventtype": "feedback_event" } }),
        );
        assert!(matches!(
            classify(&fb, &frame_req_id(&fb)),
            Incoming::Ignore
        ));
    }

    /// 进群 / 进入会话事件带 chatid ⇒ 归 ChatSeen（「发现群」数据源）；
    /// 万一没带上 chatid 也别硬造，归 Ignore。
    #[test]
    fn join_chat_events_yield_chatid() {
        let add = frame(
            "aibot_event_callback",
            "req_1",
            json!({ "msgid": "ev_5", "msgtype": "event",
                    "event": { "eventtype": "add_to_chat", "chatid": "wr_42" } }),
        );
        let Incoming::ChatSeen(cid) = classify(&add, &frame_req_id(&add)) else {
            panic!("add_to_chat 该挖出 chatid");
        };
        assert_eq!(cid, "wr_42");

        let bare = frame(
            "aibot_event_callback",
            "req_2",
            json!({ "msgid": "ev_6", "msgtype": "event", "event": { "eventtype": "enter_chat" } }),
        );
        assert!(matches!(
            classify(&bare, &frame_req_id(&bare)),
            Incoming::Ignore
        ));
    }

    /// 状态分键带 wecom: 前缀（跟飞书裸 app_id 区分）。
    #[test]
    fn state_key_is_namespaced() {
        assert_eq!(state_key("bot_a"), "wecom:bot_a");
        assert_eq!(state_key(" bot_a "), "wecom:bot_a");
    }
}
