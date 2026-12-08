# 23 — Agent 主动执行与本地运行器设计

> 文档定位：设计决策 + 接口定义 + 核心数据结构 + 扩展点
> 前置阅读：docs/17（Agent 接入与引导层）、docs/19（BYOA 战略与审计口径）

---

## 1. 设计目标

### 1.1 要解决的问题

Projecty 原本是**被动**的：任务分派下来，只有人自己打开界面才知道。BYOA（Bring Your Own Agent）的下一块拼图是**主动**——那台机器上跑着的 agent 应该自己开工。

缺的不是模型能力，而是一条**「叫醒」通道**：

```
后端事件（有人把任务分派给你）
        ↓   ???
你机器上跑着的 agent
```

本设计补的就是中间这段。

### 1.2 Agent Loop 是什么

agent loop 是一个**turn-by-turn** 循环，每次迭代 agent 根据当前上下文决定：要不要调工具、调哪个、调完再推理，直到任务完成或耗尽 turn 数上限。一次完整执行 = 一个 `Run`。

Run 的状态机：

```
Idle ──(触发事件或手动启动)──▶ Running ──(完成/失败/取消)──▶ Done
                                    │
                                    └──(stop_requested)──▶ Cancelled
```

内部循环：

```
for turn in 1..max_turns:
    decision = agent.reason(context)
    if decision.should_stop(): break
    for tool_call in decision.tool_calls:
        result = tool_executor.execute(tool_call)
        context.append(result)
snapshot() → finish_run()
```

关键约束：**每轮 Run 绑定一个独立快照**（撤销点），失败可回滚；**审计贯穿每一次工具调用**（`api_key_id` + `agent_info`）。

---

## 2. 架构总览

```
有人把任务分派给我
   │
   ├─ tasks 服务写一条 assigned 通知
   │        └── notify() 排除操作者本人          ← 防环在这一层
   │
   ▼
agentd 长轮询 GET /api/v1/agent/events            ← 后端事件通道
   │  按身份拉 + since 游标 + 事件去重
   ▼
事件到手 → 拉起 agent 进程                       ← 本地运行器
   │  agentd 决定「什么时候、跑哪个 agent」
   ▼
agent 自己 stdio 接 projecty-mcp → Projecty后端     ← 适配器一行不改
```

**运行器不是 MCP 服务**。它不监听端口、不碰 MCP。agent 进程自己按 stdio 接 `projecty-mcp`，所以职责干净：

- **运行器**：决定什么时候、跑哪个 agent；
- **agent 自己的 MCP 配置**：决定以什么身份操作。

### 2.1 三个入口 API

| 入口 | 触发方 | 代码路径 | RunConfig 特征 |
|------|--------|----------|----------------|
| `run_manual` | 人在工作台发消息 | `runner::run_proactive` | `trigger = manual`，`policy = AskUser`（敏感文件/越界要问） |
| `run_scheduled` | 定时任务 ticker | `schedules::run_ticker` → `run_proactive` | `trigger = schedule`，`policy = AutoApprove`（无人值守） |
| `run_on_event` | 事件通道长轮询 | `runner::run_connection` | `trigger = event`，`policy = AutoApprove`（无人值守） |

三条路径最后汇聚到同一个 `spawn_run_builtin`（内置）或 `spawn_run_acp`（ACP 外包），共享快照、审计、会话管理。

---

## 3. 后端事件通道接口

### 3.1 请求

`GET /api/v1/agent/events`

| 参数 | 说明 |
|------|------|
| `since` | 上次拿到的最后一个事件 id（uuid）。**不传 = 对齐到现在、不回放历史** |
| `wait` | 没有新事件时最多挂多久（秒）。默认 25，上限 55 |

认证：`X-API-Key` → `CurrentUser`——一把 Key 拉到的永远是它自己身份的事件。

这是**长轮询**：没有新事件时请求会挂住，反向代理读超时不能小于 `wait` 上限。

### 3.2 响应

```json
{
  "data": {
    "events": [
      {
        "id": "0199c8f0-...",
        "kind": "assigned",
        "event_type": "task.assigned",
        "recipient_role": "assignee",
        "project_key": "PROJ",
        "task_key": "PROJ-12",
        "actor_name": "小明",
        "summary": "小明 将 PROJ-12「...」分配给你",
        "created_at": "2026-10-10T02:11:03Z"
      }
    ],
    "cursor": "0199c8f0-..."
  },
  "meta": { "request_id": "..." }
}
```

### 3.3 过滤规则（显式白名单）

后端只放行**7 个 kind**：

