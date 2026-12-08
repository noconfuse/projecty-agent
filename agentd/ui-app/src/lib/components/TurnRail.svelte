<script lang="ts">
  // 中栏右侧的「轮次节奏点」（2026-10-23 用户）：一轮一根短横线，hover 出浮层看这一轮
  // 大概讲什么，点击滚到那一轮。
  //
  // 只画节奏、不管滚动：滚动容器只有调用方知道（普通会话是 `.chat-scroll`，群时间线是
  // `.tl`），点哪根由 `onjump(id)` 交回调用方去滚 —— 这里不碰 DOM 结构。
  //
  // ⚠️ 滚动条贴中栏最右缘（`.chat-scroll` 铺满、限宽在子元素上）⇒ 这里固定在中栏右缘
  //    内侧 13px，且整条不跟内容一起滚。

  let {
    items,
    onjump
  }: {
    /// `id` = 调用方 DOM 上标的锚点（`data-turn-id` / `data-run-id` 的值）
    items: { id: string; label: string; sub?: string; tone?: string }[];
    onjump: (id: string) => void;
  } = $props();

  const POP_W = 260;
  /// 浮层高度按「3 行标签 + 1 行副标题」估，只用于贴边收进视口（真高由 CSS 决定）
  const POP_H = 108;

  let hover = $state<{ it: (typeof items)[number]; x: number; y: number } | null>(null);

  function show(e: MouseEvent, it: (typeof items)[number]) {
    const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
    const y = Math.max(8, Math.min(r.top + r.height / 2 - POP_H / 2, window.innerHeight - POP_H - 8));
    hover = { it, x: Math.max(8, r.left - POP_W - 10), y };
  }
</script>

{#if items.length > 1}
  <div class="rail" aria-label="轮次导航">
    <div class="ticks">
      {#each items as it (it.id)}
        <button
          class="tick"
          class:bad={it.tone === 'bad'}
          class:run={it.tone === 'run'}
          class:muted={it.tone === 'muted'}
          type="button"
          aria-label={it.label || '跳到这一轮'}
          onmouseenter={(e) => show(e, it)}
          onmouseleave={() => (hover = null)}
          onclick={() => {
            hover = null;
            onjump(it.id);
          }}
        ></button>
      {/each}
    </div>
  </div>
  {#if hover}
    <div class="pop" style="left:{hover.x}px; top:{hover.y}px; width:{POP_W}px" role="tooltip">
      <div class="pop-label">{hover.it.label}</div>
      {#if hover.it.sub}
        <div class="pop-sub">{hover.it.sub}</div>
      {/if}
    </div>
  {/if}
{/if}

<style>
  .rail {
    position: absolute;
    top: 10px;
    bottom: 10px;
    right: 12px;
    z-index: 4;
    display: flex;
    align-items: center;
    pointer-events: none;
  }
  .ticks {
    display: flex;
    flex-direction: column;
    align-items: flex-end;
    gap: 1px;
    max-height: 100%;
    overflow-y: auto;
    padding: 2px 0;
    pointer-events: auto;
    scrollbar-width: none;
  }
  .ticks::-webkit-scrollbar {
    display: none;
  }

  .tick {
    position: relative;
    flex: 0 0 auto;
    width: 16px;
    height: 7px;
    padding: 0;
    border: none;
    background: transparent;
    cursor: pointer;
  }
  .tick::after {
    content: '';
    position: absolute;
    top: 3px;
    right: 0;
    width: 8px;
    height: 2px;
    border-radius: 1px;
    background: var(--color-border);
    transition:
      width var(--transition-fast),
      background var(--transition-fast);
  }
  .tick:hover::after {
    width: 13px;
    background: var(--color-text-secondary);
  }
  .tick.run::after {
    background: var(--color-primary);
  }
  .tick.bad::after {
    background: var(--color-danger);
  }
  .tick.muted::after {
    background: var(--color-border-weak);
  }

  .pop {
    position: fixed;
    z-index: 70;
    padding: 8px 10px;
    border-radius: var(--radius-md, 8px);
    background: var(--color-surface-raised);
    /* ⚠️ 描边只用 shadow 里那圈 1px（`--shadow-popover` 自带）——
       再写 border 就叠成 2px 厚边框（2026-10-25 用户截图）。 */
    box-shadow: var(--shadow-popover, 0 8px 24px rgba(0, 0, 0, 0.18));
    pointer-events: none;
  }
  .pop-label {
    display: -webkit-box;
    -webkit-line-clamp: 3;
    line-clamp: 3;
    -webkit-box-orient: vertical;
    overflow: hidden;
    font-size: 12px;
    line-height: 1.5;
    color: var(--color-text);
    word-break: break-word;
  }
  .pop-sub {
    margin-top: 4px;
    font-size: 10.5px;
    color: var(--color-text-muted);
  }
</style>
