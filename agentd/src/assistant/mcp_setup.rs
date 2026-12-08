//! MCP server 的装配助手：身份注入 / 连接 / 工具裁剪 / 自动注入。
//! 从 `mod.rs` 机械拆出，`build_agent` 与测试通过 `super` 的 re-export 调用。

use super::*;

use std::collections::HashMap;
use std::time::Duration;

/// 门阀卡「查看」里的 UUID 换成人名 / 名称。
///
/// `cloud_access::write_preview` 只把工具参数翻成中文表格，按设计不发请求，所以模型传进来的
/// `reviewer_id` / `milestone_id` / `period_ids` 原样是 UUID（2026-11-24 用户报）。这里在
/// **展示前**补一次只读查询：每条最多 4 个请求（成员 / 里程碑 / 周期 / 状态列），全部带
/// 3 秒超时，失败就保留原值 —— 门阀不能因为取名失败就卡住不让看。
pub(crate) async fn resolve_preview_names(
    preview: &mut serde_json::Value,
    args: &serde_json::Value,
    conn: &str,
) {
    let Some(fields) = preview.get_mut("fields").and_then(|v| v.as_array_mut()) else {
        return;
    };
    // `update_task` 只传 task_key，不传 project_key；而 task_key 的前缀就是项目短键
    // （后端 build：`{project_key}-{task_number}`）。没有它就没法查成员 / 里程碑 / 周期，
    // 但「预期更新时间」这种纯格式化的仍能做，所以这里不 early return。
    let project_key = args
        .get("project_key")
        .and_then(|v| v.as_str())
        .map(str::to_owned)
        .or_else(|| {
            args.get("task_key")
                .and_then(|v| v.as_str())
                .and_then(|s| s.rsplit_once('-').map(|(p, _)| p.to_owned()))
        })
        .filter(|s| !s.is_empty());

    fn ids(args: &serde_json::Value, keys: &[&str]) -> Vec<String> {
        let mut out = Vec::new();
        for k in keys {
            match args.get(*k) {
                Some(serde_json::Value::String(s)) => out.push(s.clone()),
                Some(serde_json::Value::Array(v)) => {
                    out.extend(v.iter().filter_map(|x| x.as_str().map(str::to_owned)))
                }
                _ => {}
            }
        }
        out
    }

    fn names_from(v: &serde_json::Value, id_key: &str, name_keys: &[&str]) -> HashMap<String, String> {
        let data = v.get("data").unwrap_or(v);
        let items = data
            .get("items")
            .and_then(|i| i.as_array())
            .or_else(|| data.as_array());
        items
            .into_iter()
            .flatten()
            .filter_map(|it| {
                let id = it.get(id_key)?.as_str()?.to_owned();
                let name = name_keys
                    .iter()
                    .find_map(|k| it.get(*k)?.as_str().filter(|s| !s.is_empty()).map(str::to_owned))?;
                Some((id, name))
            })
            .collect()
    }

    let mut names: HashMap<String, String> = HashMap::new();
    if let Some(project_key) = project_key.as_deref()
        && let Ok(cfg) = crate::config::Config::load_or_default(&crate::config::default_config_path())
    {
        let groups: [(&[&str], &str, &str, &[&str]); 4] = [
        (
            &["assignee_id", "reviewer_id", "user_id", "member_id", "owner_user_id"],
            "members",
            "user_id",
            &["display_name", "account"],
        ),
        (&["milestone_id"], "milestones", "id", &["name"]),
        (&["period_id", "period_ids"], "periods", "id", &["name"]),
        (&["status_id", "from_status_id", "to_status_id"], "statuses", "id", &["name"]),
    ];
    for (keys, path, id_key, name_keys) in groups {
        if ids(args, keys).is_empty() {
            continue;
        }
        let segments = ["api", "v1", "projects", project_key, path];
        let got = tokio::time::timeout(
            Duration::from_secs(3),
            crate::ui::backend_call(
                &cfg,
                Some(conn),
                reqwest::Method::GET,
                &segments,
                &[("page_size", "100")],
            ),
        )
        .await
        .ok()
        .and_then(|r| r.ok());
        if let Some(v) = got {
            names.extend(names_from(&v, id_key, name_keys));
        }
        }
    }

    for field in fields.iter_mut() {
        let Some(obj) = field.as_object_mut() else { continue };
        let Some(raw) = obj.get("value").and_then(|v| v.as_str()) else { continue };
        // 数组在 write_preview 里被拼成「A、B」，逐段查。
        let replaced = raw
            .split('、')
            .map(|part| names.get(part).map(String::as_str).unwrap_or(part))
            .collect::<Vec<_>>()
            .join("、");
        if replaced != raw {
            obj.insert("raw".to_owned(), serde_json::json!(raw));
            obj.insert("value".to_owned(), serde_json::json!(replaced));
        } else if let Ok(ts) = chrono::DateTime::parse_from_rfc3339(raw) {
            // 预期更新时间这类乐观锁字段是 ISO 串，给个人能读的时间，原文留 raw。
            obj.insert("raw".to_owned(), serde_json::json!(raw));
            // 后端给的是 UTC 的 RFC3339；给人看要落到本地时区，否则差 8 小时。
            obj.insert(
                "value".to_owned(),
                serde_json::json!(ts
                    .with_timezone(&chrono::Local)
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string()),
            );
        }
    }
}

