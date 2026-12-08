// agentd 后端数据形状 —— 对齐 Rust 侧(agentd/src/{status,threads,stream}.rs)。
// 字段名必须跟 serde 序列化结果逐字一致,改 Rust 结构体这里也要改。

/// 触发这次执行的原始事件(流程图起点)。`status.rs::Trigger`。
export interface Trigger {
  event_type: string;
  schedule_id?: string | null;
  task_key?: string | null;
  project_key?: string | null;
  wiki_id?: string | null;
  actor_name: string;
  summary: string;
}

/// 右栏内置浏览器里「选取元素」抓到的盒子（探针在 `agentd/assets/browser-probe.js`，
/// 字段名两边要一致；探针是纯 JS，没有类型检查兜底）。
/// 放在这里是因为 `RunChip.el` 也要带着它进历史记录。
export interface PickedElement {
  url: string;
  title?: string;
  selector: string;
  short_selector?: string;
  tag?: string;
  id?: string;
  classes?: string[];
  text?: string;
  html?: string;
  attrs?: Record<string, string>;
  rect?: { x: number; y: number; w: number; h: number; vw?: number; vh?: number; dpr?: number; scroll_y?: number };
  ancestors?: string[];
  styles?: Record<string, string>;
  src_hint?: string;
}

/// 页面控制台里的一条报错（探针 `browser-probe.js` 采集，字段名两边一致）。
export interface ConsoleEntry {
  level: string;
  text: string;
  /// 连续同一条合并后的次数（框架里常见一帧刷十几遍）
  count?: number;
  src?: string;
  stack?: string;
}

/// 输入框里的一枚 chip（只给气泡回显，**不喂模型**）。`status.rs::RunChip`。
///
/// 除了 `kind/label/rel`，其它字段都是**悬停预览**要用的：气泡里的 chip 得跟输入框
/// 里那枚看到同一份内容（选中的原文 / 行号 / 页面元素 / 控制台条目…）。
/// 喂给模型的仍是 `prompt` 里展开后的文字，这里纯回显。
export interface RunChip {
  kind: string;
  label: string;
  /// 相对工作目录的路径（file / dir / image / doc）
  rel?: string | null;
  /// 字节数（文件 chip 预览里的「大小」）
  size?: number | null;
  taskKey?: string | null;
  title?: string | null;
  projectKey?: string | null;
  skill?: string | null;
  /// 选中的原文（doc / term）
  text?: string | null;
  /// 文档里的非行号定位（docx「第 7 段」、xlsx「Sheet1 · B3」…）
  at?: string | null;
  /// OfficeCLI 的精确段落路径（pptx `…/shape[@id=10]/paragraph[2]`）。
  /// `at` 只到「第 4 页 · 第 2 段」，这条才是编辑时真能用的坐标。
  anchor?: string | null;
  /// 选区跨段时的末段路径（同段时为空）
  anchorEnd?: string | null;
  /// 选中片段在源文件里的起止行（doc）
  lines?: [number, number] | null;
  /// 选中的页面元素（el）
  el?: PickedElement | null;
  /// 控制台报错（console）
  logs?: ConsoleEntry[] | null;
  /// 知识库文档 UUID（wiki）—— wiki_edit_content 的 wiki_id
  wikiId?: string | null;
}

/// 用户输入框里的原样：文字里的 chip 处是占位符（`[文档 1]`…），
/// `chips` 按类别顺序一一对应。`status.rs::RunDisplay`。
export interface RunDisplay {
  text: string;
  chips?: RunChip[] | null;
}

