//! `projecty` 配置：默认读 `~/.projecty/projecty.toml`（`--config` 可覆盖）。
//!
//! ```toml
//! api_url = "http://localhost:8080"        # 顶层默认；单个 connection 可覆盖
//! # web_url = "http://localhost:5173"      # 可选：界面地址（留空 = 用 api_url）
//!
//! [[connection]]
//! name    = "我的开发机"                    # 用途标签，只进日志与状态文件名
//! api_key = "proj_abc..."                  # ⚠️ 建议单独建一把，别和 IDE 里那把共用
//! enabled = true                           # 可选：是否自动执行。false = 照收事件但不跑命令
//!
//! # [assistant]                            # 可选：内置助手（Projecty Agent）的模型配置
//! # active_provider = "deepseek"           #   当前用哪套（留空 = 第一套已配的）
//! # active_model    = "deepseek-chat"      #   当前用哪个模型（留空 = 探测到的第一个）
//!
//! # [assistant.keys.openai]                # 每个 provider 一把 key（可配多套）
//! # api_key = "sk-..."
//! # # host = "https://my-gateway.internal" #   可选：留空 = 官方默认
//!
//! # [assistant.keys.deepseek]
//! # api_key = "sk-..."
//!
//! # [[assistant.mcp_servers]]            # 可选：内置助手要连的 MCP server（可多条）
//! # name    = "projecty"                 #   标签，只进日志
//! # command = "/Users/你/.projecty/bin/projecty-mcp" # 怎么起这个 server（stdio，写绝对路径）
//! #   ⚠️ 身份（PROJECTY_API_KEY/URL）不写进 env —— 跟着触发这次执行的连接走（多连接不串身份）
//! ```
//!
//! ⚠️ **配置里没有「订阅哪些事件」这一项，这是故意的。**
//! 「该不该动手」由**后端内置**（`agent_channel::service::actionable_notification` 只把
//! 「轮到我了」的事件发下来），运行器**收到什么就做什么**。用户不需要、也不该在这里
//! 重配一遍「我是谁 / 我该管哪些事」—— 一个连接就是一把 API Key 的身份映射。
//!
//! ⚠️ `run`（填了才生效）**不经过 shell**：按空格/引号切成 argv 后直接 exec。所以
//! `{{...}}` 的取值不会被 shell 解释，任务标题里带 `; rm -rf ~` 也只是普通文本。

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

/// 内置默认服务器地址：本地开发 / 自托管的默认端口（backend `PROJECTY_BIND_PORT` 默认 8080）。
/// 界面上**不给**输入框 —— 要换服务器就改 `projecty.toml` 顶层 `api_url`（运行器盯文件改动，
/// 保存即生效）；走安装脚本时会把「你下载它的那台服务器」地址预填进首次配置。
pub const DEFAULT_API_URL: &str = "http://localhost:8080";

fn default_api_url() -> String {
    DEFAULT_API_URL.to_owned()
}

/// 某个连接实际该用的服务器地址 —— **唯一出口**（`runner::run_connection` 与
/// `ui::self_update` 都走它）。
///
/// 连接级 `api_url` 优先，否则回落**顶层** `Config.api_url`；顺手去掉首尾空白与末尾的 `/`
/// （拼 `{base}/api/…` 时多余的斜杠会拼出 `//api`）。
///
/// ⚠️⚠️ **别写成 `conn.api_url.clone().unwrap_or_default()`**：`api_url` 正常是写在**顶层**的，
/// 连接级只是**可选覆盖** ⇒ 兜空串会让「自我更新」永远报「服务器地址没填」（2026-10-12 实测踩到）。
/// 两边都空 ⇒ 回落**内置默认** [`DEFAULT_API_URL`]，不会再返回空串。
pub fn resolve_api_url<'a>(conn: &'a Connection, top_level: &'a str) -> &'a str {
    let v = conn
        .api_url
        .as_deref()
        .unwrap_or(top_level)
        .trim()
        .trim_end_matches('/');
    if v.is_empty() { DEFAULT_API_URL } else { v }
}

/// 拼出「基址 + 逐段路径 + 查询」的完整地址 —— 转义**全仓只在这次**。
///
/// 为什么不让调用点自己 `format!`（2026-10-30 改的，之前正因如此漏了编码）：
/// - `path_segments_mut().push()` 按**路径段**编码，段里的 `/` 变成 `%2F`、`.` 变成
///   `%2E` ⇒ 传 `../../admin` 进来也跳不出 `/api/v1/tasks/` 这个前缀。以前拼字符串
///   时，`url` 解析会把 `..` 折叠掉 —— 这条代理带着连接的 `X-API-Key`，等于能 GET
///   后端任意路径。
/// - `query_pairs_mut().append_pair()` 按**键值**编码，值里的 `&` / `#` 不会把查询拆成
///   两个参数、也不会把后半截变成 fragment（截断的 id 后端只会静默算错）。
pub fn join_url(
    base: &str,
    segments: &[&str],
    query: &[(&str, &str)],
) -> Result<reqwest::Url, String> {
    let mut url = reqwest::Url::parse(base).map_err(|e| format!("服务器地址不对：{e}"))?;
    url.path_segments_mut()
        .map_err(|_| "服务器地址不能是这种形式（比如 mailto:）".to_owned())?
        .extend(segments);
    if !query.is_empty() {
        url.query_pairs_mut().extend_pairs(query.iter().copied());
    }
    Ok(url)
}

fn default_max_concurrent() -> usize {
    4
}
fn default_wait_secs() -> u64 {
    25
}
/// 默认**关闭**：手动模式 —— 收到事件**不自动跑**，只给提示音；事件留在后端通知表里，
/// 人在消息通知面板里看到、自己拖进输入框或用 `@` 引用。要自动执行是**显式**打开开关。
fn default_enabled() -> bool {
    false
}

/// 默认**打开**：保持历史行为（agentd 沿用系统代理）。
///
/// ⚠️ 别图省事把它改成 `false`：靠系统代理才能连上模型端点的人（OpenAI 这类）
///    会**突然连不上**，而他们的配置文件里一个字都没改。
///    真正必须修的那条（环回地址不走代理）跟这个开关无关，见 `use_system_proxy`。
fn default_true() -> bool {
    true
}

/// 全局并发默认**自动定档**（`0` = 让 `hostinfo` 按本机内存和核数推）。
///
/// 以前这里是写死的 10，但那是个拍脑袋的数：每个 agent 都是一个几百 MB 的真进程，
/// 8G 的机器跑到第三个就开始 swap，64G 的机器又白白空着额度（2026-11-04 用户：
/// 「可能需要针对用户电脑的情况自适应 global_max_concurrent」）。
/// 现在：不写 = 自动；写一个正整数 = 用户说了算。
///
/// ⚠️ 这道闸存在的理由**只有内存**。它不是 API 限流器：执行走哪个 CLI、用哪把 Key
///    是会话层面的事，进程这一层看不见（同 `global_max_concurrent` 字段上的注释）。
fn default_global_max_concurrent() -> usize {
    0
}

/// 自更新配置。全部字段可省 —— 省略即用默认（官方更新通道开）。
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct UpdateConfig {
    /// `stable`（默认）= 官方更新通道开；`off` = 关掉自动检查。手动「检查更新并升级」不受影响。
    #[serde(default = "default_update_channel")]
    pub channel: String,
    /// 更新清单地址。留空 = 用编译期内置的默认地址（release.sh 注入）。
    #[serde(default)]
    pub manifest_url: String,
}

fn default_update_channel() -> String {
    "stable".to_owned()
}

/// 一条连接的**工作目录当前不可用** —— 软提示，不是配置错误（2026-11-23）。
///
/// 目录是外部可变状态：用户随时可能在 Finder 里删掉 / 移走它。这类问题只让**那一条**连接的
/// 工作台 / 无人值守 / 定时任务用不了，不该让整份配置读不了、把所有连接和所有配置页一起
/// 拖垮。所以配置校验不拦它（见 [`Config::validate_connections`]），只在这里报出来给体检、
/// 日志和界面标注用。
#[derive(Debug, Clone, Serialize)]
pub struct WorkdirProblem {
    pub connection: String,
    pub workdir: String,
    pub reason: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Config {
    /// 后端地址。单个 `connection` 可用自己的 `api_url` 覆盖。
    #[serde(default = "default_api_url")]
    pub api_url: String,
    /// 前端**界面**地址（可选）。留空 = 就用后端地址（正式部署两者同源）。
    ///
    /// 只有「界面和 API 不在同一个地址」时才需要填，典型是**本地开发**：
    /// API 跑在 `:8080`、界面跑在 vite 的 `:5173`。正式部署里后端把前端挂在 `/`，
    /// 两者同源，留空就对。
    ///
    /// ⚠️ 只影响界面里「点卡片跳到实体页」拼出来的链接，不影响任何请求走哪里。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_url: Option<String>,
    /// 是否让 agentd 走**系统代理**（macOS 上就是 ClashX / Surge 这类）。
    ///
    /// - `true`（默认）：沿用系统代理。只**追加**一条豁免 —— 环回地址不走代理。
    /// - `false`：整个进程一个代理都不走（`NO_PROXY=*`）。
    ///
    /// ⚠️⚠️ **环回地址（`localhost` / `127.0.0.1` / `::1`）永远不走代理**，跟这个开关无关：
    ///     本机地址走代理没有任何意义，而 reqwest 在 macOS 上读系统代理时**不读例外清单**
    ///     ⇒ 不豁免的话「连 localhost」也会被丢给 ClashX，代理按 IPv4 去连、
    ///     后端却只监听 IPv6 时，会秒回一个 body 为空的 `502 Bad Gateway`
    ///     （2026-10-15 实测，见 `net` 模块头）。
    ///
    /// ⚠️ 这是**进程级**开关（底层就是一个环境变量），因为它还得盖住内置助手连模型的
    ///     那个 client 和 agentd 拉起来的子进程 —— 所以放顶层，不做成「每个连接一个」。
    /// ⚠️⚠️ 必须写在**任何 `[[connection]]` 之前** —— TOML 的规矩：一旦开了表，后面的裸键
    ///     就归那张表了，写在文件末尾会被当成 `connection.use_system_proxy` **静默忽略**
    ///     （2026-10-15 实测踩到：配置里明明写着 `false`，日志里还是 `use_system_proxy=true`）。
    #[serde(default = "default_true")]
    pub use_system_proxy: bool,
    /// 全局并发上限：**所有连接合计**最多同时跑几个 agent（自动执行 + 工作台 + 定时任务
    /// + 群机器人全算在一起）。
    ///
    /// **它只是内存闸，不是配额，也不是限流。** 每连接的 `max_concurrent` 闸的是
    /// 「这条连接」，可机器只有一台 —— 3 条连接各配 4 就是 12 个真进程（几百 MB 一个），
    /// 内存先撑不住。这道闸就是给「合起来别超过这台机器」兜底的。
    ///
    /// ⚠️ 别拿「同一个 API Key 会撞端点速率限制」来给它找理由（2026-11-04 用户否掉了）：
    ///    连接可以不配 API Key（走本地 CLI 客户端），会话也可以一条用内置助手、另一条
    ///    用本机某个 CLI —— 每条执行到底走哪个后端、用谁的凭据，是**会话**决定的，
    ///    进程这一层根本看不见，也就没有资格按「Key 的数量」去限流。
    ///
    /// - `0`（**默认**）= 自动：按本机内存和核数推（见 [`crate::hostinfo::auto_global_limit`]）。
    ///   但**不会低于**单条连接显式配的 `max_concurrent`（见 [`Self::effective_global_limit`]）——
    ///   用户手写的那个数必须真的生效。
    /// - `> 0` = 用户写死的值，不自动调。
    /// - 想**关掉**这道闸就写一个很大的数（比如 999）—— 跟以前一样，设得特别大 ≈ 没闸。
    ///
    /// ⚠️ 同 `use_system_proxy`：裸键，必须写在任何 `[[connection]]` 之前。
    #[serde(default = "default_global_max_concurrent")]
    pub global_max_concurrent: usize,
    /// 提示音总开关：执行完成或失败（两种音色）、有事等回答（ask_user / 确认框）、
    /// 手动模式收到事件，三处共用同一个播放器（`runner::play_notify_sound`）、
    /// 同一道闸 —— 焦点判断在 GUI 侧，正看着窗口一律不响。`false` = 全部静音。
    /// 不写 = `true`。
    ///
    /// ⚠️ 同 `use_system_proxy`：裸键，必须写在任何 `[[connection]]` 之前。
    #[serde(default = "default_true")]
    pub notify_sound: bool,
    /// **自更新**。助手默认从官方发布源检查更新 —— 员工电脑本来就要
    /// 上网，这条通道不破坏「服务器零外部依赖」原则（服务器升级走离线包/更新中心）。
    /// 连不上官方发布源 时自动回落：设置页「检查更新并升级」仍从客户服务器下载。
    ///
    /// ⚠️ 同 `use_system_proxy`：裸键，必须写在任何 `[[connection]]` 之前。
    #[serde(default)]
    pub update: UpdateConfig,
    #[serde(default)]
    pub connection: Vec<Connection>,
    /// **内置助手**（Projecty Agent）的模型配置。没有外部配置文件 —— agentd 自己跑 agent loop，
    /// 这里放的是「用哪个模型 / 哪个端点 / 哪把 key」。
    ///
    /// ⚠️ 描述的是 **OpenAI 兼容端点**（内网网关 / 本地模型最常见的那一种）。
    #[serde(default)]
    pub assistant: AssistantSettings,
    /// **IM 群聊机器人**（飞书先行）：一条 `[[feishu]]` = 一个机器人（一个飞书自建应用），
    /// 以**用户自己的身份**入驻指定群 —— 被 @ 时读群消息、总结需求、确认后建任务。
    /// 一个身份（连接）可以创建多个机器人；一条都没有 = 不启用（默认）。
    ///
    /// ⚠️ 声明顺序有意义：它是表数组，必须落在所有裸键与 `[[connection]]` 之后
    ///    （见 `saving_keeps_the_proxy_switch_before_the_tables` 那条用例的说明）。
    ///
    /// ⚠️ 兼容：旧的单表写法 `[feishu]` 读进来 = 数组第一条（`de_feishu_bots`），
    ///    保存时永远写回 `[[feishu]]` 数组 —— 保存即迁移。
    #[serde(
        default,
        deserialize_with = "de_feishu_bots",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub feishu: Vec<FeishuConfig>,
    /// **企业微信智能机器人**：一条 `[[wecom]]` = 一个机器人（企微后台「智能机器人」
    /// API 模式 + 长连接，拿 Bot ID + Secret）。能力跟飞书侧对齐：被 @ 时派活建任务、
    /// 定时往群里发项目进展播报。
    ///
    /// ⚠️ 企微智能机器人**没有群历史消息接口**（只收得到 @ 它的那条），所以飞书侧的
    ///    「拉群聊记录做摘要」在企微做不了 —— 玩法是「@ 直接派活」。
    ///
    /// 声明顺序同 feishu：表数组，必须落在所有裸键与 `[[connection]]` 之后。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wecom: Vec<WecomConfig>,
    /// **钉钉群机器人**：一条 `[[dingtalk]]` = 一个机器人（钉钉开放平台企业内部应用，
    /// Stream Mode 长连接）。凭证是 `client_id` + `client_secret`，不需要公网回调地址。
    ///
    /// ⚠️ 钉钉机器人**没有群历史 / 群列表接口**，群只能靠 @ 事件被动发现（同企微）。
    /// ⚠️ 声明顺序同 feishu / wecom：表数组，必须落在所有裸键与 `[[connection]]` 之后。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dingtalk: Vec<DingtalkConfig>,
}

/// 飞书机器人段的双形态反序列化：`[feishu]`（旧单表）→ 一条；`[[feishu]]`（数组）→ 多条。
fn de_feishu_bots<'de, D>(de: D) -> Result<Vec<FeishuConfig>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        One(FeishuConfig),
        Many(Vec<FeishuConfig>),
    }
    match OneOrMany::deserialize(de)? {
        OneOrMany::One(f) => Ok(vec![f]),
        OneOrMany::Many(v) => Ok(v),
    }
}

/// 内置助手的记忆开关。对话记忆按连接隔离，全局记忆所有连接共享。
///
/// 默认两层都开。关掉的一层既不注入提示，也不注册可写的记忆工具；已有文件不会删除，
/// 重新打开开关即可继续用。
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct MemorySettings {
    /// 是否使用这条会话自己的记忆（按会话 id 分文件，换会话就看不到）。
    #[serde(default = "default_true")]
    pub session_enabled: bool,
    /// 是否使用这个连接（一个身份）的记忆，跨会话共用。
    #[serde(default = "default_true")]
    pub connection_enabled: bool,
}

impl Default for MemorySettings {
    fn default() -> Self {
        Self {
            session_enabled: true,
            connection_enabled: true,
        }
    }
}

