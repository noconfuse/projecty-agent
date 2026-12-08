use super::*;

/// 瀑布图的生命周期：开段自动关上一段、模型条补用量（两种到账顺序）、
/// 失败标红、收尾搬出内存清空。
#[test]
fn trace_records_spans_and_takes_on_finish() {
    let s = status_with(&["c-trace"]);
    let tc = |i: u64, o: u64, c: u64| crate::assistant::TokenCounts {
        input: i,
        output: o,
        cached: c,
    };

    // ① 一次正常的模型调用：CompletionCall 关条并带用量
    s.trace_begin("r-trace", "model", "");
    s.trace_model_end("r-trace", Some(tc(100, 10, 50)), false);
    // ② 一次压缩：begin / end_kind 配对
    s.trace_begin("r-trace", "compact", "上下文压缩");
    s.trace_end_kind("r-trace", "compact");
    // ③ 失败 → 退避 → 下一次调用（先关后开，跟 assistant::run 同一顺序）
    s.trace_begin("r-trace", "model", "");
    s.trace_model_end("r-trace", None, true);
    s.trace_begin("r-trace", "retry", "退避 4s");
    // 兜底：开新模型条时 retry 条还开着 ⇒ 自动关上（不该出现两根同时开着的条）
    s.trace_begin("r-trace", "model", "");
    // 用量晚到（rig 的 CompletionCall 有时晚于工具事件）：补到最近那根没记用量的模型条上
    s.trace_model_end("r-trace", Some(tc(7, 1, 0)), false);

    let trace = s.trace_take("r-trace", false);
    assert_eq!(trace.len(), 5);
    assert_eq!(trace[0].kind, "model");
    assert_eq!(trace[0].input_tokens, Some(100), "正常条的用量");
    assert!(trace[0].duration_ms.is_some(), "关条要算时长");
    assert_eq!(trace[1].kind, "compact");
    assert_eq!(trace[2].kind, "model");
    assert!(trace[2].failed, "显式标失败的模型条要红");
    assert_eq!(trace[3].kind, "retry");
    assert!(trace[3].duration_ms.is_some(), "被兜底关掉的 retry 条也有时长");
    assert_eq!(trace[4].kind, "model");
    assert_eq!(trace[4].input_tokens, Some(7), "晚到的用量补到最近那根模型条");
    assert!(!trace[4].failed, "成功的那根不标红");

    // take 之后内存清空（收尾搬进记录，不留双份）
    assert!(s.trace_take("r-trace", false).is_empty());
}


fn status_with(names: &[&str]) -> Status {
    let s = Status::new(&[]);
    s.reset(&names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>());
    s
}

/// 额度快照：`used` 数的是**真在跑的执行**（真值表），不是「发了几张票」。
///
/// 换闸那一刻（配置热重载 / `set_global_limit`）新闸是满的、旧票握在别人手里 ——
/// 面板要的是「现在到底有几个在动」，只有真值表答得上。
#[test]
fn slot_usage_counts_live_runs_per_connection() {
    let s = status_with(&["a", "b"]);
    let cfg: crate::config::Config = toml::from_str(
        "global_max_concurrent = 5\n\
         [[connection]]\nname = \"a\"\napi_key = \"k\"\nmax_concurrent = 2\n\
         [[connection]]\nname = \"b\"\napi_key = \"k\"",
    )
    .unwrap();

    let empty = s.slot_usage(&cfg);
    assert_eq!(empty.global_used, 0);
    assert_eq!(empty.global_limit, 5);
    assert!(!empty.global_auto, "写了 5 就不是自动");
    // 真连接 + 「本机」：本机的执行也占额度，额度表跟执行名单必须是同一份。
    assert_eq!(empty.connections.len(), 3);
    assert!(
        empty
            .connections
            .iter()
            .any(|c| c.name == crate::config::LOCAL_CONN),
        "额度表里要有本机"
    );

    let g1 = s.begin_run("a", "r1", Some("t1"));
    let g2 = s.begin_run("a", "r2", Some("t2"));
    let _g3 = s.begin_run("b", "r3", Some("t3"));
    let slots = s.slot_usage(&cfg);
    assert_eq!(slots.global_used, 3);
    let a = slots.connections.iter().find(|c| c.name == "a").unwrap();
    assert_eq!((a.used, a.limit), (2, 2), "a 跑满两条");
    let b = slots.connections.iter().find(|c| c.name == "b").unwrap();
    assert_eq!((b.used, b.limit), (1, 4), "b 用默认上限 4");

    // 执行结束 ⇒ 额度假立刻回来（`RunGuard::end` 里销账）
    g1.end();
    g2.end();
    assert_eq!(s.slot_usage(&cfg).global_used, 1);
}

/// 配置里 `global_max_concurrent = 0` ⇒ 面板要知道这个上限是**按本机推**的。
#[test]
fn slot_usage_flags_auto_limit() {
    let s = status_with(&["a"]);
    let cfg: crate::config::Config =
        toml::from_str("[[connection]]\nname = \"a\"\napi_key = \"k\"").unwrap();
    let slots = s.slot_usage(&cfg);
    assert!(slots.global_auto, "没写就是自动");
    assert!(slots.global_limit >= 2, "自动也不能是 0 额度");
}

/// 待答 id 会原样当企微模板卡的 `task_id`：企微要求永久唯一（errcode 42014
/// 「taskid has existed」），所以重启后计数器归 1 也不能重号。
#[test]
fn approval_ids_are_unique_across_restarts() {
    let a = approval_id(1_793_411_408_423, 1);
    let b = approval_id(1_793_500_000_000, 1);
    assert_ne!(a, b, "重启后计数器归 1，前缀得把它区分开");
    assert!(
        a.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_@".contains(c)),
        "企微只认这些字符：{a}"
    );
    assert!(a.len() <= 128, "企微 task_id ≤ 128 字节：{a}");
    assert_ne!(next_approval_id(), next_approval_id());
}

/// 终端归属：env 里的 term 直接给出（连接, 会话）；认不出来就返回 `None`（事件该丢）。
#[test]
fn term_binding_resolves_ingest_owner() {
    let s = status_with(&["conn-a"]);
    s.bind_term("term-1", Some("conn-a"), Some("thread-1"));
    assert_eq!(
        s.resolve_ingest(Some("term-1"), None),
        Some(("conn-a".to_owned(), Some("thread-1".to_owned())))
    );
    assert_eq!(s.resolve_ingest(Some("nope"), None), None);
    assert_eq!(s.resolve_ingest(None, None), None);
}

/// 轮次起点要留**历史**：右栏「动态」按轮分栏，只留当前那一轮画不出往回点的列表
/// （2026-10-25）。同一时刻重复标记只算一轮；超 `TURN_MARKS` 从最旧的丢。
#[test]
fn turn_marks_keep_history_newest_last() {
    let s = status_with(&["conn-a"]);
    s.mark_turn("thread-1", "2026-10-25T10:00:00+08:00");
    s.mark_turn("thread-1", "2026-10-25T10:00:00+08:00");
    s.mark_turn("thread-1", "2026-10-25T10:05:00+08:00");
    assert_eq!(
        s.turn_marks("thread-1"),
        vec!["2026-10-25T10:00:00+08:00", "2026-10-25T10:05:00+08:00"],
        "重复起点只算一轮，顺序按发生"
    );
    assert_eq!(
        s.turn_started_at("thread-1").as_deref(),
        Some("2026-10-25T10:05:00+08:00"),
        "turn_started_at 仍然是最后一项"
    );

    // ensure_turn 只在**没有**起点时兜底，不能把已有历史挤掉
    s.ensure_turn("thread-1", "2026-10-25T09:00:00+08:00");
    assert_eq!(s.turn_marks("thread-1").len(), 2);

    for i in 0..(TURN_MARKS + 5) {
        s.mark_turn("thread-1", &format!("2026-10-26T00:00:{i:02}+08:00"));
    }
    let v = s.turn_marks("thread-1");
    assert_eq!(v.len(), TURN_MARKS, "只留最近 {TURN_MARKS} 轮");
    assert_eq!(
        v.last().unwrap(),
        &format!("2026-10-26T00:00:{:02}+08:00", TURN_MARKS + 4),
        "丢最旧的，新的压尾"
    );
}

/// 「动态」卡片里**只有正文类字段**拿得到 markdown 渲染结果（2026-11-05 用户：
/// 「comment_task 展示了具体内容，但没有 markdown 格式渲染」）。
/// 判据是后端 `field_label` 给的两个中文名；渲染器是全产品那一份，安全性一起继承。
#[test]
fn feed_prose_renders_only_the_body_fields() {
    let mut items = vec![Artifact {
        detail: serde_json::json!({
            "diff_display": [
                { "label": "内容", "value": "- **甲**\n- 乙\n" },
                { "label": "描述", "value": "第一段\n\n第二段" },
                { "label": "原状态", "value": "进行中 → 已完成" },
                { "label": "截止日期", "value": "2026-11-04 → 2026-11-20" },
                { "label": "标题", "value": "*不是斜体*的标题" },
            ]
        }),
        ..art("a1", "2026-11-05T04:00:00Z")
    }];
    render_feed_prose(&mut items);

    let rows = items[0].detail["diff_display"].as_array().unwrap().clone();
    let html_of = |want: &str| -> Option<String> {
        rows.iter()
            .find(|r| r["label"].as_str() == Some(want))
            .and_then(|r| r["html"].as_str())
            .map(str::to_owned)
    };
    assert!(html_of("内容").is_some(), "评论正文要渲染");
    assert!(html_of("描述").is_some(), "任务描述要渲染");
    assert!(
        html_of("原状态").is_none(),
        "状态是标签值：`进行中 → 已完成` 不该过 markdown"
    );
    assert!(html_of("截止日期").is_none(), "日期同理");
    assert!(html_of("标题").is_none(), "标题同理");
    assert_eq!(
        rows[0]["value"],
        serde_json::json!("- **甲**\n- 乙\n"),
        "渲染只**加** `html`，原文照旧留着（详情弹窗要看原始值）"
    );

    let body = html_of("内容").unwrap();
    assert!(body.contains("<ul>"), "列表要成列表：{body}");
    assert!(body.contains("<strong>甲</strong>"), "加粗要成加粗：{body}");
    assert!(
        html_of("描述").unwrap().contains("<p>第二段</p>"),
        "空行要成段落"
    );
}

/// 正文里嵌的原始 HTML **不能**被当真 DOM 渲染（同聊天正文那条安全线：
/// `md_to_html` 丢掉 `Event::Html` / `InlineHtml`）。
#[test]
fn feed_prose_drops_raw_html_from_a_comment_body() {
    let mut items = vec![Artifact {
        detail: serde_json::json!({
            "diff_display": [
                { "label": "内容", "value": "<script>alert(1)</script><img src=x onerror=alert(2)>\n\n正常的一句话" },
            ]
        }),
        ..art("a2", "2026-11-05T04:00:00Z")
    }];
    render_feed_prose(&mut items);
    let html = items[0].detail["diff_display"][0]["html"].as_str().unwrap();
    assert!(!html.contains("<script"), "脚本标签必须被丢掉：{html}");
    assert!(!html.contains("onerror"), "事件属性必须被丢掉：{html}");
    assert!(html.contains("正常的一句话"), "正文本身还在：{html}");
}

/// `detail` 不是对象、没有 `diff_display`、或者值是数字 —— 一律不动，不 panic：
/// 这条路径每 2 秒跑一次，任何一次抖动都会把「动态」整栏打空。
#[test]
fn feed_prose_tolerates_rows_without_a_diff_display() {
    let mut items = vec![
        art("b1", "2026-11-05T04:00:00Z"),
        Artifact {
            detail: serde_json::json!([]),
            ..art("b2", "2026-11-05T04:00:01Z")
        },
        Artifact {
            detail: serde_json::json!({ "diff_display": [{ "label": "内容", "value": 7 }] }),
            ..art("b3", "2026-11-05T04:00:02Z")
        },
    ];
    render_feed_prose(&mut items);
    assert!(items[0].detail.get("diff_display").is_none());
    assert_eq!(
        items[2].detail["diff_display"][0]
            .as_object()
            .unwrap()
            .len(),
        2,
        "非字符串的值原样留着"
    );
}

/// 测试默认的会话 id —— 新设计里每一轮都必须落在某条会话里
/// （盘上是 `history/<连接>/<会话>.jsonl`，没有「挂在连接上等以后归会话」这种中间态）。
const T: &str = "会话-默认";

/// 这一轮的**原始输出**（真实链路里由 runner 递进来，落 `logs/<执行 id>.json`）。
fn out(stdout: Option<&str>) -> crate::history::RunOutput {
    crate::history::RunOutput {
        stdout: stdout.map(str::to_owned),
        stderr: None,
    }
}

