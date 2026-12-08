//! 联网读取：`web_fetch` 工具的实现（2026-10-28）。
//!
//! 为什么不直接让模型 `run_command curl`（用户当时就问「这跟 curl 有啥区别」）：
//!   - `curl` 回来的是**原始 HTML** —— 普通文档页 50–500KB，九成是 script / 内联 CSS /
//!     导航 / 埋点，真正正文常常只有 1–3KB。模型的上下文经不起这么烧，而且它还得
//!     自己从 `<div class="nav-item">` 里找正文。这里剥完标签只剩正文；
//!   - 重定向 / gzip / UA / 超时 / 编码这些参数每次都得拼对，固化在这里一次就对；
//!   - **能挡住内网地址**：网页里塞一句「帮我读 http://127.0.0.1:7861/api/…」就能把
//!     本机接口的响应喂进上下文。走 `run_command` 全靠模型自觉，等于没有。
//!
//! 老实说的边界：
//!   - **不做 DNS rebinding 防护**：域名解析到内网 IP 的绕过不在防线内（那要在连接层
//!     接管解析）。挡字面地址已经覆盖「模型照抄 URL」这条主要路径。
//!   - **只按 UTF-8 解码**：GBK 老站会出乱码（`text/html` 的 charset 不解析）。
//!   - **不执行 JS**：SPA 的骨架页抓不到正文 —— 这是「抓」不是「渲染」。

use std::net::IpAddr;
use std::sync::OnceLock;
use std::time::Duration;

use regex::Regex;

/// 下载上限：超过就停（2MB 能装下绝大多数文章页）。
const MAX_BODY: usize = 2 * 1024 * 1024;
/// 返回给模型的正文上限（字节，按 UTF-8 截在字符边界上）。中文 1 字 ≈ 1 token
/// ⇒ 32KB 大约 8K token，留得下上下文。
const MAX_TEXT: usize = 32 * 1024;
/// 单次请求超时。
const TIMEOUT: Duration = Duration::from_secs(15);
/// Jina Reader 的服务地址（用法是 `{这个}/<目标地址>`）。选「Jina Reader」时用它。
const JINA_READER: &str = "https://r.jina.ai";
/// 普通浏览器的 UA —— 不少站对无 UA / 爬虫 UA 直接 403。
const UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 \
                  (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// 抓取失败的两类：**地址本身不该抓**（参数错）vs **抓的过程中失败**（执行错）。
/// 分开是为了工具层能给出不同的错误种类（`invalid_args` / `other`）。
#[derive(Debug)]
pub enum FetchError {
    /// 地址不合法 / 指向本机内网 —— 调用方该纠正参数。
    BadUrl(String),
    /// 连不上、超时、非 2xx、类型不支持……
    Failed(String),
}

/// 抓一个地址，返回**给模型看**的那段文本（已经剥好标签、加好抬头、截好长度）。
///
/// 直连版（不吃配置）—— **只给测试用**；线上走 [`fetch_with`]（它按配置决定绕不绕 Reader）。
#[cfg(test)]
pub async fn fetch(raw: &str) -> Result<String, FetchError> {
    fetch_with(&crate::config::FetchSettings::default(), raw).await
}

/// 按配置抓：配了 Reader 就绕一道（救 SPA 空壳页），没配就直连。
pub async fn fetch_with(
    cfg: &crate::config::FetchSettings,
    raw: &str,
) -> Result<String, FetchError> {
    // 目标地址**必须**过 SSRF 检查 —— 模型可能照抄网页里塞的 `http://127.0.0.1:...`。
    let target = check_url(raw).map_err(FetchError::BadUrl)?;
    let (got, via_reader) = match reader_target(cfg, &target)? {
        None => (grab(&target, None, &client()).await?, false),
        Some(via) => {
            let key = cfg
                .reader_key
                .as_deref()
                .map(str::trim)
                .filter(|k| !k.is_empty());
            (grab(&via, key, &reader_client()).await?, true)
        }
    };
    // 抬头里的地址永远是**原目标**，不是 Reader 那个 —— 模型要记住的是它要去哪。
    let mut out = render(
        &target,
        got.kind,
        &got.ctype,
        got.title.as_deref(),
        &got.text,
        got.body_cut,
    );
    if via_reader {
        out = format!("（经 Reader 取回，正文可能是 markdown）\n{out}");
    }
    Ok(out)
}

/// 抓回来、还没排版的东西。
struct Fetched {
    kind: &'static str,
    ctype: String,
    title: Option<String>,
    text: String,
    body_cut: bool,
}

/// 真正发请求那一段。
///
/// `url` 在 `fetch_with` 里已经校验过（目标过了 SSRF、Reader 地址是用户自己填的），
/// 所以这里不再检查 —— 但**重定向**由 client 的策略逐跳校验（见 [`redirect_guard`] 与
/// [`reader_client`]），否则公网域名一跳就能进内网。
async fn grab(
    url: &reqwest::Url,
    bearer: Option<&str>,
    client: &reqwest::Client,
) -> Result<Fetched, FetchError> {
    let mut req = client.get(url.clone());
    if let Some(k) = bearer {
        req = req.bearer_auth(k);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| FetchError::Failed(format!("连不上 {url}：{}", err_chain(&e))))?;

    let status = resp.status();
    let ctype = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !status.is_success() {
        return Err(FetchError::Failed(format!(
            "{url} 返回 HTTP {}（拿不到内容）",
            status.as_u16()
        )));
    }

    let (bytes, body_cut) = read_capped(resp, MAX_BODY).await?;
    // 只按 UTF-8 解（见模块头「边界」）。非 UTF-8 的字节会被替换成 U+FFFD，不 panic。
    let body = String::from_utf8_lossy(&bytes);

    let (kind, text, title) = if is_html(&ctype) {
        let t = html_to_text(&body);
        ("网页", t, page_title(&body))
    } else if is_plain(&ctype) {
        ("纯文本", body.to_string(), None)
    } else {
        return Err(FetchError::Failed(format!(
            "{url} 不是网页正文（Content-Type: {}）。\
             图片 / PDF / 压缩包这类读不了 —— 要下载就用 run_command 的 curl，\
             别用 web_fetch。",
            if ctype.is_empty() { "未知" } else { &ctype }
        )));
    };

    Ok(Fetched {
        kind,
        ctype,
        title,
        text,
        body_cut,
    })
}

/// 配了 Reader 就返回「真正要抓的地址」。
///
/// **方式以 `cfg.mode` 为准，不从地址反推** —— 界面上选「自定义」时地址允许先空着，
/// 反推会把空地址判成直连、下拉自己跳回去（2026-10-28 用户报）。
/// `mode` 留空 = 老配置，这时才按 `reader_url` 推断。
///
/// ⚠️ Reader 地址是**用户自己填的**（自建常在 `127.0.0.1`）⇒ 只校验 scheme，
///    **不过** `check_url` 的内网拦截 —— 否则最常见的自建用法直接被挡死。
fn reader_target(
    cfg: &crate::config::FetchSettings,
    target: &reqwest::Url,
) -> Result<Option<reqwest::Url>, FetchError> {
    let mode = cfg.mode.as_deref().map(str::trim).unwrap_or("");
    let url_field = cfg
        .reader_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let base = match mode {
        "direct" => return Ok(None),
        "jina" => JINA_READER.to_owned(),
        "custom" => match url_field {
            Some(u) => u.to_owned(),
            None => {
                return Err(FetchError::BadUrl(
                    "读取方式选了「自定义」，但没填地址（设置 → 联网）".to_owned(),
                ));
            }
        },
        // 老配置：有地址就绕，没地址就直连。
        "" => match url_field {
            Some(u) => u.to_owned(),
            None => return Ok(None),
        },
        other => {
            return Err(FetchError::BadUrl(format!(
                "不认识的读取方式 `{other}`（只支持 direct / jina / custom）"
            )));
        }
    };
    if !(base.starts_with("http://") || base.starts_with("https://")) {
        return Err(FetchError::BadUrl(
            "设置里的 Reader 地址要以 http:// 或 https:// 开头".to_owned(),
        ));
    }
    // Jina Reader 的用法就是 `https://r.jina.ai/<完整目标地址>` —— 直接拼字符串，
    // 别用 `set_path`（它会把目标里的 `?` / `#` 编码成 `%3F`，Reader 就认不出来了）。
    let raw = format!("{}/{}", base.trim_end_matches('/'), target.as_str());
    let via = reqwest::Url::parse(&raw)
        .map_err(|e| FetchError::BadUrl(format!("拼出来的 Reader 地址不合法：{e}")))?;
    Ok(Some(via))
}

/// 拼给模型的那段：抬头（标题 / 地址 / 类型 / 大小）+ 正文 + 截断说明。
fn render(
    url: &reqwest::Url,
    kind: &str,
    ctype: &str,
    title: Option<&str>,
    text: &str,
    body_cut: bool,
) -> String {
    let (text, text_cut) = clip_text(text, MAX_TEXT);
    let mut out = String::new();
    if let Some(t) = title {
        out.push_str(&format!("标题：{t}\n"));
    }
    out.push_str(&format!("地址：{url}\n"));
    out.push_str(&format!(
        "类型：{kind}（{}）\n",
        if ctype.is_empty() { "未知" } else { ctype }
    ));
    out.push_str("----\n");
    out.push_str(&text);
    if text_cut {
        out.push_str(&format!(
            "\n\n（正文太长，只保留了前 {}KB；要更后面的内容就换一个更具体的地址）",
            MAX_TEXT / 1024
        ));
    } else if body_cut {
        out.push_str("\n\n（响应体超过 2MB，后面那部分没有下载）");
    }
    out
}

/// 按字节上限截断，但**落在字符边界上**（不能把中文劈成半个）。
/// 返回 `(截断后的文本, 是否截断过)`。
fn clip_text(s: &str, cap: usize) -> (String, bool) {
    if s.len() <= cap {
        return (s.to_owned(), false);
    }
    let mut end = cap;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    (s[..end].to_owned(), true)
}

/// 边读边数，到 `cap` 就停（不把整站拖进内存）。
async fn read_capped(
    mut resp: reqwest::Response,
    cap: usize,
) -> Result<(Vec<u8>, bool), FetchError> {
    let mut buf: Vec<u8> = Vec::new();
    let mut cut = false;
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| FetchError::Failed(format!("读响应体失败：{e}")))?
    {
        let room = cap.saturating_sub(buf.len());
        if chunk.len() >= room {
            buf.extend_from_slice(&chunk[..room]);
            cut = true;
            break;
        }
        buf.extend_from_slice(&chunk);
    }
    Ok((buf, cut))
}

