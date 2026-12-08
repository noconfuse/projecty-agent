<script lang="ts">
  // 客户端选择器（**表单里用**）：自动化卡片 / 定时任务配置弹窗共用这一个。
  //
  // 跟输入框那枚 `ClientPicker` 的区别：那个是「给下一条新会话挑客户端」的 chip + 浮层
  // （还带 MCP 写入闸门）；这里是配置里的一个普通字段 —— 长得像输入框，点开是一个小菜单。
  //
  // ⚠️ **不用原生 `<select>`**（`MEMORY-frontend` 的规矩）：这个壳是 WKWebView，
  //    原生下拉的弹出层不受控、跟主题也对不上。所以自己画：按钮 + `position:fixed` 浮层
  //    （`.body` 是 `overflow-y:auto`，`absolute` 会被裁）。
  //
  // ⚠️ 选项口径跟 `ClientPicker` **一致**：内置助手 + 本机探测到、有 headless 入口的 CLI。
  //    没装 / 没有命令行入口的选不了（选了也跑不了，见 `clients::cannot_run_reason`）。
  import { clients, loadClients } from '$lib/stores/app.svelte';
  import Icon from '$lib/components/Icon.svelte';
  import ClientIcon from '$lib/components/ClientIcon.svelte';
  import { portal } from '$lib/popover';

  let {
    value = 'assistant',
    onchange,
    disabled = false,
    title = '用哪个客户端跑'
  }: {
    value?: string;
    onchange: (id: string) => void;
    disabled?: boolean;
    title?: string;
  } = $props();

  let open = $state(false);
  let trig = $state<HTMLButtonElement | null>(null);
  let menuEl = $state<HTMLDivElement | null>(null);
  let menuStyle = $state('');

  // 第一次点开才探测本机 CLI（扫路径，别随页面加载白跑）。
  $effect(() => {
    if (open && !clients.data) loadClients();
  });

  const options = $derived(
    (clients.data?.clients ?? []).filter(
      (c) => c.id === 'assistant' || (c.headless && !!c.program_path)
    )
  );

  /// 显示名：内置助手 > 探测到的 label > 原样 id（卸载了 / 换机器了也不能显示成空白）。
  const label = $derived(
    value === 'assistant'
      ? '内置助手'
      : (options.find((c) => c.id === value)?.label ?? `${value} · 本机没探测到`)
  );
  // 选中那枚 CLI 没写入当前连接的 MCP 配置 → 触发器上也亮「未接入」（跟菜单里口径一致）
  const selUnconfigured = $derived(
    value !== 'assistant' && options.find((c) => c.id === value)?.configured === false
  );

  function toggle() {
    if (disabled) return;
    if (!open && trig) {
      const r = trig.getBoundingClientRect();
      const w = Math.max(r.width, 220);
      const h = Math.min((options.length + 1) * 32 + 12, 300);
      const below = window.innerHeight - r.bottom;
      menuStyle =
        below < h + 8 && r.top > below
          ? `left:${r.left}px; width:${w}px; bottom:${window.innerHeight - r.top + 6}px;`
          : `left:${r.left}px; width:${w}px; top:${r.bottom + 6}px;`;
    }
    open = !open;
  }

  function pick(id: string) {
    open = false;
    if (id !== value) onchange(id);
  }

  // 开着的时候：Esc / 外部滚动 / resize 都关掉（fixed 浮层不跟着滚）。菜单自己的滚动放行。
  $effect(() => {
    if (!open) return;
    const close = () => (open = false);
    const onScroll = (e: Event) => {
      const t = e.target as Node | null;
      if (t && menuEl && menuEl.contains(t)) return;
      close();
    };
    const key = (e: KeyboardEvent) => e.key === 'Escape' && close();
    window.addEventListener('scroll', onScroll, true);
    window.addEventListener('resize', close);
    window.addEventListener('keydown', key);
    return () => {
      window.removeEventListener('scroll', onScroll, true);
      window.removeEventListener('resize', close);
      window.removeEventListener('keydown', key);
    };
  });
</script>

<button
  bind:this={trig}
  type="button"
  class="cs"
  {disabled}
  {title}
  onclick={toggle}
  aria-haspopup="listbox"
  aria-expanded={open}
