// 一级导航「机器人」页的状态（Svelte 5 runes）。
//
// 背景（2026-10-21 拍板）：群机器人从设置里搬出来 —— 机器人是运营实体（有在线状态、
// 收发事件、执行记录要审计），不是低频全局配置。身份在**创建时锁定**（= 当时工作台的
// 激活身份），之后不可改；想换身份 = 新建机器人。
//
// 配置读写跟设置页同一口径：`PUT /api/config` 整份替换，后端 validate 全量过 → 落盘 →
// 热加载（每条 enabled 的 [[feishu]] 重 spawn 一条事件长连接）。

import { cfg, loadConfig, activeConnection, setActiveConnection } from '$lib/stores/app.svelte';
import { markThreadRead, newThread, openThread, threads, chat } from '$lib/stores/chat.svelte';
import { platformDesc as platformBots, type AnyBotSettings } from '$lib/stores/bot-platforms';
import { askConfirm } from '$lib/dialog.svelte';
import { toast } from '$lib/toast.svelte';
import { pushError } from '$lib/stores/errors.svelte';
import { registerPoll } from '$lib/polling';
import {
  api,
  type AccessKind,
  type DingtalkSettings,
  type FeishuSettings,
  type ImStatus,
  type Schedule,
  type UnattendedItem,
  type UnattendedScope,
  type WecomSettings
} from '$lib/api/client';

// 中栏视图：会话（默认）/ 全局视图 / 自动化 hub / 技能中心。
// 侧边栏**没有** tab —— 「自动化」「技能」都是菜单项，点进去切中栏；
// 「全局视图」不是动作，入口在左栏底部 ConnectionMenu（员工切换器）里。
// 点会话 / 新建任务都会切回会话视图（侧边栏永远放任务列表）。
// 总览 / hub 都占满左栏以外的区域（`.main.hub-mode` 会把右栏整块藏掉）；
export const centerView = $state<{ view: 'chat' | 'overview' | 'botsHub' | 'skillsHub' }>({ view: 'chat' });
// 技能中心「重新进入」计数器：每次点「技能」菜单 +1，SkillsHub 据此回到列表（2026-10-26）。
export const skillsHubState = $state<{ seq: number }>({ seq: 0 });

/// 全局视图：从底部员工切换器进入（不是左栏动作菜单，也不叫「工作台总览」——
/// 那个名字和Projecty网站的工作台撞了，但两者不是一回事）。
export function showGlobal() {
  centerView.view = 'overview';
}

export function showChat() {
  centerView.view = 'chat';
  // 回普通会话 ⇒ 群会话选中一起清（它俩共用 chat 视图的中栏：群会话选中还在的话，
  // 中栏会一直画时间线盖过普通对话 —— 「点会话 / 新建任务」都得真回到普通会话）。
  // ⚠️ openBotTimeline 不走这条路（它直接改 centerView，不动 runView）。
  runView.bot = '';
  runView.chatId = '';
}
export function showBotsHub() {
  centerView.view = 'botsHub';
}
/// 技能中心（左侧菜单第三行）：中栏里的一个界面，和「自动化」同一口径 —— 左栏照常留着，
/// 所以没有「返回工作台」，出这一格走左栏的其它入口。
export function showSkillsHub() {
  centerView.view = 'skillsHub';
  ++skillsHubState.seq;
}

// hub 内部的两个 tab：机器人 / 定时任务（2026-10-23 用户：这两个都是「自动化」，
// 所以侧边栏那一项也改叫「自动化」）。
// ⚠️ **无人值守不在这个 hub 里**（2026-10-23 用户：「做到消息通知的面板中」；
//    2026-10-28 最终挪到顶栏：铃铛左边一枚独立图标 `UnattendedHub`，紧挨着「任务」）：
//    它绑的是一条**普通会话**，开关 + 选会话 + 勾选清单都在那个入口里。
// ⚠️ 「执行记录」**不是 tab**（2026-10-22 用户：「执行记录那个 tab 实际就不需要了」）——
//    它是**某个机器人的详情**，由 `runView.bot` 驱动，入口在左栏的机器人行 / 卡片底栏。
export const hubTab = $state<{ tab: 'bots' | 'cron' }>({ tab: 'bots' });

