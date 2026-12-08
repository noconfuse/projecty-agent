<!--
  回复里的图表 —— 自绘 SVG，零依赖（为什么不用 ECharts / mermaid 见 `$lib/chart.ts` 顶部）。

  输入只有 `Chart`（已校验）：五种图型、一行一个标签。
  ⚠️ 配色**一律走 `var(--color-*)` 令牌**，别写死 hex —— 暗色碳面 / 浅色奶油两套主题
     全靠令牌自己切换，写死就会在另一套主题上看不清。
  ⚠️ 文字纵向定位用 `y + 4` 而不是 `dominant-baseline="middle"`：WKWebView 把 `middle`
     当 `central` 处理，会偏半个字。
-->
<script lang="ts">
  import type { Chart } from '$lib/chart';
  import Icon from '$lib/components/Icon.svelte';
  import { api } from '$lib/api/client';
  import { chartFileName, svgToPngDataUrl } from '$lib/chart-png';
  import { activeWorkdir } from '$lib/stores/chat.svelte';
  import { toast } from '$lib/toast.svelte';
  import { pushError } from '$lib/stores/errors.svelte';

  let { spec }: { spec: Chart } = $props();

  /// 容器（用来找里面那颗 svg）
  let root = $state<HTMLDivElement | null>(null);
  /// 正在导出 —— 防连点，也用来把按钮置灰
  let busy = $state(false);

  /**
   * 存成图片。
   *
   * 为什么走 `/api/fs/write-binary` 而不是 `<a download>`：桌面壳 `gui.rs` 里那个 WKWebView
   * 没有 navigation delegate，没有下载通道 —— `download` 属性和 `blob:` 导航都是**静默失败**，
   * 点了什么都不会发生。所以落盘走后端接口，存完再让 Finder 亮出来。
   */
  async function save() {
    // ⚠️ 必须限定**直接子元素**：`.ch-head` 里那个「存成图片」按钮自己也带一颗 12×12 的
    //    `<Icon>` svg，`querySelector('svg')` 会先抓到它 —— 导出来的就是那颗小图标。
    const svg = root?.querySelector<SVGSVGElement>(':scope > svg');
    if (!svg || busy) return;
    const dir = activeWorkdir();
    if (!dir) {
      pushError('ui', '还没有工作目录，图片没地方存');
      return;
    }
    busy = true;
    try {
      const data = (await svgToPngDataUrl(svg)).split(',')[1] ?? '';
      // `.projecty/` 是本项目自己的隐藏目录（技能也放这儿），导出物不往项目根上扔
      const path = `.projecty/exports/${chartFileName(spec.title)}`;
      await api.fsWriteBinary(dir, path, data);
      await api.fsReveal(dir, path).catch(() => {});
      toast('ok', `已存成 ${path}`);
    } catch (e) {
      pushError('ui', '图片没存下来', e instanceof Error ? e.message : String(e));
    } finally {
      busy = false;
    }
  }

  /// 容器实际宽度。按真实像素画，**不走 viewBox 缩放** —— 缩放会把字一起缩放，
  /// 面板宽窄不同时字号会一个巨大一个看不清。
  let w = $state(0);

  const FS = 11; // 标签字号
  const ROW = 26; // 条形类图的行高
  const BAR = 12; // 柱子厚度

  /// 多份数据的配色。前四个是语义色，后三个用设计里已有的紫 / 青 / 柠檬，够区分七份。
  const SERIES_COLORS = [
    'var(--color-primary)',
    'var(--color-success)',
    'var(--color-warning)',
    'var(--color-danger)',
    'var(--type-design)',
    'var(--type-teal)',
    'var(--status-review)'
  ];

  /// 认不出来是什么类目时的轮转顺序：优先挑跟琥珀差得远的（紫 / 青 / 柠檬 / 珊瑚），
  /// 一眼就能和「待处理」那种默认琥珀分开。
  const FALLBACK_COLORS = [
    'var(--type-design)',
    'var(--type-teal)',
    'var(--status-review)',
    'var(--color-warning)',
    'var(--color-danger)',
    'var(--color-success)',
    'var(--color-primary)'
  ];

  /**
   * 状态词 ⇒ 颜色。
   *
   * 2026-11-14 用户：「回复中的一些图标颜色能否丰富一点，特别是不同类目还是一种颜色，
   * 有点不好区分」—— 原来条形图所有柱子都是琥珀，待处理 / 评审中 / 已完成 只能靠读标签分。
   * 这里按**语义**给色，跟产品里的状态色一致：待处理=琥珀、进行中=青、评审中=柠檬、
   * 已完成=绿、逾期阻塞=红。认不出类目再走轮转，图里也不会撞色。
   * ⚠️ 顺序有讲究：「未完成」既像「完成」又像「待处理」，待处理那条必须排在前面。
   */
  const STATUS_COLORS: [RegExp, string][] = [
    [/待处理|待办|未开始|未完成|排队|积压|todo|backlog/i, 'var(--color-primary)'],
    [/逾期|超期|延期|阻塞|风险|overdue|blocked/i, 'var(--color-danger)'],
    [/评审|审核|验收|review/i, 'var(--status-review)'],
    [/已完成|完成|已关闭|已解决|已交付|done|closed/i, 'var(--color-success)'],
    [/进行中|处理中|开发中|执行中|doing|in progress/i, 'var(--type-teal)']
  ];

  /**
   * 时间轴不该一柱一色。
   *
   * 「1月 / 2月 / 11-04 / Q3」这些是**同一类目的连续取值**，铺成彩色会把趋势读成
   * 「不同东西」。只有真正的类目（状态、项目、部门…）才上色。
   */
  function isTimeAxis(labels: string[]): boolean {
    const re =
      /^(\d{4}([-/年.]\d{1,2}([-/月.]\d{1,2})?)?|\d{1,2}([-/月.]\d{1,2})?[日号月]?|[一二三四]季度|Q[1-4]|W\d{1,2}|H[12]|\d{4}\s*年度?)$/;
    const hit = labels.filter((l) => re.test(l.trim())).length;
    return hit >= Math.ceil(labels.length / 2);
  }

  /// 给每一行配一个颜色：先按状态词语义，认不出来按轮转补齐；已用过的色会被跳过。
  function rowColors(labels: string[]): string[] {
    const used = new Set<string>();
    const picked = labels.map((l) => {
      for (const [re, c] of STATUS_COLORS) {
        if (re.test(l) && !used.has(c)) {
          used.add(c);
          return c;
        }
      }
      return '';
    });
    let k = 0;
    return picked.map((c) => {
      if (c) return c;
      if (used.size < FALLBACK_COLORS.length) {
        while (used.has(FALLBACK_COLORS[k % FALLBACK_COLORS.length])) k++;
      }
      const v = FALLBACK_COLORS[k % FALLBACK_COLORS.length];
      used.add(v);
      k++;
      return v;
    });
  }

  /** 估算文字宽度：CJK 算一个字号宽，拉丁算 0.56 个字号宽。 */
  function tw(s: string): number {
    let n = 0;
    for (const ch of s) n += ch.charCodeAt(0) >= 0x2e80 ? FS : FS * 0.56;
    return n;
  }

  /** 放不下就截断加省略号（画布再宽也不许把轴挤没）。 */
  function fit(s: string, maxPx: number): string {
    if (tw(s) <= maxPx) return s;
    let out = '';
    let n = 0;
    for (const ch of s) {
      const c = ch.charCodeAt(0) >= 0x2e80 ? FS : FS * 0.56;
      if (n + c > maxPx - 10) break;
      out += ch;
      n += c;
    }
    return out + '…';
  }

  /** 数字去掉没意义的小数尾巴：12 / 3.5 / 0.80。 */
  function fmt(n: number): string {
    if (!Number.isFinite(n)) return '0';
    const a = Math.abs(n);
    if (a >= 1000) return Math.round(n).toLocaleString('zh-CN');
    if (Number.isInteger(n)) return String(n);
    return a < 1 ? n.toFixed(2) : n.toFixed(1);
  }

  /** 纵轴上限取整到 1/2/5×10^k，否则刻度会变成 0 / 0.37 / 0.75 这种没法读的数。 */
  function niceMax(v: number): number {
    if (v <= 0) return 1;
    const base = Math.pow(10, Math.floor(Math.log10(v)));
    const f = v / base;
    return (f <= 1 ? 1 : f <= 2 ? 2 : f <= 5 ? 5 : 10) * base;
  }

  function fmtDate(ms: number): string {
    const d = new Date(ms);
    const p = (n: number) => String(n).padStart(2, '0');
    return `${p(d.getMonth() + 1)}-${p(d.getDate())}`;
  }

  type BarView = {
    kind: 'bar';
    h: number;
    labelW: number;
    bars: { y: number; w: number; label: string; value: string; color: string }[];
  };
  type LineView = {
    kind: 'line';
    h: number;
    x0: number;
    yTicks: { y: number; text: string }[];
    xTicks: { x: number; text: string }[];
    lines: { color: string; path: string; area: string; dots: { x: number; y: number }[] }[];
    /// 多序列的图例：画在标题旁边（HTML 里），不进 SVG
    legend: { name: string; color: string }[];
  };
  type PieView = {
    kind: 'pie';
    h: number;
    cx: number;
    cy: number;
    r: number;
    /// 只有一份数据时画整圆（弧的起终点重合会退化成一条线）
    full: boolean;
    slices: { path: string; color: string }[];
    legend: { y: number; color: string; label: string; value: string }[];
  };
  type GanttView = {
    kind: 'gantt';
    h: number;
    labelW: number;
    bars: { x: number; w: number; y: number; label: string }[];
    ticks: { x: number; text: string }[];
  };
  type ProgressView = {
    kind: 'progress';
    h: number;
    labelW: number;
    rows: { y: number; label: string; trackW: number; fillW: number; pct: string; done: boolean }[];
  };
  type View = BarView | LineView | PieView | GanttView | ProgressView;

  const view = $derived.by<View | null>(() => {
    if (w < 80) return null;
    const rows = spec.rows;
    const n = rows.length;
    // 标签列宽度按最长标签估，夹在 44～140 之间（太窄看不清，太宽把图挤没）
    // 多序列的折线可以只有 series ⇒ 别让 Math.max() 拿到空数组（会变 -Infinity）
    const labelW = rows.length
      ? Math.min(140, Math.max(44, Math.max(...rows.map((r) => tw(r.label))) + 10))
      : 44;

    if (spec.type === 'bar') {
      const vals = rows.map((r) => r.value);
      const vmax = Math.max(...vals);
      const scale = vmax > 0 ? vmax : 1;
      const valueW = Math.min(64, Math.max(...vals.map((v) => tw(fmt(v) + spec.unit))) + 8);
      const barMax = Math.max(12, w - labelW - valueW - 8);
      // 类目各给一色，时间轴保持单色（否则 12 个月会变成彩虹）
      const labels = rows.map((r) => r.label);
      const palette = labels.length > 1 && !isTimeAxis(labels) ? rowColors(labels) : [];
      const bars = rows.map((r, i) => ({
        y: 8 + i * ROW,
        w: Math.max(2, (Math.max(0, r.value) / scale) * barMax),
        label: fit(r.label, labelW - 8),
        value: fmt(r.value) + spec.unit,
        color: palette[i] ?? 'var(--color-primary)'
      }));
      return { kind: 'bar', h: 8 + n * ROW + 6, labelW, bars };
    }

    if (spec.type === 'line') {
      // 单序列走 `rows`，多序列走 `series`（「近 12 周新增 vs 完成」那种）
      const series = spec.series ?? [
        { name: '', values: rows.map((r) => ({ label: r.label, value: r.value })) }
      ];
      const multi = series.length > 1;
      const vals = series.flatMap((s) => s.values.map((v) => v.value));
      const yMax = niceMax(Math.max(...vals));
      const yMin = Math.min(0, Math.min(...vals));
      const yLabelW = Math.max(tw(fmt(yMax)), tw(fmt(yMin))) + 10;
      const x0 = yLabelW;
      const x1 = w - 8;
      const top = 10;
      const plotH = 96;
      const h = top + plotH + 22;
      // x 轴按**最长的那条**对齐；短的那条只画前面几个点
      const ref = series.reduce((a, b) => (b.values.length > a.values.length ? b : a));
      const cnt = ref.values.length;
      const px = (i: number) => (cnt === 1 ? (x0 + x1) / 2 : x0 + (i * (x1 - x0)) / (cnt - 1));
      const py = (v: number) => top + plotH - ((v - yMin) / (yMax - yMin || 1)) * plotH;
      const yTicks = [0, 0.25, 0.5, 0.75, 1].map((f) => {
        const v = yMin + (yMax - yMin) * f;
        return { y: py(v), text: fmt(v) };
      });
      // x 轴标签最多画 7 个，多了就糊成一片
      const step = Math.ceil(cnt / 7);
      const xTicks = ref.values
        .map((r, i) => ({ x: px(i), text: fit(r.label, 48), i }))
        .filter((t) => t.i % step === 0 || t.i === cnt - 1);
      const bottom = (top + plotH).toFixed(1);
      const lines = series.map((s, si) => {
        const pts = s.values.map((v, i) => ({ x: px(i), y: py(v.value) }));
        const color = multi ? SERIES_COLORS[si % SERIES_COLORS.length] : 'var(--color-primary)';
        return {
          color,
          dots: pts,
          path: pts.map((p, i) => `${i ? 'L' : 'M'}${p.x.toFixed(1)} ${p.y.toFixed(1)}`).join(' '),
          // 多条线时**不铺面积**：几层半透明叠一起会糊成一团
          area: multi
            ? ''
            : `M${pts[0].x.toFixed(1)} ${bottom} ` +
              pts.map((p) => `L${p.x.toFixed(1)} ${p.y.toFixed(1)}`).join(' ') +
              ` L${pts[pts.length - 1].x.toFixed(1)} ${bottom} Z`
        };
      });
      return {
        kind: 'line',
        h,
        x0,
        yTicks,
        xTicks,
        lines,
        legend: multi
          ? series.map((s, i) => ({ name: s.name, color: SERIES_COLORS[i % SERIES_COLORS.length] }))
          : []
      };
    }

    if (spec.type === 'pie') {
      const sum = rows.reduce((a, r) => a + Math.max(0, r.value), 0) || 1;
      const d = Math.min(150, Math.max(84, w * 0.42));
      const r = d / 2;
      const cx = r + 6;
      const cy = r + 8;
      const legendX = d + 22;
      const legendW = Math.max(40, w - legendX);
      const valueW = Math.max(...rows.map((row) => tw(fmt(row.value) + spec.unit))) + 40;
      // 扇形同样按类目取色（状态饼图会拿到语义色，项目占比这类认不出来的走轮转）
      const colors = rowColors(rows.map((row) => row.label));
      let acc = -Math.PI / 2;
      const slices = rows.map((row, i) => {
        const a = (Math.max(0, row.value) / sum) * Math.PI * 2;
        const a0 = acc;
        acc += a;
        const color = colors[i];
        if (n === 1) return { path: '', color };
        const p0x = cx + r * Math.cos(a0);
        const p0y = cy + r * Math.sin(a0);
        const p1x = cx + r * Math.cos(acc);
        const p1y = cy + r * Math.sin(acc);
        const large = a > Math.PI ? 1 : 0;
        return {
          path:
            `M${cx} ${cy} L${p0x.toFixed(1)} ${p0y.toFixed(1)} ` +
            `A${r} ${r} 0 ${large} 1 ${p1x.toFixed(1)} ${p1y.toFixed(1)} Z`,
          color
        };
      });
      const legend = rows.map((row, i) => ({
        y: 8 + i * 19,
        color: colors[i],
        label: fit(row.label, Math.max(20, legendW - valueW - 14)),
        value: `${fmt(row.value)}${spec.unit}  ${Math.round((Math.max(0, row.value) / sum) * 100)}%`
      }));
      return {
        kind: 'pie',
        h: Math.max(d + 16, 8 + n * 19 + 8),
        cx,
        cy,
        r,
        full: n === 1,
        slices,
        legend
      };
    }

    if (spec.type === 'gantt') {
      const t0 = Math.min(...rows.map((r) => r.start ?? 0));
      const t1 = Math.max(...rows.map((r) => r.end ?? 0)) || t0 + 86400000;
      const x0 = labelW + 4;
      const x1 = w - 8;
      const span = t1 - t0 || 1;
      const px = (t: number) => x0 + ((t - t0) / span) * (x1 - x0);
      const mid = t0 + span / 2;
      return {
        kind: 'gantt',
        h: 8 + n * ROW + 22,
        labelW,
        bars: rows.map((r, i) => {
          const s = r.start ?? t0;
          const e = r.end ?? t1;
          return {
            y: 8 + i * ROW,
            x: px(s),
            w: Math.max(3, px(e) - px(s)),
            label: fit(r.label, labelW - 8)
          };
        }),
        ticks: [
          { x: x0, text: fmtDate(t0) },
          { x: px(mid), text: fmtDate(mid) },
          { x: x1, text: fmtDate(t1) }
        ]
      };
    }

    // progress
    const pctW = 40;
    const trackW = Math.max(20, w - labelW - pctW);
    const prow = rows.map((r, i) => {
      const total = r.total && r.total > 0 ? r.total : 100;
      const ratio = Math.min(1, Math.max(0, r.value / total));
      return {
        y: 8 + i * ROW,
        label: fit(r.label, labelW - 8),
        trackW,
        fillW: Math.max(2, ratio * trackW),
        pct: `${Math.round(ratio * 100)}%`,
        done: ratio >= 1
      };
    });
    return { kind: 'progress', h: 8 + n * ROW + 4, labelW, rows: prow };
  });

  const aria = $derived(`${spec.title || '图表'}（${spec.type}）`);
