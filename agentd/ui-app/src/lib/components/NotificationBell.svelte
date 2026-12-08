<script lang="ts">
  // 「消息通知」铃铛：按钮 + 未读 badge + 下拉列表 + 新消息卡片。
  //
  // ⚠️ 这个组件在**四处**挂载，同一时刻只挂一个（各自的模板条件保证，别同时挂两个）：
  //    · 右栏 tab 行图标组（`+page.svelte`）—— 右栏展开时
  //    · 中栏对话标题栏（`ChatPanel`）—— 右栏收起时
  //    · 群会话标题栏（`BotChatPanel`）—— 右栏收起时
  //    · 自动化 hub 标题栏（`BotsHub`）—— hub 模式下右栏是 `display:none`，这处常挂
  //    未读数 / 卡片 / 轮询都在 `$lib/stores/notify.svelte` 里，换位置不丢状态。
  //
  // 数据走后端站内通知的代理 `/api/notifications*`（agentd 用这条连接的 API Key 转发，
  // 自己不存一份）；⚠️ 上游挂了回 `{ok:false,error}` + HTTP 200 —— 不抛异常，badge 归零即可，
  // 别把工作台别处带崩。
  //
  // 深链规则**照抄网页端通知页**的 `open()`：两边跳同一个地址，别在这儿另起一套。
  import { onMount } from 'svelte';
  import { activeConnection, isConnected, openTab } from '$lib/stores/app.svelte';
  import { layout } from '$lib/stores/layout.svelte';
  import { openWikiPath } from '$lib/stores/wiki-doc.svelte';
  import { openTaskPath } from '$lib/stores/task-doc.svelte';
  import { webUrlFor } from '$lib/webopen';
  import { placeBelow, portal, inPopover } from '$lib/popover';
  import { api, type NotificationItem } from '$lib/api/client';
  import {
    notify,
    startNotify,
    syncConnection,
    decUnread,
    clearUnread,
    setUnread,
    hideCard,
    setCardHover
  } from '$lib/stores/notify.svelte';
  import { startDrag, endDrag } from '$lib/chips.svelte';
  import Icon from '$lib/components/Icon.svelte';
  import Empty from '$lib/components/Empty.svelte';
  import Loading from '$lib/components/Loading.svelte';

  const PAGE = 20;

  /** 通知类型 → 一句中文（口径跟网页端通知页一致；不认识的给原值，别藏）。 */
  const KINDS: Record<string, string> = {
    assigned: '派给了你',
    created: '新建了任务',
    commented: '评论了',
    mentioned: '提到了你',
    annotated: '批注了你的行',
    status_changed: '改了状态',
    deleted: '删了',
    restored: '恢复了',
    unblocked: '解除阻塞',
    reblocked: '又被阻塞',
    deferred: '延期了',
    review_requested: '请你评审',
    parent_ready: '前置就绪',
    milestone_reached: '里程碑达成',
    milestone_due: '里程碑临期',
    period_started: '周期开始',
    period_closed: '周期结束',
    period_close_suggested: '建议收周期',
    risk_alert: '风险告警',
    doc_changed: '文档有变更',
    project_added: '拉你进项目',
    updated: '有更新',
    change_approval_requested: '变更待审批',
    change_approved: '变更通过',
    change_rejected: '变更被拒'
  };

  function kindText(n: NotificationItem): string {
    return KINDS[n.type] || n.type || '通知';
  }

  /** 该多看一眼的几种通知归成三类，列表按类给圆点上色（纯视觉，不代表「待办」——
   *  要看待办请点顶栏「任务」，这个面板只负责通知本身）：
   *  - mine：派给我 / 等我评审；call：有人点名找我；flow：进展信号。
   *  其余（「通知你一声」那些）不上色。 */
  function category(n: NotificationItem): '' | 'mine' | 'call' | 'flow' {
    switch (n.type) {
      case 'assigned':
      case 'review_requested':
        return 'mine';
      case 'mentioned':
      case 'annotated':
        return 'call';
      case 'status_changed':
      case 'unblocked':
      case 'parent_ready':
        return 'flow';
      default:
        return '';
    }
  }

  function ago(v: string): string {
    const t = new Date(v).getTime();
    if (Number.isNaN(t)) return '';
    const sec = Math.max(0, Math.round((Date.now() - t) / 1000));
    if (sec < 60) return '刚刚';
    if (sec < 3600) return `${Math.floor(sec / 60)} 分钟前`;
    if (sec < 86400) return `${Math.floor(sec / 3600)} 小时前`;
    if (sec < 2592000) return `${Math.floor(sec / 86400)} 天前`;
    return new Date(t).toLocaleDateString();
  }

  /** 深链：规则照抄网页端通知页 `open()`。 */
  function deepPath(n: NotificationItem): string {
    if (n.type === 'risk_alert') {
      if (n.log_id) return `/audit?log=${encodeURIComponent(n.log_id)}`;
      const focus = n.task_key ? `&focus=${encodeURIComponent(n.task_key)}` : '';
      return `/audit?tab=anomalies${focus}`;
    }
    if (n.type === 'change_approval_requested') return '/notifications?tab=approvals';
    if ((n.type === 'doc_changed' || n.type === 'mentioned' || n.type === 'annotated') && n.wiki_id)
      return `/wiki/${n.wiki_id}`;
    if ((n.type === 'period_started' || n.type === 'period_closed') && n.project_key)
      return `/projects/${n.project_key}/periods`;
    if ((n.type === 'milestone_reached' || n.type === 'milestone_due') && n.project_key)
      return `/projects/${n.project_key}/milestones`;
    if (n.type === 'project_added' && n.project_key) return `/projects/${n.project_key}`;
    if (n.type === 'deleted' && n.project_key) return '/recycle-bin';
    if (n.task_key) return `/tasks/${n.task_key}`;
    return '/audit?tab=anomalies';
  }

  /// `compact` = 24×24（右栏 `.rt-icons` 那组按钮的尺寸；三处中栏标题栏也用它，
  /// 这样铃铛在右栏 ↔ 中栏之间搬来搬去时不会突然大一圈）。
  /// 不加 = 28×28，留给将来别处的大按钮位。
  let { compact = false }: { compact?: boolean } = $props();

  let btn = $state<HTMLButtonElement | null>(null);
  let menu = $state<HTMLDivElement | null>(null);
  let open = $state(false);
  let menuStyle = $state('');
  let err = $state('');
  let loading = $state(false);
  let moreBusy = $state(false);
  let filter = $state<'unread' | 'all'>('unread');



  let unread = $state<NotificationItem[]>([]);
  let all = $state<NotificationItem[]>([]);
  let unreadTotal = $state(0);
  let allTotal = $state(0);
  let unreadPage = $state(1);
  let allPage = $state(1);

  const list = $derived(filter === 'unread' ? unread : all);
  const total = $derived((filter === 'unread' ? unreadTotal : allTotal) || list.length);
  const hasMore = $derived(list.length < total);

  function connName(): string {
    return activeConnection.name ?? '';
  }

  function place() {
    menuStyle = placeBelow(btn, 360, 520);
  }

  async function fetchPage(which: 'unread' | 'all', page: number, append: boolean) {
    const conn = connName();
    if (!conn) return;
    const r = await api.notifications(conn, {
      unreadOnly: which === 'unread',
      page,
      pageSize: PAGE
    });
    if (r.ok === false) {
      err = r.error ?? '拉不到通知';
      return;
    }
    const items = r.data?.items ?? [];
    if (which === 'unread') {
      unread = append ? unread.concat(items) : items;
      unreadTotal = r.data?.total ?? 0;
    } else {
      all = append ? all.concat(items) : items;
      allTotal = r.data?.total ?? 0;
    }
    if (typeof r.data?.unread_count === 'number') setUnread(r.data.unread_count);
    err = '';
  }

  async function loadList() {
    unreadPage = 1;
    allPage = 1;
    await Promise.all([fetchPage('unread', 1, false), fetchPage('all', 1, false)]);
  }

  /** 追加一页。后端说还有、这页却一条没给 ⇒ 收手，不然滚到底会死循环。 */
  async function more() {
    if (!open || moreBusy || !hasMore) return;
    moreBusy = true;
    const which = filter === 'unread' ? 'unread' : 'all';
    const next = (which === 'unread' ? unreadPage : allPage) + 1;
    const before = list.length;
    try {
      await fetchPage(which, next, true);
      if (which === 'unread') unreadPage = next;
      else allPage = next;
      if (list.length === before) {
        if (which === 'unread') unreadTotal = before;
        else allTotal = before;
      }
    } catch {
      /* 网络抖动，下次滚到底再来 */
    }
    moreBusy = false;
  }

  function onScroll() {
    const el = menu?.querySelector<HTMLElement>('.nb-list');
    if (el && el.scrollTop + el.clientHeight >= el.scrollHeight - 60) void more();
  }

  async function toggle() {
    if (open) {
      close();
      return;
    }
    open = true;
    loading = true;
    place();
    await loadList();
    loading = false;
  }

  function close() {
    open = false;
  }

  function onDocPointerDown(e: PointerEvent) {
    if (!open) return;
    const t = e.target as Node | null;
    // 下拉菜单 / 点击层是 portal 到 body 的，不在本浮层 DOM 里 —— 放行，否则
    // 点选项会被当成「点外面」，浮层先卸载、选项的 click 收不到（选了等于没选）。
    if (t && (menu?.contains(t) || btn?.contains(t) || inPopover(t))) return;
    close();
  }

  async function markRead(n: NotificationItem) {
    if (n.read_at) return;
    // 本地先改、后端照发；失败不挡后续动作（同网页端通知页）
    n.read_at = new Date().toISOString();
    // 本地先减，并同步「上一轮看到的数」（`decUnread` 里做）——
    // 自己点掉的别在下一轮被当成「未读数变了」，判据才只剩「后端多了」。
    decUnread();
    try {
      await api.notificationsRead(n.id, connName());
    } catch {
      /* 已读标记失败不挡跳转 */
    }
  }

  /** 点一条：标已读 + 打开深链（免登录）。文档收口到右栏「知识库」，任务收口到独立详情 tab，其余留在浏览器面板。
   *  换票 + 拼 URL 收敛在 `lib/webopen.ts`（§3.3）：票只活 5 分钟、用一次即焚；
   *  网页端 `/agent` 票据页换完会话会 `replaceState` 把票从地址栏抹掉。
   *  ⚠️ 右栏收着时要自己拉开（§6.1）：`openTab` 不碰 `layout.rightOpen` —— 铃铛在右栏收起时
   *     会被搬到中栏顶栏，正是最常踩「点了没反应」的入口，这里必须补。 */
  async function openItem(n: NotificationItem) {
    await markRead(n);
    close();
    const path = deepPath(n);
    if (openWikiPath(path, '文档')) return;
    if (openTaskPath(path, '任务')) return;
    const url = await webUrlFor(path);
    openTab({
      id: `browser-${Date.now()}`,
      kind: 'browser',
      label: '浏览器',
      payload: url
    });
    if (!layout.rightOpen) layout.rightOpen = true;
  }

  async function readAll() {
    try {
      const r = await api.notificationsReadAll(connName());
      if (r.ok === false) {
        err = r.error ?? '全部已读失败';
        return;
      }
      const now = new Date().toISOString();
      for (const n of all.concat(unread)) n.read_at = n.read_at ?? now;
      // 「未读」tab 清空（刚点的是全部已读）—— 留着只会是一屏灰行。
      unread = [];
      unreadTotal = 0;
      clearUnread();
    } catch (e) {
      err = e instanceof Error ? e.message : String(e);
    }
  }

  onMount(() => {
    document.addEventListener('pointerdown', onDocPointerDown, true);
    // 轮询 / 未读数 / 卡片都在 store 里（换位置不丢状态）；这里只管挂上、卸下。
    const stop = startNotify();
    return () => {
      document.removeEventListener('pointerdown', onDocPointerDown, true);
      stop();
    };
  });

  // 换了连接：badge / 卡片在 store 里重置（`syncConnection`），这里只管本组件持有的列表。
  // ⚠️ `lastConn` 是**普通变量**（不是 `$state`）⇒ 读写都不进依赖图，不会自己触发自己重跑。
  let lastConn: string | undefined;
  $effect(() => {
    const conn = activeConnection.name ?? '';
    if (conn === lastConn) return;
    lastConn = conn;
    syncConnection();
    if (!conn || !isConnected()) {
      unread = [];
      all = [];
      return;
    }
    if (open) void loadList();
  });