// 正在看哪个机器人哪个群的执行记录/时间线。`bot` = 状态键（飞书裸 app_id / 企微 `wecom:{bot_id}`）；
// `chatId` = 群。`bot:''` = 没在看，回到卡片列表。2026-10-23 起时间线**按群**出（一群一条），
// 所以光有 bot 不够，得带上 chatId 才能定位那条融合流。
export const runView = $state<{ bot: string; chatId: string }>({ bot: '', chatId: '' });

/// 「执行记录」入口（2026-10-23 用户拍板）：**只有一个群就直接进**，多个群
/// 把 `runView.bot` 设上、`chatId` 留空 —— 由卡片/hub 那边弹「选群」小窗（不是整页群列表）。
export function openBotRuns(statusKey: string) {
  const groups = botGroups(statusKey);
  if (groups.length === 1) {
    openBotTimeline(statusKey, groups[0].chat_id);
    return;
  }
  runView.bot = statusKey;
  runView.chatId = '';
  hubTab.tab = 'bots';
  showBotsHub();
}

/// 进某个群的**群会话**（融合时间线）。这是另一种形式的会话（2026-10-23 用户：
/// 「机器人的中栏就是另一种形式的会话」）⇒ 切 **chat 视图**、右栏面板区照常留着，
/// 不是进 hub（hub 模式会把右栏整块收掉）。左栏群条目 / 选群弹窗点群都走它。
export function openBotTimeline(statusKey: string, chatId: string) {
  runView.bot = statusKey;
  runView.chatId = chatId;
  // 切中栏到 chat 视图（直接改 centerView，不走 showChat —— showChat 现在的语义
  // 是「回普通会话」，会清 runView；这里是「进群会话」，刚设的值不能动）。
  centerView.view = 'chat';
  // ⚠️ 但**必须**把普通会话的选中清掉：中栏现在画的是这个群的时间线，左栏要是还留着
  //    上一条普通会话的 `.active` 底色，看起来就是「两条同时选中」，而且那条会一直亮着
  //    （2026-10-27 用户：「无人值守的任务好像一直是选中状态，有点奇怪」—— 亮的其实是
  //    上一次点开的普通会话，跟无人值守无关）。
  chat.selectedId = null;
  // 进群时间线 = 这个群的最新结果看过了 ⇒ 消掉左栏那一行的橙点。群会话不走
  // [`openThread`]（中栏画的是它自己的时间线），所以「哪条会话就是它」在这里认一次。
  const t = threads.im_items.find((x) => x.bot === statusKey && x.chat_id === chatId);
  if (t) markThreadRead(t.id);
}

// ── 机器人选中态（卡片 → 详情下钻）──
// `platform` = 哪个平台的机器人；`appId` = 平台原生 id（飞书 app_id / 企微 bot_id，
// 配置里的唯一键）；`creating` = 正在「新建机器人」（中栏显示空表单，身份锁定为当前
// 激活连接）。appId 空且非 creating = 卡片列表。
export type BotPlatform = 'feishu' | 'wecom' | 'dingtalk';

export const botSel = $state<{ platform: BotPlatform; appId: string | null; creating: boolean }>({
  platform: 'feishu',
  appId: null,
  creating: false
});

export function selectBot(appId: string, platform: BotPlatform = 'feishu') {
  botSel.platform = platform;
  botSel.appId = appId;
  botSel.creating = false;
}

export function startCreateBot(platform: BotPlatform = 'feishu') {
  botSel.platform = platform;
  botSel.appId = null;
  botSel.creating = true;
}

export function backToBotList() {
  botSel.appId = null;
  botSel.creating = false;
}

