<script lang="ts">
  // 左栏顶上那枚「等你答」—— 进程里**所有**还挂着等人确认 / 等人回答的条目，一处看全。
  //
  // 为什么要它（2026-11-01 用户批准的第 3 步）：输入框上方那张卡只画**当前选中的那一轮**。
  // 用户在别的会话、别的 hub 里，或者压根在别的App里时，卡住的那一条完全隐形 ——
  // 而所有卡都是常驻等人的，没人回来点，那一轮就一直停着。「在钉钉群里安排了任务，
  // 一直没回复，打开Projecty才发现原来在等授权」就是这件事。
  //
  // 挂在哪：左栏工具排（和「收起侧栏 / 全局搜索」同一排）—— 它在**所有视图**都常驻
  // （对话、自动化 hub、技能 hub），不像右栏那组图标要等右栏开着。没在等东西时**不画**，
  // 不占位置。
  //
  // 一行怎么答：确认框 = 拒绝 / 允许；问答题 = 直接点选项。要写「其他…」或看整段上下文，
  // 点那一行的会话名跳过去 —— 输入框上方那张完整的卡就在那里。
  import { onMount } from 'svelte';
  import { api, type PendingAsk } from '$lib/api/client';
  import { cardKind, KIND_LABEL } from '$lib/approval';
  import { dropPendingAsk, pendingAsks } from '$lib/stores/pending.svelte';
  import { loadThreads, openThread, threads } from '$lib/stores/chat.svelte';
  import { activeConnection, setActiveConnection } from '$lib/stores/app.svelte';
  import { showChat } from '$lib/stores/bots.svelte';
  import Icon from '$lib/components/Icon.svelte';

  let open = $state(false);
  let busy = $state<string | null>(null);
  let btn = $state<HTMLButtonElement | null>(null);
  let menu = $state<HTMLDivElement | null>(null);
  let menuStyle = $state('');

  const items = $derived(pendingAsks.items);

  // 「这是什么卡」一律问 `cardKind`，别在这里自己判断 —— 左栏是**展示**，
  // 它以前自己写 `isAsk = !!a.options?.length`，结果拆解图卡被当成确认框。
  // 判断只有 `$lib/approval` 那一份。所有卡都常驻，没有倒计时。

  async function resolve(id: string, allow: boolean) {
    busy = id;
    try {
      await api.approvalResolve(id, allow);
    } catch {
      /* 409 = 已经处理过（超时 / 那一轮停了），当无事发生 */
    } finally {
      busy = null;
    }
    // 本地先摘掉：刚按下的按钮不该等下一拍（2 秒）才从角标上掉下去
    dropPendingAsk(id);
  }

  async function answer(id: string, option: string) {
    busy = id;
    try {
      await api.askResolve(id, option);
    } catch {
      /* 同上 */
    } finally {
      busy = null;
    }
    dropPendingAsk(id);
  }

  /** 跳到那一轮：先切连接，再打开那条会话 —— 输入框上方那张完整的卡自然就在眼前了。 */
  async function goto(a: PendingAsk) {
    if (!a.thread_id) return;
    open = false;
    if (a.connection && a.connection !== activeConnection.name) {
      setActiveConnection(a.connection);
      await loadThreads();
    }
    // 群会话（机器人时间线）不在这份会话列表里 ⇒ 只切到那条连接，剩下的就地答。
    // 跳过去打开一个空会话，比跳不动更误导。
    if (!threads.items.some((t) => t.id === a.thread_id)) return;
    showChat();
    await openThread(a.thread_id);
  }

  /** 贴在按钮**下沿**往下弹（左栏工具排在顶上，往上没地方）。 */
  function place() {
    if (!btn) return;
    const r = btn.getBoundingClientRect();
    const w = Math.min(340, window.innerWidth - 16);
    menuStyle = `left:${Math.max(8, Math.min(r.left, window.innerWidth - w - 12))}px; top:${r.bottom + 6}px; width:${w}px;`;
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

  // 全答完了 ⇒ 浮层没有住户了，跟着收掉（按钮本身已经不画，别留一个悬空的框）
  $effect(() => {
    if (items.length === 0) open = false;
  });
</script>

{#if items.length > 0}
  <button
    class="pc"
    class:open
    bind:this={btn}
    onclick={toggle}
    title="待你处理（{items.length}）"
    aria-label="待你处理 {items.length} 条"
    aria-haspopup="true"
    aria-expanded={open}
  >
    <Icon name="chat" size={15} />
    <span class="pc-n">{items.length > 99 ? '99+' : items.length}</span>
  </button>

  {#if open}
    <div class="pcm" bind:this={menu} style={menuStyle} role="menu">
      <div class="pcm-list">
        {#each items as a (a.id)}
          {@const kind = cardKind(a)}
          <div class="pc-row">
            <!-- 这是**哪件事**在等：那一轮的原话 + 连接名；点它跳过去看全貌 -->
            {#if a.thread_id}
              <button
                class="pc-where"
                onclick={() => void goto(a)}
                title="跳到那一轮（输入框上方有完整的卡和「其他…」）"
              >
                <span class="pc-sess">{a.session || a.connection}</span>
                {#if a.session && a.connection}
                  <span class="pc-conn">{a.connection}</span>
                {/if}
                <span class="pc-go" aria-hidden="true"><Icon name="chevron-right" size={11} /></span>
              </button>
            {:else}
              <div class="pc-where pc-static">
                <span class="pc-sess">{a.session || a.connection}</span>
              </div>
            {/if}

            <div class="pc-q">{a.summary}</div>

            {#if kind === 'ask'}
              <div class="pc-opts">
                {#each a.options as opt}
                  <button
                    class="pc-opt"
                    title={opt.desc ? `${opt.label} · ${opt.desc}` : opt.label}
                    onclick={() => void answer(a.id, opt.label)}
                    disabled={busy === a.id}
                  >
                    {opt.label}
                  </button>
                {/each}
              </div>
            {/if}

            <div class="pc-foot">
              <span class="pc-timer">{KIND_LABEL[kind]}</span>
              {#if kind === 'decomp'}
                <!-- 拆解图不是「允许 / 拒绝」二选一：真正的决策在输入框上方那张卡的
                     「打开拆解图 → 确认建 N 个任务」上。这里只负责把人送过去。 -->
                <button class="pc-btn" onclick={() => void goto(a)} disabled={busy === a.id}>
                  去确认
                </button>
              {:else if kind === 'confirm'}
                <button class="pc-btn" onclick={() => void resolve(a.id, false)} disabled={busy === a.id}>
                  拒绝
                </button>
                <button class="pc-btn pc-yes" onclick={() => void resolve(a.id, true)} disabled={busy === a.id}>
                  允许
                </button>
              {/if}
            </div>
          </div>
        {/each}
      </div>
    </div>
  {/if}
{/if}

<style>
  /* 左栏工具排那两个图标钮的形态（同 `.ghost`：26px、无边框、hover 才起底） */
  .pc {
    position: relative;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 26px;
    height: 26px;
    padding: 0;
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--color-text-muted);
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .pc:hover,
  .pc.open {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .pc:focus-visible {
    outline: none;
    box-shadow: var(--color-focus-ring);
  }
  /* 角标：主色（和确认卡那道左边框同色 = 同一个概念同一个颜色）；
     红色留给铃铛那种「有新消息」，两回事别共用一种红。 */
  .pc-n {
    position: absolute;
    top: -2px;
    right: -3px;
    min-width: 13px;
    height: 13px;
    padding: 0 3px;
    border-radius: 999px;
    background: var(--color-primary);
    color: var(--color-on-primary);
    font-size: 9px;
    line-height: 13px;
    text-align: center;
    box-sizing: border-box;
    /* 溢出到按钮外一格 ⇒ 不收掉点击会盖住旁边的搜索钮 */
    pointer-events: none;
  }

  .pcm {
    position: fixed;
    z-index: 60;
    padding: 4px;
    border-radius: var(--radius-md);
    background: var(--color-surface-raised);
    box-shadow: var(--shadow-popover);
  }
  /* ⚠️ 必须点名 no-drag：左栏工具排在 mac 桌面窗口里是**拖窗区**
     （`+page.svelte` 给 `.left-tools` 设了 `app-region: drag`，只有里面的 button 被豁免）。
     浮层是 div，跟着继承 ⇒ 里面的按钮点下去变成拖着窗口走。 */
  :global(html.plat-mac-projecty) .pcm {
    -webkit-app-region: no-drag;
    app-region: no-drag;
  }
  .pcm-list {
    max-height: 60vh;
    overflow-y: auto;
  }

  .pc-row {
    padding: 7px 8px;
    border-radius: var(--radius-sm);
  }
  .pc-row + .pc-row {
    margin-top: 2px;
    border-top: 1px solid var(--color-border-weak);
  }

  .pc-where {
    display: flex;
    align-items: center;
    gap: 5px;
    width: calc(100% + 8px);
    margin: -2px -4px 3px -8px;
    padding: 2px 4px 2px 8px;
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    text-align: left;
    cursor: pointer;
    transition: background var(--transition-fast);
  }
  .pc-where:hover {
    background: var(--color-hover);
  }
  .pc-where:focus-visible {
    outline: none;
    box-shadow: var(--color-focus-ring);
  }
  .pc-static {
    cursor: default;
  }
  .pc-sess {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    font-size: 11px;
    color: var(--color-text-muted);
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .pc-conn {
    flex: 0 0 auto;
    font-size: 10px;
    color: var(--color-text-faint);
  }
  .pc-go {
    flex: 0 0 auto;
    display: inline-flex;
    color: var(--color-text-faint);
  }

  /* 问句：整段换行、可选中 —— 和输入框上方那张卡同一个规矩 */
  .pc-q {
    font-size: 12.5px;
    line-height: 1.45;
    color: var(--color-text);
    word-break: break-word;
    user-select: text;
  }

  .pc-opts {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
    margin-top: 6px;
  }
  .pc-opt {
    height: 22px;
    padding: 0 9px;
    border: 1px solid var(--color-border);
    border-radius: 999px;
    background: transparent;
    color: var(--color-text-secondary);
    font-size: 11.5px;
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .pc-opt:hover:not(:disabled) {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .pc-opt:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .pc-foot {
    display: flex;
    align-items: center;
    gap: 6px;
    margin-top: 7px;
  }
  .pc-timer {
    flex: 1;
    min-width: 0;
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font-size: 10.5px;
    color: var(--color-text-muted);
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }
  .pc-btn {
    flex: 0 0 auto;
    height: 24px;
    padding: 0 10px;
    border: 1px solid var(--color-border);
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--color-text-secondary);
    font-size: 11.5px;
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .pc-btn:hover:not(:disabled) {
    background: var(--color-hover);
    color: var(--color-text);
  }
  /* 允许 = 实心主操作，拒绝留描边（和输入框上方那张卡一样） */
  .pc-btn.pc-yes {
    border-color: transparent;
    background: var(--color-primary);
    color: var(--color-on-primary);
  }
  .pc-btn.pc-yes:hover:not(:disabled) {
    background: var(--color-primary-strong);
    color: var(--color-on-primary);
  }
  .pc-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }
</style>
