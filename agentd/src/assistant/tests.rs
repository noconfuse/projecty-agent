use super::*;

/// 端点拼接：OpenAI 兼容端点 host 末尾的 `/` 要去掉、固定挂 `/v1`；
/// Anthropic 不挂（rig 内部拼 `{base_url}/v1/messages`）。
#[test]
fn base_url_joins_by_provider() {
    // OpenAI 兼容：挂 /v1
    let host = "https://gw.internal/".trim_end_matches('/');
    assert_eq!(format!("{host}/v1"), "https://gw.internal/v1");
    // Anthropic：原样（不挂 /v1）
    let base_url = "https://api.anthropic.com";
    assert_eq!(base_url, "https://api.anthropic.com");
}

/// 测试事件：一行链事件，`extra` 里塞 `workdir` / `call_id` 这类可选键。
fn se(
    run: &str,
    kind: &str,
    at: &str,
    text: &str,
    extra: serde_json::Value,
) -> crate::sessions::SessionEvent {
    let mut v = serde_json::json!({
        "run_id": run, "thread_id": "会话", "seq": 0,
        "at": at, "kind": kind, "text": text
    });
    if let (Some(a), Some(b)) = (v.as_object_mut(), extra.as_object()) {
        for (k, val) in b {
            a.insert(k.clone(), val.clone());
        }
    }
    serde_json::from_value(v).expect("测试事件必须能反序列化")
}

/// 组装上文 + 占用（测试版：链事件由测试直接给，不读盘；`recs` 只供用量分子）。
fn ctx_and_usage(
    recs: &[RunRecord],
    events: &[crate::sessions::SessionEvent],
    prior: Option<&compaction::Compaction>,
    window: usize,
) -> (String, ContextUsage) {
    let settings = test_settings(window);
    let w = context_window_of(&settings).unwrap();
    let plan = compaction::plan_with(compaction::turns_from_chain(events), prior, w);
    assemble(plan, recs, w)
}

/// 「上文」拼接：链上每一轮按序带出（用户 → 工具过程 → 回复）；
/// 外部 CLI 的只有 `external_ref`、不产出轮正文。带多少由压缩判据说了算。
#[test]
fn chain_context_includes_every_turn_in_order() {
    let events = vec![
        se("t1", "user", "2026-10-16T09:00:00+08:00", "第一句", serde_json::json!({"workdir": "/tmp/wb-demo"})),
        se("t1", "assistant", "2026-10-16T09:01:00+08:00", "答一", serde_json::json!({})),
        se("t2", "user", "2026-10-16T09:05:00+08:00", "第二句", serde_json::json!({"workdir": "/tmp/wb-demo"})),
        se("t2", "assistant", "2026-10-16T09:06:00+08:00", "答二", serde_json::json!({})),
        se("cli", "external_ref", "2026-10-16T09:07:00+08:00", "外部", serde_json::json!({"cli_session_id": "ses_x"})),
        se("other", "user", "2026-10-16T09:08:00+08:00", "别处", serde_json::json!({"workdir": "/tmp/other"})),
        se("other", "assistant", "2026-10-16T09:09:00+08:00", "x", serde_json::json!({})),
        se("t3", "user", "2026-10-16T09:10:00+08:00", "第三句", serde_json::json!({"workdir": "/tmp/wb-demo"})),
        se("t3", "assistant", "2026-10-16T09:11:00+08:00", "答三", serde_json::json!({})),
    ];
    let ctx = thread_context(&events);
    assert!(ctx.contains("我：第一句"), "{ctx}");
    assert!(ctx.contains("AI：答一"), "{ctx}");
    assert!(ctx.contains("我：第三句"), "{ctx}");
    assert!(!ctx.contains("外部"), "external_ref 不产出轮正文：{ctx}");
    assert!(
        ctx.contains("别处"),
        "同一条会话、别的工作目录的轮次照样进上文（链按会话分文件，目录概念已不存在）：{ctx}"
    );
    assert!(
        ctx.contains("（这轮起在 /tmp/other 干活）"),
        "换过目录的轮次要标注它当时在哪儿（信息来自链上的 user 事件）：{ctx}"
    );
    assert!(
        ctx.find("我：第一句").unwrap() < ctx.find("我：第三句").unwrap(),
        "旧的在前：{ctx}"
    );

    // 没有 workdir 的轮次也照常进上文。
    let no_dir = vec![se(
        "n1",
        "user",
        "2026-10-16T09:00:00+08:00",
        "没目录的一句",
        serde_json::json!({}),
    )];
    let ctx_nd = thread_context(&no_dir);
    assert!(ctx_nd.contains("我：没目录的一句"), "{ctx_nd}");
    // 全程都没有工作目录 ⇒ 没什么可标注的（一个目录都没出现过，标「这轮起没有」
    // 反而是废话）。「从有到无」的变化才会标注，见下一个测试。
    assert!(!ctx_nd.contains("（这轮起"), "没变化就不标注：{ctx_nd}");
}

/// 「从有到无」也要标注：连接中途清空了 workdir，那之后的轮次得让模型知道
/// 「这轮起没有工作目录」—— 不然它会以为文件工具还在，越界 reading 到超时。
#[test]
fn chain_annotates_workdir_being_cleared() {
    let events = vec![
        se("t1", "user", "2026-10-18T09:00:00+08:00", "有目录时的一句", serde_json::json!({"workdir": "/tmp/had-dir"})),
        se("t1", "assistant", "2026-10-18T09:01:00+08:00", "答", serde_json::json!({})),
        se("t2", "user", "2026-10-18T09:05:00+08:00", "目录被清空后的一句", serde_json::json!({})),
        se("t2", "assistant", "2026-10-18T09:06:00+08:00", "答", serde_json::json!({})),
    ];
    let ctx = thread_context(&events);
    assert!(ctx.contains("（这轮起在 /tmp/had-dir 干活）"), "{ctx}");
    assert!(ctx.contains("（这轮起没有工作目录）"), "{ctx}");
}

/// token 估算：中日韩按个算、其余约四个字符一个。
#[test]
fn estimate_tokens_counts_cjk_heavier() {
    assert_eq!(estimate_tokens("你好"), 2);
    assert_eq!(estimate_tokens("abcd"), 1);
    assert_eq!(estimate_tokens("abcde"), 2);
    assert_eq!(estimate_tokens("你好abcd"), 3);
    assert_eq!(estimate_tokens(""), 0);
}

/// 窗口撞线 ⇒ 判据说「该压了」，但组装**一个字都不砍**：
/// 压是调用方的事（`compaction::summarize`），砍原文是旧那套被拆掉的做法。
#[test]
fn a_full_window_asks_to_compact_instead_of_truncating() {
    // 用量分子仍来自轮记录（最近一次真实请求的输入）—— 这些假轮次没报数。
    let rec = |id: &str, at: &str| {
        serde_json::from_value::<RunRecord>(serde_json::json!({
            "id": id, "at": at, "event_type": "manual.run", "program": PROGRAM_LABEL,
            "ok": true, "detail": "正常结束", "builtin": true,
            "workdir": Some("/tmp/wb-demo"), "prompt": "说一句",
            "reply": "答",
            "thread_id": "会话",
        }))
        .expect("测试记录必须能反序列化")
    };
    // 每轮 ≈ 中文字符数 token；窗口 200 ⇒ 压缩线 180、尾巴预算 60。
    let mut events = Vec::new();
    let recs: Vec<RunRecord> = (0..6)
        .map(|i| {
            events.push(se(
                &format!("t{i}"),
                "user",
                &format!("2026-10-16T09:0{i}:00+08:00"),
                &format!("第{i}句"),
                serde_json::json!({}),
            ));
            events.push(se(
                &format!("t{i}"),
                "assistant",
                &format!("2026-10-16T09:0{i}:30+08:00"),
                &"答".repeat(40),
                serde_json::json!({}),
            ));
            rec(&format!("t{i}"), &format!("2026-10-16T09:0{i}:00+08:00"))
        })
        .collect();
    // 用户在配置里给这个模型填的窗口 = 200（界面上必填，见 `ProviderKeyForm`）。
    let (ctx, usage) = ctx_and_usage(&recs, &events, None, 200);
    assert_eq!(usage.max, 200, "配置里填的窗口说了算");
    // 这些假记录没有模型报回来的用量 ⇒ 占用**没有数**，界面上就是「还没数出来」，
    // 不能拿 `estimate_tokens` 估一个填进去（同一个条上出现两种事实源就没法信它了）。
    assert_eq!(usage.used, None, "没报用量就不许估：{usage:?}");
    // 但**判据**可以拿估算兜第一跳（不然一条数都没报的会话永远不压）。
    assert!(usage.needs_compaction(), "{usage:?}");
    // 还没压过 ⇒ 上文全原文、`compressed` 为假。
    assert!(!usage.compressed && usage.dropped == 0, "{usage:?}");
    assert!(
        ctx.contains("我：第0句") && ctx.contains("我：第5句"),
        "{ctx}"
    );
    // 该折哪几轮是算出来的（调用方拿这个清单去压）。
    let p = compaction::plan_with(compaction::turns_from_chain(&events), None, 200);
    assert_eq!(
        p.pending_fold().len(),
        5,
        "尾巴预算 60 ⇒ 只留最新一轮：{p:?}"
    );
    assert_eq!(p.fold_through(), Some("t4"));
}

