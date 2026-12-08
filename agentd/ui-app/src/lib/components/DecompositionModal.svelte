<script lang="ts">
  // 需求拆解图（拆解图）：AI 的拆解计划先在这里给人看，节点上能改标题、负责人、依赖，增删节点。
  //
  // ⚠️ 这里是**编辑器**，不是决策点（2026-11-23 用户）：「取消 / 确认建任务」属于外层那张卡，
  //    浮层只负责改 + 保存。以前浮层上的那两个按钮其实就是卡的按钮（都要走 onDone），
  //    点浮层的取消等于替人取消了整件事 —— 现在浮层只写回计划，拍板回卡上做。
  import { onMount, tick } from 'svelte';
  import { api, type DecompNode, type DecompPlan, type ProjectMember } from '$lib/api/client';
  import {
    closeDecomposition,
    saveDecompositionPlan,
    type DecompSession
  } from '$lib/stores/decomposition.svelte';
  import { toast } from '$lib/toast.svelte';
  import Icon from './Icon.svelte';
  import Dropdown, { type DdOption } from './Dropdown.svelte';

  // 由 keyed block 保证：每次打开都是新组件实例，props 只在创建时读一次。
  // ⚠️ 绝不能在 $effect 里「读 session → 写 draft → 又读 draft」：那是
  //    effect_update_depth_exceeded 的根因（2026-11-23 实测点开就崩）。
  let {
    session
  }: {
    session: DecompSession;
  } = $props();

  const connection = session.connection;
  const projectKey = session.projectKey;
  // `session.plan` 是**已保存**的那一份，改完点保存才写回去（`dirty` 靠它算）。
  let draft = $state<DecompPlan>(JSON.parse(JSON.stringify(session.plan)) as DecompPlan);

  const NODE_W = 156;
  // 74 = 上下内边距 16 + 标题两行 32 + 间距 4 + 负责人 15（2026-11-23 用户：
  // 「节点中的文字超出了，其实应该换行吧」——标题原来单行省略，长标题只剩半句）。
  const NODE_H = 74;
  const ROOT_W = 240;
  // 根节点同样两行：需求标题通常就是一句话（「v0.2 玩法包：玩法累计 8 个 + …」），
  // 一行截断等于让人猜这张图在拆什么。
  const ROOT_H = 54;
  const PAD = 20;
  const GAP_X = 18;
  const ROW0 = 92;
  const ROW1 = 196;

  let selected = $state<string | null>(draft.nodes[0]?.local_id ?? null);
  let members = $state<ProjectMember[]>([]);
  let vErr = $state<string | null>(null);
  let vOk = $state<string | null>(null);
  let validating = $state(false);

  const dirty = $derived(JSON.stringify(draft) !== JSON.stringify(session.plan));

  const memberOpts = $derived<DdOption[]>([
    { value: '', label: '未指派' },
    ...members.map((m) => ({ value: m.user_id, label: m.display_name, hint: m.account }))
  ]);

  // 负责人列表：只拉一次（它跟计划无关，改图不需要重拉）。
  onMount(() => {
    api
      .projectMembers(connection, projectKey)
      .then((r) => {
        members = (r.data?.items ?? []).filter((m) => m.is_active);
      })
      .catch(() => {
        members = [];
      });
  });

  // ── 校验：跟着图一起变（原来只在打开时校验一次，改完节点数就对不上了）──
  // 防抖 450ms：连点「+ 加任务」不会打一串请求；打字改标题也不必每敲一下问一次后端。
  let vTimer: ReturnType<typeof setTimeout> | null = null;
  $effect(() => {
    const snapshot = JSON.stringify(draft); // 追踪整棵树
    if (!connection || !projectKey) return;
    if (vTimer) clearTimeout(vTimer);
    validating = true;
    vTimer = setTimeout(() => {
      vTimer = null;
      api
        .decompositionValidate(connection, projectKey, JSON.parse(snapshot) as DecompPlan)
        .then((r) => {
          vOk = `${r.data.node_count} 个任务 · ${r.data.edge_count} 条依赖`;
          vErr = null;
        })
        .catch((e: unknown) => {
          vErr = e instanceof Error ? e.message : String(e);
          vOk = null;
        })
        .finally(() => {
          validating = false;
        });
    }, 450);
    return () => {
      if (vTimer) {
        clearTimeout(vTimer);
        vTimer = null;
      }
    };
  });

  const layout = $derived.by(() => {
    const nodes = draft?.nodes ?? [];
    const parentOf = new Map<string, string | null>();
    for (const n of nodes) parentOf.set(n.local_id, n.parent_local_id ?? null);

    const depthCache = new Map<string, number>();
    const depthOf = (id: string, seen = new Set<string>()): number => {
      const cached = depthCache.get(id);
      if (cached != null) return cached;
      if (seen.has(id)) return 1;
      seen.add(id);
      const parent = parentOf.get(id);
      const d = parent ? Math.min(2, depthOf(parent, seen) + 1) : 1;
      depthCache.set(id, d);
      return d;
    };
    for (const n of nodes) depthOf(n.local_id);

    const rows = [1, 2].map((d) => nodes.filter((n) => depthCache.get(n.local_id) === d));
    const maxCount = Math.max(1, ...rows.map((r) => r.length));
    const w = Math.max(680, PAD * 2 + maxCount * NODE_W + Math.max(maxCount - 1, 0) * GAP_X);
    const pos = new Map<string, { x: number; y: number }>();
    rows.forEach((row, index) => {
      const rowW = row.length * NODE_W + Math.max(row.length - 1, 0) * GAP_X;
      const start = (w - rowW) / 2;
      row.forEach((n, i) =>
        pos.set(n.local_id, { x: start + i * (NODE_W + GAP_X), y: index === 0 ? ROW0 : ROW1 })
      );
    });
    const root = { x: (w - ROOT_W) / 2, y: 16 };

    const lines: Array<{ d: string; kind: 'tree' | 'dep' }> = [];
    for (const n of nodes) {
      const p = pos.get(n.local_id);
      if (!p) continue;
      const cx = p.x + NODE_W / 2;
      const parent = n.parent_local_id ? pos.get(n.parent_local_id) : null;
      const x1 = parent ? parent.x + NODE_W / 2 : root.x + ROOT_W / 2;
      const y1 = parent ? parent.y + NODE_H : root.y + ROOT_H;
      lines.push({ d: `M ${x1} ${y1} L ${cx} ${p.y}`, kind: 'tree' });
      for (const dep of n.depends_on ?? []) {
        const from = pos.get(dep);
        if (!from) continue;
        const ax = from.x + NODE_W;
        const ay = from.y + NODE_H / 2;
        const bx = p.x;
        const by = p.y + NODE_H / 2;
        const mx = (ax + bx) / 2;
        lines.push({ d: `M ${ax} ${ay} C ${mx} ${ay}, ${mx} ${by}, ${bx} ${by}`, kind: 'dep' });
      }
    }
    return { w, h: ROW1 + NODE_H + 24, pos, root, lines };
  });

  const selectedNode = $derived(draft?.nodes.find((n) => n.local_id === selected) ?? null);
  const otherNodes = $derived(draft.nodes.filter((n) => n.local_id !== selected));

  function memberName(id?: string | null): string {
    if (!id) return '未指派';
    return members.find((m) => m.user_id === id)?.display_name ?? id.slice(0, 8);
  }

  function setAssignee(value: string) {
    if (!selectedNode) return;
    selectedNode.assignee_id = value || null;
  }

  function toggleDep(id: string) {
    if (!selectedNode || id === selectedNode.local_id) return;
    const deps = selectedNode.depends_on ?? (selectedNode.depends_on = []);
    const i = deps.indexOf(id);
    if (i >= 0) deps.splice(i, 1);
    else deps.push(id);
  }

  function deleteSelected() {
    if (!draft || !selected) return;
    draft.nodes = draft.nodes.filter((n) => n.local_id !== selected);
    for (const n of draft.nodes) {
      if (n.parent_local_id === selected) n.parent_local_id = null;
      if (n.depends_on) n.depends_on = n.depends_on.filter((d) => d !== selected);
    }
    selected = draft.nodes[0]?.local_id ?? null;
  }

  function addNode(child: boolean) {
    if (!draft) return;
    let id = `n${draft.nodes.length + 1}`;
    while (draft.nodes.some((n) => n.local_id === id)) id += 'x';
    const node: DecompNode = {
      local_id: id,
      // 只有一级任务能挂子任务（后端只认两层）⇒ 选中子任务时不允许再加子任务。
      parent_local_id: child && selectedNode && !selectedNode.parent_local_id ? selectedNode.local_id : null,
      title: child ? '新子任务' : '新任务',
      depends_on: []
    };
    draft.nodes = [...draft.nodes, node];
    selected = id;
  }

  // ── 自由画布：transform 平移 + 缩放（2026-11-23 用户：画面没法拖动 → 要自由画布、支持缩放）──
  //
  // 为什么不用 `scrollLeft/Top` 那一套：滚动只能**平移**，缩放必须让节点排布跟着缩，
  // 只能落在 `transform` 上。两者混用会出现「缩了之后滚动范围没变」的错位，所以整层换掉：
  //   · `.graph-wrap` 是**裁切容器**（overflow: hidden），不再是滚动容器；
  //   · 内层 `.graph` 用 `translate(tx,ty) scale(k)`，`transform-origin: 0 0`。
  // 于是「视口里看到什么」= (世界坐标 × k) + (tx, ty)，反解也简单。
  let wrap = $state<HTMLDivElement | null>(null);
  let tx = $state(0);
  let ty = $state(0);
  let k = $state(1);
  let panning = $state(false);
  let panFrom = { x: 0, y: 0, tx: 0, ty: 0 };

  // 「移动中」才提升合成层：静止时把 will-change 撤掉，让浏览器按**当前缩放比**重新栅格化
  // 文字（2026-11-24 用户：画布节点文字发虚）。3D 变换 + 常驻 will-change 会让 WKWebView /
  // Chrome 把整层按 1x 画一遍再合成缩放，12px 的字在 50% 下就成了糊掉的一小团。
  let moving = $state(false);
  let settleTimer: ReturnType<typeof setTimeout> | undefined;
  function markMoving() {
    moving = true;
    if (settleTimer) clearTimeout(settleTimer);
    settleTimer = setTimeout(() => (moving = false), 140);
  }

  // 下限放到 0.15：「适应窗口」必须真的能适应。19 个节点排成一行时图宽 3300+px，
  // 塞进 740px 的画布要 0.21 —— 下限要是卡在 0.3，按钮按下去图还是溢出，等于按钮在说谎。
  const MIN_K = 0.15;
  const MAX_K = 2;
  // 打开时的缩放下限。标题字号 12px：50% 下只有 6px，在普通屏上就是一团糊字 ——
  // 用户报「节点文字模糊」时，缩放本身就占了一半原因，另一半是合成层按 1x 栅格化。
  // 0.75 ⇒ 9px，能读；想要全局一览点「适应窗口」（下限仍是 0.15），画布已经能自由拖。
  // 注释里别再写 0.5：那个值只解决了 20% 的「2~3px」，没解决 50% 的「6px」。
  const OPEN_MIN_K = 0.75;
  const clampK = (v: number) => Math.min(MAX_K, Math.max(MIN_K, v));

  // 点阵底：跟着缩放走（间距 = 24 × k），否则缩放时底纹不动，像贴了一张壁纸。
  // 下限 10px：0.15 倍时间距只剩 3.6px，1px 的点会糊成一片灰雾。
  const gridStep = $derived(Math.max(10, 24 * k));

  /// 以视口内某点为锚点缩放：缩放前后**这个点下面的世界坐标不动**。
  /// 少了这一步，放大时画面会整体往右下跑，感觉像图在逃。
  function zoomAt(cx: number, cy: number, nextK: number) {
    if (!wrap) return;
    const kk = clampK(nextK);
    if (Math.abs(kk - k) < 1e-4) return;
    const r = wrap.getBoundingClientRect();
    const px = cx - r.left;
    const py = cy - r.top;
    const wx = (px - tx) / k;
    const wy = (py - ty) / k;
    k = kk;
    tx = px - wx * kk;
    ty = py - wy * kk;
    markMoving();
  }

  /// 按钮用：以视口中心为锚点缩放。
  function zoomBy(factor: number) {
    if (!wrap) return;
    const r = wrap.getBoundingClientRect();
    zoomAt(r.left + r.width / 2, r.top + r.height / 2, k * factor);
  }

  /// 适应窗口：整张图塞进视口，最多 100%（小图不必撑大）。
  /// `minK` 是这一下的缩放下限 —— 打开时传 `OPEN_MIN_K`，按钮点则不传（真的适应）。
  function fit(minK = MIN_K) {
    if (!wrap) return;
    // 量布局尺寸（clientWidth/Height）而不是 getBoundingClientRect：卡片进场动画是
    // `scale: 0.98 → 1`，打开那几毫秒量到的是缩过一圈的盒子，按它算的 tx/ty 会偏 1~2%。
    // 布局尺寸不受祖先 transform 影响，量出来就是动画结束后的真实可用空间。
    const w = wrap.clientWidth;
    const h = wrap.clientHeight;
    if (!w || !h) return;
    const pad = 24;
    const raw = Math.min(1, (w - pad * 2) / layout.w, (h - pad * 2) / layout.h);
    const kk = clampK(Math.max(minK, raw));
    k = kk;
    tx = (w - layout.w * kk) / 2;
    ty = Math.max(pad, (h - layout.h * kk) / 2);
    markMoving();
  }

  function resetZoom() {
    if (!wrap) return;
    const r = wrap.getBoundingClientRect();
    zoomAt(r.left + r.width / 2, r.top + r.height / 2, 1);
  }

  onMount(() => {
    const el = wrap;
    if (!el) return;
    // ⚠️ 必须手动 addEventListener 拿 `{ passive: false }`：滚轮监听默认可能被当被动，
    //    preventDefault 会失效，缩放时整个弹窗（甚至页面）会跟着滚。
    const onWheel = (e: WheelEvent) => {
      e.preventDefault();
      if (e.ctrlKey || e.metaKey) {
        // 触控板双指捏合在浏览器里就是「ctrlKey = true 的 wheel」，和 Ctrl+滚轮同一条路。
        zoomAt(e.clientX, e.clientY, k * Math.exp(-e.deltaY * 0.0025));
        return;
      }
      // 普通滚轮 / 双指滑动 = 平移画布（跟 Figma 一致：滚轮是滚画布，不是滚页面）
      tx -= e.shiftKey ? e.deltaY : e.deltaX;
      ty -= e.shiftKey ? 0 : e.deltaY;
      markMoving();
    };
    el.addEventListener('wheel', onWheel, { passive: false });
    return () => {
      el.removeEventListener('wheel', onWheel);
      if (settleTimer) clearTimeout(settleTimer);
    };
  });

  onMount(async () => {
    await tick();
    fit(OPEN_MIN_K);
  });

  function panDown(e: PointerEvent) {
    if (!wrap) return;
    if (e.button !== 0 && e.button !== 1) return;
    // 点在节点 / 根节点上是「选它」，点缩放条上是点按钮，都不是拖画布
    if ((e.target as HTMLElement).closest('.node, .root, .zoomctl')) return;
    panning = true;
    panFrom = { x: e.clientX, y: e.clientY, tx, ty };
    wrap.setPointerCapture(e.pointerId);
    e.preventDefault(); // 别顺手把节点标题选成蓝色
  }

  function panMove(e: PointerEvent) {
    if (!panning) return;
    tx = panFrom.tx + (e.clientX - panFrom.x);
    ty = panFrom.ty + (e.clientY - panFrom.y);
    markMoving();
  }

  function panUp(e: PointerEvent) {
    if (!panning) return;
    panning = false;
    if (wrap?.hasPointerCapture(e.pointerId)) wrap.releasePointerCapture(e.pointerId);
  }

  function save() {
    if (!dirty) return;
    saveDecompositionPlan(JSON.parse(JSON.stringify(draft)) as DecompPlan);
    toast('ok', '已保存改动');
    closeDecomposition();
  }
