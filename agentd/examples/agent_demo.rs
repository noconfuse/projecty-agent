//! Projecty Agent —— 内置 agent 的最小验证。
//!
//! 目标：证明 Rig 能在 agentd 里跑通「prompt → tool_call → 执行 → 回填 → 最终回答」
//! 这条完整链路，**不依赖任何外部 CLI**（claude / goose / codebuddy …）。
//!
//! 跑法：
//!   OPENAI_API_KEY=sk-... cargo run -p projecty-agentd --example agent_demo
//!   # 或用自建网关：
//!   OPENAI_API_KEY=sk-... OPENAI_HOST=https://gw.internal OPENAI_BASE_PATH=/v1 \
//!     cargo run -p projecty-agentd --example agent_demo
//!
//! 模型默认 `gpt-5-codex`，用 `AGENT_DEMO_MODEL` 换。

use anyhow::Result;
use rig::agent::AgentBuilder;
use rig::providers::openai;
use rig::tool::PortableTool;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::env;
use std::path::PathBuf;

// ── 一个最普通的工具：列出某个目录里的文件 ─────────────────────────
//
// 真实场景下这就是「列出Projecty任务」「读一篇文档」……这里先拿文件系统当道具：
// 工具是**本地**的、**立即**的、**看得见摸得着**的，最适合验证 agent loop 真的在转。

#[derive(Deserialize)]
struct ListDirArgs {
    /// 要列的目录（绝对路径）。不传 = 当前目录。
    path: Option<String>,
}

#[derive(Serialize)]
struct ListDirOutput {
    /// 实际列的目录。
    path: String,
    /// 前 50 个条目（多了截掉，别把 context 撑爆）。
    entries: Vec<String>,
    /// 目录里**总共**有多少条（可能多于 entries.len()）。
    total: usize,
}

#[derive(Debug, thiserror::Error)]
#[error("列目录失败：{0}")]
struct ListDirError(String);

struct ListDir;

impl PortableTool for ListDir {
    const NAME: &'static str = "list_dir";
    type Error = ListDirError;
    type Args = ListDirArgs;
    type Output = ListDirOutput;

    fn description(&self) -> String {
        "列出一个目录里的文件和子目录（前 50 条）。\
        用户问「这个目录里有什么」「看看 XX 目录」时用它。"
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "要列的目录绝对路径；不传 = 当前目录"
                }
            }
        })
    }

    async fn call(&self, args: Self::Args) -> Result<Self::Output, Self::Error> {
        let path: PathBuf = args
            .path
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or_else(|| env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        let canon = path
            .canonicalize()
            .map_err(|e| ListDirError(format!("{}：{}", path.display(), e)))?;
        let mut entries = Vec::new();
        let mut total = 0usize;
        let rd = std::fs::read_dir(&canon)
            .map_err(|e| ListDirError(format!("{}：{}", canon.display(), e)))?;
        for ent in rd {
            let Ok(ent) = ent else { continue };
            total += 1;
            if entries.len() < 50 {
                let name = ent.file_name().to_string_lossy().into_owned();
                let suffix = if ent.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    "/"
                } else {
                    ""
                };
                entries.push(format!("{name}{suffix}"));
            }
        }
        entries.sort();
        Ok(ListDirOutput {
            path: canon.display().to_string(),
            entries,
            total,
        })
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    // ── 组装 OpenAI 兼容客户端（支持自建网关）─────────────────────────
    let api_key = env::var("OPENAI_API_KEY")
        .map_err(|_| anyhow::anyhow!("缺 OPENAI_API_KEY（模型提供方那把 key）"))?;
    let host = env::var("OPENAI_HOST").unwrap_or_else(|_| "https://api.openai.com".to_string());
    let base_path = env::var("OPENAI_BASE_PATH").unwrap_or_else(|_| "/v1".to_string());
    let model_name = env::var("AGENT_DEMO_MODEL").unwrap_or_else(|_| "gpt-5-codex".to_string());

    let base_url = format!("{}{}", host.trim_end_matches('/'), base_path);
    // OpenAIConfig 是「OpenAI 形状的 provider」的通用配置（rig 把 OpenAI / DeepSeek /
    // Groq / 自建网关都抽象成这一份）；官方 OpenAI 就是 dialect=OPENAI 的特例。
    let provider = openai::OpenAIConfig::new(&api_key)
        .with_base_url(&base_url)
        .client();
    let model = provider.completion(&model_name);

    // ── 起 agent：系统提示 + 一个工具 + 默认 loop ────────────────────
    let agent = AgentBuilder::new(model)
        .preamble(
            "你是Projecty Agent，跑在用户的 Mac 上，帮他打理本地的项目工作。\
            回答用简体中文，简短直接。要用工具就用，别凭空猜。",
        )
        .tool(ListDir)
        .build();

    // ── 跑一轮：用户问「这个目录里有什么」⇒ agent 应该自己调 list_dir ──
    let cwd = env::current_dir()?.display().to_string();
    let prompt = format!(
        "我现在在 {cwd} 这个目录里。帮我看看这个目录里有什么，挑 3 个你觉得最值得关注的，用一两句话跟我说说它们是干嘛的。"
    );
    println!("▶ prompt: {prompt}\n");
    let resp = agent.prompt(&prompt).await?;
    println!("◀ agent 回答：\n{}", resp.output());
    Ok(())
}