/// 门阀卡标题里补上「到底操作的是谁」（2026-11-24 用户：截图里只有「任务 · 删除」，
/// 不点「查看」根本不知道删哪张）。只读一次、3 秒超时，取不到就退回原来的泛称标题。
///
/// 优先用参数里的 id 反查真名（task_key → 任务标题，wiki_id → 文档标题）；
/// 新建类工具本来就把名字放在参数里，直接用，不必等它落库。
/// 卡上那一行不能太长：压成一行、24 字封顶。
fn short_entity_name(s: &str) -> String {
    let flat = s.replace('\n', " ").split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > 24 {
        format!("{}…", flat.chars().take(24).collect::<String>())
    } else {
        flat
    }
}

/// 后端统一包在 `data` 里；任务 / 项目用 `title` / `name`，Wiki 详情是摊平的 `view`。
fn entity_name_of(v: &serde_json::Value) -> Option<String> {
    let d = v.get("data").unwrap_or(v);
    for key in ["title", "name"] {
        if let Some(s) = d.get(key).and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
            return Some(short_entity_name(s));
        }
    }
    d.get("view")
        .and_then(|v| v.get("title"))
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .map(short_entity_name)
}

async fn resolve_entity_name(tool: &str, args: &serde_json::Value, conn: &str) -> Option<String> {
    async fn fetch(cfg: &crate::config::Config, conn: &str, segments: &[&str]) -> Option<String> {
        let got = tokio::time::timeout(
            Duration::from_secs(3),
            crate::ui::backend_call(
                cfg,
                Some(conn),
                reqwest::Method::GET,
                segments,
                &[],
            ),
        )
        .await
        .ok()?
        .ok()?;
        entity_name_of(&got)
    }

    let Ok(cfg) = crate::config::Config::load_or_default(&crate::config::default_config_path())
    else {
        return None;
    };

    if let Some(k) = args
        .get("task_key")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        && let Some(name) = fetch(&cfg, conn, &["api", "v1", "tasks", k]).await
    {
        return Some(format!("{k} {name}"));
    }
    if let Some(id) = args
        .get("wiki_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        && let Some(name) = fetch(&cfg, conn, &["api", "v1", "wikis", id]).await
    {
        return Some(name);
    }
    // 新建：名字就在参数里，查盘上反而查不到。
    if tool.starts_with("create_task") || tool == "create_subtask" {
        if let Some(s) = args.get("title").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            return Some(short_entity_name(s));
        }
        if let Some(s) = args
            .get("tasks")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .and_then(|x| x.get("title"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            return Some(short_entity_name(s));
        }
        if let Some(s) = args
            .get("title_prefix")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            return Some(short_entity_name(s));
        }
    }
    if tool.starts_with("wiki_create") && let Some(s) = args.get("title").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
        return Some(short_entity_name(s));
    }
    if let Some(pk) = args
        .get("project_key")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        && let Some(name) = fetch(&cfg, conn, &["api", "v1", "projects", pk]).await
    {
        return Some(name);
    }
    args.get("name")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(short_entity_name)
}

// ⚠️ 曾经的「没有工具」兜底（NO_TOOLS_NOTE）**已删除**：`read_skill` / `write_memory`
//    无条件注册（技能与记忆不依赖工作目录）⇒「一个工具都没有」自 2026-10-18 起不再可达。

/// 算一条 MCP server 最终要注的环境变量 —— **纯逻辑，可单测**。
///
/// 规则：配置 `env` 照抄，**除了** `PROJECTY_API_KEY` / `PROJECTY_API_URL` —— 这两个是
/// 「以什么身份操作Projecty」，**强制取 `identity`（跟连接走）**，配置里写的被忽略（配置是全局一份，
/// 写身份会让多连接串号，见 `AgentIdentity`）。
pub(super) fn mcp_env(spec: &McpServerSettings, identity: &AgentIdentity) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for (k, v) in &spec.env {
        if k == "PROJECTY_API_KEY" || k == "PROJECTY_API_URL" {
            continue; // 配置里的身份字段被忽略，由 identity 统一注入（见下）。
        }
        out.push((k.clone(), v.clone()));
    }
    // 没有身份（「本机」作用域）⇒ 一个身份变量都不注：注空的等于让 server 用空 Key
    // 去撞后端，拿到的是 401 而不是「没连Projecty」。用户自配的其他 env 照旧保留。
    if identity.api_key.trim().is_empty() {
        return out;
    }
    out.push((
        "PROJECTY_API_KEY".to_owned(),
        identity.api_key.trim().to_owned(),
    ));
    out.push(("PROJECTY_API_URL".to_owned(), identity.api_url.clone()));
    out
}

