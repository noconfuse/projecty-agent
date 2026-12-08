<script lang="ts">
  // 启用开关（2026-10-22 用户：卡片右上角用 switch，别再用勾选框）。
  //
  // **唯一出口** —— 机器人卡片、定时任务卡片都走它，免得两处各画一个长得不一样的开关。
  //
  // 为什么是 `<button role="switch">` 而不是 `<input type="checkbox">`：
  // 原生 checkbox 的外观在 WKWebView 里不受控（跟 TimePicker 不用 `<input type="time">`
  // 是同一个理由）；这里要的是「轨道 + 圆点」的确定长相。
  //
  // ⚠️ 点它**不会**冒泡给外层卡片 —— 卡片本体是 `role="button"`（点了进详情 / 进会话），
  //    开关必须只切自己，否则一拨开关就顺带跳走了。调用方不用再包 stopPropagation。
  /// `large` = 主开关尺寸：给「一个开关统管下面一列开关」的场景用（无人值守浮层的总开关），
  /// 尺寸差本身就是层级差，不用再给主开关另造一套控件。
  let {
    checked,
    disabled = false,
    large = false,
    title = '',
    onchange
  }: {
    checked: boolean;
    disabled?: boolean;
    large?: boolean;
    title?: string;
    onchange: (next: boolean) => void;
  } = $props();
</script>

<button
  type="button"
  class="sw"
  class:on={checked}
  class:lg={large}
  role="switch"
  aria-checked={checked}
  {disabled}
  {title}
  onclick={(e) => {
    e.stopPropagation();
    if (!disabled) onchange(!checked);
  }}
  onkeydown={(e) => e.stopPropagation()}
>
  <span class="sw-knob"></span>
</button>

<style>
  .sw {
    flex: none;
    position: relative;
    width: 30px;
    height: 17px;
    padding: 0;
    border: none;
    border-radius: 999px;
    background: var(--color-border-strong);
    cursor: pointer;
    transition: background var(--transition-fast);
  }
  .sw:hover:not(:disabled) {
    background: var(--color-text-muted);
  }
  .sw.on {
    background: var(--color-primary);
  }
  .sw.on:hover:not(:disabled) {
    background: var(--color-primary-strong);
  }
  .sw:disabled {
    opacity: 0.45;
    cursor: default;
  }
  /* 圆点恒白：亮 / 暗两套主题下压在轨道上都看得清，不为它单开一个色令牌 */
  .sw-knob {
    position: absolute;
    top: 2px;
    left: 2px;
    width: 13px;
    height: 13px;
    border-radius: 50%;
    background: #fff;
    box-shadow: 0 1px 2px rgb(0 0 0 / 0.28);
    transition: transform var(--transition-fast);
  }
  .sw.on .sw-knob {
    transform: translateX(13px);
  }
  .sw.lg {
    width: 36px;
    height: 20px;
  }
  .sw.lg .sw-knob {
    width: 16px;
    height: 16px;
  }
  .sw.lg.on .sw-knob {
    transform: translateX(16px);
  }
</style>
