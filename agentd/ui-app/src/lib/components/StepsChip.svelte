<script lang="ts">
  // 中栏右上角那枚悬浮「会话信息」chip —— 两样随时要抬头看的会话级坐标：
  //   ① 上下文摘要（`Thread.compaction`，模型实际读的那份真源，会话级、不随某轮消失）；
  //   ② 这一轮自己报的步骤清单（`RunRecord.steps`，工具 `set_steps` 边跑边写）。
  //
  // 为什么飘在角上、不排在对话流里：它们回答的是「上下文压到哪了 / 这件大事走到第几环」，
  // 摊在流里就得跟着几百行输出滚走，而用户问的从来不是「第 30 行有没有清单」。
  //
  // ⚠️ 摘要读**会话级**那份（`context_summary`，真源），不读轮级的 `compressed_summary`：
  //    后者随轮走 —— 撤回「产生压缩的那一轮」它就跟着没了，用户会以为压缩没做了。
  //    会话级那份撤回后还在（除非摘要点那批轮真被撤），chip 就一直显示。
  //
  // ⚠️ 步骤是**模型自己报的进度**，不是待办系统，也没人验证标了 `done` 的那步真做完了 ——
  //    所以只报进度（`N/M`），不报成败：失败、被停都还是那一轮自己的 `status` / `detail` 在说。
  //    chip 上只留 `N/M`，不写「停在第 X 步」（2026-11-24 用户：chip 上不需要展示这个）。
  //
  // 展开形态（2026-11-24 用户：「chip 自然展开、chip 扩展」）：chip **自己**就是容器 ——
  // 收起是一颗胶囊，点开后胶囊头变成面板顶栏、内容从它里面连着撑出来，同一个盒子连续
  // 变形（圆角由胶囊变方、宽由内容变固定、内容 slide 展开），不是「胶囊 + 另叠一张卡片」。
  //
  // ⚠️ 宽度为什么在 JS 里量：`width: max-content ⇄ 340px` 浏览器**不做插值**，过渡是失效的
  //    —— 之前那版就是「啪」一下突然放大（用户 2026-11-24 报「不是丝滑展开」）。所以收起态
  //    量出胶囊的自然像素宽，过渡在两个 px 值之间做，才是真空的连续撑开。
  import { STEPS_LABEL } from '$lib/timeline';
  import type { RunStep } from '$lib/api/types';
  import type { SessionSummary } from '$lib/api/types';
  import { slide } from 'svelte/transition';
  import Icon from './Icon.svelte';

  let {
    steps,
    summary = null
  }: {
    steps: RunStep[];
    summary?: SessionSummary | null;
  } = $props();

  // 默认收起（和执行流里那些过程行同一条规矩：不自动展开）。展开状态留在组件里 ——
  // 轮询每秒都在重画这一步，用户点开看的东西不能被下一拍合回去。
  let open = $state(false);
  const done = $derived(steps.filter((s) => s.status === 'done').length);
  const hasSteps = $derived(steps.length > 0);
  const hasSummary = $derived(Boolean(summary));
  const visible = $derived(hasSteps || hasSummary);
  // chip 上的标题按「里面有什么」说，不写死「步骤」——只有摘要时写「步骤」是骗人。
  const chipLabel = $derived(hasSummary ? '会话信息' : STEPS_LABEL);

  // 收起态胶囊的**自然像素宽**：`max-content` 没法跟 `340px` 插值，量出来才能过渡。
  // 只在收起态量（展开时 chip 被拉满 340，量到的不是自然宽）；文字变了要重量
  // （`N/M` 多一位、标题切换都会改宽）。
  let chipEl = $state<HTMLButtonElement | null>(null);
  let chipW = $state(0);
  $effect(() => {
    // 显式依赖文字内容，否则文字变了不重量、胶囊会窄一条。
    void `${chipLabel}|${hasSteps ? `${done}/${steps.length}` : ''}`;
    if (open || !chipEl) return;
    const w = chipEl.getBoundingClientRect().width;
    if (w > 0) chipW = Math.round(w);
  });
  // 展开态宽度。改这里要同步改 CSS 里 `.sf-inner` 的固定宽（= 这个值 − 2px 边框）。
  const OPEN_W = 340;
  // 量到之前先退回 `max-content`（首帧就是这样画的，量到后是同一个值，不会闪）。
  const shellWidth = $derived(open ? `${OPEN_W}px` : chipW > 0 ? `${chipW + 2}px` : 'max-content');