// ── 定时任务选中态（卡片 → 配置弹窗）──
// `id` = 正在编辑的任务；`creating` = 正在「新建定时任务」。两个都空 = 只显示卡片列表。
// ⚠️ 跟 `botSel` 分开：机器人卡片点开是**详情下钻**（中栏整页换），定时任务点开是
//    **弹窗**（卡片本体点了是进它的专属会话）。两件事的形态不同，别合成一个状态。
export const cronSel = $state<{ id: string | null; creating: boolean }>({
  id: null,
  creating: false
});

export function selectSchedule(id: string) {
  cronSel.id = id;
  cronSel.creating = false;
}

export function startCreateSchedule() {
  cronSel.id = null;
  cronSel.creating = true;
}

export function closeSchedulePanel() {
  cronSel.id = null;
  cronSel.creating = false;
}

// ── 长连接实时状态（`GET /api/im/status`，常驻轮询，5s 一拍）──
// 形状：`{ bots: { "<app_id>": { state, detail, bot_name } } }`；
// 配置里有但还没连过的机器人查不到条目 —— 界面按「查不到 = 未开启/未连接」显示。
export const imSt = $state<{ data: ImStatus | null }>({ data: null });

/// 每个机器人**最近一次干活**的时刻（Unix 毫秒）。左栏右缘的「3 小时前」用它。
/// 状态接口里没有时间字段，只能从执行记录（`GET /api/im/runs`，每机器人最多 50 条）
/// 里捞最新一条 —— 所以单开一个 15s 的慢轮询，别跟状态挤在 5s 上。
export const imLastRun = $state<{ at: Record<string, number> }>({ at: {} });

let stopImStatusPoll: (() => void) | undefined;
let stopImRunsPoll: (() => void) | undefined;

async function pollImStatus() {
  try {
    imSt.data = await api.imStatus();
  } catch {
    // 状态行是锦上添花 —— 拉失败就保持上一拍，别吵
  }
}

async function pollImRuns() {
  try {
    const { runs } = await api.imRuns();
    const at: Record<string, number> = {};
    for (const r of runs) if (!at[r.bot] || r.at > at[r.bot]) at[r.bot] = r.at;
    imLastRun.at = at;
  } catch {
    // 同上：拉不到就保持上一拍
  }
}

export function startImPolling() {
  stopImPolling();
  // 注册即跑一拍；两档节奏差 3 倍，各留一条任务。
  stopImStatusPoll = registerPoll({ id: 'bots.imStatus', everyMs: 5000, run: pollImStatus });
  stopImRunsPoll = registerPoll({ id: 'bots.imRuns', everyMs: 15000, run: pollImRuns });
}

export function stopImPolling() {
  stopImStatusPoll?.();
  stopImRunsPoll?.();
  stopImStatusPoll = undefined;
  stopImRunsPoll = undefined;
}

// ── 持久化：整份机器人数组 PUT 替换 ──
// ⚠️ 后端是整份拒（400）—— 抛出来的 Error.message 就是后端的人话原因，调用方原样显示。
// 三家只有配置键不同（feishu / wecom / dingtalk），描述符里带个 key 就够，不再各写一个函数。
export async function persistPlatformBots(platform: BotPlatform, bots: AnyBotSettings[]) {
  if (!cfg.data) return;
  if (platform === 'wecom') {
    await api.putConfig({ ...cfg.data, wecom: bots as WecomSettings[] });
  } else if (platform === 'dingtalk') {
    await api.putConfig({ ...cfg.data, dingtalk: bots as DingtalkSettings[] });
  } else {
    await api.putConfig({ ...cfg.data, feishu: bots as FeishuSettings[] });
  }
  await loadConfig();
}

