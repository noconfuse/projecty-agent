//! 内置的 Office 能力（OfficeCLI）。
//!
//! 用户 2026-10-27：「直接内置，还要装什么装」—— 所以这份二进制**跟着 agentd 走**：
//! `agentd/vendor/officecli-<asset>` 由 `scripts/fetch-office.sh` 在构建前拉好，
//! `build.rs` 用 `include_bytes!` 嵌进 .rodata，第一次启动静默解压到
//! `~/.projecty/bin/officecli`。设置页里**没有「Office」这一节**（2026-11-07 用户：
//! 「设置弹窗界面的 office 能力不需要」）—— 用户不需要知道助手内部挂了个 OfficeCLI，
//! 也就没有任何「装 / 不装」要他判断的动作。
//!
//! ⚠️ 内置缺失（开发机没跑 fetch 脚本）时 `OFFICE_BUNDLE` 是 `None`：Office 文件照样能
//!    **看**（右栏走 `files.rs` 的抽取器），只是模型改不了 —— 那是打包问题，不给用户兜底。
//!
//! 为什么是 OfficeCLI 而不是自己写 OOXML：Rust 生态里**没有**能「读改已有
//! docx / xlsx 并保留格式」的库（`calamine` 只读、`docx-rs` 只能从零生成、
//! `umya-spreadsheet` 只覆盖 xlsx）。它 Apache 2.0、单二进制内嵌 .NET，
//! 而且路径寻址 `/Sheet1/B2`、`/body/p[3]` 跟右栏预览埋的
//! `data-sheet` + `data-r` + `data-c` 是同一套坐标 —— 选中 `Sheet1 · B3`
//! 加进对话，模型直接把 `/Sheet1/B3` 交给它，中间不用翻译。

mod bundle {
    include!(concat!(env!("OUT_DIR"), "/office_bundle.rs"));
}

/// 启动时调一次：把内置的那份解压到 `~/.projecty/bin/officecli`。
///
/// 已经在那儿就**什么都不做** —— 不按大小/版本判断要不要覆盖：用户可能手动装过
/// 更新的一版，每次启动把他那份换回内置的旧版是错的。
///
/// 返回 `Some(路径)` 表示「这个路径上现在有 officecli」。
pub fn ensure_installed() -> Option<String> {
    let dst = crate::clients::office_dest();
    if dst.is_file() {
        return Some(dst.display().to_string());
    }
    let bytes = bundle::OFFICE_BUNDLE?;
    let parent = dst.parent()?;
    std::fs::create_dir_all(parent).ok()?;

    // ⚠️ 先写临时文件再 rename：直接往目标位置写，中途失败会留一个**半截的可执行文件**，
    //    下次启动 `dst.is_file()` 为真就不再解压 ⇒ 永久坏掉、而且看不出为什么。
    let tmp = parent.join("officecli.bundled");
    let _ = std::fs::remove_file(&tmp);
    std::fs::write(&tmp, bytes).ok()?;
    set_exec(&tmp);
    std::fs::rename(&tmp, &dst).ok()?;
    Some(dst.display().to_string())
}

/// 渲染结果最多收多大。再大就不往 webview 里塞了（base64 图片会把整页撑到几十 MB，
/// 塞进去只会让右栏卡死）—— 超了就走老的抽正文，能读字总比卡死强。
const RENDER_MAX: usize = 8 * 1024 * 1024;

