//! 内置助手的**生视频**（`generate_video` / `check_video` 工具）—— 异步任务制。
//!
//! 端点口径（2026-11-16 实测 Agnes Video 2.5 Flash + 官方文档，OpenAI Videos 兼容）：
//!   * 提交：`POST {host}/videos`，body `{model, prompt, mode, seconds?, size?, aspect_ratio?}`。
//!     `mode` **必填**（`text` / `keyframe` / `reference`；缺了 400 "mode is required"），
//!     工具固定 `text`（纯文生视频；首尾帧 / 参考素材要公网 URL，会话里的本地文件递不过去）。
//!     `seconds` 是**字符串** `"4"`–`"12"`（默认 "5"）。队列满返回 **503 `video_queue_full`**
//!     —— 可重试，工具自动退避重试两次。
//!   * 查询：两条路都活着（实测）—— 文档推荐的 `GET {origin}/agnesapi?video_id=…&model_name=…`
//!     （`origin` = host 剥掉 `/v1` 版本段；全模式可用）和 OpenAI 形态 `GET {host}/videos/{id}`。
//!     先打前者，没有 `status` 字段再试后者。轮询到 `status` 变 `completed` / `failed`。
//!   * 完成：响应**顶层** `url` 字段给 mp4 地址（`progress` 到 100），下载落盘。
//!
//! 跟生图（`image_gen.rs`）同一个架构：配置在全局段 `[assistant.video_gen]`
//! （形状与 `[assistant.image_gen]` 完全一致），模型继续当大脑，生视频是它手里的工具。
//! `models` 空 = 两个工具都不注册。

use rig::tool::{DynamicTool, ToolExecutionError, ToolOutput};
use rig::message::ToolName;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::config::{AssistantSettings, GenProtocol};

/// 生视频目标与生图目标同构（协议族 / host / key / 模型）。
pub type VideoGenTarget = super::image_gen::ImageGenTarget;

/// 轮询节奏：一次生成 4–12 秒的视频通常 30 秒–3 分钟出片（官方建议 1–2 秒一查）。
/// 3 秒一查、上限 6 分钟 —— 超了把 `video_id` 交还给模型，让它稍后 `check_video`。
const POLL_INTERVAL: Duration = Duration::from_secs(3);
const POLL_MAX: Duration = Duration::from_secs(360);
/// 队列满（503 `video_queue_full`）的退避重试：两次、间隔 10 秒。
const SUBMIT_RETRIES: usize = 2;
const SUBMIT_BACKOFF: Duration = Duration::from_secs(10);

/// 从配置里挑一个生视频目标。解析与生图完全一致（收敛在
/// `config::GenerativeEndpointSettings::resolve_endpoint`），只读 `[assistant.video_gen]` 段。
pub fn pick_target(s: &AssistantSettings) -> Option<VideoGenTarget> {
    let (provider, api_key, host) = s.video_gen.resolve_endpoint("video_gen")?;
    let model = s
        .video_gen
        .verified_models
        .first()
        .or_else(|| s.video_gen.models.first())?
        .clone();
    Some(VideoGenTarget {
        provider,
        protocol: s.video_gen.protocol,
        host,
        api_key,
        model,
    })
}

/// 错误分两类，跟 `image_gen::ImageGenError` 同一个映射口径。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoGenError {
    /// 参数不对（prompt 空、seconds 越界等）—— 模型该改参数。
    BadArgs(String),
    /// 端点 / 网络 / 响应不认识 —— 参数可能没错但事情没成。
    Failed(String),
}

/// 一次轮询的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollStatus {
    /// 生成完：顶层 `url` 是 mp4 地址。
    Completed(String),
    /// 任务失败：带着端点给的错误说明。
    Failed(String),
    /// 还在跑：`status` 原文 + `progress`（0–100，端点不给就 None）。
    Pending { status: String, progress: Option<u64> },
}

/// 一次成功提交拿到的东西：任务 ID（查询要用）+ 端点顺手回的初始状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Submitted {
    pub video_id: String,
}

/// `host`（形如 `https://apihub.agnes-ai.com/v1`）剥出版本段拿 origin
/// （`https://apihub.agnes-ai.com`）—— Agnes 的查询端点 `/agnesapi` 挂在 origin 根下，
/// 不在 `/v1` 下（2026-11-16 实测）。
pub fn origin_of(host: &str) -> &str {
    let h = host.trim_end_matches('/');
    h.strip_suffix("/v1").unwrap_or(h)
}

