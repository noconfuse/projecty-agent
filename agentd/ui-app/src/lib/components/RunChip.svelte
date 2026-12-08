<script lang="ts">
  // 左栏顶上那枚「运行中」—— **全进程**正在跑什么，一处看全。
  //
  // 为什么要有它（2026-11-04 用户）：界面上原来只有**当前连接**的会话可见
  // （`ThreadList` 按 activeConnection 过滤、`threads.live` 也只拉那一条）。
  // 另一条连接跑满了、卡住了、排在队里，完全隐形；而全局并发是**所有连接合计**
  // 的一道闸 —— 看不见就无从判断「为什么我这轮起不来」。
  //
  // 同时把**本机资源**摆出来：并发上限现在默认按机器规格自动定档
  // （`hostinfo::auto_global_limit`），用户得能看到它凭什么这么定、以及现在还剩多少余量。
  //
  // 面板同时回答两件事：**现在几个在动**（`used`）、**还有几个在等**（`waiting`）。
  // 后者是「点了没反应」的唯一解释 —— 只显示 `used == limit` 的话，用户只看到「满了」。
  import { onMount } from 'svelte';
  import { api, type RunBrief, type Snapshot } from '$lib/api/client';
  import { loadThreads, openThread, threads } from '$lib/stores/chat.svelte';
  import { activeConnection, setActiveConnection } from '$lib/stores/app.svelte';
  import { showChat } from '$lib/stores/bots.svelte';
  import { openDiagnostics } from '$lib/stores/diagnostics.svelte';
  import { registerPoll, wakePoll } from '$lib/polling';
  import Icon from '$lib/components/Icon.svelte';
  import Empty from '$lib/components/Empty.svelte';

  let snap = $state<Snapshot | null>(null);
  let open = $state(false);
  let busy = $state<string | null>(null);
  let btn = $state<HTMLButtonElement | null>(null);
  let menu = $state<HTMLDivElement | null>(null);
  let menuStyle = $state('');

  type Row = { conn: string; run: RunBrief };

  /// 真在跑的执行：`finished_at` 没写、状态还是 running。
  /// 跨连接汇总 —— 这正是这个组件存在的意义。
  const running = $derived<Row[]>(
    (snap?.connections ?? []).flatMap((c) =>
      c.runs
        .filter((r) => !r.finished_at && (r.status ?? 'running') === 'running')
        .map((r) => ({ conn: c.name, run: r }))
    )
  );

  /// 已跑时长每秒走一格（只在面板开着时跑）。
  let nowMs = $state(0);
  $effect(() => {
    if (!open) return;
    nowMs = Date.now();
    const t = setInterval(() => (nowMs = Date.now()), 1000);
    return () => clearInterval(t);
  });

  async function poll() {
    try {
      snap = await api.status();
    } catch {
      /* 后端正在重启 / 配置读坏了：保留上一拍，不清空 —— 清空会让面板突然「什么都没在跑」 */
    }
  }

  /// 「有没有在跑」—— 用**布尔**做 effect 的依赖，不是 `running` 那个数组：
  /// 数组每拍都是新引用，会让 effect 每次轮询后重建定时器（节奏就永远从零开始）。
  /// 布尔值相同时 Svelte 不重跑 effect，节奏才是稳的。
  const busyNow = $derived(running.length > 0);

  // 三档节奏：面板开着 2 秒（要看得出排队在被消化）；有任务在跑 4 秒（角标要跟手）；
  // 全都闲着一律 10 秒（这个接口吐所有连接的运行记录，闲时没必要一直拉）。
  // 节奏交给全局调度器；`open` / `busyNow` 一变就 `wakePoll`，立即按新档位补一拍。
  $effect(() => {
    open;
    busyNow;
    wakePoll('run.status');
  });

  onMount(() => {
    const stop = registerPoll({
      id: 'run.status',
      everyMs: () => (open ? 2000 : busyNow ? 4000 : 10000),
      run: poll
    });
    document.addEventListener('pointerdown', onDocPointerDown, true);
    return () => {
      stop();
      document.removeEventListener('pointerdown', onDocPointerDown, true);
    };
  });

  function onDocPointerDown(e: PointerEvent) {
    if (!open) return;
    const t = e.target as Node | null;
    if (t && (menu?.contains(t) || btn?.contains(t))) return;
    open = false;
  }

  /// 贴在按钮**下沿**往下弹（左栏工具排在顶上，往上没地方）。
  function place() {
    if (!btn) return;
    const r = btn.getBoundingClientRect();
    const w = Math.min(370, window.innerWidth - 16);
    menuStyle = `left:${Math.max(8, Math.min(r.left, window.innerWidth - w - 12))}px; top:${r.bottom + 6}px; width:${w}px;`;
  }

  function toggle() {
    open = !open;
    if (open) {
      place();
      void poll();
    }
  }

  async function stop(row: Row) {
    if (!row.run.id) return;
    busy = row.run.id;
    try {
      await api.stopRun(row.conn, row.run.id);
    } catch {
      /* 409 / 404 = 已经结束了，当无事发生；下一拍自然就没了 */
    } finally {
      busy = null;
      void poll();
    }
  }

  /// 跳到那一轮：先切连接（跨连接时列表要重载），再打开那条会话。
  async function goto(row: Row) {
    open = false;
    if (row.conn !== activeConnection.name) {
      setActiveConnection(row.conn);
      await loadThreads();
    }
    if (!threads.items.some((t) => t.id === row.run.thread_id)) return;
    showChat();
    await openThread(row.run.thread_id);
  }

  function sourceOf(t: string | null | undefined): string {
    if (!t || t === 'manual.run') return '手动';
    if (t === 'schedule.run') return '定时';
    if (t === 'im.run') return '群';
    return '自动';
  }

  /// 来源标签的配色档位（跟文案一一对应，样式见 `.rc-tag.s-*`）。
  function sourceKey(t: string | null | undefined): string {
    if (!t || t === 'manual.run') return 'manual';
    if (t === 'schedule.run') return 'schedule';
    if (t === 'im.run') return 'im';
    return 'auto';
  }

  /// 程序路径 ⇒ 只留文件名。
  /// 2026-11-14 用户：「运行任务这一条，用 CLI 终端时是真的丑，还有一些被压缩」——
  /// 元信息里原来是整条 `/Users/…/.nvm/versions/node/v22.23.2/bin/node`，它一展开就把
  /// 来源标签挤成竖排单字。完整路径留在 `title` 上，悬停能看。
  function progName(p: string): string {
    const base = p.split(/[\\/]/).filter(Boolean).pop() ?? '';
    return base || p;
  }

  /// 「运行中 / 已结束」这类**状态词**不该当标题：后端 `runner.rs` 的 `detail` 默认就写这个，
  /// 拿它当标题等于把章节名重复一遍，真正有信息量的（程序 / 会话）反而没位置。
  const GENERIC_TITLE = /^(运行中|排队中|等待中|已结束|已完成|未开始)$/;

  function clamp(s: string, n = 36): string {
    return s.length > n ? `${s.slice(0, n)}…` : s;
  }

  function titleOf(r: RunBrief): string {
    const said = (r.prompt ?? '').trim().split('\n')[0];
    if (said) return clamp(said);
    const d = (r.detail ?? '').trim();
    if (d && !GENERIC_TITLE.test(d)) return clamp(d);
    // 终端里那一轮本来就没有 prompt：给一句人话，比「运行中」有用
    return r.builtin ? '内置助手' : 'CLI 终端';
  }

  /// 第二行的「用什么在跑」：内置助手，或 CLI 的可执行文件名（全路径当 tooltip）。
  function clientOf(r: RunBrief): string {
    if (r.builtin) return '内置助手';
    return r.program ? progName(r.program) : 'CLI';
  }

  function clientHint(r: RunBrief): string {
    if (r.builtin) return 'Projecty内置助手';
    return r.program || 'CLI';
  }

  function elapsed(at: string): string {
    const t0 = Date.parse(at);
    if (!t0 || !nowMs) return '';
    const s = Math.max(0, Math.floor((nowMs - t0) / 1000));
    if (s < 60) return `${s} 秒`;
    if (s < 3600) return `${Math.floor(s / 60)} 分`;
    return `${Math.floor(s / 3600)} 时 ${Math.floor((s % 3600) / 60)} 分`;
  }

  function gb(bytes: number): string {
    if (!bytes) return '0';
    return (bytes / 1024 ** 3).toFixed(1);
  }

  const host = $derived(snap?.host ?? null);
  const slots = $derived(snap?.slots ?? null);
  /// 内存占用率（0–100），画那根条。
  const memPct = $derived(
    host && host.mem_total > 0
      ? Math.round(((host.mem_total - host.mem_available) / host.mem_total) * 100)
      : 0
  );
  const full = $derived(!!slots && slots.global_used >= slots.global_limit);
  /// 在排队的总数（全局闸前 + 各连接闸前 —— 两层都算，用户只想知道「一共几个在等」）。
  const waitingTotal = $derived(
    (slots?.global_waiting ?? 0) +
      (slots?.connections ?? []).reduce((n, c) => n + (c.waiting ?? 0), 0)
  );
