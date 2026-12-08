// SSE 实时流 + 执行轮询：从 chat.svelte.ts 拆出，职责单一。
//
// 正文的唯一写入者是 SSE（`applyStreamFrame` 的快照 / 增量 / 终帧）；
// 5 秒轮询只拿状态、不碰正文（见 `doReloadRun` 的 lines=false）。
// 跟 chat.svelte.ts 的互调都是 ESM 函数绑定、没有顶层调用，循环引用安全。

import { api, isDelta, runState, type RunDetail, type LiveLine } from '$lib/api/client';
import { applyStreamFrame, followRunStream } from '$lib/stream';
import { activeConnection } from '$lib/stores/app.svelte';
import { pushError } from '$lib/stores/errors.svelte';
import { chat, threads, loadThreads, newThread, INITIAL_TURNS, syncLiveRun } from './chat.svelte';

// ── SSE:实时逐字输出 ──
//
// 订阅 / 帧落地都在 `$lib/stream`（跟群会话 `BotTimeline` 同一份）：
// 首帧快照覆盖、增量版本必须正好 +1（否则全量重拉）、`n` 比本地小就从行头裁。

let closeEs: (() => void) | null = null;
let streamRunId: string | null = null;
/// 已经收到**终帧**的那次执行（见 `stream.ts` 的 `LiveEnd`）：正文由流定稿了，
/// 终态那一拍就不用再拿详情去覆盖。没收到 = 这条流没走完，才要兜底补正文。
let endedRunId: string | null = null;
let refreshTimer: ReturnType<typeof setTimeout> | undefined;

export function closeStream() {
  if (refreshTimer) {
    clearTimeout(refreshTimer);
    refreshTimer = undefined;
  }
  closeEs?.();
  closeEs = null;
  streamRunId = null;
}

/// 增量帧只带「行」，**不带审批表** —— 而「⏸ 等你确认 / 🔓 放行了」正好是一行 tool。
/// 收到 tool 行就补一拍**状态**（`lines=0`，不拉正文），让输入框上方那条确认栏立刻出现。
/// tool 行很稀，200ms 合并。
function scheduleRefresh(runId: string) {
  if (refreshTimer) clearTimeout(refreshTimer);
  refreshTimer = setTimeout(() => {
    refreshTimer = undefined;
    // 工具帧（含结果回来）⇒ 拉完整详情：瘦身轮询不带工具调用，工具行要这一拍才更新。
    if (streamRunId === runId) void reloadRun(runId, true);
  }, 200);
}

/// SSE 的增量该落到**哪一份 lines** 上 —— 必须是中栏真正渲染的那一份。
///
/// ⚠️⚠️ 中栏（`turns()`）在有上文时是按 `detail.thread` 平铺的，最后一轮 = 这次执行；
///    而 SSE 的增量原来只往 `detail.lines` 上叠 ⇒ 界面上看到的永远是**上一拍拉的快照**，
///    直到 5 秒轮询 / 工具行触发的 `reloadRun` 把整份 detail 换掉才「一股脑儿」冒出来
///    —— 2026-10-20 用户报的「还是没有打字机效果，等一会儿一股脑儿吐出来」就是这个。
function liveLines(d: RunDetail): LiveLine[] {
  const last = d.thread?.[d.thread.length - 1];
  return last && last.run.id === d.id ? last.lines : d.lines;
}

export function openStream(runId: string) {
  const conn = activeConnection.name;
  if (!conn) return;
  closeStream();
  streamRunId = runId;
  closeEs = followRunStream(conn, runId, {
    onFrame: (data) => {
      if (streamRunId !== runId) return;
      const d = chat.detail;
      if (!d || d.id !== runId) return;
      // 工具结果没有可见行，只是一条「该补完整详情」的信号（瘦身轮询不带工具调用）。
      if (isDelta(data) && data.k === 'tool-result') {
        scheduleRefresh(runId);
        return;
      }
      const r = applyStreamFrame(d, data, liveLines(d));
      if (r.state === 'stale') {
        // 版本对不上 = 中间丢了帧。**重连 SSE 拿快照**（新连接首帧就是权威快照），
        // 不再整份重拉正文 —— 那会让轮询又变成正文的写入者（见 `../stick` 那条注释）。
        reconnectStream(runId);
        return;
      }
      if (r.state === 'snapshot' || r.state === 'end') {
        // 让「中栏真正渲染的那份」指向**同一个数组** ⇒ 后面的逐字增量两边都看得见
        // （见 `liveLines`：不这么做的话增量全叠在一个没人渲染的数组上）。
        const lastTurn = d.thread?.[d.thread.length - 1];
        if (lastTurn && lastTurn.run.id === d.id) lastTurn.lines = r.lines;
        if (r.state === 'end') {
          // 这一轮说完了，正文以这一帧为准。**必须主动 close**：服务端已经结束响应体，
          // 不关的话 EventSource 会自动重连，隔几秒就把这一轮重新订阅一遍。
          endedRunId = runId;
          closeStream();
          // 终帧 = 这一轮已经结束：立刻补一拍收尾（状态 / 产物 / 工具调用），
          // 不用干等 5 秒轮询。正文不会被动到，见 `doReloadRun` 里那处判据。
          void reloadRun(runId, true);
        }
        return;
      }
      // 增量帧不带审批表，而「⏸ 等你确认」正好是一行 tool ⇒ 拉一拍完整详情。
      if (isDelta(data) && data.k === 'tool') scheduleRefresh(runId);
    },
    // 流断了：先接回去。新连接首帧是**权威快照**，丢掉的尾巴一次补齐；若执行已经
    // 结束，连上去会立刻收到快照 + 终帧然后收流（见 `ui.rs::run_stream`）。
    // 只拉详情是不够的：详情只补那一刻的状态，流断了正文就再也不动了。
    onBroken: () => {
      if (streamRunId !== runId) return;
      reconnectStream(runId);
      void reloadRun(runId, true);
    }
  });
}

