// 共享渲染内核的回归防线：两端（网站端 PublicMarkdown / 助手端 WikiMarkdown）走同一份
// markdown → HTML 规则。锁住三件事：不提供 inline HTML 复原（正文只认 markdown 原生语义）、
// 两端 code/image/link 渲染一致、别名表与消毒配置是单一来源。
import { test } from 'node:test';
import assert from 'node:assert/strict';
import * as core from './core.ts';
import { makeRenderers, makeHighlighter, LANG_ALIAS, SANITIZE_CONFIG, escapeHtml } from './core.ts';

test('内核不提供 inline HTML 复原入口：正文只认 markdown 原生语义', () => {
  // 曾有过 normalizeInlineHtml（把实体化 <span style> 复原成真标签），它只让阅读态单方面
  // 好看、与 Crepe 编辑态不一致。2026-11-18 移除；这条守卫防止以后又从渲染侧兜底。
  assert.equal('normalizeInlineHtml' in core, false);
});

test('两端注入不同钩子，核心 code/image/link 输出一致；wiki 内链只在助手端改写', () => {
  const hljs = { getLanguage: () => undefined, highlight: ({ }, o: { language: string }) => ({ value: o.language }) };
  const highlight = makeHighlighter(hljs);
  const shared = makeRenderers({ highlight });
  const desktop = makeRenderers({
    highlight,
    resolveHref: (h) => `https://web.local${h}`,
    wikiLink: (h) => {
      const m = h.match(/^\/wiki\/([0-9a-f-]{36})/i);
      return m ? { href: `#wiki-${m[1]}`, dataWikiId: m[1] } : null;
    }
  });

  const code = { text: 'x=1', lang: 'py' };
  assert.equal(shared.code(code), desktop.code(code)); // LANG_ALIAS py→python，高亮钩子相同
  const img = { href: '/img/a.png', text: '图' };
  assert.match(shared.image(img), /src="\/img\/a.png"/);
  assert.match(desktop.image(img), /src="https:\/\/web.local\/img\/a.png"/);

  const id = '01a1dd34-c9f5-7cc2-a1b1-558e6ef3f548';
  const wikiLink = { href: `/wiki/${id}`, text: '文档', tokens: [], parser: { parseInline: () => '文档' } };
  // 网站端外链不开新窗口（externalLinkTarget 默认 false），助手端开 —— 平台差异走钩子。
  assert.equal(shared.link.call({ parser: wikiLink.parser }, wikiLink), `<a href="/wiki/${id}">文档</a>`);
  const rewritten = desktop.link.call({ parser: wikiLink.parser }, wikiLink);
  assert.match(rewritten, /data-wiki-id="01a1dd34/);
  assert.match(rewritten, /href="#wiki-01a1dd34/);
});

test('桌面端附件卡片不可导航：href 置 #、真地址进 data-att-href、无 target', () => {
  const hljs = { getLanguage: () => undefined, highlight: ({ }, o: { language: string }) => ({ value: o.language }) };
  const highlight = makeHighlighter(hljs);
  const attachmentOf = (h: string, label: string) =>
    h.includes('/wiki/files/') ? { url: h, name: label, kind: 'pdf' } : null;
  const card = { href: '/api/v1/wiki/files/abc/content', text: '报告.pdf', tokens: [], parser: { parseInline: () => '报告.pdf' } };

  const web = makeRenderers({ highlight, attachmentOf, kindLabel: () => 'PDF' });
  const webHtml = web.link.call({ parser: card.parser }, card);
  assert.match(webHtml, /href="\/api\/v1\/wiki\/files\/abc\/content"/);
  assert.match(webHtml, /target="_blank"/);

  const desktop = makeRenderers({ highlight, attachmentOf, kindLabel: () => 'PDF', attachmentAsButton: true });
  const html = desktop.link.call({ parser: card.parser }, card);
  assert.match(html, /href="#"/);
  assert.match(html, /data-att-href="\/api\/v1\/wiki\/files\/abc\/content"/);
  assert.doesNotMatch(html, /target=/); // 没 target ⇒ WKWebView 不会提前导航触发下载
  assert.match(html, /role="button"/);
});

test('别名表与消毒配置是单一来源', () => {
  assert.equal(LANG_ALIAS.ts, 'typescript');
  assert.equal(LANG_ALIAS.sh, 'bash');
  assert.deepEqual([...SANITIZE_CONFIG.ADD_TAGS], ['input']);
  assert.ok(SANITIZE_CONFIG.ADD_ATTR.includes('loading')); // 助手端要的，收敛后网站端也统一拿到
  assert.equal(escapeHtml('<a "x">'), '&lt;a &quot;x&quot;&gt;');
});
