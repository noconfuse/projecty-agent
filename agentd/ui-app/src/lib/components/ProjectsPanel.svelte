<script lang="ts">
  // 右栏「项目」:纯只读一览(`GET /api/projects`,后端代理网页端项目列表 + 每项目汇总聚合)。
  // 三原则(2026-10-22 产品决策):
  //   ① 只读零本地计算 —— 数字全是网页端算好的,前端不加工(口径不漂移);顺序也是后端排的
  //      (逾期多的在前 → 汇总拉不到的沉底 → 完成率低的在前)。
  //   ② 深操作跳网页端 —— 点卡片用一次性票据免登录在右栏开浏览器 tab(跟 FeedPanel 点「查看」同一条链路)。
  //   ③ 可见才刷新 —— 切到这个 tab 才拉,拉一次缓存 5 分钟（不额外放刷新按钮）。
  import { activeConnection, isConnected, openTab } from '$lib/stores/app.svelte';
  import { layout } from '$lib/stores/layout.svelte';
  import { webUrlFor } from '$lib/webopen';
  import { api, type ProjectOverview } from '$lib/api/client';
  import Loading from '$lib/components/Loading.svelte';
  import Empty from '$lib/components/Empty.svelte';
  import NotConnected from '$lib/components/NotConnected.svelte';

  let { active = false }: { active?: boolean } = $props();

  let items = $state<ProjectOverview[]>([]);
  let err = $state<string | null>(null);
  let loading = $state(false);
  let lastAt = 0;

  const STALE_MS = 5 * 60_000;

  async function load(force = false) {
    // 「本机」没有身份：这个面板本来就不该有数据，别拿空 Key 去发请求。
    if (!isConnected()) {
      items = [];
      err = null;
      lastAt = 0;
      return;
    }
    if (loading) return;
    if (!force && lastAt && Date.now() - lastAt < STALE_MS) return;
    loading = true;
    try {
      const r = await api.projectsOverview(activeConnection.name ?? undefined);
      // 跟通知一个约定:上游挂了是 `{ok:false,error}` + HTTP 200,不抛。
      if (r?.ok === false) {
        err = r.error ?? '拉不到项目';
        return;
      }
      items = Array.isArray(r?.projects) ? r.projects : [];
      err = null;
      lastAt = Date.now();
    } catch (e) {
      err = e instanceof Error ? e.message : String(e);
    } finally {
      loading = false;
    }
  }

  // 切到本 tab 才拉
  $effect(() => {
    if (active) void load();
  });

  /** 健康灯:汇总拉不到 = 灰;有逾期 = 红;否则绿。「哪个项目有问题」一眼看到。 */
  function health(p: ProjectOverview): 'ok' | 'bad' | 'err' {
    if (p.summary_error) return 'err';
    return (p.overdue_count ?? 0) > 0 ? 'bad' : 'ok';
  }

  function rate(p: ProjectOverview): number {
    const r = p.completion_rate ?? 0;
    return Math.max(0, Math.min(100, Math.round(r)));
  }

  // ── 点卡片跳网页端项目页(换票 + 拼 URL 收敛在 `lib/webopen.ts`,§3.3) ──
  /** 在右栏新开浏览器 tab 打开项目页(免登录)。
   *  ⚠️ URL 里的是**票据**不是 access_token —— 票只活 5 分钟、用一次即焚;api_key 不出后端。
   *  ⚠️ 项目页路由只认**短键**(`/projects/ALT3`);`(app)` 是路由组不进 URL。
   *  ⚠️ 右栏收着时要自己拉开(§6.1):`openTab` 不碰 `layout.rightOpen`,这里补。 */
  async function openProject(p: ProjectOverview) {
    const url = await webUrlFor(`/projects/${p.key}`);
    openTab({ id: `browser-${Date.now()}`, kind: 'browser', label: p.name, payload: url });
    if (!layout.rightOpen) layout.rightOpen = true;
  }
</script>

