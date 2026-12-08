// 工作台布局:三栏宽度、左栏显隐、右栏最大化。
//
// ⚠️ 必须是 `.svelte.ts` 才能用 runes。
// 持久化策略:宽度/显隐/最大化都记 localStorage(下次打开保持原样),对齐 Notion 的体感。

const LS = {
  leftWidth: 'projecty.app.layout.leftWidth',
  rightWidth: 'projecty.app.layout.rightWidth',
  leftOpen: 'projecty.app.layout.leftOpen',
  rightOpen: 'projecty.app.layout.rightOpen',
  rightMax: 'projecty.app.layout.rightMax'
} as const;

// 宽度钳制范围(px)
export const LEFT_MIN = 180;
export const LEFT_MAX = 480;
/// 右栏只限**最小**宽（2026-10-21 用户：「右侧栏只需要限制最小宽度」—— 想看宽点就拖多宽，
/// 别再钉一个 760 的上限）。拖动的天花板由「中栏最小宽」在 `dragHandle` 里卡（见下）。
export const RIGHT_MIN = 260;
/// 中栏最小宽度 —— 拖到这儿就不让再拖了(保证对话区永远可用)。
/// 2026-10-21 用户：「中间对话栏限制一个最小宽度（小一点）」，360 → 300。
export const CENTER_MIN = 300;

function readNum(key: string, fallback: number): number {
  try {
    const v = Number(localStorage.getItem(key));
    return Number.isFinite(v) && v > 0 ? v : fallback;
  } catch {
    return fallback;
  }
}

function readBool(key: string, fallback: boolean): boolean {
  try {
    const v = localStorage.getItem(key);
    return v === null ? fallback : v === '1';
  } catch {
    return fallback;
  }
}

export const layout = $state<{
  leftWidth: number;
  rightWidth: number;
  leftOpen: boolean;
  /// 右栏收起来（宽度 0，跟左栏同一套过渡）。
  /// ⚠️ 跟 `rightMax` 是两件事：`rightMax` 是「盖满工作区」，这个是「藏起来」。
  rightOpen: boolean;
  /// 右栏占满整个工作区(中栏和左栏都被盖住)—— Notion 的「侧栏全屏」那种
  rightMax: boolean;
}>({
  leftWidth: readNum(LS.leftWidth, 240),
  // 右栏默认调宽（用户 2026-10-20）：原来 360 摆下「代码变更」的 diff 两列行号就挤，
  // 420 是「tab 条 + 内容」都不局促的最低线。⚠️ 只改**首次**fallback —— 用户拖过的
  // 记在 localStorage 里，`readNum` 有值就不再走这个数。
  rightWidth: readNum(LS.rightWidth, 420),
  leftOpen: readBool(LS.leftOpen, true),
  // 右栏**默认关**（用户 2026-10-20）：进来是中栏对话为主的布局，要看面板再手动开。
  // 用户拖开过一次就记住，下次保持原样（`readBool` 有记忆就不再走 fallback）。
  rightOpen: readBool(LS.rightOpen, false),
  rightMax: false
});

/// 拖动中:宽度过渡必须临时关掉,否则把手跟手会滞后半拍。
/// `edge` 给「拖动期间内容钉住」用（+page.svelte）—— 拖动改变的不只是被拖栏，
/// 中栏盒子跟着变，长对话流 / diff 几千个文本盒每帧全部重新折行（Web Inspector
/// 实测：单帧 ~2050 条 paint、layout 42ms、composite 30–105ms，帧率掉到 8–15fps）。
/// 拖动中各栏内容宽度钉在起点值（只动盒子、裁切不重排），松手一次性落位。
export const dragging = $state({
  active: false,
  edge: null as 'left' | 'right' | null
});

function persist(key: string, v: number | boolean) {
  try {
    localStorage.setItem(key, typeof v === 'boolean' ? (v ? '1' : '0') : String(Math.round(v)));
  } catch {}
}

