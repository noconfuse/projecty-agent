<script lang="ts">
  // hero（空会话）输入框**框内**那一行的目录选择器：选「下一条新会话」跑在哪个目录
  // （2026-10-22 用户；原先在输入框下方外挂，现由 Composer 的 `showDir` 放进 `.c-box` 里，
  // 参考 Trae 的目录 chip：chip + 下拉[搜索 / 目录列表 / 选择文件夹]）。
  //
  // 选中的值写 `chat.pendingDir`（'' = 连接默认目录）；首条消息时 sendMessage 带给后端，
  // `threads::ensure` 落库成这条会话的任务级目录，之后每轮以会话自己存的为准。
  //
  // 候选目录来源：当前生效目录 + 连接默认目录 + 这个连接下会话们用过的目录（去重）。
  import { chat, threads } from '$lib/stores/chat.svelte';
  import { activeConnection, cfg } from '$lib/stores/app.svelte';
  import { api } from '$lib/api/client';
  import { pushError } from '$lib/stores/errors.svelte';
  import { pathName } from '$lib/fsPath';
  import Icon from '$lib/components/Icon.svelte';
  import Empty from '$lib/components/Empty.svelte';
  import { portal } from '$lib/popover';

  let {
    /// 有会话时传**当前会话自己存的目录**；给了就不看 hero 的 pendingDir（会话目录优先）。
    currentOverride = '',
    /// 有会话时传写回函数（父组件调 `/api/threads/workdir` 改这条会话的目录）。
    /// 不传 = hero 模式：只改 pendingDir，首条消息落库时才生效。
    onpick,
    /// 会话已经发生（已有轮次）⇒ 目录锁死、只读展示，不能再改（2026-11-22 用户）。
    /// 仍显示当前目录（含义靠 title），但不弹菜单、去掉下拉箭头、不可点。
    locked = false
  }: {
    currentOverride?: string;
    onpick?: (d: string) => void | Promise<void>;
    locked?: boolean;
  } = $props();

  let open = $state(false);
  let q = $state('');
  let picking = $state(false);
  let trig = $state<HTMLButtonElement | null>(null);
  let menuEl = $state<HTMLDivElement | null>(null);
  let menuStyle = $state('');

  // 连接的默认目录（新建连接时后端自动建的专属目录，正常不会空）
  const connDir = $derived(
    ((cfg.data?.connection ?? []).find((c) => c.name === activeConnection.name)?.workdir ?? '').trim()
  );
  // 当前生效：会话自己存的（有会话）> hero 选过的 > 连接默认
  const current = $derived(currentOverride.trim() || chat.pendingDir.trim() || connDir);

  /// 这个目录当前是否不可用（被删 / 移走 —— 后端软提示报上来的）。
  /// 只覆盖连接默认目录（软提示的来源）；会话历史目录后端会在起跑前再拦一次。
  const badDir = (d: string) => cfg.workdirProblems.find((p) => p.workdir === d.trim());
  /// 当前目录的失效信息（算一次，供 chip 的 class/title/icon 共用并让 TS 收窄）。
  const currentBad = $derived(badDir(current));

  // 候选列表：生效目录第一，然后连接默认，然后会话历史目录（按列表原顺序）去重
  const dirs = $derived.by(() => {
    const seen = new Set<string>();
    const out: string[] = [];
    const push = (d?: string | null) => {
      const v = (d ?? '').trim();
      if (v && !seen.has(v)) {
        seen.add(v);
        out.push(v);
      }
    };
    push(current);
    push(connDir);
    for (const t of threads.items) push(t.workdir);
    return out;
  });

  const shown = $derived.by(() => {
    const s = q.trim().toLowerCase();
    return s ? dirs.filter((d) => d.toLowerCase().includes(s)) : dirs;
  });

  function toggle() {
    if (locked) return;
    if (!open && trig) {
      const r = trig.getBoundingClientRect();
      const w = Math.max(r.width, 280);
      const h = 320; // 估算菜单高，决定要不要翻上
      const below = window.innerHeight - r.bottom;
      menuStyle =
        below < h + 8 && r.top > below
          ? `left:${r.left}px; width:${w}px; bottom:${window.innerHeight - r.top + 6}px;`
          : `left:${r.left}px; width:${w}px; top:${r.bottom + 6}px;`;
      q = '';
    }
    open = !open;
  }

  async function pick(d: string) {
    // 目录被删 / 移走了：不让选（选了也起不了对话，后端起跑前会拦）。
    // 给一句能行动的话，引导用「选择文件夹」挑个真实存在的目录。
    const bad = badDir(d);
    if (bad) {
      pushError('ui', `${bad.reason}，请用「选择文件夹」重新挑`);
      return;
    }
    if (onpick) {
      // 有会话：直接改这条会话的目录（父组件负责写后端 + 刷新会话列表）
      await onpick(d);
    } else {
      // 选回连接默认 = 清空待选（后端回落也到这个目录，语义最干净）
      chat.pendingDir = d === connDir ? '' : d;
    }
    open = false;
  }

  // 「选择文件夹」：系统原生目录框只能 Rust 进程弹（浏览器拿不到绝对路径）
  async function pickFolder() {
    if (picking) return;
    picking = true;
    try {
      const r = await api.pickDir(current || undefined);
      if (r.path) await pick(r.path);
      else if (r.reason) pushError('ui', `调不起目录框：${r.reason}`);
    } catch (e) {
      pushError('ui', `选目录失败：${e instanceof Error ? e.message : e}`);
    } finally {
      picking = false;
      open = false;
    }
  }

  function focus(el: HTMLInputElement) {
    el.focus();
  }

  // 开着的时候：Esc / 外部滚动 / resize 都关掉（fixed 菜单不跟着滚）。
  // 菜单自己的滚动放行（跟 Dropdown 同款判断）。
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
  class="dp-chip"
  class:locked
  class:bad={!!currentBad}
  type="button"
  onclick={toggle}
  title={currentBad
    ? `⚠ 工作目录已失效：${currentBad.reason} —— 点此重新挑一个存在的目录`
    : locked
      ? current
        ? `会话目录（已开始，不可更改）：${current}`
        : '会话已开始'
      : current
        ? `${onpick ? '会话目录' : '新会话目录'}：${current}`
        : `给${onpick ? '这条会话' : '新会话'}选个目录`}
