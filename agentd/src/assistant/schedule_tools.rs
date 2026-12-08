//! 定时任务的 5 个工具 —— 让 agent 在**对话里**建 / 查 / 改 / 试跑 / 删。
//!
//! 为什么必须在创建当轮就落盘：用户说完这句话，这一轮就结束了，下一轮模型没有记忆
//! （`docs/26` §6.2）。所以 `schedule_create` 一被调就得写进 `schedules.json`，
//! 之后全靠 `schedules::run_ticker` 读文件。
//!
//! 三条硬边界都在这层表达：
//!
//! - **只绑一个连接**：`connection` 恒为 `ctx.conn`，**不接受参数**。
//! - **一条任务一条专属会话**：`thread_id` 创建时分配，之后永不复用 —— 每天那几轮
//!   都在同一条会话里，所以「昨天干了什么」天然在它的上文里。
//! - **只看自己连接的任务**：查 / 改 / 删都先校验 `job.connection == ctx.conn`。
//!
//! 工具逻辑都写成普通函数、由 `DynamicTool` 薄薄包一层 —— 参数解析和时间校验能直接单测
//! （跟 `local` 同一个套路）。

use chrono::Local;
use rig::message::ToolName;
use rig::tool::{DynamicTool, ToolExecutionError, ToolOutput};
use serde_json::{Value, json};

use super::local::{Access, ToolCtx};
use super::prompts;
use crate::json;
use crate::schedules::{self, Job, Kind, When};

/// 造这 5 个工具。调用方保证有工作目录（跟 `local::tools` 同一个门禁）。
pub fn tools(ctx: ToolCtx) -> Vec<DynamicTool> {
    // ⚠️ **无人值守（定时任务 / 事件自动执行）不给这组工具**：否则一条定时任务能自己
    //    再建一条，越滚越多，用户根本不知道是谁建的、也从没点头过。
    //    「建定时任务」永远是人开口时才发生的事（`docs/26` §6）。
    if ctx.status.is_unattended(&ctx.run_id) {
        return Vec::new();
    }
    vec![
        create_tool(ctx.clone()),
        list_tool(ctx.clone()),
        update_tool(ctx.clone()),
        run_now_tool(ctx.clone()),
        delete_tool(ctx),
    ]
}

// ───────────────────────────── 工具 ─────────────────────────────

fn create_tool(ctx: ToolCtx) -> DynamicTool {
    DynamicTool::new(
        ToolName::new("schedule_create").expect("工具名非空"),
        prompts::DESC_SCHEDULE_CREATE,
        json!({
            "type": "object",
            "properties": {
                "title": { "type": "string", "description": "一句话说清这条任务干什么，比如「每周一巡检 demo 项目」。卡片上显示的就是它" },
                "prompt": { "type": "string", "description": "每次触发时喂给你的指令。要自包含：写清看哪个目录、干什么、结果写到哪。**只写任务本身**，不要写「无人值守 / 没人看着」这类执行模式说明，也不要解释限制的理由 —— 系统每轮会自动告诉它场景，限制直接写成祈使句即可" },
                "access": { "type": "string", "enum": ["read_only", "workdir_write", "full_access"], "description": "文件访问权限。**不填 = 沿用当前会话的权限**（输入框底栏那枚开关现在是什么档，任务就是什么档）" },
                "when": {
                    "type": "object",
                    "description": "什么时候跑",
                    "properties": {
                        "kind": { "type": "string", "enum": ["daily", "weekly", "monthly", "interval"], "description": "daily = 每天；weekly = 每周几；monthly = 每月几号；interval = 每 N 分钟" },
                        "at": { "type": "string", "description": "几点，写成 \"09:00\"（daily / weekly / monthly 必填；interval 不用）" },
                        "days": { "type": "array", "items": { "type": "integer" }, "description": "weekly 用：1 = 周一 … 7 = 周日，可以给多个" },
                        "day_of_month": { "type": "integer", "description": "monthly 用：几号（1-31，当月没有这天就取月末）" },
                        "every_minutes": { "type": "integer", "description": "interval 用：每多少分钟（至少 5）" }
                    },
                    "required": ["kind"]
                },
                "weekdays_only": { "type": "boolean", "description": "只在周一到周五跑（周六日顺延）。不做节假日表。默认 false" },
                "workdir": { "type": "string", "description": "在哪个目录里干活，**绝对路径**。不填 = 当前会话的工作目录" }
            },
            "required": ["title", "prompt", "when"]
        }),
        move |args: Value| {
            let ctx = ctx.clone();
            Box::pin(async move { create_in(&ctx, &args).await })
        },
    )
}

fn list_tool(ctx: ToolCtx) -> DynamicTool {
    DynamicTool::new(
        ToolName::new("schedule_list").expect("工具名非空"),
        prompts::DESC_SCHEDULE_LIST,
        json!({ "type": "object", "properties": {} }),
        move |_args: Value| {
            let ctx = ctx.clone();
            Box::pin(async move { Ok(ToolOutput::text(list_in(&ctx))) })
        },
    )
}