/// 内置助手的模型配置 —— **按 provider 记 key**，可配多套（OpenAI / Anthropic / DeepSeek …）。
///
/// ⚠️ `api_key` 是**模型提供方**那把 key（OpenAI / 自建网关），**不是**Projecty的 API Key ——
///    Projecty那把走连接上的 `api_key`（拉事件用），两回事。
///
/// 用户 2026-10-20：「内置 agent 用的大模型的 apikey，需要支持多个，对话时输入框下面
/// 的模型选项要显示用户配置了多个 apikey 的所有模型」—— 所以不是「一套 provider」，
/// 是「每个 provider 一把 key，模型下拉跨 provider 并集」。
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct AssistantSettings {
    /// 每个 provider 一把 key（+ 可选 host 覆盖）。key 是 provider id（`openai` / `anthropic`
    /// / `deepseek` / `moonshot` / `qwen` / `zhipu` / `ollama` / `custom:<名字>` …）。
    ///
    /// TOML 形态：
    /// ```toml
    /// [assistant.keys.openai]
    /// api_key = "sk-..."
    /// # host = "https://my-gateway.internal"   # 可选：留空 = 官方默认
    ///
    /// [assistant.keys.deepseek]
    /// api_key = "sk-..."
    /// ```
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub keys: HashMap<String, ProviderKey>,
    /// 当前激活的 provider（`keys` 里的一个 key）。留空 = **第一套已配 key 的 provider**
    /// （按 provider id 字典序，稳定）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_provider: Option<String>,
    /// 当前激活的模型名（`active_provider` 那套下的一个模型 id）。留空 = 该 provider
    /// **探测到的第一个模型**（`/api/assistant/models` 按 id 排序后的第一个）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_model: Option<String>,
    /// 思考强度：`off` / `low` / `medium` / `high` / `max`。
    ///
    /// 留空 = **一个字都不发**，走厂家自己的默认（DeepSeek / GLM / Kimi 这几家默认就是
    /// 开着的，所以「留空」不等于「不想」）。写进来的是界面档位，具体字段名和取值由
    /// `assistant::effort` 按 provider 翻译 —— 各家认的词不一样，配置里只存这一个词。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// **记忆**：对话记忆 / 全局记忆各自的开关（见 [`MemorySettings`]）。
    #[serde(default)]
    pub memory: MemorySettings,
    /// **联网**：搜索后端 + 读网页（见 [`WebSettings`]）。
    ///
    /// ⚠️ 声明在 `mcp_servers` **之前**：后者是数组表（`[[assistant.mcp_servers]]`），
    ///    子表头虽然不会像裸键那样被吞，但排在数组表后面的表头读起来容易让人以为
    ///    它属于最后一个 server —— 顺序按「标量 → 子表 → 数组表」排。
    #[serde(default)]
    pub web: WebSettings,
    /// **生图**（`generate_image` 工具）—— **全局一段**，跟对话 provider 解耦。
    ///
    /// 为什么不挂在 `keys` 里：会话/自动化可以随时切换对话模型（`active_provider` /
    /// `with_model_override`），但「会不会画图」是**手**的能力，不跟着**大脑**换 ——
    /// 换到 DeepSeek 聊天不代表生图也要跟着换。独立一段后，chat 用 A 家、生图用 B 家
    /// 是一句话的事，不比把 B 家配成整套 LLM provider（那还逼人填窗口、还可能把
    /// `active_model` 顶到空）。
    ///
    /// TOML 形态：
    /// ```toml
    /// [assistant.image_gen]
    /// enabled = true                        # 技能·工具页的开关（默认开）
    /// api_key = "sk-..."                    # 独立一把 key（不复用对话 provider 的）
    /// host = "https://…"                    # 生成服务的端点（版本号写在地址里）
    /// models = ["agnes-image-2.5-flash"]
    /// ```
    ///
    /// 解析顺序见 `image_gen::pick_target`；`models` 空 = 工具不注册。
    #[serde(default)]
    pub image_gen: ImageGenSettings,
    /// **生视频**（`generate_video` / `check_video` 工具）—— 全局一段，形状同
    /// [`AssistantSettings::image_gen`]。端点口径见 `video_gen.rs` 模块注释
    /// （Agnes Video：异步任务，提交 → 轮询 → 下载 mp4）。
    #[serde(default)]
    pub video_gen: VideoGenSettings,
    /// 内置助手要连的 MCP server 列表 —— 跟通用 agent 配置里的 `mcpServers` 一个意思：
    /// 每条声明「怎么起一个 stdio server + 注哪些环境变量」，agentd 逐个连上、
    /// 把它们的工具汇进 agent 的工具集。Projecty自己的 `projecty-mcp` 就是其中一条，
    /// 不走任何特殊代码路径。留空 = 一个都不连（退回「只回答问题」）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_servers: Vec<McpServerSettings>,
}

impl AssistantSettings {
    /// 用某个自动化（定时任务 / 群机器人）自己选的 provider / model 覆盖这一轮的全局 active。
    ///
    /// 空白值一律当「没选」—— 跟随全局。两项**各管各的**：只给了模型就只换模型
    /// （自建网关的别名模型常这样用，provider 还是全局那家）。
    pub fn with_model_override(mut self, provider: Option<&str>, model: Option<&str>) -> Self {
        let pick = |v: Option<&str>| {
            v.map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        if let Some(p) = pick(provider) {
            self.active_provider = Some(p);
        }
        if let Some(m) = pick(model) {
            self.active_model = Some(m);
        }
        self
    }
}

/// **联网**（`web_search` / `web_fetch`）—— 全局一份，跟 `[assistant]` 一起存。
///
/// 搜索调度固定为「用户自己的服务 → 无 key 轻量网页结果」。免费通道不经过Projecty，
/// 不保证可用（候选序 Bing 在前：国内直连可达，DDG 在国内被墙、代理出口又会被它
/// 的反爬挑战页拦下，见 `web::FREE_SEARCH`）；连续失败后由工具结果引导用户在对话里
/// 配置服务，不额外弹窗。首版不提供 provider 排序界面。
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WebSettings {
    /// 是否注册 `web_search`。缺省为开；关掉会同时停用自有服务和免费兜底。
    #[serde(default = "default_true")]
    pub search_enabled: bool,
    /// 用户自己的搜索后端。`None` = 免费模式，不再表示「关闭搜索」。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<SearchSettings>,
    /// 读网页（`web_fetch`）—— 默认**开**，零 key 就能用。
    #[serde(default)]
    pub fetch: FetchSettings,
}

impl Default for WebSettings {
    fn default() -> Self {
        Self {
            search_enabled: true,
            search: None,
            fetch: FetchSettings::default(),
        }
    }
}

/// 一个搜索后端。
///
/// `kind = "custom"` 是**通用的自定义请求入口**：请求方式 / 参数名 / 鉴权头 /
/// 结果数组路径 / 三个字段名全可配，用户自己有一个搜索服务就能直接接进来，
/// 不用为它再写代码。留空的项走下面的默认值（默认值是最常见的那套形状）。
///
/// TOML 形态：
/// ```toml
/// [assistant.web.search]
/// kind = "tavily"          # tavily / bocha / custom
/// api_key = "tvly-..."
///
/// # custom 档才用下面这些：
/// base_url = "https://my-search.internal/api"
/// method = "post"                    # get / post（默认 get）
/// query_param = "q"                  # 默认 q
/// auth_header = "Authorization"      # 留空 = 不加鉴权头
/// auth_value = "Bearer xxx"
/// results_path = "data.items"        # 默认 results
/// title_field = "name"               # 默认 title
/// url_field = "link"                 # 默认 url
/// snippet_field = "desc"             # 默认 snippet
/// ```
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct SearchSettings {
    /// `tavily` / `bocha` / `custom`。
    pub kind: String,
    /// API key（`tavily` / `bocha` 用）。`custom` 档走 `auth_header` + `auth_value`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// 请求地址。`custom` 档必填；其它档留空 = 官方地址。
    ///
    /// ⚠️ 这个地址**不过 SSRF 检查** —— 它是用户自己填的，自建服务就在 `127.0.0.1`。
    ///    过检查等于把最常见的用法挡死。要挡的是「模型从网页里抄来的地址」。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// 请求方式：`get`（搜索词拼在 query 上）/ `post`（body 里 `{"<query_param>": "…"}`）。
    /// 留空 = `get`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    /// 搜索词用哪个参数名。留空 = `q`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query_param: Option<String>,
    /// 鉴权请求头名（`Authorization` / `X-Api-Key` …）。留空 = 不加任何鉴权头。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_header: Option<String>,
    /// 鉴权请求头的值（`Bearer xxx` 或裸 key —— 原样发，不自动加前缀）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_value: Option<String>,
    /// 结果数组在响应 JSON 里的位置，点分路径。留空 = `results`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub results_path: Option<String>,
    /// 标题字段名（点分路径也认）。留空 = `title`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_field: Option<String>,
    /// 地址字段名。留空 = `url`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url_field: Option<String>,
    /// 摘要字段名。留空 = `snippet`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snippet_field: Option<String>,
}

/// 读网页（`web_fetch`）。
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FetchSettings {
    /// 关掉 ⇒ 不注册 `web_fetch`（企业内网不许出网 / 就是不想让模型联网）。
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 读取方式：`direct`（直连）/ `jina`（走 Jina Reader）/ `custom`（自己填地址）。
    ///
    /// ⚠️ **为什么不从 `reader_url` 反推**：界面上选「自定义」时地址是允许**先空着**的
    /// （用户刚点进来准备填）。从地址反推会把空地址判成「直连」，下拉自己跳回去
    /// （2026-10-28 用户报「删到最后读取方式变成直连」）。方式必须单独记。
    ///
    /// 留空 = 老配置，按 `reader_url` 推断（有地址 = custom，没地址 = direct）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// `custom` 的 Reader 地址（Jina 用内置地址，不用填）。留空 = 直连。
    ///
    /// ⚠️ 这个地址**不过 SSRF 检查**（用户自己填的，可能就是 `127.0.0.1`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reader_url: Option<String>,
    /// Reader 的 key（可选，走 `Authorization: Bearer`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reader_key: Option<String>,
}

impl Default for FetchSettings {
    fn default() -> Self {
        // 默认开：零 key 就能用，不该逼用户先配任何东西。
        // `mode` 留空 = 按地址推断，老配置读进来行为不变。
        Self {
            enabled: true,
            mode: None,
            reader_url: None,
            reader_key: None,
        }
    }
}

/// 一个 provider 的接入凭证：一把 key + 可选的 host 覆盖。
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ProviderKey {
    /// **模型提供方**那把 key（OpenAI 兼容端点 ⇒ `OPENAI_API_KEY`）。
    pub api_key: String,
    /// Base URL 覆盖（如自建网关 `https://my-gateway.internal/v1`）。留空 = 该 provider
    /// 的官方默认（官方默认也都带版本段，见 `caps::PROVIDERS`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// 用户**想用**的模型名单（表单里手输的 ID + 从模型列表勾选的，2026-10-22 起手输为主：
    /// 网关「别名模型」如 `ark-code-latest` 探测不到，只能手填）。空 = 还没配过。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    /// 「测试」按钮实测**能用**的模型名单（`POST /api/assistant/test-models` 写进来）。
    /// 对话界面的模型下拉**优先出这份**；一次都没测过时回落到 `models`（标未测）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verified_models: Vec<String>,
    /// 上次探测时端点 `/models` **返回的全量名单**（缓存，跟用户想用哪些无关）——
    /// 「从名单挑」弹窗重开时不用再打一次端点。空 = 还没探测过 / 端点没给名单。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub available_models: Vec<String>,
    /// 用户**手动勾选**「能读图」的模型名单（读图能力没有可靠来源，端点不报、
    /// 静态表也只是猜 ⇒ 只信用户勾的）。空 = 都不能读图。
    ///
    /// ⚠️ 生图模型**不配在这里也不配在 `models`** —— 生图是全局能力，见
    /// [`AssistantSettings::image_gen`]（2026-11-16 拍板：生图跟对话 provider 解耦）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vision_models: Vec<String>,
    /// 每个模型的**上下文窗口**（`模型 id → token 数`）—— **执行时唯一的窗口来源**。
    ///
    /// 写进这个 map 就是事实，三个来源都在**配置界面**上发生：
    ///   ① 用户自己填（表单里那个「上下文?」框，保存时必填，缺了不让存）；
    ///   ② 配置时端点报的（`/v1/models` 实测，探测弹窗里先填进表单）；
    ///   ③ 目录里的值（同样先填进表单给用户看，用户确认后才落配置）。
    ///
    /// ⚠️ **加载时不再按目录偷偷补**（2026-11-02 用户：「一切以用户填写的为准」）：
    ///    补进去的数用户在界面上从没见过，那它就是第二份事实源 —— 压缩点、进度条
    ///    会跟着一个猜出来的数走。执行期（`assistant::context_window_of`）这里没有
    ///    就是没有 ⇒ 当场报错点名去哪填，绝不估。
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub model_contexts: HashMap<String, usize>,
    /// 每个模型的**最大输出**（`模型 id → token 数`）—— 跟 `model_contexts` 同一个来源、
    /// 同一套填写规则，但**是另一个数**：上下文是「模型上下文窗口」，这个是「一次回复最多
    /// 出多少」，两者别混（Claude 是 200K / 64K，不是 200K / 200K）。
    ///
    /// 它不影响压缩判据，只用于展示和将来限制请求长度 ⇒ 缺了不拦用户。
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub model_outputs: HashMap<String, usize>,
    /// 每个模型的**上下文预算**（`模型 id → token 数`）——**我们允许自己每步最多发多少上文**。
    ///
    /// 跟 `model_contexts`（模型真实窗口）是两件事：窗口是能力，预算是我愿意花多少。
    /// agent 每次工具调用都重发整份上文，用满窗口既贵又没给压缩留余量。
    /// 压缩线（85%）、进度条满格、记忆注入预算都按**这个数**算。
    ///
    /// 为什么是绝对 token 数而不是「窗口的百分之几」：成本看的是「绝对上文 × 步数」，
    /// 跟窗口大小不成线性 —— 同一个 50% 落在 1M 模型上是 500K（常识性浪费），
    /// 落在 128K 模型上是 64K（刚好）。按比例缩还会**一降全降**，小模型跟着遭殃。
    /// Claude Code 的 `autoCompactWindow` 也是绝对 token、也是 per-model（2026-11-15 调研）。
    ///
    /// 空缺 = 用满窗口（= `model_contexts` 那个数减去回复预留）。超过窗口的值执行时
    /// 夹回窗口以内 —— 那是用户手填的偏好，夹正比报错有用。
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub model_budgets: HashMap<String, usize>,
}

/// **生成类端点**（**生图 / 生视频**）的公共配置段 —— 两类形状完全一致，
/// 各自挂 `[assistant.image_gen]` / `[assistant.video_gen]`，互不感知。
///
/// key / host **只段内自填**（2026-11-16 用户拍板：不复用对话 provider 的配置，
/// 两边各自独立）—— api_key / host 都齐 + `enabled` 开着 ⇒ 工具注册；缺一样 ⇒ 不注册。
///
/// ⚠️ 生成类模型走 `/chat/completions` 直接 400（2026-11-16 实测 Agnes），
/// **严禁**混进任何 provider 的 `models`（对话名单）——选成对话模型每轮必失败。
/// 生成类端点的**协议族**（见 [`GenerativeEndpointSettings::protocol`]）。
/// 各家 API 没有统一标准，但主流服务都能归进这几族；新族 = 加枚举值 +
/// 在 `image_gen` / `video_gen` 里补提交 / 查询分支。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GenProtocol {
    /// OpenAI 形态：生图同步 `POST {host}/images/generations`；生视频任务制
    /// `POST {host}/videos` + `GET {host}/videos/{id}`。OpenAI 官方、各类
    /// OpenAI 兼容中转站（one-api / new-api / 代理站）都归这族 —— **缺省**。
    #[default]
    Openai,
    /// 阿里百炼（DashScope）异步任务族：提交 + `GET /tasks/{task_id}` 轮询，
    /// 状态大写（`SUCCEEDED` / `FAILED`），结果在 `output.results[].url`。
    /// 生图（万相 t2i）与生视频（万相 t2v）端点不同但任务形态一致。
    Dashscope,
    /// MiniMax 海螺：`POST /v1/video_generation` + `GET /v1/query/video_generation`，
    /// 状态首字母大写（`Success` / `Fail` / `Processing` / `Pending`）。
    Minimax,
    /// 硅基流动视频：`POST /v1/video/submit` + `POST /v1/video/status`，
    /// 状态 `Succeed` / `InQueue` / `InProgress` / `Failed`。
    Siliconflow,
    /// 火山方舟（Ark，豆包 / 即梦系）视频：`POST {host}/contents/generations/tasks`
    /// （body 是 `content` 数组）+ `GET …/tasks/{id}` 轮询，状态小写 `queued` /
    /// `running` / `succeeded` / `failed` / `expired`，结果在 `content.video_url`。
    /// host 带 `/api/v3` 版本段。Seedance 生视频走这族；生图 Seedream 是
    /// OpenAI 兼容的（`/images/generations`），走 [`GenProtocol::Openai`]。
    Ark,
}

