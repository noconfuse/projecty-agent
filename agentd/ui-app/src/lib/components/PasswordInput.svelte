<script lang="ts">
  import Icon from './Icon.svelte';

  // 统一密码输入框：眼睛 icon 在框内右侧，点击切换明文/密文。
  // 视觉镜像 .fld input / Dropdown trigger（36px / border-weak / radius-md / surface-sunken / 12.5px）。
  let {
    value = $bindable(),
    placeholder = '',
    label = '密码',
    disabled = false,
    class: klass = '',
    onblur = undefined,
  }: {
    value?: string;
    placeholder?: string;
    label?: string; // 用于 aria-label「显示/隐藏 {label}」
    disabled?: boolean;
    class?: string;
    onblur?: (() => void) | undefined;
  } = $props();

  // ⚠️ `value` **故意不给默认值**（不能写 `$bindable('')`）：只要 prop 带默认值，父组件
  //    又用 `bind:value={某个可能是 undefined 的字段}` 绑上来，Svelte 会直接抛
  //    `props_invalid_value` —— 生产构建里只显示一个 `https://svelte.dev/e/...` 链接，
  //    用户完全看不懂（2026-10-28 用户报「来回切下拉菜单就崩」）。
  //    现在「没传 / 传了 undefined」都当空串：读的时候补，写回去永远是字符串。
  const text = $derived(value ?? '');

  let show = $state(false);
</script>

<div class="pw {klass}">
  <input
    type={show ? 'text' : 'password'}
    value={text}
    oninput={(e) => (value = e.currentTarget.value)}
    {placeholder}
    {disabled}
    {onblur}
    autocomplete="off"
    spellcheck="false"
    autocapitalize="off"
    autocorrect="off"
  />
  <button
    class="pw-eye"
    type="button"
    {disabled}
    tabindex="-1"
    onclick={() => (show = !show)}
    title={show ? '隐藏' : '显示'}
    aria-label={show ? `隐藏${label}` : `显示${label}`}
  >
    <Icon name={show ? 'eye-off' : 'eye'} size={14} />
  </button>
</div>

<style>
  .pw {
    position: relative;
    display: flex;
    align-items: center;
  }
  .pw input {
    width: 100%;
    box-sizing: border-box;
    height: 36px;
    padding: 0 36px 0 10px; /* 右侧给眼睛腾位 */
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-md);
    background: var(--color-surface-sunken);
    color: var(--color-text);
    font-size: 12.5px;
    font-family: inherit;
    outline: none;
    transition: border-color var(--transition-fast);
  }
  .pw input:focus {
    border-color: var(--color-primary);
  }
  .pw input:disabled {
    opacity: 0.6;
  }
  .pw-eye {
    position: absolute;
    right: 5px;
    top: 50%;
    transform: translateY(-50%);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 24px;
    height: 24px;
    padding: 0;
    border: none;
    border-radius: 4px;
    background: transparent;
    color: var(--color-text-muted);
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .pw-eye:hover:not(:disabled) {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .pw-eye:disabled {
    opacity: 0.5;
    cursor: default;
  }
</style>
