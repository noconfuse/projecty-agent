<script lang="ts">
  // 输入框底栏的「模型」胶囊：显示现在用哪个模型，点开能换。
  //
  // ⚠️ `[assistant]` 段是**全局一份**（不属于任何连接）⇒ 换模型只能走 `PUT /api/config`。
  //    ⚠️ 存不进去要**拨回去**：后端对「开了自动执行却没选客户端」是整份拒（400），
  //       那时磁盘还是旧值，界面不能显示一个不存在的开启态。
  //
  // 用户 2026-10-20：「模型选项要显示用户配置了多个 apikey 的所有模型，支持模糊搜索」
  //    ⇒ 下拉是**跨 provider 并集**（每项标 provider + 能力 + 上下文），空时显示
  //    「还没配模型」（不再硬编码 gpt）。
  import { onMount } from 'svelte';
  import { cfg } from '$lib/stores/app.svelte';
  import { threads, sessionThread, effectiveModelSel } from '$lib/stores/chat.svelte';
  import { activeConnection } from '$lib/stores/app.svelte';
  import { openSettings, settingsModal } from '$lib/stores/settings.svelte';
  import { api, type AssistantModel, type AssistantModels } from '$lib/api/client';
  import Icon from '$lib/components/Icon.svelte';
  import Empty from '$lib/components/Empty.svelte';

  type ModelItem = NonNullable<AssistantModels['models']>[number];

  let open = $state(false);
  let busy = $state(false);
  let info = $state<AssistantModel | null>(null);
  let models = $state<ModelItem[]>([]);
  let query = $state('');
  let btn = $state<HTMLButtonElement | null>(null);
  let menu = $state<HTMLDivElement | null>(null);
  let searchInput = $state<HTMLInputElement | null>(null);
  let menuStyle = $state('');

  /// 当前在用的（provider, model）：**会话覆盖优先**，回落全局（2026-11-16 绑会话）。
  /// 探测到的 `info`（读图 / 思考档位）也按它查 —— 会话换了模型，能力跟着换。
  const sel = $derived(effectiveModelSel());
  const currentProvider = $derived(sel.provider);
  const currentModel = $derived(sel.model);
  const activeKey = $derived(cfg.data?.assistant.keys?.[currentProvider]);
  const hasKey = $derived(
    (activeKey?.verified_models ?? []).length > 0 ||
      (activeKey?.models ?? []).length > 0 ||
      (info?.has_key ?? false)
  );
  const canRead = $derived(info?.can_read_images ?? false);

  // ── 思考强度 ──
  // 档位跟着**当前生效的模型**走（会话覆盖优先，回落全局；探测在后端）——
  // 换模型 / 切会话后 `refresh()` 重拉，这里自然换成新模型认的那几档。
  // 翻译成各家字段的活在后端（`assistant::effort`），这里只管摆。
  //
  // 2026-11-16 档位绑会话：**打开着的会话里调，写的是这条会话的覆盖**
  // （`threads::Thread::effort`，其他会话不受牵连）；hero / 新会话没有会话可绑
  // ⇒ 写的还是全局（正好是「新会话继承全局默认」）。
  // ⚠️ 没有「跟全局」那一格（2026-11-16 用户：「多此一举」）：滑块上只有模型认的
  //    档位；没设过（覆盖为空）⇒ 显示生效值 + 标「默认」，一动就落覆盖。
  const EFFORT_LABELS: Record<string, string> = {
    off: '关闭',
    low: '低',
    medium: '中',
    high: '高',
    max: '最高'
  };
  const inSession = $derived(!!sessionThread());
  /// 当前生效的强度：会话覆盖优先，回落全局。空串 = 都没设过（走厂家默认）。
  const effortValue = $derived(
    inSession
      ? (sessionThread()?.effort ?? cfg.data?.assistant.reasoning_effort ?? '')
      : (cfg.data?.assistant.reasoning_effort ?? '')
  );
  /// 模型真正认的档位（翻译在后端）。会话和全局同一套 —— 滑块上没有「跟全局」格。
  const effortOpts = $derived.by(() => {
    const r = info?.reasoning;
    if (!r?.supported || r.levels.length === 0) return [];
    return r.levels.map((l) => ({ value: l, label: EFFORT_LABELS[l] ?? l }));
  });

  /// 拖动中停在哪一格。**松手才落盘** —— 拖一下打十几次请求没有意义。
  let dragIdx = $state<number | null>(null);
  /// 当前该亮第几格。没设过（走厂家默认）⇒ 落到第一格 + 标「默认」。
  const effortIdx = $derived.by(() => {
    if (dragIdx !== null) return dragIdx;
    const i = effortOpts.findIndex((o) => o.value === effortValue);
    return i >= 0 ? i : 0;
  });
  /// 白点位置（0~1）。只有一格时贴左，别除零。
  const effortPct = $derived(
    effortOpts.length > 1 ? effortIdx / (effortOpts.length - 1) : 0
  );
  /// 右上角那个词：没设过就说「默认」（走厂家默认，一个字都不发），设过就照实说。
  const effortLabel = $derived.by(() => {
    if (dragIdx !== null) return effortOpts[dragIdx]?.label ?? '';
    if (!effortValue) return '默认';
    return effortOpts.find((o) => o.value === effortValue)?.label ?? effortValue;
  });

  async function setEffort(v: string | null) {
    const conn = activeConnection.name;
    if (!cfg.data || busy || !conn) return;
    if (inSession && sessionThread()) {
      const t = sessionThread();
      if (!t) return;
      // 会话覆盖：写会话。乐观写 + 失败拨回。
      const prev = t.effort ?? null;
      t.effort = v;
      busy = true;
      try {
        await api.setThreadOverrides(conn, t.id, {
          effort: v
        });
      } catch {
        t.effort = prev;
      } finally {
        busy = false;
      }
      return;
    }
    const prevGlobal = cfg.data.assistant.reasoning_effort ?? null;
    cfg.data.assistant.reasoning_effort = v || null;
    busy = true;
    try {
      await api.putConfig(cfg.data);
    } catch {
      // 整份被拒 ⇒ 磁盘还是旧值，界面拨回去
      cfg.data.assistant.reasoning_effort = prevGlobal;
    } finally {
      busy = false;
    }
  }

  // ── 滑块：点哪跳哪 + 可拖 + 方向键 ──
  let track = $state<HTMLDivElement | null>(null);

  /// 指针横坐标落在第几格（四舍五入吸附，不是连续值 —— 档位本来就是离散的）。
  function idxAt(clientX: number): number {
    const r = track?.getBoundingClientRect();
    if (!r || r.width <= 0 || effortOpts.length < 2) return effortIdx;
    const t = Math.min(1, Math.max(0, (clientX - r.left) / r.width));
    return Math.round(t * (effortOpts.length - 1));
  }

  function onTrackDown(e: PointerEvent) {
    if (busy || effortOpts.length < 2) return;
    // 不 preventDefault：留着默认行为，点一下也能把焦点落到滑块上（键盘接着能用）。
    // 选中文本 / 拖动页面已经由 `user-select: none` + `touch-action: none` 挡掉。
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
    const v = effortOpts[dragIdx]?.value ?? null;
    dragIdx = null;
    // 没设过也落第一格（值相同）⇒ 只有**值不同**才写。
    if (v !== effortValue) void setEffort(v);
  }

  function onTrackKey(e: KeyboardEvent) {
    if (busy || effortOpts.length < 2) return;
    const last = effortOpts.length - 1;
    let i = effortIdx;
    if (e.key === 'ArrowLeft' || e.key === 'ArrowDown') i = Math.max(0, i - 1);
    else if (e.key === 'ArrowRight' || e.key === 'ArrowUp') i = Math.min(last, i + 1);
    else if (e.key === 'Home') i = 0;
    else if (e.key === 'End') i = last;
    else return;
    e.preventDefault();
    const v = effortOpts[i]?.value ?? null;
    if (v !== effortValue) void setEffort(v);
  }

  /// 模糊搜索：provider 名或模型 id 里含 query 即命中（大小写不敏感）。
  const filtered = $derived(
    query.trim()
      ? models.filter((m) => `${m.provider}/${m.id}`.toLowerCase().includes(query.trim().toLowerCase()))
      : models
  );
  /// 分组标题：自定义端点（`openai-compat:<名字>` 等）只显示名字部分，完整 id 太长。
  function groupLabel(provider: string): string {
    const m = /^(?:openai-compat|anthropic-compat|custom):(.*)$/.exec(provider);
    return m ? m[1] : provider;
  }
  /// 按 provider 分组（保持后端的字典序，每组内按 id 排）。
  const grouped = $derived.by(() => {
    const map = new Map<string, ModelItem[]>();
    for (const m of filtered) {
      const arr = map.get(m.provider) ?? [];
      arr.push(m);
      map.set(m.provider, arr);
    }
    return [...map.entries()];
  });

  function place() {
    if (!btn) return;
    const r = btn.getBoundingClientRect();
    // 300：模型 id + 上下文 + 底下那行思考强度都要摆得下。空状态也用同一个宽度 ——
    // 同一个浮层换两种宽度，看着像两个控件。
    const w = 300;
    menuStyle = `left:${Math.max(8, Math.min(r.left, window.innerWidth - w - 12))}px; bottom:${window.innerHeight - r.top + 6}px; width:${w}px;`;
  }

  /// 探测信息（读图 / 思考档位 / key 在不在）按**生效的那一个模型**查 ——
  /// 会话覆盖了模型 ⇒ 查覆盖的那个，能力随会话走。`$effect` 盯着生效选择：
  /// 切会话 / 会话里换模型 / 改全局，都重拉一次。
  async function refresh() {
    try {
      info = await api.assistantModel({
        provider: currentProvider || null,
        model: currentModel || null
      });
    } catch {
      info = null;
    }
  }
  $effect(() => {
    // 只读这两个：provider / model 任一变才重拉。
    void currentProvider;
    void currentModel;
    void refresh();
  });

  async function loadList() {
    try {
      const r = await api.assistantModels();
      models = r.ok ? (r.models ?? []) : [];
    } catch {
      models = [];
    }
  }

  async function pick(m: ModelItem) {
    if (busy) return;
    if (inSession && sessionThread()) {
      // 会话里换模型：**整套**写这条会话的覆盖 —— 模型换了，按旧模型选的强度 /
      // 预算一并清掉（后端 `set_overrides` 同一拍做，这里乐观同步本地）。
      const t = sessionThread();
      if (!t) return;
      const prevP = t.model_provider ?? null;
      const prevM = t.model ?? null;
      const prevE = t.effort ?? null;
      const prevB = t.ctx_budget ?? null;
      t.model_provider = m.provider;
      t.model = m.id;
      t.effort = null;
      t.ctx_budget = null;
      busy = true;
      const conn = activeConnection.name;
      if (!conn) {
        t.model_provider = prevP;
        t.model = prevM;
        t.effort = prevE;
        t.ctx_budget = prevB;
        busy = false;
        return;
      }
      try {
        await api.setThreadOverrides(conn, t.id, {
          model: { provider: m.provider, model: m.id }
        });
        await refresh();
        open = false;
      } catch {
        t.model_provider = prevP;
        t.model = prevM;
        t.effort = prevE;
        t.ctx_budget = prevB;
      } finally {
        busy = false;
      }
      return;
    }
    if (!cfg.data) return;
    const prevP = cfg.data.assistant.active_provider ?? null;
    const prevM = cfg.data.assistant.active_model ?? null;
    cfg.data.assistant.active_provider = m.provider;
    cfg.data.assistant.active_model = m.id;
    busy = true;
    try {
      await api.putConfig(cfg.data);
      await refresh();
      open = false;
    } catch {
      // 存不进去（整份被拒）⇒ 磁盘还是旧值，界面拨回去
      cfg.data.assistant.active_provider = prevP;
      cfg.data.assistant.active_model = prevM;
    } finally {
      busy = false;
    }
  }

  function onDocPointerDown(e: PointerEvent) {
    if (!open) return;
    const t = e.target as Node | null;
    if (t && (menu?.contains(t) || btn?.contains(t))) return;
    open = false;
  }

  /// 上下文长度格式化成「128K / 1M」。
  function fmtCtx(n: number): string {
    return n >= 1_000_000 ? `${(n / 1_000_000).toFixed(n % 1_000_000 ? 1 : 0)}M` : `${Math.round(n / 1000)}K`;
  }

  onMount(() => {
    document.addEventListener('pointerdown', onDocPointerDown, true);
    void refresh();
    return () => document.removeEventListener('pointerdown', onDocPointerDown, true);
  });

  // 设置弹窗**关上那一刻**重拉一次（用户可能刚在里头配完/测完模型 ——
  // 不 refresh 的话 chip 还显示 mount 时的旧值，要刷新页面才变）。
  let wasSettingsOpen = false;
  $effect(() => {
    const open = settingsModal.open;
    if (wasSettingsOpen && !open) void refresh();
    wasSettingsOpen = open;
  });
