<script lang="ts">
  // 选中一段文字后浮出来的那一枚按钮组：**复制到剪贴板 / 添加到对话**。
  //
  // 四处共用（右栏文件预览、右栏代码变更、右栏终端、中栏对话记录）：落点原先各写一套，
  // 同一件事三种贴法、三种底色 —— 收在这儿只留一份，位置算法在 `sel-tool.ts`。
  //
  // ⚠️ `onmousedown` 一律 preventDefault：按钮抢走焦点会把刚框好的选区弄没。
  //
  // 复制的结果**就地给**（这枚按钮自己变成「✓ 已复制」），不弹右上角 toast ——
  // 反馈落在离动作一屏远的地方等于没有反馈（2026-11-14 用户）。状态也只有这一份，
  // 以后再接一处不会各说各话。
  import { onDestroy, onMount } from 'svelte';
  import Icon from '$lib/components/Icon.svelte';
  import { shouldDismissSel } from '$lib/sel-tool';

  let {
    x,
    y,
    add,
    copy,
    dismiss
  }: {
    /// 浮标左上角（**父容器坐标**，由 `placeSelTool` 算出）
    x: number;
    y: number;
    /// 「添加到对话」
    add: () => void;
    /// 给了才画「复制」这一枚（右栏终端的选区 ⌘C 就够，不再多一个钮）。
    /// 返回**是否成功**：文案 / 图标 / 语义色统一由这里给，调用方只管写剪贴板。
    copy?: () => Promise<boolean>;
    /// 点浮标外面时收掉浮标（调用方把自己的 pick 清成 null）。
    dismiss: () => void;
  } = $props();

  // 浮标与浏览器选区是**两个源**：选区属于浏览器，点会话气泡 / 右栏面板 / 输入框时
  // 会被它清掉，浮标却没人收 —— 于是「选中丢了浮标还在」，更糟的是 mouseup 会拿
  // WebKit 残留的旧选区把浮标重新定位到鼠标点击处（实测中栏会话 / 右栏知识库都能复现）。
  // 捕获阶段挂全局 mousedown：点在浮标外就**清选区 + 收浮标**。清选区是关键 —— 不清的话
  // 紧接着的 mouseup 里 getSelection() 还有旧文字，浮标会被重新 place 回点击点。
  // 组件是 `{#if pick}` 挂的 ⇒ 挂载即浮标在、卸载即清理监听，生命周期天然对齐。
  onMount(() => {
    const onDown = (e: MouseEvent) => {
      // 点在浮标自己身上（正要按「添加 / 复制」）⇒ 交给按钮，位置别动、选区别清
      if (!shouldDismissSel(e.target)) return;
      window.getSelection()?.removeAllRanges();
      dismiss();
    };
    document.addEventListener('mousedown', onDown, true);
    return () => document.removeEventListener('mousedown', onDown, true);
  });

  type CopyState = 'idle' | 'ok' | 'fail';
  let copied = $state<CopyState>('idle');
  let timer: ReturnType<typeof setTimeout> | null = null;
  onDestroy(() => {
    if (timer) clearTimeout(timer);
  });

  async function doCopy() {
    const ok = (await copy?.()) ?? false;
    copied = ok ? 'ok' : 'fail';
    // 浮标不关（复制完常常还要「添加到对话」）⇒ 状态到点自己退回去，能连着用。
    if (timer) clearTimeout(timer);
    timer = setTimeout(() => (copied = 'idle'), 1600);
  }
</script>

<div class="sel-tool" style="left:{x}px; top:{y}px">
  {#if copy}
    <button
      class="sel-btn copy-btn"
      class:ok={copied === 'ok'}
      class:fail={copied === 'fail'}
      type="button"
      title={copied === 'fail' ? '复制失败，可以选中后按 ⌘C 手动复制' : '复制选中的内容'}
      aria-label={copied === 'ok' ? '已复制' : copied === 'fail' ? '复制失败' : '复制选中的内容'}
      aria-live="polite"
      onmousedown={(e) => e.preventDefault()}
      onclick={doCopy}
    >
      <Icon name={copied === 'ok' ? 'check' : copied === 'fail' ? 'alert' : 'copy'} size={14} />
      <span>{copied === 'ok' ? '已复制' : copied === 'fail' ? '复制失败' : '复制'}</span>
    </button>
  {/if}
  <button class="sel-btn" type="button" title="把选中的这段加进输入框" onmousedown={(e) => e.preventDefault()} onclick={add}>
    <Icon name="chat-plus" size={14} />
    <span>添加到对话</span>
  </button>
</div>

<style>
  /* 位置由 JS 按拖动方向算（贴外侧，别压住刚框好的那几行），见 `placeSelTool`。 */
  .sel-tool {
    position: absolute;
    z-index: 30;
    display: flex;
    align-items: center;
    gap: 4px;
    height: 34px;
    padding: 4px;
    border-radius: var(--radius-lg);
    /* 整个 chip 铺一层浅琥珀：--color-primary-soft 叠在 raised 卡面上，
       暗色主题得到「暗底透暖」、浅色主题得到淡琥珀奶油 —— 两枚按钮共用这一层，不各自上色。 */
    background-color: var(--color-surface-raised);
    background-image: linear-gradient(var(--color-primary-soft), var(--color-primary-soft));
    box-shadow: 0 0 0 1px var(--color-border-strong), 0 6px 18px rgba(0, 0, 0, 0.45);
  }
  /* 浅色主题投影换成中性墨色 —— 黑影在奶油底上会脏，token 里也是这么分叉的。 */
  :global(:root[data-theme='light']) .sel-tool {
    box-shadow: 0 0 0 1px var(--color-border-strong), 0 6px 18px rgba(30, 35, 32, 0.18);
  }
  .sel-btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 6px;
    height: 26px;
    padding: 0 10px;
    border: none;
    border-radius: var(--radius-md);
    background: transparent;
    color: var(--color-text-secondary);
    font-size: 12px;
    font-weight: 500;
    white-space: nowrap;
    cursor: pointer;
    transition: background-color var(--transition-fast), color var(--transition-fast);
  }
  /* 状态文案从 2 字变到 4 字：钉住宽度，点击那一刻浮标不会左右抽动，
     也不会撑破 `placeSelTool` 预算的宽度（按最长「复制失败」算）。 */
  .sel-btn.copy-btn {
    min-width: 90px;
  }
  /* 两枚按钮完全同等：默认都是 chip 的浅琥珀底 + 亮字，hover 都铺满琥珀 + 墨字。
     不设主次 —— 它们是两个动作，不是一个主操作配一个次级。
     实心琥珀 + 墨字对比度 7.6:1 过 WCAG AA。 */
  .sel-btn:hover {
    background-color: var(--color-primary);
    color: var(--color-on-primary);
  }
  /* 成功/失败不靠颜色单通道（WCAG 1.4.1）：图标 + 文案 + 语义色一起变。 */
  .sel-btn.ok {
    color: var(--color-success);
  }
  .sel-btn.fail {
    color: var(--color-danger);
  }
  /* 状态色优先于 hover 的中性字色，别一悬停就把「已复制」打回灰字。 */
  .sel-btn.ok:hover {
    color: var(--color-success);
  }
  .sel-btn.fail:hover {
    color: var(--color-danger);
  }
</style>