<div class="projects">
  <div class="projects-head">
    <span class="n">{items.length ? `${items.length} 个项目` : ''}</span>
  </div>

  <div class="projects-list">
    {#if !isConnected()}
      <NotConnected what="项目" />
    {:else if err}
      <div class="hint err">
        拉不到项目：{err}
        <button class="retry" onclick={() => load(true)}>重试</button>
      </div>
    {:else if loading && items.length === 0}
      <div class="load-wrap"><Loading size="lg" /></div>
    {:else if items.length === 0}
      <Empty icon="folder" text="没有项目" size="sm" />
    {:else}
      <div class="cards">
        {#each items as p (p.key)}
          {@const h = health(p)}
          <button class="card" type="button" onclick={() => openProject(p)} title="打开网页端项目页">
            <span class="card-head">
              <span class="dot {h}" aria-hidden="true"></span>
              <span class="name">{p.name}</span>
              <span class="key">{p.key}</span>
            </span>
            {#if p.summary_error}
              <span class="card-note" title={p.summary_error}>汇总拉不到</span>
            {:else}
              <span class="meter" aria-hidden="true"><span class="meter-in" style:width="{rate(p)}%"></span></span>
              <span class="card-meta">
                <span>{p.done_count ?? 0}/{p.task_total ?? 0} 完成</span>
                {#if (p.overdue_count ?? 0) > 0}<span class="over">逾期 {p.overdue_count}</span>{/if}
                <span class="spacer"></span>
                <span class="pct">{rate(p)}%</span>
                {#if (p.member_count ?? 0) > 0}<span>{p.member_count} 人</span>{/if}
              </span>
            {/if}
          </button>
        {/each}
      </div>
    {/if}
  </div>
</div>

<style>
  .projects {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
  }

  .projects-head {
    flex: 0 0 auto;
    display: flex;
    align-items: center;
    height: 30px;
    padding: 0 12px;
    border-bottom: 1px solid var(--color-border-weak);
  }
  .n {
    flex: 1;
    font-size: 11.5px;
    color: var(--color-text-muted);
  }

  .projects-list {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 10px 10px 14px;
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

  /* 项目 = 卡片（2026-10-25 用户：项目只会很少几个，卡片比一行行账目合适）。
     底色抬到 surface、1px 发丝边框、卡片之间留 8px 空气；不画投影（Flat Paper Rule）。
     自动列：右栏窄时一列，拖宽后自动铺成多列，卡片不会拉成一整条。 */
  .cards {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(220px, 1fr));
    gap: 8px;
  }
  .card {
    display: block;
    width: 100%;
    padding: 10px 12px 11px;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-md);
    background: var(--color-surface);
    text-align: left;
    cursor: pointer;
    transition:
      border-color var(--transition-fast),
      background-color var(--transition-fast);
  }
  .card:hover {
    border-color: var(--color-border-strong);
    background: var(--color-surface-raised);
  }

  .card-head {
    display: flex;
    align-items: baseline;
    gap: 7px;
    min-width: 0;
  }
  /* 健康灯:灰 = 汇总拉不到;红 = 有逾期;绿 = 正常。 */
  .dot {
    flex: 0 0 auto;
    width: 6px;
    height: 6px;
    border-radius: 50%;
    align-self: center;
    background: var(--color-success);
  }
  .dot.bad {
    background: var(--color-danger);
  }
  .dot.err {
    background: var(--color-text-muted);
    opacity: 0.5;
  }
  .name {
    flex: 1;
    min-width: 0;
    font-size: 13px;
    font-weight: 500;
    color: var(--color-text);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .key {
    flex: 0 0 auto;
    font-family: var(--font-mono);
    font-size: 10.5px;
    color: var(--color-text-muted);
  }

  /* 完成率进度条(网页端算好的 completion_rate,前端只管画)。
     轨道用发丝线色,别用 hover 薄层 —— 那在碳面上等于没有轨道,条子像悬空的。 */
  .meter {
    display: block;
    margin-top: 7px;
    height: 3px;
    border-radius: 1px;
    background: var(--color-border-weak);
    overflow: hidden;
  }
  .meter-in {
    display: block;
    height: 100%;
    border-radius: 1px;
    background: var(--color-primary);
  }

  .card-meta {
    display: flex;
    align-items: center;
    gap: 8px;
    margin-top: 6px;
    font-size: 10.5px;
    color: var(--color-text-muted);
    font-variant-numeric: tabular-nums;
    min-width: 0;
  }
  .spacer {
    flex: 1;
  }
  .pct {
    color: var(--color-text-secondary);
  }
  .over {
    color: var(--color-danger);
  }
  .card-note {
    display: block;
    margin-top: 5px;
    font-size: 10.5px;
    color: var(--color-text-muted);
  }
</style>