</script>

<div class="ch" bind:clientWidth={w} bind:this={root} role="img" aria-label={aria}>
  <!-- 头部常驻：没标题没图例时它只占一行给右边的按钮，否则按钮没地方放 -->
  <div class="ch-head">
    {#if spec.title}<div class="ch-title">{spec.title}</div>{/if}
    {#if view?.kind === 'line' && view.legend.length}
      <div class="ch-legend">
        {#each view.legend as l}
          <span class="lg"><i style="background: {l.color}"></i>{l.name}</span>
        {/each}
      </div>
    {/if}
    <button class="ch-act" onclick={save} disabled={busy} title="存成图片" aria-label="存成图片">
      <Icon name="save" size={12} />
    </button>
  </div>

  {#if view?.kind === 'bar'}
    <svg width={w} height={view.h} aria-hidden="true">
      {#each view.bars as b}
        <text class="lb" x={view.labelW - 8} y={b.y + ROW / 2 + 4} text-anchor="end">{b.label}</text>
        <rect
          class="fill"
          x={view.labelW}
          y={b.y + (ROW - BAR) / 2}
          width={b.w}
          height={BAR}
          rx="3"
          style:fill={b.color}
        />
        <text class="vl" x={view.labelW + b.w + 6} y={b.y + ROW / 2 + 4}>{b.value}</text>
      {/each}
    </svg>
  {:else if view?.kind === 'line'}
    <svg width={w} height={view.h} aria-hidden="true">
      {#each view.yTicks as t}
        <line class="grid" x1={view.x0} x2={w - 8} y1={t.y} y2={t.y} />
        <text class="ax" x={view.x0 - 6} y={t.y + 4} text-anchor="end">{t.text}</text>
      {/each}
      {#each view.lines as l}
        {#if l.area}<path class="area" d={l.area} />{/if}
        <path class="stroke" d={l.path} stroke={l.color} />
        {#each l.dots as p}
          <circle class="dot" cx={p.x} cy={p.y} r="2.6" fill={l.color} />
        {/each}
      {/each}
      {#each view.xTicks as t}
        <!-- 首尾两个标签靠边对齐，否则居中的文字会被 svg 边界裁掉（「11-24」显示成「11-2」） -->
        <text
          class="ax"
          x={t.x}
          y={view.h - 4}
          text-anchor={t.x <= view.x0 + 4 ? 'start' : t.x >= w - 10 ? 'end' : 'middle'}>{t.text}</text
        >
      {/each}
    </svg>
  {:else if view?.kind === 'pie'}
    <svg width={w} height={view.h} aria-hidden="true">
      {#if view.full}
        <circle cx={view.cx} cy={view.cy} r={view.r} fill={view.slices[0]?.color} />
      {:else}
        {#each view.slices as s}
          <path d={s.path} fill={s.color} />
        {/each}
      {/if}
      {#each view.legend as l}
        <rect x={view.cx + view.r + 8} y={l.y + 4} width="8" height="8" rx="2" fill={l.color} />
        <text class="lb" x={view.cx + view.r + 22} y={l.y + 11}>{l.label}</text>
        <text class="vl" x={w - 2} y={l.y + 11} text-anchor="end">{l.value}</text>
      {/each}
    </svg>
  {:else if view?.kind === 'gantt'}
    <svg width={w} height={view.h} aria-hidden="true">
      {#each view.bars as b}
        <text class="lb" x={view.labelW - 8} y={b.y + ROW / 2 + 4} text-anchor="end">{b.label}</text>
        <rect class="fill" x={b.x} y={b.y + (ROW - BAR) / 2} width={b.w} height={BAR} rx="3" />
      {/each}
      <line class="grid" x1={view.labelW + 4} x2={w - 8} y1={view.h - 16} y2={view.h - 16} />
      {#each view.ticks as t}
        <text
          class="ax"
          x={t.x}
          y={view.h - 4}
          text-anchor={t.x <= view.labelW + 6 ? 'start' : t.x >= w - 14 ? 'end' : 'middle'}>{t.text}</text
        >
      {/each}
    </svg>
  {:else if view?.kind === 'progress'}
    <svg width={w} height={view.h} aria-hidden="true">
      {#each view.rows as r}
        <text class="lb" x={view.labelW - 8} y={r.y + ROW / 2 + 4} text-anchor="end">{r.label}</text>
        <rect class="track" x={view.labelW} y={r.y + (ROW - 10) / 2} width={r.trackW} height="10" rx="5" />
        <rect
          class="fill"
          class:done={r.done}
          x={view.labelW}
          y={r.y + (ROW - 10) / 2}
          width={r.fillW}
          height="10"
          rx="5"
        />
        <text class="vl" x={w - 2} y={r.y + ROW / 2 + 4} text-anchor="end">{r.pct}</text>
      {/each}
    </svg>
  {/if}
</div>

<style>
  .ch {
    margin: 10px 0;
  }
  .ch-head {
    display: flex;
    align-items: center;
    gap: 10px;
    margin-bottom: 6px;
  }
  .ch-title {
    font-size: 12px;
    font-weight: 600;
    color: var(--color-text);
    /* 标题太长时自己截断，别把右边的按钮挤出去 */
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  /* 悬停才露出来：回复里每张图都挂个按钮太吵 */
  .ch-act {
    margin-left: auto;
    flex: none;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 18px;
    height: 18px;
    padding: 0;
    border: 0;
    border-radius: 4px;
    background: transparent;
    color: var(--color-text-muted);
    cursor: pointer;
    opacity: 0;
    transition: opacity 0.12s;
  }
  .ch:hover .ch-act,
  .ch-act:focus-visible {
    opacity: 1;
  }
  .ch-act:hover {
    background: var(--color-surface-sunken);
    color: var(--color-text);
  }
  .ch-act:disabled {
    opacity: 0.4;
    cursor: default;
  }
  .ch-legend {
    display: flex;
    gap: 10px;
    font-size: 11px;
    color: var(--color-text-muted);
  }
  .lg {
    display: inline-flex;
    align-items: center;
    gap: 4px;
  }
  .lg i {
    width: 8px;
    height: 8px;
    border-radius: 2px;
    display: inline-block;
  }
  svg {
    display: block;
  }
  text {
    font-size: 11px;
    font-family: var(--font-ui);
  }
  .lb {
    fill: var(--color-text-secondary);
  }
  .ax,
  .vl {
    fill: var(--color-text-muted);
  }
  .ax {
    font-size: 10px;
  }
  .fill {
    fill: var(--color-primary);
  }
  .fill.done {
    fill: var(--color-success);
  }
  .track {
    fill: var(--color-surface-sunken);
  }
  .grid {
    stroke: var(--color-border-weak);
    stroke-width: 1;
  }
  .area {
    fill: var(--color-primary-soft);
  }
  /* 颜色**必须**由 `stroke=` / `fill=` 属性给：CSS 规则会盖掉 SVG 的 presentation
     attribute，写在这里的话多序列就全变成同一种颜色。 */
  .stroke {
    fill: none;
    stroke-width: 2;
    stroke-linejoin: round;
    stroke-linecap: round;
  }
</style>
