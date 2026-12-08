// 执行输出流的订阅与「帧落地」—— 中栏会话（`stores/chat.svelte.ts`）和群会话
// （`BotTimeline.svelte`）订阅的是**同一条** `/api/runs/stream`，落地规则必须只有这一份：
// 首帧快照覆盖、增量版本必须正好 +1、`n` 比本地小就从行头裁。
//
// ⚠️ 别在两边各写一套：一边改了指数、另一边没跟，同一个执行在两个界面就会长得不一样
//    （2026-10-20 用户报的「等一会儿一股脑儿吐出来」就是增量叠到了没人渲染的那份行上）。

import {
  isDelta,
  isEnd,
  isSnapshot,
  streamUrl,
  type LiveLine,
  type LiveEvent,
  type RunDetail,
  type StreamEvent
} from '$lib/api/client';

/// 一帧只动这几格（`RunDetail` 的子集 —— 群会话拿时间线拼的「最小详情」也能直接喂）。
export type StreamTarget = Pick<RunDetail, 'lines' | 'lines_version' | 'lines_truncated'>;

/// 把一帧落到 `target` 上。`lines` = **真正在渲染的那份**行：中栏有上文时是
/// `detail.thread` 最后一轮的行（见 `chat.svelte.ts::liveLines`），群会话就是 `detail.lines`。
///
/// 返回的 `lines` 是**之后该接着用的落点** —— 快照会换一个新数组，调用方若还有别的
/// 引用指向旧数组（中栏的 `thread` 最后一轮），得把它也指过来，否则下一次增量又叠丢了。
export function applyStreamFrame(
  target: StreamTarget,
  frame: StreamEvent,
  lines: LiveLine[]
): { state: 'snapshot' | 'delta' | 'stale' | 'end'; lines: LiveLine[] } {
  // 终帧 = 正文定稿：跟快照一样整份覆盖，区别只在「覆盖完这一轮就结束」。
  if (isEnd(frame)) {
    target.lines = frame.lines;
    target.lines_version = frame.v;
    target.lines_truncated = frame.truncated;
    return { state: 'end', lines: frame.lines };
  }
  if (isSnapshot(frame)) {
    // 首帧快照：它是权威的，整份覆盖。
    target.lines = frame.lines;
    target.lines_version = frame.v;
    target.lines_truncated = frame.truncated;
    return { state: 'snapshot', lines: frame.lines };
  }
  // 版本必须正好 +1（丢帧检测）—— **除了帧泵合并帧**：链内连续无丢失（单条 SSE 有序，
  // 见 `followRunStream`），`t` 已是从本地版本之后开始的累计拼接 ⇒ 允许跳版本。
  const mergedAppend = isDelta(frame) && frame.append === true && frame.merged === true;
  if (mergedAppend ? frame.v <= target.lines_version : frame.v !== target.lines_version + 1) {
    return { state: 'stale', lines };
  }
  target.lines_version = frame.v;
  const last = lines[lines.length - 1];
  // append 只允许接在**同类**行后面。后端 `stream::apply` 遇到「上一行是工具 / 错误 /
  // 原始行」时已经把 Append 升格成新行并发 `append:false`；这里再挡一道，免得旧帧或
  // 别的路径把正文接到 tool 行上 —— 那正是 2026-11-25「正文贴工具调用、Markdown 不渲染」
  // 的成因（tool 行没有 html，前端把它当正文尾块也渲染不出格式）。
  if (frame.append && last && frame.k === last.kind) {
    last.text += frame.t;
    if (frame.h) last.html = frame.h;
  } else {
    lines.push({ kind: frame.k, text: frame.t, html: frame.h ?? null });
  }
  // 服务端裁过行（n 比本地小）⇒ 从行头裁。
  if (frame.n < lines.length) lines.splice(0, lines.length - frame.n);
  return { state: 'delta', lines };
}