impl GenProtocol {
    /// 配置里的字符串形态（日志 / 工具回执用）。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Openai => "openai",
            Self::Dashscope => "dashscope",
            Self::Minimax => "minimax",
            Self::Siliconflow => "siliconflow",
            Self::Ark => "ark",
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct GenerativeEndpointSettings {
    /// 工具开关（2026-11-16 拍板：技能·工具页有开关）。关 = 工具不注册，
    /// 模型看不到入口；配置（key / host / models）原样保留，开了就回来。
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// API 协议族（2026-11-16 拍板：平台工具，市面常用的都要接）。各家没有统一
    /// 标准，但能归成少数几族，按族适配提交 / 查询；缺省 `openai`。
    ///
    /// 生图支持：`openai`（同步，`POST {host}/images/generations`，OpenAI 兼容中转
    /// 站 / 硅基流动都走这条）；`dashscope`（阿里百炼异步任务，`image-synthesis` +
    /// `/tasks/{id}` 轮询）。
    ///
    /// 生视频支持：`openai`（`POST {host}/videos` + `GET {host}/videos/{id}`，
    /// OpenAI Sora / OpenAI 兼容代理；Agnes 的自有查询接口是这条的内置回落）；
    /// `dashscope`（百炼万相视频，`video-synthesis` + `/tasks/{id}`）；`minimax`
    /// （海螺，`video_generation` + `query/video_generation`）；`siliconflow`
    /// （`video/submit` + `video/status`）；`ark`（火山方舟 Seedance，
    /// `contents/generations/tasks` + `GET …/tasks/{id}`）。
    #[serde(default)]
    pub protocol: GenProtocol,
    /// 独立的 key —— **不复用**任何对话 provider 的（两边各自独立）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// 独立的 host（如 `https://apihub.agnes-ai.com/v1`，版本号写在地址里）。
    /// ⚠️ `dashscope` 族例外：host 填**站点根**（不带版本段，端点自带
    /// `/api/v1/...` 前缀），key 那格也填百炼 API Key。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// 生成类模型名单（手输为主 —— 探测端点不报类型，发现不了这类模型）。
    /// 空 = 对应工具不注册（`generate_image` / `generate_video` 从工具集里消失）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    /// 「测试」实测**能用**的模型名单（测试端点落盘）。工具选模型优先吃这份，
    /// 没测过回落 `models`。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verified_models: Vec<String>,
}

/// 手写 `Default`：开关**默认开**（derive 会给 `false`，语义反了 —— 缺省 = 可用）。
impl Default for GenerativeEndpointSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            protocol: GenProtocol::default(),
            api_key: None,
            host: None,
            models: Vec::new(),
            verified_models: Vec::new(),
        }
    }
}

impl GenerativeEndpointSettings {
    /// 这一段配没配（models 非空才算）。
    pub fn is_configured(&self) -> bool {
        !self.models.is_empty()
    }

    /// 解析这一段落成 `(展示用名字, api_key, host)`。开关关着 / `models` 空 / key 或
    /// host 缺 ⇒ `None`（对应工具不注册）。
    ///
    /// 2026-11-16 拍板：**不复用对话 provider 的配置** —— key / host 只认段内自填的，
    /// `keys` 表一概不看。名字只用于日志 / 工具回执，恒用 `fallback_name`。
    pub fn resolve_endpoint(&self, fallback_name: &str) -> Option<(String, String, String)> {
        if !self.enabled || !self.is_configured() {
            return None;
        }
        let api_key = self
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())?;
        let host = self
            .host
            .as_deref()
            .map(str::trim)
            .filter(|h| !h.is_empty())?;
        Some((fallback_name.to_owned(), api_key.to_owned(), host.to_owned()))
    }
}

/// 生图段（`[assistant.image_gen]`）—— 旧名别名，`image_gen.rs` 及配置文档沿用。
pub type ImageGenSettings = GenerativeEndpointSettings;
/// 生视频段（`[assistant.video_gen]`）—— 与生图段同形。
pub type VideoGenSettings = GenerativeEndpointSettings;

/// 一条要连的 MCP server（内置助手用）—— 形状照通用 agent 的 `mcpServers` 协议抄：
/// 一个 stdio 命令 + 给它的环境变量。它跟用户自己加的别的 MCP server 地位相同，代码不特殊感知。
///
/// ⚠️ **身份不写进 `env`**：`PROJECTY_API_KEY` / `PROJECTY_API_URL` 由 agentd 拉起 agent 时
///    从「这次执行属于哪个连接」动态注入（多连接各自独立身份）。配置里写了这两个键也会被忽略。
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct McpServerSettings {
    /// 标签，只进日志（连上 / 连不上时报「哪条」用）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// stdio 传输：可执行文件路径。跟 `url` **二选一**（填了 url 就忽略 command）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// 给命令的参数（仅 stdio）。留空 = 不带参数。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// HTTP 传输：MCP server 的 URL（streamable HTTP）。跟 `command` **二选一**。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// HTTP 传输的请求头（如 `Authorization` = `Bearer xxx`）。仅 HTTP。
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub headers: HashMap<String, String>,
    /// 注给子进程的环境变量（仅 stdio，如 `PROJECTY_API_URL` / `PROJECTY_API_KEY`）。
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub env: HashMap<String, String>,
    /// 停用开关（技能·工具页 MCP 卡片上的 Switch）。`true` = 配置留着但这一轮不连。
    /// 不写 = `false`（启用）—— 老配置、以及从别处粘过来的 mcp.json 默认就是启用的。
    /// ⚠️ 用反向字段而不是 `enabled: bool`：Rust 的 `Default::default()` 给 bool 的是 `false`，
    ///    用 `enabled` 会让 `..Default::default()` 构造出来的 spec 全变成「停用」（踩过一次）。
    #[serde(default)]
    pub disabled: bool,
}

/// 一个「身份」= 一把 API Key。运行器以它的名义拉事件、跑命令。
///
/// ⚠️ 一个连接**不等于**一个 agent 客户端：这里的 Key 只用于「拉谁的事件」；
/// agent 进程以什么身份**操作**，由它自己那份 MCP 配置（stdio 里的 `PROJECTY_API_KEY`）决定。
/// 两边配成同一把 Key 才不会串身份 —— 这也是建议「自动化单独一把 Key」的原因。
///
/// 例外是 [`LOCAL_CONN`]：没有 Key 的「本机」作用域 —— 它不是一条真连接，
/// 不落盘、不进运行器，只在没连上Projecty时让本地能力有个落点。
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Connection {
    /// 用途标签，只用于日志与状态文件名（如「我的开发机」「自动化流水线」）。
    pub name: String,
    pub api_key: String,
    /// 覆盖顶层 `api_url`。
    /// ⚠️ 必须 skip：TOML 表示不了 `None`，不跳过序列化会直接报错。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_url: Option<String>,
    /// 同时最多跑几个 agent 进程。默认 4。
    #[serde(default = "default_max_concurrent")]
    pub max_concurrent: usize,
    /// 长轮询挂起秒数（没有新事件时）。默认 25，后端上限 55。
    #[serde(default = "default_wait_secs")]
    pub wait_secs: u64,
    /// 启动时从哪开始。默认 `resume`。
    #[serde(default)]
    pub on_start: OnStart,
    /// 这个连接是否**自动执行**。默认 `false`（手动模式）。
    ///
    /// `false` = **手动模式**：收到事件不自动跑，只给提示音 —— 事件本身留在后端通知表里，
    /// 人在消息通知面板里看到、拖进输入框或用 `@` 引用。游标照常推进，只是等你决定。
    ///
    /// `true` = **自动执行**：定时扫描「我的任务」按 [`UnattendedScope`] 的勾选项挑活干
    /// （状态驱动，事件只做唤醒），执行都在**承接会话**（`unattended_thread`）里 ——
    /// 客户端 / 目录 / 上文都来自那条会话。
    /// 想临时停一下又不想杀进程时用它。
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// 这条连接的**工作目录**（唯一一级 —— 没有「会话级目录」了，2026-10-16 用户拍板
    /// 「只留连接级」：两级目录并存让「在哪跑」每次都要问一遍，而「一条连接聊多个仓库」
    /// 的真实诉求并不存在）。
    ///
    /// 无人值守的自动执行从这里开工；工作台里「新建会话」也直接用它（不再每次选）。
    /// 空着**合法**（= 还没配全：工作台进不去、内置助手拿不到文件工具，使用处各自表达）；
    /// 填了就必须是个真目录（配置校验拦）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workdir: Option<String>,
    /// 这条连接**无人值守**的**承接会话**（`Thread.id`）。
    ///
    /// 用户在「消息通知」面板里开无人值守时自己挑一条会话：事件来了就进这条会话跑。
    /// **客户端、工作目录、上文全部从会话上读**（`Thread.client` / `Thread.workdir` /
    /// 它的历史记录）—— 所以这里不再单独存客户端，「用哪家跑」只有会话一个真值。
    /// `None` = 还没选 ⇒ 无人值守开着也不跑（`runner::dispatch` 跳过并记日志）。
    /// ⚠️ 会话被删了 ⇒ 同样不跑、面板上标红要求重选，**不偷偷重建**（那会造出
    ///    「删了又回来」的会话）。
    ///
    /// ⚠️⚠️ **「一条」是产品定义，不是还没做完的架构（2026-11-04 用户）。永远不要
    ///    把它改成会话池 / 让一条事件去开一条新会话。** 理由不在实现里，在业务里：
    ///    Projecty云端推过来的事件本来就是「一个人手底下的项目任务」，前后必须有上下文 ——
    ///    上次那个任务做到哪了、同一个项目前面聊过什么，全在这条会话的历史里。
    ///    事件 1 落 A、事件 2 落 B，两条都不知道对方干了什么，那不是并行，那是把一个人
    ///    的记忆切成几份。群机器人是「一个群一条会话」、定时任务是「一个 job 一条会话」，
    ///    无人值守是同一个道理的第三个：**它也是一个人**。
    ///    代价是这条连接上自动执行串行 —— 接受它；要并行请用定时任务 / 群 / 工作台多会话。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unattended_thread: Option<String>,
    /// 无人值守**能主动干哪些活** —— 每一项都可勾选、也都可以不勾（见 [`UnattendedScope`]）。
    #[serde(default)]
    pub unattended_scope: UnattendedScope,
}

/// 没连上Projecty时，本地能力挂靠的保留作用域。
///
/// **不是一条真连接**：不写进 `projecty.toml`、不进运行器 / 机器人 / 状态快照 —— 它只是
/// 「本地工作台」的会话 / 记忆 / 定时任务 / 工作目录挂在哪。真连接不许叫这个名字，
/// 否则主键（`threads` / `history` / `schedules` 全按连接名分文件）会撞。
pub const LOCAL_CONN: &str = "本机";

/// 「本机」作用域的工作目录 —— 界面、终端、文件面板、内置助手的文件工具都落在这里。
/// 启动时建一次（`main`），不要求用户在连不上服务器时先挑目录。
pub fn local_workspace() -> std::path::PathBuf {
    crate::projecty_dir().join("workspaces").join(LOCAL_CONN)
}

impl Connection {
    /// 没有身份的本地作用域。字段值跟新建连接保持一致，只有 Key 空着。
    pub fn local() -> Self {
        Self {
            name: LOCAL_CONN.to_owned(),
            api_key: String::new(),
            api_url: None,
            max_concurrent: default_max_concurrent(),
            wait_secs: default_wait_secs(),
            on_start: OnStart::Resume,
            enabled: false,
            workdir: Some(local_workspace().to_string_lossy().into_owned()),
            unattended_thread: None,
            unattended_scope: UnattendedScope::default(),
        }
    }

    /// 有没有Projecty身份 —— 空 Key = 本机作用域，后端代理 / 自动执行 / Projecty MCP 都不该动。
    pub fn connected(&self) -> bool {
        !self.api_key.trim().is_empty()
    }
}

/// 无人值守的「能主动干什么」清单。
///
/// 2026-10-28 用户口径：**都走配置、都能不勾**。默认只勾「待办任务」和「任务里 @我」——
/// 评审 / 进行中 / 文档批注要么是高风险动作，要么是人的半成品，默认不碰。
///
/// 判定是**状态驱动**的：`runner` 定时（以及被事件唤醒时）调 `sweep`，
/// 拉一次云端「我的任务」，按这里的开关挑一条交给 `dispatch`。任务状态本身
/// （待办 → 进行中 → 待评审）就是处理记录，本地不另记账。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct UnattendedScope {
    /// 我负责的**待办**任务（含前置依赖刚完成、刚解锁的）。
    pub todo: bool,
    /// 我负责的**进行中**任务：直接接手干完（人勾了就是授权，不再做额外判断）。
    pub active: bool,
    /// 我**评审**的任务：有人提交评审就去看，给通过 / 打回结论。
    pub review: bool,
    /// 我负责的任务里**有人 @我**（评论提及）—— 事件驱动，进了就处理。
    pub mentions: bool,
    /// **文档**里 @我 / 给我的批注 —— 事件驱动。
    pub docs: bool,
    /// 冷静期（分钟）：任务最后一次变更后等这么久才动手 —— 防误操作（改错了状态，
    /// 人能在 agent 动手前改回来）。`0` = 不等。
    pub settle_mins: u64,
    /// 单轮最长跑多久（分钟）。`0` = 不限制。默认 30（2026-10-31 用户拍板）。
    ///
    /// ⚠️ 无人值守没人看着：CLI 卡在交互提示、工具/网络挂住，这一轮就**永远不结束**；
    ///    而同一会话同时只跑一轮 ⇒ 后面的任务全排死。到点由 `runner` 的 watchdog
    ///    走「停止执行」同一条路径收掉，结束原因写「无人值守单轮超时」。
    pub max_minutes: u64,
}

