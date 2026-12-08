<script lang="ts">
  /**
   * wiki 正文只读渲染 —— markdown → HTML 的规则全在共享内核 `wiki-render/core`
   * （网站端 PublicMarkdown 用同一份），这里只注入桌面端差异：
   *   ① 内链 `/wiki/<uuid>` → `onOpenWiki(id)` 就地打开另一篇文档（不是跳系统浏览器）；
   *   ② 正文里选中一段 → 浮标「添加到对话」，走项目统一的 `requestAttach` 通道；
   *   ③ 站内绝对路径拼 webBase（WebView origin 是 agentd 本地，相对路径会 404）。
   *
   * 不挂 Yjs（只读）；编辑走 iframe 云端态。要复刻网站端编辑器是另一档工程
   * （agentd 现在没有 collab WS 代理）。
   */
  import { Marked } from 'marked';
  import hljs from 'highlight.js/lib/common';
  import DOMPurify from 'dompurify';
  import SelToolbar from '$lib/components/SelToolbar.svelte';
  import { requestAttach } from '$lib/chips.svelte';
  import { placeSelTool, clipSel } from '$lib/sel-tool';
  import { openWikiAttachment } from '$lib/stores/wiki-attachment-preview.svelte';
  import { webBase } from '$lib/webopen';
  import { attachmentLinkOf, kindLabel, type PreviewKind } from '$lib/wiki-attachment';
  // 真源在 frontend/（Docker 会 COPY 整个 frontend/，助手端 vite 已放行 ../..）。
  // 两端渲染规则从此只有一份，不再各自维护 marked 管线、也不再有单端补丁。
  import {
    makeHighlighter, makeRenderers, SANITIZE_CONFIG, ICONS
  } from '../wiki-render/core';
  import { wikiIdFromPath } from '../taskRef';

  let {
    markdown,
    wikiId = '',
    wikiTitle = '知识库文档',
    openWiki
  }: {
    markdown: string;
    /// 当前文档 UUID —— 选中片段注入对话时带上，AI 才知道用 wiki_edit_content 改哪篇。
    wikiId?: string;
    /// 当前文档标题 —— chip 上给人看的标签。
    wikiTitle?: string;
    /// 点文档内链时回调（传 wiki id）；不传则内链当普通链接走系统浏览器。
    openWiki?: (id: string) => void;
  } = $props();

  const { copy: COPY_ICON, check: CHECK_ICON, alert: ALERT_ICON } = ICONS;

  /** 站内绝对路径（图床 / 附件 / 手册插图）拼成 Web 后端绝对地址：
   *  WebView 的 origin 是 agentd 本地，相对路径会打到本地 404。这些接口都不要求登录。 */
  function absolute(href: string): string {
    if (/^(?:[a-z][a-z0-9+.-]*:|\/\/|#)/i.test(href)) return href;
    if (!href.startsWith('/')) return href;
    return `${webBase()}${href}`;
  }

  // 渲染规则全在共享内核；这里只注入桌面端差异：
  //   · resolveHref —— 站内相对路径拼 webBase；
  //   · wikiLink —— /wiki/<uuid> 内链改成 # 锚点，由自己的点击处理就地打开；
  //   · 附件判定 + 外链 _blank（WebView 里不能原地跳走）。
  const md = new Marked();
  md.use({
    renderer: makeRenderers({
      highlight: makeHighlighter(hljs),
      resolveHref: absolute,
      wikiLink: (href) => {
        const id = wikiIdFromPath(href);
        return id ? { href: `#wiki-${id}`, dataWikiId: id } : null;
      },
      attachmentOf: attachmentLinkOf,
      kindLabel: (k) => kindLabel(k as PreviewKind),
      externalLinkTarget: true,
      // 附件卡片不可导航：真实 href 搬进 data-att-href，避免 WKWebView 对
      // target=_blank 提前决策触发下载（弹窗已经接管了附件）。
      attachmentAsButton: true
    })
  });

  // marked 解析、DOMPurify 消毒配置全部来自共享内核 —— 与网站端同一套规则。
  // 正文只认 Markdown 原生语义，HTML 标签按字面显示、不做复原，两端表现一致。
  const rawHtml = $derived(String(md.parse(String(markdown ?? ''))));
  const html = $derived(DOMPurify.sanitize(rawHtml, SANITIZE_CONFIG));

  let articleEl = $state<HTMLElement | undefined>(undefined);
  let pick = $state<{ x: number; y: number; text: string } | null>(null);
  let downAt: { x: number; y: number } | null = null;

  function onDown(e: MouseEvent) {
    downAt = e.button === 0 ? { x: e.clientX, y: e.clientY } : null;
  }

  function onUp(e: MouseEvent) {
    if (e.button !== 0) return;
    const box = articleEl;
    const sel = window.getSelection();
    const text = sel?.rangeCount ? sel.toString() : '';
    const range = sel?.rangeCount ? sel.getRangeAt(0) : null;
    if (!box || !range || !box.contains(range.commonAncestorContainer) || !text.trim()) {
      downAt = null;
      pick = null;
      return;
    }
    const dx = downAt ? e.clientX - downAt.x : 0;
    const dy = downAt ? e.clientY - downAt.y : 0;
    downAt = null;
    pick = { ...placeSelTool(box, e.clientX, e.clientY, dx, dy, true), text };
  }

  function addSelection() {
    const p = pick;
    pick = null;
    if (!p) return;
    // wiki chip 带 wiki_id：提示词附录指引 AI 用 wiki_edit_content 局部改这段（不整篇重写）。
    requestAttach({
      kind: 'wiki',
      label: wikiTitle,
      wikiId,
      text: clipSel(p.text.trim())
    });
    window.getSelection()?.removeAllRanges();
  }

  async function copySelection(): Promise<boolean> {
    const p = pick;
    if (!p) return false;
    try {
      await navigator.clipboard.writeText(p.text.trim());
      return true;
    } catch {
      return false;
    }
  }

  function onClick(e: MouseEvent) {
    const t = e.target as HTMLElement | null;
    if (!t) return;
    const btn = t.closest('.code-copy-btn');
    if (btn instanceof HTMLButtonElement) {
      const code = btn.closest('.code-block')?.querySelector('pre code');
      void copyCode(code?.textContent ?? '', btn);
      return;
    }
    // 附件卡片：站内 wiki 附件走页顶那一个弹窗（复用工作区预览管线），
    // 站外普通链接照旧新窗口打开。图片/音视频已由渲染内核就地内联，不经过这里。
    const att = t.closest('a.pub-att') as HTMLAnchorElement | null;
    // 卡片上有「PDF / Word」这类类型签，显示名只取文件名那一段。
    const attName = att?.querySelector('.pub-att-name')?.textContent || att?.textContent || '';
    // 真实地址在 data-att-href（href 被内核置 # 防 WKWebView 预导航下载）。
    const attHref = att?.getAttribute('data-att-href') || att?.getAttribute('href') || '';
    if (att && openWikiAttachment(attHref, attName)) {
      e.preventDefault();
      e.stopPropagation();
      pick = null;
      window.getSelection()?.removeAllRanges();
      return;
    }
    const link = t.closest('a[data-wiki-id]') as HTMLAnchorElement | null;
    if (link && openWiki) {
      e.preventDefault();
      e.stopPropagation();
      const id = link.getAttribute('data-wiki-id');
      if (id) openWiki(id);
      window.getSelection()?.removeAllRanges();
      pick = null;
    }
  }

  async function copyCode(text: string, btn: HTMLButtonElement) {
    let ok = false;
    try {
      await navigator.clipboard.writeText(text);
      ok = true;
    } catch { /* 权限被拒 / 非安全上下文 */ }
    btn.innerHTML = ok ? CHECK_ICON : ALERT_ICON;
    btn.title = ok ? '已复制代码' : '复制失败，请手动选择';
    btn.classList.toggle('copied', ok);
    window.setTimeout(() => {
      btn.innerHTML = COPY_ICON;
      btn.title = '复制代码';
      btn.classList.remove('copied');
    }, 1500);
  }
</script>

<!-- 正文选区捕获区：鼠标事件为取 getSelection()，交互元素在 {@html} 与 SelToolbar 里。 -->
<!-- svelte-ignore a11y_click_events_have_key_events a11y_no_noninteractive_element_interactions -->
<div
  class="wiki-md-wrap"
  role="document"
  aria-label="知识库正文"
  bind:this={articleEl}
  onclick={onClick}
  onmousedown={onDown}
  onmouseup={onUp}
>
  <article class="wiki-md pj-selectable">
    {@html html}
  </article>
  {#if pick}
    <SelToolbar x={pick.x} y={pick.y} add={addSelection} copy={copySelection} dismiss={() => (pick = null)} />
  {/if}
</div>

<style>
  .wiki-md-wrap { position: relative; min-width: 0; }
  .wiki-md {
    min-width: 0;
    font-size: 13px;
    line-height: 1.7;
    color: var(--color-text);
  }
  .wiki-md :global(h1) { margin: 0 0 14px; font-size: 19px; line-height: 1.3; font-weight: 600; }
  .wiki-md :global(h2) { margin: 24px 0 10px; padding-bottom: 6px; border-bottom: 0.5px solid var(--color-border-weak); font-size: 16px; font-weight: 600; }
  .wiki-md :global(h3) { margin: 18px 0 8px; font-size: 14px; font-weight: 600; }
  .wiki-md :global(p) { margin: 9px 0; }
  .wiki-md :global(ul), .wiki-md :global(ol) { margin: 9px 0; padding-left: 20px; }
  .wiki-md :global(li) { margin: 3px 0; }
  .wiki-md :global(a) { color: var(--color-primary); text-decoration: none; }
  .wiki-md :global(a:hover) { text-decoration: underline; }
  .wiki-md :global(strong) { font-weight: 600; }
  .wiki-md :global(code) {
    padding: 1px 4px; border-radius: var(--radius-sm);
    background: var(--color-surface-sunken); font-family: var(--font-mono); font-size: 0.88em;
  }
  .wiki-md :global(.code-block) {
    --code-bg: #0f172a; --code-head-bg: #1e293b; --code-border: rgba(148,163,184,0.22);
    --code-muted: #94a3b8; --code-text: #e2e8f0;
    --code-hl-comment: #8b98ab; --code-hl-keyword: #ff7b72; --code-hl-string: #a5d6ff;
    --code-hl-number: #79c0ff; --code-hl-fn: #d2a8ff; --code-hl-type: #ffa657;
    --code-hl-prop: #79c0ff; --code-hl-tag: #7ee787; --code-hl-op: #c9d1d9;
    --code-hl-meta: #8b98ab; --code-hl-deleted: #ffa198; --code-hl-inserted: #7ee787;
    margin: 12px 0; overflow: hidden; border: 1px solid var(--code-border);
    border-radius: var(--radius-md); background: var(--code-bg);
  }
  :global(:root[data-theme='light']) .wiki-md :global(.code-block) {
    --code-bg: #f6f8fa; --code-head-bg: #eaeef2; --code-border: rgba(31,35,40,0.15);
    --code-muted: #57606a; --code-text: #1f2328;
    --code-hl-comment: #6e7781; --code-hl-keyword: #cf222e; --code-hl-string: #0a3069;
    --code-hl-number: #0550ae; --code-hl-fn: #8250df; --code-hl-type: #953800;
    --code-hl-prop: #0550ae; --code-hl-tag: #116329; --code-hl-op: #57606a;
    --code-hl-meta: #6e7781; --code-hl-deleted: #82071e; --code-hl-inserted: #116329;
  }
  .wiki-md :global(.code-block-head) {
    display: flex; align-items: center; justify-content: space-between;
    padding: 4px 8px 4px 12px; border-bottom: 1px solid var(--code-border); background: var(--code-head-bg);
  }
  .wiki-md :global(.code-block-lang) { font-family: var(--font-mono); font-size: 10.5px; letter-spacing: 0.02em; color: var(--code-muted); }
  .wiki-md :global(.code-copy-btn) {
    display: inline-flex; align-items: center; justify-content: center;
    width: 24px; height: 21px; padding: 0; border: 1px solid var(--code-border);
    border-radius: var(--radius-sm); background: transparent; color: var(--code-muted); cursor: pointer;
  }
  .wiki-md :global(.code-copy-btn:hover) { border-color: var(--code-muted); color: var(--code-text); }
  .wiki-md :global(.code-copy-btn.copied) { border-color: var(--code-hl-inserted); color: var(--code-hl-inserted); }
  .wiki-md :global(.code-block pre) { margin: 0; padding: 12px 14px; overflow-x: auto; }
  .wiki-md :global(pre code) { padding: 0; background: none; font-family: var(--font-mono); font-size: 12px; line-height: 1.6; color: var(--code-text); }
  .wiki-md :global(.hljs-comment), .wiki-md :global(.hljs-quote) { color: var(--code-hl-comment); font-style: italic; }
  .wiki-md :global(.hljs-keyword), .wiki-md :global(.hljs-selector-tag), .wiki-md :global(.hljs-doctag), .wiki-md :global(.hljs-template-tag) { color: var(--code-hl-keyword); }
  .wiki-md :global(.hljs-string), .wiki-md :global(.hljs-regexp) { color: var(--code-hl-string); }
  .wiki-md :global(.hljs-number), .wiki-md :global(.hljs-literal), .wiki-md :global(.hljs-symbol) { color: var(--code-hl-number); }
  .wiki-md :global(.hljs-title), .wiki-md :global(.hljs-section) { color: var(--code-hl-fn); }
  .wiki-md :global(.hljs-title.class_), .wiki-md :global(.hljs-type), .wiki-md :global(.hljs-built_in) { color: var(--code-hl-type); }
  .wiki-md :global(.hljs-attr), .wiki-md :global(.hljs-attribute), .wiki-md :global(.hljs-variable), .wiki-md :global(.hljs-template-variable) { color: var(--code-hl-prop); }
  .wiki-md :global(.hljs-name), .wiki-md :global(.hljs-selector-id), .wiki-md :global(.hljs-selector-class) { color: var(--code-hl-tag); }
  .wiki-md :global(.hljs-tag), .wiki-md :global(.hljs-punctuation), .wiki-md :global(.hljs-operator) { color: var(--code-hl-op); }
  .wiki-md :global(.hljs-meta) { color: var(--code-hl-meta); }
  .wiki-md :global(.hljs-deletion) { color: var(--code-hl-deleted); }
  .wiki-md :global(.hljs-addition) { color: var(--code-hl-inserted); }
  .wiki-md :global(blockquote) {
    margin: 12px 0; padding: 8px 12px; border-left: 3px solid var(--color-primary);
    border-radius: 0 var(--radius-md) var(--radius-md) 0;
    background: var(--color-primary-soft); color: var(--color-text-secondary);
  }
  .wiki-md :global(blockquote p) { margin: 0; }
  .wiki-md :global(img) { display: block; max-width: 100%; height: auto; margin: 12px auto; border: 1px solid var(--color-border); border-radius: var(--radius-md); }
  .wiki-md :global(p > em:only-child) { display: block; margin: -6px 0 14px; font-size: 11.5px; font-style: normal; text-align: center; color: var(--color-text-muted); }
  .wiki-md :global(table) { width: 100%; margin: 12px 0; border-collapse: collapse; font-size: 12px; }
  .wiki-md :global(th), .wiki-md :global(td) { padding: 6px 9px; border: 0.5px solid var(--color-border); text-align: left; vertical-align: top; }
  .wiki-md :global(th) { background: var(--color-surface-raised); font-weight: 600; }
  .wiki-md :global(hr) { margin: 20px 0; border: 0; border-top: 1px solid var(--color-border); }
  .wiki-md :global(li:has(> input[type="checkbox"]:first-child)),
  .wiki-md :global(li:has(> p:first-child > input[type="checkbox"]:first-child)) { list-style: none; margin-left: -18px; }
  .wiki-md :global(li input[type="checkbox"]) { width: 13px; height: 13px; margin: 0 5px 0 0; vertical-align: -2px; accent-color: var(--color-primary); }
  .wiki-md :global(.pub-media) { margin: 12px auto; max-width: min(560px, 100%); }
  .wiki-md :global(.pub-media video) { display: block; width: 100%; max-height: 360px; object-fit: contain; border: 1px solid var(--color-border); border-radius: var(--radius-md); background: #000; }
  .wiki-md :global(.pub-media audio) { display: block; width: 100%; height: 34px; }
  .wiki-md :global(.pub-media figcaption) { margin-top: 5px; font-size: 11.5px; text-align: center; color: var(--color-text-muted); }
  .wiki-md :global(.pub-att) {
    display: inline-flex; align-items: center; gap: 6px; max-width: 100%; margin: 2px 0;
    padding: 5px 10px; border: 0.5px solid var(--color-border-weak); border-radius: var(--radius-md);
    background: var(--color-surface-sunken); color: var(--color-text); font-size: 12px; vertical-align: middle;
  }
  .wiki-md :global(.pub-att:hover) { border-color: var(--color-primary); text-decoration: none; }
  .wiki-md :global(.pub-att-kind) { flex: none; padding: 1px 6px; border-radius: 999px; background: var(--color-primary-soft); color: var(--color-primary-strong); font-size: 10.5px; font-weight: 600; }
  .wiki-md :global(.pub-att-name) { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-family: var(--font-mono); font-size: 11.5px; }
</style>
