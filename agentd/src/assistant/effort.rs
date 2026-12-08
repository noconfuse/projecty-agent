//! 思考强度（reasoning effort）：界面上的一个档位 → 各家请求里的字段。
//!
//! 「想多久」是模型自己的可调量，但**字段名、取值集合、关得掉关不掉各家都不一样**：
//!
//! | 家 | 开关 | 档位 |
//! |---|---|---|
//! | OpenAI | `reasoning_effort: none` | `reasoning_effort: minimal/low/medium/high`（gpt-5.1 起 `none` 顶替 `minimal`） |
//! | Anthropic | `thinking.type: disabled` | `thinking.type: adaptive` + `output_config.effort` |
//! | DeepSeek | `thinking.type: enabled/disabled` | `reasoning_effort: low/high/max` |
//! | Moonshot | `thinking.type: disabled`（k2.6） | `reasoning_effort: low/high/max`（k3） |
//! | 智谱 GLM | `thinking.type: enabled/disabled` | `reasoning_effort: low/high/max`（5.3 起关不掉） |
//! | 通义千问 | `enable_thinking` | `thinking_budget`（token 数） |
//! | Ollama | `reasoning_effort: none` | `reasoning_effort: low/medium/high` |
//!
//! **映射不自己写**：除通义外，全部交给 rig 的 [`GenerationOptions`] —— 它按 provider
//! 方言（[`crate::assistant::caps::provider_dialect`]）选一套拼法，再拿内置的模型能力表
//! （`rig::catalog`）核对这个模型认不认这一档。**核对不上就按
//! [`OnUnsupported::Ignore`] 跳过**，不会因为「这个模型没这一档」把整轮请求打挂。
//!
//! 通义没有 rig 方言（DashScope 不在它的 provider 表里），参数自己拼；自建网关
//! （`custom:*` / `openai-compat:*`）同理，按 `reasoning_effort` 这个通用写法发。

use rig::catalog::{Catalog, ReasoningSupport};
use rig::completion::{Effort, GenerationOptions, OnUnsupported, Reasoning};
use rig::providers::registry::ProviderId;
use serde_json::json;

/// 界面上的档位，由浅到深。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// 明确要求「别想」。模型关不掉时这一档会被跳过（请求照常发）。
    Off,
    Low,
    Medium,
    High,
    Max,
}

/// 下拉里的全部档位，顺序即展示顺序。
pub const LEVELS: &[Level] = &[
    Level::Off,
    Level::Low,
    Level::Medium,
    Level::High,
    Level::Max,
];

impl Level {
    /// 读配置里的字符串。认不出 ⇒ `None`（当作「没配」，走厂家默认）。
    ///
    /// `minimal` / `xhigh` / `none` / `disabled` 是别家的写法，手改配置时一并认下来
    /// 映射到最近的档位，免得写错一个词就整段配置失效。
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "disabled" => Some(Self::Off),
            "low" | "minimal" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            "max" | "xhigh" => Some(Self::Max),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Max => "max",
        }
    }

    /// 交给 rig 的跨家档位。
    fn reasoning(self) -> Reasoning {
        match self {
            Self::Off => Reasoning::Off,
            Self::Low => Reasoning::Effort(Effort::Low),
            Self::Medium => Reasoning::Effort(Effort::Medium),
            Self::High => Reasoning::Effort(Effort::High),
            Self::Max => Reasoning::Effort(Effort::Max),
        }
    }

    /// 通义的思考预算（token）。官方只保证「整数」，上限随模型不同，
    /// 这里给的是各档的常用值 —— 偏小的一侧取值，宁可少想也别顶到模型上限报错。
    fn budget(self) -> u32 {
        match self {
            Self::Off => 0,
            Self::Low => 1_024,
            Self::Medium => 4_096,
            Self::High => 16_384,
            Self::Max => 32_768,
        }
    }
}

/// 这次请求要往 rig 里挂什么。
#[derive(Default)]
pub struct Plan {
    /// 交给 rig 的跨家档位（它按方言 + 模型能力表拼字段）。
    pub options: Option<GenerationOptions>,
    /// 原样并进请求体的字段（rig 没有方言的那几家，参数自己拼）。
    pub extra: Option<serde_json::Value>,
}

/// 按配置里的档位算出这次请求要挂什么。没配 ⇒ 空计划（一个字都不发，走厂家默认）。
pub fn plan(provider: &str, model: &str, level: Option<Level>) -> Plan {
    let Some(level) = level else {
        return Plan::default();
    };
    if let Some(extra) = gateway_params(provider, model, level) {
        return Plan {
            options: None,
            extra: Some(extra),
        };
    }
    Plan {
        options: Some(
            GenerationOptions::default()
                .reasoning(level.reasoning())
                .on_unsupported(OnUnsupported::Ignore),
        ),
        extra: None,
    }
}

