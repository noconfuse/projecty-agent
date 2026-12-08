<script lang="ts">
  // 右栏「知识库」:文档一览 + 双状态正文。
  //   · 列表：home 九分组 / scope 筛选 / 搜索，三原则同 ProjectsPanel（可见才拉、权限交网页端、深操作跳 Web）。
  //   · 正文两态：
  //       预览（默认）—— 本地 WikiMarkdown 只读渲染，可选中一段注入对话，让 AI 用
  //         wiki_edit_content(wiki_id, old_string=选中原文) 局部改；
  //       云端 —— iframe 载入 webUrlFor('/wiki/<id>')，复用网站端 Milkdown + Yjs 编辑器做多人协同。
  //     iframe 跨域读不到 getSelection() ⇒ 选中注入只有预览态有，这是两态分工的根本原因。
  import { activeConnection, isConnected } from '$lib/stores/app.svelte';
  import { wikiDocOpen, wikiDocRefresh, type WikiDocMode } from '$lib/stores/wiki-doc.svelte';
  import { webUrlFor } from '$lib/webopen';
  import {
    api,
    type WikiHomeDoc,
    type WikiSearchHit,
    type WikiContent
  } from '$lib/api/client';
  import { relTime } from '$lib/time';
  import { startDrag, endDrag } from '$lib/chips.svelte';
  import Loading from '$lib/components/Loading.svelte';
  import Empty from '$lib/components/Empty.svelte';
  import NotConnected from '$lib/components/NotConnected.svelte';
  import Icon from '$lib/components/Icon.svelte';
  import WikiMarkdown from '$lib/components/WikiMarkdown.svelte';

  let { active = false }: { active?: boolean } = $props();

  type Scope = 'all' | 'project' | 'global';
  /// 列表里的统一行:home 的 HomeDoc 和 search 的 hit 归一到这个形状。
  interface Row {
    id: string;
    title: string;
    scope: string;
    by: string;
    at: string;
    context?: string | null;
    snippet?: string;
    version: number;
  }

  let scope = $state<Scope>('all');
  let keyword = $state('');
  let searchOpen = $state(false);
  let searchInput = $state<HTMLInputElement | undefined>(undefined);
  let rows = $state<Row[]>([]);
  let err = $state<string | null>(null);
  let loading = $state(false);
  let lastAt = 0;
  let lastKey = '';
  /** 切范围时正在拉数据：记下待办，当前请求回来后立刻补拉，不能把新范围吞掉。 */
  let reloadQueued = false;
  let lastScope: Scope = 'all';

  // 就地展开的正文
  let open = $state<Row | null>(null);
  let content = $state<WikiContent | null>(null);
  let contentLoading = $state(false);
  let contentErr = $state<string | null>(null);

  // 正文状态：preview=本地渲染（可选中注入）；cloud=iframe 云端编辑器（多人协同）
  let docMode = $state<WikiDocMode>('preview');
  let cloudUrl = $state('');
  let cloudFocus = $state('');
  let cloudLoaded = $state(false);
  let cloudBlocked = $state(false);
  let cloudTimer: ReturnType<typeof setTimeout> | undefined;
  let seenReq = 0;
  /// 正文刷新：seq 防串（打开 / 新一次同步都让在飞的那次作废）。
  let seenRefresh = 0;
  let syncSeq = 0;

  const STALE_MS = 5 * 60_000;

  function homeToRows(home: NonNullable<Awaited<ReturnType<typeof api.wikiHome>>['data']>): Row[] {
    // 九分组按「与人身相关性」排列，先到的优先；按 wiki_id 去重。
    const seen = new Set<string>();
    const out: Row[] = [];
    const groups: (keyof typeof home)[] = [
      'granted', 'mentioned', 'managed_project', 'review_tasks', 'my_tasks',
      'created', 'edited', 'recent', 'dept'
    ];
    for (const g of groups) {
      for (const d of (home[g] ?? []) as WikiHomeDoc[]) {
        if (seen.has(d.wiki_id)) continue;
        seen.add(d.wiki_id);
        out.push({
          id: d.wiki_id,
          title: d.title,
          scope: d.scope,
          by: d.last_modified_by_name ?? '未知',
          at: relTime(d.last_modified_at),
          context: d.context,
          version: 0
        });
      }
    }
    return out;
  }

  function searchToRows(hits: WikiSearchHit[]): Row[] {
    return hits.map((h) => ({
      id: h.id,
      title: h.title,
      scope: h.scope,
      by: '',
      at: relTime(h.last_modified_at),
      snippet: h.snippet,
      version: h.version
    }));
  }

  async function load(force = false) {
    if (!isConnected()) {
      rows = [];
      err = null;
      lastAt = 0;
      reloadQueued = false;
      return;
    }
    if (loading) {
      reloadQueued = true;
      return;
    }
    const key = `${scope}|${keyword.trim()}`;
    if (!force && key === lastKey && lastAt && Date.now() - lastAt < STALE_MS) return;
    loading = true;
    const conn = activeConnection.name ?? undefined;
    try {
      const kw = keyword.trim();
      if (kw) {
        const r = await api.wikiSearch(kw, conn);
        if (r?.ok === false) {
          err = r.error ?? '搜不到知识库';
          return;
        }
        rows = searchToRows(r?.data ?? []);
      } else if (scope === 'all') {
        // 「全部」用 home 九分组去重 —— 天然就是「跟我相关的」，见 X.
        const r = await api.wikiHome(conn);
        if (r?.ok === false) {
          err = r.error ?? '拉不到知识库';
          return;
        }
        rows = r?.data ? homeToRows(r.data) : [];
      } else {
        const r = await api.wikis(conn, scope);
        if (r?.ok === false) {
          err = r.error ?? '拉不到知识库';
          return;
        }
        rows = (r?.data ?? []).map((w) => ({
          id: w.id,
          title: w.title,
          scope: w.scope,
          by: w.last_modified_by_name ?? '未知',
          at: relTime(w.last_modified_at),
          version: w.version
        }));
      }
      err = null;
      lastAt = Date.now();
      lastKey = key;
    } catch (e) {
      err = e instanceof Error ? e.message : String(e);
    } finally {
      loading = false;
      // 上一条请求飞着时用户改了范围：立刻补拉，别停在旧数据上。
      if (reloadQueued) {
        reloadQueued = false;
        void load(true);
      }
    }
  }

  // 切到本 tab / 切范围立即拉（点击要有可见 loading）；关键词才走 250ms 防抖。
  // `load()` 内部按 lastKey + 5 分钟缓存去重。
  let searchTimer: ReturnType<typeof setTimeout> | undefined;
  let wasActive = false;
  $effect(() => {
    const kw = keyword.trim();
    const sc = scope;
    if (!active) {
      wasActive = false;
      return;
    }
    const first = !wasActive;
    const scopeChanged = sc !== lastScope;
    lastScope = sc;
    wasActive = true;
    clearTimeout(searchTimer);
    if (scopeChanged) {
      // 换范围：旧列表属于另一个范围，清空它 → 大 loading 顶上来，
      // 不会「生硬地拿旧内容切过去」。
      rows = [];
      void load();
    } else if (first || !kw) {
      // 切走再回来：同范围的旧列表仍有效，留着它（load 命中缓存就什么都不做，
      // 没命中才重拉），否则从文档返回时列表是空的。清空搜索同理，立即拉。
      void load();
    } else {
      // 关键词变化：保留旧结果避免每敲一个字就闪，250ms 防抖后再拉。
      searchTimer = setTimeout(() => void load(), 250);
    }
    return () => clearTimeout(searchTimer);
  });

  // 外部入口只投递「打开请求」，正文加载 / 两态切换仍只在本组件里发生。
  // seq 去重：同一个 id 再打开必须重新定位（比如 agent 又改了同一篇）。
  $effect(() => {
    const req = wikiDocOpen.current;
    if (!req || req.seq === seenReq) return;
    seenReq = req.seq;
    // 同一篇已经在前台打开：别重新加载正文（闪 loading），也别把用户手动切到的
    // 云端态拽回预览。预览态静默重拉即可（end 帧的 wikiDocRefresh 会退避重试），
    // 云端 iframe 自带协同 WS、本来就实时，不用动。
    if (open?.id === req.id) {
      if (docMode === 'preview') void syncContent();
      return;
    }
    const row: Row = rows.find((r) => r.id === req.id) ?? {
      id: req.id,
      title: req.title ?? '',
      scope: '',
      by: '',
      at: '',
      version: 0
    };
    void openDoc(row, req.mode, req.focus);
  });

  /** 统一打开：列表点击默认预览；外部入口（agent 写文档 / 动态 / 通知）可直接落云端并带定位串。 */
  async function openDoc(row: Row, mode: WikiDocMode = 'preview', focus = '') {
    clearCloudTimer();
    syncSeq++; // 让在飞的静默同步作废，别把新文档的正文覆盖掉
    open = row;
    content = null;
    contentErr = null;
    docMode = mode;
    cloudFocus = focus;
    if (mode === 'cloud') {
      contentLoading = false;
      await enterCloud();
      return;
    }
    cloudUrl = '';
    cloudLoaded = false;
    cloudBlocked = false;
    contentLoading = true;
    try {
      const r = await api.wikiContent(row.id, activeConnection.name ?? undefined);
      if (r?.ok === false) {
        contentErr = r.error ?? '读不到正文';
        return;
      }
      content = r?.data ?? null;
    } catch (e) {
      contentErr = e instanceof Error ? e.message : String(e);
    } finally {
      contentLoading = false;
    }
  }

  /** 静默重拉当前预览正文：只有版本或正文真变了才换（不闪 loading、不动滚动位置）。
   *  返回是否真的换了 —— 调用方据此决定要不要重试。 */
  async function syncContent(): Promise<boolean> {
    const row = open;
    if (!row || docMode !== 'preview' || !isConnected()) return false;
    const seq = ++syncSeq;
    try {
      const r = await api.wikiContent(row.id, activeConnection.name ?? undefined);
      if (seq !== syncSeq || open?.id !== row.id || docMode !== 'preview') return false;
      if (r?.ok === false) return false;
      const next = r?.data ?? null;
      if (!next) return false;
      if (content && next.version === content.version && next.content === content.content) return false;
      content = next;
      return true;
    } catch {
      return false;
    }
  }

  // B（主动）：agent 写完推来的信号。只在这篇正以前台预览态打开时收敛。
  // wiki_edit_content 走 collab ⇒ 服务端 5s 周期才把内存态 flush 到库，
  // 而 /content 读的是库里的 crdt_state ⇒ 写完立刻拉可能还是旧内容，带退避重试。
  $effect(() => {
    const req = wikiDocRefresh.current;
    if (!req || req.seq === seenRefresh) return;
    seenRefresh = req.seq;
    if (open?.id !== req.id || docMode !== 'preview') return;
    void (async () => {
      for (let i = 0; i < 6; i++) {
        if (await syncContent()) return;
        if (i < 5) await new Promise((r) => setTimeout(r, 1_500));
      }
    })();
  });

  // A（兜底）：低频轮询，覆盖「别人在网页端改」这类没有本地工具事件的变更。
  // 只在面板可见 + 文档打开 + 预览态时挂；云端 iframe 自己实时，不重复拉。
  $effect(() => {
    if (!active || !isConnected()) return;
    const id = open?.id;
    if (!id || docMode !== 'preview') return;
    const timer = setInterval(() => void syncContent(), 5_000);
    return () => clearInterval(timer);
  });

  /// 正文里的 `/wiki/<uuid>` 内链 → 就地打开另一篇（iframe 做不到的桌面能力）。
  function openById(id: string) {
    const found = rows.find((r) => r.id === id);
    void openDoc(found ?? { id, title: '', scope: '', by: '', at: '', version: 0 });
  }

  function clearCloudTimer() {
    if (cloudTimer) {
      clearTimeout(cloudTimer);
      cloudTimer = undefined;
    }
  }

  /** 换票 + 进云端态；`cloudFocus` 由统一入口带来，用于网站端滚动高亮 agent 刚改的段落。 */
  async function enterCloud() {
    if (!open) return;
    cloudLoaded = false;
    cloudBlocked = false;
    const focus = cloudFocus ? `&agentFocus=${encodeURIComponent(cloudFocus)}` : '';
    // embed=1 让网页端跳过 AppShell:iframe 里只留文档编辑器本体,不带左侧栏+全局顶栏。
    cloudUrl = await webUrlFor(`/wiki/${open.id}?embed=1${focus}`);
    docMode = 'cloud';
    clearCloudTimer();
    cloudTimer = setTimeout(() => {
      if (!cloudLoaded) cloudBlocked = true;
    }, 8000);
  }

  /// 预览 ⇄ 云端。回预览重拉正文（云端可能刚改过）。
  async function toggleDocMode() {
    if (!open) return;
    if (docMode === 'preview') {
      cloudFocus = '';
      await enterCloud();
    } else {
      clearCloudTimer();
      cloudFocus = '';
      await openDoc(open);
    }
  }

  function cloudOnLoad() {
    cloudLoaded = true;
    cloudBlocked = false;
    clearCloudTimer();
  }

  /** iframe 被挡时只在应用内重试，不再把文档丢给系统浏览器。 */
  async function retryCloud() {
    cloudUrl = '';
    await enterCloud();
  }

  /** 用户显式点文档头部外链图标：换票后用系统浏览器打开完整网页版（不走 embed）。 */
  async function openDocExternal() {
    if (!open) return;
    try {
      await api.openUrl(await webUrlFor(`/wiki/${open.id}`));
    } catch { /* 用户取消 / 没有默认浏览器 */ }
  }

  function closeDoc() {
    clearCloudTimer();
    open = null;
  }

  function toggleSearch() {
    searchOpen = !searchOpen;
    if (searchOpen) {
      // input 常驻 DOM（展开时现挂）：rAF 后 focus，跟展开动画同帧。
      requestAnimationFrame(() => searchInput?.focus());
    } else {
      keyword = '';
    }
  }

  function scopeLabel(scope: string): string {
    return ({ project: '项目', global: '全局', department: '部门' } as Record<string, string>)[scope] ?? scope;
  }