impl Default for UnattendedScope {
    fn default() -> Self {
        Self {
            todo: true,
            active: false,
            review: false,
            mentions: true,
            docs: false,
            settle_mins: 5,
            max_minutes: 30,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OnStart {
    /// 从「现在」开始 —— 停机期间错过的事件**不补**。
    Now,
    /// 从上次落盘的游标继续 —— 停机期间的事件会**补跑**（可能一次涌出一批）。默认。
    #[default]
    Resume,
}

/// 飞书群机器人配置 —— **本地客户端内嵌**（2026-10-20 拍板：bot 长进现有客户端，
/// 身份 = 下面 `connection` 指名那条连接的 API Key，**不是**单独的机器人服务账号；
/// 模型 = 本机已配的 `[assistant]`；权限边界 = 你本人）。
///
/// 一个身份可以创建**多个**机器人（2026-10-21 用户拍板：机器人以创建时的工作台身份
/// 锁定，之后不可改 —— 想换身份 = 新建一个机器人）。
///
/// ⚠️ **单宿主**：一个飞书应用的事件长连接只能由**一台**客户端接 ——
///    多台机器配同一个 app_id 会互相抢消息（飞书只把事件推给其中一条连接）。
///    家里/公司各有一台的，只在一台上配这个机器人。
///    （同一台机器上两条 `[[feishu]]` 写同一个 app_id = 自己抢自己，校验直接拦。）
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FeishuConfig {
    /// 总开关。默认 true —— 整段都写了就是打算用的；想临时停一下写 `enabled = false`。
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 显示名（界面列表/详情里认它，比如「小朴」）。留空 = 界面回退显示 app_id。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// 飞书开放平台**自建应用**的凭证（https://open.feishu.cn/app 里拿）。
    pub app_id: String,
    pub app_secret: String,
    /// bot 干活用哪条 `[[connection]]` 的身份 —— 写那条连接的 `name`。
    /// **创建时锁定**（= 当时工作台的激活身份），之后不可改；建任务 / 查项目用的就是
    /// 这把你自己的 API Key，所以 bot 能做的事 = 你能做的事。
    pub connection: String,
    /// 私有化部署的飞书域名（留空 = 官方 `https://open.feishu.cn`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// 群派活用哪个客户端跑（`clients.rs` 的 id）。空 = 内置助手。
    ///
    /// ⚠️ 跟定时任务（`Job::client`）**同一套语义**：客户端跟着会话走，这里是「这条机器人
    ///    用哪家」的**真值**；每轮执行前同步进「这个群那条会话」（`threads::set_client`），
    ///    所以改了立刻对**所有群**生效。（无人值守没有这一层：它直接绑用户挑的那条会话，
    ///    客户端就是 `Thread.client`。）
    ///    换家之后旧 CLI 会话 id 自动作废（`resumable_session` 按 `cli_client` 比对），
    ///    正好当第一轮重新开。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    /// 群派活用哪家的模型（provider id，`assistant.keys` 里的一个）。空 = 跟随全局。
    ///
    /// ⚠️ 只在会话是内置助手时有意义（外部 CLI 的模型归它自己管）。跟 `access` 一样
    ///    **改了就生效**：每轮执行前现读，不用等会话重建。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// 群派活用哪个模型（provider 下的模型 id）。空 = 跟随全局。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// 群派活用的**文件访问档位**（`assistant::local::Access`）。空 / 缺省 = 默认权限
    /// （`workdir_write`：敏感文件 / 目录外 / 删东西 / 丢改动要授权 —— 群里没人能点那个框 ⇒ 一律拒）。
    ///
    /// 2026-10-23 用户：三种自动化的权限都可配。跟 `client` 不同，**改了就生效**
    /// （客户端跟着会话走、建完锁死；权限是「这个机器人被授权干什么」，每轮现读）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<crate::assistant::local::Access>,
    /// 机器人在哪些群干活、每个群对应哪个Projecty项目。一条 `[[feishu.group]]` = 一个群。
    ///
    /// ⚠️ **一条都没有是合法的**：机器人照样上线（长连接照跑），只是 @ 了不建任务 ——
    ///    「先把凭证配上跑起来，群绑定后补」是设置界面的正常路径（凭证填了就落盘）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub group: Vec<FeishuGroup>,
}

/// 一个飞书群 ↔ 一个Projecty项目的绑定。
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FeishuGroup {
    /// 飞书群的 chat_id（`oc_` 开头，群设置里或通过 API 拿）。
    pub chat_id: String,
    /// 群名 —— 左栏「这是哪个群」靠它。
    ///
    /// 留空时按平台自动补：钉钉用回调里的 `conversationTitle`、飞书用拉群列表时带回来的
    /// `name`（都落在 `im-chats.json` 这个缓存里，见 `im::state::remember_chat_name`）。
    /// 自动也拿不到 ⇒ 左栏回落显示**会话标题**。
    ///
    /// ⚠️ **绝不显示 `chat_id`**（2026-10-27 用户：「一定不要在列表中直接显示 chatid」）——
    ///    那串 `oc_xxx` / `wr_xxx` 对用户是纯噪音。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,

    /// Projecty项目 id —— 在这个群里 @ 机器人建的任务都进这个项目。
    pub project_id: String,
}

/// 一个企业微信智能机器人（`[[wecom]]`）。
///
/// 凭证在企微后台「智能机器人 → API 模式 → 长连接」里拿（Bot ID + Secret）。
/// 长连接地址固定 `wss://openws.work.weixin.qq.com`，不用公网域名/回调。
///
/// ⚠️ **单宿主**同飞书：一个 Bot 的长连接只能一条在线（新连接会把旧的踢下线，
///    企微侧发 `disconnected_event`），多台机器配同一个 bot_id 会互踢。
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WecomConfig {
    /// 总开关。默认 true —— 整段都写了就是打算用的；想临时停一下写 `enabled = false`。
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 显示名（界面列表/详情里认它）。留空 = 界面回退显示 bot_id。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// 企微智能机器人的凭证（后台「智能机器人」里拿）。
    pub bot_id: String,
    pub secret: String,
    /// bot 干活用哪条 `[[connection]]` 的身份 —— 写那条连接的 `name`。语义同飞书侧。
    pub connection: String,
    /// 群派活用哪个客户端跑（`clients.rs` 的 id）。空 = 内置助手。语义同飞书侧
    /// （`FeishuConfig::client`）—— 两家在这条上**不许有差异**。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    /// 群派活用哪家的模型（provider id）。空 = 跟随全局。语义同飞书侧
    /// （`FeishuConfig::provider`）—— 两家在这条上**不许有差异**。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// 群派活用哪个模型。空 = 跟随全局。语义同飞书侧（`FeishuConfig::model`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// 群派活用的**文件访问档位**。空 / 缺省 = 默认权限。语义同飞书侧
    /// （`FeishuConfig::access`）—— 两家在这条上**不许有差异**。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<crate::assistant::local::Access>,
    /// 机器人在哪些群干活、每个群对应哪个Projecty项目。一条 `[[wecom.group]]` = 一个群。
    ///
    /// ⚠️ 企微没有「列出机器人所在群」的接口 —— chat_id 靠「在群里 @ 一次机器人」
    ///    被动发现（界面下拉会列出发现过的群），也可以手动填。
    /// ⚠️ 一条都没有是合法的（同飞书）：在线只听不干活是合法中间态。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub group: Vec<WecomGroup>,
}

/// 一个企业微信群 ↔ 一个Projecty项目的绑定。
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WecomGroup {
    /// 企微群的 chatid（`wr` 开头的一串；在群里 @ 机器人一次即可被发现，或手动填）。
    pub chat_id: String,
    /// 群名 —— 左栏「这是哪个群」靠它。
    ///
    /// ⚠️ **企微这一项只能手填**：智能机器人的 `aibot_msg_callback` 里只有 `chatid`
    ///    （官方文档 101463 的字段表就没有群名），「获取内部群信息」接口也只返回
    ///    creator / room_create_time / members —— 内部群的群名官方拿不到。
    ///    （客户群有 `externalcontact/groupchat/get`，但那是外部群、且要客户联系权限。）
    ///
    /// 留空 ⇒ 左栏回落显示**会话标题**。**绝不显示 `chat_id`**（2026-10-27 用户明确要求）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,

    /// Projecty项目 id —— 在这个群里 @ 机器人建的任务都进这个项目。
    pub project_id: String,
}

/// 一个钉钉群机器人（`[[dingtalk]]`）。
///
/// 凭证在钉钉开放平台「企业内部应用 → 凭证与基础信息」里拿（Client ID / Client Secret）。
/// Stream Mode 走 `api.dingtalk.com` 换取 WebSocket 接入点，不需要公网域名 / 回调地址。
///
/// ⚠️ **单宿主**同飞书 / 企微：一个 Client ID 的 Stream 连接只有一条能稳定在线，
///    多台机器配同一个会互相抢 / 被踢。
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DingtalkConfig {
    /// 总开关。默认 true —— 整段都写了就是打算用的；想临时停一下写 `enabled = false`。
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 显示名（界面列表/详情里认它）。留空 = 界面回退显示 client_id。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// 钉钉应用的 Client ID（旧称 AppKey）。
    pub client_id: String,
    /// 钉钉应用的 Client Secret（旧称 AppSecret）。
    pub client_secret: String,
    /// 机器人 robotCode。非场景群自建机器人可留空 —— 发消息时回落 `client_id`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub robot_code: Option<String>,
    /// bot 干活用哪条 `[[connection]]` 的身份 —— 写那条连接的 `name`。语义同飞书侧。
    pub connection: String,
    /// 群派活用哪个客户端跑（`clients.rs` 的 id）。空 = 内置助手。语义同飞书侧。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    /// 群派活用哪家的模型（provider id）。空 = 跟随全局。语义同飞书侧。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// 群派活用哪个模型。空 = 跟随全局。语义同飞书侧。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// 群派活用的**文件访问档位**。空 / 缺省 = 默认权限。语义同飞书侧。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<crate::assistant::local::Access>,
    /// 机器人在哪些群干活、每个群对应哪个Projecty项目。一条 `[[dingtalk.group]]` = 一个群。
    ///
    /// ⚠️ 钉钉没有「列出机器人所在群」的接口 —— chat_id（conversationId）靠
    ///    「在群里 @ 一次机器人」被动发现（界面下拉会列出发现过的群），也可以手动填。
    /// ⚠️ 一条都没有是合法的（同飞书 / 企微）：在线只听不干活是合法中间态。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub group: Vec<DingtalkGroup>,
}

/// 一个钉钉群 ↔ 一个Projecty项目的绑定。
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DingtalkGroup {
    /// 钉钉群的 conversationId（`cid…`；群里 @ 一次机器人即可被发现，或手动填）。
    pub chat_id: String,
    /// 群名 —— 左栏「这是哪个群」靠它。
    ///
    /// 留空时按平台自动补：钉钉用回调里的 `conversationTitle`、飞书用拉群列表时带回来的
    /// `name`（都落在 `im-chats.json` 这个缓存里，见 `im::state::remember_chat_name`）。
    /// 自动也拿不到 ⇒ 左栏回落显示**会话标题**。
    ///
    /// ⚠️ **绝不显示 `chat_id`**（2026-10-27 用户：「一定不要在列表中直接显示 chatid」）——
    ///    那串 `oc_xxx` / `wr_xxx` 对用户是纯噪音。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,

    /// Projecty项目 id —— 在这个群里 @ 机器人建的任务都进这个项目。
    pub project_id: String,
}

/// 三家「群 ↔ 项目」绑定**共有的一张脸**。
///
/// 抽出来只为一件事：群里 @ 机器人时「这个群绑了哪个项目」的查找逻辑能只有一份
/// （`im::flow::find_binding`）。以前三家各写一遍 `cfg.group.iter().find(...)`，
/// 钉钉那份给配置里的 `chat_id` 做了 `trim`、另两家没做 —— 手抄群 id 多打一个空格，
/// 在钉钉是正常干活、在飞书 / 企微是「@ 了没反应」。
pub trait GroupBind {
    fn chat_id(&self) -> &str;
}

impl GroupBind for FeishuGroup {
    fn chat_id(&self) -> &str {
        &self.chat_id
    }
}

impl GroupBind for WecomGroup {
    fn chat_id(&self) -> &str {
        &self.chat_id
    }
}

impl GroupBind for DingtalkGroup {
    fn chat_id(&self) -> &str {
        &self.chat_id
    }
}

impl Config {
    /// 只解析、不校验。界面读配置时用它 —— 手改坏的配置也得能打开界面去修。
    pub fn read(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("读不到配置文件 {}", path.display()))?;
        let mut cfg: Self = toml::from_str(&text)
            .with_context(|| format!("{} 不是合法的 TOML 配置", path.display()))?;
        // 最大输出不是必填项，只用于展示 ⇒ 缺的按目录补一次（**上下文窗口不在这里补**，
        // 那个数只认用户在界面上填的，见 `ProviderKey::model_contexts`）。
        cfg.backfill_model_outputs();
        Ok(cfg)
    }

    /// 给**已配的模型**补上目录里的最大输出（只补缺的，不覆盖已有值）。
    ///
    /// 为什么补这个：`model_outputs` 界面上是选填，缺了只是展示不出「最多能回多少」，
    /// 不影响任何预算判断。上下文窗口**故意不在这里**（2026-11-02 用户拍板）：
    /// 它驱动压缩点和进度条，补进去的数用户在界面上没见过，就成了第二份事实源。
    ///
    /// 返回补了几条 —— 调用方据此决定要不要落盘。
    pub fn backfill_model_outputs(&mut self) -> usize {
        let mut filled = 0;
        for key in self.assistant.keys.values_mut() {
            let mut ids: Vec<&String> = key.models.iter().collect();
            ids.extend(key.verified_models.iter());
            for id in ids {
                let known = crate::assistant::caps::limits_known(id);
                if let Some(out) = known.output {
                    if !key.model_outputs.contains_key(id) {
                        key.model_outputs.insert(id.clone(), out);
                        filled += 1;
                    }
                }
            }
        }
        filled
    }

    pub fn load(path: &Path) -> Result<Self> {
        let cfg = Self::read(path)?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// 文件还不存在（全新安装）时给一份空配置 —— 否则用户连界面都打不开。
    pub fn load_or_default(path: &Path) -> Result<Self> {
        if path.exists() {
            Self::read(path)
        } else {
            Ok(Self::empty())
        }
    }

    /// 全新安装（还没有配置文件）时的空配置。
    ///
    /// `pub(crate)`：`/api/status` 读配置失败时拿它兜底 —— 那条接口的主语是运行态，
    /// 不该因为一个编辑到一半的 TOML 就整个 500（额度那几格显示成空，好过面板打不开）。
    pub(crate) fn empty() -> Self {
        Self {
            api_url: default_api_url(),
            web_url: None,
            use_system_proxy: true,
            global_max_concurrent: default_global_max_concurrent(),
            notify_sound: true,
            update: UpdateConfig::default(),
            connection: Vec::new(),
            assistant: AssistantSettings::default(),
            feishu: Vec::new(),
            wecom: Vec::new(),
            dingtalk: Vec::new(),
        }
    }

    /// 按名字取一条连接 —— 「本机」在找不到真连接时合成一份（不落盘）。
    ///
    /// **所有按连接名解析的地方只走这一个口**（执行、终端、文件、定时任务、界面读配置）：
    /// 真连接优先；名字是 [`LOCAL_CONN`] 就回本地作用域。别在调用点各写一套 `find`。
    pub fn connection_for(&self, name: &str) -> Option<Connection> {
        let name = name.trim();
        if let Some(c) = self.connection.iter().find(|c| c.name == name) {
            return Some(c.clone());
        }
        (name == LOCAL_CONN).then(Connection::local)
    }

    /// 给界面看的连接列表：真连接原样，末尾补一条「本机」。
    ///
    /// 本机**不写进配置文件**（`put_config` 会剥掉），所以它在磁盘上永远不存在；
    /// 界面每次读配置都能拿到它，本地会话 / 工作目录才有稳定的落点。
    pub fn with_local(mut self) -> Self {
        if !self.connection.iter().any(|c| c.name.trim() == LOCAL_CONN) {
            self.connection.push(Connection::local());
        }
        self
    }

    /// 运行时状态要认的**全部作用域**：真连接原样 + 末尾那条「本机」。
    ///
    /// 跟 [`Self::with_local`] 是同一份名单，区别只在拿的是 `&self`（状态快照是热路径，
    /// 不该为了补一条本机就整份搬走）。`Status` 按它建名单 —— 本机不落配置，但它的执行
    /// 跟真连接一样要进内存状态，否则运行中那一轮查不到、界面也没有流式输出。
    pub fn runtime_connections(&self) -> Vec<Connection> {
        let mut out = self.connection.clone();
        if !out.iter().any(|c| c.name.trim() == LOCAL_CONN) {
            out.push(Connection::local());
        }
        out
    }

    /// 落盘前剥掉「本机」—— 配置里只留真正的身份。
    pub fn without_local(mut self) -> Self {
        self.connection.retain(|c| c.name.trim() != LOCAL_CONN);
        self
    }

    /// 界面用的「体检」：读 + 只做**每个连接**自己的检查。
    ///
    /// ⚠️ 全新安装、以及刚由 [`Self::write_template`] 落下的模板，天然是 0 个连接 ——
    /// 那不是「配错了」，拿它弹窗只会变成噪音。真正的语法错、某个连接写错，照样报。
    pub fn check(path: &Path) -> Result<Self> {
        let cfg = Self::read(path)?;
        cfg.validate_connections()?;
        Ok(cfg)
    }

    /// [`Self::check`] + 「文件不存在就当空配置」（不是错误）。
    pub fn check_or_default(path: &Path) -> Result<Self> {
        if path.exists() {
            Self::check(path)
        } else {
            Ok(Self::empty())
        }
    }

    /// 配置文件还不存在时落一份**带注释的模板** —— 界面上那个「打开配置文件」得有个
    /// 文件能打开，而且里面得写清楚有哪些字段，不然用户面对的是一张白纸。
    ///
    /// ⚠️ 模板里的 `[[connection]]` 整段是**注释掉**的：写一个真的（假 Key）连接会让
    /// 运行器拿着假 Key 去拉事件、日志刷屏。用户照着抄一段、填上自己的 Key 即可。
    pub fn write_template(path: &Path) -> Result<()> {
        write_atomic(path, TEMPLATE)
    }

    /// 原子写回：先写临时文件再 rename，避免界面保存到一半把配置写坏。
    /// 权限固定 0600 —— 里面有 API Key。
    ///
    /// 用户手写的注释会被搬过来（见 [`inherit_comments`]）—— 以前整份重写，配里那些
    /// 「为什么这么配」的说明一次保存全没了（2026-10-29 审计）。
    pub fn save(&self, path: &Path) -> Result<()> {
        let text = toml::to_string_pretty(self).context("序列化配置失败")?;
        let text = inherit_comments(path, &text);
        write_atomic(path, &text)
    }

    /// 真正生效的全局并发额度：配置写了正整数就用它，写 `0`（或不写）= 按本机自动推。
    ///
    /// **自动值有个地板：不低于单条连接里最大的那个 `max_concurrent`。**
    /// 自动定档看的是内存，可用户手写的连接额度是他自己的判断（他可能全用轻量 CLI）。
    /// 没有这个地板就会出现「我把连接配成 8，实际只能跑 2」—— 写了不生效比不写更糟。
    /// 有了地板，这道闸只会在**多条连接**把额度叠加起来时才出手。
    ///
    /// ⚠️ 所有「装额度」的地方都走它，别直接读 `global_max_concurrent` ——
    ///    否则 `0` 会被当成「零额度」装进信号量，那就是永久卡死。
    pub fn effective_global_limit(&self) -> usize {
        let widest_conn = self
            .connection
            .iter()
            .map(|c| c.max_concurrent)
            .max()
            .unwrap_or(0);
        if self.global_max_concurrent > 0 {
            self.global_max_concurrent
        } else {
            crate::hostinfo::auto_global_limit().max(widest_conn)
        }
    }

    /// 工作目录当前不可用的连接（软提示，不影响配置加载）。
    ///
    /// 目录被删 / 被移走是外部状态变化，不是配置写错 —— 只在体检、日志、界面标注里报出来，
    /// 让用户知道「这条连接的工作台得重新挑个目录」，但**绝不**让整份配置读不了。
    pub fn workdir_problems(&self) -> Vec<WorkdirProblem> {
        self.connection
            .iter()
            .filter_map(|c| {
                let w = c.workdir.as_deref()?;
                workdir_error(w).map(|reason| WorkdirProblem {
                    connection: c.name.clone(),
                    workdir: w.trim().to_owned(),
                    reason,
                })
            })
            .collect()
    }

    /// 把「配了但不会生效」的写法**在启动时**就拦下来 —— 运行器是后台进程，
    /// 静默不干活比启动失败难查得多。
    pub fn validate(&self) -> Result<()> {
        // **零连接合法**：全新安装、以及主动断开全部连接时，界面就以「本机」作用域工作
        // （本地聊天 / 文件 / 终端 / 定时任务照常，只是不连Projecty）。别在这里拦，
        // 否则热重载会在零连接时一直报错，而用户看到的界面明明是好的。
        self.validate_connections()
    }

    /// 逐个连接自己的检查（**不看**「一共有几个连接」）——
    /// [`Self::validate`] 与界面体检 [`Self::check`] 共用这一份。
    pub fn validate_connections(&self) -> Result<()> {
        let mut seen = std::collections::HashSet::new();
        for c in &self.connection {
            if c.name.trim().is_empty() {
                bail!("有 connection 的 name 为空");
            }
            if c.name.trim() == LOCAL_CONN {
                bail!(
                    "connection 名字「{LOCAL_CONN}」是内置的本地工作区保留名，换一个（比如「我的开发机」）"
                );
            }
            if !seen.insert(c.name.clone()) {
                bail!("connection 名字重复：{}", c.name);
            }
            if c.api_key.trim().is_empty() {
                bail!("connection「{}」的 api_key 为空", c.name);
            }
            if c.max_concurrent == 0 {
                bail!("connection「{}」的 max_concurrent 不能为 0", c.name);
            }
            // 工作目录**不参与配置合法性校验**（2026-11-23 用户拍板）：目录是**外部可变状态**
            // —— 用户随时可能在 Finder 里删掉 / 移走它 —— 不是「配置文件写错了」。
            //
            // ⚠️ 以前这里对「填了但目录不存在」bail!，结果一条连接的目录被删 ⇒ 整份
            //    projecty.toml 判坏 ⇒ 启动 / 热重载 / 界面所有配置端点全瘫（用户原话
            //    「删一个目录，所有配置都坏了，太脆弱」）。 blast radius 完全不成比例。
            //
            // 现在目录问题降级成软提示：[`Self::workdir_problems`] 报给体检和界面，配置照常
            // 加载。真正要用目录的地方（工作台 `fs_root` / 无人值守 / 定时任务）各自检查、
            // 各自报错 —— 只影响那一条连接，不再拖垮全局。
            // 空目录同样不拦（2026-10-16 用户拍板：没填 = 还没配全，不是「配置坏了」）。
        }

        // ── 飞书群机器人：「配了但不会生效」的写法当场拦下 ──
        // bot 的身份是「指名一条连接的 API Key」—— 指了个不存在的名字，bot 起来也干不了活，
        // 后台进程静默不干活比启动失败难查得多（跟上面连接校验同一个道理）。
        let mut seen_apps = std::collections::HashSet::new();
        for f in self.feishu.iter().filter(|f| f.enabled) {
            let who = if f.name.is_empty() {
                f.app_id.as_str()
            } else {
                f.name.as_str()
            };
            if f.app_id.trim().is_empty() {
                bail!("[[feishu]]「{who}」开了 enabled，但 app_id 为空");
            }
            if f.app_secret.trim().is_empty() {
                bail!("[[feishu]]「{who}」开了 enabled，但 app_secret 为空");
            }
            if !self
                .connection
                .iter()
                .any(|c| c.name == f.connection.trim())
            {
                bail!(
                    "[[feishu]]「{}」的 connection = \"{}\" 在 [[connection]] 里不存在",
                    who,
                    f.connection
                );
            }
            // ⚠️ 单宿主：同一个 app_id 在本机只能有一条（两条 = 自己抢自己的事件长连接）。
            if !seen_apps.insert(f.app_id.trim().to_owned()) {
                bail!(
                    "两个飞书机器人写了同一个 app_id（{}），请删掉一个",
                    f.app_id
                );
            }
            // ⚠️ 0 条 [[feishu.group]] 不拦：在线只听不干活是合法中间态（见 group 字段注释）。
            //    但「写了半条」（chat_id / project_id 只填一个）必须当场拦下。
            let mut seen_chats = std::collections::HashSet::new();
            for g in &f.group {
                if g.chat_id.trim().is_empty() {
                    bail!("[[feishu]]「{who}」有 [[feishu.group]] 的 chat_id 为空");
                }
                if g.project_id.trim().is_empty() {
                    bail!(
                        "[[feishu]]「{}」群绑定「{}」的 project_id 为空",
                        who,
                        g.chat_id
                    );
                }
                if !seen_chats.insert(g.chat_id.trim().to_owned()) {
                    bail!("[[feishu]]「{}」的群绑定 chat_id 重复：{}", who, g.chat_id);
                }
            }
        }

        // ── 企业微信智能机器人：同一套「配了但不会生效就当场拦」──
        let mut seen_bots = std::collections::HashSet::new();
        for w in self.wecom.iter().filter(|w| w.enabled) {
            let who = if w.name.is_empty() {
                w.bot_id.as_str()
            } else {
                w.name.as_str()
            };
            if w.bot_id.trim().is_empty() {
                bail!("[[wecom]]「{who}」开了 enabled，但 bot_id 为空");
            }
            if w.secret.trim().is_empty() {
                bail!("[[wecom]]「{who}」开了 enabled，但 secret 为空");
            }
            if !self
                .connection
                .iter()
                .any(|c| c.name == w.connection.trim())
            {
                bail!(
                    "[[wecom]]「{}」的 connection = \"{}\" 在 [[connection]] 里不存在",
                    who,
                    w.connection
                );
            }
            // ⚠️ 单宿主：一个 Bot 的长连接只有一条能在线（新的踢旧的），本机两条 = 互踢。
            if !seen_bots.insert(w.bot_id.trim().to_owned()) {
                bail!(
                    "两个企微机器人写了同一个 bot_id（{}），请删掉一个",
                    w.bot_id
                );
            }
            let mut seen_chats = std::collections::HashSet::new();
            for g in &w.group {
                if g.chat_id.trim().is_empty() {
                    bail!("[[wecom]]「{who}」有 [[wecom.group]] 的 chat_id 为空");
                }
                if g.project_id.trim().is_empty() {
                    bail!(
                        "[[wecom]]「{}」群绑定「{}」的 project_id 为空",
                        who,
                        g.chat_id
                    );
                }
                if !seen_chats.insert(g.chat_id.trim().to_owned()) {
                    bail!("[[wecom]]「{}」的群绑定 chat_id 重复：{}", who, g.chat_id);
                }
            }
        }

        // ── 钉钉群机器人：同一套「配了但不会生效就当场拦」──
        let mut seen_clients = std::collections::HashSet::new();
        for d in self.dingtalk.iter().filter(|d| d.enabled) {
            let who = if d.name.is_empty() {
                d.client_id.as_str()
            } else {
                d.name.as_str()
            };
            if d.client_id.trim().is_empty() {
                bail!("[[dingtalk]]「{who}」开了 enabled，但 client_id 为空");
            }
            if d.client_secret.trim().is_empty() {
                bail!("[[dingtalk]]「{who}」开了 enabled，但 client_secret 为空");
            }
            if !self
                .connection
                .iter()
                .any(|c| c.name == d.connection.trim())
            {
                bail!(
                    "[[dingtalk]]「{}」的 connection = \"{}\" 在 [[connection]] 里不存在",
                    who,
                    d.connection
                );
            }
            // ⚠️ 单宿主：一个 Client ID 的 Stream 连接只有一条能稳定在线。
            if !seen_clients.insert(d.client_id.trim().to_owned()) {
                bail!(
                    "两个钉钉机器人写了同一个 client_id（{}），请删掉一个",
                    d.client_id
                );
            }
            let mut seen_chats = std::collections::HashSet::new();
            for g in &d.group {
                if g.chat_id.trim().is_empty() {
                    bail!("[[dingtalk]]「{who}」有 [[dingtalk.group]] 的 chat_id 为空");
                }
                if g.project_id.trim().is_empty() {
                    bail!(
                        "[[dingtalk]]「{}」群绑定「{}」的 project_id 为空",
                        who,
                        g.chat_id
                    );
                }
                if !seen_chats.insert(g.chat_id.trim().to_owned()) {
                    bail!(
                        "[[dingtalk]]「{}」的群绑定 chat_id 重复：{}",
                        who,
                        g.chat_id
                    );
                }
            }
        }
        Ok(())
    }
}

/// 配置/会话里的字符串字段：**trim 后空白 = 没填**。唯一判据。
///
/// ⚠️ 以前每个调用点手写一遍 `map(str::trim).filter(|s| !s.is_empty())`（全仓几十处），
///    漏掉 `trim` 的那几处会把 `" "` 当成填了 —— 目录、客户端、模型都栽过。
///    取值的**优先级**各家不同（会话 → 请求 → 连接），但「什么算没填」必须只有一个答案。
pub fn filled(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|x| !x.is_empty())
}

/// 工作目录当前可不可用 —— **软提示判据**。`None` = 没问题。
///
/// 只给 [`Config::workdir_problems`] 用（启动 / 体检时报告哪条连接的目录没了）。
/// 注意这里**不用于配置合法性校验**：目录是外部可变状态，删了不是配置写错，不能让整份
/// 配置读不了（2026-11-23）。界面「新建会话」选目录是另一条路（`fs_root` 内联 `is_dir`），
/// 那是用户当场要打开一个目录，必须立刻拦 —— 两者语义不同，不必共用。
pub fn workdir_error(w: &str) -> Option<String> {
    if w.trim().is_empty() {
        return None; // 空 = 没填，合法
    }
    if !std::path::Path::new(w.trim()).is_dir() {
        return Some(format!("目录不存在或不是目录：{w}"));
    }
    None
}

/// 原子写盘：先写临时文件再 rename，避免写到一半把配置写坏。权限固定 0600（里面有 API Key）。
/// `save`（界面保存）与 `write_template`（首次落模板）共用这一份。
fn write_atomic(path: &Path, text: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("创建 {} 失败", dir.display()))?;
    }
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text).with_context(|| format!("写入 {} 失败", tmp.display()))?;
    set_mode_600(&tmp);
    std::fs::rename(&tmp, path).with_context(|| format!("替换 {} 失败", path.display()))?;
    set_mode_600(path);
    Ok(())
}