/// 测试用收尾：记录里写了 `reply` ⇒ 现场编一段等价的 CLI 原文灌进输出文件 ——
/// 「点开这一轮」看到的 `lines` 读那份文件，不再读轮次行。
fn end_run(s: &Status, conn: &str, r: RunRecord) {
    let raw = r.reply.as_deref().map(|t| {
        format!(r#"{{"type":"message","role":"assistant","content":"{t}","delta":true}}"#)
    });
    s.finish_run(conn, r, out(raw.as_deref()));
}

fn rec(id: &str, at: &str, finished: Option<&str>, status: Option<&str>) -> RunRecord {
    RunRecord {
        id: id.to_owned(),
        at: at.to_owned(),
        finished_at: finished.map(str::to_owned),
        status: status.map(str::to_owned),
        event_type: "task.assigned".to_owned(),
        task_key: Some("PROJ-1".to_owned()),
        program: "claude".to_owned(),
        builtin: false,
        model: None,
        workdir: None,
        full_access: false,
        ok: status != Some("failed"),
        detail: "正常结束".to_owned(),
        reply: None,
        trigger: None,
        terminal: false,
        acp: false,
        prompt: None,
        snapshot: None,
        snapshot_end: None,
        thread_id: T.to_owned(),
        tool_calls: Vec::new(),
        trace: Vec::new(),
        cli_session_id: None,
        attachments: Vec::new(),
        display: None,
        revoked: false,
        compressed_dropped: None,
        compressed_summary: None,
        compressed_summary_html: None,
        input_tokens: None,
        output_tokens: None,
        cached_input_tokens: None,
        peak_input_tokens: None,
        mcp_errors: Vec::new(),
        chain_error: None,
        steps: Vec::new(),
        steers: Vec::new(),
    }
}

/// 插话收件箱的准入与取走：只认活着的内置轮；取一次翻一次 `applied`，不喂两遍。
#[tokio::test]
async fn steer_inbox_accepts_live_builtin_only_and_drains_once() {
    let s = status_with(&["c-steer-inbox"]);
    // 没在跑 ⇒ 拒（前端据此落回正常发送）。
    assert!(
        s.push_steer("c-steer-inbox", "nope", "别改了")
            .await
            .is_err()
    );
    let mut live = s.begin_run("c-steer-inbox", "r1", Some("t1"));
    live.attach_builtin();
    let mut r = rec("r1", "2026-11-09T10:00:00+08:00", None, Some("running"));
    r.builtin = true;
    s.start_run("c-steer-inbox", r);
    s.push_steer("c-steer-inbox", "r1", "先别改 A")
        .await
        .expect("活着的内置轮该收");
    s.push_steer("c-steer-inbox", "r1", "问题在 B")
        .await
        .expect("第二句也收");
    let inbox = s.run_steers("c-steer-inbox", "r1");
    assert_eq!(inbox.len(), 2);
    assert!(inbox.iter().all(|x| !x.applied), "还没注入，都是待生效");
    assert_eq!(
        s.drain_steers("c-steer-inbox", "r1"),
        ["先别改 A", "问题在 B"],
        "按送达顺序取走"
    );
    assert!(
        s.run_steers("c-steer-inbox", "r1")
            .iter()
            .all(|x| x.applied),
        "取走即翻已生效"
    );
    assert!(
        s.drain_steers("c-steer-inbox", "r1").is_empty(),
        "同一句话不喂两遍"
    );
    // 点了停止 ⇒ 不再收（停止就是停止）。
    assert!(s.request_stop_with_reason("r1", "已手动停止").is_some());
    assert!(
        s.push_steer("c-steer-inbox", "r1", "再补一句")
            .await
            .is_err()
    );
    live.end();
    // 非内置轮（外部 CLI）⇒ 拒：那边终端里本来就能打字。
    let mut live2 = s.begin_run("c-steer-inbox", "r2", Some("t1"));
    live2.attach_pid(4242);
    let mut cli = rec("r2", "2026-11-09T10:01:00+08:00", None, Some("running"));
    cli.builtin = false;
    s.start_run("c-steer-inbox", cli);
    assert!(s.push_steer("c-steer-inbox", "r2", "插一句").await.is_err());
    live2.end();
}

/// 挂着题卡时用户直接插话 ⇒ 卡按「没答」收掉，工具醒来后段界才注入这句插话。
/// 2026-11-23 用户报：卡出来后打字，卡不走、agent 也不动 —— 根因是插话只进 inbox，
/// 而 `ask_user` 还挂在 wait_reply 上，段界走不到。
#[tokio::test]
async fn steering_while_a_question_card_is_pending_dismisses_it() {
    let c = "c-steer-dismiss-question";
    let s = status_with(&[c]);
    let mut live = s.begin_run(c, "r1", Some("t1"));
    live.attach_builtin();
    let mut r = rec("r1", "2026-11-23T10:00:00+08:00", None, Some("running"));
    r.builtin = true;
    s.start_run(c, r);

    let opts = vec![
        crate::assistant::approval::AskOption::new("A", ""),
        crate::assistant::approval::AskOption::new("B", ""),
    ];
    let (_qid, qrx) = s.request_question_doc("r1", "走哪条路", opts, None);
    assert_eq!(s.approvals_for("r1").len(), 1, "题卡先挂着");

    s.push_steer(c, "r1", "走 C").await.expect("插话该送进去");

    assert!(s.approvals_for("r1").is_empty(), "插话即没答，卡该消失");
    assert_eq!(qrx.await.expect("收卡时 rx 还活着"), "", "题卡回空串 = 没答");
    // 工具醒来生成「没答」话术时，要能认出这是插话顶的卡（而不是用户点了 ×）。
    assert!(s.has_pending_steers("r1"), "段界前插话还在 ⇒ 工具话术走「用户改口了」");
    // 那句插话没被吞：仍在 inbox 里等段界注入（段界是消费点，不在 push 这一拍）。
    assert_eq!(s.drain_steers(c, "r1"), ["走 C"], "插话留到段界注入");
    assert!(!s.has_pending_steers("r1"), "段界取走后不再是待注入插话");
    live.end();
}

/// 挂着确认框时插话 ⇒ 按「没批准」收掉；别的轮的卡不受影响。
#[tokio::test]
async fn steering_dismisses_only_this_runs_confirmation() {
    let c = "c-steer-dismiss-approval";
    let s = status_with(&[c]);
    let mut live = s.begin_run(c, "r1", Some("t1"));
    live.attach_builtin();
    let mut r = rec("r1", "2026-11-23T10:00:00+08:00", None, Some("running"));
    r.builtin = true;
    s.start_run(c, r);
    // 另一轮也挂一张卡，不该被这一轮的插话带走。
    s.start_run(c, rec("r2", "2026-11-23T10:01:00+08:00", None, Some("running")));
    let (_other_id, _other_rx) = s.request_approval(
        std::path::Path::new("/tmp/ws"),
        "r2",
        "edit_file",
        "b.txt",
        "改动 b.txt".into(),
    );

    let (aid, arx) = s.request_approval(
        std::path::Path::new("/tmp/ws"),
        "r1",
        "run_command",
        "rm -rf x",
        "删除 x".into(),
    );
    s.push_steer(c, "r1", "别删了").await.expect("插话该送进去");

    assert!(!arx.await.expect("收卡时 rx 还活着"), "确认框回拒绝");
    assert!(s.approvals_for("r1").is_empty(), "这一轮的卡没了");
    assert_eq!(s.approvals_for("r2").len(), 1, "别的轮的卡照常挂着");
    let _ = aid;
    live.end();
}

/// 完成音只给「有了结果」的轮次：成功 / 失败响，手动停止不响（人刚自己点的停止）。
#[test]
fn finish_sound_rings_only_on_ok_or_failed() {
    assert!(Status::rings_on_finish(Some("ok")));
    assert!(Status::rings_on_finish(Some("failed")));
    assert!(!Status::rings_on_finish(Some("stopped")));
    assert!(!Status::rings_on_finish(Some("running")));
    assert!(!Status::rings_on_finish(None));
}

/// 插话跟着轮次落盘（同 `steps` 的继承路）；**停止**那轮没生效的丢弃，
/// 其它终态没听到的照实留着（界面标「未生效」，不静默丢话）。
#[test]
fn finish_run_inherits_steers_and_stop_drops_the_unheard() {
    let s = status_with(&["c-steer-finish"]);
    let mut r = rec("r1", "2026-11-09T10:00:00+08:00", None, Some("running"));
    r.builtin = true;
    r.steers = vec![
        RunSteer {
            text: "听到的".to_owned(),
            at: now(),
            applied: true,
        },
        RunSteer {
            text: "没听到的".to_owned(),
            at: now(),
            applied: false,
        },
    ];
    s.start_run("c-steer-finish", r);
    let mut done = rec("r1", "2026-11-09T10:00:00+08:00", None, Some("stopped"));
    done.builtin = true;
    end_run(&s, "c-steer-finish", done);
    let th = s.thread("c-steer-finish", "r1", 10);
    assert_eq!(th.len(), 1);
    assert_eq!(
        th[0]
            .run
            .steers
            .iter()
            .map(|x| x.text.as_str())
            .collect::<Vec<_>>(),
        ["听到的"],
        "停止 = 没生效的一并丢弃"
    );

    // 对照组：正常结束（撞顶来不及听的那种）⇒ 话还在，没生效的标着 false。
    let mut r2 = rec("r2", "2026-11-09T10:02:00+08:00", None, Some("running"));
    r2.builtin = true;
    r2.thread_id = "T-ok".to_owned();
    r2.steers = vec![RunSteer {
        text: "没听到的".to_owned(),
        at: now(),
        applied: false,
    }];
    s.start_run("c-steer-finish", r2);
    let mut done2 = rec("r2", "2026-11-09T10:02:00+08:00", None, Some("ok"));
    done2.builtin = true;
    done2.thread_id = "T-ok".to_owned();
    end_run(&s, "c-steer-finish", done2);
    let th2 = s.thread("c-steer-finish", "r2", 10);
    assert_eq!(th2.len(), 1);
    assert_eq!(th2[0].run.steers.len(), 1, "没生效的话不静默丢");
    assert!(!th2[0].run.steers[0].applied, "界面据此标「未生效」");
}

/// 压缩标记：有值 ⇒ 落盘带上；没压缩 ⇒ 不落盘（`skip_serializing_if`），读回来是 `None`。
///
/// 界面那行「上下文已压缩」完全靠它，而老 jsonl 里根本没有这个键 —— 缺省必须安静地
/// 变成 `None`，不能因为少一个字段就整条记录读不动。
#[test]
fn compressed_dropped_roundtrips_and_defaults_to_none() {
    let mut hit = rec(
        "r1",
        "2026-10-28T01:00:00Z",
        Some("2026-10-28T01:00:09Z"),
        Some("ok"),
    );
    hit.compressed_dropped = Some(7);
    let json = serde_json::to_string(&hit).unwrap();
    assert!(json.contains("\"compressed_dropped\":7"), "{json}");
    let back: RunRecord = serde_json::from_str(&json).unwrap();
    assert_eq!(back.compressed_dropped, Some(7), "有值时该读回来");

    let plain = rec("r2", "2026-10-28T01:00:00Z", None, None);
    let json = serde_json::to_string(&plain).unwrap();
    assert!(
        !json.contains("compressed_dropped"),
        "没压缩就不该落盘（skip_serializing_if）：{json}"
    );
    let back: RunRecord = serde_json::from_str(&json).unwrap();
    assert_eq!(back.compressed_dropped, None, "缺省读回来是 None");
}

/// 「这一轮 MCP 没连上」那条：连着 ⇒ 不落盘；断了 ⇒ 落一句原文。
///
/// 界面那一行「MCP 没连上」全靠这个键，而 2026-11-04 之前的 jsonl 里**根本没有它** ⇒
/// 缺省必须安静地读成空，不能因为少一个键把整条历史读废。
#[test]
fn mcp_errors_persist_only_when_something_failed() {
    let mut hit = rec(
        "r1",
        "2026-11-04T01:00:00Z",
        Some("2026-11-04T01:00:09Z"),
        Some("ok"),
    );
    hit.mcp_errors = vec!["起不了 MCP server「projecty」（/x/bin/projecty-mcp）: No such file or directory (os error 2)".to_owned()];
    let json = serde_json::to_string(&hit).unwrap();
    assert!(
        json.contains("No such file or directory"),
        "原文该整句落盘：{json}"
    );
    let back: RunRecord = serde_json::from_str(&json).unwrap();
    assert_eq!(back.mcp_errors.len(), 1, "有值时该读回来");

    let plain = rec("r2", "2026-11-04T01:00:00Z", None, None);
    let json = serde_json::to_string(&plain).unwrap();
    assert!(
        !json.contains("mcp_errors"),
        "连着的时候不该落这个键（skip_serializing_if）：{json}"
    );
    // 这串 json 里没有 `mcp_errors` ⇒ 解析它**就是**「读一条 2026-11-04 之前的老记录」。
    let back: RunRecord = serde_json::from_str(&json).unwrap();
    assert!(back.mcp_errors.is_empty(), "老记录没这个键 ⇒ 空，不报错");
}

/// 步骤清单：建过 ⇒ 整张落盘、顺序与三态都在；没建过 ⇒ 不落这个键、老记录照常读。
///
/// 中栏右上角那枚悬浮 chip 只认这个键。长任务跑完重启回看，清单必须还在；
/// 而**绝大多数轮根本没有清单** ⇒ 空数组不能往盘上写（否则每轮多一列垃圾），
/// 老 jsonl 里没这个键也不能把整条记录读废。
#[test]
fn steps_persist_only_when_a_plan_was_made() {
    let mut hit = rec(
        "r1",
        "2026-11-04T01:00:00Z",
        Some("2026-11-04T01:04:00Z"),
        Some("ok"),
    );
    hit.steps = vec![
        RunStep {
            text: "找到退出码 1 是在哪儿丢的".to_owned(),
            status: "done".to_owned(),
        },
        RunStep {
            text: "让失败原因进这一轮的记录".to_owned(),
            status: "doing".to_owned(),
        },
        RunStep {
            text: "界面画出来".to_owned(),
            status: "todo".to_owned(),
        },
    ];
    let json = serde_json::to_string(&hit).unwrap();
    let back: RunRecord = serde_json::from_str(&json).unwrap();
    assert_eq!(back.steps.len(), 3, "整张表该原样读回来");
    assert_eq!(back.steps[1].status, "doing", "三态不能塌成一个");
    assert_eq!(
        back.steps[0].text, "找到退出码 1 是在哪儿丢的",
        "顺序按模型给的，不按做完的排"
    );

    let plain = rec("r2", "2026-11-04T01:00:00Z", None, None);
    let json = serde_json::to_string(&plain).unwrap();
    assert!(
        !json.contains("steps"),
        "没建清单就不该落这个键（skip_serializing_if）：{json}"
    );
    let back: RunRecord = serde_json::from_str(&json).unwrap();
    assert!(back.steps.is_empty(), "老记录没这个键 ⇒ 空，不报错");
}

/// ACP 这一轮实际用的模型是**握手后**才知道的（`session/new` 回报的 configOptions），
/// 起跑那份 `RunRecord` 里还没有 ⇒ 补写进内存、收尾继承落盘。不继承的话重启后翻到
/// 这一轮，回复底部就没有模型名（内置助手的模型起跑时就有，不走这条）。
#[test]
fn acp_model_learned_after_handshake_survives_into_finished_record() {
    let conn = "ACP模型继承";
    let s = status_with(&[conn]);
    let id = "r-acp-model";
    s.start_run(conn, rec(id, "2026-11-21T00:00:00Z", None, Some("running")));
    assert!(s.run_detail(conn, id).unwrap().run.model.is_none());

    s.set_run_model(conn, id, "anthropic/claude-sonnet-4-5");
    assert_eq!(
        s.run_detail(conn, id).unwrap().run.model.as_deref(),
        Some("anthropic/claude-sonnet-4-5"),
        "跑的过程中就该读到"
    );
    // 空值不写：别把已定下的模型盖掉。
    s.set_run_model(conn, id, "");
    assert_eq!(
        s.run_detail(conn, id).unwrap().run.model.as_deref(),
        Some("anthropic/claude-sonnet-4-5")
    );

    s.finish_run(
        conn,
        rec(
            id,
            "2026-11-21T00:00:00Z",
            Some("2026-11-21T00:01:00Z"),
            Some("ok"),
        ),
        out(Some("答完了")),
    );
    let disk = crate::history::find(conn, id).unwrap().expect("这轮落盘了");
    assert_eq!(
        disk.model.as_deref(),
        Some("anthropic/claude-sonnet-4-5"),
        "收尾构造的是新记录，必须继承内存里握手后补记的模型"
    );
}

/// 跑的过程中写进内存那条的清单，收尾必须**继承进落盘那份**（同 `snapshot` / `mcp_errors`）。
///
/// `set_steps` 那件工具只能动内存（这一轮还在跑，盘上根本没有这条记录），而
/// `finish_run` 拿的是 `runner` 现构造的**新记录**（那一格是空的）—— 不继承的话
/// 长任务跑完、agentd 一重启，中栏右上角那枚 chip 就永远空了。
#[test]
fn steps_written_mid_run_survive_into_the_finished_record() {
    let conn = "清单继承";
    let s = status_with(&[conn]);
    s.start_run(
        conn,
        rec("run-steps", "2026-11-04T01:00:00Z", None, Some("running")),
    );
    s.set_run_steps(
        conn,
        "run-steps",
        &[
            RunStep {
                text: "找到原因".to_owned(),
                status: "done".to_owned(),
            },
            RunStep {
                text: "界面画出来".to_owned(),
                status: "doing".to_owned(),
            },
        ],
    );
    // 还在跑就能从详情里读到（那枚 chip 靠这一拍每秒轮询才实时更新）。
    let live = s.run_detail(conn, "run-steps").unwrap();
    assert_eq!(live.run.steps.len(), 2, "跑的过程中就该读得到");

    s.finish_run(
        conn,
        rec(
            "run-steps",
            "2026-11-04T01:00:00Z",
            Some("2026-11-04T01:05:00Z"),
            Some("ok"),
        ),
        out(Some("做完了")),
    );
    let done = s.run_detail(conn, "run-steps").unwrap();
    assert_eq!(
        done.run
            .steps
            .iter()
            .map(|s| s.status.as_str())
            .collect::<Vec<_>>(),
        ["done", "doing"],
        "收尾那份新记录得把清单捡回来"
    );
}

/// 删会话的门禁：**还占着连接的不能删**（进程活着 / 还停在终端等你输入）。
///
/// 删会话 / 删任务要靠这个方法捞出「只在内存、还没落盘」的活跃 run
///（2026-11-22 卡在 ACP watch 上、从没 `finish_run` 的孤儿 run）。
#[test]
fn live_run_ids_of_thread_finds_unpersisted_active_runs() {
    let conn = "按thread找活跃run";
    let s = status_with(&[conn]);
    // 这条 run 只有 begin_run 的内存登记（conn + thread），盘上什么都没有 —— 正是孤儿 run 的形状。
    let _g = s.begin_run(conn, "orphan-run", Some("thread-A"));
    // 别的会话 / 别的连接的不该混进来。
    let _g2 = s.begin_run(conn, "other-thread-run", Some("thread-B"));
    let _g3 = s.begin_run("another-conn", "other-conn-run", Some("thread-A"));

    let mut found = s.live_run_ids_of_thread(conn, "thread-A");
    found.sort();
    assert_eq!(found, vec!["orphan-run"], "只捞本连接本会话还活着的 run");

    // 执行结束（guard drop）后不再算活跃 —— 结束的 run 由盘上 history 那条路径负责。
    drop(_g);
    assert!(
        s.live_run_ids_of_thread(conn, "thread-A").is_empty(),
        "已收尾的 run 不该再被当成活跃"
    );
}

/// ⚠️ 顺带钉住一件事：`forget_run` 只摘**内存**，而 `run_detail` 在内存里找不到会
///    **回磁盘兜底**（`history::find`）⇒「内存里没了」**不等于**「查不到了」。
///    真正的删除是两半：`history::remove`（盘）+ `forget_run`（内存），见 `ui::delete_run`。
#[test]
fn a_live_run_cannot_be_forgotten_but_a_finished_one_can() {
    let conn = "删会话门禁";
    let s = status_with(&[conn]);
    // 跑着的：记录是 running + 存活凭证 ⇒ 拦住。
    let _live = s.begin_run(conn, "live", None);
    s.start_run(
        conn,
        rec("live", "2026-10-15T10:00:00Z", None, Some("running")),
    );
    assert!(!s.can_forget(conn, "live"), "还在跑 ⇒ 不能删");

    // 答完停在终端的（idle）：进程还活着 ⇒ 也拦住。
    let _idle = s.begin_run(conn, "idle1", None);
    s.start_run(conn, rec("idle1", "2026-10-15T10:01:00Z", None, Some(IDLE)));
    assert!(!s.can_forget(conn, "idle1"), "还占着连接 ⇒ 不能删");

    end_run(
        &s,
        conn,
        rec(
            "done",
            "2026-10-15T10:02:00Z",
            Some("2026-10-15T10:02:09Z"),
            Some("ok"),
        ),
    );
    assert!(s.can_forget(conn, "done"), "结束了的能删");

    // 只摘内存 ⇒ 列表里没了……
    s.forget_run(conn, "done");
    let mem = || s.snapshot().connections[0].runs.clone();
    assert!(!mem().iter().any(|r| r.id == "done"), "内存里不该还有它");
    assert!(mem().iter().any(|r| r.id == "live"), "别人的不能跟着没");
    // ……但盘上还在 ⇒ `run_detail` 回磁盘兜底仍然找得到（这是对的，别把它当 bug）。
    assert!(
        s.run_detail(conn, "done").is_some(),
        "盘还没删 ⇒ 回磁盘兜底找得到"
    );

    // 盘也删掉之后才真的查不到 —— `ui::delete_run` 就是「先清盘、再清内存」。
    crate::history::remove(conn, "done").expect("清盘");
    assert!(
        s.run_detail(conn, "done").is_none(),
        "盘 + 内存都没了才真查不到"
    );
}

/// start_run 登记时连接不在 inner 列表里（配置刚改、还没 reload / 前端用的名字和
/// 后端 inner 不一致）⇒ 也必须建壳登记成功，否则 `/api/runs` 全程 404、界面等到
/// run 结束落盘才一次性出现（2026-11-21 实锤：inner 只有「本机」，前端用「总裁」发）。
#[test]
fn start_run_registers_even_when_connection_not_yet_in_inner() {
    let s = status_with(&["本机"]); // 只有「本机」，没有「总裁」
    assert!(s.run_detail("总裁", "r-new-conn").is_none(), "前置：总裁还没登记");

    s.start_run("总裁", rec("r-new-conn", "2026-11-21T00:00:00Z", None, Some("running")));

    let d = s
        .run_detail("总裁", "r-new-conn")
        .expect("start_run 必须为新连接建壳并登记，不能静默丢");
    assert_eq!(d.run.id, "r-new-conn");
    assert_eq!(d.run.status.as_deref(), Some("running"));
    // 记录只挂在「总裁」这一条连接下：读侧按 run_id 查归属，所以换名也查得到同一条，
    // 但内存表里不能多出一个「本机」的副本。
    assert_eq!(
        s.inner
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.runs.iter().any(|r| r.id == "r-new-conn"))
            .count(),
        1,
        "只登记到总裁，不能在本机下复制一份"
    );
}

/// 寻址口径收口到 run_id：调用方传来的连接名只是兜底。
///
/// 一轮从 `begin_run` → `start_run` → 中间更新 → `finish_run` 全链路故意传错名字，
/// 所有状态仍必须落到 `begin_run` 登记的那条连接上 —— 2026-11-21 那次就是连接名单
/// 跟前端用的名字不同步，写记录全丢了。
#[test]
fn run_state_follows_run_id_not_the_connection_name_passed_in() {
    let s = status_with(&["本机"]); // inner 里没有「总裁」
    let live = s.begin_run("总裁", "r-home", Some("t-home"));

    // runner / ui 传来的名字写错了：归属以 begin_run 登记的为准。
    s.start_run(
        "写错的名字",
        rec("r-home", "2026-11-21T00:00:00Z", None, Some("running")),
    );

    // 写：中间状态按 run_id 落到同一条
    s.set_run_snapshot("写错的名字", "r-home", "tree-1");
    s.set_run_mcp_errors("写错的名字", "r-home", &["mcp-x".to_owned()]);

    // 读：错名也查得到（detail_record / run_snapshot 都走索引）
    let d = s
        .run_detail("写错的名字", "r-home")
        .expect("按 run_id 找到记录，不该被传错的连接名带偏");
    assert_eq!(d.run.snapshot.as_deref(), Some("tree-1"));
    assert_eq!(d.run.mcp_errors, vec!["mcp-x".to_owned()]);

    // 终态同样落回去，并继承内存里那份快照
    let mut done = rec(
        "r-home",
        "2026-11-21T00:00:00Z",
        Some("2026-11-21T00:00:10Z"),
        Some("ok"),
    );
    done.snapshot = None;
    end_run(&s, "写错的名字", done);
    live.end();

    let d = s
        .run_detail("总裁", "r-home")
        .expect("终态在真实归属下");
    assert_eq!(d.run.status.as_deref(), Some("ok"));
    assert_eq!(d.run.snapshot.as_deref(), Some("tree-1"), "快照跨收尾继承");
    assert!(
        s.inner.lock().unwrap().iter().all(|c| c.name != "写错的名字"),
        "错名不该被建成连接"
    );
}

/// 执行结束 ⇒ 归属索引跟着凭证一起销账；之后查这条 run 只能用调用方给的兜底名。
#[test]
fn run_home_is_released_with_the_run_guard() {
    let s = status_with(&["总裁"]);
    let live = s.begin_run("总裁", "r-gone", None);
    assert_eq!(s.conn_of_run("r-gone", "兜底"), "总裁");

    live.end();
    assert_eq!(s.conn_of_run("r-gone", "兜底"), "兜底");
}

/// 读一条根本不存在的 run 不该顺手造出空壳连接（只有写入才允许建壳）。
#[test]
fn reading_an_unknown_run_does_not_create_a_connection() {
    let s = status_with(&["本机"]);
    assert!(s.run_detail("陌生连接", "r-missing").is_none());
    assert_eq!(s.inner.lock().unwrap().len(), 1);
}

