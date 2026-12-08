<script lang="ts">
  // chip 悬停预览：**输入框和对话气泡共用这一份**。
  //
  // 2026-10-27 用户报「对话里的 chip hover 只有文件名，输入框里能看到选的正文」——
  // 根因是两边各画了一套：气泡那边只拿到 `kind/label/rel`，退回了通用文件预览
  // （pptx 是二进制，拉不出正文 ⇒ 只剩标题）。现在记录里保存整枚 chip，两处画同一份。
  //
  // 版式跟 `AttachPreview` 同一套（240px、fixed、描边靠 shadow-popover）。没有
  // 「文件正文」可拉的几类（页面元素 / 控制台 / 终端 / 文档片段 / 对话引用）各自画内容，
  // 其余（文件 / 图片 / 任务 / 技能…）交给 `AttachPreview`。
  import AttachPreview from '$lib/components/AttachPreview.svelte';
  import { docWhere } from '$lib/chips.svelte';
  import { chipIcon, elStyleRows, iconSvg, pvMeta, type ChipLike } from '$lib/chip-view';

  let {
    x,
    y,
    workdir,
    chip,
    below = false
  }: {
    x: number;
    y: number;
    workdir: string;
    chip: ChipLike;
    /// chip 上面放不下（贴着聊天区顶部）⇒ 翻到它的**下方**。坐标 `y` 由调用方给（上沿 / 下沿）。
    below?: boolean;
  } = $props();
</script>

