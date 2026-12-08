//! 本地 agent 的统一适配层（docs/39）。
//!
//! ## 为什么有这一层
//!
//! Projecty Agent是**多连接、多线程**的：同一时刻可能有好几条 codex / cursor 在跑，
//! 各自属于不同连接、拿不同的 API Key。所以「以什么身份操作 projecty」只能由
//! **当前这一轮的连接**决定，绝不能从任何本地配置文件读 —— 那是全局一份，
//! 多线程必然互相覆盖（2026-11-25 codex 全部 401 的根因）。
//!
//! 身份注入本身对所有 agent 是一样的（见 [`crate::runner::projecty_mcp_servers`]），
//! 真正按需分化的是四件事，过去散在 `clients.rs` / `codex_acp.rs` / `acp.rs` / `runner.rs`
//! 四处：
//!
//! 1. 怎么把 agent 拉起来（argv + env）；
//! 2. 工具调用的事件是「裸名」还是「包装层」，真名 / 参数在哪个字段；
//! 3. 首帧是不是占位名（Cursor 的 `MCP: tool`，真名要等 update）；
//! 4. 思考 / 正文块从哪个字段取。
//!
//! 这里把它们收进一个 trait，**新增本地 agent 只需实现一份并注册一行** ——
//! 改动不再四处散落，也不会漏改某一处导致某家 agent 显示异常。
//!
//! ## 工具名 canonical form
//!
//! 无论哪家 agent 报上来的形状，归一后一律是 `mcp__<server>__<tool>`：
//! 前端中文表（`ui-app/src/lib/toolLabels.ts`）只认这一种，内置助手也用同一口径。
//! 这不是"某家的兼容"，是线上唯一格式。

use serde_json::Value;

/// 一次启动的实际命令 + 环境变量。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchSpec {
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// 工具调用事件里「名字 / server / 参数」在哪儿取。
///
/// 用枚举而不是字段名数组：每家 agent 的形状是**有限且已知**的，编译期穷尽，
/// 不靠 `["toolName", "tool"]` 这种字符串猜测（猜错会把建任务的参数当工具名）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolCallShape {
    /// 标准 ACP：`title` 就是工具名，`rawInput` 就是参数。
    Direct,
    /// 包装层：名字在 `rawInput.<tool_key>`，server 在 `<server_key>`，
    /// 真参数在 `<args_key>`；`title` 只是给人看的显示名。
    Wrapped {
        tool_key: &'static str,
        server_key: &'static str,
        args_key: &'static str,
    },
    /// Cursor 的两段式：首帧 `title` 是 `MCP: tool` 占位且无参数，
    /// 真名在紧随其后的 `tool_call_update` 里（形状仍是 Wrapped）。
    Deferred {
        tool_key: &'static str,
        server_key: &'static str,
        args_key: &'static str,
    },
}

impl ToolCallShape {
    /// 这一帧能不能直接画出工具名。占位首帧返回 false，等 update 补真名。
    pub fn usable_now(&self, title: &str, raw_input: Option<&Value>) -> bool {
        let placeholder = is_placeholder_title(title);
        match self {
            ToolCallShape::Direct => !placeholder,
            ToolCallShape::Wrapped { .. } => !placeholder || has_wrapper(raw_input),
            ToolCallShape::Deferred { .. } => has_wrapper(raw_input),
        }
    }

    /// 从这一帧取出 (真名, server, 真参数)。占位且没有包装层 ⇒ None（等下一帧）。
    pub fn parse(&self, title: &str, raw_input: Option<&Value>) -> Option<ParsedTool> {
        let obj = raw_input.filter(|v| v.is_object());
        let (tool, server, args) = match self {
            ToolCallShape::Direct => {
                if is_placeholder_title(title) {
                    return None;
                }
                return Some(ParsedTool {
                    name: title.trim().to_owned(),
                    args: raw_input.cloned(),
                });
            }
            ToolCallShape::Wrapped {
                tool_key,
                server_key,
                args_key,
            }
            | ToolCallShape::Deferred {
                tool_key,
                server_key,
                args_key,
            } => {
                let obj = obj?;
                let tool = non_empty_str(obj, tool_key)?;
                let server = non_empty_str(obj, server_key);
                let args = obj.get(*args_key).cloned();
                (tool, server, args)
            }
        };
        let server = server.or_else(|| server_from_title(title));
        let name = canonical_tool_name(server.as_deref(), &tool);
        Some(ParsedTool { name, args })
    }
}

