# 32 — ACP 协议接入与终端下线设计

> 文档定位：设计决策 + 适配层接口定义 + 核心数据结构 + 扩展点
> 前置阅读：docs/23（Agent 主动执行与本地运行器设计，事件通道与 rig loop 现状）

---

## 1. ACP 是什么、为什么做

### 1.1 要解决的问题

agentd 拉起外部 agent 之前绑了三件事：

| 层 | 现状 | 维护成本 |
|---|---|---|
| 进程启动 | 8 家 CLI 各有命令模板（`claude -p ... --output-format stream-json`、`codex exec --json`...） | 加一家 CLI = 写一套命令 |
| 会话协议 | 8 家各自的 JSONL 事件形状，`stream.rs` 用 1433 行「认形状，不认程序名」嗅探后归一 | 加一家 = 改解析表 |
| 人工接管 | `portable-pty` 起真终端跑各家 TUI，前端 xterm.js 经 WebSocket 接管 | 加一家 = 适配 TUI 行为 |

### 1.2 目标

**用 ACP（Agent Client Protocol）替换层 ① 和 ②，并彻底下线层 ③（终端）。**

替换后：
- 外部 agent 统一以「ACP Server」身份被 agentd 拉起，agentd 只讲**一种协议**；
- `stream.rs` 的形状嗅探退化成「ACP 通知 → LiveLine」的一张直映射表；
- `pty.rs`、xterm.js、`/api/term/*`、`TermPanel.svelte` 全部删除，**Projecty Agent 里不再有「终端」这个概念**；
- 人在 Projecty 自己的界面里看流、批准工具、回答问题、看计划、叫停——不跳进黑框 TUI。

### 1.3 ACP 与 rig loop 互补关系

- **ACP** 是 agent ↔ client 的会话协议（对标 LSP 之于编辑器）。agentd 实现的是 **ACP Client**，外部 CLI 是 **ACP Agent**。
- **rig loop** 是 agentd 内置的 agent 执行引擎（assistant crate），直接在同一进程里跑模型推理 + 工具调用，没有子进程开销。
- 两者**互补，不互斥**：用户选内置助手 → rig loop（无 ACP）；用户选外部 agent → ACP 外包。分派由 `runner::route()` 按会话级 `client` 字段决定（见 §5）。

**ACP 不替代 MCP**：ACP 管 agent ↔ client（会话、流、权限），MCP 管 agent ↔ Projecty 业务对象（任务、文档）。`projecty-mcp` 一行不改，两边正交。

---

## 2. ACP 协议核心要点

基于 `agentclientprotocol.com/protocol/v1`，JSON-RPC 2.0，本地走 **stdio 上的 NDJSON**（一行一个 JSON 帧）。

### 2.1 一轮 turn 的时序

```
Client → Agent:  session/prompt          ← 长请求，整个 turn 期间 in-flight
Agent  → Client: session/update  × N     ← 增量片段/工具/计划/用量（通知，无 id）
Agent  → Client: session/request_permission  ← 反向请求，Client 必须回 outcome
Client → Agent: （权限应答）
Agent  → Client: session/prompt result { stopReason }
```

关键约束：

1. **流式是一等公民**。`session/update` 在 `session/prompt` 尚未返回时持续推送，不是等生成完一次性给。
2. **chunk 是增量 delta**，靠可选 `messageId` 分组：同 id 拼接，换 id 新起一条。
3. **工具调用结构化**：`tool_call`（新建）→ `tool_call_update`（`in_progress` / `completed` / `failed`）。
4. **这一轮跑完的判据是 `session/prompt` 的响应**，stopReason ∈ `end_turn` / `max_tokens` / `max_turn_requests` / `refusal` / `cancelled`。

### 2.2 读写必须分离（否则死锁）

stdio 是**一条**连接，但同时跑两个方向。如果代码实现成「发出 `session/prompt` 后同步阻塞等响应」，agent 中途发来的 `session/request_permission` 就没人处理——agent 等我们批准，我们等它响应，双方卡死。

