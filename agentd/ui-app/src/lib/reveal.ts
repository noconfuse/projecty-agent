// 内容入场：切会话 / 换文件时，让「内容根节点」淡入一次。
//
// 为什么用 WAAPI 而不是 CSS 类：这些内容根节点是**常驻**的（滚动位置、iframe、
// CodeMirror 实例、xterm 都得留着），既不能 `{#key}` 重建，也不该靠
// 「移除类 → 强制重排 → 加回」重播动画。`el.animate()` 每调一次就是一份新动画，
// 天然重播，且不碰 DOM 结构。
//
// 只动 opacity：不重排、不改变元素尺寸，也不会像 translate/scale 那样在动画期间
// 成为后代 `position: fixed` 浮层的包含块（desktop.css ⑥ 踩过这个坑）。
// 时长读 `--motion-base` / `--motion-fast`，令牌只在 desktop.css 一份。
// `prefers-reduced-motion: reduce` 直接不播 —— 跟全站那四个 `.pj-in-*` 同一个开关。

const ID = 'pj-content-reveal';
const EASE = 'cubic-bezier(0.2, 0.8, 0.2, 1)';

function duration(token: string, fallback: number): number {
  const raw = getComputedStyle(document.documentElement).getPropertyValue(token).trim();
  // 令牌可能是 `200ms`，也可能是裸数字；只认数值，坏值走兜底。
  const n = parseFloat(raw);
  if (!Number.isFinite(n)) return fallback;
  return raw.endsWith('s') && !raw.endsWith('ms') ? n * 1000 : n;
}

/** `short` 给 loading 用：占位出现得快，内容出现得柔。 */
export function playReveal(el: HTMLElement | null, short = false): void {
  if (!el || typeof el.animate !== 'function') return;
  if (window.matchMedia?.('(prefers-reduced-motion: reduce)').matches) return;
  // 上一次还没播完就又换了内容：取消旧的，别让两段 opacity 叠出忽明忽暗。
  for (const a of el.getAnimations()) if (a.id === ID) a.cancel();
  const anim = el.animate([{ opacity: 0 }, { opacity: 1 }], {
    duration: duration(short ? '--motion-fast' : '--motion-base', short ? 120 : 200),
    easing: EASE
  });
  anim.id = ID;
}
