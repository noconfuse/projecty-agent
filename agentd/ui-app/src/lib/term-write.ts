// PTY 输出的**帧合并**：把高频小 chunk 攒到下一帧，一次 `term.write` 写进去。
//
// 为什么需要（诊断面板里那栏「终端吞吐」就是为它准备的）：`npm run dev` / build
// 刷屏时，后端一帧一帧推、前端每帧一次 `write`，主线程会被大量小写入塞满；
// xterm 自己有缓冲，但入口这一层合并后，主线程每帧最多处理 256KB。
//
// ⚠️ 后台标签页 `requestAnimationFrame` 不跑：队列到 4MB 就**同步写一次**，
//    宁可让 xterm 自己排队，也不要把内存无限攒着。重新可见时再按帧继续。

const MAX_FRAME_BYTES = 256 * 1024;
const MAX_QUEUE_BYTES = 4 * 1024 * 1024;

export function createTermWriter(
  write: (bytes: Uint8Array) => void,
  maxFrameBytes = MAX_FRAME_BYTES
) {
  let queue: Uint8Array[] = [];
  let queued = 0;
  let raf = 0;

  function takeFrame(): Uint8Array | null {
    if (!queue.length) return null;
    let total = 0;
    let n = 0;
    while (n < queue.length && total < maxFrameBytes) {
      total += queue[n].length;
      n++;
    }
    const merged = new Uint8Array(total);
    let at = 0;
    for (let i = 0; i < n; i++) {
      const b = queue[i];
      merged.set(b, at);
      at += b.length;
    }
    queue = queue.slice(n);
    queued -= total;
    return merged;
  }

  function flush() {
    raf = 0;
    const merged = takeFrame();
    if (merged) write(merged);
    if (queue.length) schedule();
  }

  function schedule() {
    if (!raf) raf = requestAnimationFrame(flush);
  }

  return {
    push(bytes: Uint8Array) {
      queue.push(bytes);
      queued += bytes.length;
      if (queued > MAX_QUEUE_BYTES) {
        // 后台 / 长时间卡顿：先同步倒一帧，别把内存攒爆。
        flush();
        return;
      }
      schedule();
    },
    /// `reset` / `exit` 这类控制帧到达前，要先把已经排队的输出落下去，
    /// 否则终端会先清屏、再把旧输出贴回来。
    flushNow() {
      if (raf) cancelAnimationFrame(raf);
      raf = 0;
      let merged = takeFrame();
      while (merged) {
        write(merged);
        merged = takeFrame();
      }
    },
    dispose() {
      if (raf) cancelAnimationFrame(raf);
      raf = 0;
      queue = [];
      queued = 0;
    }
  };
}
