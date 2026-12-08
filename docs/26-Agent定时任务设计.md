# 26 — Agent 定时任务设计

> 文档定位：设计决策 + 接口定义 + 核心数据结构
> 前置阅读：docs/23（Agent 主动执行与本地运行器设计）、docs/24（多 Agent 写并发与一致性治理）

---

## 1. 定位

定时任务是 agentd 的**第三个触发源**（另外两个：手动发消息、后端事件推送），它复用的执行链和"人在工作台发一句话"**完全同一条**。

与"后端 cron + 脚本"的本质区别：

| | 脚本 / cron | Agent 定时任务 |
|---|---|---|
| 调度单位 | 一段代码 | **一段 prompt** |
| 每次执行 | 同一条路径 | 一次完整会话：工具、工作目录、身份、上文 |
| 判断 | 写死的分支 | 当次推理（该不该叫人、归到哪个目录、写多长） |
| 失败 | 抛异常 | 模型/工具/权限都可能失败，**且没人能当场问** |

---

## 2. 数据模型

### 2.1 存储

`crate::projecty_dir()/schedules.json`（跟历史、技能同目录）。

**为什么不进数据库**：定时任务的语义是"这台机器上的助手到点干活"。机器关了它就该停，换台机器不该接着跑。进后端表反而要处理"哪台机器执行""多台重复执行"这些本不该存在的问题。

### 2.2 ScheduleEntry 关键字段

```jsonc
{
  "version": 1,
  "jobs": [
    {
      "id": "01a14b2c-...",                    // uuid v7
      "title": "每周一巡检 demo 项目",
      "prompt": "扫一遍 ~/work/demo 里 TODO 和失败测试...",
      "connection": "我",                      // 单值：一条任务绑一个连接
      "workdir": "/Users/me/work/demo",        // 就是连接的工作目录
      "access": "workdir_write",               // read_only | workdir_write | full_access
      "thread_id": "01a14b2d-...",              // 创建时分配，专属会话，永不复用
      "when": {                                 // 结构化四件套（不是 cron 字符串）
        "kind": "weekly",                       // daily | weekly | monthly | every_minutes
        "days": [1],                            // weekly 用：1-7
        "at": "09:00",                          // daily/weekly/monthly 用
        "every_minutes": null                   // every_minutes 用
      },
      "weekdays_only": true,
      "enabled": true,
      "next_run_at": "2026-10-26T09:00:00+08:00",
      "last_run": { "at": "...", "status": "ok", "summary": "清单已写入 NOTES.md" },
      "fail_streak": 0,
      "missed": 0
    }
  ]
}
```

字段取舍要点：

- **`when` 用结构化四件套而非 cron 字符串**：创建来自人话、展示也要人话，双向可读；`next_after()` 自己算，不引新依赖。
- **`access` 是任务级字段**：无人值守时没有"临时问一句"的机会，创建时定死。
- **`thread_id` 创建时就分配**（`threads::ensure`），不是第一次跑才建——卡片要能点进去看历史。
- **不存 `model` / `provider`**：跟设置里当前模型走，避免钉死在某个模型上。
- **`connection` 是单值**：同一活要在两个身份下跑就建两条任务。

### 2.3 读写接口

```rust
pub fn load() -> Vec<Job>;                    // 读不动 = 空，不报错
pub fn save(jobs: &[Job]) -> Result<()>;      // 原子写（tmp + rename）
pub fn upsert(job: Job) -> Result<Job>;
pub fn remove(id: &str) -> Result<bool>;
pub fn mark_run(id: &str, rec: &RunRecord) -> Result<()>;   // 写 last_run / next_run_at / fail_streak
pub fn due(now: DateTime<Local>) -> Vec<Job>;               // 返回到期的任务
```

落盘**必须原子**：先写 `schedules.json.tmp` 再 `rename`。tick 线程和 UI 请求同时碰，写到一半断电 = 所有定时任务消失。

---

## 3. 调度执行路径

```
tick（30s 一轮）
   │
   ▼
due(now) → 到期的 job 列表
   │
   ▼
同一 job 用内存 HashSet 防重入（上次还在跑就跳过）
   │
   ▼
semaphore_for(conn, max_concurrent).acquire()  ← 排队等，不 409（没人盯着）
   │
   ▼
access 档 → full_access(bool) + 无人值守标记
   │
   ▼
run_proactive(conn, workdir, prompt, [],
              policy = AutoApprove,              ← cron 默认 unattended
              trigger = schedule_run,             ← event_type = "schedule.run"
              thread_id = job.thread_id)          ← 专属会话
   │
   ▼
spawn_run_builtin：快照 → agent loop → 工具
   │
   ▼
finish_run → history.append → schedules::mark_run
   │
   ├── 成功 → 静默（列表可见，不弹窗）
   └── 失败 → fail_streak++；连续失败 3 次 → enabled=false
```

tick 挂在 `main()` 里 spawn **一次**，不进连接生命周期——它每次触发时自己 `Config::load` 一次，按 job 的 `connection` 名字取当下的连接与 assistant 设置。改了配置不用重启 ticker。

