//! 定时任务：job 定义、落盘、到点判定、到点起一轮 agent。
//!
//! 设计见 `docs/26-Agent定时任务设计.md`。三条硬边界在这里体现：
//!
//! - **一条任务一个连接**：`Job::connection` 是单值，身份 / 工作目录 / 会话都跟它走。
//! - **一条任务一条专属会话**：`Job::thread_id` 创建时分配，所有轮次都进它（"昨天干了什么"
//!   因此天然在上文里 —— `run_proactive` 按 `thread_id` 筛历史）。
//! - **跟着连接，但不看 `Connection.enabled`**：那枚开关管的是「事件要不要自动执行」，
//!   跟定时任务无关（2026-10-22 用户确认：连接没有「停用」这个概念）。连接**被删了**、
//!   或者**配置跑不了**（客户端没命令行入口 / 命令没装 / 内置助手没配模型 Key）
//!   ⇒ 跳过并记原因，不盲跑。ticker 每次触发**自己读配置**取当下的连接，配置改了不用重启它。
//!
//! 落盘是**一个 JSON 文件**（`crate::projecty_dir()/schedules.json`），不是数据库：
//! 定时任务的语义是「这台机器上的助手到点干活」，机器关了它就该停。

use chrono::{
    DateTime, Datelike, Duration as Gap, Local, LocalResult, NaiveDate, NaiveTime, TimeZone,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::status::{Status, Trigger};

/// 每轮扫多久。30 秒对「每天 9 点」这种粒度足够，也不至于让 `schedules.json` 被读太勤。
const TICK: std::time::Duration = std::time::Duration::from_secs(30);
/// 错过多久就不补跑了。机器休眠一晚上该补，出差一周回来不该一口气补 7 次。
const CATCH_UP: Gap = Gap::hours(24);
/// 等并发额度的上限。等太久说明连接被别的东西占满了，这次放弃（记 `missed`）。
const ACQUIRE_MAX: std::time::Duration = std::time::Duration::from_secs(600);
/// 间隔任务最短多少分钟。每次触发都是一整轮 agent（几十秒到几分钟、真金白银的 token），
/// 比这更勤基本等于「一直在跑」。
pub const INTERVAL_MIN: u32 = 5;
/// 连续失败多少次就自己停用（`docs/26` §8）。
///
/// 按「连续 3 次」而不是「一次」：provider 抖一下 / 网络抽风不该让所有任务全停。
pub const FAIL_STREAK_STOP: u32 = 3;

// ───────────────────────────── 数据 ─────────────────────────────

/// 文件访问档位收在 `assistant::local` —— 那里是**执行**它、**拦**它的地方，
/// 这里只负责把它随 job 一起落盘（`Job::access`）。
use crate::assistant::local::Access;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Daily,
    Weekly,
    Monthly,
    Interval,
}

/// 什么时候跑。**结构化四件套**而不是 cron 字符串：创建来自人话、展示也要人话。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct When {
    pub kind: Kind,
    /// `"09:00"`。`interval` 不用它。
    #[serde(default)]
    pub at: String,
    /// `weekly` 用：1 = 周一 … 7 = 周日。
    #[serde(default)]
    pub days: Vec<u32>,
    /// `monthly` 用：几号（当月没有这一天就取月末）。
    #[serde(default)]
    pub day_of_month: u32,
    /// `interval` 用：每多少分钟。
    #[serde(default)]
    pub every_minutes: u32,
}

