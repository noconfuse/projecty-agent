// 全屏浮层：在助手端「临时看一眼」云端详情页（项目 / 任务）。
//
// 全屏浮层，不进右栏、不换中栏，左栏中栏完全不动。
// 核心风险（§4.0.1）都在「盖住一个会抢键盘的网页」上：
//   ① iframe 拿到焦点后外层 window 收不到 Esc ⇒ 靠探针转发的 `__projecty_esc__` + 顶栏关闭按钮兜底；
//   ② 浮层进出不加任何 transition（rAF 停会留一层看不见、却拦全屏点击的幽灵遮罩）；
//   ③ z-index 取 1620/1621（压搜索面板 1580，在 ToastHost 1700 之下，不盖 ErrorOverlay 2000）。
import { closePalette } from '$lib/stores/search.svelte';

export const webDoc = $state<{
  open: boolean;
  /// 可直接给 iframe 用的免登录地址（含一次性票），由 `webUrlFor` 提供（见 §4.1）
  url: string;
  /// 顶栏标题
  label: string;
  /// 同源路径（如 /tasks/PJ-1-3），「用系统浏览器打开」出口用
  to: string;
}>({ open: false, url: '', label: '', to: '' });

/// 打开浮层。`url` 已经是拼好的免登录地址。
/// ⚠️ 调用方**必须先 `closePalette()`**：搜索面板 1580/1581 虽被浮层 1620 盖住，
/// 但面板的 `flat`/`sel` 还留在 store 里，关掉浮层后按 ⌘K 会看到上一次的选中行（§4.3）。
export function openWebDoc(url: string, label: string, to: string) {
  closePalette();
  webDoc.url = url;
  webDoc.label = label;
  webDoc.to = to;
  webDoc.open = true;
}

export function closeWebDoc() {
  webDoc.open = false;
  // url/label/to 留着，下次打开再覆盖。关掉 = `{#if}` 卸载 iframe（§4.0.2）：
  // 每次都是整页重新加载，保证看到的是最新数据。
}