</script>

{#if session && draft}
  <div
    class="mask pj-in-fade"
    role="presentation"
    onclick={(e) => {
      if (e.target === e.currentTarget) closeDecomposition();
    }}
  >
    <div class="card pj-in-modal" role="dialog" aria-modal="true" aria-label="需求拆解图">
      <div class="head">
        <strong>需求拆解</strong>
        <span class="sub">{draft.requirement}</span>
        <span class="spacer"></span>
        <button
          class="dlg-btn icon"
          type="button"
          onclick={closeDecomposition}
          title="关闭（未保存的改动会丢弃）"
          aria-label="关闭"
        >
          <Icon name="close" size={15} />
        </button>
      </div>

      <div class="body">
        <!-- svelte-ignore a11y_no_static_element_interactions -->
        <div
          class="graph-wrap"
          class:panning
          bind:this={wrap}
          onpointerdown={panDown}
          onpointermove={panMove}
          onpointerup={panUp}
          onpointercancel={panUp}
          ondblclick={(e) => {
            if (!(e.target as HTMLElement).closest('.node, .root, .zoomctl')) fit();
          }}
          title="拖动空白处平移 · Ctrl/⌘ + 滚轮缩放 · 双击空白处适应窗口"
          style="background-size:{gridStep}px {gridStep}px;background-position:{tx}px {ty}px"
        >
          <div
            class="graph"
            class:moving
            style="width:{layout.w}px;height:{layout.h}px;transform:translate({tx}px,{ty}px) scale({k})"
          >
            <svg width={layout.w} height={layout.h} viewBox="0 0 {layout.w} {layout.h}" aria-hidden="true">
              {#each layout.lines as l, i (i)}
                <path d={l.d} class:dep={l.kind === 'dep'} />
              {/each}
            </svg>
            <div
              class="root"
              style="left:{layout.root.x}px;top:{layout.root.y}px;width:{ROOT_W}px;height:{ROOT_H}px"
            >
              <span class="root-tag">需求</span>
              <span class="root-title">{draft.requirement}</span>
            </div>
            {#each draft.nodes as n (n.local_id)}
              {@const p = layout.pos.get(n.local_id)}
              {#if p}
                <button
                  class="node"
                  class:sel={selected === n.local_id}
                  class:child={!!n.parent_local_id}
                  type="button"
                  style="left:{p.x}px;top:{p.y}px;width:{NODE_W}px;height:{NODE_H}px"
                  title={n.reason ? `${n.title}\n${n.reason}` : n.title}
                  onpointerdown={() => (selected = n.local_id)}
                  onclick={() => (selected = n.local_id)}
                >
                  <span class="n-title">{n.title}</span>
                  <span class="n-who">{memberName(n.assignee_id)}</span>
                </button>
              {/if}
            {/each}
          </div>

          <!-- 缩放条：贴在画布右下角。按钮全走全站那套 `.dlg-btn.icon`（28px 正方形）。
               ⚠️ 这里必须写 `() => fit()`：`onclick={fit}` 会把 MouseEvent 当 minK 传进去，
                  `Math.max(MouseEvent, 0.2)` 直接 NaN，一点「适应」画面就没了。 -->
          <div class="zoomctl">
            <button
              class="dlg-btn icon"
              type="button"
              title="缩小"
              aria-label="缩小"
              disabled={k <= MIN_K + 1e-4}
              onclick={() => zoomBy(1 / 1.2)}
            >
              <Icon name="minus" size={14} />
            </button>
            <button
              class="zl"
              type="button"
              title="回到 100%"
              onclick={resetZoom}
            >
              {Math.round(k * 100)}%
            </button>
            <button
              class="dlg-btn icon"
              type="button"
              title="放大"
              aria-label="放大"
              disabled={k >= MAX_K - 1e-4}
              onclick={() => zoomBy(1.2)}
            >
              <Icon name="plus" size={14} />
            </button>
            <span class="zsep" aria-hidden="true"></span>
            <button
              class="dlg-btn icon"
              type="button"
              title="适应窗口（双击画布空白处同效）"
              aria-label="适应窗口"
              onclick={() => fit()}
            >
              <Icon name="maximize" size={13} />
            </button>
          </div>
        </div>

        <aside class="inspect">
          {#if selectedNode}
            <div class="i-head">节点设置</div>
            <label class="fld">
              <span>标题</span>
              <input bind:value={selectedNode.title} />
            </label>
            <div class="fld">
              <span>负责人</span>
              <Dropdown
                value={selectedNode.assignee_id ?? ''}
                options={memberOpts}
                placeholder="未指派"
                onpick={setAssignee}
              />
            </div>
            {#if selectedNode.reason}
              <div class="why" title={selectedNode.reason}>{selectedNode.reason}</div>
            {/if}
            <div class="fld">
              <span>依赖</span>
              <div class="deps">
                {#each otherNodes as n (n.local_id)}
                  {@const on = (selectedNode.depends_on ?? []).includes(n.local_id)}
                  <button
                    class="dep"
                    class:on
                    type="button"
                    aria-pressed={on}
                    onclick={() => toggleDep(n.local_id)}
                  >
                    <span class="dep-box">{#if on}<Icon name="check" size={10} />{/if}</span>
                    <span class="dep-name">{n.title}</span>
                  </button>
                {/each}
              </div>
            </div>
            <button class="dlg-btn danger" type="button" onclick={deleteSelected}>删这个节点</button>
          {:else}
            <div class="dim">选一个节点来改</div>
          {/if}
          <div class="i-sep"></div>
          <button class="dlg-btn" type="button" onclick={() => addNode(false)}>+ 加任务</button>
          <button
            class="dlg-btn"
            type="button"
            disabled={!selectedNode || !!selectedNode.parent_local_id}
            title={selectedNode?.parent_local_id ? '子任务下不能再挂子任务' : '挂到选中节点下面'}
            onclick={() => addNode(true)}
          >
            + 加子任务
          </button>
        </aside>
      </div>

      <div class="foot">
        <span class="state" class:bad={!!vErr}>
          {vErr ?? (validating ? '校验中…' : vOk ?? '—')}
        </span>
        <span class="spacer"></span>
        <button class="dlg-btn" type="button" onclick={closeDecomposition}>关闭</button>
        <button class="dlg-btn primary" type="button" disabled={!dirty || !!vErr} onclick={save}>
          保存
        </button>
      </div>
    </div>
  </div>
{/if}

<style>
  .mask {
    position: fixed;
    inset: 0;
    z-index: 1100;
    display: flex;
    align-items: center;
    justify-content: center;
    /* 图是主角：四周留 14px 就够，把余下的屏幕都给它（2026-11-24 用户：「弹窗还可以再大一点」） */
    padding: 14px;
    background: rgba(0, 0, 0, 0.42);
  }
  .card {
    display: flex;
    flex-direction: column;
    width: 100%;
    max-width: 1440px;
    max-height: 92vh;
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
    padding: 0 10px 0 16px;
    border-bottom: 1px solid var(--color-border-weak);
    font-size: 13px;
    color: var(--color-text);
  }
  .head strong {
    font-weight: 600;
  }
  .head .sub {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--color-text-muted);
  }
  .spacer {
    flex: 1;
  }
  .body {
    flex: 1;
    min-height: 0;
    display: flex;
    overflow: hidden;
  }

  /* ── 画布：自由画布。外层只负责裁切 + 接手势，内层靠 transform 平移缩放 ──
     不再用 overflow: auto —— 滚动容器里做缩放会出现「缩完滚动范围没变」的错位。 */
  .graph-wrap {
    position: relative;
    flex: 1;
    min-width: 0;
    overflow: hidden;
    background-color: var(--color-surface-sunken);
    /* 1px 的点、间距由内联 style 跟着缩放走 */
    background-image: radial-gradient(
      circle,
      color-mix(in srgb, var(--color-text) 14%, transparent) 1px,
      transparent 1px
    );
    cursor: grab;
    /* 拖动时不要顺带选中节点文字 */
    user-select: none;
    touch-action: none;
  }
  .graph-wrap.panning {
    cursor: grabbing;
  }
  .graph {
    position: absolute;
    top: 0;
    left: 0;
    transform-origin: 0 0;
  }
  /* ⚠️ 只在拖动 / 缩放这 140ms 里提升合成层。常驻 will-change 会让文字按 1x 栅格化后再
     合成缩放 —— 用户看到的就是「节点文字发虚」。静止时撤掉，浏览器按当前 k 重新排字。 */
  .graph.moving {
    will-change: transform;
  }
  /* 缩放条 */
  .zoomctl {
    position: absolute;
    right: 10px;
    bottom: 10px;
    display: flex;
    align-items: center;
    gap: 1px;
    padding: 2px;
    background: var(--color-surface);
    border: 1px solid var(--color-border);
    border-radius: var(--radius-md);
    box-shadow: 0 4px 16px rgba(0, 0, 0, 0.22);
    cursor: default;
  }
  .zl {
    min-width: 42px;
    height: 28px;
    padding: 0 4px;
    border: 0;
    border-radius: var(--radius-md);
    background: transparent;
    color: var(--color-text-secondary);
    font-family: var(--font-mono, inherit);
    font-size: 11.5px;
    font-variant-numeric: tabular-nums;
    cursor: pointer;
  }
  .zl:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .zsep {
    width: 1px;
    height: 16px;
    margin: 0 2px;
    background: var(--color-border-weak);
  }
  .graph svg {
    position: absolute;
    inset: 0;
    overflow: visible;
  }
  .graph path {
    fill: none;
    stroke: var(--color-border);
    stroke-width: 1.5;
  }
  .graph path.dep {
    stroke: var(--color-warning, #d97706);
    stroke-dasharray: 5 4;
  }
  .root,
  .node {
    position: absolute;
    box-sizing: border-box;
  }
  .root {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 0 12px;
    border: 1px solid var(--color-primary);
    border-radius: 10px;
    background: var(--color-surface);
    color: var(--color-text);
    font-size: 12.5px;
  }
  .root-tag {
    flex: none;
    padding: 1px 6px;
    border-radius: 5px;
    background: var(--color-primary);
    color: var(--color-on-primary);
    font-size: 11px;
  }
  .root-title {
    display: -webkit-box;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
    line-height: 1.4;
    word-break: break-word;
  }
  .node {
    display: flex;
    flex-direction: column;
    justify-content: center;
    gap: 4px;
    padding: 8px 10px;
    border: 1px solid var(--color-border);
    border-radius: 9px;
    background: var(--color-surface);
    color: var(--color-text);
    text-align: left;
    cursor: pointer;
    font: inherit;
    transition:
      border-color var(--transition-fast),
      box-shadow var(--transition-fast);
  }
  .node:hover {
    border-color: var(--color-border-strong);
  }
  .node.child {
    background: var(--color-hover);
  }
  .node.sel {
    border-color: var(--color-primary);
    box-shadow: 0 0 0 1px var(--color-primary);
  }
  /* 标题最多两行再省略：节点是这张图上唯一的"内容"，一行截断等于让人猜。
     两行放不下才省略，全文仍在 `title` 上（悬停看）。 */
  .n-title {
    display: -webkit-box;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
    font-size: 12px;
    line-height: 1.35;
    word-break: break-word;
  }
  .n-who {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--color-text-muted);
    font-size: 11px;
  }

  /* ── 右侧节点设置 ── */
  .inspect {
    flex: 0 0 252px;
    overflow-y: auto;
    padding: 14px;
    border-left: 1px solid var(--color-border-weak);
    display: flex;
    flex-direction: column;
    gap: 10px;
    font-size: 12px;
    color: var(--color-text);
  }
  .i-head {
    font-weight: 600;
    font-size: 13px;
  }
  /* 表单控件镜像全站那套（36px / border-weak / surface-sunken / radius-md，
     同 Dropdown、SchedulePanel、SettingsModal）—— 之前这里是 6px 内边距的裸 input，
     跟别处的输入框不是一套。 */
  .fld {
    display: flex;
    flex-direction: column;
    gap: 5px;
    font-size: 11.5px;
    color: var(--color-text-muted);
  }
  .fld input {
    width: 100%;
    height: 36px;
    box-sizing: border-box;
    padding: 0 10px;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-md);
    background: var(--color-surface-sunken);
    color: var(--color-text);
    font-size: 12.5px;
    font-family: inherit;
    outline: none;
    transition: border-color var(--transition-fast);
  }
  .fld input:focus {
    border-color: var(--color-primary);
  }
  /* 模型给的拆分理由：最多三行，要读全文悬停看 title（原来是整段铺开，把面板撑得很长）。 */
  .why {
    display: -webkit-box;
    -webkit-line-clamp: 3;
    line-clamp: 3;
    -webkit-box-orient: vertical;
    overflow: hidden;
    padding: 2px 0 2px 8px;
    border-left: 2px solid var(--color-primary);
    color: var(--color-text-muted);
    line-height: 1.5;
    font-size: 11.5px;
  }
  .deps {
    display: flex;
    flex-direction: column;
    gap: 1px;
    max-height: 168px;
    overflow-y: auto;
  }
  /* 依赖行：跟下拉选项同一套长相（hover 浅底、选中主色底），左侧自绘勾选框 ——
     原生 checkbox 在各平台长得都不一样，混在这套控件里最扎眼。 */
  .dep {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 100%;
    padding: 5px 6px;
    border: 0;
    border-radius: 6px;
    background: transparent;
    color: var(--color-text-secondary);
    font: inherit;
    text-align: left;
    cursor: pointer;
  }
  .dep:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .dep.on {
    background: var(--color-primary-soft);
    color: var(--color-text);
  }
  .dep-box {
    flex: none;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 14px;
    height: 14px;
    border: 1.5px solid var(--color-border-strong);
    border-radius: 4px;
    color: var(--color-on-primary);
    transition:
      background var(--transition-fast),
      border-color var(--transition-fast);
  }
  .dep.on .dep-box {
    border-color: var(--color-primary);
    background: var(--color-primary);
  }
  .dep-name {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .i-sep {
    height: 1px;
    background: var(--color-border-weak);
  }
  .dim {
    color: var(--color-text-muted);
    line-height: 1.5;
  }
  .foot {
    flex: 0 0 auto;
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 10px 14px;
    border-top: 1px solid var(--color-border-weak);
    font-size: 12px;
  }
  .state {
    color: var(--color-text-muted);
    font-variant-numeric: tabular-nums;
  }
  .state.bad {
    color: var(--color-danger, #dc2626);
  }
</style>
