//! 群机器人会话**专属**的 IM 工具 —— 只对「群里的那条会话」（`thread_id` 以 `im-` 开头）
//! 才注册，用户在Projecty里正常聊天时**不给**（2026-10-23 用户拍板：正常会话不该加载这些）。
//!
//! 为什么按会话来源分流：这些工具的存在前提是「这轮 agent 是被一个群 @ 起来的」——
//! `im_fetch_history` 要靠 `run_id` 反查到「这次 run 是哪个机器人哪个群」
//! （`ImState::run_lookup`），普通工作台会话没登记过，给了也只会回「拉不到」。
//!
//! 平台差异由 `PlatformHandle` 吃掉：飞书有「拉群历史」REST，企微没有 ⇒ 企微侧
//! `fetch_history` 恒回空，工具如实告诉 agent「拉不到」，agent 自己想办法（问群里要上下文）。

use rig::message::ToolName;
use rig::tool::{DynamicTool, ToolOutput};
use serde_json::{Value, json};

use super::local::ToolCtx;
use super::prompts;

/// 造 `im_fetch_history` 工具。跟 `local::tools` 同一个 `ToolCtx`
/// （需要里面的 status / run_id / im）。
pub fn fetch_history_tool(ctx: ToolCtx) -> DynamicTool {
    DynamicTool::new(
        ToolName::new("im_fetch_history").expect("工具名非空"),
        prompts::DESC_IM_FETCH_HISTORY,
        json!({
            "type": "object",
            "properties": {
                "limit": {
                    "type": "integer",
                    "description": "拉多少条（默认 20，最多 100）",
                    "minimum": 1,
                    "maximum": 100
                }
            }
        }),
        move |args: Value| {
            let ctx = ctx.clone();
            Box::pin(async move { run(&ctx, &args).await })
        },
    )
}

async fn run(ctx: &ToolCtx, args: &Value) -> Result<ToolOutput, rig::tool::ToolExecutionError> {
    let limit = crate::json::num(args, "limit", 20).clamp(1, 100) as u32;
    // 没登记过（不是群机器人会话 / 桥还没接上）⇒ 如实回「拉不到」，别让 agent 干等。
    let Some(im) = ctx.im.as_deref() else {
        return Ok(ToolOutput::text("拉不到群历史：这轮不在群会话里。"));
    };
    let Some(rc) = im.run_lookup(&ctx.run_id) else {
        return Ok(ToolOutput::text(
            "拉不到群历史：这轮执行没在群里登记过（可能已结束 / 不是群触发的）。",
        ));
    };
    let msgs = rc
        .handle
        .fetch_history(&rc.chat_id, limit)
        .await
        .map_err(|e| rig::tool::ToolExecutionError::invalid_args(format!("拉群历史失败：{e:#}")))?;
    if msgs.is_empty() {
        return Ok(ToolOutput::text(
            "拉不到群历史（这个平台没有拉群历史的接口，或群里还没有消息）。直接问群里要上下文。",
        ));
    }
    // 排版成「[MM-DD HH:mm] 发言人: 内容」一行一条（跟入口 prompt 里那份一个格式）。
    let mut lines: Vec<String> = Vec::with_capacity(msgs.len());
    for m in &msgs {
        if m.sender_type == "app" || m.text.trim().is_empty() {
            continue; // 机器人自己发的、空消息不进历史
        }
        let ts = chrono::DateTime::from_timestamp_millis(m.create_time_ms)
            .map(|t| {
                t.with_timezone(&chrono::Local)
                    .format("%m-%d %H:%M")
                    .to_string()
            })
            .unwrap_or_default();
        lines.push(format!("[{ts}] {}: {}", m.sender_id, m.text.trim()));
    }
    if lines.is_empty() {
        return Ok(ToolOutput::text(
            "拉到了历史，但全是机器人自己发的 / 空消息，没有有效内容。",
        ));
    }
    Ok(ToolOutput::text(format!(
        "群里最近 {} 条讨论：\n{}",
        lines.len(),
        lines.join("\n")
    )))
}
