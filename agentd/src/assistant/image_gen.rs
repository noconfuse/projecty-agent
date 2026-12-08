//! 内置助手的**生图**（`generate_image` 工具）—— 纯逻辑 + 薄壳工具层。
//!
//! 为什么做成工具而不是「把生图模型配成对话模型」：生图模型走 `/chat/completions`
//! 直接 400（2026-11-16 实测 Agnes："Use /v1/images/generations" / "Use /v1/videos"）。
//! 对话模型继续当大脑，生图是它手里的一件工具 —— agent 执行流里「生成 → 读回 → 再生成」
//! 天然成立，对话链路一行不动。
//!
//! 端点口径：OpenAI Images API —— `POST {host}/images/generations`，
//! body `{model, prompt, n:1, size?}`，响应 `data[0]` 里认两种形态：
//! `b64_json`（解码落盘）或 `url`（下载落盘）。各家网关参数不齐 ⇒ size 失败自动
//! 去掉重试一次（400 才重试，别的错不重试）。
//!
//! 改图走同族的 `POST {host}/images/edits`（[`edit_in`]）：multipart/form-data，
//! `image` / `image[]` 两种字段名都试一遍（网关只认一种），响应解析与生图共用。
//! 各协议族对改图的支持不齐 —— 非 openai 族直接返回明确错误，不猜着烧钱。
//!
//! 选模型的口径（[`pick_target`]）：provider 按 id 字典序稳定遍历，第一把
//! `verified_image_models`（实测过）非空的就上，没实测过回落 `image_models`（标未测）——
//! 跟对话模型 `effective_model` 的回落顺序同一个道理。
//!
//! 落盘：有工作目录存工作目录（agent 的 read_file / IM 上传都够得着）；
//! 没有存这条会话的调试目录（`scratch::session_dir`）。

use rig::tool::{DynamicTool, ToolExecutionError};
use rig::message::ToolName;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

use base64::Engine as _;

use crate::config::{AssistantSettings, GenProtocol};

/// 改图输入图的大小上限（官方 images/edits 单图 25 MB —— 超了让模型先压缩）。
const MAX_EDIT_IMAGE: u64 = 25 * 1024 * 1024;
/// 多图 / 单图字段名各家不齐；先试单图名，400 再试数组名。
const EDIT_IMAGE_FIELDS: [&str; 2] = ["image", "image[]"];

/// 一次生图请求选定的「谁出图」：协议族 + host / key / 模型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageGenTarget {
    pub provider: String,
    pub protocol: GenProtocol,
    pub host: String,
    pub api_key: String,
    pub model: String,
}

/// 从配置里挑一个生图目标。开关关着 / 全局段没配（`models` 空）或 key / host 缺 ⇒
/// `None`（工具不注册）。
///
/// key / host 解析收敛在 `config::GenerativeEndpointSettings::resolve_endpoint`
/// （生图 / 生视频同一套）；这里只负责挑模型 + 拼目标。
pub fn pick_target(s: &AssistantSettings) -> Option<ImageGenTarget> {
    let (provider, api_key, host) = s.image_gen.resolve_endpoint("image_gen")?;
    let model = s
        .image_gen
        .verified_models
        .first()
        .or_else(|| s.image_gen.models.first())?
        .clone();
    Some(ImageGenTarget {
        provider,
        protocol: s.image_gen.protocol,
        host,
        api_key,
        model,
    })
}

/// 错误分两类，跟 `web::FetchError` 同一个映射口径：
/// 参数不对 ⇒ `invalid_args`（模型该改参数），其余 ⇒ `other`（模型该换路子）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageGenError {
    /// prompt 为空这类 —— 参数本身就是错的。
    BadArgs(String),
    /// 端点 / 网络 / 响应不认识 —— 参数可能没错但事情没成。
    Failed(String),
}

/// 一张生成好的图：落盘路径 + 大小 +（端点顺手给的）改写后的描述。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedImage {
    pub path: PathBuf,
    pub bytes: usize,
    pub revised_prompt: Option<String>,
}