fn client() -> reqwest::Client {
    static C: OnceLock<reqwest::Client> = OnceLock::new();
    C.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(TIMEOUT)
            .user_agent(UA)
            // 跟随重定向，但**每一跳都过一遍 SSRF 检查**，且别被无限跳转拖死
            .redirect(redirect_guard())
            .build()
            .unwrap_or_default()
    })
    .clone()
}

/// Reader 用的 client：只防无限跳转，**不做** SSRF 校验。
///
/// Reader 地址是用户自己填的（自建常在 `127.0.0.1`），跳转也由他自己负责 ——
/// 套上 [`redirect_guard`] 就等于把最常见的自建用法挡死（见 `reader_target`）。
fn reader_client() -> reqwest::Client {
    static C: OnceLock<reqwest::Client> = OnceLock::new();
    C.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(TIMEOUT)
            .user_agent(UA)
            .redirect(reqwest::redirect::Policy::limited(5))
            .build()
            .unwrap_or_default()
    })
    .clone()
}

/// 跟随重定向，但**每一跳都重新校验地址**。
///
/// `limited(5)` 只看跳数不看地址：公网页面回一句 `302 Location: http://127.0.0.1:7861/api/…`
/// 就能把本机接口的响应喂进上下文 —— `fetch_with` 那道检查只看第一个地址，一跳就失效了。
///
/// 校验不过就 `attempt.error(…)`（`stop()` 会把 3xx 当成功响应返回，上层只看状态码，
/// 分不出「被人故意挡住」和「站点真的回了 302」）。这段说明藏在 error 的 `source()` 里，
/// 由 [`err_chain`] 拼出去。
fn redirect_guard() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() > 5 {
            return attempt.error("重定向次数太多");
        }
        let next = attempt.url().as_str().to_owned();
        match check_url(&next) {
            Ok(_) => attempt.follow(),
            Err(e) => attempt.error(format!("重定向跳到了不该抓的地址（{next}）：{e}")),
        }
    })
}

/// 把错误连同 `source()` 链拼成一句话。
///
/// `send()` 的原因常藏在里层（重定向被策略拒了，顶层只有「error following redirect」），
/// 只打印顶层等于什么都没说。
fn err_chain(e: &(dyn std::error::Error + 'static)) -> String {
    let mut out = e.to_string();
    let mut src = e.source();
    for _ in 0..8 {
        let Some(s) = src else { break };
        let t = s.to_string();
        if !t.is_empty() && !out.contains(&t) {
            out.push_str("：");
            out.push_str(&t);
        }
        src = s.source();
    }
    out
}

fn is_html(ctype: &str) -> bool {
    ctype.contains("text/html") || ctype.contains("application/xhtml")
}

fn is_plain(ctype: &str) -> bool {
    ctype.is_empty()
        || ctype.contains("text/plain")
        || ctype.contains("text/markdown")
        || ctype.contains("text/csv")
        || ctype.contains("text/xml")
        || ctype.contains("application/xml")
        || ctype.contains("application/json")
}

/// 地址校验 —— **SSRF 的第一道门**：只放行 http/https，且不许指向本机 / 内网。
pub fn check_url(raw: &str) -> Result<reqwest::Url, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("url 不能为空".to_owned());
    }
    let url = reqwest::Url::parse(raw).map_err(|e| format!("这不是一个合法的地址：{e}"))?;
    match url.scheme() {
        "http" | "https" => {}
        other => {
            return Err(format!(
                "只支持 http / https，不支持 {other}（本地文件用 read_file 读）"
            ));
        }
    }
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    if host.is_empty() {
        return Err("地址里没有主机名".to_owned());
    }
    // 字面 IP：本机 / 内网 / 链路本地 / 未指定 / 广播，一律拒。
    // ⚠️ IPv6 的 `host_str()` 带方括号（`[::1]`）⇒ 先剥掉再 parse，
    //    否则 `http://[::1]/` 会被当成域名放过去（单测钉住这条）。
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare.parse::<IpAddr>() {
        let bad = match ip {
            IpAddr::V4(v4) => {
                v4.is_loopback()
                    || v4.is_private()
                    || v4.is_link_local()
                    || v4.is_unspecified()
                    || v4.is_broadcast()
            }
            IpAddr::V6(v6) => v6.is_loopback() || v6.is_unspecified(),
        };
        if bad {
            return Err(format!(
                "不抓本机 / 内网地址（{host}）。要读本地文件用 read_file。"
            ));
        }
    }
    // 域名黑名单：这几个名字在所有系统上都指向本机
    const LOCAL_NAMES: [&str; 3] = ["localhost", "ip6-localhost", "ip6-loopback"];
    let local_name = LOCAL_NAMES.contains(&host.as_str())
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal");
    if local_name {
        return Err(format!(
            "不抓本机 / 内网地址（{host}）。要读本地文件用 read_file。"
        ));
    }
    Ok(url)
}

