<script lang="ts">
  // 定时任务配置**弹窗**：hub 的「定时任务」tab 里点「新建」或卡片右上角图标弹出。
  //
  // 跟对话创建（`schedule_create` 工具）是同一套落盘出口（后端 `schedules::create / update`），
  // 所以两边的默认值 / 校验 / 人话回执说的是同一件事。
  //
  // ⚠️ 身份（连接）**创建时锁定**，跟机器人卡片一个口径：一条任务只绑一个连接，
  //    身份 / 工作目录 / 专属会话都跟它走。想换身份 = 新建一条。
  //
  // ⚠️ **目录不让人配**（2026-10-22 用户：「进系统就已经有连接了，那就已经有目录了
  //    （当前连接的目录）」）：`workdir` 留空 ⇒ 后端落到连接的工作目录。
  //    想换目录 = 换连接。
  // ⚠️ **权限档可配**（2026-10-23 用户：三种自动化的权限都可配）：默认权限
  //    （`workdir_write`），见 `AccessSelect` 的三档口径。
  import { onMount } from 'svelte';
  import { activeConnection } from '$lib/stores/app.svelte';
  import { cronSel, closeSchedulePanel } from '$lib/stores/bots.svelte';
  import {
    api,
    type AccessKind,
    type CloudMode,
    type Schedule,
    type ScheduleDraft,
    type ScheduleWhen
  } from '$lib/api/client';
  import { toast } from '$lib/toast.svelte';
  import { pushError } from '$lib/stores/errors.svelte';
  import Icon from '$lib/components/Icon.svelte';
  import TimePicker from '$lib/components/TimePicker.svelte';
  import ClientSelect from '$lib/components/ClientSelect.svelte';
  import ModelSelect from '$lib/components/ModelSelect.svelte';
  import AccessSelect from '$lib/components/AccessSelect.svelte';

  // 表单里的节奏：四件套全都有值（空着的也填上默认），省得每个输入框都要判 undefined。
  type When = {
    kind: ScheduleWhen['kind'];
    at: string;
    days: number[];
    day_of_month: number;
    every_minutes: number;
  };
  type Draft = ScheduleDraft & { id: string | null; enabled: boolean; when: When };

  const KINDS = [
    { v: 'daily', label: '每天' },
    { v: 'weekly', label: '每周' },
    { v: 'monthly', label: '每月' },
    { v: 'interval', label: '每隔' }
  ] as const;
  const CN_DAY = ['一', '二', '三', '四', '五', '六', '日'];
  const TIME_RE = /^([01]\d|2[0-3]):[0-5]\d$/;

  let draft = $state<Draft | null>(null);
  let saveErr = $state('');
  let busy = $state(false);
  let runBusy = $state(false);

  /// 后端存的时间兜底成 `HH:MM`：控件只产出这种格式，坏值一律按 09:00 算。
  function normAt(s?: string | null): string {
    const m = /^(\d{1,2}):(\d{1,2})$/.exec((s ?? '').trim());
    if (!m) return '09:00';
    const h = Math.min(23, Number(m[1]));
    const mi = Math.min(59, Number(m[2]));
    return `${String(h).padStart(2, '0')}:${String(mi).padStart(2, '0')}`;
  }

  function fromApi(w: ScheduleWhen): When {
    return {
      kind: w.kind,
      at: normAt(w.at),
      days: w.days?.length ? [...w.days].sort((a, b) => a - b) : [1],
      day_of_month: w.day_of_month || 1,
      every_minutes: w.every_minutes || 30
    };
  }

  // 只送这条节奏用得上的字段 —— 后端 `When::validate` 会拿 daily 的 days 当噪音，
  // 送全了不报错但也没意义，干脆按 kind 剪干净。
  function toApi(w: When): ScheduleWhen {
    const at = w.at.trim();
    switch (w.kind) {
      case 'daily':
        return { kind: 'daily', at };
      case 'weekly':
        return { kind: 'weekly', at, days: [...w.days].sort((a, b) => a - b) };
      case 'monthly':
        return { kind: 'monthly', at, day_of_month: w.day_of_month };
      case 'interval':
        return { kind: 'interval', every_minutes: w.every_minutes };
    }
  }

  onMount(() => {
    void load();
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  });

  async function load() {
    if (cronSel.creating) {
      draft = {
        id: null,
        connection: activeConnection.name ?? '',
        title: '',
        prompt: '',
        // 客户端：默认内置助手（跟后端 `Job.client = None` 一个意思）。
        client: 'assistant',
        // 权限：默认权限（跟后端 `Access::default()` 一个意思）。
        access: 'workdir_write',
        // 云端写权限：跟随会话；要收紧 / 放开再显式选，受控档没有回复人（docs/36 C7）。
        cloud_access: null,
        // 模型：先留空，`ModelSelect` 挂载后用「当前真在用的那一条」补成具体值（2026-10-24：产品上没有默认模型）。
        provider: '',
        model: '',
        when: { kind: 'daily', at: '09:00', days: [1], day_of_month: 1, every_minutes: 30 },
        weekdays_only: false,
        enabled: true
      };
      return;
    }
    try {
      const r = await api.schedules();
      const j: Schedule | undefined = r.items.find((x) => x.id === cronSel.id);
      if (!j) {
        // 刚在别处被删了（或 id 过期）—— 关掉弹窗，别留一个空壳
        pushError('ui', '这条定时任务已经不存在了');
        closeSchedulePanel();
        return;
      }
      draft = {
        id: j.id,
        connection: j.connection,
        title: j.title,
        prompt: j.prompt,
        client: j.client ?? 'assistant',
        // 权限：老任务没存过这个字段（后端 serde 默认 `workdir_write`）⇒ 前端同口径回落。
        access: j.access ?? 'workdir_write',
        cloud_access: j.cloud_access ?? null,
        provider: j.provider ?? '',
        model: j.model ?? '',
        when: fromApi(j.when),
        weekdays_only: j.weekdays_only,
        enabled: j.enabled
      };
    } catch (e) {
      // 拉不到就没法编辑（弹窗体是 `{#if draft}`，draft 空 = 什么都不显示）⇒ 直接关掉 + 说一声。
      pushError('ui', `打不开这条定时任务：${e instanceof Error ? e.message : String(e)}`);
      closeSchedulePanel();
    }
  }

  function setKind(k: When['kind']) {
    if (draft) draft.when = { ...draft.when, kind: k };
  }

  function toggleDay(d: number) {
    if (!draft) return;
    const set = new Set(draft.when.days);
    if (set.has(d)) set.delete(d);
    else set.add(d);
    draft.when = { ...draft.when, days: [...set].sort((a, b) => a - b) };
  }

  function validate(): string {
    if (!draft) return '';
    if (!draft.title.trim()) return '标题不能为空。';
    if (!draft.prompt.trim()) return '指令不能为空。';
    if (!draft.connection.trim()) return '还没有员工：先在左下角选一个员工。';
    const w = draft.when;
    if (w.kind !== 'interval' && !TIME_RE.test(w.at.trim())) {
      return '时间写成 09:00 这种，24 小时制。';
    }
    if (w.kind === 'weekly' && w.days.length === 0) return '每周几跑？至少选一天。';
    if (w.kind === 'monthly' && !(w.day_of_month >= 1 && w.day_of_month <= 31)) return '几号？1-31。';
    if (w.kind === 'interval' && !(w.every_minutes >= 5)) {
      return '间隔至少 5 分钟。';
    }
    return '';
  }

  async function save() {
    if (!draft || busy) return;
    const bad = validate();
    if (bad) {
      saveErr = bad;
      return;
    }
    saveErr = '';
    busy = true;
    const body: ScheduleDraft = {
      connection: draft.connection.trim(),
      title: draft.title.trim(),
      prompt: draft.prompt.trim(),
      // 客户端：内置助手就送 null（跟后端 `Job.client = None` 一个意思，配置文件里不写这行）。
      // ⚠️ 只有**新建**认它；改的时候后端保持原样（客户端跟着会话走）。
      client: draft.client && draft.client !== 'assistant' ? draft.client : null,
      // 权限档：三种自动化都可配（2026-10-23）。新建不送 ⇒ 后端按默认权限落；
      // 改的时候不送 = 保持原样，送了 = 整份覆盖。
      access: draft.access ?? null,
      // 云端写权限：不送 = 跟随会话，只有只读 / 放开两档（docs/36 C7）。
      cloud_access: draft.cloud_access ?? null,
      // 模型：**成对落**（`ModelSelect` 挂上就用当前在用的那条补具体值）。
      // 两项都空只会是「名单没拉到 / 用的是外部 CLI」⇒ 送 null，后端保持原样。
      provider: draft.provider?.trim() || null,
      model: draft.model?.trim() || null,
      // 目录**不送**：新建时后端落到连接的工作目录，改的时候保持原样。
      when: toApi(draft.when),
      weekdays_only: draft.weekdays_only
    };
    try {
      if (draft.id) await api.updateSchedule({ ...body, id: draft.id, enabled: draft.enabled });
      else await api.createSchedule(body);
      toast('ok', draft.id ? '已保存' : '已创建');
      closeSchedulePanel();
    } catch (e) {
      saveErr = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
    }
  }

  async function runNow() {
    if (!draft?.id || runBusy) return;
    runBusy = true;
    saveErr = '';
    try {
      await api.runSchedule(draft.id);
      toast('ok', '已排上，30 秒内开始');
    } catch (e) {
      saveErr = e instanceof Error ? e.message : String(e);
    } finally {
      runBusy = false;
    }
  }

  function onKey(e: KeyboardEvent) {
    if (e.key === 'Escape') closeSchedulePanel();
  }

  const headTitle = $derived(
    draft?.id ? draft.title.trim() || '定时任务' : '新建定时任务'
  );
