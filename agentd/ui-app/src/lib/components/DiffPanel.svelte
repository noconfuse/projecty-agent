<script lang="ts">
  import { tick } from 'svelte';
  import { activeConnection } from '$lib/stores/app.svelte';
  import { activeWorkdir, chat } from '$lib/stores/chat.svelte';
  import { api, type GitScope, type GitState } from '$lib/api/client';
  import { splitDiff, renderDiffInline, diffSelectionText, type DiffFile } from '$lib/diff';
  import { placeSelTool } from '$lib/sel-tool';
  import { requestAttach } from '$lib/chips.svelte';
  import { pathName } from '$lib/fsPath';
  import Icon from '$lib/components/Icon.svelte';
  import Empty from '$lib/components/Empty.svelte';
  import Loading from '$lib/components/Loading.svelte';
  import SelToolbar from '$lib/components/SelToolbar.svelte';
  import Dropdown, { type DdOption } from '$lib/components/Dropdown.svelte';
  import { placeBelow, portal } from '$lib/popover';
  import { toast } from '$lib/toast.svelte';

  /// 两个快照口径 + 四个用户仓库口径。
  /// ⚠️ 「最后一轮」只看最近这一轮；「多轮对话」是整个会话累计 —— 两者都来自我们自己的
  /// 快照仓库，跟用户仓库的 git 完全两套基准（见 `agentd/src/git.rs` 模块头）。
  type Scope = 'last' | 'session' | GitScope;
  let { active = false, payload = '' }: { active?: boolean; payload?: string } = $props();

  // ── 状态 ──
  let files = $state<DiffFile[]>([]);
  /// 换了基准（口径 / 目录 / 连接 / 指定轮次）正在等新数据 —— 这段时间画 loading，
  /// 不能画「没有变更」（同基准的 3 秒轮询不算，内容照旧留着）。
  let pending = $state(false);
  let sel = $state('');
  /// diff 正文里选中一段 ⇒ 就地浮出「复制 / 添加到对话」（`SelToolbar`，和文件预览同一枚）。
  let mainEl = $state<HTMLDivElement | null>(null);
  let pick = $state<{ x: number; y: number; text: string } | null>(null);
  /// 按下点，用来判断选区是往哪边长出去的（浮标要落在释放点外侧）。
  let downAt: { x: number; y: number } | null = null;
  let q = $state('');
  let view = $state<'unified' | 'split'>('unified');
  let fold = $state<Record<string, boolean>>({});
  let drawerOpen = $state(false);
  let sideW = $state(240);
  let err = $state<string | null>(null);
  /// 用户仓库的状态（分支 / ahead / behind / is_repo）。`null` = 还没拉到。
  let repo = $state<GitState | null>(null);
  let initing = $state(false);
  let scope = $state<Scope>('work');
  let lastAt = 0;
  let inFlight = false;
  /// 画在屏上的正文属于哪个**基准**（连接 + 目录 + 口径 + 指定那一轮）。
  /// 普通变量：只在 `load()` 里读写，不进依赖图。
  let loadedBasis = '';
  // 提交 / 推送的浮层状态
  let pop = $state<null | 'commit' | 'push'>(null);
  let popStyle = $state('');
  let msg = $state('');
  let popErr = $state<string | null>(null);
  let busy = $state(false);
  let msgEl = $state<HTMLInputElement | null>(null);
  // 连接 / 目录 / 基准任一个变了就换一代；旧请求回来不能覆盖新视图。
  let generation = 0;

  /// 内容是快照口径（不是用户仓库）—— 分支徽章、提交按钮都不该出现。
  const snapshotScope = $derived(scope === 'last' || scope === 'session');

  const scopeOptions = $derived.by((): DdOption[] => [
    { value: 'last', label: '最后一轮', hint: '本轮' },
    { value: 'session', label: '多轮对话', hint: '累计' },
    { value: 'work', label: '未提交', hint: String(repo?.counts.work ?? 0), sep: true },
    { value: 'unstaged', label: '未暂存', hint: String(repo?.counts.unstaged ?? 0) },
    { value: 'staged', label: '已暂存', hint: String(repo?.counts.staged ?? 0) },
    {
      value: 'head',
      label: '已提交',
      hint: repo?.upstream ? (repo.ahead > 0 ? `领先 ${repo.ahead}` : '已同步') : ''
    }
  ]);

  /// `file`：审阅卡片里点某一行时带来的「预选哪个文件」。
  /// 不进 `load()` 的基准 —— 换文件不该把正文清空重拉（同基准，3 秒轮询也不该把它拽回去）。
  function parsePayload(raw: string) {
    try {
      const o = JSON.parse(raw || '{}');
      return {
        scope: String(o.scope ?? '') as Scope,
        run: String(o.run ?? ''),
        file: String(o.file ?? '')
      };
    } catch {
      return { scope: '' as Scope, run: '', file: '' };
    }
  }

  function pickScope(v: string) {
    scope = v as Scope;
    payload = '';
    pop = null;
    void load(true);
  }

  // ── 汇总统计 ──
  const totals = $derived.by(() => {
    let add = 0,
      del = 0;
    for (const f of files) {
      add += f.add;
      del += f.del;
    }
    return { add, del };
  });

  // ── 目录树(扁平化) ──
  interface Row {
    kind: 'dir' | 'file';
    path: string;
    name: string;
    depth: number;
    folded?: boolean;
    file?: DiffFile;
  }
  const rows = $derived.by((): Row[] => {
    const query = q.trim().toLowerCase();
    const all = files.filter((f) => !query || f.path.toLowerCase().includes(query));
    if (!all.length) return [];

    interface Node {
      dirs: Record<string, Node>;
      files: DiffFile[];
    }
    const root: Node = { dirs: {}, files: [] };
    for (const f of all) {
      const parts = f.path.split('/');
      let node = root;
      for (let i = 0; i < parts.length - 1; i++) {
        node = node.dirs[parts[i]] ??= { dirs: {}, files: [] };
      }
      node.files.push(f);
    }
    const out: Row[] = [];
    const walk = (node: Node, prefix: string, depth: number) => {
      for (const d of Object.keys(node.dirs).sort()) {
        const full = prefix ? `${prefix}/${d}` : d;
        const folded = !query && !!fold[full];
        out.push({ kind: 'dir', path: full, name: d, depth, folded });
        if (!folded) walk(node.dirs[d], full, depth + 1);
      }
      for (const f of node.files) {
        out.push({
          kind: 'file',
          path: f.path,
          name: f.path.slice(prefix ? prefix.length + 1 : 0),
          depth,
          file: f
        });
      }
    };
    walk(root, '', 0);
    return out;
  });

  // ── 当前选中的 diff 正文 ──
  const segText = $derived(files.find((f) => f.path === sel)?.text ?? '');
  const bodyHtml = $derived(segText.trim() ? renderDiffInline(segText, view) : '');

  // ── 加载 diff ──
  // 快照口径（最后一轮 / 多轮对话）来自我们自己的快照仓库；其余四个全是用户仓库，互不混用。
  async function load(force = false) {
    const conn = activeConnection.name;
    const dir = activeWorkdir() || undefined;
    const wanted = scope;
    const explicit = parsePayload(payload);
    if (!conn) {
      generation += 1;
      files = [];
      sel = '';
      repo = null;
      err = null;
      loadedBasis = '';
      pending = false;
      return;
    }
    // 轮询中已经在读同一基准就等它回来；连接 / 基准变了则换一代，旧结果会被丢弃。
    if (!force && (inFlight || Date.now() - lastAt < 2000)) return;
    if (!force && typeof document !== 'undefined' && document.hidden) return;
    // ⚠️ 必须放在上面的节流判断之后：提前换代却不发请求，会让旧请求的 finally
    // 永远清不掉 inFlight，面板随后就再也不轮询了。
    const gen = ++generation;
    inFlight = true;
    lastAt = Date.now();
    // 只有**基准**（口径 / 目录 / 连接 / 指定那一轮）变了才清空正文 —— 别让「最后一轮」的
    // 字留在「未提交」下面。同一基准的那 3 秒一轮刷新要留着旧内容等新的回来，否则正在读
    // 的那段每 3 秒白一下（2026-11-04 用户报「里面的内容大约 3s 会闪一下」）。
    const basis = `${conn}|${dir ?? ''}|${wanted}|${
      wanted === 'last' && explicit.scope === 'last' ? explicit.run : ''
    }`;
    if (basis !== loadedBasis) {
      files = [];
      sel = '';
      err = null;
      pending = true;
    }
    loadedBasis = basis;
    try {
      let r: GitState | null = null;
      let rawDiff = '';
      if (wanted === 'last') {
        // 只有这条会话还没有新执行时，才使用「审阅」按钮指定的历史轮次。
        const runId = explicit.scope === 'last' && explicit.run ? explicit.run : '';
        let id = runId;
        let reason = '';
        if (!id) {
          const page = await api.runList(conn, {
            limit: 100,
            thread: chat.selectedId || undefined
          });
          const latest = page.items.find((r) => r.id && r.snapshot);
          id = latest?.id ?? '';
          if (!id) reason = '这条会话还没有可审阅的快照';
        }
        if (id) {
          const d = await api.runDiff(conn, id);
          rawDiff = d.diff || '';
          reason = d.reason || '';
        }
        // 快照正文已经拿到了；仓库状态另取一份，只为了下拉里的三个计数。
        // 这里绝不能把 `r.diff` 当正文 —— 那是「未提交」，不是「最后一轮」。
        r = await api.gitState(conn, dir, 'work');
        if (reason) err = reason;
      } else if (wanted === 'session') {
        // 整个会话累计：基准 = 最早那棵快照（`patch_since_beginning`）。
        // 仓库状态照样另取一份 —— 下拉里的计数和分支跟这条口径无关，但不能消失。
        r = await api.gitState(conn, dir, 'work');
        try {
          rawDiff = (await api.sessionDiff(conn, dir)).diff || '';
        } catch (e) {
          err = e instanceof Error ? e.message : String(e);
        }
      } else {
        r = await api.gitState(conn, dir, wanted);
        rawDiff = r.diff || '';
      }
      if (gen !== generation) return;
      repo = r;
      files = splitDiff(rawDiff);
      // 用户点选的那个文件刷新后还在 ⇒ 选中不动；不在了（改动撤了）才回到第一个。
      if (files.length && !files.some((f) => f.path === sel)) sel = files[0].path;
      if (wanted === 'head' && r?.is_repo) {
        if (!r.upstream) err = '当前分支还没有上游分支';
        else if (r.ahead === 0) err = '当前分支没有领先上游的提交';
      }
    } catch (e) {
      if (gen !== generation) return;
      err = e instanceof Error ? e.message : String(e);
      repo = null;
      files = [];
    } finally {
      if (gen === generation) {
        inFlight = false;
        pending = false;
      }
    }
  }

  /// 在这个目录建 git 仓库 —— 用户点按钮才走，不在后台偷偷 init。
  async function initRepo() {
    const conn = activeConnection.name;
    if (!conn || initing) return;
    initing = true;
    try {
      const r = await api.gitInit(conn, activeWorkdir() || undefined);
      repo = r;
      const next = splitDiff(r.diff || '');
      files = next;
      sel = next.length ? next[0].path : '';
      err = null;
      toast('ok', '已初始化 git 仓库');
    } catch (e) {
      err = e instanceof Error ? e.message : String(e);
    } finally {
      initing = false;
    }
  }

  // ── 提交 / 推送 ────────────────────────────────────────────────
  //
  // 提交 = 工作区里的**全部**改动（后端 `git add -A`，排除 `.projecty`）。面板没有
  // 逐文件勾选，就不能在提交时偷偷只提交 index 里那部分 —— 用户看到「未提交 3」
  // 点提交，就会期待这 3 个一起进去。
  //
  // 推送只推当前分支的上游（后端 `git push` 无参数、绝不 `--force`）；没配上游时
  // 按钮根本不出现，不在面板里教用户配 remote。
  function openPop(kind: 'commit' | 'push', e: MouseEvent) {
    popErr = null;
    popStyle = placeBelow(e.currentTarget as HTMLElement, 280, 240);
    pop = kind;
    if (kind === 'commit') void tick().then(() => msgEl?.focus());
  }

  function closePop() {
    if (busy) return;
    pop = null;
    popErr = null;
  }

  async function doCommit() {
    const conn = activeConnection.name;
    const text = msg.trim();
    if (!conn || busy) return;
    if (!text) {
      popErr = '写一句提交说明';
      return;
    }
    busy = true;
    popErr = null;
    try {
      const r = await api.gitCommit(conn, activeWorkdir() || undefined, text);
      pop = null;
      msg = '';
      toast('ok', `已提交 ${r.hash}`);
      // 提交完工作区是干净的；切到「已提交」才看得到刚提交的那几个 commit。
      scope = 'head';
      await load(true);
    } catch (e) {
      popErr = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
    }
  }

  async function doPush() {
    const conn = activeConnection.name;
    if (!conn || busy) return;
    busy = true;
    popErr = null;
    try {
      await api.gitPush(conn, activeWorkdir() || undefined);
      const up = repo?.upstream ?? '上游';
      pop = null;
      toast('ok', `已推送到 ${up}`);
      await load(true);
    } catch (e) {
      popErr = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
    }
  }

  // 连接 / 会话目录 / 审阅入口的指定轮次变了 ⇒ 立刻重拉
  $effect(() => {
    // 不可见的「审阅」tab 不跟：切回来时下面那条 active effect 会立刻补一拍。
    if (!active) return;
    const conn = activeConnection.name;
    void activeWorkdir();
    void chat.selectedId;
    const target = parsePayload(payload);
    if (target.scope === 'last') scope = 'last';
    // 审阅卡片点的是「某个文件」⇒ 直接把选中挪过去，别停在清单第一个。
    // 数据还没回来也没关系：`load()` 只在 sel 不在 files 里时才回落到第一个，
    // 等这份 diff 到位自然会命中；3 秒轮询也不会把它拽回去。
    if (target.file) sel = target.file;
    if (conn) void load(true);
  });

  // 面板可见时轮询(3 秒);隐藏时停手,不白跑 git。
  // ⚠️ 首拍由上面那条 effect 负责（它带 `force`）—— 这里只上定时器，避免切回来时打两枪。
  $effect(() => {
    if (!active) return;
    const timer = setInterval(() => void load(), 3000);
    return () => clearInterval(timer);
  });

  function toggleFold(path: string) {
    fold[path] = !fold[path];
  }

  function toggleView() {
    view = view === 'split' ? 'unified' : 'split';
  }

  // ── 选中一段 diff ⇒ 复制 / 加到对话（2026-11-14）──
  // 「怎么渲染」和「怎么把选区读回纯代码」同住 `diff.ts`，别在这儿重抄一遍 DOM 细节。
  function onPickDown(e: MouseEvent) {
    downAt = { x: e.clientX, y: e.clientY };
  }

  function onPickUp(e: MouseEvent) {
    if (e.button !== 0 || !mainEl) return;
    // 点在浮标自己身上（正要按它）⇒ 位置别重算，否则鼠标一松浮标挪走、click 落空
    if ((e.target as Element | null)?.closest?.('.sel-tool')) {
      downAt = null;
      return;
    }
    if (!mainEl.contains(e.target as Node)) {
      pick = null;
      return;
    }
    const s = window.getSelection();
    if (!s || s.isCollapsed || !s.rangeCount || !s.toString().trim()) {
      pick = null;
      return;
    }
    const text = diffSelectionText(s);
    if (!text.trim()) {
      pick = null;
      return;
    }
    const dx = downAt ? e.clientX - downAt.x : 0;
    const dy = downAt ? e.clientY - downAt.y : 0;
    downAt = null;
    pick = { ...placeSelTool(mainEl, e.clientX, e.clientY, dx, dy, true), text };
  }

  async function copySelection(): Promise<boolean> {
    if (!pick) return false;
    try {
      await navigator.clipboard.writeText(pick.text);
      return true;
    } catch {
      return false;
    }
  }

  function addSelection() {
    const p = pick;
    pick = null;
    if (!p) return;
    window.getSelection()?.removeAllRanges();
    requestAttach({
      kind: 'doc',
      label: `${pathName(sel) || sel} · 变更片段`,
      rel: sel || undefined,
      // ⚠️ 不填 `lines`：diff 里的行号是「旧/新两侧」的行号，不是源文件连续行号。
      //    填了 `docSection` 会附上「行号是源文件里的行」，反而把模型带偏。
      at: '变更片段',
      text: p.text
    });
  }

  // 换文件 / 换口径 ⇒ 旧浮标作废，别让它指着上一份 diff。
  $effect(() => {
    sel;
    pick = null;
  });

  // 同 FilePanel：拖拽目录栏宽度时临时关 width transition（2026-10-21 用户：「拖动调宽一卡一卡」）
  let sideDragging = $state(false);
  function startSideDrag(e: PointerEvent) {
    const el = e.currentTarget as HTMLElement;
    const sx = e.clientX;
    const sw = sideW;
    el.setPointerCapture(e.pointerId);
    sideDragging = true;
    document.body.style.cursor = 'col-resize';
    document.body.classList.add('wb-noselect');
    const move = (ev: PointerEvent) => {
      sideW = Math.min(520, Math.max(160, sw + (sx - ev.clientX)));
    };
    const up = () => {
      sideDragging = false;
      document.body.style.cursor = '';
      document.body.classList.remove('wb-noselect');
      el.removeEventListener('pointermove', move);
      el.removeEventListener('pointerup', up);
      el.removeEventListener('pointercancel', up);
    };
    el.addEventListener('pointermove', move);
    el.addEventListener('pointerup', up);
    el.addEventListener('pointercancel', up);
  }
