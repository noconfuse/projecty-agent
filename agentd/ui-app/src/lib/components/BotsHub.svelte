<script lang="ts">
  // 「自动化」hub：点侧边栏那一项进来，占满左栏以外的**整个**区域。
  //
  // 结构：顶栏两个 tab —— 机器人 / 定时任务（2026-10-23 用户：这两个都是「自动化」，
  // 差别只在**触发机制**：群消息 @ / 到点）。
  // ⚠️ **无人值守不在这个 hub 里**（2026-10-23 用户）：它绑的是一条**普通会话**，
  //    开关 + 选承接会话 + 勾选清单都在顶栏那枚独立入口里（`UnattendedHub`，2026-10-28
  //    用户从消息通知面板挪过去 —— 它本来就是「自动推进这些任务」的设置）。
  // ⚠️ 「执行记录」不是 hub 里的一个页面了（2026-10-23 用户重做）：群会话是 chat 视图
  //    的一种形态（`BotChatPanel`），hub 这里点「执行记录」只弹一个**选群小窗**
  //    （`runView.bot` 非空 + `chatId` 空 = 弹窗；单群的机器人在 store 里就直接进了，弹不出来）。
  //
  // 卡片长相（2026-10-22 用户拍板，两类卡片一致）：
  //   右上角 = 启用开关（`Switch`）；底栏 = 操作按钮（`.bc-foot`）。
  //   配置弹窗里**不再**放启用开关、也不放删除 —— 开关和删除都归卡片。
  // 点机器人卡片（或「新建机器人」）= 弹出**配置弹窗**（三家共用 `BotConfigPanel` 一份，差异在 `bot-platforms.ts` 那张描述符表里）。
  import {
    hubTab,
    runView,
    openBotRuns,
    openBotTimeline,
    botGroups,
    selectBot,
    startCreateBot,
    selectSchedule,
    startCreateSchedule,
    botCards,
    botName,
    botPlatformLabel,
    botStatus,
    jobs,
    openScheduleThread,
    toggleBot,
    removeBot,
    toggleJob,
    removeJob
  } from '$lib/stores/bots.svelte';
  import type { BotCard, BotPlatform } from '$lib/stores/bots.svelte';
  import { layout } from '$lib/stores/layout.svelte';
  import NotConnected from '$lib/components/NotConnected.svelte';
  import { type Schedule } from '$lib/api/client';
  import { activeConnection, clients, isConnected, loadClients } from '$lib/stores/app.svelte';
  import { cronLastLine, cronLine, cronTone, accessShort } from '$lib/schedule';
  import { pathName } from '$lib/fsPath';
  import Icon from '$lib/components/Icon.svelte';
  import Empty from '$lib/components/Empty.svelte';
  import NotificationBell from '$lib/components/NotificationBell.svelte';
  import UnattendedHub from '$lib/components/UnattendedHub.svelte';
  import PlatformIcon from '$lib/components/PlatformIcon.svelte';
  import Switch from '$lib/components/Switch.svelte';

  // 卡片列表：跟左栏共用同一份（`botCards()` 读 `cfg.data`，`$derived` 自动响应）
  const cards = $derived(botCards());

  // 机器人卡片要显示「执行客户端」的名字 ⇒ 得知道本机探测到哪些 CLI。
  // 懒加载：已经拉过就不重复请求（`ClientSelect` 那边也是同一个判断）。
  $effect(() => {
    if (!clients.data) loadClients();
  });

  /// 客户端 id → 显示名。跟定时任务卡片的 `client_label`（后端 `clients::label_of`）同口径：
  /// 内置助手 > 探测到的 label > 原样 id。
  function labelOf(id: string): string {
    if (!id || id === 'assistant') return '内置助手';
    return clients.data?.clients.find((c) => c.id === id)?.label ?? id;
  }

  /// 卡片第三行：目录 + 权限档（2026-10-23 用户：三种自动化的权限都可配，
  /// 卡片上要能一眼看出「这条任务能动哪些文件」）。
  function metaLine(j: Schedule): string {
    return baseName(j.workdir);
  }

  /** 卡片上只显示目录最后一段（完整路径太长，卡片也放不下）。 */
  function baseName(p?: string | null): string {
    return pathName(p) || '员工目录';
  }

  // 选群弹窗里的机器人名：配置名 > 状态键兜底。
  function dispNameOf(botKey: string): string {
    const b = cards.find((x) => x.statusKey === botKey);
    if (b) return botName(b);
    return botKey.replace(/^(wecom|dingtalk):/, '');
  }

  /// 选群弹窗：这个机器人的群列表（`runView.bot` 非空 + `chatId` 空 ⇒ 弹）。
  const pickingGroups = $derived(runView.bot && !runView.chatId ? botGroups(runView.bot) : []);
  function closePick() {
    runView.bot = '';
  }

  // ── 「创建机器人」：一张入口卡 + 平台选择小弹窗（选了平台才进各自的配置表单）──
  let picking = $state(false);
  function pickPlatform(p: BotPlatform) {
    picking = false;
    startCreateBot(p);
  }

  /// 定时任务跟左栏一个口径：只看当前连接（任务创建时就绑定一条连接）。
  const cronJobs = $derived(
    (jobs.items ?? []).filter((j) => j.connection === activeConnection.name)
  );

  /// 卡片本体的点击（两类卡片统一）：机器人 → 执行记录；定时任务 → 它那条会话。
  /// 没有可看的东西（机器人没绑群 / 任务还没有会话）就退到配置，别让人点了没反应。
  function openBotCard(b: BotCard) {
    if (b.groups === 0) selectBot(b.id, b.platform);
    else openBotRuns(b.statusKey);
  }
  function openCronCard(j: Schedule) {
    if (!j.thread_id) selectSchedule(j.id);
    else openScheduleThread(j);
  }