impl When {
    /// 结构化校验：错在哪就说哪，别等到点才发现算不出来。
    ///
    /// **唯一出口** —— 对话工具（`schedule_create`）和界面弹窗（`POST /api/schedules`）
    /// 都调它，免得两处对「weekly 要不要填 days」各有一套说法。
    pub fn validate(&self) -> Result<(), String> {
        match self.kind {
            Kind::Interval => {
                if self.every_minutes == 0 {
                    return Err("interval 要填 every_minutes（分钟数）".to_owned());
                }
                if self.every_minutes < INTERVAL_MIN {
                    return Err(format!(
                        "间隔太短（{} 分钟），至少 {INTERVAL_MIN} 分钟",
                        self.every_minutes
                    ));
                }
            }
            Kind::Daily => {
                if self.at.trim().is_empty() {
                    return Err("daily 要填 at，写成 \"09:00\"".to_owned());
                }
            }
            Kind::Weekly => {
                if self.at.trim().is_empty() {
                    return Err("weekly 要填 at，写成 \"09:00\"".to_owned());
                }
                if self.days.is_empty() {
                    return Err("weekly 要填 days（1 = 周一 … 7 = 周日）".to_owned());
                }
                if self.days.iter().any(|d| !(1..=7).contains(d)) {
                    return Err("days 只能是 1-7（1 = 周一，7 = 周日）".to_owned());
                }
            }
            Kind::Monthly => {
                if self.at.trim().is_empty() {
                    return Err("monthly 要填 at，写成 \"09:00\"".to_owned());
                }
                if !(1..=31).contains(&self.day_of_month) {
                    return Err("monthly 要填 day_of_month（1-31）".to_owned());
                }
            }
        }
        // 最后再试算一次：`at` 写成 `25:99` 这种，上面的检查过得了，但算不出下次。
        if next_after(self, false, Local::now()).is_none() {
            return Err("这个节奏算不出下一次执行时间（at 要写成 09:00 这种）".to_owned());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LastRun {
    #[serde(default)]
    pub at: String,
    /// `ok` / `failed` / `skipped`（跟 `RunRecord::status` 同一套字面量）。
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub run_id: String,
    #[serde(default)]
    pub summary: String,
}

/// 这条定时任务是**谁派下来的** —— 跑完把结果发回去的那个群。
///
/// 通用逻辑（2026-10-27 用户）：「谁发出的任务产生了定时任务，定时任务消息就推给谁」。
/// 群会话里 @ 机器人建的任务会带这一段（`schedule_create` 从 `ImState::run_lookup`
/// 反查当时那个群），跑完 agentd 主动把结果发回去；界面上建的任务没有来源群 ⇒
/// 结果只留在它自己的会话里（侧页能看到），不发群。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobOrigin {
    /// 哪个机器人 —— `ImState` 的键（飞书 `app_id` / 企微 `wecom:<bot_id>` / 钉钉 client_id）。
    pub bot: String,
    /// 发到哪个群（平台侧的 chat_id）。
    pub chat_id: String,
    /// 群名，只给界面显示。拿不到就空 —— **绝不回落显示 chat_id**。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub chat_name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub title: String,
    /// 自包含 —— 这一轮看不到创建时的对话。
    pub prompt: String,
    /// **单值**：身份（API Key）、工作目录、会话都属于这个连接。
    pub connection: String,
    /// 空 = 用连接的工作目录。
    #[serde(default)]
    pub workdir: Option<String>,
    /// 这条任务的文件访问档位（`crate::assistant::local::Access`）。
    ///
    /// 2026-10-23 用户拍板：三种自动化的权限**都可配**，这里是定时任务那份真值。
    /// `#[serde(default)]` = 老任务没存过 ⇒ **默认权限**（`workdir_write`：敏感文件 /
    /// 目录外都要授权，而无人值守没人可问 ⇒ 拒）。
    /// ⚠️ 与客户端一样**只在创建时定**：改这条任务时表单送什么就是什么（`update` 整份覆盖），
    ///    但不跟着会话走 —— 权限是「这条任务被授权干什么」，不是「这条会话怎么跑」。
    #[serde(default)]
    pub access: Access,
    /// 这条定时任务的云端写权限档位（docs/36 C7）。
    ///
    /// ⚠️ 只有 `read_only` / `open` 两档 —— 受控档要等人答，定时任务没人回。
    /// `None` = 跟随这条任务专属会话的配置；若会话是受控档，需要审核的写直接拒。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_access: Option<crate::assistant::cloud_access::CloudMode>,
    /// 专属会话 id（`crate::threads`）。创建时分配，永不复用。
    ///
    /// ⚠️ `#[serde(default)]`：手写 `schedules.json` 时可以留空，第一次 tick 会补一个
    ///    并写回 —— 不补的话每次触发都换一条会话，「昨天干了什么」就断了。
    #[serde(default)]
    pub thread_id: String,
    /// 谁派下来的（只有群会话建的任务才有）—— 跑完把结果发回这个群，见 [`JobOrigin`]。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<JobOrigin>,
    pub when: When,
    /// 只跳周六日。**不做节假日表** —— 内网自部署，各家节假日不同，不猜。
    #[serde(default)]
    pub weekdays_only: bool,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub created_at: String,
    /// RFC3339 带本地偏移。空 = 还没算过（第一次见到就按 `now` 算，当场跑）。
    #[serde(default)]
    pub next_run_at: String,
    #[serde(default)]
    pub last_run: Option<LastRun>,
    #[serde(default)]
    pub fail_streak: u32,
    #[serde(default)]
    pub missed: u32,
    /// 这条任务用哪家的模型跑（provider id，`config::AssistantSettings::keys` 里的一个）。
    ///
    /// 空 = 跟随全局（`assistant.active_provider`）。**只在会话是内置助手时有意义** ——
    /// 外部 CLI 的模型由它自己的配置决定。2026-10-24 用户：三种自动化都要能选模型。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// 这条任务用哪个模型（provider 下的模型 id）。空 = 跟随全局。
    ///
    /// ⚠️ 与 `provider` **成对**才有意义：只填模型不填 provider 时，模型名按全局那家解析
    ///    （自建网关的别名模型就这样用）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// 这条任务用哪个客户端跑（`clients.rs` 的 id）。`None` = 内置助手（老任务全是它）。
    ///
    /// ⚠️ **只在创建时生效**：它只用来给专属会话落库，之后一律以 `Thread.client` 为准
    ///    （客户端跟着会话走，建完不许改 —— 改 `client` 不会把已有会话换一家）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    jobs: Vec<Job>,
}

// ───────────────────────────── 落盘 ─────────────────────────────

/// 读-改-写互斥。
///
/// ⚠️ 两个写者会同时碰这个文件：**ticker**（`mark_run` / `skip_once`）和**对话里的工具**
///    （`schedule_create` / `update` / `delete` / `run_now`）。`upsert` 是「整份 load 出来
///    改一条再整份 save 回去」—— 不加锁就是典型的丢失更新：ticker 刚记完这次结果，
///    工具那边拿着旧快照 save 一遍，结果就没了。
static GATE: Mutex<()> = Mutex::new(());

/// 拿锁；被毒化了也照常用（这里没有「写一半 panic 就永远锁死」的道理）。
fn gate() -> std::sync::MutexGuard<'static, ()> {
    GATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn path() -> PathBuf {
    // ⚠️ 走 `projecty_dir()`（唯一出口）—— 测试下它被换到临时目录。
    crate::projecty_dir().join("schedules.json")
}

/// 读全部任务。读不动 / 解析失败 = 空，**不报错**（坏文件不该把 ticker 打死）。
pub fn load() -> Vec<Job> {
    let Ok(text) = std::fs::read_to_string(path()) else {
        return Vec::new();
    };
    match serde_json::from_str::<File>(&text) {
        Ok(f) => f.jobs,
        Err(e) => {
            tracing::warn!(error = %e, "schedules.json 解析失败，当作没有定时任务");
            Vec::new()
        }
    }
}

/// 整份写回。**原子**：先写 `.tmp` 再 rename —— 这文件被 ticker 和界面同时碰，
/// 写一半断电就是「所有定时任务消失」。
pub fn save(jobs: &[Job]) -> anyhow::Result<()> {
    let p = path();
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let body = serde_json::to_string_pretty(&File {
        version: 1,
        jobs: jobs.to_vec(),
    })?;
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, body.as_bytes())?;
    std::fs::rename(&tmp, &p)?;
    Ok(())
}

/// 连接**改名** ⇒ 定时任务里的 `connection` 跟着改，返回改了几条。
///
/// ⚠️ 任务的 `connection` 是**名字**（不是 id）：名字一改，这些任务就挂在一个不存在的
///    连接上 —— 界面上按当前连接过滤 ⇒ 任务凭空消失，ticker 也跑不动。改名迁移的唯一
///    出口是 `ui::put_config`（跟会话 / 历史文件一起搬）。
pub fn rename_connection(old: &str, new: &str) -> usize {
    let old = old.trim();
    if old.is_empty() || old == new.trim() {
        return 0;
    }
    let _g = gate();
    let mut jobs = load();
    let mut n = 0usize;
    for j in jobs.iter_mut() {
        if j.connection.trim() == old {
            j.connection = new.trim().to_owned();
            n += 1;
        }
    }
    if n == 0 {
        return 0;
    }
    match save(&jobs) {
        Ok(()) => tracing::info!(from = old, to = new.trim(), n, "连接改名：定时任务已跟着改"),
        Err(e) => tracing::warn!(from = old, error = %e, "连接改名：定时任务改不动"),
    }
    n
}

/// 连接**删掉** ⇒ 挂在这条连接上的定时任务一起删（返回删了几条）。
///
/// ⚠️ 留着就是死任务：`tick` 到点只会报「连接已不存在」并跳过，界面上也永远看不到
///    它们（按连接过滤）—— 用户删了连接却还剩一堆跑不了的定时任务（2026-11-08）。
pub fn delete_connection(name: &str) -> usize {
    let name = name.trim();
    if name.is_empty() {
        return 0;
    }
    let _g = gate();
    let mut jobs = load();
    let before = jobs.len();
    jobs.retain(|j| j.connection.trim() != name);
    let n = before - jobs.len();
    if n == 0 {
        return 0;
    }
    match save(&jobs) {
        Ok(()) => tracing::info!(connection = name, n, "删除连接：定时任务已一并删除"),
        Err(e) => tracing::warn!(connection = name, error = %e, "删除连接：定时任务删不掉"),
    }
    n
}

/// 新增或覆盖一条（按 id）。`next_run_at` 空着就按 `when` 算一次。
///
/// 唯一调用方是 `assistant::schedule_tools::schedule_create` / `schedule_update`。
pub fn upsert(job: Job) -> anyhow::Result<Job> {
    let _g = gate();
    let mut jobs = load();
    let mut job = job;
    if job.next_run_at.trim().is_empty() {
        job.next_run_at = next_after(&job.when, job.weekdays_only, Local::now())
            .map(|t| t.to_rfc3339())
            .unwrap_or_default();
    }
    match jobs.iter_mut().find(|j| j.id == job.id) {
        Some(slot) => *slot = job.clone(),
        None => jobs.push(job.clone()),
    }
    save(&jobs)?;
    Ok(job)
}

/// 删一条。唯一调用方是 `schedule_delete`（会话由调用方一起清）。
pub fn remove(id: &str) -> anyhow::Result<bool> {
    let _g = gate();
    let mut jobs = load();
    let before = jobs.len();
    jobs.retain(|j| j.id != id);
    if jobs.len() == before {
        return Ok(false);
    }
    save(&jobs)?;
    Ok(true)
}

/// 建一条任务的输入 —— 对话工具和界面弹窗共用的形状。
pub struct NewJob {
    pub title: String,
    /// 每次触发时喂给 agent 的指令（**自包含**：那一轮看不到任何对话）。
    pub prompt: String,
    /// 绑哪条连接。一条任务一个连接，身份 / 目录 / 会话都跟它走。
    pub connection: String,
    /// 空 = 用连接的工作目录。
    pub workdir: Option<String>,
    /// 文件访问档位（`Access`）。`None` = 默认权限（`workdir_write`）。
    pub access: Option<Access>,
    /// 云端写权限档位（docs/36 C7）：只认 `read_only` / `open`，受控档在定时任务里没有意义。
    pub cloud_access: Option<crate::assistant::cloud_access::CloudMode>,
    /// 用哪家的模型（provider id）。`None` = 跟随全局。
    pub provider: Option<String>,
    /// 用哪个模型。`None` = 跟随全局。
    pub model: Option<String>,
    /// 用哪个客户端跑（`clients.rs` 的 id）。`None` = 内置助手。
    pub client: Option<String>,
    /// 谁派下来的（群会话建的任务才有）。`None` = 界面上建的，跑完不发群。
    pub origin: Option<JobOrigin>,
    pub when: When,
    pub weekdays_only: bool,
}

/// 建一条：校验 → 分配 id + 专属会话 → 算出下次时间 → 落盘。
///
/// **唯一出口**：`schedule_create` 工具和 `POST /api/schedules` 都走它，
/// 免得两处对默认值 / 校验各有一套说法。
pub fn create(spec: NewJob) -> anyhow::Result<Job> {
    spec.when.validate().map_err(|e| anyhow::anyhow!(e))?;
    let title: String = spec.title.trim().chars().take(60).collect();
    if title.is_empty() {
        anyhow::bail!("标题不能为空");
    }
    if spec.prompt.trim().is_empty() {
        anyhow::bail!("指令不能为空（它是每次触发时喂给 agent 的那句话）");
    }
    if spec.cloud_access == Some(crate::assistant::cloud_access::CloudMode::Guarded) {
        anyhow::bail!("定时任务不支持受控档：到点没人能点门阀，只能选只读或放开");
    }
    let next = next_after(&spec.when, spec.weekdays_only, Local::now())
        .ok_or_else(|| anyhow::anyhow!("这个节奏算不出下一次执行时间"))?;
    let thread_id = uuid::Uuid::now_v7().to_string();
    // 客户端只在**这一刻**决定（随后写进专属会话就锁死，见 `threads::ensure`）。
    let client = crate::config::filled(spec.client.as_deref()).map(str::to_owned);
    let job = Job {
        id: uuid::Uuid::now_v7().to_string(),
        title,
        prompt: spec.prompt.trim().to_owned(),
        connection: spec.connection,
        workdir: spec.workdir,
        access: spec.access.unwrap_or_default(),
        cloud_access: spec.cloud_access,
        provider: spec
            .provider
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty()),
        model: spec
            .model
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty()),
        client: client.clone(),
        thread_id: thread_id.clone(),
        origin: spec.origin,
        when: spec.when,
        weekdays_only: spec.weekdays_only,
        enabled: true,
        created_at: Local::now().to_rfc3339(),
        next_run_at: next.to_rfc3339(),
        last_run: None,
        fail_streak: 0,
        missed: 0,
    };
    let saved = upsert(job)?;
    // 专属会话**现在就建**：卡片点进去能看到「还没跑过」，而不是一个打不开的空 id。
    // 客户端在这一步就写进会话、之后锁死（`threads::ensure` 只认首次创建时的那份）：
    // 没选就是内置助手，选了外部 CLI 就是它 —— 建完改 `Job.client` 不会把会话换一家。
    // ⚠️ 失败不拦：会话少一条是小事，任务建不起来才是大事。
    if let Some(dir) = crate::config::filled(saved.workdir.as_deref()) {
        if let Err(e) = crate::threads::ensure(
            &saved.connection,
            &saved.thread_id,
            Some(dir),
            &saved.title,
            Some(crate::clients::client_of(saved.client.as_deref())),
        ) {
            tracing::warn!(error = %format!("{e:#}"), "定时任务建好了但专属会话没建出来");
        } else if let Err(e) =
            crate::threads::set_access(&saved.connection, &saved.thread_id, saved.access)
        {
            // 专属会话的权限档跟任务一致：点进去看到的就是它到点会用的那一档。
            tracing::warn!(error = %format!("{e:#}"), "定时任务专属会话的权限档没记下来");
        }
    }
    Ok(saved)
}

