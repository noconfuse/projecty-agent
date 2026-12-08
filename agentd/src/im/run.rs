//! 群里 @ 机器人 → **真跑一轮 agent**（这条路是「群里的活」的唯一出口）。
//!
//! 跟以前「摘要 / 提炼 / 播报」那三条**一次性 `chat_complete`** 短链路不是一回事
//! （那些 2026-10-23 已删）：这条是**完整 agent run**（工具 / 快照 / 多轮），落
//! `history.rs`、是**一条会话**，在左栏按工作目录分组呈现、点开就是普通对话流。
//!
//! 三条硬边界：
//!
//! - **一个群一条会话**：id 由 `platform + app + chat_id` 确定性派生（[`thread_id_of`]），
//!   **不落盘**。同群连续派活接得上上文（"昨天说的那个"还在上下文里）；会话被删了，
//!   下次派活又建回同一个 id —— 语义正好是「这个群的聊天记录」。
//! - **一个群同时只跑一轮**（`Status::try_claim_thread` 的会话占位）：会话是**单写者**
//!   的 —— 两轮并发往同一条会话里写，各自起跑时都读不到对方，`Thread.turns` 还会一次
//!   +2。所以第二个派活**立刻**回绝，不排队：群里点按钮的人可能转头就走，排到几分钟后
//!   才跑没人看结果。
//! - **群里没人能批授权**：内置助手标 `no_approver` ⇒ 越界 / 敏感文件 / 删东西 / 丢改动**直接拒**、
//!   模型自己换做法（`ask_user` 照等，它是唯一能问到人的通道）；CLI 客户端没有
//!   `ask_user` 工具，整轮标 `unattended`。
//!
//! 幂等有两道闸，各管一段：
//! - `run_id` 由这次点击的 `rid` 定死 ⇒ **跨重启**（`history` 里已有就直接回「跑过了」）；
//! - 会话占位（`Status::try_claim_thread`）⇒ **跑到一半那个窗口**（`Status::start_run`
//!   虽会落一行 `running`，但那一行表示「还没出结果」，不该当「已经跑过」）。
//!
//! 拆成 [`prepare`] + [`go`] 两段是给调用方留位置：`prepare` 的所有失败都是**能回给人看**
//! 的门禁（没目录 / 没 Key / 这个群还在跑 / 连接并发满），调用方先回一句人话再决定要不要
//! `go`；`go` 一跑就是几十秒到几分钟，调用方自己 `tokio::spawn`，别抱着长连接等。
//!
//! **流式输出（2026-10-23 PR2）**：`go` 起跑前先在群里放一张「正在思考…」占位卡
//! （`im::stream::begin`），agent 每说一段就由泵任务把全量文本推上去，跑完定稿。
//! 那张卡同时取代了以前那句「收到了」—— 占位卡本身就是「活接住了」的信号。
//! 占位卡起不来（缺权限 / 网络抽风）时不拦活：退化成 PR1 的「跑完发一句」。

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Result, bail};

use crate::assistant::local::Access;
use crate::config::{AssistantSettings, Connection};
use crate::status::{RunSlot, SlotFull, Status, ThreadClaim, Trigger};

/// 派活用的文件访问档位兜底 = **默认权限**（`workdir_write`）。
///
/// 群里点按钮的人不一定是这台机器的主人 ⇒ 默认给中间档：工作目录内可读可写、
/// `run_command` 照跑，但**碰敏感文件 / 越界 / 删东西 / 丢改动要授权** —— 而群里没人能点那个授权弹窗，
/// 于是等于自动挡掉（`approval::ensure_allowed`）。想放开就在机器人卡片上把权限
/// 调成 `full_access`（2026-10-23 用户：三种自动化的权限都可配）。
const GROUP_ACCESS_DEFAULT: Access = Access::WorkdirWrite;

/// 群 ↔ 会话的确定性 id（`im-<16 hex>`）。
///
/// 不落盘、不写配置：同一个群（同平台 + 同机器人 + 同 chat_id）永远算出同一个 id，
/// 重启 / 换机器都不会变。用 FNV-1a 而不是 `Uuid::new_v5`：少一个 sha1 依赖，
/// 几十个群撞不上（64 位空间）。
pub fn thread_id_of(platform: &str, app: &str, chat: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in format!("{platform}:{app}:{chat}").as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("im-{h:016x}")
}

