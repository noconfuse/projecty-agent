//! 模型服务商错误 → 人话。**全应用唯一出口**。
//!
//! 为什么单独一个模块（2026-10-31 用户）：额度用完时弹窗里摆的是
//! `ProviderResponseError: status 402 Payment Required: {"error":{"message":"Insufficient
//! Balance (request_id: …)","type":"insufficient_balance_error",…}}` —— 用户看不懂，
//! 也不知道下一步该干嘛。要求「统一调整，不要留长尾」：**以后接任何一家新模型都不许再写一遍**。
//!
//! 所以这里**不按厂商分支**，只按两样东西认：
//!   1. HTTP 状态码（401 / 402 / 403 / 404 / 413 / 429 / 5xx）；
//!   2. 服务商原话里的**语义关键词**（余额、额度、限流、上下文超长、Key 无效…）。
//! 各家措辞不同但语义收敛，加一家新模型不需要动这里；真出现没见过的说法，把关键词加进
//! [`HINTS`] 就够了 —— 那是**一张表**，不是一条分支。
//!
//! ⚠️ 能拿到结构化字段时优先用结构化字段（rig 的 `provider_response_status()` /
//!    `provider_response_json()`），拿不到才回退到字符串解析 —— 别反过来，解析字符串是兜底。

use serde_json::Value;

/// 一条错误的「人话」。
pub struct Friendly {
    /// 给用户看的一句话（已经能直接进弹窗）。
    pub message: String,
    /// 服务商原话 + 状态码 + request id，塞进「细节」折叠区，排查时才展开。
    pub detail: Option<String>,
}

/// 认不出也**绝不原样回吐**：至少把 rig 那层脚手架剥掉，只留服务商那句原话。
pub fn friendly(raw: &str) -> Friendly {
    let parsed = Parsed::from_text(raw);
    compose(&parsed)
}

/// 有结构化错误时优先走这条（状态码和 body 都是 rig 给的，不用猜）。
pub fn friendly_prompt_error(e: &rig::completion::PromptError) -> Friendly {
    let status = e.provider_response_status().map(|s| s.as_u16());
    let body = e.provider_response_json().ok().flatten();
    let request_id = e.provider_request_id().map(str::to_owned);
    let mut parsed = match body {
        Some(v) => Parsed::from_json(status, &v),
        None => Parsed::from_text(&e.to_string()),
    };
    // 结构化状态码比字符串里猜出来的可信。
    if status.is_some() {
        parsed.status = status;
    }
    if parsed.request_id.is_none() {
        parsed.request_id = request_id;
    }
    compose(&parsed)
}

/// 拆出来的零件。
#[derive(Default)]
struct Parsed {
    status: Option<u16>,
    /// 服务商原话（`error.message` / `message` / `detail` 里最像人话的那句）。
    provider_message: Option<String>,
    /// 机器码（`error.type` / `error.code` / `code`），只用来做语义匹配，不给用户看。
    code: Option<String>,
    request_id: Option<String>,
    /// 原始全文，用于最后兜底展示。
    raw: String,
}

impl Parsed {
    fn from_text(raw: &str) -> Self {
        let mut p = Parsed {
            status: find_status(raw),
            raw: raw.to_owned(),
            ..Default::default()
        };
        if let Some(v) = find_json(raw) {
            let j = Parsed::from_json(p.status, &v);
            p.provider_message = j.provider_message;
            p.code = j.code;
            p.request_id = j.request_id;
        } else {
            // 没有 JSON body：把 `XxxError: ` / `status 402 Payment Required:` 这类
            // rig 自己的脚手架剥掉，剩下的才是服务商原话。
            p.provider_message = strip_scaffold(raw);
        }
        p
    }

