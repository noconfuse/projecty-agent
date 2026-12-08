// SvelteKit 客户端启动钩子 —— 全局错误兜底。
// 这里 catch 到的东西**不会**流到 `+error.svelte`(那是路由级错误),所以必须自己收口:
//   - window.onerror        同步崩溃(事件回调、定时器里抛的)
//   - unhandledrejection    未被 catch 的 Promise
// 两者都塞进 errors store,由 ErrorOverlay 展示。
//
// ⚠️ 这里**不要**用 `import { ... } from '$lib/stores/errors.svelte'` 之外的运行时依赖,
//    钩子跑得最早,挂了就白屏。

import { pushError } from '$lib/stores/errors.svelte';

export function init() {
  window.addEventListener('error', (e: ErrorEvent) => {
    // 资源加载失败(如 img/script 404)没有 error 对象,只有 target —— 跳过,噪音太大
    if (!e.error && !e.message) return;
    const msg = e.error?.message || e.message || '未知错误';
    // 「ResizeObserver loop completed with undelivered notifications」是 Chrome 的
    // 已知良性警告(2026-11-08 用户当报错上报):观察器回调改了布局、一帧内通知没派发完,
    // 内容照常渲染、不影响功能。agent 流式输出时高频触发(6 处 ResizeObserver),
    // 必须滤掉,否则错误面板全是它。同族还有 loop limit exceeded(旧 Chrome 文案)。
    if (/ResizeObserver loop/.test(msg)) return;
    const detail = e.error?.stack || `${e.filename ?? ''}:${e.lineno ?? 0}:${e.colno ?? 0}`;
    pushError('window', msg, detail);
  });

  window.addEventListener('unhandledrejection', (e: PromiseRejectionEvent) => {
    const r = e.reason;
    const msg = r instanceof Error ? r.message : typeof r === 'string' ? r : JSON.stringify(r);
    const detail = r instanceof Error ? r.stack : undefined;
    pushError('promise', msg, detail);
  });
}