/// 算 [`thread_id_of`] 时「机器人身份」该用哪个键 —— **读写两侧的唯一出口**。
///
/// ⚠️⚠️ 2026-10-26 的坑（用户报「企微群会话打不开、左栏也没有它」）：**写入方和读取方
///    用的键不一样**，于是算出两条不同的 id。
///    - 写入方 `prepare` 拿的是 `Ask.app`，企微那边传的是 `ws::state_key(bot_id)`
///      = `wecom:<bot_id>`（带前缀，因为 `ImState` 的注册表就按这个键存）；
///    - 读取方（`ui.rs::list_threads` / `ui.rs::im_timeline`）当时自己剥掉前缀、用
///      **裸** `bot_id` 去算 ⇒ 算出来是另一条 id ⇒ 左栏机器人组永远没有企微群会话，
///      中栏时间线也找不到执行轮（只剩几条老失败条）。
///    飞书曾经「没这问题」是因为两边都用**裸且没 trim** 的 `app_id` —— 键一致但带空格
///    的配置会把同一个机器人算成两个；2026-10-29 批次12 给它补上 `state_key`，三家统一。
///
/// 幂等：传裸 `bot_id` 或已经带前缀的状态键，出来的都是同一个 `wecom:<bot_id>`。
pub fn app_key_for(platform: &str, app: &str) -> String {
    let app = app.trim();
    match platform {
        "wecom" => {
            let bare = app.strip_prefix("wecom:").unwrap_or(app);
            crate::im::wecom::ws::state_key(bare)
        }
        "dingtalk" => {
            let bare = app.strip_prefix("dingtalk:").unwrap_or(app);
            crate::im::dingtalk::ws::state_key(bare)
        }
        _ => crate::im::feishu::ws::state_key(app),
    }
}

/// [`app_key_for`] 的反向：状态键 →（平台, 裸机器人 id）。
///
/// 界面的查询参数就是状态键（`/api/im/timeline?bot=…`），要拿它回配置里找连接就得先拆
/// 平台。以前是 `ui.rs` 里一条 if-else 链配三个各写一遍的 `*_conn_of`（两份漏了 `trim`），
/// 拆法跟这里一模一样 —— 现在只留这一份。
pub fn app_key_split(status_key: &str) -> (&'static str, &str) {
    if let Some(rest) = status_key.strip_prefix("wecom:") {
        ("wecom", rest)
    } else if let Some(rest) = status_key.strip_prefix("dingtalk:") {
        ("dingtalk", rest)
    } else {
        ("feishu", status_key)
    }
}

/// 一次派活的输入 —— 平台侧只管把这几样凑齐。
pub struct Ask {
    /// `"feishu"` / `"wecom"` / `"dingtalk"`。换个平台就是另一条会话（同一个群号在两边不会重）。
    pub platform: &'static str,
    /// 机器人身份（飞书 `app_id` / 企微 `bot_id`）。
    pub app: String,
    pub chat_id: String,
    /// 会话标题 hint —— **只在首次创建**时用得上，之后标题归用户改名。
    pub title: String,
    /// 发起人原话 = agent 的指令。
    pub prompt: String,
    /// 触发人显示名（写进流程图的起点，回话里也认人）。
    pub actor: String,
    /// 这次点击的幂等键（同一次 @ 产生的那张卡片固定）。
    pub rid: String,
    /// 这个机器人用哪个客户端跑（`FeishuConfig.client` / `WecomConfig.client`）。
    /// `None` = 内置助手 —— 跟定时任务 `Job.client: None` 一致。
    pub client: Option<String>,
    /// 这个机器人派活用的**文件访问档位**（`FeishuConfig.access` / `WecomConfig.access`）。
    /// `None` = 默认权限（`workdir_write`：敏感文件 / 目录外 / 删东西 / 丢改动要授权 ⇒ 群里没人可问 ⇒ 拒）。
    /// 2026-10-23 用户：三种自动化都可配，这里是群机器人那一份真值。
    pub access: Option<Access>,
    /// 平台句柄（`@ 即会话`之后 agent 的输出要回群，得拿着它）。
    /// 由 `handle_mention` 塞进来（它手里本来就有 api / handle），`run::go` 跑完拿它发结果。
    pub handle: crate::im::PlatformHandle,
    /// 触发这次 @ 的**回调帧 req_id** —— 只有企微要：企微的流式消息挂在回调帧上
    /// （后续更新复用同一个 req_id），飞书没有这个概念 ⇒ `None`。
    pub req_id: Option<String>,
}

