<script lang="ts">
  import { setupModal, closeSetupModal, saveConnection, deleteConnection, cfg } from '$lib/stores/app.svelte';
  import { refreshJobs } from '$lib/stores/bots.svelte';
  import { askConfirm } from '$lib/dialog.svelte';
  import type { Connection } from '$lib/api/client';
  import { api } from '$lib/api/client';
  import Icon from '$lib/components/Icon.svelte';
  import PasswordInput from '$lib/components/PasswordInput.svelte';

  // ⚠️ 连接表单**不选客户端**（2026-10-22 用户）：客户端跟着会话走 —— hero 起新会话时
  //    在输入框下的客户端选择器里挑，首条消息落库到会话、之后锁定。
  //    连接上不再有 `client`/`run` 字段，保存时也不带。

  let name = $state('');
  let apiKey = $state('');
  // 连接的默认目录：表单里**不给手选**（新建自动建、编辑只读展示），这里只是
  // 在打开编辑时把原值带回来，保存时原样带回 —— 不然一次保存就把已有目录清空了。
  let workdir = $state('');
  // 编辑时带回原值（不然一次保存就把它重置了）。
  let maxConcurrent = $state(10);
  let saving = $state(false);
  let deleting = $state(false);
  let error = $state<string | null>(null);
  /// 这条连接名下有什么 —— 删之前要回显，也用来判断「还有任务在跑」。
  let usage = $state<{ threads: number; jobs: number; bots: number; running: number } | null>(null);

  let nameInput = $state<HTMLInputElement | null>(null);

  /// 表单只在弹窗「打开的那一下」初始化。
  /// ⚠️ 不能写成 `$effect(() => { if (open) {...} })` —— 那个 effect 会追踪
  ///    `setupModal.editing` 的每个深层字段,任何相关 state 变动都会把它重跑,
  ///    把用户刚点的 tab 弹回去(表现为「点本机没反应」)。用上升沿守卫只初始化一次。
  let wasOpen = false;
  $effect(() => {
    const open = setupModal.open;
    if (open && !wasOpen) resetForm();
    wasOpen = open;
  });

  function resetForm() {
    const e = setupModal.editing;
    name = e?.name ?? '';
    apiKey = e?.api_key ?? '';
    workdir = e?.workdir ?? '';
    // 新建时默认跟后端一致（4）。以前这里写死 10，跟 `config.rs` 的默认值对不上 ——
    // 新建出来的连接一上手就比默认宽 1.5 倍（2026-11-04 用户：「UI 默认改成 4」）。
    maxConcurrent = e?.max_concurrent ?? 4;
    error = null;
    usage = null;
    if (e) void loadUsage(e.name);
    // 聚焦名称框(代替 autofocus —— a11y 不推荐)
    queueMicrotask(() => nameInput?.focus());
  }

  /// 编辑时先把这条连接名下的东西数出来：删除按钮的可用态和确认弹窗的回显都用这份。
  /// 拉不到（旧后端 / 网络）就当没有 —— 按钮照常可用，后端仍然会拦「还有任务在执行」。
  async function loadUsage(name: string) {
    try {
      const u = await api.connectionUsage(name);
      if (setupModal.editing?.name === name) usage = u;
    } catch {}
  }

  /// 删连接：后端把它名下的会话 / 执行记录 / 定时任务 / 机器人 / 记忆一并收掉。
  async function remove() {
    const e = setupModal.editing;
    if (!e || deleting) return;
    const parts = [
      usage?.threads ? `${usage.threads} 个任务` : '',
      usage?.jobs ? `${usage.jobs} 条定时任务` : '',
      usage?.bots ? `${usage.bots} 个机器人` : ''
    ].filter(Boolean);
    const tail = '，磁盘上的工作目录不动。';
    const body = parts.length
      ? `「${e.name}」的 ${parts.join('、')}会一并删除${tail}`
      : `「${e.name}」会从配置里删除${tail}`;
    if (!(await askConfirm('删除员工', body, { ok: '删除', danger: true }))) return;
    deleting = true;
    error = null;
    try {
      await deleteConnection(e.name);
      void refreshJobs();
    } catch (err) {
      error = err instanceof Error ? err.message : String(err);
    } finally {
      deleting = false;
    }
  }

  /// 这条连接的默认工作目录当前是否不可用（被删 / 移走 —— 外部状态，配置本身照常可读）。
  /// 编辑时按连接名认；且只在**当前 workdir 仍是那条失效目录**时提示 —— 用户重新选过之后
  /// 自动消掉。新建时还没落库，不会有 problem。
  const workdirBad = $derived(
    setupModal.editing
      ? cfg.workdirProblems.find(
          (p) => p.connection === setupModal.editing?.name && p.workdir === workdir.trim()
        )
      : undefined
  );

  /// 重新挑默认工作目录：系统原生目录框只能 Rust 进程弹（浏览器拿不到绝对路径）。
  /// 选到的目录必然存在，workdir 一更新，上面的失效警告就自动消失。
  async function pickWorkdir() {
    try {
      const r = await api.pickDir(workdir.trim() || undefined);
      if (r.path) workdir = r.path;
      else if (r.reason) error = r.reason;
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
  }

  const canSubmit = $derived(name.trim() !== '' && apiKey.trim() !== '');

  async function submit() {
    if (!canSubmit || saving) return;
    saving = true;
    error = null;
    try {
      const conn: Connection = {
        name: name.trim(),
        api_key: apiKey.trim(),
        max_concurrent: Math.max(1, Math.floor(maxConcurrent) || 4),
        wait_secs: 25,
        // 事件游标恒为续跑（2026-10-23 用户拍板：不给选，默认从上次位置继续）。
        on_start: 'resume',
        enabled: false,
        workdir: workdir.trim() || null
      };
      await saveConnection(conn);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      saving = false;
    }
  }

  function onBackdropClick(e: MouseEvent) {
    if (e.target === e.currentTarget) closeSetupModal();
  }
</script>

{#if setupModal.open}
  <div class="backdrop pj-in-fade" onclick={onBackdropClick} role="presentation">
    <div class="modal pj-in-modal" role="dialog" aria-modal="true" aria-labelledby="setup-title">
      <div class="modal-head">
        <h2 id="setup-title">
          {setupModal.editing ? '编辑员工' : '添加员工'}
        </h2>
        <button class="close" onclick={closeSetupModal} aria-label="关闭">
          <Icon name="close" size={15} />
        </button>
      </div>

      <div class="modal-body">
        <!-- ⚠️ 名字**建好就不能改**（2026-10-26 用户拍板：只禁掉改名，不改成 id 绑定）。
             连接没有 id，名字就是主键 —— 会话 / 执行历史按它分文件、定时任务和机器人
             都按它认人，改一次名等于换主键（曾经的表现：会话全消失）。想换名 = 新建一条。 -->
        <label class="fld">
          <span class="label">员工名称</span>
          <input autocapitalize="off" autocorrect="off" spellcheck="false"
            type="text"
            bind:this={nameInput}
            bind:value={name}
            placeholder="我的开发机"
            readonly={!!setupModal.editing}
            title={setupModal.editing ? '名字建好就不能改了' : undefined}
          />
        </label>

        <label class="fld">
          <span class="label">Projecty API Key</span>
          <PasswordInput bind:value={apiKey} label="Projecty API Key" placeholder="proj_…" />
        </label>

        <label class="fld">
          <span class="label">并发数</span>
          <input type="number" min="1" step="1" bind:value={maxConcurrent} />
        </label>

        <!-- 默认工作目录：编辑时可直接「更改」（2026-11-23 用户）；路径只读展示防手打错，
             用系统原生目录框挑。新建时后端在默认工作区根下按连接名自动建，不用选。 -->
        <div class="fld">
          <span class="label">默认工作目录</span>
          <div class="wd-auto" class:bad={!!workdirBad}>
            {#if setupModal.editing && workdir}
              <div class="wd-row">
                <code>{workdir}</code>
                <button class="wd-change" type="button" onclick={pickWorkdir}>更改</button>
              </div>
              {#if workdirBad}
                <!-- 目录被删 / 移走：一句说清，别啰嗦。改完目录警告自动消失。 -->
                <div class="wd-warn"><Icon name="alert" size={13} /> 目录已不存在，点「更改」重选</div>
              {/if}
            {:else}
              保存后自动创建：<code>~/.projecty/projecty/workspaces/{name.trim() || '员工名'}</code>
            {/if}
          </div>
        </div>

        {#if error}
          <div class="error">{error}</div>
        {/if}
      </div>

      <div class="modal-foot">
        {#if setupModal.editing}
          <span
            class="del-wrap"
            title={usage && usage.running > 0
              ? `还有 ${usage.running} 个任务在执行，先停下再删`
              : undefined}
          >
            <button
              class="dlg-btn danger del"
              type="button"
              onclick={() => void remove()}
              disabled={deleting || (usage?.running ?? 0) > 0}
            >
              {deleting ? '删除中…' : '删除员工'}
            </button>
          </span>
        {/if}
        <button class="dlg-btn" onclick={closeSetupModal} disabled={saving || deleting}>取消</button>
        <button class="dlg-btn primary" onclick={submit} disabled={!canSubmit || saving || deleting}>
          {saving ? '保存中…' : setupModal.editing ? '保存' : '开始办公'}
        </button>
      </div>
    </div>
  </div>
{/if}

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
    max-width: 440px;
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

  .modal-body {
    flex: 1;
    overflow-y: auto;
    padding: 18px;
    display: flex;
    flex-direction: column;
    gap: 14px;
  }

  /* 裸 label + 独立控件，容器**不是色块**（对齐群机器人 `.fld`：11px muted 小字）。
     ⚠️ 别叫 `.field` —— components.css 的全局 `.field` 是给控件的工具类
     （border + sunken 背景 + padding），打在容器上就是「一组一个色块」（2026-10-21 用户报）。 */
  .fld {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .label {
    font-size: 11px;
    color: var(--color-text-muted);
  }
  /* 名称裸 input：对齐全仓 36px 控件规格（globals 的 input 基线没定高）。
     只命中直接子代 —— .input-wrap 里的 input 有自己的一套。 */
  .fld > input {
    height: 36px;
    padding: 0 10px;
    border: 1px solid var(--color-border-weak);
    font-size: 12.5px;
  }
  /* 编辑时名字只读：仍然可选中 / 可复制，只是改不了（别用 disabled —— 那样连选都选不了，
     颜色也会被系统灰掉一档，看着像坏了）。 */
  .fld > input[readonly] {
    background: var(--color-surface-sunken);
    color: var(--color-text-muted);
    cursor: default;
  }

  /* 「连接的目录不手选」提示框（新建 = 预告自动创建；编辑 = 只读展示现有目录） */
  .wd-auto {
    padding: 8px 10px;
    border: 1px dashed var(--color-border);
    border-radius: var(--radius-md);
    background: var(--color-surface-sunken);
    font-size: 11.5px;
    line-height: 1.5;
    color: var(--color-text-muted);
    word-break: break-all;
  }
  .wd-auto code {
    font-family: var(--font-mono);
    font-size: 11px;
    color: var(--color-text-secondary);
  }
  /* 目录路径 + 「更改」按钮同一行：路径 flex 占满可换行，按钮固定在右侧。 */
  .wd-row {
    display: flex;
    align-items: flex-start;
    gap: 8px;
  }
  .wd-row code {
    flex: 1;
    min-width: 0;
  }
  .wd-change {
    flex: 0 0 auto;
    padding: 1px 7px;
    border: 1px solid var(--color-border);
    border-radius: var(--radius-sm);
    background: var(--color-surface);
    color: var(--color-text-secondary);
    font-size: 11px;
    cursor: pointer;
    transition:
      background var(--transition-fast),
      color var(--transition-fast);
  }
  .wd-change:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  /* 工作目录已失效（被删 / 移走）：整框标红 + 一行明确警告。 */
  .wd-auto.bad {
    border-color: var(--color-danger);
  }
  .wd-warn {
    display: flex;
    align-items: flex-start;
    gap: 5px;
    margin-top: 6px;
    color: var(--color-danger);
    font-size: 11px;
    line-height: 1.5;
  }
  .wd-warn :global(svg) {
    flex: 0 0 auto;
    margin-top: 1px;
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
  /* 删除靠左、主行动靠右（同一个弹窗里不叠两个重按钮）。 */
  .del-wrap {
    margin-right: auto;
    display: inline-flex;
  }
  /* 不可用时别接管 hover —— 原因挂在外面那层 span 的 title 上
     （disabled 的按钮自己不派发鼠标事件，原生 title 也就弹不出来）。 */
  .del:disabled {
    pointer-events: none;
  }
</style>