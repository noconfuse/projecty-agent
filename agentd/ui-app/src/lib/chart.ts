// 回复里的图表：把模型写的 ` ```chart ` 围栏翻译成一张 SVG 图。
//
// 为什么自己画、不用图表库（2026-10-28 定的）：
//   · 对话正文是**后端**用 pulldown-cmark 渲染好的 HTML（`files.rs::md_to_html`），
//     前端零 markdown 依赖，直接 `{@html}` 插进去 —— 引 ECharts（~1MB）或 mermaid（~2MB）
//     只为画几根柱子，打包体积和启动时间都不值；
//   · 图表要跟着主题走（暗色碳面 / 浅色奶油），自绘直接吃 `var(--color-*)` 令牌，
//     换主题零成本；库还得逐个主题调色板。
//
// 分工：**模型只负责出数据**（一段 JSON），排版、配色、坐标轴全在这里定。
// 所以格式必须窄 —— 五种图型、一行一个标签，没有多序列、没有双轴（要画两张就画两张）。
//
// ⚠️ 这个文件是**纯逻辑**，不许 import Svelte：`parseSpec` / `splitCharts` 要能单测。

export type ChartType = 'bar' | 'line' | 'pie' | 'gantt' | 'progress';

/// 一行数据。`gantt` 用 `start`/`end`（毫秒），`progress` 用 `value`/`total`，其余用 `value`。
export interface ChartRow {
  label: string;
  value: number;
  /// progress 专用：分母（默认 100）
  total?: number;
  /// gantt 专用：起止时间戳（毫秒）
  start?: number;
  end?: number;
}

/// 校验过的图表规格 —— `Chart.svelte` 只吃这个，不再做任何防御。
export interface Chart {
  type: ChartType;
  title: string;
  unit: string;
  rows: ChartRow[];
  /// 仅 `line` 且**两条以上**序列时非空（交付趋势「新增 vs 完成」这种）。
  /// 有它的时候 `rows` 可能是空的 —— 排版以 `series` 为准。
  series?: ChartSeries[];
}

/// 一条折线。`values` 与其它序列按下标对齐（模型通常给同一串 x 标签）。
export interface ChartSeries {
  name: string;
  values: { label: string; value: number }[];
}

const TYPES: ChartType[] = ['bar', 'line', 'pie', 'gantt', 'progress'];

/// 最多画多少行 —— 再多就不是「回复里的一张图」，而是把整张表糊上去。
const MAX_ROWS = 40;

/// 标签最长多少字，超了截断（画布再宽也放不下）。
const MAX_LABEL = 24;

// ── 解析 ────────────────────────────────────────────────────────────

/** 把围栏里的 JSON 文本校验成 [`Chart`]；任何一步不对都返回 `null`（调用方退回代码块）。 */
export function parseSpec(text: string): Chart | null {
  let raw: unknown;
  try {
    raw = JSON.parse(text);
  } catch {
    return null;
  }
  if (!raw || typeof raw !== 'object') return null;
  const o = raw as Record<string, unknown>;

  const type = String(o.type ?? '').trim().toLowerCase() as ChartType;
  if (!TYPES.includes(type)) return null;

  // `line` 允许只给 `series`（多序列）；其它图型必须有 `data`。
  const series = type === 'line' ? parseSeries(o) : null;
  const data = Array.isArray(o.data) ? o.data : [];
  if (!series && data.length === 0) return null;

  const rows: ChartRow[] = [];
  for (const item of data.slice(0, MAX_ROWS)) {
    if (!item || typeof item !== 'object') continue;
    const d = item as Record<string, unknown>;
    const label = clip(String(d.label ?? '').trim());
    if (!label) continue;

    if (type === 'gantt') {
      const start = dateMs(d.start);
      const end = dateMs(d.end);
      if (start == null || end == null) continue;
      rows.push({ label, value: 0, start, end: Math.max(start, end) });
      continue;
    }

    const value = num(d.value);
    if (value == null) continue;
    if (type === 'progress') {
      const total = num(d.total) ?? 100;
      if (total <= 0) continue;
      rows.push({ label, value: clamp(value, 0, total), total });
      continue;
    }
    rows.push({ label, value });
  }
  // 多序列的 `line` 可以只有 `series`、没有 `data`
  if (rows.length === 0 && !series) return null;

  const chart: Chart = {
    type,
    title: String(o.title ?? '').trim().slice(0, 60),
    unit: String(o.unit ?? '').trim().slice(0, 8),
    rows
  };
  if (series) chart.series = series;
  return chart;
}

/// 解析 `series`（只给折线用）。少于两条就当没有 —— 单序列用 `data` 更省事。
function parseSeries(o: Record<string, unknown>): ChartSeries[] | null {
  if (!Array.isArray(o.series)) return null;
  const out: ChartSeries[] = [];
  for (const raw of o.series.slice(0, 4)) {
    if (!raw || typeof raw !== 'object') continue;
    const s = raw as Record<string, unknown>;
    // `points` 是正名，`data` 也认（模型常常照 `data` 的样子写）
    const pts = Array.isArray(s.points) ? s.points : Array.isArray(s.data) ? s.data : null;
    if (!pts) continue;
    const values: { label: string; value: number }[] = [];
    for (const p of pts.slice(0, MAX_ROWS)) {
      if (!p || typeof p !== 'object') continue;
      const po = p as Record<string, unknown>;
      const label = clip(String(po.label ?? '').trim());
      const value = num(po.value);
      if (!label || value == null) continue;
      values.push({ label, value });
    }
    if (values.length === 0) continue;
    const name = clip(String(s.name ?? '').trim());
    out.push({ name: name || `序列${out.length + 1}`, values });
  }
  return out.length >= 2 ? out : null;
}