/// 提交一个文生视频任务。队列满（openai 族 Agnes 实测的暂态）自动退避重试
/// [`SUBMIT_RETRIES`] 次；其余协议族一次提交、错误原样带回。
pub async fn submit(
    target: &VideoGenTarget,
    prompt: &str,
    seconds: Option<&str>,
    size: Option<&str>,
    aspect_ratio: Option<&str>,
) -> Result<Submitted, VideoGenError> {
    let prompt = prompt.trim();
    if prompt.is_empty() {
        return Err(VideoGenError::BadArgs("prompt 不能为空。".to_owned()));
    }
    // seconds：端点收字符串 "4"–"12"。模型爱给数字，两种都收，越界直接拦
    //（让它自己改，别烧一次排队名额）。
    let seconds: Option<String> = match seconds {
        None | Some("") => None,
        Some(s) => {
            let n: u64 = s
                .trim()
                .parse()
                .map_err(|_| VideoGenError::BadArgs(format!("seconds 要是 4–12 的整数秒，收到「{s}」")))?;
            if !(4..=12).contains(&n) {
                return Err(VideoGenError::BadArgs(format!(
                    "seconds 要在 4–12 之间，收到 {n}"
                )));
            }
            Some(n.to_string())
        }
    };
    match target.protocol {
        GenProtocol::Openai => {
            openai_submit(target, prompt, seconds.as_deref(), size, aspect_ratio).await
        }
        GenProtocol::Dashscope => dashscope_submit(target, prompt, seconds.as_deref(), size).await,
        GenProtocol::Minimax => minimax_submit(target, prompt, seconds.as_deref(), size).await,
        GenProtocol::Siliconflow => siliconflow_submit(target, prompt, seconds.as_deref(), size).await,
        GenProtocol::Ark => {
            ark_submit(target, prompt, seconds.as_deref(), size, aspect_ratio).await
        }
    }
}

/// 状态字段归一：`task_status` / `status` 两套名、大小写各家不齐（`SUCCEEDED` /
/// `succeeded` / `Success` / `Succeed`）—— 全转大写再比。
fn status_of(v: &Value) -> String {
    v.get("task_status")
        .or_else(|| v.get("status"))
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .trim()
        .to_ascii_uppercase()
}

