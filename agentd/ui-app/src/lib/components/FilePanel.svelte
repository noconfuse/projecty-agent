<script lang="ts">
  // 右栏「工作区」(原「文件」):左内容（可编辑/可预览）+ 右可收起目录栏，布局照「代码变更」。
  //
  // 与旧「导航式（树 → 预览，顶部返回）」的区别：
  //   - 树**一直在右侧**（可收起、可拖宽，跟 DiffPanel 同一个抽屉口径）；
  //   - 左区是**编辑器**（CodeMirror，走 `/vendor/codemirror.js`），不是只读 `<pre>`；
  //   - 目录树**右键菜单**（新建/重命名/删除/在 Finder 中显示/复制路径/添加到对话/新标签页）。
  //
  // 后端接口（`ui.rs`）：
  //   GET  /api/fs/tree|read|raw         → 列目录 / 预览 / 原始字节
//   GET  /api/fs/search                → 侧栏搜索：文件名 + 内容（现扫，不建索引）
  //   POST /api/fs/write                 → 编辑器保存（带 expect_mtime 冲突检测）
  //   POST /api/fs/create|mkdir|rename|delete|reveal → 右键菜单那几个动作
  import { onMount, onDestroy, tick } from 'svelte';
  import { activeConnection, cfg } from '$lib/stores/app.svelte';
  import { activeWorkdir } from '$lib/stores/chat.svelte';
  import { api, fsRawUrl, runMediaUrl, type FsEntry, type FsFileHits, type PreviewData } from '$lib/api/client';
  import { startDrag, endDrag } from '$lib/chips.svelte';
  import { requestAttach } from '$lib/chips.svelte';
  import { placeSelTool } from '$lib/sel-tool';
  import SelToolbar from '$lib/components/SelToolbar.svelte';
  import { askInput, askConfirm } from '$lib/dialog.svelte';
  import { toast } from '$lib/toast.svelte';
  import { pushError } from '$lib/stores/errors.svelte';
  import { pathName, relFromWorkdir } from '$lib/fsPath';
  import Icon from '$lib/components/Icon.svelte';
  import Empty from '$lib/components/Empty.svelte';
  import Loading from '$lib/components/Loading.svelte';
  import ImagePeek from '$lib/components/ImagePeek.svelte';
  import CodeEditor from '$lib/components/CodeEditor.svelte';
  import Chart from '$lib/components/Chart.svelte';
  import { splitCharts } from '$lib/chart';
  import { playReveal } from '$lib/reveal';

  // `initialFile`：从对话流「文件名可点击」开进来的 —— tab 的 payload 是文件**相对路径**，
  // 建面板时直接打开它（空 = 常规空态，等用户在目录里点）。
  // 兜底：老 tab / 误传进来绝对路径或目录时，剥掉 workdir 前缀；剥不干净就不开（2026-10-21 400 报错）。
  let { active = false, initialFile = '' }: { active?: boolean; initialFile?: string } = $props();

  // `media` payload：这一步工具读到 / 拍下的图（2026-11-14）。截图常在会话调试目录，
  // 越出工作目录 ⇒ `/api/fs/*` 拒，但 `/api/runs/media` 认得它。落进**同一个**工作区面板，
  // 不给图片另造一种预览：对话流里点地址、点「图片」签都只开这一栏。
  // payload 是 JSON，只带连接 / 执行 / 调用三元组和显示名，**不带路径** ⇒
  // 界面没法自己挑一个文件去读，服务端只认 `Status::tool_image()` 记过的那一步。
  interface MediaRef {
    conn: string;
    run: string;
    call: string;
    label: string;
  }
  function parseMedia(raw: string): MediaRef | null {
    if (!raw.trimStart().startsWith('{')) return null;
    try {
      const m = (JSON.parse(raw) as { media?: unknown })?.media;
      if (!m || typeof m !== 'object') return null;
      const r = m as Record<string, unknown>;
      if (!['conn', 'run', 'call', 'label'].every((k) => typeof r[k] === 'string')) return null;
      return { conn: r.conn as string, run: r.run as string, call: r.call as string, label: r.label as string };
    } catch {
      /* 普通相对路径：按文件那一套走 */
      return null;
    }
  }
  const initialMedia = $derived(parseMedia(initialFile));

  // ── 树 ──
  let rootEntries = $state<FsEntry[]>([]);
  let children = $state<Record<string, FsEntry[]>>({});
  let expanded = $state<Record<string, boolean>>({});
  let treeLoading = $state(false);
  let treeErr = $state<string | null>(null);
  /// 粘贴的落点目录（相对 workdir，`''` = 根）。点目录行 = 展开 + 设为落点并高亮；
  /// 点目录树空白处 / 搜索时落点不变（要改落点就点别的目录）。目录栏 Cmd/Ctrl+V
  /// 把剪贴板里的文件/图片写进这里（2026-11-16 用户）。
  let dropDir = $state('');
  let pasting = $state(false);

  // ── 搜索：文件名 + 内容（侧栏顶部） ──
  let searchQ = $state('');
  let searchFiles = $state<FsFileHits[]>([]);
  let searchBusy = $state(false);
  let searchErr = $state('');
  let searchTruncated = $state(false);
  let searchScanned = $state(0);
  let searchMs = $state(0);
  let searchSeq = 0;
  /// 上一拍还在飞的请求 —— 改搜索词就掐掉，服务端随之提前收工（见 `fs_search` 的 Drop）。
  let searchAbort: AbortController | null = null;
  /// 用户点了空态里的「只在文件名里找」—— 这次查询不搜内容。
  let nameOnly = $state(false);
  /// 中文输入法拼字期间不搜：否则会拿拼音串去打后端。
  let composing = $state(false);
  /// 键盘当前落在哪一条上（`文件` 或 `文件:行`）。
  let activeHit = $state('');
  let findEl = $state<HTMLInputElement | null>(null);
  let sideEl = $state<HTMLDivElement | null>(null);

  // ── 目录栏（抽屉 + 分栏条，跟 DiffPanel 一个模子）──
  let drawerOpen = $state(true);
  let sideW = $state(240);

  // ── 当前文件 ──
  let currentPath = $state<string | null>(null);
  /// 本轮媒体是视频还是图：`/api/runs/media` 按字节原样给，播放器要按扩展名分流 ——
  /// 图用 `<img>`，视频用 `<video>`（生视频工具 2026-11-16 起也走这条通道）。
  const VIDEO_EXT = /\.(mp4|m4v|webm|mov|mkv|avi)$/i;
  const mediaIsVideo = $derived(!!currentPath && VIDEO_EXT.test(currentPath));
  let preview = $state<PreviewData | null>(null);
  let previewLoading = $state(false);
  /// 本轮媒体的图源。非空 ⇒ 左区渲这张图，不调 `/api/fs/read`。
  let mediaSrc = $state<string | null>(null);
  let mediaFailed = $state(false);
  /// 右栏里点图 ⇒ 原尺寸瞄一眼：1440×900 的截图在 420px 栏里字太小。
  /// 这是「看细节」，不是另一种预览入口 —— 导航一律是点对话流里的地址。
  let peek = $state<{ src: string; label: string } | null>(null);

  /// markdown 预览切片：`chart` 围栏换成真图，其余原样 `{@html}`。
  /// ⚠️ 只有 markdown 是 `md_to_html_anchored` 渲的（每个顶层块外面有 `<div data-line>`），
  ///    切出来的图要按 `anchor` 把 wrapper 包回去 —— 那是「选中一段反查源文件行号」的锚点。
  const mdSegs = $derived(
    preview?.kind === 'markdown' ? splitCharts(preview.html) : []
  );
  /// markdown / html 是「渲染」还是「源码」。
  let showSource = $state(false);
  /// 编辑器内容跟磁盘**不一致**（有未保存改动）。
  let dirty = $state(false);
  let saving = $state(false);
  /// CodeEditor 暴露的两个口子：`getText`（保存时取内容）、`getSelectionLines`（选中定位）。
  let editorRef: {
    getText: () => string;
    getSelectionLines: () => { from: number; to: number; text: string } | null;
    revealLine: (line: number) => void;
  } | null = $state(null);

  // ── 预览里「选中一段 → 添加到对话」（2026-10-26 用户拍板）──
  //
  // 口径：**局部选中就是为了局部修改** ⇒ chip 必须带**源文件行号**，否则模型只能拿原文
  // 去文件里猜，遇到重复段落就改错地方。三档定位：
  //   ① 可编辑（CodeEditor）⇒ CM 的 state.selection，行号精确；
  //   ② 只读 `<pre>`（大文件被截断）⇒ 按选区字符偏移数换行；
  //   ③ markdown 渲染视图 ⇒ 后端 `md_to_html_anchored` 塞的 `data-line`；
  //   ④ docx / xlsx ⇒ 后端塞的 `data-p`（第 N 段）/ `data-sheet`+`data-r`+`data-c`（B3）。
  // 都认不出位置 ⇒ **不弹浮标**（宁可没有，也不给一个假定位）。
  let bodyEl = $state<HTMLDivElement | null>(null);
  /// 真渲染的 docx / xlsx 那个 iframe（选区要从它自己的 document 里读）
  let frameEl = $state<HTMLIFrameElement | null>(null);
  let pick = $state<{
    x: number;
    y: number;
    /// md/txt/代码：源文件行号
    lines?: [number, number];
    /// docx/xlsx：段号 / 单元格地址
    at?: string;
    text: string;
    /// pptx：第几页（段落坐标要靠后端换成 OfficeCLI 的路径，见 `addSelection`）
    page?: number;
    /// pptx：选中起点 / 终点所在的「容器 + 容器内第几段」
    start?: ParaRef;
    end?: ParaRef;
  } | null>(null);

  /// 一段在渲染页里的坐标：容器（形状 / 组合）的 `data-path` + 容器内的第几段。
  /// pptx 的段落本身没有锚，只有「形状 / 组合 + 第几段」这一层信息。
  type ParaRef = { hint: string; n: number; text: string };
  /// 按下点：用来判方向 —— 选区从按下点长到释放点，**释放点外侧**才是空的。
  /// 只知道释放点的话，从下往上框选时浮标正好压在刚框好的那几行上。
  let downAt: { x: number; y: number } | null = null;

  function rememberDown(e: MouseEvent) {
    downAt = e.button === 0 ? { x: e.clientX, y: e.clientY } : null;
  }

  function nodeEl(n: Node | null): Element | null {
    if (!n) return null;
    return n.nodeType === Node.TEXT_NODE ? n.parentElement : (n as Element);
  }

  /// Excel 列号 → 字母（1 → A、27 → AA）。xlsx 的单元格地址要用。
  function colLetter(n: number): string {
    let s = '';
    let v = n;
    while (v > 0) {
      const r = (v - 1) % 26;
      s = String.fromCharCode(65 + r) + s;
      v = Math.floor((v - 1) / 26);
    }
    return s;
  }

  /// OfficeCLI 的 `data-path` ⇒ 人话。认不出返回 null
  /// （宁可没有浮标，也不给一个假定位）。
  ///
  /// 三种形态，实测 officecli 1.0.158：
  ///   `/body/p[7]`                  docx 段落
  ///   `/body/table[1]/tr[2]/tc[3]`  docx 表格单元格
  ///   `/Tasks/B3`                   xlsx 单元格（sheet 名 + 地址）
  ///
  /// pptx 的 `/slide[N]/…` 不在这里：它只到形状 / 组合，光报页码会让 agent
  /// 整页重写（见 `readSelection` 里那个单独的分支）。
  function docPathLabel(p: string): string | null {
    const cell = /^\/body\/table\[(\d+)\](?:\/tr\[(\d+)\](?:\/tc\[(\d+)\])?)?$/.exec(p);
    if (cell) {
      const [, tbl, row, col] = cell;
      if (!row) return `表 ${tbl}`;
      if (!col) return `表 ${tbl} · 第 ${row} 行`;
      return `表 ${tbl} · 第 ${row} 行第 ${col} 列`;
    }
    const sheet = /^\/([^/]+)\/([A-Z]+\d+)$/.exec(p);
    if (sheet) return `${sheet[1]} · ${sheet[2]}`;
    return null;
  }

  /// 段落原文（去掉渲染器塞的装饰 bullet）。
  ///
  /// 那个 `o` 是 OfficeCLI 画列表用的 `<span class="bullet">`，不在源文件里；
  /// 留着会让后端按原文匹配段落时对不上。
  function paraText(p: Element): string {
    const clone = p.cloneNode(true) as Element;
    for (const b of Array.from(clone.querySelectorAll('.bullet'))) b.remove();
    return (clone.textContent ?? '').trim();
  }

  /// 选中位置所在段落 ⇒ 「容器 + 容器内第几段」。
  ///
  /// 容器 = 最近的 `[data-path]`（pptx 里是形状或组合）。渲染页的段序和
  /// `officecli query paragraph` 的段序逐段一致（实测 13/13），所以这个序数
  /// 到后端能直接换成段落路径 —— 见 `ui.rs::office_locate`。
  function paraRef(el: Element | null, hint: string): ParaRef | null {
    const p = el?.closest('.para');
    const box = p?.closest('[data-path]');
    if (!p || !box) return null;
    const n = Array.from(box.querySelectorAll('.para')).indexOf(p) + 1;
    if (!n) return null;
    return { hint: box.getAttribute('data-path') || hint, n, text: paraText(p) };
  }

  /// 选区里抽出来的「锚点事实」。**只放事实，不放人话** —— 标签统一由
  /// `labelFromFacts` 出，这样本地 DOM 和沙箱里的 iframe 两条路共用同一套判定。
  ///
  /// iframe 那侧由 `office.rs::BRIDGE_SCRIPT` 里的 `facts()` 产出，字段名一一对应；
  /// 改字段时两边一起改。
  type SelFacts = {
    text: string;
    dataLines?: [number, number];
    path?: string;
    endPath?: string;
    para?: ParaRef | null;
    endPara?: ParaRef | null;
    cell?: { sheet?: string | null; tbl?: string | null; row: number; col: number } | null;
    endCell?: { row: number; col: number } | null;
    p?: number;
    endP?: number;
    preLines?: [number, number];
  };

  /// 选区 ⇒ 锚点事实。认不出位置返回 null（后面就不弹浮标）。
  function factsFromSelection(sel: Selection | null): SelFacts | null {
    if (!sel || sel.isCollapsed || sel.rangeCount === 0) return null;
    const text = String(sel.toString());
    if (!text.trim()) return null;
    const range = sel.getRangeAt(0);
    const startEl = nodeEl(range.startContainer);
    const endEl = nodeEl(range.endContainer);
    const f: SelFacts = { text };

    // markdown 渲染视图：首尾各找最近的 `data-line` 块（`display: contents` 不影响 closest）
    const a = startEl?.closest('[data-line]');
    const b = endEl?.closest('[data-line]');
    if (a && b) {
      const l1 = Number(a.getAttribute('data-line')) || 0;
      const l2 = Number(b.getAttribute('data-line')) || 0;
      if (l1 && l2) f.dataLines = [Math.min(l1, l2), Math.max(l1, l2)];
    }

    // OfficeCLI **真渲染**的 docx / xlsx：锚是它自己塞的 `data-path`
    //（跟它编辑时用的同一套坐标：`/body/p[7]`、`/body/table[1]/tr[2]/tc[3]`、`/Tasks/B3`）
    const pathEl = startEl?.closest('[data-path]');
    if (pathEl) {
      f.path = pathEl.getAttribute('data-path') ?? '';
      const endPath = endEl?.closest('[data-path]')?.getAttribute('data-path');
      if (endPath) f.endPath = endPath;
      f.para = paraRef(startEl, f.path);
      f.endPara = endPath ? paraRef(endEl, endPath) : null;
    }

    // docx / xlsx（**回落版**，OfficeCLI 渲染不出来时才走）：`data-sheet` + `data-r` + `data-c`
    const cellEl = startEl?.closest('[data-c]');
    if (cellEl) {
      f.cell = {
        sheet: cellEl.closest('[data-sheet]')?.getAttribute('data-sheet') ?? null,
        tbl: cellEl.closest('[data-tbl]')?.getAttribute('data-tbl') ?? null,
        row: Number(cellEl.closest('[data-r]')?.getAttribute('data-r')) || 0,
        col: Number(cellEl.getAttribute('data-c')) || 0
      };
      const cellEnd = endEl?.closest('[data-c]');
      if (cellEnd) {
        f.endCell = {
          row: Number(cellEnd.closest('[data-r]')?.getAttribute('data-r')) || f.cell.row,
          col: Number(cellEnd.getAttribute('data-c')) || f.cell.col
        };
      }
    }

    f.p = Number(startEl?.closest('[data-p]')?.getAttribute('data-p')) || 0;
    f.endP = Number(endEl?.closest('[data-p]')?.getAttribute('data-p')) || f.p;

    // 只读 <pre>：起点之前的文本里数几个换行
    const pre = startEl?.closest('pre');
    if (pre && pre.contains(range.endContainer)) {
      const before = document.createRange();
      before.selectNodeContents(pre);
      before.setEnd(range.startContainer, range.startOffset);
      const startLine = before.toString().split('\n').length;
      f.preLines = [startLine, startLine + text.split('\n').length - 1];
    }
    return f;
  }

  /// 锚点事实 ⇒ 浮标要显示的那几项（行号 / 段号 / 单元格地址 + 原文）。
  ///
  /// 分支顺序跟历史行为一致：`data-line` → `data-path` → `data-*` 单元格 → `data-p`
  /// → `<pre>` 行号。认不出返回 null —— **宁可没有浮标，也不给一个假定位**。
  function labelFromFacts(f: SelFacts): {
    lines?: [number, number];
    at?: string;
    text: string;
    page?: number;
    start?: ParaRef;
    end?: ParaRef;
  } | null {
    if (f.dataLines) return { lines: f.dataLines, text: f.text };
    if (f.path) {
      const p1 = f.path;
      const p2 = f.endPath ?? p1;
      const a = /^\/body\/p\[(\d+)\]$/.exec(p1);
      const b = /^\/body\/p\[(\d+)\]$/.exec(p2);
      if (a && b) {
        return { at: a[1] === b[1] ? `第 ${a[1]} 段` : `第 ${a[1]}-${b[1]} 段`, text: f.text };
      }
      // pptx：`data-path` 只到形状 / 组合，段落坐标交给后端问 OfficeCLI。
      const slide = /^\/slide\[(\d+)\]/.exec(p1);
      if (slide) {
        const page = Number(slide[1]);
        return {
          at: `第 ${page} 页`,
          text: f.text,
          page,
          start: f.para ?? undefined,
          end: f.endPara ?? f.para ?? undefined
        };
      }
      const at = docPathLabel(p1);
      if (at) return { at, text: f.text };
    }
    if (f.cell) {
      const { row, col, sheet, tbl } = f.cell;
      const end = f.endCell ?? { row, col };
      if (sheet && row && col) {
        const a = `${colLetter(col)}${row}`;
        const b = `${colLetter(end.col)}${end.row}`;
        return { at: `${sheet} · ${a === b ? a : `${a}:${b}`}`, text: f.text };
      }
      if (tbl && row && col) {
        const same = end.row === row && end.col === col;
        const tail = same
          ? `第 ${row} 行第 ${col} 列`
          : `第 ${row} 行第 ${col} 列 至 第 ${end.row} 行第 ${end.col} 列`;
        return { at: `表 ${tbl} · ${tail}`, text: f.text };
      }
    }
    if (f.p) {
      const end = f.endP || f.p;
      return { at: f.p === end ? `第 ${f.p} 段` : `第 ${f.p}-${end} 段`, text: f.text };
    }
    if (f.preLines) return { lines: f.preLines, text: f.text };
    return null;
  }

  /// 浮标落点：锚点（父页坐标）+ 拖拽方向 —— 这套算法三处共用一份，见 `sel-tool.placeSelTool`。
  function placePick(
    hit: NonNullable<ReturnType<typeof labelFromFacts>>,
    cx: number,
    cy: number,
    dx = 0,
    dy = 0
  ) {
    const box = bodyEl;
    if (!box) return;
    pick = { ...placeSelTool(box, cx, cy, dx, dy, true), ...hit };
  }

  /// 本地页面（代码 / markdown / 文本预览）选中就弹浮标。
  function showPickAt(e: MouseEvent) {
    if (e.button !== 0) return; // 右键/中键不该弹
    // 本轮媒体：`currentPath` 只是显示名，不是工作目录里的相对路径 ⇒
    // 别让「选中一段加进对话」拿它去生成一个假定位。
    if (mediaSrc || !bodyEl) return;
    // 点在浮标自己身上（正要按它）⇒ 位置别重算，否则 mouseup 会把它挪走、click 落空
    if ((e.target as Element | null)?.closest?.('.sel-tool')) {
      downAt = null;
      return;
    }
    // CodeMirror：`window.getSelection()` 在这儿拿到的是一堆 contenteditable 碎片，
    // 换行被拆成多个 div，数不出真实行号 ⇒ 必须问 CM 自己
    const cm = editorRef?.getSelectionLines?.();
    const hit = cm
      ? { lines: [cm.from, cm.to] as [number, number], text: cm.text }
      : (() => {
          const facts = factsFromSelection(window.getSelection());
          return facts ? labelFromFacts(facts) : null;
        })();
    if (!hit) {
      pick = null;
      return;
    }
    const dx = downAt ? e.clientX - downAt.x : 0;
    const dy = downAt ? e.clientY - downAt.y : 0;
    downAt = null;
    placePick(hit, e.clientX, e.clientY, dx, dy);
  }

  /// **真渲染的 docx / xlsx**：选区在沙箱 iframe 里，父页读不到它的 DOM
  /// （见下面 `bindFrame` 的注释），由桥脚本把事实和选区矩形 `postMessage` 报上来。
  function framePick(f: HTMLIFrameElement, d: {
    facts?: SelFacts | null;
    x?: number;
    y?: number;
    rect?: { left: number; top: number; bottom: number; width: number } | null;
  }) {
    if (!d.facts) {
      pick = null;
      return;
    }
    const hit = labelFromFacts(d.facts);
    if (!hit) {
      pick = null;
      return;
    }
    // ⚠️ 坐标系陷阱（2026-10-27 用户报「浮层离选区很远」的根因）：
    //    iframe 里为了适配栏宽给 `html` 设了 `zoom`，而 **WebKit 的
    //    `getBoundingClientRect()` 不带 zoom** —— 给的是未缩放的布局坐标
    //    （实测 WKWebView：zoom 0.516 时 `documentElement` 的 rect 宽 814、
    //    视觉宽 420）。Chromium 正好相反，rect 带 zoom。
    //    `frameK`（桥脚本报的 docWidth 换算出来的）两个引擎都对时是 1。
    const fr = f.getBoundingClientRect();
    const rr = d.rect;
    const cx = fr.left + (rr ? (rr.left + rr.width / 2) * frameK : (d.x ?? 0));
    const cy = fr.top + (rr ? rr.bottom * frameK : (d.y ?? 0));
    // iframe 里的 mousedown 不会冒泡到父页 ⇒ `downAt` 只可能是上次在父页留下的，作废
    downAt = null;
    placePick(hit, cx, cy);
  }

  /// 真渲染预览的 iframe 带 `sandbox="allow-scripts"`（2026-10-28：文档里的脚本不能再
  /// 读父页的 `window.__PROJECTY_TOKEN__`）。代价是父页也读不到它的 `contentDocument`
  /// —— 缩放、选区、清选区全部改走 `postMessage`，对面是 `office.rs::BRIDGE_SCRIPT`。
  ///
  /// `frameK` = 布局 px → 视觉 px 的因子（桥脚本报的 `docWidth` 换算而来）。
  /// 两个引擎对时是 1；WebKit 上 `zoom` 不改 rect，所以正好是 1/zoom。
  let frameK = 1;

  function bindFrame(f: HTMLIFrameElement) {
    fitFrame(f);
  }

  /// 渲染出来的页面按 A4 排（595pt ≈ 794px 宽），右栏默认才 420px —— 不缩就得左右拖。
  ///
  /// 用 `zoom` 而不是 `transform`：`zoom` 会**真的把布局缩小**，横向滚动条随之消失；
  /// `transform: scale` 只改画的位置，布局空间还占着，滚动条照旧。
  /// 具体怎么算（先归一到 1 再量）在桥脚本里，这里只把可用宽度告诉它。
  function fitFrame(f: HTMLIFrameElement) {
    const avail = f.clientWidth;
    if (!avail) return;
    f.contentWindow?.postMessage({ pj: 'fit', avail }, '*');
  }

  /// 桥脚本报上来的三件事：
  ///   - `ready`：页面加载完（这时才量得准），再缩一次；
  ///   - `fit`：报缩放后的布局宽 ⇒ 换算 `frameK`（见 `framePick` 的坐标陷阱）；
  ///   - `pick`：选中了什么 + 选区矩形 ⇒ 弹浮标。
  ///
  /// 只认**当前这个 iframe** 发的 —— 同一面板里还有 PDF / 预览 HTML 两个 iframe，
  /// 别让它们的消息把浮标点着。
  $effect(() => {
    const onMsg = (ev: MessageEvent) => {
      const f = frameEl;
      if (!f || ev.source !== f.contentWindow) return;
      const d = ev.data as {
        pj?: 'ready' | 'fit' | 'pick';
        docWidth?: number;
        facts?: SelFacts | null;
        x?: number;
        y?: number;
        rect?: { left: number; top: number; bottom: number; width: number } | null;
      } | null;
      if (!d?.pj) return;
      if (d.pj === 'ready') {
        fitFrame(f);
      } else if (d.pj === 'fit') {
        const w = d.docWidth ?? 0;
        frameK = w > 0 ? Math.min(5, Math.max(0.2, f.clientWidth / w)) : 1;
      } else if (d.pj === 'pick') {
        framePick(f, d);
      }
    };
    window.addEventListener('message', onMsg);
    return () => window.removeEventListener('message', onMsg);
  });

  /// 段落路径里的段号（`…/paragraph[2]` / `…/p[2]`）。
  function paraNo(path: string): number {
    const m = /\/paragraph\[(\d+)\]$/.exec(path) ?? /\/p\[(\d+)\]$/.exec(path);
    return m ? Number(m[1]) : 0;
  }

  /// 精确路径 ⇒ 人话（「第 4 页 · 第 2 段」）。给人看，agent 用的是路径本身。
  function paraLabel(page: number, first: string, last?: string): string {
    const a = paraNo(first);
    if (!a) return `第 ${page} 页`;
    const b = last ? paraNo(last) : a;
    // 跨形状时两个段号不在同一套序号里，别硬拼成区间
    const sameShape =
      !last || first.replace(/\/paragraph\[\d+\]$/, '') === last.replace(/\/paragraph\[\d+\]$/, '');
    if (sameShape && b && b !== a) return `第 ${page} 页 · 第 ${a}-${b} 段`;
    return `第 ${page} 页 · 第 ${a} 段`;
  }

  async function addSelection() {
    const p = pick;
    pick = null;
    if (!p || !currentPath) return;
    const rel = currentPath;
    window.getSelection()?.removeAllRanges();
    // 真渲染的文档在沙箱 iframe 里，父页清不掉它的选区（连 DOM 都读不到）⇒ 让它自己清
    frameEl?.contentWindow?.postMessage({ pj: 'clear' }, '*');

    // pptx：把「容器 + 第几段」换成 OfficeCLI 认的段落路径。
    // 没这一步，模型手里只有「第 4 页」⇒ 会把整页重写（2026-10-27 用户报）。
    let at = p.at;
    let anchor: string | undefined;
    let anchorEnd: string | undefined;
    if (p.start && p.page && activeWorkdir()) {
      try {
        const r = await api.officeLocate(activeWorkdir(), rel, p.start, p.end ?? p.start);
        const [first, last] = r.paths ?? [];
        if (first) {
          anchor = first;
          anchorEnd = last && last !== first ? last : undefined;
          at = paraLabel(p.page, first, anchorEnd);
        }
      } catch {
        /* 定位不到就停在「第 N 页」—— 别因为这一句失败把 chip 也丢了 */
      }
    }

    const where = at ?? (p.lines ? `第 ${p.lines[0]}${p.lines[1] !== p.lines[0] ? `-${p.lines[1]}` : ''} 行` : '');
    requestAttach({
      kind: 'doc',
      label: where ? `${fileName} · ${where}` : fileName,
      rel,
      lines: p.lines,
      at,
      anchor,
      anchorEnd,
      text: p.text
    });
  }

  /// 复制选中内容。**不关浮标** —— 复制完往往还想再「添加到对话」。
  /// 成没成交给 `SelToolbar` 就地显示：右上角那句「已复制」离选区太远，等于没反馈
  ///（2026-11-14 用户）。这里只负责写剪贴板并回报结果。
  async function copySelection(): Promise<boolean> {
    const p = pick;
    if (!p) return false;
    try {
      await navigator.clipboard.writeText(p.text);
      return true;
    } catch {
      return false;
    }
  }

  // 右栏宽度会变（拖分栏条、切「最大化」）⇒ 渲染页面得重新缩一次。
  // ⚠️ 不能用 window resize：拖分栏条不动窗口。
  $effect(() => {
    const f = frameEl;
    if (!f) return;
    const ro = new ResizeObserver(() => fitFrame(f));
    ro.observe(f);
    return () => ro.disconnect();
  });

  // 换文件 / 重读 ⇒ 旧浮标作废（别让它还浮在那儿指着上一个文件）
  $effect(() => {
    currentPath;
    pick = null;
  });

  // 文件面板看的目录 = 当前会话的任务级目录（没有则回落连接默认目录），见 chat store。
  const workdir = $derived(activeWorkdir());
  const dirName = $derived(pathName(workdir));
  const fileName = $derived(currentPath ? (pathName(currentPath) || currentPath) : '');

  // ── 搜索：200ms 防抖 + 序号防串 ──
  // ⚠️ 这个 effect 里**不能读** searchFiles / searchBusy —— 读了它们就成了依赖，
  //    异步回来的结果会让 effect 自己再跑一遍，抖成死循环（SearchPalette 里踩过）。
  $effect(() => {
    const dir = workdir;
    const q = searchQ.trim();
    const content = !nameOnly && [...q].length >= 2;
    composing; // 依赖：输入法拼完字要重跑
    if (composing || !dir || !q) {
      searchSeq++;
      searchFiles = [];
      searchBusy = false;
      searchErr = '';
      searchTruncated = false;
      searchScanned = 0;
      searchMs = 0;
      searchAbort?.abort();
      searchAbort = null;
      activeHit = '';
      return;
    }
    const seq = ++searchSeq;
    searchBusy = true;
    searchErr = '';
    // 先掐掉上一拍：不掐的话，大仓库里快速输入会叠起一串全盘扫描。
    searchAbort?.abort();
    const ac = new AbortController();
    searchAbort = ac;
    const t = setTimeout(() => {
      api
        .fsSearch(dir, q, { content, signal: ac.signal })
        .then((r) => {
          if (seq !== searchSeq || r.cancelled) return; // 慢响应 / 被取消 ⇒ 丢掉
          searchFiles = r.files;
          searchTruncated = r.truncated;
          searchScanned = r.scanned;
          searchMs = r.elapsed_ms;
          activeHit = '';
        })
        .catch((e) => {
          if (seq !== searchSeq || ac.signal.aborted) return;
          searchFiles = [];
          searchErr = e instanceof Error ? e.message : String(e);
        })
        .finally(() => {
          if (seq === searchSeq) searchBusy = false;
        });
    }, 180);
    return () => {
      clearTimeout(t);
      ac.abort();
    };
  });

  /// 命中行摊平成一条键盘路径（文件头 + 每个行命中）。
  const hitRows = $derived.by(() => {
    const out: { key: string; path: string; line?: number }[] = [];
    for (const f of searchFiles) {
      out.push({ key: `f:${f.path}`, path: f.path });
      for (const m of f.matches) out.push({ key: `${f.path}:${m.line}`, path: f.path, line: m.line });
    }
    return out;
  });
  const hitCount = $derived(searchFiles.reduce((n, f) => n + f.matches.length + f.more, 0));

  // ── 右键菜单 ──
  interface Ctx {
    rel: string;
    name: string;
    isDir: boolean;
    x: number;
    y: number;
  }
  let ctx = $state<Ctx | null>(null);

  interface Row {
    e: FsEntry;
    depth: number;
    open: boolean;
  }

  const rows = $derived.by((): Row[] => {
    const out: Row[] = [];
    const walk = (list: FsEntry[], depth: number) => {
      for (const e of list) {
        const open = !!expanded[e.path];
        out.push({ e, depth, open });
        if (e.dir && open) walk(children[e.path] ?? [], depth + 1);
      }
    };
    walk(rootEntries, 0);
    return out;
  });

  // ── 树：拉取 ──
  /// 只按传进来的 dir 拉根目录 —— **不读其它 state**（不然 $effect 会跟加载状态缠在一起）。
  async function fetchRoot(dir: string) {
    if (!dir) {
      rootEntries = [];
      return;
    }
    treeLoading = true;
    try {
      const r = await api.fsTree(dir);
      rootEntries = r.entries;
      treeErr = null;
    } catch (e) {
      treeErr = e instanceof Error ? e.message : String(e);
      rootEntries = [];
    } finally {
      treeLoading = false;
    }
  }

  /// 操作（新建/重命名/删除）后**只重拉当前展开的节点**（不动未展开的，省 IO）。
  /// 手动「刷新目录」也走这条：根 + 所有展开目录都重读，外部（Finder / 别的进程）
  /// 删 / 改的文件能立刻反映 —— 之前按钮调的是 `fetchRoot`，只刷根、不刷已展开的
  /// 子目录，导致子目录里删掉的文件刷新后还挂在树上。
  async function refreshTree() {
    if (!workdir) return;
    const want = [''].concat(Object.keys(expanded).filter((k) => expanded[k]));
    await Promise.all(
      want.map(async (rel) => {
        if (rel !== '' && !children[rel] && !expanded[rel]) return;
        try {
          const r = await api.fsTree(workdir, rel || undefined);
          if (rel === '') rootEntries = r.entries;
          else children[rel] = r.entries;
        } catch {
          /* 这层拉不到就留旧的 */
        }
      })
    );
    // 外部把当前打开的文件删了 ⇒ 树里没了，预览也该退场，别留个「读不到这个文件」。
    // 媒体轮次的 currentPath 只是显示名（mediaSrc 在），不动；有未保存改动也不动。
    if (currentPath && !mediaSrc && !dirty && !pathInTree(currentPath)) {
      currentPath = null;
      preview = null;
      treeErr = null;
    }
  }

  /// 某条相对路径是否还在当前已加载的树里（根 + 所有曾展开过的目录）。
  function pathInTree(rel: string): boolean {
    if (rootEntries.some((e) => e.path === rel)) return true;
    for (const list of Object.values(children)) {
      if (list.some((e) => e.path === rel)) return true;
    }
    return false;
  }

  async function toggleDir(e: FsEntry) {
    // 点目录 = 展开/折叠 + 设为粘贴落点（高亮跟着走）。
    dropDir = e.path;
    if (expanded[e.path]) {
      expanded[e.path] = false;
      return;
    }
    expanded[e.path] = true;
    if (!children[e.path]) {
      try {
        const r = await api.fsTree(workdir, e.path);
        children[e.path] = r.entries;
      } catch (er) {
        treeErr = er instanceof Error ? er.message : String(er);
        expanded[e.path] = false;
      }
    }
  }

  /// 目录栏里 Cmd/Ctrl+V：把剪贴板的文件/媒体写进 `dropDir`。
  /// 用 `items[].getAsFile()` 而不是 `files`：截图复制常只有 item 没有 file（参考 FileComposer）。
  /// 纯文本粘贴不拦（放行给浏览器），只接住「有文件」的粘贴。
  async function onTreePaste(ev: ClipboardEvent) {
    const dt = ev.clipboardData;
    if (!dt) return;
    const items = Array.from(dt.items ?? []);
    let files = items
      .filter((it) => it.kind === 'file')
      .map((it) => it.getAsFile())
      .filter((f): f is File => !!f);
    if (!files.length) files = Array.from(dt.files ?? []);
    if (!files.length) return; // 纯文本：不抢浏览器默认粘贴
    ev.preventDefault();
    if (!workdir || pasting) return;
    pasting = true;
    try {
      const r = await api.fsUpload(workdir, files, dropDir);
      const saved = r.saved ?? [];
      if (!saved.length) return;
      // 落点目录可能此前没展开：展开 + 重拉它（以及根），让新文件当场可见。
      if (dropDir) expanded[dropDir] = true;
      await refreshTree();
      const where = dropDir || '根目录';
      toast('ok', `已存 ${saved.length} 个文件到 ${pathName(where)}`);
    } catch (er) {
      treeErr = er instanceof Error ? er.message : String(er);
    } finally {
      pasting = false;
    }
  }

  // ── 文件：打开 / 保存 ──
  /// 打开一个文件（目录树、搜索结果都走这里）。返回 false = 用户取消了 / 读失败。
  async function openPath(path: string): Promise<boolean> {
    // 点的是**当前这个**文件：别重新读盘（会把没保存的改动冲掉），直接当成功。
    if (dirty && currentPath === path) return true;
    // 换文件前提示未保存 —— 别悄悄把用户敲到一半的内容扔了
    if (dirty && currentPath && currentPath !== path) {
      const ok = await askConfirm('有未保存的改动', `「${fileName}」还没保存，现在切走改动会丢。`, {
        ok: '仍要切换',
        danger: true
      });
      if (!ok) return false;
    }
    currentPath = path;
    // 在目录里点了别的文件 ⇒ 本轮那张图退场（它属于那一步，不属于这个目录）
    mediaSrc = null;
    mediaFailed = false;
    preview = null;
    previewLoading = true;
    showSource = false;
    dirty = false;
    try {
      preview = await api.fsRead(workdir, path);
      treeErr = null;
      return true;
    } catch (er) {
      treeErr = er instanceof Error ? er.message : String(er);
      return false;
    } finally {
      previewLoading = false;
    }
  }

  async function openFile(e: FsEntry) {
    await openPath(e.path);
  }

  /// 点一条搜索结果：打开文件，并（若有行号）滚到那一行。
  async function openHit(path: string, line?: number) {
    const ok = await openPath(path);
    if (!ok) return;
    if (line) void revealLine(line);
  }

  /// 把视图滚到第 N 行：可编辑的走 CM（选中整行）；markdown 渲染视图按后端塞的
  /// `data-line` 锚点滚。别的只读视图没有行锚点，尽力而为（不强行切源码，避免视图跳变）。
  async function revealLine(line: number) {
    await tick();
    if (editable && editorRef) {
      editorRef.revealLine(line);
      return;
    }
    const anchor = bodyEl?.querySelector(`[data-line="${line}"]`) as HTMLElement | null;
    anchor?.scrollIntoView({ block: 'center' });
  }

  /// 搜索词在片段里高亮（字面量；正则模式留给 P1）。
  function hitParts(text: string): { s: string; m: boolean }[] {
    const q = searchQ.trim();
    if (!q) return [{ s: text, m: false }];
    const low = text.toLowerCase();
    const needle = q.toLowerCase();
    const out: { s: string; m: boolean }[] = [];
    let i = 0;
    while (i < text.length) {
      const at = low.indexOf(needle, i);
      if (at < 0) {
        out.push({ s: text.slice(i), m: false });
        break;
      }
      if (at > i) out.push({ s: text.slice(i, at), m: false });
      out.push({ s: text.slice(at, at + needle.length), m: true });
      i = at + needle.length;
    }
    return out;
  }

  function onFindKey(e: KeyboardEvent) {
    if (e.key === 'Escape') {
      e.preventDefault();
      if (searchQ) searchQ = '';
      else findEl?.blur();
      return;
    }
    if (!hitRows.length) return;
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      const i = hitRows.findIndex((r) => r.key === activeHit);
      const next =
        e.key === 'ArrowDown'
          ? i < 0
            ? 0
            : (i + 1) % hitRows.length
          : i < 0
            ? hitRows.length - 1
            : (i - 1 + hitRows.length) % hitRows.length;
      activeHit = hitRows[next].key;
      requestAnimationFrame(() => {
        sideEl?.querySelector('.sr-row.on')?.scrollIntoView({ block: 'nearest' });
      });
      return;
    }
    if (e.key === 'Enter' && !e.isComposing) {
      e.preventDefault();
      const row = hitRows.find((r) => r.key === activeHit) ?? hitRows[0];
      if (row) void openHit(row.path, row.line);
    }
  }

  /// 保存（⌘S / Ctrl+S 或点对勾）。⚠️ 冲突时只报错、不重试 —— 重试等于强行覆盖。
  async function save() {
    if (!currentPath || !preview || !dirty || saving) return;
    // 只有文本类能编辑（text / markdown-源码 / htmlpage-源码）
    const src = sourceOf(preview);
    if (src === null) return;
    const content = editorRef?.getText() ?? src;
    saving = true;
    try {
      const r = await api.fsWrite(workdir, currentPath, content, preview.mtime ?? null);
      dirty = false;
      // 重新读一遍：markdown 要重渲染，代码要拿新 mtime
      const d = await api.fsRead(workdir, currentPath);
      if (currentPath) preview = d;
      void r;
      toast('ok', `已保存 ${fileName}`);
    } catch (e) {
      pushError('ui', `保存失败：${e instanceof Error ? e.message : String(e)}`);
    } finally {
      saving = false;
    }
  }

  /// 预览里**能进编辑器的那份源码**（只读类返回 null）。
  /// ⚠️ docx/xlsx/pages 的 html 是服务端**生成物**、不是源码 —— 进编辑器再存回去等于
  ///    拿生成的 HTML 覆盖二进制原文件，所以这里不认 'html'。
  function sourceOf(p: PreviewData | null): string | null {
    if (!p) return null;
    if (p.kind === 'text') return p.text;
    if (p.kind === 'markdown' && showSource) return p.text;
    if (p.kind === 'htmlpage' && showSource) return p.text;
    // CSV / TSV：表格是渲染出来的，原文才是可编辑的那份
    if (p.kind === 'table' && showSource) return p.text;
    return null;
  }
  const editSrc = $derived(sourceOf(preview));
  /// 交给编辑器的语言标签：只有 `kind === 'text'` 带后端算出来的 `lang`（`.env` / `.gitignore` /
  /// `Makefile` 这类没有扩展名的文件靠它高亮）；markdown / htmlpage 按文件名就能认。
  const editorLang = $derived(preview?.kind === 'text' ? preview.lang : '');
  /// 太大/被截断的不给编辑（编辑器塞几十万字符会卡，存回去还会把后半段截掉）⇒ 只读 <pre>。
  const EDIT_MAX = 300_000;
  const readOnly = $derived.by(() => {
    if (!preview) return false;
    if (
      preview.kind === 'text' ||
      preview.kind === 'markdown' ||
      preview.kind === 'htmlpage' ||
      preview.kind === 'table'
    )
      return !!preview.truncated;
    return false;
  });
  const editable = $derived(editSrc !== null && !readOnly && (editSrc?.length ?? 0) <= EDIT_MAX);

  // ── 右键菜单 ──
  function openCtx(ev: MouseEvent, e: FsEntry, isDir: boolean) {
    ev.preventDefault();
    ev.stopPropagation();
    ctx = { rel: e.path, name: e.name, isDir, x: ev.clientX, y: ev.clientY };
  }
  function closeCtx() {
    ctx = null;
  }

  onMount(() => {
    const off = () => closeCtx();
    const key = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && ctx) {
        closeCtx();
        e.stopPropagation();
      }
    };
    document.addEventListener('click', off);
    document.addEventListener('keydown', key, true);
    return () => {
      document.removeEventListener('click', off);
      document.removeEventListener('keydown', key, true);
    };
  });

  /// 名字校验：不能空、不能带 `/`（`create/mkdir/rename` 都只认**一段**名字）。
  function nameOk(v: string): string | null {
    if (v.includes('/')) return '名字里不能带 /';
    if (v === '.' || v === '..') return '不能叫这个';
    return null;
  }

  async function ctxAct(act: string) {
    const c = ctx;
    closeCtx();
    if (!c || !workdir) return;
    const { rel, name, isDir } = c;
    const abs = () => `${workdir.replace(/\/+$/, '')}/${rel}`;
    switch (act) {
      case 'reveal':
        try {
          await api.fsReveal(workdir, rel);
        } catch (e) {
          pushError('ui', `打不开：${e instanceof Error ? e.message : e}`);
        }
        return;
      case 'newtab':
        window.open(fsRawUrl(workdir, rel), '_blank', 'noopener');
        return;
      case 'copy':
        try {
          await navigator.clipboard.writeText(abs());
          toast('ok', '路径已复制');
        } catch {
          toast('info', abs());
        }
        return;
      case 'chat': {
        // 「添加到对话」：走 chips.attachQueue，Composer 的 $effect 会把它插成真正的 chip。
        // 旧实现只把 `[文件]` 占位符塞 chat.draft —— Composer 当纯文本 append 进 contenteditable，
        // 永远变不出 chip（用户看到「没效果」），而且发送时占位符会被 buildFromDom 吞掉。
        requestAttach({
          kind: isDir ? 'dir' : 'file',
          label: name,
          rel
        });
        return;
      }
      case 'rename': {
        const to = await askInput({ title: '重命名', initial: name, validate: nameOk });
        if (to === null || to === name) return;
        try {
          const r = await api.fsRename(workdir, rel, to);
          toast('ok', '已改名');
          // 正在看的正好是被改名的那个（或它里面）⇒ 跟着挪
          if (currentPath === rel) currentPath = r.path;
          else if (currentPath?.startsWith(rel + '/'))
            currentPath = r.path + currentPath.slice(rel.length);
        } catch (e) {
          pushError('ui', `改不了名字：${e instanceof Error ? e.message : e}`);
          return;
        }
        void refreshTree();
        return;
      }
      case 'newfile': {
        const nm = await askInput({ title: '新建文件', validate: nameOk });
        if (nm === null) return;
        const parent = rel === '' ? '' : rel + '/';
        try {
          const r = await api.fsCreate(workdir, parent + nm);
          // 父目录展开着 ⇒ 重拉它那一层（新文件出现在树里）
          if (rel === '') await fetchRoot(workdir);
          else if (expanded[rel]) {
            const rr = await api.fsTree(workdir, rel);
            children[rel] = rr.entries;
          }
          // 建完就打开它 —— 用户建文件是为了写东西，不是为看一眼树
          if (r?.path) {
            const entry = children[rel]?.find((x) => x.path === r.path) ??
              rootEntries.find((x) => x.path === r.path);
            if (entry) void openFile(entry);
            else void openFile({ name: nm, path: r.path, dir: false, size: 0, mtime: null });
          }
        } catch (e) {
          pushError('ui', `建不了文件：${e instanceof Error ? e.message : e}`);
        }
        return;
      }
      case 'newdir': {
        const nm = await askInput({ title: '新建文件夹', validate: nameOk });
        if (nm === null) return;
        const parent = rel === '' ? '' : rel + '/';
        try {
          const r = await api.fsMkdir(workdir, parent + nm);
          if (rel === '') await fetchRoot(workdir);
          else if (expanded[rel]) {
            const rr = await api.fsTree(workdir, rel);
            children[rel] = rr.entries;
          }
          // 建完顺手展开它：不展开用户看不到刚建的那一层
          if (r?.path) expanded[r.path] = true;
        } catch (e) {
          pushError('ui', `建不了文件夹：${e instanceof Error ? e.message : e}`);
        }
        return;
      }
      case 'del': {
        const ok = await askConfirm(
          `删除${isDir ? '文件夹' : '文件'}`,
          `「${rel}」${isDir ? ' 和里面所有内容' : ''}会被删除。`,
          { ok: '删除', danger: true }
        );
        if (!ok) return;
        try {
          await api.fsDelete(workdir, rel);
        } catch (e) {
          pushError('ui', `删不掉：${e instanceof Error ? e.message : e}`);
          return;
        }
        toast('ok', '已删除');
        // 删的是正在看的那个（或它的父目录）⇒ 退回空态
        if (currentPath === rel || currentPath?.startsWith(rel + '/')) {
          currentPath = null;
          preview = null;
          dirty = false;
        }
        void refreshTree();
        return;
      }
    }
  }

  // ── 目录栏拖拽 ──
  // 拖拽目录栏宽度时置 true ⇒ `.fp-side.dragging` 临时关掉 width transition。
  // 2026-10-21 用户：「侧边栏拖动调宽一卡一卡的，是不是目录栏的过渡效果导致的」—— 正是：
  // pointermove 连续改 sideW，每次都被 200ms 过渡「追着跑」，看着就一顿一顿。
  let sideDragging = $state(false);
  function startSideDrag(e: PointerEvent) {
    const el = e.currentTarget as HTMLElement;
    const sx = e.clientX;
    const sw = sideW;
    el.setPointerCapture(e.pointerId);
    sideDragging = true;
    document.body.style.cursor = 'col-resize';
    // 拖拽防选中走 CSS 类（WKWebView 不认 style.userSelect，见 globals.css `wb-noselect`）。
    document.body.classList.add('wb-noselect');
    const move = (ev: PointerEvent) => {
      sideW = Math.min(520, Math.max(160, sw + (sx - ev.clientX)));
    };
    const up = () => {
      sideDragging = false;
      document.body.style.cursor = '';
      document.body.classList.remove('wb-noselect');
      el.removeEventListener('pointermove', move);
      el.removeEventListener('pointerup', up);
      el.removeEventListener('pointercancel', up);
    };
    el.addEventListener('pointermove', move);
    el.addEventListener('pointerup', up);
    el.addEventListener('pointercancel', up);
  }

  // 全局 ⌘S（焦点不在编辑器里时也能存）
  function onGlobalKey(e: KeyboardEvent) {
    if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 's') {
      if (editable && dirty) {
        e.preventDefault();
        void save();
      }
    }
  }
  onMount(() => {
    document.addEventListener('keydown', onGlobalKey, true);
    return () => document.removeEventListener('keydown', onGlobalKey, true);
  });
  onDestroy(() => {
    /* onMount 的 cleanup 已经撤了 */
  });

  // 连接(工作目录)变了 ⇒ 回空态并重载
  let lastDir = '';
  $effect(() => {
    const d = workdir;
    if (d !== lastDir) {
      lastDir = d;
      currentPath = null;
      preview = null;
      dirty = false;
      children = {};
      expanded = {};
      void fetchRoot(d).then(() => maybeOpenInitial());
    }
  });

  // ── 内容入场：换文件 / 读完 / 预览↔源码 的那一拍，左区淡进来 ──
  // 只认这几个**低频**转折点，不读 preview 的正文：编辑器每敲一个字都在变，
  // 读进来就会一遍遍重播淡入。打在常驻的 .fp-body 上（WAAPI，不重建 DOM）
  // ⇒ iframe / CodeMirror 实例、滚动位置、选区全都留着，只动 opacity 不重排。
  let lastPreviewKey = '';
  $effect(() => {
    const key = [
      currentPath ?? '',
      mediaSrc ?? '',
      previewLoading,
      preview?.kind ?? '',
      showSource,
      editSrc !== null
    ].join(':');
    if (key === lastPreviewKey) return;
    lastPreviewKey = key;
    const duringLoad = previewLoading;
    // 占位出现得快，一整屏文件内容出现得柔（时长取 desktop.css 的动效令牌）。
    void tick().then(() => playReveal(bodyEl, duringLoad));
  });

  // ── 从对话流带进来的初始文件：拉根目录那一次展开它所在的每一层、然后打开它 ──
  let initialOpened = '';
  /// 把 payload 折算成 workdir 相对路径：绝对路径剥前缀、等于 workdir 或剥不出去 ⇒ null（不开）。
  function relInitial(): string | null {
    return relFromWorkdir(initialFile, workdir);
  }
  function maybeOpenInitial() {
    // 本轮媒体：不碰 `/api/fs/*`（路径常在工作目录外），左区直接渲这一步的图。
    // 头部仍显示文件名，目录树照常在右侧 —— 看图和翻目录是同一栏，不是两个界面。
    const m = initialMedia;
    if (m) {
      if (m.call === initialOpened) return;
      initialOpened = m.call;
      currentPath = m.label; // 只作显示名，绝不拿它去调 fs 接口
      preview = null;
      previewLoading = false;
      dirty = false;
      mediaSrc = runMediaUrl(m.conn, m.run, m.call);
      mediaFailed = false;
      return;
    }
    const rel = relInitial();
    if (!rel || rel === initialOpened || !workdir) return;
    initialOpened = rel;
    const parts = rel.split('/').filter(Boolean);
    let dir = '';
    // 父链逐层标展开（内容没拉到的树会画不出这一支，但**打开文件**不依赖树画出来）
    for (let i = 0; i < parts.length - 1; i++) {
      dir = dir ? `${dir}/${parts[i]}` : parts[i];
      expanded[dir] = true;
    }
    // 后台把父链的目录内容也拉下来（树那一支能显示出来），拉不到不挡打开
    void (async () => {
      let acc = '';
      for (let i = 0; i < parts.length - 1; i++) {
        acc = acc ? `${acc}/${parts[i]}` : parts[i];
        try {
          const r = await api.fsTree(workdir, acc);
          children[acc] = r.entries;
        } catch {
          /* 这层拉不到就算了 */
        }
      }
    })();
    void openFile({
      name: parts[parts.length - 1] ?? rel,
      path: rel,
      dir: false,
      size: 0,
      mtime: null
    });
  }

  function sizeText(n: number): string {
    if (n < 1024) return `${n} B`;
    if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
    return `${(n / 1024 / 1024).toFixed(1)} MB`;
  }
