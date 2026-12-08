/**
 * wiki 正文只读渲染的**唯一内核**（网站端 PublicMarkdown 与助手端 WikiMarkdown 共用）。
 *
 * 为什么要有这一份（2026-11-18）：
 *   两端原本各抄一份 marked + DOMPurify + hljs 管线，差异靠打补丁补。根治是把
 *   「markdown → 安全 HTML」这段**整条**收口到这里，两端只注入平台差异
 *   （绝对地址、wiki 内链、附件判定、图标、高亮器）。任何渲染规则只改这一处。
 *
 * 内容的口径（2026-11-18 定）：**正文只认 Markdown 原生语义，不支持 inline HTML**。
 *   曾经为了把 AI 误写的 `<span style="font-size:…">` 显示成大字，这里做过「实体化复原」
 *   补丁；但 Crepe 编辑态永远把 inline HTML 当 atom 显示源码，补丁只让阅读态单方面"好看"，
 *   反而制造两端不一致。现在改为从源头约束（wiki 写工具描述禁 HTML），渲染侧不再兜底：
 *   markdown 里出现的 HTML 标签一律保持实体化、按字面显示，两端表现一致。
 *   要强调就用标题层级 / **加粗** / *斜体* —— 这些是 Markdown 原生、两端都认的表达。
 *
 * 边界：
 *   - 零 npm 依赖：marked / DOMPurify / hljs 由调用方注入，避免两端版本耦合。
 *   - 不碰 Crepe 编辑态（WYSIWYG，走 remark → ProseMirror，是另一套引擎）。
 *   - 不做任何 HTML 实体复原；DOMPurify 仅兜底消毒，不赋予 HTML 样式语义。
 */

// ── 通用 ────────────────────────────────────────────────────────────────────

/** markdown 里常见语言写法 → highlight.js 注册名。两端共用，避免各维护一张表。 */
export const LANG_ALIAS: Record<string, string> = {
  sh: 'bash', shell: 'bash', zsh: 'bash', console: 'bash',
  ts: 'typescript', tsx: 'typescript', mts: 'typescript', cts: 'typescript',
  js: 'javascript', jsx: 'javascript', mjs: 'javascript', cjs: 'javascript',
  py: 'python', rb: 'ruby', rs: 'rust', yml: 'yaml', golang: 'go',
  'c++': 'cpp', 'c#': 'csharp', cs: 'csharp', kt: 'kotlin',
  md: 'markdown', docker: 'dockerfile', 'objective-c': 'objectivec', objc: 'objectivec'
};

export function escapeHtml(s: string): string {
  return String(s)
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
}

/** DOMPurify 白名单补充：GFM 待办 input、图片 loading、媒体属性。两端统一一份。 */
export const SANITIZE_CONFIG = {
  ADD_TAGS: ['input'],
  ADD_ATTR: ['type', 'checked', 'disabled', 'loading']
};

// ── 代码块图标（与站点 Icon.svelte 同一套 24 网格 stroke path）────────────────

const svg = (d: string) =>
  `<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="${d}" /></svg>`;

export const ICONS = {
  copy: svg('M9 9h10a1 1 0 0 1 1 1v10a1 1 0 0 1-1 1H9a1 1 0 0 1-1-1V10a1 1 0 0 1 1-1ZM5 15H4a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1h10a1 1 0 0 1 1 1v1'),
  check: svg('M20 6 9 17l-5-5'),
  alert: svg('M12 3 2 20h20L12 3ZM12 10v4M12 17h.01')
} as const;

// ── 注入式 renderer ──────────────────────────────────────────────────────────

export interface AttachmentLike {
  url: string;
  name: string;
  kind: string;
}

export interface RenderHooks {
  /** 站内绝对路径 → 可访问绝对地址（助手端拼 webBase，网站端可省）。 */
  resolveHref?: (href: string) => string;
  /** 文档内链：命中则返回一个可点击 href（助手端 `#wiki-<id>`）；返回 null 走普通链接。 */
  wikiLink?: (href: string) => { href: string; dataWikiId: string } | null;
  /** 附件判定（两端判定口径共用同一函数，这里只注入入口）。 */
  attachmentOf?: (href: string, label: string) => AttachmentLike | null;
  kindLabel?: (kind: string) => string;
  /** 普通外链是否新窗口打开：助手端 WebView 要 _blank，网站端公开页留当前窗口。 */
  externalLinkTarget?: boolean;
  /**
   * 附件卡片是否渲染成「不可导航」的 `<a>`：真实 href 搬进 `data-att-href`，
   * href 置 `#` 且不带 target。
   * 用途：桌面 WebView 里后端对附件一律 `Content-Disposition: attachment`，
   * WKWebView 对 `target="_blank"` 的导航决策早于 click 冒泡阶段的 preventDefault，
   * 结果是「弹窗开了、下载也走了」。让 href 本身无法导航才是根治。
   * 网站端公开页维持原样（普通浏览器的 preventDefault 可靠，且要保留右键另存）。
   */
  attachmentAsButton?: boolean;
  /** mermaid 代码块加 data-mermaid 属性，由调用方挂载渲染。 */
  mermaid?: boolean;
  /** 高亮器：返回 hljs 高亮后的 HTML body；调用方按需接 LANG_ALIAS。 */
  highlight: (text: string, lang: string) => string;
}

