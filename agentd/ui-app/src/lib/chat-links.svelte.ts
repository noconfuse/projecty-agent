/**
 * 回答正文里站内链接的**统一接线**：agent 自己写 `[标题](/tasks/KEY)` /
 * `[标题](/wiki/UUID)` / `[标题](/fs/相对路径)`，后端 markdown 渲染成普通 `<a href>`，
 * 这里按点击命中的那一个锚点接到右栏对应面板。
 *
 * 识别出站内链接就 `preventDefault` / `stopPropagation` 消费掉这次点击，
 * 免得站内路径被当成 SvelteKit 路由跳走；外链不认，留原链路（app.html 的守卫）。
 * 出口各自处理失败提示 —— 越界的本地文件也消费点击，不能让浏览器跳走。
 * 内置会话 / 群会话 / 压缩摘要三处正文共用这一个函数。
 */
import { chatLinkFromClick, fsPathEscapes } from './taskRef';
import { openTaskPath } from './stores/task-doc.svelte';
import { openWikiPath } from './stores/wiki-doc.svelte';
import { openTab } from './stores/app.svelte';
import { layout } from './stores/layout.svelte';
import { activeWorkdir } from './stores/chat.svelte';
import { pathName, relFromWorkdir } from './fsPath';
import { toast } from './toast.svelte';

/**
 * 本地文件 ⇒ 右栏「工作区」tab。口径跟工具行那枚文件名按钮一致：
 * `/api/fs/*` 只收相对路径，绝对路径先剥 workdir 前缀；越界就明说，别静默没反应。
 * tab id 按相对路径固定：同一份文件在正文里被提到几次，点开都还是同一个 tab。
 */
function openLocalFile(path: string, label: string): void {
  const workdir = activeWorkdir();
  const rel = relFromWorkdir(path, workdir);
  if (rel === null || !workdir || fsPathEscapes(rel)) {
    toast('info', '这个文件在工作目录外，右栏预览打不开');
    return;
  }
  openTab({
    id: `files-${rel}`,
    kind: 'files',
    label: label || pathName(path) || path,
    payload: rel
  });
  if (!layout.rightOpen) layout.rightOpen = true;
}

/** 点击命中站内链接 ⇒ 拦下默认跳转、接到右栏；外链 / 普通文字什么都不做。 */
export function openChatLink(e: MouseEvent): void {
  const link = chatLinkFromClick(e);
  if (!link) return;
  if (link.kind === 'task') openTaskPath(link.path, link.label);
  else if (link.kind === 'wiki') openWikiPath(link.path, link.label);
  else openLocalFile(link.path, link.label);
  e.preventDefault();
  e.stopPropagation();
}
