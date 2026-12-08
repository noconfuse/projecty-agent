<script lang="ts">
  // 输入框底栏的「ACP 会话模式」胶囊 —— 放权限控件（AcpPermChip）右侧。
  //
  // 会话模式档是 agent 经 ACP configOptions 报来的、set_config_option 真能切的档：
  // opencode mode(build/plan)、cursor mode(agent/plan/ask)、codex collaboration_mode(default/plan)、
  // qwen/kimi mode(plan/default/Auto Edit/Auto/YOLO)。跟权限档（AcpPermChip）分开摆，无搜索框。
  // 实测 set 生效：codex/opencode/cursor 的 mode 切后 currentValue 立即变（docs/32 §5.7）。
  import { onMount } from 'svelte';
  import { api } from '$lib/api/client';
  import Icon from '$lib/components/Icon.svelte';
  import { activeClient, chat } from '$lib/stores/chat.svelte';
  import { activeConnection } from '$lib/stores/app.svelte';
  import {
    type AcpConfig as ConfigOption,
    isSessionMode,
    modeLabel,
    modeDesc,
  } from '$lib/acpConfig';

  let open = $state(false);
  let busy = $state(false);
  let available = $state(false);
  /// 会话可能有多个模式档（罕见），都收下，每档一枚胶囊；用数组存。
  let opts = $state<ConfigOption[]>([]);
  let btnEls: Record<string, HTMLButtonElement> = {};
  let menu = $state<HTMLDivElement | null>(null);
  let menuStyle = $state('');
  let openId = $state<string | null>(null);
  let loadSeq = 0;

  const client = $derived(activeClient());
  // 判据唯一真源 = chat.selectedId（跟发送端同源）：threads.items 没刷新时也能按已有
  // 会话写后端，避免"界面显示、后端没落库"（2026-11-21 pi 模型不同步那次）。只依赖 id
  // 字符串，loadThreads() 刷新换对象也不会让 hover 中的浮层凭空消失。
  const threadId = $derived(chat.selectedId ?? '');
  const conn = $derived(activeConnection.name);

  function sameAcpContext(key: { client: string; conn: string | null; threadId?: string }): boolean {
    return key.client === client && key.conn === conn && key.threadId === (threadId || undefined);
  }

  function selectedOf(o: ConfigOption): string {
    if (threadId) return o.selected || o.current;
    return chat.pendingAcpConfig[o.id] || o.current;
  }
  function nameOf(o: ConfigOption, value: string): string {
    const c = o.options.find((x) => x.value === value);
    return modeLabel(value, c?.name || '');
  }
  /// kimi 的 mode 官方 description 是 "Session permission mode"（工具审批策略），
  /// 不是会话行为模式；按官方原文改叫"审批模式"，别叫"会话模式"误导人。
  function modeKind(): string {
    return /kimi/i.test(client) ? '审批模式' : '会话模式';
  }

  async function load() {
    const seq = ++loadSeq;
    const key = { client, conn, threadId: threadId || undefined };
    // 旧模式档立刻撤掉：新探测没回来前没有可点的模式胶囊。
    available = false;
    opts = [];
    open = false;
    openId = null;
    busy = false;
    if (!key.client || key.client === 'assistant' || !key.conn) return;
    try {
      const r = await api.acpModels(key.client, key.conn, key.threadId);
      if (seq !== loadSeq || key.client !== client || key.conn !== conn || key.threadId !== (threadId || undefined))
        return;
      const modes = (r.configs ?? []).filter(isSessionMode);
      opts = modes;
      available = modes.length > 0;
    } catch {
      if (seq === loadSeq) {
        opts = [];
        available = false;
      }
    }
  }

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
    const w = 200;
    menuStyle = `left:${Math.max(8, Math.min(r.left, window.innerWidth - w - 12))}px; bottom:${window.innerHeight - r.top + 6}px; width:${w}px;`;
  }
  function toggle(id: string) {
    if (openId === id) {
      open = false;
      openId = null;
      return;
    }
    openId = id;
    open = true;
    place(id);
  }
  const openOpt = $derived(openId ? opts.find((o) => o.id === openId) ?? null : null);

  function onDocPointerDown(e: PointerEvent) {
    if (!open) return;
    const t = e.target as Node | null;
    if (t && (menu?.contains(t) || (openId && btnEls[openId]?.contains(t)))) return;
    open = false;
    openId = null;
  }

  async function pick(o: ConfigOption, value: string) {
    if (busy || value === selectedOf(o)) {
      open = false;
      openId = null;
      return;
    }
    const key = { client, conn, threadId: threadId || undefined };
    if (threadId && key.conn) {
      const prev = o.selected ?? null;
      o.selected = value;
      busy = true;
      try {
        const r = await api.setThreadAcpConfig(key.conn, threadId, o.id, value);
        if (r.ok !== true) o.selected = prev; // 后端没落库就回滚，不显示假成功
      } catch {
        o.selected = prev;
      } finally {
        busy = false;
      }
    } else {
      if (!sameAcpContext(key)) return;
      chat.pendingAcpConfig = { ...chat.pendingAcpConfig, [o.id]: value };
    }
    open = false;
    openId = null;
  }

  onMount(() => {
    document.addEventListener('pointerdown', onDocPointerDown, true);
    return () => document.removeEventListener('pointerdown', onDocPointerDown, true);
  });
