<script lang="ts">
  // 模型选择器（**表单里用**）：定时任务配置弹窗 / 飞书机器人 / 企微机器人共用这一个。
  //
  // 跟输入框底栏那枚 `ModelChip` 的区别：那个改的是**全局** active 模型（`PUT /api/config`），
  // 这里是某个自动化自己的一条字段 —— 选完只进草稿，跟着表单一起保存。
  // 数据源仍是 `GET /api/assistant/models`（跨 provider 并集，跟 ModelChip 同一份）。
  //
  // 口径（2026-10-24 用户拍板）：
  // - **产品上没有「默认模型」这个概念** ⇒ 这里永远显示一条具体模型，不再有「跟随全局」选项；
  //   老配置里这两项是空的（当年＝跟随全局）⇒ 挂载时用当前在用的那条补成具体值，跟着表单一起落盘；
  // - 选具体项 = provider + model **成对**落，避免「换了 provider、模型名还是上一家的」；
  // - 设置里把模型改了 / 删了 ⇒ 存的那条对不上号 = 显示「不生效」，催用户重选；
  // - 只在客户端是内置助手时显示（外部 CLI 的模型归它自己管，表单里不摆这个字段）。
  //
  // ⚠️ 自绘下拉（同 `ClientSelect` / `Dropdown`）：WKWebView 里原生 `<select>` 的弹出层
  //    不受控、跟主题也对不上（`MEMORY-frontend`）。
  import { onMount } from 'svelte';
  import { api, type AssistantModels } from '$lib/api/client';
  import Icon from '$lib/components/Icon.svelte';
  import Empty from '$lib/components/Empty.svelte';
  import Loading from '$lib/components/Loading.svelte';
  import { portal } from '$lib/popover';

  type ModelItem = NonNullable<AssistantModels['models']>[number];

  let {
    provider = '',
    model = '',
    onchange,
    disabled = false
  }: {
    provider?: string;
    model?: string;
    onchange: (provider: string, model: string) => void;
    disabled?: boolean;
  } = $props();

  let open = $state(false);
  let loading = $state(false);
  /// 名单**成功拉到过**（拉到空数组也算）—— 只有拉到过才敢判「不生效」。
  let ready = $state(false);
  let list = $state<AssistantModels | null>(null);
  let query = $state('');
  let trig = $state<HTMLButtonElement | null>(null);
  let menuEl = $state<HTMLDivElement | null>(null);
  let searchInput = $state<HTMLInputElement | null>(null);
  let menuStyle = $state('');

  const models = $derived(list?.models ?? []);
  /// 当前存的这条在名单里吗。
  const current = $derived(models.find((m) => m.provider === provider && m.id === model));
  /// 存了模型、名单也拉到了，但对不上号 ⇒ 这一轮执行其实用不上它（设置里改过 / 删过）。
  const dead = $derived(ready && !loading && !!model && !current);
  const deadFull = $derived(`${provider ? provider + '/' : ''}${model}`);

  /// 模糊搜索：provider 名或模型 id 里含 query 即命中（大小写不敏感）。
  const filtered = $derived(
    query.trim()
      ? models.filter((m) =>
          `${m.provider}/${m.id}`.toLowerCase().includes(query.trim().toLowerCase())
        )
      : models
  );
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
  /// 自定义端点（`openai-compat:<名字>` 等）在分组标题里只显示名字部分，完整 id 太长。
  function groupLabel(p: string): string {
    const m = /^(?:openai-compat|anthropic-compat|custom):(.*)$/.exec(p);
    return m ? m[1] : p;
  }

  const label = $derived(model || '选择模型');

  async function load() {
    loading = true;
    try {
      const r = await api.assistantModels();
      if (r.ok) {
        list = r;
        ready = true;
        // 老配置（这两项空着＝当年跟随全局）⇒ 补成**当前真在用的那一条**，
        // 表单里从此只有具体模型，没有「默认」这种虚值。
        if (!model && r.active_model) onchange(r.active_provider ?? '', r.active_model);
      } else {
        list = null;
      }
    } catch {
      list = null;
    } finally {
      loading = false;
    }
  }

  function place() {
    if (!trig) return;
    const r = trig.getBoundingClientRect();
    const w = Math.max(r.width, 280);
    const h = 340;
    const below = window.innerHeight - r.bottom;
    menuStyle =
      below < h + 8 && r.top > below
        ? `left:${Math.max(8, r.left)}px; width:${w}px; bottom:${window.innerHeight - r.top + 6}px;`
        : `left:${Math.max(8, r.left)}px; width:${w}px; top:${r.bottom + 6}px;`;
  }

  function toggle() {
    if (disabled) return;
    if (!open) {
      query = '';
      place();
      void load();
      queueMicrotask(() => searchInput?.focus());
    }
    open = !open;
  }

  function pick(p: string, m: string) {
    open = false;
    if (p !== provider || m !== model) onchange(p, m);
  }

  /// 上下文长度格式化成「128K / 1M」（跟 ModelChip 同款）。
  function fmtCtx(n: number): string {
    return n >= 1_000_000
      ? `${(n / 1_000_000).toFixed(n % 1_000_000 ? 1 : 0)}M`
      : `${Math.round(n / 1000)}K`;
  }

  // 挂载就拉一次：不点开也要知道「存的那条还在不在名单里」（不生效标记）和「该补哪条具体模型」。
  onMount(() => void load());

  // 开着的时候：Esc / **外部**滚动 / resize 都关掉（fixed 菜单不跟着滚）。菜单自己的滚动放行。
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
  class="ms"
  class:ph={!model}
  class:bad={dead}
  {disabled}
  title={dead ? `${deadFull} 已不在模型名单里，请重选` : model ? deadFull : '选一条模型'}
  onclick={toggle}
  aria-haspopup="listbox"
  aria-expanded={open}