/// 生一张图并落盘。`save_dir` 由调用方给（工作目录或会话调试目录）。
///
/// 按配置的协议族分发（2026-11-16 拍板：平台工具，市面常用的都要接）——
/// 各家 API 没有统一标准，主流服务能归成少数几族（见 [`GenProtocol`]）。
pub async fn generate_in(
    target: &ImageGenTarget,
    prompt: &str,
    size: Option<&str>,
    save_dir: &Path,
) -> Result<GeneratedImage, ImageGenError> {
    let prompt = prompt.trim();
    if prompt.is_empty() {
        return Err(ImageGenError::BadArgs("prompt 不能为空。".to_owned()));
    }
    let size = size.map(str::trim).filter(|s| !s.is_empty());
    match target.protocol {
        GenProtocol::Openai => openai_generate(target, prompt, size, save_dir).await,
        GenProtocol::Dashscope => dashscope_generate(target, prompt, size, save_dir).await,
        other => Err(ImageGenError::Failed(format!(
            "生图不支持 {} 协议（目前支持 openai / dashscope）",
            other.as_str()
        ))),
    }
}

/// 改一张图并落盘（新文件，不覆盖原图）。`image` 是本地输入图路径；调用方负责
/// 把它锚在工作目录或本次会话的调试目录里（见 [`resolve_edit_source`]）。
///
/// 只有 openai 族有通用的 `/images/edits`；dashscope / 其他族没有可靠公共口径，
/// 明确报错让模型换路子（别拿文生图端点假装改图、白烧一次钱）。
pub async fn edit_in(
    target: &ImageGenTarget,
    prompt: &str,
    image: &Path,
    size: Option<&str>,
    save_dir: &Path,
) -> Result<GeneratedImage, ImageGenError> {
    if target.protocol != GenProtocol::Openai {
        return Err(ImageGenError::Failed(format!(
            "改图只支持 openai 协议的 /images/edits（当前是 {} 协议）",
            target.protocol.as_str()
        )));
    }
    let prompt = prompt.trim();
    if prompt.is_empty() {
        return Err(ImageGenError::BadArgs("改图指令不能为空。".to_owned()));
    }
    let size = size.map(str::trim).filter(|s| !s.is_empty());
    let meta = tokio::fs::metadata(image)
        .await
        .map_err(|e| ImageGenError::BadArgs(format!("读不到要改的图 {}：{e}", image.display())))?;
    if !meta.is_file() {
        return Err(ImageGenError::BadArgs(format!(
            "要改的图不是文件：{}",
            image.display()
        )));
    }
    if meta.len() > MAX_EDIT_IMAGE {
        return Err(ImageGenError::BadArgs(format!(
            "输入图 {} 字节，超过改图端点单图 25 MB 的上限 —— 先压缩或裁小再改",
            meta.len()
        )));
    }
    let bytes = tokio::fs::read(image)
        .await
        .map_err(|e| ImageGenError::BadArgs(format!("读不了要改的图：{e}")))?;
    let mime = sniff_mime(&bytes);
    let name = image
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("source.png")
        .to_owned();
    openai_edit(target, prompt, &bytes, &name, mime, size, save_dir).await
}

/// 把模型给的图片路径锚进「工作目录 / 本次会话调试目录」—— 跟文件工具同一套边界，
/// 不能借改图工具读工作目录外的任意文件。绝对路只认这两个根底下的（生成结果常是
/// 绝对路径），相对路按 `workdir`（没有则用调试目录）解析。
pub fn resolve_edit_source(
    workdir: Option<&Path>,
    scratch: &Path,
    given: &str,
) -> Result<PathBuf, ImageGenError> {
    let given = given.trim();
    if given.is_empty() {
        return Err(ImageGenError::BadArgs("image 不能为空。".to_owned()));
    }
    let p = Path::new(given);
    let base = workdir.unwrap_or(scratch);
    let candidate = if p.is_absolute() {
        p.to_path_buf()
    } else {
        crate::files::resolve(base, given)
            .map_err(|e| ImageGenError::BadArgs(e))?
    };
    let real = crate::files::normalize(&candidate);
    let in_base = real.starts_with(crate::files::normalize(base));
    if !in_base && !crate::scratch::owns(&real) {
        return Err(ImageGenError::BadArgs(format!(
            "只能改工作目录或本次会话目录里的图片：{given}"
        )));
    }
    Ok(real)
}

/// 落盘（字节头认扩展名 + 时间戳文件名），openai / dashscope 两个分支共用。
async fn save_image(
    bytes: Vec<u8>,
    save_dir: &Path,
    revised: Option<String>,
) -> Result<GeneratedImage, ImageGenError> {
    let ext = sniff_ext(&bytes);
    let fname = image_file_name(ext);
    tokio::fs::create_dir_all(save_dir)
        .await
        .map_err(|e| ImageGenError::Failed(format!("建目录 {save_dir:?} 失败：{e}")))?;
    let path = save_dir.join(fname);
    tokio::fs::write(&path, &bytes)
        .await
        .map_err(|e| ImageGenError::Failed(format!("写文件失败：{e}")))?;
    Ok(GeneratedImage {
        bytes: bytes.len(),
        path,
        revised_prompt: revised,
    })
}

