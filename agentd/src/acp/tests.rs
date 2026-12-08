//! `acp.rs` 阶段 0 的假 agent 测试。
//!
//! 不接任何真实 CLI：用 `tokio::io::duplex` 造一对内存流，一端跑 [`AcpConnection`]，
//! 另一端按 ACP 的形状吐 NDJSON —— 验证 §7 阶段 0 的四件事：
//! 流式 delta、权限应答、取消、坏帧跳过。

use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

use super::*;

/// 假 agent 读一帧（一行 NDJSON）。
///
/// ⚠️ 逐字节读到 `\n`，**不要**用 `BufReader::read_line` —— 那个会预读，把紧接着的下一帧
///    一起吞进缓冲区；cancel 测试里 connected 连发两帧，用 BufReader 第二帧必丢。
async fn read_frame(io: &mut DuplexStream) -> Value {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        io.read_exact(&mut byte).await.unwrap();
        if byte[0] == b'\n' {
            break;
        }
        line.push(byte[0]);
    }
    serde_json::from_slice(&line).unwrap_or_else(|e| panic!("坏帧: {line:?} / {e}"))
}

/// 假 agent 写一帧。
async fn send_frame(io: &mut DuplexStream, frame: Value) {
    let mut line = serde_json::to_string(&frame).unwrap();
    line.push('\n');
    io.write_all(line.as_bytes()).await.unwrap();
}

/// 一条 ACP 连接的标准握手：initialize + session/new。返回 sessionId。
async fn agent_handshake(io: &mut DuplexStream) {
    let init = read_frame(io).await;
    assert_eq!(init["method"], "initialize");
    assert_eq!(init["params"]["protocolVersion"], PROTOCOL_VERSION);
    // ACP 原生 elicitation：只声明 form，url 不声明。
    assert_eq!(init["params"]["clientCapabilities"]["elicitation"]["form"], json!({}));
    assert!(init["params"]["clientCapabilities"]["elicitation"]["url"].is_null());
    send_frame(
        io,
        json!({
            "jsonrpc": "2.0", "id": init["id"],
            "result": {
                "protocolVersion": PROTOCOL_VERSION,
                "agentCapabilities": { "loadSession": true },
                "agentInfo": { "name": "fake-agent", "version": "0.0.1" }
            }
        }),
    )
    .await;

    let new = read_frame(io).await;
    assert_eq!(new["method"], "session/new");
    send_frame(
        io,
        json!({
            "jsonrpc": "2.0", "id": new["id"],
            "result": { "sessionId": "sess_fake" }
        }),
    )
    .await;
}

fn session_update(update: Value) -> Value {
    json!({
        "jsonrpc": "2.0", "method": "session/update",
        "params": { "sessionId": "sess_fake", "update": update }
    })
}

/// 建一条 client ↔ 假 agent 的内存连接。
fn pair(policy: PermissionPolicy) -> (AcpConnection, DuplexStream) {
    let (client_io, agent_io) = tokio::io::duplex(64 * 1024);
    let (reader, writer) = tokio::io::split(client_io);
    (AcpConnection::new(reader, writer, policy), agent_io)
}

/// 带权限上报通道的连接（验证 AskUser 桥接）。
fn pair_with_ask(
    policy: PermissionPolicy,
) -> (AcpConnection, DuplexStream, PermissionAskRx) {
    let (client_io, agent_io) = tokio::io::duplex(64 * 1024);
    let (reader, writer) = tokio::io::split(client_io);
    let (ask_tx, ask_rx) = permission_ask_channel();
    (
        AcpConnection::with_ask_sink(reader, writer, policy, ask_tx),
        agent_io,
        ask_rx,
    )
}

/// 带权限 + elicitation 上报通道的连接（生产形态）。
fn pair_with_host_ask(
    policy: PermissionPolicy,
) -> (
    AcpConnection,
    DuplexStream,
    PermissionAskRx,
    ElicitationAskRx,
) {
    let (client_io, agent_io) = tokio::io::duplex(64 * 1024);
    let (reader, writer) = tokio::io::split(client_io);
    let (ask_tx, ask_rx) = permission_ask_channel();
    let (elicit_tx, elicit_rx) = elicitation_ask_channel();
    (
        AcpConnection::with_host_ask_sink(reader, writer, policy, ask_tx, elicit_tx, "standard"),
        agent_io,
        ask_rx,
        elicit_rx,
    )
}

#[tokio::test]
async fn full_turn_streams_chunks_tools_and_skips_bad_frames() {
    let (conn, mut agent_io) = pair(PermissionPolicy::AutoApprove);

    let agent = tokio::spawn(async move {
        // 先来一行非 JSON（模拟 startup banner / 半帧）：reader 必须跳过、不断连。
        agent_io.write_all(b"::: not json :::\n").await.unwrap();

        agent_handshake(&mut agent_io).await;

        let prompt = read_frame(&mut agent_io).await;
        assert_eq!(prompt["method"], "session/prompt");
        assert_eq!(prompt["params"]["prompt"][0]["text"], "写个函数");

        // 同一个 messageId 的两段增量 + 一条工具调用及其结果。
        send_frame(
            &mut agent_io,
            session_update(json!({
                "sessionUpdate": "agent_message_chunk",
                "messageId": "m1",
                "content": { "type": "text", "text": "我先" }
            })),
        )
        .await;
        send_frame(
            &mut agent_io,
            session_update(json!({
                "sessionUpdate": "agent_message_chunk",
                "messageId": "m1",
                "content": { "type": "text", "text": "看一下代码" }
            })),
        )
        .await;
        send_frame(
            &mut agent_io,
            session_update(json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "call_1",
                "title": "读取文件",
                "kind": "read",
                "status": "pending",
                "rawInput": { "path": "a.rs" }
            })),
        )
        .await;
        send_frame(
            &mut agent_io,
            session_update(json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call_1",
                "status": "completed",
                "content": [{ "type": "content", "content": { "type": "text", "text": "ok" } }]
            })),
        )
        .await;

        // prompt 的 result 才是一轮结束的判据。
        send_frame(
            &mut agent_io,
            json!({ "jsonrpc": "2.0", "id": prompt["id"], "result": { "stopReason": "end_turn" } }),
        )
        .await;
    });

    let init = conn.initialize().await.unwrap();
    assert_eq!(init.protocol_version, PROTOCOL_VERSION);
    assert!(init.load_session);
    assert_eq!(init.agent_name, "fake-agent");
    assert_eq!(conn.session_new("/tmp/ws", &[]).await.unwrap().0, "sess_fake");

    let mut events = Vec::new();
    let reason = tokio::time::timeout(Duration::from_secs(5), conn.prompt("sess_fake", "写个函数", &mut |e| events.push(e)))
        .await
        .expect("全流测试超时（可能读写没分离导致死锁）")
        .unwrap();
    assert_eq!(reason, StopReason::EndTurn);
    agent.await.unwrap();

    assert_eq!(
        events,
        vec![
            UpdateEvent::Chunk {
                id: Some("m1".into()),
                kind: crate::stream::KIND_TEXT,
                text: "我先".into(),
                append: false,
            },
            UpdateEvent::Chunk {
                id: Some("m1".into()),
                kind: crate::stream::KIND_TEXT,
                text: "看一下代码".into(),
                append: true,
            },
            UpdateEvent::ToolCall {
                id: "call_1".into(),
                title: "读取文件".into(),
                kind: Some("read".into()),
                raw_input: Some(json!({ "path": "a.rs" })),
            },
            UpdateEvent::ToolUpdate {
                id: "call_1".into(),
                status: ToolStatus::Completed,
                result: Some("ok".into()),
                is_error: false,
            },
        ]
    );
}

