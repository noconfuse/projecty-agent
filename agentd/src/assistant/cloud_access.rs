//! 云端写操作权限门阀（docs/36）。
//!
//! 跟本地文件权限（[`super::local::Access`]）**正交的两套东西**：本地那套管本机文件与命令，
//! 这套管团队共享的云端实体写操作。用户 2026-11-23：「一股脑挂在权限档位不合适，
//! 云端写操作需要独立于本地权限」。
//!
//! 2026-11-23 收敛：撤销原来「实体 × 动作」14 × 3 配置表（轻度到中度过度设计），
//! 只留三档总闸 [`CloudMode`] + 门阀卡上按需记的**工具名例外** [`CloudAccess::allowed_tools`]。
//! 受控档默认每个写都要审核；人点「本次会话始终允许」才记一个工具名，下次同类写直过。
//! 删除 / 审批这类高风险工具**永不进例外**（[`is_high_risk_tool`]）。
//!
//! ⚠️ `audit` **不是终局拒绝**，是「不放行、拦下来问人」；终局的允许/拒绝是人在门阀上点的。
//!
//! 本模块是**纯判定层**：不碰 Status / 网络 / UI，只回答「这个工具名在这一档下怎么处置」。
//! 挂起、执行、回执都在 `mcp_setup::capped_mcp_tool` 里做；会话例外由 `Status` 在内存里记。

use serde::{Deserialize, Serialize};

/// 总闸三档。跟会话绑（`threads::Thread.cloud_access`），切会话 / 刷新还在。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloudMode {
    /// 云端只读：所有写全拒（无门阀，直接回绝）。
    ReadOnly,
    /// 受控：写默认弹门阀；人在门阀上点「本次会话始终允许」的工具名才直过。
    /// 定时任务不设这一档（没人答）。
    #[default]
    Guarded,
    /// 放开：所有写直落，不拦。
    Open,
}

impl CloudMode {
    #[allow(dead_code)] // 界面自己有一份中文标签；后端留着给门阀 / 日志用。
    pub fn label(self) -> &'static str {
        match self {
            CloudMode::ReadOnly => "只读",
            CloudMode::Guarded => "受控",
            CloudMode::Open => "放开",
        }
    }
}

/// 一个会话的云端权限配置。挂在 `Thread.cloud_access`，读时 `None` ⇒ 默认受控 + 空例外。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CloudAccess {
    #[serde(default)]
    pub mode: CloudMode,
    /// 门阀卡上点过「本次会话始终允许」的工具名。只按工具名记，不按对象 × 动作矩阵。
    /// ⚠️ 例外只影响受控档；`open` / `read_only` 档完全忽略它。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_tools: Vec<String>,
}

impl CloudAccess {
    /// 默认：受控档、无例外 ⇒ 任何写都要审核。这是最安全的一档，
    /// 也是「没配过但装了新版本」的老会话该有的样子。
    pub fn guarded_default() -> Self {
        Self {
            mode: CloudMode::Guarded,
            allowed_tools: Vec::new(),
        }
    }

    /// 记一个工具名例外。高风险工具拒记（门阀上根本不给他们那个选项，这里是第二道兜底）。
    #[allow(dead_code)] // 例外实际记在 Status（跨工具共享）；这里留作纯判定层的规范入口与测试夹具。
    pub fn remember(&mut self, tool: &str) {
        if !is_high_risk_tool(tool) && !self.allowed_tools.iter().any(|t| t == tool) {
            self.allowed_tools.push(tool.to_owned());
        }
    }
}

/// 判定结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// 直接执行。
    Allow,
    /// 拦下来弹门阀（ask_user 式选项卡，人点允许 / 拒绝 / 始终允许）。
    Audit,
    /// 直接拒（read_only 档）。
    Deny,
}

/// 动作维度：只用于门阀卡的标题和「高风险」判据，**不再是配置项**。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Create,
    Update,
    Delete,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Action::Create => "新增",
            Action::Update => "修改",
            Action::Delete => "删除",
        }
    }
}

/// 内置实体 id。只用于门阀卡的标题，**不再是用户可配的表格行**。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntityId {
    Task,
    Dependency,
    Project,
    Status,
    Member,
    Milestone,
    Period,
    TransitionRule,
    CustomField,
    Department,
    Wiki,
    Handover,
    PendingChange,
    Notification,
}