/// 下载一张图（端点给的临时 URL，有效期短 —— 拿到就下）。
async fn download_image(client: &reqwest::Client, url: &str) -> Result<Vec<u8>, ImageGenError> {
    let res = client
        .get(url)
        .timeout(std::time::Duration::from_secs(60))
        .send()
        .await
        .map_err(|e| ImageGenError::Failed(format!("下载生成结果失败（{url}）：{e}")))?;
    if !res.status().is_success() {
        return Err(ImageGenError::Failed(format!(
            "下载生成结果失败：HTTP {} · {url}",
            res.status().as_u16()
        )));
    }
    let bytes = res
        .bytes()
        .await
        .map_err(|e| ImageGenError::Failed(format!("读生成结果失败：{e}")))
        .map(|b| b.to_vec())?;
    if bytes.is_empty() {
        return Err(ImageGenError::Failed(format!(
            "下载到的生成结果为 0 字节（URL 可能已失效）：{url}"
        )));
    }
    Ok(bytes)
}

/// **OpenAI 形态**：同步 `POST {host}/images/generations`。OpenAI 官方 + 各类
/// 兼容中转站（one-api / new-api）+ 硅基流动都走这族。
async fn openai_generate(
    target: &ImageGenTarget,
    prompt: &str,
    size: Option<&str>,
    save_dir: &Path,
) -> Result<GeneratedImage, ImageGenError> {
    let url = format!("{}/images/generations", target.host.trim_end_matches('/'));
    let client = reqwest::Client::new();
    let post = |body: Value| {
        let client = client.clone();
        let url = url.clone();
        let key = target.api_key.clone();
        async move {
            client
                .post(&url)
                .timeout(std::time::Duration::from_secs(120))
                .header("authorization", format!("Bearer {key}"))
                .json(&body)
                .send()
                .await
        }
    };

    let mut body = json!({ "model": target.model, "prompt": prompt, "n": 1 });
    if let Some(s) = size {
        body["size"] = json!(s);
    }
    let mut res = post(body.clone())
        .await
        .map_err(|e| ImageGenError::Failed(format!("连不上 {url}：{e}")))?;
    // size 是各家最不齐的参数：明确 400 才去掉重试一次（别的错重试是白烧一张图的钱）。
    if res.status() == reqwest::StatusCode::BAD_REQUEST && size.is_some() {
        let mut retry = body.clone();
        if let Some(o) = retry.as_object_mut() {
            o.remove("size");
        }
        res = post(retry)
            .await
            .map_err(|e| ImageGenError::Failed(format!("连不上 {url}：{e}")))?;
    }
    if !res.status().is_success() {
        return Err(openai_http_error(res, &url));
    }
    decode_openai_image(&client, res, save_dir).await
}

/// 生图 / 改图共用的「HTTP 非 2xx 怎么说人话」—— 不把服务商原文甩给用户。
fn openai_http_error(res: reqwest::Response, url: &str) -> ImageGenError {
    let code = res.status().as_u16();
    let why = crate::assistant::errors::friendly(&format!("status {code}")).message;
    ImageGenError::Failed(format!("{} · {url}", why.trim_end_matches('。')))
}

/// 生图 / 改图共用的响应解析 + 落盘。`generations` 和 `edits` 的返回形状一致，
/// 别各写一份（空 b64_json / images[] 那些坑踩一次就够了）。
async fn decode_openai_image(
    client: &reqwest::Client,
    res: reqwest::Response,
    save_dir: &Path,
) -> Result<GeneratedImage, ImageGenError> {
    let endpoint = res.url().to_string();
    let v: Value = res
        .json()
        .await
        .map_err(|e| ImageGenError::Failed(format!("{endpoint} 返回的不是 JSON：{e}")))?;
    // 结果数组两套字段名并存：OpenAI 官方 / 多数中转站是 `data[]`；硅基流动是
    // `images[]`（2026-11-16 实查文档）。两处都翻，谁有内容用谁。
    let item = v
        .get("data")
        .and_then(|d| d.as_array())
        .and_then(|a| a.first())
        .or_else(|| {
            v.get("images")
                .and_then(|d| d.as_array())
                .and_then(|a| a.first())
        })
        .ok_or_else(|| {
            ImageGenError::Failed(format!(
                "{endpoint} 的响应里没有 data[0] / images[0]，可能这把 key 没开对应能力"
            ))
        })?;
    let revised = item
        .get("revised_prompt")
        .and_then(|p| p.as_str())
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_owned);
    // ⚠️ Agnes 的形态是 `b64_json` 字段**恒在但值是空串**、真图在 `url` ——
    // 选分支前必须滤掉空值，否则空串解码成 0 字节，「成功」落一张空文件
    //（2026-11-16 实测踩坑）。
    let b64 = item
        .get("b64_json")
        .and_then(|b| b.as_str())
        .map(str::trim)
        .filter(|b| !b.is_empty());
    let url = item
        .get("url")
        .and_then(|u| u.as_str())
        .map(str::trim)
        .filter(|u| !u.is_empty());
    let bytes: Vec<u8> = if let Some(b64) = b64 {
        base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| ImageGenError::Failed(format!("b64_json 解码失败：{e}")))?
    } else if let Some(u) = url {
        download_image(client, u).await?
    } else {
        return Err(ImageGenError::Failed(
            "响应的结果项里既没有非空 b64_json 也没有 url，这个端点的返回格式不认识。".to_owned(),
        ));
    };
    if bytes.is_empty() {
        return Err(ImageGenError::Failed(
            "生成结果为空（0 字节），端点可能没有真正出图".to_owned(),
        ));
    }
    save_image(bytes, save_dir, revised).await
}

