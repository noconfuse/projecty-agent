<script lang="ts">
  // 主题切换按钮:一颗 icon 循环三档(暗色 → 浅色 → 跟随系统),每档一个图标,
  // 点一下切到下一档并立即生效 —— 不弹菜单(用户 2026-11-04:「不要浮层,就一个 icon,
  // 不同状态的 icon 表达」)。当前是哪档看图标就知道,悬停有 title 兜底。
  import Icon from '$lib/components/Icon.svelte';
  import { THEME_OPTIONS, setThemePreference, theme, type ThemePreference } from '$lib/stores/theme.svelte';

  // 档位 → 图标。月亮=暗色、太阳=浅色、显示器=跟随系统(不是一种配色,是选择方式)。
  const ICONS: Record<ThemePreference, 'moon' | 'sun' | 'monitor'> = {
    dark: 'moon',
    light: 'sun',
    system: 'monitor'
  };

  const current = $derived(THEME_OPTIONS.find((item) => item.value === theme.preference) ?? THEME_OPTIONS[0]);

  function cycle() {
    const idx = THEME_OPTIONS.findIndex((item) => item.value === theme.preference);
    const next = THEME_OPTIONS[(idx + 1) % THEME_OPTIONS.length]!;
    setThemePreference(next.value);
  }
</script>

<button
  class="trigger"
  onclick={cycle}
  title={`主题:${current.label}（点击切换）`}
  aria-label={`主题:${current.label}，点击切换到下一档`}
>
  <Icon name={ICONS[theme.preference]} size={15} />
</button>

<style>
  /* 和底栏另外两颗图标按钮(+page.svelte 的 .ghost)同一配方 —— 那是作用域样式
     子组件吃不到,这里按它的尺寸/配色再写一份。 */
  .trigger {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex: 0 0 auto;
    width: 28px;
    height: 28px;
    padding: 0;
    border: none;
    border-radius: 6px;
    background: transparent;
    color: var(--color-text-muted);
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .trigger:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
</style>
