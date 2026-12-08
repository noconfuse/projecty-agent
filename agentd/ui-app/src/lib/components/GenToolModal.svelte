<script lang="ts">
  // 生图 / 生视频工具的配置弹窗（技能·工具页点卡片进来）。
  //
  // 口径（2026-11-16 用户拍板）：
  //   ① **不复用**对话 provider 的 key —— api_key / host 段内自填，两边各自独立；
  //   ② 模型 id **手填**（探测端点不报模型类型，拉回来的名单分不出哪些是生图/生视频，
  //      没有可靠的过滤逻辑 —— 与其端一锅生熟混杂的名单让人挑，不如直接填 id）；
  //      回车 / 失焦添加，chip 可移除；
  //   ③ 「测试」收**表单值**（没保存也能测）：生图真生成一张、生视频提交即验，
  //      能用的标记已验证（保存时落进 verified_models）。
  //
  // ⚠️ 保存走 `PUT /api/config`（**整份**替换）：编辑的是 `cfg.data` 的一份深拷贝，
  //    点「保存」才写回 + 落盘；「取消」直接丢。
  import { cfg } from '$lib/stores/app.svelte';
  import { api } from '$lib/api/client';
  import Icon from '$lib/components/Icon.svelte';
  import PasswordInput from '$lib/components/PasswordInput.svelte';
  import Dropdown from '$lib/components/Dropdown.svelte';

  type GenToolKey = 'image_gen' | 'video_gen';

  let {
    tool,
    onclose
  }: {
    tool: GenToolKey;
    onclose: () => void;
  } = $props();

  const LABEL = tool === 'image_gen' ? '生图 / 改图' : '生视频';

  // 服务商预设：选一个就带上它的默认 Base URL 和后端协议族。
  // 配置里仍只存 protocol + host —— 预设是 UI 侧的便捷入口，不是新的配置字段；
  // 没有单独的「自定义」项：选中任意预设后 Base URL 可直接改，已存的非默认地址按协议认回预设。
  type GenPreset = {
    id: string;
    label: string;
    protocol: string;
    defaultHost: string;
    hostPh: string;
  };
  const PRESETS: Record<GenToolKey, GenPreset[]> = {
    image_gen: [
      { id: 'openai', label: 'OpenAI 官方', protocol: 'openai', defaultHost: 'https://api.openai.com/v1', hostPh: 'https://api.openai.com/v1' },
      { id: 'agnes', label: 'Agnes AI', protocol: 'openai', defaultHost: 'https://apihub.agnes-ai.com/v1', hostPh: 'https://apihub.agnes-ai.com/v1' },
      { id: 'siliconflow', label: '硅基流动', protocol: 'openai', defaultHost: 'https://api.siliconflow.cn/v1', hostPh: 'https://api.siliconflow.cn/v1' },
      { id: 'ark', label: '火山方舟 Seedream', protocol: 'openai', defaultHost: 'https://ark.cn-beijing.volces.com/api/v3', hostPh: 'https://ark.cn-beijing.volces.com/api/v3' },
      { id: 'dashscope', label: '阿里百炼（通义万相）', protocol: 'dashscope', defaultHost: 'https://dashscope.aliyuncs.com', hostPh: 'https://dashscope.aliyuncs.com' }
    ],
    video_gen: [
      { id: 'openai', label: 'OpenAI Sora', protocol: 'openai', defaultHost: 'https://api.openai.com/v1', hostPh: 'https://api.openai.com/v1' },
      { id: 'agnes', label: 'Agnes AI', protocol: 'openai', defaultHost: 'https://apihub.agnes-ai.com/v1', hostPh: 'https://apihub.agnes-ai.com/v1' },
      { id: 'dashscope', label: '阿里百炼（通义万相）', protocol: 'dashscope', defaultHost: 'https://dashscope.aliyuncs.com', hostPh: 'https://dashscope.aliyuncs.com' },
      { id: 'minimax', label: 'MiniMax 海螺', protocol: 'minimax', defaultHost: 'https://api.minimax.io', hostPh: 'https://api.minimax.io' },
      { id: 'siliconflow', label: '硅基流动', protocol: 'siliconflow', defaultHost: 'https://api.siliconflow.cn/v1', hostPh: 'https://api.siliconflow.cn/v1' },
      { id: 'ark', label: '火山方舟 Seedance', protocol: 'ark', defaultHost: 'https://ark.cn-beijing.volces.com/api/v3', hostPh: 'https://ark.cn-beijing.volces.com/api/v3' }
    ]
  };
  const presetOf = (id: string) => PRESETS[tool].find((p) => p.id === id);

  function clone<T>(v: T): T {
    return JSON.parse(JSON.stringify(v)) as T;
  }

  /// 编辑中的段（深拷贝）。可空字段先补成字符串 —— `bind` 要 `string`。
  type GenSeg = {
    enabled: boolean;
    protocol: string;
    api_key: string;
    host: string;
    models: string[];
    verified_models: string[];
  };
  function initialState(kind: GenToolKey): { seg: GenSeg; presetId: string } {
    const raw = cfg.data!.assistant[kind] ?? {};
    const savedProtocol = raw.protocol ?? 'openai';
    const savedHost = (raw.host ?? '').trim();
    const sameProtocol = PRESETS[kind].find((p) => p.protocol === savedProtocol);
    const matched = savedHost
      ? PRESETS[kind].find((p) => p.defaultHost === savedHost && p.protocol === savedProtocol)
      : undefined;
    return {
      seg: {
        enabled: raw.enabled ?? true,
        protocol: savedProtocol,
        api_key: raw.api_key ?? '',
        // 自定义地址原样留着（选中预设只改 protocol，不覆盖用户输入）。
        host: savedHost || matched?.defaultHost || sameProtocol?.defaultHost || '',
        models: raw.models ?? [],
        verified_models: raw.verified_models ?? []
      },
      // 认不出预设就落到同协议的第一个具名项；host 仍是用户存的地址。
      presetId: matched?.id ?? sameProtocol?.id ?? PRESETS[kind][0].id
    };
  }
  // svelte-ignore state_referenced_locally
  const initial = initialState(tool);
  let seg = $state<GenSeg>(initial.seg);
  let presetId = $state(initial.presetId);

  let newModel = $state('');
  let testing = $state(false);
  let results = $state<{ available: string[]; unavailable: Record<string, string> } | null>(null);
  let busy = $state(false);

  const ready = $derived(
    (seg.api_key ?? '').trim() !== '' && (seg.host ?? '').trim() !== ''
  );

  const presetOpts = $derived(PRESETS[tool].map((p) => ({ value: p.id, label: p.label })));
  const hostPh = $derived(presetOf(presetId)?.hostPh ?? 'https://…/v1');

  function addModel() {
    const id = newModel.trim();
    if (!id || seg.models.includes(id)) {
      newModel = '';
      return;
    }
    seg.models = [...seg.models, id];
    newModel = '';
  }

  function removeModel(id: string) {
    seg.models = seg.models.filter((m) => m !== id);
    seg.verified_models = seg.verified_models.filter((m) => m !== id);
  }

  /** 实测每个选中的模型：生图真生成一张，生视频提交即验（不等出片）。收表单值。 */
  async function test() {
    if (testing || !ready || !seg.models.length) return;
    testing = true;
    try {
      const r =
        tool === 'image_gen'
          ? await api.assistantTestImageGen(seg.api_key, seg.host, seg.models, seg.protocol)
          : await api.assistantTestVideoGen(seg.api_key, seg.host, seg.models, seg.protocol);
      results = { available: r.available, unavailable: r.unavailable };
      seg.verified_models = r.available;
    } catch (e) {
      results = { available: [], unavailable: { __error__: e instanceof Error ? e.message : String(e) } };
    } finally {
      testing = false;
    }
  }

  async function save() {
    if (busy) return;
    busy = true;
    try {
      // 写回配置整份落盘；本地缓存同步（跟设置弹窗的 persistDraft 同一口径）。
      const body = clone(cfg.data!);
      body.assistant[tool] = clone(seg);
      await api.putConfig(body);
      cfg.data = body;
      onclose();
    } finally {
      busy = false;
    }
  }