>
  <span class="cs-ico"><ClientIcon id={value} size={13} /></span>
  <span class="cs-name">{label}</span>
  {#if selUnconfigured}<span class="cs-noconf">未接入</span>{/if}
  <span class="cs-chev" class:up={open}><Icon name="chevron-down" size={11} /></span>
</button>

{#if open}
  <div class="cs-bd" use:portal role="presentation" onclick={() => (open = false)}></div>
  <div class="cs-menu pj-in-pop" use:portal bind:this={menuEl} style={menuStyle} role="listbox">
    {#each options as c (c.id)}
      {@const on = value === c.id}
      <button
        type="button"
        class="cs-item"
        class:on
        class:builtin={c.id === 'assistant'}
        role="option"
        aria-selected={on}
        onclick={() => pick(c.id)}
      >
        <span class="cs-ico"><ClientIcon id={c.id} size={13} /></span>
        <span class="cs-item-name">
          {c.id === 'assistant' ? '内置助手' : c.label}<span
            class="cs-kind"
            class:cli={c.id !== 'assistant'}>{c.id === 'assistant' ? '内置' : 'CLI'}</span
          >
        </span>
        {#if c.id !== 'assistant' && !c.configured}
          <span class="cs-noconf" title="没写入当前员工的 MCP 配置">未接入</span>
        {/if}
        {#if on}<span class="cs-check"><Icon name="check" size={12} /></span>{/if}
      </button>
    {:else}
      {#if !clients.data}
        <div class="cs-empty">正在探测本机客户端…</div>
      {/if}
    {/each}
  </div>
{/if}

<style>
  /* 触发器镜像 `.fld input` / `Dropdown` 那套 36px 表单控件（高度/描边/圆角全对齐，
     不然在机器人、企微、定时任务的表单里跟旁边输入框矮一截 —— 2026-10-23 用户） */
  .cs {
    display: flex;
    align-items: center;
    gap: 6px;
    width: 100%;
    box-sizing: border-box;
    height: 36px;
    padding: 0 10px;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-md);
    background: var(--color-surface-sunken);
    color: var(--color-text);
    font-size: 12.5px;
    font-family: inherit;
    text-align: left;
    cursor: pointer;
    outline: none;
    transition: border-color var(--transition-fast);
  }
  .cs:focus,
  .cs:focus-visible {
    border-color: var(--color-primary);
  }
  .cs:disabled {
    opacity: 0.6;
    cursor: default;
  }
  .cs-name {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .cs-chev {
    flex: none;
    display: inline-flex;
    color: var(--color-text-muted);
    transition: transform var(--transition-fast);
  }
  .cs-chev.up {
    transform: rotate(180deg);
  }

  .cs-bd {
    position: fixed;
    inset: 0;
    z-index: 1490;
  }
  .cs-menu {
    position: fixed;
    display: flex;
    flex-direction: column;
    max-height: 300px;
    overflow-y: auto;
    padding: 4px;
    background: var(--color-surface-raised);
    border-radius: var(--radius-md);
    box-shadow: var(--shadow-popover);
    z-index: 1500;
  }
  .cs-item {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 100%;
    padding: 6px 8px;
    border: none;
    border-radius: 5px;
    background: transparent;
    color: var(--color-text-secondary);
    font-size: 12.5px;
    text-align: left;
    cursor: pointer;
  }
  .cs-item:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .cs-item.on {
    background: var(--color-primary-soft);
    color: var(--color-text);
  }
  .cs-ico {
    display: inline-flex;
    flex: none;
    color: var(--color-text-muted);
  }
  /* 内置助手整行跟本机 CLI 拉开（跟 ClientPicker 一套：图标主题色 + 实心/描边徽章） */
  .cs-item.builtin .cs-ico {
    color: var(--color-primary-strong);
  }
  .cs-kind {
    display: inline-block;
    margin-left: 6px;
    padding: 0 5px;
    border-radius: 999px;
    font-size: 10px;
    line-height: 15px;
    vertical-align: 1px;
    background: var(--color-primary-soft);
    color: var(--color-primary-strong);
  }
  .cs-kind.cli {
    background: transparent;
    border: 1px solid var(--color-border);
    color: var(--color-text-muted);
    line-height: 13px;
  }
  .cs-noconf {
    flex: none;
    padding: 0 5px;
    border: 1px solid var(--color-warning);
    border-radius: 999px;
    font-size: 10px;
    line-height: 13px;
    color: var(--color-warning);
  }
  .cs-item-name {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .cs-check {
    flex: none;
    display: inline-flex;
    color: var(--color-success);
  }
  .cs-empty {
    padding: 8px 10px;
    font-size: 12px;
    color: var(--color-text-muted);
  }
</style>