/// 一次执行(会话里的一轮)。`status.rs::RunRecord`。
export interface RunRecord {
  id: string;
  at: string;
  finished_at?: string | null;
  /// running / ok / failed / stopped;老记录没有(界面按 ok 回推)
  status?: string | null;
  event_type: string;
  task_key?: string | null;
  program: string;
  workdir?: string | null;
  full_access?: boolean;
  ok: boolean;
  detail: string;
  /// 这一轮 AI 说了什么（事件流正文按顺序拼好的一句）。
  /// ⚠️ 原始输出（终端 scrollback / stdout 全文）**不在这条记录里** —— 单独落
  /// `logs/<执行 id>.json`，只在点开那一轮回放时按需走 `/api/runs/output` 取。
  reply?: string | null;
  trigger?: Trigger | null;
  terminal?: boolean;
  /// 这一轮走 ACP 协议（外部 CLI 的 ACP server）：结构化流，界面按消息列表 + 输入框渲染，
  /// 不是终端。跟 `terminal` 互斥。老记录缺省 ⇒ false。
  acp?: boolean;
  /// 内置助手跑的(没有外部命令)
  builtin?: boolean;
  /// 这一轮实际用的模型 id（内置助手才有；外部 CLI / 老记录缺省）。
  model?: string | null;
  /// 用户原话(只有内置会话有)
  prompt?: string | null;
  /// 这一轮附带的文件(相对工作目录，按放置顺序)。
  /// 气泡里据此把裸路径还原成 chip；老记录没有 ⇒ 缺省(退回纯文本)
  attachments?: string[] | null;
  /// 输入框里原样（气泡按它回显）；老记录 / CLI 没有 ⇒ 退回 prompt + attachments
  display?: RunDisplay | null;
  /// 这一轮开始前的工作区快照(撤回靠它)
  snapshot?: string | null;
  /// 属于哪条会话（盘上就按它分文件，后端**必填**）
  thread_id: string;
  /// 这次执行对应外部 CLI 自己的会话 id(opencode 的 ses_… / claude 的 uuid…)。
  /// 有它才能「接着聊」(重开终端挂回那次会话);内置助手/老记录没有
  cli_session_id?: string | null;
  /// 这一轮已被撤回（文件退回 + 对话截掉）。撤回时后端往历史里补一行同 id 的
  /// 「已撤回」占位记录（只带这个标记），时间线据此画 revoked 卡。老记录没有 ⇒ 缺省。
  revoked?: boolean;
  /// 这一轮组装上文时**压缩掉了几轮**（`ContextUsage.dropped` 落盘）。缺省 = 没压缩。
  /// ⚠️ 只当「发生过压缩」的标记用（画一行淡字），数字不展示（2026-10-28 用户）。
  compressed_dropped?: number;
  /// 压出来的那份摘要正文（界面上「上下文已压缩」点开看的就是它）。缺省 = 没有。
  compressed_summary?: string | null;
  /// compressed_summary 的 markdown 渲染结果（HTML），后端读时现渲、不落盘。
  compressed_summary_html?: string | null;
  /// 这一轮**连不上的 MCP server**，一条一句 `名称（命令）：错误原文`（`RunRecord.mcp_errors`）。
  /// 空/缺省 = 都连上了（老记录也没有这个键）；不静默少一套工具（2026-11-04 用户报）。
  mcp_errors?: string[] | null;
  /// 这一轮的过程**没写进会话链**时的原因（`RunRecord.chain_error`）。缺省 = 写进去了。
  /// 后果不是「这一轮失败」，而是**下一轮模型不记得这一段** ⇒ 界面挂一条告警黄条。
  chain_error?: string | null;
  /// 这一轮花掉的 token（一次执行所有模型调用的累计；只有内置助手有）。
  /// 外部 CLI / 老记录没有 ⇒ 缺省，不显示。
  input_tokens?: number | null;
  output_tokens?: number | null;
  /// 上面那笔输入里有多少是**读缓存**（模型商报的；没报 = 缺省）。跟 `input_tokens` 同一口径，
  /// 是其中一部分，不是另加一笔。
  cached_input_tokens?: number | null;
  /// 这一轮**最后一次发出去的那次请求**吃了多少输入 token —— 「上下文有多满」看它，
  /// 不是看累计的 `input_tokens`（一轮调十次模型，累计是十次之和）。
  peak_input_tokens?: number | null;
  /// 这一轮的**步骤清单**（模型自己用 `set_steps` 报的，整张表、按它给的顺序）。
  /// ⚠️ 只有长任务才有：判据写在工具描述里（三步以上才建），所以**绝大多数轮这个是空的**
  /// ⇒ 空 = 中栏右上角那枚「步骤」chip 根本不画，不给没清单的轮留位置。
  /// 它只报进度（`N/M`），不报成败：成败仍看 `status` / `detail`。
  steps?: RunStep[] | null;
  /// 这一轮**执行中**用户插的话（运行中回车走 `/api/runs/steer`，段界注入）。
  /// 空/缺省 = 没插过话。`applied=false`：运行中 = 待生效；已结束 = 未生效。
  steers?: RunSteer[] | null;
}

/// 执行中插话的一条（`RunRecord.steers[]`）。
export interface RunSteer {
  /// 用户插的那句话（原样）
  text: string;
  /// 送达时刻（RFC3339）
  at: string;
  /// 模型听到了没有（段界注入时翻真）
  applied: boolean;
}

/// 清单上的一步（`RunRecord.steps[]`）。
export interface RunStep {
  /// 这一步做什么（模型写的那句话，原样显示）
  text: string;
  /// 三态闭合：`todo` 还没动 / `doing` 正在做 / `done` 做完了（后端归一过，不会有第四种）
  status: string;
}

/// 一轮的**原始输出全文**（`GET /api/runs/output`，盘上 `logs/<执行 id>.json`）。
///
/// 只有一个用处：本机 CLI 那一轮**已经结束**、PTY 不在了 ⇒ 终端没法连 WS，
/// 只能把这 64 KB 的 scrollback 原文（含 ANSI）灌回 xterm 做静态回放。
/// 所以它**不随 `/api/runs` 一起回** —— 每条会话的每次加载都背着它，太贵。
export interface RunOutput {
  stdout?: string | null;
  stderr?: string | null;
}

/// 子代理（`search_agent`）走过的一步（`history::SubStep`，盘上 `logs/<执行 id>-sub.jsonl`）。
export interface SubStep {
  /// 哪一次子代理（一次执行可以派好几个），形如 `sub-3`
  id: string;
  /// 派活时那句话（同一堆步骤每行都带着，标题读它）
  task: string;
  /// text / think / tool / err —— 跟时间线那套种类同名
  kind: string;
  text: string;
}

/// 一个子代理：一次派活的全部步骤（`history::SubRun`，按派活顺序）。
export interface SubRun {
  id: string;
  task: string;
  steps: SubStep[];
}

/// 子代理步骤的逐字增量（`status::SubStepEvent`，走独立的 SSE）。
/// 跟盘上那份同形，多带一个 `run_id` 供订阅端过滤。
export interface SubStepEvent extends SubStep {
  run_id: string;
}

/// AI 输出的一行。`stream.rs::LiveLine`。
export interface LiveLine {
  /// text / think / tool / raw / err / compact / compacting / retrying
  /// （compacting / retrying 是瞬时 loading 信号，只活 SSE、不落盘）
  kind: string;
  text: string;
  /// text/think 的 markdown 渲染结果(HTML);工具/原始/错误行没有
  html?: string | null;
}

/// 「上文」里的一轮:一次执行 + 那一轮的 AI 输出。
export interface ThreadTurn {
  run: RunRecord;
  lines: LiveLine[];
  /// 这一轮 agent 调的工具（含入参/出参/diff）—— 回显可展开。2026-10-21 起后端每轮都带。
  tool_calls?: ToolCallRecord[];
  /// 瀑布图的段（诊断面板「执行详情」）。2026-11-15 起后端每轮都带（跑过的才有）。
  trace?: TraceSpan[];
}

/// 瀑布图的一根条：一次模型调用 / 一段压缩 / 一段重试退避。`status.rs::TraceSpan`。
/// 工具调用不在这里 —— `ToolCallRecord` 自带起止，视图把两份拼成一条时间轴。
export interface TraceSpan {
  /// `model`（等模型 / 生成）/ `compact`（上下文压缩）/ `retry`（失败退避）。
  kind: 'model' | 'compact' | 'retry';
  /// 人话标签（`上下文压缩`、`退避 4s`）；model 段留空。
  label?: string;
  at: string;
  finished_at?: string | null;
  duration_ms?: number | null;
  input_tokens?: number | null;
  output_tokens?: number | null;
  cached_input_tokens?: number | null;
  failed?: boolean;
}