    fn from_json(status: Option<u16>, v: &Value) -> Self {
        let err = v.get("error").unwrap_or(v);
        // 不同家的信封长这样：`{error:{message,type,code}}` / `{message}` /
        // `{error:"一句话"}` / `{detail}` / `{errors:[{message}]}` —— 都试着捞一遍。
        let provider_message = pick_str(err, &["message", "detail", "msg"])
            .or_else(|| pick_str(v, &["message", "detail", "msg"]))
            .or_else(|| err.as_str().map(str::to_owned))
            .or_else(|| {
                v.get("errors")
                    .and_then(|e| e.as_array())
                    .and_then(|a| a.first())
                    .and_then(|e| pick_str(e, &["message", "detail"]))
            });
        let code = pick_str(err, &["type", "code", "status"])
            .or_else(|| pick_str(v, &["type", "code", "status"]));
        let request_id = pick_str(v, &["request_id"])
            .or_else(|| pick_str(err, &["request_id"]))
            .or_else(|| {
                // 有的把 request_id 塞在 message 里：`Insufficient Balance (request_id: xxx)`
                provider_message.as_deref().and_then(embedded_request_id)
            });
        Parsed {
            status,
            provider_message,
            code,
            request_id,
            raw: v.to_string(),
        }
    }

    /// 语义匹配用的「大杂烩」小写串：原话 + 机器码 + 全文。
    /// 全文也放进来是因为有的服务商把关键信息放在没解析到的字段里。
    fn haystack(&self) -> String {
        let mut s = String::new();
        if let Some(m) = &self.provider_message {
            s.push_str(m);
            s.push(' ');
        }
        if let Some(c) = &self.code {
            s.push_str(c);
            s.push(' ');
        }
        s.push_str(&self.raw);
        s.to_lowercase()
    }
}

fn pick_str(v: &Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(s) = v.get(*k).and_then(Value::as_str) {
            let s = s.trim();
            if !s.is_empty() {
                return Some(s.to_owned());
            }
        }
    }
    None
}

fn embedded_request_id(msg: &str) -> Option<String> {
    let lower = msg.to_lowercase();
    let at = lower.find("request_id")?;
    let rest = &msg[at..];
    let rest = rest.split([':', '：']).nth(1)?;
    let id: String = rest
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    (!id.is_empty()).then_some(id)
}

/// `status 402` / `HTTP 402` / `402 Payment Required` / `code: 402` 都能认。
fn find_status(raw: &str) -> Option<u16> {
    let lower = raw.to_lowercase();
    for marker in ["status ", "status:", "http ", "http:", "code ", "code:"] {
        let mut from = 0;
        while let Some(at) = lower[from..].find(marker) {
            let start = from + at + marker.len();
            let digits: String = lower[start..]
                .chars()
                .skip_while(|c| *c == ' ' || *c == '"' || *c == '=')
                .take_while(char::is_ascii_digit)
                .collect();
            if digits.len() == 3 {
                if let Ok(n) = digits.parse::<u16>() {
                    if (400..=599).contains(&n) {
                        return Some(n);
                    }
                }
            }
            from = start;
        }
    }
    // 没有标记：找第一个独立的三位数，且必须落在 4xx/5xx。
    let bytes: Vec<char> = raw.chars().collect();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let mut j = i;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            let boundary_left = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
            let boundary_right = j == bytes.len() || !bytes[j].is_ascii_alphanumeric();
            if boundary_left && boundary_right && j - i == 3 {
                let n: u16 = bytes[i..j].iter().collect::<String>().parse().ok()?;
                if (400..=599).contains(&n) {
                    return Some(n);
                }
            }
            i = j;
        } else {
            i += 1;
        }
    }
    None
}

/// 从一段文本里抠出 JSON body（第一个 `{` 到最后一个 `}`）。
fn find_json(raw: &str) -> Option<Value> {
    let start = raw.find('{')?;
    let end = raw.rfind('}')?;
    if end <= start {
        return None;
    }
    serde_json::from_str(&raw[start..=end]).ok()
}

/// 剥掉 rig 的脚手架，只留服务商原话。
fn strip_scaffold(raw: &str) -> Option<String> {
    let mut s = raw.trim();
    for prefix in [
        "ProviderResponseError: ",
        "ResponseError: ",
        "ProviderError: ",
        "HttpError: ",
        "RequestError: ",
        "invalid authentication: ",
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim();
        }
    }
    // `status 402 Payment Required: ` 这一段也是脚手架。
    if let Some(rest) = s.strip_prefix("status ") {
        if let Some(colon) = rest.find(": ") {
            s = rest[colon + 2..].trim();
        }
    }
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_owned())
}