/// 压过之后（会话上带着摘要）：上文 = 摘要 + 原文尾巴，`compressed` / `dropped` 说的
/// 就是这份摘要替掉了多少轮原文。
#[test]
fn a_stored_summary_shows_up_as_compacted() {
    let events = vec![
        se("t1", "user", "2026-10-16T09:00:00+08:00", "第一句", serde_json::json!({})),
        se("t1", "assistant", "2026-10-16T09:01:00+08:00", "答", serde_json::json!({})),
        se("t2", "user", "2026-10-16T09:05:00+08:00", "第二句", serde_json::json!({})),
        se("t2", "assistant", "2026-10-16T09:06:00+08:00", "答", serde_json::json!({})),
    ];
    let prior = compaction::Compaction {
        summary: "当前目标：把压缩改对".to_owned(),
        through_run: "t1".to_owned(),
        at: "2026-10-16T09:06:00+08:00".to_owned(),
    };
    let (ctx, usage) = ctx_and_usage(&[], &events, Some(&prior), 200_000);
    assert!(usage.compressed, "{usage:?}");
    assert_eq!(usage.dropped, 1, "t1 只剩摘要里那一份：{usage:?}");
    assert!(ctx.contains("当前目标：把压缩改对"), "{ctx}");
    assert!(ctx.contains("我：第二句"), "{ctx}");
    assert!(!ctx.contains("我：第一句"), "摘要点之前的不重复带：{ctx}");
}

/// 窗口够大、也没压过 ⇒ 不压缩、`dropped = 0`。
#[test]
fn thread_stays_intact_when_the_window_is_roomy() {
    let events = vec![
        se("t1", "user", "2026-10-16T09:00:00+08:00", "第一句", serde_json::json!({})),
        se("t1", "assistant", "2026-10-16T09:01:00+08:00", "答一", serde_json::json!({})),
    ];
    let (ctx, usage) = ctx_and_usage(&[], &events, None, 200_000);
    assert!(!usage.compressed, "{usage:?}");
    assert!(!usage.needs_compaction(), "{usage:?}");
    assert_eq!(usage.dropped, 0);
    assert!(!ctx.contains("压成摘要"), "{ctx}");
}

/// 压缩判据那个「有多满」：**优先模型报回来的真实数**（它含系统提示和工具定义），
/// 一个数都没报过才用估算兜第一跳。线 = 有效输入预算的 85%。
#[test]
fn compaction_judge_prefers_the_reported_number() {
    let u = |used: Option<usize>, estimate: usize| ContextUsage {
        used,
        max: 200_000,
        compressed: false,
        dropped: 0,
        threshold_pct: compaction::THRESHOLD_PCT,
        window: 200_000,
        estimate,
    };
    // 有效输入预算 200K ⇒ 线在 170K。
    assert!(
        !u(Some(169_000), 999_999).needs_compaction(),
        "真实数说了算，估算不许抢先"
    );
    assert!(u(Some(171_000), 10).needs_compaction());
    assert!(u(None, 180_000).needs_compaction(), "没报过数也要压得动");
    assert!(!u(None, 100).needs_compaction());
}

/// 进度条读的是**模型报回来的单次请求用量**（`RunRecord.peak_input_tokens`），
/// 取最近那次报数的轮次 —— 不是估算、也不是这一轮的累计（累计是账单，能远超窗口）。
#[test]
fn usage_reports_the_last_measured_request() {
    let turn = |id: &str, at: &str, peak: Option<u64>| {
        let mut j = serde_json::json!({
            "id": id, "at": at, "event_type": "manual.run", "program": PROGRAM_LABEL,
            "ok": true, "detail": "正常结束", "builtin": true, "prompt": "说一句",
            "reply": "答",
            "thread_id": "会话",
        });
        if let Some(p) = peak {
            j["peak_input_tokens"] = serde_json::json!(p);
            // 累计（账单）故意给一个远大于窗口的数，进度条不许用它。
            j["input_tokens"] = serde_json::json!(p * 9);
        }
        serde_json::from_value::<RunRecord>(j).expect("测试记录必须能反序列化")
    };
    let recs = vec![
        turn("t1", "2026-10-16T09:00:00+08:00", Some(31_000)),
        turn("t2", "2026-10-16T09:01:00+08:00", Some(48_000)),
        // 最新这轮还没报数（正在跑 / 端点不报）⇒ 用上一条报过数的，别显示成 0
        turn("t3", "2026-10-16T09:02:00+08:00", None),
    ];
    let (_, usage) = ctx_and_usage(&recs, &[], None, 200_000);
    assert_eq!(
        usage.used,
        Some(48_000),
        "最近一次报数的请求说了算：{usage:?}"
    );
    assert_eq!(usage.max, 200_000);
    // 窗口那一格 = 配置里填的那一个（见 `context_window_of`）。

    // 倒序传进来也一样（`recs` 的次序调用方不保证）
    let mut rev = recs.clone();
    rev.reverse();
    let (_, u2) = ctx_and_usage(&rev, &[], None, 200_000);
    assert_eq!(u2.used, Some(48_000), "取哪一次跟数组顺序无关：{u2:?}");

    // 外部 CLI 的轮次（`builtin = false`）⇒ 没有数，而不是 0
    let mut cli = turn("c1", "2026-10-16T09:00:00+08:00", Some(9_000));
    cli.builtin = false;
    let (_, u3) = ctx_and_usage(&[cli], &[], None, 200_000);
    assert_eq!(u3.used, None, "外部 CLI 不报这条会话的用量：{u3:?}");
}

/// 测试用的一份假身份（内容不影响这几条断言 —— 它们要么在碰 MCP 前就报错、要么没配 server）。
fn identity() -> AgentIdentity {
    AgentIdentity {
        api_key: "proj_test".to_owned(),
        api_url: "http://localhost:8080".to_owned(),
    }
}

/// 没配 api_key ⇒ 起 agent 直接报「还没配」，不是panic、也不是拿空 key 去撞 API。
/// ⚠️ 它在碰 MCP **之前**就报错 ⇒ 这条不依赖任何 MCP server，可以放心起。
#[tokio::test]
async fn missing_api_key_is_a_clear_error() {
    // ⚠️ `unwrap_err` 要 `T: Debug`，而返回的 `Agent` 没实现 Debug ⇒ 用 match 取错。
    // workdir=None ⇒ 一个通用工具都不给，status/run_id 用不上（传个空的即可）。
    let st = std::sync::Arc::new(Status::new(&[]));
    let e = match build_agent(
        &Settings::default(),
        &identity(),
        None,
        local::Access::WorkdirWrite,
        &cloud_access::CloudAccess::guarded_default(),
        "conn-test",
        &st,
        "run-1",
        None,
        None,
    )
    .await
    {
        Ok(_) => panic!("没配 key 居然起来了"),
        Err(e) => e,
    };
    assert!(format!("{e:#}").contains("还没配任何模型提供方"), "{e:#}");
    // provider 有 key 但是空白的 ⇒ 报「api_key 是空的」。
    let mut keys = std::collections::HashMap::new();
    keys.insert(
        "openai".to_owned(),
        crate::config::ProviderKey {
            api_key: "   ".to_owned(),
            host: None,
            ..Default::default()
        },
    );
    let e2 = match build_agent(
        &Settings {
            keys,
            ..Default::default()
        },
        &identity(),
        None,
        local::Access::WorkdirWrite,
        &cloud_access::CloudAccess::guarded_default(),
        "conn-test",
        &st,
        "run-1",
        None,
        None,
    )
    .await
    {
        Ok(_) => panic!("空白 key 居然起来了"),
        Err(e) => e,
    };
    assert!(format!("{e2:#}").contains("api_key 是空的"), "{e2:#}");
}

