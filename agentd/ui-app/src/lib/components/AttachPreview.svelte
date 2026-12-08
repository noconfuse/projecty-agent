<script lang="ts">
  // 附件悬停预览：fixed 小浮层，压过底栏和右栏。
  //
  // **输入框 chip 和对话气泡 chip 共用这一份版式**（2026-10-24 用户：气泡里的文件
  // 也要 hover 看预览）—— 别在两处各画一套，改一边忘一边就会漂。
  //
  // 定位由调用方算好（fixed 的 left/top，浮层宽 240px）；内容自己拉：
  //   · 图片 ⇒ `fsRawUrl` 直接给 `<img>`（不拉正文，少一次往返）；
  //   · 文本 / 代码 / markdown ⇒ `/api/fs/read` 取前 8 行；
  //   · PDF ⇒ **不内嵌**（WKWebView 的 PDF 视图底下自带一整排系统工具栏，240px 里没法看）。
  import { api, fsRawUrl, type PreviewData } from '$lib/api/client';
  import { isImage } from '$lib/chips.svelte';
  import Loading from '$lib/components/Loading.svelte';

  let {
    x,
    y,
    workdir,
    rel = '',
    label,
    meta = '',
    iconHtml = '',
    below = false
  }: {
    x: number;
    y: number;
    workdir: string;
    rel?: string;
    label: string;
    meta?: string;
    /// 头部那枚小图标（调用方给 svg 原文：输入框那套按扩展名分 word/slides/…，
    /// 气泡那套只有 file/image，两边图标集不一样，这里不统一管）。
    iconHtml?: string;
    /// 上面放不下（贴着聊天区顶部）⇒ 翻到 chip 下方（`y` 由调用方给下沿坐标）。
    below?: boolean;
  } = $props();

  /// 拉过的正文按 `目录 ␁ 路径` 缓存：同一枚反复 hover 不再发请求（跟输入框 chip 同一口径）。
  const cache = new Map<string, PreviewData>();
  let data = $state<PreviewData | 'loading' | null>(null);

  $effect(() => {
    const r = rel;
    const w = workdir;
    if (!r || !w || isImage(label) || /\.pdf$/i.test(label)) {
      data = null;
      return;
    }
    const k = `${w}\u0001${r}`;
    const hit = cache.get(k);
    if (hit) {
      data = hit;
      return;
    }
    data = 'loading';
    let alive = true;
    api
      .fsRead(w, r)
      .then((d) => {
        cache.set(k, d);
        if (alive) data = d;
      })
      .catch(() => {
        if (alive) data = null;
      });
    return () => {
      alive = false;
    };
  });
</script>

<div class="pv" class:below style="left:{x}px; top:{y}px" role="tooltip">
  {#if data === 'loading'}
    <div class="pv-loading"><Loading /></div>
  {:else if isImage(label) && rel}
    <img class="pv-img" src={fsRawUrl(workdir, rel)} alt={label} />
  {:else}
    <div class="pv-head">
      {#if iconHtml}<span class="pv-ic">{@html iconHtml}</span>{/if}
      <div class="pv-info">
        <div class="pv-name">{label}</div>
        {#if meta}<div class="pv-meta">{meta}</div>{/if}
      </div>
    </div>
    {#if data && (data.kind === 'text' || data.kind === 'markdown')}
      <pre class="pv-text pj-selectable">{data.text.split('\n').slice(0, 8).join('\n')}{data.text.split('\n').length > 8 || data.truncated ? '\n…' : ''}</pre>
    {/if}
  {/if}
</div>

<style>
  .pv {
    position: fixed;
    z-index: 100;
    transform: translateY(-100%);
    margin-top: -4px;
    padding: 7px 8px;
    background: var(--color-surface-raised);
    border-radius: var(--radius-md);
    /* 同 `.at-panel`：描边由 shadow 提供，别再叠 border */
    box-shadow: var(--shadow-popover);
    width: 240px;
    box-sizing: border-box;
    pointer-events: none;
  }
  .pv.below {
    transform: none;
    margin-top: 4px;
  }
  .pv-head {
    display: flex;
    align-items: flex-start;
    gap: 7px;
  }
  .pv-ic {
    flex: 0 0 auto;
    display: inline-flex;
    margin-top: 1px;
    color: var(--color-text-muted);
  }
  /* `{@html}` 塞进来的 svg 没有 scoped class，只能 :global */
  .pv-ic :global(svg) {
    width: 13px;
    height: 13px;
  }
  .pv-info {
    flex: 1;
    min-width: 0;
  }
  .pv-name {
    font-size: 11.5px;
    line-height: 1.4;
    color: var(--color-text);
    word-break: break-all;
    /* 长文件名最多两行，再长就省略 —— 240px 里塞不下第三条 */
    display: -webkit-box;
    -webkit-line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
  }
  .pv-meta {
    margin-top: 2px;
    font-size: 10.5px;
    line-height: 1.4;
    color: var(--color-text-muted);
  }
  .pv-img {
    display: block;
    max-width: 100%;
    max-height: 140px;
    margin: 0 auto;
    border-radius: var(--radius-sm);
    object-fit: contain;
    background: var(--color-surface-sunken);
  }
  /* 文本/代码预览：跟头之间一条淡分隔线，别让两段挤成一片 */
  .pv-text {
    margin: 6px 0 0;
    padding-top: 6px;
    border-top: 1px solid var(--color-border-weak);
    max-height: 120px;
    overflow: hidden;
    font-family: var(--font-mono);
    font-size: 10.5px;
    line-height: 1.5;
    color: var(--color-text-secondary);
    white-space: pre-wrap;
    word-break: break-all;
  }
  .pv-loading {
    padding: 4px 2px;
    font-size: 11px;
    color: var(--color-text-muted);
  }
</style>