</script>

<button
  class="rc"
  class:on={running.length > 0}
  class:open
  bind:this={btn}
  onclick={toggle}
  title={running.length > 0
    ? `运行中 ${running.length}${waitingTotal > 0 ? `，排队 ${waitingTotal}` : ''}（点击看全局）`
    : '运行状态与本机资源'}
  aria-label={running.length > 0
    ? `运行中 ${running.length} 个任务${waitingTotal > 0 ? `，${waitingTotal} 个在排队` : ''}`
    : '运行状态'}
  aria-haspopup="true"
  aria-expanded={open}
>
  <Icon name="activity" size={15} />
  {#if running.length > 0}
    <span class="rc-n">{running.length > 99 ? '99+' : running.length}</span>
  {/if}
</button>

{#if open}
  <div class="rcm" bind:this={menu} style={menuStyle} role="dialog" aria-label="运行状态">
    <!-- 1. 机器资源：并发上限凭什么定成这样，全看这一块 -->
    {#if host}
      <div class="rc-host">
        <div class="rc-host-row">
          <span class="rc-host-k">内存</span>
          <span class="rc-host-v">{gb(host.mem_total - host.mem_available)} / {gb(host.mem_total)} GB</span>
        </div>
        <div class="rc-bar"><i style="width:{memPct}%"></i></div>
        <div class="rc-host-row">
          <span class="rc-host-k">CPU 负载</span>
          <span class="rc-host-v">
            {host.load1 != null ? `${host.load1.toFixed(1)} / ${host.cpu_cores} 核` : `${host.cpu_cores} 核`}
          </span>
        </div>
      </div>
    {/if}

    <!-- 2. 全局额度：今天还剩几个位置 -->
    {#if slots}
      <div class="rc-slot" class:full>
        <span class="rc-slot-k">并发</span>
        <span class="rc-slot-v">
          {slots.global_used} / {slots.global_limit}
          {#if slots.global_auto}<em
              title="按本机内存和核数自动定档，不会低于单个员工配置的并发数"
              >自动</em
            >{/if}
          {#if slots.global_waiting > 0}
            <span class="rc-wait" title="已经在排队：等前面的跑完就轮到它们">待 {slots.global_waiting}</span>
          {/if}
        </span>
      </div>
      {#if slots.connections.length > 1}
        <div class="rc-conns">
          {#each slots.connections as c (c.name)}
            <div class="rc-conn" class:full={c.used >= c.limit}>
              <span class="rc-conn-n">{c.name}</span>
              <span class="rc-conn-v">
                {c.used}/{c.limit}{#if c.waiting > 0}<i class="rc-conn-w" title="这个员工在排队">待 {c.waiting}</i>{/if}
              </span>
            </div>
          {/each}
        </div>
      {/if}
    {/if}

    <!-- 3. 正在跑的执行 -->
    {#if running.length === 0}
      {#if waitingTotal > 0}
        <div class="rc-empty">{waitingTotal} 个任务在排队等额度</div>
      {:else}
        <Empty icon="zap" text="没有正在执行的任务" size="sm" />
      {/if}
    {:else}
      <div class="rc-list">
        <div class="rc-sec">
          <span>运行中</span>
          <span class="rc-sec-n">{running.length}</span>
        </div>
        {#each running as row (row.conn + row.run.id)}
          <div class="rc-row">
            <!-- 整行都是「跳过去」的靶子（原来只有标题那一条能点，窄得几乎点不中） -->
            <button class="rc-main" onclick={() => void goto(row)} title="跳到这条会话">
              <span class="rc-l1">
                <span class="rc-tag s-{sourceKey(row.run.event_type)}"
                  >{sourceOf(row.run.event_type)}</span
                >
                <span class="rc-t">{titleOf(row.run)}</span>
                <span class="rc-go" aria-hidden="true"><Icon name="chevron-right" size={11} /></span>
              </span>
              <span class="rc-l2">
                <span class="rc-cli" title={clientHint(row.run)}>{clientOf(row.run)}</span>
                <span class="rc-dot">·</span>
                <span class="rc-time">{elapsed(row.run.at)}</span>
                {#if slots && slots.connections.length > 1}
                  <span class="rc-dot">·</span>
                  <span class="rc-conn-tag" title="这个员工">{row.conn}</span>
                {/if}
              </span>
            </button>
            <button
              class="rc-stop"
              onclick={() => void stop(row)}
              disabled={busy === row.run.id}
              title="停止这一轮"
              aria-label="停止这一轮"
            >
              <Icon name="stop" size={11} />
            </button>
          </div>
        {/each}
      </div>
    {/if}

    <!-- 隐蔽入口：诊断面板。平时不露面，只有点开这张运行状态浮层才看得到。 -->
    <button
      class="rc-diag"
      onclick={() => {
        open = false;
        openDiagnostics();
      }}
    >
      <Icon name="activity" size={11} />
      <span>诊断</span>
      <kbd>⌘⇧D</kbd>
    </button>
  </div>
{/if}

<style>
  /* 形态对齐左栏工具排那两枚（`.ghost` / PendingChip）：26px、无边框、hover 才起底 */
  .rc {
    position: relative;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 26px;
    height: 26px;
    padding: 0;
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--color-text-faint);
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .rc:hover,
  .rc.open {
    background: var(--color-hover);
    color: var(--color-text);
  }
  /* 有任务在跑 ⇒ 主色（跟「等你答」那枚同一个待遇，但用词不同：一个是等，一个是在动） */
  .rc.on {
    color: var(--color-primary);
  }
  .rc:focus-visible {
    outline: none;
    box-shadow: var(--color-focus-ring);
  }
  .rc-n {
    position: absolute;
    top: -2px;
    right: -3px;
    min-width: 13px;
    height: 13px;
    padding: 0 3px;
    border-radius: 999px;
    background: var(--color-primary);
    color: var(--color-on-primary);
    font-size: 9px;
    line-height: 13px;
    text-align: center;
    box-sizing: border-box;
    pointer-events: none;
  }

  .rcm {
    position: fixed;
    z-index: 60;
    padding: 8px;
    border-radius: var(--radius-md);
    background: var(--color-surface-raised);
    box-shadow: var(--shadow-popover);
    color: var(--color-text);
  }
  /* ⚠️ 左栏工具排在 mac 桌面窗口里是拖窗区（`.left-tools` 设了 app-region: drag），
     浮层是 div、会继承 —— 不点名 no-drag 的话里面按钮点下去是拖窗口。 */
  :global(html.plat-mac-projecty) .rcm {
    -webkit-app-region: no-drag;
    app-region: no-drag;
  }

  /* ── 机器资源 ── */
  .rc-host {
    padding: 2px 2px 8px;
  }
  .rc-host-row {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    gap: 8px;
    font-size: 11px;
  }
  .rc-host-row + .rc-bar {
    margin: 4px 0 6px;
  }
  .rc-host-k {
    color: var(--color-text-muted);
  }
  .rc-host-v {
    color: var(--color-text-secondary);
    font-variant-numeric: tabular-nums;
  }
  .rc-bar {
    height: 3px;
    border-radius: 999px;
    background: var(--color-surface-sunken);
    overflow: hidden;
  }
  .rc-bar i {
    display: block;
    height: 100%;
    background: var(--color-primary);
    opacity: 0.75;
    transition: width 400ms ease;
  }

  /* ── 额度 ── */
  .rc-slot {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    padding: 6px 2px;
    border-top: 1px solid var(--color-border-weak);
    font-size: 11.5px;
  }
  .rc-slot-k {
    color: var(--color-text-muted);
  }
  .rc-slot-v {
    color: var(--color-text);
    font-variant-numeric: tabular-nums;
  }
  .rc-slot-v em {
    margin-left: 5px;
    padding: 0 4px;
    border-radius: 3px;
    background: var(--color-primary-soft);
    color: var(--color-primary);
    font-size: 9.5px;
    font-style: normal;
  }
  /* 排队：跟「满了」分开着色 —— 满了是坏消息，排队是「在推进」 */
  .rc-wait {
    margin-left: 6px;
    color: var(--color-warning);
    font-variant-numeric: tabular-nums;
  }
  .rc-slot.full .rc-wait {
    color: inherit;
    font-weight: 600;
  }
  /* 满了标红：再起一轮会被挡住，这是最该一眼看见的事 */
  .rc-slot.full .rc-slot-v {
    color: var(--color-danger);
    font-weight: 600;
  }

  .rc-conns {
    display: flex;
    flex-wrap: wrap;
    gap: 4px 8px;
    padding: 0 2px 7px;
  }
  .rc-conn {
    display: inline-flex;
    align-items: baseline;
    gap: 4px;
    font-size: 10.5px;
    color: var(--color-text-muted);
  }
  .rc-conn-v {
    font-variant-numeric: tabular-nums;
    color: var(--color-text-faint);
  }
  .rc-conn.full .rc-conn-v {
    color: var(--color-danger);
  }
  .rc-conn-w {
    margin-left: 4px;
    color: var(--color-warning);
    font-style: normal;
  }

  /* ── 执行列表 ── */
  .rc-list {
    max-height: 46vh;
    overflow-y: auto;
    border-top: 1px solid var(--color-border-weak);
    padding: 2px 0 4px;
  }
  /* 列表的小标题：把「运行中」这三个字放回它该在的位置。
     2026-11-14 之前它压根没有标题 —— 而后端 `detail` 默认又写「运行中」，
     于是那三个字被当成了每一行的标题，一列灰字叠着一列灰字。 */
  .rc-sec {
    display: flex;
    align-items: baseline;
    gap: 5px;
    padding: 7px 4px 3px;
    font-size: 10px;
    letter-spacing: 0.06em;
    color: var(--color-text-faint);
    text-transform: uppercase;
  }
  .rc-sec-n {
    font-variant-numeric: tabular-nums;
    color: var(--color-text-muted);
  }

  /* 一行两条线：① 来源 + 标题（主）  ② 程序 · 时长 · 连接（次）。
     右侧固定一列放停止键 —— 用 grid 而不是 flex，停止键才不会跟着标题一起被挤。 */
  .rc-row {
    display: grid;
    grid-template-columns: minmax(0, 1fr) auto;
    /* 停止键对齐**标题那一条**，不是整个两行块的正中 —— 后者会浮在两条线中间 */
    align-items: start;
    gap: 6px;
    padding: 6px 4px 6px 3px;
    border-radius: 5px;
    transition: background var(--transition-fast);
  }
  .rc-row:hover {
    background: var(--color-hover);
  }
  .rc-row + .rc-row {
    border-top: 1px solid var(--color-border-weak);
  }
  .rc-main {
    display: flex;
    flex-direction: column;
    gap: 3px;
    min-width: 0;
    padding: 0;
    border: none;
    background: transparent;
    text-align: left;
    cursor: pointer;
  }
  .rc-main:focus-visible {
    outline: none;
    box-shadow: var(--color-focus-ring);
    border-radius: 4px;
  }
  .rc-l1,
  .rc-l2 {
    display: flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
  }
  .rc-t {
    flex: 1 1 auto;
    min-width: 0;
    overflow: hidden;
    font-size: 12px;
    line-height: 1.35;
    color: var(--color-text);
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .rc-go {
    flex: 0 0 auto;
    display: inline-flex;
    margin-left: -2px;
    color: var(--color-text-faint);
    opacity: 0;
    transition: opacity var(--transition-fast);
  }
  .rc-row:hover .rc-go,
  .rc-main:focus-visible .rc-go {
    opacity: 1;
  }
  .rc-l2 {
    font-size: 10.5px;
    line-height: 1.4;
    color: var(--color-text-muted);
  }
  /* 程序名：能长能短（`node` / `claude` / 一长串路径的病夫），所以给它 ellipsis 但不给 flex:1，
     否则它会把右边的时长顶出可视区。 */
  .rc-cli {
    flex: 0 1 auto;
    min-width: 0;
    overflow: hidden;
    font-family: var(--font-mono);
    font-size: 10px;
    color: var(--color-text-secondary);
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .rc-dot {
    flex: 0 0 auto;
    color: var(--color-text-faint);
  }
  .rc-time,
  .rc-conn-tag {
    flex: 0 0 auto;
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }
  .rc-conn-tag {
    min-width: 0;
    max-width: 72px;
    overflow: hidden;
    color: var(--color-text-faint);
    text-overflow: ellipsis;
  }

  /* 来源标签：**必须 flex:none + nowrap**。
     原来是可收缩的 flex 子项，一遇到长路径就被压成一字宽，「手动」竖排成「手 / 动」。 */
  .rc-tag {
    flex: 0 0 auto;
    /* 固定一个下限宽度：一行的标签是「群」（1 字）、下一行是「手动」（2 字），
       不定宽的话每行标题的起点会错开，扫读时像没对齐。 */
    min-width: 30px;
    box-sizing: border-box;
    text-align: center;
    padding: 1px 5px;
    border-radius: 4px;
    background: var(--color-surface-sunken);
    color: var(--color-text-secondary);
    font-size: 9.5px;
    line-height: 1.5;
    white-space: nowrap;
  }
  .rc-tag.s-schedule {
    background: color-mix(in srgb, var(--type-design) 16%, transparent);
    color: color-mix(in srgb, var(--type-design) 70%, var(--color-text));
  }
  .rc-tag.s-im {
    background: color-mix(in srgb, var(--type-teal) 16%, transparent);
    color: color-mix(in srgb, var(--type-teal) 62%, var(--color-text));
  }
  .rc-tag.s-auto {
    background: var(--color-primary-soft);
    color: var(--color-primary);
  }

  .rc-stop {
    flex: 0 0 auto;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 20px;
    height: 20px;
    margin-top: -1px;
    padding: 0;
    border: none;
    border-radius: 4px;
    background: transparent;
    color: var(--color-text-faint);
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .rc-stop:hover:not(:disabled) {
    background: color-mix(in srgb, var(--color-danger) 14%, transparent);
    color: var(--color-danger);
  }
  .rc-stop:disabled {
    opacity: 0.4;
    cursor: not-allowed;
  }
  .rc-stop:focus-visible {
    outline: none;
    box-shadow: var(--color-focus-ring);
  }

  .rc-empty {
    padding: 12px 4px;
    border-top: 1px solid var(--color-border-weak);
    font-size: 11.5px;
    color: var(--color-text-muted);
    text-align: center;
  }

  /* 诊断入口：跟列表同一层，但更安静 —— 它是给排查用的，不该像「运行中」那样抢眼。 */
  .rc-diag {
    display: flex;
    align-items: center;
    gap: 5px;
    width: 100%;
    margin-top: 4px;
    padding: 6px 3px 2px;
    border: none;
    border-top: 1px solid var(--color-border-weak);
    background: transparent;
    color: var(--color-text-faint);
    font-size: 10.5px;
    text-align: left;
    cursor: pointer;
  }
  .rc-diag:hover {
    color: var(--color-text);
  }
  .rc-diag kbd {
    margin-left: auto;
    font-family: var(--font-mono);
    font-size: 9.5px;
    color: var(--color-text-faint);
  }
</style>