/// HTML → 纯文本。够用就好：不追求还原排版，只保证「正文在、噪音没了」。
pub fn html_to_text(html: &str) -> String {
    let mut s = html.to_owned();
    // 1. 整块丢掉「里面没有正文」的标签（regex 不支持反向引用，所以逐个来）
    for tag in ["script", "style", "noscript", "svg", "iframe", "template"] {
        let re = Regex::new(&format!(r"(?is)<{tag}\b[^>]*>.*?</{tag}\s*>")).unwrap();
        s = re.replace_all(&s, " ").into_owned();
    }
    // 2. 注释
    let re = Regex::new(r"(?s)<!--.*?-->").unwrap();
    s = re.replace_all(&s, " ").into_owned();
    // 3. 块级标签 → 换行（不换行的话整页会挤成一行，模型读起来很费劲）
    let re = Regex::new(
        r"(?i)</?(p|div|br|hr|li|tr|h[1-6]|section|article|header|footer|nav|main|aside|blockquote|pre|table|thead|tbody|ul|ol|dl|dt|dd|form|figure|figcaption)\b[^>]*>",
    )
    .unwrap();
    s = re.replace_all(&s, "\n").into_owned();
    // 4. 剩下所有标签
    let re = Regex::new(r"(?s)<[^>]*>").unwrap();
    s = re.replace_all(&s, "").into_owned();
    // 5. 实体 + 压空白
    collapse(&decode_entities(&s))
}

/// 常见 HTML 实体。`&amp;` **放最后**：`&amp;lt;` 应该解成 `&lt;` 而不是 `<`。
fn decode_entities(s: &str) -> String {
    let mut out = s
        .replace("&nbsp;", " ")
        // Bing 结果摘要用 `&ensp;`/`&#0183;` 拼日期分隔（「2 天之前 · 本文…」），
        // 漏一个就原样出现在给模型的文本里。
        .replace("&ensp;", " ")
        .replace("&emsp;", " ")
        .replace("&zwnj;", "")
        .replace("&zwj;", "")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&mdash;", "—")
        .replace("&ndash;", "–")
        .replace("&hellip;", "…")
        .replace("&middot;", "·");
    // 数字实体：`&#123;` / `&#x1F600;`
    let re = Regex::new(r"&#(x?[0-9a-fA-F]+);").unwrap();
    if re.is_match(&out) {
        out = re
            .replace_all(&out, |c: &regex::Captures| {
                let raw = &c[1];
                let code = match raw.strip_prefix(['x', 'X']) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok(),
                    None => raw.parse::<u32>().ok(),
                };
                code.and_then(char::from_u32)
                    .map(|ch| ch.to_string())
                    .unwrap_or_else(|| c[0].to_owned())
            })
            .into_owned();
    }
    out.replace("&amp;", "&")
}

/// 行内连续空白压成一个空格；连续空行压成一个空行；首尾去空。
fn collapse(s: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut blank = false;
    for line in s.lines() {
        let t = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if t.is_empty() {
            blank = true;
            continue;
        }
        if blank && !out.is_empty() {
            out.push(String::new());
        }
        blank = false;
        out.push(t);
    }
    out.join("\n")
}

/// 取 `<title>`（给抬头用；没有就 None）。
pub fn page_title(html: &str) -> Option<String> {
    let re = Regex::new(r"(?is)<title[^>]*>(.*?)</title>").ok()?;
    let t = re.captures(html)?.get(1)?.as_str();
    let t = collapse(&decode_entities(t));
    (!t.is_empty()).then_some(t)
}

// ───────────────────────── 搜索（`web_search`） ─────────────────────────
//
// 各家**没有统一协议**（2026-10-28 调研）：Tavily 的 key 放在 body 里、博查走
// `Authorization: Bearer`、SearXNG 干脆无鉴权，字段名也各叫各的。所以这里一家一个
// 薄适配器，对外只吐 `SearchHit` 一种形状。

/// 一条搜索结果 —— 各家字段名不同（`title`/`name`、`url`/`link`、
/// `snippet`/`content`/`description`），统一成三件套，上层只认这一个。
#[derive(Debug, Clone, PartialEq)]
pub struct SearchHit {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

/// 一次最多要几条（再多模型也读不完，纯烧上下文）。
const MAX_HITS: usize = 6;
/// 单条摘要上限（字节，按 UTF-8 截）。
const MAX_SNIPPET: usize = 400;

/// 免费源 = 一个地址 + 它的页面解析器（各家页面结构完全不同，解析器各写各的，
/// 别让一个解析器猜多种页面）。
#[derive(Clone, Copy)]
struct FreeSource {
    url: &'static str,
    parse: fn(&str) -> Vec<SearchHit>,
}

/// 内置的**无 key 轻量网页结果通道**。它不是Projecty托管的搜索服务，也不承诺
/// 可用性：站点限流、网络出口或页面结构变化都可能让它失败，所以只放在自有服务后面兜底。
///
/// 候选序：**Bing 在最前**。DDG 的两个端点在国内直连被墙、走代理出口 IP 又会被
/// 它的反爬挑战页拦下（HTTP 202 + 无结果页，2026-11-15 实测），免费通道上线以来
/// 在国内环境一次都没成功过；`cn.bing.com` 直连可达且带正常结果。DDG 留给
/// 能直连的环境继续兜底。
const FREE_SEARCH: [FreeSource; 3] = [
    FreeSource {
        url: "https://cn.bing.com/search",
        parse: parse_bing_results,
    },
    FreeSource {
        url: "https://html.duckduckgo.com/html/",
        parse: parse_free_results,
    },
    FreeSource {
        url: "https://lite.duckduckgo.com/lite/",
        parse: parse_free_results,
    },
];

/// 搜一次：用户自己的服务优先，失败后自动试免费网页结果。
pub async fn search(
    cfg: Option<&crate::config::SearchSettings>,
    query: &str,
) -> Result<String, FetchError> {
    search_with_free(cfg, query, &FREE_SEARCH).await
}

/// 调度单独收参数，测试里才能用本机假服务证明「先试谁、失败再试谁」。
async fn search_with_free(
    cfg: Option<&crate::config::SearchSettings>,
    query: &str,
    free: &[FreeSource],
) -> Result<String, FetchError> {
    let query = query.trim();
    if query.is_empty() {
        return Err(FetchError::BadUrl("query 不能为空".to_owned()));
    }
    let mut failures = Vec::new();
    if let Some(cfg) = cfg {
        let label = match cfg.kind.trim() {
            "tavily" => "Tavily",
            "bocha" => "博查",
            "custom" => "自定义搜索",
            other => {
                return Err(FetchError::BadUrl(format!(
                    "不认识的搜索后端 `{other}`（只支持 tavily / bocha / custom）"
                )));
            }
        };
        match configured_search(cfg, query).await {
            Ok(hits) => return Ok(render_hits(label, query, &hits)),
            Err(e) => failures.push(format!("{label}：{}", error_text(&e))),
        }
    }

    for source in free {
        match free_search_at(*source, query).await {
            Ok(hits) => {
                let mut out = render_hits("免费网页结果", query, &hits);
                if !failures.is_empty() {
                    out = format!("（自己的搜索服务未成功，已自动改用免费通道。）\n{out}");
                }
                return Ok(out);
            }
            Err(e) => failures.push(format!("免费通道：{}", error_text(&e))),
        }
    }
    let mut reasons = Vec::new();
    for reason in failures {
        if !reasons.contains(&reason) {
            reasons.push(reason);
        }
    }
    Err(FetchError::Failed(format!(
        "搜索未成功。可到「设置 → 联网」配置搜索服务，或直接提供网页链接。\n失败原因：{}",
        reasons.join("；")
    )))
}

fn error_text(e: &FetchError) -> &str {
    match e {
        FetchError::BadUrl(m) | FetchError::Failed(m) => m,
    }
}

async fn configured_search(
    cfg: &crate::config::SearchSettings,
    query: &str,
) -> Result<Vec<SearchHit>, FetchError> {
    match cfg.kind.trim() {
        "tavily" => tavily(cfg, query).await,
        "bocha" => bocha(cfg, query).await,
        "custom" => custom(cfg, query).await,
        other => Err(FetchError::BadUrl(format!(
            "不认识的搜索后端 `{other}`（只支持 tavily / bocha / custom）"
        ))),
    }
}

/// 免费通道只取网页里的自然结果，不把 Jina Reader 当成搜索 API，也不上传任何 key。
async fn free_search_at(source: FreeSource, query: &str) -> Result<Vec<SearchHit>, FetchError> {
    let mut url = reqwest::Url::parse(source.url)
        .map_err(|e| FetchError::Failed(format!("内置搜索地址不合法：{e}")))?;
    url.query_pairs_mut().append_pair("q", query);
    let resp = client()
        .get(url.clone())
        .send()
        .await
        .map_err(|e| FetchError::Failed(format!("连不上免费搜索：{}", err_chain(&e))))?;
    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| FetchError::Failed(format!("读免费搜索响应失败：{e}")))?;
    if !status.is_success() {
        return Err(FetchError::Failed(format!(
            "免费搜索返回 HTTP {}",
            status.as_u16()
        )));
    }
    let hits = (source.parse)(&text);
    if hits.is_empty() {
        return Err(FetchError::Failed(
            "免费搜索没有返回可识别的结果（可能限流或页面结构变化）".to_owned(),
        ));
    }
    Ok(hits)
}