---

## 4. 跟"无人值守"的关系

**定时任务默认就是 unattended**：

- 触发方没人盯着（不像工作台有用户眼睛）；
- 权限策略直接走 `PermissionPolicy::AutoApprove`（敏感文件不问，跟事件触发的自动执行一致）；
- 越界访问**直接拒绝、不等待**——手动会话越界可以走 `ensure_allowed` 弹前端问答等 600 秒，无人值守没人点，超时才拒等于白等十分钟还占着并发额度；
- 失败原因必须写进 `RunRecord.detail` 并出现在"上次结果"——用户得知道"它想动目录外的文件被拦了"，不是看到一句笼统的"失败了"。

---

## 5. 跟写门阀（Access）的关系

三档权限，**定时任务默认是 `full_access`**（跟事件触发一致）：

| access | 敏感文件（.env / *.pem） | 工作目录内 | 目录外 |
|---|---|---|---|
| `full_access`（默认） | 读写都不问 | 读写 | **拒绝** |
| `workdir_write` | 拒绝 | 读写 | 拒绝 |
| `read_only` | 拒绝 | **只读** | 拒绝 |

**关键约束**：越界一律拒绝，`full_access` 也不例外。手动会话可以问人，定时任务没人可问。边界 = **这条任务自己的 `workdir`**。

`read_only` 档不靠提示词约束，在工具层：`ToolCtx.access = ReadOnly` 时，`write_file` / `edit_file` / `run_command` 直接返回错误（`ToolCtx::ensure_writable` 在解析完参数、动盘之前就拦）。整个 `run_command` 在 `read_only` 下禁用——"只读"和"能跑任意命令"本来就互斥。

---

## 6. Agent 工具接口

实现在 `agentd/src/assistant/schedule_tools.rs`，跟内置助手那 8 个通用工具并列：

| 工具 | 入参 | 行为 |
|---|---|---|
| `schedule_create` | title, prompt, when, weekdays_only, workdir?, access? | 校验 + 落库（enabled=true）+ **返回人话回执** |
| `schedule_list` | — | 列出标题、下次时间、上次结果 |
| `schedule_update` | id + 要改的字段（含 enabled） | 改时间 / prompt / 停用 / 启用 |
| `schedule_run_now` | id | 把 next_run_at 拨到现在，ticker 下一轮捞到 |
| `schedule_delete` | id | 删 job + 专属会话（threads + history 都清） |

**创建必须回显确认**（工具返回值就是给人看的那句话，agent 必须原样转述）：

```
已创建：「每周一巡检 demo 项目」
节奏：每周一 09:00
下次：2026-10-26 09:00
目录：/Users/me/work/demo
权限：完全访问（敏感文件也不问）
```

关键规则：

- `workdir` 不填 → 用本次会话的工作目录（连接的工作目录）；填了必须是存在的绝对路径。
- `access` 不填 → 默认 `full_access`。
- **无人值守时这组工具一个都不注册**——否则一条定时任务能自己再建一条，越滚越多。

---

## 7. 失败与错过的行为

| 情况 | 行为 |
|---|---|
| 同一 job 上次还在跑 | 跳过这次，`missed++` 并推进时间，不排队 |
| 连接并发满了 | 排队等，最长 10 分钟；超时记 `missed` |
| app 没开 / 机器休眠 | 启动时 `due()` 捞出过期的：距今 < 24h 且 `missed == 0` → **补跑一次**；否则只推进 `next_run_at` + `missed++` |
| 单次失败 | `fail_streak++`，下一次照跑 |
| 连续失败 3 次 | `enabled = false`，原因写进 `last_run.summary` |
| 连接被删 / 改名 | 每次执行都会失败，`fail_streak` 到 3 自动停用 |
| `weekdays_only` | 周六日顺延到下一个工作日；**不做节假日表**（各家内网节假日不同） |

时区：全部按**本机本地时区**（`chrono::Local`）算，`next_run_at` 存 RFC3339 带偏移。用户出差换时区 → 语义仍是"当地 9 点"。

---

## 8. 设计边界

**非目标（明确不做）**：
- 不做后端调度（进 projecty 数据库、跨设备同步）；
- 不做通用编排（DAG、脚本仓库、条件分支）；
- 不自动改项目数据（状态/负责人/工时）——要写就写文件、走 MCP 且必须是人已授权范围内的动作；
- 不接外部 CLI（外部 CLI 没有工具回写、没有会话，v1 只支持内置助手）；
- 不做秒级 / 表达式级 cron——只支持"每天/每周/每月/每 N 分钟 + 时刻"这种人话能双向表达的形状。

**两个硬边界**：
- **不同连接不共享**：任务只在自己绑定的连接下跑——身份、工作目录、会话都属于那个连接。
- **独立于人的会话**：定时任务的会话**不进左栏列表**，只能从卡片进去看。否则每天自动多一条，人的列表被机器刷屏。会话归属从 `schedules.json` 的 `thread_id` 反查过滤（不加 `Thread.schedule_id` 字段，避免改落盘格式）。