</script>

{#if visible}
  <div class="steps-float" class:open style:width={shellWidth}>
    <button
      type="button"
      class="sf-chip"
      bind:this={chipEl}
      aria-expanded={open}
      title={open ? '收起会话信息' : '上下文摘要与步骤进度'}
      onclick={() => (open = !open)}
    >
      {#if hasSummary}
        <span class="sf-ico"><Icon name="compress" size={11} /></span>
      {:else}
        <span class="sf-ico"><Icon name="todo" size={11} /></span>
      {/if}
      <span>{chipLabel}{hasSteps ? ` ${done}/${steps.length}` : ''}</span>
      <span class="sf-chev" class:flipped={open} aria-hidden="true"><Icon name="chevron-down" size={10} /></span>
    </button>

    {#if open}
      <div class="sf-body" transition:slide={{ duration: 240 }}>
        <div class="sf-inner">
          {#if hasSummary}
            <div class="sf-block">
              <div class="sf-head"><Icon name="compress" size={11} /><span>上下文摘要</span></div>
              <div class="sf-summary md-body">{@html summary!.summary_html}</div>
            </div>
          {/if}
          {#if hasSteps}
            <div class="sf-block">
              <div class="sf-head"><Icon name="todo" size={11} /><span>{STEPS_LABEL} {done}/{steps.length}</span></div>
              <ul class="sf-list">
                {#each steps as s, i (i)}
                  <li class="sf-row" data-s={s.status}>
                    <span class="sf-mark" aria-hidden="true">
                      {#if s.status === 'done'}
                        <Icon name="check" size={11} />
                      {:else}
                        <svg width="11" height="11" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.5" aria-hidden="true">
                          <circle cx="12" cy="12" r="4.2" />
                        </svg>
                      {/if}
                    </span>
                    <span class="sf-text">{s.text}</span>
                  </li>
                {/each}
              </ul>
            </div>
          {/if}
        </div>
      </div>
    {/if}
  </div>
{/if}

<style>
  /* 飘在 `.chat` 的右上角、标题栏下面那一格。`top` 越过 40px 那条标题栏，
     也就避开了右栏收起时贴在窗口右上角那枚「展开右栏」钮（它在 top 6~34）。
     ⚠️ 这个盒子**同时**是收起的胶囊和展开的面板 —— 边框、底色、圆角都在这一层，
     展开只是它自己变形（见 `.open`），不是里面再叠一张卡片。
     宽度由内联 `style:width` 给（收起=量出来的胶囊宽，展开=340px），两个 px 值才插得动。 */
  .steps-float {
    position: absolute;
    top: 48px;
    right: 14px;
    z-index: 4;
    box-sizing: border-box;
    display: flex;
    flex-direction: column;
    align-items: stretch;
    max-width: calc(100% - 28px);
    overflow: hidden;
    background: var(--color-surface);
    border: 1px solid var(--color-border-weak);
    border-radius: 999px;
    transition: width 240ms cubic-bezier(0.32, 0.72, 0, 1),
      border-radius 240ms cubic-bezier(0.32, 0.72, 0, 1);
  }
  .steps-float.open {
    border-radius: var(--radius-md);
  }
  /* chip 的头现在是面板顶栏：本身不再带边框/底色/圆角（都在外层了），透明贴上去。
     收起态按内容宽（量宽度靠它），展开态拉满。 */
  .steps-float:not(.open) .sf-chip {
    width: max-content;
    max-width: 100%;
  }
  .sf-chip {
    box-sizing: border-box;
    display: inline-flex;
    align-items: center;
    gap: 5px;
    width: 100%;
    height: 22px;
    padding: 0 8px;
    border: 0;
    border-bottom: 1px solid transparent;
    background: transparent;
    color: var(--color-text-muted);
    font-family: inherit;
    font-size: 11.5px;
    white-space: nowrap;
    cursor: pointer;
    text-align: left;
    transition: height 240ms cubic-bezier(0.32, 0.72, 0, 1),
      border-color 240ms ease;
  }
  .sf-chip:hover {
    color: var(--color-text-secondary);
  }
  /* 展开后顶栏和内容之间一道分隔，读起来是「同一张卡片的头 + 身子」。 */
  .steps-float.open .sf-chip {
    height: 26px;
    border-bottom-color: var(--color-border-weak);
  }
  .sf-ico {
    display: inline-flex;
  }
  .sf-chev {
    display: inline-flex;
    margin-left: auto;
    opacity: 0.7;
    transition: transform 240ms cubic-bezier(0.32, 0.72, 0, 1);
  }
  .sf-chev.flipped {
    transform: rotate(180deg);
  }
  /* 内容区：外层 slide 动高度，这里管内边距和滚动。整体限高，长摘要 / 长步骤自己滚。
     ⚠️ 内层写死展开后的宽度（338 = JS 里 `OPEN_W` 340 − 2px 边框，两处要一起改）：宽度
     动画期间让它**不跟着回流**，否则文字会在 100px 宽的盒子里疯狂换行，撑开过程就抖。
     宽度交给外层裁切。 */
  .sf-body {
    overflow: hidden;
    flex: 0 0 auto;
  }
  .sf-inner {
    box-sizing: border-box;
    width: 338px;
    max-height: min(420px, 60vh);
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    gap: 11px;
    padding: 10px 12px;
  }
  .sf-block {
    display: flex;
    flex-direction: column;
    gap: 6px;
    min-width: 0;
  }
  .sf-head {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    color: var(--color-text-faint);
    font-size: 11px;
  }
  /* 摘要正文：限高、可滚、md 渲染。字号跟回答同一套（md-body 用 em）。 */
  .sf-summary {
    max-height: 190px;
    overflow-y: auto;
    padding: 8px 10px;
    border-radius: var(--radius-sm);
    background: var(--color-surface-subtle, var(--color-surface));
    border: 1px solid var(--color-border-weak);
    font-size: 11.5px;
    line-height: 1.55;
    color: var(--color-text-secondary);
    word-break: break-word;
  }
  /* 步骤清单本身不加边框（跟流里那些行同一个读法）。行距和留白按「一眼扫完五步」排。 */
  .sf-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 7px;
  }
  .sf-row {
    display: flex;
    align-items: baseline;
    gap: 8px;
    font-size: 12px;
    line-height: 1.6;
    color: var(--color-text-secondary);
    min-width: 0;
  }
  .sf-mark {
    flex: 0 0 auto;
    display: inline-flex;
    align-self: center;
  }
  .sf-text {
    min-width: 0;
    word-break: break-word;
  }
  /* 就两个样子：做完了 ✓ 并变淡，没做完的一律空心圈。不加删除线 —— 长任务整片划掉读不动。
     「当前在做哪一步」靠那一行的字色点色认，不靠一个呼吸的实心点（2026-11-05 用户：文字太密、
     没完成的用空心点）—— 步数花完收尾了，实心点还在呼吸，那是把界面说成一件还在发生的事。 */
  .sf-row[data-s='done'] {
    color: var(--color-text-muted);
  }
  .sf-row[data-s='done'] .sf-mark {
    color: var(--color-success);
  }
  .sf-row[data-s='doing'] {
    color: var(--color-text);
  }
  .sf-row[data-s='doing'] .sf-mark {
    color: var(--color-primary);
  }
  .sf-row[data-s='todo'] .sf-mark {
    color: var(--color-border-strong);
  }
</style>
