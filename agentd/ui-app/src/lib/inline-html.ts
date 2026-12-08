// 正文流式渲染的纯逻辑：把「正在逐字生长的尾块」的块级标签剥掉、保留行内格式。
// 单独成文件、零依赖（连 Svelte / $lib 都不 import），让 node --experimental-strip-types
// 能直接单测 —— 同 `chart.ts` 的约定。
//
// 为什么需要（2026-11-22 用户报「流式期间正文全是字符串、跑完才格式化」）：
// 之前为了让半截 markdown 的块结构跳变不带着贴底滚动抖（`d93ac28`），把整行正文在
// running 期间一律降级成纯文本 —— 代价是连写完的段落都没有 markdown 格式。抖动的根源
// 其实只有尾块：`## `→`<h2>`、`- `→`<ul>`、未闭合 ``` →`<pre>`，块类型一变高度就跳。
// 已完成的块由 `htmlBlocks` 稳定前缀兜着，字符串不变、DOM 不重建，根本不抖。
// 所以只处理尾块：剥掉块级标签 ⇒ 块类型跳变被吸收、高度只随文字单调增长；行内格式
// （strong / em / code / a / del / img …）照常保留 ⇒ 用户看到的是带格式的正文，不是
// `**加粗**` 这种裸 markdown。这一块停止生长后自动切回完整 html，块级格式补齐。

/// 生长中尾块要剥掉的**块级标签**。全剥 ⇒ 半截 markdown 从 `<p>` 跳成 `<h2>`/`<ul>`/
/// `<pre>` 时不再有块类型/高度突变，贴底不抖；行内标签不在表里 ⇒ 格式照常保留。
/// ⚠️ `pre` 必须在表里：未闭合 ``` 塌成 pre 也是抖动源。
/// 导出给 `inline-html.test.ts` 锁住这份边界（勿把行内标签加进来）。
export const INLINE_STRIP_BLOCK_TAGS = new Set([
  'P',
  'H1',
  'H2',
  'H3',
  'H4',
  'H5',
  'H6',
  'UL',
  'OL',
  'LI',
  'BLOCKQUOTE',
  'PRE',
  'TABLE',
  'THEAD',
  'TBODY',
  'TFOOT',
  'TR',
  'TH',
  'TD',
  'DL',
  'DT',
  'DD',
  'DIV',
  'SECTION',
  'ARTICLE',
  'HR'
]);

export function inlineOnlyHtml(html: string): string {
  if (!html) return '';
  const doc = new DOMParser().parseFromString(html, 'text/html');
  const blocks = Array.from(doc.body.querySelectorAll('*')).filter((el) =>
    INLINE_STRIP_BLOCK_TAGS.has(el.tagName)
  );
  // querySelectorAll 是静态快照，且从外往里 replace 后子节点已挂到父级，仍在新树里。
  for (const el of blocks) el.replaceWith(...Array.from(el.childNodes));
  return doc.body.innerHTML;
}