/// **重启遗留的幽灵**要能删：记录说 running，但存活表里没有它 ⇒ 判可删。
///
/// 2026-10-25 真机（用户：「老的使用 cursor cli 的会话，删都删不了了」）：
/// `reap_zombies_on_boot` 把磁盘翻成 stopped 之后，「重新认领」又拿内存那份
/// running 整条重写回去 ⇒ 这条会话永远「还有执行在跑」。
///
/// 判据只认内存存活表：本进程真拉起的执行一定有凭证（`begin_run` 建表），
/// 表里没有的 `running` 只可能是上次的残留，不再需要问磁盘。
#[test]
fn a_ghost_run_left_by_a_restart_can_be_forgotten() {
    let conn = "重启幽灵";
    let s = status_with(&[conn]);
    // ① 内存里是 running，但本进程没拉起过它（存活表里没有）
    s.start_run(
        conn,
        rec("ghost", "2026-10-15T10:00:00Z", None, Some("running")),
    );
    assert!(
        s.can_forget(conn, "ghost"),
        "重启遗留的幽灵必须能删（否则整条会话都删不掉）"
    );

    // ② 反例：有存活凭证的 running 仍然拦住（那才是真在跑的）
    let _live = s.begin_run(conn, "live2", None);
    s.start_run(
        conn,
        rec("live2", "2026-10-15T11:00:00Z", None, Some("running")),
    );
    assert!(!s.can_forget(conn, "live2"), "真在跑的还是要拦");
}

/// 清空只清**已经结束**的 —— 还活着的留下，并如实报出清了几条。
#[test]
fn forget_finished_keeps_the_live_ones_and_reports_the_count() {
    let conn = "清空会话";
    let s = status_with(&[conn]);
    s.start_run(
        conn,
        rec("live", "2026-10-15T10:00:00Z", None, Some("running")),
    );
    for i in 0..3 {
        end_run(
            &s,
            conn,
            rec(
                &format!("d{i}"),
                "2026-10-15T10:0{i}:00Z",
                Some("2026-10-15T10:09:00Z"),
                Some("ok"),
            ),
        );
    }
    assert_eq!(s.forget_finished(conn), 3, "清掉的是三条已结束的");
    let runs = &s.snapshot().connections[0].runs;
    assert_eq!(runs.len(), 1, "还活着的那条必须留着");
    assert_eq!(runs[0].id, "live");
}

fn art(id: &str, at: &str) -> Artifact {
    Artifact {
        id: id.to_owned(),
        at: at.to_owned(),
        action: "task.update".to_owned(),
        target_type: "task".to_owned(),
        label: "PROJ-1 修个 bug".to_owned(),
        human_summary: "Agent 更新了任务 PROJ-1".to_owned(),
        from_status_name: Some("待办".to_owned()),
        to_status_name: Some("进行中".to_owned()),
        detail: serde_json::json!({ "id": id }),
    }
}

// ── reload 不许抹掉在跑的执行（2026-10-13 实测过一次：404 到跑完才回来）──

/// 落盘记录里没有、内存里还活着的 ⇒ **必须并回来**（例如 clear 把它的行清掉了）。
#[test]
fn merge_keeps_active_runs_that_disk_does_not_have() {
    let disk = vec![rec(
        "old",
        "2026-10-13T03:00:00Z",
        Some("2026-10-13T03:00:30Z"),
        Some("ok"),
    )];
    let live = vec![
        rec(
            "old",
            "2026-10-13T03:00:00Z",
            Some("2026-10-13T03:00:30Z"),
            Some("ok"),
        ),
        rec("live-pty", "2026-10-13T04:10:00Z", None, Some("idle")),
    ];
    let got = merge_disk_records(disk, &live);
    let ids: Vec<&str> = got.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, vec!["live-pty", "old"], "活记录要在，且只能有一条 old");
    assert!(got.iter().any(|r| r.is_active()), "idle 也算活的");
}

/// 磁盘上有同 id ⇒ **磁盘赢**（finish_run 落的更全）。
#[test]
fn merge_prefers_the_disk_record_for_the_same_id() {
    let disk = vec![rec(
        "r1",
        "2026-10-13T04:00:00Z",
        Some("2026-10-13T04:00:30Z"),
        Some("ok"),
    )];
    let live = vec![rec("r1", "2026-10-13T04:00:00Z", None, Some("running"))];
    let got = merge_disk_records(disk, &live);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].state(), "ok", "同 id 以磁盘为准");
}

/// 内存里**已结束**的记录 ⇒ 丢（磁盘上肯定有，别翻出更旧的副本）。
#[test]
fn merge_drops_finished_live_records() {
    let disk = vec![rec(
        "a",
        "2026-10-13T04:00:00Z",
        Some("2026-10-13T04:00:10Z"),
        Some("ok"),
    )];
    let live = vec![rec(
        "b",
        "2026-10-13T04:05:00Z",
        Some("2026-10-13T04:05:10Z"),
        Some("failed"),
    )];
    let got = merge_disk_records(disk, &live);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].id, "a");
}

/// 老的 jsonl 记录（status 缺省 ⇒ 回推 ok/failed）绝不能当活记录并进来。
#[test]
fn merge_treats_legacy_records_as_finished() {
    let mut legacy = rec("legacy", "2026-10-01T10:00:00+08:00", None, None);
    legacy.id = String::new(); // 老记录没有 id
    assert!(!legacy.is_active(), "老记录回推出来是 ok/failed，不是活的");
    let disk = vec![rec(
        "a",
        "2026-10-13T04:00:00Z",
        Some("2026-10-13T04:00:10Z"),
        Some("ok"),
    )];
    let got = merge_disk_records(disk, &[legacy]);
    assert_eq!(got.len(), 1, "老记录不该被并进来");
}

/// 活记录比落盘的更新 ⇒ 排在最前；同时刻并列保持稳定（磁盘在前）。
#[test]
fn merge_sorts_newest_first_and_stays_stable_on_ties() {
    let disk = vec![
        rec(
            "d2",
            "2026-10-13T04:00:00Z",
            Some("2026-10-13T04:00:10Z"),
            Some("ok"),
        ),
        rec(
            "d1",
            "2026-10-13T04:00:00Z",
            Some("2026-10-13T04:00:20Z"),
            Some("ok"),
        ),
    ];
    let live = vec![rec("live", "2026-10-13T03:00:00Z", None, Some("running"))];
    let got = merge_disk_records(disk, &live);
    let ids: Vec<&str> = got.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["d2", "d1", "live"],
        "新的在前；同一秒的并列不许乱"
    );
}

/// **整条 reload 路径**：start_run（落 running 行）→ load_history_from_disk
/// ⇒ 那条 running 必须还在 `run_detail` 读得到的地方（以前就是这儿被抹掉的）。
#[test]
fn reload_history_keeps_the_running_run_readable() {
    let s = status_with(&["c1-reload_history_keeps_the_running_run_readable"]);
    s.start_run(
        "c1-reload_history_keeps_the_running_run_readable",
        rec("r1", "2026-10-13T04:00:00Z", None, Some("running")),
    );
    assert!(
        s.run_detail("c1-reload_history_keeps_the_running_run_readable", "r1")
            .is_some(),
        "reload 前要能读到"
    );

    s.load_history_from_disk(); // 盘上有 r1 的 running 行；内存那份仍要被并回来

    assert!(
        s.run_detail("c1-reload_history_keeps_the_running_run_readable", "r1")
            .is_some(),
        "reload 之后还必须能读到 —— 不然界面就 404 了"
    );
    assert_eq!(
        s.run_detail("c1-reload_history_keeps_the_running_run_readable", "r1")
            .unwrap()
            .run
            .state(),
        "running"
    );
}

/// 连接改名 / 临时从配置里删掉 ⇒ 连接要留着（空壳），别让在跑的执行消失。
#[test]
fn reset_keeps_connections_that_still_have_active_runs() {
    let s = status_with(&["开发机"]);
    s.start_run(
        "开发机",
        rec("r1", "2026-10-13T04:00:00Z", None, Some("running")),
    );

    // 用户把连接改名成「新名字」
    s.reset(&["新名字".to_owned()]);
    let names: Vec<String> = s
        .snapshot()
        .connections
        .iter()
        .map(|c| c.name.clone())
        .collect();
    assert!(
        names.contains(&"开发机".to_owned()),
        "还有活执行，旧名字要留着：{names:?}"
    );
    assert!(names.contains(&"新名字".to_owned()), "新名字也要在");
    assert!(
        s.run_detail("开发机", "r1").is_some(),
        "在跑的执行还得能读到"
    );
}

/// 没有活执行的孤儿连接 ⇒ 下一次 reset 收走（别永远留空壳）。
#[test]
fn reset_drops_orphan_connections_without_active_runs() {
    let s = status_with(&["开发机", "另一台"]);
    s.start_run(
        "开发机",
        rec(
            "r1",
            "2026-10-13T04:00:00Z",
            Some("2026-10-13T04:00:30Z"),
            Some("ok"),
        ),
    );
    s.reset(&["另一台".to_owned()]);
    let names: Vec<String> = s
        .snapshot()
        .connections
        .iter()
        .map(|c| c.name.clone())
        .collect();
    assert_eq!(
        names,
        vec!["另一台".to_owned()],
        "跑完的空壳要收走：{names:?}"
    );
}

/// 同名连接**保留**已有记录（老行为，别回归）。
#[test]
fn reset_keeps_records_for_same_named_connections() {
    let s = status_with(&["c1-reset_keeps_records_for_same_named_connections"]);
    s.start_run(
        "c1-reset_keeps_records_for_same_named_connections",
        rec(
            "r1",
            "2026-10-13T04:00:00Z",
            Some("2026-10-13T04:00:30Z"),
            Some("ok"),
        ),
    );
    s.reset(&["c1-reset_keeps_records_for_same_named_connections".to_owned()]);
    assert_eq!(s.snapshot().connections[0].runs.len(), 1);
}

/// 轮次行的**可选**字段（`id` / `status` / `finished_at` / `trigger`）缺了要读得动 ——
/// 缺一个就整条读废太脆。但 `thread_id` 是**必填**：一条轮次必须归属某条会话，
/// 没有它就只能「按连接扫所有文件」找归属，正是这次改版的根源 ⇒ 宁可当场报错，不给默认值。
#[test]
fn turn_lines_tolerate_missing_optional_fields_but_require_the_thread() {
    let line = r#"{"at":"2026-10-01T10:00:00+08:00","event_type":"task.assigned",
        "task_key":"PROJ-1","program":"claude","ok":true,"detail":"正常结束",
        "thread_id":"t1"}"#;
    let r: RunRecord = serde_json::from_str(line).expect("缺了可选字段也得读得动");
    assert_eq!(r.id, "", "没有 id 就是空串");
    assert_eq!(r.status, None);
    assert_eq!(r.finished_at, None);
    assert_eq!(r.trigger, None);
    // 界面按 ok 回推
    assert_eq!(r.state(), "ok");
    assert!(!r.is_running());

    let bad = line.replace("\"ok\":true", "\"ok\":false");
    let r2: RunRecord = serde_json::from_str(&bad).unwrap();
    assert_eq!(r2.state(), "failed");

    let no_thread = r#"{"at":"2026-10-01T10:00:00+08:00","event_type":"task.assigned",
        "task_key":"PROJ-1","program":"claude","ok":true,"detail":"正常结束"}"#;
    let e = serde_json::from_str::<RunRecord>(no_thread).unwrap_err();
    assert!(
        e.to_string().contains("thread_id"),
        "缺会话 id 必须当场报出来，不能悄悄归到某条会话：{e}"
    );
}

/// 先落「运行中」、结束再落一次 ⇒ **同一条**记录，不是两条。
#[test]
fn start_then_finish_keeps_one_record() {
    let s = status_with(&["我的开发机"]);
    s.start_run(
        "我的开发机",
        rec("r1", "2026-10-13T04:00:00Z", None, Some("running")),
    );
    let d = s.run_detail("我的开发机", "r1").expect("运行中就该能读到");
    assert!(d.run.is_running(), "刚开始必须是 running");

    s.start_run(
        "我的开发机",
        rec(
            "r1",
            "2026-10-13T04:00:00Z",
            Some("2026-10-13T04:00:30Z"),
            Some("ok"),
        ),
    );
    let snap = s.snapshot();
    let runs = &snap.connections[0].runs;
    assert_eq!(runs.len(), 1, "同一个 run id 只能有一条记录：{runs:?}");
    assert_eq!(runs[0].state(), "ok");
}

/// 产物按**时间窗**落到对应的那次执行上；落在所有执行之外的丢掉。
#[test]
fn artifact_lands_on_the_run_whose_window_covers_it() {
    let s = status_with(&["c1-artifact_lands_on_the_run_whose_window_covers_it"]);
    s.start_run(
        "c1-artifact_lands_on_the_run_whose_window_covers_it",
        rec(
            "a",
            "2026-10-13T04:00:00Z",
            Some("2026-10-13T04:00:30Z"),
            Some("ok"),
        ),
    );
    s.start_run(
        "c1-artifact_lands_on_the_run_whose_window_covers_it",
        rec("b", "2026-10-13T04:01:00Z", None, Some("running")),
    );

    s.push_artifact(
        "c1-artifact_lands_on_the_run_whose_window_covers_it",
        art("x1", "2026-10-13T04:00:10Z"),
    ); // 落在 a 的窗口里
    s.push_artifact(
        "c1-artifact_lands_on_the_run_whose_window_covers_it",
        art("x2", "2026-10-13T04:01:10Z"),
    ); // 落在 b 的窗口里
    s.push_artifact(
        "c1-artifact_lands_on_the_run_whose_window_covers_it",
        art("x3", "2026-10-13T03:59:00Z"),
    ); // 比所有执行都早 ⇒ 丢

    let a = s
        .run_detail("c1-artifact_lands_on_the_run_whose_window_covers_it", "a")
        .unwrap();
    assert_eq!(a.artifacts.len(), 1, "a 只该拿到 x1：{:?}", a.artifacts);
    assert_eq!(a.artifacts[0].id, "x1");

    let b = s
        .run_detail("c1-artifact_lands_on_the_run_whose_window_covers_it", "b")
        .unwrap();
    assert_eq!(b.artifacts.len(), 1, "b 只该拿到 x2：{:?}", b.artifacts);
    assert_eq!(b.artifacts[0].id, "x2");
}

/// 连接名对不上 ⇒ 一条都不挂（防止 A 连接的产物跑到 B 连接上）。
#[test]
fn artifact_for_another_connection_is_dropped() {
    let s = status_with(&["c1-artifact_for_another_connection_is_dropped"]);
    s.start_run(
        "c1-artifact_for_another_connection_is_dropped",
        rec("a", "2026-10-13T04:00:00Z", None, Some("running")),
    );
    s.push_artifact("不存在的连接", art("x1", "2026-10-13T04:00:10Z"));
    assert!(
        s.run_detail("c1-artifact_for_another_connection_is_dropped", "a")
            .unwrap()
            .artifacts
            .is_empty()
    );
}

/// 产物超过上限：截断 + **立旗子**（界面要明说，不能静默丢）。
#[test]
fn artifacts_are_capped_and_the_truncation_is_flagged() {
    let s = status_with(&["c1-artifacts_are_capped_and_the_truncation_is_flagged"]);
    s.start_run(
        "c1-artifacts_are_capped_and_the_truncation_is_flagged",
        rec("a", "2026-10-13T04:00:00Z", None, Some("running")),
    );
    for i in 0..(ARTIFACTS_PER_RUN + 5) {
        s.push_artifact(
            "c1-artifacts_are_capped_and_the_truncation_is_flagged",
            art(&format!("x{i}"), "2026-10-13T04:00:10Z"),
        );
    }
    let d = s
        .run_detail("c1-artifacts_are_capped_and_the_truncation_is_flagged", "a")
        .unwrap();
    assert_eq!(d.artifacts.len(), ARTIFACTS_PER_RUN);
    assert!(d.artifacts_truncated, "截断了就必须立旗子");
}

/// 「停止」的语义：先登记 pid → 请求停止拿得到 pid 且被标记；
/// 执行结束（注销）之后再点 ⇒ `None`（界面据此知道「已经结束了，刷新吧」）。
#[test]
fn stop_returns_the_pid_only_while_the_run_is_alive() {
    let s = status_with(&["c1-stop_returns_the_pid_only_while_the_run_is_alive"]);
    let mut live = s.begin_run(
        "c1-stop_returns_the_pid_only_while_the_run_is_alive",
        "a",
        None,
    );
    s.start_run(
        "c1-stop_returns_the_pid_only_while_the_run_is_alive",
        rec("a", "2026-10-13T04:00:00Z", None, Some("running")),
    );
    live.attach_pid(4242);

    assert_eq!(s.request_stop_with_reason("a", "已手动停止"), Some(4242));
    assert!(
        s.stop_requested("a"),
        "点过停止要记住 —— 结束时要写 stopped 而不是 failed"
    );

    live.end();
    assert_eq!(
        s.request_stop_with_reason("a", "已手动停止"),
        None,
        "已经结束了就不该再返回 pid"
    );
    // 没登记过的 run 同样是 None
    assert_eq!(s.request_stop_with_reason("不存在", "已手动停止"), None);
}

/// 还在准备阶段（`Starting`）就点了停止：意图和原因先记下，等挂上进程再拿得到 pid。
/// 无人值守 watchdog 靠这一条 —— 到点时进程还没起来，不能把这次超时丢掉。
#[test]
fn stop_during_starting_keeps_the_intent_until_the_pid_attaches() {
    let s = status_with(&["c1-stop_during_starting_keeps_the_intent_until_the_pid_attaches"]);
    let mut live = s.begin_run(
        "c1-stop_during_starting_keeps_the_intent_until_the_pid_attaches",
        "a",
        None,
    );

    assert_eq!(
        s.request_stop_with_reason("a", "无人值守单轮超时"),
        None,
        "还没挂上进程，没处发信号"
    );
    assert!(s.stop_requested("a"), "但意图要留住");
    assert_eq!(s.stop_reason("a").as_deref(), Some("无人值守单轮超时"));

    live.attach_pid(4242);
    assert_eq!(
        s.request_stop_with_reason("a", "无人值守单轮超时"),
        Some(4242),
        "挂上进程后再请求一次就该拿到 pid"
    );
    live.end();
}

/// `has_running` 跟着状态走（活动流轮询靠它决定轮询快慢）。
#[test]
fn has_running_tracks_the_run_status() {
    let s = status_with(&["c1-has_running_tracks_the_run_status"]);
    assert!(
        !s.has_running("c1-has_running_tracks_the_run_status"),
        "一开始没有在跑的"
    );
    let live = s.begin_run("c1-has_running_tracks_the_run_status", "a", None);
    s.start_run(
        "c1-has_running_tracks_the_run_status",
        rec("a", "2026-10-13T04:00:00Z", None, Some("running")),
    );
    assert!(s.has_running("c1-has_running_tracks_the_run_status"));
    live.end();
    s.start_run(
        "c1-has_running_tracks_the_run_status",
        rec(
            "a",
            "2026-10-13T04:00:00Z",
            Some("2026-10-13T04:00:09Z"),
            Some("stopped"),
        ),
    );
    assert!(
        !s.has_running("c1-has_running_tracks_the_run_status"),
        "结束了就不算在跑"
    );
    assert!(!s.has_running("没这个连接"));
}

