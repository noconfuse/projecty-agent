<script lang="ts">
  // 输入框里的「上下文占用」小横条：这个会话已经吃掉模型上下文窗口的多少。
  //
  // 数据源 = `run_detail.context`（`?thread=1` 那一拍）：
  //   · `used` = **最近一次真的发出去的那次请求**的输入 token，模型提供方报的数；
  //   · `max` = 有效输入预算（用户填的窗口 − 回复预留 − 预算盖顶，`context_window_of`）；
  //   · `window` = **原始**窗口（预算盖顶之前）—— 档位滑块按它算 50% / 25%，
  //     按预算算就是「50% 的 50%」，拖两次档位就归零了。
  // `used` 是 `null` ⇒ 这条会话还没有报回来的用量（新会话 / 外部 CLI / 端点不报），
  // 就明说「还没数出来」—— 界面上自己估一个数，就等于让一根条上摆两种事实。
  //
  // 用户 2026-10-16：要一个进度，别用文字条；hover 给具体数字。
  // 用户 2026-10-24：圆环看着怪 ⇒ 改成**线状**进度，跟底栏其它胶囊同一条水平线上。
  // 用户 2026-11-10：hover 要能看清真实占比 / 消耗 —— 原生 `title` 太慢也太小，
  //                  改成贴着进度条自己画的浮层（键盘聚焦也能看）。
  // 用户 2026-11-15：**点开能调上下文档位** —— 一条离散滑轨（交互照 `ModelChip`
  //                  的思考强度滑块：点哪跳哪、可拖、方向键，松手才落盘）。
  //                  档位 = 上下文预算（`model_budgets.<model>`），跟设置里那个
  //                  下拉是同一个数；25% / 50% / 用满 三档，松手才写配置。
  import { chat, sessionThread as sessionThreadOf, effectiveModelSel } from '$lib/stores/chat.svelte';
  import { activeConnection, cfg } from '$lib/stores/app.svelte';
  import { api } from '$lib/api/client';
  import Icon from '$lib/components/Icon.svelte';

  const ctx = $derived(chat.detail?.context ?? null);
  const used = $derived(ctx?.used ?? null);

  // 压缩线那道刻度：位置由**后端给**（`ContextUsage.threshold_pct` = `compaction::THRESHOLD_PCT`）。
  // ⚠️ 不在这里写死 90 —— 刻度跟真判据必须是同一个数，否则「看着没到线」是假的。
  const tick = $derived(
    ctx && ctx.max > 0 && typeof ctx.threshold_pct === 'number' && ctx.threshold_pct > 0 && ctx.threshold_pct < 100
      ? ctx.threshold_pct
      : null
  );

  function fmtK(n: number): string {
    if (n >= 1000) return `${(n / 1000).toFixed(1)}K`;
    return String(n);
  }

  let pinned = $state(false);
  let busy = $state(false);

  function togglePinned() {
    pinned = !pinned;
  }

  // 点浮层外面就收 —— 挂在 window 上，拖出面板再松手也算「外面」。
  function onDocDown(e: PointerEvent) {
    if (!pinned) return;
    const t = e.target as Node | null;
    if (t instanceof Element && (t.closest('.ctx-pop-pin') || t.closest('.ctx'))) return;
    pinned = false;
  }

  // ── 上下文档位（= 上下文预算 `model_budgets.<model>`）──
  // 生效的（provider, model）/**会话覆盖**全走 chat store 的统一出口（照后端
  // `caps::effective_*` 的次序抄）—— 模型绑了会话，这里的窗口 / 预算也跟会话的模型走。
  const sel = $derived(effectiveModelSel());
  const effProvider = $derived(sel.provider);
  const effModel = $derived(sel.model);
  const effKey = $derived(cfg.data?.assistant.keys?.[effProvider]);
  const sessionThread = $derived(sessionThreadOf());
  /// 当前预算（token）。`null` = 没设 = 用满窗口 —— 跟设置表单同一个语义（'' = 不落账）。
  /// 当前预算（token）：**跟会话覆盖走**（2026-11-16 档位绑会话）。
  /// · 会话有覆盖（`ctx_budget`）：`0` = 强制用满 ⇒ 视作没有预算帽；`>0` = 这个数；
  /// · 没覆盖（含 hero / 新会话）= 跟全局（`model_budgets.<模型>`）。
  /// 注意 `0` 和「没设过」是两件事 —— 见 `threads::Thread::ctx_budget`。
  const forcedFull = $derived(sessionThread?.ctx_budget === 0);
  const budget = $derived.by(() => {
    if (sessionThread && sessionThread.ctx_budget != null) {
      return sessionThread.ctx_budget === 0 ? null : sessionThread.ctx_budget;
    }
    return effKey?.model_budgets?.[effModel] ?? null;
  });

  /// 原始窗口（档位按它算 50% / 25%）：**配置是第一来源** —— 空会话没有 `ctx`
  /// （还没有任何执行报过数），档位照样要能调（2026-11-16 用户：空状态拖不动）。
  /// `ctx.window` / `ctx.max` 只是兜底（配置还没写盘 / 老载荷）。
  const window = $derived.by(() => {
    const fromCfg = effKey?.model_contexts?.[effModel] ?? 0;
    if (fromCfg > 0) return fromCfg;
    if (ctx?.window && ctx.window > 0) return ctx.window;
    return ctx?.max ?? 0;
  });

  /// 浮窗里的分母：**跟档位实时走** —— 档位一调，这一拍就按新预算算
  /// （后端的 `ctx.max` 要等下一次 thread 拍才更新，界面不能干等，2026-11-16 用户报）。
  /// 预算没设（用满）⇒ 用后端最后一次算的 `ctx.max`：它含「回复预留」的扣减，
  /// 比本地拿窗口现算的准。
  const denom = $derived(
    forcedFull && window > 0
      ? window
      : budget != null && window > 0
        ? Math.min(budget, window)
        : (ctx?.max ?? window)
  );

  /// 真实占比**不截断**：超过窗口时，读数和数字都要说「溢出了」，不能假装 100%。
  /// 条本身的宽度才截到 100%（不然填充会顶出槽外）。分母跟 `denom` 同口径 ——
  /// 档位调完，条和数字当场按新预算走，不等后端。
  const ratio = $derived(used !== null && denom > 0 ? (used / denom) * 100 : 0);
  const barPct = $derived(Math.min(100, ratio));

  /// 可见浮层只放两个数（百分比 + 分子/分母）；完整解释只留在无障碍标签里，
  /// 不把每个口径都摊到界面上（2026-11-10 用户：「不需要过多 label」）。
  const label = $derived(
    ctx === null
      ? '上下文占用：这一页还没带上文数据'
      : used === null
        ? `上下文占用：这条会话还没有报回来的用量（窗口 ${fmtK(denom || (ctx?.max ?? 0))}）`
        : `上下文占用 ${ratio.toFixed(1)}%：最近一轮 ${fmtK(used)} / 预算 ${fmtK(denom)}` +
          (tick !== null ? `，到 ${tick}% 自动压一次上文` : '') +
          (ctx.compressed ? '，更早的轮次已压成摘要' : '')
  );


  /// 快捷档位取整（照 `ProviderKeyForm.roundBudget` 同一条规矩）：≥200K 按 50K、
  /// ≥50K 按 10K、再小按 4K —— 别给 `524288` 这种没人读的数。
  function roundBudget(n: number): number {
    const step = n >= 200_000 ? 50_000 : n >= 50_000 ? 10_000 : 4_096;
    return Math.max(step, Math.floor(n / step) * step);
  }

  /// 档位：省 → 满（从左到右越来越放得开，跟思考强度滑块同一方向感）。
  /// · `value` = **写进存储**的值：25% / 50% 都是具体 token；「用满」在会话里写 `0`
  ///   （强制用满、盖掉全局），在全局（hero）写 `null`（删掉预算条目 = 保持没设过）。
  /// · `tokens` = 这一档**等值**多少 token，白点吸附 / 显示用它，不看写入值。
  const stages = $derived.by(() => {
    if (window <= 0) return [];
    const full = window; // 100% 这一档的等值 = 原始窗口
    const mk = (pct: number): { value: number | null; tokens: number; label: string } => {
      if (pct >= 100) return { value: null, tokens: full, label: '100%' };
      return { value: roundBudget((window * pct) / 100), tokens: roundBudget((window * pct) / 100), label: `${pct}%` };
    };
    return [mk(25), mk(50), mk(100)];
  });

  /// 当前该亮第几格。没设过 / 强制用满 ⇒ 贴右（用满）；预算不在档位上（设置里手调过）⇒
  /// 吸附到**数值最近**的档，真实值照样显示在行首 —— 滑块是离散的，白点只能落在格上。
  /// 吸附按**等值 token**（`tokens`）算，不按写入值 —— 会话档的「用满」写入值是 0，
  /// 拿 0 去比会把白点吸到最左去。
  const budgetIdx = $derived.by(() => {
    if (stages.length === 0) return 0;
    if (budget == null || forcedFull) return stages.length - 1;
    let best = 0;
    let bd = Number.POSITIVE_INFINITY;
    stages.forEach((s, i) => {
      if (s.tokens == null) return;
      const d = Math.abs(s.tokens - budget);
      if (d < bd) {
        bd = d;
        best = i;
      }
    });
    return best;
  });

  /// 拖动中停在第几格。**松手才落盘** —— 拖一下打十几次 `PUT /api/config` 没有意义。
  let dragIdx = $state<number | null>(null);
  const shownIdx = $derived(dragIdx ?? budgetIdx);
  const shownPct = $derived(stages.length > 1 ? shownIdx / (stages.length - 1) : 0);
  /// 滑块的无障碍读数（界面上不再显示档位值 —— 2026-11-16 用户：「档位右侧的『上限
  /// xxx』去掉」）。对屏幕阅读器照实播。
  const budgetLabel = $derived.by(() => {
    if (dragIdx !== null) return stages[dragIdx]?.label ?? '';
    if (budget == null) return `100%（${fmtK(window)}）`;
    return `${fmtK(budget)}（100% 中的 ${Math.round((budget / window) * 100)}%）`;
  });

  async function setBudget(v: number | null) {
    const conn = activeConnection.name;
    if (!cfg.data || busy || !effModel || !conn) return;
    if (sessionThread) {
      // 会话覆盖：25% / 50% = 固定值；「用满」（v=null）= **0** —— 盖掉全局 / 模型
      // 预算，这条会话用满窗口。乐观写本地条目 + 失败拨回。
      const prev = sessionThread.ctx_budget ?? null;
      sessionThread.ctx_budget = v ?? 0;
      busy = true;
      try {
        await api.setThreadOverrides(conn, sessionThread.id, {
          ctxBudget: v ?? 0
        });
      } catch {
        sessionThread.ctx_budget = prev;
      } finally {
        busy = false;
      }
      return;
    }
    // hero / 新会话：还没有会话可绑 ⇒ 写全局（`v=null` = 删掉预算条目，保持没设过）。
    const key = cfg.data.assistant.keys?.[effProvider];
    if (!key) return;
    const prev = { ...(key.model_budgets ?? {}) };
    if (v == null) delete prev[effModel];
    else prev[effModel] = v;
    // 乐观写 + 失败拨回（`setEffort` 同一个套路）：整份 PUT 被拒时磁盘还是旧值。
    cfg.data.assistant.keys[effProvider] = { ...key, model_budgets: prev };
    busy = true;
    try {
      await api.putConfig(cfg.data);
    } catch {
      cfg.data.assistant.keys[effProvider] = { ...key, model_budgets: key.model_budgets ?? {} };
    } finally {
      busy = false;
    }
  }

  // ── 滑轨：点哪跳哪 + 可拖 + 方向键（照 `ModelChip` 的思考强度滑块）──
  let track = $state<HTMLDivElement | null>(null);

  function idxAt(clientX: number): number {
    const r = track?.getBoundingClientRect();
    if (!r || r.width <= 0 || stages.length < 2) return budgetIdx;
    const t = Math.min(1, Math.max(0, (clientX - r.left) / r.width));
    return Math.round(t * (stages.length - 1));
  }

  function onTrackDown(e: PointerEvent) {
    if (busy || stages.length < 2) return;
    (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
    dragIdx = idxAt(e.clientX);
  }

  function onTrackMove(e: PointerEvent) {
    if (dragIdx === null) return;
    dragIdx = idxAt(e.clientX);
  }

  function onTrackUp(e: PointerEvent) {
    if (dragIdx === null) return;
    const el = e.currentTarget as HTMLElement;
    if (el.hasPointerCapture(e.pointerId)) el.releasePointerCapture(e.pointerId);
    const v = stages[dragIdx]?.value ?? null;
    dragIdx = null;
    const cur = budget;
    if (v !== cur && !(v == null && cur == null)) void setBudget(v);
  }

  function onTrackKey(e: KeyboardEvent) {
    if (busy || stages.length < 2) return;
    const last = stages.length - 1;
    let i = shownIdx;
    if (e.key === 'ArrowLeft' || e.key === 'ArrowDown') i = Math.max(0, i - 1);
    else if (e.key === 'ArrowRight' || e.key === 'ArrowUp') i = Math.min(last, i + 1);
    else if (e.key === 'Home') i = 0;
    else if (e.key === 'End') i = last;
    else return;
    e.preventDefault();
    const v = stages[i]?.value ?? null;
    if (v !== budget) void setBudget(v);
  }
</script>

<svelte:window onpointerdown={onDocDown} />

<!-- 没数据也画（空槽）——底栏占位要稳，别等有上下文了才冒出来。
     浮窗只有**点开**这一份（2026-11-16 用户：hover 一层、点击一层，去掉 hover 的）。 -->
<button type="button" class="ctx" aria-label={label} onclick={togglePinned}>
  <span class="ctx-track">
    {#if used !== null}
      <span class="ctx-fill" style="width:{barPct}%"></span>
    {/if}
    {#if tick !== null}
      <!-- 压缩线：越过这一格，下一条消息开跑前（或这一轮走到段界时）会自动压一次上文。 -->
      <span class="ctx-tick" style="left:{tick}%"></span>
    {/if}
  </span>
  {#if pinned}
    <!-- 大浮层：档位滑块。宽一点、指向同一侧（右端贴模型胶囊 ⇒ 往左开）。 -->
    <span class="ctx-pop-pin" role="dialog" aria-label="上下文用量与档位">
      <span class="ctx-pop-head">
        <b>{used === null ? '—' : `${ratio.toFixed(1)}%`}</b>
        <span class="ctx-pop-sub">
          已使用 {used === null ? '—' : fmtK(used)} / {fmtK(denom || window)}
        </span>
        <button
          class="ctx-pop-x"
          type="button"
          title="收起"
          aria-label="收起"
          onclick={(e) => {
            e.stopPropagation();
            pinned = false;
          }}
        >
          <Icon name="close" size={12} />
        </button>
      </span>
      {#if used !== null}
        <span class="ctx-track demo">
          <span class="ctx-fill" style="width:{barPct}%"></span>
          {#if tick !== null}<span class="ctx-tick" style="left:{tick}%"></span>{/if}
        </span>
      {/if}
      <!-- 档位：一行标签 + 一条离散滑轨（25% / 50% / 100%）。
           ⚠️ 预算是绝对 token 数（`model_budgets`），档位按**原始**窗口算 ——
           按预算算就是「50% 的 50%」，拖两下归零。 -->
      <span class="ctx-stage-head">
        <span class="ctx-stage-lbl">上下文档位</span>
      </span>
      <div
        class="ctx-slider"
        class:busy
        bind:this={track}
        role="slider"
        tabindex="0"
        aria-label="上下文档位"
        aria-valuemin={0}
        aria-valuemax={Math.max(0, stages.length - 1)}
        aria-valuenow={shownIdx}
        aria-valuetext={budgetLabel}
        style={`--p:${shownPct}`}
        onpointerdown={onTrackDown}
        onpointermove={onTrackMove}
        onpointerup={onTrackUp}
        onpointercancel={onTrackUp}
        onkeydown={onTrackKey}
      >
        <div class="ctx-slider-bar"></div>
        {#each stages as s, i (s.label)}
          <span
            class="ctx-slider-tick"
            class:active={i === shownIdx}
            style={`--t:${stages.length > 1 ? i / (stages.length - 1) : 0}`}
          ></span>
          <span class="ctx-slider-lbl" style={`--t:${stages.length > 1 ? i / (stages.length - 1) : 0}`}>{s.label}</span>
        {/each}
        <div class="ctx-slider-knob"></div>
      </div>
    </span>
  {/if}
</button>

<style>
  .ctx {
    position: relative;
    display: inline-flex;
    align-items: center;
    flex: 0 0 auto;
    padding: 7px 3px;
    border: none;
    background: transparent;
    color: inherit;
    font: inherit;
    appearance: none;
    cursor: pointer;
  }
  .ctx:focus-visible {
    outline: none;
  }
  .ctx:focus-visible .ctx-track {
    box-shadow: var(--color-focus-ring);
  }
  .ctx-track {
    position: relative;
    display: block;
    width: 44px;
    height: 3px;
    border-radius: 999px;
    background: var(--color-border);
    overflow: hidden;
  }
  /* 压缩线那道刻度（位置 = 后端给的 `threshold_pct`）：细、淡，读到 hover 才看得清。 */
  .ctx-tick {
    position: absolute;
    top: 0;
    bottom: 0;
    width: 1px;
    background: var(--color-text-muted);
    opacity: 0.6;
  }
  .ctx-fill {
    display: block;
    height: 100%;
    min-width: 2px;
    border-radius: 999px;
    background: var(--color-primary);
    transition: width var(--motion-slow) var(--ease-out);
  }

  /* 点开的大浮层（调档位）：形状照旧（同一侧、同一底色），宽一档、可以交互。 */
  .ctx-pop-pin {
    position: absolute;
    right: -4px;
    bottom: calc(100% + 7px);
    z-index: 45;
    display: flex;
    flex-direction: column;
    gap: 7px;
    width: 240px;
    padding: 10px 12px 11px;
    border-radius: var(--radius-md);
    background: var(--color-surface-raised);
    box-shadow: var(--shadow-popover);
    color: var(--color-text);
    font-size: 11.5px;
    line-height: 1.45;
    text-align: left;
    white-space: normal;
    cursor: default;
  }
  .ctx-pop-head {
    display: flex;
    align-items: center;
  }
  .ctx-pop-head b {
    font-family: var(--font-mono);
    font-size: 15px;
    font-weight: 600;
    color: var(--color-primary-strong);
    font-variant-numeric: tabular-nums;
  }
  .ctx-pop-sub {
    flex: 1;
    margin-left: 8px;
    color: var(--color-text-secondary);
    font-variant-numeric: tabular-nums;
  }
  .ctx-pop-x {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 20px;
    height: 20px;
    padding: 0;
    border: none;
    border-radius: 5px;
    background: transparent;
    color: var(--color-text-muted);
    cursor: pointer;
  }
  .ctx-pop-x:hover {
    background: var(--color-surface-sunken);
    color: var(--color-text);
  }
  /* 大浮层里那根示例进度条：同一根槽，宽点，给档位调完一个直观反馈位。 */
  .ctx-track.demo {
    width: 100%;
  }
  .ctx-stage-head {
    margin-top: 2px;
  }
  .ctx-stage-lbl {
    font-size: 11px;
    color: var(--color-text-muted);
  }
  /* 滑轨：交互区 18px 高（点偏一点也能命中），可视条两端各让 7px（白点半径那么大）。 */
  .ctx-slider {
    position: relative;
    display: flex;
    align-items: center;
    height: 20px;
    margin-bottom: 10px;
    cursor: pointer;
    outline: none;
    touch-action: none;
    user-select: none;
    -webkit-user-select: none;
  }
  .ctx-slider.busy {
    opacity: 0.55;
    cursor: default;
  }
  .ctx-slider:focus-visible {
    border-radius: 999px;
    box-shadow: var(--color-focus-ring);
  }
  .ctx-slider-bar {
    position: absolute;
    left: 7px;
    right: 7px;
    height: 8px;
    border-radius: 999px;
    /* 左淡右浓的主色：越往右 = 越放得开上下文，信号跟滑块方向一致。 */
    background: linear-gradient(
      90deg,
      color-mix(in srgb, var(--color-primary) 32%, var(--color-border-weak)),
      var(--color-primary)
    );
  }
  .ctx-slider-tick {
    position: absolute;
    top: 50%;
    left: calc(7px + (100% - 14px) * var(--t));
    width: 5px;
    height: 5px;
    margin: -2.5px 0 0 -2.5px;
    border-radius: 50%;
    background: color-mix(in srgb, var(--color-on-primary) 82%, transparent);
    box-shadow: 0 0 0 1px color-mix(in srgb, #000 48%, transparent);
    pointer-events: none;
  }
  .ctx-slider-tick.active {
    background: var(--color-on-primary);
    box-shadow: 0 0 0 1.5px color-mix(in srgb, #000 55%, transparent);
  }
  /* 档位标签：白点下面那行小字（25% / 50% / 用满），标在可视条的两端内侧。 */
  .ctx-slider-lbl {
    position: absolute;
    top: 100%;
    left: calc(7px + (100% - 14px) * var(--t));
    transform: translateX(-50%);
    font-size: 9px;
    color: var(--color-text-faint);
    pointer-events: none;
  }
  .ctx-slider-knob {
    position: absolute;
    top: 50%;
    left: calc(7px + (100% - 14px) * var(--p));
    width: 14px;
    height: 14px;
    margin: -7px 0 0 -7px;
    border-radius: 50%;
    background: var(--color-on-primary);
    box-shadow:
      0 0 0 2px color-mix(in srgb, var(--color-surface-raised) 80%, transparent),
      0 1px 4px rgba(0, 0, 0, 0.45);
    pointer-events: none;
  }
</style>
