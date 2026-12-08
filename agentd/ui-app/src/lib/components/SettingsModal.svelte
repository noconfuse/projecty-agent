<script lang="ts">
  // 系统设置（整屏模态）。口径照旧 `page.html` 的 `#settings_modal`：
  //   服务器 / 模型 / 联网 / 记忆 / MCP 插件 / 版本与日志 六节。
  //   （群机器人已搬走 —— 2026-10-21 起它是一级导航「机器人」页：机器人是运营实体，
  //    有在线状态和执行记录要审计，不是低频全局配置。）
  //
  // ⚠️ 保存走 `PUT /api/config`（**整份**替换）⇒ 编辑的是 `cfg.data` 的一份深拷贝，
  //    只有点「保存」才落地；失败时后端是整份拒（400），界面要把它的话原样显示出来。
  // ⚠️ `assistant` 是**全局一份**（不属于任何连接）—— 所以放设置里，不放连接卡片里。
  import { onMount, untrack } from 'svelte';
  import { cfg, activeConnection } from '$lib/stores/app.svelte';
  import { settingsModal, closeSettings } from '$lib/stores/settings.svelte';
  import { api, type Config, type McpStatus, type VersionResp, type AssistantProviders } from '$lib/api/client';
  import { pushError } from '$lib/stores/errors.svelte';
  import { askConfirm } from '$lib/dialog.svelte';
  import Icon from '$lib/components/Icon.svelte';
  import Empty from '$lib/components/Empty.svelte';
  import ProviderKeyForm from '$lib/components/ProviderKeyForm.svelte';
  import Dropdown from '$lib/components/Dropdown.svelte';
  import Segmented from '$lib/components/Segmented.svelte';
  import PasswordInput from '$lib/components/PasswordInput.svelte';
  import Switch from '$lib/components/Switch.svelte';
  import type { FetchSettings } from '$lib/api/client';
  import { applySearchMapping, DEFAULT_SEARCH_MAPPING, formatSearchMapping, parseSearchMapping } from '$lib/search-mapping';
  import { applyProvider, type ProviderFormValue } from '$lib/provider-config';

  // ── 编辑中的配置副本 ──
  let draft = $state<Config | null>(null);

  function clone<T>(v: T): T {
    return JSON.parse(JSON.stringify(v)) as T;
  }

  /**
   * 联网这节的**字符串不变量**：`search.api_key` / `search.auth_value` / `fetch.reader_key`
   * 一律是字符串，不是 `undefined`。
   *
   * 为什么必须：① 密码框用 `bind:value` 绑它们，`undefined` 会在 JSON 里直接丢掉这个键，
   * 下次读回来又是 `undefined`，来回几次状态就不一致（2026-10-28 用户「来回切下拉菜单就崩」
   * 的真因就是 `setSearchKind` 从「免费模式」切回来时新建的对象没带这两个字段）；
   * ② 落盘的配置要干净 —— 后端 PUT 的是一份完整 TOML，别让它出现缺键。
   *
   * ⚠️ 凡是**新建 / 替换** `web.search`、`web.fetch` 的地方都必须过一遍这里。
   */
  function normalizeWeb(d: Config) {
    // 老配置里没有 `[assistant.web]` —— 补一份跟后端一致的默认：
    // 读网页与搜索默认开；没有自己的搜索服务 = 免费模式。
    d.assistant.web ??= { search_enabled: true, search: null, fetch: { enabled: true } };
    d.assistant.web.search_enabled ??= true;
    d.assistant.web.fetch ??= { enabled: true };
    d.assistant.web.fetch.reader_key ??= '';
    const sw = d.assistant.web.search;
    if (sw) {
      sw.api_key ??= '';
      sw.auth_value ??= '';
    }
  }

  /// 老配置里没有 `[assistant.memory]`：会话记忆与连接记忆都默认开。
  /// 开关只决定「用不用」，已有文件不删除。
  function normalizeMemory(d: Config) {
    d.assistant.memory ??= { session_enabled: true, connection_enabled: true };
    d.assistant.memory.session_enabled ??= true;
    d.assistant.memory.connection_enabled ??= true;
  }

  /// 老配置里没有生成类全局段（`[assistant.image_gen]` / `[assistant.video_gen]`）：
  /// 补默认，`enabled` 缺 = 开。这些段在「技能·工具」页编辑，这里只保证形状齐，
  /// 别的分区读 `draft.assistant` 时不撞上缺键。
  function normalizeGenerative(d: Config) {
    for (const seg of [d.assistant.image_gen ??= {}, d.assistant.video_gen ??= {}]) {
      seg.enabled ??= true;
      seg.api_key ??= '';
      seg.host ??= '';
      seg.models ??= [];
      seg.verified_models ??= [];
    }
  }

  // 打开时重新拷一份（外头改过配置 / 上次没保存都不影响）
  let lastOpen = false;
  $effect(() => {
    if (settingsModal.open && !lastOpen && cfg.data) {
      draft = clone(cfg.data);
      normalizeWeb(draft);
      normalizeMemory(draft);
      normalizeGenerative(draft);
      void refreshCaps();
    }
    lastOpen = settingsModal.open;
  });

  // ── 模型能力提示（选模型的那一刻就说清它能不能读图片）──
  let capsText = $state('');
  let capsBusy = false;
  async function refreshCaps() {
    if (capsBusy) return;
    capsBusy = true;
    try {
      const m = await api.assistantModel();
      if (!m.model) capsText = '';
      else capsText = `${m.model}：${m.can_read_images ? '能读图片' : '不能读图片'}`;
    } catch {
      capsText = '';
    } finally {
      capsBusy = false;
    }
  }

  // 反馈消息：MCP / 版本两处同一个口径 —— 只有失败才红（见模板 `class:warn`）。
  // 以前 MCP 那处所有消息都红（成功「已安装…」也红），版本那处一律灰，同为「下载失败」却两样。
  const sayMcp = (text: string, failed = false) => {
    mcpMsg = text;
    mcpMsgFailed = failed;
  };
  const sayVer = (text: string, failed = false) => {
    verMsg = text;
    verMsgFailed = failed;
  };

  // ── MCP 插件 ──
  let mcp = $state<McpStatus | null>(null);
  let mcpBusy = $state(false);
  let mcpMsg = $state('');
  let mcpMsgFailed = $state(false);

  async function checkMcp() {
    if (mcpBusy) return;
    mcpBusy = true;
    sayMcp('');
    try {
      mcp = await api.mcpStatus();
    } catch (e) {
      sayMcp(e instanceof Error ? e.message : String(e), true);
    } finally {
      mcpBusy = false;
    }
  }

  async function installMcp() {
    const url = (draft?.api_url ?? '').trim();
    if (!url) {
      sayMcp('先填服务器地址。', true);
      return;
    }
    if (mcpBusy) return;
    mcpBusy = true;
    sayMcp('');
    try {
      const r = await api.mcpInstall(url);
      sayMcp(r.message, !r.ok);
      // ⚠️ 不能在这里调 checkMcp()：它会因为 mcpBusy 还在 true 直接返回。
      if (r.ok) mcp = await api.mcpStatus();
    } catch (e) {
      sayMcp(e instanceof Error ? e.message : String(e), true);
    } finally {
      mcpBusy = false;
    }
  }

  // ── 版本 ──
  let ver = $state<VersionResp | null>(null);
  let verBusy = $state(false);
  let verMsg = $state('');
  let verMsgFailed = $state(false);

  async function checkVersion() {
    if (verBusy) return;
    verBusy = true;
    sayVer('');
    try {
      ver = await api.version();
    } catch (e) {
      sayVer(e instanceof Error ? e.message : String(e), true);
    } finally {
      verBusy = false;
    }
  }

  async function selfUpdate() {
    if (verBusy) return;
    verBusy = true;
    sayVer('更新中…');
    try {
      const r = await api.selfUpdate();
      sayVer(r.message, !r.ok);
    } catch (e) {
      sayVer(e instanceof Error ? e.message : String(e), true);
    } finally {
      verBusy = false;
    }
  }

  // ── 日志 ──
  let logText = $state('');
  let logMeta = $state('');
  let logBusy = $state(false);

  async function viewLogs() {
    if (logBusy) return;
    logBusy = true;
    try {
      const r = await api.logs();
      // 不在界面直接铺本地绝对路径（2026-11-25 用户）：日志位置用一个按钮去「打开日志目录」。
      logMeta = r.exists ? (r.truncated ? '日志较长，只显示尾部' : '') : '还没写过日志';
      logText = r.text || '（空）';
    } catch (e) {
      logMeta = e instanceof Error ? e.message : String(e);
      logText = '';
    } finally {
      logBusy = false;
    }
  }

  async function openLogDir() {
    try {
      await api.logsOpen();
    } catch {
      /* 打不开就算了，日志正文还能看 */
    }
  }

  // ── 记忆：两个开关 + 打开目录 ──
  // 正文不在界面里铺开：文件可能很长，用户要看就用系统默认程序打开所在目录。
  // ⚠️ 不绑「左栏当前会话」—— 设置是配置界面，这里没有「当前会话」这回事。
  let memoryBusy = $state(false);

  function setMemoryEnabled(scope: 'session' | 'connection', on: boolean) {
    if (!draft) return;
    normalizeMemory(draft);
    const key = scope === 'session' ? 'session_enabled' : 'connection_enabled';
    draft.assistant.memory![key] = on;
    void persistDraft();
  }

  /// 打开记忆目录：会话记忆 → `memory/<连接>/sessions/`，连接记忆 → `memory/<连接>/`。
  async function openMemory(scope: 'session' | 'connection') {
    if (memoryBusy) return;
    if (!connName) return;
    memoryBusy = true;
    try {
      await api.openMemory(scope, connName);
    } catch (e) {
      pushError('ui', `打开记忆失败：${e instanceof Error ? e.message : String(e)}`);
    } finally {
      memoryBusy = false;
    }
  }

  // ── 内置助手 · 按 provider 记 key（用户 2026-10-20：「需要支持配置多个 apikey」）──
  // 「添加 provider」表单的开合 + 正在编辑的 provider（编辑 = 把表单填成那家现在的值）。
  let addingProvider = $state(false);
  let editingProvider = $state<string | null>(null);
  /// provider 注册表（`/api/assistant/providers`）：显示 label 用。
  let providerSpecs = $state<NonNullable<AssistantProviders['providers']>>([]);
  /// 已配的 provider id 列表（按字典序，跟后端回落「第一套已配」的顺序一致）。
  const configuredProviders = $derived(
    Object.keys(draft?.assistant.keys ?? {})
      .filter((id) => (draft?.assistant.keys?.[id]?.api_key ?? '').trim() !== '')
      .sort()
  );

  function providerLabel(id: string): string {
    // 自定义端点（`openai-compat:<名字>` / `anthropic-compat:<名字>` / 旧的 `custom:<名字>`）：
    // 显示成「族 label · 名字」，比 raw id 好看。
    const m = /^(openai-compat|anthropic-compat|custom):(.*)$/.exec(id);
    if (m) {
      const family = m[1] === 'custom' ? 'openai-compat' : m[1];
      const familyLabel = providerSpecs.find((p) => p.id === family)?.label ?? family;
      return `${familyLabel} · ${m[2]}`;
    }
    return providerSpecs.find((p) => p.id === id)?.label ?? id;
  }

  /** 各节改了自动保存：把 draft 整份 PUT 落盘，本地缓存同步。 */
  async function persistDraft() {
    if (!draft) return;
    const body = clone(draft);
    try {
      await api.putConfig(body);
      cfg.data = body;
    } catch {
      // 落盘失败不弹窗 —— 下次打开设置时会重新拉
    }
  }

  // ── 联网 ──
  // 选项集都是 2–4 个的小集合 ⇒ 用分段 tab（`Segmented`），别用下拉（2026-11-15 用户）。
  // label 给 tab 显示，长解释放 title；value 串是落盘的口径，别动。
  const SEARCH_KINDS = [
    { value: '', label: '免费', title: '免费模式，无需 API Key' },
    { value: 'tavily', label: 'Tavily' },
    { value: 'bocha', label: '博查' },
    { value: 'custom', label: '自定义' }
  ];
  const METHODS = [
    { value: 'get', label: 'GET' },
    { value: 'post', label: 'POST' }
  ];
  const READER_MODES = [
    { value: 'direct', label: '直连' },
    { value: 'jina', label: 'Jina', title: 'Jina Reader' },
    { value: 'custom', label: '自定义' }
  ];
  /** 选「Jina Reader」时就写这个地址。 */
  const JINA_READER = 'https://r.jina.ai';

  /**
   * 当前生效的读取方式 —— **读 `mode`，不从地址反推**。
   *
   * ⚠️ 反推的坑（2026-10-28 用户报）：选「自定义」时地址允许先空着，
   * 反推会把空地址判成「直连」，用户删到最后一个字符时下拉自己跳回去。
   * `mode` 缺失 = 老配置，这时才按地址猜。
   */
  function readerModeOf(f: FetchSettings): string {
    const m = (f.mode ?? '').trim();
    if (m === 'direct' || m === 'jina' || m === 'custom') return m;
    return (f.reader_url ?? '').trim() ? 'custom' : 'direct';
  }

  /** 切读取方式：只记方式，**不动地址** —— 切来切去不能把用户填的地址弄丢。 */
  function setReaderMode(mode: string) {
    if (!draft) return;
    normalizeWeb(draft);
    draft.assistant.web!.fetch.mode = mode;
    void persistDraft();
  }

  /** 字段映射集中编辑；无效 JSON 只留在编辑器里，绝不写进搜索配置。 */
  let showMore = $state(false);
  let mappingDraft = $state('');
  let mappingError = $state('');
  let mappingBusy = $state(false);
  let mappingSavedFor: object | null = null;

  $effect(() => {
    const search = draft?.assistant.web?.search;
    if (search?.kind !== 'custom') return;
    if (mappingSavedFor !== search) {
      mappingSavedFor = search;
      mappingDraft = formatSearchMapping(search);
      mappingError = '';
    }
  });

  async function saveMapping(reset = false) {
    const search = draft?.assistant.web?.search;
    if (!search || search.kind !== 'custom' || mappingBusy) return;
    const parsed = reset
      ? { ok: true as const, value: { ...DEFAULT_SEARCH_MAPPING } }
      : parseSearchMapping(mappingDraft);
    if (!parsed.ok) {
      mappingError = parsed.error;
      return;
    }
    mappingBusy = true;
    try {
      applySearchMapping(search, parsed.value);
      mappingDraft = JSON.stringify(parsed.value, null, 2);
      mappingError = '';
      await persistDraft();
      mappingSavedFor = search;
    } finally {
      mappingBusy = false;
    }
  }

  /** 空后端 = 免费模式；是否停用搜索由 `search_enabled` 单独决定。 */
  function setSearchKind(kind: string) {
    if (!draft) return;
    normalizeWeb(draft);
    if (!kind) {
      draft.assistant.web!.search = null;
    } else {
      // 换后端时**原样保留**已填的字段（地址 / 请求方式 / 字段名都在）——
      // 多数人只是改个 key，清空重填更烦。
      const prev = draft.assistant.web!.search ?? {};
      draft.assistant.web!.search = { ...prev, kind };
      // ⚠️ 必须补：从「免费模式」切回来时 `prev` 是空对象，`api_key` / `auth_value`
      //    会是 undefined ⇒ 密码框 bind 到 undefined ⇒ `props_invalid_value` 崩溃。
      normalizeWeb(draft);
    }
    void persistDraft();
  }

  function setSearchEnabled(on: boolean) {
    if (!draft) return;
    normalizeWeb(draft);
    draft.assistant.web!.search_enabled = on;
    void persistDraft();
  }

  /** `web_fetch` 总开关 —— 关掉后端就不注册这个工具了（内网环境 / 不想让它出网）。 */
  function setFetchEnabled(on: boolean) {
    if (!draft) return;
    normalizeWeb(draft);
    draft.assistant.web!.fetch.enabled = on;
    void persistDraft();
  }

  function upsertProvider(v: ProviderFormValue) {
    if (!draft) return;
    applyProvider(draft, v);
    addingProvider = false;
    editingProvider = null;
    void persistDraft();
    void refreshCaps();
  }

  async function removeProvider(id: string) {
    if (!draft) return;
    // 删掉的不只是一把 key：勾选的模型、实测结果、窗口配置都跟着走，正在用它的会话会
    // 落到别家 —— 不可撤销，所以先问一次。
    const ok = await askConfirm(
      '删除提供方',
      `「${providerLabel(id)}」的 key 和勾选的模型会被删除，正在用它的会话回落到其他提供方。`,
      { ok: '删除', danger: true }
    );
    if (!ok) return;
    if (!draft) return; // 等确认的这几秒里弹窗被关掉 ⇒ 草稿已经没了
    const next = { ...(draft.assistant.keys ?? {}) };
    delete next[id];
    draft.assistant.keys = next;
    // 删的是激活的那家 ⇒ 清空激活位，回落到「第一套已配」。
    if (draft.assistant.active_provider === id) draft.assistant.active_provider = null;
    void persistDraft();
    void refreshCaps();
  }

  // ── 「测试」按钮：批量实测这家勾选的模型哪些真能用 ──
  // 用户 2026-10-20：「大模型配置条目上可以增加测试按钮，批量测试选中的所有模型
  // 是否可用，可以的话打勾，同时对话界面的模型选择才可以选，不然不要出现」。
  // 后端把 available 写进 verified_models 落盘；这里把结果回显到行上。
  let testingProvider = $state<string | null>(null);
  /// 每家最近一次测试的结果（行上展示 ✓/✗ + 原因）。key = provider id。
  let testResults = $state<Record<string, { available: string[]; unavailable: Record<string, string> }>>({});

  async function testProvider(id: string) {
    if (!draft || testingProvider) return;
    const k = draft.assistant.keys?.[id];
    if (!k || !(k.models ?? []).length) return;
    testingProvider = id;
    try {
      // 传**表单值**（draft 里的 api_key/host/models）：设置弹窗改了 key 没保存也能测。
      // 后端只把 verified_models 落盘；persisted=false ⇒ available 塞进 draft 跟着「保存」走。
      // ⚠️ 生图模型不在这条里测 —— 全局段（`[assistant.image_gen]`）在「生图」区块测。
      const r = await api.assistantTestModels(id, k.api_key, k.host ?? '', k.models ?? []);
      testResults = { ...testResults, [id]: { available: r.available, unavailable: r.unavailable } };
      // draft 跟着实测结果走（行上打勾、active_model 换能用的第一个）。
      if (draft.assistant.keys?.[id]) {
        draft.assistant.keys[id].verified_models = r.available;
        if (draft.assistant.active_provider === id) {
          draft.assistant.active_model = r.available[0] ?? null;
        }
      }
      // 后端已落盘（provider 在落盘配置里）⇒ 本地缓存也跟着落地值走，别显示一个没存进去的状态。
      if (r.persisted && cfg.data?.assistant.keys?.[id]) {
        cfg.data.assistant.keys[id].verified_models = r.available;
      }
      void refreshCaps();
    } catch (e) {
      testResults = {
        ...testResults,
        [id]: { available: [], unavailable: { __error__: e instanceof Error ? e.message : String(e) } }
      };
    } finally {
      testingProvider = null;
    }
  }

  async function loadProviderSpecs() {
    try {      const r = await api.assistantProviders();
      providerSpecs = r.ok ? (r.providers ?? []) : [];
    } catch {
      providerSpecs = [];
    }
  }

  // 打开时把该拉的都拉上
  // ⚠️ `untrack` 包住调用：effect 重跑只跟着 `settingsModal.open` 走，
  //    别让 `mcp` / `ver` 这些响应式写入反过来再触发一次（会把 busy 卡在 true）。
  let lastFetchOpen = false;
  $effect(() => {
    const nowOpen = settingsModal.open;
    if (nowOpen && !lastFetchOpen) {
      untrack(() => {
        void refreshCaps();
        void checkMcp();
        void checkVersion();
        void loadProviderSpecs();
      });
    }
    lastFetchOpen = nowOpen;
  });

  // 定位到指定那一节（「模型管理…」直达模型）
  // 左侧菜单选中哪节，右侧就显示哪节 —— 不用滚动。
  let activeSec = $derived(settingsModal.section || 'model');

  const sections: [string, string][] = [
    ['server', '服务器'],
    ['model', '模型'],
    ['web', '联网'],
    ['notice', '通知'],
    ['memory', '记忆'],
    ['system', '系统']
  ];

  // Esc 关
  function onKey(e: KeyboardEvent) {
    if (e.key === 'Escape') closeSettings();
  }
  onMount(() => {
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  });

  const connName = $derived(activeConnection.name ?? '');