/// `running_thread_ids`：左栏条目转圈靠它 —— 只算 `running` 的轮次，
/// 结束 / idle 的都不算；同一会话多条在跑只出现一次。
#[test]
fn running_thread_ids_tracks_live_runs_only() {
    let s = status_with(&["c1-running_thread_ids_tracks_live_runs_only"]);
    assert!(
        s.running_thread_ids("c1-running_thread_ids_tracks_live_runs_only")
            .is_empty()
    );
    assert!(s.running_thread_ids("没这个连接").is_empty());

    let mut live = rec("a", "2026-10-13T04:00:00Z", None, Some("running"));
    live.thread_id = "t1".to_owned();
    let ga = s.begin_run(
        "c1-running_thread_ids_tracks_live_runs_only",
        "a",
        Some("t1"),
    );
    s.start_run("c1-running_thread_ids_tracks_live_runs_only", live.clone());
    // 同一会话再来一条在跑的 ⇒ 去重后仍只有一个 id。
    let mut live2 = rec("b", "2026-10-13T04:01:00Z", None, Some("running"));
    live2.thread_id = "t1".to_owned();
    let gb = s.begin_run(
        "c1-running_thread_ids_tracks_live_runs_only",
        "b",
        Some("t1"),
    );
    s.start_run("c1-running_thread_ids_tracks_live_runs_only", live2);
    // idle = CLI 答完停在输入框，不是「在执行」（进程还活着 ⇒ 存活凭证也在）。
    let mut idle = rec("c", "2026-10-13T04:03:00Z", None, Some(IDLE));
    idle.thread_id = "t2".to_owned();
    let gc = s.begin_run(
        "c1-running_thread_ids_tracks_live_runs_only",
        "c",
        Some("t2"),
    );
    s.start_run("c1-running_thread_ids_tracks_live_runs_only", idle);

    assert_eq!(
        s.running_thread_ids("c1-running_thread_ids_tracks_live_runs_only"),
        vec!["t1".to_owned()]
    );

    // 结束后从集合里消失。
    drop((ga, gb, gc));
    let mut done = live;
    done.finished_at = Some("2026-10-13T04:00:09Z".to_owned());
    done.status = Some("ok".to_owned());
    s.start_run("c1-running_thread_ids_tracks_live_runs_only", done);
    let mut done2 = rec(
        "b",
        "2026-10-13T04:01:00Z",
        Some("2026-10-13T04:01:09Z"),
        Some("ok"),
    );
    done2.thread_id = "t1".to_owned();
    s.start_run("c1-running_thread_ids_tracks_live_runs_only", done2);
    assert!(
        s.running_thread_ids("c1-running_thread_ids_tracks_live_runs_only")
            .is_empty(),
        "结束了就不算在跑"
    );
}

/// 占位：同一会话同一时刻只有一个持有者，drop 后放回；已有轮次在跑时拿不到。
/// （2026-10-28 用户：同一会话同时只跑一轮是全局约束 —— 靠「跑之前查一眼」堵不住。）
#[test]
fn thread_claim_is_exclusive_until_dropped() {
    let s = status_with(&["c1-thread_claim_is_exclusive_until_dropped"]);
    let first = s
        .try_claim_thread("c1-thread_claim_is_exclusive_until_dropped", "t1")
        .expect("没人占，必须拿得到");
    assert!(
        s.try_claim_thread("c1-thread_claim_is_exclusive_until_dropped", "t1")
            .is_none(),
        "同一会话不能占两次"
    );
    assert!(
        s.try_claim_thread("c1-thread_claim_is_exclusive_until_dropped", "t2")
            .is_some(),
        "不同会话互不影响"
    );
    drop(first);
    assert!(
        s.try_claim_thread("c1-thread_claim_is_exclusive_until_dropped", "t1")
            .is_some(),
        "放回之后必须能再占"
    );

    // 已经有轮次在跑（手动 / 定时任务 / 群机器人不走占位表）⇒ 也拿不到。
    let mut running = rec("a", "2026-10-13T04:00:00Z", None, Some("running"));
    running.thread_id = "t3".to_owned();
    let live = s.begin_run(
        "c1-thread_claim_is_exclusive_until_dropped",
        "a",
        Some("t3"),
    );
    s.start_run("c1-thread_claim_is_exclusive_until_dropped", running);
    assert!(
        s.try_claim_thread("c1-thread_claim_is_exclusive_until_dropped", "t3")
            .is_none(),
        "在跑的会话不许再占"
    );
    drop(live);
}

/// **记录 ≠ 算数**：一条写着 `running` 的记录，如果存活表里没有它，就不是「在跑」。
///
/// 这是整套收敛的判据（重启残留、写盘失败都会留下这种记录）。建了存活凭证之后，
/// 所有「谁在跑」的查询同时变真 —— 它们读的是同一张表。
#[test]
fn a_running_record_without_a_guard_is_not_live() {
    let conn = "幽灵不算活";
    let s = status_with(&[conn]);
    let mut ghost = rec("g", "2026-10-13T04:00:00Z", None, Some("running"));
    ghost.thread_id = "t1".to_owned();
    s.start_run(conn, ghost.clone());

    assert!(!s.is_live("g"), "没建凭证 ⇒ 不算活");
    assert!(!s.has_running(conn), "活动流轮询别跟着幽灵加速");
    assert!(s.live_thread_states(conn).is_empty(), "左栏别转圈");
    assert!(s.can_forget(conn, "g"), "幽灵必须删得掉");

    let live = s.begin_run(conn, "g", Some("t1"));
    assert!(s.is_live("g"));
    assert!(s.has_running(conn));
    assert_eq!(s.running_thread_ids(conn), vec!["t1".to_owned()]);
    assert!(!s.can_forget(conn, "g"));

    live.end();
    assert!(!s.is_live("g"), "销账之后立刻回到「没在跑」");
}

/// 策略位（无人值守 / 没人能批）挂在同一条存活项上：先 `mark_*` 后 `begin_run`
/// 不会丢，Drop 之后一起消失（不存在「执行早结束了还一直按无人值守算」）。
#[test]
fn policy_flags_live_and_die_with_the_run() {
    let s = status_with(&["c1-policy_flags_live_and_die_with_the_run"]);
    s.mark_unattended("a");
    s.mark_no_approver("a");
    let mut live = s.begin_run("c1-policy_flags_live_and_die_with_the_run", "a", Some("t1"));
    live.attach_builtin();
    assert!(s.is_unattended("a"));
    assert!(s.is_no_approver("a"));
    assert_eq!(
        s.request_stop_with_reason("a", "已手动停止"),
        Some(0),
        "内置执行靠协作式取消"
    );

    live.end();
    assert!(!s.is_unattended("a"));
    assert!(!s.is_no_approver("a"));
}

/// 内存里只留最近 `RUNS_KEPT_MEM` 次执行的产物 —— 被挤掉的 run 的内存态要一起清掉，
/// 否则跑一整晚会一直涨。
///
/// ⚠️ 这条的 id 必须**全局唯一**（不能用 `old` 那种大路货）：`run_detail` 现在内存里
///    找不到会**回磁盘找**，而同一个测试二进制里别的用例会往同名连接落 `old` ——
///    撞上了这条断言就变成随机的。
#[test]
fn artifacts_of_evicted_runs_are_released() {
    let s = status_with(&["c1-artifacts_of_evicted_runs_are_released"]);
    s.start_run(
        "c1-artifacts_of_evicted_runs_are_released",
        rec("evicted", "2026-10-13T04:00:00Z", None, Some("running")),
    );
    s.push_artifact(
        "c1-artifacts_of_evicted_runs_are_released",
        art("x1", "2026-10-13T04:00:01Z"),
    );
    assert_eq!(
        s.run_detail("c1-artifacts_of_evicted_runs_are_released", "evicted")
            .unwrap()
            .artifacts
            .len(),
        1
    );

    // 再塞满 RUNS_KEPT_MEM 条新的，把 evicted 挤出去
    for i in 0..RUNS_KEPT_MEM {
        s.start_run(
            "c1-artifacts_of_evicted_runs_are_released",
            rec(
                &format!("n{i}"),
                "2026-10-13T05:00:00Z",
                None,
                Some("running"),
            ),
        );
    }
    // 2026-11-24 起 `start_run` 会落一条 running 行：被挤出内存后详情仍能从盘上读到，
    // 但产物只在内存 —— 那部分必须跟着放掉，不能挂在一条磁盘记录上假装还在。
    let evicted = s
        .run_detail("c1-artifacts_of_evicted_runs_are_released", "evicted")
        .expect("运行中轮次已落盘 ⇒ 挤出内存后详情仍可读");
    assert!(
        evicted.artifacts.is_empty(),
        "被挤掉的 run 的产物要跟着放掉"
    );
    assert!(
        s.artifacts.lock().unwrap().get("evicted").is_none(),
        "内存里的产物表也要清干净"
    );
}

/// 工具调用记录：调的时候 `is_error=None`（在跑），结果回来按调用 id 回标成败；
/// `run_detail` 把它带出去给流程图。纯读/查的活（没产物）也靠它有完整轨迹。
#[test]
fn tool_calls_are_recorded_and_marked_by_id() {
    let s = status_with(&["c1-tool_calls_are_recorded_and_marked_by_id"]);
    s.start_run(
        "c1-tool_calls_are_recorded_and_marked_by_id",
        rec("a", "2026-10-13T04:00:00Z", None, Some("running")),
    );
    let call = |id: &str, name: &str| ToolCallRecord {
        id: id.to_owned(),
        name: name.to_owned(),
        hint: "PROJ-1".to_owned(),
        args: None,
        result: None,
        full_result: None,
        kind: None,
        diff: None,
        is_error: None,
        error: None,
        at: "2026-10-13T04:00:01Z".to_owned(),
        finished_at: None,
        duration_ms: None,
        image: None,
    };
    s.push_tool_call("a", call("call_1", "get_task"));
    s.push_tool_call("a", call("call_2", "run_command"));
    // 第一笔成了、第二笔败了
    s.mark_tool_result("a", "call_1", false, Some("查到 1 条任务"));
    s.mark_tool_result("a", "call_2", true, Some("403 Forbidden 只有超管"));

    let d = s
        .run_detail("c1-tool_calls_are_recorded_and_marked_by_id", "a")
        .expect("记录还在");
    assert_eq!(d.tool_calls.len(), 2);
    assert_eq!(d.tool_calls[0].is_error, Some(false), "call_1 成了");
    assert_eq!(d.tool_calls[1].is_error, Some(true), "call_2 败了");
    // 结果回来时补上结束时刻 + 耗时（把「工具慢」和「模型慢」分开）
    assert!(d.tool_calls[0].finished_at.is_some(), "回来的工具要有结束时刻");
    assert!(d.tool_calls[0].duration_ms.is_some(), "回来的工具要有耗时");
    assert_eq!(d.tool_calls[0].result.as_deref(), Some("查到 1 条任务"));
    assert_eq!(
        d.tool_calls[1].result.as_deref(),
        Some("403 Forbidden 只有超管")
    );
    // 败了 ⇒ 错误原文进 `error`（对话流工具行点击展开用），成了的不存
    assert_eq!(d.tool_calls[0].error, None);
    assert_eq!(
        d.tool_calls[1].error.as_deref(),
        Some("403 Forbidden 只有超管")
    );
    // 对不上的 id 不炸、也不误标别人
    s.mark_tool_result("a", "不存在的", true, None);
    assert_eq!(d.tool_calls[0].name, "get_task");
    // 序列化出去给前端（流程图据此画节点）
    let v = serde_json::to_value(&d).unwrap();
    assert_eq!(v["tool_calls"][0]["name"], "get_task");
    assert_eq!(v["tool_calls"][1]["is_error"], true);

    // 迁移第①步：完整原文只进内存供会话链用 —— `skip_serializing_if` 保证
    // 前端载荷（run_detail / snapshot）和 history 落盘都不带它。
    assert_eq!(
        d.tool_calls[0].full_result.as_deref(),
        Some("查到 1 条任务"),
        "完整原文要存（链真源用）"
    );
    assert!(v["tool_calls"][0].get("full_result").is_none(), "序列化跳过");
    let snap2 = serde_json::to_value(s.snapshot()).unwrap();
    assert!(
        snap2["connections"][0]["runs"][0]["tool_calls"]
            .as_array()
            .map(|a| a.iter().all(|c| c.get("full_result").is_none()))
            .unwrap_or(true),
        "轮询快照也不带完整原文"
    );

    // `/api/status`（高频轮询）只带瘦记录：工具入参 / 结果 / diff 不该跟着每拍走。
    let snap = serde_json::to_value(s.snapshot()).unwrap();
    let row = &snap["connections"][0]["runs"][0];
    assert_eq!(row["id"], "a");
    assert!(
        row.get("tool_calls").is_none(),
        "运行快照不该背整份工具调用：{row}"
    );
    assert!(row.get("args").is_none(), "更不该背单条入参：{row}");
}

/// 迁移第①步的保险丝：完整原文撞 [`TOOL_RESULT_FULL_MAX`] 就不存，
/// 让链侧诚实标 `complete=false`，而不是悄悄变成另一个截断版。
#[test]
fn oversized_full_result_is_not_stored() {
    let s = Status::new(&["full-cap".to_owned()]);
    let r = rec(
        "full-cap",
        "2026-11-14T04:00:00Z",
        None,
        Some("running"),
    );
    s.start_run("full-cap", r);
    let call = ToolCallRecord {
        id: "c-big".to_owned(),
        name: "run_command".to_owned(),
        hint: "cat everything".to_owned(),
        args: None,
        result: None,
        full_result: None,
        kind: None,
        diff: None,
        is_error: None,
        error: None,
        at: "2026-11-14T04:00:01Z".to_owned(),
        finished_at: None,
        duration_ms: None,
        image: None,
    };
    s.push_tool_call("full-cap", call);
    let huge: String = "词".repeat(TOOL_RESULT_FULL_MAX + 1);
    s.mark_tool_result("full-cap", "c-big", false, Some(&huge));
    let d = s.run_detail("full-cap", "full-cap").expect("记录还在");
    assert!(d.tool_calls[0].full_result.is_none(), "超限不存完整原文");
    assert!(
        d.tool_calls[0]
            .result
            .as_deref()
            .is_some_and(|t| t.ends_with('…')),
        "短预览照旧截断"
    );

    // 贴着上限：存。
    s.push_tool_call(
        "full-cap",
        ToolCallRecord {
            id: "c-edge".to_owned(),
            name: "read_file".to_owned(),
            hint: "a.rs".to_owned(),
            args: None,
            result: None,
            full_result: None,
            kind: None,
            diff: None,
            is_error: None,
            error: None,
            at: "2026-11-14T04:00:02Z".to_owned(),
            finished_at: None,
            duration_ms: None,
            image: None,
        },
    );
    let edge: String = "字".repeat(TOOL_RESULT_FULL_MAX);
    s.mark_tool_result("full-cap", "c-edge", false, Some(&edge));
    let d2 = s.run_detail("full-cap", "full-cap").expect("记录还在");
    assert_eq!(d2.tool_calls[1].full_result.as_deref(), Some(&edge[..]));
}

/// `read_file` 读到图 / agent 自己截的图：路径只能来自**这一步的入参**，
/// 界面拿图走 `GET /api/runs/media`，不能自己塞路径进来（否则就是读盘后门）。
#[test]
fn tool_image_is_remembered_from_args_only() {
    let conn = "c1-tool_image_is_remembered_from_args_only";
    let s = status_with(&[conn]);
    let mut r = rec("img1", "2026-11-14T04:00:00Z", None, Some("running"));
    r.workdir = Some("/tmp/wd".to_owned());
    s.start_run(conn, r);
    let call = |id: &str, args: Option<serde_json::Value>| ToolCallRecord {
        id: id.to_owned(),
        name: "read_file".to_owned(),
        hint: "shot.png".to_owned(),
        args,
        result: None,
        full_result: None,
        kind: None,
        diff: None,
        is_error: None,
        error: None,
        at: "2026-11-14T04:00:01Z".to_owned(),
        finished_at: None,
        duration_ms: None,
        image: None,
    };
    // 绝对路径（会话调试目录里的截图就是这种）
    s.push_tool_call(
        "img1",
        call("c1", Some(serde_json::json!({ "path": "/tmp/shot.png" }))),
    );
    // 相对路径（工作目录里的图）
    s.push_tool_call(
        "img1",
        call("c2", Some(serde_json::json!({ "path": "shots/a.png" }))),
    );
    // 结果里有图但入参没路径（MCP 自带图那种）⇒ 不记，界面照旧只显示文字
    s.push_tool_call("img1", call("c3", Some(serde_json::json!({ "limit": 5 }))));
    s.mark_tool_image("img1", "c1");
    s.mark_tool_image("img1", "c2");
    s.mark_tool_image("img1", "c3");
    s.mark_tool_image("img1", "不存在的");

    let (p, mime, wd) = s.tool_image(conn, "img1", "c1").expect("c1 带图");
    assert_eq!(p, "/tmp/shot.png");
    assert_eq!(mime, "image/png");
    assert_eq!(wd.as_deref(), Some("/tmp/wd"));
    let (p2, _, _) = s.tool_image(conn, "img1", "c2").expect("c2 带图");
    assert_eq!(p2, "shots/a.png", "相对路径原样存，拼工作目录交给接口");
    assert!(s.tool_image(conn, "img1", "c3").is_none(), "入参没路径就不记");
    assert!(s.tool_image(conn, "img1", "不存在").is_none());
    // run_id 是唯一主键：连接名只是找历史文件用，写错时按运行时归属仍能定位同一条。
    assert!(s.tool_image("别的连接", "img1", "c1").is_some(), "按 run_id 找归属");

    // 序列化给界面：只带指针（路径 + mime），不带图片字节。
    let v = serde_json::to_value(s.run_detail(conn, "img1").unwrap()).unwrap();
    assert_eq!(v["tool_calls"][0]["image"]["path"], "/tmp/shot.png");
    assert!(v["tool_calls"][0]["image"].get("data").is_none());
    assert!(v["tool_calls"][2]["image"].is_null());
}

/// 工具**自己造出来的文件**：由工具在结果里结构化声明路径（主循环按 key 取到后调
/// `mark_tool_artifact`），记进 `image` 指针 ⇒ 界面工具行出缩略图 / 可点签、点开右栏预览。
/// 不认工具名、不解析文案（2026-11-16 用户嫌硬编码耦合）——契约的解析在 `artifact.rs` 测。
#[test]
fn declared_artifact_is_remembered_as_tool_image() {
    let conn = "c1-declared_artifact_is_remembered_as_tool_image";
    let s = status_with(&[conn]);
    let mut r = rec("media1", "2026-11-16T12:00:00Z", None, Some("running"));
    r.workdir = Some("/tmp/wd".to_owned());
    s.start_run(conn, r);
    let call = |id: &str, name: &str| ToolCallRecord {
        id: id.to_owned(),
        name: name.to_owned(),
        hint: String::new(),
        args: None,
        result: None,
        full_result: None,
        kind: None,
        diff: None,
        is_error: None,
        error: None,
        at: "2026-11-16T12:00:01Z".to_owned(),
        finished_at: None,
        duration_ms: None,
        image: None,
    };
    // 工具名随便叫什么都能声明产物 —— 不再有白名单。
    s.push_tool_call("media1", call("c-img", "generate_image"));
    s.push_tool_call("media1", call("c-vid", "a_future_video_tool"));
    s.push_tool_call("media1", call("c-empty", "some_tool"));
    s.mark_tool_artifact("media1", "c-img", "/tmp/wd/image-20261116-205641.png");
    s.mark_tool_artifact("media1", "c-vid", "/tmp/wd/video-001.mp4");
    s.mark_tool_artifact("media1", "c-empty", "   "); // 空路径不记

    let (p, mime, _) = s.tool_image(conn, "media1", "c-img").expect("生图带产物");
    assert_eq!(p, "/tmp/wd/image-20261116-205641.png");
    assert_eq!(mime, "image/png");
    let (_, mime, _) = s.tool_image(conn, "media1", "c-vid").expect("生视频带产物");
    assert_eq!(mime, "video/mp4");
    assert!(s.tool_image(conn, "media1", "c-empty").is_none(), "空路径不记");
}