>
  <span class="ms-name">{label}</span>
  {#if provider && model}<span class="ms-prov">{provider}</span>{/if}
  {#if dead}
    <span class="ms-dead"><Icon name="alert" size={11} />不生效</span>
  {/if}
  <span class="ms-chev" class:up={open}><Icon name="chevron-down" size={11} /></span>
</button>

{#if open}
  <!-- 点外部关闭。⚠️ 必须 preventDefault：万一被包在 `<label>` 里，这层全屏 div 的点击
       默认会转发给 label 的 labelable 后代（trigger）⇒ 关了又开，看着像卡死（同 `Dropdown`）。 -->
  <div
    class="ms-bd"
    use:portal
    role="presentation"
    onclick={(e) => {
      e.preventDefault();
      open = false;
    }}
  ></div>
  <div class="ms-menu pj-in-pop" use:portal bind:this={menuEl} style={menuStyle} role="listbox">
    <!-- 搜索盒：框里放放大镜 + 输入（框外摆 icon 看着像没对齐）。
         ⚠️ input 上要挂 class：弹窗整体在父表单 `.fld` 里，`.fld` 那套「36px 带边框控件」
         的规则会打到这里 —— 用两个 class 的选择器（0,4,0）压过它（0,3,1）。 -->
    <div class="ms-search">
      <Icon name="search" size={12} />
      <input autocapitalize="off" autocorrect="off"
        class="ms-q"
        type="text"
        bind:this={searchInput}
        bind:value={query}
        placeholder="搜索模型…"
        spellcheck="false"
        autocomplete="off"
        onkeydown={(e) => {
          if (e.key === 'Enter') {
            const first = filtered[0];
            if (first) pick(first.provider, first.id);
          }
        }}
      />
    </div>

    {#if dead}
      <div class="ms-dead-row">
        <Icon name="alert" size={12} />
        <span>{deadFull} 已不在模型名单里，执行时不会生效 —— 重选一个</span>
      </div>
    {/if}

    {#if grouped.length}
      {#each grouped as [p, items] (p)}
        <div class="ms-group">{groupLabel(p)}</div>
        {#each items as m (`${m.provider}/${m.id}`)}
          {@const on = m.provider === provider && m.id === model}
          <button
            type="button"
            class="ms-item"
            class:on
            class:untested={m.verified === false}
            role="option"
            aria-selected={on}
            title={m.verified === false ? '还没测过能不能用（设置里点「测试」可筛掉不能用的）' : ''}
            onclick={() => pick(m.provider, m.id)}
          >
            <span class="ms-item-dot" class:ok={m.can_read_images}></span>
            <span class="ms-item-id">{m.id}</span>
            {#if m.context_window && m.context_window > 0}
              <span class="ms-item-ctx">{fmtCtx(m.context_window)}</span>
            {/if}
            {#if on}<Icon name="check" size={12} />{/if}
          </button>
        {/each}
      {/each}
    {:else if loading}
      <div class="ms-hint"><Loading /></div>
    {:else if query.trim()}
      <Empty icon="search" text="没有匹配的模型" size="sm" />
    {:else}
      <Empty icon="settings" text="还没配模型提供方，先去设置里配 Key 和模型" size="sm" />
    {/if}
  </div>
{/if}

<style>
  /* 触发器镜像 `.fld input` / `ClientSelect` 那套 36px 表单控件（表单里并排时不矮一截） */
  .ms {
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
  .ms:focus,
  .ms:focus-visible {
    border-color: var(--color-primary);
  }
  .ms:disabled {
    opacity: 0.55;
    cursor: default;
  }
  .ms-name {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  /* 还没选（拉不到名单）＝没填的样子，字弱一档 */
  .ms.ph .ms-name {
    color: var(--color-text-muted);
  }
  /* 存的模型已经不在名单里：整条按「这里有问题」着色 */
  .ms.bad {
    border-color: var(--color-warning);
  }
  .ms.bad .ms-name {
    color: var(--color-warning);
  }
  .ms-prov {
    flex: 0 0 auto;
    max-width: 32%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    padding: 0 5px;
    border-radius: 999px;
    background: var(--color-primary-soft);
    color: var(--color-primary-strong);
    font-size: 10px;
    line-height: 15px;
  }
  .ms-dead {
    flex: 0 0 auto;
    display: inline-flex;
    align-items: center;
    gap: 3px;
    font-size: 10.5px;
    color: var(--color-warning);
  }
  .ms-chev {
    flex: none;
    display: inline-flex;
    color: var(--color-text-muted);
    transition: transform var(--transition-fast);
  }
  .ms-chev.up {
    transform: rotate(180deg);
  }

  .ms-bd {
    position: fixed;
    inset: 0;
    z-index: 1490;
  }
  .ms-menu {
    position: fixed;
    display: flex;
    flex-direction: column;
    max-height: 340px;
    overflow-y: auto;
    padding: 6px;
    background: var(--color-surface-raised);
    border-radius: var(--radius-md);
    box-shadow: var(--shadow-popover);
    z-index: 1500;
  }
  /* 搜索盒：icon 和输入都在这个带边框的框里 */
  .ms-search {
    display: flex;
    align-items: center;
    gap: 6px;
    height: 30px;
    margin-bottom: 4px;
    padding: 0 9px;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-md);
    background: var(--color-surface-sunken);
    color: var(--color-text-muted);
  }
  .ms-search .ms-q {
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
  .ms-search .ms-q:focus,
  .ms-search .ms-q:focus-visible {
    border: none;
    box-shadow: none;
    outline: none;
  }
  /* 焦点高亮画在**整体外框**上（内层 input 无边框无环）——同 `.ms` trigger 的口径 */
  .ms-search:focus-within {
    border-color: var(--color-primary);
  }
  .ms-q::placeholder {
    color: var(--color-text-muted);
  }
  .ms-dead-row {
    display: flex;
    align-items: flex-start;
    gap: 6px;
    margin-bottom: 4px;
    padding: 6px 8px;
    border-radius: 5px;
    background: var(--color-hover);
    color: var(--color-warning);
    font-size: 11px;
    line-height: 1.5;
  }
  .ms-group {
    padding: 5px 8px 2px;
    font-size: 10.5px;
    font-weight: 600;
    color: var(--color-text-muted);
    text-transform: uppercase;
    letter-spacing: 0.04em;
  }
  .ms-item {
    display: flex;
    align-items: center;
    gap: 7px;
    width: 100%;
    padding: 7px 8px;
    border: none;
    border-radius: 5px;
    background: transparent;
    color: var(--color-text-secondary);
    font-size: 12.5px;
    text-align: left;
    cursor: pointer;
  }
  .ms-item:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .ms-item.on {
    background: var(--color-primary-soft);
    color: var(--color-text);
  }
  /* 没测过的：淡一点，但**照样能选**（配了就该能用，测试只是筛掉坏的） */
  .ms-item.untested {
    opacity: 0.72;
  }
  .ms-item-id {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-family: var(--font-mono);
    font-size: 11.5px;
  }
  .ms-item-ctx {
    flex: 0 0 auto;
    font-size: 10px;
    color: var(--color-text-muted);
    font-variant-numeric: tabular-nums;
  }
  .ms-item-dot {
    width: 6px;
    height: 6px;
    flex: 0 0 auto;
    border-radius: 50%;
    background: var(--color-text-muted);
    opacity: 0.55;
  }
  .ms-item-dot.ok {
    background: var(--color-success);
    opacity: 1;
  }
  .ms-hint {
    padding: 8px 10px;
    font-size: 11.5px;
    color: var(--color-text-muted);
  }
</style>