/// 工具调用记录(流程图用)。`status.rs::ToolCallRecord`。
/// ⚠️ 唯一键是 `id`（rig 调用 id），不是 `run_id:step` —— 后端序列化没有那两个字段。
export interface ToolCallRecord {
  id: string;
  name: string;
  hint: string;
  /// 完整参数 JSON（run_command 的整条 command…），hint 截成 60 字看不清，点工具行展开看的就是它
  args?: Record<string, unknown> | null;
  /// 工具结果的短预览，按需展开；老记录没有
  result?: string | null;
  /// None=在跑 / false=成 / true=败
  is_error?: boolean | null;
  /// 败了的话，错误原文（点击工具行展开看的就是它）
  error?: string | null;
  /// 只有 edit_file / write_file 才有
  kind?: string | null;
  /// 成了后由后端抠出的 diff
  diff?: string | null;
  /// 调用发起时刻（RFC3339）。历史会话里插话按它近似落点（`ChatPanel::steerAnchorFromHistory`）。
  at?: string;
  /// 结果回来时刻（RFC3339）；还在跑 / 没等到结果时缺省
  finished_at?: string | null;
  /// 单个工具从发起到结果回来多少毫秒（后端在回标成败时算一次）
  duration_ms?: number | null;
  /// 这一步的工具结果里**带着一张图**（`read_file` 读到图片）。
  /// 图不进记录、只留指针：地址走 `runMediaUrl(连接, 执行 id, 调用 id)`。
  image?: { path: string; mime?: string } | null;
}

/// 这一轮改过的一个文件（`snapshot::stat`）。走工作区快照算的，**不挑来源**：
/// `edit_file` / `write_file`、`run_command` 重定向、脚手架、MCP 工具下载都算。
export interface RunFile {
  /// 相对工作目录的路径（改名拆成「删旧的 + 加新的」两条）
  path: string;
  /// `A` 新增 / `M` 修改 / `D` 删除
  status: string;
  /// 加了 / 删了多少行（二进制是 0/0，看 `binary`）
  add: number;
  del: number;
  binary: boolean;
}

/// 撤回预览（`POST /api/runs/rewind` 带 `preview: true`）—— 确认框里给用户看的那一份。
///
/// 基准跟真正的撤回完全一致（`RunRecord.snapshot` = 那一轮**开始前**的 tree），
/// 所以这份 `diff` 就是撤回会抹掉的全部内容，不是另算一份。
export interface RewindPreview {
  /// 会撤回哪些文件：`A` 撤回时删掉 / `M`、`D` 撤回时还原
  files: RunFile[];
  /// 整段 unified diff（可能被后端截断，末尾会写一句「改动太大」）
  diff: string;
  /// 这一轮及之后会删掉几轮对话
  turns: number;
}

/// 实体变更产物(只有写操作有)。`status.rs::Artifact`。
export interface Artifact {
  id: string;
  at?: string;
  action?: string;
  target_type?: string;
  label?: string;
  human_summary?: string;
  /// 状态流转的「从 / 到」（只有改状态的行才有）
  from_status_name?: string | null;
  to_status_name?: string | null;
  /// 原始载荷：`diff` / `snapshot` / `output_snapshot` / `diff_display` / `risk_flags`…
  detail?: Record<string, unknown>;
  [k: string]: unknown;
}

/// 一次 MCP 工具调用（mcp-adapter 本机上报，start/end 已合并）。`status::ToolEvent`。
export interface ToolEvent {
  id: string;
  /// 发起时间（RFC3339）
  at: string;
  /// 结束时间；空 = 还在跑
  finished_at?: string | null;
  tool: string;
  /// 参数 JSON 预览（可能被截断）
  args?: string | null;
  is_error?: boolean | null;
  result?: string | null;
  error?: string | null;
  duration_ms?: number | null;
  thread_id?: string | null;
}

/// `GET /api/feed` —— 「动态」的数据源：云端变更 + 这一轮的本机工具调用。
export interface FeedResponse {
  items: Artifact[];
  tool_events: ToolEvent[];
  /// 这一轮的起点；空 = 没有轮次记录
  turn_started_at?: string | null;
  /// 这条会话**每一轮**的起点（RFC3339，升序，最多 60 个；老后端没有这个字段）。
  /// 「动态」按轮分栏靠它 —— 只有 `turn_started_at` 画不出往回点的轮次列表。
  turn_marks?: string[];
}

/// 排期变更对项目其他任务 / 里程碑 / 阶段的影响（后端全量算）。
export interface ScheduleImpact {
  task_key: string;
  task_title: string;
  project_key: string;
  old_start_at?: string | null;
  old_due_at?: string | null;
  new_start_at?: string | null;
  new_due_at?: string | null;
  direct_dependents: number;
  downstream_total: number;
  delayed_count: number;
  max_delay_days: number;
  change_days?: number | null;
  affected: Array<{
    task_key: string;
    title: string;
    status_name: string;
    status_category: string;
    depth: number;
    ready_at?: string | null;
    start_at?: string | null;
    due_at?: string | null;
    projected_start_at?: string | null;
    projected_due_at?: string | null;
    delay_days: number;
  }>;
  milestones: Array<{
    id: string;
    name: string;
    due_date: string;
    projected_due_date: string;
    delay_days: number;
    affected_tasks: string[];
  }>;
  periods: Array<{
    id: string;
    name: string;
    end_date: string;
    projected_end_date: string;
    delay_days: number;
    task_keys: string[];
  }>;
  notes: string[];
  ok?: boolean;
  error?: string;
}

