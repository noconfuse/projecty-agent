<script lang="ts">
  // 客户端图标：按 client id 给一个一眼能认的小标记，ClientPicker / ClientSelect 共用。
  // 2026-10-25 起**换成各家官方标**（原来那版「品牌感极简标记」是手绘的，不像官方，全部退役）：
  // 官方 SVG / 路径均于 2026-10-25 从官网或官方 brand 源抓取，出处见各分支注释。
  // ⚠️ Codex CLI 官方**没有**图形标（仓库 splash 只是终端截图；VS Code 插件用的是
  //   OpenAI 司标 knot，不能拿来当 Codex 的标）⇒ 保留大括号这个通用代码符号。
  // 仍然没有官方标的（Windsurf / Trae）走终端兜底；线条风（currentColor）只剩
  // Claude 星爆 / Codex 大括号 / WorkBuddy W 三个 —— 前者近似 Claude spark，
  // 后两个一个无官方标、一个是自家品牌。
  import Icon from '$lib/components/Icon.svelte';

  let { id, size = 13 }: { id: string; size?: number } = $props();

  const CUSTOM = [
    'claude-code',
    'codex',
    'cursor',
    'opencode',
    'workbuddy-cli',
    'kimi-code',
    'qoder'
  ];
  // 桌面版跟它家的 CLI 共用一个标记（同一个品牌，认得出比分得清重要）：
  // WorkBuddy 桌面版 = W、Claude Desktop = 星爆。Windsurf / Trae 没有品牌标记 ⇒ 终端兜底。
  const DESKTOP_ALIAS: Record<string, string> = {
    workbuddy: 'workbuddy-cli',
    claude: 'claude-code'
  };
  const custom = $derived(CUSTOM.includes(id) ? id : (DESKTOP_ALIAS[id] ?? null));
  const stock = $derived(custom ? null : id === 'assistant' ? ('bot' as const) : ('terminal' as const));
</script>

