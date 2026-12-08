<script lang="ts">
  // 输入框底栏的「权限」胶囊 —— 一枚控件管**两处**互不相干的权限（2026-11-23 用户拍板合并）：
  //   · 本机文件：工作目录内外的读写、敏感文件 / 删文件要不要先问（会话维度，`chat.fullAccess`）；
  //   · 云端对象：写云端数据（文档 / 任务 / 日程）是拒绝、弹门阀还是直接落库（docs/36）。
  //
  // 合并的理由不是「看起来像一类」，而是它们**在同一个决策点上被一起想到**：
  // 人准备让助手动东西时，问的就是「它能动多远」。原先两枚并排，各弹一个浮层，
  // 同一件事要开两次；触发词加起来 8 个字 + 两个箭头，把底栏挤得很满。
  // 合并后仍**分两组各标默认**——两处正交，改一处不动另一处，浮层底部明写这句，
  // 免得有人以为「放开云端 = 本机也放开了」。
  //
  // 本机档沿用 2026-10-17 的口径：会话维度、值落进会话记录（`RunRecord.full_access`）、
  // 同一条会话里以界面为准（轮询回来不能无脑覆盖）。只给两态（不给只读档）：
  // 人手动跑的会话开不了口写不了文件，那一档只服务定时任务 / 机器人。
  // 云端档沿用 2026-11-23 的收敛结论：只留三档总闸，例外是门阀卡上按工具名记的。
  import { onDestroy, onMount } from 'svelte';
  import { chat } from '$lib/stores/chat.svelte';
  import { activeConnection } from '$lib/stores/app.svelte';
  import { api, type CloudAccessConfig, type CloudMode } from '$lib/api/client';
  import { MODES, normalizeCloudAccess } from '$lib/cloudAccess';
  import { confirmFullAccess } from '$lib/accessRisk';
  import { toast } from '$lib/toast.svelte';
  import Icon from '$lib/components/Icon.svelte';

  const SAVE_DEBOUNCE_MS = 250;
  const MENU_W = 232;

  // 浮层里每条只留一句短注解（分组标题已经说明「管哪儿」，这里只补「这一档会怎样」）。
  // 完整说明在 `MODES[].hint`，挂到 title 上 —— 要细看的人悬停就有。
  const SHORT_HINT: Record<CloudMode, string> = {
    read_only: '不许写',
    guarded: '写前确认',
    open: '直接写入'
  };

  let open = $state(false);
  let btn = $state<HTMLButtonElement | null>(null);
  let menu = $state<HTMLDivElement | null>(null);
  let menuStyle = $state('');

  // ── 云端档 ──
  // 空对话（还没选中会话 id）也得有默认的受控档，不能等 load 回来才填。
  let cfg = $state<CloudAccessConfig>(normalizeCloudAccess(undefined));
  let loadedFor = $state<string | null>(null);
  let saveTimer: ReturnType<typeof setTimeout> | null = null;
  const sessionKey = $derived(`${activeConnection.name ?? ''}::${chat.selectedId ?? ''}`);
  const cloudLabel = $derived(MODES.find((m) => m.id === cfg.mode)?.label ?? '受控');

  // 触发词两段：本机 / 云端。哪一段被放开（完全访问 / 放开）哪一段染琥珀 ——
  // 一眼能看出「现在放开了哪一处」，而不是只有一个总的状态灯。
  const localLabel = $derived(chat.fullAccess ? '完全访问' : '默认权限');
  const cloudLoose = $derived(cfg.mode === 'open');

  onDestroy(() => {
    if (saveTimer) clearTimeout(saveTimer);
  });

  // ── 本机档：勾上前先弹风险确认（2026-10-27）──
  async function setLocal(want: boolean) {
    if (want === chat.fullAccess) return;
    if (!want) {
      chat.fullAccess = false; // 关回默认权限不用问
      return;
    }
    // 清单和文案都在 `$lib/accessRisk`（和定时任务/机器人那个下拉共用一份）。
    const ok = await confirmFullAccess(
      '开启后，这个会话不再为敏感文件、目录外的路径、删文件和丢弃改动询问你。',
      '询问'
    );
    if (ok) chat.fullAccess = true;
  }

  // ── 云端档：连点合并成一次落盘，面板不因每次点击抖动 ──
  async function loadCloud() {
    const conn = activeConnection.name;
    const id = chat.selectedId;
    if (!conn || !id || loadedFor === sessionKey) return;
    loadedFor = sessionKey;
    try {
      const r = await api.getThreadCloudAccess(conn, id);
      cfg = normalizeCloudAccess(r.config);
    } catch (e) {
      // 读不到就留在受控档（安全侧），报错不打断
      toast('info', e instanceof Error ? e.message : String(e));
    }
  }

  async function persistCloud() {
    const conn = activeConnection.name;
    const id = chat.selectedId;
    if (!conn || !id) return;
    try {
      // 静默保存；后端顺手清掉这条会话之前记过的「始终允许」例外。
      await api.setThreadCloudAccess(conn, id, cfg);
    } catch (e) {
      toast('info', e instanceof Error ? e.message : String(e));
    }
  }

  function schedulePersist() {
    if (saveTimer) clearTimeout(saveTimer);
    saveTimer = setTimeout(() => {
      saveTimer = null;
      void persistCloud();
    }, SAVE_DEBOUNCE_MS);
  }

  function setCloud(mode: CloudMode) {
    if (mode === cfg.mode) return;
    cfg.mode = mode;
    schedulePersist();
  }

  /** 贴胶囊上沿往上弹（跟模型胶囊同一套定位）。 */
  function place() {
    if (!btn) return;
    const r = btn.getBoundingClientRect();
    menuStyle = `left:${Math.max(8, Math.min(r.left, window.innerWidth - MENU_W - 12))}px; bottom:${window.innerHeight - r.top + 6}px; width:${MENU_W}px;`;
  }

  function toggle() {
    open = !open;
    if (open) {
      place();
      void loadCloud();
    }
  }

  function onDocPointerDown(e: PointerEvent) {
    if (!open) return;
    const t = e.target as Node | null;
    if (t && (menu?.contains(t) || btn?.contains(t))) return;
    open = false;
  }

  onMount(() => {
    document.addEventListener('pointerdown', onDocPointerDown, true);
    return () => document.removeEventListener('pointerdown', onDocPointerDown, true);
  });

  // ── 会话维度：换了会话才从记录里把本机档读回来 ──
  // `lastThread` 是普通变量（不是 `$state`）⇒ 读写都不进依赖图，不会自己触发自己重跑。
  let lastThread: string | null | undefined;
  $effect(() => {
    const tid = chat.selectedId;
    const rec = chat.detail;
    if (tid === lastThread) return;
    lastThread = tid;
    // ⚠️ detail 可能是「刚点开会话」之前那一拍的旧记录 ⇒ 只在它属于当前会话时才认
    if (rec && (rec.thread_id ?? null) === tid && typeof rec.full_access === 'boolean') {
      chat.fullAccess = rec.full_access;
    }
  });

  // 切会话时丢掉未落盘的定时器，别把上一轮的云端配置写进新会话。
  $effect(() => {
    void sessionKey;
    if (saveTimer) clearTimeout(saveTimer);
    saveTimer = null;
    loadedFor = null;
  });
