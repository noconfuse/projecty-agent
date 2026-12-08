<script lang="ts">
  import { page } from '$app/state';
  import { pushError } from '$lib/stores/errors.svelte';

  // 路由级错误也塞进统一面板(不重复推,靠 message 去重)
  $effect(() => {
    pushError('route', `${page.status} ${page.error?.message ?? ''}`.trim());
  });
</script>

<div class="err">
  <div class="code">{page.status}</div>
  <div class="msg pj-selectable">{page.error?.message ?? '未知错误'}</div>
  <div class="sub">右下角有错误详情面板</div>
</div>

<style>
  .err {
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    height: 100vh;
    gap: 8px;
    background: var(--color-bg);
    color: var(--color-text);
    font-family: var(--font-ui);
  }
  .code {
    font-size: 32px;
    font-weight: 600;
    color: var(--color-danger);
  }
  .msg {
    font-size: 13px;
    color: var(--color-text-secondary);
    max-width: 480px;
    text-align: center;
    word-break: break-word;
  }
  .sub {
    font-size: 12px;
    color: var(--color-text-muted);
  }
</style>
