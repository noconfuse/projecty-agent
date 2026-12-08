//! 本机 companion 审批服务（docs/38）——给**外部 MCP 客户端**用的云端写门阀。
//!
//! 内置助手的门阀住在 `mcp_setup::capped_mcp_tool` 的 Rig 包装层，拿得到 `ToolCtx` /
//! `Status` / UI 通道。外部客户端（Cursor / Claude Desktop / …）直连 `projecty-mcp`，
//! 进程里没有这些上下文 —— 所以由 agentd 在本机 UI 上开一个 `/policy` 端点：
//! mcp-adapter 每次写工具调用前 POST 过来，这里挂一张 `cloud_write` 选项卡等人点，
//! 人点允许才让 adapter 把请求发往后端。**请求没出本机**，是真正的动手前审核。
//!
//! 端点本身在 `ui.rs` 挂路由、复用 `agentd-ingest.json` 的 token 鉴权，不开新端口。
//! 本模块只放可单测的纯逻辑（判定 + 合成 run_id + 响应构造），HTTP 粘合在 ui.rs。

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::approval::{self, CloudWriteDecision};
use super::cloud_access::{self, Verdict};
use super::mcp_setup::resolve_preview_names;
use crate::status::Status;

/// mcp-adapter POST 过来的策略请求。
#[derive(Debug, Clone, Deserialize)]
pub struct PolicyRequest {
    pub tool: String,
    #[serde(default)]
    pub args: Value,
    /// 中文标题（如「任务 · 新增」），适配器已按 `write_policy::title` 算好。
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub high_risk: bool,
    /// 会话标识。同一标识下点过「始终允许」的工具名由 Status 在内存里记。
    #[serde(default = "default_session")]
    pub session: String,
    #[serde(default)]
    pub agent: Option<String>,
    /// 归属连接（agentd 给内置 MCP 注入；外部客户端通常拿不到）。
    #[serde(default)]
    pub connection: Option<String>,
    /// 归属会话（同上）。
    #[serde(default)]
    pub thread_id: Option<String>,
}

fn default_session() -> String {
    "default".to_owned()
}