fn update_tool(ctx: ToolCtx) -> DynamicTool {
    DynamicTool::new(
        ToolName::new("schedule_update").expect("工具名非空"),
        prompts::DESC_SCHEDULE_UPDATE,
        json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "任务 id（`schedule_list` 里有）" },
                "title": { "type": "string", "description": "新标题" },
                "prompt": { "type": "string", "description": "新的触发指令" },
                "when": { "type": "object", "description": "新的节奏，形状跟 schedule_create 的 when 一样" },
                "weekdays_only": { "type": "boolean", "description": "只在工作日跑" },
                "workdir": { "type": "string", "description": "新的工作目录（绝对路径）" },
                "access": { "type": "string", "enum": ["read_only", "workdir_write", "full_access"], "description": "新的文件访问权限" },
                "enabled": { "type": "boolean", "description": "false = 停用（不再触发），true = 恢复" }
            },
            "required": ["id"]
        }),
        move |args: Value| {
            let ctx = ctx.clone();
            Box::pin(async move { update_in(&ctx, &args).await })
        },
    )
}

fn run_now_tool(ctx: ToolCtx) -> DynamicTool {
    DynamicTool::new(
        ToolName::new("schedule_run_now").expect("工具名非空"),
        prompts::DESC_SCHEDULE_RUN_NOW,
        json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "任务 id（`schedule_list` 里有）" }
            },
            "required": ["id"]
        }),
        move |args: Value| {
            let ctx = ctx.clone();
            Box::pin(async move { run_now_in(&ctx, &args) })
        },
    )
}

fn delete_tool(ctx: ToolCtx) -> DynamicTool {
    DynamicTool::new(
        ToolName::new("schedule_delete").expect("工具名非空"),
        prompts::DESC_SCHEDULE_DELETE,
        json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "任务 id（`schedule_list` 里有）" }
            },
            "required": ["id"]
        }),
        move |args: Value| {
            let ctx = ctx.clone();
            Box::pin(async move { delete_in(&ctx, &args) })
        },
    )
}

// ───────────────────────── 实现（可直接单测） ─────────────────────────

fn bad(msg: impl Into<String>) -> ToolExecutionError {
    ToolExecutionError::invalid_args(msg.into())
}

/// 找一条**属于本连接**的任务。别的连接的一律当不存在（不泄露 id、也不许跨连接改）。
fn find_own(id: &str, conn: &str) -> Result<Job, ToolExecutionError> {
    let id = id.trim();
    if id.is_empty() {
        return Err(bad("id 不能为空（先用 schedule_list 看看有哪些）"));
    }
    match schedules::get(id) {
        Some(j) if j.connection == conn => Ok(j),
        Some(_) => Err(bad(format!("任务 {id} 不属于这条连接，改不了"))),
        None => Err(bad(format!("没有 id 为 {id} 的定时任务"))),
    }
}

/// 这条定时任务是**谁派下来的** —— 跑完把结果发回那个群。
///
/// 通用逻辑（2026-10-27 用户）：「谁发出的任务产生了定时任务，定时任务消息就推给谁」。
/// 群会话里 @ 机器人建的任务，这一轮 run 在 `ImState::pending_runs` 里登记着
/// `(bot_key, chat_id)`（`handle_run` 建的），反查一下就知道该发回哪个群；
/// 工作台会话 / 界面上建的任务没有这一段 ⇒ `None`，结果只留在它自己的会话里。
fn origin_of(ctx: &ToolCtx) -> Option<schedules::JobOrigin> {
    let im = ctx.im.as_ref()?;
    let rc = im.run_lookup(&ctx.run_id)?;
    // 群名只给界面显示，拿不到就空着 —— 绝不回落显示 chat_id。
    let chat_name = crate::im::state::chat_names()
        .get(&crate::im::state::chat_key(&rc.bot_key, &rc.chat_id))
        .cloned()
        .unwrap_or_default();
    Some(schedules::JobOrigin {
        bot: rc.bot_key,
        chat_id: rc.chat_id,
        chat_name,
    })
}