/// 画像的排序必须有决胜键：倍数并列的工具（p50 == p95 的「稳定工具」）在两次采样里
/// 顺序要一致 —— 桶是每次采样现建的 HashMap、迭代顺序各不相同，没有决胜键就会
/// 每秒洗一次牌（2026-11-15 用户报：「我根本没有任何活动，顺序一直在动」）。
#[test]
fn tool_stats_tie_order_is_stable_across_samples() {
    let s = status_with(&["c1-stat"]);
    let call = |id: &str, name: &str, ms: u64| ToolCallRecord {
        id: id.to_owned(),
        name: name.to_owned(),
        hint: String::new(),
        args: None,
        result: None,
        full_result: None,
        kind: None,
        diff: None,
        is_error: Some(false),
        error: None,
        at: "2026-10-13T04:00:01Z".to_owned(),
        finished_at: Some("2026-10-13T04:00:02Z".to_owned()),
        duration_ms: Some(ms),
        image: None,
    };
    s.start_run(
        "c1-stat",
        rec("s1", "2026-10-13T04:00:00Z", None, Some("running")),
    );
    // 两个耗时完全稳定的工具（p50 == p95 ⇒ 离群倍数并列）
    s.push_tool_call("s1", call("a1", "zeta", 100));
    s.push_tool_call("s1", call("a2", "alpha", 100));

    let names = |d: &Diagnostics| {
        d.tool_stats
            .iter()
            .map(|t| t.name.clone())
            .collect::<Vec<_>>()
    };
    let first = names(&s.diagnostics(&crate::config::Config::empty()));
    let second = names(&s.diagnostics(&crate::config::Config::empty()));
    assert_eq!(first.len(), 2, "{first:?}");
    assert_eq!(first, second, "倍数并列的工具两次采样要同序");
    assert!(
        first.contains(&"zeta".to_owned()) && first.contains(&"alpha".to_owned()),
        "{first:?}"
    );
}

/// 会话里发下一条消息、上一轮已落账：**新一轮还在跑**的那一拍，`?thread=1` 也要给得出
/// 占用（`used` = 上一轮报过的峰值）—— 界面上那条上下文进度靠它撑过执行期。
/// （2026-11-16 用户报：多轮对话里发一条消息，数值当场全没，等跑完才回来 —— 先验后端。）
#[test]
fn thread_usage_survives_while_the_new_run_is_running() {
    let s = status_with(&["c1-ctx"]);
    let settings = crate::config::AssistantSettings {
        active_provider: Some("p".to_owned()),
        active_model: Some("m".to_owned()),
        keys: {
            let mut k = crate::config::ProviderKey {
                api_key: "k".to_owned(),
                ..crate::config::ProviderKey::default()
            };
            k.model_contexts.insert("m".to_owned(), 300_000);
            let mut m = std::collections::HashMap::new();
            m.insert("p".to_owned(), k);
            m
        },
        ..crate::config::AssistantSettings::default()
    };

    // 上一轮：跑完、报过 120K。
    let mut r1 = rec("u1", "2026-10-13T04:00:00Z", Some("2026-10-13T04:01:00Z"), Some("ok"));
    r1.builtin = true;
    r1.thread_id = "t-ctx".to_owned();
    r1.peak_input_tokens = Some(120_000);
    s.record_run("c1-ctx", r1);
    // 新一轮：还在跑（start_run = 只进内存，不落盘）。
    let mut r2 = rec("u2", "2026-10-13T04:05:00Z", None, Some("running"));
    r2.builtin = true;
    r2.thread_id = "t-ctx".to_owned();
    s.start_run("c1-ctx", r2);

    let (turns, usage) =
        s.thread_window_and_usage("c1-ctx", "u2", Some("t-ctx"), 5, &settings);
    let u = usage.unwrap_or_else(|| panic!("running 期间占用不能是 None（turns={:?}）", turns.len()));
    assert_eq!(u.used, Some(120_000), "used = 上一轮报回来的峰值");
    assert_eq!(u.max, 300_000);
    assert_eq!(u.window, 300_000, "原始窗口 = model_contexts");
}

/// 诊断面板要能回答「这一轮卡在工具还是等模型」：有未回结果的工具 ⇒ phase=tool。
#[test]
fn diagnostics_marks_a_run_stuck_on_a_tool() {
    let s = status_with(&["c1-diagnostics"]);
    s.start_run(
        "c1-diagnostics",
        rec("d1", "2026-10-13T04:00:00Z", None, Some("running")),
    );
    s.push_tool_call(
        "d1",
        ToolCallRecord {
            id: "call_x".to_owned(),
            name: "run_command".to_owned(),
            hint: "npm test".to_owned(),
            args: None,
            result: None,
            full_result: None,
            kind: None,
            diff: None,
            is_error: None,
            error: None,
            at: "2026-10-13T04:00:01Z".to_owned(),
            finished_at: None,
            duration_ms: None,
            image: None,
        },
    );

    let d = s.diagnostics(&crate::config::Config::empty());
    assert_eq!(d.runs.len(), 1);
    assert_eq!(d.runs[0].phase, "tool", "有工具在跑就别显示成等模型");
    assert_eq!(d.runs[0].running_tools, 1);
    assert_eq!(d.running_tools.len(), 1);
    assert_eq!(d.running_tools[0].name, "run_command");
    assert!(d.uptime_secs < 60);

    // 执行循环写了真实阶段 ⇒ 面板不再靠工具表估算，并带上「进入这个阶段多久」。
    s.set_phase("d1", "compact");
    let d = s.diagnostics(&crate::config::Config::empty());
    assert_eq!(d.runs[0].phase, "compact");
    assert!(d.runs[0].phase_ms.is_some(), "阶段要带时长");
    s.clear_phase("d1");
    let d = s.diagnostics(&crate::config::Config::empty());
    assert_eq!(d.runs[0].phase, "tool", "阶段摘掉后回落到工具表估算");
}

/// 文件写类工具成了 ⇒ 从返回的 JSON 里把 `diff` 抠出来存（对话流变更卡片显示对比用）。
#[test]
fn file_tool_diff_is_extracted_on_success() {
    let s = status_with(&["c1-file_tool_diff_is_extracted_on_success"]);
    s.start_run(
        "c1-file_tool_diff_is_extracted_on_success",
        rec("a", "2026-10-13T04:00:00Z", None, Some("running")),
    );
    s.push_tool_call(
        "a",
        ToolCallRecord {
            id: "c1-file_tool_diff_is_extracted_on_success".to_owned(),
            name: "edit_file".to_owned(),
            hint: "src/main.rs".to_owned(),
            args: None,
            result: None,
            full_result: None,
            kind: Some("file".to_owned()),
            diff: None,
            is_error: None,
            error: None,
            at: "2026-10-13T04:00:01Z".to_owned(),
            finished_at: None,
            duration_ms: None,
            image: None,
        },
    );
    // 成了，返回是带 diff 的 JSON
    s.mark_tool_result(
        "a",
        "c1-file_tool_diff_is_extracted_on_success",
        false,
        Some(r#"{"replaced":1,"diff":"--- a/src/main.rs\n+++ b/src/main.rs\n-old\n+new"}"#),
    );
    let d = s
        .run_detail("c1-file_tool_diff_is_extracted_on_success", "a")
        .expect("记录还在");
    assert_eq!(
        d.tool_calls[0].diff.as_deref(),
        Some("--- a/src/main.rs\n+++ b/src/main.rs\n-old\n+new")
    );
    // 败了 / 普通工具不存 diff
    s.push_tool_call(
        "a",
        ToolCallRecord {
            id: "c2".to_owned(),
            name: "write_file".to_owned(),
            hint: "x".to_owned(),
            args: None,
            result: None,
            full_result: None,
            kind: Some("file".to_owned()),
            diff: None,
            is_error: None,
            error: None,
            at: "2026-10-13T04:00:02Z".to_owned(),
            finished_at: None,
            duration_ms: None,
            image: None,
        },
    );
    s.mark_tool_result("a", "c2", true, None);
    let d = s
        .run_detail("c1-file_tool_diff_is_extracted_on_success", "a")
        .expect("记录还在");
    assert!(d.tool_calls[1].diff.is_none(), "败了不存 diff");
}

/// `RunDetail` 是给界面的扁平 JSON：`RunRecord` 的字段 + `artifacts` 平铺在一起。
#[test]
fn run_detail_serializes_flat() {
    let s = status_with(&["c1-run_detail_serializes_flat"]);
    s.start_run(
        "c1-run_detail_serializes_flat",
        rec("a", "2026-10-13T04:00:00Z", None, Some("running")),
    );
    s.push_artifact(
        "c1-run_detail_serializes_flat",
        art("x1", "2026-10-13T04:00:01Z"),
    );
    let v = serde_json::to_value(s.run_detail("c1-run_detail_serializes_flat", "a").unwrap())
        .unwrap();
    assert_eq!(v["id"], "a", "RunRecord 的字段要平铺在顶层：{v}");
    assert_eq!(v["status"], "running");
    assert_eq!(v["artifacts"][0]["id"], "x1");
    assert_eq!(v["artifacts"][0]["from_status_name"], "待办");
}

/// **只有给人读的正文走 markdown**（`with_markdown`）。判据是 `kind`：
/// · `text` = 模型给读者的**回答**，本来就是 markdown ⇒ 渲染；
/// · `compact` = 压缩出来的**阶段总结**（卡片里摊开给人读）⇒ 渲染
///   （2026-11-16 用户报摘要里的列表 / 代码块是裸的 `- ` / ```）；
/// · `think` = 模型的**草稿纸**，常是一段带换行的流水账 ⇒ **不渲染**
///   （渲染会把段内换行折成空格、空行全丢，2026-10-15 用户报的就是这个）；
/// · `tool` / `raw` = 日志 ⇒ 不渲染，给它们塞 HTML 只会把等宽对齐搞坏。
#[test]
fn only_the_answer_gets_markdown_html() {
    use crate::stream::{KIND_COMPACT, KIND_TEXT, KIND_THINK, KIND_TOOL, LiveLine};
    let lines = with_markdown(vec![
        LiveLine::new(KIND_TEXT, "| Key | 项目 |\n|---|---|\n| `A` | 恒信 |"),
        LiveLine::new(KIND_COMPACT, "硬约束:\n- **只写六项**\n- 标题照抄"),
        LiveLine::new(KIND_THINK, "先看 **9 个**可访问项目\n\n再决定下一步"),
        LiveLine::new(KIND_TOOL, "运行 `ls -la`"),
        LiveLine::new("raw", "原始一行"),
    ]);
    let html = |i: usize| lines[i].html.clone().unwrap_or_default();
    assert!(
        html(0).contains("<table>"),
        "正文里的表格要真渲染成表格：{}",
        html(0)
    );
    assert!(
        html(1).contains("<ul>") && html(1).contains("<strong>"),
        "压缩摘要里的列表 / 加粗要真渲染：{}",
        html(1)
    );
    assert_eq!(html(2), "", "思考**不**走 markdown（否则换行/空行全没了）");
    assert_eq!(html(3), "", "工具行不是 markdown，不该被渲染");
    assert_eq!(html(4), "", "raw 行不是 markdown，不该被渲染");
    // 原文一个字不动：渲染结果只是**附加**上去的，纯文本永远还在
    // （前端拿不到 `html` 时就是用它兜底的 —— 思考就永远走这条）。
    assert!(lines[0].text.starts_with("| Key | 项目 |"));
    assert!(lines[2].text.contains("\n\n"), "思考的换行要原样留着");
}

/// 轮顶那条**起跑前压缩**的摘要也要渲染：`with_summary_html` 从落库的纯文本
/// `compressed_summary` 现渲出 HTML，不落盘；老记录没有 html 字段也能补上。
#[test]
fn compact_summary_gets_html_on_read() {
    let mut run = rec("s1", "2026-11-16T10:00:00Z", None, Some("ok"));
    run.compressed_summary = Some("- **硬约束**\n- 标题照抄".to_owned());
    let run = with_summary_html(run);
    let html = run.compressed_summary_html.expect("读时补上 HTML");
    assert!(html.contains("<ul>") && html.contains("<strong>"), "摘要 markdown 要渲染：{html}");
    // 纯文本原文还在（前端拿不到 html 时兜底）
    assert!(run.compressed_summary.as_deref().is_some_and(|s| s.contains("- **硬约束**")));
    // 没有摘要时不凭空造 HTML
    let none = with_summary_html(rec("s2", "2026-11-16T10:00:00Z", None, Some("ok")));
    assert_eq!(none.compressed_summary_html, None);
}

/// **进程内执行（内置助手）也要停得掉**。它没有子进程，`request_stop` 找不到 pid 就
/// 直接 `None` ⇒ `stop_run` 报「这次执行已经结束了」⇒ 路由 404 ⇒ 用户点了没反应。
/// 注册 pid=0 的哨兵就是为了给它一个落脚点（`runner::stop_run` 见 0 只置意图、不发信号）。
#[test]
fn a_pidless_run_can_still_be_asked_to_stop() {
    let s = status_with(&["c1-a_pidless_run_can_still_be_asked_to_stop"]);
    let mut live = s.begin_run("c1-a_pidless_run_can_still_be_asked_to_stop", "a", None);
    s.start_run(
        "c1-a_pidless_run_can_still_be_asked_to_stop",
        rec("a", "2026-10-15T04:00:00Z", None, Some("running")),
    );

    assert_eq!(
        s.request_stop_with_reason("a", "已手动停止"),
        None,
        "还没挂上执行形态就停不了 —— 这正是原来内置助手刚起跑时的处境"
    );
    live.attach_builtin();
    assert_eq!(
        s.request_stop_with_reason("a", "已手动停止"),
        Some(0),
        "内置执行要能落停止意图"
    );
    assert!(s.stop_requested("a"), "意图落了，执行循环才读得到");
    assert!(
        !s.can_forget("c1-a_pidless_run_can_still_be_asked_to_stop", "a"),
        "存活凭证在 = 不许删"
    );

    live.end();
    assert!(!s.stop_requested("a"), "注销之后意图也该没了");
}

/// **AI 实时输出**：跑着的时候内存里那份优先 —— 它比落盘的原文完整
/// （原文会被截断到 64KB），而且逐字增量已经被合并成一段话了。
#[test]
fn live_output_wins_over_the_persisted_output() {
    let s = status_with(&["c1-live_output_wins_over_the_persisted_output"]);
    s.start_run(
        "c1-live_output_wins_over_the_persisted_output",
        rec("live-run", "2026-10-13T04:00:00Z", None, Some("running")),
    );
    s.push_live(
        "live-run",
        crate::stream::Step::Push(crate::stream::LiveLine::new("text", "我先")),
    );
    s.push_live(
        "live-run",
        crate::stream::Step::Append("看看这条任务。".to_owned()),
    );
    s.push_live(
        "live-run",
        crate::stream::Step::Push(crate::stream::LiveLine::new("tool", "get_task · A-1")),
    );

    // 故意放一段「和内存那份不一样」的原文：live buffer 必须赢。
    s.finish_run(
        "c1-live_output_wins_over_the_persisted_output",
        rec(
            "live-run",
            "2026-10-13T04:00:00Z",
            Some("2026-10-13T04:00:30Z"),
            Some("ok"),
        ),
        out(Some("落盘的原文")),
    );

    let d = s
        .run_detail("c1-live_output_wins_over_the_persisted_output", "live-run")
        .unwrap();
    assert_eq!(
        d.lines
            .iter()
            .map(|l| (l.kind.as_str(), l.text.as_str()))
            .collect::<Vec<_>>(),
        [("text", "我先看看这条任务。"), ("tool", "get_task · A-1")],
        "逐字增量要合并成一段，且用内存那份而不是 stdout"
    );
    assert!(!d.lines_truncated);
}

/// （界面据此对账：收到的版本不连续 ⇒ 全量重拉，绝不「悄悄丢一段」）。
#[test]
fn live_events_carry_monotonic_versions_for_sse() {
    let s = status_with(&["c1-live_events_carry_monotonic_versions_for_sse"]);
    s.start_run(
        "c1-live_events_carry_monotonic_versions_for_sse",
        rec("a", "2026-10-13T04:00:00Z", None, Some("running")),
    );
    // 先订阅再推 —— 订阅之前推的事件不该收到（快照已经包含了）
    let mut rx = s.subscribe_live();
    s.push_live("a", crate::stream::Step::Append("你".to_owned()));
    s.push_live("a", crate::stream::Step::Append("好".to_owned()));
    // 另一次执行的增量也要发，但订阅者按 run_id 自己过滤（这里只验通道是全局的）
    s.push_live(
        "other",
        crate::stream::Step::Push(crate::stream::LiveLine::new("text", "别的")),
    );

    let e1 = rx.try_recv().expect("第一条增量");
    // buffer 为空时第一个 Append 会新生一行：帧里的 append 按 apply 之后的事实给 false，
    // 前端据此新建一行而不是往不存在的行上接。
    assert_eq!(
        (e1.run_id.as_str(), e1.append, e1.t.as_str(), e1.v),
        ("a", false, "你", 1)
    );
    let e2 = rx.try_recv().expect("第二条增量");
    assert_eq!(e2.v, 2, "版本号必须严格递增");
    assert!(e2.append, "接在上一行后面 ⇒ append=true");
    assert_eq!(e3_other(&mut rx), "other");

    let d = s
        .run_detail("c1-live_events_carry_monotonic_versions_for_sse", "a")
        .unwrap();
    assert_eq!(d.lines_version, 2, "详情里带的版本 = 推进行数");
    assert_eq!(d.lines[0].text, "你好");
    assert!(d.approvals.is_empty(), "没有待确认操作时是空列表");
}

/// 正文的每个 append 帧都要带**当前累计正文**的 markdown 渲染 —— 逐字打字机的前提。
///
/// 2026-11-21 用户报「最后正文一段一段蹦、思考才是逐字」：根因是 `html_now()` 有个
/// 120ms 防抖，窗口内的帧 `h=None`，前端只能渲染旧 html，逐字 text 被盖住。界面渲染
/// 优先用 `line.html`，所以 html 的刷新频率直接决定肉眼节奏 —— 每帧都得带。
#[test]
fn every_text_append_frame_carries_fresh_html() {
    let s = Status::new(&[]);
    let mut rx = s.subscribe_live();
    // 先起一行正文（Push），再连着推两个逐字增量（Append）。
    s.push_live("html-run", crate::stream::Step::Push(LiveLine::new("text", "你")));
    s.push_live("html-run", crate::stream::Step::Append("好".to_owned()));
    s.push_live("html-run", crate::stream::Step::Append("呀".to_owned()));

    let e1 = rx.try_recv().expect("第一行");
    let e2 = rx.try_recv().expect("第二个字");
    let e3 = rx.try_recv().expect("第三个字");
    // 每一帧（含两个 append）都必须带 html，且反映「到这一帧为止」的整行正文。
    for (ev, want) in [(&e1, "你"), (&e2, "你好"), (&e3, "你好呀")] {
        let h = ev.h.as_deref().unwrap_or_else(|| panic!("帧 v={} 没带 html", ev.v));
        assert!(
            h.contains(want),
            "帧 v={} 的 html 该含当前正文 {want:?}，实际 {h:?}",
            ev.v
        );
    }
    // html 必须逐帧变（否则就是又加了防抖，界面会停在旧内容上分段刷新）。
    assert_ne!(e2.h, e1.h, "第二个字到了，html 必须跟着变");
    assert_ne!(e3.h, e2.h, "第三个字到了，html 必须跟着变");
}

/// 压缩开始推一条**实时信号**：界面当场画带 loading 的阶段横栏。
/// 但它不是历史事实 —— 终帧、落盘那份只留压完带摘要的 `KIND_COMPACT`。
#[test]
fn compaction_start_is_a_live_signal_not_a_historical_line() {
    let s = Status::new(&[]);
    let mut rx = s.subscribe_live();
    s.begin_compaction("cmp-1");

    let ev = rx.try_recv().expect("压缩开始要立刻推一帧");
    assert_eq!(ev.k, crate::stream::KIND_COMPACTING);
    assert!(!ev.append, "这是独立一行，不是接到上一段正文后面");
    // 正在看这一拍时重拉详情，loading 条不能凭空消失。
    let live = s.lines_of("cmp-1").0;
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].kind, crate::stream::KIND_COMPACTING);

    s.push_live_line(
        "cmp-1",
        LiveLine::new(crate::stream::KIND_COMPACT, "阶段总结…"),
    );
    let (full, _) = s.rendered_lines("cmp-1").expect("有缓冲就有整份");
    assert_eq!(full.len(), 1, "「压缩中」不进终帧、也不落盘");
    assert_eq!(full[0].kind, crate::stream::KIND_COMPACT);
    assert_eq!(full[0].text, "阶段总结…");
}

