// 「贴底」不变量的回归防线 —— `$lib/stick` 是全应用唯一的贴底判据，历史上有过
// 连环回归（全屏跑顶 / 思考块滚停 / 切回前台卡死 / 放大窗口贴底丢失），每次都是
// 人肉复现 + 几何启发式补丁。这份矩阵把每条行为锁住：改 stick.ts 先跑 `npm test`。
//
// 2026-11-16 用户拍板把模型简化成一条状态机：内容变化且在底部就跟随；往上滚就中断；
// 滚回底部就恢复。「往上滚」的判据 = scrollTop 变小 **且** 距底距离变大 —— 矩阵里
// 每个历史翻车场景都对应这条不等式的一个豁免分支。
//
// 为什么不用浏览器 DOM：贴底翻车的根源全是**时序**（scroll 事件先于 ResizeObserver、
// 程序写入的 scroll 事件紧随其后），fake node 能精确控制几何值和事件派发顺序，
// 比 happy-dom 更接近「可控的复现装置」。零依赖：node --experimental-strip-types 直跑。
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createStick, type Stick } from './stick.ts';

// ── 环境桩 ──────────────────────────────────────────────────────────────
// stick.ts 只碰这些全局：ResizeObserver / requestAnimationFrame / window / performance。
type Listener = (ev?: unknown) => void;

/// ResizeObserver 桩：记录观察目标，测试用 `fire()` 手动喂 entries（控制时序的关键）。
class ROStub {
  static instances: ROStub[] = [];
  cb: (entries: { target: unknown }[]) => void;
  constructor(cb: (entries: { target: unknown }[]) => void) {
    this.cb = cb;
    ROStub.instances.push(this);
  }
  observe() {}
  unobserve() {}
  disconnect() {}
  fire(...targets: unknown[]) {
    this.cb(targets.map((t) => ({ target: t })));
  }
}
globalThis.ResizeObserver = ROStub as unknown as typeof ResizeObserver;

/// rAF 桩：手动 flush —— stick 的贴底全部发生在 rAF 里，flush 就是「下一帧」。
let rafQ: (() => void)[] = [];
globalThis.requestAnimationFrame = ((f: () => void) => (rafQ.push(f), rafQ.length)) as typeof requestAnimationFrame;
globalThis.cancelAnimationFrame = (() => {}) as typeof cancelAnimationFrame;
function flushFrame() {
  const q = rafQ;
  rafQ = [];
  for (const f of q) f();
}
/// 两帧：跨 rAF 的兜底路径。
function flushTwoFrames() {
  flushFrame();
  flushFrame();
}

/// window 桩：stick 只挂 window resize（本矩阵用 RO 模拟容器变化，window 侧保持静默）。
(globalThis as { window?: unknown }).window = {
  addEventListener() {},
  removeEventListener() {}
};

// ── fake 滚动节点 ───────────────────────────────────────────────────────
/// 精确可控的几何 + 可派发的事件。`setScrollRaw` = 浏览器/用户的滚动（不记入写入）。
function makeNode(w = 800, h = 600, content = 600) {
  const listeners = new Map<string, Listener[]>();
  let st = 0;
  const n = {
    clientWidth: w,
    clientHeight: h,
    scrollHeight: content,
    scrollTopWrites: [] as number[],
    dispatch(type: string, ev?: unknown) {
      for (const f of listeners.get(type) ?? []) f(ev);
    },
    /// 浏览器/用户滚动：改值 + 派事件，但不记入「程序写入」。
    setScrollRaw(v: number, dispatch = true) {
      const max = Math.max(0, n.scrollHeight - n.clientHeight);
      st = Math.min(Math.max(0, v), max);
      if (dispatch) n.dispatch('scroll');
    },
    addEventListener(type: string, f: Listener) {
      const arr = listeners.get(type) ?? [];
      arr.push(f);
      listeners.set(type, arr);
    },
    removeEventListener(type: string, f: Listener) {
      listeners.set(type, (listeners.get(type) ?? []).filter((x) => x !== f));
    }
  } as unknown as {
    clientWidth: number;
    clientHeight: number;
    scrollHeight: number;
    scrollTop: number;
    scrollTopWrites: number[];
    dispatch: (type: string, ev?: unknown) => void;
    setScrollRaw: (v: number, dispatch?: boolean) => void;
    addEventListener: (type: string, f: Listener) => void;
    removeEventListener: (type: string, f: Listener) => void;
  };
  Object.defineProperty(n, 'scrollTop', {
    get: () => st,
    set: (v: number) => {
      const max = Math.max(0, n.scrollHeight - n.clientHeight);
      st = Math.min(Math.max(0, v), max);
      n.scrollTopWrites.push(st);
    }
  });
  return n;
}