/// [`prepare`] 的结果。
pub enum Ready {
    Go(Plan),
    /// 不用跑 —— 这句话原样回给群里。
    Skip(String),
}

/// 门禁全过、许可也拿到了 —— 可以起跑。
pub struct Plan {
    pub thread_id: String,
    pub run_id: String,
    /// 跑完回话里认人用。
    pub actor: String,
    /// 给回话用的短指令（原话截断）。
    pub brief: String,
    /// 这次要回话到哪个群（`Ask::chat_id`，给 `Done` 发结果用）。
    pub chat_id: String,
    /// 平台句柄（`Ask::handle`，给 `Done` 发结果 / `ask_user` 桥反查用）。
    pub handle: crate::im::PlatformHandle,
    /// 企微流式消息挂的回调 req_id（`Ask::req_id`）；飞书 `None`。
    pub req_id: Option<String>,
    conn: Connection,
    dir: PathBuf,
    title: String,
    prompt: String,
    /// 这一轮用哪家跑（`Ask::client` 兜底后的值）。
    client: String,
    /// 这一轮的权限档（`Ask::access` 兜底后的值）。
    access: Access,
    assistant: AssistantSettings,
    api_url: String,
    status: Arc<Status>,
    /// 两层票（全局 + 连接）持到这一轮结束 —— 半路丢掉等于闸白装。
    _slot: RunSlot,
    /// 会话占位（Drop 即放）：同一群「正在跑」的串行闸。
    _thread_claim: ThreadClaim,
}

/// 跑完了。
pub struct Done {
    pub ok: bool,
    /// 给群里回话的一句结果（`RunRecord.detail`）。
    pub summary: String,
    /// 这一轮的 run id / 会话 id —— 回传给记录点落进 `ImRun`（撤回 / 点开看会话要它定位）。
    pub run_id: String,
    pub thread_id: String,
}