/// 压缩失败 / 被停止 ⇒ 终态快照里连一条「压缩中」都不该留，否则回显是永远转圈的僵尸条。
#[test]
fn failed_compaction_leaves_no_loading_bar_in_the_final_snapshot() {
    let s = Status::new(&[]);
    s.begin_compaction("cmp-fail");
    assert_eq!(s.rendered_lines("cmp-fail").unwrap().0.len(), 0);
}

/// 「重试中」跟「压缩中」同为瞬时状态：正在看时能在详情里看到它，但终帧 / 落盘那份
/// 必须滤掉 —— 重试成功模型接着吐正文、或被停 / 跑完，回显不该挂着永远转圈的 loading。
#[test]
fn retrying_is_a_live_signal_not_a_historical_line() {
    let s = Status::new(&[]);
    let mut rx = s.subscribe_live();
    s.push_live_line(
        "rt-1",
        LiveLine::new(crate::stream::KIND_RETRYING, "等 2 秒自动重试（第 1/4 次）。"),
    );

    let ev = rx.try_recv().expect("重试开始要立刻推一帧");
    assert_eq!(ev.k, crate::stream::KIND_RETRYING);
    assert!(!ev.append, "这是独立一行，不是接到上一段正文后面");
    // 正在等的那几秒，详情里要看得见这条 loading。
    let live = s.lines_of("rt-1").0;
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].kind, crate::stream::KIND_RETRYING);

    // 终帧 / 落盘只留事实：这里没有任何事实行 ⇒ 那份是空的。
    assert_eq!(
        s.rendered_lines("rt-1").unwrap().0.len(),
        0,
        "「重试中」不进终帧、也不落盘"
    );
}

/// **终帧**：run 结束那一刻，把整份正文推给流。
///
/// 这是「回复说了一半就停」的正解 —— 客户端凭这一帧就知道正文定稿，整份覆盖完收流；
/// 不用再事后拉一次详情、比对字数去猜补没补全（见 `LiveEvent::end` 与
/// `ui.rs::run_stream`）。
#[test]
fn finish_run_publishes_the_end_frame_with_full_lines() {
    let name = "c1-finish_run_publishes_the_end_frame_with_full_lines";
    let s = status_with(&[name]);
    s.start_run(
        name,
        rec("a", "2026-10-13T04:00:00Z", None, Some("running")),
    );
    // 先订阅再推，才收得到增量（快照包含更早的内容，不重放）。
    let mut rx = s.subscribe_live();
    s.push_live("a", crate::stream::Step::Append("第一句。".to_owned()));
    s.push_live("a", crate::stream::Step::Append("第二句".to_owned()));
    // 普通增量帧不带 `end`，序列化里也不该多出这个键（老客户端不受影响）。
    for _ in 0..2 {
        let delta = rx.try_recv().expect("增量照常推");
        assert!(delta.end.is_none());
        assert!(
            !serde_json::to_string(&delta).unwrap().contains("\"end\""),
            "没有终帧时不能出现 end 键"
        );
    }

    s.finish_run(
        name,
        rec(
            "a",
            "2026-10-13T04:00:00Z",
            Some("2026-10-13T04:00:30Z"),
            Some("ok"),
        ),
        out(None),
    );

    let ev = rx.try_recv().expect("终态必须推一帧");
    assert_eq!(ev.k, "end");
    let end = ev.end.expect("终帧必须带整份正文");
    assert_eq!(end.lines.len(), 1, "两段增量拼在同一行");
    assert_eq!(end.lines[0].text, "第一句。第二句", "是整份快照，不是增量");
    // ⚠️ 终帧是**整份覆盖**，所以必须自带渲染结果：`full_lines()` 拼的是裸文本，
    //    不补 `md_to_html` 的话，界面会在这一轮说完的瞬间把格式化好的正文
    //    换回 `**` / 表格管道 / 代码围栏（2026-11-14 用户截图报的就是这个）。
    assert!(
        end.lines[0].html.as_deref().is_some_and(|h| h.contains("<p>")),
        "终帧正文行必须带 markdown 渲染结果"
    );
    assert!(!end.truncated);
}

/// 收「另一次执行」的那条（单独抽出来，免得上面那条断言太挤）。
fn e3_other(rx: &mut tokio::sync::broadcast::Receiver<crate::status::LiveEvent>) -> String {
    let e = rx.try_recv().expect("别的执行那条增量");
    e.run_id
}

/// 全局「等你答」队列：不限当前选中的那一轮，条目还要带上跳到那一轮所需的一切。
#[tokio::test]
async fn pending_asks_lists_every_run_that_is_waiting() {
    let s = status_with(&["c1-pending_asks_lists_every_run_that_is_waiting", "c2"]);
    s.start_run(
        "c1-pending_asks_lists_every_run_that_is_waiting",
        RunRecord {
            prompt: Some("把报告改成周报".to_owned()),
            thread_id: "t-1".to_owned(),
            ..rec("r-1", "2026-10-13T04:00:00Z", None, Some("running"))
        },
    );
    s.start_run(
        "c2",
        rec("r-2", "2026-10-13T04:00:00Z", None, Some("running")),
    );
    let (_id1, _rx1) = s.request_approval(
        std::path::Path::new("/tmp/ws"),
        "r-1",
        "edit_file",
        "a.txt",
        "改动文件 a.txt".into(),
    );
    let (_id2, _rx2) =
        s.request_question_doc("r-2", "周报按自然周还是滚动七天？", Vec::new(), None);

    let list = s.pending_asks();
    assert_eq!(list.len(), 2, "两条都在等，不分哪一条会话正被选中");
    assert_eq!(
        list[0].connection,
        "c1-pending_asks_lists_every_run_that_is_waiting"
    );
    assert_eq!(list[0].run_id, "r-1");
    assert_eq!(
        list[0].thread_id.as_deref(),
        Some("t-1"),
        "点过去要用会话 id"
    );
    assert_eq!(list[0].session, "把报告改成周报", "要看得出是哪件事在等");
    assert_eq!(list[1].run_id, "r-2", "按挂上的先后排（等最久的在最前）");

    let id = list[1].info.id.clone();
    assert!(
        s.resolve_question(&id, "自然周".to_owned()),
        "全局队列只认 id 就能答"
    );
    assert_eq!(s.pending_asks().len(), 1, "答完就该从队列里掉出去");
}

/// 轮次到头 ⇒ 挂在它上面的「等你答」全部收掉。
///
/// 2026-11-01 实测到的缺陷：点「停止」是把执行循环整个 future 丢弃，工具协程那句
/// 「没批就摘掉条目」的收尾永远跑不到 ⇒ 记录都 `stopped` 了，界面上还挂着一张
/// 还挂着、点了也没人接的确认框。
#[tokio::test]
async fn finishing_a_run_clears_what_it_was_waiting_on() {
    let s = status_with(&["c1-finishing_a_run_clears_what_it_was_waiting_on"]);
    s.start_run(
        "c1-finishing_a_run_clears_what_it_was_waiting_on",
        rec("a", "2026-10-13T04:00:00Z", None, Some("running")),
    );
    let (_id, _rx) = s.request_approval(
        std::path::Path::new("/tmp/ws"),
        "a",
        "edit_file",
        "b.txt",
        "改动文件 b.txt".into(),
    );
    let (_bid, _brx) = s.request_browser_cmd("a", "inspect", "#x", "", "");
    assert_eq!(s.approvals_for("a").len(), 1, "跑着的时候挂着一条确认");
    assert_eq!(s.pending_browser_cmds().len(), 1, "还挂着一条浏览器指令");

    end_run(
        &s,
        "c1-finishing_a_run_clears_what_it_was_waiting_on",
        rec(
            "a",
            "2026-10-13T04:00:00Z",
            Some("2026-10-13T04:00:30Z"),
            Some("stopped"),
        ),
    );
    assert!(
        s.approvals_for("a").is_empty(),
        "这一轮停了，确认框也该没了"
    );
    assert!(s.pending_browser_cmds().is_empty(), "页面指令同理");
    assert!(
        s.run_detail("c1-finishing_a_run_clears_what_it_was_waiting_on", "a")
            .unwrap()
            .approvals
            .is_empty(),
        "详情接口不该再给界面那张卡"
    );
}

/// 群机器人流式卡轮询的那一口：**只要正文**（`text` 行拼起来），工具行 / 思考
/// 过程都不该混进去 —— 卡片上是给群成员看的，不是给开发者看的执行日志。
#[test]
fn live_text_is_only_the_assistant_prose() {
    let s = status_with(&["c1-live_text_is_only_the_assistant_prose"]);
    s.start_run(
        "c1-live_text_is_only_the_assistant_prose",
        rec("a", "2026-10-13T04:00:00Z", None, Some("running")),
    );
    s.push_live(
        "a",
        crate::stream::Step::Push(crate::stream::LiveLine::new("text", "我先")),
    );
    s.push_live("a", crate::stream::Step::Append("看看。".to_owned()));
    s.push_live(
        "a",
        crate::stream::Step::Push(crate::stream::LiveLine::new("tool", "get_task · A-1")),
    );
    s.push_live(
        "a",
        crate::stream::Step::Push(crate::stream::LiveLine::new("think", "内部盘算")),
    );
    // 工具调用打断了正文 ⇒ 再开口是新的一段，行间补换行（卡片上就是分段）。
    s.push_live(
        "a",
        crate::stream::Step::Push(crate::stream::LiveLine::new("text", "结论：…")),
    );

    assert_eq!(s.live_text("a"), "我先看看。\n结论：…");
    assert_eq!(
        s.live_text_with_progress("a"),
        "我先看看。\n\nget_task · A-1 · 调用中\n\n结论：…"
    );
    assert!(!s.live_text_with_progress("a").contains("内部盘算"));
    let mut call = ToolCallRecord {
        id: "call_1".to_owned(),
        name: "get_task".to_owned(),
        hint: "A-1".to_owned(),
        args: None,
        result: None,
        full_result: None,
        kind: None,
        diff: None,
        is_error: None,
        error: None,
        at: "2026-10-13T04:00:01Z".to_owned(),
        finished_at: None,
        duration_ms: None,
        image: None,
    };
    s.push_tool_call("a", call.clone());
    assert!(s.live_text_with_progress("a").contains("· 调用中"));
    call.is_error = Some(false);
    call.result = Some("大段结果不能进群".to_owned());
    s.push_tool_call("a", call.clone());
    call.is_error = Some(false);
    call.result = Some("大段结果不能进群".to_owned());
    let mut calls = s.tool_calls.lock().unwrap();
    calls.get_mut("a").unwrap()[0] = call;
    drop(calls);
    let text = s.live_text_with_progress("a");
    assert!(text.contains("get_task · A-1 · 完成"), "{text}");
    assert!(!text.contains("大段结果不能进群"));
    assert_eq!(s.live_text("不存在的 run"), "", "查不到就是空串");
}

/// 没有内存缓冲（agentd 重启过 / 点开一条老记录）⇒ 拿这轮的**原始输出文件**现解析一遍。
/// 界面两条来源看到的形状必须一致，不能「跑着时好看、重启后变一坨」。
#[test]
fn finished_runs_without_a_buffer_fall_back_to_parsing_the_output_file() {
    let s = status_with(&[
        "c1-finished_runs_without_a_buffer_fall_back_to_parsing_the_output_file",
    ]);
    let ev = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"建好了"}]}}"#;
    s.finish_run(
        "c1-finished_runs_without_a_buffer_fall_back_to_parsing_the_output_file",
        rec(
            "old",
            "2026-10-13T04:00:00Z",
            Some("2026-10-13T04:00:09Z"),
            Some("ok"),
        ),
        out(Some(&format!("{ev}\n"))),
    );
    let d = s
        .run_detail(
            "c1-finished_runs_without_a_buffer_fall_back_to_parsing_the_output_file",
            "old",
        )
        .unwrap();
    assert_eq!(d.lines.len(), 1);
    assert_eq!(d.lines[0].kind, "text");
    assert_eq!(d.lines[0].text, "建好了");
}

/// 超过行数上限：**从最前面丢**（用户看的是最新那一头）并立旗子。
#[test]
fn live_output_drops_the_oldest_and_flags_it() {
    let s = status_with(&["c1-live_output_drops_the_oldest_and_flags_it"]);
    s.start_run(
        "c1-live_output_drops_the_oldest_and_flags_it",
        rec("a", "2026-10-13T04:00:00Z", None, Some("running")),
    );
    for i in 0..(LIVE_LINES_MAX + 10) {
        s.push_live_line("a", LiveLine::new("text", format!("第 {i} 行")));
    }
    let d = s
        .run_detail("c1-live_output_drops_the_oldest_and_flags_it", "a")
        .unwrap();
    assert_eq!(d.lines.len(), LIVE_LINES_MAX);
    assert!(d.lines_truncated, "截断了就必须立旗子");
    assert_eq!(
        d.lines.last().unwrap().text,
        format!("第 {} 行", LIVE_LINES_MAX + 9),
        "留的必须是最新那一段"
    );
    assert_eq!(d.lines[0].text, format!("第 {} 行", 10), "丢的是最前面那些");
}

/// ⚠️⚠️ 2026-11-05 实测：撞轮次上限那一次的收尾是三段话，界面上的回答却从半句开始
///     （「`npm test` 也会随…」开头，「① 已经做完的」整段没了）。根因不在收尾，在**落盘**：
///     `reply` 从裁过的原始输出里现解析（`truncate_output` 留头尾、砍中间），一轮几十次
///     调用之后结论正好落在被砍的那一段。现在正文在缓冲里单独攒一份不裁的，两份上限都管不着它。
#[test]
fn reply_keeps_every_prose_line_the_line_buffer_dropped() {
    let conn = "c1-reply_keeps_every_prose_line_the_line_buffer_dropped";
    let s = status_with(&[conn]);
    s.start_run(conn, rec("a", "2026-11-05T09:00:00Z", None, Some("running")));
    s.push_live_line("a", LiveLine::new(KIND_TEXT, "① 已经做完的：新增 guide.ts"));
    // 中间几十次工具调用把行数上限顶爆 —— 「过程」那一栏从最前面开始丢。
    for i in 0..(LIVE_LINES_MAX + 10) {
        s.push_live_line("a", LiveLine::new(crate::stream::KIND_TOOL, format!("edit_file · 第 {i} 个")));
    }
    s.push_live_line("a", LiveLine::new(KIND_TEXT, "③ 还剩什么：补那条单测"));
    assert!(s.run_detail(conn, "a").unwrap().lines_truncated, "前提：过程行确实被裁过");

    // 原始输出落盘前也裁过中间（这里给一份「正文一个字都没有」的，反向证明 reply 不来自它）。
    s.finish_run(
        conn,
        rec("a", "2026-11-05T09:00:00Z", Some("2026-11-05T09:01:00Z"), Some("ok")),
        out(Some("……（中间 604520 字节已省略，只留了头尾各 32768 字节）……")),
    );
    let snap = s.snapshot();
    let thin = snap
        .connections
        .iter()
        .find(|c| c.name == conn)
        .unwrap()
        .runs
        .iter()
        .find(|r| r.id == "a")
        .unwrap();
    assert_eq!(
        thin.reply.as_deref(),
        Some("① 已经做完的：新增 guide.ts\n③ 还剩什么：补那条单测"),
        "第一段正文被过程行挤出上限了，也还得在 reply 里"
    );
}

/// 状态轮询不碰正文：`run_detail_status` 不返回行，但版本号仍能对账。
#[test]
fn status_detail_skips_lines_but_keeps_version() {
    let s = status_with(&["c1-status_detail_skips_lines"]);
    s.start_run(
        "c1-status_detail_skips_lines",
        rec("r1", "2026-11-12T08:00:00Z", None, Some("running")),
    );
    s.push_live("r1", Step::Push(LiveLine::new(KIND_TEXT, "第一行")));
    s.push_live("r1", Step::Append("，第二段".to_owned()));
    s.push_tool_call(
        "r1",
        ToolCallRecord {
            id: "call_1".to_owned(),
            name: "web_fetch".to_owned(),
            hint: "https://example.com".to_owned(),
            args: None,
            result: None,
            full_result: None,
            kind: None,
            diff: None,
            is_error: None,
            error: None,
            at: "2026-11-12T08:00:00Z".to_owned(),
            finished_at: None,
            duration_ms: None,
            image: None,
        },
    );

    let status = s
        .run_detail_status("c1-status_detail_skips_lines", "r1")
        .expect("记录在");
    assert!(status.lines.is_empty(), "状态轮询不该带正文");
    assert_eq!(status.lines_version, 2, "版本号仍要给前端对账");
    assert_eq!(status.run.id, "r1");
    assert_eq!(status.tool_calls.len(), 1, "非瘦身状态仍带工具调用");

    let lean = s
        .run_detail_lean("c1-status_detail_skips_lines", "r1")
        .expect("记录在");
    assert!(lean.lines.is_empty(), "瘦身轮询不带正文");
    assert!(lean.tool_calls.is_empty(), "瘦身轮询不带工具调用");

    let full = s
        .run_detail("c1-status_detail_skips_lines", "r1")
        .expect("记录在");
    assert_eq!(full.lines.len(), 1, "要正文时照旧给");
    assert!(full.lines[0].text.contains("第一行，第二段"));
}

/// 被挤出「最近 20 次」的 run，它的输出缓冲也要跟着放掉 —— 否则跑一整晚会一直涨。
#[test]
fn live_buffers_of_evicted_runs_are_released() {
    let s = status_with(&["c1-live_buffers_of_evicted_runs_are_released"]);
    s.start_run(
        "c1-live_buffers_of_evicted_runs_are_released",
        rec("old", "2026-10-13T04:00:00Z", None, Some("running")),
    );
    s.push_live_line("old", LiveLine::new("text", "旧的一次"));
    for i in 0..RUNS_KEPT_MEM {
        s.start_run(
            "c1-live_buffers_of_evicted_runs_are_released",
            rec(
                &format!("n{i}"),
                "2026-10-13T05:00:00Z",
                None,
                Some("running"),
            ),
        );
    }
    assert!(
        s.live.lock().unwrap().get("old").is_none(),
        "被挤掉的 run 的 AI 输出缓冲也要跟着放掉"
    );
}

// ── 会话列表分页（工作台左栏「滚到底加载更多」）──

