// 设置界面的开合 + 定位到哪一节（模型选择浮层里的「模型管理…」要能直达模型那一节）。
//
// ⚠️ 必须是 `.svelte.ts` 才能用 runes。
export const settingsModal = $state<{
  open: boolean;
  /// 打开后定位到哪一节：server / model / web / memory / mcp / version（版本与日志）
  section: string;
}>({
  open: false,
  section: 'model'
});

export function openSettings(section = 'model') {
  settingsModal.open = true;
  settingsModal.section = section;
}

export function closeSettings() {
  settingsModal.open = false;
}

// 托盘菜单的「设置…」是 Rust 侧点了之后 `evaluate_script` 调进来的（`gui.rs::MENU_SETTINGS`）——
// 它够不到模块作用域，只能走 window 全局。挂一个固定名字的钩子给它。
if (typeof window !== 'undefined') {
  (window as unknown as { __projectyOpenSettings?: () => void }).__projectyOpenSettings = () =>
    openSettings('model');
}