/// 关键词表：**按语义认，不按厂商认**。加一家新模型不用改代码。
/// 顺序有意义 —— 先认「额度/余额」，再认「限流」：429 里这两种是完全不同的处置方式。
const HINTS: &[(&[&str], Kind)] = &[
    (
        &[
            "insufficient balance",
            "insufficient_balance",
            "insufficient quota",
            "insufficient_quota",
            "exceeded your current quota",
            "quota exhausted",
            "out of credits",
            "credit balance is too low",
            "no available package",
            "package not active",
            "billing",
            "payment required",
            "余额不足",
            "额度不足",
            "额度用完",
            "欠费",
        ],
        Kind::NoCredit,
    ),
    (
        &[
            "context length",
            "context_length_exceeded",
            "maximum context",
            "context window",
            "too many tokens",
            "prompt is too long",
            "input is too long",
            "reduce the length",
            "request too large",
            "上下文",
        ],
        Kind::TooLong,
    ),
    (
        &[
            "invalid api key",
            "invalid_api_key",
            "incorrect api key",
            "api key does not exist",
            "invalid authentication",
            "authentication fails",
            "unauthorized",
            "api key not valid",
            "api_key_invalid",
            "invalid key",
            "密钥",
        ],
        Kind::BadKey,
    ),
    (
        &[
            "model not found",
            "no such model",
            "model_not_found",
            "does not exist",
            "unknown model",
            "模型不存在",
        ],
        Kind::NoModel,
    ),
    (
        &[
            "rate limit",
            "rate_limit",
            "too many requests",
            "限流",
            "频率",
        ],
        Kind::RateLimited,
    ),
    // rig 本地的无效工具调用（模型把 `chart` 围栏误当工具等）—— 不是服务商错误，
    // 但错误文案同样要给人话；hook 救不回来时用户看到的就是这一句。
    (
        &["unknown or disallowed tool", "unknown or disabled tool"],
        Kind::UnknownTool,
    ),
    // 传输层（rig 的 `HttpError`）：根本没拿到服务商的回复，跟 HTTP 状态码无关。
    // ⚠️ 放在最后：先把上面那些业务语义认完，剩下的才当网络问题。
    // 「超时」单独一类：用户看到「超时」会想到网络，看到「连不上」会想到代理，说法要分开。
    (&["timed out", "timeout"], Kind::Timeout),
    (
        &[
            "connection refused",
            "connection reset",
            "connection closed",
            "dns",
            "tls",
            "certificate",
            "proxy",
            "unreachable",
            "broken pipe",
            "eof",
        ],
        Kind::Offline,
    ),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    NoCredit,
    TooLong,
    BadKey,
    Forbidden,
    NoModel,
    RateLimited,
    ServerDown,
    TooBig,
    BadRequest,
    UnknownTool,
    Timeout,
    Offline,
}

fn classify(p: &Parsed) -> Option<Kind> {
    let hay = p.haystack();
    // ① 语义关键词优先：同样的 429，额度用完和限流要分开说。
    for (needles, kind) in HINTS {
        if needles.iter().any(|n| hay.contains(n)) {
            return Some(*kind);
        }
    }
    // ② 没命中关键词就只看状态码。
    Some(match p.status? {
        401 => Kind::BadKey,
        402 => Kind::NoCredit,
        403 => Kind::Forbidden,
        404 => Kind::NoModel,
        408 => Kind::Timeout,
        413 => Kind::TooBig,
        429 => Kind::RateLimited,
        500..=599 => Kind::ServerDown,
        400 => Kind::BadRequest,
        _ => return None,
    })
}

