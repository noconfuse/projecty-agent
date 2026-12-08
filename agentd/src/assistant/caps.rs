//! 内置助手的**模型能力表** —— 回答三件事：这个模型**能不能读图片**、**上下文窗口多大**、
//! **一次最多能出多少 token**。
//!
//! 为什么要在配置阶段就知道：模型有硬边界 —— 不能读图的模型拖进图片只会白跑一轮；
//! 窗口估大了会把请求撑爆或静默丢上文，估小了会过早压缩。提前拿到真值，配置时能提示、
//! 运行时能按真实窗口决定压缩点。
//!
//! 读图能力分两层：
//! ① **rig 自带的模型目录**（`rig::catalog`，随 rig 版本更新、随二进制发出去）—— 权威。
//!    命中即 `known = true`，正反都给结论（`gpt-4o` 能读、`gpt-3.5-turbo` 不能读）。
//! ② 目录里没有的名字（自建网关的自定义名 / 本地模型 / 太新的型号）—— 按**名字族**兜底，
//!    但**只给肯定结论**（`-vl` / `llava` / `gemini` 这类明显是视觉族的）。
//!
//! 窗口 / 输出上限走另一条链（`limits_known`），**只查目录，查不到就是查不到**：
//! ① 端点 `/models` 自己报的（只有 Anthropic / Gemini / OpenRouter / vLLM 这类会给）
//! ② `catalog::ENTRIES` —— 随二进制发出去的目录（绝大多数 OpenAI 兼容端点靠它）
//! ③ 都没有 ⇒ `None`（界面**不显示数字**，让用户自己填）
//!
//! ⚠️ **不做「按名字族猜」**：`gw-claude-proxy` 这种名字猜出来的数会以「确定值」的
//!    身份进界面，而它可能差好几倍。查不到就留空 —— 窗口是配置的一部分，由用户填，
//!    执行时也只读配置，不在运行期现查。
//!
//! ⚠️⚠️ **永远不靠猜去「拦」用户**：`known = false`（不知道）时一律放行。猜错一个
//!    「不能读图」会把用户明明能用的模型挡在门外，比不拦糟得多。拦人只发生在
//!    **目录明确写着不能读**的时候。
//!
//! ⚠️ 目录里同一个模型名可能挂在不同厂商下、结论还相反（实测 `deepseek-v4-flash`：
//!    厂商 `deepseek` 那条写「能读图」，`ollama` / `azure.openai` 那两条写「不能」）。
//!    这种冲突**取「能读」**—— 跟上面同一条道理：宁可放过去让模型自己报错，也别挡人。

use crate::config::AssistantSettings;
use rig::providers::openai::wire::{DEEPSEEK, Dialect, MOONSHOT_CHINA, OLLAMA, ZAI};

/// 一个内置助手的 LLM provider：默认端点、默认模型、鉴权头形态。
///
/// ⚠️ 这张表是**唯一出口**：`build_model` 拿 host / 默认模型、`ui.rs::fetch_model_list`
///    拿鉴权头、前端「选中自动填 host」也吃这份（`/api/assistant/providers` 吐给它）。
pub struct ProviderSpec {
    /// provider id（`AssistantSettings.keys` 的 map key）。
    pub id: &'static str,
    /// 界面上显示的名字。
    pub label: &'static str,
    /// 默认 Base URL（**OpenAI 系含版本段 `/v1`**，跟业界惯例一致 —— 代码不再硬拼
    /// 版本号，用户在自己填的地址里带；Anthropic 是裸 host，rig 内部自拼 `/v1/messages`
    /// 并自动剥掉用户多写的 `/v1`，见 `anthropic::wire::normalize_base_url`）。
    pub default_host: &'static str,
    /// 没选模型时的回落（**只在该 provider 一把 key 都没配时才用得上** —— 正常流程
    /// 是「探测到的第一个模型」，见 `effective_model`）。
    pub default_model: &'static str,
    /// 鉴权头形态：`true` = Anthropic 那套（`x-api-key` + `anthropic-version`），
    /// `false` = OpenAI 兼容那套（`Authorization: Bearer`）。
    pub anthropic_style: bool,
}

