//! 「@ 即会话」的共同骨架：门禁 → 派活 → 登记 → spawn → 记一条执行记录。
//!
//! 三家平台（飞书 / 企微 / 钉钉）的入口只差三件事：**群绑定有没有**、**是不是单聊**、
//! **prompt 里要不要带群历史**。这些留在各自的 `bot.rs` 里，凑成 [`Step`] 交回来；
//! 「失败回几句话」「记几条执行记录」「什么时候登记 / 注销 run」全在这一处。
//!
//! 为什么必须收成一份：以前三家是复制粘贴的三段流程，已经漂过 ——
//! 2026-10-29 审计时「门禁没过」三家各回了两条消息（内层一句「没派成」、外层一句
//! 「处理失败」），钉钉的失败记录还漏了 `.with_rid`。一段逻辑有三个副本，改一处就会漏两处。

use std::future::Future;
use std::sync::Arc;
use std::time::Instant;

use anyhow::Result;

use crate::config::{AssistantSettings, Connection};
use crate::im::PlatformHandle;
use crate::im::run;
use crate::im::state::{ImRun, ImState};
use crate::status::Status;

/// 单聊里 @ 机器人时回的话 —— 群里才有「群 + 项目」可绑，三家同一句。
pub const SINGLE_CHAT_GUIDE: &str = "@ 派活得在群里用：把我拉进群，在Projecty客户端的机器人页给这个群绑个项目，然后群里 @ 我说要办的事。";

/// 把一句话送回**触发处**：飞书回在触发消息的线程里、企微回在回调帧上、钉钉发回群里
/// （单聊发给人）。抽成 trait 只为了让上面这段流程能被单测钉住 ——
/// 生产实现就是 [`PlatformHandle`]（见下面那个 `impl`），平台侧不用另写一套。
pub trait Channel: Clone + Send + Sync + 'static {
    fn reply<'a>(
        &'a self,
        trigger: &'a TriggerRef,
        text: &'a str,
    ) -> impl Future<Output = Result<()>> + Send + 'a;
}

impl Channel for PlatformHandle {
    fn reply<'a>(
        &'a self,
        trigger: &'a TriggerRef,
        text: &'a str,
    ) -> impl Future<Output = Result<()>> + Send + 'a {
        async move {
            // 跟 `handle.rs` 四个出站口同一个规矩：`chart` 围栏在群里没法画，翻成文字表格。
            // 这条是**被 @ 时的直接回话**，不走 `PlatformHandle`，所以得单独收一次。
            let text = crate::im::chart_text::to_plain(text);
            let text = text.as_ref();
            match self {
                Self::Feishu(api) => {
                    api.reply_text(&trigger.reply_to, text).await?;
                }
                Self::Wecom(h) => {
                    h.reply_text(&trigger.reply_to, text).await?;
                }
                Self::Dingtalk(api) => {
                    if trigger.is_group {
                        api.send_text(&trigger.chat_id, text).await?;
                    } else if !trigger.user_id.is_empty() {
                        api.send_o2o(&trigger.user_id, text).await?;
                    }
                }
            }
            Ok(())
        }
    }
}

/// 触发这次 @ 的「回话锚点」—— 三家能回话的位置不一样，由平台侧按事实填。
#[derive(Debug, Clone, Default)]
pub struct TriggerRef {
    pub chat_id: String,
    /// 飞书 = 触发消息的 `message_id`；企微 = 回调帧的 `req_id`；钉钉用不着。
    pub reply_to: String,
    /// 钉钉单聊的发送人 id（群里空着）。
    pub user_id: String,
    /// 钉钉：群消息发回群里，单聊只能私聊回。其余两家不看这个字段。
    pub is_group: bool,
}

/// 跑这三家机器人共用的东西（每个机器人任务建一份，事件里 clone）。
#[derive(Clone)]
pub struct Flow {
    pub state: Arc<ImState>,
    pub status: Arc<Status>,
    pub conn: Connection,
    pub api_url: String,
    pub assistant: AssistantSettings,
}

/// 这一次 @ 的定位信息（记录、登记、回话都要）。
pub struct Turn {
    /// 机器人的注册键（飞书 `app_id` / 企微 `wecom:<bot_id>` / 钉钉 `dingtalk:<client_id>`）。
    pub bot_key: String,
    pub chat_id: String,
    /// 幂等键：同一次 @ 的卡片 / 消息固定。
    pub rid: String,
    /// 用户原话（失败记录里写「哪件事」）。
    pub text: String,
    /// 发起人（@ 机器人的人）的平台 id —— 一路传到待答题，用来校验群里谁有权答选项卡。
    pub asker: String,
    pub trigger: TriggerRef,
}

