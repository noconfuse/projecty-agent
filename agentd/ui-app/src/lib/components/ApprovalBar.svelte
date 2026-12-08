<script lang="ts">
  // 贴在输入框**外上沿**的那张「等你答话」卡 —— 输入框上方这一摞**只有它**
  // （2026-11-01 用户：后台任务那种「顺便看一眼」的东西已经挪去底栏胶囊）。
  //
  // 两种卡走同一个外壳：
  //   · **确认框**（读/写敏感文件、越界、命令碰到敏感文件）⇒ 允许 / 拒绝；
  //   · **问答题**（助手 `ask_user`）⇒ 一行一个选项。
  // 后端挂起那个工具调用等这一拍（`assistant::approval::ensure_allowed` →
  // `Status::request_approval`），并推一行「⏸ 等你确认：…」。数据源 = `run_detail.approvals`，
  // 随 SSE 一起下来。
  //
  // ⚠️ 所有卡都**常驻等人**：没有倒计时、不判死（2026-11-25 用户拍板）。
  // 看不见也不会被自动拒绝 —— 人什么时候回来点，这一轮就什么时候往下走。
  import { tick } from 'svelte';
  import { chat, activeWorkdir } from '$lib/stores/chat.svelte';
  import { openTab, activeConnection } from '$lib/stores/app.svelte';
  import { layout } from '$lib/stores/layout.svelte';
  import { pathName, relFromWorkdir } from '$lib/fsPath';
  import { toast } from '$lib/toast.svelte';
  import { api, type ApprovalInfo, type DecompPlan } from '$lib/api/client';
  import { cardKind, KIND_LABEL } from '$lib/approval';
  import {
    attachDecomposition,
    confirmDecomposition,
    decomposition,
    decompositionBusy,
    dropDecomposition,
    showDecomposition
  } from '$lib/stores/decomposition.svelte';
  import Icon from '$lib/components/Icon.svelte';

  let remember = $state(false);
  let busy = $state<string | null>(null);
  let err = $state<string | null>(null);
  // 「其他…」展开态：哪张卡在自写答案 + 写了什么（2026-10-23 用户：选项永远要留一个「其他」）。
  let otherFor = $state<string | null>(null);
  let otherText = $state('');
  let otherInput = $state<HTMLTextAreaElement | null>(null);

  const pending = $derived(chat.detail?.approvals ?? []);

  // 卡没了（别人答了 / 这轮结束 / 换了会话）⇒ 待拍板的那份计划也跟着丢掉。
  // 浮层关掉后 session 还留着（等人回卡上确认），所以必须有一条兜底清理，
  // 否则会挂着一个指向已消失卡片的 onDone。
  $effect(() => {
    const s = decomposition.session;
    if (s && !pending.some((a) => a.id === s.approvalId)) dropDecomposition();
  });

  async function resolve(id: string, allow: boolean) {
    busy = id;
    err = null;
    try {
      await api.approvalResolve(id, allow, allow && remember);
      // 后端也会推一行 live line 让 SSE 带新快照；这里先本地摘掉，别让按钮多等一拍
      if (chat.detail) {
        chat.detail.approvals = chat.detail.approvals.filter((a) => a.id !== id);
      }
    } catch (e) {
      // 409 = 已经处理过（工具把这条收了），当无事发生
      const msg = e instanceof Error ? e.message : String(e);
      if (chat.detail) {
        chat.detail.approvals = chat.detail.approvals.filter((a) => a.id !== id);
      }
      if (!msg.startsWith('409')) err = msg;
    } finally {
      busy = null;
    }
  }

  /** `ask_user` 的选项卡：点一个选项 = 答这道题（把 label 喂回工具）。
   *  ⚠️ `option` 传**空串** = 「不答了」（卡片右上角 ×，2026-10-23 用户）——
   *     后端把它当「没答，按它的判断继续」，与没答同口径。 */
  async function answer(id: string, option: string) {
    busy = id;
    err = null;
    if (otherFor === id) otherFor = null;
    try {
      await api.askResolve(id, option);
      if (chat.detail) {
        chat.detail.approvals = chat.detail.approvals.filter((a) => a.id !== id);
      }
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      if (chat.detail) {
        chat.detail.approvals = chat.detail.approvals.filter((a) => a.id !== id);
      }
      if (!msg.startsWith('409')) err = msg;
    } finally {
      busy = null;
    }
  }

  /** 展开「其他…」自写输入框（同时只能开一张卡的）。 */
  async function openOther(id: string) {
    otherFor = id;
    otherText = '';
    await tick();
    otherInput?.focus();
  }

  /** 把自写的答案发出去（空的不发）。 */
  function sendOther(id: string) {
    const t = otherText.trim();
    if (!t) return;
    void answer(id, t);
  }

  /** 把卡上的计划挂进 session（没挂过才挂）。返回 false = 这张卡没带计划，用不了。
   *  ⚠️ 必须让「没打开过图就直接点确认」也能走通：以前确认只认 `decomposition.session`
   *     （打开浮层时才建），没开过图点确认是**静默无效**——按钮看着能点，点了什么都不发生。 */
  function ensureDecompSession(a: ApprovalInfo): boolean {
    const cur = decomposition.session;
    if (cur && cur.approvalId === a.id) return true;
    const payload = a.plan as
      | { connection?: string; result?: { project_key?: string; plan?: unknown } }
      | null
      | undefined;
    const result = payload?.result;
    if (!result?.plan || !result.project_key) {
      err = '这张卡没带上拆解计划，重新让助手拆一次';
      return false;
    }
    attachDecomposition({
      approvalId: a.id,
      connection: payload?.connection ?? activeConnection.name ?? '',
      projectKey: result.project_key,
      plan: JSON.parse(JSON.stringify(result.plan)) as never,
      onDone: (receipt) => {
        void answer(a.id, receipt ?? '');
      }
    });
    return true;
  }

  /** 拆需求浮层卡：把工具挂起的计划交给拆解图弹窗，人在图上改成员 / 依赖。
   *  浮层是**编辑器**（只保存改动）；「取消 / 确认建任务」留在这张卡上 ——
   *  决策点只有一个，别让浮层里那两个按钮替人做决定（2026-11-23 用户）。 */
  function openDecompCard(a: ApprovalInfo) {
    if (!ensureDecompSession(a)) return;
    showDecomposition();
  }

  /** 卡上的「确认建 N 个任务」：没打开过图也能直接建（用卡上那份原始计划）。 */
  async function confirmFromCard(a: ApprovalInfo) {
    if (!ensureDecompSession(a)) return;
    await confirmDecomposition();
  }

  /** 卡片上「确认建 N 个任务」的 N：优先用图上**已保存**的那份（可能被增删过）。 */
  function decompCount(a: ApprovalInfo): number {
    const s = decomposition.session;
    if (s && s.approvalId === a.id) return s.plan.nodes.length;
    const p = (a.plan as { result?: { plan?: DecompPlan } } | null | undefined)?.result?.plan;
    return p?.nodes?.length ?? 0;
  }

  /** 取消拆解 = 告诉工具「没建」，同时把待拍板的计划丢掉。 */
  function cancelDecomp(a: ApprovalInfo) {
    dropDecomposition();
    void answer(a.id, '');
  }

  /** 确认框正文拆两段：第一行为什么问（一句人话），第二行是命令原文（等宽块）。
   *  `ask_user` 的标题没有换行 ⇒ 整句按问句渲染，跟以前一样。 */
  function split(s: string): { why: string; body: string } {
    const i = s.indexOf('\n');
    return i > 0 ? { why: s.slice(0, i), body: s.slice(i + 1) } : { why: '', body: s };
  }

  /** 拆解图卡的标题 = 模型写的 `requirement`，它经常把「周期 / 里程碑」也塞在末尾的括号里
   *  （2026-11-24 用户：「这个拆解确认开的标题太长了」）。把括号那截摘出来当灰字副标题：
   *  一行放得下就是「需求名 + 灰字上下文」，放不下时标题先截、灰字再截，绝不再换行撑高卡片。
   *  ⚠️ 只在**拆解图卡**上用。确认框的标题是命令原文，那是指令本身，一个字符都不能省略。 */
  function splitMeta(s: string): { head: string; meta: string } {
    const m = /^([\s\S]*?)\s*[（(]([^（()）]*)[）)]\s*$/.exec(s);
    if (!m || !m[1].trim()) return { head: s.trim(), meta: '' };
    return { head: m[1].trim(), meta: m[2].trim() };
  }

  /** 自写框跟着内容长高，封顶 ~5 行（再高里面自己滚）。 */
  function growOther(el: HTMLTextAreaElement) {
    el.style.height = '0';
    el.style.height = `${Math.min(el.scrollHeight, 92)}px`;
  }

  /** 云端写门阀的「查看」：在右栏开「云端变更」tab，展示这次准备写入什么。
   *  单例复用：再点另一张卡的「查看」就地换内容，不堆一溜 tab。 */
  function openCloudChange(a: ApprovalInfo) {
    if (!a.preview) return;
    openTab({
      id: 'cloud-change',
      kind: 'cloud_change',
      label: '云端变更',
      payload: JSON.stringify(a.preview)
    });
    layout.rightOpen = true;
  }

  /** 问答题挂的文档（先立方案范式的方案全文）：点一下右栏工作区打开全文。
   *  路径和工具行上的文件地址同一条路 —— 绝对路径剥掉 workdir 前缀，越界不开（给提示）。 */
  function openDoc(a: ApprovalInfo) {
    if (!a.doc) return;
    const rel = relFromWorkdir(a.doc, activeWorkdir());
    if (rel === null) {
      toast('info', '这份文档在工作目录外，右栏预览打不开');
      return;
    }
    openTab({
      id: `files-approval-${a.id}`,
      kind: 'files',
      label: pathName(a.doc) || a.doc,
      payload: rel
    });
    layout.rightOpen = true;
  }