/// 改一条：整份覆盖，但**下次时间重算** —— 改了节奏不重算，它就还按旧时间跑。
pub fn update(mut job: Job) -> anyhow::Result<Job> {
    job.when.validate().map_err(|e| anyhow::anyhow!(e))?;
    if job.title.trim().is_empty() {
        anyhow::bail!("标题不能为空");
    }
    if job.prompt.trim().is_empty() {
        anyhow::bail!("指令不能为空");
    }
    job.next_run_at = next_after(&job.when, job.weekdays_only, Local::now())
        .map(|t| t.to_rfc3339())
        .unwrap_or_default();
    if job.enabled && job.next_run_at.is_empty() {
        anyhow::bail!("这个节奏算不出下一次执行时间");
    }
    let saved = upsert(job)?;
    // 权限档改了 ⇒ 专属会话跟着改；点进去看到的和到点实际用的保持一致。
    if !saved.thread_id.trim().is_empty()
        && let Err(e) =
            crate::threads::set_access(&saved.connection, &saved.thread_id, saved.access)
    {
        tracing::warn!(error = %format!("{e:#}"), "定时任务专属会话的权限档没同步");
    }
    Ok(saved)
}

/// 删一条：任务 + 它的专属会话 + 那条会话的执行记录（跟「删会话」同一套出口）。
///
/// `Ok(None)` = 本来就没这条。
pub fn remove_job(id: &str) -> anyhow::Result<Option<Job>> {
    let Some(job) = get(id) else {
        return Ok(None);
    };
    if !remove(&job.id)? {
        return Ok(None);
    }
    if !job.thread_id.trim().is_empty() {
        let _ = crate::threads::remove(&job.connection, &job.thread_id);
        let _ = crate::history::remove_thread(&job.connection, &job.thread_id);
        // 删定时任务专属会话：三份一起走，留一份链文件就成了孤儿。
        let _ = crate::sessions::remove_thread(&job.connection, &job.thread_id);
    }
    Ok(Some(job))
}