</script>

{#if draft}
  <div
    class="mask pj-in-fade"
    role="presentation"
    onclick={(e) => {
      if (e.target === e.currentTarget) closeSchedulePanel();
    }}
  >
    <div class="card pj-in-modal" role="dialog" aria-modal="true" aria-label="定时任务配置">
      <div class="head">
        <strong>{headTitle}</strong>
        <span class="spacer"></span>
        <button class="ghost" onclick={closeSchedulePanel} title="关闭" aria-label="关闭">
          <Icon name="close" size={15} />
        </button>
      </div>

      <div class="body">
        <!-- 任务本体 -->
        <div class="sec">
          <label class="fld">
            <span>标题</span>
            <input autocapitalize="off" autocorrect="off" bind:value={draft.title} placeholder="每周一巡检 demo 项目" spellcheck="false" />
          </label>
          <label class="fld">
            <span>指令</span>
            <textarea autocapitalize="off"
              bind:value={draft.prompt}
              rows="4"
              placeholder="每次触发时喂给助手的整句话：看哪个目录、干什么、结果写到哪。"
              spellcheck="false"
            ></textarea>
          </label>
          <!-- 客户端：跟「无人值守」tab 的卡片同一个选择器。
               ⚠️ **只在创建时能选** —— 它只用来给专属会话落库，之后客户端跟着会话走
               （跟工作台会话同一条规矩），改这里不会把已经在跑的那条会话换一家。 -->
          <!-- ⚠️ 这三项都得用 div 包：`<label>` 会把里面**任意非交互区**的点击转发给
               第一个 labelable 后代（也就是下拉的 trigger 按钮）。下拉展开后那层
               全屏 `.dd-bd` 正好在 label 里 ⇒ 点外面 = 又点开一次，菜单永远关不掉，
               表现就是整个应用像卡死（2026-10-24 用户报）。 -->
          <div class="fld">
            <span>客户端</span>
            <ClientSelect
              value={draft.client ?? 'assistant'}
              disabled={!!draft.id}
              title={draft.id ? '客户端在创建时锁定，不能改' : '这条任务用哪个客户端跑'}
              onchange={(id) => {
                if (draft) draft.client = id;
              }}
            />
          </div>
          <!-- 模型：只对内置助手有意义（外部 CLI 的模型归它自己的配置管）。
               永远是一条**具体**模型（没有「默认模型」这一说），provider + model 成对落。 -->
          {#if (draft.client ?? 'assistant') === 'assistant'}
            <div class="fld">
              <span>模型</span>
              <ModelSelect
                provider={draft.provider ?? ''}
                model={draft.model ?? ''}
                onchange={(p, m) => {
                  if (draft) {
                    draft.provider = p;
                    draft.model = m;
                  }
                }}
              />
            </div>
          {/if}
          <!-- 权限档：2026-10-23 用户拍板「三种自动化都可配」。默认权限 = 目录内读写，
               敏感文件 / 目录外 / 删东西 / 丢改动要授权 —— 而定时任务没人守着 ⇒ 那一步会被拒。 -->
          <div class="fld">
            <span>权限</span>
            <AccessSelect
              value={draft.access ?? 'workdir_write'}
              onchange={(v) => {
                if (draft) draft.access = v;
              }}
            />
          </div>
          <!-- 云端写权限（docs/36 C7）：定时任务没人回门阀卡 ⇒ 只有只读 / 放开两档。
               「跟随会话」是兼容老配置的默认；会话若是受控档，需要审核的写到点直接拒。 -->
          <div class="fld">
            <span>云端写权限</span>
            <select
              value={draft.cloud_access ?? ''}
              onchange={(e) => {
                if (!draft) return;
                const v = e.currentTarget.value;
                draft.cloud_access = v ? (v as CloudMode) : null;
              }}
            >
              <option value="">跟随会话（受控写会被拒）</option>
              <option value="read_only">只读（不写云端）</option>
              <option value="open">放开（云端写不拦）</option>
            </select>
          </div>
        </div>

        <!-- 节奏 -->
        <div class="sec">
          <h5>节奏</h5>
          <div class="seg" role="group" aria-label="节奏">
            {#each KINDS as k (k.v)}
              <button class:on={draft.when.kind === k.v} onclick={() => setKind(k.v)}>{k.label}</button>
            {/each}
          </div>

          {#if draft.when.kind === 'weekly'}
            <div class="days">
              {#each CN_DAY as cn, i (cn)}
                <button
                  class:on={draft.when.days.includes(i + 1)}
                  onclick={() => toggleDay(i + 1)}
                  aria-pressed={draft.when.days.includes(i + 1)}
                >
                  {cn}
                </button>
              {/each}
            </div>
          {:else if draft.when.kind === 'monthly'}
            <label class="fld row">
              <span>几号</span>
              <input class="num" type="number" min="1" max="31" bind:value={draft.when.day_of_month} />
              <span class="dim">号，没这天就取月末</span>
            </label>
          {:else if draft.when.kind === 'interval'}
            <label class="fld row">
              <span>每隔</span>
              <input class="num" type="number" min="5" bind:value={draft.when.every_minutes} />
              <span class="dim">分钟，至少 5</span>
            </label>
          {/if}

          {#if draft.when.kind !== 'interval'}
            <div class="fld row">
              <span>时间</span>
              <TimePicker
                value={draft.when.at}
                onchange={(v) => {
                  if (draft) draft.when = { ...draft.when, at: v };
                }}
              />
              <label class="chk">
                <input type="checkbox" bind:checked={draft.weekdays_only} />
                <span>只工作日</span>
              </label>
            </div>
          {/if}
        </div>

        {#if saveErr}
          <p class="err">{saveErr}</p>
        {/if}
      </div>

      <!-- 底部操作条：spacer 放**最前**，后面的按钮一律贴右（2026-10-22 用户：
           所有弹窗的底部操作按钮都靠右）。删除已挪到卡片底栏，这里只剩试跑 + 保存。 -->
      <div class="foot">
        <span class="spacer"></span>
        {#if draft.id}
          <button class="lite" disabled={runBusy} onclick={() => void runNow()}>
            {runBusy ? '排上…' : '试跑一次'}
          </button>
        {/if}
        <button class="save" disabled={busy} onclick={() => void save()}>
          {busy ? '保存中…' : '保存'}
        </button>
      </div>
    </div>
  </div>
{/if}

<style>
  /* 弹窗口径跟 BotConfigPanel 一致（遮罩 / 居中卡 / z-index 1100）。
     ⚠️ 别加 backdrop-filter —— WKWebView 里开下拉必卡死。 */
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
  .card {
    display: flex;
    flex-direction: column;
    width: 100%;
    max-width: 520px;
    max-height: 82vh;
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
    gap: 10px;
    height: 46px;
    padding: 0 12px 0 16px;
    border-bottom: 1px solid var(--color-border-weak);
    font-size: 13px;
    color: var(--color-text);
  }
  .head strong {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-weight: 600;
  }
  .spacer {
    flex: 1;
  }
  .body {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 14px 16px 16px;
    display: flex;
    flex-direction: column;
    gap: 16px;
  }
  .sec {
    display: flex;
    flex-direction: column;
    gap: 9px;
  }
  .sec h5 {
    margin: 0;
    font-size: 11px;
    font-weight: 600;
    letter-spacing: 0.04em;
    color: var(--color-text-muted);
  }
  .fld {
    display: flex;
    flex-direction: column;
    gap: 5px;
    font-size: 11.5px;
    color: var(--color-text-muted);
  }
  .fld.row {
    flex-direction: row;
    align-items: center;
    gap: 8px;
  }
  /* 输入框镜像全局 36px 表单控件（同 Dropdown/PasswordInput/ClientSelect），
     textarea 保留内边距款（多行，不定高） */
  .fld input,
  .fld select,
  .fld textarea {
    width: 100%;
    box-sizing: border-box;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-md);
    background: var(--color-surface-sunken);
    color: var(--color-text);
    font-size: 12.5px;
    font-family: inherit;
    outline: none;
    resize: vertical;
  }
  .fld input,
  .fld select {
    height: 36px;
    padding: 0 10px;
  }
  .fld textarea {
    padding: 7px 9px;
  }
  .fld input:focus,
  .fld textarea:focus {
    border-color: var(--color-primary);
  }
  .fld.row input {
    width: auto;
  }
  .num {
    width: 68px !important;
    font-variant-numeric: tabular-nums;
  }
  .dim {
    font-size: 11px;
    color: var(--color-text-muted);
  }
  .err {
    margin: 0;
    font-size: 11.5px;
    line-height: 1.6;
    color: var(--color-danger);
    word-break: break-all;
  }

  /* 分段控件：节奏 */
  .seg {
    display: inline-flex;
    padding: 2px;
    border: 1px solid var(--color-border-weak);
    border-radius: 7px;
    background: var(--color-surface-sunken);
  }
  .seg button {
    flex: 1;
    padding: 4px 12px;
    border: none;
    border-radius: 5px;
    background: transparent;
    color: var(--color-text-muted);
    font-size: 12px;
    cursor: pointer;
    transition:
      background var(--transition-fast),
      color var(--transition-fast);
  }
  .seg button:hover {
    color: var(--color-text);
  }
  .seg button.on {
    background: var(--color-surface);
    color: var(--color-text);
    font-weight: 600;
    box-shadow: 0 1px 2px rgb(0 0 0 / 0.12);
  }

  /* 周几：7 个小方块 */
  .days {
    display: flex;
    gap: 4px;
  }
  .days button {
    width: 30px;
    height: 28px;
    border: 1px solid var(--color-border-weak);
    border-radius: 6px;
    background: var(--color-surface-sunken);
    color: var(--color-text-muted);
    font-size: 12px;
    cursor: pointer;
    transition:
      background var(--transition-fast),
      color var(--transition-fast),
      border-color var(--transition-fast);
  }
  .days button:hover {
    color: var(--color-text);
  }
  .days button.on {
    border-color: var(--color-primary);
    background: var(--color-primary);
    color: var(--color-on-primary);
    font-weight: 600;
  }

  .chk {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: 11.5px;
    color: var(--color-text-muted);
    cursor: pointer;
  }
  .chk input {
    width: auto;
    margin: 0;
    accent-color: var(--color-primary);
  }

  .foot {
    flex: 0 0 auto;
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 10px 14px;
    border-top: 1px solid var(--color-border-weak);
    background: var(--color-surface-sunken);
  }
  .ghost {
    flex: none;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 26px;
    height: 26px;
    padding: 0;
    border: none;
    border-radius: 6px;
    background: transparent;
    color: var(--color-text-muted);
    cursor: pointer;
    transition:
      background var(--transition-fast),
      color var(--transition-fast);
  }
  .ghost:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .save {
    flex: 0 0 auto;
    height: 30px;
    padding: 0 14px;
    border: none;
    border-radius: 6px;
    background: var(--color-primary);
    color: var(--color-on-primary);
    font-size: 12px;
    font-weight: 600;
    cursor: pointer;
    transition: background var(--transition-fast);
  }
  .save:hover:not(:disabled) {
    background: var(--color-primary-strong);
  }
  .save:disabled {
    opacity: 0.6;
    cursor: default;
  }
  .lite {
    flex: 0 0 auto;
    height: 30px;
    padding: 0 12px;
    border: 1px solid var(--color-border);
    border-radius: 6px;
    background: transparent;
    color: var(--color-text-muted);
    font-size: 12px;
    cursor: pointer;
  }
  .lite:hover:not(:disabled) {
    color: var(--color-text);
    border-color: var(--color-text-muted);
  }
  .lite:disabled {
    opacity: 0.6;
    cursor: default;
  }
</style>
