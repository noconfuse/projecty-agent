<script lang="ts">
  /**
   * wiki 正文附件的预览弹窗——**不新开 tab**。
   *
   * 数据来自 agentd 的 `/api/wiki/files/{id}/preview`：后端按连接身份把云端附件代理下来，
   * 落进会话工作目录后直接复用 `files::preview`（docx/xlsx/pptx 走 OfficeCLI 真渲染）。
   * 所以这里的渲染分支跟工作区 FilePanel 是同一份 `PreviewData` 口径——
   *   · rendered → sandbox iframe（OfficeCLI 产物自带 `<style>` 和分页脚本）；
   *   · htmlpage → sandbox="" iframe（附件 HTML 不跑脚本，与网站端一致）；
   *   · image/pdf/audio/video → `/api/fs/raw`（Range 可拖，disposition 是 inline）；
   *   · markdown → 共享渲染内核，跟知识库正文同一套规则。
   */
  import { Marked } from 'marked';
  import hljs from 'highlight.js/lib/common';
  import DOMPurify from 'dompurify';
  import { api, fsRawUrl, type WikiAttachmentPreviewData } from '$lib/api/client';
  import { activeConnection } from '$lib/stores/app.svelte';
  import { activeWorkdir } from '$lib/stores/chat.svelte';
  import {
    wikiAttachmentPreview,
    closeWikiAttachment
  } from '$lib/stores/wiki-attachment-preview.svelte';
  import { kindLabel } from '$lib/wiki-attachment';
  import { webBase } from '$lib/webopen';
  import Icon from '$lib/components/Icon.svelte';
  // 真源在 frontend/（Docker 会 COPY 整个 frontend/，助手端 vite 已放行 ../..）。
  import {
    makeHighlighter,
    makeRenderers,
    SANITIZE_CONFIG
  } from '../wiki-render/core';

  const md = new Marked();
  md.use({
    renderer: makeRenderers({
      highlight: makeHighlighter(hljs),
      resolveHref: (href) => (href.startsWith('/') ? `${webBase()}${href}` : href),
      externalLinkTarget: true
    })
  });

  let data = $state<WikiAttachmentPreviewData | null>(null);
  let loading = $state(false);
  let error = $state('');

  const target = $derived(wikiAttachmentPreview.current);
  const chip = $derived(kindLabel(target?.kind ?? 'unsupported'));
  const renderedMd = $derived(
    data?.kind === 'markdown'
      ? DOMPurify.sanitize(String(md.parse(data.text)), SANITIZE_CONFIG)
      : ''
  );
  const dir = $derived(activeWorkdir());
  const rawUrl = $derived(data && dir ? fsRawUrl(dir, data.rel) : '');
  const downloadUrl = $derived(
    target ? `${webBase()}/api/v1/wiki/files/${target.id}/content` : ''
  );

  function sizeText(n: number): string {
    if (n < 1024) return `${n} B`;
    if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
    return `${(n / 1024 / 1024).toFixed(1)} MB`;
  }

  $effect(() => {
    const t = target;
    data = null;
    error = '';
    loading = false;
    if (!t) return;
    const workdir = activeWorkdir();
    if (!workdir) {
      error = '这个员工没配工作目录';
      return;
    }
    loading = true;
    let alive = true;
    api
      .wikiFilePreview(t.id, t.name, workdir, activeConnection.name ?? undefined)
      .then((r) => {
        if (!alive) return;
        if (r.ok === false || !r.data) {
          error = r.error || '打不开这个附件';
          return;
        }
        data = r.data;
      })
      .catch((e) => {
        if (alive) error = e instanceof Error ? e.message : String(e);
      })
      .finally(() => {
        if (alive) loading = false;
      });
    return () => {
      alive = false;
    };
  });
</script>

<svelte:window
  onkeydown={(event) => {
    if (target && event.key === 'Escape') closeWikiAttachment();
  }}
/>

