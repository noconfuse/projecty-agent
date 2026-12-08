<script lang="ts">
  // 标题栏右侧「这一轮用哪家跑」的切换控件（2026-11-21 用户）。
  //
  // 一个会话能随时换 agent，**从下一轮生效**（会话身份 / 标题 / 历史都不动）。
  // 后端 `POST /api/threads/switch-client` 会清掉旧 agent 的 ACP / PTY 私有状态，
  // 下一轮用新 agent 的 session/new + 默认配置。切换入口放在标题栏那个客户端标识上 ——
  // 它就是"这条会话由谁在跑"的天然位置，点开选一家即可，不需要另加按钮占底栏。
  //
  // ⚠️ 浮层用 portal + 自绘菜单（项目统一约定：WKWebView 里不用原生 <select>，浮层不跟着滚）。
  import { clients, loadClients, activeConnection } from '$lib/stores/app.svelte';
  import { chat } from '$lib/stores/chat.svelte';
  import { api } from '$lib/api/client';
  import { pushError } from '$lib/stores/errors.svelte';
  import { toast } from '$lib/toast.svelte';
  import Icon from '$lib/components/Icon.svelte';
  import ClientIcon from '$lib/components/ClientIcon.svelte';
  import { portal } from '$lib/popover';

  let {
    client,
    label,
    disabled = false,
    onswitched
  }: {
    client: string;
    label: string;
    disabled?: boolean;
    onswitched?: (newClient: string) => void | Promise<void>;
  } = $props();

  let open = $state(false);
  let busy = $state(false);
  let trig = $state<HTMLButtonElement | null>(null);
  let menuEl = $state<HTMLDivElement | null>(null);
  let menuStyle = $state('');

  // 后端已剔除无 ACP 的客户端 ⇒ 这里只剩内置助手 + 有可执行入口的 ACP agent。
  const options = $derived(
    (clients.data?.clients ?? []).filter((c) => c.id === 'assistant' || (c.headless && !!c.program_path))
  );

  $effect(() => {
    if (open && !clients.data) void loadClients();
  });

  function toggle() {
    if (disabled || busy) return;
    if (!open && trig) {
      const r = trig.getBoundingClientRect();
      const w = Math.max(r.width, 210);
      const h = Math.min((options.length + 1) * 32 + 12, 320);
      const below = window.innerHeight - r.bottom;
      menuStyle =
        below < h + 8 && r.top > below
          ? `right:${window.innerWidth - r.right}px; width:${w}px; bottom:${window.innerHeight - r.top + 6}px;`
          : `right:${window.innerWidth - r.right}px; width:${w}px; top:${r.bottom + 6}px;`;
    }
    open = !open;
  }

  async function pick(id: string) {
    if (busy || id === client) {
      open = false;
      return;
    }
    const conn = activeConnection.name;
    const tid = chat.selectedId;
    if (!conn || !tid) {
      open = false;
      return;
    }
    busy = true;
    try {
      const r = await api.switchThreadClient(conn, tid, id);
      if (!r.ok) {
        pushError('ui', `切换 agent 失败：会话不存在`);
        return;
      }
      open = false;
      toast('ok', `已切换到${id === 'assistant' ? '内置助手' : labelOf(id)} · 下一轮生效`);
      await onswitched?.(id);
    } catch (e) {
      pushError('ui', `切换 agent 失败：${e instanceof Error ? e.message : String(e)}`);
    } finally {
      busy = false;
    }
  }

  function labelOf(id: string): string {
    if (id === 'assistant') return '内置助手';
    return (clients.data?.clients ?? []).find((c) => c.id === id)?.label ?? id;
  }

  // 打开时：Esc / 外部 pointerdown / 滚动 / resize 都关掉。
  $effect(() => {
    if (!open) return;
    const close = () => (open = false);
    const key = (e: KeyboardEvent) => e.key === 'Escape' && close();
    const onDown = (e: PointerEvent) => {
      const t = e.target as Node | null;
      if (t && (menuEl?.contains(t) || trig?.contains(t))) return;
      close();
    };
    window.addEventListener('keydown', key);
    window.addEventListener('resize', close);
    window.addEventListener('scroll', close, true);
    document.addEventListener('pointerdown', onDown, true);
    return () => {
      window.removeEventListener('keydown', key);
      window.removeEventListener('resize', close);
      window.removeEventListener('scroll', close, true);
      document.removeEventListener('pointerdown', onDown, true);
    };
  });
</script>

<button
  bind:this={trig}
  class="as-trig"
  type="button"
  onclick={toggle}
  disabled={disabled || busy}
  title="这一轮用 {label} 跑 · 点这里换 agent（下一轮生效）"
>
  <ClientIcon id={client} size={11} />{label}
  <span class="as-chev" class:up={open}><Icon name="chevron-down" size={9} /></span>
</button>

{#if open}
  <div class="as-bd" use:portal onclick={() => (open = false)} role="presentation"></div>
  <div class="as-menu pj-in-pop" use:portal bind:this={menuEl} style={menuStyle} role="listbox">
    <div class="as-hint">换Agent下一轮生效</div>
    {#each options as c (c.id)}
      {@const on = c.id === client}
      <button
        class="as-item"
        class:on
        role="option"
        aria-selected={on}
        disabled={busy}
        onclick={() => void pick(c.id)}
      >
        <span class="as-ico"><ClientIcon id={c.id} size={13} /></span>
        <span class="as-name">{c.id === 'assistant' ? '内置助手' : c.label}</span>
        {#if on}<span class="as-check"><Icon name="check" size={12} /></span>{/if}
      </button>
    {/each}
  </div>
{/if}

<style>
  .as-trig {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    padding: 2px 5px;
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--color-text-muted);
    font: inherit;
    font-size: 11.5px;
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .as-trig:hover:not(:disabled) {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .as-trig:disabled {
    cursor: default;
    opacity: 0.8;
  }
  .as-chev {
    display: inline-flex;
    opacity: 0.6;
    transition: transform var(--transition-fast);
  }
  .as-chev.up {
    transform: rotate(180deg);
  }
  .as-bd {
    position: fixed;
    inset: 0;
    z-index: 60;
  }
  .as-menu {
    position: fixed;
    z-index: 61;
    padding: 4px;
    border: 1px solid var(--color-border);
    border-radius: var(--radius-md);
    background: var(--color-surface-raised);
    box-shadow: var(--shadow-popover);
  }
  .as-hint {
    padding: 5px 8px 6px;
    font-size: 10.5px;
    color: var(--color-text-faint);
  }
  .as-item {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 100%;
    padding: 6px 8px;
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--color-text);
    font: inherit;
    font-size: 12px;
    text-align: left;
    cursor: pointer;
  }
  .as-item:hover:not(:disabled) {
    background: var(--color-hover);
  }
  .as-item.on {
    color: var(--color-primary);
  }
  .as-ico {
    display: inline-flex;
    flex: none;
  }
  .as-name {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .as-check {
    display: inline-flex;
    flex: none;
  }
</style>