/// 内置助手认得的 provider 列表 —— 顺序就是前端下拉里的顺序。
///
/// ⚠️ `custom` 不在表里：自定义端点没有「官方默认 host」可填，用户手输 host 后
///    按 OpenAI 兼容处理（`anthropic_style = false`）。
pub const PROVIDERS: &[ProviderSpec] = &[
    ProviderSpec {
        id: "openai",
        label: "OpenAI",
        default_host: "https://api.openai.com/v1",
        default_model: "gpt-5-codex",
        anthropic_style: false,
    },
    ProviderSpec {
        id: "anthropic",
        label: "Anthropic（Claude）",
        default_host: "https://api.anthropic.com",
        default_model: "claude-sonnet-4-20250514",
        anthropic_style: true,
    },
    ProviderSpec {
        id: "deepseek",
        label: "DeepSeek",
        default_host: "https://api.deepseek.com/v1",
        default_model: "deepseek-chat",
        anthropic_style: false,
    },
    ProviderSpec {
        id: "moonshot",
        label: "Moonshot（月之暗面）",
        default_host: "https://api.moonshot.cn/v1",
        default_model: "kimi-latest",
        anthropic_style: false,
    },
    ProviderSpec {
        id: "qwen",
        label: "通义千问（DashScope）",
        default_host: "https://dashscope.aliyuncs.com/compatible-mode/v1",
        default_model: "qwen-max",
        anthropic_style: false,
    },
    ProviderSpec {
        id: "zhipu",
        label: "智谱 AI（GLM）",
        default_host: "https://open.bigmodel.cn/api/paas/v4",
        default_model: "glm-4.6",
        anthropic_style: false,
    },
    ProviderSpec {
        id: "ollama",
        label: "Ollama（本地）",
        default_host: "http://localhost:11434/v1",
        default_model: "llama3.3",
        anthropic_style: false,
    },
];

/// 按 id 查 provider 规格。`custom:<名字>` / `openai-compat:<名字>` / `anthropic-compat:<名字>`
/// ⇒ 返回 `None`（这些是「自定义端点」族，没有官方默认 host / 默认模型可言，
/// 协议形态由 `is_anthropic_style` 单独判定）。
pub fn provider_spec(id: &str) -> Option<&'static ProviderSpec> {
    let id = id.trim();
    PROVIDERS.iter().find(|p| p.id == id)
}

/// 这个 provider 走 Anthropic 那套鉴权头（`x-api-key` + `anthropic-version`）吗？
///
/// 判定顺序：
///   ① 内置表命中 ⇒ 用表里的 `anthropic_style`（目前只有 `anthropic` 一家是 true）；
///   ② `anthropic-compat:<名字>` ⇒ true（用户显式声明这套自定义端点说 Anthropic 协议）；
///   ③ 其它（`custom:*` / `openai-compat:*` / 没听说过的 id）⇒ false（OpenAI 兼容兜底，
///      跟 `build_model` 里 `unwrap_or(false)` 同一个口径）。
pub fn is_anthropic_style(id: &str) -> bool {
    let id = id.trim();
    if let Some(spec) = provider_spec(id) {
        return spec.anthropic_style;
    }
    id.starts_with("anthropic-compat:") || id == "anthropic-compat"
}

/// 这个 provider 实际该用的 host：配置里写了用写的，没写用官方默认；
/// `custom:*` / `openai-compat:*` / `anthropic-compat:*` / 没听说过的 id ⇒ `None`
/// （自定义端点没有官方默认，必须手填）。
pub fn provider_host(settings: &AssistantSettings, provider: &str) -> Option<String> {
    let key = settings.keys.get(provider)?;
    if let Some(h) = key.host.as_deref().map(str::trim).filter(|h| !h.is_empty()) {
        return Some(h.trim_end_matches('/').to_owned());
    }
    provider_spec(provider).map(|s| s.default_host.to_owned())
}

