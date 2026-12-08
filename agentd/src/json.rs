//! 从一个 JSON 对象里**取值 + 兜底**的唯一一处。
//!
//! 两类调用方长得一模一样：模型调工具时传的入参、服务端推来的消息体。以前每取一个值都是
//! `v.get("x").and_then(Value::as_str).unwrap_or("")` 这三道保险现抄一遍 —— 工具入参 38 处
//! （2026-10-29 批次13 收），IM 三家 / stream 解析 / cli 会话共 100 多处（2026-10-30 收）。
//! 抄多了的代价是「改规则要改一百个地方，漏一个就悄悄和别处不一样」。
//!
//! 这里只做「取出来 + 兜底」：**不校验、不改形状、不藏默认值** —— 「没填算什么」是调用方
//! 的事，所以默认值一律写在参数上，读代码时一眼看得见。
//!
//! 语义（跟被替换的原文逐字一致，别在这儿偷偷改）：
//! - 没这个键 / 类型不对 ⇒ 都算「没给」；
//! - `text` 回空串，`opt_text` 回 `None`，`flag` / `num` / `int` 回调用方给的默认值。

use serde_json::Value;

/// 字符串；没填 / 不是字符串 ⇒ 空串。
pub(crate) fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

/// 字符串，但要**区分「没填」和「填了空串」**时用 —— `update` 那种「只改传上来的字段」。
pub(crate) fn opt_text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

/// 几个同义参数名里**第一个填了的**（`title` / `question` 这种模型两家都传得通的别名）。
///
/// 判据跟原来两处逐字一致：先按顺序找「存在且是字符串」的，**再** trim、再筛掉空串 ——
/// 所以「`title` 传了一串空格」不会偷偷改用 `question`，而是当成没填（原来就是这个行为）。
pub(crate) fn first_text<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| opt_text(v, k))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// 布尔 + 没填时的默认值。
pub(crate) fn flag(v: &Value, key: &str, default: bool) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(default)
}

/// 布尔；没填 ⇒ `None`（同样是「传了才改」）。
pub(crate) fn opt_flag(v: &Value, key: &str) -> Option<bool> {
    v.get(key).and_then(Value::as_bool)
}

/// 非负整数 + 没填时的默认值。
///
/// ⚠️ 取的是 JSON 里的**非负整数**（`as_u64`）：负数、小数都算没填 ⇒ 回默认值。
///    要截成 `u32` 请像原来那样在调用处 `as u32`；可能为负（服务端的 errcode 之类）用
///    [`int`]。
pub(crate) fn num(v: &Value, key: &str, default: u64) -> u64 {
    v.get(key).and_then(Value::as_u64).unwrap_or(default)
}

/// 可能为负的整数 + 没填时的默认值（服务端 payload 的 `code` / 时间戳这类）。
pub(crate) fn int(v: &Value, key: &str, default: i64) -> i64 {
    v.get(key).and_then(Value::as_i64).unwrap_or(default)
}

/// 原样取一段 JSON（整块要自己解析的，或要区分「键在不在」的）。
pub(crate) fn value<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.get(key)
}

/// 数组；没填 / 不是数组 ⇒ 空切片（原来 `.and_then(as_array).map(…).unwrap_or_default()`
/// 那种写法，等价于「一个都没有」）。
pub(crate) fn array<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key)
        .and_then(Value::as_array)
        .map_or(&[] as &[Value], |a| a.as_slice())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 「没填」「填了空串」「填了但类型不对」是三种不同的事，取法各管一头。
    #[test]
    fn text_distinguishes_absent_from_wrong_type_only_by_default() {
        let args = json!({"path": "a.rs", "n": 3});
        assert_eq!(text(&args, "path"), "a.rs");
        assert_eq!(text(&args, "nope"), "");
        // 不是字符串（数字 / null）跟没填一样回空串 —— 原来 `as_str().unwrap_or("")` 就是这个结果。
        assert_eq!(text(&args, "n"), "");
        assert_eq!(opt_text(&args, "nope"), None);
        assert_eq!(opt_text(&args, "path"), Some("a.rs"));
    }

    /// `title` / `question` 同义参数：按顺序找**存在**的，再 trim、再筛空 ——
    /// 「`title` 传了空格」不能偷偷改用 `question`。
    #[test]
    fn first_text_follows_declaration_order_and_trims() {
        assert_eq!(
            first_text(&json!({"question": "要办啥"}), &["title", "question"]),
            Some("要办啥")
        );
        assert_eq!(
            first_text(&json!({"title": "  改密码  "}), &["title", "question"]),
            Some("改密码")
        );
        assert_eq!(
            first_text(
                &json!({"title": "改密码", "question": "要办啥"}),
                &["title", "question"]
            ),
            Some("改密码"),
            "两个都填了要按声明顺序取前者"
        );
        // 空格串：先按顺序命中 `title`（是字符串），trim 后是空 ⇒ 当成没填，**不回头找 question**。
        assert_eq!(
            first_text(
                &json!({"title": "  ", "question": "要办啥"}),
                &["title", "question"]
            ),
            None
        );
        assert_eq!(
            first_text(&json!({}), &["title", "question"]),
            None,
            "一个都没有"
        );
    }

    #[test]
    fn flags_and_numbers_take_the_callers_default() {
        let args = json!({"replace_all": true, "max_results": 5, "negative": -1, "flat": 1.5});
        assert!(flag(&args, "replace_all", false));
        assert!(!flag(&args, "background", false), "没填 = 调用方给的默认值");
        assert_eq!(opt_flag(&args, "replace_all"), Some(true));
        assert_eq!(opt_flag(&args, "enabled"), None);
        assert_eq!(num(&args, "max_results", 100), 5);
        assert_eq!(num(&args, "missing", 100), 100);
        // 负数 / 小数不是 `as_u64` 能取的 ⇒ 跟原来一样落到默认值。
        assert_eq!(num(&args, "negative", 0), 0);
        assert_eq!(num(&args, "flat", 0), 0);
        // 可能为负的那些走 `int`。
        assert_eq!(int(&args, "negative", 0), -1);
        assert_eq!(int(&args, "missing", -1), -1);
    }

    /// 数组：没填和「填了但不是数组」都得能继续跑，不能把整次调用搞挂。
    #[test]
    fn array_is_empty_not_missing() {
        let args = json!({"days": [1, 3, 5], "options": "oops"});
        assert_eq!(array(&args, "days").len(), 3);
        assert!(array(&args, "nope").is_empty());
        assert!(array(&args, "options").is_empty());
        assert_eq!(
            array(&args, "days")
                .iter()
                .filter_map(Value::as_u64)
                .collect::<Vec<_>>(),
            vec![1, 3, 5]
        );
    }

    /// `access` 那种「键在不在」有区别的地方，得能原样拿到 `Option<&Value>`。
    #[test]
    fn value_keeps_the_presence_signal() {
        let args = json!({"access": "", "when": {"kind": "daily"}});
        assert!(value(&args, "access").is_some());
        assert!(value(&args, "nope").is_none());
        assert_eq!(value(&args, "when").and_then(Value::as_str), None);
    }
}
