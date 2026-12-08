// 「复制成功打勾 1.5 秒」的共用回显 —— 对话流（`ChatPanel`）和群会话（`BotTimeline`）
// 各有一处复制按钮，规则只有这一份：写剪贴板 → 记住是哪个 key → 1.5 秒后自己复位。
//
// ⚠️ 别在组件里再各写一套 `copiedKey` / `copiedTimer`：两边时长不一样，
//    用户会以为一边复制成了、另一边没成。
// ⚠️ 必须是 `.svelte.ts` 才能用 runes。

import { pushError } from '$lib/stores/errors.svelte';

const FLASH_MS = 1500;

export function createCopyFeedback() {
  let key = $state<string | null>(null);
  let timer: ReturnType<typeof setTimeout> | null = null;

  async function copy(k: string, text: string) {
    if (!text.trim()) return;
    try {
      await navigator.clipboard.writeText(text);
      key = k;
      if (timer) clearTimeout(timer);
      timer = setTimeout(() => (key = null), FLASH_MS);
    } catch (e) {
      pushError('ui', `复制失败：${e instanceof Error ? e.message : String(e)}`);
    }
  }

  /** 组件卸载时清掉待触发的复位（`onDestroy(() => copied.dispose())`）。 */
  function dispose() {
    if (timer) clearTimeout(timer);
  }

  return {
    /** 刚复制成功的那个 key（模板里比对是否显示对勾）。 */
    get key() {
      return key;
    },
    copy,
    dispose
  };
}