/// 一条会话(元信息)。`threads.rs::Thread`。
export interface Thread {
  id: string;
  title: string;
  workdir?: string | null;
  /// 这条会话用哪个客户端跑（起会话时定下的，之后不许改 —— 客户端跟着会话走，
  /// 连接换客户端不影响已在的会话）。空 = 老会话没存过 ⇒ 生效值回落连接默认。
  client?: string | null;
  created_at: string;
  updated_at: string;
  turns: number;
  /// 用户自己改过标题 ⇒ 不再自动重估
  manual: boolean;
  /// 这条会话的外部 CLI 会话 id（`ses_…`）—— 只对「本机 CLI 会话」有意义。
  /// 会话级（整条会话共享同一个），「点进来重开终端」从这里取。空 = 内置助手会话 / 还没认领到。
  cli_session_id?: string | null;
  /// 有**跑完了的轮次**而人还没打开过这条会话 ⇒ 左栏条目右缘一颗橙点。
  /// 盖标点只有一个（后端 `Status::finish_run`，成功 / 失败 / 被停都盖），
  /// 清标点也只有一个（`api.readThread`，打开这条会话时）。
  unread: boolean;
  /// 会话级**思考强度**覆盖（2026-11-16 档位绑会话）。空 = 跟全局
  /// （`[assistant] reasoning_effort`）；有值 = 这条会话钉死这一档。
  effort?: string | null;
  /// 会话级**上下文档位**覆盖（有效输入预算，token）。⚠️ `0` = 「用满」（盖掉全局 /
  /// 模型预算），不是没设过；空 = 跟全局。
  ctx_budget?: number | null;
  /// 会话级**模型覆盖**（`provider` / `model` id，两者成对）。空 = 跟全局。
  model_provider?: string | null;
  model?: string | null;
  /// 会话在 ACP agent（opencode 等）里选的模型 value；空 = 用 agent 默认。
  /// 跟上面的内置助手模型刻意分开（两套体系）。
  acp_model?: string | null;
}

/// 一条群会话（机器人组下的「会话任务」条目，2026-10-23 用户：「机器人做的会话任务作为
/// 条目」）。后端 `list_threads` 把它从主 `items` 里剔出来单独返回，附 `bot`（状态键）
/// 和 `chat_id`（群）—— 左栏按它平铺机器人组，标题用 `title`（首条派活生成、可改），
/// **不是**群名 / 项目名。
export interface ImThreadItem {
  id: string;
  title: string;
  workdir?: string | null;
  updated_at: string;
  /// 状态键（飞书裸 app_id / 企微 `wecom:{bot_id}`）—— 跟 `runView.bot` 同口径。
  bot: string;
  chat_id: string;
  /// 群名 —— 左栏「这是哪个群」显示它。
  ///
  /// 来源优先级：配置里手填的 > 自动发现的（钉钉回调 `conversationTitle`、
  /// 飞书拉群列表）> 空串（此时左栏回落显示 `title`）。
  /// ⚠️ 空串时**不许拿 `chat_id` 顶上**（用户明确要求列表里不出现 chatid）。
  chat_name?: string;
  /// 同 `Thread::unread` —— 群会话和普通会话用同一个判据（见 [`Thread`]）。
  unread: boolean;
}

/// 一条**解绑**了的群会话：磁盘上还留着这条 `im-*` 会话，但当前配置里算不出它属于哪个
/// 机器人 / 哪个群（飞书·企微端把群解散了、机器人删了、换了 app_id / bot_id、`chat_id`
/// 改了、或者连接改了名）。后端 `list_threads` 单独放在 `im_orphans` 里 —— 以前是直接
/// 静默丢掉，用户看不见也就删不掉。
///
/// ⚠️ 没有 `bot` / `chat_id`：正因为算不出来才叫孤儿 ⇒ 只能当普通会话打开（`open(id)`）。
export interface ImOrphanItem {
  id: string;
  title: string;
  workdir?: string | null;
  updated_at: string;
  /// 同 `Thread::unread` —— 群会话和普通会话用同一个判据（见 [`Thread`]）。
  unread: boolean;
}

/// 一次执行的详情。`ui.rs::get_run` → `status.rs::RunDetail`(flatten RunRecord)。
export interface RunDetail extends RunRecord {
  artifacts: Artifact[];
  artifacts_truncated: boolean;
  tool_calls?: ToolCallRecord[];
  /// 瀑布图的段（诊断面板「执行详情」）：模型调用 / 压缩 / 重试。空 = 没记过（老记录 / 外部 CLI）。
  trace?: TraceSpan[];
  lines: LiveLine[];  lines_truncated: boolean;
  lines_version: number;
  approvals: ApprovalInfo[];
  background: BackgroundTask[];
  web_urls?: string[];
  idle_secs?: number | null;
  /// 这条会话之前的每一轮(最后一轮是它自己);空 = 没带上文
  thread?: ThreadTurn[];
  context?: ContextUsage | null;
  /// 会话级上下文摘要(`Thread.compaction`,模型实际读的那份真源)。不属于任何一轮,
  /// 撤回某一轮不会让它消失(除非摘要点那批轮被撤)。右上角「会话信息」chip 读它。
  /// 只在带 `?thread=1` 那一拍给。
  context_summary?: SessionSummary | null;
}

/** 会话级上下文摘要(后端 `status::SessionSummary`)。 */
export interface SessionSummary {
  /// 摘要正文(六段 + 最近一条请求原样复述)。
  summary: string;
  /// `summary` 的 markdown 渲染结果(后端现渲,不落盘)——按 md-body 画。
  summary_html: string;
  /// 折进摘要的最后一轮 run id(只作判断用,不展示)。
  through_run: string;
  /// 压的时刻(ISO8601)。
  at: string;
}

/** `ask_user` 的一个选项：一行标签 + 一行可选说明。
 *  2026-10-26 用户：「选项需要描述，title 层级不需要 desc」—— 描述挂在选项上。 */
export interface AskOption {
  /// 按钮上那行字（模型保证 ≤10 字）
  label: string;
  /// 按钮下面那行小字：选完会怎样 / 为什么推荐它（可空）
  desc?: string;
}

