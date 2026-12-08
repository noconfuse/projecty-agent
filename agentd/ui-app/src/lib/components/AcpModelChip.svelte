<script lang="ts">
  // 输入框底栏的 **ACP 外部 agent 配置胶囊**（codex / opencode / kimi 等）—— 模型 / 思考档…
  //
  // 跟内置助手的 ModelChip 刻意分开：
  // - 内置助手的模型来自我们自己的配置（provider + api key）；
  // - ACP 的档位是 agent 自己经 `configOptions` 报的，只能问它本人（`/api/acp/models`
  //   起短命进程探测），切换走 `session/set_config_option`，存进会话的 Thread。
  // 两套体系不能混在一个组件里，否则「选了哪个」会各说各话。
  //
  // 每个 select 档一枚胶囊（id=model / thought_level / …）。agent 没报这档就不画。
  // 新会话（hero，没有 thread）选的档存 chat.pendingAcpConfig，首条消息带给后端落库
  // —— 否则 pick() 会被 `if (!thread) return` 吞掉，点了没反应（2026-11-21 用户报）。
  import { onMount } from 'svelte';
  import { api } from '$lib/api/client';
  import Icon from '$lib/components/Icon.svelte';
  import Empty from '$lib/components/Empty.svelte';
  import { activeClient, chat } from '$lib/stores/chat.svelte';
  import { activeConnection } from '$lib/stores/app.svelte';
  import {
    type AcpChoice as Choice,
    type AcpConfig as ConfigOption,
    isEffort,
    isModelChipConfig,
    choiceLabel,
    categoryLabel,
    EFFORT_ZH,
  } from '$lib/acpConfig';

  let openId = $state<string | null>(null);
  let busy = $state(false);
  /// 探测成功过（拿到过档位）—— 只有它为真才渲染胶囊。
  let available = $state(false);
  let loading = $state(true);
  let configs = $state<ConfigOption[]>([]);
  let query = $state('');
  let btnEls: Record<string, HTMLButtonElement> = {};
  let menu = $state<HTMLDivElement | null>(null);
  let searchInput = $state<HTMLInputElement | null>(null);
  let menuStyle = $state('');
  let loadSeq = 0;

  const client = $derived(activeClient());
  // ⚠️ 是否已有会话，唯一判据 = chat.selectedId（跟发送端 sendMessage 的 threadId 同源）。
  //    以前用 sessionThread()（从 threads.items 找）：会话已显示但 items 还没刷新时它返回
  //    null ⇒ 芯片误当 hero，把选择只写进本地便签、不写后端，界面显示 Ling、后端却是空 ⇒
  //    空回复（2026-11-21 pi 那次）。selectedId 一有值就按已有会话写后端，两本账合一。
  //    只依赖 id 字符串，不依赖 thread 对象：loadThreads() 每次刷新都换对象，依赖对象会让
  //    load() 反复重跑、openId=null，hover 中的浮层凭空消失。
  const threadId = $derived(chat.selectedId ?? '');
  const conn = $derived(activeConnection.name);

  function sameAcpContext(key: { client: string; conn: string | null; threadId?: string }): boolean {
    return key.client === client && key.conn === conn && key.threadId === (threadId || undefined);
  }

  /// 某个档当前生效的 value：会话钉过用它（已有会话）/ hero 待选用它（新会话），
  /// 否则回落 agent 报的 current。
  function selectedOf(o: ConfigOption): string {
    if (threadId) return o.selected || o.current;
    return chat.pendingAcpConfig[o.id] || o.current;
  }

  function nameOf(o: ConfigOption): string {
    const v = selectedOf(o);
    const c = o.options.find((x) => x.value === v);
    return c ? choiceLabel(o, c) : v || categoryLabel(o);
  }

  function choicesOf(o: ConfigOption): Choice[] {
    const q = query.trim().toLowerCase();
    if (!q) return o.options;
    return o.options.filter(
      (c) =>
        c.name.toLowerCase().includes(q) ||
        c.value.toLowerCase().includes(q) ||
        choiceLabel(o, c).includes(q)
    );
  }

  const openOpt = $derived(openId ? configs.find((o) => o.id === openId) ?? null : null);

  // ── 档位分工 ──
  // model 浮层底部挂思考强度滑轨（跟内置助手一致）；会话模式 / 协作档仍是独立胶囊。
  // 权限档已归 AcpPermChip；思考档按 category / id 认（thought_level / reasoning_effort）。
  const modelOpt = $derived(configs.find((o) => o.category === 'model') ?? null);
  const effortOpt = $derived(configs.find(isEffort) ?? null);
  const otherOpts = $derived(configs.filter((o) => o !== modelOpt && o !== effortOpt));
  /// 滑轨挂到哪个档的浮层：优先 model；agent 没报 model 时退到第一档，保证有入口。
  const railHost = $derived(modelOpt ?? configs[0] ?? null);

  // ── 思考强度滑轨（照内置助手 ModelChip，档位来自 agent 报的 options）──
  let track = $state<HTMLDivElement | null>(null);
  /// 拖动中停在哪一格。**松手才落盘** —— 拖一下打十几次 set_config_option 没意义。
  let dragIdx = $state<number | null>(null);
  const effortChoices = $derived(effortOpt?.options ?? []);
  const effortOpts = $derived(
    effortChoices.map((c) => ({ value: c.value, label: EFFORT_ZH[c.value] || c.name }))
  );
  const effortValue = $derived(effortOpt ? selectedOf(effortOpt) : '');
  const effortIdx = $derived.by(() => {
    if (dragIdx !== null) return dragIdx;
    const i = effortOpts.findIndex((o) => o.value === effortValue);
    return i >= 0 ? i : 0;
  });
  const effortPct = $derived(effortOpts.length > 1 ? effortIdx / (effortOpts.length - 1) : 0);
  const effortLabel = $derived.by(() => {
    if (dragIdx !== null) return effortOpts[dragIdx]?.label ?? '';
    if (!effortValue) return '默认';
    return effortOpts.find((o) => o.value === effortValue)?.label ?? effortValue;
  });

  /// 指针横坐标落在第几格（四舍五入吸附，档位是离散的）。
  function idxAt(clientX: number): number {
    const r = track?.getBoundingClientRect();
    if (!r || r.width <= 0 || effortOpts.length < 2) return effortIdx;
    const t = Math.min(1, Math.max(0, (clientX - r.left) / r.width));
    return Math.round(t * (effortOpts.length - 1));
  }
  function onTrackDown(e: PointerEvent) {
    if (busy || effortOpts.length < 2) return;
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
    if (v !== null && v !== effortValue) void setEffort(v);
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
    if (v !== null && v !== effortValue) void setEffort(v);
  }

  async function load() {
    const seq = ++loadSeq;
    const key = { client, conn, threadId: threadId || undefined };
    // 旧 agent 的档位立刻撤掉：新探测没回来前不可见，也就不会被误改。
    available = false;
    configs = [];
    openId = null;
    busy = false;
    if (!key.client || key.client === 'assistant' || !key.conn) {
      loading = false;
      return;
    }
    loading = true;
    try {
      const r = await api.acpModels(key.client, key.conn, key.threadId);
      if (seq !== loadSeq || key.client !== client || key.conn !== conn || key.threadId !== (threadId || undefined))
        return;
      // 白名单：本组件只管模型 + 思考强度（滑轨）。其它档一律不画胶囊 ——
      // 权限/模式归加号右侧的专门组件，未知开关（如 qwen 的 Off/On）根本不该出现在底栏。
      const mine = (r.configs ?? []).filter(isModelChipConfig);
      configs = mine;
      available = r.ok && mine.length > 0;
    } catch {
      if (seq === loadSeq) available = false;
    } finally {
      if (seq === loadSeq) loading = false;
    }
  }

  // 切会话 / 连接 / 客户端 ⇒ 立即撤掉旧档并重探测（不同 agent 的档位完全不同）。
  $effect(() => {
    void client;
    void conn;
    void threadId;
    void load();
  });

  function place(id: string) {
    const btn = btnEls[id];
    if (!btn) return;
    const r = btn.getBoundingClientRect();
    const w = 300;
    menuStyle = `left:${Math.max(8, Math.min(r.left, window.innerWidth - w - 12))}px; bottom:${window.innerHeight - r.top + 6}px; width:${w}px;`;
  }

  function toggle(id: string) {
    openId = openId === id ? null : id;
    if (openId) {
      query = '';
      place(id);
      queueMicrotask(() => searchInput?.focus());
    }
  }

  function onDocPointerDown(e: PointerEvent) {
    if (!openId) return;
    const t = e.target as Node | null;
    if (t && (menu?.contains(t) || (openId && btnEls[openId]?.contains(t)))) return;
    openId = null;
  }

  /// 写后端后必须验 `ok`：返回 ok:false（会话不存在等）不算成功，回滚选中值，
  /// 不能像以前那样只看有没有抛异常 —— 否则界面显示新值、后端没落库，又是一次不同步。
  async function persist(key: { client: string; conn: string | null; threadId?: string }, o: ConfigOption, value: string | null): Promise<boolean> {
    if (!key.threadId || !key.conn) return false;
    busy = true;
    try {
      const r = await api.setThreadAcpConfig(key.conn, key.threadId, o.id, value);
      return r.ok === true;
    } catch {
      return false;
    } finally {
      busy = false;
    }
  }

  async function pick(o: ConfigOption, v: Choice) {
    if (busy) return;
    const key = { client, conn, threadId: threadId || undefined };
    if (threadId && key.conn) {
      // 已有会话：写会话级覆盖（后端存 Thread，下一轮 prompt 前 set 到 agent）。
      const prev = o.selected ?? null;
      o.selected = v.value;
      if (await persist(key, o, v.value)) {
        openId = null;
      } else {
        o.selected = prev;
      }
    } else {
      if (!sameAcpContext(key)) return;
      // 新会话（hero）：还没有会话 ⇒ 存 pending，首条消息带给后端落库。
      chat.pendingAcpConfig = { ...chat.pendingAcpConfig, [o.id]: v.value };
      openId = null;
    }
  }

  async function reset(o: ConfigOption) {
    if (busy) return;
    const key = { client, conn, threadId: threadId || undefined };
    if (threadId && key.conn) {
      const prev = o.selected ?? null;
      o.selected = null;
      if (await persist(key, o, null)) {
        openId = null;
      } else {
        o.selected = prev;
      }
    } else {
      if (!sameAcpContext(key)) return;
      const next = { ...chat.pendingAcpConfig };
      delete next[o.id];
      chat.pendingAcpConfig = next;
      openId = null;
    }
  }

  /// 滑轨落盘：跟 pick 同一套存储（已有会话写会话级 / 新会话写 pending），
  /// 但不关浮层 —— 内置助手调强度时模型浮层保持打开，方便连着调。
  async function setEffort(v: string) {
    const o = effortOpt;
    if (!o || busy) return;
    const key = { client, conn, threadId: threadId || undefined };
    if (threadId && key.conn) {
      const prev = o.selected ?? null;
      o.selected = v;
      if (!(await persist(key, o, v))) o.selected = prev;
    } else {
      if (!sameAcpContext(key)) return;
      chat.pendingAcpConfig = { ...chat.pendingAcpConfig, [o.id]: v };
    }
  }

  /// 这个档有没有非默认覆盖（显示重置入口用）。
  function overridden(o: ConfigOption): boolean {
    if (threadId) return !!o.selected;
    return !!chat.pendingAcpConfig[o.id];
  }

  onMount(() => {
    document.addEventListener('pointerdown', onDocPointerDown, true);
    return () => document.removeEventListener('pointerdown', onDocPointerDown, true);
  });
