<script lang="ts">
  import { errState, clearErrors, dismissError } from '$lib/stores/errors.svelte';

  // 错误弹窗（2026-10-22 用户拍板）：不用右下角小浮层 —— 单行截断「错误文字都看不全」。
  // 来错误 = 居中弹窗**完整**列出（消息不截断），每条右侧一个 × 关掉它。
  // 二版（同日，用户嫌「N 个错误」标题 / 来源 tag / 时间戳 / 底部大按钮全是噪音）：
  // 弹窗里只留**错误本身** —— 红点 + 人话全文；来源和堆栈去 console（pushError 留了）。
  // 三版（2026-10-23 用户）：底部常驻「关闭」—— 单条时只有一个小 × 不够显眼。
  // **全应用唯一的错误出口**：`toast('err')` 已删，操作失败一律 `pushError()`。
  // fatal = 全屏兜底（boundary）正在显示 —— 弹窗让位，同一错误不摆两处。
  // 状态在 store 里（`setFatal`），不再由外面传 prop：两个入口容易各说各话。
</script>

{#if !errState.fatal && errState.list.length > 0}
  <div class="err-mask pj-in-fade" role="presentation">
    <div class="err-modal pj-in-modal" role="alertdialog" aria-modal="true" aria-label="错误">
      <div class="em-body">
        {#each errState.list as e (e.id)}
          <div class="em-item">
            <span class="em-dot"></span>
            <div class="em-main pj-selectable">
              <div class="em-msg">{e.message}</div>
              {#if e.detail}
                <details class="em-detail">
                  <summary>细节</summary>
                  <pre>{e.detail}</pre>
                </details>
              {/if}
            </div>
            <button class="em-del" onclick={() => dismissError(e.id)} aria-label="关闭这条">×</button>
          </div>
        {/each}
      </div>

      <div class="em-foot">
        <button class="dlg-btn" onclick={clearErrors}>
          {errState.list.length > 1 ? '全部关闭' : '关闭'}
        </button>
      </div>
    </div>
  </div>
{/if}

<style>
  /* 压过一切模态（1000/1100）与发现群弹窗（1400）：沿用 Toast 档 2000。别加 backdrop-filter。 */
  .err-mask {
    position: fixed;
    inset: 0;
    z-index: 2000;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 24px;
    background: rgba(0, 0, 0, 0.42);
  }
  .err-modal {
    display: flex;
    flex-direction: column;
    width: 420px;
    max-width: calc(100vw - 48px);
    max-height: calc(100vh - 96px);
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-lg);
    background: var(--color-surface);
    box-shadow: var(--shadow-modal);
    font-family: var(--font-ui);
    overflow: hidden;
  }

  .em-body {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 4px 14px;
  }
  /* 一条 = [红点] 消息 ……… [×] */
  .em-item {
    display: flex;
    align-items: flex-start;
    gap: 9px;
    padding: 11px 0;
    border-bottom: 1px solid var(--color-border-weak);
  }
  .em-item:last-child {
    border-bottom: none;
  }
  .em-dot {
    flex: 0 0 auto;
    width: 7px;
    height: 7px;
    margin-top: 5px; /* 对齐消息第一行 */
    border-radius: 50%;
    background: var(--color-danger);
  }
  .em-main {
    flex: 1;
    min-width: 0;
  }
  /* 消息**完整**铺开（这次改弹窗就是为了一屏看全） */
  .em-msg {
    font-size: 12.5px;
    line-height: 1.5;
    color: var(--color-text);
    white-space: pre-wrap;
    word-break: break-word;
  }
  .em-del {
    flex: 0 0 auto;
    width: 18px;
    height: 18px;
    margin-top: 1px;
    border: none;
    border-radius: 50%;
    background: transparent;
    color: var(--color-text-muted);
    font-size: 13px;
    line-height: 1;
    cursor: pointer;
  }
  .em-del:hover {
    background: var(--color-press);
    color: var(--color-text);
  }

  /* 堆栈这类开发者信息：默认折叠，要看再点开 */
  .em-detail {
    margin-top: 5px;
  }
  .em-detail summary {
    font-size: 11px;
    color: var(--color-text-muted);
    cursor: pointer;
    user-select: none;
  }
  .em-detail pre {
    margin: 5px 0 0;
    padding: 8px;
    max-height: 180px;
    overflow: auto;
    background: var(--color-surface-sunken);
    border-radius: var(--radius-sm);
    font-family: var(--font-mono);
    font-size: 11px;
    line-height: 1.4;
    color: var(--color-text-secondary);
    white-space: pre-wrap;
    word-break: break-word;
  }

  /* 底部常驻「关闭」：单条时给一个明确的出口；多条时变「全部关闭」，
     逐条关仍走每条右侧的 ×。走全站统一弹窗按钮（.dlg-btn），不抢错误的视线。 */
  .em-foot {
    display: flex;
    justify-content: flex-end;
    padding: 8px 14px;
    border-top: 1px solid var(--color-border-weak);
  }
</style>