function clip(s: string): string {
  const t = s.replace(/\s+/g, ' ').trim();
  return t.length > MAX_LABEL ? t.slice(0, MAX_LABEL - 1) + '…' : t;
}

function num(v: unknown): number | null {
  const n = typeof v === 'number' ? v : typeof v === 'string' ? Number(v) : NaN;
  return Number.isFinite(n) ? n : null;
}

function clamp(n: number, lo: number, hi: number): number {
  return Math.min(hi, Math.max(lo, n));
}

/** `2026-11-03` / `2026-11-03 14:00` / 完整 ISO ⇒ 毫秒。解析不了返回 `null`。 */
function dateMs(v: unknown): number | null {
  if (typeof v !== 'string' || !v.trim()) return null;
  // `2026-11-03` 在 Safari 里 `Date.parse` 会按 UTC 解释、跟 `2026-11-03T00:00` 差一天 ⇒ 补时间。
  const s = /^\d{4}-\d{2}-\d{2}$/.test(v.trim()) ? v.trim() + 'T00:00:00' : v.trim();
  const ms = Date.parse(s);
  return Number.isFinite(ms) ? ms : null;
}

// ── 从渲染好的 HTML 里切出图表 ──────────────────────────────────────

/// 一段切好的内容。`chart` 可能带 `anchor` —— 那是文件预览里后端包的 `<div data-line="N">`，
/// 调用方要按原样把图包回去（否则「选中一段 → 反查源文件行号」就断了）。
export type Segment =
  | { kind: 'html'; html: string }
  | { kind: 'chart'; chart: Chart; anchor?: string };

/// 后端（pulldown-cmark）对围栏代码块输出的固定形状。
const FENCE = /<pre><code class="language-chart">([\s\S]*?)<\/code><\/pre>/g;

/**
 * 把一段渲染好的 HTML 按 ` ```chart ` 围栏切成「普通 HTML / 图表」交替的片段。
 *
 * 两种 HTML 形状都吃：
 *   · **平的**（聊天正文、机器人时间轴）—— 切点落在 `<pre>…</pre>` 边界上，片段各自闭合，
 *     `{@html}` 逐段插入不会打架；
 *   · **带 wrapper 的**（文件预览，`md_to_html_anchored` 给每个顶层块包了
 *     `<div data-line="N">`）—— 直接在 `<pre>` 边界切会切出半个 div，所以**连 wrapper 一起
 *     吃掉**，行号放进 `anchor`，由调用方按原样把图包回去。少包这一层，预览里
 *     「选中一段 → 反查源文件行号」就对不上了（那功能是给 `edit_file` 定位用的）。
 *
 * ⚠️ JSON 不合法（模型还在流式输出、或者写错了）时**原样保留那个代码块** ——
 *    宁可让人看见源码，也不能白屏。
 */
/** 文件预览的 wrapper：紧贴在 `<pre>` 前面的 `<div data-line="N">`。 */
const WRAP_OPEN = /<div data-line="(\d+)">$/;
/** wrapper 的收尾（允许中间有换行，别把「差一个空白」当成没包）。 */
const WRAP_CLOSE = /^\s*<\/div>/;

export function splitCharts(html: string): Segment[] {
  if (!html.includes('language-chart')) return [{ kind: 'html', html }];

  const out: Segment[] = [];
  let last = 0;
  // 全局正则有 lastIndex 状态，每次调用都从 0 开始
  FENCE.lastIndex = 0;
  for (let m = FENCE.exec(html); m; m = FENCE.exec(html)) {
    const chart = parseSpec(unescapeHtml(m[1]));
    // 坏 JSON（模型还在流式输出时必然是半截）⇒ **这一处完全不切**，让它留在周围的 HTML 里。
    // 切成「前缀 / 代码块 / 后缀」三段看着一样，其实不行：`<div data-line="5">` 单独插进
    // `{@html}` 会被浏览器就地闭合，后面那个 `</div>` 变成孤儿 —— 行号锚就丢了。
    if (!chart) continue;

    let start = m.index;
    let end = m.index + m[0].length;
    let anchor: string | undefined;

    const open = WRAP_OPEN.exec(html.slice(last, m.index));
    const close = open ? WRAP_CLOSE.exec(html.slice(end, end + 16)) : null;
    if (open && close) {
      start = last + open.index;
      end += close[0].length;
      anchor = open[1];
    }

    if (start > last) out.push({ kind: 'html', html: html.slice(last, start) });
    out.push(anchor ? { kind: 'chart', chart, anchor } : { kind: 'chart', chart });
    last = end;
  }
  if (last < html.length) out.push({ kind: 'html', html: html.slice(last) });
  return out;
}

/** 代码块里的文本是 HTML 转义过的（pulldown-cmark 转 `& < > "`），先还原再 JSON.parse。 */
function unescapeHtml(s: string): string {
  return s
    .replace(/&lt;/g, '<')
    .replace(/&gt;/g, '>')
    .replace(/&quot;/g, '"')
    .replace(/&#39;/g, "'")
    .replace(/&amp;/g, '&');
}