/// 给 mcp-adapter 的响应。
#[derive(Debug, Clone, Serialize)]
pub struct PolicyResponse {
    pub decision: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl PolicyResponse {
    fn allow() -> Self {
        Self {
            decision: "allow",
            reason: None,
        }
    }
    fn deny(reason: impl Into<String>) -> Self {
        Self {
            decision: "deny",
            reason: Some(reason.into()),
        }
    }
}

/// 门阀卡的挂卡 id 用合成 run_id，跟内置助手的真实轮次隔开。
/// `session` 由外部客户端给（默认 default），同一 session 的卡归到同一个虚拟轮次，
/// 前端的全局待答队列 `/api/pending` 不分轮次照样能看到。
pub fn run_id_for(session: &str) -> String {
    format!("mcp-{session}")
}

/// 门阀卡挂到哪一轮。外部 MCP 客户端通常不带 connection/thread（Cursor 清环境），
/// 但只要带了就用那一条连接最近一次 run —— 卡就能进输入框上方的 ApprovalBar。
pub fn resolve_run_id(status: &Status, req: &PolicyRequest) -> String {
    let conn = req
        .connection
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(conn) = conn {
        // 指定了会话就认准它；只给了连接就取最近一轮。
        let page = status.run_page(conn, req.thread_id.as_deref(), None, 1);
        if let Some(run) = page.items.first()
            && !run.id.is_empty()
        {
            return run.id.clone();
        }
    }
    run_id_for(&req.session)
}

/// 判定这次写要不要问人。跟内置门阀同一套 `cloud_access` 判定层：
/// 不认识的写工具按受控处理（要问），高风险永不进会话例外。
pub fn need_ask(status: &Status, req: &PolicyRequest) -> bool {
    let cfg = cloud_access::CloudAccess::guarded_default();
    match cloud_access::decide(&cfg, &req.tool) {
        Verdict::Allow => false,
        Verdict::Deny => true, // 外部侧没有档位开关，一律走问人，不静默放行也不静默拒绝
        Verdict::Audit => !status.cloud_tool_allowed(&req.session, &req.tool),
    }
}

/// 处理一次策略请求：挂卡等人 → 按人的选择返回 allow/deny。
///
/// `allow_remember` 跟内置门阀一致：高风险工具不给人「本次会话始终允许」选项，
/// 即使有人手打也不记例外。
/// 卡常驻等人，不设时间上限、不设「请求断开就收卡」的假兜底。
pub async fn handle(status: &Status, req: PolicyRequest) -> PolicyResponse {
    if !need_ask(status, &req) {
        return PolicyResponse::allow();
    }

    let title = if req.title.trim().is_empty() {
        cloud_access::tool_title(&req.tool)
    } else {
        req.title.clone()
    };
    let detail = match req.agent.as_deref() {
        Some(a) if !a.trim().is_empty() => {
            format!("外部客户端「{a}」准备执行「{title}」，确认后才执行。")
        }
        _ => format!("外部客户端准备执行「{title}」，确认后才执行。"),
    };
    // 跟内置助手走同一条人话管线：字段中文标签 + UUID 换名 + ISO 时间转本地时区。
    // 以前这里直接摊裸 args，Cursor 的变更面板里全是 status_id 的 UUID 和 UTC 时间戳。
    let mut preview = cloud_access::write_preview(&req.tool, &title, &req.args);
    resolve_preview_names(
        &mut preview,
        &req.args,
        req.connection.as_deref().unwrap_or_default(),
    )
    .await;
    let preview = Some(preview);
    // 归属：能拿到连接时，挂到那条连接最近一轮 ⇒ 卡进 `run_detail.approvals`，
    // 输入框上方的 ApprovalBar 直接显示、点也能跳过去（2026-11-25 用户拍板「归到当前会话」）。
    // 拿不到（Cursor 这类清环境的客户端）就退回合成 run_id，卡只在全局待答胶囊里。
    let rid = resolve_run_id(status, &req);
    let allow_remember = !req.high_risk && !cloud_access::is_high_risk_tool(&req.tool);
    // 云端选项卡常驻等人：没有时间上限，也没有自动收卡的中间态。
    let decision = approval::ask_cloud_write(
        status,
        &rid,
        &title,
        Some(&detail),
        None, // 外部客户端没有 IM 会话上下文
        allow_remember,
        preview,
    )
    .await;

    match decision {
        CloudWriteDecision::AllowOnce => PolicyResponse::allow(),
        CloudWriteDecision::AllowSession => {
            status.remember_cloud_tool(&req.session, &req.tool);
            PolicyResponse::allow()
        }
        CloudWriteDecision::Reject => {
            PolicyResponse::deny("人没允许这次云端写操作，没执行、没有落库")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Arc;

    #[test]
    fn run_id_scoped_by_session() {
        assert_eq!(run_id_for("default"), "mcp-default");
        assert_eq!(run_id_for("cursor-main"), "mcp-cursor-main");
        assert_ne!(run_id_for("a"), run_id_for("b"));
    }

    #[test]
    fn read_tool_never_asks() {
        let s = Arc::new(Status::new(&["c".into()]));
        let req = PolicyRequest {
            tool: "get_task".into(),
            args: json!({}),
            title: String::new(),
            high_risk: false,
            session: "s".into(),
            agent: None,
            connection: None,
            thread_id: None,
        };
        assert!(!need_ask(&s, &req));
    }

    #[test]
    fn write_tool_asks_and_session_exception_works() {
        let s = Arc::new(Status::new(&["c".into()]));
        let req = PolicyRequest {
            tool: "create_task".into(),
            args: json!({}),
            title: String::new(),
            high_risk: false,
            session: "s".into(),
            agent: None,
            connection: None,
            thread_id: None,
        };
        assert!(need_ask(&s, &req));
        s.remember_cloud_tool("s", "create_task");
        assert!(!need_ask(&s, &req), "点过始终允许后就不再问");
        assert!(
            need_ask(
                &s,
                &PolicyRequest {
                    session: "other".into(),
                    ..req
                }
            ),
            "别的会话仍要问"
        );
    }

    #[test]
    fn high_risk_never_gets_session_exception() {
        let s = Arc::new(Status::new(&["c".into()]));
        let req = PolicyRequest {
            tool: "delete_task".into(),
            args: json!({}),
            title: String::new(),
            high_risk: false, // 就算适配器报错说不是高风险，也按 cloud_access 兜底
            session: "s".into(),
            agent: None,
            connection: None,
            thread_id: None,
        };
        s.remember_cloud_tool("s", "delete_task"); // Status 内部会拒记
        assert!(need_ask(&s, &req), "高风险工具永远要问");
    }

    #[tokio::test]
    async fn rejected_write_returns_deny() {
        let s = Arc::new(Status::new(&["c".into()]));
        let req = PolicyRequest {
            tool: "update_task".into(),
            args: json!({}),
            title: "任务 · 修改".into(),
            high_risk: false,
            session: "reject-test".into(),
            agent: None,
            connection: None,
            thread_id: None,
        };
        let s2 = s.clone();
        let handle =
            tokio::spawn(async move { super::handle(&s2, req).await });
        let mut card = None;
        for _ in 0..100 {
            if let Some(a) = s.approvals_for(&run_id_for("reject-test")).first() {
                card = Some(a.clone());
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let card = card.expect("该挂一张门阀卡");
        assert!(s.resolve_question(&card.id, approval::CLOUD_REJECT.to_owned()));
        let resp = handle.await.unwrap();
        assert_eq!(resp.decision, "deny");
        assert!(resp.reason.as_deref().unwrap_or("").contains("没有落库"));
    }
}
