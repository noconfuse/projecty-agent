/**
 * 把 agent 的 wiki **写**工具事件补成「动态」面板的一行变更。
 *
 * 为什么需要：wiki_edit_content 走 CRDT 协作通道，后端刻意不写 operation_logs
 * （人在网页端持续敲字每 5s 落库一次，全记会把动态刷爆），所以 `/api/feed` 的
 * `items` 里没有它。面板只看 items 就会把「改了文档」这一轮读成「没有改动任何数据」。
 *
 * 这里从工具事件自己带的信息（args 里就有 old_string/new_string）合成一条 Artifact，
 * 让现有的实体卡 / diff 两列 / 「在Projecty里打开」全部复用同一套渲染 —— 不改后端、
 * 不引入第二套展示。真实 feed 已经有这条文档的变更卡时不重复摆。
 */
import type { Artifact, ToolEvent } from './api/types';
import { jsonField } from './json-field.ts';

const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
/// 一行 diff 的截断长度：工具事件的 args 本来就是截断预览，长正文不撑爆面板。
const CLIP = 240;

function clip(s: string): string {
  const t = String(s ?? '').trim();
  return t.length > CLIP ? `${t.slice(0, CLIP)}…` : t;
}

const WIKI_ACTION: Record<string, string> = {
  wiki_edit_content: 'wiki:update',
  wiki_write_content: 'wiki:update',
  wiki_create: 'wiki:create',
  wiki_update_title: 'wiki:update'
};

function wikiIdOf(e: ToolEvent): string {
  const args = String(e.args ?? '');
  const result = String(e.result ?? '');
  let id = jsonField(args, 'wiki_id');
  if (!UUID_RE.test(id)) {
    const fromUrl = result.match(/\/wiki\/([0-9a-f-]{36})/i);
    id = fromUrl?.[1] ?? jsonField(result, 'wiki_id');
    if (!UUID_RE.test(id) && e.tool === 'wiki_create') id = jsonField(result, 'id');
  }
  return UUID_RE.test(id) ? id : '';
}

function targetIdOf(a: Artifact): string {
  const d = a.detail;
  return d && typeof d === 'object' ? String((d as Record<string, unknown>).target_id ?? '') : '';
}

/** 一条写工具事件 → 一条变更行；读工具 / 失败 / 认不出文档 id 的返回 null。 */
export function wikiToolArtifact(e: ToolEvent): Artifact | null {
  const action = WIKI_ACTION[e.tool];
  if (!action || e.is_error) return null;
  const id = wikiIdOf(e);
  if (!id) return null;

  const args = String(e.args ?? '');
  const result = String(e.result ?? '');
  const title = clip(jsonField(args, 'title') || jsonField(result, 'title'));
  const a: Artifact = {
    id: `wiki-tool-${e.id}`,
    at: e.at,
    action,
    target_type: 'wiki',
    label: title || '文档',
    detail: { target_id: id }
  };

  if (e.tool === 'wiki_edit_content') {
    const before = jsonField(args, 'old_string');
    const after = jsonField(args, 'new_string');
    if (before || after) {
      // diffRows 认 "前 → 后"，和审计产物 diff_display 同一口径。
      a.detail!.diff_display = [{ label: '正文段落', value: `${clip(before)} → ${clip(after)}` }];
    } else {
      a.human_summary = '改了文档段落';
    }
  } else if (e.tool === 'wiki_write_content') {
    a.human_summary = '整篇写入';
  } else if (e.tool === 'wiki_create') {
    a.human_summary = '新建文档';
  } else {
    a.human_summary = title ? `标题改为 ${title}` : '改了文档标题';
  }
  return a;
}

/** 同一轮的合成 + 去重：真实 feed 已经有这篇文档的变更卡时，不重复摆一张。 */
export function wikiToolArtifacts(events: ToolEvent[], real: Artifact[]): Artifact[] {
  const realIds = new Set(real.filter((a) => a.target_type === 'wiki').map(targetIdOf));
  const seen = new Set<string>();
  const out: Artifact[] = [];
  for (const e of events) {
    if (seen.has(e.id)) continue;
    const a = wikiToolArtifact(e);
    if (!a || realIds.has(targetIdOf(a))) continue;
    seen.add(e.id);
    out.push(a);
  }
  return out;
}