impl EntityId {
    pub fn label(self) -> &'static str {
        match self {
            EntityId::Task => "任务",
            EntityId::Dependency => "任务依赖",
            EntityId::Project => "项目",
            EntityId::Status => "状态列",
            EntityId::Member => "项目成员",
            EntityId::Milestone => "里程碑",
            EntityId::Period => "迭代周期",
            EntityId::TransitionRule => "流转规则",
            EntityId::CustomField => "自定义字段",
            EntityId::Department => "部门",
            EntityId::Wiki => "Wiki 文档",
            EntityId::Handover => "交接单",
            EntityId::PendingChange => "变更审批单",
            EntityId::Notification => "通知",
        }
    }
}

/// 一个写工具归到哪个 (实体, 动作)。读工具返回 `None`（不受门约束）。
///
/// ⚠️ 这是**内置的、用户不可改的**映射，只拿来给门阀卡起标题、判高风险。
/// `mcp-adapter` 加工具时要同步这里，靠本文件末尾的穷尽性测试兜底（它读
/// `mcp-adapter/src/tools.rs` 提取工具名，漏一个就红）。
pub fn classify_tool(name: &str) -> Option<(EntityId, Action)> {
    use Action::*;
    use EntityId::*;
    let hit = match name {
        // 任务
        "create_task" | "create_subtask" | "create_task_chain" => (Task, Create),
        "delete_task" => (Task, Delete),
        "update_task" | "transition_task" | "set_task_custom_fields" | "comment_task"
        | "upload_task_attachment" | "report_code_work" | "set_work_log" => (Task, Update),
        // 任务依赖
        "add_task_dependency" => (Dependency, Create),
        "remove_task_dependency" => (Dependency, Delete),
        // 项目
        "create_project" | "create_project_from_template" => (Project, Create),
        "update_project" | "reorder_statuses" => (Project, Update),
        // 状态列
        "create_status" => (Status, Create),
        "update_status" => (Status, Update),
        "delete_status" => (Status, Delete),
        // 项目成员
        "add_project_member" | "create_invite_link" => (Member, Create),
        "revoke_invite_link" => (Member, Delete),
        // 里程碑
        "create_milestone" => (Milestone, Create),
        "update_milestone" => (Milestone, Update),
        // 迭代周期
        "create_period" | "start_period" => (Period, Create),
        "defer_period_tasks" => (Period, Update),
        "close_period" => (Period, Delete),
        // 流转规则
        "create_transition_rule" => (TransitionRule, Create),
        "update_transition_rule" => (TransitionRule, Update),
        "delete_transition_rule" => (TransitionRule, Delete),
        // 自定义字段
        "create_custom_field" => (CustomField, Create),
        // 部门
        "create_department" => (Department, Create),
        "update_department" => (Department, Update),
        "delete_department" => (Department, Delete),
        // Wiki
        "wiki_create" | "wiki_create_bookmark" | "wiki_write_content" => (Wiki, Create),
        "wiki_edit_content" | "wiki_update_title" | "wiki_resolve_annotation"
        | "wiki_restore_version" | "link_task_wiki" => (Wiki, Update),
        "unlink_task_wiki" => (Wiki, Delete),
        // 交接单
        "create_handover" => (Handover, Create),
        "delete_handover" => (Handover, Delete),
        // 变更审批单
        "approve_pending_change" | "reject_pending_change" => (PendingChange, Update),
        // 通知
        "mark_notification_read" | "mark_all_notifications_read"
        | "update_my_notification_settings" => (Notification, Update),
        // 未知工具 ⇒ None（调用方按读工具处理，不拦）
        _ => return None,
    };
    Some(hit)
}

/// 门阀卡上的那句标题：把内置映射翻成人话，不把工具名摆给用户看。
pub fn tool_title(name: &str) -> String {
    classify_tool(name)
        .map(|(entity, action)| format!("{} · {}", entity.label(), action.label()))
        .unwrap_or_else(|| "云端写操作".to_owned())
}

