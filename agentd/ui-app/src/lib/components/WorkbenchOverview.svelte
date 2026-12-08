<script lang="ts">
  // 全局视图（v4，2026-11-23）。
  // 用户反馈 v2「和网站端工作台重名、员工详情界面不要、只要一个看全局的界面」→
  // 删掉详情层，只保留一屏：在做什么 / 做了什么。点员工行 = 切过去开始干活，不再下钻。
  // v4：加第三屏「自动化」（2026-11-23「把哪些定时任务在跑、上次跑得怎样、哪个员工名下
  // 有哪几个机器人也收进那一屏」）——按员工分组列定时任务 + 机器人，闭环上一屏的盲区。
  // 入口在左栏底部员工切换器；刷新交给后台轮询，界面上不放刷新按钮。
  import { onMount } from 'svelte';
  import Empty from '$lib/components/Empty.svelte';
  import Segmented from '$lib/components/Segmented.svelte';
  import {
    api,
    type Connection,
    type ImThreadItem,
    type ProjectOverview,
    type Schedule,
    type Snapshot,
    type Thread
  } from '$lib/api/client';
  import { cfg, setActiveConnection } from '$lib/stores/app.svelte';
  import { pendingAsks } from '$lib/stores/pending.svelte';
  import { openThread } from '$lib/stores/chat.svelte';
  import {
    imSt,
    jobs,
    botCards,
    botStatus,
    botPlatformLabel,
    openBotTimeline,
    openBotRuns,
    showChat,
    type BotCard
  } from '$lib/stores/bots.svelte';
  import { cronLine, cronLastLine, cronTone } from '$lib/schedule';
  import { registerPoll } from '$lib/polling';
  import { atMs, relTime } from '$lib/time';
  import { pathName } from '$lib/fsPath';

  type View = 'live' | 'done' | 'auto';
  type ConnData = {
    threads: Thread[];
    im: ImThreadItem[];
    projects: ProjectOverview[];
    loading: boolean;
    error: string | null;
  };
  type Recent = {
    name: string;
    id: string;
    title: string;
    sub: string;
    at: string;
    thread?: Thread;
    im?: ImThreadItem;
  };

  const EMPTY: ConnData = { threads: [], im: [], projects: [], loading: false, error: null };

  let view = $state<View>('live');
  let snap = $state<Snapshot | null>(null);
  let data = $state<Record<string, ConnData>>({});

  const conns = $derived<Connection[]>(cfg.data?.connection ?? []);
  const runningCount = $derived(
    (snap?.connections ?? []).reduce(
      (n, c) => n + c.runs.filter((r) => !r.finished_at && (r.status ?? 'running') === 'running').length,
      0
    )
  );

  function setView(v: string) {
    view = v === 'done' || v === 'auto' ? v : 'live';
  }

  // ── 自动化屏（2026-11-23）：定时任务 + 机器人都按员工分组 ──
  // jobs / imSt 是全局常驻 store（5s 一拍，见 startJobsPolling / startImPolling），
  // 这里只读不拉，跟左栏、自动化 hub 同一份数据、同一套人话口径（cronLine / botStatus）。
  type AutoGroup = { name: string; jobs: Schedule[]; bots: BotCard[] };

  const allBots = $derived<BotCard[]>(botCards());
  const autoGroups = $derived<AutoGroup[]>(
    conns.map((c) => ({
      name: c.name,
      jobs: (jobs.items ?? []).filter((j) => j.connection === c.name),
      bots: allBots.filter((b) => b.connection === c.name)
    }))
  );
  const autoCount = $derived(autoGroups.reduce((n, g) => n + g.jobs.length + g.bots.length, 0));

  /// 定时任务 → 打开它的专属会话（跟左栏定时任务行同一行为）。
  function openJob(j: Schedule) {
    setActiveConnection(j.connection);
    if (j.thread_id) {
      showChat();
      void openThread(j.thread_id);
    }
  }

  /// 机器人 → 有群直接进群会话，多个群交给现成的选群入口（跟左栏机器人行一致）。
  function openBot(b: BotCard) {
    setActiveConnection(b.connection);
    openBotRuns(b.statusKey);
  }

  function d(name: string): ConnData {
    return data[name] ?? EMPTY;
  }

  function runningOf(name: string) {
    return (snap?.connections.find((c) => c.name === name)?.runs ?? []).filter(
      (r) => !r.finished_at && (r.status ?? 'running') === 'running'
    );
  }

  function pendingOf(name: string) {
    return pendingAsks.items.filter((a) => a.connection === name);
  }

  function mainProjectOf(name: string): ProjectOverview | null {
    const ps = d(name).projects.filter((p) => !p.summary_error);
    if (!ps.length) return null;
    return [...ps].sort((a, b) => (b.task_total ?? 0) - (a.task_total ?? 0))[0] ?? null;
  }

  function stateOf(name: string): { tone: string; label: string; doing: string } {
    const runs = runningOf(name);
    const asks = pendingOf(name);
    const hd = d(name);
    const connRuns = snap?.connections.find((c) => c.name === name)?.runs ?? [];
    const stuck = connRuns.some(
      (r) => r.finished_at && !r.ok && Date.now() - atMs(r.at) < 30 * 60_000
    );
    if (runs.length) {
      return { tone: 'run', label: `在干 ${runs.length}`, doing: runs[0].detail || runs[0].prompt || runs[0].event_type };
    }
    if (asks.length) {
      return { tone: 'wait', label: `等你答 ${asks.length}`, doing: asks[0].session || '有一条任务停在确认点' };
    }
    if (stuck) return { tone: 'stuck', label: '刚出错', doing: '最近一次执行失败，去看看是不是凭据或目录变了' };
    const newest = [...hd.threads, ...hd.im].sort((a, b) => atMs(b.updated_at) - atMs(a.updated_at))[0];
    return { tone: 'idle', label: '空闲', doing: newest ? newest.title : '还没有会话' };
  }

  function allRecent(): Recent[] {
    return conns
      .flatMap((c) => {
        const hd = d(c.name);
        return [
          ...hd.threads.map((t): Recent => ({
            name: c.name,
            id: t.id,
            title: t.title,
            sub: `${pathName(t.workdir) || '未设目录'} · ${t.turns} 轮${t.unread ? ' · 未读' : ''}`,
            at: t.updated_at,
            thread: t
          })),
          ...hd.im.map((t): Recent => ({
            name: c.name,
            id: t.id,
            title: t.title,
            sub: `群会话 · ${t.chat_name || '未命名群'}`,
            at: t.updated_at,
            im: t
          }))
        ];
      })
      .sort((a, b) => atMs(b.at) - atMs(a.at));
  }

  async function loadAll() {
    const names = conns.map((c) => c.name);
    if (!names.length) return;
    try {
      snap = await api.status();
    } catch {
      // 后端正在重启：保留上一拍。
    }
    await Promise.all(
      names.map(async (name) => {
        try {
          const [ts, ps] = await Promise.all([
            api.threads(name),
            api.projectsOverview(name).catch(() => ({ ok: false as const, error: '拉不到项目' }))
          ]);
          data = {
            ...data,
            [name]: {
              threads: ts.items ?? [],
              im: ts.im_items ?? [],
              projects: ps.ok === false ? d(name).projects : (ps.projects ?? []),
              loading: false,
              error: null
            }
          };
        } catch (e) {
          data = {
            ...data,
            [name]: { ...d(name), loading: false, error: e instanceof Error ? e.message : String(e) }
          };
        }
      })
    );
  }

  /// 点员工行 = 切到这个员工并开始干活，不再打开员工详情页。
  function enterStaff(name: string) {
    setActiveConnection(name);
    showChat();
  }

  function openSession(name: string, r: Recent) {
    setActiveConnection(name);
    if (r.im) {
      openBotTimeline(r.im.bot, r.im.chat_id);
      return;
    }
    showChat();
    void openThread(r.id);
  }

  onMount(() => {
    void loadAll();
    return registerPoll({ id: 'workbench.overview', everyMs: () => 15000, run: loadAll });
  });
