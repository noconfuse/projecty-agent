<script lang="ts">
  // 中栏底部的输入区：contenteditable 行内 chip + `@` / `/` 面板 + 底栏（模型 / 上下文 / 权限 / 发送）。
  //
  // chip 的六条来路（口径照抄旧 `page.html`）：
  //   ① 打 `@` 弹候选面板挑（任务 + 工作目录里的文件/目录）；
  //   ⓪ 打 `/` 弹技能面板挑（行首或空白后；只有用户级 / 项目级 —— 内置那档是助手
  //     自己按描述读的方法论，`/api/skills` 不返回它）；
  //   ② 右栏「任务」tab 里拖出来（`application/x-projecty-task`）；
  //   ③ 右栏「文件」tab 里拖出来（`application/x-projecty-file`）；
  //   ④ 消息通知里最近几条拖出来（`application/x-projecty-notif`）；
  //   ⑤ 桌面 / Finder 拖进来的真文件（浏览器没有磁盘路径 ⇒ 先 `POST /api/fs/upload`）。
  //   ⑥ 右栏「知识库」文档拖出来（`application/x-projecty-wiki`）—— 整篇引用，等同 `@` 选文档。
  // ②③④⑥ 都带一份 JS 缓存兜底：某些浏览器里 `dataTransfer.getData` 在 drop 时读不到。
  import { chat, stopCurrent, activeWorkdir, activeClient, updateDraftSnapshot } from '$lib/stores/chat.svelte';
  import { activeConnection } from '$lib/stores/app.svelte';
  import type { SkillInfo, RunChip, RunDisplay } from '$lib/api/client';
  import { api } from '$lib/api/client';
  import { onMount, tick, type Snippet } from 'svelte';
  import Icon from '$lib/components/Icon.svelte';
  import ChipPreview from '$lib/components/ChipPreview.svelte';
  import { chipIcon, fileCat, iconSvg } from '$lib/chip-view';
  import ContextBar from '$lib/components/ContextBar.svelte';
  import ModelChip from '$lib/components/ModelChip.svelte';
  import AcpModelChip from '$lib/components/AcpModelChip.svelte';
  import AcpPermChip from '$lib/components/AcpPermChip.svelte';
  import AcpModeChip from '$lib/components/AcpModeChip.svelte';
  import PermissionChip from '$lib/components/PermissionChip.svelte';
  import DirPicker from '$lib/components/DirPicker.svelte';
  import ClientPicker from '$lib/components/ClientPicker.svelte';
  import {
    chips,
    refs,
    dragCache,
    isImage,
    addChip,
    removeChip,
    clearChips,
    endDrag,
    loadRefTasks,
    loadRefProjects,
    findRefFiles,
    findRefWiki,
    loadRefSkills,
    uploadChips,
    chipsFromSaved,
    readDrag,
    attachQueue,
    attachSink,
    adoptChip,
    dequeueAttach,
    elementsSection,
    consoleSection,
    termSection,
    docSection,
    docWhere,
    wikiSection,
    quoteSection,
    skillSection,
    chipCn,
    chipKindOfCn,
    placeholderRe,
    chipFromRun,
    splitByPlaceholders,
    type Chip,
    type ChipKind
  } from '$lib/chips.svelte';

  let {
    onSend,
    hidden = false,
    // 新会话目录选择器：只有 hero（空会话）那一份要（2026-10-22 用户）。
    // 放在 `.c-box` 里当一行，跟输入框是同一个控件；有会话后目录以会话自己存的为准。
    showDir = false,
    // 有会话时同一条底带里放「切 agent + 切目录」（2026-11-21 用户：从标题栏右上角
    // 搬到输入框下面，跟空会话的 ClientPicker/DirPicker 一套布局）。父组件传控件进来，
    // Composer 只负责这条带子的外观 —— 它不该知道 AgentSwitch / DirPicker 的存在。
    // 2026-11-23 试过把它并进工具条一行，用户否掉：那一行压力太大，回到这条带子。
    meta
  }: {
    /// `attachments` = 这一轮附带的文件（相对工作目录，按 DOM 顺序）—— **只给记录用**，
    /// 让对话气泡能把裸路径还原成 chip；喂给模型的仍是 `text` 里的路径。
    /// `display` = 输入框里**原样**（文字 + chip）—— 也只给记录用，气泡按它回显，
    /// 不能把喂模型的整段（含附录）摊给用户看。
    /// 返回 `false` = 没发出去 ⇒ 输入框和 chip 都留在原地。
    onSend: (p: {
      prompt: string;
      images: string[];
      attachments: string[];
      display: RunDisplay;
    }) => void | boolean | Promise<void | boolean>;
    hidden?: boolean;
    showDir?: boolean;
    meta?: Snippet;
  } = $props();

  // ACP-only（2026-11-21 用户拍板）：所有会话都走气泡流，不再有「整屏终端」那一套。
  // 唯一还需要区分的是「内置助手 vs 外部 ACP agent」—— 决定底栏用哪组控件
  // （内置：PermissionChip/ModelChip/ContextBar；ACP：AcpPermChip/AcpModeChip/AcpModelChip）。
  // 会话内可随时切换 agent（下一轮生效）⇒ 这个判据必须是**会话级**的生效客户端。
  const isBuiltin = $derived(activeClient() === 'assistant');

  let box = $state<HTMLDivElement | null>(null);
  let editor = $state<HTMLDivElement | null>(null);

  // ── 窄栏时工具条不溢出（2026-11-22 用户：往中间挤，不够就把上下文让出去）──
  // 两档，都只让「状态」不让「操作」：先让 ContextBar（那条上下文占用条），还不够再让
  // 模型名 —— 两者真要看，宽一点的窗口就有；加文件 / 权限 / 发送一个都不能少。
  // 判据是「完整布局的内容宽 vs 可用宽」，与当前显隐无关 —— 若拿隐藏后的 scrollWidth
  // 判断，spacer 会把它撑满到 clientWidth，恢复条件永远不成立。
  // ⚠️ 不用 CSS container query：containment 会让下拉菜单的 position:fixed 改成相对
  //    本框定位（菜单全用视口坐标算 left/top），必然错位。
  let actionsEl = $state<HTMLDivElement | null>(null);
  let ctxSlotEl = $state<HTMLSpanElement | null>(null);
  let modelSlotEl = $state<HTMLSpanElement | null>(null);
  let ctxCramped = $state(false);
  let ctxTight = $state(false);

  function fitToolbar() {
    const el = actionsEl;
    const ctx = ctxSlotEl;
    if (!el || !ctx) return;
    // 同步「临时展开 → 量完整布局宽 → 收回去」，浏览器不绘制中间态，不会闪。
    // ⚠️ 量之前必须把两个 slot 钉成**不可压扁**：它们都带 `min-width: 0`，排不下时
    //    flex 会先把内容裁掉，`scrollWidth` 于是永远等于 `clientWidth` —— 「排不下」
    //    这个事实根本测不出来（2026-11-23 实测 620px 下模型名被裁掉半截、`cramped`
    //    却没触发）。gap 也恢复成常态，别拿收紧后的间距当判据。
    const slots = [ctx, modelSlotEl].filter((n): n is HTMLSpanElement => !!n);
    const prev = slots.map((n) => [n.style.display, n.style.flexShrink] as const);
    slots.forEach((n) => (n.style.flexShrink = '0'));
    const prevGap = el.style.gap;
    el.style.gap = '';

    const fits = () => el.scrollWidth <= el.clientWidth + 1;
    const show = (flags: boolean[]) =>
      slots.forEach((n, i) => (n.style.display = flags[i] ? 'inline-flex' : 'none'));

    show(slots.map(() => true));
    const full = fits();
    let tight = false;
    if (!full) {
      // 上下文条让完还放不下 ⇒ 模型名也让出去
      show(slots.map((_, i) => i !== 0));
      tight = !fits();
    }

    slots.forEach((n, i) => {
      n.style.display = prev[i][0];
      n.style.flexShrink = prev[i][1];
    });
    el.style.gap = prevGap;

    ctxCramped = !full;
    ctxTight = tight;
  }

  onMount(() => {
    fitToolbar();
    // 字体换上来之后要重量一次：首帧用的是后备字体，量出来的内容宽偏窄，
    // 真字体（PingFang / 系统 UI 字体）一上来整行会变宽 —— 不重量就永远停在
    // 「放得下」的结论上，窄栏该让出的控件一个都不让（2026-11-23 实测：
    // 760px 窗口下发送按钮被挤出框外，而 cramped 没触发）。
    void document.fonts?.ready.then(fitToolbar);
    if (!actionsEl) return;
    const ro = new ResizeObserver(fitToolbar);
    ro.observe(actionsEl);
    return () => ro.disconnect();
  });

  /// 父组件从外部聚焦输入框（首屏情境卡点了以后把光标放回输入框）。
  export function focusEditor() {
    editor?.focus();
  }

  let draggingOver = $state(false);
  /// 轻提示（「文件没传上去：…」这类）—— 不弹窗，自己淡掉
  let hint = $state('');
  let hintTimer: ReturnType<typeof setTimeout> | undefined;
  /// 正在等发送结果：`sendMessage` 一开始就把 draft 清空，它**不代表**用户清空了输入框
  /// （失败时 store 会把草稿还回来）⇒ 这期间别跟着清 DOM / chip。
  let sending = $state(false);

  // ── 顶边拖拽拉高输入框（2026-10-27 用户：「顶部可以拖拽来拉高输入框的高度，
  //    注意不要遮挡中栏对话内容，是要顶起，最要限制合适的最大高度」）──
  //
  // 形态：`.c-box` 顶边上一条 8px 高的隐形手柄（hover 显一条横杠），按住往上拖 = 拉高。
  // **「顶起而不遮挡」是布局白给的**：`.chat-foot` 是 flex 子项、不是 absolute 覆盖，
  // 它变高会把上面的 `.chat-scroll` 顶矮，对话内容一格都不遮 —— 所以手柄只需要改
  // 输入框自己的高度，别的什么都不用碰。
  //
  // 跟「自动撑高」共存：拖过一次 ⇒ `manualH` 有值，`growEditor` 只把它当**下限**
  // （内容还矮于手动高度就停在手动高度，内容超了就被内容顶高、超了 internal 滚）。
  // 清空输入框（发送出去）⇒ `manualH` 归位，回到纯自动。
  const MIN_H = 64; // 约两行（3.1em ≈ 62px），再矮没意义
  const MAX_H = 320; // 上限：中栏可视高度的一半量级，别一条输入框吃掉半屏对话
  /// 手动拖出来的高度（px）；null = 没拖过（纯自动）。
  let manualH = $state<number | null>(null);
  /// 正在拖（只影响手柄的观感：拖的时候琥珀色给反馈，**松手立刻回常态**）。
  /// ⚠️ 别拿 `manualH != null` 当这个标记 —— 那是「拖过就一直亮着」，
  ///    用户 2026-10-28：「拖拽结束需要恢复初始状态」。
  let dragging = $state(false);
  let dragStartY = 0;
  let dragStartH = 0;

  function onGripDown(e: PointerEvent) {
    if (!editor) return;
    e.preventDefault();
    dragging = true;
    dragStartY = e.clientY;
    dragStartH = editor.getBoundingClientRect().height;
    const el = editor; // 闭包里抓牢，免得拖动中被 Svelte 重建
    const move = (ev: PointerEvent) => {
      // 往上拖（clientY 变小）= 拉高 ⇒ 起始高度 +（起始 Y − 当前 Y）。
      const h = Math.round(dragStartH + (dragStartY - ev.clientY));
      const clamped = Math.max(MIN_H, Math.min(MAX_H, h));
      manualH = clamped;
      // ⚠️ 别走 growEditor()：它会先把 height 置 auto 再量 scrollHeight，拖动过程
      //    每一帧都先闪回一行高再顶回来，肉眼可见地抖。这里直接写死高度，
      //    内容超出走 `overflow-y: auto` 内部滚。
      el.style.height = `${clamped}px`;
    };
    const up = () => {
      dragging = false;
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', up);
    };
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', up);
  }

  // 附件落盘 / @ 补全的目录 = 当前会话的任务级目录（没有则回落连接默认目录），见 chat store。
  const workdir = $derived(activeWorkdir());

  // ── contenteditable 工具函数 ──

  /** 输入框里的文字，附件处换成**占位符**（跟旧版 `wbChatText` 同一个思路）。
   *  每类长这样：`[终端 2]` —— 类别字来自 `chipCn`（唯一一份），编号 = 这是该类里第几枚 chip，
   *  发送前由 `buildFromDom` 按同样的顺序认回来换成真值。
   *  ⚠️ 手写遍历 childNodes、**不能**用 innerText/textContent —— chip 里的文件名
   *     和「✕」会被一起读进去。 */
  function extractText(): string {
    const inp = editor;
    if (!inp) return '';
    let out = '';
    /// 每类数到第几枚（`[终端 1]`、`[终端 2]`…）
    const nos: Partial<Record<ChipKind, number>> = {};
    const walk = (parent: Node) => {
      for (const n of parent.childNodes) {
        if (n.nodeType === 3) {
          out += n.nodeValue;
          continue;
        }
        if (n.nodeType !== 1) continue;
        const el = n as HTMLElement;
        if (el.classList?.contains('c-chip')) {
          const fid = el.dataset.fid ?? '';
          const c = chips.items.find((x) => x.id === fid);
          // 反查不到（撤销→重做重建了节点）按文件兜底，跟原来一致
          const kind: ChipKind = c?.kind ?? 'file';
          const n = (nos[kind] ?? 0) + 1;
          nos[kind] = n;
          out += `[${chipCn(kind)} ${n}]`;
        } else if (el.tagName === 'BR') {
          out += '\n';
        } else if (el.tagName === 'DIV' || el.tagName === 'P') {
          // contenteditable 换行会产生 div/p —— 前面已经有内容才算换行
          if (out && !out.endsWith('\n')) out += '\n';
          walk(el);
        } else {
          walk(el);
        }
      }
    };
    walk(inp);
    // chip 后面垫的那个 nbsp 是给光标留位置的，不属于内容。
    return out.replace(/\u00a0/g, ' ').replace(/\n{3,}/g, '\n\n').trim();
  }

  /** 发送用的 prompt 和 images：从 DOM 提取文本，chip 按 DOM 顺序对齐。 */
  function buildFromDom(): {
    prompt: string;
    images: string[];
    attachments: string[];
    display: RunDisplay;
  } {
    const text = extractText();
    if (!text) return { prompt: '', images: [], attachments: [], display: { text: '', chips: [] } };

    const counts: Record<string, number> = {};
    // 占位符按出现顺序换成真值；类别字与 `extractText` 同一份（`placeholderRe` / `chipKindOfCn`）
    const replaced = text.replace(placeholderRe(), (whole, cn: string) => {
      const kind = chipKindOfCn(cn);
      if (!kind) return whole;
      const n = (counts[kind] = (counts[kind] ?? 0) + 1);
      // 按 DOM 顺序拿第 n 枚该类的 chip
      const domChips = getDomChips();
      const list = domChips.filter((c) => c.kind === kind);
      const c = list[n - 1];
      if (!c) return '';
      // 图片也走**路径**（2026-10-24 用户：path 是基础形态）——
      // 内置助手另外还有 base64 叠加（`images` 数组），CLI 只能拿到这条路径。
      if (kind === 'image') return c.rel ?? c.label;
      if (kind === 'task') return `任务 ${c.taskKey ?? ''}${c.title ? `（${c.title}）` : ''}`.trim();
      if (kind === 'project') return `项目 ${c.projectKey ?? ''}${c.label ? `（${c.label}）` : ''}`.trim();
      if (kind === 'msg') return c.label;
      if (kind === 'el') return `页面元素 ${c.label}`;
      if (kind === 'console') return '控制台报错（见文末）';
      if (kind === 'term') return '终端输出（见文末）';
      // 文档片段带路径 + 源文件行号：模型扫一眼就知道该改哪个文件的哪一段
      if (kind === 'doc') return `文档 ${docWhere(c)}（见文末）`;
      if (kind === 'wiki') return `知识库 ${c.label}（见文末）`;
      if (kind === 'quote') return '对话里的原文（见文末）';
      if (kind === 'skill') return `技能 ${c.skill ?? c.label}`;
      return c.rel ?? c.label;
    });

    // 图片：只有内置助手会把图本体叠进消息体（`ui.rs` 只给 builtin overlay）；
    // 外部 ACP agent 走「把路径写进 prompt、它自己读文件」那套 ⇒ 不传 images。
    const images = getDomChips()
      .filter((c) => c.kind === 'image' && isBuiltin)
      .map((c) => c.rel ?? '')
      .filter(Boolean);

    // 附件清单（文件 + 图片，按 DOM 顺序）：**只进记录**，给气泡画 chip 用。
    // ACP-only 后所有会话都有用户气泡（ACP 轮次 prompt 不再恒为 None）⇒ 一律带上。
    const attachments = getDomChips()
      .filter((c) => (c.kind === 'file' || c.kind === 'image') && !!c.rel)
      .map((c) => c.rel!);

    // 「选中的页面元素」的完整描述（选择器 / 尺寸 / 样式 / 祖先链）统一附录在末尾，
    // 正文里只留一行短引用 —— 塞在句子中间会把用户的话切碎。
    const body = replaced.replace(/[ \t]+\n/g, '\n').replace(/\n{3,}/g, '\n\n').trim();
    const domChips = getDomChips();
    const extra = [
      elementsSection(domChips),
      consoleSection(domChips),
      termSection(domChips),
      docSection(domChips),
      wikiSection(domChips),
      quoteSection(domChips),
      skillSection(domChips)
    ]
      .filter(Boolean)
      .join('\n\n');
    return {
      prompt: extra ? `${body}\n\n${extra}` : body,
      images,
      attachments,
      // 气泡回显用：`text` 里的占位符 + 按 DOM 顺序的 chip，跟输入框长得一样。
      // ⚠️ 整枚 chip 都带上（只去掉 id）：气泡里的 hover 预览要跟输入框里看到**同一份**
      //    内容（选中的原文 / 文档位置 / 页面元素…），只留 kind/label/rel 时气泡那边
      //    退回通用文件预览 —— pptx 拉不出正文，就只剩个文件名（2026-10-27 用户报）。
      display: {
        text,
        chips: domChips.map((c): RunChip => {
          const { id: _id, ...rest } = c;
          return rest;
        })
      }
    };
  }

  /** 按 DOM 顺序拿所有 chip（chip 元素上的 data-fid ↔ chips.items 的 id）。 */
  function getDomChips(): Chip[] {
    if (!editor) return [];
    const out: Chip[] = [];
    editor.querySelectorAll('.c-chip').forEach((el) => {
      const fid = (el as HTMLElement).dataset.fid ?? '';
      const c = chips.items.find((x) => x.id === fid);
      if (c) out.push(c);
    });
    return out;
  }

  /** 一枚 chip 在输入框 DOM 里的样子（胶囊 + 后面垫一个可编辑空位）。
   *
   * 只有这一份：点进来 / 拖进来 / `@` 选中 / 撤回回填 铺的都是它 —— 各处各写一套
   * markup，撤销栈和事件委托（认 `data-fid`）就会只对其中几套生效。
   */
  function chipHtml(c: Chip): string {
    const iconName = chipIcon(c);
    const tone = chipTone(c);
    const cls = tone ? `c-chip t-${tone}` : 'c-chip';
    // ⚠️ ✕ 用 <span> 不用 <button>：contenteditable 里的交互元素会被 WebKit 的编辑引擎
    //    特殊对待（抢 selection、还疑似是它把「替换插入」的撤销单元拆坏的帮凶）。
    return (
      `<span class="${cls}" contenteditable="false" data-fid="${escapeHtml(c.id)}">` +
      `<span class="c-chip-ic" contenteditable="false" data-icon="${iconName}">${iconSvg(iconName)}</span>` +
      `<span class="c-chip-label" contenteditable="false">${escapeHtml(c.label)}</span>` +
      `<span class="c-chip-x" contenteditable="false" role="button" title="去掉" aria-label="去掉 ${escapeHtml(c.label)}">✕</span>` +
      `</span>&nbsp;`
    );
  }

  /** 把一枚 chip 元素插到光标处（光标不在输入框就追加到末尾），后面垫一个可编辑空位。 */
  function insertChipEl(c: Chip) {
    const inp = editor;
    if (!inp) return;

    // ⚠️ 撤销栈：必须走 `execCommand('insertHTML')` 才进浏览器**原生**撤销栈 ——
    //    之前用 `range.insertNode` 的纯 JS DOM 修改不进栈，还会把已有打字的撤销记录
    //    冲掉（2026-10-22 用户：「chip 没法 Cmd+Z 撤回，只能 Backspace」）。
    //    chip + 垫位 nbsp 作为**一步**插入，Cmd+Z 一次全撤掉。
    // ⚠️ 交互（✕ / hover 预览）不在节点上绑监听：撤销→重做后节点是**重建**的，绑了也丢。
    //    全走 editor 上的事件委托（见 onEditorClick / onEditorMouseOver/Out）。
    const html = chipHtml(c);

    // execCommand 插在**当前选区**：光标不在输入框 ⇒ 先挪到末尾（不 focus 时 selection 设不进去）。
    inp.focus();
    const sel = window.getSelection();
    if (!sel || !sel.rangeCount || !inp.contains(sel.anchorNode)) {
      const r = document.createRange();
      r.selectNodeContents(inp);
      r.collapse(false);
      sel?.removeAllRanges();
      sel?.addRange(r);
    }
    // 选区里有内容（比如 `@` 面板选中的 `@词`）会被**替换**掉 —— 同样进撤销栈。
    document.execCommand('insertHTML', false, html);
    // ⚠️ 别指望浏览器把光标放到插入内容之后：headless Chrome 实测插完光标停在
    //    编辑区**开头**（2026-10-26 `/` 选完技能再打字，文字全跑到 chip 前面）。
    //    显式摆一次（贴着 chip 之后，不管后面还有没有文字），WKWebView / Chromium 都稳。
    const inserted = inp.querySelector(`.c-chip[data-fid="${CSS.escape(c.id)}"]`) as HTMLElement | null;
    if (inserted) {
      inp.focus();
      const r = document.createRange();
      r.setStartAfter(inserted);
      r.collapse(true);
      const s = window.getSelection();
      s?.removeAllRanges();
      s?.addRange(r);
    }

    syncDraft();
    growEditor();
  }

  /** 去掉一枚 chip（从 DOM 里删掉 + 从登记表里删掉）。 */
  function removeChipEl(id: string) {
    const el = editor?.querySelector(`.c-chip[data-fid="${id}"]`);
    if (el) {
      // 顺带把后面那个垫位一起清掉
      const next = el.nextSibling;
      if (next && next.nodeType === 3 && next.nodeValue === '\u00a0') next.remove();
      el.remove();
    }
    // ⚠️ 悬停中的元素被删，浏览器**不补发 mouseout** ⇒ 浮层没人关，得在这手动收
    // （2026-10-22 用户：hover 出浮层后删 chip，浮层残留）。
    if (pv?.chip.id === id) hidePreview();
    removeChip(id);
    syncDraft();
    growEditor();
  }

  /** 同步 chat.draft（发送时 + 输入时，ContextBar 要用）。
   *  顺带把 {文字 + chip} 快照喂给 store 的草稿仓库 —— 各会话独立，
   *  切走再切回时草稿原样还在（2026-11-26 用户）。
   *  ⚠️ chip 去掉内部 id：仓库存的是 RunChip 形状，回灌时 addChip 会重新分配 id。 */
  function syncDraft() {
    const v = extractText();
    lastInternalDraft = v;
    chat.draft = v;
    const snap: RunChip[] = chips.items.map((c) => {
      const { id: _id, ...rest } = c;
      return rest as RunChip;
    });
    updateDraftSnapshot(v, snap);
  }

  /** 清空输入框 + 撤掉所有 chip（发完消息时用）。 */
  function clearEditor() {
    if (editor) editor.innerHTML = '';
    clearChips();
    hidePreview(); // chip 全没了，浮层（若有）一并收
    lastInternalDraft = '';
    chat.draft = '';
    growEditor();
  }

  /** 输入框跟着内容长高（自动时最多 8 行）。
   *  手动拖过（`manualH` 非空）⇒ 内容高度只在「超过手动高度」时才顶上去，
   *  否则停在手动高度（手动是下限，不是上限）。 */
  function growEditor() {
    const el = editor;
    if (!el) return;
    el.style.height = 'auto';
    const auto = Math.min(el.scrollHeight, manualH != null ? MAX_H : 168);
    el.style.height = `${manualH != null ? Math.max(auto, manualH) : auto}px`;
  }

  /** 视觉上干净了（没字也没 chip）就整个清掉 —— contenteditable 删空后会留一个 `<br>`，
   *  留着它 `:empty` 不生效、占位提示显示不出来。 */
  function cleanEmpty() {
    if (!editor || editor.querySelector('.c-chip')) return;
    if ((editor.textContent || '').trim() === '' && editor.innerHTML !== '') {
      editor.innerHTML = '';
    }
  }

  // ── `@` 面板 ──
  let atOpen = $state(false);
  let atQ = $state('');
  let atSel = $state(0);
  let atTimer: ReturnType<typeof setTimeout> | undefined;
  let atPanelEl = $state<HTMLDivElement | null>(null);

  interface AtItem {
    /// 面板分组（`@` 列Projecty里的真实任务 / 项目 / 知识库文档和工作目录里的文件）
    group: 'task' | 'project' | 'wiki' | 'file';
    /// 数据源自身的稳定身份：task_key / 项目 key / wiki_id / 文件相对路径。
    /// each 的 key 只认它，绝不拿 label/meta 这些展示文本拼 —— 标题可以重复，
    /// 两篇同标题同 scope 的文档用展示文本拼就会 each_key_duplicate。
    id: string;
    kind: ChipKind;
    label: string;
    meta: string;
    chip: Omit<Chip, 'id'>;
  }

  const atItems = $derived.by<AtItem[]>(() => {
    const q = atQ.trim().toLowerCase();
    const tasks = refs.tasks
      .filter((t) => !q || `${t.task_key} ${t.title}`.toLowerCase().includes(q))
      .slice(0, 6)
      .map((t): AtItem => ({
        group: 'task',
        id: t.task_key,
        kind: 'task' as ChipKind,
        label: t.title || t.task_key,
        meta: t.task_key,
        chip: { kind: 'task' as ChipKind, label: t.title || t.task_key, taskKey: t.task_key, title: t.title }
      }));
    const projects = refs.projects
      .filter((p) => !q || `${p.key} ${p.name}`.toLowerCase().includes(q))
      .slice(0, 6)
      .map((p): AtItem => ({
        group: 'project',
        id: p.key,
        kind: 'project' as ChipKind,
        label: p.name || p.key,
        meta: p.key,
        chip: { kind: 'project' as ChipKind, label: p.name || p.key, projectKey: p.key }
      }));
    // wikiSearch 是「标题或正文」全文搜（服务端已按相关性排序 + findRefWiki 截断），
    // 这里不再按标题二次过滤，否则正文命中的、正是用户想引用的那篇会被误杀。
    const wikis = refs.wiki
      .slice(0, 8)
      .map((w): AtItem => ({
        group: 'wiki',
        id: w.id,
        kind: 'wiki' as ChipKind,
        label: w.title || w.id,
        meta: w.scope === 'project' ? '项目文档' : w.scope === 'global' ? '全局文档' : '知识库',
        // 整篇引用：只带 wiki_id + 标题，不带 text ⇒ 提示词走「读全文参考」口径（见 chips.wikiSection）
        chip: { kind: 'wiki' as ChipKind, label: w.title || w.id, wikiId: w.id }
      }));
    const files = refs.files
      .slice(0, 8)
      .map((f): AtItem => ({
        group: 'file',
        id: f.path,
        kind: (f.dir ? 'dir' : 'file') as ChipKind,
        label: f.name,
        meta: f.path,
        chip: {
          kind: (f.dir ? 'dir' : 'file') as ChipKind,
          label: f.name,
          rel: f.path,
          size: f.dir ? undefined : f.size
        }
      }));
    return [...tasks, ...projects, ...wikis, ...files];
  });

  /** 分组渲染用：任务 / 项目 / 知识库 / 文件 四组（空组不显示），row 带着它在 atItems 里的全局序号。 */
  const atGroups = $derived.by(() => {
    const groups: { title: string; rows: { it: AtItem; i: number }[] }[] = [
      { title: '任务', rows: [] },
      { title: '项目', rows: [] },
      { title: '知识库', rows: [] },
      { title: '文件', rows: [] }
    ];
    const at: Record<AtItem['group'], number> = { task: 0, project: 1, wiki: 2, file: 3 };
    atItems.forEach((it, i) => {
      groups[at[it.group]].rows.push({ it, i });
    });
    return groups.filter((g) => g.rows.length > 0);
  });

  /** 光标前是不是正好在一个 `@词` 里。返回词（不含 @）或 null。 */
  function atToken(): { range: Range; word: string } | null {
    const sel = window.getSelection();
    if (!sel || !sel.rangeCount || !editor) return null;
    const range = sel.getRangeAt(0);
    if (!editor.contains(range.startContainer)) return null;

    // 拿光标前的文本：从 range.startContainer 往前翻
    const node = range.startContainer;
    if (node.nodeType !== 3) return null;
    const text = node.nodeValue ?? '';
    const pos = range.startOffset;
    const before = text.slice(0, pos);
    const m = /@([^\s@]*)$/.exec(before);
    if (!m) return null;

    // 造一个 range 罩住 `@词` 整段（删除时用）
    const atRange = document.createRange();
    atRange.setStart(node, pos - m[0].length);
    atRange.setEnd(node, pos);
    return { range: atRange, word: m[1] };
  }

  function scanAt() {
    const t = atToken();
    if (!t) {
      closeAt();
      return;
    }
    const changed = !atOpen || atQ !== t.word;
    atOpen = true;
    atSel = 0;
    if (changed) {
      atQ = t.word;
      const conn = activeConnection.name;
      if (conn) {
        void loadRefTasks(conn);
        void loadRefProjects(conn);
        // 知识库文档按标题搜；debounce 和文件共用 atTimer，两次搜索一起错峰
        if (atTimer) clearTimeout(atTimer);
        atTimer = setTimeout(() => {
          void findRefWiki(conn, t.word);
          if (workdir) void findRefFiles(workdir, t.word);
        }, 180);
      } else if (workdir) {
        if (atTimer) clearTimeout(atTimer);
        atTimer = setTimeout(() => void findRefFiles(workdir, t.word), 180);
      }
    }
  }

  function closeAt() {
    if (atTimer) clearTimeout(atTimer);
    atTimer = undefined;
    atOpen = false;
    atQ = '';
    atSel = 0;
  }

  /** 面板开着时的按键。返回 true = 这个键我吃掉了（别拿去发送）。 */
  function onAtKey(e: KeyboardEvent): boolean {
    if (!atOpen) return false;
    const n = atItems.length;
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      if (!n) return false;
      e.preventDefault();
      atSel = (atSel + (e.key === 'ArrowDown' ? 1 : n - 1)) % n;
      // 面板 240px 封顶后选中项会滚出可视区 —— 跟到视野里（等 DOM 先把 .on 画上）
      void tick().then(() => {
        atPanelEl?.querySelector('.at-row.on')?.scrollIntoView({ block: 'nearest' });
      });
      return true;
    }
    if (e.key === 'Enter' || e.key === 'Tab') {
      if (!n) return false; // 没得可选 ⇒ 回车照常发送
      e.preventDefault();
      pickAt(atSel);
      return true;
    }
    if (e.key === 'Escape') {
      e.preventDefault();
      closeAt();
      return true;
    }
    return false;
  }

  /** 选中第 i 个：把 `@词` 从 DOM 里抹掉，原位插 chip。 */
  function pickAt(i: number) {
    const it = atItems[i];
    if (!it) return;
    const t = atToken();
    // ⚠️ 撤销单元**拆开**（2026-10-22 用户：「@ 插的 chip Cmd+Z 撤不掉，chip 后面还冒出个 @」）：
    //    之前把选区设为 `@词`、让 insertHTML 一步「替换」—— WebKit 对这个 compound
    //    （删文本 + 插不可编辑元素）的撤销单元是坏的：第一次 Cmd+Z 只还原文本、chip 赖着不走，
    //    之后再怎么撤 chip 都纹丝不动。改成两个**各自干净**的原生步骤：
    //    ① `execCommand('delete')` 纯文本删除（进栈）；② insertChipEl 纯插入（进栈，
    //    和拖放 / 「＋」添文件同一类单元 —— 那条路用户验证过能撤）。
    //    ⇒ 第一次 Cmd+Z 撤 chip，第二次把 `@词` 拿回来。
    editor?.focus();
    if (t) {
      const sel = window.getSelection();
      sel?.removeAllRanges();
      sel?.addRange(t.range);
      document.execCommand('delete');
    }
    const chip = addChip(it.chip);
    insertChipEl(chip);
    closeAt();
    editor?.focus();
  }

  // ── `/` 技能面板 ──
  // 交互口径跟 `@` 面板完全一致（同一块浮层、同一套按键），只是候选换成技能。
  // 触发规则比 `@` 严：`/` 必须在**行首或空白后** —— 否则 `src/lib`、URL 里的斜杠
  // 全会弹面板，正常打字被打断。
  let slOpen = $state(false);
  let slQ = $state('');
  let slSel = $state(0);
  let slPanelEl = $state<HTMLDivElement | null>(null);

  const slItems = $derived.by<SkillInfo[]>(() => {
    const q = slQ.trim().toLowerCase();
    return refs.skills
      // ⚠️ 内置那一档不用滤：`/api/skills` 已经不返回它（见 `ui::list_skills`）。
      // 内部技能（`internal: true`，如 unattended）是**事件自动执行**时的规范，
      // 用户手打 `/unattended` 本身就推翻了它的触发条件 ⇒ 不进这个面板。
      // 禁用的技能（`enabled: false`）也不进 —— 用户在技能中心拨了开关。
      .filter((s) => !s.internal && s.enabled !== false)
      .filter((s) => !q || `${s.name} ${s.description}`.toLowerCase().includes(q))
      .slice(0, 20);
  });

  /** 按来源分组渲染（用户级 / 项目级），row 带它在 `slItems` 里的全局序号。 */
  const slGroups = $derived.by(() => {
    const groups: { title: string; rows: { s: SkillInfo; i: number }[] }[] = [
      { title: '用户级', rows: [] },
      { title: '项目级', rows: [] }
    ];
    const at: Record<'user' | 'project', number> = { user: 0, project: 1 };
    slItems.forEach((s, i) => {
      if (s.tier !== 'user' && s.tier !== 'project') return;
      groups[at[s.tier]].rows.push({ s, i });
    });
    return groups.filter((g) => g.rows.length > 0);
  });

  /** 光标前是不是正好在一个 `/词` 里（行首 / 空白后那个斜杠）。返回词（不含 `/`）或 null。 */
  function slashToken(): { range: Range; word: string } | null {
    const sel = window.getSelection();
    if (!sel || !sel.rangeCount || !editor) return null;
    const range = sel.getRangeAt(0);
    if (!editor.contains(range.startContainer)) return null;
    const node = range.startContainer;
    if (node.nodeType !== 3) return null;
    const text = node.nodeValue ?? '';
    const pos = range.startOffset;
    const before = text.slice(0, pos);
    const m = /(^|\s)\/([^\s/]*)$/.exec(before);
    if (!m) return null;

    // 罩住 `/词` 整段（选中后删除它，chip 插在原位）
    const slashAt = pos - m[2].length - 1;
    const r = document.createRange();
    r.setStart(node, slashAt);
    r.setEnd(node, pos);
    return { range: r, word: m[2] };
  }

  function scanSlash() {
    // 技能是内置助手的东西（`read_skill` 是它的工具）；外部 ACP agent 弹了也没用。
    if (!isBuiltin) {
      closeSlash();
      return;
    }
    const t = slashToken();
    if (!t) {
      closeSlash();
      return;
    }
    const changed = !slOpen || slQ !== t.word || refs.skillsDir !== workdir;
    slOpen = true;
    closeAt(); // 同一时刻只开一块浮层
    if (changed) {
      slQ = t.word;
      slSel = 0;
      void loadRefSkills(workdir);
    }
  }

  function closeSlash() {
    slOpen = false;
    slQ = '';
    slSel = 0;
  }

  /** 面板开着时的按键。返回 true = 这个键我吃掉了（别拿去发送）。 */
  function onSlashKey(e: KeyboardEvent): boolean {
    if (!slOpen) return false;
    const n = slItems.length;
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      if (!n) return false;
      e.preventDefault();
      slSel = (slSel + (e.key === 'ArrowDown' ? 1 : n - 1)) % n;
      void tick().then(() => {
        slPanelEl?.querySelector('.at-row.on')?.scrollIntoView({ block: 'nearest' });
      });
      return true;
    }
    if (e.key === 'Enter' || e.key === 'Tab') {
      if (!n) return false;
      e.preventDefault();
      pickSlash(slSel);
      return true;
    }
    if (e.key === 'Escape') {
      e.preventDefault();
      closeSlash();
      return true;
    }
    return false;
  }

  /** 选中第 i 个技能：抹掉 `/词`，原位插一枚技能 chip（撤销步骤跟 `@` 一致：两步）。 */
  function pickSlash(i: number) {
    const s = slItems[i];
    if (!s) return;
    const t = slashToken();
    editor?.focus();
    if (t) {
      const sel = window.getSelection();
      sel?.removeAllRanges();
      sel?.addRange(t.range);
      document.execCommand('delete');
    }
    const chip = addChip({ kind: 'skill', label: s.name, skill: s.name });
    insertChipEl(chip);
    closeSlash();
    editor?.focus();
  }

  // ── 拖拽 ──
  function onDragOver(e: DragEvent) {
    if (!e.dataTransfer) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = 'copy';
    draggingOver = true;
  }
  function onDragLeave() {
    draggingOver = false;
  }

  async function onDrop(e: DragEvent) {
    e.preventDefault();
    draggingOver = false;
    const dragged = readDrag(e.dataTransfer, dragCache.payload);
    endDrag();
    if (dragged) {
      if (dragged.type === 'task') {
        const key = String(dragged.payload.taskKey ?? dragged.payload.task_key ?? '');
        const title = String(dragged.payload.title ?? '');
        if (key) {
          const c = addChip({ kind: 'task', label: title || key, taskKey: key, title });
          insertChipEl(c);
        }
      } else if (dragged.type === 'file') {
        const rel = String(dragged.payload.rel ?? '');
        const name = String(dragged.payload.name ?? rel);
        const isDir = !!dragged.payload.isDir;
        if (rel) {
          const c = addChip({ kind: isDir ? 'dir' : 'file', label: name, rel });
          insertChipEl(c);
        }
      } else if (dragged.type === 'notif') {
        const summary = String(dragged.payload.summary ?? '');
        const key = String(dragged.payload.task_key ?? '');
        if (key) {
          const c = addChip({ kind: 'task', label: summary || key, taskKey: key });
          insertChipEl(c);
        } else if (summary) {
          const c = addChip({ kind: 'msg', label: summary });
          insertChipEl(c);
        }
      } else if (dragged.type === 'wiki') {
        // 整篇引用：只带 wiki_id + 标题（无 text ⇒ 提示词走「读全文参考」口径）。
        const id = String(dragged.payload.id ?? dragged.payload.wiki_id ?? '');
        const title = String(dragged.payload.title ?? '');
        if (id) {
          const c = addChip({ kind: 'wiki', label: title || id, wikiId: id });
          insertChipEl(c);
        }
      }
      return;
    }
    // 桌面拖进来的真文件（拖目录时 files 是空的 —— 整目录拖拽不支持）
    const files = [...(e.dataTransfer?.files ?? [])];
    if (!files.length) return;
    await insertFiles(files);
  }

  // ── 粘贴图片 / 桌面拖入（以及原生框调不起来时回落的 `<input type=file>`）：都走这儿 ──
  /**
   * 真文件（`<input type=file>` / 剪贴板 / Finder）一律先落盘再成 chip：
   * 浏览器拿不到磁盘路径（安全策略只给内容），而内置助手 `read_file` 只认工作目录里的相对路径。
   *
   * ⚠️「＋」不在这里 —— 它弹的是系统原生多选框（见 `pickFiles`），拿回来的已经是落好盘的路径。
   *
   * ⚠️ **不按模型能力拦图片**（2026-11-11 用户：粘贴图片弹「当前模型读不了图片」很烦，
   *    这层门禁已经删了两次，别再捡回来）。收下就是收下：发送时后端会把图片折成**路径**
   *    写进 prompt（`ui.rs::send` 那一段），能看图的模型直接看，读不了图的模型拿到路径
   *    自己用工具处理 —— 拦在输入框只会让用户以为功能坏了。
   */
  async function insertFiles(files: File[]) {
    if (!files.length) return;
    if (!workdir) {
      hint = '这个员工没配工作目录，文件没地方落';
      return;
    }
    // 上传失败要让用户看见（之前 uploadChips 静默返回 []，「没效果」完全没线索）。
    let added: Chip[] = [];
    try {
      added = await uploadChips(workdir, files);
    } catch (err) {
      hint = `文件没传上去：${err instanceof Error ? err.message : String(err)}`;
      hintTimer = setTimeout(() => (hint = ''), 5000);
      return;
    }
    for (const c of added) insertChipEl(c);
    if (added.length) editor?.focus();
  }

  let fileIn = $state<HTMLInputElement | null>(null);
  let pickingFiles = $state(false);

  /// 「＋」添附件：先走**系统原生多选框**（跟「选择目录」同一套 helper —— 顶到最前、面板中文、
  /// 一次可选多个），后端把选中的文件复制进 `.projecty/uploads/` 再回 chip 需要的
  /// `{name, path, size}`。
  ///
  /// ⚠️ 以前这里就是一句 `fileIn.click()`：WKWebView 那个框在裸二进制（开发版的
  ///    `target/debug/projecty`）里**藏在应用窗口后面**、而且只有英文，用户点了以为没反应
  ///    （2026-11-11 报）。现在两处「选东西」的入口弹的是同一个 helper，观感统一。
  /// ⚠️ 这台机器弹不出原生框（Windows / macOS 没装 Xcode 命令行工具）⇒ 后端回 `reason`，
  ///    这里安静回落到 `<input type=file>` —— 老路还能用，只是面板可能不顶到最前。
  async function pickFiles() {
    if (pickingFiles) return;
    if (!workdir) {
      hint = '这个员工没配工作目录，文件没地方落';
      hintTimer = setTimeout(() => (hint = ''), 4000);
      return;
    }
    pickingFiles = true;
    try {
      const r = await api.fsAttach(workdir);
      if (r.reason) {
        fileIn?.click();
        return;
      }
      if (r.cancelled) return;
      const added = chipsFromSaved(r.files ?? []);
      for (const c of added) insertChipEl(c);
      if (added.length) editor?.focus();
    } catch (e) {
      hint = `附件没选成：${e instanceof Error ? e.message : String(e)}`;
      hintTimer = setTimeout(() => (hint = ''), 5000);
    } finally {
      pickingFiles = false;
    }
  }

  // ── 粘贴：剪贴板里的图片当附件收下（截图 / 复制图片都能直接贴进输入框）──
  // ⚠️ 只管输入框里的粘贴，别处粘贴不掺和；粘的是文本 ⇒ 原样放行。
  function onPaste(e: ClipboardEvent) {
    const files = [...(e.clipboardData?.files ?? [])];
    if (!files.length) return;
    const imgs = files.filter((f) => (f.type || '').startsWith('image/') || isImage(f.name));
    if (!imgs.length) return;
    e.preventDefault();
    void insertFiles(imgs);
  }

  // ── chip 悬停预览 ──
  //
  // 浮层版式在 `AttachPreview.svelte`：**对话气泡里的附件 chip 共用同一份**
  // （2026-10-24 用户：气泡里的文件也要 hover 看预览）。这里只负责「哪一枚、放哪儿」，
  // 拉正文 / 图片 / PDF 的处理全在组件里 —— 两处各画一套就会漂。
  let pv = $state<{ chip: Chip; x: number; y: number; below: boolean } | null>(null);

  function showPreview(c: Chip, el: HTMLElement) {
    const r = el.getBoundingClientRect();
    // 浮层宽 240px（跟 `AttachPreview` 的 width 一致）：右边贴不住屏幕就往里收
    const x = Math.max(8, Math.min(r.left, window.innerWidth - 240 - 12));
    // 上面放不下就翻到 chip 下方（预览最高 ~180px，留点余量）
    const below = r.top < 200;
    pv = { chip: c, x, y: below ? r.bottom : r.top, below };
  }
  function hidePreview() {
    pv = null;
  }

  /** 这枚 chip 染哪类淡底色（css class `t-<tone>`）；task/msg 有自己的语义色，目录/项目不上色。 */
  function chipTone(c: Chip): string {
    if (c.kind === 'task') return 'task';
    if (c.kind === 'el') return 'el';
    if (c.kind === 'console') return 'console';
    if (c.kind === 'term') return 'term';
    if (c.kind === 'quote' || c.kind === 'wiki') return 'quote';
    if (c.kind === 'skill') return 'skill';
    if (c.kind === 'doc') return fileCat(c.rel ?? c.label) || '';
    if (c.kind === 'dir' || c.kind === 'project') return '';
    const cat = c.kind === 'image' ? 'image' : fileCat(c.label);
    return cat || '';
  }

  // ── 发送 ──
  async function submit() {
    closeAt();
    const { prompt, images, attachments, display } = buildFromDom();
    if (!prompt) return;
    const raw = extractText();
    sending = true;
    try {
      const sent = await onSend({ prompt, images, attachments, display });
      // 没发出去（409 / 网络断）⇒ 草稿和 chip 原样留着，别让人重打一遍。
      // DOM 没动过，只需把 store 里的 draft 从空改回**原始草稿**（不是带附录的 prompt）。
      // 请求期间用户又改了输入 ⇒ 以他现在的为准，别用旧文本盖回去。
      if (sent === false) {
        if (extractText() === raw) {
          lastInternalDraft = raw;
          chat.draft = raw;
        }
        return;
      }
      clearEditor();
    } finally {
      sending = false;
    }
  }

  // Enter 直接发送（用户 2026-10-20：「不要让我 Ctrl+Enter」）；Shift+Enter 换行。
  // ⚠️ 发送判断不在 keydown 做：中文输入法「拼音串按 Enter 直接上屏英文」时，
  // WebKit 是 compositionend 先于 keydown（keydown 时 isComposing 已是 false）、
  // Chromium 顺序相反 —— 查 isComposing 一边拦得住一边拦不住（2026-10-22 误发送报告）。
  // 改在 beforeinput 判断：只有真换行才发送 ——
  // IME 上屏那一下 Enter 被输入法消费，根本不产生 insertParagraph，两个引擎行为一致。
  // ⚠️ 但 Shift/Enter 的区分**不能**信 inputType：规范说 Shift+Enter 报 insertLineBreak，
  // Chromium 照做，WKWebView 却照样报 insertParagraph ⇒ Shift+Enter 被直接发出去
  // （2026-10-22 用户报告）。所以在 keydown（先于 beforeinput）记下这次 Enter 带没带
  // Shift，beforeinput 里认这个记录：带了就放行让浏览器自己换行。
  let enterWithShift = false;

  function onBeforeInput(e: InputEvent) {
    // 光标万一还是钻进了 chip（WKWebView 的老毛病）⇒ 一个字都别让它落进去，
    // 把光标挪到 chip 后面由用户再敲一次。
    const inChip = chipAtSelection();
    if (inChip) {
      e.preventDefault();
      caretAfterChip(inChip);
      return;
    }
    if (e.inputType === 'insertParagraph' || e.inputType === 'insertLineBreak') {
      if (enterWithShift) {
        enterWithShift = false; // Shift+Enter：放行，浏览器自己换行
        return;
      }
      if (e.inputType === 'insertParagraph') {
        e.preventDefault();
        void submit();
      }
    }
  }

  function onKeydown(e: KeyboardEvent) {
    if (onSlashKey(e)) return;
    if (onAtKey(e)) return;
    // 见 onBeforeInput 头注：Shift+Enter 的 Shift 在这记，beforeinput 里认
    if (e.key === 'Enter' && !e.isComposing) enterWithShift = e.shiftKey;
    // Backspace 贴着 chip 删：交给浏览器会先删 chip 后面那个 nbsp 垫位、第二次才动 chip，
    // 而且 chip 里有 <button> —— WebKit 的编辑引擎碰到交互元素会把 selection 抢过去，
    // 用户看到的就是「光标跳走 / 第一次没删 chip」（2026-10-21 报告）。自己拦：
    // 光标前一个非空白节点是 chip ⇒ 拦下来整个删 + 把光标放到 chip 之前的文本位置。
    if (e.key === 'Backspace' && !e.isComposing) {
      if (tryDeleteChipBeforeCaret()) e.preventDefault();
    }
  }

  /** 光标前面（跳过空白）是 chip 就把那枚 chip 整个删掉。返回 true = 拦下了。 */
  function tryDeleteChipBeforeCaret(): boolean {
    const inp = editor;
    if (!inp) return false;
    const sel = window.getSelection();
    if (!sel || !sel.rangeCount) return false;
    const range = sel.getRangeAt(0);
    if (!range.collapsed) return false; // 有选区就让浏览器删选区（里面带 chip 也一起删）
    if (!inp.contains(range.startContainer)) return false;

    // 拿「光标前一个有意义的东西」：
    //   - 光标在文本节点里 offset>0 ⇒ 前面是字符，让浏览器删
    //   - 光标在文本节点开头 / 在元素之间 ⇒ 往前翻，跳过纯空白的文本节点
    let node: Node | null = null;
    const c = range.startContainer;
    const off = range.startOffset;
    if (c.nodeType === 3) {
      if (off > 0) {
        // 光标前的字符：是空白我们才继续往前找 chip；不是空白就让浏览器删字符
        const ch = (c.nodeValue ?? '')[off - 1];
        if (ch && ch !== '\u00a0' && ch !== ' ' && ch !== '\n') return false;
        // 空白也会被浏览器吃掉 —— 但我们想在「吃掉空白后露出 chip」的那一下拦。
        // 简化：光标前是空白 ⇒ 直接当「贴着 chip」处理（用户感知就是「我想删 chip」）。
      }
      node = c;
    } else if (c.nodeType === 1) {
      // 光标在元素之间（offset 是子节点索引）：前一个子节点是候选
      node = (c.childNodes[off - 1] as Node | undefined) ?? null;
    }
    // 从 node 往前翻，跳过纯空白文本
    let cur: Node | null = node;
    for (;;) {
      if (!cur) return false;
      if (cur.nodeType === 3) {
        const t = (cur.nodeValue ?? '').replace(/[\u00a0 \n]/g, '');
        if (t === '') {
          cur = cur.previousSibling;
          continue;
        }
        return false; // 前面是真文字
      }
      if (cur.nodeType === 1) {
        const el = cur as HTMLElement;
        if (el.classList?.contains('c-chip')) {
          // 找到了：删这枚 chip，把光标放到 chip 之前的位置
          const fid = el.dataset.fid ?? '';
          // 记录 chip 之前的插入点：前一个兄弟
          const prev = el.previousSibling;
          removeChipEl(fid);
          // 光标落到 prev 末尾（prev 是文本 ⇒ 文本尾；prev 是元素 ⇒ 元素后）
          if (sel) {
            const r2 = document.createRange();
            if (prev && prev.nodeType === 3) {
              r2.setStart(prev, (prev.nodeValue ?? '').length);
            } else if (prev) {
              r2.setStartAfter(prev);
            } else {
              r2.setStart(inp, 0);
            }
            r2.collapse(true);
            sel.removeAllRanges();
            sel.addRange(r2);
          }
          return true;
        }
        // 前面是别的元素（<br> / <div>）：不算 chip，让浏览器走默认
        return false;
      }
      return false;
    }
  }

  /** 输入时同步 draft（ContextBar 要实时算上下文占用）+ 自动长高 + `@` / `/` 面板扫描。 */
  function onInput() {
    cleanEmpty();
    pruneChips();
    syncDraft();
    growEditor();
    scanAt();
    scanSlash();
  }

  /** Cmd+Z 撤掉 chip 后（insertHTML 进的是原生撤销栈，撤销触发 input）DOM 里已经没了
   *  ⇒ 登记表同步摘掉，不然 chips.items 里留死 chip。 */
  function pruneChips() {
    if (!editor) return;
    for (const c of [...chips.items]) {
      if (!editor.querySelector(`.c-chip[data-fid="${CSS.escape(c.id)}"]`)) {
        if (pv?.chip.id === c.id) hidePreview(); // 悬停的 chip 被撤销没了，浮层一并收
        removeChip(c.id);
      }
    }
  }

  // ── chip 交互（事件委托：insertHTML 插入 / 撤销重做重建的节点都没法提前绑监听）──

  function onEditorClick(e: MouseEvent) {
    const x = (e.target as HTMLElement).closest?.('.c-chip-x');
    if (x) {
      const chipEl = x.closest('.c-chip') as HTMLElement | null;
      const fid = chipEl?.dataset.fid;
      if (fid) {
        e.stopPropagation();
        removeChipEl(fid);
        return;
      }
    }
    const chipEl = (e.target as HTMLElement).closest?.('.c-chip') as HTMLElement | null;
    if (chipEl && editor?.contains(chipEl)) {
      // 拖选（有选区）就放行；点一下 chip 则把光标放到它后面 ——
      // WKWebView 会把 contenteditable=false 里的文字当可编辑，光标钻进去就能改（2026-10-26 用户）。
      const sel = window.getSelection();
      if (sel && sel.rangeCount && !sel.getRangeAt(0).collapsed) return;
      e.preventDefault();
      caretAfterChip(chipEl);
      return;
    }
    scanAt();
    scanSlash();
  }

  /** 当前光标/选区是不是落在某枚 chip 里（WKWebView 偶尔仍会钻进去）。 */
  function chipAtSelection(): HTMLElement | null {
    const sel = window.getSelection();
    if (!sel || !sel.rangeCount) return null;
    const n = sel.getRangeAt(0).startContainer;
    const base = n.nodeType === 1 ? (n as HTMLElement) : n.parentElement;
    const el = base?.closest?.('.c-chip') as HTMLElement | null;
    return el && editor?.contains(el) ? el : null;
  }

  /** 光标挪到 chip 后面那个垫位 nbsp 的末尾。 */
  function caretAfterChip(chipEl: HTMLElement) {
    const inp = editor;
    if (!inp) return;
    inp.focus();
    const sel = window.getSelection();
    if (!sel) return;
    let next = chipEl.nextSibling;
    if (!next || next.nodeType !== 3) {
      next = document.createTextNode('\u00a0');
      chipEl.after(next);
    }
    const r = document.createRange();
    r.setStart(next, (next.nodeValue ?? '').length);
    r.collapse(true);
    sel.removeAllRanges();
    sel.addRange(r);
  }

  function onEditorMouseOver(e: MouseEvent) {
    const el = (e.target as HTMLElement).closest?.('.c-chip') as HTMLElement | null;
    if (!el || !editor?.contains(el)) return;
    // chip 内部子元素之间挪动也会触发 —— 不算新 hover
    if ((e.relatedTarget as HTMLElement | null)?.closest?.('.c-chip') === el) return;
    const c = chips.items.find((x) => x.id === el.dataset.fid);
    if (c) showPreview(c, el);
  }

  function onEditorMouseOut(e: MouseEvent) {
    const el = (e.target as HTMLElement).closest?.('.c-chip') as HTMLElement | null;
    if (!el) return;
    // 挪到 chip 内部另一个子元素不算离开
    if ((e.relatedTarget as HTMLElement | null)?.closest?.('.c-chip') === el) return;
    hidePreview();
  }

  // ── 工具函数 ──
  function escapeHtml(s: string): string {
    return s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');
  }

  // 别处（发送失败回填草稿 / 撤回那句提问 / 切会话清空）会写 chat.draft —— 监听外部写入，回灌到 DOM。
  // ⚠️ 只在外部写入时回灌（自己 syncDraft 写进去的不算）—— 用标记位区分。
  let lastInternalDraft = '';

  /** 外部回填的那一句铺进输入框：文字按位置留着，`[文件 1]` 这类占位符还原成**真胶囊**。
   *
   * · `\n` 换成 `<br>`：contenteditable 里文本节点的裸换行只显示成一个空格
   *   （`extractText` 认 BR ⇒ 草稿值不会变坏）；
   * · 整段一步 `execCommand('insertHTML')` ⇒ Cmd+Z 一次撤掉回填的整句，和拖进来的
   *   chip 同一套撤销口径（拆开一枚一枚插就会进好几个撤销单元，撤一次只掉半句）。
   */
  function insertDraftParts(text: string, runChips: RunChip[]) {
    const inp = editor;
    if (!inp) return;
    const parts = splitByPlaceholders(text, runChips.map(chipFromRun));
    let html = '';
    for (let i = 0; i < parts.length; i++) {
      const p = parts[i];
      // addChip：登记进 `chips.items` —— DOM 里那枚胶囊靠 data-fid 反查它（预览 / 数占位符）
      if (p.chip) {
        html += chipHtml(addChip(p.chip));
        continue;
      }
      let t = p.text ?? '';
      // 胶囊 markup 自带后面那颗垫位空格 ⇒ 紧跟其后的那一个空格别再补一遍，
      // 否则「撤一次、发一次」句子就多出一个空格，回填就不是「一字不改」了。
      if (parts[i - 1]?.chip && /^(?:[ ]|\u00a0)/.test(t)) t = t.slice(1);
      html += escapeHtml(t).replace(/\n/g, '<br>');
    }
    if (!html) return;
    // 挪到末尾再插：回填永远接在现有内容后面，不吃用户已经打的那截。
    inp.focus();
    const r = document.createRange();
    r.selectNodeContents(inp);
    r.collapse(false);
    const sel = window.getSelection();
    sel?.removeAllRanges();
    sel?.addRange(r);
    // 浏览器不让插（理论到不了这儿）⇒ 照样铺进去，只是少了一步撤销，字和胶囊一个不丢。
    if (!document.execCommand('insertHTML', false, html)) {
      inp.insertAdjacentHTML('beforeend', html);
    }
    syncDraft();
    growEditor();
  }

  $effect(() => {
    const v = chat.draft;
    if (sending) return;
    if (v !== lastInternalDraft && editor) {
      // 这次外部写入捎带的 chip 载荷（只有撤回回填才有；纯文本回填是空的）。
      // ⚠️ 只认盖着我这条会话章的那些 ⇒ 读完一次性清掉，不留给下一条会话（同 `attachQueue`）。
      const pend = chat.draftChips;
      const owned = pend.items.length && pend.target === (chat.selectedId ?? '') ? pend.items : [];
      if (pend.items.length) chat.draftChips = { target: '', items: [] };
      if (!v && lastInternalDraft) {
        // 外部清空（newThread / 发送成功后 chat.svelte.ts 的清零）：清 DOM + chips
        editor.innerHTML = '';
        clearChips();
        hidePreview(); // chip 全没了，浮层（若有）一并收
        manualH = null; // 发送出去了 ⇒ 手动拖的高度也归位，下一条回到纯自动
        growEditor();
      } else if (v) {
        // 外部写入：把新追加的那段加到 contenteditable 末尾。
        const append = lastInternalDraft && v.startsWith(lastInternalDraft)
          ? v.slice(lastInternalDraft.length)
          : v; // 全文替换
        if (append) insertDraftParts(append, owned);
      }
    }
    // ⚠️ 记账读 store，不读上面那个 `v`：`insertDraftParts` 里的 `syncDraft` 可能已经把
    //    草稿改成 DOM 的真值（胶囊后面垫的那颗空格），拿旧 `v` 记账下一拍就会被当成
    //    「又有外部写入」，把同一句再铺一遍。
    lastInternalDraft = chat.draft;
  });

  // 右栏「添加到对话」走 attachQueue（不动 chat.draft）。
  // 队列非空 ⇒ 逐个 insertChipEl（走和拖进来、`@` 选中同一条路，DOM 里才会有真 chip）。
  // ⚠️ 只吃**盖着我这条会话章**的那些：队列是模块级的，别的会话（比如本机 CLI 会话，
  //    那里没有 Composer）攒下的内容不许飘到这里来（2026-10-26 用户报 chip 跑进空对话）。
  $effect(() => {
    if (!editor) return;
    const key = chat.selectedId ?? '';
    // 读一遍 items 让 effect 跟踪队列变化
    const pending = attachQueue.items.filter((c) => c.target === key);
    if (!pending.length) return;
    for (const c of pending) {
      adoptChip(c); // 登记进 chips.items —— DOM 里的 chip 靠它反查（extractText / 预览）
      insertChipEl(c);
      dequeueAttach(c.id);
    }
    editor.focus();
  });

  // 「有输入框」这件事本身要登记出去：chips 那边据此决定「添加到对话」走 chip 还是走
  // 终端（本机 CLI 会话中栏是 PTY，没有 Composer）—— 不登记的话它会以为没人接，
  // 把 chip 攒着等下一个 Composer 出现。
  $effect(() => {
    attachSink.composer += 1;
    return () => {
      attachSink.composer -= 1;
    };
  });
