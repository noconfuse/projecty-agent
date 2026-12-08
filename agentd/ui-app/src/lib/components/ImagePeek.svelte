<script lang="ts">
  // 图放大看（2026-11-14）：右栏工作区里的图按栏宽缩，1440×900 的截图在 420px 栏里
  // 字根本看不清 —— 点一下盖一层看原尺寸。
  //
  // 它只是「看细节」，**不是第二种预览入口**：对话流里的地址 /「图片」签一律先去右栏
  // 工作区（`FilePanel`）；工作目录外的截图在那儿由 `/api/runs/media` 供给，照样能看。
  // 所以这里只认一个 `<img src>`，不碰路径、不摆工具栏。
  //
  // ⚠️ 不加 `backdrop-filter` —— WKWebView 里开一层毛玻璃必卡（RewindModal 里有同样的告诫）。
  let {
    src,
    label,
    onclose
  }: {
    src: string;
    /// 文件名（图下方那行说明）
    label: string;
    onclose: () => void;
  } = $props();

  // 会话调试目录会被自动清理：图取不到时说人话，别在全屏遮罩里挂一枚破图。
  let failed = $state(false);
</script>

<svelte:window
  onkeydown={(e) => {
    if (e.key === 'Escape') onclose();
  }}
/>

<!-- 点哪儿都关：这是「瞄一眼」的工具，不是查看器，不摆工具栏。 -->
<div
  class="mask"
  role="dialog"
  aria-modal="true"
  aria-label={label}
  tabindex="-1"
  onclick={onclose}
  onkeydown={(e) => {
    if (e.key === 'Enter' || e.key === ' ') onclose();
  }}
>
  <figure class="shot">
    {#if failed}
      <div class="gone">这张图已经不在了<span>会话的临时目录会自动清理</span></div>
    {:else}
      <img {src} alt={label} onerror={() => (failed = true)} />
    {/if}
    <figcaption>{label}</figcaption>
  </figure>
</div>

<style>
  .mask {
    position: fixed;
    inset: 0;
    z-index: 1200;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 32px;
    /* 比通用 `--color-scrim`(0.6) 压得更实：被看的常常就是另一张深色 UI 截图，
       底下 40% 透出来的界面文字会跟图里的字打架。放大看是「看图」，不是「看对话框」。 */
    background: rgba(8, 9, 10, 0.86);
    cursor: zoom-out;
    animation: peek-in 120ms var(--ease-out);
  }
  @keyframes peek-in {
    from {
      opacity: 0;
    }
  }
  .shot {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 8px;
    margin: 0;
    max-width: 100%;
    max-height: 100%;
    pointer-events: none;
  }
  .shot img {
    display: block;
    max-width: 100%;
    /* 留出下面那行文件名和上下留白 */
    max-height: calc(100vh - 120px);
    border-radius: var(--radius-md);
    object-fit: contain;
    /* 截图多为浅底：给它一圈极淡的边，暗色主题下不会糊进遮罩 */
    box-shadow: 0 0 0 1px var(--color-border-weak);
  }
  .gone {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 6px;
    padding: 32px 40px;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-md);
    color: #fff;
    font-size: 13px;
  }
  .gone span {
    opacity: 0.6;
    font-size: 11px;
  }
  .shot figcaption {
    max-width: 100%;
    overflow: hidden;
    font-size: 11px;
    color: #fff;
    opacity: 0.72;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  @media (prefers-reduced-motion: reduce) {
    .mask {
      animation: none;
    }
  }
</style>