/// 平台侧判完「这一句该怎么处理」的结果。
pub enum Step {
    /// 没干活（未绑定的群）：不响应、不留痕 —— 配置字段上的承诺。
    Ignore,
    /// 平台侧已经处理掉了（单聊回了引导话术 / 钉钉群里答了一道题）：记一条，不跑 agent。
    Handled(String),
    /// 起一轮完整 agent。
    Run(run::Ask),
}

/// 「这个群绑了哪个项目」的唯一查法 —— 三家必须同一个口径。
///
/// `chat_id` **两边都 trim**：配置里手抄群 id 多打一个空格，不能就变成「@ 了没反应」
/// （以前只有钉钉 trim 了配置那侧）。
pub fn find_binding<'a, T: crate::config::GroupBind>(
    groups: &'a [T],
    chat_id: &str,
) -> Option<&'a T> {
    let want = chat_id.trim();
    groups.iter().find(|g| g.chat_id().trim() == want)
}

/// 群里 @ 机器人那句话，翻成喂给 agent 的 prompt —— **三家一份模板**。
///
/// 以前是三份复制粘贴，漂出来的差异只剩一个真实原因：**有没有群历史**（只有飞书有
/// 拉群历史的 API）。所以「没说话时让 agent 干什么」跟着 `context` 走，别的都一样。
///
/// - `context`：@ 之前的群历史（形如「群里最近 N 条讨论：…」，没有就传空串）；
/// - `who`：发言人（各家的显示名规则不同，由调用方算好）；
/// - `text`：用户原话（可以带空白，这里统一 trim）；
/// - `project_id`：这个群绑定的Projecty项目。
pub fn mention_prompt(context: &str, who: &str, text: &str, project_id: &str) -> String {
    let tail = format!("这个群绑定的Projecty项目：{project_id}");
    let text = text.trim();
    if !text.is_empty() {
        return format!("{context}群成员 {who} 说：{text}\n\n{tail}");
    }
    // 只 @ 了一下没说话：有历史就让它从讨论里找话题，没历史就让它问一句要办啥。
    let ask = if context.is_empty() {
        "问一句「要办啥？」"
    } else {
        "你可以从上面的讨论里找值得跟进的点回应，或者问一句「要办啥？」。"
    };
    format!("{context}群成员 {who} 在群里 @ 了你一下，没说话。{ask}\n\n{tail}")
}

/// 执行记录 / 任务上「谁说的」—— 三家同一个说法。
pub fn actor_of(who: &str) -> String {
    format!("群成员 {who}")
}

/// 群会话的标题（首次建会话时用）：拿原话前 30 字，三家同一个截法。
pub fn title_of(text: &str) -> String {
    format!("群会话 · {}", short_of(text, 30))
}

/// 跑一次 @：`step` 只负责平台特判 + 凑 [`run::Ask`]，剩下的都在这儿。
pub async fn mention<C, F, Fut>(flow: Flow, channel: C, turn: Turn, step: F)
where
    C: Channel,
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<Step>>,
{
    let started = Instant::now();
    match step().await {
        Ok(Step::Ignore) => {}
        Ok(Step::Handled(detail)) => flow.record(&turn, ImRun::since("run", detail, None, started)),
        Ok(Step::Run(ask)) => {
            match run::prepare(
                &flow.status,
                &flow.conn,
                &flow.assistant,
                &flow.api_url,
                ask,
            ) {
                Ok(run::Ready::Skip(why)) => {
                    // 「不用跑」也是人话：原样回给群里，记一条「跳过」。
                    let _ = channel.reply(&turn.trigger, &why).await;
                    flow.record(
                        &turn,
                        ImRun::since("run", format!("跳过：{why}"), None, started),
                    );
                }
                Ok(run::Ready::Go(plan)) => flow.launch(&turn, plan),
                Err(e) => flow.fail(&turn, &channel, e, started).await,
            }
        }
        Err(e) => flow.fail(&turn, &channel, e, started).await,
    }
}

impl Flow {
    /// 门禁没过：**只记一条、只回一条** —— 这就是三家以前各回两条的那个点。
    async fn fail<C: Channel>(&self, turn: &Turn, channel: &C, e: anyhow::Error, started: Instant) {
        let why = format!("{e:#}");
        tracing::warn!(chat_id = %turn.chat_id, error = %why, "群会话门禁没过");
        self.record(
            turn,
            ImRun::since(
                "run",
                format!("「{}」", short_of(&turn.text, 30)),
                Some(why.clone()),
                started,
            ),
        );
        let _ = channel
            .reply(&turn.trigger, &format!("处理失败：{why}"))
            .await;
    }

    /// 这一条记录属于哪个群、哪次 @。
    fn record(&self, turn: &Turn, run: ImRun) {
        self.state.record(
            &turn.bot_key,
            run.with_chat(turn.chat_id.clone())
                .with_rid(turn.rid.clone()),
        );
    }