export function setLeftWidth(w: number) {
  layout.leftWidth = Math.min(LEFT_MAX, Math.max(LEFT_MIN, Math.round(w)));
}

export function setRightWidth(w: number) {
  // 只卡最小宽，没有上限 —— 上限由「中栏最小宽」在 dragHandle 里按当时窗口宽现算。
  layout.rightWidth = Math.max(RIGHT_MIN, Math.round(w));
}

/// 折叠 / 最大化时的「中栏内容钉住」宽度（px）；null = 不钉住。
/// 跟拖动分栏条同一招（见 +page.svelte 的 dragSnap）：收放右栏走 240ms 宽度过渡，
/// 中栏盒子跟着逐帧变宽。若内容 100% 跟着变，长会话的几百个 .turn 每帧重新折行 +
/// stick 的 ResizeObserver 贴底反馈环 —— Web Inspector 实测一次点击 600~900ms 卡顿、
/// 238 次 RO 回调 + 238 个 rAF + 全宽 forced-layout（2026-11-18 用户报）。
/// 过渡期间把内容宽度钉在起点（盒子照常伸缩、内容被裁切不重排），过渡结束一次性落位。
export const layoutPin = $state<{ center: number | null }>({ center: null });

/// 中栏盒子由工作台注册进来，折叠那一下同步读它的当前真实宽度做快照
/// （onclick 里读，赶在 Svelte 把新宽度写进 DOM 之前）。
let pinHostNode: HTMLElement | null = null;
export function registerPinHost(node: HTMLElement | null) {
  pinHostNode = node;
}

let foldTimer: ReturnType<typeof setTimeout> | null = null;
function pinchForFold() {
  // 连点：过渡还没走完时别重读宽度（那一刻盒子是过渡中间值，钉住会跳变）——
  // 沿用第一次的快照，只把释放时机顺延。
  if (layoutPin.center === null) {
    const w = pinHostNode?.offsetWidth ?? 0;
    layoutPin.center = w > 0 ? w : null;
  }
  if (foldTimer) clearTimeout(foldTimer);
  // --motion-slow = 240ms；留一帧余量再放钉住，让内容一次性重排到新宽度
  foldTimer = setTimeout(() => {
    layoutPin.center = null;
    foldTimer = null;
  }, 280);
}

export function toggleLeft() {
  pinchForFold();
  layout.leftOpen = !layout.leftOpen;
  persist(LS.leftOpen, layout.leftOpen);
}

export function toggleRight() {
  pinchForFold();
  layout.rightOpen = !layout.rightOpen;
  persist(LS.rightOpen, layout.rightOpen);
  // 展开时顺带退出「最大化」—— 不然宽度算不出来（最大化是按铺满算的）
  if (layout.rightOpen) layout.rightMax = false;
}

export function toggleRightMax() {
  pinchForFold();
  layout.rightMax = !layout.rightMax;
  persist(LS.rightMax, layout.rightMax);
}