**正确做法**：两个独立 tokio task——
- writer task：只从 `mpsc` 取帧写 stdin；
- reader task：一直读 stdout，按 `id` 分派。

---

## 3. 当前支持的客户端（6 家）

| id | Agent 类型 | ACP 路径 | 启动命令 | 备注 |
|---|---|---|---|---|
| `assistant` | **内置 rig loop** | 不走 ACP | — | `assistant crate`，同进程执行，无外部依赖 |
| `codex` | ACP 外包 | `@agentclientprotocol/codex-acp`（vendor 2.8.0） | adapter 自动探测本机 codex 或 `CODEX_PATH` | 官方 adapter |
| `cursor` | ACP 外包 | 原生 ACP | `cursor-agent --acp` | Cursor 官方原生 |
| `opencode` | ACP 外包 | 原生 ACP | `opencode acp` | 官方原生 |
| `kimi-code` | ACP 外包 | 原生 ACP | `kimi acp` | 官方原生 |
| `qoder` | ACP 外包 | 原生 ACP | `qodercn --acp`（仅国内版） | 阿里原生，非第三方桥 |

**已下线**：`pi`（pi 0.83 根本不支持 MCP）、`qwen-code`（市场份额太小，为私有字段写脆弱兼容投入产出不划算）、`claude-code` / `workbuddy-cli`（平台不集成）、`glm`（用户改走智谱官方 ZCode，ZCode 无原生 ACP 入口）。这些**从 `clients.rs::SPECS` 整段删除**，不再是"界面隐藏但表里留着"。

---

## 4. AgentAdapter 适配层设计（acp.rs）

新增模块 `agentd/src/acp.rs`——**一条 ACP 连接的 JSON-RPC 帧循环**。进程由上层用 `spawn::tok_cmd` 起，stdio 交给 `AcpConnection`。

### 4.1 核心结构

```rust
pub struct AcpSession {
    pub session_id: String,
    pub caps: AgentCapabilities,
}

pub struct AgentCapabilities {
    pub load_session: bool,           // 能否 session/load 恢复会话
    pub session_notices: bool,        // 能否发 notice 通知
    pub elicitation: bool,            // 能否 elicitation/create 结构化问答
    pub mcp: McpCapabilities,         // 支持的 MCP 传输：stdio / sse / streamable_http
}

pub enum PermissionPolicy {
    AutoApprove,   // 无人值守：自动批准全部
    AskUser,       // 人工会话：转成前端问答
}
```

### 4.2 AcpConnection 核心 API

```rust
// 启动 reader / writer 两个 task，内部握完手
pub async fn start(spec: &AcpSpec, cwd: Option<&Path>) -> Result<Self>;

// 协商 version=1 + 空 capabilities（我们不主动声明 fs/* 等能力）
pub async fn initialize(&self) -> Result<InitializeResult>;

// 建新会话（首轮）或恢复（后续轮，传已有 session_id）
pub async fn session_new(&self, cwd: Option<&Path>) -> Result<String>;
pub async fn session_load(&self, session_id: &str) -> Result<()>;

// 一轮完整执行：发 prompt、持续收 update、到 stopReason 返回
// UpdateSink trait 把 ACP 通知转成两条输出：Step（给 LiveLine 时间线）+ ToolCallRecord 更新
pub async fn prompt(
    &self,
    session_id: &str,
    blocks: Vec<ContentBlock>,
    sink: &mut dyn UpdateSink,
) -> Result<StopReason>;

// 停止：对所有 pending permission 回 cancelled + 发 session/cancel
pub async fn cancel(&self, session_id: &str) -> Result<()>;
```

### 4.3 UpdateSink 映射表（ACP → 时间线）

这是 `stream.rs` 形状嗅探的**完整替代**——一行一张直映射：

