// unified diff 解析 + 上色 —— 右栏「代码变更」面板和对话流变更卡片共用的**唯一出口**。
//
// 平移自旧 `ui/js/features/diff.js`(2026-10-19 Svelte 重构),行为逐条对齐:
//   · 状态探测**只在本段内**找(new/deleted file mode)—— 别开固定窗口往后搜,会跨到下一个文件;
//   · 返回 HTML 字符串(每行已转义),调用方直接 `{@html}`,**别再转义一次**;
//   · 行与行**不能用 `\n` 连接** —— 容器是 `<pre>`(`white-space:pre`),每个 `\n` 就是一个空行。

import { clipSel } from '$lib/sel-tool';

export type DiffStatus = 'A' | 'M' | 'D';

export interface DiffFile {
  /// `b/` 侧路径
  path: string;
  st: DiffStatus;
  add: number;
  del: number;
  /// 这一段文件的 unified diff 原文
  text: string;
}

const ESC: Record<string, string> = {
  '&': '&amp;',
  '<': '&lt;',
  '>': '&gt;',
  '"': '&quot;',
  "'": '&#39;'
};

function esc(s: unknown): string {
  return String(s == null ? '' : s).replace(/[&<>"']/g, (m) => ESC[m]);
}

/// 把整段 unified diff 按 `diff --git` 边界切成文件段。
export function splitDiff(text: string): DiffFile[] {
  const src = String(text ?? '');
  const out: DiffFile[] = [];
  const re = /^diff --git a\/(.+?) b\/(.+)$/gm;
  const heads: { idx: number; path: string }[] = [];
  let m: RegExpExecArray | null;
  while ((m = re.exec(src)) !== null) heads.push({ idx: m.index, path: m[2] });

  for (let i = 0; i < heads.length; i++) {
    const start = heads[i].idx;
    const end = i + 1 < heads.length ? heads[i + 1].idx : src.length;
    const seg = src.slice(start, end);
    const st: DiffStatus = /new file mode/.test(seg)
      ? 'A'
      : /deleted file mode/.test(seg)
        ? 'D'
        : 'M';
    // 行级统计(VS Code 源控那种「+N -M」):`+++` / `---` 文件头不算
    let add = 0;
    let del = 0;
    for (const line of seg.split('\n')) {
      if (line.startsWith('+++') || line.startsWith('---')) continue;
      if (line.startsWith('+')) add++;
      else if (line.startsWith('-')) del++;
    }
    out.push({ path: heads[i].path, st, add, del, text: seg });
  }
  return out;
}

/// 元信息/文件头行(路径已经在栏上/卡片头上,正文里不再重复)。
export function isMetaLine(line: string): boolean {
  return (
    line.startsWith('diff ') ||
    line.startsWith('index ') ||
    line.startsWith('new file') ||
    line.startsWith('deleted file') ||
    line.startsWith('old mode') ||
    line.startsWith('new mode') ||
    line.startsWith('similarity index') ||
    line.startsWith('rename ') ||
    line.startsWith('+++') ||
    line.startsWith('---')
  );
}

/// 单栏(unified):两列行号(旧 | 新)。`+` 行只有新行号、`-` 行只有旧行号,
/// 上下文行两边都有,从 `@@ -a,b +c,d @@` 里解出来逐行数。
function unifiedHtml(text: string): string {
  const lines = String(text ?? '').split('\n');
  let oldLn = 0;
  let newLn = 0;
  const out: string[] = [];
  for (const line of lines) {
    if (isMetaLine(line)) continue;
    const t = esc(line);
    const hm = line.match(/^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/);
    if (hm) {
      oldLn = parseInt(hm[1], 10);
      newLn = parseInt(hm[2], 10);
      out.push(
        '<span class="dl d-hunk"><span class="dl-ln"></span><span class="dl-ln"></span><span class="dl-tx">' +
          t +
          '</span></span>'
      );
      continue;
    }
    if (line.startsWith('+')) {
      out.push(
        '<span class="dl d-add"><span class="dl-ln"></span><span class="dl-ln">' +
          newLn++ +
          '</span><span class="dl-tx">' +
          t +
          '</span></span>'
      );
      continue;
    }
    if (line.startsWith('-')) {
      out.push(
        '<span class="dl d-del"><span class="dl-ln">' +
          oldLn++ +
          '</span><span class="dl-ln"></span><span class="dl-tx">' +
          t +
          '</span></span>'
      );
      continue;
    }
    out.push(
      '<span class="dl"><span class="dl-ln">' +
        oldLn++ +
        '</span><span class="dl-ln">' +
        newLn++ +
        '</span><span class="dl-tx">' +
        t +
        '</span></span>'
    );
  }
  return out.join('');
}

/// 双栏(side-by-side):一段连续的增删算一个「块」,块内按顺序左右配对,
/// 多出来的一侧留空(`.d-empty`)。标准 unified diff 语义 —— 别按行号去配。
/// ⚠️ 双栏不显示行首的 `+`/`-`(靠底色区分),和 GitHub 的 split 视图一致。
function splitHtml(text: string): string {
  const lines = String(text ?? '').split('\n');
  let oldLn = 0;
  let newLn = 0;
  let dels: { ln: number; tx: string }[] = [];
  let adds: { ln: number; tx: string }[] = [];
  const out: string[] = [];

  const flush = () => {
    const n = Math.max(dels.length, adds.length);
    for (let i = 0; i < n; i++) {
      const d = dels[i];
      const a = adds[i];
      out.push(
        '<span class="dl dl2">' +
          (d
            ? '<span class="dl-ln">' + d.ln + '</span><span class="dl-tx d-del">' + d.tx + '</span>'
            : '<span class="dl-ln"></span><span class="dl-tx d-empty"></span>') +
          (a
            ? '<span class="dl-ln">' + a.ln + '</span><span class="dl-tx d-add">' + a.tx + '</span>'
            : '<span class="dl-ln"></span><span class="dl-tx d-empty"></span>') +
          '</span>'
      );
    }
    dels = [];
    adds = [];
  };

  for (const line of lines) {
    if (isMetaLine(line)) continue;
    const hm = line.match(/^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/);
    if (hm) {
      flush();
      oldLn = parseInt(hm[1], 10);
      newLn = parseInt(hm[2], 10);
      // hunk 是整行分隔带:双栏也占满,不拆两列
      out.push('<span class="dl d-hunk"><span class="dl-tx">' + esc(line) + '</span></span>');
      continue;
    }
    if (line.startsWith('+')) {
      adds.push({ ln: newLn++, tx: esc(line.slice(1)) });
      continue;
    }
    if (line.startsWith('-')) {
      dels.push({ ln: oldLn++, tx: esc(line.slice(1)) });
      continue;
    }
    // 上下文行:先把攒着的增删配对吐出去,再左右同显
    flush();
    const t = esc(line.replace(/^ /, ''));
    out.push(
      '<span class="dl dl2"><span class="dl-ln">' +
        oldLn++ +
        '</span><span class="dl-tx">' +
        t +
        '</span>' +
        '<span class="dl-ln">' +
        newLn++ +
        '</span><span class="dl-tx">' +
        t +
        '</span></span>'
    );
  }
  flush();
  return out.join('');
}

/// 把 unified diff 上色成 HTML 片段(右栏大面板和对话流变更卡片共用这一份)。
/// ⚠️ 返回的是 HTML(已逐行转义),**不是**纯文本 —— 调用方直接 `{@html}`,别再 esc。
export function renderDiffInline(text: string, view: 'unified' | 'split' = 'unified'): string {
  return view === 'split' ? splitHtml(text) : unifiedHtml(text);
}

/// 从「在渲染后的 diff 里框中的选区」抽出**代码文本**，不带行号列。
///
/// 每行是 `<span class="dl"><span class="dl-ln">行号</span>…<span class="dl-tx">代码</span></span>`：
/// 直接 `sel.toString()` 会把两侧行号一起带上，复制出去 / 加进对话都是一串数字。
/// 只取 `.dl-tx`；`+`/`-` 前缀保留 —— 那正是「改动」的信息。双栏里空着的那一侧
///（`.d-empty`）是占位格，别拼出一串空行。放在这里是让「怎么渲染」和「怎么读回来」同住一处。
export function diffSelectionText(s: Selection): string {
  const frag = s.getRangeAt(0).cloneContents();
  const rows = Array.from(frag.querySelectorAll('.dl'));
  const t = rows.length
    ? rows
        .map((r) =>
          Array.from(r.querySelectorAll('.dl-tx'))
            .filter((x) => !x.classList.contains('d-empty'))
            .map((x) => x.textContent ?? '')
            .join(' | ')
        )
        .join('\n')
    : s.toString();
  return clipSel(t).trimEnd();
}