/// 按 id 取一条（工具改完要回显，得拿到落盘后的样子）。
pub fn get(id: &str) -> Option<Job> {
    load().into_iter().find(|j| j.id == id)
}

/// 立刻跑一次：把 `next_run_at` 拨到「现在」，ticker 下一轮（≤30 秒）就捞到它。
///
/// ⚠️ **不直接起 agent**：起 agent 要许可、要 `inflight` 去重、要配置，那些都在
///    `tick_once` 里 —— 在这里再走一遍等于把并发闸和去重逻辑抄一份。
///    拨时间的副作用只有一个：`advance` 会从**现在**往后算下次，这正是想要的
///    （「试跑一次」不该把正式节奏往后推一整周期）。
pub fn run_now(id: &str) -> anyhow::Result<Option<Job>> {
    let _g = gate();
    let mut jobs = load();
    // ⚠️ 先取下标再动 —— 拿着 `iter_mut` 的借用去 `save(&jobs)` 是借用冲突。
    let Some(idx) = jobs.iter().position(|j| j.id == id) else {
        return Ok(None);
    };
    jobs[idx].enabled = true;
    jobs[idx].next_run_at = chrono::Local::now().to_rfc3339();
    let out = jobs[idx].clone();
    save(&jobs)?;
    Ok(Some(out))
}

/// 这条连接**跑不跑得了**定时任务。`Some(原因)` = 跑不了，跳过这次并记原因。
///
/// ⚠️ 不看 `Connection.enabled`（那是「事件要不要自动执行」）。
/// ⚠️ 不记 `fail_streak`：配置问题不是「执行失败」，用户改完配置下一轮就好了，
///    连记三次把任务自动停用反而是坑（`skip_once` 只 `missed++`）。
pub fn config_problem(
    cfg: &crate::config::Config,
    conn: &crate::config::Connection,
    thread_id: &str,
) -> Option<String> {
    // ⚠️ 客户端跟着会话走（2026-10-22 用户）：看的是**专属会话落库的 client**，
    //    不再看连接 —— 连接后来换了客户端不影响已在的任务。会话没建 / 老会话
    //    没存过 ⇒ 当内置助手（任务创建时落的就是它）。
    let client = crate::threads::find(&conn.name, thread_id)
        .and_then(|t| t.client)
        .unwrap_or_else(|| crate::clients::ASSISTANT_ID.to_owned());
    // ⚠️ 2026-10-23 起**外部 CLI 也能跑定时任务**（headless + 复用同一个 CLI 会话）。
    //    代价要说清：那一路上 agentd 只是「到点把指令喂给一个子进程」，三档权限、
    //    无人值守拦截都管不到它（权限靠 CLI 自己的 flag）—— 这是有意的取舍。
    //    但**工作目录仍然必须有**：目录就是子进程的 cwd，`tick_once` 里那条检查对它一样成立。
    if !crate::clients::is_builtin(&client) {
        // 没有命令行入口（GUI 客户端）/ 只有交互式终端 ⇒ 结构上跑不了，直接说清。
        if let Some(why) = crate::clients::cannot_run_reason(&client) {
            return Some(why);
        }
        // 命令没装：每次都起不来，跑满三次还会被自动停用 —— 不如现在就直说。
        if let Some(hd) = crate::clients::headless_of(&client)
            && crate::clients::program_path(hd.program).is_none()
        {
            return Some(format!(
                "找不到 {} 命令，先装好它或确认在 PATH 里",
                hd.program
            ));
        }
        return None;
    }
    // 模型 Key 一个都没有 ⇒ 起 agent 必然 401，跑也是白跑。
    let has_key = cfg
        .assistant
        .keys
        .values()
        .any(|k| !k.api_key.trim().is_empty());
    if !has_key {
        return Some("内置助手还没配模型 API Key".to_owned());
    }
    None
}

/// 把 `next_run_at` 推到下一次。算不出来（`at` 写坏了）⇒ **停用**这条任务：
/// 空 `next_run_at` 在 `due()` 里等于「到点」，不停用就会每 30 秒跑一次。
fn advance(job: &mut Job) -> bool {
    match next_after(&job.when, job.weekdays_only, Local::now()) {
        Some(t) => {
            job.next_run_at = t.to_rfc3339();
            true
        }
        None => {
            job.enabled = false;
            job.next_run_at.clear();
            false
        }
    }
}

/// 一次执行结束后回写：`last_run` / `fail_streak` / `next_run_at`。
///
/// ⚠️ `next_run_at` 从**现在**往后算，不是从上一个 `next_run_at` —— 否则机器睡了两天，
///    醒来会连着补好几次。
pub fn mark_run(id: &str, status: &str, run_id: &str, summary: &str) -> anyhow::Result<()> {
    let _g = gate();
    let mut jobs = load();
    let Some(job) = jobs.iter_mut().find(|j| j.id == id) else {
        return Ok(());
    };
    job.last_run = Some(LastRun {
        at: chrono::Local::now().to_rfc3339(),
        status: status.to_owned(),
        run_id: run_id.to_owned(),
        summary: summary.chars().take(160).collect(),
    });
    // 「失败」只认 `failed`。`ok` 和 `stopped`（人手动停的）都不算 —— 以前只认 `ok`，
    // 手动停三次就把任务自动停用，还写着「连续失败 3 次」（2026-10-29 审计）。
    // 字面量跟 `runner.rs` 的 `OK` / `STOPPED` 同一套（那里是私有的，认的是这三个值）。
    match status {
        "ok" | "stopped" => job.fail_streak = 0,
        _ => job.fail_streak += 1,
    }
    if !advance(job) {
        job.last_run.as_mut().unwrap().summary =
            "时间表达式无效（at 要写成 09:00），已停用".to_owned();
    }
    // 连续失败到线 ⇒ 自己停用。不停的话，Key 过期 / 模型 401 会让它按节奏一直白烧。
    // ⚠️ 只在**还启用着**的时候改，免得把「用户手动停用」的原因盖掉。
    if job.fail_streak >= FAIL_STREAK_STOP && job.enabled {
        job.enabled = false;
        let why = job
            .last_run
            .as_ref()
            .map(|l| l.summary.clone())
            .unwrap_or_default();
        job.last_run.as_mut().unwrap().summary =
            format!("已连续失败 {FAIL_STREAK_STOP} 次，自动停用。上次原因：{why}")
                .chars()
                .take(160)
                .collect();
    }
    save(&jobs)
}

/// 补一个专属会话 id 并写回（手写的 job 没填时用）。
fn set_thread_id(id: &str, thread_id: &str) -> anyhow::Result<()> {
    let _g = gate();
    let mut jobs = load();
    let Some(job) = jobs.iter_mut().find(|j| j.id == id) else {
        return Ok(());
    };
    job.thread_id = thread_id.to_owned();
    save(&jobs)
}