fn set_mode_600(p: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = p;
}

/// 把旧文件里**同一路径上**的注释搬到刚生成的新文本上，其余一律以新文本为准。
///
/// 为什么不能拿 toml_edit 直接改旧文档：旧文档的键顺序是用户手写的，可能正是
/// 「裸键写在 `[[connection]]` 后面」那种**会被 TOML 静默吞掉**的坏顺序
/// （见 `saving_keeps_the_proxy_switch_before_the_tables`）。保存的产物必须按结构体
/// 声明顺序重排 —— 所以是「新文本 + 继承注释」，而不是「旧文本 + 打补丁」。
///
/// ⚠️ 只搬注释，不搬键值：结构体是**唯一事实来源**。旧文件里结构体不认识的键会消失 ——
///    留着它反而会和界面上显示的值打架（用户看到一个值，实际生效的是另一个），
///    比丢一行注释难查得多。
/// ⚠️ 旧文件读不出来 / 不是合法 TOML ⇒ 直接返回新文本：保存不该因为用户手改坏了而失败。
fn inherit_comments(path: &Path, fresh: &str) -> String {
    let Ok(old_text) = std::fs::read_to_string(path) else {
        return fresh.to_owned();
    };
    let (Ok(old), Ok(mut new)) = (
        old_text.parse::<toml_edit::DocumentMut>(),
        fresh.parse::<toml_edit::DocumentMut>(),
    ) else {
        return fresh.to_owned();
    };
    inherit_decor(old.as_table(), new.as_table_mut());
    // 文件末尾的空行 / 注释（`# 改完保存即生效` 这类页脚）。
    new.set_trailing(old.trailing().clone());
    new.to_string()
}

/// 递归：键还在、类型没变 ⇒ 把旧注释（toml_edit 的 decor）盖到新值上。
///
/// ⚠️ 注释挂在哪要看清楚：**键前面**那几行（含文件头说明）挂在 key 的 leaf decor 上，
///    `key = value  # 说明` 的尾注释挂在 value 的 suffix 上，表头 `[x]` 前的说明挂在
///    表自己的 decor 上 —— 三处都得搬，少一处就丢一片。
fn inherit_decor(old: &toml_edit::Table, new: &mut toml_edit::Table) {
    for (mut new_key, new_item) in new.iter_mut() {
        let Some((old_key, old_item)) = old.get_key_value(new_key.get()) else {
            continue;
        };
        *new_key.leaf_decor_mut() = old_key.leaf_decor().clone();
        match (old_item, new_item) {
            (toml_edit::Item::Value(o), toml_edit::Item::Value(n)) => {
                *n.decor_mut() = o.decor().clone();
            }
            (toml_edit::Item::Table(o), toml_edit::Item::Table(n)) => {
                *n.decor_mut() = o.decor().clone();
                inherit_decor(o, n);
            }
            (toml_edit::Item::ArrayOfTables(o), toml_edit::Item::ArrayOfTables(n)) => {
                inherit_table_array_decor(o, n)
            }
            _ => {}
        }
    }
}

/// 表数组（`[[connection]]` / `[[feishu]]` …）：先认出「哪条对哪条」，再递归。
///
/// 按名字认而不是按位置：界面上删掉第一个机器人时，位置整体前移，按位置会把
/// 每条下面的注释全都串到隔壁去。
fn inherit_table_array_decor(old: &toml_edit::ArrayOfTables, new: &mut toml_edit::ArrayOfTables) {
    let mut used = vec![false; old.len()];
    for new_t in new.iter_mut() {
        let Some(i) = match_entry(old, &used, new_t) else {
            continue;
        };
        used[i] = true;
        let Some(old_t) = old.get(i) else { continue };
        *new_t.decor_mut() = old_t.decor().clone();
        inherit_decor(old_t, new_t);
    }
}

/// 表数组条目的身份字段 —— 有哪个用哪个（连接是 `name`，飞书是 `app_id`，企微/钉钉
/// 是 `bot_id`/`client_id`）。都没有（或值被清空）⇒ 退化成「按位置」。
const ENTRY_ID_KEYS: [&str; 5] = ["name", "app_id", "bot_id", "client_id", "id"];

/// 新条目该继承旧条目里的哪一条。
fn match_entry(
    old: &toml_edit::ArrayOfTables,
    used: &[bool],
    new_t: &toml_edit::Table,
) -> Option<usize> {
    for key in ENTRY_ID_KEYS {
        let Some(want) = plain_value(new_t.get(key)) else {
            continue;
        };
        for (i, t) in old.iter().enumerate() {
            if !used[i] && plain_value(t.get(key)).as_deref() == Some(want.as_str()) {
                return Some(i);
            }
        }
    }
    // 认不出来（没写身份字段）⇒ 按顺序取第一条还没被认领的。
    (0..old.len()).find(|i| !used[*i])
}

/// 值的「纯文本」（去掉注释与前后空白）—— 只用来比较，不写回文件。
fn plain_value(item: Option<&toml_edit::Item>) -> Option<String> {
    let mut v = item?.as_value()?.clone();
    v.decor_mut().clear();
    Some(v.to_string())
}

/// 首次「打开配置文件」时落盘的模板。用户拿到的第一份文件就是一份说明书。
const TEMPLATE: &str = r##"# Projecty Agent · 配置文件（projecty.toml）
#
# 改完**保存即生效** —— 运行器每 2 秒看一次这个文件，不用重启、也不用回界面点保存。
# ⚠️ 这里存着 API Key（明文），别把这份文件提交进代码仓库。
#
# 界面上改的「用途标签 / API Key / 自动执行」改的就是这个文件，两边随时可以互相改。

# 后端地址。默认本机 8080；单个连接可以用自己的 api_url 覆盖它。
api_url = "http://localhost:8080"

# 界面地址（可选）。留空 = 跟上面的后端地址一样 —— 正式部署就是这种情况。
# 只有「界面和 API 不在同一个地址」才要填，典型是本地开发：API 在 :8080、界面在 :5173。
# 它只影响界面里「点执行卡片跳到对应页面」拼出来的链接。
# web_url = "http://localhost:5173"

# 要不要走**系统代理**（macOS 上就是 ClashX / Surge 这类）。
# 不写 = true（沿用系统代理）。写 false = 整个进程一个代理都不走。
# ⚠️ 环回地址（localhost / 127.0.0.1 / ::1）**永远不走代理**，跟这个开关无关。
# ⚠️ 如果你的模型端点（[assistant] host）必须靠代理才连得上，就别关它。
# ⚠️ 这一行必须留在**所有 [[connection]] 之前**（TOML 的规矩），写到文件末尾会被静默忽略。
# use_system_proxy = true

# 全局并发上限：**所有连接合计**最多同时跑几个 agent。
# 它只是**内存闸**（每个 agent 是几百 MB 的真进程），不是配额、也不是给模型端点限流 ——
# 每条执行走内置助手还是本地某个 CLI、用哪个凭据，是会话决定的，这一层管不着。
# 连接的 max_concurrent 闸的是「那一条连接」，这道闸的是整台机器。
# 不写 = 0 = **按这台机器的内存和核数自动定档**（建议就这么放着），
# 自动值不会低于单条连接配的 max_concurrent —— 你手写的连接额度一定真的生效。
# 想自己定就写一个正整数（想关掉这道闸就写 999 这种大数）。
# 同样必须留在所有 [[connection]] 之前。
# global_max_concurrent = 0

# 提示音总开关：执行完成、有事等你回答、手动模式收到事件时响的那一声。
# 不写 = true。写 false = 全部静音（设置 → 通知 里也能关）。
# 正看着窗口时本来就不响；同样必须留在所有 [[connection]] 之前。
# notify_sound = true

# 一个 [[connection]] = 一把 API Key = 一个「身份」：以它的名义收事件、跑命令。
# 想加一个就复制下面整段、把行首的 # 去掉，再填上自己的值。
#
# [[connection]]
# name    = "我的开发机"      # 用途标签，只进日志和状态文件名
# api_key = "proj_……"        # ⚠️ 建议单独建一把，别和 IDE 里那把共用
# workdir = "/path/to/repo"  # 工作目录：这条连接的所有执行都在这里跑，
#                            #   含无人值守的自动执行与工作台里的会话。
#                            #   不填 = 这条连接暂不生效（进不了工作台）
# enabled = true             # true = 收到事件自动跑；不写 = 只提醒，等你在界面点执行
#
# 文件访问：无人值守的自动执行恒为「完全访问」（2026-10-18 起，连接上不再有档位开关）；
# 人在工作台里的会话由输入框底栏那枚开关定，默认「默认」档（敏感文件要授权）。
# ⚠️ 手写在配置里的 full_access 行会被忽略 —— 这个字段已经没有了。
#
# 其它可选字段：
#   api_url        覆盖上面的顶层地址
#   max_concurrent 这个连接最多同时跑几个 agent —— **自动执行 + 工作台里的会话一起算**，默认 4
#   wait_secs      没有新事件时长轮询挂起几秒，默认 25
#   on_start       resume（补上停机期间漏掉的，默认）/ now（只看新事件）