/// 订阅一次执行的输出流。坏帧直接丢；断开 / 出错交给 `onBroken`（多半是执行结束，
/// 调用方拉一次最新状态）。返回取消订阅的函数。
///
/// ⚠️ 两处调用方手里的「当前在看哪一轮」守卫各自保留 —— 那是界面状态，不是流的口径。
///
/// **帧泵**（2026-11-15 白屏事故）：`onFrame` 不直接交给调用方，先入队、rAF flush。
/// 为什么必须有 —— WKWebView 切后台时 WebContent 进程被挂起，SSE 帧在内核缓冲；
/// 切回前台几百帧齐发，旧实现每帧一次响应式写 + 一次整段 innerHTML 重建（后端每帧
/// 带**整行**重渲染的 html），主线程被打死 ⇒ WebKit 杀渲染进程 ⇒ 白屏。PTY 那条路
/// 早有对应物（`term-write.ts` 的帧合并 + 4MB 上限），聊天流一直裸奔。
/// flush 时把**连续 append 增量**合并成一帧（`t` 拼接，`v`/`n`/`h` 取链尾 —— `h`
/// 本来就是整行全量）：整个后台积压消化成一次状态写 + 一次 DOM 重建。
/// 队列超限（2MB / 800 帧）直接清队：断档的版本号走既有的 stale → 重连快照自愈。
export function followRunStream(
  connection: string,
  runId: string,
  hooks: { onFrame: (frame: StreamEvent) => void; onBroken: () => void }
): () => void {
  const es = new EventSource(streamUrl(connection, runId));

  const MAX_QUEUE_BYTES = 2 * 1024 * 1024;
  const MAX_QUEUE_FRAMES = 800;
  let queue: StreamEvent[] = [];
  let queuedBytes = 0;
  let raf = 0;

  /// 能进合并链的帧：append 增量（push/snapshot/end 都会把链打断，各自单独走）。
  const chainable = (f: StreamEvent): f is LiveEvent => isDelta(f) && f.append === true;

  function flush() {
    raf = 0;
    const batch = queue;
    queue = [];
    queuedBytes = 0;
    let i = 0;
    while (i < batch.length) {
      const head = batch[i];
      if (!chainable(head)) {
        hooks.onFrame(head);
        i++;
        continue;
      }
      // 连续 append 段：拼 t，其余取链尾（h 是整行全量，链尾的就是终态）。
      let j = i + 1;
      while (j < batch.length && chainable(batch[j])) j++;
      if (j - i === 1) {
        hooks.onFrame(head);
      } else {
        const tail = batch[j - 1];
        if (!chainable(tail)) {
          hooks.onFrame(tail);
          i = j;
          continue;
        }
        let text = head.t;
        for (let x = i + 1; x < j; x++) text += batch[x].t;
        hooks.onFrame({ ...tail, t: text, merged: true });
      }
      i = j;
    }
  }

  function schedule() {
    // 后台时 rAF 不跑（这正是想要的：只攒不渲），回前台下一帧集中消化。
    if (!raf) raf = requestAnimationFrame(flush);
  }

  es.onmessage = (ev) => {
    let frame: StreamEvent;
    try {
      frame = JSON.parse(ev.data) as StreamEvent;
    } catch {
      return;
    }
    queue.push(frame);
    queuedBytes += frame.t?.length ?? 0;
    if (queue.length > MAX_QUEUE_FRAMES || queuedBytes > MAX_QUEUE_BYTES) {
      // 超限：清队不应用。下次 flush 落地的帧版本号对不上本地 ⇒ stale ⇒ 调用方
      // 重连拿权威快照（一帧到位），比硬吃积压便宜得多。
      queue = [];
      queuedBytes = 0;
    }
    schedule();
  };
  es.onerror = () => hooks.onBroken();
  return () => {
    if (raf) cancelAnimationFrame(raf);
    raf = 0;
    queue = [];
    queuedBytes = 0;
    es.close();
  };
}