/// 读配置里的档位。写了但认不出来 ⇒ 记一条日志，按「没配」处理（宁可走厂家默认，
/// 也别因为一个拼错的词把整轮请求打挂）。
pub fn level_from(raw: Option<&str>) -> Option<Level> {
    let raw = raw.map(str::trim).filter(|s| !s.is_empty())?;
    match Level::parse(raw) {
        Some(level) => Some(level),
        None => {
            tracing::warn!(value = raw, "思考强度认不出来，按「不设置」处理");
            None
        }
    }
}

/// rig 没有方言的端点，参数得自己拼。
///
/// - **通义**：`enable_thinking` 开开关、`thinking_budget` 限长度。非思考模型一个字都不发。
/// - **自建网关**（`custom:*` / `openai-compat:*`）：`reasoning_effort` —— OpenRouter /
///   vLLM / LiteLLM 这一路的通用写法。
///
/// 其余（含 `anthropic-compat:*`）返回 `None`，交给 rig。
fn gateway_params(provider: &str, model: &str, level: Level) -> Option<serde_json::Value> {
    if provider == "qwen" {
        if !qwen_thinks(model) {
            return None;
        }
        return Some(match level {
            Level::Off => json!({ "enable_thinking": false }),
            _ => json!({ "enable_thinking": true, "thinking_budget": level.budget() }),
        });
    }
    if provider.starts_with("custom") || provider.starts_with("openai-compat") {
        let word = match level {
            Level::Off => "none",
            other => other.as_str(),
        };
        return Some(json!({ "reasoning_effort": word }));
    }
    None
}

/// 这个千问模型有没有思考模式。`qwen-max` / `qwen-plus` 这些没有，硬发 `enable_thinking`
/// 会被端点拒掉。
fn qwen_thinks(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    m.starts_with("qwen3") || m.starts_with("qwq") || m.contains("thinking")
}

/// 某个 provider + 模型认哪些档位 —— 设置页据此只摆能用的那几个。
pub struct Support {
    /// 这个模型到底有没有可调的东西。`false` ⇒ 设置页不摆这个开关。
    pub supported: bool,
    /// 能选的档位，**含 `off`**（关不掉就没有它）。顺序即展示顺序。
    pub levels: Vec<&'static str>,
}

impl Support {
    /// 表里没这个模型时的口径：当作支持、档位全给（表是否决清单，不是白名单）。
    fn all() -> Self {
        Self {
            supported: true,
            levels: LEVELS.iter().map(|l| l.as_str()).collect(),
        }
    }

    /// 不支持 ⇒ 界面不摆这个开关。两种情形：还没配 provider / 模型；内置表明写这个模型
    /// 不想（`gpt-4o` 这类）。
    pub fn none() -> Self {
        Self {
            supported: false,
            levels: Vec::new(),
        }
    }

    /// 按内置表的一行算。
    ///
    /// ⚠️ `levels` 为空不等于「不知道」，而是**这个模型不收档位**（`glm-4.6` 只有开关，
    /// 传 `reasoning_effort` 会被 rig 判成不支持）—— 这种模型能关就只摆 `off`，
    /// 关不掉（`reasoning_options: []` 的常思考模型）就整个不摆。
    fn from_row(r: &ReasoningSupport) -> Self {
        if !r.supported {
            return Self::none();
        }
        let mut levels: Vec<&'static str> = Vec::new();
        if r.can_disable {
            levels.push(Level::Off.as_str());
        }
        levels.extend(r.levels.iter().map(|e| e.as_str()));
        Self {
            supported: !levels.is_empty(),
            levels,
        }
    }
}

/// 查这个 provider + 模型的能力。
pub fn support(provider: &str, model: &str) -> Support {
    // 还没配 provider / 模型 ⇒ 没什么可调。
    if provider.trim().is_empty() || model.trim().is_empty() {
        return Support::none();
    }
    if provider == "qwen" {
        return if qwen_thinks(model) {
            Support::all()
        } else {
            Support::none()
        };
    }
    match catalog_reasoning(provider, model) {
        Some(r) => Support::from_row(r),
        None => Support::all(),
    }
}

/// 内置模型能力表里这一行的思考支持。表里没有 ⇒ `None`。
fn catalog_reasoning(provider: &str, model: &str) -> Option<&'static ReasoningSupport> {
    let id = ProviderId::catalog(vendor_of(provider)?)?;
    let spec = Catalog::builtin().find(id, model)?;
    Some(&spec.reasoning)
}

