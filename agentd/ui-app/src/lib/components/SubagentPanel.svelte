<script lang="ts">
  // 右栏「子代理」：这一轮派出去的只读搜索代理**各自翻过什么**。
  //
  // 时间线上它只是一行（`search_agent` 那次工具调用），点开才是这一栏 —— 探索过程
  // 不该占主会话的时间线，但也不能看不见（看不见就停不掉、也查不了它凭什么这么说）。
  //
  // 数据两份，各管一件事（2026-11-16 用户：「子代理输出一行一行蹦，不是逐字打印」）：
  // · 盘上 `logs/<执行 id>-sub.jsonl` 按 400 字攒批写 —— 只作首帧 / 断线重连的权威快照；
  // · 跑动中走独立 SSE `subagent_stream` —— 模型吐一个片段推一帧，跟主回复同一体感。
  // 以前只有每秒一次 GET，后端又攒批，两道批量叠起来就是「一坨一坨」。
  //
  // 形状跟主回复流**同一条规则**（2026-11-04 用户：「这里其实和正常 agent 回复的 UI 流一样」）：
  // 执行中按时间顺序平铺，一轮工具调用/一段思考各占一行、点了才摊开细节；限流重试那段
  // 就地平铺一条带 loading 的状态行（瞬时，重试成功接着吐字就消失）；
  // **整轮结束**那一拍把全过程收成一条「过程 · N 个工具」（拆分与标题都取自 `$lib/timeline`，
  // 不在这里另写一份判据）。
  import { onDestroy } from 'svelte';
  import { api, subagentStreamUrl, type SubRun, type SubStep, type SubStepEvent } from '$lib/api/client';
  import { activeConnection } from '$lib/stores/app.svelte';
  import { chat } from '$lib/stores/chat.svelte';
  import { splitAtLastProc, procLabel, toolNameFromLine, toolHintFromLine, firstLine } from '$lib/timeline';
  import { toolIcon, toolLabel } from '$lib/toolLabels';
  import { streamBody } from '$lib/streamBody';
  import type { Stick } from '$lib/stick';
  import Icon from './Icon.svelte';
  import Empty from './Empty.svelte';
  import Loading from './Loading.svelte';

  let { runId, active = true }: { runId: string; active?: boolean } = $props();

  let subs = $state<SubRun[]>([]);
  let err = $state('');
  let loading = $state(true);
  let scroller: HTMLElement | undefined = $state();
  // 贴底判据跟主会话同一份（`$lib/stick`）：用户往上翻过就停手。
  // 创建/销毁在 `use:streamBody`（onstick 交句柄）；这里只管内容整块换掉时重新认内容容器。
  let stick: Stick | null = null;

  $effect(() => {
    void subs.length;
    const el = scroller;
    if (!el) return;
    const inner = el.firstElementChild;
    if (inner) stick?.observe(inner);
  });

  /// 这一轮还在跑 ⇒ 值得继续读；跑完了读一次就收。
  const running = $derived(!!runId && chat.runningRunId === runId);

  /// 落盘的一步 = 时间线上的一行。`tool` 是**一次调用**，它的结果（`↳` 那行）挂在下面；
  /// 连续的思考/正文切片是同一条流的两截，拼回一行才是原文。
  type SLine =
    | { k: 'tool'; call: string; res: string[] }
    | { k: 'think'; text: string }
    | { k: 'retrying'; text: string }
    | { k: 'text'; text: string }
    | { k: 'err'; text: string };

  // 并行调用时结果是成批后到的（call,call,call,↳,↳,↳）⇒ `↳` 配给**这一段里第一条还没结果**的调用。
  const RES_PREFIX = '↳';
  function toLines(steps: SubStep[]): SLine[] {
    const out: SLine[] = [];
    const last = () => out[out.length - 1];
    for (let si = 0; si < steps.length; si++) {
      const s = steps[si];
      if (s.kind === 'tool') {
        const head = s.text.trimStart();
        if (head.startsWith(RES_PREFIX)) {
          for (let i = out.length - 1; i >= 0 && out[i].k === 'tool'; i--) {
            const t = out[i] as Extract<SLine, { k: 'tool' }>;
            if (t.res.length === 0) {
              t.res.push(head.slice(RES_PREFIX.length).trim());
              break;
            }
          }
          continue;
        }
        out.push({ k: 'tool', call: s.text, res: [] });
      } else if (s.kind === 'think') {
        if (last()?.k === 'think') (last() as Extract<SLine, { k: 'think' }>).text += s.text;
        else out.push({ k: 'think', text: s.text });
      } else if (s.kind === 'retrying') {
        // 瞬时「重试中」：只在这一刻是最后一步时画 loading；重试成功模型接着吐字、
        // 或这一轮收尾，它就不再是最后一步 ⇒ 自动消失（不落盘，见后端 KIND_RETRYING）。
        if (si === steps.length - 1 && running) out.push({ k: 'retrying', text: s.text });
      } else if (s.kind === 'err') {
        out.push({ k: 'err', text: s.text });
      } else {
        if (last()?.k === 'text') (last() as Extract<SLine, { k: 'text' }>).text += s.text;
        else out.push({ k: 'text', text: s.text });
      }
    }
    return out;
  }

  const isProc = (l: SLine): boolean => l.k === 'tool' || l.k === 'think' || l.k === 'retrying';

  let open = $state<Record<string, boolean>>({});

  async function pull(first = false) {
    if (!runId) {
      err = '缺少这一轮的信息';
      loading = false;
      return;
    }
    try {
      const r = await api.runSubagents(runId);
      subs = r;
      err = '';
      // 这一栏要看的**始终是最新那一步**：跑动中跟着长，刚点开（哪怕已经跑完）也落在底部。
      // 贴底交给 `$lib/stick`（内容长高 / 视口变化都会跟）。
      if (running || first) stick?.pin();
      // 快照覆盖掉的可能正是 SSE 刚叠上去的增量 ⇒ 把它清干净，免得下一帧重复。
      pending = [];
    } catch (e) {
      err = e instanceof Error ? e.message : String(e);
    } finally {
      loading = false;
    }
  }

  // SSE 一帧一个模型片段，逐帧写响应式状态会跟着 token 数重算整棵列表 —— 按帧合批，
  // 跟主回复的帧泵同一个道理（这里只合状态写，不做 DOM 重建）。
  let pending: SubStepEvent[] = [];
  let raf = 0;
  function flushSteps() {
    raf = 0;
    const batch = pending;
    pending = [];
    for (const ev of batch) {
      if (ev.run_id !== runId) continue;
      let run = subs.find((r) => r.id === ev.id);
      if (!run) {
        run = { id: ev.id, task: ev.task, steps: [] };
        subs.push(run);
      }
      if (ev.kind === 'task') {
        run.task = ev.text;
        continue; // 标题是 SubRun 的字段，不是一条 step
      }
      run.steps.push({ id: ev.id, task: ev.task, kind: ev.kind, text: ev.text });
    }
  }

  let started = false;
  $effect(() => {
    // 不可见的 tab 不订阅：切回来时 effect 重跑，先补一份快照再接流。
    if (!active) return;
    const id = runId;
    const live = running;
    if (!id) return;
    let alive = true;
    let es: EventSource | undefined;
    const boot = async () => {
      await pull(!started);
      started = true;
      if (!alive) return;
      if (!live || !activeConnection.name) return; // 跑完 / 历史：快照就是终态
      es = new EventSource(subagentStreamUrl(activeConnection.name, id));
      es.onmessage = (m) => {
        try {
          const f = JSON.parse(m.data);
          if (f.t === 'resync') void pull();
          else if (f.t === 'step') {
            pending.push(f as SubStepEvent);
            if (!raf) raf = requestAnimationFrame(flushSteps);
          }
        } catch {
          // 坏帧丢掉；下一帧 / 重连快照会补齐
        }
      };
      es.onerror = () => void pull(); // EventSource 会自己重连，快照补上断开期间的步
    };
    void boot();
    return () => {
      alive = false;
      es?.close();
      if (raf) cancelAnimationFrame(raf);
      raf = 0;
      pending = [];
    };
  });