/** 云端写门阀「查看」里的一行：中文字段名 + 人话值。 */
export interface CloudWritePreviewField {
  label: string;
  value: unknown;
  /// 换成人话之前的原值（UUID / ISO 时间），悬停可查，不改变实际提交的参数。
  raw?: string;
  /// 后端标记的富文本字段（wiki 正文 / 评论 / 任务描述）：值是不截断的 Markdown，
  /// 前端按统一渲染内核出 HTML；没有这个标记的一律纯文本。
  markdown?: boolean;
}

/** 批量云端写清单里的一项（拆需求批量落库时用）。 */
export interface CloudWritePreviewItem {
  local_id?: string;
  title?: string;
  assignee?: string;
  depends_on?: number;
}

/** 云端写门阀展开的变更预览。
 *  内置助手与外部 MCP companion 都走后端同一条人话管线，产出同一形状：
 *  字段中文标签 + 人话值，原值留 `raw` 悬停可查。界面只渲染，不解析原始参数。 */
export interface CloudWritePreview {
  operation: string;
  tool?: string;
  fields?: CloudWritePreviewField[];
  items?: CloudWritePreviewItem[];
}

/** 待确认 / 待回答的一件事（`run_detail.approvals` 的元素）。 */
export interface ApprovalInfo {
  id: string;
  /// `read_sensitive` / `write_sensitive` / `run_command` / `outside_workdir` /
  /// `write_skill` / `schedule_privileged` / `ask_user`（字面量的出处在 Rust 侧 `assistant::approval`）；
  /// 另有 `acp_permission`（ACP 工具授权）/ `acp_elicitation`（ACP 原生表单问答）——
  /// 两者都带 options ⇒ 跟 `ask_user` 一样渲染成选项卡，前端不按 kind 分支。
  kind: string;
  /// 对象：命令原文 / 文件相对路径（「不再问」按它认）
  key: string;
  /// 给人看的一句话（**标题**：问什么 / 要动哪个文件）。
  summary: string;
  /// **非空 = 这是 `ask_user` 的「问答题」**：渲染成选项卡（summary = 标题，这些是可点的选项），
  /// 不是「允许/拒绝」确认框。答题走 `/api/ask/resolve`，不走 approvals/resolve 的 bool。
  options?: AskOption[];
  /// **有值 = 这是一张拆需求计划卡**：浮层里渲染拆解图让人改成员 / 依赖，
  /// 确认后先落库再 resolve，工具才放行给模型。载荷 = {connection, result:{project_key, plan, validated, url}}。
  plan?: Record<string, unknown> | null;
  /// **有值 = 这道题挂着一份要人看的文档**（先立方案范式的方案全文）：渲染成可点的一行，
  /// 点了在右栏工作区打开。存的是模型给的路径原文，归一成相对工作目录在前端做。
  doc?: string | null;
  /// **有值 = 云端写门阀可展开的变更预览**：中文操作名 + 参数表 +（批量时的）任务清单。
  /// 点卡片说明条上的「查看」在浮层里展开，不会跳走。
  preview?: CloudWritePreview | null;
  /// RFC3339
  at: string;
}

/// 全局「等你答」队列里的一条（`status.rs::PendingAsk`）= [`ApprovalInfo`] + 它挂在哪一轮。
///
/// ⚠️ 为什么要单独一份形状：`RunDetail.approvals` 只带**当前选中的那一轮**，而「在等人答」
/// 是全进程的事 —— 用户在看别的会话时，卡住的那一条必须也看得见、也答得掉
/// （2026-10-26 用户：「在钉钉群里安排了任务，一直没回复，打开Projecty才发现原来在等授权」）。
/// 答复本身只认 `id`（`/api/approvals/resolve`），下面几个字段是**跳过去**才需要的。
export interface PendingAsk extends ApprovalInfo {
  /// 哪条连接 —— 跳过去要先切连接
  connection: string;
  run_id: string;
  /// 这一轮所在的会话；空 = 还没落成会话（新会话的第一轮），那就只答不跳
  thread_id?: string | null;
  /// 那一轮在干什么（用户原话的开头）—— 浮层要看得出「是哪件事在等你」
  session: string;
}

/// 助手 `browser_probe`（读）/ `browser_act`（动）让右侧浏览器干的一件事（`status.rs::BrowserCmd`）。
///
/// ⚠️ 这不是「待用户确认」的东西 —— 它不需要点同意，界面是**执行器**：
/// 按 `url` 认领自己那个 tab，让页面里的探针做完，再把结果原文投回 `/api/browser/resolve`。
export interface BrowserCmd {
  id: string;
  /// 读：`inspect`（按选择器取元素档案）/ `list`（选择器命中什么）/ `console`（页面报错）；
  /// 动：`click` / `fill` / `press` / `scroll`
  action: 'inspect' | 'list' | 'console' | 'click' | 'fill' | 'press' | 'scroll' | string;
  /// CSS 选择器；`console` 与「不给选择器的 `press`（敲在当前聚焦的元素上）」时为空串
  selector: string;
  /// 动作要写进去的东西：`fill` = 文本，`press` = 按键名；其余动作与所有读动作是空串
  value: string;
  /// 要在哪一页上取 —— 跟浏览器 tab 的地址对得上才有人执行
  url: string;
  /// RFC3339
  at: string;
}

/// 站内通知一条。agentd 只做代理（用连接的 API Key 转 `/api/v1/notifications`），
/// 自己不存一份 ⇒ 字段口径跟网页端 `frontend` 一致。
export interface NotificationItem {
  id: string;
  /// assigned / commented / mentioned / status_changed / risk_alert / doc_changed …
  type: string;
  summary?: string | null;
  actor_name?: string | null;
  task_key?: string | null;
  project_key?: string | null;
  wiki_id?: string | null;
  log_id?: string | null;
  created_at: string;
  /// 有值 = 已读
  read_at?: string | null;
}

