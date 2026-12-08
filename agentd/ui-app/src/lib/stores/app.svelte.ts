// 应用全局状态(Svelte 5 runes)。
// 旧版 page.html 是 let EXEC = null; let CFG = ... 满文件全局 —— 这里集中收口,
// 组件各自订阅自己关心的那一块,改一处响应一片。

import type { Config, ClientsResp, Connection, WorkdirProblem } from '$lib/api/client';
import { api } from '$lib/api/client';
import { applyProvider, type ProviderFormValue } from '$lib/provider-config';

// ── 配置与客户端 ──

export const cfg = $state<{
  data: Config | null;
  error: string | null;
  loading: boolean;
  /// 工作目录当前不可用的连接（软提示，配置本身照常可读）。
  workdirProblems: WorkdirProblem[];
}>({
  data: null,
  error: null,
  loading: true,
  workdirProblems: []
});

export const clients = $state<{ data: ClientsResp | null; error: string | null; loading: boolean }>({
  data: null,
  error: null,
  loading: true
});

// ── 当前选中的连接(会话挂在哪个连接下) ──
// 记到 localStorage:下次启动直接回到退出时所在连接。

const LS_ACTIVE_CONN = 'projecty.app.activeConnection';

function readLastConnection(): string | null {
  try {
    return localStorage.getItem(LS_ACTIVE_CONN);
  } catch {
    return null;
  }
}

export const activeConnection = $state<{ name: string | null }>({
  name: readLastConnection()
});

// 连接变了要**当场**做的收尾（会话状态都属于某个连接，见 chat.svelte.ts）。
//
// ⚠️ 用回调而不是让 app 反向 import chat：依赖方向本来是 chat → app，反向引会成环。
// ⚠️ 必须**同步**：切完连接紧接着就 `openThread` 的入口（定时任务 / 群会话跳转）存在，
//    用 effect 收尾会晚一步，把刚打开的那条会话又清掉。
const connChangeListeners: ((name: string | null) => void)[] = [];

export function onConnectionChange(fn: (name: string | null) => void) {
  connChangeListeners.push(fn);
}

// 包一层 setter,变更时落 localStorage
export function setActiveConnection(name: string | null) {
  const changed = activeConnection.name !== name;
  activeConnection.name = name;
  try {
    if (name) {
      localStorage.setItem(LS_ACTIVE_CONN, name);
    } else {
      localStorage.removeItem(LS_ACTIVE_CONN);
    }
  } catch {}
  if (changed) {
    for (const fn of connChangeListeners) fn(name);
  }
}

// ── 配置连接浮层(只在用户要连Projecty时打开) ──
// - 零连接**不弹**:直接以「本机」工作台开工(见 loadConfig)
// - 入口:右上角连接菜单「添加新连接」、各未连接面板、通知铃铛、搜索面板

export const setupModal = $state<{
  open: boolean;
  // 编辑已有连接时带原数据;新建时是 null
  editing: Connection | null;
}>({
  open: false,
  editing: null
});

export function openSetupModal(editing: Connection | null = null) {
  setupModal.open = true;
  setupModal.editing = editing;
}

export function closeSetupModal() {
  setupModal.open = false;
  setupModal.editing = null;
}

// ── 首跑引导（两步：添加连接 → 配置内置大模型）──
// 由 `loadConfig` 在**每次启动的第一次读到配置之后**判一次：没配齐就开。
// 之后同一次运行里不再自己弹（用户关掉就关掉了）；下次启动还没配齐会再出现 ——
// 两件事缺任何一件，助手都干不了活，这不是打扰。
//
// 「配没配齐」只看配置本身，不存「看过了」的标记：真连上 + 有模型 key 就永远不再出现。

export const onboarding = $state<{ open: boolean }>({ open: false });

/// 引导还差几步 —— 空配置 / 只有「本机」 = 缺连接；没有一把 provider key = 缺模型。
export function setupIncomplete(): boolean {
  const d = cfg.data;
  if (!d) return false;
  const hasConn = d.connection.some((c) => c.api_key.trim() !== '');
  const hasKey = Object.values(d.assistant.keys ?? {}).some(
    (k) => (k.api_key ?? '').trim() !== ''
  );
  return !hasConn || !hasKey;
}

export function openOnboarding() {
  onboarding.open = true;
}

