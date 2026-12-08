/**
 * wiki 文档里「附件链接」的预览判定 —— 与网站端 `features/wiki/attachment-preview.ts`
 * 同源移植（纯函数，两端判定口径必须一致，否则同一篇文档在桌面和网页长得不一样）。
 *
 * 编辑器插入附件时写裸 markdown 链接 `[文件名](/api/v1/wiki/files/{id}/content)`，
 * URL 里是 UUID 看不出类型，只能从链接文字的扩展名推。
 *
 * ⚠️ 桌面端特有：`href` 可能是站内相对路径（`/api/v1/...`），WebView 的 origin 不是
 *    Projecty Web 后端，相对路径会打到 agentd 本地 ⇒ 渲染层要用 `webBase()` 拼成绝对地址。
 *    这里只判定「是不是附件、属于哪一类」，拼地址交给调用方。
 */

export type PreviewKind =
  | 'image' | 'pdf' | 'html' | 'docx' | 'xlsx' | 'csv'
  | 'audio' | 'video' | 'text' | 'markdown' | 'unsupported';

export type AttachmentLink = { url: string; name: string; kind: PreviewKind };

const KIND_BY_EXT: Record<string, PreviewKind> = {
  pdf: 'pdf', docx: 'docx', xlsx: 'xlsx', html: 'html', htm: 'html', xhtml: 'html',
  md: 'markdown', markdown: 'markdown', mdown: 'markdown',
  png: 'image', jpg: 'image', jpeg: 'image', gif: 'image', webp: 'image',
  bmp: 'image', avif: 'image', svg: 'image', ico: 'image',
  mp3: 'audio', wav: 'audio', ogg: 'audio', oga: 'audio', m4a: 'audio',
  aac: 'audio', flac: 'audio', opus: 'audio', weba: 'audio',
  mp4: 'video', m4v: 'video', webm: 'video', ogv: 'video', mov: 'video', mkv: 'video',
  txt: 'text', log: 'text', csv: 'csv', tsv: 'csv', json: 'text', xml: 'text',
  yaml: 'text', yml: 'text', ini: 'text', conf: 'text', sql: 'text',
  sh: 'text', py: 'text', js: 'text', ts: 'text', css: 'text', rs: 'text',
  go: 'text', java: 'text', c: 'text', cpp: 'text', h: 'text'
};

/** 取扩展名（小写、不含点）；先剥 query/hash。 */
export function extOf(value: string): string {
  const clean = value.split(/[?#]/)[0];
  const base = clean.slice(clean.lastIndexOf('/') + 1);
  const dot = base.lastIndexOf('.');
  return dot > 0 ? base.slice(dot + 1).toLowerCase() : '';
}

/** 站内附件 URL：/api/v1/wiki/files/{id}/content。相对与绝对都认。 */
export function isWikiAttachmentHref(href: string): boolean {
  return /\/api\/v1\/wiki\/files\/[^/?#]+\/content(?:[?#]|$)/.test(href);
}

export function attachmentLinkOf(href: string, label: string): AttachmentLink | null {
  const text = label.trim();
  if (!href) return null;
  if (isWikiAttachmentHref(href)) {
    const name = text || '附件';
    return { url: href, name, kind: KIND_BY_EXT[extOf(name)] ?? KIND_BY_EXT[extOf(href)] ?? 'unsupported' };
  }
  if (!/^https?:\/\//i.test(href)) return null;
  let path = href;
  try { path = new URL(href).pathname; } catch { /* 原串兜底 */ }
  const kind = KIND_BY_EXT[extOf(path)] ?? KIND_BY_EXT[extOf(text)];
  if (!kind) return null;
  const fallback = decodeURIComponent(path.slice(path.lastIndexOf('/') + 1)) || '附件';
  return { url: href, name: text || fallback, kind };
}

export function kindLabel(kind: PreviewKind): string {
  switch (kind) {
    case 'image': return '图片';
    case 'pdf': return 'PDF';
    case 'html': return 'HTML';
    case 'docx': return 'Word';
    case 'xlsx': return 'Excel';
    case 'csv': return 'CSV';
    case 'audio': return '音频';
    case 'video': return '视频';
    case 'markdown': return 'Markdown';
    case 'text': return '文本';
    default: return '附件';
  }
}