/// 通知列表响应。⚠️ 后端挂了不报 HTTP 错，回 `{ok:false,error}` —— 铃铛照常显示、badge 归零。
export interface NotificationPage {
  ok?: boolean;
  error?: string;
  data?: {
    items: NotificationItem[];
    total?: number;
    unread_count?: number;
  };
}

/// `GET /api/notifications/unread-count` —— 铃铛上那个红点数。
/// ⚠️ 跟列表的响应**不是同一个 shape**：这里是 `{data:{count}}`，列表是 `{data:{items,total}}`。
export interface NotificationCount {
  ok?: boolean;
  error?: string;
  data?: { count: number };
}

/// `GET /api/assistant/model` —— 现在真正会用的那个模型 + 它能不能读图片。
export interface AssistantModel {
  model: string;
  provider: string;
  /// 用户在探测弹窗里手动勾的（`vision_models`），false = 不能读图
  can_read_images: boolean;
  /// 一把 key 都没配 ⇒ false（界面据此显示「还没配模型」，不显示 gpt）
  has_key: boolean;
  /// 思考强度这个模型认不认、认哪几档。各家字段名和取值都不一样，能认的档位由
  /// 后端按 provider + 模型查表给（见 `assistant::effort::support`）。
  reasoning?: {
    /// `false` = 这个模型根本没有思考能力 ⇒ 整个开关都不摆
    supported: boolean;
    /// 能选的档位（`off` / `low` / `medium` / `high` / `max` 的子集，含 `off` 表示
    /// 关得掉思考）。顺序即展示顺序。
    levels: string[];
  };
}

/// `GET /api/assistant/models` —— 跨 provider 并集的可选名单。
export interface AssistantModels {
  ok: boolean;
  models?: {
    provider: string;
    id: string;
    can_read_images: boolean;
    /// 确定的上下文窗口（token）；`null` = 表里查不到 ⇒ 界面别摆数字，让用户去设置里填。
    context_window: number | null;
    /// 确定的最大输出（token）；`null` = 查不到。⚠️ 跟 `context_window` **不是一个数**：
    /// 一个是「模型上下文窗口」，一个是「一次回复最多出多少」。
    max_output_tokens: number | null;
    /// `false` = 这家一个模型都没测过，这份是用户勾选的名单（还没验证能用）
    verified?: boolean;
  }[];
  /// 个别 provider 拉失败（别家照样列）：`[{provider, error}]`
  errors?: { provider: string; error: string }[];
  active_provider?: string | null;
  active_model?: string | null;
}

/// `GET /api/assistant/providers` —— 内置助手认得的 provider 注册表。
export interface AssistantProviders {
  ok: boolean;
  providers?: {
    id: string;
    label: string;
    default_host: string;
    default_model: string;
    anthropic_style: boolean;
  }[];
}

/// `GET /api/skills` —— 输入框 `/` 面板 / 技能中心的技能条目。
/// 顺序就是后端 `skills::scan` 的顺序（内置 → 用户级 → 项目级）。
export interface SkillInfo {
  /// 稳定主键：磁盘目录名 / 内置 key。写操作只认 `tier + id`（不传路径）。
  id: string;
  name: string;
  /// 界面标题：正文第一个一级标题。内置技能的 `name` 是英文调用键
  /// （`progress-review`），显示的是中文标题（「进度复盘」）。
  title: string;
  description: string;
  tier: 'builtin' | 'user' | 'project';
  /// 只给模型自动读（`unattended` 这类）⇒ 输入框 `/` 面板不列，技能中心照常显示。
  internal?: boolean;
  /// 用户在技能中心拨的开关。`false` = 不进系统提示、`read_skill` 拒读、`/` 面板不列。
  /// 缺省 = 老后端没这个字段 ⇒ 按启用处理。
  enabled?: boolean;
  /// 主文件路径（内置没有）。
  path?: string | null;
}

/// 技能包里的一个文件（相对技能目录，`/` 分隔）。
export interface SkillFile {
  path: string;
  size: number;
}

/// `GET /api/skills/detail` —— 技能中心右侧详情。
export interface SkillDetail {
  skill: SkillInfo;
  /// 完整 SKILL.md 原文（只读预览用）。
  body: string;
  /// 渲染好的正文：后端剥掉了 frontmatter 和重复的一级标题（原始 HTML 已在后端丢弃）。
  html: string;
  /// 包内文件清单（`SKILL.md` 在前）。只有一个文件时不显示文件条。
  files: SkillFile[];
  /// 磁盘副本盖住了同名内置技能 ⇒ 可以「还原内置」（删掉副本）。
  shadowed_builtin: boolean;
}

/// `GET /api/skills/file` —— 只读预览技能包里的一个文本文件。
export interface SkillFileResp {
  path: string;
  text: string;
  /// `.md` 的渲染结果；别的文本是 `null`（前端用 `<pre>` 原样显示）。
  html: string | null;
}

/// 助手 `run_command` 起的常驻进程（dev server 之类）。`background.rs::TaskInfo`。
export interface BackgroundTask {
  id: string;
  command: string;
  pid: number;
  /// RFC3339
  started_at: string;
  running: boolean;
  exit_code?: number | null;
  /// `true` = 真终端（PTY）方式起的 ⇒ 右栏能接上去接管；`false` = 前台超时转后台的管道。
  pty: boolean;
  /// `true` = 命令**已经退出**、只剩它留下的进程 ⇒ 没有输出可看、没有终端可接，
  /// 那一行点不开 tab，唯一的操作是「停止」（按进程组整组收）。
  leftover: boolean;
  /// 留下的进程都有谁（`["Google Chrome ×9", "chrome_crashpad_handler"]`）。
  /// 只有 `leftover` 那一类非空；⚠️ 别用「空不空」判断类别 —— 停了以后名单就清空了。
  procs: string[];
  /// 最近一段输出（stdout+stderr 合在一起）
  tail: string;
}

