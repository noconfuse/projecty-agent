<script lang="ts">
  // 右栏「动态」= **这一轮（和之前每一轮）调了哪些 MCP 工具**（2026-10-25 重做）。
  //
  // 用户要的很窄，就三件事：
  //   ① 右窄列 = 这条会话的**轮次列表**，一轮一条（`第 N 轮 / 时间 / 次数 · 变更数`）；
  //      这一轮没有 MCP 调用 ⇒ 不产生记录（列表里就没有它）。
  //   ② 左宽列 = 选中那一轮的**云端实体变更**（2026-11-10 重排）：按实体（任务 / 文档 /
  //      项目 / 周期…）归成一张张卡 —— 这次操作动了哪个实体、哪个字段怎么变，摊成
  //      「字段 | 值」两列表格：标量字段（状态/负责人/日期）是 `− 旧值 / + 新值` 两行，
  //      正文类字段（评论「内容」、任务「描述」）是 markdown，由后端渲染好、走全局 `.md-body`，
  //      **超高就滚动**（`.dv-prose` 的上限），不把整轮撑成几屏。
  //   ③ 工具调用的入参/出参**不再是主体** —— 那部分是回复流里已经有的东西，抄过来只是
  //      把「动态」变成第二份聊天记录。它们退到卡片底下的「技术细节」折叠里（当前轮默认
  //      展开：一轮刚开始还没有实体变更卡，不展开就是一片空白；切到历史轮再收起）。
  //      轮次里**只查询、没改动**时也只留一行淡字，不摆一串工具行。
  //      例外：wiki 局部改走 collab 通道、后端刻意不写 operation_logs ⇒ 没有真实产物，
  //      由 `$lib/wiki-feed` 从写工具事件补一张卡（见 turns 的 changes），仍走同一套实体卡渲染。
  //   ④ 选中的是**当前这一轮**时，内容跟着 `/api/feed` 的 2s 轮询实时长出来（没结束的转圈）
  //      —— 但**只在用户贴着底的时候跟着长**，往上翻看历史就停手（判据在 `$lib/stick`，和主会话、思考块同一份）。
  //
  // ⚠️ 高危变更（待审批单）**不在这里**（2026-10-25 用户：「不需要这个高危清单」）：
  //    审批在网页端 → 通知中心 → 「待审批」tab，agentd 只做调用记录。
  // ⚠️ 轮次边界来自 `/api/feed` 的 `turn_marks`（agentd `Status::turn_marks`）：
  //    终端按回车 / 重开终端 / 内置助手起跑时追加。只拿「当前这一轮」的起点画不出列表。
  // ⚠️ 云端变更（`items`）是**连接级**的（按这把 API Key 算），没有 thread 归属 ⇒
  //    按时间窗塞进对应轮次，再挂到「时间窗覆盖它」的那次调用上。同一个连接同时跑两条
  //    会话时会串（老实现也一样），要精确得让 mcp-adapter 上报 call id，这次没动。
  import { tick } from 'svelte';
  import { api, type Artifact, type RunRecord, type ToolEvent } from '$lib/api/client';
  import { activeConnection, openTab } from '$lib/stores/app.svelte';
  import { layout } from '$lib/stores/layout.svelte';
  import { openWikiPath } from '$lib/stores/wiki-doc.svelte';
  import { openTaskPath } from '$lib/stores/task-doc.svelte';
  import { webUrlFor } from '$lib/webopen';
  import { entityOf, type EntityTarget } from '$lib/feedEntity';
  import { auditActionText, targetTypeText } from '$lib/auditActions';
  import { wikiToolArtifacts } from '$lib/wiki-feed';
  import { chat } from '$lib/stores/chat.svelte';
  import { pushError } from '$lib/stores/errors.svelte';
  import { askConfirm } from '$lib/dialog.svelte';
  import { streamBody } from '$lib/streamBody';
  import { toolLabel } from '$lib/toolLabels';
  import Icon from '$lib/components/Icon.svelte';
  import Empty from '$lib/components/Empty.svelte';
  import Loading from '$lib/components/Loading.svelte';
  import { atMs } from '$lib/time';
  import type { Stick } from '$lib/stick';
  import { diffRows, type DiffRow } from '$lib/feedDiff';

  let { active = false }: { active?: boolean } = $props();

  // ── 数据（`/api/feed` 2s 一轮全量拉）──
  let feedItems = $state<Artifact[]>([]);
  let toolEvents = $state<ToolEvent[]>([]);
  let turnMarks = $state<string[]>([]);
  let clearBusy = $state(false);

  // ── 视图 ──
  /// null = 跟当前这一轮；点了右列某条 = 单看那一轮
  let selected = $state<string | null>(null);
  /// 展开了参数/结果的那次调用（同一时刻只开一个）
  let expanded = $state<string | null>(null);
  /// 「技术细节」折叠开没开（工具调用的入参/出参；当前轮默认展开、历史轮收起）
  let techOpen = $state(true);
  /// 面板宽度：窄到放不下两栏时列表改成顶部横条（右栏最小 260px，硬挤会谁都看不清）
  let panelW = $state(0);
  let chainEl = $state<HTMLDivElement | null>(null);
  /// 贴底判据：和主会话、思考块共用 `$lib/stick`（用户意图 + 内容/视口变化），
  /// 这里不再自己维护 `pinned` / `onscroll`。
  let stick: Stick | null = null;
  const narrow = $derived(panelW > 0 && panelW < 380);

  $effect(() => {
    // 不可见的「动态」tab 不轮询：2 秒一拍的 /api/feed 在后台白跑。
    if (!active) return;
    const conn = activeConnection.name;
    const thread = chat.selectedId;
    if (!conn) return;
    let dead = false;
    const load = async () => {
      try {
        const j = await api.feed(conn, thread);
        if (dead) return;
        feedItems = j.items || [];
        toolEvents = j.tool_events || [];
        // 老后端没有 `turn_marks` ⇒ 退回「当前这一轮的起点」（列表只有一条，至少不瞎）
        turnMarks =
          j.turn_marks && j.turn_marks.length > 0
            ? j.turn_marks
            : j.turn_started_at
              ? [j.turn_started_at]
              : [];
        // 新的操作长出来时跟着往下走 —— **只在用户本来就贴着底的时候**。
        // 判据只有 `stick.pinned` 这一条；别拿几何猜，见下面那条 effect 的注释。
        await tick();
        if (dead || !active || !chainEl || !(stick?.pinned ?? true)) return;
        if (activeTurn?.isCurrent) stick?.pin();
      } catch (e) {
        console.error('[FeedPanel] feed fetch failed:', e);
      }
    };
    void load();
    const id = setInterval(load, 2000);
    return () => {
      dead = true;
      clearInterval(id);
    };
  });

  // 换连接 / 换会话 ⇒ 回到「跟当前轮」
  $effect(() => {
    void activeConnection.name;
    void chat.selectedId;
    selected = null;
    expanded = null;
  });

  // ── 轮次 ──────────────────────────────────────────────────────────

  interface Turn {
    /// 起点 ISO（同一时刻只可能有一轮，直接当 key 用）
    startAt: string;
    /// 第几轮（从 1 数；只按 agentd 记得的起点算）
    n: number;
    isCurrent: boolean;
    calls: ToolEvent[];
    changes: Artifact[];
  }

  /// 轮次起点（升序）。一条都没有但有调用 ⇒ 拿第一条调用兜底，至少画出一轮。
  const marks = $derived.by(() => {
    const m = turnMarks
      .filter((s) => !!s)
      .slice()
      .sort((a, b) => atMs(a) - atMs(b));
    if (m.length > 0) return m;
    const first = toolEvents[0]?.at;
    return first ? [first] : [];
  });

  /// 把调用和云端变更按起点切成一轮一轮（左闭右开）。
  const turns = $derived.by<Turn[]>(() => {
    const ms = marks;
    const out: Turn[] = [];
    for (let i = 0; i < ms.length; i++) {
      const start = ms[i];
      const next = ms[i + 1] ?? null;
      const lo = i === 0 ? Number.NEGATIVE_INFINITY : atMs(start);
      const hi = next ? atMs(next) : Number.POSITIVE_INFINITY;
      const calls = toolEvents.filter((ev) => {
        const t = atMs(ev.at);
        return t >= lo && t < hi;
      });
      const real = feedItems.filter((a) => {
        const t = atMs(a.at);
        return t >= lo && t < hi;
      });
      out.push({
        startAt: start,
        n: i + 1,
        isCurrent: i === ms.length - 1,
        calls,
        // wiki 局部改走 collab、后端刻意不写 operation_logs ⇒ 这一轮的 items 里没有它。
        // 从工具事件补一张变更行（含 old→new diff），复用实体卡那套渲染；真实卡已有就不重复。
        changes: [...real, ...wikiToolArtifacts(calls, real)]
      });
    }
    return out;
  });

  /// 右列：**有调用**的轮次，新的在上（没调用的一轮不产生记录）
  const rows = $derived.by(() => turns.filter((t) => t.calls.length > 0).slice().reverse());

  const currentTurn = $derived(turns.length > 0 ? turns[turns.length - 1] : null);

  /// 左列画哪一轮：点过的 > 当前这一轮（没有调用也画，好让用户知道「在等」）
  const activeTurn = $derived.by<Turn | null>(() => {
    if (selected) {
      const hit = rows.find((t) => t.startAt === selected);
      if (hit) return hit;
    }
    return currentTurn ?? rows[0] ?? null;
  });

  /// 新轮开始 / 重新打开「动态」tab ⇒ 回到「跟当前轮」。
  /// 之前 `selected` 只在换会话、清空动态时清，手动点过一轮后就一直钉在那儿 ——
  /// 新轮起来也不回来。这里只认这两个时机：轮次起点没变时 2 秒轮询不会打断
  /// 正在看的历史轮。离开 tab 时把 lastFocus 归零，下次打开才算「重新打开」。
  let lastFocus = '';
  $effect(() => {
    const key = active ? (currentTurn?.startAt ?? '') : '';
    if (!key) {
      lastFocus = '';
      return;
    }
    if (key === lastFocus) return;
    lastFocus = key;
    selected = null;
    expanded = null;
  });

  interface ChainNode {
    key: string;
    /// null = 这条变更找不到对应的调用（例如后台进程改的）
    ev: ToolEvent | null;
    changes: Artifact[];
  }

  /// 链：一次调用一个节点，云端变更挂到「时间窗覆盖它」的那次调用上。
  const nodes = $derived.by<ChainNode[]>(() => {
    const t = activeTurn;
    if (!t) return [];
    const out: ChainNode[] = t.calls.map((ev) => ({ key: ev.id, ev, changes: [] as Artifact[] }));
    const orphan: Artifact[] = [];
    for (const a of t.changes) {
      const ta = atMs(a.at);
      let hit: ChainNode | null = null;
      for (const nd of out) {
        const s = atMs(nd.ev!.at);
        // 没结束的调用给 90 秒宽限：长事务（建项目、批量改）比默认窗口久
        const e = nd.ev!.finished_at ? atMs(nd.ev!.finished_at) : s + 90_000;
        if (ta >= s - 1000 && ta <= e + 1000) hit = nd;
      }
      if (!hit) {
        // 落在所有窗口之外（写操作常在 `end` 上报之后才落审计）⇒ 挂到它之前最近那次调用
        let best = -1;
        for (let i = 0; i < out.length; i++) if (atMs(out[i].ev!.at) <= ta) best = i;
        if (best >= 0) hit = out[best];
      }
      if (hit) hit.changes.push(a);
      else orphan.push(a);
    }
    if (orphan.length > 0) {
      out.push({ key: `orphan-${orphan[0].id}`, ev: null, changes: orphan });
    }
    return out;
  });

  // ── 变更按**实体**归类（左栏的主体） ─────────────────────────────────
  // 2026-11-10 用户：「动态 tab 的目录是让用户能可视化的方式看到Projecty云端的数据实体
  // 视图 / 变更」—— 所以主体是**实体卡**，不是工具调用行。归类键用 `label`：后端已经把它
  // 拼成「任务短键 + 标题」/ 文档名 / 项目名（见 `runner.rs::ActivityRow::into_artifact`），
  // 同一条任务上的「改字段」「发评论」「记工时」自然并成一张卡。
  // `label` 为空时退回 `target_type:target_id`，再不行用产物 id —— 宁可各占一张卡，
  // 也不能把两个实体并到一起。
  interface ChangeGroup {
    key: string;
    label: string;
    items: Artifact[];
    /// 「在Projecty里打开」的目标（点卡片右上角那个小链接图标）
    link: EntityTarget | null;
    /// 卡片图标（按实体类型，跟原来变更行同一套）
    icon: ReturnType<typeof iconOf>;
  }

  /// 实体类型中文（表在 `$lib/auditActions`，和网页端审计页同一份；桌面端是符号链接）。
  function typeName(a: Artifact): string {
    const t = String(a.target_type ?? '');
    return targetTypeText(t) || '实体';
  }

  /// 一条变更的动作短语（「新建任务」「发表评论」…）。
  /// ⚠️ 文案表在 `$lib/auditActions`（静态枚举，和网页端审计页同一套词汇），这里不再
  ///    自己 `includes('create')` 猜 —— 猜法会把 `comment_created` 读成「新建评论」。

  const changeGroups = $derived.by<ChangeGroup[]>(() => {
    const t = activeTurn;
    if (!t) return [];
    const map = new Map<string, ChangeGroup>();
    for (const a of t.changes) {
      const d = (a.detail ?? {}) as Record<string, unknown>;
      const label = String(a.label ?? '').trim();
      const key = label || `${String(a.target_type ?? '')}:${String(d.target_id ?? '') || a.id}`;
      let g = map.get(key);
      if (!g) {
        g = { key, label: label || typeName(a), items: [], link: null, icon: 'dot' };
        map.set(key, g);
      }
      g.items.push(a);
    }
    const out = [...map.values()];
    for (const g of out) {
      // 卡片代表的是**实体本身**：同组里既有字段改动又有评论时，右上角入口先认实体
      // （任务 / 文档），别因为最后写了条评论就把入口定到 `?comment=` 上。
      const own = g.items.filter((a) => a.target_type !== 'comment');
      g.link = entityOf(null, own.length > 0 ? own : g.items);
      g.icon = iconOf(own[0] ?? g.items[0]);
    }
    return out;
  });

  /// 还在跑的那次调用（抬头给一行「正在调用 xxx…」，不然实时感全靠每 2 秒刷一次）
  const runningCall = $derived(activeTurn?.calls.find((e) => !e.finished_at) ?? null);

  /// 这一轮失败的调用数。只读的轮次里没有变更卡可以承载「失败」，得在状态行上直接说，
  /// 否则「没有改动任何数据」会把一次报错读成「一切正常」。
  const errCount = $derived(activeTurn?.calls.filter((e) => e.is_error).length ?? 0);

  /// 滚动区交给 `$lib/stick`；内容容器（`.chain`）长高时它负责贴底。
  /// 创建/销毁在 `use:streamBody`（onstick 交句柄）；这里只管内容整块换掉时重新认内容容器。
  /// ⚠️ 判据是「用户意图」不是几何：往上翻看历史后，2 秒一拍的新数据不会再把人拽回底部
  /// （2026-11-04 用户报过「手动滚动上去，内容依然会滚动到底部」）。
  $effect(() => {
    void nodes.length;
    void activeTurn?.startAt;
    const el = chainEl;
    if (!el) return;
    const inner = el.firstElementChild;
    if (inner) stick?.observe(inner);
  });

  /// 换看哪一轮：当前这轮落到最新那条，翻看历史的从它的头读起。
  /// 判据带上 selected：从历史轮切回当前轮时轮次起点没变，但滚动位置和技术细节
  /// 还停在历史轮那套状态，得一并重置。
  let lastKey = '';
  let lastSelected: string | null = null;
  $effect(() => {
    const t = activeTurn;
    if (!active || !chainEl || !t) return;
    if (t.startAt === lastKey && selected === lastSelected) return;
    lastKey = t.startAt;
    lastSelected = selected;
    // 换轮次：当前轮展开技术细节（刚起轮还没有实体变更卡，收起就是空白），
    // 历史轮收起；展开的调用一律重置 —— 上一轮展开的参数别带进这一轮。
    techOpen = t.isCurrent;
    expanded = null;
    if (t.isCurrent) {
      stick?.pin();
    } else {
      stick?.release();
      chainEl.scrollTop = 0;
    }
  });

  // ── 这一轮是谁发起的（只在能对上 RunRecord 时才有；CLI 的轮次对不上 ⇒ 空）──
  const runs = $derived.by(() => {
    const list: RunRecord[] = (chat.detail?.thread ?? []).map((t) => t.run);
    if (chat.detail) list.push(chat.detail);
    return list.sort((a, b) => atMs(a.at) - atMs(b.at));
  });

  function runOf(t: Turn): RunRecord | null {
    const at = atMs(t.startAt);
    let best: RunRecord | null = null;
    let gap = 5000;
    for (const r of runs) {
      const d = Math.abs(atMs(r.at) - at);
      if (d <= gap) {
        gap = d;
        best = r;
      }
    }
    return best;
  }

  function turnLabel(t: Turn): string {
    const r = runOf(t);
    const p = (r?.prompt ?? '').trim();
    if (p) return p;
    const s = (r?.trigger?.summary ?? '').trim();
    if (s) return s;
    switch (r?.event_type ?? '') {
      case 'manual.run':
        return '我发起的这一轮';
      case 'im.run':
        return '群里派来的这一轮';
      case 'schedule.run':
        return '定时任务';
      case 'task.assigned':
        return '派活触发';
      default:
        return '';
    }
  }

  // ── 点开云端实体 ──────────────────────────────────────────────────
  // 「这一行改了Projecty里的什么」→ 文档收到右栏「知识库」tab，任务收到独立详情 tab，其余实体仍走浏览器 tab。
  // ⚠️ 只有**用户点**才打开。写文档那种「人在浏览器里看着内容合并进来」的自动打开
  //    归 `chat.svelte.ts::startFeedAutoOpen`，两者别混（2026-11-09 用户：非流式编辑
  //    文档没必要自动弹浏览器，但每一行都应该能点进去）。
  // ⚠️ `openTab` 对 browser 按源归一 id：同源实体复用同一个 tab 并更新 payload，
  //    反复点不会开一堆；票据由 `webUrlFor` 每次现换（一次性、5 分钟）。
  async function openEntity(t: EntityTarget) {
    try {
      if (openWikiPath(t.path, t.label)) return;
      if (openTaskPath(t.path, t.label)) return;
      const url = await webUrlFor(t.path);
      openTab({ id: `browser-${t.path}`, kind: 'browser', label: t.label, payload: url });
      if (!layout.rightOpen) layout.rightOpen = true;
    } catch (e) {
      pushError('promise', `打开Projecty实体失败：${e instanceof Error ? e.message : String(e)}`);
    }
  }

  // ── 小工具 ────────────────────────────────────────────────────────
  // 工具名的中文表和 `mcp__server__` 前缀剥离都在 `$lib/toolLabels`（四处工具行共用一份）。

  /// 参数的一行摘要（有业务键就优先显示它）
  function argHint(args?: string | null): string {
    if (!args) return '';
    try {
      const o = JSON.parse(args) as Record<string, unknown>;
      for (const k of ['task_key', 'task_id', 'project_key', 'query', 'keyword', 'name', 'title']) {
        const v = o[k];
        if (typeof v === 'string' && v.trim()) return `${k}=${v.trim()}`;
      }
      return JSON.stringify(o).slice(0, 64);
    } catch {
      return String(args).slice(0, 64);
    }
  }

  function prettyJson(s?: string | null): string {
    if (!s) return '';
    try {
      return JSON.stringify(JSON.parse(s), null, 2);
    } catch {
      return s;
    }
  }

  function nodeState(ev: ToolEvent): 'running' | 'ok' | 'err' {
    if (!ev.finished_at) return 'running';
    return ev.is_error ? 'err' : 'ok';
  }

  /// 整轮的状态：有一次失败就算失败，还在跑就算运行中
  function turnState(t: Turn): 'running' | 'ok' | 'err' {
    if (t.calls.some((e) => !e.finished_at)) return 'running';
    if (t.calls.some((e) => e.is_error)) return 'err';
    return 'ok';
  }

  /// 「N 次操作 · M 条改动」。以前写「M 处变更」，人拿它去数卡片里的字段行，
  /// 数出来对不上 —— 这个数其实是**审计记录条数**，不是字段个数。
  function countText(t: Turn): string {
    return `${t.calls.length} 次操作${t.changes.length ? ` · ${t.changes.length} 条改动` : ''}`;
  }
  /// 窄列的短版：「4 次 · 2 条」
  function countShort(t: Turn): string {
    return `${t.calls.length} 次${t.changes.length ? ` · ${t.changes.length} 条` : ''}`;
  }

  function fmtTime(iso?: string | null): string {
    if (!iso) return '';
    const d = new Date(iso);
    if (Number.isNaN(d.getTime())) return '';
    const p = (n: number) => String(n).padStart(2, '0');
    const now = new Date();
    const sameDay =
      d.getFullYear() === now.getFullYear() &&
      d.getMonth() === now.getMonth() &&
      d.getDate() === now.getDate();
    const hm = `${p(d.getHours())}:${p(d.getMinutes())}`;
    return sameDay ? hm : `${p(d.getMonth() + 1)}-${p(d.getDate())} ${hm}`;
  }

  function fmtDurMs(ms?: number | null): string {
    if (ms == null) return '';
    if (ms < 1000) return `${ms} ms`;
    const s = ms / 1000;
    if (s < 60) return `${s.toFixed(1)} 秒`;
    return `${Math.floor(s / 60)} 分 ${String(Math.round(s % 60)).padStart(2, '0')} 秒`;
  }

  function iconOf(a: Artifact): 'edit' | 'chat' | 'folder' | 'save' | 'dot' {
    switch (String(a.target_type ?? '')) {
      case 'task':
        return 'edit';
      case 'comment':
        return 'chat';
      case 'wiki':
        return 'save';
      case 'project':
      case 'milestone':
      case 'period':
      case 'department':
        return 'folder';
      default:
        return 'dot';
    }
  }

  // diff 规则（谁算新增）在 `$lib/feedDiff`，有单测。
  // 2026-11-24 用户拍板：撤掉「本轮共同改动」和「批量新建」两层折叠 —— 概念绕，
  // 直接铺实体卡更好扫；卡内按步骤排时间线这一层保留。

  async function clearAll() {
    const conn = activeConnection.name;
    if (!conn || clearBusy) return;
    const ok = await askConfirm(
      '清空动态',
      `「${conn}」的动态数据会被清空，不影响后端的审计日志。`,
      { ok: '清空', danger: true }
    );
    if (!ok) return;
    clearBusy = true;
    try {
      await api.clearFeed(conn);
      feedItems = [];
      toolEvents = [];
      turnMarks = [];
      selected = null;
      expanded = null;
    } catch (e) {
      pushError('promise', `清空动态失败：${e instanceof Error ? e.message : String(e)}`);
    } finally {
      clearBusy = false;
    }
  }
