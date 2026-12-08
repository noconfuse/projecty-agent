<script lang="ts">
  // 隐蔽诊断面板 —— 只在打开时采样，关掉即零开销。
  //
  // 它回答的不是「谁在跑」（那是 `RunChip`），而是「慢在哪」：
  //   · 这一轮卡在工具还是等模型、已经跑了多久、上下文涨到多少；
  //   · 最近哪些工具最慢、有没有工具挂住不回；
  //   · 工作区搜索刚才花了多久、读了多少字节；
  //   · 终端吞吐 / 滚动缓冲 / 订阅数；
  //   · agentd 本体和子进程各占多少内存、编辑器 CM 实例数、常驻轮询数。
  //
  // 数据源 `GET /api/diagnostics`（1 秒一拍）。**前端那段不再重复造**：
  // DOM / JS 堆 / 长任务 / CPU profile 用 WKWebView 自带的 Web Inspector 看；
  // 这里只留它看不到的后端 / 产品运行时指标。
  import { onMount } from 'svelte';
  import { api, type Diagnostics, type DiagRun, type DiagTool, type RunDetail } from '$lib/api/client';
  import { atMs } from '$lib/time';
  import {
    closeDiagnostics,
    diagnostics,
    persistDiagnosticsHeight,
    setDiagnosticsHeight,
    toggleDiagnosticsCollapsed
  } from '$lib/stores/diagnostics.svelte';
  import { editorMetrics } from '$lib/stores/editor-metrics.svelte';
  import { pollingStats } from '$lib/polling';
  import Icon from '$lib/components/Icon.svelte';

  let data = $state<Diagnostics | null>(null);
  let err = $state('');
  let inflight = false;

  // 它是**底部控制台**，不是模态框：主界面会让出一条高度，输入框和编辑器都还看得见。
  // `diagnostics.collapsed` 只收起内容，标题栏那排实时数字还留着。
  let dragging = false;
  let dragY = 0;
  let dragH = 0;
  let panelEl = $state<HTMLElement | null>(null);

  function startResize(e: PointerEvent) {
    if (e.button !== 0) return;
    dragging = true;
    dragY = e.clientY;
    dragH = diagnostics.height;
    e.preventDefault();
  }

  // 终端吞吐：累计字节两拍差值（不在后端维护滑动窗口）
  let lastPtyBytes = 0;
  let lastPtyAt = 0;
  let ptyRate = $state(0);

  // 只留**Web Inspector 看不到**的产品指标（CM 实例数 / 常驻轮询数）；
  // DOM 节点、JS 堆、长任务交给 WKWebView 自带的 Web Inspector，别在这里重复造。
  let pollers = $state<{ tasks: number; hidden: boolean; running: number }>({
    tasks: 0,
    hidden: false,
    running: 0
  });

  async function poll() {
    if (inflight) return;
    inflight = true;
    try {
      const d = await api.diagnostics();
      const now = Date.now();
      if (lastPtyAt && d.pty.bytes_out >= lastPtyBytes) {
        const dt = Math.max(1, now - lastPtyAt);
        ptyRate = ((d.pty.bytes_out - lastPtyBytes) * 1000) / dt;
      }
      lastPtyBytes = d.pty.bytes_out;
      lastPtyAt = now;
      data = d;
      err = '';
      pollers = pollingStats();
    } catch (e) {
      err = e instanceof Error ? e.message : String(e);
    } finally {
      inflight = false;
    }
  }

  onMount(() => {
    void poll();
    const timer = setInterval(() => void poll(), 1000);

    // 拖高度：贴近底边往上拖 = 变高。松手才写 localStorage，拖动过程不写盘。
    const onMove = (e: PointerEvent) => {
      if (!dragging) return;
      setDiagnosticsHeight(dragH + (dragY - e.clientY));
    };
    const onUp = () => {
      if (!dragging) return;
      dragging = false;
      persistDiagnosticsHeight();
    };
    window.addEventListener('pointermove', onMove);
    window.addEventListener('pointerup', onUp);
    window.addEventListener('pointercancel', onUp);

    // Esc 只在**焦点在控制台里**时关：它是常驻面板，不能把编辑器里的 Esc 吃掉。
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return;
      const t = e.target as Node | null;
      if (!t || !panelEl?.contains(t)) return;
      e.preventDefault();
      closeDiagnostics();
    };
    window.addEventListener('keydown', onKey);
    return () => {
      clearInterval(timer);
      window.removeEventListener('pointermove', onMove);
      window.removeEventListener('pointerup', onUp);
      window.removeEventListener('pointercancel', onUp);
      window.removeEventListener('keydown', onKey);
    };
  });

  const active = $derived(
    (data?.runs ?? []).filter((r) => r.status === 'running' || r.status === 'idle')
  );
  const finished = $derived((data?.runs ?? []).filter((r) => !active.includes(r)));
  const shownRuns = $derived([...active, ...finished].slice(0, 8));

  function bytes(n?: number | null): string {
    if (n == null) return '—';
    if (n < 1024) return `${n} B`;
    const units = ['KB', 'MB', 'GB', 'TB'];
    let v = n / 1024;
    let i = 0;
    while (v >= 1024 && i < units.length - 1) {
      v /= 1024;
      i++;
    }
    return `${v < 10 ? v.toFixed(1) : Math.round(v)} ${units[i]}`;
  }

  function ms(n?: number | null): string {
    if (n == null) return '—';
    if (n < 1000) return `${Math.round(n)}ms`;
    const s = n / 1000;
    if (s < 10) return `${s.toFixed(1)}s`;
    if (s < 60) return `${Math.round(s)}s`;
    return `${Math.floor(s / 60)}m${Math.round(s % 60)}s`;
  }

  function secs(n: number): string {
    if (n < 60) return `${n}s`;
    if (n < 3600) return `${Math.floor(n / 60)}m`;
    return `${Math.floor(n / 3600)}h ${Math.floor((n % 3600) / 60)}m`;
  }

  function tokens(n?: number | null): string {
    if (n == null) return '—';
    if (n < 1000) return `${n}`;
    if (n < 1_000_000) return `${(n / 1000).toFixed(1)}k`;
    return `${(n / 1_000_000).toFixed(2)}M`;
  }

  function phaseLabel(r: DiagRun): string {
    switch (r.phase) {
      case 'tool':
        return '工具';
      case 'model':
        return '等模型';
      case 'retry':
        return '重试等待';
      case 'compact':
        return '压缩中';
      case 'idle':
        return '等你输入';
      case 'running':
        return '运行中';
      case 'ok':
        return '完成';
      case 'failed':
        return '失败';
      case 'stopped':
        return '已停';
      case 'interrupted':
        return '已中断';
      default:
        return r.phase;
    }
  }

  function phaseClass(r: DiagRun): string {
    if (r.phase === 'retry') return 'warn';
    if (r.phase === 'tool' || r.phase === 'model' || r.phase === 'compact' || r.phase === 'running')
      return 'live';
    if (r.phase === 'failed') return 'bad';
    return '';
  }

  function toolKey(t: DiagTool, i: number): string {
    return `${t.run_id}:${t.name}:${t.at}:${i}`;
  }

  // ── 执行瀑布图：点「最近的执行」任何一行展开 ─────────────────────────────
  // 一根条 = 一段时间：模型调用 / 压缩 / 重试来自 `trace`，工具来自 `tool_calls`
  //（各自带精确起止）。`ask_user` 单独归类成「等你」—— 那是人在思考，
  // 不是工具慢（2026-11-15 讨论：慢榜的教训，等人的时间不许混进任何一档）。
  type WfSeg = {
    kind: 'model' | 'compact' | 'retry' | 'tool' | 'wait';
    label: string;
    off: number;
    dur: number;
    failed: boolean;
    tip: string;
  };
  type Wf = {
    segs: WfSeg[];
    elapsed: number;
    totals: Record<WfSeg['kind'], number>;
  };
  let wfRunId = $state<string | null>(null);
  let wfLoading = $state(false);
  let wfErr = $state('');
  let wf = $state<Wf | null>(null);
  /// 悬停读数：鼠标正压着的那根条的人话（原生 title 在桌面端不可靠）。
  let wfHint = $state('');

  async function toggleWaterfall(r: DiagRun) {
    if (wfRunId === r.id) {
      wfRunId = null;
      wf = null;
      wfErr = '';
      return;
    }
    wfRunId = r.id;
    wf = null;
    wfErr = '';
    wfLoading = true;
    try {
      // `lines:false`：瀑布图只要 trace + tool_calls，正文那一大包不拉。
      const d = await api.run(r.conn, r.id, false, undefined, { lines: false, threadId: r.thread_id });
      wf = buildWaterfall(d);
    } catch (e) {
      wfErr = e instanceof Error ? e.message : String(e);
    } finally {
      wfLoading = false;
    }
  }

  function buildWaterfall(d: RunDetail): Wf {
    const base = atMs(d.at);
    // 还在跑 ⇒ 最后一段画到「现在」；跑完 ⇒ 画到结束。
    const nowMs = Date.now();
    const endMs = d.finished_at ? atMs(d.finished_at) : nowMs;
    const elapsed = Math.max(1000, endMs - base);
    const segs: WfSeg[] = [];
    let modelNo = 0;
    const push = (
      kind: WfSeg['kind'],
      label: string,
      at: string | null | undefined,
      fin: string | null | undefined,
      failed: boolean,
      tip: string
    ) => {
      if (!at) return;
      const start = atMs(at);
      if (!start) return;
      const off = Math.max(0, start - base);
      const dur = Math.max(1, (fin ? atMs(fin) || nowMs : nowMs) - Math.max(base, start));
      segs.push({ kind, label, off, dur, failed, tip });
    };
    for (const s of d.trace ?? []) {
      const tok = s.input_tokens
        ? ` · in ${tokens(s.input_tokens)}${s.output_tokens ? ` / out ${tokens(s.output_tokens)}` : ''}`
        : '';
      if (s.kind === 'model') {
        modelNo += 1;
        push(
          'model',
          '等模型',
          s.at,
          s.finished_at,
          !!s.failed,
          `等模型（第 ${modelNo} 次）${tok} · ${ms(s.duration_ms)}${s.failed ? ' · 失败' : ''}`
        );
      } else {
        const name = s.kind === 'compact' ? '上下文压缩' : s.label || '重试退避';
        push(s.kind, s.label || name, s.at, s.finished_at, !!s.failed, `${name}${tok} · ${ms(s.duration_ms)}`);
      }
    }
    for (const t of d.tool_calls ?? []) {
      if (!t.at || t.duration_ms == null) continue;
      const wait = t.name === 'ask_user';
      push(
        wait ? 'wait' : 'tool',
        t.name,
        t.at,
        t.finished_at ?? null,
        t.is_error === true,
        `${t.name}${wait ? '（在等你回答）' : ''} · ${ms(t.duration_ms)}${t.is_error === true ? ' · 出错了' : ''}`
      );
    }
    segs.sort((a, b) => a.off - b.off);
    const totals: Record<WfSeg['kind'], number> = { model: 0, compact: 0, retry: 0, tool: 0, wait: 0 };
    for (const s of segs) totals[s.kind] += s.dur;
    return { segs, elapsed, totals };
  }

  const WF_LEGEND: Array<[WfSeg['kind'], string]> = [
    ['model', '等模型'],
    ['tool', '工具'],
    ['wait', '等你'],
    ['compact', '压缩'],
    ['retry', '重试']
  ];

  const memPct = $derived(
    data?.host && data.host.mem_total > 0
      ? Math.round(((data.host.mem_total - data.host.mem_available) / data.host.mem_total) * 100)
      : 0
  );