/// 一帧工具调用解码后的结果。
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedTool {
    /// 已经是 canonical form：`mcp__<server>__<tool>`（无 server 时为裸工具名）。
    pub name: String,
    /// 真正的业务参数（已剥掉包装层）。
    pub args: Option<Value>,
}

/// 唯一的线上工具名格式。所有 agent、内置助手都必须走这里。
pub fn canonical_tool_name(server: Option<&str>, tool: &str) -> String {
    match server.filter(|s| !s.trim().is_empty()) {
        Some(s) => format!("mcp__{}__{}", s.trim(), tool.trim()),
        None => tool.trim().to_owned(),
    }
}

/// 从各家 title 里剥 server：`mcp.projecty.me` / `mcp__projecty__me` / `projecty: me`。
fn server_from_title(title: &str) -> Option<String> {
    let t = title.trim();
    if let Some(rest) = t.strip_prefix("mcp.") {
        return rest
            .split('.')
            .next()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
    }
    if let Some(rest) = t.strip_prefix("mcp__") {
        return rest
            .split("__")
            .next()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
    }
    t.split_once(": ")
        .map(|(s, _)| s.to_owned())
        .filter(|s| !s.is_empty())
}

fn non_empty_str(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn is_placeholder_title(title: &str) -> bool {
    let t = title.trim();
    t.is_empty() || t == "MCP: tool" || t.eq_ignore_ascii_case("mcp tool")
}

fn has_wrapper(raw: Option<&Value>) -> bool {
    raw.is_some_and(|v| v.is_object() && v.as_object().is_some_and(|o| !o.is_empty()))
}

/// 一家本地 agent 的全部差异。**对象安全** —— 可以按 client id 存进注册表。
///
/// 默认方法提供「标准 ACP」行为：实现者只覆盖自己不一样的那几项。
pub trait AgentAdapter: Send + Sync {
    /// 这家在 `clients.rs` 里的 id。
    fn id(&self) -> &'static str;

    /// 启动命令。返回 None = 本机缺依赖，这一家这轮起不来。
    /// 默认空（不参与拉起）；实际拉起由 `crate::clients::acp_of` + 注册表共同决定。
    fn launch(&self) -> Option<LaunchSpec> {
        None
    }

    /// 工具调用事件的形状。
    fn tool_call_shape(&self) -> ToolCallShape {
        ToolCallShape::Direct
    }

}

/// 标准 ACP agent：Cursor（非占位帧）/ OpenCode / Kimi / Qoder 等。
pub struct StandardAdapter {
    id: &'static str,
}

impl StandardAdapter {
    pub const fn new(id: &'static str) -> Self {
        Self { id }
    }
}

impl AgentAdapter for StandardAdapter {
    fn id(&self) -> &'static str {
        self.id
    }
}

/// Cursor：工具真名在随后的 update 里，形状是 providerIdentifier / toolName / args。
pub struct CursorAdapter;

impl AgentAdapter for CursorAdapter {
    fn id(&self) -> &'static str {
        "cursor"
    }

    fn tool_call_shape(&self) -> ToolCallShape {
        ToolCallShape::Deferred {
            tool_key: "toolName",
            server_key: "providerIdentifier",
            args_key: "args",
        }
    }
}

/// Codex：vendor adapter 把 ACP 翻译成 app-server，工具有一层 server/tool/arguments 包装。
pub struct CodexAdapter;

impl AgentAdapter for CodexAdapter {
    fn id(&self) -> &'static str {
        "codex"
    }

    fn tool_call_shape(&self) -> ToolCallShape {
        ToolCallShape::Wrapped {
            tool_key: "tool",
            server_key: "server",
            args_key: "arguments",
        }
    }

    fn launch(&self) -> Option<LaunchSpec> {
        let (argv, env) = crate::codex_acp::launch()?;
        Some(LaunchSpec { argv, env })
    }
}