/// **OpenAI 改图**：multipart `POST {host}/images/edits`。字段名先试 `image`，
/// 400 再试 `image[]`（官方现在主推后者，老网关只认前者）—— 只重试一次，别的错
/// 原样报回，别拿同一张图反复烧钱。
async fn openai_edit(
    target: &ImageGenTarget,
    prompt: &str,
    bytes: &[u8],
    filename: &str,
    mime: &'static str,
    size: Option<&str>,
    save_dir: &Path,
) -> Result<GeneratedImage, ImageGenError> {
    let url = format!("{}/images/edits", target.host.trim_end_matches('/'));
    let client = reqwest::Client::new();
    let mut last_bad_request: Option<reqwest::Response> = None;
    for field in EDIT_IMAGE_FIELDS {
        let mut form = reqwest::multipart::Form::new()
            .text("model", target.model.clone())
            .text("prompt", prompt.to_owned())
            .text("n", "1");
        if let Some(s) = size {
            form = form.text("size", s.to_owned());
        }
        let part = reqwest::multipart::Part::bytes(bytes.to_vec())
            .file_name(filename.to_owned())
            .mime_str(mime)
            .map_err(|e| ImageGenError::Failed(format!("构造图片表单失败：{e}")))?;
        form = form.part(field, part);
        let res = client
            .post(&url)
            .timeout(std::time::Duration::from_secs(180))
            .header("authorization", format!("Bearer {}", target.api_key))
            .multipart(form)
            .send()
            .await
            .map_err(|e| ImageGenError::Failed(format!("连不上 {url}：{e}")))?;
        if res.status() == reqwest::StatusCode::BAD_REQUEST {
            last_bad_request = Some(res);
            continue; // 换另一个字段名再试一次
        }
        if !res.status().is_success() {
            return Err(openai_http_error(res, &url));
        }
        return decode_openai_image(&client, res, save_dir).await;
    }
    Err(match last_bad_request {
        Some(res) => openai_http_error(res, &url),
        None => ImageGenError::Failed(format!("改图端点 {url} 没返回结果")),
    })
}

