// agentd 后端 API 客户端。
// token 机制(方案 A,跟旧 page.html 同一招):
//   agentd 后端启动时生成随机 token,`GET /` 响应时把 HTML 里的 `__TOKEN__` 占位
//   替换成真 token。前端从 `window.__PROJECTY_TOKEN__` 读,调 `/api/*` 时带
//   `X-Projecty-Token` 头。
//
// dev 模式(vite):没有后端替换,`window.__PROJECTY_TOKEN__` 是 undefined,
// 走 `import.meta.env.VITE_PROJECTY_TOKEN` 环境变量(`.env.local` 里写一行)。

declare global {
  interface Window {
    __PROJECTY_TOKEN__?: string;
  }
}

/// 云端写权限（docs/36）—— 跟本地 Access 正交的一套。
/// 三档总闸 + 门阀上记下的工具名例外；实体 × 动作配置表已撤销。
export type CloudMode = 'read_only' | 'guarded' | 'open';
export interface CloudAccessConfig {
  mode: CloudMode;
  allowed_tools?: string[];
}

import type {
  RunDetail,
  RunFile,
  RunOutput,
  SubRun,
  SubStepEvent,
  RunPage,
  RunRecord,
  RunDisplay,
  RewindPreview,
  Snapshot,
  Diagnostics,
  Thread,
  ImThreadItem,
  ImOrphanItem,
  Artifact,
  FeedResponse,
  PendingChange,
  ScheduleImpact,
  NotificationItem,
  NotificationPage,
  NotificationCount,
  BackgroundLog,
  AssistantModel,
  AssistantModels,
  AssistantProviders,
  SkillInfo,
  SkillDetail,
  SkillFileResp,
  BrowserCmd,
  PendingAsk,
  LiveLine
} from './types';
function readToken(): string {
  // 生产:后端替换 index.html 里的 `window.__PROJECTY_TOKEN__ = "__TOKEN__"` 那行
  // ⚠️ dev 模式(app.html 原样由 vite 发出去)那一行仍是占位符 `__TOKEN__`,不能当 token 用 ——
  //    以前这里只判真假,占位符把后面的 env 分支整个挡住,dev 下每个 /api 都 401。
  const injected = typeof window !== 'undefined' ? window.__PROJECTY_TOKEN__ : '';
  if (injected && injected !== '__TOKEN__') return injected;
  // dev:vite 环境变量(.env.local 里 `VITE_PROJECTY_TOKEN=...`)
  if (import.meta.env.VITE_PROJECTY_TOKEN) return import.meta.env.VITE_PROJECTY_TOKEN;
  return '';
}

const TOKEN = readToken();

export function getToken() {
  return TOKEN;
}

/// HTTP 错误的形状。`message` = 后端返回的人话（**不带** `409 Conflict: ` 这种前缀 ——
/// 状态码是开发者信息，拼进 message 只会让用户面对的每条错误都啰嗦一截）；
/// `status` 留给需要按码分支的调用方。
export class ApiError extends Error {
  status: number;
  constructor(status: number, statusText: string, body: string) {
    super(body.trim() || `${status} ${statusText}`);
    this.name = 'ApiError';
    this.status = status;
  }
}

async function req<T>(path: string, init?: RequestInit): Promise<T> {
  const res = await fetch(path, {
    ...init,
    headers: {
      'X-Projecty-Token': TOKEN,
      'Content-Type': 'application/json',
      ...(init?.headers ?? {})
    }
  });
  if (!res.ok) {
    const text = await res.text().catch(() => '');
    throw new ApiError(res.status, res.statusText, text.slice(0, 200));
  }
  return (await res.json()) as T;
}

// ── 类型(对齐 agentd/src/config.rs / clients.rs / ui.rs 的响应) ──

export interface Connection {
  name: string;
  api_key: string;
  api_url?: string | null;
  max_concurrent: number;
  wait_secs: number;
  on_start: 'now' | 'resume';
  /// 这条连接要不要**无人值守**（事件来了自动执行）。`false` = 手动模式，只提醒。
  enabled: boolean;
  workdir?: string | null;
  /// 这条连接**无人值守的承接会话**（`Thread.id`）：事件来了就进这条会话跑。
  /// 客户端 / 工作目录 / 上文全从会话上读 —— 所以这里没有「无人值守专用客户端」。
  /// 空 = 还没选（无人值守开着也不跑，面板上会提示重选）。
  unattended_thread?: string | null;
  /// 无人值守能主动干哪些活（界面上的勾选清单）。缺省 = 后端默认（只勾待办 + @我）。
  unattended_scope?: UnattendedScope;
}

/// 记忆开关（`[assistant.memory]`）：会话记忆按会话分，连接记忆跨会话共用。
export interface MemorySettings {
  session_enabled: boolean;
  connection_enabled: boolean;
}

export interface AssistantSettings {
  /// 每个 provider 一把 key（+ 可选 host 覆盖）。key 是 provider id。
  keys: Record<string, ProviderKey>;
  /// 当前激活的 provider（`keys` 里的一个 key）。留空 = 第一套已配的。
  active_provider?: string | null;
  /// 当前激活的模型名。留空 = 该 provider 探测到的第一个。
  active_model?: string | null;
  /// 模型上下文窗口（token）。留空 = 后端按模型表估。
  context_window?: number | null;
  /// 思考强度：`off` / `low` / `medium` / `high` / `max`。留空 = **不发这个参数**，
  /// 走厂家默认（DeepSeek / GLM / Kimi 这几家默认就是开着的）。
  reasoning_effort?: string | null;
  /// 记忆开关。老配置里没有这一段，打开设置时会补默认值。
  memory?: MemorySettings | null;
  /// 内置助手额外连的 MCP server（Projecty自己那条由后端注入，不用配）
  mcp_servers?: McpServerSettings[];
  /// 联网：搜索后端 + 读网页（见 `WebSettings`）。老配置里没有这一段。
  web?: WebSettings | null;
  /// **生图**的全局配置（`generate_image` 工具）—— 跟对话 provider 解耦，
  /// 跟会话无关（会话切换大脑不换手）。`models` 空 = 工具不注册。
  image_gen?: ImageGenSettings | null;
  /// **生视频**的全局配置（`generate_video` / `check_video` 工具）—— 形状同 `image_gen`。
  video_gen?: VideoGenSettings | null;
}

/// 生成类端点（生图 / 生视频）的全局配置段 —— 两类形状完全一致。
/// key / host **段内自填**，不复用对话 provider 的配置（2026-11-16 拍板：两边各自独立）。
/// 生图段（`[assistant.image_gen]`）。
export interface ImageGenSettings {
  /// 工具开关（技能·工具页）。关 = 工具不注册，配置原样保留。
  enabled?: boolean;
  /// API 协议族：openai（缺省）/ dashscope / minimax / siliconflow / ark（按工具支持面选）。
  protocol?: string;
  /// 独立的 key（不复用对话 provider 的）。
  api_key?: string | null;
  /// 独立的 host —— openai / siliconflow / ark 带版本段（…/v1、…/api/v3）；dashscope / minimax 填站点根。
  host?: string | null;
  /// 模型名单（手输为主 —— 探测端点不报类型）。空 = 工具不注册。
  models?: string[];
  /// 「测试」实测能用的名单，工具选模型优先吃这份。
  verified_models?: string[];
}

/// 生视频段（`[assistant.video_gen]`）—— 与生图段同形。
export type VideoGenSettings = ImageGenSettings;

/// 联网（`[assistant.web]`）。
///
/// `search_enabled` 是独立总开关；`search` 为空 = 免费模式，不是关闭搜索。
/// 用户配置的服务优先，失败后走免费通道。`fetch.enabled` 同理管 `web_fetch`。
export interface WebSettings {
  search_enabled?: boolean;
  search?: SearchSettings | null;
  /// 后端**总会写**这一段（`#[serde(default)]`，没有 skip）⇒ 这里不当可选，
  /// 省得模板里到处 `?.`。设置弹窗打开时也会补一份默认。
  fetch: FetchSettings;
}

/// 一个搜索后端。`kind` = `tavily` / `bocha` / `custom`。
///
/// `custom` 是**通用的自定义请求入口**：请求方式 / 参数名 / 鉴权头 / 结果路径 /
/// 三个字段名全可配，用户自己有一个搜索服务就能直接接进来。
export interface SearchSettings {
  kind: string;
  /// `tavily` / `bocha` 用。`custom` 走 `auth_header` + `auth_value`。
  /// ⚠️ 前端一律当 `string`（`PasswordInput` 要 `bind:value`）—— 打开设置时把 null 补成空串。
  api_key?: string;
  /// 请求地址。`custom` 必填；其它档留空 = 该家官方地址。
  base_url?: string | null;
  /// `get`（搜索词拼在 query）/ `post`（body 里 `{query_param: 词}`）。留空 = get。
  method?: string | null;
  /// 搜索词用哪个参数名。留空 = `q`。
  query_param?: string | null;
  /// 鉴权请求头名（`Authorization` / `X-Api-Key` …）。留空 = 不加鉴权头。
  auth_header?: string | null;
  /// 鉴权请求头的值（原样发，不自动加 `Bearer ` 前缀）。同 `api_key`，前端当 `string`。
  auth_value?: string;
  /// 结果数组在响应 JSON 里的位置，点分路径。留空 = `results`。
  results_path?: string | null;
  /// 标题字段名（点分也认）。留空 = `title`。
  title_field?: string | null;
  /// 地址字段名。留空 = `url`。
  url_field?: string | null;
  /// 摘要字段名。留空 = `snippet`。
  snippet_field?: string | null;
}

/// 读网页（`web_fetch`）。
export interface FetchSettings {
  /// 关掉 ⇒ 后端不注册 `web_fetch`。
  enabled: boolean;
  /// 读取方式：`direct` / `jina` / `custom`。
  /// ⚠️ **不从 `reader_url` 反推** —— 选「自定义」时地址允许先空着，
  /// 反推会把空地址判成「直连」，下拉自己跳回去。留空 = 老配置，按地址推断。
  mode?: string | null;
  /// `custom` 的 Reader 地址（Jina 用内置地址，不用填）。
  reader_url?: string | null;
  /// Reader 的 key（可选，走 `Authorization: Bearer`）。同 `api_key`，前端当 `string`。
  reader_key?: string;
}

/// 一个 provider 的接入凭证。
export interface ProviderKey {
  api_key: string;
  /// Base URL 覆盖（自建网关）。**版本号写在地址里**（OpenAI 系带 /v1）；
  /// 留空 = 该 provider 官方默认（官方默认也都带版本段）。
  host?: string | null;
  /// 用户**想用**的模型名单（手输的 ID + 从模型列表勾选的，2026-10-22 起手输为主：
  /// 网关「别名模型」如 ark-code-latest 探测不到，只能手填）。空 = 还没配过。
  models?: string[];
  /// 「测试」按钮实测**能用**的模型名单。对话界面的模型下拉**优先出这份**；
  /// 一次都没测过时回落到 models（标未测）。
  verified_models?: string[];
  /// 上次探测时端点 /models 返回的**全量名单**（缓存，跟用户想用哪些无关）——
  /// 「从名单挑」弹窗重开时不用再打端点。空 = 还没探测过。
  available_models?: string[];
  /// 用户**手动勾选**「能读图」的模型名单（端点不报、静态表只是猜 ⇒ 只信用户勾的）。
  vision_models?: string[];
  /// 端点**实测**返回的上下文窗口（`模型 id → token 数`）。模型下拉的「128K/1M」优先吃这份，
  /// 不靠后端保守族表猜。空 = 端点没报过，回退族表。
  model_contexts?: Record<string, number>;
  /// 端点**实测**返回的**最大输出**（`模型 id → token 数`）。⚠️ 跟 `model_contexts`
  /// 是两个数：一个是「模型上下文窗口」，一个是「一次回复最多出多少」。
  model_outputs?: Record<string, number>;
  /// **上下文预算**（`模型 id → token 数`）：我们允许自己每步最多发多少上文。
  /// 压缩线和进度条满格都按它算；空缺 = 用满窗口（`model_contexts` 减去回复预留）。
  model_budgets?: Record<string, number>;
}

/// 一条要连的 MCP server。`command` 与 `url` 二选一。
export interface McpServerSettings {
  name?: string | null;
  command?: string | null;
  url?: string | null;
  args?: string[];
  env?: Record<string, string>;
  /** HTTP 传输的请求头（如 Authorization）。仅 url 传输用。 */
  headers?: Record<string, string>;
  /** 停用开关。不写 = 启用。 */
  disabled?: boolean;
}

/// 一条 MCP server 的即时探测结果（`GET /api/assistant/mcp-servers`）。
/// 跟配置数组一一对应（含停用条目），前端按 index 就能编辑 / 切开关。
export interface McpServerProbe {
  name: string;
  transport: 'stdio' | 'http';
  target: string;
  ok: boolean;
  enabled: boolean;
  tools: number;
  error?: string | null;
}