</script>

<button
  class="mc"
  bind:this={btn}
  onclick={() => {
    open = !open;
    if (open) {
      query = '';
      place();
      void loadList();
      queueMicrotask(() => searchInput?.focus());
    }
  }}
  title={hasKey ? `模型：${currentProvider ? currentProvider + '/' : ''}${currentModel || '未知'}` : '还没配模型，点我去配'}
  aria-haspopup="true"
  aria-expanded={open}
>
  {#if hasKey}
    <span class="mc-dot" class:ok={canRead}></span>
    <span class="mc-name">{currentModel || '模型'}</span>
  {:else}
    <Icon name="settings" size={11} />
    <span class="mc-name">还没配模型</span>
  {/if}
</button>

{#if open}
  <div class="mc-menu" bind:this={menu} style={menuStyle} role="menu">
    {#if hasKey}
      <div class="mc-search">
        <Icon name="search" size={12} />
        <input autocapitalize="off" autocorrect="off"
          class="mc-q"
          type="text"
          bind:this={searchInput}
          bind:value={query}
          placeholder="搜索模型…"
          spellcheck="false"
          autocomplete="off"
        />
      </div>
      {#if grouped.length}
        {#each grouped as [provider, items] (provider)}
          <!-- 自定义端点显示成「族 · 名字」（`openai-compat:my-gw` ⇒ `my-gw`） -->
          <div class="mc-group">{groupLabel(provider)}</div>
          {#each items as m (`${m.provider}/${m.id}`)}
            <button
              class="mc-item"
              class:on={m.provider === currentProvider && m.id === currentModel}
              class:untested={m.verified === false}
              role="menuitem"
              title={m.verified === false ? '还没测过能不能用（设置里点「测试」可筛掉不能用的）' : ''}
              onclick={() => pick(m)}
              disabled={busy}
            >
              <span class="mc-item-dot" class:ok={m.can_read_images}></span>
              <span class="mc-item-id">{m.id}</span>
              <!-- 上下文只在**确定**（>0）时显示；后端给 null = 表里查不到 ⇒ 不摆数字，别误导 -->
              {#if m.context_window && m.context_window > 0}
                <span class="mc-item-ctx">{fmtCtx(m.context_window)}</span>
              {/if}
              {#if m.provider === currentProvider && m.id === currentModel}
                <Icon name="check" size={12} />
              {/if}
            </button>
          {/each}
        {/each}
      {:else if query}
        <Empty icon="search" text="没有匹配的模型" size="sm" />
      {:else}
        <div class="mc-hint">拉不到模型名单</div>
      {/if}

      <!-- 思考强度：跟模型放在一起选 —— 换模型和调深浅是同一个动作。
           模型没有思考能力 / 一档都没有 ⇒ 整行不摆，退回一条普通分隔线。
           ⚠️ 这行 sticky 贴底：模型列表长的时候，换完模型不用再滚到底才能调强度。 -->
      {#if effortOpts.length > 1}
        <div class="mc-effort">
          <div class="mc-effort-head">
            <span class="mc-effort-lbl">思考强度</span>
            <span class="mc-effort-val">{effortLabel}</span>
          </div>
          <div
            class="mc-effort-track"
            class:busy
            bind:this={track}
            role="slider"
            tabindex="0"
            aria-label="思考强度"
            aria-valuemin={0}
            aria-valuemax={effortOpts.length - 1}
            aria-valuenow={effortIdx}
            aria-valuetext={effortLabel}
            style={`--p:${effortPct}`}
            onpointerdown={onTrackDown}
            onpointermove={onTrackMove}
            onpointerup={onTrackUp}
            onpointercancel={onTrackUp}
            onkeydown={onTrackKey}
          >
            <div class="mc-effort-bar"></div>
            <!-- 档位锚点：滑块是离散的，每一档都画一枚小点；否则只看得见白点，
                 不知道中间还有几档、能停在哪。 -->
            {#each effortOpts as _, i (i)}
              <span
                class="mc-effort-tick"
                class:active={i === effortIdx}
                style={`--t:${effortOpts.length > 1 ? i / (effortOpts.length - 1) : 0}`}
              ></span>
            {/each}
            <div class="mc-effort-knob"></div>
          </div>
        </div>
      {:else}
        <div class="mc-sep"></div>
      {/if}
    {:else}
      <Empty icon="settings" text="还没配任何模型提供方" size="sm" />
    {/if}

    <!-- 「模型管理」：去设置里配模型（提供方 / 端点 / key）。这里**不**做自定义模型名输入 ——
         配置归设置（旧版也是 `openSettings()` 滚到模型那一节），别在两处各写一套。 -->
    <button
      class="mc-foot"
      role="menuitem"
      type="button"
      onclick={() => {
        open = false;
        openSettings('model');
      }}
    >
      <Icon name="settings" size={12} />
      <span>模型管理…</span>
    </button>
  </div>
{/if}

<style>
  .mc {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    max-width: 180px;
    height: 22px;
    padding: 0 8px;
    border: none;
    border-radius: 999px;
    background: transparent;
    color: var(--color-text-muted);
    font-size: 11px;
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .mc:hover {
    background: var(--color-hover);
    color: var(--color-text-secondary);
  }
  .mc-name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  /* 小圆点：绿 = 这个模型能读图片；灰 = 不能 / 未知。
     ⚠️ 「不能读图」别用 warning 色 —— 红点看着像「这模型不可用」（2026-10-23 用户报）。 */
  .mc-dot {
    width: 6px;
    height: 6px;
    flex: 0 0 auto;
    border-radius: 50%;
    background: var(--color-text-muted);
    opacity: 0.55;
  }
  .mc-dot.ok {
    background: var(--color-success);
    opacity: 1;
  }

  .mc-menu {
    position: fixed;
    z-index: 60;
    max-height: 420px;
    overflow-y: auto;
    padding: 4px;
    background: var(--color-surface-raised);
    border-radius: var(--radius-md);
    box-shadow: var(--shadow-popover);
  }
  /* 搜索盒：icon 和输入都在这个带边框的框里（2026-10-24 用户：icon 摆框外看着像没对齐） */
  .mc-search {
    display: flex;
    align-items: center;
    gap: 6px;
    height: 28px;
    margin-bottom: 4px;
    padding: 0 9px;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-md);
    background: var(--color-surface-sunken);
    color: var(--color-text-muted);
  }
  .mc-search .mc-q {
    flex: 1;
    min-width: 0;
    height: auto;
    padding: 0;
    border: none;
    background: transparent;
    color: var(--color-text);
    font-size: 12px;
    font-family: inherit;
    outline: none;
    /* 全局 `:focus-visible` 那枚 focus-ring box-shadow 会打到 input 自己的边缘上，
       高亮只框住文字区、外框和 icon 落在圈外（2026-10-24 用户报）⇒ 内层不画焦点视觉 */
    box-shadow: none;
  }
  .mc-search .mc-q:focus,
  .mc-search .mc-q:focus-visible {
    border: none;
    box-shadow: none;
    outline: none;
  }
  /* 焦点高亮画在**整体外框**上（内层 input 无边框无环） */
  .mc-search:focus-within {
    border-color: var(--color-primary);
  }
  .mc-q::placeholder {
    color: var(--color-text-muted);
  }
  /* provider 分组标题 */
  .mc-group {
    padding: 5px 8px 2px;
    font-size: 10.5px;
    font-weight: 600;
    color: var(--color-text-muted);
    text-transform: uppercase;
    letter-spacing: 0.04em;
  }
  .mc-item {
    display: flex;
    align-items: center;
    gap: 7px;
    width: 100%;
    padding: 6px 8px;
    border: none;
    border-radius: 5px;
    background: transparent;
    color: var(--color-text-secondary);
    font-size: 12px;
    text-align: left;
    cursor: pointer;
  }
  .mc-item:hover:not(:disabled) {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .mc-item.on {
    color: var(--color-text);
  }
  /* 没测过的：淡一点，但**照样能选**（配了就该能用，测试只是筛掉坏的） */
  .mc-item.untested {
    opacity: 0.72;
  }
  .mc-item:disabled {
    opacity: 0.5;
    cursor: default;
  }
  .mc-item-dot {
    width: 6px;
    height: 6px;
    flex: 0 0 auto;
    border-radius: 50%;
    background: var(--color-text-muted);
    opacity: 0.55;
  }
  .mc-item-dot.ok {
    background: var(--color-success);
    opacity: 1;
  }
  .mc-item-id {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    font-family: var(--font-mono);
    font-size: 11.5px;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .mc-item-ctx {
    flex: 0 0 auto;
    font-size: 10px;
    color: var(--color-text-muted);
    font-variant-numeric: tabular-nums;
  }
  .mc-sep {
    height: 1px;
    margin: 4px 6px;
    background: var(--color-border-weak);
  }
  /* 思考强度：上面一行「标签 + 当前档位」，下面一条滑轨。
     sticky 贴底（菜单 padding 是 4px，用负 margin 抹平，背景跟菜单同色才能盖住列表）。 */
  .mc-effort {
    position: sticky;
    bottom: 0;
    z-index: 1;
    margin: 0 -4px -4px;
    padding: 7px 10px 9px;
    border-top: 1px solid var(--color-border-weak);
    background: var(--color-surface-raised);
  }
  .mc-effort-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    margin-bottom: 8px;
  }
  .mc-effort-lbl {
    font-size: 11px;
    color: var(--color-text-muted);
  }
  .mc-effort-val {
    font-size: 11px;
    color: var(--color-text-secondary);
    font-variant-numeric: tabular-nums;
  }
  /* 滑轨：交互区比可视条高（18px），点偏一点也能命中。
     可视条左右各让 7px —— 白点半径那么大，让出来它才不会在两端出界。 */
  .mc-effort-track {
    position: relative;
    display: flex;
    align-items: center;
    height: 18px;
    cursor: pointer;
    outline: none;
    touch-action: none;
    user-select: none;
    -webkit-user-select: none;
  }
  .mc-effort-track.busy {
    opacity: 0.55;
    cursor: default;
  }
  .mc-effort-track:focus-visible {
    border-radius: 999px;
    box-shadow: var(--color-focus-ring);
  }
  /* 整条都着色：左淡右浓的琥珀（信号色＝调得越深越亮），白点只负责指出当前在哪一格。 */
  .mc-effort-bar {
    position: absolute;
    left: 7px;
    right: 7px;
    height: 8px;
    border-radius: 999px;
    background: linear-gradient(
      90deg,
      color-mix(in srgb, var(--color-primary) 32%, var(--color-border-weak)),
      var(--color-primary)
    );
  }
  /* 档位锚点：白心 + 深色描边，压在哪一档上都看得见（左端是暗琥珀、右端是亮琥珀，
     只有一种颜色会有一头糊掉）。当前档被白点盖住，其余几档负责说明「还能停在哪」。 */
  .mc-effort-tick {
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
  .mc-effort-tick.active {
    background: var(--color-on-primary);
    box-shadow: 0 0 0 1.5px color-mix(in srgb, #000 55%, transparent);
  }
  /* 白点：`--p` 是 0~1 的进度（模板里算好传进来），按「两端各留 7px」的可用宽度定位。 */
  .mc-effort-knob {
    position: absolute;
    top: 50%;
    left: calc(7px + (100% - 14px) * var(--p));
    width: 14px;
    height: 14px;
    margin: -7px 0 0 -7px;
    border-radius: 50%;
    background: var(--color-on-primary);
    /* 白点也需要一圈暗边：亮琥珀那半段上，白点没有轮廓会跟轨道糊在一起。 */
    box-shadow:
      0 0 0 2px color-mix(in srgb, var(--color-surface-raised) 80%, transparent),
      0 1px 4px rgba(0, 0, 0, 0.45);
    pointer-events: none;
  }
  .mc-hint {
    padding: 6px 8px;
    font-size: 11px;
    color: var(--color-text-muted);
  }
  /* 「模型管理…」：跟列表同一套语言，左边一个齿轮 */
  .mc-foot {
    display: flex;
    align-items: center;
    gap: 7px;
    width: 100%;
    padding: 7px 8px;
    border: none;
    border-radius: 5px;
    background: transparent;
    color: var(--color-text-secondary);
    font-size: 11.5px;
    text-align: left;
    cursor: pointer;
  }
  .mc-foot:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
</style>