</script>

<div class="fp">
  <!-- 头部：当前文件名 + 操作 -->
  <div class="fp-head">
    <div class="fp-sum">
      {#if currentPath}
        <span class="n" title={currentPath}>{fileName}{dirty ? ' •' : ''}</span>
        {#if preview?.kind === 'text' && preview.lang}
          <span class="lang">{preview.lang}</span>
        {/if}
      {:else}
        <span class="none" title={workdir}>{dirName || '文件'}</span>
      {/if}
    </div>
    <div class="fp-actions">
      {#if editable}
        <button
          class="ic"
          class:on={dirty}
          onclick={() => void save()}
          disabled={!dirty || saving}
          title={saving ? '保存中…' : '保存（⌘S / Ctrl+S）'}
          aria-label="保存"
        >
          <Icon name="save" size={13} />
        </button>
      {/if}
      <!-- docx/xlsx/pages 转出来的「html」没有源码可切（源文件是 zip 二进制），不给切换 -->
      {#if preview?.kind === 'markdown' || preview?.kind === 'htmlpage' || preview?.kind === 'table'}
        <button
          class="ic"
          class:on={showSource}
          onclick={() => (showSource = !showSource)}
          title={showSource ? '看渲染' : '看源码'}
          aria-label={showSource ? '看渲染' : '看源码'}
        >
          <Icon name="code" size={14} />
        </button>
      {/if}
      <button class="ic" onclick={() => void refreshTree()} title="刷新目录" aria-label="刷新目录">
        <Icon name="refresh" size={14} />
      </button>
      <button
        class="ic"
        class:on={drawerOpen}
        onclick={() => (drawerOpen = !drawerOpen)}
        title={drawerOpen ? '收起目录' : '展开目录'}
        aria-label={drawerOpen ? '收起目录' : '展开目录'}
      >
        <!-- 同 DiffPanel：「目录」专用图标，跟右栏整体收起（`panel-right`）区分开 -->
        <Icon name="outline" size={14} />
      </button>
    </div>
  </div>

  <!-- 正文区：左内容 + 分栏条 + 右目录抽屉 -->
  <div class="fp-main">
    <!-- 左：内容。`role="document"`：这块挂了选区监听（选中 → 添加到对话），
         语义上就是个可读可选的文档区。监听只用来弹浮标、不改交互语义，
         所以关掉「非交互元素不该挂鼠标事件」这条 —— 同 `Composer.svelte` 的做法。
         ⚠️ `ondblclick` 不能省：CodeMirror 是**在 dblclick 里**才把选区扩成整词的，
         只挂 mouseup 的话双击选词永远弹不出浮标（原生 `<pre>` 没这问题）。 -->
    <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
    <div
      class="fp-body"
      role="document"
      aria-label={fileName || '文件预览'}
      bind:this={bodyEl}
      onmousedown={rememberDown}
      onmouseup={showPickAt}
      ondblclick={showPickAt}
    >
      {#if mediaSrc && mediaIsVideo}
        <!-- 本轮生视频的产物：字节同样走 `/api/runs/media`，用 `<video>` 播。 -->
        <div class="pv-av">
          {#if mediaFailed}
            <div class="fp-empty">这个视频已经不在了 · 会话的临时目录会自动清理</div>
          {:else}
            <!-- svelte-ignore a11y_media_has_caption -->
            <video controls preload="metadata" src={mediaSrc} onerror={() => (mediaFailed = true)}></video>
          {/if}
        </div>
      {:else if mediaSrc}
        <!-- 本轮工具读到 / 拍下 / 生成的图：路径可能越出工作目录，字节走 `/api/runs/media`。
             和目录里的图片用同一个 `.pv-img` 容器 —— 用户看到的仍是「工作区」。 -->
        <div class="pv-img">
          {#if mediaFailed}
            <div class="fp-empty">这张图已经不在了 · 会话的临时目录会自动清理</div>
          {:else}
            <button
              class="pv-img-btn"
              type="button"
              title="看原尺寸"
              aria-label="看原尺寸"
              onclick={() => (peek = { src: mediaSrc ?? '', label: fileName })}
            >
              <img src={mediaSrc} alt={fileName} onerror={() => (mediaFailed = true)} />
            </button>
          {/if}
        </div>
      {:else if treeErr && !currentPath}
        <div class="fp-empty err">{treeErr}</div>
      {:else if !workdir}
        <Empty icon="folder" text="这个员工没配工作目录" />
      {:else if !currentPath}
        <Empty icon="folder" text="从右侧目录里选一个文件" />
      {:else if previewLoading}
        <div class="fp-empty"><Loading /></div>
      {:else if !preview}
        <div class="fp-empty">读不到这个文件</div>
      {:else if editSrc !== null && editable}
        <!-- 可编辑（text / markdown-源码 / htmlpage-源码） -->
        <CodeEditor
          bind:this={editorRef}
          filename={fileName}
          lang={editorLang}
          text={editSrc}
          dirty={dirty}
          suspend={!active && !dirty}
          onChange={() => (dirty = true)}
          onSave={() => void save()}
        />
      {:else if preview.kind === 'markdown'}
        <div class="pv-md pj-selectable">
          {#each mdSegs as seg}
            {#if seg.kind === 'chart'}
              <div data-line={seg.anchor}><Chart spec={seg.chart} /></div>
            {:else}
              {@html seg.html}
            {/if}
          {/each}
        </div>
      {:else if preview.kind === 'html' || preview.kind === 'table'}
        <div class="pv-md pj-selectable">{@html preview.html}</div>
      {:else if preview.kind === 'rendered'}
        <!-- OfficeCLI 真渲染出来的 docx / xlsx（保真排版）。
             它是一份**完整 HTML 页面**，`<style>` 里有 `* { margin:0; padding:0 }`
             这种全局选择器 —— 直接 innerHTML 会把整个界面的边距清零，所以必须隔离。
             ⚠️ **必须带 sandbox**（2026-10-28）：文档是不受信任的第三方内容，同源 iframe
             里一行 `window.parent.__PROJECTY_TOKEN__` 就能捞走客户端令牌，然后拿令牌调
             `/api/fs` 写文件 —— 是一条完整的 RCE 链。`allow-scripts` 得保留（产物里那
             37KB 脚本负责**分页**，禁了文档会变成一长条流水），但**不给**
             `allow-same-origin` ⇒ 不透明源，读不到父页任何东西。
             代价是父页也读不到 `contentDocument`：缩放 / 选区 / 清选区全改走
             `postMessage`，对面是 `office.rs::BRIDGE_SCRIPT`（见 `bindFrame`）。 -->
        <iframe
          class="pv-html"
          title={fileName}
          sandbox="allow-scripts"
          bind:this={frameEl}
          srcdoc={preview.html}
          onload={(e) => bindFrame(e.currentTarget as HTMLIFrameElement)}
        ></iframe>
      {:else if preview.kind === 'image'}
        <div class="pv-img">
          <button
            class="pv-img-btn"
            type="button"
            title="看原尺寸"
            aria-label="看原尺寸"
            onclick={() => (peek = { src: fsRawUrl(workdir, currentPath ?? ''), label: fileName })}
          >
            <img src={fsRawUrl(workdir, currentPath)} alt={fileName} />
          </button>
        </div>
      {:else if preview.kind === 'pdf'}
        <!-- entry 有值：PDF 在 zip 容器肚子里（.pages 的 preview.pdf），raw 接口会抠出来 -->
        <iframe class="pv-pdf" src={fsRawUrl(workdir, currentPath, preview.entry)} title={fileName}
        ></iframe>
      {:else if preview.kind === 'htmlpage' && showSource}
        <!-- 截断的 HTML 源码：只读 -->
        <pre class="pv-text pj-selectable">{preview.text}</pre>
      {:else if preview.kind === 'htmlpage'}
        <!-- sandbox：脚本能跑但够不着应用的 localStorage / token -->
        <iframe class="pv-html" sandbox="allow-scripts" srcdoc={preview.text} title={fileName}
        ></iframe>
      {:else if preview.kind === 'audio'}
        <div class="pv-av">
          <audio controls preload="metadata" src={fsRawUrl(workdir, currentPath)}></audio>
        </div>
      {:else if preview.kind === 'video'}
        <div class="pv-av">
          <video controls preload="metadata" src={fsRawUrl(workdir, currentPath)}></video>
        </div>
      {:else if preview.kind === 'text'}
        <!-- 太大/截断 ⇒ 只读 -->
        <pre class="pv-text pj-selectable">{preview.text}</pre>
      {:else}
        <div class="fp-empty">{preview.note}</div>
      {/if}

      {#if pick}
        <!-- 按钮组：复制 / 添加到对话（三处共用的那一枚，见 `SelToolbar`） -->
        <SelToolbar x={pick.x} y={pick.y} copy={copySelection} add={addSelection} dismiss={() => (pick = null)} />
      {/if}
    </div>

    <!-- 分栏条（一直渲染，关着时宽 0，跟抽屉一起伸缩） -->
    <div
      class="fp-split"
      class:on={drawerOpen}
      role="separator"
      aria-orientation="vertical"
      aria-label="调整目录栏宽度"
      onpointerdown={startSideDrag}
    ></div>

    <!-- 右：目录抽屉（宽度过渡；内层钉住 sideW，收的时候被裁不是被压扁） -->
    <div class="fp-side" class:open={drawerOpen} class:dragging={sideDragging} style="width:{drawerOpen ? sideW : 0}px">
      <div class="fp-side-in" style="width:{sideW}px" bind:this={sideEl}>
        <!-- 搜索：文件名 + 内容。查询非空时，下面整块换成结果列表（不弹浮层、不抢编辑器）。 -->
        {#if workdir}
          <div class="fp-find">
            <div class="fi-box" class:on={!!searchQ.trim()}>
              <Icon name="search" size={13} />
              <input autocapitalize="off" autocorrect="off"
                bind:this={findEl}
                bind:value={searchQ}
                oninput={() => (nameOnly = false)}
                onkeydown={onFindKey}
                oncompositionstart={() => (composing = true)}
                oncompositionend={() => (composing = false)}
                type="text"
                placeholder="搜索文件和内容"
                aria-label="搜索文件和内容"
                spellcheck="false"
                autocomplete="off"
              />
              {#if searchQ}
                <button
                  class="fi-x"
                  onclick={() => {
                    searchQ = '';
                    findEl?.focus();
                  }}
                  title="清空"
                  aria-label="清空"
                >
                  <Icon name="close" size={11} />
                </button>
              {/if}
            </div>
            {#if searchQ.trim()}
              <div class="fi-meta">
                {#if searchBusy}
                  搜索中…
                {:else if searchErr}
                  <span class="err">{searchErr}</span>
                {:else}
                  {searchFiles.length} 个文件 · {hitCount} 处
                  {#if searchMs > 0}<span class="ms">· {searchMs}ms</span>{/if}
                  {#if searchTruncated}<span class="trunc">· 没列全</span>{/if}
                {/if}
              </div>
            {/if}
          </div>
        {/if}

        <!-- 目录栏粘贴落点：`tabindex` 让容器可聚焦（不然 WKWebView 里 paste 不派发到它），
             `onpaste` 只接住带文件的粘贴。搜索框在容器外，搜的时候粘文本不受影响。 -->
        <div
          class="fp-tree"
          class:pasting={pasting}
          tabindex="0"
          role="tree"
          aria-label="工作区目录，聚焦后粘贴文件即可存到选中目录"
          title="点选目录， Cmd/Ctrl+V 把文件存进去"
          onpaste={onTreePaste}
        >
          {#if searchQ.trim()}
            {#if searchErr}
              <div class="dt-empty err">{searchErr}</div>
            {:else if searchBusy && !searchFiles.length}
              <div class="dt-empty"><Loading /></div>
            {:else if !searchFiles.length}
              <div class="sr-none">
                <div>没有找到「{searchQ.trim()}」</div>
                {#if searchScanned > 0}<div class="sr-scan">扫了 {searchScanned} 个文件</div>{/if}
                {#if !nameOnly && [...searchQ.trim()].length >= 2}
                  <button class="sr-alt" onclick={() => (nameOnly = true)}>只在文件名里找</button>
                {/if}
              </div>
            {:else}
              {#each searchFiles as f (f.path)}
                <button
                  class="sr-row file"
                  class:on={activeHit === `f:${f.path}`}
                  title={f.path}
                  onclick={() => void openHit(f.path)}
                >
                  <span class="sr-ico"><Icon name="file" size={12} /></span>
                  <span class="sr-name">{f.name}</span>
                  {#if f.dir}<span class="sr-dir">{f.dir}</span>{/if}
                  {#if f.matches.length || f.more}
                    <span class="sr-count">{f.matches.length + f.more}</span>
                  {/if}
                </button>
                {#each f.matches as m (`${f.path}:${m.line}`)}
                  <button
                    class="sr-row hit"
                    class:on={activeHit === `${f.path}:${m.line}`}
                    title={`${f.path}:${m.line}`}
                    onclick={() => void openHit(f.path, m.line)}
                  >
                    <span class="sr-ln">{m.line}</span>
                    <span class="sr-text"
                      >{#each hitParts(m.text) as p}<span class:mk={p.m}>{p.s}</span>{/each}</span
                    >
                  </button>
                {/each}
                {#if f.more > 0}<div class="sr-more">还有 {f.more} 处</div>{/if}
              {/each}
            {/if}
          {:else if treeLoading && !rows.length}
            <div class="dt-empty"><Loading /></div>
          {:else if treeErr}
            <div class="dt-empty err">{treeErr}</div>
          {:else if !rows.length}
            <Empty icon="folder" text="这个目录是空的" size="sm" />
          {:else}
            {#each rows as r (`${r.e.dir ? 'd' : 'f'}:${r.e.path}`)}
              {#if r.e.dir}
                <button
                  class="row dir"
                  class:on={dropDir === r.e.path}
                  style="padding-left:{6 + r.depth * 12}px"
                  title="{r.e.path} · 点选为粘贴落点，Cmd/Ctrl+V 存文件进来"
                  draggable="true"
                  ondragstart={(e) => startDrag(e, 'file', { rel: r.e.path, name: r.e.name, isDir: true })}
                  ondragend={endDrag}
                  onclick={() => toggleDir(r.e)}
                  oncontextmenu={(e) => openCtx(e, r.e, true)}
                >
                  <span class="cv">
                    <Icon name={r.open ? 'chevron-down' : 'chevron-right'} size={12} />
                  </span>
                  <span class="nm">{r.e.name}</span>
                </button>
              {:else}
                <button
                  class="row file"
                  class:on={currentPath === r.e.path}
                  style="padding-left:{18 + r.depth * 12}px"
                  title="{r.e.path} · 拖到输入框可引用，右键有操作"
                  draggable="true"
                  ondragstart={(e) => startDrag(e, 'file', { rel: r.e.path, name: r.e.name, isDir: false })}
                  ondragend={endDrag}
                  onclick={() => void openFile(r.e)}
                  oncontextmenu={(e) => openCtx(e, r.e, false)}
                >
                  <span class="nm">{r.e.name}</span>
                  <span class="sz">{sizeText(r.e.size)}</span>
                </button>
              {/if}
            {/each}
          {/if}
        </div>
      </div>
    </div>
  </div>
</div>

<!-- 右键菜单 -->
{#if ctx}
  <div class="ctx-menu" style="left:{Math.min(ctx.x + 2, (typeof window !== 'undefined' ? window.innerWidth : 400) - 176)}px;top:{Math.min(ctx.y + 2, (typeof window !== 'undefined' ? window.innerHeight : 600) - 236)}px" role="menu">
    {#if ctx.isDir}
      <button class="ctx-item" role="menuitem" onclick={() => ctxAct('newfile')}><Icon name="plus" size={12} /><span>新建文件…</span></button>
      <button class="ctx-item" role="menuitem" onclick={() => ctxAct('newdir')}><Icon name="folder" size={12} /><span>新建文件夹…</span></button>
      <button class="ctx-item" role="menuitem" onclick={() => ctxAct('reveal')}><Icon name="reveal" size={12} /><span>在 Finder 中显示</span></button>
      <div class="ctx-sep"></div>
      <button class="ctx-item" role="menuitem" onclick={() => ctxAct('chat')}><Icon name="code" size={12} /><span>添加到对话</span></button>
      <div class="ctx-sep"></div>
      <button class="ctx-item" role="menuitem" onclick={() => ctxAct('copy')}><Icon name="copy" size={12} /><span>复制路径</span></button>
      <button class="ctx-item" role="menuitem" onclick={() => ctxAct('rename')}><Icon name="edit" size={12} /><span>重命名</span></button>
      <div class="ctx-sep"></div>
      <button class="ctx-item danger" role="menuitem" onclick={() => ctxAct('del')}><Icon name="delete" size={12} /><span>删除</span></button>
    {:else}
      <button class="ctx-item" role="menuitem" onclick={() => ctxAct('reveal')}><Icon name="reveal" size={12} /><span>在 Finder 中显示</span></button>
      <button class="ctx-item" role="menuitem" onclick={() => ctxAct('chat')}><Icon name="code" size={12} /><span>添加到对话</span></button>
      <button class="ctx-item" role="menuitem" onclick={() => ctxAct('newtab')}><Icon name="external" size={12} /><span>在新标签页中打开</span></button>
      <div class="ctx-sep"></div>
      <button class="ctx-item" role="menuitem" onclick={() => ctxAct('copy')}><Icon name="copy" size={12} /><span>复制路径</span></button>
      <button class="ctx-item" role="menuitem" onclick={() => ctxAct('rename')}><Icon name="edit" size={12} /><span>重命名</span></button>
      <div class="ctx-sep"></div>
      <button class="ctx-item danger" role="menuitem" onclick={() => ctxAct('del')}><Icon name="delete" size={12} /><span>删除</span></button>
    {/if}
  </div>
{/if}

<!-- 图太大、右栏太窄时看原尺寸。入口在**右栏里**，不是对话流里的第二套预览。 -->
{#if peek}
  <ImagePeek src={peek.src} label={peek.label} onclose={() => (peek = null)} />
{/if}

<style>
  .fp {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
  }

  /* ── 头部 ── */
  .fp-head {
    flex: 0 0 auto;
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 3px 8px 3px 12px;
    border-bottom: 1px solid var(--color-border-weak);
  }
  .fp-sum {
    flex: 1 1 auto;
    min-width: 0;
    font-size: 11.5px;
    display: flex;
    gap: 6px;
    align-items: baseline;
    overflow: hidden;
  }
  .fp-sum .n {
    color: var(--color-text);
    font-weight: 600;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .fp-sum .lang {
    flex: 0 0 auto;
    font-family: var(--font-mono);
    font-size: 10px;
    color: var(--color-text-muted);
    opacity: 0.8;
  }
  .fp-sum .none {
    color: var(--color-text-muted);
  }

  .fp-actions {
    display: flex;
    align-items: center;
    gap: 2px;
  }
  .ic {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 24px;
    height: 24px;
    padding: 0;
    border: none;
    border-radius: 5px;
    background: transparent;
    color: var(--color-text-muted);
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .ic:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .ic.on {
    color: var(--color-text);
    background: var(--color-surface-raised);
  }
  .ic:disabled {
    opacity: 0.4;
    cursor: default;
  }
  .ic:disabled:hover {
    background: transparent;
    color: var(--color-text-muted);
  }

  /* ── 正文区 ── */
  .fp-main {
    position: relative;
    flex: 1;
    display: flex;
    min-height: 0;
    overflow: hidden;
  }
  .fp-body {
    position: relative; /* 「添加到对话」浮标的定位父级 */
    flex: 1 1 auto;
    min-width: 0;
    min-height: 0;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }
  /* 选中后浮出来的按钮组在 `SelToolbar.svelte`（三处共用一份，样式也在那儿） */
  .fp-empty {
    flex: 1;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 8px;
    padding: 24px;
    font-size: 12px;
    color: var(--color-text-muted);
    text-align: center;
  }
    .fp-empty.err {
    color: var(--color-danger);
  }

  /* ── 目录栏（跟 DiffPanel 同一套）── */
  .fp-split {
    flex: 0 0 auto;
    width: 0;
    position: relative;
    z-index: 2;
    cursor: col-resize;
    transition: width var(--motion-base) var(--ease-in-out);
    /* ⚠️ `no-drag`：mac 桌面窗口（无系统标题栏）整个 webview 都会被系统当窗口拖拽区，
       不标的话按住这条会先被系统抢走（拖整个窗口），pointer capture 拦不到。 */
    -webkit-app-region: no-drag;
    app-region: no-drag;
  }
  .fp-split.on {
    width: 7px;
  }
  .fp-split::after {
    content: '';
    position: absolute;
    top: 0;
    bottom: 0;
    left: 3px;
    width: 1px;
    background: var(--color-border-weak);
    transition: background var(--transition-fast), width var(--transition-fast);
  }
  .fp-split:hover::after {
    left: 2px;
    width: 2px;
    background: var(--color-primary);
  }

  .fp-side {
    flex: 0 0 auto;
    display: flex;
    flex-direction: column;
    min-height: 0;
    overflow: hidden;
    /* 目录栏比内容区沉一档,别跟右侧文件预览共用底色靠分割线硬分(2026-10-21) */
    background: var(--color-surface-aside);
    transition: width var(--motion-base) var(--ease-in-out);
  }
  /* 拖拽中关过渡：宽度跟着鼠标走，不被 200ms 过渡拖成一顿一顿 */
  .fp-side.dragging {
    transition: none;
  }
  .fp-side-in {
    display: flex;
    flex-direction: column;
    min-height: 0;
    height: 100%;
    flex: 0 0 auto;
  }

  /* ── 树 ── */
  .fp-tree {
    flex: 1;
    overflow: auto;
    padding: 4px 6px 12px;
    font-size: 11.5px;
  }
  .dt-empty {
    padding: 8px;
    font-size: 11px;
    color: var(--color-text-muted);
  }
  .dt-empty.err {
    color: var(--color-danger);
  }

  /* ── 搜索（侧栏顶部） ── */
  .fp-find {
    flex: 0 0 auto;
    padding: 8px 8px 4px;
    border-bottom: 1px solid var(--color-border-weak);
  }
  .fi-box {
    display: flex;
    align-items: center;
    gap: 6px;
    height: 28px;
    padding: 0 8px;
    border: 1px solid transparent;
    border-radius: var(--radius-md);
    background: var(--color-bg);
    color: var(--color-text-muted);
  }
  .fi-box:focus-within {
    border-color: var(--color-primary);
    color: var(--color-text-secondary);
  }
  /* 全局 input 有底色/边框/内阴影，这里只要一条干净的输入线 */
  .fi-box input {
    flex: 1;
    min-width: 0;
    padding: 0;
    border: 0;
    border-radius: 0;
    background: transparent;
    box-shadow: none;
    font-size: 11.5px;
    color: var(--color-text);
  }
  .fi-box input:focus,
  .fi-box input:focus-visible {
    border-color: transparent;
    outline: none;
    box-shadow: none;
  }
  .fi-x {
    display: flex;
    align-items: center;
    justify-content: center;
    width: 16px;
    height: 16px;
    padding: 0;
    border: 0;
    border-radius: 50%;
    background: transparent;
    color: var(--color-text-muted);
    cursor: pointer;
  }
  .fi-x:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .fi-meta {
    display: flex;
    align-items: center;
    gap: 4px;
    padding: 5px 2px 2px;
    font-size: 10.5px;
    color: var(--color-text-muted);
    font-variant-numeric: tabular-nums;
  }
  .fi-meta .err {
    color: var(--color-danger);
  }
  .fi-meta .trunc {
    opacity: 0.75;
  }
  /* 耗时是诊断信息，不该跟命中数抢注意力 */
  .fi-meta .ms {
    opacity: 0.55;
  }

  /* ── 搜索结果：按文件分组 ── */
  .sr-row {
    display: flex;
    align-items: center;
    gap: 5px;
    width: 100%;
    padding: 3px 6px;
    border: 0;
    border-radius: 4px;
    background: transparent;
    color: var(--color-text-secondary);
    font-size: 11.5px;
    text-align: left;
    cursor: pointer;
  }
  .sr-row:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .sr-row.on {
    background: var(--color-hover);
    color: var(--color-text);
    box-shadow: inset 2px 0 0 var(--color-primary);
  }
  .sr-row.file {
    margin-top: 2px;
    font-weight: 500;
  }
  .sr-ico {
    display: inline-flex;
    flex: 0 0 auto;
    color: var(--color-text-muted);
  }
  .sr-name {
    flex: 0 1 auto;
    min-width: 0;
    overflow: hidden;
    white-space: nowrap;
    text-overflow: ellipsis;
  }
  .sr-dir {
    flex: 1 1 auto;
    min-width: 0;
    overflow: hidden;
    white-space: nowrap;
    text-overflow: ellipsis;
    font-size: 10.5px;
    color: var(--color-text-muted);
  }
  .sr-count {
    flex: 0 0 auto;
    margin-left: auto;
    font-size: 10px;
    color: var(--color-text-muted);
    font-variant-numeric: tabular-nums;
  }
  .sr-row.hit {
    align-items: flex-start;
    padding-left: 10px;
  }
  .sr-ln {
    flex: 0 0 auto;
    min-width: 24px;
    padding-top: 1px;
    text-align: right;
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    font-size: 10px;
    color: var(--color-text-muted);
    font-variant-numeric: tabular-nums;
  }
  /* 侧栏只有两百来像素：单行截断基本看不到命中上下文，给两行的余量。 */
  .sr-text {
    display: -webkit-box;
    flex: 1;
    min-width: 0;
    overflow: hidden;
    white-space: pre-wrap;
    word-break: break-word;
    -webkit-box-orient: vertical;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    font-size: 10.5px;
    line-height: 1.5;
  }
  .sr-text .mk {
    border-radius: 2px;
    background: var(--color-primary-soft);
    color: var(--color-primary-strong);
    font-weight: 600;
  }
  .sr-more {
    padding: 1px 6px 4px 40px;
    font-size: 10px;
    color: var(--color-text-muted);
  }
  .sr-none {
    padding: 10px 8px;
    font-size: 11px;
    line-height: 1.7;
    color: var(--color-text-muted);
  }
  .sr-scan {
    font-size: 10.5px;
    opacity: 0.75;
  }
  .sr-alt {
    display: inline-block;
    margin-top: 4px;
    padding: 0;
    border: 0;
    background: transparent;
    color: var(--color-primary-strong);
    font-size: 11px;
    cursor: pointer;
  }
  .sr-alt:hover {
    text-decoration: underline;
  }
  .row {
    display: flex;
    align-items: center;
    gap: 4px;
    width: 100%;
    padding: 2px 6px;
    border: none;
    border-radius: 4px;
    background: transparent;
    font-size: 11.5px;
    text-align: left;
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .row.dir {
    color: var(--color-text-muted);
  }
  .row.dir:hover {
    background: var(--color-hover);
    color: var(--color-text-secondary);
  }
  /* 粘贴落点：跟选中文件同系的亮底 + 主色名，明确「粘贴会写进这一行」。 */
  .row.dir.on {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .row.dir.on .cv,
  .row.dir.on .nm {
    color: var(--color-primary);
  }
  .row.file {
    color: var(--color-text-secondary);
  }
  .row.file:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  /* 目录栏底色换成 aside(沉)了,选中项用 hover 同系的亮一档浮起,跟整条 aside 拉开 */
  .row.file.on {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .cv {
    display: inline-flex;
    flex: 0 0 auto;
    color: var(--color-text-muted);
  }
  .nm {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .sz {
    flex: 0 0 auto;
    font-family: var(--font-mono);
    font-size: 10px;
    color: var(--color-text-muted);
    opacity: 0.8;
  }

  /* ── 预览 ── */
  .pv-text {
    flex: 1;
    min-height: 0;
    margin: 0;
    padding: 4px 10px 20px;
    overflow: auto;
    font-family: var(--font-mono);
    font-size: 11.5px;
    line-height: 1.55;
    color: var(--color-text-secondary);
    white-space: pre;
  }

  .pv-md {
    flex: 1;
    min-height: 0;
    overflow: auto;
    padding: 4px 12px 20px;
    font-size: 12.5px;
    line-height: 1.65;
    color: var(--color-text);
    word-break: break-word;
  }
  /* 后端 `md_to_html_anchored` 给每个顶层块包了 `<div data-line="N">`（选中时靠它反查
     源文件行号）。`display: contents` ⇒ 这层包装对排版完全透明，下面那些间距照旧。 */
  .pv-md :global([data-line]) {
    display: contents;
  }
  .pv-md :global(p) {
    margin: 0 0 8px;
  }
  .pv-md :global(p:last-child) {
    margin-bottom: 0;
  }
  .pv-md :global(h1),
  .pv-md :global(h2),
  .pv-md :global(h3) {
    margin: 14px 0 6px;
    font-weight: 600;
    line-height: 1.3;
  }
  .pv-md :global(h1) {
    font-size: 16px;
  }
  .pv-md :global(h2) {
    font-size: 14px;
  }
  .pv-md :global(h3) {
    font-size: 13px;
  }
  .pv-md :global(code) {
    padding: 1px 4px;
    background: var(--color-surface-sunken);
    border-radius: 3px;
    font-family: var(--font-mono);
    font-size: 11.5px;
  }
  .pv-md :global(pre) {
    margin: 8px 0;
    padding: 8px 10px;
    background: var(--color-surface-sunken);
    border: 1px solid var(--color-border-weak);
    border-radius: 5px;
    overflow-x: auto;
  }
  .pv-md :global(pre code) {
    padding: 0;
    background: none;
    font-size: 11.5px;
    line-height: 1.5;
  }
  .pv-md :global(ul),
  .pv-md :global(ol) {
    margin: 0 0 8px;
    padding-left: 20px;
  }
  .pv-md :global(a) {
    color: var(--color-primary);
    text-decoration: underline;
  }
  .pv-md :global(.fs-note) {
    margin: 6px 0 0;
    font-size: 11px;
    color: var(--color-text-muted);
  }
  .pv-md :global(table) {
    border-collapse: collapse;
    font-size: 11.5px;
    margin: 8px 0;
  }
  /* CSV / xlsx 回落版的表格（带 `data-sheet` 锚）：单元格一律不折行，宽了就横向滚。
     ⚠️ 不这样会很难看：7 列挤进 420px 时「SO-2026-1001」会被 `word-break: break-word`
     从数字中间断成三行。markdown 表格不在此列 —— 那里的格子可能是整段话，得能折。 */
  .pv-md :global(table[data-sheet]) {
    white-space: nowrap;
  }
  .pv-md :global(th),
  .pv-md :global(td) {
    border: 1px solid var(--color-border-weak);
    padding: 4px 8px;
  }
  .pv-md :global(blockquote) {
    margin: 8px 0;
    padding-left: 10px;
    border-left: 2px solid var(--color-border-strong);
    color: var(--color-text-secondary);
  }

  .pv-img {
    flex: 1;
    min-height: 0;
    overflow: auto;
    display: flex;
    align-items: flex-start;
    justify-content: center;
    padding: 8px;
  }
  /* 包着图的按钮：只做「点一下看原尺寸」，不摆工具栏、不换成第二种容器。 */
  .pv-img-btn {
    display: block;
    max-width: 100%;
    padding: 0;
    border: 0;
    border-radius: 4px;
    background: none;
    line-height: 0;
    cursor: zoom-in;
  }
  .pv-img-btn:focus-visible {
    outline: none;
    box-shadow: var(--color-focus-ring);
  }
  .pv-img img {
    max-width: 100%;
    height: auto;
    border-radius: 4px;
  }

  .pv-pdf {
    flex: 1;
    min-height: 0;
    width: 100%;
    border: none;
    background: var(--color-surface-sunken);
  }

  /* HTML 渲染：白底（独立 HTML 文件默认按白底写，跟随深色主题反而看不清） */
  .pv-html {
    flex: 1;
    min-height: 0;
    width: 100%;
    border: none;
    background: #fff;
  }

  .pv-av {
    flex: 1;
    min-height: 0;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 16px;
    background: var(--color-surface-sunken);
  }
  .pv-av audio {
    width: min(420px, 90%);
  }
  .pv-av video {
    max-width: 100%;
    max-height: 100%;
    background: #000;
  }

  /* ── 右键菜单 ── */
  .ctx-menu {
    position: fixed;
    z-index: 1650;
    display: flex;
    flex-direction: column;
    min-width: 168px;
    padding: 4px;
    background: var(--color-surface-raised);
    border-radius: 8px;
    box-shadow: var(--shadow-popover);
  }
  .ctx-item {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 100%;
    padding: 5px 8px;
    border: none;
    border-radius: 5px;
    background: transparent;
    color: var(--color-text-secondary);
    font-size: 12px;
    text-align: left;
    cursor: pointer;
  }
  .ctx-item:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .ctx-item.danger {
    color: var(--color-danger);
  }
  .ctx-item.danger:hover {
    background: rgba(235, 87, 87, 0.12);
    color: var(--color-danger);
  }
  .ctx-sep {
    height: 1px;
    margin: 4px 6px;
    background: var(--color-border-weak);
  }
</style>