/// 这次改动是不是在**抬高权限**：让任务用 `full_access`，或把目录指到这次会话的工作目录之外。
///
/// 定时任务是**到点无人值守跑**的 —— 权限一落盘，之后每一轮都按它跑，中途没人能再拦一次。
/// 所以抬高的那一刻要问人；只问「这次真的改了」的那种（改标题、改节奏不该再弹一次
/// 「完全访问」，否则很快就变成无脑点允许）。会话本身已经是 `full_access` 时不问：
/// 底栏那枚开关就是用户点过的。
async fn gate_privileged(
    ctx: &ToolCtx,
    title: &str,
    access: Access,
    dir: &std::path::Path,
    before: Option<&Job>,
) -> Result<(), ToolExecutionError> {
    let full_new = access == Access::FullAccess
        && ctx.access != Access::FullAccess
        && before.is_none_or(|b| b.access != Access::FullAccess);
    let dir_text = dir.display().to_string();
    let dir_new = dir_text != ctx.root.display().to_string()
        && before.is_none_or(|b| b.workdir.as_deref() != Some(dir_text.as_str()));
    let mut why: Vec<&str> = Vec::new();
    if full_new {
        why.push("完全访问（敏感文件不问、工作目录外也能读写）");
    }
    if dir_new {
        why.push("一个不在当前会话工作目录里的目录");
    }
    if why.is_empty() {
        return Ok(());
    }
    ctx.ask(
        "schedule_privileged",
        &format!("{}|{dir_text}", access_label(access)),
        format!(
            "定时任务「{title}」要用{}（目录 {dir_text}）。它到点无人值守跑，\
             中途没人能再拦一次 —— 所以**现在这一次**需要你先确认。",
            why.join("、")
        ),
    )
    .await
}

async fn create_in(ctx: &ToolCtx, args: &Value) -> Result<ToolOutput, ToolExecutionError> {
    // 只读档：任务到点会写文件 / 跑命令，建它等于绕开这条限制
    ctx.ensure_writable("建定时任务")?;
    let title = json::text(args, "title").trim();
    if title.is_empty() {
        return Err(bad("title 不能为空 —— 卡片上显示的就是它"));
    }
    let prompt = json::text(args, "prompt").trim();
    if prompt.is_empty() {
        return Err(bad(
            "prompt 不能为空。它是**每次触发时喂给你的指令**，必须自包含（那一轮看不到现在的对话）",
        ));
    }
    let when = parse_when(json::value(args, "when").ok_or_else(|| bad("缺少 when"))?)?;
    let weekdays_only = json::flag(args, "weekdays_only", false);
    let dir = resolve_dir(ctx, json::opt_text(args, "workdir"))?;
    let dir_text = dir.display().to_string();
    // 不填 / 填空串 ⇒ **沿用当前会话的权限档**（2026-11-12 用户拍板：既然这条任务是
    // 在这个会话里建的，默认就按这个会话的档跑；要收紧/放宽再显式传 access）。
    let access = match json::value(args, "access") {
        None => ctx.access,
        Some(v) if v.as_str().is_some_and(|s| s.trim().is_empty()) => ctx.access,
        Some(v) => parse_access(Some(v))?,
    };
    gate_privileged(ctx, title, access, &dir, None).await?;

    // 校验 / 分配 id + 专属会话 / 算下次时间 / 落盘，全在 `schedules::create`（唯一出口）。
    let saved = schedules::create(schedules::NewJob {
        title: title.to_owned(),
        prompt: prompt.to_owned(),
        connection: ctx.conn.clone(),
        workdir: Some(dir_text.clone()),
        access: Some(access),
        // 云端写权限沿用这条会话；受控档下到点需要审核的写会被拒（无人可答）。
        cloud_access: None,
        // 对话里随口建的任务不指定模型 ⇒ 跟随全局 active（想挑模型的走界面弹窗）。
        provider: None,
        model: None,
        // 对话里建的任务恒用内置助手（外部 CLI 要人在界面上选，模型不该替用户决定）。
        client: None,
        when,
        weekdays_only,
        // 群会话里建的 ⇒ 跑完发回那个群；工作台会话建的 ⇒ None。
        origin: origin_of(ctx),
    })
    .map_err(|e| bad(format!("{e:#}")))?;
    let id = saved.id.clone();

    Ok(ToolOutput::text(format!(
        "已创建：「{}」\n节奏：{}\n下次：{}\n目录：{}\n权限：{}\nid：{}\n\n\
         它是**无人值守**跑的，到点没人看着 —— 碰到要授权的操作（敏感文件 / 目录外 / 删东西 / 丢改动）\
         会直接拒绝。第一次建议先 schedule_run_now 试一次，确认它干的是你要的活。",
        saved.title,
        describe(&saved.when, saved.weekdays_only),
        fmt_time(&saved.next_run_at),
        dir_text,
        access_label(saved.access),
        id,
    )))
}