| kind | 条件 | 语义 |
|------|------|------|
| `mentioned` | 无条件 | 有人指名找你（任务/@你 或 文档/@你） |
| `annotated` | `recipient_role != reporter` | 你写的文档行被批注 |
| `assigned` | `wiki_id IS NULL` 且 `recipient_role != reporter` | 任务分派 |
| `review_requested` | 同上 | 评审请求 |
| `status_changed` | 同上 | 状态流转到"轮到你处理" |
| `unblocked` | 同上 | 阻塞解除，前置任务全清 |
| `parent_ready` | 同上 | 父任务就绪 |

**不进通道**：`commented`（评论是 FYI）、`risk_alert`（用户裁决不给运行器看）、`created`/`deleted`/`updated`/`restored`（不是"轮到你了"）。

判据由 `notifications::service::actionable_condition()` 一处实现，事件通道与通知中心 `actionable_only` 共用。

### 3.4 游标语义

uuid v7 的时间位只到毫秒，**同一毫秒内不保证单调**。所以比较和排序都用 `(created_at, id)` 复合：

- 比较：`(created_at, id) > (cursor.created_at, cursor.id)`
- 排序：`ORDER BY created_at, id`

不传 `since` 时**必须回非空游标**——对齐那一刻造一个"此刻"的 uuid v7 顶上，客户端下一次请求不会重新对齐导致丢事件。

---

## 4. 运行器：agentd

### 4.1 配置

`~/.projecty/agentd.toml`

```toml
api_url = "http://localhost:8080"

[[connection]]
name    = "我的开发机"
api_key = "proj_abc..."
client  = "codex"        # 决定用什么命令拉起

# 可选
# run = "my-agent --key {{task_key}} --say {prompt}"   # 自定义命令
# enabled = false          # 暂停（照收事件、游标推进，但不执行）
# max_concurrent = 1      # 默认 1
# wait_secs = 25          # 默认 25
# on_start = "now"        # now（默认，不补停机事件）或 resume（从上次游标继续）
```

- `[[connection]]` = 一个身份（一把 Key），一条独立长轮询。一台机器可配多个（共享机器/多账号）。
- **没有**「订阅哪些事件」这一项——该不该动手由后端白名单决定。
- 占位符：`{prompt}`（agentd 拼好的整段指令）+ `{{id}}` `{{kind}}` `{{task_key}}` 等（事件单个字段）。
- 命令**不进 shell**：按类 shell 切词后直接 exec argv，shell 元字符不会被解释。

### 4.2 并发与去重

| 行为 | 做法 |
|------|------|
| 去重 | 内存 `Seen`（HashSet，上限 2000，淘汰最老） |
| 并发 | `semaphore_for(conn, max_concurrent)` 信号量；**自动执行与工作台会话共用同一信号量**。拉满时轮询**等**（自然背压，游标不推进 = 事件不丢）；工作台点「开始」则**立刻回 409**（用户盯着屏幕不能干等） |
| 重启 | `on_start = "now"`（默认不补）或 `"resume"`（从 `~/.projecty/agentd-state/<name>.cursor` 继续） |
| 自检 | `agentd --check` 只校验配置，不连后端 |

### 4.3 关键设计决策

**防环在通知层，通道不判**：`notify()` 里 `if *user_id == actor.user_id { continue; }` 已覆盖全部业务动作。运行器通道**不判**"这条是不是 agent 造成的"——别人的 agent 给我派活那条通知，发起者正是另一个 agent，过滤会误杀。

**同一把 Key 只应有一个运行器连着**：否则两台机器同时收到同一事件，同一任务被两个 agent 同时开工、审计一片狼藉。v1 只文档化约束，不做服务端强制挤掉。将来真要支持多机分摊，需升级为**事件认领制**（先到先得）。

**身份一致性靠约定**：`connection.api_key` 只用于拉事件；agent 进程操作时用的是自己 MCP 配置里的 Key。稳版（未做）方案：运行器为每次执行生成临时 MCP 配置写死本次该用的 Key，用 agent 的 `--mcp-config` 参数传入。

**乐观锁与人工/其他 agent 共用**：运行器拉起的 agent 走自己那把 Key 的 MCP 通道，受同一份乐观锁（写前先读、冲突重读）约束。

---

## 5. 子 agent / companion / ACP 外包：三个分支的调度

agentd 支持三种执行后端，分派逻辑在 `runner::route()`：

```rust
pub enum Route {
    Builtin,              // 内置 rig loop（assistant crate）
    Companion,            // 内置 rig loop 但带 companion 模型（思考强度更高）
    Acp { spec: AcpSpec }, // 走 ACP 协议外包给外部 agent（codex/cursor/opencode/qoder/kimi-code）
}
```

分派判据（优先级从高到低）：

1. 会话级 `client` 覆盖（`Thread.client` 存用户选的 agent id）；
2. 触发源特征：定时任务默认走 Builtin；事件触发按用户该连接的默认 client；
3. 如果选的 client 在 `acp_enabled` 配置下且有 `AcpLaunch` 定义 → `Acp`；否则 → `Builtin` 或 `Companion`。

