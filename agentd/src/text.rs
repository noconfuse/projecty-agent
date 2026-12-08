//! 文字裁剪的**唯一实现**：按字符截到 `max`，超了补一个省略号。
//!
//! 为什么单独一个模块（2026-11-14 清工程债）：这份「截断 + 省略号」原来在四个文件里
//! 各写了一遍（`status::clip_chars` / `assistant::skills::clip` / `im::flow::short_of` /
//! `im::dingtalk::api::snippet`），实现逐字相同、注释也各写一份 —— 改一处忘一处就是
//! 「同一个界面里有的地方补省略号、有的不补」。现在只剩这里一份。
//!
//! ⚠️ 一定按 **char** 数截，不按字节：`s[..n]` 会切在 UTF-8 中间那个字节上，直接 panic。
//! ⚠️ 只管「截短」，不管换行 / 空白折叠 —— 那是 [`crate::runner::first_line`]、
//!    `im::chart_text::clip`（先 trim）这类各自语义不同的地方干的事，别硬合并。

/// 截到 `max` 个字符，超了补 `…`（正好等于 `max` 不补）。
///
/// `max == 0` ⇒ 只剩那个省略号（表示「这里原来有东西，一个都没留」）。
pub fn clip(s: &str, max: usize) -> String {
    let mut out: String = s.chars().take(max).collect();
    if s.chars().count() > max {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 短的不动，长的截断 + 省略号。
    #[test]
    fn clip_cuts_by_chars_and_marks_the_cut() {
        assert_eq!(clip("短句", 10), "短句");
        assert_eq!(clip("一二三四五", 3), "一二三…");
        // 正好等于上限：不补省略号（它不是「被截了」）。
        assert_eq!(clip("一二三", 3), "一二三");
    }

    /// 中文 / emoji 按字符算 —— 按字节切会 panic 在 UTF-8 中间。
    #[test]
    fn clip_never_splits_a_multibyte_char() {
        let s = "中🙂文";
        assert_eq!(clip(s, 1), "中…");
        assert_eq!(clip(s, 2), "中🙂…");
        assert_eq!(clip(s, 3), s);
        assert_eq!(clip(s, 0), "…");
    }
}