/// 只推进时间、不跑（错过太久 / 并发拿不到额度）。
pub fn skip_once(id: &str, why: &str) -> anyhow::Result<()> {
    let _g = gate();
    let mut jobs = load();
    let Some(job) = jobs.iter_mut().find(|j| j.id == id) else {
        return Ok(());
    };
    job.missed += 1;
    job.last_run = Some(LastRun {
        at: chrono::Local::now().to_rfc3339(),
        status: "skipped".to_owned(),
        run_id: String::new(),
        summary: why.chars().take(160).collect(),
    });
    advance(job);
    save(&jobs)
}

// ───────────────────────────── 时间 ─────────────────────────────

fn parse_at(at: &str) -> Option<NaiveTime> {
    let at = at.trim();
    NaiveTime::parse_from_str(at, "%H:%M")
        .or_else(|_| NaiveTime::parse_from_str(at, "%H:%M:%S"))
        .ok()
}

fn local_at(date: NaiveDate, time: NaiveTime) -> Option<DateTime<Local>> {
    let naive = date.and_time(time);
    match Local.from_local_datetime(&naive) {
        LocalResult::Single(dt) => Some(dt),
        // 夏令时边界：能取到哪个取哪个（中国没有夏令时，但别为此 panic）。
        LocalResult::Ambiguous(a, _) => Some(a),
        LocalResult::None => None,
    }
}

fn is_weekend(d: NaiveDate) -> bool {
    matches!(d.weekday().number_from_monday(), 6 | 7)
}

fn days_in_month(year: i32, month: u32) -> u32 {
    let (ny, nm) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let first_next = NaiveDate::from_ymd_opt(ny, nm, 1).expect("月份合法");
    let last = first_next.pred_opt().expect("1 号前一天一定存在");
    last.day()
}

/// 严格大于 `from` 的下一次触发时刻。算不出来（表达式坏了）⇒ `None`。
pub fn next_after(
    when: &When,
    weekdays_only: bool,
    from: DateTime<Local>,
) -> Option<DateTime<Local>> {
    match when.kind {
        Kind::Interval => {
            let mins = when.every_minutes.max(1) as i64;
            Some(from + Gap::minutes(mins))
        }
        Kind::Daily => {
            let time = parse_at(&when.at)?;
            let mut day = from.date_naive();
            // 370 = 一年多的余量，只为防「at 写坏了」时死循环。
            for _ in 0..370 {
                if !(weekdays_only && is_weekend(day)) {
                    if let Some(dt) = local_at(day, time) {
                        if dt > from {
                            return Some(dt);
                        }
                    }
                }
                day = day.succ_opt()?;
            }
            None
        }
        Kind::Weekly => {
            let time = parse_at(&when.at)?;
            let days = if when.days.is_empty() {
                vec![from.weekday().number_from_monday()]
            } else {
                when.days.clone()
            };
            let mut day = from.date_naive();
            for _ in 0..15 {
                let wd = day.weekday().number_from_monday();
                if days.contains(&wd) && !(weekdays_only && is_weekend(day)) {
                    if let Some(dt) = local_at(day, time) {
                        if dt > from {
                            return Some(dt);
                        }
                    }
                }
                day = day.succ_opt()?;
            }
            None
        }
        Kind::Monthly => {
            let time = parse_at(&when.at)?;
            let want = when.day_of_month.max(1);
            let (mut year, mut month) = (from.year(), from.month());
            for _ in 0..24 {
                let day = want.min(days_in_month(year, month));
                if let Some(mut date) = NaiveDate::from_ymd_opt(year, month, day) {
                    // 「周六日顺延到下一个工作日」：往后挪到周一，可能跨月（下个月照常还有一次）。
                    if weekdays_only {
                        while is_weekend(date) {
                            date = date.succ_opt()?;
                        }
                    }
                    if let Some(dt) = local_at(date, time) {
                        if dt > from {
                            return Some(dt);
                        }
                    }
                }
                month += 1;
                if month > 12 {
                    month = 1;
                    year += 1;
                }
            }
            None
        }
    }
}

/// 到点该跑的任务（`enabled` 且 `next_run_at <= now`；`next_run_at` 空也算到点）。
pub fn due(now: DateTime<Local>) -> Vec<Job> {
    load()
        .into_iter()
        .filter(|j| j.enabled)
        .filter(|j| match parse_when(j) {
            Some(t) => t <= now,
            // 解析不出来（手写坏了）⇒ 当作到点，让 tick 把它记成失败并推进时间，
            // 否则这条任务会永远卡在原地、也没有任何提示。
            None => true,
        })
        .collect()
}

fn parse_when(job: &Job) -> Option<DateTime<Local>> {
    let raw = job.next_run_at.trim();
    if raw.is_empty() {
        return None;
    }
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|t| t.with_timezone(&Local))
}

// ───────────────────────────── 到点干活 ─────────────────────────────

/// ticker：每 30 秒扫一次。**进程内一条**，不跟连接绑。
///
/// `im` 只为一件事：任务跑完要「发回当初派活的那个群」，得从它那儿按 bot_key 取句柄。
pub async fn run_ticker(status: Arc<Status>, config_path: PathBuf, im: Arc<crate::im::ImState>) {
    tracing::info!("定时任务 ticker 启动");
    loop {
        if let Err(e) = tick_once(&status, &config_path, &im).await {
            tracing::warn!(error = %format!("{e:#}"), "定时任务扫描出错");
        }
        tokio::time::sleep(TICK).await;
    }
}

