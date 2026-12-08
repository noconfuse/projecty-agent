// 浮层的两件公共基础设施：**挂载位置**（`portal`）和**摆放算法**（`placeBelow`）。
//
// 为什么要有这个文件：三处顶栏弹层都是「按钮下方 fixed 弹层 + 横向钳在视口内 + 高度别超出窗口」，
// 各写一遍就会出现三种边界处理（2026-10-28 用户：不要每加一个再来一遍）。
// 拖窗的禁用不在这里 —— 那段在 `app.html` 的裸 JS 里判「按下的元素在不在 topbar 里、
// 路上有没有 fixed/absolute 祖先」；挂到 body 的浮层不在 topbar 里，天然不拖窗。

/// 把浮层挂到 `document.body`。
///
/// 为什么必须有：`position: fixed` 的坐标系**不是视口**，而是「最近的、带
/// `transform` / `translate` / `scale` / `filter` / `will-change` 的祖先」——
/// 恒等值（`scale:1`、`translate:0 0`）也算，入场动画留下的也算。
/// 只要菜单待在那棵树里，写进去的 `left/top` 就变成「相对那个祖先」，
/// 菜单整体平移（2026-10-28：设置弹窗偏 340px = 卡片左边距）。
/// 挂到 body 后祖先链只剩 html/body，谁都碰不到它 —— 位置只由 trigger 决定。
///
/// 用法：`<div class="xx-menu" use:portal …>`（菜单和它背后的点击层都要挂）。
/// ⚠️ 挂上去之后 z-index 变成**根层级**，层级表（全站唯一一套）：
///    菜单 1500 / 点击层 1490 > 所有弹窗（最高 1400 = 钉钉、企微的「发现群」子弹窗）
///    > 普通弹窗 1100；上面依次是 SearchPalette 1580、确认框 1600、WebDoc 1620、Toast 1700。
///    调层级只改这几个数，别再各写一份。
export function portal(node: HTMLElement) {
  document.body.appendChild(node);
  return {
    destroy() {
      node.remove();
    },
  };
}

/// 挂在 body 上的浮层统一打的标记。**所有「点外部就关」的处理器都要放行它。**
///
/// 为什么：浮层里的下拉（`.dd-menu` 菜单 + `.dd-bd` 点击层）也是 portal 到 body 的，
/// 它**不在**浮层 DOM 里。处理器用 `menu.contains(t)` 判断时，点下拉选项会被当成
/// 「点了外面」⇒ 浮层先卸载，`click` 根本到不了选项，选完像没选
/// （2026-10-30 用户报「无人值守选不了承接会话，浮层一闪就没了」）。
export const POPOVER_ATTR = 'data-pj-popover';

/// 这个节点是不是某个 portal 浮层（含它背后的点击层）里的东西。
export function inPopover(node: EventTarget | null): boolean {
  const el = node instanceof Element ? node : node instanceof Node ? node.parentElement : null;
  return !!el?.closest(`[${POPOVER_ATTR}]`);
}

/// 贴按钮下沿弹，宽度 / 高度都封顶，左边不出视口。
export function placeBelow(btn: HTMLElement | null, width: number, maxHeight: number): string {
  if (!btn) return '';
  const r = btn.getBoundingClientRect();
  const w = Math.min(width, window.innerWidth - 16);
  const left = Math.max(8, Math.min(r.left, window.innerWidth - w - 12));
  const h = Math.min(maxHeight, window.innerHeight - 80);
  return `left:${left}px; top:${r.bottom + 6}px; width:${w}px; max-height:${h}px;`;
}
