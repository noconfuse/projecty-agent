// 「会边流边长的可滚块」的统一外壳 —— 一处，不是每块各修各的。
//
// 为什么必须有这一处：这两道护栏以前靠每块自己在 class 上挂 `.stream-body`（定义确实只在
// `desktop.css` 一份，但**挂不挂由各个组件自己记得**）。2026-11-04 用户连着报「执行中把思考
// 展开，里面不停重排」「read_skill 的结果那块也在不停重排」—— 缺的就是这两道护栏，而工具
// 那几块（参数 / 结果 / 错误）从一开始就没挂：
// · `scrollbar-gutter: stable` —— 自定义滚动条（`desktop.css` 里全局 `width: 5px`）会占版面，
//   内容一涨过 `max-height` 条就冒出来，内容宽当场少 5px，里面**每一行重新折一次**；
//   槽位常驻，宽度自始至终只有一个值（实测：同一浏览器 200px 的块，有条和没条差 5px）。
// · `overflow-anchor: none` —— 浏览器自带的滚动锚定和我们自己在 ResizeObserver 里的钉底
//   **各补一遍**，同一次增长被补两次就是肉眼看到的来回跳。
// 挂上动作 = 自动带类，新写的块不可能漏；护栏的定义仍然只有 `desktop.css` 那一份。
//
// 顺带管「跟着最新内容滚」：交给 `$lib/stick`（全应用唯一一份贴底判据）。这里只负责
// 告诉它「内容容器是谁」和「滚动容器自己也会变高」。
import { createStick, type Stick } from '$lib/stick';

const GUARD = 'stream-body';

export function streamBody(
  node: HTMLElement,
  opts: { pin?: boolean; threshold?: number; onstick?: (s: Stick) => void } = {}
) {
  node.classList.add(GUARD);
  if (opts.pin === false) return { destroy() {} };

  // 观察的是**内部内容容器**：内容边流边长，变化都体现在它身上。
  // 容器自己由 `createStick` 观察 —— 展开动画、窗口缩放只改容器高度，内层一行没变。
  const inner = node.firstElementChild;
  const stick = createStick(node, { threshold: opts.threshold ?? 8 });
  if (inner) stick.observe(inner);
  // 句柄交出去：内部内容会整块换掉的容器（日志 `<pre>`、feed 链）要在换的时机自己
  // 重新 `observe`，或者读 `pinned` / 调 `pin()` —— 创建和销毁仍只有这一条路。
  opts.onstick?.(stick);

  return {
    destroy() {
      stick.destroy();
    }
  };
}
