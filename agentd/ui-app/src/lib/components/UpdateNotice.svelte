<!-- 主界面「发现新版本」提示条：贴在中栏顶部，不用进设置就能看到并更新。
     数据/动作来自 stores/updateNotice.svelte.ts —— 后台只发现不安装，
     这里的「更新」是唯一的换入入口。没新版 / 用户关掉过这个版本 → 不渲染。 -->
<script lang="ts">
  import Icon from '$lib/components/Icon.svelte';
  import {
    updateNotice,
    applyUpdate,
    dismissUpdate
  } from '$lib/stores/updateNotice.svelte';

  const shown = $derived(
    !!updateNotice.hint &&
      updateNotice.dismissedVersion !== updateNotice.hint.version
  );
  const installed = $derived(!!updateNotice.hint?.installed);
</script>

{#if shown && updateNotice.hint}
  <div class="update-notice" role="status">
    <span class="un-dot" class:ready={installed} aria-hidden="true"></span>
    <span class="un-text">
      {#if installed}
        新版本 <code>{updateNotice.hint.version}</code> 已就绪，重启生效
      {:else}
        发现新版本 <code>{updateNotice.hint.version}</code>
        {#if updateNotice.hint.requires_full_install}
          <span class="un-sub">需重新运行安装命令升级</span>
        {/if}
      {/if}
    </span>
    {#if !installed && !updateNotice.hint.requires_full_install}
      <button
        class="dlg-btn primary un-btn"
        type="button"
        disabled={updateNotice.busy}
        onclick={() => void applyUpdate()}
      >
        {updateNotice.busy ? '更新中…' : '更新'}
      </button>
    {/if}
    <button
      class="dlg-btn icon un-close"
      type="button"
      title="暂不提示"
      aria-label="暂不提示"
      onclick={dismissUpdate}
    >
      <Icon name="close" size={13} />
    </button>
  </div>
{/if}

<style>
  /* 一条细横幅，钉在中栏顶部（.center 的 flex 列里，排在内衬之前）。
     用 warning 色的低饱和底 —— 是提醒不是错误，别用 danger 红。 */
  .update-notice {
    flex: 0 0 auto;
    display: flex;
    align-items: center;
    gap: 8px;
    min-height: 34px;
    padding: 0 10px 0 12px;
    border-bottom: 1px solid color-mix(in srgb, var(--color-warning) 28%, var(--color-border-weak));
    background: color-mix(in srgb, var(--color-warning) 9%, var(--color-surface-sunken));
    color: var(--color-text-secondary);
    font-size: 12px;
  }
  .un-dot {
    flex: 0 0 auto;
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--color-warning);
  }
  .un-dot.ready {
    background: var(--color-success, var(--color-primary));
  }
  .un-text {
    flex: 1 1 auto;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .un-text code {
    font-family: var(--font-mono);
    color: var(--color-text);
  }
  .un-sub {
    margin-left: 6px;
    color: var(--color-warning);
  }
  .un-btn {
    flex: 0 0 auto;
    height: 24px;
    padding: 0 10px;
  }
  .un-close {
    flex: 0 0 auto;
    width: 24px;
    height: 24px;
  }
</style>