/** 生成 marked 的 renderer 对象（只覆盖 code / image / link 三种，其余走 marked 默认）。 */
export function makeRenderers(hooks: RenderHooks) {
  const resolve = hooks.resolveHref ?? ((h: string) => h);
  return {
    code({ text, lang }: { text: string; lang?: string }): string {
      const raw = (lang ?? '').trim().split(/\s+/)[0].toLowerCase();
      const body = hooks.highlight(text, raw);
      const label = escapeHtml(raw || 'text');
      const mermaidAttr = hooks.mermaid && raw === 'mermaid' ? ' data-mermaid' : '';
      return (
        `<div class="code-block"${mermaidAttr}><div class="code-block-head">` +
        `<span class="code-block-lang">${label}</span>` +
        `<button type="button" class="code-copy-btn" title="复制代码" aria-label="复制代码">${ICONS.copy}</button>` +
        `</div><pre><code class="hljs">${body}</code></pre></div>`
      );
    },
    image({ href, text }: { href?: string | null; text?: string | null }): string {
      const src = escapeHtml(resolve(href ?? ''));
      return `<img src="${src}" alt="${escapeHtml(text ?? '')}" loading="lazy" />`;
    },
    link(this: { parser: { parseInline(t: unknown[]): string } }, { href, text, title, tokens }: {
      href?: string | null; text?: string | null; title?: string | null; tokens?: unknown[];
    }): string {
      // marked 调用 renderer 时把 parser 绑到 this；用它递归渲染链接文字里的内嵌标记。
      const inner = tokens && this?.parser ? this.parser.parseInline(tokens) : escapeHtml(text ?? '');
      const clean = (href ?? '').trim();
      if (!clean) return inner;
      const wiki = hooks.wikiLink?.(clean);
      if (wiki) {
        return `<a href="${escapeHtml(wiki.href)}" data-wiki-id="${escapeHtml(wiki.dataWikiId)}">${inner}</a>`;
      }
      const url = resolve(clean);
      const info = hooks.attachmentOf?.(url, text ?? '');
      if (!info) {
        const titleAttr = title ? ` title="${escapeHtml(title)}"` : '';
        const targetAttr = hooks.externalLinkTarget ? ' target="_blank" rel="noreferrer"' : '';
        return `<a href="${escapeHtml(url)}"${titleAttr}${targetAttr}>${inner}</a>`;
      }
      const safe = escapeHtml(info.url);
      const label = hooks.kindLabel?.(info.kind) ?? '附件';
      if (info.kind === 'video') return `<figure class="pub-media"><video controls preload="metadata" src="${safe}"></video><figcaption>${inner}</figcaption></figure>`;
      if (info.kind === 'audio') return `<figure class="pub-media pub-media-audio"><audio controls preload="metadata" src="${safe}"></audio><figcaption>${inner}</figcaption></figure>`;
      if (info.kind === 'image') return `<img src="${safe}" alt="${escapeHtml(info.name)}" loading="lazy" />`;
      if (hooks.attachmentAsButton) {
        return `<a class="pub-att" href="#" data-att-href="${safe}" role="button"><span class="pub-att-kind">${escapeHtml(label)}</span><span class="pub-att-name">${inner}</span></a>`;
      }
      return `<a class="pub-att" href="${safe}" target="_blank" rel="noreferrer"><span class="pub-att-kind">${escapeHtml(label)}</span><span class="pub-att-name">${inner}</span></a>`;
    }
  };
}

/** 拼一个 hljs 高亮器：两端注入各自的 hljs 实例，别名表来自这里。 */
export function makeHighlighter(hljs: {
  getLanguage(name: string): unknown;
  highlight(text: string, opts: { language: string }): { value: string };
}) {
  return (text: string, raw: string): string => {
    const lang = LANG_ALIAS[raw] ?? raw;
    return lang && hljs.getLanguage(lang)
      ? hljs.highlight(text, { language: lang }).value
      : escapeHtml(text);
  };
}
