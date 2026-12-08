<script lang="ts">
  // 「输入名字 / 确认删除」两个轻量弹窗的宿主 —— 挂在路由根部一次。
  //
  // 为什么要有：agentd 的 WKWebView 里 `window.prompt` / `window.confirm` 是**没实现**的
  // （点了没反应），所以文件树右键的「重命名 / 新建 / 删除」都得走自己画的框。
  //
  // 写法和旧 `page.html` 的 `fs_prompt` / `fs_confirm` 同一招：一个全局 store
  // （`dialog.svelte.ts`），任何组件 `askInput()/askConfirm()` 拿 Promise，这里负责画。
  import { dialog, dialogOk, dialogCancel } from '$lib/dialog.svelte';
  import Icon from '$lib/components/Icon.svelte';

  let inpEl = $state<HTMLInputElement | null>(null);

  // 风险弹窗的「我已了解」勾选。每次弹出新 risk 时归 false —— 上一次勾过不能带过来。
  let riskAck = $state(false);
  $effect(() => {
    if (dialog.risk) riskAck = false;
  });

  // 弹出来 ⇒ 聚焦 + 选中主名（`a.txt` 选 `a`，改名不用重打后缀；参考图行为）。
  $effect(() => {
    if (!dialog.input || !inpEl) return;
    const el = inpEl;
    // 等一帧：input 刚挂载，立刻 focus 会被浏览器吃掉
    requestAnimationFrame(() => {
      el.focus();
      const v = el.value;
      const dot = v.lastIndexOf('.');
      if (dot > 0) el.setSelectionRange(0, dot);
      else el.select();
    });
  });

  function onKey(e: KeyboardEvent) {
    if (e.key === 'Enter') {
      e.preventDefault();
      dialogOk();
    } else if (e.key === 'Escape') {
      e.preventDefault();
      dialogCancel();
    }
  }
</script>