/// provider id → rig 的 OpenAI 方言。
///
/// 方言决定的不只是「字段怎么拼」，还有**这一家的请求 / 响应怪癖**：DeepSeek 的
/// `reasoning_content` 要在每轮 assistant 消息里回传（漏了 400）、Moonshot 不认
/// `json_schema` 响应格式、Ollama 的鉴权头可以不填。不设方言 ⇒ rig 一律按 OpenAI 官方
/// 那套发 —— 思考档位会发成 OpenAI 的 `reasoning_effort`，而 DeepSeek 还差一个
/// `thinking.type` 开关，通义根本不认这个词。
///
/// `qwen` / `custom:*` / `openai-compat:*` / 没听说过的 id ⇒ `None`（保持 OpenAI 兜底，
/// 思考参数由 [`crate::assistant::effort`] 自己拼）。
///
/// ⚠️ 方言自带 base_url，而 `build_model` 一定会用配置里的 host 覆盖它 —— 用户改过的
///    地址不会被方言改回去。
pub fn provider_dialect(id: &str) -> Option<&'static Dialect> {
    Some(match id.trim() {
        "deepseek" => &DEEPSEEK,
        // 国际站 / 国内站只有 base_url 不同，怪癖一样。
        "moonshot" => &MOONSHOT_CHINA,
        // 智谱在 rig 里叫 zai（api.z.ai），跟 open.bigmodel.cn 是同一套协议。
        "zhipu" => &ZAI,
        "ollama" => &OLLAMA,
        // 其余（含 openai 自己）不用改：OpenAI 方言就是默认值。
        _ => return None,
    })
}

/// 这一家吃不吃 `parallel_tool_calls`（「一轮里可以并行发多个工具」那个字段）。
///
/// ⚠️ **不是各家都吃，而且不吃的那几家会直接报错**：rig 按方言逐家拼请求体（rig-core
/// `providers/openai/options.rs::chat_options`），[`provider_dialect`] 命中的那四家 ——
/// DeepSeek / Moonshot / 智谱(ZAI) / Ollama —— 把这个字段标成「不支持」，而 rig 的默认策略
/// 是 `OnUnsupported::Error` ⇒ **请求还没出门就整轮失败**。2026-11-06 Windows 用户实测：
/// 「模型调用失败：`parallel_tool_calls` is not supported by deepseek model
/// `deepseek-flash`: DeepSeek does not document this parameter」。
///
/// 判据就取「有没有方言」这一刀：默认 OpenAI 方言吃（`send`），Anthropic 那边 `true` 是它的
/// 默认行为（rig 直接 omit，不报错），所以两家照发。
/// ⚠️ 以后往 `provider_dialect` 里加新方言时，先查那张表再决定这里要不要跟着关。
pub fn accepts_parallel_tool_calls(id: &str) -> bool {
    provider_dialect(id).is_none()
}

/// 没填模型名时，OpenAI 兼容端点回落到哪个模型。
///
/// ⚠️ 只在「一把 key 都没配」的极端兜底里用（`effective_model` 最后那句 `unwrap_or_else`）；
///    正常流程是 `ProviderSpec.default_model`（每个 provider 各自的默认）。
pub const DEFAULT_OPENAI_MODEL: &str = "gpt-5-codex";

/// 这次执行**实际会用**的 provider —— `active_provider` 填了用它，没填用**第一套已配
/// key 的 provider**（按 id 字典序，稳定）。
///
/// ⚠️ 不硬编码 openai：没配 key 就回 `None`（界面据此显示「还没配模型」，而不是凭空显示 gpt）。
pub fn effective_provider(s: &AssistantSettings) -> Option<String> {
    if let Some(p) = s
        .active_provider
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        // 激活的那个 provider 得有 key 才算数（key 被删了 active 就是悬空）。
        if s.keys.contains_key(p) {
            return Some(p.to_owned());
        }
    }
    // 回落：第一套已配 key 的 provider（按 id 字典序，跟界面下拉的顺序无关但稳定）。
    s.keys.keys().min().cloned()
}

