<script lang="ts">
  // 撤回确认框（2026-10-23 用户）：「先要给用户提示，哪些修改会撤回，给用户 diff 看，
  // 类似 git，用户确认后撤回会话同时撤回修改」。
  //
  // 两段式，跟后端 `POST /api/runs/rewind` 的 `preview` 开关一一对应：
  //   1. 打开就发 `preview: true`（只看不动）⇒ 文件清单 + 整段 diff + 会删几轮对话；
  //   2. 点「撤回」才发真请求 —— **不可撤销**（用户 2026-10-17 拍板「不让反悔」）。
  //
  // ⚠️ 清单和 diff 都出自**同一棵快照**（`RunRecord.snapshot` = 那一轮**开始前**的 tree），
  //    所以这里看到的每一条改动，就是点下去会消失的东西，不是另算一份。
  import { api, type RunFile } from '$lib/api/client';
  import { renderDiffInline, splitDiff } from '$lib/diff';
  import { activeConnection } from '$lib/stores/app.svelte';
  import { pushError } from '$lib/stores/errors.svelte';
  import Icon from '$lib/components/Icon.svelte';

  let {
    runId,
    connection = null,
    onclose,
    ondone
  }: {
    /// 要撤回的那一轮；`null` = 不显示弹窗。
    runId: string | null;
    /// 这一轮属于哪个连接；`null` = 回落全局 `activeConnection`（会话视图）。机器人时间线里
    /// 执行轮挂在机器人身份那条连接上，跟当前工作台选的可能不是同一条 ⇒ 调用方显式传。
    connection?: string | null;
    onclose: () => void;
    /// 真撤完了（调用方负责重拉会话）：撤了几个文件、删了几轮对话。
    ondone: (files: number, turns: number) => void;
  } = $props();

  let loading = $state(false);
  let preview = $state<{ files: RunFile[]; diff: string; turns: number } | null>(null);
  let err = $state<string | null>(null);
  let busy = $state(false);
  /// 按路径记「这个文件的 diff 展开了没有」
  let open = $state<Record<string, boolean>>({});

  $effect(() => {
    const id = runId;
    // 显式传的连接优先（机器人时间线）；没传回落全局 `activeConnection`（会话视图）。
    // 两者都是 `string | null` ⇒ 先收成局部再判空，别让 `string | null` 漏进接口参数。
    const conn = connection ?? activeConnection.name;
    if (!id) {
      preview = null;
      err = null;
      open = {};
      return;
    }
    if (!conn) {
      err = '还没选中员工';
      loading = false;
      return;
    }
    let alive = true;
    loading = true;
    err = null;
    preview = null;
    open = {};
    api
      .rewindPreview(conn, id)
      .then((p) => {
        if (alive) preview = p;
      })
      .catch((e) => {
        if (alive) err = e instanceof Error ? e.message : String(e);
      })
      .finally(() => {
        if (alive) loading = false;
      });
    return () => {
      alive = false;
    };
  });

  /// 路径 → 那一段 diff 原文（`splitDiff` 按 `diff --git` 切，b 侧路径就是清单里的 path）
  const diffOf = $derived.by(() => {
    const m = new Map<string, string>();
    for (const f of splitDiff(preview?.diff ?? '')) m.set(f.path, f.text);
    return m;
  });

  const files = $derived(preview?.files ?? []);
  const addTotal = $derived(files.reduce((n, f) => n + f.add, 0));
  const delTotal = $derived(files.reduce((n, f) => n + f.del, 0));
  const allOpen = $derived(files.length > 0 && files.every((f) => open[f.path]));

  function toggleAll() {
    const v = !allOpen;
    const next: Record<string, boolean> = {};
    for (const f of files) next[f.path] = v;
    open = next;
  }

  const STATUS_LABEL: Record<string, string> = {
    A: '新增',
    M: '修改',
    D: '删除',
    T: '类型'
  };

  async function confirm() {
    const conn = connection ?? activeConnection.name;
    if (!runId || !conn || busy) return;
    busy = true;
    try {
      const r = await api.rewind(conn, runId);
      ondone(r.files, r.turns);
    } catch (e) {
      pushError('ui', `撤回失败：${e instanceof Error ? e.message : String(e)}`);
    } finally {
      busy = false;
    }
  }
</script>

