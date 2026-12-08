/// RFC3339 → epoch 毫秒。
///
/// 时间字符串来自不同地方，**时区不一定一致**：agentd 的轮次起点是本机时区
/// (`+08:00`)，mcp-adapter 上报的是 UTC (`+00:00`)。直接按字符串比大小，东八区里
/// 「这一轮刚发生的调用」会永远小于起点（差 8 小时），动态面板就把它当旧数据藏掉。
/// 比时刻一律走这里。
///
/// 解不出来 ⇒ 0（当成「很久以前」），跟原来空串排在最前的行为一致。
export function atMs(iso: string | null | undefined): number {
  if (!iso) return 0;
  const t = Date.parse(iso);
  return Number.isFinite(t) ? t : 0;
}

/// 相对时间：`刚刚` / `N 分钟前` / `N 小时前` / `N 天前` / `M-D`。
///
/// 左栏任务列表和全局搜索面板都显示它 —— **唯一出口**，别在两处各写一份
/// （两套文案迟早会漂成「1 分钟前」和「刚刚」）。
export function relMs(ms: number): string {
  if (!Number.isFinite(ms)) return '';
  const min = Math.floor((Date.now() - ms) / 60000);
  if (min < 1) return '刚刚';
  if (min < 60) return `${min} 分钟前`;
  const hr = Math.floor(min / 60);
  if (hr < 24) return `${hr} 小时前`;
  const day = Math.floor(hr / 24);
  if (day < 30) return `${day} 天前`;
  const d = new Date(ms);
  return `${d.getMonth() + 1}-${d.getDate()}`;
}

/// RFC3339 → 相对时间。解不出来 ⇒ 空串（不显示比显示 `NaN 天前` 好）。
export function relTime(iso: string | null | undefined): string {
  const t = atMs(iso);
  return t ? relMs(t) : '';
}

/// 两位补零，三种钟点格式共用一份。
function p2(n: number): string {
  return String(n).padStart(2, '0');
}

/// epoch 毫秒 → `HH:MM`（当天的钟点：轮次节奏点、对话流时间）。
///
/// ⚠️ 对话流（`ChatPanel`）和群会话（`BotTimeline`）用的是**同一套时刻**，
///    别在组件里再写一份 —— 两边差一分钟就会让同一轮看起来不是同一时刻。
export function clockMs(ms: number): string {
  const d = new Date(ms);
  if (Number.isNaN(d.getTime())) return '';
  return `${p2(d.getHours())}:${p2(d.getMinutes())}`;
}

/// epoch 毫秒 → `MM-DD HH:MM`（跨天的轮次要认得出是哪天）。
export function monthDayClockMs(ms: number): string {
  const d = new Date(ms);
  if (Number.isNaN(d.getTime())) return '';
  return `${p2(d.getMonth() + 1)}-${p2(d.getDate())} ${p2(d.getHours())}:${p2(d.getMinutes())}`;
}

/// epoch 毫秒 → `YYYY-MM-DD HH:MM`（悬停操作条上的完整时刻，历史轮次也认得出哪天）。
export function fullClockMs(ms: number): string {
  const d = new Date(ms);
  if (Number.isNaN(d.getTime())) return '';
  return `${d.getFullYear()}-${p2(d.getMonth() + 1)}-${p2(d.getDate())} ${p2(d.getHours())}:${p2(d.getMinutes())}`;
}