/// 任务失败时从响应里捞出原因（各家字段不齐：`error.message` / `output.message` /
/// `message` / `reason` 都翻一遍）。
fn why_of(v: &Value) -> &str {
    ["/error/message", "/output/message", "/message", "/reason"]
        .iter()
        .find_map(|p| {
            v.pointer(p)
                .and_then(|m| m.as_str())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("端点没给原因")
}

/// 任务 ID 字段宽容收集：`video_id` / `id` / `task_id` / `requestId`。
fn task_id_of(v: &Value) -> Option<String> {
    ["video_id", "id", "task_id", "requestId"]
        .iter()
        .find_map(|k| {
            v.get(*k)
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| {
            v.pointer("/output/task_id")
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
}

/// **OpenAI 形态**（openai 协议族）：`POST {host}/videos`，Agnes / Sora / 兼容代理
/// 都走这族。
async fn openai_submit(
    target: &VideoGenTarget,
    prompt: &str,
    seconds: Option<&str>,
    size: Option<&str>,
    aspect_ratio: Option<&str>,
) -> Result<Submitted, VideoGenError> {
    let url = format!("{}/videos", target.host.trim_end_matches('/'));
    let client = reqwest::Client::new();
    let mut body = json!({
        "model": target.model,
        "prompt": prompt,
        "mode": "text",
    });
    if let Some(s) = seconds {
        body["seconds"] = json!(s);
    }
    if let Some(s) = size.map(str::trim).filter(|s| !s.is_empty()) {
        body["size"] = json!(s);
    }
    if let Some(a) = aspect_ratio.map(str::trim).filter(|a| !a.is_empty()) {
        body["aspect_ratio"] = json!(a);
    }

    for attempt in 0..=SUBMIT_RETRIES {
        if attempt > 0 {
            tokio::time::sleep(SUBMIT_BACKOFF).await;
        }
        let res = client
            .post(&url)
            .timeout(Duration::from_secs(60))
            .header("authorization", format!("Bearer {}", target.api_key))
            .json(&body)
            .send()
            .await
            .map_err(|e| VideoGenError::Failed(format!("连不上 {url}：{e}")))?;
        let code = res.status();
        let v: Value = res.json().await.unwrap_or(Value::Null);
        if code == reqwest::StatusCode::SERVICE_UNAVAILABLE {
            // 队列满是暂态：退避重试；重试耗尽把话说明白，让模型稍后再试。
            let why = v
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("video queue is full");
            if attempt < SUBMIT_RETRIES {
                continue;
            }
            return Err(VideoGenError::Failed(format!(
                "视频队列满了（{why}），重试 {SUBMIT_RETRIES} 次仍满 —— 稍等一两分钟再调一次"
            )));
        }
        if !code.is_success() {
            // 400 类是参数错（mode/size/seconds 校验都在提交时做）：把端点的话带回去。
            let why = v
                .get("message")
                .and_then(|m| m.as_str())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("HTTP {}", code.as_u16()));
            let err = if code == reqwest::StatusCode::BAD_REQUEST {
                VideoGenError::BadArgs(format!("端点拒绝（{why}）——检查 prompt / seconds / size"))
            } else {
                VideoGenError::Failed(format!("HTTP {} · {url} · {why}", code.as_u16()))
            };
            return Err(err);
        }
        // 任务 ID：官方文档说 id 和 task_id 都是任务 ID，video_id 用于查询 —— 多处都兜。
        let id = task_id_of(&v).ok_or_else(|| {
            VideoGenError::Failed(format!(
                "{url} 的响应里没有 video_id / id / task_id，返回格式不认识"
            ))
        })?;
        return Ok(Submitted { video_id: id });
    }
    unreachable!("重试循环必然 return")
}

/// **阿里百炼（DashScope）异步任务族**：万相文生视频。host 填站点根。
async fn dashscope_submit(
    target: &VideoGenTarget,
    prompt: &str,
    seconds: Option<&str>,
    size: Option<&str>,
) -> Result<Submitted, VideoGenError> {
    let host = target.host.trim_end_matches('/');
    // 万相视频端点：/api/v1/services/aigc/video-synthesis/video-synthesis
    // （与图同款「services/aigc/<能力>/<能力>」命名）。size 用 `*` 分隔。
    let url = format!("{host}/api/v1/services/aigc/video-synthesis/video-synthesis");
    let mut params = json!({});
    if let Some(s) = size.map(str::trim).filter(|s| !s.is_empty()) {
        params["size"] = json!(s.replace('x', "*"));
    }
    if let Some(s) = seconds {
        params["duration"] = json!(s.parse::<u64>().unwrap_or(5));
    }
    let res = reqwest::Client::new()
        .post(&url)
        .timeout(Duration::from_secs(60))
        .header("authorization", format!("Bearer {}", target.api_key))
        .header("X-DashScope-Async", "enable")
        .json(&json!({
            "model": target.model,
            "input": { "prompt": prompt },
            "parameters": params
        }))
        .send()
        .await
        .map_err(|e| VideoGenError::Failed(format!("连不上 {url}：{e}")))?;
    let code = res.status();
    let v: Value = res.json().await.unwrap_or(Value::Null);
    if !code.is_success() {
        let err = format!("HTTP {} · {url} · {}", code.as_u16(), why_of(&v));
        return Err(if code == reqwest::StatusCode::BAD_REQUEST {
            VideoGenError::BadArgs(err)
        } else {
            VideoGenError::Failed(err)
        });
    }
    let id = task_id_of(&v).ok_or_else(|| {
        VideoGenError::Failed(format!("{url} 的响应里没有 task_id，返回格式不认识"))
    })?;
    Ok(Submitted { video_id: id })
}

/// **MiniMax 海螺**：`POST {host}/v1/video_generation`（host 填站点根，
/// 如 `https://api.minimax.io`）。
async fn minimax_submit(
    target: &VideoGenTarget,
    prompt: &str,
    seconds: Option<&str>,
    size: Option<&str>,
) -> Result<Submitted, VideoGenError> {
    let url = format!("{}/v1/video_generation", target.host.trim_end_matches('/'));
    let mut body = json!({ "model": target.model, "prompt": prompt });
    if let Some(s) = seconds {
        body["duration"] = json!(s.parse::<u64>().unwrap_or(6));
    }
    if let Some(s) = size.map(str::trim).filter(|s| !s.is_empty()) {
        body["resolution"] = json!(s);
    }
    let res = reqwest::Client::new()
        .post(&url)
        .timeout(Duration::from_secs(60))
        .header("authorization", format!("Bearer {}", target.api_key))
        .json(&body)
        .send()
        .await
        .map_err(|e| VideoGenError::Failed(format!("连不上 {url}：{e}")))?;
    let code = res.status();
    let v: Value = res.json().await.unwrap_or(Value::Null);
    if !code.is_success() {
        let err = format!("HTTP {} · {url} · {}", code.as_u16(), why_of(&v));
        return Err(if code == reqwest::StatusCode::BAD_REQUEST {
            VideoGenError::BadArgs(err)
        } else {
            VideoGenError::Failed(err)
        });
    }
    let id = task_id_of(&v).ok_or_else(|| {
        VideoGenError::Failed(format!("{url} 的响应里没有 task_id，返回格式不认识"))
    })?;
    Ok(Submitted { video_id: id })
}

/// **硅基流动**：`POST {host}/video/submit`（host 带 `/v1` 版本段，与 openai 族
/// 同一口径；如 `https://api.siliconflow.cn/v1`）。
async fn siliconflow_submit(
    target: &VideoGenTarget,
    prompt: &str,
    seconds: Option<&str>,
    size: Option<&str>,
) -> Result<Submitted, VideoGenError> {
    let url = format!("{}/video/submit", target.host.trim_end_matches('/'));
    let mut body = json!({ "model": target.model, "prompt": prompt });
    if let Some(s) = size.map(str::trim).filter(|s| !s.is_empty()) {
        body["image_size"] = json!(s);
    }
    let _ = seconds; // 硅基流动时长由模型定，不收 seconds
    let res = reqwest::Client::new()
        .post(&url)
        .timeout(Duration::from_secs(60))
        .header("authorization", format!("Bearer {}", target.api_key))
        .json(&body)
        .send()
        .await
        .map_err(|e| VideoGenError::Failed(format!("连不上 {url}：{e}")))?;
    let code = res.status();
    let v: Value = res.json().await.unwrap_or(Value::Null);
    if !code.is_success() {
        let err = format!("HTTP {} · {url} · {}", code.as_u16(), why_of(&v));
        return Err(if code == reqwest::StatusCode::BAD_REQUEST {
            VideoGenError::BadArgs(err)
        } else {
            VideoGenError::Failed(err)
        });
    }
    let id = task_id_of(&v).ok_or_else(|| {
        VideoGenError::Failed(format!("{url} 的响应里没有 requestId，返回格式不认识"))
    })?;
    Ok(Submitted { video_id: id })
}

/// **火山方舟（Ark，豆包 Seedance / 即梦系）**：`POST {host}/contents/generations/tasks`
/// （host 带 `/api/v3` 版本段，如 `https://ark.cn-beijing.volces.com/api/v3`）。
/// body 的提示词放在 `content` 数组里（`[{type:"text",text:…}]`），时长 / 分辨率 /
/// 画幅是顶层 `duration` / `resolution` / `ratio`。生图 Seedream 不走这族 ——
/// Ark 的 `/images/generations` 是 OpenAI 兼容的，选 `openai` 协议即可。
async fn ark_submit(
    target: &VideoGenTarget,
    prompt: &str,
    seconds: Option<&str>,
    size: Option<&str>,
    aspect_ratio: Option<&str>,
) -> Result<Submitted, VideoGenError> {
    let url = format!(
        "{}/contents/generations/tasks",
        target.host.trim_end_matches('/')
    );
    let mut body = json!({
        "model": target.model,
        "content": [{ "type": "text", "text": prompt }],
    });
    if let Some(s) = seconds.and_then(|s| s.parse::<u64>().ok()) {
        body["duration"] = json!(s);
    }
    if let Some(s) = size.map(str::trim).filter(|s| !s.is_empty()) {
        // Seedance 分辨率档是小写（`720p` / `1080p`），统一转小写。
        body["resolution"] = json!(s.to_ascii_lowercase());
    }
    if let Some(a) = aspect_ratio.map(str::trim).filter(|a| !a.is_empty()) {
        body["ratio"] = json!(a);
    }
    let res = reqwest::Client::new()
        .post(&url)
        .timeout(Duration::from_secs(60))
        .header("authorization", format!("Bearer {}", target.api_key))
        .json(&body)
        .send()
        .await
        .map_err(|e| VideoGenError::Failed(format!("连不上 {url}：{e}")))?;
    let code = res.status();
    let v: Value = res.json().await.unwrap_or(Value::Null);
    if !code.is_success() {
        let err = format!("HTTP {} · {url} · {}", code.as_u16(), why_of(&v));
        return Err(if code == reqwest::StatusCode::BAD_REQUEST {
            VideoGenError::BadArgs(err)
        } else {
            VideoGenError::Failed(err)
        });
    }
    let id = task_id_of(&v).ok_or_else(|| {
        VideoGenError::Failed(format!("{url} 的响应里没有 id，返回格式不认识"))
    })?;
    Ok(Submitted { video_id: id })
}

/// 查一次任务状态。按协议族分发：
/// * `openai`：先打 Agnes 的 `/agnesapi`（文档推荐、全模式可用），响应里
///   没有 `status` 再回落 OpenAI 形态 `GET {host}/videos/{id}`；
/// * `dashscope`：`GET {host}/api/v1/tasks/{task_id}`（状态大写）；
/// * `minimax`：`GET {host}/v1/query/video_generation?task_id=…`，v1 任务
///   成功时可能只回 `file_id` —— 再打 `/v1/files/retrieve` 换下载地址；
/// * `siliconflow`：`POST {host}/video/status`（body `{requestId}`）；
/// * `ark`：`GET {host}/contents/generations/tasks/{id}`（状态小写，结果
///   `content.video_url`）。
pub async fn poll_once(
    target: &VideoGenTarget,
    video_id: &str,
) -> Result<PollStatus, VideoGenError> {
    match target.protocol {
        GenProtocol::Openai => openai_poll(target, video_id).await,
        GenProtocol::Dashscope => dashscope_poll(target, video_id).await,
        GenProtocol::Minimax => minimax_poll(target, video_id).await,
        GenProtocol::Siliconflow => siliconflow_poll(target, video_id).await,
        GenProtocol::Ark => ark_poll(target, video_id).await,
    }
}

/// openai 协议族轮询（含 Agnes 自有查询接口的内置回落）。
async fn openai_poll(
    target: &VideoGenTarget,
    video_id: &str,
) -> Result<PollStatus, VideoGenError> {
    let client = reqwest::Client::new();
    let auth = format!("Bearer {}", target.api_key);
    let urls = [
        format!(
            "{}/agnesapi?video_id={video_id}&model_name={}",
            origin_of(&target.host),
            target.model
        ),
        format!("{}/videos/{video_id}", target.host.trim_end_matches('/')),
    ];
    let mut last_err: Option<String> = None;
    for url in &urls {
        let res = match client
            .get(url)
            .timeout(Duration::from_secs(20))
            .header("authorization", &auth)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                last_err = Some(format!("连不上 {url}：{e}"));
                continue;
            }
        };
        let v: Value = match res.json().await {
            Ok(v) => v,
            Err(e) => {
                last_err = Some(format!("{url} 返回的不是 JSON：{e}"));
                continue;
            }
        };
        let Some(status) = v.get("status").and_then(|s| s.as_str()) else {
            last_err = Some(format!("{url} 的响应里没有 status 字段"));
            continue;
        };
        return Ok(match status {
            "completed" => {
                let u = v
                    .get("url")
                    .and_then(|u| u.as_str())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        VideoGenError::Failed("任务 completed 但响应里没有 url 字段".to_owned())
                    })?;
                PollStatus::Completed(u.to_owned())
            }
            "failed" => PollStatus::Failed(why_of(&v).to_owned()),
            s => PollStatus::Pending {
                status: s.to_owned(),
                progress: v.get("progress").and_then(|p| p.as_u64()),
            },
        });
    }
    Err(VideoGenError::Failed(
        last_err.unwrap_or_else(|| "两种查询形态都不认识这个端点".to_owned()),
    ))
}