/// 一个飞书群 ↔ 一个Projecty项目的绑定。
export interface FeishuGroupBinding {
  /// 飞书群的 chat_id（`oc_` 开头）。
  chat_id: string;
  /// 群名 —— 左栏「这是哪个群」显示它；留空则回落显示**会话标题**。
  ///
  /// 钉钉 / 飞书会自动填（回调里的 `conversationTitle`、拉群列表时的 `name`），
  /// 企微**只能手填** —— 官方 `aibot_msg_callback` 里根本没有群名，
  /// 「获取内部群信息」也不返回。
  /// ⚠️ 界面**绝不显示 `chat_id`**（2026-10-27 用户明确要求）。
  name?: string;

  /// Projecty项目 id —— 在这个群里 @ 机器人建的任务都进这个项目。
  project_id: string;
}

/// `[[feishu]]` 数组里的一条：一个飞书群机器人（一个自建应用 = 一条事件长连接，单宿主）。
/// 语义跟 Rust `config.rs::FeishuConfig` 对齐：enabled 缺省 true；name/group 空 = 不序列化。
/// 身份在**创建时锁定**（= 当时工作台的激活身份），之后不可改 —— 想换身份 = 新建机器人。
export interface FeishuSettings {
  enabled?: boolean;
  /// 显示名（界面列表/详情里认它）。空 = 回落显示 app_id。
  name?: string;
  app_id?: string;
  app_secret?: string;
  /// 身份连接：指名引用某条 [[connection]] 的 name（用它的 API Key 当机器人身份）。
  connection?: string;
  /// 私有化部署 host，空 = 官方 https://open.feishu.cn（后端 null/缺省都可能出现，读时 `?? ''`）。
  host?: string;
  /// 群派活用哪个客户端跑（`clients.rs` 的 id）。空 / `'assistant'` = 内置助手。
  /// ⚠️ 跟定时任务 `client` **同一套语义**：这里是真值，每轮执行前会同步进「这个群那条
  ///    会话」，所以改了立刻对所有群生效。（无人值守没有这一层：它直接绑用户挑的会话。）
  client?: string;
  /// 群派活用的文件访问档位。缺省 = 默认权限（`workdir_write`）。语义同 `client`：
  /// 这里是真值，每轮现读，改了就生效（2026-10-23 用户：三种自动化都可配）。
  access?: AccessKind;
  /// 群派活用哪家的模型（provider id）。空 = 跟随全局；只在会话是内置助手时有意义。
  provider?: string;
  /// 群派活用哪个模型。空 = 跟随全局。
  model?: string;
  group?: FeishuGroupBinding[];
}

/// 一个企微群 ↔ 一个Projecty项目的绑定。
export interface WecomGroupBinding {
  /// 企微群的 chatid（事件帧里带来的）。
  chat_id: string;
  /// 群名 —— 左栏「这是哪个群」显示它；留空则回落显示**会话标题**。
  ///
  /// 钉钉 / 飞书会自动填（回调里的 `conversationTitle`、拉群列表时的 `name`），
  /// 企微**只能手填** —— 官方 `aibot_msg_callback` 里根本没有群名，
  /// 「获取内部群信息」也不返回。
  /// ⚠️ 界面**绝不显示 `chat_id`**（2026-10-27 用户明确要求）。
  name?: string;

  /// Projecty项目 id —— 在这个群里 @ 机器人建的任务都进这个项目。
  project_id: string;
}

/// `[[wecom]]` 数组里的一条：一个企微智能机器人（一条事件长连接，单宿主）。
/// 语义跟 Rust `config.rs::WecomConfig` 对齐：enabled 缺省 true；name/group 空 = 不序列化。
/// 身份在**创建时锁定**（= 当时工作台的激活身份），之后不可改 —— 想换身份 = 新建机器人。
export interface WecomSettings {
  enabled?: boolean;
  /// 显示名（界面列表/详情里认它）。空 = 回落显示 bot_id。
  name?: string;
  bot_id?: string;
  secret?: string;
  /// 身份连接：指名引用某条 [[connection]] 的 name（用它的 API Key 当机器人身份）。
  connection?: string;
  /// 群派活用哪个客户端跑。空 / `'assistant'` = 内置助手。语义同飞书侧（不许有差异）。
  client?: string;
  /// 群派活用的文件访问档位。缺省 = 默认权限。语义同飞书侧（不许有差异）。
  access?: AccessKind;
  /// 群派活用哪家的模型 / 哪个模型。空 = 跟随全局。语义同飞书侧（不许有差异）。
  provider?: string;
  model?: string;
  group?: WecomGroupBinding[];
}

/// 一个钉钉群 ↔ 一个Projecty项目的绑定。
export interface DingtalkGroupBinding {
  /// 钉钉群的 conversationId（事件帧里带来的；@ 一次机器人即可被发现）。
  chat_id: string;
  /// 群名 —— 左栏「这是哪个群」显示它；留空则回落显示**会话标题**。
  ///
  /// 钉钉 / 飞书会自动填（回调里的 `conversationTitle`、拉群列表时的 `name`），
  /// 企微**只能手填** —— 官方 `aibot_msg_callback` 里根本没有群名，
  /// 「获取内部群信息」也不返回。
  /// ⚠️ 界面**绝不显示 `chat_id`**（2026-10-27 用户明确要求）。
  name?: string;

  /// Projecty项目 id —— 在这个群里 @ 机器人建的任务都进这个项目。
  project_id: string;
}

/// `[[dingtalk]]` 数组里的一条：一个钉钉群机器人（Stream Mode 长连接，单宿主）。
/// 语义跟 Rust `config.rs::DingtalkConfig` 对齐：enabled 缺省 true；name/group 空 = 不序列化。
export interface DingtalkSettings {
  enabled?: boolean;
  /// 显示名（界面列表/详情里认它）。空 = 回落显示 client_id。
  name?: string;
  /// 钉钉应用 Client ID（旧称 AppKey）。
  client_id?: string;
  /// 钉钉应用 Client Secret（旧称 AppSecret）。
  client_secret?: string;
  /// 机器人 robotCode。非场景群自建机器人可留空 —— 后端发消息时回落 client_id。
  robot_code?: string;
  /// 身份连接：指名引用某条 [[connection]] 的 name。
  connection?: string;
  /// 群派活用哪个客户端跑。空 / `'assistant'` = 内置助手。语义同飞书侧。
  client?: string;
  /// 群派活用的文件访问档位。缺省 = 默认权限。语义同飞书侧。
  access?: AccessKind;
  /// 群派活用哪家的模型 / 哪个模型。空 = 跟随全局。语义同飞书侧。
  provider?: string;
  model?: string;
  group?: DingtalkGroupBinding[];
}

/// 「群绑定」群下拉的一项：机器人所在的飞书群（`POST /api/im/chats`）。
export interface ImChat {
  chat_id: string;
  /// 群名（飞书允许空名，显示时回落 chat_id）。
  name: string;
}

/// 「群绑定」项目下拉的一项（`GET /api/im/projects`）。
/// `key` = 服务器的 project_key —— 存进配置 `project_id` 的就是它。
export interface ImProject {
  key: string;
  name: string;
}

/// 一个机器人的长连接实时状态（`GET /api/im/status` 的 `bots[key]`，机器人页轮询）。
/// key = 飞书裸 app_id / 企微 `wecom:{bot_id}`。
export interface BotConnStatus {
  state: 'off' | 'connecting' | 'online' | 'error';
  /// state === 'error' 时的人话原因。
  detail?: string | null;
  /// 机器人名（bot/v3/info 查到的），连上后才有。
  bot_name?: string | null;
  /// 企微「被动发现」的群 chatid（最新在前）；飞书侧恒为空数组。
  seen_chats?: string[];
}

/// `GET /api/im/status`：状态键 → 连接状态。配置里有但还没连过的机器人可能查不到
/// 条目 —— 按「查不到 = 未开启/未连接」显示。
export interface ImStatus {
  bots: Record<string, BotConnStatus>;
}

/// 一条执行记录（`GET /api/im/runs`，BotsHub「执行记录」tab 的数据源）。
/// 落盘在 agentd 的 history/im-runs.jsonl、启动回填，重启不丢。
export interface ImRun {
  /// 哪个机器人的记录（飞书裸 app_id / 企微 `wecom:{bot_id}`）。
  bot: string;
  /// 发生时刻（Unix 毫秒）。
  at: number;
  /// 哪种活。线上**只有 `"run"`（派活）** —— 摘要/提炼/播报三类已在 PR1 删掉，
  /// 旧记录里那几个值是历史遗留，界面不画。
  kind: string;
  /// 一句话人话（「基于 42 条消息 · 可派活」「派活「整理清单」· 成功」）。
  detail: string;
  /// 失败原因（人话）；null = 成功。
  error: string | null;
  /// 耗时毫秒。
  elapsed_ms: number;
  // ── 融合时间线（2026-10-23）：定位 + 配对 + 撤回。旧记录没有 ⇒ 全可选。──
  /// 哪个群（按群出时间线）。
  chat_id?: string | null;
  /// 摘要↔派活配对键（旧摘要/提炼记录带；派活的 run_id 由它派生）。**链路已删 ⇒ 界面不读**。
  rid?: string | null;
  /// 派活那一轮的 run id（撤回靠它定位）。
  run_id?: string | null;
  /// 派活落进的那条会话（点开看会话靠它定位）。
  thread_id?: string | null;
  /// 这一轮已被撤回。
  revoked?: boolean;
}

// ── 融合时间线（`GET /api/im/timeline`，2026-10-23）──
/// 只读条。线上只会出现**起跑前就被拒的派活**（`error` 非空且没 `run_id`）——
/// 这是时间线上唯一能看见「这次 @ 没成」的地方（没有 RunRecord 可画）。
export interface TimelineEvent {
  type: 'event';
  at: number;
  kind: string;
  detail: string;
  error: string | null;
  elapsed_ms: number;
  rid?: string | null;
  run_id?: string | null;
  revoked?: boolean;
}

/// 执行轮（成功派活）：`RunRecord` + `type`/`at_ms`（合并排序用）。撤回态读
/// `RunRecord.revoked`（撤回时后端补的那行「已撤回」占位记录）。
/// 2026-10-27：后端 timeline 现在**直接带这一轮的 `lines`**（最近 20 轮有正文，
/// 更早的是空数组）—— 前端一拍画完，不再「先画用户气泡、再逐个 loadDetail 补正文」。
export type TimelineRun = RunRecord & { type: 'run'; at_ms: number; lines?: LiveLine[] };

export type TimelineItem = TimelineEvent | TimelineRun;

export interface ImTimeline {
  thread_id: string;
  connection: string;
  items: TimelineItem[];
}

/// 定时任务的节奏。**结构化四件套**，不是 cron 字符串 —— 创建来自人话、展示也要人话。
export interface ScheduleWhen {
  kind: 'daily' | 'weekly' | 'monthly' | 'interval';
  /// `"09:00"`。interval 不用。
  at?: string;
  /// weekly 用：1 = 周一 … 7 = 周日。
  days?: number[];
  /// monthly 用：几号（当月没这天就取月末）。
  day_of_month?: number;
  /// interval 用：每多少分钟。
  every_minutes?: number;
}

export interface ScheduleLastRun {
  at?: string;
  /// `ok` / `failed` / `skipped` / `stopped`（跟执行记录同一套字面量）。
  status?: string;
  run_id?: string;
  summary?: string;
}

/// 文件访问档位（三档，跟后端 `assistant::local::Access` 一字不差，2026-10-23）。
/// - `read_only`：只读，不能写文件、不能跑命令；
/// - `workdir_write`：**默认权限**，工作目录内读写，敏感文件 / 目录外 / 删东西 / 丢改动要授权（自动执行时会被拒）；
/// - `full_access`：完全访问，敏感文件不问，目录外也可读写，删东西 / 丢改动也不问。
export type AccessKind = 'read_only' | 'workdir_write' | 'full_access';

