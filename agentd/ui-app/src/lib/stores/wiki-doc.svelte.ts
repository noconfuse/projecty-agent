/**
 * 知识库文档的**统一打开出口**。
 *
 * 之前文档会被三条互不相干的链路拉起：agent 写完文档自动开 browser tab、动态面板点实体、
 * 通知铃铛点深链 —— 全都在右栏另开一个「浏览器」页，和系统浏览器、知识库面板各占一套状态。
 * 现在都收到右栏「知识库」单例 tab：由 WikiPanel 订阅 `wikiDocOpen.current` 就地展开正文，
 * 预览/云端两态仍由知识库面板自己管，外部只说「打开哪篇、用哪态、定位到哪段」。
 *
 * ⚠️ 这里只做「导航请求」，不拉正文、不换免登录票据 —— 那些是 WikiPanel 的职责。
 */
import { openTab } from './app.svelte';
import { layout } from './layout.svelte';
import { wikiIdFromPath, WIKI_ID_RE } from '$lib/taskRef';

export type WikiDocMode = 'preview' | 'cloud';

export interface WikiDocOpenRequest {
  id: string;
  title?: string;
  mode: WikiDocMode;
  focus?: string;
  /** 单调递增：同一篇文档再次打开也要触发 WikiPanel 重新定位/重载。 */
  seq: number;
}

export const wikiDocOpen = $state<{ current: WikiDocOpenRequest | null }>({ current: null });

let seq = 0;

export function openWikiDoc(
  id: string,
  opts: { title?: string; mode?: WikiDocMode; focus?: string } = {}
): boolean {
  if (!WIKI_ID_RE.test(id)) return false;
  openTab({ id: 'wiki', kind: 'wiki', label: '知识库' });
  if (!layout.rightOpen) layout.rightOpen = true;
  wikiDocOpen.current = {
    id,
    title: opts.title?.trim() || undefined,
    mode: opts.mode ?? 'cloud',
    focus: opts.focus?.trim() || undefined,
    seq: ++seq
  };
  return true;
}

/**
 * 「这篇文档的正文变了，重新拉一次」—— 与打开请求**分开**的信号。
 *
 * 为什么不复用 openWikiDoc：那是一条「导航请求」（换文档/换态/定位），而这条只说
 * 「这篇正文变了、该重拉了」——不该把用户正在看的文档重新打开一遍、闪一次 loading。
 * 预览态是只读渲染、没有 WS，必须有人告诉它变；信号只带 id + 单调 seq：
 * 是否真的重拉、拉到后怎么更新，仍由 WikiPanel 一处决定（这里不做任何 IO）。
 */
export const wikiDocRefresh = $state<{ current: { id: string; seq: number } | null }>({
  current: null
});
let refreshSeq = 0;

export function refreshWikiDoc(id: string): void {
  if (!WIKI_ID_RE.test(id)) return;
  wikiDocRefresh.current = { id, seq: ++refreshSeq };
}

/** `/wiki/<uuid>?agentFocus=...` → 统一出口。非文档路径返回 false，交给原来的浏览器链路。 */
export function openWikiPath(path: string, label = ''): boolean {
  const id = wikiIdFromPath(path);
  if (!id) return false;
  const qAt = path.indexOf('?');
  const focus = qAt < 0 ? '' : new URLSearchParams(path.slice(qAt + 1)).get('agentFocus') ?? '';
  return openWikiDoc(id, { title: label, mode: 'cloud', focus });
}
