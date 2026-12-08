// 窗口是否全屏 —— 两个证据源，**系统信号优先**：
//   · 权威：macOS 后端用 `NSWindowDidEnter/ExitFullScreenNotification` 推来的状态，
//     经 `window.__projectySetFullscreen(on)` 进来（见 agentd/src/gui.rs）。
//   · 兜底：浏览器 / Windows 没有那条通知，退回「内容尺寸 ≈ 屏幕尺寸」的猜测。
//
// 为什么不能只用尺寸猜：`screen.width/height` 报的是**主显示器**，`innerWidth/innerHeight`
// 报的是窗口所在显示器。外接显示器、或系统缩放不是 100% 时两者对不上 ⇒ 全屏检测失败 ⇒
// 三色灯让位的 84px 空着、顶行 icon 不归位（2026-11-18 生产包反馈，本地单屏 debug 复现不出）。
// 系统通知是权威信号，不受屏幕拓扑影响。
//
// 消费方：`routes/+page.svelte`（`.app.fullscreen`）和 `WebDocOverlay.svelte`（浮层挂在 .app
// 之外，够不到 .app 的类）—— 两处都读这里，别再各自留一份尺寸判据。
// ⚠️ 必须是 `.svelte.ts` 才能用 runes。

/// null = 还没收到系统信号（浏览器 / Windows 永远停在这）⇒ 用尺寸兜底。
let fromSystem = $state<boolean | null>(null);
let guessed = $state(false);

/** 当前是否全屏（响应式）。模板里写 `isFullscreen()`。 */
export function isFullscreen(): boolean {
  return fromSystem ?? guessed;
}

/** 后端（macOS）推来的权威状态。模块加载即挂，供 `webview.evaluate_script` 调用。 */
if (typeof window !== 'undefined') {
  (window as unknown as Record<string, unknown>).__projectySetFullscreen = (on: boolean) => {
    fromSystem = !!on;
  };
}

/** 尺寸兜底：只有没有系统信号时才起作用；由 +page 的 resize 监听统一驱动。 */
export function detectFullscreenBySize(): void {
  if (typeof window === 'undefined' || typeof screen === 'undefined') return;
  guessed =
    Math.abs(window.innerWidth - screen.width) <= 2 &&
    Math.abs(window.innerHeight - screen.height) <= 2;
}