</script>

<button
  class="pc"
  bind:this={btn}
  onclick={toggle}
  title="本机文件与云端数据的两处权限"
  aria-haspopup="dialog"
  aria-expanded={open}
>
  <span class="pc-seg" class:warn={chat.fullAccess}>
    {#if chat.fullAccess}<Icon name="shield-alert" size={13} />{/if}
    {localLabel}
  </span>
  <span class="pc-sep" aria-hidden="true"></span>
  <span class="pc-seg" class:warn={cloudLoose}>
    云端{cloudLabel}
  </span>
  <span class="cv" class:up={open}><Icon name="chevron-down" size={11} /></span>
</button>

{#if open}
  <!-- 一行一条：名字在左、一句注解在右。分组标题已经说明了「管哪儿」，
       所以注解只讲「这一档会怎样」，不再重复「云端写…」这类前缀（2026-11-23
       用户：描述文字太多太脏）。完整说明留给 `title`。 -->
  <div class="pc-menu" bind:this={menu} style={menuStyle} role="dialog" aria-label="权限">
    <div class="pm-group" role="group" aria-label="本机文件权限">
      <div class="pm-head">本机文件</div>
      <button
        class="pm-item"
        class:active={!chat.fullAccess}
        role="menuitemradio"
        aria-checked={!chat.fullAccess}
        title="工作目录内读写，敏感文件、目录外路径、删文件、丢弃改动会先问你"
        onclick={() => void setLocal(false)}
      >
        <span class="pm-check">{#if !chat.fullAccess}<Icon name="check" size={12} />{/if}</span>
        <span class="pm-name">默认权限</span>
        <span class="pm-hint">敏感操作先问</span>
      </button>
      <button
        class="pm-item"
        class:active={chat.fullAccess}
        class:risk={chat.fullAccess}
        role="menuitemradio"
        aria-checked={chat.fullAccess}
        title="工作目录外也可读写，敏感文件、删文件、丢弃改动都不再询问"
        onclick={() => void setLocal(true)}
      >
        <span class="pm-check">{#if chat.fullAccess}<Icon name="check" size={12} />{/if}</span>
        <span class="pm-name">完全访问</span>
        <span class="pm-hint">目录外也能写</span>
      </button>
    </div>

    <div class="pm-group" role="group" aria-label="云端写权限">
      <div class="pm-head">云端对象</div>
      {#each MODES as m (m.id)}
        <button
          class="pm-item"
          class:active={cfg.mode === m.id}
          class:risk={m.id === 'open' && cfg.mode === m.id}
          role="menuitemradio"
          aria-checked={cfg.mode === m.id}
          title={m.hint}
          onclick={() => setCloud(m.id)}
        >
          <span class="pm-check">{#if cfg.mode === m.id}<Icon name="check" size={12} />{/if}</span>
          <span class="pm-name">{m.label}</span>
          <span class="pm-hint">{SHORT_HINT[m.id]}</span>
        </button>
      {/each}
    </div>
  </div>
{/if}

<style>
  .pc {
    display: inline-flex;
    align-items: center;
    gap: 3px;
    flex: 0 0 auto;
    height: 22px;
    padding: 0 7px;
    border: 0;
    border-radius: 999px;
    background: transparent;
    color: var(--color-text-muted);
    font-size: 11.5px;
    cursor: pointer;
    white-space: nowrap;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .pc:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .pc-seg {
    display: inline-flex;
    align-items: center;
    gap: 3px;
    transition: color var(--transition-fast);
  }
  /* 放开了哪一处，就哪一段染琥珀（2026-11-02 定下的口径：这是提醒不是报错，
     不用 `--color-danger`）。 */
  .pc-seg.warn {
    color: var(--color-primary);
  }
  .pc:hover .pc-seg.warn {
    color: var(--color-primary-strong);
  }
  /* 两段之间的分隔线：比 `·` 干净，也不占一个字的宽 */
  .pc-sep {
    width: 1px;
    height: 9px;
    margin: 0 2px;
    background: var(--color-border-strong);
    opacity: 0.6;
  }
  .cv {
    display: inline-flex;
    margin-left: 1px;
    opacity: 0.7;
    transition: transform var(--transition-fast);
  }
  /* 菜单往上弹，展开时箭头朝下（跟 `Dropdown` 相反的初始朝向）。 */
  .cv.up {
    transform: rotate(180deg);
  }

  .pc-menu {
    position: fixed;
    z-index: 60;
    display: flex;
    flex-direction: column;
    gap: 1px;
    padding: 6px;
    border-radius: var(--radius-md);
    background: var(--color-surface-raised);
    box-shadow: var(--shadow-popover);
  }
  /* 两组之间一条分隔：读起来是「两件独立的事」，不是一份五选一清单。 */
  .pm-group + .pm-group {
    margin-top: 3px;
    padding-top: 4px;
    border-top: 1px solid var(--color-border-weak);
  }
  .pm-group {
    display: flex;
    flex-direction: column;
    gap: 1px;
  }
  /* 左边距 27 = 行的 8 内边距 + 勾位 13 + 间距 6 —— 标题跟下面的**名称**左对齐，
     不跟勾对齐（不然标题比名字明显靠左一截，看着散）。 */
  .pm-head {
    padding: 4px 8px 3px 27px;
    font-size: 10.5px;
    font-weight: 600;
    letter-spacing: 0.2px;
    color: var(--color-text-muted);
  }
  /* 一行一条：名字在左、短注解贴右。高度压到 26 —— 五项加两个标题也不过一屏的一小块。 */
  .pm-item {
    display: flex;
    align-items: center;
    gap: 6px;
    width: 100%;
    height: 26px;
    padding: 0 8px;
    border: 0;
    border-radius: 6px;
    background: transparent;
    color: var(--color-text-secondary);
    font-size: 12px;
    text-align: left;
    cursor: pointer;
  }
  .pm-item:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .pm-item.active {
    background: var(--color-primary-soft);
    color: var(--color-primary-strong);
  }
  /* 放开档被选中时把注解也染一下：这是唯一「不拦」的档，值得一眼看出来。 */
  .pm-item.risk .pm-hint {
    color: var(--color-primary);
    opacity: 0.9;
  }
  .pm-check {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 13px;
    flex: 0 0 13px;
  }
  .pm-name {
    flex: 0 0 auto;
  }
  .pm-hint {
    margin-left: auto;
    font-size: 10.5px;
    color: var(--color-text-muted);
    white-space: nowrap;
  }
  .pm-item.active .pm-hint {
    color: var(--color-primary-strong);
    opacity: 0.7;
  }
</style>
