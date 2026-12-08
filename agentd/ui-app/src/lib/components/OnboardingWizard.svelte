<script lang="ts">
  // 首跑引导（弹窗 + 分步器）：① 添加连接 → ② 配置内置大模型 → 开始工作。
  //
  // ⚠️ **不存「走到第几步」**：每一步配没配齐直接看配置 ——
  //    第一步写完 `putConnection` 落了盘，`cfg.data` 一变就自动进第二步；
  //    第二步写完 provider，两件都齐，这个弹窗自己收起。
  //    「本机」永远在连接列表里（后端补的），所以第一步的判据是**有 key 的真连接**，
  //    不是 `connection.length > 0`。
  import {
    cfg,
    onboarding,
    closeOnboarding,
    putConnection,
    saveProviderKey
  } from '$lib/stores/app.svelte';
  import type { Connection } from '$lib/api/client';
  import type { ProviderFormValue } from '$lib/provider-config';
  import Icon from '$lib/components/Icon.svelte';
  import PasswordInput from '$lib/components/PasswordInput.svelte';
  import ProviderKeyForm from '$lib/components/ProviderKeyForm.svelte';

  const hasConn = $derived(
    cfg.data?.connection.some((c) => c.api_key.trim() !== '') ?? false
  );
  const hasKey = $derived(
    Object.values(cfg.data?.assistant.keys ?? {}).some((k) => (k.api_key ?? '').trim() !== '')
  );
  const step = $derived(hasConn ? 2 : 1);

  // 两件都齐 ⇒ 收起，回到对话开始工作（第二步保存成功后走到这里）。
  $effect(() => {
    if (onboarding.open && hasConn && hasKey) closeOnboarding();
  });

  // ── 第一步：添加连接（并发数 / 目录都走默认，之后在连接弹窗里改）──
  let name = $state('');
  let apiKey = $state('');
  let connErr = $state('');
  let savingConn = $state(false);

  const canSubmitConn = $derived(name.trim() !== '' && apiKey.trim() !== '');

  async function submitConn() {
    if (!canSubmitConn || savingConn) return;
    savingConn = true;
    connErr = '';
    try {
      const conn: Connection = {
        name: name.trim(),
        api_key: apiKey.trim(),
        max_concurrent: 4,
        wait_secs: 25,
        on_start: 'resume',
        enabled: false,
        workdir: null
      };
      await putConnection(conn, false);
    } catch (e) {
      connErr = e instanceof Error ? e.message : String(e);
    } finally {
      savingConn = false;
    }
  }

  // ── 第二步：配置内置大模型（表单与「设置 → 模型」同一个，不另写一份）──
  let modelErr = $state('');

  async function submitModel(v: ProviderFormValue) {
    modelErr = '';
    try {
      await saveProviderKey(v);
    } catch (e) {
      modelErr = e instanceof Error ? e.message : String(e);
    }
  }

  function onBackdropClick(e: MouseEvent) {
    if (e.target === e.currentTarget) closeOnboarding();
  }
</script>

