/**
 * wiki 正文里点附件卡片时的**唯一弹窗出口**。
 *
 * 不新开 tab：附件走 agentd 的 wiki 附件预览代理（复用工作区的 `files::preview`
 * 管线），弹窗由页面顶层挂一次，避免被 WikiPanel 的 overflow / 过渡裁掉。
 */
import { attachmentLinkOf, isWikiAttachmentHref, type PreviewKind } from '$lib/wiki-attachment';

export interface WikiAttachmentTarget {
  id: string;
  name: string;
  kind: PreviewKind;
  /** 原 markdown 链接，给「下载原文件」拼绝对地址用。 */
  href: string;
}

export const wikiAttachmentPreview = $state<{ current: WikiAttachmentTarget | null }>({
  current: null
});

const FILE_ID_RE = /\/api\/v1\/wiki\/files\/([0-9a-f-]{36})\/content/i;

/** 只接站内 wiki 附件；其它链接照旧走 `<a target="_blank">`。 */
export function openWikiAttachment(href: string, label: string): boolean {
  if (!isWikiAttachmentHref(href)) return false;
  const id = FILE_ID_RE.exec(href)?.[1];
  if (!id) return false;
  const link = attachmentLinkOf(href, label);
  wikiAttachmentPreview.current = {
    id,
    name: link?.name ?? '附件',
    kind: link?.kind ?? 'unsupported',
    href
  };
  return true;
}

export function closeWikiAttachment(): void {
  wikiAttachmentPreview.current = null;
}
