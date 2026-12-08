<script lang="ts">
  // 全屏浮层：临时看一眼云端详情页（项目 / 任务）。
  //
  // 三个真问题：
  //   ① iframe 抢键盘：焦点进 iframe 后外层 window 收不到 Esc ⇒ 靠探针从 iframe 里转发的
  //      `__projecty_esc__`，顶栏关闭按钮是保底（dev/浏览器无探针时一定好用）。
  //   ② 不加任何 transition（Svelte 退场靠 rAF，窗口遮挡时 rAF 停 ⇒ 幽灵遮罩吃全屏点击）。
  //   ③ z-index 1620/1621（压搜索面板 1580，在 ToastHost 1700 之下）。
  // 遮罩不接收点击关闭（避免点空白误关）—— 只有关闭按钮 / Esc 能关。
  //
  // 顶栏对齐 mac 桌面窗口的口径（跟左栏 `.left-tools` 同一套）：
  //   `plat-mac-projecty`（mac + Projecty桌面窗口，系统标题栏透明）下顶栏是**窗口拖拽区**
  //   （`-webkit-app-region: drag`），且 `padding-left: 84px` 给三色灯让位；按钮一律 `no-drag`
  //   否则点不动。全屏时系统把灯藏起来 ⇒ 收回那 84px（跟 `.left-tools` 全屏分支一致）。
  import Icon from '$lib/components/Icon.svelte';
  import { api } from '$lib/api/client';
  import { webDoc, closeWebDoc } from '$lib/stores/webDoc.svelte';
  import { isFullscreen } from '$lib/stores/fullscreen.svelte';
  import { toast } from '$lib/toast.svelte';

  // 顶栏只留「标题 + 关闭」：说明文字、外部浏览器快捷按钮都去掉了（2026-10-26 用户）。
  // `api`/`toast` 仍被 blocked 态（加载失败的兜底出口「用系统浏览器打开」）用着，保留。

  let frame = $state<HTMLIFrameElement | null>(null);
  /// 窗口是否全屏（mac 全屏时三色灯被系统藏起，顶栏不再让位 84px）。
  /// 读 stores/fullscreen 同一个出口：mac 用后端的系统通知，浏览器/Windows 用尺寸兜底。
  /// 浮层是 `position: fixed` 挂在 `.app` 之外，够不到 `.app.fullscreen` 的类，所以自己读状态；
  /// 但别再留一份尺寸判据 —— 那样外接屏/缩放下又会跟 +page 一样猜错。
  let closeBtn = $state<HTMLButtonElement | undefined>();
  let loaded = $state(false);
  /// iframe 一直没 load（X-Frame-Options / CSP / 断网）→ 给「用系统浏览器打开」出口（§4.6）
  let blocked = $state(false);
  let loadTimer: ReturnType<typeof setTimeout> | undefined;

  // url 一变（或重新打开）：重置加载态，重新计时。关掉后 early-return，不动状态。
  $effect(() => {
    webDoc.url;
    if (!webDoc.open) return;
    loaded = false;
    blocked = false;
    if (loadTimer) clearTimeout(loadTimer);
    loadTimer = setTimeout(() => {
      if (!loaded) blocked = true;
    }, 8000);
  });

  function onLoad() {
    loaded = true;
    blocked = false;
    if (loadTimer) clearTimeout(loadTimer);
  }

  function close() {
    if (loadTimer) clearTimeout(loadTimer);
    closeWebDoc();
  }

  // 打开即聚焦关闭按钮：焦点在浮层自己的顶栏（还没进 iframe）时 Esc 也能关（① 兜底路径）。
  $effect(() => {
    if (webDoc.open && closeBtn) closeBtn.focus();
  });

  // ① Esc（探针转发）：桌面窗口里探针原生注入所有 frame，iframe 里按 Esc 会 postMessage 出来。
  //   校验 source 是当前 iframe，别让别的 frame 误关。
  $effect(() => {
    if (!webDoc.open) return;
    const onMsg = (e: MessageEvent) => {
      if (e.source !== frame?.contentWindow) return;
      const d = e.data as { __projecty_esc__?: number } | null;
      if (d && typeof d === 'object' && d.__projecty_esc__) close();
    };
    window.addEventListener('message', onMsg);
    return () => window.removeEventListener('message', onMsg);
  });

  // ① 兜底：焦点在浮层顶栏（没进 iframe）时，外层 window 能收到 Esc ⇒ 关。
  //    面板已先 closePalette()，所以不会和 SearchPalette 的捕获阶段 Esc 撞（它 `!palette.open` 早早返回）。
  $effect(() => {
    if (!webDoc.open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        close();
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  });

  async function openExternal() {
    if (!webDoc.url) return;
    try {
      await api.openUrl(webDoc.url);
    } catch (e) {
      toast('info', e instanceof Error ? e.message : String(e));
    }
  }
</script>

{#if webDoc.open}
  <!-- ⚠️ 遮罩**不要**加 `transition`（见 §4.0.1 ②）。遮罩点击不关浮层（§4.0.1 ① B）。 -->
  <div class="wd-mask pj-in-fade" role="presentation"></div>
  <div class="wd pj-in-view" class:fullscreen={isFullscreen()} role="dialog" aria-modal="true" aria-label={webDoc.label || '详情'}>
    <div class="wd-bar">
      <span class="wd-label" title={webDoc.label}>{webDoc.label || '详情'}</span>
      <span class="wd-sp"></span>
      <button class="wd-x" bind:this={closeBtn} onclick={close} title="返回助手 (Esc)" aria-label="返回助手">
        <Icon name="chevron-left" size={15} />
        <span class="wd-x-text">返回助手</span>
      </button>
    </div>

    <div class="wd-body">
      {#if !blocked}
        <!-- onload 跨域成功加载也会触发；X-Frame-Options / CSP 挡住则不触发 ⇒ 落到 blocked -->
        <iframe
          bind:this={frame}
          class="wd-frame"
          src={webDoc.url}
          title={webDoc.label || '详情'}
          onload={onLoad}
        ></iframe>
      {/if}
      {#if !loaded && !blocked}
        <div class="wd-loading">加载中…</div>
      {/if}
      {#if blocked}
        <div class="wd-blocked">
          <div class="wd-blocked-title">页面打不开</div>
          <div class="wd-blocked-sub">
            目标站点可能禁止了内嵌（X-Frame-Options / CSP），或网络不通。
          </div>
          <button class="wd-ext2" onclick={openExternal}>用系统浏览器打开</button>
        </div>
      {/if}
    </div>
  </div>
{/if}

<style>
  .wd-mask {
    position: fixed;
    inset: 0;
    z-index: 1620;
    background: var(--color-scrim);
  }
  .wd {
    position: fixed;
    inset: 0;
    z-index: 1621;
    display: flex;
    flex-direction: column;
    background: var(--color-surface-raised);
  }

  .wd-bar {
    flex: 0 0 auto;
    display: flex;
    align-items: center;
    gap: 10px;
    height: 40px;
    padding: 0 8px 0 14px;
    border-bottom: 1px solid var(--color-border-weak);
    background: var(--color-surface-sunken);
  }
  /* mac 桌面窗口：顶栏整行是窗口拖拽区，并给三色灯让位 84px（跟左栏 `.left-tools` 同一套）。
     非 mac / 浏览器里没有 `plat-mac-projecty`，这条不生效 —— 顶栏就是普通一行。 */
  :global(html.plat-mac-projecty) .wd-bar {
    padding-left: 84px;
    -webkit-app-region: drag;
    app-region: drag;
  }
  /* 全屏时系统把三色灯藏起来，顶栏顶回最左，不再空着 84px */
  :global(html.plat-mac-projecty) .wd.fullscreen .wd-bar {
    padding-left: 14px;
  }
  /* 按钮必须 no-drag，否则点不动 */
  :global(html.plat-mac-projecty) .wd-bar button {
    -webkit-app-region: no-drag;
    app-region: no-drag;
  }
  .wd-label {
    font-size: 13px;
    font-weight: 600;
    color: var(--color-text);
    max-width: 40%;
    overflow: hidden;
    white-space: nowrap;
    text-overflow: ellipsis;
  }
  .wd-sp {
    flex: 1;
  }
  .wd-x {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    height: 28px;
    padding: 0 10px;
    border: none;
    border-radius: 6px;
    background: transparent;
    color: var(--color-text-muted);
    font-size: 12px;
    cursor: pointer;
  }
  .wd-x:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .wd-x-text {
    line-height: 1;
  }

  .wd-body {
    position: relative;
    flex: 1 1 auto;
    min-height: 0;
    display: flex;
  }
  .wd-frame {
    flex: 1;
    width: 100%;
    height: 100%;
    border: none;
    background: #fff;
  }
  .wd-loading {
    position: absolute;
    inset: 0;
    display: flex;
    align-items: center;
    justify-content: center;
    background: var(--color-surface-raised);
    color: var(--color-text-muted);
    font-size: 13px;
  }
  .wd-blocked {
    position: absolute;
    inset: 0;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 10px;
    background: var(--color-surface-raised);
    color: var(--color-text);
  }
  .wd-blocked-title {
    font-size: 14px;
    font-weight: 600;
  }
  .wd-blocked-sub {
    max-width: 320px;
    padding: 0 16px;
    text-align: center;
    font-size: 12px;
    color: var(--color-text-muted);
  }
  .wd-ext2 {
    margin-top: 4px;
    padding: 7px 14px;
    border: 1px solid var(--color-border-strong);
    border-radius: 7px;
    background: var(--color-surface);
    color: var(--color-text);
    font-size: 13px;
    cursor: pointer;
  }
  .wd-ext2:hover {
    background: var(--color-hover);
  }
</style>
