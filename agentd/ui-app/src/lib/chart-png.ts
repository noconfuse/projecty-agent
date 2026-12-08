// 图表「存成图片」：SVG ⇒ PNG。
//
// 为什么单独一个文件（2026-10-29）：
//   · `Chart.svelte` 只管画，落盘那套（样式烘焙、canvas、文件名）跟布局无关；
//   · 抽出来才能在没有会话、没有后端的情况下单独验证 —— 组件里没法测。
//
// ⚠️ 这里**只碰 DOM**，不 import Svelte，也不 import 任何 store。
//
// ⚠️ 为什么不走 `<a download>`：桌面壳 `gui.rs` 里那个 WKWebView 没有 navigation delegate，
//    没有下载通道 —— `download` 属性和 `blob:` 导航都是**静默失败**，点了什么都不会发生。
//    所以只负责产出 data URL，落盘交给 `/api/fs/write-binary`。

/** 把**算好的**样式抄成内联属性，返回可以独立成立的 SVG 文本。 */
export function bakeStyles(src: SVGSVGElement): string {
  const clone = src.cloneNode(true) as SVGSVGElement;
  clone.setAttribute('xmlns', 'http://www.w3.org/2000/svg');
  const from = src.querySelectorAll('*');
  const to = clone.querySelectorAll('*');
  const props = [
    'fill',
    'stroke',
    'stroke-width',
    'stroke-linejoin',
    'stroke-linecap',
    'opacity',
    'font-size',
    'font-family',
    'font-weight',
    'text-anchor'
  ];
  for (let i = 0; i < from.length; i++) {
    const cs = getComputedStyle(from[i]);
    const el = to[i] as SVGElement;
    for (const p of props) {
      const v = cs.getPropertyValue(p);
      if (v) el.style.setProperty(p, v);
    }
  }
  return new XMLSerializer().serializeToString(clone);
}

/**
 * SVG ⇒ PNG 的 data URL。
 *
 * - **必须烘焙样式**：`<svg>` 一旦被序列化成独立文档（或变成 `<img>` 的 src）就不再属于
 *   本文档，里面的 `var(--color-primary)` 全部失效 —— 不抄的话导出的图是一坨黑。
 * - **2 倍像素**：1 倍贴进 Word / 企微再一缩放就糊。
 * - **铺底色**：SVG 自己是透明的，透明底贴进浅色文档会让浅色文字直接消失。
 */
export async function svgToPngDataUrl(src: SVGSVGElement, scale = 2): Promise<string> {
  const r = src.getBoundingClientRect();
  const w = Math.max(1, Math.round(r.width));
  const h = Math.max(1, Math.round(r.height));
  const url = URL.createObjectURL(
    new Blob([bakeStyles(src)], { type: 'image/svg+xml;charset=utf-8' })
  );
  try {
    const img = new Image();
    await new Promise<void>((ok, no) => {
      img.onload = () => ok();
      img.onerror = () => no(new Error('这张图渲染不出来'));
      img.src = url;
    });
    const cv = document.createElement('canvas');
    cv.width = w * scale;
    cv.height = h * scale;
    const ctx = cv.getContext('2d');
    if (!ctx) throw new Error('画布开不出来');
    // 主题底色跟着 html 上的 `data-theme` 走，跟屏幕上看到的一致
    const bg = getComputedStyle(document.documentElement).getPropertyValue('--color-bg').trim();
    ctx.fillStyle = bg || '#ffffff';
    ctx.fillRect(0, 0, cv.width, cv.height);
    ctx.setTransform(scale, 0, 0, scale, 0, 0);
    ctx.drawImage(img, 0, 0, w, h);
    return cv.toDataURL('image/png');
  } finally {
    URL.revokeObjectURL(url);
  }
}

/** 文件名：标题去掉路径非法字符（`/` `:` 这些在 mac 上会被当成分隔符）。 */
export function chartFileName(title: string): string {
  const raw = (title || '图表')
    .replace(/[\\/:*?"<>|\u0000-\u001f]/g, '-')
    .replace(/\s+/g, ' ')
    .trim();
  return `${(raw || '图表').slice(0, 40)}.png`;
}
