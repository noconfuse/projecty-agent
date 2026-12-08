<script lang="ts">
  // 右栏单例 tab「任务」:我的任务列表(`GET /api/my-tasks?scope=`)，按网页端四个 tab 分组
  // （我负责的 / 我创建的 / 我评审的 / 全部）。切到这个 tab 才拉，每格缓存 5 分钟。
  // 2026-11-18 从顶栏浮层搬成右栏普通 tab（跟知识库平级）：一批要看要管的列表，
  // 不该挤在铃铛旁当角标。入口走右栏「+」菜单 / 空状态列表。
  // 点一条走 `openTaskDoc` 统一出口 ⇒ 右栏开一个独立的裸壳 iframe tab 聚焦任务详情。
  import { activeConnection, isConnected } from '$lib/stores/app.svelte';
  import { openTaskDoc } from '$lib/stores/task-doc.svelte';
  import { api, type MyTask } from '$lib/api/client';
  import { startDrag, endDrag } from '$lib/chips.svelte';
  import Loading from '$lib/components/Loading.svelte';
  import Empty from '$lib/components/Empty.svelte';
  import NotConnected from '$lib/components/NotConnected.svelte';
  import Icon from '$lib/components/Icon.svelte';

  let { active = false }: { active?: boolean } = $props();

  // 四个 tab = 网页端「我的任务」的四个 scope（判据在后端，这里只切参数）。
  type Scope = 'assignee' | 'reporter' | 'reviewer' | 'all';
  const SCOPES: { key: Scope; label: string }[] = [
    { key: 'assignee', label: '我负责的' },
    { key: 'reporter', label: '我创建的' },
    { key: 'reviewer', label: '我评审的' },
    { key: 'all', label: '全部' }
  ];
  let scope = $state<Scope>('assignee');
  let items = $state<MyTask[]>([]);
  let err = $state<string | null>(null);
  let loading = $state(false);
  // 面板内搜索：只对当前 scope 已缓存的 items 做前端过滤（标题 / 编号 / 项目）。
  let keyword = $state('');
  let searchOpen = $state(false);
  let searchInput = $state<HTMLInputElement | undefined>(undefined);
  // 默认只看未完成的（已完成/已取消沉底没意义，后端已排到最后）；开关可临时看全部。
  let showDone = $state(false);
  // 项目筛选：跟 scope 正交 —— scope 管「跟我的关系」，这里管「只看哪个项目」。
  // 只过滤当前 scope 已缓存的 items，不额外发请求；项目名从已拉到的任务里汇总。
  let projectFilter = $state<string | null>(null);
  let projectOpen = $state(false);
  let projectWrap = $state<HTMLSpanElement | undefined>(undefined);
  let knownProjects = $state<string[]>([]);

  // 每格各缓存一份（切回来不重新拉、也不串格）。
  // key 带连接身份：不同身份的同名 scope 各存各的，切身份不会命中上一个人的旧列表。
  const cache = new Map<string, { items: MyTask[]; at: number }>();
  const cacheKey = (conn: string | null, sc: Scope) => `${conn ?? '__local__'}:${sc}`;

  const STALE_MS = 5 * 60_000;

  // 项目名清单从「当前身份所有已缓存 scope」汇总，不跨身份累积：
  // 切身份/切回来都重算，避免把上一个人的项目带进筛选菜单。
  function refreshKnownProjects(conn: string | null) {
    const names = new Set<string>();
    for (const s of SCOPES) {
      const hit = cache.get(cacheKey(conn, s.key));
      if (hit) for (const t of hit.items) if (t.project_name) names.add(t.project_name);
    }
    knownProjects = [...names].sort((a, b) => a.localeCompare(b, 'zh-CN'));
  }

  // 上一次渲染的连接身份；effect 里据此判断是不是「切身份」，是则先清掉旧身份残留。
  let lastConn: string | null | undefined = undefined;

  async function load(sc: Scope, force = false, conn: string | null = activeConnection.name) {
    // 「本机」没有身份：任务数据在Projecty那边，这里只给一句连接提示。
    if (!isConnected()) {
      items = [];
      err = null;
      return;
    }
    const key = cacheKey(conn, sc);
    const hit = cache.get(key);
    if (!force && hit && Date.now() - hit.at < STALE_MS) {
      items = hit.items;
      refreshKnownProjects(conn);
      err = null;
      return;
    }
    loading = true;
    // 切过去先把这一格上次的结果摆上，别闪空白。
    items = hit?.items ?? [];
    try {
      const r = await api.myTasks(conn ?? undefined, sc);
      const list = Array.isArray(r?.data?.items) ? r.data.items : [];
      cache.set(key, { items: list, at: Date.now() });
      refreshKnownProjects(conn);
      // 期间又切走了/换了身份 ⇒ 只写缓存，不覆盖当前格。
      if (sc === scope && conn === activeConnection.name) {
        items = list;
        err = null;
      }
    } catch (e) {
      if (sc === scope && conn === activeConnection.name)
        err = e instanceof Error ? e.message : String(e);
    } finally {
      if (sc === scope && conn === activeConnection.name) loading = false;
    }
  }

  // 切到本 tab 才拉；同步读 `scope` + `activeConnection.name` ⇒ 换一格或切连接身份都会重拉。
  $effect(() => {
    const sc = scope;
    const conn = activeConnection.name;
    if (!active) return;
    if (lastConn !== conn) {
      lastConn = conn;
      // 换身份：旧身份的列表 / 错误 / 筛选 / 项目名一律清掉，不留残影。
      items = [];
      err = null;
      projectFilter = null;
      knownProjects = [];
    }
    void load(sc, false, conn);
  });

  function dueText(iso?: string | null): { text: string; state: 'over' | 'soon' | '' } {
    if (!iso) return { text: '', state: '' };
    const t = new Date(iso).getTime();
    if (Number.isNaN(t)) return { text: '', state: '' };
    const d = new Date(iso);
    const p = (n: number) => String(n).padStart(2, '0');
    const text = `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`;
    const diff = t - Date.now();
    if (diff < 0) return { text, state: 'over' };
    if (diff < 7 * 86400_000) return { text, state: 'soon' };
    return { text, state: '' };
  }

  function isDone(t: MyTask) {
    return t.status_category === 'done' || t.status_category === 'canceled';
  }

  // 只过滤当前 scope 已拉到的那一格，不额外发请求：先按完成态收窄，再按关键词搜。
  const shown = $derived.by(() => {
    const kw = keyword.trim().toLowerCase();
    return items.filter((t) => {
      if (!showDone && isDone(t)) return false;
      if (projectFilter && (t.project_name ?? '') !== projectFilter) return false;
      if (!kw) return true;
      return [t.title, t.task_key, t.project_name].some((v) =>
        (v ?? '').toLowerCase().includes(kw)
      );
    });
  });

  function toggleSearch() {
    searchOpen = !searchOpen;
    if (searchOpen) requestAnimationFrame(() => searchInput?.focus());
    else keyword = '';
  }

  function chooseProject(name: string | null) {
    projectFilter = name;
    projectOpen = false;
  }

  // 顺序不在前端排:后端 `order_cross_project_tasks` 是唯一出口(未完成 → 优先级 → 到期 → 组内父先子后),
  // 网页端 /tasks、工作台「我的任务」和这里吃的是同一份顺序。前端只负责把它画出来。
  const PRI_TONE: Record<string, string> = { urgent: 'urgent', high: 'high', medium: 'mid', low: 'low', none: 'low' };
  function priTone(p?: string | null) {
    return PRI_TONE[(p ?? '').trim().toLowerCase()] ?? 'low';
  }

  // 状态着色:后端给的是 status_category(todo/active/review/done/canceled),未知回落 todo。
  function statusKey(t: MyTask): 'todo' | 'active' | 'review' | 'done' | 'canceled' {
    const c = t.status_category;
    return c === 'active' || c === 'review' || c === 'done' || c === 'canceled' ? c : 'todo';
  }

  // 一行只给一个状态出口，优先级：被阻塞 > 已逾期 > 真实状态。
  // 完成/取消保持原状态，不再叠加异常徽章；真实状态放 title，避免信息丢失。
  function stateOf(
    t: MyTask,
    st: ReturnType<typeof statusKey>,
    due: ReturnType<typeof dueText>
  ): { text: string; tone: 'blocked' | 'over' | ''; tip: string } {
    const status = t.status_name || '待处理';
    if (isDone(t)) return { text: status, tone: '', tip: status };
    if ((t.blocked_by_open_count ?? 0) > 0) {
      return { text: '被阻塞', tone: 'blocked', tip: `被阻塞 · 状态：${status}` };
    }
    if (due.state === 'over') {
      return { text: '已逾期', tone: 'over', tip: `已逾期 · 状态：${status}` };
    }
    return { text: status, tone: '', tip: status };
  }

  /** 点一条 ⇒ 走统一出口，在右栏开一个独立 tab 聚焦任务详情（裸壳 iframe）。 */
  function openTask(t: MyTask) {
    openTaskDoc(t.task_key, { title: t.title ?? '' });
  }