# ── 飞书群机器人（可选）──────────────────────────────────────────────
# 一条 [[feishu]] = 一个机器人。配了它，这台客户端就以**你自己的身份**入驻指定飞书群：
# 被 @ 时读群消息、总结需求、确认后建任务到绑定的Projecty项目。
# 身份 = 下面 connection 指名那条连接的 API Key（权限边界 = 你本人，高危照旧走审批）；
# 模型 = 上面 [assistant] 已配的那套。不需要单独的机器人账号。
# 一个身份可以建多个机器人；身份在创建时锁定，想换身份 = 新建一个机器人。
#
# ⚠️ 单宿主：一个飞书应用只能由**一台**客户端接事件 —— 多台配同一个 app_id 会互相抢，
#    同一台机器上两个机器人写同一个 app_id 也会互相抢（校验直接拦）。
# ⚠️ 前提：飞书开放平台建好自建应用（开「机器人」能力 + im:message.group_msg 权限），
#    并把它拉进下面的群。
#
# [[feishu]]
# name       = "小朴"          # 显示名，界面里认它；留空 = 显示 app_id
# app_id     = "cli_……"
# app_secret = "……"
# connection = "我的开发机"     # 上面某条 [[connection]] 的 name
# # host     = "https://open.feishu.cn"   # 私有化部署才要填
#
# [[feishu.group]]
# chat_id    = "oc_……"        # 飞书群的 chat_id
# project_id = "……"           # 这个群绑定的Projecty项目

# ── 企业微信智能机器人（可选）────────────────────────────────────────
# 一条 [[wecom]] = 一个机器人。能力跟飞书侧对齐：被 @ 时派活、确认后建任务到绑定的
# Projecty项目；到点往群里发项目进展播报。身份/模型来源同飞书侧。
# ⚠️ 企微智能机器人没有群历史消息接口（只收得到 @ 它的那条），做不了「群聊摘要」。
# ⚠️ 单宿主：一个 Bot 的长连接只有一条能在线（新的踢旧的），多台配同一个 bot_id 会互踢。
# ⚠️ 前提：企微后台建好「智能机器人」（API 模式 + 长连接），拿到 Bot ID + Secret，
#    并把它拉进下面的群。群的 chatid 不用提前查 —— 在群里 @ 一次机器人就会被发现，
#    界面下拉里直接选。
#
# [[wecom]]
# name       = "小朴"          # 显示名，界面里认它；留空 = 显示 bot_id
# bot_id     = "……"
# secret     = "……"
# connection = "我的开发机"     # 上面某条 [[connection]] 的 name
#
# [[wecom.group]]
# chat_id    = "wr……"         # 企微群的 chatid（@ 一次机器人即可被发现，也可手动填）
# project_id = "……"           # 这个群绑定的Projecty项目

# ── 钉钉群机器人（可选）──────────────────────────────────────────────
# 一条 [[dingtalk]] = 一个机器人。走钉钉 Stream Mode 长连接，不需要公网回调地址；
# 被 @ 时派活建任务到绑定的Projecty项目。身份/模型来源同飞书侧。
# ⚠️ 钉钉没有群历史 / 群列表接口，群只能靠 @ 事件被动发现（界面下拉里选）。
# ⚠️ 单宿主：一个 Client ID 的 Stream 连接只有一条能稳定在线，多台配同一个会互相抢。
# ⚠️ 前提：钉钉开放平台建好「企业内部应用」，开机器人能力，拿到 Client ID / Secret，
#    并把它拉进下面的群。非场景群自建机器人的 robot_code 可以留空（回落 client_id）。
#
# [[dingtalk]]
# name          = "小朴"       # 显示名，界面里认它；留空 = 显示 client_id
# client_id     = "……"
# client_secret = "……"
# # robot_code  = "……"        # 留空 = 用 client_id
# connection    = "我的开发机"  # 上面某条 [[connection]] 的 name
#
# [[dingtalk.group]]
# chat_id    = "cid……"        # 钉钉群的 conversationId（@ 一次机器人即可被发现）
# project_id = "……"           # 这个群绑定的Projecty项目
"##;

/// `~/.projecty/projecty.toml`
pub fn default_config_path() -> std::path::PathBuf {
    crate::home_dir().join(".projecty").join("projecty.toml")
}

/// `~/.projecty/agentd-ingest.json` —— 本机工具上报入口（给 mcp-adapter 认）。
///
/// 为什么不只靠环境变量：Cursor 这类 CLI 起 MCP 子进程时**只给它 mcp.json 里那几条
/// env**，agentd 注入的 `PROJECTY_AGENTD_*` 全被吞掉（2026-10-25 实测：子进程环境里
/// 只有 `PROJECTY_API_URL/KEY`，连 HOME/PATH 都没有）。落一份盘上的入口，适配器读不到
/// 环境变量就按它回连。
pub fn ingest_file_path() -> std::path::PathBuf {
    crate::home_dir()
        .join(".projecty")
        .join("agentd-ingest.json")
}