<div class="backdrop pj-in-fade" onclick={onBackdropClick} role="presentation">
  <div class="modal pj-in-modal" role="dialog" aria-modal="true" aria-labelledby="ob-title">
    <div class="modal-head">
      <h2 id="ob-title">准备工作</h2>
      <button class="close" onclick={closeOnboarding} aria-label="关闭">
        <Icon name="close" size={15} />
      </button>
    </div>

    <!-- 分步器：做完的一步打勾，当前步高亮，中间的线跟着变绿。 -->
    <ol class="steps" aria-label="开始工作的步骤">
      <li
        class="step"
        class:done={hasConn}
        class:cur={step === 1}
        aria-current={step === 1 ? 'step' : undefined}
      >
        <span class="no">{#if hasConn}<Icon name="check" size={11} />{:else}1{/if}</span>
        <span class="cap">添加员工</span>
      </li>
      <li class="rail" class:done={hasConn} aria-hidden="true"></li>
      <li
        class="step"
        class:done={hasKey}
        class:cur={step === 2}
        aria-current={step === 2 ? 'step' : undefined}
      >
        <span class="no">{#if hasKey}<Icon name="check" size={11} />{:else}2{/if}</span>
        <span class="cap">配置内置大模型</span>
      </li>
    </ol>

    {#if step === 1}
      <div class="modal-body">
        <label class="fld">
          <span class="label">员工名称</span>
          <input autocapitalize="off" autocorrect="off" spellcheck="false" type="text" bind:value={name} placeholder="我的开发机" />
        </label>
        <label class="fld">
          <span class="label">Projecty API Key</span>
          <PasswordInput bind:value={apiKey} label="Projecty API Key" placeholder="proj_…" />
        </label>
        {#if connErr}
          <div class="error">{connErr}</div>
        {/if}
      </div>
      <div class="modal-foot">
        <button class="dlg-btn" type="button" onclick={closeOnboarding}>稍后</button>
        <button
          class="dlg-btn primary"
          type="button"
          onclick={submitConn}
          disabled={!canSubmitConn || savingConn}
        >
          {savingConn ? '保存中…' : '下一步'}
        </button>
      </div>
    {:else}
      <div class="modal-body">
        {#if modelErr}
          <div class="error">{modelErr}</div>
        {/if}
        <ProviderKeyForm
          submitLabel="开始工作"
          cancelLabel="稍后"
          onDone={(v) => void submitModel(v)}
          onCancel={closeOnboarding}
        />
      </div>
    {/if}
  </div>
</div>

<style>
  .backdrop {
    position: fixed;
    inset: 0;
    background: var(--color-scrim);
    display: flex;
    align-items: center;
    justify-content: center;
    z-index: 1000;
    padding: 24px;
  }
  .modal {
    width: 100%;
    max-width: 560px;
    background: var(--color-surface);
    border: 1px solid var(--color-border);
    border-radius: var(--radius-lg);
    box-shadow: var(--shadow-modal);
    display: flex;
    flex-direction: column;
    max-height: calc(100vh - 48px);
  }
  .modal-head {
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
    width: 24px;
    height: 24px;
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--color-text-muted);
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .close:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }

  /* ── 分步器 ── */
  .steps {
    display: flex;
    align-items: center;
    gap: 8px;
    margin: 0;
    padding: 12px 18px;
    list-style: none;
    border-bottom: 1px solid var(--color-border-weak);
  }
  .step {
    display: flex;
    align-items: center;
    gap: 6px;
    font-size: 12px;
    color: var(--color-text-muted);
  }
  .step.cur {
    color: var(--color-text);
    font-weight: 500;
  }
  .cap {
    white-space: nowrap;
  }
  .no {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 18px;
    height: 18px;
    border: 1px solid var(--color-border);
    border-radius: 50%;
    font-size: 10.5px;
    flex: 0 0 auto;
  }
  .step.cur .no {
    border-color: var(--color-primary);
    color: var(--color-primary);
  }
  .step.done .no {
    border-color: transparent;
    background: color-mix(in srgb, var(--color-success) 14%, transparent);
    color: var(--color-success);
  }
  .step.done .cap {
    color: var(--color-text-secondary);
  }
  .rail {
    flex: 1;
    height: 1px;
    background: var(--color-border-weak);
  }
  .rail.done {
    background: color-mix(in srgb, var(--color-success) 35%, transparent);
  }

  .modal-body {
    flex: 1;
    overflow-y: auto;
    padding: 18px;
    display: flex;
    flex-direction: column;
    gap: 14px;
  }

  /* 裸 label + 独立控件，容器不是色块（与连接弹窗同一套）。 */
  .fld {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .label {
    font-size: 11px;
    color: var(--color-text-muted);
  }
  .fld > input {
    height: 36px;
    padding: 0 10px;
    border: 1px solid var(--color-border-weak);
    font-size: 12.5px;
  }

  .error {
    padding: 8px 10px;
    background: var(--color-surface-sunken);
    border: 1px solid var(--color-danger);
    border-radius: var(--radius-md);
    color: var(--color-danger);
    font-size: 12px;
    line-height: 1.4;
    word-break: break-word;
  }

  .modal-foot {
    display: flex;
    justify-content: flex-end;
    gap: 8px;
    padding: 12px 18px;
    border-top: 1px solid var(--color-border-weak);
  }
</style>