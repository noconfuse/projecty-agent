//! `ask_user` 工具 —— agent 的 **开工前澄清**出口。
//!
//! 设计哲学：弹一张选项卡会打断用户，所以它不是普通的提问方式。正文里想问一句、
//! 想提建议，直接写就行；只有「这一轮要执行的任务上下文不清晰、自己查不清、
//! 问清楚之后能明显更准确地把活做对」时才调用它。
//! 它**不是收尾问卷**：活干完了该给结论和建议，直接写在正文里，不要出题让用户选
//! 「下一步做什么」（2026-11-08 用户报：每轮结尾都来一张 ask_user，答完又总结一遍；
//! 主因在系统提示词的正向条件和本工具的返回语，不在任何一处用户输入）。
//! 什么时候用、什么时候不用的完整判据见 `prompts::DESC_ASK_USER` 与 `PREAMBLE`。
//!
//! 机制照搬 approvals 那套挂起/唤醒：调用了 ⇒ 挂起，把问题 + 选项推进 `approvals`
//! 队列（`ApprovalInfo.options` 非空标记它是「问答题」），前端渲染成**选项卡**，
//! 用户点一个 ⇒ `/api/ask/resolve` 把选中 label 喂回 tool result，agent 继续。
//!
//! 三条边界：
//! - **无人值守没人答** ⇒ `approval::ask_user` 直接回 `None`（挂卡白等是最差结果）；
//! - **用户点了 × / 停止** ⇒ 也回 `None`，工具告诉模型「没答，停在这里」—— 问不到不该把
//!   整轮搞挂，但没答也不等于同意，不能替他拍板往下做（这条在 `prompts::PREAMBLE` 里，
//!   所有内置 agent 通用，不在这儿按调用点各写一套）。
//!   ⚠️ **没有超时**（2026-11-15 起，2026-11-25 扩到所有卡）：授权卡 / 选项卡一律
//!   常驻等人答，答之前一直有效，别给任何一类补判死时刻；
//! - **跟确认框互不干扰**：答题走 String 通道，确认框走 bool 通道（`"true".parse()` 还原），
//!   两类条目在同一个 `approvals` 表里靠 `options` 是否为空区分渲染。

use rig::message::ToolName;
use rig::tool::{DynamicTool, ToolOutput};
use serde_json::{Value, json};

use super::local::ToolCtx;
use super::prompts;
use crate::json;

/// 造 `ask_user` 工具。跟 `local::tools` 同一个 `ToolCtx`（只需要里面的 status + run_id）。
pub fn tool(ctx: ToolCtx) -> DynamicTool {
    DynamicTool::new(
        ToolName::new("ask_user").expect("工具名非空"),
        prompts::DESC_ASK_USER,
        json!({
            "type": "object",
            "properties": {
                "title": { "type": "string", "description": "一句话问题（≤ 20 字）" },
                "doc": {
                    "type": "string",
                    "description": "可选：随题挂一份**要人看的文档**的路径（先立方案范式里就是方案文档）。给了它，选项卡上会出现可点的一行，点了在右侧工作区打开全文 —— 拍板要看依据，别让人只凭标题猜。"
                },
                "options": {
                    "type": "array",
                    "description": "2-4 个互斥选项；第一个放最推荐的（label 后缀「（推荐）」）",
                    "minItems": 2,
                    "maxItems": 4,
                    "items": {
                        "type": "object",
                        "properties": {
                            "label": {
                                "type": "string",
                                "description": "选项本身（≤ 10 字，按钮就那么宽）"
                            },
                            "desc": {
                                "type": "string",
                                "description": "这选项的说明：选完会怎样 / 为什么推荐它（≤ 20 字，可留空）"
                            }
                        },
                        "required": ["label"]
                    }
                }
            },
            "required": ["title", "options"]
        }),
        move |args: Value| {
            let ctx = ctx.clone();
            Box::pin(async move { run(&ctx, &args).await })
        },
    )
}