/// 从 dashscope 响应里翻生成结果 URL：`output.video_url` / `output.results[].url`
/// / `output.task_results[].url` / `results[].url`。
fn dashscope_result_url(v: &Value) -> Option<String> {
    if let Some(u) = v.pointer("/output/video_url").and_then(|u| u.as_str()) {
        return Some(u.to_owned());
    }
    ["output.results", "output.task_results", "results"]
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
}

/// dashscope / minimax / siliconflow 三个任务制协议的轮询共用骨架：各自一个
/// 查询请求，响应归一成 [`PollStatus`]。`query` 返回 `(状态原文, 响应体)`。
async fn poll_job<F, Fut>(query: F) -> Result<PollStatus, VideoGenError>
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = Result<Value, String>>,
{
    let v = query().await.map_err(VideoGenError::Failed)?;
    let st = status_of(&v);
    match st.as_str() {
        "SUCCEEDED" | "SUCCESS" | "SUCCEED" | "COMPLETED" => {
            let url = dashscope_result_url(&v)
                .or_else(|| {
                    v.get("video_url")
                        .and_then(|u| u.as_str())
                        .filter(|u| !u.is_empty())
                        .map(str::to_owned)
                })
                .or_else(|| {
                    v.pointer("/results/url")
                        .or_else(|| v.pointer("/results/videos/0/url"))
                        .or_else(|| v.pointer("/content/url"))
                        .or_else(|| v.pointer("/content/video_url"))
                        .and_then(|u| u.as_str())
                        .filter(|u| !u.is_empty())
                        .map(str::to_owned)
                })
                .ok_or_else(|| {
                    VideoGenError::Failed(format!(
                        "任务成功但响应里找不到结果 URL（status={st}），返回格式不认识"
                    ))
                })?;
            Ok(PollStatus::Completed(url))
        }
        "FAILED" | "FAIL" | "CANCELED" | "CANCELLED" | "EXPIRED" => {
            Ok(PollStatus::Failed(why_of(&v).to_owned()))
        }
        s => Ok(PollStatus::Pending {
            status: s.to_owned(),
            progress: v.get("progress").and_then(|p| p.as_u64()),
        }),
    }
}