/// 空列表 ⇒ 自动注入Projecty MCP 一条（「选内置助手就有工具」是用户预期）。
#[test]
fn empty_mcp_list_gets_projecty_mcp_auto_injected() {
    // 显式声明「没装 OfficeCLI」：不然本机装了它，len 会莫名多 1
    let specs = effective_mcp_servers_with(&[], |_| false);
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].name.as_deref(), Some("projecty"));
    assert!(
        specs[0]
            .command
            .as_deref()
            .is_some_and(|c| c.contains("projecty-mcp")),
        "{:?}",
        specs[0].command
    );
}

/// 用户自己配了Projecty这条 ⇒ 尊重他的，不重复加。
#[test]
fn user_configured_projecty_mcp_is_not_duplicated() {
    let user = vec![McpServerSettings {
        name: Some("projecty".to_owned()),
        command: Some("/custom/path/projecty-mcp".to_owned()),
        ..Default::default()
    }];
    let specs = effective_mcp_servers_with(&user, |_| false);
    assert_eq!(specs.len(), 1);
    assert_eq!(
        specs[0].command.as_deref(),
        Some("/custom/path/projecty-mcp")
    );
}

/// 用户配了别家 MCP ⇒ 保留，末尾追加Projecty这条。
#[test]
fn user_mcp_servers_are_kept_and_projecty_mcp_appended() {
    let user = vec![McpServerSettings {
        name: Some("github".to_owned()),
        url: Some("https://api.githubcopilot.com/mcp/".to_owned()),
        ..Default::default()
    }];
    let specs = effective_mcp_servers_with(&user, |_| false);
    assert_eq!(specs.len(), 2);
    assert_eq!(specs[0].name.as_deref(), Some("github"));
    assert_eq!(specs[1].name.as_deref(), Some("projecty"));
}

/// 本机上报入口（`PROJECTY_AGENTD_*`，里面带一个能往界面「动态」里写事件的 token）
/// **只给Projecty自己那一条**：判据必须认出自动注入的那条，也必须认出用户自己配的另一种写法，
/// 同时不把第三方 server（github）和 officecli 算进来。
#[test]
fn ingest_env_targets_only_the_projecty_adapter() {
    let user = vec![
        McpServerSettings {
            name: Some("github".to_owned()),
            url: Some("https://api.githubcopilot.com/mcp/".to_owned()),
            ..Default::default()
        },
        McpServerSettings {
            name: Some("office".to_owned()),
            command: Some("/usr/local/bin/officecli".to_owned()),
            ..Default::default()
        },
    ];
    let specs = effective_mcp_servers_with(&user, |_| false);
    let hit: Vec<usize> = specs
        .iter()
        .enumerate()
        .filter(|(_, s)| is_projecty_server(s))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(hit, vec![2], "三条里只有Projecty这条该拿上报入口：{specs:?}");
    assert_eq!(specs[2].name.as_deref(), Some("projecty"));
    // 用户自己配、只写了对的 command ⇒ 同一条判据要认出来。
    assert!(is_projecty_server(&McpServerSettings {
        command: Some("/x/bin/projecty-mcp".to_owned()),
        ..Default::default()
    }));
}

/// 「文件在不在盘上」这句话**只许对写明了位置的路径说**。
/// 裸名字（`sh`、`node`）靠 PATH 去找，`Path::exists()` 一律是假 —— 拿它当「没装插件」
/// 会把一条正常配好的 server 判死（2026-11-07 就是这么撞掉上面那条单测的）。
#[test]
fn only_paths_that_name_a_location_are_checked_on_disk() {
    for bare in ["sh", "node", "projecty-mcp", "npx"] {
        assert!(!is_explicit_path(bare), "裸名字 {bare} 该交给 PATH，不许盘上判死");
    }
    for named in [
        "/x/bin/projecty-mcp",
        "C:\\Users\\Lenovo\\.projecty\\bin\\projecty-mcp.exe",
        "./target/release/projecty-mcp",
    ] {
        assert!(is_explicit_path(named), "写明位置的路径 {named} 该能问在不在");
    }
}

/// 上面那条判据**真的接到了起子进程这一层**：`build_agent` 只把上报入口交给Projecty那条，
/// 第三方那条一个 `PROJECTY_AGENTD_*` 都拿不到。
///
/// 做法：两条「MCP server」都换成 `sh -c 'env > 文件; exit 1'` —— 握手照失败（`build_agent`
/// 容忍），但子进程已经把自己拿到的环境落到临时文件里了。断言读这两个文件。
#[tokio::test]
async fn only_the_projecty_child_is_given_the_ingest_env() {
    let tag = std::process::id();
    let mine = std::env::temp_dir().join(format!("agentd-ingest-{tag}-mine.env"));
    let other = std::env::temp_dir().join(format!("agentd-ingest-{tag}-other.env"));
    let dump = |f: &std::path::Path| {
        format!("env > {}; exit 1", f.display())
    };
    let specs = vec![
        McpServerSettings {
            name: Some("projecty".to_owned()),
            command: Some("sh".to_owned()),
            args: vec!["-c".to_owned(), dump(&mine)],
            ..Default::default()
        },
        McpServerSettings {
            name: Some("github".to_owned()),
            command: Some("sh".to_owned()),
            args: vec!["-c".to_owned(), dump(&other)],
            ..Default::default()
        },
    ];
    let mut keys = std::collections::HashMap::new();
    keys.insert(
        "openai".to_owned(),
        crate::config::ProviderKey {
            api_key: "sk-test".to_owned(),
            host: None,
            ..Default::default()
        },
    );
    let s = Settings {
        keys,
        mcp_servers: specs,
        ..Default::default()
    };
    let st = std::sync::Arc::new(Status::new(&[]));
    st.set_ingest(
        "http://127.0.0.1:9/api/mcp/events".to_owned(),
        "tok-test".to_owned(),
    );
    // workdir=None ⇒ 一个通用工具都不给；MCP 两条都握手失败 ⇒ 整轮照样能建起来。
    let r = build_agent(
        &s,
        &identity(),
        None,
        local::Access::WorkdirWrite,
        &cloud_access::CloudAccess::guarded_default(),
        "conn-test",
        &st,
        "run-1",
        Some("thread-1"),
        None,
    )
    .await
    .expect("建得起来（MCP 连不上只跳过）");
    drop(r);

    let mine_txt = std::fs::read_to_string(&mine).expect("Projecty那条子进程该留下环境文件");
    let other_txt = std::fs::read_to_string(&other).expect("第三方那条子进程该留下环境文件");
    let _ = std::fs::remove_file(&mine);
    let _ = std::fs::remove_file(&other);
    assert!(
        mine_txt.contains("PROJECTY_AGENTD_EVENTS_TOKEN=tok-test"),
        "Projecty那条没拿到上报入口 ⇒ 界面「动态」永远是空的：{mine_txt}"
    );
    assert!(mine_txt.contains("PROJECTY_AGENTD_CONNECTION=conn-test"), "{mine_txt}");
    assert!(mine_txt.contains("PROJECTY_AGENTD_THREAD=thread-1"), "{mine_txt}");
    assert!(
        !other_txt.contains("PROJECTY_AGENTD_"),
        "上报入口（含那个 token）漏给了用户配的第三方 server"
    );
}

#[test]
fn context_note_tells_the_workdir_and_only_mentions_office_when_present() {
    let dir = std::path::Path::new("/tmp/ws");
    let with = context_note(Some(dir), None, true);
    assert!(with.contains("/tmp/ws"), "工作目录要写进提示：{with}");
    assert!(
        with.contains("load_skill"),
        "要提醒它 load_skill 而不是 read_skill：{with}"
    );
    assert!(
        with.contains("batch --commands"),
        "batch 不能用 stdin：{with}"
    );
    let without = context_note(Some(dir), None, false);
    assert!(without.contains("/tmp/ws"));
    assert!(
        !without.contains("load_skill"),
        "没装 office 就别提它：{without}"
    );
    assert_eq!(context_note(None, None, false), "");
}

