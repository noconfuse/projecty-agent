// 「允许完全访问」那枚风险确认弹窗 —— 两处入口共用一份清单（一处改了另一处跟着变）：
//   · 输入框底栏的会话开关（`PermissionChip.svelte` 的「本机文件」那组）
//   · 定时任务 / 机器人的权限下拉（`AccessSelect.svelte`）
//
// ⚠️ 清单必须跟后端两张表一字不差：`assistant::local::Access` 的三档表和
//    `assistant::approval` 模块头那张「只在几件事上问」。后端多拦一类风险，这里就得
//    多列一条 —— 漏了就是「用户以为只放开了路径，其实连删文件都不问了」。
import { askRisk, type RiskItem } from '$lib/dialog.svelte';

/**
 * 放开的是哪几件事。`tail` = 这一处**默认档碰上了会怎样**：
 * 有人守着的会话是「不再询问」，定时任务 / 群里派活没人可问 ⇒ 那一类操作本来会被
 * 「直接拒绝」—— 同一个动作，两种下场，措辞跟着场景走。
 */
export function fullAccessItems(tail: '询问' | '拒绝'): RiskItem[] {
  return [
    { icon: 'shield', label: '敏感文件', note: `.env、私钥、.pem 这类文件直接读，不再${tail}` },
    { icon: 'folder', label: '目录外路径', note: `工作目录以外的文件也能读写，不再${tail}` },
    {
      icon: 'trash',
      label: '删文件 / 丢改动',
      note: `rm、git restore、git reset --hard 这类直接执行，不再${tail}`
    }
  ];
}

/**
 * 弹「确认允许完全访问？」。`lead` = 这一处的主语（会话 / 这条任务），`tail` 见上。
 * 返回 true 才该把档位真的放开。
 *
 * 命令（`run_command`）和联网在默认权限下本来就能做，这一档只是不再拦那几种询问
 * —— 别在文案里写成「开启后才能跑命令 / 才能上网」。
 */
export function confirmFullAccess(lead: string, tail: '询问' | '拒绝'): Promise<boolean> {
  return askRisk({
    title: '确认允许完全访问？',
    lead,
    items: fullAccessItems(tail),
    ackLabel: '我已了解风险，并对自己的数据安全负责',
    ok: '允许完全访问'
  });
}