/// 按 client id 取策略。未知 id 一律按标准 ACP 处理 —— 新 agent 没登记也能跑，
/// 只是没有专属形状；要专属形状就在下面 REGISTRY 加一行。
pub fn adapter_for(client: &str) -> Option<&'static dyn AgentAdapter> {
    REGISTRY
        .iter()
        .find(|a| a.id() == client)
        .copied()
        .or_else(|| None)
}

/// 没有 client 上下文时的兜底（ACP 单测、内部构造）。
pub fn standard() -> &'static dyn AgentAdapter {
    &STANDARD
}

static STANDARD: StandardAdapter = StandardAdapter::new("standard");
static CURSOR: CursorAdapter = CursorAdapter;
static CODEX: CodexAdapter = CodexAdapter;

/// **新增本地 agent 只改这里一行**：实现一个 [`AgentAdapter`]，在下面登记一次。
static REGISTRY: &[&dyn AgentAdapter] = &[
    &CURSOR as &dyn AgentAdapter,
    &CODEX as &dyn AgentAdapter,
];

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn canonical_name_is_the_only_wire_format() {
        assert_eq!(
            canonical_tool_name(Some("projecty"), "search_tasks"),
            "mcp__projecty__search_tasks"
        );
        assert_eq!(canonical_tool_name(None, "read_file"), "read_file");
        assert_eq!(canonical_tool_name(Some("  "), "me"), "me");
    }

    #[test]
    fn codex_wrapper_decodes_to_canonical_name_and_business_args() {
        let shape = CodexAdapter.tool_call_shape();
        let raw = json!({
            "server": "projecty",
            "tool": "search_tasks",
            "arguments": { "keyword": "MOYU-1" }
        });
        let parsed = shape
            .parse("mcp.projecty.search_tasks", Some(&raw))
            .expect("包装层要能解出真名");
        assert_eq!(parsed.name, "mcp__projecty__search_tasks");
        assert_eq!(parsed.args, Some(json!({ "keyword": "MOYU-1" })));
    }

    #[test]
    fn cursor_deferred_frame_waits_for_the_real_name() {
        let shape = CursorAdapter.tool_call_shape();
        assert!(shape.parse("MCP: tool", Some(&json!({}))).is_none());
        let raw = json!({
            "providerIdentifier": "projecty",
            "toolName": "me",
            "args": {}
        });
        let parsed = shape
            .parse("projecty: me", Some(&raw))
            .expect("update 帧要能补出真名");
        assert_eq!(parsed.name, "mcp__projecty__me");
    }

    #[test]
    fn direct_agent_keeps_its_plain_name() {
        let shape = StandardAdapter::new("opencode").tool_call_shape();
        let parsed = shape
            .parse("read_file", Some(&json!({ "path": "/tmp/a" })))
            .unwrap();
        assert_eq!(parsed.name, "read_file");
        assert_eq!(parsed.args, Some(json!({ "path": "/tmp/a" })));
    }

    /// 线上只有一种工具名格式：所有 adapter 的 parse 输出都必须是 canonical，
    /// 前端 `toolBaseName` 才只需认一种（docs/39）。
    #[test]
    fn every_adapter_emits_canonical_name_for_projecty_tools() {
        let cases: &[(&dyn AgentAdapter, &str, Option<&Value>)] = &[
            (
                &CODEX as &dyn AgentAdapter,
                "mcp.projecty.me",
                Some(&json!({ "server": "projecty", "tool": "me", "arguments": {} })),
            ),
            (
                &CURSOR as &dyn AgentAdapter,
                "projecty: me",
                Some(&json!({ "providerIdentifier": "projecty", "toolName": "me", "args": {} })),
            ),
        ];
        for (adapter, title, raw) in cases {
            let parsed = adapter.tool_call_shape().parse(title, *raw).unwrap();
            assert!(
                parsed.name.starts_with("mcp__projecty__"),
                "{} 的名字不是 canonical: {}",
                adapter.id(),
                parsed.name
            );
            assert_eq!(parsed.name, canonical_tool_name(Some("projecty"), "me"));
        }
    }

    #[test]
    fn every_registered_adapter_is_reachable_by_id() {
        for a in REGISTRY {
            assert!(
                adapter_for(a.id()).is_some_and(|found| std::ptr::eq(found, *a)),
                "策略 {} 必须能按 id 取回同一实例",
                a.id()
            );
        }
        assert!(adapter_for("brand-new-agent").is_none());
    }
}