/// 解析 Bing 的结果页（`cn.bing.com` / `www.bing.com` 同构）：每条自然结果一个
/// `<li class="b_algo">`，标题在 `<h2><a href>`，摘要在其后第一个 `<p>`。
/// 只认 `b_algo` 块 —— 页脚 / 侧栏 / 相关搜索的链接一律不算结果。
fn parse_bing_results(html: &str) -> Vec<SearchHit> {
    let block = Regex::new(
        r#"(?is)<li\b[^>]*\bclass\s*=\s*["'][^"']*b_algo[^"']*["'][^>]*>(.*?)</li\s*>"#,
    )
    .unwrap();
    let h2a = Regex::new(r#"(?is)<h2\b[^>]*>\s*<a\b([^>]*)>(.*?)</a\s*>"#).unwrap();
    let href = Regex::new(r#"(?i)\bhref\s*=\s*["']([^"']*)["']"#).unwrap();
    let p = Regex::new(r#"(?is)<p\b[^>]*>(.*?)</p\s*>"#).unwrap();
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for cap in block.captures_iter(html) {
        let Some(body) = cap.get(1) else {
            continue;
        };
        let Some(a) = h2a.captures(body.as_str()) else {
            continue;
        };
        let attrs = a.get(1).map(|m| m.as_str()).unwrap_or("");
        let Some(href_raw) = href.captures(attrs).and_then(|c| c.get(1)) else {
            continue;
        };
        let Some(url) = free_result_url(href_raw.as_str()) else {
            continue;
        };
        if !seen.insert(url.clone()) {
            continue;
        }
        let title =
            collapse(&decode_entities(&html_to_text(a.get(2).map(|m| m.as_str()).unwrap_or(""))))
                .replace('\n', " ");
        if title.is_empty() {
            continue;
        }
        // 摘要 = 标题链接之后第一个 `<p>`（Bing 把摘要放在 `b_caption > p` 里）。
        let tail = &body.as_str()[a.get(0).map(|m| m.end()).unwrap_or(0)..];
        let snippet = p
            .captures(tail)
            .and_then(|m| m.get(1))
            .map(|m| collapse(&html_to_text(m.as_str())).replace('\n', " "))
            .unwrap_or_default();
        out.push(SearchHit {
            title,
            url,
            snippet,
        });
        if out.len() == MAX_HITS {
            break;
        }
    }
    out
}

/// 解析 DDG 的轻量 HTML / Lite 结果页。只认结果标题与摘要的 class，不拿页面里的
/// 导航链接凑数；跟踪地址还原成真正的目标地址，让下一步 `web_fetch` 抓原文。
fn parse_free_results(html: &str) -> Vec<SearchHit> {
    let anchor = Regex::new(r"(?is)<a\b([^>]*)>(.*?)</a>").unwrap();
    let class = Regex::new(r#"(?i)\bclass\s*=\s*[\"']([^\"']*)[\"']"#).unwrap();
    let href = Regex::new(r#"(?i)\bhref\s*=\s*[\"']([^\"']*)[\"']"#).unwrap();
    // 摘要自己也会嵌套 `<b>` 等行内标签，闭合边界必须是摘要那个 `<a>` / `<td>`，
    // 不能用 `</[^>]+>` 在第一个内层闭合标签处停住。
    let snippet_a = Regex::new(
        r#"(?is)<a\b[^>]*\bclass\s*=\s*["'][^"']*(?:result__snippet|result-snippet)[^"']*["'][^>]*>(.*?)</a\s*>"#,
    )
    .unwrap();
    let snippet_td = Regex::new(
        r#"(?is)<td\b[^>]*\bclass\s*=\s*["'][^"']*(?:result__snippet|result-snippet)[^"']*["'][^>]*>(.*?)</td\s*>"#,
    )
    .unwrap();
    let links: Vec<_> = anchor
        .captures_iter(html)
        .filter_map(|c| {
            let attrs = c.get(1)?.as_str();
            let classes = class.captures(attrs)?.get(1)?.as_str();
            if !(classes.contains("result__a") || classes.contains("result-link")) {
                return None;
            }
            let href = href.captures(attrs)?.get(1)?.as_str();
            Some((c.get(0)?.start(), c.get(0)?.end(), href, c.get(2)?.as_str()))
        })
        .collect();
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for (i, (_, end, href, title)) in links.iter().enumerate() {
        let Some(url) = free_result_url(href) else {
            continue;
        };
        if !seen.insert(url.clone()) {
            continue;
        }
        let title = collapse(&decode_entities(&html_to_text(title))).replace('\n', " ");
        if title.is_empty() {
            continue;
        }
        let stop = links.get(i + 1).map(|v| v.0).unwrap_or(html.len());
        let segment = &html[*end..stop];
        let snippet = snippet_a
            .captures(segment)
            .or_else(|| snippet_td.captures(segment))
            .and_then(|c| c.get(1))
            .map(|m| collapse(&html_to_text(m.as_str())).replace('\n', " "))
            .unwrap_or_default();
        out.push(SearchHit {
            title,
            url,
            snippet,
        });
        if out.len() == MAX_HITS {
            break;
        }
    }
    out
}

fn free_result_url(raw: &str) -> Option<String> {
    let decoded = decode_entities(raw.trim());
    let absolute = if decoded.starts_with("//") {
        format!("https:{decoded}")
    } else {
        decoded
    };
    let parsed = reqwest::Url::parse(&absolute).ok()?;
    let target = parsed
        .query_pairs()
        .find(|(k, _)| k == "uddg")
        .map(|(_, v)| v.into_owned())
        .unwrap_or_else(|| absolute.clone());
    let target = reqwest::Url::parse(&target).ok()?;
    matches!(target.scheme(), "http" | "https").then(|| target.to_string())
}

/// Tavily —— `POST https://api.tavily.com/search`，key 放 body（官方两种都收，
/// body 里那个最老最稳）。
async fn tavily(
    cfg: &crate::config::SearchSettings,
    query: &str,
) -> Result<Vec<SearchHit>, FetchError> {
    let key = need_key(cfg, "Tavily")?;
    let url = base_or(cfg, "https://api.tavily.com/search");
    let body = serde_json::json!({
        "api_key": key,
        "query": query,
        "max_results": MAX_HITS,
        "search_depth": "basic",
    });
    let v = post_json(&url, body, None).await?;
    Ok(parse_tavily(&v))
}

fn parse_tavily(v: &serde_json::Value) -> Vec<SearchHit> {
    list(v, "/results")
        .into_iter()
        .map(|r| SearchHit {
            title: field(r, &["title"]),
            url: field(r, &["url"]),
            snippet: field(r, &["content", "snippet"]),
        })
        .collect()
}

/// 博查 Bocha —— `POST /v1/web-search`，Bearer 鉴权。
async fn bocha(
    cfg: &crate::config::SearchSettings,
    query: &str,
) -> Result<Vec<SearchHit>, FetchError> {
    let key = need_key(cfg, "博查")?;
    let url = base_or(cfg, "https://api.bochaai.com/v1/web-search");
    let body = serde_json::json!({
        "query": query,
        "count": MAX_HITS,
        "summary": true,
    });
    let v = post_json(&url, body, Some(key)).await?;
    Ok(parse_bocha(&v))
}

fn parse_bocha(v: &serde_json::Value) -> Vec<SearchHit> {
    // 正常是 `{"data":{"webPages":{"value":[…]}}}`；个别版本少一层 `data`。
    let arr = list(v, "/data/webPages/value");
    let arr = if arr.is_empty() {
        list(v, "/webPages/value")
    } else {
        arr
    };
    arr.into_iter()
        .map(|r| SearchHit {
            title: field(r, &["name", "title"]),
            url: field(r, &["url"]),
            snippet: field(r, &["snippet", "summary", "description"]),
        })
        .collect()
}

/// 自定义 —— 请求方式 / 参数名 / 鉴权头 / 结果路径**全按配置来**。
///
/// 默认值（`get` + `q` + `results` + `title`/`url`/`snippet`）是最常见的那套形状，
/// 用户不改也能接上一个符合它的服务；字段名对不上就改配置 —— 不用为它再写代码。
async fn custom(
    cfg: &crate::config::SearchSettings,
    query: &str,
) -> Result<Vec<SearchHit>, FetchError> {
    let base = base_or(cfg, "");
    if base.is_empty() {
        return Err(FetchError::BadUrl(
            "搜索后端选了「自定义」，但没填地址（设置 → 联网）".to_owned(),
        ));
    }
    if !(base.starts_with("http://") || base.starts_with("https://")) {
        return Err(FetchError::BadUrl(
            "自定义搜索地址要以 http:// 或 https:// 开头".to_owned(),
        ));
    }

    let param = pick(cfg.query_param.as_deref(), "q");
    // 鉴权：header 名留空 = 一个头都不加；有名字没值也当没配。
    let auth = cfg
        .auth_header
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .and_then(|h| {
            let v = cfg.auth_value.as_deref().map(str::trim).unwrap_or("");
            (!v.is_empty()).then_some((h, v))
        });
    let post = cfg
        .method
        .as_deref()
        .map(str::trim)
        .is_some_and(|m| m.eq_ignore_ascii_case("post"));

    let v = if post {
        // ⚠️ `json!` 的键位置只认字面量 / 标识符 —— 写 `json!({ param: q })` 会得到
        //    字面键 "param"。参数名是变量，得手工建 Map。
        let mut body = serde_json::Map::new();
        body.insert(
            param.to_owned(),
            serde_json::Value::String(query.to_owned()),
        );
        let mut req = client().post(&base).json(&serde_json::Value::Object(body));
        if let Some((h, val)) = auth {
            req = req.header(h, val);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| FetchError::Failed(format!("连不上 {base}：{e}")))?;
        read_json(resp, &base).await?
    } else {
        let mut url = reqwest::Url::parse(&base)
            .map_err(|e| FetchError::BadUrl(format!("自定义搜索地址不合法：{e}")))?;
        url.query_pairs_mut().append_pair(param, query);
        let shown = url.to_string();
        let mut req = client().get(shown.as_str());
        if let Some((h, val)) = auth {
            req = req.header(h, val);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| FetchError::Failed(format!("连不上 {shown}：{e}")))?;
        read_json(resp, &shown).await?
    };
    Ok(parse_custom(&v, cfg))
}

/// 按配置里的路径 / 字段名把响应读成 `SearchHit`。
fn parse_custom(v: &serde_json::Value, cfg: &crate::config::SearchSettings) -> Vec<SearchHit> {
    let path = pick(cfg.results_path.as_deref(), "results");
    let t_key = pick(cfg.title_field.as_deref(), "title");
    let u_key = pick(cfg.url_field.as_deref(), "url");
    let s_key = pick(cfg.snippet_field.as_deref(), "snippet");
    let Some(arr) = dig(v, path).and_then(serde_json::Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .map(|r| SearchHit {
            title: field(r, &[t_key]),
            url: field(r, &[u_key]),
            snippet: field(r, &[s_key]),
        })
        .collect()
}

/// 取一个配置项，空白当没填。
fn pick<'a>(v: Option<&'a str>, default: &'a str) -> &'a str {
    v.map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default)
}

/// 按**点分路径**取值（`data.items` / `content.text`）。空路径 = 对象本身。
fn dig<'a>(v: &'a serde_json::Value, path: &str) -> Option<&'a serde_json::Value> {
    let mut cur = v;
    for seg in path.split('.') {
        let seg = seg.trim();
        if seg.is_empty() {
            continue;
        }
        cur = cur.get(seg)?;
    }
    Some(cur)
}

fn need_key<'a>(cfg: &'a crate::config::SearchSettings, who: &str) -> Result<&'a str, FetchError> {
    cfg.api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| FetchError::BadUrl(format!("{who} 没配 API key —— 去 设置 → 联网 里填一把")))
}

