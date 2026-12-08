<script lang="ts">
  // 纯线条图标(Notion 风格:stroke 1.5、currentColor、无边框无底色)。
  // 用法:`<Icon name="plus" />`;尺寸走 CSS `width/height`,颜色走 `color`。
  export type Name =
    | 'plus'
    | 'minus'
    | 'sun'
    | 'moon'
    | 'panel-left'
    | 'maximize'
    | 'restore'
    | 'close'
    | 'chevron-down'
    | 'chevron-up'
    | 'chevron-right'
    | 'chevron-left'
    | 'arrow-up'
    | 'arrow-down'
    | 'code'
    | 'search'
    | 'settings'
    | 'panel-right'
    | 'outline'
    | 'split-view'
    | 'eye'
    | 'eye-off'
    | 'pointer'
    | 'check'
    | 'todo'
    | 'zap'
    | 'folder'
    | 'file'
    | 'image'
    | 'video'
    | 'refresh'
    | 'external'
    | 'dot'
    | 'bell'
    | 'terminal'
    | 'globe'
    | 'link'
    | 'shield'
    | 'shield-alert'
    | 'edit'
    | 'test'
    | 'delete'
    | 'save'
    | 'copy'
    | 'undo'
    | 'alert'
    | 'reveal'
    | 'send'
    | 'stop'
    | 'think'
    | 'compress'
    | 'command'
    | 'wrench'
    | 'bot'
    | 'chat'
    | 'chat-plus'
    | 'clock'
    | 'more'
    | 'grid'
    | 'activity'
    | 'more-vertical'
    | 'message-square'
    | 'quote'
    | 'trash'
    | 'monitor'
    | 'diff'
    | 'inbox';

  let { name, size = 16 }: { name: Name; size?: number } = $props();
</script>

<svg
  class="ico"
  width={size}
  height={size}
  viewBox="0 0 24 24"
  fill="none"
  stroke="currentColor"
  stroke-width="1.5"
  stroke-linecap="round"
  stroke-linejoin="round"
  aria-hidden="true"