/// `GET /api/background/log?id=` 的返回。只给**管道**任务做只读回退；PTY 任务走
/// `/api/background/ws` 接真终端。
export interface BackgroundLog {
  ok: boolean;
  command?: string;
  running?: boolean;
  exit_code?: number | null;
  tail?: string;
  error?: string;
}

export interface ContextUsage {
  /// 最近一次**真的发出去的那次请求**吃了多少 token —— 模型提供方报的数。
  /// `null` = 这条会话还没有报回来的用量（新会话 / 外部 CLI / 端点不报）。
  /// ⚠️ 界面只许展示 `number`；没有数就说「没数」，别自己估（2026-11-02 用户定的唯一事实源）。
  used: number | null;
  /// 后端 `assistant::ContextUsage` 序列化出来叫 `max`（窗口 token 数）。
  /// ⚠️ 曾误写成 `window`（9042902 起）⇒ `ctx.window` 恒 undefined、进度条恒 0%。
  max: number;
  compressed?: boolean;
  dropped?: number;
  /// 压缩线在窗口的百分之几（后端 `compaction::THRESHOLD_PCT`）。进度条在那一格画刻度。
  /// ⚠️ 别在前端写死 90：判据只有一个事实源，抄一份就会跟真阈值错开。
  threshold_pct?: number;
  /// **原始**窗口（`model_contexts`，预算盖顶之前）。档位滑块按它算 50% / 25%，
  /// 按预算算就是「50% 的 50%」。后端 2026-11-15 起给；老载荷没有 ⇒ 兜到 `max`。
  window?: number;
  [k: string]: unknown;
}

/// 会话列表一页。`status.rs::RunPage`。
export interface RunPage {
  items: RunRecord[];
  /// 下一页游标;undefined = 到底了
  next_before?: string;
}

/// `/api/status` 快照。`status.rs::Snapshot`。
/// （定义在后面「并发额度」那一组 —— 它现在带着 `slots` / `host`，跟那两个结构放一起读。）
export interface ConnectionStatus {
  name: string;
  online: boolean;
  last_poll_at?: string | null;
  last_error?: string | null;
  runs: RunBrief[];
}

/// `/api/status` 里的**瘦记录**（`status.rs::SnapshotRun`）。
///
/// ⚠️ 这不是完整的 `RunRecord`：运行面板只要「谁在跑、跑到哪了」，高频轮询不该背着
/// 工具入参 / diff / 几百 KB 正文。要完整记录走 `/api/runs`。
export interface RunBrief {
  id: string;
  at: string;
  finished_at?: string | null;
  status?: string | null;
  ok: boolean;
  event_type: string;
  thread_id: string;
  program: string;
  builtin: boolean;
  prompt?: string | null;
  detail: string;
  /// 截断过的正文（运行面板不展示；完整正文走 `/api/runs`）
  reply?: string | null;
}

/// 一条连接的并发额度占用。`status.rs::SlotUsage`。
export interface SlotUsage {
  name: string;
  /// 真在跑的执行数（不是「发了几张票」—— 换闸那一刻两者会不一致）
  used: number;
  /// 在这条连接的闸前**排队**的执行数（已经决定要跑、还没拿到额度）
  waiting: number;
  limit: number;
}

/// 并发额度的占用快照。`status.rs::Slots`。
///
/// `used` 和 `waiting` 说的是两件事，别合成一个数：
/// `used === limit` 只是「满了」，`waiting > 0` 才是「后面还压着 N 个」——
/// 后者才是用户「点了没反应」的答案。
export interface Slots {
  global_used: number;
  /// 在全局闸前排队的执行数
  global_waiting: number;
  global_limit: number;
  /// 这个上限是按本机规格推的（配置里 `global_max_concurrent = 0`）。
  /// ⚠️ 它不会低于单条连接配的 `max_concurrent`，所以别在前端重算。
  global_auto: boolean;
  connections: SlotUsage[];
}

/// 本机资源。`hostinfo::HostStats`。采不到时整个字段缺失。
export interface HostStats {
  cpu_cores: number;
  /// 1 分钟平均负载；Windows 那条慢路径拿不到时缺省
  load1?: number | null;
  mem_total: number;
  mem_available: number;
  sampled_at: string;
  limit_auto: boolean;
  global_limit: number;
}

/// `GET /api/status` 的响应。`status.rs::Snapshot`。
export interface Snapshot {
  connections: ConnectionStatus[];
  slots: Slots;
  host?: HostStats | null;
  projecty_version: string;
  server_version?: string | null;
  min_projecty_version?: string | null;
  force_update?: boolean | null;
  needs_update?: boolean | null;
}

/// 最近一次工作区搜索的成本。`files::SearchStat`。
export interface SearchStat {
  at: string;
  q: string;
  files: number;
  lines: number;
  scanned: number;
  scanned_bytes: number;
  elapsed_ms: number;
  truncated: boolean;
  cancelled: boolean;
}

/// 内嵌终端开销（累计值；面板用两拍差值算吞吐）。`pty::PtyStats`。
export interface PtyStats {
  sessions: number;
  watchers: number;
  scrollback_bytes: number;
  bytes_out: number;
  chunks_out: number;
  /// 累计被迫全量重同步的次数（刷屏 / 页面卡顿时会涨）
  lagged: number;
}

/// 诊断面板里的一轮。`status.rs::DiagRun`。
export interface DiagRun {
  id: string;
  conn: string;
  thread_id: string;
  /// 面板上的短标题（用户原话 / 状态描述第一行）
  title: string;
  at: string;
  finished_at?: string | null;
  status: string;
  elapsed_ms: number;
  builtin: boolean;
  program: string;
  input_tokens?: number | null;
  output_tokens?: number | null;
  peak_input_tokens?: number | null;
  tool_count: number;
  running_tools: number;
  slowest_tool_ms?: number | null;
  /// model / tool / retry / compact（真实阶段），没有阶段记录时回落到估算
  phase: string;
  /// 进入当前阶段多久了（毫秒）
  phase_ms?: number | null;
  pid?: number | null;
  rss?: number | null;
}

