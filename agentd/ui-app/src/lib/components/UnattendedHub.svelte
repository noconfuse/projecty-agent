<script lang="ts">
  // 「无人值守」入口：顶栏一枚按钮 + 浮层 = 开关 / 承接会话 / 主动干活清单 / 冷静期。
  //
  // 2026-10-28 用户：「无人值守也单独做一个 icon 入口」—— 它跟任务是一件事的两面：
  //   · 任务那枚看「有哪些活」（状态）
  //   · 这枚看「哪些活让它自己干 + 它现在在不在干」（模式）
  // 分成两枚的价值就是**状态常驻可见**：右下角小点 = 已开启（静音）/ 正在干活（绿点）。
  //
  // ⚠️ 挂载点跟铃铛一一对应、在「任务」左边（顺序：[无人值守][任务][通知]），
  //    浮层互斥靠 `hubs` 统一开关。
  import { activeConnection, isConnected } from '$lib/stores/app.svelte';
  import { threads } from '$lib/stores/chat.svelte';
  import {
    unatt,
    refreshUnattended,
    toggleUnattended,
    setUnattendedThread,
    setUnattendedScope,
    openUnattendedThread,
    resumeUnattended
  } from '$lib/stores/bots.svelte';
  import { hubs, toggleHub, closeHubs } from '$lib/stores/hubs.svelte';
  import type { UnattendedScope } from '$lib/api/client';
  import { SCOPES, SETTLE_OPTIONS, MAX_RUN_OPTIONS, type ScopeKey } from '$lib/unattended';
  import { placeBelow, portal, inPopover } from '$lib/popover';
  import { accessShort } from '$lib/schedule';
  import { pathName } from '$lib/fsPath';
  import Icon from '$lib/components/Icon.svelte';
  import Empty from '$lib/components/Empty.svelte';
  import Dropdown from '$lib/components/Dropdown.svelte';
  import Switch from '$lib/components/Switch.svelte';
  import { toast } from '$lib/toast.svelte';

  let { compact = false }: { compact?: boolean } = $props();

  let btn = $state<HTMLButtonElement | null>(null);
  let menu = $state<HTMLDivElement | null>(null);
  let menuStyle = $state('');

  const open = $derived(hubs.open === 'unattended');

  // 开关 = `Connection.enabled`，承接会话 = 用户挑的**一条普通会话**
  // （`Connection.unattended_thread`）—— 客户端 / 工作目录 / 上文全从那上面读。
  const u = $derived(unatt.items?.find((x) => x.connection === (activeConnection.name ?? '')));
  /// 承接会话此刻在跑 = 它多半正是被无人值守唤醒的那一轮（用户自己发也算，
  /// 所以文案说「正在干活」而不是「正在替你干活」）。
  const busy = $derived(!!u?.thread_id && threads.live[u.thread_id] === 'running');
  /// 整条暂停了（额度用完 / 工作区没信任 / 没登录）—— agentd 已经不挑任务了，等人处理。
  const paused = $derived(u?.paused_reason ?? null);
  /// 上一轮挂了 —— 顶上那颗点变红、浮层里说一句为什么。
  /// ⚠️ 判据是**最后一轮的记录**，不是 `threads.live`：那个只有 running / idle 两态，
  ///    进程退出了就是空，看不出「跑挂了」（2026-10-29 实测 20 轮 failed 界面一片绿）。
  const failed = $derived(!paused && u?.last_status === 'failed');
  /// 正在干活时**不**标红：上一轮失败、这一轮又跑起来了，说明它已经自己缓过来了。
  const bad = $derived(!busy && (!!paused || !!failed));
  /// 总开关的悬停说明：没选承接会话时把「先选会话」顶上去，别只讲开关本身。
  const powerTitle = $derived(
    !u
      ? ''
      : !u.thread_id
        ? '先选一条承接会话'
        : u.enabled
          ? '已开启：定时扫描我的任务，按勾选项主动干活'
          : '手动模式：只提醒，不自动跑'
  );
  /// 云端写档位只读展示（改它在那条会话的输入框底栏）。无人值守不挂门阀：
  /// 只读 / 受控档的写会被跳过，只留本地清单 —— 配置时就得知道，别等跑完才发现。
  const cloudLabel = $derived(
    u?.cloud_mode === 'open' ? '放开' : u?.cloud_mode === 'read_only' ? '只读' : '受控'
  );
  const threadOptions = $derived(
    threads.items.map((t) => ({
      value: t.id,
      label: t.title || '（未命名）',
      hint: t.workdir ? pathName(t.workdir) : ''
    }))
  );


  /// 总开关：没选承接会话就不让开。此时不常驻挂红字（输入框自己红着），
  /// 只在**尝试打开**的那一刻给一句提示。Switch 是受控的，不写回就不会自己翻过去。
  function togglePower(next: boolean) {
    if (!u) return;
    if (next && !u.thread_id) {
      toast('info', '先选一条承接会话');
      return;
    }
    void toggleUnattended(u.connection, next);
  }

  async function saveScope(conn: string, scope: UnattendedScope, key: ScopeKey, value: boolean) {
    await setUnattendedScope(conn, { ...scope, [key]: value });
  }

  async function saveMins(conn: string, scope: UnattendedScope, patch: Partial<UnattendedScope>) {
    for (const v of Object.values(patch)) {
      if (typeof v === 'number' && !Number.isFinite(v)) return;
    }
    await setUnattendedScope(conn, { ...scope, ...patch });
  }

  function place() {
    menuStyle = placeBelow(btn, 344, 560);
  }

  function toggle() {
    toggleHub('unattended');
  }

  function onDocPointerDown(e: PointerEvent) {
    if (!open) return;
    const t = e.target as Node | null;
    // 下拉菜单 / 点击层是 portal 到 body 的，不在本浮层 DOM 里 —— 放行，否则
    // 点选项会被当成「点外面」，浮层先卸载、选项的 click 收不到（选了等于没选）。
    if (t && (menu?.contains(t) || btn?.contains(t) || inPopover(t))) return;
    closeHubs();
  }

  $effect(() => {
    if (open) {
      place();
      // 每次都拉：红点 / 「上次失败」全靠这份，`items` 有值不代表是最新的。
      void refreshUnattended();
    }
  });

  // 红点是**常驻**在顶栏的（浮层没开也要准）⇒ 挂载期每 30 秒拉一次。
  // ⚠️ 别学别处 5 秒：这个端点要读历史找「最后一轮」，太勤没必要。
  $effect(() => {
    void refreshUnattended();
    const t = setInterval(() => void refreshUnattended(), 30_000);
    return () => clearInterval(t);
  });

  $effect(() => {
    document.addEventListener('pointerdown', onDocPointerDown, true);
    return () => document.removeEventListener('pointerdown', onDocPointerDown, true);
  });

  // 浮层开关是全局的（`hubs`）⇒ 这处一卸载（切视图 / 右栏开合换挂载点）得关掉，
  // 否则新挂载的那份会「继承」开着，浮层跟着换锚点重新弹出来。
  $effect(() => () => closeHubs());