{#if dialog.input}
  <!-- 起名 -->
  <div class="dlg-mask pj-in-fade" onclick={dialogCancel} role="presentation"></div>
  <div class="dlg pj-in-modal" role="dialog" aria-modal="true" aria-label={dialog.input.opts.title}>
    <div class="dlg-title">{dialog.input.opts.title}</div>
    <input
      bind:this={inpEl}
      class="dlg-in"
      bind:value={dialog.input.value}
      onkeydown={onKey}
      placeholder="输入名字"
      autocomplete="off"
      autocapitalize="off"
      spellcheck="false"
    />
    {#if dialog.input.err}
      <div class="dlg-err">{dialog.input.err}</div>
    {/if}
    <div class="dlg-ops">
      <button class="dlg-btn" onclick={dialogCancel}>取消</button>
      <button class="dlg-btn primary" onclick={dialogOk}>确定</button>
    </div>
  </div>
{:else if dialog.confirm}
  <!-- 二次确认 -->
  <div class="dlg-mask pj-in-fade" onclick={dialogCancel} role="presentation"></div>
  <div class="dlg pj-in-modal" role="alertdialog" aria-modal="true" aria-label={dialog.confirm.title}>
    <div class="dlg-title">{dialog.confirm.title}</div>
    <div class="dlg-body">{dialog.confirm.body}</div>
    <div class="dlg-ops">
      <button class="dlg-btn" onclick={dialogCancel}>取消</button>
      <button class="dlg-btn" class:danger={dialog.confirm.opts.danger} onclick={dialogOk}>
        {dialog.confirm.opts.ok ?? '确定'}
      </button>
    </div>
  </div>
{:else if dialog.consent}
  <!-- 写入前告知 + 同意（改的是用户本机配置文件，必须让用户看见改哪儿） -->
  <div class="dlg-mask pj-in-fade" onclick={dialogCancel} role="presentation"></div>
  <div class="dlg wide pj-in-modal" role="alertdialog" aria-modal="true" aria-label={dialog.consent.opts.title}>
    <div class="dlg-title">{dialog.consent.opts.title}</div>
    <div class="dlg-body">{dialog.consent.opts.lead}</div>
    <div class="dlg-items">
      {#each dialog.consent.opts.items as it, i (i)}
        <div class="dlg-item" class:warn={it.warn}>
          <div class="dlg-item-label">{it.label}</div>
          <div class="dlg-item-val">{it.value}</div>
          {#if it.note}<div class="dlg-item-note">{it.note}</div>{/if}
        </div>
      {/each}
    </div>
    {#if dialog.consent.opts.snippet}
      <details class="dlg-more">
        <summary>看要写进去的内容</summary>
        <pre class="dlg-snippet pj-selectable">{dialog.consent.opts.snippet}</pre>
      </details>
    {/if}
    <div class="dlg-ops">
      <button class="dlg-btn" onclick={dialogCancel}>取消</button>
      <button class="dlg-btn primary" onclick={dialogOk}>{dialog.consent.opts.ok ?? '同意并写入'}</button>
    </div>
  </div>
{:else if dialog.risk}
  <!-- 危险操作的风险确认（勾选「我已了解」才放行；2026-10-27 完全访问权限用） -->
  {@const r = dialog.risk.opts}
  <div class="dlg-mask pj-in-fade" onclick={dialogCancel} role="presentation"></div>
  <div class="dlg wide pj-in-modal" role="alertdialog" aria-modal="true" aria-label={r.title}>
    <div class="dlg-title risk-title">
      <span class="risk-badge" aria-hidden="true">!</span>
      {r.title}
    </div>
    <div class="dlg-body">{r.lead}</div>
    <div class="dlg-items risk-items">
      {#each r.items as it, i (i)}
        <div class="risk-row">
          <span class="risk-ico" aria-hidden="true"><Icon name={it.icon} size={14} /></span>
          <span class="risk-cell">
            <span class="risk-label">{it.label}</span>
            <span class="risk-note">{it.note}</span>
          </span>
        </div>
      {/each}
    </div>
    <label class="risk-ack">
      <input type="checkbox" bind:checked={riskAck} />
      <span>{r.ackLabel}</span>
    </label>
    <div class="dlg-ops">
      <button class="dlg-btn" onclick={dialogCancel}>取消</button>
      <button class="dlg-btn risk-ok" disabled={!riskAck} onclick={dialogOk}>{r.ok ?? '确认'}</button>
    </div>
  </div>
{/if}

<style>
  .dlg-mask {
    position: fixed;
    inset: 0;
    z-index: 1600;
    background: rgba(10, 10, 12, 0.4);
  }
  .dlg {
    position: fixed;
    top: 50%;
    left: 50%;
    transform: translate(-50%, -50%);
    z-index: 1601;
    display: flex;
    flex-direction: column;
    gap: 8px;
    width: 300px;
    max-width: calc(100vw - 48px);
    padding: 12px 14px;
    background: var(--color-surface-raised);
    border-radius: var(--radius-lg);
    box-shadow: var(--shadow-popover);
  }
  .dlg-title {
    font-size: 12.5px;
    font-weight: 600;
    color: var(--color-text);
  }
  .dlg-body {
    font-size: 12px;
    line-height: 1.6;
    color: var(--color-text-secondary);
    white-space: pre-wrap;
    word-break: break-word;
  }
  .dlg-in {
    width: 100%;
    box-sizing: border-box;
    height: 28px;
    padding: 0 8px;
    border: 1px solid var(--color-border-weak);
    border-radius: 6px;
    background: var(--color-surface);
    color: var(--color-text);
    font-size: 12px;
    outline: none;
  }
  .dlg-in:focus {
    border-color: var(--color-border-strong);
  }
  .dlg-err {
    font-size: 11px;
    color: var(--color-danger);
  }
  /* 写入前告知：路径太长，300px 会折成一团 ⇒ 单独放宽一档 */
  .dlg.wide {
    width: 460px;
  }
  .dlg-items {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .dlg-item {
    padding: 6px 8px;
    border-radius: 6px;
    background: var(--color-surface);
    border: 1px solid var(--color-border-weak);
  }
  .dlg-item.warn {
    border-color: var(--color-warning);
  }
  .dlg-item-label {
    font-size: 10.5px;
    color: var(--color-text-faint);
    margin-bottom: 2px;
  }
  .dlg-item-val {
    font-family: var(--font-mono, ui-monospace, monospace);
    font-size: 11px;
    line-height: 1.5;
    color: var(--color-text);
    word-break: break-all;
  }
  .dlg-item-note {
    font-size: 11px;
    line-height: 1.5;
    color: var(--color-text-muted);
    margin-top: 3px;
  }
  .dlg-item.warn .dlg-item-note {
    color: var(--color-warning);
  }
  .dlg-more {
    font-size: 11.5px;
    color: var(--color-text-secondary);
  }
  .dlg-more summary {
    cursor: pointer;
    user-select: none;
  }
  .dlg-snippet {
    margin: 6px 0 0;
    padding: 8px;
    max-height: 180px;
    overflow: auto;
    border-radius: 6px;
    background: var(--color-surface-sunken);
    font-family: var(--font-mono, ui-monospace, monospace);
    font-size: 10.5px;
    line-height: 1.5;
    color: var(--color-text-secondary);
    white-space: pre-wrap;
    word-break: break-all;
  }
  .dlg-ops {
    display: flex;
    justify-content: flex-end;
    gap: 6px;
    margin-top: 2px;
  }

  /* ── 风险确认弹窗（参考 2026-10-27 用户截图：警示标题 + 能力三条 + 勾选门控） ── */
  .risk-title {
    display: flex;
    align-items: center;
    gap: 7px;
  }
  .risk-badge {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 16px;
    height: 16px;
    flex: 0 0 auto;
    border-radius: 50%;
    background: var(--color-danger);
    color: #fff;
    font-size: 11px;
    font-weight: 700;
    line-height: 1;
  }
  .risk-items {
    gap: 8px;
  }
  .risk-row {
    display: flex;
    align-items: flex-start;
    gap: 9px;
    padding: 8px 10px;
    border-radius: 8px;
    background: var(--color-surface);
    border: 1px solid var(--color-border-weak);
  }
  .risk-ico {
    flex: 0 0 auto;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    /* 跟第一行标签对齐（图标是 14px 线条，比 12px 粗体字略高一点）。
       颜色用 secondary 不用 muted：13px 线条在 muted 下细节几乎糊掉（实测）。 */
    padding-top: 1px;
    color: var(--color-text-secondary);
  }
  .risk-cell {
    display: flex;
    flex-direction: column;
    gap: 1px;
    min-width: 0;
  }
  .risk-label {
    font-size: 12px;
    font-weight: 600;
    color: var(--color-text);
  }
  .risk-note {
    font-size: 11px;
    line-height: 1.55;
    color: var(--color-text-muted);
  }
  .risk-ack {
    display: flex;
    align-items: center;
    gap: 7px;
    font-size: 12px;
    color: var(--color-text);
    cursor: pointer;
    user-select: none;
  }
  .risk-ack input {
    width: auto;
    flex: 0 0 auto;
    margin: 0;
    accent-color: var(--color-danger);
    cursor: pointer;
  }
  /* 确认键：**实心危险色** —— 它是这个弹窗的主操作。
     ⚠️ 不用全局 `.dlg-btn.danger`（那是描边样式，`RewindModal` 也在用）：
     描边 + `opacity:.5` 的 disabled 在暗色下几乎读不出「这是一颗按钮」，
     跟产品其它主操作（琥珀实心 `primary`）也不是一个量级。 */
  .risk-ok {
    background: var(--color-danger);
    border-color: transparent;
    color: #fff;
  }
  .risk-ok:hover:not(:disabled) {
    background: var(--color-danger);
    border-color: transparent;
    color: #fff;
    filter: brightness(1.08);
  }
  .risk-ok:disabled {
    /* 勾选前：淡一档但仍看得出是实心主按钮（比全局 0.5 的描边按钮清楚） */
    opacity: 0.4;
  }
</style>
