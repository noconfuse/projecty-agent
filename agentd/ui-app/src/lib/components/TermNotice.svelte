<script lang="ts">
  // 终端底部那一颗状态胶囊：一句话说清「这块终端现在怎么了」，最多再给一颗按钮。
  //
  // 两处终端共用（右栏 `TermPanel`、中栏 `ExecTerm`）：样式原来只写在 TermPanel 里
  // （`.tp-exit`），中栏要加断线提示就得抄一份 —— 收在这儿只留一份。
  //
  // ⚠️ 「重开」和「重连」是**两件事**，由调用方按状态给其中一颗：那条 shell 可能还在跑
  //    的时候只能「重连」（重开 = 换一个进程，等于把用户的 dev server 杀了）。
  let {
    text,
    btn
  }: {
    /// 状态那一句话
    text: string;
    /// 唯一那颗按钮；不给就只说状态，不催用户动手
    btn?: { label: string; run: () => void };
  } = $props();
</script>

<div class="tn" role="status">
  <span>{text}</span>
  {#if btn}
    <button class="tn-btn" type="button" onclick={btn.run}>{btn.label}</button>
  {/if}
</div>

<style>
  .tn {
    position: absolute;
    left: 50%;
    bottom: 14px;
    display: flex;
    align-items: center;
    gap: 4px;
    padding: 4px 8px 4px 10px;
    border: 1px solid var(--color-border);
    border-radius: 999px;
    background: var(--color-surface-raised);
    font-size: 11px;
    color: var(--color-text-muted);
    transform: translateX(-50%);
    box-shadow: 0 4px 14px rgba(0, 0, 0, 0.25);
    white-space: nowrap;
  }

  /* 「重开 / 重连」别再套一层胶囊：外层 `.tn` 本身就是胶囊，里面再来一个圆角块并排
     看着像「两个 chip 工具」（2026-10-26 用户指着这儿问）。做成文字按钮，hover 才出底色。 */
  .tn-btn {
    height: 20px;
    padding: 0 6px;
    border: none;
    border-radius: 6px;
    background: transparent;
    color: var(--color-primary);
    font-size: 11px;
    font-weight: 500;
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .tn-btn:hover {
    background: var(--color-primary-soft);
    color: var(--color-primary-strong);
  }
</style>