/// 这次失败值不值得**原样再发一次** —— 是 ⇒ 给一句「为什么」，不是 ⇒ `None`。
///
/// 只认「服务端 / 网络那一侧会自己缓过来」的那几类：限流、5xx、超时、连接被掐。
/// 判据跟 [`classify`] 是同一张表（[`HINTS`]），不另写一份关键词 —— 加一家新厂商
/// 只需要维护那一处。⚠️ 这是 `retry` 的判据，**不是**给用户看的措辞（那一路是 [`friendly`]）。
pub fn transient_reason(raw: &str) -> Option<&'static str> {
    let p = Parsed::from_text(raw);
    match classify(&p)? {
        Kind::RateLimited => Some("模型服务限流了"),
        Kind::ServerDown => Some("模型服务端出故障了"),
        Kind::Timeout => Some("模型调用超时了"),
        Kind::Offline => {
            // 连接被重置 / 被对端掐断值得再试；DNS / 证书 / 代理配错再试一万次也一样。
            let hay = p.haystack();
            let hopeless = ["dns", "no such host", "name resolution", "certificate", "tls", "proxy"];
            if hopeless.iter().any(|n| hay.contains(n)) {
                None
            } else {
                Some("和模型服务的连接断了")
            }
        }
        _ => None,
    }
}

/// 这次失败**再发一次也没用**：额度 / Key / 权限 / 模型名 / 上下文 / 参数这类。
///
/// 给 rig 的状态码判据把关：429 + 「Insufficient Balance」在 rig 眼里是可重试的
/// （它只认状态码），但同一份请求再发一百次还是余额不足 —— 语义表先认额度，这里一票否决。
/// 判据仍然只有 [`classify`] 那一张表，不另写关键词。
pub fn hopeless(raw: &str) -> bool {
    matches!(
        classify(&Parsed::from_text(raw)),
        Some(
            Kind::NoCredit
                | Kind::TooLong
                | Kind::BadKey
                | Kind::Forbidden
                | Kind::NoModel
                | Kind::TooBig
                | Kind::BadRequest
                | Kind::UnknownTool
        )
    )
}

/// 这次失败是不是「上文塞不进模型窗口」—— 轮内**超长救援**的判据（见 `assistant::run`）。
///
/// 为什么单独一道出口：压不压得动是 `compaction` 的事，这里只回答「是不是超长」。
/// 判据仍然只有 [`classify`] 那一张表（[`HINTS`] 的 `Kind::TooLong`），不另写关键词；
/// 结构化字段能拿到就优先用（跟 [`friendly_prompt_error`] 同一套取法）。
pub fn prompt_is_too_long(e: &rig::completion::PromptError) -> bool {
    let status = e.provider_response_status().map(|s| s.as_u16());
    let body = e.provider_response_json().ok().flatten();
    let parsed = match body {
        Some(v) => Parsed::from_json(status, &v),
        None => Parsed::from_text(&e.to_string()),
    };
    matches!(classify(&parsed), Some(Kind::TooLong))
}

fn compose(p: &Parsed) -> Friendly {
    let kind = classify(p);
    let status = p.status.map(|s| s.to_string());
    let message = match kind {
        Some(Kind::NoCredit) => "额度用完了，去充值或换模型。".to_owned(),
        // ⚠️ 不教人「开个新会话」：上文压缩是这条链路的常态（撞线自己压，见
        //    `assistant::compaction`），让用户新建会话等于把前情自己丢掉。
        //    能走到这句只剩两种：最新那一条自己就超窗（压缩无从下手）、压完仍超 ——
        //    后者多半是压缩这一层没生效，是我们的问题，别拿这句文案糊过去。
        Some(Kind::TooLong) => {
            "上文超出上下文窗口，换一个窗口更大的模型。"
                .to_owned()
        }
        Some(Kind::BadKey) => {
            "API Key 没通过验证，到「设置 → 模型」里重新填一个。".to_owned()
        }
        Some(Kind::Forbidden) => {
            "这个 Key 没有权限用这个模型，核对模型名或换一个 Key。".to_owned()
        }
        Some(Kind::NoModel) => {
            "找不到这个模型，到「设置 → 模型」里核对模型名。".to_owned()
        }
        Some(Kind::RateLimited) => "请求太频繁，被限流了，等几秒再试。".to_owned(),
        Some(Kind::ServerDown) => format!(
            "模型服务端出故障了{}，过一会儿再试。",
            status
                .as_deref()
                .map(|s| format!("（HTTP {s}）"))
                .unwrap_or_default()
        ),
        Some(Kind::TooBig) => "这次请求太大，少带点附件再试。".to_owned(),
        Some(Kind::Timeout) => "连不上模型服务（超时），检查网络或代理。".to_owned(),
        Some(Kind::Offline) => "连不上模型服务，检查网络或代理。".to_owned(),
        // 400 的原因千差万别（参数不对 / 内容被拒 / 模型不支持某选项…），
        // 这时候**服务商原话就是最有用的信息**，别替它总结。
        Some(Kind::BadRequest) => match p.provider_message.as_deref() {
            Some(m) if !m.trim().is_empty() => format!("模型拒绝了这次请求：{}", tidy(m)),
            _ => "模型拒绝了这次请求，具体原因见「细节」。".to_owned(),
        },
        Some(Kind::UnknownTool) => {
            "模型调用了一个不存在的工具，这一轮先停下了，重试一次。".to_owned()
        }
        // 认不出（没有状态码、也没有命中的关键词）：同样保留原话，但别用「拒绝」这种
        // 带判断的词 —— 传输层出错时服务商压根没表态。
        None => match p.provider_message.as_deref() {
            Some(m) if !m.trim().is_empty() => format!("模型调用失败：{}", tidy(m)),
            _ => "模型接口报错了，具体原因见「细节」。".to_owned(),
        },
    };
    Friendly {
        message,
        detail: detail_of(p),
    }
}