/// 这次执行**实际会用**的模型名 —— `active_model` 填了用它；没填用该 provider 的
/// **默认模型**（`ProviderSpec.default_model`）。
///
/// ⚠️ 「探测到的第一个模型」是**界面层**的回落（模型下拉打开时把第一个写进
///    `active_model`），后端这里拿不到探测结果，只能用表里的默认 —— 但那个默认
///    只在「key 配了但模型列表一次都没拉过」的窄窗口里才用得上。
pub fn effective_model(s: &AssistantSettings) -> String {
    if let Some(m) = s
        .active_model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
    {
        return m.to_owned();
    }
    let provider = effective_provider(s);
    // 用户在设置里勾选的模型优先于「provider 的出厂默认」—— 那个默认（比如 deepseek-chat）
    // 往往根本不在用户的名单里，拿它显示/发请求都是错的（否则会出现「明明配了模型，
    // 输入框还显示还没配」）。
    if let Some(first) = provider
        .as_deref()
        .and_then(|p| s.keys.get(p))
        .and_then(|k| k.verified_models.first().or_else(|| k.models.first()))
    {
        return first.clone();
    }
    provider
        .as_deref()
        .and_then(provider_spec)
        .map(|s| s.default_model.to_owned())
        .unwrap_or_else(|| DEFAULT_OPENAI_MODEL.to_owned())
}

/// 一次解析出来的两项能力：**上下文窗口** + **最大输出**。
///
/// 两项**各管各的**（有的模型只知道其中一个），所以都包在 `Option` 里 ——
/// `None` = 「不知道」，**不是 0**。界面只该展示 `Some` 的那项，另一项留空让用户填。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Limits {
    /// 上下文窗口（端点/目录报的口径；执行时再扣回复预留得到有效输入预算）。
    pub context: Option<usize>,
    /// 单次回复最多能出多少 token。
    pub output: Option<usize>,
}

impl Limits {
    /// 只补自己**缺**的那项（已有的不动）—— 合并「端点报的」和「目录查的」用。
    fn fill_missing(self, other: Limits) -> Limits {
        Limits {
            context: self.context.or(other.context),
            output: self.output.or(other.output),
        }
    }
}

/// 从 `/v1/models` 的**一条记录**里抠出窗口和输出上限。
///
/// 各家字段名都不一样，挨个试（按各家官方文档 / 实际响应）：
///   上下文 —— `context_length`（OpenRouter）· `context_window` · `max_context_length`（Mistral）
///            · `max_input_tokens`（**Anthropic**，`/v1/models` 现在真的给）· `max_model_len`（vLLM / SGLang）
///   输出 —— `max_output_tokens` · `max_completion_tokens` · `top_provider.max_completion_tokens`（OpenRouter 嵌一层）
///
/// ⚠️⚠️ **绝对不要读 `max_tokens`**。它在 OpenAI 老语义里是「输入+输出总上限」，
///    在 Anthropic 的 `/v1/models` 里是「`max_tokens` **参数**的上限」= 输出上限 ——
///    一个名字两种意思。把它当上下文窗口读，Claude 的 200K / 1M 会变成 64K。
pub fn endpoint_limits(m: &serde_json::Value) -> Limits {
    const CONTEXT: &[&str] = &[
        "context_length",
        "context_window",
        "max_context_length",
        "max_input_tokens",
        "max_model_len",
    ];
    const OUTPUT: &[&str] = &["max_output_tokens", "max_completion_tokens"];

    let num = |keys: &[&str]| {
        keys.iter().find_map(|k| {
            m.get(*k)
                .and_then(|v| v.as_u64())
                .filter(|n| *n > 0)
                .map(|n| n as usize)
        })
    };
    let mut got = Limits {
        context: num(CONTEXT),
        output: num(OUTPUT),
    };
    // OpenRouter 把输出上限嵌在 `top_provider` 里（顶层只有 `context_length`）。
    if let Some(tp) = m.get("top_provider") {
        got = got.fill_missing(endpoint_limits(tp));
    }
    got
}

/// 这个模型的两项能力 —— **先查端点自报**，再查目录，最后用名字族兜底；
/// 三项都空才是「不知道」（两项都是 `None`）。
pub fn limits_known(model: &str) -> Limits {
    // 注意：端点自报在这里由调用方处理（endpoint_limits），本函数只负责目录 + 族兜底。
    let from_catalog = catalog_lookup(model);
    from_catalog.or_else(|| family_fallback(model)).unwrap_or_default()
}

// ── 目录查询（数据在 `catalog.rs`，这里只管「怎么查」）─────────────────────

