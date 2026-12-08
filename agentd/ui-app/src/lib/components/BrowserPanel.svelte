<script lang="ts">
  // 右栏「浏览器」:内嵌 iframe + 地址栏 + 后退/前进/刷新。
  //
  // 地址有两个来源:
  //   ① 助手调 `open_browser` 工具推来的(`/api/runs` 的 `web_urls`,SSE/轮询带出来);
  //   ② 用户自己在地址栏敲。
  //
  // ⚠️ iframe 被目标站点的 `X-Frame-Options` / CSP 挡住时,页面会是空白 ——
  //    跨域读不到状态,检测不了,所以留一个「用系统浏览器打开」的出口。
  import { chat } from '$lib/stores/chat.svelte';
  import { api, type BrowserCmd } from '$lib/api/client';
  import { browserCmds, claimBrowserCmd, settleBrowserCmd } from '$lib/stores/browserCmds.svelte';
  import { requestAttach, type PickedElement, type ConsoleEntry } from '$lib/chips.svelte';
  import Icon from '$lib/components/Icon.svelte';
  import Empty from '$lib/components/Empty.svelte';

  let { initialUrl = '' }: { initialUrl?: string } = $props();

  let hist = $state<string[]>([]);
  let hi = $state(-1);
  let input = $state('');
  let frame = $state<HTMLIFrameElement | null>(null);
  let err = $state<string | null>(null);

  const current = $derived(hi >= 0 ? (hist[hi] ?? '') : '');

  // ── 选取元素 ──
  //
  // iframe 是跨域的，SPA 读不到它的 DOM ⇒ 由 agentd 往**所有 frame** 注入探针
  // （`agentd/assets/browser-probe.js`），这里只负责发 start/stop 和收结果。
  // token 用来确认「这一份结果属于我这次选取」；`event.source` 再确认是当前 iframe 发的。
  let picking = $state(false);
  let pickToken = '';
  let pickTimer: ReturnType<typeof setTimeout> | undefined;

  // 只让本地开发页面可选：探针是原生注入的，别把它开在随便一个外网站上。
  const canPick = $derived(isLocalUrl(current));

  function isLocalUrl(raw: string): boolean {
    try {
      const u = new URL(raw);
      if (u.protocol !== 'http:' && u.protocol !== 'https:') return false;
      const h = u.hostname.replace(/^\[|\]$/g, '');
      return (
        h === 'localhost' ||
        h === '::1' ||
        h === '0.0.0.0' ||
        /^127\./.test(h) ||
        /^10\./.test(h) ||
        /^192\.168\./.test(h) ||
        /^172\.(1[6-9]|2\d|3[01])\./.test(h) ||
        /\.local$/.test(h)
      );
    } catch {
      return false;
    }
  }

  function stopPick(notify = true) {
    if (pickTimer) clearTimeout(pickTimer);
    pickTimer = undefined;
    if (picking && notify) frame?.contentWindow?.postMessage({ __projecty_pick__: 'stop' }, '*');
    picking = false;
  }

  function startPick() {
    if (!canPick) return;
    if (picking) {
      stopPick();
      return;
    }
    err = null;
    pickToken = crypto.randomUUID?.() ?? `${Date.now()}-${Math.random().toString(36).slice(2)}`;
    picking = true;
    frame?.contentWindow?.postMessage({ __projecty_pick__: 'start', token: pickToken }, '*');
    const win = frame?.contentWindow as (Window & { focus?: () => void }) | null;
    win?.focus?.(); // Esc 要落在 iframe 里
    // 探针没回应 ⇒ 页面没加载出来（X-Frame-Options）、或者当前根本不在桌面窗口里
    pickTimer = setTimeout(() => {
      if (!picking) return;
      stopPick(false);
      err = navigator.userAgent.includes('-projecty/')
        ? '页面没有响应元素选取（站点可能禁止了内嵌）。'
        : '元素选取只在桌面窗口里可用。';
    }, 900);
  }

  $effect(() => {
    const onMsg = (e: MessageEvent) => {
      const d = e.data as { __projecty_pick__?: string; token?: string; element?: PickedElement } | null;
      if (!d || typeof d !== 'object' || !d.__projecty_pick__) return;
      if (!picking || e.source !== frame?.contentWindow || d.token !== pickToken) return;
      if (d.__projecty_pick__ === 'ready') {
        if (pickTimer) clearTimeout(pickTimer);
        pickTimer = undefined;
        return;
      }
      if (d.__projecty_pick__ === 'cancel') {
        stopPick(false);
        return;
      }
      if (d.__projecty_pick__ === 'pick' && d.element) {
        stopPick(false);
        const el = d.element;
        requestAttach({
          kind: 'el',
          label: el.short_selector || el.selector || el.tag || '页面元素',
          el
        });
      }
    };
    window.addEventListener('message', onMsg);
    return () => window.removeEventListener('message', onMsg);
  });

  // 焦点还在外框上时按 Esc 也要退：iframe 里那份由探针处理。
  $effect(() => {
    if (!picking) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        stopPick();
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  });

  // ── 控制台报错 ──
  //
  // 探针在页面里包了 console.error / window.onerror / unhandledrejection，条数随
  // `console-count` 主动推过来；用户点按钮才把最近 20 条拉过来，落成一枚 chip。
  let logCount = $state(0);
  let consoleToken = '';
  let consoleTimer: ReturnType<typeof setTimeout> | undefined;

  // 换页面就把上一页的计数清零（新页面的探针会重新报数）
  $effect(() => {
    current;
    logCount = 0;
    consoleToken = '';
  });

  function grabConsole() {
    if (!canPick || !logCount) return;
    err = null;
    consoleToken = crypto.randomUUID?.() ?? `${Date.now()}-${Math.random().toString(36).slice(2)}`;
    const token = consoleToken;
    frame?.contentWindow?.postMessage({ __projecty_pick__: 'console-get', token }, '*');
    if (consoleTimer) clearTimeout(consoleTimer);
    consoleTimer = setTimeout(() => {
      if (consoleToken !== token) return;
      consoleToken = '';
      err = navigator.userAgent.includes('-projecty/')
        ? '页面没有响应控制台读取（站点可能禁止了内嵌）。'
        : '读取控制台只在桌面窗口里可用。';
    }, 900);
  }

  $effect(() => {
    const onMsg = (e: MessageEvent) => {
      if (e.source !== frame?.contentWindow) return;
      const d = e.data as {
        __projecty_pick__?: string;
        token?: string;
        count?: number;
        entries?: ConsoleEntry[];
      } | null;
      if (!d || typeof d !== 'object' || !d.__projecty_pick__) return;
      if (d.__projecty_pick__ === 'console-count') {
        logCount = Number(d.count) || 0;
        return;
      }
      if (d.__projecty_pick__ === 'console-data') {
        if (!consoleToken || d.token !== consoleToken) return;
        if (consoleTimer) clearTimeout(consoleTimer);
        consoleTimer = undefined;
        consoleToken = '';
        const entries = d.entries ?? [];
        if (!entries.length) {
          err = '控制台里没有报错。';
          return;
        }
        requestAttach({ kind: 'console', label: `控制台 · ${entries.length} 条报错`, logs: entries });
      }
    };
    window.addEventListener('message', onMsg);
    return () => {
      window.removeEventListener('message', onMsg);
      if (consoleTimer) clearTimeout(consoleTimer);
    };
  });

  $effect(() => () => stopPick(false));

  // ── 助手要「看一眼 / 动一下这一页」（`browser_probe` · `browser_act`）：这个 tab 就是执行器 ──
  //
  // 探针在页面里，界面只做三件事：确认这一页允许给它看（本机 / 内网）、把指令递进去、
  // 12 秒内把回话投回后端。交活**要么有结果，要么有一句为什么没有** —— 工具那侧等 25 秒，
  // 界面抢先一拍认输，模型就不会对着一片安静瞎猜。
  const PROBE_TIMEOUT = 12000;
  const ACTS = ['click', 'fill', 'press', 'scroll', 'reload'];
  let probe = $state<{ id: string; token: string; url: string; act: boolean } | null>(null);
  let probeTimer: ReturnType<typeof setTimeout> | undefined;
  let frameReady = $state(false);

  function clearProbe() {
    if (probeTimer) clearTimeout(probeTimer);
    probeTimer = undefined;
    probe = null;
  }

  /// 交活。`result` 原样进模型（成功是探针那段 JSON，失败是一句人话）—— 界面不解析结构。
  async function answerProbe(id: string, result: string) {
    settleBrowserCmd(id);
    if (probe?.id === id) clearProbe();
    try {
      await api.browserResolve(id, result);
    } catch {
      /* 409 = 工具那边已经等超时撤单，这条没人收了 —— 当无事发生 */
    }
  }

  function runProbe(cmd: BrowserCmd) {
    if (!claimBrowserCmd(cmd.id)) return;
    err = null;
    if (!isLocalUrl(cmd.url)) {
      void answerProbe(
        cmd.id,
        '这一页不是本机 / 内网地址，探针不开在别人家的站点上（外网页面用 `web_fetch` 读正文）。'
      );
      return;
    }
    const token = crypto.randomUUID?.() ?? `${Date.now()}-${Math.random().toString(36).slice(2)}`;
    probe = { id: cmd.id, token, url: cmd.url, act: ACTS.includes(cmd.action) };
    if (probeTimer) clearTimeout(probeTimer);
    probeTimer = setTimeout(() => {
      if (probe?.id !== cmd.id) return;
      void answerProbe(cmd.id, '右侧浏览器这一页没有回话（站点可能禁止内嵌，或者还没加载完）。');
    }, PROBE_TIMEOUT);
    frame?.contentWindow?.postMessage(
      {
        __projecty_pick__: 'cmd',
        token,
        id: cmd.id,
        action: cmd.action,
        selector: cmd.selector,
        // `browser_act` 用它带文本 / 按键名，`browser_probe` 的 `check` 用它带那份判定表（JSON 串）；
        // 其余动作这格是空的。通道就这三格，加第四格要后端、这里、探针三处一起动。
        value: cmd.value ?? ''
      },
      '*'
    );
  }

  // 换地址就重新等一次 load：没加载完就取，取到的是上一页的 DOM。
  // ⚠️ 这条**只读 `current`**，一次都不许读 `probe`：读了 `probe` 就等于「认领一条指令」
  //    也会把它重跑一遍，于是 `frameReady` 被自己清零，第二条指令永远没人接
  //    （2026-11-01 端到端实测：一轮里第一条成功、后面全超时）。
  let lastUrl = '';
  $effect(() => {
    const here = current;
    if (here !== lastUrl) {
      lastUrl = here;
      frameReady = false;
    }
  });

  // 手里那条对不上新地址（后退 / 前进 / 地址栏改口）就地认输，别让工具等满 25 秒。
  $effect(() => {
    const here = current;
    const p = probe;
    if (p && p.url !== here) void answerProbe(p.id, '右侧浏览器换页面了，这一条没执行。');
  });

  // 队列里这条**就是我这一页** ⇒ 领走。一次只干一条，剩下的排下一拍。
  $effect(() => {
    if (!frameReady || probe) return;
    for (const c of browserCmds.items) {
      if (c.url === current) {
        runProbe(c);
        return;
      }
    }
  });

  $effect(() => {
    const onMsg = (e: MessageEvent) => {
      if (e.source !== frame?.contentWindow) return;
      const d = e.data as {
        __projecty_pick__?: string;
        token?: string;
        id?: string;
        result?: string;
      } | null;
      if (!d || typeof d !== 'object' || d.__projecty_pick__ !== 'cmd-result') return;
      if (!probe || d.id !== probe.id || d.token !== probe.token) return;
      // 探针连「为什么取不到」都写成了现成的话（选择器没命中 / 语法不对），原样转过去。
      void answerProbe(probe.id, String(d.result ?? ''));
    };
    window.addEventListener('message', onMsg);
    return () => window.removeEventListener('message', onMsg);
  });

  // tab 被关掉 = 没人接了：当场认输，别让工具等满 25 秒还不知道发生了什么。
  // （effect 本体不读响应式 ⇒ 只在卸载时跑这一回清理；在 `$effect` 里读 `probe` 会变成
  //   「每次认领都立刻自己认输」。）
  $effect(() => {
    return () => {
      const p = probe;
      if (p) void answerProbe(p.id, '右侧浏览器那一页被关掉了，这一条没执行。');
    };
  });

  function normalize(raw: string): string {
    const s = raw.trim();
    if (!s) return '';
    if (/^[a-z][a-z0-9+.-]*:/i.test(s)) return s;
    return `http://${s}`;
  }

  function go(raw: string) {
    const u = normalize(raw);
    if (!u) return;
    // 在历史中间跳转 ⇒ 砍掉前面的
    if (hi >= 0 && hist[hi] === u) return;
    stopPick(false); // 页面要换了，选取状态作废
    hist = [...hist.slice(0, hi + 1), u];
    hi = hist.length - 1;
    input = u;
  }

  function back() {
    if (hi > 0) {
      stopPick(false);
      hi -= 1;
      input = current;
    }
  }

  function forward() {
    if (hi < hist.length - 1) {
      stopPick(false);
      hi += 1;
      input = current;
    }
  }

  function reload() {
    const f = frame;
    const u = current;
    if (!f || !u) return;
    stopPick(false);
    f.src = 'about:blank';
    setTimeout(() => {
      if (frame) frame.src = u;
    }, 30);
  }

  async function openExternal() {
    if (!current) return;
    try {
      await api.openUrl(current);
    } catch (e) {
      err = e instanceof Error ? e.message : String(e);
    }
  }

  function onKeydown(e: KeyboardEvent) {
    if (e.key === 'Enter') {
      e.preventDefault();
      go(input);
    }
  }

  // 初始地址(payload)。浏览器 tab 是**单例**(openTab 里 id 归一):挂载之后 payload 再变 =
  // 又有人点了「在浏览器里打开 X」—— 在同一个 tab 里导航过去,而不是干看着旧地址。
  // (`lastInitial` 记下已消费的地址:挂载时 effect 会白跑一次,不变就不重复导航。)
  let lastInitial = '';
  $effect(() => {
    if (initialUrl && initialUrl !== lastInitial) {
      lastInitial = initialUrl;
      go(initialUrl);
    }
  });

  // 助手推来的地址:取最新一条,和当前不同才导航
  let lastPushed = '';
  $effect(() => {
    const urls = chat.detail?.web_urls ?? [];
    const u = urls.length ? urls[urls.length - 1] : '';
    if (u && u !== lastPushed) {
      lastPushed = u;
      go(u);
    }
  });
