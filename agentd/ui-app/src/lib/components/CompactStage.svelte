<script lang="ts">
  // 上下文压缩是**一轮执行里的阶段边界**，不是回复流里的一段过程行。
  // 压缩中：一条带 loading 的横栏；压完：横栏留在原地，下面摊开那份阶段总结，
  // agent 的执行流从横栏下方接着走（opencode 的「在对话里画一条线」）。
  //
  // 内置会话的过程流、轮顶那条落库标记、群时间线共用这一个组件 —— 三处长相一致。
  import Icon from '$lib/components/Icon.svelte';
  import { streamBody } from '$lib/streamBody';
  import { COMPACT_LABEL, trimBlankEdges } from '$lib/timeline';
  import { openChatLink } from '$lib/chat-links.svelte';

  let {
    running = false,
    summary = '',
    html = '',
    label = COMPACT_LABEL,
    // 瞬时「重试中」横栏用：给了就在跑动那拍显示 spinner + 这段原文（后端 note），
    // 不另编文字；不传则保持压缩那套文案。跟压缩共用这一根横栏，视觉口径一致。
    runningText = ''
  }: {
    running?: boolean;
    summary?: string;
    html?: string;
    label?: string;
    runningText?: string;
  } = $props();

  // 压完默认就摊开：用户要看的是「压成了什么」，不该再点一次才发现有内容。
  let open = $state(true);
  const text = $derived((summary ?? '').trim());

</script>

<div class="cs" class:running>
  <div class="cs-rule">
    <span class="cs-line"></span>
    <div class="cs-tag" class:wrap={!!runningText.trim()} aria-live={running ? 'polite' : undefined}>
      {#if running}
        <span class="cs-spin" aria-hidden="true"></span>
        {#if runningText.trim()}
          <span class="cs-label">{runningText.trim()}</span>
        {:else}
          <span class="cs-label">正在压缩上文</span>
          <span class="cs-hint">整理阶段总结…</span>
        {/if}
      {:else}
        <span class="cs-ico"><Icon name="compress" size={12} /></span>
        <span class="cs-label">{label}</span>
        {#if text}
          <button
            class="cs-toggle"
            type="button"
            aria-expanded={open}
            onclick={() => (open = !open)}
          >
            {open ? '收起' : '阶段总结'}
            <span class="proc-chev" class:down={open} aria-hidden="true"></span>
          </button>
        {/if}
      {/if}
    </div>
    <span class="cs-line"></span>
  </div>

  {#if !running && text && open}
    <div class="cs-card pj-in-content">
      <div class="cs-card-hd">阶段总结</div>
      <!-- 只挂护栏、不自动钉底：摘要是定稿的静态内容，钉底会把用户上翻的手势拉回去，
           那正是旧实现「展开后滚不动」的根因。限高 + 自己的滚动条，别把整屏顶满。 -->
      <div class="cs-body" use:streamBody={{ pin: false }}>
        {#if html}
          <!-- 后端渲染好的 markdown（列表 / 代码块 / 加粗都在这）；跟回答同一套 `.md-body`。
               绝不能拿原文走 {@html}：摘要里嵌的 <button>/<img> 会被当真 DOM 渲染。 -->
          <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
          <div class="md-body" onclick={openChatLink}>{@html html}</div>
        {:else}
          <!-- 后端还没渲染好（流式早期帧 / 老记录出口兜底）⇒ 纯文本垫底，保留换行。 -->
          <div class="md-plain">{trimBlankEdges(text)}</div>
        {/if}
      </div>
    </div>
  {/if}
</div>

<style>
  .cs {
    align-self: stretch;
    width: 100%;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 8px;
    margin: 2px 0;
  }
  .cs-rule {
    display: flex;
    align-items: center;
    gap: 10px;
    min-width: 0;
  }
  /* 两端细线 = 「分界」。线随栏宽伸缩，中间标签不被拉长。 */
  .cs-line {
    flex: 1 1 auto;
    height: 1px;
    min-width: 12px;
    background: var(--color-border-weak);
  }
  .cs-tag {
    flex: 0 1 auto;
    min-width: 0;
    display: flex;
    align-items: center;
    gap: 7px;
    font-size: 11px;
    line-height: 1.4;
    color: var(--color-text-muted);
    white-space: nowrap;
  }
  /* 重试那句较长，窄栏里要能折行 —— 否则整条横栏被撑出容器（x 方向溢出）。 */
  .cs-tag.wrap {
    white-space: normal;
    overflow-wrap: anywhere;
    word-break: break-word;
  }
  .cs-tag.wrap .cs-spin {
    align-self: flex-start;
    margin-top: 1px;
  }
  .cs-ico {
    display: inline-flex;
    color: var(--color-text-muted);
  }
  .cs-label {
    font-weight: 500;
    color: var(--color-text-secondary);
  }
  .cs.running .cs-label {
    color: var(--color-text-muted);
  }
  .cs-hint {
    color: var(--color-text-faint);
  }
  /* 跟 `.at-spin` 完全同款：12px 偶数外框，圆心落在整像素上。
     11px 奇数时圆心在半像素，旋转栅格化每帧不一致 —— 看着就是「锚点不在正中心」。 */
  .cs-spin {
    flex: 0 0 auto;
    width: 12px;
    height: 12px;
    border-radius: 50%;
    border: 1.5px solid var(--color-border-strong);
    border-top-color: var(--color-primary);
    transform-origin: 50% 50%;
    animation: pj-spin 0.8s linear infinite;
  }
  .cs-toggle {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    border: 0;
    background: none;
    padding: 0 2px;
    font: inherit;
    color: var(--color-text-muted);
    cursor: pointer;
  }
  .cs-toggle:hover {
    color: var(--color-text-secondary);
  }
  .cs-card {
    align-self: stretch;
    min-width: 0;
    padding: 8px 10px;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-sm);
    background: var(--color-surface-sunken);
  }
  .cs-card-hd {
    margin-bottom: 6px;
    font-size: 10px;
    letter-spacing: 0.04em;
    color: var(--color-text-faint);
  }
  .cs-body {
    max-height: 168px;
    /* 只留纵向滚动：只写 overflow-y:auto 时，按 CSS 规范 overflow-x 的 visible
       会被强制计算成 auto —— 内容稍宽一点就冒横向滚动条。摘要是给人读的正文，
       长串靠下面的 break-word / anywhere 折行，不该在卡片里横着拖。
       代码块自己 `.md-body pre` 的横向滚动不受影响（它是独立的滚动容器）。 */
    overflow-x: hidden;
    overflow-y: auto;
    font-size: 12px;
    line-height: 1.6;
    color: var(--color-text-secondary);
    word-break: break-word;
    overflow-wrap: anywhere;
  }
  /* 纯文本垫底用全局 `.md-plain`（pre-wrap）；md-body 靠块级元素排版，不继承 pre-wrap。 */
  @media (prefers-reduced-motion: reduce) {
    .cs-spin {
      animation: none;
    }
    .cs-card.pj-in-content {
      animation: none;
    }
  }
</style>
