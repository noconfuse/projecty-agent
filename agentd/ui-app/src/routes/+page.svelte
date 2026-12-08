<script lang="ts">
  import { onMount, untrack } from 'svelte';
  import { fade } from 'svelte/transition';
  import { cfg, activeConnection, rightTabs, loadConfig, loadClients, closeTab, openTab, switchRightScope, onboarding } from '$lib/stores/app.svelte';
  import { chat, loadThreads, newThread, startFeedAutoOpen, activeWorkdir } from '$lib/stores/chat.svelte';
  import { pollRunning, resumeStream } from '$lib/stores/chatStream.svelte';
  import { layout, dragging, layoutPin, registerPinHost, toggleLeft, toggleRight, toggleRightMax, dragHandle, CENTER_MIN, RIGHT_MIN } from '$lib/stores/layout.svelte';
  import { openSettings } from '$lib/stores/settings.svelte';
  import { portal } from '$lib/popover';
  import ConnectionSetupModal from '$lib/components/ConnectionSetupModal.svelte';
  import OnboardingWizard from '$lib/components/OnboardingWizard.svelte';
  import DialogHost from '$lib/components/DialogHost.svelte';
  import ToastHost from '$lib/components/ToastHost.svelte';
  import UpdateNotice from '$lib/components/UpdateNotice.svelte';
  import DecompositionModal from '$lib/components/DecompositionModal.svelte';
  import ConnectionMenu from '$lib/components/ConnectionMenu.svelte';
  import SettingsModal from '$lib/components/SettingsModal.svelte';
  import ThreadList from '$lib/components/ThreadList.svelte';
  import NotificationBell from '$lib/components/NotificationBell.svelte';
  import UnattendedHub from '$lib/components/UnattendedHub.svelte';
  import TasksPanel from '$lib/components/TasksPanel.svelte';
  import TaskDocPanel from '$lib/components/TaskDocPanel.svelte';
  import PendingChip from '$lib/components/PendingChip.svelte';
  import RunChip from '$lib/components/RunChip.svelte';
  import ChatPanel from '$lib/components/ChatPanel.svelte';
  import BotChatPanel from '$lib/components/BotChatPanel.svelte';
  import BotsHub from '$lib/components/BotsHub.svelte';
  import SkillsHub from '$lib/components/SkillsHub.svelte';
  import WorkbenchOverview from '$lib/components/WorkbenchOverview.svelte';
  import BackgroundLogPanel from '$lib/components/BackgroundLogPanel.svelte';
  import SubagentPanel from '$lib/components/SubagentPanel.svelte';
  import {
    centerView,
    showChat,
    showBotsHub,
    showSkillsHub,
    startImPolling,
    stopImPolling,
    startJobsPolling,
    stopJobsPolling,
    botSel,
    cronSel,
    runView
  } from '$lib/stores/bots.svelte';
  import CloudChangePanel from '$lib/components/CloudChangePanel.svelte';
  import DiffPanel from '$lib/components/DiffPanel.svelte';
  import FeedPanel from '$lib/components/FeedPanel.svelte';
  import ProjectsPanel from '$lib/components/ProjectsPanel.svelte';
  import WikiPanel from '$lib/components/WikiPanel.svelte';
  import FilePanel from '$lib/components/FilePanel.svelte';
  import BrowserPanel from '$lib/components/BrowserPanel.svelte';
  import TermPanel from '$lib/components/TermPanel.svelte';
  import Icon from '$lib/components/Icon.svelte';
  import BotConfigPanel from '$lib/components/BotConfigPanel.svelte';
  import SchedulePanel from '$lib/components/SchedulePanel.svelte';
  import SearchPalette from '$lib/components/SearchPalette.svelte';
  import WebDocOverlay from '$lib/components/WebDocOverlay.svelte';
  import WikiAttachmentModal from '$lib/components/WikiAttachmentModal.svelte';
  import ThemeMenu from '$lib/components/ThemeMenu.svelte';
  import DiagnosticsPanel from '$lib/components/DiagnosticsPanel.svelte';
  import { initTheme } from '$lib/stores/theme.svelte';
  import { openPalette, togglePalette } from '$lib/stores/search.svelte';
  import { diagnostics, openDiagnostics, closeDiagnostics } from '$lib/stores/diagnostics.svelte';
  import { isFullscreen, detectFullscreenBySize } from '$lib/stores/fullscreen.svelte';
  import { registerPoll } from '$lib/polling';
  import { startUpdateNoticePoll } from '$lib/stores/updateNotice.svelte';
  import { decomposition } from '$lib/stores/decomposition.svelte';

  // 常驻轮询统一走 `$lib/polling`（窗口不可见时全停，切回来错峰补一拍）。
  // 窗口宽度:右栏「最大化」要过渡到具体像素(px→px 才能插值)
  let vw = $state(typeof window !== 'undefined' ? window.innerWidth : 1280);
  // 是否全屏（mac 桌面窗口全屏时三色灯会被系统藏起、hover 才显示 —— 系统自带行为）。
  // 这时左栏给灯让的 84px 就空着了，折叠钮/顶行 icon 要顶回去（2026-10-21 用户：
  // 「全屏后原来给三色灯留的距离空着了，折叠钮没有移到前面去」）。
  // 状态收在 stores/fullscreen：mac 用后端的系统通知（权威），浏览器/Windows 用尺寸兜底。
  // 之前这里自己按 `innerWidth ≈ screen.width` 猜，外接屏/缩放下猜错 ⇒ 生产包 icon 不归位。
  // 诊断控制台打开时**从底部让出一条**（不是盖在界面上）—— 输入框、编辑器都还看得见。
  // `vw` 是依赖：窗口变矮时把高度重新夹到 80vh。
  const diagInset = $derived.by(() => {
    vw;
    if (!diagnostics.open) return 0;
    if (diagnostics.collapsed) return 34;
    return Math.min(diagnostics.height, Math.round(window.innerHeight * 0.8));
  });
  onMount(() => {
    // 主题 store 接管:app.html 首帧脚本设好 data-theme 后,这里读偏好(含「跟随系统」)
    // 并挂 matchMedia 监听。之后左栏底栏的 ThemeMenu 负责切换。
    initTheme();
    loadConfig();
    loadClients();
    // 「Projecty侧有数据变更 ⇒ 动态跳出来 / 写文档 ⇒ 浏览器打开文档」的盯梢（全局常驻，跟 FeedPanel 是否挂着无关）
    startFeedAutoOpen();
    // 左栏「定时任务」组常驻显示 ⇒ 任务列表也要常驻轮询（5s 一拍），跟状态轮询同寿命。
    startJobsPolling();
    // 左栏「机器人」组也要显示名字和在线状态 ⇒ 长连接状态同样常驻（以前只在 hub 里才拉，
    // 结果左栏一开始显示的是 app_id、状态永远是「未连接」）。
    startImPolling();
    // 5s 一拍：当前会话的轮询 + 左栏列表刷新（条目的「执行中」转圈、以及 CLI 终端右上角
    // 那颗状态标，都读 threads.live；quiet 模式拉失败不弹窗 —— 见 loadThreads）。
    const stopThreadPoll = registerPoll({
      id: 'app.threads',
      everyMs: 5000,
      // 老代码是「先等 5 秒」再拉；启动时的首屏由 `loadConfig` / 切连接那条路负责，
      // 这里别抢在配置还没读出来时发一次空连接请求。
      immediate: false,
      run: () => {
        pollRunning();
        void loadThreads(true);
      }
    });
    // 主界面「发现新版本」提示条：60s 一拍读 /api/version。后台只发现不安装，
    // 用户点提示条上的「更新」才真正换入（见 stores/updateNotice.svelte.ts）。
    const stopVersionPoll = startUpdateNoticePoll();
    const onResize = () => {
      vw = window.innerWidth;
      detectFullscreenBySize();
    };
    detectFullscreenBySize();
    window.addEventListener('resize', onResize);
    // 切回前台：正在跑的那条执行换一条干净的 SSE 连接（后台期间它会被节流 / 断掉，
    // 恢复时补的旧帧一帧一个全量重拉 ⇒ 卡死，见 `chat.svelte.ts::resumeStream`）。
    // ⚠️ 桌面窗口里切走再切回，WKWebView **不一定**翻 `visibilityState` —— `focus` 也要认。
    const onVisible = () => {
      if (document.visibilityState === 'visible') resumeStream();
    };
    document.addEventListener('visibilitychange', onVisible);
    window.addEventListener('focus', onVisible);

    // ⌘W / Ctrl+W：关闭右侧当前 tab（跟编辑器一样）。没有 tab 可关时不拦，留给系统默认行为
    // ⌘K / Ctrl+K：全局搜索面板（跟 VS Code / Raycast 一个键位）
    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'w' && rightTabs.activeId) {
        e.preventDefault();
        closeTab(rightTabs.activeId);
        return;
      }
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
        // 不拦的话有的浏览器/系统会拿它去聚焦地址栏
        e.preventDefault();
        togglePalette();
        return;
      }
      // ⌘⇧D / Ctrl+Shift+D：隐蔽诊断面板（打开才采样；再按一次关掉）。
      if ((e.metaKey || e.ctrlKey) && e.shiftKey && e.key.toLowerCase() === 'd') {
        e.preventDefault();
        if (diagnostics.open) closeDiagnostics();
        else openDiagnostics();
      }
    };
    window.addEventListener('keydown', onKey);
    return () => {
      stopThreadPoll();
      stopVersionPoll();
      stopJobsPolling();
      stopImPolling();
      window.removeEventListener('resize', onResize);
      document.removeEventListener('visibilitychange', onVisible);
      window.removeEventListener('focus', onVisible);
      window.removeEventListener('keydown', onKey);
    };
  });

  $effect(() => {
    if (activeConnection.name && cfg.data) {
      void loadThreads();
    }
  });

  const activeConn = $derived(cfg.data?.connection.find((c) => c.name === activeConnection.name) ?? null);

  // ── 右栏「+」/ 空状态共用的面板清单 ──
  // 单例(项目/知识库/动态/代码变更/任务)一份，多实例(终端/文件/浏览器)可多开。
  // ⚠️ 云端变更**不在这里**（2026-11-23 用户）：它不是用户主动开的常驻面板，是授权卡上
  //    点「查看」临时开的预览 tab（入口只在 ApprovalBar::openCloudChange）。放进清单会让人
  //    以为它跟项目/动态一样能随时点开，但没人派活时根本没有可看的内容。
  const PANEL_ITEMS: {
    kind: 'diff' | 'feed' | 'projects' | 'wiki' | 'tasks' | 'term' | 'files' | 'browser' | 'cloud_change';
    label: string;
    icon: 'code' | 'activity' | 'check' | 'grid' | 'terminal' | 'folder' | 'globe' | 'file' | 'todo';
  }[] = [
    { kind: 'projects', label: '项目', icon: 'grid' },
    { kind: 'wiki', label: '知识库', icon: 'file' },
    { kind: 'tasks', label: '任务', icon: 'todo' },
    { kind: 'feed', label: '动态', icon: 'activity' },
    { kind: 'diff', label: '代码变更', icon: 'code' },
    { kind: 'term', label: '终端', icon: 'terminal' },
    { kind: 'files', label: '工作区', icon: 'folder' },
    { kind: 'browser', label: '浏览器', icon: 'globe' }
  ];
  const PANEL_LABEL = Object.fromEntries(PANEL_ITEMS.map((p) => [p.kind, p.label])) as Record<
    string,
    string
  >;
  let addMenuOpen = $state(false);
  let addBtn = $state<HTMLButtonElement | undefined>();
  let addMenuStyle = $state('');

  function toggleAdd() {
    if (!addMenuOpen && addBtn) {
      const r = addBtn.getBoundingClientRect();
      // 右栏贴屏幕右边，菜单要往左收，别探出屏幕外
      addMenuStyle = `left:${Math.max(8, Math.min(r.right - 132, window.innerWidth - 140))}px; top:${r.bottom + 4}px;`;
    }
    addMenuOpen = !addMenuOpen;
  }

  function openPanel(kind: 'diff' | 'feed' | 'projects' | 'wiki' | 'tasks' | 'term' | 'files' | 'browser' | 'cloud_change') {
    addMenuOpen = false;
    // 单例:已经开着就只切过去,不再新建
    if (kind === 'diff' || kind === 'feed' || kind === 'projects' || kind === 'wiki' || kind === 'tasks' || kind === 'cloud_change') {
      const exist = rightTabs.tabs.find((t) => t.kind === kind);
      if (exist) {
        rightTabs.activeId = exist.id;
        return;
      }
      openTab({ id: kind, kind, label: PANEL_LABEL[kind] });
      return;
    }
    const n = rightTabs.tabs.filter((t) => t.kind === kind).length;
    openTab({
      id: `${kind}-${Date.now()}`,
      kind,
      label: n > 0 ? `${PANEL_LABEL[kind]} ${n + 1}` : PANEL_LABEL[kind],
      // ⚠️ 只有终端要 payload(**连接名**);文件面板的 payload 是「初始文件相对路径」,
      // 从「+」空开时**别塞东西** —— 2026-10-21 前这里塞的是 workdir 绝对路径,
      // FilePanel 拿它当文件去 /api/fs/read ⇒ 400「只接受相对路径」(用户报)。
      payload: kind === 'term' ? (activeConnection.name ?? '') : ''
    });
  }

  // 右栏跟着**工作目录**走，不跟会话走：终端 / 文件 / 浏览器都是「这个目录」的资源 ——
  // 一个项目一条终端才是对的；按会话分的话，来回切会话就一直在重开 shell、重载页面。
  // 目录（+ 连接）变了才换一整套 tab，同一目录下的几条会话共用同一套。
  // ⚠️ 用 `$effect.pre`：普通 `$effect` 在这一帧 DOM 更新**之后**才跑，会先闪一下上一个目录的面板。
  // ⚠️ `untrack`：`switchRightScope` 内部要读 `rightTabs.scope`（判等），不 untrack 的话这个
  //    effect 会把自己写的那个值当依赖 ⇒ 换完又跑一遍（虽然第二次就 early-return，但没必要）。
  $effect.pre(() => {
    const key = `${activeConnection.name}\u0000${activeWorkdir()}`;
    const thread = chat.selectedId ?? '';
    untrack(() => switchRightScope(key, thread));
  });

  // ── 右栏 tab 挤压策略（用户 2026-10-20：像浏览器 tab 一样）──
  // tab 多了不能把右侧 icon 组顶出去 ⇒ ① 等比缩小（**纯 CSS**：`flex: 1 1 0` +
  // `min-width: 0`，label 省略号）；② hover 加宽（**纯 CSS**：`flex-grow` 从 1 → 2.2，
  // 数值可插值）；③ 实在太多 ⇒ 折叠（**ResizeObserver 真量**，不写死宽度）。
  //
  // ⚠️ 折叠是 CSS 唯一干不了的 —— CSS 不知道「几个 tab 放不下」。但**别写死**
  // `TAB_MIN_W` / `TAB_ROW_CHROME`（用户 2026-10-20：「右侧栏是可以拖动宽度缩放的，
  // 不要写死距离」）：用 ResizeObserver 量 tab 条的真实可用宽度，每个 tab 的真实
  // 最小内容宽度读 `scrollWidth`（label 不省略时的宽度），从左边折，激活的跳过。
  let rtTabsEl = $state<HTMLDivElement | null>(null);
  /// tab 条的真实可用宽度（ResizeObserver 写进来）。0 = 还没量过 ⇒ 先全显示。
  let rtTabsAvailW = $state(0);
  /// 每个 tab 的真实最小内容宽度，按 id 存。
  ///
  /// ⚠️ 这是**累积缓存**，不是每次重算的快照：被折进溢出菜单的 tab 已经不在 DOM
  /// 里（`.rt-tab-wrap` 只渲染 `tabLayout.visible`），量不到。若每次用当前 DOM 覆盖
  /// 整张表，折叠过的 tab 宽度会退化成 `?? 0`，下一轮「白送」位置、剩下的被压成
  /// 单字（2026-10-25 实测：7 个面板时 tab 只剩 `项` / `动` / `浏…`）。
  let tabMinWs = $state<Record<string, number>>({});

  // 量 tab 条：① 可用宽度（总宽 − 「+」/ icon 组 / 溢出按钮占位）② 每个 tab 的
  // **最小内容宽度** —— ⚠️ 不是 `scrollWidth`（那是「被 flex 压窄后」的宽度，会误判
  // 成「放得下」），是「label 不省略时」的宽度：把 tab 临时克隆成 `position:absolute;
  // flex:none; width:max-content` 的替身量（不进布局，不闪）。
  //
  // ⚠️ 触发时机：ResizeObserver 只 observe 容器 —— **新增 tab 时容器宽度不变** ⇒
  // 不会回调 ⇒ `tabMinWs` 缺新 tab（`?? 0`）⇒ `minTotal` 偏小 ⇒ 折叠永不触发。所以
  // 还要一个 `$effect` 依赖 `rightTabs.tabs`：tab 数量变了也重测。icon 组也一起
  // observe（铃铛未读数变化会改宽度，不重测 avail 就会差几个像素）。
  function measureTabs() {
    const el = rtTabsEl;
    if (!el) return;
    const chromeW =
      (el.querySelector<HTMLElement>('.rt-add')?.offsetWidth ?? 0) +
      (el.querySelector<HTMLElement>('.rt-icons')?.offsetWidth ?? 0) +
      (el.querySelector<HTMLElement>('.rt-overflow')?.offsetWidth ?? 0) +
      12; // 行内 padding + gap 余量
    rtTabsAvailW = Math.max(0, el.offsetWidth - chromeW);
    // ⚠️ 拖分栏条时本回调每帧都会触发，而下面的克隆测量**每个 tab 一次强制 reflow**
    //    （append → offsetWidth → remove）—— 拖动卡顿的主力。tab 的最小内容宽度
    //    **不随容器宽变**，拖动期间测它纯属白烧：跳过（tab 集合变化有独立触发点，
    //    见下面的 `$effect`），只更新上面那条可用宽度。
    if (dragging.active) return;
    const seen: Record<string, number> = {};
    for (const wrap of el.querySelectorAll<HTMLElement>('.rt-tab-wrap')) {
      const id = wrap.dataset.tabId ?? '';
      if (!id) continue;
      const clone = wrap.cloneNode(true) as HTMLElement;
      clone.style.cssText =
        'position:absolute;visibility:hidden;pointer-events:none;flex:none;width:max-content;min-width:0;';
      el.appendChild(clone);
      seen[id] = clone.offsetWidth;
      clone.remove();
    }
    // 已关掉的 tab 从缓存里剔除；折叠中的保留上次量到的宽度
    const alive = new Set(rightTabs.tabs.map((t) => t.id));
    const next: Record<string, number> = {};
    for (const [id, w] of Object.entries(tabMinWs)) {
      if (alive.has(id) && !(id in seen)) next[id] = w;
    }
    tabMinWs = { ...next, ...seen };
  }

  $effect(() => {
    const el = rtTabsEl;
    if (!el) return;
    const ro = new ResizeObserver(measureTabs);
    ro.observe(el);
    const icons = el.querySelector<HTMLElement>('.rt-icons');
    if (icons) ro.observe(icons);
    // ⚠️ 必须 untrack：measureTabs 会读 `tabMinWs`（缓存合并）又写它，
    // 在 effect 里同步读 ⇒ 自己写自己依赖 ⇒ `effect_update_depth_exceeded`。
    untrack(measureTabs); // 初次
    return () => ro.disconnect();
  });

  // tab 数量变化 ⇒ 等 DOM 渲染完再量一次（新 tab 进了 `tabMinWs`，折叠才可能触发）。
  $effect(() => {
    rightTabs.tabs.length; // 依赖：只关心数量
    rtTabsEl; // 等 bind:this 挂上
    const raf = requestAnimationFrame(measureTabs);
    return () => cancelAnimationFrame(raf);
  });

  /// 可见 tab + 折叠进溢出菜单的列表。纯 CSS 负责「缩小 + 省略号」，这里只管「折叠」。
  const tabLayout = $derived.by(() => {
    const tabs = rightTabs.tabs;
    if (!tabs.length) return { visible: [] as typeof tabs, overflow: [] as typeof tabs };
    // 还没量过 / 量不出来 ⇒ 先全显示（第一帧不闪折叠态）
    if (!rtTabsAvailW || !Object.keys(tabMinWs).length) {
      return { visible: tabs, overflow: [] as typeof tabs };
    }
    // 所有 tab 都压到「最小内容宽度」的总和 > 可用 ⇒ 要折叠（从左边折，激活的跳过）
    const minTotal = tabs.reduce((a, t) => a + (tabMinWs[t.id] ?? 0), 0);
    if (minTotal <= rtTabsAvailW) {
      return { visible: tabs, overflow: [] as typeof tabs };
    }
    // 从右往左收（左边先折），激活的跳过
    const activeId = rightTabs.activeId;
    const keepIdx = new Set<number>();
    let accW = 0;
    const activeIdx = tabs.findIndex((t) => t.id === activeId);
    if (activeIdx >= 0) {
      keepIdx.add(activeIdx);
      accW += tabMinWs[tabs[activeIdx].id] ?? 0;
    }
    for (let i = tabs.length - 1; i >= 0; i--) {
      if (keepIdx.has(i)) continue;
      const w = tabMinWs[tabs[i].id] ?? 0;
      if (accW + w <= rtTabsAvailW) {
        keepIdx.add(i);
        accW += w;
      }
      // 别 break：激活的那个可能在很靠左，它右边还能再塞几个小的
    }
    return {
      visible: tabs.filter((_, i) => keepIdx.has(i)),
      overflow: tabs.filter((_, i) => !keepIdx.has(i))
    };
  });

  /// 溢出菜单（「还有 N 个」按钮点开）
  let overflowOpen = $state(false);
  let overflowBtn = $state<HTMLButtonElement | null>(null);
  let overflowStyle = $state('');
  function toggleOverflow() {
    if (!overflowOpen && overflowBtn) {
      const r = overflowBtn.getBoundingClientRect();
      overflowStyle = `left:${Math.max(8, Math.min(r.right - 160, window.innerWidth - 168))}px; top:${r.bottom + 4}px;`;
    }
    overflowOpen = !overflowOpen;
  }

  // 左栏折叠 ⇒ 宽度归 0(内容宽度另由 .left-inner 钉住,收缩时被裁切而不是挤压变形)
  const leftW = $derived(layout.leftOpen ? layout.leftWidth : 0);
  // 右栏非最大化时的实际宽度：中栏至少留 CENTER_MIN。
  // ⚠️ 拖动时 dragHandle 已卡过上限，但窗口缩小 / 换到小屏时，localStorage 里存的宽右栏
  //    会被原样套上，中栏被挤到 300 以下（2026-10-25 用户 1435px 窗口里中栏只剩 274px）。
  //    所以渲染时按当前窗口再钳一次；只钳显示、不改持久化值，窗口变宽能还原。
  const rightOpenW = $derived.by(() => {
    const chrome = (layout.leftOpen ? layout.leftWidth + 1 : 0) + 1;
    const room = vw - chrome - CENTER_MIN;
    return Math.max(RIGHT_MIN, Math.min(layout.rightWidth, room));
  });
  // 右栏：收起 ⇒ 0；最大化 ⇒ 吃掉除左栏外的全部宽度；否则夹在「中栏最小宽」以内。
  // ⚠️ px↔auto 之间 CSS 插值不了,最大化必须算成具体像素(vw - 左栏宽 - 1)才有过渡
  const rightW = $derived(
    !layout.rightOpen
      ? 0
      : layout.rightMax
        ? Math.max(0, vw - (layout.leftOpen ? layout.leftWidth + 1 : 0))
        : rightOpenW
  );

  // ── 拖分栏条：内容钉住，松手落位 ──
  // 拖动改变的不只是被拖栏 —— 中栏盒子跟着伸缩，长对话流 / diff 里几千个文本盒
  // 每帧全部重新折行（Web Inspector 实测：单帧 ~2050 条 paint、layout 42ms、
  // composite 30–105ms，帧率掉到 8–15fps）。拖动中把各栏**内容**宽度钉在起点值：
  // 盒子照常伸缩、内容被裁切但不重排；松手（dragging.active 翻 false）一次性重排。
  // 快照在拖动开始的那一拍读 DOM —— effects 在微任务里跑，赶在第一帧的 rAF 应用之前。
  let centerEl = $state<HTMLElement | null>(null);
  let dragSnap = $state<{ center: number; side: number } | null>(null);
  // 折叠那一下要同步读中栏盒子的当前宽度做快照，先把节点注册给 store
  $effect(() => registerPinHost(centerEl));
  $effect(() => {
    if (!dragging.active) {
      dragSnap = null;
      return;
    }
    if (dragSnap) return; // 已钉住，别自己触发自己
    untrack(() => {
      dragSnap = {
        center: centerEl?.offsetWidth ?? 0,
        side: dragging.edge === 'left' ? (layout.leftOpen ? layout.leftWidth : 0) : rightW
      };
    });
  });