</script>

<!-- 「本机」没有Projecty身份：这枚入口不渲染（四处挂载点统一），别给一个点开只能看空状态的按钮。 -->
{#if isConnected()}
<button
  class="bell"
  class:compact
  bind:this={btn}
  onclick={toggle}
  title="消息通知"
  aria-label="消息通知"
  aria-expanded={open}
>
  <!-- ⚠️ 图标一律 15px，**不要因为按钮变 24px 就缩到 14**：铃铛的 path 只占 viewBox 的
       16.45/24（maximize 是 18/24）⇒ 同样 15px 时它本来就更小一圈，再缩一档就明显比
       旁边两个「瘦」了。 -->
  <Icon name="bell" size={15} />
  {#if notify.unread > 0}
    <span class="bell-badge">{notify.unread > 99 ? '99+' : notify.unread}</span>
  {/if}
</button>

{#if notify.card}
  <!-- 新消息卡片：钉在**屏幕**右上角（fixed，不受右栏宽度影响），点主体直接跳深链。
       为什么是自绘而不是系统通知，见 `$lib/stores/notify.svelte` 里那段注释。 -->
  {@const c = notify.card}
  {@const it = c.item}
  <div
    class="nc pj-in-pop"
    use:portal
    role="status"
    onmouseenter={() => setCardHover(true)}
    onmouseleave={() => setCardHover(false)}
  >
    <button
      class="nc-main"
      onclick={() => {
        void openItem(it);
        hideCard();
      }}
      title={it.summary ?? '点开处理'}
    >
      <span class="nc-kind">{kindText(it)}</span>
      <span class="nc-sum">{it.summary || it.type}</span>
      {#if c.fresh > 1}
        <span class="nc-more">等 {c.fresh} 条新通知</span>
      {/if}
    </button>
    <button class="nc-x" onclick={hideCard} title="关掉" aria-label="关掉">
      <Icon name="close" size={11} />
    </button>
  </div>
{/if}

{#if open}
  <!-- topbar 高度有限、祖先 overflow 可能裁浮层 ⇒ 用 fixed + 现算位置 -->
  <div class="nb pj-in-pop" use:portal bind:this={menu} style={menuStyle} role="dialog" aria-label="消息通知">
    <div class="nb-head">
      <strong>消息通知</strong>
      <span class="nb-head-sp"></span>
      {#if notify.unread > 0}
        <button class="nb-readall" onclick={readAll}>全部已读</button>
      {/if}
    </div>

    <div class="nb-tabs">
      <button
        class="nb-tab"
        class:on={filter === 'unread'}
        aria-pressed={filter === 'unread'}
        onclick={() => (filter = 'unread')}
      >
        未读<span class="nb-tab-n">{unreadTotal || unread.length}</span>
      </button>
      <button
        class="nb-tab"
        class:on={filter === 'all'}
        aria-pressed={filter === 'all'}
        onclick={() => (filter = 'all')}
      >
        全部<span class="nb-tab-n">{allTotal || all.length}</span>
      </button>
    </div>

    {#if err}
      <div class="nb-empty">{err}</div>
    {:else if list.length}
      <div class="nb-list" onscroll={onScroll}>
        {#each list as n (n.id)}
          {@const cat = category(n)}
          <div
            class="nb-item{cat ? ` cat-${cat}` : ''}"
            class:read={!!n.read_at}
          >
            <button
              class="nb-row"
              draggable="true"
              title="拖到中间输入框可引用这条消息"
              ondragstart={(e) =>
                startDrag(e, 'notif', {
                  task_key: n.task_key ?? '',
                  summary: n.summary ?? kindText(n)
                })}
              ondragend={endDrag}
              onclick={() => openItem(n)}
            >
              <span class="ni-top">
                <span class="ni-dot"></span>
                <span class="ni-who"><span class="ni-kind">{kindText(n)}</span>{#if n.actor_name}<span class="ni-actor"> · {n.actor_name}</span>{/if}</span>
                <span class="ni-time">{ago(n.created_at)}</span>
              </span>
              {#if n.summary}
                <span class="ni-sum">{n.summary}</span>
              {/if}
            </button>
          </div>
        {/each}
        {#if moreBusy}
          <div class="nb-more"><Loading /></div>
        {:else if hasMore}
          <div class="nb-more">往下滚加载更多</div>
        {:else}
          <div class="nb-more">到底了</div>
        {/if}
      </div>
    {:else if loading}
      <div class="nb-empty"><Loading /></div>
    {:else}
      <Empty icon="bell" text={filter === 'unread' ? '没有未读消息' : '暂无消息'} />
    {/if}
  </div>
{/if}
{/if}

<style>
  .bell {
    position: relative;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 28px;
    height: 28px;
    /* ⚠️ `padding: 0` 不能省：`<button>` 自带 1px 6px，不重置的话 24px 的按钮实际占 36px，
       跟旁边 `.ghost`（有 padding:0）并排时左右间距会多出一截。 */
    padding: 0;
    border: none;
    border-radius: 6px;
    background: transparent;
    color: var(--color-text-muted);
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  /* 右栏图标组里那档：跟旁边的 `.ghost.sm` 一样高（24×24），不然三个按钮高矮不齐。 */
  .bell.compact {
    width: 24px;
    height: 24px;
  }
  .bell:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }

  .bell-badge {
    position: absolute;
    top: -1px;
    right: -2px;
    min-width: 14px;
    height: 14px;
    padding: 0 3px;
    border-radius: 999px;
    background: var(--color-danger);
    color: #fff;
    font-size: 9px;
    line-height: 14px;
    text-align: center;
    box-sizing: border-box;
    /* ⚠️ 必须的：两位数 badge 会横向溢出到右边那个「放大」按钮上，
       不收掉点击它就变成「点 badge = 点不到放大」。 */
    pointer-events: none;
  }
  /* 24px 那档里 badge 相对更扎眼，往里收一点、缩小一号 */
  .bell.compact .bell-badge {
    top: -2px;
    right: -3px;
    min-width: 13px;
    height: 13px;
    line-height: 13px;
    font-size: 8.5px;
  }

  /* ── 新消息卡片：屏幕右上角 ──
     z-index 比 toast(1700) 高一位：toast 只是操作回执、活 3 秒，被通知盖一下无所谓；
     反过来（通知被 toast 盖 9 秒）才是真的会漏看。 */
  .nc {
    position: fixed;
    top: 14px;
    right: 14px;
    z-index: 1701;
    display: flex;
    align-items: stretch;
    gap: 2px;
    width: 320px;
    max-width: calc(100vw - 28px);
    padding: 3px;
    border-radius: 10px;
    background: var(--color-surface-raised);
    /* 描边只用 shadow 自带那圈 1px，别再叠 border（2px 厚边框）。 */
    box-shadow: var(--shadow-popover);
  }
  .nc-main {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 3px;
    padding: 8px 10px;
    border: none;
    border-radius: 8px;
    background: transparent;
    text-align: left;
    cursor: pointer;
  }
  .nc-main:hover {
    background: var(--color-hover);
  }
  .nc-kind {
    font-size: 11px;
    font-weight: 500;
    color: var(--color-primary);
  }
  .nc-sum {
    display: -webkit-box;
    -webkit-line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
    font-size: 12.5px;
    line-height: 1.45;
    color: var(--color-text);
    word-break: break-word;
  }
  .nc-more {
    font-size: 11px;
    color: var(--color-text-muted);
  }
  .nc-x {
    flex: 0 0 auto;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 26px;
    border: none;
    border-radius: 8px;
    background: transparent;
    color: var(--color-text-faint);
    cursor: pointer;
  }
  .nc-x:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }

  .nb {
    position: fixed;
    z-index: 60;
    display: flex;
    flex-direction: column;
    border: 1px solid var(--color-border);
    border-radius: var(--radius-lg);
    background: var(--color-surface-raised);
    /* 阴影走主题令牌：暗色要够深才立得住，浅色 0.28 的黑投影会糊成一圈脏边。 */
    box-shadow: var(--shadow-modal);
    overflow: hidden;
    /* 浮层不能触发窗口拖动（中栏/右栏 topbar 是 drag 区） */
    -webkit-app-region: no-drag;
    app-region: no-drag;
  }

  .nb-head {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 11px 14px 9px;
    font-size: 13px;
    color: var(--color-text);
    border-bottom: 1px solid var(--color-border-weak);
  }
  .nb-head strong {
    font-weight: 600;
    letter-spacing: -0.01em;
  }
  .nb-head-sp {
    flex: 1;
  }
  .nb-readall {
    border: none;
    background: transparent;
    /* primary 在浅色主题的小字号上只有 3.6:1，弱一档的 strong 才是正文级对比度。 */
    color: var(--color-primary-strong);
    font-size: 11.5px;
    cursor: pointer;
    padding: 3px 7px;
    border-radius: var(--radius-sm);
  }
  .nb-readall:hover {
    background: var(--color-hover);
  }

  .nb-tabs {
    display: flex;
    align-items: center;
    gap: 2px;
    padding: 8px 12px 6px;
  }
  .nb-tab {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    padding: 4px 9px;
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--color-text-muted);
    font-size: 12px;
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .nb-tab:hover {
    background: var(--color-hover);
    color: var(--color-text-secondary);
  }
  .nb-tab.on {
    background: var(--color-primary-soft);
    color: var(--color-text);
    font-weight: 500;
  }
  .nb-tab-n {
    font-size: 11px;
    color: var(--color-text-muted);
    font-variant-numeric: tabular-nums;
  }
  .nb-tab.on .nb-tab-n {
    color: var(--color-primary-strong);
  }

  .nb-list {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 0 0 4px;
  }

  .nb-item {
    position: relative;
    border-top: 1px solid var(--color-border-weak);
  }
  .nb-item:first-child {
    border-top: none;
  }

  /* 整行通栏：分隔线、悬停底色都顶到面板两边，读起来像一份收件箱，而不是一叠卡片。 */
  .nb-row {
    display: flex;
    flex-direction: column;
    gap: 4px;
    width: 100%;
    padding: 9px 14px 10px;
    border: none;
    background: transparent;
    text-align: left;
    cursor: pointer;
    transition: background var(--transition-fast);
  }
  .nb-row:hover {
    background: var(--color-hover);
  }
  .nb-row:active {
    background: var(--color-press);
  }

  /* 值得多看一眼的三类通知只给圆点上色：小字号彩色文字在浅色主题下过不了对比度，
     而类别本来就是个「扫一眼」的信号，圆点足够。 */
  .nb-item.cat-mine .ni-dot {
    background: var(--color-primary);
  }
  .nb-item.cat-call .ni-dot {
    background: var(--color-warning);
  }
  .nb-item.cat-flow .ni-dot {
    background: var(--color-success);
  }

  /* 已读：收掉圆点、标题降一档，但正文仍用 secondary（不是 muted + opacity，
     浅色纸面上那会掉到 3:1 以下，整块发灰）。 */
  .nb-item.read .ni-dot {
    background: transparent;
  }
  .nb-item.read .ni-kind {
    color: var(--color-text-muted);
    font-weight: 400;
  }
  .nb-item.read .ni-sum {
    color: var(--color-text-secondary);
  }

  .ni-top {
    display: flex;
    align-items: center;
    gap: 7px;
    min-width: 0;
  }
  .ni-dot {
    flex: 0 0 auto;
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--color-primary);
  }
  .ni-who {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 11.5px;
    color: var(--color-text-muted);
  }
  .ni-kind {
    color: var(--color-text-secondary);
    font-weight: 500;
  }
  .ni-actor {
    color: var(--color-text-muted);
  }
  .ni-time {
    flex: 0 0 auto;
    font-size: 10.5px;
    color: var(--color-text-muted);
    font-variant-numeric: tabular-nums;
  }
  .ni-sum {
    display: -webkit-box;
    -webkit-line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
    padding-left: 13px;
    font-size: 12.5px;
    line-height: 1.5;
    color: var(--color-text);
    word-break: break-word;
  }

  .nb-more {
    padding: 12px 14px;
    font-size: 11px;
    color: var(--color-text-muted);
    text-align: center;
  }
  .nb-empty {
    padding: 28px 14px;
    font-size: 12px;
    color: var(--color-text-muted);
    text-align: center;
  }
</style>
