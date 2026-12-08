// 全局轮询调度器 —— 一个 500ms tick 管所有常驻轮询。
//
// 为什么收成一处：原来 `/api/status`、`/api/feed`、pending、browser cmds、threads、
// 机器人状态、通知计数各有一个 `setInterval`，加起来七条定时器；窗口最小化后照样跑。
// 现在统一到一张表：
//   · **窗口不可见就全停**，切回来按 60ms 错峰补一拍（不一次性 7 个请求糊上去）；
//   · 同一个任务上一拍没跑完就跳过，不叠加；
//   · 每条任务保留自己的节奏（可以是函数，按界面状态动态算）。
//
// ⚠️ 只收**全局常驻**的轮询。组件自己的短命定时器（时钟、诊断面板 1s、弹窗 1s）
//    跟着组件生死走，塞进来反而多一层间接。

export interface PollTask {
  /// 唯一 id（重复注册会顶掉旧的）。
  id: string;
  /// 间隔毫秒；函数形式在每拍结束后现算（例如运行面板「打开 2s / 有任务 4s / 闲置 10s」）。
  everyMs: number | (() => number);
  /// 任务本体。返回 Promise 会等它落地再排下一拍。
  run: () => void | Promise<unknown>;
  /// 注册后是否立刻跑一拍（默认 true）。
  immediate?: boolean;
}

interface Entry {
  task: PollTask;
  nextAt: number;
  running: boolean;
}

const TICK_MS = 500;
const WAKE_STAGGER_MS = 60;

const entries = new Map<string, Entry>();
let timer: ReturnType<typeof setInterval> | undefined;

function isHidden(): boolean {
  return typeof document !== 'undefined' && document.visibilityState === 'hidden';
}

function intervalOf(task: PollTask): number {
  try {
    const raw = typeof task.everyMs === 'function' ? task.everyMs() : task.everyMs;
    if (!Number.isFinite(raw)) return 5000;
    return Math.max(250, Math.round(raw));
  } catch {
    return 5000;
  }
}

function runEntry(e: Entry) {
  if (e.running) return;
  e.running = true;
  let out: void | Promise<unknown>;
  try {
    out = e.task.run();
  } catch (err) {
    // 单个轮询的失败不该打断调度器；调用方自己决定要不要提示用户。
    console.debug(`[poll:${e.task.id}]`, err);
    e.running = false;
    e.nextAt = Date.now() + intervalOf(e.task);
    return;
  }
  void Promise.resolve(out)
    .catch((err) => console.debug(`[poll:${e.task.id}]`, err))
    .finally(() => {
      e.running = false;
      // 任务可能在跑的时候被注销 / 被同 id 顶掉 ⇒ 别给旧 entry 排下一拍。
      if (entries.get(e.task.id) === e) {
        e.nextAt = Date.now() + intervalOf(e.task);
      }
    });
}

function tick() {
  if (isHidden()) return;
  const now = Date.now();
  for (const e of entries.values()) {
    if (now >= e.nextAt) runEntry(e);
  }
}

/// 切回前台：所有任务错峰到期，别在同一毫秒发七个请求。
function wakeAll() {
  let i = 0;
  const now = Date.now();
  for (const e of entries.values()) {
    e.nextAt = Math.min(e.nextAt, now + i * WAKE_STAGGER_MS);
    i++;
  }
  tick();
}

function onVisibility() {
  if (!isHidden()) wakeAll();
}

function ensureTimer() {
  if (timer !== undefined) return;
  timer = setInterval(tick, TICK_MS);
  if (typeof document !== 'undefined') {
    document.addEventListener('visibilitychange', onVisibility);
  }
  if (typeof window !== 'undefined') {
    window.addEventListener('focus', wakeAll);
  }
}

function stopIfEmpty() {
  if (entries.size > 0 || timer === undefined) return;
  clearInterval(timer);
  timer = undefined;
  if (typeof document !== 'undefined') {
    document.removeEventListener('visibilitychange', onVisibility);
  }
  if (typeof window !== 'undefined') {
    window.removeEventListener('focus', wakeAll);
  }
}

/// 注册一条常驻轮询，返回注销函数。
export function registerPoll(task: PollTask): () => void {
  const prev = entries.get(task.id);
  if (prev) {
    console.warn(`[poll] 重复注册 ${task.id}，旧的被替换`);
    entries.delete(task.id);
  }
  entries.set(task.id, {
    task,
    nextAt: task.immediate === false ? Date.now() + intervalOf(task) : 0,
    running: false
  });
  ensureTimer();
  // 立刻跑的那条放到下一拍，避免在组件初始化 / effect 里同步发请求。
  queueMicrotask(tick);
  return () => {
    const cur = entries.get(task.id);
    if (cur?.task === task) entries.delete(task.id);
    stopIfEmpty();
  };
}

/// 让某条任务**立刻**到期（界面状态变了：例如运行面板从 10s 档切到 4s 档）。
export function wakePoll(id: string) {
  const e = entries.get(id);
  if (!e) return;
  e.nextAt = 0;
  // 放到微任务里跑：`wakePoll` 可能在组件 effect 里被调用，别在 effect 执行中同步
  // 触发别的任务写状态（Svelte 会报 `state_unsafe_mutation`）。
  queueMicrotask(tick);
}

/// 诊断面板用：现在有几条常驻轮询、是否在后台暂停、几条正在跑。
export function pollingStats(): { tasks: number; hidden: boolean; running: number } {
  let running = 0;
  for (const e of entries.values()) if (e.running) running++;
  return { tasks: entries.size, hidden: isHidden(), running };
}
