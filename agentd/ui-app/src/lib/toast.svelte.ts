// 顶部居中一闪而过的小提示（「已保存」「已切换到 Cursor」这类）。
//
// ⚠️ 必须是 `.svelte.ts` 才能用 runes。
// 与 `errors.svelte.ts` 的分工：那边是**出错**的**唯一**出口（居中弹窗 + 关闭按钮，
// 要人去点），这边只管**成了 / informational** 的一句轻提示 —— 几秒自己消失。
// ⚠️ **报错别用 toast**：`ToastKind` 里已经没有 `'err'`（2026-10-23 用户：统一用带
// 关闭按钮的弹窗），报错一律 `pushError()`。

export type ToastKind = 'ok' | 'info';

export interface Toast {
  id: number;
  kind: ToastKind;
  text: string;
  /** 正在退场（120ms 的淡出 + 上移），演完才真正从列表里摘掉。 */
  leaving?: boolean;
}

let seq = 0;

export const toasts = $state<{ list: Toast[] }>({ list: [] });

const TTL_MS = 2600;
/** 必须跟 `desktop.css` 里 `.pj-out-pop` 的时长一致，否则要么被截断要么留个空窗。 */
const EXIT_MS = 120;

/// 弹一条轻提示（成功 / 信息）。报错走 `pushError`，不在这儿。
export function toast(kind: ToastKind, text: string) {
  const id = ++seq;
  toasts.list.push({ id, kind, text });
  // 最多 4 条 —— 多了堆成一座塔（超出的那条直接走退场，不硬切）
  if (toasts.list.length > 4) dismissToast(toasts.list[0].id);
  setTimeout(() => dismissToast(id), TTL_MS);
}

/// 先标记退场再摘除 —— Svelte 没有出场过渡（故意不用 `transition:`，见 desktop.css），
/// 退场靠这个延迟卸载。
export function dismissToast(id: number) {
  const t = toasts.list.find((x) => x.id === id);
  if (!t || t.leaving) return;
  t.leaving = true;
  setTimeout(() => {
    toasts.list = toasts.list.filter((x) => x.id !== id);
  }, EXIT_MS);
}