/// **阿里百炼（DashScope）异步任务族**：万相文生图。host 填**站点根**
/// （`https://dashscope.aliyuncs.com`，端点自带 `/api/v1/...` 前缀）。
///
/// 提交 `POST /api/v1/services/aigc/text2image/image-synthesis`（头
/// `X-DashScope-Async: enable`，body `{model, input:{prompt}, parameters:{size?}}`，
/// size 用 `*` 分隔 —— 收到 `1024x1024` 自动转 `1024*1024`）→ 轮询
/// `GET /api/v1/tasks/{task_id}` → 成功后下载 `output.results[].url`。
async fn dashscope_generate(
    target: &ImageGenTarget,
    prompt: &str,
    size: Option<&str>,
    save_dir: &Path,
) -> Result<GeneratedImage, ImageGenError> {
    use std::time::Duration;
    const POLL: Duration = Duration::from_secs(3);
    const TIMEOUT: Duration = Duration::from_secs(6 * 60);

    let host = target.host.trim_end_matches('/');
    let client = reqwest::Client::new();
    let auth = format!("Bearer {}", target.api_key);

    let mut params = json!({ "n": 1 });
    if let Some(s) = size {
        params["size"] = json!(s.replace('x', "*"));
    }
    let submit_url = format!("{host}/api/v1/services/aigc/text2image/image-synthesis");
    let res = client
        .post(&submit_url)
        .timeout(Duration::from_secs(60))
        .header("authorization", &auth)
        .header("X-DashScope-Async", "enable")
        .json(&json!({
            "model": target.model,
            "input": { "prompt": prompt },
            "parameters": params
        }))
        .send()
        .await
        .map_err(|e| ImageGenError::Failed(format!("连不上 {submit_url}：{e}")))?;
    if !res.status().is_success() {
        let code = res.status().as_u16();
        let why = crate::assistant::errors::friendly(&format!("status {code}")).message;
        return Err(ImageGenError::Failed(format!(
            "{} · {submit_url}",
            why.trim_end_matches('。')
        )));
    }
    let v: Value = res
        .json()
        .await
        .map_err(|e| ImageGenError::Failed(format!("{submit_url} 返回的不是 JSON：{e}")))?;
    let task_id = v
        .get("task_id")
        .or_else(|| v.pointer("/output/task_id"))
        .and_then(|t| t.as_str())
        .ok_or_else(|| {
            ImageGenError::Failed(format!("{submit_url} 的响应里没有 task_id，返回格式不认识"))
        })?
        .to_owned();

    let query_url = format!("{host}/api/v1/tasks/{task_id}");
    let started = std::time::Instant::now();
    loop {
        tokio::time::sleep(POLL).await;
        if started.elapsed() > TIMEOUT {
            return Err(ImageGenError::Failed(format!(
                "万相任务 6 分钟还没出图（task_id={task_id}）—— 任务可能还在端点侧跑，稍后重试"
            )));
        }
        let v: Value = client
            .get(&query_url)
            .timeout(Duration::from_secs(20))
            .header("authorization", &auth)
            .send()
            .await
            .map_err(|e| ImageGenError::Failed(format!("连不上 {query_url}：{e}")))?
            .json()
            .await
            .map_err(|e| ImageGenError::Failed(format!("{query_url} 返回的不是 JSON：{e}")))?;
        // 状态字段两套名 + 大小写不齐（`task_status` 大写 / `status` 混写）—— 归一再比。
        let st = v
            .get("task_status")
            .or_else(|| v.get("status"))
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .to_ascii_uppercase();
        match st.as_str() {
            "SUCCEEDED" | "SUCCESS" => {
                let url = ["output.results", "output.task_results", "results"]
                    .iter()
                    .find_map(|p| {
                        v.pointer(p)
                            .and_then(|a| a.as_array())
                            .and_then(|a| a.first())
                            .and_then(|i| i.get("url"))
                            .and_then(|u| u.as_str())
                            .filter(|u| !u.is_empty())
                            .map(str::to_owned)
                    })
                    .ok_or_else(|| {
                        ImageGenError::Failed(format!(
                            "任务 {task_id} 成功但响应里找不到 results[].url，返回格式不认识"
                        ))
                    })?;
                let bytes = download_image(&client, &url).await?;
                return save_image(bytes, save_dir, None).await;
            }
            "FAILED" | "CANCELED" | "CANCELLED" => {
                let why = v
                    .pointer("/output/message")
                    .or_else(|| v.pointer("/message"))
                    .or_else(|| v.pointer("/output/code"))
                    .and_then(|m| m.as_str())
                    .unwrap_or("端点没给原因");
                return Err(ImageGenError::Failed(format!(
                    "万相任务失败（task_id={task_id}）：{why}"
                )));
            }
            _ => continue, // PENDING / RUNNING —— 继续轮询
        }
    }
}

