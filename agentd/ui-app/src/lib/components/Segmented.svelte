<script lang="ts">
  /// 分段选择器（tab）：小选项集（2–4 个）的互斥单选。
  /// 范式出处 SchedulePanel / SkillsHub 的 `.seg` —— 2026-11-15 用户：这种小选项集
  /// 别用下拉菜单，tab 一眼能看到全部选项。
  let {
    /// 当前选中的值。
    value,
    /// 选项集（2–4 个为宜；更多选项或文案很长时仍用 `Dropdown`）。
    options,
    /// 选中变化回调（点任何一个 tab 都会触发，包括重复点当前项）。
    onchange,
    /// 无障碍标签（`aria-label`）。
    label
  }: {
    value: string;
    options: { value: string; label: string; title?: string }[];
    onchange: (v: string) => void;
    label?: string;
  } = $props();
</script>

<div class="seg" role="group" aria-label={label}>
  {#each options as o (o.value)}
    <button
      class:on={value === o.value}
      title={o.title}
      aria-pressed={value === o.value}
      onclick={() => onchange(o.value)}
    >{o.label}</button>
  {/each}
</div>

<style>
  .seg {
    display: inline-flex;
    /* 父容器若是 flex-column（如 SettingsModal 的 .fld），子项会被交叉轴拉到整列宽
       —— 显式收缩到内容宽（2026-11-15 用户：tab 该跟内容自适应） */
    width: fit-content;
    padding: 2px;
    border: 1px solid var(--color-border-weak);
    border-radius: 7px;
    background: var(--color-surface-sunken);
  }
  .seg button {
    padding: 3px 12px;
    border: none;
    border-radius: 5px;
    background: transparent;
    color: var(--color-text-muted);
    font-size: 12px;
    cursor: pointer;
    white-space: nowrap;
    transition:
      background var(--transition-fast),
      color var(--transition-fast);
  }
  .seg button:hover {
    color: var(--color-text);
  }
  .seg button.on {
    background: var(--color-surface);
    color: var(--color-text);
    font-weight: 600;
    box-shadow: 0 1px 2px rgb(0 0 0 / 0.12);
  }
</style>
