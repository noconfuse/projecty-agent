<script lang="ts">
  import { onDestroy, tick } from 'svelte';
  import {
    chat,
    threads,
    turns,
    sendMessage,
    loadEarlierTurns,
    loadThreads,
    openThread,
    newThread,
    activeWorkdir,
    activeClient,
    steerAnchorNotes,
    type ChatTurn
  } from '$lib/stores/chat.svelte';
  import { openTab, rightTabs, activeConnection, clients } from '$lib/stores/app.svelte';
  import { jobs } from '$lib/stores/bots.svelte';
  import { pushError } from '$lib/stores/errors.svelte';
  import { api, runMediaUrl, type RunFile, type RunChip, type RunDisplay, type ToolCallRecord } from '$lib/api/client';
  import { layout } from '$lib/stores/layout.svelte';
  import { renderDiffInline, splitDiff } from '$lib/diff';
  import { createStick, type Stick } from '$lib/stick';
  import { playReveal } from '$lib/reveal';
  import { toast } from '$lib/toast.svelte';
  import Icon from '$lib/components/Icon.svelte';
  import ClientIcon from '$lib/components/ClientIcon.svelte';
  import Empty from '$lib/components/Empty.svelte';
  import StepsChip from '$lib/components/StepsChip.svelte';
  import AgentSwitch from '$lib/components/AgentSwitch.svelte';
  import DirPicker from '$lib/components/DirPicker.svelte';
  import NotificationBell from '$lib/components/NotificationBell.svelte';
  import UnattendedHub from '$lib/components/UnattendedHub.svelte';
  import ChipPreview from '$lib/components/ChipPreview.svelte';
  import SelToolbar from '$lib/components/SelToolbar.svelte';
  import { isImage, requestAttach, backfillDraft, splitByPlaceholders } from '$lib/chips.svelte';
  import { clipSel, placeSelTool } from '$lib/sel-tool';
  import ApprovalBar from '$lib/components/ApprovalBar.svelte';
  import BackgroundPill from '$lib/components/BackgroundPill.svelte';
  import Composer from '$lib/components/Composer.svelte';
  import ExecTerm from '$lib/components/ExecTerm.svelte';
  import RewindModal from '$lib/components/RewindModal.svelte';
  import TurnRail from '$lib/components/TurnRail.svelte';
  import Loading from '$lib/components/Loading.svelte';
  import Chart from '$lib/components/Chart.svelte';
  import CompactStage from '$lib/components/CompactStage.svelte';
  import { splitCharts } from '$lib/chart';
  import { palette } from '$lib/stores/search.svelte';
  import { dialog } from '$lib/dialog.svelte';
  import { procLabel, replyTextOf, toolNameFromLine, toolHintFromLine, firstLine, withoutHeadLine, codeParts, MCP_LABEL, formatTokens, htmlBlocks, trimBlankEdges } from '$lib/timeline';
  import { toolIcon, toolLabel as toolLabelOf } from '$lib/toolLabels';
  import { streamBody } from '$lib/streamBody';
  import { atMs, clockMs, fullClockMs } from '$lib/time';
  import { createCopyFeedback } from '$lib/copy.svelte';
  import { pathName, relFromWorkdir } from '$lib/fsPath';
  import { openChatLink } from '$lib/chat-links.svelte';

  let scroller = $state<HTMLDivElement | null>(null);

  // Composer 暴露的 focusEditor（组件实例导出对象,只需要这一个方法）
  let composerEl = $state<{ focusEditor: () => void } | null>(null);

  /// 滚动区「贴底」的唯一实现（`$lib/stick`）：意图归它管，这里只在切会话 / 跳轮次时
  /// 告诉它「回到贴底」或「让开」。
  let stick: Stick | null = null;
  const list = $derived(turns());

  // 标题栏：当前会话的标题（新会话还没落库 ⇒ 占位）。
  // ⚠️ 标题由后端从第一句话生成，`threads` 是轮询刷新的 ⇒ 这里只读、不另拉。
  const threadTitle = $derived.by(() => {
    if (!chat.selectedId) return '新会话';
    return threads.items.find((t) => t.id === chat.selectedId)?.title || '新会话';
  });

  // 标题栏右侧那组元信息（2026-10-27 用户：「标题栏左侧只需要展示标题，平台名 / CLI
  // 终端名称 / 项目名等等靠右展示，右侧如果有 icon 就在 icon 的左边」）。
  // 普通会话没有「平台 / 项目」这两个概念，对应的是「哪家客户端在跑」+「在哪个目录跑」。
  const clientLabel = $derived.by(() => {
    const id = activeClient();
    if (id === 'assistant') return '内置助手';
    return clients.data?.clients.find((c) => c.id === id)?.label ?? id;
  });
  /// 每一轮的回复底部标「这轮是谁干的」：按落进 RunRecord 的事实映射，**不读当前选中的
  /// agent** —— 用户切了 agent，老轮次仍要显示当时那个。内置 program="内置"，
  /// ACP 的 program 就是 client id；老记录 / client 被删时退回 id 本身。
  function agentOf(run: ChatTurn['run']): { id: string; label: string } | null {
    if (!run.builtin && !run.program) return null;
    if (run.builtin || run.program === '内置') return { id: 'assistant', label: '内置助手' };
    const id = run.program ?? '';
    const label = clients.data?.clients.find((c) => c.id === id)?.label ?? (id || 'Projecty');
    return { id, label };
  }
  /// 切换会话 agent 成功后：拉一遍会话列表让 client 标识 / 控件更新
  /// （ACP 模型缓存已在 api 层清掉，三枚胶囊会按新 agent 重新探测）。
  async function onAgentSwitched() {
    await loadThreads(true);
  }

  /// 改这条会话的工作目录（输入框下方目录控件，2026-11-21 从标题栏搬下来）。
  /// 仅「会话还没发生」时可达；一旦有轮次，目录由 dirLocked 锁死，这个函数不会被调用。
  /// 后端写库后 loadThreads 刷新 threads ⇒ activeWorkdir() 跟着更新、控件显示新目录。
  async function onDirPicked(workdir: string) {
    const conn = activeConnection.name;
    const tid = chat.selectedId;
    if (!conn || !tid) return;
    try {
      await api.setThreadWorkdir(conn, tid, workdir);
      await loadThreads(true);
    } catch (e) {
      pushError('ui', `切换目录失败：${e instanceof Error ? e.message : String(e)}`);
    }
  }

  /// 会话一旦发生（已有轮次、或首轮正在跑）⇒ 目录锁死，不允许再改（2026-11-22 用户）。
  /// 目录是这条会话的工作上下文， agent 已经跑过之后改它只会让后续轮次和已产的产物对不上。
  const dirLocked = $derived(list.length > 0 || !!chat.runningRunId);

  // ── 会话内搜索（⌘F）────────────────────────────────────────────────
  //
  // 2026-10-26 用户：「每一个会话中栏右侧可以加搜索，单独搜索当前会话中消息」。
  // 数据**不用另外拉**：`turns()` 已经把整段对话（用户提问 + AI 每一行）摊在内存里了，
  // 但界面上显示的是 markdown 渲染出来的 HTML ⇒ 只能走 DOM：TreeWalker 扫文本节点，
  // 命中处包一层 `<mark class="fnd">`，跟浏览器自带的「页内查找」一个套路。
  //
  // ⚠️ 这些 mark 是我们塞进 `{@html}` 产物里的，Svelte 并不知道 ⇒ 每次重扫前必须**全部拆掉**
  //    （`clearMarks` 里换回纯文本 + `normalize()`），否则会套娃、计数越滚越多。
  // ⚠️ 重扫的依赖只有「换了会话 / 多了几轮」（`findKey`），**故意不含**流式新增的行 ——
  //    否则模型每吐一行就重建一次高亮，还把滚动位置拽回第一个命中。
  let findOpen = $state(false);
  let findQ = $state('');
  let findEl = $state<HTMLInputElement | null>(null);
  /// 命中总数、当前第几个（1 起）。DOM 节点放普通数组，别塞进 `$state`。
  let hitCount = $state(0);
  let cur = $state(0);
  let hits: HTMLElement[] = [];
  const findKey = $derived(`${chat.selectedId ?? ''}:${list.length}`);

  function clearMarks() {
    if (scroller) {
      for (const m of scroller.querySelectorAll('mark.fnd')) {
        const p = m.parentNode;
        if (!p) continue;
        p.replaceChild(document.createTextNode(m.textContent ?? ''), m);
        p.normalize();
      }
    }
    hits = [];
    hitCount = 0;
    cur = 0;
  }

  /** 扫一遍当前会话的 DOM，把命中处包成 `mark.fnd`。 */
  function applyMarks(raw: string) {
    clearMarks();
    const needle = raw.trim().toLowerCase();
    if (!scroller || !needle) return;
    const walker = document.createTreeWalker(scroller, NodeFilter.SHOW_TEXT, {
      acceptNode(node) {
        const t = node.nodeValue ?? '';
        const p = node.parentElement;
        if (!p || !t.trim()) return NodeFilter.FILTER_REJECT;
        // 已经包过的、以及脚本/样式/输入框里的文本都跳过
        if (p.closest('mark.fnd, script, style, textarea')) return NodeFilter.FILTER_REJECT;
        return t.toLowerCase().includes(needle)
          ? NodeFilter.FILTER_ACCEPT
          : NodeFilter.FILTER_REJECT;
      }
    });
    const nodes: Text[] = [];
    while (walker.nextNode()) nodes.push(walker.currentNode as Text);

    const found: HTMLElement[] = [];
    for (const node of nodes) {
      const text = node.nodeValue ?? '';
      const low = text.toLowerCase();
      let at = low.indexOf(needle);
      if (at < 0) continue;
      const frag = document.createDocumentFragment();
      let from = 0;
      while (at >= 0) {
        if (at > from) frag.appendChild(document.createTextNode(text.slice(from, at)));
        const mark = document.createElement('mark');
        mark.className = 'fnd';
        mark.textContent = text.slice(at, at + needle.length);
        frag.appendChild(mark);
        found.push(mark);
        from = at + needle.length;
        at = low.indexOf(needle, from);
      }
      if (from < text.length) frag.appendChild(document.createTextNode(text.slice(from)));
      node.parentNode?.replaceChild(frag, node);
    }
    hits = found;
    hitCount = found.length;
    if (found.length) focusHit(0);
  }

  /// 跳到第 i 个命中（取模循环）。只换 `on` 类，不重扫。
  function focusHit(i: number) {
    if (!hits.length) return;
    const idx = ((i % hits.length) + hits.length) % hits.length;
    cur = idx + 1;
    hits.forEach((h, j) => h.classList.toggle('on', j === idx));
    hits[idx].scrollIntoView({ block: 'center' });
  }

  function openFind() {
    // 有浮层开着就不开：`findEl.focus()` 会把焦点从全局搜索面板 / 改名弹窗的输入框里抢走，
    // 用户接着打字就打进了看不见的查找条。
    if (palette.open || dialog.input || dialog.confirm || dialog.consent) return;
    findOpen = true;
    // 输入框是 `{#if}` 里刚渲染的，等这一拍 DOM 落位再 focus
    queueMicrotask(() => findEl?.focus());
  }

  function closeFind() {
    findOpen = false;
    findQ = '';
    clearMarks();
  }

  function onFindKey(e: KeyboardEvent) {
    if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      closeFind();
    } else if (e.key === 'Enter') {
      if (e.isComposing) return; // 输入法选词
      e.preventDefault();
      focusHit(cur + (e.shiftKey ? -2 : 0));
    } else if (e.key === 'ArrowDown') {
      e.preventDefault();
      focusHit(cur);
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      focusHit(cur - 2);
    }
  }

  // 查询词 / 会话 / 轮数变了 ⇒ 重扫（160ms 防抖：别每敲一个字就全量扫一遍长对话）
  $effect(() => {
    if (!findOpen) {
      clearMarks();
      return;
    }
    void findKey; // 依赖
    const q = findQ;
    const t = setTimeout(() => applyMarks(q), 160);
    return () => clearTimeout(t);
  });

  // ⌘F / Ctrl+F：开本会话搜索（webview 里浏览器自带的页内查找够不到这些渲染出来的文本）
  $effect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'f') {
        e.preventDefault();
        if (findOpen) closeFind();
        else openFind();
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  });

  // 切会话 / 换到新的一轮 ⇒ 回到「贴底」的初始态（上一条会话往上翻过的话，新会话不该继承）。
  // 滚动位置、内容增长、视口变化全部交给 `$lib/stick`，这里只表达「要贴底」这个意图。
  //
  // ⚠️ 不能只 `stick?.pin()` 一次：首帧 `stick` 还没建、正文也还没从接口回来 ——
  //    那一下会打空，打开旧会话时停在最上面（2026-11-12 用户报「最后一轮没显示完整」，
  //    后端数据是全的，浏览器里滚到底就能看到）。等两帧，等 stick 挂上 + 内容落地。
  let lastThreadId: string | null = null;
  let lastDetailId: string | null = null;
  let pinRaf = 0;
  $effect(() => {
    const tid = chat.selectedId ?? null;
    const did = chat.detail?.id ?? null;
    if (tid === lastThreadId && did === lastDetailId) return;
    lastThreadId = tid;
    lastDetailId = did;
    if (pinRaf) cancelAnimationFrame(pinRaf);
    // 新会话从「文档式」重新开始：上一条跟过底的记忆不带过来（短会话要从顶往下排）。
    stick?.reset();
    pinRaf = requestAnimationFrame(() => {
      stick?.pin();
      pinRaf = requestAnimationFrame(() => {
        pinRaf = 0;
        stick?.pin();
      });
    });
  });

  // ── 内容入场：切会话 / 历史读完的那一拍，整块对话淡进来 ──
  // 只认「会话 id + loading」这两个**低频**转折点。故意不读 detail：流式输出时它每帧
  // 都变，读进来就会一遍遍重播淡入。loading → 内容的那次硬切正是要盖住的那一下。
  // 打在常驻的 .chat-scroll 上（WAAPI，不重建 DOM）⇒ 滚动位置、终端实例全都留着。
  let lastRevealKey = '';
  $effect(() => {
    const key = `${chat.selectedId ?? ''}:${chat.loading}`;
    if (key === lastRevealKey) return;
    lastRevealKey = key;
    const duringLoad = chat.loading;
    // 占位出现得快，一整屏内容出现得柔（时长在 desktop.css 的动效令牌里）。
    void tick().then(() => playReveal(scroller, duringLoad));
  });

  // ── 更早的上下文：滚近顶部自动补页（2026-11-15 用户：按钮去掉，自然加载）──
  // 补上的内容全插在视口**上方**，不校准的话滚动条会被新内容推走（跳一下）。
  // 锚定法：记住补页前的旧首块，补完把它摆回内容顶 —— 用户视野纹丝不动，
  // 更早的轮次安静地长在头顶。（`overflow-anchor: none` 已关掉浏览器自带的锚定，
  // 那套对「顶部插入」不管用，只对底部增长有用。）
  let earlierBusy = false;
  async function loadEarlierAnchored() {
    if (earlierBusy || !chat.earlierAvailable || chat.loadingEarlier) return;
    const el = scroller;
    if (!el) return;
    const anchor = el.firstElementChild;
    earlierBusy = true;
    try {
      await loadEarlierTurns();
      await tick();
      const el2 = scroller;
      if (!el2 || !anchor?.isConnected) return;
      // 锚块补页前贴着内容顶（.chat-scroll 的 padding-top），补完把它放回原位
      const top = anchor.getBoundingClientRect().top - el2.getBoundingClientRect().top;
      el2.scrollTop += top - 16;
    } finally {
      earlierBusy = false;
    }
  }

  // 浮标钉在 `.chat-main` 上（不跟着内容滚）⇒ 用户一动滚动条就收掉，别让它对着别的文字。
  // 顺带（同一事件）：滚近顶部就自动补更早的一页 —— 触发线 320px，比一屏矮，
  // 正常往下读历史不会误触；补完位置锚定回原视野（见 `loadEarlierAnchored`）。
  function onScroll() {
    pick = null;
    const el = scroller;
    if (el && el.scrollTop < 320) void loadEarlierAnchored();
  }

  /// 选中的这条会话**读完了、一条轮次都没有**（历史被清空过 ⇒ 会话还在、轮次没了）。
  /// 发出去那一拍不算：那时 `detail` 也还没回来，靠 `runningRunId` / `resuming` 认「已经在跑了」，
  /// 别让输入框闪一下又消失（同上面那段空窗的口径）。
  const noTurns = $derived(
    !!chat.selectedId &&
      !chat.detail &&
      !chat.loading &&
      chat.runningRunId === null
  );
  /// 这一轮**已经收尾**：那句「在做」到此不再是正在发生的事（给 `StepsChip` 用）。
  /// 判据跟「过程行什么时候折起来」同一个口径（`status` 既不是 running 也不是 idle），不在这里另立一套。
  const runSettled = $derived(
    !!chat.detail && chat.detail.status !== 'running' && chat.detail.status !== 'idle'
  );
  /// 审批 / 询问条贴在输入框的**外上沿**，不占框体（答的时候输入框和停止键都还在用）。
  /// 输入框上方那一摞自上而下 = 后台任务 chip → 等你答话 → 输入框（2026-11-03 用户：底栏
  /// 那枚胶囊「放这儿感觉有点奇怪还很难发现」⇒ 挪上来悬浮；11-01 那条「上方只留给等你答」
  /// 的分工同时作废 —— 等你答仍占住贴着框体的那格，监视器在它上面，来了浮层就往上顶）。
  const hasAp = $derived((chat.detail?.approvals?.length ?? 0) > 0);

  // ── 定时任务会话：到底部不挂输入框（2026-10-27 用户：「定时任务不需要输入」）──
  // 定时任务的「会话」就是它的执行记录流（每轮都是任务到点自动跑的，没人守着输入）。
  // 判别 = 当前会话的 thread_id 命中左栏定时任务列表（`jobs.items`，5s 轮询常驻）；
  // 再加一条兜底：这一轮本身就是定时任务触发的（`trigger.schedule_id`）—— 任务列表
  // 正在刷新 / 任务刚被删掉的那一拍，不至于把输入框摆到一个执行记录流下面。
  const isScheduleThread = $derived(
    !!chat.selectedId &&
      ((jobs.items ?? []).some((j) => j.thread_id === chat.selectedId) ||
        !!chat.detail?.trigger?.schedule_id)
  );


  /** Composer 发车：草稿已在里面校验过，这里只管把芯片拼成 images。 */
  async function handleSend(p: {
    prompt: string;
    images: string[];
    attachments: string[];
    display: RunDisplay;
  }) {
    // 发送 = 「我要看这条的回复」：不管现在是不是正翻在历史里，都回到贴底跟新
    //（之前缺这一步：上翻看历史时发消息，自己的气泡和流式回复全在视口外）。
    stick?.pin();
    return sendMessage(p.prompt, chat.selectedId ?? undefined, p.images, p.attachments, p.display);
  }

  // ── 用户气泡里的附件 chip（2026-10-24 用户）──
  //
  // 原来附件在气泡里只是**裸文件名**（`图片拼接.jpeg 帮我把这个文件上传…`）—— 跟输入框
  // 里的 chip 完全两个样子，也 hover 不出预览。记录里现在带着 `attachments`（相对路径，
  // 按放置顺序），这里把它们画成 chip，正文里那几段路径摘掉（它们已经是 chip 了）。
  /** 气泡里 hover 的 chip（跟输入框共用 `ChipPreview` —— 两边预览必须一模一样）。 */
  let pv = $state<{ x: number; y: number; below: boolean; chip: RunChip } | null>(null);

  /** 气泡里这一轮附带的文件（老记录没有 ⇒ 空数组，退回纯文本）。 */
  function attsOf(turn: ChatTurn): string[] {
    return turn.run.attachments ?? [];
  }

  /** 正文里把附件路径摘掉 —— 只摘**第一次**出现：用户自己又打了一遍同样的字就别动。 */
  function promptWithoutAtts(turn: ChatTurn): string {
    let s = turn.run.prompt ?? '';
    for (const rel of attsOf(turn)) {
      const i = s.indexOf(rel);
      if (i < 0) continue;
      s = s.slice(0, i) + s.slice(i + rel.length);
    }
    return s
      .replace(/[ \t]{2,}/g, ' ')
      .replace(/[ \t]+\n/g, '\n')
      .replace(/^\s+/, '')
      .trim();
  }

  /** 老记录只有附件路径（没有 `display`）：照输入框里的样子造一枚文件 / 图片 chip。 */
  function legacyAttChip(rel: string): RunChip {
    return { kind: isImage(rel) ? 'image' : 'file', label: pathName(rel), rel };
  }

  // ── 用户气泡按「输入框原样」回显（2026-10-27 用户）──
  //
  // 以前气泡直接渲染 `run.prompt` —— 那是**喂给模型**的整段（chip 展开成路径 + 行号，
  // 末尾还拼着「以下是选中的页面元素…」「本轮请按 技能 … 执行」这类附录），用户看到的
  // 是一堆机器话。现在记录里另存一份 `display`（输入框里的文字 + chip），气泡照它画：
  // 文字原样，chip 处画成跟输入框一样的胶囊。
  type SaidPart = { text?: string; chip?: RunChip };

  /** 把 `display.text` 按占位符切成「文字 / chip」交替的片段。
   *  「第 N 个 `[文件]` ↔ 这一类第 N 枚 chip」这套对位只在 `chips.svelte.ts` 有一份
   *  （`splitByPlaceholders`）—— 撤回回填那句走的也是它，两处各数一遍迟早数歪。 */
  function displayParts(d: RunDisplay): SaidPart[] {
    return splitByPlaceholders(d.text, d.chips ?? []);
  }

  /** 「复制提问」复制用户看到的那份（chip 用它的显示名），不是喂模型的整段。 */
  function displayCopy(turn: ChatTurn): string {
    const d = turn.run.display;
    if (!d) return turn.run.prompt ?? '';
    return displayParts(d)
      .map((p) => p.chip?.label ?? p.text ?? '')
      .join('');
  }

  /** 撤回后放回输入框的那一句：**原样**放回去 —— 文字是文字，文件还是胶囊、技能还是胶囊
      （`display.text` 里那个 `[文件 1]` 就是胶囊在句中的位置），不是打散的一串裸路径。
      用户撤回来就是要改这句话，样式丢了等于让他重摆一遍附件。
      ⚠️ 老记录没有 `display` ⇒ 退回 `prompt` 纯文本（那句本来就是裸文本）。 */
  function backfillTurn(turn: ChatTurn) {
    const d = turn.run.display;
    if (d) backfillDraft(d.text, d.chips ?? []);
    else backfillDraft((turn.run.prompt ?? '').trim());
  }

  function chipIcon(c: RunChip): 'image' | 'folder' | 'wrench' | 'terminal' | 'alert' | 'pointer' | 'check' | 'message-square' | 'quote' | 'file' {
    if (c.kind === 'image') return 'image';
    if (c.kind === 'dir' || c.kind === 'project') return 'folder';
    if (c.kind === 'skill') return 'wrench';
    if (c.kind === 'term') return 'terminal';
    if (c.kind === 'console') return 'alert';
    if (c.kind === 'el') return 'pointer';
    if (c.kind === 'task') return 'check';
    if (c.kind === 'msg') return 'message-square';
    if (c.kind === 'quote') return 'quote';
    return 'file';
  }

  /** 气泡 chip 悬停：浮层位置跟输入框那套算法一致（240px 宽，右边贴不住就往里收；
   *  上面放不下就翻到 chip 下方 —— 第一条消息贴着聊天区顶部）。 */
  function showChip(c: RunChip, el: HTMLElement) {
    const r = el.getBoundingClientRect();
    const x = Math.max(8, Math.min(r.left, window.innerWidth - 240 - 12));
    const below = r.top < 200;
    pv = { x, y: below ? r.bottom : r.top, below, chip: c };
  }

  // ── 对话记录里「选中一段 → 添加到对话」（2026-11-02 用户拍板，第四个入口）──
  //
  // 右栏文件预览、右栏终端、页面元素都已经有这一枚浮标，唯独中栏聊过的那段话选不了：
  // 想「就着刚才那句继续」只能整段复制再粘进输入框。走的是同一条 `requestAttach` 通道、
  // 同一枚浮标（`SelToolbar`）+ 同一个定位算法（`placeSelTool`）—— 一概念一个家。
  //
  // ⚠️ 只认**消息正文**里的选区：终端那块（`.et`）的选区不是 DOM 文字（xterm 自己管，
  //    右栏终端那一路已有入口）；输入框是 contenteditable；按钮 / 时间条 / 折叠条点了不该弹。
  //    认不出说话人（选区跨了两处、或落在被排除的地方）⇒ **不弹浮标**（同 FilePanel 的口径，
  //    宁可没有，也不给一个假的）。
  let mainEl = $state<HTMLDivElement | null>(null);
  let pick = $state<{ x: number; y: number; text: string; who: string } | null>(null);
  /// 按下点：选区从按下点长到释放点，浮标要贴**释放点外侧**，别压住刚框好的那几行
  let downAt: { x: number; y: number } | null = null;

  function rememberDown(e: MouseEvent) {
    downAt = e.button === 0 ? { x: e.clientX, y: e.clientY } : null;
  }

  function nodeEl(n: Node | null): Element | null {
    if (!n) return null;
    return n.nodeType === Node.TEXT_NODE ? n.parentElement : (n as Element);
  }

  /** 这段选中文字出自谁的口 —— 认不出返回 null（不弹浮标）。 */
  function speakerOf(el: Element | null): string | null {
    if (!el) return null;
    if (el.closest('.et, .c-input, .c-box, button, .msg-acts, .tf-card')) return null;
    // 系统状态横条（失败红条 / 停止 / 告警黄条）长在 `.msg-ai` 里，但那是执行框架说的话，
    // 不是助手的观点。选中它们「添加到对话」时若标成「助手说的」，模型会把故障文案误读成
    // 助手自己讲过的话（2026-11-23 用户报：「上下文压不成…」被引用成「助手说的」）。
    // 必须在 `.msg-ai` 之前判，否则会被它的分支吃掉。
    if (el.closest('.turn-fail, .turn-stopped, .turn-warn')) return '系统提示';
    if (el.closest('.msg-user-wrap')) return '我说的';
    if (el.closest('.ai-think')) return '助手想的';
    if (el.closest('.tool-item')) return '工具输出';
    if (el.closest('.msg-ai')) return '助手说的';
    return null;
  }

  function showPickAt(e: MouseEvent) {
    if (e.button !== 0) return; // 右键/中键不该弹
    const box = mainEl;
    const sel = window.getSelection();
    const text = sel?.rangeCount ? sel.toString() : '';
    const range = sel?.rangeCount ? sel.getRangeAt(0) : null;
    // 两端必须落在同一类文字里：从提问一直框到回复 ⇒ 说清是谁说的就说不清 ⇒ 不弹
    const a = range ? speakerOf(nodeEl(range.startContainer)) : null;
    const b = range ? speakerOf(nodeEl(range.endContainer)) : null;
    const who = a && a === b ? a : null;
    if (!box || !text.trim() || !who) {
      downAt = null;
      pick = null;
      return;
    }
    const dx = downAt ? e.clientX - downAt.x : 0;
    const dy = downAt ? e.clientY - downAt.y : 0;
    downAt = null;
    pick = { ...placeSelTool(box, e.clientX, e.clientY, dx, dy, false), text, who };
  }

  function addSelection() {
    const p = pick;
    pick = null;
    if (!p) return;
    const body = clipSel(p.text.trim());
    // 行数只数**有字的那几行**：跨段落框选时 `Selection.toString()` 会在段落之间塞空行，
    // 按 `split(\n)` 数会把「三段话」标成「5 行」，跟人眼看到的对不上。
    const total = body.split('\n').filter((s) => s.trim()).length;
    requestAttach({ kind: 'quote', label: `${p.who} · ${total} 行`, text: body });
    window.getSelection()?.removeAllRanges();
  }

  /// 切会话 ⇒ 浮标收掉：它框的是上一条会话里的文字，跟着翻过去只会对着空白误导人。
  $effect(() => {
    if (chat.selectedId) pick = null;
  });

  // 输入框上方那条轮播小提示 2026-11-11 撤掉了（用户：「输入框顶部的轮播可以去掉了」）——
  // 快捷键 / 技能 / 引用这些能力已经写进 placeholder 和「＋」「/」「@」几个入口里，
  // 空态上方再滚一行小字只是噪声。

  function fmtTime(iso: string) {
    const t = atMs(iso);
    return t ? clockMs(t) : '';
  }

  const STATE_LABEL: Record<string, string> = {
    running: '进行中',
    idle: '等你输入',
    ok: '完成',
    failed: '失败',
    stopped: '已停止',
    interrupted: '已中断'
  };

  /** 节奏点浮层里的「这一轮大概讲什么」：优先用户那句话，没有就取第一段回答。 */
  function turnGist(turn: ChatTurn, i: number): string {
    const p = displayCopy(turn).trim();
    // 定时任务那种模板提示词每轮都一样，看它认不出是哪天 ⇒ 换成这轮回答的首段
    if (p && p.length <= 120) return p;
    const t = turn.lines.find((l) => l.kind === 'text')?.text.trim();
    // 回答原文是 markdown：浮层里不渲染格式，去掉加粗/行内代码和列表记号，读着才不像符号汤
    if (t) return t.replace(/\*\*|`/g, '').replace(/\s+/g, ' ').slice(0, 160);
    return p ? p.slice(0, 160) : `第 ${i + 1} 轮`;
  }

  /** 右侧「轮次节奏点」：一轮一根，hover 看大概，点它滚到那一轮。 */
  const railItems = $derived(
    list.map((t, i) => ({
      id: t.run.id || `t${i}`,
      label: turnGist(t, i),
      sub: `${STATE_LABEL[t.run.status] ?? t.run.status} · ${fmtTime(t.run.at)}`,
      tone:
        t.run.status === 'failed'
          ? 'bad'
          : t.run.status === 'stopped' || t.run.status === 'interrupted'
            ? 'muted'
            : t.run.status === 'running'
              ? 'run'
              : ''
    }))
  );

  function jumpToTurn(id: string) {
    const el = scroller?.querySelector<HTMLElement>(`[data-turn-id="${CSS.escape(id)}"]`);
    if (!el) return;
    // 点节奏点跳到某一轮 = 用户主动离开底部，先解绑贴底；等他自己滚回底边再恢复。
    stick?.release();
    // 交给浏览器滚最近的可滚祖先（就是 `.chat-scroll`；窗口本身不滚）
    el.scrollIntoView({ behavior: 'smooth', block: 'start' });
  }

  /// CLI 终端右上角那颗状态标的状态 —— **跟左栏转圈同一个来源**（`threads.live`）。
  ///
  /// `fallback` 是种子记录（`cliLast.run.status`）：它只代表「首次发起那一轮」怎么结束的。
  /// CLI 会话重开终端接着聊时，那条裸 PTY **不落 RunRecord** ⇒ 记录永远停在当初的
  /// `stopped`，而左栏（看 `threads.live`）正在转圈 —— 2026-10-23 用户报的
  /// 「右边任务在跑、终端右上角已停止」就是这个。所以这里一律先问 `live`。
  function cliPillState(fallback: string): string {
    const id = chat.selectedId;
    const live = id ? threads.live[id] : undefined;
    return live || fallback;
  }

  // ── 执行失败：原因就摆在对话里，不弹窗（2026-11-14 用户：「对话界面其实是有错误
  // 和原因的，没必要再弹窗，不然两个重复的错误显示」；2026-11-16 用户连「看全文」
  // 入口和 meta 行的错误 icon 也一并砍了 —— 界面上已经有原因，再来一份全是重复）──
  // 红条给 `detail`（后端收尾时翻好的人话）；`turnErrText` 只剩 CLI 徽标一处用户。
  /// 这一轮的错误行文本（剥掉 CLI 自带的 `Error: ` 前缀，弹窗红点上不能再叠一层 chrome）。
  function turnErrText(turn: ChatTurn): string | null {
    const t = turn.lines.find((l) => l.kind === 'err')?.text.trim();
    return t ? t.replace(/^error:\s*/i, '') : null;
  }

  /// 这一轮**为什么失败**（终端上方的红条 / 对话流里的失败行共用）。
  ///
  /// 只认 `detail` —— 后端在收尾时就已经把它说成人话了：先查翻译表
  /// （`clients::known_failure_hint`），查不到就取错误原文首行（`runner::first_line`）。
  /// 轮次行不带 stderr，界面也没有第二个落点，所以这里不做任何「再去翻原文」的兜底。
  function failText(turn: ChatTurn): string | null {
    return (turn.run.detail ?? '').trim() || null;
  }

  // ── 工具行（2026-10-20 用户）──
  // 「工具调用、命令执行等等，都要在前面有不同含义的 icon，然后有 loading」+
  // 「文件名需要可点击……diff 数量需要可点击」。
  // 数据源：`turns()` 把每一行 tool 对上结构化的 `ToolCallRecord`（`is_error===null` = 在跑）。

  // 工具行的图标（文件 → 笔、命令 → `>_`、联网 → 地球、其余 → 扳手）现在跟群时间线共用
  // `$lib/toolLabels::toolIcon` —— 两处各写一份必然走偏（2026-11-14）。
  /** 取这行工具的**原始名**（不是中文）：实时用 `tc.name`，回显从整行 `名称 · hint` 剥出前半段。
      中文名在这上面再查一次表（`$lib/toolLabels`），这里保留原始名是给悬停看的：
      表里没登记的名字（外部 CLI 自己报的）看着还是英文，鼠标上去就能核对那确实是它的原名。 */
  function toolNameOf(tc: import('$lib/api/types').ToolCallRecord | undefined, fallback: string): string {
    return tc?.name || toolNameFromLine(fallback);
  }
  /** 单个工具的耗时：只给一个安静的尾注，不抢过程行的注意力。
      「模型慢」和「工具慢」在这里分开 —— 工具行上是后者，这一轮总时长在轮次头。 */
  function fmtToolMs(ms: number): string {
    if (ms < 1000) return `${ms}ms`;
    const s = ms / 1000;
    if (s < 10) return `${s.toFixed(1)}s`;
    if (s < 60) return `${Math.round(s)}s`;
    return `${Math.floor(s / 60)}m${Math.round(s % 60)}s`;
  }
  /** diff 统计：`+N` / `-M`（`splitDiff` 第一段就是这次写的那个文件）。 */
  function diffStats(diff: string): { add: number; del: number } {
    const f = splitDiff(diff)[0];
    if (f) return { add: f.add, del: f.del };
    // ⚠️ 内置 `edit_file` 的 diff 是 `--- a/x` + `+++ b/x` + `@@`，**没有 `diff --git` 头**
    //    （见 `assistant/edit.rs::unified_diff`）⇒ `splitDiff` 切不出文件段，`+N/−M` 会一直
    //    显示 0。这里退一步直接数行；文件头两行不算。
    let add = 0;
    let del = 0;
    for (const line of diff.split('\n')) {
      if (line.startsWith('+++') || line.startsWith('---')) continue;
      if (line.startsWith('+')) add++;
      else if (line.startsWith('-')) del++;
    }
    return { add, del };
  }

  /** 文件写类工具的变更文本：优先用后端抠好的 `diff`；拿不到（历史记录 / `write_file`
   *  的成功返回只有一句「已写入」）就用**参数现拼**一份 —— `edit_file` 的
   *  `old_string` / `new_string` 就是那一处改动的两边，`write_file` 的 `content`
   *  就是整份新内容。保证「改文件 / 写文件」这一行永远有 +N/−M 和可看的对比，
   *  而不是把 old/new 原文当参数摊出来。 */
  function toolDiff(tc: ToolCallRecord): string | null {
    if (tc.diff) return tc.diff;
    const args = (tc.args ?? {}) as Record<string, unknown>;
    const str = (k: string) => (typeof args[k] === 'string' ? (args[k] as string) : '');
    const rel = str('path') || str('file_path') || tc.hint || '';
    const lines = (s: string) => s.replace(/\n$/, '').split('\n');
    if (tc.name === 'edit_file') {
      const oldS = str('old_string');
      const newS = str('new_string');
      if (!oldS && !newS) return null;
      const o = lines(oldS);
      const n = lines(newS);
      const body = [...o.map((l) => `-${l}`), ...n.map((l) => `+${l}`)].join('\n');
      return `--- a/${rel}\n+++ b/${rel}\n@@ -1,${o.length} +1,${n.length} @@\n${body}\n`;
    }
    if (tc.name === 'write_file') {
      const content = str('content');
      if (!content) return null;
      const n = lines(content);
      return `--- /dev/null\n+++ b/${rel}\n@@ -0,0 +1,${n.length} @@\n${n.map((l) => `+${l}`).join('\n')}\n`;
    }
    return null;
  }

  // 生效目录 = 当前会话的任务级目录（没有则回落连接默认目录），见 chat store。
  const workdir = $derived(activeWorkdir());

  /** 按路径在右栏「工作区」tab 打开它（多实例，payload = 相对路径）。 */
  function openFileByPath(path: string) {
    // 后端 `/api/fs/*` 只收相对路径（`files.rs::resolve` 见绝对路径就 400，2026-10-21 用户报），
    // 而 agent 写文件常给绝对路径 ⇒ 先剥掉 workdir 前缀；越出 workdir 的剥不出去 ⇒ 别硬开。
    const rel = relFromWorkdir(path, workdir);
    if (rel === null || !workdir) {
      // 别静默没反应 —— 用户点了一枚看着能点的地址。
      toast('info', '这个文件在工作目录外，右栏预览打不开');
      return;
    }
    openTab({
      id: `files-${Date.now()}`,
      kind: 'files',
      label: pathName(path) || path,
      payload: rel
    });
    layout.rightOpen = true;
  }

  /** 哪些工具行该给一枚可点的「地址」。
      旧口径只认后端标的 `kind:"file"`（只给 edit_file / write_file 标）⇒ `read_file` 读到的
      文本、Markdown、CSV、docx/xlsx 正文全都没有入口，只剩一条被截到 60 字的 hint。
      读和写都是「这一步碰了哪个文件」，该走同一个动作：点地址 → 右栏工作区预览
      （2026-11-14 用户：「除了图片，read_file 是不是还处理其他文件」）。 */
  const FILE_TOOLS = new Set(['read_file', 'edit_file', 'write_file']);
  function fileButtonPath(tc: ToolCallRecord | undefined): string {
    if (!tc) return '';
    // 生图 / 生视频的产物路径由后端记在 `tc.image` 上（结果里造出来的，不在入参）⇒
    // 它也要能点开去右栏预览，跟「读 / 写文件」同一个出口。
    if (tc.image?.path) return tc.image.path;
    if (!FILE_TOOLS.has(tc.name) && tc.kind !== 'file') return '';
    const a = (tc.args ?? {}) as Record<string, unknown>;
    const p =
      typeof a.path === 'string' ? a.path : typeof a.file_path === 'string' ? a.file_path : '';
    // 历史回显可能没带 args ⇒ 退回 hint（它截到 60 字，长路径会打不开，但总比没有强）。
    return p || tc.hint || '';
  }

  /** 点工具行上的地址 ⇒ 右栏「工作区」。
      ⚠️ 图片走 `media` payload：截图常在会话调试目录（workdir 外），`/api/fs/*` 越界即拒，
      但这一步自己的 `/api/runs/media` 认得它。两边落在**同一个**工作区面板里，
      不给图片单开一种全屏预览（见 `FilePanel` 里的 `initialMedia`）。 */
  function openToolFile(turn: ChatTurn, tc: ToolCallRecord | undefined) {
    const path = fileButtonPath(tc);
    if (!path || !tc) return;
    if (tc.image) {
      openTab({
        id: `files-media-${tc.id}`,
        kind: 'files',
        label: pathName(path) || path,
        payload: JSON.stringify({
          media: {
            conn: activeConnection.name ?? '',
            run: turn.run.id,
            call: tc.id,
            label: path
          }
        })
      });
      layout.rightOpen = true;
      return;
    }
    openFileByPath(path);
  }

  /** 点「子代理」那一行 ⇒ 右栏那一栏（单例，payload = 这一轮的执行 id）。
      时间线上只留一行，翻过的东西都在这栏里 —— 探索过程不该挤掉主会话的时间线。 */
  function openSubTab(turn: ChatTurn) {
    openTab({ id: 'subagent', kind: 'subagent', label: '子代理', payload: turn.run.id });
    layout.rightOpen = true;
  }

  /** 改动清单的一行 —— 快照（`RunFile`）和工具记录（`turnFiles`）共用这个形状。 */
  interface TurnFileRow {
    /// 相对工作目录的路径（越界的保留原样，只显示、点了不打开）
    path: string;
    add: number;
    del: number;
    /// `A` 新增 / `M` 修改 / `D` 删除 —— 只有快照给得出来
    status?: string;
    /// 二进制文件（行数没意义，别显示 +0 −0）
    binary?: boolean;
  }

  /**
   * **降级**口径：从工具记录里汇总这一轮改过的文件。
   *
   * 只在「这一轮没快照」时用（没装 git）—— 那时只看得见后端标了 `kind === 'file'` 的
   * （`edit_file` / `write_file`，见 `assistant/mod.rs:804`）。`run_command` 重定向、
   * 脚手架生成、MCP 下载一律看不到，这是快照缺位时的已知损失。
   * 失败的不算（`is_error === true`），还在跑的算（`null`，diff 还没出来 ⇒ 0/0）。
   */
  function turnFiles(turn: ChatTurn): TurnFileRow[] {
    const by = new Map<string, TurnFileRow>();
    for (const line of turn.lines) {
      const tc = line.toolCall;
      if (!tc || tc.kind !== 'file' || tc.is_error === true) continue;
      const raw = (tc.hint ?? '').trim();
      if (!raw) continue;
      const path = relFromWorkdir(raw, workdir) ?? raw;
      const d = toolDiff(tc);
      const st = d ? diffStats(d) : { add: 0, del: 0 };
      const cur = by.get(path);
      if (cur) {
        cur.add += st.add;
        cur.del += st.del;
      } else {
        by.set(path, { path, add: st.add, del: st.del });
      }
    }
    return [...by.values()];
  }

  // ── 本轮改动清单（2026-10-22 用户：「每轮 agent 回复后把此轮修改的文件产物列出来」）──
  // 数据源优先走**工作区快照**（`/api/runs/{id}/files`）：基准是「这一轮开始前」的 tree，
  // 所以 `run_command` 重定向、脚手架生成、MCP 工具下载、模型自己落盘的文件全都算得上，
  // 行数也是净变化。没快照（没装 git）才退回 `turnFiles()`。
  //
  // 值 `null` = 快照答过「这一轮没改文件」；键不存在 = 还没答（或请求失败）⇒ 降级。
  let snapFiles = $state<Record<string, TurnFileRow[] | null>>({});
  // 非响应式 Set：只防重复请求（用 `$state` 的话写它会触发这个 effect 自己重跑）
  const askedFiles = new Set<string>();

  $effect(() => {
    const conn = activeConnection.name;
    if (!conn) return;
    for (const t of list) {
      const id = t.run.id;
      // 还在跑的不问：快照算的是「开始前 vs 现在」，跑一半的清单一直在变，等落定再问
      if (!id || t.run.status === 'running' || askedFiles.has(id)) continue;
      askedFiles.add(id);
      api
        .runFiles(conn, id)
        .then((r) => {
          // `reason` 非空 ⇒ 这一轮没快照 ⇒ 不写键，模板会降级到 `turnFiles()`
          if (r.reason === null) snapFiles[id] = r.files;
        })
        .catch(() => {
          // 请求挂了别把「没清单」钉死：放掉标记，列表下次变化时再试
          askedFiles.delete(id);
        });
    }
  });

  /** 这一轮最终用哪份清单。 */
  function filesOf(turn: ChatTurn): TurnFileRow[] {
    const id = turn.run.id;
    if (id && id in snapFiles) return snapFiles[id] ?? [];
    return turnFiles(turn);
  }

  // ── 撤回这一轮（2026-10-23 用户：「先要给用户提示，哪些修改会撤回，给用户 diff 看，
  //    类似 git，用户确认后撤回会话同时撤回修改」）──
  //
  // 入口只给**内置助手**跑完的轮次，而且**必须有快照** —— `snapFiles` 这个键只在
  // `/api/runs/{id}/files` 答「有快照」时才写（`reason === null`），拿它当判据
  // 就不会摆出一个「点了也退不回去」的按钮（没装 git 的机器上常见）。
  // 外部 CLI 轮不参与：它的文件改动没有按轮记账，退不干净。
  // 这条会话还有一轮在跑时也不给 —— 撤回会把它连人带记录一起截掉，后端也是 409，
  // 与其让人点了看报错，不如先不摆。
  function canRewind(turn: ChatTurn): boolean {
    const id = turn.run.id;
    if (!id || chat.runningRunId) return false;
    return turn.run.status !== 'running' && id in snapFiles;
  }

  /// 这一轮有没有**算得出 detail** 的快照（`snapFiles[id]` 非 null）。
  /// 「审阅」要有它才能拿到 diff —— 降级清单（`turnFiles`）只有行数，没有 diff 原文。
  function hasSnapshot(turn: ChatTurn): boolean {
    const id = turn.run.id;
    return !!id && id in snapFiles && snapFiles[id] !== null;
  }

  /// 「审阅」：打开代码变更 tab 并预选「最后一轮」，直接看这一轮的快照 diff。
  /// 连接和目录本来就是右栏的当前作用域，不再另开一套「本轮变更」面板。
  function openReview(turn: ChatTurn) {
    const conn = activeConnection.name ?? '';
    const run = turn.run.id;
    if (!conn || !run) return;
    openTab({
      id: 'diff',
      kind: 'diff',
      label: '代码变更',
      payload: JSON.stringify({ scope: 'last', run })
    });
    layout.rightOpen = true;
  }

  /** 审阅卡片里点某**一个文件** ⇒ 还是「代码变更」tab，但预选这一轮对它的改动。
      之前走 `openFileByPath` 直接开成文件预览：清单上写的是 `+38 −3` 这类变更统计，
      点下去却是当前全文，口径对不上（2026-11-14 用户）。「审阅」按钮和文件行本来就是
      同一份数据的两种粒度，不该通向两个地方。
      ⚠️ 没快照（没装 git / 外部 CLI 轮）或二进制：diff tab 里没有这份内容 ⇒ 退回文件预览；
      已删除的文件反而**能**看 —— 快照里就是它整份被删的 diff。 */
  function openReviewFile(turn: ChatTurn, f: TurnFileRow) {
    if (!hasSnapshot(turn) || f.binary) {
      if (f.status !== 'D') openFileByPath(f.path);
      return;
    }
    const run = turn.run.id;
    if (!activeConnection.name || !run) return;
    openTab({
      id: 'diff',
      kind: 'diff',
      label: '代码变更',
      payload: JSON.stringify({ scope: 'last', run, file: f.path })
    });
    layout.rightOpen = true;
  }

  /// 要撤回的那一轮（`null` = 没开弹窗）。确认框自己发 preview，这里只递 run id；
  /// 整**轮**留着（不是只留 id）是因为撤完要把这一轮的提问放回输入框。
  let rewindTurn = $state<ChatTurn | null>(null);

  /// 真撤完了 ⇒ 重拉这条会话。整条会话被撤空（撤的是第一轮）⇒ 那条会话已经不存在了，
  /// 回到新会话态，别停在一个查不到的 id 上（同 `deleteThread` 的收尾口径）。
  /// 两条路最后都把这一轮的提问放回输入框（2026-11-05 用户：「撤回后回填，方便重新修改」）
  /// —— ⚠️ 必须**排在** `newThread` / `openThread` 之后，那两个都要清草稿。
  async function onRewindDone(files: number, turns: number) {
    const turn = rewindTurn;
    rewindTurn = null;
    toast('ok', `已撤回：${files} 个文件退回原样，${turns} 轮对话已删除`);
    // 快照缓存是按 run 记的，被撤掉的那些轮**再也查不到**了。不清的话旧键还在 ⇒
    // 重拉回来的会话里若撞上同 id 的记录（撤回占位行沿用原 id），「撤回」钮会挂在
    // 一条根本不存在的轮次上。
    snapFiles = {};
    askedFiles.clear();
    const tid = chat.selectedId;
    await loadThreads();
    if (!tid) {
      if (turn) backfillTurn(turn);
      return;
    }
    if (!threads.items.some((t) => t.id === tid)) {
      newThread(workdir);
      if (turn) backfillTurn(turn);
      return;
    }
    await openThread(tid);
    if (turn) backfillTurn(turn);
  }

  // diff 数量点击 ⇒ 就地展开（图#4 的样式，不是另开 tab）。key = `tc.id`（rig 调用 id，唯一）。
  let diffOpen = $state<Record<string, boolean>>({});
  function toggleDiff(key: string) {
    diffOpen[key] = !diffOpen[key];
  }
  // 工具行出错 ⇒ 点这一行就地展开错误原文（收进工具行，不再单独铺一条大错误）。
  let errOpen = $state<Record<string, boolean>>({});
  function toggleErr(key: string) {
    errOpen[key] = !errOpen[key];
  }
  // 工具行可点 ⇒ 就地展开**完整参数**（run_command 的整条命令…）。hint 截 60 字看不清，
  // 2026-10-21 用户：「这些工具我想看看它实际的执行命令但目前点击无法展开」。
  let argsOpen = $state<Record<string, boolean>>({});
  // 图读不到（会话调试目录过了 7 天被清 / 文件被挪走）⇒ 这一块直接不画，别留一个破图占位。
  // 折叠态的「图片」签、展开态的缩略图都只是**入口**：点了统一去右栏工作区（openToolFile），
  // 不再在对话流里盖一层全屏放大 —— 看文件只有一个地方（2026-11-14）。
  let imgBroken = $state<Record<string, boolean>>({});
  /** 这一步的产物是视频还是图：视频不能塞 `<img>`，折叠签 / 展开态都按 mime 分流。 */
  function mediaIsVideo(tc: import('$lib/api/types').ToolCallRecord | undefined): boolean {
    return !!tc?.image?.mime?.startsWith('video/');
  }
  // 图的文件名复用 `$lib/fsPath::pathName`（已在上面导入）：绝对路径只留末段，
  // 完整路径仍在 tooltip 里，不另写一份切字符串的。
  /** 这个工具有没有能展开的完整参数。 */
  function hasArgs(tc: import('$lib/api/types').ToolCallRecord | undefined): boolean {
    return !!tc?.args && Object.keys(tc.args).length > 0;
  }
  /** 把参数 pretty-print 成多行（命令原文保留换行）。 */
  function argsText(tc: import('$lib/api/types').ToolCallRecord): string {
    const a = tc.args ?? {};
    // run_command 这类单命令工具：直接把命令原文摊出来最直观（不裹一层 {"command": …}）。
    const cmd = typeof a.command === 'string' ? a.command : typeof a.cmd === 'string' ? a.cmd : null;
    if (cmd && Object.keys(a).every((k) => ['command', 'cmd', 'workdir', 'timeout'].includes(k))) {
      const extra = Object.entries(a)
        .filter(([k]) => !['command', 'cmd'].includes(k))
        .map(([k, v]) => `${k}: ${typeof v === 'string' ? v : JSON.stringify(v)}`)
        .join('  ');
      return extra ? `${cmd}\n\n${extra}` : cmd;
    }
    try {
      return JSON.stringify(a, null, 2);
    } catch {
      return String(a);
    }
  }

  /** 思考折叠块是不是「还在想」：这一轮跑着 + 这块是**最后一条输出**（后面再来东西 = 想完了）。
      执行中容器里平铺的就是全部行，所以「行是最后一条」= 正在流的那段思考。 */
  function thinkRunning(turn: import('$lib/stores/chat.svelte').ChatTurn, li: number): boolean {
    return turn.run.status === 'running' && li === turn.lines.length - 1;
  }

  type ChatLine = import('$lib/stores/chat.svelte').ChatTurn['lines'][number];

  /** 这一轮是不是「外部 CLI 在真终端里跑」——`runner::spawn_run_pty` 标 `terminal: true`。 */
  function isTerminalRun(turn: ChatTurn): boolean {
    return !!turn.run.terminal;
  }

  /** 自动化轮（无人值守 / 定时任务 / 群派活 / @提及）：不是人开口的那一轮。
   *  后端 `manual.run` = 人在工作台发的一条；其余 event_type 都是自动触发
   *  （2026-11-26 用户：「无人值守的轮和其他轮要有明显样式区分」）。 */
  function isAutoTurn(turn: ChatTurn): boolean {
    const ev = turn.run.event_type;
    return !!ev && ev !== 'manual.run';
  }

  /** 自动发起的类别短名（气泡顶部那枚标签）。 */
  function autoKind(turn: ChatTurn): string {
    const ev = turn.run.event_type ?? '';
    if (ev.startsWith('schedule')) return '定时任务';
    if (ev.startsWith('unattended') || ev.startsWith('task.') || ev.startsWith('doc.'))
      return '无人值守';
    if (ev.startsWith('im.')) return '群机器人';
    return '自动执行';
  }

  /** 气泡正文：触发这件事的那句摘要。没有摘要时退回 actor_name。 */
  function autoSummary(turn: ChatTurn): string {
    const what = (turn.run.trigger_summary ?? '').trim();
    if (what) return what;
    const who = (turn.run.trigger_actor ?? '').trim();
    return who && who !== '无人值守' ? who : autoKind(turn);
  }

  /** runner 给「终端还活着」推的那条占位提示 —— 现在有真终端嵌在下面，这行就别铺出来了。 */
  const TERM_HINT = '内嵌终端里跑';
  function isTermHintLine(line: ChatLine): boolean {
    return line.kind === 'raw' && (line.text ?? '').includes(TERM_HINT);
  }

  /** 压缩 / 重试是**阶段边界或瞬时状态**，不是过程行：它们不进「N 个工具 · M 段思考」
   *  那条折叠条，也不能被跑完后的整段折叠藏起来。行的识别只有下面这一处。
   *  `retrying` 跟 `compacting` 同属瞬时信号（只活 SSE、不落盘），走同一套横栏机制。 */
  function isStageLine(line: ChatLine): boolean {
    return (
      line.kind === 'compact' || line.kind === 'compacting' || line.kind === 'retrying'
    );
  }

  /** 过程行：思考 / 工具调用 / 思考原文（流被切断时的 reasoning 兜底）。 */
  function isProcLine(line: ChatLine): boolean {
    return line.kind === 'think' || line.kind === 'tool' || isReasoningRaw(line);
  }

  /** `ask_user` 那一行：它在时间线上**长得像**工具行（图标 + 中文名 + 可展开参数），
      但它不是「干活」，是**跟用户说话** —— 所以不许当过程段的分界点。 */
  function isAskLine(line: ChatLine): boolean {
    return line.kind === 'tool' && toolNameOf(line.toolCall, line.text) === 'ask_user';
  }

  /** 内置助手把思考译成一行 `{"type":"reasoning",…}`；流被切断/落盘成原文时，前端兜底把它也归进过程段，别铺成 ai-raw。 */
  function isReasoningRaw(line: ChatLine): boolean {
    return line.kind === 'raw' && /^\s*\{\s*"type"\s*:\s*"reasoning"/.test(line.text ?? '');
  }
  /** 从 `{"type":"reasoning","text":…}` 那行原文里抠出思考正文（抠不出来就给原文）。 */
  function reasoningText(line: ChatLine): string {
    try {
      const v = JSON.parse(line.text ?? '');
      return typeof v?.text === 'string' ? v.text : (line.text ?? '');
    } catch {
      return line.text ?? '';
    }
  }

  /** 这一轮到底有没有**给用户看的东西**：一条既不是过程（思考/工具）、也不是错误、
   *  并且非空的行 —— 内置助手的正文（`text`）和外部 CLI 原样吐出来的行（`raw`）都算。
   *  只有思考 / 工具行的轮次 = 模型没答（2026-11-03 用户报的「聊着聊着突然中断」：
   *  末轮全是思考、零条正文，后端却按「正常结束」落了库）。 */
  function hasAnswer(turn: ChatTurn): boolean {
    return turn.lines.some((l) => !isProcLine(l) && l.kind !== 'err' && (l.text ?? '').trim() !== '');
  }

  /** 「跑完了一句正文都没有」：这一轮的思考 / 工具不能当着回答铺出来，得直说没给出回答。
   *  `idle` = 交互式 CLI 停在输入框（进程还活着，后面还会出东西）⇒ 还不算跑完。 */
  function deadEnd(turn: ChatTurn): boolean {
    // 失败轮已经有上面那条 `turn-fail` 红条（用后端翻好的 detail）说了原因，这里再摆一条
    // 用 err 行文本的等同红条就是同一个错显示两遍（2026-11-16 用户：限流后两行一模一样的
    // 红条）。`deadEnd` 只管「跑完了但没正文」且**没被失败红条覆盖**的那些轮。
    // `stopped` 也不算：手动停止 / 单轮超时是**用户主动收尾**，另有中性提示那条，
    // 不该被说成「这轮没给出回答」还标红（2026-11-23 用户报）。
    return (
      turn.run.status !== 'running' &&
      turn.run.status !== 'idle' &&
      turn.run.status !== 'stopped' &&
      // 中断轮另有中性横幅 + 重发入口，别再补一条「这轮没给出回答」。
      turn.run.status !== 'interrupted' &&
      // 只有上方那条失败红条**确实显示了**（`status==='failed'` 且有 detail）才让开；
      // failed 但 detail 为空时上方不显示，这里还得兜底说一句，不能两处都不吭声。
      !(turn.run.status === 'failed' && !isTerminalRun(turn) && failText(turn)) &&
      !hasAnswer(turn)
    );
  }

  // ── 边界把一轮切成几段 ─────────────────────────────────────────────
  // 用户在执行中说的话，不是贴在提问气泡下面的注脚：它发生在那一刻，
  // 时间线上就该在那一刻 —— 右边一条独立气泡，agent 接着干的活排在它下面。
  // 落点优先级：本进程发送时记的行数（最准）> 历史记录里按工具调用时间近似。
  type TurnSteer = NonNullable<ChatTurn['run']['steers']>[number];
  type TurnStage = {
    running: boolean;
    summary: string;
    html?: string;
    retry?: boolean;
    note?: string;
  };
  type TurnPiece = {
    key: string;
    start: number;
    end: number;
    steer?: TurnSteer;
    stage?: TurnStage;
  };

  /** 历史会话没有「发送时行数」：用前后工具调用的 `at` 夹出落点。 */
  function steerAnchorFromHistory(turn: ChatTurn, st: TurnSteer): number {
    const t = atMs(st.at);
    let lastTool = -1;
    let firstAfter = -1;
    turn.lines.forEach((l, i) => {
      const raw = l.toolCall?.at;
      if (!raw) return;
      const a = atMs(raw);
      if (Number.isNaN(a) || Number.isNaN(t)) return;
      if (a <= t) lastTool = i;
      else if (firstAfter < 0) firstAfter = i;
    });
    if (lastTool >= 0) return lastTool + 1;
    if (firstAfter >= 0) return firstAfter;
    // 没有工具可对：落在最终正文之前（过程之后）—— 至少不再堆在提问下面。
    let procEnd = -1;
    turn.lines.forEach((l, i) => {
      if (isProcLine(l) && !isAskLine(l)) procEnd = i;
    });
    return procEnd + 1;
  }

  /**
   * 把一轮排成「行段 / 插话气泡 / 压缩横栏」交替的序列。
   *
   * 插话与压缩都是**发生在某一刻的边界**，不是过程行：它们必须待在过程容器之外，
   * 否则一轮跑完默认折叠时，阶段标记会跟着过程一起被藏起来。压缩之后的执行流
   * 是新的一段，照常接着往下跑（2026-11-15 用户：压缩该是一条横栏，不是回复流里的一段）。
   */
  function turnPieces(turn: ChatTurn): TurnPiece[] {
    const total = turn.lines.length;
    const live = turn.run.status === 'running' || turn.run.status === 'idle';

    // 插话落点：本进程里发过的按文本 + 顺序对上（轮询会换掉对象，但文本不会变），
    // 历史会话退回按工具时间近似。
    const steers = turn.run.steers ?? [];
    const notes = steerAnchorNotes(turn.run.id);
    const used = new Set<number>();
    const anchors = steers.map((st) => {
      const i = notes.findIndex((n, ni) => !used.has(ni) && n.text === st.text);
      if (i >= 0) {
        used.add(i);
        return notes[i].anchor;
      }
      return steerAnchorFromHistory(turn, st);
    });

    // 压缩 / 重试行本身不进任何行段（由横栏代表）。`compacting` / `retrying` 只是实时信号：
    // 这一轮还在跑、且它是最后一个阶段行时才画 loading；压完那条 `compact` 出现、重试成功
    // 模型接着吐字、或这一轮收尾，loading 自然消失 —— 不会留下永远转圈的僵尸条。
    const skipped = new Set<number>();
    turn.lines.forEach((l, i) => {
      if (isStageLine(l)) skipped.add(i);
    });
    const stages = new Map<number, TurnStage>();
    skipped.forEach((i) => {
      if (turn.lines[i].kind === 'compact') {
        stages.set(i, {
          running: false,
          summary: turn.lines[i].text ?? '',
          html: turn.lines[i].html ?? ''
        });
      }
    });
    if (live) {
      const last = [...skipped].sort((a, b) => b - a)[0];
      if (last != null) {
        const k = turn.lines[last].kind;
        if (k === 'compacting') {
          stages.set(last, { running: true, summary: '' });
        } else if (
          k === 'retrying' &&
          // 「重试中」只活这一拍：重试成功后模型接着吐的正文 / 工具 / 思考都不是 stage 行，
          // 那时它虽然仍是最后一个 stage，却已不是整轮最后一行 —— 必须据此收起 loading。
          // 否则会挂着一条永远转圈的「重试中」（2026-11-16 用户要的正是「重试完就消失」）。
          last === turn.lines.length - 1
        ) {
          // 文案就是后端 note（原因 + 第几次 + 等几秒），不额外加解释文字。
          stages.set(last, {
            running: true,
            summary: '',
            retry: true,
            note: turn.lines[last].text ?? ''
          });
        }
      }
    }

    type Mark = { at: number; steer?: TurnSteer; stage?: TurnStage };
    const events: Mark[] = [];
    steers.forEach((st, i) => events.push({ at: anchors[i] ?? total, steer: st }));
    stages.forEach((stage, at) => events.push({ at, stage }));
    events.sort((a, b) => a.at - b.at);

    const out: TurnPiece[] = [];
    // 段内撞到压缩行就切断：横栏不占行段，段与段各自算过程/正文分界。
    const emit = (from: number, to: number) => {
      let s = from;
      for (let i = from; i < to; i++) {
        if (!skipped.has(i)) continue;
        if (i > s) out.push({ key: `s${s}`, start: s, end: i });
        s = i + 1;
      }
      if (to > s) out.push({ key: `s${s}`, start: s, end: to });
    };
    let cursor = 0;
    events.forEach((m, i) => {
      const at = Math.max(cursor, Math.min(m.at, total));
      emit(cursor, at);
      if (m.stage) out.push({ key: `c${at}:${i}`, start: at, end: at, stage: m.stage });
      if (m.steer) out.push({ key: `u${at}:${i}`, start: at, end: at, steer: m.steer });
      // 横栏占掉那一行；插话不对应任何输出行，光标停原处。
      cursor = m.stage ? at + 1 : at;
    });
    emit(cursor, total);
    return out;
  }

  /** 一段里的过程/正文分界：`procEnd` = 这段里最后一条算判断点的思考/工具的下标。
   *  `folded` = **这一轮跑完了**才收 —— 以前「正文一出现就收」会在跑到一半时把整段
   *  过程「唰」地折成一条（2026-11-03 用户报）；判不出哪句是最终正文就别判，整轮
   *  结束是界面唯一确定的那一拍。判断点不含 `ask_user`（问话不是干活，2026-11-05）。
   *  `idle` = 交互式 CLI 停在输入框、进程还活着 ⇒ 还没完，继续平铺。 */
  function segSplit(turn: ChatTurn, start: number, end: number): { procEnd: number; folded: boolean } {
    let procEnd = -1;
    for (let i = start; i < end; i++) {
      const l = turn.lines[i];
      if (isProcLine(l) && !isAskLine(l)) procEnd = i;
    }
    if (procEnd < start) return { procEnd, folded: false };
    return { procEnd, folded: turn.run.status !== 'running' && turn.run.status !== 'idle' };
  }
  function segKey(turn: ChatTurn, start: number): string {
    return `${turn.run.id || 't'}:s${start}`;
  }
  function segOpenNow(turn: ChatTurn, start: number): boolean {
    return procOpen[segKey(turn, start)] ?? false;
  }
  function segLabelOf(turn: ChatTurn, start: number, procEnd: number): string {
    // token 一律传 0：这一行的用量统一由回复底部那一行（`.ai-meta`）报（整轮真数）。
    // 一个 tick 里可能插了好几条消息（段），每段都写整轮总数只会让人以为每段各花了这么多。
    return procLabel(
      turn.lines.slice(start, procEnd + 1).map((l) => ({ kind: isReasoningRaw(l) ? 'think' : l.kind })),
      0
    );
  }

  /** 工具行的「同名相邻合并」——按段单独算，免得一条折叠组跨过插话气泡。 */
  function toolGroupsIn(turn: ChatTurn, start: number, end: number): Map<number, ToolGroup> {
    const out = new Map<number, ToolGroup>();
    for (let i = start; i < end; ) {
      if (!groupableTool(turn.lines[i])) {
        i++;
        continue;
      }
      const name = toolNameOf(turn.lines[i].toolCall, turn.lines[i].text);
      let j = i + 1;
      while (
        j < end &&
        groupableTool(turn.lines[j]) &&
        toolNameOf(turn.lines[j].toolCall, turn.lines[j].text) === name
      ) j++;
      // 只有 1 条不折（折了还得点开才看得见 hint，反而添堵）
      if (j - i >= 2) {
        for (let k = i; k < j; k++) out.set(k, { head: i, count: j - i, isHead: k === i });
      }
      i = j;
    }
    return out;
  }

  // 过程折叠条开合（一段一个 key）：自动折起来后，用户手动点开/收起就听用户的。
  let procOpen = $state<Record<string, boolean>>({});

  // 回复底部的诊断元数据（agent / 模型 / token / 时间）默认收起，点「详情」才展开。
  // （2026-11-26 用户：「不需要一直展示，仅在需要看时展示」）按 run id 记开合。
  let metaOpen = $state<Record<string, boolean>>({});

  /// 这一轮的真实用量（模型商报的，不是估算）。外部 CLI / 老记录没有 ⇒ `null`，不画这一行。
  type TurnUsage = { inp: number; out: number; cached: number; peak: number };
  function turnUsage(turn: ChatTurn): TurnUsage | null {
    const r = turn.run;
    const inp = r.input_tokens ?? 0;
    const out = r.output_tokens ?? 0;
    if (inp <= 0 && out <= 0) return null;
    return { inp, out, cached: r.cached_input_tokens ?? 0, peak: r.peak_input_tokens ?? 0 };
  }
  /// 精确值（千位分隔）：界面上是 `3919k`，hover 才给全数 —— 图标只是标签，数字才是主角。
  function usageExact(v: number): string {
    return v.toLocaleString('zh-CN');
  }
  /// hover 的精确值：累计输入是账单，最后一次请求才是「上下文有多满」，两者别混。
  function usageTitle(u: TurnUsage): string {
    const n = (v: number) => v.toLocaleString('zh-CN');
    const parts = [`输入 ${n(u.inp)}（本轮累计）`, `输出 ${n(u.out)}（含思考）`];
    if (u.cached > 0) parts.push(`其中缓存命中 ${n(u.cached)}`);
    if (u.peak > 0) parts.push(`最后一次请求 ${n(u.peak)}（上下文占用）`);
    return parts.join(' · ');
  }

  // 「这一轮还在跑」收敛成**一个布尔**再喂给下面两个定时器。
  // ⚠️ 别在 `$effect` 里直接读 `list.some(...)`：流式输出时 `list` 每一帧都换 ⇒ effect
  //    每帧 teardown + 重建，`setInterval` 永远走不到 3s / 1s，秒表停在最后一帧、
  //    独白一句都不换（2026-11-01 实测）。布尔没翻面，effect 就不重跑。
  const liveRun = $derived(list.some((t) => t.run.status === 'running' && !isTerminalRun(t)));

  // 执行中的秒表：只在**真有 running 的轮**时才起 interval（不跑的时候零开销）。
  // 只服务过程容器标题上那个「正在执行中 · Ns」。
  let clock = $state(Date.now());
  $effect(() => {
    if (!liveRun) return;
    const id = setInterval(() => (clock = Date.now()), 1000);
    return () => clearInterval(id);
  });
  function elapsedSec(turn: ChatTurn): number {
    const t0 = new Date(turn.run.at).getTime();
    if (Number.isNaN(t0)) return 0;
    return Math.max(0, Math.floor((clock - t0) / 1000));
  }

  /**
   * 执行中贴在回复下面的一句俏皮独白（2026-11-01 用户：「回复时下面有一些定时随机变化的状态」）。
   * `{a}` = 这一轮是谁在干活（内置 ⇒ 产品名「Projecty」；外部 CLI ⇒ 它的命令名），别把外部
   * 命令的活计说成Projecty的。
   *
   * ⚠️ 句尾**不带**省略号 —— 那三个点是 `.ai-tail-dots` 自己动效出来的（用户：「后面三个点
   *    需要有动画」）。句首的 `icon` 每句不同，跟这句话的意思对上。
   *
   * ⚠️ 这句只是「还没有正文时」的占位（2026-11-22 用户明确：不该一直显示，有正文就撤）。
   *    正文一出现它还赖在下面，既跟正在生长的文字抢位置，换句时又被贴底滚动带着上下跳。
   */
  const TAIL_LINES: {
    text: string;
    icon: 'think' | 'chat' | 'activity' | 'edit' | 'search' | 'zap' | 'eye' | 'clock';
  }[] = [
    { text: '{a}正在飞速思考中', icon: 'think' },
    { text: '别急，正在把这句话说明白', icon: 'chat' },
    { text: '线索正在往一块儿串', icon: 'activity' },
    { text: '这一段我想写得体面一点', icon: 'edit' },
    { text: '{a}在翻资料，马上回来', icon: 'search' },
    { text: '打字速度已经开到最大了', icon: 'zap' },
    { text: '{a}盯着屏幕发呆（其实是在想）', icon: 'eye' },
    { text: '快好了，再等我两秒', icon: 'clock' }
  ];

  /** 这一轮有没有**可见正文**：工具 / 思考 / 阶段行都不算，空白片段也算没有。 */
  function turnHasReply(turn: ChatTurn): boolean {
    return turn.lines.some((l) => l.kind === 'text' && !!(l.text ?? '').trim());
  }

  /// 当前视图里是否有「还在跑、但还没吐出正文」的轮 —— 给定时器用，必须是布尔：
  /// 流式时 `list` 每帧都换，直接把 turn 对象当依赖会让 7s 定时器每帧重建，一句也换不成。
  const tailNeeded = $derived(
    list.some((t) => t.run.status === 'running' && !isTerminalRun(t) && !turnHasReply(t))
  );
  // 7s 换一句（3s 时用户报「变化太快」，字还没读完就走了）。`tailPrev` 是**普通变量**：
  // 它只在定时器回调里读，不能让这句换文案变成 effect 的依赖（否则每换一句就重建一次
  // 定时器，节奏就乱了）。
  let tailIdx = $state(0);
  let tailPrev = 0;
  $effect(() => {
    if (!tailNeeded) return;
    const id = setInterval(() => {
      let n = Math.floor(Math.random() * TAIL_LINES.length);
      if (n === tailPrev) n = (n + 1) % TAIL_LINES.length;
      tailPrev = n;
      tailIdx = n;
    }, 7000);
    return () => clearInterval(id);
  });
  function tailLine(turn: ChatTurn): string {
    // ACP 轮虽然底层是外部 CLI，但表现跟内置助手一样（消息列表 + 用户气泡），
    // 状态独白的主语也该是「Projecty」，不该把 CLI 的可执行文件名 / 绝对路径念出来
    // （2026-11-20 用户截图：`/Users/.../opencode正在飞速思考中 ...`）。
    // 认不出外部 CLI 时同样说「Projecty」—— 这句只是「还在干活」的提示，不值得留占位符。
    const actor =
      !turn.run.acp && !turn.run.builtin && turn.run.program ? turn.run.program : 'Projecty';
    return TAIL_LINES[tailIdx].text.replace('{a}', actor);
  }

  // 限高块里的「护栏 + 跟着最新内容滚」不再各块自己抄：整份在 `$lib/streamBody`，
  // 挂上动作就自动带 `.stream-body`（护栏定义仍只在 `desktop.css` 一份）。

  // 过程行的开合**只有用户这一只手**（2026-11-04 用户：默认一行展示，点了才展开，不再自动折叠）：
  // 思考不在「想完那一拍」自己收，工具参数也不在「结果回来那一拍」自己收 —— 它们从一开始就是收起的，
  // 展开是点出来的。这两张表因此只记用户主动开合过的行，没有别的写入者。
  // 整段过程折成一条仍然只落在「这一轮跑完」那一拍（见 `segSplit`）。
  let thinkOpen = $state<Record<string, boolean>>({});
  function thinkKey(turn: import('$lib/stores/chat.svelte').ChatTurn, li: number): string {
    return `${turn.run.id || 't'}:${li}`;
  }

  // ── 连续同名工具调用折成一行 ×N（2026-11-08 用户） ──
  // agent 连着查 7 条任务详情、连跑 5 条命令时，时间线上刷一屏同名行毫无信息量。
  // 判据是**工具名**、不是整行文本：hint 各不相同（PJ-8 / PJ-25 / …）恰恰是常态。
  // 只折「连着 + 同名 + 都已结束 + 没出错」的行：进行中要看得见状态，出错行不能被折掉，
  // 子代理和文件行各自带右栏入口也不折。展开后每条仍是完整的过程行（参数/结果/diff 都在）。
  type ToolGroup = { head: number; count: number; isHead: boolean };
  function groupableTool(line: ChatLine): boolean {
    if (line.kind !== 'tool') return false;
    const tc = line.toolCall;
    // 回显态没有结构化记录（findCall 没对上）：按「已结束、没报错」处理。
    if (tc && (tc.is_error == null || tc.is_error === true || tc.kind === 'file')) return false;
    const name = toolNameOf(tc, line.text);
    return !!name && name !== 'search_agent';
  }
  let groupOpen = $state<Record<string, boolean>>({});
  function groupKey(turn: ChatTurn, head: number): string {
    return `${turn.run.id || 't'}:g${head}`;
  }
  /** ×N 悬停时列出被折起来的各条 hint，不逼人为了看参数逐条展开。 */
  function groupHints(turn: ChatTurn, head: number, count: number): string {
    return turn.lines
      .slice(head, head + count)
      .map((l) => l.toolCall?.hint || toolHintFromLine(l.text))
      .filter(Boolean)
      .join(' · ');
  }

  // ── 自动滚动：只有一条规则 ──
  // **贴底就继续贴底**；用户往上翻看历史时一次都不碰滚动条。
  //
  // 判据（程序滚动 / 内容变长 / 视口变化 / 用户意图）全部在 `$lib/stick` 那一份里，
  // 这里只做两件事：把滚动区交给它、把每一轮 `.turn` 登记成「会长高的内容」。
  // ⚠️ 观察 `.turn`（每轮一个）而不是每一行 —— 行级观察会让流式输出每一帧都进回调。
  const observedTurns = new Set<Element>();

  $effect(() => {
    void list;
    const el = scroller;
    if (!el) return;
    if (!stick) stick = createStick(el, { threshold: 40 });
    // 增量对齐：只 observe 新出现的轮次，摘掉已经不在 DOM 里的（切会话 / 删轮）。
    const now = new Set<Element>(el.querySelectorAll('.turn'));
    for (const n of now) {
      if (observedTurns.has(n)) continue;
      stick.observe(n);
      observedTurns.add(n);
    }
    for (const n of observedTurns) {
      if (now.has(n)) continue;
      stick.unobserve(n);
      observedTurns.delete(n);
    }
  });
  // ── 当前轮锚定：上一轮刚好退出视口，这一轮占满剩下的空间 ──
  // 纯 CSS（规则见下面 `.turn.turn-anchor`）：给最后一轮一个 min-height，
  // stick 照旧贴底，滚动量就正好把上一轮卷出视口、给提问气泡留出上沿呼吸。
  // 不测量、不建第二个 ResizeObserver、不写 scrollTop —— 滚动只有 stick 那一次。
  //
  // ⚠️ 只认「这一轮收尾没有」这一个**稳定**信号（`runSettled` 读 status 终态）。
  //    别用 `runningRunId` / `chat.loading` / `list.length`：`reloadRun` 和 SSE 每帧都会
  //    重置它们，class 跟着反复摘挂 ⇒ 200ms 过渡被打断，当前轮一会儿靠上一会儿贴底
  //    （2026-11-15 用户报，历史会话工具行多时尤其明显）。
  //    只在这一轮还活着时锚定：定时任务没有输入框，不参与。
  const anchoring = $derived(
    !isScheduleThread && !!chat.selectedId && !!chat.detail && !runSettled
  );
  // 过渡要有起点：detail 到位那一拍先落地基础态，下一帧才挂锚定 class。
  // effect 只在 `anchoring` 翻面（开始 / 收尾）时跑，流式期间一次都不重跑。
  let anchorOn = $state(false);
  $effect(() => {
    if (!anchoring) {
      anchorOn = false;
      return;
    }
    const t = requestAnimationFrame(() => (anchorOn = true));
    return () => cancelAnimationFrame(t);
  });

  onDestroy(() => {
    stick?.destroy();
    stick = null;
    observedTurns.clear();
  });

  // ── 复制 / 悬停操作条（2026-10-24 用户：「用户的问题和 agent 回复都要支持复制，
  //    使用 icon，同时 hover 上去显示时间」）──
  const copied = createCopyFeedback();
  onDestroy(() => copied.dispose());
  function copyKeyOf(turn: ChatTurn, kind: 'user' | 'ai'): string {
    return `${turn.run.id || ''}:${kind}`;
  }
  /** 这条 AI 回复可复制的正文：最终正文优先；没有最终正文（纯工具轮）退回全部正文。 */
  function replyText(turn: ChatTurn): string {
    return replyTextOf(turn.lines, isProcLine, turn.run.status === 'running');
  }
  /** 悬停操作条上的完整时间（带日期，历史轮次也认得出是哪天）。 */
  function fmtFull(iso: string): string {
    const t = atMs(iso);
    return t ? fullClockMs(t) : '';
  }
</script>

<!-- 单条过程行（think 或 tool）：抽成 snippet 供折叠体复用。逻辑与原平铺一致，
     只是去掉了「命令 ▸」标签 —— 完整参数仍在折叠层里可点展开。 -->
{#snippet processLine(line: ChatLine, li: number, turn: import('$lib/stores/chat.svelte').ChatTurn, runCount: number)}
  {#if line.kind === 'text' && line.text.trim()}
    <!-- 只有后端渲染好的 html 才走 {@html}；markdown 防抖窗口里 html 还没到就按纯文本垫着。
         ⚠️ 不能拿原文兜底 {@html}：markdown 里嵌的 <button>/<img> 会被当成真 DOM 渲染出来
         （2026-10-24 用户报「思考/正文里的代码片段冒出按钮」）。
         ⚠️ 纯空白行（模型在工具调用之间吐的 "\n\n" 片段，2026-11-16 用户报「回复流里的
            空段落」）整行不渲染 —— 不是排版留白，是流式事件切碎的边角料。
         ⚠️ 生长中的正文**不再整行降级成纯文本**（2026-11-22 用户报「全程字符串、跑完才
            格式化」后修正）：真正会抖的只有尾块 —— 半截 markdown 每帧重渲染成 html，
            块结构乱跳（`## `→`<h2>`、`- `→`<ul>`、未闭合 `` ``` ``→`<pre>`），高度一跳贴底
            就跟着抖。已完成的块由 `htmlBlocks` 稳定前缀兜着，字符串不变、DOM 不重建。
            所以只降级尾块：剥掉块级标签、保留行内格式（`inlineOnlyHtml`）⇒ 不抖且有格式。
            判据跟 `thinkRunning` 同一个口径：这一轮还 running + 这行是最后一行输出。
            这行停止生长（下一行工具/思考进来，或整轮收尾）后整行切回完整 html。
            ⚠️ 2026-11-25 用户改口径：**正文到位即完整渲染**，不再因为「还在生长」把尾块
            降级成行内文本。原因：Cursor 经 ACP 吐「正文 → 工具 → 正文」时，正文行被工具行
            顶下去后还会停在降级态，直到下一行正文进来才恢复段落 —— 用户看到的就是
            「正文直接接在工具调用后面、要等下一个工具才正常分段」。宁可流式时尾块轻微
            抖动（htmlBlocks 已给已完成块做稳定前缀），也要段落一直是对的。 -->
    {#if line.html}
      <!-- ```chart 围栏在这里变成真图（`$lib/chart.ts` 负责切分 + 校验）。
           切出来的普通片段仍走 `{@html}`，且**留在同一个 `.ai-text` 里** —— 拆成多个
           `.ai-text` 会让 `p:last-child { margin-bottom: 0 }` 段段生效，段落间距全丢。
           JSON 不合法（还在流式输出 / 模型写错）时切分器原样留着代码块，不会白屏。
           普通片段再按顶层块切（`htmlBlocks`）：流式时后端每拍重渲染整行 html，直接
           `{@html}` 会把整块 DOM 每拍销毁重建 —— 已完成段落跟着重排，就是用户报的
           「回复时整体抖动」。稳定前缀：已完成块的字符串不变，只有尾块每拍重建。
           最后一块在生长中（growing）时走 `inlineOnlyHtml`：保留行内格式、吸收块级跳变。 -->
      <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
      <div
        class="ai-text md-body"
        onclick={openChatLink}
      >
        {#each splitCharts(line.html) as seg}
          {#if seg.kind === 'chart'}
            <Chart spec={seg.chart} />
          {:else}
            {@const blocks = htmlBlocks(seg.html)}
            {#each blocks as blk, bi (bi)}
              {@html blk}
            {/each}
          {/if}
        {/each}
      </div>
    {:else}
      <div class="ai-text md-plain">{trimBlankEdges(line.text)}</div>
    {/if}
  {:else if line.kind === 'think' || isReasoningRaw(line)}
    {@const thinking = line.kind === 'think'}
    {@const live = thinking && thinkRunning(turn, li)}
    <!-- 默认一行、点了才展开（2026-11-04 用户：过程行不要自动展开、也不要自动折叠）。
         收起时行上露的是**这段思考的第一行**（2026-11-05 用户：「干巴巴只显示名字」）——
         跟群时间线同一个形状：内容自己当标签，超出省略号，点了才摊开全文。
         ⚠️ 原来贴在行尾那截「跟着最新字走」的跑马灯删了：一行不能同时演开头和结尾，
            而且正是它留下「思考停了、右边挂着半句残留」（2026-11-05 用户报）。
         原始 reasoning 兜底行不摊（那是一坨 JSON），行上也不露它 —— 那东西第一行就是个花括号。 -->
    {@const tOpen = !!thinkOpen[thinkKey(turn, li)]}
    <!-- 跑的时候行上固定说「思考中」：这一行本身就是 loading 状态，点开才看正文。
         跑完才换成这段思考的第一行（2026-11-05 的「别只显示名字」）——
         两个阶段读的是两件事，别让流式内容一直改标题。 -->
    {@const head = thinking ? (live ? '思考中' : firstLine(line.text)) : ''}
    <!-- 展开正文跟正文行同一把尺子削首尾空行（之前只有正文行做了，思考行漏了 ⇒
         Codex 的 `\n\n**标题**` 在展开区顶出一段幽灵空行）；再去掉与折叠标题
         重复的首行。live 时标题是「思考中」，不去重，内容照常流式摊开。 -->
    {@const bodyText = thinking ? (live ? line.text : withoutHeadLine(trimBlankEdges(line.text), head)) : reasoningText(line)}
    <!-- 去掉重复标题后没剩正文（Codex 的单行思考标题）⇒ 这就是一条过程提示，
         没有可展开的内容。收掉箭头和点击，别让人点开看空白。 -->
    {@const collapsible = !thinking || !!bodyText.trim()}
    <!-- 跟过程折叠条同一套：不用 `<details>`（收起是 `display:none`，挂不上过渡，
         折叠那一下是硬跳），自己用 grid 行高 0fr ↔ 1fr 过渡，DOM 保持稳定。 -->
    <div class="ai-think" class:running={live} class:open={tOpen} class:flat={!collapsible}>
      <button
        class="at-sum"
        type="button"
        class:static={!collapsible}
        aria-expanded={collapsible ? tOpen : undefined}
        disabled={!collapsible}
        onclick={() => {
          if (collapsible) thinkOpen[thinkKey(turn, li)] = !tOpen;
        }}
      >
        <!-- loading 落在**行首**（跑完换回图标）—— 跟工具行同一个位置、同一个换法（`t-spin`↔`t-ico`），
             两条过程行的「正在跑」信号从此在同一个地方。 -->
        {#if live}
          <span class="at-spin" aria-label="思考中"></span>
        {:else}
          <span class="at-ico"><Icon name="think" size={12} /></span>
        {/if}
        <span class="at-head">{head || '思考'}</span>
        {#if collapsible}
          <span class="proc-chev" class:down={tOpen} aria-hidden="true"></span>
        {/if}
      </button>
      <!-- 思考是**纯文本**（后端不渲染 markdown，见 `status::with_markdown`），必须走文本节点：
           走 {@html} 会把代码围栏里的 <button> 之类渲染成真按钮。溢出时跟着最新内容滚。
           代码只给**排版**（``` 围栏 / 行内 `x` 切段后画 <pre>/<code>，见 `codeParts`）。
           ⚠️ 排版**只在这一段写完之后再算**（`live` 时原样摊成纯文本）：切段是对「整串」算的，
              边流边切会在同一个下标上反复换型（多一个反引号就把一段普通字变成 `<code>` 元素，
              行内元素和纯文本的字宽不一样 ⇒ 每一行重新折），2026-11-04 用户报的「展开的思考
              不停重排」就是这个。正文那边本来就是这规矩（html 还没到先按纯文本垫着）。 -->
      <div class="at-clip">
        <div class="at-scroll">
          <div class="at-body" use:streamBody>
            <div class="at-inner">
              {#each codeParts(bodyText, live) as part, pi (pi)}
                {#if part.kind === 'block'}
                  <!-- 用 `<code>` 而不是 `<pre>`：群时间线那一份的行是 `<span>`，块状元素塞进
                       行内元素不合法 —— 两边同一套标签，`.th-code` 自己 `display: block`。 -->
                  <code class="th-code">{part.text}</code>
                {:else if part.kind === 'inline'}
                  <code class="th-codei">{part.text}</code>
                {:else}
                  {part.text}
                {/if}
              {/each}
            </div>
          </div>
        </div>
      </div>
    </div>
  {:else if isStageLine(line)}
    <!-- 压缩是阶段边界，由 `turnPieces` 切到段外画横栏；走到这儿说明切段漏了一行，
         宁可不画，也不能把它混进过程行里再变回「回复流中的一段」。 -->
  {:else if line.kind === 'tool'}
    {@const tc = line.toolCall}
    {@const tcKey = tc ? tc.id : ''}
    <!-- 文件写类（edit_file / write_file）不走「输入 / 输出卡片」：这一行代表的是**文件变了**，
         点开看的应该是代码 diff。后端给了 diff 就用，没给（历史记录 / write_file）就用参数现拼。 -->
    {@const isFile = tc?.kind === 'file'}
    {@const fileDiff = tc && isFile ? toolDiff(tc) : null}
    {@const stats = fileDiff ? diffStats(fileDiff) : null}
    {@const open = tcKey ? !!diffOpen[tcKey] : false}
    {@const eOpen = tcKey ? !!errOpen[tcKey] : false}
    {@const aKey = thinkKey(turn, li)}
    {@const aOpen = argsOpen[aKey] === true}
    {@const errClickable = tc?.is_error === true && !!tc?.error}
    {@const argClickable = !errClickable && !isFile && (hasArgs(tc) || !!tc?.result || !!tc?.image || aOpen)}
    {@const clickable = errClickable || argClickable || (isFile && !!fileDiff)}
    {@const tName = toolNameOf(tc, line.text)}
    {@const tHint = tc?.hint || toolHintFromLine(line.text)}
    {@const isSub = tName === 'search_agent'}
    {@const fileBtn = fileButtonPath(tc)}
    <!-- 工具「过程行 + 展开详情」包成一个整体：详情展开时走 .tool-item.open 面板。
         行本身是普通过程文字（2026-10-24 用户：不要 chip），不再是胶囊。 -->
    <div
      class="tool-item"
      class:sub={isSub}
      class:open={aOpen || eOpen || (isFile && open)}
      class:err={tc?.is_error === true}
    >
    <div
      class="tool-row"
      class:running={tc ? tc.is_error == null : false}
      class:err={tc?.is_error === true}
      class:clickable
      role={clickable ? 'button' : undefined}
      tabindex={clickable ? 0 : undefined}
      title={isSub
        ? '子代理 · 展开看派活原文与结果'
        : tName + (argClickable ? ' · 展开实际执行的命令' : isFile && fileDiff ? ' · 展开/收起代码变更' : '')}
      onclick={() => { if (errClickable) toggleErr(tcKey); else if (isFile && fileDiff) toggleDiff(tcKey); else if (argClickable) argsOpen[aKey] = !aOpen; }}
      onkeydown={(e) => { if ((e.key === 'Enter' || e.key === ' ') && clickable) { e.preventDefault(); if (errClickable) toggleErr(tcKey); else if (isFile && fileDiff) toggleDiff(tcKey); else if (argClickable) argsOpen[aKey] = !aOpen; } }}
    >
      {#if tc && tc.is_error == null}
        <span class="t-spin" aria-label="进行中"></span>
      {:else}
        <!-- 子代理是「另一个 agent 在跑」，不是一次原子工具调用：换 bot 图标，
             跟普通工具在图标这一层就分开（图标语义对齐右栏那枚「子代理」）。 -->
        <span class="t-ico"><Icon name={isSub ? 'bot' : toolIcon(tName)} size={12} /></span>
      {/if}
      <span class="t-label">{toolLabelOf(tName)}</span>
      <!-- 折叠着的那一行露**这一条在展开面板里那块的第一行有效内容**（命令原文 / 路径 / 任务短键…，
           后端 `tool_hint` 抠的就是它）—— 只有名字太干（2026-11-05 用户）。文件类不重复铺：
           它的路径已经是行上那个文件名按钮。 -->
      {#if tHint && !fileBtn && !isSub}
        <span class="t-hint">{tHint}</span>
      {/if}
      {#if tc?.duration_ms != null}
        <span class="t-dur" title="这一步工具实际执行了多久">{fmtToolMs(tc.duration_ms)}</span>
      {/if}
      {#if tc?.image && !imgBroken[tcKey]}
        <!-- 这一步带媒体 ⇒ 折叠着也留一个可点的签（2026-11-14 用户：「截图 / 读图完全看不到」）。
             生图 / 生视频的产物也走这条（2026-11-16）：按 mime 分「图片 / 视频」，
             点签和点地址一样去右栏工作区，想连参数一起看就点整行。 -->
        <button
          class="t-img"
          type="button"
          title="在右侧预览 · {pathName(tc.image.path)}"
          onclick={(e) => {
            e.stopPropagation();
            openToolFile(turn, tc);
          }}
        ><Icon name={mediaIsVideo(tc) ? 'video' : 'image'} size={11} /> {mediaIsVideo(tc) ? '视频' : '图片'}</button>
      {/if}
      {#if runCount > 1}
        <!-- 连续同名调用折成这一行；点 ×N 展开其余 N-1 条（各自仍是完整过程行）。 -->
        {@const gOpen = !!groupOpen[groupKey(turn, li)]}
        <button
          class="t-run"
          class:open={gOpen}
          type="button"
          aria-expanded={gOpen}
          title="{gOpen ? '收起' : '展开'}其余 {runCount - 1} 次「{toolLabelOf(tName)}」 · {groupHints(turn, li, runCount)}"
          onclick={(e) => {
            e.stopPropagation();
            groupOpen[groupKey(turn, li)] = !gOpen;
          }}
        >×{runCount}<span class="proc-chev" class:down={gOpen} aria-hidden="true"></span></button>
      {/if}
      {#if isSub}
        <!-- 子代理在时间线上就这一行；它翻了哪些文件、每一步看到什么，点了才在右栏展开
             （跟文件名那个按钮同一个「点了去右栏」的口径，不再造第二种形状）。 -->
        <button class="t-file" title="看它这一步做了什么（右侧打开）" onclick={(e) => { e.stopPropagation(); openSubTab(turn); }}>子代理</button>
      {:else if fileBtn}
        <!-- 读和写都是「这一步碰了哪个文件」：地址一律可点，点了去右栏工作区预览。
             用 args 里的完整 path，不用截到 60 字的 hint。 -->
        <button class="t-file" title={fileBtn} onclick={(e) => { e.stopPropagation(); openToolFile(turn, tc); }}>{pathName(fileBtn)}</button>
      {/if}
      {#if isFile}
        <!-- 「+8 −3」：点了就地展开代码 diff（不再是入参 / 出参卡片）。
             数字取 `toolDiff()`（后端 diff 或参数现拼），永远是真实行数。 -->
        <button
          class="t-diff"
          title={open ? '收起变更' : '展开变更'}
          aria-expanded={open}
          onclick={(e) => { e.stopPropagation(); toggleDiff(tcKey); }}
        >
          {#if stats && (stats.add > 0 || stats.del > 0)}
            {#if stats.add > 0}<span class="td-add">+{stats.add}</span>{/if}
            {#if stats.del > 0}<span class="td-del">−{stats.del}</span>{/if}
          {:else}
            <span class="td-add">变更</span>
          {/if}
          <span class="proc-chev" class:down={open} aria-hidden="true"></span>
        </button>
      {/if}
      <!-- 出错行给「出错」告警签；其余可展开的行不加文字标签（2026-10-21 用户：去掉「命令/参数」），
           整行可点 + 行尾**同一枚**chevron（跟思考行一个形状，见 `.proc-chev`）。 -->
      {#if tc?.is_error === true}
        <span class="t-err-tag">{eOpen ? '收起' : '出错'} <span class="proc-chev" class:down={eOpen}></span></span>
      {:else if argClickable}
        <span class="proc-chev" class:down={aOpen} aria-hidden="true"></span>
      {/if}
    </div>
    {#if aOpen && !isFile && (hasArgs(tc) || tc?.result || tc?.image)}
      <!-- 输入 / 输出**不挂「参数」「结果」两个字**（2026-11-05 用户）：靠样式分 ——
           输入是深底 + 中性左边线（你喂给它的东西），输出是主色左边线 + 无底（它换回来的东西）。
           一块面板一个形状，不再第三种。 -->
      <div class="tool-details">
        {#if tc && hasArgs(tc)}
          <pre class="tool-args-detail" use:streamBody>{argsText(tc)}</pre>
        {/if}
        {#if tc?.image && !imgBroken[tcKey] && mediaIsVideo(tc)}
          <!-- 生视频的产物：视频塞不进 `<img>` ⇒ 给一枚可点的「视频」入口，点了去右栏播。 -->
          <button
            class="tool-media-file"
            type="button"
            title="{pathName(tc.image.path)} · 在右侧播放"
            onclick={() => openToolFile(turn, tc)}
          ><Icon name="video" size={13} /> {pathName(tc.image.path)}</button>
        {:else if tc?.image && !imgBroken[tcKey]}
          <!-- 这一步读到 / 拍下 / 生成的图（2026-11-14 + 2026-11-16 用户）。
               它就是这一步的输出：原来那行结果原文只有一句「图片…已随本次工具结果提供」，
               对人没有信息量 ⇒ 给一张缩略图当证据，点了和地址一样去右栏工作区看。 -->
          <button
            class="tool-img"
            type="button"
            title="{pathName(tc.image.path)} · 在右侧预览"
            onclick={() => openToolFile(turn, tc)}
          >
            <img
              src={runMediaUrl(activeConnection.name ?? '', turn.run.id, tc.id)}
              alt={pathName(tc.image.path)}
              loading="lazy"
              onerror={() => (imgBroken[tcKey] = true)}
            />
          </button>
        {:else if tc?.result}
          <pre class="tool-result-detail" use:streamBody>{tc.result}</pre>
        {/if}
      </div>
    {/if}
    {#if eOpen && tc?.error}
      <div class="tool-details">
        <pre class="tool-err-detail" use:streamBody>{tc.error}</pre>
      </div>
    {/if}
    </div>
    {#if open && fileDiff}
      <pre class="tool-diff">{@html renderDiffInline(fileDiff, 'unified')}</pre>
    {/if}
  {:else if line.kind !== 'err' && line.text.trim()}
    <!-- 兜底分支同样要守卫：纯空白行（"\n\n\n"）在第一个分支被 trim 拦下后会**掉进这里**，
         渲染成只剩换行符的 `<pre>` —— pre 不折行，三连换行就是一段幽灵空高（2026-11-16
         用户报「幽灵空段、选择器都选不中」），高度正好约等于思考折叠体，极具迷惑性。 -->
    <pre class="ai-raw">{line.text}</pre>
  {/if}
{/snippet}

<!-- 插话气泡：用户在执行中补的一句话。跟提问同侧同色，但是**一条独立消息**，
     不再做成贴在提问下面的虚线小标签（2026-11-09 用户：「被淹没在执行过程里」）。 -->
{#snippet steerBubble(turn: ChatTurn, st: TurnSteer)}
  <div class="msg-steer-wrap">
    <div class="msg-steer">
      <span class="ms-tag">插话</span>
      <span class="ms-text">{st.text}</span>
    </div>
    {#if !st.applied}
      <span class="ms-state">
        {turn.run.status === 'running' ? '已送达 · 当前步骤完成后生效' : '未生效'}
      </span>
    {/if}
  </div>
{/snippet}

<!-- 一轮里被插话切开的一段：过程该折就折，正文照常铺。 -->
{#snippet aiSegment(turn: ChatTurn, start: number, end: number)}
  {@const meta = segSplit(turn, start, end)}
  {@const groups = toolGroupsIn(turn, start, end)}
  <div class="ai-thread" class:live={turn.run.status === 'running'}>
    {#if !meta.folded && turn.run.status === 'running' && end === turn.lines.length}
      <div class="ap-head">
        <span class="ap-live" aria-label="执行中"></span>
        <span class="ap-label">正在执行中</span>
        <span class="ap-secs">· {elapsedSec(turn)}s</span>
      </div>
    {/if}
    {#if meta.procEnd >= start}
      <div
        class="ai-proc"
        class:folded={meta.folded}
        class:open={!meta.folded || segOpenNow(turn, start)}
      >
        {#if meta.folded}
          <button
            class="ap-sum"
            type="button"
            aria-expanded={segOpenNow(turn, start)}
            onclick={() => {
              procOpen[segKey(turn, start)] = !segOpenNow(turn, start);
            }}
          >
            <span class="ap-ico"><Icon name="wrench" size={12} /></span>
            <span class="ap-label">{segLabelOf(turn, start, meta.procEnd)}</span>
            <span class="proc-chev" class:down={segOpenNow(turn, start)} aria-hidden="true"></span>
          </button>
        {/if}
        <div class="ap-clip">
          <div class="ap-scroll">
            <div class="ap-body" use:streamBody={{ pin: false }}>
              {#each turn.lines.slice(start, meta.procEnd + 1) as line, i (start + i)}
                {@const abs = start + i}
                {@const g = groups.get(abs)}
                {#if !g || g.isHead || groupOpen[groupKey(turn, g.head)]}
                  {#if g && !g.isHead}
                    <div class="tool-group-member">{@render processLine(line, abs, turn, 0)}</div>
                  {:else}
                    {@render processLine(line, abs, turn, g?.isHead ? g.count : 0)}
                  {/if}
                {/if}
              {/each}
            </div>
          </div>
        </div>
      </div>
    {/if}
    {#each turn.lines.slice(Math.max(meta.procEnd + 1, start), end) as line, i (Math.max(meta.procEnd + 1, start) + i)}
      {@const abs = Math.max(meta.procEnd + 1, start) + i}
      {@const g = groups.get(abs)}
      {#if !g || g.isHead || groupOpen[groupKey(turn, g.head)]}
        {#if g && !g.isHead}
          <div class="tool-group-member">{@render processLine(line, abs, turn, 0)}</div>
        {:else}
          {@render processLine(line, abs, turn, g?.isHead ? g.count : 0)}
        {/if}
      {/if}
    {/each}
  </div>
{/snippet}

<div class="chat">
  <div class="chat-bar" class:clear-lights={!layout.leftOpen} class:clear-right={!layout.rightOpen}>
    <!-- 标题 / 搜索图标恒在：胶囊开的时候只是**盖在图标上**（绝对定位），不把标题删了 ——
         这样胶囊收起时标题原地还在，不会闪。 -->
    <span class="chat-title" title={threadTitle}>{threadTitle}</span>
    <!-- agent 切换 + 目录已搬到输入框下方那条底带（2026-11-21 用户），跟空会话一套布局；
         标题栏这侧只留标题 + 搜索 / 通知 icon，不再塞元信息。 -->
    <span class="find-wrap">
      <button class="find-open" onclick={openFind} title="搜索本会话 (⌘F)" aria-label="搜索本会话">
        <Icon name="search" size={14} />
      </button>
      {#if findOpen}
        <!-- 胶囊以搜索图标为**右锚点**往左长（`right: 0` 贴着图标右缘）：右边的任务 / 通知
             图标组原地不动，不会被盖住也不会被挤歪。展开动画仍用 `@keyframes`（WKWebView 稳）。
             ⚠️ 不用 Svelte `transition:` —— 它退场靠 rAF，窗口遮挡时 rAF 停 ⇒ 幽灵元素。 -->
        <div class="find">
          <Icon name="search" size={13} />
          <input autocapitalize="off" autocorrect="off"
            bind:this={findEl}
            bind:value={findQ}
            onkeydown={onFindKey}
            type="text"
            placeholder="搜索对话内容"
            aria-label="搜索本会话"
            spellcheck="false"
            autocomplete="off"
          />
          <span class="find-n">{findQ.trim() ? `${cur}/${hitCount}` : ''}</span>
          <button
            class="find-nav"
            onclick={() => focusHit(cur - 2)}
            disabled={!hitCount}
            title="上一个 (⇧↵)"
            aria-label="上一个"
          >
            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <path d="m6 14 6-6 6 6" />
            </svg>
          </button>
          <button
            class="find-nav"
            onclick={() => focusHit(cur)}
            disabled={!hitCount}
            title="下一个 (↵)"
            aria-label="下一个"
          >
            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <path d="m6 10 6 6 6-6" />
            </svg>
          </button>
          <button class="find-nav" onclick={closeFind} title="关闭 (esc)" aria-label="关闭搜索">
            <Icon name="close" size={12} />
          </button>
        </div>
      {/if}
    </span>
    <!-- 右栏收起时铃铛搬到这里（右栏那份跟着 `.sidebar-right` 宽 0 被裁掉）。
         `.chat-bar.clear-right` 已经给右上角那枚「展开右栏」悬浮钮让了 42px。
         ⚠️ 放在 `{#if findOpen}` 外面：查找条开着的时候铃铛也得在，不然一搜就把通知入口搜没了。 -->
    {#if !layout.rightOpen}
      <UnattendedHub compact />
      <NotificationBell compact />
    {/if}
  </div>
  <!-- 这一轮**自己报的步骤清单**（`RunRecord.steps`，工具 `set_steps` 写的）：飘在标题栏
       下面的右上角，默认收成一颗 chip，点了才摊开每一步。
       ⚠️ 不在对话流里排一行：那个位置一滚就没了，而「做到第几步」是随时要抬头看的坐标。
       没有清单的轮（绝大多数）这个组件什么都不渲染 —— 不给不存在的东西留位置。 -->
  <StepsChip
    steps={chat.detail?.steps ?? []}
    summary={chat.detail?.context_summary ?? null}
  />
  <div class="chat-main" bind:this={mainEl}>
    <div
      class="chat-scroll"
      use:streamBody={{ pin: false }}
      role="log"
      aria-label="对话记录"
      class:hero={!chat.selectedId && !chat.detail}
      class:anchor-view={anchorOn}
      bind:this={scroller}
      onscroll={onScroll}
      onmousedown={rememberDown}
      onmouseup={showPickAt}
    >
    {#if !chat.selectedId && !chat.detail}
      <!-- 空会话引导区：品牌字标 + 输入框，整体居中。
           碳面保持干净：不加光晕、背景纹理 —— 空态只有「Projecty，」一行字标。
           2026-11-11 用户：把图形标换成有设计感的艺术字（衬线字标 + 琥珀逗号，见 `.hero-wordmark`）。 -->
      <!-- ⚠️ 类名不能叫 `hero`：下面 `.chat-foot hero`（输入框容器）也带 hero 类，
           `.chat-scroll.hero > .hero` 会连它一起选中；该选择器特异度 (0,4,0) 高于
           `.chat-foot.hero` 的 (0,3,0)，会把 `gap:12px / align-items:center / padding:24px 20px 4px`
           全盖到输入框容器上（2026-10-22 实测：提示被收缩成内容宽并水平居中、与输入框差 14px）。 -->
      <div class="hero-intro">
        <div class="hero-wordmark">Projecty<span class="hero-comma">，</span></div>
        <div class="hero-slogan">把工作交给朴捷，把进度留在眼前</div>
      </div>
      <!-- 空会话：输入框就在引导区正下方，两块作为一个组合在滚动区里整体居中（2026-10-21 用户）。
           输入框上方原先那条轮播小提示已经撤掉 —— 别再加回来。 -->
      <div class="chat-foot hero" class:has-ap={hasAp}>
        {#if chat.error}
          <div class="c-error">{chat.error}</div>
        {/if}
        <BackgroundPill />
        <ApprovalBar />
        <!-- showDir：空会话才要「下一条新会话跑哪个目录」，搬进输入框里当一行。
             {#key} 让切会话时实例重建、contenteditable 的 DOM 天然清空 —— 草稿
             由 chat.draft + draftChips（带目标会话章）回灌，各会话独立（2026-11-26）。 -->
        {#key chat.selectedId ?? ''}
          <Composer bind:this={composerEl} onSend={handleSend} showDir />
        {/key}
      </div>
    {:else if chat.loading && !chat.detail}
      <!-- 读历史的占位：居中的三点 loading（用户 2026-10-27 撤掉了骨架方案：「原来的
           loading 挺好的」，闪动的真因不在 loading 形态、在 loading 之后的二次重排）。 -->
      <div class="chat-empty"><Loading size="lg" /></div>
    {:else}
      {#if noTurns}
        <!-- 会话还在、轮次一条都没有（历史被清空过）：中栏别对着空白让人猜，说一句就接着跑。 -->
        <div class="chat-empty">
          <Empty icon="chat" text="这条会话还没有内容，在下面说一句就开始" />
        </div>
      {/if}
      {#each list as turn, ti (turn.run.id || ti)}
        {#if ti > 0 && isAutoTurn(turn) !== isAutoTurn(list[ti - 1])}
          <!-- 自动发起 / 人工发起的分界：跟压缩分割同一副「两端细线 + 中间标签」，
               但这是**轮与轮之间**的模式切换，不是一轮内部的阶段边界。
               ⚠️ 无人值守气泡和它的回复属于同一个 turn ⇒ 不会被这条线切开
               （2026-11-26 用户截图：要分的是无人值守那组和普通对话之间）。 -->
          <div class="turn-boundary" role="separator" aria-label={isAutoTurn(turn) ? '从这里开始是无人值守任务' : '从这里开始是人工对话'}>
            <span class="tb-line"></span>
            <span class="tb-tag" class:auto={isAutoTurn(turn)}>
              <Icon name={isAutoTurn(turn) ? 'shield' : 'chat'} size={12} />
              <span>{isAutoTurn(turn) ? '无人值守任务' : '人工对话'}</span>
            </span>
            <span class="tb-line"></span>
          </div>
        {/if}
        <div
          class="turn"
          class:term-full={isTerminalRun(turn)}
          class:turn-anchor={anchorOn && ti === list.length - 1}
          data-turn-id={turn.run.id || `t${ti}`}
        >
          {#if isAutoTurn(turn)}
            <!-- 自动化轮的「发起消息」：无人值守 / 定时任务 prompt 为空、没有用户气泡，
                 而 trigger.summary 本就是「谁让助手干什么」——按对话气泡画在提问那一侧，
                 文字完整换行（不再是一行截断的横幅），盾牌标签表明是后台发起而非本人
                 （2026-11-26 用户：「应该像对话气泡一样，不要横幅 / 不要左边画线」）。 -->
            <div class="msg-auto-wrap pj-selectable">
              <div class="msg-auto">
                <div class="ma-origin">
                  <Icon name="shield" size={12} />
                  <span>{autoKind(turn)}</span>
                </div>
                <div class="ma-summary">{autoSummary(turn)}</div>
              </div>
            </div>
          {/if}
          {#if turn.run.compressed_dropped != null && !turn.lines.some((l) => l.kind === 'compact')}
            <!-- 起跑前那次压缩：位置在**这一轮最上面** —— 语义上就是「从这里开始，
                 更早的对话已折成摘要」。跟轮内的压缩横栏同一个组件、同一副长相。
                 ⚠️ 这一条从**记录上认**（`compressed_dropped` / `compressed_summary`），
                 不是过程流里那一行：流里那行只在这次执行活着时有，重启 / 翻页之后
                 界面上还得有这一条，靠的就是落库的这一格。
                 ⚠️ 但**中途压缩不是起跑前压缩**：后端 done() 把两种都写进 `compressed_dropped`，
                    中途那次的流里已经有一条 `compact` 行（被 turnPieces 画在两段过程之间）。
                    这时再画轮顶就是同一份摘要两遍、还错到用户气泡上面（2026-11-16 用户）。
                    有 `compact` 行 ⇒ 流里那条已经代表它，轮顶这条必须让位。 -->
            <CompactStage
              summary={turn.run.compressed_summary ?? ''}
              html={turn.run.compressed_summary_html ?? ''}
            />
          {/if}
          {#if (turn.run.mcp_errors?.length ?? 0) > 0}
            <!-- 这一轮**少连了一套工具**（后端 `RunRecord.mcp_errors`，见 `assistant::build_agent`）。
                 2026-11-04 用户报「内置 agent 根本不调用Projecty mcp 工具了」—— 那几天每一轮都在
                 日志里 WARN「起不了 MCP server」，界面上一切正常：能力缺失不该是静默的。
                 行上一句固定的「工具没连上」（话术在 `timeline.ts::MCP_LABEL`），
                 点开才是「哪一条 server + 原始错误」；不折进过程条里，跑完也一直在。 -->
            {@const mErrs = turn.run.mcp_errors ?? []}
            {@const mOpen = !!thinkOpen[`mcp:${turn.run.id}`]}
            <div class="turn-warn">
              <button
                type="button"
                class="tw-sum"
                aria-expanded={mOpen}
                title={mOpen ? '收起' : '点开看是哪一条、原始报错是什么'}
                onclick={() => (thinkOpen[`mcp:${turn.run.id}`] = !mOpen)}
              >
                <span class="tw-ico"><Icon name="alert" size={12} /></span>
                <span class="tw-label">{MCP_LABEL} · {mErrs.length} 个</span>
                <span class="proc-chev" class:down={mOpen} aria-hidden="true"></span>
              </button>
              {#if mOpen}
                {#each mErrs as e, ei (ei)}
                  <div class="tw-body">{e}</div>
                {/each}
              {/if}
            </div>
          {/if}
          {#if turn.run.chain_error}
            <!-- 这一轮的过程**没写进会话链**（`RunRecord.chain_error`）：后果不是这一轮失败，
                 而是**下一轮不记得这一段** ⇒ 跟「少连了一套工具」同一档（告警黄条），
                 不摆成错误红条。只留后台 WARN 对用户等于静默（2026-11-14 用户）。 -->
            <div class="turn-warn">
              <div class="tw-note">
                <Icon name="alert" size={12} />
                <span>{turn.run.chain_error}</span>
              </div>
            </div>
          {/if}
          {#if turn.run.prompt || turn.run.display}
            {@const atts = attsOf(turn)}
            {@const said = promptWithoutAtts(turn)}
            {@const parts = turn.run.display ? displayParts(turn.run.display) : []}
            <div class="msg-user-wrap pj-selectable">
              <div class="msg-user">
                {#if turn.run.display}
                  <!-- 输入框原样：文字 + chip 胶囊，跟 Composer 里看到的逐字一致。
                       ⚠️ 模板别换行：容器是 pre-wrap，标签之间的空白会变成真的空格。 -->
                  <div class="mu-text">{#each parts as p, i (i)}{#if p.chip}{@const c = p.chip!}<button type="button" class="mu-att" onmouseenter={(e) => showChip(c, e.currentTarget)} onmouseleave={() => (pv = null)} onfocus={(e) => showChip(c, e.currentTarget)} onblur={() => (pv = null)}><Icon name={chipIcon(c)} size={11} /><span class="mu-att-name">{c.label}</span></button>{:else}{p.text}{/if}{/each}</div>
                {:else}
                  {#if atts.length}
                    <!-- 老记录（没有 display）：附件画成 chip，正文里那几段裸路径已经摘掉了。
                         用 <button> 而不是 <span>：键盘也能聚焦出预览（hover 不是唯一入口）。 -->
                    <div class="mu-atts">
                      {#each atts as rel, i (i)}
                        <button
                          type="button"
                          class="mu-att"
                          onmouseenter={(e) => showChip(legacyAttChip(rel), e.currentTarget)}
                          onmouseleave={() => (pv = null)}
                          onfocus={(e) => showChip(legacyAttChip(rel), e.currentTarget)}
                          onblur={() => (pv = null)}
                        >
                          <Icon name={isImage(rel) ? 'image' : 'file'} size={11} />
                          <span class="mu-att-name">{pathName(rel)}</span>
                        </button>
                      {/each}
                    </div>
                  {/if}
                  {#if said}
                    <div class="mu-text">{said}</div>
                  {/if}
                {/if}
              </div>
              <!-- 悬停浮出：时间 / 复制 / 撤回（撤回从 agent 回复下面搬到这里，2026-10-24 用户） -->
              <div class="msg-acts">
                <span class="ma-time" title={fmtFull(turn.run.at)}>{fmtTime(turn.run.at)}</span>
                <button
                  class="ma-btn"
                  type="button"
                  title={copied.key === copyKeyOf(turn, 'user') ? '已复制' : '复制提问'}
                  aria-label="复制提问"
                  onclick={() => copied.copy(copyKeyOf(turn, 'user'), displayCopy(turn))}
                >
                  <Icon name={copied.key === copyKeyOf(turn, 'user') ? 'check' : 'copy'} size={12} />
                </button>
                {#if canRewind(turn)}
                  <button
                    class="ma-btn"
                    type="button"
                    title="撤回这一轮（对话与文件改动一起退回）"
                    aria-label="撤回这一轮"
                    onclick={() => (rewindTurn = turn)}
                  >
                    <Icon name="undo" size={12} />
                  </button>
                {/if}
              </div>
            </div>
          {/if}
          <div class="msg-ai pj-selectable">
            <!-- 这一轮**没成的原因**就摆在对话里（2026-11-14 用户：「执行失败对话界面其实是有
                 错误和原因的，我觉得没有必要再弹窗了」）⇒ 自动弹窗删了，这里补一条红条：
                 人话取 `detail`（后端收尾时已经翻好）。原先红条上还有「看全文」入口弹一次
                 全局弹窗 —— 界面上明明已经有原因再弹一遍纯属重复（2026-11-16 用户），删。
                 ⚠️ 不跟「零输出」那个分支重复：红条统一摆在这儿，那一处只留「等待输出」。
                 CLI 会话自己那条红条挂在终端上方（`cli-fail`），这边只管内置助手。 -->
            {#if !isTerminalRun(turn) && turn.run.status === 'failed' && failText(turn)}
              <div class="turn-fail" role="status">
                <Icon name="alert" size={12} />
                <span>{failText(turn)}</span>
              </div>
            {:else if !isTerminalRun(turn) && turn.run.status === 'stopped' && failText(turn)}
              <!-- 手动停止 / 单轮超时：是用户主动收尾，不是失败 —— 中性色 + 停止图标，
                   文案用后端收尾时写好的 detail（「已手动停止」/「无人值守单轮超时」）。
                   跟上面那条失败红条互斥，同一个轮次只摆一条（2026-11-23 用户报）。 -->
              <div class="turn-stopped" role="status">
                <Icon name="stop" size={11} />
                <span>{failText(turn)}</span>
              </div>
            {:else if turn.run.status === 'interrupted'}
              <!-- 通用收尾：任何 agent 回复中途应用退出都会落到这一态，不假设它当时在等什么。
                   独立成一档（不复用 `.turn-stopped` 的灰字）：带底色和「已中断」徽标，
                   一眼能看出和「已停止」不是一回事。只陈述事实，不给操作引导。 -->
              <div class="turn-interrupted" role="status">
                <span class="ti-badge">已中断</span>
                <!-- 不读后端 detail：旧记录里可能还存着过拟合的旧文案。
                     中断这一态的事实只有一个，统一在前端说清楚。 -->
                <span class="ti-text">应用退出，这一轮未完成</span>
              </div>
            {/if}
            {#if isTerminalRun(turn)}
              <!-- 外部 CLI 在真终端里跑：输出直接内嵌进对话流（跟内置 agent 同一位置），
                   活着就连 WS 实时收发可接管，结束了静态回放落盘的 scrollback。
                   状态（失败/完成/进行中）收进终端右上角 pill，别裸贴在对话流里。 -->
              <!-- live = 进程还活着（running 或答完停在输入框的 idle）⇒ 连 WS 可接管；
                   只有真结束了（ok/failed/stopped）才静态回放。 -->
              <ExecTerm runId={turn.run.id} live={turn.run.status === 'running' || turn.run.status === 'idle'} workdir={activeWorkdir()}>
                {#snippet badge()}
                  {@const errText = turnErrText(turn)}
                  <span
                    class="et-pill {turn.run.status}"
                    class:clickable={!!errText}
                    role={errText ? 'button' : undefined}
                    title={errText ?? `${STATE_LABEL[turn.run.status] ?? turn.run.status} · ${fmtTime(turn.run.at)}`}
                    onclick={errText ? () => pushError('run', errText) : undefined}
                  >
                    <span class="et-dot"></span>{STATE_LABEL[turn.run.status] ?? turn.run.status}
                  </span>
                {/snippet}
              </ExecTerm>
              <!-- 已结束的旧轮**不再各自回放/手动接着聊**：整条会话由 openThread 自动重开
                   成一个大终端（2026-10-22 用户「点任务条目直接进终端」），这段只剩没认领到
                   CLI 会话 id 的老会话的静态兜底。「接着聊」按钮一并退役。 -->
              <!-- 启动失败之类的 err 行不铺在对话流里：原因走这一轮 AI 块顶部那条红条
                   （`failText`）。 -->
            {:else if turn.lines.length === 0}
              <!-- 输出还没来、用户先插了话：先摆气泡，再摆等待标记。
                   气泡不许跟着等待标记一起消失 —— 那是用户说的话。 -->
              {#each turn.run.steers ?? [] as st, si (si)}
                {@render steerBubble(turn, st)}
              {/each}
              <!-- 等待标记只在**这一轮还没结束**时成立。跑完却一行输出都没有的记录
                   （撤回占位行就是这种：留着 prompt、清空了输出）别再装成还在等 ——
                   否则上面写着「完成」、下面还转着等待动画，自相矛盾（2026-10-24 用户报）。 -->
              {#if turn.run.status === 'running' || turn.run.status === 'idle'}
                <div class="ai-wait" title="等待输出"><Loading label="等待输出" /></div>
              {/if}
            {:else}
              <!-- 阶段边界把一轮切成几段：插话是用户说话的那一刻，上下文压缩是
                   「上文被重写」的那一刻。两者都在过程容器之外 —— 否则跑完默认折叠时，
                   阶段标记会跟着过程一起被藏起来。压缩之后的执行流是新的一段，
                   照常接着往下跑（2026-11-15 用户）。 -->
              {#each turnPieces(turn) as piece (piece.key)}
                {#if piece.steer}
                  {@render steerBubble(turn, piece.steer)}
                {:else if piece.stage}
                  <CompactStage
                    running={piece.stage.running}
                    summary={piece.stage.summary}
                    html={piece.stage.html ?? ''}
                    runningText={piece.stage.note ?? ''}
                  />
                {:else}
                  {@render aiSegment(turn, piece.start, piece.end)}
                {/if}
              {/each}
              <!-- 跑完了一句正文都没有（[`deadEnd`]）⇒ 就地直说「这轮没给出回答」（2026-11-03 用户：按 1+2 处理；
                   2026-11-04 用户：不要再补「只有思考，没有正文」那半句 —— 我们只看得见「没正文」，
                   它那一轮到底只思考了还是压根没回，说不出，就别替模型下结论）。
                   上面 `segSplit` 已经把整段思考折成一条，这里不再把那截思考摊成回答。
                   有后端为这一轮报的那句错误原文就用它；没有就只讲事实，不编原因。 -->
              {#if deadEnd(turn)}
                <div class="turn-fail">
                  <Icon name="alert" size={12} />
                  <span>{turnErrText(turn) ?? '这轮没给出回答。'}</span>
                </div>
              {/if}
              <!-- 本轮改过哪些文件（2026-10-22 用户）—— 卡片 = 汇总 + 审阅；
                   「审阅」和文件行都通向代码变更 tab，只是粒度不同（整轮 / 单个文件）。
                   只在这一轮**跑完之后**才出现：执行中清单一直在变，实时刷出来会插在时间线中间
                   （2026-10-24 用户）。撤回入口统一挪到用户提问那一行（同日的 icon）。 -->
              {@const tf = filesOf(turn)}
              {#if tf.length > 0 && turn.run.status !== 'running'}
                {@const tfAdd = tf.reduce((n, f) => n + f.add, 0)}
                {@const tfDel = tf.reduce((n, f) => n + f.del, 0)}
                <div class="tf-card">
                  <div class="tf-head">
                    <span class="tf-ico"><Icon name="edit" size={14} /></span>
                    <span class="tf-title">
                      <span class="tf-title-main">已编辑 {tf.length} 个文件</span>
                      <span class="tf-nums">
                        {#if tfAdd > 0}<b class="tf-add">+{tfAdd}</b>{/if}
                        {#if tfDel > 0}<b class="tf-del">−{tfDel}</b>{/if}
                      </span>
                    </span>
                    <span class="tf-sp"></span>
                    {#if hasSnapshot(turn)}
                      <button
                        class="tf-act primary"
                        type="button"
                        title="在右栏逐条查看这一轮所有文件的 diff"
                        onclick={() => openReview(turn)}
                      >
                        审阅
                      </button>
                    {/if}
                  </div>
                  <ul class="tf-list">
                    {#each tf as f (f.path)}
                      <li>
                        <button
                          class="tf-row"
                          class:gone={f.status === 'D'}
                          title={f.status === 'D'
                            ? `${f.path}（已删除）· 查看删除的改动`
                            : f.binary
                              ? `${f.path} · 二进制，点击查看最新文档`
                              : `${f.path} · 查看这一轮对它的改动`}
                          onclick={() => openReviewFile(turn, f)}
                        >
                          <span class="tf-name">{f.path}</span>
                          <span class="tf-stat">
                            {#if f.binary}
                              <b class="tf-bin">二进制</b>
                            {:else}
                              {#if f.add > 0}<b class="tf-add">+{f.add}</b>{/if}
                              {#if f.del > 0}<b class="tf-del">−{f.del}</b>{/if}
                            {/if}
                          </span>
                        </button>
                      </li>
                    {/each}
                  </ul>
                </div>
              {/if}
            {/if}
            <!-- 执行中、且这一轮**还没有正文输出**时才摆的一句状态独白：落在留白里
                 （2026-11-01 用户）。正文一出现就撤 —— 它只是「还没开始说话」的占位，
                 不该跟正在长的正文并排，更不该被贴底滚动带着上下跳（2026-11-22 用户）。
                 `{#key}` 只圈住「图标 + 文案」这两个叶子节点 ⇒ 换句时销毁重建、配合
                 `pj-in-fade` 淡入；句尾那三个点**不在** key 里，动画一路连续跑，不会每换
                 一句就齐步闪一下。固定一行不换高度，不影响贴底。 -->
            {#if turn.run.status === 'running' && !turnHasReply(turn)}
              <div class="ai-tail">
                {#key tailIdx}
                  <span class="ai-tail-ico pj-in-fade"
                    ><Icon name={TAIL_LINES[tailIdx].icon} size={12} /></span
                  >
                  <span class="ai-tail-txt pj-in-fade">{tailLine(turn)}</span>
                {/key}
                <span class="ai-tail-dots" aria-hidden="true"><i>.</i><i>.</i><i>.</i></span>
              </div>
            {/if}
            <!-- 回复还没跑完不挂操作条：这时「复制回复」只能复制到半截内容，时间也没定
                 （2026-10-24 用户：「Agent 还没执行完为什么复制 icon 就出来了」）。 -->
            {#if !isTerminalRun(turn) && turn.run.status !== 'running'}
              {@const usage = turnUsage(turn)}
              {@const agent = agentOf(turn.run)}
              <!-- agent 回复底部**一行**：诊断元数据（agent / 模型 / 用量 / 时间）默认收起，
                   只留一枚「详情」入口，点开才铺开 —— 它们是排查才看的，不该每轮常驻
                   （2026-11-26 用户）。用量用图标当标签（↑ 输入 / ↻ 缓存 / ↓ 输出）。
                   ⚠️ 没有任何元数据可看（老记录 / 外部 CLI）⇒ 整条不画，别挂一个空入口。
                   错误不在这里挂 icon —— 失败原因已在轮首红条上摆着，再来一枚小红三角
                   既重复又脏（2026-11-16 用户：保持干净）。 -->
              {@const metaShown = !!metaOpen[turn.run.id]}
              <div class="msg-acts ai-meta" class:meta-shown={metaShown}>
                <!-- 诊断元数据默认收起：只留一枚极淡的「详情」入口，点开才铺开这些
                     agent / 模型 / 用量 —— 它们是排查用的，不该每轮都占着视线
                     （2026-11-26 用户）。折叠语言跟「过程 · N 个工具 ›」那条一致。
                     ⚠️ 没有元数据可看（老记录 / 外部 CLI）⇒ 连入口都不挂，别留空壳。 -->
                {#if agent || turn.run.model || usage}
                  <button
                    class="ma-meta-toggle"
                    type="button"
                    title={metaShown ? '收起模型与用量' : '查看模型与用量'}
                    aria-label={metaShown ? '收起模型与用量' : '查看模型与用量'}
                    aria-expanded={metaShown}
                    onclick={() => (metaOpen[turn.run.id] = !metaShown)}
                  >
                    <Icon name="activity" size={11} />
                    <span>详情</span>
                    <span class="proc-chev" class:down={metaShown} aria-hidden="true"></span>
                  </button>
                  {#if metaShown}
                    {#if agent}
                      <span class="ma-agent" title={agent.label}>
                        <ClientIcon id={agent.id} size={12} />
                        {agent.label}
                      </span>
                    {/if}
                    {#if turn.run.model || usage}
                      <span class="ma-usage" title={usage ? usageTitle(usage) : undefined}>
                        {#if turn.run.model}
                          <span class="mu-model" title={turn.run.model}>{turn.run.model}</span>
                        {/if}
                        {#if usage}
                          <span class="mu-in" title={`输入 ${usageExact(usage.inp)}（本轮累计，缓存命中也算在里）`}>
                            <Icon name="arrow-up" size={10} />{formatTokens(usage.inp)}
                          </span>
                          {#if usage.cached > 0}
                            <span class="mu-cache" title={`缓存命中 ${usageExact(usage.cached)}（复用的上文）`}>
                              <Icon name="refresh" size={10} />{formatTokens(usage.cached)}
                            </span>
                          {/if}
                          <span class="mu-out" title={`输出 ${usageExact(usage.out)}（含思考）`}>
                            <Icon name="arrow-down" size={10} />{formatTokens(usage.out)}
                          </span>
                        {/if}
                      </span>
                    {/if}
                    <span class="ma-time" title={fmtFull(turn.run.at)}>{fmtTime(turn.run.at)}</span>
                  {/if}
                {/if}
                <span class="ma-hover">
                  <button
                    class="ma-btn"
                    type="button"
                    title={copied.key === copyKeyOf(turn, 'ai') ? '已复制' : '复制回复'}
                    aria-label="复制回复"
                    onclick={() => copied.copy(copyKeyOf(turn, 'ai'), replyText(turn))}
                  >
                    <Icon name={copied.key === copyKeyOf(turn, 'ai') ? 'check' : 'copy'} size={12} />
                  </button>
                </span>
              </div>
            {/if}
          </div>
        </div>
      {/each}
    {/if}
  </div>
  <TurnRail items={railItems} onjump={jumpToTurn} />
  <!-- 框住一段对话文字后浮出来的那一枚：跟右栏文件预览 / 右栏终端**同一枚浮标**。
       挂在 `.chat-main`（不是滚动容器）上 ⇒ 一滚就走，不会飘在半空。 -->
  {#if pick}
    <SelToolbar x={pick.x} y={pick.y} add={addSelection} dismiss={() => (pick = null)} />
  {/if}
  </div>

  <!-- 有会话时：输入框贴底（空会话的那份已经搬进 chat-scroll.hero 里跟引导区一起居中了）。
       ⚠️ 定时任务会话底部不挂输入框（2026-10-27 用户：「定时任务不需要输入」）——
          它是执行记录流，没有「人在这儿接着说」的概念；错误同样留个出口。 -->
  {#if isScheduleThread}
    {#if chat.error}
      <div class="chat-foot"><div class="c-error">{chat.error}</div></div>
    {/if}
  {:else if chat.selectedId || chat.detail}
    <div class="chat-foot" class:has-ap={hasAp}>
      {#if chat.error}
        <div class="c-error">{chat.error}</div>
      {/if}
      <BackgroundPill />
      <ApprovalBar />
      {#key chat.selectedId ?? ''}
      <Composer onSend={handleSend}>
        {#snippet meta()}
          <AgentSwitch
            client={activeClient()}
            label={clientLabel}
            disabled={!chat.selectedId}
            onswitched={onAgentSwitched}
          />
          <!-- 目录留在同一条带子里，有会话后**只展示不换**（`locked`）：会话的目录
               一开始就由 `dirLocked`（已有消息 / 正在跑）锁死，锁了还给个能点的控件
               才是误导。2026-11-23 试过整枚藏掉，用户否掉 —— 「都是正常，除了目录
               都要能随时切换」，那就常态摆着、只是不可改。 -->
          <DirPicker
            currentOverride={activeWorkdir()}
            onpick={dirLocked ? undefined : onDirPicked}
            locked={dirLocked}
          />
        {/snippet}
      </Composer>
      {/key}
      <!-- 占位常驻、有内容才显形：空会话发第一条时这句话晚一拍出现，若跟着挂载撑高度
           会把输入框往上顶一下（2026-10-24 用户报「体感不舒服」）。字色也调淡一档。 -->
      <div class="ai-disclaimer" class:shown={list.length > 0}>内容由 AI 生成，请核实重要信息</div>
    </div>
  {/if}
</div>

<!-- 撤回确认框：清单 + diff 都从这一轮开始前的快照算，确认后才真撤（不可撤销） -->
<RewindModal runId={rewindTurn?.run.id ?? null} onclose={() => (rewindTurn = null)} ondone={onRewindDone} />

<!-- chip 悬停预览：跟输入框共用同一个浮层组件（2026-10-27 用户：两处必须一模一样） -->
{#if pv}
  <ChipPreview x={pv.x} y={pv.y} workdir={chat.detail?.workdir ?? ''} chip={pv.chip} below={pv.below} />
{/if}

<style>
  .chat {
    position: relative;
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
  }
  /* 中栏标题栏：高 40，和左右两栏的顶栏对齐 */
  .chat-bar {
    flex: 0 0 auto;
    display: flex;
    align-items: center;
    height: 40px;
    padding: 0 14px;
    border-bottom: 1px solid var(--color-border-weak);
    background: var(--color-surface-sunken);
    /* 胶囊（`.find`）绝对定位盖在搜索图标上 ⇒ 顶栏得是定位上下文 */
    position: relative;
  }
  /* mac 桌面窗口（无系统标题栏）：中栏标题栏也是拖拽区 */
  :global(html.plat-mac-projecty) .chat-bar {
    -webkit-app-region: drag;
    app-region: drag;
  }
  /* 左栏收起时：中栏标题栏左侧让位 —— 不只是三色灯区（x:14~64），还得把左上角那枚
     「展开侧栏」悬浮钮（`.sidebar-trigger` 在 x:76、宽 28 ⇒ 右缘 104）也让开。
     2026-10-21 实测：让 84px 时标题正好压在展开钮上（「和折叠钮重叠」），要让到钮右边 112px。 */
  :global(html.plat-mac-projecty) .chat-bar.clear-lights {
    padding-left: 112px;
  }
  /* 全屏时灯藏起来、折叠钮也顶回最左 x6（宽 28 ⇒ 右缘 34），中栏标题让位跟着收回（只让折叠钮） */
  :global(html.plat-mac-projecty) .app.fullscreen .chat-bar.clear-lights {
    padding-left: 42px;
  }
  /* 右栏收起时：右上角那枚「展开右栏」悬浮钮（`.sidebar-trigger.right` 在 right:6、宽 28
     ⇒ 占掉右缘 6~34px）会压住顶栏最右边的铃铛。跟左侧 clear-lights 同一个办法：让位 42px。 */
  .chat-bar.clear-right {
    padding-right: 42px;
  }
  .chat-title {
    /* 标题独占左侧：吃满剩余宽度（长标题省略号），右侧那组元信息自然被推到最右。 */
    flex: 1 1 auto;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 12.5px;
    color: var(--color-text-secondary);
  }
  /* ── 会话内搜索（⌘F）：胶囊以图标为右锚点，从图标那点宽度往左长 ── */
  .find-wrap {
    position: relative;
    flex: 0 0 auto;
    display: inline-flex;
  }
  .find {
    position: absolute;
    /* 右缘贴着自己这枚图标的右缘 ⇒ 往左展开，右侧图标组不受影响（比按视口 right 数值算稳）。 */
    right: 0;
    top: 50%;
    translate: 0 -50%;
    display: flex;
    align-items: center;
    gap: 4px;
    width: 280px;
    height: 26px;
    padding: 0 6px 0 9px;
    background: var(--color-surface);
    border: 1px solid var(--color-border-weak);
    border-radius: 999px;
    color: var(--color-text-muted);
    overflow: hidden;
    /* `@keyframes` 不用 Svelte `transition:`（退场靠 rAF，遮挡时停 ⇒ 幽灵元素） */
    animation: find-grow var(--motion-base) var(--ease-out);
  }
  /* 图标右缘留给胶囊：胶囊盖住图标本身（不用给图标挪位） */
  @keyframes find-grow {
    /* 26px = 图标那格的宽 ⇒ 从图标原样长出来 */
    from { width: 26px; opacity: 0.6; }
    to   { width: 280px; opacity: 1; }
  }
  /* 输入框在胶囊里是透明的，不自己再画一个框（否则变成「胶囊里套方框」） */
  .find input {
    flex: 1;
    min-width: 0;
    height: auto;
    padding: 0;
    background: transparent;
    border: none;
    border-radius: 0;
    font-size: 12px;
    color: var(--color-text);
    box-shadow: none;
  }
  .find input:focus,
  .find input:focus-visible {
    border: none;
    outline: none;
    box-shadow: none;
  }
  .find input::placeholder {
    color: var(--color-text-muted);
  }
  .find-n {
    flex: 0 0 auto;
    min-width: 30px;
    text-align: right;
    font-size: 11px;
    font-variant-numeric: tabular-nums;
    color: var(--color-text-muted);
  }
  .find-n:empty {
    min-width: 0;
  }
  .find-nav,
  .find-open {
    display: flex;
    align-items: center;
    justify-content: center;
    flex: 0 0 auto;
    width: 22px;
    height: 22px;
    padding: 0;
    background: transparent;
    border: 0;
    border-radius: 4px;
    color: var(--color-text-muted);
    cursor: pointer;
  }
  .find-nav:hover:not(:disabled),
  .find-open:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .find-nav:disabled {
    opacity: 0.35;
    cursor: default;
  }
  /* mark 是 JS 塞进 `{@html}` 产物里的，身上没有本组件的 scope 类 ⇒ 必须 :global */
  :global(mark.fnd) {
    background: var(--color-find-hit);
    color: inherit;
    border-radius: 2px;
    padding: 0 1px;
  }
  :global(mark.fnd.on) {
    background: var(--color-find-hit-on);
    color: var(--color-on-primary);
  }
  /* 滚动区 + 右侧节奏点的定位容器（节奏点要钉在滚动区右缘、不跟内容滚）。 */
  .chat-main {
    position: relative;
    flex: 1;
    min-height: 0;
    display: flex;
  }
  /* ⚠️ 限宽**不要**放在滚动容器自己身上（2026-10-22 用户）：
     滚动条永远画在「滚动容器」的右缘，容器一旦被 900px 限宽并居中，
     滚动条就贴在内容右缘、跑到中栏中间去了。所以容器铺满中栏，限宽交给它的直接子元素。 */
  .chat-scroll {
    flex: 1;
    /* 纵向 flex 是两态排版的前提（贴底态 = 第一块 `margin-top: auto`，见下），
       不是布局换血：子项都按内容高度排，纵向顺序和以前一样。 */
    display: flex;
    flex-direction: column;
    overflow-y: auto;
    /* 中栏永远不横向滚（2026-11-10 用户：思考里一整行超长内容把中栏撑出横滚条）。
       里面确实需要横向滚的东西（代码块 / diff / 表格）各自带 `overflow-x: auto`，
       这一层只兜底：思考 / 日志里没有断点的长串不能把整栏推宽。 */
    overflow-x: hidden;
    /* 竖向滚动条槽位常驻：内容首次高过视口 / 结尾折叠高度回落时，5px 的自定义滚动条
       出现又消失，内容宽当场变 5px —— 每一条折行全部重排，肉眼就是「整体横抖一下」
       （2026-11-15 抖动治理）。常驻之后宽度自始至终只有一个值。 */
    scrollbar-gutter: stable;
    min-height: 0;
    width: 100%;
    /* 底部这段留白 = 流式吐字时正文和输入框之间的距离（2026-11-01 用户：贴太紧，
       110 太宽，收 60）。有它才滚得「过底」：贴底时最后一行悬在底边上方一截，
       字超出一行就整体上顶；执行中那句俏皮状态也正好落在这段空间里。 */
    padding: 16px 18px 60px;
    /* 当前轮锚定的两个几何令牌（8pt 网格）：气泡上沿呼吸 24 / 让回的滚动量 20。
       只在这里定义一次，`.turn.turn-anchor` 引用，别在别处抄数字。 */
    --turn-anchor-breath: 24px;
    --turn-anchor-inset: 20px;
    /* 护栏由 `use:streamBody` 挂（一处，见 `$lib/streamBody`）—— 这个容器是 2026-10-27
       「加载后整体跳动」第一次踩到的那一处。 */
  }
  /* 内容限宽但别太窄：铺满中栏时一行太长没法读（用户 2026-10-20）。
     只作用于直接子元素（每一轮 / 引导区 / 输入框 / 空态）⇒ 滚动条留在中栏最右缘。
     ⚠️ `width: 100%` 不能省：容器是纵向 flex，`margin-inline: auto` 会吃掉交叉轴
     自由空间、**阻止默认拉伸** —— 少了它每轮就缩成 fit-content 居中，用户一句短话
     挤在中间、agent 回复一长才往两边撑开（2026-11-15 用户报的就是这个）。 */
  .chat-scroll > * {
    width: 100%;
    max-width: 900px;
    margin-inline: auto;
  }
  /* 排版只有一态（2026-11-16 用户拍板）：内容从顶往下自然排，空白留在下面。
     「贴底」只是滚动跟随（stick 管跟不跟），不再有「富余空间留在上面」的第二态 ——
     之前那套 `.glue`（margin-top:auto）连同它的满过记忆一起删了。 */
  .chat-scroll:not(.hero):not(.cli-full) > * {
    flex: 0 0 auto;
  }
  /* 「这条会话还没有内容」是一句提示、不是对话内容 ⇒ 不跟着贴底。 */
  .chat-scroll > .chat-empty:first-child {
    margin-top: 0;
  }
  /* 读历史的 loading：居中三点。`.chat-scroll > *` 限宽 900px 对它是无副作用的
     （flex 居中容器，宽度多少都居中）。 */
  .chat-empty {
    display: flex;
    align-items: center;
    justify-content: center;
    min-height: 320px;
  }
  /* ── 当前轮锚定：贴底 = 上一轮底边刚好退出视口 ──
     纯 CSS，不测量也不写 scrollTop：最后一轮撑到接近一屏，stick 照旧贴底，
     这一轮就自然占满剩下的空间；内容长过一屏时 min-height 自动失效 ⇒ 退回跟随。
     ⚠️ 两个令牌是一对，别单独动。无头浏览器实测 320 / 400 / 600 / 900px 窗口：
        · padding-top 24px = 提问气泡上沿的呼吸；
        · min-height 比满屏少 20px = 把多滚的那 20px 让回气泡，
          于是气泡上沿距视口顶 41px、上一轮底边 -3px（完全不可见）。
        撑满一屏就回到旧版的「气泡贴死 0px」，再少撑就会露出上一轮尾巴。 */
  .turn.turn-anchor {
    min-height: calc(100% - var(--turn-anchor-inset));
    padding-top: var(--turn-anchor-breath);
    box-sizing: border-box;
    transition:
      min-height var(--motion-base) var(--ease-out),
      padding-top var(--motion-base) var(--ease-out);
  }
  @media (prefers-reduced-motion: reduce) {
    .turn.turn-anchor {
      transition: none;
    }
  }
  
  /* ── 本机 CLI 会话 = 一个大终端占满中栏（2026-10-22 用户「点任务条目直接进终端」）──
     scroll 容器不再限宽 900px 居中、不再留 18px padding，终端从标题栏一路顶到底栏；
     内部滚动交还给 xterm 自己（chat-scroll 这条轴上没有别的内容可滚）。 */
  .chat-scroll.cli-full {
    padding: 0;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }
  .chat-scroll.cli-full > * {
    max-width: none;
    margin-inline: 0;
  }
  .cli-term {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
    position: relative; /* 给 loading 覆盖层定位 */
  }
  /* 拉起 CLI 终端的 loading 覆盖层：终端真出来有秒级空窗，别让人干等。
     圈和字走全局 `.loading-block`（components.css），这里只管「盖住整块」。 */
  .cli-term-loading {
    position: absolute;
    inset: 0;
    display: flex;
    align-items: center;
    justify-content: center;
    background: var(--color-surface-sunken);
    z-index: 10; /* 盖住还没连上 WS 的终端 */
  }
  .cli-term-loading :global(.loading-block) {
    /* 覆盖层已经居中，别让 140px 的 min-height 再撑出一块空 */
    min-height: 0;
  }
  /* 最后一条记录失败的红条：贴在终端上方、不遮挡终端（`flex: none` 不参与撑满）。 */
  .cli-fail {
    flex: none;
    display: flex;
    align-items: flex-start;
    gap: 6px;
    padding: 6px 10px;
    background: color-mix(in srgb, var(--color-danger) 10%, transparent);
    border-bottom: 1px solid color-mix(in srgb, var(--color-danger) 35%, transparent);
    color: var(--color-danger);
    font-size: 12px;
    line-height: 1.5;
  }
  .cli-fail :global(svg) {
    flex: none;
    margin-top: 2px;
  }
  /* 长文案（错误原文首行那种）要能换行，别撑出横向滚动 */
  .cli-fail span {
    min-width: 0;
    word-break: break-word;
  }
  /* 对话流里「失败且没有任何输出」的那一行（与上面那条红条同源，只是不贴终端边框）。 */
  .turn-fail {
    display: flex;
    align-items: flex-start;
    gap: 6px;
    margin: 2px 0;
    color: var(--color-danger);
    font-size: 12px;
    line-height: 1.5;
  }
  .turn-fail :global(svg) {
    flex: none;
    margin-top: 2px;
  }
  .turn-fail span {
    min-width: 0;
    word-break: break-word;
  }
  /* 手动停止 / 单轮超时：跟失败红条同一形状，只是中性色 —— 不是错误。 */
  .turn-stopped {
    display: flex;
    align-items: flex-start;
    gap: 6px;
    margin: 2px 0;
    color: var(--color-text-secondary);
    font-size: 12px;
    line-height: 1.5;
  }
  .turn-stopped :global(svg) {
    flex: none;
    margin-top: 2px;
  }
  .turn-stopped span {
    min-width: 0;
    word-break: break-word;
  }
  /* 中断轮：不是「用户主动停止」，也不是「跑失败」——独立一档，别再用灰字那套。
     带底色 + 左侧警示边 + 「已中断」徽标，扫一眼就能和上面的已停止区分开；
     只陈述事实，不给「重发」这类引导（用户 2026-11-24 反馈：要通用、简洁）。 */
  .turn-interrupted {
    display: flex;
    align-items: center;
    gap: 8px;
    margin: 6px 0;
    padding: 6px 9px;
    border: 1px solid color-mix(in srgb, var(--color-warning) 32%, transparent);
    border-left: 3px solid var(--color-warning);
    border-radius: 6px;
    background: color-mix(in srgb, var(--color-warning) 9%, transparent);
    font-size: 12px;
    line-height: 1.5;
  }
  .ti-badge {
    flex: none;
    padding: 1px 6px;
    border-radius: 999px;
    background: var(--color-warning);
    color: #fff;
    font-size: 11px;
  }
  .ti-text {
    min-width: 0;
    color: var(--color-text-primary);
    word-break: break-word;
  }
  /* 「这一轮少连了一套工具」（`turn.run.mcp_errors`）：告警色、左对齐、**不折进过程条** ——
     它是这一轮的**能力缺陷**，不是排版说明，所以不跟压缩的阶段横栏共用长相；
     但开合还是同一套（一行 + 点了才摊开原文，跟 `.at-sum` / `.ap-sum` 一个形状）。 */
  .turn-warn {
    align-self: stretch;
    display: flex;
    flex-direction: column;
    align-items: stretch;
    gap: 2px;
    min-width: 0;
    color: var(--color-warning);
  }
  .tw-sum {
    display: flex;
    align-items: center;
    gap: 6px;
    width: 100%;
    padding: 2px 0;
    border: none;
    background: transparent;
    font-family: inherit;
    font-size: var(--type-chat-label);
    font-weight: 500;
    color: inherit;
    text-align: left;
    cursor: pointer;
  }
  .tw-ico {
    flex: 0 0 auto;
    display: inline-flex;
  }
  .tw-body {
    padding-left: 18px;
    font-family: var(--font-mono);
    font-size: 11px;
    line-height: 1.6;
    color: var(--color-text-muted);
    white-space: pre-wrap;
    word-break: break-word;
  }
  /* 一句话的告警（「这一轮的过程没进会话链」）：跟可展开的 `.tw-sum` + `.tw-body`
     不是一个形状 —— 没有明细可摊，就是一句给用户看的人话。 */
  .tw-note {
    display: flex;
    align-items: flex-start;
    gap: 6px;
    font-family: var(--font-ui);
    font-size: 12px;
    line-height: 1.5;
    color: var(--color-warning);
  }
  .tw-note :global(svg) {
    flex: none;
    margin-top: 1px;
  }
  /* 终端本体吃满剩下的全部高度，别再用 240px / 40vh 的「对话流内嵌」口径。 */
  .cli-term > :global(.et) {
    flex: 1;
    min-height: 0;
    max-height: none;
    height: auto;
    resize: none;
    /* 完全贴合容器：padding 全收掉、边框全去掉（2026-10-22 用户：「中栏的CLI终端能完全贴合容器（撑满容器）现在还是留着padding」） */
    border: none;
    padding: 0;
  }
  /* xterm 的 FitAddon 按字符网格算宽度（容器 1200px / 字符 7.2px = 166.67 列取 166），
     右边会留几个像素的空白 —— 让它贴左别居中（2026-10-22 用户截图：右侧留缝）。 */
  .cli-term > :global(.et) :global(.xterm-screen) {
    margin-left: 0 !important;
    margin-right: auto !important;
  }
  .ce-title {
    font-size: 14px;
    color: var(--color-text-secondary);
  }

  /* ── 空会话引导区（2026-10-21 用户）──
     空态时 chat-scroll 变 column flex：引导区自己撑开居中，输入框（chat-foot）跟在它下面，
     两块一起「整体在中间」，而不是输入框死死贴底。有会话后 hero 撤掉，回到「上内容下输入」。 */
  .chat-scroll.hero {
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 0;
    /* 引导页居中：别带上正文那条底部留白（会把居中内容整体抬高半截） */
    padding-bottom: 16px;
  }

  .chat-scroll.hero > .hero-intro {
    flex: 0 0 auto;
    box-sizing: border-box;
    /* 与输入框同宽（680 + 左右各 20 内边距）：发丝线两端正好落在输入框两缘，
       上下成一封信的抬头，而不是悬在中间的一小段。 */
    width: min(720px, 100%);
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 12px;
    /* 底部留白只在这一处给，`.chat-foot.hero` 的 margin-top 保持 0。 */
    padding: 24px 20px 20px;
    text-align: center;
  }
  /* 空态的字标（2026-11-11 用户：上面那个标还是怪，换成有设计感的艺术字 ——「Projecty，」一行）。
     思路：**衬线体**。界面通篇是无衬线，这里用宋/明朝体的粗细对比把「字」本身做成图形；
     再加 0.12em 字距 —— 像在纸面上题的款。克制比花哨更像品牌：不加描边、不加立体、不加发光。
     2026-11-14 用户：「『Projecty』两个字的渐变，改用琥珀色主题色的渐变试试」——
     原来走的是墨色（text → 半透明 text），只有逗号一点琥珀；现在整块交给品牌色：
     浅金 → 琥珀 → 深琥珀，光斜着扫过纸面。两端都由 primary 混出来（提亮混白、压深混黑，
     不碰 text），所以明暗两套主题各自都停在可读区间里，浅色主题不会糊成一团奶油。 */
  .hero-wordmark {
    font-family:
      'Songti SC', 'STSong', 'Source Han Serif SC', 'Noto Serif CJK SC', 'Noto Serif SC',
      'SimSun', serif;
    font-size: 34px;
    font-weight: 600;
    line-height: 1.12;
    letter-spacing: 0.12em;
    /* 字距会在末尾多留一格 ⇒ 补回来，视觉上才是正中 */
    margin-right: -0.12em;
    /* 偏竖直的 166deg：两个字各自上下都有色差，又不至于一个金一个棕 */
    background: linear-gradient(
      166deg,
      color-mix(in srgb, var(--color-primary) 86%, #fff) 0%,
      var(--color-primary) 52%,
      color-mix(in srgb, var(--color-primary) 84%, #000) 100%
    );
    -webkit-background-clip: text;
    background-clip: text;
    -webkit-text-fill-color: transparent;
    animation: hero-copy-in 520ms var(--ease-out) 90ms backwards;
  }
  .hero-comma {
    /* 字标整块变琥珀后，逗号再吃品牌色就跟字糊成一片了 —— 反过来用墨色做句读上的顿点
       （暗色主题里 text 是奶油、浅色主题里是近黑，两边都是「比字更沉」的那一头）。 */
    color: var(--color-text);
    -webkit-text-fill-color: var(--color-text);
    opacity: 0.6;
    font-weight: 500;
    font-size: 0.92em;
    letter-spacing: 0;
  }
  /* 字标下的标语（2026-12-08 用户：空态不能只剩一行字标，补一句 slogan）。
     无衬线 + 弱化色，跟衬线琥珀字标拉开层次；限宽 30em 居中，避免在 720 容器里拉成一长条。 */
  .hero-slogan {
    color: var(--color-text-muted);
    font-size: 13.5px;
    line-height: 1.7;
    letter-spacing: 0.02em;
    max-width: 30em;
    margin: 0 auto;
    animation: hero-copy-in 520ms var(--ease-out) 180ms backwards;
  }
  @keyframes hero-copy-in {
    from { opacity: 0; transform: translateY(3px); }
    to { opacity: 1; transform: translateY(0); }
  }
  @media (prefers-reduced-motion: reduce) {
    .hero-wordmark,
    .hero-slogan {
      animation: none;
    }
  }
  /* 自动发起 / 人工发起的分界线：尺寸、颜色、两端细线的口径跟压缩分割
     (`CompactStage.svelte::.cs-rule`) 完全一致，只是没有可展开的摘要卡片。
     放在轮与轮之间，所以不吃 `.turn` 的 margin-bottom —— 自己留上下呼吸。 */
  .turn-boundary {
    align-self: stretch;
    width: 100%;
    min-width: 0;
    display: flex;
    align-items: center;
    gap: 10px;
    margin: 2px 0 12px;
  }
  .tb-line {
    flex: 1 1 auto;
    height: 1px;
    min-width: 12px;
    background: var(--color-border-weak);
  }
  .tb-tag {
    flex: 0 0 auto;
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: var(--type-chat-meta);
    line-height: 1.4;
    font-weight: 500;
    color: var(--color-text-muted);
    white-space: nowrap;
  }
  /* 进入无人值守那侧用主题色，跟发起气泡的盾牌标签同色；回到人工侧保持中性。 */
  .tb-tag.auto {
    color: var(--color-primary-strong);
  }

  /* 阅读节奏：轮内 14px、轮间 28px（4px 网格两级），让「上一轮结束、这一轮开始」
     不用靠读内容才能分清。2026-11-26 用户：长时办公时信息全挤在一起。 */
  .turn {
    display: flex;
    flex-direction: column;
    gap: 14px;
    margin-bottom: var(--space-chat-turn);
    /* 锚定过渡的起点：flex item 默认 min-height:auto，从 auto 到 calc() 插不了值。
       `flex: 0 0 auto` 下改成 0 不改动内容高度，只是把下限交还给 transition。 */
    min-height: 0;
  }
  /* 压缩的横栏、loading、摘要卡片都在 `CompactStage.svelte` —— 轮顶那条落库标记
     和轮内的阶段边界共用一副长相，这里不再留第二份样式。 */
  /* 终端轮：横向顶到 `.chat-scroll` 的内容区边（抵消它那 18px padding），
     让 CLI 终端在中栏里「撑满」而不是圈在 900px 中轴里浮一块（2026-10-22 用户）。
     里面的 `.msg-ai` 不再有横向束缚；终端自己的圆角/边线交给 ExecTerm 处理。 */
  .turn.term-full .msg-ai {
    margin-inline: -18px;
  }

  /* 自动发起的消息（无人值守 / 定时任务 / 群派活）：trigger.summary 就是「谁让助手
     干什么」，按对话气泡画在提问那一侧，文字完整换行（2026-11-26 用户：不要横幅、
     不要左侧画线、看全文）。跟用户气泡同侧但**不同身份**：虚线主题色边 + 淡底 +
     盾牌标签，既融进对话流又一眼能认出不是本人发的。 */
  .msg-auto-wrap {
    align-self: flex-end;
    max-width: 78%;
    display: flex;
  }
  .msg-auto {
    max-width: 100%;
    padding: 10px 14px;
    background: var(--color-primary-soft);
    border: 1px dashed var(--color-primary);
    border-radius: var(--radius-lg);
    color: var(--color-text);
    font-size: var(--type-chat-body);
    line-height: 1.6;
  }
  .ma-origin {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    margin-bottom: 6px;
    color: var(--color-primary);
    font-size: var(--type-chat-label);
    font-weight: 500;
  }
  .ma-summary {
    white-space: pre-wrap;
    word-break: break-word;
    user-select: text;
  }

  /* 用户消息 + 悬停操作条（时间 / 复制 / 撤回）。条子一直占位、只在 hover 时显形，
     这样浮出来时不把对话顶一下。 */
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
    padding: 10px 14px;
    background: var(--color-primary-soft);
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-lg);
    color: var(--color-text);
    /* 自己的话：和回答同字号，但 500 字重让它一眼和 agent 正文分开。 */
    font-size: var(--type-chat-body);
    line-height: 1.6;
    font-weight: 500;
    white-space: pre-wrap;
    word-break: break-word;
  }
  /* 插话气泡：用户在执行中补的一句话。跟提问同侧同底色，但**是一条独立消息** ——
     实线、正常内边距、行与行之间留开，不再缩成提问下面那枚虚线小标签
     （2026-11-09 用户：「被淹没在 agent 的执行过程里」）。 */
  .msg-steer-wrap {
    align-self: flex-end;
    max-width: 78%;
    display: flex;
    flex-direction: column;
    align-items: flex-end;
    gap: 3px;
    /* 夹在 agent 的过程/正文之间：上下各让开一点，读起来是「另一个人插了一句」 */
    margin: 10px 0;
  }
  .msg-steer {
    display: flex;
    align-items: baseline;
    gap: 8px;
    max-width: 100%;
    padding: 9px 14px;
    background: var(--color-primary-soft);
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-lg);
    border-top-right-radius: 4px;
    color: var(--color-text);
    font-size: var(--type-chat-body);
    line-height: 1.7;
    white-space: pre-wrap;
    word-break: break-word;
  }
  .ms-tag {
    flex: none;
    padding: 1px 5px;
    border-radius: 2px;
    background: color-mix(in srgb, var(--color-primary) 14%, transparent);
    font-family: var(--font-mono);
    font-size: 9.5px;
    letter-spacing: 0.08em;
    line-height: 1.6;
    color: var(--color-primary-strong);
  }
  .ms-text {
    white-space: pre-wrap;
  }
  .ms-state {
    font-size: 11px;
    color: var(--color-text-muted);
  }
  /* 附件 chip（气泡内）：跟输入框里那枚同一个长相 —— 20px 胶囊、淡描边、文件名 */
  .mu-atts {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
    margin-bottom: 4px;
  }
  /* 只有附件、没有正文时别在底下留一段空 */
  .mu-atts:last-child {
    margin-bottom: 0;
  }
  .mu-att {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    max-width: 220px;
    height: 20px;
    padding: 0 8px;
    border: 1px solid var(--color-border-weak);
    border-radius: 999px;
    background: var(--color-surface-sunken);
    color: var(--color-text-secondary);
    font-size: 11px;
    line-height: 1;
    cursor: default;
    transition: border-color var(--transition-fast), color var(--transition-fast);
  }
  .mu-att:hover {
    border-color: var(--color-primary);
    color: var(--color-text);
  }
  .mu-att-name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  /* 悬停操作条：透明但占位（不 display:none），只在 hover / 键盘聚焦时显形 */
  .msg-acts {
    display: flex;
    align-items: center;
    gap: 2px;
    height: 18px;
    font-size: var(--type-chat-meta);
    color: var(--color-text-muted);
    opacity: 0;
    pointer-events: none;
    transition: opacity var(--transition-fast);
  }
  /* 回复底部的诊断行：默认只露一枚极淡的「详情」入口 —— agent / 模型 / token / 时间
     都是排查才看的，不该每轮常驻占视线（2026-11-26 用户）。点开后 `.meta-shown`
     把那些字段铺在这一行里，仍不额外撑高。hover 时整行提亮，复制照旧 hover 浮出。
     ⚠️ 用户气泡那行仍整行 hover 才显形，不受这里影响。 */
  .msg-ai .msg-acts.ai-meta {
    gap: 10px;
    opacity: 1;
    pointer-events: auto;
  }
  /* 「详情」入口：不抢戏的低对比小字 + activity 图标 + 折叠箭头。整枚可点、键盘可达。 */
  .ma-meta-toggle {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    padding: 1px 4px;
    margin-left: -4px;
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--color-text-faint);
    font-size: var(--type-chat-meta);
    font-weight: 500;
    line-height: 1.4;
    cursor: pointer;
    user-select: none;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .ma-meta-toggle:hover:not(:disabled),
  .ma-meta-toggle:focus-visible {
    background: var(--color-hover);
    color: var(--color-text-secondary);
  }
  .msg-ai:hover .ma-meta-toggle {
    color: var(--color-text-muted);
  }
  .ma-usage {
    display: inline-flex;
    align-items: center;
    gap: 10px;
    min-width: 0;
    font-variant-numeric: tabular-nums;
    opacity: 0.85;
    /* 这是界面自带的一行标注，不是回复正文：别让它被框进「选中文字」里
       （框选正文时会连带选中，浮标还会把它当成助手说的话）。 */
    user-select: none;
  }
  /* 这一轮是哪个 agent 跑的：图标 + 短名（读落盘的 RunRecord.program，不读当前选中项）。 */
  .ma-agent {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    white-space: nowrap;
    opacity: 0.85;
    user-select: none;
  }
  /* 模型 id：太长（`anthropic/claude-sonnet-4-5` 这种）就在这一格里省略，别把整行撑开。 */
  .ma-usage .mu-model {
    display: inline-block;
    max-width: 260px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    opacity: 0.85;
  }
  /* 用量三格：图标当标签（↑ 输入 / ↻ 缓存 / ↓ 输出），数字紧挨着图标 ——
     不写「输入/输出」、不带括号（2026-11-15 用户），一行放得下就放。 */
  .ma-usage > .mu-in,
  .ma-usage > .mu-cache,
  .ma-usage > .mu-out {
    display: inline-flex;
    align-items: center;
    gap: 3px;
    white-space: nowrap;
  }
  /* 图标比数字淡一档：它是标签，不该跟数值抢注意力。 */
  .ma-usage > span :global(svg) {
    opacity: 0.6;
  }
  /* 缓存是输入里的一部分（复用的上文）⇒ 淡一档，别读成另外一笔。 */
  .ma-usage > .mu-cache {
    opacity: 0.7;
  }
  /* 时间 / 复制 / 错误：跟以前一样只在 hover / 键盘聚焦时浮出（占位，不顶高度）。 */
  .ma-hover {
    display: flex;
    align-items: center;
    gap: 2px;
    opacity: 0;
    pointer-events: none;
    transition: opacity var(--transition-fast);
  }
  .msg-ai:hover .ma-hover,
  .msg-ai:focus-within .ma-hover {
    opacity: 1;
    pointer-events: auto;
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
    /* 正文与下面的文件卡 / 元数据行之间要有明确断层，不能再是 6px 的同一坨。 */
    gap: 10px;
  }
  /* 零输出的等待：用全站统一的米字星芒逐笔动画（Loading.svelte），不放文字。
     尺寸比行内 loading 大半档，让它在空白对话里看得见又不抢戏。 */
  .ai-wait {
    display: flex;
    align-items: center;
    min-height: 22px;
  }
  .ai-wait :global(.load-mark) {
    height: 22px;
  }
  .ai-wait :global(.load-mark svg) {
    width: 22px;
    height: 22px;
  }
  /* 执行中那句俏皮独白：固定一行（超出裁掉），换句时高度不变 ⇒ 不会顶得内容抖一下。 */
  .ai-tail {
    font-size: 12px;
    line-height: 1.4;
    color: var(--color-text-muted);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  /* 句首那枚图标跟这句话的意思配对（思考 / 翻资料 / 打字…），比纯文字更像「在干活」。 */
  .ai-tail-ico {
    display: inline-flex;
    vertical-align: -2px;
    margin-right: 4px;
    opacity: 0.8;
  }
  /* 句尾三个点依次亮起、依次暗下去（1.2s 一轮，每点错开 0.18s）。
     ⚠️ 所有新增动画都要在 `prefers-reduced-motion` 下早退（见 styles/desktop.css 的约定）。 */
  .ai-tail-dots i {
    font-style: normal;
    opacity: 0.18;
    animation: tail-dot 1.2s infinite;
  }
  .ai-tail-dots i + i {
    margin-left: 1px;
  }
  .ai-tail-dots i:nth-child(2) {
    animation-delay: 0.18s;
  }
  .ai-tail-dots i:nth-child(3) {
    animation-delay: 0.36s;
  }
  @keyframes tail-dot {
    0%,
    100% {
      opacity: 0.18;
    }
    40% {
      opacity: 1;
    }
  }
  @media (prefers-reduced-motion: reduce) {
    .ai-tail-dots i {
      animation: none;
      opacity: 0.6;
    }
  }

  /* 回答正文 = 阅读主角。字号 / 行高 / 段距都比过程档高一档，颜色用最高对比；
     限宽 760px 是给宽屏留的「一行不要太长」护栏，窄窗口自然回落到栏宽。
     2026-11-26 用户：长时办公时正文读不动，根因是正文和过程同档。 */
  .ai-text {
    align-self: stretch;
    max-width: 760px;
    font-size: var(--type-chat-body);
    line-height: var(--type-chat-body-lh);
    font-weight: 400;
    color: var(--color-text);
    word-break: break-word;
  }
  /* 字重节奏：正文 400 衬托，强调 600（不放到 700，那在小字号上是一坨黑）。
     ⚠️ 这些标签来自 `{@html}`，身上没有本组件的 scope 类 ⇒ 必须 :global。 */
  .ai-text :global(strong),
  .ai-text :global(b) { font-weight: 600; }
  /* markdown 渲染结果的基础排版在 `styles/desktop.css` 的 `.md-body`（全站一份，
     动态面板的评论正文也用它）；这里只留本频道自己的字号/行高/颜色。 */
  /* 一个 `.ai-text` 里可能连着标题 + 段落 + 列表：它们的块间距走 em 跟着正文档走。
     全局 `.md-body` 的 0.6em 是按 11px 动态卡定的，放正文里偏紧。同样都是
     `{@html}` 产物，必须 :global 才能命中（和 `mark.fnd` 那个坑同源）。 */
  .ai-text.md-body :global(p),
  .ai-text.md-body :global(ul),
  .ai-text.md-body :global(ol) { margin-bottom: 0.85em; }
  .ai-text.md-body :global(h1),
  .ai-text.md-body :global(h2),
  .ai-text.md-body :global(h3),
  .ai-text.md-body :global(h4),
  .ai-text.md-body :global(h5),
  .ai-text.md-body :global(h6) { margin: 1em 0 0.5em; }
  .ai-text.md-body :global(li) { margin: 0.25em 0; }

  /* 过程容器：执行中它就是普通的时间线（透明、无边框、不限高）；
     折起来以后才变成「左边一条竖线 + 一条折叠条」的外形。 */
  .ai-proc {
    align-self: stretch;
    min-width: 0;
  }
  .ai-proc.folded {
    border-left: 2px solid var(--color-border-strong);
    padding-left: 10px;
  }
  /* 折叠条标题：以前是 `<summary>`，现在自己画 `<button>` —— `<details>` 的收起是
     `display:none`，挂不上任何过渡，折叠那一下只能是硬跳。 */
  .ap-sum {
    display: flex;
    align-items: center;
    gap: 6px;
    width: 100%;
    padding: 2px 0;
    border: none;
    background: transparent;
    font-family: inherit;
    /* 过程标签：比正文小一档、字重 500（标签感），不靠更灰更糊来退让。 */
    font-size: var(--type-chat-label);
    font-weight: 500;
    color: var(--color-text-muted);
    text-align: left;
    cursor: pointer;
    user-select: none;
  }
  .ap-sum:hover {
    color: var(--color-text-secondary);
  }
  /* 开合**瞬时**，不做缓动：塌缩的 200ms 会有十几帧中间态和流式吐字抢滚动，
     正文跟着来回蠕动（2026-11-01 用户：去掉缓动后「内容完全不会动」）。
     瞬时塌一帧完成，浏览器把 scrollTop 夹到新底边 ⇒ 正在看的正文原地不动。
     ⚠️ `.ap-scroll` 必须 `min-height: 0` —— grid 子项默认最小高度是内容高度，
     不归零的话 `0fr` 撑不回去，收起就变成 0 高度但内容还在（看着像没折）。
     ⚠️ 只有**折起来**的时候才是 0fr；执行中恒为 1fr，否则过程会被自己裁掉。 */
  .ap-clip {
    display: grid;
    /* 隐式列默认按 max-content 撑，超长的一行（思考/命令）会把整块拉宽 ⇒ 中栏横滚。
       显式给一个可收缩的列，宽度永远跟着过程容器走。 */
    grid-template-columns: minmax(0, 1fr);
    grid-template-rows: 1fr;
  }
  .ai-proc.folded .ap-clip {
    grid-template-rows: 0fr;
  }
  .ai-proc.folded.open .ap-clip {
    grid-template-rows: 1fr;
  }
  .ap-scroll {
    min-height: 0;
    /* 同 `.at-scroll`：grid 子项默认 min-width:auto，长串会把轨道撑开。 */
    min-width: 0;
    overflow: hidden;
  }
  .ai-proc:not(.folded) .ap-scroll {
    overflow: visible;
  }
  .ap-ico {
    display: inline-flex;
    color: var(--color-text-muted);
  }
  .ap-body {
    margin-top: 6px;
    display: flex;
    flex-direction: column;
    gap: 4px;
    align-items: flex-start;
    /* 展开后整段过程限高，超了在里面滚，别把正文顶走 */
    max-height: 50vh;
    overflow-y: auto;
    /* 里面是**正在流的过程行**：护栏由 `use:streamBody` 挂（一处，见 `$lib/streamBody`）。 */
    min-width: 0;
    align-self: stretch;
  }
  /* 执行中：跟 `.ai-thread` 原来的排法一模一样（同间距、不限高、不内滚），
     这样「包进过程容器」这件事本身不会改变任何视觉。 */
  .ai-proc:not(.folded) .ap-body {
    margin-top: 0;
    gap: 7px;
    max-height: none;
    overflow: visible;
  }
  /* 收进过程条里的过渡正文：跟思考/工具一个频道（次要色、小一号），不抢最终正文 */
  .ai-proc.folded .ai-text {
    align-self: stretch;
    /* 收进过程条里的过渡正文属于「过程」档，不跟回答正文一起放大。 */
    max-width: none;
    font-size: var(--type-chat-label);
    line-height: 1.6;
    color: var(--color-text-secondary);
  }
  /* 执行中（还没折）的中间正文仍是正常字号，只是跟其它过程行一样左对齐拉伸 */
  .ai-proc:not(.folded) .ai-text {
    align-self: stretch;
  }
  /* 执行中的状态行（过程还没折起来时用；折起来以后 spinner 搬到折叠条标题上）。 */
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
  .ai-think {
    /* 思考和工具共用「过程行 + 原位详情」，折叠/展开都不再切换容器外形。 */
    align-self: stretch;
    min-width: 0;
  }
  /* 折叠标题：以前是 `<summary>`，现在自己画 `<button>`（`<details>` 的收起是
     `display:none`，挂不上过渡，折叠那一下只能是硬跳）。按钮默认带边框/底色/字体，逐个归零。 */
  .at-sum {
    display: flex;
    align-items: center;
    gap: 6px;
    width: 100%;
    padding: 2px 0;
    border: none;
    background: transparent;
    font-family: inherit;
    font-size: var(--type-chat-label);
    font-weight: 500;
    color: var(--color-text-muted);
    text-align: left;
    cursor: pointer;
    user-select: none;
  }
  .at-sum:hover {
    color: var(--color-text-secondary);
  }
  /* 只有标题、没有可展开正文的思考行：不装成可点的样子。 */
  .at-sum.static,
  .at-sum.static:hover {
    cursor: default;
    color: var(--color-text-muted);
  }
  .ai-think.flat .at-clip {
    display: none;
  }
  .ai-think.running .at-sum {
    color: var(--color-text-secondary);
  }
  /* 开合：展开（用户点的）走缓动，收起**瞬时** —— 过渡写在 `.open` 上，摘掉 class 那一刻
     没有过渡属性可用。这不只是为了好看：流式输出中塌下去的那一帧如果拖成十几帧，就会和
     吐字抢滚动（11-01 的实测）。现在没有「想完自动收」这一拍了，两个方向都由人点，规则不变。
     ⚠️ `.at-scroll` 必须 `min-height: 0` —— grid 子项默认最小高度是内容高度，
     不归零的话 `0fr` 撑不回去，收起就变成 0 高度但内容还在（看着像没折）。 */
  .at-clip {
    display: grid;
    /* 跟 `.ap-clip` 同一个坑：隐式列按内容撑宽，一整行长思考会把中栏推出横滚。 */
    grid-template-columns: minmax(0, 1fr);
    grid-template-rows: 0fr;
  }
  .ai-think.open .at-clip {
    grid-template-rows: 1fr;
    transition: grid-template-rows var(--motion-base) var(--ease-out);
  }
  .at-scroll {
    min-height: 0;
    min-width: 0;
    overflow: hidden;
  }
  .at-ico {
    display: inline-flex;
    color: var(--color-text-muted);
  }
  /* 一条回复里的稳定时间线：运行中、结束后都只是每个节点自己的开合。 */
  .ai-thread {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    /* 过程行之间仍紧凑（它们是日志），但正文段单独拉开 —— 原来所有行共用 7px，
       模型吐的每一段都贴在一起，就是「文字密集」的直接来源。 */
    gap: 7px;
    min-width: 0;
    align-self: stretch;
  }
  .ai-thread > .ai-text { align-self: stretch; }
  /* 相邻正文段之间 = 7px 基础 + 5px 补差 = 12px（一个正文行高的 0.5 倍）。
     只挑直接相邻的正文块，过程行之间不动，避免执行流被拉散。 */
  .ai-thread > .ai-text + .ai-text { margin-top: 5px; }
  .ai-thread > .ap-head { margin-bottom: 1px; }
  /* 收起时那行露出来的是**这段思考的第一行**（2026-11-05 用户：只显示「思考」两个字太干）：
     单行 + 超出省略，跟工具行的 `.t-hint` 同一个排法 —— 都不 `flex: 1`，
     箭头跟着内容走，短的一行不会把箭头甩到栏最右边（两条过程行对不齐就是这么来的）。
     行尾那枚展开箭头是全局一份的 `.proc-chev`（`styles/desktop.css`），这里不再定义。 */
  .at-head {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .at-spin {
    /* 12px = `.at-ico` 图标的盒：想完换图标这一行不横移（同 `.t-spin`）。 */
    flex: 0 0 auto;
    width: 12px;
    height: 12px;
    border-radius: 50%;
    border: 1.5px solid var(--color-border-strong);
    border-top-color: var(--color-primary);
    animation: spin 0.8s linear infinite;
  }
  .at-body {
    margin: 6px 0 2px 18px;
    font-size: 12.5px;
    line-height: 1.65;
    color: var(--color-text-secondary);
    white-space: pre-wrap;
    word-break: break-word;
    /* 一整行没有断点的长串（URL / JSON / 命令）也必须折，不能把中栏撑宽。
       `break-word` 在部分引擎里只当 `normal` 用，`anywhere` 才是兜底。 */
    overflow-wrap: anywhere;
    max-width: 100%;
    min-width: 0;
    /* 点开以后这一段给个上限，别一长篇把整屏顶满（2026-11-03 用户：这块容器偏高）；
       这里**只有一个口径**，别再按容器另写覆盖。收起时它整块不占地方：
       正在流的时候标题行说「思考中」，跑完才换成这段的第一行（`firstLine`）。 */
    max-height: 22vh;
    overflow-y: auto;
    /* 这块和标题行那小截都挂 `use:streamBody`（护栏 + 跟着最新内容滚，一处定义）。
       2026-11-04 用户报「执行中把思考展开，里面不停闪烁重排」，接着又报「带滚动的工具块
       一样重排」—— 根因见 `$lib/streamBody` 顶部：护栏以前是每块自己记得挂，漏了全漏。 */
  }
  /* 收在过程容器里的思考不再各自开内滚：整段过程只留外层一个滚动条，
     思考再长也跟着过程容器一起滚（2026-10-24 用户报「超出容器后不跟底」）。 */

  /* 工具行与思考共用轻量过程行。展开只增加下属详情，不把这一行变成卡片标题。 */
  .tool-row {
    align-self: flex-start;
    display: flex;
    /* 文本件（名称 / 命令 / 耗时 / 文件名）**共享一条基线**：这一行混着三种字号、
       两种字体，按盒居中各差半像素到一像素，小字号下就是肉眼可见的「一行字高低不齐」
       （2026-11-15 用户）。没有文字的件（图标 / spinner / 胶囊签 / 箭头）各自居中。 */
    align-items: baseline;
    gap: 6px;
    padding: 1px 0;
    font-size: 11.5px;
    color: var(--color-text-muted);
    max-width: 100%;
    min-width: 0;
  }
  .tool-item {
    display: flex;
    flex-direction: column;
    align-self: stretch;
    max-width: 100%;
    min-width: 0;
  }
  /* 子代理执行流：它不是一次原子工具调用，而是派出去的另一个 agent 跑完一整段
     工具 / 思考流。缩进 + 一条淡琥珀左边线（主色系 = 「另一个 agent 在干活」），
     跟普通工具行、跟同名分组那条灰线（`.tool-group-member`）都拉开层次
     （2026-11-16 用户：「样式特殊一点，可以缩进，不能和工具调用一样」）。
     整块 `.tool-item` 缩进，展开的详情一起进去 —— 视觉上归成一条完整的子执行流。 */
  .tool-item.sub {
    padding-left: 10px;
    border-left: 2px solid color-mix(in srgb, var(--color-primary) 50%, transparent);
  }
  .tool-row.running {
    color: var(--color-text-secondary);
  }
  .tool-row.err {
    color: var(--color-danger);
  }
  .t-ico {
    display: inline-flex;
    align-self: center;
    color: var(--color-text-muted);
  }
  .tool-row.err .t-ico {
    color: var(--color-danger);
  }
  .t-spin {
    /* 12px = `.t-ico` 图标的盒：跑完换图标这一行不横移 2px（抖动治理的一部分）。 */
    width: 12px;
    height: 12px;
    align-self: center;
    border-radius: 50%;
    border: 1.5px solid var(--color-border-strong);
    border-top-color: var(--color-primary);
    animation: spin 0.8s linear infinite;
    flex: 0 0 auto;
  }
  @keyframes spin {
    to {
      transform: rotate(360deg);
    }
  }
  .t-label {
    color: var(--color-text-secondary);
    font-weight: 500;
  }
  /* 连续同名调用的折叠签：×N + 一枚 chevron，点开逐条。默认低调（跟 hint 同层），
     hover/展开才上主色 —— 它是这一行里唯一的「还有更多」提示，不抢正文。
     `line-height: 1`：胶囊总高 17px，压不过文字行盒 —— 它中途出现时（第二个同名
     调用跑完、×N 长出来）整行高度不涨，下面的内容不跟着挪一下。 */
  .t-run {
    display: inline-flex;
    align-items: center;
    align-self: center;
    gap: 3px;
    flex: 0 0 auto;
    padding: 2px 7px;
    border: 1px solid var(--color-border-weak);
    border-radius: 999px;
    background: var(--color-surface);
    color: var(--color-text-muted);
    font-family: var(--font-mono);
    font-size: 11px;
    font-variant-numeric: tabular-nums;
    line-height: 1;
    cursor: pointer;
  }
  .t-run:hover,
  .t-run:focus-visible,
  .t-run.open {
    color: var(--color-primary);
    border-color: var(--color-primary);
  }
  /* chevron 用全局那个 CSS 三角形（宽高为 0），这里别覆写尺寸。 */
  /* 展开后的组员：略缩进 + 一条淡左边线，和头行在视觉上归成一组。
     ⚠️ 必须 `align-self: stretch`：容器（`.ap-body` / `.ai-thread`）是 `align-items:
     flex-start` 的纵向 flex，普通 div 会收缩成 fit-content —— 组里展开的参数 / 输出
     面板就只有「内容那么宽」，跟裸行（`.tool-item` 有 stretch）对不上（2026-11-15 用户：
     「命令的输出宽度不撑满」）；一个工具从裸行变组员（第二个同名调用跑完、分组生效）时
     宽度也会当场跳一下。拉伸到整列宽，两边一个形状。 */
  .tool-group-member {
    align-self: stretch;
    min-width: 0;
    margin-left: 13px;
    padding-left: 9px;
    border-left: 1px solid var(--color-border-weak);
  }
  /* 折叠着的那一行露出的**参数预览**（命令原文 / 任务短键 / 查询词…，后端 `tool_hint`）：
     等宽、淡字、单行省略 —— 只有中文名太干，但完整参数仍是点了才摊（2026-11-05 用户）。
     不 `flex: 1`：这一行是内容宽度，箭头跟着内容走，别飘到栏最右边（和思考行同一条规矩）。 */
  .t-hint {
    min-width: 0;
    max-width: 340px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-family: var(--font-mono);
    font-size: 11px;
    color: var(--color-text-muted);
  }
  /* 工具耗时：比 hint 更淡一档，等宽对齐 —— 它是诊断信息，不该像命令原文那样抢眼。 */
  .t-dur {
    flex: 0 0 auto;
    font-family: var(--font-mono);
    font-size: 10.5px;
    font-variant-numeric: tabular-nums;
    color: var(--color-text-faint);
  }
  /* 这一步带图的小签：唯一的「有东西可看」提示。用琥珀淡底跟输出的左边线同色系，
     不做成第二种卡片；点它去右栏工作区，不必先展开整行。 */
  .t-img {
    flex: 0 0 auto;
    align-self: center;
    display: inline-flex;
    align-items: center;
    gap: 3px;
    padding: 2px 6px;
    border: 1px solid color-mix(in srgb, var(--color-primary) 30%, transparent);
    border-radius: 999px;
    background: var(--color-primary-soft);
    color: var(--color-primary);
    font-size: 10.5px;
    /* 同 `.t-run`：压不过文字行盒，中途出现时整行高度不涨。 */
    line-height: 1;
    cursor: pointer;
  }
  .t-img:hover,
  .t-img:focus-visible {
    border-color: var(--color-primary);
  }
  .t-file {
    padding: 0;
    border: none;
    background: none;
    font-family: var(--font-mono);
    font-size: 11px;
    color: var(--color-text-secondary);
    cursor: pointer;
    max-width: 340px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .t-file:hover {
    color: var(--color-primary);
    text-decoration: underline;
  }
  .t-diff {
    display: inline-flex;
    align-items: center;
    align-self: center;
    gap: 3px;
    padding: 0 4px;
    border: none;
    background: none;
    font-family: var(--font-mono);
    font-size: 11px;
    /* 不再整枚统一绿色：+ 绿、− 红，一眼看出这次是加是删（2026-11-10 用户要的「+8/−3」） */
    color: var(--color-text-muted);
    cursor: pointer;
  }
  .t-diff .td-add {
    color: var(--color-success);
  }
  .t-diff .td-del {
    color: var(--color-danger);
  }
  .t-diff:hover {
    text-decoration: underline;
  }
  /* 就地展开的变更对比（图#4：行级 + 红/绿底，走 `renderDiffInline` 那套 `.dl`/`.rd` 上色） */
  .tool-diff {
    align-self: stretch;
    /* ⚠️ 必须 `flex: none`：过程块（`.ap-body`）是限高 50vh 的**纵向 flex**，而带
       `overflow: auto` 的 flex 子项自动最小尺寸是 0 —— 不加这一条，106 行的 diff 会被
       挤成只剩一行高（2026-11-10 用户截图）。高度交给下面的 `max-height`，不让它被压扁。 */
    flex: none;
    margin: 2px 0 0 0;
    padding: 6px 0;
    background: var(--color-surface-sunken);
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-md);
    overflow: auto;
    /* 一次大改动别把这一轮顶成几屏：超出在卡片内部滚（同动态面板的长正文口径） */
    max-height: 420px;
    overscroll-behavior: contain;
    font-family: var(--font-mono);
    font-size: 11px;
    line-height: 1.5;
  }
  /* `renderDiffInline` 的注入行上色素（跟 DiffPanel 同一套口径，注入内容必须 :global） */
  .tool-diff :global(.dl) {
    display: block;
    padding: 0 8px 0 0;
    white-space: pre;
  }
  .tool-diff :global(.dl-ln) {
    display: inline-block;
    width: 34px;
    min-width: 34px;
    padding-right: 8px;
    text-align: right;
    color: var(--color-text-muted);
    opacity: 0.55;
    user-select: none;
  }
  .tool-diff :global(.dl-tx) {
    display: inline;
    white-space: pre;
  }
  .tool-diff :global(.d-add) {
    background: rgba(91, 185, 139, 0.14);
  }
  .tool-diff :global(.d-del) {
    background: rgba(235, 87, 87, 0.13);
  }
  .tool-diff :global(.d-hunk) {
    background: var(--color-surface-sunken);
    color: var(--color-primary);
  }
  .tool-diff :global(.d-hunk .dl-ln) {
    width: 0;
    min-width: 0;
    padding: 0;
  }
  /* 出错的工具行可点（标红 + 点击就地展开错误），行尾一枚「出错/收起」小签 */
  .tool-row.clickable {
    cursor: pointer;
  }
  .t-err-tag {
    margin-left: auto;
    font-size: 9.5px;
    color: var(--color-danger);
    white-space: nowrap;
  }
  /* 行尾那枚折叠箭头：没有文字，基线对齐会让它贴着基线坐（太低）；按盒居中又比文字的
     视觉中心高半截 —— 折中：居中后再压 1px，跟文字 x 高的中心对齐（2026-11-15 用户）。 */
  .tool-row > .proc-chev {
    align-self: center;
    transform: translateY(1px);
  }
  .tool-row > .proc-chev.down {
    transform: translateY(1px) rotate(90deg);
  }
  /* 详情从标题文字后方开始：用缩进表达归属，不给整段过程再套一层卡片。 */
  .tool-details {
    display: flex;
    flex-direction: column;
    gap: 8px;
    margin: 5px 0 2px 18px;
    min-width: 0;
  }
  /* 输入 / 输出 / 失败三档**只用样式分**（2026-11-05 用户：「参数、结果两个 label 不需要」）：
     输入 = 深底 + 中性左边线；输出 = 无底 + 主色左边线；失败 = 无底 + 告警色左边线和字。
     左边线都在同一列，扫一眼就知道哪块是喂进去的、哪块是换回来的。 */
  .tool-args-detail,
  .tool-result-detail,
  .tool-err-detail {
    align-self: stretch;
    margin: 0;
    padding: 7px 9px;
    border: 0;
    border-left: 2px solid var(--color-border-strong);
    border-radius: var(--radius-sm);
    font-family: var(--font-mono);
    font-size: 11px;
    line-height: 1.55;
    color: var(--color-text-secondary);
    white-space: pre-wrap;
    word-break: break-word;
    overflow-wrap: anywhere;
    max-height: 240px;
    overflow-y: auto;
  }
  .tool-args-detail {
    background: var(--color-surface-sunken);
  }
  .tool-result-detail {
    border-left-color: var(--color-primary);
    background: none;
  }
  .tool-err-detail {
    border-left-color: var(--color-danger);
    background: none;
    color: var(--color-danger);
    max-height: 180px;
  }
  /* `read_file` 读到图 / agent 自己截的图：这一步的**输出**就是那张图，
     不是一句「图片 xxx 已随本次工具结果提供」。沿用输出的写法（主色左边线、无底、
     不套卡片），只是把文字换成缩略图 —— 点一下去右栏工作区看完整尺寸。
     ⚠️ 上限钉死 168px：1440×900 的截图不缩会把整段回复顶到屏幕外。 */
  .tool-img {
    align-self: flex-start;
    display: block;
    max-width: min(100%, 380px);
    margin: 0;
    padding: 0 0 0 9px;
    border: 0;
    border-left: 2px solid var(--color-primary);
    background: none;
    line-height: 0;
    cursor: pointer;
  }
  .tool-img img {
    display: block;
    max-width: 100%;
    max-height: 168px;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-sm);
    /* 透明 PNG 在暗色主题里不至于糊进背景 */
    background: var(--color-surface-sunken);
    object-fit: contain;
    transition: border-color var(--transition-fast);
  }
  .tool-img:hover img {
    border-color: var(--color-primary);
  }
  .tool-img:focus-visible {
    outline: none;
    box-shadow: var(--color-focus-ring);
  }
  /* 生视频产物的可点入口：跟 `.tool-result-detail` 同一块面板里的一行，主色左边线。 */
  .tool-media-file {
    align-self: flex-start;
    display: inline-flex;
    align-items: center;
    gap: 6px;
    max-width: 100%;
    min-width: 0;
    margin: 0;
    padding: 4px 0 4px 9px;
    border: 0;
    border-left: 2px solid var(--color-primary);
    background: none;
    color: var(--color-text-secondary);
    font: inherit;
    font-size: 11.5px;
    overflow-wrap: anywhere;
    cursor: pointer;
  }
  .tool-media-file :global(svg) {
    flex: 0 0 auto;
    color: var(--color-primary);
  }
  .tool-media-file:hover {
    color: var(--color-text);
  }
  .tool-media-file:focus-visible {
    outline: none;
    box-shadow: var(--color-focus-ring);
  }
  .ai-raw {
    margin: 0;
    font-family: var(--font-mono);
    font-size: 12px;
    line-height: 1.5;
    color: var(--color-text-secondary);
    white-space: pre-wrap;
    word-break: break-word;
    overflow-wrap: anywhere;
  }

  /* 本轮改动清单（2026-10-22 用户：「每轮 agent 回复后把此轮修改的文件产物列出来，
     方便快速查看验收」）。低调 —— 一条淡分隔线 + 小字，别盖过正文。
     改文件多的时候列表自己滚（约 6 行），不把对话顶走。 */
  /* 变更卡片：汇总头（图标 + 已编辑 N 个文件 + 行数 + 撤销/审阅）+ 文件清单 */
  .tf-card {
    margin-top: 10px;
    border: 1px solid var(--color-border-weak);
    border-radius: 8px;
    background: var(--color-surface);
    overflow: hidden;
  }
  .tf-head {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 9px 12px;
    border-bottom: 1px solid var(--color-border-weak);
  }
  .tf-ico {
    flex: 0 0 auto;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 30px;
    height: 30px;
    border-radius: 7px;
    background: var(--color-surface-sunken);
    color: var(--color-text-secondary);
  }
  .tf-title {
    display: flex;
    flex-direction: column;
    gap: 1px;
    min-width: 0;
  }
  .tf-title-main {
    font-size: 12.5px;
    font-weight: 600;
    color: var(--color-text);
    white-space: nowrap;
  }
  .tf-nums {
    display: flex;
    gap: 6px;
    font-size: 11px;
  }
  .tf-head .tf-add,
  .tf-head .tf-del {
    font-size: 11px;
  }
  .tf-sp {
    flex: 1;
  }
  .tf-act {
    flex: 0 0 auto;
    height: 28px;
    padding: 0 12px;
    border: none;
    border-radius: 6px;
    background: transparent;
    color: var(--color-text-secondary);
    font-size: 12px;
    cursor: pointer;
    transition:
      background var(--transition-fast),
      color var(--transition-fast);
  }
  .tf-act:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .tf-act.primary {
    border: 1px solid var(--color-border);
    background: var(--color-surface-raised);
    color: var(--color-text);
  }
  .tf-act.primary:hover {
    border-color: var(--color-primary);
    color: var(--color-primary);
  }
  .tf-list {
    list-style: none;
    margin: 0;
    padding: 4px 6px 6px;
    /* 约 8 行（行高 16.5 + 上下 padding）—— 这张卡片是**摘要**不是清单全文，
       高过它就在里面滚；逐条细看走「审阅」进右栏的代码变更，那才是看全量的地方。
       （2026-11-14 用户：内容多时占视口面积太大。） */
    max-height: 150px;
    overflow-y: auto;
  }
  .tf-row {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 100%;
    padding: 2px 4px;
    border: none;
    border-radius: var(--radius-sm);
    background: none;
    color: var(--color-text-secondary);
    font-family: var(--font-mono);
    font-size: 11px;
    line-height: 1.5;
    text-align: left;
    cursor: pointer;
    transition: background var(--transition-fast);
  }
  .tf-row:hover {
    background: var(--color-hover);
  }
  /* 这一轮被删掉的文件：划掉只表示状态，**仍可点** —— 代码变更里有它整份被删的 diff。 */
  .tf-row.gone .tf-name {
    text-decoration: line-through;
    opacity: 0.55;
  }
  .tf-row.gone:hover .tf-name {
    opacity: 0.85;
  }
  .tf-name {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .tf-stat {
    flex: 0 0 auto;
    font-size: 10.5px;
    white-space: nowrap;
  }
  .tf-add {
    color: var(--color-success);
    font-weight: 400;
  }
  .tf-del {
    color: var(--color-danger);
    font-weight: 400;
  }
  .tf-bin {
    color: var(--color-text-muted);
    font-weight: 400;
  }

  /* 底部一摞：错误 / 后台 / 审批 / 输入框。与内容同一条中轴线，别一边宽一边窄 */
  .chat-foot {
    flex: 0 0 auto;
    display: flex;
    flex-direction: column;
    gap: 6px;
    width: 100%;
    max-width: 900px;
    margin-inline: auto;
    min-height: 0;
    /* 贴在输入框上沿的条要把「跟下一块的 gap + composer 上内边距」一起吃掉，
       底边才真贴住下一块：6 + 2 = 8 ⇒ 负 8；hero 的 gap 是 0 ⇒ 只吃 2。 */
    --stack-gap: 6px;
    --stack-underlap: calc(-1 * (var(--stack-gap) + 2px));
  }
  /* 审批条压在框体顶边上 ⇒ 输入框上面两个圆角抹平，二者看起来是一块 */
  .chat-foot.has-ap :global(.c-box) {
    border-top-left-radius: 0;
    border-top-right-radius: 0;
  }
  /* AI 生成内容提示（2026-10-24 用户）：有对话内容时挂在输入框正下方。
     一句轻说明就够，别加底色/描边抢输入区的注意力。 */
  .ai-disclaimer {
    /* 高度常驻（= 一行字 + 跟 .chat-foot 的 gap），显隐只切透明度 ⇒ 出现/消失都不顶布局 */
    height: 17px;
    margin-top: -6px;
    padding: 0 6px;
    text-align: center;
    font-size: 11px;
    line-height: 17px;
    color: var(--color-text-faint);
    opacity: 0;
    transition: opacity var(--motion-slow) var(--ease-out);
    user-select: none;
  }
  .ai-disclaimer.shown {
    opacity: 1;
  }
  /* 空会话：输入框是 chat-scroll.hero 的第二个 flex 子项，紧跟引导区下面、限宽 680px ——
     引导区 + 输入框作为一个组合被 scroll 的 justify-content:center 整体居中。
     ⚠️ 别用 width:100%+max-width（会被 scroll 的 align-items:center 收缩 ⇒ 内容右对齐）；
        用固定目标宽 + min(100%, …) 兜窄屏，内部 composer 才能正常铺满、左对齐。
     2026-10-21 用户：输入框偏小、跟 logo 不协调 ⇒ 加宽到 680、输入区更高（min-height 3.2em）。 */
  .chat-foot.hero {
    flex: 0 0 auto;
    width: min(680px, 100%);
    /* 2026-10-22 用户：「logo 和 slogan 离输入框近一点」——
       slogan 到提示的距离改由 `.hero` 的 padding-bottom 一处给，这里归零，
       别两处叠加（原来 8 + 8 = 16px）。 */
    margin-top: 0;
    align-self: center;
    text-align: left;
    /* 输入框上方那条轮播提示已经撤掉（2026-11-11）⇒ 这层只剩输入框（error / 审批条都不渲染，
       后台条只在有任务时才有），gap 归零。 */
    gap: 0;
    /* hero 的 gap 是 0，条只吃 composer 上内边距这 2px（见 `.chat-foot` 上的同名变量） */
    --stack-gap: 0px;
  }
  .chat-foot.hero :global(.c-input) {
    text-align: left;
    font-size: 14px;
    /* 2026-10-22 用户：「这个输入框 c-input 的 padding 请帮我去掉」——
       之前这里是 `padding: 8px 4px 2px`（把文字往下沉），空会话那份输入框看着比
       中栏的那份松一圈。现在两边一样：不留内边距，高度由行高自然给（正好一行）。 */
    padding: 0;
    /* 2026-10-22 用户：「输入框的高度高一些」—— 上轮为了去 padding 把它压成一行，
       现在给到**两行**高（14px × 1.55 × 2 = 3.1em）。文字自然落在第一行、下面留一行，
       跟常见聊天输入框一样；多行输入时正常往下长。
       ⚠️ 别为了「垂直居中」再把 padding 加回来 —— 上轮就是嫌那个 8px 顶部 padding 松。 */
    min-height: 3.1em;
  }
  .chat-foot.hero :global(.c-input.empty::before) {
    text-align: left;
  }
  .c-error {
    margin: 0 16px;
    padding: 6px 10px;
    background: var(--color-surface-sunken);
    border-left: 2px solid var(--color-danger);
    border-radius: var(--radius-sm);
    font-size: 12px;
    color: var(--color-danger);
  }
</style>
