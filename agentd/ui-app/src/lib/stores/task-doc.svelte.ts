/**
 * 任务详情的**统一打开出口**（2026-11-18）。
 *
 * 之前任务详情散在六条链路里：列表点击 / 对话工具行 chip / 群会话 / 通知深链 /
 * 动态实体 / 搜索云端任务 —— 全都在右栏另开一个「浏览器」tab，带着地址栏、
 * 前进后退、控制台那一整套壳。任务跟知识库一样是「要盯着做」的东西，不该被
 * 浏览器 chrome 抢地方。现在统一收到右栏一个**独立的 taskdoc tab**：
 * 纯 iframe，用 `?embed=1` 裸壳聚焦任务（网页端 layout 跳过 AppShell，只剩详情本体），
 * 任务列表 tab 保持不动。
 *
 * ⚠️ 换票 + 拼 URL 收敛在 `lib/webopen.ts`：票只活 5 分钟、用一次即焚；api_key 不出后端。
 */
import { openTab } from './app.svelte';
import { layout } from './layout.svelte';
import { webUrlFor } from '$lib/webopen';

const TASK_KEY_RE = /^[A-Za-z][A-Za-z0-9_]*-\d+$/;

/**
 * 打开一条任务详情。key 不合法（不是 PJ-25 这种形状）返回 false、什么都不做，
 * 让调用方决定要不要回落到浏览器链路。
 *
 * 固定 tab id = `taskdoc`（单例）：点另一条任务只换 payload 导航，不开一堆 tab。
 */
export async function openTaskDoc(
  key: string,
  opts: { title?: string; focus?: string } = {}
): Promise<boolean> {
  const k = key.trim();
  if (!TASK_KEY_RE.test(k)) return false;
  // embed=1 → 网页端跳过 AppShell；comment= → 动态「写评论」那行能定位到那条评论。
  const focus = opts.focus?.trim();
  const q = `embed=1${focus ? `&comment=${encodeURIComponent(focus)}` : ''}`;
  let url: string;
  try {
    url = await webUrlFor(`/tasks/${k}?${q}`);
  } catch {
    // 换票失败（连不上服务器等）：不开空 tab，交给调用方/全局错误出口。
    return false;
  }
  openTab({
    id: 'taskdoc',
    kind: 'taskdoc',
    label: opts.title?.trim() || k,
    payload: url
  });
  if (!layout.rightOpen) layout.rightOpen = true;
  return true;
}

/**
 * `/tasks/<key>?comment=<id>` → 统一出口。
 * 同步返回「是不是任务路径」供调用方决定要不要回落浏览器链路（跟 `openWikiPath` 同契约）；
 * 换票是异步的，内部 fire-and-forget，失败交给 openTaskDoc 内的兜底。
 */
export function openTaskPath(path: string, label = ''): boolean {
  const qAt = path.indexOf('?');
  const idPart = qAt < 0 ? path : path.slice(0, qAt);
  const m = idPart.match(/^\/tasks\/([A-Za-z][A-Za-z0-9_]*-\d+)\/?$/);
  if (!m) return false;
  const focus = qAt < 0 ? '' : new URLSearchParams(path.slice(qAt + 1)).get('comment') ?? '';
  void openTaskDoc(m[1], { title: label, focus });
  return true;
}