#[tokio::test]
async fn auto_approve_answers_permission_with_selected() {
    let (conn, mut agent_io) = pair(PermissionPolicy::AutoApprove);

    let agent = tokio::spawn(async move {
        agent_handshake(&mut agent_io).await;
        let prompt = read_frame(&mut agent_io).await;

        send_frame(
            &mut agent_io,
            session_update(json!({
                "sessionUpdate": "agent_message_chunk",
                "messageId": "m1",
                "content": { "type": "text", "text": "需要删一个文件" }
            })),
        )
        .await;
        send_frame(
            &mut agent_io,
            json!({
                "jsonrpc": "2.0", "id": 77, "method": "session/request_permission",
                "params": {
                    "sessionId": "sess_fake",
                    "toolCall": { "toolCallId": "call_2", "title": "删除文件", "kind": "edit", "status": "pending" },
                    "options": [
                        { "optionId": "reject", "name": "拒绝", "kind": "reject_once" },
                        { "optionId": "allow", "name": "允许", "kind": "allow_once" }
                    ]
                }
            }),
        )
        .await;

        // 反向请求必须被就地应答 —— 这就是读写分离的命门。
        let answer = read_frame(&mut agent_io).await;
        assert_eq!(answer["result"]["outcome"]["outcome"], "selected");
        assert_eq!(answer["result"]["outcome"]["optionId"], "allow");

        send_frame(
            &mut agent_io,
            json!({ "jsonrpc": "2.0", "id": prompt["id"], "result": { "stopReason": "end_turn" } }),
        )
        .await;
    });

    conn.initialize().await.unwrap();
    conn.session_new("/tmp/ws", &[]).await.unwrap();
    let reason = tokio::time::timeout(
        Duration::from_secs(5),
        conn.prompt("sess_fake", "删掉旧文件", &mut |_| {}),
    )
    .await
    .expect("权限应答测试超时（反向请求没人处理？）")
    .unwrap();
    assert_eq!(reason, StopReason::EndTurn);
    agent.await.unwrap();
}

#[tokio::test]
async fn cancel_answers_pending_permission_and_stops_turn() {
    let (conn, mut agent_io) = pair(PermissionPolicy::AskUser);

    let agent = tokio::spawn(async move {
        agent_handshake(&mut agent_io).await;
        let prompt = read_frame(&mut agent_io).await;

        send_frame(
            &mut agent_io,
            json!({
                "jsonrpc": "2.0", "id": 88, "method": "session/request_permission",
                "params": {
                    "sessionId": "sess_fake",
                    "options": [{ "optionId": "allow", "name": "允许", "kind": "allow_once" }]
                }
            }),
        )
        .await;

        // 等 cancel 发下来：先收到权限的 cancelled outcome，再收到 session/cancel 通知。
        let first = read_frame(&mut agent_io).await;
        assert_eq!(first["result"]["outcome"]["outcome"], "cancelled");
        let second = read_frame(&mut agent_io).await;
        assert_eq!(second["method"], "session/cancel");

        send_frame(
            &mut agent_io,
            json!({ "jsonrpc": "2.0", "id": prompt["id"], "result": { "stopReason": "cancelled" } }),
        )
        .await;
    });

    conn.initialize().await.unwrap();
    conn.session_new("/tmp/ws", &[]).await.unwrap();

    // cancel 与 prompt 并发：prompt 借走 &conn，canceller 也借 &conn —— 用 join! 让两者
    // 在同一个 task 里交错推进（AcpConnection 的方法都只借 &self，天然可并发）。
    let mut sink = |_: UpdateEvent| {};
    let (reason, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(
            conn.prompt("sess_fake", "危险操作", &mut sink),
            async {
                while conn.pending_permission_count() == 0 {
                    tokio::task::yield_now().await;
                }
                conn.cancel("sess_fake").await.unwrap();
                assert_eq!(
                    conn.pending_permission_count(),
                    0,
                    "cancel 后不该有悬挂的权限请求"
                );
            }
        )
    })
    .await
    .expect("取消测试超时");
    assert_eq!(reason.unwrap(), StopReason::Cancelled);
    agent.await.unwrap();
}