export function closeOnboarding() {
  onboarding.open = false;
}

let onboardingOffered = false;

function maybeStartOnboarding() {
  if (onboardingOffered || !cfg.data) return;
  onboardingOffered = true;
  onboarding.open = setupIncomplete();
}

// ── 连接管理菜单(右上角) ──

export const connMenu = $state<{ open: boolean }>({ open: false });

// ── 右栏 tab(单例 + 多实例) ──
// 单例 tab:代码变更、动态、项目、任务 —— 一份,跟当前会话走。
// 多实例 tab:终端、工作区(原「文件」) —— 每个实例一份,共存于右栏(旧版 TERM_BY_IID/FS_BY_IID 那套)。
// 浏览器 tab 按「源」归一(2026-10-23 起,见 openTab):每个 iframe 背后是一整个网页应用
// (100~300MB),「点一条通知开一个」开上二十个就是几 GB —— 同源(协议+域名+端口)复用、
// 再点 = 在原地导航过去;不同源(别的端口/域名)各开一个,LRU 上限兜底。

export type SingleTab = 'diff' | 'feed' | 'projects' | 'wiki' | 'tasks' | 'subagent' | 'cloud_change';
// taskdoc:任务详情的裸壳 iframe tab —— 固定 id 单例，点另一条任务只换 payload 导航。
export type MultiTabKind = 'term' | 'files' | 'browser' | 'bg' | 'bglog' | 'taskdoc';

export interface TabInstance {
  id: string;
  kind: SingleTab | MultiTabKind;
  label: string;
  payload?: string;
}

export const rightTabs = $state<{
  tabs: TabInstance[];
  activeId: string | null;
  /// 这份右栏属于**哪个工作目录**（`连接名 + 目录`，见 `switchRightScope`）。
  /// 右栏按目录隔离：终端 / 文件 / 浏览器都是「这个目录」的资源，同一目录下的几条会话
  /// 共用一套（一个项目一条终端），不同目录各一套 —— 切过去不会看到上一个目录的文件树。
  scope: string;
}>({
  // 初始不预开任何 tab —— 按需打开（点「+」菜单或有执行时自动开）。
  tabs: [],
  activeId: null,
  scope: ''
});

/// 每个目录各自的一份右栏（tab 列表 + 当前选中 + LRU 时间戳）。切走存这儿，切回来原样恢复。
/// ⚠️ 存的是**活引用**（`rightTabs.tabs` 那个数组），所以开关 tab 不用回写；标量 `activeId`
///    在每次切走时抓一次快照。
const scopes = new Map<
  string,
  { tabs: TabInstance[]; activeId: string | null; used: Map<string, number> }
>();

// 右栏 tab 总数上限:每个 browser/files tab 背后都是真东西(iframe、xterm),无限开下去
// 迟早拖垮机器。超了关「最久没被激活」的那个(LRU,刚打开/正看着的不动)。
const MAX_TABS = 12;
const BROWSER_TAB_ID = 'browser';
// 各 tab 最近一次被激活的时间戳 —— LRU 关门用。closeTab 时同步清。
// 跟着右栏会话走（`switchRightScope` 换 map），不然 A 会话的时间戳会把 B 会话的 tab 判成最旧。
let used = new Map<string, number>();

// 手动点 tab 栏激活也算「最近用过」(tab 栏直接写 activeId,不经过 openTab)。
$effect.root(() => {
  $effect(() => {
    if (rightTabs.activeId) used.set(rightTabs.activeId, Date.now());
  });
});

// 浏览器 tab 的归一 id:协议+域名+端口 —— localhost:5173 和 :3000 是两个 tab,同源的
// 再来地址只导航、不新开(跟 open_browser 工具描述「不同的端口各开一个标签页」对齐)。
// 地址为空/不是合法 URL 就落进同一个公共桶。
function browserTabId(payload: string | undefined): string {
  if (payload) {
    try {
      const origin = new URL(payload).origin;
      if (origin !== 'null') return `browser-${origin}`;
    } catch {
      /* 落公共桶 */
    }
  }
  return BROWSER_TAB_ID;
}