/// 去目录里查一个模型 —— 精确 → 变体/日期后缀 → **最长前缀**，命中就回。
///
/// 用户手里的 id 跟目录里的写法**很少一字不差**（`gpt-4o-2024-08-06`、
/// `openai/gpt-4o`、`models/gemini-2.5-pro`、`z-ai/glm-4.6` 都是同一个东西），
/// 所以先把 id 摊成几个候选键逐个精确查，最后才退到前缀。
fn catalog_lookup(model: &str) -> Option<Limits> {
    let base = model.trim().to_lowercase();
    if base.is_empty() {
        return None;
    }
    let mut keys: Vec<String> = Vec::new();
    let mut cur = base.clone();
    // Gemini 的名单里带 `models/` 前缀。
    if let Some(rest) = cur.strip_prefix("models/") {
        cur = rest.to_owned();
    }
    keys.push(cur.clone());
    // `openai/gpt-4o` / `moonshotai/kimi-k2` ⇒ 再试裸名（目录里两种形态都有，
    // 中转网关用户手输的又常是带前缀那种）。
    if let Some(idx) = cur.find('/') {
        let tail = cur[idx + 1..].to_owned();
        keys.push(tail.clone());
        cur = tail;
    }
    // OpenRouter 的变体后缀（`:free` / `:nitro` …）。**别乱剥冒号** ——
    // ollama 的 `qwen2.5:7b` 那个冒号是型号的一部分。
    for suffix in [":free", ":nitro", ":thinking", ":online"] {
        if let Some(rest) = cur.strip_suffix(suffix) {
            cur = rest.to_owned();
            keys.push(cur.clone());
        }
    }
    // 日期戳（`-20250514` / `-2025-08-06`）和 `-latest`：目录里的键不带这些。
    if let Some(rest) = strip_date_suffix(&cur) {
        cur = rest.to_owned();
        keys.push(cur.clone());
    }
    if let Some(rest) = cur.strip_suffix("-latest") {
        cur = rest.to_owned();
        keys.push(cur.clone());
    }

    for k in &keys {
        if let Some((_, ctx, out)) = crate::assistant::catalog::ENTRIES
            .iter()
            .find(|(id, _, _)| id == k)
        {
            return Some(limits_of(*ctx, *out));
        }
    }

    // 精确查不到 ⇒ 用最干净的那个键做**最长前缀**匹配。
    // ⚠️ 边界只认 `-` 和 `:`：`gpt-4.1` **不许**命中 `gpt-4`（`.` 不是型号分隔符）。
    let key = cur.as_str();
    let mut best: Option<(&str, u32, u32)> = None;
    for (id, ctx, out) in crate::assistant::catalog::ENTRIES {
        if key.len() <= id.len() || !key.starts_with(id) {
            continue;
        }
        // `key.len() > id.len()` 上面已经判过 ⇒ 这里一定还有字符；用 `let else` 而不是 `?`，
        // 免得哪天条件改了变成「整条函数提前返回」。
        let Some(next) = key[id.len()..].chars().next() else {
            continue;
        };
        if next != '-' && next != ':' {
            continue;
        }
        if best.map_or(true, |(b, _, _)| id.len() > b.len()) {
            best = Some((id, *ctx, *out));
        }
    }
    best.map(|(_, ctx, out)| limits_of(ctx, out))
}

/// 目录里的 `0` 是「这项没给」—— 转成 `None`，别当成 0 token 往外传。
fn limits_of(context: u32, output: u32) -> Limits {
    Limits {
        context: (context > 0).then_some(context as usize),
        output: (output > 0).then_some(output as usize),
    }
}

/// 去掉尾部的日期戳：`-20250514` / `-2025-08-06`。不是日期就回 `None`。
fn strip_date_suffix(s: &str) -> Option<&str> {
    let (head, tail) = s.rsplit_once('-')?;
    if tail.len() == 8 && tail.bytes().all(|b| b.is_ascii_digit()) {
        return Some(head);
    }
    let (head2, mid) = head.rsplit_once('-')?;
    let (head3, year) = head2.rsplit_once('-')?;
    if tail.len() == 2
        && mid.len() == 2
        && year.len() == 4
        && [tail, mid, year]
            .iter()
            .all(|x| x.bytes().all(|b| b.is_ascii_digit()))
    {
        return Some(head3);
    }
    None
}

