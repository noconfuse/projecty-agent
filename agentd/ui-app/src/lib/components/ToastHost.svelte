<script lang="ts">
  // 顶部居中一闪而过的小提示（「已保存」「已切换到 Cursor」）。
  //
  // **唯一出口** —— 全应用只有这一处画 toast，别再自己拼一个浮层。
  // 2026-11-25 用户定稿：位置在视口**顶部中间**（不挡正文），视觉要轻、有呼吸感；
  // 底色和文字都走主题语义 token（`surface-raised` / `text-secondary`），只在成功态
  // 用一枚主题色小勾点缀 —— 不用实心主题色块压住页面，明暗主题都自动跟随。
  // 只管成功 / 信息；**报错走 ErrorOverlay**（居中弹窗 + 关闭按钮，2026-10-23 用户）。
  import { toasts, dismissToast } from '$lib/toast.svelte';
</script>

{#if toasts.list.length}
  <div class="toasts" role="status" aria-live="polite">
    {#each toasts.list as t (t.id)}
      <button
        class="t {t.kind}"
        class:pj-in-pop={!t.leaving}
        class:pj-out-pop={t.leaving}
        onclick={() => dismissToast(t.id)}
        title="点掉"
      >
        {#if t.kind === 'ok'}<span class="tick" aria-hidden="true">✓</span>{/if}
        <span>{t.text}</span>
      </button>
    {/each}
  </div>
{/if}

<style>
  .toasts {
    position: fixed;
    top: 14px;
    left: 0;
    right: 0;
    z-index: 1700;
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 8px;
    pointer-events: none;
  }
  .t {
    pointer-events: auto;
    display: inline-flex;
    align-items: center;
    gap: 8px;
    max-width: min(420px, 80vw);
    padding: 8px 16px;
    border: 1px solid var(--color-border-weak);
    border-radius: 999px;
    background: color-mix(in srgb, var(--color-surface-raised) 88%, transparent);
    backdrop-filter: blur(10px);
    box-shadow: 0 4px 16px color-mix(in srgb, var(--color-text) 12%, transparent);
    color: var(--color-text-secondary);
    font-size: 12px;
    font-weight: 400;
    line-height: 1.4;
    text-align: center;
    cursor: pointer;
    word-break: break-word;
  }
  /* 成功态只给一枚主题色小勾，不把整块背景染成主题色 —— 轻一点，明暗主题都跟得住。 */
  .tick {
    flex: none;
    color: var(--color-primary);
    font-size: 13px;
    font-weight: 600;
  }
  /* 退场期间整条挂掉点击（共享类 `.pj-out-pop` 也设了，但本组件的 `.t` 作用域选择器
     权重更高，得在本地补一句才压得住）。 */
  .t.pj-out-pop {
    pointer-events: none;
  }
</style>
