// 全局「等你答」队列：进程里**所有**还挂着等用户确认 / 等回答的条目，不分哪一条会话正被选中。
//
// ⚠️ 为什么要单独一份（2026-11-01）：`chat.detail.approvals` 只带**当前那一轮**的条目，
//    而「在等人答」这件事是全进程的 —— 用户在看别的会话、别的 hub 时，卡住的那一条
//    完全隐形（2026-10-26 用户：「在钉钉群里安排了任务，一直没回复，打开Projecty才发现原来在等授权」）。
//    所有卡都常驻等人、不判死，看不见只是暂时答不上，不会被自动拒绝。
//
// 轮询挂在全局常驻的 watcher 上（`stores/chat.svelte.ts` 的第 ④ 条），不挂在组件上：
// 胶囊画在哪、甚至左栏收起没画，都不该影响队列本身。
import type { PendingAsk } from '$lib/api/client';

/** 现在挂着等人答的条目（后端按「等最久的在前」排好序）。 */
export const pendingAsks = $state<{ items: PendingAsk[] }>({ items: [] });

/// 后端这一拍灌进队列：**整份替换**。
/// 条目会因为「答了 / 那一轮被停 / 请求方断开」而消失，只增不换就永远摘不掉死账。
export function ingestPendingAsks(live: PendingAsk[]) {
  pendingAsks.items = live;
}

/// 本地先摘掉一条：刚按下去的按钮不该等下一拍（2 秒）才从角标上掉下去。
export function dropPendingAsk(id: string) {
  pendingAsks.items = pendingAsks.items.filter((a) => a.id !== id);
}