</script>

<div class="hub">
  <!-- 顶栏：tab 切换（跟中栏 .chat-bar 同一条 40px 口径） -->
  <div class="hub-bar" class:clear-lights={!layout.leftOpen}>
    <div class="hub-tabs" role="tablist" aria-label="自动化">
      <button
        role="tab"
        aria-selected={hubTab.tab === 'bots'}
        class:on={hubTab.tab === 'bots'}
        onclick={() => (hubTab.tab = 'bots')}
      >
        机器人
      </button>
      <button
        role="tab"
        aria-selected={hubTab.tab === 'cron'}
        class:on={hubTab.tab === 'cron'}
        onclick={() => (hubTab.tab = 'cron')}
      >
        定时任务
      </button>
    </div>
    <span class="hub-bar-sp"></span>
    <!-- hub 模式下右栏整个 `display:none`（`.main.hub-mode .sidebar-right`），右栏图标组里
         那份铃铛 / 无人值守跟着看不见 ⇒ 这处**常挂**，不做 `rightOpen` 判断。
         此时右上角也没有「展开右栏」悬浮钮，不用给它让位。 -->
    <UnattendedHub compact />
    <NotificationBell compact />
  </div>

  {#if hubTab.tab === 'bots'}
    {#if !isConnected()}
      <div class="hub-body"><NotConnected what="机器人" /></div>
    {:else}
    <div class="hub-body">
      <div class="hub-grid">
        {#each cards as b (b.key)}
          {@const st = botStatus(b)}
          <!-- 卡片是 div + role=button：里面还嵌着真按钮，button 套 button 不合法。
               交互跟定时任务卡片统一（2026-10-24 用户）：**点本体 = 执行记录**，
               配置收进底栏。 -->
          <div
            class="bot-card"
            role="button"
            tabindex="0"
            title={b.groups === 0 ? '配置机器人' : '查看执行记录'}
            onclick={() => openBotCard(b)}
            onkeydown={(e) => {
              if (e.key === 'Enter' || e.key === ' ') {
                e.preventDefault();
                openBotCard(b);
              }
            }}
          >
            <span class="bc-top">
              <span class="bc-ico {b.platform}">
                <PlatformIcon platform={b.platform} size={16} />
                <span class="bc-dot" class:on={st.tone === 'on'} class:mid={st.tone === 'mid'} class:bad={st.tone === 'bad'}></span>
              </span>
              <span class="bc-head">
                <span class="bc-name" title={botPlatformLabel(b.platform)}>{botName(b)}</span>
                <span class="bc-st" class:bad={st.tone === 'bad'} title={b.connection ? `身份：${b.connection}` : undefined}>
                  {st.text}{b.connection ? ` · ${b.connection}` : ''}
                </span>
              </span>
              <Switch
                checked={b.enabled}
                disabled={!b.id}
                title={b.enabled ? '已启用，点击停用' : '已停用，点击启用'}
                onchange={(v) => void toggleBot(b, v)}
              />
            </span>
            <span class="bc-chips">
              <span class="bc-chip" title="已绑定的群"><Icon name="chat" size={11} />{b.groups} 群</span>
              <span class="bc-chip" title="执行客户端"><Icon name="terminal" size={11} />{labelOf(b.client)}</span>
              <span class="bc-chip" title="权限档"><Icon name="shield" size={11} />{accessShort(b.access)}</span>
            </span>
            <!-- 底栏：配置 / 删除（执行记录走卡片本体） -->
            <span class="bc-foot">
              <button
                class="bc-act"
                title="修改配置"
                onclick={(e) => {
                  e.stopPropagation();
                  selectBot(b.id, b.platform);
                }}
              >
                <Icon name="settings" size={12} />
                <span>配置</span>
              </button>
              <span class="bc-spacer"></span>
              <button
                class="bc-act danger"
                title="删除机器人"
                onclick={(e) => {
                  e.stopPropagation();
                  void removeBot(b);
                }}
              >
                <Icon name="delete" size={12} />
                <span>删除</span>
              </button>
            </span>
          </div>
        {/each}
        <button class="bot-card new" onclick={() => (picking = true)}>
          <Icon name="plus" size={16} />
          <span>创建机器人</span>
        </button>
      </div>
    </div>
    {/if}
  {:else if hubTab.tab === 'cron'}
    {#if !isConnected()}
      <div class="hub-body"><NotConnected what="定时任务" /></div>
    {:else}
    <!-- 定时任务：一张卡片 = 一条任务。点本体进它的专属会话（那本身就是执行记录），
         右上角开关启停、底栏改配置 / 删除。也可以什么都不点 —— 直接在工作台里说一句让它自己建。 -->
    <div class="hub-body">
      <div class="hub-grid">
        {#each cronJobs as j (j.id)}
          {@const tone = cronTone(j)}
          <!-- 点本体进会话（执行记录就在会话里），配置 / 删除在底栏 —— 跟机器人卡片同一套。 -->
          <div
            class="bot-card"
            role="button"
            tabindex="0"
            title={j.thread_id ? '进入会话' : '配置定时任务'}
            onclick={() => openCronCard(j)}
            onkeydown={(e) => {
              if (e.key === 'Enter' || e.key === ' ') {
                e.preventDefault();
                openCronCard(j);
              }
            }}
          >
            <span class="bc-top">
              <span class="bc-ico cron">
                <Icon name="clock" size={15} />
                <span class="bc-dot" class:on={tone === 'on'} class:bad={tone === 'bad'}></span>
              </span>
              <span class="bc-head">
                <span class="bc-name" title={j.title}>{j.title}</span>
                <span class="bc-st" class:bad={tone === 'bad'}>{cronLine(j)}</span>
              </span>
              <Switch
                checked={j.enabled}
                title={j.enabled ? '已启用，点击停用' : '已停用，点击启用'}
                onchange={(v) => void toggleJob(j, v)}
              />
            </span>
            <!-- 客户端 / 权限 / 目录压成一行 chip：卡片上只留能一眼扫的信息，
                 模型和完整路径收进 title（2026-10-24 用户：文字太多）。 -->
            <span class="bc-chips">
              <span class="bc-chip" title="执行客户端"><Icon name="terminal" size={11} />{j.client_label ?? '内置助手'}</span>
              <span class="bc-chip" title="权限档"><Icon name="shield" size={11} />{accessShort(j.access)}</span>
              <span class="bc-chip" title={j.workdir ?? '员工目录'}><Icon name="folder" size={11} />{metaLine(j)}</span>
            </span>
            <span class="bc-last" title={cronLastLine(j)}>{cronLastLine(j)}</span>
            <!-- 底栏：配置 / 删除 -->
            <span class="bc-foot">
              <button
                class="bc-act"
                title="修改配置"
                onclick={(e) => {
                  e.stopPropagation();
                  selectSchedule(j.id);
                }}
              >
                <Icon name="settings" size={12} />
                <span>配置</span>
              </button>
              <span class="bc-spacer"></span>
              <button
                class="bc-act danger"
                title="删除定时任务"
                onclick={(e) => {
                  e.stopPropagation();
                  void removeJob(j);
                }}
              >
                <Icon name="delete" size={12} />
                <span>删除</span>
              </button>
            </span>
          </div>
        {/each}
        <button class="bot-card new" onclick={startCreateSchedule}>
          <Icon name="plus" size={16} />
          <span>新建定时任务</span>
        </button>
      </div>
    </div>
    {/if}
  {/if}
</div>

<!-- 选群弹窗：「执行记录」入口（2026-10-23 用户）—— 多个群时列出群任务条目让人挑；
     只有一个群的机器人在 store 里就直接进了，根本到不了这儿。 -->
{#if runView.bot && !runView.chatId}
  <div
    class="mask pj-in-fade"
    role="presentation"
    onclick={(e) => {
      if (e.target === e.currentTarget) closePick();
    }}
  >
    <div class="pick pj-in-modal" role="dialog" aria-modal="true" aria-label="选择群">
      <div class="pick-title">{dispNameOf(runView.bot)} · 选择群</div>
      {#if pickingGroups.length === 0}
        <Empty icon="bot" text="这个机器人还没绑定任何群" size="sm" />
      {:else}
        {#each pickingGroups as g (g.chat_id)}
          <button class="pick-opt" onclick={() => openBotTimeline(runView.bot, g.chat_id)}>
            <Icon name="chat" size={15} />
            <span class="pick-name">{g.project_id || g.chat_id}</span>
            <span class="pick-hint">{g.chat_id}</span>
          </button>
        {/each}
      {/if}
    </div>
  </div>
{/if}

<!-- 平台选择：点「创建机器人」弹出，选了平台才进对应配置表单 -->
{#if picking}
  <div
    class="mask pj-in-fade"
    role="presentation"
    onclick={(e) => {
      if (e.target === e.currentTarget) picking = false;
    }}
  >
    <div class="pick pj-in-modal" role="dialog" aria-modal="true" aria-label="选择机器人平台">
      <div class="pick-title">选择平台</div>
      <button class="pick-opt" onclick={() => pickPlatform('feishu')}>
        <PlatformIcon platform="feishu" size={18} />
        <span class="pick-name">飞书</span>
        <span class="pick-hint">@ 派活 · 执行</span>
      </button>
      <button class="pick-opt" onclick={() => pickPlatform('wecom')}>
        <PlatformIcon platform="wecom" size={18} />
        <span class="pick-name">企微</span>
        <span class="pick-hint">@ 派活 · 执行</span>
      </button>
      <button class="pick-opt" onclick={() => pickPlatform('dingtalk')}>
        <PlatformIcon platform="dingtalk" size={18} />
        <span class="pick-name">钉钉</span>
        <span class="pick-hint">@ 派活 · 执行</span>
      </button>
    </div>
  </div>
{/if}

<!-- 配置弹窗（`BotConfigPanel` / `SchedulePanel`）**不挂在这里**：
     中栏顶栏的齿轮也要就地弹同一个弹窗（2026-10-25 用户），而 hub 一进群会话就整块
     卸载了 ⇒ 统一挂到 `routes/+page.svelte`，靠 `botSel` / `cronSel` 驱动，全仓只挂一次。 -->

<style>
  .hub {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    background: var(--color-bg);
  }

  /* 顶栏：跟中栏 `.chat-bar` 同一条口径（40px / sunken / 下边线） */
  .hub-bar {
    flex: 0 0 auto;
    display: flex;
    align-items: center;
    gap: 10px;
    height: 40px;
    padding: 0 14px;
    border-bottom: 1px solid var(--color-border-weak);
    background: var(--color-surface-sunken);
  }
  :global(html.plat-mac-projecty) .hub-bar {
    -webkit-app-region: drag;
    app-region: drag;
  }
  :global(html.plat-mac-projecty) .hub-bar.clear-lights {
    padding-left: 112px;
  }
  :global(html.plat-mac-projecty) .app.fullscreen .hub-bar.clear-lights {
    padding-left: 42px;
  }
  :global(html.plat-mac-projecty) .hub-bar button {
    -webkit-app-region: no-drag;
    app-region: no-drag;
  }
  .hub-bar-sp {
    flex: 1;
  }

  /* tab：文字 + 选中下划线（sunken 顶栏上不再叠槽） */
  .hub-tabs {
    display: flex;
    align-items: center;
    gap: 2px;
    height: 100%;
  }
  .hub-tabs button {
    align-self: stretch;
    padding: 0 12px;
    border: none;
    border-bottom: 2px solid transparent;
    background: transparent;
    color: var(--color-text-muted);
    font-size: 12.5px;
    cursor: pointer;
    transition:
      color var(--transition-fast),
      border-color var(--transition-fast);
  }
  .hub-tabs button:hover {
    color: var(--color-text);
  }
  .hub-tabs button.on {
    color: var(--color-text);
    font-weight: 600;
    border-bottom-color: var(--color-primary);
  }

  .hub-body {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 16px;
  }
  .hub-grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(230px, 1fr));
    gap: 12px;
  }

  .bot-card {
    display: flex;
    flex-direction: column;
    gap: 6px;
    min-height: 112px;
    padding: 12px 14px;
    border: 1px solid var(--color-border-weak);
    border-radius: 8px;
    background: var(--color-surface);
    text-align: left;
    cursor: pointer;
    transition:
      border-color var(--transition-fast),
      box-shadow var(--transition-fast),
      transform var(--transition-fast);
  }
  .bot-card:hover {
    border-color: var(--color-border-strong, var(--color-text-muted));
    box-shadow: 0 4px 14px rgb(0 0 0 / 0.1);
    transform: translateY(-1px);
  }
  .bc-top {
    display: flex;
    align-items: center;
    gap: 9px;
    min-width: 0;
  }
  /* 左侧图标砖：机器人 = 平台品牌标（品牌色底），定时任务 = 时钟。
     状态点缩成砖块右下角的小点（带一圈底色描边），不再单独占一行。 */
  .bc-ico {
    position: relative;
    flex: none;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 28px;
    height: 28px;
    border-radius: 7px;
    background: var(--color-surface-sunken);
  }
  .bc-ico.feishu {
    background: color-mix(in srgb, #3370ff 12%, transparent);
  }
  .bc-ico.wecom {
    background: color-mix(in srgb, #07c160 12%, transparent);
  }
  .bc-ico.dingtalk {
    background: color-mix(in srgb, #005fff 12%, transparent);
  }
  .bc-ico.cron {
    color: var(--color-text-secondary);
    background: var(--color-primary-soft);
  }
  .bc-dot {
    position: absolute;
    right: -1px;
    bottom: -1px;
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--color-text-muted);
    box-shadow: 0 0 0 2px var(--color-surface);
  }
  .bc-dot.on {
    background: var(--color-success);
  }
  .bc-dot.mid {
    background: var(--color-warning);
  }
  .bc-dot.bad {
    background: var(--color-danger);
  }
  .bc-head {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 1px;
  }
  .bc-name {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 12.5px;
    font-weight: 600;
    color: var(--color-text);
  }
  .bc-spacer {
    flex: 1;
  }
  /* 卡片底栏：操作按钮的落脚点（2026-10-22 用户）。
     负边距顶到卡片内边（= `.bot-card` 的 `padding: 12px 14px`），圆角跟卡片底边对齐（8px 减 1px 边框）。
     `margin-top: auto` ⇒ 卡片被 grid 拉高时底栏永远贴底。
     ⚠️ 这三个数和 `.bot-card` 的 padding **必须一致**（左右 -14 / 下 -12）：底栏是负边距顶出去的，
        多顶 1px 它的底色就盖住卡片那 1px 下边框（2026-10-26 用户报「看不到下边框」—— 卡片 padding
        从 13 改成 12 之后这里没跟着改，还是 -13）。 */
  .bc-foot {
    display: flex;
    align-items: center;
    gap: 2px;
    margin: auto -14px -12px;
    padding: 5px 7px;
    border-top: 1px solid var(--color-border-weak);
    border-radius: 0 0 7px 7px;
    background: var(--color-surface-sunken);
  }
  .bc-act {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    height: 22px;
    padding: 0 6px;
    border: none;
    border-radius: 5px;
    background: transparent;
    color: var(--color-text-muted);
    font-size: 11.5px;
    cursor: pointer;
    transition:
      background var(--transition-fast),
      color var(--transition-fast);
  }
  .bc-act:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .bc-act.danger:hover {
    color: var(--color-danger);
  }
  .bc-st {
    font-size: 11.5px;
    color: var(--color-text-secondary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .bc-st.bad {
    color: var(--color-danger);
  }
  /* 元信息收成一行小 chip：客户端 / 权限 / 目录 / 群数 —— 比一行行「客户端 · xxx」短一半，
     也更容易扫（2026-10-24 用户：卡片文字太多）。 */
  .bc-chips {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
    min-width: 0;
  }
  .bc-chip {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    max-width: 100%;
    padding: 1px 7px 1px 6px;
    border-radius: 999px;
    background: var(--color-surface-sunken);
    color: var(--color-text-muted);
    font-size: 10.5px;
    line-height: 1.6;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .bc-chip :global(.ico) {
    flex: none;
    opacity: 0.75;
  }
  /* 上次结果：一行灰字，太长就省略（完整内容在 title 里）。 */
  .bc-last {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 10.5px;
    color: var(--color-text-muted);
  }
  .bc-act:disabled {
    opacity: 0.45;
    cursor: default;
  }
  .bc-act:disabled:hover {
    background: transparent;
    color: var(--color-text-muted);
  }
  /* 空态（没有连接时） */
  .hub-empty {
    grid-column: 1 / -1;
    padding: 24px 4px;
    font-size: 12.5px;
    color: var(--color-text-muted);
  }

  /* 新建卡片：虚线框，跟数据卡片同尺寸 */
  .bot-card.new {
    align-items: center;
    justify-content: center;
    gap: 6px;
    border-style: dashed;
    background: transparent;
    color: var(--color-text-muted);
    font-size: 12.5px;
  }
  .bot-card.new:hover {
    color: var(--color-text);
    border-color: var(--color-text-muted);
    box-shadow: none;
  }

  /* ── 平台选择弹窗：跟配置面板同一条遮罩口径（⚠️ WKWebView 弹窗不用 backdrop-filter）── */
  .mask {
    position: fixed;
    inset: 0;
    z-index: 1100;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 24px;
    background: rgba(0, 0, 0, 0.42);
  }
  .pick {
    display: flex;
    flex-direction: column;
    gap: 6px;
    width: 300px;
    padding: 14px;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-md);
    background: var(--color-surface);
  }
  .pick-title {
    padding: 0 2px 4px;
    font-size: 12.5px;
    font-weight: 600;
    color: var(--color-text);
  }
    .pick-opt {
    display: flex;
    align-items: center;
    gap: 8px;
    min-height: 36px;
    padding: 6px 10px;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-md);
    background: var(--color-surface-sunken);
    font-size: 12.5px;
    color: var(--color-text);
    text-align: left;
    cursor: pointer;
    transition:
      border-color var(--transition-fast),
      background var(--transition-fast);
  }
  .pick-opt:hover:not(:disabled) {
    border-color: var(--color-text-muted);
  }
  .pick-opt:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }
  .pick-name {
    flex: none;
    font-weight: 600;
  }
  .pick-hint {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 11px;
    color: var(--color-text-muted);
  }
</style>