fn list_in(ctx: &ToolCtx) -> String {
    let mut mine: Vec<Job> = schedules::load()
        .into_iter()
        .filter(|j| j.connection == ctx.conn)
        .collect();
    if mine.is_empty() {
        return format!("连接「{}」还没有定时任务。", ctx.conn);
    }
    // 停用的排后面，其余按下次时间排（跟卡片列表一个口径）。
    mine.sort_by(|a, b| {
        a.enabled
            .cmp(&b.enabled)
            .reverse()
            .then(a.next_run_at.cmp(&b.next_run_at))
    });
    let mut out = format!("连接「{}」共 {} 条定时任务：\n", ctx.conn, mine.len());
    for j in &mine {
        out.push_str(&format!(
            "\n· id={} 「{}」{}\n  节奏：{} · 下次：{}\n",
            j.id,
            j.title,
            if j.enabled { "" } else { "（已停用）" },
            describe(&j.when, j.weekdays_only),
            if j.enabled {
                fmt_time(&j.next_run_at)
            } else {
                "—".to_owned()
            },
        ));
        out.push_str(&format!(
            "  权限：{} · 目录：{}\n",
            access_label(j.access),
            j.workdir.as_deref().unwrap_or("（连接的工作目录）")
        ));
        match &j.last_run {
            Some(l) if !l.at.is_empty() => out.push_str(&format!(
                "  上次：{} {}：{}\n",
                fmt_time(&l.at),
                l.status,
                if l.summary.is_empty() {
                    "—"
                } else {
                    &l.summary
                }
            )),
            _ => out.push_str("  上次：还没跑过\n"),
        }
    }
    out
}

async fn update_in(ctx: &ToolCtx, args: &Value) -> Result<ToolOutput, ToolExecutionError> {
    ctx.ensure_writable("改定时任务")?;
    let id = json::text(args, "id");
    let mut job = find_own(id, &ctx.conn)?;
    // 原样留一份：只有「这次真的抬高了权限」才问人（见 `gate_privileged`）
    let before = job.clone();

    if let Some(v) = json::opt_text(args, "title") {
        let v = v.trim();
        if v.is_empty() {
            return Err(bad("title 不能改成空"));
        }
        job.title = v.chars().take(60).collect();
    }
    if let Some(v) = json::opt_text(args, "prompt") {
        let v = v.trim();
        if v.is_empty() {
            return Err(bad("prompt 不能改成空"));
        }
        job.prompt = v.to_owned();
    }
    if let Some(v) = json::value(args, "when") {
        job.when = parse_when(v)?;
    }
    if let Some(v) = json::opt_flag(args, "weekdays_only") {
        job.weekdays_only = v;
    }
    if let Some(v) = json::opt_text(args, "workdir") {
        job.workdir = Some(resolve_dir(ctx, Some(v))?.display().to_string());
    }
    if let Some(v) = json::value(args, "access") {
        job.access = parse_access(Some(v))?;
    }
    if let Some(v) = json::opt_flag(args, "enabled") {
        job.enabled = v;
    }

    // 权限 / 目录被抬高 ⇒ 问人（改之前那一份是 `before`）
    let dir = job
        .workdir
        .as_deref()
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| ctx.root.clone());
    gate_privileged(ctx, &job.title, job.access, &dir, Some(&before)).await?;

    // 下次时间由 `schedules::update` 统一重算 —— 改了节奏不重算，它还按旧时间跑。
    let saved = schedules::update(job).map_err(|e| bad(format!("{e:#}")))?;

    Ok(ToolOutput::text(format!(
        "已更新：「{}」\n节奏：{}\n下次：{}\n权限：{}\n目录：{}\n状态：{}",
        saved.title,
        describe(&saved.when, saved.weekdays_only),
        if saved.enabled {
            fmt_time(&saved.next_run_at)
        } else {
            "—".to_owned()
        },
        access_label(saved.access),
        saved.workdir.as_deref().unwrap_or("（连接的工作目录）"),
        if saved.enabled {
            "启用"
        } else {
            "已停用，不再触发"
        },
    )))
}

fn run_now_in(ctx: &ToolCtx, args: &Value) -> Result<ToolOutput, ToolExecutionError> {
    ctx.ensure_writable("跑定时任务")?;
    let id = json::text(args, "id");
    let job = find_own(id, &ctx.conn)?;
    schedules::run_now(&job.id)
        .map_err(|e| bad(format!("写 schedules.json 失败：{e:#}")))?
        .ok_or_else(|| bad(format!("没有 id 为 {} 的定时任务", job.id)))?;
    Ok(ToolOutput::text(format!(
        "已排上：「{}」会在 30 秒内开始跑（ticker 每 30 秒扫一次）。\
         它是**异步**的 —— 不要用 `sleep` 等，也不要反复 `schedule_list` 刷；\
         先向用户交付回执，跑完看它的专属会话（或用户之后再问「上次」）。",
        job.title
    )))
}

fn delete_in(ctx: &ToolCtx, args: &Value) -> Result<ToolOutput, ToolExecutionError> {
    ctx.ensure_writable("删定时任务")?;
    let id = json::text(args, "id");
    let job = find_own(id, &ctx.conn)?;
    // 正在跑的这一轮先拦下：删任务会连历史文件一起删，而那一轮收尾时会把终态行
    // 追加回同一个文件 ⇒ 左栏又冒出一条「已经没有会话」的假会话。界面那条删除走的是
    // 「先停、等收尾、再删」，工具这边没有等待的余地，索性让人等这一轮跑完。
    if !job.thread_id.trim().is_empty()
        && ctx
            .status
            .running_thread_ids(&job.connection)
            .iter()
            .any(|t| t == &job.thread_id)
    {
        return Err(bad(format!(
            "「{}」正在执行，现在删会把这一轮晾在半路（它的收尾记录还会再冒回来）。\
             等这一轮跑完再删，或先在界面上点「停止」。",
            job.title
        )));
    }
    // 删会话 = 元信息 + 记录，一个都不能少 —— 收在 `schedules::remove_job` 里。
    schedules::remove_job(&job.id).map_err(|e| bad(format!("{e:#}")))?;
    Ok(ToolOutput::text(format!(
        "已删除：「{}」，它的会话和执行记录也一起清了。",
        job.title
    )))
}