</script>

<!-- 「本机」没有Projecty身份：这枚入口不渲染（五处挂载点统一），别给一个点开只能看空状态的按钮。 -->
{#if isConnected()}
<button
  class="ua-btn"
  class:compact
  bind:this={btn}
  onclick={toggle}
  title="无人值守"
  aria-label="无人值守"
  aria-expanded={open}
>
  <Icon name="zap" size={15} />
  {#if u?.enabled}
    <span class="ua-dot" class:busy class:bad aria-hidden="true"></span>
  {/if}
</button>

{#if open}
  <!-- topbar 高度有限、祖先 overflow 可能裁浮层 ⇒ 用 fixed + 现算位置（同铃铛） -->
  <div class="ua pj-in-pop" use:portal bind:this={menu} style={menuStyle} role="dialog" aria-label="无人值守">
    <!-- 电源带：整个浮层只有这一处「总开关」。开启时整条带子泛琥珀 + 开关大一号，
         跟下面五枚同形的小开关拉开层级 —— 那五枚只是它的配置。 -->
    <div class="ua-power" class:on={!!u?.enabled}>
      <div class="ua-power-text">
        <span class="ua-power-name">
          <Icon name="zap" size={13} />
          无人值守
        </span>
        <span class="ua-power-sub">
          {u
            ? `${u.client_label} · ${u.access_short ?? accessShort(u.access)} · 云端${cloudLabel}${u.workdir ? ` · ${pathName(u.workdir)}` : ''}`
            : ''}
        </span>
      </div>
      <Switch
        large
        disabled={!u}
        checked={!!u?.enabled}
        title={powerTitle}
        onchange={togglePower}
      />
    </div>

    {#if u}
      {#if bad}
        <!-- 挂了 / 暂停了就明说：为什么、以及唯一的出口「继续」。
             失败的情况太多，不给每种情况单独配处置 —— 继续 = 这条连接从头来
             （清暂停、失败计数、退避和这条提示）；不给 ✕，提示不允许被手滑关掉。 -->
        <div class="ua-fail">
          <Icon name="alert" size={12} />
          <span class="ua-fail-t">
            {paused ? `已暂停：${paused}` : `上次失败：${u.last_detail ?? '未知原因'}`}
          </span>
          <button
            class="ua-fail-btn"
            title={u.last_at ? `上一轮开始于 ${u.last_at}` : '进这条会话看这次到底发生了什么'}
            onclick={() => {
              closeHubs();
              openUnattendedThread(u.connection, u.thread_id ?? '');
            }}
          >查看</button>
          <button
            class="ua-fail-btn"
            title="从头再来：清掉暂停、失败计数和退避"
            onclick={() => void resumeUnattended(u.connection)}
          >继续</button>
        </div>
      {/if}

      <!-- 承接会话：开关打开后长在哪 —— 客户端 / 工作目录 / 上文全从这条会话读 -->
      <div class="ua-field">
        <div class="ua-field-l">承接会话</div>
        <div class="ua-field-row">
          <Dropdown
            value={u.thread_id ?? ''}
            options={threadOptions}
            placeholder="选一条会话"
            invalid={!u.thread_id}
            emptyText="还没有会话"
            emptyIcon="chat"
            onpick={(id) => void setUnattendedThread(u.connection, id)}
          />
          <button
            class="ua-go"
            disabled={!u.thread_id}
            title="事件执行的记录都在这条会话里"
            onclick={() => {
              closeHubs();
              openUnattendedThread(u.connection, u.thread_id ?? '');
            }}
          >
            进会话
            <Icon name="chevron-right" size={11} />
          </button>
        </div>
        <!-- 「没选」不写文字：输入框红着就够了。其余问题（会话已删 / 客户端跑不了）
             不说清原因会让人无从下手，保留这一行。 -->
        {#if u.problem && u.thread_id}
          <div class="ua-problem">{u.problem}</div>
        {/if}
      </div>

      <div class="ua-sec" class:dormant={!u.enabled}>
        <div class="ua-sec-t">主动干活</div>
        <div class="ua-rows">
          {#each SCOPES as s (s.key)}
            <div class="ua-row">
              <span class="ua-txt"><b title={s.hint}>{s.label}</b></span>
              <Switch
                checked={u.scope[s.key]}
                title={`${s.label}：${s.hint}`}
                onchange={(v) => void saveScope(u.connection, u.scope, s.key, v)}
              />
            </div>
          {/each}
          <div class="ua-params">
            <div class="ua-row">
              <span class="ua-txt">
                <b>冷静期</b>
                <em>任务变更后等这么久才动手，防误操作</em>
              </span>
              <Dropdown
                value={String(u.scope.settle_mins)}
                options={SETTLE_OPTIONS}
                onpick={(v) => void saveMins(u.connection, u.scope, { settle_mins: Number(v) })}
              />
            </div>
            <div class="ua-row">
              <span class="ua-txt">
                <b>单轮上限</b>
                <em>一轮最多跑这么久，到点自动停</em>
              </span>
              <Dropdown
                value={String(u.scope.max_minutes)}
                options={MAX_RUN_OPTIONS}
                onpick={(v) => void saveMins(u.connection, u.scope, { max_minutes: Number(v) })}
              />
            </div>
          </div>
        </div>
      </div>
    {:else}
      <Empty icon="link" text="没有可用的员工" size="sm" />
    {/if}
  </div>
{/if}
{/if}

<style>
  .ua-btn {
    position: relative;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 28px;
    height: 28px;
    /* 跟铃铛同一套：`padding: 0` 不省的话 24px 按钮实际占 36px。 */
    padding: 0;
    border: none;
    border-radius: 6px;
    background: transparent;
    color: var(--color-text-muted);
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .ua-btn.compact {
    width: 24px;
    height: 24px;
  }
  .ua-btn:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }

  /* 状态点：开着 = 静音小点；正在干活 = 绿点 + 呼吸 */
  .ua-dot {
    position: absolute;
    right: 2px;
    bottom: 2px;
    width: 5px;
    height: 5px;
    border-radius: 50%;
    background: var(--color-text-muted);
    opacity: 0.55;
  }
  .ua-dot.busy {
    background: var(--color-success);
    opacity: 1;
    animation: ua-pulse 1.6s ease-in-out infinite;
  }
  /* 挂了 = 常亮红点（跟左栏「坏了」一个口径：坏了不该像活的）。
     ⚠️ 必须排在 `.ua-dot.busy` 之后：两个选择器特异性相同，靠顺序覆盖 animation。 */
  .ua-dot.bad {
    background: var(--color-danger);
    opacity: 1;
    animation: none;
  }
  @keyframes ua-pulse {
    50% {
      opacity: 0.35;
    }
  }

  /* 失败 / 暂停那一条：贴在电源带下面，不遮下面的配置 */
  .ua-fail {
    display: flex;
    align-items: flex-start;
    gap: 6px;
    padding: 8px 12px;
    background: color-mix(in srgb, var(--color-danger) 10%, transparent);
    border-bottom: 1px solid color-mix(in srgb, var(--color-danger) 30%, transparent);
    color: var(--color-danger);
    font-size: 12px;
    line-height: 1.5;
  }
  .ua-fail :global(svg) {
    flex: none;
    margin-top: 2px;
  }
  .ua-fail-t {
    flex: 1;
    min-width: 0;
    word-break: break-word;
  }
  .ua-fail-btn {
    flex: none;
    padding: 1px 8px;
    border: 1px solid color-mix(in srgb, var(--color-danger) 45%, transparent);
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--color-danger);
    font-size: 12px;
    cursor: pointer;
  }
  .ua-fail-btn:hover {
    background: color-mix(in srgb, var(--color-danger) 14%, transparent);
  }
  @media (prefers-reduced-motion: reduce) {
    .ua-dot.busy {
      animation: none;
    }
  }

  .ua {
    position: fixed;
    z-index: 60;
    display: flex;
    flex-direction: column;
    overflow-y: auto;
    border: 1px solid var(--color-border);
    border-radius: var(--radius-lg);
    background: var(--color-surface-raised);
    box-shadow: var(--shadow-modal);
    /* 浮层不能触发窗口拖动（顶栏是 drag 区） */
    -webkit-app-region: no-drag;
    app-region: no-drag;
  }

  /* 电源带：总开关的家。关着 = 比面板沉一档的凹槽；开着 = 琥珀薄层 + 琥珀闪电 */
  .ua-power {
    position: sticky;
    top: 0;
    z-index: 1;
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 11px 14px 12px;
    border-bottom: 1px solid var(--color-border-weak);
    border-radius: calc(var(--radius-lg) - 1px) calc(var(--radius-lg) - 1px) 0 0;
    background: var(--color-surface);
    transition: background var(--transition-fast);
  }
  .ua-power.on {
    background: var(--color-primary-soft);
  }
  .ua-power-text {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 3px;
  }
  .ua-power-name {
    display: flex;
    align-items: center;
    gap: 6px;
    font-size: 13px;
    font-weight: 600;
    letter-spacing: -0.01em;
    color: var(--color-text);
  }
  .ua-power-name :global(svg) {
    color: var(--color-text-muted);
    transition: color var(--transition-fast);
  }
  .ua-power.on .ua-power-name :global(svg) {
    color: var(--color-primary);
  }
  .ua-power-sub {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 11px;
    color: var(--color-text-muted);
  }
  /* 琥珀薄层上 muted 只有 ~4.3:1 —— 次行文字抬一档，小字号也得读得清 */
  .ua-power.on .ua-power-sub {
    color: var(--color-text-secondary);
  }

  .ua-field {
    padding: 12px 14px 13px;
  }
  .ua-field-l {
    margin-bottom: 6px;
    font-size: 11px;
    font-weight: 500;
    letter-spacing: 0.02em;
    color: var(--color-text-muted);
  }
  .ua-problem {
    margin-top: 8px;
    font-size: 11px;
    line-height: 1.45;
    /* danger 在浅色主题的小字号上只有 ~3.8:1 —— 这行是「现在跑不了」的原因，必须读得清，
       用挪过色相的 warning（明暗两套都 ≥4.8:1）。 */
    color: var(--color-warning);
  }
  .ua-field-row {
    display: flex;
    align-items: center;
    gap: 6px;
  }
  .ua-field-row :global(.dd) {
    flex: 1;
    min-width: 0;
    height: 30px;
    font-size: 12px;
  }
  .ua-go {
    flex: 0 0 auto;
    display: inline-flex;
    align-items: center;
    gap: 1px;
    height: 30px;
    padding: 0 6px 0 8px;
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--color-text-secondary);
    font-size: 11.5px;
    cursor: pointer;
    transition:
      background var(--transition-fast),
      color var(--transition-fast);
  }
  .ua-go:hover:not(:disabled) {
    background: var(--color-hover);
    color: var(--color-primary-strong);
  }
  .ua-go:disabled {
    color: var(--color-text-muted);
    opacity: 0.6;
    cursor: default;
  }

  .ua-sec {
    padding: 11px 14px 12px;
    border-top: 1px solid var(--color-border-weak);
  }
  .ua-sec-t {
    margin-bottom: 4px;
    font-size: 11px;
    font-weight: 500;
    letter-spacing: 0.02em;
    color: var(--color-text-muted);
  }
  /* 总开关关着：这一组只是先配好的勾选、不生效 —— 只压暗开关本身（文字照常读），
     鼠标 / 键盘点进来再亮起；配置仍然可改。 */
  .ua-sec.dormant .ua-row :global(.sw) {
    opacity: 0.55;
    transition: opacity var(--transition-fast);
  }
  .ua-sec.dormant .ua-row:hover :global(.sw),
  .ua-sec.dormant .ua-row:focus-within :global(.sw) {
    opacity: 1;
  }
  .ua-row {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 6px 0;
  }
  /* 能力开关的描述收进 title：一行一个名字，不再为每句解释多占一行。
     下面两个参数例外 —— 数值本身不解释「等什么 / 到点会怎样」，说明得常驻。 */
  .ua-txt {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: center;
  }
  .ua-txt b {
    font-size: 12px;
    font-weight: 500;
    color: var(--color-text);
  }

  /* 冷静期 / 单轮上限是参数不是能力开关：单独起一段，别混在五个开关中间 */
  .ua-params {
    margin-top: 6px;
    padding-top: 5px;
    border-top: 1px solid var(--color-border-weak);
  }
  .ua-params .ua-txt {
    flex-direction: column;
    align-items: flex-start;
    gap: 2px;
  }
  .ua-params .ua-txt em {
    font-style: normal;
    font-size: 11px;
    line-height: 1.45;
    color: var(--color-text-muted);
  }
  .ua-params :global(.dd) {
    flex: 0 0 96px;
    height: 26px;
    font-size: 11.5px;
  }

  </style>