async fn tick_once(
    status: &Arc<Status>,
    config_path: &std::path::Path,
    im: &Arc<crate::im::ImState>,
) -> anyhow::Result<()> {
    let now = Local::now();
    let jobs = due(now);
    if jobs.is_empty() {
        return Ok(());
    }
    // 每次触发**自己读配置**：拿当下的连接与 assistant 设置（改配置不用重启 ticker，
    // 也不会拿着旧 Key 去跑）。
    // ⚠️ 用 `load_or_default` 而不是 `load`：配置文件还没建（全新安装）时它给一份空配置，
    //    于是每条任务都记「连接不存在」并推进时间 —— 不会卡在原地每 30 秒重试。
    let cfg = crate::config::Config::load_or_default(config_path)?;
    for job in jobs {
        // 同一 job 不并发：上次还在跑就跳过这次（不排队，避免堆积）。
        // ⚠️ 得记一笔 `missed` 并推进时间，否则这段时间每 30 秒都会走到这儿、
        //    而 `last_run` 上什么也看不出来（用户只看到「上次是两小时前」）。
        //
        // 占位凭证在这里拿：之后每个 `continue` / `return` / panic 都由它的 `Drop` 释放
        // —— 以前是每个跳过分支手工 `remove`、spawn 体末尾再来一次，漏一处就永久卡住。
        // ⚠️ 表在 `Status` 里（跟「谁在跑」同一张真值表），不再是 ticker 的私有变量。
        let Some(claim) = status.begin_job(&job.id) else {
            let _ = skip_once(&job.id, "上一轮还在跑，跳过这次");
            continue;
        };
        let Some(conn) = cfg.connection_for(&job.connection) else {
            let _ = skip_once(&job.id, &format!("连接「{}」已不存在", job.connection));
            continue;
        };
        // 配置跑不了（会话客户端不是内置助手 / 没配模型 Key）⇒ 跳过，不盲跑。
        if let Some(why) = config_problem(&cfg, &conn, &job.thread_id) {
            let _ = skip_once(&job.id, &why);
            continue;
        }
        // 错过太久就不补跑（只推进时间）。
        if let Some(at) = parse_when(&job) {
            if now.signed_duration_since(at) > CATCH_UP {
                let _ = skip_once(&job.id, "错过太久，跳过这次（机器休眠 / 助手没在跑）");
                continue;
            }
        }
        // 没有工作目录就不跑：内置助手的工具全挂在目录上，空目录等于白跑一趟。
        let dir = crate::config::filled(job.workdir.as_deref())
            .or_else(|| crate::config::filled(conn.workdir.as_deref()))
            .map(PathBuf::from);
        let Some(dir) = dir else {
            let _ = skip_once(&job.id, "没有工作目录（任务和连接都没填）");
            continue;
        };
        if !dir.is_dir() {
            let _ = skip_once(&job.id, &format!("工作目录不存在：{}", dir.display()));
            continue;
        }
        // 专属会话：手写的 job 可能没填 id ⇒ 补一个并写回（不然每次都换会话）。
        let mut job = job;
        if job.thread_id.trim().is_empty() {
            job.thread_id = uuid::Uuid::now_v7().to_string();
            let _ = set_thread_id(&job.id, &job.thread_id);
        }
        // 专属会话：确保它在，并拿回它落库的客户端（客户端跟着会话走：建任务时定的那家，
        // 连接后来换了客户端不影响这条任务，2026-10-22 用户）。
        // `None` = 已存在的会话不覆盖它存的 client（锁定语义）。
        let thread_client =
            crate::threads::ensure(&conn.name, &job.thread_id, dir.to_str(), &job.title, None)
                .ok()
                .and_then(|t| t.client)
                .unwrap_or_else(|| crate::clients::ASSISTANT_ID.to_owned());
        // 老任务 / 手写任务可能没同步过：每次起跑前把专属会话的权限档对齐到任务档，
        // 这样点进去看到的和这一轮实际用的是同一个值。
        if let Err(e) = crate::threads::set_access(&conn.name, &job.thread_id, job.access) {
            tracing::warn!(error = %format!("{e:#}"), "定时任务专属会话的权限档没同步");
        }

        // 两层票（先全局、再连接）：到点但额度满了就等，等过 ACQUIRE_MAX 还没轮上
        // 就跳过这一轮 —— 定时任务错过了就错过了，硬等只会把下一轮也堵上。
        let slot = match tokio::time::timeout(
            ACQUIRE_MAX,
            status.run_slot(&conn.name, conn.max_concurrent),
        )
        .await
        {
            Ok(s) => s,
            _ => {
                let _ = skip_once(&job.id, "并发已满（全局或本连接），等不到额度");
                continue;
            }
        };

        let run_id = uuid::Uuid::now_v7().to_string();
        // 无人值守：碰到越界要**直接拒**，不能挂 600 秒等人（`approval::ensure_allowed`）。
        status.mark_unattended(&run_id);

        let trigger = Trigger {
            event_type: crate::runner::SCHEDULE_EVENT.to_owned(),
            schedule_id: Some(job.id.clone()),
            task_key: None,
            project_key: None,
            wiki_id: None,
            actor_name: "定时任务".to_owned(),
            summary: job.title.clone(),
        };
        let status2 = status.clone();
        let conn2 = conn.clone();
        // 模型：这条任务自己选的那家 / 那个模型覆盖这一轮的全局 active 两项；
        // 没选 ⇒ 原样用全局，零行为变更。
        let assistant = cfg
            .assistant
            .clone()
            .with_model_override(job.provider.as_deref(), job.model.as_deref());
        // 权限：按这条任务自己配的那一档（2026-10-23 用户：三种自动化都可配）。
        // 碰到要授权的（敏感文件 / 目录外 / 删东西 / 丢改动）由 `approval::ensure_allowed` 直接拒 ——
        // 定时任务没人守着（上面已 `mark_unattended`）。
        // 外部 CLI 那一路管不到（它自己的 flag 说了算），这里只影响内置助手。
        let access = job.access;
        let api_url = cfg.api_url.clone();
        let job2 = job.clone();
        let dir2 = dir.clone();
        let rid = run_id.clone();
        let im2 = im.clone();
        tracing::info!(
            job = %job.id,
            run = %rid,
            provider = ?job.provider,
            model = ?job.model,
            "定时任务到点，起一轮 agent"
        );
        tokio::spawn(async move {
            // 占位凭证持到这一轮结束（Drop 释放）。放在第一行，panic 也不会漏放。
            let _claim = claim;
            // 两层票持到这一轮结束 —— 半路丢掉等于闸白装。
            let _slot = slot;
            crate::runner::run_proactive(
                conn2.clone(),
                &thread_client,
                Some(dir2),
                job2.prompt.clone(),
                Vec::new(),
                Vec::new(),
                None,
                access,
                job2.cloud_access,
                status2.clone(),
                rid.clone(),
                job2.thread_id.clone(),
                assistant,
                api_url,
                Some(trigger),
                // 定时任务不是群机器人会话 —— 不接 IM。
                None,
            )
            .await;
            // 成败从落盘的历史里读 —— `run_proactive` 不返回结果，历史才是事实。
            let (state, summary) = match crate::history::find(&conn2.name, &rid) {
                Ok(Some(rec)) => {
                    let state = rec
                        .status
                        .clone()
                        .unwrap_or_else(|| if rec.ok { "ok".into() } else { "failed".into() });
                    (state, rec.detail.clone())
                }
                _ => ("failed".to_owned(), "执行结束但没找到记录".to_owned()),
            };
            if let Err(e) = mark_run(&job2.id, &state, &rid, &summary) {
                tracing::warn!(job = %job2.id, error = %format!("{e:#}"), "回写定时任务状态失败");
            }
            // 结果回给派活的那个群（界面建的任务没有来源群 ⇒ 这一句直接返回）。
            deliver_to_origin(&im2, &job2, &rid, &state).await;
        });
    }
    Ok(())
}

