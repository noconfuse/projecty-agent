<script lang="ts">
  // 「添加 / 编辑一个模型提供方的 key」表单 —— SettingsModal（模型管理）和
  // ConnectionSetupModal（内置档就地配）两处复用。
  //
  // 交互口径：
  //   ① 填齐 provider / Base URL / API Key 后**自动**拉一次端点模型名单
  //      （防抖 700ms；改 Base URL 或 Key 会重拉，输入字符串无效就内联报错）；
  //   ② 模型框是标准**多选下拉**：打字过滤、↑↓ 移动高亮、回车/点选增减，
  //      选中的以 chip 留在框里（框内 × 或再点一次取消），下方表格调细节；
  //   ③ 保存时不再探测 —— 拉到名单本身就算做过连通性自检；
  //   ④ 读图勾选 / 上下文、输出上限**跟着模型条目走**；
  //   ⑤ 上下文窗口**必填**——执行时只用这里存的值。
  import { onMount, tick, untrack } from 'svelte';
  import { cfg } from '$lib/stores/app.svelte';
  import { api, type AssistantProviders } from '$lib/api/client';
  import Icon from '$lib/components/Icon.svelte';
  import Empty from '$lib/components/Empty.svelte';
  import Dropdown from '$lib/components/Dropdown.svelte';
  import PasswordInput from '$lib/components/PasswordInput.svelte';

  type ProviderSpec = NonNullable<AssistantProviders['providers']>[number];

  /** 手输的一枚模型：ID + 读图勾选 + 上下文窗口 / 输出上限 / 上下文预算（0/undefined = 没填）。 */
  interface ModelChip {
    id: string;
    vision: boolean;
    ctx?: number;
    out?: number;
    /** 上下文预算（绝对 token）：我们允许自己每步最多发多少上文。没填 = 用满窗口。 */
    budget?: number;
  }

  /** 生成类模型（生图 / 生视频）的名字特征 —— **不进对话表单**：它们走 /chat/completions
   *  必 400，选了每轮失败。生图在设置页「生图」区块单独配（`[assistant.image_gen]`）。 */
  const GENERATIVE_RE =
    /image|video|flux|seedream|dall|imagen|sdxl|stable-diffusion|midjourney|kolors|cogview|wan-v/i;

  /** 端点 `/models` 返回的一枚模型。 */
  type ProbeModel = { id: string; context_window: number | null; max_output_tokens: number | null };

  interface Props {
    /** 编辑已配的某家时传它的 id；新增时不传。 */
    provider?: string;
    /** 主按钮文案（默认「添加 / 保存」）。首跑引导用它说「开始工作」。 */
    submitLabel?: string;
    /** 次按钮文案（默认「取消」）。 */
    cancelLabel?: string;
  /** 点「保存/添加」：把表单值（含 chips 摊平的名单）交出去。 */
  onDone: (v: { provider: string; api_key: string; host: string; models: string[]; vision_models: string[]; model_contexts: Record<string, number>; model_outputs: Record<string, number>; model_budgets: Record<string, number> }) => void;
    /** 点「取消 / 收起」。 */
    onCancel: () => void;
  }
  const { provider = '', submitLabel = '', cancelLabel = '取消', onDone, onCancel }: Props = $props();

  let providers = $state<ProviderSpec[]>([]);
  // 编辑已配条目时 provider 是完整 id（可能带 `openai-compat:xxx` 后缀）；
  // 下拉里只能选「族」（内置 id 或 `openai-compat` / `anthropic-compat`），
  // 用户起的名字单独一个输入框。
  function familyOf(id: string): string {
    if (id.startsWith('openai-compat:')) return 'openai-compat';
    if (id.startsWith('anthropic-compat:')) return 'anthropic-compat';
    if (id.startsWith('custom:')) return 'openai-compat'; // 旧的 custom: 按 OpenAI 兼容显示
    return id;
  }
  function customNameOf(id: string): string {
    const m = /^(?:openai-compat|anthropic-compat|custom):(.*)$/.exec(id);
    return m ? m[1] : '';
  }
  let selected = $state(untrack(() => familyOf(provider)));
  let customName = $state(untrack(() => customNameOf(provider)));
  let host = $state('');
  let apiKey = $state('');

  // ── 已选模型（下方表格展示）──
  let chips = $state<ModelChip[]>([]);

  // ── 模型列表：填好 provider / Base URL / Key 后自动拉取，输入框只做过滤 + 多选 ──
  let models = $state<ProbeModel[] | null>(null);
  let fetching = $state(false);
  let fetchErr = $state('');
  let filter = $state('');
  let open = $state(false);
  let active = $state(0);
  let comboEl = $state<HTMLDivElement | null>(null);
  let inputEl = $state<HTMLInputElement | null>(null);
  let menuEl = $state<HTMLDivElement | null>(null);
  let formErr = $state('');

  const picked = $derived(new Set(chips.map((c) => c.id)));
  const matches = $derived.by(() => {
    const q = filter.trim().toLowerCase();
    return (models ?? [])
      // 生成类模型不进对话表单的下拉（防手滑选成对话模型）—— 去设置页「生图」区块配。
      .filter((m) => !GENERATIVE_RE.test(m.id))
      .filter((m) => !q || m.id.toLowerCase().includes(q));
  });
  const menuOpen = $derived(open && !!models && !fetchErr);
  const activeModel = $derived(matches[active] ?? null);
  const modelPlaceholder = $derived(
    fetching ? '正在获取模型列表…' : !apiKey.trim() ? '先填 API Key' : '输入过滤模型，点选可多选'
  );

  const editing = $derived(!!provider);
  const spec = $derived(providers.find((p) => p.id === selected) ?? null);
  const providerOptions = $derived(providers.map((p) => ({ value: p.id, label: p.label })));
  /** 当前选中的是「自定义端点」族 ⇒ 显示「名字」输入框。 */
  const isCustomFamily = $derived(selected === 'openai-compat' || selected === 'anthropic-compat');
  /** 真正落盘 / 探测用的 provider id：自定义族要拼 `<kind>:<名字>`。 */
  const effectiveId = $derived(
    isCustomFamily ? (customName.trim() ? `${selected}:${customName.trim()}` : '') : selected
  );

  onMount(async () => {
    try {
      const r = await api.assistantProviders();
      providers = r.ok ? (r.providers ?? []) : [];
      if (!provider && providers.length && !selected) selected = providers[0].id;
      if (provider) {
        const cur = cfg.data?.assistant.keys?.[provider];
        host = cur?.host ?? providers.find((p) => p.id === familyOf(provider))?.default_host ?? '';
        apiKey = cur?.api_key ?? '';
        // 已配的模型名单带回 chips：读图勾选 + 上下文/输出手填值也一起带。
        // ⚠️ 生成类模型（生图/生视频）不进这份名单 —— 它们是全局配置，见设置页「生图」。
        const vision = new Set(cur?.vision_models ?? []);
        const ctxs = cur?.model_contexts ?? {};
        const outs = cur?.model_outputs ?? {};
        const budgets = cur?.model_budgets ?? {};
        chips = (cur?.models ?? []).map((id) => ({
          id,
          vision: vision.has(id),
          ctx: ctxs[id],
          out: outs[id],
          budget: budgets[id]
        }));
      } else if (spec) {
        host = spec.default_host;
      }
    } catch {
      providers = [];
    }
  });

  function choose(id: string) {
    selected = id;
    formErr = '';
    filter = '';
    open = false;
    active = 0;
    chips = []; // 换一家模型 ID 不通用，已选的清掉
    const s = providers.find((p) => p.id === id);
    if (s) host = s.default_host;
  }

  function removeChip(id: string) {
    chips = chips.filter((c) => c.id !== id);
    formErr = '';
  }

  function toggleVision(id: string) {
    chips = chips.map((c) => (c.id === id ? { ...c, vision: !c.vision } : c));
  }

  function setCtx(id: string, raw: string) {
    const v = parseTokens(raw);
    chips = chips.map((c) => (c.id === id ? { ...c, ctx: v } : c));
    formErr = '';
  }

  function setOut(id: string, raw: string) {
    const v = parseTokens(raw);
    chips = chips.map((c) => (c.id === id ? { ...c, out: v } : c));
  }

  /// 预算格的值：`''` = 用满（不落 `model_budgets`）。
  function setBudget(id: string, raw: string) {
    const v = raw ? Number(raw) : undefined;
    chips = chips.map((c) => (c.id === id ? { ...c, budget: v } : c));
  }

  /// 快捷档位的取整：别给出 `524288` 这种数 —— 那个数字没人愿意读，也不好跟别人描述。
  /// ≥200K 按 50K 一档、≥50K 按 10K、再小按 4K。1M 窗口 ⇒ 500K / 300K / 100K。
  function roundBudget(n: number): number {
    const step = n >= 200_000 ? 50_000 : n >= 50_000 ? 10_000 : 4_096;
    return Math.max(step, Math.floor(n / step) * step);
  }

  /// 预算的下拉候选：**按这个模型自己的窗口**算几档 + 「100%」。
  ///
  /// 只用两档（50% / 25%）：这是**成本高低**的选择，不是微调 —— 摆五六档等于让人在
  /// 一个没有标准答案的问题上做选择。想省一半选 50%，想省到四分之一选 25%。
  /// 显示成「50%（500K）」：百分比说明省到什么程度，括号里的数说明实际带多少上文，
  /// 两个都要，缺一个都得让人自己算。
  /// 当前值不在这几档里（手改过 / 老配置）⇒ 补一项进去，别让用户以为自己的值被吞了。
  function budgetChoices(
    window: number | undefined,
    current: number | undefined
  ): { value: string; label: string }[] {
    const full = window && window > 0 ? `100%（${fmtCtx(window)}）` : '100%';
    const rest: { value: string; label: string }[] = [];
    if (window && window > 0) {
      for (const pct of [50, 25]) {
        const v = roundBudget((window * pct) / 100);
        if (v >= window) continue; // 比窗口还大等于没压，摆出来只是噪音
        if (rest.some((o) => o.value === String(v))) continue;
        rest.push({ value: String(v), label: `${pct}%（${fmtCtx(v)}）` });
      }
    }
    if (current && current > 0 && !rest.some((o) => o.value === String(current))) {
      rest.push({ value: String(current), label: fmtCtx(current) });
    }
    rest.sort((a, b) => Number(b.value) - Number(a.value));
    return [{ value: '', label: full }, ...rest];
  }

  // ── chip 数字格的「人话显示」（2026-11-15 用户：1048576 得数一遍才知道是 1M）──
  // 失焦显示 fmtCtx（1M / 384K），聚焦切回原始数字编辑；支持直接输 `1m` / `128k`。
  // ⚠️ 编辑中不能把解析结果写回输入框（输 "1m" 会被替换成 "1048576"，光标乱跳）
  //    ⇒ 编辑期间存 draft 原文，blur 才解析落账。
  // ⚠️ k/m 按 1024 折（131072=128k、1048576=1m 这类厂商数值是主流）；探测自动填的
  //    真值才是权威，手输只是兜底 —— 输 200k 存 204800 这种二义，失焦后显示的
  //    人话一眼能核对，要精确就输整数。
  type CellField = 'ctx' | 'out';
  let editCell = $state<string | null>(null);
  let draft = $state('');

  /// 人话 / 整数 → token 数：`1m`、`1.5m`、`128k`、`1048576`、`1,048,576` 都收。
  function parseTokens(raw: string): number | undefined {
    const s = raw.trim().replace(/,/g, '').toLowerCase();
    if (!s) return undefined;
    const m = /^([\d.]+)\s*(m|k)?$/.exec(s);
    if (!m) return undefined;
    const n = Number(m[1]);
    if (!Number.isFinite(n) || n <= 0) return undefined;
    return Math.round(n * (m[2] === 'm' ? 1_048_576 : m[2] === 'k' ? 1024 : 1));
  }

  /** 数字格显示什么：编辑中是 draft 原文，否则是人话（没填就空）。 */
  function cellValue(id: string, field: CellField, v: number | undefined): string {
    const key = `${id}:${field}`;
    if (editCell === key) return draft;
    return v != null ? fmtCtx(v) : '';
  }

  function cellFocus(id: string, field: CellField, v: number | undefined) {
    editCell = `${id}:${field}`;
    draft = v != null ? String(v) : '';
  }

  function cellBlur(id: string, field: CellField) {
    if (editCell !== `${id}:${field}`) return;
    const raw = draft;
    editCell = null;
    draft = '';
    if (field === 'ctx') setCtx(id, raw);
    else setOut(id, raw);
  }

  /// 点选 / 再点取消。端点带的上下文窗口和输出上限顺手填上（用户仍可手改）。
  function toggleModel(m: ProbeModel) {
    formErr = '';
    if (chips.some((c) => c.id === m.id)) {
      chips = chips.filter((c) => c.id !== m.id);
      return;
    }
    chips = [
      ...chips,
      {
        id: m.id,
        vision: false,
        ctx: m.context_window && m.context_window > 0 ? m.context_window : undefined,
        out: m.max_output_tokens && m.max_output_tokens > 0 ? m.max_output_tokens : undefined
      }
    ];
  }

  /// 高亮默认落在第一条**还没选**的模型上：打开就能回车添加，不会一上来就撞到已选项上。
  function resetActive() {
    const i = matches.findIndex((m) => !picked.has(m.id));
    active = i < 0 ? 0 : i;
  }

  /// 选中后清掉过滤词、把高亮挪到下一条：连续输入 + 回车就能一路多选。
  function pickFromList(m: ProbeModel) {
    toggleModel(m);
    filter = '';
    resetActive();
  }

  async function onKey(e: KeyboardEvent) {
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      if (!models || fetchErr) return;
      e.preventDefault();
      if (!menuOpen) {
        open = true;
        resetActive();
        return;
      }
      if (!matches.length) return;
      const d = e.key === 'ArrowDown' ? 1 : -1;
      active = Math.min(matches.length - 1, Math.max(0, active + d));
      await tick();
      menuEl?.querySelector('[data-active="true"]')?.scrollIntoView({ block: 'nearest' });
    } else if (e.key === 'Enter') {
      if (!menuOpen || !activeModel) return;
      e.preventDefault();
      pickFromList(activeModel);
    } else if (e.key === 'Escape') {
      if (!menuOpen) return; // 菜单没开就让 Esc 冒上去关弹窗
      e.preventDefault();
      e.stopPropagation();
      if (filter) {
        filter = '';
        resetActive();
      } else {
        open = false;
      }
    } else if (e.key === 'Backspace' && !filter && chips.length) {
      e.preventDefault();
      chips = chips.slice(0, -1);
    } else if (e.key === 'Tab') {
      open = false;
    }
  }

  let fetchSeq = 0;

  async function fetchModels(prov: string, key: string, h: string) {
    const seq = ++fetchSeq;
    fetching = true;
    fetchErr = '';
    try {
      const r = await api.assistantProbeModels(prov, key, h);
      if (seq !== fetchSeq) return;
      if (!r.ok) {
        models = null;
        fetchErr = r.error ?? '获取模型列表失败';
        return;
      }
      models = r.models ?? [];
      active = 0;
      if (!models.length) fetchErr = '端点没有返回任何模型';
    } catch (e) {
      if (seq !== fetchSeq) return;
      models = null;
      fetchErr = e instanceof Error ? e.message : String(e);
    } finally {
      if (seq === fetchSeq) fetching = false;
    }
  }

  // 填齐 provider / Key（自定义族还必须已填 Base URL）就自动拉一次，改 Base URL 也重拉；
  // 打字期间防抖，别每敲一个字符打一次端点。
  $effect(() => {
    const prov = effectiveId;
    const key = apiKey.trim();
    const h = host.trim();
    // ⚠️ 「必填项还没填齐」是**还没轮到拉名单**的正常状态，不是错误 —— 尤其自定义族
    //    的 Base URL：用户正在逐个字段填，host 空着就去探测，后端只会回
    //    「没配 host（自定义端点必须手填）」，界面上变成一条吓人的红字
    //    （2026-11-16 用户截图）。缺什么就安静地等什么，填齐那一刻自动开拉。
    if (!prov || !key || (isCustomFamily && !h)) {
      fetchSeq++;
      fetching = false;
      models = null;
      fetchErr = '';
      return;
    }
    const t = setTimeout(() => void fetchModels(prov, key, h), 700);
    return () => clearTimeout(t);
  });

  function onComboFocusOut(e: FocusEvent) {
    const next = e.relatedTarget as Node | null;
    if (!next || !comboEl?.contains(next)) open = false;
  }

  /// 保存：chips 摊平成 `models` / `vision_models` / `model_contexts` / `model_outputs` 交出去。
  function save() {
    if (!effectiveId || !apiKey.trim()) return;
    if (isCustomFamily && !host.trim()) {
      formErr = '自定义端点必须填 Base URL';
      return;
    }
    // 上下文窗口必填：执行时只用这里的值，缺一个压缩点就算不准。
    // 端点给了的选中时已经自动填好，走到这儿还空说明端点没给。
    const missing = chips.filter((c) => !c.ctx || c.ctx <= 0).map((c) => c.id);
    if (missing.length) {
      formErr = `先填上下文窗口：${missing.join('、')}`;
      return;
    }
    const model_contexts: Record<string, number> = {};
    const model_outputs: Record<string, number> = {};
    const model_budgets: Record<string, number> = {};
    for (const c of chips) {
      if (c.ctx && c.ctx > 0) model_contexts[c.id] = c.ctx;
      if (c.out && c.out > 0) model_outputs[c.id] = c.out;
      if (c.budget && c.budget > 0) model_budgets[c.id] = c.budget;
    }
    onDone({
      provider: effectiveId,
      api_key: apiKey.trim(),
      host: host.trim(),
      models: chips.map((c) => c.id),
      vision_models: chips.filter((c) => c.vision).map((c) => c.id),
      model_contexts,
      model_outputs,
      model_budgets
    });
  }

  /// 窗口 / 输出上限的显示：131072 → 128K、200000 → 200K、1048576 → 1M。
  /// ⚠️ 有的厂商按 1024 算（131072），有的按 1000 算（200000）—— 只有**整除 1024**
  /// 才按 1024 折算，否则 200000 会显示成 195.3K（跟官方口径对不上）。
  function fmtCtx(n: number): string {
    const num = (x: number) => (Number.isInteger(x) ? String(x) : String(Math.round(x * 10) / 10));
    if (n >= 1_000_000) return `${num(n % 1_048_576 === 0 ? n / 1_048_576 : n / 1_000_000)}M`;
    return `${num(n % 1024 === 0 ? n / 1024 : n / 1000)}K`;
  }