/// 一条定时任务（`~/.projecty/projecty/schedules.json` 里的一条）。
export interface Schedule {
  id: string;
  title: string;
  /// 每次触发时喂给 agent 的指令（自包含 —— 那一轮看不到任何对话）。
  prompt: string;
  /// 绑定的连接（一条任务一个，创建时锁定）。
  connection: string;
  workdir?: string | null;
  /// 专属会话 id：所有轮次都进它，所以「昨天干了什么」天然在上文里。
  thread_id: string;
  when: ScheduleWhen;
  weekdays_only: boolean;
  enabled: boolean;
  created_at: string;
  /// RFC3339；停用时可能为空。
  next_run_at: string;
  last_run?: ScheduleLastRun | null;
  fail_streak: number;
  missed: number;
  /// **现在跑不了**的原因（连接没了 / 目录不存在 / 不是内置助手 / 没配模型 Key）。
  /// 判据跟 ticker 一致，不是前端猜的。
  problem?: string;
  /// 用哪个客户端跑（`clients.rs` 的 id）。空 = 内置助手。
  /// ⚠️ 只在**创建时**生效：它只用来给专属会话落库，之后以会话上那份为准。
  client?: string | null;
  /// 上面那个 id 的显示名（后端 `clients::label_of` 解析好的，前端别再自己维护一张表）。
  client_label?: string;
  /// 这条任务的文件访问档位（2026-10-23：三种自动化的权限都可配，这是定时任务那份真值）。
  access?: AccessKind;
  /// 云端写权限档位（docs/36 C7）：定时任务只有只读 / 放开；空 = 跟随会话。
  cloud_access?: CloudMode | null;
  /// 上面那个档位的两个字的短标签（后端给好的：只读 / 默认权限 / 完全访问）。
  access_short?: string;
  /// 完整人话（含「要授权 ⇒ 自动执行时会被拒」那半句）。
  access_label?: string;
  /// 这条任务用哪家的模型（provider id）。空 = 跟随全局。
  /// ⚠️ 只在会话是内置助手时有意义 —— 外部 CLI 的模型由它自己的配置决定。
  provider?: string | null;
  /// 这条任务用哪个模型。空 = 跟随全局。
  model?: string | null;
  /// 这条任务的**专属会话**有跑完没看的轮次 ⇒ 左栏那一行一颗橙点。
  /// 状态存在会话上（`Thread.unread`），后端 `schedule_view` 从会话上取来带给卡片；
  /// 点开那个会话就清（同普通会话）。
  unread?: boolean;
}

/// 新建 / 修改时送的形状（`update` 另外要带 `id` 和 `enabled`）。
export interface ScheduleDraft {
  connection: string;
  title: string;
  prompt: string;
  /// 不送 ⇒ 新建时后端落到**这条连接的工作目录**，改的时候保持原样。
  workdir?: string | null;
  /// 用哪个客户端跑。不送 ⇒ 内置助手。⚠️ 只在**创建时**生效。
  client?: string | null;
  /// 文件访问档位。不送 ⇒ 后端按默认权限（`workdir_write`）落；改的时候不送 = 保持原样。
  access?: AccessKind | null;
  /// 云端写权限档位（docs/36 C7）：只送 `read_only` / `open`，受控档后端会拒。
  /// 不送 = 跟随会话；改的时候不送 = 保持原样。
  cloud_access?: CloudMode | null;
  /// 用哪家的模型 / 哪个模型。空 ⇒ 跟随全局；改的时候不送 = 保持原样。
  provider?: string | null;
  model?: string | null;
  when: ScheduleWhen;
  weekdays_only: boolean;
}

/// `GET /api/unattended` 的一条：**按连接一条**（无人值守不是独立条目 —— 开关挂在连接上，
/// 承接会话是用户自己挑的一条普通会话，客户端 / 目录都从那上面读）。
export interface UnattendedItem {
  connection: string;
  enabled: boolean;
  /// 承接会话 id（`Connection.unattended_thread`）。空 = 还没选。
  thread_id?: string | null;
  /// 承接会话的标题（会话没了就是空）。
  thread_title?: string | null;
  /// `clients.rs` 的 id（空 = 内置助手，后端已经兜底过）。
  client: string;
  client_label: string;
  /// 权限**跟着承接会话走**（2026-10-23 用户：「无人值守本身是跟着会话来的，本来也是
  /// 可配置的」）—— 这里只读展示，改它 = 在那条会话的输入框底栏换开关。
  access?: AccessKind;
  access_short?: string;
  access_label?: string;
  /// 云端写档位（承接会话的 `cloud_access.mode`），只读展示。
  /// 无人值守不挂门阀：只读 / 受控档的写会被跳过，只留本地清单。
  cloud_mode?: 'read_only' | 'guarded' | 'open';
  workdir?: string | null;
  /// 跑不了时的人话：没选会话 / 会话已删 / 客户端跑不了。
  problem?: string | null;
  /// 能主动干哪些活（`Connection.unattended_scope`）—— 界面上的勾选清单。
  scope: UnattendedScope;
  /// 无人值守**上一轮**的结果：`ok` / `failed`（还没跑过 = null）。
  /// ⚠️ 顶栏那颗红点 / 浮层里「上次失败：…」只认这个 —— 别拿 `threads.live` 推，
  ///    它只有 `running` / `idle` 两态，看不出「跑挂了」；也别读会话历史，
  ///    这个端点 30 秒轮询一次，历史是一条连接 4MB。来源是后端 `sweep::Ledger`。
  last_status?: string | null;
  /// 那一轮的结果说明（`RunRecord.detail`）。失败时是唯一能看到原因的地方。
  last_detail?: string | null;
  /// 那一轮的结束时刻（RFC3339）。
  last_at?: string | null;
  /// 整条暂停的原因（额度用完 / 工作区没信任 / 没登录）。有值 = 它已经不干活了，等人处理。
  paused_reason?: string | null;
}

/// 无人值守的「能主动干什么」清单。每项都可勾、也都可以不勾。
export interface UnattendedScope {
  /// 我负责的待办任务（含刚解锁的）
  todo: boolean;
  /// 我负责的进行中任务（直接接手干完）
  active: boolean;
  /// 我评审的任务（有人提交评审）
  review: boolean;
  /// 任务里有人 @我
  mentions: boolean;
  /// 文档里 @我 / 给我的批注
  docs: boolean;
  /// 冷静期（分钟）：任务最后变更后等这么久才动手，防误操作。0 = 不等。
  settle_mins: number;
  /// 单轮最长跑多久（分钟）：到点自动停，防卡死（同一会话同时只跑一轮，卡住会把
  /// 后面的活全排死）。0 = 不限制。
  max_minutes: number;
}

export interface Config {
  api_url: string;
  web_url?: string | null;
  use_system_proxy: boolean;
  /// 提示音总开关（执行完成或失败 / 有事等回答 / 手动模式收到事件共用一声；
  /// 窗口在前台一律不响 —— 焦点闸在 GUI 侧）。
  /// 后端 GET 必吐（缺省 true），保存时原样带回 —— 别在界面里另造默认。
  notify_sound: boolean;
  /// 全局并发上限（**所有连接合计**）。
  ///
  /// - `0`（默认，缺省即此）= 按本机内存和核数自动定档（`hostinfo::auto_global_limit`）
  /// - `> 0` = 用户写死
  ///
  /// ⚠️ 必须原样透传：这个字段以前不在前端类型里，UI 保存一次连接就把它冲成默认值
  ///    （用户手写的 10 会无声变成「自动」）。后端 GET 会吐它，改配置时原样带回来。
  global_max_concurrent?: number;
  connection: Connection[];
  assistant: AssistantSettings;
  /// 飞书机器人数组（一条 = 一个飞书自建应用）。旧配置的 `[feishu]` 单表后端读时自动
  /// 并进第一条，这里永远是数组。空/缺省 = 没配飞书机器人。
  feishu?: FeishuSettings[];
  /// 企微机器人数组（一条 = 一个企微智能机器人）。空/缺省 = 没配企微机器人。
  wecom?: WecomSettings[];
  /// 钉钉机器人数组（一条 = 一个 Stream Mode 机器人）。空/缺省 = 没配钉钉机器人。
  dingtalk?: DingtalkSettings[];
}

/// `GET /api/mcp` —— Projecty MCP 插件的本地安装状态 + 后端期望版本。
export interface McpStatus {
  path: string;
  installed: boolean;
  local_version: string | null;
}

export interface InstallResp {
  ok: boolean;
  message: string;
}

/// `GET /api/version` —— 正在跑的 agentd 版本 + 二进制路径。
export interface UpdateHint {
  /** 官方更新通道发现的新版本 */
  version: string;
  /** true = 该版本必须重跑安装命令（DLL 等伴随文件有变更），不能自动换 */
  requires_full_install: boolean;
  /** true = 新版本已换入，重启生效 */
  installed: boolean;
  at: string;
}

export interface VersionResp {
  projecty_version: string;
  exe_path: string;
  /** 官方更新通道最近发现的新版本（没有 = 正常） */
  update?: UpdateHint | null;
}

export interface SelfUpdateResp {
  ok: boolean;
  message: string;
}

/** 拆需求计划里的一个节点。local_id 只在本次计划内有效。 */
export interface DecompNode {
  local_id: string;
  parent_local_id?: string | null;
  title: string;
  description?: string | null;
  task_type?: string | null;
  assignee_id?: string | null;
  reviewer_id?: string | null;
  /// 一级任务的周期 UUID（来自 list_periods）。留空 = 待办池，不进任何周期；
  /// 要进 Sprint 才传。子任务跟随父任务，不用传。
  period_ids?: string[];
  estimated_hours?: number | string | null;
  reason?: string | null;
  depends_on?: string[];
}

/** 需求是展示根节点，不落库；nodes 才是要建的任务 / 子任务。 */
export interface DecompPlan {
  requirement: string;
  nodes: DecompNode[];
}

export interface DecompValidateResp {
  ok: boolean;
  node_count: number;
  edge_count: number;
  depth: number;
}

export interface DecompConfirmResp {
  label: string;
  tasks: Array<{ task_key: string; title: string }>;
}

export interface ProjectMember {
  user_id: string;
  account: string;
  display_name: string;
  role: string;
  is_active: boolean;
}

export interface LogsResp {
  path: string;
  exists: boolean;
  text: string;
  truncated: boolean;
}

/// 一条连接的工作目录当前不可用（目录被删 / 移走，是外部状态变化，不是配置错误）。
export interface WorkdirProblem {
  connection: string;
  workdir: string;
  reason: string;
}

export interface ConfigResp {
  config: Config | null;
  error: string | null;
  /// 工作目录不可用的连接（软提示，配置本身照常可读）。
  workdir_problems?: WorkdirProblem[];
}

export interface ClientStatus {
  id: string;
  label: string;
  path: string;
  /// 这个路径**是怎么定下来的**（出处 / 候选顺序）—— 接入确认弹窗里给用户看
  source: string;
  detected: boolean;
  exists: boolean;
  configured: boolean;
  /// 除了 MCP 配置之外还要改的**工具级授权**文件（Cursor 的 `~/.cursor/cli-config.json`）。
  /// `null` = 这家没有这道闸。
  permissions_path?: string | null;
  /// 授权文件里已经放行 `Mcp(projecty:*)` 了。没有授权文件的客户端恒 true。
  permissions_ok: boolean;
  /// 现在跑必然失败的已知原因：`label` 当 badge、`hint` 当 tooltip。
  /// `null` = 没有已知的拦路虎（目前只有 Kimi 的「未登录」）
  setup?: { label: string; hint: string } | null;
  reload: string;
  headless: boolean;
  command?: string | null;
  program_path?: string | null;
  app_path?: string | null;
  interactive: boolean;
}

export interface ClientsResp {
  clients: ClientStatus[];
  mcp_path: string;
}

/// 云端搜索 `/api/v1/search` 的一行命中（项目 / 任务都是整行扁平 + `snippet`，
/// 这里只声明面板用到的字段，其余不强类型）。
export interface CloudHit {
  /// 项目：`project_key`；任务：`task_key`
  project_key?: string;
  task_key?: string;
  name?: string;
  title?: string;
  /// 描述命中的上下文（键/标题命中时没有）
  snippet?: string;
  /// 任务的 `status`（active 等）
  status?: string;
}

/// `GET /api/search` 的返回：四组（users/departments 第一版不进面板）。
/// 上游挂了 agentd 回 `{ok:false,error}` + HTTP 200（不抛），调用方判 `ok === false`。
export interface CloudSearchResp {
  ok?: boolean;
  data?: {
    projects?: CloudHit[];
    tasks?: CloudHit[];
    users?: unknown[];
    departments?: unknown[];
  } | null;
  error?: string;
}

/// 代码变更的仓库基准。「最后一轮」「多轮对话」是另一种来源（快照），不在这里。
export type GitScope = 'work' | 'unstaged' | 'staged' | 'head';

/// 用户**自己仓库**的状态（右栏「代码变更」）。
/// ⚠️ 不是快照对拍 —— 那个走 `/api/runs/{id}/diff`，只给审阅面板用。
export interface GitState {
  is_repo: boolean;
  toplevel: string | null;
  branch: string | null;
  upstream: string | null;
  ahead: number;
  behind: number;
  has_head: boolean;
  counts: { work: number; unstaged: number; staged: number };
  /// 整段 unified diff（已跟踪改动 + 未跟踪文件），`splitDiff` 直接吃
  diff: string;
  /// 有值 = 没看全（未跟踪文件太多）
  note: string | null;
  /// 有值 = 读不出来（没装 git / 权限）
  problem: string | null;
}