</script>

<div class="bw">
  <div class="bw-bar">
    <button class="ic" onclick={back} disabled={hi <= 0} title="后退" aria-label="后退">
      <Icon name="chevron-left" size={14} />
    </button>
    <button
      class="ic"
      onclick={forward}
      disabled={hi >= hist.length - 1}
      title="前进"
      aria-label="前进"
    >
      <Icon name="chevron-right" size={14} />
    </button>
    <button class="ic" onclick={reload} disabled={!current} title="刷新" aria-label="刷新">
      <Icon name="refresh" size={14} />
    </button>
    <button
      class="ic"
      class:on={picking}
      onclick={startPick}
      disabled={!canPick}
      title={canPick
        ? picking
          ? '取消选取（Esc）'
          : '选取页面元素，发给助手'
        : '只有本地开发页面能选取元素'}
      aria-label="选取元素"
      aria-pressed={picking}
    >
      <Icon name="pointer" size={14} />
    </button>
    <button
      class="ic"
      class:has-err={logCount > 0}
      onclick={grabConsole}
      disabled={!canPick || !logCount}
      title={logCount ? `读取控制台报错（${logCount} 条），发给助手` : '控制台还没有报错'}
      aria-label="读取控制台报错"
    >
      <Icon name="alert" size={14} />
      {#if logCount > 0}
        <span class="ic-badge">{logCount > 9 ? '9+' : logCount}</span>
      {/if}
    </button>
    <input autocapitalize="off" autocorrect="off"
      class="bw-url"
      bind:value={input}
      onkeydown={onKeydown}
      placeholder="输入地址"
      spellcheck="false"
      aria-label="地址"
    />
    <button
      class="ic"
      onclick={openExternal}
      disabled={!current}
      title="用系统浏览器打开"
      aria-label="用系统浏览器打开"
    >
      <Icon name="external" size={14} />
    </button>
  </div>

  {#if err}
    <div class="bw-err">{err}</div>
  {:else if probe}
    <!-- 助手借这一页看一眼 / 点一下是给谁看的：给你。正在做的时候页面上要有一句话说这件事。 -->
    <div class="bw-note">
      {probe.act ? 'Projecty正在动这一页…' : 'Projecty正在读这一页…'}
    </div>
  {/if}

  <div class="bw-body">
    {#if !current}
      <Empty icon="globe" text="还没有地址" />
    {:else}
      <iframe
        bind:this={frame}
        class="bw-frame"
        src={current}
        title="内置浏览器"
        onload={() => {
          frameReady = true;
        }}
      ></iframe>
    {/if}
  </div>
</div>

<style>
  .bw {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
  }

  .bw-bar {
    flex: 0 0 auto;
    display: flex;
    align-items: center;
    gap: 2px;
    padding: 3px 6px;
  }
  .ic {
    position: relative;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex: 0 0 auto;
    width: 22px;
    height: 22px;
    border: none;
    border-radius: 5px;
    background: transparent;
    color: var(--color-text-muted);
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .ic:hover:not(:disabled) {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .ic:disabled {
    opacity: 0.35;
    cursor: default;
  }
  .ic.on {
    background: color-mix(in srgb, var(--color-primary) 16%, transparent);
    color: var(--color-primary);
  }
  /* 有报错：图标转危险色 + 右上角一枚计数 —— 不用点开就知道页面在报错 */
  .ic.has-err {
    color: var(--color-danger);
  }
  .ic-badge {
    position: absolute;
    top: 0;
    right: 0;
    min-width: 12px;
    height: 12px;
    padding: 0 3px;
    box-sizing: border-box;
    border-radius: 999px;
    background: var(--color-danger);
    color: #fff;
    font-family: var(--font-mono);
    font-size: 8.5px;
    line-height: 12px;
    text-align: center;
  }

  .bw-url {
    flex: 1;
    min-width: 0;
    height: 24px;
    padding: 0 8px;
    border: 1px solid var(--color-border-weak);
    border-radius: 5px;
    background: var(--color-surface);
    color: var(--color-text-secondary);
    font-family: var(--font-mono);
    font-size: 11px;
    outline: none;
    transition: border-color var(--transition-fast);
  }
  .bw-url:focus {
    border-color: var(--color-border-strong);
  }
  .bw-url::placeholder {
    color: var(--color-text-muted);
  }

  .bw-err {
    flex: 0 0 auto;
    padding: 4px 10px;
    font-size: 11px;
    color: var(--color-danger);
  }
  /* 跟报错同一格位置，只是中性色：这一行说的是「正在干什么」，不是「坏了」。 */
  .bw-note {
    flex: 0 0 auto;
    padding: 4px 10px;
    font-size: 11px;
    color: var(--color-text-muted);
  }

  .bw-body {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
    border-top: 1px solid var(--color-border-weak);
  }
    .bw-frame {
    flex: 1;
    min-height: 0;
    width: 100%;
    border: none;
    background: #fff;
  }
</style>