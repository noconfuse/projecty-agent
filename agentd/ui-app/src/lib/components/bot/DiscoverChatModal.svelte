<script lang="ts">
  // 「发现群」弹窗：企微 / 钉钉配置共用这一份 —— 两家都没有列群 REST，
  // 选群 = 看机器人被动「见过」的群（状态接口的 seen_chats），在群里 @ 一句新群实时冒进列表。
  //
  // 弹窗自己持有：候选合并、新发现置顶、1s 轮询（顺手刷新全局 imSt）、30s 超时、
  // 「从列表删掉一个群」（走后端，内存源头在那儿）。父组件只给：当前见过的群、已绑定值、
  // 行内预选；确认时通过 `onconfirm(id, fresh)` 把「是不是新发现」带回去（企微要在绑定行
  // 挂「刚刚发现」标，钉钉不用）。
  import { onDestroy } from 'svelte';
  import { imSt } from '$lib/stores/bots.svelte';
  import { api } from '$lib/api/client';
  import Icon from '$lib/components/Icon.svelte';

  let {
    /// 状态键（飞书裸 app_id / 企微 `wecom:bot_id` / 钉钉 `dingtalk:client_id`）；
    /// 新建态为空串 ⇒ 弹窗按钮在父组件那边就是 disabled 的，不会真打开。
    statusKey,
    /// 全局轮询里这台机器人「见过」的群（最新在前）。弹窗轮询直接写全局 `imSt`，
    /// 父组件传的是 derived，下一拍自动跟上。
    seenChats = [],
    /// 已绑定但还没「见过」的 chatid（重启后列表清零等）也并进候选 —— 下拉得显示已配置的值。
    boundIds = [],
    /// 打开时预选的 chatid（绑定行里已有的值）。
    current = '',
    /// 取消 / 确认后关闭。
    onclose,
    /// 确认回填：`fresh` = 这个群是开弹窗之后才新发现的（父组件可据此挂「刚刚发现」标）。
    onconfirm,
    /// 在弹窗里删掉的恰好是本行已绑定的群 ⇒ 父组件把绑定行的 chat_id 也清掉。
    onforgetbound
  }: {
    statusKey: string;
    seenChats?: string[];
    boundIds?: string[];
    current?: string;
    onclose: () => void;
    onconfirm: (id: string, fresh: boolean) => void;
    onforgetbound?: (id: string) => void;
  } = $props();

  // 打开那一瞬间**冻结** `current` / `seenChats`（ignore 是有意的）：`baseline` 比它多出来的
  // 才算「新发现」，行里已绑的值要当默认选中 —— 跟着 prop 实时变就没法比了。
  // svelte-ignore state_referenced_locally
  let selChat = $state(current);
  let discoverTimedOut = $state(false);
  let forgetting = $state('');
  // svelte-ignore state_referenced_locally
  let baseline = new Set<string>(seenChats);
  let timer: ReturnType<typeof setInterval> | undefined;
  let deadline = Date.now() + 30_000;

  // 新发现的群 = 现在见过的 − 开弹窗那一刻见过的。derived 同时吃全局 5s 轮询和弹窗自己的 1s 轮询。
  const foundChats = $derived(seenChats.filter((id) => !baseline.has(id)));
  // 弹窗候选：新发现的置顶（带标），其余见过的 / 已绑定的跟在后面。
  const opts = $derived.by(() => {
    const fresh = foundChats.map((id) => ({ id, fresh: true }));
    const ids = [...seenChats];
    for (const id of boundIds) {
      if (id && !ids.includes(id)) ids.push(id);
    }
    const rest = ids
      .filter((id) => !foundChats.includes(id))
      .map((id) => ({ id, fresh: false }));
    return [...fresh, ...rest];
  });

  // 新群冒出来时，用户还没选就自动选中第一个新发现。
  $effect(() => {
    if (!selChat && foundChats.length) selChat = foundChats[0];
  });

  async function poll() {
    if (Date.now() > deadline) {
      if (timer) {
        clearInterval(timer);
        timer = undefined;
      }
      discoverTimedOut = true; // 弹窗留着：全局 5s 轮询还在刷新，新群来了照样冒进列表
      return;
    }
    try {
      imSt.data = await api.imStatus(); // 顺手刷新全局，别等 5s 那一拍
    } catch {
      // 一拍失败不算事，下一拍再来
    }
  }

  function retry() {
    if (timer) clearInterval(timer);
    discoverTimedOut = false;
    deadline = Date.now() + 30_000;
    void poll();
    timer = setInterval(() => void poll(), 1000);
  }

  // 从「见过的群」里删掉一个：得走后端（内存态源头在那儿，本地假装删了下一拍轮询
  // 就冒回来）。删的是本行已绑定的群 = 顺手把这条绑定也松开（「删除之前选中的」）。
  async function forgetChat(id: string) {
    if (forgetting || !statusKey) return;
    forgetting = id;
    try {
      await api.imForgetChat(statusKey, id);
      imSt.data = await api.imStatus(); // 立即刷新列表，别等下一拍轮询
    } catch {
      return; // 删失败就留着，别假装删了
    } finally {
      forgetting = '';
    }
    if (selChat === id) selChat = '';
    onforgetbound?.(id);
  }

  function confirm() {
    if (!selChat) return;
    onconfirm(selChat, foundChats.includes(selChat));
  }

  onDestroy(() => {
    if (timer) clearInterval(timer);
  });

  // 进来立刻拉一拍 + 起 1s 轮询。
  void poll();
  timer = setInterval(() => void poll(), 1000);