/// 用内置的 OfficeCLI 把 Office 文档**渲染**成一份完整 HTML 页面（保真排版）。
///
/// 为什么值得多起一个进程：`files.rs::docx_to_html` 只抽正文 —— 字体 / 字号 / 对齐 /
/// 行距 / 页边距 / 图片全丢，右栏看起来跟原文档完全不是一回事（2026-10-27 用户报
/// 「docx 预览和原文档格式相差很大」）。OfficeCLI 的 `view html` 是**真渲染**：
/// 真 A4 页面、真页边距、真字号行距、图片 base64 内联、每个段落还带
/// `data-path="/body/p[3]"`（跟它编辑时用的是同一套坐标）。
///
/// 返回 `None` 的几种情况，调用方一律**回落**到抽正文（功能不缺失，只是不好看）：
///   ① 二进制不在（开发机没跑 `scripts/fetch-office.sh`）；
///   ② 起不来 / 非零退出（不支持的扩展名、文件坏了）；
///   ③ 产物太大（见 [`RENDER_MAX`]）；
///   ④ 产物不像整页 HTML —— 防它哪天改成「退出码 0 + 打印一段错误说明」，
///      那段字会被当成文档画进右栏；
///   ⑤ **产物里一个 `data-path` 锚都没有** —— 它其实没渲染出内容。这条是实测出来的：
///      一个缺 `[Content_Types].xml` 的残缺 docx，officecli 退出码 0，给的是一张
///      `<p>(empty document)</p>` 的空页；而我们自己的抽取器还能读出正文。
///      真渲染出来的文档，段落/表格/单元格每个都带 `data-path`，一个都没有就是没渲染成。
pub fn render_html(path: &std::path::Path) -> Option<String> {
    render_html_with(&crate::clients::office_dest(), path)
}

/// pptx 专用：同样真渲染，但把 OfficeCLI 的**放映器外壳**藏掉。
///
/// 它给 pptx 出的不是一页文档，而是一个放映器：左边 180px 缩略图栏、右上角折叠按钮、
/// `body { display:flex; height:100vh; overflow:hidden }`。右栏默认才 420px 宽 ——
/// 180px 的缩略图栏先吃掉一半，剩下的再被它自己的 `scaleSlides()` 拿去缩，
/// 幻灯片小到看不清字。
///
/// 藏掉侧栏后 `.main` 独占整幅宽度，它自带的 `scaleSlides()`（监听 resize、按
/// `main.clientWidth` 算比例）就会把每页缩到刚好铺满 —— 缩放不用我们算。
/// ⚠️ 只用 `display:none` **藏**，不能把节点删掉：它脚本里 `getThumbs()` 之类
///    全是 DOM 查询，节点没了容易踩空。
pub fn render_slides(path: &std::path::Path) -> Option<String> {
    render_html_with_css(&crate::clients::office_dest(), path, SLIDE_CSS)
}

/// 放映器外壳的隐藏规则（见 [`render_slides`]）。
const SLIDE_CSS: &str = "\
.sidebar, .sidebar-toggle, .toggle-zone { display: none !important; }
";

/// 用户选中「某一段」在渲染页里的坐标。
///
/// pptx 的 `data-path` 只到形状 / 组合（`/slide[4]/group[@id=5]`），段落在渲染出来的
/// HTML 里**没有锚** —— 而 OfficeCLI 编辑时认的是段落路径
/// （`…/shape[@id=10]/paragraph[2]`）。光说「第 4 页」agent 只能整页重写
/// （2026-10-27 用户报「选第四页某一段，结果整页都被改了」）。
///
/// 渲染页和 `query paragraph` 的遍历顺序**逐段一致**（实测 13/13 对齐），所以：
/// `hint` = 选区所在容器的 `data-path`，`n` = 容器里的第几段（1 起）。
/// `text` 是那一段的完整原文 —— 顺序对不上时（不同版本渲染差异）用文本兜底。
pub struct ParaAnchor {
    pub hint: String,
    pub n: usize,
    pub text: String,
}

/// 选中的起止两段 ⇒ OfficeCLI 的精确段落路径。
///
/// 返回 `None` = 查不到（OfficeCLI 不在 / 文件坏了 / 对不上），调用方回落到「第 N 页」。
/// 起止在同一段只回一个元素。
pub fn locate_paragraphs(
    file: &std::path::Path,
    start: &ParaAnchor,
    end: &ParaAnchor,
) -> Option<Vec<String>> {
    locate_with(&crate::clients::office_dest(), file, start, end)
}

fn locate_with(
    exe: &std::path::Path,
    file: &std::path::Path,
    start: &ParaAnchor,
    end: &ParaAnchor,
) -> Option<Vec<String>> {
    let list = query_paragraphs(exe, file)?;
    let i = pick_paragraph(&list, start)?;
    let j = pick_paragraph(&list, end).filter(|&j| j >= i).unwrap_or(i);
    Some(if i == j {
        vec![list[i].path.clone()]
    } else {
        vec![list[i].path.clone(), list[j].path.clone()]
    })
}

