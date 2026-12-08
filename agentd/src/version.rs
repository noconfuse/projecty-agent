//! agentd 版本：编译时由 release.sh 通过 `PROJECTY_VERSION` 环境变量注入。
//! 手工 `cargo build`（不经过 release.sh）回落 `"dev"`。
//!
//! ## 版本比较
//!
//! 版本字符串形如 `v2026.10.12`，是数字段的点号分隔序列。字符串比较会错：
//! `"v2026.10.2"` > `"v2026.10.12"`（'2' > '1'）。所以这里做真正的段级比较。

/// 当前 agentd 自身版本。release.sh 会传 `PROJECTY_VERSION=vYYYY.MM.DD`；
/// 没传（`cargo build` 直接跑）时回落 `"dev"`。
pub const VERSION: &str = match option_env!("PROJECTY_VERSION") {
    Some(v) if !v.is_empty() => v,
    _ => "dev",
};

/// 后端对 agentd 要求的**最低版本** —— 低于这个版本会被「强制更新」：
/// 事件照收但不执行，直到用户升级。当前版本就是最低，后续每次后端加新
/// API / 改事件格式时只改后端那边的 `MIN_PROJECTY_VERSION` 即可。
///
/// agentd 自身不用这个常量（版本比对走的是 EventsResponse 里后端下发的 min_projecty_version），
/// 这里留着只是让两端版本号在源码里有个对称参照。
#[allow(dead_code)]
pub const MIN_PROJECTY_VERSION: &str = VERSION;

use std::cmp::Ordering;

/// 比较两个版本号的先后顺序。
///
/// 版本格式：可选 `v` 前缀 + 点号分隔的数字段。段数可以不同，多出来的段按 0 算。
/// 纯数字段之外的内容按字典序放后面 —— 这让 `"dev"`（非空、非数字）永远比正式版本旧。
pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let a_parts = version_segments(a);
    let b_parts = version_segments(b);
    let n = a_parts.len().max(b_parts.len());
    for i in 0..n {
        let av = a_parts.get(i).copied().unwrap_or(0);
        let bv = b_parts.get(i).copied().unwrap_or(0);
        match av.cmp(&bv) {
            Ordering::Equal => continue,
            other => return other,
        }
    }
    Ordering::Equal
}

/// 版本字符串 → 数字段数组。每段取**前导数字**：「17-b」算 17。
///
/// ⚠️ 之前用 filter_map(parse)：带后缀的段（`v2026.11.17-b` 的 `17-b`）会被整个丢掉，
/// 两个只差后缀的版本就比成「相同」——更新清单直接判「已是最新」，永远升不动。
/// 和 backend/src/modules/system/manifest.rs 同一处坑，两边一起修的。
fn version_segments(s: &str) -> Vec<u64> {
    s.trim_start_matches('v')
        .split('.')
        .map(|seg| {
            let digits: String = seg.trim().chars().take_while(|c| c.is_ascii_digit()).collect();
            digits.parse().unwrap_or(0)
        })
        .collect()
}

/// `a >= b`？空字符串 / 无法解析的版本视为 0（最旧）。
pub fn is_at_least(current: &str, required: &str) -> bool {
    matches!(
        compare_versions(current, required),
        Ordering::Equal | Ordering::Greater
    )
}

/// `a == b`？
#[cfg(test)]
pub fn same(current: &str, required: &str) -> bool {
    matches!(compare_versions(current, required), Ordering::Equal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v2026_10_12_newer_than_v2026_10_2() {
        // 关键反例：字符串比较会错（"v2026.10.2" > "v2026.10.12"），段级比较要对。
        assert_eq!(
            compare_versions("v2026.10.12", "v2026.10.2"),
            Ordering::Greater
        );
        assert_eq!(
            compare_versions("v2026.10.2", "v2026.10.12"),
            Ordering::Less
        );
    }

    #[test]
    fn patch_segment_order() {
        assert!(is_at_least("v2026.10.5", "v2026.10.3"));
        assert!(is_at_least("v2026.11.1", "v2026.10.31"));
    }

    #[test]
    fn dev_is_oldest() {
        // "dev" 没有数字段 → [0]，任何正式版本都比它新
        assert_eq!(compare_versions("dev", "v2026.10.12"), Ordering::Less);
        assert_eq!(compare_versions("dev", ""), Ordering::Equal);
    }

    #[test]
    fn empty_acts_as_zero() {
        assert_eq!(compare_versions("", "v2026.10.12"), Ordering::Less);
    }

    #[test]
    fn same_without_v_prefix() {
        // v 前缀可选，两边都可省
        assert_eq!(
            compare_versions("2026.10.12", "v2026.10.12"),
            Ordering::Equal
        );
        assert_eq!(
            compare_versions("v2026.10.12", "2026.10.12"),
            Ordering::Equal
        );
    }

    #[test]
    fn same_lengths_compare() {
        assert!(same("v2026.10.12", "v2026.10.12"));
        assert!(!same("v2026.10.11", "v2026.10.12"));
    }

    #[test]
    fn suffix_segments_take_leading_digits() {
        // 带后缀的段取前导数字：之前 filter_map(parse) 会把整个段丢掉，
        // v2026.11.18 和 v2026.11.17-b 比成 [2026,11] == [2026,11]，
        // 更新清单永远判「已是最新」，升不动。与 backend manifest.rs 同一处坑。
        assert_eq!(
            compare_versions("v2026.11.18", "v2026.11.17-b"),
            Ordering::Greater
        );
        assert_eq!(
            compare_versions("v2026.11.17-b", "v2026.11.18"),
            Ordering::Less
        );
        // 数字段相同、只差字母后缀（17-a / 17-b）＝ 同版本，不做字母序。
        assert_eq!(
            compare_versions("v2026.11.17-b", "v2026.11.17-a"),
            Ordering::Equal
        );
    }
}