</script>

<div class="workbench">
  <header class="wb-head">
    <h1>全局视图</h1>
    <div class="summary">
      <span><b>{conns.length}</b> 位员工</span>
      <i></i>
      <span><b class="pri">{runningCount}</b> 在干</span>
      <i></i>
      <span><b class="warn">{pendingAsks.items.length}</b> 等你答</span>
    </div>
  </header>

  <div class="seg-row">
    <Segmented
      value={view}
    options={[
      { value: 'live', label: '在做什么' },
      { value: 'done', label: '做了什么' },
      { value: 'auto', label: '自动化' }
    ]}
      onchange={setView}
      label="全局视图"
    />
  </div>

  {#if conns.length === 0}
    <Empty icon="link" text="还没有员工" note="从底部菜单添加员工后再来看" />
  {:else if view === 'live'}
    <div class="staff-list">
      {#each conns as c (c.name)}
        {@const st = stateOf(c.name)}
        {@const project = mainProjectOf(c.name)}
        <button class="staff {st.tone}" onclick={() => enterStaff(c.name)}>
          <span class="avatar">{c.name.slice(0, 1)}</span>
          <span class="staff-tx">
            <span class="line1"><strong>{c.name}</strong><span class="badge {st.tone}">{st.label}</span></span>
            <span class="doing">{st.doing}</span>
            <span class="tags">
              <span>{project?.name ?? '暂无项目'}</span>
              <span>{c.workdir ? pathName(c.workdir) : '本机'}</span>
            </span>
          </span>
          <span class="arrow">→</span>
        </button>
      {/each}
    </div>
  {:else if view === 'done'}
    <div class="feed">
      {#each allRecent().slice(0, 16) as r (r.id)}
        <div class="row">
          <span class="avatar sm">{r.name.slice(0, 1)}</span>
          <div class="tx">
            <div class="a">{r.title}</div>
            <div class="b"><span>{r.name}</span> · {r.sub}</div>
          </div>
          <span class="time">{relTime(r.at)}</span>
          <button class="mini" onclick={() => openSession(r.name, r)}>打开</button>
        </div>
      {:else}
        <Empty icon="file" text="还没有可展示的会话" />
      {/each}
    </div>
  {:else if view === 'auto'}
    {#if autoCount === 0}
      <Empty icon="clock" text="还没有自动化" note="定时任务和群机器人会按员工列在这里" />
    {:else}
      <div class="auto-list">
        {#each autoGroups as g (g.name)}
          {#if g.jobs.length || g.bots.length}
            <div class="auto-group">
              <div class="auto-head"><span class="avatar sm">{g.name.slice(0, 1)}</span><strong>{g.name}</strong></div>
              {#each g.jobs as j (j.id)}
                {@const tone = cronTone(j)}
                <button class="auto-row" onclick={() => openJob(j)}>
                  <span class="cron-dot {tone}"></span>
                  <span class="auto-main">
                    <span class="t">{j.title}</span>
                    <span class="s">{cronLine(j)}</span>
                    <span class="s last">{cronLastLine(j)}</span>
                  </span>
                  <span class="auto-kind">定时</span>
                </button>
              {/each}
              {#each g.bots as b (b.key)}
                {@const stt = botStatus(b)}
                <button class="auto-row" onclick={() => openBot(b)}>
                  <span class="bot-plat {b.platform}">{botPlatformLabel(b.platform)}</span>
                  <span class="auto-main">
                    <span class="t">{b.name || b.id || '未命名机器人'}</span>
                    <span class="s">{stt.text}{b.groups ? ` · ${b.groups} 个群` : ''}</span>
                  </span>
                  <span class="auto-kind">机器人</span>
                </button>
              {/each}
            </div>
          {/if}
        {/each}
      </div>
    {/if}
  {/if}
</div>

<style>
  .workbench { height: 100%; min-height: 0; overflow-y: auto; background: var(--color-bg); padding: 18px 24px 34px; }
  .wb-head { display: flex; align-items: baseline; gap: 14px; margin-bottom: 14px; }
  .wb-head h1 { font-size: 17px; font-weight: 600; letter-spacing: -0.2px; }
  .summary { display: flex; align-items: center; gap: 8px; font-size: 11.5px; color: var(--color-text-faint); }
  .summary b { font-family: var(--font-mono); font-size: 12px; color: var(--color-text-secondary); font-weight: 500; }
  .summary b.pri { color: var(--color-primary); }
  .summary b.warn { color: var(--color-warning); }
  .summary i { width: 1px; height: 10px; background: var(--color-border); }
  .seg-row { margin-bottom: 12px; }

  .staff-list, .feed { display: flex; flex-direction: column; }
  .staff {
    display: flex; align-items: center; gap: 12px; width: 100%;
    padding: 12px 14px; border: none; border-bottom: 1px solid var(--color-border-weak);
    background: transparent; text-align: left; font-family: var(--font-ui); cursor: pointer;
  }
  .staff:hover { background: var(--color-hover); }
  .avatar {
    flex: 0 0 auto; display: flex; align-items: center; justify-content: center;
    width: 32px; height: 32px; border-radius: var(--radius-md);
    background: var(--color-surface-raised); color: var(--color-text-secondary); font-size: 12px;
  }
  .avatar.sm { width: 24px; height: 24px; font-size: 10px; }
  .staff.run .avatar { background: var(--color-primary-soft); color: var(--color-primary); }
  .staff.wait .avatar { background: rgba(224,108,79,.12); color: var(--color-warning); }
  .staff.stuck .avatar { background: rgba(235,87,87,.12); color: var(--color-danger); }
  .staff-tx { flex: 1; min-width: 0; }
  .line1 { display: flex; align-items: center; gap: 8px; }
  .line1 strong { font-size: 13px; font-weight: 500; color: var(--color-text); }
  .badge { border-radius: 999px; padding: 1px 7px; font-size: 10px; background: var(--color-surface-sunken); color: var(--color-text-muted); white-space: nowrap; }
  .badge.run { background: var(--color-primary); color: var(--color-on-primary); }
  .badge.wait { background: var(--color-warning); color: #ffffff; }
  .badge.stuck { background: var(--color-danger); color: #ffffff; }
  .doing { display: block; margin-top: 2px; font-size: 11.5px; color: var(--color-text-secondary); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .tags { display: flex; gap: 10px; margin-top: 4px; font-size: 10.5px; color: var(--color-text-faint); }
  .tags span { white-space: nowrap; overflow: hidden; text-overflow: ellipsis; max-width: 280px; }
  .arrow { color: var(--color-text-faint); font-size: 14px; }
  .row { display: flex; align-items: center; gap: 10px; padding: 10px 2px; border-bottom: 1px solid var(--color-border-weak); }
  .row:last-child { border-bottom: none; }
  .tx { flex: 1; min-width: 0; }
  .tx .a { font-size: 12.5px; color: var(--color-text); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .tx .b { font-size: 10.5px; color: var(--color-text-faint); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .tx .b span { color: var(--color-primary); }
  .time { font-family: var(--font-mono); font-size: 10px; color: var(--color-text-faint); white-space: nowrap; }
  .mini { border: 1px solid var(--color-border); border-radius: var(--radius-sm); background: transparent; color: var(--color-primary); font-family: var(--font-ui); font-size: 11px; padding: 2px 8px; cursor: pointer; }
  .mini:hover { background: var(--color-primary-soft); }

  /* 自动化屏：按员工分组，每条一行摘要。文字压到最少，只留判断状态必需的信息。 */
  .auto-list { display: flex; flex-direction: column; gap: 18px; }
  .auto-group { display: flex; flex-direction: column; }
  .auto-head { display: flex; align-items: center; gap: 8px; padding: 0 2px 6px; }
  .auto-head strong { font-size: 11.5px; font-weight: 600; color: var(--color-text-secondary); }
  .auto-row {
    display: flex; align-items: center; gap: 10px; width: 100%;
    padding: 9px 12px; border: none; border-bottom: 1px solid var(--color-border-weak);
    background: transparent; text-align: left; font-family: var(--font-ui); cursor: pointer;
  }
  .auto-row:last-child { border-bottom: none; }
  .auto-row:hover { background: var(--color-hover); }
  .cron-dot { flex: 0 0 auto; width: 7px; height: 7px; border-radius: 50%; background: var(--color-text-faint); }
  .cron-dot.on { background: var(--color-success); }
  .cron-dot.bad { background: var(--color-danger); }
  .bot-plat {
    flex: 0 0 auto; min-width: 30px; text-align: center; padding: 2px 4px;
    border-radius: var(--radius-sm); font-size: 9.5px; line-height: 1.4;
    background: var(--color-surface-sunken); color: var(--color-text-muted);
  }
  .auto-main { flex: 1; min-width: 0; display: flex; flex-direction: column; gap: 1px; }
  .auto-main .t { font-size: 12.5px; color: var(--color-text); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .auto-main .s { font-size: 10.5px; color: var(--color-text-faint); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .auto-main .s.last { color: var(--color-text-muted); }
  .auto-kind { flex: 0 0 auto; font-size: 10px; color: var(--color-text-faint); }
</style>