/// 连上一条 MCP server，把它的工具包成 Rig 的 `DynamicTool`，并取回它自己报的使用说明。
///
/// 成功返回 `(这条的工具集, 拼好的使用说明段, 连接把手)`；把手得由调用方持有到 agent loop
/// 结束（见 `McpHandle`）。⚠️ **失败就报错，由调用方决定跳过**—— 一条连不上不该拖垮整轮（别的 server 可能好好的）。
///
/// 「使用说明」= 协议 `initialize` 响应里的 `instructions`（各家 server 写「怎么用我」的正道，
/// Projecty这条就是那 10 条铁律）。⚠️ **rig-rmcp 只搬工具，不读这个字段**，所以这里自己从握手信息里取。
/// server 没写 ⇒ 空串，一段都不拼。
///
/// ⚠️ **身份永远跟连接走**：见 `mcp_env`。
///
/// `ingest` 是「本机工具调用上报」的入口（`PROJECTY_AGENTD_*` 那几个变量，含一个专用 token）。
/// 它只能给**Projecty自己**那条 stdio 子进程（判据见 `is_projecty_server`）—— 第三方 server 拿到它
/// 就能往用户界面的「动态」里写东西。传空切片 = 不上报。HTTP 那条传输没有子进程，本来也注不进去。
pub(super) async fn connect_mcp_server(
    spec: &McpServerSettings,
    identity: &AgentIdentity,
    cwd: Option<&Path>,
    ingest: &[(String, String)],
    // gate: 拆需求浮层挂起要用的执行现场；测试连桩 server 时传 `None`（不挂起）。
    gate: Option<crate::assistant::local::ToolCtx>,
) -> Result<(Vec<rig::tool::DynamicTool>, String, McpHandle)> {
    let label = spec
        .name
        .as_deref()
        .or(spec.command.as_deref())
        .or(spec.url.as_deref())
        .unwrap_or("?")
        .to_owned();

    // 按传输类型分支：填了 url 走 HTTP，否则走 stdio（command）。
    let service = if let Some(url) = spec.url.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
        let mut config = StreamableHttpClientTransportConfig::with_uri(url);
        // 请求头（认证等）：逐条转成 HeaderName/HeaderValue，非法的跳过 + 记日志。
        if !spec.headers.is_empty() {
            let mut hs = std::collections::HashMap::new();
            for (k, v) in &spec.headers {
                match (
                    http::HeaderName::from_bytes(k.as_bytes()),
                    http::HeaderValue::from_str(v),
                ) {
                    (Ok(name), Ok(val)) => {
                        hs.insert(name, val);
                    }
                    _ => {
                        tracing::warn!(server = %label, header = %k, "MCP server 请求头名字或值非法，跳过")
                    }
                }
            }
            config = config.custom_headers(hs);
        }
        let client = reqwest::Client::new();
        let transport = StreamableHttpClientTransport::with_client(client, config);
        rmcp::serve_client((), transport)
            .await
            .with_context(|| format!("跟 MCP server「{label}」（{url}）握手失败"))?
    } else if let Some(command) = spec
        .command
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
    {
        let mut cmd = crate::spawn::tok_cmd(command);
        cmd.args(&spec.args);
        // ⚠️ 子进程的 cwd = **本次会话的工作目录**。
        //    OfficeCLI 这类工具收到的是模型给的相对路径（`docs/模板.docx`），不设 cwd
        //    就落在 agentd 自己的目录里 ⇒ 报 `File not found: /…/agentd/模板.docx`。
        //    跟 `local::tools` 锚在 workdir 是同一个理由：没有根就无从划边界。
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        // 配置里若写了身份两个键，提醒一句「它被忽略了」（identity 强制覆盖）。
        for k in spec.env.keys() {
            if k == "PROJECTY_API_KEY" || k == "PROJECTY_API_URL" {
                tracing::warn!(server = %label, key = %k, "MCP server 配置里的身份字段被忽略 —— 身份跟着当前连接走，不写进配置");
            }
        }
        for (k, v) in mcp_env(spec, identity) {
            cmd.env(k, v);
        }
        // 上报入口单独一层：只有Projecty这条会拿到（调用方按 `is_projecty_server` 过滤）。
        // 有了它，适配器每次工具调用的 start/end 才会 POST 回本机 ⇒ 界面「动态」才有点东西。
        for (k, v) in ingest {
            cmd.env(k, v);
        }
        // 可执行文件根本不在盘上 ⇒ 别只把操作系统那句「找不到指定的文件」甩给用户。
        // 这一条判据认的是**我们自己的**适配器，那就直接说去哪儿装（2026-11-07 Windows 实测：
        // 插件没装上时，轮次顶上只有 `系统找不到指定的文件。（os error 2）`，看不出该点哪里）。
        if is_projecty_server(spec)
            && is_explicit_path(command)
            && !std::path::Path::new(command).exists()
        {
            anyhow::bail!(
                "MCP 插件还没装在这台机器上（{command} 不存在）—— 打开 设置 → MCP 插件 → 安装，\
                 装完再发这一轮"
            );
        }
        let transport = TokioChildProcess::new(cmd)
            .with_context(|| format!("起不了 MCP server「{label}」（{command}）"))?;
        rmcp::serve_client((), transport)
            .await
            .with_context(|| format!("跟 MCP server「{label}」握手失败"))?
    } else {
        anyhow::bail!("MCP server「{label}」既没填 command（stdio）也没填 url（HTTP）—— 二选一");
    };

    let tools = service
        .peer()
        .list_all_tools()
        .await
        .with_context(|| format!("拉 MCP server「{label}」的工具列表失败"))?;
    let peer = service.peer().clone();
    let dynamic: Vec<rig::tool::DynamicTool> = tools
        .into_iter()
        .map(|t| capped_mcp_tool(t, &peer, gate.clone()))
        .collect::<Result<Vec<_>>>()
        .with_context(|| format!("MCP server「{label}」有个工具没名字"))?;
    // 握手信息里那条使用说明（见函数头：rig-rmcp 不读，自己取）。
    let notes = peer
        .peer_info()
        .and_then(|info| info.instructions.clone())
        .map(|text| mcp_instructions_text(&label, &text))
        .unwrap_or_default();
    tracing::info!(
        server = %label,
        tools = dynamic.len(),
        instructions = !notes.is_empty(),
        "内置助手连上 MCP server"
    );
    Ok((dynamic, notes, service))
}

