<script lang="ts">
  import Empty from './Empty.svelte';
  import Loading from './Loading.svelte';
  // 右栏「后台输出」：**前台跑满超时转后台**的管道任务的只读视图。
  //
  // ⚠️ 正常 `run_command(background: true)` 的任务是 PTY，点开走 `TermPanel` 真终端；
  //    只有这类已经跑成管道的进程没法再变成终端 —— 只能看输出，敲不了命令。
  //
  // 数据走 `GET /api/background/log?id=`(全量尾巴 64KB，不是条幅那份 8KB 的轮询截断)。
  import { api, type BackgroundLog } from '$lib/api/client';
  import { streamBody } from '$lib/streamBody';
  import type { Stick } from '$lib/stick';

  let { id, active = true }: { id: string; active?: boolean } = $props();

  let log = $state<BackgroundLog | null>(null);
  let err = $state('');
  let loading = $state(true);
  let busy = $state(false);
  /// 本地点过「停止」⇒ 不等后端那 400ms 的退出探测，立刻按已停显示（下一次拉取兜底）
  let stopped = $state(false);
  let bodyEl = $state<HTMLDivElement | null>(null);
  const running = $derived(!!log?.running && !stopped);
  const exit = $derived(log?.exit_code ?? null);

  /// 贴底判据跟主会话、思考块共用 `$lib/stick`（用户意图 + 内容/视口变化）。
  /// 创建/销毁在 `use:streamBody`（onstick 交句柄）；内容是 `<pre>` 或占位块、可能整块
  /// 换掉 ⇒ 每次内容变化重新认一次内容容器。
  let stick: Stick | null = null;
  $effect(() => {
    void log?.tail;
    const el = bodyEl;
    if (!el) return;
    const inner = el.firstElementChild;
    if (inner) stick?.observe(inner);
  });

  /// `run` = 还在跑；`done` = 正常退出；`gone` = 后端已经收掉了
  async function pull(): Promise<'run' | 'done' | 'gone'> {
    try {
      const r = await api.backgroundLog(id);
      if (!r.ok) {
        err = r.error ?? '这个后台任务已经收掉了';
        log = null;
        return 'gone';
      }
      err = '';
      log = r;
      stick?.pin();
      return r.running ? 'run' : 'done';
    } catch (e) {
      err = e instanceof Error ? e.message : String(e);
      return 'run';
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    // 不可见的 tab 不拉：后台日志是 1.2 秒一拍，开几个就一直烧。
    // 切回来时 effect 重新跑，`loop()` 会立刻补一拍最新的。
    if (!active) return;
    const taskId = id;
    if (!taskId) {
      err = '缺少后台任务信息';
      loading = false;
      return;
    }
    let alive = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const loop = async () => {
      const st = await pull();
      if (!alive || st === 'gone') return;
      // 已经退出且没报错 ⇒ 不用再拉；网络错误则缓一拍再试
      if (st === 'done' && !err) return;
      timer = setTimeout(loop, st === 'run' ? 1200 : 4000);
    };
    void loop();
    return () => {
      alive = false;
      clearTimeout(timer);
    };
  });

  async function stop() {
    busy = true;
    try {
      await api.backgroundStop(id);
      stopped = true;
    } catch {
      /* 已经收掉了 */
    } finally {
      busy = false;
    }
  }
</script>

<div class="bl">
  <div class="bl-head">
    <span class="bl-dot" class:live={running}></span>
    <span class="bl-cmd" title={log?.command ?? ''}>{log?.command ?? '后台任务'}</span>
    <span class="bl-sp"></span>
    {#if running}
      <button class="bl-stop" onclick={stop} disabled={busy}>停止</button>
    {:else if log}
      <span class="bl-exit" class:bad={exit !== null && exit !== 0}>
        {#if exit !== null}已退出 {exit}{:else}已停止{/if}
      </span>
    {/if}
  </div>
  <div
    class="bl-body"
    use:streamBody={{ pin: true, threshold: 24, onstick: (s) => (stick = s) }}
    bind:this={bodyEl}
    role="log"
    aria-label="后台任务输出"
  >
    {#if loading && !log && !err}
      <div class="bl-msg"><Loading /></div>
    {:else if err && !log}
      <p class="bl-msg">{err}</p>
    {:else if log && log.tail?.trim()}
      <pre class="bl-out pj-selectable">{log.tail}</pre>
    {:else if log}
      <Empty icon="terminal" text="暂无输出" />
    {/if}
  </div>
</div>

<style>
  .bl {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    background: var(--color-bg);
  }

  /* 头部跟右栏各面板的 40px 口径对齐（外层已经有 tab 头，这里只是汇总条） */
  .bl-head {
    flex: 0 0 auto;
    display: flex;
    align-items: center;
    gap: 7px;
    padding: 8px 12px;
    border-bottom: 1px solid var(--color-border-weak);
    font-size: 11.5px;
    color: var(--color-text-muted);
  }

  .bl-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--color-text-faint);
    flex: 0 0 auto;
  }
  .bl-dot.live {
    background: var(--color-success);
  }

  .bl-cmd {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    font-family: var(--font-mono);
    font-size: 11.5px;
    color: var(--color-text-secondary);
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .bl-sp {
    flex: 0 0 auto;
    width: 2px;
  }

  .bl-stop {
    flex: 0 0 auto;
    height: 22px;
    padding: 0 8px;
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--color-text-muted);
    font-size: 10.5px;
    cursor: pointer;
    transition: color var(--transition-fast), background var(--transition-fast);
  }
  .bl-stop:hover:not(:disabled) {
    background: var(--color-hover);
    color: var(--color-danger);
  }
  .bl-stop:disabled {
    opacity: 0.4;
    cursor: not-allowed;
  }

  .bl-exit {
    flex: 0 0 auto;
    font-family: var(--font-mono);
    font-size: 10.5px;
    color: var(--color-text-muted);
    font-variant-numeric: tabular-nums;
  }
  .bl-exit.bad {
    color: var(--color-danger);
  }

  .bl-body {
    flex: 1;
    min-height: 0;
    overflow: auto;
    overscroll-behavior: contain;
    background: var(--color-surface-sunken);
  }

  .bl-out {
    margin: 0;
    padding: 10px 12px 18px;
    font-family: var(--font-mono);
    font-size: 11px;
    line-height: 1.55;
    color: var(--color-text-secondary);
    white-space: pre-wrap;
    word-break: break-word;
  }

  .bl-msg {
    margin: 0;
    padding: 18px 12px;
    font-size: 11.5px;
    color: var(--color-text-muted);
    text-align: center;
  }
</style>