/// 拖拽把手。`edge` 决定往哪边算:左栏把手在右缘(往右拖 = 变宽),
/// 右栏把手在左缘(往左拖 = 变宽)。
/// ⚠️ 用 `pointerdown` + `setPointerCapture`,不用 window 监听(拖到 iframe 上也不断)。
/// ⚠️ `pointermove` **按帧合并**:高轮询鼠标(125–1000Hz)的事件率远高于帧率,而每个
///    事件都会触发全页级联(宽度状态 → 各栏 style → 所有面板的 ResizeObserver,
///    里面躺着 xterm fit / tab 克隆测量这种重活)。事件来一个跑一遍,主线程被压死,
///    输入事件反而被丢 —— 这就是「拖动卡、丢事件」的根源。这里只记最后位置,
///    rAF 里一次应用;最后一次位置在松手时兜底落掉(rAF 可能还没来得及跑)。
export function dragHandle(node: HTMLElement, edge: 'left' | 'right') {
  let startX = 0;
  let startW = 0;
  let maxAllowed = 0;
  let active = false;
  let pendingX: number | null = null;
  let raf = 0;

  function apply(x: number) {
    const dx = x - startX;
    if (edge === 'left') {
      setLeftWidth(Math.min(startW + dx, maxAllowed));
    } else {
      setRightWidth(Math.min(startW - dx, maxAllowed));
    }
  }

  function onDown(e: PointerEvent) {
    active = true;
    dragging.active = true;
    dragging.edge = edge;
    startX = e.clientX;
    startW = edge === 'left' ? layout.leftWidth : layout.rightWidth;
    // ⚠️ 中栏最小宽度门禁的「天花板」必须在**拖动开始时算一次锁住** —— 它依赖另一侧栏的宽度。
    //    之前在 onMove 里用「当前 rightWidth」现算 centerW：往左拖（右栏变窄）⇒ centerW 变大 ⇒
    //    maxAllowed 跟着变大 ⇒ 宽度又弹回去，下一帧又变小……宽度在两值间振荡 = 抖动；
    //    松手重拖时 startW 已是被挤过的值，又能再往左挤一段（2026-10-21 用户报）。
    //    右栏往左拖 = 右栏变宽挤中栏，其天花板 = 窗口宽 − 左栏 − 中栏最小宽，拖动期间这三者都不变。
    const otherW = edge === 'left' ? (layout.rightMax ? 0 : layout.rightWidth) : layout.leftWidth;
    maxAllowed = Math.max(0, window.innerWidth - otherW - CENTER_MIN);
    // 存的宽度可能超过当前窗口允许的上限（窗口缩小过）⇒ 从「实际显示值」起拖，
    // 否则前几十像素是死区：把手动了、宽度不变。
    startW = Math.min(startW, maxAllowed);
    node.setPointerCapture(e.pointerId);
    document.body.style.cursor = 'col-resize';
    // 拖拽防选中走 CSS 类（WKWebView 不认 style.userSelect，见 globals.css `wb-noselect`）。
    document.body.classList.add('wb-noselect');
    e.preventDefault();
  }

  function onMove(e: PointerEvent) {
    if (!active) return;
    pendingX = e.clientX;
    if (!raf) raf = requestAnimationFrame(() => {
      raf = 0;
      if (pendingX !== null) {
        const x = pendingX;
        pendingX = null;
        apply(x);
      }
    });
  }

  function onUp(e: PointerEvent) {
    if (!active) return;
    // 帧里攒的最后一次位置先落掉（松手那一下可能赶在 rAF 前面）。
    if (raf) {
      cancelAnimationFrame(raf);
      raf = 0;
    }
    if (pendingX !== null) {
      const x = pendingX;
      pendingX = null;
      apply(x);
    }
    active = false;
    dragging.active = false;
    dragging.edge = null;
    try {
      node.releasePointerCapture(e.pointerId);
    } catch {}
    document.body.style.cursor = '';
    document.body.classList.remove('wb-noselect');
    // ⚠️ 宽度**只在松手时落盘一次**。原来 setLeftWidth/setRightWidth 每次调用都
    //    `localStorage.setItem`（同步 I/O）—— 拖动中每帧写盘，纯烧；最终值才是要记的。
    persist(edge === 'left' ? LS.leftWidth : LS.rightWidth, edge === 'left' ? layout.leftWidth : layout.rightWidth);
  }

  node.addEventListener('pointerdown', onDown);
  node.addEventListener('pointermove', onMove);
  node.addEventListener('pointerup', onUp);
  node.addEventListener('pointercancel', onUp);

  return {
    destroy() {
      if (raf) cancelAnimationFrame(raf);
      node.removeEventListener('pointerdown', onDown);
      node.removeEventListener('pointermove', onMove);
      node.removeEventListener('pointerup', onUp);
      node.removeEventListener('pointercancel', onUp);
    }
  };
}