</script>

<div class="sa">
  <div class="sa-head">
    <span class="sa-dot" class:live={running}></span>
    <span class="sa-title">子代理</span>
    <span class="sa-count">{#if !loading}{subs.length} 个{/if}</span>
    <span class="sa-sp"></span>
    <span class="sa-note">只读 · 不动文件</span>
  </div>

  <div
    class="sa-body pj-selectable"
    use:streamBody={{ pin: true, threshold: 40, onstick: (s) => (stick = s) }}
    role="log"
    aria-label="子代理过程"
    bind:this={scroller}
  >
    {#if loading}
      <div class="sa-load"><Loading /></div>
    {:else}
      <!-- 读不到就当场说，不拿上一批旧内容顶着（失败不藏）。 -->
      {#if err}<p class="sa-err">{err}</p>{/if}
      {#if subs.length === 0 && !err}
        <Empty icon="bot" text="这一轮还没有子代理的记录" />
      {:else}
        {#each subs as s (s.id)}
          {@const ls = toLines(s.steps)}
          {@const sp = splitAtLastProc(ls, isProc)}
          {@const fold = sp.procs.length > 0 && !running}
          {@const pOpen = open[`p:${s.id}`] === true}
          <section class="sa-sub">
            <!-- 任务 prompt 不在这儿常驻（2026-11-16 用户）：那是派活的指令，不是要看的过程；
                 多个子代理靠 `.sa-sub + .sa-sub` 的分隔线区分就够了。要看原文展开主对话那一行。 -->
            <!-- 过程容器**始终存在**，折叠只切 class、不换 DOM 分支（同主流程 2026-10-31 那条）：
                 换分支会在折叠那一帧销毁重建整棵子树，高度先塌再撑 = 肉眼看到的「内容上下滑动」。 -->
            <div class="sa-proc" class:folded={fold} class:open={pOpen}>
              {#if fold}
                <button
                  type="button"
                  class="sa-sum"
                  aria-expanded={pOpen}
                  onclick={() => (open[`p:${s.id}`] = !pOpen)}
                >
                  <span class="sa-ico"><Icon name="wrench" size={12} /></span>
                  <span class="sa-label">{procLabel(sp.procs.map((l) => ({ kind: l.k })))}</span>
                  <span class="proc-chev" class:down={pOpen} aria-hidden="true"></span>
                </button>
              {/if}
              <div class="sa-clip">
                <div class="sa-scroll">
                  <div class="sa-inner">
                    {#each sp.procs as l, i (i)}
                      {@render saLine(l, `${s.id}:${i}`)}
                    {/each}
                  </div>
                </div>
              </div>
            </div>
            {#each sp.final as l, i (sp.procs.length + i)}
              {@render saLine(l, `${s.id}:${sp.procs.length + i}`)}
            {/each}
          </section>
        {/each}
      {/if}
    {/if}
  </div>
</div>

{#snippet saLine(l: SLine, key: string)}
  {#if l.k === 'tool'}
    {@const o = open[key] === true}
    {@const live = running && l.res.length === 0}
    {@const can = l.res.length > 0 || o}
    {@const hint = toolHintFromLine(l.call)}
    <div class="sa-item" class:open={o}>
      <button
        type="button"
        class="sa-row"
        aria-expanded={o}
        onclick={() => { if (can) open[key] = !o; }}
        title={toolNameFromLine(l.call) + (can ? ` · ${o ? '收起结果' : '展开它这一步看到的东西'}` : '')}
      >
        {#if live}
          <span class="sa-spin" aria-label="进行中"></span>
        {:else}
          <!-- 单条工具调用按名字挑图标，跟中栏 / 群时间线同一份映射；
               上面那条折叠汇总代表一组工具，保持扳手。 -->
          <span class="sa-ico"><Icon name={toolIcon(toolNameFromLine(l.call))} size={12} /></span>
        {/if}
        <span class="sa-label sa-name">{toolLabel(toolNameFromLine(l.call))}</span>
        {#if hint}<span class="sa-label sa-mono">{hint}</span>{/if}
        {#if can}
          <span class="proc-chev" class:down={o} aria-hidden="true"></span>
        {/if}
      </button>
      {#if o}
        <div class="sa-steps">
          {#each l.res as r, ri (ri)}
            <div class="sa-res">↳ {r}</div>
          {/each}
        </div>
      {/if}
    </div>
  {:else if l.k === 'retrying'}
    <!-- 限流 / 超时等待期的瞬时状态：spinner + 原因，跟主对话横栏同一口径。
         只在这一刻是最后一步时出现，重试成功接着吐字即消失。 -->
    <p class="sa-retrying">
      <span class="sa-spin" aria-label="重试中"></span>
      <span class="sa-rt-text">{l.text}</span>
    </p>
  {:else if l.k === 'think'}
    {@const o = open[key] === true}
    <!-- 折叠着露**这段思考的第一行**（和内置会话同一条规则，2026-11-05 用户：只显示「思考」太干）。
         原来贴在行尾那截跟着最新字走的跑马灯一起删了：一行不演两件事，
         而且正是它留下「思考停了、右边挂着半句残留」。 -->
    <div class="sa-item" class:open={o}>
      <button type="button" class="sa-row" aria-expanded={o} onclick={() => (open[key] = !o)}>
        <span class="sa-ico"><Icon name="think" size={12} /></span>
        <span class="sa-label">{firstLine(l.text) || '思考'}</span>
        <span class="proc-chev" class:down={o} aria-hidden="true"></span>
      </button>
      {#if o}<p class="sa-think">{l.text}</p>{/if}
    </div>
  {:else if l.k === 'err'}
    <p class="sa-err">{l.text}</p>
  {:else}
    <p class="sa-text">{l.text}</p>
  {/if}
{/snippet}

<style>
  .sa {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    background: var(--color-bg);
  }

  /* 头部跟右栏各面板同一口径（外层已有 tab 头，这里只是汇总条） */
  .sa-head {
    flex: 0 0 auto;
    display: flex;
    align-items: center;
    gap: 7px;
    padding: 8px 12px;
    border-bottom: 1px solid var(--color-border-weak);
    font-size: 11.5px;
    color: var(--color-text-muted);
  }

  .sa-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--color-text-faint);
    flex: 0 0 auto;
  }
  .sa-dot.live {
    background: var(--color-success);
  }

  .sa-title {
    color: var(--color-text-secondary);
    font-weight: 600;
  }

  .sa-count {
    font-family: var(--font-mono);
    font-variant-numeric: tabular-nums;
  }

  .sa-sp {
    flex: 1;
  }

  .sa-note {
    font-size: 10.5px;
    color: var(--color-text-faint);
  }

  .sa-body {
    flex: 1;
    min-height: 0;
    /* 纵向可滚、横向绝不滚：长路径 / 命令再长也在这一栏里折行或被省略，
       不把整栏撑出面板（2026-11-16 用户报 x 方向溢出滚动）。 */
    overflow-y: auto;
    overflow-x: hidden;
    overscroll-behavior: contain;
    padding: 10px 12px 18px;
  }

  .sa-sub {
    min-width: 0;
  }

  .sa-sub + .sa-sub {
    margin-top: 14px;
    padding-top: 14px;
    border-top: 1px solid var(--color-border-weak);
  }

  /* —— 过程条：跟主回复流 `.ai-proc` 同一套（瞬时折、只切 class） —— */
  .sa-proc {
    display: flex;
    flex-direction: column;
    align-items: stretch;
    gap: 7px;
    min-width: 0;
  }

  .sa-sum {
    display: flex;
    align-items: center;
    gap: 6px;
    width: 100%;
    padding: 1px 0;
    border: none;
    background: transparent;
    font-family: inherit;
    font-size: 11.5px;
    color: var(--color-text-muted);
    text-align: left;
    cursor: pointer;
    user-select: none;
  }
  .sa-sum:hover {
    color: var(--color-text-secondary);
  }

  /* 开合**瞬时**，不做缓动（同主流程 2026-11-01 的结论）：塌缩的 200ms 有十几帧中间态，
     和别处在抢滚动。`.sa-scroll` 的 `min-height: 0` 是 `0fr` 能真撑回去的前提。 */
  .sa-clip {
    display: grid;
    /* 列宽钉死在容器宽（minmax(0,1fr)）：否则 grid 轨道按内容的最大宽度算，
       一行 nowrap 的长思考 / 命令会把轨道撑宽，整栏跟着 x 溢出。 */
    grid-template-columns: minmax(0, 1fr);
    grid-template-rows: 1fr;
  }
  .sa-proc.folded .sa-clip {
    grid-template-rows: 0fr;
  }
  .sa-proc.folded.open .sa-clip {
    grid-template-rows: 1fr;
  }
  .sa-scroll {
    min-height: 0;
    /* grid item 默认 min-width:auto，长文本会把整条链撑宽 ⇒ 显式归零。 */
    min-width: 0;
    overflow: hidden;
  }
  .sa-proc:not(.folded) .sa-scroll {
    overflow: visible;
  }

  .sa-inner {
    display: flex;
    flex-direction: column;
    align-items: stretch;
    gap: 7px;
    min-width: 0;
  }

  /* —— 一行过程（工具 / 思考）：默认一行，点了才摊开 —— */
  .sa-item {
    min-width: 0;
  }

  .sa-row {
    display: flex;
    align-items: center;
    gap: 6px;
    width: 100%;
    min-width: 0;
    padding: 1px 0;
    border: 0;
    background: none;
    color: var(--color-text-muted);
    font: inherit;
    font-size: 11.5px;
    text-align: left;
    cursor: pointer;
  }
  .sa-row:hover {
    color: var(--color-text-secondary);
  }

  .sa-ico {
    flex: 0 0 auto;
    display: inline-flex;
    color: var(--color-text-faint);
  }
  /* 限流重试的瞬时状态行：spinner + 原因，不用静态图标（那是事实行才有的）。 */
  .sa-retrying {
    display: flex;
    align-items: flex-start;
    gap: 7px;
    min-width: 0;
    margin: 0;
    padding: 2px 0;
    color: var(--color-text-muted);
    font-size: 11.5px;
    line-height: 1.5;
  }
  .sa-rt-text {
    min-width: 0;
    white-space: normal;
    overflow-wrap: anywhere;
    word-break: break-word;
  }

  .sa-spin {
    flex: 0 0 auto;
    width: 10px;
    height: 10px;
    border-radius: 50%;
    border: 1.5px solid var(--color-border-strong);
    border-top-color: var(--color-primary);
    animation: sa-spin 0.8s linear infinite;
  }
  @keyframes sa-spin {
    to {
      transform: rotate(360deg);
    }
  }

  .sa-label {
    flex: 0 1 auto;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--color-text-secondary);
  }

  /* 中文名不参与压缩：要截断的是后面那截 hint（路径 / 命令）。 */
  .sa-name {
    flex: 0 0 auto;
  }

  /* 工具那一行露的是「名称 · 参数提示」，等宽才读得准（同主流程的工具行）。 */
  .sa-mono {
    font-family: var(--font-mono);
    font-size: 11px;
  }

  /* 折叠箭头用全局那一枚 `.proc-chev`（`styles/desktop.css`）—— 和内置会话的思考行、
     工具行同一枚，不在这里再画一个形状。 */

  .sa-steps {
    margin: 3px 0 2px 18px;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .sa-res {
    font-family: var(--font-mono);
    font-size: 10.5px;
    line-height: 1.5;
    color: var(--color-text-faint);
    white-space: pre-wrap;
    word-break: break-word;
    padding-left: 8px;
  }

  .sa-think {
    margin: 3px 0 2px 18px;
    font-size: 11.5px;
    line-height: 1.6;
    color: var(--color-text-faint);
    white-space: pre-wrap;
  }

  .sa-text {
    margin: 8px 0;
    font-size: 12px;
    line-height: 1.65;
    color: var(--color-text-secondary);
    white-space: pre-wrap;
  }

  .sa-err {
    margin: 8px 0;
    font-size: 11.5px;
    line-height: 1.6;
    color: var(--color-danger);
    white-space: pre-wrap;
  }

  .sa-load {
    padding: 18px 0;
    display: flex;
    justify-content: center;
  }
</style>