三条分支在 RunCtx 里统一收敛（见 §6），执行后端差异被封装在 `spawn_run_builtin` 和 `spawn_run_acp` 内。

---

## 6. 核心数据结构

### 6.1 RunCtx（运行时上下文）

```rust
pub struct RunCtx {
    pub run_id: String,                    // 本次 Run 的唯一 id
    pub conn_name: String,                 // 归属哪个 connection
    pub thread_id: String,                 // 归属哪个 Thread（会话）
    pub event_type: String,                // "manual.run" / "event.run" / "schedule.run"
    pub trigger: Trigger,                 // 触发详情
    pub workdir: PathBuf,                  // 工作目录
    pub prompt: String,                    // 本次指令
    pub policy: PermissionPolicy,          // AutoApprove / AskUser
    pub max_turns: u32,                    // turn 数上限
    pub snapshot_before: Option<Snapshot>, // 执行前快照（撤销用）
    pub backend: Route,                    // Builtin / Companion / Acp
}

pub struct Trigger {
    pub event_type: String,
    pub event_id: Option<String>,
    pub task_key: Option<String>,
    pub schedule_id: Option<String>,
    pub actor_name: String,
    pub summary: String,
}

pub enum PermissionPolicy {
    AutoApprove,   // 无人值守：全部自动批准
    AskUser,       // 人工会话：前端问答
}
```

### 6.2 RunConfig（连接级配置）

```rust
pub struct RunConfig {
    pub api_url: String,
    pub api_key: String,
    pub client: String,              // 选哪个 agent（assistant / codex / cursor / ...）
    pub enabled: bool,               // 是否启用
    pub max_concurrent: u32,         // 并发上限
    pub wait_secs: u32,              // 长轮询挂起时长
    pub on_start: OnStart,           // Now / Resume
    pub access: Access,              // 无人值守权限档：ReadOnly / WorkdirWrite / FullAccess
}
```

### 6.3 RunRecord（落盘执行记录）

```rust
pub struct RunRecord {
    pub run_id: String,
    pub conn_name: String,
    pub thread_id: String,
    pub event_type: String,
    pub status: RunStatus,           // Ok / Failed / Cancelled
    pub trigger: Trigger,
    pub prompt: String,
    pub full_access: bool,
    pub workdir: PathBuf,
    pub lines: Vec<RunLine>,         // 时间线（文字/思考/工具/压缩）
    pub tool_calls: Vec<ToolCallRecord>,
    pub snapshot_id: Option<String>,
    pub token_count: u64,
    pub cost: f64,
    pub started_at: DateTime<Local>,
    pub finished_at: DateTime<Local>,
    pub detail: String,              // 失败原因摘要或正常结束说明
}
```

### 6.4 会话/线程/历史/快照关系图

```
Connection（身份）
  │
  ├── Thread（会话）
  │     ├── thread_id（唯一）
  │     ├── title
  │     ├── client（选的哪个 agent）
  │     ├── history/*.json（历史轮次，按会话分文件）
  │     ├── acp_session_id（ACP 路 agent 侧会话 id，PTY 路叫 cli_session_id，两套分开）
  │     └── schedule_id（定时任务专属会话才填，不进左栏列表）
  │
  ├── Run（一次执行）
  │     ├── run_id
  │     ├── trigger（manual / event / schedule）
  │     ├── RunRecord（落盘：指令、工具调用、时间线、token、cost、成败）
  │     └── snapshot_before → snapshot_after（快照对，撤销用）
  │
  └── Snapshot（快照）
        ├── workdir 的文件清单 + 哈希
        └── RunRecord.snapshot_id 关联
```

**历史压缩链路**：`history::load_recent(conn, thread_id, 60)` 读最近 60 轮 → `assistant::compaction::prepare` 用量 < 85% 有效输入预算则原文全带上，超了则起跑前压一份主线摘要 + 最近原文尾巴。摘要落在同一会话上，下一轮在它基础上接着折。**定时任务、事件触发、手动会话复用同一条压缩链路**。

---

## 7. 扩展点

| 扩展方向 | 当前约束 | 预留接口 |
|----------|----------|----------|
| 多机事件认领 | 同一 Key 只文档化约束，不强制 | `agent_channel::claim()` 接口已预留 |
| 运行器强制身份一致 | 靠约定 | `AcpLaunch.inject_api_key` 字段预留 |
| 新事件类型 | 后端白名单显式枚举 | `actionable_condition()` 一处追加 |
| 新 agent 类型 | 需定义 `Spec` + 启动命令 +（ACP 路定义 `AcpLaunch`） | `clients.rs::Spec` 扩展点 |
| 会话恢复 | ACP 靠 `session/load`、PTY 靠扫描目录 | `Thread.acp_session_id` 字段预留 |
