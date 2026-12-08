<script lang="ts">
  import { onMount } from 'svelte';
  // 拆仓后前三个是网页端设计令牌的实体副本（见本仓 README「共享资产」）；
  // desktop.css 是客户端增量层，必须排在最后才压得住基准。
  import '$lib/styles/tokens.css';
  import '$lib/styles/globals.css';
  import '$lib/styles/components.css';
  import '$lib/styles/desktop.css';
  import { setFatal, humanize } from '$lib/stores/errors.svelte';
  import ErrorOverlay from '$lib/components/ErrorOverlay.svelte';
  import { trackScrollbarHover } from '$lib/scrollbars';

  let { children } = $props();

  // ── 全局挡「拖文件进来 = WebView 导航去渲染那个文件」──
  // 浏览器 / WKWebView 对**没有 drop 处理**的区域，drop 一个文件的默认动作是直接打开它
  // —— 整个应用被一张图 / 一个 PDF 顶掉，状态全丢。真正的落点（输入框 Composer）自己
  // 有 dragover/drop 处理、照样收文件成 chip；这里只把**其它区域**的默认导航掐掉
  // （preventDefault 不拦冒泡，Composer 的处理不受影响）。
  // ⚠️ dragover 也要 cancel：目标元素的 dragover 不取消，drop 事件根本不会发给它，
  //    而是直接走 WebView 自己的默认（导航）。
  onMount(() => {
    const kill = (e: DragEvent) => e.preventDefault();
    window.addEventListener('dragover', kill);
    window.addEventListener('drop', kill);
    return () => {
      window.removeEventListener('dragover', kill);
      window.removeEventListener('drop', kill);
    };
  });

  // 滚动条只在鼠标所在的那个可滚容器上显形（见 `scrollbars.ts`）。
  onMount(trackScrollbarHover);

  // ── 平台标记（挂 `<html>` 的 class）──
  // `plat-mac-projecty` = 「macOS + Projecty桌面窗口」—— 这个形态下后端把系统标题栏做成了
  // 「透明 + 内容延伸 + 三色灯 inset」，左栏第一行（`.left-tools`）和「展开侧栏」浮钮要给
  // 三色灯让位（≈ 84px），并把那一行设为 `-webkit-app-region: drag` 当拖拽区。
  //
  // 判定：UA 同时含 `Mac OS X`（WKWebView 在 mac 上的固有形态）和 `-projecty/`（我们自己
  // 塞的标识）。**故意不看平台版本号**：WKWebView 会冻结 `10_15_7`，但我们是「桌面窗口
  // 才需要让位」，跟系统版本无关 —— 浏览器里 Safari 访问 mac 也不该让位（它有原生标题栏）。
  // 非 mac 桌面（Windows / Linux）后端没做透明标题栏，也不需要让位 ⇒ 不加类。
  if (typeof document !== 'undefined' && typeof navigator !== 'undefined') {
    const ua = navigator.userAgent || '';
    if (ua.includes('Mac OS X') && ua.includes('-projecty/')) {
      document.documentElement.classList.add('plat-mac-projecty');
    }
  }

  // svelte:boundary 的 failed 回调拿到的是组件树里的渲染期异常。
  // ⚠️ **只开这一屏，不再 pushError**：全屏兜底 + 错误弹窗同时出现等于同一条错误摆两处
  //    （2026-10-28 用户报「为什么有两个错误弹窗」）。fatal 在 store 里，`pushError`
  //    见到它就直接丢掉，所以别的通道（window.onerror / unhandledrejection）也不会补一个。
  function onBoundaryError(error: unknown, reset: () => void) {
    setFatal(true);
    const err = error instanceof Error ? error : new Error(String(error));
    console.error('[projecty:boundary]', err.message, err.stack ?? '');
    return reset;
  }
</script>

<svelte:boundary onerror={onBoundaryError}>
  {@render children()}

  {#snippet failed(error, reset)}
    {@const raw = error instanceof Error ? error.message : String(error)}
    {@const human = humanize(raw)}
    <div class="boundary-fail">
      <div class="bf-title">界面出错了</div>
      <pre class="bf-msg">{human.message}</pre>
      <div class="bf-actions">
        <button class="bf-btn" onclick={() => location.reload()}>重新加载</button>
        <button
          class="bf-btn ghost"
          onclick={() => {
            setFatal(false);
            reset();
          }}
        >
          重试
        </button>
      </div>
      <details class="bf-stack">
        <summary>细节</summary>
        {#if human.detail}<pre>{human.detail}</pre>{/if}
        {#if error instanceof Error && error.stack}<pre>{error.stack}</pre>{/if}
      </details>
    </div>
  {/snippet}
</svelte:boundary>

<!-- 错误浮层挂在边界**外面**:边界自己崩了它也得能显示。
     全屏兜底显示期间浮层让位（store 里的 `fatal`）—— 同一错误不摆两处。 -->
<ErrorOverlay />

<style>
  .boundary-fail {
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    height: 100vh;
    gap: 14px;
    padding: 32px;
    background: var(--color-bg);
    color: var(--color-text);
    font-family: var(--font-ui);
  }
  .bf-title {
    font-size: 18px;
    font-weight: 600;
    color: var(--color-danger);
  }
  .bf-msg {
    max-width: 640px;
    margin: 0;
    padding: 10px 14px;
    background: var(--color-surface-sunken);
    border: 1px solid var(--color-border);
    border-radius: var(--radius-md);
    color: var(--color-text-secondary);
    font-family: var(--font-mono);
    font-size: 12px;
    white-space: pre-wrap;
    word-break: break-word;
  }
  .bf-actions {
    display: flex;
    gap: 8px;
  }
  .bf-btn {
    padding: 6px 14px;
    border: 1px solid var(--color-border);
    border-radius: var(--radius-md);
    background: var(--color-primary);
    color: var(--color-on-primary);
    font-size: 13px;
    cursor: pointer;
  }
  .bf-btn.ghost {
    background: transparent;
    color: var(--color-text-secondary);
  }
  .bf-btn:hover {
    filter: brightness(1.1);
  }
  .bf-stack {
    max-width: 640px;
    width: 100%;
    font-size: 12px;
    color: var(--color-text-muted);
  }
  .bf-stack pre {
    overflow: auto;
    max-height: 240px;
    font-family: var(--font-mono);
    white-space: pre-wrap;
    word-break: break-word;
  }
</style>