</script>

{#if available}
  {#each opts as o (o.id)}
    <button
      class="am"
      bind:this={btnEls[o.id]}
      onclick={() => toggle(o.id)}
      title={`${client} 的${modeKind()}：${nameOf(o, selectedOf(o))}`}
      aria-haspopup="true"
      aria-expanded={openId === o.id}
      disabled={busy}
    >
      <span class="nm">{nameOf(o, selectedOf(o))}</span>
      <span class="cv" class:up={openId === o.id}><Icon name="chevron-down" size={11} /></span>
    </button>
  {/each}
{/if}

{#if open && openOpt}
  <div class="am-menu" bind:this={menu} style={menuStyle} role="menu">
    {#each openOpt.options as c (c.value)}
      {@const on = c.value === selectedOf(openOpt)}
      <button
        class="mm-item"
        class:on
        role="menuitemradio"
        aria-checked={on}
        disabled={busy}
        title={modeDesc(c.value) || undefined}
        onclick={() => pick(openOpt, c.value)}
      >
        <span>{modeLabel(c.value, c.name)}</span>
        {#if on}<Icon name="check" size={12} />{/if}
      </button>
    {/each}
  </div>
{/if}

<style>
  .am {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    flex: 0 0 auto;
    height: 22px;
    padding: 0 8px;
    border: 0;
    border-radius: 999px;
    background: transparent;
    color: var(--color-text-muted);
    font-size: 11.5px;
    cursor: pointer;
    white-space: nowrap;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .am:hover { background: var(--color-hover); color: var(--color-text); }
  .am:disabled { opacity: 0.6; cursor: default; }
  .cv { display: inline-flex; opacity: 0.7; transition: transform var(--transition-fast); }
  .cv.up { transform: rotate(180deg); }
  .am-menu {
    position: fixed;
    z-index: 60;
    padding: 5px;
    border-radius: var(--radius-md);
    background: var(--color-surface-raised);
    box-shadow: var(--shadow-popover);
  }
  .mm-item {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    width: 100%;
    padding: 7px 9px;
    border: 0;
    border-radius: 5px;
    background: transparent;
    color: var(--color-text);
    font-size: 12px;
    text-align: left;
    cursor: pointer;
  }
  .mm-item:hover:not(:disabled) { background: var(--color-hover); }
  .mm-item:disabled { opacity: 0.6; cursor: default; }
  .mm-item.on { background: var(--color-primary-soft); }
</style>