</script>

{#snippet callChain()}
  <div class="chain">
    {#each nodes.filter((nd) => nd.ev) as nd (nd.key)}
      <div class="nd" data-s={nd.ev ? nodeState(nd.ev) : 'ok'}>
        <span class="nd-rail"><span class="nd-dot"></span></span>
        <div class="nd-main">
          {#if nd.ev}
            {@const st = nodeState(nd.ev)}
            {@const link = entityOf(nd.ev, nd.changes)}
            <div class="nd-head">
              <button
                class="nd-toggle"
                title={expanded === nd.ev.id ? '收起参数与结果' : '展开参数与结果'}
                onclick={() => (expanded = expanded === nd.ev!.id ? null : nd.ev!.id)}
              >
                <span class="nd-ico">
                  {#if st === 'running'}
                    <span class="nd-spin"></span>
                  {:else if st === 'err'}
                    <Icon name="close" size={10} />
                  {:else}
                    <Icon name="check" size={10} />
                  {/if}
                </span>
                <span class="nd-name" title={nd.ev.tool}>{toolLabel(nd.ev.tool)}</span>
                {#if argHint(nd.ev.args)}
                  <span class="nd-arg">{argHint(nd.ev.args)}</span>
                {/if}
                <span class="nd-state">
                  {#if st === 'running'}
                    运行中…
                  {:else if st === 'err'}
                    失败
                  {:else if nd.ev.duration_ms != null}
                    {fmtDurMs(nd.ev.duration_ms)}
                  {:else}
                    成功
                  {/if}
                </span>
              </button>
              {#if link}
                <button
                  class="nd-open"
                  title={`在Projecty里打开：${link.path}`}
                  aria-label="打开对应的Projecty实体"
                  onclick={() => void openEntity(link)}
                >
                  <Icon name="link" size={11} />
                </button>
              {/if}
            </div>
            {#if expanded === nd.ev.id}
              <div class="nd-detail pj-selectable">
                {#if nd.ev.args}
                  <pre class="dt-pre in">{prettyJson(nd.ev.args)}</pre>
                {/if}
                {#if nd.ev.error}
                  <pre class="dt-pre err">{nd.ev.error}</pre>
                {:else if nd.ev.result}
                  <pre class="dt-pre out">{nd.ev.result}</pre>
                {/if}
              </div>
            {/if}
          {:else}
            {@const link = entityOf(null, nd.changes)}
            <div class="nd-head static">
              <span class="nd-ico"><Icon name="alert" size={10} /></span>
              <span class="nd-name">Projecty里的变更</span>
              <span class="nd-arg">不知道是哪一步改的</span>
              {#if link}
                <button
                  class="nd-open"
                  title={`在Projecty里打开：${link.path}`}
                  aria-label="打开对应的Projecty实体"
                  onclick={() => void openEntity(link)}
                >
                  <Icon name="link" size={11} />
                </button>
              {/if}
            </div>
          {/if}
        </div>
      </div>
    {/each}
  </div>
{/snippet}

<div class="fd" bind:clientWidth={panelW}>
  {#if turns.length === 0}
    {#if chat.loading}
      <div class="fd-load"><Loading size="lg" /></div>
    {:else}
      <Empty
        icon="activity"
        text="还没有操作记录"
        note="助手在Projecty里查过什么、改过什么，一轮一条记在这里"
      />
    {/if}
  {:else}
    <div class="fd-body" class:narrow>
      <!-- 左：选中那一轮的调用链 -->
      <div class="fd-chain">
        {#if activeTurn}
          <div class="ch-head">
            <div class="ch-top">
              <span class="ch-n">第 {activeTurn.n} 轮</span>
              {#if activeTurn.isCurrent}<span class="ch-live">当前</span>{/if}
              <span class="ch-count">{countText(activeTurn)}</span>
            </div>
            <div class="ch-meta">
              <span class="ch-time">{fmtTime(activeTurn.startAt)}</span>
              {#if turnLabel(activeTurn)}
                <span class="ch-label" title={turnLabel(activeTurn)}>{turnLabel(activeTurn)}</span>
              {/if}
            </div>
          </div>
          <div
            class="ch-scroll"
            use:streamBody={{ pin: true, threshold: 40, onstick: (s) => (stick = s) }}
            bind:this={chainEl}
          >
            {#if nodes.length === 0 && changeGroups.length === 0}
              <Empty icon="activity" text="这一轮助手没有查改Projecty里的东西" size="sm" />
            {:else}
              {#if runningCall}
                <div class="chg-live">
                  <span class="nd-spin"></span>
                  <span>正在调用 <b>{toolLabel(runningCall.tool)}</b>…</span>
                </div>
              {/if}

              {#if changeGroups.length > 0}
                <div class="chg-list">
                  {#each changeGroups as g (g.key)}
                    {@const glink = g.link}
                    <section class="ent">
                      <div class="ent-h">
                        <span class="ent-ico"><Icon name={g.icon} size={11} /></span>
                        <span class="ent-l" title={g.label}>{g.label}</span>
                        <span class="ent-n" title={`这条实体有 ${g.items.length} 条改动记录`}>
                          {g.items.length} 条
                        </span>
                        {#if glink}
                          <button
                            class="ent-open"
                            title={`在Projecty里打开「${g.label}」：${glink.path}`}
                            aria-label={`在Projecty里打开 ${g.label}`}
                            onclick={() => void openEntity(glink)}
                          >
                            <Icon name="link" size={11} />
                          </button>
                        {/if}
                      </div>
                      <!-- 卡内是「这一步做了什么」的时间线，不再把每次操作都套一层卡片。 -->
                      <div class="steps">
                        {#each g.items as a (a.id)}
                          {@const dr = diffRows(a.detail)}
                          <div class="st">
                            <span class="st-rail"><span class="st-dot"></span></span>
                            <div class="st-body">
                              <div class="st-h">
                                <span class="st-act">{auditActionText(String(a.action ?? ''))}</span>
                                {#if a.at}<span class="st-time">{fmtTime(a.at)}</span>{/if}
                              </div>
                              {#if dr.length > 0}
                                <!-- 字段 | 值 两列：字段名列自动等宽、值列自动对齐。
                                     长正文（评论 / 描述）的高度上限在 `.dv-prose`：超出滚动，
                                     全文点卡片右上角进实体看。 -->
                                <table class="dv-tbl">
                                  <tbody>
                                    {#each dr as d}
                                      <tr>
                                        <th class="dv-k" scope="row">{d.label}</th>
                                        <td class="dv-v">
                                          {#if d.html}
                                            <!-- 正文（评论/描述）：后端渲染好的 markdown，和回答同一个排版 -->
                                            <div class="md-body dv-prose">{@html d.html}</div>
                                          {:else}
                                            {#if d.before !== null}
                                              <div class="dline del" title={d.before}><span class="dg">−</span>{d.before}</div>
                                            {/if}
                                            <div class="dline" class:add={!d.neutral} title={d.after}>
                                              {#if !d.neutral}<span class="dg">+</span>{/if}{d.after}
                                            </div>
                                          {/if}
                                        </td>
                                      </tr>
                                    {/each}
                                  </tbody>
                                </table>
                              {:else if a.human_summary}
                                <div class="dchg-s">{a.human_summary}</div>
                              {/if}
                            </div>
                          </div>
                        {/each}
                      </div>
                    </section>
                  {/each}
                </div>
              {:else}
                <!-- 只读的一轮（2026-11-14 用户：「设计有点怪」→「卡片不太符合整体」）：
                     状态和明细本来是同一件事 ⇒ 合成**一行**，整行就是展开开关。原来这里是
                     「一句说明 + 两条通栏细线 + 一行折叠」：两条线夹着一行字像表格空行，
                     「8」在三处各数一遍，真正有内容的明细反倒被压到最淡。
                     也**不套卡片**：这张面板里带边框的卡片只代表实体（上面那些 `.ent`），
                     一行状态套上边框立刻像输入框/空表格行。这里走「行」的语言，同 `.chg-live`。 -->
                <div class="ro">
                  <button
                    class="ro-btn"
                    aria-expanded={techOpen}
                    title={techOpen ? '收起工具调用明细' : '展开工具调用明细（参数与结果）'}
                    onclick={() => (techOpen = !techOpen)}
                  >
                    <span class="ro-ico" class:danger={errCount > 0}>
                      <Icon name={errCount > 0 ? 'alert' : 'shield'} size={13} />
                    </span>
                    <span class="ro-t">
                      没有改动任何数据{#if errCount > 0}<span class="ro-err">· {errCount} 次调用失败</span>{/if}
                    </span>
                    <span class="ro-tech">技术细节</span>
                    <span class="tech-chev" class:down={techOpen}></span>
                  </button>
                  {#if techOpen}
                    <div class="ro-body">
                      {@render callChain()}
                    </div>
                  {/if}
                </div>
              {/if}

              {#if changeGroups.length > 0 && activeTurn.calls.length > 0}
                <div class="tech">
                  <button
                    class="tech-btn"
                    aria-expanded={techOpen}
                    title={techOpen ? '收起工具调用明细' : '展开工具调用明细（参数与结果）'}
                    onclick={() => (techOpen = !techOpen)}
                  >
                    <span>技术细节</span>
                    <span class="tech-chev" class:down={techOpen}></span>
                  </button>
                  {#if techOpen}
                    <div class="tech-list">
                      {@render callChain()}
                    </div>
                  {/if}
                </div>
              {/if}
            {/if}
          </div>
        {/if}
      </div>

      <!-- 右：这条会话的调用记录（一轮一条） -->
      <div class="fd-turns">
        <div class="tr-head">
          <span class="tr-title">记录</span>
          <button
            class="tr-clear"
            disabled={clearBusy}
            title="清空这个员工的动态数据"
            onclick={clearAll}
          >
            清空
          </button>
        </div>
        <div class="tr-list">
          {#each rows as r (r.startAt)}
            <button
              class="trow"
              class:on={activeTurn?.startAt === r.startAt}
              title={`第 ${r.n} 轮 · ${fmtTime(r.startAt)}${turnLabel(r) ? ` · ${turnLabel(r)}` : ''}`}
              onclick={() => (selected = r.startAt)}
            >
              <span class="trow-n">{r.n}</span>
              <span class="trow-main">
                <span class="trow-time">{fmtTime(r.startAt)}</span>
                <span class="trow-sub">{countShort(r)}</span>
              </span>
              <span class="trow-dot" data-s={turnState(r)}></span>
            </button>
          {/each}
        </div>
      </div>
    </div>
  {/if}
</div>

<style>
  .fd {
    height: 100%;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }

  /* ── 空态 ── */
  .fd-load {
    flex: 1;
    display: flex;
    align-items: center;
    justify-content: center;
  }

  /* ── 两栏：左链 / 右列表 ── */
  .fd-body {
    flex: 1;
    min-height: 0;
    display: flex;
    align-items: stretch;
  }
  .fd-chain {
    flex: 1 1 auto;
    min-width: 0;
    display: flex;
    flex-direction: column;
  }
  .fd-turns {
    flex: 0 0 138px;
    min-height: 0;
    display: flex;
    flex-direction: column;
    border-left: 1px solid var(--color-border-weak);
  }

  /* ── 左栏：轮次抬头 ── */
  .ch-head {
    flex: none;
    padding: 9px 10px 8px 12px;
    display: flex;
    flex-direction: column;
    gap: 2px;
    border-bottom: 1px solid var(--color-border-weak);
  }
  .ch-top {
    display: flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
  }
  .ch-n {
    font-size: 12px;
    font-weight: 600;
    color: var(--color-text);
    white-space: nowrap;
  }
  .ch-live {
    flex: none;
    font-size: 9.5px;
    line-height: 14px;
    padding: 0 5px;
    border-radius: 999px;
    color: var(--color-primary-strong);
    border: 1px solid color-mix(in srgb, var(--color-primary) 45%, transparent);
  }
  .ch-count {
    margin-left: auto;
    font-size: 10.5px;
    font-family: var(--font-mono);
    color: var(--color-text-muted);
    white-space: nowrap;
  }
  .ch-meta {
    display: flex;
    align-items: baseline;
    gap: 6px;
    min-width: 0;
  }
  .ch-time {
    flex: none;
    font-size: 10.5px;
    font-family: var(--font-mono);
    color: var(--color-text-faint);
  }
  .ch-label {
    font-size: 11px;
    color: var(--color-text-secondary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .ch-scroll {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    overscroll-behavior: contain;
    padding: 10px 12px 18px;
  }
  
  /* ── 左栏：节点 ── */
  .chain {
    display: flex;
    flex-direction: column;
  }
  .nd {
    display: flex;
    align-items: stretch;
  }
  .nd-rail {
    flex: 0 0 12px;
    position: relative;
    display: flex;
    justify-content: center;
  }
  /* 竖线：节点之间连起来；最后一个只画到圆点 */
  .nd-rail::before {
    content: '';
    position: absolute;
    top: 0;
    bottom: 0;
    width: 1px;
    background: var(--color-border-weak);
  }
  .nd:first-child .nd-rail::before {
    top: 7px;
  }
  .nd:last-child .nd-rail::before {
    bottom: auto;
    height: 7px;
  }
  .nd-dot {
    position: relative;
    width: 7px;
    height: 7px;
    margin-top: 6px;
    border-radius: 50%;
    background: var(--color-border-strong);
    box-shadow: 0 0 0 2px var(--color-surface-sunken);
  }
  .nd[data-s='ok'] .nd-dot {
    background: var(--color-success);
  }
  .nd[data-s='err'] .nd-dot {
    background: var(--color-danger);
  }
  .nd[data-s='running'] .nd-dot {
    background: var(--color-primary);
    animation: nd-pulse 1.2s ease-in-out infinite;
  }
  .nd-main {
    flex: 1 1 auto;
    min-width: 0;
    padding: 0 0 10px 3px;
  }
  /* 一行 = 「展开/折叠」+「打开实体」两个独立按钮：外层 div 只做布局，
     不能整个做成 button（按钮里不能再套按钮）。 */
  .nd-head {
    display: flex;
    align-items: center;
    gap: 4px;
    width: 100%;
    min-width: 0;
    padding: 2px 4px;
    border-radius: var(--radius-sm);
  }
  .nd-head:hover {
    background: var(--color-hover);
  }
  .nd-head.static {
    cursor: default;
  }
  .nd-toggle {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: center;
    gap: 5px;
    padding: 0;
    border: none;
    background: transparent;
    color: inherit;
    font: inherit;
    text-align: left;
    cursor: pointer;
  }
  /* 打开入口常驻但极淡，hover 才显形 —— 一屏十几行时不抢工具名。 */
  .nd-open {
    flex: none;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 18px;
    height: 18px;
    padding: 0;
    border: none;
    border-radius: 4px;
    background: transparent;
    color: var(--color-text-faint);
    cursor: pointer;
  }
  .nd-open:hover {
    color: var(--color-primary);
    background: var(--color-hover);
  }
  .nd-ico {
    flex: none;
    width: 12px;
    display: inline-flex;
    justify-content: center;
    color: var(--color-success);
  }
  .nd[data-s='err'] .nd-ico {
    color: var(--color-danger);
  }
  .nd[data-s='running'] .nd-ico {
    color: var(--color-primary);
  }
  .nd-name {
    flex: none;
    font-size: 11.5px;
    font-weight: 600;
    font-family: var(--font-mono);
    color: var(--color-text);
  }
  .nd-arg {
    min-width: 0;
    font-size: 10.5px;
    font-family: var(--font-mono);
    color: var(--color-text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .nd-state {
    flex: none;
    margin-left: auto;
    font-size: 10px;
    font-family: var(--font-mono);
    color: var(--color-text-faint);
  }
  /* 跟 `.at-spin` / `.cs-spin` 同一口径：12px 偶数外框 + 显式 transform-origin。
     9px 奇数时圆心落在半像素上，旋转栅格化每帧不一致 —— 看着就是「锚点不在正中心」。 */
  .nd-spin {
    display: inline-block;
    flex: none;
    width: 12px;
    height: 12px;
    border-radius: 50%;
    border: 1.5px solid var(--color-border-strong);
    border-top-color: var(--color-primary);
    transform-origin: 50% 50%;
    animation: nd-rotate 0.8s linear infinite;
  }
  @keyframes nd-rotate {
    to {
      transform: rotate(360deg);
    }
  }
  @keyframes nd-pulse {
    0%,
    100% {
      opacity: 1;
    }
    50% {
      opacity: 0.35;
    }
  }
  @media (prefers-reduced-motion: reduce) {
    .nd[data-s='running'] .nd-dot,
    .trow-dot[data-s='running'] {
      animation: none;
    }
    .nd-spin {
      animation-duration: 3s;
    }
  }

  /* 一次工具调用的**输入 / 输出**：不挂「参数」「结果」两个字（2026-11-05 用户），
     靠样式分 —— 输入 = 深底 + 中性左边线，输出 = 无底 + 主色左边线，
     失败 = 无底 + 告警色左边线和字。和内置会话的工具详情同一套（`.tool-*-detail`）。 */
  .nd-detail {
    display: flex;
    flex-direction: column;
    gap: 4px;
    margin: 3px 0 0 4px;
    padding: 5px 7px;
    border-radius: var(--radius-sm);
    /* ⚠️ 用 surface 不是 sunken：右栏底色本身就是 sunken，同色会糊成一片（只剩一圈边框） */
    background: var(--color-surface);
    border: 1px solid var(--color-border-weak);
  }
  .dt-pre {
    margin: 0;
    max-height: 180px;
    overflow: auto;
    padding: 5px 7px;
    border-left: 2px solid var(--color-border-strong);
    border-radius: var(--radius-sm);
    font-size: 10.5px;
    font-family: var(--font-mono);
    line-height: 1.45;
    color: var(--color-text-secondary);
    white-space: pre-wrap;
    word-break: break-all;
  }
  .dt-pre.in {
    background: var(--color-surface-sunken);
  }
  .dt-pre.out {
    border-left-color: var(--color-primary);
  }
  .dt-pre.err {
    border-left-color: var(--color-danger);
    color: var(--color-danger);
  }

  /* ── 左栏：实体变更卡（这一栏的主体） ─────────────────────────────
     一次操作改了哪个实体 → 一张卡；卡头是实体名，卡里一条动作一行 diff。
     工具调用不在这里（在下面的「技术细节」折叠里）。 */
  .chg-live {
    display: flex;
    align-items: center;
    gap: 6px;
    margin: 0 0 8px 2px;
    font-size: 11px;
    color: var(--color-text-muted);
  }
  .chg-live b {
    font-weight: 600;
    font-family: var(--font-mono);
    color: var(--color-text-secondary);
  }
  .chg-list {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .ent {
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-sm);
    /* 面板底色是 sunken，卡片要用 surface 才浮得起来 */
    background: var(--color-surface);
    overflow: hidden;
  }
  .ent-h {
    display: flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
    padding: 5px 5px 5px 8px;
    border-bottom: 1px solid var(--color-border-weak);
  }
  .ent-ico {
    flex: none;
    display: inline-flex;
    color: var(--color-primary);
  }
  .ent-l {
    flex: 1;
    min-width: 0;
    font-size: 11.5px;
    font-weight: 600;
    color: var(--color-text);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .ent-n {
    flex: none;
    font-size: 10px;
    font-family: var(--font-mono);
    color: var(--color-text-faint);
  }
  /* 打开实体：常驻但极淡，hover 才显形（同工具行） */
  .ent-open {
    flex: none;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 18px;
    height: 18px;
    padding: 0;
    border: none;
    border-radius: 4px;
    background: transparent;
    color: var(--color-text-faint);
    cursor: pointer;
  }
  .ent-open:hover {
    color: var(--color-primary);
    background: var(--color-hover);
  }
  /* ── 卡内步骤时间线 ────────────────────────────────────────────────
     原来每次操作是一块 `.ent-act`，块间一条虚线；同一张卡上改两次就出现两条
     通栏虚线，像表格空行。现在改成左侧一根细轨 + 小圆点：步骤次序一眼可读，
     也不需要横线。 */
  .steps {
    display: flex;
    flex-direction: column;
    padding: 5px 8px 6px;
  }
  .st {
    display: flex;
    align-items: stretch;
    gap: 5px;
  }
  .st-rail {
    flex: 0 0 6px;
    position: relative;
    display: flex;
    justify-content: center;
  }
  .st-rail::before {
    content: '';
    position: absolute;
    top: 0;
    bottom: 0;
    width: 1px;
    background: var(--color-border-weak);
  }
  .st:first-child .st-rail::before {
    top: 6px;
  }
  .st:last-child .st-rail::before {
    bottom: auto;
    height: 6px;
  }
  .st-dot {
    position: relative;
    width: 5px;
    height: 5px;
    margin-top: 4px;
    border-radius: 50%;
    background: var(--color-border-strong);
    box-shadow: 0 0 0 2px var(--color-surface);
  }
  .st-body {
    flex: 1;
    min-width: 0;
    padding-bottom: 6px;
  }
  .st:last-child .st-body {
    padding-bottom: 0;
  }
  .st + .st {
    margin-top: 5px;
  }
  .st-h {
    display: flex;
    align-items: baseline;
    gap: 6px;
    min-width: 0;
    margin-bottom: 2px;
  }
  .st-act {
    font-size: 10px;
    letter-spacing: 0.02em;
    color: var(--color-text-secondary);
  }
  .st-time {
    margin-left: auto;
    font-size: 9.5px;
    font-family: var(--font-mono);
    color: var(--color-text-faint);
  }
  /* ── 只读的一轮：状态 + 明细合成一行 ────────────────────────────────
     原来这里是「一行说明 / 通栏细线 / 一行折叠」三件东西：两条细线夹着一行字，
     节奏像表格里的空行；而且状态、抬头、折叠三处各数了一遍调用次数。
     现在只有一行，整行就是开关 —— 想看一眼明细随时点。
     ⚠️ 别给它加边框/底色：这张面板里带边框的卡片只代表**实体**（`.ent`），
        一行状态套上边框会被读成输入框或空表格行（2026-11-14 用户就是这么说卡的）。 */
  .ro {
    border-radius: var(--radius-sm);
    overflow: hidden;
  }
  .ro-btn {
    display: flex;
    align-items: center;
    gap: 7px;
    width: 100%;
    padding: 4px 4px 4px 0;
    border: none;
    background: transparent;
    /* 三级层次：抬头最亮 → 状态退一档 → 「技术细节」最淡 */
    color: var(--color-text-muted);
    font-size: 11.5px;
    text-align: left;
    cursor: pointer;
    transition: background var(--transition-fast);
  }
  .ro-btn:hover {
    background: var(--color-hover);
  }
  .ro-btn:focus-visible {
    outline: none;
    /* 外层 `overflow:hidden`（为了裁 hover 底色的圆角），外扩的 ring 会被切一半 ⇒ 走内描边 */
    box-shadow: inset 0 0 0 2px color-mix(in srgb, var(--color-primary) 42%, transparent);
  }
  .ro-ico {
    flex: none;
    display: inline-flex;
    color: var(--color-text-faint);
  }
  .ro-t {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .ro-ico.danger {
    color: var(--color-danger);
  }
  /* 失败跟在结论后面（同一个句子里），不是甩到最右边跟「技术细节」挤在一起 */
  .ro-err {
    /* 句读靠间距，不在模板里塞空格（塞了会被 Svelte 吃掉 / 变成多个） */
    margin-left: 4px;
    color: var(--color-danger);
  }
  .ro-tech {
    flex: none;
    font-size: 10.5px;
    /* 这一行里它是唯一的操作，比「提示」亮一档，否则整行没有可点的迹象 */
    color: var(--color-text-muted);
    transition: color var(--transition-fast);
  }
  .ro-btn:hover .ro-tech {
    color: var(--color-text);
  }
  .ro-body {
    margin-top: 3px;
    padding: 5px 6px 7px 0;
    border-top: 1px solid var(--color-border-weak);
  }

  /* ── 技术细节：工具调用的参数 / 结果（当前轮默认展开、历史轮收起） ── */
  .tech {
    margin-top: 12px;
    padding-top: 8px;
    border-top: 1px solid var(--color-border-weak);
  }
  .tech-btn {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 6px;
    width: 100%;
    padding: 2px 4px;
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--color-text-faint);
    font-size: 10.5px;
    text-align: left;
    cursor: pointer;
  }
  .tech-btn:hover {
    background: var(--color-hover);
    color: var(--color-text-secondary);
  }
  .tech-chev {
    flex: none;
    width: 0;
    height: 0;
    border-left: 4px solid currentColor;
    border-top: 3.5px solid transparent;
    border-bottom: 3.5px solid transparent;
    transition: transform 0.15s;
  }
  .tech-chev.down {
    transform: rotate(90deg);
  }
  .tech-list {
    margin-top: 4px;
  }
  .dchg-s {
    margin-top: 3px;
    font-size: 10.5px;
    line-height: 1.5;
    color: var(--color-text-muted);
  }
  /* 字段 | 值 两列。字段名那列 `width:1%` + `nowrap` —— 表格自动把它收成最宽那个
     中文名（「截止日期」），值列吃掉剩下的一切；值列 `word-break` 保证长 URL / 长正文
     不会把卡片撑出面板。 */
  .dv-tbl {
    width: 100%;
    margin-top: 4px;
    border-collapse: collapse;
  }
  .dv-tbl tr + tr > th,
  .dv-tbl tr + tr > td {
    padding-top: 3px;
  }
  .dv-k {
    width: 1%;
    padding: 0 8px 0 0;
    font-size: 10px;
    font-weight: 400;
    text-align: left;
    vertical-align: top;
    white-space: nowrap;
    color: var(--color-text-faint);
  }
  .dv-v {
    min-width: 0;
    font-size: 11px;
    line-height: 1.5;
    color: var(--color-text-secondary);
    word-break: break-word;
  }
  /* 评论/描述这类正文：排版走全局 `.md-body`，这里只把它接进卡片的字号档位。
     ⚠️ 高度上限（2026-11-10 用户）：一次「写文档 / 写长评论」能塞进几屏 markdown，
     整轮就会被这一张卡顶掉 —— 超过 240px 在卡片内部滚动，全文点卡片右上角进实体看。 */
  .dv-prose {
    max-height: 240px;
    overflow-y: auto;
    overscroll-behavior: contain;
    padding-right: 2px;
    color: var(--color-text-secondary);
  }
  .dline {
    display: flex;
    gap: 4px;
    padding: 0 3px;
    border-radius: 2px;
    font-size: 11px;
    font-family: var(--font-mono);
    line-height: 1.5;
    white-space: pre-wrap;
    word-break: break-word;
    /* 一次批量写能把一句话塞成十几行；卡片内截到 4 行，完整值走 `title` / 进实体看。 */
    max-height: 6em;
    overflow: hidden;
  }
  .dg {
    flex: none;
    opacity: 0.75;
  }
  .dline.del {
    color: var(--color-danger);
    background: color-mix(in srgb, var(--color-danger) 9%, transparent);
  }
  .dline.add {
    color: var(--color-success);
    background: color-mix(in srgb, var(--color-success) 10%, transparent);
  }

  /* ── 右栏：轮次列表 ── */
  .tr-head {
    flex: none;
    display: flex;
    align-items: center;
    gap: 4px;
    padding: 8px 6px 4px 10px;
  }
  .tr-title {
    font-size: 10px;
    letter-spacing: 0.06em;
    color: var(--color-text-faint);
  }
  .tr-clear {
    margin-left: auto;
    padding: 0 4px;
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--color-text-faint);
    font-size: 10px;
    line-height: 16px;
    cursor: pointer;
    transition:
      background-color var(--transition-fast),
      color var(--transition-fast);
  }
  .tr-clear:hover:not(:disabled) {
    background: var(--color-hover);
    color: var(--color-text-secondary);
  }
  .tr-clear:disabled {
    opacity: 0.4;
    cursor: default;
  }
  .tr-list {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    overscroll-behavior: contain;
    padding: 0 6px 10px;
    display: flex;
    flex-direction: column;
    gap: 1px;
  }
  .trow {
    display: flex;
    align-items: center;
    gap: 5px;
    min-width: 0;
    padding: 4px 5px;
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: inherit;
    font: inherit;
    text-align: left;
    cursor: pointer;
  }
  .trow:hover {
    background: var(--color-hover);
  }
  .trow.on {
    background: var(--color-primary-soft);
  }
  .trow-n {
    flex: none;
    width: 15px;
    text-align: right;
    font-size: 10.5px;
    font-family: var(--font-mono);
    color: var(--color-text-faint);
  }
  .trow.on .trow-n {
    color: var(--color-primary-strong);
  }
  .trow-main {
    min-width: 0;
    display: flex;
    flex-direction: column;
  }
  .trow-time {
    font-size: 11px;
    font-family: var(--font-mono);
    color: var(--color-text-secondary);
  }
  .trow-sub {
    font-size: 9.5px;
    color: var(--color-text-faint);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .trow-dot {
    flex: none;
    margin-left: auto;
    width: 5px;
    height: 5px;
    border-radius: 50%;
    background: var(--color-success);
  }
  .trow-dot[data-s='err'] {
    background: var(--color-danger);
  }
  .trow-dot[data-s='running'] {
    background: var(--color-primary);
    animation: nd-pulse 1.2s ease-in-out infinite;
  }

  /* ── 窄面板：列表改成顶部横条（右栏最小 260px，硬挤两栏谁都看不清）── */
  .fd-body.narrow {
    flex-direction: column;
  }
  .fd-body.narrow .fd-turns {
    order: -1;
    flex: none;
    border-left: none;
    border-bottom: 1px solid var(--color-border-weak);
  }
  .fd-body.narrow .tr-head {
    padding: 6px 6px 0 10px;
  }
  .fd-body.narrow .tr-list {
    flex-direction: row;
    overflow-x: auto;
    overflow-y: hidden;
    gap: 3px;
    padding: 2px 8px 6px;
  }
  .fd-body.narrow .trow {
    flex: none;
    padding: 2px 6px;
  }
  .fd-body.narrow .trow-main {
    flex-direction: row;
    align-items: baseline;
    gap: 4px;
  }
  .fd-body.narrow .trow-sub {
    display: none;
  }
  .fd-body.narrow .trow-dot {
    margin-left: 2px;
  }
</style>
