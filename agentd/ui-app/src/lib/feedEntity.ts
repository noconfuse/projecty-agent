// 「动态」tab 里一次 MCP 调用 / 一条云端变更 → Projecty网页端的**实体路径**。
//
// 为什么单独一层：`/api/feed` 送来的 `args` / `result` 是适配器**截断过的 JSON 预览串**
// （2000 / 600 字），不是完整对象；新建类工具（create_task / wiki_create）的实体标识只在
// result 里，写评论的 id 可能只在审计产物的 `detail.target_id` 里。把这些「从残缺文本里
// 认实体」的脏活收在一处，界面只管拿 path 去换票打开。
//
// ⚠️ 这里只产出**同源路径**（`/tasks/PJ-25`、`/wiki/<uuid>`、`/tasks/PJ-25?comment=<id>`），
//    不产出完整 URL：免登录票据、主题、网页端基址统一由 `webopen.ts::webUrlFor` 拼。
// ⚠️ 路径前缀跟后端 `/api/open-url` 的 `ENTITY_PATH_PREFIXES` 是同一份清单 —— 加新实体
//    类型时两边都要放行，否则「在Projecty里打开」会被后端挡掉。
import type { Artifact, ToolEvent } from '$lib/api/client';
import { toolBaseName } from '$lib/toolLabels';

export interface EntityTarget {
  /// 同源路径，可直接交给 `webUrlFor()`。
  path: string;
  /// 右栏浏览器 tab 上的短标题。
  label: string;
}

const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const TASK_KEY_RE = /^[A-Za-z][A-Za-z0-9_]*-\d+$/;
/// 跟 `agentd/src/ui.rs::ENTITY_PATH_PREFIXES` 对齐。
const ENTITY_PREFIXES = ['/tasks/', '/projects/', '/wiki/', '/departments/', '/manual/'];

// 从截断过的 JSON 预览串里取字段：实现挪到无 $lib 依赖的纯模块，动态那边的合成也能用。
// 这里保留 re-export，chat.svelte.ts 等老调用点不用改。
import { jsonField } from './json-field';
export { jsonField } from './json-field';

function objField(v: unknown, key: string): string {
  if (!v || typeof v !== 'object') return '';
  const x = (v as Record<string, unknown>)[key];
  return typeof x === 'string' ? x : '';
}

function first(isValid: (s: string) => boolean, ...vals: string[]): string {
  for (const v of vals) if (v && isValid(v)) return v;
  return '';
}

const asUuid = (s: string) => UUID_RE.test(s);
const asTaskKey = (s: string) => TASK_KEY_RE.test(s);
const asProjectKey = (s: string) => s.length > 0 && s.length < 64 && !asUuid(s);

function detailOf(a: Artifact): Record<string, unknown> {
  return (a.detail ?? {}) as Record<string, unknown>;
}

/** 任务短键：字段优先，其次从产物标题（「PJ-25 工时周报」）里抠。
 *  ⚠️ `runner.rs::ActivityRow` 把 `task_key` 取走合成了 label ⇒ `detail.task_key` 常常没有。 */
function taskKeyOf(args: string, result: string, changes: Artifact[]): string {
  const fromFields = first(
    asTaskKey,
    jsonField(args, 'task_key'),
    jsonField(result, 'task_key'),
    ...changes.map((a) => objField(detailOf(a), 'task_key')),
  );
  if (fromFields) return fromFields;
  for (const a of changes) {
    const m = String(a.label ?? '').match(/\b([A-Za-z][A-Za-z0-9_]*-\d+)\b/);
    if (m) return m[1];
  }
  return '';
}

/** 文档 UUID。`wiki_create` 的 result 里只有 `id`，仅 wiki 类工具才把它当文档 id。 */
function wikiIdOf(args: string, result: string, changes: Artifact[], wikiTool: boolean): string {
  return first(
    asUuid,
    jsonField(args, 'wiki_id'),
    jsonField(result, 'wiki_id'),
    wikiTool ? jsonField(result, 'id') : '',
    ...changes.filter((a) => a.target_type === 'wiki').map((a) => objField(detailOf(a), 'target_id')),
  );
}

function projectKeyOf(args: string, result: string, changes: Artifact[]): string {
  return first(
    asProjectKey,
    jsonField(args, 'project_key'),
    jsonField(result, 'project_key'),
    ...changes.map((a) => objField(detailOf(a), 'project_key')),
  );
}

