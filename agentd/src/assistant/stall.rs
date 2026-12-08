//! 「原地打转」检测：连续重复同一次工具调用，就别等烧满轮次预算才停。
//!
//! `MAX_TURNS` 只在预算耗尽后拦人；病态循环的**特征在前几轮就有了**——
//! 同一个工具、同一份参数反复调，或者参数没变、结果也一模一样。这里按「连续」判：
//!
//! - 同一次调用（工具名 + 参数）连着 `SAME_CALL_STREAK` 次 ⇒ 停（结果变没变都算；
//!   正常干活不该需要同一个参数连发 4 次，要等就让人加等待或改任务）；
//! - 同一次调用 + **同样的结果**连着 `SAME_RESULT_STREAK` 次 ⇒ 更早停（明确没进展）。
//!
//! 只认**内置助手**：外部 CLI 的输出是给人看的文本，抠不出可信的「工具 + 参数」，
//! 那条路靠单轮时间预算兜底（见 `runner` 的 watchdog）。
//!
//! ⚠️ 调用和结果的对应靠 rig 的调用 id；对不上的结果直接不判（宁可漏，不可误伤）。
//! ⚠️ 结果只比前 [`RESULT_KEEP`] 个字符：大输出后面常带时间戳 / 路径噪声，
//!    比全文反而漏判 —— 前缀一致已经足够说明「同一个调用没推动任何东西」。

use std::collections::HashMap;

use serde_json::Value;

/// 同一次调用连着做几次就停（不管结果）。
const SAME_CALL_STREAK: u32 = 4;
/// 同一次调用、同样的结果连着几次就停（更早）。
const SAME_RESULT_STREAK: u32 = 3;
/// 结果比较只看前这么多字符（见文件头）。
const RESULT_KEEP: usize = 400;

/// 判定「卡住了」的结论 —— 调用方据此写人话提示。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stalled {
    /// 重复的那个工具。
    pub tool: String,
    /// 连着重复了几次。
    pub count: u32,
    /// true = 结果也完全一样；false = 参数一样但结果有变化。
    pub same_result: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Digest {
    name: String,
    args: String,
    result: String,
    error: bool,
}

/// 一次执行里跨轮累积的状态。放进 `run` 的局部变量，不跨执行复用。
#[derive(Debug, Default)]
pub struct StallGuard {
    /// 调用 id → (工具名, 参数指纹) —— 等结果回来再配对。
    pending: HashMap<String, (String, String)>,
    /// 上一条结果对应的调用指纹。
    last_call: Option<String>,
    /// 同一次调用连续出现了几次。
    same_call: u32,
    /// 上一条结果的内容。
    last: Option<Digest>,
    /// 同样的调用 + 同样的结果连续出现了几次。
    same_result: u32,
    /// 已经报过就不再报（判定后调用方会停，这里只是幂等）。
    tripped: bool,
}

impl StallGuard {
    pub fn new() -> Self {
        Self::default()
    }

    /// 记一次工具调用（结果还没回来）。
    pub fn on_call(&mut self, id: &str, name: &str, args: &Value) {
        let fp = format!("{name}\u{1}{}", canonical(args));
        self.pending.insert(id.to_owned(), (name.to_owned(), fp));
    }

    /// 记一次工具结果；返回 `Some` = 该停了。
    ///
    /// `id` 是 rig 的调用 id（跟 [`on_call`] 一致）；对不上（理论上不该发生）⇒ 不判。
    pub fn on_result(&mut self, id: &str, text: &str, is_error: bool) -> Option<Stalled> {
        if self.tripped {
            return None;
        }
        let (name, fp) = self.pending.remove(id)?;
        let result = normalize_result(text);

        if self.last_call.as_deref() == Some(fp.as_str()) {
            self.same_call += 1;
        } else {
            self.last_call = Some(fp.clone());
            self.same_call = 1;
            self.same_result = 0;
            self.last = None;
        }
        let digest = Digest {
            name: name.clone(),
            args: fp,
            result,
            error: is_error,
        };
        if self.last.as_ref() == Some(&digest) {
            self.same_result += 1;
        } else {
            self.same_result = 1;
        }
        self.last = Some(digest);

        let hit = if self.same_result >= SAME_RESULT_STREAK {
            Some(Stalled {
                tool: name,
                count: self.same_result,
                same_result: true,
            })
        } else if self.same_call >= SAME_CALL_STREAK {
            Some(Stalled {
                tool: name,
                count: self.same_call,
                same_result: false,
            })
        } else {
            None
        };
        if hit.is_some() {
            self.tripped = true;
        }
        hit
    }
}

/// 参数指纹：对象键排序后序列化（模型给的键顺序不稳定，不排会漏判）。
fn canonical(v: &Value) -> String {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            let body = keys
                .iter()
                .map(|k| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(k).unwrap_or_default(),
                        canonical(&m[*k])
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            format!("{{{body}}}")
        }
        Value::Array(a) => {
            let body = a.iter().map(canonical).collect::<Vec<_>>().join(",");
            format!("[{body}]")
        }
        _ => v.to_string(),
    }
}