</script>

<section
  class="diag-dock"
  class:collapsed={diagnostics.collapsed}
  bind:this={panelEl}
  style="height:{diagnostics.collapsed ? 34 : diagnostics.height}px"
  aria-label="诊断控制台"
>
  <!-- 顶边可拖：往上拖变高，松手记住。它是控制台，不是弹窗 —— 不挡点击、不抢焦点。 -->
  <div
    class="grip"
    role="separator"
    aria-orientation="horizontal"
    aria-label="拖动调整高度"
    title="拖动调整高度"
    onpointerdown={startResize}
  ></div>

  <header class="diag-head">
    <span class="diag-title">诊断</span>
    {#if data}
      <div class="summary">
        <span><b>{bytes(data.self_rss)}</b> agentd</span>
        <span><b>{active.length}</b> 运行</span>
        <span><b>{data.slots.global_used}/{data.slots.global_limit}</b> 并发</span>
        {#if data.running_tools.length > 0}
          <span class="warn"><b>{data.running_tools.length}</b> 工具挂住</span>
        {/if}
        {#if data.search}<span><b>{data.search.elapsed_ms}ms</b> 搜索</span>{/if}
        {#if ptyRate > 0}<span><b>{bytes(ptyRate)}/s</b> 终端</span>{/if}
      </div>
    {:else}
      <span class="muted">采样中…</span>
    {/if}
    <span class="diag-note">打开时每秒采样 · 不挡操作</span>
    <button
      class="diag-btn"
      onclick={toggleDiagnosticsCollapsed}
      title={diagnostics.collapsed ? '展开' : '收起'}
      aria-label={diagnostics.collapsed ? '展开' : '收起'}
      aria-expanded={!diagnostics.collapsed}
    >
      <Icon name={diagnostics.collapsed ? 'chevron-up' : 'chevron-down'} size={13} />
    </button>
    <button class="diag-btn" onclick={closeDiagnostics} title="关闭 (⌘⇧D)" aria-label="关闭">
      <Icon name="close" size={13} />
    </button>
  </header>

  {#if !diagnostics.collapsed}
    <div class="diag-body">
      {#if err}
        <div class="diag-err">{err}</div>
      {:else if !data}
        <div class="diag-empty">采样中…</div>
      {:else}
        <!-- 1. 一屏看全本机 / 进程 / 并发 -->
        <div class="cards">
          <div class="card">
            <div class="k">agentd</div>
            <div class="v">{bytes(data.self_rss)}</div>
            <div class="sub">pid {data.pid} · 已运行 {secs(data.uptime_secs)}</div>
          </div>
          <div class="card">
            <div class="k">系统内存</div>
            <div class="v">
              {data.host ? `${bytes(data.host.mem_total - data.host.mem_available)} / ${bytes(data.host.mem_total)}` : '—'}
            </div>
            {#if data.host}
              <div class="bar"><i style="width:{memPct}%"></i></div>
              <div class="sub">{memPct}% 已用</div>
            {:else}
              <div class="sub">采不到</div>
            {/if}
          </div>
          <div class="card">
            <div class="k">CPU 负载</div>
            <div class="v">
              {data.host?.load1 != null ? data.host.load1.toFixed(1) : '—'}
              <span class="unit">/ {data.host?.cpu_cores ?? '—'} 核</span>
            </div>
            <div class="sub">1 分钟平均</div>
          </div>
          <div class="card">
            <div class="k">并发</div>
            <div class="v">
              {data.slots.global_used} / {data.slots.global_limit}
              {#if data.slots.global_waiting > 0}<span class="warn">待 {data.slots.global_waiting}</span>{/if}
            </div>
            <div class="sub">{data.slots.global_auto ? '按本机自动定档' : '配置写死'}</div>
          </div>
          <div class="card">
            <div class="k">运行中</div>
            <div class="v">{active.length}</div>
            <div class="sub">
              {active.filter((r) => r.phase === 'tool').length} 卡在工具 ·
              {active.filter((r) => r.phase === 'model').length} 等模型
            </div>
          </div>
          <div class="card">
            <div class="k">终端</div>
            <div class="v">{data.pty.sessions} 个</div>
            <div class="sub">
              {data.pty.watchers} 个连接 · {bytes(data.pty.scrollback_bytes)} 缓冲
              {#if ptyRate > 0}<span class="warn"> · {bytes(ptyRate)}/s</span>{/if}
              {#if data.pty.lagged > 0}
                <span class="warn" title="浏览器消费落后，被迫全量重同步"> · 重同步 {data.pty.lagged}</span>
              {/if}
            </div>
          </div>
        </div>

        <!-- 2. 这一轮慢在工具还是等模型。行首箭头 = 可展开瀑布图（右侧不再写说明）。 -->
        <section class="block">
          <div class="block-head">
            <span title="点一行展开这一轮的时间轴">最近的执行</span>
          </div>
          {#if shownRuns.length === 0}
            <div class="none">还没有执行记录</div>
          {:else}
            <div class="rows">
              {#each shownRuns as r (r.id)}
                <div
                  class="row clickable"
                  class:open={wfRunId === r.id}
                  class:ended={!active.includes(r)}
                  role="button"
                  tabindex="0"
                  onclick={() => toggleWaterfall(r)}
                  onkeydown={(e) => (e.key === 'Enter' || e.key === ' ') && toggleWaterfall(r)}
                  title="点开看这一轮的时间花在哪"
                >
                  <span class="tag {phaseClass(r)}">
                    {phaseLabel(r)}{#if r.phase_ms != null}<span class="phase-ms">{ms(r.phase_ms)}</span>{/if}
                  </span>
                  <span class="title" title={r.title}>{r.title}</span>
                  <span class="num">{ms(r.elapsed_ms)}</span>
                  <span class="num token" title="上下文峰值 / 累计输入 / 累计输出">
                    ctx {tokens(r.peak_input_tokens)} · in {tokens(r.input_tokens)} · out {tokens(r.output_tokens)}
                  </span>
                  <span class="num" title="工具数 / 最慢一个">
                    {r.tool_count} 步{r.slowest_tool_ms != null ? ` · 最慢 ${ms(r.slowest_tool_ms)}` : ''}
                  </span>
                  <span class="num mem" title={r.pid ? `pid ${r.pid}` : '内置助手没有子进程'}>
                    {bytes(r.rss)}
                  </span>
                </div>
                {#if wfRunId === r.id}
                  <!-- 瀑布图：一根条一段时间，按真实起止等比摆放。
                       空白 = 没有计段的零头（快照、上下文拼装等），不硬凑满条。 -->
                  <div class="wf">
                    {#if wfLoading}
                      <span class="none">拉取中…</span>
                    {:else if wfErr}
                      <span class="none warn-text">{wfErr}</span>
                    {:else if wf}
                      <div
                        class="wf-track"
                        onmouseleave={() => (wfHint = '')}
                      >
                        {#each wf.segs as s, i (`${s.kind}:${s.off}:${i}`)}
                          <i
                            class="seg {s.kind}"
                            class:failed={s.failed}
                            style="left:{(s.off / wf.elapsed) * 100}%; width:{Math.max(0.6, (s.dur / wf.elapsed) * 100)}%"
                            title={s.tip}
                            onmouseenter={() => (wfHint = s.tip)}
                          ></i>
                        {/each}
                      </div>
                      <!-- 悬停读数：桌面上原生 title 提示不可靠，这里直接写在图下面 ——
                           上一行是刚悬停那段的人话，没悬停时是提示语。 -->
                      <div class="wf-hint">{wfHint || '把鼠标放到条上，看这一段是什么'}</div>
                      <div class="wf-legend">
                        {#each WF_LEGEND as [kind, name] (kind)}
                          {#if wf.totals[kind] > 0}
                            <span class="wf-item"><i class="sw {kind}"></i>{name} {ms(wf.totals[kind])}</span>
                          {/if}
                        {/each}
                        <span class="wf-note">条长按真实耗时等比</span>
                      </div>
                    {/if}
                  </div>
                {/if}
              {/each}
            </div>
          {/if}
        </section>

        <!-- 3. 已经挂住的工具优先 -->
        {#if data.running_tools.length > 0}
          <section class="block alert">
            <div class="block-head"><span title="按已等时长降序">还没回结果的工具</span></div>
            <div class="rows">
              {#each data.running_tools as t, i (toolKey(t, i))}
                <div class="row minor">
                  <span class="tag live">工具</span>
                  <span class="title mono">{t.name}</span>
                  <span class="num">{ms(t.ms)}</span>
                  <span class="num dim">{t.run_id.slice(0, 8)}</span>
                </div>
              {/each}
            </div>
          </section>
        {/if}

        <!-- 4. 工具耗时画像：慢 = 比这个工具自己的正常水平（P50）慢。
             等用户的调用（ask_user）不进榜 —— 人在思考，不是工具慢。 -->
        <section class="block">
          <div class="block-head">
            <span title="最近轮次的已完成调用，越靠前越忽快忽慢">工具耗时画像</span>
          </div>
          {#if (data.tool_stats ?? []).filter((t) => !t.human_wait).length === 0}
            <div class="none">还没有工具耗时样本（跑一轮工具就有了）</div>
          {:else}
            <div class="rows">
              <div class="row stat stat-head">
                <span class="dim">次数 / 失败</span>
                <span class="dim">工具</span>
                <span class="dim" title="中位数：这个工具的正常水平">P50</span>
                <span class="dim" title="P95：比它还慢的调用只有 5%">P95</span>
                <span class="dim" title="最慢一次">最慢</span>
              </div>
              {#each data.tool_stats.filter((t) => !t.human_wait) as t (t.name)}
                <div class="row stat">
                  <span class="tag" class:bad={t.failures > 0} title={t.failures > 0 ? `有 ${t.failures} 次失败` : '全部成功'}>
                    {t.count} 次{t.failures > 0 ? ` · 败 ${t.failures}` : ''}
                  </span>
                  <span class="title mono" title={t.name}>{t.name}</span>
                  <span class="num">{ms(t.p50)}</span>
                  <span class="num" class:p95-hot={t.p95 > t.p50 * 3} title="P95：慢的那一撮">{ms(t.p95)}</span>
                  <span class="num dim" title="最慢一次">{ms(t.max)}</span>
                </div>
              {/each}
            </div>
          {/if}
          {#if (data.tool_stats ?? []).some((t) => t.human_wait)}
            <!-- 等你的工具：同一个网格、同一列位，只是尾部说明跨三列 —— 别另起一套列宽。 -->
            <div class="rows">
              {#each data.tool_stats.filter((t) => t.human_wait) as t (t.name)}
                <div class="row stat waitrow">
                  <span class="tag warn">{t.count} 次</span>
                  <span class="title mono">{t.name}</span>
                  <span class="num dim wait-note">
                    时长是人在思考，不算工具慢 · 合计 {ms(t.total_ms)}
                  </span>
                </div>
              {/each}
            </div>
          {/if}
        </section>

        <!-- 5. 搜索 / 终端 / 前端 -->
        <section class="block">
          <div class="block-head"><span title="现扫工作目录，不建索引">最近一次搜索</span></div>
          {#if data.search}
            <div class="kv">
              <span class="k">词</span><span class="v mono">{data.search.q || '（空）'}</span>
              <span class="k">耗时</span><span class="v">{data.search.elapsed_ms}ms</span>
              <span class="k">读取</span><span class="v">{bytes(data.search.scanned_bytes)} · {data.search.scanned} 个文件</span>
              <span class="k">命中</span><span class="v">{data.search.files} 个文件 · {data.search.lines} 处</span>
              {#if data.search.truncated}<span class="k">状态</span><span class="v warn">没列全（撞上限）</span>{/if}
              {#if data.search.cancelled}<span class="k">状态</span><span class="v warn">被取消（改了搜索词）</span>{/if}
            </div>
          {:else}
            <div class="none">这次启动还没搜过</div>
          {/if}
        </section>

        <section class="block">
          <div class="block-head">
            <span title="Web Inspector 看不到的那几项">产品运行时</span>
          </div>
          <div class="kv">
            <span class="k">编辑器 CM</span>
            <span class="v">
              {editorMetrics.alive} 个实例
              <span class="muted">· 不可见且无未保存改动的文件 tab 会挂起</span>
            </span>
            <span class="k">常驻轮询</span>
            <span class="v">
              {pollers.tasks} 条{pollers.hidden ? ' · 窗口不可见，已暂停' : ''}{#if pollers.running > 0} · {pollers.running} 条在飞{/if}
            </span>
            <span class="k">终端吞吐</span><span class="v">{ptyRate > 0 ? `${bytes(ptyRate)}/s` : '—'}</span>
          </div>
        </section>
      {/if}
    </div>
  {/if}
</section>

<style>
  /* 底部控制台：贴住窗口下沿，不铺遮罩、不抢焦点。上面该点哪儿点哪儿。 */
  .diag-dock {
    position: fixed;
    left: 0;
    right: 0;
    bottom: 0;
    z-index: 70;
    display: flex;
    flex-direction: column;
    max-height: 80vh;
    border-top: 1px solid var(--color-border);
    background: var(--color-surface-raised);
    box-shadow: 0 -8px 28px rgba(0, 0, 0, 0.16);
    color: var(--color-text);
    overflow: hidden;
  }
  .diag-dock.collapsed {
    box-shadow: 0 -2px 10px rgba(0, 0, 0, 0.1);
  }
  /* 拖高用的热区：只有顶上 6px，平时几乎看不见。 */
  .grip {
    position: relative;
    flex: 0 0 6px;
    cursor: ns-resize;
    background: transparent;
  }
  .grip::after {
    content: '';
    position: absolute;
    left: 50%;
    top: 2px;
    width: 34px;
    height: 2px;
    margin-left: -17px;
    border-radius: 999px;
    background: var(--color-border-weak);
    transition: background var(--transition-fast);
  }
  .grip:hover::after {
    background: var(--color-primary);
  }
  .diag-head {
    display: flex;
    flex: 0 0 28px;
    align-items: center;
    gap: 10px;
    min-height: 28px;
    padding: 0 8px 0 14px;
    border-bottom: 1px solid var(--color-border-weak);
  }
  .diag-dock.collapsed .diag-head {
    border-bottom: none;
  }
  .diag-title {
    flex: 0 0 auto;
    font-size: 12px;
    font-weight: 600;
  }
  /* 收起时这排数字仍在 —— 不展开也能扫一眼内存 / 并发 / 有没有工具挂住。 */
  .summary {
    display: flex;
    flex: 1;
    align-items: baseline;
    gap: 10px;
    min-width: 0;
    overflow: hidden;
    font-size: 10.5px;
    color: var(--color-text-faint);
    white-space: nowrap;
  }
  .summary > span + span::before {
    content: '· ';
    opacity: 0.45;
  }
  .summary b {
    font-weight: 500;
    color: var(--color-text-secondary);
    font-variant-numeric: tabular-nums;
  }
  .summary .warn,
  .summary .warn b {
    color: var(--color-warning);
  }
  .diag-note {
    flex: 0 0 auto;
    font-size: 10.5px;
    color: var(--color-text-faint);
  }
  .diag-btn {
    display: inline-flex;
    flex: 0 0 auto;
    align-items: center;
    justify-content: center;
    width: 22px;
    height: 22px;
    padding: 0;
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--color-text-muted);
    cursor: pointer;
  }
  .diag-btn:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .diag-body {
    flex: 1;
    min-height: 0;
    padding: 10px 14px 14px;
    overflow-y: auto;
  }
  .diag-err {
    padding: 10px 0;
    color: var(--color-danger);
    font-size: 12px;
  }
  .diag-empty {
    padding: 24px 0;
    color: var(--color-text-muted);
    font-size: 12px;
    text-align: center;
  }

  .cards {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(170px, 1fr));
    gap: 8px;
  }
  .card {
    min-width: 0;
    padding: 8px 10px;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-sm);
    background: var(--color-surface);
  }
  .card .k {
    font-size: 10px;
    color: var(--color-text-muted);
  }
  .card .v {
    margin-top: 2px;
    font-size: 15px;
    font-variant-numeric: tabular-nums;
  }
  .card .unit {
    margin-left: 3px;
    font-size: 10.5px;
    color: var(--color-text-muted);
  }
  .card .sub {
    margin-top: 2px;
    overflow: hidden;
    font-size: 10px;
    color: var(--color-text-faint);
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .bar {
    height: 3px;
    margin: 5px 0 3px;
    border-radius: 999px;
    background: var(--color-surface-sunken);
    overflow: hidden;
  }
  .bar i {
    display: block;
    height: 100%;
    background: var(--color-primary);
    opacity: 0.7;
  }

  .block {
    margin-top: 14px;
  }
  .block.alert {
    padding: 8px 10px;
    border: 1px solid var(--color-warning-soft, var(--color-border-weak));
    border-radius: var(--radius-sm);
    background: var(--color-warning-soft, transparent);
  }
  .block-head {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    gap: 10px;
    padding-bottom: 5px;
    font-size: 11px;
    font-weight: 600;
  }
  .muted {
    font-size: 10px;
    font-weight: 400;
    color: var(--color-text-faint);
  }
  .none {
    padding: 6px 0;
    font-size: 11px;
    color: var(--color-text-muted);
  }

  .rows {
    display: flex;
    flex-direction: column;
    gap: 1px;
  }
  .row {
    display: grid;
    grid-template-columns: 96px minmax(0, 1.7fr) 68px minmax(0, 1.5fr) 108px 64px;
    align-items: center;
    gap: 8px;
    padding: 4px 2px;
    border-top: 1px solid var(--color-border-weak);
    font-size: 11px;
  }
  .row.clickable {
    /* 行首加一列给箭头：▸ = 可展开，▾ = 已展开。 */
    grid-template-columns: 14px 96px minmax(0, 1.7fr) 68px minmax(0, 1.5fr) 108px 64px;
    cursor: pointer;
  }
  .row.clickable::before {
    content: '▸';
    color: var(--color-text-faint);
    font-size: 10px;
    transition: rotate var(--transition-fast);
  }
  .row.clickable.open::before {
    content: '▾';
  }
  .row.clickable:hover .title {
    color: var(--color-text);
  }
  .row.minor {
    grid-template-columns: 52px minmax(0, 1.4fr) minmax(0, 1fr) 68px 64px;
  }
  /* 工具耗时画像的行：次数/失败 | 工具 | P50 | P95 | 最慢。第一行是列头。
     数字列全靠右对齐（.num 本来就是 end），列头跟着对齐才不会错位。 */
  .row.stat {
    grid-template-columns: 96px minmax(0, 1.2fr) 64px 64px 64px;
  }
  .row.stat-head span:nth-child(n + 3) {
    justify-self: end;
  }
  .row.stat-head {
    border-top: none;
    padding: 0 2px 2px;
    color: var(--color-text-faint);
    font-size: 9.5px;
  }
  .row.stat-head .dim,
  .row .num.p95-hot {
    white-space: nowrap;
  }
  /* P95 是正常水平的 3 倍以上 ⇒ 这个工具忽快忽慢，把 P95 标出来。 */
  .num.p95-hot {
    color: var(--color-warning, var(--color-text));
  }
  /* 等你的工具：跟上面画像行**同一个网格**（tag / 工具名对齐同一列位），
     说明跨最后三列。不另起一套列宽 —— 另起就是错位。 */
  .row.stat.waitrow .wait-note {
    grid-column: 3 / -1;
    justify-self: start;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .row.ended {
    opacity: 0.72;
  }
  .tag {
    justify-self: start;
    padding: 0 5px;
    border-radius: 3px;
    background: var(--color-surface-sunken);
    color: var(--color-text-secondary);
    font-size: 9.5px;
    white-space: nowrap;
  }
  .tag.live {
    background: var(--color-primary-soft);
    color: var(--color-primary);
  }
  .tag.bad {
    background: var(--color-danger-soft);
    color: var(--color-danger);
  }
  .tag.warn {
    background: var(--color-warning-soft, var(--color-surface-sunken));
    color: var(--color-warning);
  }
  .phase-ms {
    margin-left: 3px;
    font-variant-numeric: tabular-nums;
    opacity: 0.7;
  }
  .title {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--color-text-secondary);
  }
  .title.mono {
    font-family: var(--font-mono);
    font-size: 10.5px;
    color: var(--color-text);
  }
  .num {
    justify-self: end;
    font-variant-numeric: tabular-nums;
    color: var(--color-text-muted);
    white-space: nowrap;
  }
  .num.token {
    font-size: 10px;
  }
  .num.dim {
    color: var(--color-text-faint);
  }
  .num.mem {
    font-size: 10px;
  }
  /* ── 执行瀑布图（点「最近的执行」一行展开）──────────────────────────
     一根条一段时间，按真实起止等比摆放。配色跟语义走：
     模型 = 主色、工具 = 警示色（跟上面耗时条同色系）、等你 = 灰（人的时间不算工具）、
     压缩 = 紫、重试 = 危险色；败掉的条加红边。 */
  .wf {
    padding: 4px 2px 8px;
    border-top: 1px dashed var(--color-border-weak);
  }
  .wf-track {
    position: relative;
    display: block;
    height: 12px;
    border-radius: 4px;
    background: var(--color-surface-sunken);
    overflow: hidden;
  }
  .wf-track .seg {
    position: absolute;
    top: 0;
    bottom: 0;
    display: block;
    min-width: 2px;
    border-radius: 2px;
  }
  .wf-track .seg.model {
    background: var(--color-primary);
    opacity: 0.8;
  }
  .wf-track .seg.tool {
    background: var(--color-warning, var(--color-primary));
    opacity: 0.8;
  }
  .wf-track .seg.wait {
    background: var(--color-text-faint);
    opacity: 0.5;
  }
  .wf-track .seg.compact {
    background: #a78bfa;
    opacity: 0.8;
  }
  .wf-track .seg.retry {
    background: var(--color-danger);
    opacity: 0.8;
  }
  .wf-track .seg.failed {
    box-shadow: inset 0 0 0 1.5px var(--color-danger);
  }
  /* 悬停读数：固定一行高，别让图跟着内容跳动。 */
  .wf-hint {
    height: 16px;
    margin-top: 3px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 10px;
    color: var(--color-text-muted);
    font-variant-numeric: tabular-nums;
  }
  .wf-legend {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px 12px;
    margin-top: 5px;
    font-size: 10px;
    color: var(--color-text-muted);
    font-variant-numeric: tabular-nums;
  }
  .wf-legend .wf-item {
    display: inline-flex;
    align-items: center;
    gap: 4px;
  }
  .wf-legend .sw {
    display: inline-block;
    width: 8px;
    height: 8px;
    border-radius: 2px;
  }
  .wf-legend .sw.model {
    background: var(--color-primary);
  }
  .wf-legend .sw.tool {
    background: var(--color-warning, var(--color-primary));
  }
  .wf-legend .sw.wait {
    background: var(--color-text-faint);
  }
  .wf-legend .sw.compact {
    background: #a78bfa;
  }
  .wf-legend .sw.retry {
    background: var(--color-danger);
  }
  .wf-note {
    margin-left: auto;
    color: var(--color-text-faint);
  }
  .warn-text {
    color: var(--color-warning, var(--color-text-muted));
  }
  .warn {
    color: var(--color-warning);
  }

  .kv {
    display: grid;
    grid-template-columns: 64px minmax(0, 1fr);
    gap: 3px 10px;
    font-size: 11px;
  }
  .kv .k {
    color: var(--color-text-muted);
  }
  .kv .v {
    min-width: 0;
    overflow-wrap: anywhere;
    color: var(--color-text-secondary);
    font-variant-numeric: tabular-nums;
  }
  .kv .v.mono {
    font-family: var(--font-mono);
    font-size: 10.5px;
  }

  @media (max-width: 720px) {
    .diag-note {
      display: none;
    }
    .cards {
      grid-template-columns: repeat(2, minmax(0, 1fr));
    }
    .row {
      grid-template-columns: 86px minmax(0, 1fr) 60px;
    }
    .row.clickable {
      grid-template-columns: 14px 86px minmax(0, 1fr) 60px;
    }
    .row .token,
    .row .mem,
    .row.stat .num,
    .row.minor .dim {
      display: none;
    }
  }
</style>