/// 门阀卡「查看」展开的那份人话预览：中文操作名 + 参数字段表。
///
/// 只把这次工具调用的参数翻成人能扫一眼的表格；不发额外请求、不写任何数据。
/// 没见过的参数名保留原名（工程字段，总比 silently 丢掉强）。
pub fn write_preview(tool: &str, title: &str, args: &serde_json::Value) -> serde_json::Value {
    /// 这些参数装的是 Markdown 正文（wiki / 评论 / 任务描述），前端要按格式渲染。
    /// 只列确定的，别把 `title` / `name` 这类短文本误标。
    const MARKDOWN_FIELDS: &[&str] = &["body", "description", "comment"];
    const LABELS: &[(&str, &str)] = &[
        ("project_key", "项目"),
        ("task_key", "任务"),
        ("parent_task_id", "父任务"),
        ("title", "标题"),
        ("description", "描述"),
        ("body", "内容"),
        ("status", "状态"),
        ("status_id", "状态"),
        ("assignee_id", "负责人"),
        ("assignee", "负责人"),
        ("reporter_id", "创建人"),
        ("reviewer_id", "评审人"),
        ("priority", "优先级"),
        ("due_date", "截止日期"),
        ("start_date", "开始日期"),
        ("task_type", "任务类型"),
        ("name", "名称"),
        ("color", "颜色"),
        ("role", "角色"),
        ("user_id", "用户"),
        ("member_id", "成员"),
        ("department_id", "部门"),
        ("depends_on_task_key", "前置任务"),
        ("dependency_id", "依赖"),
        ("values_json", "自定义字段"),
        ("file_paths", "附件路径"),
        ("wiki_id", "文档"),
        ("bookmark_url", "书签地址"),
        ("summary", "摘要"),
        ("reason", "原因"),
        ("note", "备注"),
        ("comment", "评论"),
        ("expected_updated_at", "预期更新时间"),
        ("expected_update", "预期更新时间"),
        ("handover_id", "交接单"),
        ("rule_id", "规则"),
        ("period_id", "迭代周期"),
        ("milestone_id", "里程碑"),
        ("notification_id", "通知"),
        ("change_id", "审批单"),
        ("label_id", "标签"),
        ("key", "字段标识"),
        ("value", "字段值"),
        ("enabled", "是否启用"),
        ("dry_run", "仅预演"),
    ];
    let fields: Vec<serde_json::Value> = args
        .as_object()
        .map(|obj| {
            obj.iter()
                .map(|(k, v)| {
                    let label = LABELS
                        .iter()
                        .find(|(raw, _)| *raw == k)
                        .map(|(_, zh)| (*zh).to_owned())
                        .unwrap_or_else(|| k.clone());
                    // 富文本字段是 Markdown（wiki 正文 / 评论 / 任务描述）。标记给前端
                    // 走统一渲染内核，且**不截断** —— 截到 200 字会把表格 / 代码块腰斩。
                    // 其余字段保持原来的短值口径（名字 / 状态 / UUID 人名）。
                    let md = MARKDOWN_FIELDS.contains(&k.as_str())
                        && matches!(v, serde_json::Value::String(_));
                    let shown = if md {
                        v.as_str().unwrap_or_default().to_owned()
                    } else {
                        preview_value(v)
                    };
                    let mut f = serde_json::json!({ "label": label, "value": shown });
                    if md {
                        f["markdown"] = serde_json::Value::Bool(true);
                    }
                    f
                })
                .collect()
        })
        .unwrap_or_default();
    serde_json::json!({
        "operation": title,
        "tool": tool,
        "fields": fields,
    })
}

fn preview_value(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::Null => "（空）".to_owned(),
        serde_json::Value::String(s) => {
            if s.chars().count() > 200 {
                format!("{}…", s.chars().take(200).collect::<String>())
            } else {
                s.clone()
            }
        }
        serde_json::Value::Bool(b) => if *b { "是".to_owned() } else { "否".to_owned() },
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::Array(a) => a
            .iter()
            .map(preview_value)
            .collect::<Vec<_>>()
            .join("、"),
        serde_json::Value::Object(_) => serde_json::to_string(v).unwrap_or_else(|_| "（无法解析）".to_owned()),
    }
}

/// 高风险写：**永远确认**，不进「本次会话始终允许」例外。
///
/// 口径：所有删除动作（含 `unlink` / `revoke` / `close`），加上审批决定和版本回滚 —— 这几类
/// 做错一次就要人收拾残局，省一次点框不值当。其余写（建任务、改字段、改通知…）可以按工具名记例外。
pub fn is_high_risk_tool(name: &str) -> bool {
    if matches!(classify_tool(name).map(|(_, a)| a), Some(Action::Delete)) {
        return true;
    }
    matches!(
        name,
        "approve_pending_change" | "reject_pending_change" | "wiki_restore_version"
    )
}

