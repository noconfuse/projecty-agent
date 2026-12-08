// 云端写权限的档位元数据（docs/36）。实体 × 动作配置表已撤销：
// 界面只有三档总闸，例外是门阀卡上按工具名记的，不在这里展开。
import type { CloudAccessConfig } from '$lib/api/client';

export const MODES = [
  { id: 'read_only' as const, label: '只读', hint: '云端写全部拒绝' },
  { id: 'guarded' as const, label: '受控', hint: '云端写先弹门阀确认' },
  { id: 'open' as const, label: '放开', hint: '不拦，直接落库' }
];

/** 把后端配置归一：档位非法回落受控，例外只留去重后的非空工具名。 */
export function normalizeCloudAccess(
  input: CloudAccessConfig | null | undefined
): CloudAccessConfig {
  const mode =
    input?.mode === 'read_only' || input?.mode === 'open' || input?.mode === 'guarded'
      ? input.mode
      : 'guarded';
  const tools = Array.isArray(input?.allowed_tools)
    ? [
        ...new Set(
          input.allowed_tools
            .filter((t): t is string => typeof t === 'string' && t.trim().length > 0)
            .map((t) => t.trim())
        )
      ]
    : [];
  return { mode, allowed_tools: tools };
}