</script>

{#if available && !loading}
  {#each configs.filter((o) => !isEffort(o)) as o (o.id)}
    <button
      class="acm"
      bind:this={btnEls[o.id]}
      onclick={() => toggle(o.id)}
      title={`${categoryLabel(o)}（${client}）：${nameOf(o)}`}
      aria-haspopup="true"
      aria-expanded={openId === o.id}
      disabled={busy}
    >
      <span class="acm-dot"></span>
      <span class="acm-name">{nameOf(o)}</span>
    </button>
  {/each}
{/if}

{#if openOpt}
  <div class="acm-menu" bind:this={menu} style={menuStyle} role="menu">
    <div class="acm-search">
      <Icon name="search" size={12} />
      <input
        class="acm-q"
        type="text"
        bind:this={searchInput}
        bind:value={query}
        placeholder="搜索…"
        spellcheck="false"
        autocomplete="off"
      />
    </div>
    <div class="acm-scroll">
      {#if choicesOf(openOpt).length}
        <div class="acm-list">
          {#each choicesOf(openOpt) as c (c.value)}
            <button
              class="acm-item"
              class:on={c.value === selectedOf(openOpt)}
              role="menuitem"
              title={c.value}
              onclick={() => pick(openOpt, c)}
              disabled={busy}
            >
              <span class="acm-item-name">{choiceLabel(openOpt, c)}</span>
              {#if c.value === selectedOf(openOpt)}<Icon name="check" size={12} />{/if}
            </button>
          {/each}
        </div>
      {:else if query}
        <Empty icon="search" text="没有匹配的选项" size="sm" />
      {:else}
        <Empty icon="inbox" text="没有可选项" size="sm" />
      {/if}
    </div>
    {#if railHost && openOpt?.id === railHost.id && effortOpt && effortOpts.length > 1}
      <!-- 思考强度：跟内置助手一样贴在模型浮层底部，松手才落盘。中文档位名。 -->
      <div class="acm-effort">
        <div class="acm-effort-head">
          <span class="acm-effort-lbl">思考强度</span>
          <span class="acm-effort-val">{effortLabel}</span>
        </div>
        <div
          class="acm-effort-track"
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
          <div class="acm-effort-bar"></div>
          {#each effortOpts as _, i (i)}
            <span
              class="acm-effort-tick"
              class:active={i === effortIdx}
              style={`--t:${effortOpts.length > 1 ? i / (effortOpts.length - 1) : 0}`}
            ></span>
          {/each}
          <div class="acm-effort-knob"></div>
        </div>
      </div>
    {/if}
    {#if overridden(openOpt)}
      <button class="acm-foot" role="menuitem" type="button" onclick={() => reset(openOpt)} disabled={busy}>
        <Icon name="refresh" size={12} />
        <span>回到 agent 默认</span>
      </button>
    {/if}
  </div>
{/if}

<style>
  .acm {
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
    white-space: nowrap;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .acm:hover { background: var(--color-hover); color: var(--color-text-secondary); }
  .acm:disabled { opacity: 0.6; cursor: default; }
  .acm-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--color-primary);
    flex: 0 0 auto;
  }
  .acm-name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .acm-menu {
    position: fixed;
    z-index: 60;
    display: flex;
    flex-direction: column;
    max-height: 420px;
    overflow: hidden;
    padding: 4px;
    background: var(--color-surface-raised);
    border-radius: var(--radius-md);
    box-shadow: var(--shadow-popover);
  }
  .acm-search {
    display: flex;
    flex: 0 0 auto;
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
  .acm-q {
    flex: 1;
    min-width: 0;
    background: transparent;
    border: none;
    outline: none;
    box-shadow: none;
    color: var(--color-text);
    font-size: 12px;
    font-family: inherit;
  }
  .acm-q:focus, .acm-q:focus-visible { border: none; box-shadow: none; outline: none; }
  .acm-search:focus-within { border-color: var(--color-primary); }
  .acm-scroll {
    flex: 1 1 auto;
    min-height: 0;
    overflow-y: auto;
    overscroll-behavior: contain;
  }
  .acm-list { display: flex; flex-direction: column; }
  .acm-item {
    display: flex;
    align-items: center;
    justify-content: space-between;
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
  .acm-item:hover:not(:disabled) { background: var(--color-hover); color: var(--color-text); }
  .acm-item.on { color: var(--color-text); }
  .acm-item:disabled { opacity: 0.5; cursor: default; }
  .acm-item-name { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .acm-foot {
    display: flex;
    align-items: center;
    gap: 6px;
    width: 100%;
    margin-top: 4px;
    padding: 7px 8px 3px;
    border: none;
    border-top: 1px solid var(--color-border-weak);
    background: transparent;
    color: var(--color-text-muted);
    font-size: 11.5px;
    cursor: pointer;
  }
  .acm-foot:hover { color: var(--color-text); }
  .acm-effort + .acm-foot { margin-top: 0; }
  /* 思考强度滑轨：作为浮层固定 footer，不参与列表滚动，也不会从底部漏出选项文本。 */
  .acm-effort {
    flex: 0 0 auto;
    margin: 4px -4px 0;
    padding: 7px 10px 9px;
    border-top: 1px solid var(--color-border-weak);
    background: var(--color-surface-raised);
  }
  .acm-effort-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    margin-bottom: 8px;
  }
  .acm-effort-lbl { font-size: 11px; color: var(--color-text-muted); }
  .acm-effort-val {
    font-size: 11px;
    color: var(--color-text-secondary);
    font-variant-numeric: tabular-nums;
  }
  .acm-effort-track {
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
  .acm-effort-track.busy { opacity: 0.55; cursor: default; }
  .acm-effort-track:focus-visible {
    border-radius: 999px;
    box-shadow: var(--color-focus-ring);
  }
  .acm-effort-bar {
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
  .acm-effort-tick {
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
  .acm-effort-tick.active {
    background: var(--color-on-primary);
    box-shadow: 0 0 0 1.5px color-mix(in srgb, #000 55%, transparent);
  }
  .acm-effort-knob {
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