/// 一次「接入 MCP」会发生什么 —— `/api/mcp/plan` 的**只读**预演。
export interface McpPlan {
  client: string;
  label: string;
  /// 要改的配置文件（绝对路径）
  path: string;
  /// 路径出处 / 候选顺序
  source: string;
  exists: boolean;
  will_create: boolean;
  creates_dir: boolean;
  parse_ok: boolean;
  parse_error?: string | null;
  configured: boolean;
  backup?: string | null;
  mcp_path: string;
  mcp_exists: boolean;
  snippet: string;
  reload: string;
  program_path?: string | null;
  /// 还会改的**工具级授权**文件（Cursor 才有）；`null` = 这家没有这道闸
  permissions_path?: string | null;
  /// 要并进 `permissions.allow` 的那一条
  permissions_entry?: string | null;
  /// 授权文件里已经放行了
  permissions_ok: boolean;
}

/// 「我的任务」一条。`/api/my-tasks` 返回。
export interface MyTask {
  task_key: string;
  title: string;
  project_name?: string | null;
  status_name?: string | null;
  /// todo / active / review / done / canceled
  status_category?: string | null;
  /// urgent / high / normal / low
  priority?: string | null;
  due_at?: string | null;
  blocked_by_open_count?: number | null;
}

/// 首屏快报一张卡。`/api/briefing` 返回 —— 空会话 hero 的情境卡。
/// 卡片只陈述「此刻项目里的事实」，数据只来自云端任务列表和本地定时任务状态，
/// 不掺会话历史/记忆。`prompt` 是一条中性的查信息起点，点了预填进输入框、不直接发。
export interface BriefingCard {
  /// overdue / due / review / job_failed
  kind: string;
  /// danger / warn / neutral —— 左侧色点
  tone: string;
  title: string;
  sub?: string;
  prompt: string;
}

/// 项目面板一卡。`/api/projects` 返回(后端代理网页端:项目列表 + 每项目汇总聚合)。
/// ⚠️ 纯只读:数字全是网页端算好的,前端不加工(口径不漂移)。
export interface ProjectOverview {
  key: string;
  name: string;
  /// 下面这些只有汇总拉得到才有;拉不到时只有 `summary_error`。
  task_total?: number;
  done_count?: number;
  overdue_count?: number;
  member_count?: number;
  /// 0-100(网页端 rust_decimal 字符串,后端代理时已转数字)。
  completion_rate?: number;
  /// 这一个项目的汇总没拉到(列表本身成了)⇒ 卡片降级成灰。
  summary_error?: string;
}

// ── 知识库（右栏「知识库」tab / @引用选择器） ──
// 后端 service.rs 的字段子集；判据（可见性/权限）在网页端按连接 Key 所属用户过滤，
// agentd 只透传。⚠️ wiki 没有 tags，归类靠 scope / scope_id / folder_id。

/// 列表项：`GET /api/wikis` ← `/wikis` 的 WikiView。
export interface WikiView {
  id: string;
  title: string;
  scope: 'project' | 'global' | 'department';
  scope_name?: string;
  folder_id?: string | null;
  visibility: 'private' | 'public' | 'internet';
  kind?: string;
  version: number;
  last_modified_at?: string;
  last_modified_by_name?: string;
  is_builtin?: boolean;
}

/// 搜索命中：`GET /api/wikis/search` ← `/wikis/search` 的 WikiSearchHit。
export interface WikiSearchHit {
  id: string;
  title: string;
  version: number;
  scope: string;
  scope_id?: string | null;
  last_modified_at?: string;
  snippet?: string;
}

/// 九分组聚合里的一条：`/wikis/home` 的 HomeDoc（选择器的数据源，按 id 去重）。
export interface WikiHomeDoc {
  wiki_id: string;
  title: string;
  scope: string;
  scope_id?: string | null;
  last_modified_at: string;
  last_modified_by_name?: string | null;
  context?: string | null;
}

/// 九分组聚合：`/wikis/home` 的 HomePayload。
export interface WikiHome {
  granted?: WikiHomeDoc[];
  mentioned?: WikiHomeDoc[];
  managed_project?: WikiHomeDoc[];
  review_tasks?: WikiHomeDoc[];
  my_tasks?: WikiHomeDoc[];
  created?: WikiHomeDoc[];
  edited?: WikiHomeDoc[];
  recent?: WikiHomeDoc[];
  dept?: WikiHomeDoc[];
}

/// 正文：`GET /api/wikis/{id}/content` ← `/wikis/{id}/content`（纯 markdown）。
export interface WikiContent {
  wiki_id: string;
  title: string;
  version: number;
  content: string;
}

/// 目录里的一项。`files.rs::Entry`。
export interface FsEntry {
  name: string;
  /// 相对工作目录的路径(正斜杠)
  path: string;
  dir: boolean;
  size: number;
  /// Unix 秒
  mtime: number | null;
}

/// 工作区搜索（文件名 + 内容）的一行命中。
export interface FsHitLine {
  /// 行号(从 1 开始)
  line: number;
  /// 命中的那一行(长行围绕命中处截过)
  text: string;
}

export interface FsFileHits {
  /// 相对工作目录的路径(正斜杠)
  path: string;
  name: string;
  /// 所在目录(相对工作目录; 根目录是空串)
  dir: string;
  /// 文件名本身命中了
  name_match: boolean;
  matches: FsHitLine[];
  /// 这个文件还有多少条命中没列出来
  more: number;
}

export interface FsSearchResult {
  q: string;
  files: FsFileHits[];
  /// 撞到文件 / 行数 / 字节上限,结果没列全
  truncated: boolean;
  scanned: number;
  /// 实际读了多少字节(内容搜索的成本)
  scanned_bytes?: number;
  /// 请求被前端取消:结果是半截的,不该落地
  cancelled?: boolean;
  elapsed_ms: number;
}

/// 一个文件转成「能显示的东西」。`files.rs::Preview`(serde tag = "kind")。
export type PreviewData =
  | { kind: 'text'; text: string; lang: string; truncated: boolean; mtime: number | null }
  | { kind: 'markdown'; html: string; text: string; truncated: boolean; mtime: number | null }
  | { kind: 'html'; html: string; note?: string | null; mtime: number | null }
  /// OfficeCLI 真渲染出来的**整页 HTML**（docx / xlsx）—— 自带 `<style>`，
  /// 里面有 `* { margin:0 }` 这种全局选择器 ⇒ 必须放 iframe，不能 innerHTML。
  | { kind: 'rendered'; html: string; mtime: number | null }
  /// CSV / TSV：`html` 是服务端解析出来的表格（锚点 `data-sheet`/`data-r`/`data-c`），
  /// `text` 是原文 —— 「看源码」切过去能直接编辑（CSV 本来就是文本）。
  | { kind: 'table'; html: string; text: string; truncated: boolean; mtime: number | null }
  | { kind: 'image'; mime: string; mtime: number | null }
  | { kind: 'pdf'; entry?: string | null; mtime: number | null }
  | { kind: 'audio'; mime: string; mtime: number | null }
  | { kind: 'video'; mime: string; mtime: number | null }
  | { kind: 'htmlpage'; text: string; truncated: boolean; mtime: number | null }
  | { kind: 'unsupported'; note: string; mtime: number | null };

/// wiki 附件预览的 data：`files::preview` 那份 `PreviewData` 原样带过来（没有 mtime），
/// 另加 `rel` 给前端拼 `/api/fs/raw`、`size` 给头部显示大小。
type WithoutMtime<T> = T extends unknown ? Omit<T, 'mtime'> : never;
export type WikiAttachmentPreviewData = WithoutMtime<PreviewData> & {
  rel: string;
  size: number;
};

export interface MemoryInfo {
  connection: string;
  content: string;
  chars: number;
  soft_limit: number;
  hard_limit: number;
  needs_compaction: boolean;
  daily: { date: string; chars: number }[];
  /// 连接记忆的主题卡清单（会话记忆没有这一层，可能没有这个字段）。
  topics?: { name: string; chars: number }[];
}

type AcpModelsResp = {
  ok: boolean;
  configs?: {
    id: string;
    name: string;
    category: string;
    current: string;
    selected?: string | null;
    options: { value: string; name: string }[];
  }[];
  error?: string;
};

// 三个 ACP 胶囊同时探测同一家 agent：后端只在探测完成后写 60s 缓存，
// 首屏并发会起三个短命进程。这里合并**在途请求**，并缓存成功结果一小段时间，
// 让来回切 agent 时不用每次都等短命 ACP 进程握手。改配置会清掉这份缓存。
const ACP_MODELS_TTL = 60_000;
const acpModelsPending = new Map<string, Promise<AcpModelsResp>>();
const acpModelsOk = new Map<string, { at: number; value: AcpModelsResp }>();

function clearAcpModelsOk(): void {
  acpModelsOk.clear();
}

