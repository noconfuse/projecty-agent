<script lang="ts">
  import { cfg, activeConnection, setActiveConnection, connMenu, openSetupModal } from '$lib/stores/app.svelte';
  import { showGlobal } from '$lib/stores/bots.svelte';
  import type { Connection } from '$lib/api/client';
  import Icon from '$lib/components/Icon.svelte';
  import Empty from '$lib/components/Empty.svelte';
  import { portal } from '$lib/popover';

  // 连接管理。现在固定在左栏底栏 ⇒ 菜单要**向上**弹,而且用 `position:fixed` ——
  // 左栏为了折叠动效带 `overflow:hidden`,absolute 弹出的菜单会被裁掉。
  let rootEl: HTMLDivElement | undefined = $state();
  let menuStyle = $state('');

  function toggle() {
    if (!connMenu.open && rootEl) {
      const r = rootEl.getBoundingClientRect();
      const w = 216;
      const left = Math.max(8, Math.min(r.left, window.innerWidth - w - 8));
      menuStyle = `left:${left}px; bottom:${window.innerHeight - r.top + 4}px; width:${w}px;`;
    }
    connMenu.open = !connMenu.open;
  }

  function pick(name: string) {
    setActiveConnection(name);
    connMenu.open = false;
  }

  function edit(c: Connection) {
    connMenu.open = false;
    openSetupModal(c);
  }

  function addNew() {
    connMenu.open = false;
    openSetupModal();
  }

  function onBackdropClick(e: MouseEvent) {
    if (e.target === e.currentTarget) connMenu.open = false;
  }

  const activeConn = $derived(cfg.data?.connection.find((c) => c.name === activeConnection.name) ?? null);
  const activeConnected = $derived((activeConn?.api_key ?? '').trim() !== '');
  /// 「本机」没有 Key —— 不落盘、不能编辑，是没连上Projecty时本地能力的落点。
  const isLocal = (c: Connection) => !c.api_key.trim();
  /// 工作目录被删 / 移走的连接（软提示）：只在菜单里标个「目录」，详情走 title。
  /// 目录是外部状态，不该让整份配置进不去 —— 这条提示只引导用户去重新挑目录。
  const workdirBad = (name: string) => cfg.workdirProblems.find((p) => p.connection === name);
</script>

