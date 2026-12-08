// 「贴底」的唯一实现 —— 中栏对话、思考/工具块（`streamBody`）、feed 链共用这一份。
//
// 逻辑就一条（2026-11-16 用户拍板，替换掉之前的「满过记忆 + 排版两态」那套）：
//
//   · 内容自然从上往下排，stick 只管「跟不跟着滚」；
//   · 内容变化（ResizeObserver）且正在跟随 ⇒ 下一帧贴底；
//   · 用户往上滚（滚轮 / 触控上拖 / PageUp·Home·↑ / 拖滚动条）⇒ 中断跟随；
//   · 用户滚回底部 ⇒ 恢复跟随。
//
// 「用户往上滚」的判据只有一条不等式：**scrollTop 在变小、且距底距离在变大**。
// 这一条天然豁免了所有「不是用户」的位移：
//   · 我们自己贴底写入的 scroll —— `ownTop` 匹配，直接忽略；
//   · 流式输出把内容撑长（scrollTop 没动，gap 变大）—— top 没变小，不算；
//   · 折叠 / 窗口放大时浏览器把 scrollTop 夹小（gap 也变小）—— gap 没变大，不算。
// 以前为这些场景各打的补丁（尺寸比对、时间窗、满过记忆）全被这条不等式吃掉了。

export interface Stick {
  /// 当前是不是「跟着最新内容」
  readonly pinned: boolean;
  /// 恢复跟随（下一帧对到底边）
  pin(): void;
  /// 中断跟随（程序要跳走时用；用户的手势不用调这个）
  release(): void;
  /// 切会话 / 换视图时重置：恢复跟随，几何基线按当前值重建。
  reset(): void;
  /// 观察一块会长高的内容（每轮 `.turn`、流式块的内层）
  observe(el: Element): void;
  unobserve(el: Element): void;
  destroy(): void;
}

export function createStick(
  node: HTMLElement,
  opts: { threshold?: number; onchange?: (s: { pinned: boolean }) => void } = {}
): Stick {
  /// 距底多少像素以内算「还在底部」（中栏 40：吐字时正文悬在底边上方一截；
  /// 思考块 8：它只有一两行空间，差一点都不该算贴底）
  const threshold = opts.threshold ?? 40;
  const onchange = opts.onchange;

  let pinned = true;
  let dead = false;
  let raf = 0;
  /// 我们刚写入的 `scrollTop`：紧随其后的那条 scroll 事件不是用户的意思。
  let ownTop = -1;
  /// 上一次 scroll 事件看到的 scrollTop 和距底距离 —— 「往上滚」的比对基线。
  let lastTop = node.scrollTop;
  let lastGap = Math.max(0, node.scrollHeight - node.scrollTop - node.clientHeight);

  const gap = () => Math.max(0, node.scrollHeight - node.scrollTop - node.clientHeight);

  const setPinned = (v: boolean) => {
    if (pinned === v || dead) return;
    pinned = v;
    onchange?.({ pinned });
  };

  const pinNow = () => {
    if (!pinned || dead) return;
    // 已经在底边就别写：写同值不派发 scroll，`ownTop` 会留成陈值。
    if (gap() <= 1) return;
    node.scrollTop = node.scrollHeight;
    ownTop = node.scrollTop;
    lastTop = ownTop;
    lastGap = 0;
  };

  const schedulePin = () => {
    if (raf || dead) return;
    raf = requestAnimationFrame(() => {
      raf = 0;
      pinNow();
    });
  };

  const onScroll = () => {
    if (dead) return;
    // 程序刚写入的滚动（贴底）：不是用户的意思，忽略；写入后内容又长了一截也照样豁免
    // （那一刻 scrollTop 还是写入值），下一帧 ResizeObserver 会再贴。
    if (ownTop >= 0 && Math.abs(node.scrollTop - ownTop) <= 2) {
      lastTop = node.scrollTop;
      lastGap = gap();
      return;
    }
    ownTop = -1;
    const top = node.scrollTop;
    const g = gap();
    if (g < threshold) {
      // 在底边 = 用户滚回来了（或本来就在）→ 跟随
      setPinned(true);
    } else if (top < lastTop && g > lastGap) {
      // scrollTop 在变小、距底在变大 = 用户在看历史 → 中断
      setPinned(false);
    }
    // 其余位移（内容自己变长、折叠/放大时的 clamp、往下滚但没到底）都不改变意图。
    lastTop = top;
    lastGap = g;
  };

  // ── 明确的「用户想看历史」手势，不等 scroll 事件 ──
  const onWheel = (e: WheelEvent) => {
    if (e.deltaY < 0) setPinned(false);
  };
  let touchY = 0;
  const onTouchStart = (e: TouchEvent) => {
    touchY = e.touches[0]?.clientY ?? 0;
  };
  const onTouchMove = (e: TouchEvent) => {
    const y = e.touches[0]?.clientY ?? 0;
    // 手指往下拖 = 内容往上走 = 用户在看历史
    if (y > touchY + 2) setPinned(false);
    touchY = y;
  };
  const onKey = (e: KeyboardEvent) => {
    if (e.key === 'PageUp' || e.key === 'Home' || e.key === 'ArrowUp') setPinned(false);
  };

  // 容器自己变高 / 观察的内容变长都从这走：跟随中就下一帧贴底。
  const ro = new ResizeObserver(() => schedulePin());
  ro.observe(node);
  // 窗口 resize 的兜底：WKWebView 里 RO 偶尔晚一拍，主动再贴一次。
  const onResize = () => {
    if (!dead) schedulePin();
  };
  window.addEventListener('resize', onResize);

  node.addEventListener('scroll', onScroll, { passive: true });
  node.addEventListener('wheel', onWheel, { passive: true });
  node.addEventListener('touchstart', onTouchStart, { passive: true });
  node.addEventListener('touchmove', onTouchMove, { passive: true });
  node.addEventListener('keydown', onKey);

  // 首帧内容可能还没来（高度 0）：先排一次，内容到了 ResizeObserver 会再来。
  schedulePin();

  return {
    get pinned() {
      return pinned;
    },
    pin() {
      setPinned(true);
      schedulePin();
    },
    release() {
      setPinned(false);
    },
    reset() {
      pinned = true;
      ownTop = -1;
      lastTop = node.scrollTop;
      lastGap = gap();
      onchange?.({ pinned });
      schedulePin();
    },
    observe(el: Element) {
      if (!dead) ro.observe(el);
    },
    unobserve(el: Element) {
      if (!dead) ro.unobserve(el);
    },
    destroy() {
      dead = true;
      if (raf) cancelAnimationFrame(raf);
      ro.disconnect();
      window.removeEventListener('resize', onResize);
      node.removeEventListener('scroll', onScroll);
      node.removeEventListener('wheel', onWheel);
      node.removeEventListener('touchstart', onTouchStart);
      node.removeEventListener('touchmove', onTouchMove);
      node.removeEventListener('keydown', onKey);
    }
  };
}