{#if runId}
  <div
    class="mask pj-in-fade"
    role="presentation"
    onclick={(e) => {
      if (e.target === e.currentTarget && !busy) onclose();
    }}
  >
    <div class="card pj-in-modal" role="dialog" aria-modal="true" aria-label="撤回这一轮">
      <div class="head">
        <strong>撤回这一轮</strong>
        <span class="spacer"></span>
        <button class="ghost" onclick={onclose} disabled={busy} title="关闭" aria-label="关闭">
          <Icon name="close" size={15} />
        </button>
      </div>

      <div class="body">
        {#if loading}
          <p class="dim">正在算会撤回哪些文件…</p>
        {:else if err}
          <p class="err">{err}</p>
        {:else if preview}
          <p class="lead">回到<strong>这一轮开始之前</strong>，撤了不能反悔；会删 <strong>{preview.turns}</strong> 轮对话。</p>

          {#if files.length === 0}
            <p class="dim">这一轮没改文件，只撤回对话。</p>
          {:else}
            <div class="sum">
              <span>会撤回 {files.length} 个文件</span>
              <span class="spacer"></span>
              {#if addTotal > 0}<b class="add">+{addTotal}</b>{/if}
              {#if delTotal > 0}<b class="del">−{delTotal}</b>{/if}
              <button class="link" onclick={toggleAll}>{allOpen ? '收起 diff' : '展开 diff'}</button>
            </div>

            <ul class="files">
              {#each files as f (f.path)}
                {@const text = diffOf.get(f.path) ?? ''}
                <li>
                  <button
                    class="row"
                    class:no-diff={!text}
                    onclick={() => { if (text) open[f.path] = !open[f.path]; }}
                    title={text ? (open[f.path] ? '收起这个文件的 diff' : '展开这个文件的 diff') : '二进制文件，没有 diff'}
                  >
                    <span class="st st-{f.status}" title={STATUS_LABEL[f.status] ?? f.status}>
                      {f.status}
                    </span>
                    <span class="p">{f.path}</span>
                    <span class="n">
                      {#if f.binary}
                        <b class="bin">二进制</b>
                      {:else}
                        {#if f.add > 0}<b class="add">+{f.add}</b>{/if}
                        {#if f.del > 0}<b class="del">−{f.del}</b>{/if}
                      {/if}
                    </span>
                    {#if text}<span class="chev" aria-hidden="true">{open[f.path] ? '▾' : '▸'}</span>{/if}
                  </button>
                  {#if text && open[f.path]}
                    <pre class="diff">{@html renderDiffInline(text, 'unified')}</pre>
                  {/if}
                </li>
              {/each}
            </ul>
          {/if}
        {/if}
      </div>

      <div class="foot">
        <span class="spacer"></span>
        <button class="dlg-btn" onclick={onclose} disabled={busy}>取消</button>
        <button class="dlg-btn danger" onclick={confirm} disabled={busy || loading || !!err || !preview}>
          {busy ? '撤回中…' : '撤回'}
        </button>
      </div>
    </div>
  </div>
{/if}

<style>
  /* 弹窗口径跟 SchedulePanel / BotConfigPanel 一致（遮罩 / 居中卡 / z-index 1100）。
     ⚠️ 别加 backdrop-filter —— WKWebView 里开下拉必卡死。 */
  .mask {
    position: fixed;
    inset: 0;
    z-index: 1100;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 24px;
    background: rgba(0, 0, 0, 0.42);
  }
  .card {
    display: flex;
    flex-direction: column;
    width: 100%;
    max-width: 620px;
    max-height: 82vh;
    background: var(--color-surface);
    border: 1px solid var(--color-border);
    border-radius: var(--radius-lg);
    box-shadow: 0 24px 64px rgba(0, 0, 0, 0.4);
    overflow: hidden;
  }
  .head {
    flex: 0 0 auto;
    display: flex;
    align-items: center;
    gap: 10px;
    height: 46px;
    padding: 0 12px 0 16px;
    border-bottom: 1px solid var(--color-border-weak);
    font-size: 13px;
    color: var(--color-text);
  }
  .head strong {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-weight: 600;
  }
  .spacer {
    flex: 1;
  }
  .ghost {
    flex: none;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 26px;
    height: 26px;
    padding: 0;
    border: none;
    border-radius: 6px;
    background: transparent;
    color: var(--color-text-muted);
    cursor: pointer;
    transition:
      background var(--transition-fast),
      color var(--transition-fast);
  }
  .ghost:hover:not(:disabled) {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .ghost:disabled {
    opacity: 0.5;
    cursor: default;
  }
  .body {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 14px 16px 16px;
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .lead {
    margin: 0;
    font-size: 12.5px;
    line-height: 1.6;
    color: var(--color-text-secondary);
  }
  .lead strong {
    color: var(--color-text);
    font-weight: 600;
  }
  .dim {
    margin: 0;
    font-size: 11.5px;
    color: var(--color-text-muted);
  }
  .err {
    margin: 0;
    font-size: 11.5px;
    line-height: 1.6;
    color: var(--color-danger);
    word-break: break-all;
  }

  /* 清单头：文件数 + 总行数 + 展开/收起 */
  .sum {
    display: flex;
    align-items: baseline;
    gap: 8px;
    font-size: 11.5px;
    color: var(--color-text-muted);
  }
  .sum .add,
  .sum .del {
    font-size: 11px;
    font-weight: 500;
  }
  .link {
    padding: 0;
    border: none;
    background: none;
    color: var(--color-text-muted);
    font-size: 11px;
    cursor: pointer;
    text-decoration: underline;
    text-underline-offset: 2px;
  }
  .link:hover {
    color: var(--color-text);
  }

  .files {
    list-style: none;
    margin: 0;
    padding: 0;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-md);
    overflow: hidden;
  }
  .files li + li {
    border-top: 1px solid var(--color-border-weak);
  }
  .row {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 100%;
    padding: 5px 9px;
    border: none;
    background: none;
    color: var(--color-text-secondary);
    font-family: var(--font-mono);
    font-size: 11px;
    line-height: 1.6;
    text-align: left;
    cursor: pointer;
    transition: background var(--transition-fast);
  }
  .row:hover {
    background: var(--color-hover);
  }
  .row.no-diff {
    cursor: default;
  }
  .row.no-diff:hover {
    background: none;
  }
  .st {
    flex: none;
    width: 14px;
    text-align: center;
    font-weight: 600;
  }
  .st-A {
    color: var(--color-success);
  }
  .st-D {
    color: var(--color-danger);
  }
  .st-M,
  .st-T {
    color: var(--color-text-muted);
  }
  .p {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .n {
    flex: none;
    font-size: 10.5px;
    white-space: nowrap;
  }
  .add {
    color: var(--color-success);
    font-weight: 400;
  }
  .del {
    color: var(--color-danger);
    font-weight: 400;
  }
  .bin {
    color: var(--color-text-muted);
    font-weight: 400;
  }
  .chev {
    flex: none;
    font-size: 9px;
    color: var(--color-text-muted);
    opacity: 0.6;
  }
  .row:hover .chev {
    opacity: 1;
  }

  /* 就地展开的 diff：跟对话流 `.tool-diff` 同一套上色（`.dl` / `.d-add` / `.d-del` / `.d-hunk`） */
  .diff {
    margin: 0;
    padding: 6px 0;
    background: var(--color-surface-sunken);
    border-top: 1px solid var(--color-border-weak);
    overflow-x: auto;
    max-height: 320px;
    overflow-y: auto;
    font-family: var(--font-mono);
    font-size: 11px;
    line-height: 1.5;
  }
  .diff :global(.dl) {
    display: block;
    padding: 0 8px 0 0;
    white-space: pre;
  }
  .diff :global(.dl-ln) {
    display: inline-block;
    width: 34px;
    min-width: 34px;
    padding-right: 8px;
    text-align: right;
    color: var(--color-text-muted);
    opacity: 0.55;
    user-select: none;
  }
  .diff :global(.dl-tx) {
    display: inline;
    white-space: pre;
  }
  .diff :global(.d-add) {
    background: rgba(91, 185, 139, 0.14);
  }
  .diff :global(.d-del) {
    background: rgba(235, 87, 87, 0.13);
  }
  .diff :global(.d-hunk) {
    background: var(--color-surface-sunken);
    color: var(--color-primary);
  }
  .diff :global(.d-hunk .dl-ln) {
    width: 0;
    min-width: 0;
    padding: 0;
  }

  .foot {
    flex: 0 0 auto;
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 10px 14px;
    border-top: 1px solid var(--color-border-weak);
    background: var(--color-surface-sunken);
  }
  /* 取消 / 撤回两个按钮走全站统一弹窗按钮（.dlg-btn / .dlg-btn.danger, 见 components.css） */
</style>