</script>

{#if pending.length > 0}
  <div class="ap pj-in-pop">
    {#each pending as a (a.id)}
      {@const kind = cardKind(a)}
      {@const isDecomp = kind === 'decomp'}
      {@const isAsk = kind === 'ask'}
      {@const q = split(a.summary)}
      {@const dm = isDecomp ? splitMeta(q.body) : null}
      <div class="ap-card">
        <div class="ap-head">
          <span class="ap-ico"><Icon name={isDecomp ? 'outline' : isAsk ? 'chat' : 'shield'} size={14} /></span>
          <!-- 问句**整段换行**显示：路径 / 命令就是判断依据，省略号会把「要不要批」变成猜
               （2026-11-01 用户：那条浮层太小、看不出在问什么）。文字要能选中复制。
               有换行 = 确认框：第一行为什么问，第二行命令原文走等宽块
               （2026-11-14 用户：原来那句「运行命令（会删东西 · rm）：…」读起来很怪）。
               ⚠️ 拆解图卡例外：标题只是「这是哪个需求」，**单行省略**，全文进 `title`
                  （2026-11-24 用户：「这个拆解确认开的标题太长了」）。 -->
          <div class="ap-q" class:pre={!q.why} class:decomp={isDecomp}>
            {#if q.why}
              <div class="ap-why">{q.why}</div>
            {:else if dm}
              <span class="ap-t" title={q.body}>{dm.head}</span>
              {#if dm.meta}<span class="ap-m" title={dm.meta}>{dm.meta}</span>{/if}
            {:else}
              {q.body}
            {/if}
          </div>
          {#if isAsk || isDecomp}
            <button
              class="ap-x"
              title={isDecomp ? '取消拆解，不建任务' : '不答了，让它按自己的判断继续'}
              aria-label="关闭"
              onclick={() => (isDecomp ? cancelDecomp(a) : void answer(a.id, ''))}
              disabled={busy === a.id || (isDecomp && decompositionBusy.value)}
            >
              <Icon name="close" size={12} />
            </button>
          {/if}
        </div>
        {#if q.why}
          <!-- 命令块独立在标题行外（2026-11-15 用户：它没必要跟标题文字对齐），
               且**恒等宽撑满卡片**（同日用户：fit-content 对多行命令右缘参差、太丑）。
               限高自己带 —— 原来靠 `.ap-q` 的 168px，搬出来后这条纪律不能丢：
               卡片的操作区（允许/拒绝）必须永远在视口里。 -->
          <code class="ap-cmd">{q.body}</code>
        {/if}

        {#if isDecomp}
          <!-- 拆需求计划卡：工具挂在这张卡上等（模型还没往下跑）。点拆解图进去改成员 /
               依赖，**决策留在这张卡上**：确认建任务 / 取消。 -->
          <div class="ap-decomp">
            <div class="ap-decomp-note">AI 拆好了计划，还没建任务。改好成员和依赖再确认。</div>
            <div class="ap-decomp-actions">
              <button
                class="ap-btn ap-decomp-open"
                onclick={() => openDecompCard(a)}
                disabled={busy === a.id || decompositionBusy.value}
              >
                <Icon name="outline" size={13} /> 打开拆解图
              </button>
              <button
                class="ap-btn"
                onclick={() => cancelDecomp(a)}
                disabled={busy === a.id || decompositionBusy.value}
              >
                取消
              </button>
              <button
                class="ap-btn ap-yes"
                onclick={() => void confirmFromCard(a)}
                disabled={busy === a.id || decompositionBusy.value || decompCount(a) === 0}
              >
                {decompositionBusy.value ? '创建中…' : `确认建 ${decompCount(a)} 个任务`}
              </button>
            </div>
          </div>
        {:else if isAsk}
          <!-- 随题挂的文档（先立方案的方案全文）：一行可点，点了右栏打开全文 ——
               拍板要看依据，只有标题没法批。 -->
          {#if a.doc && a.kind === 'cloud_write'}
            <!-- 云端写的 `doc` 位装的是中文说明，不是文件路径。这里的「查看」只展开
                 同卡携带的变更预览浮层（2026-11-23 用户：要直观看到准备做什么改动）。 -->
            <div class="ap-note">
              <span class="ap-note-text">{a.doc}</span>
              {#if a.preview}
                <button class="ap-note-go" onclick={() => openCloudChange(a)}>查看</button>
              {/if}
            </div>
          {:else if a.doc}
            <button class="ap-doc" title="在右侧工作区打开全文" onclick={() => openDoc(a)}>
              <Icon name="file" size={12} />
              <span class="ap-doc-name">{a.doc}</span>
              <span class="ap-doc-go">查看</span>
            </button>
          {/if}
          <!-- 选项区 = **分割线式 action sheet**（2026-10-26 用户：不要每项一个边框）。
               一整块，行与行之间一条发丝线；行本身无边框、无圆角，hover 靠整行浅底 + 文字提亮。 -->
          <div class="ap-opts">
            {#each a.options as opt}
              <!-- 一个选项 = **标签 + 一行说明**（描述是选项的，不是标题的）。
                   ⚠️ **不给第一个选项任何默认强调** —— 模型自己会在 label 里写「（推荐）」，
                   那就够了；界面上再加一圈主色底，看起来就像「已经替你选好了」。 -->
              <button
                class="ap-opt"
                title={opt.desc ? `${opt.label} · ${opt.desc}` : opt.label}
                onclick={() => answer(a.id, opt.label)}
                disabled={busy === a.id}
              >
                <span class="ap-opt-label">{opt.label}</span>
                {#if opt.desc}<span class="ap-opt-desc">{opt.desc}</span>{/if}
              </button>
            {/each}
            <!-- 永远留一个「其他」：给的选项都不对时，人能自己写一句（2026-10-23 用户） -->
            {#if otherFor === a.id}
              <!-- 自写行 = 一个 sunken 容器：无边框 textarea + 图标钮都装在里面，高亮画在容器上。
                   ⚠️ textarea 不是 input：Enter 发送、Shift+Enter 换行。 -->
              <div class="ap-other">
                <textarea autocapitalize="off"
                  bind:this={otherInput}
                  bind:value={otherText}
                  rows="1"
                  placeholder="自己写一句，回车发送，Shift+回车换行"
                  spellcheck="false"
                  disabled={busy === a.id}
                  oninput={(e) => growOther(e.currentTarget)}
                  onkeydown={(e) => {
                    if (e.key === 'Enter' && !e.shiftKey) {
                      e.preventDefault(); // 拦掉这次回车本身要插的换行
                      sendOther(a.id);
                    }
                    if (e.key === 'Escape') otherFor = null;
                  }}
                ></textarea>
                <button
                  class="ap-other-send"
                  title="发送"
                  aria-label="发送"
                  onclick={() => sendOther(a.id)}
                  disabled={busy === a.id || !otherText.trim()}
                >
                  <Icon name="send" size={12} />
                </button>
              </div>
            {:else}
              <button
                class="ap-opt ap-other-btn"
                onclick={() => void openOther(a.id)}
                disabled={busy === a.id}
              >
                其他…
              </button>
            {/if}
          </div>
        {/if}

        <!-- 底行：左边「不再问」（次要），右边常驻等待文案 + 两个答案。 -->
        <div class="ap-foot">
          {#if kind === 'confirm'}
            <label class="ap-rem">
              <input type="checkbox" bind:checked={remember} />
              <span>不再问</span>
            </label>
          {/if}
          <span class="ap-spacer"></span>
          <span class="ap-timer">{KIND_LABEL[kind]}</span>
          {#if kind === 'confirm'}
            <button class="ap-btn" onclick={() => resolve(a.id, false)} disabled={busy === a.id}>
              拒绝
            </button>
            <button
              class="ap-btn ap-yes"
              onclick={() => resolve(a.id, true)}
              disabled={busy === a.id}
            >
              允许
            </button>
          {/if}
        </div>
      </div>
    {/each}
    {#if err}
      <div class="ap-err">{err}</div>
    {/if}
  </div>
{/if}

<style>
  /* 输入框上沿长出来的一块：`margin: 0 4px` 跟 `.c-box` 左右边框对齐，
     下边距由 `.chat-foot` 给的 `--stack-underlap` 吃掉「gap + composer 上内边距」，
     底边正好压在 `.c-box` 顶边上（接缝处圆角由 ChatPanel 抹平）。
     ⚠️ 底色用 `surface-raised` + 一道主色左边框：它读起来是「有人在问你」，
        不是输入框自己多出来的一截（2026-11-01 用户：原来那个太小、注意不到）。 */
  .ap {
    display: flex;
    flex-direction: column;
    gap: 0;
    margin: 0 4px var(--stack-underlap, -8px);
    padding: 10px 12px;
    border: 1px solid var(--color-border);
    border-bottom: none;
    border-left-width: 3px;
    border-left-color: var(--color-primary);
    border-radius: var(--radius-lg) var(--radius-lg) 0 0;
    background: var(--color-surface-raised);
    overflow: hidden;
  }

  .ap-card + .ap-card {
    margin-top: 10px;
    padding-top: 10px;
    border-top: 1px solid var(--color-border-weak);
  }

  .ap-head {
    display: flex;
    align-items: flex-start;
    gap: 7px;
  }
  .ap-ico {
    flex: 0 0 auto;
    display: inline-flex;
    align-items: center;
    margin-top: 2px;
    color: var(--color-primary);
  }
  /* 问句：13px、整段换行、可选中 —— 这一行就是「要不要批」的全部依据。
     ⚠️ 限高 + 内部滚动（2026-11-14 用户：长文不能把卡片撑到屏幕外）—— 现在
        `.ap-q`（问句）和 `.ap-cmd`（命令块，已独立在标题行外）各带一份，纪律不变。
     ⚠️ `pre-wrap` **只能给 `.pre`**（纯文本那一种卡）：Svelte 模板会留下空格文本
        节点，容器一旦 pre-wrap，那个空格就单独占一行 19.5px。命令原文在
        `.ap-cmd` 上自己保留 pre-wrap，heredoc / `&&` 串行的换行不会塌成一行。 */
  .ap-q {
    flex: 1;
    min-width: 0;
    max-height: 168px;
    overflow-y: auto;
    font-size: 13px;
    line-height: 1.5;
    color: var(--color-text);
    word-break: break-word;
    user-select: text;
    overscroll-behavior: contain;
  }
  .ap-q.pre {
    white-space: pre-wrap;
  }
  /* 拆解图卡的标题：**一行**，不放高、不换行。左边是需求名（放不下先截它），
     右边是括号里的周期 / 里程碑（灰字，再放不下才截它）。 */
  .ap-q.decomp {
    display: flex;
    align-items: baseline;
    gap: 6px;
    max-height: none;
    overflow: hidden;
    white-space: nowrap;
  }
  .ap-t {
    flex: 0 1 auto;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .ap-m {
    flex: 0 1 auto;
    min-width: 0;
    max-width: 46%;
    overflow: hidden;
    text-overflow: ellipsis;
    font-size: 11.5px;
    color: var(--color-text-muted);
  }

  /* 原因那一行：一句人话，和下面的命令拉开半行距离 */
  .ap-why {
    font-weight: 500;
  }
  /* 命令原文：等宽 + 浅底，一眼能看出「这段是要执行的东西」，也方便逐字比对。
     独立于标题行（不跟标题文字对齐）。**恒等宽撑满卡片**：`fit-content` 居中只对
     单行短命令好看，多行命令块宽 = 最长一行，右缘参差、离卡片两边各空一截
     （2026-11-15 用户：「宽度不够，看上去好丑」）；撑满后短命令是一整条浅底带，
     长命令照常折行，两边永远齐的 —— 跟聊天里工具参数块同一个形状。
     限高 + 内部滚动从 `.ap-q` 搬过来 —— 一条 heredoc 不能把卡片撑到屏幕外
     （2026-11-14 那次的功能性纪律）。 */
  .ap-cmd {
    display: block;
    max-width: 100%;
    margin: 6px 0 0;
    max-height: 168px;
    overflow-y: auto;
    overscroll-behavior: contain;
    user-select: text;
    padding: 6px 8px;
    border-radius: var(--radius-sm);
    background: var(--color-hover);
    font-family: var(--font-mono);
    font-size: 12px;
    line-height: 1.55;
    color: var(--color-text);
    white-space: pre-wrap;
    word-break: break-word;
  }

  /* 右上角 ×：「不答了」的出口，别做成显眼按钮 —— 它是个逃生口不是主操作 */
  .ap-x {
    flex: 0 0 auto;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 18px;
    height: 18px;
    padding: 0;
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--color-text-muted);
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .ap-x:hover:not(:disabled) {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .ap-x:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  /* 云端写门阀的中文说明：同样是 sunken 小条，但**不可点、没有「查看」** */
  .ap-note {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 100%;
    margin-top: 8px;
    padding: 5px 8px;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-sm);
    background: var(--color-surface-sunken);
    color: var(--color-text-secondary);
    font-size: 11.5px;
    line-height: 1.45;
  }
  .ap-note-text { flex: 1; min-width: 0; }
  .ap-note-go {
    flex: 0 0 auto;
    padding: 1px 2px;
    border: 0;
    background: transparent;
    color: var(--color-primary);
    font-size: 11.5px;
    cursor: pointer;
  }
  .ap-note-go:hover { color: var(--color-primary-strong); }
  /* 随题挂的文档行（只给 ask_user 的真文档路径）：「查看」可点，右栏开全文 */
  .ap-doc {
    display: flex;
    align-items: center;
    gap: 6px;
    width: 100%;
    margin-top: 8px;
    padding: 5px 8px;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-sm);
    background: var(--color-surface-sunken);
    color: var(--color-text-secondary);
    font-size: 11.5px;
    text-align: left;
    cursor: pointer;
    transition: border-color var(--transition-fast);
  }
  .ap-doc:hover {
    border-color: var(--color-primary);
    color: var(--color-text);
  }
  .ap-doc-name {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-family: var(--font-mono);
    font-size: 11px;
  }
  .ap-doc-go {
    flex: 0 0 auto;
    color: var(--color-primary);
  }

  /* 拆需求计划卡：一句说明 + 两个动作（打开拆解图 / 取消）。 */
  .ap-decomp {
    margin-top: 8px;
    padding: 10px 12px;
    border: 1px solid var(--color-border-weak);
    border-radius: 8px;
    background: var(--color-surface-sunken);
  }
  .ap-decomp-note {
    color: var(--color-text-muted);
    font-size: 12px;
    line-height: 1.6;
  }
  .ap-decomp-actions {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
    margin-top: 8px;
  }
  .ap-decomp-open {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    border-color: var(--color-primary);
    color: var(--color-primary);
  }

  /* 选项区：分割线式 action sheet（一整块，行间一条发丝线） */
  .ap-opts {
    display: flex;
    flex-direction: column;
    align-items: stretch;
    margin-top: 8px;
    border-top: 1px solid var(--color-border-weak);
  }
  .ap-opt {
    display: block;
    width: 100%;
    padding: 6px 8px;
    border: none;
    border-radius: 0;
    background: transparent;
    color: var(--color-text-secondary);
    font-size: 12px;
    line-height: 1.4;
    cursor: pointer;
    text-align: left;
    /* 行内**换行**而不是省略号：action sheet 的每一行就是一句话，
       截成「先把 08 统…」比多占一行更糟。 */
    white-space: normal;
    word-break: break-word;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .ap-opt + .ap-opt,
  .ap-opt + .ap-other {
    margin-top: 3px;
  }
  .ap-opt-label {
    display: block;
  }
  .ap-opt-desc {
    display: block;
    margin-top: 1px;
    font-size: 11px;
    color: var(--color-text-muted);
    transition: color var(--transition-fast);
  }
  .ap-opt:hover:not(:disabled) {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .ap-opt:hover:not(:disabled) .ap-opt-desc {
    color: var(--color-text-secondary);
  }
  .ap-opt:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }
  /* 「其他…」：sheet 的最后一行，比选项淡一档 —— 它不是选项，是「都不对」的出口 */
  .ap-opt.ap-other-btn {
    color: var(--color-text-muted);
    border-radius: 0 0 var(--radius-sm) var(--radius-sm);
  }
  .ap-opt.ap-other-btn:hover:not(:disabled) {
    color: var(--color-text);
  }
  /* 自写行：接在 sheet 里当最后一行（不再自己套一个框），高亮画在容器上。
     ⚠️ 圆角必须有：选项行平时透明（square 无所谓），这行是**常驻 sunken 底**，
     直角会显形 —— 焦点环（box-shadow）跟着 border-radius 走，没圆角就是一圈
     直角的 ring，跟全应用的圆角输入框口径相悖（2026-11-15 用户截图）。 */
  .ap-other {
    display: flex;
    align-items: flex-end;
    gap: 6px;
    padding: 5px 4px 5px 8px;
    background: var(--color-surface-sunken);
    border-radius: var(--radius-sm);
  }
  .ap-other:focus-within {
    box-shadow: var(--color-focus-ring);
  }
  .ap-other textarea {
    flex: 1;
    min-width: 0;
    padding: 0;
    border: none;
    background: transparent;
    color: var(--color-text);
    font-size: 12px;
    line-height: 1.5;
    font-family: var(--font-ui);
    resize: none;
    overflow-y: auto;
    outline: none;
  }
  .ap-other textarea:focus-visible {
    box-shadow: none;
  }
  .ap-other textarea::placeholder {
    color: var(--color-text-muted);
  }
  .ap-other-send {
    flex: 0 0 auto;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 20px;
    height: 20px;
    padding: 0;
    border: none;
    border-radius: 50%;
    background: var(--color-primary);
    color: var(--color-on-primary);
    cursor: pointer;
    transition: background var(--transition-fast), opacity var(--transition-fast);
  }
  .ap-other-send:hover:not(:disabled) {
    background: var(--color-primary-strong);
  }
  .ap-other-send:disabled {
    background: var(--color-border);
    color: var(--color-text-muted);
    cursor: not-allowed;
  }

  /* ── 底行：次要的在左、常驻等待文案和答案在右 ── */
  .ap-foot {
    display: flex;
    align-items: center;
    gap: 8px;
    margin-top: 9px;
  }
  .ap-spacer {
    flex: 1;
    min-width: 0;
  }

  .ap-rem {
    display: flex;
    align-items: center;
    gap: 4px;
    flex: 0 0 auto;
    font-size: 11px;
    color: var(--color-text-muted);
    cursor: pointer;
    user-select: none;
  }
  /* ⚠️ `width:auto` 不能省：不然全局 input 规则会把复选框撐开 */
  .ap-rem input {
    width: auto;
    margin: 0;
    accent-color: var(--color-primary);
    cursor: pointer;
  }

  .ap-timer {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    flex: 0 0 auto;
    font-size: 11px;
    color: var(--color-text-muted);
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }

  .ap-btn {
    flex: 0 0 auto;
    height: 26px;
    padding: 0 12px;
    border: 1px solid var(--color-border);
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--color-text-secondary);
    font-size: 12px;
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast),
      border-color var(--transition-fast);
  }
  .ap-btn:hover:not(:disabled) {
    background: var(--color-hover);
    color: var(--color-text);
  }
  /* 允许 = 这张卡唯一的主操作（实心）；拒绝留描边 */
  .ap-btn.ap-yes {
    border-color: transparent;
    background: var(--color-primary);
    color: var(--color-on-primary);
  }
  .ap-btn.ap-yes:hover:not(:disabled) {
    background: var(--color-primary-strong);
    color: var(--color-on-primary);
  }
  .ap-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .ap-err {
    margin-top: 8px;
    font-size: 11px;
    color: var(--color-danger);
  }

</style>