<div class="conn-menu-root" bind:this={rootEl}>
  <button
    class="trigger"
    onclick={toggle}
    aria-haspopup="menu"
    aria-expanded={connMenu.open}
    title={activeConn && !activeConnected ? '本机：未接入Projecty' : '切换员工'}
  >
    <span class="dot" class:ok={activeConn?.enabled}></span>
    <span class="name">{activeConnection.name ?? '未选员工'}</span>
    <span class="chevron" class:up={connMenu.open}><Icon name="chevron-down" size={12} /></span>
  </button>

  {#if connMenu.open}
    <div class="backdrop pj-in-fade" use:portal onclick={onBackdropClick} role="presentation"></div>
    <div class="menu pj-in-pop" use:portal style={menuStyle} role="menu">
      <div class="menu-head">我的员工</div>
      <!-- 全局视图是这个切换器里的「查看入口」，不是左栏动作菜单的一项。 -->
      <button
        class="overview-entry"
        onclick={() => {
          showGlobal();
          connMenu.open = false;
        }}
      >
        <Icon name="grid" size={14} />
        <span class="ov-title">全局视图</span>
        <Icon name="chevron-right" size={12} />
      </button>
      {#if cfg.data && cfg.data.connection.length > 0}
        <div class="menu-list">
          {#each cfg.data.connection as c (c.name)}
            {@const wd = workdirBad(c.name)}
            <div class="menu-item" class:active={c.name === activeConnection.name} role="menuitem" tabindex="0">
              <button class="pick" onclick={() => pick(c.name)}>
                <span class="dot" class:ok={c.enabled}></span>
                <span class="conn-name">{c.name}</span>
                {#if wd}
                  <span class="wd-alert" title={`工作目录不可用：${wd.reason}（${wd.workdir}），点「编辑」重新挑`}><Icon name="alert" size={13} /></span>
                {/if}
                {#if isLocal(c)}<span class="tag">本地</span>{/if}
              </button>
              {#if !isLocal(c)}
                <button
                  class="edit"
                  onclick={() => edit(c)}
                  title="编辑"
                  aria-label="编辑员工 {c.name}"><Icon name="edit" size={14} /></button>
              {/if}
            </div>
          {/each}
        </div>
      {:else}
        <Empty icon="link" text="还没有员工" size="sm" />
      {/if}
      <div class="menu-foot">
        <button class="add" onclick={addNew}><Icon name="plus" size={13} /> 添加员工</button>
      </div>
    </div>
  {/if}
</div>

<style>
  .conn-menu-root {
    position: relative;
    flex: 1;
    min-width: 0;
  }
  .trigger {
    display: flex;
    align-items: center;
    gap: 6px;
    width: 100%;
    height: 30px;
    padding: 0 8px;
    border: none;
    border-radius: 5px;
    background: transparent;
    color: var(--color-text-secondary);
    font-size: 12px;
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast);
    min-width: 0;
  }
  .trigger:hover,
  .trigger[aria-expanded='true'] {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--color-text-muted);
    flex: 0 0 auto;
  }
  .dot.ok {
    background: var(--color-success);
  }
  .name {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-weight: 500;
    text-align: left;
  }
  .chevron {
    display: inline-flex;
    color: var(--color-text-muted);
    transition: transform var(--transition-fast);
  }
  .chevron.up {
    transform: rotate(180deg);
  }

  .backdrop {
    position: fixed;
    inset: 0;
    z-index: 1490;
  }
  .menu {
    position: fixed;
    background: var(--color-surface-raised);
    border-radius: var(--radius-md);
    box-shadow: var(--shadow-popover);
    z-index: 1500;
    overflow: hidden;
  }

  .menu-head {
    padding: 8px 12px;
    font-size: 11px;
    font-weight: 600;
    color: var(--color-text-muted);
    letter-spacing: 0.06em;
    text-transform: uppercase;
    border-bottom: 1px solid var(--color-border-weak);
  }

  .overview-entry {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 100%;
    padding: 9px 12px;
    border: none;
    border-bottom: 1px solid var(--color-border-weak);
    background: transparent;
    color: var(--color-primary);
    font-family: var(--font-ui);
    font-size: 12.5px;
    text-align: left;
    cursor: pointer;
  }
  .overview-entry:hover {
    background: var(--color-hover);
  }
  .ov-title {
    flex: 1;
    min-width: 0;
    font-weight: 500;
  }

  .menu-list {
    max-height: 320px;
    overflow-y: auto;
  }
  .menu-item {
    display: flex;
    align-items: center;
    border-bottom: 1px solid var(--color-border-weak);
  }
  .menu-item:last-child {
    border-bottom: none;
  }
  /* hover / 激活都只由**这一行**上色：编辑键是 .pick 的兄弟，底色打在哪一个子控件上
     都会漏掉另一格。⚠️ 子控件不能再画一遍底色 —— 行底色 + 子控件底色叠起来是两层
     0.05（≈0.0975），跟没叠的那一格比就是一道亮边，看着像「断开」
     （2026-11-08 用户：「hover 时背景色和右侧 icon 还是断开的」）。 */
  .menu-item:hover {
    background: var(--color-hover);
  }
  .menu-item.active {
    background: var(--color-primary-soft);
  }
  .pick {
    flex: 1;
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 8px 12px;
    border: none;
    background: transparent;
    color: var(--color-text);
    font-size: 13px;
    cursor: pointer;
    text-align: left;
    min-width: 0;
  }
  /* 底色交给整行（`.menu-item:hover`）—— 这里只做文字反馈。 */
  .pick:hover {
    color: var(--color-text);
  }
  .conn-name {
    font-weight: 500;
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  /* 「本机」没有身份 —— 用一个轻标签说清它是什么，别让人以为这是一条能编辑的连接。 */
  .tag {
    flex: 0 0 auto;
    padding: 0 4px;
    border-radius: 3px;
    background: var(--color-hover);
    color: var(--color-text-muted);
    font-size: 10px;
    line-height: 16px;
  }
  /* 工作目录不可用：警告 icon。琥珀提醒，跟权限胶囊的警告态同一色系，不用红色（那会当成报错）。 */
  .wd-alert {
    display: inline-flex;
    flex: 0 0 auto;
    align-items: center;
    color: var(--color-warning);
  }
  .edit {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex: 0 0 auto;
    width: 28px;
    height: 28px;
    margin-right: 4px;
    border: none;
    border-radius: 5px;
    background: transparent;
    color: var(--color-text-muted);
    cursor: pointer;
    transition: background var(--transition-fast);
  }
  /* 同上：行底色已经有了，这里只让图标亮起来 —— 再画一层底色就是那格里的一块亮斑。 */
  .edit:hover {
    color: var(--color-text);
  }

  .menu-foot {
    padding: 4px;
    border-top: 1px solid var(--color-border-weak);
  }
  .add {
    display: flex;
    align-items: center;
    gap: 6px;
    width: 100%;
    padding: 7px 10px;
    border: none;
    border-radius: 5px;
    background: transparent;
    color: var(--color-primary);
    font-size: 12px;
    font-weight: 500;
    cursor: pointer;
    text-align: left;
    transition: background var(--transition-fast);
  }
  .add:hover {
    background: var(--color-hover);
  }
</style>