</script>

<div class="wiki">
  {#if open}
    <!-- 就地正文：预览态本地渲染 / 云端态 iframe 协同编辑 -->
    <div class="doc-head">
      <button class="back" onclick={closeDoc} title="返回列表" aria-label="返回列表">
        <Icon name="chevron-left" size={14} />
      </button>
      <span
        class="doc-title"
        draggable="true"
        ondragstart={(e) => startDrag(e, 'wiki', { id: open?.id ?? '', title: content?.title ?? open?.title ?? '' })}
        ondragend={endDrag}
      >{content?.title ?? open.title}</span>
      <button
        class="head-act"
        class:on={docMode === 'cloud'}
        onclick={() => void toggleDocMode()}
        title={docMode === 'preview' ? '云端协同编辑' : '本地预览'}
        aria-label={docMode === 'preview' ? '切换到云端协同编辑' : '切换到本地预览'}
      >
        <Icon name={docMode === 'preview' ? 'edit' : 'eye'} size={14} />
      </button>
      <button
        class="head-act"
        onclick={() => void openDocExternal()}
        title="在浏览器中打开该文档"
        aria-label="在浏览器中打开该文档"
      >
        <Icon name="external" size={14} />
      </button>
    </div>

    {#if docMode === 'cloud'}
      <div class="cloud-body">
        {#if !cloudBlocked && cloudUrl}
          <!-- onload 跨域成功也会触发；X-Frame-Options / CSP 挡住则不触发 ⇒ 落到 blocked -->
          <iframe class="cloud-frame" src={cloudUrl} title="云端编辑" onload={cloudOnLoad}></iframe>
        {/if}
        {#if !cloudLoaded && !cloudBlocked}
          <div class="load-wrap"><Loading size="lg" /></div>
        {/if}
        {#if cloudBlocked}
          <div class="cloud-blocked">
            <Empty icon="alert" text="云端编辑暂不可用" size="sm" />
            <button class="cloud-retry" onclick={() => void retryCloud()}>重试</button>
          </div>
        {/if}
      </div>
    {:else}
      <div class="doc-body">
        {#if contentLoading}
          <div class="load-wrap"><Loading size="lg" /></div>
        {:else if contentErr}
          <div class="hint err">{contentErr}</div>
        {:else if content}
          {#if content.version > 0}<div class="doc-ver">版本 {content.version}</div>{/if}
          <WikiMarkdown
            markdown={content.content}
            wikiId={open.id}
            wikiTitle={content?.title ?? open.title}
            openWiki={openById}
          />
        {:else}
          <Empty icon="file" text="没有正文" size="sm" />
        {/if}
      </div>
    {/if}
  {:else}
    <div class="wiki-head">
      <span class="h-title">知识库</span>
      <span class="count">{rows.length ? `${rows.length} 篇` : ''}</span>
      <span class="find-wrap">
        <button class="manage find-open" onclick={toggleSearch} title="搜索文档" aria-label="搜索文档">
          <Icon name="search" size={14} />
        </button>
        {#if searchOpen}
          <!-- 胶囊以搜索图标为右锚点往左长，不占独立一行。视觉与中栏会话搜索逐项一致：
               无阴影、发丝描边、全圆角、透明输入框 —— 不用 box-shadow / 不亮按钮底。
               用 @keyframes 而非 Svelte transition：退场靠 rAF，窗口遮挡时会留幽灵元素。 -->
          <div class="find">
            <Icon name="search" size={13} />
            <input
              bind:this={searchInput}
              class="find-input"
              type="text"
              placeholder="搜索文档标题或正文"
              bind:value={keyword}
              aria-label="搜索知识库"
              spellcheck="false"
              autocomplete="off"
            />
            <button class="find-x" onclick={toggleSearch} title="关闭搜索" aria-label="关闭搜索">
              <Icon name="close" size={12} />
            </button>
          </div>
        {/if}
      </span>
      <div class="scope" role="tablist" aria-label="范围">
        <button class:on={scope === 'all'} role="tab" aria-selected={scope === 'all'} onclick={() => (scope = 'all')}>全部</button>
        <button class:on={scope === 'project'} role="tab" aria-selected={scope === 'project'} onclick={() => (scope = 'project')}>项目</button>
        <button class:on={scope === 'global'} role="tab" aria-selected={scope === 'global'} onclick={() => (scope = 'global')}>全局</button>
      </div>
    </div>

    <div class="wiki-list">
      {#if !isConnected()}
        <NotConnected what="知识库" />
      {:else if err}
        <div class="hint err">
          拉不到知识库：{err}
          <button class="retry" onclick={() => load(true)}>重试</button>
        </div>
      {:else if loading && rows.length === 0}
        <div class="load-wrap"><Loading size="lg" /></div>
      {:else if rows.length === 0}
        <Empty icon="file" text={keyword.trim() ? '没搜到文档' : '还没有文档'} size="sm" />
      {:else}
        {#each rows as row (row.id)}
          <button
            class="row"
            type="button"
            draggable="true"
            ondragstart={(e) => startDrag(e, 'wiki', { id: row.id, title: row.title })}
            ondragend={endDrag}
            onclick={() => void openDoc(row)}
            title={row.snippet ?? row.context ?? row.title}
          >
            <span class="row-top">
              <Icon name="file" size={14} />
              <span class="row-title">{row.title}</span>
            </span>
            <span class="row-meta">
              <span class="tag">{scopeLabel(row.scope)}</span>
              {#if row.by}<span>{row.by}</span>{/if}
              {#if row.at}<span>{row.at}</span>{/if}
            </span>
            {#if row.snippet}<span class="row-snippet">{row.snippet}</span>{/if}
          </button>
        {/each}
      {/if}
    </div>
  {/if}
</div>

<style>
  .wiki { display: flex; flex-direction: column; height: 100%; min-height: 0; }
  .wiki-head {
    display: flex; align-items: center; gap: 8px;
    padding: 10px 12px; border-bottom: 0.5px solid var(--color-border-weak);
  }
  .h-title { font-size: 13px; font-weight: 500; color: var(--color-text); }
  .count { flex: 1; font-family: var(--font-mono); font-size: 11px; color: var(--color-primary); letter-spacing: .08em; }
  .manage {
    display: inline-flex; align-items: center; justify-content: center;
    width: 24px; height: 24px; border: 0; background: transparent;
    color: var(--color-text-muted); cursor: pointer; border-radius: 4px;
  }
  .manage:hover { background: var(--color-hover); color: var(--color-text); }

  /* 搜索胶囊：以图标为右锚点往左展开，不占独立一行 —— 与 ChatPanel 会话搜索同一套：
     无 box-shadow、发丝描边、全圆角、透明输入框。展开时胶囊盖住触发图标本身。 */
  .find-wrap { position: relative; flex: 0 0 auto; display: inline-flex; }
  .find-open { display: flex; }
  .find {
    position: absolute; right: 0; top: 50%; translate: 0 -50%;
    display: flex; align-items: center; gap: 4px;
    width: 210px; height: 26px; padding: 0 6px 0 9px;
    background: var(--color-surface); border: 1px solid var(--color-border-weak);
    border-radius: 999px; color: var(--color-text-muted); overflow: hidden;
    animation: find-grow var(--motion-base) var(--ease-out);
  }
  @keyframes find-grow {
    from { width: 24px; opacity: 0.6; }
    to   { width: 210px; opacity: 1; }
  }
  .find-input {
    flex: 1; min-width: 0; height: auto; padding: 0; font-size: 12px;
    background: transparent; border: none; border-radius: 0; box-shadow: none;
    color: var(--color-text);
  }
  .find-input:focus, .find-input:focus-visible { outline: none; border: none; box-shadow: none; }
  .find-input::placeholder { color: var(--color-text-muted); }
  .find-x {
    display: flex; align-items: center; justify-content: center;
    flex: 0 0 auto; width: 22px; height: 22px; padding: 0;
    background: transparent; border: 0; border-radius: 4px;
    color: var(--color-text-muted); cursor: pointer;
  }
  .find-x:hover { background: var(--color-hover); color: var(--color-text); }

  /* 范围切换搬进头顶栏：与搜索图标同排，搜索胶囊仍以图标为右锚点往左长，不覆盖它。 */
  .scope { flex: 0 0 auto; display: flex; gap: 2px; }
  .scope button {
    font-size: 11px; padding: 3px 8px; border: 0; border-radius: 5px;
    background: var(--color-surface-sunken); color: var(--color-text-muted); cursor: pointer;
  }
  .scope button.on { background: var(--color-primary); color: var(--color-on-primary); }

  .wiki-list { flex: 1 1 auto; min-height: 0; overflow-y: auto; }
  .row {
    display: flex; flex-direction: column; gap: 5px; width: 100%; text-align: left;
    padding: 9px 12px; border: 0; border-bottom: 0.5px solid var(--color-border-weak);
    border-left: 2px solid transparent; background: transparent; cursor: pointer;
  }
  .row:hover { background: var(--color-hover); }
  .row-top { display: flex; align-items: center; gap: 8px; color: var(--color-text-muted); }
  .row-title { font-size: 12.5px; color: var(--color-text); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .row-meta { display: flex; gap: 6px; align-items: center; margin-left: 22px; font-size: 11px; color: var(--color-text-faint); }
  .tag {
    font-size: 10.5px; padding: 1px 6px; border-radius: 3px;
    background: var(--color-surface-raised); color: var(--color-text-muted);
  }
  .row-snippet {
    margin-left: 22px; font-size: 11px; color: var(--color-text-faint);
    overflow: hidden; text-overflow: ellipsis; white-space: nowrap;
  }

  .doc-head { display: flex; align-items: center; gap: 8px; padding: 8px 10px; border-bottom: 0.5px solid var(--color-border-weak); }
  .back { display: inline-flex; align-items: center; justify-content: center; width: 24px; height: 24px; border: 0; background: transparent; color: var(--color-text-muted); cursor: pointer; border-radius: 4px; }
  .back:hover { background: var(--color-hover); color: var(--color-text); }
  .doc-title { flex: 1; min-width: 0; font-size: 13px; font-weight: 500; color: var(--color-text); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .head-act {
    display: inline-flex; align-items: center; justify-content: center;
    width: 26px; height: 24px; flex: 0 0 auto;
    border: 0; border-radius: 4px; background: transparent;
    color: var(--color-text-muted); cursor: pointer;
  }
  .head-act:hover { background: var(--color-hover); color: var(--color-text); }
  .head-act.on { background: var(--color-primary-soft); color: var(--color-primary); }

  .doc-body { flex: 1 1 auto; min-height: 0; overflow-y: auto; padding: 12px; }
  .doc-ver { font-family: var(--font-mono); font-size: 10.5px; color: var(--color-text-faint); margin-bottom: 10px; }
  .cloud-body { position: relative; flex: 1 1 auto; min-height: 0; display: flex; }
  .cloud-frame { flex: 1; width: 100%; height: 100%; border: 0; background: var(--color-surface); }
  .cloud-blocked {
    position: absolute; inset: 0; display: flex; flex-direction: column;
    align-items: center; justify-content: center; gap: 10px;
    background: var(--color-surface-raised); color: var(--color-text);
  }
  .cloud-retry {
    padding: 6px 12px; border: 1px solid var(--color-border-strong); border-radius: 6px;
    background: var(--color-surface); color: var(--color-text); font-size: 12px; cursor: pointer;
  }
  .cloud-retry:hover { background: var(--color-hover); }

  .hint { padding: 16px 12px; font-size: 12px; line-height: 1.6; }
  .hint.err { color: var(--color-danger); }
  .retry { display: block; margin-top: 8px; font-size: 11px; border: 0.5px solid var(--color-border); background: transparent; color: var(--color-text); padding: 3px 10px; border-radius: 4px; cursor: pointer; }
  .load-wrap { flex: 1; display: flex; align-items: center; justify-content: center; padding: 28px; }
</style>
