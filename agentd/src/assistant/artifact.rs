//! 工具**产物声明**：工具在成功的 `ToolOutput` 里附一个结构化块，告诉工程侧
//! 「我造了个文件在 path」，界面据此在工具行出缩略图 / 可点签、点开去右栏预览。
//!
//! 为什么是结构化契约，而不是解析结果文案（2026-11-16 用户质疑「硬编码匹配字符串」）：
//! - **不认工具名**：任何工具（内置或以后接的）只要遵循约定就能声明产物，不用改白名单；
//! - **不依赖文案**：提示语会改、会翻译、会被改写，JSON key 不会；
//! - **路径精确**：从字段直取，不会被中文冒号 / 全角标点 / 换行截断。
//!
//! 这个块是**模型可见**的（各 provider 把 `Json` 块按 `value.to_string()` 发给模型）——
//! 正好，模型也因此知道产物落在哪；但它**不进** `ToolCallRecord.result`
//! （主循环只收 `as_text()` 那几段），所以界面上那行结果预览仍是干净的人话。
//!
//! 跟「工具**读**了哪个文件」（`mark_tool_image`，路径从入参 `path` 取、防读盘后门）是两回事：
//! 这里是工具**造**了哪个文件，路径由工具自己写进结果、后端签发的，语义不同。

use rig::message::ToolResultContent;
use rig::tool::ToolOutput;
use serde_json::json;

/// 命名空间 + 键：嵌套两层，避免跟任何工具自己的业务 JSON 结果撞车。
const NS: &str = "__projecty";
const KEY: &str = "artifact";

/// 造一段「给人/模型看的文本 + 产物声明」的 `ToolOutput`。
///
/// `text` 照旧是成功描述，`artifact_path` 是工具刚写好的文件绝对路径（或相对工作目录的路径）。
pub(crate) fn output_with_artifact(text: String, artifact_path: &str) -> ToolOutput {
    ToolOutput::content(vec![
        ToolResultContent::text(text),
        ToolResultContent::json(json!({ NS: { KEY: artifact_path } })),
    ])
    .expect("两段内容都非空，content() 不会失败")
}

/// 从工具结果的内容块里找产物声明路径。没有声明就返回 None。
pub(crate) fn artifact_path(content: &[ToolResultContent]) -> Option<String> {
    content
        .iter()
        .filter_map(|c| c.as_json())
        .find_map(|v| v.get(NS)?.get(KEY)?.as_str().map(str::to_owned))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artifact_declaration_roundtrips() {
        let out = output_with_artifact("已生成：/tmp/a.png".to_owned(), "/tmp/a.png");
        // 文本块照旧在（模型 / 界面预览看得见）。
        assert!(out.as_text().is_none(), "两个块时 as_text 为 None，但内容都在");
        let blocks = out.into_content();
        assert_eq!(blocks.len(), 2);
        assert_eq!(artifact_path(&blocks).as_deref(), Some("/tmp/a.png"));
    }

    #[test]
    fn unrelated_json_never_looks_like_an_artifact() {
        // 别的工具返回自己的 JSON 结果，哪怕带个 artifact 字段也不能误认 ——
        // 必须有我们的命名空间。
        let other = ToolOutput::json(json!({ "artifact": "/tmp/not-ours.png" }));
        assert!(artifact_path(&other.into_content()).is_none());
        let nested = ToolOutput::json(json!({ "__projecty": { "other": "/tmp/x" } }));
        assert!(artifact_path(&nested.into_content()).is_none());
    }
}