/// 门禁 + 幂等 + 拿许可。**失败都是能直接回给人看的人话**。
///
/// 同步函数：全是本地判断（配置 / 目录 / 进程内的票 / 连接的信号量 `try_acquire`），
/// 一个 await 都没有 —— 群里有人在等回话，不许在这儿等任何东西。
pub fn prepare(
    status: &Arc<Status>,
    conn: &Connection,
    assistant: &AssistantSettings,
    api_url: &str,
    ask: Ask,
) -> Result<Ready> {
    // 客户端：配置里没填 = 内置助手（跟定时任务、无人值守同一套兜底）。
    let client = crate::clients::client_of(ask.client.as_deref()).to_owned();
    // 内置助手：模型 Key 一个都没有 ⇒ 起 agent 必然 401，跑也是白跑（同 `schedules::config_problem`）。
    // 外部 CLI 用的是它自己的模型配置 ⇒ 这里**不查 Key**，改查「命令在不在」——
    // 群里有人在等回话，直接说人话比跑一轮再报错强。
    if crate::clients::is_builtin(&client) {
        if !assistant
            .keys
            .values()
            .any(|k| !k.api_key.trim().is_empty())
        {
            bail!("内置助手还没配模型 API Key（在客户端「设置 → 模型」里配一把）");
        }
    } else if let Some(why) = crate::clients::cannot_run_reason(&client) {
        bail!("{why}");
    } else if let Some(hd) = crate::clients::headless_of(&client)
        && crate::clients::program_path(hd.program).is_none()
    {
        bail!(
            "找不到 {} 命令，先装好它或确认在 PATH 里",
            hd.program
        );
    }
    // 内置助手的工具全挂在目录上 —— 没有目录等于白跑一趟。
    // 群里派活用**连接的工作目录**（群绑定只有项目，没有目录；一个群一个仓库是常态）。
    let dir = crate::config::filled(conn.workdir.as_deref()).map(PathBuf::from);
    let Some(dir) = dir else {
        bail!("连接「{}」还没配工作目录，机器人不知道在哪干活", conn.name);
    };
    if !dir.is_dir() {
        bail!("连接「{}」的工作目录不存在：{}", conn.name, dir.display());
    }

    // ⚠️ 走 `app_key_for`（不是直接用 `ask.app`）：企微传进来的是带前缀的状态键，
    //    而读取方会传裸 `bot_id` —— 这个出口保证两边算出同一个 id。见它的文档。
    let thread_id = thread_id_of(
        ask.platform,
        &app_key_for(ask.platform, &ask.app),
        &ask.chat_id,
    );
    // ① 串行闸：一个群同时只跑一轮。**先占位再谈别的** —— 既是最便宜的判断，
    //    也把「两个派活同时到达」的竞态收在 `try_claim_thread` 那一把锁里
    //    （它和「谁在跑」共用同一张内存真值表，见 `Status`）。
    //    下面任何一步 bail 出去，占位都会随 `thread_claim` 的 Drop 还回去。
    let Some(thread_claim) = status.try_claim_thread(&conn.name, &thread_id) else {
        return Ok(Ready::Skip(
            "这个群上一轮还在跑，等它跑完再派（过程在客户端左栏这条会话里）".to_owned(),
        ));
    };

    // ② 幂等闸（跨重启）：同一张卡片点几次都是同一个 run_id ⇒ 已经跑过就别再来一轮。
    //    ⚠️ 「正在跑」不靠这里：`start_run` 落的那行是 `running`，跨重启会被对账成
    //    `interrupted`（ok=false），所以只会说「跑过一次但没成」，不会误说成干完了。
    //    同一进程里跑到一半的那个窗口由上面那张会话票兜住。
    let run_id = format!("im-{}", ask.rid);
    if let Ok(Some(rec)) = crate::history::find(&conn.name, &run_id) {
        return Ok(Ready::Skip(if rec.ok {
            "这次派活已经干完了（结果在客户端左栏这条会话里）".to_owned()
        } else {
            "这次派活跑过一次但没成（在客户端左栏这条会话里能看到失败原因）".to_owned()
        }));
    }

    // ③ 两层并发闸（先全局、再连接）：跨群 / 跨工作台 / 跨定时任务的总量。**拿不到就立刻说**，
    //    不排队也不干等 —— 群里那个人在等回话。
    let slot = match status.try_run_slot(&conn.name, conn.max_concurrent) {
        Ok(s) => s,
        Err(SlotFull::Global(n)) => {
            bail!("这台机器同时跑的 agent 已经到顶（全局上限 {n}，所有连接一起算），等跑完一轮再派")
        }
        Err(SlotFull::Connection(name, limit)) => {
            bail!(
                "连接「{}」的并发已经占满（上限 {}，工作台和定时任务一起算），等它跑完再点一次",
                name,
                limit
            )
        }
    };

    Ok(Ready::Go(Plan {
        thread_id,
        run_id,
        actor: ask.actor,
        brief: brief_of(&ask.prompt),
        chat_id: ask.chat_id,
        handle: ask.handle,
        req_id: ask.req_id,
        conn: conn.clone(),
        dir,
        title: ask.title,
        prompt: ask.prompt,
        client,
        access: ask.access.unwrap_or(GROUP_ACCESS_DEFAULT),
        assistant: assistant.clone(),
        api_url: api_url.to_owned(),
        status: status.clone(),
        _slot: slot,
        _thread_claim: thread_claim,
    }))
}