// ───────────────────────── 解析 / 人话 ─────────────────────────

/// `workdir` 解析：不填 = 这次会话的目录；填了就必须是存在的绝对路径。
///
/// ⚠️ 定时任务**没有越界授权**这条退路（没人可问），所以目录必须当场存在、
///    而且这就是它的边界（`docs/26` §7.1）。
fn resolve_dir(ctx: &ToolCtx, raw: Option<&str>) -> Result<std::path::PathBuf, ToolExecutionError> {
    let raw = raw.map(str::trim).filter(|s| !s.is_empty());
    let Some(raw) = raw else {
        return Ok(ctx.root.clone());
    };
    let p = std::path::PathBuf::from(raw);
    if !p.is_absolute() {
        return Err(bad(format!("workdir 要写绝对路径：{raw}")));
    }
    if !p.is_dir() {
        return Err(bad(format!("目录不存在：{raw}")));
    }
    Ok(p)
}

fn parse_when(v: &Value) -> Result<When, ToolExecutionError> {
    let kind = match json::text(v, "kind").trim() {
        "daily" => Kind::Daily,
        "weekly" => Kind::Weekly,
        "monthly" => Kind::Monthly,
        "interval" => Kind::Interval,
        other => {
            return Err(bad(format!(
                "when.kind 只认 daily / weekly / monthly / interval，收到「{other}」"
            )));
        }
    };
    let when = When {
        kind,
        at: json::text(v, "at").trim().to_owned(),
        days: json::array(v, "days")
            .iter()
            .filter_map(Value::as_u64)
            .map(|n| n as u32)
            .collect(),
        day_of_month: json::num(v, "day_of_month", 0) as u32,
        every_minutes: json::num(v, "every_minutes", 0) as u32,
    };
    // 结构化校验收在 `schedules::When::validate`（界面弹窗也走它，口径只有一份）。
    when.validate().map_err(bad)?;
    Ok(when)
}

/// 权限档的人话 —— 走 [`Access::label`]（唯一出口，界面那份是 `Access::short`）。
pub fn access_label(a: Access) -> &'static str {
    a.label()
}

/// 工具参数里的权限档：只认三个字面量；`None` / 空串的默认值由调用方决定
/// （`create` 沿用当前会话档，`update` 保持默认档）。
fn parse_access(v: Option<&Value>) -> Result<Access, ToolExecutionError> {
    let Some(raw) = v.and_then(Value::as_str).map(str::trim) else {
        return Ok(Access::default());
    };
    match raw {
        "" => Ok(Access::default()),
        "read_only" => Ok(Access::ReadOnly),
        "workdir_write" => Ok(Access::WorkdirWrite),
        "full_access" => Ok(Access::FullAccess),
        other => Err(bad(format!(
            "access 只认 read_only / workdir_write / full_access，收到「{other}」"
        ))),
    }
}

/// 人话节奏 —— 卡片和回执都用它，别让用户看 cron。
fn describe(w: &When, weekdays_only: bool) -> String {
    let cn = |d: u32| match d {
        1 => "一",
        2 => "二",
        3 => "三",
        4 => "四",
        5 => "五",
        6 => "六",
        _ => "日",
    };
    let base = match w.kind {
        Kind::Daily => format!("每天 {}", w.at),
        Kind::Weekly => {
            let mut ds = w.days.clone();
            ds.sort_unstable();
            ds.dedup();
            let names: Vec<String> = ds.iter().map(|d| format!("周{}", cn(*d))).collect();
            format!("每{} {}", names.join("、"), w.at)
        }
        Kind::Monthly => format!("每月 {} 号 {}", w.day_of_month, w.at),
        Kind::Interval => format!("每 {} 分钟", w.every_minutes),
    };
    if weekdays_only && w.kind != Kind::Interval {
        format!("{base}（只工作日）")
    } else {
        base
    }
}