/// 核心判定：这个工具在这一档下怎么处置。
///
/// - 读工具（[`classify_tool`] 返回 `None`）⇒ `Allow`（读不受门约束）。
/// - `open` ⇒ 全 Allow；`read_only` ⇒ 写全 Deny。
/// - `guarded` ⇒ 工具名在例外里且不是高风险 ⇒ `Allow`，否则 `Audit`。
pub fn decide(cfg: &CloudAccess, tool_name: &str) -> Verdict {
    if classify_tool(tool_name).is_none() {
        return Verdict::Allow;
    }
    match cfg.mode {
        CloudMode::Open => Verdict::Allow,
        CloudMode::ReadOnly => Verdict::Deny,
        CloudMode::Guarded => {
            if !is_high_risk_tool(tool_name)
                && cfg.allowed_tools.iter().any(|t| t == tool_name)
            {
                Verdict::Allow
            } else {
                Verdict::Audit
            }
        }
    }
}

/// 一份拆解计划的写操作数：`(建任务数, 加依赖数)`。
///
/// 需求节点是图根、不落库，所以每个计划节点 = 一次 `create_task`，
/// 每条 `depends_on` = 一次 `add_task_dependency`。负责人是建任务时带上的字段，
/// 不是对「项目成员」实体的写，不单独算一次。
pub fn decomposition_write_counts(plan: &serde_json::Value) -> (usize, usize) {
    let Some(nodes) = plan.get("nodes").and_then(|v| v.as_array()) else {
        return (0, 0);
    };
    let edges = nodes
        .iter()
        .filter_map(|n| n.get("depends_on").and_then(|v| v.as_array()))
        .map(Vec::len)
        .sum();
    (nodes.len(), edges)
}

/// 整批拆解计划的判定：只读档全拒，**受控 / 放开档都放行**。
///
/// ⚠️ 受控档在这里**不弹门阀**（2026-11-23 用户报「拆解图我确认了，但还有一道门阀」）：
/// 拆解图上的「确认建 N 个任务」就是人对着整批清单按下的那一下 —— 受控档要的
/// 「先问我」在这里已经发生过了，再弹一张门阀卡是同一个决定问两遍。门阀卡上
/// 只有一句「19 个新增任务、23 条依赖」，信息量还**不如**图本身。
/// 只读档仍然拒：那一档的意思是「这个会话一条云端写都别落」，跟人点没点确认无关。
pub fn decomposition_verdict(cfg: &CloudAccess) -> Verdict {
    match cfg.mode {
        CloudMode::ReadOnly => Verdict::Deny,
        CloudMode::Guarded | CloudMode::Open => Verdict::Allow,
    }
}

