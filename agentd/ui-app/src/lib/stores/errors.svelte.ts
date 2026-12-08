// 全局错误收口。三层兜底(组件边界 / window.onerror / unhandledrejection) + 界面操作失败
// 都往这里塞，由 ErrorOverlay 居中弹窗统一展示 —— 不让任何崩溃变成白屏或 500。
//
// ⚠️ 必须是 `.svelte.ts` 才能用 runes。

export interface AppError {
  id: number;
  // 来源:boundary(组件树) / window(同步全局) / promise(未处理的 Promise) / route(SvelteKit) / run(执行失败) / ui(界面操作失败)
  source: 'boundary' | 'window' | 'promise' | 'route' | 'run' | 'ui';
  message: string;
  detail?: string;
  at: Date;
}

let seq = 0;

export const errState = $state<{ list: AppError[]; fatal: boolean }>({
  list: [],
  // fatal = 全屏兜底（`<svelte:boundary>` 的「界面出错了」）正在显示。
  // 这期间**只留那一屏**：不再往弹窗里塞，否则同一个错误摆两处（2026-10-28 用户报
  // 「为什么有两个错误弹窗」——全屏一屏 + 后面还压着一个错误弹窗）。
  fatal: false
});

/** 全屏兜底开关：由 `+layout.svelte` 的 boundary 唯一调用。 */
export function setFatal(on: boolean) {
  errState.fatal = on;
  if (on) errState.list = [];
}

// Svelte 的**生产构建**只抛一个开发者文档地址（`https://svelte.dev/e/<code>`，dev 才有整句），
// 原样摊给用户就是「错误看不懂」（2026-10-28 用户原话）。这里翻成人话，地址塞进「细节」。
const SVELTE_URL = /https?:\/\/svelte\.dev\/e\/([a-z0-9_]+)/;
const SVELTE_HINTS: Record<string, string> = {
  props_invalid_value: '界面组件收到空值（状态不一致）',
  lifecycle_double_unmount: '界面组件被重复卸载',
  each_key_duplicate: '列表里有重复的标识',
  state_unsafe_mutation: '界面状态在计算过程中被改写',
  derived_invalid_export: '界面状态导出方式有误',
  effect_update_depth_exceeded: '界面更新陷入循环'
};

/** 把一条原始错误翻成「用户能看懂的一句」。认不出就原样返回。 */
export function humanize(raw: string): { message: string; detail?: string } {
  const code = SVELTE_URL.exec(raw)?.[1];
  if (!code) return { message: raw };
  const hint = SVELTE_HINTS[code];
  return {
    message: hint ? `界面内部出错：${hint}` : '界面内部出错',
    detail: `Svelte 错误码 ${code}\n${raw}`
  };
}

export function pushError(source: AppError['source'], message: string, detail?: string) {
  // 全屏兜底已经占着屏幕了 ⇒ 别再开一个弹窗
  if (errState.fatal) return;
  const h = humanize(message);
  const full = [h.detail, detail].filter(Boolean).join('\n\n') || undefined;
  // 同一个 message 3 秒内不重复塞(渲染循环崩溃会疯狂刷屏)
  const now = Date.now();
  const dup = errState.list.find(
    (e) => e.message === h.message && now - e.at.getTime() < 3000
  );
  if (dup) return;
  errState.list.unshift({ id: ++seq, source, message: h.message, detail: full, at: new Date(now) });
  // 最多留 50 条
  if (errState.list.length > 50) errState.list.length = 50;
  // 来源/堆栈不进弹窗（用户看不懂「异步」「promise」，只剩啰嗦），但开发者要查还在 console。
  console.error(`[projecty:${source}]`, message, ...(detail ? [detail] : []));
}

export function clearErrors() {
  errState.list = [];
}

export function dismissError(id: number) {
  errState.list = errState.list.filter((e) => e.id !== id);
}
