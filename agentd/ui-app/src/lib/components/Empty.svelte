<script lang="ts">
  // 全站唯一的空状态：一枚图标 + 一句说明（可选第二行补充）。
  // `size="sm"` = 菜单 / 下拉 / 窄树里用（一行横排）；默认 = 整块面板里用（圆框图标 + 竖排）。
  //
  // ⚠️ 空状态是「这里现在没有东西」，不是错误：错误信息仍用各处的红色文案；
  //    加载中仍用 `Loading`。别把三种状态混成同一种样子。
  import Icon, { type Name } from '$lib/components/Icon.svelte';

  let {
    icon = 'inbox',
    text,
    note = '',
    size = 'panel'
  }: { icon?: Name; text: string; note?: string; size?: 'sm' | 'panel' } = $props();
</script>

<div class="em" class:sm={size === 'sm'}>
  <span class="e-ico"><Icon name={icon} size={size === 'sm' ? 13 : 19} /></span>
  <span class="e-body">
    <span class="e-text">{text}</span>
    {#if note}<span class="e-note">{note}</span>{/if}
  </span>
</div>

<style>
  .em {
    display: flex;
    flex: 1 1 auto;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 10px;
    padding: 28px 16px;
    text-align: center;
  }
  .e-ico {
    display: grid;
    place-items: center;
    width: 40px;
    height: 40px;
    border: 1px solid var(--color-border-weak);
    border-radius: 50%;
    color: var(--color-text-faint);
  }
  .e-body {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 4px;
    min-width: 0;
  }
  .e-text {
    font-size: 12.5px;
    font-weight: 600;
    line-height: 1.45;
    color: var(--color-text-secondary);
  }
  .e-note {
    max-width: 300px;
    font-size: 11.5px;
    line-height: 1.5;
    color: var(--color-text-muted);
  }

  /* 菜单 / 下拉 / 窄树：一行横排，图标不带框 */
  .em.sm {
    flex-direction: row;
    flex-wrap: wrap;
    gap: 7px;
    padding: 14px 12px;
  }
  .em.sm .e-ico {
    width: auto;
    height: auto;
    border: 0;
    border-radius: 0;
    color: var(--color-text-muted);
    opacity: 0.7;
  }
  .em.sm .e-body {
    flex-direction: row;
    gap: 6px;
  }
  .em.sm .e-text {
    font-size: 12px;
    font-weight: 400;
    color: var(--color-text-muted);
  }
  .em.sm .e-note {
    font-size: 11.5px;
  }
</style>