// ── 机器人卡片视图模型（左栏和 hub **共用一份**）──
// 飞书 / 企微 / 钉钉三源合成一份。`id` = 平台原生 id（app_id / bot_id / client_id）；`statusKey` =
// ImState / 执行记录的分键（飞书裸 id，企微 / 钉钉带平台前缀）。
export type BotCard = {
  platform: BotPlatform;
  key: string;
  id: string;
  statusKey: string;
  name: string;
  enabled: boolean;
  connection: string;
  groups: number;
  /// 群派活用哪家跑（各平台的 `client`）。空 = 内置助手。
  client: string;
  /// 群派活的文件访问档位（2026-10-23：三种自动化都可配）。空 = 后端按默认权限。
  access: AccessKind;
};

export function botStatusKey(platform: BotPlatform, id: string): string {
  if (platform === 'wecom') return `wecom:${id}`;
  if (platform === 'dingtalk') return `dingtalk:${id}`;
  return id;
}

export function botPlatformLabel(platform: BotPlatform): string {
  if (platform === 'wecom') return '企微';
  if (platform === 'dingtalk') return '钉钉';
  return '飞书';
}

/// **纯函数**，只读 `cfg.data` —— 调用方写 `$derived(botCards())` 就有响应性
/// （Svelte 5 的 `$derived` 会追踪跨模块的 `$state` 依赖），两处永远同一份、不会各算一套。
export function botCards(): BotCard[] {
  const feishu = (cfg.data?.feishu ?? []).map((b, i) => {
    const id = b.app_id?.trim() ?? '';
    return {
      platform: 'feishu' as const,
      key: `feishu:${id || i}`,
      id,
      statusKey: botStatusKey('feishu', id),
      name: b.name?.trim() ?? '',
      enabled: b.enabled !== false,
      connection: b.connection?.trim() ?? '',
      groups: (b.group ?? []).length,
      client: b.client?.trim() ?? '',
      access: b.access ?? 'workdir_write'
    };
  });
  const wecom = (cfg.data?.wecom ?? []).map((b, i) => {
    const id = b.bot_id?.trim() ?? '';
    return {
      platform: 'wecom' as const,
      key: `wecom:${id || i}`,
      id,
      statusKey: botStatusKey('wecom', id),
      name: b.name?.trim() ?? '',
      enabled: b.enabled !== false,
      connection: b.connection?.trim() ?? '',
      groups: (b.group ?? []).length,
      client: b.client?.trim() ?? '',
      access: b.access ?? 'workdir_write'
    };
  });
  const dingtalk = (cfg.data?.dingtalk ?? []).map((b, i) => {
    const id = b.client_id?.trim() ?? '';
    return {
      platform: 'dingtalk' as const,
      key: `dingtalk:${id || i}`,
      id,
      statusKey: botStatusKey('dingtalk', id),
      name: b.name?.trim() ?? '',
      enabled: b.enabled !== false,
      connection: b.connection?.trim() ?? '',
      groups: (b.group ?? []).length,
      client: b.client?.trim() ?? '',
      access: b.access ?? 'workdir_write'
    };
  });
  return [...feishu, ...wecom, ...dingtalk];
}

/// 名字口径（2026-10-23 用户拍板）：**只用配置里用户自己填的名** > 原生 id 兜底。
/// 不让代码去平台侧「偷」一个名字回来 —— 飞书/企微在这条上不许有差异：都没有、都以配置为准。
export function botName(b: BotCard): string {
  return b.name || b.id || '未命名机器人';
}

/// 一个机器人绑的群列表（融合时间线的「先列群」视图数据）。**纯函数**读 `cfg.data`。
/// 群名没有直接来源（配置只存 chat_id + project_id）⇒ 显示靠 project_id 兜底 chat_id，
/// 项目名要的话调用方再查 `imProjects`。
export function botGroups(statusKey: string): { chat_id: string; project_id: string }[] {
  const feishu = cfg.data?.feishu ?? [];
  const f = feishu.find((b) => (b.app_id?.trim() ?? '') === statusKey);
  if (f) return (f.group ?? []).map((g) => ({ chat_id: g.chat_id, project_id: g.project_id }));
  const wecomId = statusKey.replace(/^wecom:/, '');
  const w = (cfg.data?.wecom ?? []).find((b) => (b.bot_id?.trim() ?? '') === wecomId);
  if (w) return (w.group ?? []).map((g) => ({ chat_id: g.chat_id, project_id: g.project_id }));
  const dingtalkId = statusKey.replace(/^dingtalk:/, '');
  const d = (cfg.data?.dingtalk ?? []).find((b) => (b.client_id?.trim() ?? '') === dingtalkId);
  if (d) return (d.group ?? []).map((g) => ({ chat_id: g.chat_id, project_id: g.project_id }));
  return [];
}

