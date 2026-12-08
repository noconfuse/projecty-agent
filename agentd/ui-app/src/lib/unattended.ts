import type { UnattendedScope } from '$lib/api/client';

/// 「主动干活」能勾的那些活 —— key 就是 `UnattendedScope` 的布尔字段，顺序即界面顺序。
/// 任务 / 无人值守两个浮层都要它（一个算开着几项，一个画勾选清单）。
export type ScopeKey = 'todo' | 'active' | 'review' | 'mentions' | 'docs';

export const SCOPES: { key: ScopeKey; label: string; hint: string }[] = [
  { key: 'todo', label: '待办任务', hint: '推进到进行中 → 干完 → 提评审' },
  { key: 'active', label: '进行中的任务', hint: '直接接手干完 → 提评审' },
  { key: 'review', label: '我评审的任务', hint: '看变更 → 通过 / 打回并写理由' },
  { key: 'mentions', label: '任务里 @我', hint: '看要求 → 改 → 回评论' },
  { key: 'docs', label: '文档 @我 / 批注', hint: '改文档 / 回复批注' }
];

export const SETTLE_OPTIONS = [
  { value: '0', label: '不等' },
  { value: '1', label: '1 分钟' },
  { value: '5', label: '5 分钟' },
  { value: '15', label: '15 分钟' },
  { value: '30', label: '30 分钟' },
  { value: '60', label: '1 小时' }
];

/// 单轮时间上限。比冷静期多给几档长的 —— 大改动本来就要跑一阵。
export const MAX_RUN_OPTIONS = [
  { value: '0', label: '不限' },
  { value: '10', label: '10 分钟' },
  { value: '20', label: '20 分钟' },
  { value: '30', label: '30 分钟' },
  { value: '45', label: '45 分钟' },
  { value: '60', label: '1 小时' },
  { value: '120', label: '2 小时' }
];

export function enabledCount(s: UnattendedScope): number {
  return SCOPES.filter((x) => s[x.key]).length;
}
