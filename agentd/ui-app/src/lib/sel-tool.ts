// 「选中一段 → 添加到对话」那枚浮标的公共部分：落点算法 + 超长截断。
//
// 四处都有这一枚：右栏文件预览、右栏代码变更、右栏终端、中栏对话记录。落点原先各写一套，
// 同一件事三种贴法 —— 收在这儿只留一份（组件是 `SelToolbar.svelte`）。

export const SEL_H = 34;

/**
 * 浮标挂着的某次 mousedown，是否该把它收掉。
 *
 * 浮标与浏览器选区是两个源：点别处选区会被清、浮标却没人收；更糟的是 WebKit 会留着旧选区，
 * 让 mouseup 把浮标重新定位到点击点（中栏会话 / 右栏面板实测）。所以捕获阶段见 mousedown
 * 就问这一句，收的时候**连同选区一起清**（清选区是关键，否则 mouseup 拿旧文字又弹回来）。
 *
 * 点在浮标自己身上（正要按「添加 / 复制」）必须返回 false —— 否则按钮还没 click，浮标先没了。
 */
export function shouldDismissSel(target: EventTarget | null): boolean {
  // duck-typing，不依赖全局 Element：node 里能直测；没有 closest 的 target（文本节点等）
  // 一律当「点在浮标外」收掉 —— 收起是安全侧，总比浮标赖着错位好。
  const el = target as Element | null;
  if (!el || typeof el.closest !== 'function') return true;
  return !el.closest('.sel-tool');
}

/** 浮标宽度：只「添加到对话」一枚 / 再加一枚「复制」。跟着 `SelToolbar` 的字号 padding 走。
 *  34px 容器（4px 内边距 × 2）+ 26px 按钮 / 12px 字；带复制那枚钉在 90px。
 *  ⚠️ 带复制那枚要按**最长状态文案**「复制失败」算（复制按钮钉在 90px，见组件里的
 *     `.copy-btn`）：按默认「复制」估窄了，贴右边缘时浮标会被裁掉一截。 */
export function selWidth(withCopy: boolean): number {
  return withCopy ? 204 : 112;
}

/**
 * 浮标落点（父容器坐标）。
 *
 * @param cx/cy 释放点（视口坐标）
 * @param dx/dy 拖动方向：**选区从按下点长到释放点，释放点外侧才是空的**。
 *              只知道释放点的话，从下往上框选时浮标正好压在刚框好的那几行上。
 *              位移不足 8px（双击选词、原地松手）当没方向，保持默认右下。
 */
export function placeSelTool(
  box: HTMLElement,
  cx: number,
  cy: number,
  dx = 0,
  dy = 0,
  withCopy = false
): { x: number; y: number } {
  const r = box.getBoundingClientRect();
  const W = selWidth(withCopy);
  const H = SEL_H;
  const lx = cx - r.left;
  const ly = cy - r.top;
  let x = dx < -8 ? lx - W - 10 : lx + 10;
  let y = dy < -8 ? ly - H - 10 : ly + 12;
  // 贴边就翻到另一侧 / 往里收 —— 别让浮标被面板裁掉
  if (y + H > r.height - 4) y = Math.max(4, ly - H - 10);
  if (y < 4) y = Math.min(r.height - H - 4, ly + 12);
  x = Math.min(Math.max(4, x), Math.max(4, r.width - W - 4));
  return { x, y };
}

/**
 * 选区太长就截一段：给 agent 的是**选中的那几行**，不是整篇；截了什么要当场说清。
 *
 * ⚠️ 截断取**前** N 行：一屏 `npm run dev` 日志随便几万字符，全塞进提示词会挤掉正文；
 *    而用户一般是主动框住报错那一段，框不全时头部更有上下文。
 */
export function clipSel(text: string, maxLines = 200, maxChars = 12_000): string {
  const lines = text.split('\n');
  if (lines.length <= maxLines && text.length <= maxChars) return text;
  return (
    lines.slice(0, maxLines).join('\n').slice(0, maxChars) +
    `\n…（已截断，原选 ${lines.length} 行）`
  );
}