export const api = {
  config: () => req<ConfigResp>('/api/config'),
  putConfig: (cfg: Config) => req<{ ok: boolean }>('/api/config', { method: 'PUT', body: JSON.stringify(cfg) }),
  /// 删一条连接：后端把它名下的会话 / 执行记录 / 定时任务 / 机器人 / 记忆一并收掉
  /// （工作目录里的文件不动）。还在执行时后端回 409，先把任务停下再来。
  deleteConnection: (name: string) =>
    req<{ ok: boolean; threads: number; jobs: number; bots: number }>(
      `/api/connection?name=${encodeURIComponent(name)}`,
      { method: 'DELETE' }
    ),
  /// 删连接前的连带项计数（确认弹窗回显用）。
  connectionUsage: (name: string) =>
    req<{ threads: number; jobs: number; bots: number; running: number }>(
      `/api/connection/usage?name=${encodeURIComponent(name)}`
    ),
  memory: (connection: string) =>
    req<MemoryInfo>(`/api/memory?connection=${encodeURIComponent(connection)}`),
  dailyMemory: (connection: string, date: string) =>
    req<{ date: string; content: string }>(`/api/memory/daily?connection=${encodeURIComponent(connection)}&date=${encodeURIComponent(date)}`),
  saveMemory: (connection: string, content: string) =>
    req<MemoryInfo>('/api/memory', { method: 'PUT', body: JSON.stringify({ connection, content }) }),
  clearMemory: (connection: string) =>
    req<{ ok: boolean; daily_preserved: boolean }>(`/api/memory?connection=${encodeURIComponent(connection)}`, { method: 'DELETE' }),
  /// 用系统默认程序打开记忆目录：会话记忆 → `sessions/`，连接记忆 → 连接目录。
  /// 路径全由后端按 scope + connection 算，客户端不传路径、也不传会话 id。
  openMemory: (scope: 'session' | 'connection', connection?: string) =>
    req<{ ok: boolean }>('/api/memory/open', {
      method: 'POST',
      body: JSON.stringify({ scope, connection })
    }),
  clients: () => req<ClientsResp>('/api/clients'),

  /// 输入框 `/` 面板的候选：当前工作目录能用的技能（内置 + 用户级 + 项目级）。
  skills: (workdir?: string) => {
    const q = new URLSearchParams();
    if (workdir) q.set('workdir', workdir);
    const s = q.toString();
    return req<{ skills: SkillInfo[] }>(s ? `/api/skills?${s}` : '/api/skills');
  },
  /// 技能中心右侧：正文 + 主文件路径。
  skillDetail: (workdir: string | undefined, tier: SkillInfo['tier'], id: string) => {
    const q = new URLSearchParams({ tier, id });
    if (workdir) q.set('workdir', workdir);
    return req<SkillDetail>(`/api/skills/detail?${q}`);
  },
  /// 技能包里一个文件的只读预览。
  skillFile: (
    workdir: string | undefined,
    tier: SkillInfo['tier'],
    id: string,
    path: string
  ) => {
    const q = new URLSearchParams({ tier, id, path });
    if (workdir) q.set('workdir', workdir);
    return req<SkillFileResp>(`/api/skills/file?${q}`);
  },
  /// 图片素材：取原始字节换成 blob URL（调用方用完负责 revoke）。
  skillRaw: async (
    workdir: string | undefined,
    tier: SkillInfo['tier'],
    id: string,
    path: string
  ) => {
    const q = new URLSearchParams({ tier, id, path });
    if (workdir) q.set('workdir', workdir);
    const res = await fetch(`/api/skills/raw?${q}`, {
      headers: { 'X-Projecty-Token': TOKEN }
    });
    if (!res.ok) {
      const text = await res.text().catch(() => '');
      throw new ApiError(res.status, res.statusText, text.slice(0, 200));
    }
    return URL.createObjectURL(await res.blob());
  },
  /// 上传 zip 安装一个技能包（用户级 / 项目级）。
  /// 走 multipart：不能带 `Content-Type`（boundary 由浏览器生成），token 头照带。
  skillImport: async (
    workdir: string | undefined,
    tier: SkillInfo['tier'],
    file: File,
    replace = false
  ) => {
    const q = new URLSearchParams({ tier });
    if (workdir) q.set('workdir', workdir);
    if (replace) q.set('replace', 'true');
    const form = new FormData();
    form.append('file', file, file.name);
    const res = await fetch(`/api/skills/import?${q}`, {
      method: 'POST',
      headers: { 'X-Projecty-Token': TOKEN },
      body: form
    });
    if (!res.ok) {
      const text = await res.text().catch(() => '');
      throw new ApiError(res.status, res.statusText, text.slice(0, 200));
    }
    return (await res.json()) as { ok: boolean; skill: SkillInfo };
  },
  /// 弹系统原生文件框选 zip。取消 ⇒ `{cancelled:true}`；调不起来 ⇒ `{reason}`。
  /// 不走 `<input type=file>`：WKWebView 那个框的语言只认宿主 .app 的本地化声明。
  pickZip: () =>
    req<{ path?: string; name?: string; size?: number; cancelled?: boolean; reason?: string }>(
      '/api/skills/pick-zip',
      { method: 'POST', body: JSON.stringify({}) }
    ),
  /// 用原生框选出来的绝对路径安装技能包（不再上传一遍文件）。
  skillImportPath: (
    workdir: string | undefined,
    tier: SkillInfo['tier'],
    path: string,
    replace = false
  ) =>
    req<{ ok: boolean; skill: SkillInfo }>('/api/skills/import-path', {
      method: 'POST',
      body: JSON.stringify({ workdir, tier, path, replace })
    }),
  /// 把内置技能复制到用户级 / 项目级（内置只读，「另存」后才能改）。
  skillDelete: (workdir: string | undefined, tier: SkillInfo['tier'], id: string) =>
    req<{ ok: boolean }>('/api/skills/delete', {
      method: 'POST',
      body: JSON.stringify({ workdir, tier, id })
    }),
  /// 切一个技能的启用/禁用（按 `name` 找 —— 跟 `scan` 去重用的 key 一致）。
  skillToggle: (name: string, enabled: boolean) =>
    req<{ ok: boolean; disabled: string[] }>('/api/skills/toggle', {
      method: 'POST',
      body: JSON.stringify({ name, enabled })
    }),
  /// 在 Finder 里打开技能目录（`action: 'reveal'`）或用默认编辑器打开 SKILL.md（`action: 'edit'`）。
  skillOpen: (
    workdir: string | undefined,
    tier: SkillInfo['tier'],
    id: string,
    action: 'reveal' | 'edit'
  ) =>
    req<{ ok: boolean }>('/api/skills/open', {
      method: 'POST',
      body: JSON.stringify({ workdir, tier, id, action })
    }),

  /// 全局运行态：**所有连接**正在跑什么 + 两层并发额度（`slots`）+ 本机资源（`host`）。
  ///
  /// 左栏顶上那枚「运行中」读它（`RunChip`）。在这之前界面只看得见**当前连接**的会话，
  /// 别的连接跑满 / 卡住完全隐形，而全局并发是「所有连接合计」的一道闸 ——
  /// 看不见就无从判断「为什么我这轮起不来」（2026-11-04）。
  ///
  /// ⚠️ 别拿它替 `/api/runs` 那种每秒轮询：它吐所有连接的运行记录，只适合面板开着时
  ///    两三秒一拍。
  status: () => req<Snapshot>('/api/status'),
  /// 隐蔽诊断面板：只在面板打开时按秒拉。**别**拿它替 `/api/status`。
  diagnostics: () => req<Diagnostics>('/api/diagnostics'),

  // ── 会话 ──
  // `live` = 每条会话此刻的真实状态（`running` / `idle`，没有条目 = 没有活进程）——
  // 左栏转圈和 CLI 终端右上角状态标**共用这一份**（后端 `Status::live_thread_states`）。
  // `im_items` = 群会话（机器人组下的「会话任务」条目；2026-10-23 用户：「机器人做的会话
  // 任务作为条目」）。主 `items` 里**不含**它们（自动化专属会话都剔除），标题从 Thread
  // 拿（首条派活生成、可改），不是群名 / 项目名。
  // `im_orphans` = 解绑了的群会话（配置里算不出归属，群可能已解散）—— 以前后端直接静默
  // 丢掉，用户看不见也删不掉（2026-10-26 用户：「把左侧的孤儿群会话也展示出来」）。
  threads: (connection: string) =>
    req<{
      items: Thread[];
      im_items?: ImThreadItem[];
      im_orphans?: ImOrphanItem[];
      live?: Record<string, string>;
    }>(`/api/threads?connection=${encodeURIComponent(connection)}`),
  /// 人打开了这条会话 ⇒ 把左栏那颗「有结果没看」的橙点消掉（后端 `read_thread`）。
  /// 清标点只有这一处；盖标在 `Status::finish_run`（一轮结束就盖，成功/失败/被停都盖）。
  readThread: (connection: string, thread_id: string) =>
    req<{ ok: boolean }>('/api/threads/read', {
      method: 'POST',
      // 同 rename/delete：后端收的字段名是 `id`，送 `thread_id` 会 422。
      body: JSON.stringify({ connection, id: thread_id })
    }),
  renameThread: (connection: string, thread_id: string, title: string) =>
    req<{ ok: boolean }>('/api/threads/rename', {
      method: 'POST',
      // ⚠️ 后端 `RenameThreadReq` 的字段名是 `id`（不是 `thread_id`）——
      //    送错名 ⇒ serde 422 ⇒ 前端 catch 吞掉 ⇒「点了没反应」。
      body: JSON.stringify({ connection, id: thread_id, title })
    }),
  /// `force` = 人已确认「中断并删除」：后端先停掉还在执行的轮，再删。
  deleteThread: (connection: string, thread_id: string, force = false) =>
    req<{ ok: boolean }>('/api/threads/delete', {
      method: 'POST',
      // 同上：后端 `DeleteThreadReq` 收的是 `id`。
      body: JSON.stringify({ connection, id: thread_id, force })
    }),
  /// 改这条会话的工作目录（任务级目录：一个连接挂多个项目）。
  setThreadWorkdir: (connection: string, thread_id: string, workdir: string) =>
    req<{ ok: boolean }>('/api/threads/workdir', {
      method: 'POST',
      body: JSON.stringify({ connection, id: thread_id, workdir })
    }),
  /// 会话内切换 agent（下一轮生效，2026-11-21）。后端会清掉旧 agent 的 ACP / PTY 私有状态，
  /// 会话身份 / 标题 / 历史 / 内置模型档位都不动。
  switchThreadClient: async (connection: string, thread_id: string, client: string) => {
    const r = await req<{ ok: boolean; client: string }>('/api/threads/switch-client', {
      method: 'POST',
      body: JSON.stringify({ connection, id: thread_id, client })
    });
    if (r.ok) clearAcpModelsOk(); // 换了 agent ⇒ 三枚 ACP 胶囊要按新家重新探测
    return r;
  },
  /// 改这条会话的**整套模型配置覆盖**（模型 / 思考强度 / 上下文档位，2026-11-16 绑会话
  /// —— 三者是一套：强度是模型的能力、预算的分母是模型的窗口）。
  /// ⚠️ 双 Option 语义：**不传该字段 = 不动**；`null` = 清掉覆盖（回到跟全局）；
  /// 有值 = 设成它。`ctxBudget` 的 `0` = 「用满」（盖掉全局 / 模型预算），不是没设过。
  /// ⚠️ `model` 有值时后端会顺带清掉 effort / ctxBudget 覆盖（按旧模型选的不该带给新模型）。
  setThreadOverrides: (
    connection: string,
    thread_id: string,
    overrides: {
      model?: { provider: string; model: string } | null;
      effort?: string | null;
      ctxBudget?: number | null;
    }
  ) => {
    const body: Record<string, unknown> = { connection, id: thread_id };
    if ('model' in overrides) {
      body.model = overrides.model
        ? { provider: overrides.model.provider, model: overrides.model.model }
        : null;
    }
    if ('effort' in overrides) body.effort = overrides.effort;
    if ('ctxBudget' in overrides) body.ctx_budget = overrides.ctxBudget;
    return req<{ ok: boolean }>('/api/threads/overrides', {
      method: 'POST',
      body: JSON.stringify(body)
    });
  },

  /// 云端写权限（docs/36）：会话级三档总闸 + 实体×动作配表。跟本地权限档位独立。
  /// 没配过 ⇒ 后端回落受控全审核。
  getThreadCloudAccess: (connection: string, threadId: string) => {
    const q = new URLSearchParams({ connection, id: threadId });
    return req<{ ok: boolean; config: CloudAccessConfig }>(
      `/api/threads/cloud-access?${q}`
    );
  },
  setThreadCloudAccess: (
    connection: string,
    threadId: string,
    config: CloudAccessConfig | null
  ) =>
    req<{ ok: boolean }>('/api/threads/cloud-access', {
      method: 'POST',
      body: JSON.stringify({ connection, id: threadId, config })
    }),

  /// 探测某家 ACP agent 的可切换配置档（起短命进程问 agent 本人，60s 内走缓存）。
  /// `configs` 里每档是 model / thought_level / mode …，前端按 id 取用。
  /// `ok:false` = 这家不支持 ACP / 没开开关 / 探测失败 —— 前端据此不画胶囊。
  acpModels: (client: string, connection?: string, threadId?: string) => {
    const q = new URLSearchParams({ client });
    if (connection) q.set('connection', connection);
    if (threadId) q.set('thread', threadId);
    const url = `/api/acp/models?${q.toString()}`;
    const hit = acpModelsOk.get(url);
    if (hit && Date.now() - hit.at < ACP_MODELS_TTL) return Promise.resolve(hit.value);
    const pending = acpModelsPending.get(url);
    if (pending) return pending;
    const task = req<AcpModelsResp>(url)
      .then((v) => {
        if (v.ok) acpModelsOk.set(url, { at: Date.now(), value: v });
        return v;
      })
      .finally(() => {
        acpModelsPending.delete(url);
      });
    acpModelsPending.set(url, task);
    return task;
  },
  /// 改这条会话在 ACP agent 里某一档配置。`configId` = 协议里的真实 id
  /// （`model` / `thought_level`）；`value=null` = 回到 agent 默认。
  setThreadAcpConfig: async (
    connection: string,
    thread_id: string,
    config_id: string,
    value: string | null
  ) => {
    const r = await req<{ ok: boolean }>('/api/threads/acp-model', {
      method: 'POST',
      body: JSON.stringify({ connection, id: thread_id, config_id, value })
    });
    if (r.ok) clearAcpModelsOk();
    return r;
  },

  // ── 执行 ──
  // `thread=1` 只在「选中会话 / 发消息后的第一拍」带 —— 它不随轮询变,拉一次就够。
  run: (
    connection: string,
    run_id: string,
    thread = false,
    /// 带上文时最多拿几轮（界面分页）。省略 = 后端展示上限（30）。
    turns?: number,
    /// `lines: false` = 只要状态（轮询用）：正文由 SSE 负责，别每拍拉整份回来覆盖。
    /// `lean: true` = 连工具调用也不回（5 秒轮询用；工具帧来了再拉完整详情）。
    /// `threadId` = 这条执行属于哪条会话；知道时后端只读那一个历史文件。
    opts?: { lines?: boolean; lean?: boolean; threadId?: string }
  ) => {
    const q = new URLSearchParams({ connection, run_id });
    if (thread) q.set('thread', '1');
    if (thread && turns) q.set('turns', String(turns));
    if (opts?.lines === false) q.set('lines', '0');
    if (opts?.lean) q.set('lean', '1');
    if (opts?.threadId) q.set('thread_id', opts.threadId);
    return req<RunDetail>(`/api/runs?${q}`);
  },
  runList: (connection: string, opts?: { before?: string; limit?: number; thread?: string }) => {
    const q = new URLSearchParams({ connection });
    if (opts?.before) q.set('before', opts.before);
    if (opts?.limit) q.set('limit', String(opts.limit));
    if (opts?.thread) q.set('thread', opts.thread);
    return req<RunPage>(`/api/runs/list?${q}`);
  },
  /// 一轮的**原始输出全文**（`logs/<执行 id>.json`）：只有本机 CLI 终端「已经结束、
  /// 连不上 WS」做静态回放时才按需取一次 —— `/api/runs` 的载荷里故意不带它。
  runOutput: (run_id: string) =>
    req<RunOutput>(`/api/runs/output?${new URLSearchParams({ run_id })}`),
  /// 这一轮派出去的**子代理各自翻过什么**（`GET /api/runs/subagent`，盘上
  /// `logs/<执行 id>-sub.jsonl`）。这是**首帧 / 断线重连的权威快照**；跑动中的逐字
  /// 增量走 `subagentStreamUrl` 那条独立 SSE，别拿这个当打字机用（攒批写盘）。
  runSubagents: (run_id: string) =>
    req<SubRun[]>(`/api/runs/subagent?${new URLSearchParams({ run_id })}`),
  stopRun: (connection: string, run_id: string) =>
    req<{ ok: boolean }>('/api/runs/stop', {
      method: 'POST',
      body: JSON.stringify({ connection, run_id })
    }),
  /// 运行中插话：送进**这一轮**的收件箱，段界注入（不另起一轮、不打断当前动作）。
  /// 轮已结束/正在停止 ⇒ 409 + 一句人话，调用方据此落回正常发送或保留草稿。
  steerRun: (connection: string, run_id: string, text: string) =>
    req<{ ok: boolean }>('/api/runs/steer', {
      method: 'POST',
      body: JSON.stringify({ connection, run_id, text })
    }),
  deleteRun: (connection: string, run_id: string) =>
    req<{ ok: boolean }>('/api/runs/delete', {
      method: 'POST',
      body: JSON.stringify({ connection, run_id })
    }),
  /// 撤回预览（只看不动）：会撤回哪些文件（带 +N/−M）、整段 unified diff、会删几轮对话。
  /// 后端 `RewindBody` 的字段名是 `name` / `id`（不是 `connection` / `run_id`）。
  rewindPreview: (connection: string, run_id: string) =>
    req<RewindPreview>('/api/runs/rewind', {
      method: 'POST',
      body: JSON.stringify({ name: connection, id: run_id, preview: true })
    }),
  /// 真撤回：文件退回这一轮开始前的快照 + 这一轮及之后的对话一起截断。**不可撤销**。
  rewind: (connection: string, run_id: string) =>
    req<{ ok: boolean; files: number; turns: number }>('/api/runs/rewind', {
      method: 'POST',
      body: JSON.stringify({ name: connection, id: run_id })
    }),

  // ── 发消息 ──
  // `workdir` = 新会话的目录（hero 目录选择器选的）；已有会话不用带，后端以会话自己存的为准。
  // `client` = 新会话的客户端（hero 客户端选择器选的）；同 workdir 口径 —— 客户端跟着会话走。
  send: (body: {
    connection: string;
    prompt: string;
    /// 这一轮归到哪条会话（后端必填，轮次按它分文件落盘）。
    thread_id: string;
    full_access?: boolean;
    images?: string[];
    /// 这一轮附带的文件（相对工作目录，按放置顺序）—— **只给记录用**，让气泡能把
    /// 裸路径还原成 chip。模型看到的仍是 prompt 里的路径。
    attachments?: string[];
    /// 输入框里原样（文字 + chip）—— **只给记录用**，气泡按它回显。
    display?: RunDisplay;
    workdir?: string;
    client?: string;
    /// 新会话在 hero 里选的 ACP 配置档（键 = configId，值 = 选中 value）：首条消息落库。
    acp_config?: Record<string, string>;
  }) => req<{ run_id?: string; ok?: boolean }>('/api/run', { method: 'POST', body: JSON.stringify(body) }),

  // ── 授权 ──
  resolveApproval: (connection: string, run_id: string, id: string, allow: boolean) =>
    req<{ ok: boolean }>('/api/approvals/resolve', {
      method: 'POST',
      body: JSON.stringify({ connection, run_id, id, allow })
    }),

  // ── 用户自己仓库的变更（右栏「代码变更」）──
  // `dir` = 会话生效目录；不传 = 后端回落连接的默认目录。
  gitState: (connection: string, dir?: string, scope: GitScope = 'work') => {
    const q = new URLSearchParams({ connection, scope });
    if (dir) q.set('dir', dir);
    return req<GitState>(`/api/git/state?${q}`);
  },
  /// 在这个目录建 git 仓库（用户点「初始化」才走这里），回新的状态。
  gitInit: (connection: string, dir?: string) =>
    req<GitState>('/api/git/init', {
      method: 'POST',
      body: JSON.stringify({ connection, dir })
    }),
  /// 提交工作区**全部**改动（后端 `git add -A`，排除 `.projecty`），回短提交号。
  gitCommit: (connection: string, dir: string | undefined, message: string) =>
    req<{ hash: string }>('/api/git/commit', {
      method: 'POST',
      body: JSON.stringify({ connection, dir, message })
    }),
  /// 推到当前分支的上游（无参数；没配上游会报错）。
  gitPush: (connection: string, dir?: string) =>
    req<{ ok: boolean }>('/api/git/push', {
      method: 'POST',
      body: JSON.stringify({ connection, dir })
    }),
  /// 「多轮对话」：相对会话开始前那棵快照，整条会话累计改了什么。
  /// ⚠️ 快照口径（含被 .gitignore 的文件和未跟踪文件），不是用户仓库的状态。
  sessionDiff: (connection: string, dir?: string) => {
    const q = new URLSearchParams({ connection });
    if (dir) q.set('dir', dir);
    return req<{ diff: string }>(`/api/fs/diff?${q}`);
  },

  // ── 「动态」：这一轮的本机工具调用 + 这把 Key 造成的云端变更 ──
  feed: (connection: string, thread?: string | null) => {
    const q = new URLSearchParams({ connection });
    if (thread) q.set('thread', thread);
    return req<FeedResponse>(`/api/feed?${q}`);
  },
  clearFeed: (connection: string) =>
    req<{ ok: boolean }>('/api/feed/clear', {
      method: 'POST',
      body: JSON.stringify({ connection })
    }),
  pendingChanges: (connection: string, taskKeys: string[] = []) => {
    const q = new URLSearchParams({ connection, status: 'pending' });
    // 后端按逗号分隔的多 key 过滤（一个参数，避免重复键在 serde 下只剩最后一个）。
    if (taskKeys.length > 0) q.set('task_key', taskKeys.join(','));
    return req<{ items: PendingChange[]; ok?: boolean; error?: string }>(
      `/api/pending-changes?${q}`
    );
  },
  pendingChange: (connection: string, id: string) =>
    req<PendingChange & { request_payload?: Record<string, unknown> | null; ok?: boolean; error?: string }>(
      `/api/pending-changes/${encodeURIComponent(id)}?${new URLSearchParams({ connection })}`
    ),
  scheduleImpact: (connection: string, taskKey: string, changeId: string) => {
    const q = new URLSearchParams({ connection, task_key: taskKey, change_id: changeId });
    return req<ScheduleImpact>(`/api/schedule-impact?${q}`);
  },

  // 这一轮改了哪些文件、各多少行 —— 走工作区快照，所以覆盖 `run_command` 重定向 /
  // 脚手架生成 / MCP 工具下载 / 模型自己落盘，不限于 `edit_file` / `write_file`。
  // `reason` 非空 ⇒ 这一轮没快照（没装 git），界面降级成用工具调用记录画清单。
  runFiles: (name: string, runId: string) => {
    const q = new URLSearchParams({ name });
    return req<{ files: RunFile[]; reason: string | null }>(
      `/api/runs/${encodeURIComponent(runId)}/files?${q}`
    );
  },

  // 这一轮的完整改动（清单 + 整段 unified diff）—— 「审阅」面板一次拿齐。
  // 基准同 `runFiles`（这一轮开始前的快照）⇒ 清单里的每一条都能在 diff 里找到。
  runDiff: (name: string, runId: string) => {
    const q = new URLSearchParams({ name });
    return req<{ files: RunFile[]; diff: string; reason: string | null }>(
      `/api/runs/${encodeURIComponent(runId)}/diff?${q}`
    );
  },

  // ── 目录选择 / MCP 接入 ──
  // 系统原生目录框只能由 Rust 进程弹(浏览器的 webkitdirectory 拿不到绝对路径)。
  // 取消 ⇒ `{cancelled:true}`;调不起来 ⇒ `{reason}`(界面据此退回手输)。
  pickDir: (def?: string) =>
    req<{ path?: string; cancelled?: boolean; reason?: string }>('/api/fs/pick-dir', {
      method: 'POST',
      body: JSON.stringify({ default: def ?? null })
    }),
  /// 接入前预演（只读）：改哪个文件、新建还是合并、能不能解析、写什么。
  mcpPlan: (body: {
    client: string;
    api_url: string;
    api_key: string;
    mcp_path?: string | null;
  }) =>
    req<McpPlan>('/api/mcp/plan', {
      method: 'POST',
      body: JSON.stringify(body)
    }),
  configureClient: (body: {
    client: string;
    api_url: string;
    api_key: string;
    mcp_path?: string | null;
  }) =>
    req<{ ok: boolean; message: string }>('/api/clients/configure', {
      method: 'POST',
      body: JSON.stringify(body)
    }),
  // 唤起桌面版客户端（没有命令行入口的那些）：Projecty只写配置 + 打开 App，
  // 人在客户端里人工用Projecty的工具。返回 `{ok:false}` = 没装 / 这个平台还不能唤起。
  openClient: (body: { client: string }) =>
    req<{ ok: boolean; message: string }>('/api/clients/open', {
      method: 'POST',
      body: JSON.stringify(body)
    }),

  // ── 我的任务(右栏「任务」tab) ──
  // scope 跟网页端「我的任务」四个 tab 同一组取值；判据在后端，agentd 只透传。
  myTasks: (connection?: string, scope: 'assignee' | 'reporter' | 'reviewer' | 'all' = 'assignee') => {
    const q = new URLSearchParams({ scope });
    if (connection) q.set('connection', connection);
    return req<{ data: { items: MyTask[] } }>(`/api/my-tasks?${q}`);
  },

  // ── 首屏快报(空会话 hero 的情境卡) ──
  // 后端保证不抛:哪路数据挂了少哪张卡,全空回空数组,前端照常渲染通用引导。
  briefing: (connection?: string) => {
    const q = connection ? `?connection=${encodeURIComponent(connection)}` : '';
    return req<{ ok?: boolean; data?: { cards: BriefingCard[] } }>(`/api/briefing${q}`);
  },

  // ── 项目一览(右栏「项目」tab) ──
  // ⚠️ 跟通知一个约定:上游挂了回 `{ok:false,error}` + HTTP 200(不抛),调用方判 `ok === false`。
  projectsOverview: (connection?: string) => {
    const q = connection ? `?connection=${encodeURIComponent(connection)}` : '';
    return req<{ ok?: boolean; projects?: ProjectOverview[]; error?: string }>(
      `/api/projects${q}`
    );
  },

  // ── 知识库(右栏「知识库」tab) ──
  // ⚠️ 跟项目/通知一个约定:上游挂了回 `{ok:false,error}` + HTTP 200(不抛),调用方判 `ok === false`。
  wikis: (connection?: string, scope: 'project' | 'global' | 'department' = 'project', scopeId?: string) => {
    const q = new URLSearchParams({ scope });
    if (connection) q.set('connection', connection);
    if (scopeId) q.set('scope_id', scopeId);
    return req<{ ok?: boolean; data?: WikiView[]; error?: string }>(`/api/wikis?${q}`);
  },
  wikiHome: (connection?: string) => {
    const q = connection ? `?connection=${encodeURIComponent(connection)}` : '';
    return req<{ ok?: boolean; data?: WikiHome; error?: string }>(`/api/wikis/home${q}`);
  },
  wikiSearch: (keyword: string, connection?: string) => {
    const q = new URLSearchParams({ q: keyword });
    if (connection) q.set('connection', connection);
    return req<{ ok?: boolean; data?: WikiSearchHit[]; error?: string }>(`/api/wikis/search?${q}`);
  },
  wikiContent: (id: string, connection?: string) => {
    const q = connection ? `?connection=${encodeURIComponent(connection)}` : '';
    return req<{ ok?: boolean; data?: WikiContent; error?: string }>(
      `/api/wikis/${encodeURIComponent(id)}/content${q}`
    );
  },
  /// wiki 正文里的附件：后端代理下载后落进工作目录，复用 `/api/fs/read` 的预览管线。
  wikiFilePreview: (id: string, name: string, dir: string, connection?: string) => {
    const q = new URLSearchParams({ dir, name });
    if (connection) q.set('connection', connection);
    return req<{ ok?: boolean; data?: WikiAttachmentPreviewData; error?: string }>(
      `/api/wiki/files/${encodeURIComponent(id)}/preview?${q}`
    );
  },

  // ── 工作空间文件(右栏「文件」tab) ──
  // ⚠️ `dir` 必须是**绝对**工作目录;`path` 是相对它的路径(空 = 根)。
  fsTree: (dir: string, path?: string) => {
    const q = new URLSearchParams({ dir });
    if (path) q.set('path', path);
    // 目录会被外部（Finder / 别的进程）改动 ⇒ 禁缓存，不然点「刷新」拿到的还是旧列表。
    return req<{ path: string; entries: FsEntry[]; truncated: boolean }>(`/api/fs/tree?${q}`, {
      cache: 'no-store'
    });
  },
  fsRead: (dir: string, path: string) => {
    const q = new URLSearchParams({ dir, path });
    // 同上：文件内容会被外部改动，重读要拿到最新的。
    return req<PreviewData>(`/api/fs/read?${q}`, { cache: 'no-store' });
  },
  /// 按文件名搜（`@` 引用面板用）。`q` 空 = 后端给根目录那一层。
  fsFind: (dir: string, q: string) => {
    const s = new URLSearchParams({ dir });
    if (q) s.set('q', q);
    return req<{ path: string; entries: FsEntry[] }>(`/api/fs/find?${s}`);
  },
  /// 工作区搜索：文件名 + 内容（右栏「工作区」侧栏）。
  /// ⚠️ 现扫，不建索引 —— 后端每次带上限地遍历工作目录。
  fsSearch: (
    dir: string,
    q: string,
    opts?: {
      caseSensitive?: boolean;
      regex?: boolean;
      content?: boolean;
      /// 改搜索词 / 关面板时掐掉上一拍 —— 服务端会因此提前结束全盘扫描。
      signal?: AbortSignal;
    }
  ) => {
    const s = new URLSearchParams({ dir, q });
    if (opts?.caseSensitive) s.set('case', '1');
    if (opts?.regex) s.set('regex', '1');
    if (opts?.content === false) s.set('content', '0');
    return req<FsSearchResult>(`/api/fs/search?${s}`, { signal: opts?.signal });
  },

  // ── 云端搜索(⌘K 面板的「项目 / 云端任务」) ──
  // ⚠️ 跟通知一个约定：上游挂了 agentd 回 `{ok:false,error}` + HTTP 200(不抛)，调用方判 `ok === false`。
  search: (q: string, connection?: string) => {
    const s = new URLSearchParams({ q });
    if (connection) s.set('connection', connection);
    return req<CloudSearchResp>(`/api/search?${s}`);
  },
  /// 把浏览器里的真文件（Finder 拖进来的 / `<input type=file>` 选的）落到
  /// 工作目录的 `.projecty/uploads/`。⚠️ 浏览器拿不到磁盘路径，必须先落盘才有相对路径。
  /// 后端字段是 `files`（2026-10-21 之前这里读 `saved` —— 永远是 undefined，
  /// 「上传成功但 chip 不出现」的根因）。
  /// `subdir` 不填（旧调用）⇒ 落隐藏的 `.projecty/uploads/`；填了（目录栏往选中目录粘贴，
  /// `''` = 工作目录根）⇒ 落那个看得见的目录，同名自动加后缀不覆盖。
  fsUpload: (dir: string, files: File[], subdir?: string) => {
    const fd = new FormData();
    for (const f of files) fd.append('files', f, f.name);
    const q = new URLSearchParams({ dir });
    if (subdir !== undefined) q.set('path', subdir);
    return fetch(`/api/fs/upload?${q}`, {
      method: 'POST',
      headers: { 'X-Projecty-Token': TOKEN },
      body: fd
    }).then(async (res) => {
      if (!res.ok) {
        const text = await res.text().catch(() => '');
        throw new ApiError(res.status, res.statusText, text.slice(0, 200));
      }
      const j = (await res.json()) as { files?: { name: string; path: string; size: number }[] };
      return { saved: j.files ?? [] };
    });
  },

  /// 输入框「＋」添附件：弹**系统原生多选框**（跟「选择目录」同一套 helper ——
  /// 顶到最前、面板中文），选中的文件由后端复制进 `.projecty/uploads/`。
  /// 三条出路：`files` / `cancelled` / `reason`（这台机器弹不出原生框 ⇒ 调用方回落浏览器文件框）。
  fsAttach: (dir: string) =>
    req<{
      files?: { name: string; path: string; size: number }[];
      cancelled?: boolean;
      reason?: string;
    }>('/api/fs/attach', {
      method: 'POST',
      body: JSON.stringify({ dir })
    }),

  /// 编辑器保存。`expect_mtime` 是打开文件时拿到的 mtime，对不上后端 400（**别自动重试**，
  /// 重试等于强行盖掉别人/助手刚改的内容 —— 提示用户刷新再改）。
  fsWrite: (dir: string, path: string, content: string, expect_mtime: number | null) =>
    req<{ ok: boolean; path: string; mtime: number }>('/api/fs/write', {
      method: 'POST',
      body: JSON.stringify({ dir, path, content, expect_mtime })
    }),
  /// 写**二进制**文件（图表「存成图片」用）。`data` 是纯 base64，不带 `data:` 前缀。
  /// ⚠️ 跟 `fsWrite` 不同，这个**会自己建目录**（导出目标是 `.projecty/exports/`）。
  fsWriteBinary: (dir: string, path: string, data: string) =>
    req<{ ok: boolean; path: string; mtime: number }>('/api/fs/write-binary', {
      method: 'POST',
      body: JSON.stringify({ dir, path, data })
    }),
  /// 新建空文件。`path` 是**含目录前缀**的相对路径（`parent/name`）。
  fsCreate: (dir: string, path: string) =>
    req<{ ok: boolean; path: string }>('/api/fs/create', {
      method: 'POST',
      body: JSON.stringify({ dir, path })
    }),
  /// 新建文件夹。
  fsMkdir: (dir: string, path: string) =>
    req<{ ok: boolean; path: string }>('/api/fs/mkdir', {
      method: 'POST',
      body: JSON.stringify({ dir, path })
    }),
  /// 重命名。`to` 是**不带路径**的新名字。
  fsRename: (dir: string, path: string, to: string) =>
    req<{ ok: boolean; path: string; from: string; to: string }>('/api/fs/rename', {
      method: 'POST',
      body: JSON.stringify({ dir, path, to })
    }),
  /// 删除（文件/目录都行，目录连带内容）。**没有回收站**，界面上必须先问过人。
  fsDelete: (dir: string, path: string) =>
    req<{ ok: boolean; path: string }>('/api/fs/delete', {
      method: 'POST',
      body: JSON.stringify({ dir, path })
    }),
  /// 在系统文件管理器里选中这个路径（macOS 的「在 Finder 中显示」）。
  fsReveal: (dir: string, path: string) =>
    req<{ ok: boolean }>('/api/fs/reveal', {
      method: 'POST',
      body: JSON.stringify({ dir, path })
    }),

  // ── 内置助手用的模型（`[assistant]` 是全局一份，不属于任何连接） ──
  /// 传 `provider` / `model` = 问「这家这个模型」的能力（设置页正在编辑、还没保存时用）。
  assistantModel: (q?: { provider?: string | null; model?: string | null }) => {
    const qs = new URLSearchParams();
    if (q?.provider) qs.set('provider', q.provider);
    if (q?.model) qs.set('model', q.model);
    const tail = qs.toString();
    return req<AssistantModel>(`/api/assistant/model${tail ? `?${tail}` : ''}`);
  },
  assistantModels: () => req<AssistantModels>('/api/assistant/models'),
  assistantProviders: () => req<AssistantProviders>('/api/assistant/providers'),

  // ── 设置界面（`SettingsModal.svelte`）──
  /// MCP 插件（Projecty那条 adapter）的本地安装状态。升级由适配器自己被客户端拉起时完成，
  /// 这里只看本地：装没装、版本多少。
  mcpStatus: () => req<McpStatus>('/api/mcp'),
  /// 技能·工具页 MCP 列表：现连一遍每条 server，报告通不通 / 几个工具。
  /// 不缓存 —— 保存配置后再调它就是「热重载」。
  assistantMcpServers: () => req<McpServerProbe[]>('/api/assistant/mcp-servers'),
  mcpInstall: (api_url: string) =>
    req<InstallResp>('/api/mcp/install', { method: 'POST', body: JSON.stringify({ api_url }) }),
  /// 预览里选中的段落 ⇒ OfficeCLI 的精确段落路径。
  /// pptx 渲染页的 `data-path` 只到形状 / 组合，段落坐标只有后端能问 OfficeCLI。
  officeLocate: (
    dir: string,
    path: string,
    start: { hint: string; n: number; text: string },
    end?: { hint: string; n: number; text: string }
  ) =>
    req<{ paths: string[] }>('/api/office/locate', {
      method: 'POST',
      body: JSON.stringify({ dir, path, start, end })
    }),
  /// agentd 自己的版本（设置页「当前版本」那一行）。
  version: () => req<VersionResp>('/api/version'),
  /// 拆需求：拆解图打开时只读校验（不落库）。
  decompositionValidate: (connection: string, projectKey: string, plan: DecompPlan) =>
    req<{ data: DecompValidateResp }>(
      `/api/decompositions/validate?connection=${encodeURIComponent(connection)}`,
      { method: 'POST', body: JSON.stringify({ project_key: projectKey, plan }) }
    ),
  /// 人在图上改完成员 / 依赖后确认落库。
  decompositionConfirm: (
    connection: string,
    projectKey: string,
    plan: DecompPlan,
    clientRequestId?: string,
    /// 云端写判定按会话配置（只读档拒写）。受控档**不再**弹门阀：拆解图上的
    /// 「确认建 N 个任务」就是审批本身（2026-11-23 用户报「确认了还有一道门阀」）。
    ctx?: { threadId?: string }
  ) =>
    req<{ data: DecompConfirmResp }>(
      `/api/decompositions/confirm?connection=${encodeURIComponent(connection)}`,
      {
        method: 'POST',
        body: JSON.stringify({
          project_key: projectKey,
          plan,
          client_request_id: clientRequestId,
          thread_id: ctx?.threadId
        })
      }
    ),
  /// 节点成员下拉的数据源；project detail 的 members 由后端按在职过滤。
  projectMembers: (connection: string, projectKey: string) =>
    req<{ data?: { items?: ProjectMember[] } }>(
      `/api/project-members?connection=${encodeURIComponent(connection)}&project_key=${encodeURIComponent(projectKey)}`
    ),
  selfUpdate: () => req<SelfUpdateResp>('/api/self-update', { method: 'POST', body: '{}' }),
  /// 客户端日志尾部（出问题时「看一眼 / 复制给客服」的出口）。
  logs: () => req<LogsResp>('/api/logs'),
  logsOpen: () => req<{ ok: boolean }>('/api/logs/open', { method: 'POST', body: '{}' }),

  // ── 用系统默认浏览器打开(iframe 被 X-Frame-Options 挡住时的出口) ──
  openUrl: (url: string) =>
    req<{ ok: boolean }>('/api/open-url', { method: 'POST', body: JSON.stringify({ url }) }),

  // ── 用这条连接的 API Key 换一张一次性登录票据(「动态」卡片「查看」实体页用) ──
  // ⚠️ 票只活 5 分钟、用一次即焚。绝不把 api_key 交给界面 —— 界面是本机 HTTP 服务,
  //    进了浏览器就会被 devtools / 扩展 / 屏幕共享看走。票的签发/兑换见后端
  //    `modules/auth/agent_ticket.rs`。
  agentTicket: (connection: string) =>
    req<{ ticket: string }>('/api/agent-ticket', {
      method: 'POST',
      body: JSON.stringify({ connection })
    }),

  // ── 内置助手「保存时自动探测」：拿这张表单的 key/host 去端点拉模型名单(不落盘) ──
  assistantProbeModels: (provider: string, apiKey: string, host: string) =>
    req<{
      ok: boolean;
      models?: { id: string; context_window: number | null; max_output_tokens: number | null }[];
      error?: string;
    }>('/api/assistant/probe-models', {
      method: 'POST',
      body: JSON.stringify({ provider, api_key: apiKey, host })
    }),

  // ── 内置助手「测试」：批量实测**表单里**的 key/host/models 哪些真能用 ──
  // ⚠️ 收表单值（设置弹窗改了 key 没保存也能测），后端只把 verified_models 落盘；
  //    `persisted=false` 表示 provider 还没在落盘配置里 ⇒ 前端要把 available 塞进 draft 跟着「保存」走。
  assistantTestModels: (provider: string, apiKey: string, host: string, models: string[]) =>
    req<{ ok: boolean; available: string[]; unavailable: Record<string, string>; persisted: boolean }>(
      '/api/assistant/test-models',
      { method: 'POST', body: JSON.stringify({ provider, api_key: apiKey, host, models }) }
    ),

  // ── 内置助手「生图」区块的测试：实测全局 image_gen 段的模型（真生成一张验证）──
  assistantTestImageGen: (apiKey: string, host: string, models: string[], protocol?: string) =>
    req<{ ok: boolean; available: string[]; unavailable: Record<string, string>; persisted: boolean }>(
      '/api/assistant/test-image-gen',
      { method: 'POST', body: JSON.stringify({ api_key: apiKey, host, models, protocol }) }
    ),

  // ── 内置助手「生视频」区块的测试：提交一个最短任务即算通过（不等出片，1–3 分钟太久）──
  assistantTestVideoGen: (apiKey: string, host: string, models: string[], protocol?: string) =>
    req<{ ok: boolean; available: string[]; unavailable: Record<string, string>; persisted: boolean }>(
      '/api/assistant/test-video-gen',
      { method: 'POST', body: JSON.stringify({ api_key: apiKey, host, models, protocol }) }
    ),

  // ── 右栏终端:在会话生效目录里开一个**独立** shell ──
  // ⚠️ 不是「这次执行自己的 PTY」,是你自己敲命令看现场用的那条。
  // `workdir` = 会话生效目录（任务级）；不传 = 后端回落连接的默认目录。
  termOpen: (connection: string, workdir?: string) =>
    req<{ id: string }>('/api/term/open', {
      method: 'POST',
      body: JSON.stringify({ connection, workdir })
    }),
  termClose: (id: string) =>
    req<{ ok: boolean }>('/api/term/close', { method: 'POST', body: JSON.stringify({ id }) }),

  // ── 工具调用的「允许 / 拒绝」 ──
  // ⚠️ 409 = 这条已经处理过了(工具可能刚超时撤了)—— 调用方当无事发生。
  approvalResolve: (id: string, allow: boolean, remember = false) =>
    req<{ ok: boolean }>('/api/approvals/resolve', {
      method: 'POST',
      body: JSON.stringify({ id, allow, remember })
    }),
  // `ask_user` 的选项卡：用户点了一个选项，把选中的 label 喂回工具。
  askResolve: (id: string, answer: string) =>
    req<{ ok: boolean }>('/api/ask/resolve', {
      method: 'POST',
      body: JSON.stringify({ id, answer })
    }),
  // 全局「等你答」队列：不分当前选中的那一轮，进程里所有挂着等确认 / 等回答的条目。
  // ⚠️ 只读，不取走 —— 答复走上面两个 resolve。
  pendingAsks: () => req<{ items: PendingAsk[] }>('/api/pending'),

  // ── 助手要「看一眼右侧浏览器」（browser_probe）──
  // GET **不取走**：工具协程还挂在通道上等回话，所以界面自己按 id 去重；
  // 交活走 `browserResolve`，409 = 工具那边已经等超时撤单，当无事发生。
  browserCmds: () => req<{ items: BrowserCmd[] }>('/api/browser/cmds'),
  browserResolve: (id: string, result: string) =>
    req<{ ok: boolean }>('/api/browser/resolve', {
      method: 'POST',
      body: JSON.stringify({ id, result })
    }),

  // ── 助手起的常驻进程（dev server 之类） ──
  backgroundStop: (id: string) =>
    req<{ ok: boolean }>('/api/background/stop', {
      method: 'POST',
      body: JSON.stringify({ id })
    }),
  /// 停掉**并删掉**这条后台任务（条幅上那个删除 icon）。`stop` 只杀进程，
  /// 记录还要在列表里躺 10 分钟（`background.rs::KEEP_DONE`），这里连记录一起摘掉。
  backgroundRemove: (id: string) =>
    req<{ ok: boolean }>('/api/background/remove', {
      method: 'POST',
      body: JSON.stringify({ id })
    }),
  // 只给「前台超时转后台」的管道任务做只读回退；正常后台任务是 PTY，走下面的 ws。
  // 任务被清掉时后端回 `{ok:false,error}`（HTTP 200）—— 调用方要判 `ok`。
  backgroundLog: (id: string) =>
    req<BackgroundLog>(`/api/background/log?id=${encodeURIComponent(id)}`),

  // ── 站内通知（铃铛） ──
  // ⚠️ 上游挂了 agentd 回 `{ok:false,error}` + HTTP 200（不是 4xx/5xx）⇒ 不会抛异常，
  //    调用方要判 `ok === false`。
  notifications: (connection: string, opts?: { unreadOnly?: boolean; page?: number; pageSize?: number }) => {
    const q = new URLSearchParams({ connection });
    if (opts?.unreadOnly) q.set('unread_only', 'true');
    q.set('page', String(opts?.page ?? 1));
    q.set('page_size', String(opts?.pageSize ?? 20));
    return req<NotificationPage>(`/api/notifications?${q}`);
  },
  notificationsUnread: (connection: string) => {
    const q = new URLSearchParams({ connection });
    return req<NotificationCount>(`/api/notifications/unread-count?${q}`);
  },
  notificationsRead: (id: string, connection: string) => {
    const q = new URLSearchParams({ connection });
    return req<NotificationPage>(`/api/notifications/${encodeURIComponent(id)}/read?${q}`, {
      method: 'POST',
      body: '{}'
    });
  },
  notificationsReadAll: (connection: string) => {
    const q = new URLSearchParams({ connection });
    return req<NotificationPage>(`/api/notifications/read-all?${q}`, {
      method: 'POST',
      body: '{}'
    });
  },

  // ── 群机器人「群绑定」下拉 ──
  // ⚠️ 跟通知一个约定：上游挂了回 `{ok:false,error}` + HTTP 200（不抛），调用方判 `ok === false`。
  // 群列表收**表单值**（设置弹窗改了 App ID/Secret 还没保存也能拉）。
  imChats: (appId: string, appSecret: string, host: string) =>
    req<{ ok?: boolean; chats?: ImChat[]; error?: string }>('/api/im/chats', {
      method: 'POST',
      body: JSON.stringify({ app_id: appId, app_secret: appSecret, host })
    }),
  imProjects: (connection: string) => {
    const q = new URLSearchParams({ connection });
    return req<{ ok?: boolean; projects?: ImProject[]; error?: string }>(`/api/im/projects?${q}`);
  },

  /// 长连接实时状态（设置页轮询用，永远拿得到所以不用 ok 信封）。
  imStatus: () => req<ImStatus>('/api/im/status'),

  /// 从「被动发现的群」里忘掉一个（企微「发现群」弹窗的删除按钮；这个群再被 @ 会重新进来）。
  imForgetChat: (bot: string, chatId: string) =>
    req<{ ok: boolean }>('/api/im/forget-chat', {
      method: 'POST',
      body: JSON.stringify({ bot, chat_id: chatId })
    }),

  /// 执行记录（最新在前）。传 bot = 只看它；不传 = 全部机器人合并。
  imRuns: (bot?: string, chatId?: string) => {
    const q = new URLSearchParams();
    if (bot) q.set('bot', bot);
    if (chatId) q.set('chat_id', chatId);
    const s = q.toString();
    return req<{ runs: ImRun[] }>(s ? `/api/im/runs?${s}` : '/api/im/runs');
  },

  /// 一个群的融合时间线（`GET /api/im/timeline`）—— 起跑前被拒的派活细条 + 派活执行轮，
  /// 按时刻正序。`bot` 是状态键（飞书裸 app_id / 企微 `wecom:{bot_id}`）。
  imTimeline: (bot: string, chatId: string) => {
    const q = new URLSearchParams({ bot, chat_id: chatId });
    return req<ImTimeline>(`/api/im/timeline?${q}`);
  },

  // ── 定时任务（hub「定时任务」tab）──
  // 写入口唯一：后端 `schedules::create / update / remove_job / run_now`，
  // 跟对话里的 `schedule_*` 工具是同一套。
  schedules: (connection?: string) =>
    req<{ items: Schedule[] }>(
      connection ? `/api/schedules?connection=${encodeURIComponent(connection)}` : '/api/schedules'
    ),
  createSchedule: (body: ScheduleDraft) =>
    req<Schedule>('/api/schedules', { method: 'POST', body: JSON.stringify(body) }),
  updateSchedule: (body: ScheduleDraft & { id: string; enabled: boolean }) =>
    req<Schedule>('/api/schedules/update', { method: 'POST', body: JSON.stringify(body) }),
  deleteSchedule: (id: string) =>
    req<{ ok: boolean }>('/api/schedules/delete', { method: 'POST', body: JSON.stringify({ id }) }),
  /// 立刻试跑一次（拨 `next_run_at`，ticker 30 秒内捞到）。
  runSchedule: (id: string) =>
    req<{ ok: boolean }>('/api/schedules/run', { method: 'POST', body: JSON.stringify({ id }) }),

  // ── 无人值守（hub「无人值守」tab）──
  // 只读这一份；开关 / 客户端都写回配置（`PUT /api/config`，跟机器人卡片一个口径）。
  unattended: () => req<{ items: UnattendedItem[] }>('/api/unattended'),
  /// 无人值守「继续」：整条从头来 —— 清暂停、失败计数、退避和「上次失败」
  /// （后端 `sweep::reset`）。
  /// ⚠️ 不动 `Connection.enabled` —— 暂停是 agentd 的判断，开关是用户的决定。
  resumeUnattended: (connection: string) =>
    req<{ ok: boolean }>('/api/unattended/resume', {
      method: 'POST',
      body: JSON.stringify({ connection })
    })
};