/// 端到端：AskUser 权限请求经 ask_rx 上报 → 用户选中 → resolve_permission 回包，
/// agent 收到 selected 后完成这一轮（2026-11-21 kimi 卡死回归）。
#[tokio::test]
async fn ask_permission_reported_and_resolved_unblocks_prompt() {
    let (conn, mut agent_io, mut ask_rx) = pair_with_ask(PermissionPolicy::AskUser);

    let agent = tokio::spawn(async move {
        agent_handshake(&mut agent_io).await;
        let prompt = read_frame(&mut agent_io).await;
        assert_eq!(prompt["method"], "session/prompt");

        // kimi 实测形状：toolCall.title + options[allow/reject]（这里补 display.detail）。
        send_frame(
            &mut agent_io,
            json!({
                "jsonrpc": "2.0", "id": 91, "method": "session/request_permission",
                "params": {
                    "sessionId": "sess_fake",
                    "toolCall": { "toolCallId": "call_1", "title": "查询任务列表", "kind": "fetch" },
                    "display": { "detail": "允许读取Projecty任务数据" },
                    "options": [
                        { "optionId": "reject", "name": "拒绝", "kind": "reject_once" },
                        { "optionId": "allow", "name": "允许", "kind": "allow_once" }
                    ]
                }
            }),
        )
        .await;

        // 等我们的应答：应是 selected + 用户选的 optionId。
        let answer = read_frame(&mut agent_io).await;
        assert_eq!(answer["result"]["outcome"]["outcome"], "selected");
        assert_eq!(answer["result"]["outcome"]["optionId"], "allow");

        send_frame(
            &mut agent_io,
            json!({ "jsonrpc": "2.0", "id": prompt["id"], "result": { "stopReason": "end_turn" } }),
        )
        .await;
    });

    conn.initialize().await.unwrap();
    conn.session_new("/tmp/ws", &[]).await.unwrap();

    let mut sink = |_: UpdateEvent| {};
    let reason = tokio::time::timeout(Duration::from_secs(5), async {
        // prompt 与「等上报 → 回包」并发。
        let prompt_fut = conn.prompt("sess_fake", "查任务", &mut sink);
        let bridge_fut = async {
            let ask = ask_rx.recv().await.expect("权限请求该被上报");
            assert_eq!(ask.title, "查询任务列表");
            assert_eq!(ask.detail, "允许读取Projecty任务数据");
            assert_eq!(ask.options.len(), 2);
            assert_eq!(ask.options[1].label, "允许");
            assert_eq!(ask.options[1].id, "allow");
            // 模拟用户点了「允许」（label），桥接层查映射得到 optionId，回包。
            let option_id = ask
                .options
                .iter()
                .find(|o| o.label == "允许")
                .map(|o| o.id.clone())
                .unwrap_or_default();
            assert!(conn.resolve_permission(ask.request_id, &option_id).await);
            assert_eq!(conn.pending_permission_count(), 0);
        };
        tokio::join!(prompt_fut, bridge_fut).0
    })
    .await
    .expect("权限问答测试超时")
    .unwrap();
    assert_eq!(reason, StopReason::EndTurn);
    agent.await.unwrap();
}

/// resolve_permission 收到伪造/过期的 optionId ⇒ 回 cancelled，不放行。
#[tokio::test]
async fn resolve_permission_rejects_unknown_option_id() {
    let (conn, mut agent_io, mut ask_rx) = pair_with_ask(PermissionPolicy::AskUser);
    let agent = tokio::spawn(async move {
        agent_handshake(&mut agent_io).await;
        let prompt = read_frame(&mut agent_io).await;
        send_frame(
            &mut agent_io,
            json!({
                "jsonrpc": "2.0", "id": 92, "method": "session/request_permission",
                "params": {
                    "sessionId": "sess_fake",
                    "options": [{ "optionId": "allow", "name": "允许", "kind": "allow_once" }]
                }
            }),
        )
        .await;
        let answer = read_frame(&mut agent_io).await;
        assert_eq!(answer["result"]["outcome"]["outcome"], "cancelled");
        send_frame(
            &mut agent_io,
            json!({ "jsonrpc": "2.0", "id": prompt["id"], "result": { "stopReason": "cancelled" } }),
        )
        .await;
    });
    conn.initialize().await.unwrap();
    conn.session_new("/tmp/ws", &[]).await.unwrap();
    let mut sink = |_: UpdateEvent| {};
    tokio::time::timeout(Duration::from_secs(5), async {
        let prompt_fut = conn.prompt("sess_fake", "查任务", &mut sink);
        let bridge_fut = async {
            let ask = ask_rx.recv().await.expect("权限请求该被上报");
            assert!(conn.resolve_permission(ask.request_id, "FAKE_ID").await);
        };
        let _ = tokio::join!(prompt_fut, bridge_fut);
    })
    .await
    .expect("测试超时");
    agent.await.unwrap();
}

#[test]
fn permission_option_display_is_chinese_for_standard_kinds() {
    let std = PermissionOption {
        id: "allow".to_owned(), // kimi 实测：id 叫 allow，kind 才是 allow_once
        label: "Approve once".to_owned(),
        kind: "allow_once".to_owned(),
    };
    let (label, desc) = std.display();
    assert_eq!(label, "允许这一次");
    assert_eq!(desc, "只放行这次工具调用");

    let always = PermissionOption {
        id: "allow_always".to_owned(),
        label: "Approve for this session".to_owned(),
        kind: "allow_always".to_owned(),
    };
    assert_eq!(always.display().0, "允许本会话");

    // agent 自定义的非标准项不能翻、不能猜：原样透传。
    let custom = PermissionOption {
        id: "my_custom".to_owned(),
        label: "自定义选项".to_owned(),
        kind: "custom".to_owned(),
    };
    assert_eq!(custom.display(), ("自定义选项".to_owned(), "custom".to_owned()));
}