/// 写上报入口（覆盖旧值：端口 / token 每次启动都会变）。失败只记 warn —— 界面本身不受影响。
pub fn write_ingest_file(url: &str, token: &str, connection: Option<&str>) -> Result<()> {
    let path = ingest_file_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("建目录 {} 失败", dir.display()))?;
    }
    // `connection`：默认连接名。外部 MCP 客户端（Cursor）起子进程时 env 被清，
    // 适配器靠这份文件回连 —— 带上它才能把云端门阀卡归到当前会话（docs/38）。
    let body = serde_json::json!({
        "url": url,
        "token": token,
        "connection": connection.filter(|s| !s.trim().is_empty()),
    });
    // 先写临时文件再 rename：适配器可能正好在读，别让它读到半截 JSON。
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&body)?)
        .with_context(|| format!("写 {} 失败", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // 0600：token 只该本用户读（虽然写口只绑回环，仍不该给同机别的用户拿到）。
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("设 {} 权限失败", tmp.display()))?;
    }
    std::fs::rename(&tmp, &path).with_context(|| format!("落 {} 失败", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 全局并发的 `0` 是「自动定档」，**不是**「零额度」。
    ///
    /// 后者会被 `Status::set_global_limit` 装成 0 个许可 —— 那是永久卡死。
    /// 所以「读配置 → 装闸」之间必须过 `effective_global_limit`（2026-11-04）。
    #[test]
    fn zero_global_limit_means_auto_not_zero_permits() {
        let mut c = Config::empty();
        assert_eq!(c.global_max_concurrent, 0, "不写就该是自动（0）");
        assert!(
            c.effective_global_limit() >= 2,
            "自动定档至少要给 2 个额度，实际 {}",
            c.effective_global_limit()
        );
        c.global_max_concurrent = 7;
        assert_eq!(c.effective_global_limit(), 7, "写死的值要原样生效");
    }

    /// 自动定档**不得低于**单连接的显式额度。
    ///
    /// 否则会出现「我把连接配成 8，实际只跑 2」—— 用户手写的数不生效，比不写更糟。
    /// 这条闸只在多条连接把额度叠加起来时才该出手。
    #[test]
    fn auto_limit_never_squeezes_explicit_connection_limit() {
        let c: Config = toml::from_str(
            "[[connection]]\nname = \"a\"\napi_key = \"k\"\nmax_concurrent = 40",
        )
        .unwrap();
        assert_eq!(c.global_max_concurrent, 0, "没写就是自动");
        assert!(
            c.effective_global_limit() >= 40,
            "自动值把连接额度压住了：{} < 40",
            c.effective_global_limit()
        );
    }

    /// 老配置里手写的值不能被新默认值冲掉。
    #[test]
    fn explicit_global_limit_survives_load() {
        let c: Config = toml::from_str(
            "global_max_concurrent = 10\n[[connection]]\nname = \"a\"\napi_key = \"k\"",
        )
        .unwrap();
        assert_eq!(c.global_max_concurrent, 10);
        assert_eq!(c.effective_global_limit(), 10);
    }

    /// 单轮上限默认 30 分钟；老配置里没有这个键也按默认读（不能变成「不限制」）。
    #[test]
    fn unattended_run_cap_defaults_to_thirty_minutes() {
        assert_eq!(UnattendedScope::default().max_minutes, 30);
        let c: Connection = toml::from_str("name = \"x\"\napi_key = \"k\"").unwrap();
        assert_eq!(c.unattended_scope.max_minutes, 30, "老配置缺键要落默认值");
        let c: Connection = toml::from_str(
            "name = \"x\"\napi_key = \"k\"\n[unattended_scope]\nmax_minutes = 0",
        )
        .unwrap();
        assert_eq!(c.unattended_scope.max_minutes, 0, "0 = 用户明确关掉上限");
    }

    /// 「空白 = 没填」这条判据（目录 / 客户端 / 连接名的取值都靠它）。
    #[test]
    fn blank_is_not_filled() {
        assert_eq!(filled(None), None);
        assert_eq!(filled(Some("")), None);
        assert_eq!(filled(Some("  \t ")), None);
        assert_eq!(filled(Some(" /tmp/x ")), Some("/tmp/x"), "两边空白要去掉");
        assert_eq!(filled(Some("codex")), Some("codex"));
    }

    const OK: &str = r#"
api_url = "http://localhost:8080"

[[connection]]
name = "开发机"
api_key = "proj_x"
client = "codex"
workdir = "/tmp"
"#;

    fn parse(text: &str) -> Result<Config> {
        let c: Config = toml::from_str(text)?;
        c.validate()?;
        Ok(c)
    }

    /// `use_system_proxy` 的两条路都不能把用户的 `false` 悄悄改掉：
    /// 运行器读 TOML，界面保存走 JSON（`PUT /api/config`）。
    #[test]
    fn the_proxy_switch_survives_both_round_trips() {
        // ⚠️ 开关必须写在 [[connection]] **之前**（下面另有一条用例钉这个坑）。
        let text = r#"
use_system_proxy = false
api_url = "http://localhost:8080"

[[connection]]
name = "开发机"
api_key = "proj_x"
client = "codex"
workdir = "/tmp"
"#;
        let cfg = parse(text).expect("配置要能解析");
        assert!(!cfg.use_system_proxy, "TOML 里的 false 被吃掉了");

        let json = serde_json::to_string(&cfg).expect("序列化成 JSON");
        let back: Config = serde_json::from_str(&json).expect("JSON 要能读回");
        assert!(!back.use_system_proxy, "JSON 往返把开关改回默认了");
    }

    /// 提示音开关同等待遇：不写默认开；用户的 `false` 在 TOML / JSON 两条路上都活下来。
    #[test]
    fn the_notify_sound_switch_defaults_on_and_survives_round_trips() {
        assert!(
            parse(OK).expect("老配置要能解析").notify_sound,
            "不写这个键 ⇒ 默认开"
        );
        assert!(Config::empty().notify_sound, "全新安装的默认配置也得是开");
        let cfg = parse(&format!("notify_sound = false\n{OK}")).expect("配置要能解析");
        assert!(!cfg.notify_sound, "TOML 里的 false 被吃掉了");
        let json = serde_json::to_string(&cfg).expect("序列化成 JSON");
        let back: Config = serde_json::from_str(&json).expect("JSON 要能读回");
        assert!(!back.notify_sound, "JSON 往返把开关改回默认了");
    }

    /// 不写这个键 ⇒ 默认 `true`。老配置文件不能因为多了这个字段就换行为。
    #[test]
    fn the_proxy_switch_defaults_to_on() {
        assert!(parse(OK).expect("老配置要能解析").use_system_proxy);
    }

    /// ⚠️⚠️ 开关写在 `[[connection]]` **后面**不会报错 —— TOML 会把它归到那张表里，
    /// 于是**静默忽略**。2026-10-15 实测踩到：文件里明明写着 `false`，
    /// 日志里还是 `use_system_proxy=true`。这条用例就是钉住这个坑，
    /// 顺带说明为什么字段文档里要反复强调「写在所有 [[connection]] 之前」。
    #[test]
    fn the_proxy_switch_after_a_connection_is_silently_ignored() {
        let cfg =
            parse(&format!("{OK}\nuse_system_proxy = false\n")).expect("不报错 —— 正是这条坑");
        assert!(
            cfg.use_system_proxy,
            "写在 [[connection]] 之后 ⇒ 被忽略，仍是默认的 true"
        );
    }

    /// ⚠️⚠️ 界面保存走 `Config::save`。TOML 的规矩是
    /// **表一旦开了，后面的裸键就归那张表** ⇒ 字段在结构体里的**声明顺序**决定了
    /// 它在文件里落在 `[[connection]]` 之前还是之后。落在后面 = 下次读回来被静默忽略
    /// = 「用户关了代理，重启又自己打开了」。这条用例把顺序钉死：
    /// `use_system_proxy` 必须声明在 `connection` **之前**。
    #[test]
    fn saving_keeps_the_proxy_switch_before_the_tables() {
        let dir = std::env::temp_dir().join(format!("projecty-cfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("projecty.toml");

        let mut cfg = parse(OK).expect("配置要能解析");
        cfg.use_system_proxy = false;
        cfg.notify_sound = false;
        cfg.save(&path).expect("保存要成功");

        let text = std::fs::read_to_string(&path).unwrap();
        let key_at = text
            .find("use_system_proxy")
            .expect("存下来的文件里得有这个键");
        let table_at = text
            .find("[[connection]]")
            .expect("存下来的文件里得有连接表");
        assert!(
            key_at < table_at,
            "开关被写到了 [[connection]] 后面 ⇒ 下次读回来会被静默忽略：\n{text}"
        );
        let sound_at = text
            .find("notify_sound")
            .expect("存下来的文件里得有提示音开关");
        assert!(
            sound_at < table_at,
            "提示音开关被写到了 [[connection]] 后面 ⇒ 同样会被静默忽略：\n{text}"
        );
        let back = Config::read(&path).expect("要能读回");
        assert!(!back.use_system_proxy, "存完再读，开关自己变回 true 了");
        assert!(!back.notify_sound, "存完再读，提示音开关自己变回 true 了");
    }

    fn temp_config_path(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("projecty-cfg-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("projecty.toml")
    }

    /// 保存要留住用户手写的注释：文件头说明、键尾注释、表头/条目里的说明。
    /// 以前整份重写 —— 用户解释「为什么这么配」的那几行一次保存就全没了。
    #[test]
    fn saving_keeps_the_users_comments() {
        let path = temp_config_path("comments");
        let text = r#"# 我自己的说明放在最上面
api_url = "http://localhost:8080"   # 公司内网
use_system_proxy = false            # 家里直连

[[connection]]
# 这台是我的主力机
name = "开发机"
api_key = "proj_x"
client = "codex"
workdir = "/tmp"

# 小朴：只回研发一群
[[feishu]]
name = "小朴"
app_id = "cli_a"
app_secret = "s"
connection = "开发机"
"#;
        std::fs::write(&path, text).unwrap();

        let mut cfg = Config::read(&path).expect("要能读");
        cfg.use_system_proxy = true; // 值变了
        cfg.feishu[0].app_secret = "s2".to_owned(); // 子表里的值也变了
        cfg.save(&path).expect("保存要成功");

        let saved = std::fs::read_to_string(&path).unwrap();
        for c in [
            "# 我自己的说明放在最上面",
            "# 公司内网",
            "# 家里直连",
            "# 这台是我的主力机",
            "# 小朴：只回研发一群",
        ] {
            assert!(saved.contains(c), "注释「{c}」被抹掉了：\n{saved}");
        }
        assert!(
            saved.contains("use_system_proxy = true"),
            "值没跟着改：\n{saved}"
        );
        let back = Config::read(&path).expect("存完要能读回");
        assert!(back.use_system_proxy);
        assert_eq!(back.feishu[0].app_secret, "s2");
    }

    /// 删掉排在前面的那条机器人后，剩下的注释要跟着**它自己**走 —— 按身份字段认，
    /// 不按位置（按位置会把每条下面的说明串到隔壁）。
    #[test]
    fn saving_moves_comments_with_the_surviving_bot() {
        let path = temp_config_path("move");
        let text = r#"api_url = "http://localhost:8080"

[[connection]]
name = "开发机"
api_key = "proj_x"
client = "codex"
workdir = "/tmp"

# 一号机器人：给研发群用
[[feishu]]
name = "一号"
app_id = "cli_a"
app_secret = "s"
connection = "开发机"

# 二号机器人：给测试群用
[[feishu]]
name = "二号"
app_id = "cli_b"
app_secret = "s"
connection = "开发机"
"#;
        std::fs::write(&path, text).unwrap();

        let mut cfg = Config::read(&path).expect("要能读");
        cfg.feishu.retain(|b| b.name == "二号");
        cfg.save(&path).expect("保存要成功");

        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(
            saved.contains("# 二号机器人：给测试群用"),
            "留下那条的注释丢了：\n{saved}"
        );
        assert!(
            !saved.contains("# 一号机器人：给研发群用"),
            "删掉那条的注释还赖在文件里：\n{saved}"
        );
        assert!(!saved.contains("cli_a"), "删掉的机器人还在：\n{saved}");
    }

    /// 界面第一次保存之前，用户看到的是 `write_template` 落的**说明书**（整份是注释）。
    /// 保存不能把它抹掉 —— 不然用户照着抄到一半点一下保存，说明就全没了。
    #[test]
    fn saving_keeps_the_template_notes() {
        let path = temp_config_path("template");
        Config::write_template(&path).expect("落模板");

        let mut cfg = Config::read(&path).expect("模板得能读（0 连接）");
        assert!(cfg.connection.is_empty());
        cfg.connection = parse(OK).expect("借一条真连接").connection;
        cfg.save(&path).expect("保存要成功");

        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(
            saved.contains("# Projecty Agent · 配置文件（projecty.toml）"),
            "模板的文件头说明被抹掉了：\n{saved}"
        );
        assert!(
            saved.contains("这里存着 API Key（明文）"),
            "模板里的注意事项被抹掉了：\n{saved}"
        );
        assert!(
            Config::read(&path).expect("存完要能读回").connection.len() == 1,
            "连接没写进去：\n{saved}"
        );
    }

    /// 旧文件被手改坏了（不是合法 TOML）也不能挡保存 —— 否则用户在界面上
    /// 点保存只会看到一句「保存失败」，还得自己去修那个文件。
    #[test]
    fn saving_over_a_broken_file_still_works() {
        let path = temp_config_path("broken");
        std::fs::write(&path, "这不是 = = = toml\n[[[oops\n").unwrap();

        let cfg = parse(OK).expect("要能解析");
        cfg.save(&path).expect("坏文件的现场不该挡保存");
        assert_eq!(
            Config::read(&path)
                .expect("存完是合法配置")
                .connection
                .len(),
            1
        );
    }

    #[test]
    fn parses_valid_and_applies_defaults() {
        let c = parse(OK).unwrap();
        assert_eq!(c.connection.len(), 1);
        let conn = &c.connection[0];
        assert_eq!(conn.on_start, OnStart::Resume);
        assert_eq!(conn.max_concurrent, 4);
        assert_eq!(conn.wait_secs, 25);
        assert!(conn.api_url.is_none());
        assert!(
            !conn.enabled,
            "没写 enabled 时默认**不**自动执行（手动模式）"
        );
        assert!(c.feishu.is_empty(), "没写 [[feishu]] 段 = 不启用群机器人");
    }

    /// [[feishu]] 数组：解析 + 默认 enabled=true + name + 群绑定落位。
    #[test]
    fn parses_feishu_bots_with_group_bindings() {
        let text = r#"
[[connection]]
name = "开发机"
api_key = "proj_x"
client = "codex"
workdir = "/tmp"

[[feishu]]
name = "小朴"
app_id = "cli_a"
app_secret = "s"
connection = "开发机"

[[feishu.group]]
chat_id = "oc_1"
project_id = "p1"

[[feishu.group]]
chat_id = "oc_2"
project_id = "p2"

[[feishu]]
name = "二号"
app_id = "cli_b"
app_secret = "s"
connection = "开发机"
"#;
        let c = parse(text).expect("[[feishu]] 要能解析");
        assert_eq!(c.feishu.len(), 2, "两条 [[feishu]] = 两个机器人");
        let f = &c.feishu[0];
        assert!(f.enabled, "整段都写了 = 打算用，默认 enabled=true");
        assert_eq!(f.name, "小朴");
        assert_eq!(f.connection, "开发机");
        assert!(f.host.is_none(), "host 留空 = 官方域名");
        assert_eq!(f.group.len(), 2);
        assert_eq!(f.group[0].chat_id, "oc_1");
        assert_eq!(f.group[1].project_id, "p2");
        let g = &c.feishu[1];
        assert_eq!(g.app_id, "cli_b");
        assert!(g.group.is_empty(), "0 条群绑定是合法中间态");
    }

    /// 旧的单表写法 `[feishu]` 读进来 = 数组第一条（兼容），保存时永远写回 `[[feishu]]`
    /// —— 保存即迁移。
    #[test]
    fn legacy_single_table_feishu_migrates_to_array_on_save() {
        let text = r#"
[[connection]]
name = "开发机"
api_key = "proj_x"
client = "codex"
workdir = "/tmp"

[feishu]
app_id = "cli_a"
app_secret = "s"
connection = "开发机"

[[feishu.group]]
chat_id = "oc_1"
project_id = "p1"
"#;
        let c = parse(text).expect("旧 [feishu] 单表也要能读");
        assert_eq!(c.feishu.len(), 1, "旧单表 = 数组第一条");
        assert_eq!(c.feishu[0].app_id, "cli_a");
        assert_eq!(c.feishu[0].group.len(), 1);

        // 走真正的保存路径（界面保存用的就是它），不是只验序列化文本。
        let path = temp_config_path("legacy-feishu");
        std::fs::write(&path, text).unwrap();
        c.save(&path).expect("保存要成功");
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(
            saved.contains("[[feishu]]"),
            "保存必须写成数组形态（保存即迁移）：\n{saved}"
        );
        assert!(
            !saved.contains("\n[feishu]"),
            "不许再写回旧单表形态：\n{saved}"
        );
        let back = Config::read(&path).expect("保存后的配置能读回");
        assert_eq!(back.feishu.len(), 1);
    }

    /// bot 的身份是「指名一条连接的 API Key」—— 指了个不存在的名字，启动就拦，
    /// 别等 bot 起来才发现没身份可用。
    #[test]
    fn rejects_feishu_pointing_at_a_missing_connection() {
        let text = r#"
[[connection]]
name = "开发机"
api_key = "proj_x"
client = "codex"
workdir = "/tmp"

[[feishu]]
app_id = "cli_a"
app_secret = "s"
connection = "不存在"

[[feishu.group]]
chat_id = "oc_1"
project_id = "p1"
"#;
        assert!(parse(text).is_err(), "指名不存在的 connection 必须拦");
    }

    /// 0 条群绑定**不拦**：在线只听不干活是合法中间态 ——
    /// 「先把凭证配上跑起来，群绑定后补」是机器人页的正常路径。
    #[test]
    fn tolerates_enabled_feishu_without_any_group() {
        let text = r#"
[[connection]]
name = "开发机"
api_key = "proj_x"
client = "codex"
workdir = "/tmp"

[[feishu]]
app_id = "cli_a"
app_secret = "s"
connection = "开发机"
"#;
        let c = parse(text).expect("enabled 但 0 群绑定是合法中间态");
        assert!(c.feishu[0].group.is_empty());
    }

    /// 单宿主：两个机器人写同一个 app_id = 自己抢自己的事件长连接，当场拦。
    #[test]
    fn rejects_two_bots_sharing_one_app_id() {
        let text = r#"
[[connection]]
name = "开发机"
api_key = "proj_x"
client = "codex"
workdir = "/tmp"

[[feishu]]
name = "甲"
app_id = "cli_a"
app_secret = "s"
connection = "开发机"

[[feishu]]
name = "乙"
app_id = "cli_a"
app_secret = "s"
connection = "开发机"
"#;
        let err = parse(text).expect_err("同 app_id 的两个机器人必须拦");
        assert!(
            err.to_string().contains("app_id"),
            "报错得点明 app_id：{err}"
        );
        assert!(
            err.to_string().contains("cli_a"),
            "报错得带上重复的那个 app_id：{err}"
        );
    }

    /// `enabled = false` = 整段先留着、临时停用 —— 不绑群、身份指空都**不拦**
    /// （没打算生效的东西不该挡住配置保存）。
    #[test]
    fn tolerates_disabled_feishu_section() {
        let text = r#"
[[connection]]
name = "开发机"
api_key = "proj_x"
client = "codex"
workdir = "/tmp"

[[feishu]]
enabled = false
app_id = ""
app_secret = ""
connection = "不存在"
"#;
        assert!(parse(text).is_ok(), "停用的 [[feishu]] 段不该拦配置保存");
    }

    /// [[wecom]] 数组：解析 + 默认 enabled=true + name + 群绑定（含播报时间）落位。
    #[test]
    fn parses_wecom_bots_with_group_bindings() {
        let text = r#"
[[connection]]
name = "开发机"
api_key = "proj_x"
client = "codex"
workdir = "/tmp"

[[wecom]]
bot_id = "bot_a"
secret = "s"
connection = "开发机"

[[wecom.group]]
chat_id = "wr_1"
project_id = "p1"

[[wecom]]
name = "小朴"
enabled = false
bot_id = "bot_b"
secret = "s2"
connection = "开发机"
"#;
        let c = parse(text).expect("[[wecom]] 要能解析");
        assert_eq!(c.wecom.len(), 2, "两条 [[wecom]] = 两个机器人");
        let w = &c.wecom[0];
        assert!(w.enabled, "enabled 默认 true");
        assert_eq!(w.bot_id, "bot_a");
        assert_eq!(w.group.len(), 1);
        assert_eq!(w.group[0].chat_id, "wr_1");
        let w2 = &c.wecom[1];
        assert!(!w2.enabled, "enabled = false 要落位");
        assert_eq!(w2.name, "小朴");
        assert!(w2.group.is_empty(), "0 群绑定是合法中间态");
    }

    /// 别等 bot 起来才发现没身份可用。
    #[test]
    fn rejects_wecom_pointing_at_a_missing_connection() {
        let text = r#"
[[connection]]
name = "开发机"
api_key = "proj_x"
client = "codex"
workdir = "/tmp"

[[wecom]]
bot_id = "bot_a"
secret = "s"
connection = "不存在"
"#;
        assert!(parse(text).is_err(), "指名不存在的 connection 必须拦");
    }

    /// 单宿主：两个机器人写同一个 bot_id = 自己踢自己的长连接，当场拦。
    #[test]
    fn rejects_two_wecom_bots_sharing_one_bot_id() {
        let text = r#"
[[connection]]
name = "开发机"
api_key = "proj_x"
client = "codex"
workdir = "/tmp"

[[wecom]]
name = "甲"
bot_id = "bot_a"
secret = "s"
connection = "开发机"

[[wecom]]
name = "乙"
bot_id = "bot_a"
secret = "s2"
connection = "开发机"
"#;
        let err = parse(text).expect_err("同 bot_id 的两个机器人必须拦");
        assert!(
            err.to_string().contains("bot_id"),
            "报错得点明 bot_id：{err}"
        );
        assert!(
            err.to_string().contains("bot_a"),
            "报错得带上重复的那个 bot_id：{err}"
        );
    }

    /// `enabled = false` = 整段先留着、临时停用 —— 凭证空、身份指空都不拦。
    #[test]
    fn tolerates_disabled_wecom_section() {
        let text = r#"
[[connection]]
name = "开发机"
api_key = "proj_x"
client = "codex"
workdir = "/tmp"

[[wecom]]
enabled = false
bot_id = ""
secret = ""
connection = "不存在"
"#;
        assert!(parse(text).is_ok(), "停用的 [[wecom]] 段不该拦配置保存");
    }

    /// 零连接可解析、可保存、可启动 —— 那时就以「本机」作用域工作，不是坏配置。
    #[test]
    fn accepts_config_without_connection() {
        let c = parse("api_url = \"http://x\"").expect("零连接是合法配置");
        assert!(c.connection.is_empty(), "磁盘配置里不凭空多出连接");
        assert!(c.with_local().connection_for(LOCAL_CONN).is_some());
    }

    /// 默认（手动模式，`enabled` 没写 = false）：只提醒 + 等人点执行，允许保存 ——
    /// 否则刚装好就连「只想要提醒」都配不了。
    #[test]
    fn accepts_manual_mode_bare() {
        let bare = r#"
[[connection]]
name = "a"
api_key = "k"
workdir = "/tmp"
"#;
        assert!(parse(bare).is_ok(), "手动模式只提醒即可，不该被拦");
    }

    /// 工作目录**空着不拦**（2026-10-16 用户拍板：没填 = 还没配全，不是「配置坏了」——
    /// 工作台进不去、无人值守拿不到文件工具，使用处各自表达，别在加载这步就报错）。
    ///
    /// ⚠️ 2026-11-23 改口径：填了但不存在的目录也**不再拦**了。目录是外部可变状态（用户
    ///    在 Finder 里删了就是不存在），不是配置写错 —— 以前拦它导致「删一个目录 ⇒ 整份
    ///    配置读不了 ⇒ 所有配置全瘫」。现在它降级成软提示：配置照常加载，`workdir_problems`
    ///    报出来给界面标注。
    #[test]
    fn blank_workdir_is_legal_and_wrong_one_loads_with_warning() {
        let blank = r#"
[[connection]]
name = "a"
api_key = "k"
"#;
        assert!(parse(blank).is_ok(), "没填工作目录 = 还没配全，合法");

        let wrong = r#"
[[connection]]
name = "a"
api_key = "k"
workdir = "/no/such/dir/really"
"#;
        let cfg = parse(wrong).expect("目录被删是外部状态变化，不是配置错：必须照常加载");
        let problems = cfg.workdir_problems();
        assert_eq!(problems.len(), 1, "这条连接要在软提示里报出来");
        assert_eq!(problems[0].connection, "a");
        assert!(
            problems[0].reason.contains("目录不存在"),
            "提示要说清是什么问题：{}",
            problems[0].reason
        );
    }

    // ── 界面「体检」（check / check_or_default / write_template） ──

    /// 临时目录下的一条路径（父目录故意**不存在** —— 顺便验 write_atomic 会建目录）。
    fn tmp_path(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir()
            .join(format!(
                "projecty-cfg-test-{}-{}",
                tag,
                uuid::Uuid::now_v7()
            ))
            .join("projecty.toml")
    }

    /// ⚠️ 核心约定：**0 个连接不算「配错了」**。
    /// 全新安装、以及刚落的模板天然就是 0 个连接 —— 拿它弹窗只会变成噪音。
    /// 但启动/保存走的 `validate` 仍然要拦（不然运行器空转）。
    #[test]
    fn check_and_load_both_tolerate_zero_connections() {
        let p = tmp_path("zero");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "api_url = \"http://localhost:8080\"\n").unwrap();

        let cfg = Config::check(&p).expect("体检不该把 0 个连接当错误");
        assert!(cfg.connection.is_empty());
        assert_eq!(
            cfg.api_url, "http://localhost:8080",
            "体检也要带回真配置给界面用"
        );

        let cfg = Config::load(&p).expect("启动那条路也放行 0 个连接（以本机工作台运行）");
        assert!(cfg.connection.is_empty());
    }

    /// 某个连接自己写错了 ⇒ 体检必须报出来（界面据此弹窗）。
    #[test]
    fn check_reports_broken_connection() {
        let p = tmp_path("broken");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(
            &p,
            r#"
[[connection]]
name = "dup"
api_key = "k1"

[[connection]]
name = "dup"
api_key = "k2"
workdir = "/tmp"
"#,
        )
        .unwrap();
        let e = Config::check(&p).unwrap_err().to_string();
        assert!(e.contains("dup"), "报错里要说清是哪个连接：{e}");
    }

    /// 语法错 ⇒ 体检报错，而且**不是**「读不到文件」那种错。
    #[test]
    fn check_reports_toml_syntax_error() {
        let p = tmp_path("syntax");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "[[connection]\nname = \"x\"\n").unwrap();
        assert!(Config::check(&p).is_err());
    }

    /// 文件不存在 ⇒ `check_or_default` 给空配置、**不是**错误（界面得能起来）。
    #[test]
    fn check_or_default_on_missing_file_is_empty_not_error() {
        let p = tmp_path("missing");
        let cfg = Config::check_or_default(&p).expect("文件不存在不是错误");
        assert!(cfg.connection.is_empty());
    }

    /// 模板本身必须是**合法 TOML**，且解析出来是 0 个连接
    /// （模板里的 [[connection]] 整段是注释掉的 —— 不然假 Key 会让运行器刷屏）。
    #[test]
    fn template_is_valid_toml_with_zero_connections() {
        let p = tmp_path("template");
        Config::write_template(&p).unwrap();
        let cfg = Config::check_or_default(&p).expect("模板必须能读");
        assert!(cfg.connection.is_empty(), "模板不该带真的连接");
        assert_eq!(cfg.api_url, DEFAULT_API_URL);
        // 说明书写在注释里，别被谁手滑删了
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains("enabled"), "模板得写清有哪些字段");
    }

    /// 模板落盘也要 0600（里面有 API Key 的位置说明，且它马上会被填上真 Key）。
    #[cfg(unix)]
    #[test]
    fn template_is_written_0600() {
        use std::os::unix::fs::PermissionsExt;
        let p = tmp_path("mode");
        Config::write_template(&p).unwrap();
        let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "实际 {mode:o}");
    }

    #[test]
    fn rejects_duplicate_connection_names() {
        let text = r#"
[[connection]]
name = "dup"
api_key = "k1"
client = "codex"

[[connection]]
name = "dup"
api_key = "k2"
client = "codex"
workdir = "/tmp"
"#;
        assert!(parse(text).is_err());
    }

    #[test]
    fn resume_on_start_parses() {
        let text = r#"
[[connection]]
name = "a"
api_key = "k"
client = "codex"
on_start = "resume"
workdir = "/tmp"
"#;
        let c = parse(text).unwrap();
        assert_eq!(c.connection[0].on_start, OnStart::Resume);
    }

    /// ⚠️ 回归：`api_url` 正常写在**顶层**，连接级只是**可选覆盖** ⇒ 兜底必须给顶层值。
    /// 写成 `unwrap_or_default()` 会让「自我更新」永远报「服务器地址没填」（2026-10-12 实测踩到）。
    #[test]
    fn resolve_api_url_falls_back_to_top_level() {
        // 只在顶层写了地址（界面默认写法）⇒ 必须取到它，而不是空串
        let c = parse(OK).unwrap();
        assert!(
            c.connection[0].api_url.is_none(),
            "这条连接没写自己的 api_url"
        );
        assert_eq!(
            resolve_api_url(&c.connection[0], &c.api_url),
            "http://localhost:8080"
        );

        // 连接级覆盖优先，且**两边都**去掉末尾 `/`（否则拼出 `//api/…`）
        let overridden = r#"
api_url = "http://top:8080/"

[[connection]]
name = "a"
api_key = "k"
client = "codex"
api_url = "http://conn:9000/"
workdir = "/tmp"
"#;
        let c2 = parse(overridden).unwrap();
        assert_eq!(
            resolve_api_url(&c2.connection[0], &c2.api_url),
            "http://conn:9000"
        );

        // 两边都没有 ⇒ 内置默认服务器（不再是空串 ⇒ 「服务器地址没填」这个报错已经不存在了）
        let nowhere = r#"
[[connection]]
name = "a"
api_key = "k"
client = "codex"
workdir = "/tmp"
"#;
        let c3 = parse(nowhere).unwrap();
        assert_eq!(
            resolve_api_url(&c3.connection[0], &c3.api_url),
            DEFAULT_API_URL
        );
    }

    /// 定时任务 / 机器人自己选的模型只覆盖这一轮的 active 两项：
    /// 空值 = 跟随全局，只填一项 = 只换那一项（自建网关的别名模型就这样用）。
    #[test]
    fn model_override_replaces_only_what_was_picked() {
        let global = AssistantSettings {
            active_provider: Some("deepseek".into()),
            active_model: Some("deepseek-chat".into()),
            ..AssistantSettings::default()
        };
        // 都没选 ⇒ 原样
        let same = global.clone().with_model_override(None, Some("  "));
        assert_eq!(same.active_provider.as_deref(), Some("deepseek"));
        assert_eq!(same.active_model.as_deref(), Some("deepseek-chat"));

        // 两项都选 ⇒ 两项都换
        let both = global
            .clone()
            .with_model_override(Some(" custom:网关 "), Some(" ark-code-latest "));
        assert_eq!(both.active_provider.as_deref(), Some("custom:网关"));
        assert_eq!(both.active_model.as_deref(), Some("ark-code-latest"));

        // 只换模型 ⇒ provider 还是全局那家
        let model_only = global.with_model_override(None, Some("deepseek-reasoner"));
        assert_eq!(model_only.active_provider.as_deref(), Some("deepseek"));
        assert_eq!(
            model_only.active_model.as_deref(),
            Some("deepseek-reasoner")
        );
    }

    /// [[dingtalk]] 数组：解析 + 默认 enabled=true + client_id/secret/robot_code + 群绑定。
    #[test]
    fn parses_dingtalk_bots_with_group_bindings() {
        let text = r#"
[[connection]]
name = "开发机"
api_key = "proj_x"
client = "codex"
workdir = "/tmp"

[[dingtalk]]
name = "小朴"
client_id = "ding_client"
client_secret = "ding_secret"
robot_code = "robot_1"
connection = "开发机"

[[dingtalk.group]]
chat_id = "cid_1"
project_id = "PROJ"

[[dingtalk]]
client_id = "ding_2"
client_secret = "s2"
connection = "开发机"
"#;
        let c = parse(text).expect("[[dingtalk]] 要能解析");
        assert_eq!(c.dingtalk.len(), 2);
        assert!(c.dingtalk[0].enabled, "enabled 缺省 true");
        assert_eq!(c.dingtalk[0].name, "小朴");
        assert_eq!(c.dingtalk[0].robot_code.as_deref(), Some("robot_1"));
        assert_eq!(c.dingtalk[0].group.len(), 1);
        assert_eq!(c.dingtalk[0].group[0].chat_id, "cid_1");
        assert_eq!(c.dingtalk[1].robot_code.as_deref(), None);
    }

    /// 单宿主：两个钉钉机器人写同一个 client_id 当场拦。
    #[test]
    fn rejects_two_dingtalk_bots_sharing_one_client_id() {
        let text = r#"
[[connection]]
name = "开发机"
api_key = "proj_x"
client = "codex"
workdir = "/tmp"

[[dingtalk]]
client_id = "same"
client_secret = "s"
connection = "开发机"

[[dingtalk]]
client_id = "same"
client_secret = "s"
connection = "开发机"
"#;
        let err = parse(text).expect_err("同 client_id 的两个机器人必须拦");
        assert!(
            err.to_string().contains("client_id"),
            "报错得点明 client_id：{err}"
        );
    }
    /// 老配置没有 `[assistant.memory]`：会话记忆与连接记忆都默认开，升级后行为不变。
    #[test]
    fn memory_defaults_enable_both_layers() {
        let cfg = parse(OK).expect("老配置要能读");
        assert!(cfg.assistant.memory.session_enabled);
        assert!(cfg.assistant.memory.connection_enabled);

        let mut cfg = cfg;
        cfg.assistant.memory.session_enabled = false;
        let out = toml::to_string(&cfg).expect("要能写回");
        assert!(out.contains("[assistant.memory]"), "开关没落盘：\n{out}");
        assert!(out.contains("session_enabled = false"), "会话开关没落盘：\n{out}");
        let back = parse(&out).expect("要能再读");
        assert!(!back.assistant.memory.session_enabled);
        assert!(back.assistant.memory.connection_enabled);
    }

    /// 老配置没有 `[assistant.web]`：读网页与搜索默认开；没填自己的搜索服务 = 免费模式。
    /// 是否停用搜索由独立的 `search_enabled` 决定，不再由 `search = None` 兼任。
    #[test]
    fn web_defaults_enable_free_search_and_fetch() {
        let cfg = parse(OK).expect("老配置要能读");
        assert!(cfg.assistant.web.fetch.enabled, "默认要开着读网页");
        assert!(cfg.assistant.web.search_enabled, "默认要有免费搜索");
        assert!(cfg.assistant.web.search.is_none(), "默认不该有搜索后端");
        assert!(cfg.assistant.web.fetch.reader_url.is_none());
    }

    /// 明确关闭搜索必须落盘；自己的 key 留在配置里，重新打开搜索时不能丢。
    #[test]
    fn disabled_search_roundtrips_without_losing_the_provider() {
        let mut cfg = parse(OK).expect("要能读");
        cfg.assistant.web.search_enabled = false;
        cfg.assistant.web.search = Some(SearchSettings {
            kind: "tavily".into(),
            api_key: Some("tvly-x".into()),
            ..Default::default()
        });
        let out = toml::to_string(&cfg).expect("要能写回");
        assert!(
            out.contains("search_enabled = false"),
            "关闭状态没落盘：\n{out}"
        );
        let back = parse(&out).expect("要能再读");
        assert!(!back.assistant.web.search_enabled);
        assert_eq!(
            back.assistant.web.search.and_then(|s| s.api_key),
            Some("tvly-x".into())
        );
    }

    /// `[assistant.web.*]` 要能往返，而且**不能把 `[assistant]` 的裸键带歪**。
    ///
    /// ⚠️ 这是 TOML 的老坑：一旦开了子表，后面写的裸键就归那张表了。`toml` 序列化
    /// 会先把标量排到前面，所以 `active_provider` 必须还在 `[assistant.keys.*]` 之前 ——
    /// 这条用例就是钉这个（跟 `use_system_proxy` 那条同一个坑）。
    #[test]
    fn web_section_roundtrips_without_swallowing_bare_keys() {
        let text = r#"
[[connection]]
name = "开发机"
api_key = "proj_x"
client = "codex"
workdir = "/tmp"

[assistant]
active_provider = "deepseek"

[assistant.keys.deepseek]
api_key = "sk-x"

[assistant.web.search]
kind = "tavily"
api_key = "tvly-x"

[assistant.web.fetch]
enabled = false
reader_url = "https://r.jina.ai"
reader_key = "jina-x"
"#;
        let cfg = parse(text).expect("要能解析");
        let w = &cfg.assistant.web;
        assert_eq!(w.search.as_ref().map(|s| s.kind.as_str()), Some("tavily"));
        assert_eq!(
            w.search.as_ref().and_then(|s| s.api_key.as_deref()),
            Some("tvly-x")
        );
        assert!(!w.fetch.enabled);
        assert_eq!(w.fetch.reader_url.as_deref(), Some("https://r.jina.ai"));

        // 写回去再读：裸键不许被吞进子表。
        let out = toml::to_string(&cfg).expect("要能写回 TOML");
        let back = parse(&out).expect("写回的要能再读");
        assert_eq!(
            back.assistant.active_provider.as_deref(),
            Some("deepseek"),
            "active_provider 被吞进子表了：\n{out}"
        );
        assert_eq!(
            back.assistant
                .keys
                .get("deepseek")
                .map(|k| k.api_key.as_str()),
            Some("sk-x")
        );
        assert_eq!(
            back.assistant.web.search.and_then(|s| s.api_key),
            Some("tvly-x".to_string())
        );
        assert!(!back.assistant.web.fetch.enabled);
    }

    /// 关掉读网页要**显式写出来** —— 不能被「默认 true」在序列化时省掉，
    /// 省掉就等于读回来又变成开。
    #[test]
    fn disabled_fetch_is_written_explicitly() {
        let mut cfg = parse(OK).expect("要能读");
        cfg.assistant.web.fetch.enabled = false;
        let out = toml::to_string(&cfg).expect("要能写回");
        assert!(out.contains("enabled = false"), "关掉的状态没落盘：\n{out}");
        assert!(!parse(&out).expect("要能再读").assistant.web.fetch.enabled);
    }

    /// 加载时**只补输出上限，绝不补上下文窗口**（2026-11-02 用户：「一切以用户填写的为准」）。
    ///
    /// 目录里明明有窗口、配置里却没填 ⇒ 补完还得**照样缺**：那个数一旦偷偷写进配置，
    /// 屏幕上就没有任何地方展示过它，压缩点和进度条就跟着一个没人见过的数走。
    /// 缺着才好 —— 执行期当场报错，点名去设置里填。
    #[test]
    fn backfill_fills_outputs_but_never_the_context_window() {
        use super::{Config, ProviderKey};
        use std::collections::HashMap;

        let mut keys = HashMap::new();
        keys.insert(
            "deepseek".to_owned(),
            ProviderKey {
                api_key: "sk-x".to_owned(),
                models: vec!["deepseek-flash".to_owned(), "my-gateway-model".to_owned()],
                // 用户已经填过的不能被目录覆盖（这里是 640K，目录是 1M）
                model_contexts: HashMap::from([("deepseek-flash".to_owned(), 640_000)]),
                ..Default::default()
            },
        );
        let mut cfg = Config::empty();
        cfg.assistant.keys = keys;

        // deepseek-flash 的窗口已经有了 ⇒ 不被覆盖；输出上限目录里有 ⇒ 补上。
        // my-gateway-model 目录里没有 ⇒ 两项都补不了。
        assert_eq!(cfg.backfill_model_outputs(), 1);
        assert_eq!(
            cfg.assistant.keys["deepseek"].model_contexts["deepseek-flash"],
            640_000
        );
        assert_eq!(
            cfg.assistant.keys["deepseek"].model_outputs["deepseek-flash"],
            393_216
        );
        assert!(!cfg.assistant.keys["deepseek"]
            .model_contexts
            .contains_key("my-gateway-model"));
        assert!(!cfg.assistant.keys["deepseek"]
            .model_outputs
            .contains_key("my-gateway-model"));

        // 换成目录里**有窗口**的型号（deepseek-chat = 131K）⇒ 也只补输出上限，
        // 窗口必须继续缺着 —— 这一条就是「用户没填 ⇒ 不许冒出来」的守门测试。
        cfg.assistant.keys.get_mut("deepseek").unwrap().models =
            vec!["deepseek-chat".to_owned()];
        assert_eq!(cfg.backfill_model_outputs(), 1);
        assert!(
            !cfg.assistant.keys["deepseek"]
                .model_contexts
                .contains_key("deepseek-chat"),
            "上下文窗口只能来自用户在界面上填的那一项"
        );
        assert_eq!(
            cfg.assistant.keys["deepseek"].model_outputs["deepseek-chat"],
            8_192
        );
        // 幂等
        assert_eq!(cfg.backfill_model_outputs(), 0);
    }

    /// 零连接是合法的：全新安装、或用户主动断开全部连接 ⇒ 以「本机」作用域工作。
    /// 这里拦下来的话，热重载会在零连接时一直报错，而界面明明是好的。
    #[test]
    fn zero_connections_is_valid() {
        Config::empty().validate().expect("零连接必须能过校验");
    }

    /// 「本机」是保留名：真连接不能叫这个，否则 `connection_for` 就分不清
    /// 那是用户配的身份还是本地作用域。
    #[test]
    fn local_name_is_reserved_for_real_connections() {
        let c: Config = toml::from_str("[[connection]]\nname = \"本机\"\napi_key = \"k\"").unwrap();
        let err = c.validate().expect_err("真连接不许占用「本机」");
        assert!(format!("{err:#}").contains("保留名"), "{err:#}");
    }

    /// 读给界面时补一条「本机」，落盘前剥掉 —— 磁盘上永远只有真身份。
    #[test]
    fn local_scope_is_injected_for_ui_but_never_persisted() {
        let c: Config = toml::from_str("[[connection]]\nname = \"a\"\napi_key = \"k\"").unwrap();
        let shown = c.with_local();
        assert_eq!(shown.connection.len(), 2);
        let local = shown
            .connection_for(LOCAL_CONN)
            .expect("要给一个本机作用域");
        assert!(!local.connected(), "本机没有Projecty身份");
        assert_eq!(
            local.workdir.as_deref().map(std::path::Path::new),
            Some(local_workspace().as_path()),
            "本机得有个开箱可用的工作目录"
        );
        assert_eq!(shown.clone().without_local().connection.len(), 1);
        // 重复 with_local 不会叠出两条。
        assert_eq!(shown.with_local().connection.len(), 2);
    }

    /// 真连接优先：真有同名（早期手写配置）时不会被虚拟那条盖住。
    #[test]
    fn connection_for_prefers_real_connection() {
        let c: Config = toml::from_str("[[connection]]\nname = \"a\"\napi_key = \"k\"").unwrap();
        assert_eq!(
            c.connection_for("a").map(|x| x.api_key),
            Some("k".to_owned())
        );
        assert!(c.connection_for("不存在").is_none());
        assert!(
            c.connection_for(LOCAL_CONN)
                .is_some_and(|x| !x.connected())
        );
    }

    /// 运行时名单跟界面名单同一份：真连接 + 一条「本机」，且不会叠出两条。
    #[test]
    fn runtime_connections_match_the_ui_scope_list() {
        let c: Config = toml::from_str("[[connection]]\nname = \"a\"\napi_key = \"k\"").unwrap();
        let names: Vec<String> = c.runtime_connections().into_iter().map(|x| x.name).collect();
        assert_eq!(names, vec!["a".to_owned(), LOCAL_CONN.to_owned()]);
        // 零连接时也有一条本机 —— 本地的执行 / 流式输出才有落点。
        assert_eq!(
            Config::empty().runtime_connections().len(),
            1,
            "零连接也必须给出「本机」"
        );
    }
}