/// RFC3339 → 「2026-10-23 09:00」。解析不了就原样回（别在回执里报错）。
fn fmt_time(rfc3339: &str) -> String {
    match chrono::DateTime::parse_from_rfc3339(rfc3339.trim()) {
        Ok(t) => t.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string(),
        Err(_) => rfc3339.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::local::Access;

    // ⚠️ 测试进程共用同一个 `projecty_dir()`（`main.rs::TEST_PROJECTY_DIR` 是进程级 OnceLock）
    //    ⇒ 每条测试用**独立的连接名**，只断言自己那一条，别去数全局条数。
    fn conn(tag: &str) -> String {
        format!("t-{tag}-{}", uuid::Uuid::now_v7().simple())
    }

    fn ctx(dir: &std::path::Path, conn: &str) -> ToolCtx {
        ToolCtx {
            root: dir.to_path_buf(),
            status: std::sync::Arc::new(crate::status::Status::new(&[])),
            run_id: "test-run".to_owned(),
            conn: conn.to_owned(),
            access: Access::default(),
            cloud_access: Default::default(),
            // 测试下不接 IM（不是群机器人会话）—— `im_fetch_history` 不注册。
            thread_id: None,
            im: None,
        }
    }

    fn tmp(tag: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!(
            "projecty-sched-{tag}-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&p).expect("建临时目录");
        p
    }

    fn mine(conn: &str) -> Vec<Job> {
        schedules::load()
            .into_iter()
            .filter(|j| j.connection == conn)
            .collect()
    }

    #[test]
    fn weekly_needs_days_and_weekday_range() {
        let e = parse_when(&json!({"kind":"weekly","at":"09:00"})).unwrap_err();
        assert!(format!("{e}").contains("days"), "{e}");
        let e = parse_when(&json!({"kind":"weekly","at":"09:00","days":[8]})).unwrap_err();
        assert!(format!("{e}").contains("1-7"), "{e}");
    }

    #[test]
    fn interval_rejects_too_frequent() {
        let e = parse_when(&json!({"kind":"interval","every_minutes":1})).unwrap_err();
        assert!(format!("{e}").contains("至少"), "{e}");
        assert!(parse_when(&json!({"kind":"interval","every_minutes":30})).is_ok());
    }

    #[test]
    fn daily_needs_a_clock_time() {
        let e = parse_when(&json!({"kind":"daily"})).unwrap_err();
        assert!(format!("{e}").contains("09:00"), "{e}");
        assert!(parse_when(&json!({"kind":"daily","at":"08:30"})).is_ok());
    }

    #[test]
    fn describe_reads_like_a_sentence() {
        let w = When {
            kind: Kind::Weekly,
            at: "09:00".into(),
            days: vec![3, 1],
            day_of_month: 0,
            every_minutes: 0,
        };
        assert_eq!(describe(&w, false), "每周一、周三 09:00");
        assert_eq!(describe(&w, true), "每周一、周三 09:00（只工作日）");
        let w = When {
            kind: Kind::Interval,
            at: String::new(),
            days: vec![],
            day_of_month: 0,
            every_minutes: 15,
        };
        assert_eq!(describe(&w, true), "每 15 分钟");
    }

    #[tokio::test]
    async fn create_writes_the_job_and_its_own_thread() {
        let dir = tmp("create");
        let c = conn("create");
        let k = ctx(&dir, &c);
        create_in(
            &k,
            &json!({
                "title": "每天早上看一眼",
                "prompt": "看看今天有什么任务",
                "when": { "kind": "daily", "at": "09:00" }
            }),
        )
        .await
        .expect("建得出来");

        let jobs = mine(&c);
        assert_eq!(jobs.len(), 1, "应该正好落了一条");
        let job = &jobs[0];
        assert_eq!(job.connection, c);
        assert!(!job.thread_id.is_empty(), "专属会话要当场分配");
        assert_eq!(
            job.workdir.as_deref(),
            Some(dir.display().to_string().as_str())
        );
        assert_eq!(job.access, k.access, "不填 access 要沿用当前会话的权限档");
        assert!(!job.next_run_at.is_empty(), "下次时间要算出来");

        // 会话也建出来了（卡片点进去不至于空 id）
        let threads = crate::threads::load(&c);
        let thread = threads
            .iter()
            .find(|t| t.id == job.thread_id)
            .expect("专属会话没建出来");
        assert_eq!(
            thread.access,
            Some(job.access),
            "专属会话的权限档要跟任务一致"
        );
    }

    /// 不填 `access` ⇒ 沿用当前会话；显式传的档仍然优先。
    #[tokio::test]
    async fn create_inherits_the_current_session_access() {
        let dir = tmp("inherit");
        let c = conn("inherit");
        let mut k = ctx(&dir, &c);
        k.access = Access::FullAccess;

        create_in(
            &k,
            &json!({"title":"继承","prompt":"p","when":{"kind":"daily","at":"09:00"}}),
        )
        .await
        .expect("完全访问会话里建任务不该再问");
        let inherited = &mine(&c)[0];
        assert_eq!(
            inherited.access,
            Access::FullAccess,
            "不填 access 要沿用当前会话的完全访问"
        );

        create_in(
            &k,
            &json!({
                "title":"显式只读","prompt":"p",
                "when":{"kind":"daily","at":"09:00"},
                "access":"read_only"
            }),
        )
        .await
        .expect("显式只读可以建");
        let explicit = mine(&c)
            .into_iter()
            .find(|j| j.title == "显式只读")
            .expect("第二条任务");
        assert_eq!(explicit.access, Access::ReadOnly, "显式档不能被继承覆盖");
    }

    #[tokio::test]
    async fn create_refuses_a_missing_workdir() {
        let dir = tmp("noworkdir");
        let c = conn("noworkdir");
        let k = ctx(&dir, &c);
        let e = create_in(
            &k,
            &json!({
                "title": "x", "prompt": "y",
                "when": {"kind":"daily","at":"09:00"},
                "workdir": "/nope/definitely/not/here"
            }),
        )
        .await
        .unwrap_err();
        assert!(format!("{e}").contains("目录不存在"), "{e}");
        assert!(mine(&c).is_empty(), "拒绝的创建不该落盘");
    }

    /// 只读档不能建定时任务 —— 任务到点会写文件、跑命令，建它等于绕开「只读」。
    /// 查不受影响（只读 = 不能写，不是不能看）。
    #[tokio::test]
    async fn read_only_may_not_create_schedules() {
        let dir = tmp("ro");
        let c = conn("ro");
        let mut k = ctx(&dir, &c);
        k.access = Access::ReadOnly;
        let e = create_in(
            &k,
            &json!({"title":"x","prompt":"y","when":{"kind":"daily","at":"09:00"}}),
        )
        .await
        .unwrap_err();
        assert!(format!("{e}").contains("只读"), "{e}");
        assert!(mine(&c).is_empty(), "拒绝的创建不该落盘");
        assert!(list_in(&k).contains("还没有定时任务"));
    }

    /// 把任务设成 `full_access` / 换个工作目录 ⇒ 要问人；无人值守（群里没人能批）⇒ 拒。
    /// 默认档 + 会话目录 ⇒ 不问，照建。
    #[tokio::test]
    async fn escalated_schedule_needs_a_human() {
        let dir = tmp("esc");
        let other = tmp("esc-out");
        let c = conn("esc");
        let k = ctx(&dir, &c);
        // 标成无人值守：`ensure_allowed` 直接拒（等价于群里 / 定时任务里没人能点允许）
        k.status.mark_unattended("test-run");
        let base = json!({"title":"t","prompt":"p","when":{"kind":"daily","at":"09:00"}});

        let mut full = base.clone();
        full["access"] = json!("full_access");
        let e = create_in(&k, &full).await.unwrap_err();
        assert!(e.message().contains("完全访问"), "{}", e.message());

        let mut away = base.clone();
        away["workdir"] = json!(other.display().to_string());
        let e = create_in(&k, &away).await.unwrap_err();
        assert!(
            e.message().contains(&other.display().to_string()),
            "{}",
            e.message()
        );

        assert!(mine(&c).is_empty(), "被拒的创建不该落盘");
        assert!(create_in(&k, &base).await.is_ok(), "默认档不该问人");
    }

    /// 「谁派的发回给谁」的**发起端**：群会话里建的任务，`origin` 要记下那个群。
    /// 不记 ⇒ `deliver_to_origin` 第一句就 return，结果永远发不回群（2026-10-27 用户报）。
    #[tokio::test]
    async fn group_created_job_carries_the_group_as_origin() {
        let dir = tmp("origin");
        let c = conn("origin");
        let mut k = ctx(&dir, &c);
        // 群机器人起跑前会登记 run → (bot, chat, handle)；这里照抄那条路。
        let im = std::sync::Arc::new(crate::im::ImState::default());
        let feishu: crate::config::FeishuConfig =
            serde_json::from_str(r#"{"app_id":"cli_test","app_secret":"s","connection":"c"}"#)
                .expect("最小飞书配置");
        im.run_register(
            "run-1",
            "cli_test",
            "oc_chat",
            "ou_asker",
            crate::im::PlatformHandle::Feishu(crate::im::feishu::api::FeishuApi::new(&feishu)),
        );
        k.run_id = "run-1".to_owned();
        k.im = Some(im);

        create_in(
            &k,
            &json!({"title":"群里吩咐的","prompt":"p","when":{"kind":"daily","at":"09:00"}}),
        )
        .await
        .expect("建得出来");

        let origin = mine(&c)[0]
            .origin
            .clone()
            .expect("群会话建的任务要带来源群");
        assert_eq!(origin.bot, "cli_test");
        assert_eq!(origin.chat_id, "oc_chat");
    }

    /// 工作台会话（没接 IM）建的任务没有来源群 ⇒ 结果只留在它自己的会话里，不发群。
    #[tokio::test]
    async fn workbench_created_job_has_no_origin() {
        let dir = tmp("noorigin");
        let c = conn("noorigin");
        create_in(
            &ctx(&dir, &c),
            &json!({"title":"工作台建的","prompt":"p","when":{"kind":"daily","at":"09:00"}}),
        )
        .await
        .expect("建得出来");
        assert!(mine(&c)[0].origin.is_none(), "工作台建的别带来源群");
    }

    #[tokio::test]
    async fn list_only_shows_this_connection() {
        let dir = tmp("list");
        let mine_conn = conn("list-a");
        let other_conn = conn("list-b");
        create_in(
            &ctx(&dir, &mine_conn),
            &json!({"title":"我的","prompt":"p","when":{"kind":"daily","at":"09:00"}}),
        )
        .await
        .unwrap();
        create_in(
            &ctx(&dir, &other_conn),
            &json!({"title":"别人的","prompt":"p","when":{"kind":"daily","at":"09:00"}}),
        )
        .await
        .unwrap();

        let text = list_in(&ctx(&dir, &mine_conn));
        assert!(text.contains("我的"), "{text}");
        assert!(!text.contains("别人的"), "别的连接的任务不该出现：{text}");
    }

    #[tokio::test]
    async fn update_and_delete_refuse_other_connections_jobs() {
        let dir = tmp("cross");
        let other_conn = conn("cross-b");
        create_in(
            &ctx(&dir, &other_conn),
            &json!({"title":"别人的","prompt":"p","when":{"kind":"daily","at":"09:00"}}),
        )
        .await
        .unwrap();
        let id = mine(&other_conn).remove(0).id;

        let me = ctx(&dir, &conn("cross-a"));
        let e = update_in(&me, &json!({"id": id, "enabled": false}))
            .await
            .unwrap_err();
        assert!(format!("{e}").contains("不属于这条连接"), "{e}");
        let e = delete_in(&me, &json!({"id": id})).unwrap_err();
        assert!(format!("{e}").contains("不属于这条连接"), "{e}");
        assert_eq!(mine(&other_conn).len(), 1, "跨连接删不该真删掉");
    }

    #[tokio::test]
    async fn update_can_stop_and_resume() {
        let dir = tmp("toggle");
        let c = conn("toggle");
        let k = ctx(&dir, &c);
        create_in(
            &k,
            &json!({"title":"停我","prompt":"p","when":{"kind":"daily","at":"09:00"}}),
        )
        .await
        .unwrap();
        let id = mine(&c).remove(0).id;

        update_in(&k, &json!({"id": id, "enabled": false}))
            .await
            .unwrap();
        assert!(!mine(&c)[0].enabled, "停用没生效");
        assert!(
            schedules::due(Local::now()).iter().all(|j| j.id != id),
            "停用的任务不该到点"
        );

        update_in(&k, &json!({"id": id, "enabled": true}))
            .await
            .unwrap();
        assert!(mine(&c)[0].enabled, "恢复没生效");
    }

    #[tokio::test]
    async fn delete_takes_its_thread_and_history_with_it() {
        let dir = tmp("del");
        let c = conn("del");
        let k = ctx(&dir, &c);
        create_in(
            &k,
            &json!({"title":"删我","prompt":"p","when":{"kind":"daily","at":"09:00"}}),
        )
        .await
        .unwrap();
        let job = mine(&c).remove(0);
        assert!(
            crate::threads::load(&c)
                .iter()
                .any(|t| t.id == job.thread_id),
            "前置：会话存在"
        );

        delete_in(&k, &json!({"id": job.id})).unwrap();
        assert!(mine(&c).is_empty(), "任务没删掉");
        assert!(
            !crate::threads::load(&c)
                .iter()
                .any(|t| t.id == job.thread_id),
            "专属会话该一起删"
        );
    }

    #[tokio::test]
    async fn run_now_makes_the_job_due_immediately() {
        let dir = tmp("runnow");
        let c = conn("runnow");
        let k = ctx(&dir, &c);
        create_in(
            &k,
            &json!({"title":"马上跑","prompt":"p","when":{"kind":"daily","at":"09:00"}}),
        )
        .await
        .unwrap();
        let id = mine(&c).remove(0).id;
        // 建出来时下次是明天 9 点 ⇒ 现在不该到点
        assert!(
            schedules::due(Local::now()).iter().all(|j| j.id != id),
            "刚建的不该立刻到点"
        );
        run_now_in(&k, &json!({"id": id})).unwrap();
        assert!(
            schedules::due(Local::now()).iter().any(|j| j.id == id),
            "run_now 之后应该到点"
        );
    }

    /// 无人值守（定时任务 / 事件自动执行）**一个定时任务工具都不给** ——
    /// 否则一条定时任务能自己再建一条，用户根本不知道是谁建的。
    #[test]
    fn unattended_runs_get_no_schedule_tools() {
        let dir = tmp("unattended");
        let c = conn("unattended");
        let k = ctx(&dir, &c);
        assert_eq!(tools(k.clone()).len(), 5, "有人在场：5 个都在");
        k.status.mark_unattended(&k.run_id);
        assert!(tools(k).is_empty(), "无人值守：一个都不该给");
    }
}