export type BotTone = 'on' | 'mid' | 'bad' | 'off';

/// 状态口径（卡片、左栏、配置弹窗同一句人话）：查不到条目 = 未开启 / 未连接。
/// `text` 给卡片和弹窗；`short` 给左栏（标题已经是名字了，别再说一遍）。
/// ⚠️ 在线不再拼 `@真实名`（2026-10-23 用户：名字只以配置为准，不从平台读）。
/// 入参只吃「哪个机器人 + 开没开」三件事 —— 配置弹窗里 edit 的是草稿，不是卡片，
/// 但它同样要显示这句状态，所以别再抄一份 `stText`。
export function botStatus(b: { enabled: boolean; id: string; statusKey: string }): {
  tone: BotTone;
  text: string;
  short: string;
} {
  if (!b.enabled) return { tone: 'off', text: '已停用', short: '已停用' };
  const st = b.id ? imSt.data?.bots[b.statusKey] : undefined;
  if (!st) return { tone: 'off', text: '未连接', short: '未连接' };
  if (st.state === 'online') {
    return { tone: 'on', text: '在线', short: '在线' };
  }
  if (st.state === 'connecting') return { tone: 'mid', text: '连接中…', short: '连接中' };
  if (st.state === 'error') {
    return {
      tone: 'bad',
      text: `连接失败${st.detail ? `：${st.detail}` : ''}`,
      short: '连接失败'
    };
  }
  return { tone: 'off', text: '未连接', short: '未连接' };
}

// ── 定时任务列表（左栏 + hub 共用，5s 一拍，常驻）──
// ticker 是 30 秒扫一次，5 秒足够看到「上次结果」更新，又不至于把 30 秒的活儿刷成一片忙。
// ⚠️ 以前是「hub 的定时任务 tab 开着才轮询」，现在左栏一直要显示 ⇒ 常驻，跟 `startImPolling` 同寿命。
export const jobs = $state<{ items: Schedule[] | null }>({ items: null });

let stopJobsPoll: (() => void) | undefined;

async function pullJobs() {
  try {
    jobs.items = (await api.schedules()).items;
  } catch {
    // 拉失败保持上一拍，别吵 —— 跟状态轮询一个口径
  }
}

export function startJobsPolling() {
  stopJobsPolling();
  stopJobsPoll = registerPoll({
    id: 'bots.jobs',
    everyMs: 5000,
    run: () => {
      void pullJobs();
      void pullUnatt();
    }
  });
}

export function stopJobsPolling() {
  stopJobsPoll?.();
  stopJobsPoll = undefined;
}

/// 改完任务 / 切完开关后立刻刷一次，不用等下一拍。
export function refreshJobs(): Promise<void> {
  return pullJobs();
}

// ── 无人值守（2026-10-23 用户：入口挪到「消息通知」面板；2026-10-28 最终独立成顶栏
//    `UnattendedHub` 一枚图标，挨着「任务」）──
// 它不是独立条目：**一条连接一条** —— 开关是 `Connection.enabled`，承接会话是
// `Connection.unattended_thread`（用户自己挑的一条普通会话）。
// 客户端 / 工作目录 / 上文**全从那条会话上读**（`Thread.client` / `Thread.workdir` /
// 它的历史）⇒ 这里不存客户端，也不再派生会话 id。
export const unatt = $state<{ items: UnattendedItem[] | null }>({ items: null });

