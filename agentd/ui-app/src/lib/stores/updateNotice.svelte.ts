// 主界面「发现新版本」提示条的状态与动作。
//
// 数据来自后端 vendor_seen()（后台 30 分钟检查一次更新清单，只发现不安装）——
// 这里 60s 拉一次 /api/version 把它读到界面上。用户点「更新」才真正下载换入：
// 提示从官方更新通道来，更新也从官方更新通道装（见 ui.rs::self_update）。
//
// ⚠️ 没有自动升级开关 ⇒ 这里绝不主动调 selfUpdate。只有按钮的 onclick 能触发。

import { api, type UpdateHint } from '$lib/api/client';
import { registerPoll } from '$lib/polling';
import { toast } from '$lib/toast.svelte';
import { pushError } from '$lib/stores/errors.svelte';

export const updateNotice = $state({
  /** 后端发现的新版本（没有 = 正常，不显示提示条）。 */
  hint: null as UpdateHint | null,
  /** 更新中 —— 按钮转圈、禁用重复点击。 */
  busy: false,
  /** 用户手动关掉 / 已更新的版本，本进程内不再提示；换新版本会重新出现。 */
  dismissedVersion: null as string | null
});

/** 拉取一次版本状态。失败静默：这是后台提醒，不该弹窗打扰。 */
export async function loadVersion() {
  try {
    const v = await api.version();
    updateNotice.hint = v.update ?? null;
  } catch {
    /* 连不上后端时保持上次状态，不打扰 */
  }
}

/** 注册常驻轮询（60s 一拍），返回注销函数，交给页面 onMount 清理。 */
export function startUpdateNoticePoll() {
  return registerPoll({
    id: 'app.version',
    everyMs: 60_000,
    run: loadVersion
  });
}

/** 用户点「更新」：官方更新通道下载并换入。结果由 toast / 全局错误出口呈现。 */
export async function applyUpdate() {
  if (updateNotice.busy || !updateNotice.hint) return;
  updateNotice.busy = true;
  try {
    const r = await api.selfUpdate();
    if (r.ok) {
      toast('ok', r.message);
      // 换入后后端把 installed 翻成 true；重读一次让提示条切成「重启生效」。
      await loadVersion();
    } else {
      pushError('ui', r.message);
    }
  } catch (e) {
    pushError('ui', e instanceof Error ? e.message : String(e));
  } finally {
    updateNotice.busy = false;
  }
}

/** 关掉提示条（本版本不再提示）。 */
export function dismissUpdate() {
  if (updateNotice.hint) updateNotice.dismissedVersion = updateNotice.hint.version;
}