/** 刚写的那条评论的 id：优先工具返回值，其次审计产物（`target_type=comment`）。 */
function commentIdOf(ev: ToolEvent | null, changes: Artifact[]): string {
  const fromResult = first(asUuid, jsonField(ev?.result, 'id'), jsonField(ev?.result, 'comment_id'));
  if (fromResult) return fromResult;
  for (const a of changes) {
    if (a.target_type !== 'comment') continue;
    const d = detailOf(a);
    const tid = first(asUuid, objField(d, 'target_id'), objField(d.output_snapshot, 'id'));
    if (tid) return tid;
  }
  return '';
}

/** MCP 结果里的 `url` 折成同源路径：host 一律丢掉（adapter 的 web_base 可能跟界面不同源），
 *  只留 pathname + query + hash；不在实体白名单里的一律不认。 */
function pathFromUrl(raw: string): string {
  if (!raw) return '';
  let path = raw;
  try {
    const u = new URL(raw, 'http://localhost');
    path = `${u.pathname}${u.search}${u.hash}`;
  } catch {
    /* 原文本来就是路径，照用 */
  }
  return ENTITY_PREFIXES.some((p) => path.startsWith(p)) ? path : '';
}

function labelOfPath(path: string): string {
  const p = path.split('?')[0].split('#')[0];
  if (p.startsWith('/tasks/')) {
    return `${decodeURIComponent(p.slice('/tasks/'.length))}${path.includes('comment=') ? ' · 评论' : ''}`;
  }
  if (p.startsWith('/wiki/')) return '文档';
  if (p.startsWith('/projects/')) return decodeURIComponent(p.slice('/projects/'.length).split('/')[0]);
  if (p.startsWith('/departments/')) return '部门';
  return 'Projecty';
}

function target(path: string): EntityTarget {
  return { path, label: labelOfPath(path) };
}

/** 一次调用（可带它挂着的云端变更）→ 该打开的实体；认不出来就 null，界面不画入口。 */
export function entityOf(ev: ToolEvent | null, changes: Artifact[] = []): EntityTarget | null {
  const tool = ev ? toolBaseName(ev.tool) : '';
  const args = String(ev?.args ?? '');
  const result = String(ev?.result ?? '');

  // ① 写评论 ⇒ 任务详情页 + `?comment=` 定位到刚写的那一条。
  //    没挂上调用的「孤儿变更」同理，否则它明明是评论却只能跳到任务首屏。
  if (tool === 'comment_task' || (!tool && changes.some((a) => a.target_type === 'comment'))) {
    const key = taskKeyOf(args, result, changes);
    if (key) {
      const cid = commentIdOf(ev, changes);
      return target(`/tasks/${key}${cid ? `?comment=${encodeURIComponent(cid)}` : ''}`);
    }
  }

  // ② 结果自带的 url（create_task / wiki_create / wiki_edit_content …）：
  //    新建类工具 args 里没有实体键，只有 result 有。列表/搜索类跳过 —— 它们 result 里
  //    是一堆实体，抠第一条会指向不相干的东西。
  if (tool && !/^(list_|search_|export_|import_)/.test(tool)) {
    const p = pathFromUrl(jsonField(result, 'url'));
    if (p) return target(p);
  }

  // ③ args / result 里的业务键。wiki 类工具优先认文档，其余先认任务。
  const wikiId = wikiIdOf(args, result, changes, tool.startsWith('wiki_'));
  const taskKey = taskKeyOf(args, result, changes);
  const projectKey = projectKeyOf(args, result, changes);
  if (tool.startsWith('wiki_') && wikiId) return target(`/wiki/${wikiId}`);
  if (taskKey) return target(`/tasks/${taskKey}`);
  if (wikiId) return target(`/wiki/${wikiId}`);
  if (projectKey) return target(`/projects/${projectKey}`);

  // ④ 只剩产物（没挂上任何调用的那条变更）⇒ 按 `target_type` 兜底。
  for (const a of changes) {
    const d = detailOf(a);
    const tid = objField(d, 'target_id');
    const pk = objField(d, 'project_key');
    switch (a.target_type) {
      case 'wiki':
        if (asUuid(tid)) return target(`/wiki/${tid}`);
        break;
      case 'comment': {
        const key = taskKeyOf('', '', changes);
        if (key) return target(`/tasks/${key}${asUuid(tid) ? `?comment=${encodeURIComponent(tid)}` : ''}`);
        break;
      }
      case 'project':
        if (pk) return target(`/projects/${pk}`);
        break;
      case 'department':
        if (asUuid(tid)) return target(`/departments/${tid}`);
        break;
      case 'milestone':
        if (pk) return target(`/projects/${pk}/milestones`);
        break;
      case 'period':
        if (pk) return target(`/projects/${pk}/periods`);
        break;
      default: {
        const key = taskKeyOf('', '', changes);
        if (key) return target(`/tasks/${key}`);
      }
    }
  }
  return null;
}
