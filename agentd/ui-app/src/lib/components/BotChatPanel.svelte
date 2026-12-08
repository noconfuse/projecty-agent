<script lang="ts">
  // 群会话的**中栏面板**（chat 视图模式，`runView.bot` + `runView.chatId` 驱动）。
  //
  // 长相跟普通会话一个口径：顶栏（40px sunken，跟 `.chat-bar` 同一条）+ 时间线流。
  // 顶栏 = 机器人状态灯 + 机器人名 · 群名；右侧齿轮**就地弹配置弹窗**（2026-10-25 用户：
  // 「点击为什么进入了自动化界面，期望在当前界面弹窗」）—— 弹窗挂在 `+page.svelte` 上，
  // 跟 hub 里点卡片用的是同一个 `botSel`，所以这里只要 selectBot 就够了，不换视图。
  //
  // ⚠️ 没有 Composer —— 群会话是**只读**的（活都在群里派：@ 机器人派活），
  //    底部不放输入框（放了也没处发）。
  import {
    runView,
    botCards,
    botStatus,
    botGroups,
    botPlatformLabel,
    selectBot
  } from '$lib/stores/bots.svelte';
  import { layout } from '$lib/stores/layout.svelte';
  import { threads } from '$lib/stores/chat.svelte';
  import Icon from '$lib/components/Icon.svelte';
  import NotificationBell from '$lib/components/NotificationBell.svelte';
  import UnattendedHub from '$lib/components/UnattendedHub.svelte';
  import PlatformIcon from '$lib/components/PlatformIcon.svelte';
  import BotTimeline from '$lib/components/BotTimeline.svelte';

  const card = $derived(botCards().find((b) => b.statusKey === runView.bot));
  const st = $derived(card ? botStatus(card) : { tone: 'off' as const, text: '未连接', short: '未连接' });

  /// 这个群对应的那条群会话（后端 `threads.im_items`，按 机器人 + 群 定位）。
  const imThread = $derived(
    threads.im_items.find((t) => t.bot === runView.bot && t.chat_id === runView.chatId) ?? null
  );
  /// 顶栏标题 —— 跟左栏**同一把尺子**：群名优先、其次会话标题。
  ///
  /// ⚠️ 以前这里显示的是**机器人名**，而 `botName()` 在用户没填名字时回落 `card.id`
  ///    （飞书就是 `cli_xxx` 那串 app_id）⇒ 顶栏左边永远挂着一串 id，认不出是哪个群
  ///    （2026-10-27 用户：「中栏标题依然是 chatid，使用任务列表的名字」）。
  /// ⚠️ 两条兜底里都**没有 chat_id**：认不出来就写「未命名群会话」，别拿 `oc_xxx` 当名字。
  const headTitle = $derived(
    ((imThread?.chat_name ?? '').trim() || (imThread?.title ?? '').trim() || '未命名群会话')
  );
  /// 机器人显示名：**只在用户真填了名字时**显示（`card.name`），不再回落 id。
  const botLabel = $derived((card?.name ?? '').trim());
  /// 这个群绑的Projecty项目（配置里的 `project_id`）。空 = 不显示这一节。
  const projectLabel = $derived(
    (botGroups(runView.bot).find((x) => x.chat_id === runView.chatId)?.project_id ?? '').trim()
  );

  /// 顶栏齿轮：**就地**弹这个机器人的配置弹窗（不跳 hub）。
  /// 弹窗由 `+page.svelte` 按 `botSel` 挂载，跟 hub 里点卡片完全同一条链路。
  function openConfig() {
    if (!card) return;
    selectBot(card.id, card.platform);
  }
</script>