/// ACP 原生 form elicitation：上报 → 用户答 → accept(content) 回包，prompt 才能结束。
#[tokio::test]
async fn form_elicitation_is_reported_and_answered() {
    let (conn, mut agent_io, _ask_rx, mut elicit_rx) =
        pair_with_host_ask(PermissionPolicy::AskUser);
    let agent = tokio::spawn(async move {
        agent_handshake(&mut agent_io).await;
        let prompt = read_frame(&mut agent_io).await;
        send_frame(
            &mut agent_io,
            json!({
                "jsonrpc": "2.0", "id": 77, "method": "elicitation/create",
                "params": {
                    "sessionId": "sess_fake",
                    "mode": "form",
                    "message": "这个重构怎么做？",
                    "requestedSchema": {
                        "type": "object",
                        "properties": {
                            "strategy": {
                                "type": "string",
                                "title": "策略",
                                "enum": ["conservative", "balanced", "aggressive"]
                            }
                        },
                        "required": ["strategy"]
                    }
                }
            }),
        )
        .await;
        let answer = read_frame(&mut agent_io).await;
        assert_eq!(answer["result"]["action"], "accept");
        assert_eq!(answer["result"]["content"]["strategy"], "balanced");
        send_frame(
            &mut agent_io,
            json!({ "jsonrpc": "2.0", "id": prompt["id"], "result": { "stopReason": "end_turn" } }),
        )
        .await;
    });
    conn.initialize().await.unwrap();
    conn.session_new("/tmp/ws", &[]).await.unwrap();
    let mut sink = |_: UpdateEvent| {};
    let reason = tokio::time::timeout(Duration::from_secs(5), async {
        let prompt_fut = conn.prompt("sess_fake", "重构", &mut sink);
        let bridge_fut = async {
            let ask = elicit_rx.recv().await.expect("elicitation 该被上报");
            assert_eq!(ask.message, "这个重构怎么做？");
            assert_eq!(ask.fields.len(), 1);
            assert_eq!(ask.fields[0].name, "strategy");
            assert!(ask.fields[0].required);
            assert!(conn
                .resolve_elicitation(
                    ask.request_id,
                    ElicitationAction::Accept,
                    Some(json!({ "strategy": "balanced" })),
                )
                .await);
        };
        tokio::join!(prompt_fut, bridge_fut).0
    })
    .await
    .expect("elicitation 测试超时")
    .unwrap();
    assert_eq!(reason, StopReason::EndTurn);
    agent.await.unwrap();
}

/// 未声明的 url 模式必须明确回 -32602，不能静默挂起或假装成功。
#[tokio::test]
async fn url_elicitation_is_rejected_as_invalid_params() {
    let (conn, mut agent_io, _ask_rx, mut elicit_rx) =
        pair_with_host_ask(PermissionPolicy::AskUser);
    let agent = tokio::spawn(async move {
        agent_handshake(&mut agent_io).await;
        let prompt = read_frame(&mut agent_io).await;
        send_frame(
            &mut agent_io,
            json!({
                "jsonrpc": "2.0", "id": 78, "method": "elicitation/create",
                "params": {
                    "requestId": 1,
                    "mode": "url",
                    "elicitationId": "oauth-1",
                    "url": "https://example.com/connect",
                    "message": "请授权"
                }
            }),
        )
        .await;
        let answer = read_frame(&mut agent_io).await;
        assert_eq!(answer["error"]["code"], -32602);
        send_frame(
            &mut agent_io,
            json!({ "jsonrpc": "2.0", "id": prompt["id"], "result": { "stopReason": "end_turn" } }),
        )
        .await;
    });
    conn.initialize().await.unwrap();
    conn.session_new("/tmp/ws", &[]).await.unwrap();
    let mut sink = |_: UpdateEvent| {};
    let reason = tokio::time::timeout(Duration::from_secs(5), async {
        let prompt_fut = conn.prompt("sess_fake", "继续", &mut sink);
        let no_ask = async {
            assert!(elicit_rx.recv().await.is_none());
        };
        tokio::join!(prompt_fut, no_ask).0
    })
    .await
    .expect("url elicitation 测试超时")
    .unwrap();
    assert_eq!(reason, StopReason::EndTurn);
    agent.await.unwrap();
}

