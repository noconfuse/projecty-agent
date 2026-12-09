<script lang="ts">
  // 输入框**上方那一摞**的「后台任务」chip —— 助手 `run_command` 起的常驻进程（dev server 之类）。
  //
  // 位置换了两次，记一下别再换回去：
  // - 2026-11-01 从输入框上方挪进底栏，理由是「上方那一摞只留给等你答话，两类东西挤同一格，
  //   后来者把前者顶走」；
  // - 2026-11-03 用户报底栏那枚「放这儿感觉有点奇怪还很难发现」⇒ 挪回上方，但**不占贴着
  //   框体那一格**：等你答话仍然紧贴输入框（它会把底边角和框体接成一块），chip 悬在它上面，
  //   来了别的浮层就被往上顶 —— 两句理由同时成立。
  //
  // 数据源 `chat.detail.background`（`background.rs::list`，按工作目录列、只含还在跑的），
  // 随 SSE / 轮询刷新。跑完的一次性命令不再挂在这里冒充常驻服务。
  //
  // 点某一行 ⇒ 右栏开一个 tab。`background: true` 起的是**真终端（PTY）**，接上去就是应用
  // 右侧那个终端（可敲命令）；只有「前台超时转后台」的管道任务没有终端可接，退到只读输出。
  // 第三类是「命令已退出、只剩它留下的进程」（`leftover`）：连 stdout 都没有 ⇒ 这一行
  // **点不开任何 tab**，唯一的操作就是右边那颗停止（按进程组整组收）。
  import { onMount } from 'svelte';
  import { chat } from '$lib/stores/chat.svelte';
  import { api, type BackgroundTask } from '$lib/api/client';
  import { closeTab, openTab, rightTabs } from '$lib/stores/app.svelte';
  import { layout, toggleRight } from '$lib/stores/layout.svelte';
  import Icon from '$lib/components/Icon.svelte';

  let open = $state(false);
  let busy = $state<string | null>(null);
  let btn = $state<HTMLButtonElement | null>(null);
  let menu = $state<HTMLDivElement | null>(null);
  let menuStyle = $state('');

  // 「后台任务」= 助手起的、还在跑的常驻进程；「遗留进程」= 命令已经退了、它拉起的
  // 子进程还活着。两类都看得见、停得掉，但不能混成一个数 —— 更不该拿整条 `cd … && …`
  // 当遗留进程的名字（2026-11-15 用户：界面上全是不像后台任务的后台任务）。
  // 只挂**还在跑**的任务（2026-12-09 用户：Ctrl+C 停了服务，chip 还挂着「1 个后台任务」，
  // 应该没有）。结束的任务记录仍留在 `background.rs::list` 里（`KEEP_DONE`），给已打开的
  // 右栏 tab 继续读输出 / 接终端用，但不再冒充一枚「后台任务」挂在输入框上方。
  const tasks = $derived((chat.detail?.background ?? []).filter((t) => t.running));
  const running = $derived(tasks.filter((t) => t.running).length);
  const services = $derived(tasks.filter((t) => !t.leftover));
  const leftovers = $derived(tasks.filter((t) => t.leftover));
  const groups = $derived.by(() =>
    [
      { label: '后台任务', items: services },
      { label: '遗留进程', items: leftovers }
    ].filter((g) => g.items.length > 0)
  );
  const label = $derived.by(() => {
    if (services.length && leftovers.length)
      return `${services.length} 个后台任务 · ${leftovers.length} 处遗留`;
    if (leftovers.length) return `${leftovers.length} 处遗留进程`;
    return `${services.length} 个后台任务`;
  });

  function shortCmd(c: string): string {
    const s = c.trim().replace(/\s+/g, ' ');
    return s.length > 30 ? `${s.slice(0, 29)}…` : s;
  }

  /// 遗留进程该叫它留下的那个程序名，不是当初那条又长又早已结束的命令。
  function mainName(t: BackgroundTask): string {
    return t.leftover ? t.procs.join(' · ') || '遗留进程' : t.command;
  }

  function tabId(t: BackgroundTask): string {
    // 同一个任务只会是其中一种；前缀区分「真终端」和「只读回退」，别互相顶掉。
    return `${t.pty ? 'bg' : 'bglog'}-${t.id}`;
  }

  function isOpen(t: BackgroundTask): boolean {
    return rightTabs.tabs.some((x) => x.id === tabId(t));
  }

  function openTask(t: BackgroundTask) {
    const id = tabId(t);
    const exist = rightTabs.tabs.find((x) => x.id === id);
    if (exist) {
      rightTabs.activeId = id;
    } else {
      openTab({
        id,
        kind: t.pty ? 'bg' : 'bglog',
        label: shortCmd(t.command),
        payload: t.id
      });
    }
    // 右栏收着就拉开 —— 点了要有反应，不是默默加个 tab（走 toggle 才会被记住）
    if (!layout.rightOpen) toggleRight();
    open = false;
  }

  /// 删除一条 = **先停掉再摘掉记录**（还在跑的先杀，已经退的直接摘）。
  ///
  /// ⚠️ 不用 `backgroundStop`：那个只杀进程，记录留在表里让 `list()` 继续显示
  ///    「已停止 / 退出 N」10 分钟（`background.rs::KEEP_DONE`）⇒ 点了删除它下一拍又冒出来。
  async function remove(id: string) {
    busy = id;
    try {
      await api.backgroundRemove(id);
    } catch {
      /* 已经收掉了，当无事发生 */
    } finally {
      busy = null;
    }
    // 本地立刻摘掉：等下一拍 `/api/threads` 的话，这条还要在原地待 5 秒
    const d = chat.detail;
    if (d?.background) d.background = d.background.filter((x) => x.id !== id);
    // 右栏正开着它的输出/终端 ⇒ 一起关掉，不然留一个指着死 id 的 tab
    closeTab(`bg-${id}`);
    closeTab(`bglog-${id}`);
  }

  /** 贴胶囊上沿往上弹（跟权限胶囊、模型胶囊同一套定位）。 */
  function place() {
    if (!btn) return;
    const r = btn.getBoundingClientRect();
    const w = Math.min(360, window.innerWidth - 16);
    menuStyle = `left:${Math.max(8, Math.min(r.left, window.innerWidth - w - 12))}px; bottom:${window.innerHeight - r.top + 6}px; width:${w}px;`;
  }

  function toggle() {
    open = !open;
    if (open) place();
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

  // 任务全被删光 ⇒ 浮层没有住户了，跟着收掉（胶囊本身已经不画，别留一个悬空的框）
  $effect(() => {
    if (tasks.length === 0) open = false;
  });
</script>

{#if tasks.length > 0}
  <button
    class="bgp"
    class:open
    bind:this={btn}
    onclick={toggle}
    title="还在跑的进程，点开看输出或停掉"
    aria-haspopup="true"
    aria-expanded={open}
  >
    <span class="bgp-dot" class:live={running > 0}></span>
    <span class="bgp-nm">{label}</span>
    <!-- 菜单往上弹 ⇒ 收起朝上、展开转 180° 朝下。用 Icon 不用文字 `⌃`：小字号的文字箭头
         跟正文基线对不齐，会在胶囊里偏上（`PermChip` 同一条）。 -->
    <span class="bgp-cv" aria-hidden="true">
      <Icon name="chevron-up" size={11} />
    </span>
  </button>

  {#if open}
    <div class="bgm" bind:this={menu} style={menuStyle} role="menu">
      <div class="bgm-list">
        {#each groups as g (g.label)}
          <div class="bgm-head">{g.label}</div>
          {#each g.items as t (t.id)}
            <div class="bg-row" class:on={isOpen(t)} class:lo={t.leftover}>
              {#if t.leftover}
                <!-- 不是 button：这一类没有输出、没有终端，点开只会是一块空白屏 -->
                <div
                  class="bg-main"
                  title={`${t.command}\n\n这条命令已经退出了，它拉起来的进程还在跑。没有输出可看，只能整组停掉。`}
                >
                  <span class="bg-state" class:live={t.running}></span>
                  <span class="bg-cmd">{mainName(t)}</span>
                  {#if !t.running}
                    <span class="bg-exit">已停止</span>
                  {/if}
                </div>
              {:else}
                <button
                  class="bg-main"
                  onclick={() => openTask(t)}
                  title={t.pty ? '在右侧终端里接管' : '在右侧查看输出（管道任务，无法接入终端）'}
                >
                  <span class="bg-state" class:live={t.running}></span>
                  <span class="bg-cmd">{t.command}</span>
                  {#if !t.running}
                    <span class="bg-exit">
                      {t.exit_code == null ? '已停止' : `退出 ${t.exit_code}`}
                    </span>
                  {/if}
                  <span class="bg-go" aria-hidden="true">
                    <Icon name="chevron-right" size={11} />
                  </span>
                </button>
              {/if}
              <button
                class="bg-del"
                onclick={() => remove(t.id)}
                disabled={busy === t.id}
                title={t.running ? (t.leftover ? '停掉这些进程并删除' : '停止并删除') : '删除'}
                aria-label={t.running ? `停止 ${mainName(t)}` : `删除 ${mainName(t)}`}
              >
                <Icon name="delete" size={12} />
              </button>
            </div>
          {/each}
        {/each}
      </div>
    </div>
  {/if}
{/if}

<style>
  /* chip 本体 = 悬浮在输入框上方那一摞的最上面：**靠左**，跟输入框左沿一条线（`margin: 0 4px`
     同 `.c-box` / 审批卡口径）。原来靠右 ⇒ 浮层按 chip 左沿定位却被推到窗口右边，360px 宽
     只能被 clamp 到外沿，看着像溢出（2026-11-04 用户）。有底 + 描边 —— 它是浮层上的一枚
     chip，不再是底栏里一行淡字。 */
  .bgp {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    align-self: flex-start;
    flex: 0 0 auto;
    height: 24px;
    margin: 0 4px;
    padding: 0 9px;
    border: 1px solid var(--color-border);
    border-radius: 999px;
    background: var(--color-surface-raised);
    color: var(--color-text-secondary);
    font-size: 11.5px;
    cursor: pointer;
    white-space: nowrap;
    transition: background var(--transition-fast), color var(--transition-fast),
      border-color var(--transition-fast);
  }
  .bgp:hover,
  .bgp.open {
    background: var(--color-hover);
    border-color: var(--color-border-strong);
    color: var(--color-text);
  }
  .bgp-cv {
    display: inline-flex;
    align-items: center;
    opacity: 0.7;
    transition: transform var(--motion-fast) var(--ease-out);
  }
  .bgp.open .bgp-cv {
    transform: rotate(180deg);
  }
  .bgp-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--color-text-faint);
    flex: 0 0 auto;
  }
  .bgp-dot.live {
    background: var(--color-success);
  }

  .bgm {
    position: fixed;
    z-index: 60;
    padding: 4px;
    border-radius: var(--radius-md);
    background: var(--color-surface-raised);
    box-shadow: var(--shadow-popover);
  }
  .bgm-list {
    max-height: 12rem;
    overflow-y: auto;
  }

  .bg-row {
    display: flex;
    align-items: center;
    gap: 4px;
    border-radius: var(--radius-sm);
    transition: background var(--transition-fast);
  }
  .bg-row + .bg-row {
    margin-top: 1px;
  }
  /* 这一行的输出正开在右栏 ⇒ 整行（含删除按钮那块）都带底，别只染到一半 */
  .bg-row.on {
    background: var(--color-primary-soft);
  }

  /* 整行是一个「打开输出」按钮；删除按钮单独放在右边（按钮不能套按钮） */
  .bg-main {
    display: flex;
    align-items: center;
    gap: 7px;
    flex: 1;
    min-width: 0;
    height: 26px;
    padding: 0 6px;
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--color-text-secondary);
    text-align: left;
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .bg-main:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .bg-row.on .bg-main {
    color: var(--color-text);
  }
  .bg-main:focus-visible {
    outline: none;
    box-shadow: var(--color-focus-ring);
  }

  .bg-state {
    width: 5px;
    height: 5px;
    border-radius: 50%;
    background: var(--color-text-faint);
    flex: 0 0 auto;
  }
  .bg-state.live {
    background: var(--color-success);
  }

  .bg-cmd {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    font-family: var(--font-mono);
    font-size: 11px;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .bg-exit {
    flex: 0 0 auto;
    font-family: var(--font-mono);
    font-size: 10px;
    color: var(--color-text-muted);
    font-variant-numeric: tabular-nums;
  }

  /* 残留进程那一行：不是按钮 ⇒ 不冒充可点（没有输出、没有终端可接） */
  .bg-row.lo .bg-main {
    cursor: default;
  }
  .bg-row.lo .bg-main:hover {
    background: transparent;
  }

  /* 两组只在都有内容时出现；标题贴着各自那一组，不给空组留一行 */
  .bgm-head {
    padding: 5px 6px 2px;
    font-size: 10.5px;
    color: var(--color-text-muted);
  }
  .bgm-head:not(:first-child) {
    margin-top: 4px;
    border-top: 1px solid var(--color-border-weak);
  }

  .bg-go {
    flex: 0 0 auto;
    display: inline-flex;
    color: var(--color-text-faint);
  }
  .bg-main:hover .bg-go {
    color: var(--color-text-muted);
  }

  /* 行内右侧的删除 icon：点一下 = 停掉 + 从列表里摘掉。常显但用 faint 色，hover 才染红。 */
  .bg-del {
    flex: 0 0 auto;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 22px;
    height: 22px;
    margin-right: 3px;
    padding: 0;
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--color-text-faint);
    cursor: pointer;
    transition: color var(--transition-fast), background var(--transition-fast);
  }
  .bg-del:hover:not(:disabled) {
    background: var(--color-hover);
    color: var(--color-danger);
  }
  .bg-del:disabled {
    opacity: 0.4;
    cursor: not-allowed;
  }
</style>