/// 一次工具调用的耗时。`status.rs::DiagTool`。
export interface DiagTool {
  run_id: string;
  conn: string;
  name: string;
  at: string;
  ms: number;
  is_error?: boolean | null;
  running: boolean;
}

/// 一个工具的耗时画像（按工具聚合的分位数）。`status.rs::DiagToolStat`。
/// 慢 = 比自己（P50）慢：排序按 P95 ÷ P50，越靠前越「忽快忽慢」。
export interface DiagToolStat {
  name: string;
  /// 进样本的已完成调用次数（含失败的）。
  count: number;
  failures: number;
  /// 中位数（毫秒）—— 这个工具的正常水平。
  p50: number;
  /// P95（毫秒）—— 慢的那一撮。
  p95: number;
  max: number;
  /// 这批样本的耗时合计（毫秒）——「等你」那行显示总量用。
  total_ms: number;
  /// 等用户的工具（`ask_user`）：时长是人在思考，不算工具慢，单独列。
  human_wait: boolean;
}

/// `GET /api/diagnostics` 的响应。`status.rs::Diagnostics`。
export interface Diagnostics {
  at: string;
  pid: number;
  uptime_secs: number;
  self_rss?: number | null;
  host?: HostStats | null;
  slots: Slots;
  runs: DiagRun[];
  running_tools: DiagTool[];
  tool_stats: DiagToolStat[];
  search?: SearchStat | null;
  pty: PtyStats;
}

/// SSE 推送。`status.rs::LiveEvent`(首帧是 `{t:"snapshot", v, lines, truncated}`)。
export interface LiveEvent {
  run_id: string;
  v: number;
  n: number;
  append: boolean;
  k: string;
  t: string;
  h?: string | null;
  /// **帧泵标记**（`stream.ts` 的 pump，只存在于前端，后端从不发）：这条增量是
  /// 一段连续 append 帧合并出来的，`t` 已是累计拼接、`v`/`n`/`h` 取链尾。
  /// 合并保证链内无丢失（单条 SSE 有序），所以版本号允许跳过「正好 +1」。
  merged?: boolean;
}

export interface LiveSnapshot {
  t: 'snapshot';
  v: number;
  lines: LiveLine[];
  truncated: boolean;
}

/// **终帧**：这一轮说完了，`lines` 是终态正文的整份快照（`status.rs::LiveEvent::end`）。
///
/// 有了它，「说没说完」不再靠事后拉一次详情去猜（比字数 / 覆盖回退）——收到就是
/// 到此为止，整份覆盖、收流即可；收不到才说明这条流没走完。
export interface LiveEnd {
  t: 'end';
  v: number;
  lines: LiveLine[];
  truncated: boolean;
}

export type StreamEvent = LiveEvent | LiveSnapshot | LiveEnd;

/// ⚠️ 别只比 `t`：增量帧的 `t` 是**正文原文**，模型恰好说出 "snapshot" / "end"
/// 就会被认成控制帧。控制帧的特征是「带 `lines` 数组」，增量帧永远没有。
export function isSnapshot(e: StreamEvent): e is LiveSnapshot {
  return (e as LiveSnapshot).t === 'snapshot' && Array.isArray((e as LiveSnapshot).lines);
}

export function isEnd(e: StreamEvent): e is LiveEnd {
  return (e as LiveEnd).t === 'end' && Array.isArray((e as LiveEnd).lines);
}

/// 普通**增量**帧（带 `run_id` / `k` / `append`）。控制帧（快照 / 终帧）都不是。
/// 判「这是不是一条工具行」用它，别用 `!isSnapshot(...)` —— 终帧也没 `k`。
export function isDelta(e: StreamEvent): e is LiveEvent {
  return typeof (e as LiveEvent).k === 'string' && typeof (e as LiveEvent).run_id === 'string';
}

/// 一次执行的「状态」——`status` 字段 + `ok` 回推,对齐 Rust `RunRecord::state`。
///
/// ⚠️ **`idle` 必须单列**：交互式 CLI（claude/opencode…）答完停在输入框等你接着聊时，
///    后端 `set_run_idle` 把 `status` 翻成 `"idle"`（进程没杀、PTY 还连着）。把它压成
///    `failed`/`ok` 都错 —— 2026-10-22 用户报「本机 CLI 会话点开后终端一片空白」就是
///    它被当成 `failed` ⇒ 连不上 WS、又走了静态回放。
export function runState(r: RunRecord): 'running' | 'idle' | 'ok' | 'failed' | 'stopped' | 'interrupted' {
  if (r.status === 'running') return 'running';
  if (r.status === 'idle') return 'idle';
  if (r.status === 'failed') return 'failed';
  if (r.status === 'stopped') return 'stopped';
  // 应用退出 / agentd 重启时还没跑完的轮次：正文已经节流落盘，
  // 但等待中的授权 / 选项卡挂在一次性通道上，进程一退就失效了（2026-11-24）。
  if (r.status === 'interrupted') return 'interrupted';
  if (r.status === 'ok') return 'ok';
  return r.ok ? 'ok' : 'failed';
}

/// 高危变更审批单（L2 审批闸）。`backend::pending_change::PendingChangeView`。
export interface PendingChange {
  id: string;
  task_id: string;
  task_key: string;
  task_title: string;
  project_id: string;
  project_key: string;
  requester_id: string;
  requester_name: string;
  /// 命中的高危字段中文标签（如 ["负责人", "截止日期"]）
  risk_fields: string[];
  /// 可读的 diff 明细（旧值 → 新值）
  items: DiffDisplayItem[];
  status: string; // pending / approved / rejected / expired / superseded / cancelled
  resolution_note?: string | null;
  resolver_name?: string | null;
  resolved_at?: string | null;
  expires_at: string;
  created_at: string;
}

/// 变更回执的一个字段。`backend::audit::DiffDisplayItem`。
export interface DiffDisplayItem {
  label: string;
  value: string; // 通常是 "旧值 → 新值"
}