>
  {#if name === 'plus'}
    <path d="M12 5v14M5 12h14" />
  {:else if name === 'minus'}
    <path d="M5 12h14" />
  {:else if name === 'sun'}
    <circle cx="12" cy="12" r="4" />
    <path d="M12 2v2M12 20v2M4.9 4.9l1.4 1.4M17.7 17.7l1.4 1.4M2 12h2M20 12h2M4.9 19.1l1.4-1.4M17.7 6.3l1.4-1.4" />
  {:else if name === 'moon'}
    <path d="M21 12.8A9 9 0 1 1 11.2 3a7 7 0 0 0 9.8 9.8z" />
  {:else if name === 'panel-left'}
    <rect x="3" y="4" width="18" height="16" rx="2" />
    <path d="M9 4v16" />
  {:else if name === 'maximize'}
    <path d="M15 3h6v6M9 21H3v-6" />
    <path d="M21 3l-7 7M3 21l7-7" />
  {:else if name === 'restore'}
    <path d="M4 14h6v6M20 10h-6V4" />
    <path d="M14 10l7-7M3 21l7-7" />
  {:else if name === 'close'}
    <path d="M18 6 6 18M6 6l12 12" />
  {:else if name === 'chevron-down'}
    <path d="m6 9 6 6 6-6" />
  {:else if name === 'chevron-up'}
    <path d="m18 15-6-6-6 6" />
  {:else if name === 'chevron-right'}
    <path d="m9 6 6 6-6 6" />
  {:else if name === 'chevron-left'}
    <path d="m15 6-6 6 6 6" />
  {:else if name === 'arrow-up'}
    <!-- 用量行专用（`ai-meta`）：一进一出，跟「发送」那枚长杆箭头区分开 -->
    <path d="M12 18.5V6.5" />
    <path d="m7.5 11 4.5-4.5 4.5 4.5" />
  {:else if name === 'arrow-down'}
    <path d="M12 5.5v12" />
    <path d="m7.5 13 4.5 4.5 4.5-4.5" />
  {:else if name === 'code'}
    <path d="m8.5 8-4 4 4 4M15.5 8l4 4-4 4" />
  {:else if name === 'search'}
    <circle cx="11" cy="11" r="7" />
    <path d="m21 21-4.3-4.3" />
  {:else if name === 'settings'}
    <circle cx="12" cy="12" r="3" />
    <path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06A1.65 1.65 0 0 0 9 4.6h.09A1.65 1.65 0 0 0 10 3.09V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06A1.65 1.65 0 0 0 19.4 9v.09a1.65 1.65 0 0 0 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z" />
  {:else if name === 'dot'}
    <circle cx="12" cy="12" r="4" fill="currentColor" stroke="none" />
  {:else if name === 'pointer'}
    <path d="m4 3 7.5 17 2.2-6.4L20 11.4z" />
  {:else if name === 'edit'}
    <path d="M17 3a2.85 2.83 0 1 1 4 4L7.5 20.5 2 22l1.5-5.5Z" />
    <path d="m15 5 4 4" />
  {:else if name === 'test'}
    <path d="M9 3h6" />
    <path d="M10 3v6.5L4.6 19a2 2 0 0 0 1.8 3h11.2a2 2 0 0 0 1.8-3L14 9.5V3" />
    <path d="M8.5 15h7" />
  {:else if name === 'delete' || name === 'trash'}
    <path d="M3 6h18" />
    <path d="M8 6V4a1 1 0 0 1 1-1h6a1 1 0 0 1 1 1v2" />
    <path d="M19 6l-1 14a2 2 0 0 1-2 2H8a2 2 0 0 1-2-2L5 6" />
    <path d="M10 11v6M14 11v6" />
  {:else if name === 'more-vertical'}
    <circle cx="12" cy="5" r="1.3" fill="currentColor" stroke="none" />
    <circle cx="12" cy="12" r="1.3" fill="currentColor" stroke="none" />
    <circle cx="12" cy="19" r="1.3" fill="currentColor" stroke="none" />
  {:else if name === 'message-square'}
    <path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z" />
  {:else if name === 'inbox'}
    <!-- 通用空状态：一个空的收件盘 -->
    <path d="M22 12h-6l-2 3h-4l-2-3H2" />
    <path d="M5.45 5.11 2 12v6a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2v-6l-3.45-6.89A2 2 0 0 0 16.76 4H7.24a2 2 0 0 0-1.79 1.11z" />
  {:else if name === 'diff'}
    <!-- 代码变更：一张卡片 + 左删右增 —— 空状态和「变更」概念共用这一枚 -->
    <rect x="3" y="4" width="18" height="16" rx="3" />
    <path d="M7.5 9.5h4M7.5 13h2.5" />
    <path d="M16 8.5v5M13.5 11h5" />
  {:else if name === 'panel-right'}
    <rect x="3" y="4" width="18" height="16" rx="2" />
    <path d="M15 4v16" />
  {:else if name === 'outline'}
    <!-- 目录（代码变更 / 工作区那根可收起的目录栏）：三行递进缩进 = 大纲层级。
         ⚠️ 别用 `panel-right` 顶：跟右栏整体「收起」那枚撞图标（2026-11-15 用户）；
         也别画成抽屉 —— 用户点名要「代表目录的 icon」。
         开合状态由按钮的 `.on` 高亮表达，图标本身不带方向。 -->
    <path d="M4 6h16" />
    <path d="M8 12h12" />
    <path d="M12 18h8" />
  {:else if name === 'split-view'}
    <rect x="3" y="4" width="7.5" height="16" rx="1.5" />
    <rect x="13.5" y="4" width="7.5" height="16" rx="1.5" />
  {:else if name === 'eye'}
    <path d="M2.5 12S6 5.5 12 5.5 21.5 12 21.5 12 18 18.5 12 18.5 2.5 12 2.5 12z" />
    <circle cx="12" cy="12" r="2.8" />
  {:else if name === 'eye-off'}
    <path d="M10.6 6.1A9.6 9.6 0 0 1 12 6c6 0 9.5 6 9.5 6a17 17 0 0 1-3 3.7M6.4 7.8A17 17 0 0 0 2.5 12S6 18 12 18a9.4 9.4 0 0 0 3.4-.6" />
    <path d="M9.9 9.9a3 3 0 0 0 4.2 4.2" />
    <path d="M3 3l18 18" />
  {:else if name === 'check'}
    <path d="m5 12.5 4.5 4.5L19 7" />
  {:else if name === 'todo'}
    <path d="m3.5 7.4 1.9 1.9 3.1-3.4" />
    <path d="M12.5 7.8H21" />
    <path d="m3.5 16.4 1.9 1.9 3.1-3.4" />
    <path d="M12.5 16.8H21" />
  {:else if name === 'zap'}
    <path d="M13 2 3 14h9l-1 8 10-12h-9l1-8z" />
  {:else if name === 'folder'}
    <path d="M3 7.5A1.5 1.5 0 0 1 4.5 6h4l2 2.5h9A1.5 1.5 0 0 1 21 10v7.5a1.5 1.5 0 0 1-1.5 1.5h-15A1.5 1.5 0 0 1 3 17.5z" />
  {:else if name === 'file'}
    <path d="M13.5 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8.5z" />
    <path d="M13.5 3v5.5H19" />
  {:else if name === 'image'}
    <rect x="3" y="4.5" width="18" height="15" rx="2" />
    <circle cx="8.5" cy="10" r="1.5" />
    <path d="m21 15.5-4.5-4.5L6 19.5" />
  {:else if name === 'video'}
    <!-- 摄像机：机身 + 右侧镜头梯形（lucide video 同款形状） -->
    <rect x="2" y="6" width="14" height="12" rx="2" />
    <path d="m22 8-6 4 6 4V8Z" />
  {:else if name === 'refresh'}
    <path d="M20 11.5A8 8 0 1 0 18.4 16" />
    <path d="M20 4.5v6h-6" />
  {:else if name === 'external'}
    <path d="M14 4h6v6" />
    <path d="M20 4 11 13" />
    <path d="M18 14v4.5A1.5 1.5 0 0 1 16.5 20h-11A1.5 1.5 0 0 1 4 18.5v-11A1.5 1.5 0 0 1 5.5 6H10" />
  {:else if name === 'bell'}
    <!-- ⚠️ 这个图形在 24 viewBox 里**天生偏上**：纵向只占 y 2.5→19（中心 10.75），
         而 `maximize`(3→21) / `panel-right`(4→20) 的中心都在 12 —— 并排时会看着高一截。
         整体下移 1.25 把视觉中心对回 12；改图形不如改这里，一处修完全仓都正。 -->
    <g transform="translate(0 1.25)">
      <path d="M18 8.5a6 6 0 1 0-12 0c0 4.2-1.5 5.5-1.5 5.5h15S18 12.7 18 8.5z" />
      <path d="M13.7 18a2 2 0 0 1-3.4 0" />
    </g>
  {:else if name === 'terminal'}
    <rect x="3" y="4.5" width="18" height="15" rx="2" />
    <path d="m7 9.5 2.5 2.5L7 14.5" />
    <path d="M12.5 14.5H16" />
  {:else if name === 'globe'}
    <circle cx="12" cy="12" r="8.5" />
    <path d="M3.5 12h17" />
    <path d="M12 3.5c2.4 2.3 3.6 5.2 3.6 8.5S14.4 18.2 12 20.5c-2.4-2.3-3.6-5.2-3.6-8.5S9.6 5.8 12 3.5z" />
  {:else if name === 'link'}
    <path d="M10.5 13.5a4.6 4.6 0 0 0 6.5 0l2.6-2.6a4.6 4.6 0 0 0-6.5-6.5l-1.4 1.4" />
    <path d="M13.5 10.5a4.6 4.6 0 0 0-6.5 0l-2.6 2.6a4.6 4.6 0 0 0 6.5 6.5l1.4-1.4" />
  {:else if name === 'shield'}
    <path d="M12 3.2 19 6v6c0 4.4-2.9 7.4-7 8.8-4.1-1.4-7-4.4-7-8.8V6z" />
    <path d="m9 12 2.2 2.2L15.2 10" />
  {:else if name === 'shield-alert'}
    <path d="M12 3.2 19 6v6c0 4.4-2.9 7.4-7 8.8-4.1-1.4-7-4.4-7-8.8V6z" />
    <path d="M12 8.2v4" />
    <path d="M12 15.6h.01" />
  {:else if name === 'save'}
    <path d="M19 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h11l5 5v11a2 2 0 0 1-2 2z" />
    <path d="M17 21v-8H7v8M7 3v5h8" />
  {:else if name === 'copy'}
    <rect x="9" y="9" width="12" height="12" rx="2" />
    <path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1" />
  {:else if name === 'undo'}
    <path d="m9 14-5-5 5-5" />
    <path d="M4 9h10.5a5.5 5.5 0 0 1 0 11H11" />
  {:else if name === 'alert'}
    <path d="M12 4.2 21.2 20H2.8z" />
    <path d="M12 10v4.4M12 17.3v.1" />
  {:else if name === 'reveal'}
    <path d="M3 7.5A1.5 1.5 0 0 1 4.5 6h4l2 2.5h9A1.5 1.5 0 0 1 21 10v7.5a1.5 1.5 0 0 1-1.5 1.5h-15A1.5 1.5 0 0 1 3 17.5z" />
    <path d="m9 13 2 2 4-4" />
  {:else if name === 'send'}
    <path d="M12 19V5" />
    <path d="m5 12 7-7 7 7" />
  {:else if name === 'stop'}
    <rect x="7" y="7" width="10" height="10" rx="1.5" fill="currentColor" stroke="none" />
  {:else if name === 'think'}
    <path d="M9.5 3.5a4.5 4.5 0 0 0-2.3 8.4c.6.4 1 .9 1.2 1.6l.3 1h6.6l.3-1c.2-.7.6-1.2 1.2-1.6a4.5 4.5 0 0 0-2.3-8.4 4.5 4.5 0 0 0-5 0z" />
    <path d="M9.5 17.5h5" />
    <path d="M10 20.5h4" />
  {:else if name === 'compress'}
    <!-- 上文压过一次：一只合口的箱子 —— 更早的那些折进去收着，模型还认得。 -->
    <rect x="2.5" y="4" width="19" height="4.5" rx="1" />
    <path d="M4.5 8.5V19a1.5 1.5 0 0 0 1.5 1.5h12a1.5 1.5 0 0 0 1.5-1.5V8.5" />
    <path d="M10 12.5h4" />
  {:else if name === 'command'}
    <path d="m5 8 4 4-4 4" />
    <path d="M11 16h8" />
  {:else if name === 'wrench'}
    <path d="M14.7 6.3a4.5 4.5 0 0 0-6 6L3 18l3 3 5.7-5.7a4.5 4.5 0 0 0 6-6L14 13l-3-3 3.7-3.7z" />
  {:else if name === 'bot'}
    <rect x="4.5" y="8" width="15" height="11.5" rx="3" />
    <path d="M12 8V4.8" />
    <circle cx="12" cy="3.6" r="1.1" />
    <path d="M9 12.6v1.6M15 12.6v1.6" />
    <path d="M2.8 12.5v2M21.2 12.5v2" />
  {:else if name === 'chat'}
    <path d="M21 11.5a8.5 8.5 0 0 1-8.5 8.5c-1.5 0-2.9-.35-4.1-1L3 21l2-5.4a8.5 8.5 0 1 1 16-4.1z" />
  {:else if name === 'chat-plus'}
    <!-- 「在此目录新建任务」：气泡里一个加号（跟顶部「新建任务」的裸 + 区分开） -->
    <path d="M21 11.5a8.5 8.5 0 0 1-8.5 8.5c-1.5 0-2.9-.35-4.1-1L3 21l2-5.4a8.5 8.5 0 1 1 16-4.1z" />
    <path d="M12 8.2v6.2M8.9 11.3h6.2" />
  {:else if name === 'clock'}
    <circle cx="12" cy="12" r="8.5" />
    <path d="M12 7v5.2l3.4 2" />
  {:else if name === 'more'}
    <circle cx="5" cy="12" r="1.3" fill="currentColor" stroke="none" />
    <circle cx="12" cy="12" r="1.3" fill="currentColor" stroke="none" />
    <circle cx="19" cy="12" r="1.3" fill="currentColor" stroke="none" />
  {:else if name === 'grid'}
    <rect x="3.5" y="3.5" width="7" height="7" rx="1.5" />
    <rect x="13.5" y="3.5" width="7" height="7" rx="1.5" />
    <rect x="3.5" y="13.5" width="7" height="7" rx="1.5" />
    <rect x="13.5" y="13.5" width="7" height="7" rx="1.5" />
  {:else if name === 'activity'}
    <path d="M3 12h4l3-8 4 16 3-8h4" />
  {:else if name === 'quote'}
    <!-- 对话引用：一对引号（跟 `message-square` 那条待处理消息区分开） -->
    <path d="M10 11.5H6.2a2.2 2.2 0 0 1-2.2-2.2V7.2A2.2 2.2 0 0 1 6.2 5h1.6A2.2 2.2 0 0 1 10 7.2v4.9c0 2-1.2 3.3-3 3.9" />
    <path d="M20 11.5h-3.8a2.2 2.2 0 0 1-2.2-2.2V7.2A2.2 2.2 0 0 1 16.2 5h1.6A2.2 2.2 0 0 1 20 7.2v4.9c0 2-1.2 3.3-3 3.9" />
  {:else if name === 'monitor'}
    <!-- 主题菜单「跟随系统」用：显示器 -->
    <rect x="3" y="4" width="18" height="12" rx="2" />
    <path d="M9 20h6M12 16v4" />
  {/if}
</svg>

<style>
  .ico {
    display: block;
    flex: 0 0 auto;
  }
</style>