/// 增量版本对不上 = 中间丢了帧。**换一条 SSE 连接**——协议保证新连接的首帧是权威快照，
/// 一次覆盖；不再整份重拉正文（那会让轮询又变成正文的写入者，见 `doReloadRun`）。
/// 1 秒内只重连一次：断流时可能连环触发，别把连接摇成风暴。
let lastReconnectAt = 0;
function reconnectStream(runId: string) {
  const now = Date.now();
  if (now - lastReconnectAt < 1000) return;
  lastReconnectAt = now;
  openStream(runId);
}

/// 切回前台：**换一条干净的 SSE 连接** + 补一拍详情。
/// ⚠️ 后台期间连接被 WebKit 节流 / 断过，恢复时可能补一串版本不连续的旧帧；逐帧判
///    `stale` 再全量重拉，就是「切回来直接卡死」那条路（见 `doReloadRun` 上面的注释）。
///    协议保证新连接的首帧是**权威快照**，一次覆盖，不走增量路径。
let lastResumeAt = 0;

export function resumeStream() {
  const rid = streamRunId;
  if (!rid) return;
  const d = chat.detail;
  if (!d || d.id !== rid) return;
  // 窗口来回切时 `focus` 会连着来：3 秒内只接一次，别把 SSE 摇断又接上。
  const now = Date.now();
  if (now - lastResumeAt < 3000) return;
  lastResumeAt = now;
  openStream(rid);
  void reloadRun(rid, true);
}

/// 执行失败**一般不再弹窗**（2026-11-14 用户）：对话流里已经有那条错误行、写清了原因
/// 和结论，再弹一次等于同一个错误摆两处（原来那套 `reportedFailed` + `pushError('run', …)`
/// 随之删掉；2026-11-16 用户把「看全文」入口和 meta 行的错误 icon 也砍了 ——
/// 界面上已有原因，任何第二份展示都是重复）。
/// 唯一例外 = [`resetAfterVanishedThread`] 那个特例：首轮失败且会话被后端撤掉时，
/// 中栏那条错误行也会跟着清空，错误就没有落点了 —— 这时才弹一次（2026-11-17 用户报）。
/// 「没配模型 Key」已挪到 `sendMessage` 入口拦掉（不建会话、不清理、只弹框），
/// 走不到这里；这里兜的是配置齐全但后端仍首轮失败（比如模型端直接报 5xx）。
/// 失败那一拍还要收回那一轮：后端可能把「第一轮就说不出话」的空会话收掉了，
/// 界面得跟着回到新会话态。

/// 新会话第一轮就失败、一个字都没说出来 ⇒ 后端把会话元信息收掉了
/// （`runner::discard_failed_first_turn`）。界面跟着回到新会话态，别停在一个
/// 左栏找不到的 id 上；原话放回输入框 —— 跟「发送失败」那条收尾口径一致。
///
/// ⚠️ 只有「列表里确实没有这条会话」才收：老会话（第二轮起）失败时后端不删，
///    列表里还在，这里就什么都不做。
///
/// 「没配模型 Key」那种在 `sendMessage` 入口就拦了，不会产生会话，也不会走到这里。
function resetAfterVanishedThread(d: RunDetail) {
  const tid = d.thread_id;
  if (!tid || tid !== chat.selectedId) return;
  if (threads.items.some((t) => t.id === tid)) return;
  const said = (d.prompt ?? d.trigger?.summary ?? '').trim();
  // 这一轮要被撤、中栏的 err 行也会跟着 newThread 一起没 —— 错误原本唯一的落点
  // 就是那条对话流行，清掉就等于用户啥也看不到（2026-11-17 用户报「报错一闪而过」）。
  // 后端 runner.rs::discard_failed_first_turn 注释本就说「失败原因还得给人看(错误弹窗
  // + 中栏那一轮)」：2026-11-14 删弹窗的前提是「对话流里有错误行」，这个特例里
  // 对话流被撤、前提不成立，所以清之前把原因捞出来弹一次。只在「会话真被撤」时弹，
  // 老会话失败(第二轮起，列表还在)走上面的 return，仍不弹 —— 口径不变。
  const errText =
    (d.lines ?? [])
      .filter((l) => l?.kind === 'err')
      .map((l) => (l.text ?? '').trim())
      .find((t) => t) ?? '';
  if (errText) pushError('run', errText);
  // 目录沿用这一轮实际跑的那个（用户发消息前选过的话不该丢）。
  newThread(d.workdir ?? '');
  if (said) chat.draft = said;
}

