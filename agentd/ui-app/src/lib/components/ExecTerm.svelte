<script lang="ts">
  // 中栏内嵌终端：跟着**这一轮执行自己的 PTY** 走（外部 CLI 会话，`RunRecord.terminal===true`）。
  //
  // 跟右栏 `TermPanel`（独立 shell）是两码事：这里连的是 `runner::spawn_run_pty`
  // 用 run_id 起的那条 PTY —— 就是用户选「本机 CLI」时真正在跑 agent 的那个进程。
  //
  // 协议（见 agentd/src/ui.rs::term_loop）：
  //   GET  /api/term/ws?token=&run_id=<run_id>   接上去（id 就是 run_id）
  //   WS  二进制帧 = 输出 / 输入（终端数据），文本帧 = 控制 JSON
  //       →{type:'reset'}  清屏，下一帧二进制是全量快照
  //       →{type:'exit'}   进程退出了（之后 socket 就关）
  //       ←{type:'resize', cols, rows}
  //
  // 三态（对齐旧版 ui/js/features/term.js 的口径）：
  //   · running/idle（终端还活着）⇒ 连 WS 实时收发，人点进去就能接管对话；
  //   · 已结束 ⇒ 按 run id 取一次落盘的 scrollback 原文（含 ANSI，`/api/runs/output`）
  //     静态回放，只看不输入。它**不在轮次记录里**，是这里现取的。
  //
  // ⚠️ 颜色走完整 16 色 ANSI 调色板（`themeOptions`，跟着应用主题亮暗），不开
  //    `allowTransparency`（开了 canvas 不画底色、靠下层透出会失控）—— 主题切换时重取一遍 theme。
  import { onMount, tick } from 'svelte';
  import { Terminal } from '@xterm/xterm';
  import { FitAddon } from '@xterm/addon-fit';
  import { WebLinksAddon } from '@xterm/addon-web-links';
  import { WebglAddon } from '@xterm/addon-webgl';
  import '@xterm/xterm/css/xterm.css';
  import { api, termWsUrl } from '$lib/api/client';
  import { pushError } from '$lib/stores/errors.svelte';
  import { acceptsTermDrag, dropToTerm } from '$lib/term-drop';
  import { patchTerminalIme } from '$lib/term-ime';
  import { TermPipe } from '$lib/term-pipe';
  import { createTermWriter } from '$lib/term-write';
  import { openExternalLink } from '$lib/external-link';
  import TermNotice from '$lib/components/TermNotice.svelte';
  import { attachSink } from '$lib/chips.svelte';

  import type { Snippet } from 'svelte';

  let {
    runId = '',
    termId = '',
    live = false,
    /// 桌面文件拖进来时往哪儿落（浏览器拿不到磁盘路径，只能先传到工作目录再打相对路径）。
    workdir = '',
    badge,
    onConnected,
    onError,
    /// 这块终端里的进程退了（含用户亲手 ctrl+c）。中栏那块 CLI 大终端传它 —— 父组件走
    /// 「点进这条会话」同一条路把 CLI 挂回来（2026-11-02 用户拍板 A：退出后光标停回 CLI
    /// 输入框接着聊）。对话流里逐轮那几块不传：那边退出是正常结局，静默转静态回放。
    onExit
  }: { runId?: string; termId?: string; live?: boolean; workdir?: string; badge?: Snippet; onConnected?: () => void; onError?: (msg: string) => void; onExit?: (auto: boolean) => void } = $props();

  // 连哪条 PTY：优先裸 PTY 的 `termId`（重开终端 = 裸 PTY，不落 RunRecord，2026-10-23）；
  // 没有就退回 `runId`（首次发起那条还活的 PTY 按 run_id 寻址）。
  const wsId = $derived(termId || runId);

  let host = $state<HTMLDivElement | null>(null);
  let err = $state<string | null>(null);
  let exited = $state(false);
  // 已结束那一轮的回放原文：不随 `/api/runs` 一起回（轮次是瘦的，几十轮背着几百 KB ANSI
  // 会把列表加载打成瓶颈），要回放时由本组件按 run id 单独取一次。
  let replay = $state('');
  // 「已经问过后端了」：成败都只问一次，别 effect 每跑一遍再发一回。
  let replayAsked = false;
  // 亮主题时容器底色跟着深面板走（跟 xterm 的 theme 同一步调）
  let lightTheme = $state(false);

  // 已结束回放的内容估算高度：按 scrollback 的有效行数 × 行高（12px 字体 ≈ 15px 行高），
  // 上下留 padding，封顶 40vh —— 内容少就不再撑一块内部空白（2026-10-22 用户）。
  const replayHeight = $derived.by(() => {
    const lines = replay
      .split('\n')
      .filter((l) => l.replace(/\[[0-9;]*[A-Za-z]/g, '').trim().length > 0).length;
    const rows = Math.max(3, Math.min(lines + 1, 40));
    return `${Math.min(rows * 15 + 14, Math.round((typeof window !== 'undefined' ? window.innerHeight : 800) * 0.4))}px`;
  });

  let term: Terminal | null = null;
  // 高频 PTY 帧合并到每帧一次 write（跟右栏 `TermPanel` 同一份实现）。
  const writer = createTermWriter((bytes) => term?.write(bytes));
  let fitAddon: FitAddon | null = null;
  let ws: WebSocket | null = null;
  let ro: ResizeObserver | null = null;
  // 输入走这条管道（和右栏 `TermPanel` 同一份）：握手期间打的字先攒着，open 那一刻补发，
  // 不再静默扔掉（2026-11-02 用户拍板）。
  const pipe = new TermPipe();
  // 连上过之后又被掐 ⇒ 这块终端已经收不到字了，得当场说出来（见下面那颗胶囊）。
  let down = $state(false);
  // 「静态回放已灌过一屏」标记：`onMount` 不碰它，给下面那个 `$effect` 用 ——
  // 回放只写一次；live 翻 true 时靠它知道要先 `term.reset()` 清掉死文字。
  let didWriteReplay = false;
  // 「这条 WS 是我主动关的」标记：组件销毁 / effect 重连时 cleanup 会 `ws.close()`，
  // 浏览器对**被中断的** WS 会补发一个 error 事件（readyState=CLOSED）——那是我们自己关的，
  // 不是「连不上」，`onerror` 见到这个标记就别弹「打开终端失败」
  // （2026-10-23 实测：切到内置 agent ⇒ CLI 大终端销毁 ⇒ 关 WS ⇒ 补发 error ⇒ 误弹窗）。
  let closedByUs = false;
  // 连上这条 PTY 的时刻（`onopen` 那拍记）—— 用来认「挂上去就退」。
  let connectedAt = 0;
  // 连着几次「一挂回来就退」（3 秒内）。到数就不再自动重试，见 `onProcessExit`。
  let fastExits = 0;

  function cssVar(name: string, fallback: string): string {
    if (typeof document === 'undefined') return fallback;
    const v = getComputedStyle(document.documentElement).getPropertyValue(name).trim();
    return v || fallback;
  }

  function themeOptions() {
    // 终端**跟着应用主题走**：整套 16 色 ANSI 调色板都按当前主题配好（2026-10-23 B 方案，
    // 用户拍板「别太 hack」）—— opencode 发的每个 ANSI 色「本身就跟主题协调」，
    // 不再用 MutationObserver 事后改 span（那套「匹配色值再改色值」脆、常有漏网的）。
    //
    // 思路：
    //   · 底色统一锚 `--color-surface-sunken`（亮米白 / 暗深黑），前景锚 `--color-text`；
    //   · **`black`**：opencode 拿它当「深色块 / 黑字」（`\x1b[40m` / `\x1b[30m`）。
    //     亮主题下设成**深色字色**——`\x1b[30m` 是深色字（清晰），`\x1b[40m` 是深色块；
    //   · **`white`**：opencode 拿它当「白底 / 白字」（`\x1b[47m` / `\x1b[37m`）。
    //     亮主题下设成**背景米色**——`\x1b[47m` 白底 = 米白底（跟应用一致、不突兀）；
    //   · 剩下「白字在深底上看不清 / 黑字在米白上看不清」这类对比度问题，
    //     交给构造里的 `minimumContrastRatio` —— xterm 自动把对比度不够的字调亮/调暗到可读，
    //     不用我们逐色去凑。
    //   · 彩色（red…cyan + 各自 bright）按Projecty品牌调：琥珀主色、碳面/奶油底，亮暗两套。
    // 按当前主题选调色板:浅色走亮色那套,锚点色再由 CSS 变量带成底色。
    lightTheme = document.documentElement.dataset.theme === 'light';

    // ── 锚点色（跟 tokens.css 一致，写死兜底值防 CSS 变量缺失）──
    const bg = cssVar('--color-surface-sunken', lightTheme ? '#ece7d8' : '#0b0e12');
    const fg = cssVar('--color-text', lightTheme ? '#1e2320' : '#ece7d8');
    const fgSecondary = cssVar('--color-text-secondary', lightTheme ? '#45483f' : '#c9c4b4');
    // 深色字 / 深色块（亮主题下 opencode 的「黑」）= 主题前景色；暗主题下「黑」就是真黑一档的底色。
    const ansiBlack = lightTheme ? fg : '#0b0e12';
    // 米白底（亮主题下 opencode 的「白底」）= 主题背景；暗主题下「白」= 浅米字。
    const ansiWhite = lightTheme ? bg : fg;

    // ── 彩色（亮暗两套）。保持「红=危险/跌、绿=成功/涨、黄=警告、蓝=信息、品红、青」的语义，
    //    色相向Projecty的琥珀/暖纸靠，亮主题压深、暗主题提亮，保证在各自底色上可读。──
    const palette = lightTheme
      ? {
          // 亮主题（奶油底）：彩色压深半档，跟深琥珀主色同族
          red: '#bd4a2c', // 同 --color-warning 亮
          green: '#2fa36b', // 同 --color-success 亮
          yellow: '#b57607', // 同 --color-primary 亮（琥珀）
          blue: '#2f6fb2',
          magenta: '#a04a8c',
          cyan: '#1f8a8a',
          brightRed: '#d85462', // 同 --color-danger 亮
          brightGreen: '#3bb377',
          brightYellow: '#8a5c06', // 同 --color-primary-strong 亮（bright 反而更深，亮黄在米白上看不清）
          brightBlue: '#4a86c8',
          brightMagenta: '#b85fa2',
          brightCyan: '#2fa0a0'
        }
      : {
          // 暗主题（碳面底）：彩色提亮半档，跟琥珀主色同族
          red: '#e06c4f', // 同 --color-warning 暗
          green: '#5bb98b', // 同 --color-success 暗
          yellow: '#e9a13b', // 同 --color-primary 暗（琥珀）
          blue: '#6aa3e0',
          magenta: '#c07ab0',
          cyan: '#4fc0c0',
          brightRed: '#eb5757', // 同 --color-danger 暗
          brightGreen: '#74d4a0',
          brightYellow: '#f2b45c', // 同 --color-primary-strong 暗
          brightBlue: '#8abaf0',
          brightMagenta: '#d492c4',
          brightCyan: '#6ad4d4'
        };

    return {
      background: bg,
      foreground: fg,
      // 光标 & 选区
      cursor: fg,
      cursorAccent: bg,
      selectionBackground: 'rgba(127,127,127,0.30)',
      // ── 16 色 ANSI 调色板 ──
      black: ansiBlack,
      white: ansiWhite,
      brightBlack: fgSecondary, // 「亮黑/灰」= 次要文字色（注释、弱化）
      brightWhite: lightTheme ? bg : fg,
      ...palette
    };
  }

  function doFit() {
    if (!fitAddon || !term || !host) return;
    // 面板被 display:none / 还没定尺寸时量出来是 0 —— 别拿 0 去 fit（会算出 1 列）
    if (host.clientWidth <= 0 || host.clientHeight <= 0) return;
    try {
      fitAddon.fit();
    } catch {
      /* 容器还没定尺寸 */
    }
  }

  function sendResize(cols: number, rows: number) {
    const w = ws;
    if (w && w.readyState === WebSocket.OPEN) {
      w.send(JSON.stringify({ type: 'resize', cols, rows }));
    }
  }

  // ── 拖进终端：任务 / 文件 / 目录 / 待处理事件 ⇒ 直接写进 PTY ──
  //
  // 落点逻辑在 `$lib/term-drop.ts`（右栏 `TermPanel` 共用同一份）：这里只提供
  // 「能不能接」（活着的终端）和「怎么写进 PTY」（`sendText`）。
  let dropHot = $state(false);

  /** 往 PTY 里「打字」：跟 `onData` 同一条路（二进制帧 = 输入），不是写进本地 xterm。 */
  function sendText(s: string) {
    pipe.feed(s);
    term?.focus();
  }

  // ── 「添加到对话」在这条会话里的落点（2026-10-26 用户）──
  //
  // 本机 CLI 会话中栏就是这块终端，没有 Composer ⇒ 右栏选中的内容只能敲进这里。
  // 走 `term.paste()` 而不是 `sendText()`：多行文本要靠**括号粘贴**（`\x1b[200~…`）才不会被
  // CLI 当成一串回车逐行提交，这跟用户自己 Cmd+V 完全同一条路。
  // 只在 WS 真连着（能写进 PTY）时登记，断了就撤掉 —— chips 那边据此决定还能不能加。
  let ptySink: ((text: string) => void) | null = null;

  function registerSink() {
    ptySink = (text: string) => {
      if (!ws || ws.readyState !== WebSocket.OPEN) return;
      term?.paste(text);
      term?.focus();
    };
    attachSink.pty = ptySink;
  }

  function unregisterSink() {
    if (attachSink.pty === ptySink) attachSink.pty = null;
    ptySink = null;
  }

  /** 死终端（已结束的回放）没地方写 —— 连高亮都不该亮。 */
  function canDrop(e: DragEvent): boolean {
    return live && !!ws && ws.readyState === WebSocket.OPEN && acceptsTermDrag(e);
  }

  function onTermDragOver(e: DragEvent) {
    if (!canDrop(e)) return;
    // 必须 preventDefault 才允许 drop（否则桌面文件会被浏览器直接打开，自家 payload 则毫无反应）
    e.preventDefault();
    if (e.dataTransfer) e.dataTransfer.dropEffect = 'copy';
    dropHot = true;
  }

  /** 从子元素上划过也会冒泡上来 —— 只有真离开整块终端才收起高亮。 */
  function onTermDragLeave(e: DragEvent) {
    const to = e.relatedTarget as Node | null;
    if (to && (e.currentTarget as Node)?.contains(to)) return;
    dropHot = false;
  }

  async function onTermDrop(e: DragEvent) {
    if (!canDrop(e)) return;
    e.preventDefault();
    dropHot = false;
    await dropToTerm(e, sendText, workdir);
  }

  // 「一挂回来就退」的判定窗口：连上不到这么久就收到 exit ⇒ 算一次秒退。
  const AUTO_RESUME_GRACE_MS = 3000;
  // 允许自动挂回几次（连续 2 次秒退就停手）：CLI 起来就崩时，自动重试 = 无限循环 + 界面闪成一片。
  const AUTO_RESUME_LIMIT = 2;

  /// 这块终端里的进程退了。中栏那块 CLI 大终端把它挂回来（`onExit`，父组件那条 resume）；
  /// 退出本身不是错误，这里不弹窗，只把状态交给下面那颗胶囊（`notice`）。
  function onProcessExit() {
    exited = true;
    if (!onExit) return;
    // 活得够久 = 人主动退的（ctrl+c / exit）⇒ 计数归零；一上去就退才计一次。
    if (connectedAt && Date.now() - connectedAt >= AUTO_RESUME_GRACE_MS) fastExits = 0;
    else fastExits++;
    // `true` = 自动接回（进程自己退了，不是人点的按钮）—— 接不上的原因不必弹窗，
    // 这块终端自己有「已退出 · 挂回终端」，点了才值得说原因。
    if (fastExits < AUTO_RESUME_LIMIT) onExit(true);
  }

  /// 「挂回终端」那颗按钮：人主动点的，先把秒退计数清掉 —— 这一趟算一次新的尝试。
  function askResume() {
    fastExits = 0;
    onExit?.(false);
  }

  function connectWs() {
    // ⚠️ **别去「预取后端错误文本」**（2026-10-23 实测两次踩坑）：
    //    · `fetch(ws://…)` 不合法 ⇒ 浏览器报「Cross origin requests are only supported for HTTP」；
    //    · `fetch(http://…)` 普通 GET ⇒ 后端 term_ws 是 WS 端点，收到不带 upgrade 头的 GET 回
    //      400「Connection header did not include 'upgrade'」—— 那是对「非 WS 请求」的**正常**拒绝，
    //      不是 PTY 真有问题。拿它当「握手失败原因」只会误导。
    //    WS 连不上就报「连不上」，原因去 agentd 日志查（后端 term_ws 那几行），别在前端瞎捞。
    const w = new WebSocket(termWsUrl(wsId));
    w.binaryType = 'arraybuffer';
    ws = w;
    closedByUs = false; // 新连的一条，重置标记
    down = false;
    connectedAt = 0;
    pipe.beginConnect(w); // 握手这几百毫秒里打的字先攒着，open 那一刻补发
    // 这条 WS 有没有真正 open 过：onerror 只靠它区分「握手就失败」（弹窗）和
    // 「连上后被服务端掐断」（静默 —— 典型：删会话时后端 kill_resume_term 先把 PTY 杀了，
    // WS 被非正常关闭，浏览器补发 error，那不是「连不上」）。
    let opened = false;
    w.onopen = () => {
      opened = true;
      connectedAt = Date.now(); // 「挂回来活了多久」从这里起算（见 `onProcessExit`）
      // 尺寸在 open 之前定好，这里补报一次 —— 后端 spawn 时是 DEFAULT_COLS×DEFAULT_ROWS
      doFit();
      sendResize(term?.cols ?? 80, term?.rows ?? 24);
      pipe.markOpen(w);
      term?.focus();
      registerSink(); // 能往 PTY 写字了 ⇒ 右栏「添加到对话」可以落到这里
      // WS 连上了 —— 通知父组件「终端出来了」（`ChatPanel` 的 `cli-term-loading` 靠它关掉）。
      onConnected?.();
    };
    w.onmessage = (ev) => {
      if (typeof ev.data === 'string') {
        let m: { type?: string };
        try {
          m = JSON.parse(ev.data);
        } catch {
          return;
        }
        if (m.type === 'reset') {
          writer.flushNow();
          term?.reset();
        } else if (m.type === 'exit') {
          writer.flushNow();
          onProcessExit();
        }
        return;
      }
      if (ev.data instanceof ArrayBuffer) writer.push(new Uint8Array(ev.data));
    };
    w.onclose = () => {
      // 旧那条迟到的 close（`wsId` 变了 / 重挂时 cleanup 关掉的）不能把当前这条判成断了，
      // 也不能顺手撤掉新连接刚登记的「添加到对话」落点（2026-11-02 顺手修）。
      if (ws !== w) return;
      ws = null;
      unregisterSink();
      pipe.markDown();
      // 后端发了 `exit` ⇒ 进程真退了，走下面那颗「已退出 · 挂回终端」，别赖着
      // 「可能还在跑 · 重连」（那是「连接断了但进程还活」的专属话）。
      if (exited) return;
      // 连上过又被掐、而且不是我们自己关的（组件销毁 / 切会话会置 `closedByUs`）⇒ 这块终端
      // 已经收不到字了，得当场说出来（原来只是一片安静，2026-11-02 用户）。
      if (opened && !closedByUs) down = true;
    };
    w.onerror = () => {
      if (ws === w) ws = null;
      unregisterSink();
      // ⚠️ 这儿**别**置 `exited`：error 只说明「这条 WS 没走通」，不说明进程退了没 ——
      //    拿它当退出，下面那颗胶囊会说谎（「已退出」其实只是没连上）。
      // ⚠️ 这条 WS 是**我们主动关的**（组件销毁 / 切会话 cleanup 调的 close）⇒ 浏览器补发的
      //    error，不是「连不上」，别弹窗（2026-10-23 实测：切到内置 agent 就误弹「打开终端失败」）。
      if (closedByUs) return;
      // ⚠️ 连上过又被断（删会话后端杀 PTY / 后端重启…）⇒ 不是「握手失败」，静默。
      //    弹窗只留给「从没 open 过」的真·连不上。
      if (opened) return;
      // ⚠️ 报错只限「CLI 大终端（传了 termId、用户主动拉起的那条裸 PTY）」——
      //    它连不上 = 真出问题，弹统一错误弹窗（2026-10-23 用户：「终端出不来别一片空白」）。
      //    对话流里**逐轮**的 ExecTerm（只传 runId、没 termId）连的是那一轮自己的 PTY，
      //    连不上 = 那轮早结束了，正常 ⇒ 静默退成静态回放（下面的 effect 会补灌 scrollback），
      //    不弹弹窗 —— 否则内置 agent 会话里随便一轮死 PTY 都会糊一脸「打开终端失败」。
      if (termId) {
        const msg = 'WebSocket 握手失败';
        pushError('ui', `打开终端失败：${msg}`);
        onError?.(msg);
      }
    };
  }

  /// 「重连」= 接回**同一条** PTY（`wsId` 没变；那条 CLI 可能还在跑，不能在这儿换一个）。
  /// 先 `reset()`：后端每次接入都从第一个字节重放全量快照，不清屏会看到输出刷两遍。
  function reconnect() {
    if (!wsId) return;
    term?.reset();
    connectWs();
  }

  // 这块终端现在怎么了 —— 一句话 + 最多一颗按钮（`TermNotice`，和右栏同一份样式、同一步调）。
  // 顺序就是优先级：报错 > 进程真退了 > 只是连接断了。
  const notice = $derived.by(() => {
    if (err) return null;
    // 「已退出 · 挂回终端」只给中栏那块 CLI 大终端（传了 `onExit` 的）：对话流里逐轮那几块
    // 退出是正常结局，屏上就是那一轮的历史，不催动手。
    if (exited && onExit) {
      return fastExits >= AUTO_RESUME_LIMIT
        ? { text: '这条 CLI 一挂回来就退，不再自动重试了', btn: { label: '再挂一次', run: askResume } }
        : { text: '这条 CLI 已退出', btn: { label: '挂回终端', run: askResume } };
    }
    if (down) {
      // 断了就说出来（2026-11-02 用户：「WS 断了界面看不出来，只有一片安静」）：
      // 这条 CLI 可能还在跑 ⇒ 只给「重连」，不给「重开」（重开归父组件那侧起新 PTY）。
      return { text: '连接断了（那条 CLI 可能还在跑）', btn: { label: '重连', run: reconnect } };
    }
    return null;
  });

  onMount(() => {
    if (!host) return;

    const t = new Terminal({
      fontFamily: '"SF Mono","SFMono-Regular",Menlo,monospace',
      fontSize: 12,
      cursorBlink: true,
      scrollback: 5000,
      // ⚠️ **别开 `allowTransparency`**（2026-10-23 实测「背景不生效」）：开了它 canvas 不画
      //    `theme.background`，靠底下的 `.xterm-viewport`（xterm.css 里默认 `#000`）/ 更下层
      //    透出 —— 各层叠加下来底色根本不受 theme 控制（实测亮主题下透出纯白，跟米白对不上）。
      //    关掉它，canvas 老老实实画 `theme.background`，背景 100% 跟着调色板走，不依赖任何下层。
      theme: themeOptions(),
      // opencode 发的前景色偶尔跟底色对比度不够（比如亮主题下它发「白字」）⇒
      // xterm 自动把字调亮/调暗到至少 4.5:1 可读（WCAG AA）。**这是 B 方案里替代
      // 「逐色凑对比」的关键**：调色板定调，对比度交给它兜底（2026-10-23）。
      minimumContrastRatio: 4.5
    });
    const f = new FitAddon();
    t.loadAddon(f);
    // ⌘/Ctrl + 点击链接 ⇒ 系统默认浏览器打开（跟 TermPanel 同一个出口）。
    // ⚠️ 两种修饰键都认：只认平台那一种时，按另一个键会静默无反应。
    t.loadAddon(
      new WebLinksAddon((event, uri) => {
        if (!event.metaKey && !event.ctrlKey) return;
        openExternalLink(uri);
      })
    );
    t.open(host);
    term = t;
    fitAddon = f;
    // macOS 输入法快打丢字符的补丁（xterm 上游没修，见 `$lib/term-ime`）—— 和右栏
    // `TermPanel` 用同一份，两处都得上。
    patchTerminalIme(t);

    // GPU 渲染（WebGL）。xterm 5 默认是 **DOM 渲染器**：每帧把整屏每行 `replaceChildren`
    // 重建一遍；Qwen / opencode 这种全屏重绘的 TUI 一动画，主线程就被打成 100%
    // （2026-10-25 实测 DevTools：renderRows 每帧 Layout+Paint 1440×499、CPU 条全绿，
    //  界面看到的就是终端疯狂闪缩）。WebGL 画到 canvas 上，主线程只剩解析。
    // WebGL 不可用（WKWebView 关 GPU / 上下文数超限）或丢上下文 ⇒ 退回 DOM，不报错。
    try {
      const webgl = new WebglAddon();
      webgl.onContextLoss(() => webgl.dispose());
      t.loadAddon(webgl);
    } catch (e) {
      // 静默退回 DOM 时控制台至少留一句 —— 2026-10-25 用户实测「说修了怎么还闪」，
      // 没有这句就分不清是「没重新构建」还是「这台机器的 WebGL 真没起来」。
      console.warn('[term] WebGL 不可用，退回 DOM 渲染器（全屏重绘的 TUI 会闪）', e);
    }

    // 这两个回调**只注册一次**（重连别再注册，否则输入会发两遍）。
    t.onData((s) => pipe.feed(s));
    t.onResize(({ cols, rows }) => sendResize(cols, rows));

    ro = new ResizeObserver(() => doFit());
    ro.observe(host);

    // 主题切换：重取一遍整套调色板（否则亮色主题下终端还是暗的）。
    // 左侧栏 bottombar 的主题菜单（ThemeMenu，stores/theme.svelte.ts）会改 `data-theme` + localStorage，
    // MutationObserver 监听到 `data-theme` 变化就重取（「跟随系统」档由 store 解析后同样落 data-theme）。
    // ⚠️ 只重取 `themeOptions()` 就够了 —— 整套 16 色都在里面，**不再需要 `fixTermBg` 那类
    //    事后改 span 的 hack**（2026-10-23 B 方案）。
    const mo = new MutationObserver(() => {
      if (term) {
        term.options.theme = themeOptions();
      }
    });
    mo.observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme'] });
    // 同一标签页改 localStorage 不触发 storage 事件，但保险起见也挂上（别的标签页改了能同步）。
    const onStorage = (e: StorageEvent) => {
      if (e.key === 'projecty.theme' && term) {
        term.options.theme = themeOptions();
      }
    };
    window.addEventListener('storage', onStorage);

    // ⚠️ **连 WS 挪到下面的 `$effect`**（对 `wsId`/`live` 响应式）——
    //    `onMount` 只跑挂载那一次，可挂载时 `termId` 往往还没来：
    //    `openThread` 里 `await loadTurns()` 先设 `chat.detail`（触发本组件挂载、此刻 `chat.termId` 尚为 null、
    //    `live=false`），`resumeRun` 返回后才补 `chat.termId`。在 `onMount` 里连 ⇒ 永远按「死的」画静态回放。
    //    挪到 effect：挂载后 `termId` 一到、`live` 翻 true ⇒ 立刻连上那条裸 PTY。

    return () => {
      mo.disconnect();
      window.removeEventListener('storage', onStorage);
      ro?.disconnect();
      ro = null;
      unregisterSink(); // 组件没了 ⇒ 别再往这条死 PTY 里写
      closedByUs = true; // 组件销毁主动关 WS ⇒ onerror 别弹窗
      try {
        ws?.close();
      } catch {
        /* 已经断了 */
      }
      ws = null;
      writer.dispose();
      t.dispose();
      term = null;
      fitAddon = null;
    };
  });

  // 对「连哪条 PTY（wsId）/ 要不要连（live）」响应式：变了就重连。
  //   · 挂载时 `live=false`（termId 还没来）⇒ 走静态回放；
  //   · `resumeRun` 返回、`termId` 一到、`live` 翻 true ⇒ cleanup 旧态、连上裸 PTY。
  // ⚠️ 不在 `onMount` 里连：挂载那一刻 `termId` 常常还没来（见上面注释）。
  $effect(() => {
    const id = wsId;
    const shouldLive = live;

    // 不切 live 就维持现状：要么已连着、要么已回放过。
    if (!shouldLive) {
      // 已结束：把这轮自己的 scrollback 原文（含 ANSI）灌进去静态回放。
      // 原文在后端 `logs/<执行 id>.json` 里 ⇒ 取回来才写得动，所以「问过一次」和
      // 「写过一屏」是两个标记：前者防重复请求，后者防重复灌字。
      exited = true;
      // 这一轮是**静态回放**（只看不输入）⇒ 管道别再攒字、断线胶囊也别赖着。
      down = false;
      pipe.markDown();
      if (!didWriteReplay && !replayAsked && runId) {
        replayAsked = true;
        void api
          .runOutput(runId)
          .then(async (o) => {
            const text = o.stdout ?? '';
            if (!text) return;
            replay = text;
            // 等回盘这一拍，可能已经切回 live（连上 WS）或组件已销毁 ⇒ 别往活终端里灌死字。
            // `await tick()` 顺带等 `term`：xterm 是 `onMount` 里建的，effect 可能跑在它前面。
            if (live) return;
            await tick();
            if (live || !term) return;
            // 切回「已结束」之前，这块屏可能连着活 PTY 画过一整屏（后端每次接入都从第一个字节
            // 重放全量快照）。不清屏就把落盘的原文再灌一遍 ⇒ 同一份输出画两遍
            // （2026-11-02 用户截图：opencode 的退出横幅两行叠在一起）。
            term.reset();
            didWriteReplay = true;
            term.write(text);
            // 容器高度是按内容估算的（`replayHeight`），这会儿才涨起来 ⇒ 重新量一次行列，
            // 否则 xterm 还按挂载时那几行裁剪 scrollback，往下看不了多少。
            doFit();
          })
          .catch((e) => {
            err = `读取这一轮的终端回显失败：${e instanceof Error ? e.message : String(e)}`;
          });
      }
      return;
    }
    // live=true 但连个可连的 id 都没有 ⇒ 只有 CLI 大终端（termId 路）才弹弹窗；
    // 轮级（runId 路）id 不会空（wsId 回落到 runId），这里是防御，不弹。
    if (!id) {
      if (termId) pushError('ui', '打开终端失败：没拿到终端 id，拉起没成功');
      return;
    }

    // termId 从 null 变有值 ⇒ 得重开一块干净终端：之前若按「已结束」回放了一屏死文字，清掉。
    if (didWriteReplay && term) {
      term.reset();
      didWriteReplay = false;
    }
    // 回放原文还排在后端那一拍上（没来得及写）⇒ 撤回那个标记，别再让它往活终端里灌。
    replayAsked = false;
    exited = false;

    let disposed = false;
    (async () => {
      await tick(); // 等 `term`（onMount 里建的 xterm 实例）就绪
      if (disposed) return;
      connectWs();
      doFit();
      sendResize(term?.cols ?? 80, term?.rows ?? 24);
    })();

    return () => {
      disposed = true;
      const w = ws;
      if (w) {
        closedByUs = true; // 是我们主动关的 ⇒ onerror 别弹窗
        try {
          w.close();
        } catch {
          /* 已经断了 */
        }
        if (ws === w) ws = null;
      }
    };
  });
</script>

<div
  class="et"
  class:light={lightTheme}
  class:replay={!live}
  class:drop-hot={dropHot}
  style:height={!live ? replayHeight : null}
  role="application"
  aria-label="终端"
  ondragover={onTermDragOver}
  ondragleave={onTermDragLeave}
  ondrop={onTermDrop}
>
  <div class="et-host" bind:this={host}></div>
  {#if badge}
    <div class="et-badge">{@render badge()}</div>
  {/if}
  {#if err}
    <div class="et-msg">{err}</div>
  {/if}
  {#if notice}
    <TermNotice text={notice.text} btn={notice.btn} />
  {/if}
</div>

<style>
  /* 终端融进对话流：在中栏里横向撑满（破出 900px 中轴，见 ChatPanel `.term-full`），
     底色跟着应用主题（`--color-surface-sunken`），不再是浮在米色里的一块外来深色。
     顶到底了 ⇒ 圆角归零，只留上下各一条细线跟上下文分界（2026-10-22 用户）。 */
  .et {
    position: relative;
    display: flex;
    flex-direction: column;
    height: 240px;
    min-height: 140px;
    max-height: 40vh;
    resize: vertical;
    overflow: hidden;
    padding: 8px 4px 6px 10px;
    background: var(--color-surface-sunken);
    border-top: 1px solid var(--color-border);
    border-bottom: 1px solid var(--color-border);
    box-sizing: border-box;
  }
  /* 已结束的回放：高度按内容估算（见 `replayHeight`），内容少就不再撑一块内部空白；
     也不可再拖（resize 关）。live 才固定 240px 让它像个真终端。 */
  .et.replay {
    min-height: 0;
    resize: none;
  }

  .et-host {
    flex: 1;
    min-height: 0;
    overflow: hidden;
  }

  /* 拖着东西停在终端上：一圈内描边就够（不写字 —— 拖进来会直接出现在光标处，那才是反馈） */
  .et.drop-hot {
    box-shadow: inset 0 0 0 2px var(--color-primary);
  }

  .et-msg {
    position: absolute;
    inset: 0;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 16px;
    font-size: 12px;
    text-align: center;
    color: var(--color-text-muted);
  }

  /* 右上角状态 pill：把「失败 / 完成 / 进行中」收进终端块，别裸贴在对话流里 */
  .et-badge {
    position: absolute;
    top: 8px;
    right: 8px;
    z-index: 2;
  }
  .et-badge :global(.et-pill) {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    padding: 2px 8px;
    border-radius: 999px;
    font-size: 11px;
    line-height: 1.5;
    background: rgba(0, 0, 0, 0.35);
    color: #ece7d8;
    cursor: default;
    user-select: none;
  }
  .et-badge :global(.et-pill.failed) { background: rgba(196, 76, 60, 0.85); }
  /* 失败 pill 可点：把错误重新弹进统一弹窗 */
  .et-badge :global(.et-pill.clickable) { cursor: pointer; }
  .et-badge :global(.et-pill.running),
  .et-badge :global(.et-pill.idle) { background: rgba(0, 0, 0, 0.35); }
  .et-badge :global(.et-pill .et-dot) {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: currentColor;
  }
  .et-badge :global(.et-pill.running .et-dot) {
    animation: et-blink 1.1s ease-in-out infinite;
  }
  /* idle = 答完停在输入框等你：常亮的点，不呼吸（它没在干活） */
  .et-badge :global(.et-pill.idle .et-dot) { background: #7fb685; }
  @keyframes et-blink {
    0%, 100% { opacity: 0.3; }
    50% { opacity: 1; }
  }
</style>