{#if stock}
  <Icon name={stock} {size} />
{:else}
  <svg class="ci" width={size} height={size} viewBox="0 0 24 24" aria-hidden="true">
    {#if custom === 'claude-code'}
      <!-- Claude 星爆（近似官方 spark，官方标是橙色放射星） -->
      <g fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round">
        <path d="M12 4.5v15M5.5 8l13 8M18.5 8l-13 8" />
      </g>
    {:else if custom === 'codex'}
      <!-- 大括号：官方无图形标，通用代码符号（见文件头说明） -->
      <g fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round">
        <path d="M9.5 5C7.5 5 7 6 7 7.5v2c0 1.5-.5 2.5-2 2.5 1.5 0 2 1 2 2.5v2C7 18 7.5 19 9.5 19" />
        <path d="M14.5 5c2 0 2.5 1 2.5 2.5v2c0 1.5.5 2.5 2 2.5-1.5 0-2 1-2 2.5v2c0 1.5-.5 2.5-2.5 2.5" />
      </g>
    {:else if custom === 'workbuddy-cli'}
      <!-- 自家品牌 W -->
      <g fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round">
        <path d="M4 5.5 7 18.5 12 9l5 9.5 3-13" />
      </g>
    {:else if custom === 'cursor'}
      <!-- 官方 app icon：cursor.com/favicon.svg（512 viewBox）。
           深色方 #14120b（官方是 squircle，24px 下圆角矩形看不出差）+ 等距立方体 #edecec -->
      <rect width="24" height="24" rx="5.4" fill="#14120b" />
      <svg x="0" y="0" width="24" height="24" viewBox="0 0 512 512">
        <path
          fill="#edecec"
          d="m415.035 156.35-151.503-87.4695c-4.865-2.8094-10.868-2.8094-15.733 0l-151.4969 87.4695c-4.0897 2.362-6.6146 6.729-6.6146 11.459v176.383c0 4.73 2.5249 9.097 6.6146 11.458l151.5039 87.47c4.865 2.809 10.868 2.809 15.733 0l151.504-87.47c4.089-2.361 6.614-6.728 6.614-11.458v-176.383c0-4.73-2.525-9.097-6.614-11.459zm-9.516 18.528-146.255 253.32c-.988 1.707-3.599 1.01-3.599-.967v-165.872c0-3.314-1.771-6.379-4.644-8.044l-143.645-82.932c-1.707-.988-1.01-3.599.968-3.599h292.509c4.154 0 6.75 4.503 4.673 8.101h-.007z"
        />
      </svg>
    {:else if custom === 'opencode'}
      <!-- 官方 favicon：opencode.ai/favicon.svg（512 viewBox）—— 黑底 #131010 + 白方框 + 灰块 #5A5858 -->
      <svg x="0" y="0" width="24" height="24" viewBox="0 0 512 512">
        <rect width="512" height="512" fill="#131010" />
        <path d="M320 224V352H192V224H320Z" fill="#5A5858" />
        <path
          fill-rule="evenodd"
          clip-rule="evenodd"
          d="M384 416H128V96H384V416ZM320 160H192V352H320V160Z"
          fill="white"
        />
      </svg>
    {:else if custom === 'kimi-code'}
      <!-- 官方标：kimi.com favicon + simple-icons kimi —— 黑底白 K + 右上蓝点 #1783FF。
           simple-icons 的 K+蓝点是 24 满幅的裸标，缩放 0.775 收进黑底圆角方里留边 -->
      <rect x="0.5" y="0.5" width="23" height="23" rx="5.4" fill="#000000" />
      <g transform="translate(2.7 2.5) scale(0.775)">
        <path
          fill="#FFFFFF"
          d="M9.41 13.388l8.447-8.377c.16-.16.07-.471-.14-.471h-4.55s-.1.02-.14.06l-9.099 9.029c-.14.14-.35.02-.35-.21V4.81c0-.15-.1-.27-.221-.27H.22c-.12 0-.22.12-.22.27v18.57c0 .15.1.27.22.27h3.137c.12 0 .22-.12.22-.27v-3.79c0-.08.03-.16.08-.21l2.826-2.796c.07-.07.16-.08.241-.03l7.546 5.551a8.9 8.9 0 0 0 4.018 1.493c.12.01.23-.11.23-.27V19.76c0-.14-.08-.25-.19-.26a5.8 5.8 0 0 1-2.355-.942l-6.533-4.73c-.14-.09-.15-.32-.03-.441"
        />
        <path
          fill="#1783FF"
          d="M21.765.351C22.998.351 24 1.353 24 2.586S22.998 4.82 21.765 4.82h-1.974c-.15 0-.26-.12-.26-.26V2.586A2.237 2.237 0 0 1 21.765.35"
        />
      </g>
    {:else if custom === 'qoder'}
      <!-- 官方标还原：浅灰圆角底 + 黑色两个交叠圆角环（qoder.com 官方 favicon / apple-touch-icon
           的造型）。官方 SVG 的两个 path 各 36KB（曲线拆成海量点），外部 PNG 在沙箱 /
           asset 协议下会加载失败（图标不显示），这里内联还原，零请求、跟其他图标同口径。 -->
      <rect width="24" height="24" rx="6" fill="#F3F3F4" />
      <g fill="none" stroke="#111111" stroke-width="2.4" stroke-linejoin="round">
        <!-- 两个交叠的圆角方环（横 + 竖），还原官方链环造型 -->
        <rect x="3.4" y="6.2" width="11" height="11" rx="4" transform="rotate(-16 8.9 11.7)" />
        <rect x="9.6" y="6.2" width="11" height="11" rx="4" transform="rotate(-16 15.1 11.7)" />
      </g>
    {/if}
  </svg>
{/if}

<style>
  .ci {
    display: block;
    flex: 0 0 auto;
  }
</style>
