<script lang="ts">
  // 右栏「终端」:在连接的工作目录里开一条**独立** shell(不是这次执行自己的 PTY)。
  //
  // 两种模式:
  //  - 普通模式(默认):`POST /api/term/open` 开一条自己的 shell;
  //  - 后台任务模式(`bgId`):接上助手 `run_command(background: true)` 起的那条 PTY。
  //    关掉 tab 只断开 WS,进程照跑(停它走后台任务条)。
  //
  // 协议(见 agentd/src/ui.rs::term_loop):
  //   POST /api/term/open  {connection} → {id}   开 PTY(仅普通模式)
  //   GET  /api/term/ws?token=&run_id=<id>       接上去
  //   GET  /api/background/ws?token=&id=<task>   接后台任务
  //   WS  二进制帧 = 输出 / 输入(终端数据),文本帧 = 控制 JSON
  //       →{type:'reset'}  清屏,下一帧二进制是全量快照
  //       →{type:'exit'}   进程退出了(之后 socket 就关)
  //       ←{type:'resize', cols, rows}
  //
  // ⚠️ 颜色走 `allowTransparency` + 宿主背景,主题切换时重取一遍 CSS 变量 ——
  //    否则亮色主题下会留一块黑底。
  import { onMount } from 'svelte';
  import { Terminal } from '@xterm/xterm';
  import { FitAddon } from '@xterm/addon-fit';
  import { WebLinksAddon } from '@xterm/addon-web-links';
  import { WebglAddon } from '@xterm/addon-webgl';
  import '@xterm/xterm/css/xterm.css';
  import { api, backgroundWsUrl, termWsUrl } from '$lib/api/client';
  import { acceptsTermDrag, dropToTerm } from '$lib/term-drop';
  import { dragging } from '$lib/stores/layout.svelte';
  import { patchTerminalIme } from '$lib/term-ime';
  import { TermPipe } from '$lib/term-pipe';
  import { createTermWriter } from '$lib/term-write';
  import { requestAttach } from '$lib/chips.svelte';
  import { clipSel, placeSelTool } from '$lib/sel-tool';
  import { openExternalLink } from '$lib/external-link';
  import SelToolbar from '$lib/components/SelToolbar.svelte';
  import TermNotice from '$lib/components/TermNotice.svelte';

  // workdir = 当前会话**生效的目录**（activeWorkdir，父组件给）—— 终端落在任务级目录里；
  // 空了回落连接的默认目录（后端 term_open 的两级取值，2026-10-22）。
  let {
    connection = '',
    workdir = '',
    active = true,
    bgId = ''
  }: { connection?: string; workdir?: string; active?: boolean; bgId?: string } = $props();

  const isBg = $derived(!!bgId);

  let host = $state<HTMLDivElement | null>(null);
  let tpEl = $state<HTMLDivElement | null>(null);
  let err = $state<string | null>(null);
  let exited = $state(false);
  // WS 关了、但后端**没**说进程退了 ⇒ 界面必须当场讲出来（2026-11-02 用户：「断了看不出来，
  // 只有一片安静，打的字进不去也不知道」）。两种出口给两个不同的动作：
  //   · `reconnect` = 连上过又被掐 ⇒ 里面可能正跑着东西，**重连**（接回同一条 PTY）；
  //     「重开」在这种时候等于把用户的 dev server 杀了。
  //   · `reopen` = 从没连上（后端不认这条 id：agentd 重启过 / PTY 被回收）⇒ 重连是原地打转，
  //     只能**重开**一条新 shell。
  let down = $state<'' | 'reconnect' | 'reopen'>('');

  // 输入走这条管道：握手那几百毫秒里打的字先攒着，open 那一刻补发（见 `$lib/term-pipe`）
  const pipe = new TermPipe();

  let term: Terminal | null = null;
  // 高频 PTY 帧合并到每帧一次 write（刷屏时不把主线程塞满，见 `$lib/term-write`）。
  const writer = createTermWriter((bytes) => term?.write(bytes));
  let fitAddon: FitAddon | null = null;
  let ws: WebSocket | null = null;
  let ro: ResizeObserver | null = null;
  let termId: string | null = null;
  // 当前 PTY 开在哪份目录里（restart 前比对 —— 目录没变就白杀一条 shell 了）
  let openedDir = '';
  let disposed = false;

  function cssVar(name: string, fallback: string): string {
    if (typeof document === 'undefined') return fallback;
    const v = getComputedStyle(document.documentElement).getPropertyValue(name).trim();
    return v || fallback;
  }

  function themeOptions() {
    return {
      background: cssVar('--color-surface-sunken', '#0b0e12'),
      foreground: cssVar('--color-text', '#ece7d8'),
      selectionBackground: 'rgba(127,127,127,0.30)'
    };
  }

  function doFit() {
    if (!fitAddon || !term || !host) return;
    // 面板被 display:none 时量出来是 0 —— 别拿 0 去 fit(会算出 1 列)
    if (host.clientWidth <= 0 || host.clientHeight <= 0) return;
    try {
      fitAddon.fit();
    } catch {
      /* 容器还没定尺寸 */
    }
  }

  // ── 拖分栏条时的 fit 降频 ──
  // ResizeObserver 回调本身已是帧级，但拖动中每帧 fit()（xterm 重排 + 尺寸变了还会
  // 发 WS resize）跟全页级联叠一起照样压垮主线程。拖动期间改尾随防抖，松手 150ms
  // 后落位一次；不在拖动中照常即时 fit（窗口 resize / 最大化 / 换 tab 别添延迟）。
  let fitTimer: ReturnType<typeof setTimeout> | null = null;
  function scheduleFitDrag() {
    if (fitTimer) return;
    fitTimer = setTimeout(() => {
      fitTimer = null;
      doFit();
    }, 150);
  }

  function sendResize(cols: number, rows: number) {
    const w = ws;
    if (w && w.readyState === WebSocket.OPEN) {
      w.send(JSON.stringify({ type: 'resize', cols, rows }));
    }
  }

  /// 有没有一条能收输入的活会话。没有就关掉 xterm 的 stdin —— 否则光标还闪、字照收，
  /// 但都被 `TermPipe` 丢掉，看起来像「还能敲命令」的僵尸终端（2026-12-09 用户报）。
  /// `reconnect` 不算死：管道会攒字，重连后补发。
  function setInputEnabled(on: boolean) {
    if (term) term.options.disableStdin = !on;
  }

  // ── 拖进终端：任务 / 文件 / 目录 / 待处理事件 ⇒ 直接写进 PTY ──
  //
  // 落点逻辑在 `$lib/term-drop.ts`（对话里的 `ExecTerm` 共用同一份）。
  // 写进 PTY 跟打字同一条管道（`pipe.feed`）：还没连上就一起攒着，别悄悄扔。
  let dropHot = $state(false);

  function sendText(s: string) {
    pipe.feed(s);
    term?.focus();
  }

  function canDrop(e: DragEvent): boolean {
    return !!ws && ws.readyState === WebSocket.OPEN && acceptsTermDrag(e);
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

  // ── 选中输出 ⇒ chip ──
  //
  // xterm 的选区是它自己维护的（WebGL 下根本没有浏览器 Selection），所以只能用
  // `getSelection()` 读文本、用鼠标释放的位置定位浮标。浮标只做一件事：把这段输出
  // 交给 `requestAttach`，跟右栏文件面板「添加到对话」同一条路。
  //
  // ⚠️ 选区上限：整屏 `npm run dev` 日志随便就几万字符，全塞进提示词会挤掉正文
  //    ⇒ `clipSel` 截前 200 行 / 12k 字符（截了多少会写在正文里）。调试时用户一般是
  //    主动框住报错那一段，框不全时头部更有上下文。
  let pick = $state<{ x: number; y: number } | null>(null);

  function selText(): string {
    const raw = term?.getSelection() ?? '';
    return raw.replace(/\r/g, '').replace(/[ \t]+$/gm, '').replace(/\n+$/, '');
  }

  // 按下点：用来判方向 —— 选区是从按下点往释放点长的，**释放点外侧**才是空的。
  // 只知道释放点的话，从下往上框选时浮标会正好压在刚框好的那几行上。
  let downAt: { x: number; y: number } | null = null;

  function rememberDown(e: MouseEvent) {
    downAt = e.button === 0 ? { x: e.clientX, y: e.clientY } : null;
  }

  function showPickAt(e: MouseEvent) {
    if (e.button !== 0) return; // 右键/中键不该弹
    const box = tpEl;
    if (!box) return;
    // 点在浮标自己身上（正要按它）⇒ 位置别重算，否则 mouseup 会把它挪走、click 落空
    if ((e.target as Element | null)?.closest?.('.sel-tool')) {
      downAt = null;
      return;
    }
    // xterm 的 mouseup 监听挂在它自己的元素上，冒泡到这儿时选区已经定稿
    if (!selText()) {
      pick = null;
      return;
    }
    const dx = downAt ? e.clientX - downAt.x : 0;
    const dy = downAt ? e.clientY - downAt.y : 0;
    downAt = null;
    // 落点算法三处共用一份（贴释放点外侧、贴边翻面），见 `sel-tool.placeSelTool`
    pick = placeSelTool(box, e.clientX, e.clientY, dx, dy, false);
  }

  function addSelection() {
    const text = selText();
    pick = null;
    if (!text) return;
    const total = text.split('\n').filter((s) => s.trim()).length;
    requestAttach({ kind: 'term', label: `终端 · ${total} 行`, text: clipSel(text) });
    term?.clearSelection();
  }

  function connectWs(id: string) {
    const w = new WebSocket(isBg ? backgroundWsUrl(id) : termWsUrl(id));
    w.binaryType = 'arraybuffer';
    ws = w;
    // 攒字窗口重新开：这一条握手期间打的字，open 那一刻补发
    pipe.beginConnect(w);
    down = '';
    // 这条 WS 有没有真 open 过 —— 断线的两种出口靠它分（见上面 `down` 那段注释），
    // 跟 `ExecTerm` 用的是同一个判据。
    let openedOnce = false;
    w.onopen = () => {
      openedOnce = true;
      // 尺寸在 open 之前定好,这里补报一次 —— 后端 spawn 时是 100x28
      doFit();
      sendResize(term?.cols ?? 80, term?.rows ?? 24);
      pipe.markOpen(w);
      term?.focus();
      setInputEnabled(true);
    };
    w.onmessage = (ev) => {
      // 旧连接迟到的帧（`restart` 换了 PTY、这条还没关干净）别往当前这块 xterm 上贴：
      // 尤其是 `exit` —— 会把它误标成「已退出」，明明新终端活得好好的（2026-10-26）。
      if (ws !== w) return;
      if (typeof ev.data === 'string') {
        let m: { type?: string };
        try {
          m = JSON.parse(ev.data);
        } catch {
          return;
        }
        // 控制帧前先把排队中的输出落下去：否则 reset 之后旧输出又被写回来。
        if (m.type === 'reset') {
          writer.flushNow();
          term?.reset();
        } else if (m.type === 'exit') {
          writer.flushNow();
          exited = true;
          setInputEnabled(false);
        }
        return;
      }
      if (ev.data instanceof ArrayBuffer) writer.push(new Uint8Array(ev.data));
    };
    w.onclose = () => {
      // 同 onmessage：旧那条迟到的 close 不能把当前这条判成断了。
      if (ws !== w) return;
      ws = null;
      pipe.markDown();
      if (exited) return; // 后端发了 `exit`：进程真退了 ⇒ 走原来的「已退出 · 重开」
      if (isBg) {
        // 后台任务模式没有「重开」（重开 = 又起一个服务，可能撞端口）。连上过又被掐 = 只是
        // 接不上画面，进程照跑 ⇒ 给「重连」；从没 open 过（任务已经结束、WS 404）才按已结束显示，
        // 别摆一个点了没反应的按钮。
        if (openedOnce) down = 'reconnect';
        else {
          exited = true;
          setInputEnabled(false);
        }
        return;
      }
      down = openedOnce ? 'reconnect' : 'reopen';
      if (down === 'reopen') setInputEnabled(false);
    };
  }

  /// 「重连」= 接回**同一条** PTY。里面可能正跑着东西，不能像「重开」那样换一个 shell 把它杀了。
  /// 先 `reset()`：后端每次接入都从第一个字节重放全量快照，不清屏就会看到输出刷两遍。
  function reconnect() {
    const id = isBg ? bgId : termId;
    if (!id) return;
    term?.reset();
    connectWs(id);
  }

  // 这块终端现在怎么了 —— 一句话 + 最多一颗按钮（`TermNotice`，两处终端共用一份样式）。
  // 顺序就是优先级：报错盖全屏 > 进程真退了 > 只是连接断了。
  const notice = $derived(
    err
      ? null
      : exited
        ? {
            text: isBg ? '后台任务已结束' : '已退出',
            btn: isBg ? undefined : { label: '重开', run: restart }
          }
        : down === 'reconnect'
          ? { text: '连接断了（这条 shell 可能还在跑）', btn: { label: '重连', run: reconnect } }
          : down === 'reopen'
            ? { text: '这条终端已经没了，敲进去的字没处去', btn: { label: '重开', run: restart } }
            : null
  );

  // 每次 openShell 领一个号：workdir 在首次打开还没回来时又变了 ⇒ 前一条回来作废，
  // 不然两条 PTY 都往同一个 xterm 里写（输出刷两遍）。
  let openSeq = 0;

  async function openShell() {
    const seq = ++openSeq;
    err = null;
    exited = false;
    pick = null;
    // 开 PTY 那一趟 HTTP 在飞的时候，打字就该开始攒了（原来这几百毫秒里的字直接消失）
    pipe.beginConnect();
    try {
      const r = await api.termOpen(connection, workdir || undefined);
      if (disposed || seq !== openSeq) {
        // 请求飞在路上的时候 tab 被关了 / 又换过目录 —— 别把 PTY 漏在后端
        api.termClose(r.id).catch(() => {});
        return;
      }
      termId = r.id;
      openedDir = workdir;
      connectWs(r.id);
    } catch (e) {
      if (seq === openSeq) {
        pipe.markDown();
        err = e instanceof Error ? e.message : String(e);
        setInputEnabled(false);
      }
    }
  }

  async function restart() {
    const old = termId;
    termId = null;
    term?.reset();
    // 先开新的、再关旧的：`openShell` 一进去就把 `exited` 清掉 ⇒ 点「重开」立刻有反应。
    // 反过来的话，只要关旧那条的请求慢（或挂着不回来），界面就一动不动
    // —— 2026-10-26 用户报「点重开没任何反应」。
    void openShell();
    if (old) await api.termClose(old).catch(() => {});
  }

  onMount(() => {
    if (!isBg && !connection) {
      err = '这个员工没配工作目录';
      return;
    }
    if (!host) return;

    const t = new Terminal({
      fontFamily: '"SF Mono","SFMono-Regular",Menlo,monospace',
      fontSize: 12,
      cursorBlink: true,
      scrollback: 5000,
      allowTransparency: true,
      theme: themeOptions()
    });
    const f = new FitAddon();
    t.loadAddon(f);
    // GPU 渲染（WebGL）—— 跟中栏 `ExecTerm` 同一份配方（2026-10-25）：xterm 5 默认 DOM
    // 渲染器每帧把整屏每行 replaceChildren 重建；Qwen 这种全屏重绘的 TUI（logo+整个头部
    // 每帧重画，本机实测 ~11fps、15KB/s 持续）会把主线程打成 100%，界面看到的就是终端
    // 疯狂闪缩。WebGL 画到 canvas 上，主线程只剩解析。
    // ⚠️ 本面板开着 `allowTransparency: true`：addon 的 canvas 是 alpha 的，透明处照旧
    //    透出 viewport/宿主底色 ⇒ 右栏终端视觉不变（ExecTerm 那边 2026-10-23 实测透明
    //    会「背景不生效」才关的，那边关、这边开，各自是实测结论）。
    // WebGL 不可用（WKWebView 关 GPU / 上下文数超限）或丢上下文 ⇒ 退回 DOM，不报错。
    try {
      const webgl = new WebglAddon();
      webgl.onContextLoss(() => webgl.dispose());
      t.loadAddon(webgl);
    } catch {
      /* 没有 WebGL 就用默认渲染器，功能不受影响 */
    }
    // ⌘/Ctrl + 点击链接 ⇒ 用系统默认浏览器打开（2026-10-22 / 2026-11-10 用户两次报）。
    // ⚠️ 走 `openExternalLink`（IPC → Rust `open_external_link`），**不**走 `/api/open-url`：
    //    后者是「实体页 + 本机地址」白名单，终端里的第三方链接会被 403 静默吞掉。
    // ⚠️ handler 是「点击就触发」，修饰键得自己判。**两种都认**（mac 的 ⌘ 和 Ctrl）——
    //    只认平台那一种时，用户按另一个键会完全没反应，看起来就是「链接点不开」。
    //    裸点不拦 —— 留给 xterm 自己的选中/焦点行为。
    t.loadAddon(
      new WebLinksAddon((event, uri) => {
        if (!event.metaKey && !event.ctrlKey) return;
        openExternalLink(uri);
      })
    );
    t.open(host);
    term = t;
    fitAddon = f;
    // macOS 输入法快打丢字符的补丁（xterm 上游没修，见 `$lib/term-ime`）—— 两个 xterm
    // 消费方（这里和 `ExecTerm`）都调同一份，别只补一处。
    patchTerminalIme(t);

    // 首次挂载就认下当前目录：下面的「目录变了」effect 在挂载后立刻会跑一遍，
    // 而 `openShell` 里要等 HTTP 回来才写 `openedDir` —— 不先写这儿，就会当场 restart
    // 一次，开出两条 shell、输出刷两遍（2026-10-26 验证时实测）。
    openedDir = workdir;

    // 这两个回调**只注册一次**(重开走 restart 也不重注册,否则输入会发两遍)
    t.onData((s) => {
      pick = null; // 开始打字 ⇒ 选区没了，浮标也别赖着
      pipe.feed(s); // 通了就立刻发，还在握手就攒着（见 `$lib/term-pipe`）
    });
    t.onResize(({ cols, rows }) => sendResize(cols, rows));
    // 选区被清掉（点空白 / 重新框选 / 复制后）⇒ 收起浮标。只在**空**的时候收：
    // 非空时由 mouseup 决定位置，否则键盘/程序选中也会冒出来。
    t.onSelectionChange(() => {
      if (!selText()) pick = null;
    });
    t.onScroll(() => {
      pick = null;
    });

    // 拖分割线 / 窗口 resize / 右栏最大化 —— 全走这一条
    ro = new ResizeObserver(() => (dragging.active ? scheduleFitDrag() : doFit()));
    ro.observe(host);

    // 主题切换:重取一遍 CSS 变量(否则亮色主题下终端还是暗的)
    const mo = new MutationObserver(() => {
      if (term) term.options.theme = themeOptions();
    });
    mo.observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme'] });

    if (isBg) connectWs(bgId);
    else void openShell();

    return () => {
      disposed = true;
      mo.disconnect();
      ro?.disconnect();
      ro = null;
      if (fitTimer) {
        clearTimeout(fitTimer);
        fitTimer = null;
      }
      try {
        ws?.close();
      } catch {
        /* 已经断了 */
      }
      ws = null;
      if (termId) api.termClose(termId).catch(() => {});
      termId = null;
      writer.dispose();
      t.dispose();
      term = null;
      fitAddon = null;
    };
  });

  // 切回这个 tab:布局刚从 display:none 恢复,等一帧再量
  $effect(() => {
    if (!active) {
      pick = null;
      return;
    }
    requestAnimationFrame(() => doFit());
  });

  // 会话的生效目录变了（「···」菜单里改了工作目录 / 切了会话）⇒ 终端重开到新目录
  $effect(() => {
    if (isBg) return; // 后台任务的目录是起进程时定死的,不跟着会话切
    if (!term) return; // xterm 还没挂 —— onMount 里的 openShell 会带着新 workdir 走
    if (workdir !== openedDir) void restart();
  });
</script>

<div
  class="tp"
  class:drop-hot={dropHot}
  bind:this={tpEl}
  role="application"
  aria-label="终端"
  ondragover={onTermDragOver}
  ondragleave={onTermDragLeave}
  ondrop={onTermDrop}
  onmousedown={rememberDown}
  onmouseup={showPickAt}
>
  <div class="tp-host" bind:this={host}></div>

  {#if pick}
    <SelToolbar x={pick.x} y={pick.y} add={addSelection} dismiss={() => (pick = null)} />
  {/if}

  {#if err}
    <div class="tp-msg">{err}</div>
  {/if}

  {#if notice}
    <TermNotice text={notice.text} btn={notice.btn} />
  {/if}
</div>

<style>
  .tp {
    position: relative;
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    padding: 6px 2px 4px 8px;
    background: var(--color-surface-sunken);
    box-sizing: border-box;
  }

  .tp-host {
    flex: 1;
    min-height: 0;
    overflow: hidden;
  }

  /* 拖着东西停在终端上：一圈内描边就够（不写字 —— 拖进来会直接出现在光标处，那才是反馈） */
  .tp.drop-hot {
    box-shadow: inset 0 0 0 2px var(--color-primary);
  }

  /* 选中浮标的那一枚按钮组在 `SelToolbar.svelte`（三处共用一份，样式也在那儿） */

  .tp-msg {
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

  /* 状态胶囊（已退出 / 连接断了）在 `TermNotice.svelte`，两处终端共用一份 */
</style>
