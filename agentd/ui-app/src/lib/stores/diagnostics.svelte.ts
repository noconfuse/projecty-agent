// 诊断控制台的开合 / 高度（Svelte 5 runes）。
//
// 它不是弹窗：打开时**从窗口底部占一条**（`+page.svelte` 用 `--diag-inset` 把主界面
// 缩上去），所以输入框、对话、编辑器都还看得见、点得到。
// 入口只有两个：`⌘⇧D` / 运行状态浮层底部那行「诊断」。
// ⚠️ 控制台**不常驻**：没打开就不挂组件、不轮询 `/api/diagnostics`。

const H_KEY = 'projecty.diagnostics.height';
const MIN_H = 160;
const COLLAPSED_H = 34;

function readHeight(): number {
  try {
    const n = Number(localStorage.getItem(H_KEY));
    if (Number.isFinite(n) && n >= MIN_H) {
      return Math.min(n, Math.round(window.innerHeight * 0.8));
    }
  } catch {
    /* 隐私模式 / 存储被禁：用默认高度 */
  }
  return 340;
}

export const diagnostics = $state<{
  open: boolean;
  collapsed: boolean;
  height: number;
}>({
  open: false,
  collapsed: false,
  height: readHeight()
});

/// 收起时标题栏还留着（那排实时数字不消失），主界面少让 34px。
export const DIAG_COLLAPSED_H = COLLAPSED_H;

export function openDiagnostics() {
  if (!diagnostics.open) diagnostics.collapsed = false;
  diagnostics.open = true;
}

export function closeDiagnostics() {
  diagnostics.open = false;
}

export function toggleDiagnosticsCollapsed() {
  diagnostics.collapsed = !diagnostics.collapsed;
}

/// 拖动时用（不写盘）；松手再 `persistDiagnosticsHeight`。
export function setDiagnosticsHeight(h: number) {
  const max = Math.round(window.innerHeight * 0.8);
  diagnostics.height = Math.max(MIN_H, Math.min(max, Math.round(h)));
}

export function persistDiagnosticsHeight() {
  try {
    localStorage.setItem(H_KEY, String(Math.round(diagnostics.height)));
  } catch {
    /* 存不了就算了，下次用默认高度 */
  }
}