</script>

<svelte:window
  onclick={(e) => {
    if (projectOpen && projectWrap && !projectWrap.contains(e.target as Node)) projectOpen = false;
  }}
/>

<div class="tasks">
  <div class="tasks-head">
    <div class="tabs" role="tablist">
      {#each SCOPES as s (s.key)}
        <button
          class="tab"
          class:on={scope === s.key}
          role="tab"
          aria-selected={scope === s.key}
          onclick={() => (scope = s.key)}>{s.label}</button>
      {/each}
    </div>
    <span class="n">{shown.length ? `${shown.length} 条` : ''}</span>
    <button
      class="done-toggle"
      class:on={showDone}
      onclick={() => (showDone = !showDone)}
      title={showDone ? '隐藏已完成任务' : '显示已完成任务'}
      aria-label={showDone ? '隐藏已完成任务' : '显示已完成任务'}
      aria-pressed={showDone}
    >
      <!-- 眼睛表达「显示/隐藏」这一对动作；对勾太像「已完成」本身，容易被误读。 -->
      <Icon name={showDone ? 'eye' : 'eye-off'} size={14} />
    </button>
    <span class="proj-wrap" bind:this={projectWrap}>
      <button
        class="proj-toggle"
        class:on={!!projectFilter}
        onclick={() => (projectOpen = !projectOpen)}
        title={projectFilter ? `项目：${projectFilter}（点击更换）` : '按项目筛选'}
        aria-label={projectFilter ? `项目：${projectFilter}（点击更换）` : '按项目筛选'}
        aria-expanded={projectOpen}
      >
        <Icon name="folder" size={14} />
      </button>
      {#if projectOpen}
        <div class="proj-menu" role="menu" aria-label="按项目筛选">
          <div class="proj-menu-head">按项目筛选</div>
          <button class="proj-opt" class:on={!projectFilter} onclick={() => chooseProject(null)} role="menuitem">
            <span class="proj-name">全部项目</span>
            {#if !projectFilter}<Icon name="dot" size={10} />{/if}
          </button>
          {#each knownProjects as p (p)}
            <button class="proj-opt" class:on={projectFilter === p} onclick={() => chooseProject(p)} role="menuitem">
              <span class="proj-name" title={p}>{p}</span>
              {#if projectFilter === p}<Icon name="dot" size={10} />{/if}
            </button>
          {/each}
        </div>
      {/if}
    </span>
    <span class="find-wrap">
      <button class="find-open" onclick={toggleSearch} title="搜索任务" aria-label="搜索任务">
        <Icon name="search" size={14} />
      </button>
      {#if searchOpen}
        <div class="find">
          <Icon name="search" size={13} />
          <input
            bind:this={searchInput}
            class="find-input"
            type="text"
            placeholder="标题 / 编号 / 项目"
            bind:value={keyword}
            aria-label="搜索任务"
            spellcheck="false"
            autocomplete="off"
          />
          <button class="find-x" onclick={toggleSearch} title="关闭搜索" aria-label="关闭搜索">
            <Icon name="close" size={12} />
          </button>
        </div>
      {/if}
    </span>
  </div>

  <div class="tasks-list">
    {#if !isConnected()}
      <NotConnected what="任务" />
    {:else if err}
      <div class="hint err">
        拉不到任务：{err}
        <button class="retry" onclick={() => load(scope, true)}>重试</button>
      </div>
    {:else if loading && items.length === 0}
      <div class="load-wrap"><Loading size="lg" /></div>
    {:else if items.length === 0}
      <Empty icon="todo" text="没有任务" size="sm" />
    {:else if shown.length === 0}
      <Empty icon="search" text={projectFilter ? '该项目暂无任务' : '没搜到任务'} size="sm" />
    {:else}
      {#each shown as t (t.task_key)}
        {@const due = dueText(t.due_at)}
        {@const done = isDone(t)}
        {@const st = statusKey(t)}
        {@const tone = priTone(t.priority)}
        {@const state = stateOf(t, st, due)}
        <button
          class="row"
          class:done
          type="button"
          draggable="true"
          title="点开看任务详情，拖到中间输入框可引用"
          onclick={() => void openTask(t)}
          ondragstart={(e) => startDrag(e, 'task', { taskKey: t.task_key, title: t.title ?? '' })}
          ondragend={endDrag}
        >
          <span class="pri {tone}" title={t.priority ?? ''}></span>
          <div class="row-top">
            <span class="title" title={t.title}>{t.title || '未命名任务'}</span>
            <span
              class="state st-{st}"
              class:over={state.tone === 'over'}
              class:blocked={state.tone === 'blocked'}
              title={state.tip}
            >{state.text}</span>
          </div>
          <div class="meta">
            <span class="key">{t.task_key}</span>
            {#if t.project_name}<span class="dot">·</span><span class="proj">{t.project_name}</span>{/if}
            {#if due.text}<span class="dot">·</span><span class="due {due.state}">{due.text}</span>{/if}
          </div>
        </button>
      {/each}
    {/if}
  </div>
</div>

<style>
  .tasks {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
  }

  .tasks-head {
    flex: 0 0 auto;
    display: flex;
    align-items: center;
    gap: 6px;
    height: 34px;
    padding: 0 8px;
    border-bottom: 1px solid var(--color-border-weak);
  }
  /* 四个 tab 在窄侧栏里可能放不下 ⇒ 横向滚，不换行、不挤掉右侧计数。 */
  .tabs {
    display: flex;
    align-items: center;
    gap: 1px;
    flex: 1;
    min-width: 0;
    overflow-x: auto;
    scrollbar-width: none;
  }
  .tabs::-webkit-scrollbar {
    display: none;
  }
  .tab {
    flex: 0 0 auto;
    padding: 3px 6px;
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--color-text-muted);
    font-size: 11px;
    white-space: nowrap;
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .tab:hover {
    background: var(--color-hover);
    color: var(--color-text-secondary);
  }
  .tab.on {
    background: var(--color-primary-soft);
    color: var(--color-text);
    font-weight: 500;
  }
  .n {
    flex: 0 0 auto;
    font-size: 11px;
    color: var(--color-text-muted);
    font-variant-numeric: tabular-nums;
  }

  /* 两个 22px 图标按钮共用一套：显示/隐藏已完成、按项目筛选。 */
  .done-toggle,
  .proj-toggle {
    display: flex;
    align-items: center;
    justify-content: center;
    flex: 0 0 auto;
    width: 22px;
    height: 22px;
    padding: 0;
    background: transparent;
    border: none;
    border-radius: 4px;
    color: var(--color-text-muted);
    cursor: pointer;
  }
  .done-toggle:hover,
  .proj-toggle:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .done-toggle.on,
  .proj-toggle.on {
    background: var(--color-primary-soft);
    color: var(--color-text);
  }

  /* 项目筛选菜单：从按钮下方展开，盖住列表左上角，不挤动四个 scope 页签。 */
  .proj-wrap {
    position: relative;
    flex: 0 0 auto;
    display: inline-flex;
  }
  .proj-menu {
    position: absolute;
    top: 26px;
    right: 0;
    z-index: 20;
    min-width: 168px;
    max-width: 240px;
    padding: 4px;
    background: var(--color-surface);
    border-radius: var(--radius-sm);
    box-shadow: var(--shadow-popover);
  }
  .proj-menu-head {
    padding: 4px 7px 5px;
    font-size: 10px;
    color: var(--color-text-muted);
  }
  .proj-opt {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    width: 100%;
    padding: 5px 7px;
    border: 0;
    border-radius: 4px;
    background: transparent;
    color: var(--color-text-secondary);
    font-size: 11.5px;
    text-align: left;
    cursor: pointer;
  }
  .proj-opt:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .proj-opt.on {
    color: var(--color-text);
  }
  .proj-opt :global(.ico) {
    flex: 0 0 auto;
    color: var(--color-primary);
  }
  .proj-name {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  /* 搜索胶囊：跟知识库面板 / 会话搜索同一套 —— 以图标为右锚点往左长，不占独立一行，
     无阴影、发丝描边、全圆角、透明输入框。展开时盖住触发图标本身。 */
  .find-wrap {
    position: relative;
    flex: 0 0 auto;
    display: inline-flex;
  }
  .find-open {
    display: flex;
    align-items: center;
    justify-content: center;
    width: 22px;
    height: 22px;
    padding: 0;
    background: transparent;
    border: none;
    border-radius: 4px;
    color: var(--color-text-muted);
    cursor: pointer;
  }
  .find-open:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .find {
    position: absolute;
    right: 0;
    top: 50%;
    translate: 0 -50%;
    display: flex;
    align-items: center;
    gap: 4px;
    width: 190px;
    height: 26px;
    padding: 0 6px 0 9px;
    background: var(--color-surface);
    border: 1px solid var(--color-border-weak);
    border-radius: 999px;
    color: var(--color-text-muted);
    overflow: hidden;
    animation: find-grow var(--motion-base) var(--ease-out);
  }
  @keyframes find-grow {
    from {
      width: 24px;
      opacity: 0.6;
    }
    to {
      width: 190px;
      opacity: 1;
    }
  }
  .find-input {
    flex: 1;
    min-width: 0;
    height: auto;
    padding: 0;
    font-size: 12px;
    background: transparent;
    border: none;
    border-radius: 0;
    box-shadow: none;
    color: var(--color-text);
  }
  .find-input:focus,
  .find-input:focus-visible {
    outline: none;
    border: none;
    box-shadow: none;
  }
  .find-input::placeholder {
    color: var(--color-text-muted);
  }
  .find-x {
    display: flex;
    align-items: center;
    justify-content: center;
    flex: 0 0 auto;
    width: 22px;
    height: 22px;
    padding: 0;
    background: transparent;
    border: 0;
    border-radius: 4px;
    color: var(--color-text-muted);
    cursor: pointer;
  }
  .find-x:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }

  .tasks-list {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 6px 6px 12px;
  }
  .load-wrap {
    display: flex;
    align-items: center;
    justify-content: center;
    height: 100%;
  }

  .hint {
    padding: 16px 10px;
    font-size: 11.5px;
    color: var(--color-text-muted);
    text-align: center;
  }
  .hint.err {
    color: var(--color-danger);
  }
  .retry {
    margin-left: 6px;
    padding: 2px 8px;
    border: 1px solid var(--color-border-strong);
    border-radius: 4px;
    background: transparent;
    color: var(--color-text-secondary);
    font-size: 11px;
    cursor: pointer;
  }
  .retry:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }

  /* 整行是 <button>(点进任务详情) ⇒ 打平 UA 默认样式，用发丝线分区，不堆卡片。 */
  .row {
    position: relative;
    display: block;
    width: 100%;
    padding: 7px 8px 7px 14px;
    border: 0;
    border-bottom: 1px solid var(--color-border-weak);
    background: transparent;
    font: inherit;
    text-align: left;
    cursor: pointer;
    transition: background var(--transition-fast);
  }
  .row:hover {
    background: var(--color-hover);
  }
  .row.done .title {
    color: var(--color-text-muted);
    text-decoration: line-through;
  }
  /* 已完成/已取消整行退到背景:列表里「还要做的」才该抢眼睛。 */
  .row.done {
    opacity: 0.62;
  }

  /* 左侧竖条只标异常优先级；中低优先级不画，避免每行一根线。 */
  .pri {
    position: absolute;
    left: 6px;
    top: 10px;
    bottom: 10px;
    width: 2px;
    border-radius: 2px;
    background: transparent;
  }
  .pri.urgent {
    background: var(--priority-urgent);
  }
  .pri.high {
    background: var(--priority-high);
  }
  .pri.mid,
  .pri.low {
    background: transparent;
  }

  .row-top {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }
  .title {
    flex: 1;
    min-width: 0;
    font-size: 12.5px;
    color: var(--color-text);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  /* 一行只留一个状态胶囊，固定在主行右端。 */
  .state {
    flex: 0 0 auto;
    padding: 0 6px;
    border-radius: 3px;
    font-size: 9.5px;
    line-height: 15px;
    white-space: nowrap;
    background: var(--color-hover);
    color: var(--color-text-secondary);
  }
  .state.st-todo {
    background: color-mix(in srgb, var(--color-warning) 15%, transparent);
    color: var(--color-warning);
  }
  .state.st-active {
    background: var(--color-primary-soft);
    color: var(--color-primary);
  }
  .state.st-review {
    background: color-mix(in srgb, var(--status-review) 15%, transparent);
    color: var(--status-review);
  }
  .state.st-done {
    background: color-mix(in srgb, var(--color-success) 12%, transparent);
    color: var(--color-success);
  }
  .state.st-canceled {
    background: color-mix(in srgb, var(--color-danger) 12%, transparent);
    color: var(--color-danger);
  }
  .state.over {
    background: rgba(235, 87, 87, 0.14);
    color: var(--color-danger);
  }
  .state.blocked {
    background: rgba(233, 161, 59, 0.14);
    color: var(--color-primary);
  }

  .meta {
    display: flex;
    align-items: center;
    gap: 4px;
    margin-top: 3px;
    font-size: 10.5px;
    color: var(--color-text-muted);
    min-width: 0;
  }
  .key {
    flex: 0 0 auto;
    font-family: var(--font-mono);
    font-variant-numeric: tabular-nums;
    color: var(--color-text-muted);
  }
  .dot {
    flex: 0 0 auto;
    opacity: 0.55;
  }
  .proj {
    flex: 0 1 auto;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .due {
    flex: 0 0 auto;
    font-variant-numeric: tabular-nums;
    color: var(--color-text-muted);
  }
  .due.soon {
    color: var(--color-warning);
  }
  /* 逾期状态已经由主行胶囊表达，日期不再重复标红。 */
  .due.over {
    color: var(--color-text-muted);
  }
</style>
