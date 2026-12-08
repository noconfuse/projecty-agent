// 定时任务的**人话口径** —— 卡片、配置弹窗、对话回执说的必须是同一句话。
//
// 分工：
// - 后端 `schedules::When::validate` = **校验**的唯一出口（错在哪、能不能算下次）；
// - 这里 = **展示**的唯一出口（「每周一、周三 09:00」长什么样）。
// 两边不共享代码（一个是 Rust 一个是 TS），但措辞要对得上，改一边记得看另一边。

import type { AccessKind, Schedule, ScheduleWhen } from '$lib/api/client';

/// 权限档的短标签（卡片 / 回执里那两个字的 chip）。
/// 口径跟后端 `Access::short` 一字不差 —— 后端 `/api/schedules` 也会给 `access_short`，
/// 能拿到就用后端的，拿不到（本地草稿 / 老数据）回落这里。
export function accessShort(a?: AccessKind | null): string {
  switch (a) {
    case 'read_only':
      return '只读';
    case 'full_access':
      return '完全访问';
    default:
      return '默认权限';
  }
}

const CN_DAY = ['一', '二', '三', '四', '五', '六', '日'];

/// 「每天 09:00」「每周一、周三 09:00」「每月 15 号 09:00」「每 30 分钟」
export function describeWhen(w: ScheduleWhen, weekdaysOnly = false): string {
  let base = '';
  switch (w.kind) {
    case 'daily':
      base = `每天 ${w.at ?? ''}`;
      break;
    case 'weekly': {
      const days = [...(w.days ?? [])].sort((a, b) => a - b);
      const names = days.map((d) => `周${CN_DAY[d - 1] ?? d}`).join('、');
      base = `每${names} ${w.at ?? ''}`;
      break;
    }
    case 'monthly':
      base = `每月 ${w.day_of_month ?? 1} 号 ${w.at ?? ''}`;
      break;
    case 'interval':
      base = `每 ${w.every_minutes ?? 0} 分钟`;
      break;
  }
  base = base.trim();
  return weekdaysOnly && w.kind !== 'interval' ? `${base}（只工作日）` : base;
}

const p2 = (n: number) => String(n).padStart(2, '0');

/// RFC3339 → 「10-26 09:00」。解析不了回空串（卡片上宁可不显示，也别显示一串乱码）。
export function fmtAt(rfc?: string | null): string {
  if (!rfc) return '';
  const d = new Date(rfc);
  if (Number.isNaN(d.getTime())) return '';
  return `${p2(d.getMonth() + 1)}-${p2(d.getDate())} ${p2(d.getHours())}:${p2(d.getMinutes())}`;
}

/// 卡片左上角那个点的三种颜色。
/// - `bad`：跑不了（`problem`）/ 上次失败
/// - `on`：上次成功
/// - `off`：停用 / 还没跑过 / 上次是人手动停的
export type CronTone = 'on' | 'bad' | 'off';

export function cronTone(j: Schedule): CronTone {
  if (j.problem) return 'bad';
  if (!j.enabled) return 'off';
  const st = j.last_run?.status;
  if (!st) return 'off';
  // `stopped` 是人手动停的：既不是失败（别染红），也不是成功（别点绿）⇒ 中性。
  if (st === 'stopped') return 'off';
  return st === 'ok' ? 'on' : 'bad';
}

/// 卡片第二行：跑不了就说原因（红字），否则「节奏 · 下次 …」
export function cronLine(j: Schedule): string {
  if (j.problem) return j.problem;
  if (!j.enabled) {
    const why = j.last_run?.summary?.trim();
    return why ? `已停用 · ${why}` : '已停用';
  }
  const next = fmtAt(j.next_run_at);
  return `${describeWhen(j.when, j.weekdays_only)}${next ? ` · 下次 ${next}` : ''}`;
}

const STATUS_CN: Record<string, string> = {
  ok: '成功',
  failed: '失败',
  skipped: '跳过',
  stopped: '已停止',
  running: '运行中'
};

/// 卡片第三行：上次结果。
export function cronLastLine(j: Schedule): string {
  const l = j.last_run;
  if (!l?.at) return '还没跑过';
  const when = fmtAt(l.at);
  const st = STATUS_CN[l.status ?? ''] ?? l.status ?? '';
  const sum = l.summary?.trim();
  return `上次 ${when} ${st}${sum ? ` · ${sum}` : ''}`;
}
