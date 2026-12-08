// 全局搜索面板（⌘K）的开合 + 选中态。
//
// 为什么开合要放在 store 里：左栏那个放大镜按钮、页面级的 ⌘K 监听、面板组件本身
// 是三个地方，只有 store 能同时够到（组件里的 `$state` 外面看不见）。
// 查询词也放这儿 —— 面板关掉再打开要回到空态，`openPalette()` 一把清干净，
// 不用让面板组件在 `$effect` 里自己擦屁股。
import { dialog } from '$lib/dialog.svelte';

export const palette = $state<{
  open: boolean;
  /// 当前查询词（面板的输入框 `bind:value` 到这里）
  q: string;
  /// 键盘选中的第几项（**扁平**列表的下标，跨分组连续）
  sel: number;
}>({ open: false, q: '', sel: 0 });

export function openPalette() {
  // 有「改名 / 确认 / 写入告知」弹窗时不打开：面板层级在弹窗**下面**，
  // 开了只会藏在遮罩后头、还偷偷把焦点从弹窗里抢走。
  if (dialog.input || dialog.confirm || dialog.consent) return;
  palette.open = true;
  palette.q = '';
  palette.sel = 0;
}

export function closePalette() {
  palette.open = false;
}

export function togglePalette() {
  if (palette.open) closePalette();
  else openPalette();
}
