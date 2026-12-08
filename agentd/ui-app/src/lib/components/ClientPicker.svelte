<script lang="ts">
  // hero（空会话）输入框**框内**附件行里的客户端选择器：选「下一条新会话」用哪个
  // agent 跑（内置助手 / 本机 ACP agent，2026-10-22 用户，参考 Trae 输入框底带的 chip）。
  //
  // ⚠️ 客户端跟着会话走：选中写 `chat.pendingClient`，首条消息发出时随请求带给后端、
  //    落库到这条会话上。连接上不再有 client 一说 ⇒ 没挑 = 内置助手。
  // ACP-only（2026-11-21 用户拍板）：无 ACP 入口的 6 家已从后端客户端清单整段删除，
  //    这里只剩内置助手 + 5 家 ACP，没有「桌面客户端」那一节了。
  import { clients, loadClients, cfg, activeConnection } from '$lib/stores/app.svelte';
  import { chat, activeClient } from '$lib/stores/chat.svelte';
  import { api, type ClientStatus, type McpPlan } from '$lib/api/client';
  import { pushError } from '$lib/stores/errors.svelte';
  import { askConsent, type AskConsentOpts, type ConsentItem } from '$lib/dialog.svelte';
  import { toast } from '$lib/toast.svelte';
  import Icon from '$lib/components/Icon.svelte';
  import ClientIcon from '$lib/components/ClientIcon.svelte';
  import { portal } from '$lib/popover';

  let open = $state(false);
  let trig = $state<HTMLButtonElement | null>(null);
  let menuEl = $state<HTMLDivElement | null>(null);
  let menuStyle = $state('');
  // 正在为哪个客户端写入 MCP 配置（写入中禁再点，条目上转圈）。
  let busy = $state<string | null>(null);

  // 第一次点开才拉客户端列表（探测本机 CLI 要扫路径，别随页面加载白跑）
  $effect(() => {
    if (open && !clients.data) loadClients();
  });

  // 待选值：'' = 还没挑（= 内置助手）；生效值 = 两级取值后的最终客户端
  const pending = $derived(chat.pendingClient.trim());
  const effective = $derived(activeClient());

  // 可选项：后端已剔除无 ACP 的客户端，这里只剩内置助手 + 5 家 ACP。
  const options = $derived(
    (clients.data?.clients ?? []).filter((c) => c.id === 'assistant' || (c.headless && !!c.program_path))
  );

  function labelOf(id: string): string {
    if (id === 'assistant') return '内置助手';
    return (clients.data?.clients ?? []).find((c) => c.id === id)?.label ?? id;
  }

  function toggle() {
    if (!open && trig) {
      const r = trig.getBoundingClientRect();
      const w = Math.max(r.width, 240);
      // 估算菜单高，决定要不要翻上
      const rows = options.length;
      const h = Math.min(rows * 34 + 12, 380);
      const below = window.innerHeight - r.bottom;
      menuStyle =
        below < h + 8 && r.top > below
          ? `left:${r.left}px; width:${w}px; bottom:${window.innerHeight - r.top + 6}px;`
          : `left:${r.left}px; width:${w}px; top:${r.bottom + 6}px;`;
    }
    open = !open;
  }

  // ⚠️ 选中闸门（2026-10-23 用户）：本机 CLI 必须**已经写入本连接的 MCP 配置**才可用 ——
  //    写不进去（典型：配置文件被 root 占了，codex 的 config.toml 是 root:600）就等于
  //    「选了一跑必挂」，所以没接入的条目点选时**当场写入**，写成功才允许选中，失败弹
  //    统一错误窗、保持不选中。内置助手没有配置文件，天然免这步。
  //
  // ⚠️ 2026-10-25 加上「工具级授权」：Cursor 除了 `mcp.json` 还有一份
  //    `~/.cursor/cli-config.json` 的 `permissions.allow`，不放行的话它**每调一个 MCP
  //    工具都弹框问一次**（一个 server 几十个工具）。这是后加的能力 ⇒ 老用户
  //    `configured` 早就是 true 了，只看那个字段永远补不上，两个条件都得看。
  function needsSetup(c: ClientStatus) {
    // ⚠️ 写成 `=== false` 而不是 `!`：老后端的响应里没有这个字段，
    //    取反会变成「永远要重配」⇒ 每点一次都多写一遍。
    return !c.configured || c.permissions_ok === false;
  }

  /// 预演（`/api/mcp/plan`）→ 弹窗内容（人话）。**只列真要动的那些**。
  ///
  /// 两处文件是两件事：`mcp.json` 是「Projecty的工具装进去」，Cursor 那份
  /// `permissions.allow` 是「装进去之后别再逐个工具问」—— 用户有权分开看、分开拒。
  function consentOf(p: McpPlan): AskConsentOpts {
    const items: ConsentItem[] = [];
    if (!p.configured) {
      items.push({
        label: 'MCP 配置',
        value: p.path,
        note: p.will_create
          ? p.creates_dir
            ? '文件不存在，会连目录一起新建'
            : '文件不存在，会新建'
          : '已存在，原文件先备份一份再改'
      });
    }
    // 授权文件存在、但还没放行 ⇒ 这次会写它
    const permPath = p.permissions_path ?? '';
    const perm = !!permPath && !p.permissions_ok;
    if (perm) {
      items.push({
        label: '工具授权',
        value: permPath,
        note: `加一条 ${p.permissions_entry ?? ''}，只放开这一个 MCP server`
      });
    }
    // 「只补授权」是另一种语气：用户早就接过一次了，别说成「要改 N 处」
    const lead =
      perm && p.configured
        ? `只补工具授权，已有的 MCP 配置不动。${p.reload}`
        : `会改 ${items.length} 处文件。${p.reload}`;
    return {
      title: `接入 ${p.label}`,
      lead,
      items,
      snippet: p.configured ? undefined : p.snippet,
      ok: '同意并写入'
    };
  }

  /// 写入 MCP 配置的**唯一出口**（`pick` 用）。
  ///
  /// 顺序不能反：**先只读预演 → 弹窗让用户同意 → 才真写**。
  /// 2026-10-25 用户：「不管是写入 mcp-adapter 还是写入白名单，需要弹窗让用户同意或拒绝」
  /// —— 之前是点一下直接 `configureClient`，两个文件都静默写了。
  ///
  /// 返回 false = 用户拒绝 / 预演就过不去 / 写失败（调用方直接收摊，别继续选或唤起）。
  async function ensureConfigured(c: ClientStatus): Promise<boolean> {
    const conn = (cfg.data?.connection ?? []).find((x) => x.name === activeConnection.name);
    const body = {
      client: c.id,
      api_url: conn?.api_url ?? cfg.data?.api_url ?? '',
      api_key: conn?.api_key ?? '',
      mcp_path: clients.data?.mcp_path ?? null
    };
    busy = c.id;
    try {
      const p = await api.mcpPlan(body);
      // 现有配置解析不了 ⇒ 写进去也是坏的，别弹「同意」骗用户点，直接说清楚哪一处坏了
      if (!p.parse_ok) {
        pushError(
          'promise',
          `${p.path} 解析不了：${p.parse_error ?? '格式不认识'}。先手动修好这一处再接入。`
        );
        return false;
      }
      if (!(await askConsent(consentOf(p)))) return false; // 拒绝 ⇒ 一个字节都没写
      const r = await api.configureClient(body);
      if (!r.ok) {
        pushError('promise', `接入 ${c.label} 失败：${r.message}`);
        return false; // 菜单留着：条目上还是「未接入」，修好后可以再点
      }
      // ⚠️ 写成功 ≠ 全部生效：授权文件被 `permissions.deny` 压着、或那份文件解析不了，
      //    后端会在 message 里带 ⚠️ 说清楚。这种不能拿一条「已接入」糊过去。
      if (r.message.includes('⚠️')) pushError('promise', r.message);
      else toast('ok', `已接入 ${c.label}`);
      await loadClients(); // 刷掉「未接入」标记（顺手验证回读口径）
      return true;
    } catch (e) {
      pushError('promise', `接入 ${c.label} 失败：${e instanceof Error ? e.message : String(e)}`);
      return false;
    } finally {
      busy = null;
    }
  }

  async function pick(c: ClientStatus) {
    if (busy) return; // 有写入在跑，别叠着点
    if (c.id !== 'assistant' && needsSetup(c) && !(await ensureConfigured(c))) return;
    // 换 agent 后旧档位 id / value 可能完全不通用：先清待选配置，
    // 免得新 agent 的选项还没探回来时点到上一家的配置。
    if (chat.pendingClient !== c.id) chat.pendingAcpConfig = {};
    chat.pendingClient = c.id;
    open = false;
  }

  // 开着的时候：Esc / 外部滚动 / resize 都关掉（fixed 菜单不跟着滚）。菜单自己的滚动放行。
  $effect(() => {
    if (!open) return;
    const close = () => (open = false);
    const onScroll = (e: Event) => {
      const t = e.target as Node | null;
      if (t && menuEl && menuEl.contains(t)) return;
      close();
    };
    const key = (e: KeyboardEvent) => e.key === 'Escape' && close();
    window.addEventListener('scroll', onScroll, true);
    window.addEventListener('resize', close);
    window.addEventListener('keydown', key);
    return () => {
      window.removeEventListener('scroll', onScroll, true);
      window.removeEventListener('resize', close);
      window.removeEventListener('keydown', key);
    };
  });