#[test]
fn cursor_round_trips_and_rejects_garbage() {
    let r = rec(
        "r1",
        "2026-10-14T10:00:00+08:00",
        Some("2026-10-14T10:00:05+08:00"),
        Some("ok"),
    );
    let c = cursor_of(&r);
    assert_eq!(parse_cursor(&c), Some((r.at.clone(), "r1".to_owned())));
    assert_eq!(parse_cursor(""), None);
    assert_eq!(parse_cursor("没有竖线"), None);
    assert_eq!(parse_cursor("|只有id"), None, "时间空的算坏游标");
    assert_eq!(parse_cursor("只有时间|"), None, "id 空的算坏游标");
}

/// **翻页不许漏、不许重**：一页 10 条把 26 条（25 条磁盘 + 1 条还在跑的）走完。
#[test]
fn page_walks_the_whole_list_without_gaps_or_repeats() {
    let disk: Vec<RunRecord> = (0..25)
        .map(|i| {
            rec(
                &format!("d{i:02}"),
                &format!("2026-10-14T10:{i:02}:00+08:00"),
                Some("2026-10-14T10:59:00+08:00"),
                Some("ok"),
            )
        })
        .collect();
    let live = vec![rec(
        "live",
        "2026-10-14T11:00:00+08:00",
        None,
        Some("running"),
    )];

    let mut seen: Vec<String> = Vec::new();
    let mut before = None;
    let mut pages = 0;
    loop {
        let p = page_records(disk.clone(), &live, None, before.clone(), 10);
        pages += 1;
        assert!(pages <= 10, "翻不完 ⇒ 游标判据不对");
        seen.extend(p.items.iter().map(|r| r.id.clone()));
        match p.next_before {
            Some(c) => before = parse_cursor(&c),
            None => break,
        }
    }
    assert_eq!(seen.len(), 26, "26 条必须一条不落：{seen:?}");
    let uniq: std::collections::HashSet<&String> = seen.iter().collect();
    assert_eq!(uniq.len(), 26, "一条都不许重复：{seen:?}");
    assert_eq!(seen[0], "live", "还在跑的排最前");
    assert_eq!(seen[1], "d24", "接着是最新落盘的");
    assert_eq!(seen.last().unwrap(), "d00", "最旧的在最后");
}

/// 刚好取完（或最后不足一页）⇒ **不给游标**，界面不用白拉一次空页。
#[test]
fn page_ends_cleanly_on_the_last_partial_page() {
    let disk = vec![
        rec("a", "2026-10-14T10:00:00+08:00", None, Some("ok")),
        rec("b", "2026-10-14T10:01:00+08:00", None, Some("ok")),
    ];
    let p = page_records(disk.clone(), &[], None, None, 10);
    assert_eq!(p.items.len(), 2);
    assert_eq!(p.next_before, None, "一次就取完 ⇒ 不该再给游标");

    let p = page_records(disk, &[], None, None, 2);
    assert_eq!(p.items.len(), 2);
    assert_eq!(p.next_before, None, "刚好取完也不能给游标");
}

/// 同 id 在磁盘和内存里都有（跑完了）⇒ 只能出一条，且以**磁盘那份**为准。
#[test]
fn page_prefers_the_disk_copy_of_a_finished_run() {
    let disk = vec![rec(
        "r1",
        "2026-10-14T10:00:00+08:00",
        Some("2026-10-14T10:00:09+08:00"),
        Some("ok"),
    )];
    let live = vec![rec(
        "r1",
        "2026-10-14T10:00:00+08:00",
        None,
        Some("running"),
    )];
    let p = page_records(disk, &live, None, None, 10);
    assert_eq!(p.items.len(), 1, "同 id 只能出一条");
    assert_eq!(p.items[0].state(), "ok", "以磁盘那份为准");
}

/// PTY 落盘链在磁盘上留**同 id 多行**（起跑 → 认领 → 终态，append-only）：
/// 读出来必须收拢成一条、且最后那行赢 —— 漏了这步，同一个 run 重复进列表/线程，
/// 前端 keyed each 直接 `each_key_duplicate` 崩整页（2026-10-22 真机：
/// 打开 CLI 会话历史就炸，resume 的新轮也走这条链）。
#[test]
fn page_collapses_duplicate_disk_lines_of_the_same_run() {
    let disk = vec![
        rec("r1", "2026-10-14T10:00:00+08:00", None, Some("running")), // 起跑落
        rec("r1", "2026-10-14T10:00:00+08:00", None, Some("running")), // 认领补
        rec(
            "r1",
            "2026-10-14T10:00:00+08:00",
            Some("2026-10-14T10:00:09+08:00"),
            Some("ok"),
        ), // 终态落
    ];
    let p = page_records(disk, &[], None, None, 10);
    assert_eq!(p.items.len(), 1, "同 id 多行必须收拢成一条");
    assert_eq!(p.items[0].state(), "ok", "最后那行（终态）赢");
}

/// `run_page` 走的是**真磁盘**：内存里的活记录并进磁盘历史里一起翻，且必须瘦身。
#[test]
fn run_page_merges_the_live_run_with_disk_history() {
    let s = status_with(&["分页接口测试"]);
    for i in 0..3 {
        end_run(
            &s,
            "分页接口测试",
            rec(
                &format!("h{i}"),
                &format!("2026-10-14T09:0{i}:00+08:00"),
                Some("2026-10-14T09:59:00+08:00"),
                Some("ok"),
            ),
        );
    }
    s.start_run(
        "分页接口测试",
        rec("live", "2026-10-14T10:00:00+08:00", None, Some("running")),
    );

    let p = s.run_page("分页接口测试", None, None, 10);
    let ids: Vec<&str> = p.items.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["live", "h2", "h1", "h0"],
        "活记录排最前，其余按时间倒序"
    );
    assert!(p.next_before.is_none(), "一共就 4 条，一次取完");
}

/// `records_of_thread_with_lines` 是群会话时间线的**唯一出口**：盘上跑完的 + 内存里
/// **还在跑**的那一轮，按时间正序（旧 → 新），且只含这一条会话。
///
/// ⚠️ 2026-10-26 收口前 `ui.rs::im_timeline` 自己读 `history::records_of_thread`（只有磁盘），
///    `RunRecord` 又是跑完才落盘 ⇒ 正在跑的那一轮在群会话里凭空消失。
#[test]
fn records_of_thread_merges_the_live_run_in_chronological_order() {
    let s = status_with(&["时间线收口测试"]);
    for (i, t) in ["09:01", "09:02"].iter().enumerate() {
        let mut r = rec(
            &format!("h{i}"),
            &format!("2026-10-14T{t}:00+08:00"),
            Some(&format!("2026-10-14T{t}:59+08:00")),
            Some("ok"),
        );
        r.thread_id = "im-abc".to_owned();
        end_run(&s, "时间线收口测试", r);
    }
    // 别的会话的轮次不许混进来（同一个连接下可能有好几个群）。
    let mut other = rec(
        "other",
        "2026-10-14T09:03:00+08:00",
        Some("2026-10-14T09:04:00+08:00"),
        Some("ok"),
    );
    other.thread_id = "im-other".to_owned();
    end_run(&s, "时间线收口测试", other);
    // 正在跑的这一轮**只在内存里**（跑完才落盘）。
    let mut live = rec("live", "2026-10-14T09:05:00+08:00", None, Some("running"));
    live.thread_id = "im-abc".to_owned();
    s.start_run("时间线收口测试", live);

    let got = s.records_of_thread_with_lines("时间线收口测试", "im-abc");
    let ids: Vec<String> = got.iter().map(|(r, _)| r.id.clone()).collect();
    assert_eq!(
        ids,
        vec!["h0", "h1", "live"],
        "旧 → 新，进行中的那一轮必须在里面，别的会话不能混进来"
    );
    // 每一轮都带上了 `lines` 字段（3 轮 < LINES_TAIL 20，全在尾部 ⇒ 都有正文位，
    // 哪怕正文本为空也是一个 Vec，不是「没拉」）。
    assert_eq!(got.len(), 3);
    for (_, lines) in &got {
        let _ = lines; // 是 Vec<LiveLine>（可空），类型对了就行
    }
}

/// ⚠️ 内存里没有的记录（被挤出「最近 20 条」的老会话）必须**回磁盘**找得到 ——
///    否则会话列表翻页翻出来一条、点开却是 404。
#[test]
fn run_detail_falls_back_to_disk_for_evicted_runs() {
    let s = status_with(&["回磁盘找测试"]);
    let r = rec(
        "old-run",
        "2026-10-14T08:00:00+08:00",
        Some("2026-10-14T08:00:09+08:00"),
        Some("ok"),
    );
    s.finish_run("回磁盘找测试", r, out(Some("落盘里的原文"))); // 落盘
    // 再塞满 RUNS_KEPT_MEM 条新的，把它挤出内存
    for i in 0..RUNS_KEPT_MEM {
        s.start_run(
            "回磁盘找测试",
            rec(
                &format!("n{i}"),
                "2026-10-14T09:00:00+08:00",
                None,
                Some("running"),
            ),
        );
    }
    let d = s
        .run_detail("回磁盘找测试", "old-run")
        .expect("回磁盘也得找得到");
    assert_eq!(d.run.state(), "ok");
    assert!(d.artifacts.is_empty(), "产物只在内存 ⇒ 老记录当然没有");
}

/// ⚠️ 启动/扫配置时**不能把磁盘上的全量历史灌进内存**：内存里的 `runs` 只服务
///    `/api/status` 与「执行记录」弹窗，那两处本来就只显示最近 20 条。
///    磁盘上每连接最多 2000 条 × 128KB ⇒ 全量灌最坏 256MB，每次扫配置一遍。
#[test]
fn load_history_from_disk_keeps_only_the_memory_window() {
    let s = status_with(&["截断测试"]);
    // 落 30 条（磁盘上就是 30 条）
    for i in 0..30 {
        let r = rec(
            &format!("thin{i:02}"),
            &format!("2026-10-14T08:{i:02}:00+08:00"),
            Some("2026-10-14T08:59:00+08:00"),
            Some("ok"),
        );
        let big = "x".repeat(2048);
        s.finish_run("截断测试", r, out(Some(&big)));
    }
    // 新开一个 Status（模拟进程重启）再灌 —— 这时内存是空的，看它灌多少进来
    let s2 = status_with(&["截断测试"]);
    s2.load_history_from_disk();
    let runs = &s2.snapshot().connections[0].runs;
    assert_eq!(
        runs.len(),
        RUNS_KEPT_MEM,
        "内存里只该留最近 {RUNS_KEPT_MEM} 条"
    );
    assert_eq!(runs[0].id, "thin29", "最新的在最前");
    assert_eq!(
        runs[RUNS_KEPT_MEM - 1].id,
        "thin10",
        "留下的应当就是最近那 20 条"
    );
    // ⚠️ 盘上的轮次行本来就没有原文：2KB 那段只在 `logs/<执行 id>.json` 里，
    //    点开那一轮才读它 —— 灌内存（和翻列表）永远只搬瘦瘦的轮次行。
    let raw = crate::history::read_output("thin29")
        .unwrap()
        .expect("输出文件在")
        .stdout
        .expect("原文写进去了");
    assert_eq!(raw.len(), 2048, "原文落在输出文件里，不在轮次行里");
}

/// ⚠️ 上面那个截断**不能**让老会话点不开：`run_detail` 有回磁盘兜底
///    （`history::find`）—— 这条把它钉住（截断 + 兜底是**成对**的）。
#[test]
fn evicted_runs_are_still_readable_after_a_disk_load() {
    let s = status_with(&["截断可读"]);
    let old = rec(
        "very-old",
        "2026-10-14T01:00:00+08:00",
        Some("2026-10-14T01:00:09+08:00"),
        Some("ok"),
    );
    s.finish_run("截断可读", old, out(Some("很老那条的输出")));
    for i in 0..30 {
        end_run(
            &s,
            "截断可读",
            rec(
                &format!("ro{i:02}"),
                &format!("2026-10-14T08:{i:02}:00+08:00"),
                Some("x"),
                Some("ok"),
            ),
        );
    }
    // 重启 + 灌盘（very-old 被挤出内存窗口）
    let s2 = status_with(&["截断可读"]);
    s2.load_history_from_disk();
    assert!(
        !s2.snapshot().connections[0]
            .runs
            .iter()
            .any(|r| r.id == "very-old"),
        "前提：它确实被挤出内存了"
    );
    let d = s2
        .run_detail("截断可读", "very-old")
        .expect("被截掉的也要回磁盘找得到");
    assert_eq!(d.run.id, "very-old", "记录本身回磁盘找得到");
    assert_eq!(
        crate::history::read_output("very-old")
            .unwrap()
            .expect("输出文件在")
            .stdout
            .as_deref(),
        Some("很老那条的输出"),
        "磁盘上原文还在"
    );
}

/// ⚠️⚠️ 2026-10-16 用户报「点历史会话，之前的对话记录没有回显」的根因：
///     重启后灌进内存的是盘上的**瘦轮次行**（只有正文），而 `run_detail` 以前
///     「内存找到就返回」⇒ 永远走不到磁盘回退 ⇒ `lines` 恒为空。
///     现在盘上的轮次行本来就瘦（原文另在 `logs/<执行 id>.json`）—— 点开的那一轮必须去那儿取。
#[test]
fn run_detail_prefers_the_disk_record_when_the_memory_copy_is_thin() {
    let s = status_with(&["瘦身回退"]);
    let mut old = rec(
        "重启前那条",
        "2026-10-16T09:00:00+08:00",
        Some("2026-10-16T09:00:30+08:00"),
        Some("ok"),
    );
    old.builtin = true;
    old.workdir = Some("/tmp/wb-demo".to_owned());
    old.prompt = Some("帮我看下这个目录".to_owned());
    let raw = [
        r#"{"type":"message","role":"assistant","content":"第一句回答","delta":true}"#,
        r#"{"type":"message","role":"assistant","content":"，第二句","delta":true}"#,
    ]
    .join("\n");
    // 正文是在**跑的过程中**进缓冲的（这里就是那两段 delta），收尾从那儿定 `reply`。
    s.start_run("瘦身回退", old.clone());
    s.push_live("重启前那条", Step::Push(LiveLine::new(KIND_TEXT, "第一句回答")));
    s.push_live("重启前那条", Step::Append("，第二句".to_owned()));
    s.finish_run("瘦身回退", old, out(Some(&raw)));
    // 重启 + 灌盘：内存里只有瘦瘦的轮次行（正文），原文在那条输出文件里
    let s2 = status_with(&["瘦身回退"]);
    s2.load_history_from_disk();
    let thin = &s2.snapshot().connections[0].runs[0];
    assert_eq!(
        thin.reply.as_deref(),
        Some("第一句回答，第二句"),
        "前提：内存里只有正文"
    );

    // 点开它必须有回显，而且 prompt（用户原话）也得在
    let d = s2
        .run_detail("瘦身回退", "重启前那条")
        .expect("瘦身记录也得点得开");
    assert_eq!(d.run.prompt.as_deref(), Some("帮我看下这个目录"));
    assert_eq!(d.lines.len(), 1, "两段 delta 该接成一行");
    assert!(
        d.lines[0].text.contains("第一句回答") && d.lines[0].text.contains("第二句"),
        "AI 说过的话要回显：{:?}",
        d.lines[0].text
    );
}

/// 回显不再反解析被裁过的 stdout：`finish_run` 另落一份**完整渲染行**，
/// 重启后 `lines_of` 读它 —— 中间几万行过程不丢，也不冒出「…已省略…」那一行。
#[test]
fn replay_uses_rendered_lines_instead_of_truncated_stdout() {
    let conn = "回显落盘";
    let s = status_with(&[conn]);
    let r = rec(
        "r-lines",
        "2026-11-09T07:00:00+08:00",
        Some("2026-11-09T07:00:09+08:00"),
        Some("ok"),
    );
    s.start_run(conn, r.clone());
    s.push_live_line("r-lines", LiveLine::new(KIND_TEXT, "开头"));
    s.push_live_line("r-lines", LiveLine::new(crate::stream::KIND_TOOL, "get_task · PJ-41"));
    s.push_live_line("r-lines", LiveLine::new(KIND_TEXT, "结尾结论"));
    let raw = "……（中间 289911 字节已省略，只留了头尾各 32768 字节）……";
    s.finish_run(conn, r, out(Some(raw)));

    // 模拟重启：内存里没有 live buffer，只有盘上两份文件。
    let s2 = status_with(&[conn]);
    s2.load_history_from_disk();
    let d = s2.run_detail(conn, "r-lines").expect("点得开");
    assert_eq!(d.lines.len(), 3, "三条渲染行都还在：{:?}", d.lines);
    assert_eq!(d.lines[0].text, "开头");
    assert_eq!(d.lines[2].text, "结尾结论");
    assert!(
        !d.lines.iter().any(|l| l.text.contains("已省略")),
        "省略标记是原文里的事，不该出现在回显里"
    );
}

/// 线程：同连接的**内置**会话按 `(at, id)` 排成一条线（③ 起不按工作目录筛），
/// 选中那条之前的每一轮都要在；外部 CLI 的不算；
/// 最后一轮**就是选中的那条自己**；超过上限留最新的几轮。
#[test]
fn thread_collects_earlier_turns_of_the_same_workdir() {
    let s = status_with(&["线程测试"]);
    let mk = |id: &str, at: &str, wd: Option<&str>, said: &str, reply: &str, builtin: bool| {
        let mut r = rec(id, at, Some("2026-10-16T10:00:09+08:00"), Some("ok"));
        r.builtin = builtin;
        r.workdir = wd.map(str::to_owned);
        r.prompt = Some(said.to_owned());
        r.reply = Some(reply.to_owned());
        r
    };
    end_run(
        &s,
        "线程测试",
        mk(
            "t1",
            "2026-10-16T09:00:00+08:00",
            Some("/tmp/wb-demo"),
            "第一句",
            "答一",
            true,
        ),
    );
    end_run(
        &s,
        "线程测试",
        mk(
            "t2",
            "2026-10-16T09:05:00+08:00",
            Some("/tmp/wb-demo"),
            "第二句",
            "答二",
            true,
        ),
    );
    end_run(
        &s,
        "线程测试",
        mk(
            "cli",
            "2026-10-16T09:06:00+08:00",
            Some("/tmp/wb-demo"),
            "外部",
            "",
            false,
        ),
    );
    end_run(
        &s,
        "线程测试",
        mk(
            "other",
            "2026-10-16T09:07:00+08:00",
            Some("/tmp/other"),
            "别处",
            "别答",
            true,
        ),
    );
    end_run(
        &s,
        "线程测试",
        mk(
            "t3",
            "2026-10-16T09:10:00+08:00",
            Some("/tmp/wb-demo"),
            "第三句",
            "答三",
            true,
        ),
    );

    let th = s.thread("线程测试", "t3", 8);
    let ids: Vec<&str> = th.iter().map(|t| t.run.id.as_str()).collect();
    assert_eq!(
        ids,
        ["t1", "t2", "other", "t3"],
        "同连接的内置轮次全在、升序；外部 CLI 的不算；别处目录的也算（③）"
    );
    assert_eq!(th.last().unwrap().run.id, "t3", "最后一轮就是选中的自己");
    assert!(
        th[0].lines.iter().any(|l| l.text.contains("答一")),
        "每一轮都要带它的 AI 输出"
    );
    assert_eq!(
        th[0].run.prompt.as_deref(),
        Some("第一句"),
        "我那句原话也要在"
    );

    // 轮数上限：只要 2 轮 ⇒ 留最新的两轮（other、t3）
    let capped = s.thread("线程测试", "t3", 2);
    assert_eq!(
        capped.iter().map(|t| t.run.id.as_str()).collect::<Vec<_>>(),
        ["other", "t3"]
    );
}