/// 「这个模型这个端点收不收」的最小探针：**提交即验**，不等出图（跟对话模型
/// `ping_model`、生视频的 `submit` 探针同一个口径）。openai 族真发一次最小生图；
/// dashscope 族提交异步任务、拿到 `task_id` 就算通过。
pub async fn probe(target: &ImageGenTarget) -> Result<(), String> {
    const PROBE_PROMPT: &str = "a red circle on white background";
    let client = reqwest::Client::new();
    match target.protocol {
        GenProtocol::Openai => {
            // OpenAI Images API 口径：body 只要 model + prompt。⚠️ 故意不带 size ——
            // 这是「能不能用」的探针，别把参数各家不齐的风险带进来。
            let url = format!("{}/images/generations", target.host.trim_end_matches('/'));
            let res = client
                .post(&url)
                .timeout(std::time::Duration::from_secs(30))
                .header("authorization", format!("Bearer {}", target.api_key))
                .json(&json!({ "model": target.model, "prompt": PROBE_PROMPT, "n": 1 }))
                .send()
                .await;
            match res {
                Ok(r) if r.status().is_success() => Ok(()),
                Ok(r) => Err(format!("HTTP {}", r.status().as_u16())),
                Err(e) => Err(format!("连不上：{e}")),
            }
        }
        GenProtocol::Dashscope => {
            let host = target.host.trim_end_matches('/');
            let url = format!("{host}/api/v1/services/aigc/text2image/image-synthesis");
            let res = client
                .post(&url)
                .timeout(std::time::Duration::from_secs(30))
                .header("authorization", format!("Bearer {}", target.api_key))
                .header("X-DashScope-Async", "enable")
                .json(&json!({
                    "model": target.model,
                    "input": { "prompt": PROBE_PROMPT },
                    "parameters": { "n": 1 }
                }))
                .send()
                .await;
            match res {
                Ok(r) if r.status().is_success() => {
                    let v: Value = r.json().await.unwrap_or(Value::Null);
                    if task_id_ok(&v) {
                        Ok(())
                    } else {
                        Err("响应里没有 task_id，返回格式不认识".to_owned())
                    }
                }
                Ok(r) => Err(format!("HTTP {}", r.status().as_u16())),
                Err(e) => Err(format!("连不上：{e}")),
            }
        }
        other => Err(format!("生图不支持 {} 协议", other.as_str())),
    }
}

/// 探针 / 提交共用的「响应里有任务 ID 吗」检查（`video_gen::task_id_of` 的图版）。
fn task_id_ok(v: &Value) -> bool {
    v.get("task_id")
        .or_else(|| v.pointer("/output/task_id"))
        .and_then(|t| t.as_str())
        .map(|s| !s.is_empty())
        .unwrap_or(false)
}

/// 按字节头认扩展名（PNG / JPEG / GIF / WebP），认不出给 png —— 名字错了顶多
/// 预览器猜错，内容不丢。
fn sniff_ext(b: &[u8]) -> &'static str {
    if b.starts_with(&[0x89, b'P', b'N', b'G']) {
        "png"
    } else if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "jpg"
    } else if b.starts_with(b"GIF8") {
        "gif"
    } else if b.len() >= 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        "webp"
    } else {
        "png"
    }
}

/// multipart 上传用的 MIME —— 从字节头认，不信扩展名（改图端点对 MIME 比文件名敏感）。
fn sniff_mime(b: &[u8]) -> &'static str {
    match sniff_ext(b) {
        "jpg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => "image/png",
    }
}

/// 文件名：`image-<本地时间到秒>.<ext>`。同秒两张会撞 —— 生成一张图要几秒，
/// 实际撞不上；真撞了 `fs::write` 后写赢，可接受。
fn image_file_name(ext: &str) -> String {
    format!("image-{}.{ext}", chrono::Local::now().format("%Y%m%d-%H%M%S"))
}

/// `generate_image` 工具的薄壳：解析参数 → 调 [`generate_in`]。
///
/// ⚠️ 一次调用生成**一张**（n 固定 1）：生图按张计费，描述里劝模型别在循环里刷；
/// 要多张让它多调几次（每次还能按需改 prompt）。
pub fn tool(target: ImageGenTarget, workdir: Option<PathBuf>, scene: String) -> DynamicTool {
    DynamicTool::new(
        ToolName::new("generate_image").expect("工具名非空"),
        crate::assistant::prompts::DESC_IMAGE_GEN,
        json!({
            "type": "object",
            "properties": {
                "prompt": { "type": "string", "description": "画面描述，写具体：主体、动作、风格、构图、配色。这是生图模型唯一能看到的输入，对话上下文不会自动带过去" },
                "size": { "type": "string", "description": "选填，如 1024x1024 / 1792x1024。端点不认这个参数会自动去掉重试，不用自己管" }
            },
            "required": ["prompt"]
        }),
        move |args: Value| {
            let target = target.clone();
            let workdir = workdir.clone();
            let scene = scene.clone();
            Box::pin(async move {
                let prompt = serde_json::from_value::<String>(args.get("prompt").cloned().unwrap_or(Value::Null))
                    .map_err(|_| ToolExecutionError::invalid_args("prompt 必须是字符串"))?;
                let size = args
                    .get("size")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned);
                // 有工作目录存工作目录（agent 后续工具够得着），没有存会话调试目录。
                let save_dir = workdir.unwrap_or_else(|| crate::scratch::session_dir(&scene));
                match generate_in(&target, &prompt, size.as_deref(), &save_dir).await {
                    Ok(img) => {
                        let revised = img
                            .revised_prompt
                            .map(|p| format!("\n端点改写后的描述：{p}"))
                            .unwrap_or_default();
                        Ok(super::artifact::output_with_artifact(
                            format!(
                                "已生成并保存：{}\n大小 {} 字节，模型 {}（provider {}）{revised}",
                                img.path.display(),
                                img.bytes,
                                target.model,
                                target.provider,
                            ),
                            &img.path.display().to_string(),
                        ))
                    }
                    Err(e) => Err(match e {
                        ImageGenError::BadArgs(m) => ToolExecutionError::invalid_args(m),
                        ImageGenError::Failed(m) => ToolExecutionError::other(m),
                    }),
                }
            })
        },
    )
}