| ACP `sessionUpdate` | `LiveLine.kind` | 处理 |
|---|---|---|
| `agent_message_chunk` | `text` | 首块 `Step::Push`，同 `messageId` 后续 `Step::Append` |
| `agent_thought_chunk` | `think` | 同上 |
| `tool_call` | `tool` | 新建 `ToolCallRecord` |
| `tool_call_update` | `tool` | 按 `toolCallId` 填 result / is_error / finished_at |
| `plan` | `think` | agent 执行计划（一期归到 think） |
| `compaction_update` / `compaction_summary_chunk` | `compact` | 压缩阶段横栏 |
| `notice` | `text` | 用户可见提示 |
| `usage_update` | 不进时间线 | 写 Run 的 token / cost 统计 |
| `current_mode_update` / `config_option_update` | 不进时间线 | 更新会话状态 |
| `available_commands_update` | 不进时间线 | 喂给前端命令入口 |

### 4.4 实施决定：手写 JSON-RPC，不引 SDK

原方案写的是加 `agent-client-protocol` crate，但最终决定**手写帧循环**，三条理由：

1. 项目在 MCP 上已定「手写不引 SDK」，Cargo.toml 标注「不引入新 crate」保离线构建；
2. SDK 传输层会自己起子进程，绕过 `spawn::tok_cmd`，触发 `every_spawn_goes_through_this_module` 测试（Windows 闪窗铁律）；
3. 伪代码本身就是手写帧循环，SDK 的 connection 层用不上。

---

## 5. 内置 rig loop vs ACP 外包的分派逻辑

### 5.1 分派入口：`runner::route()`

```rust
pub enum Route {
    Builtin,              // 内置 rig loop（assistant crate）
    Companion,            // 内置 rig loop + companion 模型
    Acp { spec: AcpSpec }, // ACP 外包
}

pub enum Launch {
    Acp {
        argv: Vec<String>,
        cwd: Option<PathBuf>,
        policy: PermissionPolicy,
        prompt: String,  // ACP 指令走 session/prompt，不进 argv
    },
}
```

分派判据（优先级从高到低）：

1. **会话级 `Thread.client` 覆盖**——用户选了哪个 agent，就走哪条路；
2. 如果选的 client 在 `clients.rs::SPECS` 里且有 `AcpLaunch` 定义 → `Acp`；
3. 否则 → `Builtin` 或 `Companion`。

### 5.2 Thread（会话）字段扩展

ACP 路需要的字段**独立于 PTY 路**（两套协议、两套坑，不混）：

```rust
pub struct Thread {
    // 原有字段...
    pub client: String,                        // "assistant" / "codex" / ...
    pub schedule_id: Option<String>,           // 定时任务专属会话才填
    // ACP 专属
    pub acp_session_id: Option<String>,        // agent 侧会话 id（session/new 返回）
    pub acp_model: Option<String>,             // 会话钉过的模型
    pub acp_effort_id: Option<String>,         // 思考档 configId（agent 报来的真实 id）
    pub acp_effort_value: Option<String>,      // 思考档当前值
    pub acp_overrides: HashMap<String, String>, // 其余所有 configOption（mode / collaboration_mode...）
}
```

### 5.3 会话恢复

- `session/new` 返回的 `sessionId` 存进 `Thread.acp_session_id`；
- 下次同 thread 执行 → `session/load(id)` 恢复，agent 自己记上下文，不再重复喂历史；
- agent 不支持 `loadSession`（看 `capabilities`）→ 退 `session/new`；
- `session/load` 失败（会话过期/被清）→ 退 `session/new` 并记一条红字"这轮 agent 不记得上文"，不静默。

这样 `cli_sessions.rs`（扫各家会话目录认领 id 的 PTY 老路）整块可以删。

---

## 6. Codex ACP 接入手头的关键决定