{#if target}
  <!-- svelte-ignore a11y_click_events_have_key_events a11y_no_noninteractive_element_interactions -->
  <div
    class="backdrop"
    role="presentation"
    onclick={closeWikiAttachment}
    onkeydown={(event) => {
      if (event.key === 'Enter' || event.key === ' ') closeWikiAttachment();
    }}
  >
    <div
      class="card"
      role="dialog"
      aria-modal="true"
      aria-label={`预览 ${target.name}`}
      tabindex="-1"
      onclick={(event) => event.stopPropagation()}
      onkeydown={(event) => event.stopPropagation()}
    >
      <header class="head">
        <span class="chip">{chip}</span>
        <span class="name" title={target.name}>{target.name}</span>
        {#if data}<span class="size">{sizeText(data.size)}</span>{/if}
        <span class="fill"></span>
        <a class="act" href={downloadUrl} target="_blank" rel="noreferrer" title="下载原文件">
          <Icon name="external" size={14} />
        </a>
        <button class="act" type="button" title="关闭预览" aria-label="关闭预览" onclick={closeWikiAttachment}>
          <Icon name="close" size={14} />
        </button>
      </header>

      <div class="body" class:frame={data?.kind === 'pdf' || data?.kind === 'htmlpage' || data?.kind === 'rendered'}>
        {#if loading}
          <div class="state">正在加载预览…</div>
        {:else if error}
          <div class="state">{error}</div>
        {:else if data?.kind === 'image'}
          <div class="img-wrap"><img src={rawUrl} alt={target.name} /></div>
        {:else if data?.kind === 'pdf'}
          <iframe class="frame" src={rawUrl} title={target.name}></iframe>
        {:else if data?.kind === 'htmlpage'}
          <iframe class="frame" sandbox="" srcdoc={data.text} title={target.name}></iframe>
        {:else if data?.kind === 'rendered'}
          <iframe class="frame" sandbox="allow-scripts" srcdoc={data.html} title={target.name}></iframe>
        {:else if data?.kind === 'html'}
          <div class="md">{@html data.html}</div>
        {:else if data?.kind === 'markdown'}
          <div class="md">{@html renderedMd}</div>
        {:else if data?.kind === 'text'}
          <pre class="plain">{data.text}</pre>
        {:else if data?.kind === 'table'}
          <div class="sheet">{@html data.html}</div>
        {:else if data?.kind === 'audio'}
          <div class="av"><audio controls preload="metadata" src={rawUrl}></audio></div>
        {:else if data?.kind === 'video'}
          <div class="av">
            <!-- svelte-ignore a11y_media_has_caption -->
            <video controls preload="metadata" src={rawUrl}></video>
          </div>
        {:else if data?.kind === 'unsupported'}
          <div class="state">{data.note}</div>
        {/if}
      </div>
    </div>
  </div>
{/if}

<style>
  .backdrop {
    position: fixed;
    inset: 0;
    z-index: 1000;
    display: grid;
    place-items: center;
    padding: 28px;
    background: var(--color-scrim);
    backdrop-filter: blur(10px);
    -webkit-backdrop-filter: blur(10px);
  }
  .card {
    width: min(1080px, 94vw);
    height: min(84vh, 920px);
    display: flex;
    flex-direction: column;
    overflow: hidden;
    border: 1px solid var(--color-border);
    border-radius: var(--radius-lg);
    background: var(--color-surface-raised);
    box-shadow: var(--shadow-popover);
  }
  .head {
    display: flex;
    flex: none;
    align-items: center;
    gap: 8px;
    padding: 8px 12px;
    border-bottom: 1px solid var(--color-border-weak);
  }
  .chip {
    flex: none;
    padding: 2px 7px;
    border-radius: 999px;
    background: var(--color-primary-soft);
    color: var(--color-primary-strong);
    font-size: 10.5px;
    font-weight: 600;
  }
  .name {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-family: var(--font-mono);
    font-size: 12px;
    color: var(--color-text);
  }
  .size {
    flex: none;
    font-size: 11px;
    color: var(--color-text-muted);
    font-variant-numeric: tabular-nums;
  }
  .fill { flex: 1; }
  .act {
    display: inline-flex;
    flex: none;
    align-items: center;
    justify-content: center;
    width: 24px;
    height: 24px;
    padding: 0;
    border: 0;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--color-text-muted);
    text-decoration: none;
    cursor: pointer;
    transition: color var(--transition-fast), background var(--transition-fast);
  }
  .act:hover { color: var(--color-text); background: var(--color-hover); }

  .body { flex: 1; min-height: 0; overflow: auto; }
  .body.frame { overflow: hidden; }
  .frame { display: block; width: 100%; height: 100%; border: 0; background: #fff; }
  .img-wrap { height: 100%; display: grid; place-items: center; padding: 16px; }
  .img-wrap img { max-width: 100%; max-height: 100%; object-fit: contain; border-radius: var(--radius-md); }
  .av { height: 100%; display: grid; place-items: center; padding: 24px; }
  .av audio, .av video { max-width: 100%; max-height: 100%; }
  .state {
    display: grid;
    place-items: center;
    height: 100%;
    padding: 24px;
    color: var(--color-text-muted);
    font-size: 12.5px;
    line-height: 1.8;
    text-align: center;
  }
  .plain {
    margin: 0;
    padding: 20px 24px;
    font-family: var(--font-mono);
    font-size: 12px;
    line-height: 1.7;
    color: var(--color-text);
    white-space: pre-wrap;
    word-break: break-word;
  }
  .md { max-width: 860px; margin: 0 auto; padding: 28px 32px 40px; font-size: 13px; line-height: 1.75; color: var(--color-text); }
  .md :global(h1) { margin: 0 0 14px; font-size: 19px; font-weight: 600; }
  .md :global(h2) { margin: 24px 0 10px; padding-bottom: 6px; border-bottom: 1px solid var(--color-border-weak); font-size: 16px; font-weight: 600; }
  .md :global(h3) { margin: 18px 0 8px; font-size: 14px; font-weight: 600; }
  .md :global(p) { margin: 9px 0; }
  .md :global(ul), .md :global(ol) { margin: 9px 0; padding-left: 20px; }
  .md :global(a) { color: var(--color-primary); text-decoration: none; }
  .md :global(code) { padding: 1px 4px; border-radius: var(--radius-sm); background: var(--color-surface-sunken); font-family: var(--font-mono); font-size: 0.88em; }
  .md :global(pre) { margin: 12px 0; padding: 12px 14px; border: 1px solid var(--color-border); border-radius: var(--radius-md); background: var(--color-surface-sunken); overflow-x: auto; }
  .md :global(pre code) { padding: 0; background: none; font-size: 12px; }
  .md :global(blockquote) { margin: 12px 0; padding: 8px 12px; border-left: 3px solid var(--color-primary); border-radius: 0 var(--radius-md) var(--radius-md) 0; background: var(--color-primary-soft); color: var(--color-text-secondary); }
  .md :global(img) { display: block; max-width: 100%; margin: 12px auto; border-radius: var(--radius-md); }
  .md :global(table) { width: 100%; margin: 12px 0; border-collapse: collapse; font-size: 12px; }
  .md :global(th), .md :global(td) { padding: 6px 9px; border: 1px solid var(--color-border); text-align: left; }
  .sheet { padding: 12px; }
  .sheet :global(table) { border-collapse: collapse; font-size: 12px; }
  .sheet :global(td) { padding: 4px 10px; border: 1px solid var(--color-border-weak); white-space: nowrap; max-width: 320px; overflow: hidden; text-overflow: ellipsis; }
</style>
