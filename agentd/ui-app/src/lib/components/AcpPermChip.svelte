<script lang="ts">
  // 输入框底栏的「ACP 权限档」胶囊 —— 放在加号右侧，跟内置助手 PermChip 同一位置、同一形态。
  //
  // codex 经 ACP 报的 mode（read-only / workspace-write / agent / agent-full-access）本质是
  // 文件 / 网络访问**权限档**，不是会话模式。曾误译成「智能体」并塞进模型胶囊旁的下拉
  // （2026-11-21 用户纠偏）—— 正解是照内置助手 PermChip 摆到加号右侧，无搜索框，中文说明。
  //
  // 数据源跟 AcpModelChip 一样（`/api/acp/models` 起短命进程探测，60s 缓存），切换走
  // `session/set_config_option`，会话级存 Thread.acp_overrides / 新会话存 pendingAcpConfig。
  import { onMount } from 'svelte';
  import { api } from '$lib/api/client';
  import Icon from '$lib/components/Icon.svelte';
  import { activeClient, chat } from '$lib/stores/chat.svelte';
  import { activeConnection } from '$lib/stores/app.svelte';
  import {
    type AcpConfig as ConfigOption,
    isPermission,
    PERMISSION_ZH,
    PERMISSION_DESC_ZH,
  } from '$lib/acpConfig';

  let open = $state(false);
  let busy = $state(false);
  let available = $state(false);
  let opt = $state<ConfigOption | null>(null);
  let btn = $state<HTMLButtonElement | null>(null);
  let menu = $state<HTMLDivElement | null>(null);
  let menuStyle = $state('');
  let loadSeq = 0;

  const client = $derived(activeClient());
  // 判据唯一真源 = chat.selectedId（跟发送端同源），threads.items 没刷新也按已有会话
  // 写后端，避免"界面显示、后端没落库"；只依赖 id 字符串，刷新不冲掉 hover 浮层。
  const threadId = $derived(chat.selectedId ?? '');
  const conn = $derived(activeConnection.name);

  function sameAcpContext(key: { client: string; conn: string | null; threadId?: string }): boolean {
    return key.client === client && key.conn === conn && key.threadId === (threadId || undefined);
  }

  /// 当前生效的 value：会话钉过用它 / hero 待选用它，否则回落 agent 报的 current。
  function selected(): string {
    if (!opt) return '';
    if (threadId) return opt.selected || opt.current;
    return chat.pendingAcpConfig[opt.id] || opt.current;
  }
  const currentLabel = $derived(PERMISSION_ZH[selected()] || selected() || '权限');
  /// 是否放开到需要警示的档（完全访问）：琥珀色 + 盾牌图标，跟 PermChip 一致。
  const fullAccess = $derived(selected() === 'agent-full-access');

  async function load() {
    const seq = ++loadSeq;
    const key = { client, conn, threadId: threadId || undefined };
    // 旧权限档立刻撤掉：新探测没回来前没有可点的权限胶囊。
    available = false;
    opt = null;
    open = false;
    busy = false;
    if (!key.client || key.client === 'assistant' || !key.conn) return;
    try {
      const r = await api.acpModels(key.client, key.conn, key.threadId);
      if (seq !== loadSeq || key.client !== client || key.conn !== conn || key.threadId !== (threadId || undefined))
        return;
      const perm = (r.configs ?? []).find(isPermission) ?? null;
      opt = perm;
      available = !!perm;
    } catch {
      if (seq === loadSeq) available = false;
    }
  }

  // 切会话 / 连接 / 客户端 ⇒ 立即撤掉旧档并重探测。
  $effect(() => {
    void client;
    void conn;
    void threadId;
    void load();
  });

  function place() {
    if (!btn) return;
    const r = btn.getBoundingClientRect();
    const w = 268;
    menuStyle = `left:${Math.max(8, Math.min(r.left, window.innerWidth - w - 12))}px; bottom:${window.innerHeight - r.top + 6}px; width:${w}px;`;
  }
  function toggle() {
    open = !open;
    if (open) place();
  }
  function onDocPointerDown(e: PointerEvent) {
    if (!open) return;
    const t = e.target as Node | null;
    if (t && (menu?.contains(t) || btn?.contains(t))) return;
    open = false;
  }

  async function pick(value: string) {
    const o = opt;
    if (!o || busy || value === selected()) {
      open = false;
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
  }

  onMount(() => {
    document.addEventListener('pointerdown', onDocPointerDown, true);
    return () => document.removeEventListener('pointerdown', onDocPointerDown, true);
  });
</script>

{#if available && opt}
  <button
    class="perm"
    class:on={fullAccess}
    bind:this={btn}
    onclick={toggle}
    title={`${client} 的文件访问权限：${currentLabel}`}
    aria-haspopup="true"
    aria-expanded={open}
    disabled={busy}
  >
    {#if fullAccess}<Icon name="shield-alert" size={13} />{/if}
    <span class="nm">{currentLabel}</span>
    <span class="cv" class:up={open}><Icon name="chevron-down" size={11} /></span>
  </button>
{/if}

{#if open && opt}
  <div class="perm-menu" bind:this={menu} style={menuStyle} role="menu">
    {#each opt.options as c (c.value)}
      {@const on = c.value === selected()}
      <button
        class="pm-item"
        class:on
        role="menuitemradio"
        aria-checked={on}
        disabled={busy}
        title={PERMISSION_DESC_ZH[c.value] || undefined}
        onclick={() => pick(c.value)}
      >
        <span class="pm-item-name">{PERMISSION_ZH[c.value] || c.name}</span>
        {#if on}<Icon name="check" size={12} />{/if}
      </button>
    {/each}
  </div>
{/if}

<style>
  .perm {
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
  .perm:hover { background: var(--color-hover); color: var(--color-text); }
  .perm.on { color: var(--color-primary); }
  .perm.on:hover { background: var(--color-primary-soft); color: var(--color-primary-strong); }
  .perm:disabled { opacity: 0.6; cursor: default; }
  .cv { display: inline-flex; opacity: 0.7; transition: transform var(--transition-fast); }
  .cv.up { transform: rotate(180deg); }
  .perm-menu {
    position: fixed;
    z-index: 60;
    padding: 5px;
    border-radius: var(--radius-md);
    background: var(--color-surface-raised);
    box-shadow: var(--shadow-popover);
  }
  .pm-item {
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
  .pm-item:hover:not(:disabled) { background: var(--color-hover); }
  .pm-item:disabled { opacity: 0.6; cursor: default; }
  .pm-item.on { background: var(--color-primary-soft); }
</style>