/// 会话例外的内存索引键：连接 + 会话 id（没有会话 id 的执行退回 run_id）。
/// `Status` 用它把「本次会话始终允许」的例外只记在这一条会话上，重启即忘。
pub fn session_key(conn: &str, thread: Option<&str>, run: &str) -> String {
    let key = thread
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(run);
    format!("{conn}\u{1}{key}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_tools_are_never_gated() {
        for tool in [
            "list_projects",
            "get_project",
            "get_task",
            "search_tasks",
            "list_task_dependencies",
            "export_tasks",
            "wiki_get",
            "me",
            "propose_decomposition",
        ] {
            assert_eq!(classify_tool(tool), None, "读工具不该进门：{tool}");
            assert_eq!(decide(&CloudAccess::guarded_default(), tool), Verdict::Allow);
        }
    }

    #[test]
    fn default_guarded_audits_every_write() {
        let cfg = CloudAccess::guarded_default();
        for tool in [
            "create_task",
            "add_task_dependency",
            "update_task",
            "delete_status",
            "wiki_write_content",
            "mark_notification_read",
        ] {
            assert_eq!(decide(&cfg, tool), Verdict::Audit, "默认该审核：{tool}");
        }
    }

    #[test]
    fn open_allows_and_read_only_denies_all_writes() {
        let open = CloudAccess { mode: CloudMode::Open, allowed_tools: Vec::new() };
        let ro = CloudAccess { mode: CloudMode::ReadOnly, allowed_tools: Vec::new() };
        for tool in ["create_task", "add_task_dependency", "delete_status"] {
            assert_eq!(decide(&open, tool), Verdict::Allow);
            assert_eq!(decide(&ro, tool), Verdict::Deny);
        }
        // 读工具在只读档也放行
        assert_eq!(decide(&ro, "get_task"), Verdict::Allow);
    }

    #[test]
    fn exception_is_per_tool_name_not_per_entity() {
        let mut cfg = CloudAccess::guarded_default();
        cfg.remember("create_task");
        assert_eq!(cfg.allowed_tools, vec!["create_task"]);
        // 只放行记过的那个工具，同实体的别的工具、别的动作照旧审核
        assert_eq!(decide(&cfg, "create_task"), Verdict::Allow);
        assert_eq!(decide(&cfg, "create_subtask"), Verdict::Audit);
        assert_eq!(decide(&cfg, "update_task"), Verdict::Audit);
    }

    #[test]
    fn high_risk_tools_never_enter_the_exception_list() {
        for tool in [
            "delete_task",
            "delete_status",
            "remove_task_dependency",
            "revoke_invite_link",
            "close_period",
            "unlink_task_wiki",
            "approve_pending_change",
            "reject_pending_change",
            "wiki_restore_version",
        ] {
            assert!(is_high_risk_tool(tool), "该判高风险：{tool}");
            let mut cfg = CloudAccess::guarded_default();
            cfg.remember(tool);
            assert!(cfg.allowed_tools.is_empty(), "高风险不该记住：{tool}");
            // 就算有人手写进配置（老数据 / 手改文件）也照样审核
            cfg.allowed_tools.push(tool.to_owned());
            assert_eq!(decide(&cfg, tool), Verdict::Audit, "高风险免审了：{tool}");
        }
    }

    #[test]
    fn decomposition_batch_needs_no_second_gate() {
        let plan = serde_json::json!({
            "requirement": "拆登录",
            "nodes": [
                { "local_id": "n1", "depends_on": [] },
                { "local_id": "n2", "depends_on": ["n1"] }
            ]
        });
        assert_eq!(decomposition_write_counts(&plan), (2, 1));

        // 受控档：拆解图上的「确认建 N 个任务」已经是人的审批 ⇒ 不再弹门阀
        //（2026-11-23 用户报「确认了还有一道门阀」）。例外表有没有记过都不影响。
        let mut remembered = CloudAccess::guarded_default();
        remembered.remember("create_task");
        remembered.remember("add_task_dependency");
        for cfg in [CloudAccess::guarded_default(), remembered] {
            assert_eq!(decomposition_verdict(&cfg), Verdict::Allow);
        }
        // 放开档直过；只读档照样拒（跟人点没点确认无关）
        let open = CloudAccess { mode: CloudMode::Open, allowed_tools: Vec::new() };
        let ro = CloudAccess { mode: CloudMode::ReadOnly, allowed_tools: Vec::new() };
        assert_eq!(decomposition_verdict(&open), Verdict::Allow);
        assert_eq!(decomposition_verdict(&ro), Verdict::Deny);
    }

    #[test]
    fn write_preview_is_chinese_and_keeps_every_argument() {
        let args = serde_json::json!({
            "project_key": "DEMO",
            "status_id": "s-1",
            "name": "已取消",
            "enabled": true,
            "weird_internal_key": 7
        });
        let pv = write_preview("create_status", "状态列 · 新增", &args);
        assert_eq!(pv["operation"], "状态列 · 新增");
        let fields = pv["fields"].as_array().expect("字段表");
        assert_eq!(fields.len(), 5, "参数一个都不能悄悄丢");
        assert_eq!(fields[0]["label"], "项目");
        assert_eq!(fields[1]["label"], "状态");
        assert_eq!(fields[2]["value"], "已取消");
        assert_eq!(fields[3]["value"], "是");
        assert_eq!(fields[4]["label"], "weird_internal_key");
    }

    /// 外部 MCP 客户端的 `transition_task` 参数也走同一张中文标签表
    /// （以前 companion 直接摊裸 args，变更面板里全是 status_id / ISO 时间戳）。
    #[test]
    /// 富文本字段（body / description / comment）标记为 markdown 且**不截断** ——
    /// 前端才能按格式渲染，200 字截断会把表格和代码块腰斩（2026-11-25 用户报）。
    #[test]
    fn write_preview_marks_markdown_fields_and_keeps_them_whole() {
        let long = format!("## 标题\n\n| 列 | 值 |\n| --- | --- |\n| {}", "x".repeat(300));
        let args = serde_json::json!({ "task_key": "MOYU-1", "body": long.clone() });
        let pv = write_preview("comment_task", "评论任务", &args);
        let fields = pv["fields"].as_array().expect("字段表");
        let body = fields
            .iter()
            .find(|f| f["label"] == "内容")
            .expect("body → 内容");
        assert_eq!(body["markdown"], true, "内容字段要标记为 markdown");
        assert_eq!(body["value"].as_str().unwrap(), long, "markdown 值不能截断");
        // 普通短字段不该被误标。
        let task = fields.iter().find(|f| f["label"] == "任务").unwrap();
        assert!(task.get("markdown").is_none(), "任务名不是 markdown");
    }

    fn write_preview_labels_transition_task_args() {
        let args = serde_json::json!({
            "task_key": "MOYU-1",
            "status_id": "01a20644-f9da-7133-888f-10b1922faa15",
            "expected_update": "2026-11-23T14:31:31.301532Z"
        });
        let pv = write_preview("transition_task", "任务 · 修改", &args);
        let fields = pv["fields"].as_array().expect("字段表");
        assert_eq!(fields[0]["label"], "任务");
        assert_eq!(fields[1]["label"], "状态");
        assert_eq!(fields[2]["label"], "预期更新时间");
    }

    #[test]
    fn session_key_falls_back_to_run_id() {
        assert_eq!(session_key("c", Some("t1"), "run-1"), "c\u{1}t1");
        assert_eq!(session_key("c", Some("  "), "run-1"), "c\u{1}run-1");
        assert_eq!(session_key("c", None, "run-1"), "c\u{1}run-1");
        assert_ne!(session_key("c", Some("t1"), "run-1"), session_key("c", Some("t2"), "run-1"));
    }

    /// 穷尽性护栏：`shared/mcp-adapter/src/tools.rs`（网站端 mcp-adapter 的副本）里
    /// `td(...)` 声明的每个工具，要么在这里归到唯一 (实体, 动作)，要么显式列进读白名单。
    /// 加工具忘了归类 ⇒ 红。网站端新增工具时须同步这份副本。
    #[test]
    fn every_mcp_tool_is_classified_or_whitelisted_as_read() {
        let src = include_str!("../../../shared/mcp-adapter/src/tools.rs");
        let mut names: Vec<String> = Vec::new();
        let mut i = 0;
        while let Some(pos) = src[i..].find("td(") {
            let start = i + pos + 3;
            let rest = &src[start..];
            let rest = rest.trim_start();
            if let Some(q) = rest.strip_prefix('"') {
                if let Some(end) = q.find('"') {
                    names.push(q[..end].to_owned());
                }
            }
            i = start;
        }
        names.sort();
        names.dedup();
        assert!(names.len() >= 80, "工具名提取异常，只拿到 {} 个", names.len());

        let mut unclassified = Vec::new();
        for name in &names {
            if classify_tool(name).is_none() && !is_read_tool(name) {
                unclassified.push(name.clone());
            }
        }
        assert!(
            unclassified.is_empty(),
            "这些写工具没归类（漏了 = 绕过门阀）：{unclassified:?}"
        );
    }

    /// 读工具白名单（不受门约束）。`propose_decomposition` 也在内——它本身只产计划不落库。
    fn is_read_tool(name: &str) -> bool {
        const READ: &[&str] = &[
            "list_projects", "get_project", "list_task_chain_templates", "propose_decomposition",
            "get_task", "get_pending_change", "list_handovers", "list_task_attachments",
            "download_task_attachment", "search_tasks", "list_comments", "list_task_dependencies",
            "list_notifications", "get_project_summary", "get_project_efficiency", "list_work_logs",
            "list_project_templates", "list_custom_fields", "list_transition_rules", "export_tasks",
            "search_people", "list_users", "me", "list_my_notification_settings", "list_departments",
            "list_invite_links", "wiki_list", "wiki_get", "list_doc_templates", "wiki_read_content",
            "wiki_list_annotations", "wiki_search", "wiki_list_versions", "wiki_get_version",
            "list_milestones", "list_periods", "list_task_wiki_links", "search_all",
        ];
        READ.contains(&name)
    }
}