// ── 行为矩阵 ────────────────────────────────────────────────────────────

test('内容不满视口：不写 scrollTop，pinned 保持跟随', () => {
  const n = makeNode(800, 600, 600);
  const s = createStick(n as unknown as HTMLElement, {});
  flushTwoFrames();
  assert.deepEqual(n.scrollTopWrites, [], '短内容没有可滚的量，不该有写入');
  assert.equal(s.pinned, true, '初始 = 跟随');
  s.destroy();
});

test('内容长过视口：RO 一响就贴底', () => {
  const n = makeNode(800, 600, 2000);
  const s = createStick(n as unknown as HTMLElement, {});
  const ro = ROStub.instances[ROStub.instances.length - 1];
  ro.fire(n);
  flushFrame();
  assert.equal(n.scrollTop, 1400, '贴到底（2000-600）');
  assert.equal(s.pinned, true);
  s.destroy();
});

test('流式输出：内容每长一段就跟一段（每帧 rAF 合并，一直贴底）', () => {
  const n = makeNode(800, 600, 2000);
  const s = createStick(n as unknown as HTMLElement, {});
  const ro = ROStub.instances[ROStub.instances.length - 1];
  ro.fire(n);
  flushFrame();
  for (const grow of [2400, 2800, 3100]) {
    n.scrollHeight = grow;
    ro.fire(n);
    flushFrame();
    assert.equal(n.scrollTop, grow - 600, `内容 ${grow} 时跟到底`);
  }
  s.destroy();
});

test('流式增长但用户没动：scroll 里 top 没变小，不算上翻', () => {
  const n = makeNode(800, 600, 2000);
  const s = createStick(n as unknown as HTMLElement, {});
  const ro = ROStub.instances[ROStub.instances.length - 1];
  ro.fire(n);
  flushFrame();
  // 内容自己变长（RO 还没来得及贴底，scroll 先来一手）：scrollTop 没动
  n.scrollHeight = 2600;
  n.dispatch('scroll');
  assert.equal(s.pinned, true, '内容撑长不中断跟随');
  ro.fire(n);
  flushFrame();
  assert.equal(n.scrollTop, 2000, '下一帧照样贴底');
  s.destroy();
});

test('用户上翻（wheel）：解绑，之后内容增长不再拽人', () => {
  const n = makeNode(800, 600, 2000);
  const s = createStick(n as unknown as HTMLElement, {});
  const ro = ROStub.instances[ROStub.instances.length - 1];
  ro.fire(n);
  flushFrame();
  assert.equal(n.scrollTop, 1400);
  n.dispatch('wheel', { deltaY: -120 });
  assert.equal(s.pinned, false, '往上滚 = 想看历史');
  n.scrollHeight = 2600;
  ro.fire(n);
  flushTwoFrames();
  assert.deepEqual(n.scrollTopWrites, [1400], '解绑后只有最初那一次写入');
  s.destroy();
});

test('用户拖滚动条上翻（只有 scroll 事件）：top 变小且距底变大 = 中断', () => {
  const n = makeNode(800, 600, 2000);
  const s = createStick(n as unknown as HTMLElement, {});
  const ro = ROStub.instances[ROStub.instances.length - 1];
  ro.fire(n);
  flushFrame();
  assert.equal(n.scrollTop, 1400);
  n.setScrollRaw(800); // 用户拖到中间
  assert.equal(s.pinned, false, '拖滚动条上翻也算用户在看历史');
  n.scrollHeight = 2600;
  ro.fire(n);
  flushFrame();
  assert.equal(n.scrollTop, 800, '内容增长不再拽人');
  s.destroy();
});

test('用户滚回底部：意图恢复，内容增长重新跟底', () => {
  const n = makeNode(800, 600, 2000);
  const s = createStick(n as unknown as HTMLElement, {});
  const ro = ROStub.instances[ROStub.instances.length - 1];
  ro.fire(n);
  flushFrame();
  n.dispatch('wheel', { deltaY: -120 });
  n.scrollHeight = 2600;
  ro.fire(n);
  flushFrame();
  assert.equal(s.pinned, false);
  // 用户自己滚回底（发 scroll 事件，不经过程序写入）
  n.setScrollRaw(2000);
  assert.equal(s.pinned, true, '滚回底边 = 跟回来');
  n.scrollHeight = 3000;
  ro.fire(n);
  flushFrame();
  assert.equal(n.scrollTop, 2400, '恢复跟底');
  s.destroy();
});