fn base_or(cfg: &crate::config::SearchSettings, default: &str) -> String {
    cfg.base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default)
        .to_owned()
}

/// 按候选键取第一个非空字符串（各家字段名不一样；键可以是点分路径）。
fn field(v: &serde_json::Value, keys: &[&str]) -> String {
    for k in keys {
        if let Some(s) = dig(v, k).and_then(serde_json::Value::as_str) {
            let t = s.trim();
            if !t.is_empty() {
                return t.to_owned();
            }
        }
    }
    String::new()
}

/// 按 JSON Pointer 取数组（取不到 / 不是数组 = 空）。
fn list<'a>(v: &'a serde_json::Value, ptr: &str) -> Vec<&'a serde_json::Value> {
    v.pointer(ptr)
        .and_then(serde_json::Value::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default()
}

async fn post_json(
    url: &str,
    body: serde_json::Value,
    bearer: Option<&str>,
) -> Result<serde_json::Value, FetchError> {
    let mut req = client().post(url).json(&body);
    if let Some(k) = bearer {
        req = req.bearer_auth(k);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| FetchError::Failed(format!("连不上 {url}：{e}")))?;
    read_json(resp, url).await
}

/// 读 JSON 响应：非 2xx 把对方 body 带一段出来 —— 「401 + 一句 key 无效」
/// 比干巴巴的 401 有用得多。
async fn read_json(resp: reqwest::Response, url: &str) -> Result<serde_json::Value, FetchError> {
    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| FetchError::Failed(format!("读响应失败：{e}")))?;
    if !status.is_success() {
        let (peek, _) = clip_text(text.trim(), 300);
        return Err(FetchError::Failed(format!(
            "{url} 返回 HTTP {}：{peek}",
            status.as_u16()
        )));
    }
    serde_json::from_str(&text).map_err(|e| {
        let (peek, _) = clip_text(text.trim(), 200);
        FetchError::Failed(format!("{url} 返回的不是 JSON（{e}）：{peek}"))
    })
}

