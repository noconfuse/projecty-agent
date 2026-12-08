<script lang="ts">
  // 一个群的**群会话**（2026-10-23 用户：「机器人的中栏就是另一种形式的会话，不需要点击
  // 执行卡片再进会话了，整体就一个界面从上到下」）。
  //
  // 2026-10-24 用户：「群会话的 Agent 输出跟内置助手会话显示差别很大，要调整」——
  // 渲染口径**整体对齐普通会话 `ChatPanel`**：
  //   · @ 机器人的那句话 = 右对齐用户气泡，hover 浮出 时间 / 复制 / 撤回 icon；
  //   · 执行中 = 「正在执行中 · Ns」过程容器，整段过程按时间顺序平铺（不折叠）；
  //   · 跑完 = 过程折成「过程 · N 个工具 · M 段思考」一条（**默认折叠**，点开看全程），
  //     之后才是最终正文；正文下 hover 浮出 时间 / 复制 icon（流式结束才挂）；
  //   · 轮尾不再挂「成功/进行中」状态字（2026-10-24 用户），只留 客户端 · 时刻。
  //
  // 数据源 = `GET /api/im/timeline`（后端按时刻排好序、也已经筛好了该画哪些）：
  //   - `run`（执行轮）= 一轮完整对话。**正在跑的那一轮也在里面**（后端把盘上记录和内存里
  //     活着的轮次合并了，`Status::records_of_thread`），所以群会话里能直接看到进行中；
  //   - `event` = **起跑前就被拒的派活**（`error` 非空且没有 `run_id`）一行细条。
  //     这是时间线上唯一能看见「这次 @ 没成」的地方（门禁就没过 / 起跑前挂了，
  //     没有 RunRecord 可画）⇒ 必须留着。
  //
  // 摘要 / 提炼 / 播报三类活已经在 PR1 删掉（后端只写 kind="run"）⇒ 旧记录后端就不返回；
  // 跑完的 `run` 回声事件也不返回（带 `run_id`，执行卡本身就是它，失败也画在卡上）。
  //
  // ⚠️ 这是**会话形态**（centerView='chat'，右栏面板区留着），不是 hub 页面 ——
  //    顶栏（面包屑 + 机器人状态）由外面的 BotChatPanel 画，这里只画对话流本体。
  import { onDestroy } from 'svelte';
  import { api, isDelta, type ImTimeline, type TimelineItem, type TimelineRun, type ApprovalInfo, type RunDetail, type LiveLine } from '$lib/api/client';
  import { toast } from '$lib/toast.svelte';
  import { pushError } from '$lib/stores/errors.svelte';
  import Icon from '$lib/components/Icon.svelte';
  import Empty from '$lib/components/Empty.svelte';
  import Loading from '$lib/components/Loading.svelte';
  import ClientIcon from '$lib/components/ClientIcon.svelte';
  import RewindModal from '$lib/components/RewindModal.svelte';
  import TurnRail from '$lib/components/TurnRail.svelte';
  import Chart from '$lib/components/Chart.svelte';
  import CompactStage from '$lib/components/CompactStage.svelte';
  import { splitCharts } from '$lib/chart';
  import { procLabel, splitAtLastProc, replyTextOf, toolNameFromLine, toolLineLabel, codeParts, stepsLine, htmlBlocks, inlineOnlyHtml, trimBlankEdges } from '$lib/timeline';
  import { toolIcon, toolLabel } from '$lib/toolLabels';
  import { fullClockMs, monthDayClockMs } from '$lib/time';
  import { createCopyFeedback } from '$lib/copy.svelte';
  import { applyStreamFrame, followRunStream } from '$lib/stream';
  import { streamBody } from '$lib/streamBody';
  import { openChatLink } from '$lib/chat-links.svelte';

  let {
    bot,
    chatId
  }: {
    /// 状态键（飞书裸 app_id / 企微 `wecom:{bot_id}`）。
    bot: string;
    /// 群 chat_id（群会话一定是具体某个群 —— 选群在进入之前的弹窗就定了）。
    chatId: string;
  } = $props();

  // ── 时间线数据 ──
  let timeline = $state<ImTimeline | null>(null);
  let loading = $state(false);
  let loadErr = $state<string | null>(null);

  $effect(() => {
    const cid = chatId;
    if (!cid) {
      timeline = null;
      return;
    }
    let dead = false;
    const pull = async (first: boolean) => {
      if (first) {
        loading = true;
        loadErr = null;
      }
      try {
        const r = await api.imTimeline(bot, cid);
        if (!dead) {
          timeline = r;
          loadErr = null;
          // 新出现的执行轮补拉详情（没有「展开态」要记了 —— 默认就是展开）
          ensureDetails(r);
          // 正在跑的那一轮同时挂 SSE —— 5s 轮询只够看状态，看不了「逐字」
          syncLive(r);
        }
      } catch (e) {
        if (!dead && first) loadErr = e instanceof Error ? e.message : String(e);
      } finally {
        if (!dead && first) loading = false;
      }
    };
    void pull(true);
    const t = setInterval(() => void pull(false), 5000);
    return () => {
      dead = true;
      clearInterval(t);
      closeLive();
    };
  });

  // ── 画哪些条 ──
  // 后端已经定好了（`ui.rs::im_timeline`）：`run` 一律画，`event` 只留「起跑前就被拒的
  // 派活」（没有 `run_id`、`error` 非空）。同一套判据别在两边各写一遍 —— 2026-10-26 收口
  // 之前这里还抄了一份，改后端时两边会悄悄不一致。
  const visibleItems = $derived(timeline?.items ?? []);

  /// 跨天换日子才插一条日期分隔线（时间不占每轮的卡头，靠它给节奏）。
  /// ⚠️ 判别键必须是 `type` —— 跟 `TimelineItem` 共用同一个字段名，模板里
  ///    `node.type === 'day'` 才收窄得动（另起一个 `t` 字段 TS 会把整条联合判废）。
  type FlowNode = { type: 'day'; key: string } | TimelineItem;
  const flow = $derived.by(() => {
    const out: FlowNode[] = [];
    let lastDay = '';
    for (const it of visibleItems) {
      const at = it.type === 'run' ? it.at_ms : it.at;
      const d = new Date(at);
      const key = Number.isNaN(d.getTime()) ? '' : `${d.getFullYear()}-${d.getMonth()}-${d.getDate()}`;
      if (key && key !== lastDay) {
        out.push({ type: 'day', key });
        lastDay = key;
      }
      out.push(it);
    }
    return out;
  });

  // ── 执行轮详情 ──
  // 跑完的轮次内容不会再变 ⇒ 拉一次就够（`asked` 记着谁拉过）。
  // ⚠️ **正在跑的那一轮必须跟着 5s 轮询重拉**：过程行是边跑边长的，审批 / 提问卡更是
  //    跑到中途才冒出来 —— 只拉一次的话「正在执行中」那块永远停在第一屏。
  let detail = $state<Record<string, RunDetail | 'loading'>>({});
  const asked = new Set<string>();
  function ensureDetails(t: ImTimeline) {
    for (const it of t.items) {
      if (it.type !== 'run') continue;
      // 正在跑的那一轮必须跟着 5s 轮询重拉（过程行边跑边长、审批卡中途冒出来）。
      if (it.status === 'running') {
        void loadDetail(it.id, true);
        continue;
      }
      // ⚠️ 2026-10-29 用户报「群里聊完了，Projecty端这个会话一直停在『正在执行中』」：
      //    上一拍（还在跑时）拉回来的 detail 是 `running` 快照，这一拍 timeline 已经翻
      //    终态 ⇒ 下面的「一拍取数」捷径直接放行，可 `runLoader` **优先画 detail**
      //    ⇒ 永远停在执行中、秒表一直转。跑完那一拍必须补一次，把 detail 换成终态。
      //    （`loadDetail` 拿到终态才会进 `asked`，所以这一次补拉有且只有一次。）
      const stale = detail[it.id];
      if (stale && stale !== 'loading' && (stale.status === 'running' || stale.status === 'idle')) {
        void loadDetail(it.id, true);
        continue;
      }
      // 2026-10-27 一拍取数：timeline 已带正文的轮（`lines` 非空）**别再补拉** ——
      // 否则画完之后又逐轮覆盖一次，正是「agent 回复异步冒出来闪一下」的另一个来源。
      // 只补「timeline 没带回正文」的更早轮（`lines` 空 = 超出最近 20 轮的尾部窗口）。
      if ((it.lines?.length ?? 0) > 0) continue;
      if (asked.has(it.id)) continue;
      void loadDetail(it.id);
    }
  }
  /** `live = true`：刷新在跑的那一轮 —— 不置「加载中」、失败就留着上一次的内容。 */
  async function loadDetail(id: string, live = false) {
    if (!timeline) return;
    if (!live && !detail[id]) detail[id] = 'loading';
    try {
      const d = await api.run(timeline.connection, id);
      detail[id] = d;
      // ⚠️ **拿到终态才算拉够了**。跑着的时候拉到的是 `status: 'running'` 的快照，
      //    拿它当「拉过了」，这一轮结束后面那块就永远停在「正在执行中」（秒表一直转）。
      if (d.status !== 'running') asked.add(id);
    } catch (e) {
      // 刷新失败别把已有内容清掉，等下一拍；首次拉失败才把「加载中」放掉重试
      if (live) return;
      if (detail[id] === 'loading') delete detail[id];
      pushError('ui', `加载执行详情失败:${e instanceof Error ? e.message : String(e)}`);
    }
  }

  // ── 直播（SSE）：正在跑的那一轮逐片叠正文 ──
  // 5 秒轮询只能整份换正文 —— 看上去就是「每 5 秒蹦一段」的卡顿，没有打字机效果。
  // 这里跟中栏 ChatPanel 用同一条 `/api/runs/stream`：快照打底，增量按版本号 +1 叠上去；
  // 轮询留着兜状态与审批表（增量帧里没有 approvals）。
  let closeEs: (() => void) | null = null;
  let esRunId: string | null = null;
  let reloadTimer: ReturnType<typeof setTimeout> | null = null;

  function closeLive() {
    if (reloadTimer) {
      clearTimeout(reloadTimer);
      reloadTimer = null;
    }
    closeEs?.();
    closeEs = null;
    esRunId = null;
  }

  /** 时间线里**最多只有一轮**在跑（同一群串行）。它变了就换流，没在跑就收掉。 */
  function syncLive(t: ImTimeline) {
    const live = t.items.find((it): it is TimelineRun => it.type === 'run' && it.status === 'running');
    if (!live) {
      closeLive();
      return;
    }
    if (esRunId === live.id) return;
    closeLive();
    esRunId = live.id;
    closeEs = followRunStream(t.connection, live.id, {
      onFrame: (data) => {
        // 每一帧都重新取：5s 的 `loadDetail` 会把整份 detail 换掉，别抓着旧对象写
        const d = detail[live.id];
        if (!d || d === 'loading') return;
        // 工具结果没有可见行，只是一条「该补完整详情」的信号。
        if (isDelta(data) && data.k === 'tool-result') {
          scheduleReload(live.id);
          return;
        }
        const r = applyStreamFrame(d, data, d.lines);
        if (r.state === 'stale') {
          void loadDetail(live.id, true);
          return;
        }
        if (r.state === 'end') {
          // 这一轮说完了：终帧就是定稿正文，收流并拉一次详情把「正在执行」翻成终态。
          closeLive();
          void loadDetail(live.id, true);
          return;
        }
        if (r.state === 'snapshot') return;
        // 工具行 = 中途才冒出来的审批 / 提问卡（增量帧不带 approvals）⇒ 拉一拍完整的
        if (isDelta(data) && data.k === 'tool') scheduleReload(live.id);
      },
      // 断开大概率是跑完了：拉一次最新状态，终态会让这一轮收尾
      onBroken: () => {
        if (esRunId === live.id) void loadDetail(live.id, true);
      }
    });
  }

  function scheduleReload(id: string) {
    if (reloadTimer) clearTimeout(reloadTimer);
    reloadTimer = setTimeout(() => {
      reloadTimer = null;
      if (esRunId === id) void loadDetail(id, true);
    }, 200);
  }

  // ── 审批 / 提问卡：在「正在执行中」里直接点，不用回群里点 ──
  // 数据 = `RunDetail.approvals`（后端一直在给）。两种走不同接口：
  //   · `options` 非空 = `ask_user` 的问答 ⇒ `/api/ask/resolve` 传选项原文；
  //   · 其余（读写敏感文件 / 越界 / 跑命令）⇒ `/api/approvals/resolve` 传允许·拒绝。
  // ⚠️ 409 = 已经答过了（在钉钉/企微那边答的，或已超时撤回）⇒ 当无事发生直接摘掉。
  let busyAsk = $state<string | null>(null);
  let askErr = $state<Record<string, string>>({});
  function dropApproval(d: RunDetail, id: string) {
    d.approvals = (d.approvals ?? []).filter((a) => a.id !== id);
    delete askErr[id];
  }
  async function sendAnswer(
    d: RunDetail,
    a: ApprovalInfo,
    payload: { option: string } | { allow: boolean }
  ) {
    busyAsk = a.id;
    delete askErr[a.id];
    try {
      if ('option' in payload) await api.askResolve(a.id, payload.option);
      else await api.approvalResolve(a.id, payload.allow);
      dropApproval(d, a.id);
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      if (msg.startsWith('409')) dropApproval(d, a.id);
      else askErr[a.id] = msg;
    } finally {
      busyAsk = null;
    }
  }

  // ── 过程 / 正文两段拆分（口径同 ChatPanel `splitTimeline`）──
  // 过程 = **最后一条思考/工具及之前的所有行**（含中间过渡正文），最终 = 它之后的正文。
  // 两段拼起来仍是时间顺序 —— 别把正文从中间捞出来统一堆到最下面。
  // ⚠️ 分界点不含 `ask_user`（见 `isAskLine`）：问句不算「干活」。
  function isProcLine(l: LiveLine): boolean {
    // 压缩是阶段边界、重试是瞬时状态：都不算过程行，不参与分界、不进过程折叠条。
    return (
      l.kind !== 'text' && l.kind !== 'compact' && l.kind !== 'compacting' && l.kind !== 'retrying'
    );
  }

  /** `ask_user` 在时间线上**长得像**工具行（图标 + 中文名 + 参数），但它不是「干活」，是**跟用户说话**。
      所以它不许当过程段的分界点（口径同 ChatPanel `isAskLine`，2026-11-05 用户报）：
      「正文 → 问你一句 → 你答完又一段正文」这种轮次里，问句前面那段**真正要看的正文**
      会被算进过程段收起来。 */
  function isAskLine(l: LiveLine): boolean {
    return l.kind === 'tool' && toolNameFromLine(l.text) === 'ask_user';
  }

  /** 折不折**只看这一条**：过程行、且不是问句。 */
  function isProcCut(l: LiveLine): boolean {
    return isProcLine(l) && !isAskLine(l);
  }

  /// 画一行用的「过程行」：连续同名的工具行已经并成一条（`items` 留着原样，点开逐条看）。
  type ProcRow = { kind: string; text: string; html: string; count: number; items: LiveLine[] };

  /// **连续**的同名工具行收成一行（中间夹了别的行就不并 —— 那说明它不是「连点同一处」）。
  /// 2026-10-26 用户：「执行过程中重复调一下工具多次，其实可以收成一个，后面加数量就行，等点击再展开」。
  function groupLines(lines: LiveLine[]): ProcRow[] {
    const out: ProcRow[] = [];
    for (const l of lines) {
      const prev = out[out.length - 1];
      if (l.kind === 'tool' && prev && prev.kind === 'tool' && toolNameFromLine(prev.text) === toolNameFromLine(l.text)) {
        prev.count++;
        prev.items.push(l);
        continue;
      }
      out.push({ kind: l.kind, text: l.text, html: l.html ?? '', count: 1, items: [l] });
    }
    return out;
  }

  function splitTimeline(lines: LiveLine[]): { procs: ProcRow[]; final: ProcRow[] } {
    const s = splitAtLastProc(lines, isProcCut);
    return { procs: groupLines(s.procs), final: groupLines(s.final) };
  }

  /// 跑完的时间线按「压缩横栏」切段：横栏不进过程折叠条，段与段各算各的过程/正文，
  /// 压缩之后的执行流接着往下走（跟中栏 `turnPieces` 同一个口径）。
  /// `compacting` 只是实时信号、不落盘，历史视图里直接跳过。
  type BodyPiece = {
    key: string;
    stage?: { running: boolean; summary: string; html?: string };
    procs: ProcRow[];
    final: ProcRow[];
  };
  function bodyPieces(lines: LiveLine[]): BodyPiece[] {
    const out: BodyPiece[] = [];
    const push = (from: number, to: number) => {
      if (to <= from) return;
      const { procs, final } = splitTimeline(lines.slice(from, to));
      if (procs.length || final.length) out.push({ key: `s${from}`, procs, final });
    };
    let from = 0;
    lines.forEach((l, i) => {
      if (l.kind !== 'compact' && l.kind !== 'compacting' && l.kind !== 'retrying') return;
      push(from, i);
      if (l.kind === 'compact') {
        out.push({ key: `c${i}`, stage: { running: false, summary: l.text, html: l.html ?? '' }, procs: [], final: [] });
      }
      // compacting / retrying 是瞬时信号（终帧已滤掉，这里只在老数据里兜底）：跳过即可。
      from = i + 1;
    });
    push(from, lines.length);
    return out;
  }

  // 过程条开合（一轮一个 key）：跑完默认折叠，用户点开过就听用户的。
  let procOpen = $state<Record<string, boolean>>({});
  // 过程行的开合（key = 轮 id + 段 + 行号）：合并工具行、压缩行、思考行共用这一张表，
  // 全部**默认收起一行**，点一下才摊开（2026-11-04 用户：跟内置会话同一规矩）。
  let toolOpen = $state<Record<string, boolean>>({});

  // ── 复制 / 悬停操作条（ChatPanel 同口径）──
  const copied = createCopyFeedback();
  onDestroy(() => copied.dispose());
  /** 这轮可复制的回复正文：最终正文优先；纯过程轮退回所有正文行。 */
  function replyText(d: RunDetail): string {
    return replyTextOf(d.lines ?? [], isProcLine);
  }

  /** 一拍取数（2026-10-27）：timeline 的 `node` 已带这一轮的 `lines`，拿它拼一个
   *  `runBody` 能吃的最小 `RunDetail` —— `runBody` 只用 `status / lines / approvals / id`。
   *  `approvals` 给空：跑完的轮（status 非 running）不会进审批卡那段模板；
   *  正在跑的那轮不走这条路（它走 `loadDetail(live)` 拿实时 approvals）。 */
  function detailFromTimeline(node: TimelineRun): RunDetail {
    return {
      ...node,
      lines: node.lines ?? [],
      approvals: [],
      artifacts: [],
      artifacts_truncated: false,
      lines_truncated: false,
      lines_version: (node.lines ?? []).length,
      background: []
    };
  }

  // 执行中的秒表：只在时间线上**真有 running 的轮**时才起 interval。
  let clock = $state(Date.now());
  $effect(() => {
    if (!visibleItems.some((it) => it.type === 'run' && it.status === 'running')) return;
    const t = setInterval(() => (clock = Date.now()), 1000);
    return () => clearInterval(t);
  });
  function elapsedSec(atMs: number): number {
    return Math.max(0, Math.round((clock - atMs) / 1000));
  }

  // ── 撤回 ──
  let rewindId = $state<string | null>(null);
  async function onRewindDone(files: number, turns: number) {
    rewindId = null;
    toast('ok', `已撤回：${files} 个文件退回原样，${turns} 轮对话已删除`);
    // 重拉时间线 —— 那张执行轮标 revoked，会话里那轮已删。
    const r = await api.imTimeline(bot, chatId);
    timeline = r;
    detail = {};
    asked.clear();
    syncLive(r);
  }

  // ── 展示小工具 ──
  function dayLabel(key: string): string {
    const [y, m, d] = key.split('-').map(Number);
    const dt = new Date(y, m, d);
    const today = new Date();
    const yes = new Date(today.getFullYear(), today.getMonth(), today.getDate() - 1);
    if (dt.toDateString() === today.toDateString()) return '今天';
    if (dt.toDateString() === yes.toDateString()) return '昨天';
    return `${m + 1} 月 ${d} 日`;
  }

  const STATE_LABEL: Record<string, string> = { ok: '成功', failed: '失败', running: '进行中', stopped: '已停止', idle: '待输入', interrupted: '已中断' };
  function runStateLabel(it: TimelineItem & { type: 'run' }): string {
    if (it.revoked) return '已撤回';
    const s = it.status ?? (it.ok ? 'ok' : 'failed');
    return STATE_LABEL[s] ?? s;
  }
  function runBad(it: TimelineItem & { type: 'run' }): boolean {
    return !it.revoked && !(it.status === 'ok' || (it.status == null && it.ok));
  }

  // ── 「这一轮是谁跑的」客户端标记（CLI 管道与内置助手同源，都得能认出来）──
  // `RunRecord.program` 是**可执行文件名**（claude / codex / cursor-agent…），
  // 跟 `ClientIcon` 认的**客户端 id**（claude-code / cursor…）不是一套 ⇒ 这儿对一下。
  // ⚠️ 只列 `clients.rs::SPECS` 里还在的客户端 —— Gemini CLI 2026-10-24 删了，
  //    别给它留映射（留了就等于告诉用户「还能选它」）。
  const PROGRAM_TO_CLIENT: Record<string, string> = {
    claude: 'claude-code',
    codex: 'codex',
    'cursor-agent': 'cursor',
    opencode: 'opencode',
    codebuddy: 'workbuddy-cli',
    kimi: 'kimi-code'
  };
  const CLIENT_LABEL: Record<string, string> = {
    assistant: '内置助手',
    'claude-code': 'Claude Code',
    codex: 'Codex',
    cursor: 'Cursor',
    opencode: 'OpenCode',
    'workbuddy-cli': 'WorkBuddy CLI',
    'kimi-code': 'Kimi Code',
    qoder: 'Qoder'
  };
  function clientIdOf(it: TimelineItem & { type: 'run' }): string {
    if (it.builtin) return 'assistant';
    return PROGRAM_TO_CLIENT[it.program] ?? (it.program || 'assistant');
  }
  function clientLabelOf(it: TimelineItem & { type: 'run' }): string {
    return CLIENT_LABEL[clientIdOf(it)] ?? clientIdOf(it);
  }

  // ── 右侧「轮次节奏点」──
  // 只认**执行轮**（被拒的派活是细条，不算一轮）。点一根滚到那一轮。
  let tl = $state<HTMLElement | null>(null);
  const railItems = $derived(
    visibleItems
      .filter((it): it is TimelineItem & { type: 'run' } => it.type === 'run')
      .map((it) => ({
        id: it.id,
        label: it.prompt ?? it.detail ?? '派活',
        sub: `${runStateLabel(it)} · ${monthDayClockMs(it.at_ms)}`,
        tone: it.revoked ? 'muted' : runBad(it) ? 'bad' : it.status === 'running' ? 'run' : ''
      }))
  );
  function jumpToRun(id: string) {
    tl?.querySelector<HTMLElement>(`[data-run-id="${CSS.escape(id)}"]`)?.scrollIntoView({
      behavior: 'smooth',
      block: 'start'
    });
  }