</script>

<!-- 选区落在正文里才弹浮标；挂在 window 上，鼠标拖出面板再松手也能正确收起。 -->
<svelte:window onmousedown={onPickDown} onmouseup={onPickUp} />

<div class="dp">
  <!-- 头部:汇总 + 操作按钮 -->
  <div class="dp-head">
    <div class="dp-sum">
      <!-- 宽度必须由这层 wrapper 定：Dropdown 的触发按钮是子组件，父组件 scoped 样式
           够不着它（宽度会跟着 100% 撑满整行，把后面的计数全挤掉）。 -->
      <span class="dp-scope">
        <Dropdown
          compact
          value={scope}
          options={scopeOptions}
          disabled={!activeConnection.name}
          onpick={pickScope}
        />
      </span>
      {#if !snapshotScope && repo?.is_repo && repo.branch}
        <span class="br" title={repo.upstream ? `上游 ${repo.upstream}` : '还没有上游分支'}>
          {repo.branch}
        </span>
        {#if repo.ahead > 0}<span class="none">↑{repo.ahead}</span>{/if}
        {#if repo.behind > 0}<span class="none">↓{repo.behind}</span>{/if}
      {/if}
      <!-- 没有文件时这里什么都不写：「干净」/「还不是仓库」由正文那块说，别同一句话说两遍 -->
      {#if files.length}
        <span class="n">{files.length} 个文件已更改</span>
        <span class="add">+{totals.add}</span>
        <span class="del">-{totals.del}</span>
      {/if}
      {#if !snapshotScope && repo?.note}<span class="none">{repo.note}</span>{/if}
    </div>
    <div class="dp-actions">
      {#if !snapshotScope && repo?.is_repo}
        {#if repo.counts.work > 0}
          <button
            class="act primary"
            onclick={(e) => openPop('commit', e)}
            title="提交工作区里的全部改动">提交</button
          >
        {/if}
        {#if repo.upstream && repo.ahead > 0}
          <button
            class="act"
            onclick={(e) => openPop('push', e)}
            title={`推送 ${repo.ahead} 个提交到 ${repo.upstream}`}>推送</button
          >
        {/if}
      {/if}
      <button
        class="ic"
        class:on={view === 'split'}
        onclick={toggleView}
        title={view === 'split' ? '切换到单栏' : '切换到双栏'}
        aria-label={view === 'split' ? '切换到单栏' : '切换到双栏'}
      >
        <Icon name="split-view" size={14} />
      </button>
      <button
        class="ic"
        class:on={drawerOpen}
        onclick={() => (drawerOpen = !drawerOpen)}
        title={drawerOpen ? '收起目录' : '展开目录'}
        aria-label={drawerOpen ? '收起目录' : '展开目录'}
      >
        <!-- 「目录」专用图标（三行递进缩进的大纲）：跟右栏整体收起（`panel-right`）区分开
             （2026-11-15 用户）。开合状态走按钮的 `.on` 高亮。 -->
        <Icon name="outline" size={14} />
      </button>
    </div>
  </div>

  <!-- 正文区 -->
  <div class="dp-main" bind:this={mainEl}>
    {#if err}
      <div class="dp-empty">{err}</div>
    {:else if pending}
      <div class="dp-empty"><Loading size="lg" /></div>
    {:else if !snapshotScope && repo?.problem}
      <!-- 读不出仓库状态（最常见：这台机器没装 git）。原样报，别猜成「还不是仓库」。 -->
      <div class="dp-empty">{repo.problem}</div>
    {:else if !snapshotScope && repo && !repo.is_repo}
      <div class="dp-empty dp-init">
        <span class="blank-ico"><Icon name="diff" size={22} /></span>
        <div class="dp-init-title">这个目录还不是 git 仓库</div>
        <button class="dp-init-btn" onclick={() => void initRepo()} disabled={initing}>
          {initing ? '初始化中…' : '初始化 git 仓库'}
        </button>
      </div>
    {:else if !bodyHtml}
      <div class="dp-empty dp-blank">
        <span class="blank-ico"><Icon name="diff" size={22} /></span>
        <span class="blank-tx">
          {scope === 'last'
            ? '这一轮没有改动文件'
            : scope === 'session'
              ? '这条会话还没有改动文件'
              : repo?.is_repo
                ? '没有变更'
                : '暂无改动'}
        </span>
      </div>
    {:else}
      <pre class="dp-pre pj-selectable">{@html bodyHtml}</pre>
    {/if}

    <!-- 侧栏分栏条：**一直渲染**（关着时宽度 0），跟抽屉一起伸缩 —— 展开/收起才有过渡。
         它是唯一「看得出能拖」的东西：中间一条 1px 竖线，hover 变主题色。 -->
    <div
      class="dp-split"
      class:on={drawerOpen}
      role="separator"
      aria-orientation="vertical"
      aria-label="调整目录栏宽度"
      onpointerdown={startSideDrag}
    ></div>
    <!-- 侧栏：宽度 0 ↔ sideW 做过渡；内层宽度钉住 sideW，收的时候是「被裁掉」不是「压扁」 -->
    <div class="dp-side" class:open={drawerOpen} class:dragging={sideDragging} style="width:{drawerOpen ? sideW : 0}px">
      <div class="dp-side-in" style="width:{sideW}px">
        <div class="dp-filter">
          <input autocapitalize="off" autocorrect="off" spellcheck="false" type="search" placeholder="筛选变更文件" aria-label="筛选变更文件" bind:value={q} />
        </div>
        <div class="dp-tree">
          {#if !rows.length}
            {#if pending}
              <div class="dt-empty"><Loading /></div>
            {:else}
              <Empty icon="diff" text={q.trim() ? '没有匹配的文件' : '还没有变更'} size="sm" />
            {/if}
          {:else}
            {#each rows as r (`${r.kind}:${r.path}`)}
              {#if r.kind === 'dir'}
                <button
                  class="dt-dir"
                  style="padding-left:{6 + r.depth * 12}px"
                  title={r.path}
                  onclick={() => toggleFold(r.path)}
                >
                  <span class="cv"><Icon name={r.folded ? 'chevron-right' : 'chevron-down'} size={12} /></span>
                  <span class="nm">{r.name}</span>
                </button>
              {:else}
                <button
                  class="dt-file"
                  class:on={sel === r.path}
                  style="padding-left:{6 + r.depth * 12}px"
                  title={r.path}
                  onclick={() => (sel = r.path)}
                >
                  <span class="st {r.file?.st ?? 'M'}">{r.file?.st ?? 'M'}</span>
                  <span class="nm">{r.name}</span>
                  <span class="num"
                    ><span class="add">+{r.file?.add ?? 0}</span> <span class="del">-{r.file?.del ?? 0}</span></span
                  >
                </button>
              {/if}
            {/each}
          {/if}
        </div>
      </div>
    </div>
    {#if pick}
      <!-- 和右栏文件预览同一枚浮标：复制 / 添加到对话。落点按拖动方向算，见 placeSelTool。 -->
      <SelToolbar x={pick.x} y={pick.y} copy={copySelection} add={addSelection} dismiss={() => (pick = null)} />
    {/if}
  </div>

  <!-- 提交 / 推送的确认浮层：挂到 body（`use:portal`），点外面或 Esc 关掉。
       ⚠️ 提交中 / 推送中不许关：请求已经发出去了，关掉只会让人以为没生效。 -->
  {#if pop}
    <div
      class="dp-bd"
      data-pj-popover
      use:portal
      role="presentation"
      onclick={closePop}
    ></div>
    <div
      class="dp-pop pj-in-pop"
      data-pj-popover
      use:portal
      style={popStyle}
      role="dialog"
      tabindex="-1"
      aria-label={pop === 'commit' ? '提交改动' : '推送提交'}
      onkeydown={(e) => e.key === 'Escape' && closePop()}
    >
      {#if pop === 'commit'}
        <div class="pp-title">提交 {repo?.counts.work ?? 0} 个文件的改动</div>
        <input autocapitalize="off" autocorrect="off" spellcheck="false"
          bind:this={msgEl}
          bind:value={msg}
          class="pp-input"
          placeholder="说明这次改了什么"
          maxlength="200"
          aria-label="提交说明"
          onkeydown={(e) => e.key === 'Enter' && void doCommit()}
        />
        <p class="pp-hint">会提交工作区的全部改动，不含 <code>.projecty</code></p>
      {:else}
        <div class="pp-title">推送 {repo?.ahead ?? 0} 个提交</div>
        <p class="pp-hint">推到 <code>{repo?.upstream}</code></p>
      {/if}
      {#if popErr}<p class="pp-err">{popErr}</p>{/if}
      <div class="pp-act">
        <button class="pp-btn" onclick={closePop} disabled={busy}>取消</button>
        {#if pop === 'commit'}
          <button
            class="pp-btn primary"
            onclick={() => void doCommit()}
            disabled={busy || !msg.trim()}>{busy ? '提交中…' : '提交'}</button
          >
        {:else}
          <button class="pp-btn primary" onclick={() => void doPush()} disabled={busy}>
            {busy ? '推送中…' : '推送'}
          </button>
        {/if}
      </div>
    </div>
  {/if}
</div>

<style>
  .dp {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
  }

  /* ── 头部 ── */
  .dp-head {
    flex: 0 0 auto;
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 3px 8px 3px 12px;
    /* 工具栏和下面的 diff 正文之间要有一条线（否则两段内容糊在一起） */
    border-bottom: 1px solid var(--color-border-weak);
  }
  .dp-sum {
    flex: 1 1 auto;
    min-width: 0;
    font-size: 11.5px;
    display: flex;
    gap: 6px;
    align-items: baseline;
    overflow: hidden;
    white-space: nowrap;
  }
  /* 触发按钮看起来要像工具栏里的一行字，而不是表单控件：透明、无描边，
     hover 才有底色（`.dd` 自己的描边样式要穿透子组件盖掉）。 */
  .dp-scope {
    flex: 0 0 88px;
    width: 88px;
    min-width: 0;
    display: flex;
  }
  .dp-scope :global(.dd) {
    padding: 0 6px;
    border-color: transparent;
    background: transparent;
    color: var(--color-text-secondary);
  }
  .dp-scope :global(.dd:hover) {
    background: var(--color-hover);
    color: var(--color-text);
  }
  /* 键盘焦点还是要有可见的框（`.dd` 自己的 focus 描边保留） */
  .dp-scope :global(.dd:focus-visible) {
    border-color: var(--color-primary);
    background: var(--color-hover);
    color: var(--color-text);
  }
  .dp-sum .n {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    color: var(--color-text);
    font-weight: 600;
  }
  .dp-sum .add {
    color: var(--color-success);
  }
  .dp-sum .del {
    color: var(--color-danger);
  }
  .dp-sum .none {
    color: var(--color-text-muted);
  }
  /* 分支名：一枚淡淡的胶囊，跟后面的文件计数分开，不然看着像同一串数字 */
  .dp-sum .br {
    flex: none;
    max-width: 140px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    padding: 0 5px;
    border-radius: 4px;
    background: var(--color-surface-raised);
    color: var(--color-text-secondary);
    font-size: 11px;
  }

  /* 纯图标按钮 */
  .dp-actions {
    display: flex;
    align-items: center;
    gap: 2px;
  }
  .ic {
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
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .ic:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .ic.on {
    color: var(--color-text);
    background: var(--color-surface-raised);
  }

  /* 提交 / 推送：工具栏里的小文字按钮（和右侧图标同高，不抢视觉） */
  .act {
    flex: none;
    height: 22px;
    padding: 0 8px;
    border: 1px solid var(--color-border-weak);
    border-radius: 5px;
    background: transparent;
    color: var(--color-text-secondary);
    font-size: 11.5px;
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .act:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .act.primary {
    border-color: transparent;
    background: var(--color-primary-soft);
    color: var(--color-primary);
  }
  .act.primary:hover {
    opacity: 0.85;
  }

  /* ── 提交 / 推送浮层 ── */
  .dp-bd {
    position: fixed;
    inset: 0;
    z-index: 1490;
  }
  .dp-pop {
    position: fixed;
    z-index: 1500;
    display: flex;
    flex-direction: column;
    gap: 8px;
    box-sizing: border-box;
    padding: 12px;
    border-radius: var(--radius-md);
    background: var(--color-surface-raised);
    box-shadow: var(--shadow-popover);
  }
  .pp-title {
    font-size: 12px;
    font-weight: 600;
    color: var(--color-text);
  }
  .pp-input {
    height: 30px;
    padding: 0 8px;
    border: 1px solid var(--color-border-weak);
    border-radius: 5px;
    background: var(--color-surface-sunken);
    color: var(--color-text);
    font-size: 12px;
    outline: none;
  }
  .pp-input:focus {
    border-color: var(--color-primary);
  }
  .pp-hint {
    margin: 0;
    font-size: 11px;
    color: var(--color-text-muted);
  }
  .pp-hint code {
    font-family: var(--font-mono);
    font-size: 10.5px;
  }
  .pp-err {
    margin: 0;
    font-size: 11.5px;
    line-height: 1.5;
    color: var(--color-danger);
  }
  .pp-act {
    display: flex;
    justify-content: flex-end;
    gap: 8px;
    margin-top: 2px;
  }
  .pp-btn {
    height: 28px;
    padding: 0 12px;
    border: 1px solid var(--color-border);
    border-radius: var(--radius-md);
    background: var(--color-surface);
    color: var(--color-text-secondary);
    font-size: 12px;
    cursor: pointer;
  }
  .pp-btn:hover:not(:disabled) {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .pp-btn.primary {
    border-color: transparent;
    background: var(--color-primary);
    color: var(--color-on-primary);
  }
  .pp-btn.primary:hover:not(:disabled) {
    background: var(--color-primary);
    color: var(--color-on-primary);
    opacity: 0.9;
  }
  .pp-btn:disabled {
    opacity: 0.55;
    cursor: default;
  }

  /* ── 正文区 ── */
  .dp-main {
    position: relative;
    flex: 1;
    display: flex;
    min-height: 0;
    overflow: hidden;
  }

  .dp-pre {
    flex: 1 1 auto;
    min-width: 0;
    margin: 0;
    padding: 2px 0 24px;
    overflow: auto;
    font-family: var(--font-mono);
    font-size: 11.5px;
    line-height: 1.55;
    color: var(--color-text-secondary);
  }

  .dp-empty {
    flex: 1;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 24px;
    font-size: 12px;
    color: var(--color-text-muted);
    text-align: center;
  }
  /* 空状态：一枚「变更」图形 + 一句话 —— 光秃秃一行字看着像没加载出来 */
  .dp-blank {
    flex-direction: column;
    gap: 12px;
  }
  .blank-ico {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 44px;
    height: 44px;
    border: 1px solid var(--color-border-weak);
    border-radius: 12px;
    background: var(--color-surface-sunken);
    color: var(--color-text-muted);
    opacity: 0.9;
  }
  .blank-tx {
    font-size: 12px;
    color: var(--color-text-muted);
  }

  /* 非 git 目录：一句说明 + 一个按钮，别在控件旁堆解释 */
  .dp-init {
    flex-direction: column;
    gap: 10px;
  }
  .dp-init-title {
    color: var(--color-text-secondary);
  }
  .dp-init-btn {
    height: 28px;
    padding: 0 12px;
    border: 1px solid var(--color-border);
    border-radius: var(--radius-md);
    background: var(--color-surface);
    color: var(--color-text-secondary);
    font-size: 12px;
    cursor: pointer;
  }
  .dp-init-btn:hover:not(:disabled) {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .dp-init-btn:disabled {
    opacity: 0.55;
    cursor: default;
  }

  /* ── 侧栏 ── */
  /* 分栏条：看得见、摸得着的一条竖线。
     - `width: 7px` 是**抓取区**，中间的线由 `::after` 画（1px，正好在侧栏左边缘）；
     - 关着时宽度 0（不占位、不吃点击），跟着抽屉一起伸缩；
     - ⚠️ `no-drag`：mac 桌面窗口（无系统标题栏）整个 webview 会被系统当窗口拖拽区，
       不显式标 `no-drag` 的话，按住这条会先被系统当成「拖整个窗口」抢走，我们的
       pointerdown 拦不到（2026-10-20 用户报「拖它把整个应用拖走了」）。标了之后
       系统不碰它，分栏宽度调整（pointer capture）才能生效。 */
  .dp-split {
    flex: 0 0 auto;
    width: 0;
    position: relative;
    z-index: 2;
    cursor: col-resize;
    transition: width var(--motion-base) var(--ease-in-out);
    -webkit-app-region: no-drag;
    app-region: no-drag;
  }
  .dp-split.on {
    width: 7px;
  }
  .dp-split::after {
    content: '';
    position: absolute;
    top: 0;
    bottom: 0;
    left: 3px;
    width: 1px;
    /* 跟文件工具栏下边框一条口径（`--color-border-weak`）：分界线不是「可拖把手」，
       太醒目会像一条轨道（用户 2026-10-20） */
    background: var(--color-border-weak);
    transition: background var(--transition-fast), width var(--transition-fast);
  }
  .dp-split:hover::after {
    left: 2px;
    width: 2px;
    background: var(--color-primary);
  }

  .dp-side {
    flex: 0 0 auto;
    display: flex;
    flex-direction: column;
    min-height: 0;
    overflow: hidden;
    /* 目录栏比内容区沉一档,别跟右侧 diff 内容共用底色靠分割线硬分(2026-10-21) */
    background: var(--color-surface-aside);
    /* 展开/收起有过渡（以前是 `{#if}` 直接挂载/卸载，一下跳出来） */
    transition: width var(--motion-base) var(--ease-in-out);
  }
  /* 拖拽中关过渡：宽度跟着鼠标走，不被 200ms 过渡拖成一顿一顿 */
  .dp-side.dragging {
    transition: none;
  }
  /* 内层钉住真实宽度：收的时候内容被裁掉，不会一路压扁变形 */
  .dp-side-in {
    display: flex;
    flex-direction: column;
    min-height: 0;
    height: 100%;
    flex: 0 0 auto;
  }

  .dp-filter {
    flex: 0 0 auto;
    padding: 6px;
  }
  .dp-filter input {
    width: 100%;
    box-sizing: border-box;
    height: 26px;
    padding: 0 8px;
    border: 1px solid var(--color-border-weak);
    border-radius: 5px;
    background: var(--color-surface);
    color: var(--color-text);
    font-size: 11.5px;
    outline: none;
    transition: border-color var(--transition-fast);
  }
  .dp-filter input:focus {
    border-color: var(--color-border-strong);
  }
  .dp-filter input::placeholder {
    color: var(--color-text-muted);
    opacity: 0.8;
  }

  .dp-tree {
    flex: 1;
    overflow: auto;
    padding: 2px 6px 12px;
    font-size: 11.5px;
  }

  .dt-empty {
    padding: 8px;
    font-size: 11px;
    color: var(--color-text-muted);
  }

  .dt-dir,
  .dt-file {
    display: flex;
    align-items: center;
    gap: 2px;
    width: 100%;
    padding: 2px 6px;
    border: none;
    border-radius: 4px;
    background: transparent;
    font-size: 11.5px;
    text-align: left;
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .dt-dir {
    color: var(--color-text-muted);
    gap: 2px;
  }
  .dt-dir:hover {
    background: var(--color-hover);
    color: var(--color-text-secondary);
  }
  .dt-file {
    color: var(--color-text-secondary);
    gap: 6px;
  }
  .dt-file:hover {
    background: var(--color-hover);
  }
  /* 目录栏底色换成 aside(沉)了,选中项用 hover 同系的亮一档浮起,跟整条 aside 拉开 */
  .dt-file.on {
    background: var(--color-hover);
    color: var(--color-text);
  }

  .dt-file .st {
    flex: 0 0 auto;
    font-family: var(--font-mono);
    font-size: 9.5px;
    font-weight: 700;
    width: 9px;
  }
  .dt-file .st.A {
    color: var(--color-success);
  }
  .dt-file .st.M {
    color: var(--color-primary);
  }
  .dt-file .st.D {
    color: var(--color-danger);
  }

  .dt-file .nm,
  .dt-dir .nm {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .dt-file .num {
    flex: 0 0 auto;
    font-family: var(--font-mono);
    font-size: 10px;
    display: flex;
    gap: 4px;
  }
  .dt-file .num .add {
    color: var(--color-success);
  }
  .dt-file .num .del {
    color: var(--color-danger);
  }

  /* ── diff 行上色素(注入内容,必须用 :global) ── */
  .dp-pre :global(.dl) {
    display: block;
    padding: 0;
    white-space: pre;
  }
  .dp-pre :global(.dl-ln) {
    display: inline-block;
    width: 38px;
    min-width: 38px;
    padding-right: 8px;
    text-align: right;
    color: var(--color-text-muted);
    opacity: 0.55;
    user-select: none;
  }
  .dp-pre :global(.dl-tx) {
    display: inline;
    white-space: pre;
  }
  .dp-pre :global(.d-add) {
    background: rgba(91, 185, 139, 0.14);
  }
  .dp-pre :global(.d-del) {
    background: rgba(235, 87, 87, 0.13);
  }
  .dp-pre :global(.d-hunk) {
    background: var(--color-surface-sunken);
    color: var(--color-primary);
  }
  /* hunk 行在 unified 模式下不需要行号,让 .dl-tx 顶到头 */
  .dp-pre :global(.d-hunk .dl-ln) {
    width: 0;
    min-width: 0;
    padding: 0;
  }

  /* 双栏 */
  .dp-pre :global(.dl2) {
    display: grid;
    grid-template-columns: 38px minmax(0, 1fr) 38px minmax(0, 1fr);
  }
  .dp-pre :global(.dl2 .dl-ln) {
    width: auto;
    min-width: 0;
  }
  .dp-pre :global(.dl2 .dl-tx) {
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .dp-pre :global(.dl2 .d-empty) {
    background: var(--color-surface-sunken);
  }
</style>