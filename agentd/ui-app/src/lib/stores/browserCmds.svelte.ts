// 助手 `browser_probe` 的待办队列（右侧浏览器那一页要替它看一眼）。
//
// ⚠️ 队列为什么不在 BrowserPanel 里：面板只在「那个 tab 挂着」时才挂载，而这条指令**必须有人接**
//    —— 没人接就等于工具干等到超时。所以轮询放在全局常驻的 watcher 里（`stores/chat.svelte.ts`），
//    这里只存事实，谁正开着那一页谁来认领（`claimBrowserCmd`）。
// ⚠️ `GET /api/browser/cmds` **不取走**（后端还挂在通道上等回话），所以去重靠界面自己：
//    `claimed` 记下领走的 id，别再执行第二遍；后端不再返回它就忘掉它。
import type { BrowserCmd } from '$lib/api/client';

/** 现在挂着等回话、还没被任何 tab 领走的指令。 */
export const browserCmds = $state<{ items: BrowserCmd[] }>({ items: [] });

const claimed = new Set<string>();

/// 后端这一拍的列表刷进队列。返回**这一拍新出现的**指令（调用方据此把那一页的 tab 开出来）。
export function ingestBrowserCmds(live: BrowserCmd[]): BrowserCmd[] {
  const ids = new Set(live.map((c) => c.id));
  for (const id of [...claimed]) if (!ids.has(id)) claimed.delete(id);
  const known = new Set(browserCmds.items.map((c) => c.id));
  const fresh = live.filter((c) => !known.has(c.id) && !claimed.has(c.id));
  // 后端撤单的（工具超时 / 这一轮被停）顺手摘掉，别留一条没人收的死账。
  browserCmds.items = [...browserCmds.items.filter((c) => ids.has(c.id)), ...fresh];
  return fresh;
}

/// 某个 tab 认领这条（同一时刻只会有一个 tab 的地址对得上）。已认领 ⇒ 返回 false。
export function claimBrowserCmd(id: string): boolean {
  if (claimed.has(id)) return false;
  claimed.add(id);
  browserCmds.items = browserCmds.items.filter((c) => c.id !== id);
  return true;
}

/// 交完活（成功或失败都要交）：`claimed` 交给下一拍的 `ingestBrowserCmds` 去清。
export function settleBrowserCmd(id: string) {
  browserCmds.items = browserCmds.items.filter((c) => c.id !== id);
}