/// 真跑一轮。**调用方自己 spawn** —— 这一步可能几分钟。
/// `im` = `ImState`（群机器人这路传 `Some` —— `ask_user` 桥 / `im_fetch_history`
/// 反查「这轮 run 是哪个群」要用；定时任务 / 工作台不传）。
pub async fn go(plan: Plan, im: Option<Arc<crate::im::ImState>>) -> Done {
    let Plan {
        thread_id,
        run_id,
        actor,
        brief,
        chat_id,
        handle,
        req_id,
        conn,
        dir,
        title,
        prompt,
        client,
        access,
        assistant,
        api_url,
        status,
        _slot,
        // ⚠️ 必须绑住（不能 `..` 掉）：占位的 Drop 就是「这一轮结束了」，提前丢会让
        //    同一张卡片在跑的过程中又能点进来一轮。
        _thread_claim,
    } = plan;

    // 会话：一个群一条。客户端**跟着会话走**（真值在 `FeishuConfig.client` /
    // `WecomConfig.client`，见 `Ask::client`）：首次建会话时落进去，之后每轮同步一次
    // —— 改了配置立刻对**所有群**生效，跟无人值守换客户端一个待遇。
    if let Err(e) =
        crate::threads::ensure(&conn.name, &thread_id, dir.to_str(), &title, Some(&client))
    {
        // 会话没建成也不该把活丢掉 —— 照跑，历史仍按 run_id 落，只是卡片上暂时进不去。
        tracing::warn!(thread = %thread_id, error = %format!("{e:#}"), "群派活：建会话失败，照跑");
    } else if let Err(e) = crate::threads::set_client(&conn.name, &thread_id, &client) {
        // 换客户端失败也别拦这一轮：跑的是配置里那家，会话上记的旧值下一轮会再同步。
        tracing::warn!(thread = %thread_id, error = %format!("{e:#}"), "群派活：同步客户端失败");
    }

    // 「@ 即会话」之后（2026-10-23）：**内置助手不再整轮标 unattended** —— 它能调 `ask_user`
    // 挂起等群成员点选项卡；CLI 客户端没这个工具 ⇒ 照旧标，碰到要授权的直接拒。
    // ⚠️ 2026-10-26 补一刀：内置助手也不能**等授权**。群里根本没有「允许/拒绝」的通道
    //    （`ask_user` 才有），原来不标 ⇒ 越界写文件要授权 ⇒ 挂卡等人再静默拒，
    //    群里一个字都没有（用户：「打开Projecty才知道原来在等授权」）。现在标 `no_approver`：
    //    授权直接拒（模型会自己换做法 / 跟人说），`ask_user` 照等。
    let is_builtin = crate::clients::is_builtin(&client);
    if is_builtin {
        status.mark_no_approver(&run_id);
    } else {
        status.mark_unattended(&run_id);
    }

    let trigger = Trigger {
        event_type: "im.run".to_owned(),
        schedule_id: None,
        task_key: None,
        project_key: None,
        wiki_id: None,
        actor_name: actor,
        summary: brief.clone(),
    };
    tracing::info!(thread = %thread_id, run = %run_id, conn = %conn.name, "群派活：起一轮 agent");

    // 内置助手：登记 run_id → (bot_key, chat_id, handle) —— `approval::ask_user`
    // 桥到群卡片时要按 run_id 反查这次该发到哪个群。
    // ⚠️ 登记由调用方（`handle_mention`）在 spawn 之前做、跑完 `run_unregister` ——
    //    本函数只管跑；`im` 透传给 `run_proactive`（`ask_user` 桥 / `im_fetch_history` 用）。
    //
    // ── 流式输出（PR2）：先在群里放一张「正在思考…」占位卡，agent 每说一段就推上去 ──
    // 发起流要 `im`（拿得到才说明这是群机器人这一路）；工作台 / 定时任务不走这里。
    // 这张卡同时取代了以前的「收到了」回话 —— 占位卡本身就是「我接住了」的信号，
    // 而且比一句 markdown 更能说明「活正在干」。起不来才补一句人话，别让人对着
    // 沉默等几分钟。
    let mut pump = None;
    let mut pump_done = None;
    if im.is_some() {
        match crate::im::stream::begin(&handle, &chat_id, req_id.as_deref()).await {
            Some(ctx) => {
                let (h, done) = crate::im::stream::spawn(status.clone(), run_id.clone(), ctx);
                pump = Some(h);
                pump_done = Some(done);
            }
            None => {
                // 占位卡起不来（最常见：飞书应用没开 `cardkit:card:write`）⇒ 至少说一声
                // 「接住了、在跑」。⚠️ 别在这儿回显 `brief`：它是用户原话的 40 字截断，
                //    群里看着像半截乱码（2026-10-25 用户报的就是这个），而且真正该说
                //    agent 的话在下面那条结果消息里。
                let _ = handle
                    .send_text(&chat_id, "收到，跑着。跑完把结果发这里。")
                    .await;
            }
        }
    }

    // 跑完还要从 `status` 里捞 agent 的正文（兜底回话要用）—— `run_proactive` 是**按值**收
    // 它的，这里先留一份。
    let status_live = status.clone();

    crate::runner::run_proactive(
        conn.clone(),
        &client,
        Some(dir),
        prompt,
        Vec::new(),
        Vec::new(),
        None,
        access,
        // 群机器人跑的这一轮不覆盖云端档位，跟随会话配置（docs/36）。
        None,
        status,
        run_id.clone(),
        thread_id.clone(),
        assistant,
        api_url,
        Some(trigger),
        im,
    )
    .await;

    // agent 跑完了 ⇒ 通知泵收尾并等它把卡片定稿（不等的话卡片可能停在半句上）。
    let streamed = pump.is_some();
    if let Some(done) = pump_done {
        let _ = done.send(true);
    }
    if let Some(h) = pump {
        let _ = h.await;
    }

    // 成败从落盘的历史里读 —— `run_proactive` 不返回结果，历史才是事实（同 ticker 口径）。
    let rec = crate::history::find(&conn.name, &run_id).ok().flatten();
    let (ok, summary) = match &rec {
        Some(r) => (r.ok, r.detail.clone()),
        None => (false, "执行结束但没找到记录".to_owned()),
    };
    tracing::info!(thread = %thread_id, run = %run_id, ok, "群派活：这一轮结束");

    // 跑完的**兜底回话**：流式卡没起来（占位卡发失败 / 这条不是群机器人路）才走到这。
    // 有流式卡时结论已经在卡里了，再发一句是重复 —— 用户 2026-10-23 报的就是这个
    // （群里只有「干完了：…正常结束」，agent 真话在客户端会话里，飞书里看不到）。
    //
    // ⚠️⚠️ 兜底回话的**主体必须是 agent 说的话**。2026-10-25 用户又报了一次，原因很具体：
    //    飞书应用没开 `cardkit:card:write` ⇒ 占位卡发不出去 ⇒ 走到这条路 ⇒ 老代码只发
    //    `brief`（用户原话的 40 字截断）+ `detail`（「正常结束」这种机器话），
    //    agent 那一大段正文一个字都没进群。见 [`reply_body`]。
    if !streamed {
        let head = if ok { "干完了" } else { "没干成" };
        let body = reply_body(&status_live, &run_id);
        // 正文一句都取不到（起跑就失败 / 外部 CLI 一声没吭）⇒ 退回老口径，
        // 至少让人知道「哪件事跑完了、结果在客户端左栏」。
        let head = if body.is_empty() {
            format!("{head}：{brief}")
        } else {
            head.to_owned()
        };
        if let Err(e) = handle.send_reply(&chat_id, &head, &body, ok).await {
            tracing::warn!(chat_id = %chat_id, run = %run_id, error = %format!("{e:#}"), "群派活：发结果到群失败");
        }
    }

    Done {
        ok,
        summary,
        run_id,
        thread_id,
    }
}