/// 把一条 MCP 工具包成 Rig 的 `DynamicTool`，**返回值进模型之前先裁一次**（见 [`cap_mcp_result`]）。
///
/// 为什么不直接用 `rig_rmcp` 自带的那个转换：它在库里，中间插不进钩子。这里走的是同样
/// 四步 —— 发请求、把结果翻成模型可见内容、把原始结果挂到 context、绑 transport 存活探针 ——
/// 只多裁一道。改动时对照 `rig_rmcp` 的 `impl TryFrom<McpTool> for DynamicTool`。
pub(super) fn capped_mcp_tool(
    def: rmcp::model::Tool,
    peer: &rmcp::service::ServerSink,
    gate: Option<crate::assistant::local::ToolCtx>,
) -> Result<rig::tool::DynamicTool> {
    let name = def.name.to_string();
    let tool_name = rig::message::ToolName::new(name.clone())
        .with_context(|| format!("MCP 工具「{name}」名字是空的"));
    let description = def.description.as_deref().unwrap_or("").to_string();
    let parameters = def.schema_as_json_value();
    let tool = Arc::new(rig_rmcp::McpTool::from_mcp_server(def, peer.clone()));
    let live = peer.clone();
    // 只有Projecty这条 MCP server 的 propose_decomposition 要挂起：把计划塞进浮层等人确认。
    let is_decomposition = name == "propose_decomposition" && gate.is_some();
    Ok(rig::tool::DynamicTool::new_with_context(
        tool_name?,
        description,
        parameters,
        move |context: &mut rig::tool::ToolContext, args: serde_json::Value| {
            let tool = Arc::clone(&tool);
            let meta = context.get::<rig_rmcp::McpMeta>();
            let name = name.clone();
            let gate = gate.clone();
            Box::pin(async move {
                let meta = meta?.map(|m| m.0);
                // ── 云端写权限门阀（docs/36）：**执行前**判定 ──
                // 只管Projecty自己的 server（gate.is_some()）；读工具 / allow 直接过；
                // deny 不放行；audit 挂 ask_user 式选项卡问人（群会话也能点）。
                // 无人值守下 audit 内部转 false ⇒ 这里当 deny 处理（不挂没人答的卡）。
                if let Some(ctx) = &gate {
                    use crate::assistant::approval::{self, CloudWriteDecision};
                    use crate::assistant::cloud_access::{self, Verdict};
                    // 例外按「连接 + 会话」记在 Status（内存）里：同一个会话的下一轮、下一个
                    // 工具都能看见；重启助手即忘。切档位时界面会清掉（docs/36）。
                    let session = cloud_access::session_key(
                        &ctx.conn,
                        ctx.thread_id.as_deref(),
                        &ctx.run_id,
                    );
                    let mut verdict = cloud_access::decide(&ctx.cloud_access, &name);
                    if verdict == Verdict::Audit && ctx.status.cloud_tool_allowed(&session, &name) {
                        verdict = Verdict::Allow;
                    }
                    match verdict {
                        Verdict::Allow => {}
                        Verdict::Deny => {
                            return Ok(rig::tool::ToolOutput::text(format!(
                                "云端写权限拒绝：当前会话不允许调用「{name}」写入云端（只读档）。\
                                 没有执行任何写操作，别改用别的工具绕。"
                            )));
                        }
                        Verdict::Audit => {
                            // 卡上直接写出「删的是哪张任务 / 改的是哪篇文档」，
                            // 不用点「查看」猜；取不到名字就用原来的泛称，别把卡卡住。
                            let entity = resolve_entity_name(&name, &args, &ctx.conn).await;
                            let base_title = cloud_access::tool_title(&name);
                            let title = match entity.as_deref() {
                                Some(e) => format!("{base_title}「{e}」"),
                                None => base_title,
                            };
                            let high_risk = cloud_access::is_high_risk_tool(&name);
                            // 门阀卡是给人看的：只说中文动作，不摆 MCP 工具英文名
                            // （2026-11-23 用户反馈）。工具名只留在工具调用记录里供追查。
                            let detail = if high_risk {
                                // 说这一步会发生什么，别像在给用户下禁令（用户反馈原句别扭）。
                                let target = entity
                                    .as_deref()
                                    .map(|e| format!("「{e}」"))
                                    .unwrap_or_else(|| "云端数据".to_owned());
                                match cloud_access::classify_tool(&name).map(|(_, a)| a) {
                                    Some(cloud_access::Action::Delete) => {
                                        format!("这一步会删除{target}，确认后才执行。")
                                    }
                                    _ => format!("这一步会改动{target}，确认后才执行。"),
                                }
                            } else {
                                format!("助手准备执行「{title}」，确认后才执行。")
                            };
                            // 「查看」展开的是这次调用的参数表（中文字段名），不是原始协议。
                            let mut preview = cloud_access::write_preview(&name, &title, &args);
                            resolve_preview_names(&mut preview, &args, &ctx.conn).await;
                            let decision = approval::ask_cloud_write(
                                &ctx.status,
                                &ctx.run_id,
                                &title,
                                Some(&detail),
                                ctx.im.as_deref(),
                                !high_risk,
                                Some(preview),
                            )
                            .await;
                            if !decision.allowed() {
                                // 无人值守没人会答：回执别写「等人」，否则模型会按正常对话
                                // 习惯在正文里追问（2026-11-26 用户实测）。短句直接说清
                                // 「没执行 + 继续本地的」，既不给它问人的理由也不诱导换工具。
                                let msg = if ctx.status.is_unattended(&ctx.run_id) {
                                    format!("无人值守不审批，「{name}」未执行。继续做本地的，别问人。")
                                } else {
                                    format!("「{name}」未允许、未落库。停在这，别换工具试。")
                                };
                                return Ok(rig::tool::ToolOutput::text(msg));
                            }
                            if decision == CloudWriteDecision::AllowSession {
                                ctx.status.remember_cloud_tool(&session, &name);
                            }
                        }
                    }
                }
                let result = tool.execute_mcp(args.to_string(), meta).await?;
                let failed = result.is_error == Some(true);
                let output = rig_rmcp::mcp_result_output(&result);
                rig_rmcp::preserve_mcp_result(context, result)?;
                let output = cap_mcp_result(output?);
                if failed {
                    return Err(rig::tool::ToolExecutionError::other(format!(
                        "MCP 工具「{name}」自己报了执行错误"
                    ))
                    .with_model_output(output));
                }
                // 拆需求：工具已经产出并校验了计划（不落库）。**挂住 tool result**，
                // 让人在输入框上方的浮层里看拆解图、改成员、确认；确认落库后才放行给模型。
                // 宁可模型多等一会儿，也不能让它抢在人前面说「拆好了」然后自己 create_task。
                if is_decomposition {
                    if let Some(ctx) = gate {
                        let plan = output.as_text().unwrap_or_default().to_owned();
                        let title = args
                            .get("requirement")
                            .and_then(|v| v.as_str())
                            .unwrap_or("拆需求计划");
                        let payload = serde_json::from_str::<serde_json::Value>(&plan)
                            .unwrap_or_else(|_| serde_json::json!({ "text": plan }));
                        let payload = serde_json::json!({
                            "connection": ctx.conn,
                            "result": payload,
                        });
                        match crate::assistant::approval::ask_decomposition(
                            &ctx.status,
                            &ctx.run_id,
                            title,
                            payload,
                        )
                        .await
                        {
                            crate::assistant::approval::DecompAnswer::Confirmed(answer) => {
                                // 前端在浮层里已落库；answer 是「已建 N 个任务」的回执。
                                return Ok(rig::tool::ToolOutput::text(format!(
                                    "人已确认这张拆解计划，{answer}。不要重复创建任务，接着往下做。"
                                )));
                            }
                            // ⚠️ 两种「没建」要说清楚，别混成一句「取消」（2026-11-24 用户：
                            //    「卡片出现时我没有及时处理，它自己走到了取消」）：
                            //    人没来得及看 ≠ 人拒绝了。混着说，模型就会转述成「已取消」。
                            crate::assistant::approval::DecompAnswer::Cancelled => {
                                return Ok(rig::tool::ToolOutput::text(
                                    "人取消了这张拆解计划（点了取消，或者直接插话改了主意），\
                                     没有创建任何任务。停在需求拆解这一步，别自己改用它工具去建任务。"
                                        .to_owned(),
                                ));
                            }
                            crate::assistant::approval::DecompAnswer::Interrupted => {
                                return Ok(rig::tool::ToolOutput::text(
                                    "这张拆解计划**还没等到人确认**（这一轮结束了，卡还没人看过），\
                                     没有创建任何任务。这不等于人拒绝了 —— 别说成「用户取消了」，\
                                     也别自己改用它工具去建任务；把这件事留在原地，等人回来再确认。"
                                        .to_owned(),
                                ));
                            }
                        }
                    }
                }
                // 连着建第二张任务 ⇒ 在结果里当场点它去走整体计划。
                // 光在技能文档里写「先出计划」不够：模型一口气建六张时不会去翻技能
                // （2026-11-23 用户实测两次）。这里不拦、只提醒，单张任务的流程不受影响。
                if name == "create_task" {
                    if let Some(ctx) = &gate {
                        let session = crate::assistant::cloud_access::session_key(
                            &ctx.conn,
                            ctx.thread_id.as_deref(),
                            &ctx.run_id,
                        );
                        let n = ctx.status.note_task_created(&session);
                        if n >= 2 {
                            let mut blocks = output.into_content();
                            blocks.push(rig::message::ToolResultContent::text(format!(
                                "（本轮已经连着建了 {n} 张任务。要是还有没建完的，先停手 —— 用 \
                                 propose_decomposition 把整体计划出成一张图让人确认，别再一张张往下建。）"
                            )));
                            return Ok(rig::tool::ToolOutput::content(blocks)
                                .expect("追加一段文字后仍非空"));
                        }
                    }
                }
                Ok(output)
            })
        },
    )
    .with_liveness(move || !live.is_transport_closed()))
}