struct Para {
    path: String,
    text: String,
}

/// `officecli query <file> paragraph --json` ⇒ 文档里的段落（按文档顺序）。
fn query_paragraphs(exe: &std::path::Path, file: &std::path::Path) -> Option<Vec<Para>> {
    if !exe.is_file() {
        return None;
    }
    let out = crate::spawn::cmd(exe)
        .arg("query")
        .arg(file)
        .arg("paragraph")
        .arg("--json")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    let arr = v.get("data")?.get("results")?.as_array()?;
    Some(
        arr.iter()
            .filter_map(|r| {
                Some(Para {
                    path: r.get("path")?.as_str()?.to_owned(),
                    text: r
                        .get("text")
                        .and_then(|t| t.as_str())
                        .unwrap_or_default()
                        .to_owned(),
                })
            })
            .collect(),
    )
}

/// 在一份段落列表里挑出 `a` 指的那一段。
///
/// 顺序：① 精确文本 → ② 文本包含（选区只是一段里的一部分）→ ③ 序数兜底。
/// 文本重复（「此处添加具体内容」这种占位文案）时，序数就是区分它们的唯一线索。
fn pick_paragraph(list: &[Para], a: &ParaAnchor) -> Option<usize> {
    let prefix = format!("{}/", a.hint.trim_end_matches('/'));
    let pool: Vec<usize> = list
        .iter()
        .enumerate()
        .filter(|(_, p)| a.hint.is_empty() || p.path.starts_with(&prefix))
        .map(|(i, _)| i)
        .collect();
    if pool.is_empty() {
        return None;
    }
    let want = norm_text(&a.text);
    if !want.is_empty() {
        let exact: Vec<usize> = pool
            .iter()
            .copied()
            .filter(|&i| norm_text(&list[i].text) == want)
            .collect();
        if !exact.is_empty() {
            // 第 n 段恰好也是这个文案 ⇒ 它比「第一个相同的」更可信
            if a.n >= 1 && a.n <= pool.len() && exact.contains(&pool[a.n - 1]) {
                return Some(pool[a.n - 1]);
            }
            return Some(exact[0]);
        }
        let loose = pool.iter().copied().find(|&i| {
            let t = norm_text(&list[i].text);
            !t.is_empty() && (t.contains(&want) || want.contains(&t))
        });
        if let Some(i) = loose {
            return Some(i);
        }
    }
    // 没有 hint 就没有「第 n 段」这回事（n 是**容器内**的序数）
    if !a.hint.is_empty() && a.n >= 1 && a.n <= pool.len() {
        return Some(pool[a.n - 1]);
    }
    None
}

