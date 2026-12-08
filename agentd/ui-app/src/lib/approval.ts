// 「这张卡是什么」+ 常驻等待文案。
//
// 两处要用：输入框上方那张「等你答话」卡（`ApprovalBar`）和左栏那枚全局队列
// （`PendingChip`）—— 措辞只在这一份里写。
//
// 2026-11-25 用户拍板：所有授权卡 / 选项卡一律常驻等人，没有倒计时、不判死。

// ── 这张卡**是什么**：判断只写在这一处 ──────────────────────────────────
//
// ⚠️ 为什么收敛（2026-11-24 用户：「这个角标不是仅仅是对真正的选项卡和授权逻辑的 UI 体现吗？
//    它不应该有自己的逻辑吧」）：以前 `ApprovalBar` 和 `PendingChip` 各写一份
//    `isAsk = !!a.options?.length`，结果拆解图卡（`options` 为空、只有 `plan`）在左栏
//    被当成**确认框** —— 画上时钟、「等你回答」和「拒绝 / 允许」两个按钮，而那个「拒绝」
//    对拆解图就是 `approvalResolve(id,false)` = 空串 = 取消。一处判断、两处用，改一处就够。
//
// 三类的差别只决定**界面画什么**，不决定权限；三类都常驻等人、都没有倒计时：
//   · `confirm` 确认框：允许 / 拒绝
//   · `ask`     问答题：选一个选项（或「其他…」）
//   · `decomp`  拆解图：决策在卡上的「打开拆解图 → 确认建 N 个任务」
export type PendingKind = 'confirm' | 'ask' | 'decomp';

export function cardKind(a: {
  kind?: string | null;
  options?: unknown[] | null;
  plan?: unknown;
}): PendingKind {
  // 拆解图卡以 `kind` 为准；`plan` 是兜底（字段缺失的老快照也认得出它带的是整份计划）
  if (a.kind === 'decomposition') return 'decomp';
  // 云端门阀 / ACP 权限是「常驻等人」的题卡，即使老快照没带 options，
  // 也绝不能掉进 confirm 分支去画「允许 / 拒绝」二选一。
  if (
    a.kind === 'cloud_write' ||
    a.kind === 'acp_permission' ||
    a.kind === 'acp_elicitation'
  ) {
    return 'ask';
  }
  if (a.options && a.options.length > 0) return 'ask';
  if (a.plan) return 'decomp';
  return 'confirm';
}

/// 三类共用的常驻等待文案（底行左侧）。
export const KIND_LABEL: Record<PendingKind, string> = {
  confirm: '等你批准',
  ask: '等你回答',
  decomp: '等你确认'
};