/// 一条 MCP 工具返回值里**每个**文本/JSON 内容块的字节上限 —— 跟 `run_command` 输出同一个数。
///
/// ⚠️ 为什么必须在工程侧做：模型**看不见自己上下文还剩多少格**，所以「别把大 JSON 反复搬进
/// 上下文」这种话它压根执行不了。能拦的位置只有一个 —— 结果进模型那一道口。
/// 这条也不靠模型配合：谁起的 MCP server、返回什么形状都不用改。
pub(super) fn cap_mcp_result(output: rig::tool::ToolOutput) -> rig::tool::ToolOutput {
    let mut blocks = Vec::new();
    for block in output.into_content() {
        // 图片这类内容块不动它：字节大是图本身，裁了就没图可看了。
        let text = match &block {
            rig::message::ToolResultContent::Text(t) if t.native.is_none() => Some(t.text.clone()),
            rig::message::ToolResultContent::Json { value } => Some(value.to_string()),
            _ => None,
        };
        match text {
            Some(s) if s.len() > crate::history::OUTPUT_CAP => {
                blocks.push(rig::message::ToolResultContent::text(format!(
                    "{}\n（这一段的原文共 {} 字节，上面是**我们按 {} 字节上限裁过的**，\
                     不是工具没返回。还要更多就带分页或筛选参数再调一次（列表类工具一般是 \
                     `page` / `page_size`，能按日期 / 关键词筛的就带上）—— **别把这份当全部**。）",
                    crate::history::truncate_output(&s),
                    s.len(),
                    crate::history::OUTPUT_CAP
                )));
            }
            _ => blocks.push(block),
        }
    }
    // 进这里的 output 至少有一个内容块（rig 不让空），裁完是一块换一块，数量不变。
    rig::tool::ToolOutput::content(blocks).expect("MCP 返回值至少有一个内容块")
}