async function pullUnatt() {
  try {
    unatt.items = (await api.unattended()).items;
  } catch {
    // 同上：拉失败保持上一拍
  }
}

export function refreshUnattended(): Promise<void> {
  return pullUnatt();
}

/// 改连接的无人值守设置：只改这一条，其余原样写回（`PUT /api/config` 整表替换）。
/// ⚠️ 保存即重载连接（后端 `signal_config_reload`）⇒ 开关立刻生效，不用重启。
async function patchConnection(
  name: string,
  patch: {
    enabled?: boolean;
    unattended_thread?: string | null;
    unattended_scope?: UnattendedScope;
  }
) {
  if (!cfg.data) return;
  await api.putConfig({
    ...cfg.data,
    connection: (cfg.data.connection ?? []).map((c) => (c.name === name ? { ...c, ...patch } : c))
  });
  await loadConfig();
  await pullUnatt();
}

/// 无人值守开关（`Connection.enabled`）：开 = 定时扫描「我的任务」按勾选项主动干活
/// （事件只做唤醒）；关 = 手动模式，只提醒。
export async function toggleUnattended(name: string, next: boolean) {
  try {
    await patchConnection(name, { enabled: next });
  } catch (e) {
    pushError('ui', `切换失败：${e instanceof Error ? e.message : e}`);
  }
}

/// 无人值守「能主动干哪些活」：整份换个值写回（勾一项也会带上其余项，避免丢字段）。
export async function setUnattendedScope(name: string, scope: UnattendedScope) {
  try {
    await patchConnection(name, { unattended_scope: scope });
  } catch (e) {
    pushError('ui', `保存失败：${e instanceof Error ? e.message : e}`);
  }
}

/// 无人值守的**承接会话**（`Connection.unattended_thread`）：事件来了就进这条会话跑。
/// 客户端跟着会话走 —— 想换客户端就换一条会话，所以这里只选会话。
export async function setUnattendedThread(name: string, threadId: string) {
  try {
    await patchConnection(name, { unattended_thread: threadId || null });
  } catch (e) {
    pushError('ui', `设置承接会话失败：${e instanceof Error ? e.message : e}`);
  }
}

/// 无人值守「继续」：整条从头来 —— 清暂停、失败计数、退避和「上次失败」
/// （`POST /api/unattended/resume`，后端 `sweep::reset`）。
///
/// ⚠️ **不动开关**（`Connection.enabled`）：暂停是 agentd 自己的判断（额度用完 /
///    工作区没信任 / 没登录 —— 重试也没用），开关是用户的决定。混在一起用户会看到
///    「我明明开着，它自己关了」。
export async function resumeUnattended(conn: string) {
  try {
    await api.resumeUnattended(conn);
    await pullUnatt();
  } catch (e) {
    pushError('ui', `继续失败：${e instanceof Error ? e.message : e}`);
  }
}

/// 进承接会话（事件执行的记录都在里面，跟定时任务的专属会话同构）。
export function openUnattendedThread(conn: string, threadId: string) {
  if (!threadId) return;
  if (conn && conn !== activeConnection.name) setActiveConnection(conn);
  showChat();
  void openThread(threadId);
}

/// 进一条定时任务的**专属会话**（所有轮次都在那儿，本身就是执行记录）。
/// ⚠️ 任务可能属于别的连接 ⇒ 先切身份再开会话，否则 `openThread` 会去错连接里找。
export function openScheduleThread(j: Schedule) {
  if (!j.thread_id) return;
  if (j.connection && j.connection !== activeConnection.name) setActiveConnection(j.connection);
  showChat();
  void openThread(j.thread_id);
}

// ── 卡片 / 左栏条目共用的四条动作（**唯一出口**）──
// BotsHub 的卡片和左栏「定时任务 / 机器人」条目的「···」菜单都调这几个 ——
// 确认文案、写回口径、刷新时机只写一份，两处不会漂。