/// 名字族兜底：目录查不到的 Agnes AI / Sapiens AI 系列，按模型世代给一个保守估计。
///
/// 设计动机（2026-11-16）：
///   • Agnes 不是 LiteLLM / OpenRouter 的录入对象，社区数据暂时搜不到；
///   • 用户配完Projecty就会撞「上下文窗口必填」报错，体验极差；
///   • 不编入 `catalog::ENTRIES`（该表只放「别人报过的值」），但这里作为最后防线兜一下；
///   • 优先级：**低于端点自报和目录精确匹配**，只在两者都返回 None 时生效。
///
/// 取值依据：Phaseo / quidproquo / GitHub issue #136 实测共识
///   - agnes-2.5-flash / agnes-3.0-flash → 512K
///   - agnes-2.5-pro （官方标 1M，实测上限 524K）→ 524288
///   - image / video 衍生模型 → 同 flash 档位
fn family_fallback(model: &str) -> Option<Limits> {
    let m = model.trim().to_lowercase();
    // 生成类（生图 / 生视频）**不兜**：它们走 /chat/completions 直接 400（2026-11-16
    // 实测 Agnes："Use /v1/images/generations" / "Use /v1/videos"），上下文 / 输出上限
    // 对它们没有意义。显式排除，防将来出现 `agnes-2.6-image` 这类命名被前缀误吃。
    if m.contains("-image") || m.contains("-video") {
        return None;
    }
    // 核心型号：agnes-2.x* 或 agnes-3.0* 都走 512K；2.5-pro 单独一档。
    if m.starts_with("agnes-2.") || m.starts_with("agnes-3.0") {
        return Some(limits_of(512_000, 65_536));
    }
    if m == "agnes-2.5-pro" {
        return Some(limits_of(524_288, 65_536));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 配置里填了 `active_model` ⇒ 用它；没填 ⇒ 按 `active_provider` / 第一套已配 key 回落。
    #[test]
    fn effective_model_falls_back_by_provider() {
        use crate::config::ProviderKey;
        let mut keys = std::collections::HashMap::new();
        keys.insert(
            "deepseek".to_owned(),
            ProviderKey {
                api_key: "sk-x".to_owned(),
                host: None,
                ..Default::default()
            },
        );
        keys.insert(
            "openai".to_owned(),
            ProviderKey {
                api_key: "sk-y".to_owned(),
                host: None,
                ..Default::default()
            },
        );

        // 填了 active_model ⇒ 原样用。
        let filled = AssistantSettings {
            active_model: Some(" my-model ".to_owned()),
            keys: keys.clone(),
            ..Default::default()
        };
        assert_eq!(effective_model(&filled), "my-model");

        // 没填 ⇒ active_provider 那套的默认模型。
        let blank = AssistantSettings {
            active_provider: Some("deepseek".to_owned()),
            keys: keys.clone(),
            ..Default::default()
        };
        assert_eq!(effective_model(&blank), "deepseek-chat");

        // active_provider 也没填 ⇒ 第一套已配 key（字典序 deepseek < openai）的默认模型。
        let no_active = AssistantSettings {
            keys: keys.clone(),
            ..Default::default()
        };
        assert_eq!(effective_provider(&no_active).as_deref(), Some("deepseek"));
        assert_eq!(effective_model(&no_active), "deepseek-chat");

        // 一把 key 都没配 ⇒ effective_provider = None（不硬编码 openai）。
        let empty = AssistantSettings::default();
        assert_eq!(effective_provider(&empty), None);
    }

    /// 上下文窗口只来自目录：查得到就是那个数，查不到就是「不知道」。
    #[test]
    fn context_window_from_catalog_only() {
        assert_eq!(limits_known("claude-sonnet-4-5").context, Some(200_000));
        assert_eq!(limits_known("gemini-2.5-pro").context, Some(1_048_576));
        assert_eq!(limits_known("gpt-4o-mini").context, Some(128_000));
        // 目录没收录 ⇒ None（界面留空让用户填，不按名字族猜）
        assert_eq!(limits_known("step-5").context, None);
        assert_eq!(limits_known("").context, None);
    }

    /// 同一族的不同型号各自按目录里的真值走，不靠名字族近似。
    #[test]
    fn deepseek_models_from_catalog() {
        assert_eq!(limits_known("deepseek-reasoner").context, Some(131_072));
        assert_eq!(limits_known("deepseek-chat").context, Some(131_072));
        // R1 原版是 64K
        assert_eq!(limits_known("deepseek-r1-0528").context, Some(65_536));
        // V4 系 1M
        assert_eq!(limits_known("deepseek-flash").context, Some(1_000_000));
        assert_eq!(limits_known("deepseek-v4-pro").context, Some(1_000_000));
    }

    /// 实际传进来的 id 跟目录里的写法很少一字不差 —— 日期戳 / `provider/` 前缀 /
    /// `models/` / `-latest` 都得认得，否则「配好就报得出准确值」是空话。
    #[test]
    fn catalog_matches_loose_ids() {
        // 日期戳（`-2024-08-06` 这种带横线的，和 `-20250514` 这种连写的）
        assert_eq!(limits_known("gpt-4o-2024-08-06").context, Some(128_000));
        assert_eq!(
            limits_known("claude-sonnet-4-5-20250929").context,
            Some(200_000)
        );
        // `provider/` 前缀（中转网关用户手输的就是这个形态）
        assert_eq!(limits_known("openai/gpt-4o").context, Some(128_000));
        // OpenRouter 的 `vendor/model` 原样就在目录里
        assert_eq!(limits_known("z-ai/glm-4.6").context, Some(204_800));
        // Gemini 的名单带 `models/`
        assert_eq!(
            limits_known("models/gemini-2.5-pro").context,
            Some(1_048_576)
        );
        // `-latest` 别名
        assert_eq!(limits_known("glm-4.6-latest").context, Some(200_000));
        // 最长前缀：`gpt-4o-mini` 精确命中，不许被 `gpt-4o` 吃掉
        assert_eq!(limits_known("gpt-4o-mini").context, Some(128_000));
        // ⚠️ `.` 不是型号分隔符：`gpt-4.5-preview` **不许**命中 `gpt-4`（8K）
        assert_eq!(limits_known("gpt-4.5-preview").context, None);
    }

    /// 输出上限**没有族表**：目录没收录就是不知道（不同型号 8K / 64K / 393K 差太远，
    /// 猜一个不如不猜）。
    #[test]
    fn output_limit_only_from_catalog() {
        assert_eq!(limits_known("claude-sonnet-4-5").output, Some(64_000));
        assert_eq!(limits_known("gpt-5").output, Some(128_000));
        assert_eq!(limits_known("my-gateway-internal-v3").output, None);
        // 目录里有上下文、没给输出的条目 ⇒ 只回上下文
        assert_eq!(
            limits_known("deepseek-chat"),
            Limits {
                context: Some(131_072),
                output: Some(8_192)
            }
        );
    }

    /// Agnes AI / Sapiens AI 系列走名字族兜底（目录里没有）：flash 系 512K，pro 实测 524K。
    #[test]
    fn agnes_family_fallback() {
        // flash 系列任意变体都命中 512K
        assert_eq!(limits_known("agnes-2.5-flash").context, Some(512_000));
        assert_eq!(limits_known("agnes-3.0-flash").context, Some(512_000));
        assert_eq!(limits_known("agnes-2.0-flash").context, Some(512_000));
        assert_eq!(limits_known("agnes-2.5-pro").context, Some(524_288));
        // ⚠️ image / video 衍生型号**不兜**：chat 接口直接 400，上下文没有意义
        //（2026-11-16 实测 Agnes 400："Use /v1/images/generations" / "Use /v1/videos"）。
        assert_eq!(limits_known("agnes-image-2.5-flash").context, None);
        assert_eq!(limits_known("agnes-image-2.0-flash").context, None);
        assert_eq!(limits_known("agnes-video-2.5-flash").context, None);
        // 输出上限：flash 给 65K，image/video 没给（None）
        assert_eq!(limits_known("agnes-2.5-flash").output, Some(65_536));
        // 带 provider 前缀也能认
        assert_eq!(
            limits_known("sapiens-ai/agnes-2.5-flash"),
            Limits {
                context: Some(512_000),
                output: Some(65_536)
            }
        );
    }

    /// 端点 `/v1/models` 的字段名各家不同 —— 一个函数认全。
    ///
    /// ⚠️⚠️ 最要紧的一条：**`max_tokens` 不许当上下文窗口读**。Anthropic 的
    /// `/v1/models` 里它是「`max_tokens` 参数的上限」（= 输出上限），老 OpenAI 语义里
    /// 又是「输入+输出总上限」—— 一个名字两种意思，读错就会把 Claude 的 200K 记成 64K。
    #[test]
    fn endpoint_fields_per_vendor() {
        // Anthropic：窗口只认 max_input_tokens
        let a = serde_json::json!({
            "id": "claude-opus-5", "max_input_tokens": 200_000, "max_tokens": 64_000
        });
        assert_eq!(endpoint_limits(&a).context, Some(200_000));
        assert_eq!(endpoint_limits(&a).output, None);
        // 只有 max_tokens 的老网关 ⇒ 一项都不认（宁可不知道，也别记错）
        let b = serde_json::json!({ "id": "x", "max_tokens": 8_192 });
        assert_eq!(
            endpoint_limits(&b),
            Limits::default(),
            "只有 max_tokens ⇒ 两项都不知道"
        );
        // OpenRouter：顶层 context_length + 嵌在 top_provider 里的输出上限
        let c = serde_json::json!({
            "id": "x", "context_length": 128_000,
            "top_provider": { "max_completion_tokens": 16_384 }
        });
        assert_eq!(
            endpoint_limits(&c),
            Limits {
                context: Some(128_000),
                output: Some(16_384)
            }
        );
        // vLLM / SGLang 的 max_model_len
        let d = serde_json::json!({ "id": "x", "max_model_len": 32_768 });
        assert_eq!(endpoint_limits(&d).context, Some(32_768));
        // 0 / 缺字段 / 非数字都当「没说」
        let e = serde_json::json!({ "id": "x", "context_length": 0, "max_output_tokens": null });
        assert_eq!(
            endpoint_limits(&e),
            Limits::default(),
            "0 / 缺字段 / 非数字 ⇒ 两项都不知道"
        );
    }

    /// 「不确定就不展示」：目录里没有就是 `None`，连名字里带 `claude` / `kimi` 的
    /// 自建别名也不例外 —— 猜一个 200K 出来比留空更糟。
    #[test]
    fn unknown_model_is_none_not_guessed() {
        assert_eq!(limits_known("my-gateway-internal-v3").context, None);
        assert_eq!(limits_known("").context, None);
        assert_eq!(limits_known("gw-claude-proxy").context, None);
        assert_eq!(limits_known("my-kimi-gateway").context, None);
        assert_eq!(limits_known("deepseek-flash").context, Some(1_000_000));
    }

    /// `parallel_tool_calls` 只发给吃它的方言。rig 那边**不吃就报错**（不是忽略），
    /// 所以这四家一旦跟着发，用户看到的是整轮失败 —— 2026-11-06 Windows 上 deepseek 那条报错。
    #[test]
    fn parallel_tool_calls_goes_only_to_dialects_that_take_it() {
        for id in ["deepseek", "moonshot", "zhipu", "ollama"] {
            assert!(
                !accepts_parallel_tool_calls(id),
                "{id} 的方言不吃 parallel_tool_calls，不能发"
            );
        }
        for id in [
            "openai",
            "anthropic",
            "qwen",
            "custom:网关",
            "openai-compat:本地",
            "anthropic-compat:中转",
            "",
        ] {
            assert!(accepts_parallel_tool_calls(id), "{id} 该发");
        }
        // 判据只有一条：有没有方言。加了方言却没查 rig 那张表 ⇒ 这条测试逼人去查。
        for id in ["deepseek", "moonshot", "zhipu", "ollama"] {
            assert!(provider_dialect(id).is_some(), "{id} 该有方言");
        }
    }
}
