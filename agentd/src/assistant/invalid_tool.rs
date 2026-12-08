//! 模型偶发调用**不存在的工具**时的救援（2026-11-18 客户实报）。
//!
//! 现场：用户问「各个项目的进度」，6 个工具都跑完、数据齐了，模型最后冒出一个
//! `chart` 工具调用 —— 那其实是 `prompts::CHART_HINT` 教它写在正文里的**代码块语言标记**，
//! 不是工具。rig 默认对未知工具 fail-fast，整轮作废，用户只看到一句
//! `model attempted to call unknown or disallowed tool 'chart'…`，agent 中断。
//!
//! 这里注册一个 hook，把无效调用变成**带纠正说明的重发**：模型看完反馈一般就老老实实
//! 把 ```chart 写进正文，前面已跑完的工具结果不用重来。
//!
//! ⚠️ 每个工具名最多救 [`MAX_RETRIES`] 次：弱模型可能反复调同一个不存在的名字，
//!    不设上限就变成烧预算的死循环。超了照原样失败（错误文案由 `errors` 翻成人话）。

use std::collections::HashMap;
use std::sync::Mutex;

use rig::agent::{
    AgentHook, HookContext, InvalidToolCallAction, InvalidToolCallContext, InvalidToolCallReason,
};

const MAX_RETRIES: u8 = 2;

/// 画图围栏误当工具时的专门反馈：把「怎么写」一次说清，别让模型再猜。
const CHART_FEEDBACK: &str = "「chart」不是工具，是正文里的代码块语言标记。\n\
不要发起名为 chart 的工具调用；把图表 JSON 写进给用户的正文：\n\
```chart\n{...}\n```\n\
写完继续回答。";

#[derive(Default)]
pub struct RecoveryHook {
    used: Mutex<HashMap<String, u8>>,
}

impl RecoveryHook {
    /// 决策本体抽出来，单测不用伪造一整个 `InvalidToolCallContext`。
    fn next_action(&self, name: &str, reason: &InvalidToolCallReason) -> InvalidToolCallAction {
        {
            let mut used = self.used.lock().unwrap_or_else(|e| e.into_inner());
            let n = used.entry(name.to_owned()).or_insert(0);
            if *n >= MAX_RETRIES {
                return InvalidToolCallAction::fail();
            }
            *n += 1;
        }
        let feedback = if name == "chart" {
            CHART_FEEDBACK.to_owned()
        } else {
            match reason {
                InvalidToolCallReason::MalformedArguments { .. } => format!(
                    "工具「{name}」的参数不是合法 JSON 对象，请改成 JSON 对象再调用；\n\
                     如果已经拿到足够数据，直接输出正文，不要再调用它。"
                ),
                InvalidToolCallReason::DisallowedByToolChoice => format!(
                    "这一轮不允许调用「{name}」。请从可用工具里重新选，或者直接用正文回答。"
                ),
                _ => format!(
                    "工具「{name}」不存在，本轮可用工具里没有它。\n\
                     请从可用工具里重新选；如果已经拿到足够数据，直接用正文回答。"
                ),
            }
        };
        InvalidToolCallAction::retry(feedback)
    }
}

impl AgentHook for RecoveryHook {
    async fn on_invalid_tool_call(
        &self,
        _ctx: &HookContext,
        event: &InvalidToolCallContext,
    ) -> Option<InvalidToolCallAction> {
        Some(self.next_action(&event.tool_name, &event.reason))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feedback_of(action: InvalidToolCallAction) -> String {
        match action {
            InvalidToolCallAction::Retry { feedback } => feedback,
            other => panic!("该救的调用不该是 {other:?}"),
        }
    }

    #[test]
    fn chart_call_is_guided_back_to_a_fenced_block() {
        let hook = RecoveryHook::default();
        let f = feedback_of(hook.next_action("chart", &InvalidToolCallReason::UnknownTool));
        assert!(f.contains("不是工具"), "{f}");
        assert!(f.contains("```chart"), "{f}");
    }

    #[test]
    fn other_unknown_and_malformed_calls_get_specific_feedback() {
        let hook = RecoveryHook::default();
        let f = feedback_of(hook.next_action("nope_tool", &InvalidToolCallReason::UnknownTool));
        assert!(f.contains("不存在") && f.contains("nope_tool"), "{f}");

        let malformed = InvalidToolCallReason::MalformedArguments {
            error: "expected value".to_owned(),
        };
        let f = feedback_of(hook.next_action("run_cmd", &malformed));
        assert!(f.contains("JSON 对象"), "{f}");

        let f = feedback_of(hook.next_action("run_cmd", &InvalidToolCallReason::DisallowedByToolChoice));
        assert!(f.contains("不允许"), "{f}");
    }

    /// 弱模型反复发同一个坏名字 ⇒ 两次之后放弃，不能把整轮预算烧在死亡循环上。
    #[test]
    fn gives_up_after_two_attempts_per_name() {
        let hook = RecoveryHook::default();
        for _ in 0..MAX_RETRIES {
            let _ = feedback_of(hook.next_action("chart", &InvalidToolCallReason::UnknownTool));
        }
        assert!(matches!(
            hook.next_action("chart", &InvalidToolCallReason::UnknownTool),
            InvalidToolCallAction::Fail
        ));
        // 不同名字各算各的，不能因为 chart 用满就误伤别的工具。
        let _ = feedback_of(hook.next_action("nope_tool", &InvalidToolCallReason::UnknownTool));
    }
}