/// 同一时刻只允许一拍 `reloadRun` 在飞；期间再来的请求合并成「飞完再补一拍」。
///
/// ⚠️⚠️ 为什么必须合并（2026-11-10 用户报「切到别的应用再回来，应用直接卡死」）：
///    SSE 在后台被 WebKit 节流 / 掐断，切回前台时可能一口气补一大串帧；恢复后版本号
///    必然不连续 ⇒ 每一帧都判 `stale` ⇒ 旧代码**每一帧都起一次全量详情请求**（几百 KB
///    JSON），几十个并发一起落地，主线程光解析就卡住。这里把并发钉成 1 + 最多再补一拍。
let reloadInFlight: Promise<void> | null = null;
let reloadQueued: { id: string; full: boolean } | null = null;

/// `full` = 拉完整详情（工具调用 / 产物）。默认是 5 秒轮询的瘦身版。
export function reloadRun(runId: string, full = false): Promise<void> {
  if (reloadInFlight) {
    if (reloadQueued?.id === runId) reloadQueued.full ||= full;
    else reloadQueued = { id: runId, full };
    // 返回在飞那一拍：调用方等到的仍是「一份最新详情」，只是不另开请求。
    return reloadInFlight;
  }
  const p = doReloadRun(runId, full).finally(() => {
    reloadInFlight = null;
    const next = reloadQueued;
    reloadQueued = null;
    if (next) void reloadRun(next.id, next.full);
  });
  reloadInFlight = p;
  return p;
}