/// agent 回了协议没定义的 stopReason（或干脆没回）：不能再吞成"正常结束"。
#[tokio::test]
async fn unknown_or_missing_stop_reason_is_not_end_turn() {
    let (conn, mut agent_io) = pair(PermissionPolicy::AutoApprove);

    let agent = tokio::spawn(async move {
        agent_handshake(&mut agent_io).await;
        // 第一轮：不认识的值；第二轮：字段缺失。
        for result in [
            json!({ "stopReason": "brand_new_thing" }),
            json!({}),
        ] {
            let prompt = read_frame(&mut agent_io).await;
            assert_eq!(prompt["method"], "session/prompt");
            send_frame(
                &mut agent_io,
                json!({ "jsonrpc": "2.0", "id": prompt["id"], "result": result }),
            )
            .await;
        }
    });

    conn.initialize().await.unwrap();
    conn.session_new("/tmp/ws", &[]).await.unwrap();
    let first = tokio::time::timeout(
        Duration::from_secs(5),
        conn.prompt("sess_fake", "hi", &mut |_| {}),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(first, StopReason::Unknown("brand_new_thing".to_owned()));

    let second = tokio::time::timeout(
        Duration::from_secs(5),
        conn.prompt("sess_fake", "again", &mut |_| {}),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(second, StopReason::Unknown("(未提供)".to_owned()));
    agent.await.unwrap();
}

#[test]
fn config_options_from_parses_all_select_options() {
    // opencode 的 session/new 实测形状（2026-11-20）：model + mode 两档。
    let resp = json!({
        "sessionId": "ses_x",
        "configOptions": [
            { "id": "mode", "name": "Mode", "type": "select", "currentValue": "primary",
              "options": [{"value": "primary", "name": "Primary"}] },
            { "id": "model", "name": "Model", "category": "model", "type": "select",
              "currentValue": "opencode/big-pickle",
              "options": [
                {"value": "opencode/big-pickle", "name": "OpenCode/Big Pickle"},
                {"value": "opencode-go/gpt-6-luna", "name": "OpenCode Go/GPT-6 Luna"}
              ] }
        ]
    });
    let got = config_options_from(&resp);
    assert_eq!(got.len(), 2, "model + mode 两档都收下");
    let model = config_option(&got, "model").expect("有 model 档");
    assert_eq!(model.current, "opencode/big-pickle");
    assert_eq!(model.options.len(), 2);
    assert_eq!(model.options[1].name, "OpenCode Go/GPT-6 Luna");
    assert!(config_option(&got, "mode").is_some());

    // thought_level 这种命名（各家 agent 报法不一）要能认出来是思考档。
    let thought = json!({
        "configOptions": [
            { "id": "thought_level", "name": "Thinking", "category": "thought_level",
              "type": "select", "currentValue": "medium",
              "options": [
                {"value":"off","name":"Thinking: off"},
                {"value":"high","name":"Thinking: high"}
              ] }
        ]
    });
    let got_thought = config_options_from(&thought);
    let effort = config_option(&got_thought, "thought_level").expect("有思考档");
    assert_eq!(effort.category, "thought_level");
    assert!(is_effort_id(&effort.id) && is_effort_id(&effort.category));
    assert!(!is_effort_id("model") && !is_effort_id("mode"));

    // 没报 configOptions / 空选项 ⇒ 空列表（前端据此不画胶囊，别造假清单）。
    assert!(config_options_from(&json!({ "sessionId": "s" })).is_empty());
    assert!(config_options_from(&json!({
        "configOptions": [{"id": "model", "currentValue": "x", "options": []}]
    }))
    .is_empty());
}

#[tokio::test]
async fn set_config_option_sends_the_right_frame() {
    // 起一个假 agent，握住它的那端看我们发的帧长什么样。
    // ⚠️ 必须用 pair()：单条 duplex 两端对打。之前用两条 duplex 交叉配线，
    //    client 的 writer 写进没人读的那端 ⇒ 双方互等、测试永久挂起。
    let (conn, mut agent_io) = pair(PermissionPolicy::AutoApprove);

    let agent = tokio::spawn(async move {
        agent_handshake(&mut agent_io).await;
        let set = read_frame(&mut agent_io).await;
        assert_eq!(set["method"], "session/set_config_option");
        assert_eq!(set["params"]["sessionId"], "sess_fake");
        assert_eq!(set["params"]["configId"], "model");
        assert_eq!(set["params"]["value"], "opencode-go/gpt-6-luna");
        send_frame(
            &mut agent_io,
            json!({"jsonrpc":"2.0","id":set["id"],"result":{"configOptions":[]}}),
        )
        .await;
    });

    conn.initialize().await.unwrap();
    conn.session_new("/tmp", &[]).await.unwrap();
    conn.set_config_option("sess_fake", "model", "opencode-go/gpt-6-luna")
        .await
        .unwrap();
    agent.await.unwrap();
}

#[tokio::test]
async fn session_load_sends_the_right_frame() {
    let (conn, mut agent_io) = pair(PermissionPolicy::AutoApprove);

    let agent = tokio::spawn(async move {
        // 握手要能解析出 loadSession: true，上层才敢复用 session id。
        let init = read_frame(&mut agent_io).await;
        send_frame(
            &mut agent_io,
            json!({
                "jsonrpc":"2.0","id":init["id"],
                "result":{
                    "protocolVersion":PROTOCOL_VERSION,
                    "agentCapabilities":{"loadSession":true},
                    "agentInfo":{"name":"fake-agent","version":"0.0.1"}
                }
            }),
        )
        .await;

        // 不调 session/new —— 直接 load 旧会话。
        let load = read_frame(&mut agent_io).await;
        assert_eq!(load["method"], "session/load");
        assert_eq!(load["params"]["sessionId"], "ses_old");
        assert_eq!(load["params"]["cwd"], "/work/dir");
        assert_eq!(load["params"]["mcpServers"], json!([]));
        send_frame(
            &mut agent_io,
            json!({"jsonrpc":"2.0","id":load["id"],"result":{"sessionId":"ses_old","configOptions":[]}}),
        )
        .await;
    });

    let init = conn.initialize().await.unwrap();
    assert!(init.load_session, "握手应解析出 agent 支持 session/load");
    conn.session_load("ses_old", "/work/dir", &[])
        .await
        .unwrap();
    agent.await.unwrap();
}

#[tokio::test]
async fn session_new_sends_dynamic_mcp_servers_in_acp_shape() {
    let (conn, mut agent_io) = pair(PermissionPolicy::AutoApprove);

    let agent = tokio::spawn(async move {
        let init = read_frame(&mut agent_io).await;
        send_frame(
            &mut agent_io,
            json!({
                "jsonrpc": "2.0", "id": init["id"],
                "result": {
                    "protocolVersion": PROTOCOL_VERSION,
                    "agentCapabilities": { "loadSession": true },
                    "agentInfo": { "name": "fake-agent", "version": "0.0.1" }
                }
            }),
        )
        .await;

        let new = read_frame(&mut agent_io).await;
        assert_eq!(new["method"], "session/new");
        let mcp = &new["params"]["mcpServers"];
        assert_eq!(mcp[0]["type"], "stdio");
        assert_eq!(mcp[0]["name"], "projecty");
        assert_eq!(mcp[0]["command"], "/Users/me/.projecty/bin/projecty-mcp");
        // ⚠️ args 必须显式发空数组：pi/cursor/qwen 的 zod 把它当必填，缺了整条 mcpServers
        // 就被 Invalid params 拒收（2026-11-21 真机复现）。别再给它加 skip_serializing_if。
        assert_eq!(mcp[0]["args"], json!([]));
        // ⚠️ ACP 的 env 是 [{name, value}]，不是配置文件那种 object map。
        assert_eq!(
            mcp[0]["env"][0],
            json!({"name": "PROJECTY_API_URL", "value": "http://localhost:5173"})
        );
        assert_eq!(
            mcp[0]["env"][1],
            json!({"name": "PROJECTY_API_KEY", "value": "k"})
        );
        send_frame(
            &mut agent_io,
            json!({"jsonrpc":"2.0","id":new["id"],"result":{"sessionId":"sess_mcp"}}),
        )
        .await;
    });

    conn.initialize().await.unwrap();
    let mcp = vec![AcpMcpServer::stdio(
        "projecty",
        "/Users/me/.projecty/bin/projecty-mcp",
        vec![
            ("PROJECTY_API_URL".to_owned(), "http://localhost:5173".to_owned()),
            ("PROJECTY_API_KEY".to_owned(), "k".to_owned()),
        ],
    )];
    assert_eq!(conn.session_new("/ws", &mcp).await.unwrap().0, "sess_mcp");
    agent.await.unwrap();
}

#[test]
fn mcp_stdio_always_serializes_args_and_env_even_when_empty() {
    // 回归钉子：codex-acp / cursor 等 adapter 的 zod 把 stdio 的 args 当必填。
    // 之前标了 skip_serializing_if = Vec::is_empty，stdio() 造出来的 args 恒空 ⇒ 帧里
    // 根本没 args 字段 ⇒ 各家 Invalid params 拒收 mcpServers（2026-11-21 真机复现）。
    let mcp = AcpMcpServer::stdio("projecty", "/bin/projecty-mcp", vec![]);
    let v = serde_json::to_value(&mcp).unwrap();
    assert_eq!(v["args"], json!([]), "空 args 也必须发 []，不能省略字段");
    assert_eq!(v["env"], json!([]), "空 env 同样发 []");
}

#[tokio::test]
async fn unknown_update_variants_do_not_crash() {
    let mut seen = HashMap::new();
    let mut seen_tools = HashSet::new();
    let params = json!({
        "sessionId": "s",
        "update": { "sessionUpdate": "a_brand_new_variant", "whatever": 1 }
    });
    assert!(decode_update(crate::agent_adapter::standard(), &params, &mut seen, &mut seen_tools).is_none());

    // usage_update 不进时间线，但作为 Meta 传上去给上层记账。
    let meta = decode_update(
        crate::agent_adapter::standard(),
        &json!({ "update": { "sessionUpdate": "usage_update", "usedTokens": 42 } }),
        &mut seen,
        &mut seen_tools,
    );
    assert!(matches!(meta, Some(UpdateEvent::Meta(_))));
}

#[test]
fn error_update_is_decoded_verbatim() {
    let mut seen = HashMap::new();
    let mut seen_tools = HashSet::new();
    // 标准 ACP 没有 error update，但部分 adapter 会推 ⇒ 原文收下，不翻译不加工。
    let ev = decode_update(
        crate::agent_adapter::standard(),
        &json!({
            "update": { "sessionUpdate": "error", "message": "401 Invalid credential" }
        }),
        &mut seen,
        &mut seen_tools,
    );
    assert_eq!(
        ev,
        Some(UpdateEvent::Error {
            text: "401 Invalid credential".to_owned()
        })
    );
    // 结尾 *_error 的变体同样认。
    let ev2 = decode_update(
        crate::agent_adapter::standard(),
        &json!({
            "update": { "sessionUpdate": "agent_error", "text": "model not found" }
        }),
        &mut seen,
        &mut seen_tools,
    );
    assert_eq!(
        ev2,
        Some(UpdateEvent::Error {
            text: "model not found".to_owned()
        })
    );
}

/// codex 报 MCP 工具的形状跟 Cursor 完全不同：首帧 title 就是 `mcp.projecty.me`，
/// rawInput 是 `{server,tool,arguments}` 包装层。统一归一成前端中文表认的名字，
/// 参数只留真正的 arguments —— 不再按客户端一个一个补。
#[test]
fn codex_mcp_tool_call_is_normalized() {
    let mut seen = HashMap::new();
    let mut seen_tools = HashSet::new();
    let ev = decode_update(
        crate::agent_adapter::adapter_for("codex").unwrap(),
        &json!({
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "call-codex-1",
                "title": "mcp.projecty.search_tasks",
                "kind": "other",
                "status": "pending",
                "rawInput": {
                    "server": "projecty",
                    "tool": "search_tasks",
                    "arguments": { "keyword": "MOYU-1" }
                }
            }
        }),
        &mut seen,
        &mut seen_tools,
    );
    match ev {
        Some(UpdateEvent::ToolCall { title, raw_input, .. }) => {
            assert_eq!(title, "mcp__projecty__search_tasks");
            assert_eq!(raw_input, Some(json!({ "keyword": "MOYU-1" })));
        }
        other => panic!("该归一成 MCP 工具名，实际 {other:?}"),
    }
}

/// 外部 agent 自己的工具（如 codex 的 Guardian Review）没有 MCP 包装层，
/// 名字和参数都原样给回 —— 归一不能误伤。
#[test]
fn non_mcp_tool_call_is_left_alone() {
    let mut seen = HashMap::new();
    let mut seen_tools = HashSet::new();
    let ev = decode_update(
        crate::agent_adapter::adapter_for("codex").unwrap(),
        &json!({
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "call-guardian",
                "title": "Guardian Review",
                "rawInput": { "threadId": "t-1" }
            }
        }),
        &mut seen,
        &mut seen_tools,
    );
    match ev {
        Some(UpdateEvent::ToolCall { title, raw_input, .. }) => {
            assert_eq!(title, "Guardian Review");
            assert_eq!(raw_input, Some(json!({ "threadId": "t-1" })));
        }
        other => panic!("外部工具该原样，实际 {other:?}"),
    }
}