</script>

<div class="pkf">
  <div class="pkf-row">
    <div class="pkf-fld">
      <span class="pkf-label">提供方</span>
      <Dropdown value={selected} options={providerOptions} placeholder="选择提供方" disabled={editing} onpick={choose} />
    </div>
    <div class="pkf-fld">
      <span class="pkf-label">Base URL</span>
      <input
        class="pkf-input"
        bind:value={host}
        placeholder={spec?.default_host || 'https://…/v1'}
        title="完整的 Base URL，版本号写在地址里，如 https://api.openai.com/v1"
        spellcheck="false"
        autocapitalize="off"
        autocorrect="off"
        oninput={() => (formErr = '')}
      />
    </div>
  </div>

  {#if isCustomFamily}
    <div class="pkf-fld">
      <span class="pkf-label">名字</span>
      <input
        class="pkf-input"
        bind:value={customName}
        placeholder="给这套配置起个短名，如 my-gateway"
        spellcheck="false"
        autocapitalize="off"
        autocorrect="off"
        disabled={editing}
      />
    </div>
  {/if}

  <div class="pkf-fld">
    <span class="pkf-label">API Key</span>
    <PasswordInput bind:value={apiKey} label="API Key" placeholder="sk-…" />
  </div>

  <!-- 模型：填齐 provider / Base URL / Key 后自动拉取；多选下拉，选中的 chip 留在框里，细节在下方表格里改 -->
  <div class="pkf-fld">
    <span class="pkf-label">模型</span>
    <div
      class="pkf-combo"
      bind:this={comboEl}
      onfocusout={onComboFocusOut}
      onclick={() => inputEl?.focus()}
      role="presentation"
    >
      {#each chips as c (c.id)}
        <span class="pkf-tag">
          <span class="pkf-tag-id" title={c.id}>{c.id}</span>
          <button
            class="pkf-tag-x"
            type="button"
            tabindex="-1"
            aria-label="移除 {c.id}"
            onmousedown={(e) => e.preventDefault()}
            onclick={() => removeChip(c.id)}
          >
            <Icon name="close" size={10} />
          </button>
        </span>
      {/each}
      <input
        class="pkf-combo-input"
        bind:this={inputEl}
        value={filter}
        placeholder={modelPlaceholder}
        spellcheck="false"
        autocapitalize="off"
        autocorrect="off"
        role="combobox"
        aria-label="模型"
        aria-expanded={menuOpen}
        aria-controls="pkf-model-list"
        aria-autocomplete="list"
        aria-activedescendant={menuOpen && activeModel ? `pkf-opt-${active}` : undefined}
        onfocus={() => {
          open = true;
          resetActive();
        }}
        oninput={(e) => {
          filter = e.currentTarget.value;
          open = true;
          resetActive();
        }}
        onkeydown={onKey}
      />
      {#if menuOpen}
        <div class="pkf-menu" bind:this={menuEl} id="pkf-model-list" role="listbox" aria-multiselectable="true" aria-label="模型列表">
          {#each matches as m, i (m.id)}
            <button
              type="button"
              class="pkf-opt"
              class:on={picked.has(m.id)}
              class:active={i === active}
              data-active={i === active}
              id={`pkf-opt-${i}`}
              role="option"
              aria-selected={picked.has(m.id)}
              onmousedown={(e) => e.preventDefault()}
              onmouseenter={() => (active = i)}
              onclick={() => pickFromList(m)}
            >
              <span class="pkf-opt-id">{m.id}</span>
              {#if m.context_window && m.context_window > 0}
                <span class="pkf-opt-meta">
                  {fmtCtx(m.context_window)}{m.max_output_tokens && m.max_output_tokens > 0
                    ? ` · ${fmtCtx(m.max_output_tokens)}`
                    : ''}
                </span>
              {/if}
              {#if picked.has(m.id)}
                <span class="pkf-opt-check"><Icon name="check" size={12} /></span>
              {/if}
            </button>
          {:else}
            <Empty icon="search" text="没有匹配的模型" size="sm" />
          {/each}
        </div>
      {/if}
    </div>
    {#if fetchErr}
      <p class="pkf-err">{fetchErr}</p>
    {/if}
    {#if chips.length}
      <div class="pkf-chips">
        <!-- 列头。三个数字框长得一模一样，没有表头谁也分不出哪个是窗口、哪个是输出、哪个是预算。
             ⚠️ 列宽必须**全写死**（不能用 `auto`）：每一行都是独立的 grid，`auto` 会按
             该行内容各算各的，表头和数据行的数字框就会错位。 -->
        <div class="pkf-chip-head" aria-hidden="true">
          <span>模型</span>
          <span></span>
          <span class="num">窗口</span>
          <span class="num">输出</span>
          <span class="num">预算</span>
        </div>
        {#each chips as c (c.id)}
          <span class="pkf-chip">
            <span class="pkf-chip-id" title={c.id}>{c.id}</span>
            <label class="pkf-chip-vision" title="这个模型能读图片吗？勾选后对话界面发图给它不会拦">
              <input type="checkbox" checked={c.vision} onchange={() => toggleVision(c.id)} />
              <span>读图</span>
            </label>
            <input autocapitalize="off" autocorrect="off"
              class="pkf-chip-ctx"
              class:miss={!c.ctx}
              type="text"
              inputmode="decimal"
              spellcheck="false"
              autocomplete="off"
              placeholder="必填"
              title="模型上下文窗口 token 数，支持 1m / 128k 这类写法"
              value={cellValue(c.id, 'ctx', c.ctx)}
              onfocus={() => cellFocus(c.id, 'ctx', c.ctx)}
              oninput={(e) => (draft = e.currentTarget.value)}
              onblur={() => cellBlur(c.id, 'ctx')}
              onkeydown={(e) => e.key === 'Enter' && e.currentTarget.blur()}
            />
            <input autocapitalize="off" autocorrect="off"
              class="pkf-chip-ctx"
              type="text"
              inputmode="decimal"
              spellcheck="false"
              autocomplete="off"
              placeholder="选填"
              title="单次回复最多多少 token（一次能出多少）。支持 1m / 128k 这类写法"
              value={cellValue(c.id, 'out', c.out)}
              onfocus={() => cellFocus(c.id, 'out', c.out)}
              oninput={(e) => (draft = e.currentTarget.value)}
              onblur={() => cellBlur(c.id, 'out')}
              onkeydown={(e) => e.key === 'Enter' && e.currentTarget.blur()}
            />
            <!-- 选中态写在 option 上（不让 select 的 value 去猜）：首次渲染时 option 还没建，
                 `value=` 有可能落空，落到第一项就等于把人设好的 50% 悄悄改回 100%。 -->
            <select
              class="pkf-chip-ctx pkf-chip-sel"
              title="每步最多带多少上文（成本档位）：100% 用满窗口，50% / 25% 更省"
              disabled={!c.ctx}
              onchange={(e) => setBudget(c.id, e.currentTarget.value)}
            >
              {#each budgetChoices(c.ctx, c.budget) as o (o.value)}
                <option
                  value={o.value}
                  selected={o.value === (c.budget && c.budget > 0 ? String(c.budget) : '')}
                  >{o.label}</option
                >
              {/each}
            </select>
          </span>
        {/each}
      </div>
    {/if}
  </div>

  {#if formErr}
    <p class="pkf-err">{formErr}</p>
  {/if}

  <div class="pkf-foot">
    <button class="dlg-btn" type="button" onclick={onCancel}>{cancelLabel}</button>
    <button
      class="dlg-btn primary"
      type="button"
      onclick={save}
      disabled={!effectiveId || !apiKey.trim()}
    >
      {submitLabel || (editing ? '保存' : '添加')}
    </button>
  </div>
</div>

<style>
  /* 容器**不是色块**：裸 label + 独立控件，对齐群机器人 `.fld`。 */
  .pkf {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .pkf-row {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 1.4fr);
    gap: 8px;
  }
  .pkf-fld {
    display: flex;
    flex-direction: column;
    gap: 4px;
    min-width: 0;
  }
  .pkf-label {
    font-size: 11px;
    font-weight: 500;
    color: var(--color-text-muted);
  }
  /* ── 模型多选下拉 ── */
  /* 框本身就是输入框外观：chip 和光标都在里面，点框任意处聚焦输入。 */
  .pkf-combo {
    position: relative;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px;
    box-sizing: border-box;
    min-height: 36px;
    padding: 4px 6px;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-md);
    background: var(--color-surface-sunken);
    cursor: text;
    transition: border-color var(--transition-fast);
  }
  .pkf-combo:focus-within {
    border-color: var(--color-primary);
  }
  .pkf-combo-input {
    flex: 1 1 70px;
    min-width: 70px;
    height: 24px;
    padding: 0 2px;
    border: none;
    background: transparent;
    color: var(--color-text);
    font-size: 12.5px;
    font-family: inherit;
    outline: none;
    /* 全局 `:focus-visible` 那枚 focus-ring box-shadow 会画在输入区内侧、和外框的焦点色叠成两层圈
       ⇒ 内层不画焦点视觉，高亮只落在 `.pkf-combo:focus-within` 的外框上。 */
    box-shadow: none;
  }
  .pkf-combo-input:focus,
  .pkf-combo-input:focus-visible {
    border: none;
    box-shadow: none;
    outline: none;
  }
  .pkf-combo-input::placeholder {
    color: var(--color-text-muted);
  }
  .pkf-tag {
    display: inline-flex;
    align-items: center;
    gap: 2px;
    max-width: 100%;
    height: 22px;
    padding: 0 2px 0 7px;
    border: 1px solid var(--color-border-weak);
    border-radius: 4px;
    background: var(--color-surface);
    font-family: var(--font-mono);
    font-size: 10.5px;
    color: var(--color-text);
  }
  .pkf-tag-id {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .pkf-tag-x {
    flex: 0 0 auto;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 16px;
    height: 16px;
    padding: 0;
    border: none;
    border-radius: 3px;
    background: transparent;
    color: var(--color-text-muted);
    cursor: pointer;
  }
  .pkf-tag-x:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .pkf-menu {
    position: absolute;
    z-index: 5;
    top: calc(100% + 4px);
    right: 0;
    left: 0;
    max-height: 220px;
    overflow-y: auto;
    padding: 4px;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-md);
    background: var(--color-surface-raised);
    box-shadow: var(--shadow-popover);
  }
  .pkf-opt {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 100%;
    padding: 5px 8px;
    border: none;
    border-radius: 5px;
    background: transparent;
    color: var(--color-text-secondary);
    font: inherit;
    text-align: left;
    cursor: pointer;
  }
  .pkf-opt:hover,
  .pkf-opt.active {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .pkf-opt.on {
    color: var(--color-text);
  }
  .pkf-opt-check {
    display: inline-flex;
    color: var(--color-primary);
  }
  .pkf-opt-id {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    font-family: var(--font-mono);
    font-size: 11.5px;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .pkf-opt-meta {
    flex: 0 0 auto;
    font-size: 10px;
    color: var(--color-text-muted);
    font-variant-numeric: tabular-nums;
  }
    .pkf-input {
    width: 100%;
    box-sizing: border-box;
    height: 36px;
    padding: 0 10px;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-md);
    background: var(--color-surface-sunken);
    color: var(--color-text);
    font-size: 12.5px;
    font-family: inherit;
    outline: none;
    transition: border-color var(--transition-fast);
  }
  .pkf-input:focus {
    border-color: var(--color-primary);
  }
  .pkf-input::placeholder {
    color: var(--color-text-muted);
  }

  /* ── 模型 chips ── */
  .pkf-chips {
    display: flex;
    flex-direction: column;
    gap: 4px;
    margin-top: 2px;
  }
  /* 一行 = 五格：模型名（吃掉剩余）/ 读图 / 窗口 / 输出 / 预算。
     ⚠️ 后四格宽度写死，表头才能和每行对齐（`auto` 会各算各的）。 */
  .pkf-chip,
  .pkf-chip-head {
    display: grid;
    grid-template-columns: 1fr 46px 68px 60px 100px;
    align-items: center;
    gap: 8px;
  }
  .pkf-chip {
    padding: 3px 6px 3px 8px;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-sm);
    background: var(--color-surface-sunken);
    font-size: 11.5px;
    color: var(--color-text-secondary);
  }
  /* 列头：只有文字，不画边框（padding 跟 chip 一样，格子才落在同一条竖线上） */
  .pkf-chip-head {
    padding: 0 6px 0 8px;
    font-size: 9.5px;
    color: var(--color-text-muted);
    white-space: nowrap;
  }
  .pkf-chip-head .num {
    padding-right: 6px;
    text-align: right;
  }
  .pkf-chip-id {
    min-width: 0;
    overflow: hidden;
    font-family: var(--font-mono);
    font-size: 11px;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--color-text);
  }
  .pkf-chip-vision {
    justify-self: start;
    display: inline-flex;
    align-items: center;
    gap: 3px;
    font-size: 10.5px;
    color: var(--color-text-muted);
    cursor: pointer;
  }
  .pkf-chip-vision input[type='checkbox'] {
    width: 12px;
    height: 12px;
    accent-color: var(--color-primary);
    cursor: pointer;
  }
  .pkf-chip-ctx {
    width: 100%;
    min-width: 0;
    padding: 2px 6px;
    font-size: 10px;
    text-align: right;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-sm);
    background: var(--color-surface);
    color: var(--color-text);
    font-variant-numeric: tabular-nums;
  }
  /* 预算格是下拉（成本档位），不是输入框：左对齐、给浏览器那枚箭头留位置。 */
  .pkf-chip-sel {
    text-align: left;
    padding-right: 1px;
    cursor: pointer;
  }
  .pkf-chip-sel:disabled {
    color: var(--color-text-muted);
    cursor: default;
  }
  .pkf-chip-ctx:focus {
    border-color: var(--color-primary);
    outline: none;
  }
  /* 没填 = 保存会被拦住，框子先红起来，不用等报错才发现是哪一行。 */
  .pkf-chip-ctx.miss {
    border-color: var(--color-danger);
  }

  .pkf-err {
    margin: 0;
    font-size: 11.5px;
    line-height: 1.6;
    color: var(--color-danger);
    word-break: break-word;
  }

  .pkf-foot {
    display: flex;
    justify-content: flex-end;
    gap: 6px;
  }
</style>
