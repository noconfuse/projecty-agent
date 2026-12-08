# Projecty Agent — 设计文档索引

这个目录只放 agentd 运行时的核心设计决策。网站端（Projecty 项目管理服务）的设计文档在 [projecty-website](https://github.com/noconfuse/projecty) 仓库。

## 文档清单

### Agent 运行时

- **23 · Agent 主动执行与本地运行器设计** — rig loop 状态机、RunCtx/RunConfig 数据结构、内置 loop / ACP 外包 / 子 agent 三条执行分支的调度关系。运行时的骨架。
- **26 · Agent 定时任务设计** — cron / once / interval 三类定时器、调度触发路径、定时任务默认只读档与写门阀的关系。
- **32 · ACP 协议接入与终端下线设计** — Codex ACP 接入、AgentAdapter 适配层、内置 loop 与 ACP 外包的分派逻辑。

### 治理与策略

- **36 · 云端写操作权限门阀设计** — 三档总闸（只读 / 审批 / 放开）、会话级例外、`capped_mcp_tool` 里的执行前门阀、高风险动作处置。
- **38 · 前置策略钩子与能力对齐** — 外部 MCP 客户端（非 Projecty connector）没有写门阀的差异，以及怎么挂前置钩子补齐。
- **39 · 本地 agent 统一适配层与身份单一源** — AgentIdentity 结构、mcp_env 注入规则、各客户端 API Key 来源归一。

### 内部文档（不在开源树）

以下文档在 `projecty-agent-internal/` 仓库：29（助手端搜索）、35（拆需求可视化）、40（能力评测）、41（开源剥离审计）、所有 plans/、所有已迁出的商业相关文档。

删除的：00–17、19、21、22、24、25（网站端设计，见 projecty-website 仓库）；manual/（客户接入手册）；28（im-session 重构计划）。
