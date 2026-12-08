// 终端拖拽落点 —— **只此一份**，`ExecTerm`（对话里的执行终端）与 `TermPanel`
// （右栏独立 shell）都调这里。
//
// 2026-10-24 用户：「把任务/文件/目录/待处理事件拖进终端输入框没有反应」——
// CLI 会话里 `Composer` 被 `isCliThread` 换成一句提示，中栏只剩终端，而终端原来
// **没有任何 `ondragover` / `ondrop`**：拖过去当然什么都不发生（而且不 `preventDefault`
// 的话，桌面文件会被浏览器直接打开）。
//
// 折成的文字跟输入框（`Composer.buildFromDom`）同一套口径，别另起一套：
//   任务 → `任务 KEY（标题）`；文件/目录 → 相对工作目录的路径；通知 → `任务 KEY` 或摘要。
// 桌面文件只能先落到工作目录（浏览器只给内容不给路径），再打相对路径。

import { api } from '$lib/api/client';
import { readDrag, dragCache, endDrag } from '$lib/chips.svelte';
import { pushError } from '$lib/stores/errors.svelte';

/// 这个拖拽接不接：自家 MIME（任务 / 文件 / 通知）或桌面文件。
/// ⚠️ 调用方还要自己判断「终端是不是活的」—— 死终端没有地方写。
export function acceptsTermDrag(e: DragEvent): boolean {
  const types = e.dataTransfer?.types;
  if (!types) return false;
  if (types.includes('Files')) return true;
  return types.some((t) => t.startsWith('application/x-projecty-'));
}

/// 拖拽 payload ⇒ 写进终端的文字（口径见文件头）。
export function textOfDrag(type: string, p: Record<string, unknown>): string {
  if (type === 'task') {
    const key = String(p.taskKey ?? p.task_key ?? '');
    const title = String(p.title ?? '');
    return key ? `任务 ${key}${title ? `（${title}）` : ''}` : title;
  }
  if (type === 'file') return String(p.rel ?? p.name ?? '');
  if (type === 'notif') {
    const key = String(p.task_key ?? '');
    return key ? `任务 ${key}` : String(p.summary ?? '');
  }
  if (type === 'wiki') {
    // 整篇引用：与 chips.wikiBlock 同一口径（无 text ⇒ 让模型自己读全文）。
    const id = String(p.id ?? p.wiki_id ?? '');
    const title = String(p.title ?? '');
    if (!id) return '';
    return `[知识库文档] ${title || id} (wiki_id: ${id})：用 wiki_read_content 读全文了解内容`;
  }
  return '';
}

/// 处理一次 drop：把内容写进终端。
///
/// `send` = 往 PTY 写一段字符串（各终端自己的实现：都是 `ws.send(TextEncoder().encode(s))`）。
/// `workdir` = 桌面文件落盘的位置（空 ⇒ 桌面文件这条只报一句，自家 payload 照常写）。
///
/// ⚠️ 尾随一个空格：拖完还能接着打自己的话（输入框里的 chip 后面也垫了一个）。
export async function dropToTerm(
  e: DragEvent,
  send: (s: string) => void,
  workdir: string
): Promise<void> {
  const dragged = readDrag(e.dataTransfer, dragCache.payload);
  endDrag();
  if (dragged) {
    const text = textOfDrag(dragged.type, dragged.payload).trim();
    if (text) send(`${text} `);
    return;
  }
  // 桌面拖进来的真文件：浏览器只给内容不给路径 ⇒ 先落到工作目录，再把相对路径打进去
  const files = [...(e.dataTransfer?.files ?? [])];
  if (!files.length) return;
  if (!workdir) {
    pushError('ui', '这个员工没配工作目录，文件没地方落');
    return;
  }
  try {
    const r = await api.fsUpload(workdir, files);
    const text = (r.saved ?? []).map((s) => s.path).join(' ');
    if (text) send(`${text} `);
  } catch (err) {
    pushError('ui', `文件没传上去：${err instanceof Error ? err.message : String(err)}`);
  }
}