/// `/api/fs/raw` 的地址。⚠️ `<img src>` / `<iframe src>` 带不了自定义头,token 只能走 query。
/// `entry`：文件是 zip 容器（如 .pages）时,从肚子里抠出的条目名（preview.pdf 之类）。
export function fsRawUrl(dir: string, path: string, entry?: string | null): string {
  const q = new URLSearchParams({ dir, path, token: TOKEN });
  if (entry) q.set('entry', entry);
  return `/api/fs/raw?${q}`;
}

/// 工具**当时读到的那张图**（`ToolCallRecord.image`）。
///
/// ⚠️ 路径不在 URL 里：只给「哪一步」，由后端按这轮执行记下的那条路径现读现给。
/// 所以它既能读工作目录里的图，也能读会话调试目录（截图脚本产物）里的绝对路径，
/// 又不会变成「给 token 就能读全盘」。同样是 `<img src>`，token 只能走 query。
export function runMediaUrl(connection: string, runId: string, callId: string): string {
  const q = new URLSearchParams({
    name: connection,
    run_id: runId,
    call: callId,
    token: TOKEN
  });
  return `/api/runs/media?${q}`;
}

/// SSE 地址。⚠️ `EventSource` **不能带自定义头**,token 只能走 query(`ui.rs` 里就这么收的)。
export function streamUrl(connection: string, run_id: string): string {
  const q = new URLSearchParams({ token: TOKEN, connection, run_id });
  return `/api/runs/stream?${q}`;
}