/// 调试目录的地址要说出来，而且要说清它会被清、产物不往那儿放。
///
/// 建不出来时传 `None` ⇒ 一句都不提（不能让模型照着一条不存在的路径写）。
#[test]
fn context_note_names_the_scratch_dir_and_its_expiry() {
    let ws = std::path::Path::new("/tmp/ws");
    let sc = std::path::Path::new("/tmp/projecty-scratch/thread-1");
    let txt = context_note(Some(ws), Some(sc), false);
    assert!(txt.contains("/tmp/projecty-scratch/thread-1"), "{txt}");
    assert!(txt.contains("git status"), "要说清为什么别随手写进项目：{txt}");
    assert!(
        txt.contains("照项目的办"),
        "项目约定明确且不入库时优先级要写清：{txt}"
    );
    assert!(
        txt.contains("7 天") && txt.contains("留档"),
        "要给出会清掉 + 留档另说这两个边界：{txt}"
    );
    assert!(
        !context_note(Some(ws), None, false).contains("调试目录"),
        "没建成就别提这个地址"
    );
}

/// AGENTS.md：从工作目录往上找最近的一份注入；子目录那份压过上级那份。
/// 测试各自建独立临时目录，不碰真实项目（真实项目当前没有 AGENTS.md）。
#[test]
fn agents_md_injects_the_nearest_file_and_not_its_parents() {
    let root = std::env::temp_dir().join(format!(
        "projecty-agents-md-nearest-{}",
        std::process::id()
    ));
    let deep = root.join("a/b");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::write(root.join("AGENTS.md"), "上级规矩：不要改顶层").unwrap();
    std::fs::write(deep.join("AGENTS.md"), "子目录规矩：跑 cargo test").unwrap();

    let txt = agents_md_note(Some(&deep));
    assert!(txt.contains("跑 cargo test"), "最近的 AGENTS.md 要注入：{txt}");
    assert!(
        txt.contains("除用户这句话明确要求的外，照它办"),
        "要写清用户当面指令优先级最高：{txt}"
    );
    assert!(
        !txt.contains("不要改顶层"),
        "多层只取最近一份，不把上级也叠进来：{txt}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn agents_md_walks_up_when_workdir_has_no_file() {
    let root = std::env::temp_dir().join(format!("projecty-agents-md-up-{}", std::process::id()));
    let deep = root.join("x/y/z");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::write(root.join("AGENTS.md"), "根上的约定").unwrap();
    assert_eq!(agents_md_note(None), "", "没工作目录就一句都不注入");
    let txt = agents_md_note(Some(&deep));
    assert!(txt.contains("根上的约定"), "往上找到就注入：{txt}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn agents_md_missing_or_blank_adds_nothing() {
    let root = std::env::temp_dir().join(format!("projecty-agents-md-none-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    assert_eq!(agents_md_note(Some(&root)), "", "没有文件就不注入");
    std::fs::write(root.join("AGENTS.md"), "   \n\n  ").unwrap();
    assert_eq!(agents_md_note(Some(&root)), "", "空白文件也不注入");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn agents_md_clips_oversized_file_and_points_to_full_path() {
    let root = std::env::temp_dir().join(format!("projecty-agents-md-big-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let file = root.join("AGENTS.md");
    std::fs::write(&file, "-ab".repeat(AGENTS_MD_MAX)).unwrap();
    let txt = agents_md_note(Some(&root));
    assert!(
        txt.contains("没收录") && txt.contains("完整版在"),
        "超限要提示去读完整版：{txt}"
    );
    assert!(
        txt.chars().count() < AGENTS_MD_MAX + 500,
        "截断后正文不许超上限太多（多出来的是标题和路径固定开销）：{}",
        txt.chars().count()
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// Office 能力（OfficeCLI）**装了才注入**，而且用的是 `officecli mcp` 这个 stdio 入口。
///
/// 它 34MB、按需下载 —— 没装就一条都不加，否则每建一个 Agent 都会去连一个不存在的
/// 可执行文件，还往工具列表里塞一条永远失败的 server。
#[test]
fn office_cli_is_injected_only_when_the_binary_exists() {
    // 没装 ⇒ 只有Projecty那条
    let specs = effective_mcp_servers_with(&[], |_| false);
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].name.as_deref(), Some("projecty"));

    // 装了 ⇒ 末尾多一条 office，且 args 必须是 ["mcp"]（裸 `officecli mcp` 才是 stdio server）
    let specs = effective_mcp_servers_with(&[], |_| true);
    assert_eq!(specs.len(), 2, "{specs:?}");
    let office = specs
        .iter()
        .find(|s| s.name.as_deref() == Some("office"))
        .expect("装了 OfficeCLI 就该有 office 这条");
    assert!(
        office
            .command
            .as_deref()
            .is_some_and(|c| c.contains("officecli")),
        "{:?}",
        office.command
    );
    assert_eq!(office.args, vec!["mcp".to_owned()]);
}

/// 用户自己配了 OfficeCLI ⇒ 尊重他的路径，不再自动加一条。
#[test]
fn user_configured_office_cli_is_not_duplicated() {
    let user = vec![McpServerSettings {
        name: Some("office".to_owned()),
        command: Some("/opt/custom/officecli".to_owned()),
        args: vec!["mcp".to_owned()],
        ..Default::default()
    }];
    let specs = effective_mcp_servers_with(&user, |_| true);
    assert_eq!(specs.len(), 2, "{specs:?}");
    let office: Vec<_> = specs
        .iter()
        .filter(|s| s.name.as_deref() == Some("office"))
        .collect();
    assert_eq!(office.len(), 1, "office 这条不能重复");
    assert_eq!(office[0].command.as_deref(), Some("/opt/custom/officecli"));
}

/// 身份跟连接走（`mcp_env`）：配置里的 PROJECTY_API_KEY/URL 被忽略、identity 的强制注入、
/// 其它 env 原样保留。这正是「多连接各自独立身份、不串号」那条规则的落点。
#[test]
fn mcp_env_identity_overrides_config_but_keeps_the_rest() {
    let mut env = std::collections::HashMap::new();
    env.insert(
        "PROJECTY_API_KEY".to_owned(),
        "proj_FROM_CONFIG_should_be_ignored".to_owned(),
    );
    env.insert(
        "PROJECTY_API_URL".to_owned(),
        "http://from-config-ignored".to_owned(),
    );
    env.insert("SOME_FLAG".to_owned(), "1".to_owned());
    let spec = McpServerSettings {
        name: Some("projecty".to_owned()),
        command: Some("/bin/x".to_owned()),
        args: vec![],
        url: None,
        headers: std::collections::HashMap::new(),
        env,
        disabled: false,
    };
    let id = AgentIdentity {
        api_key: "proj_conn_A".to_owned(),
        api_url: "http://conn-a:8080".to_owned(),
    };
    let got: std::collections::HashMap<_, _> = mcp_env(&spec, &id).into_iter().collect();
    // 身份两个键 = identity 的，不是配置的。
    assert_eq!(
        got.get("PROJECTY_API_KEY").map(String::as_str),
        Some("proj_conn_A")
    );
    assert_eq!(
        got.get("PROJECTY_API_URL").map(String::as_str),
        Some("http://conn-a:8080")
    );
    // 其它 env 保留。
    assert_eq!(got.get("SOME_FLAG").map(String::as_str), Some("1"));
    // 配置里那把 key 不该出现在结果里（被覆盖，不是追加）。
    assert!(!got.values().any(|v| v.contains("FROM_CONFIG")), "{got:?}");
}

/// 「本机」作用域（身份为空）：一个身份变量都不注。
/// 注空的等于让 server 拿空 Key 去撞后端，拿回来的是 401 —— 界面会把它说成「Key 无效」。
/// 用户自配的其它 env 照旧保留。
#[test]
fn mcp_env_anonymous_scope_injects_no_identity() {
    let mut env = std::collections::HashMap::new();
    env.insert("PROJECTY_API_KEY".to_owned(), "proj_stale".to_owned());
    env.insert("PROJECTY_API_URL".to_owned(), "http://stale".to_owned());
    env.insert("SOME_FLAG".to_owned(), "1".to_owned());
    let spec = McpServerSettings {
        name: Some("projecty".to_owned()),
        command: Some("/bin/x".to_owned()),
        env,
        ..Default::default()
    };
    let id = AgentIdentity {
        api_key: "   ".to_owned(),
        api_url: "http://conn-a:8080".to_owned(),
    };
    let got: std::collections::HashMap<_, _> = mcp_env(&spec, &id).into_iter().collect();
    assert!(
        !got.contains_key("PROJECTY_API_KEY") && !got.contains_key("PROJECTY_API_URL"),
        "匿名作用域不该注身份：{got:?}"
    );
    assert_eq!(got.get("SOME_FLAG").map(String::as_str), Some("1"));
}

/// 身份为空 ⇒ 去掉**自动注入**的Projecty MCP（连不上还每轮留一行）；
/// 用户自配的Projecty这条、以及第三方 server 都保留。
#[test]
fn anonymous_scope_drops_only_auto_projecty_mcp() {
    let anonymous = AgentIdentity {
        api_key: String::new(),
        api_url: String::new(),
    };

    // 空配置：自动注入的那条被剥掉 ⇒ 一条都不剩。
    let mut specs = effective_mcp_servers_with(&[], |_| false);
    assert_eq!(specs.len(), 1, "先确认自动注入发生了");
    drop_anonymous_projecty(&mut specs, &[], &anonymous);
    assert!(specs.is_empty(), "本机不该挂Projecty MCP：{specs:?}");

    // 用户配了第三方：只剥Projecty那条。
    let third_party = vec![McpServerSettings {
        name: Some("github".to_owned()),
        url: Some("https://api.githubcopilot.com/mcp/".to_owned()),
        ..Default::default()
    }];
    let mut specs = effective_mcp_servers_with(&third_party, |_| false);
    drop_anonymous_projecty(&mut specs, &third_party, &anonymous);
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].name.as_deref(), Some("github"));

    // 用户自己配了Projecty这条：尊重他，不动。
    let own_projecty = vec![McpServerSettings {
        name: Some("projecty".to_owned()),
        command: Some("/custom/path/projecty-mcp".to_owned()),
        ..Default::default()
    }];
    let mut specs = effective_mcp_servers_with(&own_projecty, |_| false);
    drop_anonymous_projecty(&mut specs, &own_projecty, &anonymous);
    assert_eq!(specs.len(), 1);
    assert_eq!(
        specs[0].command.as_deref(),
        Some("/custom/path/projecty-mcp")
    );

    // 有身份：一条都不剥。
    let connected = AgentIdentity {
        api_key: "proj_x".to_owned(),
        api_url: "http://x".to_owned(),
    };
    let mut specs = effective_mcp_servers_with(&[], |_| false);
    drop_anonymous_projecty(&mut specs, &[], &connected);
    assert_eq!(specs.len(), 1);
}

/// 使用说明在系统提示里的样子：带出处、路径只留文件名；server 没写就一个字都不拼。
#[test]
fn mcp_instructions_block_names_the_server_and_skips_empty() {
    let got = mcp_instructions_text(
        "/Users/x/.projecty/bin/projecty-mcp",
        "  1. 改任务前先 get_task 拿 updated_at。  ",
    );
    assert!(
        got.starts_with("\n\n## 「projecty-mcp」的使用说明"),
        "{got}"
    );
    assert!(
        got.contains("只管它自己那些工具"),
        "要写明这是哪一层的规矩：{got}"
    );
    assert!(
        got.ends_with("1. 改任务前先 get_task 拿 updated_at。"),
        "两头空白得去掉：{got}"
    );
    assert!(!got.contains("/Users/x"), "路径不该进提示：{got}");
    // server 没写 instructions = 一段都不拼（不是拼个空标题）。
    assert_eq!(mcp_instructions_text("office", "   "), "");
}

/// 超上限的 MCP 返回值：裁短，并且**照实说**这是我们裁的、原文多大、怎么接着取。
/// 模型看不见自己上下文还剩多少格，所以这句只能由工程侧来说。
#[test]
fn oversized_mcp_result_gets_capped_and_says_so() {
    let big = "一行任务记录\n".repeat(crate::history::OUTPUT_CAP / 8);
    assert!(
        big.len() > crate::history::OUTPUT_CAP * 2,
        "样例得真的超额度"
    );
    let text = cap_mcp_result(rig::tool::ToolOutput::text(big.clone()))
        .as_text()
        .expect("还是那一个文本块")
        .to_owned();
    assert!(
        text.len() < crate::history::OUTPUT_CAP + 2000,
        "得真的裁下去：{}",
        text.len()
    );
    assert!(
        text.contains("裁过的"),
        "要明说是我们裁的，不是工具没返回：{text}"
    );
    assert!(
        text.contains(&format!("原文共 {} 字节", big.len())),
        "要报原文总大小 —— 模型得知道自己手上那份不是全部：{text}"
    );
    assert!(
        text.contains("page") && text.contains("page_size"),
        "要给接着取的办法，否则它只会把同一个调用再发一遍：{text}"
    );

    // 结构化 JSON 那份是同一个规矩（Projecty这条发的是文本，别的 server 发 JSON）。
    let json_out = cap_mcp_result(rig::tool::ToolOutput::json(json!({
        "items": (0..crate::history::OUTPUT_CAP).map(|_| "x").collect::<String>(),
        "total": 5_000
    })));
    let rendered = json_out
        .as_content()
        .iter()
        .find_map(|b| b.as_text())
        .expect("超上限的 JSON 块换成文本了");
    assert!(
        rendered.len() < crate::history::OUTPUT_CAP + 2000,
        "JSON 也得裁：{}",
        rendered.len()
    );
    assert!(rendered.contains("裁过的"), "{rendered}");
}

/// 没超额度的一律原样不动；图片块更不动它 —— 大是图本身，裁了就没图可看了。
#[test]
fn small_and_image_mcp_results_stay_intact() {
    let out = cap_mcp_result(rig::tool::ToolOutput::text("就这一句"));
    assert_eq!(out.as_text(), Some("就这一句"));

    let json_out = cap_mcp_result(rig::tool::ToolOutput::json(json!({"total": 3})));
    assert_eq!(
        json_out.as_json().map(|v| v["total"].as_i64()),
        Some(Some(3))
    );

    let big_base64 = "A".repeat(crate::history::OUTPUT_CAP * 2);
    let img = rig::tool::ToolOutput::one(rig::message::ToolResultContent::image_base64(
        big_base64.clone(),
        Some(ImageMediaType::PNG),
        None,
    ));
    let capped = cap_mcp_result(img);
    assert!(
        matches!(
            capped.as_content().first(),
            Some(rig::message::ToolResultContent::Image(image))
                if matches!(&image.data, rig::message::DocumentSourceKind::Base64(data)
                    if data.len() == big_base64.len())
        ),
        "图片块得整份留着：{capped:?}"
    );
}

/// **真连一次Projecty MCP 适配器**（手动跑，常规 `cargo test` 不跑 —— 要起子进程）：
/// ```text
/// cargo build -p projecty-mcp && cargo test -p projecty-agentd -- --ignored live_mcp_instructions
/// ```
/// 钉的是整条链路：适配器发了 `instructions` → rmcp 握手收下 → 我们把它取回来。
/// 这一步以前是断的（rig-rmcp 只搬工具，这个字段没人读，2026-11-03 查到并接上）。
#[tokio::test]
#[ignore]
async fn live_mcp_instructions_reaches_the_prompt() {
    let bin =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/debug/projecty-mcp");
    assert!(
        bin.exists(),
        "没有适配器二进制 {}，先 cargo build -p projecty-mcp",
        bin.display()
    );
    let spec = McpServerSettings {
        name: Some("projecty".to_owned()),
        command: Some(bin.display().to_string()),
        ..Default::default()
    };
    let id = AgentIdentity {
        api_key: "proj_test".to_owned(),
        api_url: "http://127.0.0.1:1".to_owned(),
    };
    let (_tools, notes, _handle) = connect_mcp_server(&spec, &id, None, &[], None)
        .await
        .expect("该连得上");
    // 特征串取 `prompts::INSTRUCTIONS` 的标题与一条稳定铁律，别拿具体字段名——
    // 字段名归各工具的描述，铁律里哪天不再复述它，这个断言就假失败（2026-11-14 已经发生过一次）。
    assert!(
        notes.contains("Projecty 操作铁律") && notes.contains("不换参数重试"),
        "没拿到使用说明：{notes}"
    );
    assert!(
        notes.contains("「projecty」的使用说明"),
        "标题得点名是谁给的：{notes}"
    );
}

/// 最小 MCP stdio server（换行分隔的 JSON-RPC）：三个工具 —— 一个回 400 KB、
/// 一个回一句话、一个自己报 `isError`。只为验 [`capped_mcp_tool`] 那条链路。
const FAKE_MCP_SERVER_JS: &str = r#"
let buf = '';
const big = '一行任务记录 PROJ-0001 需要改登录页的样式\n'.repeat(12000);
const send = (o) => process.stdout.write(JSON.stringify(o) + '\n');
const tools = [
  { name: 'big_list', description: '返回一大坨任务列表', inputSchema: { type: 'object', properties: {} } },
  { name: 'small_echo', description: '返回一小句', inputSchema: { type: 'object', properties: {} } },
  { name: 'boom', description: '自己报错', inputSchema: { type: 'object', properties: {} } },
];
process.stdin.setEncoding('utf8');
process.stdin.on('data', (d) => {
  buf += d;
  let i;
  while ((i = buf.indexOf('\n')) >= 0) {
const line = buf.slice(0, i);
buf = buf.slice(i + 1);
let m;
try { m = JSON.parse(line); } catch (e) { continue; }
if (m.method === 'initialize') {
  send({ jsonrpc: '2.0', id: m.id, result: {
    protocolVersion: m.params.protocolVersion,
    capabilities: { tools: {} },
    serverInfo: { name: 'fake-projecty', version: '1' },
    instructions: '假的服务端使用说明',
  }});
} else if (m.method === 'tools/list') {
  send({ jsonrpc: '2.0', id: m.id, result: { tools } });
} else if (m.method === 'tools/call') {
  const name = m.params.name;
  let text = '这个工具自己失败了：参数不对', isError = true;
  if (name === 'big_list') { text = big; isError = false; }
  if (name === 'small_echo') { text = '就一句'; isError = false; }
  send({ jsonrpc: '2.0', id: m.id, result: { content: [{ type: 'text', text }], isError } });
} else if (m.id !== undefined) {
  send({ jsonrpc: '2.0', id: m.id, error: { code: -32601, message: 'no such method: ' + m.method } });
}
  }
});
"#;

/// **真起一个假 MCP server（stdio + Node），把包好的工具调一次**（手动跑）：
/// ```text
/// cargo test -p projecty-agentd -- --ignored capped_mcp_tool_round_trips
/// ```
/// 钉的是 [`capped_mcp_tool`] 这条重写过的路：握手 → 工具列表（名字/描述/schema 原样）→
/// 调用发得出去 → 返回值超上限被裁、没超的整份留着 → server 自己报的错仍带着给看的内容。
/// 单测只覆盖了 `cap_mcp_result` 这一格，整条链子得连真 server 才验得动。
#[tokio::test]
#[ignore]
async fn capped_mcp_tool_round_trips_through_a_real_server() {
    let dir = std::env::temp_dir().join(format!("agentd-fake-mcp-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("建临时目录");
    let script = dir.join("fake-mcp.js");
    std::fs::write(&script, FAKE_MCP_SERVER_JS).expect("写假 server");

    let spec = McpServerSettings {
        name: Some("fake".to_owned()),
        command: Some("node".to_owned()),
        args: vec![script.display().to_string()],
        ..Default::default()
    };
    let id = AgentIdentity {
        api_key: "proj_test".to_owned(),
        api_url: "http://127.0.0.1:1".to_owned(),
    };
    let (tools, notes, _handle) = connect_mcp_server(&spec, &id, None, &[], None)
        .await
        .expect("该连得上");
    assert!(
        notes.contains("假的服务端使用说明"),
        "使用说明照样得取回来：{notes}"
    );

    let names: Vec<String> = tools
        .iter()
        .map(|t| t.definition().name.to_string())
        .collect();
    let find = |n: &str| {
        let at = names
            .iter()
            .position(|x| x == n)
            .unwrap_or_else(|| panic!("工具列表里没「{n}」，拿到的是 {names:?}"));
        &tools[at]
    };

    // ① 超上限：裁了，并且照实说。
    let out = find("big_list")
        .execute(serde_json::json!({}))
        .await
        .expect("调用该成功");
    let text = out.as_text().expect("还是那一个文本块").to_owned();
    assert!(
        text.len() < crate::history::OUTPUT_CAP + 2000,
        "400 KB 的返回没被裁：{} 字节",
        text.len()
    );
    assert!(text.contains("裁过的"), "得明说是我们裁的：{text}");
    assert!(text.contains("别把这份当全部"), "得给接着取的办法：{text}");

    // ② 没超的整份留着，一个字不动。
    let small = find("small_echo")
        .execute(serde_json::json!({}))
        .await
        .expect("调用该成功");
    assert_eq!(small.as_text(), Some("就一句"));

    // ③ server 自己报 isError ⇒ 是错误，但给模型看的那份内容还在。
    let err = find("boom")
        .execute(serde_json::json!({}))
        .await
        .expect_err("isError 得报成错误");
    assert!(
        err.model_output()
            .as_text()
            .unwrap_or_default()
            .contains("参数不对"),
        "错误原文得留给模型读：{err}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// 轮数上限不能退回 rig 的默认值 1 —— 那等于「一调工具就报错」
/// （2026-10-15 用户实测：`reached the max turns limit of 1`）。
/// 也别回落到 50 以下：本地实测重活一轮 40~80 步（见 `MAX_TURNS` 上方的调研与数据），
/// 50 会让长任务屡屡被砍断（2026-11-14 提到 200）。
#[test]
fn max_turns_is_not_rigs_default_of_one() {
    assert!(MAX_TURNS > 1, "rig 的默认值就是 1，必须显式放宽");
    assert!(
        MAX_TURNS >= 200,
        "实测重活一轮 40~80 步，别回落（{MAX_TURNS}）"
    );
}

/// 程序名：界面上显示「内置」，不是底层框架、也不是别家的名字。
#[test]
fn program_label_is_the_product_name() {
    assert_eq!(PROGRAM_LABEL, "内置");
    assert!(!PROGRAM_LABEL.to_lowercase().contains("rig"));
}

/// token 预算闸：撞线判据、以及「别被顺手调小到拦掉真实长任务」。
///
/// 下界是本机实测里最长的那轮成功任务（77 步 / 11,044,248 token）—— 定到 10M 会把
/// **已经跑成过**的活拦掉，那是把功能砍给一个假想的省钱包。上界不管：真嫌贵的人
/// 自己换小窗口模型（每步就更小），不用我们替他砍。
#[test]
fn token_budget_is_a_second_gate_and_never_blocks_a_real_long_run() {
    // 本机最长那轮（`~/.projecty/projecty` 里 77 步那条）：必须放行。
    assert!(
        !over_token_budget(11_044_248, 33_699),
        "再把预算调小就拦到真跑成过的长任务了（{RUN_TOKEN_BUDGET}）"
    );
    // 边界：正好到预算 = 拦（≥，不是 >）；差一个 token = 放行。
    assert!(over_token_budget(RUN_TOKEN_BUDGET, 0));
    assert!(!over_token_budget(RUN_TOKEN_BUDGET - 1, 0));
    // 输入 + 输出一起算，任一边涨都算进去。
    assert!(over_token_budget(RUN_TOKEN_BUDGET / 2, RUN_TOKEN_BUDGET / 2));
    // 溢出不许 panic（`u64` 极端值：saturating 之后一定超线）。
    assert!(over_token_budget(u64::MAX, u64::MAX));
}

/// 撞预算那两句人话里的数字：一位小数够用，别摆出 `11044248` 这种没人读的精度。
#[test]
fn budget_note_prints_readable_tokens() {
    assert_eq!(human_tokens(20_000_000), "20.0M");
    assert_eq!(human_tokens(11_044_248), "11.0M");
    assert_eq!(human_tokens(820_000), "820K");
    assert_eq!(human_tokens(999), "999");
}

/// 没图时拼出来的消息**跟以前完全一样** —— 加图片这条路不能顺手改老行为。
#[test]
fn build_message_without_images_matches_the_plain_string_conversion() {
    assert_eq!(build_message("你好", &[]), Message::from("你好".to_owned()));
}

/// 有图时：先文字、再逐张图片，且图片按 **Base64** 承载。
///
/// ⚠️ 这条断言盯的是 rig 的 `media_url`：它只认 `Url` 和 `Base64`，`Raw` 会返回
///    `None` ⇒ 图片**静默**变成一句「unsendable」。所以必须钉住 `Base64`。
#[test]
fn build_message_puts_text_first_then_base64_images() {
    let imgs = vec![
        ImagePart {
            media_type: ImageMediaType::PNG,
            data: "QUJD".to_owned(),
        },
        ImagePart {
            media_type: ImageMediaType::JPEG,
            data: "REVG".to_owned(),
        },
    ];
    let Message::User { content } = build_message("看看这两张图", &imgs) else {
        panic!("必须是 user 消息");
    };
    assert_eq!(content.len(), 3, "一段文字 + 两张图");
    assert!(matches!(&content[0], UserContent::Text(t) if t.text == "看看这两张图"));
    match &content[1] {
        UserContent::Image(img) => {
            assert_eq!(img.media_type, Some(ImageMediaType::PNG));
            assert_eq!(
                img.data,
                rig::message::DocumentSourceKind::Base64("QUJD".to_owned()),
                "必须走 Base64 —— Raw 会被 rig 静默丢掉"
            );
        }
        other => panic!("第二段应该是图片，实际 {other:?}"),
    }
    assert!(
        matches!(&content[2], UserContent::Image(img) if img.media_type == Some(ImageMediaType::JPEG))
    );
}

/// 读图：真读进来、真 base64（内容对得上原始字节）。
#[test]
fn load_image_reads_and_base64s() {
    let dir = std::env::temp_dir().join(format!("projecty-loadimg-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // 一个最小的合法 PNG 头（内容不重要，这里只验「读进来 + 编出去」）。
    let bytes: Vec<u8> = vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
    std::fs::write(dir.join("a.png"), &bytes).unwrap();

    let part = load_image(&dir, "a.png").expect("应该读得出来");
    assert_eq!(part.media_type, ImageMediaType::PNG);
    let back = base64::engine::general_purpose::STANDARD
        .decode(&part.data)
        .unwrap();
    assert_eq!(back, bytes);

    let _ = std::fs::remove_dir_all(&dir);
}

/// 不是图片 / 越界 / 模型收不了的格式 —— 三种都要**明确报错**，不静默丢。
#[test]
fn load_image_refuses_clearly() {
    let dir = std::env::temp_dir().join(format!("projecty-loadimg-bad-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("note.txt"), "hello").unwrap();
    std::fs::write(dir.join("pic.bmp"), [0x42, 0x4d, 0x00, 0x00]).unwrap();

    let not_image = load_image(&dir, "note.txt").unwrap_err();
    assert!(not_image.contains("不是图片"), "{not_image}");

    // bmp：是图片，但 rig 带不动 ⇒ 要说清「模型收不了这种格式」。
    let unsupported = load_image(&dir, "pic.bmp").unwrap_err();
    assert!(unsupported.contains("收不了"), "{unsupported}");

    // 越界：走的是 `files::resolve` 那一个出口。
    assert!(load_image(&dir, "../outside.png").is_err());
    assert!(load_image(&dir, "/etc/hosts").is_err());

    let _ = std::fs::remove_dir_all(&dir);
}

/// 窗口的**唯一来源**就是用户在配置里给这个模型填的那个数（界面上必填）。
/// 缺了 ⇒ 报错点名去哪填，绝不给一个猜出来的数（2026-11-02 用户第二次提的这条）。
#[test]
fn context_window_only_from_the_value_the_user_filled() {
    use crate::config::ProviderKey;

    let settings = |model_ctx: Option<usize>| Settings {
        active_provider: Some("deepseek".to_owned()),
        active_model: Some("deepseek-flash".to_owned()),
        keys: std::collections::HashMap::from([(
            "deepseek".to_owned(),
            ProviderKey {
                api_key: "sk-x".to_owned(),
                model_contexts: model_ctx
                    .map(|w| {
                        std::collections::HashMap::from([("deepseek-flash".to_owned(), w)])
                    })
                    .unwrap_or_default(),
                ..Default::default()
            },
        )]),
        ..Default::default()
    };

    assert_eq!(
        context_window_of(&settings(Some(640_000))).unwrap(),
        640_000
    );
    // 有效输入预算 = 窗口 − 回复预留；最大输出没填就不扣。
    let mut with_out = settings(Some(640_000));
    with_out
        .keys
        .get_mut("deepseek")
        .unwrap()
        .model_outputs
        .insert("deepseek-flash".to_owned(), 8_000);
    assert_eq!(context_window_of(&with_out).unwrap(), 632_000);
    // 模型最大输出可能很大（393K），但主循环没显式设 max_tokens ⇒ 预留封顶 16K。
    let mut huge_out = settings(Some(640_000));
    huge_out
        .keys
        .get_mut("deepseek")
        .unwrap()
        .model_outputs
        .insert("deepseek-flash".to_owned(), 393_216);
    assert_eq!(context_window_of(&huge_out).unwrap(), 640_000 - 16_384);
    // 上下文预算：绝对 token 数，按模型盖顶；空缺 = 用满窗口。
    let mut budgeted = settings(Some(640_000));
    budgeted
        .keys
        .get_mut("deepseek")
        .unwrap()
        .model_budgets
        .insert("deepseek-flash".to_owned(), 200_000);
    assert_eq!(context_window_of(&budgeted).unwrap(), 200_000);
    // 预算跟回复预留叠：窗口先扣预留，预算再在这之内封顶。
    budgeted
        .keys
        .get_mut("deepseek")
        .unwrap()
        .model_outputs
        .insert("deepseek-flash".to_owned(), 8_000);
    assert_eq!(context_window_of(&budgeted).unwrap(), 200_000);
    // 预算填得比窗口还大 ⇒ 夹回窗口（含预留扣减），不能凭空放大有效预算。
    let mut over = settings(Some(640_000));
    over.keys
        .get_mut("deepseek")
        .unwrap()
        .model_budgets
        .insert("deepseek-flash".to_owned(), 2_000_000);
    assert_eq!(context_window_of(&over).unwrap(), 640_000);
    // 填 0 = 等于没填（0 token 的预算跑不了任何东西）。
    let mut zero = settings(Some(640_000));
    zero.keys
        .get_mut("deepseek")
        .unwrap()
        .model_budgets
        .insert("deepseek-flash".to_owned(), 0);
    assert_eq!(context_window_of(&zero).unwrap(), 640_000);
    // 预算是**按模型**的：同一条 key 下另一个模型不受影响（这正是百分比做不到的）。
    let mut mixed = settings(Some(640_000));
    mixed
        .keys
        .get_mut("deepseek")
        .unwrap()
        .model_budgets
        .insert("deepseek-flash".to_owned(), 200_000);
    assert_eq!(
        context_window_of(&mixed).unwrap(),
        200_000,
        "当前激活的模型用自己的预算"
    );
    mixed.active_model = Some("other-model".to_owned());
    mixed
        .keys
        .get_mut("deepseek")
        .unwrap()
        .model_contexts
        .insert("other-model".to_owned(), 128_000);
    assert_eq!(
        context_window_of(&mixed).unwrap(),
        128_000,
        "没填预算的模型用满自己的窗口，不吃别人的 200K"
    );
    // 填了 0 = 等于没填（0 token 的窗口跑不了任何东西）。
    assert!(context_window_of(&settings(Some(0))).is_err());

    // 没填：报错里要有点名 —— 光说「缺配置」用户还是不知道动哪个开关。
    let e = format!("{:#}", context_window_of(&settings(None)).unwrap_err());
    assert!(
        e.contains("deepseek-flash") && e.contains("上下文窗口"),
        "{e}"
    );
    // 一个供应商都没配 ⇒ 同样报错，别拿任何默认窗口糊过去。
    let e = format!("{:#}", context_window_of(&Settings::default()).unwrap_err());
    assert!(e.contains("模型供应商"), "{e}");
}

fn step(text: &str, status: &str) -> RunStep {
    RunStep {
        text: text.to_owned(),
        status: status.to_owned(),
    }
}

/// 撞顶收尾时那份清单怎么摊回模型眼前（2026-11-04 用户：「任务 plan 的进度也不对」）。
/// 没立过清单 ⇒ 一个字都不加：收尾那句不该凭空造出一张表来。
#[test]
fn steps_note_replays_the_last_list_or_stays_empty() {
    assert_eq!(steps_note(&[]), "");

    let note = steps_note(&[
        step("读现有的时间线渲染", "done"),
        step("接上步骤 chip", "doing"),
        step("补单测", "todo"),
    ]);
    // 三条都在、按序号、状态说人话（模型看得懂 `todo`，但界面画的是这三个词）。
    assert!(note.contains("1. [已完成] 读现有的时间线渲染"), "{note}");
    assert!(note.contains("2. [在做] 接上步骤 chip"), "{note}");
    assert!(note.contains("3. [还没开始] 补单测"), "{note}");
    // 关键的那句：要求**逐条对上**，否则界面挂第 1 条、正文讲另一回事。
    assert!(note.contains("逐条对上"), "{note}");
    assert!(note.contains("一条都不许漏"), "{note}");
    // ⚠️ 反向断言：这里**不许**再要它解释清单为什么没跟上。那句是「跑的过程中没人管这张
    //    表」时打的补丁；现在每次动作的返回都摆一次现状（`ToolCtx::progress_line`），
    //    过期当场就该纠正，收尾只准对账，不准道歉。
    assert!(!note.contains("清单为什么没跟上"), "{note}");
}

/// 收尾那一句得把「做过的 / 停在哪 / 还剩什么」三段都点名 —— 少一段就又回到
/// 「只说一句停一下」那个样子（用户 2026-11-04 报的就是这个）。
#[test]
fn cap_wrap_up_asks_for_the_three_parts() {
    for want in ["已经做完的", "正做到一半的", "还剩什么"] {
        assert!(
            prompts::WRAP_UP_AT_CAP.contains(want),
            "{want} 没在收尾要求里"
        );
    }
    assert!(
        prompts::WRAP_UP_AT_CAP.contains("没有任何工具"),
        "收尾那句要明说这一次没有工具：{}",
        prompts::WRAP_UP_AT_CAP
    );
}

/// 收尾那一条消息：**还没发出去的工具结果在前、那句要求在后**。
/// 顺序反了（或干脆不带结果）在 Anthropic 那一类接口上是要报错的 —— 历史末尾挂着
/// 一串没有 `tool_result` 的 `tool_use`（见 [`wrap_ask`]）。
#[test]
fn wrap_ask_keeps_the_pending_results_and_appends_the_demand() {
    let pending = Message::User {
        content: vec![UserContent::text("上一步工具的结果在这里")],
    };
    let Message::User { content } = wrap_ask(pending, "把做过的写下来") else {
        panic!("收尾那条得是 user 消息");
    };
    assert_eq!(content.len(), 2, "结果不能被那句要求顶掉");
    assert!(
        matches!(&content[0], UserContent::Text(t) if t.text() == "上一步工具的结果在这里")
    );
    assert!(matches!(&content[1], UserContent::Text(t) if t.text() == "把做过的写下来"));
}

/// 插话注入走的是 `wrap_ask` 同一条路：没发出去的工具结果**原样在前**，
/// 插话追加在尾巴上；连着插两句按送达顺序拼，后一条不盖前一条。
#[test]
fn steer_note_appends_after_pending_results_in_order() {
    let pending = Message::User {
        content: vec![UserContent::text("上一步工具的结果在这里")],
    };
    let note = steer_note(&["先别改 A".to_owned(), "问题在 B".to_owned()]);
    let Message::User { content } = wrap_ask(pending, &note) else {
        panic!("插话那条得是 user 消息");
    };
    assert_eq!(content.len(), 2, "工具结果不能被插话顶掉");
    assert!(
        matches!(&content[0], UserContent::Text(t) if t.text() == "上一步工具的结果在这里")
    );
    let UserContent::Text(t) = &content[1] else {
        panic!("尾巴该是插话那段文字");
    };
    let text = t.text();
    assert!(text.contains("先别改 A\n问题在 B"), "按送达顺序拼：{text}");
}

/// **每个注册过的工具名都得在界面那份中文表里有一个对应。**
///
/// 为什么要钉住：工具行上原来直接是 `read_file`、`comment_task` 这种标识符，用户看到的
/// 是一排行看不懂的英文（2026-11-05 用户：「大部分工具调用名称没有中文对应，包括Projecty的
/// mcp 名称也都没有」）。表只在前端一份（`ui-app/src/lib/toolLabels.ts`，四处工具行共用），
/// 名字有两处来源（内置助手的 `ToolName::new("…")` 和Projecty MCP 的 `td("…")`）—— 加完工具
/// 忘了登记中文，这条测试就红并点名是哪几个，而不是等用户在界面上撞见裸英文名。
///
/// 顺带反向查：表里登记了、两处都已经没有的名字也算失败（改了名忘了改表 = 那条中文永远轮不上）。
#[test]
fn tool_labels_cover_every_registered_tool() {
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let table_path = crate_dir.join("ui-app/src/lib/toolLabels.ts");
    // 拆仓后 website 的 mcp-adapter 不在这个 workspace 里；用本仓 shared/ 下的镜像副本。
    // 同步责任：website 改工具清单时必须同步这份副本。
    let adapter_path = crate_dir
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(PathBuf::new)
        .join("shared/mcp-adapter/src/tools.rs");

    /// 读不到就直接点名文件 —— 静默跳过会让这条测试永远「通过」。
    fn read(path: &Path) -> String {
        std::fs::read_to_string(path)
            .unwrap_or_else(|e| panic!("读不到 {}：{e}", path.display()))
    }

    /// `*.ts` 里 `  name: '中文',` 这种一行一条的表项 ⇒ 收键名。注释行不当数。
    fn table_keys(src: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for line in src.lines() {
            let l = line.trim_start();
            if l.starts_with("//") || l.starts_with('*') || l.starts_with("/*") {
                continue;
            }
            let Some((key, value)) = l.split_once(':') else { continue };
            let key = key.trim();
            if !is_tool_name(key) {
                continue;
            }
            // 只有「值是引号里的字」才算表项：`const BUILTIN: Record<string, string> = {` 这种不是。
            if value.trim_start().starts_with('\'') {
                out.insert(key.to_owned());
            }
        }
        out
    }

    /// `marker("name")` 里那个 `name`：`open` 是标记左半边，`close` 是那个字符串字面量后面紧跟的字符。
    fn names_after(src: &str, open: &str, close: char) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let mut rest = src;
        while let Some(i) = rest.find(open) {
            rest = &rest[i + open.len()..];
            let t = rest.trim_start();
            let Some(after) = t.strip_prefix('"') else { continue };
            let Some(j) = after.find('"') else { continue };
            rest = &after[j + 1..];
            if !rest.trim_start().starts_with(close) {
                continue;
            }
            let name = &after[..j];
            if is_tool_name(name) {
                out.insert(name.to_owned());
            }
        }
        out
    }

    fn is_tool_name(s: &str) -> bool {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    }

    /// 递归收 `dir` 下所有 `.rs`（内置工具散在 `assistant/*` 好几个文件里）。
    fn rust_sources(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let Ok(entries) = std::fs::read_dir(dir) else {
            panic!("读不到 {}（内置工具名从这里抓）", dir.display());
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                out.extend(rust_sources(&path));
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
        out
    }

    let labels = table_keys(&read(&table_path));
    let mut registered: BTreeSet<String> = BTreeSet::new();
    for file in rust_sources(&crate_dir.join("src")) {
        registered.extend(names_after(&read(&file), "ToolName::new(", ')'));
    }
    registered.extend(names_after(&read(&adapter_path), "td(", ','));

    assert!(
        registered.len() > 100,
        "抓到 {n} 个工具名，太少 —— 八成是两处定义的位置变了，先把这条测试改对再改代码",
        n = registered.len()
    );

    let missing: Vec<&str> = registered
        .iter()
        .filter(|n| !labels.contains(n.as_str()))
        .map(String::as_str)
        .collect();
    let stale: Vec<&str> = labels
        .iter()
        .filter(|n| !registered.contains(n.as_str()))
        .map(String::as_str)
        .collect();
    assert!(
        missing.is_empty() && stale.is_empty(),
        "工具名中文表跟注册处对不上了：\n缺中文：{missing:?}\n表里多出来的（注册处已经没有这个名字）：{stale:?}\n表：{}",
        table_path.display()
    );
}
