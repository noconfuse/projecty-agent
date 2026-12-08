//! 把回复里的 ` ```chart ` 围栏翻成**纯文本**（IM 专用）。
//!
//! ## 为什么是文字，不是图片
//!
//! 三家 IM 的图片消息都要「先上传拿 `media_id` / `image_key`」；钉钉群机器人更绝 ——
//! 图片只认 `sampleImageMsg` 里的 **`photoURL`（公网可达的地址）**。我们是本地桌面应用，
//! 没有图床，这条路根本走不通。所以统一降级成文字：**三家都能用，钉钉也能用**，
//! 而且可复制、可搜索 —— 在群里讨论任务数时，能选中复制比一张图有用。
//!
//! ## 为什么在 IM 出站口做
//!
//! IM 走的是平台消息通道，**不经过 `Chart.svelte`**。桌面上那张图仍然由
//! `ui-app/src/lib/chart.ts` 画；这里只负责「同一份 spec，换成群里读得下去的写法」。
//!
//! ## 两条跟前端一致的规矩
//!
//! - **坏 JSON 原样保留**（跟前端「退回代码块」一个道理）：宁可让人看见源码，
//!   也不能把模型说的话悄悄吞掉；
//! - **还没写完的围栏直接藏起来**：流式输出时模型刚打出 ` ```chart ` 就推一帧上去，
//!   群里会看到半截 JSON。这种情况整块不输出，等它闭合了再出表格
//!   （每一帧都是全量替换，所以「先藏后出」是安全的）。
//!
//! ⚠️ 跟 `assistant/prompts.rs::CHART_HINT` 里的 spec 格式**是一对**：
//!    那边加字段，这里要跟着认，否则群里会退回成一段 JSON。

use std::borrow::Cow;

use serde::Deserialize;

/// 把文本里所有 ` ```chart ` 围栏换成纯文本；没有围栏就**原样借回去**（不复制）。
///
/// 返回 `Cow` 是因为它在流式泵的热路径上：250ms 一帧，绝大多数帧里没有围栏，
/// 每次都 `to_owned()` 一遍纯属白费。
pub fn to_plain(md: &str) -> Cow<'_, str> {
    // 便宜的先决条件：连代码围栏都没有，直接借回去
    if !md.contains("```") {
        return Cow::Borrowed(md);
    }

    let mut out = String::with_capacity(md.len());
    let mut changed = false;
    let mut lines = md.split_inclusive('\n');

    while let Some(line) = lines.next() {
        if !is_chart_open(line) {
            out.push_str(line);
            continue;
        }
        changed = true;

        // 收围栏里的内容，直到遇到收尾的 ``` 行
        let mut body = String::new();
        let mut close: Option<&str> = None;
        for inner in lines.by_ref() {
            if is_fence_close(inner) {
                close = Some(inner);
                break;
            }
            body.push_str(inner);
        }

        let Some(close) = close else {
            // 还没写完 ⇒ 整块先不输出（下一帧会带全量文本再来一次）
            continue;
        };

        match render(&body) {
            Some(text) => out.push_str(&text),
            None => {
                // 解析不了 ⇒ 原样留着，别把模型写的东西吃掉
                out.push_str(line);
                out.push_str(&body);
                out.push_str(close);
            }
        }
    }

    if changed {
        Cow::Owned(out)
    } else {
        Cow::Borrowed(md)
    }
}

/// 行首的 ` ```chart `（允许前后空白）。
fn is_chart_open(line: &str) -> bool {
    let t = line.trim();
    t.strip_prefix("```")
        .is_some_and(|rest| rest.trim().eq_ignore_ascii_case("chart"))
}

/// 收尾的 ``` 行（` ``` ` 之后不许再有别的东西，免得把 ` ```js ` 之类当成收尾）。
fn is_fence_close(line: &str) -> bool {
    line.trim()
        .strip_prefix("```")
        .is_some_and(|rest| rest.trim().is_empty())
}

// ── spec（跟前端 `ui-app/src/lib/chart.ts::parseSpec` 对齐）──────────────

#[derive(Deserialize)]
struct Spec {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    unit: String,
    #[serde(default)]
    data: Vec<Row>,
    #[serde(default)]
    series: Vec<Series>,
}

