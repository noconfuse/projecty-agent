/**
 * 动态面板「实体变更卡」的 diff 呈现规则（2026-11-24）。
 *
 * 从 `FeedPanel.svelte` 抽出来只为可测：这里不依赖 Svelte、不发请求，
 * 输入是审计日志已经 enrich 好的 `detail.diff_display`（UUID 已由后端换成名字）。
 * 只判断「谁算新增」；跨卡抽共同改动 / 批量折叠已按用户要求撤掉。
 */

export interface DiffRow {
  label: string;
  /** null = 只有新值（新建 / 追加），没有「旧」 */
  before: string | null;
  after: string;
  /** 正文类字段由后端渲染好的 HTML；有值就不再按 ` → ` 拆 */
  html: string | null;
  /** true = 不是「新增」，别给绿底和 `+` */
  neutral: boolean;
}

const EMPTY = new Set(['未设置', '（空）']);

/** 一条云端变更的逐字段 diff。 */
export function diffRows(detail: unknown): DiffRow[] {
  const d = (detail ?? {}) as Record<string, unknown>;
  const raw = Array.isArray(d.diff_display) ? (d.diff_display as unknown[]) : [];
  const out: DiffRow[] = [];
  for (const it of raw) {
    const o = (it ?? {}) as Record<string, unknown>;
    const label = String(o.label ?? '');
    const value = String(o.value ?? '');
    if (!value) continue;
    const html = typeof o.html === 'string' && o.html.trim() ? o.html : null;
    if (html) {
      out.push({ label, before: null, after: value, html, neutral: false });
      continue;
    }
    const i = value.indexOf(' → ');
    const before = i > 0 ? value.slice(0, i) : null;
    const after = i > 0 ? value.slice(i + 3) : value;
    // `+` 只表示「这里新增了一个值」：改动（有旧值）和「未设置」都不是新增，
    // 全刷绿底会让真正不同的信息淹没在一片绿里。
    const neutral = before !== null || EMPTY.has(after);
    out.push({ label, before, after, html: null, neutral });
  }
  return out;
}