{#if chip.kind === 'el' && chip.el}
  {@const e = chip.el}
  <div class="chip-pv" class:below style="left:{x}px; top:{y}px" role="tooltip">
    <div class="chip-pv-head">
      <span class="chip-pv-ic el">{@html iconSvg('pointer')}</span>
      <span class="chip-pv-title mono">{e.short_selector || e.selector || chip.label}</span>
    </div>
    {#if e.rect}
      <div class="chip-pv-meta">{e.rect.w}×{e.rect.h}{e.title ? ` · ${e.title}` : ''}</div>
    {/if}
    {#if e.text}
      <div class="chip-pv-text">{e.text}</div>
    {/if}
    {#if elStyleRows(e).length}
      <div class="chip-pv-rows">
        {#each elStyleRows(e) as [k, v] (k)}
          <span class="chip-pv-kv"><b>{k}</b><span>{v}</span></span>
        {/each}
      </div>
    {/if}
  </div>
{:else if chip.kind === 'console'}
  {@const logs = chip.logs ?? []}
  <div class="chip-pv" class:below style="left:{x}px; top:{y}px" role="tooltip">
    <div class="chip-pv-head">
      <span class="chip-pv-ic console">{@html iconSvg('alert')}</span>
      <span class="chip-pv-title">{chip.label}</span>
    </div>
    {#if logs.length}
      <div class="chip-pv-rows">
        {#each logs.slice(0, 3) as e, i (i)}
          <span class="chip-pv-kv"><b>{e.count && e.count > 1 ? `×${e.count}` : i + 1}</b><span>{e.text}</span></span>
        {/each}
        {#if logs.length > 3}
          <span class="chip-pv-kv"><b></b><span>…</span></span>
        {/if}
      </div>
    {/if}
  </div>
{:else if chip.kind === 'term' || chip.kind === 'quote' || chip.kind === 'wiki'}
  {@const body = (chip.text ?? '').split('\n').slice(0, 6).join('\n')}
  <div class="chip-pv" class:below style="left:{x}px; top:{y}px" role="tooltip">
    <div class="chip-pv-head">
      <span class="chip-pv-ic" class:term={chip.kind === 'term'} class:quote={chip.kind === 'quote' || chip.kind === 'wiki'}>{@html iconSvg(chipIcon(chip))}</span>
      <span class="chip-pv-title">{chip.label}</span>
    </div>
    {#if body}
      <div class="chip-pv-code">{body}</div>
    {/if}
  </div>
{:else if chip.kind === 'doc'}
  {@const snippet = (chip.text ?? '').split('\n').slice(0, 6).join('\n')}
  <div class="chip-pv" class:below style="left:{x}px; top:{y}px" role="tooltip">
    <div class="chip-pv-head">
      <span class="chip-pv-ic">{@html iconSvg(chipIcon(chip))}</span>
      <span class="chip-pv-title mono">{docWhere(chip)}</span>
    </div>
    {#if snippet}
      <div class="chip-pv-code">{snippet}</div>
    {/if}
  </div>
{:else}
  <AttachPreview
    {x}
    {y}
    {workdir}
    {below}
    rel={chip.rel ?? ''}
    label={chip.label}
    meta={pvMeta(chip)}
    iconHtml={iconSvg(chipIcon(chip))}
  />
{/if}

<style>
  /* 跟 `AttachPreview` 同一套版式（240px、fixed、描边靠 shadow-popover），
     内容换成选择器 / 尺寸 / 文本 / 关键样式（控制台则是报错条目）——
     这几类没有「文件正文」可拉。 */
  .chip-pv {
    position: fixed;
    z-index: 100;
    transform: translateY(-100%);
    margin-top: -4px;
    width: 240px;
    box-sizing: border-box;
    padding: 7px 8px;
    background: var(--color-surface-raised);
    border-radius: var(--radius-md);
    box-shadow: var(--shadow-popover);
    pointer-events: none;
  }
  .chip-pv.below {
    transform: none;
    margin-top: 4px;
  }
  .chip-pv-head {
    display: flex;
    align-items: flex-start;
    gap: 6px;
  }
  .chip-pv-ic {
    flex: 0 0 auto;
    display: inline-flex;
    margin-top: 2px;
  }
  .chip-pv-ic.el {
    color: var(--color-primary);
  }
  .chip-pv-ic.console {
    color: var(--color-danger);
  }
  .chip-pv-ic.term {
    color: #14b8a6;
  }
  /* 对话引用：石墨灰 —— 引用的是「说过的原话」，不抢状态色 */
  .chip-pv-ic.quote {
    color: #64748b;
  }
  .chip-pv-ic :global(svg) {
    width: 12px;
    height: 12px;
  }
  .chip-pv-title {
    flex: 1;
    min-width: 0;
    font-size: 11.5px;
    line-height: 1.4;
    color: var(--color-text);
    word-break: break-all;
    display: -webkit-box;
    -webkit-line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
  }
  .chip-pv-title.mono {
    font-family: var(--font-mono);
    font-size: 10.5px;
  }
  .chip-pv-meta {
    margin-top: 2px;
    font-size: 10.5px;
    line-height: 1.4;
    color: var(--color-text-muted);
    overflow: hidden;
    white-space: nowrap;
    text-overflow: ellipsis;
  }
  .chip-pv-text {
    margin-top: 6px;
    padding-top: 6px;
    border-top: 1px solid var(--color-border-weak);
    font-size: 10.5px;
    line-height: 1.45;
    color: var(--color-text-secondary);
    display: -webkit-box;
    -webkit-line-clamp: 3;
    -webkit-box-orient: vertical;
    overflow: hidden;
  }
  .chip-pv-rows {
    margin-top: 6px;
    padding-top: 6px;
    border-top: 1px solid var(--color-border-weak);
    display: flex;
    flex-direction: column;
    gap: 1px;
    font-family: var(--font-mono);
    font-size: 10px;
    line-height: 1.5;
    color: var(--color-text-secondary);
  }
  .chip-pv-kv {
    display: flex;
    gap: 6px;
    min-width: 0;
  }
  .chip-pv-kv b {
    flex: 0 0 auto;
    font-weight: 400;
    color: var(--color-text-muted);
  }
  .chip-pv-kv span {
    min-width: 0;
    overflow: hidden;
    white-space: nowrap;
    text-overflow: ellipsis;
  }
  /* 终端输出 / 文档片段预览：保留换行/缩进（栈帧对齐信息就在空白里），只露前 6 行 */
  .chip-pv-code {
    margin-top: 6px;
    padding-top: 6px;
    border-top: 1px solid var(--color-border-weak);
    max-height: 78px;
    overflow: hidden;
    font-family: var(--font-mono);
    font-size: 10px;
    line-height: 1.45;
    color: var(--color-text-secondary);
    white-space: pre;
  }
</style>