</script>

<button
  bind:this={trig}
  class="cp-chip"
  type="button"
  onclick={toggle}
  title="新会话客户端：{labelOf(effective)}"
>
  <ClientIcon id={effective} size={12} />
  <span class="cp-name">{labelOf(effective)}</span>
  <span class="cp-chev" class:up={open}><Icon name="chevron-down" size={11} /></span>
</button>

{#if open}
  <div class="cp-bd" use:portal onclick={() => (open = false)} role="presentation"></div>
  <div class="cp-menu pj-in-pop" use:portal bind:this={menuEl} style={menuStyle} role="listbox">
    {#each options as c (c.id)}
      {@const on = pending === c.id || (c.id === 'assistant' && pending === '')}
      <button
        class="cp-item"
        class:on
        class:builtin={c.id === 'assistant'}
        role="option"
        aria-selected={on}
        disabled={busy !== null}
        onclick={() => void pick(c)}
      >
        <span class="cp-ico"><ClientIcon id={c.id} size={13} /></span>
        <span class="cp-item-name">
          {labelOf(c.id)}<span class="cp-kind" class:cli={c.id !== 'assistant'}
            >{c.id === 'assistant' ? '内置' : 'ACP'}</span
          >
        </span>
        {#if busy === c.id}
          <span class="cp-spin" title="正在写入 MCP 配置…" aria-label="写入中"></span>
        {:else if c.setup}
          <span class="cp-noconf" title={c.setup.hint}>{c.setup.label}</span>
        {:else if c.id !== 'assistant' && !c.configured}
          <span class="cp-noconf" title="没写入当前员工的 MCP 配置，点选当场写入">未接入</span>
        {:else if c.permissions_ok === false}
          <span class="cp-noconf" title="MCP 工具授权还没放行，点选当场写入">待放行</span>
        {:else if on}
          <span class="cp-check"><Icon name="check" size={13} /></span>
        {/if}
      </button>
    {:else}
      {#if !clients.data}
        <div class="cp-empty">正在探测本机客户端…</div>
      {/if}
    {/each}
  </div>
{/if}

<style>
  /* chip：跟 DirPicker 一套外观（小而淡，悬停才浮出来） */
  .cp-chip {
    display: inline-flex;
    align-items: center;
    align-self: flex-start;
    gap: 5px;
    max-width: 200px;
    padding: 3px 8px;
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--color-text-muted);
    font-size: 12px;
    cursor: pointer;
    transition:
      background var(--transition-fast),
      color var(--transition-fast);
  }
  .cp-chip:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .cp-name {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .cp-chev {
    display: inline-flex;
    transition: transform var(--transition-fast);
  }
  .cp-chev.up {
    transform: rotate(180deg);
  }

  /* 菜单：fixed 定位（hero 在滚动区里，absolute 会被裁），跟 DirPicker 一套外观 */
  .cp-bd {
    position: fixed;
    inset: 0;
    z-index: 1490;
  }
  .cp-menu {
    position: fixed;
    display: flex;
    flex-direction: column;
    max-height: 320px;
    overflow-y: auto;
    padding: 4px;
    background: var(--color-surface-raised);
    border-radius: var(--radius-md);
    box-shadow: var(--shadow-popover);
    z-index: 1500;
  }
  .cp-item {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 100%;
    padding: 6px 8px;
    border: none;
    border-radius: 5px;
    background: transparent;
    color: var(--color-text-secondary);
    cursor: pointer;
    text-align: left;
    transition:
      background var(--transition-fast),
      color var(--transition-fast);
  }
  .cp-item:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .cp-item.on {
    background: var(--color-primary-soft);
    color: var(--color-text);
  }
  .cp-ico {
    display: inline-flex;
    flex: 0 0 auto;
    color: var(--color-text-muted);
  }
  /* 内置助手整行跟本机 CLI 拉开：图标上主题色 + 名字后带实心「内置」徽章（CLI 是描边徽章） */
  .cp-item.builtin .cp-ico {
    color: var(--color-primary-strong);
  }
  .cp-kind {
    display: inline-block;
    margin-left: 6px;
    padding: 0 5px;
    border-radius: 999px;
    font-size: 10px;
    line-height: 15px;
    vertical-align: 1px;
    background: var(--color-primary-soft);
    color: var(--color-primary-strong);
  }
  .cp-kind.cli {
    background: transparent;
    border: 1px solid var(--color-border);
    color: var(--color-text-muted);
    line-height: 13px;
  }
  .cp-item-name {
    flex: 1;
    min-width: 0;
    font-size: 12.5px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  /* 没写入当前连接 MCP 配置的 CLI：琥珀描边小徽章（点它会当场写入，所以用 title 说明） */
  .cp-noconf {
    flex: none;
    padding: 0 5px;
    border: 1px solid var(--color-warning);
    border-radius: 999px;
    font-size: 10px;
    line-height: 13px;
    color: var(--color-warning);
  }
  .cp-check {
    display: inline-flex;
    flex: 0 0 auto;
    color: var(--color-success);
  }
  /* 写入中的等待圈 + 禁用态（别灰到看不见，只是告诉人「现在点不动」） */
  .cp-item:disabled {
    cursor: default;
    opacity: 0.75;
  }
  .cp-spin {
    flex: 0 0 auto;
    width: 10px;
    height: 10px;
    border: 1.5px solid var(--color-border-strong);
    border-top-color: var(--color-primary);
    border-radius: 50%;
    animation: cp-spin-rotate 0.8s linear infinite;
  }
  @keyframes cp-spin-rotate {
    to {
      transform: rotate(360deg);
    }
  }
  @media (prefers-reduced-motion: reduce) {
    .cp-spin {
      animation: none;
    }
  }
  .cp-empty {
    padding: 10px 12px;
    font-size: 12px;
    color: var(--color-text-muted);
  }
</style>
