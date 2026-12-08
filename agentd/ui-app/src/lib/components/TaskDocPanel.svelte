<script lang="ts">
  // 任务详情 tab：纯 iframe 裸壳，不带浏览器 chrome（地址栏 / 前进后退 / 控制台）。
  // URL 由 `task-doc` 出口换好票拼好（`?embed=1` 让网页端跳过 AppShell，只剩任务详情本体）。
  // 跟 WikiPanel 云端态同款：onload 跨域成功也会触发；X-Frame-Options / CSP 挡住则不触发
  // ⇒ 8s 后落到 blocked，给一个「在系统浏览器打开」的出口。
  import { api } from '$lib/api/client';
  import Icon from '$lib/components/Icon.svelte';
  import Empty from '$lib/components/Empty.svelte';
  import Loading from '$lib/components/Loading.svelte';

  let { initialUrl, active = false }: { initialUrl: string; active?: boolean } = $props();

  let src = $state('');
  let loaded = $state(false);
  let blocked = $state(false);
  let timer: ReturnType<typeof setTimeout> | undefined;
  let lastInitial = '';

  function clearTimer() {
    if (timer) {
      clearTimeout(timer);
      timer = undefined;
    }
  }

  function navigate(url: string) {
    clearTimer();
    src = '';
    loaded = false;
    blocked = false;
    src = url;
    // iframe 被挡 onload 不触发 ⇒ 超时兜底。
    timer = setTimeout(() => {
      if (!loaded) blocked = true;
    }, 8000);
  }

  // 单例 taskdoc tab：点另一条任务只换 payload ⇒ 在同一个 iframe 里导航过去。
  $effect(() => {
    if (initialUrl && initialUrl !== lastInitial) {
      lastInitial = initialUrl;
      navigate(initialUrl);
    }
  });

  function onLoad() {
    loaded = true;
    blocked = false;
    clearTimer();
  }

  async function openExternal() {
    if (!src) return;
    try {
      await api.openUrl(src);
    } catch { /* 用户取消 / 没有默认浏览器 */ }
  }
</script>

<div class="taskdoc" class:visible={active}>
  {#if !blocked && src}
    <iframe class="frame" {src} title="任务详情" onload={onLoad}></iframe>
  {/if}
  {#if !loaded && !blocked}
    <div class="load"><Loading size="lg" /></div>
  {/if}
  {#if blocked}
    <div class="blocked">
      <Empty icon="alert" text="任务详情暂不可用" size="sm" />
      <button class="ext" onclick={() => void openExternal()}>
        <Icon name="external" size={13} /> 在浏览器中打开
      </button>
    </div>
  {/if}
</div>

<style>
  .taskdoc {
    position: relative;
    width: 100%;
    height: 100%;
    display: none;
    background: var(--color-surface);
  }
  .taskdoc.visible {
    display: block;
  }
  .frame {
    width: 100%;
    height: 100%;
    border: 0;
    background: var(--color-surface);
  }
  .load,
  .blocked {
    position: absolute;
    inset: 0;
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .blocked {
    flex-direction: column;
    gap: 10px;
  }
  .ext {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    padding: 4px 10px;
    border: 1px solid var(--color-border-strong);
    border-radius: 4px;
    background: transparent;
    color: var(--color-text-secondary);
    font-size: 11px;
    cursor: pointer;
  }
  .ext:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
</style>