/// dashscope 轮询：`GET {host}/api/v1/tasks/{task_id}`。
async fn dashscope_poll(
    target: &VideoGenTarget,
    video_id: &str,
) -> Result<PollStatus, VideoGenError> {
    let url = format!(
        "{}/api/v1/tasks/{video_id}",
        target.host.trim_end_matches('/')
    );
    poll_job(|| async {
        reqwest::Client::new()
            .get(&url)
            .timeout(Duration::from_secs(20))
            .header("authorization", format!("Bearer {}", target.api_key))
            .send()
            .await
            .map_err(|e| format!("连不上 {url}：{e}"))?
            .json::<Value>()
            .await
            .map_err(|e| format!("{url} 返回的不是 JSON：{e}"))
    })
    .await
}

/// minimax 轮询：`GET {host}/v1/query/video_generation?task_id=…`。v1 成功任务
/// 可能只给 `file_id` —— 再打 `/v1/files/retrieve?file_id=…` 换 `file.download_url`。
async fn minimax_poll(
    target: &VideoGenTarget,
    video_id: &str,
) -> Result<PollStatus, VideoGenError> {
    let host = target.host.trim_end_matches('/');
    let url = format!("{host}/v1/query/video_generation?task_id={video_id}");
    let v = reqwest::Client::new()
        .get(&url)
        .timeout(Duration::from_secs(20))
        .header("authorization", format!("Bearer {}", target.api_key))
        .send()
        .await
        .map_err(|e| VideoGenError::Failed(format!("连不上 {url}：{e}")))?
        .json::<Value>()
        .await
        .map_err(|e| VideoGenError::Failed(format!("{url} 返回的不是 JSON：{e}")))?;
    match status_of(&v).as_str() {
        "SUCCEEDED" | "SUCCESS" | "SUCCEED" | "COMPLETED" => {
            // v1 成功任务常常只回 file_id，没有直链 —— 检索文件换下载地址。
            let dl = v
                .pointer("/content/url")
                .or_else(|| v.get("video_url"))
                .and_then(|u| u.as_str())
                .filter(|u| !u.is_empty())
                .map(str::to_owned);
            if let Some(u) = dl {
                return Ok(PollStatus::Completed(u));
            }
            let fid = v.pointer("/file_id").and_then(|f| f.as_str()).unwrap_or("");
            if fid.is_empty() {
                return Err(VideoGenError::Failed(
                    "海螺任务成功但响应里没有 video_url / file_id，返回格式不认识".to_owned(),
                ));
            }
            let furl = format!("{host}/v1/files/retrieve?file_id={fid}");
            let fv: Value = reqwest::Client::new()
                .get(&furl)
                .timeout(Duration::from_secs(20))
                .header("authorization", format!("Bearer {}", target.api_key))
                .send()
                .await
                .map_err(|e| VideoGenError::Failed(format!("连不上 {furl}：{e}")))?
                .json::<Value>()
                .await
                .map_err(|e| VideoGenError::Failed(format!("{furl} 返回的不是 JSON：{e}")))?;
            let u = fv
                .pointer("/file/download_url")
                .and_then(|u| u.as_str())
                .filter(|u| !u.is_empty())
                .ok_or_else(|| {
                    VideoGenError::Failed(format!("文件 {fid} 检索不到 download_url，返回格式不认识"))
                })?;
            Ok(PollStatus::Completed(u.to_owned()))
        }
        "FAILED" | "FAIL" | "CANCELED" | "CANCELLED" => Ok(PollStatus::Failed(why_of(&v).to_owned())),
        s => Ok(PollStatus::Pending {
            status: s.to_owned(),
            progress: v.get("progress").and_then(|p| p.as_u64()),
        }),
    }
}