>
  <Icon name={currentBad ? 'alert' : 'folder'} size={12} />
  <span class="dp-name">{current ? pathName(current) : '选择目录'}</span>
  {#if !locked}
    <span class="dp-chev" class:up={open}><Icon name="chevron-down" size={11} /></span>
  {/if}
</button>

{#if open}
  <div class="dp-bd" use:portal onclick={() => (open = false)} role="presentation"></div>
  <div class="dp-menu pj-in-pop" use:portal bind:this={menuEl} style={menuStyle} role="listbox">
    <div class="dp-search">
      <Icon name="search" size={12} />
      <input autocapitalize="off" autocorrect="off" use:focus bind:value={q} placeholder="搜索文件夹" spellcheck="false" />
    </div>
    <div class="dp-list">
      {#each shown as d (d)}
        {@const bad = badDir(d)}
        <button
          class="dp-item"
          class:on={d === current}
          class:bad={!!bad}
          role="option"
          aria-selected={d === current}
          title={bad ? bad.reason : d}
          onclick={() => void pick(d)}
        >
          <span class="dp-ico"><Icon name={bad ? 'alert' : 'folder'} size={13} /></span>
          <span class="dp-item-text">
            <span class="dp-item-name">{pathName(d)}{d === connDir ? '（默认）' : ''}{bad ? ' · 已失效' : ''}</span>
            <span class="dp-item-path">{bad ? bad.reason : d}</span>
          </span>
          {#if d === current}<span class="dp-check"><Icon name="check" size={13} /></span>{/if}
        </button>
      {:else}
        <Empty icon="search" text="没有匹配的目录" size="sm" />
      {/each}
    </div>
    <button class="dp-act" type="button" onclick={pickFolder} disabled={picking}>
      <Icon name="folder" size={12} />
      <span>{picking ? '打开目录框…' : '选择文件夹'}</span>
    </button>
  </div>
{/if}

<style>
  /* chip：小而淡，别抢输入框的戏；悬停才浮出来。
     ⚠️ hero 的 .chat-foot 是 flex column，button 会被拉成全宽 ⇒ 自己收缩回内容宽。 */
  .dp-chip {
    display: inline-flex;
    align-items: center;
    align-self: flex-start;
    gap: 5px;
    max-width: 260px;
    /* 2026-10-22 用户：「目录选择和输入框要更像一个控件」⇒ 整枚 chip 搬进 `.c-box` 当一行，
       不再是输入框下方悬空的小字。margin-top 保持 0：上方留的白由 Composer 的
       `.c-box :global(.dp-chip)` 统一给，别两处叠加。 */
    margin-top: 0px;
    padding: 3px 8px;
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--color-text-muted);
    font-size: 12px;
    cursor: pointer;
    transition:
      background var(--transition-fast),
      color var(--transition-fast);
  }
  .dp-chip:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  /* 工作目录被删 / 移走：chip 标红，跟列表项的失效态一套口径。 */
  .dp-chip.bad {
    color: var(--color-danger);
  }
  .dp-chip.bad:hover {
    background: var(--color-hover);
    color: var(--color-danger);
  }
  /* 会话已发生 ⇒ 目录只读：去掉可点的观感（hover 不再浮出、光标不变成手型）。 */
  .dp-chip.locked {
    cursor: default;
  }
  .dp-chip.locked:hover {
    background: transparent;
    color: var(--color-text-muted);
  }
  .dp-name {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .dp-chev {
    display: inline-flex;
    transition: transform var(--transition-fast);
  }
  .dp-chev.up {
    transform: rotate(180deg);
  }

  /* 菜单：fixed 定位（hero 在滚动区里，absolute 会被裁），跟 Dropdown 一套外观 */
  .dp-bd {
    position: fixed;
    inset: 0;
    z-index: 1490;
  }
  .dp-menu {
    position: fixed;
    display: flex;
    flex-direction: column;
    max-height: 320px;
    padding: 4px;
    background: var(--color-surface-raised);
    border-radius: var(--radius-md);
    box-shadow: var(--shadow-popover);
    z-index: 1500;
  }
  .dp-search {
    display: flex;
    align-items: center;
    gap: 6px;
    margin: 2px 2px 4px;
    padding: 3px 8px;
    border-radius: 5px;
    background: var(--color-surface-sunken);
    color: var(--color-text-muted);
  }
  /* 激活高亮画在最外层（icon 也在里面）；input 自己那枚全局 focus-ring 关掉，
     不然高亮只框住文字区、icon 落在圈外（2026-10-23 用户报）。 */
  .dp-search:focus-within {
    box-shadow: var(--color-focus-ring);
  }
  .dp-search input {
    flex: 1;
    min-width: 0;
    border: none;
    background: transparent;
    color: var(--color-text);
    font-size: 12.5px;
    outline: none;
  }
  .dp-search input:focus-visible {
    box-shadow: none;
  }
  .dp-search input::placeholder {
    color: var(--color-text-muted);
  }
  .dp-list {
    flex: 1;
    overflow-y: auto;
  }
  .dp-item {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 100%;
    padding: 6px 8px;
    border: none;
    border-radius: 5px;
    background: transparent;
    color: var(--color-text-secondary);
    cursor: pointer;
    text-align: left;
    transition:
      background var(--transition-fast),
      color var(--transition-fast);
  }
  .dp-item:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .dp-item.on {
    background: var(--color-primary-soft);
    color: var(--color-text);
  }
  /* 失效目录（被删 / 移走）：整项标红，名字/路径都换成原因，一眼看出不能用。 */
  .dp-item.bad,
  .dp-item.bad:hover {
    color: var(--color-danger);
  }
  .dp-item.bad .dp-ico {
    color: var(--color-danger);
  }
  .dp-item.bad .dp-check {
    color: var(--color-danger);
  }
  .dp-ico {
    display: inline-flex;
    flex: 0 0 auto;
    color: var(--color-text-muted);
  }
  .dp-item-text {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 1px;
  }
  .dp-item-name {
    font-size: 12.5px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .dp-item-path {
    font-size: 11px;
    color: var(--color-text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .dp-check {
    display: inline-flex;
    flex: 0 0 auto;
    color: var(--color-success);
  }
    /* 底部「选择文件夹」操作：跟列表项一套外观，上面一条分隔线 */
  .dp-act {
    display: flex;
    align-items: center;
    gap: 8px;
    margin-top: 4px;
    padding: 7px 10px;
    border: none;
    border-top: 1px solid var(--color-border-weak);
    border-radius: 0 0 5px 5px;
    background: transparent;
    color: var(--color-text-secondary);
    font-size: 12.5px;
    cursor: pointer;
    transition:
      background var(--transition-fast),
      color var(--transition-fast);
  }
  .dp-act:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .dp-act:disabled {
    opacity: 0.55;
    cursor: default;
  }
</style>