</script>

{#if !hidden}
<div class="composer">
  {#if hint}
    <div class="c-hint">{hint}</div>
  {/if}

  <div
    class="c-box"
    class:dragging={draggingOver}
    bind:this={box}
    ondragover={onDragOver}
    ondragleave={onDragLeave}
    ondrop={onDrop}
    role="presentation"
  >
    <!-- 顶边拖拽手柄：拉高输入框（只顶起、不遮挡——`.c-box` 变高把上面的对话区顶矮）。
         放在框体**内部最顶上**，免得被当成窗口拖拽区（WKWebView 的 HANDLE 白名单）。
         空对话（hero，showDir=true）不渲染：那时候输入框还没内容，拉了也没意义，
         而且 hero 是居中大框，多一条把手反而抢戏（2026-10-28 用户）。 -->
    {#if !showDir}
      <div
        class="c-grip"
        class:drag={dragging}
        onpointerdown={onGripDown}
        role="separator"
        aria-orientation="horizontal"
        title="拖拽调整输入框高度"
      ></div>
    {/if}
    <!-- svelte-ignore a11y_no_static_element_interactions -->
    <!-- ⚠️ `&& !sending` 不能省（2026-10-29 用户报「发送瞬间 placeholder 和文字叠在一起」）：
         `sendMessage` **一开始**就把 `chat.draft` 清空（失败时还要还回来），而 DOM 里的字
         要等 `onSend` 返回后 `clearEditor()` 才清 —— 中间那几百毫秒里 `!chat.draft` 已经成立、
         占位提示（`::before`，绝对定位）就盖在还没走的文字上了。
         `sending` 正好覆盖这段窗口，它一落回 false，DOM 也已经清干净了。 -->
    <div
      class="c-input"
      class:empty={!chat.draft && !sending}
      bind:this={editor}
      contenteditable={activeConnection.name ? 'true' : 'false'}
      autocapitalize="off"
      spellcheck="false"
      data-ph={!activeConnection.name
        ? '先添加员工'
        : chat.runningRunId
          ? '回车插话纠正 · 当前步骤完成后生效'
          : '说点什么… / 技能 · @ 上下文'}
      onkeydown={onKeydown}
      onbeforeinput={onBeforeInput}
      oninput={onInput}
      onclick={onEditorClick}
      onmouseover={onEditorMouseOver}
      onmouseout={onEditorMouseOut}
      onpaste={onPaste}
      role="textbox"
      aria-multiline="true"
      tabindex="0"
    ></div>

    {#if atOpen && atItems.length}
      <div class="at-panel" bind:this={atPanelEl}>
        {#each atGroups as g (g.title)}
          <div class="at-group">{g.title}</div>
          {#each g.rows as r (r.it.group + ':' + r.it.id)}
            {@const it = r.it}
            <!-- mousedown 而不是 click：click 之前输入框先 blur，面板就收了 -->
            <button
              class="at-row"
              class:on={r.i === atSel}
              onmousedown={(e) => {
                e.preventDefault();
                pickAt(r.i);
              }}
              onmouseenter={() => (atSel = r.i)}
              type="button"
            >
              <Icon
                name={it.kind === 'task' ? 'check' : it.kind === 'project' ? 'grid' : it.kind === 'wiki' ? 'file' : it.kind === 'dir' ? 'folder' : 'code'}
                size={12}
              />
              <span class="at-label">{it.label}</span>
              <span class="at-meta">{it.meta}</span>
            </button>
          {/each}
        {/each}
      </div>
    {/if}

    {#if slOpen && slItems.length}
      <div class="at-panel" bind:this={slPanelEl}>
        {#each slGroups as g (g.title)}
          <div class="at-group">{g.title}</div>
          {#each g.rows as r (r.s.tier + ':' + r.s.name)}
            <!-- mousedown 而不是 click：click 之前输入框先 blur，面板就收了 -->
            <button
              class="at-row"
              class:on={r.i === slSel}
              onmousedown={(e) => {
                e.preventDefault();
                pickSlash(r.i);
              }}
              onmouseenter={() => (slSel = r.i)}
              type="button"
            >
              <Icon name="wrench" size={12} />
              <span class="at-label">{r.s.name}</span>
              <span class="at-desc" title={r.s.description}>{r.s.description}</span>
            </button>
          {/each}
        {/each}
      </div>
    {/if}

    <div class="c-actions" class:cramped={ctxCramped} class:tight={ctxTight} bind:this={actionsEl}>
      <!-- 「＋」选文件（跟旧版 `.wb-attach` 同一个小方钮）。
           所有会话都收：内置助手叠图 + 路径，外部 ACP agent 以**路径**进 prompt。 -->
      <button
        class="c-attach"
        onclick={pickFiles}
        title={isBuiltin ? '加文件，也可拖入或粘贴' : '加文件（外部 agent 拿到路径）'}
        aria-label="加文件"
        disabled={!activeConnection.name}
      >
        <Icon name="plus" size={14} />
      </button>
      <!-- 真文件选择器：只为拿 File 对象， visually hidden -->
      <input
        class="c-file-in"
        bind:this={fileIn}
        type="file"
        multiple
        tabindex="-1"
        aria-hidden="true"
        onchange={(e) => {
          const el = e.currentTarget as HTMLInputElement;
          void insertFiles(Array.from(el.files ?? []));
          el.value = ''; // 同一个文件再选一次也要能触发 change
        }}
      />
      <!-- 权限档（本地 + 云端合成一枚，2026-11-23 用户拍板合并）：内置助手用
           PermissionChip；外部 ACP agent 用 AcpPermChip（从 agent 报的 configOptions
           里认权限档，切走 set_config_option）。 -->
      {#if isBuiltin}
        <PermissionChip />
      {:else}
        <AcpPermChip />
        <!-- 会话模式档放权限控件右侧（无搜索框、中文），与权限档分开摆。 -->
        <AcpModeChip />
      {/if}
      <span class="c-spacer"></span>
      {#if isBuiltin}
        <!-- 上下文进度放模型选择左边（用户 2026-10-20），发送/停止是圆形品牌 icon。
             包一层 ctx-slot 供窄栏实测宽度：放不下时整块让出（2026-11-22）。
             `model-slot` 是第二档：上下文让完还不够，模型名也让出去（它是状态，
             不是操作）—— 绝不能让发送按钮被挤出框外。 -->
        <span class="ctx-slot" bind:this={ctxSlotEl}><ContextBar /></span>
        <span class="model-slot" bind:this={modelSlotEl}><ModelChip /></span>
      {:else}
        <!-- 外部 ACP agent（opencode 等）：模型由 agent 自己管，走 ACP 协议切。 -->
        <span class="model-slot" bind:this={modelSlotEl}><AcpModelChip /></span>
      {/if}
      {#if chat.runningRunId}
        <!-- 运行中：一圈转动的弧 + 中心方块。别换回静止的 stop icon ——
             静止图形读起来像「已暂停」，跟真实状态（正在跑）反了。 -->
        <button class="c-send stop" onclick={stopCurrent} title="停止" aria-label="停止">
          <svg class="c-ring" viewBox="0 0 26 26" width="26" height="26" fill="none" aria-hidden="true">
            <circle cx="13" cy="13" r="10.5" stroke="rgba(255,255,255,0.16)" stroke-width="1" />
            <circle
              cx="13"
              cy="13"
              r="10.5"
              stroke="#fff"
              stroke-width="1.5"
              stroke-linecap="round"
              stroke-dasharray="49.5 16.5"
              transform="rotate(-90 13 13)"
            />
          </svg>
          <span class="c-sq" aria-hidden="true"></span>
        </button>
      {:else}
        <button
          class="c-send"
          onclick={submit}
          disabled={!chat.draft.trim() || !activeConnection.name}
          title="发送 · Enter"
          aria-label="发送"
        >
          <Icon name="send" size={13} />
        </button>
      {/if}
    </div>

    {#if showDir}
      <!-- 附件行（2026-10-22 用户，参考 Trae 的「本地 / projecty」那一行）：
           客户端 + 新会话目录贴在输入框**下边缘**，一条撑满框宽的淡底带，读起来是
           「挂上下文的那一行」，不是飘在输入区里的小 chip。
           空会话锁定「下一条」的选择，首条消息发出后 hero 消失，两者自然不能再改。 -->
      <div class="c-dirrow">
        <ClientPicker />
        <DirPicker />
      </div>
    {:else if meta}
      <!-- 有会话：同一条底带换成「切 agent + 切当前会话目录」，控件由 ChatPanel 传入。 -->
      <div class="c-dirrow">{@render meta()}</div>
    {/if}
  </div>
</div>
{/if}

<!-- chip 悬停预览：内容在 `ChipPreview.svelte`（对话气泡共用同一份）。
     这里只给「哪一枚 + 放哪儿」，内容（图片 / 正文 / 选中的片段 / PDF 不内嵌）由组件自己处理。 -->
{#if pv}
  <ChipPreview x={pv.x} y={pv.y} {workdir} chip={pv.chip} below={pv.below} />
{/if}

<style>
  .composer {
    flex: 0 0 auto;
    align-self: stretch;
    /* 2026-10-22 用户：「输入框的内 padding 还是太大」（第三次收紧）——
       左右 16→10→8→4、下 14→8→6→4。 */
    padding: 2px 4px 4px;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  /* 行内 chip：contenteditable=false 的「词」，直接在文本流里 */
  :global(.c-chip) {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    max-width: 100%;
    margin: 0 1px;
    padding: 0 4px 0 6px;
    height: 20px;
    border: 1px solid var(--color-border-weak);
    border-radius: 999px;
    background: var(--color-surface-sunken);
    color: var(--color-text-secondary);
    font-size: 11px;
    line-height: 1;
    cursor: default;
    vertical-align: baseline;
    user-select: none;
    transition: border-color var(--transition-fast), color var(--transition-fast);
  }
  :global(.c-chip:hover) {
    border-color: var(--color-primary);
    color: var(--color-text);
  }
  /* ── chip 类别淡底色（2026-10-22 用户：「不同格式的 chip 需要有区分」）──
     用 `color-mix` 把类别色按 14% 兑进表面色 —— 亮暗两套 token 都自动适配，
     不用各写一份。底色淡到只是「扫一眼知道是哪类」，hover 还是回到主色描边。 */
  :global(.c-chip.t-image) {
    background: color-mix(in srgb, var(--color-primary) 16%, var(--color-surface-sunken));
  }
  :global(.c-chip.t-pdf) {
    background: color-mix(in srgb, var(--color-danger) 13%, var(--color-surface-sunken));
  }
  :global(.c-chip.t-word) {
    background: color-mix(in srgb, #3b82f6 14%, var(--color-surface-sunken));
  }
  :global(.c-chip.t-sheet) {
    background: color-mix(in srgb, #22c55e 15%, var(--color-surface-sunken));
  }
  :global(.c-chip.t-slides) {
    background: color-mix(in srgb, #f97316 15%, var(--color-surface-sunken));
  }
  :global(.c-chip.t-zip) {
    background: color-mix(in srgb, #a855f7 14%, var(--color-surface-sunken));
  }
  :global(.c-chip.t-text) {
    background: color-mix(in srgb, var(--color-text-muted) 12%, var(--color-surface-sunken));
  }
  :global(.c-chip.t-code) {
    background: color-mix(in srgb, #0ea5e9 13%, var(--color-surface-sunken));
  }
  :global(.c-chip.t-task) {
    background: color-mix(in srgb, var(--color-primary) 12%, var(--color-surface-sunken));
  }
  /* 选中的页面元素：跟拾取框同一种信号琥珀 */
  :global(.c-chip.t-el) {
    background: color-mix(in srgb, var(--color-primary) 18%, var(--color-surface-sunken));
    border-color: color-mix(in srgb, var(--color-primary) 38%, var(--color-border-weak));
  }
  /* 控制台报错：危险色淡底 —— 跟「元素」的琥珀区分开，扫一眼就知道这是错误 */
  :global(.c-chip.t-console) {
    background: color-mix(in srgb, var(--color-danger) 13%, var(--color-surface-sunken));
    border-color: color-mix(in srgb, var(--color-danger) 34%, var(--color-border-weak));
  }
  /* 终端选中输出：青绿色淡底（跟代码文件的 sky 蓝拉开一点，但同样是「机器输出」那一挂） */
  :global(.c-chip.t-term) {
    background: color-mix(in srgb, #14b8a6 14%, var(--color-surface-sunken));
    border-color: color-mix(in srgb, #14b8a6 32%, var(--color-border-weak));
  }
  /* 对话记录里选中的原话：石墨灰淡底 —— 引用不是状态，别跟终端青绿 / 技能紫抢色 */
  :global(.c-chip.t-quote) {
    background: color-mix(in srgb, #64748b 15%, var(--color-surface-sunken));
    border-color: color-mix(in srgb, #64748b 34%, var(--color-border-weak));
  }
  /* 技能 chip：紫色淡底（任务琥珀 / 终端青绿之外第三个语义色） */
  :global(.c-chip.t-skill) {
    background: color-mix(in srgb, #8b5cf6 14%, var(--color-surface-sunken));
    border-color: color-mix(in srgb, #8b5cf6 32%, var(--color-border-weak));
  }
  /* ⚠️ WebKit 会把 contenteditable=false 里的文字仍当可编辑处理（光标能钻进 chip 文字里改，
     2026-10-26 用户报告）。根节点 + 子节点都钉成只读修饰，才真正拦住编辑引擎。 */
  :global(.c-chip),
  :global(.c-chip *) {
    -webkit-user-modify: read-only;
  }
  :global(.c-chip-ic) {
    flex: 0 0 auto;
    display: inline-flex;
    align-items: center;
  }
  :global(.c-chip-label) {
    max-width: 170px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  :global(.c-chip-x) {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 14px;
    height: 14px;
    border: none;
    border-radius: 50%;
    background: transparent;
    color: var(--color-text-muted);
    font-size: 9px;
    cursor: pointer;
    padding: 0;
    line-height: 1;
  }
  :global(.c-chip-x:hover) {
    background: var(--color-press);
    color: var(--color-danger);
  }

  .c-box {
    position: relative;
    display: flex;
    flex-direction: column;
    gap: 3px;
    /* 上 8px：拖拽手柄骑跨在上边框上，下沿会盖住内容区顶部 6px（`translateY(-50%)`），
       留 8px 让文字从手柄下面开始。左右 5 / 下 4 不动（`.c-dirrow` 的负 margin 按它们算的）。 */
    padding: 8px 5px 4px;
    background: var(--color-surface);
    border: 1px solid var(--color-border);
    border-radius: var(--radius-lg);
    transition: border-color var(--transition-fast);
  }
  .c-box:focus-within {
    border-color: var(--color-primary);
  }
  .c-box.dragging {
    border-color: var(--color-primary);
    border-style: dashed;
  }
  /* 附件行：目录选择贴在输入框下边缘（2026-10-22 用户，参考 Trae）——
     撑满框宽的淡底带。左右 `-5px` 吃到 `.c-box` 的内边缘（抵消它的 4/5 内边距），
     下 `-4px` 吃到框底，让它读起来是输入框的下半截，而不是框里飘着的小 chip。
     ⚠️ 下拉菜单是 `position: fixed`，`.c-box` 没有 overflow:hidden，不会被这条带子裁掉。
     2026-11-23 试过把这两枚并进 `.c-actions` 同一行，用户否掉（「一行压力太大」）——
     回到这条带子，只把两处权限合成一枚控件。 */
  .c-dirrow {
    display: flex;
    align-items: center;
    gap: 10px;
    margin: 0 -5px -4px;
    padding: 4px 9px 5px;
    background: var(--color-surface-sunken);
    /* 下圆角 = 框圆角(8px) − 边框 1px：让灰色角部贴合 `.c-box` 边框的内缘弧，
       不然小圆角的直角会超出弧线盖住底部两个角的边框（2026-10-22 用户：角上像被撑断）。 */
    border-radius: 0 0 7px 7px;
  }
  /* chip 在带子里归零自己的 margin-top：间距由 `.c-dirrow` 的 padding 统一管。
     有会话那条带里的 AgentSwitch 跟目录 chip 高度不同，统一顶部对齐（两个 picker
     自带 align-self:flex-start，as-trig 没有，不补会差 1~2px）。 */
  .c-dirrow :global(.dp-chip),
  .c-dirrow :global(.cp-chip) {
    margin-top: 0;
  }
  .c-dirrow :global(.as-trig) {
    align-self: flex-start;
  }

  .c-input {
    border: none;
    background: transparent;
    resize: none;
    padding: 0;
    /* 输入框和回答正文同一档：写和读不该用两套字号（2026-11-26 阅读节奏治理）。 */
    font-size: var(--type-chat-body);
    line-height: 1.65;
    color: var(--color-text);
    font-family: var(--font-ui);
    overflow-y: auto;
    /* 输入框永不横向滚（2026-12-06 用户截图：粘贴一段长文后底部冒出横滚条）。
       ⚠️ 只写 overflow-y:auto 时，按 CSS 规范 overflow-x 的 visible 会被计算成 auto ——
       粘贴进来的富文本只要带一行 white-space:nowrap，就能把输入框撑宽、滚出横条。
       这里显式关掉横轴，下面那条规则再把粘贴样式改回可断行，内容不会因此被裁掉。 */
    overflow-x: hidden;
    overflow-wrap: anywhere;
    /* 默认两行 —— 一行（1.55em）太矮，用户 2026-10-23：「输入框高度好小，需要调高」。
       注意 `growEditor` 空内容时会把 style.height 压回一行高，靠这里的 min-height 兜住两行。 */
    min-height: 3.1em;
    max-height: 168px;
    outline: none;
    -webkit-appearance: none;
    box-shadow: none;
    word-break: break-word;
  }
  /* 从网页 / 文档复制过来的富文本带着 white-space:nowrap / pre 内联样式，
     父级的 overflow-wrap 管不住子级。统一改回可断行；chip 自己那枚 nowrap 省略号
     要留着，所以排除掉 chip 和它的内部节点。 */
  .c-input :global(*:not(.c-chip):not(.c-chip-label):not(.c-chip-x):not(.c-chip-ic)) {
    white-space: pre-wrap !important;
    overflow-wrap: anywhere !important;
  }

  /* ── 顶边拖拽手柄（2026-10-28 v5，定稿）──
     用户：「贯穿没问题，但不要在手柄上看到穿过的那个线」。
     所以手柄是一个**不透明的套管**，把上边框中间那一段整个盖住：
     边框在套管两侧延伸、到它边缘为止，视觉上就是「穿过手柄」——
     不再在胶囊内部补线（v4 那条 58×1 的 `::before` 已删）。
     定位：绝对定位钉在框体上沿 + `translateY(-50%)`，胶囊中心正落在边框线上（骑跨式）。
     ⚠️ 绝对定位后不占 flex 流 ⇒ 输入框顶部少掉原来那 14px 空白，更紧凑。 */
  .c-grip {
    position: absolute;
    left: 0;
    right: 0;
    top: 0;
    height: 14px;
    transform: translateY(-50%);
    cursor: ns-resize;
    touch-action: none;
    user-select: none;
  }
  /* 套管本体：底色比框体亮一档（读起来是「凸起」而不是一块补丁），描边深一档（常态就看得见）。
     ⚠️ 必须**不透明** —— 半透明会让底下那条边框透出来，又变成「手柄上有一条线」。 */
  .c-grip::after {
    content: '';
    position: absolute;
    left: 50%;
    top: 50%;
    width: 60px;
    height: 8px;
    transform: translate(-50%, -50%);
    border-radius: 999px;
    background: var(--color-surface-raised);
    border: 1px solid var(--color-border-strong);
    box-sizing: border-box;
    transition: background var(--transition-fast), border-color var(--transition-fast);
    pointer-events: none;
  }
  .c-grip:hover::after {
    border-color: var(--color-text-muted);
  }
  /* 拖拽**过程中**才染琥珀（给反馈）；松手立刻回常态 —— 不按 `manualH` 常亮
     （用户 2026-10-28：「拖拽结束需要恢复初始状态」）。 */
  .c-grip.drag::after {
    background: var(--color-primary);
    border-color: var(--color-primary);
  }
  .c-grip.drag:hover::after {
    background: var(--color-primary-strong);
    border-color: var(--color-primary-strong);
  }
  /* 占位提示：`:empty` 兜不住 contenteditable 遗留的 `<br>`，用 `.empty` class */
  .c-input.empty::before {
    content: attr(data-ph);
    color: var(--color-text-muted);
    pointer-events: none;
    position: absolute;
  }

  .at-panel {
    position: absolute;
    bottom: 100%;
    left: 0;
    right: 0;
    margin-bottom: 4px;
    background: var(--color-surface-raised);
    border-radius: var(--radius-md);
    /* 描边交给 shadow（`--shadow-popover` 自带 0 0 0 1px）—— 再加 border 就是 2px 厚 */
    box-shadow: var(--shadow-popover);
    /* 弹出层高度吃「窗口高度」这一票：矮窗口里固定 240px 会顶进标题栏
       （2026-10-26 hero 短窗口实测）。 */
    max-height: min(240px, 40vh);
    overflow-y: auto;
    z-index: 20;
  }
  .at-group {
    padding: 6px 10px 3px;
    font-size: 11px;
    color: var(--color-text-muted);
    user-select: none;
  }
  .at-row {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 100%;
    padding: 6px 10px;
    border: none;
    background: transparent;
    color: var(--color-text-secondary);
    font-size: 12px;
    cursor: pointer;
    text-align: left;
  }
  .at-row.on,
  .at-row:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .at-label {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .at-meta {
    flex: 0 0 auto;
    font-size: 10.5px;
    color: var(--color-text-muted);
    font-family: var(--font-mono);
  }
  /* `/` 面板右侧的技能描述：比 meta 宽，单行省略号截断 */
  .at-desc {
    flex: 0 1 auto;
    min-width: 0;
    max-width: 58%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 11px;
    color: var(--color-text-muted);
  }

  .c-actions {
    display: flex;
    align-items: center;
    gap: 4px;
    min-width: 0;
    /* ⚠️ 这里**绝不能加 overflow:hidden**（2026-11-23 用户报「上下文浮层被遮挡」）：
       ContextBar 的浮层 `.ctx-pop-pin` 是 `position:absolute`、相对工具条里的 `.ctx`
       定位，向上弹出。整行裁切会把它切掉（其它 chip 的下拉是 fixed 才没中招）。
       窄栏防溢出靠 `fitToolbar` 的 cramped 实测：放不下就压缩 gap、隐藏 ContextBar，
       `min-width:0` + 固定宽胶囊已够，不需要 overflow 兜底。 */
    /* 编辑区与工具条之间一条**虚线**：两者都是扁平透明底，之前只靠 3px 间距分开，
       读起来像挤在同一层（2026-10-24 用户）。虚线比实线轻，不抢输入内容的注意力。 */
    padding-top: 4px;
    border-top: 1px dashed var(--color-border-weak);
  }
  /* 窄栏两档：间距收紧往中间挤，先让上下文条、再让模型名。
     ⚠️ 这两档是**兜底**，不是常态（2026-11-23）：底栏常态就是「加文件 + 权限 + 上下文 +
     模型 + 发送」，正常宽度放得下。让的全是「状态」，加文件 / 权限 / 发送一个都不让。 */
  .c-actions.cramped {
    gap: 2px;
  }
  .ctx-slot {
    display: inline-flex;
    min-width: 0;
  }
  .c-actions.cramped .ctx-slot {
    display: none;
  }
  .model-slot {
    display: inline-flex;
    min-width: 0;
  }
  /* 第二档：上下文条让完之后还不够，模型名也让出去。 */
  .c-actions.tight .model-slot {
    display: none;
  }
  /* 「＋」加文件：**圆形**，跟工具条上那些 22px 高的 pill（`PermissionChip` / `ModelChip`）同一个家族。
     ⚠️ 原来是 24×24 + `radius-sm`（圆角方）—— 单独看没事，跟右边的 pill 排一行就显得「方一块」。
     尺寸也收到 22 跟 pill 齐高：只改圆角不改高度，圆会比 pill 大一圈。 */
  .c-attach {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 22px;
    height: 22px;
    border: none;
    border-radius: 50%;
    background: transparent;
    color: var(--color-text-muted);
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .c-attach:hover:not(:disabled) {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .c-attach:disabled {
    opacity: 0.4;
    cursor: default;
  }
  .c-file-in {
    position: absolute;
    width: 0;
    height: 0;
    opacity: 0;
    pointer-events: none;
  }
  .c-spacer {
    flex: 1;
  }
  /* 发送/停止：圆形品牌按钮（用户 2026-10-20：「用具有品牌特色的 icon，圆形的」）。
     琥珀底 `--color-primary` + `--color-on-primary` 图标；停止同形换红色底。 */
  .c-send {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 26px;
    height: 26px;
    border: none;
    border-radius: 50%;
    background: var(--color-primary);
    color: var(--color-on-primary);
    cursor: pointer;
    transition: background var(--transition-fast), transform var(--transition-fast), opacity var(--transition-fast);
  }
  .c-send:hover:not(:disabled) {
    background: var(--color-primary-strong);
    transform: scale(1.06);
  }
  .c-send:disabled {
    opacity: 0.4;
    cursor: default;
  }
  /* ── 运行中（点发送之后）──
     红底 + 一圈**在转的弧**（「还在跑」）+ 中间一个方块（点它停）。
     ⚠️ 原来只放一枚静止的方块 icon：静止图形读起来像「已暂停」，跟真实状态（正在跑）反了，
     而且跟「发送」那枚箭头一样都是不动的 —— 用户 2026-10-25：「暂停 icon 太 low，要带进行中动画」。
     2026-10-26 重画：原来那道弧是 `border` 拼的（inset 1.5px + 2px 全圈 28% 白 + top 全白 + right 半白），
     26px 上等于「一圈很粗的浅白环 + 一小块亮弧」，跟中间 6.5px 的方块抢焦点，方块还被挤得像没居中。
     现在收成 **一层 SVG**：1px 淡轨道（16% 白）+ 2px 圆头、只有 90° 的白弧；方块放大到 9px
     并绝对定位到正中心 —— 三层降成两层，转的仍然是那圈弧。
     ⚠️ 仍然**不用** conic-gradient + mask：WKWebView 万一不认 mask 会整块糊成白饼；SVG 最坏只是不转。 */
  .c-send.stop {
    position: relative;
    background: var(--color-danger);
    color: #fff;
  }
  .c-ring {
    position: absolute;
    inset: 0;
    animation: c-spin 1s linear infinite;
  }
  .c-sq {
    position: absolute;
    left: 50%;
    top: 50%;
    width: 9px;
    height: 9px;
    border-radius: 2.5px;
    background: currentColor;
    transform: translate(-50%, -50%);
    transition: transform var(--transition-fast);
  }
  .c-send.stop:hover {
    background: var(--color-danger);
    filter: brightness(1.1);
  }
  /* 悬停：方块放大一点（「按下去能停」），弧转快一点 */
  .c-send.stop:hover .c-sq {
    transform: translate(-50%, -50%) scale(1.12);
  }
  .c-send.stop:hover .c-ring {
    animation-duration: 0.6s;
  }
  @keyframes c-spin {
    to {
      transform: rotate(360deg);
    }
  }
  /* 系统开了「减少动态效果」：别转，留一段静态弧 —— 状态照样看得出来 */
  @media (prefers-reduced-motion: reduce) {
    .c-ring {
      animation: none;
    }
  }

  .c-hint {
    padding: 4px 8px;
    font-size: 11px;
    color: var(--color-text-muted);
    background: var(--color-surface-sunken);
    border-radius: var(--radius-sm);
  }

</style>
