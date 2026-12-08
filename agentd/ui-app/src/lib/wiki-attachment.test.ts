// 附件判定的回归防线：这份纯函数与网站端 `features/wiki/attachment-preview.ts` 同源，
// 改一端要同步另一端。锁住「站内附件一律认 / 站外只认带扩展名 / 扩展名从链接文字取」。
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { attachmentLinkOf, extOf, isWikiAttachmentHref, kindLabel } from './wiki-attachment.ts';

test('站内附件 URL 一律命中，类型从链接文字的扩展名推', () => {
  assert.equal(isWikiAttachmentHref('/api/v1/wiki/files/abc-123/content'), true);
  assert.equal(isWikiAttachmentHref('http://localhost:8080/api/v1/wiki/files/abc/content?x=1'), true);
  assert.equal(isWikiAttachmentHref('/api/v1/wiki/images/abc/content'), false);

  const pdf = attachmentLinkOf('/api/v1/wiki/files/abc/content', '季度报告.pdf');
  assert.equal(pdf?.kind, 'pdf');
  assert.equal(pdf?.name, '季度报告.pdf');

  // UUID 看不出类型、链接文字也没扩展名 ⇒ 仍是附件（卡片兜底「附件」）。
  const unknown = attachmentLinkOf('/api/v1/wiki/files/xyz/content', '奇怪的东西');
  assert.equal(unknown?.kind, 'unsupported');
});

test('站外链接只有路径或文字带可预览扩展名才算附件', () => {
  assert.equal(attachmentLinkOf('https://example.com/a.mp4', '演示')?.kind, 'video');
  assert.equal(attachmentLinkOf('https://example.com/report', '季度.pdf')?.kind, 'pdf');
  // 普通网页链接不能变卡片。
  assert.equal(attachmentLinkOf('https://example.com/docs', '文档'), null);
  // 非 http(s) scheme 不算。
  assert.equal(attachmentLinkOf('ftp://example.com/a.pdf', 'a.pdf'), null);
});

test('extOf 先剥 query/hash，kindLabel 与网站端口径一致', () => {
  assert.equal(extOf('a.PDF?token=1'), 'pdf');
  assert.equal(extOf('https://x/y/report.docx#p=2'), 'docx');
  assert.equal(extOf('noext'), '');
  assert.equal(kindLabel('docx'), 'Word');
  assert.equal(kindLabel('xlsx'), 'Excel');
  assert.equal(kindLabel('unsupported'), '附件');
});
