<script lang="ts">
  // 自制时间选择器：一个按钮 + 展开的两列（时 / 分），点选即生效。
  //
  // ⚠️ **不用 `<input type="time">`**：WKWebView 里那个原生控件样式完全不受控，
  //    跟这套界面不是一套观感（2026-10-22 用户要求「不要用系统自带的」）。
  // ⚠️ **也不用 `<select>`**：展开的列表由系统渲染，同样是另一套。
  //
  // 值恒为 `"HH:MM"`；`clearable` 时允许空串（= 没设时间，比如「不提醒」）。
  // 传进来不合法（乱码）按「没设」处理，不会把坏值写回去。
  //
  // 定位用 `position: fixed` + 按钮的 `getBoundingClientRect()`：外层弹窗的 `.body`
  // 是 `overflow-y: auto`，`absolute` 会被裁掉（时间行在底部，往下展开必然出界）。
  import { tick } from 'svelte';
  import Icon from '$lib/components/Icon.svelte';
  import { portal } from '$lib/popover';

  let {
    value,
    clearable = false,
    onchange
  }: { value: string; clearable?: boolean; onchange: (v: string) => void } = $props();

  const COL_H = 188; // 两列可视高度
  const FOOT_H = 27; // 「清除」那一行
  const POP_W = 108;

  const HOURS = Array.from({ length: 24 }, (_, i) => pad(i));
  const MINUTES = Array.from({ length: 60 }, (_, i) => pad(i));
  const DEFAULT = { h: '09', m: '00' };

  function pad(n: number): string {
    return String(n).padStart(2, '0');
  }

  /// 当前值；`null` = 没设（`"9:5"` 这种也当没设，别把它画成一个假时间）。
  const norm = $derived.by(() => {
    const m = /^(\d{1,2}):(\d{1,2})$/.exec((value ?? '').trim());
    if (!m) return null;
    return { h: pad(Math.min(23, Number(m[1]))), m: pad(Math.min(59, Number(m[2]))) };
  });

  const showClear = $derived(clearable && norm !== null);

  let open = $state(false);
  let root = $state<HTMLDivElement | null>(null);
  let btn = $state<HTMLButtonElement | null>(null);
  let colH = $state<HTMLDivElement | null>(null);
  let colM = $state<HTMLDivElement | null>(null);
  let pos = $state({ top: 0, left: 0 });
  let pop = $state<HTMLDivElement | null>(null);

  /// 贴着按钮展开：下面放不下就翻到上面，右边放不下就往左收。
  function place() {
    const r = btn?.getBoundingClientRect();
    if (!r) return;
    const h = COL_H + 8 + (showClear ? FOOT_H : 0);
    const below = r.bottom + 6 + h <= window.innerHeight - 8;
    pos = {
      top: below ? r.bottom + 6 : Math.max(8, r.top - h - 6),
      left: Math.max(8, Math.min(r.left, window.innerWidth - POP_W - 8))
    };
  }

  function toggle() {
    open = !open;
    if (open) place();
  }

  // 打开时把选中的两项滚到列中间（分钟有 60 项，不滚就得自己翻）。
  // ⚠️ **别用 `scrollIntoView`**：它会把**所有**可滚祖先（弹窗 `.body`、甚至 window）
  //    一起滚，那些祖先的 scroll 事件会顺着下面的监听把面板关掉 —— 表现是「点开一闪就没」。
  //    只动这一列的 `scrollTop`，一个祖先都不碰。
  $effect(() => {
    if (!open) return;
    void tick().then(() => {
      for (const col of [colH, colM]) {
        const on = col?.querySelector<HTMLElement>('.on');
        if (!col || !on) continue;
        col.scrollTop = on.offsetTop - (col.clientHeight - on.offsetHeight) / 2;
      }
    });
  });

  // 点外面关、Esc 关；**滚动不关**，只重新贴回按钮身上。
  // ⚠️ 别在滚动时关闭：`capture=true` 的 window scroll 监听连**列表自己**的滚动都会收到，
  //    一滚就关等于「滚不到想要的分钟」（2026-10-22 用户报的，跟 `Dropdown` 是同一个坑）。
  //    外层容器滚动时按钮会动，重新 `place()` 比关掉更省事 —— 面板跟着按钮走。
  // ⚠️ Esc 走**捕获**阶段 + `stopPropagation`：外层弹窗也在 document 上听 Esc，
  //    不然关时间面板会顺手把整个弹窗一起关掉。
  $effect(() => {
    if (!open) return;
    // ⚠️ `e.target` 不一定是 Node（`resize` 的目标是 `window`）—— 直接 `contains` 会抛
    //    `Failed to execute 'contains' on 'Node'`，被全局错误浮层抓出来（2026-10-22 实测踩到）。
    // ⚠️ 面板挂到 body 之后，它**不再是** `root` 的后代 ⇒ 点面板会被当成「点外面」。
    //    两个都判：trigger 那坨 + 面板自己。
    const outside = (t: EventTarget | null) =>
      !(t instanceof Node) || (!root?.contains(t) && !pop?.contains(t));
    const onDown = (e: PointerEvent) => {
      if (outside(e.target)) open = false;
    };
    const onEsc = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return;
      e.stopPropagation();
      open = false;
    };
    const onScroll = (e: Event) => {
      // 面板自己滚（时 / 分两列）⇒ 放行；外面滚 ⇒ 重新贴回按钮
      if (!outside(e.target)) return;
      place();
    };
    document.addEventListener('pointerdown', onDown);
    document.addEventListener('keydown', onEsc, true);
    window.addEventListener('scroll', onScroll, true);
    window.addEventListener('resize', onScroll);
    return () => {
      document.removeEventListener('pointerdown', onDown);
      document.removeEventListener('keydown', onEsc, true);
      window.removeEventListener('scroll', onScroll, true);
      window.removeEventListener('resize', onScroll);
    };
  });

  function pick(h?: string, m?: string) {
    const cur = norm ?? DEFAULT;
    onchange(`${h ?? cur.h}:${m ?? cur.m}`);
    // 选了分钟 = 这一次调完了，收起来；只改了小时就先开着，接着选分。
    if (m) open = false;
  }

  function clear() {
    onchange('');
    open = false;
  }