/// 比对用的归一化：换行 / 连续空白都压成一个空格，首尾去掉。
fn norm_text(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 上面那条的**可测版本** —— 命令行传进来（照 `clients::office_dest_for` 的路子）。
fn render_html_with(exe: &std::path::Path, path: &std::path::Path) -> Option<String> {
    render_html_with_css(exe, path, "")
}

fn render_html_with_css(
    exe: &std::path::Path,
    path: &std::path::Path,
    extra_css: &str,
) -> Option<String> {
    if !exe.is_file() {
        return None;
    }
    let out = crate::spawn::cmd(exe)
        .arg("view")
        .arg(path)
        .arg("html")
        // stdin 接 /dev/null：万一它哪天在这种模式下等输入，会**永远挂着**
        // （这条调用在 `spawn_blocking` 里，挂住就是白白吃掉一个线程）。
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() || out.stdout.len() > RENDER_MAX {
        return None;
    }
    let html = String::from_utf8(out.stdout).ok()?;
    let head = html.trim_start();
    if !(head.starts_with("<!DOCTYPE") || head.starts_with("<html")) {
        return None;
    }
    // 一个锚都没有 = 它其实没渲染出内容（见上面第 ⑤ 条）。
    if !html.contains("data-path=\"") {
        return None;
    }
    // 样式在前、桥脚本在后（都插在 `</head>` 前）：桥脚本要在文档布局前最好就位，
    // 否则第一次 `ready` 之前用户已经能选中了。
    let html = if extra_css.is_empty() {
        html
    } else {
        inject_css(&html, extra_css)
    };
    Some(inject_head(&html, BRIDGE_SCRIPT))
}

/// 往整页 HTML 的 `</head>` 前插一段 `<style>`；找不到 `</head>` 就原样返回
/// （宁可样式没生效，也别把 HTML 拼坏）。
fn inject_css(html: &str, css: &str) -> String {
    inject_head(
        html,
        &format!("<style id=\"projecty-override\">{css}</style>"),
    )
}

/// 往 `</head>` 前插一段裸 HTML（`<style>` / `<script>` 都走这儿）。
fn inject_head(html: &str, snippet: &str) -> String {
    let Some(at) = html.find("</head>") else {
        return html.to_owned();
    };
    let mut out = String::with_capacity(html.len() + snippet.len() + 48);
    out.push_str(&html[..at]);
    out.push_str(snippet);
    out.push_str(&html[at..]);
    out
}

/// 给预览页注入的**桥脚本** —— 预览 iframe 带 `sandbox="allow-scripts"`（不透明源），
/// 它读不到父页的 `window.__PROJECTY_TOKEN__`，但父页也同样读不到它的 DOM。
///
/// 原来父页直接读 `contentDocument` 做的三件事（按栏宽缩放、选区定位、清选区），
/// 改成在里面算好、用 `postMessage` 报出来：
///   - `ready` / `fit`：报 `docWidth`（缩放后的布局宽），父页据此算「布局px → 视觉px」；
///   - `pick`：选中时把**锚点事实**（jsonl 同款字段名）连同选区矩形报给父页；
///   - 收 `{pj:'fit', avail}` 按可用宽重设 zoom，收 `{pj:'clear'}` 清选区。
///
/// ⚠️ `facts()` 跟 `ui-app/src/lib/components/FilePanel.svelte` 的 `factsFromSelection`
///    是**同一套锚点规则的两个实现**（一边读本地 DOM，一边读 iframe 里的 DOM）。
///    加字段时两边一起改，人话标签（第 N 段 / B3）只由前端那侧出，这里只报事实。
const BRIDGE_SCRIPT: &str = r#"<script id="projecty-bridge">
(function () {
  var P = window.parent;
  if (!P || P === window) return;
  function post(m) { try { P.postMessage(m, '*'); } catch (e) {} }
  function up(node, sel) {
    var el = node && node.nodeType === 1 ? node : (node && node.parentElement) || null;
    return el && el.closest ? el.closest(sel) : null;
  }
  function num(el, attr) {
    if (!el || !el.getAttribute) return 0;
    return Number(el.getAttribute(attr)) || 0;
  }
  function paraRef(el, hint) {
    var p = el && el.closest ? el.closest('.para') : null;
    var box = p && p.closest('[data-path]');
    if (!p || !box) return null;
    var n = Array.prototype.indexOf.call(box.querySelectorAll('.para'), p) + 1;
    if (!n) return null;
    var clone = p.cloneNode(true);
    var bullets = clone.querySelectorAll('.bullet');
    for (var i = 0; i < bullets.length; i++) bullets[i].remove();
    return { hint: hint, n: n, text: (clone.textContent || '').trim() };
  }
  function facts() {
    var sel = window.getSelection();
    if (!sel || sel.isCollapsed || !sel.rangeCount) return null;
    var text = String(sel.toString());
    if (!text.trim()) return null;
    var range = sel.getRangeAt(0);
    var s = range.startContainer, e = range.endContainer;
    var f = { text: text };
    var a = up(s, '[data-line]'), b = up(e, '[data-line]');
    if (a && b) {
      var l1 = num(a, 'data-line'), l2 = num(b, 'data-line');
      if (l1 && l2) f.dataLines = [Math.min(l1, l2), Math.max(l1, l2)];
    }
    var pe = up(s, '[data-path]');
    if (pe) {
      f.path = pe.getAttribute('data-path') || '';
      var pe2 = up(e, '[data-path]');
      if (pe2 && pe2.getAttribute('data-path')) f.endPath = pe2.getAttribute('data-path');
      f.para = paraRef(s, f.path);
      f.endPara = paraRef(e, pe2 && pe2.getAttribute('data-path')) || null;
    }
    var cell = up(s, '[data-c]');
    if (cell) {
      var sh = up(cell, '[data-sheet]'), tb = up(cell, '[data-tbl]');
      f.cell = {
        sheet: sh ? sh.getAttribute('data-sheet') : null,
        tbl: tb ? tb.getAttribute('data-tbl') : null,
        row: num(up(cell, '[data-r]'), 'data-r'),
        col: num(cell, 'data-c')
      };
      var ce = up(e, '[data-c]');
      if (ce) {
        f.endCell = {
          row: num(up(ce, '[data-r]'), 'data-r') || f.cell.row,
          col: num(ce, 'data-c') || f.cell.col
        };
      }
    }
    f.p = num(up(s, '[data-p]'), 'data-p');
    f.endP = num(up(e, '[data-p]'), 'data-p') || f.p;
    var pre = up(s, 'pre');
    if (pre && pre.contains(e)) {
      var before = document.createRange();
      before.selectNodeContents(pre);
      before.setEnd(range.startContainer, range.startOffset);
      var startLine = before.toString().split('\n').length;
      f.preLines = [startLine, startLine + text.split('\n').length - 1];
    }
    return f;
  }
  function onPick(ev) {
    if (ev.button !== 0) return;
    var f = facts();
    if (!f) { post({ pj: 'pick', facts: null }); return; }
    var rect = null;
    try {
      var rr = window.getSelection().getRangeAt(0).getBoundingClientRect();
      rect = { left: rr.left, top: rr.top, bottom: rr.bottom, width: rr.width };
    } catch (err) {}
    post({ pj: 'pick', facts: f, x: ev.clientX, y: ev.clientY, rect: rect });
  }
  function reportFit(avail) {
    var de = document.documentElement;
    de.style.zoom = '1';
    var natural = de.scrollWidth;
    var z = 1;
    if (avail && natural > avail) z = Math.round((avail / natural) * 1000) / 1000;
    de.style.zoom = String(z);
    post({ pj: 'fit', zoom: z, docWidth: de.getBoundingClientRect().width });
  }
  window.addEventListener('message', function (ev) {
    var d = ev.data || {};
    if (d.pj === 'fit') reportFit(d.avail);
    else if (d.pj === 'clear') {
      var s = window.getSelection();
      if (s) s.removeAllRanges();
    }
  });
  document.addEventListener('mouseup', onPick);
  document.addEventListener('dblclick', onPick);
  window.addEventListener('load', function () {
    post({ pj: 'ready', docWidth: document.documentElement.getBoundingClientRect().width });
  });
})();
</script>"#;

#[cfg(unix)]
fn set_exec(p: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755));
}