async function doReloadRun(runId: string, full = false) {
  const conn = activeConnection.name;
  if (!conn) return;
  // ⚠️ 轮询**只拿状态**，不碰正文（`lines=0`）：正文由 SSE 那条路写。以前这里每 5 秒
  //    拉回整份 `lines` 并覆盖前端那份 —— 前端于是得手动维持「SSE 写的数组 == 渲染用的数组」，
  //    切后台回来还会一帧一次全量重拉（2026-11-10 用户报卡死）。
  //    上文的 `thread` 仍要接回去：`turns()` 靠它平铺「这一轮之前的每一轮」。
  const prev = chat.detail?.id === runId ? chat.detail : null;
  const live = prev ? liveLines(prev) : null;
  // 有 live 正文时才走瘦身轮询：没有正文可接时（首次 / 换选中）还是要完整详情。
  const lean = !!live && !full;
  const threadId = chat.selectedId ?? prev?.thread_id ?? undefined;
  try {
    const d = await api.run(
      conn,
      runId,
      // ⚠️ `prev == null` = 这一拍是**整份替换**（这个 run 在视图里的第一拍）——
      //    必须**带上 `?thread=1`**：占用跟着这一拍自己回来。不然会踩到这个时序：
      //    发消息后 `compaction::prepare`（长会话可能含一次压缩模型调用）要几秒才
      //    `start_run`，`waitForRun` 的 5 秒先耗尽 ⇒ 下一拍轮询整份替换时既没有
      //    上一拍可接、这一拍又不带占用 ⇒ 进度条空到这一轮跑完（2026-11-16 用户报）。
      //    轮数按首屏同款（`INITIAL_TURNS`）—— 整份替换本来就该是「打开这条会话」的分量；
      //    「第一拍」读一次配置 + 会话链，只在整份替换时发生，轮询仍然不带。
      prev ? false : true,
      prev ? undefined : INITIAL_TURNS,
      {
        ...(live ? { lines: false, lean } : {}),
        threadId
      }
    );
    // 拉取期间换了连接 ⇒ 别把上一条身份的执行写进新连接的中栏。
    if (conn !== activeConnection.name) return;
    // 瘦身轮询不带工具调用：保留上一拍那份。工具帧会触发一次 `full` 刷新补新。
    if (lean && prev) d.tool_calls = prev.tool_calls ?? [];
    // ⚠️ 必须用**此刻**的 `chat.detail` 接正文，不能用请求前的 `prev`：这一拍在飞的
    //    几百毫秒里 SSE 可能刚发过快照（快照会换一个新数组），拿旧数组覆盖回去就把
    //    刚到的内容吞了。判据只看「还是不是这一条执行」。
    //
    // ⚠️⚠️ 这里**只接正文的持有者，不写正文**。正文唯一的写入者是 SSE（快照 / 增量 /
    //    终帧，见 `stream.ts`）：这一拍的 `lines` 本来就是空的（`lines=0`），真要补
    //    只在终态那一段做一次，且判据是「有没有收到终帧」，不是比字数。
    //    （2026-11-14 用户报「回复没说完」时这里曾经比过字数，那是拿启发式替协议兜底。）
    const cur = chat.detail?.id === runId ? chat.detail : null;
    if (cur && live) {
      const curLive = liveLines(cur);
      d.lines = curLive;
      d.lines_version = cur.lines_version;
      d.lines_truncated = cur.lines_truncated;
      if (cur.thread?.length) {
        const thread = cur.thread.slice();
        const last = thread[thread.length - 1];
        if (last && last.run.id === runId) thread[thread.length - 1] = { run: d, lines: curLive };
        d.thread = thread;
      }
    }
    // 「上下文占用」那条进度**只随 `?thread=1` 那一拍回来**（后端要读一次配置 + 整条会话历史，
    // 不该 5 秒一遍，见 `ui.rs::run_detail`）；这一拍不带上文 ⇒ `context` 天生缺省。
    // 接回上一拍那一份，否则进度条每轮询一次就归零一次 —— 2026-11-04 用户报的
    // 「刚发完有一点、执行时又回 0，三轮没见涨」就是这么来的（不是没数，是被轮询擦掉）。
    if (!d.context && prev?.context) d.context = prev.context;
    if (chat.detail?.id === runId) {
      chat.detail = d;
    }
    const st = runState(d);
    // running 和 idle（交互式 CLI 停在输入框）都还没结束 —— 别收尾、别断流
    if (st !== 'running' && st !== 'idle') {
      chat.runningRunId = null;
      closeStream();
      // 必须**等**列表拉回来：下面要靠它判断「这条会话还在不在」。
      await loadThreads();
      // 这一轮的 `peak_input_tokens` 是**跑完**才落进记录的 ⇒ 占用数到这一拍才变新。
      // 补一拍 `turns=1` 的详情：那个数只限制**展示**几轮，占用与压缩判据按整条会话算
      // （`status::thread_window_and_usage`），所以取一轮就够，不用把 30 轮全拉回来。
      const finalDetail = await api.run(conn, runId, true, 1, {
        // 终态这一拍**要正文**：没收到终帧的那次（流中途断了 / 轮询先看到终态把流关了）
        // 就靠它把最后那半句补回来。收到终帧的不会用上它，见下面那段。
        lines: true,
        lean: false,
        threadId
      });
      const cur = chat.detail;
      if (cur && cur.id === runId) {
        // 正文兜底：**只在这一轮没收到终帧时**才用这一拍的正文。
        // 收到了就是流里定稿的那份，口径一致、更早，别拿事后读的盘上那份去换掉它。
        if (endedRunId !== runId && finalDetail.lines?.length) {
          const lines = finalDetail.lines;
          cur.lines = lines;
          if (cur.thread?.length) {
            const thread = cur.thread.slice();
            const last = thread[thread.length - 1];
            if (last && last.run.id === runId) thread[thread.length - 1] = { run: last.run, lines };
            cur.thread = thread;
          }
        }
        if (finalDetail.context) cur.context = finalDetail.context;
        // 最后一拍补齐：瘦身轮询可能没带上最后一次工具结果 / 产物。
        cur.artifacts = finalDetail.artifacts ?? cur.artifacts;
        cur.artifacts_truncated =
          finalDetail.artifacts_truncated ?? cur.artifacts_truncated;
        cur.tool_calls = finalDetail.tool_calls ?? cur.tool_calls;
      }
      if (st === 'failed') {
        // 不弹窗：错误与原因已经在对话流里那一行上（见上面 `reportFailedRun` 原来的位置）。
        resetAfterVanishedThread(d);
      }
    }
  } catch {
    // 拉不到(执行没了)—— 保持现状,下次轮询再说
  }
}

/// 每 5 秒轮询一次当前执行状态(等价旧版的 `/api/status` 轮询)。
export function pollRunning() {
  const rid = chat.runningRunId;
  if (rid) void reloadRun(rid);
  // 无人值守 / 定时任务在后台自发的轮没有前端发起方 ⇒ 这里认出新的 running run
  // 并接上它的 SSE，否则中栏要等执行完才冒出输出（2026-11-26 用户报）。
  void syncLiveRun();
}