#[derive(Deserialize)]
struct Row {
    #[serde(default)]
    label: String,
    #[serde(default, deserialize_with = "de_num")]
    value: Option<f64>,
    #[serde(default, deserialize_with = "de_num")]
    total: Option<f64>,
    #[serde(default)]
    start: Option<String>,
    #[serde(default)]
    end: Option<String>,
}

#[derive(Deserialize)]
struct Series {
    #[serde(default)]
    name: String,
    /// 正名 `points`，模型常常照 `data` 的样子写 ⇒ 两个都认（跟前端一致）
    #[serde(default, alias = "data")]
    points: Vec<Point>,
}

#[derive(Deserialize)]
struct Point {
    #[serde(default)]
    label: String,
    #[serde(default, deserialize_with = "de_num")]
    value: Option<f64>,
}

/// `value` 允许是数字也允许是字符串（模型有时候给 `"12"`）。
fn de_num<'de, D>(d: D) -> Result<Option<f64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let v = Option::<serde_json::Value>::deserialize(d)?;
    Ok(v.and_then(|v| match v {
        serde_json::Value::Number(n) => n.as_f64(),
        serde_json::Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }))
}

// ── 渲染 ────────────────────────────────────────────────────────────

/// 一份 spec ⇒ 一段纯文本；认不出来（坏 JSON / 没数据）就返回 `None`（调用方保留原文）。
fn render(body: &str) -> Option<String> {
    let spec: Spec = serde_json::from_str(body.trim()).ok()?;

    let mut lines: Vec<String> = Vec::new();
    if !spec.title.trim().is_empty() {
        lines.push(spec.title.trim().to_owned());
    }

    match spec.kind.trim().to_lowercase().as_str() {
        "bar" | "pie" => {
            let rows: Vec<&Row> = spec.data.iter().filter(|r| r.value.is_some()).collect();
            if rows.is_empty() {
                return None;
            }
            // 饼图要算占比 ⇒ 分母是全部正数之和
            let sum: f64 = rows.iter().map(|r| r.value.unwrap_or(0.0).max(0.0)).sum();
            for r in rows {
                let v = r.value.unwrap_or(0.0);
                let label = clip(&r.label);
                let val = format!("{}{}", num(v), spec.unit);
                if spec.kind.trim().eq_ignore_ascii_case("pie") {
                    let pct = if sum > 0.0 {
                        (v.max(0.0) / sum * 100.0).round() as i64
                    } else {
                        0
                    };
                    lines.push(format!("· {label} {val}（{pct}%）"));
                } else {
                    lines.push(format!("· {label} {val}"));
                }
            }
        }
        "line" => {
            let series: Vec<&Series> = spec
                .series
                .iter()
                .filter(|s| s.points.iter().any(|p| p.value.is_some()))
                .collect();

            if series.len() >= 2 {
                // 多序列：按下标对齐，一行一个 x 标签
                let cnt = series.iter().map(|s| s.points.len()).max().unwrap_or(0);
                for i in 0..cnt {
                    let label = series
                        .iter()
                        .find_map(|s| s.points.get(i))
                        .map(|p| clip(&p.label))
                        .unwrap_or_default();
                    if label.is_empty() {
                        continue;
                    }
                    let cells: Vec<String> = series
                        .iter()
                        .filter_map(|s| s.points.get(i).and_then(|p| p.value.map(|v| (s, v))))
                        .map(|(s, v)| format!("{} {}", s_name(s), num(v)))
                        .collect();
                    if !cells.is_empty() {
                        lines.push(format!("· {label} {}", cells.join(" / ")));
                    }
                }
            } else {
                // 单序列：`data` 优先，没有就用 `series` 里那条
                let mut rows: Vec<(String, f64)> = spec
                    .data
                    .iter()
                    .filter_map(|r| r.value.map(|v| (clip(&r.label), v)))
                    .collect();
                if rows.is_empty()
                    && let Some(s) = series.first()
                {
                    rows = s
                        .points
                        .iter()
                        .filter_map(|p| p.value.map(|v| (clip(&p.label), v)))
                        .collect();
                }
                if rows.is_empty() {
                    return None;
                }
                for (label, v) in rows {
                    lines.push(format!("· {label} {}", num(v)));
                }
            }
        }
        "gantt" => {
            let rows: Vec<&Row> = spec
                .data
                .iter()
                .filter(|r| r.start.is_some() || r.end.is_some())
                .collect();
            if rows.is_empty() {
                return None;
            }
            for r in rows {
                let a = r.start.as_deref().and_then(short_date).unwrap_or_default();
                let b = r.end.as_deref().and_then(short_date).unwrap_or_default();
                let span = match (a.is_empty(), b.is_empty()) {
                    (false, false) => format!("{a} → {b}"),
                    (false, true) => format!("{a} 起"),
                    (true, false) => format!("到 {b}"),
                    (true, true) => "日期没给".to_owned(),
                };
                lines.push(format!("· {} {span}", clip(&r.label)));
            }
        }
        "progress" => {
            let rows: Vec<&Row> = spec.data.iter().filter(|r| r.value.is_some()).collect();
            if rows.is_empty() {
                return None;
            }
            for r in rows {
                let v = r.value.unwrap_or(0.0);
                // 跟前端一致：没给 total 就按 100
                let total = r.total.filter(|t| *t > 0.0).unwrap_or(100.0);
                let pct = (v.clamp(0.0, total) / total * 100.0).round() as i64;
                lines.push(format!(
                    "· {} {}/{}（{pct}%）",
                    clip(&r.label),
                    num(v),
                    num(total)
                ));
            }
        }
        _ => return None,
    }

    // 只有标题、没有任何数据行 ⇒ 当作认不出来
    if lines.len() <= usize::from(!spec.title.trim().is_empty()) {
        return None;
    }
    lines.push(String::new());
    Some(lines.join("\n"))
}

