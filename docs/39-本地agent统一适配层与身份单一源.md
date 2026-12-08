# 39 · 本地 agent 统一适配层与身份单一源

> 2026-11-25 新增。解决「多连接多线程下，各 agent 的 API Key 来源不唯一」以及
> 「各家 agent 的工具名 / 事件形状差异散落四处」两个架构问题。

## 一、起因：codex 的 401 不是 key 过期

现象：Cursor 跑同一连接一切正常，换 Codex 后所有Projecty工具返回
`401 API Key 无效或已失效`。

排查结论：两者用的是**同一个连接、同一把 key、同一个 cwd**，不是 key 失效。
真正原因在 vendor 的 `@agentclientprotocol/codex-acp` adapter：它默认开启
「同名 MCP server 去重」，发现 Codex 本地配置里已有 `projecty`，就把
`session/new` 动态注入的那条**过滤掉**，沿用本地旧 key（早已失效）。

根因不是某个 adapter 的开关，而是**身份来源不唯一**：

- 一条来源：各家客户端的本地配置文件（`~/.codex/config.toml`、`~/.cursor/mcp.json`…）
  里写死的 `PROJECTY_API_KEY` —— 全局一份。
- 另一条来源：每轮 `session/new.mcpServers` 由当前 run 的 connection 动态注入 —— 每轮一份。

Projecty Agent是**多连接、多线程**的：同一时刻可以有好几条 codex / cursor 在跑，
各自属于不同连接、持不同 key。全局那一份配置无论写谁，其他线程读到都是串号。

## 二、治理原则：身份单一源

**身份只有一个来源：当前这一轮的连接。** 配置文件从此不承载任何身份信息。

1. `clients::configure()` 不再写 `PROJECTY_API_URL` / `PROJECTY_API_KEY`，
   也不写 MCP server 条目 —— 只保留 Cursor 的工具白名单（`permissions.allow`，
   那是"允许调哪些工具"，与连接无关）。
2. `clients::plan()` 不再产生含 key 的片段；`configured` 判据从
   "配置文件里有没有 projecty 条目"改为"程序探测到即可接入"。
3. 唯一的身份注入入口是 `runner::projecty_mcp_servers(api_url, api_key, ingest)`，
   key 永远取自当前 run 的 `connection`。
4. codex 的 `DISABLE_MCP_CONFIG_FILTERING=true` 退化为**纯防御**：即使有人手动
   加回同名 MCP 条目，动态注入仍然生效。该开关收在 Codex 的 adapter 实现里。
5. 历史遗留的本地静态条目：`~/.codex/config.toml`、`~/.cursor/mcp.json`、
   `~/.config/opencode/opencode.{json,jsonc}` 中的 `projecty` 段已清理（保留其他配置），
   清理前逐文件备份为 `*.bak-dynamic-inject-*`。

## 三、AgentAdapter：把差异收进一处

过去同一家 agent 的差异散在四个文件：`clients.rs`（启动模板 / 配置）、
`codex_acp.rs`（codex 的 adapter 启动）、`acp.rs`（事件解码 / 工具名）、
`runner.rs`（注入）。新增一家要改四处，漏一处就显示异常。

现在统一到 `agentd/src/agent_adapter.rs` 的一个 trait：

| 方法 | 职责 |
|---|---|
| `launch()` | 启动命令 `argv` + 环境变量（codex 的 adapter 形态在这里） |
| `tool_call_shape()` | 工具名 / server / 参数从哪取（`Direct` / `Wrapped` / `Deferred`） |
| `id()` | `clients.rs` 里的客户端 id |

`ToolCallShape` 是**枚举**，编译期穷尽，不再靠 `["toolName", "tool"]` 这类
字符串数组猜字段（猜错会把建任务的参数 `name` 当成工具名）。

- `AcpConnection` 按 client id 从注册表取策略，`decode_update` 面对策略解码，
  不再认 agent 名字。
- `runner` 的启动路径也走 `adapter.launch()`，不再有
  `if program == "codex-acp"` 的硬分支。

**新增本地 agent = 实现一份 `AgentAdapter` + 在 `REGISTRY` 加一行。** 身份注入、
工具名归一、事件解码、前置门阀自动受用，不需要逐处打补丁。

## 四、工具名 canonical form

线上只有一种工具名格式：

```
mcp__<server>__<tool>
```

所有 agent 的 `decode()` 都产出这一种，内置助手也用同一口径。前端
`ui-app/src/lib/toolLabels.ts` 的 `toolBaseName()` 以它为唯一规范剥前缀查中文表。

- 后端 `canonical_tool_name(server, tool)` 是唯一构造函数；覆盖测试钉住
  所有注册 adapter 对Projecty工具的输出都是 canonical。
- 前端保留对历史落盘格式（`mcp.projecty.*` / `projecty: me` / `projecty_*`）的
  剥壳能力 —— 那是为了回显改造前已落盘的对话，不是新的线上格式。

## 五、效果

- 多连接并发的 codex / cursor 各自拿到自己连接的 key，不可能串号。
- 新增 agent 只在注册表加一行，不再四处散改。
- 工具名、思考块、正文行对所有 agent 走同一套显示口径。
- 本地配置文件不再有身份信息，换连接 / 换账号不需要改任何客户端配置。

## 六、验证

- `agent_adapter` 6/6、`acp` 28/28、`clients` 41/41、前端 63/63。
- `svelte-check` 0 error；`cargo build -p projecty-agentd` 通过。
- 全量 `cargo test` 剩 5 项历史遗留失败（background / pty / reaper / 2 项 status
  落盘时序），与本次改动无关。