</script>

{#snippet runLoader(node: TimelineRun)}
  <!-- 2026-10-27 一拍取数：timeline 已带这一轮的 `lines`（最近 20 轮有正文，
       更早的空数组）。**跑完的轮**直接画，不再第二拍 `loadDetail` 补正文 ——
       那正是「loading 结束后 agent 回复还异步冒出来闪一下」的根因。
       只有**正在跑的那一轮**走 `loadDetail(live)`：要实时 approvals + 边跑边长的过程行。 -->
  {@const d = detail[node.id]}
  {#if d && d !== 'loading'}
    {@render runBody(d, node.at_ms)}
  {:else if node.lines && node.lines.length > 0}
    <!-- 一拍带回了正文：拿 timeline 的 node 拼一个最小 RunDetail 直接画 -->
    {@render runBody(detailFromTimeline(node), node.at_ms)}
  {:else if node.status === 'running' || node.status === 'idle'}
    <!-- 正在跑：详情还没回来 ⇒ 小 loading（过程行边跑边长，靠 5s 轮询重拉） -->
    <div class="loading"><Loading /></div>
  {:else}
    <!-- 更早的轮次（lines 空）：历史折叠态，点开过程条时再单独补（见 ensureDetails） -->
    <div class="loading"><Loading /></div>
  {/if}
{/snippet}

{#snippet runBody(d: RunDetail, atMs: number)}
  <!-- 这一轮自己报的步骤清单 —— 群会话不飘中栏右上角那枚 chip（这里没有那个「随时抬头
       确认」的角，卡片本来就一条条排下来），改成卡片顶上的一行字。跑动中同样画：
       它跟着 5s 那一拍变，不用点开过程条就知道走到第几环。 -->
  {@const sl = stepsLine(d.steps, d.status === 'running')}
  {#if sl}
    <div class="ai-steps">{sl}</div>
  {/if}
  {#if d.status === 'running'}
    <!-- 执行中：整段过程收进一个「正在执行中」容器，按时间顺序平铺（思考/工具/
         过渡正文都在原位），跟 ChatPanel 同一口径 —— 只有这时才不折叠。 -->
    {@const liveRows = groupLines(d.lines ?? [])}
    <div class="ai-proc ai-proc-live">
      <div class="ap-head">
        <span class="ap-live" aria-label="执行中"></span>
        <span class="ap-label">正在执行中</span>
        <span class="ap-secs">· {elapsedSec(atMs)}s</span>
      </div>
      <div class="ap-body" use:streamBody={{ pin: false }}>
        {#each liveRows as r, i (i)}
          <!-- 只有最后一行还在逐字生长：跟 ChatPanel 同口径，走纯文本避免中间态 markdown
               块结构乱跳导致的上下抖（跑完那几行 html 已稳定，照常渲染格式）。 -->
          {@render procLine(r, `${d.id}:r${i}`, i === liveRows.length - 1)}
        {/each}
      </div>
      <!-- 审批 / 提问卡：放在**正文尾部**，也就是模型正说到、然后停下来等你答复的那一处。
           2026-10-29 用户：钉在过程区最上面 ⇒ 看上去跟正在吐字的位置对不上。
           这时模型已经挂住不再出字，所以卡不会被后面的行顶走；答完接着往下长。
           钉钉那边压根没有按钮（默认卡片模板没按钮，只能打字），这里是唯一能点的地方。 -->
      {#if (d.approvals ?? []).length > 0}
        <div class="ask">
          {#each d.approvals as a (a.id)}
            <div class="ask-card">
              <!-- 头 = 一句标题（2026-10-26 用户：说明是**选项**的，标题这层没有描述）。
                   选项区在下面**顶到卡片边框**（分割线式 action sheet），
                   所以内边距给在头和选项各自身上，卡片自己不加。 -->
              <div class="ask-head">
                <div class="ask-q">{a.summary}</div>
              </div>
              {#if (a.options ?? []).length > 0}
                <div class="ask-opts">
                  {#each a.options as opt}
                    <button
                      class="ask-opt"
                      title={opt.desc ? `${opt.label} · ${opt.desc}` : opt.label}
                      disabled={busyAsk === a.id}
                      onclick={() => void sendAnswer(d, a, { option: opt.label })}
                    >
                      <span class="ask-opt-label">{opt.label}</span>
                      {#if opt.desc}<span class="ask-opt-desc">{opt.desc}</span>{/if}
                    </button>
                  {/each}
                </div>
              {:else}
                <div class="ask-btns">
                  <button
                    class="ask-btn"
                    disabled={busyAsk === a.id}
                    onclick={() => void sendAnswer(d, a, { allow: false })}
                  >
                    拒绝
                  </button>
                  <button
                    class="ask-btn yes"
                    disabled={busyAsk === a.id}
                    onclick={() => void sendAnswer(d, a, { allow: true })}
                  >
                    允许
                  </button>
                </div>
              {/if}
              {#if askErr[a.id]}<div class="ask-err">{askErr[a.id]}</div>{/if}
            </div>
          {/each}
        </div>
      {/if}
    </div>
  {:else}
    <!-- 跑完：过程折成一条（默认折叠，点开看全程），之后才是最终正文。
         压缩横栏把时间线切成几段，各自算过程/正文 —— 阶段边界不进折叠条。 -->
    {@const pieces = bodyPieces(d.lines ?? [])}
    {#each pieces as piece, pi (piece.key)}
      {#if piece.stage}
        <CompactStage
          running={piece.stage.running}
          summary={piece.stage.summary}
          html={piece.stage.html ?? ''}
        />
      {:else}
        {#if piece.procs.length > 0}
          {@const pk = `${d.id}:${pi}`}
          <details class="ai-proc" open={!!procOpen[pk]}>
            <summary
              onclick={(e) => {
                // 受控的 details 必须掐掉原生开合，否则原生 toggle 跟 Svelte 的 open= 打架。
                e.preventDefault();
                procOpen[pk] = !procOpen[pk];
              }}
            >
              <span class="ap-ico"><Icon name="wrench" size={12} /></span>
              <span class="ap-label">
                {procLabel(piece.procs, pi === pieces.length - 1 ? (d.input_tokens ?? 0) + (d.output_tokens ?? 0) : 0)}
              </span>
              <span class="proc-chev" class:down={!!procOpen[pk]} aria-hidden="true"></span>
            </summary>
            <div class="ap-body" use:streamBody={{ pin: false }}>
              {#each piece.procs as r, i (i)}
                {@render procLine(r, `${d.id}:${pi}:p${i}`)}
              {/each}
            </div>
          </details>
        {/if}
        {#each piece.final as r, i (i)}
          {@render procLine(r, `${d.id}:${pi}:f${i}`)}
        {/each}
      {/if}
    {/each}
    {#if !pieces.some((p) => p.final.some((l) => l.kind === 'text')) && d.detail}
      <div class="ai-text dim">{d.detail}</div>
    {/if}
    {#if d.lines_truncated}
      <div class="ai-note">输出太长，只显示了后面一段</div>
    {/if}
  {/if}
{/snippet}

<!-- 单条过程/正文行（ChatPanel `processLine` 同口径）：
     text 走 markdown 渲染结果；think/raw/err 走纯文本，绝不 {@html} 原文。 -->
{#snippet procLine(r: ProcRow, key: string, growing = false)}
  {#if r.kind === 'text' && r.text.trim()}
    <!-- 纯空白行不渲染（模型在工具调用之间吐的 "\n\n" 片段 = 空段落，同 ChatPanel）。
         ⚠️ 生长中的正文不再整行降级成纯文本（2026-11-22 用户报「全程字符串、跑完才
            格式化」后修正，同 ChatPanel）：只把尾块的块级标签剥掉、保留行内格式
            （`inlineOnlyHtml`）—— 半截 markdown 的块结构跳变被吸收、贴底不抖，且带格式；
            已完成块由 `htmlBlocks` 稳定前缀兜着。停止生长后整行切回完整 html。 -->
    {#if r.items[0].html}
      <!-- 群聊里也会出现 ```chart 围栏（同一个人问同一件事），跟 ChatPanel 一套切分。
           普通片段再按顶层块切（`htmlBlocks`，同 ChatPanel）：流式时整行 html 每拍
           重渲染，直接 `{@html}` 会把整块 DOM 每拍销毁重建 —— 稳定前缀只重建尾块。
           最后一块在生长中（growing）时走 `inlineOnlyHtml`：保留行内格式、吸收块级跳变。 -->
      <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
      <div
        class="ai-text md-body"
        onclick={openChatLink}
      >
        {#each splitCharts(r.items[0].html) as seg}
          {#if seg.kind === 'chart'}
            <Chart spec={seg.chart} />
          {:else}
            {@const blocks = htmlBlocks(seg.html)}
            {#each blocks as blk, bi (bi)}
              {@html growing && bi === blocks.length - 1 ? inlineOnlyHtml(blk) : blk}
            {/each}
          {/if}
        {/each}
      </div>
    {:else}
      <div class="ai-text md-plain">{trimBlankEdges(r.text)}</div>
    {/if}
  {:else if r.kind === 'think'}
    <!-- 思考是纯文本（同内置会话：不渲染 markdown、不走 {@html}），代码只切段换排版。
         行上默认只摊**一行**，点了才展开（2026-11-04 用户：过程行默认一行展示，别自动摊开）——
         跟合并工具行、压缩行同一个「整行是个按钮」的形状。 -->
    <button
      class="pr pr-think pr-merge"
      class:open={!!toolOpen[key]}
      type="button"
      title={`点击${toolOpen[key] ? '收起' : '展开'}这段思考`}
      aria-expanded={!!toolOpen[key]}
      onclick={() => (toolOpen[key] = !toolOpen[key])}
    >
      <span class="pr-ico"><Icon name="think" size={11} /></span>
      <span class="pr-tx">
        {#each codeParts(r.text) as part, pi (pi)}
          {#if part.kind === 'block'}
            <code class="th-code">{part.text}</code>
          {:else if part.kind === 'inline'}
            <code class="th-codei">{part.text}</code>
          {:else}
            {part.text}
          {/if}
        {/each}
      </span>
      <span class="proc-chev" class:down={!!toolOpen[key]} aria-hidden="true"></span>
    </button>
  {:else if r.kind === 'compact' || r.kind === 'compacting'}
    <!-- 压缩是阶段边界：执行中平铺这一支也画横栏（压缩中就带 loading），
         压完把摘要摊开；跟中栏、轮顶那条落库标记同一个组件。 -->
    <CompactStage running={r.kind === 'compacting'} summary={r.text} html={r.html} />
  {:else if r.kind === 'tool'}
    {#if r.count > 1}
      <!-- 连续点了 N 次同一个工具：收成一行 + 数量，点开才是每一下的参数 -->
      <button
        class="pr pr-tool pr-merge"
        type="button"
        title={`${toolNameFromLine(r.text)} · 共 ${r.count} 次，点击${toolOpen[key] ? '收起' : '展开'}`}
        aria-expanded={!!toolOpen[key]}
        onclick={() => (toolOpen[key] = !toolOpen[key])}
      >
        <span class="pr-ico"><Icon name={toolIcon(toolNameFromLine(r.text))} size={11} /></span>
        <span class="pr-tx">{toolLabel(toolNameFromLine(r.text))}</span>
        <span class="pr-cnt">×{r.count}</span>
        <span class="proc-chev" class:down={!!toolOpen[key]} aria-hidden="true"></span>
      </button>
      {#if toolOpen[key]}
        <div class="pr-sub">
          {#each r.items as it, j (j)}
            <div class="pr pr-tool">
              <span class="pr-ico"><Icon name={toolIcon(toolNameFromLine(it.text))} size={11} /></span>
              <span class="pr-tx">{toolLineLabel(it.text)}</span>
            </div>
          {/each}
        </div>
      {/if}
    {:else}
      <div class="pr pr-tool">
        <span class="pr-ico"><Icon name={toolIcon(toolNameFromLine(r.text))} size={11} /></span>
        <span class="pr-tx">{toolLineLabel(r.text)}</span>
      </div>
    {/if}
  {:else if r.kind === 'err'}
    <div class="pr pr-err"><span class="pr-ico"><Icon name="close" size={11} /></span><span class="pr-tx">{r.text}</span></div>
  {:else if r.text.trim()}
    <!-- 与 ChatPanel 兜底分支同口径：纯空白行不渲染（见那边注释）。 -->
    <div class="pr pr-raw"><span class="pr-tx">{r.text}</span></div>
  {/if}
{/snippet}

<div class="tl-wrap">
  <div class="tl" bind:this={tl}>
    {#if loading && !timeline}
      <div class="loading-block"><Loading size="lg" /></div>
    {:else if loadErr && !timeline}
      <div class="tl-empty err">{loadErr}</div>
    {:else if timeline}
      {#if visibleItems.length === 0}
        <Empty
          icon="chat"
          text="这个群还没有记录"
          note="在群里 @ 机器人派活，每一轮的对话会列在这里。"
        />
      {:else}
        <div class="tl-flow">
          {#each flow as node (node.type === 'day' ? `d${node.key}` : node.type === 'run' ? node.id : `e${node.at}-${node.kind}-${node.detail}`)}
            {#if node.type === 'day'}
              <div class="tl-day">{dayLabel(node.key)}</div>
            {:else if node.type === 'event'}
              <!-- 起跑前就被拒的派活：一行细条（没有 RunRecord 可画） -->
              <div class="ev">
                <span class="ev-kind">没派成</span>
                <span class="ev-detail" title={node.error ?? node.detail}>{node.error ?? node.detail}</span>
                <span class="ev-time">{monthDayClockMs(node.at)}</span>
              </div>
            {:else}
              <!-- 执行轮 = 一轮对话：用户那句话（hover 浮出 时间/复制/撤回）→
                   过程（跑完默认折叠）+ 正文 → 轮尾一行淡字（客户端 · 时刻） -->
              <div class="turn" class:bad={runBad(node)} class:revoked={node.revoked} data-run-id={node.id}>
                {#if node.compressed_dropped != null && !(node.lines ?? []).some((l: LiveLine) => l.kind === 'compact')}
                  <!-- 起跑前那次压缩：位置在**这一轮最上面**，语义是「从这里开始，
                       更早的对话已折成摘要」。跟中栏、跟轮内的压缩横栏同一个组件。
                       ⚠️ 中途压缩不算：那种流里已有一条 `compact`（画在两段过程之间），
                          再画轮顶就是把同一份摘要画两遍（同中栏，2026-11-16 用户）。 -->
                  <CompactStage
                    summary={node.compressed_summary ?? ''}
                    html={node.compressed_summary_html ?? ''}
                  />
                {/if}
                {#if node.prompt}
                  <div class="msg-user-wrap pj-selectable">
                    <div class="msg-user">{node.prompt}</div>
                    <div class="msg-acts">
                      <span class="ma-time" title={fullClockMs(node.at_ms)}>{monthDayClockMs(node.at_ms)}</span>
                      <button
                        class="ma-btn"
                        type="button"
                        title={copied.key === `${node.id}:user` ? '已复制' : '复制提问'}
                        aria-label="复制提问"
                        onclick={() => copied.copy(`${node.id}:user`, node.prompt ?? '')}
                      >
                        <Icon name={copied.key === `${node.id}:user` ? 'check' : 'copy'} size={12} />
                      </button>
                      {#if !node.revoked && node.snapshot && node.status !== 'running'}
                        <button
                          class="ma-btn"
                          type="button"
                          title="撤回这一轮（对话与文件改动一起退回）"
                          aria-label="撤回这一轮"
                          onclick={() => (rewindId = node.id)}
                        >
                          <Icon name="undo" size={12} />
                        </button>
                      {/if}
                    </div>
                  </div>
                {/if}
                <div class="msg-ai pj-selectable">
                  {@render runLoader(node)}
                  <!-- 轮尾**一行**：客户端（常显）+ 时刻 / 复制（hover 才浮出来）。
                       2026-10-26 用户：「『内置助手』不该另起一行，应该和时间/复制一行」——
                       所以客户端标签挪进这个行里，但**不吃 hover 的透明度**（它是身份不是操作）。 -->
                  <div class="ai-foot">
                    <span class="af-client" title={`这一轮由 ${clientLabelOf(node)} 跑`}>
                      <ClientIcon id={clientIdOf(node)} size={11} />
                      {clientLabelOf(node)}
                    </span>
                    {#if node.revoked}
                      <span class="af-sep">·</span>
                      <span class="af-state" data-state="rev">已撤回</span>
                    {/if}
                    {#if !node.revoked && node.status !== 'running' && node.status !== 'idle'}
                      <!-- 回复跑完（流式结束）才挂操作条：没跑完只能复制到半截内容 -->
                      {@const d = detail[node.id]}
                      {#if d && d !== 'loading'}
                        <div class="msg-acts">
                          <span class="ma-time" title={fullClockMs(node.at_ms)}>{monthDayClockMs(node.at_ms)}</span>
                          <button
                            class="ma-btn"
                            type="button"
                            title={copied.key === `${node.id}:ai` ? '已复制' : '复制回复'}
                            aria-label="复制回复"
                            onclick={() => copied.copy(`${node.id}:ai`, replyText(d))}
                          >
                            <Icon name={copied.key === `${node.id}:ai` ? 'check' : 'copy'} size={12} />
                          </button>
                        </div>
                      {/if}
                    {/if}
                  </div>
                </div>
              </div>
            {/if}
          {/each}
        </div>
      {/if}
    {/if}
  </div>
  <TurnRail items={railItems} onjump={jumpToRun} />
</div>

<RewindModal runId={rewindId} connection={timeline?.connection ?? null} onclose={() => (rewindId = null)} ondone={onRewindDone} />

<style>
  /* 对话流 + 右侧节奏点：节奏点钉在这个容器的右缘，不跟内容一起滚。 */
  .tl-wrap {
    position: relative;
    flex: 1;
    min-height: 0;
    display: flex;
  }
  .tl {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 18px 18px 24px;
  }
  .tl-empty {
    padding: 24px 12px;
    font-size: 12px;
    line-height: 1.7;
    color: var(--color-text-muted);
    text-align: center;
  }
  .tl-empty.err {
    color: var(--color-danger);
  }

  /* ── 对话流（跟 ChatPanel 同一套：用户气泡右、助手内容左，轮与轮之间只留间距）──
     内容**限宽并居中**，中轴 900px 与 ChatPanel 的 `.chat-scroll > *` 同一条：
     右栏展开/收起时中栏宽度会变，不限宽的话群会话会整块贴在左边，跟普通会话对不上。 */
  .tl-flow {
    display: flex;
    flex-direction: column;
    gap: 22px;
    width: 100%;
    max-width: 900px;
    margin-inline: auto;
  }

  /* 跨天分隔线：日期居中小字 + 两侧淡线（时间不占每轮卡头，靠它给节奏） */
  .tl-day {
    display: flex;
    align-items: center;
    gap: 10px;
    margin: 2px 0 -6px;
    font-size: 10.5px;
    color: var(--color-text-faint);
    user-select: none;
  }
  .tl-day::before,
  .tl-day::after {
    content: '';
    flex: 1;
    height: 1px;
    background: var(--color-border-weak);
  }

  /* 起跑前就被拒的派活：一行细条（左侧红竖线） */
  .ev {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 5px 10px;
    border-left: 2px solid var(--color-danger);
    font-size: 11.5px;
    color: var(--color-text-muted);
  }
  .ev-kind {
    flex: none;
    padding: 0 6px;
    border-radius: 999px;
    background: var(--color-hover);
    font-size: 10.5px;
    color: var(--color-text-secondary);
  }
  .ev-detail {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .ev-time {
    flex: none;
    font-variant-numeric: tabular-nums;
  }

  /* ── 一轮对话 ── */
  .turn {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  /* 压缩的横栏、loading、摘要卡片都在 `CompactStage.svelte`：轮顶落库标记、
     轮内阶段边界、普通会话三处共用一副长相，这里不再留第二份样式。 */
  /* 撤回过的轮：整轮淡掉，但不藏（它是这条会话的一段历史） */
  .turn.revoked {
    opacity: 0.62;
  }
  /* 跑失败的轮：没有外框可红了，给过程列那条竖线上点危险色（轮尾状态字也是红的） */
  .turn.bad :global(.ai-proc) {
    border-left-color: color-mix(in srgb, var(--color-danger) 45%, transparent);
  }

  /* 用户那句话：右对齐气泡 + 悬停操作条（时间 / 复制 / 撤回）。条子一直占位、
     只在 hover 时显形，浮出来时不把对话顶一下（ChatPanel 同口径）。 */
  .msg-user-wrap {
    align-self: flex-end;
    max-width: 78%;
    display: flex;
    flex-direction: column;
    align-items: flex-end;
    gap: 2px;
  }
  .msg-user {
    max-width: 100%;
    padding: 8px 12px;
    background: var(--color-primary-soft);
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-lg);
    color: var(--color-text);
    font-size: 13px;
    white-space: pre-wrap;
    word-break: break-word;
  }
  .msg-acts {
    display: flex;
    align-items: center;
    gap: 2px;
    height: 18px;
    font-size: 10.5px;
    color: var(--color-text-muted);
    opacity: 0;
    pointer-events: none;
    transition: opacity var(--transition-fast);
  }
  .msg-user-wrap:hover .msg-acts,
  .msg-user-wrap:focus-within .msg-acts,
  .msg-ai:hover .msg-acts,
  .msg-ai:focus-within .msg-acts {
    opacity: 1;
    pointer-events: auto;
  }
  .ma-time {
    padding: 0 2px;
    font-variant-numeric: tabular-nums;
  }
  .ma-btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 20px;
    height: 18px;
    padding: 0;
    border: none;
    border-radius: 4px;
    background: transparent;
    color: inherit;
    cursor: pointer;
    transition:
      background var(--transition-fast),
      color var(--transition-fast);
  }
  .ma-btn:hover {
    background: var(--color-hover);
    color: var(--color-text-secondary);
  }

  .msg-ai {
    display: flex;
    flex-direction: column;
    gap: 8px;
    min-width: 0;
  }

  /* ── 过程块（ChatPanel `.ai-proc` 同口径）──
     跑完：一条左竖线的折叠条，**默认收起**，点开看全程；
     执行中：换成浅框容器（spinner + 秒表），整段过程按时间顺序平铺。 */
  .ai-proc {
    border-left: 2px solid var(--color-border-strong);
    padding-left: 10px;
    min-width: 0;
    align-self: stretch;
  }
  /* 执行中的过程容器：标题带 spinner + 秒表，内部按时间顺序平铺。
     跟 ChatPanel 同口径 —— **不要卡片外框**，只留同一根左竖线。 */
  .ai-proc-live {
    padding: 0;
    border: none;
  }
  .ap-head {
    display: flex;
    align-items: center;
    gap: 6px;
    font-size: 11px;
    color: var(--color-text-secondary);
  }
  .ap-secs {
    color: var(--color-text-muted);
    font-variant-numeric: tabular-nums;
  }
  /* 轮级「还在跑」：一枚实心琥珀点，缓慢呼吸（1.6s）。
     ⚠️ 不能再用环形 spinner（2026-11-14 用户：「正在执行中」的 loading 和工具调用的
        loading 一模一样，分不清）—— 环 = **某一个步骤**在转（`.t-spin` / `.at-spin`），
        点 = **整轮**还没完。同一档琥珀色，只换形状，不换语义色。 */
  .ap-live {
    flex: 0 0 auto;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 10px;
    height: 10px;
  }
  .ap-live::after {
    content: '';
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--color-primary);
    animation: ap-live-breathe 1.6s ease-in-out infinite;
  }
  @keyframes ap-live-breathe {
    0%,
    100% {
      opacity: 0.4;
      transform: scale(0.82);
    }
    50% {
      opacity: 1;
      transform: scale(1);
    }
  }
  @media (prefers-reduced-motion: reduce) {
    .ap-live::after {
      animation: none;
      opacity: 1;
      transform: none;
    }
  }
  /* ── 审批 / 提问卡（「正在执行中」容器里，等你的那一下）──
     动作跟 ApprovalBar 那套一模一样（同一个「允许/拒绝」不能两处长不一样），
     区别是这里在对话流里，所以给一层浅底 + 边框，把它跟上面的过程行分开。 */
  .ask {
    display: flex;
    flex-direction: column;
    gap: 6px;
    margin-top: 8px;
    align-self: stretch;
  }
  /* 卡片自己**不留内边距**：选项行要顶到边框，才能长成 action sheet 的样子 */
  .ask-card {
    display: flex;
    flex-direction: column;
    overflow: hidden;
    border: 1px solid var(--color-border);
    border-radius: var(--radius-md);
    background: var(--color-surface);
  }
  /* 头 = 标题 + 描述，内边距在这儿 */
  .ask-head {
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: 8px 10px;
  }
  .ask-q {
    /* 同 `ApprovalBar` 的 `.ap-q`：限高 + 内部滚动，别让一条长命令把操作按钮推出视口。 */
    max-height: 168px;
    overflow-y: auto;
    font-size: 12px;
    color: var(--color-text);
    line-height: 1.45;
    white-space: pre-wrap;
    word-break: break-word;
    overscroll-behavior: contain;
  }
  /* 选项 = **分割线式 action sheet**（2026-10-26 用户：不要每项一个边框）。
     整块一条上边线，行间一条发丝线；行本身无边框、无圆角，hover 整行浅底。
     并且**不给第一个选项任何默认强调**（模型自己在 label 里写「推荐」就够）。 */
  .ask-opts {
    display: flex;
    flex-direction: column;
    border-top: 1px solid var(--color-border-weak);
  }
  .ask-opt {
    display: block;
    width: 100%;
    padding: 7px 10px;
    border: none;
    border-radius: 0;
    background: transparent;
    color: var(--color-text-secondary);
    font-size: 12px;
    line-height: 1.4;
    text-align: left;
    /* 行内**换行**而不是省略号：action sheet 的每一行就是一句话，截断比多一行更糟 */
    white-space: normal;
    word-break: break-word;
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .ask-opt + .ask-opt {
    border-top: 1px solid var(--color-border-weak);
  }
  /* 选项里两行：label 是行本身，desc 是淡一档的小字（action sheet 的 subtitle） */
  .ask-opt-label {
    display: block;
  }
  .ask-opt-desc {
    display: block;
    margin-top: 1px;
    font-size: 11px;
    color: var(--color-text-muted);
    transition: color var(--transition-fast);
  }
  .ask-opt:hover:not(:disabled) {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .ask-opt:hover:not(:disabled) .ask-opt-desc {
    color: var(--color-text-secondary);
  }
  .ask-opt:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }
  .ask-btns {
    display: flex;
    justify-content: flex-end;
    gap: 6px;
    padding: 0 10px 8px;
  }
  .ask-btn {
    height: 22px;
    padding: 0 10px;
    border: 1px solid var(--color-border);
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--color-text-secondary);
    font-size: 11px;
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast),
      border-color var(--transition-fast);
  }
  .ask-btn:hover:not(:disabled) {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .ask-btn.yes {
    border-color: transparent;
    background: var(--color-primary);
    color: var(--color-on-primary);
  }
  .ask-btn.yes:hover:not(:disabled) {
    background: var(--color-primary-strong);
    color: var(--color-on-primary);
  }
  .ask-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }
  /* 报错也自带内边距 —— 卡片自己已经没有内边距了 */
  .ask-err {
    padding: 6px 10px 8px;
    font-size: 11px;
    color: var(--color-danger);
    word-break: break-word;
  }
  .ai-proc-live .ap-body {
    margin-top: 8px;
    /* 跟 ChatPanel 同口径：执行中的过程列限高，列内跟底滚，整轮占位不随流式一路长高 */
    max-height: 34vh;
  }
  .ai-proc summary {
    display: flex;
    align-items: center;
    gap: 6px;
    font-size: 11px;
    color: var(--color-text-muted);
    cursor: pointer;
    user-select: none;
    list-style: none;
    padding: 1px 0;
  }
  .ai-proc summary::-webkit-details-marker { display: none; }
  .ai-proc summary:hover { color: var(--color-text-secondary); }
  .ap-ico { display: inline-flex; color: var(--color-text-muted); }
  .ap-label { font-weight: 500; }
  .ap-body {
    margin-top: 6px;
    display: flex;
    flex-direction: column;
    gap: 4px;
    align-items: flex-start;
    /* 折叠内容给个最大高度，超长在里面滚，别把对话流顶走 */
    max-height: 50vh;
    overflow-y: auto;
    /* 护栏由 `use:streamBody` 挂（一处，见 `$lib/streamBody`），和 ChatPanel 的过程体同一个来源。 */
    min-width: 0;
    align-self: stretch;
  }
  /* 折进过程条里的过渡正文：跟思考/工具一个频道（次要色、小一号），不抢最终正文 */
  .ap-body .ai-text {
    align-self: stretch;
    font-size: 12.5px;
    line-height: 1.6;
    color: var(--color-text-secondary);
  }
  .pr {
    display: flex;
    align-items: flex-start;
    gap: 6px;
    min-width: 0;
    max-width: 100%;
    font-size: 11.5px;
    line-height: 1.6;
    color: var(--color-text-muted);
  }
  .pr-ico {
    flex: none;
    display: inline-flex;
    margin-top: 3px;
  }
  .pr-tx {
    min-width: 0;
    white-space: pre-wrap;
    word-break: break-word;
  }
  .pr-think .pr-tx {
    color: var(--color-text-secondary);
    /* 默认只摊一行（这一行整个是按钮，点了才展开）—— 跟内置会话的过程行同一个口径。 */
    display: -webkit-box;
    -webkit-line-clamp: 1;
    line-clamp: 1;
    -webkit-box-orient: vertical;
    overflow: hidden;
  }
  .pr-think.open {
    /* 摊开成多行以后回到「顶对齐」，图标跟着往下挪，别整段居中。 */
    align-items: flex-start;
  }
  .pr-think.open .pr-ico {
    margin-top: 3px;
  }
  .pr-think.open .pr-tx {
    display: block;
    -webkit-line-clamp: unset;
    line-clamp: unset;
    overflow: visible;
  }
  .pr-tool .pr-tx {
    flex: 1;
    font-family: var(--font-mono);
    font-size: 11px;
    color: var(--color-text-secondary);
  }
  /* 合并行（连续同名的工具）：整行是个按钮，右侧挂数量 + 折叠箭头 */
  .pr-merge {
    appearance: none;
    border: 0;
    background: transparent;
    padding: 1px 4px 1px 2px;
    margin: -1px -4px -1px -2px;
    border-radius: 5px;
    text-align: left;
    cursor: pointer;
    font: inherit;
    color: inherit;
    align-items: center;
  }
  /* 居中对齐了，图标那 3px 基线补偿要收回 */
  .pr-merge .pr-ico {
    margin-top: 0;
  }
  .pr-merge:hover {
    background: var(--color-hover);
  }
  .pr-merge:hover .pr-tx {
    color: var(--color-text);
  }
  .pr-cnt {
    flex: none;
    margin-left: 1px;
    padding: 0 5px;
    border-radius: 999px;
    background: var(--color-hover);
    font-family: var(--font-mono);
    font-size: 10px;
    line-height: 15px;
    color: var(--color-text-muted);
  }
  /* 行尾那枚展开箭头 = 全局一份的 `.proc-chev`（`styles/desktop.css`），
     和内置会话的思考行/工具行同一个形状、同一号（2026-11-05 用户：箭头不要一大一小）。 */
  /* 展开后的每一条：缩进 + 左侧细线，一眼看出是上面那行拆出来的 */
  .pr-sub {
    display: flex;
    flex-direction: column;
    gap: 3px;
    margin-left: 5px;
    padding-left: 9px;
    border-left: 1px solid var(--color-border-weak);
    max-width: 100%;
    min-width: 0;
  }
  .pr-err {
    color: var(--color-danger);
  }
  .pr-err .pr-ico {
    color: var(--color-danger);
  }
  .pr-raw .pr-tx {
    font-family: var(--font-mono);
    font-size: 11px;
    color: var(--color-text-faint);
  }

  /* 正文：字号/行高/颜色是本频道的，markdown 基础排版在 `styles/desktop.css` 的
     `.md-body`（和内置会话、动态面板共用一份） */
  .ai-text {
    font-size: 13px;
    line-height: 1.65;
    color: var(--color-text);
    word-break: break-word;
  }
  .ai-text.dim {
    color: var(--color-text-muted);
  }
  .ai-note {
    font-size: 11px;
    color: var(--color-text-muted);
  }
  /* 步骤那一行：卡片顶上的一枚淡字，不描边框、不带底色 —— 它是注脚不是控件
     （点开看全过程仍然走下面那条折叠条，这里只回答「走到第几环了」）。 */
  .ai-steps {
    font-size: 11.5px;
    line-height: 1.5;
    color: var(--color-text-muted);
    margin-bottom: 6px;
    word-break: break-word;
  }

  /* 轮尾一行淡字：客户端 · 时刻（不再挂「成功/进行中」状态字，2026-10-24 用户） */
  /* 轮尾一行：客户端 + 时刻/复制。`min-height` 顶住操作条那 18px ——
     否则 hover 浮出时间/复制时整行会往上跳一格。 */
  .ai-foot {
    display: flex;
    align-items: center;
    gap: 7px;
    min-height: 18px;
    font-size: 11px;
    color: var(--color-text-muted);
  }
  .af-state[data-state='rev'] { color: var(--color-text-muted); }
  .af-sep {
    color: var(--color-text-faint);
  }
  .af-client {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    min-width: 0;
  }
</style>