/// 跑完把结果发回「当初派活的那个群」。
///
/// **不认平台**：只看 `Job.origin` 里那对 `(bot_key, chat_id)`，句柄由
/// `ImState::handle_for` 给 —— 三家走同一个 `PlatformHandle::send_reply`，
/// 截断/渲染的口径也跟群机器人平时回话完全一致。
async fn deliver_to_origin(im: &crate::im::ImState, job: &Job, run_id: &str, status: &str) {
    let Some(origin) = job.origin.as_ref() else {
        return;
    };
    let Some(handle) = im.handle_for(&origin.bot) else {
        // 机器人没起来 / 断线（重启后还没重连）—— 这一轮就发不出去了，留个 warn 好排查。
        tracing::warn!(
            job = %job.id,
            bot = %origin.bot,
            "定时任务跑完要发群，但这个机器人没有在线句柄，这轮不发"
        );
        return;
    };
    // 正文就用这一轮落盘的 `reply`（`finish_run` 那一刻定下来的助手正文）：
    // 思考 / 工具调用一个字都不进群，也不用再回头解析 64KB 原始输出。
    let body = crate::history::find(&job.connection, run_id)
        .ok()
        .flatten()
        .and_then(|rec| rec.reply)
        .map(crate::im::stream::tail_keep)
        .unwrap_or_default();
    let body = if body.trim().is_empty() {
        "这一轮没有产出正文，完整记录在Projecty里这条任务的会话里。".to_owned()
    } else {
        body
    };
    // 三种终态分开说：手动停的既不是成功也不是失败 —— 以前用 `ok` 布尔把 `stopped`
    // 并进「没跑成」，用户自己停的还得在群里看一句红的（2026-10-29 审计）。
    // 卡片配色只有蓝/红两档（`build_reply_card`），停掉仍用红底，但标题说实话。
    let (head, ok) = match status {
        "ok" => (format!("定时任务跑完了 · {}", job.title), true),
        "stopped" => (format!("定时任务被停了 · {}", job.title), false),
        _ => (format!("定时任务没跑成 · {}", job.title), false),
    };
    if let Err(e) = handle.send_reply(&origin.chat_id, &head, &body, ok).await {
        tracing::warn!(
            job = %job.id,
            chat_id = %origin.chat_id,
            error = %format!("{e:#}"),
            "定时任务结果没发出去"
        );
    } else {
        tracing::info!(job = %job.id, chat_id = %origin.chat_id, "定时任务结果已发回群");
    }
}

