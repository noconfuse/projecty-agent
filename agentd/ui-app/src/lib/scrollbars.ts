/// 滚动条「悬停才显形」—— 只点亮鼠标**当下所在的那一个**可滚容器。
///
/// 为什么不用 CSS `:hover`：`:hover` 对祖先同时成立。对话流本身是一根滚动条，里面套着
/// 限高的思考块（第二根）时，指针一进思考块，内层和整列会同时亮起两根条 —— 正是要消掉的
/// 观感（2026-10-24 用户）。所以这里沿目标往上找**最深的**那个真的能滚的元素，只给它挂
/// `.sb-hover`，样式在 `globals.css`。
const CLS = 'sb-hover';

function deepestScroller(target: EventTarget | null): HTMLElement | null {
  let el = target instanceof Element ? target : null;
  while (el) {
    if (el instanceof HTMLElement) {
      const cs = getComputedStyle(el);
      const canY =
        (cs.overflowY === 'auto' || cs.overflowY === 'scroll') && el.scrollHeight > el.clientHeight + 1;
      const canX =
        (cs.overflowX === 'auto' || cs.overflowX === 'scroll') && el.scrollWidth > el.clientWidth + 1;
      if (canY || canX) return el;
    }
    el = el.parentElement;
  }
  return null;
}

/// 挂全局监听，返回卸载函数（给 `onMount` 的返回值直接用）。
export function trackScrollbarHover(): () => void {
  let cur: HTMLElement | null = null;

  const sync = (target: EventTarget | null) => {
    const next = deepestScroller(target);
    if (next === cur) return;
    cur?.classList.remove(CLS);
    cur = next;
    cur?.classList.add(CLS);
  };

  const over = (e: PointerEvent) => sync(e.target);
  const leave = () => sync(null);

  window.addEventListener('pointerover', over, { capture: true, passive: true });
  // 按下时补一次：浮层里指针不动直接点滚动条 / 拖滚动条的情况
  window.addEventListener('pointerdown', over, { capture: true, passive: true });
  document.documentElement.addEventListener('pointerleave', leave);

  return () => {
    window.removeEventListener('pointerover', over, true);
    window.removeEventListener('pointerdown', over, true);
    document.documentElement.removeEventListener('pointerleave', leave);
    sync(null);
  };
}