<div class="bcp">
  <!-- 顶栏：跟普通会话 `.chat-bar` 同一条 40px 口径 -->
  <div class="bcp-bar" class:clear-lights={!layout.leftOpen} class:clear-right={!layout.rightOpen}>
    <!-- 状态灯：绿=在线、黄=连接中、红=连接失败、灰=未连接/已停用。
         ⚠️ 绿灯**不配文字**（2026-10-25 用户：「在线文字去掉，已经有绿色表示在线」）——
            只有非正常状态才补一句话，绿灯的含义是自明的。 -->
    <span
      class="bcp-dot"
      class:on={st.tone === 'on'}
      class:mid={st.tone === 'mid'}
      class:bad={st.tone === 'bad'}
      title={st.text}
    ></span>
    <span class="bcp-name" title={headTitle}>{headTitle}</span>
    <!-- 标题只占左侧；平台 / 机器人 / 项目一律靠右，排在齿轮、铃铛这些 icon 的左边
         （2026-10-27 用户：「标题栏左侧只需要展示标题，平台名 / CLI 终端名称 / 项目名
         等等靠右展示，右侧如果有 icon 就在 icon 的左边」）。 -->
    {#if botLabel}
      <span class="bcp-bot" title="机器人：{botLabel}">{botLabel}</span>
    {/if}
    {#if card}
      <span class="bcp-plat {card.platform}">
        <PlatformIcon platform={card.platform} size={11} />
        {botPlatformLabel(card.platform)}
      </span>
    {/if}
    {#if projectLabel}
      <span class="bcp-group" title="这个群绑定的Projecty项目：{projectLabel}"
        ><Icon name="folder" size={12} /> {projectLabel}</span
      >
    {/if}
    {#if st.tone !== 'on'}
      <span class="bcp-st" class:bad={st.tone === 'bad'}>{st.short}</span>
    {/if}
    <button class="bcp-cfg" onclick={openConfig} title="机器人配置" aria-label="机器人配置">
      <Icon name="settings" size={13} />
    </button>
    <!-- 右栏收起时铃铛搬到这里（右栏那份跟着 `.sidebar-right` 宽 0 被裁掉）。
         `.bcp-bar.clear-right` 已经给右上角那枚「展开右栏」悬浮钮让了 42px。 -->
    {#if !layout.rightOpen}
      <UnattendedHub compact />
      <NotificationBell compact />
    {/if}
  </div>

  <!-- 时间线本体：这个群的每一轮对话（过程行默认展开），从上到下 -->
  <BotTimeline bot={runView.bot} chatId={runView.chatId} />
</div>

<style>
  .bcp {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    background: var(--color-bg);
  }

  /* 顶栏：40px / sunken / 下边线 —— 跟 `.chat-bar` 同一条 */
  .bcp-bar {
    flex: 0 0 auto;
    display: flex;
    align-items: center;
    gap: 8px;
    height: 40px;
    padding: 0 14px;
    border-bottom: 1px solid var(--color-border-weak);
    background: var(--color-surface-sunken);
    min-width: 0;
  }
  :global(html.plat-mac-projecty) .bcp-bar {
    -webkit-app-region: drag;
    app-region: drag;
  }
  :global(html.plat-mac-projecty) .bcp-bar.clear-lights {
    padding-left: 112px;
  }
  :global(html.plat-mac-projecty) .app.fullscreen .bcp-bar.clear-lights {
    padding-left: 42px;
  }
  /* 右栏收起时给右上角「展开右栏」悬浮钮让位（同 ChatPanel 的 `.chat-bar.clear-right`） */
  .bcp-bar.clear-right {
    padding-right: 42px;
  }
  :global(html.plat-mac-projecty) .bcp-bar button {
    -webkit-app-region: no-drag;
    app-region: no-drag;
  }
  .bcp-dot {
    flex: none;
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--color-text-muted);
  }
  .bcp-dot.on {
    background: var(--color-success);
  }
  .bcp-dot.mid {
    background: var(--color-warning);
  }
  .bcp-dot.bad {
    background: var(--color-danger);
  }
  .bcp-name {
    /* 标题独占左侧：吃满剩余宽度（过长省略号），右侧那组元信息自然被推到最右。 */
    flex: 1 1 auto;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 12.5px;
    font-weight: 600;
    color: var(--color-text);
  }
  .bcp-plat {
    flex: none;
    display: inline-flex;
    align-items: center;
    gap: 4px;
    padding: 1px 6px;
    border-radius: 999px;
    font-size: 10.5px;
    line-height: 1.4;
  }
  .bcp-plat.feishu {
    color: #3370ff;
    background: color-mix(in srgb, #3370ff 12%, transparent);
  }
  .bcp-plat.wecom {
    color: #07c160;
    background: color-mix(in srgb, #07c160 12%, transparent);
  }
  .bcp-plat.dingtalk {
    color: #005fff;
    background: color-mix(in srgb, #005fff 12%, transparent);
  }
  /* 机器人显示名（用户自己填的那个，比如「小朴」）。没填就不出现 —— 不拿 app_id 顶。 */
  .bcp-bot {
    flex: none;
    font-size: 11.5px;
    color: var(--color-text-muted);
  }
  .bcp-group {
    flex: 0 1 auto;
    min-width: 0;
    display: inline-flex;
    align-items: center;
    gap: 5px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 12px;
    color: var(--color-text-muted);
  }
  .bcp-st {
    flex: none;
    font-size: 11px;
    color: var(--color-text-muted);
  }
  .bcp-st.bad {
    color: var(--color-danger);
  }
  .bcp-cfg {
    flex: none;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 24px;
    height: 24px;
    padding: 0;
    border: none;
    border-radius: 5px;
    background: transparent;
    color: var(--color-text-muted);
    cursor: pointer;
    transition:
      background var(--transition-fast),
      color var(--transition-fast);
  }
  .bcp-cfg:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
</style>