/// siliconflow 轮询：`POST {host}/video/status`（body `{requestId}`）。
async fn siliconflow_poll(
    target: &VideoGenTarget,
    video_id: &str,
) -> Result<PollStatus, VideoGenError> {
    let url = format!("{}/video/status", target.host.trim_end_matches('/'));
    poll_job(|| async {
        reqwest::Client::new()
            .post(&url)
            .timeout(Duration::from_secs(20))
            .header("authorization", format!("Bearer {}", target.api_key))
            .json(&json!({ "requestId": video_id }))
            .send()
            .await
            .map_err(|e| format!("连不上 {url}：{e}"))?
            .json::<Value>()
            .await
            .map_err(|e| format!("{url} 返回的不是 JSON：{e}"))
    })
    .await
}

/// 火山方舟轮询：`GET {host}/contents/generations/tasks/{id}`。状态小写
/// （`queued` / `running` / `succeeded` / `failed` / `expired`），
/// [`status_of`] 统一转大写；结果在 `content.video_url`。
async fn ark_poll(
    target: &VideoGenTarget,
    video_id: &str,
) -> Result<PollStatus, VideoGenError> {
    let url = format!(
        "{}/contents/generations/tasks/{video_id}",
        target.host.trim_end_matches('/')
    );
    poll_job(|| async {
        reqwest::Client::new()
            .get(&url)
            .timeout(Duration::from_secs(20))
            .header("authorization", format!("Bearer {}", target.api_key))
            .send()
            .await
            .map_err(|e| format!("连不上 {url}：{e}"))?
            .json::<Value>()
            .await
            .map_err(|e| format!("{url} 返回的不是 JSON：{e}"))
    })
    .await
}

/// 下载生成好的 mp4 落盘（文件名 `video-<本地时间到秒>.mp4`）。地址是端点给的
/// 临时 URL，有过期时间 —— 拿到就下，不落盘缓存 URL。
async fn download(url: &str, save_dir: &Path) -> Result<PathBuf, VideoGenError> {
    let res = reqwest::Client::new()
        .get(url)
        .timeout(Duration::from_secs(120))
        .send()
        .await
        .map_err(|e| VideoGenError::Failed(format!("下载视频失败（{url}）：{e}")))?;
    if !res.status().is_success() {
        return Err(VideoGenError::Failed(format!(
            "下载视频失败：HTTP {} · {url}",
            res.status().as_u16()
        )));
    }
    let bytes = res
        .bytes()
        .await
        .map_err(|e| VideoGenError::Failed(format!("读视频数据失败：{e}")))?
        .to_vec();
    if bytes.len() < 1024 {
        return Err(VideoGenError::Failed(format!(
            "下载到的内容只有 {} 字节，不像视频（URL 可能已过期）：{url}",
            bytes.len()
        )));
    }
    let fname = format!("video-{}.mp4", chrono::Local::now().format("%Y%m%d-%H%M%S"));
    tokio::fs::create_dir_all(save_dir)
        .await
        .map_err(|e| VideoGenError::Failed(format!("建目录 {save_dir:?} 失败：{e}")))?;
    let path = save_dir.join(fname);
    tokio::fs::write(&path, &bytes)
        .await
        .map_err(|e| VideoGenError::Failed(format!("写文件失败：{e}")))?;
    Ok(path)
}