/// 我们的 provider id → 内置表里的 vendor 名。
///
/// ⚠️ `zhipu` 在表里叫 `zai`（同一家，两个域名）；通义不在表里（`None`）。
fn vendor_of(provider: &str) -> Option<&'static str> {
    Some(match provider {
        "openai" => "openai",
        "anthropic" => "anthropic",
        "deepseek" => "deepseek",
        "moonshot" => "moonshot",
        "zhipu" => "zai",
        "ollama" => "ollama",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 没配档位 ⇒ 空计划，请求里一个字段都不多。
    #[test]
    fn no_level_sends_nothing() {
        let p = plan("deepseek", "deepseek-flash", None);
        assert!(p.options.is_none());
        assert!(p.extra.is_none());
    }

    /// 有档位 ⇒ 走 rig 的跨家映射，并且**不许**因为模型不认就把请求打挂。
    #[test]
    fn level_goes_through_rig_and_never_errors() {
        let p = plan("deepseek", "deepseek-flash", Level::parse("high"));
        let opts = p.options.expect("deepseek 该走 rig 的映射");
        assert_eq!(opts.reasoning, Some(Reasoning::Effort(Effort::High)));
        assert_eq!(opts.unsupported_policy(), OnUnsupported::Ignore);
        assert!(p.extra.is_none());
    }

    /// 通义自己拼：开关 + 预算，非思考模型一个字都不发。
    #[test]
    fn qwen_carries_thinking_budget() {
        let p = plan("qwen", "qwen3.8-max", Some(Level::High));
        assert!(p.options.is_none());
        let v = p.extra.expect("通义走 additional_params");
        assert_eq!(v["enable_thinking"], json!(true));
        assert_eq!(v["thinking_budget"], json!(16_384));

        let off = plan("qwen", "qwen3.8-max", Some(Level::Off)).extra.unwrap();
        assert_eq!(off["enable_thinking"], json!(false));

        // `qwen-max` 没有思考模式 ⇒ 什么都不发。
        assert!(plan("qwen", "qwen-max", Some(Level::High)).extra.is_none());
    }

    /// 自建网关按通用写法发 `reasoning_effort`。
    #[test]
    fn gateway_uses_reasoning_effort() {
        let p = plan("custom:内网网关", "any-model", Some(Level::Low));
        assert_eq!(p.extra.unwrap(), json!({ "reasoning_effort": "low" }));
        let off = plan("openai-compat:proxy", "m", Some(Level::Off))
            .extra
            .unwrap();
        assert_eq!(off, json!({ "reasoning_effort": "none" }));
    }

    /// 配置里的字符串容错：别家的写法也认。
    #[test]
    fn parse_accepts_other_spellings() {
        assert_eq!(Level::parse("HIGH"), Some(Level::High));
        assert_eq!(Level::parse("none"), Some(Level::Off));
        assert_eq!(Level::parse("minimal"), Some(Level::Low));
        assert_eq!(Level::parse("xhigh"), Some(Level::Max));
        assert_eq!(Level::parse("乱写"), None);
    }

    /// 内置表说这个模型不想 ⇒ 设置页不摆开关；表里没有 ⇒ 不拦着。
    #[test]
    fn support_follows_the_builtin_table() {
        // gpt-4o 在表里明写 reasoning: false。
        assert!(!support("openai", "gpt-4o").supported);
        // gpt-5 是思考模型，档位里有 low；但它关不掉思考（表里没有 none）⇒ 不摆 off。
        let gpt5 = support("openai", "gpt-5");
        assert!(gpt5.supported);
        assert!(gpt5.levels.contains(&"low"));
        assert!(!gpt5.levels.contains(&"off"), "gpt-5 关不掉思考");
        // gpt-5.1 起可以（`none`）⇒ 摆 off。
        assert!(support("openai", "gpt-5.1").levels.contains(&"off"));
        // 表里查不到的模型（自建别名 / 新模型）不拦。
        assert!(support("openai", "my-private-alias").supported);
        assert!(support("custom:内网", "whatever").supported);
        // 还没配 provider。
        assert!(!support("", "").supported);
    }

    /// DeepSeek 只认 low/high/max —— 表里有具体档位时按表来，别摆 medium。
    #[test]
    fn deepseek_levels_come_from_the_table() {
        let s = support("deepseek", "deepseek-flash");
        assert!(s.supported);
        assert!(!s.levels.contains(&"medium"), "deepseek 没有 medium 档");
        assert!(s.levels.contains(&"max"));
        assert!(s.levels.contains(&"off"));
    }

    /// 只有开关没有档位的模型（GLM-4.6）：能关就只摆 `off`，别摆一排没用的档位。
    #[test]
    fn toggle_only_model_offers_just_off() {
        let s = support("zhipu", "glm-4.6");
        assert!(s.supported);
        assert_eq!(s.levels, vec!["off"]);
    }
}
