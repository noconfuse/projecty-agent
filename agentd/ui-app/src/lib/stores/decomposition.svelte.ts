// 拆需求拆解图的会话状态。
// AI 的 propose_decomposition 工具产出计划后**挂起**，ApprovalBar 弹出一张卡；
// 点「打开拆解图」把那份计划交给弹窗，人在图上改成员 / 依赖、保存回这里，
// 再由卡上的「确认建任务」落库、回调 onDone 把回执 resolve 给工具，模型才继续。
// 计划只在内存里，不建中间表。
//
// ⚠️ 三件事分开，别再混成一个函数（2026-11-23 用户报「弹窗里的取消/确认把外层卡也触发了」）：
//   · `open`      = 浮层开着没有（关浮层不动计划）
//   · `session`   = 这份计划还等着人拍板（保存改的是它，确认/取消才销毁它）
//   · `onDone`    = 拍板结果（只有确认建任务 / 取消才调）
// 以前「关浮层」= `session = null` ⇒ 只能顺手把 onDone 也调了，于是浮层上的按钮
// 事实上就是外层卡的按钮。现在浮层是**编辑器**，决策留在卡上。

import { api, type DecompPlan } from '$lib/api/client';
import { chat } from '$lib/stores/chat.svelte';
import { pushError } from '$lib/stores/errors.svelte';
import { toast } from '$lib/toast.svelte';

export interface DecompSession {
  plan: DecompPlan;
  projectKey: string;
  connection: string;
  /// 挂起的 approval id；落库成功后拿它 resolve 唤醒工具。
  approvalId: string;
  /// 落库成功回执（"已建 N 个任务 · 标签"）/ 取消时空串。
  onDone: (receipt: string) => void;
}

export const decomposition = $state<{ session: DecompSession | null; open: boolean }>({
  session: null,
  open: false
});

/// 正在落库（点一次「确认建 N 个任务」到后端回话之间）：卡上的按钮先禁用，防重复提交。
/// 失败会回到 false —— 卡留着，人能再点一次（见 `confirmDecomposition` 的 catch）。
export const decompositionBusy = $state({ value: false });

export function openDecomposition(session: DecompSession): void {
  decomposition.session = session;
  decomposition.open = true;
}

/// 卡上直接点「确认建 N 个任务」时用：把计划挂进 session 但**不打开浮层**。
/// （没打开过拆解图就没有 session，而确认那一步要读它 —— 以前这种点法是静默无效的。）
export function attachDecomposition(session: DecompSession): void {
  decomposition.session = session;
}

/// 只关浮层：计划、onDone 都留着 —— 人还要回卡上确认或取消。
export function closeDecomposition(): void {
  decomposition.open = false;
}

/// 再打开已经挂着的那份（卡上「打开拆解图」第二次点）。
export function showDecomposition(): void {
  if (decomposition.session) decomposition.open = true;
}

/// 人在图上改完点保存：把改后的计划写回待拍板的那一份（卡上的「建 N 个任务」跟着变）。
export function saveDecompositionPlan(plan: DecompPlan): void {
  if (decomposition.session) decomposition.session.plan = plan;
}

/// 这件事结束了（已建任务 / 已取消）：连同 onDone 一起清掉。
export function dropDecomposition(): void {
  decomposition.session = null;
  decomposition.open = false;
}

/** 卡上的「确认建 N 个任务」：把当前这份（可能已被编辑保存过的）计划落库。
 *  先建任务再唤醒工具 —— 工具被唤醒时才告诉模型「人确认了、任务已建」。
 *
 *  ⚠️ **失败 ≠ 取消**（2026-11-24 用户报「点确认建任务结果也是取消」）。
 *     以前这里 catch 里调 `onDone('')`，而空串在工具那边就是「人没确认、没建任何任务」——
 *     于是一次后端 403 / 502 / 网络抖动，在模型眼里都变成「用户主动放弃了这次拆解」，
 *     而且卡还被 drop 掉，人连重试的机会都没有。现在失败只报错、不动卡、不动 onDone：
 *     人看得见原因，可以再点一次，也可以显式点「取消」告诉助手不建了。 */
export async function confirmDecomposition(): Promise<boolean> {
  const s = decomposition.session;
  if (!s || decompositionBusy.value) return false;
  decompositionBusy.value = true;
  try {
    const r = await api.decompositionConfirm(
      s.connection,
      s.projectKey,
      s.plan,
      `decomp-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`,
      { threadId: chat.detail?.thread_id ?? '' }
    );
    const tasks = r.data?.tasks ?? [];
    const receipt = `已按你确认的计划建好 ${tasks.length} 个任务（${r.data.label}）`;
    toast('ok', receipt);
    s.onDone(receipt);
    dropDecomposition();
    return true;
  } catch (e) {
    const msg = e instanceof Error ? e.message : String(e);
    // 报错走 pushError（带关闭按钮的弹窗），别用 toast —— 一闪而过正是这次被误读成
    // 「我点了取消」的原因之一。
    // 空 period_ids 现在是合法的待办池，不再特殊提示「请为任务选择周期」。
    // 后端预检会把有问题的节点序号和原因写进 msg，这里照实转达即可。
    pushError('ui', `没有建任务：${msg}`, '卡还留着：可以再点一次，或点「取消」告诉助手不建了。');
    return false;
  } finally {
    decompositionBusy.value = false;
  }
}