export function openTab(tab: TabInstance) {
  // 浏览器按源归一:id 换成「browser-origin」;同源 tab 已存在就只换地址(payload) ——
  // BrowserPanel 里的 $effect 盯 payload 变化负责真的导航过去。位置不挪、不开新的。
  const t = tab.kind === 'browser' ? { ...tab, id: browserTabId(tab.payload) } : tab;
  const existing = rightTabs.tabs.find((x) => x.id === t.id);
  if (existing) {
    if (
      (t.kind === 'browser' || t.kind === 'diff' || t.kind === 'subagent' || t.kind === 'taskdoc' || t.kind === 'cloud_change') &&
      t.payload !== undefined
    ) {
      existing.payload = t.payload;
    }
    // taskdoc 的标题就是任务号，换任务时跟着改（browser 的标签是固定的“浏览器”，不改）。
    if (t.kind === 'taskdoc') existing.label = t.label;
  } else {
    rightTabs.tabs.push(t);
  }
  rightTabs.activeId = t.id;
  used.set(t.id, Date.now());
  // 超上限:关最久没激活的(activeId 已指到新 tab,天然被排除)。
  while (rightTabs.tabs.length > MAX_TABS) {
    const victim = rightTabs.tabs
      .filter((x) => x.id !== rightTabs.activeId)
      .sort((a, b) => (used.get(a.id) ?? 0) - (used.get(b.id) ?? 0))[0];
    if (!victim) break;
    closeTab(victim.id);
  }
}

// 关掉一个 tab。**任何 tab 都能关**(含单例的代码变更 / 动态 / 任务) ——
// 关光了从右栏「+」菜单还能再打开。关掉当前 tab 时回退到左边那个。
export function closeTab(id: string) {
  const idx = rightTabs.tabs.findIndex((t) => t.id === id);
  if (idx < 0) return;
  rightTabs.tabs.splice(idx, 1);
  used.delete(id);
  if (rightTabs.activeId === id) {
    rightTabs.activeId = rightTabs.tabs[Math.max(0, idx - 1)]?.id ?? null;
  }
}

// ── 右栏按目录隔离 ──

/// 上一拍右栏属于哪个会话 —— 只用来判「是不是**同一个会话**换了目录」。
let scopeThread: string | null = null;

/// 切到某个目录的右栏。由 `routes/+page.svelte` 跟着 `连接名 + activeWorkdir()` 调
/// （`$effect.pre`，赶在这一帧的 DOM 更新之前换，不然会先闪一下上一个目录的面板）。
///
/// 为什么按**目录**而不按会话：终端 / 文件 / 浏览器都是「这个工作目录」的资源 —— 一个项目
/// 一条终端才是对的，一条会话一条终端的话，来回切会话就一直在重开 shell、重载页面。
/// 真正只属于某条会话的（动态 / 代码变更）本来就是读当前会话的数据，共用一个 tab 不会串。
///
/// 两种「换 key」要**带走**右栏（整个重置太突兀）：
///   · 会话没变、目录变了（hero 里选目录 / 「···」改工作目录）；
///   · 空会话 → 首条消息落库（`''` → 真 uuid）。
export function switchRightScope(key: string, thread: string) {
  if (key === rightTabs.scope) {
    scopeThread = thread;
    return;
  }
  const carry = scopeThread === thread || (scopeThread === '' && thread !== '');
  scopeThread = thread;
  const prev = rightTabs.scope;
  scopes.set(prev, { tabs: rightTabs.tabs, activeId: rightTabs.activeId, used });
  let next = scopes.get(key);
  if (!next && carry) {
    next = scopes.get(prev);
    if (next) {
      scopes.delete(prev);
      scopes.set(key, next);
    }
  }
  if (!next) {
    next = { tabs: [], activeId: null, used: new Map() };
    scopes.set(key, next);
  }
  rightTabs.scope = key;
  rightTabs.tabs = next.tabs;
  rightTabs.activeId = next.activeId;
  used = next.used;
}

// ── 数据加载 ──

/// 当前作用域那一条连接（含后端补的「本机」）。函数而不是导出的 `$derived`：
/// Svelte 5 不允许从 `.svelte.ts` 导出 `$derived`，调用方写 `$derived(currentConnection())` 即可。
export function currentConnection(): Connection | null {
  return cfg.data?.connection.find((c) => c.name === activeConnection.name) ?? null;
}

/// 当前作用域有没有Projecty身份。空 Key = 「本机」—— 本地能力照常，后端代理 / 自动执行不做。
export function isConnected(): boolean {
  return (currentConnection()?.api_key ?? '').trim() !== '';
}