</script>

<div
  class="backdrop pj-in-fade"
  role="presentation"
  onclick={(e) => {
    if (e.target === e.currentTarget) onclose();
  }}
>
  <div class="modal pj-in-modal" role="dialog" aria-modal="true" aria-labelledby="gen-tool-title">
    <div class="modal-head">
      <h2 id="gen-tool-title">{LABEL}</h2>
      <button class="close" onclick={onclose} aria-label="关闭">
        <Icon name="close" size={15} />
      </button>
    </div>

    <div class="modal-body">
      <div class="fld">
        <span class="fld-label">服务商</span>
        <Dropdown
          value={presetId}
          options={presetOpts}
          onpick={(v) => {
            if (v === presetId) return;
            const p = presetOf(v);
            if (!p) return;
            presetId = v;
            seg.protocol = p.protocol;
            if (p.defaultHost) seg.host = p.defaultHost;
            results = null;
          }}
        />
      </div>

      <div class="fld-row">
        <div class="fld">
          <span class="fld-label">Base URL</span>
          <input
            bind:value={seg.host}
            placeholder={hostPh}
            title={seg.protocol === 'dashscope' || seg.protocol === 'minimax'
              ? '选服务商会自动填默认地址，这里填站点根，不带版本段'
              : '选服务商会填默认地址，改过的会保留'}
            spellcheck="false"
            autocapitalize="off"
            autocorrect="off"
          />
        </div>
        <div class="fld">
          <span class="fld-label">API Key</span>
          <PasswordInput bind:value={seg.api_key} label="API Key" placeholder="sk-…" />
        </div>
      </div>

      <!-- 模型 id 手填：回车 / 失焦添加成 chip；实测能用的带绿色小勾 -->
      <div class="fld">
        <span class="fld-label">模型</span>
        <div class="models">
          {#each seg.models as m (m)}
            {@const isOk = seg.verified_models.includes(m)}
            {@const bad = results?.unavailable?.[m]}
            <span class="tag" class:ok={isOk} class:bad={!!bad}>
              {#if isOk}<Icon name="check" size={10} />{/if}
              <span class="tag-id" title={bad ? `实测不可用：${bad}` : m}>{m}</span>
              <button
                class="tag-x"
                type="button"
                tabindex="-1"
                aria-label="移除 {m}"
                onclick={() => removeModel(m)}
              >
                <Icon name="close" size={10} />
              </button>
            </span>
          {/each}
          <input
            class="model-input"
            bind:value={newModel}
            placeholder="模型 id"
            spellcheck="false"
            autocapitalize="off"
            autocorrect="off"
            onkeydown={(e) => {
              if (e.key === 'Enter') {
                e.preventDefault();
                addModel();
              }
            }}
            onblur={() => newModel.trim() && addModel()}
          />
        </div>
      </div>

      {#if results?.unavailable?.__error__}
        <div class="err">{results.unavailable.__error__}</div>
      {/if}
    </div>

    <div class="modal-foot">
      <button
        type="button"
        class="dlg-btn"
        onclick={() => void test()}
        disabled={testing || !seg.models.length || !ready}
        title={ready
          ? tool === 'image_gen'
            ? '真生成一张（小额计费）'
            : '提交一个最短任务即算通过（不等出片）'
          : '先把 key / URL 配齐'}
      >
        {testing ? '测试中…' : '测试'}
      </button>
      <span class="foot-sp"></span>
      <button type="button" class="dlg-btn" onclick={onclose}>取消</button>
      <button type="button" class="dlg-btn primary" onclick={() => void save()} disabled={busy}>
        {busy ? '保存中…' : '保存'}
      </button>
    </div>
  </div>
</div>

<style>
  .backdrop {
    position: fixed;
    inset: 0;
    z-index: 1000;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 24px;
    background: var(--color-scrim);
  }
  .modal {
    display: flex;
    flex-direction: column;
    width: 100%;
    max-width: 520px;
    max-height: calc(100vh - 48px);
    border: 1px solid var(--color-border);
    border-radius: var(--radius-lg);
    background: var(--color-surface);
    box-shadow: var(--shadow-modal);
  }
  .modal-head {
    flex: none;
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 14px 18px;
    border-bottom: 1px solid var(--color-border-weak);
  }
  .modal-head h2 {
    margin: 0;
    font-size: 14.5px;
    font-weight: 600;
    color: var(--color-text);
  }
  .close {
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
  .close:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .modal-body {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    gap: 10px;
    padding: 18px;
  }
  /* 字段：裸 label + 独立控件（ProviderKeyForm .pkf-fld 同款）。
     ⚠️ 只选中**直接子级** input —— 模型区的 tag 输入也在 .fld 里，不能吃这套外观。 */
  .fld-row {
    display: grid;
    /* 两列等宽：Base URL 和 API Key 都是长内容字段，没有谁该占更多（大模型配置那边的
       1fr:1.4fr 是「提供方下拉 + URL」的组合，那边下拉天生短 —— 不照搬）。 */
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
    gap: 8px;
  }
  .fld {
    display: flex;
    flex-direction: column;
    gap: 4px;
    min-width: 0;
  }
  .fld-label {
    font-size: 11px;
    font-weight: 500;
    color: var(--color-text-muted);
  }
  .fld > input {
    height: 36px;
    padding: 0 10px;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-md);
    background: var(--color-surface-sunken);
    color: var(--color-text);
    font-size: 12.5px;
    outline: none;
    transition: border-color var(--transition-fast);
  }
  .fld > input:focus {
    border-color: var(--color-primary);
  }
  /* 模型 id：chip 行内联着填，回车 / 失焦加一枚 */
  .models {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 5px;
    box-sizing: border-box;
    min-height: 36px;
    padding: 4px 6px;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-md);
    background: var(--color-surface-sunken);
  }
  .models:focus-within {
    border-color: var(--color-primary);
  }
  .model-input {
    flex: 1 1 90px;
    min-width: 90px;
    height: 24px;
    padding: 0 4px;
    border: none;
    background: transparent;
    color: var(--color-text);
    font-size: 12px;
    font-family: var(--font-mono);
    outline: none;
    box-shadow: none;
  }
  .model-input:focus,
  .model-input:focus-visible {
    border: none;
    box-shadow: none;
    outline: none;
  }
  .model-input::placeholder {
    color: var(--color-text-muted);
    font-family: inherit;
  }
  .tag {
    display: inline-flex;
    align-items: center;
    gap: 3px;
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
  /* 实测能用：只靠绿色小勾区分（跟设置弹窗模型名单同一口径）；不可用红字划线 */
  .tag.ok :global(svg) {
    color: var(--color-success);
  }
  .tag.bad {
    color: var(--color-danger);
    text-decoration: line-through;
  }
  .tag-id {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .tag-x {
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
  .tag-x:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .err {
    margin: 0;
    font-size: 11.5px;
    line-height: 1.6;
    color: var(--color-danger);
    word-break: break-word;
  }
  .modal-foot {
    flex: none;
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 14px 18px;
    border-top: 1px solid var(--color-border-weak);
  }
  .foot-sp {
    flex: 1;
  }
</style>