/// 机器人的启用开关：只改这一条，其余原样写回（`PUT /api/config` 是整表替换）。
/// 不弹「已切换」—— 开关自己动了、状态行也跟着变，再弹一条纯噪音。
export async function toggleBot(b: BotCard, next: boolean) {
  if (!b.id) return;
  try {
    const { idOf, list } = platformBots(b.platform);
    await persistPlatformBots(
      b.platform,
      list().map((x) => (idOf(x) === b.id ? { ...x, enabled: next } : x))
    );
  } catch (e) {
    pushError('ui', `切换失败：${e instanceof Error ? e.message : e}`);
  }
}

/// 删除机器人：只删本地配置（平台那边的机器人不受影响）。
export async function removeBot(b: BotCard) {
  const ok = await askConfirm(
    '删除机器人',
    `「${botName(b)}」的本机配置会被删除，${botPlatformLabel(b.platform)}那边的机器人不受影响。`,
    { ok: '删除', danger: true }
  );
  if (!ok) return;
  try {
    const { idOf, list } = platformBots(b.platform);
    await persistPlatformBots(
      b.platform,
      list().filter((x) => idOf(x) !== b.id)
    );
    toast('ok', '已删除');
  } catch (e) {
    pushError('ui', `删除失败：${e instanceof Error ? e.message : e}`);
  }
}

/// 定时任务的开关：`updateSchedule` 要送全 `ScheduleDraft`（后端整条替换），
/// `when` 原样回传 —— 它就是后端刚给的形状（`When` 的字段全有 serde 默认值，多送不报错）；
/// 目录 / 权限档不送 ⇒ 后端保持原样。
export async function toggleJob(j: Schedule, next: boolean) {
  try {
    await api.updateSchedule({
      id: j.id,
      connection: j.connection,
      title: j.title,
      prompt: j.prompt,
      // ⚠️ 原样回传：`update` 是整条替换，漏了客户端这条任务下次读回来就变内置助手了
      //    （真正生效的是会话上那份，但卡片的展示和「新建时选的那家」都靠它）。
      client: j.client ?? null,
      when: j.when,
      weekdays_only: j.weekdays_only,
      enabled: next
    });
    await refreshJobs();
  } catch (e) {
    pushError('ui', `切换失败：${e instanceof Error ? e.message : e}`);
  }
}

/// 删除定时任务：连带它的专属会话和执行记录一起没。
export async function removeJob(j: Schedule) {
  // 正在跑的这一轮会先中断 —— 跟删会话一样，别让人以为删完它还会跑完。
  const running = !!j.thread_id && threads.live[j.thread_id] === 'running';
  const ok = await askConfirm(
    '删除定时任务',
    `「${j.title.trim() || '这条任务'}」连同它的会话和执行记录一起删除。${
      running ? '正在执行的这一轮会先中断。' : ''
    }`,
    { ok: running ? '中断并删除' : '删除', danger: true }
  );
  if (!ok) return;
  // 删的正是中栏开着的那条专属会话：后端收它的时候会补一个「终端退出」事件，
  // 那不是人敲了 exit ⇒ 用 `chat.deleting` 拦住自动挂回（同 `deleteThread`）。
  const viewing = !!j.thread_id && chat.selectedId === j.thread_id;
  if (viewing && j.thread_id) chat.deleting = j.thread_id;
  try {
    await api.deleteSchedule(j.id);
    // 会话和执行记录都没了，中栏再挂着「正在思考」只是一个不会收尾的幽灵；
    // 而且左栏那条任务没了 ⇒ `isScheduleThread` 判否，底部还会冒出一个不该有的输入框
    // （2026-11-14 用户报：定时任务运行时删掉，会话删了、中栏还在跑、输入框出来了）。
    if (viewing) newThread();
    await refreshJobs();
    toast('ok', '已删除');
  } catch (e) {
    pushError('ui', `删除失败：${e instanceof Error ? e.message : e}`);
  } finally {
    if (j.thread_id && chat.deleting === j.thread_id) chat.deleting = null;
  }
}