</script>

<div
  class="app"
  class:fullscreen={isFullscreen()}
  style="--diag-inset:{diagInset}px"
>
  <!-- 侧栏收起时:左上角悬浮展开按钮 -->
  {#if !layout.leftOpen}
    <button
      class="sidebar-trigger"
      onclick={toggleLeft}
      title="展开侧栏"
      aria-label="展开侧栏"
      transition:fade={{ duration: 140 }}
    >
      <Icon name="panel-left" size={16} />
    </button>
  {/if}

  <div class="main" class:no-anim={dragging.active} class:hub-mode={centerView.view !== 'chat'} class:rt-at-left-edge={!layout.leftOpen && layout.rightMax}>
    <!-- 左栏 -->
    <aside class="sidebar-left" style="width:{leftW}px" aria-hidden={!layout.leftOpen}>
      <div class="left-inner" style="width:{dragSnap && dragging.edge === 'left' ? dragSnap.side : layout.leftWidth}px">
        <!-- 1. 图标工具栏 -->
        <div class="left-tools">
          <button class="ghost" onclick={toggleLeft} title="收起侧栏" aria-label="收起侧栏">
            <Icon name="panel-left" size={15} />
          </button>
          <button class="ghost" onclick={openPalette} title="全局搜索 (⌘K)" aria-label="全局搜索">
            <Icon name="search" size={15} />
          </button>
          <!-- 运行中（全局）：所有连接正在跑什么 + 本机资源。跟「等你答」同一排、同一个理由 ——
               「谁在动」是**全进程**的事，不该被「当前选中哪条连接」藏起来（2026-11-04）。 -->
          <RunChip />
          <!-- 等你答（全局队列）：有东西在等才画。放这一排而不是右栏那组图标里 ——
               那组要「右栏开着 + 对话视图」才存在，而「在等人答」是**全进程**的事。 -->
          <PendingChip />
        </div>

        <!-- 2. 品牌：真 logo（dock 同款「木+点」），不是「朴」字 -->
        <div class="brand">
          <img class="brand-mark" src="/favicon.svg" alt="Projecty" />
          <span class="brand-name">Projecty Agent</span>
        </div>

        <!-- 3. 菜单：新建任务 / 自动化（轻量行，不重底色） -->
        <div class="left-menu">
          <button class="menu-item" onclick={() => { showChat(); newThread(); }}>
            <Icon name="plus" size={14} />
            <span>新建任务</span>
          </button>
          <button
            class="menu-item"
            class:on={centerView.view === 'botsHub' && !runView.bot}
            onclick={() => {
              runView.bot = '';
              showBotsHub();
            }}
          >
            <Icon name="bot" size={14} />
            <span>自动化</span>
          </button>
          <button
            class="menu-item"
            class:on={centerView.view === 'skillsHub'}
            onclick={() => {
              runView.bot = '';
              showSkillsHub();
            }}
          >
            <Icon name="wrench" size={14} />
            <span>技能 · 工具</span>
          </button>
        </div>

        <!-- 4. 任务列表（会话这个概念逐步被任务取代，列表保持常驻）
             ⚠️ 左栏不再有搜索框：搜索统一走 ⌘K 的全局面板（`SearchPalette`），
             那个既能搜任务也能搜机器人/定时任务/文件/命令。`ThreadList` 的 `q`
             属性留着（默认空串 = 不过滤），别的入口想局部过滤还能用。 -->
        <div class="left-list">
          <ThreadList />
        </div>

        <!-- 5. 底部操作栏 -->
        <div class="pane-foot">
          <ConnectionMenu />
          <button
            class="ghost"
            onclick={() => openSettings('model')}
            title="设置"
            aria-label="设置"
          >
            <Icon name="settings" size={15} />
          </button>
          <ThemeMenu />
        </div>
      </div>
    </aside>

    <div
      class="splitter"
      class:collapsed={!layout.leftOpen}
      use:dragHandle={'left'}
      role="separator"
      aria-orientation="vertical"
      aria-label="调整侧栏宽度"
    ></div>

    <!-- 内容区:对话（中栏+右栏面板区） / 自动化 hub / 技能 hub（后两个都占满左栏以外全部）。
         hub 模式下右栏用 CSS 藏掉而不是 {#if} 拆掉 —— 终端/浏览器面板在后台保活，切回来原样。
         ⚠️ **左栏一直在**（2026-10-26 用户：「你为什么要把我原来的左侧栏干掉」）：
            技能中心曾经改成盖住整窗的浮层，把任务列表也遮了 —— 那不是「单独界面」的意思。 -->
    <section class="center" bind:this={centerEl}>
      <!-- 新版本提示条：贴中栏顶部、所有中栏视图（对话 / hub / 群会话）都能看到。
           后台只发现不安装，更新入口只有这一条（用户点了才下载换入）。 -->
      <UpdateNotice />
      <!-- 拖分栏条时这个内衬的宽度被钉在拖动起点（dragSnap）：中栏盒子照常伸缩，
           但里面的对话流 / hub 不跟着逐帧重新折行 —— 那是拖动卡顿的主力
           （Web Inspector 实测单帧 ~2050 条 paint）。松手落位，一次性重排。 -->
      <div class="center-inner" style="width:{dragSnap ? `${dragSnap.center}px` : layoutPin.center ? `${layoutPin.center}px` : '100%'}">
      {#if centerView.view === 'overview'}
        <!-- 全局视图入口在左栏底部 ConnectionMenu；这里只占中栏，左栏任务列表照常常驻。 -->
        <WorkbenchOverview />
      {:else if centerView.view === 'skillsHub'}
        <SkillsHub />
      {:else if centerView.view === 'botsHub'}
        <BotsHub />
      {:else if runView.bot && runView.chatId}
        <!-- 群会话：另一种形式的会话（chat 视图模式，右栏面板区留着）—— 机器人的
             中栏就是这个群每一轮派活的对话流（过程行默认展开），不是普通对话流。 -->
        <BotChatPanel />
      {:else}
        <ChatPanel />
      {/if}
      </div>
    </section>

    <!-- 右栏收起时:右上角悬浮展开按钮（跟左栏那枚对称） -->
    {#if !layout.rightOpen}
      <button
        class="sidebar-trigger right"
        onclick={toggleRight}
        title="展开右栏"
        aria-label="展开右栏"
        transition:fade={{ duration: 140 }}
      >
        <Icon name="panel-right" size={16} />
      </button>
    {/if}

    <!-- 右栏:tab 区 -->
    <div
      class="splitter right"
      class:collapsed={layout.rightMax || !layout.rightOpen}
      use:dragHandle={'right'}
      role="separator"
      aria-orientation="vertical"
      aria-label="调整右栏宽度"
    ></div>
    <aside class="sidebar-right" style="width:{rightW}px" aria-hidden={!layout.rightOpen}>
      <div class="rt-inner" style="width:{layout.rightMax ? rightW : dragSnap && dragging.edge === 'right' ? dragSnap.side : rightOpenW}px">
      <div class="rt-tabs" role="tablist" bind:this={rtTabsEl}>
        <!-- 折叠入口（「还有 N 个」）放在**最左边**：折进去的是最早打开的那几个，
             入口就该守在它们原来的位置；右边的 tab 永远是最新的（2026-10-30 用户）。
             没有折叠时它绝对定位 + 隐身（不占位）—— 否则最后一枚 tab 和「+」之间
             会空出一条死带。量可用宽度时仍按它的真实宽度扣掉（见 measureTabs），
             免得「还有 N 个」一出现就把留下的 tab 再挤扁一截。 -->
        <button
          class="rt-overflow"
          class:empty={!tabLayout.overflow.length}
          bind:this={overflowBtn}
          onclick={toggleOverflow}
          title={tabLayout.overflow.length ? `还有 ${tabLayout.overflow.length} 个面板` : '打开面板'}
          aria-label={tabLayout.overflow.length
            ? `还有 ${tabLayout.overflow.length} 个面板`
            : '打开面板'}
          aria-haspopup="menu"
          aria-expanded={tabLayout.overflow.length > 0 && overflowOpen}
          tabindex={tabLayout.overflow.length ? 0 : -1}
        >
          <Icon name="chevron-down" size={12} />
          <span>{tabLayout.overflow.length}</span>
        </button>
        {#each tabLayout.visible as t (t.id)}
          <div class="rt-tab-wrap" class:active={rightTabs.activeId === t.id} data-tab-id={t.id}>
            <button
              class="rt-tab"
              role="tab"
              aria-selected={rightTabs.activeId === t.id}
              onclick={() => (rightTabs.activeId = t.id)}
              title={t.label}
            >
              <span class="rt-tab-label">{t.label}</span>
            </button>
            <button class="rt-tab-close" onclick={() => closeTab(t.id)} aria-label="关闭 {t.label}">
              <Icon name="close" size={12} />
            </button>
          </div>
        {/each}
        <button
          class="ghost sm rt-add"
          bind:this={addBtn}
          onclick={toggleAdd}
          title="打开面板"
          aria-label="打开面板"
        >
          <Icon name="plus" size={14} />
        </button>
        {#if overflowOpen && tabLayout.overflow.length}
          <div class="add-backdrop" use:portal onclick={() => (overflowOpen = false)} role="presentation"></div>
          <div class="add-menu" use:portal style={overflowStyle} role="menu">
            {#each tabLayout.overflow as t (t.id)}
              <button
                class="add-item"
                role="menuitem"
                onclick={() => {
                  overflowOpen = false;
                  rightTabs.activeId = t.id;
                }}
              >
                {t.label}
              </button>
            {/each}
          </div>
        {/if}
        {#if addMenuOpen}
          <div class="add-backdrop" use:portal onclick={() => (addMenuOpen = false)} role="presentation"></div>
          <div class="add-menu pj-in-pop" use:portal style={addMenuStyle} role="menu">
            {#each PANEL_ITEMS as p, i (p.kind)}
              {#if i === 5}
                <div class="add-sep"></div>
              {/if}
              <button class="add-item" role="menuitem" onclick={() => openPanel(p.kind)}>
                <span class="add-ico"><Icon name={p.icon} size={14} /></span>
                <span class="add-label">{p.label}</span>
              </button>
            {/each}
          </div>
        {/if}

        <!-- 右栏图标组（左→右）：无人值守 / 消息通知 / 放大 / 收起。
             ⚠️ 消息通知 2026-10-25 用户从「中栏 topbar」搬到这里（放最左边）：
                 它跟右栏的 tab 是同一类东西（「别处的信息」），归在一起更像一组。
             ⚠️ 任务 2026-11-18 从这组里撤掉，改成右栏一个普通 tab（跟知识库平级）——
                 它本来就是一批要看要管的列表，不是铃铛那种「随时瞄一眼」的角标。
             ⚠️ 但右栏一收起，这组图标就跟着被裁（`.sidebar-right` 宽 0）—— 所以**收起时改挂中栏**
                 （`ChatPanel` / `BotChatPanel` 的标题栏；hub 模式右栏是 display:none，
                 常挂在 `BotsHub` / `SkillsHub` 的标题栏）。四处**互斥**，同一时刻只有一个活着；
                 未读数 / 卡片 / 轮询都在 `stores/notify.svelte`，换位置不丢状态。 -->
        <span class="rt-icons">
          {#if layout.rightOpen && centerView.view === 'chat'}
            <UnattendedHub compact />
            <NotificationBell compact />
          {/if}
          <button
            class="ghost sm"
            onclick={toggleRightMax}
            title={layout.rightMax ? '还原' : '放大到全屏'}
            aria-label={layout.rightMax ? '还原右栏' : '放大右栏'}
          >
            <Icon name={layout.rightMax ? 'restore' : 'maximize'} size={14} />
          </button>
          <button
            class="ghost sm"
            onclick={toggleRight}
            title="收起右栏"
            aria-label="收起右栏"
          >
            <Icon name="panel-right" size={14} />
          </button>
        </span>
      </div>

      <div class="rt-body">
        {#if rightTabs.tabs.length === 0}
          <div class="rt-empty">
            <div class="re-index">
              <div class="re-cap">面板</div>
              <div class="re-list">
                {#each PANEL_ITEMS as p, i (p.kind)}
                  <button class="re-row" onclick={() => openPanel(p.kind)} title="打开{p.label}">
                    <span class="re-no">{String(i + 1).padStart(2, '0')}</span>
                    <span class="re-ico"><Icon name={p.icon} size={14} /></span>
                    <span class="re-label">{p.label}</span>
                    <span class="re-plus"><Icon name="plus" size={12} /></span>
                  </button>
                {/each}
              </div>
            </div>
          </div>
        {/if}
        <!-- ⚠️ `{#key rightTabs.tabs}`：右栏是**按会话**的一套 tab，切会话时整个容器
             重建 —— 只换数组不重建的话，id 相同的 tab（feed / diff / browser-<origin>）
             会被 Svelte 按 key 复用组件，iframe / xterm 就跨会话活下来了。 -->
        {#key rightTabs.tabs}
          {#each rightTabs.tabs as t (t.id)}
            <div class="rt-pane" class:visible={rightTabs.activeId === t.id}>
              {#if t.kind === 'cloud_change'}
                <CloudChangePanel active={rightTabs.activeId === t.id} payload={t.payload ?? ''} />
              {:else if t.kind === 'diff'}
                <DiffPanel active={rightTabs.activeId === t.id} payload={t.payload ?? ''} />
              {:else if t.kind === 'feed'}
                <FeedPanel active={rightTabs.activeId === t.id} />
              {:else if t.kind === 'projects'}
                <ProjectsPanel active={rightTabs.activeId === t.id} />
              {:else if t.kind === 'wiki'}
                <WikiPanel active={rightTabs.activeId === t.id} />
              {:else if t.kind === 'tasks'}
                <TasksPanel active={rightTabs.activeId === t.id} />
              {:else if t.kind === 'term'}
                <TermPanel connection={t.payload ?? ''} workdir={activeWorkdir()} active={rightTabs.activeId === t.id} />
              {:else if t.kind === 'bg'}
                <TermPanel bgId={t.payload ?? ''} workdir={activeWorkdir()} active={rightTabs.activeId === t.id} />
              {:else if t.kind === 'bglog'}
                <BackgroundLogPanel id={t.payload ?? ''} active={rightTabs.activeId === t.id} />
              {:else if t.kind === 'files'}
                <FilePanel active={rightTabs.activeId === t.id} initialFile={t.payload ?? ''} />
              {:else if t.kind === 'taskdoc'}
                <TaskDocPanel initialUrl={t.payload ?? ''} active={rightTabs.activeId === t.id} />
              {:else if t.kind === 'browser'}
                <BrowserPanel initialUrl={t.payload ?? ''} />
              {:else if t.kind === 'subagent'}
                <SubagentPanel runId={t.payload ?? ''} active={rightTabs.activeId === t.id} />
              {/if}
            </div>
          {/each}
        {/key}
      </div>
      </div>
    </aside>
  </div>
</div>

{#if onboarding.open}
  <OnboardingWizard />
{/if}
<ConnectionSetupModal />
<SettingsModal />
{#if decomposition.session && decomposition.open}
  {#key decomposition.session.approvalId}
    <DecompositionModal session={decomposition.session} />
  {/key}
{/if}
<!-- 自动化配置弹窗：**页面级**挂载（不在 BotsHub 里）——
     入口有两个：hub 的卡片底栏「配置」、群会话中栏顶栏的齿轮。hub 一进群会话就卸载了，
     挂它里面的话齿轮那条路就弹不出来（2026-10-25 用户报「点齿轮跳去了自动化界面」）。
     机器人配置：飞书 / 企微 / 钉钉共用 `BotConfigPanel` 一份，差异在平台描述符表里。 -->
{#if botSel.creating || botSel.appId !== null}
  <BotConfigPanel />
{/if}
{#if cronSel.creating || cronSel.id !== null}
  <SchedulePanel />
{/if}
<!-- 全局搜索面板（⌘K）：面板自己管开合，这里只把「开右栏面板 / 切主题」这两件
     只有页面才知道怎么做的事接进去。 -->
<SearchPalette />
<WebDocOverlay />
<!-- wiki 附件预览：页顶挂一次，走 agentd 的代理 + 工作区预览管线，不新开 tab。 -->
<WikiAttachmentModal />
<!-- 隐蔽诊断面板（⌘⇧D）：**按需挂载**，没打开就不轮询 —— 诊断不能变成新的负担。 -->
{#if diagnostics.open}
  <DiagnosticsPanel />
{/if}
<DialogHost />
<ToastHost />

<style>
  .app {
    position: relative; /* `.sidebar-trigger` 这类悬浮钮的定位基准 */
    display: flex;
    flex-direction: column;
    /* 诊断控制台打开时整体缩上去，不在界面上盖一层 */
    height: calc(100vh - var(--diag-inset, 0px));
    background: var(--color-bg);
    color: var(--color-text);
  }

  /* ── 侧栏收起时的悬浮展开按钮 ── */
  .sidebar-trigger {
    position: absolute;
    top: 6px;
    left: 6px;
    z-index: 10;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 28px;
    height: 28px;
    padding: 0;
    border: none;
    border-radius: 6px;
    background: transparent;
    color: var(--color-text-muted);
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .sidebar-trigger:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  /* 右栏那枚贴右上角 */
  .sidebar-trigger.right {
    left: auto;
    right: 6px;
  }
  /* mac 桌面窗口（隐藏标题栏 + 三色灯 inset (14,14)）下：
     左栏收起时这枚按钮在 (6, 6)，正好压在三色灯（x:14~66、y:14~26）上 —— 挪到灯右边。 */
  :global(html.plat-mac-projecty) .sidebar-trigger:not(.right) {
    left: 76px;
    top: 6px;
  }
  /* 全屏时三色灯被系统藏起（hover 才显示），灯区让位空出来 —— 折叠钮顶回最左（2026-10-21 用户：
     「全屏后给三色灯留的距离空着了，折叠钮没有移到前面去」）。 */
  :global(html.plat-mac-projecty) .app.fullscreen .sidebar-trigger:not(.right) {
    left: 6px;
  }

  /* 纯图标按钮 */
  .ghost {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 28px;
    height: 28px;
    padding: 0;
    border: none;
    border-radius: 6px;
    background: transparent;
    color: var(--color-text-muted);
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .ghost:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .ghost.sm {
    width: 24px;
    height: 24px;
  }

  /* ── 三栏 ── */
  .main {
    flex: 1;
    display: flex;
    min-height: 0;
    min-width: 0;
    overflow: hidden;
  }

  .sidebar-left {
    flex: 0 0 auto;
    overflow: hidden;
    background: var(--color-surface-sunken);
    transition: width var(--motion-slow) var(--ease-out);
  }
  /* ⚠️ 收起时必须把内容整块藏掉：`.left-tools` 有 84px 红绿灯让位 padding、`.left-new` 的
     「新建会话」按钮也带 padding，光把 aside 宽度收到 0 裁不掉这些 padding —— 它们会残留在
     红绿灯下面，跟左上角那枚「展开侧栏」悬浮钮、还有中栏标题叠在一起（2026-10-21 用户截图）。
     visibility 跟着宽度一起走（transition 同步），展开/收起都干净。 */
  .sidebar-left[aria-hidden='true'] .left-inner {
    visibility: hidden;
    /* 收起动画末段才让内容消失（先让宽度收下去再藏，避免一闪）；展开立刻回来。
       延迟必须和上面 .sidebar-left 的宽度过渡同一个令牌，否则藏着藏着会露出来。 */
    transition: visibility 0s linear var(--motion-slow);
  }
  .sidebar-left[aria-hidden='false'] .left-inner {
    visibility: visible;
    transition: none;
  }
  .left-inner {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
  }

  /* ⚠️ 必须是**纵向 flex 容器**：`.rt-tabs`(flex:0 0 auto) + `.rt-body`(flex:1,min-height:0)
     靠它才能分高度。少了 `display:flex` 时 `.rt-body` 高度算出来是 0 —— 面板全都渲进
     一个零高度的盒子，右栏看着永远是空的（空状态那行字靠 overflow 溢出来才勉强露头）。 */
  .sidebar-right {
    flex: 0 0 auto;
    display: flex;
    flex-direction: column;
    overflow: hidden;
    min-width: 0;
    background: var(--color-surface-sunken);
    transition: width var(--motion-slow) var(--ease-out);
  }

  /* 拖动中:关掉过渡,把手才跟手 */
  .main.no-anim .sidebar-left,
  .main.no-anim .sidebar-right,
  .main.no-anim .splitter {
    transition: none;
  }

  /* 分隔条:平时一条 1px 细线,悬停/拖动才显色 */
  .splitter {
    flex: 0 0 auto;
    width: 1px;
    position: relative;
    background: var(--color-border-weak);
    cursor: col-resize;
    transition: width var(--motion-slow) var(--ease-out), opacity var(--motion-fast) var(--ease-out);
    /* ⚠️ `no-drag`：mac 桌面窗口（无系统标题栏）整个 webview 都会被系统当窗口拖拽区，
       不标的话按住这条会先被系统抢走（拖整个窗口），我们的宽度调整拦不到。 */
    -webkit-app-region: no-drag;
    app-region: no-drag;
  }
  .splitter::after {
    content: '';
    position: absolute;
    top: 0;
    bottom: 0;
    left: -3px;
    right: -3px;
  }
  .splitter:hover,
  .splitter:active {
    background: var(--color-primary);
  }
  .splitter.collapsed {
    width: 0;
    opacity: 0;
    pointer-events: none;
  }

  /* ── 左栏内部 ── */
  /* 顶栏三行(图标工具栏 / 品牌 / 新建会话)统一抬到 40px 一条 ——
     之前 26px 按钮 + 2px 内边距叠在一起只有 ~33px，跟右栏 tab 行一样显薄。 */
  .left-tools {
    flex: 0 0 auto;
    display: flex;
    align-items: center;
    gap: 2px;
    height: 40px;
    padding: 0 6px;
  }
  /* mac 桌面窗口：给三色灯让位（灯区 ≈ 76px），并把这行当拖拽区 —
     系统标题栏透明之后，左栏第一行就是最顺手的拖窗位置。
     按钮自身必须 `no-drag`，否则点不动。 */
  :global(html.plat-mac-projecty) .left-tools {
    padding-left: 84px;
    -webkit-app-region: drag;
    app-region: drag;
  }
  /* 全屏时灯藏起来，左栏顶行 icon 顶回最左，不再空着 84px */
  :global(html.plat-mac-projecty) .app.fullscreen .left-tools {
    padding-left: 6px;
  }
  :global(html.plat-mac-projecty) .left-tools button,
  :global(html.plat-mac-projecty) .left-tools .ghost {
    -webkit-app-region: no-drag;
    app-region: no-drag;
  }

  .brand {
    flex: 0 0 auto;
    display: flex;
    align-items: center;
    gap: 10px;
    /* 品牌区抬高一点（40→56）：标和名都大一号，跟下面「新建会话」拉开，视觉不挤（2026-10-21 用户） */
    height: 56px;
    padding: 0 14px;
  }
  .brand-mark {
    display: block;
    width: 30px;
    height: 30px;
    flex: 0 0 auto;
  }
  .brand-name {
    font-size: 16px;
    font-weight: 600;
    letter-spacing: 0.2px;
    color: var(--color-text);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  /* 菜单：新建任务 / 机器人·定时任务 —— 轻量行（icon+文本，hover/选中才出底），
     不要重色块（2026-10-21 用户：「去掉比较重的背景」） */
  .left-menu {
    flex: 0 0 auto;
    display: flex;
    flex-direction: column;
    gap: 1px;
    padding: 0 8px 8px;
  }
  .menu-item {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 100%;
    height: 30px;
    padding: 0 8px;
    border: none;
    border-radius: var(--radius-md);
    background: transparent;
    color: var(--color-text-secondary);
    font-size: 12.5px;
    text-align: left;
    cursor: pointer;
    transition:
      background var(--transition-fast),
      color var(--transition-fast);
  }
  .menu-item:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .menu-item.on {
    background: var(--color-hover);
    color: var(--color-text);
    font-weight: 500;
  }

  /* hub 模式：右栏整块让位（CSS 隐藏而非拆 DOM，面板后台保活） */
  .main.hub-mode .splitter.right,
  .main.hub-mode .sidebar-right,
  .main.hub-mode .sidebar-trigger.right {
    display: none;
  }

  /* 任务列表：与上方菜单区用一条弱分界线隔开（左右内缩 8px 与菜单对齐），
     自身裁掉横向溢出，避免长内容把侧栏撑出横向滚动条 */
  .left-list {
    flex: 1;
    min-height: 0;
    min-width: 0;
    display: flex;
    flex-direction: column;
    overflow: hidden;
    border-top: 1px solid var(--color-border-weak);
    margin: 2px 8px 0;
    padding-top: 6px;
  }

  /* 底部操作栏:连接名 + 主题切换 */
  .pane-foot {
    flex: 0 0 auto;
    display: flex;
    align-items: center;
    gap: 4px;
    height: 46px;
    padding: 0 8px;
    border-top: 1px solid var(--color-border-weak);
  }

  /* ── 中栏 ── */
  .center {
    flex: 1 1 auto;
    display: flex;
    flex-direction: column;
    min-height: 0;
    min-width: 0;
    overflow: hidden;
    background: var(--color-bg);
  }
  /* 拖分栏条时的内容内衬：布局上必须完全透明（跟 .center 同一套 flex 列），
     只有拖动中才会被钉成具体像素宽（见 dragSnap）。 */
  .center-inner {
    flex: 1 1 auto;
    min-height: 0;
    min-width: 0;
    display: flex;
    flex-direction: column;
  }
  /* 视图切换（对话 ↔ 技能中心 ↔ 自动化）的入场：只在切换时挂载一次，所以直接挂在
     视图元素上——不给每个视图自己写一套。（.center-inner 是常驻内衬，动画不能挂它，
     不然切视图时不会重放。）
     关键帧来自 desktop.css ⑥。 */
  .center > .center-inner > :global(*) {
    /* ⚠️ fill 必须 `backwards`：`both` 会让这块内容区永久带上 `translate:0 0`，
       于是它成为所有 fixed 浮层（下拉菜单）的包含块 ⇒ 菜单整体偏到内容区左边距以外。 */
    animation: pj-view-in var(--motion-fast) var(--ease-out) backwards;
  }

  /* ── 右栏 tab ── */
  /* 跟左栏顶行对齐：一条 40px。之前 tab 只有 3px 7px 内边距，整行 ~24px  visibly 偏薄。 */
  .rt-tabs {
    position: relative; /* 折叠入口隐身时绝对定位，得有个定位祖先兜住 */
    display: flex;
    align-items: center;
    gap: 1px;
    min-height: 40px;
    padding: 0 4px 0 6px;
    flex: 0 0 auto;
    /* ⚠️ 不再 `overflow-x: auto` —— 用户 2026-10-20：tab 多了不能把 icon 组顶出去，
       要像浏览器 tab 一样「缩小 + 省略号 + 折叠」，不是横向滚。 */
    overflow: visible;
    min-width: 0;
    /* topbar 和下面的面板内容之间要有条线（跟中栏 `.chat-bar` 同一条口径） */
    border-bottom: 1px solid var(--color-border-weak);
    background: var(--color-surface-sunken);
  }
  /* mac 桌面窗口：右栏 tab 行也是拖拽区（tab 本身可点，得 no-drag） */
  :global(html.plat-mac-projecty) .rt-tabs {
    -webkit-app-region: drag;
    app-region: drag;
  }
  /* 右栏顶到窗口最左缘（左栏收起 + 右栏最大化）⇒ tab 行就是「最左那一行」。
     此时左上角必悬浮着「展开侧栏」钮（非 mac：left:6px、宽 28 ⇒ 占 6~34），tab 得避开。 */
  .main.rt-at-left-edge .rt-tabs {
    padding-left: 40px;
  }
  /* mac 下钮挪到三色灯右边（left:76px ⇒ 占到 104），让位要更多
     （2026-10-22 用户：「左侧栏和中栏都隐藏，右侧的 tab 和折叠按钮重叠」
     ——之前只让了灯的 84px，钮正压在 84~104 那段）。 */
  :global(html.plat-mac-projecty) .main.rt-at-left-edge .rt-tabs {
    padding-left: 110px;
  }
  /* 全屏时灯藏起来，钮顶回 left:6px（占 6~34）⇒ 只让钮的位置（跟 `.left-tools` 同一套） */
  :global(html.plat-mac-projecty) .app.fullscreen .main.rt-at-left-edge .rt-tabs {
    padding-left: 40px;
  }
  :global(html.plat-mac-projecty) .rt-tabs button,
  :global(html.plat-mac-projecty) .rt-tab-wrap,
  :global(html.plat-mac-projecty) .rt-icons {
    -webkit-app-region: no-drag;
    app-region: no-drag;
  }
  /* 右栏收起时：外层宽度过渡到 0，内层钉住原宽 ⇒ 被裁掉而不是挤压变形（同左栏） */
  .rt-inner {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    min-width: 0;
  }
  .rt-tab-wrap {
    display: inline-flex;
    align-items: center;
    border-radius: 5px;
    /* ⚠️ `flex: 0 1 auto` + `max-width`（用户 2026-10-20 报 bug：「关掉一些 tab，
       激活的越来越宽」—— `flex: 1 1 0` 的 grow=1 会把剩余空间**全吃掉**，3 个 tab
       平分 290px 每个 96px，关到 1 个就 290px）：
       - grow=0：**不拉宽**，宽度跟着内容走（label 自然宽，几个汉字就几格）；
       - shrink=1：tab 多到自然宽超出时才等比缩（`min-width: 0` 让 label 能缩出省略号）；
       - `max-width`：钉死上限，关到只剩 1 个也不会无限撑大。
       宽度**不由 JS 写死** —— 右栏拖宽/拖窄 shrink 自己算。 */
    flex: 0 1 auto;
    min-width: 0;
    max-width: 160px;
    /* hover 加宽（纯 CSS）：挤的时候（shrink 生效）hover 的那个 `flex-shrink: 0`
       —— 它不缩，别人继续缩 ⇒ 相对变宽。`flex-shrink` 数值可插值（0 ↔ 1），
       `transition` 平滑。⚠️ 别用 `transform: scaleX` —— 它会让 label 文字跟着
       横向拉伸变形。tab 少（没挤）时本来就看得全，不需要加宽。 */
    transition:
      background var(--transition-fast),
      flex-shrink var(--motion-base) var(--ease-out);
  }
  .rt-tab-wrap:hover {
    background: var(--color-hover);
    flex-shrink: 0;
  }
  .rt-tab-wrap.active {
    background: var(--color-surface-raised);
  }
  .rt-tab {
    display: inline-flex;
    align-items: center;
    flex: 1;
    min-width: 0;
    padding: 5px 9px;
    border: none;
    border-radius: 5px;
    background: transparent;
    color: var(--color-text-muted);
    font-size: 12.5px;
    cursor: pointer;
    white-space: nowrap;
    transition: color var(--transition-fast);
  }
  .rt-tab-label {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    min-width: 0;
  }
  .rt-tab-wrap.active .rt-tab,
  .rt-tab-wrap:hover .rt-tab {
    color: var(--color-text);
  }
  .rt-tab-close {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 20px;
    height: 20px;
    margin-right: 2px;
    border: none;
    border-radius: 4px;
    background: transparent;
    color: var(--color-text-muted);
    cursor: pointer;
    opacity: 0;
    flex: 0 0 auto;
    transition: opacity var(--transition-fast), background var(--transition-fast),
      color var(--transition-fast);
  }
  /* 折叠进溢出菜单的「还有 N 个」按钮：跟 tab 同一行高，别凸出来 */
  .rt-overflow {
    display: inline-flex;
    align-items: center;
    gap: 2px;
    flex: 0 0 auto;
    height: 26px;
    padding: 0 7px;
    border: none;
    border-radius: 5px;
    background: transparent;
    color: var(--color-text-muted);
    font-size: 11px;
    font-variant-numeric: tabular-nums;
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .rt-overflow:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  /* 没折叠时**完全退出布局**（绝对定位 + 隐身），不能在最后一枚 tab 和「+」之间
     留一条空带（2026-10-30 用户：「加号距离 tab 好远」）。
     ⚠️ 量可用宽度时仍按它的真实宽度扣掉（绝对定位照样有 offsetWidth，见 measureTabs）：
     预留是给「折叠状态」用的，不然「还有 N 个」一出现就把留下的 tab 再挤扁一截。 */
  .rt-overflow.empty {
    position: absolute;
    visibility: hidden;
    pointer-events: none;
  }
  /* 叉号常占位(避免 hover 时 tab 宽度跳动),只在悬停/选中时显出来 */
  .rt-tab-wrap:hover .rt-tab-close,
  .rt-tab-wrap.active .rt-tab-close {
    opacity: 1;
  }
  .rt-tab-close:hover {
    background: var(--color-press);
    color: var(--color-text);
  }
  /* 右栏图标组：消息通知 / 放大 / 收起，整组贴右缘 */
  .rt-icons {
    display: inline-flex;
    align-items: center;
    gap: 1px;
    margin-left: auto;
    flex: 0 0 auto;
  }

  /* 右栏「+」面板入口 */
  .rt-add {
    flex: 0 0 auto;
  }
  .add-backdrop {
    position: fixed;
    inset: 0;
    z-index: 1490;
  }
  .add-menu {
    position: fixed;
    min-width: 132px;
    padding: 4px;
    background: var(--color-surface-raised);
    border-radius: var(--radius-md);
    box-shadow: var(--shadow-popover);
    z-index: 1500;
  }
  .add-item {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 100%;
    padding: 6px 10px;
    border: none;
    border-radius: 5px;
    background: transparent;
    color: var(--color-text-secondary);
    font-size: 12.5px;
    text-align: left;
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .add-item:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  /* 图标跟空态索引（`.re-ico`）一个调子：常态略淡，hover 跟文字一起提亮 ——
     菜单里图标是「认路用的」，不该比选项本身更抢眼。 */
  .add-ico {
    flex: none;
    display: inline-flex;
    color: var(--color-text-muted);
    transition: color var(--transition-fast);
  }
  .add-item:hover .add-ico {
    color: var(--color-text-secondary);
  }
  .add-label {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .add-sep {
    height: 1px;
    margin: 4px 6px;
    background: var(--color-border-weak);
  }
  .rt-empty {
    position: absolute;
    inset: 0;
    display: flex;
    /* 索引是「菜单」不是海报：贴上缘排（原来垂直居中，900px 高窗口里飘在正中，
       2026-10-25 用户要求往上提）。 */
    align-items: flex-start;
    justify-content: center;
    padding: clamp(28px, 9vh, 72px) 16px 20px;
    overflow: auto;
  }
  /* 空态 = 一张「面板索引」：单列、行间发丝线、mono 编号（2026-10-25 用户：卡片墙太丑）。
     收口前是 2×N 的图标卡片墙 —— 每张卡一样大、一样重，扫过去不知道该点哪个；
     换成索引后，「右栏能开哪些面板」是一眼读完的一列，数量再涨也不会变成九宫格。 */
  .re-index {
    width: 100%;
    max-width: 252px;
  }
  .re-cap {
    padding: 0 8px 6px;
    font-family: var(--font-mono);
    font-size: 10px;
    letter-spacing: 0.16em;
    text-transform: uppercase;
    color: var(--color-text-faint);
  }
  .re-list {
    border-top: 1px solid var(--color-border-weak);
  }
  .re-row {
    display: flex;
    align-items: center;
    gap: 9px;
    width: 100%;
    height: 36px;
    padding: 0 8px;
    border: 0;
    border-bottom: 1px solid var(--color-border-weak);
    background: transparent;
    color: var(--color-text-secondary);
    font-size: 12.5px;
    text-align: left;
    cursor: pointer;
    transition:
      background-color var(--transition-fast),
      color var(--transition-fast);
  }
  .re-row:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .re-no {
    flex: none;
    width: 15px;
    font-family: var(--font-mono);
    font-size: 10px;
    font-variant-numeric: tabular-nums;
    color: var(--color-text-faint);
  }
  .re-ico {
    flex: none;
    display: inline-flex;
    color: var(--color-text-muted);
  }
  .re-row:hover .re-ico {
    color: var(--color-text-secondary);
  }
  .re-label {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .re-plus {
    flex: none;
    display: inline-flex;
    color: var(--color-text-faint);
    opacity: 0;
    transition: opacity var(--transition-fast);
  }
  .re-row:hover .re-plus,
  .re-row:focus-visible .re-plus {
    opacity: 1;
  }

  .rt-body {
    flex: 1;
    position: relative;
    min-height: 0;
  }
  .rt-pane {
    position: absolute;
    inset: 0;
    display: none;
    overflow: auto;
  }
  /* display:none → block 会让动画自己重播一遍，所以切 tab 就是一次纯淡入；
     面板内容不动位置，免得终端 / 编辑器看起来「跳」了一下。
     ⚠️ 用结构档（base，同 desktop.css 的 .pj-in-content）而不是反馈档：120ms 对
        一整栏内容来说太快，肉眼仍读成「啪」地一下（2026-11-15 用户）。 */
  .rt-pane.visible {
    display: block;
    animation: pj-fade-in var(--motion-base) var(--ease-out) backwards;
  }

  @media (prefers-reduced-motion: reduce) {
    .center > :global(*),
    .rt-pane.visible {
      animation: none;
    }
  }
</style>