export async function loadConfig() {
  cfg.loading = true;
  cfg.error = null;
  cfg.workdirProblems = [];
  try {
    const resp = await api.config();
    if (resp.error) {
      cfg.error = resp.error;
      cfg.data = null;
      return;
    }
    cfg.workdirProblems = resp.workdir_problems ?? [];
    cfg.data = resp.config;
    // 零连接不再拦门：后端会补一条「本机」，本地聊天 / 文件 / 定时任务直接用。
    // 只在真的一条都没有（旧后端 / 读失败兜底）时退回空作用域。
    if (cfg.data) {
      const conns = cfg.data.connection;
      if (conns.length === 0) {
        setActiveConnection(null);
      } else {
        const last = activeConnection.name;
        const exists = last && conns.some((c) => c.name === last);
        if (!exists) {
          setActiveConnection(conns[0].name);
        }
      }
      maybeStartOnboarding();
    }
  } catch (e) {
    cfg.error = e instanceof Error ? e.message : String(e);
  } finally {
    cfg.loading = false;
  }
}

export async function loadClients() {
  clients.loading = true;
  clients.error = null;
  try {
    clients.data = await api.clients();
  } catch (e) {
    clients.error = e instanceof Error ? e.message : String(e);
  } finally {
    clients.loading = false;
  }
}

/// 把一条连接写进配置（新建或编辑），成功后选中它。**不收弹窗** ——
/// 连接弹窗和首跑引导共用这一半，写完各自决定下一步（关弹窗 / 进第二步）。
///
/// ⚠️ 按**名字**找槽位就够了：连接没有 id，名字就是主键，而它**建好就不能改**
///    （编辑弹窗里输入框只读）。真按新名字找不着就会 `push` 出一条新连接、老的还在 ——
///    那正是 2026-10-26 用户报的「改个名字，会话全消失」：会话还挂在老名字下，激活的
///    却换成了新的空连接。
export async function putConnection(conn: Connection, editing: boolean) {
  if (!cfg.data) {
    // 首次:还没有完整 Config,造一份默认的
    cfg.data = {
      api_url: 'https://projecty.workbuddy.cn',
      use_system_proxy: true,
      notify_sound: true,
      connection: [],
      assistant: { keys: {} }
    };
  }
  const idx = cfg.data.connection.findIndex((c) => c.name.trim() === conn.name.trim());
  if (idx >= 0) {
    // 新建却撞上已有名字 ⇒ 拦住。不拦就是**静默覆盖**另一条连接的 api_key / 目录
    // （名字是主键，`[idx] = conn` 看不出这是「新建」还是「编辑」）。
    if (!editing) {
      throw new Error(`已经有叫「${conn.name.trim()}」的员工了，换个名字`);
    }
    cfg.data.connection[idx] = conn;
  } else {
    cfg.data.connection.push(conn);
  }
  await api.putConfig(cfg.data);
  await loadConfig();
  setActiveConnection(conn.name);
}

/// 保存连接(新建或编辑),成功后重载配置 + 选中它 + 收弹窗。
export async function saveConnection(conn: Connection) {
  await putConnection(conn, !!setupModal.editing);
  setupModal.open = false;
  setupModal.editing = null;
}

/// 首跑引导第二步：把一家 provider 写进配置并落盘。
/// 在副本上改 —— PUT 失败时界面里的 `cfg.data` 不能半截生效。
export async function saveProviderKey(v: ProviderFormValue) {
  if (!cfg.data) throw new Error('配置还没读出来');
  const body = JSON.parse(JSON.stringify(cfg.data)) as Config;
  applyProvider(body, v);
  await api.putConfig(body);
  cfg.data = body;
}

/// 删一条连接。**连带项由后端一并收掉**（会话 / 执行记录 / 定时任务 / 机器人 / 记忆），
/// 磁盘上的工作目录保留 —— 那里面是用户自己的文件。
///
/// ⚠️ 删的正是当前连接时，`loadConfig` 会落到列表第一条（没有真连接就是「本机」），
///    会话状态由 `onConnectionChange` 跟着清。
export async function deleteConnection(name: string) {
  await api.deleteConnection(name);
  closeSetupModal();
  await loadConfig();
}