#[cfg(test)]
mod join_url_tests {
    use super::join_url;

    /// 任务键里带 `../` 也**跳不出** `/api/v1/tasks/` —— 这条代理是带着连接的 API Key
    /// 出去的，以前拼字符串时 `..` 会被 URL 规范化折叠，等于能打后端任意路径。
    #[test]
    fn path_segments_cannot_escape_the_prefix() {
        let u = join_url(
            "https://projecty.corp.com",
            &["api", "v1", "tasks", "../../admin/users", "schedule-impact"],
            &[],
        )
        .expect("正常地址必须能拼出来");
        let parts: Vec<&str> = u.path().split('/').collect();
        assert_eq!(
            parts,
            [
                "",
                "api",
                "v1",
                "tasks",
                "..%2F..%2Fadmin%2Fusers",
                "schedule-impact"
            ],
            "段数必须一刻没变：{}",
            u.path()
        );

        // 正常键原样通过（别把 `-` / 字母也编码了）
        let ok = join_url(
            "https://h",
            &["api", "v1", "tasks", "ALT3-3", "schedule-impact"],
            &[],
        )
        .expect("拼地址");
        assert_eq!(ok.path(), "/api/v1/tasks/ALT3-3/schedule-impact");
    }

    /// 查询值里的 `&` / `#` 只属于**一个参数**：以前拼字符串时 `&` 会多塞一个参数、
    /// `#` 会把后半截变成 fragment（后端拿到截断的 id，静默算错）。
    #[test]
    fn query_values_stay_one_param() {
        let u = join_url(
            "https://h",
            &["api", "v1", "tasks", "ALT3-3", "schedule-impact"],
            &[("change_id", "a&scope=all#tail")],
        )
        .expect("拼地址");
        let pairs: Vec<(String, String)> = u
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        assert_eq!(
            pairs,
            vec![("change_id".to_owned(), "a&scope=all#tail".to_owned())],
            "到后端必须还是一个参数、值一字不差：{}",
            u.as_str()
        );
        assert_eq!(
            u.as_str().matches('&').count(),
            0,
            "不能再冒出第二个参数分隔符：{}",
            u.as_str()
        );
    }
}