/// 结果归一：去首尾空白 + 只留前 [`RESULT_KEEP`] 个字符（按字符边界，不切坏 UTF-8）。
fn normalize_result(text: &str) -> String {
    let t = text.trim();
    if t.chars().count() <= RESULT_KEEP {
        return t.to_owned();
    }
    t.chars().take(RESULT_KEEP).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(g: &mut StallGuard, id: &str, args: Value) {
        g.on_call(id, "run_command", &args);
    }

    #[test]
    fn same_call_and_result_stops_at_three() {
        let mut g = StallGuard::new();
        let args = json!({"command": "cargo test"});
        for i in 0..2 {
            call(&mut g, &format!("c{i}"), args.clone());
            assert_eq!(
                g.on_result(&format!("c{i}"), "编译过了，0 个测试", false),
                None
            );
        }
        call(&mut g, "c2", args);
        let s = g
            .on_result("c2", "编译过了，0 个测试", false)
            .expect("第三次该停");
        assert_eq!(s.tool, "run_command");
        assert_eq!(s.count, 3);
        assert!(s.same_result);
    }

    #[test]
    fn same_call_with_different_results_stops_at_four() {
        let mut g = StallGuard::new();
        let args = json!({"command": "curl http://x/status"});
        for i in 0..3 {
            call(&mut g, &format!("c{i}"), args.clone());
            assert_eq!(
                g.on_result(&format!("c{i}"), &format!("运行中 {i}"), false),
                None
            );
        }
        call(&mut g, "c3", args);
        let s = g.on_result("c3", "运行中 3", false).expect("第四次该停");
        assert_eq!(s.count, 4);
        assert!(!s.same_result, "结果在变 ⇒ 是「同参数反复调」那一条");
    }

    #[test]
    fn alternating_calls_do_not_trip() {
        let mut g = StallGuard::new();
        for i in 0..6 {
            let id = format!("c{i}");
            g.on_call(&id, "read_file", &json!({"path": "a.txt"}));
            assert_eq!(g.on_result(&id, "内容", false), None);
            let id = format!("d{i}");
            g.on_call(&id, "read_file", &json!({"path": "b.txt"}));
            assert_eq!(g.on_result(&id, "内容", false), None);
        }
    }

    #[test]
    fn another_call_in_between_resets_the_streak() {
        let mut g = StallGuard::new();
        let a = json!({"path": "a.txt"});
        for i in 0..2 {
            let id = format!("a{i}");
            g.on_call(&id, "read_file", &a);
            assert_eq!(g.on_result(&id, "同样", false), None);
        }
        g.on_call("x", "list_dir", &json!({"path": "."}));
        assert_eq!(g.on_result("x", "另一件事", false), None);
        for i in 0..2 {
            let id = format!("a{i}b");
            g.on_call(&id, "read_file", &a);
            assert_eq!(g.on_result(&id, "同样", false), None);
        }
    }

    #[test]
    fn argument_key_order_does_not_matter() {
        let mut g = StallGuard::new();
        let orders = [
            json!({"a": 1, "b": 2}),
            json!({"b": 2, "a": 1}),
            json!({"a": 1, "b": 2}),
        ];
        let mut last = None;
        for (i, args) in orders.into_iter().enumerate() {
            let id = format!("c{i}");
            g.on_call(&id, "tool", &args);
            last = g.on_result(&id, "同一个结果", false);
        }
        assert_eq!(last.map(|s| s.count), Some(3));
    }

    #[test]
    fn unknown_result_id_is_ignored() {
        let mut g = StallGuard::new();
        assert_eq!(g.on_result("没有这个 id", "x", false), None);
    }

    #[test]
    fn error_flag_is_part_of_the_digest() {
        let mut g = StallGuard::new();
        let args = json!({"command": "git status"});
        for i in 0..3 {
            let id = format!("c{i}");
            call(&mut g, &id, args.clone());
            let is_error = i % 2 == 1; // 成败交替 ⇒ 不是「同样的结果」
            assert_eq!(g.on_result(&id, "同一段输出", is_error), None);
        }
        // 前 3 次成败交替，第四次跟第三次（is_error = true）就不同 —— 只有同参 4 次那条。
        call(&mut g, "c3", args);
        let s = g.on_result("c3", "同一段输出", false).expect("第四次该停");
        assert!(!s.same_result);
    }

    #[test]
    fn long_results_compare_on_prefix() {
        let mut g = StallGuard::new();
        let long = format!("{}{}", "x".repeat(RESULT_KEEP), "尾部的临时路径 /tmp/123");
        let args = json!({"command": "make"});
        for i in 0..2 {
            let id = format!("c{i}");
            call(&mut g, &id, args.clone());
            assert_eq!(g.on_result(&id, &long, false), None);
        }
        call(&mut g, "c2", args);
        let s = g
            .on_result("c2", &long, false)
            .expect("前缀一样也算同样的结果");
        assert!(s.same_result);
    }
}
