//! 「ask_user 选项卡被点了」的共同骨架 —— 三家只差两件事：**payload 从哪个字段来**、
//! **卡怎么重画**（飞书 / 企微各一套 schema；钉钉默认卡没有按钮，重画就是回一句话）。
//!
//! 以前这份逻辑在三个 `bot.rs` 里各写一遍（90 / 95 / 44 行），已经漂过：飞书漏了
//! 「qid 为空先告警」以外的分支收敛、钉钉不做「已答过」的回写。现在只留一条：
//! 认 `action` → 一次性取题（`question_take`）→ 先捞标题再 resolve → 重画卡 →
//! 重画失败退回说一句话。多写一份就会再漂一次（2026-10-29 审计）。

use std::future::Future;

use anyhow::Result;
use serde_json::Value;

use super::flow::short_of;
use super::state::{ImState, TakeOutcome};
use crate::json;
use crate::status::Status;

/// 一个选项按钮的业务值：`{action:"ask", qid, choice}`。
/// `choice` 永远是**原文 label**（不是按钮上那个序号）—— 模型拿到的是完整选项，
/// 群里用文字答也是按 label 匹配的（`state::match_option`）。
pub fn ask_value(qid: &str, choice: &str) -> Value {
    serde_json::json!({ "action": "ask", "qid": qid, "choice": choice })
}

/// 「已选」卡上那个按钮的业务值：再点一次只回「你选过什么」，不再动题表。
pub fn done_value(qid: &str, chosen: &str) -> Value {
    serde_json::json!({ "action": "done", "qid": qid, "choice": chosen })
}

/// 卡要变成什么样 —— 平台侧负责翻成自己的卡片 JSON。
pub enum Redraw<'a> {
    /// 答上了：标题（原来问的是什么）+ 选中的选项 + qid。
    Answered {
        title: &'a str,
        chosen: &'a str,
        qid: &'a str,
    },
    /// 答过 / 被收掉 / 不是本机发的题：只回「已经答过了」。
    Late { qid: &'a str, chosen: &'a str },
}

/// 平台侧唯一要实现的东西。
pub trait AskCard: Clone + Send + Sync + 'static {
    /// 把那张卡换成 [`Redraw`] 描述的样子。没有卡可换的平台（钉钉）就当发一句话。
    fn redraw<'a>(&'a self, what: Redraw<'a>) -> impl Future<Output = Result<()>> + Send + 'a;
    /// 卡换不了时的兜底：主动说一句话，别让人对着「点了没反应」发呆。
    fn say<'a>(&'a self, text: &'a str) -> impl Future<Output = Result<()>> + Send + 'a;
}