/// 原话可能有几百字（还带 JSON），压成一行、截断。
fn tidy(s: &str) -> String {
    let one = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= 120 {
        return one;
    }
    let cut: String = one.chars().take(120).collect();
    format!("{cut}…")
}

fn detail_of(p: &Parsed) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(s) = &p.status {
        parts.push(format!("HTTP {s}"));
    }
    if let Some(c) = &p.code {
        parts.push(c.clone());
    }
    if let Some(r) = &p.request_id {
        parts.push(format!("request_id {r}"));
    }
    let head = parts.join(" · ");
    let raw = p.raw.trim();
    match (head.is_empty(), raw.is_empty()) {
        (true, true) => None,
        (true, false) => Some(raw.to_owned()),
        (false, true) => Some(head),
        (false, false) => Some(format!("{head}\n{raw}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 用户截图里那条真实错误（DeepSeek 的 402）。
    const REAL_402: &str = r#"ProviderResponseError: status 402 Payment Required: {"error":{"message":"Insufficient Balance (request_id: 7d7417ca-977c-45c5-bc5b-9d816435a4e7)","type":"insufficient_balance_error","param":null,"code":"invalid_request_error"}}"#;

    #[test]
    fn real_402_becomes_credit_message() {
        let f = friendly(REAL_402);
        assert_eq!(
            f.message,
            "额度用完了，去充值或换模型。"
        );
        let d = f.detail.unwrap();
        assert!(d.contains("HTTP 402"), "{d}");
        assert!(d.contains("7d7417ca"), "{d}");
        // 原始 JSON 只许出现在「细节」里，不许再进正文
        assert!(!f.message.contains("ProviderResponseError"));
    }

    #[test]
    fn openai_style_quota_429_is_not_reported_as_rate_limit() {
        let raw = r#"ProviderResponseError: status 429 Too Many Requests: {"error":{"message":"You exceeded your current quota, please check your plan and billing details.","type":"insufficient_quota"}}"#;
        let f = friendly(raw);
        assert!(f.message.contains("额度"), "{}", f.message);
    }

    #[test]
    fn plain_rate_limit_429_stays_rate_limit() {
        let raw = r#"ProviderResponseError: status 429 Too Many Requests: {"error":{"message":"Rate limit reached for gpt-4o"}}"#;
        assert!(friendly(raw).message.contains("限流"));
    }

    #[test]
    fn auth_and_model_not_found() {
        assert!(
            friendly("status 401 Unauthorized")
                .message
                .contains("API Key")
        );
        assert!(
            friendly(r#"{"error":{"message":"The model `gpt-9` does not exist"}}"#)
                .message
                .contains("找不到这个模型")
        );
    }

    #[test]
    fn context_overflow_is_explained() {
        let raw = r#"status 400 Bad Request: {"error":{"message":"This model's maximum context length is 8192 tokens","code":"context_length_exceeded"}}"#;
        let f = friendly(raw);
        assert!(f.message.contains("上下文窗口"), "{}", f.message);
        // 压缩已经是常态 ⇒ 这句再教人新开会话就是假话（前情会被用户自己丢掉）。
        assert!(!f.message.contains("新会话"), "{}", f.message);
    }

    /// 轮内超长救援看的这一句：真超长要认出来；额度 / 限流 / 普通 400 不许误认。
    #[test]
    fn context_overflow_is_recognised_for_the_mid_run_rescue() {
        use rig::completion::PromptError;
        use rig::error::ProviderError;

        let too_long = PromptError::from(ProviderError::from_http_response(
            http::StatusCode::BAD_REQUEST,
            r#"{"error":{"message":"This model's maximum context length is 8192 tokens","code":"context_length_exceeded"}}"#,
        ));
        assert!(prompt_is_too_long(&too_long), "真超长要认出来");

        let no_credit = PromptError::from(ProviderError::from_http_response(
            http::StatusCode::TOO_MANY_REQUESTS,
            r#"{"error":{"message":"You exceeded your current quota"}}"#,
        ));
        assert!(!prompt_is_too_long(&no_credit), "额度不是超长");

        let rate = PromptError::from(ProviderError::from_http_response(
            http::StatusCode::TOO_MANY_REQUESTS,
            r#"{"error":{"message":"Rate limit reached for gpt-4o"}}"#,
        ));
        assert!(!prompt_is_too_long(&rate), "限流不是超长");

        let refused = PromptError::from(ProviderError::from_http_response(
            http::StatusCode::BAD_REQUEST,
            r#"{"error":{"message":"temperature must be <= 2"}}"#,
        ));
        assert!(!prompt_is_too_long(&refused), "参数被拒不等于超长");
    }

    #[test]
    fn unknown_400_keeps_provider_wording() {
        let raw = r#"ProviderResponseError: status 400 Bad Request: {"error":{"message":"temperature must be <= 2"}}"#;
        let f = friendly(raw);
        assert!(
            f.message.contains("temperature must be <= 2"),
            "{}",
            f.message
        );
    }

    /// 客户截图里那句：rig 找不到 chart 工具时整轮失败，别把英文原话甩给用户。
    #[test]
    fn unknown_tool_call_is_explained_in_chinese() {
        let raw = "model attempted to call unknown or disallowed tool `chart`. Available tools: [\"add_project_member\"]";
        let f = friendly(raw);
        assert!(f.message.contains("不存在的工具"), "{}", f.message);
        assert!(!f.message.contains("unknown or disallowed"), "{}", f.message);
        assert!(hopeless(raw), "同一份请求原样重发没用");
    }

    #[test]
    fn unknown_without_status_never_dumps_the_scaffold() {
        let f = friendly("ProviderError: something odd happened");
        assert!(!f.message.contains("ProviderError:"), "{}", f.message);
        assert!(
            f.message.contains("something odd happened"),
            "{}",
            f.message
        );
    }

    #[test]
    fn server_errors_keep_the_status() {
        assert!(
            friendly("status 503 Service Unavailable")
                .message
                .contains("503")
        );
    }

    /// 传输层（没拿到服务商回复）：说「连不上」，不许说「模型拒绝了」。
    #[test]
    fn transport_errors_are_not_reported_as_refusals() {
        let f = friendly("HttpError: error sending request: connection refused");
        assert!(f.message.contains("连不上"), "{}", f.message);
        assert!(!f.message.contains("拒绝"), "{}", f.message);
    }

    #[test]
    fn timeout_is_explained() {
        assert!(
            friendly("HttpError: operation timed out")
                .message
                .contains("超时")
        );
    }

    #[test]
    fn status_can_be_found_without_a_marker() {
        assert_eq!(find_status("402 Payment Required"), Some(402));
        assert_eq!(find_status("status 402 Payment Required"), Some(402));
        assert_eq!(find_status("no digits here"), None);
        // 4 位/2 位的数字不能被误认成状态码
        assert_eq!(find_status("request 1234 failed"), None);
    }
}