</script>

<div class="tp" bind:this={root}>
  <button
    type="button"
    class="tp-btn"
    class:open
    class:empty={!norm}
    bind:this={btn}
    aria-expanded={open}
    onclick={toggle}
  >
    <Icon name="clock" size={13} />
    <span class="tp-val">{norm ? `${norm.h}:${norm.m}` : '--:--'}</span>
    <Icon name="chevron-down" size={12} />
  </button>

  {#if open}
    <div class="tp-pop pj-in-pop" use:portal bind:this={pop} style="top:{pos.top}px;left:{pos.left}px">
      <div class="tp-cols">
        <div class="tp-col" bind:this={colH} role="group" aria-label="小时">
          {#each HOURS as h (h)}
            <button type="button" class="tp-item" class:on={h === norm?.h} onclick={() => pick(h)}>
              {h}
            </button>
          {/each}
        </div>
        <div class="tp-sep"></div>
        <div class="tp-col" bind:this={colM} role="group" aria-label="分钟">
          {#each MINUTES as m (m)}
            <button
              type="button"
              class="tp-item"
              class:on={m === norm?.m}
              onclick={() => pick(undefined, m)}
            >
              {m}
            </button>
          {/each}
        </div>
      </div>
      {#if showClear}
        <button type="button" class="tp-clear" onclick={clear}>清除</button>
      {/if}
    </div>
  {/if}
</div>

<style>
  .tp {
    /* 跟同一行里的兄弟控件齐高：行高由最高的那个决定（弹窗里是输入框 32，
       机器人面板里是下拉 36），这里跟着撑满，两边都不用写死。 */
    display: flex;
    align-self: stretch;
    position: relative;
  }
  .tp-btn {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    height: 100%;
    min-height: 32px;
    padding: 0 9px;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-md);
    background: var(--color-surface-sunken);
    color: var(--color-text);
    font-size: 12.5px;
    font-family: inherit;
    font-variant-numeric: tabular-nums;
    cursor: pointer;
    transition: border-color var(--transition-fast);
  }
  .tp-btn:hover,
  .tp-btn.open {
    border-color: var(--color-primary);
  }
  .tp-btn.empty {
    color: var(--color-text-muted);
  }
  .tp-val {
    min-width: 34px;
    text-align: center;
  }

  .tp-pop {
    position: fixed;
    z-index: 1500; /* 高于弹窗遮罩（1100），不然被压在底下 */
    display: flex;
    flex-direction: column;
    padding: 4px;
    border-radius: 8px;
    background: var(--color-surface);
    box-shadow: var(--shadow-popover);
  }
  .tp-cols {
    display: flex;
    height: 188px;
  }
  .tp-col {
    position: relative; /* 让 `.tp-item` 的 offsetTop 相对本列算（滚到选中项要用） */
    width: 46px;
    overflow-y: auto;
    overscroll-behavior: contain;
  }
  .tp-item {
    display: block;
    width: 100%;
    height: 26px;
    border: none;
    border-radius: 5px;
    background: transparent;
    color: var(--color-text-muted);
    font-size: 12px;
    font-family: inherit;
    font-variant-numeric: tabular-nums;
    cursor: pointer;
    transition:
      background var(--transition-fast),
      color var(--transition-fast);
  }
  .tp-item:hover {
    background: var(--color-surface-sunken);
    color: var(--color-text);
  }
  .tp-item.on {
    background: var(--color-primary);
    color: var(--color-on-primary);
    font-weight: 600;
  }
  .tp-sep {
    width: 1px;
    margin: 0 3px;
    background: var(--color-border-weak);
  }
  .tp-clear {
    height: 27px;
    border: none;
    border-top: 1px solid var(--color-border-weak);
    border-radius: 0 0 5px 5px;
    background: transparent;
    color: var(--color-text-muted);
    font-size: 11.5px;
    font-family: inherit;
    cursor: pointer;
    transition:
      background var(--transition-fast),
      color var(--transition-fast);
  }
  .tp-clear:hover {
    background: var(--color-surface-sunken);
    color: var(--color-text);
  }
</style>