/// 这一轮 agent 到底说了什么 —— 群里「跑完兜底回话」的主体（见 `go` 里那段注释）。
///
/// 四档，从「最完整」往「最保险」退：
/// 1. **live buffer**（`Status::live_text_with_progress`）：正文与简短工具进度已按时间顺序攒好；
/// 2. **落盘的渲染后时间线**（`logs/<执行 id>-lines.json`）：agentd 重启过、内存里没有
///    live buffer 时读它 —— 完整、不用再解析；
/// 3. **这一轮的原始输出**（`logs/<执行 id>.json`）：只有这次改动之前的老日志才走到这 ——
///    现解析一遍，保留正文与简短工具状态（`reasoning`、参数和结果原文不要）。
///    ⚠️ 2026-11-02 起重做后轮次行**不带**原始输出了，要看回显只能按执行 id 去读那一个文件；
///    这条正是「只有发群这一拍才读它」的地方，一次一轮，不贵。
/// 4. 都取不到 ⇒ 空串，调用方退回「干完了：<brief>」。
///
/// 超长一律走 [`crate::im::stream::tail_keep`]：跟流式卡同一个上限、同一句「砍过」说明。
fn reply_body(status: &Status, run_id: &str) -> String {
    let live = status.live_text_with_progress(run_id);
    // 内存里没有（agentd 重启过）⇒ 优先读落盘的渲染后时间线；那也没有（老日志）
    // 才退回被裁过的 stdout。跟 `Status::lines_of` 同一套优先级，别两处各说各话。
    let disk = crate::history::read_lines(run_id)
        .ok()
        .flatten()
        .map(|saved| crate::status::progress_text(&saved.lines, &[]));
    let raw = crate::history::read_output(run_id)
        .ok()
        .flatten()
        .and_then(|o| o.stdout);
    reply_body_from(&live, disk.as_deref(), raw.as_deref())
}