/// 子代理步骤的逐字流地址（独立通道，不混进主回复流，见 `ui.rs::subagent_stream`）。
export function subagentStreamUrl(connection: string, run_id: string): string {
  const q = new URLSearchParams({ token: TOKEN, connection, run_id });
  return `/api/runs/subagent-stream?${q}`;
}

/// 终端 WebSocket 地址。同样带不了自定义头 ⇒ token 走 query(后端 `term_ws` 就校验 `q.token`)。
/// `id` 是 `POST /api/term/open` 返回的那个 PTY 会话 id。
export function termWsUrl(id: string): string {
  const q = new URLSearchParams({ token: TOKEN, run_id: id });
  const proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
  return `${proto}//${location.host}/api/term/ws?${q}`;
}

/// 后台任务（真终端方式起的）的 WebSocket 地址。协议跟 `termWsUrl` 完全一样，
/// 只是后端从 `background` 注册表里取会话，关掉 tab 不会杀掉进程。
export function backgroundWsUrl(id: string): string {
  const q = new URLSearchParams({ token: TOKEN, id });
  const proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
  return `${proto}//${location.host}/api/background/ws?${q}`;
}

// 类型从 types.ts 转出,调用方一个入口
export type { RunRecord, RunBrief, RunDisplay, RunChip, RunSteer, RunDetail, RunPage, RunFile, RunOutput, SubRun, SubStep, SubStepEvent, RewindPreview, Thread, ImThreadItem, ImOrphanItem, ThreadTurn, LiveLine, LiveEvent, LiveSnapshot, StreamEvent, Snapshot, ConnectionStatus, ToolCallRecord, TraceSpan, Artifact, ContextUsage, ApprovalInfo, CloudWritePreview, CloudWritePreviewField, CloudWritePreviewItem, PendingAsk, BrowserCmd, BackgroundTask, BackgroundLog, NotificationItem, NotificationPage, NotificationCount, AssistantModel, AssistantModels, AssistantProviders, SkillInfo, SkillDetail, Trigger, PendingChange, DiffDisplayItem, ToolEvent, FeedResponse, ScheduleImpact, Diagnostics, DiagRun, DiagTool, DiagToolStat, SearchStat, PtyStats } from './types';
// CloudAccess* 类型定义在本文件顶部（不在 types.ts）。
export { isSnapshot, isEnd, isDelta, runState } from './types';