/// 提交任务并轮询到出片（或超时交还任务 ID）。
///
/// 返回 `(已落盘路径, 字节数, 实际轮询时长)`，或 `(video_id, 已等待秒数)` 表示
/// 超时 —— 超时**不是错误**：任务还在端点侧跑，模型可以稍后 `check_video`。
pub async fn generate_in(
    target: &VideoGenTarget,
    prompt: &str,
    seconds: Option<&str>,
    size: Option<&str>,
    aspect_ratio: Option<&str>,
    save_dir: &Path,
) -> Result<Result<(PathBuf, usize), (String, u64)>, VideoGenError> {
    let sub = submit(target, prompt, seconds, size, aspect_ratio).await?;
    let started = std::time::Instant::now();
    loop {
        tokio::time::sleep(POLL_INTERVAL).await;
        match poll_once(target, &sub.video_id).await? {
            PollStatus::Completed(url) => {
                let path = download(&url, save_dir).await?;
                let bytes = tokio::fs::metadata(&path)
                    .await
                    .map(|m| m.len() as usize)
                    .unwrap_or(0);
                return Ok(Ok((path, bytes)));
            }
            PollStatus::Failed(why) => {
                return Err(VideoGenError::Failed(format!(
                    "生成失败（video_id={}）：{why}",
                    sub.video_id
                )));
            }
            PollStatus::Pending { .. } => {
                if started.elapsed() > POLL_MAX {
                    return Ok(Err((
                        sub.video_id,
                        started.elapsed().as_secs(),
                    )));
                }
            }
        }
    }
}

/// `generate_video` 工具的薄壳：提交 + 轮询。超时返回**正常文本**（带 video_id），
/// 不是错误 —— 任务还在跑，模型知道该稍后 `check_video`。
pub fn gen_tool(target: VideoGenTarget, workdir: Option<PathBuf>, scene: String) -> DynamicTool {
    DynamicTool::new(
        ToolName::new("generate_video").expect("工具名非空"),
        crate::assistant::prompts::DESC_VIDEO_GEN,
        json!({
            "type": "object",
            "properties": {
                "prompt": { "type": "string", "description": "画面描述，写具体：主体、动作、运镜、氛围、声音。这是生视频模型唯一能看到的输入，对话上下文不会自动带过去" },
                "seconds": { "type": "integer", "description": "选填，视频时长 4–12 秒，默认 5" },
                "size": { "type": "string", "description": "选填，分辨率档位如 720P / 1080P / 2K；端点不认会报错带回来" },
                "aspect_ratio": { "type": "string", "description": "选填，画幅如 16:9（默认）/ 9:16" }
            },
            "required": ["prompt"]
        }),
        move |args: Value| {
            let target = target.clone();
            let workdir = workdir.clone();
            let scene = scene.clone();
            Box::pin(async move {
                let prompt = serde_json::from_value::<String>(
                    args.get("prompt").cloned().unwrap_or(Value::Null),
                )
                .map_err(|_| ToolExecutionError::invalid_args("prompt 必须是字符串"))?;
                let seconds = args.get("seconds").and_then(|v| {
                    v.as_str().map(str::to_owned).or_else(|| v.as_u64().map(|n| n.to_string()))
                });
                let size = args.get("size").and_then(|v| v.as_str()).map(str::to_owned);
                let ar = args
                    .get("aspect_ratio")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned);
                let save_dir = workdir.unwrap_or_else(|| crate::scratch::session_dir(&scene));
                match generate_in(
                    &target,
                    &prompt,
                    seconds.as_deref(),
                    size.as_deref(),
                    ar.as_deref(),
                    &save_dir,
                )
                .await
                {
                    Ok(Ok((path, bytes))) => Ok(super::artifact::output_with_artifact(
                        format!(
                            "已生成并保存：{}\n大小 {bytes} 字节，模型 {}（provider {}）",
                            path.display(),
                            target.model,
                            target.provider,
                        ),
                        &path.display().to_string(),
                    )),
                    Ok(Err((video_id, waited))) => Ok(ToolOutput::text(format!(
                        "任务已提交但 {waited} 秒还没出片（视频生成通常要一两分钟）。\
                         video_id={video_id} —— 不要现在重发任务，稍后用 check_video 查这个 id。"
                    ))),
                    Err(e) => Err(match e {
                        VideoGenError::BadArgs(m) => ToolExecutionError::invalid_args(m),
                        VideoGenError::Failed(m) => ToolExecutionError::other(m),
                    }),
                }
            })
        },
    )
}