1. **启动用 vendor 的 adapter**（`@agentclientprotocol/codex-acp` 2.8.0），不是裸 `codex --acp`——adapter 负责自动探测本机 codex（藏在 `~/.codex/`，不在 PATH 里）或读 `CODEX_PATH`。
2. **Codex 自带 4 档 configOption**：`model`（3 个）+ `reasoning_effort`（5 档思考强度）+ `mode`（4 档权限：read-only / workspace-write / auto-review / full-access）+ `collaboration_mode`（default / plan）。**全都要保留**——`mode` 是文件/网络访问权限档（不是会话模式），按内置助手 `PermChip` 摆到输入框加号右侧；`reasoning_effort` 贴在模型浮层底部做滑轨；`collaboration_mode` 是独立胶囊。
3. **动态注入 MCP**：在 `session/new.mcpServers` 里带 `projecty` MCP server（env 数组：`PROJECTY_API_URL` / `PROJECTY_API_KEY`），不污染用户本地配置。
4. **提示词 / 技能不共享**：PREAMBLE、技能清单、处境说明不进 ACP agent 的 system prompt——给了 Projecty 的工具箱，没给 Projecty 的说明书。

---

## 7. 权限与问答

ACP 把权限从"各家 CLI 的私有配置"收敛成一个统一决策点：

| 触发源 | policy | 行为 |
|---|---|---|
| 手动会话 | `AskUser` | `session/request_permission` → 转前端 `ApprovalBar` 问答 → 用户点批准/拒绝 → 回 outcome |
| 事件触发 / 定时任务 | `AutoApprove` | 全部自动批准 |

`session/cancel` 时必须对所有 pending 的 permission 请求回 `cancelled`（协议要求，否则 agent 会一直等）。

**权限档在会话级可切**（ACP v1 `configOption` 通用机制）：`session/new` 响应里 agent 报自己有哪些可选档 → Projecty 透传给前端 → 用户点选 → `session/set_config_option` 生效。各家档的 id 和选项值**各不相同**，Projecty 只做中文标签翻译（从 agent 原文逐档照译，不自己解读），不硬编码 agent 特有的档。

---

## 8. 关键设计决策汇总

| 决策 | 为什么 |
|---|---|
| 终端下线，ACP 接管 | 8 家各一套 PTY/TUI 适配维护成本不可持续 |
| 不引 ACP Rust SDK | 手写帧循环更可控，满足"不引新 crate"离线构建约束，且 SDK 会自己起进程绕开 spawn 统一出口 |
| ACP 会话 id 独立于 PTY cli_session_id | 两套协议、两套坑，混着容易在会话恢复时串号 |
| 会话恢复优先 session/load，agent 不支持则降级 session/new | 避免"每轮起新进程 + 靠我们拼历史"的做法（agent 那边堆一堆会话、且失忆） |
| 权限档按 agent 报的渲染，不硬编码 | 各家 configOption id 和值不同，Projecty 做通用的中文标签层即可 |
| MCP 动态注入（session/new.mcpServers）优先于写配置文件 | 不污染用户本地环境，也不依赖 agent 配置解析能力 |
| 手动会话 AskUser 答不上来时回 rejected，不编造内容 | AutoApprove 策略没人可问时也一样——绝不瞎编 |

---

## 9. 扩展点

| 扩展方向 | 当前约束 | 预留接口 |
|---|---|---|
| 新增 ACP 客户端 | 原生支持的只需加 `Spec` + `AcpLaunch`；adapter 型需能力探针 | `clients.rs::Spec { acp: Option<AcpLaunch> }` |
| 新增权限策略 | 只有 AutoApprove / AskUser | `PermissionPolicy` 枚举可扩展 |
| 会话模式切换 | 各家 configOption id/值不统一 | `Thread.acp_overrides: HashMap<String, String>` 通用 Map |
| 终端回滚 | ACP 路已无 PTY | `Launch::Acp` 是唯一活跃变体，旧 `Pipe`/`Pty` 分支可删除 |