test('程序写入的 scroll 事件不算用户意图（ownTop 豁免）', () => {
  const n = makeNode(800, 600, 2000);
  const s = createStick(n as unknown as HTMLElement, {});
  s.pin();
  flushFrame();
  const writes = n.scrollTopWrites.length;
  // 真浏览器里程序写 scrollTop 会派 scroll 事件 —— 派回来不能把意图翻掉
  n.dispatch('scroll');
  assert.equal(s.pinned, true);
  assert.equal(n.scrollTopWrites.length, writes, '不产生二次写入');
  s.destroy();
});

test('程序贴底后内容又长了：写入那条 scroll 照样豁免，下一帧继续贴', () => {
  const n = makeNode(800, 600, 2000);
  const s = createStick(n as unknown as HTMLElement, {});
  const ro = ROStub.instances[ROStub.instances.length - 1];
  ro.fire(n);
  flushFrame();
  assert.equal(n.scrollTop, 1400);
  // 贴底之后、scroll 派发之前，内容又长了一截（流式的真实时序）
  n.scrollHeight = 2600;
  n.dispatch('scroll'); // scrollTop 仍是写入值 1400 ⇒ ownTop 匹配
  assert.equal(s.pinned, true);
  ro.fire(n);
  flushFrame();
  assert.equal(n.scrollTop, 2000, '豁免后下一帧贴回底');
  s.destroy();
});

test('窗口放大、内容仍超出：scroll 先于 RO（clamp 路径），gap 变小不算上翻，保持贴底', () => {
  const n = makeNode(800, 600, 2000);
  const s = createStick(n as unknown as HTMLElement, {});
  const ro = ROStub.instances[ROStub.instances.length - 1];
  ro.fire(n);
  flushFrame();
  assert.equal(n.scrollTop, 1400);
  // 窗口变高：视口 600→900，浏览器把 scrollTop 夹到新上限 1100 并派 scroll（规范里
  // scroll steps 先于 RO 回调 —— 2026-11-15 用户报「放大之后贴底就没了」的根因路径）
  n.clientHeight = 900;
  n.setScrollRaw(1400); // 夹到 1100
  assert.equal(n.scrollTop, 1100);
  assert.equal(s.pinned, true, 'clamp 让 scrollTop 变小，但 gap 也变小 ⇒ 不算上翻');
  ro.fire(n); // RO 这时才响
  flushFrame();
  assert.equal(n.scrollTop, 1100, '已在底，不重复写');
  s.destroy();
});

test('折叠把内容缩回视口以内：scrollTop 被夹到 0 也不误判上翻，不写多余滚动', () => {
  // 2026-11-16 用户报的「限流中断后整条会话贴在底部」的另一半：收尾折叠那一刻，
  // 浏览器 clamp scrollTop 会派一条「往上滚」形状的 scroll —— gap 同时在变小，不算用户。
  const n = makeNode(800, 600, 2000);
  const s = createStick(n as unknown as HTMLElement, {});
  const ro = ROStub.instances[ROStub.instances.length - 1];
  ro.fire(n);
  flushFrame();
  assert.equal(n.scrollTop, 1400);
  // 折叠：内容 2000 → 500，视口装得下，scrollTop 被夹到 0
  n.scrollHeight = 500;
  n.setScrollRaw(1400); // 夹到 0
  assert.equal(n.scrollTop, 0);
  assert.equal(s.pinned, true, 'gap 变小 ⇒ 不算上翻');
  ro.fire(n);
  flushFrame();
  assert.equal(n.scrollTopWrites.length, 1, '内容装得下 ⇒ 没有额外写入');
  s.destroy();
});

test('切会话 reset：恢复跟随，几何基线重建', () => {
  const n = makeNode(800, 600, 2000);
  let pushed = false;
  const s = createStick(n as unknown as HTMLElement, { onchange: (x) => (pushed = x.pinned) });
  const ro = ROStub.instances[ROStub.instances.length - 1];
  ro.fire(n);
  flushFrame();
  n.dispatch('wheel', { deltaY: -120 });
  assert.equal(s.pinned, false);
  s.reset();
  assert.equal(s.pinned, true, '新会话从头跟随');
  assert.equal(pushed, true, '翻面要推送');
  s.destroy();
});