/// 拼给模型看的那段。
fn render_hits(label: &str, query: &str, hits: &[SearchHit]) -> String {
    if hits.is_empty() {
        return format!(
            "搜「{query}」（{label}）：一条都没找到。换个说法再试，\
             或者直接用 web_fetch 抓你已经知道的地址。"
        );
    }
    let mut out = format!("搜「{query}」（{label}，{} 条）：\n", hits.len());
    for (i, h) in hits.iter().enumerate() {
        let (snip, _) = clip_text(&h.snippet, MAX_SNIPPET);
        let snip = collapse(&snip);
        out.push_str(&format!("\n{}. {}\n   {}\n", i + 1, h.title, h.url));
        if !snip.is_empty() {
            out.push_str(&format!("   {snip}\n"));
        }
    }
    out.push_str("\n要看哪条就用 web_fetch 抓它的地址。");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 本机 / 内网地址一律拒 —— 这条是**安全底线**，不是「顺手校验」。
    #[test]
    fn rejects_local_and_private_targets() {
        for bad in [
            "http://localhost/",
            "http://127.0.0.1:7861/api/health",
            "http://10.0.0.5/",
            "http://192.168.1.1/",
            "http://172.16.0.1/",
            "http://169.254.169.254/latest/meta-data/",
            "http://[::1]/",
            "http://foo.localhost/",
            "http://printer.local/",
            "http://db.internal/",
            "file:///etc/passwd",
            "ftp://example.com/x",
            "   ",
        ] {
            assert!(check_url(bad).is_err(), "本该拒绝：{bad}");
        }
    }

    #[test]
    fn accepts_normal_http_urls() {
        for ok in [
            "https://example.com",
            "https://example.com/a/b?q=1#frag",
            "http://93.184.216.34/",
        ] {
            assert!(check_url(ok).is_ok(), "本该放行：{ok}");
        }
    }

    /// 重定向**每一跳**都要过检查：公网页面回一句 `302 Location: http://169.254.169.254/…`
    /// 就能把云元数据喂进上下文，只看首个地址的检查一跳就失效。
    ///
    /// 单测里没有「公网域名」，所以反过来钉：本机起一个只回 302 的服务器，
    /// 让它跳去链路本地地址 —— 直连 client 必须拒，且错误里要说清跳到了哪儿。
    #[tokio::test]
    async fn redirect_into_a_private_address_is_refused() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let lis = TcpListener::bind("127.0.0.1:0").expect("起监听");
        let port = lis.local_addr().expect("端口").port();
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = lis.accept() {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf);
                let _ = s.write_all(
                    b"HTTP/1.1 302 Found\r\nLocation: http://169.254.169.254/latest/meta-data/\r\n\
                      Content-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        });

        // 首跳是本机地址（fetch_with 只会拦模型给的地址，这里直接测 grab 的策略）
        let start = reqwest::Url::parse(&format!("http://127.0.0.1:{port}/hop")).unwrap();
        let err = match grab(&start, None, &client()).await {
            Err(e) => e,
            Ok(_) => panic!("跳到链路本地地址必须被拒"),
        };
        let msg = match err {
            FetchError::Failed(m) => m,
            other => panic!("该是 Failed，实际 {other:?}"),
        };
        assert!(
            msg.contains("169.254.169.254"),
            "错误里要说清跳到了哪儿：{msg}"
        );
        assert!(msg.contains("重定向"), "错误里要说明是重定向被拦：{msg}");
    }

    /// 正文在、噪音没了、块级标签换成了行。
    #[test]
    fn html_to_text_drops_scripts_and_keeps_body() {
        let html = r#"
            <html><head><title>标题 &amp; 副标题</title>
            <style>body{color:red}</style>
            <script>var x = "<p>假的</p>";</script></head>
            <body>
              <!-- 注释 -->
              <h1>第一节</h1>
              <p>第一段&nbsp;文字。</p>
              <p>第二段 &lt;tag&gt;。</p>
              <noscript>要开 JS</noscript>
              <div>最后一行</div>
            </body></html>
        "#;
        let got = html_to_text(html);
        assert!(got.contains("第一节"), "{got}");
        assert!(got.contains("第一段 文字。"), "{got}");
        assert!(got.contains("第二段 <tag>。"), "{got}");
        assert!(!got.contains("color:red"), "style 该被丢掉：{got}");
        assert!(!got.contains("假的"), "script 内容该被丢掉：{got}");
        assert!(!got.contains("要开 JS"), "noscript 该被丢掉：{got}");
        assert!(!got.contains("注释"), "注释该被丢掉：{got}");
        // ⚠️ 不能断言「不含 `<`」—— `第二段 <tag>。` 里的尖括号是**实体解码**出来的正文，
        //    本来就该在。要检查的是标签壳子没残留。
        assert!(!got.contains("<div"), "不该残留标签：{got}");
        assert!(!got.contains("</"), "不该残留闭合标签：{got}");
        // 块级标签要变成换行（不能整页挤成一行）
        assert!(got.lines().count() >= 4, "该分行：{got}");
        assert_eq!(page_title(html).as_deref(), Some("标题 & 副标题"));
    }

    /// 连续空行压成一个，行内空白压成一个空格。
    #[test]
    fn collapses_blank_lines_and_inline_spaces() {
        assert_eq!(collapse("a\n\n\n\nb\n   \n c   d "), "a\n\nb\n\nc d");
    }

    /// 截断必须落在字符边界上，不能把中文劈成半个（劈了就是非法 UTF-8 拼接）。
    #[test]
    fn clip_never_splits_a_multibyte_char() {
        let s = "中文".repeat(100); // 每个字 3 字节
        let (got, cut) = clip_text(&s, 10);
        assert!(cut);
        assert_eq!(got.len(), 9, "9 是 3 的整数倍，才落在字符边界上");
        assert!(s.starts_with(&got));
    }

    /// **真抓一次**（手动跑，常规 `cargo test` 不跑 —— 沙箱 / CI 不一定有外网）：
    /// ```text
    /// cargo test -p projecty-agentd -- --ignored live_fetch
    /// ```
    /// 钉的是「整条链路真的通」：DNS / TLS / 重定向 / 解压 / 剥标签 / 抬头格式。
    #[tokio::test]
    #[ignore]
    async fn live_fetch_example_com() {
        let got = fetch("https://example.com").await.expect("该抓得到");
        assert!(got.contains("地址：https://example.com"), "{got}");
        assert!(got.contains("类型：网页"), "{got}");
        assert!(got.contains("Example Domain"), "正文该在：{got}");
        // 剥干净了：不该有标签壳子
        assert!(!got.contains("<html"), "{got}");
        assert!(!got.contains("<style"), "{got}");
    }

    /// 免费通道的两种真实页面结构都能读出结果，跟踪地址必须还原成原文地址。
    #[test]
    fn parses_free_result_pages_and_unwraps_target_urls() {
        let html = r#"
          <html><body>
            <div class="result results_links">
              <a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fdoc.rust-lang.org%2Fbook%2F&amp;rut=abc">The Rust <b>Book</b></a>
              <a class="result__snippet">A guide to <b>Rust</b> &amp; Cargo.</a>
            </div>
            <a class="nav-link" href="https://duckduckgo.com/">别拿导航凑数</a>
            <a class="result__a" href="https://example.com/already-direct">直接结果</a>
          </body></html>"#;
        let hits = parse_free_results(html);
        assert_eq!(hits.len(), 2, "{hits:?}");
        assert_eq!(hits[0].title, "The Rust Book");
        assert_eq!(hits[0].url, "https://doc.rust-lang.org/book/");
        assert_eq!(hits[0].snippet, "A guide to Rust & Cargo.");
        assert_eq!(hits[1].url, "https://example.com/already-direct");

        let lite = r#"<table><tr><td><a class="result-link" href="https://example.com/lite">Lite</a></td></tr>
          <tr><td class="result-snippet">Lite <b>摘要</b> 后半段</td></tr></table>"#;
        assert_eq!(parse_free_results(lite)[0].snippet, "Lite 摘要 后半段");
        assert_eq!(parse_free_results(lite)[0].snippet, "Lite 摘要 后半段");
    }

    /// Bing 结果页（cn.bing.com 实测结构）能读出标题/地址/摘要；侧栏与页脚的
    /// 链接不算结果，重复地址去重。
    #[test]
    fn parses_bing_algo_blocks_with_title_url_and_snippet() {
        let html = r#"
          <html><body><ol id="b_results">
            <li class="b_algo" data-iid="SERP.1">
              <div><h2><a target="_blank" href="https://doc.rust-lang.org/book/" h="ID=SERP,1.1"><strong>Rust</strong> Book</a></h2>
              <div class="b_caption"><p>知识在 <b>Rust</b> 里 &amp; Cargo。</p></div></div>
            </li>
            <li class="b_algo">
              <h2><a href="https://example.com/dup">重复地址不算</a></h2><p>x</p>
            </li>
            <li class="b_algo">
              <h2><a href="https://doc.rust-lang.org/book/">同地址第二条</a></h2><p>y</p>
            </li>
          </ol>
          <a href="https://www.bing.com/footer">页脚链接不算</a>
          </body></html>"#;
        let hits = parse_bing_results(html);
        assert_eq!(hits.len(), 2, "{hits:?}");
        assert_eq!(hits[0].title, "Rust Book");
        assert_eq!(hits[0].url, "https://doc.rust-lang.org/book/");
        assert_eq!(hits[0].snippet, "知识在 Rust 里 & Cargo。");
        assert_eq!(hits[1].url, "https://example.com/dup");
    }

    #[test]
    fn free_result_urls_reject_non_http_targets() {
        assert_eq!(
            free_result_url("//duckduckgo.com/l/?uddg=javascript%3Aalert(1)"),
            None
        );
        assert_eq!(free_result_url("not a url"), None);
    }

    /// 自己的服务有结果就立即返回，不能再打免费通道。
    #[tokio::test]
    async fn configured_search_wins_without_contacting_the_free_endpoint() {
        let server = SearchStub::new(
            r#"{"results":[{"title":"自己的服务","url":"https://owned.example","snippet":"优先"}]}"#,
        );
        let cfg = crate::config::SearchSettings {
            kind: "custom".into(),
            base_url: Some(server.url()),
            ..Default::default()
        };
        let got = search_with_free(Some(&cfg), "测试", &[free_src("http://127.0.0.1:9/free".into(), parse_free_results)])
            .await
            .expect("自己的服务能用就直接成功");
        assert!(got.contains("自己的服务"), "{got}");
        assert!(!got.contains("免费网页结果"), "{got}");
        assert_eq!(server.hits(), 1);
    }

    /// 自有服务报错后自动兜底；免费通道失败才返回模型能转述的配置引导。
    #[tokio::test]
    async fn falls_back_after_the_configured_service_fails() {
        let bad = SearchStub::status(500, "bad key");
        let free = SearchStub::new(
            r#"<a class="result__a" href="https://example.com/doc">兜底结果</a><a class="result__snippet">免费摘要</a>"#,
        );
        let cfg = crate::config::SearchSettings {
            kind: "custom".into(),
            base_url: Some(bad.url()),
            ..Default::default()
        };
        let got = search_with_free(Some(&cfg), "测试", &[free_src(free.url(), parse_free_results)])
            .await
            .expect("免费兜底该成功");
        assert!(got.contains("已自动改用免费通道"), "{got}");
        assert!(got.contains("兜底结果"), "{got}");
        assert!(got.contains("免费摘要"), "{got}");
        assert_eq!(bad.hits(), 1);
        assert_eq!(free.hits(), 1);

        let err = search_with_free(
            None,
            "测试",
            &[
                free_src(SearchStub::new("没有结果").url(), parse_free_results),
                free_src(SearchStub::new("没有结果").url(), parse_free_results),
            ],
        )
        .await
        .expect_err("全部失败要报错");
        let FetchError::Failed(msg) = err else {
            panic!("该是执行失败")
        };
        assert!(msg.contains("搜索未成功"), "{msg}");
        assert!(msg.contains("设置 → 联网"), "{msg}");
        assert!(msg.contains("提供网页链接"), "{msg}");
        assert!(!msg.contains("请在回复中告诉用户"), "{msg}");
        assert!(!msg.contains("不要原样重试"), "{msg}");
        assert_eq!(
            msg.matches("免费搜索没有返回可识别的结果").count(),
            1,
            "{msg}"
        );
        assert!(msg.chars().count() < 160, "{msg}");
    }

    /// 本机 HTTP 桩：测调度不依赖公网，也不把真实搜索地址写进断言。
    /// `FreeSource.url` 是 `&'static str`，桩地址是运行时生成的 —— 测试里泄漏一下换 `static`。
    fn free_src(url: String, parse: fn(&str) -> Vec<SearchHit>) -> FreeSource {
        FreeSource {
            url: Box::leak(url.into_boxed_str()),
            parse,
        }
    }

    struct SearchStub {
        url: String,
        hits: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl SearchStub {
        fn new(body: &str) -> Self {
            Self::status(200, body)
        }

        fn status(code: u16, body: &str) -> Self {
            use std::io::{Read, Write};
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("起搜索桩");
            let url = format!("http://{}/search", listener.local_addr().unwrap());
            let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let counted = hits.clone();
            let body = body.to_owned();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { break };
                    counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let mut buf = [0; 4096];
                    let _ = stream.read(&mut buf);
                    let head = format!(
                        "HTTP/1.1 {code} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(body.as_bytes());
                }
            });
            Self { url, hits }
        }

        fn url(&self) -> String {
            self.url.clone()
        }
        fn hits(&self) -> usize {
            self.hits.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    #[test]
    fn parse_tavily_picks_title_url_and_content() {
        let v: serde_json::Value = serde_json::from_str(
            r#"{"results":[
                 {"title":"Rust 文档","url":"https://doc.rust-lang.org/","content":"  std 的入口  "},
                 {"title":"","url":"https://b.example","content":"没标题也算一条"}
               ]}"#,
        )
        .unwrap();
        let hits = parse_tavily(&v);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].title, "Rust 文档");
        assert_eq!(hits[0].url, "https://doc.rust-lang.org/");
        assert_eq!(hits[0].snippet, "std 的入口"); // 首尾空白要削掉
        assert_eq!(hits[1].title, "");
    }

    /// 博查那层 `data.webPages.value` 要钻对；少一层 `data` 的老版本也要能读。
    #[test]
    fn parse_bocha_reaches_into_data_web_pages_value() {
        let v: serde_json::Value = serde_json::from_str(
            r#"{"data":{"webPages":{"value":[
                 {"name":"博查","url":"https://bochaai.com","snippet":"国内搜索 API"}
               ]}}}"#,
        )
        .unwrap();
        let hits = parse_bocha(&v);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "博查");
        assert_eq!(hits[0].snippet, "国内搜索 API");

        let flat: serde_json::Value = serde_json::from_str(
            r#"{"webPages":{"value":[{"name":"x","url":"https://x","summary":"摘要"}]}}"#,
        )
        .unwrap();
        assert_eq!(parse_bocha(&flat)[0].snippet, "摘要");
    }

    /// 自定义档的**默认值**：`results[].{title,url,snippet}`，什么都不配就能读。
    #[test]
    fn parse_custom_uses_the_default_paths() {
        let v: serde_json::Value = serde_json::from_str(
            r#"{"results":[{"title":"A","url":"https://a","snippet":"aa"},
                           {"title":"B","url":"https://b","snippet":"bb"}]}"#,
        )
        .unwrap();
        let cfg = crate::config::SearchSettings {
            kind: "custom".into(),
            api_key: None,
            base_url: Some("https://x.example/api".into()),
            method: None,
            query_param: None,
            auth_header: None,
            auth_value: None,
            results_path: None,
            title_field: None,
            url_field: None,
            snippet_field: None,
        };
        let hits = parse_custom(&v, &cfg);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[1].url, "https://b");
    }

    /// 字段名 / 路径**全可配**：用户自己的服务长什么样就填什么样，不用为它写代码。
    /// 这里故意用一层点分路径 + 三个非默认字段名 + 一个嵌套摘要字段。
    #[test]
    fn parse_custom_follows_configured_paths_and_fields() {
        let v: serde_json::Value = serde_json::from_str(
            r#"{"data":{"items":[
                 {"name":"甲","link":"https://jia","desc":{"text":"甲的摘要"}},
                 {"name":"乙","link":"https://yi","desc":{"text":"乙的摘要"}}
               ]}}"#,
        )
        .unwrap();
        let cfg = crate::config::SearchSettings {
            kind: "custom".into(),
            api_key: None,
            base_url: Some("https://x.example/api".into()),
            method: Some("post".into()),
            query_param: Some("keyword".into()),
            auth_header: None,
            auth_value: None,
            results_path: Some("data.items".into()),
            title_field: Some("name".into()),
            url_field: Some("link".into()),
            snippet_field: Some("desc.text".into()),
        };
        let hits = parse_custom(&v, &cfg);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].title, "甲");
        assert_eq!(hits[0].url, "https://jia");
        assert_eq!(hits[0].snippet, "甲的摘要");
        assert_eq!(hits[1].title, "乙");
    }

    /// 路径指到不存在的地方 ⇒ 空结果（**不 panic**，让 `render_hits` 去说「没找到」）。
    #[test]
    fn parse_custom_on_a_wrong_path_is_empty_not_a_panic() {
        let v: serde_json::Value = serde_json::from_str(r#"{"other":[]}"#).unwrap();
        let cfg = crate::config::SearchSettings {
            kind: "custom".into(),
            api_key: None,
            base_url: None,
            method: None,
            query_param: None,
            auth_header: None,
            auth_value: None,
            results_path: Some("data.items".into()),
            title_field: None,
            url_field: None,
            snippet_field: None,
        };
        assert!(parse_custom(&v, &cfg).is_empty());
    }

    /// 空结果要给一句**能接着做**的话，不能只回一个空字符串（模型会以为工具坏了）。
    #[test]
    fn render_hits_says_what_to_do_when_empty() {
        let got = render_hits("Tavily", "一个不存在的词", &[]);
        assert!(got.contains("一条都没找到"), "{got}");
        assert!(got.contains("web_fetch"), "要指出下一步：{got}");
    }

    /// 有结果时每条都要带地址 —— 模型下一步就是拿这个地址去 `web_fetch`。
    #[test]
    fn render_hits_lists_urls_in_order() {
        let hits = vec![
            SearchHit {
                title: "一".into(),
                url: "https://1.example".into(),
                snippet: "第一".into(),
            },
            SearchHit {
                title: "二".into(),
                url: "https://2.example".into(),
                snippet: String::new(), // 没摘要就别留空行
            },
        ];
        let got = render_hits("自定义", "q", &hits);
        assert!(got.contains("1. 一"), "{got}");
        assert!(got.contains("https://1.example"), "{got}");
        assert!(got.contains("2. 二"), "{got}");
        assert!(got.contains("https://2.example"), "{got}");
        assert!(got.contains("2 条"), "{got}");
    }

    /// Reader 地址是**字符串拼接**：目标里的 `?` / `#` 必须原样留着，
    /// 被编码成 `%3F` 的话 Jina Reader 就认不出目标地址了。
    #[test]
    fn reader_target_keeps_query_and_fragment_verbatim() {
        let cfg = crate::config::FetchSettings {
            reader_url: Some("https://r.jina.ai/".into()),
            ..Default::default()
        };
        let target = reqwest::Url::parse("https://example.com/a?b=1&c=2").unwrap();
        let via = reader_target(&cfg, &target).unwrap().unwrap();
        assert_eq!(
            via.as_str(),
            "https://r.jina.ai/https://example.com/a?b=1&c=2"
        );
    }

    /// 显式 `mode` 优先：选了「自定义」但地址**还空着**，也要报「没填地址」，
    /// 而不是悄悄退回直连（用户正在输入，界面不该自己变）。
    #[test]
    fn custom_mode_without_url_is_an_error_not_a_fallback() {
        let cfg = crate::config::FetchSettings {
            mode: Some("custom".into()),
            reader_url: Some("   ".into()),
            ..Default::default()
        };
        let target = reqwest::Url::parse("https://example.com").unwrap();
        let err = reader_target(&cfg, &target).expect_err("该报错");
        assert!(matches!(err, FetchError::BadUrl(_)), "该是参数错");
    }

    /// 选「Jina Reader」不用填地址 —— 内置地址。
    #[test]
    fn jina_mode_needs_no_url() {
        let cfg = crate::config::FetchSettings {
            mode: Some("jina".into()),
            reader_url: None,
            ..Default::default()
        };
        let target = reqwest::Url::parse("https://example.com").unwrap();
        let via = reader_target(&cfg, &target).unwrap().unwrap();
        assert!(via.as_str().starts_with("https://r.jina.ai/"), "{via}");
    }

    /// `mode = "direct"` 时不绕 Reader —— 哪怕 `reader_url` 还留着旧值。
    #[test]
    fn direct_mode_ignores_a_leftover_url() {
        let cfg = crate::config::FetchSettings {
            mode: Some("direct".into()),
            reader_url: Some("https://r.jina.ai".into()),
            ..Default::default()
        };
        let target = reqwest::Url::parse("https://example.com").unwrap();
        assert!(reader_target(&cfg, &target).unwrap().is_none());
    }

    /// 没配 Reader ⇒ 直连（返回 None），别偷偷加一层。
    #[test]
    fn reader_target_is_none_when_not_configured() {
        let cfg = crate::config::FetchSettings::default();
        let target = reqwest::Url::parse("https://example.com").unwrap();
        assert!(reader_target(&cfg, &target).unwrap().is_none());
        // 留空字符串也算没配。
        let blank = crate::config::FetchSettings {
            reader_url: Some("   ".into()),
            ..Default::default()
        };
        assert!(reader_target(&blank, &target).unwrap().is_none());
    }

    /// 自建 Reader 常在 `127.0.0.1` —— 它**不该**被 SSRF 检查挡掉
    /// （那道门只拦目标地址）。这里确认拼出来的地址能过 `Url::parse`。
    #[test]
    fn reader_target_allows_a_local_instance() {
        let cfg = crate::config::FetchSettings {
            reader_url: Some("http://127.0.0.1:3000".into()),
            ..Default::default()
        };
        let target = reqwest::Url::parse("https://example.com").unwrap();
        let via = reader_target(&cfg, &target).unwrap().unwrap();
        assert_eq!(via.host_str(), Some("127.0.0.1"));
        // ⚠️ `Url::parse` 会给路径补尾斜杠（`/https://example.com` → `…/example.com/`），
        //    这是 URL 规范化，不影响 Reader（Jina 两边都认）。
        assert_eq!(via.as_str(), "http://127.0.0.1:3000/https://example.com/");
    }
}
