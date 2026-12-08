<script lang="ts">
  // 「本机」作用域里，需要Projecty身份的面板统一用这一块说明 —— 一个状态、一个动作。
  // 不出空列表、不给「重试」：没连上不是请求失败，重试多少次都一样。
  import { openSetupModal } from '$lib/stores/app.svelte';

  let { what = '这个面板', compact = false }: { what?: string; compact?: boolean } = $props();
</script>

<div class="nc" class:compact>
  <span class="line">{what}需要Projecty员工。</span>
  <button onclick={() => openSetupModal()}>添加员工</button>
</div>

<style>
  .nc {
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 10px;
    padding: 28px 16px;
    color: var(--color-text-muted);
    font-size: 12px;
    text-align: center;
  }
  .nc.compact {
    flex-direction: row;
    justify-content: flex-start;
    padding: 10px 12px;
    text-align: left;
  }
  .line {
    line-height: 1.5;
  }
  .nc button {
    flex: 0 0 auto;
    padding: 4px 10px;
    border: 1px solid var(--color-border);
    border-radius: 5px;
    background: transparent;
    color: var(--color-text-secondary);
    font-size: 12px;
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .nc button:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
</style>