/// Cursor 经 ACP 报来的工具首帧只有泛称「MCP: tool」+ 空 rawInput，真名在紧随其后
/// 的 `tool_call_update` 里（`title` / `rawInput.toolName`）。按 toolCallId 接上，
/// 时间线上从头到尾只画一行真名。
#[test]
fn cursor_tool_name_comes_from_the_following_update() {
    let mut seen = HashMap::new();
    let mut seen_tools = HashSet::new();
    let first = decode_update(
        crate::agent_adapter::adapter_for("cursor").unwrap(),
        &json!({
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "call-1",
                "title": "MCP: tool",
                "kind": "other",
                "status": "pending",
                "rawInput": {}
            }
        }),
        &mut seen,
        &mut seen_tools,
    );
    assert!(first.is_none(), "泛称首帧不该变成工具行");

    let second = decode_update(
        crate::agent_adapter::adapter_for("cursor").unwrap(),
        &json!({
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call-1",
                "title": "projecty: me",
                "rawInput": { "providerIdentifier": "projecty", "toolName": "me", "args": {} }
            }
        }),
        &mut seen,
        &mut seen_tools,
    );
    match second {
        Some(UpdateEvent::ToolCall {
            id, title, raw_input, ..
        }) => {
            assert_eq!(id, "call-1");
            assert_eq!(title, "mcp__projecty__me");
            assert_eq!(raw_input, Some(json!({})), "参数预览只留 args");
        }
        other => panic!("该发带真名的 ToolCall，实际 {other:?}"),
    }

    // 后续状态帧仍是 ToolUpdate，不会重复画一行。
    let third = decode_update(
        crate::agent_adapter::adapter_for("cursor").unwrap(),
        &json!({
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call-1",
                "status": "completed",
                "rawOutput": { "success": true }
            }
        }),
        &mut seen,
        &mut seen_tools,
    );
    assert!(matches!(third, Some(UpdateEvent::ToolUpdate { .. })));
}