/// `check_video` 工具的薄壳：查一次 `video_id` 的状态；completed 就下载落盘。
pub fn check_tool(target: VideoGenTarget, workdir: Option<PathBuf>, scene: String) -> DynamicTool {
    DynamicTool::new(
        ToolName::new("check_video").expect("工具名非空"),
        crate::assistant::prompts::DESC_VIDEO_CHECK,
        json!({
            "type": "object",
            "properties": {
                "video_id": { "type": "string", "description": "generate_video 超时返回的任务 ID" }
            },
            "required": ["video_id"]
        }),
        move |args: Value| {
            let target = target.clone();
            let workdir = workdir.clone();
            let scene = scene.clone();
            Box::pin(async move {
                let video_id = serde_json::from_value::<String>(
                    args.get("video_id").cloned().unwrap_or(Value::Null),
                )
                .map_err(|_| ToolExecutionError::invalid_args("video_id 必须是字符串"))?;
                let save_dir = workdir.unwrap_or_else(|| crate::scratch::session_dir(&scene));
                match poll_once(&target, video_id.trim()).await {
                    Ok(PollStatus::Completed(url)) => {
                        match download(&url, &save_dir).await {
                            Ok(path) => Ok(super::artifact::output_with_artifact(
                                format!(
                                    "视频已生成并保存：{}（模型 {}）",
                                    path.display(),
                                    target.model
                                ),
                                &path.display().to_string(),
                            )),
                            Err(e) => Ok(ToolOutput::text(format!(
                                "视频生成完了但下载失败：{}。原始地址：{url}",
                                match e {
                                    VideoGenError::Failed(m) => m,
                                    _ => "下载异常".to_owned(),
                                }
                            ))),
                        }
                    }
                    Ok(PollStatus::Failed(why)) => Ok(ToolOutput::text(format!(
                        "任务失败：{why}（video_id={video_id}）"
                    ))),
                    Ok(PollStatus::Pending { status, progress }) => Ok(ToolOutput::text(format!(
                        "还在生成中：status={status}{}（video_id={video_id}），稍后再查",
                        progress
                            .map(|p| format!(" progress={p}%"))
                            .unwrap_or_default()
                    ))),
                    Err(e) => Err(match e {
                        VideoGenError::BadArgs(m) => ToolExecutionError::invalid_args(m),
                        VideoGenError::Failed(m) => ToolExecutionError::other(m),
                    }),
                }
            })
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::VideoGenSettings;

    fn settings(seg: VideoGenSettings) -> AssistantSettings {
        AssistantSettings {
            video_gen: seg,
            ..Default::default()
        }
    }

    #[test]
    fn pick_target_reads_video_gen_segment() {
        let mut s = VideoGenSettings::default();
        s.models = vec!["agnes-video-2.5-flash".to_owned()];
        s.api_key = Some("sk-v".to_owned());
        s.host = Some("https://apihub.agnes-ai.com/v1".to_owned());
        let t = pick_target(&settings(s)).expect("video_gen 段配齐 ⇒ 有目标");
        assert_eq!(t.model, "agnes-video-2.5-flash");
        assert_eq!(t.host, "https://apihub.agnes-ai.com/v1");
        assert_eq!(t.api_key, "sk-v");

        // image_gen 段配了、video_gen 没配 ⇒ None（两段互不感知）。
        assert_eq!(pick_target(&settings(VideoGenSettings::default())), None);
    }

    #[test]
    fn pick_target_none_when_disabled() {
        let mut s = VideoGenSettings::default();
        s.models = vec!["m".to_owned()];
        s.api_key = Some("sk-v".to_owned());
        s.host = Some("https://v.example.com/v1".to_owned());
        s.enabled = false;
        assert_eq!(pick_target(&settings(s)), None);
    }

    #[test]
    fn pick_target_none_when_unconfigured() {
        assert_eq!(pick_target(&settings(VideoGenSettings::default())), None);
    }

    #[test]
    fn origin_of_strips_version_segment() {
        assert_eq!(origin_of("https://apihub.agnes-ai.com/v1"), "https://apihub.agnes-ai.com");
        assert_eq!(origin_of("https://apihub.agnes-ai.com/v1/"), "https://apihub.agnes-ai.com");
        assert_eq!(origin_of("https://api.example.com"), "https://api.example.com");
    }

    /// 轮询响应解析的合同：completed 带 url / failed 带原因 / pending 带进度。
    /// （网络单测不了，解析从 `poll_once` 的 match 里长出来，这里测纯函数不可行 ——
    /// 改为测 `submit` 的参数校验部分，那是纯逻辑。）
    #[test]
    fn seconds_validation() {
        // 直接构造 target 走 submit 的参数闸（不发包 —— submit 在发请求前先验参）。
        let t = VideoGenTarget {
            provider: "x".into(),
            protocol: GenProtocol::Openai,
            host: "https://h/v1".into(),
            api_key: "k".into(),
            model: "m".into(),
        };
        // 空秒数 = 默认，合法。
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let err = submit(&t, "", None, None, None).await.unwrap_err();
            assert!(matches!(err, VideoGenError::BadArgs(_)), "空 prompt ⇒ BadArgs");
            let err = submit(&t, "p", Some("13"), None, None).await.unwrap_err();
            assert!(matches!(err, VideoGenError::BadArgs(_)), "13 秒越界 ⇒ BadArgs");
            let err = submit(&t, "p", Some("3"), None, None).await.unwrap_err();
            assert!(matches!(err, VideoGenError::BadArgs(_)), "3 秒越界 ⇒ BadArgs");
            let err = submit(&t, "p", Some("abc"), None, None).await.unwrap_err();
            assert!(matches!(err, VideoGenError::BadArgs(_)), "非数字 ⇒ BadArgs");
        });
    }
}