/// ACP 轮跟内置助手一样要**多轮回显**（2026-11-20 用户：发一次消息上一轮就没了）。
/// 根因是 thread 组装按 `builtin` 挡掉了 ACP 轮（`builtin=false`）—— 但 ACP 是结构化流，
/// prompt / reply / lines 都落盘，不挡它。这里钉住：`acp=true` 的轮能组成线程，
/// 且 PTY / 管道 CLI 轮（`builtin=false, acp=false`）仍被排除，不会串进别的内置会话。
#[test]
fn thread_includes_acp_turns_but_still_excludes_pty_cli_turns() {
    let conn = "acp线程";
    let s = status_with(&[conn]);
    let tid = "acp-thread-1";
    let mk = |id: &str, at: &str, said: &str, reply: &str, acp: bool| {
        let mut r = rec(id, at, Some("2026-11-20T21:00:00+08:00"), Some("ok"));
        r.thread_id = tid.to_owned();
        r.workdir = Some("/tmp/acp-demo".to_owned());
        r.builtin = false; // ACP 和 PTY 轮都不是内置
        r.acp = acp;
        r.prompt = Some(said.to_owned());
        r.reply = Some(reply.to_owned());
        r
    };
    end_run(&s, conn, mk("acp-t1-20261120", "2026-11-20T20:28:00+08:00", "你好", "你好！有什么可以帮你的吗？", true));
    end_run(&s, conn, mk("acp-t2-20261120", "2026-11-20T20:29:00+08:00", "看一下我有哪些任务", "你有 4 个任务未完成", true));
    // 同一条会话里混一条 PTY CLI 轮 ⇒ 不该串进来（外部 CLI 无连续性）
    end_run(&s, conn, mk("acp-pty-20261120", "2026-11-20T20:29:30+08:00", "pty 的一句", "pty 的答", false));

    let th = s.thread(conn, "acp-t2-20261120", 10);
    let ids: Vec<&str> = th.iter().map(|t| t.run.id.as_str()).collect();
    assert_eq!(ids, ["acp-t1-20261120", "acp-t2-20261120"], "两条 ACP 轮在、PTY 轮被排除");
    assert_eq!(th[0].run.prompt.as_deref(), Some("你好"));
    assert!(
        th[0].lines.iter().any(|l| l.text.contains("你好！有什么")),
        "上一轮的回复也要回显出来（不能只剩气泡）"
    );

    // 界面实际走的是这一条（线程 + 占用一把出）
    let settings = crate::config::AssistantSettings::default();
    let (win, _) = s.thread_window_and_usage(conn, "acp-t2-20261120", Some(tid), 10, &settings);
    assert_eq!(
        win.iter().map(|t| t.run.id.as_str()).collect::<Vec<_>>(),
        ["acp-t1-20261120", "acp-t2-20261120"],
        "thread_window_and_usage 也要放开 ACP 轮"
    );
}

/// **线程之间不能串**（2026-10-20 用户报「新开的会话却接着之前的对话聊」）：
/// 同一条连接下建了两条会话，打开其中一条只能看到它自己那几轮 ——
/// 另一条会话聊过的内容既不能进界面，也不能被当成模型上文。
#[test]
fn thread_never_mixes_two_threads_of_one_connection() {
    let s = status_with(&["串会话测试"]);
    // 每轮「模型报回来的单次请求用量」：A 的最新一轮故意比 B 的更新、也更大
    // ⇒ 一旦占用数错了会话，数字立刻对不上（下面用对照组钉这条）。
    let peak = |id: &str| match id {
        "a1" => Some(20_000),
        "a2" => Some(150_000),
        "b1" => Some(30_000),
        "b2" => Some(48_000),
        _ => None,
    };
    let mk = |id: &str, at: &str, tid: &str, said: &str, reply: &str| {
        let mut r = rec(id, at, Some("2026-10-20T10:00:09+08:00"), Some("ok"));
        r.builtin = true;
        r.peak_input_tokens = peak(id);
        r.workdir = Some("/tmp/wb-demo".to_owned());
        r.thread_id = tid.to_owned();
        r.prompt = Some(said.to_owned());
        r.reply = Some(reply.to_owned());
        r
    };
    // 会话 A 两轮，会话 B 两轮，中途还夹一条外部 CLI 的执行
    end_run(
        &s,
        "串会话测试",
        mk(
            "a1",
            "2026-10-20T09:00:00+08:00",
            "A",
            "A 的第一句",
            "答 A1",
        ),
    );
    end_run(
        &s,
        "串会话测试",
        mk(
            "b1",
            "2026-10-20T09:01:00+08:00",
            "B",
            "B 的第一句",
            "答 B1",
        ),
    );
    end_run(
        &s,
        "串会话测试",
        mk(
            "a2",
            "2026-10-20T09:05:00+08:00",
            "A",
            "A 的第二句",
            "答 A2",
        ),
    );
    let mut cli = mk("cli", "2026-10-20T09:03:00+08:00", "A", "外部", "");
    cli.builtin = false;
    end_run(&s, "串会话测试", cli);
    end_run(
        &s,
        "串会话测试",
        mk(
            "b2",
            "2026-10-20T09:04:00+08:00",
            "B",
            "B 的第二句",
            "答 B2",
        ),
    );

    let th = s.thread("串会话测试", "b2", 8);
    let ids: Vec<&str> = th.iter().map(|t| t.run.id.as_str()).collect();
    assert_eq!(
        ids,
        ["b1", "b2"],
        "打开 B 只能看到 B 的轮次：A 的、外部 CLI 的都不算"
    );
    assert_eq!(th.last().unwrap().run.id, "b2", "最后一轮就是选中的自己");
    assert!(
        th[0].lines.iter().any(|l| l.text.contains("答 B1")),
        "B 自己的上文要回显"
    );

    // 占用的口径也必须只数这条会话（界面那条进度跟实际发给模型的对不上就是它）。
    // 判据用「对照」而不是魔数：另一条连接里只放 B 的两轮（历史文件不同，互不干扰），
    // 占用必须**一模一样** —— 混进 A 的轮次就会变大。
    let settings = crate::assistant::test_settings(200_000);
    let (_, usage) = s.thread_window_and_usage("串会话测试", "b2", None, 8, &settings);
    let usage = usage.expect("内置会话有占用");
    assert_eq!(
        usage.used,
        Some(48_000),
        "B 的最新一次请求说了算：{usage:?}"
    );
    let s_ctl = status_with(&["串会话测试-对照"]);
    end_run(
        &s_ctl,
        "串会话测试-对照",
        mk(
            "b1",
            "2026-10-20T09:01:00+08:00",
            "B",
            "B 的第一句",
            "答 B1",
        ),
    );
    end_run(
        &s_ctl,
        "串会话测试-对照",
        mk(
            "b2",
            "2026-10-20T09:04:00+08:00",
            "B",
            "B 的第二句",
            "答 B2",
        ),
    );
    let (_, ctl) = s_ctl.thread_window_and_usage("串会话测试-对照", "b2", None, 8, &settings);
    assert_eq!(
        usage.used,
        ctl.expect("对照组也有占用").used,
        "占用只数 B 的轮次 —— 混进 A 的那轮（更新、更大）就会变成 150K"
    );

    // 会话 A 这边同样干净
    let th_a = s.thread("串会话测试", "a2", 8);
    assert_eq!(
        th_a.iter().map(|t| t.run.id.as_str()).collect::<Vec<_>>(),
        ["a1", "a2"],
        "A 侧也不能混进 B 的轮次"
    );
}

/// 并发闸：**每个连接一个**，而且同名连接拿到的必须是**同一个对象** ——
/// 自动执行（`run_connection`）与工作台会话（`run_manual`）就靠这个共份额度。
/// 各建一个的话两边各有「max_concurrent 份」，闸等于没装。
#[test]
fn semaphore_is_one_per_connection_and_replaced_on_reset() {
    let s = status_with(&[
        "c1-semaphore_is_one_per_connection_and_replaced_on_reset",
        "c2",
    ]);
    let a1 = s.semaphore_for(
        "c1-semaphore_is_one_per_connection_and_replaced_on_reset",
        2,
    );
    let a2 = s.semaphore_for(
        "c1-semaphore_is_one_per_connection_and_replaced_on_reset",
        2,
    );
    assert!(Arc::ptr_eq(&a1, &a2), "同名连接必须拿到同一个信号量");
    let b = s.semaphore_for("c2", 2);
    assert!(!Arc::ptr_eq(&a1, &b), "不同连接必须各有一个");

    // 额度真的生效：拿满 2 个之后第三个进不来
    let p1 = Arc::clone(&a1).try_acquire_owned().expect("第 1 个许可");
    let _p2 = Arc::clone(&a1).try_acquire_owned().expect("第 2 个许可");
    assert!(
        Arc::clone(&a1).try_acquire_owned().is_err(),
        "满了必须被挡住"
    );
    drop(p1);
    assert!(
        Arc::clone(&a1).try_acquire_owned().is_ok(),
        "放掉一个就该能再拿"
    );

    // 配置重载 ⇒ 必须换一个新的闸（max_concurrent 可能刚被改过）
    s.reset(&[
        "c1-semaphore_is_one_per_connection_and_replaced_on_reset".to_owned(),
        "c2".to_owned(),
    ]);
    let a3 = s.semaphore_for(
        "c1-semaphore_is_one_per_connection_and_replaced_on_reset",
        2,
    );
    assert!(
        !Arc::ptr_eq(&a2, &a3),
        "reset 之后必须是新的信号量，不能留着旧额度"
    );
}

#[test]
fn try_run_slot_global_gate_blocks_across_connections() {
    let s = Status::new(&["a".to_owned(), "b".to_owned()]);
    s.set_global_limit(1);
    // 连接 a 占掉唯一的全局额度 —— 哪怕它自己的连接闸（5）远没满
    let slot = s.try_run_slot("a", 5).expect("第一张票必须拿得到");
    // 连接 b 的连接闸也空着，但全局层必须把它挡下
    match s.try_run_slot("b", 5) {
        Err(SlotFull::Global(1)) => {}
        other => panic!("全局满了必须报 Global(1)，实际 {other:?}"),
    }
    drop(slot);
    assert!(
        s.try_run_slot("b", 5).is_ok(),
        "票 drop 后全局额度要原样还回来"
    );
}

#[test]
fn try_run_slot_connection_gate_still_applies() {
    let s = Status::new(&["a".to_owned(), "b".to_owned()]);
    s.set_global_limit(2);
    let _slot = s.try_run_slot("a", 1).expect("第一张票必须拿得到");
    // 全局没满（2），是 a 自己的连接闸（1）满了
    match s.try_run_slot("a", 1) {
        Err(SlotFull::Connection(name, 1)) => assert_eq!(name, "a"),
        other => panic!("连接满了必须报 Connection，实际 {other:?}"),
    }
    // 上一次的失败不能把全局票漏掉：全局额度只剩 a 占的那 1 张，b 还能拿
    assert!(s.try_run_slot("b", 1).is_ok(), "连接闸的失败不能脏全局额度");
}

#[test]
fn set_global_limit_swaps_to_fresh_gate() {
    let s = Status::new(&["a".to_owned()]);
    s.set_global_limit(1);
    let slot = s.try_run_slot("a", 5).expect("第一张票必须拿得到");
    // 重载成 3：换**新**闸 —— 旧票还攥着，但新票按新额度发，不等旧票还
    s.set_global_limit(3);
    assert!(s.try_run_slot("a", 5).is_ok(), "换新额度后必须立刻能拿");
    drop(slot);
}

#[tokio::test]
async fn run_slot_waits_for_capacity() {
    let s = Status::new(&["a".to_owned()]);
    s.set_global_limit(1);
    let slot = s.run_slot("a", 5).await;
    // 满了：等待版必须**等**，200ms 内拿不到
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(200), s.run_slot("a", 5))
            .await
            .is_err(),
        "满了必须等，不能空手放过去"
    );
    drop(slot);
    // 额度还回来就拿得到
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(200), s.run_slot("a", 5))
            .await
            .is_ok(),
        "票 drop 后等待中的必须能拿到"
    );
}

/// 排队数：说清楚「几个在等」，而且**进出都准**（拿不到假的 0，也不漏账）。
#[tokio::test]
async fn waiting_count_follows_the_queue() {
    let s = Status::new(&["a".to_owned()]);
    let cfg: crate::config::Config = toml::from_str(
        "global_max_concurrent = 1\n[[connection]]\nname = \"a\"\napi_key = \"k\"\nmax_concurrent = 5",
    )
    .unwrap();
    // 闸要按配置装 —— `Status::new` 里那只是 MAX_PERMITS（测试默认不设闸）。
    s.set_global_limit(cfg.effective_global_limit());

    let held = s.run_slot("a", 5).await;
    assert_eq!(s.slot_usage(&cfg).global_waiting, 0, "拿到票的不算排队");

    // 第二条：pin 住手动 poll 一次，让它走到「等」那一步
    let waiter = s.run_slot("a", 5);
    tokio::pin!(waiter);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(150), &mut waiter)
            .await
            .is_err(),
        "满了就该等"
    );
    assert_eq!(
        s.slot_usage(&cfg).global_waiting,
        1,
        "排在全局闸前的必须数得出来"
    );

    // 票一还，排队的立刻能进，账跟着清
    drop(held);
    let got = waiter.await;
    assert_eq!(s.slot_usage(&cfg).global_waiting, 0, "拿到票后必须销账");
    drop(got);

    // ⚠️ 连接闸前排队要能在**这条连接**上看到（全局那层此时是空的）。
    // 换一个干净的 Status：连接闸的额度是**首次建闸时定的**，
    // 同一个名字后面再传小额度不会生效（见 `semaphore_for`）。
    let s2 = Status::new(&["b".to_owned()]);
    let cfg2: crate::config::Config = toml::from_str(
        "global_max_concurrent = 5\n[[connection]]\nname = \"b\"\napi_key = \"k\"\nmax_concurrent = 1",
    )
    .unwrap();
    s2.set_global_limit(cfg2.effective_global_limit());
    let first = s2.run_slot("b", 1).await;
    let waiter2 = s2.run_slot("b", 1);
    tokio::pin!(waiter2);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(150), &mut waiter2)
            .await
            .is_err(),
        "连接闸满了就该等"
    );
    let u = s2.slot_usage(&cfg2);
    assert_eq!(u.global_waiting, 0, "它没排在全局那一层");
    assert_eq!(
        u.connections
            .iter()
            .find(|c| c.name == "b")
            .map(|c| c.waiting)
            .unwrap_or(0),
        1,
        "连接闸前的排队数要挂在连接上"
    );
    drop(first);
}

/// 等票的 future 被 `timeout` 丢掉（`schedules` 那条路）⇒ 排队数必须回落。
/// 手工在末尾减一的话，这里每次超时都会漏一个，面板上的数只涨不落。
#[tokio::test]
async fn cancelled_waiter_does_not_leak() {
    let s = Status::new(&["a".to_owned()]);
    let cfg: crate::config::Config = toml::from_str(
        "global_max_concurrent = 1\n[[connection]]\nname = \"a\"\napi_key = \"k\"",
    )
    .unwrap();
    s.set_global_limit(cfg.effective_global_limit());
    let held = s.run_slot("a", 5).await;

    for _ in 0..3 {
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(80), s.run_slot("a", 5))
                .await
                .is_err()
        );
        assert_eq!(
            s.slot_usage(&cfg).global_waiting,
            0,
            "被丢掉的等待必须销账"
        );
    }
    drop(held);
    assert!(s.try_run_slot("a", 5).is_ok(), "额度必须完好地还回来");
}

/// 建任务计数按会话分键、只增不清；不同 run 各算各的。
///
/// 这条计数只服务一件事：连着建第二张时在工具结果里点模型去走整体计划。
/// 键搞错了（比如不分 run）会让新会话第一张就背上「已建 2 张」的提示。
#[test]
fn task_creates_are_counted_per_session() {
    let s = Status::new(&["c-count".to_owned()]);
    assert_eq!(s.note_task_created("c-count·t1·r1"), 1);
    assert_eq!(s.note_task_created("c-count·t1·r1"), 2);
    assert_eq!(s.note_task_created("c-count·t1·r1"), 3);
    assert_eq!(
        s.note_task_created("c-count·t1·r2"),
        1,
        "换一轮要重新数"
    );
    assert_eq!(
        s.note_task_created("c-count·t2·r1"),
        1,
        "换会话也要重新数"
    );
}

/// 退出时正卡在授权卡：正文边跑边落盘，重启对账把那条 running 收尾成 interrupted。
#[test]
fn unfinished_run_recovers_as_interrupted_with_its_transcript() {
    let conn = "c-unfinished_run_recovers_as_interrupted_with_its_transcript";
    let s = status_with(&[conn]);
    s.start_run(
        conn,
        rec("hang", "2026-11-24T10:00:00Z", None, Some("running")),
    );
    // Push（工具行 / 「等你确认」）当场落盘，不等后台那一拍。
    s.push_live(
        "hang",
        Step::Push(LiveLine::new(KIND_TEXT, "我已经查到一半，等你确认")),
    );
    assert!(
        crate::history::read_lines("hang").unwrap().is_some(),
        "Push 必须当场写盘，用户下一秒退应用也来得及"
    );

    // 一条正常结束的轮次不能被对账误伤。
    s.finish_run(
        conn,
        rec("done", "2026-11-24T10:01:00Z", None, Some("ok")),
        out(None),
    );
    assert_eq!(crate::history::recover_running(conn).unwrap(), 1);

    let hang = crate::history::find(conn, "hang").unwrap().unwrap();
    assert_eq!(hang.state(), "interrupted");
    assert_eq!(hang.reply.as_deref(), Some("我已经查到一半，等你确认"));
    assert_eq!(hang.detail, "应用退出，这一轮未完成");
    assert_eq!(
        crate::history::find(conn, "done").unwrap().unwrap().state(),
        "ok",
        "跑完的轮次不该被改写"
    );
    assert_eq!(
        crate::history::recover_running(conn).unwrap(),
        0,
        "对账跑两次不能重复追加"
    );

    // 重启后灌进内存：读到的是终版 interrupted，不是那条 running。
    let s2 = status_with(&[conn]);
    s2.load_history_from_disk();
    let states: Vec<String> = s2
        .snapshot()
        .connections[0]
        .runs
        .iter()
        .map(|r| r.state().to_owned())
        .collect();
    assert!(states.contains(&"interrupted".to_owned()), "{states:?}");
    assert!(!states.contains(&"running".to_owned()), "{states:?}");
}

/// 逐字增量不每 token 写盘，但后台那一拍会把攒着的正文写全。
#[test]
fn token_deltas_are_flushed_without_losing_text() {
    let s = status_with(&["c-token_deltas_are_flushed_without_losing_text"]);
    // 一轮进行中（begin_run 登记 liveness）才有 live buffer：flush 走「覆盖」路径；
    // 已收尾的轮次才走追加合并。
    let _live = s.begin_run(
        "c-token_deltas_are_flushed_without_losing_text",
        "deltas",
        None,
    );
    s.push_live("deltas", Step::Push(LiveLine::new(KIND_TEXT, "开头")));
    s.push_live("deltas", Step::Append("，接上".to_owned()));
    assert!(
        s.dirty_lines.lock().unwrap().contains("deltas"),
        "Append 只标脏，不每 token 写盘"
    );
    s.flush_dirty_lines();
    assert!(s.dirty_lines.lock().unwrap().is_empty());
    let saved = crate::history::read_lines("deltas").unwrap().unwrap();
    assert_eq!(saved.lines[0].text, "开头，接上");
}