#[tokio::test]
async fn jsonrpc_error_surfaces_message_not_raw_json() {
    let (conn, mut agent_io) = pair(PermissionPolicy::AutoApprove);
    let agent = tokio::spawn(async move {
        let init = read_frame(&mut agent_io).await;
        send_frame(
            &mut agent_io,
            json!({
                "jsonrpc": "2.0", "id": init["id"],
                "result": {
                    "protocolVersion": PROTOCOL_VERSION,
                    "agentCapabilities": { "loadSession": true },
                    "agentInfo": { "name": "fake-agent", "version": "0.0.1" }
                }
            }),
        )
        .await;
        let new = read_frame(&mut agent_io).await;
        send_frame(
            &mut agent_io,
            json!({"jsonrpc":"2.0","id":new["id"],"result":{"sessionId":"sess_fake"}}),
        )
        .await;
        // 读走 prompt 请求，回一条带 message 的 JSON-RPC error（reader 按 id 唤醒等待方）。
        let prompt = read_frame(&mut agent_io).await;
        assert_eq!(prompt["method"], "session/prompt");
        send_frame(
            &mut agent_io,
            json!({
                "jsonrpc": "2.0", "id": prompt["id"],
                "error": { "code": -32000, "message": "session is closed" }
            }),
        )
        .await;
    });

    conn.initialize().await.unwrap();
    let sid = conn.session_new("/tmp", &[]).await.unwrap().0;
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    let mut sink = move |ev: UpdateEvent| seen2.lock().unwrap().push(ev);
    let err = tokio::time::timeout(Duration::from_secs(3), conn.prompt(&sid, "hi", &mut sink))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(err, "session is closed", "要显示 agent 给的 message，不是整坨 JSON");
    assert!(!err.contains("code"), "不许把带 code 字段的 JSON 原文甩给用户");
    agent.await.unwrap();
}

/// 回归：ACP `session/load` 回放的历史不得漏进下一轮 prompt（2026-11-21 kimi 错乱）。
/// 同时验证思考与正文即使共用 messageId，也按 lane 分成两条各自 Push。
#[tokio::test]
async fn session_load_replay_does_not_leak_into_next_prompt() {
    let (conn, mut agent_io) = pair(PermissionPolicy::AutoApprove);

    let agent = tokio::spawn(async move {
        let init = read_frame(&mut agent_io).await;
        send_frame(
            &mut agent_io,
            json!({
                "jsonrpc": "2.0", "id": init["id"],
                "result": {
                    "protocolVersion": PROTOCOL_VERSION,
                    "agentCapabilities": { "loadSession": true },
                    "agentInfo": { "name": "fake-agent", "version": "0.0.1" }
                }
            }),
        )
        .await;

        // load：按 ACP 规范先回放整段历史，再回响应。
        let load = read_frame(&mut agent_io).await;
        assert_eq!(load["method"], "session/load");
        send_frame(
            &mut agent_io,
            session_update(json!({
                "sessionUpdate": "agent_message_chunk",
                "messageId": "old-mid",
                "content": { "type": "text", "text": "第一轮的旧回复" }
            })),
        )
        .await;
        send_frame(
            &mut agent_io,
            session_update(json!({
                "sessionUpdate": "agent_thought_chunk",
                "messageId": "old-mid",
                "content": { "type": "text", "text": "第一轮的旧思考" }
            })),
        )
        .await;
        send_frame(
            &mut agent_io,
            json!({"jsonrpc":"2.0","id":load["id"],"result":{"sessionId":"ses_old","configOptions":[]}}),
        )
        .await;

        // prompt：本轮真正的新输出（思考/正文故意共用 messageId）。
        let prompt = read_frame(&mut agent_io).await;
        assert_eq!(prompt["method"], "session/prompt");
        send_frame(
            &mut agent_io,
            session_update(json!({
                "sessionUpdate": "agent_thought_chunk",
                "messageId": "new-mid",
                "content": { "type": "text", "text": "第二轮的新思考" }
            })),
        )
        .await;
        send_frame(
            &mut agent_io,
            session_update(json!({
                "sessionUpdate": "agent_message_chunk",
                "messageId": "new-mid",
                "content": { "type": "text", "text": "第二轮的新回复" }
            })),
        )
        .await;
        send_frame(
            &mut agent_io,
            json!({"jsonrpc":"2.0","id":prompt["id"],"result":{"stopReason":"end_turn"}}),
        )
        .await;
    });

    conn.initialize().await.unwrap();
    conn.session_load("ses_old", "/work/dir", &[]).await.unwrap();

    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    let mut sink = move |ev: UpdateEvent| {
        if let UpdateEvent::Chunk { kind, text, append, .. } = ev {
            seen2.lock().unwrap().push((kind, text, append));
        }
    };
    conn.prompt("ses_old", "第二轮", &mut sink).await.unwrap();
    agent.await.unwrap();

    let events = seen.lock().unwrap();
    let all_text = events
        .iter()
        .map(|(_, t, _)| t.as_str())
        .collect::<Vec<_>>()
        .join("|");
    assert!(
        !all_text.contains("第一轮"),
        "load 的历史回放不能漏进本轮: {all_text}"
    );
    assert!(all_text.contains("第二轮的新回复"), "本轮正文必须收到: {all_text}");
    assert!(all_text.contains("第二轮的新思考"), "本轮思考必须收到: {all_text}");
    // 同 mid 的思考与正文要分成两条、各自首块 Push（append=false）。
    let think = events
        .iter()
        .find(|(k, _, _)| *k == crate::stream::KIND_THINK)
        .unwrap();
    let text = events
        .iter()
        .find(|(k, _, _)| *k == crate::stream::KIND_TEXT)
        .unwrap();
    assert!(!think.2, "思考首块应是 Push");
    assert!(!text.2, "正文首块应是 Push，不能被思考的 mid 抢先标记");
}