</script>

{#if settingsModal.open}
  <div
    class="mask pj-in-fade"
    role="presentation"
    onclick={(e) => {
      if (e.target === e.currentTarget) closeSettings();
    }}
  >
    <div class="card pj-in-modal" role="dialog" aria-modal="true" aria-label="设置">
      <div class="head">
        <strong>设置</strong>
        <span class="spacer"></span>
        <button class="x" onclick={closeSettings} title="关闭" aria-label="关闭">
          <Icon name="close" size={15} />
        </button>
      </div>

      <div class="body">
        <!-- ── 左侧菜单 ── -->
        <nav class="side">
          {#each sections as [id, label] (id)}
            <button
              class="side-item"
              class:on={activeSec === id}
              type="button"
              onclick={() => (settingsModal.section = id)}
            >
              {label}
            </button>
          {/each}
        </nav>

        <!-- ── 右侧内容 ── -->
        <div class="main">
        <!-- ── 服务器 ── -->
        {#if activeSec === 'server'}
        <section data-sec="server">
          {#if draft}
            <label class="fld">
              <span>网站地址</span>
              <input
                bind:value={draft.api_url}
                placeholder="https://projecty.example.com"
                spellcheck="false"
                autocapitalize="off"
                autocorrect="off"
                onblur={() => persistDraft()}
              />
            </label>
            <label class="switch-row" title="开 = 沿用系统代理，如 ClashX / Surge；关 = 不走任何代理">
              <span>走系统代理</span>
              <input type="checkbox" bind:checked={draft.use_system_proxy} class="sw" onchange={() => persistDraft()} />
            </label>
          {/if}
        </section>
        {/if}

        <!-- ── 内置助手 · 模型 ── -->
        {#if activeSec === 'model'}
        <section data-sec="model">
          {#if draft}
            <!-- 已配的 provider 列表：label + key 脱敏 + host + 编辑/删除。 -->
            {#if configuredProviders.length}
              <div class="prov-list">
                {#each configuredProviders as id (id)}
                  {@const k = draft.assistant.keys?.[id]}
                  {@const verified = k?.verified_models ?? []}
                  {@const picked = k?.models ?? []}
                  {@const tr = testResults[id]}
                  <div class="prov-block">
                    <div class="prov-row" class:on={id === draft.assistant.active_provider}>
                      <div class="prov-info">
                        <span class="prov-label">{providerLabel(id)}</span>
                        {#if id === draft.assistant.active_provider}
                          <!-- 「默认」：新会话从这套起步（2026-11-16 档位绑会话 ——
                               不再有「全局当前」，每个会话用自己的模型配置）。 -->
                          <span class="prov-active">默认</span>
                        {/if}
                      </div>
                      <div class="prov-ops">
                        <!-- 测试：批量实测勾选的模型哪些真能用；后端把能用的写进 verified_models 落盘 -->
                        <button
                          class="prov-op"
                          type="button"
                          onclick={() => testProvider(id)}
                          disabled={testingProvider !== null || !picked.length}
                          title={picked.length ? `实测勾选的 ${picked.length} 个模型哪些真能用` : '先在「编辑」里选模型'}
                        >
                          {#if testingProvider === id}
                            <span class="prov-op-spin">…</span>
                          {:else}
                            <Icon name="test" size={13} />
                          {/if}
                        </button>
                        <button
                          class="prov-op"
                          type="button"
                          onclick={() => {
                            editingProvider = id;
                            addingProvider = false;
                          }}
                          title="改 key / 端点 / 选模型"
                        >
                          <Icon name="edit" size={13} />
                        </button>
                        <button class="prov-op danger" type="button" onclick={() => void removeProvider(id)} title="删掉这把 key">
                          <Icon name="delete" size={13} />
                        </button>
                      </div>
                    </div>
                    <!-- 模型名单：勾选了哪些 + 实测能用的打勾（对话界面只出 verified 这份） -->
                    {#if picked.length}
                      <div class="prov-models">
                        {#each picked as m (m)}
                          {@const ok = verified.includes(m)}
                          {@const bad = tr?.unavailable?.[m]}
                          <span
                            class="prov-m"
                            class:ok
                            class:bad={!!bad}
                            title={bad ? `实测不可用：${bad}` : ok ? '实测能用，对话界面可选' : '还没测过（点「测试」）'}
                          >
                            {#if ok}<Icon name="check" size={10} />{/if}
                            {m}
                          </span>
                        {/each}
                      </div>
                    {:else}
                      <Empty icon="settings" text="还没选模型" note="点「编辑」选" size="sm" />
                    {/if}
                    {#if tr?.unavailable?.__error__}
                      <p class="prov-none warn">测试失败：{tr.unavailable.__error__}</p>
                    {/if}
                  </div>
                {/each}
              </div>
            {:else if !addingProvider && !editingProvider}
              <Empty icon="think" text="还没配模型提供方" size="sm" />
            {/if}

            <!-- 添加 / 编辑表单（编辑 = 把表单填成那家现在的值） -->
            {#if addingProvider || editingProvider}
              <ProviderKeyForm
                provider={editingProvider ?? undefined}
                onDone={upsertProvider}
                onCancel={() => {
                  addingProvider = false;
                  editingProvider = null;
                }}
              />
            {:else}
              <button class="dlg-btn" type="button" onclick={() => (addingProvider = true)}>
                <Icon name="plus" size={11} />
                <span>添加提供方</span>
              </button>
            {/if}

          {/if}
        </section>
        {/if}

        <!-- ── 联网 ── -->
        {#if activeSec === 'web'}
        <section data-sec="web">
          {#if draft}
            {@const web = draft.assistant.web!}
            {@const search = web.search}

            <section class="sub-group" aria-labelledby="web-search-title">
              <div class="sub-group-head">
                <h6 id="web-search-title">联网搜索</h6>
                <Switch
                  checked={web.search_enabled ?? true}
                  title="允许联网搜索"
                  onchange={setSearchEnabled}
                />
              </div>

              {#if web.search_enabled ?? true}
                <div class="web-fields">
                  <div class="fld web-field">
                    <span id="web-search-provider">搜索服务</span>
                    <Segmented
                      value={search?.kind ?? ''}
                      options={SEARCH_KINDS}
                      onchange={(v) => setSearchKind(v)}
                      label="搜索服务"
                    />
                  </div>

                  {#if search}
                    {#if search.kind === 'custom'}
                      <div class="fld web-field web-full">
                        <span id="web-search-url">服务地址</span>
                        <input
                          aria-labelledby="web-search-url"
                          value={search.base_url ?? ''}
                          placeholder="https://search.internal/api"
                          spellcheck="false"
                          autocapitalize="off"
                          oninput={(e) => (search.base_url = e.currentTarget.value)}
                          onblur={() => persistDraft()}
                        />
                      </div>
                      <div class="fld web-field">
                        <span>请求方式</span>
                        <Segmented
                          value={search.method ?? 'get'}
                          options={METHODS}
                          onchange={(v) => {
                            search.method = v;
                            void persistDraft();
                          }}
                          label="请求方式"
                        />
                      </div>
                      <div class="fld web-field">
                        <span id="web-search-auth-header">鉴权头</span>
                        <input
                          aria-labelledby="web-search-auth-header"
                          value={search.auth_header ?? ''}
                          placeholder="Authorization"
                          spellcheck="false"
                          autocapitalize="off"
                          oninput={(e) => (search.auth_header = e.currentTarget.value)}
                          onblur={() => persistDraft()}
                        />
                      </div>
                      <div class="fld web-field web-full">
                        <span>鉴权值</span>
                        <PasswordInput
                          bind:value={search.auth_value}
                          placeholder="Bearer …"
                          label="鉴权值"
                          onblur={() => persistDraft()}
                        />
                      </div>
                      <div class="web-full">
                        <button
                          class="web-more"
                          type="button"
                          aria-expanded={showMore}
                          onclick={() => (showMore = !showMore)}
                        >
                          <span>字段映射</span>
                          <span class="web-more-chev" class:up={showMore}>
                            <Icon name="chevron-down" size={12} />
                          </span>
                        </button>
                      </div>
                      {#if showMore}
                        <div class="mapping-editor web-full">
                          <textarea
                            aria-label="搜索字段映射"
                            bind:value={mappingDraft}
                            disabled={mappingBusy}
                            spellcheck="false"
                            autocapitalize="off"
                            aria-invalid={!!mappingError}
                            oninput={() => (mappingError = '')}
                          ></textarea>
                          {#if mappingError}<p class="mapping-error" role="alert">{mappingError}</p>{/if}
                          <div class="mapping-actions">
                            <button class="dlg-btn" type="button" disabled={mappingBusy} onclick={() => saveMapping(true)}>恢复默认</button>
                            <button class="dlg-btn primary" type="button" disabled={mappingBusy} onclick={() => saveMapping()}>{mappingBusy ? '保存中…' : '保存映射'}</button>
                          </div>
                        </div>
                      {/if}
                    {:else}
                      <div class="fld web-field web-full">
                        <span>API Key</span>
                        <PasswordInput
                          bind:value={search.api_key}
                          placeholder="sk-…"
                          label="API Key"
                          onblur={() => persistDraft()}
                        />
                      </div>
                    {/if}
                  {/if}
                </div>
              {/if}
            </section>

            <section class="sub-group" aria-labelledby="web-fetch-title">
              <div class="sub-group-head">
                <h6 id="web-fetch-title">读取网页</h6>
                <Switch
                  checked={web.fetch.enabled}
                  title="允许读取网页"
                  onchange={setFetchEnabled}
                />
              </div>

              {#if web.fetch.enabled}
                {@const fetch = web.fetch}
                {@const mode = readerModeOf(fetch)}
                <div class="web-fields">
                  <div class="fld web-field">
                    <span>读取方式</span>
                    <Segmented
                      value={mode}
                      options={READER_MODES}
                      onchange={(v) => setReaderMode(v)}
                      label="读取方式"
                    />
                  </div>
                  {#if mode === 'custom'}
                    <div class="fld web-field web-full">
                      <span id="web-fetch-url">服务地址</span>
                      <input
                        aria-labelledby="web-fetch-url"
                        value={fetch.reader_url ?? ''}
                        placeholder="https://reader.internal"
                        spellcheck="false"
                        autocapitalize="off"
                        oninput={(e) => (fetch.reader_url = e.currentTarget.value)}
                        onblur={() => persistDraft()}
                      />
                    </div>
                    <div class="fld web-field web-full">
                      <span>Key</span>
                      <PasswordInput
                        bind:value={fetch.reader_key}
                        placeholder="留空也行"
                        label="Key"
                        onblur={() => persistDraft()}
                      />
                    </div>
                  {/if}
                </div>
              {/if}
            </section>
          {/if}
        </section>
        {/if}

        <!-- ── 通知 ── -->
        {#if activeSec === 'notice'}
        <section data-sec="notice">
          {#if draft}
            <label class="switch-row" title="执行完成或失败、等人回答、手动收到事件时响一声；正看着窗口不响">
              <span>提示音</span>
              <input type="checkbox" bind:checked={draft.notify_sound} class="sw" onchange={() => persistDraft()} />
            </label>
            <p class="hint">窗口不在前台才响。</p>
          {/if}
        </section>
        {/if}

        <!-- ── 记忆 ── -->
        {#if activeSec === 'memory'}
        <section data-sec="memory">
          {#if draft}
            {@const mem = draft.assistant.memory!}
            <div class="memory-list">
              <div class="memory-row">
                <div class="memory-text">
                  <div class="memory-name">会话记忆</div>
                  <div class="memory-desc">每条会话各一份；换一条会话就看不到。</div>
                </div>
                <div class="memory-actions">
                  <button
                    class="dlg-btn icon"
                    type="button"
                    title="打开会话记忆目录"
                    aria-label="打开会话记忆目录"
                    disabled={memoryBusy || !connName}
                    onclick={() => void openMemory('session')}
                  >
                    <Icon name="folder" />
                  </button>
                  <Switch
                    checked={mem.session_enabled}
                    title="使用会话记忆"
                    onchange={(on) => setMemoryEnabled('session', on)}
                  />
                </div>
              </div>
              <div class="memory-row">
                <div class="memory-text">
                  <div class="memory-name">员工记忆</div>
                  <div class="memory-desc">
                    {connName
                      ? `每个员工各一份，这里是「${connName}」的；这个员工的所有会话共用。`
                      : '还没有选中员工。'}
                  </div>
                </div>
                <div class="memory-actions">
                  <button
                    class="dlg-btn icon"
                    type="button"
                    title="打开员工记忆目录"
                    aria-label="打开员工记忆目录"
                    disabled={memoryBusy || !connName}
                    onclick={() => void openMemory('connection')}
                  >
                    <Icon name="folder" />
                  </button>
                  <Switch
                    checked={mem.connection_enabled}
                    title="使用员工记忆"
                    onchange={(on) => setMemoryEnabled('connection', on)}
                  />
                </div>
              </div>
            </div>
          {/if}
        </section>
        {/if}

        <!-- ── 系统（MCP 插件 + 版本与日志，2026-11-16 拍板合并成一节）── -->
        {#if activeSec === 'system'}
        <section data-sec="system">
          <section class="sub-group" aria-labelledby="mcp-title">
            <div class="sub-group-head">
              <h6 id="mcp-title">MCP 插件</h6>
            </div>
            <p class="hint">
              {#if mcp}
                {#if mcp.installed}
                  已安装 · <code>{mcp.local_version ?? '版本未知'}</code>
                {:else}
                  还没安装
                {/if}
              {:else}
                检查中…
              {/if}
            </p>
            {#if mcpMsg}<p class="hint" class:warn={mcpMsgFailed}>{mcpMsg}</p>{/if}
            <div class="row-btns">
              <button class="dlg-btn primary" onclick={installMcp} disabled={mcpBusy}>
                {mcpBusy ? '处理中…' : '更新'}
              </button>
            </div>
          </section>

          <section class="sub-group" aria-labelledby="ver-title">
            <div class="sub-group-head">
              <h6 id="ver-title">版本</h6>
            </div>
            <p class="hint">
              当前版本：<code>{ver?.projecty_version ?? '…'}</code>
            </p>
            {#if verMsg}<p class="hint" class:warn={verMsgFailed}>{verMsg}</p>{/if}
            <div class="row-btns">
              <button class="dlg-btn primary" onclick={selfUpdate} disabled={verBusy}>
                {verBusy ? '处理中…' : '更新'}
              </button>
            </div>
          </section>

          <section class="sub-group" aria-labelledby="logs-title">
            <div class="sub-group-head">
              <h6 id="logs-title">客户端日志</h6>
            </div>
            {#if logMeta}<p class="hint">{logMeta}</p>{/if}
            <div class="row-btns">
              <button class="dlg-btn" onclick={viewLogs} disabled={logBusy}>
                {logBusy ? '读取中…' : '查看日志'}
              </button>
              <button class="dlg-btn" onclick={openLogDir}>打开日志目录</button>
            </div>
            {#if logText}
              <pre class="logs pj-selectable">{logText}</pre>
            {/if}
          </section>
        </section>
        {/if}

        </div>
      </div>
    </div>
  </div>
{/if}

<style>
  .mask {
    position: fixed;
    inset: 0;
    /* ⚠️ 必须压在「添加/编辑连接」弹窗（`.backdrop` z-index 1000）**之上**：
       用户从连接弹窗点「管理大模型」进来，设置关掉后要能回到那个还没保存的连接表单。
       以前这里比 1000 小，只好先 `closeSetupModal()` 再开设置 ⇒ 连接表单被顶掉、
       回不去了（2026-10-20 用户报的）。 */
    z-index: 1100;
    display: flex;
    /* ⚠️ 必须 `center` 不能 `stretch` —— `stretch` 会把 `.card` 拉满整屏高，
       一张顶天立地的大白板（用户 2026-10-20 报的「设置页的弹窗太高了」）。
       居中 + `.card` 自己定高（50vh 起、78vh 封顶）。 */
    align-items: center;
    justify-content: center;
    padding: 24px;
    background: rgba(0, 0, 0, 0.42);
    /* ⚠️ 别加 backdrop-filter：WKWebView 里它既让这层变成 fixed 后代的包含块，
       又让菜单/背罩每次出现都触发全屏模糊重采样 —— 桌面壳里开「身份连接」下拉
       必卡死（2026-10-21 用户报；Chrome 无恙，WKWebView 特有）。2px 模糊反正不可见。 */
  }
  .card {
    display: flex;
    flex-direction: column;
    width: 100%;
    /* 宽度 880：模型这节的 provider 行要摆名称/key/host/操作四列栅格，
       760 太挤（2026-11-16 用户「整个设置弹窗可以再大一些」）。 */
    max-width: 880px;
    /* 高度：内容少时不缩成一张矮卡，内容多往上长、封顶 84vh。 */
    height: 70vh;
    max-height: 84vh;
    background: var(--color-surface);
    border: 1px solid var(--color-border);
    border-radius: var(--radius-lg);
    box-shadow: 0 24px 64px rgba(0, 0, 0, 0.4);
    overflow: hidden;
  }
  .head {
    flex: 0 0 auto;
    display: flex;
    align-items: center;
    gap: 8px;
    height: 46px;
    padding: 0 12px 0 16px;
    border-bottom: 1px solid var(--color-border-weak);
    font-size: 13px;
    color: var(--color-text);
  }
  .spacer {
    flex: 1;
  }
  .x {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 26px;
    height: 26px;
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--color-text-muted);
    cursor: pointer;
  }
  .x:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }

  .body {
    flex: 1;
    min-height: 0;
    display: flex;
    overflow: hidden;
  }
  .side {
    flex: 0 0 104px;
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 10px 8px;
    border-right: 1px solid var(--color-border-weak);
    overflow-y: auto;
  }
  .side-item {
    display: flex;
    align-items: center;
    height: 30px;
    padding: 0 10px;
    border: none;
    border-radius: var(--radius-md);
    background: transparent;
    color: var(--color-text-muted);
    font-size: 12.5px;
    cursor: pointer;
    text-align: left;
  }
  .side-item:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .side-item.on {
    background: var(--color-primary-soft);
    color: var(--color-primary);
    font-weight: 500;
  }
  .main {
    flex: 1;
    min-width: 0;
    overflow-y: auto;
    padding: 4px 16px 16px;
  }
  /* 一级标题跟左侧菜单重复 ⇒ 不放标题，也不放说明文字 —— 只留顶部间距
     （2026-11-08 删 h5；2026-11-16 用户拍板：前端不要随手加说明文字）。 */
  section[data-sec] {
    padding-top: 10px;
  }

  .fld {
    display: flex;
    flex-direction: column;
    gap: 4px;
    margin-bottom: 10px;
  }
  .fld > span {
    font-size: 11px;
    color: var(--color-text-muted);
  }
  .fld input {
    height: 36px;
    padding: 0 10px;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-md);
    background: var(--color-surface-sunken);
    color: var(--color-text);
    font-size: 12.5px;
    outline: none;
  }
  .fld input:focus {
    border-color: var(--color-primary);
  }

  /* 自定义搜索：「更多字段」折叠按钮 —— 一行淡字，别做成大按钮 */
  .web-more {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    margin: 0 0 10px;
    padding: 0;
    border: none;
    background: none;
    color: var(--color-text-muted);
    font-size: 11.5px;
    cursor: pointer;
  }
  .web-more:hover {
    color: var(--color-text);
  }
  .web-more-chev {
    display: inline-flex;
    transition: transform var(--transition-fast);
  }
  .web-more-chev.up {
    transform: rotate(180deg);
  }

  /* 一节里再分块（联网的两块、版本与日志的两块、生成类的两块）只用分组、留白和
     一条分隔线建立层次，不叠卡片，也不在控件旁放说明。 */
  .sub-group + .sub-group {
    margin-top: 20px;
    padding-top: 20px;
    border-top: 1px solid var(--color-border-weak);
  }
  .sub-group-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 16px;
    min-height: 24px;
    margin-bottom: 14px;
  }
  .sub-group-head h6 {
    margin: 0;
    font-size: 12.5px;
    font-weight: 600;
    color: var(--color-text);
  }
  .web-fields {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
    column-gap: 12px;
  }
  .web-field {
    min-width: 0;
    margin-bottom: 12px;
  }
  .web-field > span {
    color: var(--color-text-secondary);
  }
  .web-full {
    grid-column: 1 / -1;
  }
  .mapping-editor textarea {
    display: block;
    box-sizing: border-box;
    width: 100%;
    min-height: 154px;
    resize: vertical;
    padding: 10px 12px;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-md);
    outline: none;
    background: var(--color-surface-sunken);
    color: var(--color-text);
    font-family: var(--font-mono);
    font-size: 12px;
    line-height: 1.65;
    tab-size: 2;
  }
  .mapping-editor textarea:focus {
    border-color: var(--color-primary);
  }
  .mapping-editor textarea[aria-invalid='true'] {
    border-color: var(--color-danger);
  }
  .mapping-error {
    margin: 6px 0 0;
    color: var(--color-danger);
    font-size: 11.5px;
  }
  .mapping-actions {
    display: flex;
    justify-content: flex-end;
    gap: 8px;
    margin: 8px 0 12px;
  }

  .switch-row {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 12px;
    color: var(--color-text-secondary);
    cursor: pointer;
  }
  .switch-row input {
    width: 14px;
    height: 14px;
    accent-color: var(--color-primary);
    cursor: pointer;
  }

  /* 已配的 provider 列表 */
  .prov-list {
    display: flex;
    flex-direction: column;
    gap: 10px;
    margin-bottom: 10px;
  }
  .prov-row {
    /* 条目只展示名称 + 默认徽标 + 操作位；key / host 不上列表（2026-11-16 用户拍板），
       要看去「编辑」弹窗里看。 */
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 7px 9px;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-md);
    background: var(--color-surface-sunken);
  }
  .prov-row.on {
    /* 选中态只靠描边：之前描边 + 底色 + 橙色徽标三层强调叠一起，整行像在报警
       （2026-11-16 用户问「好看吗」）。 */
    border-color: var(--color-primary);
  }
  .prov-info {
    display: flex;
    align-items: center;
    gap: 8px;
    flex: 1;
    min-width: 0;
  }
  .prov-label {
    font-size: 12.5px;
    font-weight: 500;
    color: var(--color-text);
    white-space: nowrap;
  }
  .prov-active {
    flex: 0 0 auto;
    /* 选中行已有描边强调，徽标降成轻量文字，不再叠一层实心药丸 */
    padding: 0;
    background: transparent;
    color: var(--color-primary);
    font-size: 10.5px;
    font-weight: 500;
  }
  .prov-ops {
    display: flex;
    align-items: center;
    gap: 2px;
    flex: 0 0 auto;
  }
  .prov-op {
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
  }
  .prov-op-spin {
    font-size: 13px;
    line-height: 1;
    animation: spin 0.8s linear infinite;
  }
  @keyframes spin {
    to { transform: rotate(360deg); }
  }
  .prov-op:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .prov-op.danger:hover {
    color: var(--color-danger);
  }
  .prov-op:disabled {
    opacity: 0.5;
    cursor: default;
  }

  /* 一家 provider 的整块（行 + 模型名单） */
  .prov-block {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  /* 勾选的模型名单：实测能用的打勾、不能用的标红、没测过的灰着 */
  .prov-models {
    display: flex;
    flex-wrap: wrap;
    gap: 5px;
    padding: 0 10px; /* 与 prov-row 内文字左缘对齐 */
  }
  .prov-m {
    display: inline-flex;
    align-items: center;
    gap: 3px;
    padding: 1px 7px;
    border-radius: 999px;
    border: 1px solid var(--color-border-weak);
    background: var(--color-surface-sunken);
    color: var(--color-text-muted);
    font-family: var(--font-mono);
    font-size: 10.5px;
    line-height: 1.5;
  }
  /* 实测能用：只靠绿色小勾区分，不再整颗染绿 —— 一排 chip 眼睛先看模型名 */
  .prov-m.ok {
    color: var(--color-text);
  }
  .prov-m.bad {
    border-color: var(--color-danger);
    color: var(--color-danger);
    background: transparent;
    text-decoration: line-through;
  }
  .prov-m :global(svg) {
    flex: 0 0 auto;
  }
  .prov-m.ok :global(svg) {
    color: var(--color-success);
  }
  .prov-none {
    margin: 0;
    padding: 0 2px;
    font-size: 11px;
    color: var(--color-text-muted);
  }
  .prov-none.warn {
    color: var(--color-danger);
  }

  .hint {
    margin: 0 0 6px;
    font-size: 11.5px;
    line-height: 1.6;
    color: var(--color-text-muted);
  }
  .hint code {
    font-family: var(--font-mono);
    font-size: 11px;
    word-break: break-all;
  }
  .warn {
    color: var(--color-danger);
  }

  .row-btns {
    display: flex;
    gap: 8px;
    margin-top: 8px;
  }
  .memory-list {
    display: flex;
    flex-direction: column;
  }
  .memory-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 20px;
    padding: 12px 0;
  }
  .memory-row:first-child {
    padding-top: 0;
  }
  .memory-row:last-child {
    padding-bottom: 0;
  }
  /* 只在两行之间给一条线（和联网分组同一套写法），标题下面不留分割线。 */
  .memory-row + .memory-row {
    border-top: 1px solid var(--color-border-weak);
  }
  .memory-text {
    display: flex;
    flex-direction: column;
    gap: 3px;
    min-width: 0;
  }
  .memory-name {
    font-size: 12.5px;
    font-weight: 600;
    color: var(--color-text);
  }
  .memory-desc {
    font-size: 11.5px;
    line-height: 1.5;
    color: var(--color-text-muted);
  }
  .memory-actions {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: 8px;
    flex: none;
  }

  .logs {
    margin: 10px 0 0;
    padding: 10px 12px;
    max-height: 260px;
    overflow: auto;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-md);
    background: var(--color-surface-sunken);
    font-family: var(--font-mono);
    font-size: 11px;
    line-height: 1.55;
    color: var(--color-text-secondary);
    white-space: pre-wrap;
    word-break: break-all;
  }
</style>
