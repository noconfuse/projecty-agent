<script lang="ts">
  // 机器人平台品牌徽标：圆角方块底 + 白色图形（三家 app 图标的长相，卡片/选平台弹窗里
  // 一眼分清是谁家的机器人）。不走 Icon.svelte —— 那是 currentColor 线条图标体系，
  // 品牌徽标是固定配色的填充图形。
  // 飞书 / 企微 是简化手绘版（不是官方 logo 原稿）；钉钉用的是官方矢量路径
  // （Ant Design 的 DingdingOutlined，Apache-2.0），底色取钉钉官网 logo 的 #005FFF。
  export type Platform = 'feishu' | 'wecom' | 'dingtalk';

  let { platform, size = 14 }: { platform: Platform; size?: number } = $props();

  const BRAND: Record<Platform, { bg: string; label: string }> = {
    feishu: { bg: '#3370FF', label: '飞书' },
    wecom: { bg: '#07C160', label: '企业微信' },
    dingtalk: { bg: '#005FFF', label: '钉钉' }
  };
  const brand = $derived(BRAND[platform]);
</script>

<svg
  class="plat-ico"
  width={size}
  height={size}
  viewBox="0 0 24 24"
  role="img"
  aria-label={brand.label}
>
  <rect x="1.5" y="1.5" width="21" height="21" rx="5.5" fill={brand.bg} />
  {#if platform === 'feishu'}
    <!-- 纸飞机（飞书） -->
    <path
      fill="#fff"
      d="M18.9 5.1c.4-.4 1-.1 1 .4l-2 12.3c-.1.5-.7.8-1.1.5l-4.9-3.3-2.6 2.5c-.4.4-1.1.2-1.2-.4l-.7-4.2-5-1.6c-.5-.2-.6-.9-.1-1.2z"
    />
  {:else if platform === 'wecom'}
    <!-- W 字形（企业微信） -->
    <path
      d="M7 9l2.3 6.5 2.3-4.5 2.4 4.5 2.6-6.5"
      fill="none"
      stroke="#fff"
      stroke-width="2"
      stroke-linecap="round"
      stroke-linejoin="round"
    />
  {:else}
    <!-- 燕子（钉钉官方 logo） -->
    <svg x="3" y="3" width="18" height="18" viewBox="64 64 896 896">
      <path
        fill="#fff"
        d="M573.7 252.5C422.5 197.4 201.3 96.7 201.3 96.7c-15.7-4.1-17.9 11.1-17.9 11.1-5 61.1 33.6 160.5 53.6 182.8 19.9 22.3 319.1 113.7 319.1 113.7S326 357.9 270.5 341.9c-55.6-16-37.9 17.8-37.9 17.8 11.4 61.7 64.9 131.8 107.2 138.4 42.2 6.6 220.1 4 220.1 4s-35.5 4.1-93.2 11.9c-42.7 5.8-97 12.5-111.1 17.8-33.1 12.5 24 62.6 24 62.6 84.7 76.8 129.7 50.5 129.7 50.5 33.3-10.7 61.4-18.5 85.2-24.2L565 743.1h84.6L603 928l205.3-271.9H700.8l22.3-38.7c.3.5.4.8.4.8S799.8 496.1 829 433.8l.6-1h-.1c5-10.8 8.6-19.7 10-25.8 17-71.3-114.5-99.4-265.8-154.5z"
      />
    </svg>
  {/if}
</svg>

<style>
  .plat-ico {
    display: block;
    flex: 0 0 auto;
  }
</style>