/// 处理一次卡片回调。`payload` = 按钮上挂的业务值（三家字段不同，由 bot 侧取出来）。
///
/// `clicker` = 点按钮的人的平台 id（飞书 open_id / 企微 userid）—— 群里选项卡只认
/// 发起这道题的人答；别人点了回一句提示、题留在表里，发起人还能接着点。
/// 钉钉按钮回调拿不到身份 ⇒ 传空串放行（它的真答题走文字兜底那条路）。
pub async fn handle<C: AskCard>(
    state: &ImState,
    status: &Status,
    channel: C,
    payload: &Value,
    chat_id: &str,
    clicker: &str,
) {
    let action = json::text(payload, "action");
    let qid = json::text(payload, "qid").trim().to_owned();
    let choice = json::text(payload, "choice").trim().to_owned();

    // 「已选」卡上的按钮：把**你选的是哪个**再说一遍，题表已经摘过了，别再动。
    if action == "done" {
        if let Err(e) = channel
            .redraw(Redraw::Late {
                qid: &qid,
                chosen: &choice,
            })
            .await
        {
            tracing::warn!(qid, chat_id, error = %format!("{e:#}"), "更新「已答过」卡片失败");
        }
        return;
    }
    if action != "ask" {
        tracing::debug!(
            chat_id,
            action,
            "卡片回调不是 ask_user 选项卡（老卡片？），忽略"
        );
        return;
    }
    if qid.is_empty() || choice.is_empty() {
        tracing::warn!(chat_id, "ask 卡回调缺 qid/choice，忽略");
        return;
    }

    // `question_take` 取出的是 run_id（查标题用）—— 顺带把表项摘掉，一道题只答一次。
    // `resolve_question` 的 key 仍是 qid 本身。
    let run_id = match state.question_take(&qid, clicker) {
        TakeOutcome::Taken(run_id) => run_id,
        TakeOutcome::NotAsker => {
            // 不是发起人点的：题还在表里，别 resolve、别把卡画成「已答过」，
            // 回一句话说清谁有权答（静默不回的话路人点了没反应，发起人也不知道要自己点）。
            if let Err(e) = channel
                .say("这道题是发起人提问的，请 TA 本人点选。")
                .await
            {
                tracing::warn!(qid, chat_id, error = %format!("{e:#}"), "提示非发起人失败");
            }
            return;
        }
        TakeOutcome::Gone => {
            // 点过了 / 被收掉 / 不是本机发的：**必须回一张「已答过」的卡** ——
            // 静默返回的话卡片一直是一排可点的按钮，人很容易再点一个（2026-10-27 用户报的）。
            tracing::info!(
                qid,
                chat_id,
                "ask 卡回调：qid 不在表里（已答过 / 被收掉 / 不是本机发的），换成「已答过」卡"
            );
            if let Err(e) = channel
                .redraw(Redraw::Late {
                    qid: &qid,
                    chosen: "",
                })
                .await
            {
                tracing::warn!(qid, error = %format!("{e:#}"), "更新「已答过」卡片失败");
            }
            return;
        }
    };

    // 重画后的卡还得显示「原来问的是什么」⇒ resolve 之前先把标题捞出来（resolve 会摘条目）。
    let title = status
        .approvals_for(&run_id)
        .into_iter()
        .find(|a| a.id == qid)
        .map(|a| a.summary)
        .unwrap_or_default();
    if !status.resolve_question(&qid, choice.clone()) {
        tracing::warn!(qid, "ask 卡回调：resolve_question 返回 false（条目已被收）");
        return;
    }
    tracing::info!(qid, choice = %short_of(&choice, 30), "群成员答了一道 ask_user 题");

    if let Err(e) = channel
        .redraw(Redraw::Answered {
            title: &title,
            chosen: &choice,
            qid: &qid,
        })
        .await
    {
        // 飞书：卡超 14 天 / 没开 `update_multi`；企微：回调后 5 秒窗口过了。
        tracing::warn!(qid, chat_id, error = %format!("{e:#}"), "更新选项卡失败，退回发一条文本");
        let _ = channel.say(&format!("已选：{choice}，接着做。")).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// 假通道：记下「卡被画成什么样」「额外说了什么话」。
    #[derive(Clone, Default)]
    struct Recorder(Arc<Mutex<Vec<String>>>);

    impl Recorder {
        fn lines(&self) -> Vec<String> {
            self.0.lock().unwrap().clone()
        }
    }

    #[allow(clippy::manual_async_fn)]
    impl AskCard for Recorder {
        fn redraw<'a>(&'a self, what: Redraw<'a>) -> impl Future<Output = Result<()>> + Send + 'a {
            async move {
                let line = match what {
                    Redraw::Answered { title, chosen, qid } => {
                        format!("answered|{qid}|{title}|{chosen}")
                    }
                    Redraw::Late { qid, chosen } => format!("late|{qid}|{chosen}"),
                };
                self.0.lock().unwrap().push(line);
                Ok(())
            }
        }

        fn say<'a>(&'a self, text: &'a str) -> impl Future<Output = Result<()>> + Send + 'a {
            async move {
                self.0.lock().unwrap().push(format!("say|{text}"));
                Ok(())
            }
        }
    }

    /// 测试用的发起人 id —— 题卡只认他答。
    const ASKER: &str = "ou_asker";

    /// 真开一道题，返回 qid（qid 由全局计数生成，测试不能预判，只能拿回来用）。
    fn question(status: &Status, state: &ImState, title: &str) -> String {
        let (qid, _rx) = status.request_question_doc(
            "run-1",
            title,
            vec![
                crate::assistant::approval::AskOption::new("方案 A", "快"),
                crate::assistant::approval::AskOption::new("方案 B", "稳"),
            ],
            None,
        );
        state.question_register_in_chat(
            &qid,
            "run-1",
            "bot-1",
            "chat-1",
            ASKER,
            &["方案 A".to_owned(), "方案 B".to_owned()],
        );
        qid
    }

    #[tokio::test]
    async fn a_click_answers_redraws_and_is_only_taken_once() {
        let status = Status::new(&[]);
        let state = ImState::default();
        let qid = question(&status, &state, "选哪条路？");
        let rec = Recorder::default();

        handle(
            &state,
            &status,
            rec.clone(),
            &ask_value(&qid, "方案 B"),
            "chat-1",
            ASKER,
        )
        .await;

        assert_eq!(
            rec.lines(),
            vec![format!("answered|{qid}|选哪条路？|方案 B")],
            "答上了 ⇒ 重画一张带标题和选项的卡，别再补话"
        );
        assert!(status.approvals_for("run-1").is_empty(), "答完要把条目摘掉");

        // 再点一次：不能当答案吃掉，只能回「已答过了」。
        handle(
            &state,
            &status,
            rec.clone(),
            &ask_value(&qid, "方案 B"),
            "chat-1",
            ASKER,
        )
        .await;
        assert_eq!(
            rec.lines()[1],
            format!("late|{qid}|"),
            "第二次点击只换卡，不再喂给 agent"
        );
        assert_eq!(rec.lines().len(), 2);
    }

    #[tokio::test]
    async fn the_done_button_repeats_the_choice_without_touching_the_table() {
        let status = Status::new(&[]);
        let state = ImState::default();
        let rec = Recorder::default();

        handle(
            &state,
            &status,
            rec.clone(),
            &done_value("ap-1", "方案 A"),
            "chat-1",
            ASKER,
        )
        .await;

        assert_eq!(rec.lines(), vec!["late|ap-1|方案 A".to_owned()]);
    }

    #[tokio::test]
    async fn a_payload_without_qid_or_choice_is_ignored() {
        let status = Status::new(&[]);
        let state = ImState::default();
        let rec = Recorder::default();

        handle(
            &state,
            &status,
            rec.clone(),
            &ask_value("", "方案 A"),
            "chat-1",
            ASKER,
        )
        .await;
        handle(
            &state,
            &status,
            rec.clone(),
            &ask_value("ap-1", ""),
            "chat-1",
            ASKER,
        )
        .await;
        handle(
            &state,
            &status,
            rec.clone(),
            &serde_json::json!({ "action": "run", "rid": "x" }),
            "chat-1",
            ASKER,
        )
        .await;

        assert!(rec.lines().is_empty(), "缺料 / 不是 ask 卡 ⇒ 什么都不画");
    }

    #[tokio::test]
    async fn a_failed_redraw_falls_back_to_one_sentence() {
        /// 卡怎么都画不上的平台。
        #[derive(Clone)]
        struct Blind(Arc<Mutex<Vec<String>>>);

        #[allow(clippy::manual_async_fn)]
        impl AskCard for Blind {
            fn redraw<'a>(
                &'a self,
                _what: Redraw<'a>,
            ) -> impl Future<Output = Result<()>> + Send + 'a {
                async move { Err(anyhow::anyhow!("卡接口 500")) }
            }

            fn say<'a>(&'a self, text: &'a str) -> impl Future<Output = Result<()>> + Send + 'a {
                async move {
                    self.0.lock().unwrap().push(text.to_owned());
                    Ok(())
                }
            }
        }

        let status = Status::new(&[]);
        let state = ImState::default();
        let qid = question(&status, &state, "选哪条路？");
        let said = Arc::new(Mutex::new(Vec::new()));

        handle(
            &state,
            &status,
            Blind(said.clone()),
            &ask_value(&qid, "方案 A"),
            "chat-1",
            ASKER,
        )
        .await;

        assert_eq!(
            said.lock().unwrap().clone(),
            vec!["已选：方案 A，接着做。".to_owned()],
            "卡画不上也得让人看见选了啥"
        );
    }
}