fn s_name(s: &Series) -> String {
    let n = s.name.trim();
    if n.is_empty() {
        "值".to_owned()
    } else {
        n.to_owned()
    }
}

/// 标签最长 24 字，超了截断（群里一行放不下）。
fn clip(s: &str) -> String {
    let t = s.trim();
    let mut out = String::new();
    for (i, ch) in t.chars().enumerate() {
        if i >= 24 {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

/// 数字：整数不带小数点，小数最多两位、去掉尾随 0。
fn num(v: f64) -> String {
    if !v.is_finite() {
        return "0".to_owned();
    }
    if v.fract().abs() < 1e-9 {
        return format!("{}", v.round() as i64);
    }
    let s = format!("{v:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// `2026-11-03` / `2026-11-03T14:00` / `2026-11-03 14:00` ⇒ `11-03`。
fn short_date(s: &str) -> Option<String> {
    let t = s.trim();
    // 非 ASCII 里 `as_bytes()[4]` 可能落在字符中间 ⇒ 先确认能切
    if t.len() < 10 || !t.is_char_boundary(10) {
        return None;
    }
    let b = t.as_bytes();
    if b[4] == b'-' && b[7] == b'-' && b[..4].iter().all(u8::is_ascii_digit) {
        Some(format!("{}-{}", &t[5..7], &t[8..10]))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(s: &str) -> String {
        to_plain(s).into_owned()
    }

    #[test]
    fn no_fence_is_borrowed() {
        let src = "普通一段话，没有围栏。";
        assert!(
            matches!(to_plain(src), Cow::Borrowed(_)),
            "没有围栏不该复制"
        );
        assert_eq!(plain(src), src);
    }

    #[test]
    fn bar_with_unit_and_surrounding_text() {
        let src = "先看数据\n\n```chart\n{\"type\":\"bar\",\"title\":\"各状态任务数\",\"unit\":\"个\",\"data\":[{\"label\":\"进行中\",\"value\":12},{\"label\":\"已完成\",\"value\":31}]}\n```\n\n后面还有话\n";
        assert_eq!(
            plain(src),
            "先看数据\n\n各状态任务数\n· 进行中 12个\n· 已完成 31个\n\n后面还有话\n"
        );
    }

    #[test]
    fn pie_has_percent() {
        let src = "```chart\n{\"type\":\"pie\",\"title\":\"占比\",\"unit\":\"个\",\"data\":[{\"label\":\"A\",\"value\":1},{\"label\":\"B\",\"value\":3}]}\n```\n";
        assert_eq!(plain(src), "占比\n· A 1个（25%）\n· B 3个（75%）\n");
    }

    #[test]
    fn gantt_short_dates() {
        let src = "```chart\n{\"type\":\"gantt\",\"title\":\"排期\",\"data\":[{\"label\":\"需求评审\",\"start\":\"2026-11-03\",\"end\":\"2026-11-06\"}]}\n```\n";
        assert_eq!(plain(src), "排期\n· 需求评审 11-03 → 11-06\n");
    }

    #[test]
    fn progress_defaults_total_to_100() {
        let src = "```chart\n{\"type\":\"progress\",\"data\":[{\"label\":\"接口联调\",\"value\":8,\"total\":10},{\"label\":\"回归\",\"value\":3}]}\n```\n";
        assert_eq!(plain(src), "· 接口联调 8/10（80%）\n· 回归 3/100（3%）\n");
    }

    #[test]
    fn line_multi_series_lines_up_by_index() {
        let src = "```chart\n{\"type\":\"line\",\"title\":\"近 4 周交付\",\"series\":[{\"name\":\"新增\",\"points\":[{\"label\":\"10-06\",\"value\":9},{\"label\":\"10-13\",\"value\":12}]},{\"name\":\"完成\",\"points\":[{\"label\":\"10-06\",\"value\":6},{\"label\":\"10-13\",\"value\":11}]}]}\n```\n";
        assert_eq!(
            plain(src),
            "近 4 周交付\n· 10-06 新增 9 / 完成 6\n· 10-13 新增 12 / 完成 11\n"
        );
    }

    #[test]
    fn line_single_series_uses_data() {
        let src = "```chart\n{\"type\":\"line\",\"title\":\"趋势\",\"data\":[{\"label\":\"w1\",\"value\":3},{\"label\":\"w2\",\"value\":5}]}\n```\n";
        assert_eq!(plain(src), "趋势\n· w1 3\n· w2 5\n");
    }

    #[test]
    fn unfinished_fence_is_hidden_while_streaming() {
        // 模型刚打出围栏头 + 半截 JSON ⇒ 整块不输出，不能把半截 JSON 推到群里
        let src = "先说结论\n\n```chart\n{\"type\":\"bar\",\"data\":[{\"label\":\"进行中\"";
        assert_eq!(plain(src), "先说结论\n\n");
    }

    #[test]
    fn bad_json_is_kept_verbatim() {
        let src = "```chart\n{这不是 JSON\n```\n";
        assert_eq!(plain(src), src, "解析不了要原样留着");
    }

    #[test]
    fn unknown_type_is_kept_verbatim() {
        let src = "```chart\n{\"type\":\"radar\",\"data\":[{\"label\":\"a\",\"value\":1}]}\n```\n";
        assert_eq!(plain(src), src);
    }

    #[test]
    fn title_only_is_kept_verbatim() {
        let src = "```chart\n{\"type\":\"bar\",\"title\":\"空图\",\"data\":[]}\n```\n";
        assert_eq!(plain(src), src);
    }

    #[test]
    fn other_fences_are_untouched() {
        let src = "```js\nconst a = 1;\n```\n";
        assert_eq!(plain(src), src);
        assert!(matches!(to_plain(src), Cow::Borrowed(_)));
    }

    #[test]
    fn string_numbers_are_accepted() {
        let src =
            "```chart\n{\"type\":\"bar\",\"data\":[{\"label\":\"A\",\"value\":\"12\"}]}\n```\n";
        assert_eq!(plain(src), "· A 12\n");
    }

    #[test]
    fn two_charts_in_one_reply() {
        let src = "```chart\n{\"type\":\"bar\",\"data\":[{\"label\":\"A\",\"value\":1}]}\n```\n中间\n```chart\n{\"type\":\"bar\",\"data\":[{\"label\":\"B\",\"value\":2}]}\n```\n";
        assert_eq!(plain(src), "· A 1\n中间\n· B 2\n");
    }

    #[test]
    fn long_label_is_clipped() {
        let src = "```chart\n{\"type\":\"bar\",\"data\":[{\"label\":\"一二三四五六七八九十一二三四五六七八九十一二三四五六七八\",\"value\":1}]}\n```\n";
        let got = plain(src);
        assert!(got.contains('…'), "超长标签要截断：{got}");
    }

    #[test]
    fn decimals_drop_trailing_zeros() {
        assert_eq!(num(1.5), "1.5");
        assert_eq!(num(0.8), "0.8");
        assert_eq!(num(12.0), "12");
        assert_eq!(num(1.0 / 3.0), "0.33");
    }

    #[test]
    fn short_date_formats() {
        assert_eq!(short_date("2026-11-03").as_deref(), Some("11-03"));
        assert_eq!(short_date("2026-11-03T14:00:00").as_deref(), Some("11-03"));
        assert_eq!(short_date("下周一"), None);
    }
}