/// [`reply_body`] 的纯函数版（`Status` 造起来太重，单测只测这段）。
///
/// `disk` 是落盘那份渲染后时间线已经排好的正文（不是 stdout 原文，不用再解析）。
/// `pub(crate)`：定时任务跑完发群也用它 —— 群消息里「哪段是正文」的口径只该有一份。
pub(crate) fn reply_body_from(live: &str, disk: Option<&str>, stdout: Option<&str>) -> String {
    let live = live.trim();
    if !live.is_empty() {
        return crate::im::stream::tail_keep(live.to_owned());
    }
    if let Some(text) = disk.map(str::trim).filter(|s| !s.is_empty()) {
        return crate::im::stream::tail_keep(text.to_owned());
    }
    let Some(raw) = stdout else {
        return String::new();
    };
    let text = crate::status::progress_text(&crate::stream::parse_lines(raw), &[]);
    if text.is_empty() {
        return String::new();
    }
    crate::im::stream::tail_keep(text)
}

/// 回话里用的短指令：一行、截 40 字（原话可能是一整段，回话里塞不下）。
pub fn brief_of(prompt: &str) -> String {
    let one_line = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = one_line.chars().take(40).collect();
    if one_line.chars().count() > 40 {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 企微的「机器人身份」键：裸 `bot_id` 和带前缀的状态键**必须算出同一条会话**。
    ///
    /// 2026-10-26 用户报「企微群会话打不开、左栏也没有它」的根因就是这个 —— 写入方用
    /// `wecom:<bot_id>`、读取方用裸 `bot_id`，于是磁盘上是 `im-1c26964e…`、读取方去找
    /// `im-c45be667…`。这条用例把两边钉死。
    #[test]
    fn wecom_app_key_is_the_same_whether_prefixed_or_not() {
        let bot = "aib3Qg0HusLhpjw7eE8zteWA5iBC-snHUpK";
        let chat = "wrl0IpOQAAuSaeEaoKtPe9jW22M1ur6g";
        assert_eq!(app_key_for("wecom", bot), format!("wecom:{bot}"));
        assert_eq!(
            app_key_for("wecom", &format!("wecom:{bot}")),
            format!("wecom:{bot}"),
            "已经带前缀的不能再套一层"
        );
        let a = thread_id_of("wecom", &app_key_for("wecom", bot), chat);
        let b = thread_id_of(
            "wecom",
            &app_key_for("wecom", &format!("wecom:{bot}")),
            chat,
        );
        assert_eq!(a, b, "同一个群只有一条会话");
        assert_eq!(a, "im-1c26964e563fe2ab", "磁盘上那条会话的真实 id");
        // 带空格的手抄配置也只算一个机器人。
        assert_eq!(
            app_key_for("wecom", &format!(" wecom:{bot} ")),
            format!("wecom:{bot}")
        );
        // 飞书：裸 app_id，但一样要 trim（2026-10-29 批次12 补的，三家同一条口径）。
        assert_eq!(
            app_key_for("feishu", "cli_aa52a907b5b6dbb3"),
            "cli_aa52a907b5b6dbb3"
        );
        assert_eq!(
            app_key_for("feishu", " cli_aa52a907b5b6dbb3 "),
            "cli_aa52a907b5b6dbb3"
        );
    }

    /// 钉钉跟企微同病：写入方带 `dingtalk:` 前缀，读取方可能传裸 client_id。
    #[test]
    fn dingtalk_app_key_is_the_same_whether_prefixed_or_not() {
        let bot = "ding_client";
        let chat = "cid_1";
        assert_eq!(app_key_for("dingtalk", bot), format!("dingtalk:{bot}"));
        assert_eq!(
            app_key_for("dingtalk", &format!("dingtalk:{bot}")),
            format!("dingtalk:{bot}"),
            "已经带前缀的不能再套一层"
        );
        assert_eq!(
            thread_id_of("dingtalk", &app_key_for("dingtalk", bot), chat),
            thread_id_of(
                "dingtalk",
                &app_key_for("dingtalk", &format!("dingtalk:{bot}")),
                chat
            ),
            "同一个群只有一条会话"
        );
    }

    /// 正反两把键互为逆：界面拿状态键（`/api/im/timeline?bot=…`）回配置里找连接，
    /// 拆法必须和 [`app_key_for`] 造它的那份一模一样 —— 只留这一处拆。
    #[test]
    fn status_keys_round_trip_through_split() {
        for (platform, id) in [
            ("feishu", "cli_x"),
            ("wecom", "bot_x"),
            ("dingtalk", "ding_x"),
        ] {
            let key = app_key_for(platform, id);
            assert_eq!(app_key_split(&key), (platform, id), "{platform} 正反走不通");
        }
        // 带空格的手抄配置：正着写进去是 trim 过的，反着读出来也得是同一个。
        let key = app_key_for("feishu", " cli_x ");
        assert_eq!(app_key_split(&key), ("feishu", "cli_x"), "{key}");
    }

    #[test]
    fn thread_id_is_stable_and_per_group() {
        let a = thread_id_of("feishu", "cli_x", "oc_1");
        assert_eq!(a, thread_id_of("feishu", "cli_x", "oc_1"), "同群必须同 id");
        assert!(a.starts_with("im-") && a.len() == 19, "形状要稳定：{a}");
        assert_ne!(a, thread_id_of("feishu", "cli_x", "oc_2"), "换群得换会话");
        assert_ne!(a, thread_id_of("wecom", "cli_x", "oc_1"), "换平台得换会话");
        assert_ne!(
            a,
            thread_id_of("feishu", "cli_y", "oc_1"),
            "换机器人得换会话"
        );
    }

    /// 兜底回话保留正文与简短工具状态，`reasoning` / 参数 / 结果原文不能混进来。
    ///
    /// 2026-10-25 用户报「群里只有『跑着』和『干完了』」时，落盘的 `stdout` 是这样的
    /// （每行一个 stream-json 事件，`reasoning` 占绝大多数）—— 拿整份原文发群就是灾难。
    #[test]
    fn reply_body_keeps_text_and_short_tool_progress() {
        let raw = concat!(
            r#"{"type":"reasoning","text":"群"}"#,
            "\n",
            r#"{"type":"reasoning","text":"成员又说你好"}"#,
            "\n",
            r#"{"type":"tool_use","name":"projecty_search_all","arguments":{"q":"MOYU"}}"#,
            "\n",
            r#"{"type":"message","role":"assistant","content":"你好 👋","delta":true}"#,
            "\n",
            r#"{"type":"message","role":"assistant","content":"群里没有新内容，还是 10-25 22:53 那句。","delta":true}"#,
            "\n",
        );
        // ⚠️ 同一段正文的多个 delta 会被解析器**并成一行**（这里是 "你好 👋" + 后半句），
        //    只有被工具调用打断才会另起一行 —— 断言按合并后的形状写。
        let body = reply_body_from("", None, Some(raw));
        assert_eq!(
            body,
            "projecty_search_all · 调用中\n\n你好 👋群里没有新内容，还是 10-25 22:53 那句。"
        );
        assert!(!body.contains("成员又说你好"), "reasoning 不能进群");
        assert!(
            body.contains("projecty_search_all · 调用中"),
            "只进群简短工具进度"
        );
        // live buffer 有货就用它（比落盘那份完整），不再去解析 stdout。
        assert_eq!(reply_body_from("  live 里的话  ", Some("落盘"), Some(raw)), "live 里的话");
        // live 空 ⇒ 落盘的渲染后时间线优先于被裁过的 stdout。
        assert_eq!(reply_body_from("", Some("  落盘那份正文  "), Some(raw)), "落盘那份正文");
        // 三档都空 ⇒ 空串，调用方退回「干完了：<brief>」。
        assert_eq!(reply_body_from("   ", None, None), "");
        assert_eq!(
            reply_body_from("", None, Some(r#"{"type":"reasoning","text":"嗯"}"#)),
            ""
        );
    }

    #[test]
    fn brief_is_one_line_and_capped() {
        assert_eq!(brief_of("把  发版清单\n整理一下"), "把 发版清单 整理一下");
        let long = "长".repeat(60);
        let b = brief_of(&long);
        assert_eq!(b.chars().count(), 41, "40 字 + 省略号：{b}");
        assert!(b.ends_with('…'));
    }

    #[test]
    fn thread_claim_is_per_thread_and_released_on_drop() {
        let s = Status::new(&[]);
        let a = s
            .try_claim_thread("im-conn", "im-test-a")
            .expect("第一次该占上");
        assert!(
            s.try_claim_thread("im-conn", "im-test-a").is_none(),
            "同一个群不许第二轮并发"
        );
        let b = s
            .try_claim_thread("im-conn", "im-test-b")
            .expect("别的群不该被这个群拦");
        drop(a);
        assert!(
            s.try_claim_thread("im-conn", "im-test-a").is_some(),
            "上一轮结束（占位 Drop）后该能再派，否则这个群再也点不动"
        );
        drop(b);
    }
}