/// 把一条 MCP server 报的使用说明拼成系统提示里的一段。
///
/// ⚠️ 标题里明说「这条 server 自己给的、只管它自己那些工具」—— 不给出处的话，模型会
///    拿它当全局规则去覆盖别的工具的规矩。
/// `label` 是路径时只取文件名（`/Users/x/.projecty/bin/projecty-mcp` 进提示里是噪音）。
pub(super) fn mcp_instructions_text(label: &str, instructions: &str) -> String {
    let text = instructions.trim();
    if text.is_empty() {
        return String::new();
    }
    let name = label.rsplit(['/', '\\']).next().unwrap_or(label);
    format!("\n\n## 「{name}」的使用说明（这条 MCP server 自己给的，只管它自己那些工具）\n{text}")
}

/// 真正要连的 MCP server 列表 = 用户配的 + 自动注入的Projecty MCP。
///
/// 「选内置助手就有工具」是用户预期：`mcp_servers` 留空 / 没配Projecty这条，
/// 这里补上（路径走 `clients::mcp_dest()` 全仓唯一出口）。
/// ⚠️ 用户自己配了（command 含 projecty-mcp，或 name = projecty）⇒ 尊重他的，不重复加。
/// 抽成纯函数是为了能单测（真连 server 的测试会起子进程，CI 里不稳）。
pub(super) fn effective_mcp_servers(configured: &[McpServerSettings]) -> Vec<McpServerSettings> {
    effective_mcp_servers_with(configured, |p| p.exists())
}

/// 这条 MCP server 是不是 OfficeCLI（用户自己配的也算）。
///
/// 两处共用同一份判据：① 自动注入时别重复加；② 决定系统提示里要不要带 Office 的用法说明。
pub(super) fn is_office_server(sp: &McpServerSettings) -> bool {
    sp.command
        .as_deref()
        .map(str::trim)
        .is_some_and(|c| c.contains("officecli"))
        || sp.name.as_deref().is_some_and(|n| n == "office")
}

/// 这条 MCP server 是不是**Projecty自己**（自动注入的那条，或用户照这个路子自己配的）。
///
/// ⚠️ 两处共用同一份判据，而且第 ② 处是**安全边界**：
/// ① 自动注入时别重复加（`effective_mcp_servers_with`）；
/// ② 「本机工具调用上报」的入口（`PROJECTY_AGENTD_*`，里面带一个能往界面里写事件的 token）
///    **只注给这一条**（见 `build_agent`）。用户配的第三方 server、officecli 一律拿不到。
pub(super) fn is_projecty_server(sp: &McpServerSettings) -> bool {
    sp.command
        .as_deref()
        .map(str::trim)
        .is_some_and(|c| c.contains("projecty-mcp"))
        || sp.name.as_deref().is_some_and(|n| n == "projecty")
}