/// `edit_image` 工具的薄壳：解析参数 → 锚定输入图 → 调 [`edit_in`]。
///
/// 输出是**新文件**（不覆盖原图），跟 `generate_image` 走同一条产物声明通道，
/// 工具行预览 / 右栏预览都不用改。
pub fn edit_tool(target: ImageGenTarget, workdir: Option<PathBuf>, scene: String) -> DynamicTool {
    DynamicTool::new(
        ToolName::new("edit_image").expect("工具名非空"),
        crate::assistant::prompts::DESC_EDIT_IMAGE,
        json!({
            "type": "object",
            "properties": {
                "image": { "type": "string", "description": "要修改的图片路径：工作目录里的相对路径，或 generate_image 返回的绝对路径（只认工作目录 / 本次会话目录里的图）" },
                "prompt": { "type": "string", "description": "改图指令，写具体：改哪里、改成什么样、哪些必须保留。图是唯一输入，对话上下文不会自动带过去" },
                "size": { "type": "string", "description": "选填输出尺寸，如 1024x1024。端点不认就去掉再试一次" }
            },
            "required": ["image", "prompt"]
        }),
        move |args: Value| {
            let target = target.clone();
            let workdir = workdir.clone();
            let scene = scene.clone();
            Box::pin(async move {
                let image_arg = args.get("image").and_then(|v| v.as_str()).unwrap_or("");
                let prompt = args.get("prompt").and_then(|v| v.as_str()).unwrap_or("");
                let size = args.get("size").and_then(|v| v.as_str()).map(str::to_owned);
                // 有工作目录存工作目录（跟生图一致，agent 的文件工具够得着）。
                let save_dir = workdir
                    .clone()
                    .unwrap_or_else(|| crate::scratch::session_dir(&scene));
                let source = match resolve_edit_source(workdir.as_deref(), &save_dir, image_arg) {
                    Ok(p) => p,
                    Err(ImageGenError::BadArgs(m)) => return Err(ToolExecutionError::invalid_args(m)),
                    Err(ImageGenError::Failed(m)) => return Err(ToolExecutionError::other(m)),
                };
                match edit_in(&target, prompt, &source, size.as_deref(), &save_dir).await {
                    Ok(img) => Ok(super::artifact::output_with_artifact(
                        format!(
                            "已改图并保存：{}\n原图 {}，大小 {} 字节，模型 {}（provider {}）",
                            img.path.display(),
                            source.display(),
                            img.bytes,
                            target.model,
                            target.provider,
                        ),
                        &img.path.display().to_string(),
                    )),
                    Err(e) => Err(match e {
                        ImageGenError::BadArgs(m) => ToolExecutionError::invalid_args(m),
                        ImageGenError::Failed(m) => ToolExecutionError::other(m),
                    }),
                }
            })
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ImageGenSettings;

    fn settings(seg: ImageGenSettings) -> AssistantSettings {
        AssistantSettings {
            image_gen: seg,
            ..Default::default()
        }
    }

    fn seg() -> ImageGenSettings {
        ImageGenSettings::default()
    }

    #[test]
    fn pick_target_from_own_key_and_host() {
        // 2026-11-16 拍板：不复用对话 provider 的配置 —— key / host 只认段内自填。
        let mut s = seg();
        s.models = vec!["agnes-image-2.5-flash".to_owned()];
        s.api_key = Some("sk-i".to_owned());
        s.host = Some("https://apihub.agnes-ai.com/v1".to_owned());
        let t = pick_target(&settings(s)).expect("独立 key + host 配齐 ⇒ 有目标");
        assert_eq!(t.provider, "image_gen");
        assert_eq!(t.model, "agnes-image-2.5-flash");
        assert_eq!(t.host, "https://apihub.agnes-ai.com/v1");
        assert_eq!(t.api_key, "sk-i");
    }

    #[test]
    fn pick_target_none_when_unconfigured_or_incomplete() {
        // 没配（models 空）⇒ None
        assert_eq!(pick_target(&settings(seg())), None);

        // 勾了模型但 key / host 缺 ⇒ None
        let mut s = seg();
        s.models = vec!["m".to_owned()];
        assert_eq!(pick_target(&settings(s)), None);
    }

    #[test]
    fn pick_target_none_when_disabled() {
        // 开关关着 ⇒ 工具不注册（配置原样保留，开了就回来）。
        let mut s = seg();
        s.models = vec!["m".to_owned()];
        s.api_key = Some("sk-i".to_owned());
        s.host = Some("https://img.example.com/v1".to_owned());
        s.enabled = false;
        assert_eq!(pick_target(&settings(s)), None);
    }

    #[test]
    fn pick_target_verified_first() {
        let mut s = seg();
        s.models = vec!["agnes-image-2.5-flash".to_owned()];
        s.verified_models = vec!["agnes-image-2.0-flash".to_owned()];
        s.api_key = Some("sk-i".to_owned());
        s.host = Some("https://img.example.com/v1".to_owned());
        assert_eq!(pick_target(&settings(s)).unwrap().model, "agnes-image-2.0-flash");
    }

    /// 响应解析对两种形态都要认 —— 这条是解析逻辑的直接合同（网络部分单测不了，
    /// 由 Agnes 实测兜）。
    #[test]
    fn sniff_ext_recognizes_common_magic_bytes() {
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A];
        png.extend_from_slice(&[0u8; 8]);
        assert_eq!(sniff_ext(&png), "png");
        assert_eq!(sniff_ext(&[0xFF, 0xD8, 0xFF, 0xE0]), "jpg");
        assert_eq!(sniff_ext(b"GIF89a"), "gif");
        let mut webp = b"RIFF".to_vec();
        webp.extend_from_slice(&[0u8; 4]);
        webp.extend_from_slice(b"WEBP");
        assert_eq!(sniff_ext(&webp), "webp");
        assert_eq!(sniff_ext(b"\x00\x00\x00\x00"), "png", "认不出 ⇒ 默认 png");
    }

    #[test]
    fn file_name_shape() {
        let n = image_file_name("png");
        assert!(n.starts_with("image-") && n.ends_with(".png"), "{n}");
        let body = n.trim_start_matches("image-").trim_end_matches(".png");
        assert_eq!(body.len(), 15, "YYYYmmdd-HHMMSS ⇒ 15 位，实际 {body}");
    }

    #[test]
    fn edit_source_stays_inside_workdir() {
        let root = std::env::temp_dir().join(format!(
            "projecty-edit-source-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).expect("测试目录建得起来");
        let scratch = root.join("scratch");
        let got = resolve_edit_source(Some(&root), &scratch, "sub/pic.png").unwrap();
        assert_eq!(got, crate::files::normalize(&root.join("sub/pic.png")));
        assert!(matches!(
            resolve_edit_source(Some(&root), &scratch, "../outside.png"),
            Err(ImageGenError::BadArgs(_))
        ));
        assert!(matches!(
            resolve_edit_source(Some(&root), &scratch, "/etc/passwd"),
            Err(ImageGenError::BadArgs(_))
        ));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sniff_mime_follows_magic_bytes() {
        assert_eq!(sniff_mime(&[0x89, b'P', b'N', b'G']), "image/png");
        assert_eq!(sniff_mime(&[0xFF, 0xD8, 0xFF, 0xE0]), "image/jpeg");
        assert_eq!(sniff_mime(b"GIF89a"), "image/gif");
        let mut webp = b"RIFF".to_vec();
        webp.extend_from_slice(&[0u8; 4]);
        webp.extend_from_slice(b"WEBP");
        assert_eq!(sniff_mime(&webp), "image/webp");
    }

    #[tokio::test]
    async fn edit_in_rejects_non_openai_protocol_before_touching_file() {
        let target = ImageGenTarget {
            provider: "dashscope".to_owned(),
            protocol: GenProtocol::Dashscope,
            host: "https://dashscope.aliyuncs.com".to_owned(),
            api_key: "k".to_owned(),
            model: "wanx".to_owned(),
        };
        let err = edit_in(
            &target,
            "改成夜间",
            Path::new("/definitely/not/here.png"),
            None,
            Path::new("/tmp"),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ImageGenError::Failed(m) if m.contains("改图只支持")));
    }

    #[test]
    fn image_field_names_cover_both_conventions() {
        assert_eq!(EDIT_IMAGE_FIELDS, ["image", "image[]"]);
    }
}