/// 一个选项：新形状是 `{label, desc}`，老形状是纯字符串（模型偶尔照老 schema 写）。
/// `title` / `text` / `value` 也认作 label —— 宁可宽容，也别因为键名把整道题吞掉。
fn parse_option(v: &Value) -> Option<super::approval::AskOption> {
    if let Some(s) = v.as_str() {
        let label = s.trim();
        return (!label.is_empty()).then(|| super::approval::AskOption::new(label, ""));
    }
    let label = json::first_text(v, &["label", "title", "text", "value"])?;
    let desc = json::opt_text(v, "desc").map(str::trim).unwrap_or("");
    Some(super::approval::AskOption::new(label, desc))
}

/// 把一张**选项卡**同步发到群里（`ask_user` / 云端写门阀共用）。
///
/// 入队后立刻按 `run_id` 反查「这轮是哪个机器人哪个群」，注册 qid→run / qid→群，
/// 再交给平台句柄送达：飞书 / 企微发真按钮卡；钉钉返回 `Inline`，由流式卡把
/// 标题 + 选项并进正文。发卡失败只记日志 —— 桌面端那张卡照常等人答。
pub(super) fn bridge_question_to_im(
    im: Option<&crate::im::ImState>,
    run_id: &str,
    qid: &str,
    title: &str,
    options: &[super::approval::AskOption],
) {
    if let Some(im) = im
        && let Some(rc) = im.run_lookup(run_id)
    {
        let handle = rc.handle.clone();
        let chat_id = rc.chat_id.clone();
        let asker = rc.asker.clone();
        // 这一句同时写 qid→run_id 和 qid→群（别再单独调 `question_register`，那是重复写）。
        // 群里认答案只按 **label** 匹配（文字 / 序号），描述不参与。
        let labels: Vec<String> = options.iter().map(|o| o.label.clone()).collect();
        im.question_register_in_chat(
            qid,
            run_id,
            &rc.bot_key,
            &rc.chat_id,
            &asker,
            &labels,
        );
        let (t, opts, id) = (title.to_owned(), options.to_vec(), qid.to_owned());
        tokio::spawn(async move {
            if let Err(e) = handle.send_ask(&chat_id, &t, &opts, &id).await {
                tracing::warn!(qid = %id, chat_id = %chat_id, error = %format!("{e:#}"), "选项卡发群失败");
            }
        });
    }
}

