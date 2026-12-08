// 消息通知的「全局唯一一份」状态：未读数 + 新消息卡片 + 轮询。
//
// ⚠️ 为什么在 store 里、而不是留在 `NotificationBell` 组件里 ——
//    铃铛按「哪个位置现在看得见」在**四处**挂载，同一时刻只挂一个：
//      · 右栏 tab 行的图标组（`+page.svelte`，右栏展开时）
//      · 中栏对话标题栏（`ChatPanel`，右栏收起时）
//      · 群会话标题栏（`BotChatPanel`，右栏收起时）
//      · 自动化 hub 标题栏（`BotsHub`，hub 模式下右栏是 display:none，所以这处常挂）
//    切位置会**销毁重建组件**。未读数、正在显示的卡片、「上膛」标记要是留在实例里，
//    收起右栏那一瞬间卡片就没了、badge 还会闪一下 0。放模块级 ⇒ 换个位置接着用，
//    行为跟没搬过一样。
//
// ⚠️ 轮询用**引用计数**兜住：模板已经保证互斥，但万一哪天真的同时挂了两处，
//    也只轮询一份、只弹一张卡（两处渲染的是同一个 `notify.card`，位置完全重合）。
//
// ⚠️ 必须是 `.svelte.ts` 才能用 runes。

import { api, type NotificationItem } from '$lib/api/client';
import { activeConnection, isConnected } from '$lib/stores/app.svelte';
import { registerPoll } from '$lib/polling';

export interface NotifyCard {
  item: NotificationItem;
  fresh: number;
}

export const notify = $state<{ unread: number; card: NotifyCard | null }>({
  unread: 0,
  card: null
});

/// 上一轮的未读数 / 是否已经「上膛」。
/// ⚠️ 两个都是**普通变量**（不是 `$state`）：写它们不该触发依赖图重跑。
let lastUnread = 0;
let primed = false;

let cardTimer: ReturnType<typeof setTimeout> | undefined;
let cardHover = false;
let stopPoll: (() => void) | undefined;
/// 当前挂了几处铃铛（正常是 1）。
let mounts = 0;
/// 上一次同步过的连接名，用来判断「换连接了」。
let lastConn: string | undefined;

function connName(): string {
  return activeConnection.name ?? '';
}

// ── 新消息卡片 ──────────────────────────────────────────────────────────────
//
// ⚠️ **不用系统原生通知**，这是查过的结论、不是偷懒：
//    agentd 发的是**裸二进制**（`scripts/release.sh` 只出 tar/zip，不是 .app bundle），
//    而 macOS 的 UNUserNotificationCenter 要求 bundle id —— 裸进程发出去会被**静默丢弃**；
//    退而求其次走 `osascript -e 'display notification'` 又会把发送方显示成「脚本编辑器」、
//    首次还要用户去授权「自动化」。应用内浮层零依赖、Windows / Linux 表现一致，
//    还能直接带「点进去跳深链」——比系统通知能做的事更多。
//    代价说清楚：**窗口不在前台时看不见**（那条靠托盘图标 + 铃铛 badge 兜）。

/// 只留一张：同时来 5 条也只弹一张，卡片里写「等 N 条」，别刷屏。
export function hideCard() {
  if (cardTimer) clearTimeout(cardTimer);
  notify.card = null;
}

export function armCardTimer() {
  if (cardTimer) clearTimeout(cardTimer);
  cardTimer = setTimeout(() => {
    if (!cardHover) hideCard();
  }, 9000);
}

/// 悬停暂停自动消失；移开重新计时。
export function setCardHover(v: boolean) {
  cardHover = v;
  if (!v) armCardTimer();
}

/// 有新通知 ⇒ 拉最新那一条当卡片内容。拿不到内容就不弹（badge 已经变了，别弹个空壳）。
async function announce(fresh: number) {
  const conn = connName();
  if (!conn || !isConnected()) return;
  try {
    const r = await api.notifications(conn, { page: 1, pageSize: 1 });
    const first = r.data?.items?.[0];
    if (!first) return;
    notify.card = { item: first, fresh };
    armCardTimer();
  } catch {
    /* 拉不到内容就算了：badge 已经更新 */
  }
}

// ── 未读数 ──────────────────────────────────────────────────────────────────

/// 拉一次未读数。
/// ⚠️ 上游挂了回 `{ok:false,error}` + HTTP 200 —— 不抛异常，badge 归零即可，
///    别把工作台别处带崩。
export async function refreshCount() {
  const conn = connName();
  if (!conn) return;
  // 「本机」没有Projecty身份：通知不请求，badge 归零（面板那边自己说「未连接」）。
  if (!isConnected()) {
    notify.unread = 0;
    return;
  }
  try {
    const r = await api.notificationsUnread(conn);
    const next = r.data?.count ?? 0;
    // 比上一轮多 ⇒ 有新通知。
    // ⚠️ `primed`：页面刚打开时 unread 从 0 → 97，那是**存量**不是「刚来的」——
    //    首轮只记值、不弹卡片，否则一进界面就糊一脸 97 条。
    if (primed && next > lastUnread) void announce(next - lastUnread);
    primed = true;
    lastUnread = next;
    notify.unread = next;
  } catch {
    notify.unread = 0;
  }
}

/// 点掉一条：本地先减，并**同步 `lastUnread`** —— 判据才只剩「后端多了」，
/// 否则「点掉一条后再来一条」会漏弹（5→4 点掉，再来一条 4→5，`5 > 5` 假）。
export function decUnread() {
  notify.unread = Math.max(0, notify.unread - 1);
  lastUnread = notify.unread;
}

/// 全部已读。
export function clearUnread() {
  notify.unread = 0;
  lastUnread = 0;
  hideCard();
}

/// 列表接口带回来的权威未读数（`unread_count`）回写。
/// ⚠️ 这里**不动 `lastUnread`**：它只代表「上一次轮询看到的数」，混进来会漏判新增。
export function setUnread(n: number) {
  notify.unread = n;
}

// ── 生命周期 ────────────────────────────────────────────────────────────────

/// 换了连接 = 换一个通知池：计数重来、卡片收掉、重新「上膛」（新连接首轮也不该弹存量）。
export function syncConnection() {
  const conn = connName();
  if (conn === lastConn) return;
  lastConn = conn;
  lastUnread = 0;
  primed = false;
  hideCard();
  if (!conn || !isConnected()) {
    notify.unread = 0;
    return;
  }
  void refreshCount();
}

/// 挂上一处铃铛，返回卸载函数。第一处挂上时才开始轮询。
export function startNotify(): () => void {
  syncConnection();
  mounts += 1;
  if (mounts === 1) {
    // 20 秒一次：够用，又不吵后端。注册即跑一拍（`syncConnection` 刚换连接时可能已经跑过，
    // 多这一下可以接受 —— 它比「铃铛挂上来先是旧数字」好）。
    stopPoll = registerPoll({ id: 'notify.count', everyMs: 20000, run: refreshCount });
  }
  return () => {
    mounts = Math.max(0, mounts - 1);
    if (mounts === 0) {
      stopPoll?.();
      stopPoll = undefined;
    }
  };
}