</script>

<div
  class="dm-mask pj-in-fade"
  role="presentation"
  onclick={(e) => {
    if (e.target === e.currentTarget) onclose();
  }}
>
  <div class="dm-card pj-in-modal" role="dialog" aria-modal="true" aria-label="发现群">
    <div class="head">
      <strong>发现群</strong>
      <span class="spacer"></span>
      <button class="ghost" onclick={onclose} title="关闭" aria-label="关闭">
        <Icon name="close" size={15} />
      </button>
    </div>
    <div class="dm-body">
      <div class="dm-guide">
        <span class="dm-icons" aria-hidden="true">
          <Icon name="chat" size={15} />
          <span class="dm-at">@</span>
          <Icon name="bot" size={15} />
        </span>
        <span class="dm-guide-txt">在群里 @ 机器人说一句，群就会出现在下面</span>
        {#if !discoverTimedOut}
          <span class="bp-spin" aria-hidden="true"></span>
        {/if}
      </div>
      {#if opts.length}
        <div class="dm-list">
          {#each opts as o (o.id)}
            <!-- 行本体是 div + role=button：里面还嵌着「删除」真按钮，button 套 button 不合法 -->
            <div
              class="dm-item"
              class:sel={selChat === o.id}
              role="button"
              tabindex="0"
              onclick={() => (selChat = o.id)}
              onkeydown={(e) => {
                if (e.key === 'Enter' || e.key === ' ') {
                  e.preventDefault();
                  selChat = o.id;
                }
              }}
            >
              <Icon name="chat" size={13} />
              <span class="dm-item-id">{o.id}</span>
              {#if o.fresh}
                <span class="bp-fresh">刚刚发现</span>
              {/if}
              {#if selChat === o.id}
                <Icon name="check" size={13} />
              {/if}
              <button
                class="dm-del"
                disabled={forgetting === o.id}
                title="从列表里删掉，再被 @ 会重新出现"
                aria-label="从列表里删掉"
                onclick={(e) => {
                  e.stopPropagation();
                  void forgetChat(o.id);
                }}
              >
                <Icon name="close" size={12} />
              </button>
            </div>
          {/each}
        </div>
      {:else if !discoverTimedOut}
        <div class="dm-waiting">机器人还没见过任何群，在等你的消息…</div>
      {/if}
      {#if discoverTimedOut}
        <p class="dm-timeout">
          等了 30 秒没收到新群：确认机器人已被拉进群、面板上的状态是「在线」。
          <button class="dm-retry" onclick={retry}>再试一次</button>
        </p>
      {/if}
    </div>
    <div class="foot">
      <span class="spacer"></span>
      <button class="dlg-btn" onclick={onclose}>取消</button>
      <button class="dlg-btn primary" disabled={!selChat} onclick={confirm}>确认</button>
    </div>
  </div>
</div>

<style>
  .dm-mask {
    position: fixed;
    inset: 0;
    z-index: 1400;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 24px;
    background: rgba(0, 0, 0, 0.42);
  }
  .dm-card {
    display: flex;
    flex-direction: column;
    width: 100%;
    max-width: 420px;
    max-height: 70vh;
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
  .dm-body {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 16px;
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  .dm-guide {
    display: flex;
    align-items: center;
    gap: 7px;
    font-size: 12px;
    color: var(--color-text-secondary);
  }
  .dm-icons {
    flex: none;
    display: inline-flex;
    align-items: center;
    gap: 3px;
    color: var(--color-text-muted);
  }
  .dm-at {
    font-size: 11px;
    font-weight: 700;
  }
  .dm-guide-txt {
    flex: 1;
    min-width: 0;
  }
  .dm-list {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .dm-item {
    display: flex;
    align-items: center;
    gap: 7px;
    min-height: 34px;
    padding: 0 10px;
       border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-md);
    background: var(--color-surface-sunken);
    color: var(--color-text);
    font-size: 12.5px;
    text-align: left;
    cursor: pointer;
    transition: border-color var(--transition-fast);
  }
  .dm-item:hover,
  .dm-item.sel {
    border-color: var(--color-primary);
  }
  .dm-item-id {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  /* 行尾「删掉这个群」：muted 小叉，hover 才上色（别跟选中的勾抢戏） */
  .dm-del {
    flex: none;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 20px;
    height: 20px;
    margin-right: -3px;
    padding: 0;
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--color-text-muted);
    cursor: pointer;
    transition:
      background var(--transition-fast),
      color var(--transition-fast);
  }
  .dm-del:hover:not(:disabled) {
    background: var(--color-hover);
    color: var(--color-danger);
  }
  .dm-del:disabled {
    opacity: 0.5;
    cursor: default;
  }
  .dm-waiting {
    padding: 26px 0;
    text-align: center;
    font-size: 12.5px;
    color: var(--color-text-muted);
  }
  .dm-timeout {
    margin: 0;
    font-size: 12px;
    line-height: 1.6;
    color: var(--color-warning);
  }
  .dm-retry {
    padding: 0;
    border: none;
    background: transparent;
    color: var(--color-primary);
    font-size: 12px;
    cursor: pointer;
  }
  .dm-retry:hover {
    text-decoration: underline;
  }
  /* 发现中的转圈（弹窗引导行用） */
  .bp-spin {
    flex: none;
    width: 12px;
    height: 12px;
    border: 1.5px solid var(--color-text-muted);
    border-top-color: transparent;
    border-radius: 50%;
    animation: bp-discover-spin 0.8s linear infinite;
  }
  @keyframes bp-discover-spin {
    to {
      transform: rotate(360deg);
    }
  }
  /* 「刚刚发现」标：认群用（wr_ / cid… 乱码分不清谁是谁） */
  .bp-fresh {
    flex: none;
    align-self: center;
    padding: 2px 6px;
    border-radius: var(--radius-sm);
    background: var(--color-success-bg, rgba(46, 160, 67, 0.12));
    color: var(--color-success, #2ea043);
    font-size: 10.5px;
    white-space: nowrap;
  }
  .ghost {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex: 0 0 auto;
    width: 28px;
    height: 28px;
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
  /* 底部操作条（与配置弹窗同一口径） */
  .foot {
    flex: 0 0 auto;
    display: flex;
    align-items: center;
    gap: 10px;
    height: 52px;
    padding: 0 16px;
    border-top: 1px solid var(--color-border-weak);
  }
  .dlg-btn {
    height: 30px;
    padding: 0 14px;
    border: 1px solid var(--color-border-weak);
    border-radius: 6px;
    background: transparent;
    color: var(--color-text-secondary);
    font-size: 12px;
    cursor: pointer;
  }
  .dlg-btn.primary {
    border-color: var(--color-primary);
    background: var(--color-primary);
    color: var(--color-on-primary);
    font-weight: 600;
  }
  .dlg-btn.primary:disabled {
    opacity: 0.6;
    cursor: default;
  }
</style>
