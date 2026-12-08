// 用系统默认程序打开**外部链接**的唯一出口。
//
// 桌面窗口（wry）里走 `window.ipc.postMessage('projecty-open-url:' + url)`，由 Rust
// `open_external_link` 用 `open` / `explorer` / `xdg-open` 交给系统；浏览器里退回 `window.open`。
//
// ⚠️ 别走 `/api/open-url`：那条是「实体页 + 本机地址」白名单（见 `agentd/src/ui.rs`），
//    终端里敲出来的第三方链接会被 403 吞掉。终端链接本来就不该受工作台白名单约束。
// ⚠️ 协议和 `app.html` 的点击守卫同一套（裸 JS，SPA 起来前也要拦 `<a>`）；这里是给
//    xterm 这种「不是 `<a>`、点击守卫看不见」的链接用的，两边别各自发明前缀。
const IPC_PREFIX = 'projecty-open-url:';

/// 只放行这几种 scheme；拒绝 `javascript:` / `data:` / `file:` 之类交给系统打开的入口。
export function openExternalLink(raw: string): void {
  const url = raw.trim();
  const colon = url.indexOf(':');
  if (colon <= 0) return;
  const scheme = url.slice(0, colon + 1).toLowerCase();
  if (scheme !== 'http:' && scheme !== 'https:' && scheme !== 'mailto:') return;

  const ipc = (window as unknown as { ipc?: { postMessage(msg: string): void } }).ipc;
  if (ipc && typeof ipc.postMessage === 'function') {
    try {
      ipc.postMessage(IPC_PREFIX + url);
      return;
    } catch {
      /* IPC 不可用（浏览器 / 注入失败）⇒ 掉到 window.open */
    }
  }
  window.open(url, '_blank', 'noopener');
}