    /// 起跑：登记 run（`ask_user` 桥要按 run_id 找回群）→ spawn → 跑完记一条结果。
    fn launch(&self, turn: &Turn, plan: run::Plan) {
        let run_id = plan.run_id.clone();
        self.state.run_register(
            &run_id,
            &turn.bot_key,
            &turn.chat_id,
            &turn.asker,
            plan.handle.clone(),
        );
        let brief = plan.brief.clone();
        let state = self.state.clone();
        let bot_key = turn.bot_key.clone();
        let chat_id = turn.chat_id.clone();
        let started = Instant::now();
        tokio::spawn(async move {
            let done = run::go(plan, Some(state.clone())).await;
            state.run_unregister(&run_id);
            state.record(
                &bot_key,
                ImRun::since(
                    "run",
                    format!("「{brief}」· {}", if done.ok { "成功" } else { "失败" }),
                    (!done.ok).then(|| done.summary.clone()),
                    started,
                )
                .with_chat(chat_id)
                .with_run(done.run_id, done.thread_id),
            );
        });
    }
}

/// 记录 / 标题里的引用短句：截 `n` 字，超了补省略号。
///
/// ⚠️ 实现只有一份（[`crate::text::clip`]）；这里是给「群里报引用」这个语义留的名字。
pub fn short_of(s: &str, n: usize) -> String {
    crate::text::clip(s, n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// 假通道：把「发给群里的每一句话」记在内存里。
    #[derive(Clone, Default)]
    struct Recorder(Arc<Mutex<Vec<String>>>);

    impl Recorder {
        fn sent(&self) -> Vec<String> {
            self.0.lock().unwrap().clone()
        }
    }

    impl Channel for Recorder {
        fn reply<'a>(
            &'a self,
            _trigger: &'a TriggerRef,
            text: &'a str,
        ) -> impl Future<Output = Result<()>> + Send + 'a {
            async move {
                self.0.lock().unwrap().push(text.to_owned());
                Ok(())
            }
        }
    }

    fn flow() -> Flow {
        Flow {
            state: Arc::new(ImState::default()),
            status: Arc::new(Status::new(&[])),
            // workdir 空着 / 助手没配 Key ⇒ prepare 一定不过，测试不碰网络也不起进程。
            conn: serde_json::from_str(r#"{"name":"测试连接","api_key":"k"}"#)
                .expect("测试连接要能反序列化"),
            api_url: "http://127.0.0.1:9".to_owned(),
            assistant: AssistantSettings::default(),
        }
    }

    fn turn() -> Turn {
        Turn {
            bot_key: "bot-1".to_owned(),
            chat_id: "chat-1".to_owned(),
            rid: "rid-1".to_owned(),
            text: "把发版清单整理一下".to_owned(),
            asker: "ou_user1".to_owned(),
            trigger: TriggerRef {
                chat_id: "chat-1".to_owned(),
                reply_to: "msg-1".to_owned(),
                ..Default::default()
            },
        }
    }

    fn feishu_handle() -> PlatformHandle {
        let cfg: crate::config::FeishuConfig =
            serde_json::from_str(r#"{"app_id":"cli_x","app_secret":"s","connection":"测试连接"}"#)
                .expect("机器人配置要能反序列化");
        PlatformHandle::Feishu(crate::im::feishu::api::FeishuApi::new(&cfg))
    }

    /// ⚠️ 失败**只许回一条**：命令 / 目录 / Key 没过时，内层和外层以前各回一句，
    /// @ 一下群里连着两条「没派成 / 处理失败」。现在回话只归 [`Flow::fail`]。
    #[tokio::test]
    async fn a_failed_mention_replies_once_and_records_once() {
        let flow = flow();
        let rec = Recorder::default();
        mention(flow.clone(), rec.clone(), turn(), || async {
            Err(anyhow::anyhow!("连接没配工作目录"))
        })
        .await;

        let sent = rec.sent();
        assert_eq!(sent.len(), 1, "失败只许回一条：{sent:?}");
        assert!(sent[0].starts_with("处理失败："), "{}", sent[0]);

        let runs = flow.state.runs_of("bot-1");
        assert_eq!(runs.len(), 1, "失败记一条");
        assert_eq!(runs[0].rid.as_deref(), Some("rid-1"), "记录要带定位键");
        assert!(runs[0].error.is_some(), "失败要带原因");
    }

    /// 门禁没过（`prepare` 自己拦下的那种）同样只回一条、只记一条。
    #[tokio::test]
    async fn a_rejected_run_replies_once_and_records_once() {
        let flow = flow();
        let rec = Recorder::default();
        mention(flow.clone(), rec.clone(), turn(), || async {
            Ok(Step::Run(run::Ask {
                platform: "feishu",
                app: "cli_x".to_owned(),
                chat_id: "chat-1".to_owned(),
                title: "群会话 · 整理清单".to_owned(),
                prompt: "把发版清单整理一下".to_owned(),
                actor: "群成员 用户1".to_owned(),
                rid: "rid-1".to_owned(),
                client: None,
                access: None,
                handle: feishu_handle(),
                req_id: None,
            }))
        })
        .await;

        let sent = rec.sent();
        assert_eq!(sent.len(), 1, "门禁没过只许回一条：{sent:?}");
        assert!(sent[0].contains("API Key"), "回话要说清缺什么：{}", sent[0]);
        assert_eq!(flow.state.runs_of("bot-1").len(), 1, "门禁没过也记一条");
    }

    /// 未绑定的群：**既不回话、也不留痕**。
    #[tokio::test]
    async fn an_ignored_mention_leaves_no_trace() {
        let flow = flow();
        let rec = Recorder::default();
        mention(flow.clone(), rec.clone(), turn(), || async {
            Ok(Step::Ignore)
        })
        .await;

        assert!(rec.sent().is_empty(), "未绑定的群不该回话");
        assert!(flow.state.runs_of("bot-1").is_empty(), "未绑定的群不该留痕");
    }

    /// 平台侧已经处理掉的（单聊引导 / 钉钉答题）：只记一条，不再回话。
    #[tokio::test]
    async fn a_handled_mention_records_once_without_replying() {
        let flow = flow();
        let rec = Recorder::default();
        mention(flow.clone(), rec.clone(), turn(), || async {
            Ok(Step::Handled("单聊 · 回了引导话术".to_owned()))
        })
        .await;

        assert!(
            rec.sent().is_empty(),
            "回话是平台侧在 step 里做的，流程别再补一条"
        );
        let runs = flow.state.runs_of("bot-1");
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].detail, "单聊 · 回了引导话术");
        assert!(runs[0].error.is_none(), "这不是失败");
    }

    #[test]
    fn short_of_truncates_by_chars() {
        assert_eq!(short_of("短句", 10), "短句");
        assert_eq!(short_of("一二三四五", 3), "一二三…");
    }

    fn group(chat_id: &str, project: &str) -> crate::config::FeishuGroup {
        crate::config::FeishuGroup {
            chat_id: chat_id.to_owned(),
            name: String::new(),
            project_id: project.to_owned(),
        }
    }

    /// 群绑定：配置里手抄多打的那个空格不能变成「@ 了没反应」—— **两边都 trim**。
    #[test]
    fn find_binding_tolerates_stray_spaces_on_both_sides() {
        let groups = [group(" oc_chat_a ", "p1"), group("oc_chat_b", "p2")];
        assert_eq!(
            find_binding(&groups, "oc_chat_a").map(|g| g.project_id.as_str()),
            Some("p1")
        );
        assert_eq!(
            find_binding(&groups, " oc_chat_b ").map(|g| g.project_id.as_str()),
            Some("p2")
        );
        assert!(
            find_binding(&groups, "oc_chat_c").is_none(),
            "没绑过的群别瞎配"
        );
        assert!(
            find_binding(&groups, "").is_none(),
            "空 chat_id 不该匹上任何一条"
        );
    }

    /// @ 派活的 prompt 模板三家一份；唯一真实的分叉是「有没有群历史」（只有飞书拉得到）。
    #[test]
    fn mention_prompt_is_one_template_with_one_history_branch() {
        let said = mention_prompt("", "张三", " 把发版清单整理一下 ", "p1");
        assert!(
            said.contains("群成员 张三 说：把发版清单整理一下"),
            "{said}"
        );
        assert!(said.ends_with("这个群绑定的Projecty项目：p1"), "{said}");
        assert!(!said.contains("群成员 张三 说： "), "原话要 trim");

        // 只 @ 了一下没说话：没历史就问一句，有历史就让它从讨论里找话题。
        let blank = mention_prompt("", "张三", "   ", "p1");
        assert!(blank.contains("问一句「要办啥？」"), "{blank}");
        assert!(!blank.contains("上面的讨论"), "{blank}");

        let with_history = mention_prompt("群里最近的讨论：…\n", "张三", "", "p1");
        assert!(
            with_history.contains("从上面的讨论里找值得跟进的点"),
            "{with_history}"
        );
        assert!(
            with_history.starts_with("群里最近的讨论：…\n群成员 张三"),
            "历史得在原话前面"
        );
    }

    #[test]
    fn actor_and_title_read_the_same_in_all_three_groups() {
        assert_eq!(actor_of("张三"), "群成员 张三");
        assert_eq!(
            title_of("把发版清单整理一下"),
            "群会话 · 把发版清单整理一下"
        );
        assert_eq!(
            title_of(&"一".repeat(31)),
            format!("群会话 · {}…", "一".repeat(30))
        );
    }
}
