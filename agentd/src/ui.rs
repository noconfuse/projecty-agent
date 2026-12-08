//! 本地配置界面：只监听 `127.0.0.1`，所有 `/api/*` 都要带随机 token。
//!
//! ## 界面怎么呈现：macOS 是窗口，其它平台是本地网页
//!
//! macOS 走 `gui.rs`：**自己的窗口**（tao + wry）+ 菜单栏图标，关窗口 = 最小化。
//! Linux / Windows 仍是「起本地服务 + 开浏览器」—— 关掉浏览器窗口它照样在跑（后台服务），
//! 所以要退出就用界面里那个「退出自动执行」按钮，或 `agentd --quit`。
//!
//! ⚠️ 没有引整套 Tauri：发布流程（`scripts/release.sh`）靠 zig + mingw 在**一台 Mac 上
//! 交叉编译 4 个平台**，而 Tauri 的打包（.dmg / .msi / .deb）**必须在各自平台上跑**。
//! 所以只取它的零件，而且**只在 macOS 上编**（`wry` 在 Linux 上要 webkit2gtk 系统库）。
//!
//! ⚠️ 端口上可能已经蹲着另一个 agentd（用户双击了两次）：`existing_instance` 负责唤醒它，
//! `ask_running_to_quit` 负责请它退出。
//!
//! ## 安全
//!
//! - 只 bind `127.0.0.1`，不对外。
//! - 启动时生成随机 token 写进页面；`/api/*` 由一层 middleware 统一校验
//!   `X-Projecty-Token` 头（或 `?token=`，给 EventSource / WebSocket / `<img>` 用）。
//!   跨站页面读不到我们的 HTML（同源策略），也发不出带自定义头的请求（要预检，我们不回 CORS 头），
//!   所以「你随手打开的某个网页」打不到这个运行器。
//! - `agentd.toml` 写回时保持 0600（里面有 API Key）。

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::{
    Json, Router,
    extract::{
        DefaultBodyLimit, Multipart, Query, RawQuery, Request, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{delete, get, post},
};
use futures_util::Stream;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::assistant::skills::{Skill, Tier};
use crate::clients;
use crate::config::{Config, Connection, join_url};
use crate::json;
use crate::status::{SlotFull, Status};

/// 新版 SPA(Svelte)的构建产物 —— **整个 `ui-app/build/` 由 `build.rs` 编进二进制**。
///
/// 生成的文件里是 `pub static SPA_ASSETS: &[(&str, &[u8])]`(相对路径 → 内容)。
/// 为什么不用 `include_str!(index.html)` + `ServeDir(_app)`：见 `build.rs` 头注释
/// (编译期/运行期脱节 + `CARGO_MANIFEST_DIR` 是编译机绝对路径,发布后必 404)。
///
/// ⚠️ 构建顺序:先 `cd agentd/ui-app && npm run build`,再 `cargo build`。
mod spa_assets {
    include!(concat!(env!("OUT_DIR"), "/spa_assets.rs"));
}

/// 从嵌入表里查一个文件。`path` 是相对 `build/` 的路径(不带前导 `/`)。
fn spa_asset(path: &str) -> Option<&'static [u8]> {
    spa_assets::SPA_ASSETS
        .iter()
        .find(|(p, _)| *p == path)
        .map(|(_, b)| *b)
}

/// 按扩展名给 Content-Type。SPA 产物只有这几种。
fn content_type_of(path: &str) -> &'static str {
    match path.rsplit('.').next() {
        Some("html") => "text/html; charset=utf-8",
        Some("js") | Some("mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("ico") => "image/x-icon",
        Some("map") => "application/json",
        _ => "application/octet-stream",
    }
}

/// CodeMirror（esbuild 打成的单个 IIFE，挂 `window.CM`）—— 新前端「文件」面板的编辑器
/// （`ui-app/src/lib/cm-loader.ts` 动态加载 `/vendor/codemirror.js`）。
/// 由 `frontend/codemirror-entry.js` 打包生成（见该文件头注释），别手改产物。
/// ⚠️ 源只有 `frontend/` 那一份：`agentd/src/ui/vendor/` 下只放**产物**，不留入口副本
///    （esbuild 按入口所在目录往上找 node_modules，vendor 下的副本根本打不出来）。
const VENDOR_CODEMIRROR_JS: &str = include_str!("ui/vendor/codemirror.js");

#[derive(Clone)]
pub struct UiState {
    pub config_path: PathBuf,
    pub token: Arc<String>,
    pub status: Arc<Status>,
    /// 飞书各机器人长连接的实时状态 —— `/api/im/status` 吐给机器人页轮询。
    pub im: Arc<crate::im::ImState>,
    /// mcp-adapter 上报工具调用用的专用 token（只注入 PTY 环境变量，不下发给浏览器）。
    pub ingest_token: Arc<String>,
}

pub fn router(state: UiState) -> Router {
    e2e_routes(Router::new())
        // 新版 SPA(Svelte)—— 默认界面就在 `/`(桌面窗口加载的就是它)。
        .route("/", get(page_spa))
        .route("/app", get(page_spa))
        // SPA 静态资源(`/_app/immutable/...`)。从**嵌入表**读,不走磁盘、不过 token。
        .route("/_app/{*path}", get(spa_static))
        // SvelteKit 的 favicon 引用(缺了会 404,虽然无害,但控制台难看)
        .route("/favicon.svg", get(spa_static))
        // 页签 / 收藏夹图标：和 Dock 图标同一张 logo（用户 2026-10-18）。
        .route("/favicon.png", get(favicon))
        .route("/api/config", get(get_config).put(put_config))
        .route("/api/config/open", post(open_config))
        // 删一条连接：连同它名下的会话 / 执行记录 / 定时任务 / 机器人 / 记忆一起删。
        // `usage` 是确认弹窗的数据源（要回显「删掉的是什么」）。
        .route("/api/connection", delete(delete_connection))
        .route("/api/connection/usage", get(connection_usage))
        .route("/api/memory", get(get_memory).put(put_memory).delete(delete_memory))
        .route("/api/memory/daily", get(get_daily_memory))
        .route("/api/memory/open", post(open_memory))
        .route("/api/verify", post(verify))
        .route("/api/mcp", get(mcp_status))
        .route("/api/mcp/install", post(mcp_install))
        // 技能·工具页的 MCP 服务列表：现连一遍用户配的每条 server，报告通不通 / 几个工具。
        // 不缓存 —— 前端存完配置再点它就成了「热重载」，不用重启 agentd。
        .route("/api/assistant/mcp-servers", get(assistant_mcp_servers))
        // 预览里选中段落 ⇒ OfficeCLI 的段落路径（右栏的 Office 文档 chip 用）。
        .route("/api/office/locate", post(office_locate))
        // 下载进度：设置页那两个「更新」按钮等响应期间读它，把百分比画在按钮里。
        .route("/api/update/progress", get(update_progress))
        .route("/api/clients", get(list_clients))
        // 接入前的**预演**（只读）：界面那个「确认要改这个文件」弹窗的数据源。
        .route("/api/mcp/plan", post(mcp_plan))
        .route("/api/clients/configure", post(configure_client))
        // 唤起桌面版客户端（没有命令行入口的那些）：Projecty只写配置 + 打开 App。
        .route("/api/clients/open", post(open_client))
        .route("/api/status", get(get_status))
        // 隐蔽诊断面板的数据源：只在面板打开时按秒拉。**别**并进 `/api/status`。
        .route("/api/diagnostics", get(get_diagnostics))
        .route("/api/run", post(run_manual))
        // 输入框下面那个「模型」小标读它：现在用的哪个模型、能不能读图片。
        .route("/api/assistant/model", get(assistant_model))
        // 模型弹层里那份「可选模型」名单：**服务端**去端点拉（绕开浏览器的 CORS）。
        .route("/api/assistant/models", get(assistant_models))
        // 内置助手认得的 provider 注册表（前端「选中自动填 host」吃这份）。
        .route("/api/assistant/providers", get(assistant_providers))
        // 输入框 `/` 面板 + 技能中心：当前工作目录能用的技能（扫盘结果）。
        .route("/api/skills", get(list_skills))
        // 技能中心：读一份技能包（目录）/ 读只读文件 / 安装 zip / 复制内置 / 删除。
        // ⚠️ 写操作只按 `tier + id` 在**扫盘结果**里找，绝不接受客户端传路径。
        .route("/api/skills/detail", get(skill_detail))
        .route("/api/skills/file", get(skill_file))
        .route("/api/skills/raw", get(skill_raw))
        // 弹系统原生文件框选 zip（不走 `<input type=file>`：WKWebView 那个框只认
        // 宿主 .app 的本地化声明，开发版是裸二进制 ⇒ 全英文）。
        .route("/api/skills/pick-zip", post(skill_pick_zip))
        .route("/api/skills/import-path", post(skill_import_path))
        .route(
            "/api/skills/import",
            post(skill_import).layer(DefaultBodyLimit::max(SKILL_PACKAGE_MAX)),
        )
        .route("/api/skills/delete", post(skill_delete))
        // 技能开关：按 `name` 切启用/禁用，影响系统提示、`read_skill`、`/` 面板。
        .route("/api/skills/toggle", post(skill_toggle))
        // 在 Finder 里打开技能目录 / 用默认编辑器打开 SKILL.md。
        .route("/api/skills/open", post(skill_open))
        // 「测试」按钮：批量实测选中的模型哪些真能用（结果写进 verified_models）。
        .route("/api/assistant/test-models", post(assistant_test_models))
        .route("/api/assistant/test-image-gen", post(assistant_test_image_gen))
        .route("/api/assistant/test-video-gen", post(assistant_test_video_gen))
        // 「保存时自动探测」：拿**这张表单**的 key/host 去端点拉模型名单（不落盘 ——
        // 用户在弹窗里点「确认」后才真正保存）。
        .route("/api/assistant/probe-models", post(assistant_probe_models))
        .route("/api/version", get(get_version))
        .route("/api/activate", post(activate))
        .route("/api/quit", post(quit))
        .route("/api/self-update", post(self_update))
        .route("/api/logs", get(get_logs))
        .route("/api/logs/open", post(open_log_dir))
        .route("/api/runs", get(get_run))
        .route("/api/runs/stream", get(run_stream))
        .route("/api/runs/list", get(list_runs))
        // 已结束那一轮的原始输出全文（CLI 终端静态回放按需取，不进 `/api/runs` 的载荷）。
        .route("/api/runs/output", get(get_run_output))
        // 子代理走过哪些步（右侧那一栏读盘上的那份，跑完也读它）。
        .route("/api/runs/subagent", get(get_run_subagents))
        // 子代理的逐字增量（右栏跑动中订阅；落盘那份攒批，跟不上打字机效果）。
        .route("/api/runs/subagent-stream", get(subagent_stream))
        .route("/api/runs/media", get(run_media))
        // 右栏「动态」面板：这一轮的工具调用 + 这把 Key 在Projecty侧造成的实体变更。
        .route("/api/feed", get(get_feed))
        .route("/api/feed/clear", post(clear_feed))
        // mcp-adapter 的本机上报口（专用 token，不走界面 token）。
        .route("/api/mcp/events", post(mcp_events))
        // 前置策略钩子（docs/38）：外部 MCP 客户端的云端写在这条口挂卡问人。
        // 同样用 ingest token（agentd-ingest.json 里的那把），不走界面 token。
        .route("/api/mcp/policy", post(mcp_policy))
        // 「动态」里高危变更的详情 / 排期影响（代理后端，用连接的 API Key）。
        .route("/api/pending-changes", get(pending_changes))
        .route("/api/pending-changes/{id}", get(pending_change_detail))
        .route("/api/schedule-impact", get(schedule_impact))
        .route("/api/threads", get(list_threads))
        .route("/api/threads/rename", post(rename_thread))
        .route("/api/threads/read", post(read_thread))
        .route("/api/threads/delete", post(delete_thread))
        .route("/api/threads/workdir", post(set_thread_workdir))
        // 会话内切换 agent（下一轮生效，2026-11-21 用户）：只接受内置助手 + 有 ACP 入口的客户端。
        .route("/api/threads/switch-client", post(switch_thread_client))
        // 会话级档位覆盖（思考强度 / 上下文档位，2026-11-16 用户拍板绑会话）。
        .route("/api/threads/overrides", post(set_thread_overrides))
        // 云端写权限（docs/36）：会话级三档总闸 + 实体×动作配表。跟本地权限档位独立。
        .route("/api/threads/cloud-access", get(get_thread_cloud_access).post(set_thread_cloud_access))
        // ACP 外部 agent（opencode 等）的模型清单 + 会话级模型切换（docs/32 §模型切换）。
        .route("/api/acp/models", get(acp_models))
        .route("/api/threads/acp-model", post(set_thread_acp_config))
        // 只读地看这条会话的消息链形状（链就是上下文真源），不返回任何正文。
        .route("/api/threads/session-chain", get(get_session_chain))
        // AI 想动手时的授权确认：工作台轮询带回 pending，用户点了允许/拒绝走这条。
        .route("/api/approvals/resolve", post(approval_resolve))
        // `ask_user` 的选项卡：用户点了一个选项，把选中的 label 喂回工具。
        .route("/api/ask/resolve", post(ask_resolve))
        // 助手起的常驻进程：列表随 `/api/runs` 一起回来，这里管「停掉」「删掉」和「接终端」。
        .route("/api/background/stop", post(background_stop))
        // 条幅上那个删除 icon：停掉 + 从表里摘掉（`stop` 只杀进程、记录还留 10 分钟）
        .route("/api/background/remove", post(background_remove))
        // 后台任务（真终端方式起的）接到右栏终端 tab 上。
        .route("/api/background/ws", get(background_ws))
        // 前台超时转后台的管道任务没有可接的终端 ⇒ 只读回退视图用它。
        .route("/api/background/log", get(background_log))
        .route("/api/runs/stop", post(stop_run))
        // 运行中插话：送进这一轮的收件箱，段界注入（不另起一轮）。
        .route("/api/runs/steer", post(steer_run))
        // 内置助手的「看右侧浏览器」指令：界面 2 秒一轮领活，执行完把结果投回来。
        .route("/api/browser/cmds", get(browser_cmds))
        .route("/api/browser/resolve", post(browser_resolve))
        // 全局「等你答」队列：不分当前选中的那一轮，进程里所有挂着等确认 / 等回答的条目。
        .route("/api/pending", get(pending_asks))
        .route("/api/runs/delete", post(delete_run))
        .route("/api/runs/clear", post(clear_runs))
        .route("/api/term/ws", get(term_ws))
        // 右栏那两个新面板：用户自己开的终端、以及「相对这次执行开始前改了什么」。
        .route("/api/term/open", post(term_open))
        .route("/api/term/close", post(term_close))
        // 快照口径（审阅面板 / 对话里的变更卡片）：相对这一轮开始前的快照。
        .route("/api/fs/diff", get(fs_diff))
        // 用户仓库口径（右栏「代码变更」）：git status / git diff HEAD，非仓库可初始化。
        .route("/api/git/state", get(git_state))
        .route("/api/git/init", post(git_init))
        // 用户在面板上点「提交」「推送」才走这两条 —— 都会真的动他的仓库 / 远端。
        .route("/api/git/commit", post(git_commit))
        .route("/api/git/push", post(git_push))
        .route("/vendor/{name}", get(vendor_file))
        .route("/api/open-url", post(open_url))
        // 助手内置浏览器免登录：用连接的 API Key 换一张一次性登录票据。
        .route("/api/agent-ticket", post(agent_ticket))
        // 消息通知（工作台标题栏那枚铃铛）：同样用连接的 API Key 代理后端 `/notifications`。
        .route("/api/notifications", get(notifications_list))
        .route(
            "/api/notifications/unread-count",
            get(notifications_unread_count),
        )
        .route("/api/notifications/read-all", post(notifications_read_all))
        .route("/api/my-tasks", get(my_tasks))
        // 拆需求拆解图：计划的只读校验、确认落库、以及节点成员下拉要用的项目成员。
        .route("/api/decompositions/validate", post(validate_decomposition))
        .route("/api/decompositions/confirm", post(confirm_decomposition))
        .route("/api/project-members", get(project_members))
        .route("/api/briefing", get(briefing))
        .route("/api/search", get(search_proxy))
        // 右栏「知识库」只读面板:用连接的 API Key 代理后端 wiki(列表/聚合/搜索/正文)。
        .route("/api/wikis", get(wikis_list))
        .route("/api/wikis/home", get(wikis_home))
        .route("/api/wikis/search", get(wikis_search))
        .route("/api/wikis/{id}/content", get(wiki_content))
        // wiki 正文里的附件：按连接身份代理下载 → 落进会话工作目录 → 复用
        // `/api/fs/read` 那一套预览（docx/xlsx/pptx 走 OfficeCLI 真渲染）。
        .route("/api/wiki/files/{id}/preview", get(wiki_file_preview))
        .route("/api/notifications/{id}/read", post(notifications_read))
        // 群机器人「群绑定」的两个下拉：群列表走飞书 API（收**表单值**，没保存也能拉），
        // 项目列表拿身份连接的 API Key 代理服务器 `/projects`。
        .route("/api/im/chats", post(im_chats))
        .route("/api/im/projects", get(im_projects))
        // 右侧「项目」只读面板：项目列表 + 每个项目的统计摘要（代理网页端，原样口径）
        .route("/api/projects", get(projects_overview))
        .route("/api/im/status", get(im_status))
        .route("/api/im/forget-chat", post(im_forget_chat))
        .route("/api/im/runs", get(im_runs))
        .route("/api/im/timeline", get(im_timeline))
        .route("/api/schedules", get(list_schedules).post(create_schedule))
        .route("/api/schedules/update", post(update_schedule))
        .route("/api/schedules/delete", post(delete_schedule))
        .route("/api/schedules/run", post(run_schedule))
        .route("/api/unattended", get(list_unattended))
        .route("/api/unattended/resume", post(resume_unattended))
        .route("/api/fs/pick-dir", post(pick_dir))
        // 输入框「＋」添附件：系统原生多选框 → 复制进 `.projecty/uploads/` → 回 `files`。
        .route("/api/fs/attach", post(fs_attach))
        .route("/api/fs/tree", get(fs_tree))
        .route("/api/fs/find", get(fs_find))
        .route("/api/fs/search", get(fs_search))
        .route("/api/fs/read", get(fs_read))
        .route("/api/fs/write", post(fs_write))
        .route("/api/fs/write-binary", post(fs_write_binary))
        // 右侧目录树的右键菜单（新建 / 重命名 / 删除 / 在文件管理器里显示）
        .route("/api/fs/mkdir", post(fs_mkdir))
        .route("/api/fs/create", post(fs_create))
        .route("/api/fs/rename", post(fs_rename))
        .route("/api/fs/delete", post(fs_delete))
        .route("/api/fs/reveal", post(fs_reveal))
        .route("/api/runs/rewind", post(rewind_run))
        // 这一轮改了哪些文件（对话流末尾的「本轮改动」清单）—— 走快照，覆盖所有落盘来源。
        .route("/api/runs/{id}/files", get(run_files))
        // 这一轮的完整改动（清单 + unified diff）—— 对话流「审阅」面板一次拿齐。
        .route("/api/runs/{id}/diff", get(run_diff))
        .route("/api/fs/raw", get(fs_raw))
        // 上传的 body 可能是几十 MB 的文档 —— 默认 2 MB 的上限得为这一条放宽
        // （只放宽这一条，别的地方照旧）。
        .route(
            "/api/fs/upload",
            post(fs_upload).layer(DefaultBodyLimit::max(UPLOAD_MAX)),
        )
        // 鉴权挂在**整个 Router** 上（而不是每条 route 各挂一次）：之后新加的路由不用记得
        // 写 guard，也照样被管住 —— 白名单在 `is_public` 里，那里是唯一的例外清单。
        .layer(middleware::from_fn_with_state(state.clone(), auth_mw))
        .with_state(state)
}

/// e2e 注入后台任务的口子 —— **只在 `PROJECTY_E2E=1` 时挂**（正式二进制没这条路由）。
/// 不这么干就得让 e2e 真发一条会调 `run_command` 的消息，那要整套模型桩配合，太重。
fn e2e_routes(app: Router<UiState>) -> Router<UiState> {
    if std::env::var("PROJECTY_E2E").ok().as_deref() == Some("1") {
        app.route("/api/e2e/background/spawn", post(e2e_background_spawn))
    } else {
        app
    }
}

/// 绑定监听。端口被占就退到系统随机端口 —— 运行器不该因为「7861 被占了」起不来。
///
/// ⚠️ 是**同步的 `std` 版**，故意不做成 `async`：调用方要在**主线程**上先把真实端口
///    拿到手（被占用时这里会退到随机端口），才能把正确的地址交给窗口去加载。
///    异步版必须进了 tokio 运行时才知道端口，那时候主线程已经在跑窗口事件循环了。
pub fn bind(port: u16) -> anyhow::Result<std::net::TcpListener> {
    let preferred = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    if let Ok(l) = std::net::TcpListener::bind(preferred) {
        return Ok(l);
    }
    Ok(std::net::TcpListener::bind(SocketAddr::from((
        Ipv4Addr::LOCALHOST,
        0,
    )))?)
}

/// 起界面服务。`listener` 是 `bind` 交出来的同步监听，这里换成 tokio 的再交给 axum。
pub async fn serve(listener: std::net::TcpListener, state: UiState) -> anyhow::Result<()> {
    listener.set_nonblocking(true)?;
    let listener = tokio::net::TcpListener::from_std(listener)?;
    axum::serve(listener, router(state)).await?;
    Ok(())
}

/// 端口上已经有一个 agentd 吗？
pub enum Existing {
    /// 是，而且已经请它把配置窗口弹到前面来了。
    Activated,
    /// 是，但那是**旧版**（还没有 `/api/activate` 这条路由），叫不动它。
    Outdated,
}

/// 端口上是不是**已经有一个 agentd 在跑**？
///
/// 用在「双击第二次」：第二个进程要是照常起来，两个实例会各拉一遍事件、
/// **同一条任务被两个 agent 同时改**。所以第二个进程只负责叫醒第一个，然后自己退出。
///
/// ⚠️ 为什么不直接「`bind` 一下看端口通不通」：端口被**别的**程序占着也很常见，
///    那样会把「7861 被占了」误判成「已经在跑」而拒绝启动。这里发**真实请求**去认领：
///
///   1. `POST /api/activate`（带自定义头）—— 200 就说明是新版 agentd，且窗口已经弹出来了；
///   2. 不是 200 就再看 `GET /api/version` —— 响应体里有 `projecty_version` 这个字段名，
///      就说明**是 agentd 但版本旧**（还没那条路由）；
///   3. 两个都不像 ⇒ 端口上是别的程序，跟我们无关，返回 `None` 照常启动。
///
/// 用裸 TCP 手写这两条请求（而不是引 HTTP 客户端）：只读状态码和一小段响应体，
/// 为此开一个客户端依赖不值当，也免得把 reqwest 的 `blocking` 特性拖进来。
/// 本机命令行发来的请求都带这个头。
///
/// ⚠️ `/api/activate` 与 `/api/quit` **故意不要 token**：新起的进程拿不到正在运行那个
/// 实例的随机 token。挡跨站请求改用「必须显式带一个自定义头」—— 浏览器发自定义头
/// 会先发 CORS 预检，而这里不答预检。
const LOCAL_HEADER: &str = "x-projecty-activate";

/// 唤醒已经在跑的那个实例（macOS 把窗口弹出来，其它平台打开浏览器）。
const REQ_ACTIVATE: &str = "POST /api/activate HTTP/1.1\r\n\
     Host: 127.0.0.1\r\n\
     X-Projecty-Activate: 1\r\n\
     Content-Length: 0\r\n\
     Connection: close\r\n\r\n";

/// 请已经在跑的那个实例退出。
const REQ_QUIT: &str = "POST /api/quit HTTP/1.1\r\n\
     Host: 127.0.0.1\r\n\
     X-Projecty-Activate: 1\r\n\
     Content-Length: 0\r\n\
     Connection: close\r\n\r\n";

/// 认领「端口上这个是不是 agentd」。
const REQ_VERSION: &str = "GET /api/version HTTP/1.1\r\n\
     Host: 127.0.0.1\r\n\
     Connection: close\r\n\r\n";

pub fn existing_instance(port: u16) -> Option<Existing> {
    let activate = probe(port, REQ_ACTIVATE)?;
    if activate.starts_with("HTTP/1.1 200") {
        return Some(Existing::Activated);
    }
    let version = probe(port, REQ_VERSION)?;
    version
        .contains("projecty_version")
        .then_some(Existing::Outdated)
}

/// 请端口上那个 agentd 退出（`agentd --quit`，界面里那个按钮打的是同一个端点）。
///
/// `Err` 里的理由要能**直接念给用户听**：退不掉的时候，含糊比失败更让人恼火。
pub fn ask_running_to_quit(port: u16) -> Result<(), String> {
    let Some(resp) = probe(port, REQ_QUIT) else {
        return Err(format!("127.0.0.1:{port} 上没有正在运行的Projecty Agent。"));
    };
    if resp.starts_with("HTTP/1.1 200") {
        return Ok(());
    }
    // 不是 200：要么是**旧版**（还没有 `/api/quit` 这条路由），要么端口上是别的程序。
    let version = probe(port, REQ_VERSION).unwrap_or_default();
    if version.contains("projecty_version") {
        Err("正在运行的Projecty Agent是旧版，请手动结束它或重启机器。"
            .to_owned())
    } else {
        Err(format!(
            "127.0.0.1:{port} 上跑的不是Projecty Agent，没有动它。"
        ))
    }
}

/// 往本机端口发一条请求，把响应读回来（最多 4KB）。连不上 / 超时返回 `None`。
fn probe(port: u16, request: &str) -> Option<String> {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::time::Duration;

    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut sock = TcpStream::connect_timeout(&addr, Duration::from_millis(300)).ok()?;
    let _ = sock.set_read_timeout(Some(Duration::from_millis(500)));
    sock.write_all(request.as_bytes()).ok()?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 512];
    // 我们发了 `Connection: close`，对端答完就关 ⇒ 读到 0 就是读完了。
    while buf.len() < 4096 {
        match sock.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

// ── 鉴权 ────────────────────────────────────────────────────────────
//
// **一层 middleware 管全部路由**（2026-10-29）。以前是每个 handler 自己写一句
// `guard(&state, &headers)?;`（95 处）—— 漏写一处，新端点就直接裸奔，而且不会报错。
// 现在只有两个出口：`is_public` 白名单，或者 `token_ok`。
//
// 两条取 token 的路都得认：
// · `X-Projecty-Token` 头 —— 页面里的 `fetch`；
// · `?token=` —— `EventSource` / WebSocket / `<img src>` / `<iframe src>` 设不了自定义头。

/// 天生拿不到 token 的路径。往这里加 = 「这条不鉴权」，加之前先写清楚为什么。
fn is_public(path: &str) -> bool {
    matches!(
        path,
        // 页面本身 —— token 就写在它返回的 HTML 里，挡了它就永远拿不到 token。
        "/" | "/app"
            | "/favicon.svg"
            | "/favicon.png"
            // 认领端口上是不是 agentd（`existing_instance`）/ 叫醒 / 叫退：那时还拿不到
            // **正在运行**那个实例的随机 token，改用 `LOCAL_HEADER` 挡跨站。
            | "/api/version"
            | "/api/activate"
            | "/api/quit"
            // mcp-adapter 的本机上报口：它带自己的 ingest token，不走界面 token。
            | "/api/mcp/events"
            // 前置策略钩子：同上，用 ingest token 自校验（见 mcp_policy）。
            | "/api/mcp/policy"
    ) || path.starts_with("/_app/")
        || path.starts_with("/vendor/")
}

/// 判断这次请求带的 token 对不对。**全文件只有这一处比较 token。**
///
/// `?token=` 只做原样比对：token 是启动时生成的 64 位十六进制，不会有需要解码的字符。
fn token_ok(state: &UiState, headers: &HeaderMap, query: Option<&str>) -> bool {
    let expected = state.token.as_bytes();
    if let Some(t) = headers
        .get("x-projecty-token")
        .and_then(|v| v.to_str().ok())
        && ct_eq(t.as_bytes(), expected)
    {
        return true;
    }
    query
        .and_then(|raw| raw.split('&').find_map(|kv| kv.strip_prefix("token=")))
        .is_some_and(|t| ct_eq(t.as_bytes(), expected))
}

/// 定长比较：`==` 会在第一处不同就返回，理论上能按前缀把 token 猜出来（本机威胁不大，
/// 但既然收口了，就别留个「比法也不一致」的口子）。
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// 所有路由的鉴权唯一入口 —— `router()` 末尾用 `layer` 挂上去，新加的路由自动被管。
async fn auth_mw(State(state): State<UiState>, req: Request, next: Next) -> Response {
    if is_public(req.uri().path()) || token_ok(&state, req.headers(), req.uri().query()) {
        return next.run(req).await;
    }
    (StatusCode::FORBIDDEN, "token 不对").into_response()
}

fn fail(status: StatusCode, e: impl std::fmt::Display) -> Response {
    (status, format!("{e:#}")).into_response()
}

/// 连接上没配工作目录时的人话 —— 开终端 / 代码变更两个入口以前各写一套说法。
const NO_CONN_DIR: &str = "这条连接没配工作目录，去连接配置里填一个。";

/// 按名字找连接，找不到 = 404 人话 —— 四个接口（开终端 / 代码变更 / 主动发起 / 挂回终端）
/// 同一段，以前各写一遍，其中两处还多带一个 `.cloned()`。
/// 要 owned 副本的调用点在后面自己 `.clone()`，别在这里偷偷克隆一份。
/// 按名字取一条连接（含「本机」合成作用域）—— 唯一出口见 `Config::connection_for`。
fn conn_by_name(cfg: &Config, name: &str) -> Result<crate::config::Connection, Response> {
    cfg.connection_for(name)
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, format!("连接「{name}」不存在")))
}

/// 取**一条**执行记录：读盘失败 = 500，没这条 = 404。
/// 三个接口（改动清单 / diff / 撤回）本来就是这句话，各写一份迟早打成两种说法。
fn history_run(name: &str, id: &str) -> Result<crate::status::RunRecord, Response> {
    crate::history::find(name, id)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, "这次执行已经不在了（可能刚被删掉）"))
}

/// 定时任务三个接口的「没有这条」同一句话。
const NO_SCHEDULE: &str = "没有这条定时任务";

/// 定时任务写操作的统一出口：`Ok(None)` = 没这条 → 404，`Err` = 读盘失败 → 500。
/// 删 / 立刻试跑两个接口本来各写一遍同样的三条臂。
fn schedule_op<T>(r: anyhow::Result<Option<T>>) -> Result<T, Response> {
    r.map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, NO_SCHEDULE))
}

/// 连接上配的默认工作目录（空白 = 没配）—— 目录取值链的最后一级。
/// 前面几级（会话的 / 请求带的）优先级各家不同，那是各接口的语义；但「空白算没填」走 [`crate::config::filled`]。
fn conn_dir(conn: &crate::config::Connection) -> Option<&str> {
    crate::config::filled(conn.workdir.as_deref())
}

// ── 页面 ────────────────────────────────────────────────────────────

/// 页签图标（同 `gui.rs` 内嵌的 Dock logo）。公开可读 —— 浏览器请求 favicon 不会带 token。
async fn favicon() -> Response {
    (
        [(axum::http::header::CONTENT_TYPE, "image/png")],
        &include_bytes!("../assets/app-icon.png")[..],
    )
        .into_response()
}

/// `GET /app` —— 新版 SPA(Svelte)入口。替换 `__TOKEN__` 给浏览器。
///
/// ⚠️ **必须禁缓存**(`Cache-Control: no-store`):WKWebView 会缓存这个 HTML,用户上次
///    访问时如果是 404 或占位页,下次启动会直接拿缓存,看到的是旧的 404 —— 重启 agentd
///    也没用(2026-10-19 踩到)。
async fn page_spa(State(state): State<UiState>) -> Response {
    crate::signal_config_reload();
    let Some(bytes) = spa_asset("index.html") else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            "SPA 产物里没有 index.html",
        )
            .into_response();
    };
    let html = String::from_utf8_lossy(bytes).replace("__TOKEN__", &state.token);
    (
        [
            (axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (axum::http::header::CACHE_CONTROL, "no-store"),
        ],
        html,
    )
        .into_response()
}

/// `GET /_app/{*path}` —— SPA 的 JS/CSS/字体。内容从**嵌入表**里查(不走磁盘)。
///
/// 也兼着 `/favicon.svg`(那条路由传进来的 path 是空,映射到 build 根下的 `favicon.svg`)。
async fn spa_static(axum::extract::OriginalUri(uri): axum::extract::OriginalUri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let rel = if path.is_empty() { "favicon.svg" } else { path };
    match spa_asset(rel) {
        Some(bytes) => {
            let ct = content_type_of(rel);
            (
                [
                    (axum::http::header::CONTENT_TYPE, ct),
                    // 带 hash 的产物可以长缓存(文件名一变就是新资源)
                    (
                        axum::http::header::CACHE_CONTROL,
                        if rel.starts_with("_app/immutable/") {
                            "public, max-age=31536000, immutable"
                        } else {
                            "no-cache"
                        },
                    ),
                ],
                bytes,
            )
                .into_response()
        }
        None => (StatusCode::NOT_FOUND, format!("没有这个资源：{rel}")).into_response(),
    }
}

/// `GET /vendor/{name}` —— 前端库本地副本（目前只剩 CodeMirror，新前端文件编辑器用）。
/// 白名单制，不存在的一律 404（不做任何路径拼接）。
async fn vendor_file(axum::extract::Path(name): axum::extract::Path<String>) -> Response {
    let (body, content_type) = match name.as_str() {
        "codemirror.js" => (VENDOR_CODEMIRROR_JS, "text/javascript; charset=utf-8"),
        _ => return (StatusCode::NOT_FOUND, "没有这个文件").into_response(),
    };
    ([("content-type", content_type)], body).into_response()
}

// ── 配置读写 ────────────────────────────────────────────────────────

/// `GET /api/config` 的响应。
///
/// ⚠️ 不是裸 `Config`：用户会在**外部编辑器**里直接改这个文件（设置里那个「打开配置文件」），
///    改坏了界面得能知道。所以：
///    - `config` —— 读通了才有；读不通是 `null`，界面据此**保留现场**。
///      （不能读不通就给空配置：那样用户一改坏，界面上的连接会全消失，比报错更吓人。）
///    - `error` —— 读不通的原因（语法错 / 某个连接写错）。`null` = 一切正常。
#[derive(Serialize)]
struct ConfigResp {
    config: Option<Config>,
    error: Option<String>,
    /// 工作目录当前不可用的连接（软提示，配置本身照常可读）。
    /// 目录被删 / 移走是外部状态变化，不该让整份配置和所有界面瘫掉（2026-11-23）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    workdir_problems: Vec<crate::config::WorkdirProblem>,
}

async fn get_config(State(state): State<UiState>) -> Result<Json<ConfigResp>, Response> {
    // 全新安装时文件还不存在 —— 那不是错误，给一份空配置让界面能起来。
    Ok(Json(match Config::check_or_default(&state.config_path) {
        Ok(cfg) => {
            // `with_local` 会消费 cfg，软提示必须先算出来。
            let workdir_problems = cfg.workdir_problems();
            ConfigResp {
                // 「本机」只在这一层出现（末尾一条，空 Key）—— 界面因此有稳定的本地作用域；
                // 落盘时 `put_config` 会剥掉它，配置文件里永远只有真正的身份。
                config: Some(cfg.with_local()),
                error: None,
                workdir_problems,
            }
        }
        Err(e) => ConfigResp {
            config: None,
            error: Some(format!("{e:#}")),
            workdir_problems: vec![],
        },
    }))
}

#[derive(Deserialize)]
struct MemoryQuery {
    connection: String,
    #[serde(default)]
    date: Option<String>,
}

#[derive(Deserialize)]
struct MemoryWriteReq {
    connection: String,
    #[serde(default)]
    content: String,
}

#[derive(Deserialize)]
struct MemoryOpenReq {
    #[serde(default)]
    scope: String,
    #[serde(default)]
    connection: Option<String>,
    // 只有范围 + 连接名：设置是配置界面，不绑「当前会话」，也没有「打开文件」这条路。
}

/// 当前连接的长期记忆、容量状态与每日记录索引。`connection` 只用于定位本机文件，
/// 不代理服务器；长期记忆与每日记录都不会跨连接合并。
async fn get_memory(Query(q): Query<MemoryQuery>) -> Result<Json<serde_json::Value>, Response> {
    let info = crate::assistant::memory::info(q.connection.trim())
        .await
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e.message()))?;
    serde_json::to_value(info)
        .map(Json)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))
}

async fn get_daily_memory(Query(q): Query<MemoryQuery>) -> Result<Json<serde_json::Value>, Response> {
    let date = q.date.as_deref().unwrap_or_default();
    let content = crate::assistant::memory::read_daily(q.connection.trim(), date)
        .await
        .map_err(|e| fail(StatusCode::BAD_REQUEST, e.message()))?;
    Ok(Json(serde_json::json!({ "date": date, "content": content })))
}

async fn put_memory(Json(req): Json<MemoryWriteReq>) -> Result<Json<serde_json::Value>, Response> {
    let info = crate::assistant::memory::replace_for_ui(req.connection.trim(), &req.content)
        .await
        .map_err(|e| fail(StatusCode::BAD_REQUEST, e.message()))?;
    serde_json::to_value(info)
        .map(Json)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))
}

/// 用系统默认程序打开记忆**目录**：会话记忆 → `sessions/`，连接记忆 → 连接目录。
///
/// 只开目录、不开单个文件：会话记忆一条会话一份（文件名是会话 id），设置是配置界面、
/// 没有「当前会话」这回事，逼用户先选一条会话才给看是错的设计；连接记忆更是一个连接
/// 好几份。路径由 scope + connection 在服务端算，绝不接受客户端传路径。
async fn open_memory(Json(req): Json<MemoryOpenReq>) -> Result<Json<serde_json::Value>, Response> {
    use crate::assistant::memory::MemoryScope;
    let scope = MemoryScope::parse(&req.scope)
        .map_err(|e| fail(StatusCode::BAD_REQUEST, e.message()))?;
    let conn = req.connection.as_deref().unwrap_or("").trim();
    let dir = crate::assistant::memory::ensure_dir(conn, scope)
        .await
        .map_err(|e| fail(StatusCode::BAD_REQUEST, e.message()))?;
    open_with_default(&dir);
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// 清空的是长期记忆；原始每日记录明确保留，避免「清空」顺手删掉追溯材料。
async fn delete_memory(Query(q): Query<MemoryQuery>) -> Result<Json<serde_json::Value>, Response> {
    if q.connection.trim().is_empty() {
        return Err(fail(StatusCode::BAD_REQUEST, "连接名不能是空的"));
    }
    crate::assistant::memory::clear_for_ui(q.connection.trim())
        .await
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e.message()))?;
    Ok(Json(serde_json::json!({ "ok": true, "daily_preserved": true })))
}

async fn put_config(
    State(state): State<UiState>,
    Json(mut cfg): Json<Config>,
) -> Result<Json<serde_json::Value>, Response> {
    // 界面读配置时我们补了「本机」，它整份 PUT 回来时会跟着回来 —— 先剥掉再校验 / 落盘，
    // 别让一个虚拟作用域变成用户能删能改、还会被运行器轮询的真连接。
    cfg = cfg.without_local();
    // 没配工作目录的连接 ⇒ 在默认工作区根下按连接名建一个专属目录
    // （2026-10-22 用户：新建连接不再手选目录 ——「在默认目录下给连接新建一个目录」；
    //   想跑别的目录走会话级「更改工作目录」）。
    for conn in &mut cfg.connection {
        let has = conn
            .workdir
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        if has {
            continue;
        }
        let dir = crate::projecty_dir()
            .join("workspaces")
            .join(crate::history::safe_filename(&conn.name));
        std::fs::create_dir_all(&dir).map_err(|e| {
            fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                anyhow::anyhow!("给连接「{}」建工作目录失败：{e}", conn.name),
            )
        })?;
        conn.workdir = Some(dir.to_string_lossy().into_owned());
    }
    // ── 连接改名 ────────────────────────────────────────────────────────
    // 界面「编辑连接」是**整份配置 PUT** 过来的：改个名字，后端看到的就是「老名字没了、
    // 新名字多了一个」。**绝不能当成「删一个 + 建一个」** —— 会话、执行历史都是按连接名
    // 分文件的（`threads::file_for` / `history::file_for`），定时任务的 `connection` 也是
    // 名字 ⇒ 那样改名等于这个连接下的东西全丢（2026-10-26 用户：「改连接名（其实并没有
    // 换连接），然后所有会话都消失？这个问题很大呀」）。
    // 认出来之后：机器人配置的 `connection` 就地改成新名 → 存盘 → 再把文件搬过去。
    //
    // ⚠️ 必须排在 `validate()` **之前**：`validate_connections` 会拦「机器人指了一条不存在
    //    的连接」，改完名还没来得及修就校验 ⇒ 整次保存 400，用户只会看到一句莫名其妙的
    //    「connection 不存在」。
    let old_conns = Config::check_or_default(&state.config_path)
        .map(|c| c.connection)
        .unwrap_or_default();
    let renames = detect_connection_renames(&old_conns, &cfg.connection);
    for (from, to) in &renames {
        for f in &mut cfg.feishu {
            if f.connection.trim() == from {
                f.connection = to.clone();
            }
        }
        for w in &mut cfg.wecom {
            if w.connection.trim() == from {
                w.connection = to.clone();
            }
        }
        for d in &mut cfg.dingtalk {
            if d.connection.trim() == from {
                d.connection = to.clone();
            }
        }
    }
    cfg.validate()
        .map_err(|e| fail(StatusCode::BAD_REQUEST, e))?;
    cfg.save(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    // 无人值守换了承接会话 ⇒ 整条从头来（2026-10-30 用户：额度跟会话用的模型有关，
    // 换了会话，旧会话上的暂停 / 失败计数 / 退避全都不算数）。
    // 跟「继续」走同一个 `sweep::reset` —— 两个入口，一种语义。
    for c in &cfg.connection {
        let before = old_conns
            .iter()
            .find(|o| o.name == c.name)
            .and_then(|o| crate::config::filled(o.unattended_thread.as_deref()));
        let now = crate::config::filled(c.unattended_thread.as_deref());
        if before != now {
            crate::sweep::reset(&c.name);
        }
    }
    // 文件搬家放在存盘**之后**：配置先落定，搬不动也只是「暂时看不见」，改回原名就回来
    // （见 `threads::migrate_connection` 的告警文案）。
    for (from, to) in &renames {
        let threads = crate::threads::migrate_connection(from, to);
        let history = crate::history::migrate_connection(from, to);
        let jobs = crate::schedules::rename_connection(from, to);
        let memory = crate::assistant::memory::migrate_connection(from, to);
        tracing::info!(from = %from, to = %to, threads, history, jobs, memory, "连接改名：已迁移");
    }
    // 保存即重载连接（以前靠 2 秒一次的 mtime 轮询，白等还要连带冲掉在跑的执行）。
    crate::signal_config_reload();
    tracing::info!(path = %state.config_path.display(), connections = cfg.connection.len(), "配置已保存");
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// 从「老配置 → 新配置」里认出**改名**的连接，返回 `(老名, 新名)`。
///
/// ⚠️ 界面上已经**改不了名**了（`ConnectionSetupModal` 编辑时名字输入框只读，2026-10-26
///    用户拍板：不改成 id 绑定，直接把改名这个能力去掉）。这里兜的是**手改配置文件**
///    那条路 —— 配置里有「打开配置文件」的入口，人在里面改个名字，再回界面随便保存一次
///    就会走到这里；没有它，改名还是等于这个连接下的会话 / 历史静默消失。
///
/// 界面「编辑连接」是整份配置 PUT 过来的，后端拿不到「这是改名」这个意图，只能对账：
/// ① 老名字在新配置里没了；② 同一索引上站着一个新名字（界面就是在原槽位替换）；
///    索引对不上（用户调了顺序 / 手改配置文件）就退回按 `workdir` 认 —— 目录唯一才认。
///
/// ⚠️ 只认「一对一」。一次 PUT 里同时删一个、加一个且恰好同索引，会被误认成改名 ——
///    代价是把旧会话搬到一个新名字下（还能改回来），比「改名就丢光」划算。
fn detect_connection_renames(old: &[Connection], new: &[Connection]) -> Vec<(String, String)> {
    let old_names: std::collections::HashSet<&str> = old.iter().map(|c| c.name.trim()).collect();
    let new_names: std::collections::HashSet<&str> = new.iter().map(|c| c.name.trim()).collect();
    let mut out: Vec<(String, String)> = Vec::new();
    for (i, o) in old.iter().enumerate() {
        let from = o.name.trim();
        if from.is_empty() || new_names.contains(from) {
            continue; // 没改名
        }
        // ① 原槽位（目录也得对得上；一边没填就不拦 —— 新连接还没配目录是常态）
        let mut to = new
            .get(i)
            .filter(|c| !c.name.trim().is_empty() && !old_names.contains(c.name.trim()))
            .filter(|c| {
                let a = o.workdir.as_deref().map(str::trim).unwrap_or("");
                let b = c.workdir.as_deref().map(str::trim).unwrap_or("");
                a.is_empty() || b.is_empty() || a == b
            })
            .map(|c| c.name.trim());
        // ② 同一个工作目录（新配置里必须唯一）
        if to.is_none() {
            if let Some(wd) = o
                .workdir
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let mut hits = new.iter().filter(|c| {
                    c.workdir.as_deref().map(str::trim) == Some(wd)
                        && !old_names.contains(c.name.trim())
                });
                if let Some(first) = hits.next() {
                    if hits.next().is_none() {
                        to = Some(first.name.trim());
                    }
                }
            }
        }
        if let Some(to) = to {
            out.push((from.to_owned(), to.to_owned()));
        }
    }
    out
}

/// `GET /api/connection/usage?name=…` —— 删一条连接**之前**，确认弹窗要回显的连带项。
///
/// 只读：数的是「这条连接名下有什么」，不碰任何文件。
#[derive(Deserialize)]
struct ConnNameQuery {
    name: String,
}

async fn connection_usage(
    State(state): State<UiState>,
    Query(q): Query<ConnNameQuery>,
) -> Result<Json<serde_json::Value>, Response> {
    let cfg = Config::check_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let name = q.name.trim().to_owned();
    if !cfg.connection.iter().any(|c| c.name.trim() == name) {
        return Err(fail(
            StatusCode::NOT_FOUND,
            anyhow::anyhow!("没有叫「{name}」的连接"),
        ));
    }
    let jobs = crate::schedules::load();
    let threads = visible_threads(&name, &jobs);
    let jobs_n = jobs.iter().filter(|j| j.connection == name).count();
    let bots = bots_of(&cfg, &name);
    let running = state.status.running_thread_ids(&name).len();
    Ok(Json(serde_json::json!({
        "threads": threads,
        "jobs": jobs_n,
        "bots": bots,
        "running": running,
    })))
}

/// 这条连接名下「人看得见」的会话数：定时任务 / 群机器人派生出来的专属会话各有自己的
/// 入口（已经在 jobs / bots 里各算过一次了）—— 跟 `list_threads` 同一套判据。
fn visible_threads(conn: &str, jobs: &[crate::schedules::Job]) -> usize {
    let own: std::collections::HashSet<String> = jobs
        .iter()
        .filter(|j| j.connection == conn)
        .map(|j| j.thread_id.trim().to_owned())
        .filter(|t| !t.is_empty())
        .collect();
    crate::threads::load(conn)
        .iter()
        .filter(|t| !crate::threads::is_automation_thread(&t.id, &own))
        .count()
}

/// 绑在这条连接上的机器人有几个（三家平台加一起）。
fn bots_of(cfg: &Config, name: &str) -> usize {
    cfg.feishu
        .iter()
        .filter(|b| b.connection.trim() == name)
        .count()
        + cfg
            .wecom
            .iter()
            .filter(|b| b.connection.trim() == name)
            .count()
        + cfg
            .dingtalk
            .iter()
            .filter(|b| b.connection.trim() == name)
            .count()
}

/// `DELETE /api/connection?name=…` —— 删掉一条连接，连同它名下的一切。
///
/// 删除必须**整份收干净**，不能只从配置里抹掉那一行：
/// - 会话文件 / 执行记录 / 记忆都是按连接名分文件的 ⇒ 留着就是孤儿，同名重建会把旧的
///   东西「捡回来」；
/// - 定时任务的 `connection` 是名字 ⇒ 留着就是永远报「连接已不存在」的死任务；
/// - 机器人绑在连接上 ⇒ 不一起删，`validate` 会拦「连接不存在」，整次删除根本存不下去。
///
/// **工作目录不动**：那里面是用户自己的文件（跟删会话同一个口径：「磁盘上的文件不受影响」）。
///
/// 还在跑就拒绝（409）：配置重载会掐断执行，那一刻收尾写盘会在这条已删除的连接名下
/// 重建一份历史 —— 先停下再删，不留半条命。
async fn delete_connection(
    State(state): State<UiState>,
    Query(q): Query<ConnNameQuery>,
) -> Result<Json<serde_json::Value>, Response> {
    let name = q.name.trim().to_owned();
    if name.is_empty() {
        return Err(fail(StatusCode::BAD_REQUEST, anyhow::anyhow!("缺少连接名")));
    }
    if name == crate::config::LOCAL_CONN {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            anyhow::anyhow!("「本机」不是一个能删的连接"),
        ));
    }
    let running = state.status.running_thread_ids(&name).len();
    if running > 0 {
        return Err(fail(
            StatusCode::CONFLICT,
            anyhow::anyhow!("「{name}」还有 {running} 个任务在执行，先停下再删"),
        ));
    }

    let mut cfg = Config::check_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let before = cfg.connection.len();
    cfg.connection.retain(|c| c.name.trim() != name);
    if cfg.connection.len() == before {
        return Err(fail(
            StatusCode::NOT_FOUND,
            anyhow::anyhow!("没有叫「{name}」的连接"),
        ));
    }
    let bots = bots_of(&cfg, &name);
    cfg.feishu.retain(|b| b.connection.trim() != name);
    cfg.wecom.retain(|b| b.connection.trim() != name);
    cfg.dingtalk.retain(|b| b.connection.trim() != name);
    cfg.validate()
        .map_err(|e| fail(StatusCode::BAD_REQUEST, e))?;
    cfg.save(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    // 配置先落定，再清文件 —— 跟改名同一个顺序：清不动只是留下看不见的残留，配置不能回滚。
    // 会话数按删之前的盘面算（跟 `usage` 同一份判据），清了文件就数不出来了。
    let threads = visible_threads(&name, &crate::schedules::load());
    let jobs = crate::schedules::delete_connection(&name);
    crate::threads::delete_connection(&name);
    if let Err(e) = crate::history::clear(&name) {
        tracing::warn!(connection = %name, error = %format!("{e:#}"), "删除连接：执行记录删不掉");
    }
    crate::assistant::memory::delete_connection(&name);
    state.status.clear_feed(&name);
    state.status.forget_finished(&name);
    crate::signal_config_reload();
    tracing::info!(connection = %name, threads, jobs, bots, "删除连接：已完成");
    Ok(Json(serde_json::json!({
        "ok": true,
        "threads": threads,
        "jobs": jobs,
        "bots": bots,
    })))
}

/// `POST /api/config/open` —— 用**系统默认程序**打开配置文件（设置弹窗里那个按钮）。
///
/// ⚠️⚠️ 打开的路径是**写死的** `state.config_path`，**不接受任何入参**。
///    这个接口只靠「本地界面拿着随机 token」保护 —— 一旦收路径，就等于把
///    「用系统默认程序打开任意文件」暴露出去，绝不能长成那样。
///
/// 文件还不存在就先落一份带注释的模板：不然 `open` 会**静默失败**，用户点了没反应。
async fn open_config(State(state): State<UiState>) -> Result<Json<serde_json::Value>, Response> {
    if !state.config_path.exists() {
        Config::write_template(&state.config_path)
            .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        tracing::info!(path = %state.config_path.display(), "配置文件不存在，已落一份模板");
    }
    open_path(&state.config_path.to_string_lossy());
    tracing::info!(path = %state.config_path.display(), "用户要求打开配置文件");
    Ok(Json(serde_json::json!({ "ok": true })))
}

// ── 「跳到实体页」 ──────────────────────────────────────────────────

/// 允许打开的**路径**前缀 —— 白名单，不是黑名单：只有前端这几个实体页 / 公开手册才让开。
const ENTITY_PATH_PREFIXES: &[&str] = &[
    "/tasks/",
    "/projects/",
    "/wiki/",
    "/departments/",
    "/manual/",
];

/// 从 URL 里取路径部分：`http://h:1/a/b?x=1` → `/a/b?x=1`；没有路径段 → `/`。
///
/// ⚠️ 手撕而不用 url crate：这里只需要「第一个 `/` 是不是紧跟主机名」，引一个解析库
///    反而是给一个安全判据引入一堆边界语义（userinfo、IPv6 字面量、协议相对写法…）。
///    真正的防线是「必须落在我们自己配的地址下」，见 [`entity_url_allowed`]。
fn url_path(url: &str) -> &str {
    match url.find("://") {
        Some(i) => match url[i + 3..].find('/') {
            Some(j) => &url[i + 3 + j..],
            None => "/",
        },
        None => url,
    }
}

/// `url` 是不是落在 `base` 下（要求紧跟一个 `/`，免得 `http://a.com.evil` 蹭过 `http://a.com`）。
fn under_base(url: &str, base: &str) -> bool {
    let b = base.trim_end_matches('/');
    url.len() > b.len() && url.starts_with(b) && url.as_bytes()[b.len()] == b'/'
}

/// 「点卡片跳到实体页」允许打开的地址清单：顶层 `web_url`（填了才算）、顶层 `api_url`，
/// 以及每个连接解析出来的后端地址。去重后返回。
fn allowed_bases(cfg: &Config) -> Vec<String> {
    fn push(out: &mut Vec<String>, v: &str) {
        let v = v.trim().trim_end_matches('/').to_owned();
        if !v.is_empty() && !out.contains(&v) {
            out.push(v);
        }
    }
    let mut out: Vec<String> = Vec::new();
    if let Some(w) = cfg.web_url.as_deref() {
        push(&mut out, w);
    }
    push(&mut out, &cfg.api_url);
    for c in &cfg.connection {
        push(&mut out, crate::config::resolve_api_url(c, &cfg.api_url));
    }
    out
}

/// 这个链接能不能用系统默认方式打开？两条**都**要满足：
/// ① 落在 [`allowed_bases`] 里某个地址下；② 路径是实体页那几个前缀之一。
///
/// ⚠️⚠️ 为什么非要有这个函数：`/api/open-url` 天然等于「用系统默认程序打开任意网址」。
///    这个界面只靠「本地随机 token」保护，不设限就等于把一个「打开任意链接」的原语
///    白送给任何能碰到这个端口的本机进程。判据必须是**白名单**。
fn entity_url_allowed(bases: &[String], url: &str) -> bool {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return false;
    }
    let path = url_path(url);
    if !ENTITY_PATH_PREFIXES.iter().any(|p| path.starts_with(p)) {
        return false;
    }
    bases.iter().any(|b| under_base(url, b))
}

/// 是不是**本机**上的地址（`localhost` / `127.0.0.1` / `0.0.0.0` / `[::1]`）。
///
/// 只给 `/api/open-url` 放行这一种：内置浏览器里预览的本地服务，想改用系统浏览器
/// 打开时得走得通。别的一概还走 [`entity_url_allowed`] 那条实体页白名单。
fn is_local_url(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
    else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let host = match authority.rsplit_once(':') {
        Some((h, _)) => h,
        None => authority,
    };
    matches!(
        host.to_ascii_lowercase().as_str(),
        "localhost" | "127.0.0.1" | "0.0.0.0" | "[::1]" | "::1"
    )
}

#[derive(Deserialize)]
struct OpenUrlReq {
    url: String,
}

/// `POST /api/open-url` —— 用**系统默认方式**打开一个实体页（执行流程图里点卡片）。
///
/// ⚠️ 和 `/api/config/open` 的区别：那个「什么都不收」（路径写死），这个**必须收**入参
///    （要开的是哪个实体只有界面知道）⇒ 靠 [`entity_url_allowed`] 白名单兜住。
async fn open_url(
    State(state): State<UiState>,
    Json(req): Json<OpenUrlReq>,
) -> Result<Json<serde_json::Value>, Response> {
    let url = req.url.trim();
    // 配置读不通（手改坏了）时退到「只有内置默认地址」这一条 —— 宁可拒，不可放宽。
    let bases = match Config::check_or_default(&state.config_path) {
        Ok(cfg) => allowed_bases(&cfg),
        Err(_) => vec![
            crate::config::DEFAULT_API_URL
                .trim_end_matches('/')
                .to_owned(),
        ],
    };
    if !entity_url_allowed(&bases, url) && !is_local_url(url) {
        tracing::warn!(url = %url, "拒绝打开：不在允许的实体页地址范围内");
        return Err(fail(StatusCode::FORBIDDEN, "这个链接不在允许打开的范围内"));
    }
    open_path(url);
    tracing::info!(url = %url, "用户要求打开实体页");
    Ok(Json(serde_json::json!({ "ok": true })))
}

// ── 右栏终端（用户自己开的 shell）──────────────────────────────────

#[derive(Deserialize)]
struct TermOpenReq {
    connection: String,
    /// 任务级目录（前端传当前会话生效的目录）。空 = 回落连接的默认目录。
    #[serde(default)]
    workdir: Option<String>,
}

/// `POST /api/term/open` —— 在连接的工作目录里开一个**独立** shell。
///
/// ⚠️ 跟左栏那个终端不是一回事：左栏是「这次执行自己的 PTY」（外部 CLI 会话），
///    这里是你自己开的，用来在同一个目录里敲命令看现场。
async fn term_open(
    State(state): State<UiState>,
    Json(req): Json<TermOpenReq>,
) -> Result<Json<serde_json::Value>, Response> {
    let cfg = Config::check_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::BAD_REQUEST, &format!("配置读不通：{e}")))?;
    let conn = conn_by_name(&cfg, &req.connection)?;
    // 目录两级取值：会话生效目录（前端带过来的 `workdir`）优先，回落连接默认目录。
    let dir = match crate::config::filled(req.workdir.as_deref()) {
        Some(d) => fs_root(d)?,
        None => {
            PathBuf::from(conn_dir(&conn).ok_or_else(|| fail(StatusCode::BAD_REQUEST, NO_CONN_DIR))?)
        }
    };
    // `$SHELL` 指向的文件真存在才用；否则退回 `/bin/sh`（GUI 进程的 env 有时是残缺的）。
    let shell = std::env::var("SHELL")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && std::path::Path::new(s).is_file())
        .unwrap_or_else(|| "/bin/sh".to_owned());
    let id = format!("term-{}", uuid::Uuid::now_v7());
    state
        .status
        .pty
        .spawn(&id, &shell, &[], Some(&dir), &[], 100, 28)
        .map_err(|e| {
            fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("开不了终端：{e:#}"),
            )
        })?;
    tracing::info!(connection = %conn.name, dir = %dir.display(), "开了右栏终端");
    Ok(Json(serde_json::json!({ "id": id })))
}

#[derive(Deserialize)]
struct TermIdReq {
    id: String,
}

/// `POST /api/term/close` —— 关掉右栏那个终端（关 tab / 换连接时）。
async fn term_close(
    State(state): State<UiState>,
    Json(req): Json<TermIdReq>,
) -> Result<Json<serde_json::Value>, Response> {
    state.status.pty.remove(&req.id);
    Ok(Json(serde_json::json!({ "ok": true })))
}

// ── 代码变更（相对这次执行开始前的快照）────────────────────────────

#[derive(Deserialize)]
struct DiffQuery {
    connection: String,
    /// 对比哪棵快照树。**留空 / 不传** = 相对最早的快照（整个会话的所有变更，
    /// `patch_since_beginning`）—— 2026-10-18 前端改成「整个会话」后默认就不带它了；
    /// 带 `tree` 才只看单轮。⚠️ 必须带 `#[serde(default)]`：Query 反序列化对
    /// `Option`/`default` 之外的缺字段会直接 400（实测报 `missing field 'tree'`）。
    #[serde(default)]
    tree: String,
    /// 任务级目录（前端传当前会话生效的目录）。空 = 回落连接的默认目录。
    #[serde(default)]
    dir: String,
}

/// `GET /api/fs/diff?connection=…&tree=…` —— 这条会话相对「开始前的快照」改了什么。
///
/// 复用快照那套（`crate::snapshot::patch`）：工作目录不一定是个 git 仓库，
/// 我们自己那份临时 git 目录才是唯一可靠的对拍基准。
///
/// ⚠️ `tree` **留空** ⇒ 相对**最早**的快照（`patch_since_beginning`），即「整个会话从
///    第一次跑 agent 起的所有变更」—— 右栏「代码变更」要的就是这个（2026-10-18 用户：
///    「右侧的代码变更是整个目录仓库的所有变更」）。带 `tree` 才只看「这一轮」。
async fn fs_diff(
    State(state): State<UiState>,
    Query(q): Query<DiffQuery>,
) -> Result<Json<serde_json::Value>, Response> {
    let dir = resolve_workdir(&state, &q.connection, &q.dir)?;
    let tree = q.tree.trim().to_owned();
    let text = if tree.is_empty() {
        // 整个会话的变更：基准 = 最早的快照。
        tokio::task::spawn_blocking(move || crate::snapshot::patch_since_beginning(&dir))
            .await
            .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?
            .map_err(|e| fail(StatusCode::BAD_REQUEST, e))?
    } else {
        // 这一轮的变更：基准 = 这一轮开始前的快照（`/api/fs/diff` 只有前端手传的
        // tree，没有「结束时」那棵 ⇒ 单树口径，右边界是当前工作区）。
        tokio::task::spawn_blocking(move || crate::snapshot::patch(&dir, &tree, None))
            .await
            .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?
            .map_err(|e| fail(StatusCode::BAD_REQUEST, e))?
    };
    Ok(Json(serde_json::json!({ "diff": text })))
}

/// 会话生效目录 → 绝对路径。前端带 `dir` 就用它，否则回落连接的默认目录。
///
/// 三个入口（快照 diff / 仓库变更 / 仓库初始化）共用这一份 —— 目录校验漏一处就是路径穿越。
fn resolve_workdir(state: &UiState, connection: &str, dir: &str) -> Result<PathBuf, Response> {
    let cfg = Config::check_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::BAD_REQUEST, &format!("配置读不通：{e}")))?;
    let conn = conn_by_name(&cfg, connection)?;
    match crate::config::filled(Some(dir)) {
        Some(d) => fs_root(d),
        None => Ok(PathBuf::from(
            conn_dir(&conn).ok_or_else(|| fail(StatusCode::BAD_REQUEST, NO_CONN_DIR))?,
        )),
    }
}

#[derive(Deserialize)]
struct GitQuery {
    connection: String,
    /// 会话生效目录；空 = 回落连接的默认目录。
    #[serde(default)]
    dir: String,
    /// 下拉选的那组基准：`work` / `unstaged` / `staged` / `head`。
    /// 空 = `work`（未提交）。「最后一轮」「多轮对话」不走这里 —— 那是快照口径。
    #[serde(default)]
    scope: String,
}

#[derive(Deserialize)]
struct GitInitReq {
    connection: String,
    #[serde(default)]
    dir: String,
}

/// `GET /api/git/state` —— **用户自己仓库**的状态（分支 / ahead / behind / 指定基准的 diff）。
///
/// 不是快照对拍：那个走 `/api/runs/{id}/diff`（「最后一轮」/ 审阅面板）。这里读
/// `git status` 与 `git diff`，非 git 目录返回 `is_repo: false`，界面据此给「初始化仓库」。
async fn git_state(
    State(state): State<UiState>,
    Query(q): Query<GitQuery>,
) -> Result<Json<serde_json::Value>, Response> {
    let dir = resolve_workdir(&state, &q.connection, &q.dir)?;
    // 认不出来的 scope 直接 400：打错一个字母就静默看错一份数据，比报错难查得多。
    let scope = if q.scope.trim().is_empty() {
        crate::git::Scope::Work
    } else {
        crate::git::Scope::parse(q.scope.trim()).ok_or_else(|| {
            fail(
                StatusCode::BAD_REQUEST,
                anyhow::anyhow!("不认识的 scope：{}", q.scope),
            )
        })?
    };
    let st = tokio::task::spawn_blocking(move || crate::git::state(&dir, scope))
        .await
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    serde_json::to_value(st)
        .map(Json)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))
}

/// `POST /api/git/init` —— 在这个目录建仓库（用户点「初始化」才走这里），回新的状态。
async fn git_init(
    State(state): State<UiState>,
    Json(req): Json<GitInitReq>,
) -> Result<Json<serde_json::Value>, Response> {
    let dir = resolve_workdir(&state, &req.connection, &req.dir)?;
    let run_dir = dir.clone();
    tokio::task::spawn_blocking(move || crate::git::init(&run_dir))
        .await
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?
        .map_err(|e| fail(StatusCode::BAD_REQUEST, e))?;
    let st = tokio::task::spawn_blocking(move || crate::git::state(&dir, crate::git::Scope::Work))
        .await
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    serde_json::to_value(st)
        .map(Json)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))
}

/// 提交说明的长度上限。够写清楚一段摘要，又不至于把整篇日志塞进 commit。
const COMMIT_MSG_MAX: usize = 200;

#[derive(Deserialize)]
struct GitCommitReq {
    connection: String,
    #[serde(default)]
    dir: String,
    message: String,
}

/// `POST /api/git/commit` —— 提交工作区**全部**改动（不含 `.projecty`），回短提交号。
///
/// 只有用户在面板上点了「提交」才会走到这里；语义跟面板一致：他看到「未提交 N」
/// 就提交这 N 个，不做「只提交 index」的隐藏前提。
async fn git_commit(
    State(state): State<UiState>,
    Json(req): Json<GitCommitReq>,
) -> Result<Json<serde_json::Value>, Response> {
    let message = req.message.trim().to_owned();
    if message.is_empty() {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            anyhow::anyhow!("提交说明不能为空"),
        ));
    }
    if message.chars().count() > COMMIT_MSG_MAX {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            anyhow::anyhow!("提交说明太长（最多 {COMMIT_MSG_MAX} 字）"),
        ));
    }
    let dir = resolve_workdir(&state, &req.connection, &req.dir)?;
    let res = tokio::task::spawn_blocking(move || crate::git::commit(&dir, &message))
        .await
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?
        .map_err(|e| fail(StatusCode::BAD_REQUEST, anyhow::anyhow!(e)))?;
    Ok(Json(serde_json::json!({ "hash": res.hash })))
}

#[derive(Deserialize)]
struct GitPushReq {
    connection: String,
    #[serde(default)]
    dir: String,
}

/// `POST /api/git/push` —— 推到当前分支的上游（无参数，绝不 `--force`）。
async fn git_push(
    State(state): State<UiState>,
    Json(req): Json<GitPushReq>,
) -> Result<Json<serde_json::Value>, Response> {
    let dir = resolve_workdir(&state, &req.connection, &req.dir)?;
    tokio::task::spawn_blocking(move || crate::git::push(&dir))
        .await
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?
        .map_err(|e| fail(StatusCode::BAD_REQUEST, anyhow::anyhow!(e)))?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// `GET /api/runs/{id}/files?name=…` —— 这一轮改了哪些文件、各多少行。
///
/// 基准跟「撤回」是同一棵：`RunRecord.snapshot`（那一轮**开始前**的工作区 tree）。
/// 所以它看到的是**目录级的真实改动**，不挑来源 —— `edit_file` / `write_file`、
/// `run_command` 里的重定向、脚手架生成、MCP 工具下载、模型自己落盘，只要落在工作目录里都算。
///
/// 右边界是 `RunRecord.snapshot_end`（那一轮**结束时**的 tree，2026-10-24 补）：
/// 两棵树之间 diff ⇒ 精确等于「这一轮引起的变更」。只有左边界（老记录）时回落
/// 「开始 → 当前工作区」—— 那一轮**之后**的改动也会算进来，每轮打开还重算
/// （用户报过的「每轮卡片一模一样」）。
///
/// ⚠️ 没有快照（没装 git）不是错误：返回 `files: []` + `reason`，界面据此降级成
///    用工具调用记录画清单 —— 那种情况只能看到 `edit_file` / `write_file`。
#[derive(Deserialize)]
struct RunFilesQuery {
    /// 连接名。`RunRecord` 按连接分文件存，`history::find` 要它才能定位。
    #[serde(default)]
    name: String,
}

async fn run_files(
    axum::extract::Path(id): axum::extract::Path<String>,
    Query(q): Query<RunFilesQuery>,
) -> Result<Json<serde_json::Value>, Response> {
    let name = q.name.trim();
    if name.is_empty() {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            anyhow::anyhow!("要带连接名（name）"),
        ));
    }
    let rec = history_run(name, &id)?;
    let Some(tree) = rec.snapshot.clone() else {
        return Ok(Json(serde_json::json!({
            "files": [],
            "reason": "这一轮没有快照（当时可能没装 git）",
        })));
    };
    let Some(workdir) = rec.workdir.clone() else {
        return Ok(Json(serde_json::json!({
            "files": [],
            "reason": "这一轮没记工作目录",
        })));
    };
    let dir = std::path::PathBuf::from(workdir);
    // 有「结束时」的树 ⇒ 两树 diff（这一轮的精确净变化）；没有（老记录）⇒ 回落
    // 「开始 → 当前工作区」，这一轮的轮后改动也会算进来（已知回落，见 run_diff）。
    let end = rec.snapshot_end.clone();
    let files =
        tokio::task::spawn_blocking(move || crate::snapshot::stat(&dir, &tree, end.as_deref()))
            .await
            .map_err(|e| {
                fail(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    anyhow::anyhow!("算改动清单的后台任务挂了：{e}"),
                )
            })?
            .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, anyhow::anyhow!(e)))?;
    Ok(Json(serde_json::json!({ "files": files, "reason": null })))
}

/// `GET /api/runs/{id}/diff?name=…` —— 这一轮的完整改动：文件清单 + 整段 unified diff。
///
/// 给对话流「已编辑 N 个文件」卡片点「审阅」用。口径跟 `/api/runs/{id}/files` 一致：
/// `RunRecord.snapshot`（开始前）→ `RunRecord.snapshot_end`（结束时）两棵树之间
/// ⇒ 清单里的每一行都能在 `diff` 里找到对应段落，不会出现「清单有、diff 没有」。
/// 比 `/api/fs/diff?tree=` 少一步「前端自己传 tree / dir」，也不用把快照树和工作目录
/// 透给界面。撤回预览仍走单树（`snapshot::preview_changes`）—— 撤回的语义是
/// 「退到这一轮开始前」，轮后改动一起退。
///
/// ⚠️ 没有快照（没装 git）不是错误：`files: []` + `diff: ""` + `reason`。
async fn run_diff(
    axum::extract::Path(id): axum::extract::Path<String>,
    Query(q): Query<RunFilesQuery>,
) -> Result<Json<serde_json::Value>, Response> {
    let name = q.name.trim();
    if name.is_empty() {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            anyhow::anyhow!("要带连接名（name）"),
        ));
    }
    let rec = history_run(name, &id)?;
    let Some(tree) = rec.snapshot.clone() else {
        return Ok(Json(serde_json::json!({
            "files": [],
            "diff": "",
            "reason": "这一轮没有快照（当时可能没装 git）",
        })));
    };
    let Some(workdir) = rec.workdir.clone() else {
        return Ok(Json(serde_json::json!({
            "files": [],
            "diff": "",
            "reason": "这一轮没记工作目录",
        })));
    };
    let dir = std::path::PathBuf::from(workdir);
    // 同 `run_files`：有两棵树就走两树 diff；老记录回落「开始 → 当前」。
    let end = rec.snapshot_end.clone();
    let preview = tokio::task::spawn_blocking(move || match end.as_deref() {
        Some(e) => crate::snapshot::preview_between(&dir, &tree, e),
        None => crate::snapshot::preview_changes(&dir, &tree),
    })
    .await
    .map_err(|e| {
        fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            anyhow::anyhow!("算改动 diff 的后台任务挂了：{e}"),
        )
    })?
    .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, anyhow::anyhow!(e)))?;
    Ok(Json(serde_json::json!({
        "files": preview.files,
        "diff": preview.diff,
        "reason": null,
    })))
}

/// 网络错误只给人话，不把 `reqwest` 原文递到界面 —— 它的 Display 会带上完整 URL
/// （含查询参数），通知面板直接显示就等于把接口地址摊给用户。原样留给日志排查。
fn network_error(e: impl std::fmt::Display) -> String {
    tracing::warn!(error = %e, "后端请求连不上");
    "连不上服务器，请稍后重试".to_owned()
}

// ── 免登录票据 ──────────────────────────────────────────────────────
#[derive(Deserialize)]
struct AgentTicketReq {
    /// 用哪条连接的身份换票。留空 = 第一条（界面上通常只有一条）。
    connection: Option<String>,
}

/// `POST /api/agent-ticket` —— 用这条连接的 API Key 找后端换一张**一次性登录票据**。
///
/// 界面拿它打开 `/auth/agent?ticket=…&to=…`，网页端凭票换会话 ⇒ 助手内置的浏览器里
/// 不用再登录一次（票的签发/兑换见后端 `modules/auth/agent_ticket.rs`）。
///
/// ⚠️ 为什么不把 api_key 直接交给界面：界面是本机 HTTP 服务，api_key 一旦进了浏览器
///    就会被 devtools、扩展、屏幕共享看走。票只活 5 分钟、用一次即焚。
async fn agent_ticket(
    State(state): State<UiState>,
    Json(req): Json<AgentTicketReq>,
) -> Result<Json<serde_json::Value>, Response> {
    let cfg = Config::check_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::BAD_REQUEST, &format!("配置读不通：{e}")))?;
    let wanted = crate::config::filled(req.connection.as_deref());
    let conn = active_conn(&cfg, wanted).map_err(|e| fail(StatusCode::BAD_REQUEST, &e))?;

    let base = crate::config::resolve_api_url(&conn, &cfg.api_url);
    let url = format!("{base}/api/v1/auth/agent-ticket");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| {
            fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("HTTP 客户端创建失败：{e}"),
            )
        })?;
    let resp = client
        .post(&url)
        .header("X-API-Key", conn.api_key.trim())
        .send()
        .await
        .map_err(|e| fail(StatusCode::BAD_GATEWAY, &network_error(e)))?;

    if !resp.status().is_success() {
        let code = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        tracing::warn!(status = code, body = %body, connection = %conn.name, "换登录票据失败");
        let hint = match code {
            401 | 403 => "API Key 无效或没有权限",
            404 => "后端版本偏旧，还不认识换票据接口",
            _ => "服务器返回了错误",
        };
        return Err(fail(
            StatusCode::BAD_GATEWAY,
            &format!("{hint}（HTTP {code}）"),
        ));
    }

    let payload: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| fail(StatusCode::BAD_GATEWAY, &format!("返回格式不对：{e}")))?;
    let ticket = payload
        .get("data")
        .and_then(|d| d.get("ticket"))
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .to_owned();
    if ticket.is_empty() {
        return Err(fail(StatusCode::BAD_GATEWAY, "服务器没给票据"));
    }
    tracing::info!(connection = %conn.name, "换到一次性登录票据");
    Ok(Json(serde_json::json!({ "ticket": ticket })))
}

// ── 消息通知（工作台标题栏那枚铃铛） ─────────────────────────────────

/// 取一条「能跟后端说话」的连接：传了名字就按名字找，否则第一条。
///
/// 三个通知代理接口 + `agent_ticket` 共用 —— 别在调用点各写一遍挑选逻辑。
fn active_conn(
    cfg: &Config,
    wanted: Option<&str>,
) -> Result<crate::config::Connection, String> {
    let conn = match wanted {
        Some(name) => cfg.connection_for(name),
        // 没指名 ⇒ 第一条真连接；零连接时落到「本机」，下面统一报「还没连Projecty」。
        None => cfg
            .connection
            .first()
            .cloned()
            .or_else(|| cfg.connection_for(crate::config::LOCAL_CONN)),
    };
    let conn = conn.ok_or_else(|| "还没有配置连接".to_owned())?;
    // 空 Key = 本机作用域：后端代理一律不做，别拿空 Key 去撞服务器（401 会冒充「Key 无效」）。
    if !conn.connected() {
        return Err("还没有连接Projecty".to_owned());
    }
    Ok(conn)
}

/// 拿这条连接的身份打一次后端接口。`Err` 里是**人话**（界面直接显示，不加工）。
///
/// 路径**逐段**给（`&["api","v1","tasks", key, "schedule-impact"]`），查询**给键值对** ——
/// 别在这里或调用点拼字符串，编码交给 [`crate::config::join_url`]。
pub(crate) async fn backend_call(
    cfg: &Config,
    wanted: Option<&str>,
    method: reqwest::Method,
    segments: &[&str],
    query: &[(&str, &str)],
) -> Result<serde_json::Value, String> {
    let conn = active_conn(cfg, wanted)?;
    let base = crate::config::resolve_api_url(&conn, &cfg.api_url);
    let url = join_url(base, segments, query)?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| format!("HTTP 客户端创建失败：{e}"))?;
    let resp = client
        .request(method, url)
        .header("X-API-Key", conn.api_key.trim())
        .send()
        .await
        .map_err(network_error)?;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let code = status.as_u16();
        let hint = match code {
            401 | 403 => "API Key 无效或没有权限",
            404 => "后端版本偏旧，还不认识这个接口",
            _ => "服务器返回了错误",
        };
        tracing::warn!(status = code, body = %body, connection = %conn.name, "代理后端接口失败");
        return Err(format!("{hint}（HTTP {code}）"));
    }
    serde_json::from_str(&body).map_err(|e| format!("返回格式不对：{e}"))
}

/// 同 `backend_call`，但带 JSON body。拆解计划的校验 / 确认要走 POST。
async fn backend_call_json(
    cfg: &Config,
    wanted: Option<&str>,
    method: reqwest::Method,
    segments: &[&str],
    query: &[(&str, &str)],
    body: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    let conn = active_conn(cfg, wanted)?;
    let base = crate::config::resolve_api_url(&conn, &cfg.api_url);
    let url = join_url(base, segments, query)?;
    let resp = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| format!("HTTP 客户端创建失败：{e}"))?
        .request(method, url)
        .header("X-API-Key", conn.api_key.trim())
        .json(body)
        .send()
        .await
        .map_err(network_error)?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let code = status.as_u16();
        let hint = match code {
            401 | 403 => "API Key 无效或没有权限",
            404 => "后端版本偏旧，还不认识这个接口",
            409 => "这批任务已经建过（幂等冲突）",
            _ => "服务器返回了错误",
        };
        let message = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| v.get("message").and_then(|m| m.as_str()).map(str::to_owned))
            .unwrap_or_else(|| text.chars().take(200).collect());
        tracing::warn!(status = code, body = %text, connection = %conn.name, "拆解计划代理后端失败");
        return Err(format!("{hint}（HTTP {code}）：{message}"));
    }
    serde_json::from_str(&text).map_err(|e| format!("返回格式不对：{e}"))
}

#[derive(Deserialize)]
struct NotifConnQuery {
    /// 用哪条连接的身份。留空 = 第一条（界面上通常只有一条）。
    connection: Option<String>,
    /// 只要未读（铃铛「未读」tab）。**判据在后端**，这里只透传。
    unread_only: Option<bool>,
    page: Option<u64>,
    page_size: Option<u64>,
}

fn wanted_conn(q: &NotifConnQuery) -> Option<&str> {
    crate::config::filled(q.connection.as_deref())
}

/// `GET /api/notifications` —— 通知列表（含未读数）。
/// 上游挂了**不报错**：回 `{ok:false,error}`，铃铛照常显示、badge 归零，
/// 别让一个轮询接口把工作台别处的请求也带崩。
async fn notifications_list(
    State(state): State<UiState>,
    Query(q): Query<NotifConnQuery>,
) -> Result<Json<serde_json::Value>, Response> {
    let cfg = Config::load_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    // 查询参数原样透传（page / page_size / unread_only）—— 判据在后端，
    // agentd 不自己决定「哪些算未读」。
    let page = q.page.unwrap_or(1).max(1).to_string();
    let page_size = q.page_size.unwrap_or(20).clamp(1, 100).to_string();
    let mut query: Vec<(&str, &str)> = vec![("page", &page), ("page_size", &page_size)];
    if q.unread_only.unwrap_or(false) {
        query.push(("unread_only", "true"));
    }
    Ok(Json(
        match backend_call(
            &cfg,
            wanted_conn(&q),
            reqwest::Method::GET,
            &["api", "v1", "notifications"],
            &query,
        )
        .await
        {
            Ok(v) => v,
            Err(why) => serde_json::json!({ "ok": false, "error": why }),
        },
    ))
}

/// `GET /api/notifications/unread-count` —— 铃铛上那个红点数。
async fn notifications_unread_count(
    State(state): State<UiState>,
    Query(q): Query<NotifConnQuery>,
) -> Result<Json<serde_json::Value>, Response> {
    let cfg = Config::load_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(
        match backend_call(
            &cfg,
            wanted_conn(&q),
            reqwest::Method::GET,
            &["api", "v1", "notifications", "unread-count"],
            &[],
        )
        .await
        {
            Ok(v) => v,
            Err(why) => serde_json::json!({ "ok": false, "error": why }),
        },
    ))
}

/// `POST /api/notifications/read-all` —— 「全部已读」。
async fn notifications_read_all(
    State(state): State<UiState>,
    Query(q): Query<NotifConnQuery>,
) -> Result<Json<serde_json::Value>, Response> {
    let cfg = Config::load_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(
        match backend_call(
            &cfg,
            wanted_conn(&q),
            reqwest::Method::POST,
            &["api", "v1", "notifications", "read-all"],
            &[],
        )
        .await
        {
            Ok(v) => v,
            Err(why) => serde_json::json!({ "ok": false, "error": why }),
        },
    ))
}

/// `POST /api/notifications/{id}/read` —— 单条已读（点开那条通知时）。
async fn notifications_read(
    State(state): State<UiState>,
    axum::extract::Path(id): axum::extract::Path<String>,
    Query(q): Query<NotifConnQuery>,
) -> Result<Json<serde_json::Value>, Response> {
    let cfg = Config::load_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(
        match backend_call(
            &cfg,
            wanted_conn(&q),
            reqwest::Method::POST,
            &["api", "v1", "notifications", id.as_str(), "read"],
            &[],
        )
        .await
        {
            Ok(v) => v,
            Err(why) => serde_json::json!({ "ok": false, "error": why }),
        },
    ))
}

// ── 群机器人「群绑定」下拉的数据源 ───────────────────────────────────

/// `POST /api/im/chats` 的 body —— 收**表单值**（跟 test-models 一个 pattern：
/// 设置弹窗里改了 App ID/Secret 还没保存也能拉），所以不读落盘配置。
#[derive(Deserialize)]
struct ImChatsReq {
    app_id: String,
    app_secret: String,
    host: Option<String>,
}

/// `POST /api/im/chats` —— 机器人所在的飞书群列表（chat_id 下拉）。
///
/// 需要应用勾了 `im:chat:readonly`（免审）—— 没勾飞书会在 msg 里写明，原样透给界面。
/// 上游挂了回 `{ok:false,error}`（人话），不走 HTTP 错误。
async fn im_chats(Json(req): Json<ImChatsReq>) -> Result<Json<serde_json::Value>, Response> {
    // 临时拼一份配置给 client 用 —— connection / group / client 在这条路上用不上。
    let tmp = crate::config::FeishuConfig {
        enabled: true,
        name: String::new(),
        app_id: req.app_id,
        app_secret: req.app_secret,
        connection: String::new(),
        host: req.host.filter(|h| !h.trim().is_empty()),
        client: None,
        provider: None,
        model: None,
        access: None,
        group: Vec::new(),
    };
    Ok(Json(
        match crate::im::feishu::FeishuApi::new(&tmp).list_chats().await {
            Ok(chats) => {
                // 顺手把群名记进缓存 —— 左栏「这是哪个群」靠它（飞书是唯一能白拿群名的
                // 平台）。⚠️ 状态键必须跟**读侧**（`im_items`）一致：都过飞书的 `state_key`
                // （裸 app_id + trim），写错的键对不上，缓存等于白写。
                let bot_key = crate::im::feishu::ws::state_key(&tmp.app_id);
                for c in &chats {
                    crate::im::state::remember_chat_name(&bot_key, &c.chat_id, &c.name);
                }
                serde_json::json!({
                    "ok": true,
                    "chats": chats
                        .iter()
                        .map(|c| serde_json::json!({ "chat_id": c.chat_id, "name": c.name }))
                        .collect::<Vec<_>>(),
                })
            }
            Err(why) => serde_json::json!({ "ok": false, "error": format!("{why:#}") }),
        },
    ))
}

/// `GET /api/im/projects?connection=<名字>` —— 项目下拉：拿身份连接的 API Key
/// 去服务器拉「我能看到的项目」。给前端的 `key` 是 `project_key` —— 配置里的
/// `project_id` 存的就是它（网页新建任务用 key，TOML 里也比 uuid 可读）。
async fn im_projects(
    State(state): State<UiState>,
    Query(q): Query<NotifConnQuery>,
) -> Result<Json<serde_json::Value>, Response> {
    let cfg = Config::load_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let v = backend_call(
        &cfg,
        wanted_conn(&q),
        reqwest::Method::GET,
        &["api", "v1", "projects"],
        &[("page", "1"), ("page_size", "100")],
    )
    .await;
    Ok(Json(match v {
        Ok(v) => {
            let items = v
                .get("data")
                .and_then(|d| d.get("items"))
                .and_then(serde_json::Value::as_array)
                .cloned()
                .unwrap_or_default();
            let projects: Vec<serde_json::Value> = items
                .iter()
                .filter_map(|p| {
                    let key = json::opt_text(p, "project_key")?;
                    let name = json::text(p, "name");
                    Some(serde_json::json!({ "key": key, "name": name }))
                })
                .collect();
            serde_json::json!({ "ok": true, "projects": projects })
        }
        Err(why) => serde_json::json!({ "ok": false, "error": why }),
    }))
}

/// `GET /api/projects?connection=<名字>` —— 右侧「项目」只读面板的数据通道
///（2026-10-22 用户：一眼看到各项目进度 / 健康，不用开口问 agent）。
///
/// 数据全是网页端接口的**原样口径**（零本地计算，口径永不漂移）：先拉项目列表，
/// 再**并发**拉每个项目的统计摘要（完成率 / 逾期数 / 成员数）。单个项目摘要拉挂
/// 不拖垮整板 —— 那张卡片带 `summary_error`，界面降级成只显示名字。
/// 上游挂了回 `{ok:false,error}`，不走 HTTP 错误（面板是轮询接口，别带崩别处）。
async fn projects_overview(
    State(state): State<UiState>,
    Query(q): Query<NotifConnQuery>,
) -> Result<Json<serde_json::Value>, Response> {
    let cfg = Config::load_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let v = backend_call(
        &cfg,
        wanted_conn(&q),
        reqwest::Method::GET,
        &["api", "v1", "projects"],
        &[("page", "1"), ("page_size", "100")],
    )
    .await;
    let v = match v {
        Ok(v) => v,
        Err(why) => return Ok(Json(serde_json::json!({ "ok": false, "error": why }))),
    };
    let items = v
        .get("data")
        .and_then(|d| d.get("items"))
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    // 在册项目（未归档）才进面板；没 key 的当坏数据丢掉
    let live: Vec<(String, String)> = items
        .iter()
        .filter(|p| p.get("archived_at").map_or(true, |a| a.is_null()))
        .filter_map(|p| {
            let key = json::opt_text(p, "project_key")?.to_owned();
            let name = json::text(p, "name").to_owned();
            Some((key, name))
        })
        .collect();

    // 并发拉每个项目的摘要（借用同一个 cfg，join_all 结束前它一直活着）。
    // 单个失败 ⇒ 那张卡片标 summary_error，不拖垮整板。
    let wanted = wanted_conn(&q).map(str::to_owned);
    let summaries = futures_util::future::join_all(live.iter().map(|(key, _)| {
        // 引用是 Copy —— async move 拿走的只是这份引用，cfg 本体不走
        let cfg = &cfg;
        let wanted = wanted.clone();
        async move {
            backend_call(
                cfg,
                wanted.as_deref(),
                reqwest::Method::GET,
                &["api", "v1", "stats", "project", key, "summary"],
                &[],
            )
            .await
        }
    }))
    .await;

    let mut projects: Vec<serde_json::Value> = Vec::with_capacity(live.len());
    for ((key, name), s) in live.iter().zip(summaries) {
        let card = match s {
            Ok(v) => {
                let d = v.get("data").cloned().unwrap_or(serde_json::Value::Null);
                let num = |f: &str| d.get(f).and_then(serde_json::Value::as_u64).unwrap_or(0);
                // completion_rate 是 Decimal（serde-with-str ⇒ 字符串），转成数字给界面
                let rate = d
                    .get("completion_rate")
                    .and_then(|r| {
                        r.as_str()
                            .and_then(|s| s.parse::<f64>().ok())
                            .or_else(|| r.as_f64())
                    })
                    .unwrap_or(0.0);
                serde_json::json!({
                    "key": key,
                    "name": name,
                    "task_total": num("task_total"),
                    "done_count": num("done_count"),
                    "overdue_count": num("overdue_count"),
                    "member_count": num("member_count"),
                    "completion_rate": rate,
                })
            }
            Err(why) => serde_json::json!({ "key": key, "name": name, "summary_error": why }),
        };
        projects.push(card);
    }
    // 「哪个项目有问题」一眼看到：逾期多的排前；摘要拉挂的沉底；其余完成率低的在前。
    projects.sort_by(|a, b| {
        let ov = |p: &serde_json::Value| json::num(p, "overdue_count", 0);
        let err = |p: &serde_json::Value| p.get("summary_error").is_some();
        let rate = |p: &serde_json::Value| {
            p.get("completion_rate")
                .and_then(|x| x.as_f64())
                .unwrap_or(100.0)
        };
        ov(b).cmp(&ov(a)).then(err(a).cmp(&err(b))).then(
            rate(a)
                .partial_cmp(&rate(b))
                .unwrap_or(std::cmp::Ordering::Equal),
        )
    });
    Ok(Json(
        serde_json::json!({ "ok": true, "projects": projects }),
    ))
}

/// `POST /api/im/forget-chat` 的 body：状态键（飞书裸 app_id / 企微 `wecom:{bot_id}`）
/// + 要忘掉的群 chatid。
#[derive(Deserialize)]
struct ImForgetChatReq {
    bot: String,
    chat_id: String,
}

/// `POST /api/im/forget-chat` —— 从「被动发现的群」里删掉一个（企微「发现群」弹窗的
/// 删除按钮）。内存态删掉就是真删（重启本来就清零）；这个群再被 @ 会重新进来。
async fn im_forget_chat(
    State(state): State<UiState>,
    Json(req): Json<ImForgetChatReq>,
) -> Result<Json<serde_json::Value>, Response> {
    state.im.forget_chat(&req.bot, &req.chat_id);
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// `GET /api/im/status` —— 各群机器人长连接的实时状态（飞书裸 app_id / 企微
/// `wecom:{bot_id}` → 快照 的 map），机器人页每 5s 轮询一次。配置里有但还没连过的
/// 机器人可能查不到条目 —— 界面按「查不到 = 未开启/未连接」显示。
/// 不需要 ok 信封：这就是本机内存里的一份快照，永远拿得到。
async fn im_status(State(state): State<UiState>) -> Result<Json<serde_json::Value>, Response> {
    let bots: serde_json::Map<String, serde_json::Value> = state
        .im
        .snapshot_all()
        .into_iter()
        .map(|(key, snap)| {
            let (st, detail) = match &snap.state {
                crate::im::ImConnState::Off => ("off", None),
                crate::im::ImConnState::Connecting => ("connecting", None),
                crate::im::ImConnState::Online => ("online", None),
                crate::im::ImConnState::Error(why) => ("error", Some(why.clone())),
            };
            (
                key,
                serde_json::json!({
                    "state": st,
                    "detail": detail,
                    "bot_name": snap.bot_name,
                    // 企微群下拉的数据源（被动发现；飞书侧恒为空数组，前端不用管平台差异）。
                    "seen_chats": snap.seen_chats,
                }),
            )
        })
        .collect();
    Ok(Json(serde_json::json!({ "bots": bots })))
}

#[derive(Deserialize)]
struct ImRunsQuery {
    /// 看哪个机器人的记录（配置里的 app_id）。缺省 = 全部机器人合并（按时间倒序）。
    bot: Option<String>,
    /// 只看这个群的记录（融合时间线按群出）—— 2026-10-23。
    /// ⚠️ 必须 `#[serde(default)]`：不带这个参数的反序列化不能 400。
    #[serde(default)]
    chat_id: Option<String>,
}

/// `GET /api/im/runs[?bot=<app_id>]` —— 执行记录（@ 摘要 / 派活 / 定时播报，
/// **最新在前**）。带 bot 查单个机器人；不带 = 全部机器人合并。记录落盘在
/// history/im-runs.jsonl，启动回填，重启不丢。
/// 跟 im/status 一个口径：本机内存快照，永远拿得到，不用 ok 信封。
async fn im_runs(
    State(state): State<UiState>,
    Query(q): Query<ImRunsQuery>,
) -> Result<Json<serde_json::Value>, Response> {
    // 合并视图每条得带上是谁的记录；单个查询时机器人就是查询条件，不再重复带。
    let to_json = |bot: &str, r: &crate::im::state::ImRun| {
        serde_json::json!({
            "bot": bot,
            "at": r.at_ms,
            "kind": r.kind,
            "detail": r.detail,
            "error": r.error,
            "elapsed_ms": r.elapsed_ms,
            "chat_id": r.chat_id,
            "rid": r.rid,
            "run_id": r.run_id,
            "thread_id": r.thread_id,
            "revoked": r.revoked,
        })
    };
    let mut runs: Vec<serde_json::Value> = match q.bot.as_deref() {
        Some(bot) => state
            .im
            .runs_of(bot)
            .iter()
            .map(|r| to_json(bot, r))
            .collect(),
        None => state
            .im
            .runs_all()
            .iter()
            .map(|(b, r)| to_json(b, r))
            .collect(),
    };
    // 按群过滤（融合时间线）：旧记录没有 chat_id ⇒ 查这个参数时直接被滤掉，不兜底。
    if let Some(cid) = q.chat_id.as_deref() {
        runs.retain(|r| json::opt_text(r, "chat_id") == Some(cid));
    }
    Ok(Json(serde_json::json!({ "runs": runs })))
}

/// `GET /api/im/timeline` 的查询：状态键（飞书裸 app_id / 企微 `wecom:{bot_id}`）+ 群 chat_id。
#[derive(Deserialize)]
struct ImTimelineQuery {
    bot: String,
    chat_id: String,
}

/// `GET /api/im/timeline?bot=<状态键>&chat_id=<群>` —— **一个群的融合时间线**（2026-10-23 用户：
/// 「机器人的中栏就是一条 timeline，融合摘要、播报、执行对话，从上到下」）。
///
/// 两路数据按时刻合并成一条流：
/// - **只读条**（摘要 / 提炼 / 播报 / 失败派活）=`im-runs.jsonl` 的 `ImRun`；
/// - **执行轮**（成功派活）=`history` 里这条群的会话（`thread_id_of` 确定性 id）的 `RunRecord`。
///
/// 每条一个 `type`：`event`（只读）/ `run`（执行轮）。执行轮带 prompt / 成败 / 快照，界面画
/// 完整对话卡 + 撤回钮；只读条画一行细条。摘要靠 `rid` ↔ 派活 `run_id`(`im-<rid>`) 配对，
/// 界面把摘要贴到对应执行卡头上。
async fn im_timeline(
    State(state): State<UiState>,
    Query(q): Query<ImTimelineQuery>,
) -> Result<Json<serde_json::Value>, Response> {
    // 状态键 → (平台, 裸 id, 连接名)：算 thread_id 的 app 键和派活时用的一致。
    // ⚠️ 拆键只走 `im::run::app_key_split`，拼键只走 `app_key_for` —— 以前这里是一条
    //    if-else 链配三个各写一遍的 `*_conn_of`（飞书 / 企微两份漏了 `trim`），
    //    配置里 `bot_id` 带个空格就当「这个机器人没配置」。
    let (platform, bare_id) = crate::im::run::app_key_split(&q.bot);
    let Some(conn_name) = bot_conn_of(&state, platform, bare_id) else {
        return Err(fail(
            StatusCode::NOT_FOUND,
            anyhow::anyhow!("找不到这个机器人的配置（可能刚被删掉）"),
        ));
    };
    let thread_id = crate::im::run::thread_id_of(
        platform,
        &crate::im::run::app_key_for(platform, bare_id),
        q.chat_id.trim(),
    );

    // 只读条：这个群 + 这个机器人的全部 ImRun。
    //
    // ⚠️ 严格匹配 `chat_id`（2026-10-23 用户：「我确实需要不兼容老的有问题的数据」）——
    //    `chat_id` 是后加的字段，之前的旧记录全没写 ⇒ 被滤掉、不进时间线。老的有问题的
    //    数据不要硬归（按当前配置猜会张冠李戴），只展示链路修好之后的新记录。
    let events: Vec<serde_json::Value> = state
        .im
        .runs_of(&q.bot)
        .into_iter()
        .filter(|r| r.chat_id.as_deref() == Some(q.chat_id.as_str()))
        // 只留「没有 RunRecord 可画」的条（起跑前就被拒的派活）。跑完的回声和
        // 正在跑的那一轮都由下面的 `records_of_thread` 统一给出 —— 别两处都给，
        // 否则前端只能靠「有 run_id 就不画」来兜重复。
        .filter(|r| r.run_id.is_none() && r.error.is_some())
        .map(|r| {
            serde_json::json!({
                "type": "event",
                "at": r.at_ms,
                "kind": r.kind,
                "detail": r.detail,
                "error": r.error,
                "elapsed_ms": r.elapsed_ms,
                "rid": r.rid,
                "run_id": r.run_id,
                "revoked": r.revoked,
            })
        })
        .collect();

    // 执行轮：这条群会话的全部轮次（盘上顺序 = 时间正序）。
    // 盘上 + 内存里**还在跑**的那一轮（`Status::records_of_thread` 是唯一出口）。
    // 2026-10-27：改用带正文的变体 `records_of_thread_with_lines` —— 每轮直接带
    // 渲染好的 `lines`，前端一拍画完；不再「先画用户气泡、再逐个 loadDetail 补正文」
    // （那是群会话「loading 结束后 agent 回复还异步冒出来闪一下」的根因）。
    let records = state
        .status
        .records_of_thread_with_lines(&conn_name, &thread_id);
    let runs: Vec<serde_json::Value> = records
        .into_iter()
        .map(|(rec, lines)| {
            // `RunRecord.at` 是 RFC3339；合并排序要 Unix 毫秒（跟 ImRun 同口径）。
            let at_ms = chrono::DateTime::parse_from_rfc3339(&rec.at)
                .map(|t| t.timestamp_millis())
                .unwrap_or(0);
            let mut v = serde_json::to_value(&rec).unwrap_or_default();
            v.as_object_mut().map(|o| {
                o.insert("type".to_owned(), serde_json::json!("run"));
                o.insert("at_ms".to_owned(), serde_json::json!(at_ms));
                // 正文（`LiveLine[]`，含 markdown html）。更早的轮次是空数组 ——
                // 前端那一轮被点开再单独 `api.run` 补（见 BotTimeline `ensureDetails`）。
                o.insert(
                    "lines".to_owned(),
                    serde_json::to_value(&lines).unwrap_or_default(),
                );
            });
            v
        })
        .collect();

    // 合并 + 时间正序（旧 → 新，时间线从上到下）。
    let mut items: Vec<serde_json::Value> = events.into_iter().chain(runs).collect();
    items.sort_by_key(|it| {
        it.get("at_ms")
            .or_else(|| it.get("at"))
            .and_then(|x| x.as_i64())
            .unwrap_or(0)
    });
    Ok(Json(serde_json::json!({
        "thread_id": thread_id,
        "connection": conn_name,
        "items": items,
    })))
}

/// 状态键（`im::run::app_key_split` 拆出来的那份）→ 这个机器人挂在哪条连接。
///
/// 三张配置表各查各的，但「裸 id 怎么比」必须一样：**两边都 trim**（状态键是各家
/// `state_key` trim 过的，配置里 `bot_id = " x "` 带空格也要认得出是同一个机器人）。
/// 平台差异只许出现在下面这个 match 臂上。
fn bot_conn_of(state: &UiState, platform: &str, bot_id: &str) -> Option<String> {
    let cfg = Config::check_or_default(&state.config_path).ok()?;
    let want = bot_id.trim();
    match platform {
        "wecom" => cfg
            .wecom
            .iter()
            .find(|w| w.bot_id.trim() == want)
            .map(|w| w.connection.clone()),
        "dingtalk" => cfg
            .dingtalk
            .iter()
            .find(|d| d.client_id.trim() == want)
            .map(|d| d.connection.clone()),
        // 飞书的状态键就是裸 app_id（没有前缀那层）。
        _ => cfg
            .feishu
            .iter()
            .find(|f| f.app_id.trim() == want)
            .map(|f| f.connection.clone()),
    }
}

/// 状态键（飞书裸 app_id / 企微 `wecom:{bot_id}`）→ 这个机器人配置了哪些群。
///
/// ⚠️ 曾经给 `im_timeline` 的旧记录兜底用（按「只绑一个群」硬归），2026-10-23 用户拍板
///    「不兼容老的有问题的数据」之后兜底删了 —— 这里留着没有调用方就先不补。

// ── 定时任务（hub 的「定时任务」tab） ────────────────────────────────
//
// 读写的**唯一出口**在 `crate::schedules`（`create` / `update` / `remove_job` / `run_now`）——
// 对话里的 `schedule_*` 工具走的是同一套。这里只做 HTTP 适配：JSON 进、JSON 出。

#[derive(Deserialize)]
struct SchedulesQuery {
    /// 只看这条连接的任务；留空 = 全部连接（hub 里就是全部，卡片上标着各自的身份）。
    connection: Option<String>,
}

/// 一条任务给界面看的形状：`Job` 全字段 + `problem`（**现在跑不了**的原因）。
///
/// `problem` 的判据跟 ticker 完全一致（连接没了 / 不是内置助手 / 没配模型 Key /
/// 目录不存在）—— 界面说「跑不了」就真的跑不了，不是前端自己猜的。
fn schedule_view(job: &crate::schedules::Job, cfg: &crate::config::Config) -> serde_json::Value {
    let mut v = serde_json::to_value(job).unwrap_or_default();
    let thread = crate::threads::find(&job.connection, &job.thread_id);
    // 左栏那一行的橙点属于**这条任务的专属会话**（`Thread::unread`），卡片只是它的入口 ——
    // 所以从会话上取，不给 `Job` 再存一份会跟会话漂的未读态。
    let unread = thread.as_ref().map(|t| t.unread).unwrap_or(false);
    // 客户端：卡片上要显示「这条任务用哪家跑」。真值是**会话上**那份（建会话时锁定的），
    // `Job.client` 只是「新建时选的那家」的留档 ⇒ 以会话为准，会话没建才看它。
    let client = thread
        .and_then(|t| t.client)
        .or_else(|| job.client.clone())
        .unwrap_or_else(|| crate::clients::ASSISTANT_ID.to_owned());
    v["client"] = serde_json::Value::String(client.clone());
    v["client_label"] = serde_json::Value::String(crate::clients::label_of(&client).to_owned());
    v["unread"] = serde_json::Value::Bool(unread);
    // 权限档：`access` 是 job 上那一个（`schedule_view` 已经 `to_value(job)` 带出来了），
    // 再补一句人话给卡片显示。
    v["access_label"] = serde_json::Value::String(
        crate::assistant::schedule_tools::access_label(job.access).to_owned(),
    );
    v["access_short"] = serde_json::Value::String(job.access.short().to_owned());
    let problem = match cfg.connection_for(&job.connection) {
        None => Some(format!("连接「{}」已不存在", job.connection)),
        Some(c) => crate::schedules::config_problem(cfg, &c, &job.thread_id),
    };
    let problem = problem.or_else(|| {
        let dir = crate::config::filled(job.workdir.as_deref())?;
        if std::path::Path::new(dir).is_dir() {
            None
        } else {
            Some(format!("工作目录不存在：{dir}"))
        }
    });
    if let Some(p) = problem {
        v["problem"] = serde_json::Value::String(p);
    }
    v
}

/// `GET /api/unattended` —— 无人值守（按连接一条）：开关 / 承接会话 / 客户端 / 问题。
///
/// ⚠️ 这里**不落任何新状态**：开关就是 `Connection.enabled`、承接会话是
///    `Connection.unattended_thread`，客户端 / 目录从那条会话上读。前端要的只是
///    把它们拼成一个能直接画在「消息通知」面板里的形状。
async fn list_unattended(
    State(state): State<UiState>,
) -> Result<Json<serde_json::Value>, Response> {
    let cfg = Config::load_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let items: Vec<serde_json::Value> = cfg
        .connection
        .iter()
        .map(|c| {
            let tid = crate::config::filled(c.unattended_thread.as_deref());
            let thread = tid.and_then(|id| crate::threads::find(&c.name, id));
            // 客户端跟着会话走（跟定时任务同一个口径：`Thread.client` 才是真值）。
            let client =
                crate::clients::client_of(thread.as_ref().and_then(|t| t.client.as_deref()));
            // 跑不了的原因：没选会话 / 会话没了 → 说清；其余跟定时任务共用一套判据。
            let problem = match (&thread, tid) {
                (None, None) => Some("还没选承接会话".to_owned()),
                (None, Some(_)) => Some("承接会话已删除，请重选".to_owned()),
                (Some(t), _) => crate::schedules::config_problem(&cfg, c, &t.id),
            };
            // 权限跟着承接会话走（2026-10-23 用户：「无人值守本身是跟着会话来的，
            // 本来也是可配置的」）—— 会话说它是什么档，这里就报什么档。
            let access = thread.as_ref().and_then(|t| t.access).unwrap_or_default();
            // 云端写档位也跟着承接会话走（跟本机 access 同一口径）。无人值守不挂门阀：
            // 只读 / 受控档的写会被直接跳过，界面要让用户配置时就知道，不要等跑完才发现。
            let cloud_mode = match thread
                .as_ref()
                .and_then(|t| t.cloud_access.clone())
                .unwrap_or_else(crate::assistant::cloud_access::CloudAccess::guarded_default)
                .mode
            {
                crate::assistant::cloud_access::CloudMode::ReadOnly => "read_only",
                crate::assistant::cloud_access::CloudMode::Guarded => "guarded",
                crate::assistant::cloud_access::CloudMode::Open => "open",
            };
            // 无人值守**上一轮**的结果：顶栏那颗红点 / 浮层里「上次失败：…」全靠它。
            // ⚠️ 读 `sweep::Ledger`，**不读历史** —— 这个端点 30 秒轮询一次，读历史就是
            //    解析整份 `history/<连接>.jsonl`（实测 57 条 = 4MB）。账本只有几百字节，
            //    而且落盘 ⇒ 重启后还在。
            let last = crate::sweep::last_run(&c.name);
            serde_json::json!({
                "connection": c.name,
                "enabled": c.enabled,
                "thread_id": tid,
                "thread_title": thread.as_ref().map(|t| t.title.clone()),
                "client": client,
                "client_label": crate::clients::label_of(client),
                "access": access,
                "access_short": access.short(),
                "access_label": access.label(),
                "cloud_mode": cloud_mode,
                // 主动能干的活（每项都可勾选）—— 真正的执行者在 `runner::sweep`，
                // 这里只把配置原样交给界面画勾选框。
                "scope": c.unattended_scope,
                // 目录也是会话上的（会话没设才回落到连接，跟 `dispatch` 同一套兜底）。
                "workdir": thread
                    .as_ref()
                    .and_then(|t| t.workdir.clone())
                    .or_else(|| c.workdir.clone()),
                "problem": problem,
                // 上一轮的状态 / 原因 / 时刻（没跑过 ⇒ 全 None）
                "last_status": last.as_ref().map(|r| if r.ok { "ok" } else { "failed" }),
                "last_detail": last.as_ref().map(|r| r.detail.clone()),
                "last_at": last.as_ref().map(|r| r.at.clone()),
                // 整条暂停的原因（额度用完 / 工作区没信任 / 没登录）—— 有值 = 红点 + 「继续」按钮
                "paused_reason": crate::sweep::paused_reason(&c.name),
            })
        })
        .collect();
    Ok(Json(serde_json::json!({ "items": items })))
}

/// `POST /api/unattended/resume` —— 用户点「继续」：这条连接整条从头来
/// （暂停 / 失败计数 / 退避 / 上次结果全清，见 `sweep::reset`）。
///
/// ⚠️ 只动 `sweep::Ledger`（`~/.projecty/projecty-state/sweep-<连接>.json`），
///    **不改 `Connection.enabled`** —— 暂停是 agentd 自己的判断，开关是用户的决定，
///    两者不能混（否则用户会看到「我明明开着，它自己关了」）。
#[derive(Deserialize)]
struct UnattendedConnReq {
    connection: String,
}

fn conn_of(req: &UnattendedConnReq) -> Result<&str, Response> {
    let conn = req.connection.trim();
    if conn.is_empty() {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            anyhow::anyhow!("没说是哪条连接"),
        ));
    }
    Ok(conn)
}

async fn resume_unattended(
    Json(req): Json<UnattendedConnReq>,
) -> Result<Json<serde_json::Value>, Response> {
    let conn = conn_of(&req)?;
    crate::sweep::reset(conn);
    tracing::info!(connection = %conn, "无人值守：用户点了继续，整条从头来");
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// `GET /api/schedules[?connection=]` —— 全部定时任务（启用的在前，按下次时间；停用沉底）。
async fn list_schedules(
    State(state): State<UiState>,
    Query(q): Query<SchedulesQuery>,
) -> Result<Json<serde_json::Value>, Response> {
    let cfg = Config::load_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let mut jobs = crate::schedules::load();
    if let Some(c) = crate::config::filled(q.connection.as_deref()) {
        jobs.retain(|j| j.connection == c);
    }
    jobs.sort_by(|a, b| {
        b.enabled
            .cmp(&a.enabled)
            .then(a.next_run_at.cmp(&b.next_run_at))
    });
    let items: Vec<serde_json::Value> = jobs.iter().map(|j| schedule_view(j, &cfg)).collect();
    Ok(Json(serde_json::json!({ "items": items })))
}

#[derive(Deserialize)]
struct ScheduleCreateReq {
    /// 绑哪条连接（一条任务一个连接，创建时锁定）。
    connection: String,
    title: String,
    /// 每次触发时喂给 agent 的指令，必须自包含。
    prompt: String,
    /// 绝对路径；留空 = 用连接的工作目录。
    #[serde(default)]
    workdir: Option<String>,
    /// 文件访问档位（`read_only` / `workdir_write` / `full_access`）。留空 = 默认权限。
    #[serde(default)]
    access: Option<crate::assistant::local::Access>,
    /// 云端写权限档位（docs/36 C7）：只认只读 / 放开，受控档没有回复人，直接拒。
    #[serde(default)]
    cloud_access: Option<crate::assistant::cloud_access::CloudMode>,
    /// 这条任务用哪家的模型（provider id）。留空 = 跟随全局。
    #[serde(default)]
    provider: Option<String>,
    /// 这条任务用哪个模型。留空 = 跟随全局。
    #[serde(default)]
    model: Option<String>,
    /// 这条任务用哪个客户端跑（`clients.rs` 的 id）。留空 = 内置助手。
    /// ⚠️ 只在**创建时**生效：客户端跟着会话走，建完就不许改了。
    #[serde(default)]
    client: Option<String>,
    when: crate::schedules::When,
    #[serde(default)]
    weekdays_only: bool,
}

/// `POST /api/schedules` —— 新建。回整条（带 `problem`），前端拿它刷新卡片。
async fn create_schedule(
    State(state): State<UiState>,
    Json(req): Json<ScheduleCreateReq>,
) -> Result<Json<serde_json::Value>, Response> {
    let cfg = Config::load_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    // **目录不让人选**：就是这条连接的工作目录（2026-10-22 用户：「进系统就已经有连接了，
    // 那就已经有目录了（当前连接的目录）」）。只有显式传了才用传的（对话工具传会话目录）。
    // ⚠️ 这里回落而不是留 `None`：`schedules::create` 靠 `workdir` 建专属会话，
    //    留空的话卡片点进去是一个打不开的空 id。
    let workdir = crate::config::filled(req.workdir.as_deref())
        .map(str::to_owned)
        .or_else(|| {
            cfg.connection_for(&req.connection)
                .and_then(|c| conn_dir(&c).map(str::to_owned))
        });
    if req.cloud_access == Some(crate::assistant::cloud_access::CloudMode::Guarded) {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            "定时任务不支持受控档：到点没人能点门阀，只能选只读或放开",
        ));
    }
    let job = crate::schedules::create(crate::schedules::NewJob {
        title: req.title,
        prompt: req.prompt,
        connection: req.connection,
        workdir,
        access: req.access,
        cloud_access: req.cloud_access,
        provider: req.provider,
        model: req.model,
        client: req.client,
        when: req.when,
        weekdays_only: req.weekdays_only,
        // 界面上建的任务没有来源群 —— 结果只留在它自己的会话里（侧页点得进去），不发群。
        // 「谁派的发回给谁」只对群会话里建的任务成立（`JobOrigin`）。
        origin: None,
    })
    .map_err(|e| fail(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(schedule_view(&job, &cfg)))
}

#[derive(Deserialize)]
struct ScheduleUpdateReq {
    id: String,
    title: String,
    prompt: String,
    #[serde(default)]
    workdir: Option<String>,
    /// 权限档。没送 = 保持原样（跟 workdir 一个口径），不是「清掉」。
    #[serde(default)]
    access: Option<crate::assistant::local::Access>,
    /// 云端写权限档位：只认只读 / 放开；没送 = 保持原样。
    #[serde(default)]
    cloud_access: Option<crate::assistant::cloud_access::CloudMode>,
    /// 模型（provider + 模型名）。没送 = 保持原样（跟 workdir 一个口径）。
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    model: Option<String>,
    when: crate::schedules::When,
    #[serde(default)]
    weekdays_only: bool,
    /// 停用 / 恢复。表单每次都送，所以不设默认值 —— 漏送就是 422，别猜。
    enabled: bool,
}

/// `POST /api/schedules/update` —— 整份覆盖（表单就是整份送的）。
async fn update_schedule(
    State(state): State<UiState>,
    Json(req): Json<ScheduleUpdateReq>,
) -> Result<Json<serde_json::Value>, Response> {
    let existing =
        crate::schedules::get(&req.id).ok_or_else(|| fail(StatusCode::NOT_FOUND, NO_SCHEDULE))?;
    if req.cloud_access == Some(crate::assistant::cloud_access::CloudMode::Guarded) {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            "定时任务不支持受控档：到点没人能点门阀，只能选只读或放开",
        ));
    }
    // 表单送了就更新（目录 / 权限 / 模型），没送就是「保持原样」，不是「清掉」。
    let workdir = crate::config::filled(req.workdir.as_deref())
        .map(str::to_owned)
        .or_else(|| existing.workdir.clone());
    // 模型：跟 workdir 一个口径 —— 送了就更新（空串 = 清除 ⇒ 回到跟随全局），
    // 没送保持原样。两项各管各的，只换模型不动 provider 是合法的。
    let pick = |v: Option<String>, old: Option<String>| match v {
        Some(s) => {
            let t = s.trim().to_owned();
            if t.is_empty() { None } else { Some(t) }
        }
        None => old,
    };
    let provider = pick(req.provider, existing.provider.clone());
    let model = pick(req.model, existing.model.clone());
    // 表单送了就更新，没送保持原样（不是「清掉」）。
    let access = req.access.unwrap_or(existing.access);
    let job = crate::schedules::Job {
        title: req.title,
        prompt: req.prompt,
        workdir,
        access,
        cloud_access: req.cloud_access.or(existing.cloud_access),
        provider,
        model,
        when: req.when,
        weekdays_only: req.weekdays_only,
        enabled: req.enabled,
        ..existing
    };
    let saved = crate::schedules::update(job).map_err(|e| fail(StatusCode::BAD_REQUEST, e))?;
    let cfg = Config::load_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(schedule_view(&saved, &cfg)))
}

#[derive(Deserialize)]
struct ScheduleIdReq {
    id: String,
}

/// `POST /api/schedules/delete` —— 删任务 + 它的专属会话 + 那条会话的执行记录。
///
/// ⚠️ 任务**正在跑**时必须先停、等它收尾，再删记录（跟 `delete_thread` 同一个顺序）：
///    反过来的话，那一轮结束时会把自己的终态行追加回刚删掉的历史文件 ⇒ 左栏又冒出
///    一条「没有会话」的假会话；而且它还在后台白烧模型调用（2026-11-14 用户报：定时任务
///    运行时删掉，中栏还停在「正在思考」）。
async fn delete_schedule(
    State(state): State<UiState>,
    Json(req): Json<ScheduleIdReq>,
) -> Result<Json<serde_json::Value>, Response> {
    if let Some(job) = crate::schedules::get(&req.id) {
        if !job.thread_id.trim().is_empty() {
            let ids = runs_to_stop_for_thread(&state.status, &job.connection, &job.thread_id)
                .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            let live: Vec<String> = ids
                .into_iter()
                .filter(|id| !state.status.can_forget(&job.connection, id))
                .collect();
            if !live.is_empty() {
                // 人已经确认删任务了（确认文案写明「会话和执行记录一起删除」）——
                // 这一轮不需要再问一次，直接当成「中断并删除」。
                for id in &live {
                    if let Err(e) = crate::runner::stop_run(&state.status, id) {
                        tracing::warn!(
                            connection = %job.connection,
                            thread = %job.thread_id,
                            run = %id,
                            error = %format!("{e:#}"),
                            "删除定时任务：中断执行失败（可能刚好结束）"
                        );
                    }
                }
                wait_until_forgettable(
                    &state.status,
                    &job.connection,
                    &live,
                    Duration::from_secs(12),
                    "这条任务正在中断，稍后再删",
                )
                .await?;
            }
            // 终端（重开的那种裸 PTY）也一起收掉；内存里那几轮摘干净，
            // 否则 5 秒一次的轮询还会把删掉的任务画回来。
            state.status.pty.kill_resume_term(&job.thread_id);
            for id in &live {
                state.status.forget_run(&job.connection, id);
            }
        }
    }
    schedule_op(crate::schedules::remove_job(&req.id))?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// `POST /api/schedules/run` —— 立刻试跑一次（拨 `next_run_at`，ticker 30 秒内捞到）。
async fn run_schedule(Json(req): Json<ScheduleIdReq>) -> Result<Json<serde_json::Value>, Response> {
    schedule_op(crate::schedules::run_now(&req.id))?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

// ── 我的任务（工作台输入框上方那个托盘） ──────────────────────────────

#[derive(Deserialize)]
struct MyTasksQuery {
    /// 用哪条连接的身份（「我的任务」= 这个 Key 名下的任务）。留空 = 第一条。
    connection: Option<String>,
    /// assignee(默认) / reporter / reviewer / all —— 跟网页端「我的任务」四个 tab 同一口径。
    scope: Option<String>,
}

/// `GET /api/my-tasks` —— 「我的任务」tab 的数据源：代理后端跨项目任务列表。
///
/// 跟通知那三个代理同一个路子（`backend_call`）：**判据在后端** ——
/// `scope=assignee` 就是「这个 API Key 名下、分配给我的」，agentd 不自己决定
/// 「哪些算我的」（会跟 MCP 的 search_tasks 漂移）。
/// 上游挂了**不报错**：回 `{ok:false,error}`，面板照常显示、给一句重试。
async fn my_tasks(
    State(state): State<UiState>,
    Query(q): Query<MyTasksQuery>,
) -> Result<Json<serde_json::Value>, Response> {
    let cfg = Config::load_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let wanted = crate::config::filled(q.connection.as_deref());
    // 四个 tab 跟网页端同一组 scope；非法值回落到 assignee（界面只会传这四个）。
    let scope = match q.scope.as_deref().map(str::trim) {
        Some(v @ ("reporter" | "reviewer" | "all")) => v,
        _ => "assignee",
    };
    // page_size 50 = 界面一屏的量；要更多直接改这里，不用动界面。
    Ok(Json(
        match backend_call(
            &cfg,
            wanted,
            reqwest::Method::GET,
            &["api", "v1", "tasks"],
            &[("scope", scope), ("page", "1"), ("page_size", "50")],
        )
        .await
        {
            Ok(v) => v,
            Err(why) => serde_json::json!({ "ok": false, "error": why }),
        },
    ))
}

#[derive(Deserialize)]
struct DecompConnQuery {
    connection: Option<String>,
}

#[derive(Deserialize)]
struct DecompValidateReq {
    project_key: String,
    plan: serde_json::Value,
}

#[derive(Deserialize)]
struct DecompConfirmReq {
    project_key: String,
    plan: serde_json::Value,
    client_request_id: Option<String>,
    /// 云端写判定按这条会话的配置（只读档拒写）。空 = 回落受控默认。
    /// ⚠️ 不再带 `run_id`：受控档已经不在落库前弹门阀（拆解图确认本身就是审批），
    ///    没有「把门阀卡挂到哪一轮执行上」这回事了。
    #[serde(default)]
    thread_id: Option<String>,
}

#[derive(Deserialize)]
struct ProjectMemberQuery {
    connection: Option<String>,
    project_key: String,
}

/// `POST /api/decompositions/validate` —— 拆解图打开时跑一遍纯校验，不落库。
async fn validate_decomposition(
    State(state): State<UiState>,
    Query(q): Query<DecompConnQuery>,
    Json(req): Json<DecompValidateReq>,
) -> Result<Json<serde_json::Value>, Response> {
    let cfg = Config::load_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let key = req.project_key.trim();
    if key.is_empty() {
        return Err(fail(StatusCode::BAD_REQUEST, "项目标识不能为空"));
    }
    let value = backend_call_json(
        &cfg,
        crate::config::filled(q.connection.as_deref()),
        reqwest::Method::POST,
        &["api", "v1", "projects", key, "decompositions", "validate"],
        &[],
        &req.plan,
    )
    .await
    .map_err(|e| fail(StatusCode::BAD_GATEWAY, e))?;
    Ok(Json(value))
}

/// `POST /api/decompositions/confirm` —— 人在图上改完成员后批量落库。
async fn confirm_decomposition(
    State(state): State<UiState>,
    Query(q): Query<DecompConnQuery>,
    Json(req): Json<DecompConfirmReq>,
) -> Result<Json<serde_json::Value>, Response> {
    let cfg = Config::load_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let key = req.project_key.trim();
    if key.is_empty() {
        return Err(fail(StatusCode::BAD_REQUEST, "项目标识不能为空"));
    }

    // ── 云端写门阀：只读档拒写，受控档**不再二次确认** ──
    // 拆解图上的「确认建 N 个任务」就是人对着整批清单按下的那一下 —— 受控档要的
    // 「先问我」在这里已经发生过了。原来落库前还补一张门阀卡，等于同一个决定问两遍，
    // 而且门阀卡上只有「19 个新增任务、23 条依赖」，信息量还不如图本身
    // （2026-11-23 用户报：拆解图确认了，却又弹一道门阀，最后整批没建）。
    // 只读档照样拒：那一档的意思是「这条会话一条云端写都别落」，跟人点没点确认无关。
    use crate::assistant::cloud_access::{self, Verdict};
    let conn = crate::config::filled(q.connection.as_deref()).unwrap_or("");
    let thread_id = req.thread_id.as_deref().unwrap_or("");
    let cloud = crate::threads::find(conn, thread_id)
        .and_then(|t| t.cloud_access)
        .unwrap_or_else(cloud_access::CloudAccess::guarded_default);
    if cloud_access::decomposition_verdict(&cloud) == Verdict::Deny {
        let (tasks, _) = cloud_access::decomposition_write_counts(&req.plan);
        return Err(fail(
            StatusCode::FORBIDDEN,
            format!("当前会话云端只读，这 {tasks} 个任务没有创建（没有执行任何写操作）"),
        ));
    }

    let body = serde_json::json!({
        "plan": req.plan,
        "client_request_id": req.client_request_id,
    });
    let value = backend_call_json(
        &cfg,
        crate::config::filled(q.connection.as_deref()),
        reqwest::Method::POST,
        &["api", "v1", "projects", key, "decompositions", "confirm"],
        &[],
        &body,
    )
    .await
    .map_err(|e| fail(StatusCode::BAD_GATEWAY, e))?;
    Ok(Json(value))
}

/// `GET /api/project-members` —— 拆解图节点上换成员的下拉数据源。
async fn project_members(
    State(state): State<UiState>,
    Query(q): Query<ProjectMemberQuery>,
) -> Result<Json<serde_json::Value>, Response> {
    let cfg = Config::load_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let key = q.project_key.trim();
    if key.is_empty() {
        return Err(fail(StatusCode::BAD_REQUEST, "项目标识不能为空"));
    }
    let value = backend_call(
        &cfg,
        crate::config::filled(q.connection.as_deref()),
        reqwest::Method::GET,
        &["api", "v1", "projects", key, "members"],
        &[],
    )
    .await
    .map_err(|e| fail(StatusCode::BAD_GATEWAY, e))?;
    Ok(Json(value))
}

// ── 首屏快报（空会话 hero 的情境卡） ──────────────────────────────────

#[derive(Deserialize)]
struct BriefingQuery {
    /// 用哪条连接的身份。留空 = 第一条（界面上通常只有一条）。
    connection: Option<String>,
}

/// 云端任务列表里挑快报要用的字段。逾期 / 7 天内到期 / 等我评审这三个「判据」
/// 都在后端（`overdue` / `due_soon` / `scope=reviewer` 过滤），这里只管拼话。
#[derive(Debug, Clone, Deserialize)]
struct BriefTask {
    task_key: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    status_category: Option<String>,
    #[serde(default)]
    due_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// 一张情境卡：前端照着渲染。
///
/// 这张卡的**全部职责是把一条事实摆到首屏**：哪条任务逾期了、哪几条快到期、哪几条等你评审、
/// 哪个定时任务上次跑挂了。数据来源只有云端任务列表和本地定时任务状态 —— **不读会话历史、
/// 不读记忆、不看用户和 agent 之前聊过什么**。
///
/// `prompt` 只是「把这条线索带进输入框」的一句**中性查问**，让人不用手敲任务 key。
/// ⚠️ 不许在里面派活、给方案、问方向 —— 这张卡只是空会话的引导，替用户定下这一轮
///    要做什么就越界了；那半句留给他自己敲。
///    它是一句用户输入，不是系统提示词：`ask_user` 何时可用只在 `prompts.rs` 里判，
///    与这张卡的措辞没有因果。
#[derive(Debug, Serialize)]
struct BriefCard {
    /// overdue / due / review / job_failed —— 前端据此着色点与文案。
    kind: &'static str,
    /// danger / warn / neutral —— 左侧色点。
    tone: &'static str,
    title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    sub: String,
    prompt: String,
}

/// 标题太长的任务名截到 `n` 个字符，尾缀 …。
fn cut_title(s: &str, n: usize) -> String {
    let t = s.trim();
    if t.chars().count() <= n {
        t.to_owned()
    } else {
        let mut acc = String::new();
        for c in t.chars().take(n) {
            acc.push(c);
        }
        format!("{acc}…")
    }
}

/// 纯函数拼卡 —— 单测直接打这里，不用起桩服务。
///
/// 顺序 = 紧急度：逾期 > 今天到期 > 未来 7 天到期 > 等我评审 > 定时任务上次失败。
/// 最多 3 张：快报是首屏的「一眼」，不是任务列表的替身。
///
/// ⚠️ 两张字段各管一件事，别混：`title`/`sub` 只陈述**事实**，`prompt` 只把这条事实
///    变成一个**查信息的起点**。全函数不许出现「怎么推 / 给建议 / 要不要 / 帮我做」这类
///    把方向选择或动作交给 agent 的话 —— 那是用户自己要敲的那半句。
fn briefing_cards(
    overdue: &[BriefTask],
    due_soon: &[BriefTask],
    review: &[BriefTask],
    failed_job: Option<(&str, &str)>, // (任务名, 摘要)
) -> Vec<BriefCard> {
    let mut cards: Vec<BriefCard> = Vec::new();
    let keys_of = |items: &[&BriefTask]| -> String {
        items
            .iter()
            .take(3)
            .map(|t| t.task_key.as_str())
            .collect::<Vec<_>>()
            .join(" · ")
    };
    fn ref_all(items: &[BriefTask]) -> Vec<&BriefTask> {
        items.iter().collect()
    }

    if !overdue.is_empty() {
        let n = overdue.len();
        let (title, sub, prompt) = if n == 1 {
            let t = &overdue[0];
            (
                format!("{} {} 已逾期", t.task_key, cut_title(&t.title, 22)),
                "逾期未完成".to_owned(),
                format!("查一下 {} 的当前状态和最近进展", t.task_key),
            )
        } else {
            (
                format!("有 {n} 条任务已逾期"),
                keys_of(&ref_all(overdue)),
                format!(
                    "把这几条逾期任务的当前状态列一下：{}",
                    keys_of(&ref_all(overdue))
                ),
            )
        };
        cards.push(BriefCard { kind: "overdue", tone: "danger", title, sub, prompt });
    }

    if !due_soon.is_empty() {
        // 没带 due_at 的条目没法说「什么时候到期」，宁缺毋滥 —— 直接跳过。
        let dated: Vec<BriefTask> = due_soon.iter().filter(|t| t.due_at.is_some()).cloned().collect();
        if !dated.is_empty() {
            // 「今天到期」和「7 天内到期」是两张不同的话 —— due_soon 过滤器不区分，这里分。
            let today = chrono::Local::now().date_naive();
            let due_today: Vec<&BriefTask> = dated
                .iter()
                .filter(|t| t.due_at.map(|d| d.with_timezone(&chrono::Local).date_naive() <= today).unwrap_or(false))
                .collect();
            let (when, list): (&str, Vec<&BriefTask>) = if due_today.is_empty() {
                ("未来 7 天", dated.iter().collect())
            } else {
                ("今天", due_today)
            };
            let (title, prompt) = if list.len() == 1 {
                let t = list[0];
                let head = if when == "今天" { "今天到期" } else { "快到期了" };
                (
                    format!("{} {head}", t.task_key),
                    format!("查一下 {} 的当前进展", t.task_key),
                )
            } else {
                (
                    format!("{when}有 {} 条任务到期", list.len()),
                    format!(
                        "把这几条快到期任务的当前进展列一下：{}",
                        keys_of(&list)
                    ),
                )
            };
            cards.push(BriefCard { kind: "due", tone: "warn", title, sub: keys_of(&list), prompt });
        }
    }

    let waiting_review: Vec<&BriefTask> = review
        .iter()
        .filter(|t| t.status_category.as_deref() == Some("review"))
        .collect();
    if !waiting_review.is_empty() {
        cards.push(BriefCard {
            kind: "review",
            tone: "neutral",
            title: format!("{} 条任务等你评审", waiting_review.len()),
            sub: keys_of(&waiting_review),
            prompt: format!(
                "把等我评审的任务列一下，看看各自改了什么：{}",
                keys_of(&waiting_review)
            ),
        });
    }

    if let Some((job_title, summary)) = failed_job {
        cards.push(BriefCard {
            kind: "job_failed",
            tone: "danger",
            title: format!("定时任务「{}」上次跑失败", cut_title(job_title, 22)),
            sub: if summary.is_empty() { "上次执行失败".to_owned() } else { summary.to_owned() },
            prompt: format!("查一下定时任务「{job_title}」上次失败的原因"),
        });
    }

    cards.truncate(3);
    cards
}

/// `GET /api/briefing` —— 空会话首屏「情境卡」的数据源。
///
/// **只取事实**：三路并发打云端任务列表（逾期 / 7 天内到期 / 等我评审），本地再扫一眼
/// 定时任务有没有上次失败的。不读会话历史、不读记忆、不看用户和 agent 之前聊过什么 ——
/// 首屏快报是「此刻项目里发生了什么」，不是替用户复述或推测他关心什么。
///
/// 上游挂了**不报错**：哪路挂就少哪张卡 —— 快报是锦上添花，别让它挡住首屏；
/// 全空回 `{ok:true, cards:[]}`，首屏就只剩 logo + slogan + 输入框，不出墙纸卡。
async fn briefing(
    State(state): State<UiState>,
    Query(q): Query<BriefingQuery>,
) -> Result<Json<serde_json::Value>, Response> {
    let cfg = Config::load_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let wanted = crate::config::filled(q.connection.as_deref());
    let (overdue, due_soon, review) = tokio::join!(
        backend_call(
            &cfg,
            wanted,
            reqwest::Method::GET,
            &["api", "v1", "tasks"],
            &[
                ("scope", "assignee"),
                ("page", "1"),
                ("page_size", "10"),
                ("blocked", "false"),
                ("overdue", "true"),
            ],
        ),
        backend_call(
            &cfg,
            wanted,
            reqwest::Method::GET,
            &["api", "v1", "tasks"],
            &[
                ("scope", "assignee"),
                ("page", "1"),
                ("page_size", "10"),
                ("blocked", "false"),
                ("due_soon", "true"),
            ],
        ),
        backend_call(
            &cfg,
            wanted,
            reqwest::Method::GET,
            &["api", "v1", "tasks"],
            &[("scope", "reviewer"), ("page", "1"), ("page_size", "20")],
        ),
    );
    fn parse(v: Result<serde_json::Value, String>) -> Vec<BriefTask> {
        let body = match v {
            Ok(b) => b,
            Err(_) => return Vec::new(),
        };
        body["data"]["items"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| serde_json::from_value(x.clone()).ok())
                    .collect()
            })
            .unwrap_or_default()
    }
    // 定时任务:只看这条连接名下、开着、上次真的失败的。先落变量再借引用——load() 的临时值不能直接借。
    let jobs = crate::schedules::load();
    let failed_job = active_conn(&cfg, wanted).ok().and_then(|conn| {
        jobs.iter().find(|j| {
            j.connection == conn.name
                && j.enabled
                && j.last_run.as_ref().map(|r| r.status == "failed").unwrap_or(false)
        })
    });
    let cards = briefing_cards(
        &parse(overdue),
        &parse(due_soon),
        &parse(review),
        failed_job.map(|j| (j.title.as_str(), j.last_run.as_ref().map(|r| r.summary.as_str()).unwrap_or(""))),
    );
    Ok(Json(serde_json::json!({ "ok": true, "data": { "cards": cards } })))
}

// ── 云端搜索（⌘K 面板的「项目 / 云端任务」两组） ──────────────────────

#[derive(Deserialize)]
struct SearchProxyQuery {
    /// 搜索词（前端已 trim；这里再兜一遍）。
    q: Option<String>,
    /// 用哪条连接的身份。留空 = 第一条（界面上通常只有一条）。
    connection: Option<String>,
}

/// `GET /api/search` —— 代理后端 `GET /api/v1/search?q=`（项目 / 任务 / 用户 / 部门四组）。
///
/// 跟 `my_tasks` 同一个路子（`backend_call`）：**判据在后端**（按可见性过滤），agentd 不自己挑。
/// 上游挂了**不报错**：回 `{ok:false,error}`，面板照常显示一句「搜不到云端」而不是空列表。
///
/// ⚠️ `q` 必须编码：中文关键词直接拼进 query string 会被后端拒。编码在 [`join_url`] 里
/// 统一做（`query_pairs_mut()`），调用点只管给键值对。
async fn search_proxy(
    State(state): State<UiState>,
    Query(q): Query<SearchProxyQuery>,
) -> Result<Json<serde_json::Value>, Response> {
    let cfg = Config::load_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let wanted = crate::config::filled(q.connection.as_deref());
    let needle = q.q.as_deref().map(str::trim).unwrap_or("");
    if needle.is_empty() {
        // 空查询不打后端（面板空查询本来也不出云端组），回个空占位。
        return Ok(Json(serde_json::json!({ "ok": true, "data": null })));
    }
    Ok(Json(
        match backend_call(
            &cfg,
            wanted,
            reqwest::Method::GET,
            &["api", "v1", "search"],
            &[("q", needle)],
        )
        .await
        {
            Ok(v) => serde_json::json!({ "ok": true, "data": v.get("data").cloned() }),
            Err(why) => serde_json::json!({ "ok": false, "error": why }),
        },
    ))
}

// ── 右栏「知识库」面板：代理后端 wiki（列表 / 聚合 / 搜索 / 正文） ──────
//
// 跟 `my_tasks` / `search_proxy` 同一个路子（`backend_call`）：判据在后端
// （可见性、权限按连接 Key 所属用户过滤），agentd 不自己挑文档、不自己做权限。
// 上游挂了一律回 `{ok:false,error}` + HTTP 200，面板照常显示、给一句重试。

/// wiki 代理的统一响应：成功剥掉后端的 `meta`、只留 `data`（跟 `/api/search` 一致）。
fn wiki_reply(result: Result<serde_json::Value, String>) -> serde_json::Value {
    match result {
        Ok(v) => serde_json::json!({ "ok": true, "data": v.get("data").cloned() }),
        Err(why) => serde_json::json!({ "ok": false, "error": why }),
    }
}

#[derive(Deserialize)]
struct WikiListQuery {
    /// 用哪条连接的身份。留空 = 第一条。
    connection: Option<String>,
    /// project / global / department —— 跟网页端知识库同一口径，非法值回落 project。
    scope: Option<String>,
    /// 作用域 id（项目 uuid / 部门 uuid），留空 = 该 scope 下全部。
    scope_id: Option<String>,
}

/// `GET /api/wikis` —— 右栏「知识库」列表。代理后端 `GET /api/v1/wikis`。
async fn wikis_list(
    State(state): State<UiState>,
    Query(q): Query<WikiListQuery>,
) -> Result<Json<serde_json::Value>, Response> {
    let cfg = Config::load_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let wanted = crate::config::filled(q.connection.as_deref());
    let scope = match q.scope.as_deref().map(str::trim) {
        Some(v @ ("global" | "department")) => v,
        _ => "project",
    };
    let scope_id = crate::config::filled(q.scope_id.as_deref());
    let query: Vec<(&str, &str)> = match scope_id {
        Some(id) => vec![("scope", scope), ("scope_id", id)],
        None => vec![("scope", scope)],
    };
    Ok(Json(wiki_reply(
        backend_call(
            &cfg,
            wanted,
            reqwest::Method::GET,
            &["api", "v1", "wikis"],
            &query,
        )
        .await,
    )))
}

#[derive(Deserialize)]
struct WikiConnQuery {
    /// 用哪条连接的身份。留空 = 第一条。
    connection: Option<String>,
}

/// `GET /api/wikis/home` —— 右栏文档选择器的数据源。代理后端 `GET /api/v1/wikis/home`
/// 的九分组聚合（与我相关的高相关文档，天然就是「最近用得到的」），前端按 wiki_id 去重。
async fn wikis_home(
    State(state): State<UiState>,
    Query(q): Query<WikiConnQuery>,
) -> Result<Json<serde_json::Value>, Response> {
    let cfg = Config::load_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let wanted = crate::config::filled(q.connection.as_deref());
    Ok(Json(wiki_reply(
        backend_call(
            &cfg,
            wanted,
            reqwest::Method::GET,
            &["api", "v1", "wikis", "home"],
            &[],
        )
        .await,
    )))
}

#[derive(Deserialize)]
struct WikiSearchQuery {
    /// 用哪条连接的身份。留空 = 第一条。
    connection: Option<String>,
    /// 搜索词。⚠️ 后端参数名是 `keyword`（不是 `q`），这里做转名。
    q: Option<String>,
}

/// `GET /api/wikis/search?q=` —— 面板内搜索框 + @选择器过滤。代理后端
/// `GET /api/v1/wikis/search?keyword=`（后端参数名不同，此处转名，编码仍在 `join_url`）。
async fn wikis_search(
    State(state): State<UiState>,
    Query(q): Query<WikiSearchQuery>,
) -> Result<Json<serde_json::Value>, Response> {
    let cfg = Config::load_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let wanted = crate::config::filled(q.connection.as_deref());
    let needle = q.q.as_deref().map(str::trim).unwrap_or("");
    if needle.is_empty() {
        return Ok(Json(serde_json::json!({ "ok": true, "data": [] })));
    }
    Ok(Json(wiki_reply(
        backend_call(
            &cfg,
            wanted,
            reqwest::Method::GET,
            &["api", "v1", "wikis", "search"],
            &[("keyword", needle)],
        )
        .await,
    )))
}

#[derive(Deserialize)]
struct WikiContentQuery {
    /// 用哪条连接的身份。留空 = 第一条。
    connection: Option<String>,
}

/// `GET /api/wikis/{id}/content` —— 点开文档就地读正文。代理后端
/// `GET /api/v1/wikis/{wiki_id}/content`，返回的是纯 markdown（已屏蔽 CRDT）。
async fn wiki_content(
    State(state): State<UiState>,
    axum::extract::Path(id): axum::extract::Path<String>,
    Query(q): Query<WikiContentQuery>,
) -> Result<Json<serde_json::Value>, Response> {
    let cfg = Config::load_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let wanted = crate::config::filled(q.connection.as_deref());
    Ok(Json(wiki_reply(
        backend_call(
            &cfg,
            wanted,
            reqwest::Method::GET,
            &["api", "v1", "wikis", &id, "content"],
            &[],
        )
        .await,
    )))
}

// ── wiki 附件预览：把云端附件接到本机那套预览管线上 ──────────────────
//
// 网站端 `WikiAttachmentPreview.svelte` 是自己 fetch 字节 + mammoth/read-excel-file
// 在浏览器里解析。助手端不重复造这一套：这里按连接身份把后端公开下载端点代理下来，
// 落进会话工作目录的 `.projecty/wiki-preview/`，再直接复用 `files::preview`
// （docx/xlsx/pptx 走 OfficeCLI 真渲染，pdf/图/音视频走 `/api/fs/raw`）。
// 前端拿到的就是 `/api/fs/read` 同一份 `PreviewData`，跟工作区预览一起演化。

/// 后端 `WIKI_FILE_MAX_BYTES` 是 50MB；这里同一条线，别让一个超大附件把内存吃掉。
const WIKI_PREVIEW_MAX: usize = 50 * 1024 * 1024;
/// 预览缓存最多留几个附件（按 file_id 一个文件，重复打开直接覆盖）。
const WIKI_PREVIEW_KEEP: usize = 32;

/// 附件显示名 → 落盘扩展名。**只留 ascii 字母数字**，挡住 `../` / 路径穿越 / 奇怪字符。
/// 认不出来就 `bin`（`files::preview` 会归 Unsupported，界面照常给一句人话）。
fn wiki_preview_ext(name: Option<&str>) -> String {
    let ext = name
        .and_then(|n| n.rsplit_once('.'))
        .map(|(_, e)| e.trim())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext.is_empty() || ext.len() > 8 || !ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return "bin".to_owned();
    }
    ext
}

/// 流式下载并卡死上限 —— 不信 Content-Length，超了立刻断流。
async fn wiki_preview_download(
    cfg: &Config,
    wanted: Option<&str>,
    id: &str,
) -> Result<Vec<u8>, String> {
    let conn = active_conn(cfg, wanted)?;
    let base = crate::config::resolve_api_url(&conn, &cfg.api_url);
    let url = join_url(base, &["api", "v1", "wiki", "files", id, "content"], &[])?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("HTTP 客户端创建失败：{e}"))?;
    let mut resp = client
        .get(url)
        .header("X-API-Key", conn.api_key.trim())
        .send()
        .await
        .map_err(network_error)?;
    let status = resp.status();
    if !status.is_success() {
        let code = status.as_u16();
        let body = resp.text().await.unwrap_or_default();
        tracing::warn!(status = code, body = %body, "代理 wiki 附件失败");
        return Err(match code {
            404 | 410 => "附件不存在或已被清理".to_owned(),
            401 | 403 => "API Key 无效或没有权限".to_owned(),
            _ => format!("后端返回了错误（HTTP {code}）"),
        });
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(network_error)? {
        if bytes.len().saturating_add(chunk.len()) > WIKI_PREVIEW_MAX {
            return Err("附件太大了，不在这里预览".to_owned());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// 按修改时间淘汰最旧的预览缓存。失败就留着（清理是尽力而为，不该把预览弄挂）。
fn prune_wiki_previews(root: &Path) {
    let dir = root.join(".projecty").join("wiki-preview");
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<_> = rd
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
        .filter_map(|e| e.metadata().ok().and_then(|m| m.modified().ok().map(|t| (t, e.path()))))
        .collect();
    if files.len() <= WIKI_PREVIEW_KEEP {
        return;
    }
    files.sort_by_key(|(t, _)| *t);
    let drop_n = files.len() - WIKI_PREVIEW_KEEP;
    for (_, p) in files.into_iter().take(drop_n) {
        let _ = std::fs::remove_file(p);
    }
}

#[derive(Deserialize)]
struct WikiFilePreviewQuery {
    /// 用哪条连接的身份。留空 = 第一条。
    connection: Option<String>,
    /// 这次会话的工作目录（绝对路径）—— 预览缓存落在它的 `.projecty/wiki-preview/` 下。
    dir: String,
    /// 附件显示名，只用来取扩展名（落盘名只有 UUID）。
    name: Option<String>,
}

/// `GET /api/wiki/files/{id}/preview?dir=…&name=…` —— 附件弹窗的数据源。
///
/// 上游挂了跟别的 wiki 接口一个口径：HTTP 200 + `{ok:false,error}`，弹窗里给一句重试。
/// 参数本身不合法才回真 4xx。
async fn wiki_file_preview(
    State(state): State<UiState>,
    axum::extract::Path(id): axum::extract::Path<String>,
    Query(q): Query<WikiFilePreviewQuery>,
) -> Result<Json<serde_json::Value>, Response> {
    // UUID 不只是「格式洁癖」：它同时是缓存文件名，放任意串进来就能写穿目录。
    let Ok(file_id) = uuid::Uuid::parse_str(id.trim()) else {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            anyhow::anyhow!("附件 ID 不对"),
        ));
    };
    let root = fs_root(&q.dir)?;
    let cfg = Config::load_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let wanted = crate::config::filled(q.connection.as_deref());
    let bytes = match wiki_preview_download(&cfg, wanted, &file_id.to_string()).await {
        Ok(b) => b,
        Err(why) => return Ok(Json(serde_json::json!({ "ok": false, "error": why }))),
    };

    let ext = wiki_preview_ext(q.name.as_deref());
    let file_name = format!("{file_id}.{ext}");
    let rel = format!(".projecty/wiki-preview/{file_name}");
    let abs = root.join(".projecty").join("wiki-preview").join(&file_name);
    let size = bytes.len();
    let root_for_preview = root.clone();
    let rel_for_preview = rel.clone();
    let pv = tokio::task::spawn_blocking(move || -> Result<serde_json::Value, String> {
        if let Some(parent) = abs.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("建预览缓存目录失败：{e}"))?;
        }
        std::fs::write(&abs, &bytes).map_err(|e| format!("存预览缓存失败：{e}"))?;
        prune_wiki_previews(&root_for_preview);
        let pv = crate::files::preview(&root_for_preview, &rel_for_preview)?;
        serde_json::to_value(pv).map_err(|e| format!("预览结果转 JSON 失败：{e}"))
    })
    .await
    .map_err(|e| {
        fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            anyhow::anyhow!("预览的后台任务挂了：{e}"),
        )
    })?;
    let mut data = match pv {
        Ok(v) => v,
        Err(why) => return Ok(Json(serde_json::json!({ "ok": false, "error": why }))),
    };
    if let Some(o) = data.as_object_mut() {
        o.insert("rel".into(), serde_json::json!(rel));
        o.insert("size".into(), serde_json::json!(size));
    }
    Ok(Json(serde_json::json!({ "ok": true, "data": data })))
}

// ── 验证 API Key ────────────────────────────────────────────────────

#[derive(Deserialize)]
struct VerifyReq {
    api_url: String,
    api_key: String,
}

#[derive(Serialize)]
struct VerifyResp {
    ok: bool,
    message: String,
}

/// 真打一次事件通道 —— 不是「格式看起来对」，而是**这个 Key 现在能不能拉到事件**。
async fn verify(Json(req): Json<VerifyReq>) -> Result<Json<VerifyResp>, Response> {
    let base = req.api_url.trim().trim_end_matches('/').to_owned();
    let key = req.api_key.trim().to_owned();
    let resp = |ok: bool, message: &str| {
        Json(VerifyResp {
            ok,
            message: message.to_owned(),
        })
    };

    if base.is_empty() {
        return Ok(resp(false, "先填服务器地址。"));
    }
    if key.is_empty() {
        return Ok(resp(false, "先填 API Key。"));
    }

    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
    {
        Ok(c) => c,
        Err(e) => return Ok(resp(false, &format!("HTTP 客户端创建失败：{e}"))),
    };
    let url = format!("{base}/api/v1/agent/events?wait=0");
    match client.get(&url).header("X-API-Key", &key).send().await {
        Ok(r) if r.status().is_success() => Ok(resp(true, "Key 有效，事件通道可达。")),
        Ok(r) => {
            let code = r.status().as_u16();
            let body = r.text().await.unwrap_or_default();
            let body = body.trim();
            let hint = match code {
                401 => "Key 无效或已吊销。",
                403 => "Key 有效，但没有权限。",
                404 => "服务器上没有事件通道端点，先升级Projecty。",
                _ => "服务器返回了错误。",
            };
            Ok(resp(false, &format!("{hint}（HTTP {code}）{body}")))
        }
        Err(e) => Ok(resp(false, &network_error(e))),
    }
}

// ── MCP Adapter 状态 / 安装 ─────────────────────────────────────────

#[derive(Serialize)]
struct McpStatus {
    path: String,
    installed: bool,
    /// 本地二进制版本（`projecty-mcp --version`；读不出来 ⇒ None）。
    local_version: Option<String>,
}

/// 从 `projecty-mcp --version` 的输出抠版本号。clap 打印格式 "projecty-mcp vX.Y" ⇒ 取最后一个
/// 空白分隔的 token。空输出 / 全空白 ⇒ None。
fn parse_version_output(text: &str) -> Option<String> {
    let v = text.split_whitespace().next_back()?.trim();
    if v.is_empty() {
        None
    } else {
        Some(v.to_owned())
    }
}

/// 跑 `projecty-mcp --version` 拿本地版本。旧二进制（2026.10 前）没这个 flag ⇒ clap exit 2
/// 快速报错 ⇒ None；stdin null + 3 秒超时兜底「万一挂住」。
async fn mcp_local_version(path: &Path) -> Option<String> {
    let fut = crate::spawn::tok_cmd(path)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .output();
    let out = tokio::time::timeout(Duration::from_secs(3), fut)
        .await
        .ok()?
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_version_output(&String::from_utf8_lossy(&out.stdout))
}

/// 只报**本地**状态：装没装、版本多少。
///
/// 升级不归这里管 —— 适配器自己被客户端拉起时会比版本、替换自己
/// （`mcp-adapter/src/selfupdate.rs`）。界面再自己拉一遍远端版本只会变成
/// 第二套实现，而且**覆盖不到只接 MCP、从不打开界面的用户**。
/// `GET /api/assistant/mcp-servers` —— 现连一遍用户配的 MCP server，报告状态。
///
/// 身份取第一条连接（多连接时探测结果只代表「配置里写的那套」—— 这是个连通性自检，
/// 不是某轮执行的实况；第三方 server 不依赖身份，Projecty那条不在用户配置列表里显示）。
/// 每条 server 内部有 12 秒超时（见 `assistant::probe_mcp_servers`），一条挂住不拖垮别的。
async fn assistant_mcp_servers(
    State(state): State<UiState>,
) -> Result<Json<Vec<crate::assistant::McpProbe>>, Response> {
    let cfg = Config::load_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let identity = match cfg.connection.first() {
        Some(c) => crate::assistant::AgentIdentity {
            api_key: c.api_key.clone(),
            api_url: crate::config::resolve_api_url(c, &cfg.api_url).to_owned(),
        },
        None => crate::assistant::AgentIdentity {
            api_key: String::new(),
            api_url: String::new(),
        },
    };
    let cwd = cfg.connection.first().and_then(conn_dir).map(PathBuf::from);
    Ok(Json(
        crate::assistant::probe_mcp_servers(&cfg.assistant.mcp_servers, &identity, cwd.as_deref())
            .await,
    ))
}

async fn mcp_status() -> Json<McpStatus> {
    let local = clients::mcp_dest();
    let installed = local.exists();
    let local_version = if installed {
        mcp_local_version(&local).await
    } else {
        None
    };
    Json(McpStatus {
        path: local.display().to_string(),
        installed,
        local_version,
    })
}

// ── 版本与自更新 ────────────────────────────────────────────────────

#[derive(Serialize)]
struct VersionResp {
    projecty_version: String,
    /// 当前正在跑的 agentd 二进制的真实路径 —— 自我更新时覆盖它。
    exe_path: String,
    /// 官方更新通道最近发现的新版本（None = 没发现过 / 已升级完）。
    /// 主界面顶部的更新提示条消费它（用户 2026-11-18：不用进设置就能看到新版本）。
    #[serde(skip_serializing_if = "Option::is_none")]
    update: Option<UpdateHint>,
}

#[derive(Serialize)]
struct UpdateHint {
    version: String,
    requires_full_install: bool,
    /// true = 已换入，重启生效；false = 还没换入（需要完整安装 / 下载中）。
    installed: bool,
    at: String,
}

async fn get_version() -> Json<VersionResp> {
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "<unknown>".to_owned());
    let update = crate::updater::vendor_seen().map(|seen| UpdateHint {
        version: seen.version,
        requires_full_install: seen.requires_full_install,
        installed: seen.installed,
        at: seen.at,
    });
    Json(VersionResp {
        projecty_version: crate::version::VERSION.to_owned(),
        exe_path: exe,
        update,
    })
}

/// 让**已经跑着的那个**实例把配置窗口弹到前面来（「双击第二次」时用，见 `existing_instance`）。
///
/// ⚠️ 这个路由**故意不要 token** —— 新起的进程拿不到旧进程那个随机 token。
///    代价是得防 CSRF，所以要求一个**自定义请求头**：浏览器发自定义头会先发 CORS 预检，
///    而这里不答预检，网页就没法靠 CSRF 把窗口弹出来。
async fn activate(headers: HeaderMap) -> Response {
    if !from_local_cli(&headers) {
        return (StatusCode::BAD_REQUEST, "缺少 X-Projecty-Activate").into_response();
    }
    // 只有「有真窗口」的平台有窗口可弹（macOS / Windows，见 `main.rs` 的 `mod gui` 门禁）；
    // Linux 走「打开浏览器」，那边没有我们能控制的窗口，当成功返回即可。
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    crate::gui::activate();
    // 窗口正被拉到前面 ⇒ 顺手扫一次配置（人在外面手改了文件的话，这会儿生效）。
    crate::signal_config_reload();
    (StatusCode::OK, "ok").into_response()
}

/// 让正在运行的 agentd 退出。
///
/// ⚠️ 这条路由主要给 **Linux / Windows** 用：GUI 只在 macOS 上编，那两个平台没有菜单栏
/// 图标，用户关掉浏览器窗口后就再没有「退出」入口了 —— 界面里那个按钮和 `agentd --quit`
/// 都打到这里。
///
/// ⚠️ 和 `/api/activate` 一样**故意不要 token**（`agentd --quit` 拿不到运行中那个随机
/// token），靠 `LOCAL_HEADER` 挡跨站请求。
async fn quit(headers: HeaderMap) -> Response {
    if !from_local_cli(&headers) {
        return (StatusCode::BAD_REQUEST, "缺少 X-Projecty-Activate").into_response();
    }
    tracing::info!("收到退出请求，停止接活");
    // 先把响应发回去再退 —— 否则调用方只会看到「连接被重置」，以为没退成。
    tokio::spawn(async {
        // 助手起的常驻进程（dev server 之类）得跟着收掉：它们是本进程的子进程，
        // 不杀就成孤儿留在后台。
        crate::background::stop_all().await;
        tokio::time::sleep(Duration::from_millis(250)).await;
        std::process::exit(0);
    });
    (StatusCode::OK, "ok").into_response()
}

/// 这个请求是「本机命令行 / 界面按钮」发的吗（而不是某个网页）？
fn from_local_cli(headers: &HeaderMap) -> bool {
    headers.contains_key(LOCAL_HEADER)
}

#[derive(Serialize)]
struct SelfUpdateResp {
    ok: bool,
    message: String,
}

// ── 下载进度（设置页那两个「更新」按钮）──────────────────────────────
//
// 为什么要有它：`/api/mcp/install` 和 `/api/self-update` 都是**下载完才回话**的，
// 等响应那几十秒里按钮上只能写「下载中…」这种没有信息量的字。用户 2026-10-18：
// 「更好的做法是把下载进度做到按钮里」⇒ 下载时把「已下 / 总大小」记在这里，
// 页面在等响应期间每 200ms 读一次，直接画在按钮上。
//
// ⚠️ 全局一份、不是每请求一份：两个按钮都在设置页，点一个就把自己禁掉，
//    不会真的并发两个下载（真并发了也只会互相覆盖数字，不会出错）。
// ⚠️ `active` 只覆盖**下载那一段**：写盘那几步没有字节数可报，就别假装有进度。

#[derive(Clone, Copy)]
struct DlProg {
    active: bool,
    /// `"mcp"` / `"agentd"` —— 页面据此只画「自己点的那个」按钮。
    kind: &'static str,
    done: u64,
    /// `0` = 服务器没给 `Content-Length`（页面就只报「已下多少」）。
    total: u64,
}

impl DlProg {
    /// 「没在下载」。`const` 可构造（`&'static str` 允许）⇒ 不用 `OnceLock` 那一套，
    /// 初始化 / 中毒兜底 / 复位都读这一份，别在几处各写一遍字面量。
    const IDLE: DlProg = DlProg {
        active: false,
        kind: "",
        done: 0,
        total: 0,
    };
}

static DL_PROG: Mutex<DlProg> = Mutex::new(DlProg::IDLE);

/// 拿进度锁。**中毒也照用**（`unwrap_or_else(|e| e.into_inner())`）。
///
/// 跨线程 panic 把锁标成 poisoned，只说明「上一次持锁的线程炸了」，不说明这份进度坏了：
/// 它只是按钮上的四个数字，没有跨字段不变量，读回一个半新的值最多显示一拍旧数字，
/// 下一拍 `dl_step` 就盖掉了。跟 `im::state::file_gate` / `history::gate` 同一个口径 ——
/// 同一个仓库里别留两种态度（2026-11-14 用户：「两套做法并存，出问题连查都难查」）。
fn dl_gate() -> std::sync::MutexGuard<'static, DlProg> {
    DL_PROG.lock().unwrap_or_else(|e| e.into_inner())
}

fn dl_start(kind: &'static str, total: u64) {
    *dl_gate() = DlProg {
        active: true,
        kind,
        done: 0,
        total,
    };
}

fn dl_step(done: u64) {
    dl_gate().done = done;
}

fn dl_finish() {
    *dl_gate() = DlProg::IDLE;
}

fn dl_snapshot() -> DlProg {
    *dl_gate()
}

#[derive(Serialize)]
struct DlResp {
    active: bool,
    kind: String,
    done: u64,
    total: u64,
}

/// `GET /api/update/progress` —— 现在有没有在下载、下了多少。
async fn update_progress() -> Result<Json<DlResp>, Response> {
    let p = dl_snapshot();
    Ok(Json(DlResp {
        active: p.active,
        kind: p.kind.to_owned(),
        done: p.done,
        total: p.total,
    }))
}

/// 带进度的下载：逐块读，边读边把「已下 / 总大小」记进 `DL_PROG`。
///
/// ⚠️ 原来两个调用点都是 `resp.bytes()` —— 一次性收完，中途**没有任何可观测的东西**。
///    这里换成 `resp.chunk()` 循环（reqwest 不需要 `stream` feature），边收边报。
/// ⚠️ 不管成功失败都 `dl_finish()`：不关掉的话按钮上的进度条会永远停在那儿。
async fn download_with_progress(
    client: &reqwest::Client,
    url: &str,
    kind: &'static str,
    err_prefix: &str,
) -> Result<(Vec<u8>, Option<String>), String> {
    let mut resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| {
            // reqwest 那句 `error sending request for url (…)` 只说了「没送出去」，
            // 不说该动哪里 —— 补一个动作（2026-11-07 Windows 实测就卡在这句上）。
            format!("{err_prefix}：{e}，连不上 {url}，到 设置 → 服务器 核对地址")
        })?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("{err_prefix}（服务器回了 {status}）"));
    }
    // 后端在二进制下载响应里带 X-Projecty-Version（serve_platform_binary）。
    // 自更新状态机要用它做 pending / attempt / 失败计数的版本标识；
    // 老后端没有这个头 → None，调用方回落兜底值。
    let server_version = resp
        .headers()
        .get("x-projecty-version")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let total = resp.content_length().unwrap_or(0);
    dl_start(kind, total);
    let mut out: Vec<u8> = Vec::with_capacity(total.min(64 * 1024 * 1024) as usize);
    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                out.extend_from_slice(&chunk);
                dl_step(out.len() as u64);
            }
            Ok(None) => break,
            Err(e) => {
                dl_finish();
                return Err(format!("读取下载内容失败：{e}"));
            }
        }
    }
    dl_finish();
    Ok((out, server_version))
}

/// 自我更新：从后端拉对应平台的 agentd 二进制，原地覆盖当前正在跑的文件。
/// Unix 上 rm(老) + mv(新) 是安全的 —— 老进程继续跑到自然退出（重启后用新的）。
/// 不做自动重启 —— 用户自己决定什么时候重启。
async fn self_update(State(state): State<UiState>) -> Result<Json<SelfUpdateResp>, Response> {
    // 从配置文件里拿 api_url（还没 poll 过时也有配置可用）。
    let cfg = match crate::config::Config::load_or_default(&state.config_path) {
        Ok(c) => c,
        Err(e) => {
            return Ok(Json(SelfUpdateResp {
                ok: false,
                message: format!("读配置文件失败：{e}"),
            }));
        }
    };
    // 没连接也能更新：下载地址本来就是顶层 `api_url`（install.sh 预填的是「从哪台服务器装的」）。
    // 原来这里要求「先有连接」，零连接的本地工作台会被迫编一条假连接才能升级。
    let conn = cfg
        .connection
        .first()
        .cloned()
        .unwrap_or_else(crate::config::Connection::local);
    // ⚠️ 唯一出口 `config::resolve_api_url`：连接级 `api_url` 优先，否则回落**顶层**
    //    `Config.api_url`；两边都空还会回落内置默认地址（不会返回空串）。
    let base = crate::config::resolve_api_url(&conn, &cfg.api_url);

    let Some(plat) = platform() else {
        return Ok(Json(SelfUpdateResp {
            ok: false,
            message: "这个平台暂时没有对应的Projecty Agent二进制。".to_owned(),
        }));
    };

    let exe_path = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            return Ok(Json(SelfUpdateResp {
                ok: false,
                message: format!("拿不到Projecty Agent自身的路径：{e}。请手动执行 install.sh 覆盖。"),
            }));
        }
    };

    // ⚠️ 提示从哪来，就从哪装：后台发现的新版来自官方更新通道 ⇒ 点击「更新」也从官方更新通道下载，
    //    避免「提示 A 版、实际装服务器上的 B 版」。没有厂商提示时回落客户服务器通道
    //    （离线部署连不上官方发布源，这条路必须留）。
    let manifest_url = crate::updater::vendor_manifest_url(&state.config_path);
    if crate::updater::vendor_seen().is_some() && !manifest_url.is_empty() {
        use crate::updater::VendorOutcome;
        match crate::updater::install_vendor(&manifest_url).await {
            VendorOutcome::Installed(v) => {
                // Windows：install_now 已 spawn 分离 cmd 等本进程退出后覆盖 exe，
                // 这里必须先收掉后台常驻进程再退出，否则 cmd 一直等、替换不生效。
                if cfg!(target_os = "windows") {
                    tokio::spawn(async {
                        crate::background::stop_all().await;
                        tokio::time::sleep(Duration::from_millis(600)).await;
                        std::process::exit(0);
                    });
                }
                return Ok(Json(SelfUpdateResp {
                    ok: true,
                    message: if cfg!(target_os = "windows") {
                        format!("已更新到 {v}，正在重启（几秒钟）。")
                    } else {
                        format!("已更新到 {v}，重启Projecty Agent生效。")
                    },
                }))
            }
            VendorOutcome::NeedsFullInstall(v) => {
                return Ok(Json(SelfUpdateResp {
                    ok: false,
                    message: format!(
                        "新版本 {v} 包含伴随文件变更，没法自动换入。请重新运行安装命令升级。"
                    ),
                }))
            }
            VendorOutcome::UpToDate => {
                return Ok(Json(SelfUpdateResp {
                    ok: true,
                    message: "已经是最新版本。".to_owned(),
                }))
            }
            VendorOutcome::Unavailable(reason) => {
                // 官方更新通道这会儿连不上/验签失败：回落到客户服务器通道再试一次。
                tracing::debug!(%reason, "官方更新通道更新不可用，回落客户服务器通道");
            }
            VendorOutcome::FoundNew(_) => {
                // install 阶段不会返回 FoundNew；真出现了也当不可用回落。
                tracing::debug!("安装阶段收到 FoundNew（不符合预期），回落客户服务器通道");
            }
        }
    }

    // ⚠️ 消息整条由 `do_self_update` 给：POSIX 是「已覆盖，请重启」，Windows 是「已下载，正在重启」
    //    —— 两边要做的事根本不一样，别在这儿统一拼后缀。
    match do_self_update(&base, plat, &exe_path).await {
        Ok(msg) => Ok(Json(SelfUpdateResp {
            ok: true,
            message: msg,
        })),
        Err(msg) => Ok(Json(SelfUpdateResp {
            ok: false,
            message: msg,
        })),
    }
}

async fn do_self_update(base: &str, plat: &str, exe_path: &Path) -> Result<String, String> {
    // ⚠️ 路径必须与后端 `agent_skills/routes.rs` 一致：现在的下载端点是
    //    `/agent-skills/projecty`。早期叫 `agentd`，改名后这里没跟上会让自更新 404。
    let url = join_url(
        base,
        &["api", "v1", "agent-skills", "projecty"],
        &[("platform", plat)],
    )?;
    // ── macOS / Linux：原地换文件是安全的（老进程继续跑，下次启动用新的）。
    // 安装脚本只往用户可写的目录装，所以这里永远不需要提权；老版本若装在
    // root 所有的目录，给出明确的安装命令，让用户迁到用户目录，而不是弹授权框。
    let parent = exe_path.parent().unwrap_or_else(|| Path::new("."));
    if !dir_writable(parent) {
        return Err(format!(
            "{} 不可写，没法自更新。重新跑一遍安装命令（会把文件装到 ~/.projecty/bin）：\n  curl -fsSL {base}/api/v1/agent-skills/projecty/install.sh | sh",
            parent.display()
        ));
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|e| format!("HTTP 客户端创建失败：{e}"))?;
    let (bytes, server_version) =
        download_with_progress(&client, url.as_str(), "projecty", "下载失败").await?;
    if bytes.is_empty() {
        return Err("服务器返回空文件".to_owned());
    }

    // 版本标识：优先响应头 X-Projecty-Version；老后端没有这个头时回落 "unknown"
    // （只影响失败计数的分组精度，不影响换入正确性 —— 认领校验走的是 sha256）。
    let version = server_version
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "unknown".to_owned());

    // 落 staged 文件（~/.projecty/update/projecty-<version>），算 sha256。
    let (staged, sha) = crate::updater::stage_download(&version, &bytes)?;

    // 换入交给 updater 状态机：备份 previous → 写 pending → 覆盖 exe（POSIX）/
    // 分离 cmd 延迟覆盖（Windows）。attempt 由新版本下次启动时自己认领。
    let message = crate::updater::install_now(exe_path, &version, plat, &staged, &sha, "server")?;

    // ⚠️ Windows 必须先退出，那条分离 cmd 才搬得动这个文件。
    if cfg!(target_os = "windows") {
        tokio::spawn(async {
            // 后台常驻进程先收掉（同 `quit`：不收就成孤儿）
            crate::background::stop_all().await;
            tokio::time::sleep(Duration::from_millis(600)).await;
            std::process::exit(0);
        });
        return Ok(format!(
            "{message}\n若一直打不开，重新跑一遍安装命令：\n irm {base}/api/v1/agent-skills/projecty/install.ps1 | iex"
        ));
    }

    Ok(message)
}

/// 下载服务器上**同版本**的 MCP Adapter 并覆盖本地那份。

#[derive(Serialize)]
struct InstallResp {
    ok: bool,
    message: String,
}

#[derive(Deserialize)]
struct InstallReq {
    api_url: String,
}

/// 下载服务器上**同版本**的 MCP Adapter 并覆盖本地那份。
///
/// 整个过程**不需要提权**：目标在用户自己的 `~/.projecty/bin/`（`clients::mcp_dest()`），
/// 下载落在 `~/.projecty/tmp/`，最后一步是同一文件系统上的 rename。
/// 装在这儿是为了让适配器能原地替换自己（客户端每次拉起时自检更新）。
async fn mcp_install(Json(req): Json<InstallReq>) -> Result<Json<InstallResp>, Response> {
    let base = req.api_url.trim().trim_end_matches('/').to_owned();
    if base.is_empty() {
        return Ok(Json(InstallResp {
            ok: false,
            message: "先填服务器地址。".to_owned(),
        }));
    }
    let Some(plat) = platform() else {
        return Ok(Json(InstallResp {
            ok: false,
            message:
                "这个平台没有对应的 MCP 插件（目前提供 macOS arm64/x64、Windows x64、Linux x64）。"
                    .to_owned(),
        }));
    };

    match install_mcp(&base, plat).await {
        Ok(msg) => Ok(Json(InstallResp {
            ok: true,
            message: msg,
        })),
        Err(msg) => Ok(Json(InstallResp {
            ok: false,
            message: msg,
        })),
    }
}

async fn install_mcp(base: &str, plat: &str) -> Result<String, String> {
    let url = join_url(
        base,
        &["api", "v1", "agent-skills", "mcp-adapter"],
        &[("platform", plat)],
    )?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|e| format!("HTTP 客户端创建失败：{e}"))?;
    // 带进度下载（设置页那个按钮要显示百分比，见 `download_with_progress`）。
    let (bytes, _) = download_with_progress(&client, url.as_str(), "mcp", "下载失败").await?;
    if bytes.is_empty() {
        return Err("服务器返回空文件".to_owned());
    }

    let tmp_dir = crate::home_dir().join(".projecty").join("tmp");
    std::fs::create_dir_all(&tmp_dir)
        .map_err(|e| format!("创建 {} 失败：{e}", tmp_dir.display()))?;
    let tmp = tmp_dir.join("projecty-mcp.new");
    // ⚠️ 先删再写：就地截断会保留旧文件的扩展属性（macOS 的 com.apple.quarantine 会让
    //    新二进制被 Gatekeeper 静默杀掉，退出码 137、零输出）。
    let _ = std::fs::remove_file(&tmp);
    std::fs::write(&tmp, &bytes).map_err(|e| format!("写入 {} 失败：{e}", tmp.display()))?;
    set_exec(&tmp);

    let dst = clients::mcp_dest();
    std::fs::create_dir_all(dst.parent().unwrap_or_else(|| Path::new(".")))
        .map_err(|e| format!("创建安装目录失败：{e}"))?;
    move_into(&tmp, &dst)?;
    Ok("MCP 插件已安装，重启Projecty Agent后生效。".to_owned())
}

/// `POST /api/office/locate` —— 预览里选中的段落 ⇒ OfficeCLI 的精确段落路径。
///
/// 为什么需要后端跑这一趟：pptx 渲染页的 `data-path` 只到形状 / 组合
/// （`/slide[4]/group[@id=5]`），段落本身没有锚；而 OfficeCLI 编辑认的是
/// `…/shape[@id=10]/paragraph[2]`。前端只能在「第几页」这一层说话 ⇒ agent 拿到
/// 「第 4 页 + 原文」就会整页重写（2026-10-27 用户报）。这里用同一份
/// `query paragraph` 把「容器 + 第几段」换成它自己认的路径，chip 里带上，
/// 模型就能只改那一段。
///
/// 查不到（OfficeCLI 不在 / 文件坏了 / 对不上）回 `{paths: []}`，
/// 前端退回「第 N 页」—— 宁可少一句定位，也不给一个假路径。
#[derive(Deserialize, Clone)]
struct OfficeAnchorBody {
    /// 渲染页里容器（形状 / 组合）的 `data-path`；空 = 不限定
    #[serde(default)]
    hint: String,
    /// 容器里的第几段（1 起）；0 = 不知道
    #[serde(default)]
    n: usize,
    /// 那一段的完整原文（序数对不上时兜底）
    #[serde(default)]
    text: String,
}

#[derive(Deserialize)]
struct OfficeLocateBody {
    /// 这次会话的工作目录（**绝对路径**）
    dir: String,
    /// 相对工作目录的文档路径
    path: String,
    start: OfficeAnchorBody,
    #[serde(default)]
    end: Option<OfficeAnchorBody>,
}

async fn office_locate(
    Json(b): Json<OfficeLocateBody>,
) -> Result<Json<serde_json::Value>, Response> {
    let root = fs_root(&b.dir)?;
    let path = crate::files::resolve(&root, &b.path)
        .map_err(|e| fail(StatusCode::BAD_REQUEST, anyhow::anyhow!(e)))?;
    let end = b.end.clone().unwrap_or_else(|| b.start.clone());
    let to_anchor = |a: OfficeAnchorBody| crate::office::ParaAnchor {
        hint: a.hint,
        n: a.n,
        text: a.text,
    };
    let start = to_anchor(b.start);
    let end = to_anchor(end);
    let paths = tokio::task::spawn_blocking(move || {
        crate::office::locate_paragraphs(&path, &start, &end).unwrap_or_default()
    })
    .await
    .map_err(|e| {
        fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            anyhow::anyhow!("定位段落的后台任务挂了：{e}"),
        )
    })?;
    Ok(Json(serde_json::json!({ "paths": paths })))
}

/// 把下载好的临时文件放到目标位置 —— **rename，不是 copy**。
///
/// 就地写正在运行的二进制会 ETXTBSY（Linux）；rename 只换目录项，老进程继续持有旧 inode。
/// 临时文件在 `~/.projecty/tmp/`、目标在 `~/.projecty/bin/`，同一个文件系统。
fn move_into(src: &Path, dst: &Path) -> Result<(), String> {
    if let Err(e) = std::fs::rename(src, dst) {
        // Windows：正在运行的 exe 不能覆盖，但可以改名让位（同适配器自更新的做法）。
        if !cfg!(target_os = "windows") {
            return Err(format!("覆盖 {} 失败：{e}", dst.display()));
        }
        let old = dst.with_file_name(format!(".projecty-old-exe.{}", std::process::id()));
        let _ = std::fs::remove_file(&old);
        std::fs::rename(dst, &old).map_err(|e| format!("挪开旧文件失败：{e}"))?;
        std::fs::rename(src, dst).map_err(|e| {
            let _ = std::fs::rename(&old, dst);
            format!("覆盖 {} 失败：{e}", dst.display())
        })?;
        let _ = std::fs::remove_file(&old);
    }
    set_exec(dst);
    Ok(())
}

fn set_exec(p: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755));
    }
    #[cfg(not(unix))]
    let _ = p;
}

fn dir_writable(dir: &Path) -> bool {
    let probe = dir.join(".projecty-probe");
    match std::fs::File::create(&probe) {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// 本机对应的客户端分发平台标识 —— 唯一实现在 `updater::platform_key`，
/// 这里只留个转发，避免两份判断将来漂移。
fn platform() -> Option<&'static str> {
    crate::updater::platform_key()
}


// ── 配置 AI 客户端 ──────────────────────────────────────────────────

#[derive(Serialize)]
struct ClientsResp {
    clients: Vec<clients::ClientStatus>,
    /// 界面里预填的适配器路径（优先报真正在用的那份）。
    mcp_path: String,
}

async fn list_clients() -> Result<Json<ClientsResp>, Response> {
    Ok(Json(ClientsResp {
        clients: clients::statuses(),
        mcp_path: clients::mcp_dest().display().to_string(),
    }))
}

#[derive(Deserialize)]
struct ConfigureReq {
    client: String,
    api_url: String,
    api_key: String,
    /// 适配器路径（界面从 `/api/mcp` 拿到的那份）。空则用默认值。
    #[serde(default)]
    mcp_path: Option<String>,
}

#[derive(Serialize)]
struct ConfigureResp {
    ok: bool,
    message: String,
}

#[derive(Deserialize)]
struct McpPlanReq {
    client: String,
    api_url: String,
    api_key: String,
    #[serde(default)]
    mcp_path: Option<String>,
}

/// `POST /api/mcp/plan` —— 接入 MCP 前的**预演**：改哪个文件、会新建还是合并、
/// 现在能不能解析、写进去什么、路径怎么定下来的。**一个字节都不写**。
///
/// ⚠️ 走 POST 不走 GET：`api_key` 要出现在请求体里，不能塞进 query（会被日志和
///    浏览器历史记下来）。
async fn mcp_plan(Json(req): Json<McpPlanReq>) -> Result<Json<clients::McpPlan>, Response> {
    clients::plan(
        &req.client,
        &req.api_url,
        &req.api_key,
        req.mcp_path.as_deref().unwrap_or_default(),
    )
    .map(Json)
    .map_err(|e| fail(StatusCode::BAD_REQUEST, e))
}

/// 把 `projecty` 这条 MCP server 写进某个客户端的配置文件。
/// 只 merge 不覆盖、写前备份、解析不了就不动 —— 细节见 `clients.rs`。
async fn configure_client(Json(req): Json<ConfigureReq>) -> Result<Json<ConfigureResp>, Response> {
    let mcp_path = req.mcp_path.unwrap_or_default();
    let resp = match clients::configure(&req.client, &req.api_url, &req.api_key, &mcp_path) {
        Ok(message) => ConfigureResp { ok: true, message },
        Err(e) => ConfigureResp {
            ok: false,
            message: format!("{e:#}"),
        },
    };
    if resp.ok {
        tracing::info!(client = %req.client, "已把 projecty 写进客户端配置");
    }
    Ok(Json(resp))
}

#[derive(Deserialize)]
struct OpenClientReq {
    client: String,
}

/// 唤起桌面版客户端（`clients::open_app`）—— 桌面版唯一的那条路：Projecty把 MCP 配置写好、
/// 把 App 打开，人在里面人工用。没有命令行入口的客户端（Claude Desktop / Windsurf /
/// Trae / WorkBuddy 桌面版）都走这里。
async fn open_client(Json(req): Json<OpenClientReq>) -> Result<Json<ConfigureResp>, Response> {
    let resp = match clients::open_app(&req.client) {
        Ok(bundle) => {
            tracing::info!(client = %req.client, bundle = %bundle.display(), "已唤起桌面版客户端");
            ConfigureResp {
                ok: true,
                message: format!("已打开 {}", bundle.display()),
            }
        }
        Err(e) => ConfigureResp {
            ok: false,
            message: format!("{e:#}"),
        },
    };
    Ok(Json(resp))
}

// ── 运行状态 ────────────────────────────────────────────────────────

async fn get_status(
    State(state): State<UiState>,
) -> Result<Json<crate::status::Snapshot>, Response> {
    // 额度要读配置：全局值可能写的是 `0`（= 按本机自动推），连接级上限也只在配置里。
    // 配置是小文件，跟别处读配置一个待遇；读失败就退回空配置（面板上额度显示成上限 1，
    // 好过整个接口 500 —— 运行态才是这个接口的主体）。
    let cfg = Config::load_or_default(&state.config_path).unwrap_or_else(|_| Config::empty());
    Ok(Json(state.status.snapshot_with(Some(&cfg))))
}

/// `GET /api/diagnostics` —— 隐蔽诊断面板的数据源（只在面板打开时轮询）。
async fn get_diagnostics(
    State(state): State<UiState>,
) -> Result<Json<crate::status::Diagnostics>, Response> {
    let cfg = Config::load_or_default(&state.config_path).unwrap_or_else(|_| Config::empty());
    Ok(Json(state.status.diagnostics(&cfg)))
}

// ── 主动发起任务（本地直接跑，不走事件通道） ──────────────────────────

#[derive(Deserialize)]
struct RunReq {
    connection: String,
    prompt: String,
    /// 要**一并送给模型**的图片：**相对工作目录**（= 连接上的 `workdir`，2026-10-16 起
    /// 是唯一一级目录）的路径（界面已经把它们传上来了）。
    ///
    /// ⚠️ 只有内置助手这条路收图片 —— 外部 CLI 那一路是「把指令喂给一个子进程」，
    ///    图片得由那个 CLI 自己去读文件，agentd 插不上手。
    #[serde(default)]
    images: Vec<String>,
    /// 这一轮**附带的文件**（相对工作目录的路径，按用户放置的顺序）。
    ///
    /// ⚠️ 只用于**落进记录给界面画 chip**（气泡里把裸路径还原成「图标 + 文件名」）——
    ///    模型看到的仍是 `prompt` 里的裸路径，这里不参与拼 prompt。
    #[serde(default)]
    attachments: Vec<String>,
    /// 输入框里**原样**的文字 + chip（气泡按它回显）—— 只落进记录，不参与拼 prompt。
    ///
    /// ⚠️ 老界面不带 ⇒ `None`，气泡退回「`prompt` + `attachments`」的老口径。
    #[serde(default)]
    display: Option<crate::status::RunDisplay>,
    /// 这条会话的文件访问档位（输入框底栏那个开关）：`true` = 完全访问。
    ///
    /// ⚠️ 留空 = 完全访问（2026-10-18 起无人值守一律完全访问，连接上不再有档位开关）。
    ///    人在界面上跑的这一条，界面每次发消息都会带上底栏那枚开关的值。
    #[serde(default)]
    full_access: Option<bool>,
    /// 这条消息属于哪条会话（`crate::threads` 的 id）—— **必填**。
    ///
    /// ⚠️ 2026-11-02 起盘上的轮次**按会话分文件**（`history/<连接名>/<会话 id>.jsonl`）
    ///    ⇒ 一条轮次必须归属某条会话，没有「先挂在连接上、以后再说」这种中间态。
    ///    界面在「新建会话」时生成一个 id，之后每一轮都带同一个 —— 多轮才归成一条会话。
    thread_id: String,
    /// 新会话想跑的目录（hero 输入框下方的目录选择器，2026-10-22）。
    ///
    /// ⚠️ 只在「会话还没落自己的 workdir」时生效：首条消息时会话没建，由它定目录，
    ///    `threads::ensure` 顺手落库；之后每轮都以会话自己存的为准（下面三级取值）。
    #[serde(default)]
    workdir: Option<String>,
    /// 新会话想用哪个客户端跑（hero 输入框下方的客户端选择器，2026-10-22）。
    ///
    /// ⚠️ 与 `workdir` 同口径：只在「会话还没落自己的 client」时生效（首条消息），
    ///    `threads::ensure` 顺手落库；之后每轮都以会话自己存的为准 —— 客户端跟着
    ///    会话走，连接换客户端不影响已在的会话，定时任务的专属会话也不受牵连。
    #[serde(default)]
    client: Option<String>,
    /// hero 新会话选的 ACP 配置覆盖（首条消息落库）：键是协议 configId
    /// （`model` / `thought_level`），值是选中的 value。已有会话不带 —— 以自己存的为准。
    /// 只在「会话刚创建」时写，避免每轮把用户在同一会话里后来改的配置冲回去。
    #[serde(default)]
    acp_config: Option<std::collections::HashMap<String, String>>,
}

/// 主动发起：用户填一段任务描述，agentd 用该连接选的客户端**本地直接跑一次**。
/// Agent 会自己通过 MCP 工具去Projecty建任务 / 推进状态，这里只负责拉起 + 记历史。
async fn run_manual(
    State(state): State<UiState>,
    Json(req): Json<RunReq>,
) -> Result<Json<serde_json::Value>, Response> {
    let prompt = req.prompt.trim().to_owned();
    if prompt.is_empty() {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            anyhow::anyhow!("任务描述不能为空"),
        ));
    }

    let cfg = Config::load_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let conn = conn_by_name(&cfg, &req.connection)?;
    // ── 会话（thread）id：盘上的轮次按它分文件，空的就是「不知道该落到哪条会话」⇒ 当场拒 ──
    let thread_id = req.thread_id.trim().to_owned();
    if thread_id.is_empty() {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            anyhow::anyhow!("这条消息没带会话 id"),
        ));
    }

    // 这次会话在哪个目录里跑 —— 三级取值：
    //   1. 会话自己存的 `workdir`（任务级目录：一个连接挂多个项目，用户在「···」菜单改的，
    //      或建会话时 hero 目录选择器选定后落库的）；
    //   2. 这次请求带的 `workdir`（hero 目录选择器：新会话首条消息时会话还没落库，由它定）；
    //   3. 连接上的 `workdir`（默认值，老数据 / 没单独设过的会话都走这）。
    // 空着 = 这条连接还没配全：内置助手拿不到文件工具（assistant 无目录 ⇒ 不给工具），
    // 界面上「工作台」按钮也被 wbMissingWhy 挡着，正常走不到这里。
    // 会话自己存的那一份先拿出来（目录和客户端都从它先取 —— 只查这一遍）。
    let thread = crate::threads::find(&conn.name, &thread_id);
    let session_dir = crate::config::filled(thread.as_ref().and_then(|t| t.workdir.as_deref()))
        .or_else(|| crate::config::filled(req.workdir.as_deref()))
        .or_else(|| conn_dir(&conn))
        .map(PathBuf::from);

    // ⚠️ 工作目录是**外部可变状态**：用户随时可能在 Finder 里把目录删了 / 移走了
    //    （2026-11-23 用户实测：删掉「总裁」的 workdir ⇒ 这一轮三套 stdio MCP 在 spawn 时
    //    集体报 `No such file or directory`，界面只显示「工具没连上」，根本看不出是目录没了）。
    //    在起跑前就拦住：目录配了但已不存在 ⇒ 400 明确提示，用户直接去重新挑目录。
    //    这既落实「目录没了就不该能用它对话」，也避免占掉并发闸（下面才拿票）。
    //    没配目录（None）维持原样 —— 内置助手照常跑，只是没有文件工具。
    if let Some(d) = session_dir.as_deref()
        && !d.is_dir()
    {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            anyhow::anyhow!("工作目录不存在：{}，请重新选择", d.display()),
        ));
    }

    // 这条会话用哪个客户端跑 —— 两级取值（2026-10-22 用户：客户端跟着会话走，
    // 起会话时定下的，之后不许改；连接上不再有 client 一说）：
    //   1. 会话自己存的 `client`；
    //   2. 这次请求带的 `client`（hero 客户端选择器：新会话首条消息时会话还没落库，由它定）；
    //   都没有 ⇒ 内置助手。
    let client = crate::config::filled(thread.as_ref().and_then(|t| t.client.as_deref()))
        .or_else(|| crate::config::filled(req.client.as_deref()))
        .unwrap_or(crate::clients::ASSISTANT_ID)
        .to_owned();

    // 这次会话的权限档位：界面说了算；没带（老界面 / 无界面调用）回落**默认权限** ——
    // 2026-10-23 用户：「workdir_write（默认权限）针对目录外的读写都需要授权」。
    // ⚠️ 界面那枚开关只有两态 ⇒ 关 = `workdir_write`、开 = `full_access`；
    //    `read_only` 只在定时任务 / 机器人那两处出现，人手动跑不给这个档（写不了等于白开）。
    let access = if req.full_access.unwrap_or(false) {
        crate::assistant::local::Access::FullAccess
    } else {
        crate::assistant::local::Access::WorkdirWrite
    };

    // ── 图片：**path 是基础形态，base64 只是「能看就叠加」**（2026-10-24 用户拍板）──
    //    前端已经把图片 chip 折成**路径**写进 prompt（内置 / CLI 同一形态）⇒ 模型永远
    //    知道「有这么个文件」。这里只决定要不要**额外**把图本体塞进消息体：
    //      · 模型确定能看图 ⇒ 叠加（少一轮工具调用、确定成功）；
    //      · 用户明确勾过「这个模型不能读图」⇒ 不叠加（省 token、免得换回一句天书 400）；
    //      · 没勾过（不知道）⇒ 叠加，让模型自己报错（`caps` 红线：不靠猜去拦用户）。
    //    ⚠️ **不再硬拒**：读不了图也让模型拿到路径，它自己决定用工具处理（OCR / 视觉 MCP）
    //       —— 市面主流是 vision routing（freecad-ai / crewAI VisionTool 都是这个模式）。
    //    ⚠️ 只有内置助手能叠加：外部 CLI 是「把指令喂给子进程」，图片得它自己去读文件。
    let mut images: Vec<crate::assistant::ImagePart> = Vec::new();
    if !req.images.is_empty() && crate::clients::is_builtin(&client) {
        let model = crate::assistant::caps::effective_model(&cfg.assistant);
        // 读图能力是用户在探测弹窗里手动勾的（`vision_models`），不查静态表。
        let provider =
            crate::assistant::caps::effective_provider(&cfg.assistant).unwrap_or_default();
        let user_says_no = cfg
            .assistant
            .keys
            .get(&provider)
            .map(|k| !k.vision_models.is_empty() && !k.vision_models.contains(&model))
            .unwrap_or(false);
        if !user_says_no {
            let root = session_dir.as_deref().ok_or_else(|| {
                fail(
                    StatusCode::BAD_REQUEST,
                    anyhow::anyhow!("连接「{}」没配工作目录，图片没地方落", conn.name),
                )
            })?;
            for rel in &req.images {
                let part = crate::assistant::load_image(root, rel)
                    .map_err(|e| fail(StatusCode::BAD_REQUEST, anyhow::anyhow!("{e}")))?;
                images.push(part);
            }
        }
    }

    // 准入判据与文案都走 `clients::cannot_run_reason`（唯一出口），别在这儿再抄一句。
    // 传的是**这条会话最终生效的** client（上面两级取值已算好，必非空）。
    if let Some(why) = crate::clients::cannot_run_reason(&client) {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            anyhow::anyhow!("连接「{}」{why}", conn.name),
        ));
    }
    // ⚠️⚠️ 并发闸是**两层**（先全局、再连接），与自动执行 / 定时任务 / 群机器人共用
    //     同一份额度（`status.try_run_slot`，拿票的唯一出口）——
    //     「最多同时跑几个 agent」是一个事实，不该分四套。
    // ⚠️ 手动起会话用 `try_run_slot`（满了**立刻回 409**），不像自动执行那样排队等：
    //     用户正盯着屏幕，让他点完「开始」干等三分钟是最差的手感 —— 要给一句能行动的话。
    let slot = match state.status.try_run_slot(&conn.name, conn.max_concurrent) {
        Ok(s) => s,
        Err(SlotFull::Global(n)) => {
            return Err(fail(
                StatusCode::CONFLICT,
                anyhow::anyhow!(
                    "并发已满（上限 {n}），先停一条会话"
                ),
            ));
        }
        Err(SlotFull::Connection(name, limit)) => {
            return Err(fail(
                StatusCode::CONFLICT,
                anyhow::anyhow!(
                    "连接「{}」并发已满（上限 {}），先停一条会话",
                    name,
                    limit
                ),
            ));
        }
    };

    // ── 会话（thread）：第一条消息时落一条元信息，标题就从这句话来 ──
    // ⚠️ 失败**不拦执行**：会话列表少一行是小事，用户的这句话跑不起来才是大事。
    // ⚠️⚠️ 必须排在**所有拒绝点之后**（图片 / `cannot_run_reason` / 并发闸）——
    //     `ensure` 是**真的落一条会话**，409 之后才建就等于「这轮没跑成，左栏却多出
    //     一条空会话」（2026-10-23 用户报的就是这个）。它只能当「这一轮确定要跑了」的收尾。
    let tid = thread_id.as_str();
    let wd = session_dir.as_ref().map(|p| p.display().to_string());
    match crate::threads::ensure(&conn.name, tid, wd.as_deref(), &prompt, Some(&client)) {
        // 权限也记到会话上（无人值守读它，`runner::dispatch`）：这是「这条会话的权限」，
        // 用户下一轮把开关一拨，这里就跟着变（跟 `client` 的锁定语义不同）。
        Ok(t) => {
            // 请求里带了 ACP 配置档就落库，runner 这一轮 prompt 前就会 set_config_option
            // 到 agent。前端只在"选择发生在本地待生效"时带它（新会话 hero，或 chips 还没
            // 刷新出会话的窗口），值是用户这次的显式选择 ⇒ 收到即落库，不再限 turns==1：
            // 那道限制曾让"界面已显示会话、选择只进本地便签"的窗口里落不了库（2026-11-21
            // 模型不同步那次）。已有会话后来改的配置走 `setThreadAcpConfig` 直接写 thread，
            // 不会进这里，不会被冲掉。
            if let Some(cfg_map) = &req.acp_config {
                for (config_id, value) in cfg_map {
                    match crate::threads::set_acp_config(
                        &conn.name,
                        tid,
                        config_id,
                        Some(Some(value.clone())),
                    ) {
                        Ok(_) => tracing::info!(connection = %conn.name, thread = %tid,
                            config_id, value, turns = t.turns, "ACP 会话配置已落库（首条消息带上）"),
                        Err(e) => tracing::warn!(error = %format!("{e:#}"), config_id,
                            "ACP 配置没记下来（不影响这次执行）"),
                    }
                }
            }
            if let Err(e) = crate::threads::set_access(&conn.name, tid, access) {
                tracing::warn!(error = %format!("{e:#}"), "会话权限没记下来（不影响这次执行）");
            }
            // 聊过几轮之后主题会偏 ⇒ 每 `RETITLE_EVERY` 轮让模型重估一次标题
            // （用户 2026-10-18：「标题我不太手动改，自动调整」）。
            // ⚠️ 后台跑：这一步要等模型回话，绝不能挡用户的这句话。
            if crate::threads::retitle_due(&t) {
                let conn_name = conn.name.clone();
                let settings = cfg.assistant.clone();
                let tid = tid.to_owned();
                tokio::spawn(async move {
                    match retitle_thread(&conn_name, &tid, &settings).await {
                        Ok(Some(title)) => tracing::info!(
                            thread = %tid, title = %title, "会话标题已按最近几轮重估"
                        ),
                        Ok(None) => {}
                        // 失败不打扰用户：标题保持原样就行
                        Err(e) => tracing::debug!(
                            error = %format!("{e:#}"), "会话标题没重估成，保持原样"
                        ),
                    }
                });
            }
        }
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "会话元信息落盘失败（不影响这次执行）")
        }
    }

    tracing::info!(connection = %conn.name, "主动发起任务执行");
    let status = state.status.clone();
    // ⚠️ run_id 在这里生成、随响应回给界面：界面点完「开始」要**直接打开这次会话**，
    //    没有 id 就只能等下一次轮询去猜「哪条才是刚起的」。
    let run_id = uuid::Uuid::now_v7().to_string();
    let resp = serde_json::json!({ "ok": true, "run_id": run_id });
    let assistant = cfg.assistant.clone();
    let default_api_url = cfg.api_url.clone();
    let attachments = req.attachments;
    let display = req.display;
    tokio::spawn(async move {
        // 两层票**持到这次会话结束** —— 半路丢掉就等于闸白装了。
        let _slot = slot;
        crate::runner::run_proactive(
            conn,
            &client,
            session_dir,
            prompt,
            images,
            attachments,
            display,
            access,
            None,
            status,
            run_id,
            thread_id,
            assistant,
            default_api_url,
            None,
            // 工作台这条不是群机器人会话 —— 不接 IM（`ask_user` 桥 / `im_fetch_history` 不启用）。
            None,
        )
        .await;
    });
    Ok(Json(resp))
}

#[derive(Deserialize)]
struct ModelQuery {
    /// 想查的是**哪个**模型。
    ///
    /// ⚠️ 设置页要用它：用户在下拉里刚选中一个还没保存的模型名，就得当场知道
    ///    「它能不能读图片」（用户原话：「在配置的时候能否提前获知」）。
    ///    不填 = 用配置里那个（也就是真正会用的那个）。
    #[serde(default)]
    model: Option<String>,
    /// 想查的是**哪家** provider。设置页正在编辑的那家可能还不是 `active_provider`，
    /// 不传就按激活的那家算。
    #[serde(default)]
    provider: Option<String>,
}

/// `GET /api/assistant/model[?model=…]` —— 输入框下面那个「模型」小标 / 设置页的能力提示读它。
///
/// 回答三件事：这个模型是哪个、它能不能读图片、这个结论可不可信。
/// ⚠️ `[assistant]` 段是**全局一份**（不属于任何连接）⇒ 这里不需要 `connection` 参数。
/// ⚠️ `known = false` 表示「查不到，不知道」—— 界面据此显示「不确定」，**不是**「不能读」。
async fn assistant_model(
    State(state): State<UiState>,
    Query(q): Query<ModelQuery>,
) -> Result<Json<serde_json::Value>, Response> {
    let cfg = Config::load_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    // 查哪家：传了 provider 就查它（设置页正在编辑、还没保存的那家），否则查激活的那家。
    let provider = match q.provider.as_deref().map(str::trim) {
        Some(p) if !p.is_empty() => p.to_owned(),
        _ => crate::assistant::caps::effective_provider(&cfg.assistant).unwrap_or_default(),
    };
    // 传了 model 就查它（设置页正在挑的那个），否则查「真正会用的那个」。
    // ⚠️ 传了空串**不**等于「用配置里的」—— 空串就是「留空 = 用默认」，得走 `effective_model`
    //    才能把默认模型名填进去（否则设置页里留空时会显示成「没有模型」）。
    let model = match q.model.as_deref().map(str::trim) {
        Some(m) if !m.is_empty() => m.to_owned(),
        _ => crate::assistant::caps::effective_model(&cfg.assistant),
    };
    // 「能对话」= 激活 provider **配了模型**（实测能用的优先，没测过就按勾选的名单）。
    // ⚠️ 以前要求 `verified_models` 非空 ⇒ 只配了 key + 模型、没点过「测试」的用户
    //    会看到「还没配模型」（2026-10-20 报的：明明配了、对话好几轮了还在说没配）。
    //    「测试」只用来**筛掉不能用的**，不是「没测就不算配」。
    let has_key = cfg
        .assistant
        .keys
        .get(&provider)
        .map(|k| !k.verified_models.is_empty() || !k.models.is_empty())
        .unwrap_or(false);
    // 读图能力是用户在探测弹窗里手动勾的（`vision_models`），不查静态表。
    let can_read = cfg
        .assistant
        .keys
        .get(&provider)
        .map(|k| k.vision_models.contains(&model))
        .unwrap_or(false);
    // 思考强度：这个模型认哪几档（设置页据此只摆能用的；模型根本没有思考能力就整个不摆）。
    let strength = crate::assistant::effort::support(&provider, &model);
    Ok(Json(serde_json::json!({
        "ok": true,
        "provider": provider,
        "model": model,
        "can_read_images": can_read,
        "has_key": has_key,
        "reasoning": {
            "supported": strength.supported,
            "levels": strength.levels,
        },
    })))
}

/// `GET /api/assistant/models` —— 拉一份**跨 provider 并集**的可选模型名单。
///
/// ⚠️ **在服务端拉**，不是让浏览器去拉：浏览器直连模型端点要过 CORS，很多自建网关不给
///    这个头 ⇒ 设置页里那份客户端拉取「有时有、有时没有」。服务端没有这个限制。
/// ⚠️ 拉不到**不算错误**：那个 provider 回空 + 一句人话，别的 provider 照样列
///    （用户 2026-10-20：「模型选项要显示配置了多个 apikey 的所有模型」—— 一家挂了
///    不该把别家也拖没）。
async fn assistant_models(
    State(state): State<UiState>,
) -> Result<Json<serde_json::Value>, Response> {
    let cfg = Config::load_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    // 名单口径：**测过能用的优先**（`verified_models`）；一次都没测过时回落到用户
    // **想用**的 `models`（标 `verified:false`）；连想用的都没填（比如只拉过名单）
    // 再落到端点返回的全量 `available_models` —— 三层都空这家才不出现在下拉
    // （2026-10-22 模型改手输为主后，`models` 可能就是用户手输的一两个别名）。
    let mut providers: Vec<&str> = cfg.assistant.keys.keys().map(|s| s.as_str()).collect();
    providers.sort();
    let mut models: Vec<serde_json::Value> = Vec::new();
    for p in providers {
        let key = &cfg.assistant.keys[p];
        let (ids, verified): (&Vec<String>, bool) = if !key.verified_models.is_empty() {
            (&key.verified_models, true)
        } else if !key.models.is_empty() {
            (&key.models, false)
        } else {
            (&key.available_models, false)
        };
        for id in ids {
            // 读图能力是用户在探测弹窗里手动勾的（`vision_models`），不查静态表。
            let can_read = key.vision_models.contains(id);
            // 上下文窗口：**只报配置里那一个数**（用户填 / 探测时落进配置的，见
            // `ProviderKey::model_contexts`）—— 没填 ⇒ `null`，前端别摆数字（执行会
            // 当场报错点名去哪填，这里摆一个目录里的猜测只会让屏幕上那个数和实际行为对不上）。
            // 输出上限是选填、只用于展示，仍可以先看目录（`limits_known`）。
            let known = crate::assistant::caps::limits_known(id);
            let ctx = key.model_contexts.get(id).copied();
            let out = key.model_outputs.get(id).copied().or(known.output);
            models.push(serde_json::json!({
                "provider": p,
                "id": id,
                "can_read_images": can_read,
                "context_window": ctx,
                "max_output_tokens": out,
                "verified": verified,
            }));
        }
    }
    Ok(Json(serde_json::json!({
        "ok": true,
        "models": models,
        "errors": [],
        "active_provider": crate::assistant::caps::effective_provider(&cfg.assistant),
        "active_model": cfg.assistant.active_model,
    })))
}

/// `POST /api/assistant/test-models` —— 批量实测「这把 key 选中的模型哪些真能用」。
///
/// 请求：`{ provider: "deepseek" }`（测这家 `models` 里勾选的每一个）。
/// 响应：`{ ok: true, available: ["deepseek-chat", …], unavailable: { "deepseek-v4": "HTTP 404" } }`。
/// **副作用**：把 `available` 写进 `cfg.assistant.keys[provider].verified_models` 落盘 ——
/// 模型下拉（`assistant_models`）只出这份。
/// ⚠️ 生图模型**不在这条里测** —— 它们是全局配置（`[assistant.image_gen]`），
/// 走 [`assistant_test_image_gen`]。
async fn assistant_test_models(
    State(state): State<UiState>,
    Json(req): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, Response> {
    let provider = req
        .get("provider")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| fail(StatusCode::BAD_REQUEST, "缺 provider"))?;
    // ⚠️ 收**表单值**（api_key/host/models 从请求体拿）—— 设置弹窗里改了 key 还没点
    //    「保存」就点「测试」，测的该是**当前表单这把 key**，不是落盘的旧 key。口径跟
    //    「保存时探测」一致：用界面上的值实测端点，只有 verified_models 落盘。
    let api_key = req
        .get("api_key")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| fail(StatusCode::BAD_REQUEST, "缺 api_key"))?
        .to_owned();
    let models: Vec<String> = req
        .get("models")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| {
                    v.as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                })
                .collect()
        })
        .unwrap_or_default();
    if models.is_empty() {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            "这家还没勾选任何模型（先在编辑里探测并勾选）",
        ));
    }

    // 并发 ping 每个模型：发一条最短的 completion（max_tokens=1），看端点收不收。
    // ⚠️ 生图模型不在这条里测 —— 全局段（`[assistant.image_gen]`）走
    //    [`assistant_test_image_gen`]，端点不同（`/images/generations`）。
    let host = req
        .get("host")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            crate::assistant::caps::provider_spec(provider).map(|s| s.default_host.to_owned())
        })
        .ok_or_else(|| fail(StatusCode::BAD_REQUEST, "没配 host"))?;
    let anthropic = crate::assistant::caps::is_anthropic_style(provider);
    let mut jobs = Vec::with_capacity(models.len());
    for id in &models {
        let id = id.clone();
        let host = host.clone();
        let api_key = api_key.clone();
        jobs.push(tokio::spawn(async move {
            (
                id.clone(),
                ping_model(&host, &api_key, anthropic, PingKind::Chat, &id).await,
            )
        }));
    }
    let mut available: Vec<String> = Vec::new();
    let mut unavailable: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
    for j in jobs {
        let (id, verdict) = j
            .await
            .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        match verdict {
            Ok(()) => available.push(id),
            Err(why) => {
                unavailable.insert(id, serde_json::Value::String(why));
            }
        }
    }
    available.sort();

    // 落盘：**只有 verified_models 落盘**（api_key/host/models 是表单值，等用户点「保存」
    //    才走 `PUT /api/config` 整份落地）。provider 还没在落盘配置里 ⇒ 这次不落，
    //    把 available 带回给前端，前端塞进 draft 跟着「保存」一起走。
    let mut cfg = Config::load_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    // 端点取列表要在 `keys.get_mut` 之前（借当规则）——失败不碍事，
    // 测试本身已经回了，上下文拿不到就回退族表。
    let fetched = fetch_model_list_for(&cfg.assistant, provider).await.ok();
    let persisted = if let Some(k) = cfg.assistant.keys.get_mut(provider) {
        k.verified_models = available.clone();
        // 顺手把端点**实测**的两项能力落盘：模型下拉的「128K · 64K」优先吃这份，
        // 别再靠保守族表猜。
        if let Some(list) = fetched {
            for (id, lim) in list {
                if let Some(ctx) = lim.context {
                    k.model_contexts.insert(id.clone(), ctx);
                }
                if let Some(out) = lim.output {
                    k.model_outputs.insert(id.clone(), out);
                }
            }
        }
        cfg.save(&state.config_path)
            .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, &format!("写盘失败：{e}")))?;
        true
    } else {
        false
    };

    Ok(Json(serde_json::json!({
        "ok": true,
        "available": available,
        "unavailable": unavailable,
        "persisted": persisted,
    })))
}

/// `POST /api/assistant/test-image-gen` —— 实测**全局生图段**（`[assistant.image_gen]`）
/// 的模型哪些真能用。
///
/// 请求（收**表单值**，跟 test-models 同一个口径）：`{ api_key, host, models: [...] }`。
/// 每个模型**真生成一张**（生成端点没有不落图的探针，一张小额成本换真结论），
/// 能用的回 `available`。
/// **副作用**：落盘配置里 `image_gen.models` 非空（用户保存过这段）⇒ 把 `available`
/// 写进 `image_gen.verified_models` 落盘；否则只回给前端塞 draft。
/// 跟 `test-models` 拆开的原因：生图是全局配置，不属于任何一把 LLM provider 的 key
/// （2026-11-16 拍板），混在一起测会把它绑回 provider。
async fn assistant_test_image_gen(
    State(state): State<UiState>,
    Json(req): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, Response> {
    let api_key = req
        .get("api_key")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| fail(StatusCode::BAD_REQUEST, "缺 api_key"))?
        .to_owned();
    let host = req
        .get("host")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| fail(StatusCode::BAD_REQUEST, "缺 host（生图必须手填 Base URL）"))?
        .to_owned();
    let models: Vec<String> = req
        .get("models")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| {
                    v.as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                })
                .collect()
        })
        .unwrap_or_default();
    if models.is_empty() {
        return Err(fail(StatusCode::BAD_REQUEST, "还没填任何生图模型"));
    }
    let protocol = parse_gen_protocol(req.get("protocol").and_then(|v| v.as_str()));
    let mut jobs = Vec::with_capacity(models.len());
    for id in &models {
        let id = id.clone();
        let host = host.clone();
        let api_key = api_key.clone();
        jobs.push(tokio::spawn(async move {
            let target = crate::assistant::image_gen::ImageGenTarget {
                provider: "test".to_owned(),
                protocol,
                host,
                api_key,
                model: id.clone(),
            };
            // 探针：提交即验，不等出图。openai 族真发一次最小生图，dashscope 族
            // 拿到 task_id 即算通过。
            let verdict = crate::assistant::image_gen::probe(&target).await;
            (id, verdict)
        }));
    }
    let mut available: Vec<String> = Vec::new();
    let mut unavailable: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
    for j in jobs {
        let (id, verdict) = j
            .await
            .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        match verdict {
            Ok(()) => available.push(id),
            Err(why) => {
                unavailable.insert(id, serde_json::Value::String(why));
            }
        }
    }
    available.sort();

    // 落盘口径：**落盘配置里这段已经存在**（用户保存过）才写 verified_models ——
    // 表单还没保存的先回给前端，跟着「保存」一起走。
    let mut cfg = Config::load_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let persisted = cfg.assistant.image_gen.is_configured();
    if persisted {
        cfg.assistant.image_gen.verified_models = available.clone();
        cfg.save(&state.config_path)
            .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, &format!("写盘失败：{e}")))?;
    }
    Ok(Json(serde_json::json!({
        "ok": true,
        "available": available,
        "unavailable": unavailable,
        "persisted": persisted,
    })))
}

/// `POST /api/assistant/test-video-gen` —— 实测**全局生视频段**（`[assistant.video_gen]`）
/// 的模型哪些真能用。形状与 [`assistant_test_image_gen`] 一致，差异只有探针：
/// 生视频是**异步任务制**，探针 = 提交一个最短任务（4 秒 720P）—— 任务建起来
/// 就是全链路通，**不等出片**（等 1–3 分钟太久了）。队列满（503）按不可用报，
/// 文案说清是暂态；提交成功的任务照旧会跑完，测试因此可能产生一条计费视频。
async fn assistant_test_video_gen(
    State(state): State<UiState>,
    Json(req): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, Response> {
    let api_key = req
        .get("api_key")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| fail(StatusCode::BAD_REQUEST, "缺 api_key"))?
        .to_owned();
    let host = req
        .get("host")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| fail(StatusCode::BAD_REQUEST, "缺 host（生视频必须手填 Base URL）"))?
        .to_owned();
    let models: Vec<String> = req
        .get("models")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| {
                    v.as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                })
                .collect()
        })
        .unwrap_or_default();
    if models.is_empty() {
        return Err(fail(StatusCode::BAD_REQUEST, "还没填任何生视频模型"));
    }
    let protocol = parse_gen_protocol(req.get("protocol").and_then(|v| v.as_str()));
    let mut jobs = Vec::with_capacity(models.len());
    for id in &models {
        let id = id.clone();
        let host = host.clone();
        let api_key = api_key.clone();
        jobs.push(tokio::spawn(async move {
            let target = crate::assistant::video_gen::VideoGenTarget {
                provider: "test".to_owned(),
                protocol,
                host,
                api_key,
                model: id.clone(),
            };
            // 探针：提交即验，不轮询。任务 ID 拿到就是「能用」。
            // ⚠️ 不带 seconds / size —— 各家支持的档位不齐（Seedance 1.0 只收
            // 5/10 秒、万相要 `*` 分隔的尺寸），探针只验连通性，别把参数误报进来。
            let verdict = match crate::assistant::video_gen::submit(
                &target,
                "a red circle on a white background, slowly zooming in",
                None,
                None,
                None,
            )
            .await
            {
                Ok(_) => Ok(()),
                Err(crate::assistant::video_gen::VideoGenError::BadArgs(m)) => Err(m),
                Err(crate::assistant::video_gen::VideoGenError::Failed(m)) => Err(m),
            };
            (id, verdict)
        }));
    }
    let mut available: Vec<String> = Vec::new();
    let mut unavailable: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
    for j in jobs {
        let (id, verdict) = j
            .await
            .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        match verdict {
            Ok(()) => available.push(id),
            Err(why) => {
                unavailable.insert(id, serde_json::Value::String(why));
            }
        }
    }
    available.sort();

    // 落盘口径与生图同款：这段保存过才写 verified_models，否则回给前端塞 draft。
    let mut cfg = Config::load_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let persisted = cfg.assistant.video_gen.is_configured();
    if persisted {
        cfg.assistant.video_gen.verified_models = available.clone();
        cfg.save(&state.config_path)
            .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, &format!("写盘失败：{e}")))?;
    }
    Ok(Json(serde_json::json!({
        "ok": true,
        "available": available,
        "unavailable": unavailable,
        "persisted": persisted,
    })))
}
/// 一次连通性测试打哪个端点：对话模型 chat/completions，生图模型 images/generations。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PingKind {
    Chat,
}

/// 生成类测试请求里的 `protocol` 字符串 → 协议族（缺省 / 不认识 = openai）。
fn parse_gen_protocol(s: Option<&str>) -> crate::config::GenProtocol {
    s.map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| {
            serde_json::from_value::<crate::config::GenProtocol>(serde_json::Value::String(
                s.to_owned(),
            ))
            .ok()
        })
        .unwrap_or_default()
}

/// 用一条最小请求试「这个模型这个端点收不收」。只看 HTTP 200 与否 ——
/// 错误详情（401 / 402 / 404）交给前端按状态码映射的人话去说。
async fn ping_model(
    host: &str,
    api_key: &str,
    anthropic: bool,
    kind: PingKind,
    id: &str,
) -> Result<(), String> {
    let (url, body) = match kind {
        PingKind::Chat => {
            // OpenAI 系：Base URL 已含版本段 ⇒ 直接挂 /chat/completions；
            // Anthropic：裸 host ⇒ 补 /v1/messages。
            let url = if anthropic {
                format!("{host}/v1/messages")
            } else {
                format!("{host}/chat/completions")
            };
            let body = serde_json::json!({
                "model": id,
                "max_tokens": 1,
                "messages": [{ "role": "user", "content": "hi" }],
            });
            (url, body)
        }
        // OpenAI Images API 口径的图探针已挪进 `image_gen::probe`（要按协议族
        // 分发 —— dashscope 的图是异步任务，形态完全不同）。
    };
    let mut req = reqwest::Client::new()
        .post(&url)
        .timeout(Duration::from_secs(30))
        .json(&body);
    req = if anthropic {
        req.header("x-api-key", api_key)
            .header("anthropic-version", "2023-06-01")
    } else {
        req.header("authorization", format!("Bearer {api_key}"))
    };
    match req.send().await {
        Ok(res) if res.status().is_success() => Ok(()),
        Ok(res) => Err(format!("HTTP {}", res.status().as_u16())),
        Err(e) => Err(format!("连不上：{e}")),
    }
}

/// `GET /api/assistant/providers` —— 内置助手认得的 provider 注册表。
///
/// 前端「连接表单 / 设置页」的 provider 下拉吃这份：选中一个就把 `default_host` 自动填进
/// host 框（`anthropic_style` 告诉前端鉴权头形态，虽然探测走服务端，但提示文案要说对）。
///
/// ⚠️ 列表尾部追加两个**合成的「自定义端点」占位**（`openai-compat` / `anthropic-compat`）：
///    它们不在 `PROVIDERS` 表里（没有官方默认 host / 默认模型可言），但前端需要把它们
///    显示成下拉的普通选项。用户真保存时前端会把 id 拼成 `<kind>:<用户起的名字>` 落盘，
///    `caps::is_anthropic_style` 凭这个前缀判协议。
async fn assistant_providers() -> Result<Json<serde_json::Value>, Response> {
    let mut list: Vec<serde_json::Value> = crate::assistant::caps::PROVIDERS
        .iter()
        .map(|p| {
            serde_json::json!({
                "id": p.id,
                "label": p.label,
                "default_host": p.default_host,
                "default_model": p.default_model,
                "anthropic_style": p.anthropic_style,
            })
        })
        .collect();
    // 两个「自定义端点」合成占位：host 留空（必须手填）、`custom: true` 让前端知道
    // 要额外显示「名字」输入框。`anthropic_style` 决定探测/调用时的鉴权头形态。
    list.push(serde_json::json!({
        "id": "openai-compat",
        "label": "自定义（OpenAI 兼容）",
        "default_host": "",
        "default_model": "",
        "anthropic_style": false,
        "custom": true,
    }));
    list.push(serde_json::json!({
        "id": "anthropic-compat",
        "label": "自定义（Anthropic 兼容）",
        "default_host": "",
        "default_model": "",
        "anthropic_style": true,
        "custom": true,
    }));
    Ok(Json(serde_json::json!({ "ok": true, "providers": list })))
}

#[derive(Deserialize)]
struct SkillsQuery {
    /// 当前会话的工作目录（**绝对路径**）—— 有它才带上项目级技能；
    /// 不填 / 不是目录 = 只列用户级 + 内置（输入框在还没选目录的新会话里就是这种）。
    #[serde(default)]
    workdir: Option<String>,
}

/// 界面传上来的 workdir：只认**绝对路径且真的是目录**的，其余当没填
/// （跟 `list_skills` 一直以来的宽松处理一致 —— 不存在的目录不是错，只是没有项目级）。
fn skills_workdir(raw: Option<&str>) -> Option<PathBuf> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_dir())
}

/// 一条技能在界面上的样子（能不能改由 `tier` 决定：内置跟着程序走，只读）。
fn skill_json(s: &Skill) -> serde_json::Value {
    serde_json::json!({
        "id": s.id,
        "name": s.name,
        // 界面标题（正文一级标题）；`name` 是 `/` 面板里的调用键，两者常不一样。
        "title": s.title,
        "description": s.description,
        "tier": s.tier.key(),
        // 只给模型自动读（`unattended` 这类）：界面 `/` 面板据此过滤，技能中心照常列。
        "internal": s.internal,
        // 用户在技能中心拨的开关：`false` = 不进系统提示、`read_skill` 拒读、`/` 面板不列。
        "enabled": s.enabled,
    })
}

/// `GET /api/skills` —— 输入框打 `/` 时的候选面板 + 技能中心的列表（同一个数据源）。
///
/// 每次现扫（跟真正执行时同一套 `skills::scan`，不另开缓存）⇒ 刚在磁盘上
/// 加/删的技能，下一次打 `/` 就能看到，不用重启。扫描本身只是读几个
/// `SKILL.md` 的头部，够快；不存在的 workdir 不算错，退回用户级。
///
/// ⚠️ **内置档不出现在这个接口里**（2026-10-28 用户拍板）：内置技能是助手自己的
/// 方法论，模型按描述自己读（`skills::discover_text` 直接扫盘，不经过这里），
/// 用户既不能「用」也不需要管 ⇒ 面板和技能中心都不列。要改它们的可见性改这里，
/// 别在界面里各滤一份。
async fn list_skills(Query(q): Query<SkillsQuery>) -> Result<Json<serde_json::Value>, Response> {
    let dir = skills_workdir(q.workdir.as_deref());
    let skills = crate::assistant::skills::scan(dir.as_deref()).await;
    let items: Vec<serde_json::Value> = skills
        .iter()
        .filter(|s| s.tier != Tier::Builtin)
        .map(skill_json)
        .collect();
    Ok(Json(serde_json::json!({ "skills": items })))
}

/// 技能中心详情/删除的定位参数（`tier` + `id`，**没有路径**）。
#[derive(Deserialize)]
struct SkillRefQuery {
    #[serde(default)]
    workdir: Option<String>,
    tier: String,
    id: String,
}

fn skill_tier(raw: &str) -> Result<Tier, Response> {
    Tier::parse(raw).ok_or_else(|| {
        fail(
            StatusCode::BAD_REQUEST,
            "tier 只能是 builtin / user / project",
        )
    })
}

/// `GET /api/skills/detail` —— 读一份技能包（主文件正文 + 文件清单 + 渲染结果）。
async fn skill_detail(Query(q): Query<SkillRefQuery>) -> Result<Json<serde_json::Value>, Response> {
    let dir = skills_workdir(q.workdir.as_deref());
    let tier = skill_tier(&q.tier)?;
    let s = crate::assistant::skills::find_skill(dir.as_deref(), tier, &q.id)
        .await
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, "找不到这个技能（可能刚被删或改名）"))?;
    let body = crate::assistant::skills::read_entry(&s)
        .await
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    // 渲染用的正文：剥掉 frontmatter（那是元数据，详情页头里已经有了）和开头的
    // 一级标题（详情页的大标题就是它，再渲染一遍会重复）。编辑/源码仍拿完整 `body`。
    let content = crate::assistant::skills::content_of(&body);
    let md = if content.starts_with("# ") {
        content
            .split_once('\n')
            .map(|(_, rest)| rest.trim_start())
            .unwrap_or("")
    } else {
        content
    };
    let html = crate::files::md_to_html(md);
    let path = crate::assistant::skills::path_of(&s).await;
    let files: Vec<serde_json::Value> = crate::assistant::skills::list_files(&s)
        .await
        .iter()
        .map(|f| serde_json::json!({ "path": f.path, "size": f.size }))
        .collect();
    // 磁盘副本盖住了同名内置技能 ⇒ 界面给「还原内置」（删掉副本，内置版本重新出现）。
    let shadowed_builtin =
        tier != Tier::Builtin && crate::assistant::skills::is_builtin_name(&s.name).await;
    let mut item = skill_json(&s);
    item["path"] = serde_json::json!(path.display().to_string());
    Ok(Json(serde_json::json!({
        "skill": item,
        "body": body,
        "html": html,
        "files": files,
        "shadowed_builtin": shadowed_builtin,
    })))
}

#[derive(Deserialize)]
struct SkillFileQuery {
    #[serde(default)]
    workdir: Option<String>,
    tier: String,
    id: String,
    /// 相对技能目录的路径（`scripts/foo.sh`）。
    path: String,
}

/// `GET /api/skills/file` —— 只读预览技能目录里的一个文件。
/// `.md` 顺手渲染成 HTML；别的文本原样给。二进制 / 超大的文件由后端拒掉。
async fn skill_file(Query(q): Query<SkillFileQuery>) -> Result<Json<serde_json::Value>, Response> {
    let dir = skills_workdir(q.workdir.as_deref());
    let tier = skill_tier(&q.tier)?;
    let s = crate::assistant::skills::find_skill(dir.as_deref(), tier, &q.id)
        .await
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, "找不到这个技能（可能刚被删或改名）"))?;
    let text = crate::assistant::skills::read_file(&s, &q.path)
        .await
        .map_err(|e| fail(StatusCode::BAD_REQUEST, e))?;
    let html = if q.path.to_ascii_lowercase().ends_with(".md") {
        Some(crate::files::md_to_html(&text))
    } else {
        None
    };
    Ok(Json(
        serde_json::json!({ "path": q.path, "text": text, "html": html }),
    ))
}

/// `GET /api/skills/raw` —— 图片素材的原始字节（`<img>` 预览用）。
///
/// 只给图片：别的类型宁可让界面显示「不能预览」，也不从这个口子吐任意文件。
async fn skill_raw(Query(q): Query<SkillFileQuery>) -> Result<Response, Response> {
    let dir = skills_workdir(q.workdir.as_deref());
    let tier = skill_tier(&q.tier)?;
    let s = crate::assistant::skills::find_skill(dir.as_deref(), tier, &q.id)
        .await
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, "找不到这个技能（可能刚被删或改名）"))?;
    let (bytes, mime) = crate::assistant::skills::read_image(&s, &q.path)
        .await
        .map_err(|e| fail(StatusCode::BAD_REQUEST, e))?;
    Ok((
        [
            (header::CONTENT_TYPE, mime),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response())
}

#[derive(Deserialize, Default)]
struct SkillPickZipReq {
    /// 默认落点；空 = 系统自己定（一般是上次去过的位置）。
    #[serde(default)]
    default: Option<String>,
}

/// `POST /api/skills/pick-zip` —— 弹系统原生文件框选一个 .zip 技能包。
///
/// ⚠️ 阻塞调用（用户不点就一直开着）⇒ `spawn_blocking`。
/// ⚠️ 取消 / 调不起来都回 **200**，理由同 `pick_dir`。
async fn skill_pick_zip(
    Json(req): Json<SkillPickZipReq>,
) -> Result<Json<serde_json::Value>, Response> {
    let default = req.default;
    let picked = tokio::task::spawn_blocking(move || crate::picker::pick_zip(default.as_deref()))
        .await
        .map_err(|e| {
            fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                anyhow::anyhow!("文件框那个后台任务挂了：{e}"),
            )
        })?;
    let mut out = picked.to_json();
    match &picked {
        crate::picker::PickedFile::Path(p) => {
            tracing::info!(file = %p, "用户选了技能包");
            // 文件名 / 大小顺手带上：界面不用自己拆路径，也省得选完再问一次后端。
            if let Some(name) = Path::new(p).file_name().and_then(|n| n.to_str()) {
                out["name"] = serde_json::json!(name);
            }
            if let Ok(meta) = tokio::fs::metadata(p).await {
                out["size"] = serde_json::json!(meta.len());
            }
        }
        crate::picker::PickedFile::Cancelled => tracing::debug!("用户取消了技能包选择"),
        crate::picker::PickedFile::Unavailable(why) => {
            tracing::warn!(reason = %why, "系统文件框调不起来")
        }
    }
    Ok(Json(out))
}

#[derive(Deserialize)]
struct SkillImportPathReq {
    #[serde(default)]
    workdir: Option<String>,
    tier: String,
    /// 系统文件框给出的绝对路径。
    path: String,
    #[serde(default)]
    replace: bool,
}

/// `POST /api/skills/import-path` —— 用绝对路径安装一个 zip 技能包。
///
/// 和 `skill_import` 只差「zip 从哪来」：这里读磁盘上用户刚在原生框里选中的文件。
/// 结构 / 安全校验仍然全在 `import_zip`。
async fn skill_import_path(
    Json(req): Json<SkillImportPathReq>,
) -> Result<Json<serde_json::Value>, Response> {
    let tier = skill_tier(&req.tier)?;
    let dir = skills_workdir(req.workdir.as_deref());
    let p = PathBuf::from(req.path.trim());
    if !p.is_absolute() {
        return Err(fail(StatusCode::BAD_REQUEST, "技能包路径必须是绝对路径"));
    }
    if !p
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
    {
        return Err(fail(StatusCode::BAD_REQUEST, "只接受 .zip 技能包"));
    }
    let meta = tokio::fs::metadata(&p)
        .await
        .map_err(|e| fail(StatusCode::BAD_REQUEST, format!("读不了这个文件：{e}")))?;
    if !meta.is_file() {
        return Err(fail(StatusCode::BAD_REQUEST, "选中的不是文件"));
    }
    if meta.len() > SKILL_PACKAGE_MAX as u64 {
        return Err(fail(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("技能包超过 {} MB", SKILL_PACKAGE_MAX / 1024 / 1024),
        ));
    }
    let bytes = tokio::fs::read(&p)
        .await
        .map_err(|e| fail(StatusCode::BAD_REQUEST, format!("读不了这个文件：{e}")))?;
    let made = tokio::task::spawn_blocking(move || {
        crate::assistant::skills::import_zip(dir.as_deref(), tier, &bytes, req.replace)
    })
    .await
    .map_err(|e| {
        fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("安装线程挂了：{e}"),
        )
    })?
    .map_err(|e| fail(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(
        serde_json::json!({ "ok": true, "skill": skill_json(&made) }),
    ))
}

#[derive(Deserialize)]
struct SkillImportQuery {
    #[serde(default)]
    workdir: Option<String>,
    tier: String,
    /// 同名技能已存在时是否覆盖。界面在用户确认后才会带 `true`。
    #[serde(default)]
    replace: bool,
}

/// `POST /api/skills/import` —— 上传一个 zip 安装技能包（用户级 / 项目级）。
///
/// 只收一个文件字段；结构 / 安全校验在 `skills::import_zip` 里（路径穿越、软链、
/// 多个技能目录、缺 SKILL.md、超量文件都在那儿拒）。这里只管 HTTP 层的大小和错误码。
async fn skill_import(
    Query(q): Query<SkillImportQuery>,
    mut multipart: Multipart,
) -> Result<Json<serde_json::Value>, Response> {
    let tier = skill_tier(&q.tier)?;
    let dir = skills_workdir(q.workdir.as_deref());
    let mut zip: Option<Vec<u8>> = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| fail(StatusCode::BAD_REQUEST, format!("上传的数据读不了：{e}")))?
    {
        if field.file_name().is_none() {
            continue; // 普通文本字段，不是文件
        }
        let bytes = field
            .bytes()
            .await
            .map_err(|e| fail(StatusCode::BAD_REQUEST, format!("技能包读到一半断了：{e}")))?;
        if bytes.len() > SKILL_PACKAGE_MAX {
            return Err(fail(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!("技能包超过 {} MB", SKILL_PACKAGE_MAX / 1024 / 1024),
            ));
        }
        zip = Some(bytes.to_vec());
        break;
    }
    let bytes = zip.ok_or_else(|| fail(StatusCode::BAD_REQUEST, "没有收到 zip 文件"))?;
    let made = tokio::task::spawn_blocking(move || {
        crate::assistant::skills::import_zip(dir.as_deref(), tier, &bytes, q.replace)
    })
    .await
    .map_err(|e| {
        fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("安装线程挂了：{e}"),
        )
    })?
    .map_err(|e| fail(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(
        serde_json::json!({ "ok": true, "skill": skill_json(&made) }),
    ))
}

#[derive(Deserialize)]
struct SkillDeleteReq {
    #[serde(default)]
    workdir: Option<String>,
    tier: String,
    id: String,
}

/// `POST /api/skills/delete` —— 删一个磁盘技能（内置只读）。
async fn skill_delete(
    Json(req): Json<SkillDeleteReq>,
) -> Result<Json<serde_json::Value>, Response> {
    let dir = skills_workdir(req.workdir.as_deref());
    let tier = skill_tier(&req.tier)?;
    crate::assistant::skills::delete_skill(dir.as_deref(), tier, &req.id)
        .await
        .map_err(|e| fail(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
struct SkillToggleReq {
    /// 技能名（去重后的稳定主键，跟 `scan` 里 `name` 一致）。
    name: String,
    /// true = 启用，false = 禁用。
    enabled: bool,
}

/// `POST /api/skills/toggle` —— 切一个技能的启用/禁用。
///
/// 落盘在 `<projecty_dir>/skills-disabled.json`（按 `name` 存）。`scan` 每次现读 ⇒
/// 下一次执行、下一次 `/api/skills` 列表就生效，不用重启。
async fn skill_toggle(
    Json(req): Json<SkillToggleReq>,
) -> Result<Json<serde_json::Value>, Response> {
    let disabled = crate::assistant::skills::set_enabled(&req.name, req.enabled)
        .await
        .map_err(|e| fail(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(
        serde_json::json!({ "ok": true, "disabled": disabled }),
    ))
}

#[derive(Deserialize)]
struct SkillOpenReq {
    #[serde(default)]
    workdir: Option<String>,
    tier: String,
    id: String,
    /// `reveal` = 在 Finder 里打开目录；`edit` = 用默认编辑器打开 SKILL.md。
    action: String,
}

/// `POST /api/skills/open` —— 在 Finder 里打开技能目录，或用默认编辑器打开 SKILL.md。
///
/// 走系统原生 `open` 命令（macOS）/ `xdg-open`（Linux）/ `explorer`（Windows）。
async fn skill_open(Json(req): Json<SkillOpenReq>) -> Result<Json<serde_json::Value>, Response> {
    let dir = skills_workdir(req.workdir.as_deref());
    let tier = skill_tier(&req.tier)?;
    let s = crate::assistant::skills::find_skill(dir.as_deref(), tier, &req.id)
        .await
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, "找不到这条技能"))?;
    match req.action.as_str() {
        "edit" => {
            let md = s.dir.join("SKILL.md");
            if !md.exists() {
                return Err(fail(
                    StatusCode::NOT_FOUND,
                    format!("SKILL.md 不在：{}", md.display()),
                ));
            }
            open_with_default(&md);
        }
        // 其它一律当「打开目录」处理（`reveal` / 未知 action 都走这）
        _ => reveal_path(&s.dir),
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// 用系统默认应用打开文件（macOS `open`、Windows `start`、Linux `xdg-open`）。
/// 跟 `reveal_path` 的区别：`reveal` 是在 Finder 里**选中**文件；这个是直接**打开**它。
fn open_with_default(target: &Path) {
    #[cfg(target_os = "macos")]
    {
        let _ = crate::spawn::cmd("open").arg(target).spawn();
    }
    #[cfg(target_os = "windows")]
    {
        let _ = crate::spawn::cmd("cmd")
            .args(&["/C", "start", "", &target.display().to_string()])
            .spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = crate::spawn::cmd("xdg-open").arg(target).spawn();
    }
}

/// 真去**某一个 provider** 的模型端点拉一次名单。`Err` 里是**人话**（界面直接显示，不加工）。
///
/// ⚠️ 端点拼接必须跟 `assistant::build_model` 一致：**Base URL 原样用用户填的**
///    （OpenAI 系的官方默认都自带 `/v1`，代码不再硬拼版本段 —— 用户地址里已有
///    `/v3` 之类时再拼会变 `…/v3/v1/models` 404，2026-10-22 用户报）。
///    Anthropic 的官方 Base URL 是裸 host，所以这里给 Anthropic 分支补 `/v1/models`
///    （Anthropic 的 models 端点确实在 `/v1` 下，跟 messages 同层）。
/// 返回 `(id, 端点报的能力)` 列表 —— 端点没带的字段是 `None`，调用方查
/// `caps::limits_known`（目录 → 族表）兜底。
///
/// ⚠️ 字段名各家不同（`context_length` / `max_input_tokens` / `max_model_len` …），
///    统一由 `caps::endpoint_limits` 认，**别在这里再写一份**。
async fn fetch_model_list_for(
    s: &crate::config::AssistantSettings,
    provider: &str,
) -> Result<Vec<(String, crate::assistant::caps::Limits)>, String> {
    let key = s
        .keys
        .get(provider)
        .map(|k| k.api_key.trim())
        .filter(|k| !k.is_empty())
        .ok_or_else(|| format!("provider `{provider}` 还没填 API Key"))?;
    let anthropic = crate::assistant::caps::is_anthropic_style(provider);
    let host = crate::assistant::caps::provider_host(s, provider)
        .ok_or_else(|| format!("provider `{provider}` 没配 host（自定义端点必须手填）"))?;
    // OpenAI 系：Base URL 已含版本段 ⇒ 直接挂 /models；Anthropic：裸 host ⇒ 补 /v1。
    let url = if anthropic {
        format!("{host}/v1/models")
    } else {
        format!("{host}/models")
    };
    let mut req = reqwest::Client::new()
        .get(&url)
        .timeout(Duration::from_secs(8));
    req = if anthropic {
        req.header("x-api-key", key)
            .header("anthropic-version", "2023-06-01")
    } else {
        req.header("authorization", format!("Bearer {key}"))
    };
    let res = req.send().await.map_err(|e| format!("连不上 {url}：{e}"))?;
    if !res.status().is_success() {
        let code = res.status().as_u16();
        // 统一走 `assistant::errors::friendly` —— 这里以前手写了一份「401/403 说什么、
        // 其余一律『端点调用失败』」的映射，额度用完（402）就变成一句没信息量的废话，
        // 而且每加一家又要补一条分支（2026-10-31 用户：「统一调整，不要留长尾」）。
        let why = crate::assistant::errors::friendly(&format!("status {code}")).message;
        return Err(format!("{} · {url}", why.trim_end_matches('。')));
    }
    let body: serde_json::Value = res
        .json()
        .await
        .map_err(|e| format!("{url} 返回的不是 JSON：{e}"))?;
    let mut models: Vec<(String, crate::assistant::caps::Limits)> = body
        .get("data")
        .and_then(|d| d.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|m| {
                    let id = json::opt_text(m, "id")?.to_owned();
                    // 端点可能带窗口 / 输出上限，字段名各家不同 ⇒ 交给唯一出口认。
                    Some((id, crate::assistant::caps::endpoint_limits(m)))
                })
                .collect()
        })
        .unwrap_or_default();
    models.sort_by(|a, b| a.0.cmp(&b.0));
    models.dedup_by(|a, b| a.0 == b.0);
    Ok(models)
}

/// `POST /api/assistant/probe-models` —— 拿**这张表单**的 provider/key/host 去端点拉一次
/// 模型名单（**不落勾选**，只回给前端展示）。
///
/// 用途有两个（2026-10-22 起模型以**手输 ID** 为主，探测降级为辅助）：
///   ① **连通性自检**：key / Base URL 填错在这里立刻暴露，比发第一条消息才报错好；
///   ② 「获取模型列表」弹窗的数据源：用户勾中的追加进手输名单，而不是全选落盘
///      （网关「别名模型」如 `ark-code-latest` 根本不在 `/models` 返回里，只能手填）。
///
/// ⚠️ 若该 provider 已配过 key，顺手把端点返回的**全量名单**缓存进
///    `available_models`（「从名单挑」重开时不用再打端点）——这跟用户想用哪些无关。
///
/// 请求：`{ provider: "deepseek", api_key: "sk-…", host: "https://…" }`（host 可空 = 默认）。
/// 响应：`{ ok: true, models: [{ id, context_window }] }` 或 `{ ok: false, error: "连不上…" }`。
async fn assistant_probe_models(
    State(state): State<UiState>,
    Json(req): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, Response> {
    let provider = req
        .get("provider")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| fail(StatusCode::BAD_REQUEST, "缺 provider"))?;
    let api_key = req
        .get("api_key")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| fail(StatusCode::BAD_REQUEST, "缺 api_key"))?;
    let host = req
        .get("host")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    // 造一份临时的 AssistantSettings 喂 `fetch_model_list_for`（它只吃这个结构）。
    let mut tmp = crate::config::AssistantSettings::default();
    tmp.keys.insert(
        provider.to_owned(),
        crate::config::ProviderKey {
            api_key: api_key.to_owned(),
            host: host.map(str::to_owned),
            models: Vec::new(),
            verified_models: Vec::new(),
            available_models: Vec::new(),
            vision_models: Vec::new(),
            model_contexts: Default::default(),
            model_outputs: Default::default(),
            model_budgets: Default::default(),
        },
    );
    match fetch_model_list_for(&tmp, provider).await {
        Ok(list) => {
            // 缓存全量名单 + 端点实测的两项能力（这家已配过 key 才写盘，否则静默跳过）。
            if let Ok(mut cfg) = Config::load_or_default(&state.config_path) {
                if let Some(k) = cfg.assistant.keys.get_mut(provider) {
                    k.available_models = list.iter().map(|(id, _)| id.clone()).collect();
                    for (id, lim) in &list {
                        if let Some(ctx) = lim.context {
                            k.model_contexts.insert(id.clone(), ctx);
                        }
                        if let Some(out) = lim.output {
                            k.model_outputs.insert(id.clone(), out);
                        }
                    }
                    let _ = cfg.save(&state.config_path);
                }
            }
            let models: Vec<serde_json::Value> = list
                .into_iter()
                .map(|(id, endpoint)| {
                    // 端点自己说了 ⇒ 确定值；没说 ⇒ 查目录 / 族表（`limits_known`）；
                    // 都没有 ⇒ `null`（=「不确定」，前端别摆数字，让用户自己填）。
                    let known = crate::assistant::caps::limits_known(&id);
                    let ctx = endpoint.context.or(known.context);
                    let out = endpoint.output.or(known.output);
                    serde_json::json!({
                        "id": id,
                        "context_window": ctx,
                        "max_output_tokens": out,
                    })
                })
                .collect();
            Ok(Json(serde_json::json!({ "ok": true, "models": models })))
        }
        Err(why) => Ok(Json(serde_json::json!({ "ok": false, "error": why }))),
    }
}

// ── 执行视图：某一次执行的详情 / 停止 ────────────────────────────────
//
// 「执行视图」要的是「这次 agent 到底干了什么」：触发事件 + 执行状态 + 产物卡片。
// 产物（本连接的 `operation_logs` 实体变更）**只在内存**、且可能几百 KB，所以单独开一条
// 端点**按需**拉 —— 不塞进每 5 秒一次的 `/api/status`。

#[derive(Deserialize)]
struct RunQuery {
    connection: String,
    run_id: String,
    // 带上文（这条会话所在线程里，它之前的每一轮）。界面**只在选中/发消息后的第一拍**
    // 带 —— 它不随轮询变，选定时拉一次就够。
    thread: Option<u8>,
    /// 带上文时**最多拿几轮**（界面分页：只先看最近 N 轮，往上滚再加载更早的）。
    /// 省略 = `THREAD_VIEW_TURNS`。⚠️ 压缩/摘要那一格仍按全量口径算，不受它影响。
    #[serde(default)]
    turns: Option<usize>,
    /// `0` = **不要正文**（只回状态 / 审批 / 产物 / `lines_version`）。
    ///
    /// ⚠️ 轮询（5 秒一拍、工具帧后 200ms、停止后补拍）只要「这一轮现在什么状态」，
    ///    正文由 SSE 那条路负责 —— 以前每拍都把整份 `lines` 拉一遍并覆盖前端那份，
    ///    前端于是得手动维持「SSE 写的数组 == 渲染用的数组」，切后台回来还会一帧一次
    ///    全量重拉（2026-11-10 用户报卡死）。现在轮询不碰正文，`lines_version` 仍照常回，
    ///    前端拿它和自己已应用到的版本对账，不连续就重连 SSE 拿快照。
    #[serde(default)]
    lines: Option<u8>,
    /// `1` = 状态轮询的**瘦身版**：不读正文、也不回工具调用（工具帧来了再拉完整详情）。
    #[serde(default)]
    lean: Option<u8>,
    /// 这条执行属于哪条会话。知道的话，老执行只读那一个历史文件，不扫全部会话。
    #[serde(default)]
    thread_id: Option<String>,
}

/// `GET /api/runs?connection=…&run_id=…[&thread=1]` —— 执行视图打开时拉一次，之后跟着刷新按钮拉。
async fn get_run(
    State(state): State<UiState>,
    Query(q): Query<RunQuery>,
) -> Result<Json<crate::status::RunDetail>, Response> {
    let with_lines = q.lines != Some(0);
    let lean = q.lean == Some(1) && !with_lines;
    let tid = q.thread_id.as_deref().filter(|s| !s.trim().is_empty());
    let mut detail = match (with_lines, lean, tid) {
        // 老执行：知道会话 id 时只读那一个历史文件。
        (true, _, Some(tid)) => state
            .status
            .run_detail_in_thread(&q.connection, &q.run_id, tid),
        (true, _, None) => state.status.run_detail(&q.connection, &q.run_id),
        (false, true, Some(tid)) => state
            .status
            .run_detail_lean_in_thread(&q.connection, &q.run_id, tid),
        (false, true, None) => state.status.run_detail_lean(&q.connection, &q.run_id),
        (false, false, Some(tid)) => state
            .status
            .run_detail_status_in_thread(&q.connection, &q.run_id, tid),
        (false, false, None) => state
            .status
            .run_detail_status(&q.connection, &q.run_id),
    }
    .ok_or_else(|| {
            fail(
                StatusCode::NOT_FOUND,
                anyhow::anyhow!("这次执行已经不在列表里了（可能被更新的执行挤掉了）"),
            )
        })?;
    // 助手 `open_browser` 推来的待打开地址：轮询快照这里**取走并清空**（一次性信号）。
    // 必须在端点里 drain、不能塞进 `run_detail` —— SSE 流也调 `run_detail`，会先掏空。
    detail.web_urls = state.status.drain_web_urls();
    // 状态轮询（`lines=0`）在取详情时就已经跳过正文了（`run_detail_status`）——
    // `lines_version` 仍回，前端拿它跟已应用到的版本对账。
    // 线程那一页带几轮（**只是展示上限**：占用与压缩判据按整条会话算，见 `thread_window_and_usage`）。
    if q.thread.unwrap_or(0) != 0 {
        // 占用要说窗口多大 ⇒ 读一次配置（只认用户在配置里填的那一个）。
        // 只在带 `?thread=1` 的这一拍读（选中 / 发消息后的第一拍），不是 1 秒一轮的轮询。
        let cfg = Config::load_or_default(&state.config_path)
            .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let want = q
            .turns
            .unwrap_or(THREAD_VIEW_TURNS)
            .clamp(1, THREAD_VIEW_TURNS);
        let (turns, usage) =
            state
                .status
                .thread_window_and_usage(
                    &q.connection,
                    &q.run_id,
                    tid,
                    want,
                    &cfg.assistant,
                );
        detail.thread = turns;
        detail.context = usage;
        // 会话级摘要：跟上面算占用读的是同一条会话（算 usage 时内部已经读过一次，
        // 这里再读一次是纯内存/单文件的小开销，只在 `?thread=1` 这一拍发生，不是每秒轮询）。
        // 正文用后端唯一的 md_to_html 现渲，前端不再自己写一份渲染。
        detail.context_summary = crate::threads::find(&q.connection, &detail.run.thread_id)
            .and_then(|t| t.compaction)
            .map(|c| crate::status::SessionSummary {
                summary_html: crate::files::md_to_html(&c.summary),
                summary: c.summary,
                through_run: c.through_run,
                at: c.at,
            });
    }
    Ok(Json(detail))
}

#[derive(Deserialize)]
struct RunOutputQuery {
    run_id: String,
}

/// `GET /api/runs/output?run_id=…` —— 这一轮的**原始输出全文**（`logs/<执行 id>.json`）。
///
/// 只有一处用得到：CLI 终端那一轮**已经结束**时的静态回放（进程不在了、连不上 WS，
/// 只能把当初落盘的 scrollback 灌回 xterm）。轮次行是瘦的、不带正文，所以 `/api/runs`
/// 拿不到它 —— 让它按需单独来取，别逼每条会话的每一次加载都背着这 64 KB。
///
/// 文件不存在 ⇒ 两格都是 `null`（这一轮没输出，或被清理过），不是 404：
/// 界面据此显示一个空终端，而不是弹「加载失败」。
async fn get_run_output(
    Query(q): Query<RunOutputQuery>,
) -> Result<Json<crate::history::RunOutput>, Response> {
    crate::history::read_output(&q.run_id)
        .map(|o| Json(o.unwrap_or_default()))
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))
}

#[derive(Deserialize)]
struct SubagentQuery {
    run_id: String,
}

#[derive(Deserialize)]
struct RunMediaQuery {
    /// 连接名（`RunRecord` 按连接分文件存，`history::find` 要它才能定位）。
    #[serde(default)]
    name: String,
    #[serde(default)]
    run_id: String,
    /// 哪一步工具调用（`ToolCallRecord.id`）。
    #[serde(default)]
    call: String,
}

/// `GET /api/runs/media?name=…&run_id=…&call=…` —— 某一步工具**读到 / 拍下的那张图**。
///
/// 2026-11-14 用户：「如果截图、读取了图片，完全看不到，只能有路径吗？」
/// 图片字节在写工具记录时被丢掉了（`result` 只收文字那几段），所以图只能**现读**。
///
/// ⚠️ 路径**不在请求里**：只认后端记在 `ToolCallRecord.image` 上的那一条。调用方能决定的
///    只有「哪一步」，读得到什么完全取决于这一轮真读过什么 —— 不能拿 token 当读盘后门
///    （`/api/fs/raw` 那边也是同一个道理，绝对路径一律 400）。
async fn run_media(
    State(state): State<UiState>,
    Query(q): Query<RunMediaQuery>,
) -> Result<Response, Response> {
    let name = q.name.trim();
    if name.is_empty() || q.run_id.trim().is_empty() || q.call.trim().is_empty() {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            anyhow::anyhow!("要带连接名 / 执行 id / 调用 id"),
        ));
    }
    let (path, mime, workdir) = state
        .status
        .tool_image(name, q.run_id.trim(), q.call.trim())
        .ok_or_else(|| {
            fail(
                StatusCode::NOT_FOUND,
                anyhow::anyhow!("这一步没有带图（或记录里没有这一步）"),
            )
        })?;
    let as_is = std::path::PathBuf::from(&path);
    let abs = if as_is.is_absolute() {
        as_is
    } else {
        // 相对路径是「相对这条会话的工作目录」—— 工具当初就是这么解的。
        let wd = workdir.filter(|w| !w.trim().is_empty()).ok_or_else(|| {
            fail(
                StatusCode::BAD_REQUEST,
                anyhow::anyhow!("这条会话没记工作目录，拼不出这张图的位置"),
            )
        })?;
        std::path::Path::new(&wd).join(as_is)
    };
    let meta = tokio::fs::metadata(&abs).await.map_err(|_| {
        fail(
            StatusCode::NOT_FOUND,
            anyhow::anyhow!("这张图已经不在了（会话的临时目录会自己清）"),
        )
    })?;
    if !meta.is_file() {
        return Err(fail(StatusCode::BAD_REQUEST, anyhow::anyhow!("这不是个文件")));
    }
    if meta.len() > RAW_MAX {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            anyhow::anyhow!("这张图太大了，不在这里显示"),
        ));
    }
    let bytes = tokio::fs::read(&abs)
        .await
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, anyhow::anyhow!("读图失败：{e}")))?;
    // mime 以记录里那份为准（落记录时按扩展名判的），没有就现判一次。
    let mime = if mime.trim().is_empty() {
        crate::files::raw_mime(&abs).to_owned()
    } else {
        mime
    };
    // 不缓存：图可能被同一路径重写（截图脚本一天跑十遍），缓存住就成了上一版的截图。
    Ok((
        [
            (axum::http::header::CONTENT_TYPE, mime),
            // SVG 也算图片：`<img>` 里不执行脚本，但别让浏览器把它嗅成 HTML。
            (
                axum::http::header::X_CONTENT_TYPE_OPTIONS,
                "nosniff".to_owned(),
            ),
            (axum::http::header::CACHE_CONTROL, "no-store".to_owned()),
        ],
        bytes,
    )
        .into_response())
}

/// `GET /api/runs/subagent?run_id=…` —— 这一轮派出去的**子代理各自走过哪些步**
/// （`logs/<执行 id>-sub.jsonl`）。
///
/// 右侧那一栏每秒读它一次：步骤是一条一行**边跑边落**的，所以跑的过程中就读得到，
/// 跑完、重启以后还是读它 —— 一份文件、一个出口，不搞「实时一套、回看一套」两码事。
/// 没派过子代理 ⇒ 空数组（不是 404：那是事实，不是错误）。
async fn get_run_subagents(
    Query(q): Query<SubagentQuery>,
) -> Result<Json<Vec<crate::history::SubRun>>, Response> {
    crate::history::subs_of(&q.run_id)
        .map(Json)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))
}

#[derive(Deserialize)]
struct FeedQuery {
    connection: String,
    /// 只看这条会话（给了就只返回它的工具事件 + 这一轮的起点）。
    thread: Option<String>,
}

#[derive(Serialize)]
struct FeedResponse {
    /// 云端实体变更（连接级；界面按 `turn_started_at` 过滤出这一轮）。
    items: Vec<crate::status::Artifact>,
    /// 本机 MCP 工具调用（start/end 已合并；给了 `thread` 就只剩这条会话的）。
    tool_events: Vec<crate::status::ToolEvent>,
    /// 这一轮的起点（RFC3339）；没有轮次记录 ⇒ `None`。
    turn_started_at: Option<String>,
    /// 这条会话**每一轮**的起点（RFC3339，升序，最多 60 个）。
    ///
    /// 「动态」按轮分栏：右侧列表一轮一条、左侧看那一轮的调用链 —— 只给「当前这一轮」
    /// 的起点画不出历史轮次（2026-10-25）。给了 `thread` 才有值。
    turn_marks: Vec<String>,
}

/// `GET /api/feed?connection=&thread=` —— 「动态」面板的数据源。
///
/// 面板 2 秒一轮全量拉（上限 `status::FEED_MAX` = 200 条，量小，不搞游标）。
/// ⚠️ 工具调用是**这一轮**的（按 thread 过滤）；云端变更没有 thread 归属，
///    由界面按 `turn_started_at` 过滤 —— 老数据不主动往界面上端。
async fn get_feed(
    State(state): State<UiState>,
    Query(q): Query<FeedQuery>,
) -> Result<Json<FeedResponse>, Response> {
    let thread = crate::config::filled(q.thread.as_deref());
    let mut tool_events = state.status.tool_events(&q.connection);
    if let Some(t) = thread {
        tool_events.retain(|e| e.thread_id.as_deref() == Some(t));
    }
    // 正文类字段（「内容」/「描述」）在这里现渲染成 HTML —— 面板只管 `{@html}`，
    // 不自己认 markdown（判据和渲染器都在 `status::render_feed_prose`）。
    let mut items = state.status.feed(&q.connection);
    crate::status::render_feed_prose(&mut items);
    Ok(Json(FeedResponse {
        items,
        tool_events,
        turn_started_at: thread.and_then(|t| state.status.turn_started_at(t)),
        turn_marks: thread
            .map(|t| state.status.turn_marks(t))
            .unwrap_or_default(),
    }))
}

#[derive(Deserialize)]
struct ClearFeedReq {
    connection: String,
}

/// `POST /api/feed/clear` —— 清掉一个连接「动态」里的本机工具事件与云端变更缓存。
/// 不动后端的审计日志：下次采集只从「现在」开始，历史要看去执行记录 / 审计页。
async fn clear_feed(
    State(state): State<UiState>,
    Json(req): Json<ClearFeedReq>,
) -> Result<Json<serde_json::Value>, Response> {
    state.status.clear_feed(&req.connection);
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// mcp-adapter 推上来的一条工具事件。
#[derive(Deserialize)]
struct McpEventReq {
    id: String,
    /// `start` / `end`
    phase: String,
    tool: String,
    #[serde(default)]
    args: Option<String>,
    #[serde(default)]
    at: Option<String>,
    #[serde(default)]
    is_error: Option<bool>,
    #[serde(default)]
    result: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    duration_ms: Option<u64>,
    #[serde(default)]
    connection: Option<String>,
    #[serde(default)]
    thread_id: Option<String>,
    /// agentd 注入的终端 id（CLI 把它吞掉时为空）。
    #[serde(default)]
    term: Option<String>,
    /// 上报方自己的 pid —— CLI 把注入的 env 全清掉时，靠它沿父进程链找回是哪条终端。
    #[serde(default)]
    pid: Option<u32>,
}

/// 上报时间统一换成本机时区（RFC3339）。
///
/// 适配器发的是 UTC（`+00:00`），而轮次起点（`status::now()` / 终端回车）是本机时区：
/// 不归一化，东八区里「这一轮刚发生的调用」会比起点早 8 小时，界面会把它当旧数据藏掉。
fn normalize_at(raw: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(raw)
        .map(|d| d.with_timezone(&chrono::Local).to_rfc3339())
        .unwrap_or_else(|_| raw.to_owned())
}

/// `POST /api/mcp/policy` —— 前置策略钩子（docs/38）：外部 MCP 客户端写工具前问人。
///
/// 用 `/api/mcp/events` 同一把 ingest token（`~/.projecty/agentd-ingest.json`）：
/// mcp-adapter 被 CLI 起子进程时环境变量会被清掉，靠这份盘上入口回连，跟动态上报同路。
/// 挂卡走 `companion::handle` —— 跟内置助手云端门阀同一套选项卡 / 会话例外，
/// 只是没有 IM 上下文（外部客户端不在群里）。
async fn mcp_policy(
    State(state): State<UiState>,
    headers: HeaderMap,
    Json(req): Json<crate::assistant::companion::PolicyRequest>,
) -> Result<Json<serde_json::Value>, Response> {
    let got = headers
        .get("X-Projecty-Ingest")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if got.is_empty() || got != state.ingest_token.as_str() {
        return Err((StatusCode::FORBIDDEN, "ingest token 不对").into_response());
    }
    let resp = crate::assistant::companion::handle(&state.status, req).await;
    Ok(Json(serde_json::to_value(resp).unwrap_or_else(|_| {
        serde_json::json!({ "decision": "deny", "reason": "审批响应序列化失败" })
    })))
}

/// `POST /api/mcp/events` —— 本机工具调用上报口（mcp-adapter → agentd）。
///
/// ⚠️ 用**专用 token**（`PROJECTY_AGENTD_EVENTS_TOKEN`，只注入 PTY 环境变量）：
///    界面 token 会写进页面，CLI 子进程和它的 MCP 子进程不该拿到它。
async fn mcp_events(
    State(state): State<UiState>,
    headers: HeaderMap,
    Json(req): Json<McpEventReq>,
) -> Result<Json<serde_json::Value>, Response> {
    let got = headers
        .get("X-Projecty-Ingest")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if got.is_empty() || got != state.ingest_token.as_str() {
        return Err((StatusCode::FORBIDDEN, "ingest token 不对").into_response());
    }
    let raw_conn = crate::config::filled(req.connection.as_deref()).map(str::to_owned);
    let raw_thread = crate::config::filled(req.thread_id.as_deref()).map(str::to_owned);
    // 归属：环境变量完好的路径直接带 connection；Cursor 这类 CLI 起 MCP 子进程时会
    // 把注入的 env 全清掉 ⇒ 用 term（万一还在）/ pid 祖先链反查是哪条终端。
    // `ps` 是阻塞调用，丢到 blocking 池，别占 runtime worker。
    let resolved = if raw_conn.is_some() && raw_thread.is_some() {
        None
    } else {
        let status = state.status.clone();
        let term = req.term.clone();
        let pid = req.pid;
        tokio::task::spawn_blocking(move || status.resolve_ingest(term.as_deref(), pid))
            .await
            .ok()
            .flatten()
    };
    let (conn, thread) = match resolved {
        Some((c, t)) => (raw_conn.or(Some(c)), raw_thread.or(t)),
        None => (raw_conn, raw_thread),
    };
    let Some(conn) = conn else {
        // 没带连接（不认识的调用方）就静默丢掉，别把事件挂到错的 Key 上。
        // 留一条 debug：将来「动态不亮」时能看出事件到底有没有到、卡在哪一步。
        tracing::debug!(tool = %req.tool, term = ?req.term, pid = ?req.pid, "工具事件认不出归属，丢弃");
        return Ok(Json(serde_json::json!({ "ok": true, "skipped": true })));
    };
    let at = crate::config::filled(req.at.as_deref())
        .map(normalize_at)
        .unwrap_or_else(crate::status::now);
    // 工具事件可能先于「按回车」到达（CLI 自动续跑）：没有起点就用第一条事件兜底。
    if let Some(t) = thread.as_deref() {
        state.status.ensure_turn(t, &at);
    }
    let is_start = req.phase == "start";
    state.status.upsert_tool_event(
        &conn,
        crate::status::ToolEvent {
            id: req.id,
            at: at.clone(),
            finished_at: if is_start { None } else { Some(at) },
            tool: req.tool,
            args: req.args,
            is_error: req.is_error,
            result: req.result,
            error: req.error,
            duration_ms: req.duration_ms,
            thread_id: thread,
        },
    );
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// 只关心「用哪条连接的身份」的查询参数（其余参数原样透传给后端）。
#[derive(Deserialize)]
struct ConnQuery {
    connection: Option<String>,
}

/// 从后端 `ApiEnvelope` 里取 `data`（没有就原样返回）。
fn unwrap_envelope(v: serde_json::Value) -> serde_json::Value {
    match v {
        serde_json::Value::Object(mut m) => match m.remove("data") {
            Some(data) => data,
            None => serde_json::Value::Object(m),
        },
        other => other,
    }
}

/// `GET /api/pending-changes?connection=&status=pending&task_key=…` —— 代理后端待审批单。
///
/// 上游挂了不报错：回 `{ok:false,error,items:[]}`，面板照常画（待审批只是附加节点）。
async fn pending_changes(
    State(state): State<UiState>,
    Query(q): Query<ConnQuery>,
    RawQuery(raw): RawQuery,
) -> Result<Json<serde_json::Value>, Response> {
    let cfg = Config::load_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    // 查询串原样转发（status / task_key …）：这里只拆成键值对，编码由 `join_url` 重做 ——
    // 拆开是为了**不把调用点变回拼字符串**，参数集合仍是后端说了算（agentd 不认识的一律照转）。
    let kept: Vec<(String, String)> = raw
        .as_deref()
        .map(|s| {
            url::form_urlencoded::parse(s.as_bytes())
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect()
        })
        .unwrap_or_default();
    let query: Vec<(&str, &str)> = kept.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let wanted = crate::config::filled(q.connection.as_deref());
    Ok(Json(
        match backend_call(
            &cfg,
            wanted,
            reqwest::Method::GET,
            &["api", "v1", "pending-changes"],
            &query,
        )
        .await
        {
            Ok(v) => unwrap_envelope(v),
            Err(why) => serde_json::json!({ "ok": false, "error": why, "items": [] }),
        },
    ))
}

/// `GET /api/pending-changes/{id}?connection=` —— 一条待审批单的详情（含变更前的值）。
async fn pending_change_detail(
    State(state): State<UiState>,
    axum::extract::Path(id): axum::extract::Path<String>,
    Query(q): Query<ConnQuery>,
) -> Result<Json<serde_json::Value>, Response> {
    let cfg = Config::load_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let wanted = crate::config::filled(q.connection.as_deref());
    Ok(Json(
        match backend_call(
            &cfg,
            wanted,
            reqwest::Method::GET,
            &["api", "v1", "pending-changes", id.as_str()],
            &[],
        )
        .await
        {
            Ok(v) => unwrap_envelope(v),
            Err(why) => serde_json::json!({ "ok": false, "error": why }),
        },
    ))
}

#[derive(Deserialize)]
struct ScheduleImpactQuery {
    connection: Option<String>,
    task_key: String,
    /// 待审批单 id：后端从它的 payload 里读「改成什么」，跟当前库里的值对比。
    change_id: Option<String>,
}

/// `GET /api/schedule-impact?connection=&task_key=&change_id=` —— 排期变更的宏观影响。
///
/// 全量在**后端**算（依赖 DAG、里程碑/阶段窗口都在那边），这里只做带身份的转发。
async fn schedule_impact(
    State(state): State<UiState>,
    Query(q): Query<ScheduleImpactQuery>,
) -> Result<Json<serde_json::Value>, Response> {
    let cfg = Config::load_or_default(&state.config_path)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let wanted = crate::config::filled(q.connection.as_deref());
    let change_id = crate::config::filled(q.change_id.as_deref());
    let query: Vec<(&str, &str)> = change_id.map(|c| ("change_id", c)).into_iter().collect();
    Ok(Json(
        match backend_call(
            &cfg,
            wanted,
            reqwest::Method::GET,
            &["api", "v1", "tasks", q.task_key.as_str(), "schedule-impact"],
            &query,
        )
        .await
        {
            Ok(v) => unwrap_envelope(v),
            Err(why) => serde_json::json!({ "ok": false, "error": why }),
        },
    ))
}

/// 界面「上文」最多显示几轮（带 `?thread=1` 时）。
const THREAD_VIEW_TURNS: usize = 30;

#[derive(Deserialize)]
struct StreamQuery {
    connection: String,
    run_id: String,
}

/// `subagent_stream` 那条 unfold 流的滚动状态。
struct SubStreamState {
    rx: tokio::sync::broadcast::Receiver<crate::status::SubStepEvent>,
    run_id: String,
    ka: tokio::time::Instant,
}

/// `run_stream` 那条 unfold 流的滚动状态。
///
/// `closing` = 这一帧发完就结束响应体（收到终帧 / 已收尾的执行补完终帧）。
struct StreamState {
    rx: tokio::sync::broadcast::Receiver<crate::status::LiveEvent>,
    /// 已转发到的版本号。
    last_v: u64,
    /// 下一次保活注释帧的时刻。
    ka: tokio::time::Instant,
    /// 还没送出的首帧（权威快照）。
    first: Option<Event>,
    /// 已收尾的执行：快照之后要补的终帧。
    tail: Option<Event>,
    closing: bool,
}

/// `GET /api/runs/stream?token=&connection=&run_id=` —— AI 输出的**逐字推送**（SSE）。
///
/// 轮询（`/api/runs`）只兜底状态/产物；这条负责「它一开口这里就动」。
///
/// 帧型（都是 `data:` JSON）：
/// - `{"t":"snapshot", v, lines, truncated}` —— 连上先给全量；
/// - `{"t":"line", append, k, t, h?, v, n}` —— 增量（见 `status::LiveEvent`）；
/// - `{"t":"resync"}` —— 服务端丢过事件（订阅者 lag），前端据此全量重拉；
/// - 注释帧 `: ping` —— 15 秒保活（代理会掐闲置连接）。
///
/// ⚠️ EventSource **设不了自定义头** ⇒ token 走 query，由 `auth_mw` 统一校验；
///     这里只管「Origin 不是本机一律 403」。
async fn run_stream(
    State(state): State<UiState>,
    Query(q): Query<StreamQuery>,
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<Event, std::convert::Infallible>>>, Response> {
    if let Some(origin) = headers.get("origin").and_then(|v| v.to_str().ok())
        && !origin_host_is_local(origin)
    {
        return Err((StatusCode::FORBIDDEN, "Origin 不是本机").into_response());
    }
    // 先订阅、再快照：广播从订阅那一刻开始缓冲，二者之间到的增量按版本号过滤重放，
    // 不丢不重（与 `term_ws` 的 snapshot + subscribe 同一套路）。
    let rx = state.status.subscribe_live();
    let Some(detail) = state.status.run_detail(&q.connection, &q.run_id) else {
        return Err(fail(
            StatusCode::NOT_FOUND,
            anyhow::anyhow!("这次执行已经不在列表里了"),
        ));
    };
    let run_id = q.run_id.clone();
    let snap = serde_json::json!({
        "t": "snapshot",
        "v": detail.lines_version,
        "lines": detail.lines,
        "truncated": detail.lines_truncated,
    });
    // 连上一条**已经结束**的执行：没有后续帧可等，直接「快照 + 终帧」两条然后收尾。
    // 不做这件事的话，重连（EventSource 在流关闭后会自动重连一次）就会挂在一条永远
    // 不会再有事件的流上吃 ping。
    let finished = !detail.run.is_active();
    let end_now = finished.then(|| {
        Event::default()
            .json_data(serde_json::json!({
                "t": "end",
                "v": detail.lines_version,
                "lines": detail.lines,
                "truncated": detail.lines_truncated,
            }))
            .expect("终帧一定能序列化")
    });
    let stream = futures_util::stream::unfold(
        StreamState {
            rx,
            last_v: detail.lines_version,
            ka: tokio::time::Instant::now(),
            first: Some(Event::default().json_data(snap).expect("快照一定能序列化")),
            tail: end_now,
            closing: false,
        },
        move |mut st| {
            // FnMut 每次调用都要把上下文搬进 async 块 ⇒ 先 clone 一份（原变量只借不搬）
            let run_id = run_id.clone();
            async move {
                if st.closing {
                    return None;
                }
                // 首帧（快照）先走
                if let Some(ev) = st.first.take() {
                    return Some((Ok(ev), st));
                }
                // 连上已结束的执行：快照之后补终帧，然后结束响应体
                if let Some(ev) = st.tail.take() {
                    st.closing = true;
                    return Some((Ok(ev), st));
                }
                loop {
                    tokio::select! {
                        got = st.rx.recv() => match got {
                            // 只转发这次执行的增量；别的执行的直接跳过
                            Ok(ev) if ev.run_id == run_id => {
                                // 终帧不看版本号：它可能跟最后一帧同版本，但它是
                                // 「正文定稿」的信号，绝不能按「推过了」丢掉。
                                // 线上形状与快照同构（`t:"end"`），前端只认这一种。
                                if let Some(end) = ev.end {
                                    let frame = serde_json::json!({
                                        "t": "end",
                                        "v": ev.v,
                                        "lines": end.lines,
                                        "truncated": end.truncated,
                                    });
                                    let Ok(item) = Event::default().json_data(frame) else {
                                        return None;
                                    };
                                    // 终帧之后这条流再没有内容：把响应体收掉，前端收到
                                    // 这帧会自己 close（不主动断的话 EventSource 会自动
                                    // 重连，一条跑完的执行被反复订阅）。
                                    st.closing = true;
                                    return Some((Ok(item), st));
                                }
                                if ev.v <= st.last_v {
                                    continue; // 快照之前就推过的，前端已经有了
                                }
                                st.last_v = ev.v;
                                let Ok(item) = Event::default().json_data(ev) else {
                                    return None;
                                };
                                return Some((Ok(item), st));
                            }
                            Ok(_) => continue,
                            // 缓冲被冲垮（前端消费太慢）⇒ 告诉它全量重拉，别将就
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                                let item = Event::default()
                                    .json_data(serde_json::json!({"t": "resync"}))
                                    .expect("字面量一定能序列化");
                                return Some((Ok(item), st));
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                        },
                        _ = tokio::time::sleep_until(st.ka + Duration::from_secs(15)) => {
                            st.ka = tokio::time::Instant::now();
                            return Some((Ok(Event::default().comment("ping")), st));
                        }
                    }
                }
            }
        },
    );
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

/// `GET /api/runs/subagent-stream?token=&connection=&run_id=` —— 子代理步骤的逐字推送。
///
/// 盘上那份 `logs/<执行 id>-sub.jsonl` 按 400 字攒批写（历史回看读它），跑动中的右栏
/// 不能跟着攒 —— 这条流每收到模型一个片段就推一帧，跟主回复的打字机效果同口径。
/// 独立通道（`Status::sub_tx`）而非复用 `/api/runs/stream`：子代理吐字快，混进主流
/// 会给中栏订阅端每 token 塞一条它立刻要丢的帧，还可能挤掉正文帧。
///
/// 帧型：`{"t":"step","id","task","kind","text"}` / `{"t":"resync"}` / `: ping`。
/// 界面自己拿 `GET /api/runs/subagent` 做首帧与断线重连的权威快照。
async fn subagent_stream(
    State(state): State<UiState>,
    Query(q): Query<StreamQuery>,
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<Event, std::convert::Infallible>>>, Response> {
    if let Some(origin) = headers.get("origin").and_then(|v| v.to_str().ok())
        && !origin_host_is_local(origin)
    {
        return Err((StatusCode::FORBIDDEN, "Origin 不是本机").into_response());
    }
    let rx = state.status.subscribe_sub_steps();
    let stream = futures_util::stream::unfold(
        SubStreamState {
            rx,
            run_id: q.run_id,
            ka: tokio::time::Instant::now(),
        },
        move |mut st| {
            let run_id = st.run_id.clone();
            async move {
                loop {
                    tokio::select! {
                        got = st.rx.recv() => match got {
                            Ok(ev) if ev.run_id == run_id => {
                                let Ok(item) = Event::default().json_data(serde_json::json!({
                                    "t": "step",
                                    "id": ev.id,
                                    "task": ev.task,
                                    "kind": ev.kind,
                                    "text": ev.text,
                                })) else { return None };
                                st.ka = tokio::time::Instant::now();
                                return Some((Ok(item), st));
                            }
                            Ok(_) => continue,
                            // 广播缓冲被冲垮 ⇒ 让界面回盘上重取一份快照。
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                                let item = Event::default()
                                    .json_data(serde_json::json!({"t": "resync"}))
                                    .expect("字面量一定能序列化");
                                return Some((Ok(item), st));
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                        },
                        _ = tokio::time::sleep_until(st.ka + Duration::from_secs(15)) => {
                            st.ka = tokio::time::Instant::now();
                            return Some((Ok(Event::default().comment("ping")), st));
                        }
                    }
                }
            }
        },
    );
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

/// `POST /api/approvals/resolve` —— 用户在确认框上点了允许/拒绝。
///
/// `remember` = 「这个工作区的这一件以后不再问」（勾了才传 true）。
/// 409 = 这条已经处理过了（工具可能刚超时撤了）—— 界面当无事发生。
#[derive(Deserialize)]
struct ApproveReq {
    id: String,
    allow: bool,
    #[serde(default)]
    remember: bool,
}

async fn approval_resolve(
    State(state): State<UiState>,
    Json(req): Json<ApproveReq>,
) -> Result<Json<serde_json::Value>, Response> {
    let ok = state
        .status
        .resolve_approval(&req.id, req.allow, req.remember);
    if !ok {
        return Err(fail(
            StatusCode::CONFLICT,
            anyhow::anyhow!("这条确认已经处理过了（或已超时撤回）"),
        ));
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// `POST /api/ask/resolve` —— 用户在 `ask_user` 的选项卡上点了一个选项。
///
/// `answer` = 选中选项的原文。409 = 这条已经处理过了（工具可能刚超时撤了）—— 界面当无事发生。
#[derive(Deserialize)]
struct AskResolveReq {
    id: String,
    answer: String,
}

async fn ask_resolve(
    State(state): State<UiState>,
    Json(req): Json<AskResolveReq>,
) -> Result<Json<serde_json::Value>, Response> {
    let ok = state.status.resolve_question(&req.id, req.answer);
    if !ok {
        return Err(fail(
            StatusCode::CONFLICT,
            anyhow::anyhow!("这个问题已经答过了（或已超时撤回）"),
        ));
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// `GET /api/browser/cmds` —— 界面上报「现在有什么要我在右侧浏览器里干的」。
///
/// ⚠️ **不取走**：工具协程还挂在通道上等结果，取走就等于把活吞了。
/// 界面（`stores/browserCmds.svelte.ts`）按 id 自己去重，重复领到同一条是常态。
async fn browser_cmds(State(state): State<UiState>) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "items": state.status.pending_browser_cmds() }))
}

/// `GET /api/pending` —— 进程里**所有**还在等用户答的条目（确认框 + 问答题）。
///
/// 跟 `/api/browser/cmds` 一样是「不分当前会话」的全局领活口，但**不取走**：
/// 答复走 `/api/approvals/resolve` / `/api/ask/resolve`（只认 id）。
async fn pending_asks(State(state): State<UiState>) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "items": state.status.pending_asks() }))
}

/// `POST /api/browser/resolve` —— 界面把浏览器那一趟的**结果原文**投回来。
///
/// `result` 是探针那段 JSON 的原文（或一句失败原因），由工具直接交给模型 ——
/// 后端不解析它，免得给一种「只有界面懂」的数据结构在 Rust 侧立个影子类型。
#[derive(Deserialize)]
struct BrowserResolveReq {
    id: String,
    result: String,
}

async fn browser_resolve(
    State(state): State<UiState>,
    Json(req): Json<BrowserResolveReq>,
) -> Result<Json<serde_json::Value>, Response> {
    if !state.status.resolve_browser_cmd(&req.id, req.result) {
        return Err(fail(
            StatusCode::CONFLICT,
            anyhow::anyhow!("这条浏览器指令已经过期了（工具那边等超时撤单了）"),
        ));
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// `POST /api/background/stop` —— 停掉助手起的一条常驻进程。
#[derive(Deserialize)]
struct BackgroundStopReq {
    id: String,
}

async fn background_stop(
    Json(req): Json<BackgroundStopReq>,
) -> Result<Json<serde_json::Value>, Response> {
    let ok = crate::background::stop(&req.id).await;
    Ok(Json(serde_json::json!({ "ok": ok })))
}

/// `POST /api/background/remove` —— 停掉并删掉一条后台任务（条幅上的删除 icon）。
#[derive(Deserialize)]
struct BackgroundRemoveReq {
    id: String,
}

async fn background_remove(
    Json(req): Json<BackgroundRemoveReq>,
) -> Result<Json<serde_json::Value>, Response> {
    let ok = crate::background::remove(&req.id).await;
    Ok(Json(serde_json::json!({ "ok": ok })))
}

/// `POST /api/e2e/background/spawn` —— e2e 注入一条真跑起来的后台任务。
/// ⚠️ 路由只在 `PROJECTY_E2E=1` 时挂（见 `e2e_routes`），这里不再判一次。
#[derive(Deserialize)]
struct E2eSpawnReq {
    command: String,
    workdir: String,
}

async fn e2e_background_spawn(
    Json(req): Json<E2eSpawnReq>,
) -> Result<Json<serde_json::Value>, Response> {
    let wd = PathBuf::from(&req.workdir);
    if !wd.is_dir() {
        return Ok(Json(
            serde_json::json!({ "ok": false, "error": "目录不存在" }),
        ));
    }
    match crate::background::spawn_shell(&wd, &req.command) {
        Ok(id) => Ok(Json(serde_json::json!({ "ok": true, "id": id }))),
        Err(e) => Ok(Json(serde_json::json!({ "ok": false, "error": e }))),
    }
}

#[derive(Deserialize)]
struct BgLogQuery {
    id: String,
}

/// `GET /api/background/log?id=` —— 某条**管道**后台任务的命令 + 只读输出。
///
/// 正常 `background: true` 的任务是真终端，走 `/api/background/ws` 接 xterm；
/// 这里是「前台跑满超时转后台」那批的退路：它们已经是管道进程，做不成终端。
async fn background_log(Query(q): Query<BgLogQuery>) -> Result<Json<serde_json::Value>, Response> {
    Ok(Json(match crate::background::find(&q.id) {
        Some(t) => serde_json::json!({
            "ok": true,
            "command": t.command,
            "running": t.running,
            "exit_code": t.exit_code,
            "tail": t.tail,
        }),
        // 老任务会被 `background::list` 顺手清掉 ⇒ 界面说「已经收掉了」，别画一块空白
        None => serde_json::json!({ "ok": false, "error": "这个后台任务已经收掉了" }),
    }))
}

#[derive(Deserialize)]
struct RunsListQuery {
    connection: String,
    /// 游标 = 上一页最后一条的 `<at>|<id>`。省略 = 第一页（最新的那一批）。
    #[serde(default)]
    before: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
    /// 只要某条会话（`crate::threads` 的 id）的那几轮 —— 点开一条会话时用。
    #[serde(default)]
    thread: Option<String>,
}

/// `GET /api/runs/list?connection=&before=&limit=` —— 工作台左栏会话列表**翻页**。
///
/// ⚠️ 为什么不复用 `/api/status`：那是 5 秒一次的高频轮询，每个连接只带内存里最近
///     `RUNS_KEPT_MEM`(20) 条。磁盘上每连接最多 2000 条，「滚到底加载更多」要的正是
///     更旧的那些 —— 只能按需、按游标翻。
/// ⚠️ 游标格式不对回 **400**，不静默当第一页 —— 否则用户滚到底会看到列表从头重来。
async fn list_runs(
    State(state): State<UiState>,
    Query(q): Query<RunsListQuery>,
) -> Result<Json<crate::status::RunPage>, Response> {
    let before = match q.before.as_deref() {
        None => None,
        Some(s) => Some(crate::status::parse_cursor(s).ok_or_else(|| {
            fail(
                StatusCode::BAD_REQUEST,
                anyhow::anyhow!("游标格式不对（应该是「时间|id」）"),
            )
        })?),
    };
    let limit = q.limit.unwrap_or(crate::status::RUNS_PAGE_DEFAULT);
    let thread = crate::config::filled(q.thread.as_deref());
    Ok(Json(state.status.run_page(
        &q.connection,
        thread,
        before,
        limit,
    )))
}

#[derive(Deserialize)]
struct ThreadsQuery {
    connection: String,
}

/// `GET /api/threads?connection=…` —— 这个连接的全部会话（最近活动的在前）。
///
/// ⚠️ 只回**元信息**（标题 / 目录 / 时间）：消息本体在 `/api/runs/list` 里，按 `thread_id` 关联。
/// ⚠️ 没有「完成状态」—— 会话是一条能一直聊下去的线程（用户 2026-10-18）。
///    `Thread::unread` 不是终态：它只是「最近一次跑完的结果你还没打开看过」这颗橙点，
///    点开就没了，会话本身照旧能接着聊（2026-11-06 用户加的）。
async fn list_threads(
    State(state): State<UiState>,
    Query(q): Query<ThreadsQuery>,
) -> Result<Json<serde_json::Value>, Response> {
    let all = crate::threads::load(&q.connection);
    // 定时任务和群机器人各有**自己的入口**，它们派生出来的专属会话都不进左栏 ——
    // 展示上分开，数据本体是同一个 `Thread`（2026-10-23 用户：「数据本体上和定时任务、
    // 群机器人没有任何区别」）。
    // 判据收在 `threads::is_automation_thread`（① 定时任务 = 被某条 job 占着；② 群机器人
    // = `im-`），这里只负责把 job 占着的 id 集合拼出来。
    // ⚠️ **无人值守不在这里**：它绑的是用户自己挑的普通会话，左栏该看得见。
    // **不给 `Thread` 加 `schedule_id` 字段**：加字段要改落盘格式、老文件还得兼容，
    // 而 job 那边本来就有 `thread_id`（`docs/26` §9.3）。
    let own: std::collections::HashSet<String> = crate::schedules::load()
        .into_iter()
        .filter(|j| j.connection == q.connection)
        .map(|j| j.thread_id.trim().to_owned())
        .filter(|t| !t.is_empty())
        .collect();
    let mut items: Vec<_> = all
        .iter()
        .filter(|t| !crate::threads::is_automation_thread(&t.id, &own))
        .cloned()
        .collect();
    items.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));

    // 群会话（`im-*`）**单独**返回 —— 左栏机器人组下的条目就是它们（2026-10-23 用户：
    // 「机器人做的会话任务作为条目」）。主列表保持剔除（目录分组不放它们），但机器人
    // 组要拿到每条群会话的**标题**（不是群名 / 项目名）⇒ 这里用 `thread_id_of` 反查
    // 「这条 im- 会话属于哪个机器人哪个群」。
    let cfg = Config::check_or_default(&state.config_path).ok();
    // (平台, app 键, chat_id, 状态键) 全枚举 —— 跟 `im_timeline` 那边同一套口径。
    // ⚠️ 算 hash 的 app 键**必须过 `im::run::app_key_for`**（企微要 `wecom:<bot_id>`，
    //    跟写入方一致）；这里的 `app_key` 只是配置里那份裸 id，别直接拿去算 id。
    // 值 = (状态键, chat_id, 群名)。群名是给左栏「这是哪个群」用的 ——
    // ⚠️ 绝不显示 `chat_id`（2026-10-27 用户：「一定不要在列表中直接显示 chatid」）。
    let mut by_id: std::collections::HashMap<String, (String, String, String)> =
        std::collections::HashMap::new();
    if let Some(cfg) = cfg {
        // (平台, 配置里那份裸 id, chat_id, 配置里手填的群名)。
        // ⚠️ 这里**不手拼状态键**（以前三家各拼一份，飞书那份连 `trim` 都没做）——
        //    状态键和算 hash 用的 app 键都出自 `im::run::app_key_for` 这一个出口。
        let mut bindings: Vec<(&str, String, String, String)> = Vec::new();
        for f in &cfg.feishu {
            if f.connection != q.connection {
                continue;
            }
            for g in &f.group {
                bindings.push((
                    "feishu",
                    f.app_id.clone(),
                    g.chat_id.clone(),
                    g.name.clone(),
                ));
            }
        }
        for w in &cfg.wecom {
            if w.connection != q.connection {
                continue;
            }
            for g in &w.group {
                bindings.push(("wecom", w.bot_id.clone(), g.chat_id.clone(), g.name.clone()));
            }
        }
        for d in &cfg.dingtalk {
            if d.connection != q.connection {
                continue;
            }
            for g in &d.group {
                bindings.push((
                    "dingtalk",
                    d.client_id.clone(),
                    g.chat_id.clone(),
                    g.name.clone(),
                ));
            }
        }
        // 自动发现过的群名（钉钉 `conversationTitle` / 飞书拉群列表）—— 一次读盘，
        // 别在循环里每群读一次文件。
        let auto_names = crate::im::state::chat_names();
        for (platform, bot_id, chat_id, cfg_name) in bindings {
            // ⚠️ `app_key_for`：企微 / 钉钉的会话 id 是用**带前缀**的状态键算出来的
            //    （写入方口径），这里必须一致，否则 `by_id` 里那把钥匙永远对不上磁盘上的
            //    `im-*` 会话 —— 症状就是「左栏机器人组里没有企微群会话」（2026-10-26 用户报）。
            // ⚠️ `chat_id` 两边都 `trim`：配置里手抄一份带空格的群 id 就会算出另一个 hash，
            //    那条会话立刻变孤儿（`run.rs` 写的时候也是 trim 过的）。
            let status_key = crate::im::run::app_key_for(platform, &bot_id);
            let chat_id = chat_id.trim().to_owned();
            let id = crate::im::run::thread_id_of(platform, &status_key, &chat_id);
            // 群名优先级：配置里手填的 > 自动发现的。两个都没有 ⇒ 空串，
            // 左栏回落显示会话标题（企微内部群就是这种情况，官方拿不到群名）。
            let name = if cfg_name.trim().is_empty() {
                auto_names
                    .get(&crate::im::state::chat_key(&status_key, &chat_id))
                    .cloned()
                    .unwrap_or_default()
            } else {
                cfg_name.trim().to_owned()
            };
            by_id.insert(id, (status_key, chat_id, name));
        }
    }
    let (im_items, im_orphans) = split_im_threads(&all, &by_id);
    // 每条会话**此刻的真实状态**（`running` / `idle`；没有条目 = 没有活进程）。
    // 左栏条目的「执行中」转圈和 CLI 终端右上角那颗状态标**共用这一份** ——
    // 原来只有 `running: string[]`，终端那边只能去读种子记录，于是出现
    // 「左边转圈、右上角已停止」（2026-10-23 用户报）。
    let live: serde_json::Map<String, serde_json::Value> = state
        .status
        .live_thread_states(&q.connection)
        .into_iter()
        .map(|(t, st)| (t, serde_json::Value::String(st.to_owned())))
        .collect();
    Ok(Json(serde_json::json!({
        "items": items,
        "im_items": im_items,
        // 解绑了的群会话（算不出归属）—— 左栏机器人组底部单列一节，让用户能看见、能删。
        "im_orphans": im_orphans,
        "live": live,
    })))
}

/// 把磁盘上的 `im-*` 会话分成两份：**绑着的**（配置里算得出它属于哪个机器人哪个群）和
/// **孤儿**（算不出）。
///
/// 孤儿的成因：飞书 / 企微端把群解散了、把机器人删了、换了 `app_id` / `bot_id`、
/// 手改了 `chat_id`、或者连接改了名（会话按连接名分文件，见 `threads::file_for`）。
///
/// ⚠️ 孤儿**必须**回给界面。以前这里是 `filter_map(… by_id.get(&t.id)?)` —— 查不到就
///    静默丢，于是磁盘上留着一条谁也看不见的会话，用户既不知道它存在也没法删
///    （2026-10-26 用户：「把左侧的孤儿群会话也展示出来，方便用户删除吧，确实有可能在
///    飞书/企微端直接解散群」）。孤儿没有 `bot` / `chat_id`（算得出来就不叫孤儿了）
///    ⇒ 界面只能当普通会话打开。
fn split_im_threads(
    all: &[crate::threads::Thread],
    by_id: &std::collections::HashMap<String, (String, String, String)>,
) -> (Vec<serde_json::Value>, Vec<serde_json::Value>) {
    let mut bound: Vec<serde_json::Value> = Vec::new();
    let mut orphans: Vec<serde_json::Value> = Vec::new();
    for t in all.iter().filter(|t| t.id.starts_with("im-")) {
        match by_id.get(&t.id) {
            Some((bot, chat_id, chat_name)) => bound.push(serde_json::json!({
                "id": t.id,
                "title": t.title,
                "workdir": t.workdir,
                "updated_at": t.updated_at,
                // 左栏那条橙点（`Thread::unread`）—— 群会话和普通会话同一个判据。
                "unread": t.unread,
                "bot": bot,
                "chat_id": chat_id,
                // 左栏「这是哪个群」显示它；空 = 回落成 `title`（会话标题）。
                // ⚠️ 界面**不许**拿 `chat_id` 兜底显示（用户明确要求）。
                "chat_name": chat_name,
            })),
            None => orphans.push(serde_json::json!({
                "id": t.id,
                "title": t.title,
                "workdir": t.workdir,
                "updated_at": t.updated_at,
                "unread": t.unread,
            })),
        }
    }
    fn by_updated(a: &serde_json::Value, b: &serde_json::Value) -> std::cmp::Ordering {
        let ka = json::text(a, "updated_at");
        let kb = json::text(b, "updated_at");
        kb.cmp(ka)
    }
    bound.sort_by(by_updated);
    orphans.sort_by(by_updated);
    (bound, orphans)
}

#[cfg(test)]
mod im_orphan_tests {
    use super::*;
    use std::collections::HashMap;

    /// 只写关键字段，其余走 `#[serde(default)]` —— `Thread` 以后加字段这条测试也不用改。
    fn th(id: &str, title: &str, updated: &str) -> crate::threads::Thread {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "title": title,
            "created_at": updated,
            "updated_at": updated,
        }))
        .expect("Thread 能按最小字段反序列化")
    }

    /// 配置里查不到归属的 `im-*` 会话必须**回给界面**（进 `im_orphans`），不能静默丢 ——
    /// 静默丢就是「磁盘上留着垃圾，界面上看不见也删不掉」（2026-10-26 用户报）。
    #[test]
    fn unbound_im_threads_come_back_as_orphans() {
        let all = vec![
            th(
                "im-aaaaaaaaaaaaaaaa",
                "绑着的群",
                "2026-10-26T01:00:00.000Z",
            ),
            th(
                "im-bbbbbbbbbbbbbbbb",
                "群解散了",
                "2026-10-26T02:00:00.000Z",
            ),
            th(
                "0199c8f0-1111-7000-8000-000000000001",
                "普通会话",
                "2026-10-26T03:00:00.000Z",
            ),
        ];
        let mut by_id = HashMap::new();
        by_id.insert(
            "im-aaaaaaaaaaaaaaaa".to_owned(),
            (
                "wecom:bot".to_owned(),
                "chat-1".to_owned(),
                "研发一群".to_owned(),
            ),
        );

        let (bound, orphans) = split_im_threads(&all, &by_id);

        assert_eq!(bound.len(), 1, "只有 im- 里绑得上的那条");
        assert_eq!(bound[0]["chat_id"], "chat-1");
        assert_eq!(bound[0]["chat_name"], "研发一群", "群名要原样带出去");
        assert_eq!(
            orphans.len(),
            1,
            "查不到归属的群会话必须回给界面，不能静默丢"
        );
        assert_eq!(orphans[0]["id"], "im-bbbbbbbbbbbbbbbb");
        assert!(
            orphans[0].get("bot").is_none(),
            "孤儿算不出机器人，别硬塞一个"
        );
        // 普通会话两边都不该出现（它们走主 `items`）
        assert!(
            bound
                .iter()
                .chain(orphans.iter())
                .all(|v| v["id"].as_str().is_some_and(|s| s.starts_with("im-")))
        );
    }

    /// 配置整个读不出来（`by_id` 空）⇒ 所有群会话都当孤儿展示，而不是全部消失。
    #[test]
    fn every_im_thread_is_an_orphan_when_no_binding_resolves() {
        let all = vec![
            th("im-aaaaaaaaaaaaaaaa", "A", "2026-10-26T01:00:00.000Z"),
            th("im-bbbbbbbbbbbbbbbb", "B", "2026-10-26T02:00:00.000Z"),
        ];
        let (bound, orphans) = split_im_threads(&all, &HashMap::new());
        assert!(bound.is_empty());
        assert_eq!(orphans.len(), 2);
        assert_eq!(orphans[0]["title"], "B", "按 updated_at 倒序");
    }
}

#[cfg(test)]
mod connection_rename_tests {
    use super::*;

    fn conn(name: &str, workdir: Option<&str>) -> Connection {
        serde_json::from_value(serde_json::json!({
            "name": name,
            "api_key": "k",
            "workdir": workdir,
        }))
        .expect("Connection 能按最小字段反序列化")
    }

    /// 界面「编辑连接」= 原槽位替换 ⇒ 同索引上的新名字就是改名。
    #[test]
    fn renaming_in_place_is_a_rename() {
        let old = vec![conn("开发机", Some("/w/a")), conn("流水线", Some("/w/b"))];
        let new = vec![
            conn("我的开发机", Some("/w/a")),
            conn("流水线", Some("/w/b")),
        ];
        assert_eq!(
            detect_connection_renames(&old, &new),
            vec![("开发机".to_owned(), "我的开发机".to_owned())]
        );
    }

    /// 顺序被调过（手改配置文件 / 界面排序）⇒ 退回按 `workdir` 认。
    #[test]
    fn reordered_config_falls_back_to_workdir() {
        let old = vec![conn("开发机", Some("/w/a")), conn("流水线", Some("/w/b"))];
        let new = vec![
            conn("流水线", Some("/w/b")),
            conn("我的开发机", Some("/w/a")),
        ];
        assert_eq!(
            detect_connection_renames(&old, &new),
            vec![("开发机".to_owned(), "我的开发机".to_owned())]
        );
    }

    /// 纯删一个 / 纯加一个都不是改名 —— 不能把别人的会话搬过去。
    #[test]
    fn plain_add_or_delete_is_not_a_rename() {
        let old = vec![conn("开发机", Some("/w/a"))];
        assert!(detect_connection_renames(&old, &[]).is_empty(), "删光了");
        let new = vec![conn("开发机", Some("/w/a")), conn("新连接", Some("/w/c"))];
        assert!(
            detect_connection_renames(&old, &new).is_empty(),
            "只是加了一个"
        );
    }

    /// 两个连接的 `workdir` 撞在一起时**不猜**（索引也对不上就没法认）。
    #[test]
    fn ambiguous_workdir_is_not_guessed() {
        let old = vec![conn("开发机", Some("/w/same"))];
        let new = vec![
            conn("另一个", Some("/w/x")),
            conn("再一个", Some("/w/same")),
            conn("第三个", Some("/w/same")),
        ];
        assert!(
            detect_connection_renames(&old, &new).is_empty(),
            "目录不唯一就不认，宁可不动也不能搬错"
        );
    }
}

/// 让模型按「最近几轮用户说的话」重估一条会话的标题。
///
/// 返回 `Ok(None)` = 没什么可做的（会话里一句用户的话都没有 / 标题没变）。
/// ⚠️ 只喂**最近 6 句**：喂太多反而跑题，而且白花 token。
async fn retitle_thread(
    conn: &str,
    tid: &str,
    settings: &crate::config::AssistantSettings,
) -> anyhow::Result<Option<String>> {
    // `load_recent` 是流式环（只留最近 N 条），不会把整份历史读进内存；
    // 文件本来就是按会话分的 ⇒ 读的就是这一条会话，不会再串。
    let recs = crate::history::load_recent(conn, tid, 40)?;
    let mut prompts: Vec<String> = recs
        .iter()
        .filter_map(|r| r.prompt.as_deref())
        .filter(|p| !p.trim().is_empty())
        .map(str::to_owned)
        .collect();
    if prompts.is_empty() {
        return Ok(None);
    }
    if prompts.len() > 6 {
        prompts.drain(..prompts.len() - 6);
    }
    let raw = crate::assistant::summarize_title(settings, &prompts).await?;
    let title = crate::threads::clean_title(&raw);
    if !crate::threads::retitle(conn, tid, &raw)? {
        return Ok(None);
    }
    Ok(Some(title))
}

#[derive(Deserialize)]
struct RenameThreadReq {
    connection: String,
    id: String,
    title: String,
}

/// `POST /api/threads/rename` —— 用户改会话标题。
async fn rename_thread(
    Json(req): Json<RenameThreadReq>,
) -> Result<Json<serde_json::Value>, Response> {
    let ok = crate::threads::rename(&req.connection, &req.id, &req.title)
        .map_err(|e| fail(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(serde_json::json!({ "ok": ok })))
}

#[derive(Deserialize)]
struct ReadThreadReq {
    connection: String,
    id: String,
}

/// `POST /api/threads/read` —— 人打开了这条会话，把「有结果没看」那颗橙点消掉。
///
/// 盖标点只有一个（`Status::finish_run`），清标点也只有这一个出口。界面**点开时**调它，
/// 外加「正开着的那条被后端标了」时补一次（跑完那一刻人就坐在里面 —— 见
/// `chat.svelte.ts` 的 `clearUnread`）。不 `updated_at`：看一眼不该让会话跳到列表顶上。
async fn read_thread(Json(req): Json<ReadThreadReq>) -> Result<Json<serde_json::Value>, Response> {
    let cleared = crate::threads::mark_read(&req.connection, &req.id)
        .map_err(|e| fail(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(serde_json::json!({ "ok": cleared })))
}

/// `GET /api/threads/session-chain?connection=&thread=` —— 会话消息链的**形状诊断**。
///
/// ⚠️ 只读、**不返回任何正文**：对话里可能有路径、凭据、PII，这里只给事件种类计数、
///    每轮的边界时刻和校验报告（链就是上下文真源，用它验链、诊断读侧）。
/// ⚠️ 不在 `is_public()` 白名单里 ⇒ 跟其它 `/api` 一样走 `auth_mw` 的 token 校验。
#[derive(Deserialize)]
struct SessionChainQuery {
    connection: String,
    thread: String,
}

async fn get_session_chain(
    Query(q): Query<SessionChainQuery>,
) -> Result<Json<serde_json::Value>, Response> {
    use std::collections::BTreeMap;
    let events = crate::sessions::load(&q.connection, &q.thread)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let report = crate::sessions::verify_events(&events);
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    for e in &events {
        let key = serde_json::to_value(&e.kind)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_else(|| "unknown".to_owned());
        *kinds.entry(key).or_insert(0) += 1;
    }
    let mut run_ids: Vec<String> = Vec::new();
    for e in &events {
        if !run_ids.contains(&e.run_id) {
            run_ids.push(e.run_id.clone());
        }
    }
    let runs: Vec<serde_json::Value> = run_ids
        .iter()
        .map(|id| {
            let g: Vec<&crate::sessions::SessionEvent> =
                events.iter().filter(|x| x.run_id == *id).collect();
            serde_json::json!({
                "run_id": id,
                "events": g.len(),
                "first_at": g.first().map(|x| x.at.as_str()),
                "last_at": g.last().map(|x| x.at.as_str()),
                "external": g.iter().any(|x| x.kind == crate::sessions::SessionKind::ExternalRef),
            })
        })
        .collect();
    Ok(Json(serde_json::json!({
        "ok": true,
        "connection": q.connection,
        "thread": q.thread,
        "valid": report.is_valid(),
        "report": report,
        "kinds": kinds,
        "runs": runs,
        // 链就是上下文真源。`chain_turns` 只数「这条链能渲染出几轮原文」，
        // 不返回任何正文；这条端点是诊断用，前端不消费。
        "chain_turns": crate::assistant::compaction::turns_from_chain(&events).len(),
    })))
}

#[derive(Deserialize)]
struct DeleteThreadReq {
    connection: String,
    id: String,
    /// 人已经确认「中断并删除」：先停掉还在执行的轮，再删。
    #[serde(default)]
    force: bool,
}

/// 等这几条执行的 runner 收尾（`can_forget` 翻真）。
///
/// ⚠️ 删盘必须在 `finish_run` 之后：runner 退出时会再落一行终态，抢在它前面删
///    ⇒ 删除之后又被写回来（「删了会话它还在」的另一种来源）。
/// 这条会话要收尾的 run id = **盘上 history 记录 ∪ 内存里还活着的**。
///
/// ⚠️ 不能只看盘上（`2026-11-22` 用户报「删了定时任务，浮层还挂着运行中」）：
///    卡死 / 还没结束的 run 从不 `finish_run` ⇒ 盘上没有它的记录 ⇒ 只查盘会漏掉它，
///    stop / forget 全跳过，run 永远残留在内存（浮层显示、占并发、动态 tab 翻得到旧会话）。
///    真值表 `liveness` 里才有这种 run；两处取并集才完整。保序去重（盘上在前）。
fn runs_to_stop_for_thread(
    status: &Status,
    connection: &str,
    thread_id: &str,
) -> anyhow::Result<Vec<String>> {
    let mut out = crate::history::runs_of_thread(connection, thread_id)?;
    for id in status.live_run_ids_of_thread(connection, thread_id) {
        if !out.contains(&id) {
            out.push(id);
        }
    }
    Ok(out)
}

async fn wait_until_forgettable(
    status: &Status,
    connection: &str,
    ids: &[String],
    grace: Duration,
    timeout_msg: &str,
) -> Result<(), Response> {
    if ids.is_empty() {
        return Ok(());
    }
    let deadline = Instant::now() + grace;
    while ids.iter().any(|id| !status.can_forget(connection, id)) {
        if Instant::now() >= deadline {
            return Err(fail(StatusCode::CONFLICT, anyhow::anyhow!("{timeout_msg}")));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(())
}

/// `POST /api/threads/delete` —— 人点会话行上的 ✕：**整条会话**（元信息 + 它的全部轮次）。
///
/// ⚠️⚠️ 只删 `threads` 那一行是不够的：它那几轮记录还留在 `history` 里，`thread_id` 又指不到
///    任何会话了 ⇒ 左栏会按「老记录」把它们画成一条「按目录归组」的假会话 ——
///    用户看到的就是「删了会话它还在」（2026-10-18 报的）。
async fn delete_thread(
    State(state): State<UiState>,
    Json(req): Json<DeleteThreadReq>,
) -> Result<Json<serde_json::Value>, Response> {
    // ① 先把「谁还活着」盘清楚，**再**动任何进程。
    //    ⚠️ 之前是反过来：先 kill 裸 PTY 再查 run，于是点一次删除不但没删掉，还顺手把
    //       正在跑的终端杀了（2026-10-25 用户）。
    let ids = runs_to_stop_for_thread(&state.status, &req.connection, &req.id)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let live: Vec<String> = ids
        .iter()
        .filter(|id| !state.status.can_forget(&req.connection, id))
        .cloned()
        .collect();
    let mut idle_runs: Vec<String> = Vec::new();
    let mut active_runs: Vec<String> = Vec::new();
    for id in &live {
        let idle = state
            .status
            .pty
            .get(id)
            .map(|s| !s.exited() && s.idle_secs() >= crate::status::IDLE_SECS)
            .unwrap_or(false);
        if idle {
            idle_runs.push(id.clone());
        } else {
            active_runs.push(id.clone());
        }
    }
    // 「重开终端」那条裸 PTY 不落 RunRecord，得单看它最近有没有真实输出。
    let bare = state
        .status
        .pty
        .live_resume_threads(crate::status::IDLE_SECS)
        .into_iter()
        .find(|(tid, _)| tid == &req.id);
    let bare_busy = bare.as_ref().map(|(_, busy)| *busy).unwrap_or(false);

    // ② 还在干活 ⇒ 必须由人明确确认「中断并删除」；空闲终端不算执行中。
    if !req.force && (!active_runs.is_empty() || bare_busy) {
        return Err(fail(
            StatusCode::CONFLICT,
            anyhow::anyhow!("这条会话还在执行，确认中断后才能删除"),
        ));
    }

    if req.force {
        // 人已确认：先软停（TERM / 内置助手置停止意图），5 秒不收再 KILL（`runner::stop_run`）。
        for id in &live {
            if let Err(e) = crate::runner::stop_run(&state.status, id) {
                tracing::warn!(
                    connection = %req.connection,
                    thread = %req.id,
                    run = %id,
                    error = %format!("{e:#}"),
                    "删除会话：中断执行失败（可能刚好结束）"
                );
            }
        }
        if bare.is_some() {
            state.status.pty.kill_resume_term(&req.id);
        }
        wait_until_forgettable(
            &state.status,
            &req.connection,
            &live,
            Duration::from_secs(12),
            "这条会话正在中断，稍后再删",
        )
        .await?;
    } else {
        // 没有执行在跑：只收空闲终端，然后等他们写完终态行。
        for id in &idle_runs {
            state.status.pty.remove(id);
            tracing::info!(connection = %req.connection, thread = %req.id, run = %id, "删除会话：收掉了它那条空闲的执行终端");
        }
        wait_until_forgettable(
            &state.status,
            &req.connection,
            &idle_runs,
            Duration::from_secs(3),
            "这条会话的终端刚关掉，稍后再删",
        )
        .await?;
    }
    if state.status.pty.kill_resume_term(&req.id) {
        tracing::info!(connection = %req.connection, thread = %req.id, "删除会话：收掉了它那条空闲终端");
    }
    let runs = crate::history::remove_thread(&req.connection, &req.id)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    // 会话的第三份数据：上下文消息链（唯一真源）。删不掉不挡删会话本身。
    let _ = crate::sessions::remove_thread(&req.connection, &req.id);
    let had = crate::threads::remove(&req.connection, &req.id)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    // 内存那半边：不清的话 5 秒一次的 `/api/status` 会把删掉的会话画回来
    for id in &ids {
        state.status.forget_run(&req.connection, id);
    }
    if !had && runs == 0 {
        return Err(fail(
            StatusCode::NOT_FOUND,
            anyhow::anyhow!("这条会话已经不在了（可能刚被删过）"),
        ));
    }
    tracing::info!(
        connection = %req.connection, thread = %req.id, runs, "用户删掉了一条会话"
    );
    Ok(Json(serde_json::json!({ "ok": true, "runs": runs })))
}

#[derive(Deserialize)]
struct SetThreadWorkdirReq {
    connection: String,
    id: String,
    workdir: String,
}

/// `POST /api/threads/workdir` —— 改这条会话的工作目录（任务级目录：一个连接挂多个项目）。
///
/// 改完之后 `run_manual` 会优先用会话自己的目录（见那里的两级取值），连接上的
/// `workdir` 退化为「没单独设过的会话」用的默认值。
async fn set_thread_workdir(
    Json(req): Json<SetThreadWorkdirReq>,
) -> Result<Json<serde_json::Value>, Response> {
    // 复用 fs 那套校验：必须是已存在的**绝对**目录。
    fs_root(&req.workdir)?;
    match crate::threads::set_workdir(&req.connection, &req.id, req.workdir.trim()) {
        Ok(true) => {
            tracing::info!(connection = %req.connection, thread = %req.id, workdir = %req.workdir.trim(), "会话工作目录已改");
            Ok(Json(serde_json::json!({ "ok": true })))
        }
        Ok(false) => Err(fail(StatusCode::NOT_FOUND, anyhow::anyhow!("会话不存在"))),
        Err(e) => Err(fail(StatusCode::INTERNAL_SERVER_ERROR, e)),
    }
}

#[derive(Deserialize)]
struct SwitchThreadClientReq {
    connection: String,
    id: String,
    client: String,
}

/// `POST /api/threads/switch-client` —— 这条会话换一家 agent 跑，**下一轮生效**。
///
/// 只接受内置助手或有 ACP 入口的客户端（无 ACP 的 6 家已从客户端清单删除，拒绝老 id 传进来）。
/// 切换会清掉跟旧 agent 强绑定的 ACP / PTY 状态（见 [`threads::switch_client`]），但会话身份、
/// 标题、历史、内置助手的模型档位都不动。
async fn switch_thread_client(
    Json(req): Json<SwitchThreadClientReq>,
) -> Result<Json<serde_json::Value>, Response> {
    let client = crate::clients::client_of(Some(req.client.trim()));
    let allowed = crate::clients::is_builtin(client) || crate::clients::acp_of(client).is_some();
    if !allowed {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            anyhow::anyhow!("客户端「{}」不支持 ACP，不能作为会话 agent", req.client.trim()),
        ));
    }
    match crate::threads::switch_client(&req.connection, &req.id, client) {
        Ok(true) => {
            tracing::info!(connection = %req.connection, thread = %req.id, client, "会话 agent 已切换（下一轮生效）");
            Ok(Json(serde_json::json!({ "ok": true, "client": client })))
        }
        Ok(false) => Err(fail(StatusCode::NOT_FOUND, anyhow::anyhow!("会话不存在"))),
        Err(e) => Err(fail(StatusCode::INTERNAL_SERVER_ERROR, e)),
    }
}

/// `POST /api/threads/overrides` —— 会话级档位覆盖（思考强度 / 上下文档位）。
///
/// ⚠️ 双 Option 的语义（serde 原生支持）：**没带这个字段 = 不动**；`null` = 清掉覆盖
/// （回到跟全局）；有值 = 设成这个值。上下文档位的 `0` = 「用满」（盖掉全局 / 模型
/// 预算），不是「没设过」—— 两件事必须分开（见 `threads::Thread::ctx_budget`）。
#[derive(Deserialize)]
struct ThreadOverridesReq {
    connection: String,
    // ⚠️ 字段名跟兄弟端点（rename / read / delete）保持同一个：`id`。
    id: String,
    #[serde(default)]
    model: Option<Option<crate::threads::ModelRef>>,
    #[serde(default)]
    effort: Option<Option<String>>,
    #[serde(default)]
    ctx_budget: Option<Option<usize>>,
}

async fn set_thread_overrides(
    Json(req): Json<ThreadOverridesReq>,
) -> Result<Json<serde_json::Value>, Response> {
    match crate::threads::set_overrides(
        &req.connection,
        &req.id,
        req.model.clone(),
        req.effort.clone(),
        req.ctx_budget,
    ) {
        Ok(true) => {
            tracing::info!(
                connection = %req.connection,
                thread = %req.id,
                model = ?req.model,
                effort = ?req.effort,
                budget = ?req.ctx_budget,
                "会话模型配置覆盖已改"
            );
            Ok(Json(serde_json::json!({ "ok": true })))
        }
        Ok(false) => Err(fail(StatusCode::NOT_FOUND, anyhow::anyhow!("会话不存在"))),
        Err(e) => Err(fail(StatusCode::INTERNAL_SERVER_ERROR, e)),
    }
}

/// `GET /api/threads/cloud-access?connection=&id=` —— 取这条会话的云端写权限（docs/36）。
/// 没配过 ⇒ 回落 `guarded_default()`（受控、全审核）；前端据此画三档胶囊。
async fn get_thread_cloud_access(
    axum::extract::Query(q): axum::extract::Query<HashMap<String, String>>,
) -> Result<Json<serde_json::Value>, Response> {
    let conn = q.get("connection").cloned().unwrap_or_default();
    let id = q.get("id").cloned().unwrap_or_default();
    if conn.is_empty() || id.is_empty() {
        return Err(fail(StatusCode::BAD_REQUEST, anyhow::anyhow!("缺少 connection / id")));
    }
    let cfg = crate::threads::load(&conn)
        .into_iter()
        .find(|t| t.id == id)
        .and_then(|t| t.cloud_access)
        .unwrap_or_else(crate::assistant::cloud_access::CloudAccess::guarded_default);
    Ok(Json(serde_json::json!({ "ok": true, "config": cfg })))
}

/// `POST /api/threads/cloud-access` —— 整份替换这条会话的云端写权限（docs/36）。
/// `config: null` = 清掉覆盖、回到受控全审核。
#[derive(Deserialize)]
struct CloudAccessReq {
    connection: String,
    /// 字段名跟兄弟端点保持同一个：`id`。
    id: String,
    config: Option<crate::assistant::cloud_access::CloudAccess>,
}

async fn set_thread_cloud_access(
    State(state): State<UiState>,
    Json(req): Json<CloudAccessReq>,
) -> Result<Json<serde_json::Value>, Response> {
    // 改档位（或重新保存当前档位）= 重置这条会话记过的「始终允许」例外，
    // 给用户一个不重启助手也能撤销的办法（docs/36 §8）。
    let session = crate::assistant::cloud_access::session_key(
        &req.connection,
        Some(&req.id),
        "",
    );
    state.status.clear_cloud_tools(&session);
    match crate::threads::set_cloud_access(&req.connection, &req.id, req.config.clone()) {
        Ok(true) => {
            tracing::info!(
                connection = %req.connection,
                thread = %req.id,
                config = ?req.config,
                "会话云端写权限已改"
            );
            Ok(Json(serde_json::json!({ "ok": true })))
        }
        Ok(false) => Err(fail(StatusCode::NOT_FOUND, anyhow::anyhow!("会话不存在"))),
        Err(e) => Err(fail(StatusCode::INTERNAL_SERVER_ERROR, e)),
    }
}

/// `GET /api/acp/models?client=&connection=&thread=` —— 探测某家 ACP agent 的模型清单。
///
/// ⚠️ 起一个短命 ACP 进程去问 agent 本人（模型清单是它的配置，agentd 猜不出来），
///    60s 内重复点开走缓存。`client` 必填；`connection` + `thread` 可选，用来带出
///    这条会话的工作目录（agent 的可用模型可能跟 cwd 里的配置有关）。
///    这家不支持 ACP / 开关没开 / 探测失败 ⇒ `ok:false` + 一句人话，前端据此不画胶囊。
async fn acp_models(
    axum::extract::Query(q): axum::extract::Query<HashMap<String, String>>,
) -> Result<Json<serde_json::Value>, Response> {
    let client = q.get("client").cloned().unwrap_or_default();
    if client.is_empty() {
        return Err(fail(StatusCode::BAD_REQUEST, anyhow::anyhow!("缺少 client")));
    }
    let cwd = q
        .get("thread")
        .zip(q.get("connection"))
        .and_then(|(tid, conn)| crate::threads::find(conn, tid))
        .and_then(|t| t.workdir)
        .map(std::path::PathBuf::from);
    match crate::runner::acp_probe_configs(&client, cwd).await {
        Ok(options) => {
            // 带上这条会话已经钉过的选择，前端直接高亮，不用再发一次请求。
            // 每个档各读各的覆盖值：model → thread.acp_model，thought_level → acp_effort，
            // 其余档（mode 等）一期没有会话级存储 ⇒ selected 恒空（显示 agent 的 current）。
            let thread = q
                .get("thread")
                .zip(q.get("connection"))
                .and_then(|(tid, conn)| crate::threads::find(conn, tid));
            let configs: Vec<serde_json::Value> = options
                .into_iter()
                .map(|o| {
                    let selected = thread.as_ref().and_then(|t| match o.id.as_str() {
                        "model" => t.acp_model.clone(),
                        // thought_level 及其它思考类 id 都认到 acp_effort 这一格
                        // （存的是档位 value，不是 ACP id；id 另存，见 Thread）。
                        id if crate::acp::is_effort_id(id) => t.acp_effort_value.clone(),
                        // 其余档（权限 mode / 协作 collaboration_mode…）存通用 map。
                        id => t.acp_overrides.get(id).cloned(),
                    });
                    serde_json::json!({
                        "id": o.id,
                        "name": o.name,
                        "category": o.category,
                        "current": o.current,
                        "selected": selected,
                        "options": o.options,
                    })
                })
                .collect();
            Ok(Json(serde_json::json!({ "ok": true, "configs": configs })))
        }
        Err(e) => Ok(Json(serde_json::json!({ "ok": false, "error": e }))),
    }
}

#[derive(Deserialize)]
struct SetThreadAcpModelReq {
    connection: String,
    id: String,
    /// 要改的档位 id（`session/set_config_option` 的 configId），如 `model` / `thought_level`。
    config_id: String,
    /// 双 Option：没带 = 不动；`null` = 回到 agent 默认；字符串 = 钉成这个值。
    #[serde(default)]
    value: Option<Option<String>>,
}

/// `POST /api/threads/acp-model` —— 改这条会话在 ACP agent 里某一档配置（模型 / 思考档 …）。
async fn set_thread_acp_config(
    Json(req): Json<SetThreadAcpModelReq>,
) -> Result<Json<serde_json::Value>, Response> {
    let value_desc = req
        .value
        .as_ref()
        .map(|v| v.as_deref().unwrap_or("null").to_owned())
        .unwrap_or_else(|| "<未带>".to_owned());
    let ok = crate::threads::set_acp_config(
        &req.connection,
        &req.id,
        &req.config_id,
        req.value,
    )
    .map_err(|e| fail(StatusCode::BAD_REQUEST, e))?;
    tracing::info!(connection = %req.connection, thread = %req.id,
        config_id = %req.config_id, value = %value_desc, ok,
        "ACP 会话配置切换请求");
    Ok(Json(serde_json::json!({ "ok": ok })))
}

#[derive(Deserialize, Default)]
struct PickDirReq {
    /// 默认落点（一般是连接上的工作目录）。空 = 让系统自己定。
    #[serde(default)]
    default: Option<String>,
}

/// `POST /api/fs/pick-dir` —— 弹**系统原生目录框**，把选中的绝对路径交回来。
///
/// ⚠️⚠️ 为什么这件事必须由 agentd（这个 Rust 进程）来做、浏览器做不了：见 `picker` 模块头
///    —— `<input type="file" webkitdirectory>` 给 JS 的只有 `webkitRelativePath`
///    （形如 `my-repo/src/a.rs`），**绝对路径被浏览器的安全策略剥掉了**。
/// ⚠️ 这是个**阻塞**调用（用户不点就一直开着）⇒ 走 `spawn_blocking`，
///    别占着 tokio 的工作线程。
/// ⚠️ 取消 / 调不起来都回 **200**：取消 ⇒ `{"cancelled":true}`，调不起来 ⇒ `{"reason":"…"}`。
///    回 4xx 只会让前端把「用户自己点了取消」也弹成红框。
async fn pick_dir(Json(req): Json<PickDirReq>) -> Result<Json<serde_json::Value>, Response> {
    let default = req.default;
    let picked = tokio::task::spawn_blocking(move || crate::picker::pick_dir(default.as_deref()))
        .await
        .map_err(|e| {
            fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                anyhow::anyhow!("目录框那个后台任务挂了：{e}"),
            )
        })?;
    match &picked {
        crate::picker::Picked::Path(p) => tracing::info!(dir = %p, "用户选了工作目录"),
        crate::picker::Picked::Cancelled => tracing::debug!("用户取消了目录选择"),
        crate::picker::Picked::Unavailable(why) => {
            tracing::warn!(reason = %why, "系统目录框调不起来")
        }
    }
    Ok(Json(picked.to_json()))
}

// ── 工作空间文件（界面右侧栏「工作空间」那一栏） ──────────────────────
//
// 四个接口，全部锚在**这次会话的工作目录**里（`dir` 必须给绝对路径且存在）：
//   - GET  /api/fs/tree    列一层目录（树按需展开，不递归）
//   - GET  /api/fs/read    预览一个文件（文本 / markdown / docx / xlsx 转 HTML）
//   - GET  /api/fs/raw     原始字节（图片 / PDF）—— token 走 query，`<img src>` 带不了头
//   - POST /api/fs/upload  上传文件，落进工作目录的 `.projecty/uploads/`
//
// ⚠️ **路径判据在 `crate::files::resolve` 里**（越界一律拒）—— 界面能读什么、内置助手的
//    `read_file` 能读什么，永远是同一个集合。这里只负责「dir 本身合不合法」。

/// 上传的 body 上限。够放一份带图的 Word / 一个几千行的 Excel；再大就该走别的通道了。
const UPLOAD_MAX: usize = 64 * 1024 * 1024;
/// 技能包（zip）上限。技能是做法规范 + 几个脚本，8 MB 已经非常宽裕。
const SKILL_PACKAGE_MAX: usize = 8 * 1024 * 1024;
/// `/api/fs/raw` 一次最多回多少字节（图片 / PDF 够用；别让一个 2 GB 的文件把内存吃掉）。
const RAW_MAX: u64 = 64 * 1024 * 1024;

#[derive(Deserialize)]
struct FsQuery {
    /// 这次会话的工作目录（**绝对路径**）。
    dir: String,
    /// 相对工作目录的路径（不填 = 工作目录本身）。
    #[serde(default)]
    path: Option<String>,
}

#[derive(Deserialize)]
struct FsFindQuery {
    /// 这次会话的工作目录（**绝对路径**）。
    dir: String,
    /// 搜索词（按文件名，大小写不敏感）。
    #[serde(default)]
    q: Option<String>,
}

/// 把界面传的 `dir` 收成一个**绝对、存在、是目录**的根 —— 所有文件接口的唯一入口校验。
fn fs_root(dir: &str) -> Result<PathBuf, Response> {
    let p = PathBuf::from(dir.trim());
    if !p.is_absolute() {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            anyhow::anyhow!("工作目录要给绝对路径"),
        ));
    }
    if !p.is_dir() {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            anyhow::anyhow!("工作目录不存在或不是目录：{}", p.display()),
        ));
    }
    Ok(p)
}

/// `GET /api/fs/tree` —— 列一层目录。
async fn fs_tree(Query(q): Query<FsQuery>) -> Result<Json<serde_json::Value>, Response> {
    let root = fs_root(&q.dir)?;
    let rel = q.path.unwrap_or_default();
    let rel_for_list = rel.clone();
    let (entries, truncated) =
        tokio::task::spawn_blocking(move || crate::files::list(&root, &rel_for_list))
            .await
            .map_err(|e| {
                fail(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    anyhow::anyhow!("列目录的后台任务挂了：{e}"),
                )
            })?
            .map_err(|e| fail(StatusCode::BAD_REQUEST, anyhow::anyhow!(e)))?;
    Ok(Json(serde_json::json!({
        "path": rel,
        "entries": entries,
        "truncated": truncated,
    })))
}

#[derive(Deserialize)]
struct RewindBody {
    /// 连接名（历史文件按它分）。
    name: String,
    /// 要撤回到的那一轮（撤回 = 文件退回**这轮开始前**的快照 + 这轮及之后的对话全删）。
    id: String,
    /// `true` = **只看不动**：只算「会动哪些文件 / 会删几轮对话」并返回。
    ///
    /// 用户 2026-10-17：「撤回的时候请告知哪些文件会被撤回」⇒ 界面先 preview，
    /// 把清单摆进确认框，点了确认才发第二次（不带 preview）真撤。
    #[serde(default)]
    preview: bool,
}

/// `POST /api/runs/rewind` —— 撤回一轮：「对话和执行一起退」。
///
/// 两半必须一起做，少一半就是骗人：
/// - **文件**：`crate::snapshot::restore` 退到那轮开始前的 tree；
/// - **对话**：`history::truncate_from` 删掉这轮及之后的记录（对话本来就是 record 序列），
///   再 `forget_from` 清内存 —— 只清盘的话下一拍 `/api/status` 又把它画回来。
///
/// `preview: true` 时只算不动：返回**会撤回哪些文件**（带 +N/−M）+ **整段 unified diff**
/// + 会删掉几轮对话。用户 2026-10-23：「先要给用户提示，哪些修改会撤回，给用户 diff 看，
/// 类似 git，用户确认后撤回会话同时撤回修改」。
///
/// ⚠️ **不可撤销**（用户 2026-10-17 拍板「不让反悔」）⇒ 界面必须二次确认。
async fn rewind_run(
    State(state): State<UiState>,
    Json(b): Json<RewindBody>,
) -> Result<Json<serde_json::Value>, Response> {
    let want_preview = b.preview;
    let name = b.name;
    let id = b.id;
    let rec = history_run(&name, &id)?;
    if rec.state() == "running" {
        return Err(fail(
            StatusCode::CONFLICT,
            anyhow::anyhow!("这一轮还在跑，先停止再撤回"),
        ));
    }
    // 撤回 = 这条记录及其之后的对话全删 ⇒ 同一条会话里**别的**一轮还在跑的话，
    // 撤下去会把它连人带记录一起抹掉（进程还在写文件，界面却已经没有它了）。
    let t = rec.thread_id.as_str();
    if state
        .status
        .running_thread_ids(&name)
        .iter()
        .any(|x| x == t)
    {
        return Err(fail(
            StatusCode::CONFLICT,
            anyhow::anyhow!("这条会话还有一轮在跑，先停止再撤回"),
        ));
    }
    let tree = rec.snapshot.clone().ok_or_else(|| {
        fail(
            StatusCode::CONFLICT,
            anyhow::anyhow!("这一轮没有快照（当时可能没装 git），退不回去"),
        )
    })?;
    let workdir = rec.workdir.clone().ok_or_else(|| {
        fail(
            StatusCode::CONFLICT,
            anyhow::anyhow!("这一轮没记工作目录，不知道该恢复哪个目录"),
        )
    })?;
    let dir = std::path::PathBuf::from(workdir);
    // 只看不动：算清单 + diff + 会删几轮，立刻返回。**不碰工作区、不删历史**。
    if want_preview {
        let d = dir.clone();
        let t = tree.clone();
        let plan = tokio::task::spawn_blocking(move || crate::snapshot::preview_changes(&d, &t))
            .await
            .map_err(|e| {
                fail(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    anyhow::anyhow!("算清单的后台任务挂了：{e}"),
                )
            })?
            .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, anyhow::anyhow!(e)))?;
        let turns = crate::history::count_from(&name, &id)
            .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        return Ok(Json(serde_json::json!({
            "ok": true,
            "preview": true,
            "files": plan.files,
            "diff": plan.diff,
            "turns": turns,
        })));
    }
    let tree_for_restore = tree.clone();
    let files =
        tokio::task::spawn_blocking(move || crate::snapshot::restore(&dir, &tree_for_restore))
            .await
            .map_err(|e| {
                fail(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    anyhow::anyhow!("恢复的后台任务挂了：{e}"),
                )
            })?
            .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, anyhow::anyhow!(e)))?;
    // 文件已经回去了 ⇒ 对话必须跟着截断（否则「退了一半」，上下文和磁盘对不上）。
    let turns = crate::history::truncate_from(&name, &id)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    // 文件已经退回去了 ⇒ 上下文链必须跟着截断，否则「退了一半」：
    // 下一轮模型还会读到已经被撤回的那些工具结果。链写失败只记日志 ——
    // 链恢复失败不该把已经完成的文件恢复判成失败。
    if let Err(e) = crate::sessions::truncate_from(&name, &rec.thread_id, &id) {
        tracing::warn!(run = %id, error = %e, "撤回时会话链没截断");
    }
    state.status.forget_from(&name, &id);
    // 会话级摘要（真源，模型下一轮读它）的生死要跟它折进去的那批轮绑定：摘要的
    // `through_run` 是折到的最后一轮。撤回范围是「这一轮及之后」——
    //   · 摘要点那轮在本次被撤范围内 ⇒ 上面 truncate_from 已经把它从历史删了，find 不到；
    //   · 摘要点那轮是更早某次撤回留下的 revoked 占位 ⇒ find 命中 revoked 行；
    // 两种情况摘要描述的都是「已经不存在的对话」，留着成幽灵记忆，下一轮模型还会照着
    // 接话。清掉。反过来：撤的是「产生压缩的那一轮」、摘要点那批更早的轮还在 ⇒ 摘要
    // 留着，省得重新压一遍。界面 chip 读的正是这份真源，撤哪轮都跟它一致。
    if let Some(compaction) = crate::threads::find(&name, &rec.thread_id)
        .and_then(|t| t.compaction)
    {
        let anchor_gone = match crate::history::find(&name, &compaction.through_run) {
            Ok(Some(r)) => r.revoked, // 命中「已撤回」占位行 = 那轮早就撤了
            Ok(None) => true,         // find 不到 = 本次 truncate 把它删了
            Err(_) => false,          // 读不动就保守留着，别误清真摘要
        };
        if anchor_gone {
            if let Err(e) = crate::threads::clear_compaction(&name, &rec.thread_id) {
                tracing::warn!(thread = %rec.thread_id, error = %e, "撤回时会话摘要没清掉");
            }
        }
    }
    // 撤回的是一轮派活 ⇒ 时间线上这张执行卡还留着、画 revoked 态，而不是随会话记录
    // 一起消失。两处标记：① 内存里的 ImRun（观察窗，重启即丢）；② 历史里补一行
    // 「已撤回」占位 RunRecord（持久，融合时间线的执行卡靠它画 revoked）。
    // ⚠️ 必须在上面的摘要判定**之后**写：先写占位，「摘要点那轮正被本次撤掉」就会
    //    被误读成「命中 revoked」——虽然结论一样，但判据就不干净了。
    state.im.mark_revoked(&id);
    if let Err(e) = crate::history::mark_revoked(&name, &rec) {
        // 标不上不该挡住撤回本身（文件已经退回去了）—— 记下来就行。
        tracing::warn!(run = %id, error = %e, "撤回占位行写不进历史");
    }
    Ok(Json(serde_json::json!({
        "ok": true,
        "files": files,
        "turns": turns,
    })))
}

/// `GET /api/fs/find` —— 按文件名递归搜（编辑器侧栏的搜索框）。
///
/// ⚠️ 走 `spawn_blocking`：递归读目录是纯 IO，占着 tokio 线程会把事件流卡住。
async fn fs_find(Query(q): Query<FsFindQuery>) -> Result<Json<serde_json::Value>, Response> {
    let root = fs_root(&q.dir)?;
    let needle = q.q.unwrap_or_default();
    let needle_for_find = needle.clone();
    let (entries, truncated) =
        tokio::task::spawn_blocking(move || crate::files::find(&root, &needle_for_find))
            .await
            .map_err(|e| {
                fail(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    anyhow::anyhow!("搜索的后台任务挂了：{e}"),
                )
            })?
            .map_err(|e| fail(StatusCode::BAD_REQUEST, anyhow::anyhow!(e)))?;
    Ok(Json(serde_json::json!({
        "q": needle,
        "entries": entries,
        "truncated": truncated,
    })))
}

#[derive(Deserialize)]
struct FsSearchQuery {
    /// 这次会话的工作目录（**绝对路径**）。
    dir: String,
    /// 搜索词。空 = 什么都别搜。
    #[serde(default)]
    q: Option<String>,
    /// 1 = 区分大小写（默认忽略）。
    #[serde(default)]
    case: Option<u8>,
    /// 1 = 按正则搜；默认按**字面量**（用户敲 `a.b` 不是在写正则）。
    #[serde(default)]
    regex: Option<u8>,
    /// 0 = 只搜文件名（查询只有一个字时前端这么做，省一次全仓扫描）；默认连内容一起搜。
    #[serde(default)]
    content: Option<u8>,
}

/// 请求被前端掐掉（`AbortController`）/ 连接断了 ⇒ 给后台扫描发一个取消信号。
///
/// ⚠️ `spawn_blocking` 里的活儿**不会**随 handler future 一起 drop：不主动叫停，
///    快速输入会在后台叠起一串全盘扫描，互相抢磁盘。Drop 是 axum 唯一可靠的
///    「客户端不要这个结果了」时机。
struct CancelSearchOnDrop(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Drop for CancelSearchOnDrop {
    fn drop(&mut self) {
        self.0
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// `GET /api/fs/search` —— 右栏「工作区」的搜索：**文件名 + 文件内容**。
///
/// ⚠️ 走 `spawn_blocking`：递归遍历 + 逐行读文件是纯 IO，占着 tokio 线程会把事件流卡住。
async fn fs_search(Query(q): Query<FsSearchQuery>) -> Result<Json<serde_json::Value>, Response> {
    let root = fs_root(&q.dir)?;
    let needle = q.q.unwrap_or_default();
    let case_sensitive = q.case.unwrap_or(0) != 0;
    let regex = q.regex.unwrap_or(0) != 0;
    let content = q.content.unwrap_or(1) != 0;
    let started = std::time::Instant::now();
    let q_for_stat = needle.clone();
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let _cancel_guard = CancelSearchOnDrop(cancel.clone());
    let result = tokio::task::spawn_blocking(move || {
        crate::files::search_cancellable(
            &root,
            &needle,
            case_sensitive,
            regex,
            content,
            &cancel,
        )
    })
    .await
    .map_err(|e| {
        fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            anyhow::anyhow!("搜索的后台任务挂了：{e}"),
        )
    })?
    .map_err(|e| fail(StatusCode::BAD_REQUEST, anyhow::anyhow!(e)))?;
    let elapsed_ms = started.elapsed().as_millis() as u64;
    crate::files::note_search(crate::files::SearchStat {
        at: crate::status::now(),
        q: q_for_stat.chars().take(120).collect(),
        files: result.files.len(),
        lines: result.files.iter().map(|f| f.matches.len() + f.more).sum(),
        scanned: result.scanned,
        scanned_bytes: result.scanned_bytes,
        elapsed_ms,
        truncated: result.truncated,
        cancelled: result.cancelled,
    });
    Ok(Json(serde_json::json!({
        "q": result.q,
        "files": result.files,
        "truncated": result.truncated,
        "scanned": result.scanned,
        "scanned_bytes": result.scanned_bytes,
        "cancelled": result.cancelled,
        "elapsed_ms": elapsed_ms,
    })))
}

/// `GET /api/fs/read` —— 预览一个文件。
///
/// ⚠️ 解析走 `spawn_blocking`：docx / xlsx 要解压 + 解析，占着 tokio 工作线程会把界面卡住
///    （同一时间它还要跑执行的事件流）。
async fn fs_read(Query(q): Query<FsQuery>) -> Result<Json<serde_json::Value>, Response> {
    let root = fs_root(&q.dir)?;
    let rel = q.path.unwrap_or_default();
    let rel_for_read = rel.clone();
    // ⚠️ 连 mtime 一起回：界面拿它做「保存时的冲突检测」（见 `files::write`）。
    let (pv, mtime) = tokio::task::spawn_blocking(move || {
        let pv = crate::files::preview(&root, &rel_for_read)?;
        let mt = crate::files::mtime_of(&root, &rel_for_read);
        Ok::<_, String>((pv, mt))
    })
    .await
    .map_err(|e| {
        fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            anyhow::anyhow!("预览的后台任务挂了：{e}"),
        )
    })?
    .map_err(|e| fail(StatusCode::BAD_REQUEST, anyhow::anyhow!(e)))?;
    let mut v = serde_json::to_value(pv).map_err(|e| {
        fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            anyhow::anyhow!("预览结果转 JSON 失败：{e}"),
        )
    })?;
    if let Some(o) = v.as_object_mut() {
        o.insert("mtime".into(), serde_json::json!(mtime));
    }
    Ok(Json(v))
}

#[derive(Deserialize)]
struct FsWriteBody {
    /// 这次会话的工作目录（**绝对路径**）。
    dir: String,
    /// 相对工作目录的文件路径。
    path: String,
    /// 整份内容。
    content: String,
    /// 打开文件时拿到的 mtime（`/api/fs/read` 回的那个）。对不上 ⇒ 拒，别覆盖别人的改动。
    #[serde(default)]
    expect_mtime: Option<i64>,
}

/// `POST /api/fs/write` —— 界面编辑器保存。
///
/// ⚠️ 冲突检测：`expect_mtime` 和文件当前 mtime 不一致就 400。前端拿到这个错
///    要提示「刷新再改」，**不要自动重试**（重试等于强行覆盖）。
async fn fs_write(Json(b): Json<FsWriteBody>) -> Result<Json<serde_json::Value>, Response> {
    let root = fs_root(&b.dir)?;
    let rel = b.path;
    let rel_for_write = rel.clone();
    let mtime = tokio::task::spawn_blocking(move || {
        crate::files::write(&root, &rel_for_write, &b.content, b.expect_mtime)
    })
    .await
    .map_err(|e| {
        fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            anyhow::anyhow!("保存的后台任务挂了：{e}"),
        )
    })?
    .map_err(|e| fail(StatusCode::BAD_REQUEST, anyhow::anyhow!(e)))?;
    Ok(Json(serde_json::json!({
        "ok": true,
        "path": rel,
        "mtime": mtime,
    })))
}

#[derive(Deserialize)]
struct FsWriteBinBody {
    /// 这次会话的工作目录（**绝对路径**）。
    dir: String,
    /// 相对工作目录的路径。
    path: String,
    /// 文件内容的 base64（**不带** `data:…;base64,` 前缀 —— 前端已经剥掉了）。
    data: String,
}

/// `POST /api/fs/write-binary` —— 写**二进制**文件。
///
/// 目前只有一个调用方：图表右上角那个「存成图片」（`Chart.svelte`）。
///
/// 为什么不走浏览器下载（`<a download>` / `blob:`）：桌面壳 `gui.rs` 里那个 WKWebView
/// **没有 navigation delegate**，没有下载通道，这两种导航都是静默失败 —— 按钮点下去
/// 什么都不会发生，比没有还糟。所以落盘走已有的 HTTP 接口，存完再用 `/api/fs/reveal`
/// 在 Finder 里定位给用户看。
async fn fs_write_binary(
    Json(b): Json<FsWriteBinBody>,
) -> Result<Json<serde_json::Value>, Response> {
    use base64::Engine as _;
    let root = fs_root(&b.dir)?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b.data.trim())
        .map_err(|e| {
            fail(
                StatusCode::BAD_REQUEST,
                anyhow::anyhow!("内容不是合法的 base64：{e}"),
            )
        })?;
    // 上限 8 MiB：一张图表 PNG 顶多几十 KB，留这么大只是别让人拿它当上传通道
    if bytes.len() > 8 * 1024 * 1024 {
        return Err(fail(
            StatusCode::PAYLOAD_TOO_LARGE,
            anyhow::anyhow!("文件太大了（上限 8 MB）"),
        ));
    }
    let len = bytes.len();
    let rel = b.path;
    let rel_for_write = rel.clone();
    let mtime = tokio::task::spawn_blocking(move || {
        crate::files::write_bytes(&root, &rel_for_write, &bytes)
    })
    .await
    .map_err(|e| {
        fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            anyhow::anyhow!("保存的后台任务挂了：{e}"),
        )
    })?
    .map_err(|e| fail(StatusCode::BAD_REQUEST, anyhow::anyhow!(e)))?;
    tracing::info!(rel = %rel, bytes = len, "写二进制文件");
    Ok(Json(serde_json::json!({
        "ok": true,
        "path": rel,
        "mtime": mtime,
    })))
}

// ── 右键菜单（右侧目录树）────────────────────────────────────────────
//
// 五个接口共用「dir（工作目录）+ path（相对路径）」这一套，和 `/api/fs/write` 完全一致。
// ⚠️ 这五个都是**用户自己点的**，没有模型掺和 ⇒ 不走 `approval`（那是给助手工具的）。
//    删除不可恢复，所以界面上必须先问过人（`askConfirm`）—— 后端不替谁下这个决心。

#[derive(Deserialize)]
struct FsOpBody {
    /// 这次会话的工作目录（**绝对路径**）。
    dir: String,
    /// 相对工作目录的路径。
    path: String,
}

/// 新建文件夹。
async fn fs_mkdir(Json(b): Json<FsOpBody>) -> Result<Json<serde_json::Value>, Response> {
    let root = fs_root(&b.dir)?;
    let rel = b.path;
    let rel2 = rel.clone();
    tokio::task::spawn_blocking(move || crate::files::mkdir(&root, &rel2))
        .await
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, anyhow::anyhow!(e)))?
        .map_err(|e| fail(StatusCode::BAD_REQUEST, anyhow::anyhow!(e)))?;
    Ok(Json(serde_json::json!({ "ok": true, "path": rel })))
}

/// 新建空文件。
async fn fs_create(Json(b): Json<FsOpBody>) -> Result<Json<serde_json::Value>, Response> {
    let root = fs_root(&b.dir)?;
    let rel = b.path;
    let rel2 = rel.clone();
    tokio::task::spawn_blocking(move || crate::files::create_file(&root, &rel2))
        .await
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, anyhow::anyhow!(e)))?
        .map_err(|e| fail(StatusCode::BAD_REQUEST, anyhow::anyhow!(e)))?;
    Ok(Json(serde_json::json!({ "ok": true, "path": rel })))
}

#[derive(Deserialize)]
struct FsRenameBody {
    dir: String,
    path: String,
    /// 新名字（**不带路径**）。
    to: String,
}

/// 重命名。
async fn fs_rename(Json(b): Json<FsRenameBody>) -> Result<Json<serde_json::Value>, Response> {
    let root = fs_root(&b.dir)?;
    let (rel, to) = (b.path, b.to);
    let rel2 = rel.clone();
    let to2 = to.clone();
    let new_rel = tokio::task::spawn_blocking(move || crate::files::rename(&root, &rel2, &to2))
        .await
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, anyhow::anyhow!(e)))?
        .map_err(|e| fail(StatusCode::BAD_REQUEST, anyhow::anyhow!(e)))?;
    Ok(Json(
        serde_json::json!({ "ok": true, "path": new_rel, "from": rel, "to": to }),
    ))
}

/// 删除（文件 / 目录都行，目录连带内容）。**没有回收站。**
async fn fs_delete(Json(b): Json<FsOpBody>) -> Result<Json<serde_json::Value>, Response> {
    let root = fs_root(&b.dir)?;
    let rel = b.path;
    let rel2 = rel.clone();
    tokio::task::spawn_blocking(move || crate::files::remove(&root, &rel2))
        .await
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, anyhow::anyhow!(e)))?
        .map_err(|e| fail(StatusCode::BAD_REQUEST, anyhow::anyhow!(e)))?;
    Ok(Json(serde_json::json!({ "ok": true, "path": rel })))
}

/// 在系统文件管理器里选中这个路径（Finder 的「在 Finder 中显示」）。
async fn fs_reveal(Json(b): Json<FsOpBody>) -> Result<Json<serde_json::Value>, Response> {
    let root = fs_root(&b.dir)?;
    let rel = b.path;
    let rel2 = rel.clone();
    let abs = tokio::task::spawn_blocking(move || {
        let p = crate::files::resolve(&root, &rel2)?;
        if !p.exists() {
            return Err(format!("「{rel2}」已经不在了"));
        }
        Ok::<_, String>(p)
    })
    .await
    .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, anyhow::anyhow!(e)))?
    .map_err(|e| fail(StatusCode::BAD_REQUEST, anyhow::anyhow!(e)))?;
    reveal_path(&abs);
    tracing::info!(rel = %rel, "在文件管理器里显示");
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
struct FsRawQuery {
    dir: String,
    #[serde(default)]
    path: Option<String>,
    /// zip 容器肚子里的条目名（如 `.pages` 的 `preview.pdf`）：给定时从 zip 里抠这条出来。
    #[serde(default)]
    entry: Option<String>,
}

/// `GET /api/fs/raw` —— 原始字节（图片 / PDF / 音视频），给前端 `<img>` / `<iframe>` / `<audio>` 直接引。
///
/// ⚠️ Range：Safari / WKWebView 播音视频**必须** 206 + Accept-Ranges，否则拖不动甚至不放。
async fn fs_raw(Query(q): Query<FsRawQuery>, headers: HeaderMap) -> Result<Response, Response> {
    let root = fs_root(&q.dir)?;
    let rel = q.path.unwrap_or_default();
    let path = crate::files::resolve(&root, &rel)
        .map_err(|e| fail(StatusCode::BAD_REQUEST, anyhow::anyhow!(e)))?;
    let meta = tokio::fs::metadata(&path).await.map_err(|e| {
        fail(
            StatusCode::NOT_FOUND,
            anyhow::anyhow!("读不到这个文件：{e}"),
        )
    })?;
    if !meta.is_file() {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            anyhow::anyhow!("这不是个文件"),
        ));
    }
    if meta.len() > RAW_MAX {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            anyhow::anyhow!("这个文件太大了，不在这里打开"),
        ));
    }
    // entry 有值：path 是 zip 容器（如 .pages），把指定条目解压到内存（inline 模式）；
    // 没有：普通磁盘文件，Range 用 seek 按需读，不落整段进内存。
    let (mime, inline): (String, Option<Vec<u8>>) = if let Some(entry) = q.entry.as_deref() {
        let container = tokio::fs::read(&path).await.map_err(|e| {
            fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                anyhow::anyhow!("读这个文件失败：{e}"),
            )
        })?;
        let mut buf = Vec::new();
        {
            use std::io::Read as _;
            let mut zip = zip::ZipArchive::new(std::io::Cursor::new(container)).map_err(|_| {
                fail(
                    StatusCode::BAD_REQUEST,
                    anyhow::anyhow!("这个文件不是 zip 容器"),
                )
            })?;
            let f = zip.by_name(entry).map_err(|_| {
                fail(
                    StatusCode::NOT_FOUND,
                    anyhow::anyhow!("这个文件里没带 {entry}"),
                )
            })?;
            // 解压后也不能超过上限（RAW_MAX + 1 用作「超限探测器」）
            f.take(RAW_MAX + 1).read_to_end(&mut buf).map_err(|e| {
                fail(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    anyhow::anyhow!("解开 {entry} 失败：{e}"),
                )
            })?;
        }
        if buf.len() as u64 > RAW_MAX {
            return Err(fail(
                StatusCode::BAD_REQUEST,
                anyhow::anyhow!("这个文件太大了，不在这里打开"),
            ));
        }
        (zip_entry_mime(entry).to_owned(), Some(buf))
    } else {
        (crate::files::raw_mime(&path).to_owned(), None)
    };
    let total = inline
        .as_ref()
        .map(|b| b.len() as u64)
        .unwrap_or(meta.len());
    // 带 Range 头：只回那一段（音视频起播 / 拖进度条靠它）
    if let Some(range) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        let Some((start, end)) = parse_range(range, total) else {
            return Err((
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{total}"))],
                "范围不对",
            )
                .into_response());
        };
        let buf = if let Some(bytes) = &inline {
            // zip 条目已在内存里，直接切片
            bytes[start as usize..=(end as usize)].to_vec()
        } else {
            let mut f = tokio::fs::File::open(&path).await.map_err(|e| {
                fail(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    anyhow::anyhow!("打开这个文件失败：{e}"),
                )
            })?;
            f.seek(std::io::SeekFrom::Start(start)).await.map_err(|e| {
                fail(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    anyhow::anyhow!("定位失败：{e}"),
                )
            })?;
            let mut buf = vec![0u8; (end - start + 1) as usize];
            f.read_exact(&mut buf).await.map_err(|e| {
                fail(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    anyhow::anyhow!("读这个文件失败：{e}"),
                )
            })?;
            buf
        };
        return Ok((
            StatusCode::PARTIAL_CONTENT,
            [
                (header::CONTENT_TYPE, mime),
                (header::ACCEPT_RANGES, "bytes".to_owned()),
                (
                    header::CONTENT_RANGE,
                    format!("bytes {start}-{end}/{total}"),
                ),
            ],
            buf,
        )
            .into_response());
    }
    let bytes = if let Some(bytes) = inline {
        bytes
    } else {
        tokio::fs::read(&path).await.map_err(|e| {
            fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                anyhow::anyhow!("读这个文件失败：{e}"),
            )
        })?
    };
    Ok((
        [
            (header::CONTENT_TYPE, mime),
            (header::ACCEPT_RANGES, "bytes".to_owned()),
        ],
        bytes,
    )
        .into_response())
}

/// zip 容器内条目的 MIME（`.pages` 的 preview.pdf / 预览图会走到；其余给二进制流，浏览器只下载不执行）。
fn zip_entry_mime(entry: &str) -> &'static str {
    match entry
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "pdf" => "application/pdf",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        _ => "application/octet-stream",
    }
}

/// 解析 `Range: bytes=start-end`（只认单段；多段 / 别的单位不支持）。
/// 返回 (start, end)，**两端都含**。空文件 / 越界 / start > end → None（上层回 416）。
fn parse_range(value: &str, total: u64) -> Option<(u64, u64)> {
    let spec = value.strip_prefix("bytes=")?.split(',').next()?.trim();
    let (a, b) = spec.split_once('-')?;
    if total == 0 {
        return None;
    }
    let (start, end) = if a.is_empty() {
        // `bytes=-N`：最后 N 个字节
        let n: u64 = b.parse().ok()?;
        if n == 0 {
            return None;
        }
        (total.saturating_sub(n), total - 1)
    } else {
        let start: u64 = a.parse().ok()?;
        let end = if b.is_empty() {
            total - 1
        } else {
            b.parse::<u64>().ok()?.min(total - 1)
        };
        (start, end)
    };
    if start > end || start >= total {
        return None;
    }
    Some((start, end))
}

/// `POST /api/fs/upload` —— 上传文件。落点看有没有带 `path` 参数：
/// · 没带（输入框附件 / 终端拖放）⇒ 工作目录的 `.projecty/uploads/`；
/// · 带了（目录栏「往选中目录粘贴」，`""` = 根）⇒ 那个可见的子目录。
///
/// ⚠️ 为什么必须过 agentd：浏览器拿不到 `<input type=file>` 选中文件的**磁盘路径**
///    （只有内容）。落盘之后内置助手才有个相对路径可以 `read_file`。
/// ⚠️ **只新建、不覆盖**（`files::save_upload[_to]`）：同名加 `-1` `-2` 后缀。
async fn fs_upload(
    Query(q): Query<FsQuery>,
    mut multipart: Multipart,
) -> Result<Json<serde_json::Value>, Response> {
    let root = fs_root(&q.dir)?;
    let mut saved: Vec<serde_json::Value> = Vec::new();
    while let Some(field) = multipart.next_field().await.map_err(|e| {
        fail(
            StatusCode::BAD_REQUEST,
            anyhow::anyhow!("上传的数据读不了：{e}"),
        )
    })? {
        let name = field.file_name().unwrap_or_default().to_owned();
        if name.is_empty() {
            continue; // 没有文件名的字段（表单里的普通文本）—— 不是文件，跳过
        }
        let bytes = field.bytes().await.map_err(|e| {
            fail(
                StatusCode::BAD_REQUEST,
                anyhow::anyhow!("上传的「{name}」读到一半断了：{e}"),
            )
        })?;
        // 没带 path（输入框附件 / 终端拖放那几处旧调用）⇒ 保持原样落隐藏的 uploads；
        // 带了 path（目录栏「往选中目录粘贴」）⇒ 落到那个看得见的子目录（可能不存在，会建）。
        let rel = match q.path.as_deref() {
            None => crate::files::save_upload(&root, &name, &bytes),
            Some(sub) => crate::files::save_upload_to(&root, sub, &name, &bytes),
        }
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, anyhow::anyhow!("{e}")))?;
        tracing::info!(file = %rel, size = bytes.len(), "界面传上来一个文件");
        saved.push(serde_json::json!({ "name": name, "path": rel, "size": bytes.len() }));
    }
    Ok(Json(serde_json::json!({ "files": saved })))
}

#[derive(Deserialize)]
struct AttachReq {
    /// 这次会话的工作目录（**绝对路径**）—— 选中的文件会落进它的 `.projecty/uploads/`。
    dir: String,
}

/// `POST /api/fs/attach` —— 输入框「＋」添附件：弹**系统原生多选框**，选中的文件复制进
/// 工作目录的 `.projecty/uploads/`，回来的格式跟 `/api/fs/upload` 一模一样（`files`）。
///
/// ⚠️⚠️ 为什么附件不再走 `<input type=file>`：WKWebView 里那个框是 wry 自己弹的，Projecty是
///    裸二进制（不是 .app），面板**顶不到最前**（藏在应用窗口后面，用户以为点了没反应）、
///    而且只有英文 —— 跟「选择目录」那条路（`picker` 的 helper .app）完全是两种观感。
///    收口到这里之后两处弹的是同一个 helper：位置、语言、取消语义都一致。
/// ⚠️ 三条出路都走 **200**（理由同 `pick_dir`）：取消不是错误，别让界面弹红框。
async fn fs_attach(Json(req): Json<AttachReq>) -> Result<Json<serde_json::Value>, Response> {
    let root = fs_root(&req.dir)?;
    let start = root.display().to_string();
    let picked = tokio::task::spawn_blocking(move || crate::picker::pick_files(Some(&start)))
        .await
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, anyhow::anyhow!("{e}")))?;
    let paths = match picked {
        crate::picker::PickedFiles::Paths(ps) => ps,
        crate::picker::PickedFiles::Cancelled => {
            tracing::debug!("用户取消了附件选择");
            return Ok(Json(serde_json::json!({ "cancelled": true })));
        }
        crate::picker::PickedFiles::Unavailable(why) => {
            // 界面拿到 `reason` 会安静回落到浏览器文件框（Windows / 没装 CLT 的机器），不算错误。
            tracing::info!(reason = %why, "系统文件框不可用，界面回落浏览器文件框");
            return Ok(Json(serde_json::json!({ "reason": why })));
        }
    };
    // 复制可能很慢（几百 MB 的视频、网络盘）⇒ 别占着 async worker。
    let files = tokio::task::spawn_blocking(move || -> Result<Vec<serde_json::Value>, String> {
        let mut files = Vec::new();
        for p in paths {
            let src = PathBuf::from(&p);
            // 上限跟 `/api/fs/upload` 同一个数（`UPLOAD_MAX`）—— 换了条路进来不该放宽。
            if let Ok(meta) = std::fs::metadata(&src) {
                if meta.len() > UPLOAD_MAX as u64 {
                    return Err(format!(
                        "「{}」有 {}，超过单个附件上限 {}",
                        p,
                        crate::files::human_size(meta.len()),
                        crate::files::human_size(UPLOAD_MAX as u64)
                    ));
                }
            }
            let name = src
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| p.clone());
            let (rel, size) = crate::files::save_upload_from(&root, &src)?;
            tracing::info!(file = %rel, size, "界面从系统文件框收进来一个附件");
            files.push(serde_json::json!({ "name": name, "path": rel, "size": size }));
        }
        Ok(files)
    })
    .await
    .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, anyhow::anyhow!("{e}")))?
    .map_err(|e| fail(StatusCode::BAD_REQUEST, anyhow::anyhow!("{e}")))?;
    Ok(Json(serde_json::json!({ "files": files })))
}

#[derive(Deserialize)]
struct StopRunReq {
    connection: String,
    run_id: String,
}

/// `POST /api/runs/stop` —— 人点「停止执行」。
///
/// ⚠️ 只对**本进程正在跑**的执行有效（`Status` 里登记着 pid 的那些）。已经结束的返回 404，
///    界面据此提示「已经结束了，刷新看看」，而不是假装停成功了。
async fn stop_run(
    State(state): State<UiState>,
    Json(req): Json<StopRunReq>,
) -> Result<Json<serde_json::Value>, Response> {
    match crate::runner::stop_run(&state.status, &req.run_id) {
        Ok(()) => {
            tracing::info!(connection = %req.connection, run = %req.run_id, "用户请求停止执行");
            Ok(Json(serde_json::json!({ "ok": true })))
        }
        Err(e) => Err(fail(StatusCode::NOT_FOUND, e)),
    }
}

#[derive(Deserialize)]
struct SteerRunReq {
    connection: String,
    run_id: String,
    text: String,
}

/// `POST /api/runs/steer` —— 执行中用户回车插话纠正。
///
/// 话送进**这一轮**的收件箱（`Status::push_steer`），执行循环在段界读到后注入上文 ——
/// 不另起一轮、不打断当前工具动作。送不进去（轮已结束 / 正在停止 / 不是内置助手）
/// 一律 409 + 一句人话，前端据此决定是落回正常发送还是把草稿还给人。
async fn steer_run(
    State(state): State<UiState>,
    Json(req): Json<SteerRunReq>,
) -> Result<Json<serde_json::Value>, Response> {
    let text = req.text.trim();
    if text.is_empty() {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            anyhow::anyhow!("插话不能为空"),
        ));
    }
    match state
        .status
        .push_steer(&req.connection, &req.run_id, text)
        .await
    {
        Ok(()) => {
            tracing::info!(connection = %req.connection, run = %req.run_id, "用户插话已送进这一轮的收件箱");
            Ok(Json(serde_json::json!({ "ok": true })))
        }
        Err(e) => Err(fail(StatusCode::CONFLICT, anyhow::anyhow!(e))),
    }
}

#[derive(Deserialize)]
struct DeleteRunReq {
    connection: String,
    run_id: String,
}

/// `POST /api/runs/delete` —— 人点「删除这条会话」。
///
/// ⚠️ **还占着连接的不能删**（进程活着 / 答完停在终端等你输入）⇒ **409**，
///    界面据此提示「先停掉它再删」。判据在 `Status::can_forget`（与按钮样式同一处）。
/// ⚠️ 顺序是**先清盘、再清内存**：盘是真相。盘上没删到 ⇒ 404 且不动内存，
///    免得出现「列表里没了、重启又回来」。
async fn delete_run(
    State(state): State<UiState>,
    Json(req): Json<DeleteRunReq>,
) -> Result<Json<serde_json::Value>, Response> {
    if !state.status.can_forget(&req.connection, &req.run_id) {
        return Err(fail(
            StatusCode::CONFLICT,
            anyhow::anyhow!("这次执行还在跑，等结束后再删除"),
        ));
    }
    let removed = crate::history::remove(&req.connection, &req.run_id)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if !removed {
        return Err(fail(
            StatusCode::NOT_FOUND,
            anyhow::anyhow!("这条会话已经不在了（可能刚被删过）"),
        ));
    }
    state.status.forget_run(&req.connection, &req.run_id);
    tracing::info!(connection = %req.connection, run = %req.run_id, "用户删掉了一条会话");
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
struct ClearRunsReq {
    connection: String,
}

/// `POST /api/runs/clear` —— 人点「清空会话」。
///
/// ⚠️ 清的是**已经结束**的那些：正在跑的**内存里留着**（进程活着，记录不能摘），
///    但它此刻还没落盘（`start_run` 故意不写盘）⇒ 盘上可以整份清掉，它跑完自己会回来。
/// 回 `{ "cleared": N, "kept": M }` —— 界面据此说「清掉 N 条，M 条还在跑没动」，
/// **不能闷声只清一半**。
async fn clear_runs(
    State(state): State<UiState>,
    Json(req): Json<ClearRunsReq>,
) -> Result<Json<serde_json::Value>, Response> {
    let wiped = crate::history::clear(&req.connection)
        .map_err(|e| fail(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let cleared = state.status.forget_finished(&req.connection);
    let kept = state
        .status
        .snapshot()
        .connections
        .iter()
        .find(|c| c.name == req.connection)
        .map(|c| c.runs.len())
        .unwrap_or(0);
    tracing::info!(connection = %req.connection, cleared, kept, wiped, "用户清空了会话列表");
    Ok(Json(
        serde_json::json!({ "cleared": cleared, "kept": kept }),
    ))
}

// ── 内嵌终端（PTY ↔ WebSocket 桥） ──────────────────────────────────
//
// 协议：
// - server → client 二进制帧 = PTY 原始输出（首帧是滚动缓冲回放）；文本帧 = 控制消息
//   （`{"type":"reset"}` 后跟一帧全量快照，`{"type":"exit"}` 后服务端关连接）。
// - client → server 二进制帧 = 键盘输入；文本帧 = 控制消息（`{"type":"resize","cols":N,"rows":M}`）。

#[derive(Deserialize)]
struct TermQuery {
    run_id: String,
}

/// `GET /api/term/ws` —— 执行视图的内嵌终端：把浏览器接到一条活着的 PTY 会话上。
async fn term_ws(
    State(state): State<UiState>,
    Query(q): Query<TermQuery>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, Response> {
    // 跨站网页连本机 WS 时浏览器一定会带 Origin ⇒ 存在就校验，挡一层 token 之外的误连。
    if let Some(origin) = headers.get("origin").and_then(|v| v.to_str().ok())
        && !origin_host_is_local(origin)
    {
        return Err((StatusCode::FORBIDDEN, "Origin 不是本机").into_response());
    }
    let Some(session) = state.status.pty.get(&q.run_id) else {
        // 排查（2026-10-23 用户：WS 连 term- 一直握手失败）：把「查不到」打出来 ——
        // 是 id 拼错了，还是 PTY 已被收掉。info 级，别用 debug（默认级别下看不到）。
        tracing::info!(run_id = %q.run_id, "term_ws：查不到这条 PTY（已退出/被回收）");
        return Err(fail(
            StatusCode::NOT_FOUND,
            anyhow::anyhow!("这条执行没有活着的终端（可能已经结束）"),
        ));
    };
    tracing::info!(run_id = %q.run_id, exited = session.exited(), "term_ws：WS 接入 PTY");
    // 有人切回来看这个终端 ⇒ 刷新它的活动时刻，别在 LRU 里被误收成「最久没碰」。
    session.touch();
    let run_id = q.run_id.clone();
    Ok(ws
        .on_upgrade(move |socket| term_loop(socket, session, Some((state.status.clone(), run_id)))))
}

#[derive(Deserialize)]
struct BgWsQuery {
    id: String,
}

/// `GET /api/background/ws?id=` —— 右栏终端接到助手起的**后台任务 PTY**。
///
/// 跟 `/api/term/ws` 同一套协议、同一个 [`term_loop`]；区别只在这条会话归后台任务表管：
/// 关掉 tab 只是断开 WS，进程照跑（停它走 `/api/background/stop`）。
async fn background_ws(
    Query(q): Query<BgWsQuery>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, Response> {
    if let Some(origin) = headers.get("origin").and_then(|v| v.to_str().ok())
        && !origin_host_is_local(origin)
    {
        return Err((StatusCode::FORBIDDEN, "Origin 不是本机").into_response());
    }
    let Some(session) = crate::background::session(&q.id) else {
        tracing::info!(id = %q.id, "background_ws：查不到这条后台任务的终端");
        return Err(fail(
            StatusCode::NOT_FOUND,
            anyhow::anyhow!("这条后台任务没有可接入的终端（可能已经结束）"),
        ));
    };
    tracing::info!(id = %q.id, exited = session.exited(), "background_ws：WS 接入后台任务");
    session.touch();
    Ok(ws.on_upgrade(move |socket| term_loop(socket, session, None)))
}

/// Origin 的 host 是不是本机回环。Origin 形如 `http://127.0.0.1:7861`。
fn origin_host_is_local(origin: &str) -> bool {
    let rest = origin.split("://").nth(1).unwrap_or(origin);
    let host_port = rest.split('/').next().unwrap_or("");
    let host = match host_port.strip_prefix('[') {
        // IPv6 字面量：`[::1]:7861`
        Some(h) => h.split(']').next().unwrap_or(""),
        None => host_port.split(':').next().unwrap_or(""),
    };
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

/// 浏览器发来的控制消息（文本帧 JSON）。
#[derive(Deserialize)]
struct TermControl {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    cols: Option<u16>,
    #[serde(default)]
    rows: Option<u16>,
}

async fn term_loop(
    socket: WebSocket,
    session: Arc<crate::pty::PtySession>,
    // 终端按回车时把这个会话标成「新的一轮」；后台任务没有轮次，传 `None`。
    mark: Option<(Arc<crate::status::Status>, String)>,
) {
    use futures_util::{SinkExt, StreamExt};
    use tokio::sync::broadcast;

    const RESET_FRAME: &str = r#"{"type":"reset"}"#;
    const EXIT_FRAME: &str = r#"{"type":"exit"}"#;

    let (mut sink, mut ws_rx) = socket.split();
    // 首帧回放 + 实时订阅一次拿齐（subscribe 内部持锁，二者之间不丢不重）。
    let (snapshot, mut out_rx) = session.subscribe();
    let mut exit_rx = session.exit_watch();
    if !snapshot.is_empty() && sink.send(Message::Binary(snapshot.into())).await.is_err() {
        return;
    }
    // 连上之前进程就已经退了：回放完直接收尾。
    if *exit_rx.borrow() {
        let _ = sink.send(Message::Text(EXIT_FRAME.into())).await;
        return;
    }

    loop {
        tokio::select! {
            // PTY 输出 → 浏览器
            chunk = out_rx.recv() => match chunk {
                Ok(bytes) => {
                    if sink.send(Message::Binary(bytes.to_vec().into())).await.is_err() {
                        break;
                    }
                }
                // 消费落后（页面卡顿 / 大输出刷屏）：全量重同步，别一帧帧追。
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    session.note_lagged();
                    let (snapshot, rx) = session.subscribe();
                    out_rx = rx;
                    if sink.send(Message::Text(RESET_FRAME.into())).await.is_err()
                        || (!snapshot.is_empty()
                            && sink.send(Message::Binary(snapshot.into())).await.is_err())
                    {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Closed) => break,
            },
            // 浏览器 → PTY
            msg = ws_rx.next() => match msg {
                Some(Ok(Message::Binary(bytes))) => {
                    // 终端里按回车 = 提交新的一轮（「动态」从这儿切窗口）。
                    // ⚠️ 只在终端**闲着**时算：AI 还在吐字/调工具时按回车（补行、打断）不该
                    //    把这一轮已经跑出来的调用藏掉。
                    if bytes.iter().any(|b| *b == b'\r') && session.idle_secs() >= 2
                        && let Some((status, run_id)) = mark.as_ref()
                        && let Some(tid) = status.thread_of_term(run_id)
                    {
                        status.mark_turn(&tid, &crate::status::now());
                    }
                    if session.write_input(&bytes).is_err() {
                        break;
                    }
                }
                Some(Ok(Message::Text(text))) => {
                    if let Ok(ctrl) = serde_json::from_str::<TermControl>(&text)
                        && ctrl.kind == "resize"
                    {
                        let _ = session.resize(
                            ctrl.cols.unwrap_or(crate::pty::DEFAULT_COLS),
                            ctrl.rows.unwrap_or(crate::pty::DEFAULT_ROWS),
                        );
                    }
                }
                _ => break, // Close 帧 / 解码错误 / 连接断开
            },
            // 进程退出：先把通道里剩下的输出倒干，再发 exit 关连接。
            changed = exit_rx.changed() => {
                if changed.is_err() {
                    break;
                }
                loop {
                    match out_rx.try_recv() {
                        Ok(bytes) => {
                            if sink.send(Message::Binary(bytes.to_vec().into())).await.is_err() {
                                return;
                            }
                        }
                        Err(broadcast::error::TryRecvError::Empty)
                        | Err(broadcast::error::TryRecvError::Closed) => break,
                        Err(broadcast::error::TryRecvError::Lagged(_)) => {
                            // 倒干期间发现也落后了：一张全量快照收尾即可。
                            session.note_lagged();
                            let snapshot = session.scrollback_snapshot();
                            let _ = sink.send(Message::Text(RESET_FRAME.into())).await;
                            if !snapshot.is_empty() {
                                let _ = sink.send(Message::Binary(snapshot.into())).await;
                            }
                            break;
                        }
                    }
                }
                let _ = sink.send(Message::Text(EXIT_FRAME.into())).await;
                break;
            }
        }
    }
}

/// 打开浏览器。失败就算了 —— 地址已经打在日志里。
pub fn open_browser(url: &str) {
    open_path(url);
}

/// 在系统文件管理器里**选中**一个路径（Finder 的「在 Finder 中显示」）。
///
/// macOS `open -R`、Windows `explorer /select,`；Linux 没有 reveal 这个概念
/// （nautilus 那条不稳定）⇒ 退化成打开它的**父目录**，也是一致的体验。
/// 失败就算了 —— 界面先把路径显示在菜单项里，用户自己也能找。
fn reveal_path(target: &Path) {
    #[cfg(target_os = "macos")]
    {
        let _ = crate::spawn::cmd("open")
            .arg("-R")
            .arg(target)
            .spawn();
    }
    #[cfg(target_os = "windows")]
    {
        let sel = format!("/select,{}", target.display());
        let _ = crate::spawn::cmd("explorer").arg(sel).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let dir = target.parent().unwrap_or(target);
        let _ = crate::spawn::cmd("xdg-open").arg(dir).spawn();
    }
}

///
/// 三平台各一条命令，和 `open_browser` 原本那套完全一样；单独抽出来是因为
/// 「打开日志目录」（`open_log_dir`）也要用，别在第二处再抄一遍 cfg 分支。
fn open_path(target: &str) {
    #[cfg(target_os = "macos")]
    let cmd = "open";
    #[cfg(target_os = "windows")]
    let cmd = "explorer";
    #[cfg(all(unix, not(target_os = "macos")))]
    let cmd = "xdg-open";
    let _ = crate::spawn::cmd(cmd).arg(target).spawn();
}

/// 桌面窗口里点了一个**外部**链接（聊天里的 markdown、界面上任何 `<a>`）⇒ 交给系统默认程序。
///
/// ⚠️ 为什么不走 `/api/open-url`：那条是「实体页白名单」（只许自己那几个前缀），
///    这里要开的是**任意第三方网址**，判据完全不同；也不能反过来把那条放宽 ——
///    它只靠本地随机 token 保护，放宽等于白送一个「打开任意链接」的原语。
/// ⚠️ 这里再验一遍 scheme（前端也会验）：IPC 通道里的字符串同样不能信，
///    `javascript:` / `data:` / `file:` 这些一律不交给系统打开。
pub(crate) fn open_external_link(raw: &str) -> bool {
    let url = raw.trim();
    let allowed = ["http://", "https://", "mailto:"].iter().any(|p| {
        url.get(..p.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(p))
    });
    if !allowed {
        return false;
    }
    open_path(url);
    true
}

#[cfg(test)]
mod external_link_tests {
    use super::open_external_link;

    /// 只测「拒」的那半边：放行会真的把系统浏览器弹出来，不能在单测里跑。
    #[test]
    fn rejects_non_web_schemes() {
        for bad in [
            "javascript:alert(1)",
            "JAVASCRIPT:alert(1)",
            "data:text/html,<script>alert(1)</script>",
            "file:///etc/passwd",
            "vbscript:msgbox(1)",
            "",
            "javascript:",
        ] {
            assert!(!open_external_link(bad), "{bad}");
        }
    }
}

// ── 客户端日志 ──
//
// 为什么要有：双击启动（macOS 的 `.app` / Windows 的开始菜单）**没有终端**，日志全在
// `~/.projecty/agentd.log` 里。用户遇到「点了没反应 / 报错 / 崩了」时，界面上得有个出口
// 能自己看一眼、能复制下来发给客服 —— 不然只能让他去翻隐藏目录。

/// 日志一次最多回这么多行（**尾部**）。够看一次崩溃现场，又不至于把 1 MiB 塞进浏览器。
const LOG_TAIL_LINES: usize = 500;

/// 从文件尾巴往回最多读这么多。日志是滚动轮转的（单份上限 1 MiB），全量读进来再
/// 剥 ANSI 是白烧内存 —— 反正界面只要最后 500 行，窗口按一行 1 KiB 的富余给。
const LOG_READ_WINDOW: u64 = 512 * 1024;

#[derive(Serialize)]
struct LogsResp {
    /// 日志文件绝对路径（界面显示用；用户报错时也能直接告诉客服文件在哪）。
    path: String,
    /// 文件是否已经存在（全新安装、这个版本还没写过日志时为 `false`，此时 `text` 是空串）。
    exists: bool,
    /// 尾部内容。
    text: String,
    /// 是否因为太长被截过（只保留尾部窗口、或只给了最后 `LOG_TAIL_LINES` 行）。
    truncated: bool,
}

/// 读客户端日志的尾部：`GET /api/logs`。
///
/// ⚠️ 要 token（`auth_mw` 统一管）：日志里有服务器地址、连接名、报错栈，
/// 不能让「你随手打开的某个网页」通过本机端口读到。
async fn get_logs() -> Result<Json<LogsResp>, Response> {
    let path = crate::log_file_path();
    // 读不到（不存在 / 权限）就当空日志 —— 这本身是「还没写过」，不是错误。
    let (raw, cut) = read_tail(&path, LOG_READ_WINDOW);
    let (text, tail_truncated) = tail_lines(&strip_ansi(&raw), LOG_TAIL_LINES);
    Ok(Json(LogsResp {
        exists: path.exists(),
        path: path.display().to_string(),
        text,
        truncated: tail_truncated || cut,
    }))
}

/// 只读文件尾部最多 `max_bytes` 字节，返回（内容, 是否从文件中间截开）。
///
/// 截开时丢掉第一个换行之前的半行 —— 窗口可能正好切在一行（甚至一个 UTF-8 字符）
/// 中间，界面不该从半句乱码开始看。
fn read_tail(path: &std::path::Path, max_bytes: u64) -> (String, bool) {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else {
        return (String::new(), false);
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let cut = len > max_bytes;
    if cut && f.seek(SeekFrom::Start(len - max_bytes)).is_err() {
        return (String::new(), true);
    }
    let mut buf = Vec::new();
    if f.read_to_end(&mut buf).is_err() {
        return (String::new(), cut);
    }
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if cut {
        if let Some(i) = text.find('\n') {
            text.drain(..=i);
        }
    }
    (text, cut)
}

/// 去掉 ANSI 颜色转义。
///
/// `tracing` 的终端配色默认**开着**，所以日志文件里混着 `\x1b[2m` / `\x1b[0m` 这类字节：
/// 在终端里是颜色，塞进网页 `<pre>` 就成了一串 `[2m`（ESC 本身不显示，后面的参数会露出来）。
///
/// ⚠️ 在**读的时候**剥，而不是去改日志写入端：用户盘上**已有的**旧日志同样带转义，
/// 只改写入端等于「新日志干净、旧日志还是花的」，而且日志管线还兼着终端输出（那边要颜色）。
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        // CSI 序列：ESC `[` 参数… 终止符（0x40..=0x7E）。不是 CSI 就只吃掉 ESC 本身。
        if it.peek() == Some(&'[') {
            it.next();
            for c2 in it.by_ref() {
                if ('\u{40}'..='\u{7e}').contains(&c2) {
                    break;
                }
            }
        }
    }
    out
}

/// 取最后 `n` 行。返回（内容, 是否被截断）—— 行数不够时原样返回、不算截断。
///
/// ⚠️ `lines()` 会吃掉结尾的换行：截断过就补一个，免得界面显示成「最后一行贴着边」。
fn tail_lines(text: &str, n: usize) -> (String, bool) {
    let all: Vec<&str> = text.lines().collect();
    if all.len() <= n {
        return (text.to_owned(), false);
    }
    (format!("{}\n", all[all.len() - n..].join("\n")), true)
}

/// 在系统文件管理器里打开日志所在目录：`POST /api/logs/open`。
///
/// 只开**目录**、不选中文件：Windows 的 `explorer /select,<路径>` 遇到带空格的路径
/// 会被 Rust 加上引号、explorer 解析不了（`C:\Users\张 三\…` 就翻车）；
/// 开目录三平台都稳（和 `open_browser` 同一套命令）。
async fn open_log_dir() -> Result<Json<serde_json::Value>, Response> {
    if let Some(dir) = crate::log_file_path().parent() {
        open_path(&dir.display().to_string());
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[cfg(test)]
mod manual_install_tests {
    use super::*;

    /// `projecty-mcp --version` 的输出解析：clap 格式是 "projecty-mcp vX.Y"（带换行）。
    #[test]
    fn parse_version_output_takes_the_last_token() {
        assert_eq!(
            parse_version_output("projecty-mcp v2026.10.18\n").as_deref(),
            Some("v2026.10.18")
        );
        assert_eq!(
            parse_version_output("projecty-mcp dev\n").as_deref(),
            Some("dev")
        );
        assert_eq!(parse_version_output(""), None);
        assert_eq!(parse_version_output("  \n "), None);
    }

    // Windows 的替换脚本不变量（等锁释放 → 覆盖 → 重新拉起、路径带引号、不落脚本文件）
    // 跟着脚本逻辑一起搬进了 updater —— 见 updater::windows_swap_script 的同名测试。

}

#[cfg(test)]
mod instance_probe_tests {
    use super::*;

    /// 拼一条固定响应（`Connection: close`，所以客户端读到 EOF 就算读完）。
    fn http(status: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    /// 起一个「假服务器」，按请求内容给响应，返回端口。
    ///
    /// ⚠️ 用 **std 线程**而不是 `tokio::spawn`：`existing_instance` 是阻塞的，
    ///    测试里不用为此引 `io-util` 特性；而且被测代码本身就是同步的，更贴实。
    fn fake_server(respond: impl Fn(&str) -> String + Send + 'static) -> u16 {
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("绑假服务器");
        let port = listener.local_addr().expect("取端口").port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut sock) = stream else { return };
                let mut buf = [0u8; 1024];
                let n = sock.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                let _ = sock.write_all(respond(&req).as_bytes());
                let _ = sock.flush();
            }
        });
        port
    }

    /// 没人监听 ⇒ 端口是空的，照常启动。
    #[test]
    fn nothing_listening_means_no_instance() {
        let l = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("占位");
        let port = l.local_addr().expect("取端口").port();
        drop(l); // 立刻放掉 ⇒ 这个端口上没人
        assert!(existing_instance(port).is_none(), "空端口不该被认成实例");
    }

    /// 新版 agentd：`/api/activate` 答 200 ⇒ 已经请它弹窗口了。
    #[test]
    fn activate_200_means_a_live_instance() {
        let port = fake_server(|_| http("200 OK", "ok"));
        assert!(matches!(existing_instance(port), Some(Existing::Activated)));
    }

    /// **旧版** agentd：没有 `/api/activate`（404），但 `/api/version` 认得出来。
    /// 这一条正是真机测试踩到的坑 —— 认不出来的话第二个实例就起来了。
    #[test]
    fn version_without_activate_means_outdated() {
        let port = fake_server(|req| {
            if req.contains("/api/version") {
                http(
                    "200 OK",
                    r#"{"projecty_version":"dev","exe_path":"/x/projecty"}"#,
                )
            } else {
                http("404 Not Found", "")
            }
        });
        assert!(matches!(existing_instance(port), Some(Existing::Outdated)));
    }

    /// 端口上蹲着的是**别的程序**（两条路由都不认）⇒ 跟我们无关，照常启动。
    #[test]
    fn a_foreign_server_is_not_our_instance() {
        let port = fake_server(|_| http("404 Not Found", "nope"));
        assert!(
            existing_instance(port).is_none(),
            "别的程序占着端口不该拦住启动"
        );
    }

    /// `/api/quit` 答 200 ⇒ 退成了。
    #[test]
    fn quit_200_means_we_asked_it_to_stop() {
        let port = fake_server(|req| {
            if req.contains("/api/quit") {
                http("200 OK", "ok")
            } else {
                http("404 Not Found", "")
            }
        });
        assert!(ask_running_to_quit(port).is_ok());
    }

    /// 没人监听 ⇒ 要说「没有正在运行的Projecty Agent」，而不是静默当成功。
    #[test]
    fn quit_without_instance_says_so() {
        // ⚠️ 不能 `bind(0)` → `drop`：那一下端口立刻进 FREE，别的 `fake_server` 测试
        //    可能恰好抢到同一个 ⇒ 探活探到的是它（断言「不是Projecty Agent」就挂了）。
        //    从「铁定没人监听」的池子里挑：1024-49151 之外的保留段（49152-65535 是动态
        //    私有段，OS 不会主动分，测试也不会 `bind(0)` 撞到）。再双保险：先试连一下，
        //    真有人（极小概率是用户自己起了服务）就换一个。
        let port = (49152..=65535)
            .find(|p| std::net::TcpStream::connect(("127.0.0.1", *p)).is_err())
            .expect("总有空着的保留端口");
        let e = ask_running_to_quit(port).expect_err("空端口不该退成功");
        assert!(
            e.contains("没有正在运行的Projecty Agent"),
            "理由要能念给用户听：{e}"
        );
    }

    /// **旧版** agentd（没有 `/api/quit`）⇒ 必须说清是旧版，别让用户以为退成了。
    #[test]
    fn quit_against_outdated_instance_says_outdated() {
        let port = fake_server(|req| {
            if req.contains("/api/version") {
                http("200 OK", r#"{"projecty_version":"dev"}"#)
            } else {
                http("404 Not Found", "")
            }
        });
        let e = ask_running_to_quit(port).expect_err("旧版退不了");
        assert!(e.contains("旧版"), "要说清是旧版：{e}");
    }
}

#[cfg(test)]
mod log_tail_tests {
    use super::*;

    /// 行数不够 ⇒ 原样返回、**不算截断**（界面不能莫名其妙写「只显示最后 500 行」）。
    #[test]
    fn short_log_is_returned_verbatim() {
        let raw = "a\nb\nc\n";
        let (text, truncated) = tail_lines(raw, 500);
        assert_eq!(text, raw, "没超上限就要一个字都不改");
        assert!(!truncated);
    }

    /// 超了 ⇒ 只留最后 n 行，且**要报截断**。
    #[test]
    fn long_log_keeps_only_the_tail() {
        let raw = (1..=10)
            .map(|i| format!("line{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let (text, truncated) = tail_lines(&raw, 3);
        assert!(truncated);
        assert_eq!(
            text, "line8\nline9\nline10\n",
            "要留**最后**三行（最新在末尾）"
        );
    }

    /// 空日志（文件还不存在时 `read_to_string` 失败走 `unwrap_or_default`）⇒ 空串、不截断。
    #[test]
    fn empty_log_is_empty_not_truncated() {
        let (text, truncated) = tail_lines("", 500);
        assert_eq!(text, "");
        assert!(!truncated);
    }

    /// ⚠️ 日志文件里**真的**带 ANSI 转义（`tracing` 默认配色开着）——
    /// 实测一行长这样：`\x1b[2m2026-…\x1b[0m \x1b[32m INFO\x1b[0m …`。
    /// 不剥的话网页上会显示成一串 `[2m` / `[32m`。
    #[test]
    fn ansi_escapes_are_stripped() {
        let raw = "\u{1b}[2m2026-10-13T04:22Z\u{1b}[0m \u{1b}[32m INFO\u{1b}[0m projecty: 起来了";
        assert_eq!(strip_ansi(raw), "2026-10-13T04:22Z  INFO projecty: 起来了");
        // 没有转义的（比如用户自己写进去的）要一个字都不动
        assert_eq!(strip_ansi("纯文本，没有转义"), "纯文本，没有转义");
        // 落单的 ESC（不是 CSI）只吃掉它自己，别把后面的正文吞了
        assert_eq!(strip_ansi("a\u{1b}b"), "ab");
    }

    fn tmp_log_file(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let d =
            std::env::temp_dir().join(format!("projecty-readtail-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("log.txt");
        std::fs::write(&p, bytes).unwrap();
        p
    }

    /// 文件比窗口小 ⇒ 全量读出、**不报截断**；文件不存在 ⇒ 空、不报截断。
    #[test]
    fn read_tail_small_file_is_whole() {
        let p = tmp_log_file("small", b"line1\nline2\n");
        assert_eq!(read_tail(&p, 1024), ("line1\nline2\n".to_owned(), false));
        let missing = p.with_file_name("nope.log");
        assert_eq!(read_tail(&missing, 1024), (String::new(), false));
    }

    /// 窗口从文件中间截开 ⇒ 报截断，且开头的半行（可能还带着半个 UTF-8 字符）被丢掉。
    #[test]
    fn read_tail_drops_the_partial_first_line() {
        // 200 行 × 5B（"L000\n"…"L199\n"）= 1000B。窗口 103 ⇒ 从 offset 897 起，
        // 正好切在 "L179\n"（895..900）的中间 ⇒ 半行 "79\n" 要被丢掉，从 L180 开始。
        let raw: String = (0..200).map(|i| format!("L{i:03}\n")).collect();
        let p = tmp_log_file("window", raw.as_bytes());
        let (text, cut) = read_tail(&p, 103);
        assert!(cut);
        assert!(text.starts_with("L180\n"), "开头应是第一个完整行：{text:?}");
        assert!(text.ends_with("L199\n"));
        assert_eq!(text.lines().count(), 20);
    }
}

/// `/api/open-url` 的白名单判据 —— 这个接口等于「用系统默认程序打开一个网址」，
/// 判据写松了就是把「打开任意链接」白送出去，所以每条边界都钉一个用例。
#[cfg(test)]
mod open_url_tests {
    use super::*;

    fn cfg(text: &str) -> Config {
        toml::from_str(text).expect("测试配置要能解析")
    }

    /// 正式部署：只有 api_url，界面和 API 同源。
    fn prod() -> Config {
        cfg("api_url = \"https://projecty.corp.com\"\n")
    }

    /// 本地开发：API 8080、界面 5173 —— 两个地址都得放行（卡片链接用的是 5173）。
    fn dev() -> Config {
        cfg("api_url = \"http://localhost:8080\"\nweb_url = \"http://localhost:5173\"\n")
    }

    #[test]
    fn url_path_handles_the_shapes_we_actually_build() {
        assert_eq!(
            url_path("http://localhost:8080/tasks/ALT3-3"),
            "/tasks/ALT3-3"
        );
        assert_eq!(url_path("http://localhost:8080"), "/");
        assert_eq!(url_path("http://localhost:8080/"), "/");
        // 带查询串 / 锚点时整段都留在 path 里 —— 前缀判据只看开头，不受影响
        assert_eq!(url_path("http://h:1/wiki/x?tab=1"), "/wiki/x?tab=1");
    }

    #[test]
    fn allowed_bases_include_web_url_api_url_and_each_connection() {
        let c = cfg("api_url = \"http://top:8080/\"\n\
             web_url = \"http://ui:5173/\"\n\
             \n\
             [[connection]]\n\
             name = \"a\"\n\
             api_key = \"k\"\n\
             client = \"codex\"\n\
             api_url = \"http://conn:9000\"\n");
        // 末尾 `/` 去掉；web_url、顶层、连接级三条都在，且不重复
        assert_eq!(
            allowed_bases(&c),
            vec!["http://ui:5173", "http://top:8080", "http://conn:9000"]
        );
        // 连接没写自己的 api_url ⇒ 回落顶层，**不该**多出一条重复的
        let c2 = cfg("api_url = \"http://top:8080\"\n");
        assert_eq!(allowed_bases(&c2), vec!["http://top:8080"]);
    }

    /// 内置浏览器里预览的本地服务，得能用系统浏览器打开。
    #[test]
    fn local_urls_are_allowed_for_the_builtin_browser() {
        for u in [
            "http://localhost:5173/",
            "http://127.0.0.1:8080/tasks/ALT3-3?x=1",
            "http://0.0.0.0:3000",
            "http://[::1]:4321/",
        ] {
            assert!(is_local_url(u), "应当放行：{u}");
        }
        for u in [
            "https://github.com/",
            "http://example.com:80/",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "http://localhost.evil.com:80/",
        ] {
            assert!(!is_local_url(u), "不该放行：{u}");
        }
    }

    #[test]
    fn entity_url_allowed_accepts_our_own_entity_pages() {
        let bases = allowed_bases(&dev());
        for u in [
            "http://localhost:5173/tasks/ALT3-3",
            "http://localhost:5173/projects/ALT3",
            "http://localhost:5173/projects/ALT3/milestones",
            "http://localhost:5173/wiki/0199-abc",
            "http://localhost:5173/departments/0199-def",
            // 公开手册（机器人配置弹窗「接入教程」用；手册页不需要登录）
            "http://localhost:5173/manual/desktop#飞书群机器人",
            // 后端地址也在白名单里（正式部署时卡片拼的就是它）
            "http://localhost:8080/tasks/ALT3-3",
        ] {
            assert!(entity_url_allowed(&bases, u), "应当放行：{u}");
        }
    }

    #[test]
    fn entity_url_allowed_rejects_everything_else() {
        let bases = allowed_bases(&dev());
        for u in [
            // ① 别人家的地址 —— 哪怕路径长得一模一样
            "http://evil.com/tasks/ALT3-3",
            // ② 蹭前缀的假域名：`localhost:5173.evil.com` 不能算落在 `localhost:5173` 下
            "http://localhost:5173.evil.com/tasks/ALT3-3",
            // ③ 自家地址但路径不在白名单里（设置页 / 登录页 / 根）
            "http://localhost:5173/settings/profile",
            "http://localhost:5173/login",
            "http://localhost:5173/",
            // ④ 非 http(s) 协议：file:// 能读本地文件，javascript: 更不用说
            "file:///etc/passwd",
            "javascript:alert(1)",
            "//localhost:5173/tasks/ALT3-3",
            // ⑤ 空串 / 纯路径（前端拼失败时可能发过来）
            "",
            "/tasks/ALT3-3",
        ] {
            assert!(!entity_url_allowed(&bases, u), "必须拒绝：{u}");
        }
    }

    /// ⚠️ 回归：配置读不通时**只**退到内置默认地址，绝不因此放宽。
    #[test]
    fn broken_config_falls_back_to_default_only() {
        let bases = vec![
            crate::config::DEFAULT_API_URL
                .trim_end_matches('/')
                .to_owned(),
        ];
        assert!(entity_url_allowed(
            &bases,
            "http://localhost:8080/tasks/ALT3-3"
        ));
        assert!(!entity_url_allowed(
            &bases,
            "http://localhost:5173/tasks/ALT3-3"
        ));
    }

    /// 正式部署（没填 `web_url`）下，本地开发那两个地址**不该**被放行 ——
    /// 白名单是「按配置算出来的」，不是一张写死的表。
    #[test]
    fn prod_config_does_not_allow_dev_addresses() {
        let bases = allowed_bases(&prod());
        assert!(entity_url_allowed(
            &bases,
            "https://projecty.corp.com/tasks/ALT3-3"
        ));
        assert!(!entity_url_allowed(
            &bases,
            "http://localhost:5173/tasks/ALT3-3"
        ));
    }
}

/// 工作空间文件那四个接口的**真 HTTP** 回归 —— 起一个真 router、打真请求。
///
/// ⚠️ 为什么不只测 `files::*`：multipart 上传、token 校验、`spawn_blocking` 的接线、
///    路径越界该回 400 还是 200 —— 全在 handler 这一层，纯函数测不到。
/// ⚠️ 手工拼 multipart：`reqwest::multipart` 要给它开 `multipart` feature，会引入本地
///    registry 里没有的 crate（离线构建直接断）。单文件表单只多几行。
#[cfg(test)]
mod memory_endpoint_tests {
    use super::*;

    /// 记忆接口走真实路由与 token，不绕过 handler；只碰测试连接自己的文件。
    #[tokio::test]
    async fn memory_routes_edit_clear_and_keep_daily_isolated() {
        let a = format!("接口记忆A-{}", std::process::id());
        let b = format!("接口记忆B-{}", std::process::id());
        let state = UiState {
            config_path: crate::projecty_dir().join("test-memory.toml"),
            token: Arc::new("memory-test-token".to_owned()),
            status: Arc::new(Status::new(&[])),
            im: Arc::new(crate::im::ImState::default()),
            ingest_token: Arc::new("ingest".to_owned()),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { let _ = axum::serve(listener, router(state)).await; });
        let base = format!("http://{addr}");
        let client = reqwest::Client::new();
        let auth = |r: reqwest::RequestBuilder| r.header("X-Projecty-Token", "memory-test-token");

        assert_eq!(client.get(format!("{base}/api/memory?connection={a}"))
            .send().await.unwrap().status(), StatusCode::FORBIDDEN);
        // 打开接口只做参数校验：错范围 / 缺连接名都必须拦。
        // ⚠️ 成功分支**不在这里测** —— 它真的会 `open` 一个目录（弹 Finder）。
        assert_eq!(auth(client.post(format!("{base}/api/memory/open")))
            .json(&serde_json::json!({"scope": "bad"}))
            .send().await.unwrap().status(), StatusCode::BAD_REQUEST);
        assert_eq!(auth(client.post(format!("{base}/api/memory/open")))
            .json(&serde_json::json!({"scope": "session"}))
            .send().await.unwrap().status(), StatusCode::BAD_REQUEST);
        assert_eq!(auth(client.post(format!("{base}/api/memory/open")))
            .json(&serde_json::json!({"scope": "connection"}))
            .send().await.unwrap().status(), StatusCode::BAD_REQUEST);
        assert_eq!(auth(client.get(format!("{base}/api/memory/open")))
            .send().await.unwrap().status(), StatusCode::METHOD_NOT_ALLOWED);
        let daily = auth(client.get(format!("{base}/api/memory/daily")))
            .query(&[("connection", a.as_str()), ("date", "../../evil")])
            .send().await.unwrap();
        assert_eq!(daily.status(), StatusCode::BAD_REQUEST);

        crate::assistant::memory::append(&a, "原始每日记录").await.unwrap();
        let saved: serde_json::Value = auth(client.put(format!("{base}/api/memory")))
            .json(&serde_json::json!({"connection": a, "content": "## 约定\n保留这条"}))
            .send().await.unwrap().json().await.unwrap();
        assert_eq!(saved["content"], "## 约定\n保留这条");
        assert_eq!(saved["daily"].as_array().unwrap().len(), 1);

        let other: serde_json::Value = auth(client.get(format!("{base}/api/memory")))
            .query(&[("connection", b.as_str())]).send().await.unwrap().json().await.unwrap();
        assert_eq!(other["content"], "");
        assert_eq!(other["daily"].as_array().unwrap().len(), 0);

        let date = chrono::Local::now().format("%Y-%m-%d").to_string();
        let raw: serde_json::Value = auth(client.get(format!("{base}/api/memory/daily")))
            .query(&[("connection", a.as_str()), ("date", date.as_str())])
            .send().await.unwrap().json().await.unwrap();
        assert!(raw["content"].as_str().unwrap().contains("原始每日记录"));

        let cleared: serde_json::Value = auth(client.delete(format!("{base}/api/memory")))
            .query(&[("connection", a.as_str())]).send().await.unwrap().json().await.unwrap();
        assert_eq!(cleared["daily_preserved"], true);
        let after: serde_json::Value = auth(client.get(format!("{base}/api/memory")))
            .query(&[("connection", a.as_str())]).send().await.unwrap().json().await.unwrap();
        assert_eq!(after["content"], "");
        assert_eq!(after["daily"].as_array().unwrap().len(), 1);
        let _ = tokio::fs::remove_file(crate::assistant::memory::memory_path(&a).with_extension("md.bak")).await;
        let _ = tokio::fs::remove_dir_all(crate::projecty_dir().join("memory").join(format!("{a}"))).await;
    }
}

#[cfg(test)]
mod git_endpoint_tests {
    use super::*;

    /// 用户仓库变更接口走真实路由与 token：非仓库 → 初始化 → 有变更，一路验到底。
    ///
    /// 这里**必须**写一份带连接的配置 —— `resolve_workdir` 先按名字找连接（防任意路径），
    /// 再回落到它的 `workdir`。
    #[tokio::test]
    async fn git_state_and_init_round_trip() {
        let dir = std::env::temp_dir().join(format!("projecty-gitapi-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = dir.join("projecty.toml");
        std::fs::write(
            &cfg,
            format!(
                "[[connection]]\nname = \"git接口\"\napi_key = \"x\"\nworkdir = {:?}\n",
                dir.to_string_lossy()
            ),
        )
        .unwrap();

        let token = format!("git-tok-{}", std::process::id());
        let state = UiState {
            config_path: cfg,
            token: Arc::new(token.clone()),
            status: Arc::new(Status::new(&[])),
            im: Arc::new(crate::im::ImState::default()),
            ingest_token: Arc::new("git-ingest".to_owned()),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router(state)).await;
        });
        let base = format!("http://{addr}");
        let c = reqwest::Client::new();
        let auth = |r: reqwest::RequestBuilder| r.header("X-Projecty-Token", token.clone());
        let conn = "git接口";

        // ① 还不是仓库：200 + is_repo:false，不是错误
        let r: serde_json::Value = auth(c.get(format!("{base}/api/git/state")))
            .query(&[("connection", conn)])
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(r["is_repo"], false, "{r}");
        assert!(r["problem"].is_null(), "不是仓库不该报错：{r}");

        // ② 初始化
        let r: serde_json::Value = auth(c.post(format!("{base}/api/git/init")))
            .json(&serde_json::json!({ "connection": conn }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(r["is_repo"], true, "{r}");
        assert!(r["branch"].is_string(), "空仓库也要有分支名：{r}");

        // ③ 落一个文件 ⇒ diff 里有它
        std::fs::write(dir.join("hello.txt"), "第一行\n").unwrap();
        let r: serde_json::Value = auth(c.get(format!("{base}/api/git/state")))
            .query(&[("connection", conn)])
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let diff = r["diff"].as_str().unwrap_or_default();
        assert!(diff.contains("hello.txt") && diff.contains("+第一行"), "{r}");

        // ④ 每个基准都走真实路由；不认识的 scope 必须报 400，不能静默换成未提交。
        for scope in ["work", "unstaged", "staged", "head"] {
            let response = auth(c.get(format!("{base}/api/git/state")))
                .query(&[("connection", conn), ("scope", scope)])
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "scope={scope}");
        }
        assert_eq!(
            auth(c.get(format!("{base}/api/git/state")))
                .query(&[("connection", conn), ("scope", "not-a-scope")])
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );

        // ⑤ 不认识的连接：404（路径不能被任意目录带跑）
        assert_eq!(
            auth(c.get(format!("{base}/api/git/state")))
                .query(&[("connection", "不存在的连接")])
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod fs_endpoint_tests {
    use super::*;

    /// 起一个只在 127.0.0.1 上的临时界面服务，返回 `(base_url, token, 工作目录)`。
    ///
    /// ⚠️ `tag` 必须每个测试不同：cargo 默认并行跑测试，同一个临时目录会被互相删掉。
    async fn serve_temp(tag: &str) -> (String, String, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "projecty-fsapi-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).expect("建目录");
        std::fs::write(dir.join("a.txt"), "你好 world").unwrap();
        std::fs::write(dir.join("sub/b.md"), "# 标题").unwrap();
        std::fs::write(dir.join("p.png"), [0x89, 0x50, 0x4e, 0x47, 0x00]).unwrap();
        std::fs::write(dir.join("d.docx"), make_docx()).unwrap();

        let token = format!("tok-{}", std::process::id());
        let state = UiState {
            config_path: dir.join("projecty.toml"),
            token: Arc::new(token.clone()),
            status: Arc::new(Status::new(&[])),
            im: Arc::new(crate::im::ImState::default()),
            ingest_token: Arc::new("test-ingest".to_owned()),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("绑端口");
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router(state)).await;
        });
        (format!("http://{addr}"), token, dir)
    }

    /// 造一个最小的 docx（就是个 zip，正文在 `word/document.xml`）——
    /// 用来验「真解压 + 真抽取 + 实体不丢」这一整条路。
    fn make_docx() -> Vec<u8> {
        use std::io::Write as _;
        let mut buf = Vec::new();
        {
            let mut w = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            w.start_file("word/document.xml", opts).unwrap();
            w.write_all(
                // ⚠️ 用 `r#"…"#` + `.as_bytes()`，不能写 `br#"…"#` —— 后者不许出现非 ASCII。
                r#"<w:document xmlns:w="x"><w:body><w:p><w:r><w:t>正文 &amp; 内容</w:t></w:r></w:p></w:body></w:document>"#
                    .as_bytes(),
            )
            .unwrap();
            w.finish().unwrap();
        }
        buf
    }

    /// 拼一个「一个文件字段」的 multipart body。
    fn multipart(boundary: &str, name: &str, content: &[u8]) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        b.extend_from_slice(
            format!("Content-Disposition: form-data; name=\"files\"; filename=\"{name}\"\r\n")
                .as_bytes(),
        );
        b.extend_from_slice(b"Content-Type: application/octet-stream\r\n\r\n");
        b.extend_from_slice(content);
        b.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        b
    }

    #[tokio::test]
    async fn tree_read_raw_docx_and_upload_work_over_http() {
        let (base, token, dir) = serve_temp("basic").await;
        let c = reqwest::Client::new();
        let dirs = dir.to_string_lossy().to_string();
        let auth = |r: reqwest::RequestBuilder| r.header("X-Projecty-Token", token.clone());

        // ① 列目录：目录排在文件前面
        let r: serde_json::Value = auth(
            c.get(format!("{base}/api/fs/tree"))
                .query(&[("dir", &dirs)]),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
        let names: Vec<&str> = r["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap())
            .collect();
        assert!(
            names.contains(&"sub") && names.contains(&"a.txt"),
            "{names:?}"
        );
        assert_eq!(r["entries"][0]["dir"], true, "目录要排在最前：{r}");

        // ② 读文本
        let r: serde_json::Value = auth(
            c.get(format!("{base}/api/fs/read"))
                .query(&[("dir", &dirs), ("path", &"a.txt".to_string())]),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
        assert_eq!(r["kind"], "text", "{r}");
        assert!(r["text"].as_str().unwrap().contains("你好"), "{r}");

        // ③ markdown：渲染结果和原文都给
        let r: serde_json::Value = auth(
            c.get(format!("{base}/api/fs/read"))
                .query(&[("dir", &dirs), ("path", &"sub/b.md".to_string())]),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
        assert_eq!(r["kind"], "markdown", "{r}");
        assert!(r["html"].as_str().unwrap().contains("<h1>"), "{r}");

        // ④ docx：真解压 + 真抽取（`&amp;` 不能被吞）
        let r: serde_json::Value = auth(
            c.get(format!("{base}/api/fs/read"))
                .query(&[("dir", &dirs), ("path", &"d.docx".to_string())]),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
        assert_eq!(r["kind"], "html", "{r}");
        let html = r["html"].as_str().unwrap();
        assert!(html.contains("正文 &amp; 内容"), "{html}");

        // ⑤ 越界读必须 400（而且**不能**真把 /etc/hosts 读出来）
        let res = auth(
            c.get(format!("{base}/api/fs/read"))
                .query(&[("dir", &dirs), ("path", &"../../etc/hosts".to_string())]),
        )
        .send()
        .await
        .unwrap();
        assert_eq!(res.status(), 400);

        // ⑥ 不带 token 的 /api/fs/tree 必须 403
        let res = c
            .get(format!("{base}/api/fs/tree"))
            .query(&[("dir", &dirs)])
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 403);

        // ⑦ raw：图片按自己的 MIME 出，token 走 query（`<img src>` 设不了自定义头）
        let res = c
            .get(format!("{base}/api/fs/raw"))
            .query(&[
                ("token", &token),
                ("dir", &dirs),
                ("path", &"p.png".to_string()),
            ])
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
        assert_eq!(
            res.headers().get("content-type").unwrap().to_str().unwrap(),
            "image/png"
        );
        assert_eq!(res.bytes().await.unwrap().len(), 5);

        // ⑧ 上传：落进 `.projecty/uploads/`，同名**不覆盖**而是加后缀
        for (i, body) in ["one", "two"].iter().enumerate() {
            let b = "X-Test-Boundary";
            let res = auth(
                c.post(format!("{base}/api/fs/upload"))
                    .query(&[("dir", &dirs)])
                    .header("Content-Type", format!("multipart/form-data; boundary={b}"))
                    .body(multipart(b, "report.docx", body.as_bytes())),
            )
            .send()
            .await
            .unwrap();
            assert_eq!(res.status(), 200);
            let r: serde_json::Value = res.json().await.unwrap();
            let want = if i == 0 {
                ".projecty/uploads/report.docx"
            } else {
                ".projecty/uploads/report-1.docx"
            };
            assert_eq!(r["files"][0]["path"], want, "{r}");
        }
        // 第一份没被动过
        assert_eq!(
            std::fs::read(dir.join(".projecty/uploads/report.docx")).unwrap(),
            b"one".to_vec()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `/api/diagnostics` —— 诊断面板的数据源：进程、额度、运行、工具、终端都要在。
    #[tokio::test]
    async fn diagnostics_endpoint_returns_process_and_empty_runs() {
        let (base, token, _dir) = serve_temp("diag").await;
        let r: serde_json::Value = reqwest::Client::new()
            .get(format!("{base}/api/diagnostics"))
            .header("X-Projecty-Token", &token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(r["pid"].as_u64(), Some(std::process::id() as u64), "{r}");
        assert!(r["uptime_secs"].as_u64().is_some(), "{r}");
        assert!(r["runs"].as_array().unwrap().is_empty(), "{r}");
        assert!(r["tool_stats"].as_array().unwrap().is_empty(), "{r}");
        assert!(r["running_tools"].as_array().unwrap().is_empty(), "{r}");
        assert!(r["slots"]["global_limit"].as_u64().is_some(), "{r}");
        assert!(r["pty"]["sessions"].as_u64().is_some(), "{r}");
    }

    /// `/api/fs/search` —— 文件名 + 内容，结构化回给侧栏。
    #[tokio::test]
    async fn fs_search_returns_files_and_lines_over_http() {
        let (base, token, dir) = serve_temp("search").await;
        std::fs::write(dir.join("src.rs"), "let answer = 42;\n// world 在这里\n").unwrap();
        let dirs = dir.to_string_lossy().to_string();
        let c = reqwest::Client::new();
        let auth = |r: reqwest::RequestBuilder| r.header("X-Projecty-Token", &token);

        // 内容命中：行号 + 原文
        let r: serde_json::Value = auth(
            c.get(format!("{base}/api/fs/search"))
                .query(&[("dir", &dirs), ("q", &"world".to_string())]),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
        assert!(r["scanned_bytes"].as_u64().is_some(), "要回扫描成本：{r}");
        assert_eq!(r["cancelled"], false, "{r}");
        let files = r["files"].as_array().unwrap();
        let a = files.iter().find(|f| f["path"] == "a.txt").expect("a.txt 该命中");
        assert_eq!(a["matches"][0]["line"], 1, "{r}");
        assert!(a["matches"][0]["text"].as_str().unwrap().contains("world"));
        let src = files.iter().find(|f| f["path"] == "src.rs").unwrap();
        assert_eq!(src["matches"][0]["line"], 2, "{r}");

        // 只搜文件名：内容里的 world 不该出现
        let r: serde_json::Value = auth(
            c.get(format!("{base}/api/fs/search"))
                .query(&[("dir", &dirs), ("q", &"world".to_string()), ("content", &"0".to_string())]),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
        assert!(r["files"].as_array().unwrap().is_empty(), "{r}");

        // 文件名命中：二进制图片也列（只是没有 matches）
        let r: serde_json::Value = auth(
            c.get(format!("{base}/api/fs/search"))
                .query(&[("dir", &dirs), ("q", &"p.png".to_string())]),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
        let png = r["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["path"] == "p.png")
            .expect("p.png 该按文件名命中");
        assert_eq!(png["name_match"], true);
        assert_eq!(png["matches"].as_array().unwrap().len(), 0);

        // 正则写错 ⇒ 400，不是 500
        let res = auth(
            c.get(format!("{base}/api/fs/search"))
                .query(&[("dir", &dirs), ("q", &"(".to_string()), ("regex", &"1".to_string())]),
        )
        .send()
        .await
        .unwrap();
        assert_eq!(res.status(), 400);

        // 没 token ⇒ 403
        let res = c
            .get(format!("{base}/api/fs/search"))
            .query(&[("dir", &dirs), ("q", &"world".to_string())])
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 403);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// 会话删除 / 清空两条路由的**端到端**测试：真起服务、真发请求、**真看磁盘**。
///
/// ⚠️ 为什么非要走 HTTP 而不是只测 `Status`：这条链有四段（鉴权 middleware / `can_forget` 门禁 /
///    `history` 清盘 / `Status` 摘内存），只测其中一段等于没测 —— 少接一段的典型表现就是
///    「点了没反应」，或者「列表里没了、重启又回来」。
#[cfg(test)]
mod runs_endpoint_tests {
    use super::*;

    /// 起一个只在 127.0.0.1 上的临时界面服务，`Status` 里带**一个连接**。
    async fn serve_with_conn(conn: &str) -> (String, String, Arc<Status>) {
        serve_with_conn_cfg(conn, std::env::temp_dir().join("projecty-delapi.toml")).await
    }

    /// 同上，但**读哪份配置由调用方定** —— `run_manual` 要从里面找连接和 `max_concurrent`。
    async fn serve_with_conn_cfg(
        conn: &str,
        config_path: std::path::PathBuf,
    ) -> (String, String, Arc<Status>) {
        let token = format!("tok-del-{}", std::process::id());
        let status = Arc::new(Status::new(&[conn.to_owned()]));
        let state = UiState {
            config_path,
            token: Arc::new(token.clone()),
            status: status.clone(),
            im: Arc::new(crate::im::ImState::default()),
            ingest_token: Arc::new("test-ingest".to_owned()),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("绑端口");
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router(state)).await;
        });
        (format!("http://{addr}"), token, status)
    }

    /// 造一条记录（`st` 决定它是「还在跑」还是「已结束」；都挂在会话 `t-1` 上）。
    /// `/api/threads` 的 `live` —— 左栏「执行中」转圈和 CLI 终端右上角那颗状态标**共用这一份**。
    ///
    /// 2026-10-23 用户报「任务右侧在跑、CLI 终端右上角却显示已停止」：终端那颗标原来读种子记录
    /// （`cliLast.run.status`）—— 重开终端接着聊的那条裸 PTY **不落 RunRecord**，种子记录永远
    /// 停在 `stopped`；左栏读的是 `running_thread_ids`。这条钉住「两处读同一个来源」。
    #[tokio::test]
    async fn threads_live_is_the_single_source_for_spinner_and_terminal_pill() {
        let conn = "会话状态e2e";
        let (base, token, status) = serve_with_conn(conn).await;
        let c = reqwest::Client::new();

        let with_thread = |id: &str, st: &str, tid: &str| {
            let mut r = rec(id, st);
            r.thread_id = tid.to_owned();
            r
        };
        // running 的轮不落盘（`start_run` 故意不写），idle / stopped 的是历史记录。
        // 两条还活着的会话都要有存活凭证 —— 只有记录不算「在跑」（重启残留的样子）。
        let _g_run = status.begin_run(conn, "a", Some("t-run"));
        status.start_run(conn, with_thread("a", "running", "t-run"));
        let _g_idle = status.begin_run(conn, "b", Some("t-idle"));
        status.finish_run(conn, with_thread("b", "idle", "t-idle"), out(None));
        status.finish_run(conn, with_thread("c", "stopped", "t-dead"), out(None));

        let res = c
            .get(format!("{base}/api/threads"))
            .query(&[("connection", conn)])
            .header("X-Projecty-Token", token.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
        let v: serde_json::Value = res.json().await.unwrap();
        let live = v.get("live").expect("必须带 live（界面两处都读它）");
        assert_eq!(live["t-run"], "running", "有 running 的轮 ⇒ 运行中");
        assert_eq!(live["t-idle"], "idle", "记录是 idle ⇒ 等你输入");
        assert!(
            live.get("t-dead").is_none(),
            "没有活进程的会话不进 live —— 界面据此回落到记录状态（已停止）"
        );
        assert!(
            v.get("running").is_none(),
            "旧的 running 数组已退役，别再发两份（两份就会漂）"
        );
    }

    /// 左栏那颗橙点的两段 HTTP 链路：`/api/threads` **带出** `unread`，
    /// 打开会话的 `POST /api/threads/read` 把它清掉。
    ///
    /// 盖标那一半在 `runner::tests` 里钉（`Status::finish_run` 是唯一盖标点）；这条钉的是
    /// 「界面拿得到、也清得掉」。⚠️ 群条目那份是**手拼**的 JSON（不是 `Thread` 整体序列化）
    /// ⇒ 不测就会静默漏字段，界面就永远画不出群会话的橙点。
    #[tokio::test]
    async fn threads_endpoint_carries_unread_and_read_clears_it() {
        let conn = "橙点e2e";
        let (base, token, _status) = serve_with_conn(conn).await;
        let c = reqwest::Client::new();
        crate::threads::ensure(conn, "t-dot", None, "你好", None).expect("建普通会话");
        crate::threads::ensure(conn, "im-dot", None, "群里派活", None).expect("建群会话");
        crate::threads::mark_unread(conn, "t-dot").expect("盖标 1");
        crate::threads::mark_unread(conn, "im-dot").expect("盖标 2");

        let res = c
            .get(format!("{base}/api/threads"))
            .query(&[("connection", conn)])
            .header("X-Projecty-Token", token.clone())
            .send()
            .await
            .unwrap();
        let v: serde_json::Value = res.json().await.unwrap();
        assert_eq!(v["items"][0]["unread"], true, "{v}");
        // 这份测试没有 IM 配置 ⇒ 那条 `im-` 会话按**孤儿**回来（左栏照样画它）。
        // 要验的是「群会话那两份手拼 JSON 都带上了标」—— `im_items` / `im_orphans`
        // 是同一个 `split_im_threads` 的两个分支，各拼各的，漏一个就静默没点。
        assert_eq!(v["im_orphans"][0]["unread"], true, "群会话条目也要带：{v}");

        let res = c
            .post(format!("{base}/api/threads/read"))
            .header("X-Projecty-Token", token.clone())
            .json(&serde_json::json!({ "connection": conn, "id": "t-dot" }))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
        assert_eq!(res.json::<serde_json::Value>().await.unwrap()["ok"], true);
        assert!(
            !crate::threads::find(conn, "t-dot").unwrap().unread,
            "读过之后盘上就得是未标"
        );

        let _ = crate::threads::remove(conn, "t-dot");
        let _ = crate::threads::remove(conn, "im-dot");
    }

    /// 这一轮的**原始输出**（真实链路里由 runner 递进来，落 `logs/<执行 id>.json`）。
    fn out(stdout: Option<&str>) -> crate::history::RunOutput {
        crate::history::RunOutput {
            stdout: stdout.map(str::to_owned),
            stderr: None,
        }
    }

    fn rec(id: &str, st: &str) -> crate::status::RunRecord {
        serde_json::from_str(&format!(
            r#"{{"id":"{id}","at":"2026-10-15T10:00:00+08:00","event_type":"manual.run","program":"claude","ok":true,"detail":"d","status":"{st}","thread_id":"t-1"}}"#
        ))
        .expect("测试记录必须能反序列化")
    }

    /// 并发闸满了 ⇒ 409，**且一条会话都不许落**。
    ///
    /// 2026-10-23 用户报「新建会话提示超出并发限制，左栏却多出一条空记录」——
    /// 根因就是 `threads::ensure` 排在并发闸**之前**（`ensure` 是真落库）。
    /// 这条测试锁住那个顺序：闸没过 ⇒ 一个字节都不许写进会话表。
    #[tokio::test]
    async fn concurrency_full_leaves_no_empty_thread() {
        let conn = "并发满e2e";
        let cfg_path =
            std::env::temp_dir().join(format!("projecty-runapi-{}.toml", std::process::id()));
        std::fs::write(
            &cfg_path,
            format!(
                "api_url = \"http://127.0.0.1:1\"\n\
                 [[connection]]\n\
                 name = \"{conn}\"\n\
                 api_key = \"k\"\n\
                 max_concurrent = 1\n"
            ),
        )
        .expect("写测试配置");
        let (base, token, status) = serve_with_conn_cfg(conn, cfg_path).await;

        // 闸先占满：limit=1 ⇒ 唯一那个许可攥在手里，后面这一发必然撞墙。
        let sem = status.semaphore_for(conn, 1);
        let _held = sem
            .clone()
            .try_acquire_owned()
            .expect("刚建的闸必须能拿到许可");

        let tid = "并发满留下的空会话";
        let res = reqwest::Client::new()
            .post(format!("{base}/api/run"))
            .header("X-Projecty-Token", token)
            .json(&serde_json::json!({
                "connection": conn,
                "prompt": "你好",
                "thread_id": tid,
            }))
            .send()
            .await
            .unwrap();
        let code = res.status();
        let body = res.text().await.unwrap_or_default();
        assert_eq!(code, 409, "满了要立刻回 409（不排队）：{body}");
        assert!(
            body.contains("并发已满"),
            "得是并发闸挡的，不是别的 409：{body}"
        );
        assert!(
            crate::threads::find(conn, tid).is_none(),
            "被闸挡下的这一轮**一条会话都不许落** —— 落了就是左栏那条空记录"
        );
    }

    #[tokio::test]
    async fn delete_and_clear_really_hit_the_disk_and_refuse_live_runs() {
        let conn = "删会话e2e";
        let (base, token, status) = serve_with_conn(conn).await;
        let c = reqwest::Client::new();
        let auth = |r: reqwest::RequestBuilder| r.header("X-Projecty-Token", token.clone());
        let del = |run_id: &str| serde_json::json!({ "connection": conn, "run_id": run_id });

        // 盘上先落两条「已结束」的；再起一条「还在跑」的（2026-11-24 起
        // `start_run` 也会落一条 running 行，供退出重启后对账成 interrupted）。
        status.finish_run(conn, rec("done1", "ok"), out(None));
        status.finish_run(conn, rec("done2", "ok"), out(None));
        let _live1 = status.begin_run(conn, "live1", None);
        status.start_run(conn, rec("live1", "running"));
        assert_eq!(crate::history::line_count(conn), 3, "运行中那条的起始行也在盘上");

        // ① 删一条已结束的 ⇒ 200，**盘上那一行真的没了**。
        let res = auth(c.post(format!("{base}/api/runs/delete")))
            .json(&del("done1"))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
        assert_eq!(crate::history::line_count(conn), 2, "done1 那行没了，done2 + live1 起始行还在");
        assert!(crate::history::find(conn, "done1").unwrap().is_none());

        // ② 删**还在跑的** ⇒ 409，且不许动它（顺手删掉 = 进程还在跑、界面却再也看不到它）。
        let res = auth(c.post(format!("{base}/api/runs/delete")))
            .json(&del("live1"))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 409, "还在跑的必须被拦住");
        assert!(
            status.run_detail(conn, "live1").is_some(),
            "拦住了就不该动它"
        );

        // ③ 删一条盘上没有的 ⇒ 404（不假装删成功）。
        let res = auth(c.post(format!("{base}/api/runs/delete")))
            .json(&del("根本没这条"))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 404);

        // ④ 不带 token ⇒ 403（跟别的接口同一个门槛）。
        let res = c
            .post(format!("{base}/api/runs/delete"))
            .json(&del("done2"))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 403);

        // ⑤ 清空 ⇒ `cleared` = 已结束的那条（`live1` 是活记录，归 `kept`），
        //    盘清空、活着的留住（它跑完会自己再落终版）。
        let v: serde_json::Value = auth(c.post(format!("{base}/api/runs/clear")))
            .json(&serde_json::json!({ "connection": conn }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(v["cleared"], 1, "清掉的是一条已结束的：{v}");
        assert_eq!(v["kept"], 1, "还在跑的那条留着：{v}");
        assert_eq!(crate::history::line_count(conn), 0, "盘清空");
        assert!(
            status.run_detail(conn, "live1").is_some(),
            "清空不许碰还活着的"
        );
    }

    /// 删整条会话时，**还在干活的那一轮**要拦住，而且一个字节都不许动。
    ///
    /// 2026-10-25 用户报：在跑着的会话点删除，弹「先停掉再删」；而且旧实现先 kill 终端、
    /// 再查 run —— 删除被拒了，终端却已经被杀。这条钉住「先查后动」。
    #[tokio::test]
    async fn deleting_a_running_thread_is_refused_without_touching_it() {
        let conn = "删运行会话e2e";
        let (base, token, status) = serve_with_conn(conn).await;
        let mut live = rec("live-thread-run", "running");
        live.thread_id = "t-live".to_owned();
        let _live = status.begin_run(conn, "live-thread-run", Some("t-live"));
        // 真在跑的会话：内存里有活记录 + 存活凭证，盘上只有那行 `running`（`start_run` 不落盘）。
        status.start_run(conn, live.clone());
        crate::history::append(conn, "t-live", &live).expect("落一行 running");

        let res = reqwest::Client::new()
            .post(format!("{base}/api/threads/delete"))
            .header("X-Projecty-Token", token)
            .json(&serde_json::json!({ "connection": conn, "id": "t-live" }))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 409, "执行中的会话不能删");
        let body = res.text().await.unwrap_or_default();
        assert!(
            body.contains("还在执行") && !body.contains("「■」"),
            "提示要说人话、别再指向不存在的按钮：{body}"
        );
        assert!(
            crate::history::find(conn, "live-thread-run")
                .unwrap()
                .is_some(),
            "拦住了就不该动盘上的历史"
        );
        assert!(
            status.run_detail(conn, "live-thread-run").is_some(),
            "拦住了也不该把内存里的活记录摘掉"
        );
    }

    /// 人确认「中断并删除」⇒ 先真的把执行停掉，等它收尾，再把会话连历史一起删。
    #[cfg(unix)]
    #[tokio::test]
    async fn force_delete_stops_the_run_then_removes_the_thread() {
        let conn = "强制删会话e2e";
        let (base, token, status) = serve_with_conn(conn).await;
        let (tid, rid) = ("t-force", "force-run");
        // 存活凭证先建：删会话链路靠它认「这条真的在跑」，没有凭证就当重启残留放行。
        let mut live = status.begin_run(conn, rid, Some(tid));
        let mut running = rec(rid, "running");
        running.thread_id = tid.to_owned();
        // 删会话要根据历史行判断有没有可删的执行记录；测试里直接落一条。
        crate::history::append(conn, tid, &running).expect("落一条运行记录");
        status.start_run(conn, running);
        let session = status
            .pty
            .spawn(
                rid,
                "sh",
                &["-c".to_owned(), "sleep 30".to_owned()],
                None,
                &[],
                80,
                24,
            )
            .expect("起一个能停的进程");
        live.attach_pid(session.pid());

        // 模拟 runner 收尾：进程退出 ⇒ 清 PTY/存活凭证 ⇒ 写终态行。
        let st = status.clone();
        let (c2, r2, t2) = (conn.to_owned(), rid.to_owned(), tid.to_owned());
        tokio::spawn(async move {
            let mut ex = session.exit_watch();
            let _ = ex.changed().await;
            live.end();
            st.pty.remove(&r2);
            let mut done = rec(&r2, "stopped");
            done.thread_id = t2.clone();
            st.finish_run(&c2, done, out(None));
        });

        let res = reqwest::Client::new()
            .post(format!("{base}/api/threads/delete"))
            .header("X-Projecty-Token", token)
            .json(&serde_json::json!({ "connection": conn, "id": tid, "force": true }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            res.status(),
            200,
            "确认中断后应该能删：{}",
            res.text().await.unwrap_or_default()
        );
        assert!(
            crate::history::find(conn, rid).unwrap().is_none(),
            "历史要一起清掉"
        );
        assert!(
            status.run_detail(conn, rid).is_none(),
            "内存里的记录也要摘掉"
        );
    }

    /// 删定时任务时它那条专属会话**正在跑**：先停、等收尾，再连会话和历史一起删。
    ///
    /// 2026-11-14 用户报：任务运行时删掉，会话没了、中栏还停在「正在思考」，底部还
    /// 冒出一个不该有的输入框。根因是这条删除链路只清了会话 / 记录，没管还在跑的那一轮
    /// —— 后台继续烧模型调用，收尾时还会把终态行追加回已删掉的历史文件。
    #[cfg(unix)]
    #[tokio::test]
    async fn deleting_a_running_schedule_stops_its_run_then_removes_the_thread() {
        let conn = "删运行任务e2e";
        let (base, token, status) = serve_with_conn(conn).await;
        let job = crate::schedules::create(crate::schedules::NewJob {
            title: "删除运行时任务".to_owned(),
            prompt: "随便干点什么".to_owned(),
            connection: conn.to_owned(),
            workdir: None,
            access: None,
            cloud_access: None,
            provider: None,
            model: None,
            client: None,
            origin: None,
            when: crate::schedules::When {
                kind: crate::schedules::Kind::Daily,
                at: "09:00".to_owned(),
                days: Vec::new(),
                day_of_month: 0,
                every_minutes: 0,
            },
            weekdays_only: false,
        })
        .expect("建任务");
        let (tid, rid) = (job.thread_id.clone(), "job-live-run");

        // 一条真在跑的轮次：内存活记录 + 存活凭证 + 一个能停的子进程。
        let mut live = status.begin_run(conn, rid, Some(&tid));
        let mut running = rec(rid, "running");
        running.thread_id = tid.clone();
        // 删任务同样按历史行判断有没有可删的执行记录。
        crate::history::append(conn, &tid, &running).expect("落一条运行记录");
        status.start_run(conn, running);
        let session = status
            .pty
            .spawn(
                rid,
                "sh",
                &["-c".to_owned(), "sleep 30".to_owned()],
                None,
                &[],
                80,
                24,
            )
            .expect("起一个能停的进程");
        live.attach_pid(session.pid());

        // 模拟 runner 收尾：进程退出 ⇒ 清 PTY/存活凭证 ⇒ 写终态行。
        let st = status.clone();
        let (c2, r2, t2) = (conn.to_owned(), rid.to_owned(), tid.clone());
        tokio::spawn(async move {
            let mut ex = session.exit_watch();
            let _ = ex.changed().await;
            live.end();
            st.pty.remove(&r2);
            let mut done = rec(&r2, "stopped");
            done.thread_id = t2.clone();
            st.finish_run(&c2, done, out(None));
        });

        let res = reqwest::Client::new()
            .post(format!("{base}/api/schedules/delete"))
            .header("X-Projecty-Token", token)
            .json(&serde_json::json!({ "id": job.id }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            res.status(),
            200,
            "任务删得掉：{}",
            res.text().await.unwrap_or_default()
        );
        assert!(crate::schedules::get(&job.id).is_none(), "任务本身要没了");
        assert!(
            crate::history::runs_of_thread(conn, &tid)
                .unwrap()
                .is_empty(),
            "专属会话的历史要一起清掉"
        );
        assert!(
            crate::threads::find(conn, &tid).is_none(),
            "专属会话的元信息也要没了"
        );
        assert!(
            status.run_detail(conn, rid).is_none(),
            "还在跑的那一轮要从内存里摘掉"
        );
    }

    /// 端到端（走真 HTTP）：`GET /api/runs?thread=1` **只回同一条会话的轮次**。
    /// 2026-10-20 用户报「新开的会话，发消息却把另外对话的历史弄过来了」——
    /// 界面中栏读的就是这个字段，串会话 = `thread` 里混进了别的 `thread_id`。
    #[tokio::test]
    async fn run_detail_thread_never_mixes_two_threads() {
        // ⚠️ 连接名用**纯 ASCII**：它要拼进 query 里，别让中文编码掺和进来。
        let conn = "e2e-thread-mix";
        // 界面那条进度（`context`）的两个数各只有一个来源：`max` = 配置里用户填的窗口，
        // `used` = 模型报回来的单次请求用量 ⇒ 这份测试配置就是「填了」的样子。
        // 没填 ⇒ `context` 是 `null`（进度条不画），但那一页的轮次照样要能打开。
        let cfg_path = std::env::temp_dir().join("projecty-threadmix.toml");
        std::fs::write(
            &cfg_path,
            r#"[assistant]
active_provider = "test"
active_model = "test-model"

[assistant.keys.test]
api_key = "sk-test"

[assistant.keys.test.model_contexts]
test-model = 200000
"#,
        )
        .expect("写测试配置");
        let (base, token, status) = serve_with_conn_cfg(conn, cfg_path).await;
        let c = reqwest::Client::new();
        // `peak` = 那一轮模型报回来的「这次请求吃了多少输入 token」。A 的最新一轮故意
        // 比 B 的**更新也更大**：一旦占用串了会话，下面的断言立刻变成 90K。
        let mk = |id: &str, at: &str, tid: &str, said: &str, peak: u64| {
            let tail = if peak > 0 {
                format!(r#","peak_input_tokens":{peak}"#)
            } else {
                String::new()
            };
            let mut r: crate::status::RunRecord = serde_json::from_str(&format!(
                r#"{{"id":"{id}","at":"{at}","event_type":"manual.run","program":"Projecty Agent","ok":true,"detail":"d","status":"ok","builtin":true,"thread_id":"{tid}","prompt":"{said}"{tail}}}"#
            ))
            .expect("测试记录必须能反序列化");
            r.reply = Some(format!("答 {id}"));
            r
        };
        status.finish_run(
            conn,
            mk("a1", "2026-10-20T09:00:00+08:00", "A", "A 的第一句", 20_000),
            out(None),
        );
        status.finish_run(
            conn,
            mk("b1", "2026-10-20T09:01:00+08:00", "B", "B 的第一句", 30_000),
            out(None),
        );
        status.finish_run(
            conn,
            mk("a2", "2026-10-20T09:05:00+08:00", "A", "A 的第二句", 90_000),
            out(None),
        );
        status.finish_run(
            conn,
            mk("b2", "2026-10-20T09:04:00+08:00", "B", "B 的第二句", 48_000),
            out(None),
        );

        let v: serde_json::Value = c
            .get(format!(
                "{base}/api/runs?connection={conn}&run_id=b2&thread=1&turns=8"
            ))
            .header("X-Projecty-Token", token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let ids: Vec<&str> = v["thread"]
            .as_array()
            .expect("thread 必须是数组")
            .iter()
            // `ThreadTurn` 是 `{run, lines}` —— run 本身又被 flatten 进 `/api/runs` 的根，
            // 但数组里每一项还是带 `run` 那一层的。
            .map(|t| t["run"]["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            ["b1", "b2"],
            "打开 B 只能看到 B 的两轮，A 的不能混进来：{v}"
        );
        assert_eq!(
            v["context"]["used"].as_u64(),
            Some(48_000),
            "进度条上的数是模型报的那次请求（B 自己的），不是估的、也不许是 A 的：{v}"
        );
        assert_eq!(
            v["context"]["max"].as_u64(),
            Some(200_000),
            "窗口只认配置里用户填的那一个：{v}"
        );
    }

    /// 端到端：`GET /api/runs/output` 单独回**原始输出全文**，而 `/api/runs` 的轮次载荷
    /// 里没有它 —— 界面平铺几十轮不该背着几百 KB ANSI，只有已结束那一轮的终端回放才取。
    #[tokio::test]
    async fn run_output_is_fetched_on_demand_not_carried_by_the_turn() {
        let conn = "e2e-run-output";
        let (base, token, status) = serve_with_conn(conn).await;
        let c = reqwest::Client::new();
        let mut r = rec("ro-e2e", "ok");
        r.reply = Some("这一轮说了这句".to_owned());
        status.finish_run(conn, r, out(Some("\x1b[2J终端里的原文")));

        let v: serde_json::Value = c
            .get(format!("{base}/api/runs/output"))
            .query(&[("run_id", "ro-e2e")])
            .header("X-Projecty-Token", &token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            v["stdout"].as_str(),
            Some("\x1b[2J终端里的原文"),
            "回放要拿到原文本身（含 ANSI），不是拼好的正文：{v}"
        );
        assert!(
            v.get("stderr").is_none(),
            "没有的那一格干脆不发，别给界面一份 `null` 让它猜：{v}"
        );

        let d: serde_json::Value = c
            .get(format!("{base}/api/runs"))
            .query(&[("connection", conn), ("run_id", "ro-e2e")])
            .header("X-Projecty-Token", &token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            d["reply"].as_str(),
            Some("这一轮说了这句"),
            "轮次行带的是拼好的正文（拼上文靠它，不用再去解析原文）"
        );
        assert!(
            d.get("stdout").is_none() && d.get("stderr").is_none(),
            "轮次载荷不许再带原文：{d}"
        );

        // 没有输出文件的执行（一个字都没吐）⇒ 200 + 空对象，不是 404。
        let none: serde_json::Value = c
            .get(format!("{base}/api/runs/output"))
            .query(&[("run_id", "ro-e2e-没有")])
            .header("X-Projecty-Token", &token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(
            none.get("stdout").is_none(),
            "查不到原文就是「这一轮没有输出」，界面据此显示空终端、不该弹错误：{none}"
        );
    }

    /// 端到端：`GET /api/runs/subagent` 回的是**按派活归好堆**的步骤（右侧那一栏直接渲染它）。
    /// 没派过子代理 ⇒ 空数组，不是 404 —— 那是事实，不是错误。
    #[tokio::test]
    async fn subagent_steps_come_back_grouped_by_dispatch() {
        let (base, token, _status) = serve_with_conn("e2e-subagent").await;
        let c = reqwest::Client::new();
        let step = |id: &str, kind: &str, text: &str| crate::history::SubStep {
            id: id.to_owned(),
            task: "找登录接口在哪".to_owned(),
            kind: kind.to_owned(),
            text: text.to_owned(),
        };
        crate::history::append_sub_step("sa-e2e", &step("sub-1", "task", "找登录接口在哪")).unwrap();
        crate::history::append_sub_step("sa-e2e", &step("sub-1", "tool", "grep login src/")).unwrap();
        crate::history::append_sub_step("sa-e2e", &step("sub-2", "task", "看有哪些路由")).unwrap();

        let v: serde_json::Value = c
            .get(format!("{base}/api/runs/subagent"))
            .query(&[("run_id", "sa-e2e")])
            .header("X-Projecty-Token", &token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(v.as_array().unwrap().len(), 2, "派了两次 = 两堆：{v}");
        assert_eq!(v[0]["id"], "sub-1");
        assert_eq!(
            v[0]["steps"].as_array().unwrap().len(),
            2,
            "同一堆里按写下的顺序，界面上就是从上往下读：{v}"
        );
        assert_eq!(v[1]["id"], "sub-2");

        let none: serde_json::Value = c
            .get(format!("{base}/api/runs/subagent"))
            .query(&[("run_id", "sa-e2e-没有")])
            .header("X-Projecty-Token", &token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(none.as_array().unwrap().len(), 0, "没派过就是空：{none}");
    }
}

/// 端到端（真 HTTP）：`POST /api/mcp/plan` 的预演能拿到「改哪个文件 / 路径出处 / 写入片段」。
///
/// ⚠️ 只读断言：**不写任何文件**，也不假设用户本机那个配置文件长什么样
/// （只要求 `path` 是绝对路径、片段里有 `projecty`、出处不是空话）。
#[cfg(test)]
mod mcp_plan_tests {
    use super::*;

    #[tokio::test]
    async fn mcp_plan_previews_the_target_file_without_writing() {
        let token = format!("tok-plan-{}", std::process::id());
        let state = UiState {
            config_path: std::env::temp_dir().join("projecty-planapi.toml"),
            token: Arc::new(token.clone()),
            status: Arc::new(Status::new(&[])),
            im: Arc::new(crate::im::ImState::default()),
            ingest_token: Arc::new("test-ingest".to_owned()),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("绑端口");
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router(state)).await;
        });

        let res = reqwest::Client::new()
            .post(format!("http://{addr}/api/mcp/plan"))
            .header("X-Projecty-Token", token.clone())
            .json(&serde_json::json!({
                "client": "cursor",
                "api_url": "http://localhost:8080",
                "api_key": "k-demo",
                "mcp_path": "/home/x/.projecty/bin/projecty-mcp"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
        let v: serde_json::Value = res.json().await.unwrap();
        let path = v["path"].as_str().expect("要有目标路径");
        assert!(path.starts_with('/'), "必须是绝对路径：{path}");
        assert!(
            path.ends_with(".cursor/mcp.json"),
            "Cursor 的配置位置：{path}"
        );
        assert!(
            !v["source"].as_str().unwrap_or("").is_empty(),
            "要带路径出处"
        );
        // 身份不落盘（docs/39）：预演里没有任何 key / 片段，也不许回显 k-demo。
        assert_eq!(v["snippet"].as_str().unwrap_or(""), "", "不该再产生配置片段");
        assert!(!v.to_string().contains("k-demo"), "预演响应绝不能带 API Key：{v}");
        assert!(v["configured"].as_bool().unwrap_or(false), "工具动态注入 ⇒ 视为已接入");

        // 内置客户端没有「接入」这一步 ⇒ 400，别让界面以为能写
        let bad = reqwest::Client::new()
            .post(format!("http://{addr}/api/mcp/plan"))
            .header("X-Projecty-Token", token.clone())
            .json(&serde_json::json!({ "client": "assistant", "api_url": "http://h", "api_key": "k" }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad.status(), 400, "内置不该有接入");
    }
}

/// 端到端：`GET /api/my-tasks` 代理后端 `scope=assignee`（桩后端 + 桩界面服务）。
#[cfg(test)]
mod my_tasks_tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex as StdMutex;

    /// 起一个**桩后端**：只认 `/api/v1/tasks`，把收到的 query 记下来，回一条假任务。
    /// 返回 (桩地址, 桩上记到的 query)。
    async fn serve_stub() -> (String, Arc<StdMutex<String>>) {
        let seen = Arc::new(StdMutex::new(String::new()));
        let seen2 = seen.clone();
        let app = axum::Router::new().route(
            "/api/v1/tasks",
            get(
                move |axum::extract::Query(q): axum::extract::Query<HashMap<String, String>>| {
                    let seen = seen2.clone();
                    async move {
                        // 追加不覆盖:有的接口（如 /api/briefing）三路并发,只记最后一次会把别的路冲掉。
                        *seen.lock().unwrap() += &format!("{q:?}\n");
                        Json(serde_json::json!({
                            "data": {
                                "items": [{
                                    "task_key": "PROJ-1", "title": "修登录页",
                                    "project_name": "Projecty", "status_name": "进行中",
                                    "status_category": "active", "priority": "high",
                                    "due_at": null, "blocked_by_open_count": 0
                                }],
                                "page": 1, "page_size": 50, "has_more": false, "total": 1
                            }
                        }))
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("绑桩端口");
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), seen)
    }

    /// 起界面服务，配置指向桩后端、带**一条**连接。
    async fn serve_ui(stub: &str, tag: &str) -> (String, String) {
        let cfg_path = std::env::temp_dir().join(format!(
            "projecty-mytasks-{tag}-{}.toml",
            std::process::id()
        ));
        std::fs::write(
            &cfg_path,
            format!(
                "api_url = \"{stub}\"\n\n[[connection]]\nname = \"任务连接\"\napi_key = \"k\"\nclient = \"codex\"\nworkdir = \"/tmp\"\n"
            ),
        )
        .expect("写临时配置");
        let token = format!("tok-mytasks-{}", std::process::id());
        let state = UiState {
            config_path: cfg_path,
            token: Arc::new(token.clone()),
            status: Arc::new(Status::new(&["任务连接".to_owned()])),
            im: Arc::new(crate::im::ImState::default()),
            ingest_token: Arc::new("test-ingest".to_owned()),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("绑界面端口");
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router(state)).await;
        });
        (format!("http://{addr}"), token)
    }

    /// 端到端：scope=assignee 透传到后端、items 原样回给界面、token 门槛照旧。
    #[tokio::test]
    async fn my_tasks_proxies_assignee_scope_and_passes_items_through() {
        let (stub, seen) = serve_stub().await;
        let (base, token) = serve_ui(&stub, "ok").await;
        let c = reqwest::Client::new();

        let v: serde_json::Value = c
            .get(format!("{base}/api/my-tasks"))
            .header("X-Projecty-Token", &token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let items = v["data"]["items"].as_array().expect("items 要在");
        assert_eq!(items.len(), 1, "{v}");
        assert_eq!(items[0]["task_key"], "PROJ-1");
        assert_eq!(items[0]["project_name"], "Projecty");

        let q = seen.lock().unwrap().clone();
        assert!(q.contains("assignee"), "scope=assignee 必须透传：{q}");

        // 「我评审的」tab 原样透传；不认识的 scope 回落到 assignee（界面只传四个合法值）。
        let _: serde_json::Value = c
            .get(format!("{base}/api/my-tasks?scope=reviewer"))
            .header("X-Projecty-Token", &token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(
            seen.lock().unwrap().contains("reviewer"),
            "scope=reviewer 必须透传"
        );
        let _: serde_json::Value = c
            .get(format!("{base}/api/my-tasks?scope=bogus"))
            .header("X-Projecty-Token", &token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(
            seen.lock().unwrap().contains("assignee"),
            "非法 scope 回落到 assignee"
        );

        // 不带 token ⇒ 403（跟别的接口同一个门槛）
        let res = c.get(format!("{base}/api/my-tasks")).send().await.unwrap();
        assert_eq!(res.status(), 403);
    }

    /// 没有连接 ⇒ 不假装成功：`{ok:false}` + 人话（界面托盘显示「拉不到任务 + 重试」）。
    #[tokio::test]
    async fn my_tasks_without_connection_says_so_instead_of_lying() {
        let cfg_path = std::env::temp_dir().join(format!(
            "projecty-mytasks-empty-{}.toml",
            std::process::id()
        ));
        std::fs::write(&cfg_path, "api_url = \"http://127.0.0.1:1\"\n").expect("写空配置");
        let token = format!("tok-mytasks-empty-{}", std::process::id());
        let state = UiState {
            config_path: cfg_path,
            token: Arc::new(token.clone()),
            status: Arc::new(Status::new(&[])),
            im: Arc::new(crate::im::ImState::default()),
            ingest_token: Arc::new("test-ingest".to_owned()),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("绑端口");
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router(state)).await;
        });
        let v: serde_json::Value = reqwest::Client::new()
            .get(format!("http://{addr}/api/my-tasks"))
            .header("X-Projecty-Token", &token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(v["ok"], false, "{v}");
        assert!(
            v["error"].as_str().unwrap_or("").contains("还没有连接Projecty"),
            "错误要说是没有连接：{v}"
        );
    }

    /// 快报纯函数：单条逾期 → 一句话一张卡；多条 → 汇总句 + key 列表。
    #[test]
    fn briefing_cards_overdue_single_and_plural() {
        let t = |key: &str, title: &str| BriefTask {
            task_key: key.to_owned(),
            title: title.to_owned(),
            status_category: Some("active".to_owned()),
            due_at: None,
        };
        let one = briefing_cards(&[t("PROJ-1", "修登录页")], &[], &[], None);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].kind, "overdue");
        assert_eq!(one[0].title, "PROJ-1 修登录页 已逾期");
        assert!(one[0].prompt.contains("PROJ-1"), "prompt 要带上任务键：{}", one[0].prompt);

        let many =
            briefing_cards(&[t("PROJ-1", "a"), t("PROJ-2", "b"), t("PROJ-3", "c")], &[], &[], None);
        assert_eq!(many[0].title, "有 3 条任务已逾期");
        assert!(many[0].sub.contains("PROJ-1") && many[0].sub.contains("PROJ-3"), "{}", many[0].sub);
    }

    /// 快报纯函数：到期卡分「今天 / 未来 7 天」两句话；评审只认 status_category=review。
    #[test]
    fn briefing_cards_due_today_and_review_filter() {
        // 固定「今天上午 10 点」，不用 now + 2h：now + 2h 在 22 点后跑会跨过午夜，
        // 日历日变成明天，「今天」的断言就翻车（2026-11-14 22:37 真实踩中）。
        // 判断只看日历日不看先后，所以哪怕现在已过 10 点，照样算「今天」。
        let due_at = chrono::Local::now()
            .date_naive()
            .and_hms_opt(10, 0, 0)
            .unwrap()
            .and_local_timezone(chrono::Local)
            .single()
            .unwrap();
        let due = BriefTask {
            task_key: "PROJ-7".to_owned(),
            title: "出验收报告".to_owned(),
            status_category: Some("active".to_owned()),
            due_at: Some(due_at.with_timezone(&chrono::Utc)),
        };
        let cards = briefing_cards(&[], &[due.clone()], &[], None);
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].kind, "due");
        assert!(cards[0].title.contains("今天"), "{}", cards[0].title);

        // 未来 7 天（due_at 在 5 天后）⇒ 单条用「快到期了」；多条才出「未来 7 天」汇总句
        let later = BriefTask { due_at: Some(chrono::Utc::now() + chrono::Duration::days(5)), ..due };
        let cards = briefing_cards(&[], &[later.clone()], &[], None);
        assert!(cards[0].title.contains("快到期了"), "{}", cards[0].title);
        let later2 =
            BriefTask { task_key: "PROJ-12".to_owned(), ..later.clone() };
        let cards = briefing_cards(&[], &[later, later2], &[], None);
        assert!(cards[0].title.contains("未来 7 天"), "{}", cards[0].title);

        // review 列表里混着 active ⇒ 只数 review 的
        let rev = BriefTask {
            task_key: "PROJ-9".to_owned(),
            title: "r".to_owned(),
            status_category: Some("review".to_owned()),
            due_at: None,
        };
        let active = BriefTask {
            task_key: "PROJ-8".to_owned(),
            title: "a".to_owned(),
            status_category: Some("active".to_owned()),
            due_at: None,
        };
        let cards = briefing_cards(&[], &[], &[rev, active], None);
        assert_eq!(cards.len(), 1, "active 不该混进评审卡");
        assert_eq!(cards[0].title, "1 条任务等你评审");
    }

    /// 快报纯函数：全空 = 空数组（前端退化成通用引导，不开天窗）；最多 3 张。
    #[test]
    fn briefing_cards_empty_and_cap() {
        assert!(briefing_cards(&[], &[], &[], None).is_empty());
        let t = |key: &str| BriefTask {
            task_key: key.to_owned(),
            title: "x".to_owned(),
            status_category: Some("review".to_owned()),
            due_at: None,
        };
        let review: Vec<BriefTask> = (0..5).map(|i| t(&format!("R-{i}"))).collect();
        // 逾期 1 张 + 评审 1 张 + 失败任务 1 张 = 3 张封顶
        let cards = briefing_cards(&[t("PROJ-1")], &[], &review, Some(("巡检", "连接超时")));
        assert_eq!(cards.len(), 3, "最多 3 张：{:?}", cards.iter().map(|c| &c.kind).collect::<Vec<_>>());
        assert_eq!(cards[2].kind, "job_failed");
    }

    /// 情境卡**只带线索，不派活**：prompt 里不许出现方向选择、方案建议、动作指令。
    /// 这是空会话引导的产品定位（替用户决定这一轮做什么就越界），与 agent 每轮何时
    /// 调用 `ask_user` 无关 —— 那条判据只在 `prompts.rs`。
    #[test]
    fn briefing_prompts_are_fact_lookups_only() {
        let t = |key: &str, cat: &str| BriefTask {
            task_key: key.to_owned(),
            title: "修登录页".to_owned(),
            status_category: Some(cat.to_owned()),
            due_at: Some(chrono::Utc::now() + chrono::Duration::days(2)),
        };
        let all = briefing_cards(
            &[t("PROJ-1", "active"), t("PROJ-2", "active")],
            &[t("PROJ-3", "active"), t("PROJ-4", "active")],
            &[t("PROJ-5", "review")],
            Some(("巡检", "连接超时")),
        );
        assert_eq!(all.len(), 3, "封顶 3 张：{all:?}");
        let banned = [
            "下一步", "怎么推", "要不要", "决定", "建议", "优先级", "推期", "修好", "重跑",
            "值不值得", "帮我", "卡在哪", "帮我做",
        ];
        for card in &all {
            for w in banned {
                assert!(
                    !card.prompt.contains(w),
                    "{} 卡的 prompt 夹带了派活/选方向「{w}」：{}",
                    card.kind,
                    card.prompt
                );
            }
            assert!(!card.prompt.is_empty());
        }
    }

    /// 端到端：`GET /api/briefing` 三路并发,桩后端同一份任务 ⇒ 逾期卡出、评审/到期卡退化,
    /// 且三条 scope/过滤参数都真的发出去了。
    #[tokio::test]
    async fn briefing_smoke_overdue_card_and_params() {
        let (stub, seen) = serve_stub().await;
        let (base, token) = serve_ui(&stub, "briefing").await;
        let c = reqwest::Client::new();

        let v: serde_json::Value = c
            .get(format!("{base}/api/briefing"))
            .header("X-Projecty-Token", &token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(v["ok"], true, "{v}");
        let cards = v["data"]["cards"].as_array().expect("cards 要在");
        assert_eq!(cards.len(), 1, "桩只回 active+due_at=null ⇒ 只有逾期卡：{v}");
        assert_eq!(cards[0]["kind"], "overdue");
        assert!(
            cards[0]["prompt"].as_str().unwrap_or("").contains("PROJ-1"),
            "prompt 带任务键：{v}"
        );

        let q = seen.lock().unwrap().clone();
        assert!(q.contains("overdue"), "三路里必须有 overdue 过滤：{q}");
    }

    /// 本机上报口：start/end 按 id 合并成一条；没有轮次起点时用第一条事件兜底；
    /// 专用 token 不对一律 403（界面 token 不该能写进来）。
    #[tokio::test]
    async fn mcp_ingest_merges_start_end_and_guards_token() {
        let state = UiState {
            config_path: std::env::temp_dir().join("projecty-ingest-test.toml"),
            token: Arc::new("ui-token".to_owned()),
            status: Arc::new(Status::new(&[])),
            im: Arc::new(crate::im::ImState::default()),
            ingest_token: Arc::new("ingest-secret".to_owned()),
        };
        let mut headers = HeaderMap::new();
        headers.insert("X-Projecty-Ingest", "ingest-secret".parse().unwrap());

        let start = McpEventReq {
            id: "call-1".to_owned(),
            phase: "start".to_owned(),
            tool: "search_tasks".to_owned(),
            args: Some(r#"{"query":"排期"}"#.to_owned()),
            at: Some("2026-10-25T00:00:00+00:00".to_owned()),
            is_error: None,
            result: None,
            error: None,
            duration_ms: None,
            connection: Some("conn-a".to_owned()),
            thread_id: Some("thread-a".to_owned()),
            term: None,
            pid: None,
        };
        assert!(
            mcp_events(State(state.clone()), headers.clone(), Json(start))
                .await
                .is_ok()
        );
        let running = state.status.tool_events("conn-a");
        assert_eq!(running.len(), 1);
        assert!(running[0].finished_at.is_none(), "start 后不该算结束");
        assert_eq!(
            state
                .status
                .turn_started_at("thread-a")
                .as_deref()
                .map(|s| chrono::DateTime::parse_from_rfc3339(s).unwrap()),
            Some(chrono::DateTime::parse_from_rfc3339("2026-10-25T00:00:00+00:00").unwrap()),
            "第一条事件要兜底成这一轮的起点（时区归一化，时刻不变）"
        );

        let end = McpEventReq {
            id: "call-1".to_owned(),
            phase: "end".to_owned(),
            tool: "search_tasks".to_owned(),
            args: None,
            at: Some("2026-10-25T00:00:02+00:00".to_owned()),
            is_error: Some(false),
            result: Some("3 条任务".to_owned()),
            error: None,
            duration_ms: Some(2000),
            connection: Some("conn-a".to_owned()),
            thread_id: Some("thread-a".to_owned()),
            term: None,
            pid: None,
        };
        assert!(
            mcp_events(State(state.clone()), headers, Json(end))
                .await
                .is_ok()
        );
        let done = state.status.tool_events("conn-a");
        assert_eq!(done.len(), 1, "同一个 id 必须合并,不能叠成两条");
        assert_eq!(done[0].result.as_deref(), Some("3 条任务"));
        assert_eq!(done[0].duration_ms, Some(2000));

        // 界面 token 不认 -> 403
        let mut wrong = HeaderMap::new();
        wrong.insert("X-Projecty-Token", "ui-token".parse().unwrap());
        let reject = McpEventReq {
            id: "call-2".to_owned(),
            phase: "start".to_owned(),
            tool: "get_task".to_owned(),
            args: None,
            at: None,
            is_error: None,
            result: None,
            error: None,
            duration_ms: None,
            connection: Some("conn-a".to_owned()),
            thread_id: None,
            term: None,
            pid: None,
        };
        let err = mcp_events(State(state), wrong, Json(reject))
            .await
            .expect_err("没有 ingest token 必须拒绝");
        assert_eq!(err.status(), StatusCode::FORBIDDEN);
    }
}

#[cfg(test)]
mod wiki_proxy_tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex as StdMutex;

    /// 桩后端：认四条 wiki 路径，把各自收到的 query / path 记进一行日志，
    /// 统一回 `{data:[...]}`（home 回九分组对象）。返回 (桩地址, 日志)。
    async fn serve_stub() -> (String, Arc<StdMutex<String>>) {
        let seen = Arc::new(StdMutex::new(String::new()));
        let s_list = seen.clone();
        let s_search = seen.clone();
        let s_content = seen.clone();
        let s_file = seen.clone();
        let app = axum::Router::new()
            .route(
                "/api/v1/wikis",
                get(move |axum::extract::Query(q): axum::extract::Query<HashMap<String, String>>| {
                    let seen = s_list.clone();
                    async move {
                        *seen.lock().unwrap() += &format!("list {q:?}\n");
                        Json(serde_json::json!({"data": [{"id":"w1","title":"列表文档"}]}))
                    }
                }),
            )
            .route(
                "/api/v1/wikis/home",
                get(|| async { Json(serde_json::json!({"data": {"recent": [], "created": []}})) }),
            )
            .route(
                "/api/v1/wikis/search",
                get(move |axum::extract::Query(q): axum::extract::Query<HashMap<String, String>>| {
                    let seen = s_search.clone();
                    async move {
                        *seen.lock().unwrap() += &format!("search {q:?}\n");
                        Json(serde_json::json!({"data": [{"id":"w2","title":"命中文档"}]}))
                    }
                }),
            )
            .route(
                "/api/v1/wikis/{id}/content",
                get(move |axum::extract::Path(id): axum::extract::Path<String>| {
                    let seen = s_content.clone();
                    async move {
                        *seen.lock().unwrap() += &format!("content {id}\n");
                        Json(serde_json::json!({"data": {"wiki_id": id, "content": "# 正文"}}))
                    }
                }),
            )
            .route(
                "/api/v1/wiki/files/{id}/content",
                get(move |axum::extract::Path(id): axum::extract::Path<String>| {
                    let seen = s_file.clone();
                    async move {
                        *seen.lock().unwrap() += &format!("file {id}\n");
                        ([(header::CONTENT_TYPE, "text/plain")], "hello attachment".to_owned())
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("绑桩端口");
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), seen)
    }

    async fn serve_ui(stub: &str, tag: &str) -> (String, String) {
        let cfg_path = std::env::temp_dir().join(format!(
            "projecty-wiki-{tag}-{}.toml",
            std::process::id()
        ));
        std::fs::write(
            &cfg_path,
            format!(
                "api_url = \"{stub}\"\n\n[[connection]]\nname = \"知识连接\"\napi_key = \"k\"\nclient = \"codex\"\nworkdir = \"/tmp\"\n"
            ),
        )
        .expect("写临时配置");
        let token = format!("tok-wiki-{}", std::process::id());
        let state = UiState {
            config_path: cfg_path,
            token: Arc::new(token.clone()),
            status: Arc::new(Status::new(&["知识连接".to_owned()])),
            im: Arc::new(crate::im::ImState::default()),
            ingest_token: Arc::new("test-ingest".to_owned()),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("绑界面端口");
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router(state)).await;
        });
        (format!("http://{addr}"), token)
    }

    #[tokio::test]
    async fn wiki_list_passes_scope_and_falls_back_on_bad_scope() {
        let (stub, seen) = serve_stub().await;
        let (base, token) = serve_ui(&stub, "list").await;
        let c = reqwest::Client::new();

        let v: serde_json::Value = c
            .get(format!("{base}/api/wikis?scope=global"))
            .header("X-Projecty-Token", &token)
            .send().await.unwrap().json().await.unwrap();
        assert_eq!(v["data"][0]["title"], "列表文档", "{v}");
        let log = seen.lock().unwrap().clone();
        assert!(log.contains("\"scope\": \"global\""), "{log}");

        let v: serde_json::Value = c
            .get(format!("{base}/api/wikis?scope=bogus"))
            .header("X-Projecty-Token", &token)
            .send().await.unwrap().json().await.unwrap();
        assert_eq!(v["ok"], true, "{v}");
        let log = seen.lock().unwrap().clone();
        assert!(log.contains("\"scope\": \"project\""), "{log}");
    }

    #[tokio::test]
    async fn wiki_search_renames_q_to_keyword_and_content_uses_path() {
        let (stub, seen) = serve_stub().await;
        let (base, token) = serve_ui(&stub, "search").await;
        let c = reqwest::Client::new();

        let v: serde_json::Value = c
            .get(format!("{base}/api/wikis/search?q=%E6%8E%A5%E5%85%A5"))
            .header("X-Projecty-Token", &token)
            .send().await.unwrap().json().await.unwrap();
        assert_eq!(v["data"][0]["title"], "命中文档", "{v}");
        let log = seen.lock().unwrap().clone();
        assert!(log.contains("\"keyword\""), "后端要的是 keyword：{log}");
        assert!(log.contains("接入"), "中文要解码：{log}");
        assert!(!log.contains("\"q\""), "不该把 q 透传：{log}");

        let v: serde_json::Value = c
            .get(format!("{base}/api/wikis/abc-123/content"))
            .header("X-Projecty-Token", &token)
            .send().await.unwrap().json().await.unwrap();
        assert_eq!(v["data"]["content"], "# 正文", "{v}");
        assert!(seen.lock().unwrap().contains("content abc-123"));
    }

    #[test]
    fn wiki_preview_ext_sanitizes_display_names() {
        assert_eq!(wiki_preview_ext(Some("季度 报告.DOCX")), "docx");
        assert_eq!(wiki_preview_ext(Some("../../etc/passwd")), "bin");
        assert_eq!(wiki_preview_ext(Some("a.js/../../x")), "bin");
        assert_eq!(wiki_preview_ext(Some("noext")), "bin");
        assert_eq!(wiki_preview_ext(None), "bin");
        assert_eq!(wiki_preview_ext(Some("a.abcdefghi")), "bin");
    }

    #[tokio::test]
    async fn wiki_file_preview_reuses_fs_preview_pipeline() {
        let (stub, seen) = serve_stub().await;
        let (base, token) = serve_ui(&stub, "file-preview").await;
        let dir = std::env::temp_dir().join(format!("projecty-wiki-pv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let id = "11111111-1111-4111-8111-111111111111";
        let c = reqwest::Client::new();
        let v: serde_json::Value = c
            .get(format!("{base}/api/wiki/files/{id}/preview"))
            .query(&[("dir", dir.to_str().unwrap()), ("name", "note.txt")])
            .header("X-Projecty-Token", &token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["data"]["kind"], "text", "{v}");
        assert_eq!(v["data"]["text"], "hello attachment", "{v}");
        assert_eq!(v["data"]["size"], 16, "{v}");
        assert!(v["data"]["rel"].as_str().unwrap().ends_with(".txt"), "{v}");
        assert!(dir.join(".projecty/wiki-preview").join(format!("{id}.txt")).is_file());
        assert!(seen.lock().unwrap().contains(&format!("file {id}")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn wiki_file_preview_rejects_non_uuid_id() {
        let (stub, _seen) = serve_stub().await;
        let (base, token) = serve_ui(&stub, "file-bad-id").await;
        let resp = reqwest::Client::new()
            .get(format!("{base}/api/wiki/files/not-a-uuid/preview"))
            .query(&[("dir", "/tmp"), ("name", "x.txt")])
            .header("X-Projecty-Token", &token)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn wiki_proxy_without_connection_returns_ok_false() {
        let (stub, _seen) = serve_stub().await;
        // 配置里没有 [[connection]] ⇒ 本机作用域 ⇒ 代理拒绝，不拿空 Key 撞桩。
        let cfg_path = std::env::temp_dir().join(format!(
            "projecty-wiki-noconn-{}.toml",
            std::process::id()
        ));
        std::fs::write(&cfg_path, format!("api_url = \"{stub}\"\n")).expect("写临时配置");
        let token = format!("tok-wiki-nc-{}", std::process::id());
        let state = UiState {
            config_path: cfg_path,
            token: Arc::new(token.clone()),
            status: Arc::new(Status::new(&[])),
            im: Arc::new(crate::im::ImState::default()),
            ingest_token: Arc::new("test-ingest".to_owned()),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router(state)).await;
        });

        let v: serde_json::Value = reqwest::Client::new()
            .get(format!("http://{addr}/api/wikis"))
            .header("X-Projecty-Token", &token)
            .send().await.unwrap().json().await.unwrap();
        assert_eq!(v["ok"], false, "{v}");
        assert!(v["error"].as_str().unwrap().contains("连接Projecty"), "{v}");
    }
}

#[cfg(test)]
mod dl_progress_tests {
    use super::*;
    use std::io::{Read as _, Write as _};

    const CHUNK: [u8; 1024] = [7u8; 1024];

    /// 起一个**慢速**的裸 HTTP 服务：先报 `Content-Length`，再把正文一块一块吐出来
    /// （每块之间 sleep）。用它才能观察到「边下边报进度」—— `bytes()` 那种一次性收完
    /// 的写法在这里永远只能看到「0 或全部」。
    fn slow_server(status: &'static str, chunks: usize, delay_ms: u64) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 2048];
            let _ = s.read(&mut buf); // 请求头读掉就够（reqwest 已经发完了）
            let total = chunks * CHUNK.len();
            let head = if status == "200 OK" {
                format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {total}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n"
                )
            } else {
                format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            };
            let _ = s.write_all(head.as_bytes());
            for _ in 0..chunks {
                if s.write_all(&CHUNK).is_err() {
                    return;
                }
                let _ = s.flush();
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
        });
        format!("http://{addr}/bin")
    }

    /// 下载过程中要能读到「已下多少 / 总大小」，下完要归零；失败也要归零。
    ///
    /// 用户 2026-10-18：「更好的做法是把下载进度做到按钮里」—— 按钮上的百分比就吃这个数。
    /// ⚠️ 成功和失败**写在同一个用例里**：进度是**全局一份**（`DL_PROG`），拆成两个
    ///    `#[tokio::test]` 会并行跑 ⇒ 一个正在下载时另一个断言「没在下载」必然偶发失败。
    #[tokio::test]
    async fn progress_is_reported_while_streaming_and_cleared_afterwards() {
        // ── ① 正常下载：要看到中间值 ──
        let url = slow_server("200 OK", 6, 40);
        let client = reqwest::Client::new();
        let watcher = tokio::spawn(async {
            let mut seen: Vec<(u64, u64)> = Vec::new();
            for _ in 0..40 {
                tokio::time::sleep(Duration::from_millis(20)).await;
                let p = dl_snapshot();
                if p.active {
                    seen.push((p.done, p.total));
                }
            }
            seen
        });
        let (bytes, _) = download_with_progress(&client, &url, "mcp", "下载失败")
            .await
            .expect("该下载成功");
        let seen = watcher.await.unwrap();

        assert_eq!(bytes.len(), 6 * CHUNK.len(), "字节数要对");
        assert!(!seen.is_empty(), "下载期间应当能读到进度：{seen:?}");
        assert!(
            seen.iter()
                .all(|(_, total)| *total == 6 * CHUNK.len() as u64),
            "总大小要来自 Content-Length：{seen:?}"
        );
        assert!(
            seen.iter()
                .any(|(done, _)| *done > 0 && *done < 6 * CHUNK.len() as u64),
            "应当读到过中间值（不是 0 也不是全部）：{seen:?}"
        );
        let after = dl_snapshot();
        assert!(
            !after.active,
            "下完要关掉，否则按钮上的进度条会永远停在那儿"
        );
        assert_eq!(after.done, 0);
        assert_eq!(after.total, 0);

        // ── ② 服务器回 404：说清是哪一档错，进度同样要关掉 ──
        let bad = slow_server("404 Not Found", 0, 0);
        let err = download_with_progress(&client, &bad, "projecty", "下载失败")
            .await
            .unwrap_err();
        assert!(err.contains("404"), "错误里要说服务器回了什么：{err}");
        assert!(
            !dl_snapshot().active,
            "失败也要把进度关掉（否则按钮永远显示「下载中」）"
        );
    }
}

/// 鉴权 middleware 的真 HTTP 回归。
///
/// 这层现在是**全局**的：白名单漏一条 ⇒ 页面白屏，白名单开大了 ⇒ 某个接口裸奔。
/// 所以「哪些端点天生带不了 header」和「忘写 token 会怎样」都得钉死在用例里。
#[cfg(test)]
mod auth_mw_tests {
    use super::*;

    async fn serve() -> (String, String) {
        let token = format!("tok-{}", std::process::id());
        let state = UiState {
            config_path: std::env::temp_dir().join("projecty-auth-test.toml"),
            token: Arc::new(token.clone()),
            status: Arc::new(Status::new(&[])),
            im: Arc::new(crate::im::ImState::default()),
            ingest_token: Arc::new("ingest-secret".to_owned()),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("绑端口");
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router(state)).await;
        });
        (format!("http://{addr}"), token)
    }

    /// 页面、静态资源、版本号：浏览器天生带不了 header（首屏 `GET /`、`<img>`、探活），
    /// 必须无 token 可访问 —— 否则界面直接白屏。
    #[tokio::test]
    async fn public_routes_work_without_token() {
        let (base, _) = serve().await;
        let c = reqwest::Client::new();
        for path in ["/", "/app", "/api/version", "/favicon.svg"] {
            let r = c.get(format!("{base}{path}")).send().await.unwrap();
            assert_ne!(
                r.status(),
                reqwest::StatusCode::FORBIDDEN,
                "{path} 是天生的公开路由，不该要 token"
            );
        }
    }

    /// 普通接口：header 和 `?token=` 两把钥匙都得认 —— EventSource / WebSocket 只能走 query。
    #[tokio::test]
    async fn api_accepts_header_or_query_token_only() {
        let (base, token) = serve().await;
        let c = reqwest::Client::new();
        let url = format!("{base}/api/status");

        let r = c.get(&url).send().await.unwrap();
        assert_eq!(
            r.status(),
            reqwest::StatusCode::FORBIDDEN,
            "不带 token 必须 403"
        );

        let r = c
            .get(&url)
            .header("x-projecty-token", "wrong")
            .send()
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            reqwest::StatusCode::FORBIDDEN,
            "错 token 必须 403"
        );

        let r = c
            .get(&url)
            .header("x-projecty-token", &token)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), reqwest::StatusCode::OK, "header token 要认");

        let r = c.get(format!("{url}?token={token}")).send().await.unwrap();
        assert_eq!(
            r.status(),
            reqwest::StatusCode::OK,
            "query token 要认（EventSource 只能这么带）"
        );

        let r = c.get(format!("{url}?token=wrong")).send().await.unwrap();
        assert_eq!(
            r.status(),
            reqwest::StatusCode::FORBIDDEN,
            "错 query token 必须 403"
        );
    }

    /// 中间件盖在 404 兜底上面 ⇒ 没 token 的人连「这条路由存不存在」都试不出来。
    #[tokio::test]
    async fn unknown_path_is_403_before_404_without_token() {
        let (base, token) = serve().await;
        let c = reqwest::Client::new();
        let url = format!("{base}/api/nope");

        let r = c.get(&url).send().await.unwrap();
        assert_eq!(r.status(), reqwest::StatusCode::FORBIDDEN);

        let r = c
            .get(&url)
            .header("x-projecty-token", &token)
            .send()
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            reqwest::StatusCode::NOT_FOUND,
            "带对了 token 才回 404"
        );
    }

    /// MCP 上报口用**自己的** token：中间件放行（它是 CLI 子进程，拿不到界面 token），
    /// 但界面 token 也不该能写进来 —— 验的是 handler 里那道关还在。
    #[tokio::test]
    async fn mcp_events_uses_ingest_token_not_ui_token() {
        let (base, token) = serve().await;
        let c = reqwest::Client::new();
        let url = format!("{base}/api/mcp/events");
        let body = serde_json::json!({
            "id": "auth-1",
            "phase": "start",
            "tool": "search_tasks",
            "connection": "conn-a",
            "thread_id": "thread-a",
        });

        let r = c.post(&url).json(&body).send().await.unwrap();
        assert_eq!(
            r.status(),
            reqwest::StatusCode::FORBIDDEN,
            "没有 ingest token 要拒"
        );

        let r = c
            .post(&url)
            .header("x-projecty-token", &token)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            reqwest::StatusCode::FORBIDDEN,
            "界面 token 不该能写上报口"
        );

        let r = c
            .post(&url)
            .header("x-projecty-ingest", "ingest-secret")
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), reqwest::StatusCode::OK, "专用 token 要放行");
    }
}

#[cfg(test)]
mod network_error_tests {
    use super::network_error;

    /// reqwest 的 Display 带完整 URL（含查询参数）；界面上只能看到人话。
    #[test]
    fn network_error_never_echoes_upstream_url() {
        let raw = "error sending request for url (https://pyd.sleepy.club/api/v1/notifications?page=1&page_size=20)";
        let shown = network_error(raw);
        assert!(!shown.contains("http"), "{shown}");
        assert!(!shown.contains("sleepy.club"), "{shown}");
        assert!(!shown.contains("notifications"), "{shown}");
    }
}

/// 前置策略钩子的真 HTTP 回归（docs/38）：鉴权用 ingest token、读工具直过、
/// 写工具挂卡、人在选项卡上答了才返回。
#[cfg(test)]
mod companion_endpoint_tests {
    use super::*;

    struct Fixture {
        base: String,
        status: Arc<Status>,
    }

    async fn serve() -> Fixture {
        let status = Arc::new(Status::new(&["c".into()]));
        let state = UiState {
            config_path: crate::projecty_dir().join("test-policy.toml"),
            token: Arc::new("ui-token".to_owned()),
            status: status.clone(),
            im: Arc::new(crate::im::ImState::default()),
            ingest_token: Arc::new("ingest-secret".to_owned()),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { let _ = axum::serve(listener, router(state)).await; });
        Fixture { base: format!("http://{addr}"), status }
    }

    #[tokio::test]
    async fn policy_requires_ingest_token() {
        let f = serve().await;
        let resp = reqwest::Client::new()
            .post(format!("{}/api/mcp/policy", f.base))
            .json(&serde_json::json!({ "tool": "create_task", "session": "tok" }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn read_tool_returns_allow_without_card() {
        let f = serve().await;
        let resp = reqwest::Client::new()
            .post(format!("{}/api/mcp/policy", f.base))
            .header("X-Projecty-Ingest", "ingest-secret")
            .json(&serde_json::json!({ "tool": "get_task", "session": "read" }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let v: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(v["decision"], "allow");
        assert!(f.status.approvals_for("mcp-read").is_empty());
    }

    #[tokio::test]
    async fn write_tool_waits_for_human_then_denies() {
        let f = serve().await;
        let client = reqwest::Client::new();
        let url = format!("{}/api/mcp/policy", f.base);
        let body = serde_json::json!({
            "tool": "create_task", "session": "deny-me", "title": "任务 · 新增",
            "high_risk": false, "agent": "cursor"
        });
        let pending = tokio::spawn(async move {
            client
                .post(&url)
                .header("X-Projecty-Ingest", "ingest-secret")
                .json(&body)
                .send()
                .await
                .unwrap()
        });
        let mut card = None;
        for _ in 0..100 {
            if let Some(a) = f.status.approvals_for("mcp-deny-me").first() {
                card = Some(a.clone());
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let card = card.expect("该挂一张门阀卡");
        assert_eq!(card.kind, "cloud_write");
        assert!(f.status.resolve_question(&card.id, "拒绝".to_owned()));
        let resp = pending.await.unwrap();
        let v: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(v["decision"], "deny");
        assert!(v["reason"].as_str().unwrap().contains("没有落库"));
    }
}