/// 这条 command 是不是**写明了在哪儿**的路径（而不是一个靠 PATH 去找的裸名字）。
///
/// ⚠️ 「文件在不在盘上」只能对前者问：`Path::new("sh").exists()` 是假的，可 `sh` 明明起得来
/// —— 拿它当「没装插件」会把一条正常配好的 server 判死（2026-11-07 就是这么撞掉一条单测的）。
pub(super) fn is_explicit_path(command: &str) -> bool {
    command.contains('/') || command.contains('\\')
}

/// 「本机」作用域（身份为空）去掉**自动注入**的那条 projecty。
///
/// 注进去也只会每轮在顶上留一行「MCP 没连上」，还白占工具位。
/// ⚠️ 只去自动注入的：用户自己配了 projecty（可能带自己的 env）就尊重他，不动。
pub(super) fn drop_anonymous_projecty(
    specs: &mut Vec<McpServerSettings>,
    configured: &[McpServerSettings],
    identity: &AgentIdentity,
) {
    if identity.api_key.trim().is_empty() && !configured.iter().any(is_projecty_server) {
        specs.retain(|sp| !is_projecty_server(sp));
    }
}

/// 一条 MCP server 的**即时探测结果** —— 设置页「技能·工具 → MCP」列表读它。
///
/// 跟 run 里那条 `mcp_failed` 不是一回事：那个是这一轮跑起来顺手记的失败行，
/// 这里是用户点了「重新检测」后**现连一遍**的结果，不落盘、不进任何一轮。
/// 每条在连上后拿到工具数就把 handle drop 掉 —— `RunningService` 带 DropGuard，
/// drop 即关连接（探测不该留常驻进程）。
#[derive(Debug, Clone, Serialize)]
pub struct McpProbe {
    /// 配置里那条的名字（没填就回落 command / url）。
    pub name: String,
    /// `stdio` / `http`，按配置里有没有 url 判（跟 `connect_mcp_server` 同一个口径）。
    pub transport: &'static str,
    /// 展示用的目标：stdio 是 command，HTTP 是 url。
    pub target: String,
    /// 连上为 true；连不上 false，`error` 里是原始报错。
    /// 停用的条目 ok 恒为 false、error 为空 —— 前端按 `enabled` 分支画「已停用」，不显示成失败。
    pub ok: bool,
    /// 这条在配置里是否启用（卡片 Switch 的状态）。停用的不发起连接。
    pub enabled: bool,
    /// 连上时这条 server 暴露了几个工具。
    pub tools: usize,
    /// 失败原因（原文，不二次加工 —— 报错里已经写了是哪条、起什么命令、OS 说的啥）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// 现连一遍用户配的每条 MCP server，报告通不通、几个工具 —— 「热重载」的服务端半边。
///
/// ⚠️ **不缓存、不持久**：每次调用都按传入的 specs 现连现报。配置本来就是每轮 run 重新
/// `Config::load_or_default` 的（见 `ui::run_manual`），所以用户存完配置下一次发消息就生效，
/// 这里只是让界面**当场看得见**结果，不用重启 agentd。
///
/// 每条单独加超时：一条挂住不能让整个探测请求卡死界面。身份用调用方给的那条连接
/// （第三方 server 拿不到身份也照连 —— 只有Projecty那条需要，而它不在用户配置的列表里展示）。
pub async fn probe_mcp_servers(
    specs: &[McpServerSettings],
    identity: &AgentIdentity,
    cwd: Option<&Path>,
) -> Vec<McpProbe> {
    let mut out = Vec::with_capacity(specs.len());
    for spec in specs {
        // 停用的不连：仍占一个位置（跟配置数组一一对应，前端才能按 index 编辑 / 切开关），
        // 但 ok = false、error 为空 —— 前端按 enabled 分支画「已停用」，不显示成失败。
        let label = spec
            .name
            .as_deref()
            .or(spec.command.as_deref())
            .or(spec.url.as_deref())
            .unwrap_or("?")
            .to_owned();
        let is_http = spec
            .url
            .as_deref()
            .map(str::trim)
            .is_some_and(|u| !u.is_empty());
        let transport = if is_http { "http" } else { "stdio" };
        let target = if is_http {
            spec.url.as_deref().unwrap_or("").to_owned()
        } else {
            spec.command.as_deref().unwrap_or("").to_owned()
        };
        if spec.disabled {
            out.push(McpProbe {
                name: label,
                transport,
                target,
                ok: false,
                enabled: false,
                tools: 0,
                error: None,
            });
            continue;
        }
        // 探测只测连通 + 工具数：不注入上报入口（那是 projecty 自己那条才有的特权）。
        let fut = connect_mcp_server(spec, identity, cwd, &[], None);
        match tokio::time::timeout(Duration::from_secs(12), fut).await {
            Ok(Ok((tools, _, _handle))) => {
                // `_handle` 在这里 drop ⇒ DropGuard 关掉这条连接，不留常驻进程。
                out.push(McpProbe {
                    name: label,
                    transport,
                    target,
                    ok: true,
                    enabled: !spec.disabled,
                    tools: tools.len(),
                    error: None,
                });
            }
            Ok(Err(e)) => out.push(McpProbe {
                name: label,
                transport,
                target,
                ok: false,
                enabled: !spec.disabled,
                tools: 0,
                error: Some(format!("{e:#}")),
            }),
            Err(_) => out.push(McpProbe {
                name: label,
                transport,
                target,
                ok: false,
                enabled: !spec.disabled,
                tools: 0,
                error: Some("连接超时（12 秒）".to_owned()),
            }),
        }
    }
    out
}

/// `effective_mcp_servers` 的**纯逻辑版本** —— 「那个路径在不在」由调用方给，不碰真文件系统，
/// 于是「装了 OfficeCLI / 没装」两个分支在任何机器上都能单测（照 `clients::office_dest_for`）。
pub(super) fn effective_mcp_servers_with(
    configured: &[McpServerSettings],
    office_exists: impl Fn(&std::path::Path) -> bool,
) -> Vec<McpServerSettings> {
    let mut out = configured.to_vec();
    let has_projecty_mcp = out.iter().any(is_projecty_server);
    if !has_projecty_mcp {
        out.push(McpServerSettings {
            name: Some("projecty".to_owned()),
            command: Some(crate::clients::mcp_dest().display().to_string()),
            ..Default::default()
        });
    }

    // Office 能力（OfficeCLI，Apache 2.0 的单二进制）：**在磁盘上才注入**。
    // 它跟着 agentd 打包内置（见 `office.rs`），第一次启动解压出来；没解压成功就一条都不加，
    // 免得每次建 Agent 都去连一个不存在的可执行文件、还往工具列表里塞一条永远失败的 server。
    //
    // 用户自己配了（command 含 officecli，或 name = office）⇒ 尊重他的，不重复加。
    let has_office = out.iter().any(is_office_server);
    if !has_office {
        let dest = crate::clients::office_dest();
        if office_exists(&dest) {
            out.push(McpServerSettings {
                name: Some("office".to_owned()),
                command: Some(dest.display().to_string()),
                // 裸 `officecli mcp` 就是 stdio server；`officecli mcp <客户端>` 只是把这一行
                // 写进那个客户端的配置文件（见 README 里 opencode target 的 McpLocalConfig）。
                args: vec!["mcp".to_owned()],
                ..Default::default()
            });
        }
    }
    out
}

#[cfg(test)]
mod preview_name_tests {
    use super::*;