/// 回归：session/new 后 agent 推来的启动横幅（走 agent_message_chunk，与正文同形）不得
/// 漏进下一轮 prompt，否则横幅冒充唯一输出 ⇒ 假成功 + 误播完成音（2026-11-21 某 adapter
/// 那次）。runner 在 set_config 之后调 drain_updates 排空启动期 update，这里验证被排空后
/// 本轮只收到真正的正文。
#[tokio::test]
async fn startup_banner_drained_after_new_does_not_leak_into_prompt() {
    let (conn, mut agent_io) = pair(PermissionPolicy::AutoApprove);

    let agent = tokio::spawn(async move {
        let init = read_frame(&mut agent_io).await;
        send_frame(
            &mut agent_io,
            json!({
                "jsonrpc": "2.0", "id": init["id"],
                "result": {
                    "protocolVersion": PROTOCOL_VERSION,
                    "agentCapabilities": { "loadSession": false },
                    "agentInfo": { "name": "test-acp", "version": "0.0.35" }
                }
            }),
        )
        .await;

        // session/new：回响应后推一条启动横幅（真 agent 用 setTimeout(0)，我们直接发）。
        let new = read_frame(&mut agent_io).await;
        assert_eq!(new["method"], "session/new");
        send_frame(
            &mut agent_io,
            json!({"jsonrpc":"2.0","id":new["id"],"result":{"sessionId":"ses_test","configOptions":[]}}),
        )
        .await;
        send_frame(
            &mut agent_io,
            session_update(json!({
                "sessionUpdate": "agent_message_chunk",
                "messageId": "banner-mid",
                "content": { "type": "text", "text": "New version available: v1.6.0 (installed v0.83.0)" }
            })),
        )
        .await;

        // prompt：本轮真正的回答。
        let prompt = read_frame(&mut agent_io).await;
        assert_eq!(prompt["method"], "session/prompt");
        send_frame(
            &mut agent_io,
            session_update(json!({
                "sessionUpdate": "agent_message_chunk",
                "messageId": "answer-mid",
                "content": { "type": "text", "text": "这是真正的回答" }
            })),
        )
        .await;
        send_frame(
            &mut agent_io,
            json!({"jsonrpc":"2.0","id":prompt["id"],"result":{"stopReason":"end_turn"}}),
        )
        .await;
    });

    conn.initialize().await.unwrap();
    conn.session_new("/work/dir", &[]).await.unwrap();
    // runner 在 set_config 之后、prompt 之前排空启动期 update。
    conn.drain_updates();

    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    let mut sink = move |ev: UpdateEvent| {
        if let UpdateEvent::Chunk { text, .. } = ev {
            seen2.lock().unwrap().push(text);
        }
    };
    conn.prompt("ses_pi", "你好", &mut sink).await.unwrap();
    agent.await.unwrap();

    let all_text = seen.lock().unwrap().join("|");
    assert!(
        !all_text.contains("New version available"),
        "启动横幅不能在 drain 后漏进本轮: {all_text}"
    );
    assert!(all_text.contains("这是真正的回答"), "本轮正文必须收到: {all_text}");
}


/// Codex 把思考标题当独立 chunk 发，前面挂 `\n\n`；ACP 路径不走 `stream::Parser::feed`
/// 的 trim，必须在 decode 这一层削掉，否则展开的 think 块顶出一段幽灵空行。
#[test]
fn codex_thought_chunk_leading_blank_lines_are_trimmed() {
    let mut seen = HashMap::new();
    let mut seen_tools = HashSet::new();
    let thought = |text: &str| {
        json!({
            "update": {
                "sessionUpdate": "agent_thought_chunk",
                "messageId": "think-codex-1",
                "content": { "type": "text", "text": text }
            }
        })
    };

    let ev = decode_update(
        crate::agent_adapter::standard(),
        &thought("\n\n**Identifying relevant tool names**"),
        &mut seen,
        &mut seen_tools,
    );
    assert_eq!(
        ev,
        Some(UpdateEvent::Chunk {
            id: Some("think-codex-1".to_owned()),
            kind: crate::stream::KIND_THINK,
            text: "**Identifying relevant tool names**".to_owned(),
            append: false,
        })
    );

    // 后续 chunk append 时不 trim 内部换行，流式内容原样拼。
    let ev2 = decode_update(
        crate::agent_adapter::standard(),
        &thought("\n\n第二段"),
        &mut seen,
        &mut seen_tools,
    );
    assert!(matches!(
        ev2,
        Some(UpdateEvent::Chunk { append: true, text, .. }) if text == "\n\n第二段"
    ));
}

/// 纯换行 chunk 没内容：不画行，也别占 key —— 下一个 chunk 还得是新行（append=false）。
#[test]
fn blank_only_thought_chunk_does_not_claim_the_message_key() {
    let mut seen = HashMap::new();
    let mut seen_tools = HashSet::new();
    let thought = |text: &str| {
        json!({
            "update": {
                "sessionUpdate": "agent_thought_chunk",
                "messageId": "think-blank",
                "content": { "type": "text", "text": text }
            }
        })
    };

    assert!(decode_update(crate::agent_adapter::standard(), &thought("\n\n"), &mut seen, &mut seen_tools).is_none());
    let ev = decode_update(crate::agent_adapter::standard(), &thought("**Discovering prompts**"), &mut seen, &mut seen_tools);
    assert!(matches!(
        ev,
        Some(UpdateEvent::Chunk { append: false, text, .. }) if text == "**Discovering prompts**"
    ));
}