async fn run(ctx: &ToolCtx, args: &Value) -> Result<ToolOutput, rig::tool::ToolExecutionError> {
    // `title` 是主字段；`question` 认成别名（模型偶尔还是照老名字写）。
    let title = json::first_text(args, &["title", "question"])
        .ok_or_else(|| rig::tool::ToolExecutionError::invalid_args("缺 title"))?;
    // 描述挂在**每个选项**上（2026-10-26 用户纠正），顶层不再有 `desc`。
    let options: Vec<super::approval::AskOption> = json::array(args, "options")
        .iter()
        .filter_map(parse_option)
        .collect();
    if options.len() < 2 {
        return Err(rig::tool::ToolExecutionError::invalid_args(
            "options 至少要 2 个（不然没得选，直接干就行）",
        ));
    }
    // 随题的文档（先立方案范式的「方案全文」）：给了就带上，前端渲染成可点的一行。
    let doc = json::opt_text(args, "doc");

    // 群机器人会话：除了Projecty客户端的选项卡，**同时**把选项卡发到群里 —— 触发这轮的人
    // 在群里，不一定开着客户端。卡片回调（`handle_ask_callback`）按 qid resolve 同一个
    // `status.request_question_doc` 条目，两边谁答都算数（`resolve_question` 幂等）。
    // `ask_user` 的 `on_queued` 闭包会把 `im` 吃掉，没答时回话还要用 ⇒ 先留一份。
    let im_after = ctx.im.clone();
    let im_for_ask = ctx.im.clone();
    let run_id = ctx.run_id.clone();
    let ask_title = title.to_owned();
    let ask_options = options.clone();
    match super::approval::ask_user(
        &ctx.status,
        &ctx.run_id,
        title,
        options,
        doc.as_deref(),
        move |qid| {
            bridge_question_to_im(im_for_ask.as_deref(), &run_id, &qid, &ask_title, &ask_options)
        },
    )
    .await
    {
        Some(answer) => Ok(ToolOutput::text(format!("用户选了：{answer}"))),
        None => {
            // 用户点了 × / 停止 / **插话顶卡** / 这一轮被收掉：都走 None，但语义不同。
            // 关键区分（2026-11-23）：插话时工具是被 `dismiss_pending_for_steer` 唤醒的，
            // 而且插话先存进 inbox 再收卡、段界 drain 又在工具返回之后 —— 所以此刻
            // `has_pending_steers` 为真，说明用户**改口说了别的**，不是拒绝回答。
            // 这时若还说「停在这步别往下做」，紧接着段界注入的「插话，优先照办」就打架，
            // 模型容易先停下来复述问题。改成同向的一句，让它直接照插话推进。
            let rid = ctx.run_id.as_str();
            let steered = ctx.status.has_pending_steers(rid);
            // 群播报：题卡没有超时（2026-11-15），不会是「等满十分钟」；也别写
            // 「你回一句我就接着做」—— 题已经撤了，那句做不到。
            // ⚠️ 被停止时不发 —— 那一轮正在收尾，多说一句是噪音。
            // ⚠️ 别用上面那个 `run_id`：它已经被 `on_queued` 闭包移走了，用 `ctx.run_id`。
            if !ctx.status.stop_requested(rid)
                && let Some(rc) = im_after.as_deref().and_then(|im| im.run_lookup(rid))
            {
                let (handle, chat_id) = (rc.handle.clone(), rc.chat_id.clone());
                let note = if steered {
                    "用户改口说了别的，我按新说的接着做。"
                } else {
                    "这道题没答，先停在这儿。要继续说一句。"
                };
                tokio::spawn(async move {
                    let _ = handle.send_text(&chat_id, note).await;
                });
            }
            Ok(ToolOutput::text(if steered {
                "用户没有回答这道题，而是插话说了别的（内容见紧接着注入的插话）。\
                 这不是拒绝，也别再停在原问题上等答复；照插话办，别就同一件事重复问。"
            } else {
                "用户没回答。没答不是同意：停在这一步，把已经查到的整理清楚、\
                 说清停在哪个问题上，别自己往下做，也别就同一件事连环问。"
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 云端写门阀的选项卡也要走 `ask_user` 那条群桥：按 run_id 找到原群、按 qid 登记，
    /// 群成员点「允许」/「拒绝」后才能 resolve 同一张卡（docs/36 C8）。
    #[tokio::test]
    async fn cloud_write_card_registers_in_the_originating_chat() {
        let status = crate::status::Status::new(&["c".into()]);
        let im = std::sync::Arc::new(crate::im::ImState::default());
        let cfg: crate::config::FeishuConfig = serde_json::from_str(
            r#"{"app_id":"cli_x","app_secret":"s","connection":"测试连接"}"#,
        )
        .expect("机器人配置要能反序列化");
        let handle = crate::im::PlatformHandle::Feishu(crate::im::feishu::api::FeishuApi::new(&cfg));
        im.run_register("run-im", "bot-1", "chat-1", "ou_asker", handle);

        let (qid, _rx) = status.request_cloud_write("run-im", "任务 · 新增", None, true, None);
        let options = crate::assistant::approval::cloud_write_options(true);
        bridge_question_to_im(Some(&im), "run-im", &qid, "任务 · 新增", &options);

        assert_eq!(
            im.question_take(&qid, "ou_asker"),
            crate::im::state::TakeOutcome::Taken("run-im".to_owned()),
            "发起人群里点门阀卡要能消费这张题"
        );
        assert_eq!(
            status
                .approvals_for("run-im")
                .first()
                .map(|a| a.options.len()),
            Some(3),
            "群里那张卡就是桌面选项卡的同一条目（允许 / 始终允许 / 拒绝）"
        );
    }
}