#[cfg(test)]
// ⚠️ 这些用例按 Asia/Shanghai 编写（`next_after` 以 `DateTime<Local>` 为准）。
//    在别的时区跑 `cargo test` 前先 `TZ=Asia/Shanghai cargo test`，CI 已固定该时区。
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Local> {
        DateTime::parse_from_rfc3339(s)
            .expect("测试时刻")
            .with_timezone(&Local)
    }

    fn daily(hhmm: &str) -> When {
        When {
            kind: Kind::Daily,
            at: hhmm.into(),
            days: vec![],
            day_of_month: 0,
            every_minutes: 0,
        }
    }

    #[test]
    fn daily_rolls_to_tomorrow_once_past_today() {
        let w = daily("09:00");
        // 08:00 ⇒ 今天 09:00
        assert_eq!(
            next_after(&w, false, at("2026-10-22T08:00:00+08:00"))
                .unwrap()
                .to_rfc3339(),
            "2026-10-22T09:00:00+08:00"
        );
        // 10:00 ⇒ 明天 09:00
        assert_eq!(
            next_after(&w, false, at("2026-10-22T10:00:00+08:00"))
                .unwrap()
                .to_rfc3339(),
            "2026-10-23T09:00:00+08:00"
        );
        // 正好 09:00 ⇒ **严格大于**，跳明天
        assert_eq!(
            next_after(&w, false, at("2026-10-22T09:00:00+08:00"))
                .unwrap()
                .to_rfc3339(),
            "2026-10-23T09:00:00+08:00"
        );
    }

    #[test]
    fn weekdays_only_skips_the_weekend() {
        let w = daily("09:00");
        // 2026-10-23 是周五，10:00 之后 ⇒ 下周一 09:00
        assert_eq!(
            next_after(&w, true, at("2026-10-23T10:00:00+08:00"))
                .unwrap()
                .to_rfc3339(),
            "2026-10-26T09:00:00+08:00"
        );
        // 周六不排
        assert_eq!(
            next_after(&w, true, at("2026-10-24T08:00:00+08:00"))
                .unwrap()
                .to_rfc3339(),
            "2026-10-26T09:00:00+08:00"
        );
    }

    #[test]
    fn weekly_picks_the_next_matching_weekday() {
        let w = When {
            kind: Kind::Weekly,
            at: "09:00".into(),
            days: vec![1],
            day_of_month: 0,
            every_minutes: 0,
        };
        // 周四 2026-10-22 ⇒ 下周一 2026-10-26
        assert_eq!(
            next_after(&w, false, at("2026-10-22T12:00:00+08:00"))
                .unwrap()
                .to_rfc3339(),
            "2026-10-26T09:00:00+08:00"
        );
        // 周一早上 08:00 ⇒ 当天 09:00
        assert_eq!(
            next_after(&w, false, at("2026-10-26T08:00:00+08:00"))
                .unwrap()
                .to_rfc3339(),
            "2026-10-26T09:00:00+08:00"
        );
    }

    #[test]
    fn monthly_clamps_to_the_last_day() {
        let w = When {
            kind: Kind::Monthly,
            at: "09:00".into(),
            days: vec![],
            day_of_month: 31,
            every_minutes: 0,
        };
        // 1 月 31 号之后 ⇒ 2 月没有 31 号，取月末
        let next = next_after(&w, false, at("2026-01-31T10:00:00+08:00")).unwrap();
        assert_eq!(
            next.date_naive(),
            NaiveDate::from_ymd_opt(2026, 2, 28).unwrap()
        );
    }

    #[test]
    fn interval_is_a_plain_offset() {
        let w = When {
            kind: Kind::Interval,
            at: String::new(),
            days: vec![],
            day_of_month: 0,
            every_minutes: 30,
        };
        let from = at("2026-10-22T08:00:00+08:00");
        assert_eq!(
            next_after(&w, false, from).unwrap(),
            from + Gap::minutes(30)
        );
    }

    /// `origin` 要能落盘读回来；而且**老文件**（升级前写的，没有这个键）必须照样读得出来
    /// —— 读不出来等于所有定时任务凭空消失。
    #[test]
    fn origin_round_trips_and_old_files_still_load() {
        let conn = format!("t-origin-{}", uuid::Uuid::now_v7().simple());
        let job = create(NewJob {
            title: "群里的活".to_owned(),
            prompt: "p".to_owned(),
            connection: conn,
            workdir: None,
            access: None,
            cloud_access: None,
            provider: None,
            model: None,
            client: None,
            origin: Some(JobOrigin {
                bot: "wecom:bot_a".to_owned(),
                chat_id: "chat_1".to_owned(),
                chat_name: "测试群".to_owned(),
            }),
            when: When {
                kind: Kind::Daily,
                at: "09:00".into(),
                days: vec![],
                day_of_month: 0,
                every_minutes: 0,
            },
            weekdays_only: false,
        })
        .expect("建得出来");

        let back = get(&job.id).expect("落盘了");
        let origin = back.origin.as_ref().expect("读回来还得有");
        assert_eq!(origin.bot, "wecom:bot_a");
        assert_eq!(origin.chat_id, "chat_1");
        assert_eq!(origin.chat_name, "测试群");

        // 老文件：整个 `origin` 键都不在 ⇒ 读成 None，不报错。
        let mut v = serde_json::to_value(&job).expect("序列化");
        v.as_object_mut().expect("是个对象").remove("origin");
        let old: Job = serde_json::from_value(v).expect("老文件必须读得出来");
        assert!(old.origin.is_none());

        // 群名空着就不写进文件（`skip_serializing_if`）—— 界面拿不到就回落会话标题。
        let bare = JobOrigin {
            bot: "b".into(),
            chat_id: "c".into(),
            chat_name: String::new(),
        };
        let text = serde_json::to_string(&bare).expect("序列化");
        assert!(!text.contains("chat_name"), "空群名不该写进文件：{text}");
    }

    /// 定时任务没有受控档：到点没人能点门阀，配置层就先拒掉（docs/36 C7）。
    #[test]
    fn scheduled_job_rejects_guarded_cloud_mode() {
        let err = create(NewJob {
            title: "坏配置".into(),
            prompt: "p".into(),
            connection: format!("t-cloud-{}", uuid::Uuid::now_v7().simple()),
            workdir: None,
            access: None,
            cloud_access: Some(crate::assistant::cloud_access::CloudMode::Guarded),
            provider: None,
            model: None,
            client: None,
            origin: None,
            when: daily("09:00"),
            weekdays_only: false,
        })
        .expect_err("受控档不该建得出来");
        assert!(err.to_string().contains("不支持受控"));
    }

    /// 占位凭证：占住不许再占，**Drop 之后自动放** —— 这条就是「panic / 漏删也不会卡死」的保证。
    #[test]
    fn inflight_guard_releases_on_drop() {
        let s = Status::new(&[]);
        let a = s.begin_job("job-1").expect("第一次该占上");
        assert!(
            s.begin_job("job-1").is_none(),
            "占着的时候不能再占（这就是 skip_once 的判据）"
        );
        assert!(s.begin_job("job-2").is_some(), "不同任务互不影响");
        drop(a);
        assert!(s.begin_job("job-1").is_some(), "Drop 之后必须能重新占");
    }

    /// 连续失败到线 ⇒ 自己停用；中途成功一次就清零（`docs/26` §8）。
    #[test]
    fn three_failures_in_a_row_disable_the_job() {
        // ⚠️ 测试进程共用一份 schedules.json ⇒ 用独立连接名，只断言自己这条。
        let conn = format!("t-streak-{}", uuid::Uuid::now_v7().simple());
        let mk = |title: &str| {
            create(NewJob {
                title: title.to_owned(),
                prompt: "p".to_owned(),
                connection: conn.clone(),
                workdir: None,
                access: None,
                cloud_access: None,
                provider: None,
                model: None,
                client: None,
                origin: None,
                when: When {
                    kind: Kind::Daily,
                    at: "09:00".into(),
                    days: vec![],
                    day_of_month: 0,
                    every_minutes: 0,
                },
                weekdays_only: false,
            })
            .expect("建得出来")
        };

        let job = mk("会连败");
        for i in 1..=FAIL_STREAK_STOP {
            mark_run(&job.id, "failed", "r", "模型 401").expect("回写");
            let j = get(&job.id).expect("还在");
            assert_eq!(j.fail_streak, i, "第 {i} 次的计数不对");
            if i < FAIL_STREAK_STOP {
                assert!(j.enabled, "第 {i} 次失败不该停用（抖动不该一枪打死）");
            }
        }
        let j = get(&job.id).expect("还在");
        assert!(!j.enabled, "连续 {FAIL_STREAK_STOP} 次失败应该停用");
        let why = j
            .last_run
            .as_ref()
            .map(|l| l.summary.clone())
            .unwrap_or_default();
        assert!(why.contains("自动停用"), "停用原因要写进 last_run：{why}");
        assert!(
            !due(Local::now()).iter().any(|x| x.id == job.id),
            "停用后不该再到点"
        );

        // 中途成功一次 ⇒ 计数清零，不会因为「历史上失败过 3 次」被停
        let ok = mk("会自愈");
        mark_run(&ok.id, "failed", "r", "boom").expect("回写");
        mark_run(&ok.id, "failed", "r", "boom").expect("回写");
        mark_run(&ok.id, "ok", "r", "正常结束").expect("回写");
        let j = get(&ok.id).expect("还在");
        assert_eq!(j.fail_streak, 0, "成功一次就该清零");
        assert!(j.enabled, "清零之后不该停用");

        // 手动停（`stopped`）也不算失败：连停三次不累计、不停用 —— 以前只认 `ok`，
        // 用户手动停三次就被判「连续失败 3 次」自动停用（2026-10-29 审计）。
        let stopped = mk("手动停");
        for i in 1..=FAIL_STREAK_STOP {
            mark_run(&stopped.id, "stopped", "r", "用户手动停止").expect("回写");
            let j = get(&stopped.id).expect("还在");
            assert_eq!(j.fail_streak, 0, "第 {i} 次手动停后计数该是 0");
            assert!(j.enabled, "第 {i} 次手动停后任务该还启用着");
        }
    }

    /// 端到端最小链：文件 → `due()` → `tick_once` → 连接不存在 ⇒ 记 `skipped` 并推进时间。
    ///
    /// 真起一轮 agent 要模型和网络，Step 1 的验收靠手跑；这里守住的是「配置不全时
    /// 不会卡在原地、也不会每 30 秒重试」这条。
    #[tokio::test]
    async fn tick_records_a_skip_and_advances_when_the_connection_is_gone() {
        let job = Job {
            id: "t-gone".into(),
            title: "测试任务".into(),
            prompt: "随便干点什么".into(),
            connection: "没有这个连接".into(),
            workdir: None,
            access: Access::default(),
            cloud_access: None,
            thread_id: String::new(),
            when: daily("09:00"),
            weekdays_only: false,
            enabled: true,
            created_at: String::new(),
            next_run_at: Local::now().to_rfc3339(),
            last_run: None,
            fail_streak: 0,
            missed: 0,
            provider: None,
            model: None,
            client: None,
            origin: None,
        };
        // ⚠️ 用 `upsert` 而**不是** `save(&[job])`：测试进程共用一份 schedules.json，
        //    整份覆盖会把并行跑的别的测试刚写的任务一起抹掉（2026-10-22 踩过）。
        upsert(job).expect("写 schedules.json");
        let status = Arc::new(Status::new(&[]));
        // 不存在的配置路径 ⇒ 空配置 ⇒ 找不到连接（正是要测的那条）。
        let cfg = std::env::temp_dir().join("projecty-没有这个配置文件.toml");
        tick_once(&status, &cfg, &Arc::new(crate::im::ImState::default()))
            .await
            .expect("tick 不该整体失败");
        let jobs = load();
        let j = jobs.iter().find(|j| j.id == "t-gone").expect("job 还在");
        let last = j.last_run.as_ref().expect("该记一条 last_run");
        assert_eq!(last.status, "skipped", "{last:?}");
        assert!(last.summary.contains("没有这个连接"), "{}", last.summary);
        let next = DateTime::parse_from_rfc3339(&j.next_run_at).expect("下次时间该是合法 RFC3339");
        assert!(
            next.with_timezone(&Local) > Local::now(),
            "下次时间该往后推：{}",
            j.next_run_at
        );
        assert_eq!(j.missed, 1);
    }

    #[test]
    fn broken_at_yields_none_instead_of_spinning() {
        let w = daily("25:99");
        assert!(next_after(&w, false, at("2026-10-22T08:00:00+08:00")).is_none());
    }
}
