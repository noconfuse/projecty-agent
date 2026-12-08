// 顶栏浮层的开关（现只剩无人值守一枚）。
//
// 这里保留 store 而非组件内 `$state`：无人值守的浮层在多处挂载（右栏图标组 / 中栏标题栏 /
// hub 标题栏，四处互斥），开关必须共享 —— 换挂载点时浮层状态不丢。
// 任务浮层 2026-11-18 撤掉后改成右栏普通 tab，不再走这套（见 `TasksPanel`）。

export type HubName = 'unattended';

export const hubs = $state<{ open: HubName | null }>({ open: null });

export function toggleHub(which: HubName) {
  hubs.open = hubs.open === which ? null : which;
}

export function openHub(which: HubName) {
  hubs.open = which;
}

export function closeHubs() {
  hubs.open = null;
}