    /// 没有 project_key / task_key 时不能查库，但 ISO 时间照样要变成人能读的格式；
    /// 原始 UUID 留着、不假装解析成功（raw 不写，悬停仍能看原值）。
    #[tokio::test]
    async fn resolve_preview_formats_timestamp_without_lookup() {
        let args = serde_json::json!({ "expected_updated_at": "2026-11-24T08:20:06.951657Z" });
        let mut preview = serde_json::json!({
            "fields": [{ "label": "预期更新时间", "value": "2026-11-24T08:20:06.951657Z" }]
        });
        resolve_preview_names(&mut preview, &args, "总裁").await;
        let f = &preview["fields"][0];
        // 给人看要落本地时区，测试不能硬编码 UTC 串（CI 时区不定）。
        let local = chrono::DateTime::parse_from_rfc3339("2026-11-24T08:20:06.951657Z")
            .expect("测试时间")
            .with_timezone(&chrono::Local)
            .format("%Y-%m-%d %H:%M:%S")
            .to_string();
        assert_eq!(f["value"], local);
        assert_eq!(f["raw"], "2026-11-24T08:20:06.951657Z");
    }

    #[test]
    fn task_key_prefix_is_the_project_key() {
        // MOYU-21 → MOYU，update_task 只传 task_key 时靠它查成员 / 里程碑 / 周期。
        let key = "MOYU-21".rsplit_once('-').map(|(p, _)| p).unwrap();
        assert_eq!(key, "MOYU");
    }

    #[test]
    fn entity_name_reads_task_project_and_wiki_shapes() {
        assert_eq!(
            entity_name_of(&serde_json::json!({ "data": { "title": "登录失败" } })).as_deref(),
            Some("登录失败")
        );
        assert_eq!(
            entity_name_of(&serde_json::json!({ "data": { "name": "木鱼" } })).as_deref(),
            Some("木鱼")
        );
        assert_eq!(
            entity_name_of(&serde_json::json!({ "data": { "view": { "title": "周会纪要" } } })).as_deref(),
            Some("周会纪要")
        );
        assert_eq!(entity_name_of(&serde_json::json!({ "data": {} })), None);
    }

    #[test]
    fn entity_name_is_single_line_and_capped() {
        assert_eq!(short_entity_name(" 一行\n两行  三行 "), "一行 两行 三行");
        let long = "一".repeat(40);
        assert_eq!(short_entity_name(&long).chars().count(), 25); // 24 字 + 省略号
    }
}
