<script lang="ts">
  // 统一自建下拉 —— 原生 <select> 的替代品（设置弹窗等处共用）。
  //   trigger 镜像 `.fld input` 的 30px 外观；菜单 fixed 定位，不受弹窗 overflow 裁切；
  //   已存值不在选项里（列表还没拉到 / 被删了）⇒ 原样显示值，别装没选。
  import Icon, { type Name } from '$lib/components/Icon.svelte';
  import Empty from '$lib/components/Empty.svelte';
  import { portal } from '$lib/popover';

  export interface DdOption {
    value: string;
    label: string;
    /** 右侧弱化小字（放 ID 这类次要信息） */
    hint?: string;
    /** 「已配置」类状态徽标：选项行和 trigger 上都显示绿色勾（选中勾是普通色） */
    marked?: boolean;
    /** 在这一项**上面**画一条分隔线：用来分「同一组语义」的选项（如快照口径 / 仓库口径） */
    sep?: boolean;
  }

  let {
    value,
    options,
    placeholder = '选择…',
    emptyText = '没有可选项',
    emptyIcon = 'inbox',
    disabled = false,
    compact = false,
    invalid = false,
    class: klass = '',
    onpick,
  }: {
    value: string;
    options: DdOption[];
    placeholder?: string;
    emptyText?: string;
    emptyIcon?: Name;
    disabled?: boolean;
    /** 紧凑尺寸：给面板工具栏这种 11.5px 的文字行用，设置弹窗里仍用默认大小 */
    compact?: boolean;
    /** 校验没过：只把边框染红，不额外挂文字 —— 提示由调用方在操作的那一刻给 */
    invalid?: boolean;
    class?: string;
    onpick?: (v: string) => void;
  } = $props();

  let open = $state(false);
  let trig = $state<HTMLButtonElement | null>(null);
  let menuEl = $state<HTMLDivElement | null>(null);
  // ⚠️ 初始值必须**不可见**：`toggle()` 里如果 `trig` 还没拿到，位置算不出来，
  //    空串会让 `position:fixed` 的元素退回「静态位置」，菜单飘到页面别处
  //    （2026-10-28 用户报「选项位置不对」—— 那时菜单宽 160 = 内容宽，说明 width 也没生效）。
  let menuStyle = $state('left:0px; top:0px; visibility:hidden;');

  const current = $derived(options.find((o) => o.value === value));

  /** 算菜单位置（fixed ⇒ 相对视口）。算不出来就把菜单藏起来，绝不留在静态位置。 */
  function place() {
    if (!trig) {
      menuStyle = 'left:0px; top:0px; visibility:hidden;';
      return;
    }
    const r = trig.getBoundingClientRect();
    const rowH = compact ? 24 : 32;
    const seps = options.reduce((n, o) => n + (o.sep ? 9 : 0), 0);
    const h = Math.min(240, Math.max(60, options.length * rowH + seps + 8));
    const below = window.innerHeight - r.bottom;
    // 宽度：正常就是 trigger 的宽；trigger 还没布局完（0）时给个下限，
    // 不然菜单会缩成内容宽、看着像另一个控件（2026-10-28 踩到）。
    const w = Math.max(r.width, compact ? 136 : 160);
    // 下方摆不下且上方更宽 ⇒ 翻上（跟连接配置弹窗的下拉同款算法）
    menuStyle =
      below < h + 8 && r.top > below
        ? `left:${r.left}px; width:${w}px; bottom:${window.innerHeight - r.top + 4}px; visibility:visible;`
        : `left:${r.left}px; width:${w}px; top:${r.bottom + 4}px; visibility:visible;`;
  }

  function toggle() {
    if (disabled) return;
    if (open) {
      open = false;
      return;
    }
    if (!trig) return; // 没有 trigger 就不开 —— 开了也是个飘着的空壳
    place();
    open = true;
  }

  // 打开之后再算一次：`toggle()` 那一刻 DOM 可能刚变（`{#if}` 里刚挂载的实例），
  // rect 还是旧的/零值。等渲染完再 place 一遍，位置才稳。
  $effect(() => {
    if (open) place();
  });

  function pick(v: string) {
    open = false;
    onpick?.(v);
  }

  // 开着的时候：Esc / **外部**滚动 / resize 都关掉（fixed 菜单不跟着滚，留着会漂在半空）。
  // ⚠️ 菜单**自己**的滚动不能关（2026-10-22 用户报「提供方下拉一滚就消失，看不到下面的选项」）：
  //    `capture=true` 的 window scroll 监听连 `.dd-menu` 自己的 scroll 也会收到，
  //    得判 `e.target` 是不是菜单内部的元素 —— 是就放行。
  $effect(() => {
    if (!open) return;
    const close = () => (open = false);
    const onScroll = (e: Event) => {
      const t = e.target as Node | null;
      if (t && menuEl && menuEl.contains(t)) return; // 菜单自己滚 ⇒ 放行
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

<button bind:this={trig} class="dd {klass}" class:cmp={compact} class:invalid type="button" {disabled} data-invalid={invalid} onclick={toggle}>
  <span class="dd-label" class:ph={!current && !value}>{current?.label ?? (value || placeholder)}</span>
  {#if current?.marked}<span class="dd-mark"><Icon name="check" size={13} /></span>{/if}
  <span class="dd-chev" class:up={open}><Icon name="chevron-down" size={12} /></span>
</button>

{#if open}
  <!-- 点外部关闭。⚠️ 必须 preventDefault：万一组件被包在 `<label>` 里，这层全屏 div
       的点击默认会被转发给 label 的 labelable 后代（trigger 按钮）⇒ 关了又开，
       看着像应用卡死（2026-10-24 用户报定时任务弹窗）。 -->
  <div class="dd-bd" data-pj-popover use:portal onclick={(e) => { e.preventDefault(); open = false; }} role="presentation"></div>
  <div class="dd-menu pj-in-pop" class:cmp={compact} data-pj-popover use:portal bind:this={menuEl} style={menuStyle} role="listbox">
    {#if options.length === 0}
      <Empty icon={emptyIcon} text={emptyText} size="sm" />
    {:else}
      {#each options as o (o.value)}
        {#if o.sep}<div class="dd-sep" role="separator"></div>{/if}
        <button
          class="dd-opt"
          class:on={o.value === value}
          role="option"
          aria-selected={o.value === value}
          onclick={() => pick(o.value)}
        >
          <span class="dd-opt-label">{o.label}</span>
          {#if o.hint}<span class="dd-opt-hint">{o.hint}</span>{/if}
          {#if o.marked}
            <span class="dd-mark"><Icon name="check" size={13} /></span>
          {:else if o.value === value}
            <Icon name="check" size={13} />
          {/if}
        </button>
      {/each}
    {/if}
  </div>
{/if}

<style>
  /* trigger：镜像 .fld input（30px / border-weak / surface-sunken / focus 变主色） */
  .dd {
    display: flex;
    align-items: center;
    gap: 6px;
    width: 100%;
    height: 36px;
    padding: 0 10px;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-md);
    background: var(--color-surface-sunken);
    color: var(--color-text);
    font-size: 12.5px;
    text-align: left;
    cursor: pointer;
    outline: none;
    transition: border-color var(--transition-fast);
  }
  .dd:focus,
  .dd:focus-visible {
    border-color: var(--color-primary);
  }
  .dd:disabled {
    opacity: 0.55;
    cursor: default;
  }
  /* 校验没过：只染边框。放在 `:focus` 之后，聚焦时也不被主色盖掉。 */
  .dd.invalid,
  .dd.invalid:focus,
  .dd.invalid:focus-visible {
    border-color: var(--color-danger);
  }
  /* class="grow"：弹性行里等宽伸展（父组件的 scoped 样式够不着这里，自己认） */
  .dd.grow {
    flex: 1;
    min-width: 0;
  }
  .dd-label {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .dd-label.ph {
    color: var(--color-text-muted);
  }
  .dd-chev {
    display: inline-flex;
    color: var(--color-text-muted);
    transition: transform var(--transition-fast);
  }
  .dd-chev.up {
    transform: rotate(180deg);
  }
  .dd-mark {
    display: inline-flex;
    flex: 0 0 auto;
    color: var(--color-success);
  }

  /* 菜单：fixed 定位，样式跟连接配置弹窗的下拉一套 */
  .dd-bd {
    position: fixed;
    inset: 0;
    z-index: 1490;
  }
  .dd-menu {
    position: fixed;
    max-height: 240px;
    overflow-y: auto;
    padding: 4px;
    background: var(--color-surface-raised);
    border-radius: var(--radius-md);
    box-shadow: var(--shadow-popover);
    z-index: 1500;
  }
  /* 紧凑尺寸：给面板工具栏那种 11.5px 的行用（设置弹窗里仍走默认大小） */
  .dd.cmp {
    gap: 4px;
    height: 24px;
    padding: 0 6px;
    font-size: 11.5px;
  }
  .dd-menu.cmp {
    padding: 3px;
  }
  .dd-menu.cmp .dd-opt {
    gap: 6px;
    padding: 4px 8px;
    font-size: 11.5px;
  }
  .dd-menu.cmp .dd-opt-hint {
    font-size: 10.5px;
  }
  /* 分组线：两端留一点空，别顶到菜单边 */
  .dd-sep {
    height: 1px;
    margin: 4px 6px;
    background: var(--color-border-weak);
  }
    .dd-opt {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 100%;
    padding: 7px 10px;
    border: none;
    border-radius: 5px;
    background: transparent;
    color: var(--color-text-secondary);
    font-size: 12.5px;
    cursor: pointer;
    text-align: left;
    transition:
      background var(--transition-fast),
      color var(--transition-fast);
  }
  .dd-opt:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .dd-opt.on {
    background: var(--color-primary-soft);
    color: var(--color-text);
  }
  .dd-opt-label {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .dd-opt-hint {
    flex-shrink: 0;
    max-width: 45%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 11px;
    color: var(--color-text-muted);
  }
</style>