#[cfg(not(unix))]
fn set_exec(_p: &std::path::Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    /// 内置的那份必须真是个可执行文件。
    ///
    /// 这条不是形式主义：`scripts/fetch-office.sh` 走的是 GitHub Releases，一旦 tag 写错，
    /// curl 拿到的是一个 404 的 HTML 页面（也是「成功」的 200），`include_bytes!` 照样嵌得进去
    /// —— 编得过、跑不起来、而且要到用户第一次改 Word 时才发现。这里在 `cargo test` 就拦住。
    #[test]
    fn bundled_bytes_look_like_a_real_executable() {
        let Some(b) = bundle::OFFICE_BUNDLE else {
            // 本机没跑过 `scripts/fetch-office.sh` ⇒ 没内置，这条无从验证
            return;
        };
        assert!(
            b.len() > 10 * 1024 * 1024,
            "内置的 OfficeCLI 只有 {} 字节，可能下成了错误页",
            b.len()
        );
        // Mach-O（0xFEEDFACF / 0xCAFEBABE）、ELF（\x7fELF）、PE（MZ）
        let magic_ok = b.starts_with(b"\x7fELF")
            || b.starts_with(b"MZ")
            || b.starts_with(&[0xcf, 0xfa, 0xed, 0xfe])
            || b.starts_with(&[0xca, 0xfe, 0xba, 0xbe]);
        assert!(magic_ok, "头 4 字节不像可执行文件：{:?}", &b[..4]);
    }

    /// 二进制不在 ⇒ `None`（调用方回落到抽正文，不是报错）。
    ///
    /// 开发机没跑 `scripts/fetch-office.sh`、或者用户手工删了 `~/.projecty/bin/officecli`，
    /// 都会走到这里 —— 右栏必须还能看到字，只是不好看。
    #[test]
    fn missing_binary_falls_back_to_none() {
        let nope = std::path::Path::new("/definitely/not/here/officecli");
        assert!(render_html_with(nope, std::path::Path::new("/tmp/x.docx")).is_none());
    }

    /// 退出码 0 但输出**不是**整页 HTML ⇒ `None`。
    ///
    /// 防的是「它哪天把错误说明打到 stdout、退出码还是 0」：那段字会被当成文档画进右栏，
    /// 用户看到的就是一页莫名其妙的英文。用 `/bin/echo` 模拟这种产物。
    #[cfg(unix)]
    #[test]
    fn non_html_output_is_rejected() {
        assert!(
            render_html_with(
                std::path::Path::new("/bin/echo"),
                std::path::Path::new("/tmp/x.docx")
            )
            .is_none()
        );
    }

    /// 非零退出 ⇒ `None`（文件坏了 / 扩展名不支持）。
    #[cfg(unix)]
    #[test]
    fn failed_exit_is_rejected() {
        assert!(
            render_html_with(
                std::path::Path::new("/bin/false"),
                std::path::Path::new("/tmp/x.docx")
            )
            .is_none()
        );
    }

    /// 样式注入只插在 `</head>` 前，找不到 `</head>` 就原样返回（别拼坏）。
    #[test]
    fn css_is_injected_before_head_close() {
        let got = inject_css(
            "<html><head><title>t</title></head><body></body></html>",
            "a{top:0}",
        );
        assert_eq!(
            got,
            "<html><head><title>t</title><style id=\"projecty-override\">a{top:0}</style></head><body></body></html>"
        );
        assert_eq!(inject_css("no head here", "a{top:0}"), "no head here");
    }

    /// 桥脚本必须跟着产物走 —— 没有它，预览 iframe 上了 sandbox 之后
    /// 就既不能缩放也选不了段落。
    #[test]
    fn bridge_is_injected_before_head_close() {
        let got = inject_head("<html><head></head><body></body></html>", BRIDGE_SCRIPT);
        assert!(got.contains("<script id=\"projecty-bridge\">"));
        assert!(got.find("projecty-bridge").unwrap() < got.find("</head>").unwrap());
        assert_eq!(inject_head("no head here", BRIDGE_SCRIPT), "no head here");
    }

    fn para(path: &str, text: &str) -> Para {
        Para {
            path: path.to_owned(),
            text: text.to_owned(),
        }
    }

    /// 同一段重复文案（模板占位）⇒ 靠**容器内序数**区分，别永远挑第一段。
    #[test]
    fn duplicate_text_uses_the_container_ordinal() {
        let list = vec![
            para("/slide[5]/shape[@id=5]/paragraph[1]", "此处输入具体内容"),
            para("/slide[5]/shape[@id=5]/paragraph[2]", "此处输入具体内容"),
            para("/slide[5]/shape[@id=5]/paragraph[3]", "此处输入具体内容"),
        ];
        let a = ParaAnchor {
            hint: "/slide[5]/shape[@id=5]".to_owned(),
            n: 2,
            text: "此处输入具体内容".to_owned(),
        };
        assert_eq!(
            pick_paragraph(&list, &a),
            Some(1),
            "第 2 段应该落到 paragraph[2]，不是第一段"
        );
    }

    /// 选区只是段落里的一截 ⇒ 文本包含也算命中。
    #[test]
    fn partial_selection_matches_by_containment() {
        let list = vec![
            para("/slide[4]/shape[@id=15]/paragraph[1]", "池鱼三载"),
            para(
                "/slide[4]/group[@id=5]/group[@id=8]/shape[@id=10]/paragraph[2]",
                "与两家出版社合作，试做纸质版",
            ),
        ];
        let a = ParaAnchor {
            hint: "/slide[4]/group[@id=5]".to_owned(),
            n: 0,
            text: "两家出版社".to_owned(),
        };
        assert_eq!(
            pick_paragraph(&list, &a),
            Some(1),
            "hint 之外同页的段落不能串进来"
        );
    }

    /// 序数对不上时靠完整原文兜底，并且 hint 限定了范围（组合外面的段落不参与）。
    #[test]
    fn text_wins_over_a_stale_ordinal_and_respects_hint() {
        let list = vec![
            para("/slide[4]/shape[@id=15]/paragraph[1]", "池鱼三载"),
            para(
                "/slide[4]/group[@id=5]/group[@id=8]/shape[@id=10]/paragraph[2]",
                "与两家出版社合作，试做纸质版",
            ),
        ];
        let a = ParaAnchor {
            hint: "/slide[4]/group[@id=5]".to_owned(),
            n: 9,
            text: "与两家出版社合作，试做纸质版".to_owned(),
        };
        assert_eq!(pick_paragraph(&list, &a), Some(1));
    }

    /// 起止两段不同 ⇒ 回两个路径；同段 ⇒ 只回一个。
    #[cfg(unix)]
    #[test]
    fn locate_returns_start_and_end_paths() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        let p = std::env::temp_dir().join(format!("office-locate-{}", std::process::id()));
        let mut f = std::fs::File::create(&p).unwrap();
        f.write_all(
            r#"#!/bin/sh
echo '{"success":true,"data":{"results":[
 {"path":"/slide[4]/shape[@id=15]/paragraph[1]","text":"池鱼三载"},
 {"path":"/slide[4]/group[@id=5]/group[@id=8]/shape[@id=10]/paragraph[1]","text":"开放版式模板与讲义"},
 {"path":"/slide[4]/group[@id=5]/group[@id=8]/shape[@id=10]/paragraph[2]","text":"与两家出版社合作"}
]}}'
"#
            .as_bytes(),
        )
        .unwrap();
        drop(f);
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        let file = std::path::Path::new("/tmp/x.pptx");
        let a = ParaAnchor {
            hint: "/slide[4]/group[@id=5]".to_owned(),
            n: 1,
            text: "开放版式模板与讲义".to_owned(),
        };
        let b = ParaAnchor {
            hint: "/slide[4]/group[@id=5]".to_owned(),
            n: 2,
            text: "与两家出版社合作".to_owned(),
        };
        let got = locate_with(&p, file, &a, &b);
        let _ = std::fs::remove_file(&p);
        assert_eq!(
            got,
            Some(vec![
                "/slide[4]/group[@id=5]/group[@id=8]/shape[@id=10]/paragraph[1]".to_owned(),
                "/slide[4]/group[@id=5]/group[@id=8]/shape[@id=10]/paragraph[2]".to_owned(),
            ])
        );
    }

    /// 是一张 HTML 页、但**一个 `data-path` 锚都没有** ⇒ `None`。
    ///
    /// 实测踩到的：缺 `[Content_Types].xml` 的残缺 docx，officecli 退出码 0、
    /// 给的是一张 `<p>(empty document)</p>` 的空页 —— 照单全收的话右栏会变成白板，
    /// 比格式不好看严重得多（我们自己的抽取器反而读得出正文）。
    #[cfg(unix)]
    #[test]
    fn html_without_any_anchor_is_rejected() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        let p = std::env::temp_dir().join(format!("office-fake-{}", std::process::id()));
        let mut f = std::fs::File::create(&p).unwrap();
        // 不管参数是什么，都吐一张空页 —— 模拟上面那种「成功但没内容」
        f.write_all(b"#!/bin/sh\necho '<html><body><p>(empty document)</p></body></html>'\n")
            .unwrap();
        drop(f);
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        let got = render_html_with(&p, std::path::Path::new("/tmp/x.docx"));
        let _ = std::fs::remove_file(&p);
        assert!(got.is_none());
    }
}
