// 输入框「引用 chip」的纯逻辑：任务 / 文件 / 目录 / 图片 / 待处理消息 / 页面元素 / 控制台 / 终端 / 文档片段 / 对话引用。
//
// 口径**照抄旧 `page.html` 的 `wbChatText`**（别在这儿另起一套；落地在 `Composer.buildFromDom`）：
//   · 文件 / 目录 chip → 提示词里换成它的**相对工作目录**路径；
//   · 任务 chip       → 换成「任务 KEY（标题）」—— 模型有Projecty MCP，会自己 get_task；
//   · 图片 chip       → 换成路径（内置助手另外走 `images[]`，真送进模型，read_file 拒读二进制）；
//   · 待处理消息 chip → 换成那一行摘要（没有 task_key 的通知就只能带这句话）；
//   · 页面元素 / 控制台 / 终端 / 文档片段 / 对话引用 → 正文只留一行短引用，完整内容附录在提示词末尾。
//
// ⚠️ 占位符长这样：`[终端 1]`、`[终端 2]` —— 同类同一个字 + 按出现顺序编号，第 N 个 ↔ 第 N 枚
//    chip。它**不是**手打进草稿的：草稿文字在 contenteditable 里，chip 是里面的一颗胶囊，
//    占位符由 `Composer.extractText` 按 DOM 顺序现数出来（删掉胶囊 = 删掉占位符，不会留下孤儿）。
//    类别字只有 `CHIP_KINDS` 一份，怎么写、怎么认回来都从它派生（`chipCn` / `placeholderRe`）。

import { api, type MyTask, type FsEntry, type ProjectOverview, type SkillInfo, type WikiSearchHit, type WikiHome, type WikiHomeDoc } from '$lib/api/client';
import type { PickedElement, ConsoleEntry, RunChip } from '$lib/api/types';
import { chat } from '$lib/stores/chat.svelte';
import { toast } from '$lib/toast.svelte';

export type ChipKind =
  | 'task'
  | 'project'
  | 'file'
  | 'dir'
  | 'image'
  | 'msg'
  | 'el'
  | 'console'
  | 'term'
  | 'skill'
  | 'doc'
  | 'wiki'
  | 'quote';

/// 右栏内置浏览器里「选取元素」抓到的盒子。探针在 `agentd/assets/browser-probe.js`，
/// 字段名两边要一致（探针是纯 JS，没有类型检查兜底）。
/// ⚠️ 定义在 `api/types`：历史记录里的 `RunChip.el` 也要存它。这里只做转出。
export type { PickedElement, ConsoleEntry } from '$lib/api/types';

export interface Chip {
  id: string;
  kind: ChipKind;
  /// 显示名（文件名 / 任务标题 / 项目名 / 通知摘要）
  label: string;
  /// 相对工作目录的路径（file / dir / image）
  rel?: string;
  /// 任务 KEY（task）
  taskKey?: string;
  /// 任务标题（task）
  title?: string;
  /// 项目 KEY（project）
  projectKey?: string;
  /// 字节数（hover 预览里显示「大小」；拿不到就不显示那一行）
  size?: number;
  /// 选中的页面元素（el）
  el?: PickedElement;
  /// 页面控制台报错（console）
  logs?: ConsoleEntry[];
  /// 选中的原文（term / doc / quote）—— 终端、文件预览、对话记录三处选区都走这个字段；
  /// term 那份已经是去掉 ANSI 的纯文本
  text?: string;
  /// 选中片段在**源文件**里的起止行（doc，1 起）。渲染出来的 markdown 靠后端塞的
  /// `data-line` 反查，纯文本靠字符偏移数换行 —— 见 `FilePanel.svelte`
  lines?: [number, number];
  /// 文档里的**非行号**定位（doc）：docx「第 7 段」「表 1 · 第 2 行第 3 列」、
  /// xlsx「Sheet1 · B3」。有它就优先用它，`lines` 不用（Office 文档没有「行」这回事）
  at?: string;
  /// OfficeCLI 的**精确段落路径**（doc）：pptx 渲染页的 `data-path` 只到形状 / 组合，
  /// 段落路径得让后端用 `query paragraph` 换出来（见 `ui.rs::office_locate`）。
  /// 模型拿到它就能只改选中的那一段，而不是重写整页。
  anchor?: string;
  /// 选区跨段时的末段路径（同段 / 不知道时为空）
  anchorEnd?: string;
  /// 技能名（skill）—— `read_skill` 的入参
  skill?: string;
  /// 知识库文档 UUID（wiki）—— `wiki_edit_content` 的 wiki_id；
  /// 选中片段靠它让 AI 知道改哪篇，不靠文件名。
  wikiId?: string;
}

let seq = 0;

export const chips = $state<{ items: Chip[] }>({ items: [] });

/// 拖拽兜底缓存：`dataTransfer.getData` 在部分浏览器 drop 时读不到自定义 MIME。
/// 拖源写这里（`startDrag`），落点读这里。模块级单例 —— 同一时刻只有一次拖拽。
export const dragCache = $state<{ payload: unknown }>({ payload: null });

/// 自家拖拽的 MIME 表 —— 拖源写、落点认，一处定义别两边硬编码。
export const DRAG_MIME = {
  task: 'application/x-projecty-task',
  file: 'application/x-projecty-file',
  notif: 'application/x-projecty-notif',
  wiki: 'application/x-projecty-wiki'
} as const;

export type DragKind = keyof typeof DRAG_MIME;

/// 拖源在 `dragstart` 里调：写 dataTransfer + 缓存兜底。
export function startDrag(
  e: DragEvent,
  type: DragKind,
  payload: Record<string, unknown>
) {
  dragCache.payload = { type, ...payload };
  try {
    e.dataTransfer?.setData(DRAG_MIME[type], JSON.stringify(payload));
    if (e.dataTransfer) e.dataTransfer.effectAllowed = 'copy';
  } catch {
    /* 有些环境不让 setData 自定义类型，还有缓存兜底 */
  }
  // ── 拖影 ──
  // 浏览器默认抓**源元素**的快照当拖影：半透明、鼠标还钉在拖影左上角（2026-11-16 用户报）。
  // 以前改成 `setDragImage(克隆的 DOM)`，又连着踩两个坑：脱离 flex 后宽度不对（11-18），
  // 以及在 Retina / WKWebView 下 **setDragImage 按 1x 快照 ⇒ 文字发虚**（11-24 用户报）。
  // 快照这条路走不通了：原生拖影换成 1×1 透明图，真正跟着鼠标的是**一份活的 DOM**，
  // 它在视口内按设备像素比渲染，文字跟列表里一样清楚。样式仍克隆源条目，观感不变。
  try {
    const dt = e.dataTransfer;
    const src = e.currentTarget as HTMLElement | null;
    if (dt && src) {
      const rect = src.getBoundingClientRect();
      if (rect.width > 0 && rect.height > 0) {
        // 1×1 透明 GIF：必须真的 decode 完，data URL 在 Chrome / WKWebView 都是同步的。
        if (!blankDragImg) {
          blankDragImg = new Image();
          blankDragImg.src =
            'data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==';
        }
        dt.setDragImage(blankDragImg, 0, 0);

        const clone = src.cloneNode(true) as HTMLElement;
        clone.setAttribute('aria-hidden', 'true');
        // 静态化：去掉交互（按钮 / 开关在拖影里不该有任何反应），去变换防 hover 残留
        clone.style.pointerEvents = 'none';
        clone.style.transform = 'none';
        clone.style.margin = '0';
        // 源条目自身是透明的（底色由面板 / 列表容器提供）—— 直接拖会把文字叠在
        // 对话内容上（2026-11-16 用户报）。给克隆垫一层不透明底 + 圆角 + 阴影，
        // 样式不变、只是一张悬浮卡。
        clone.style.background = 'var(--color-surface-raised)';
        clone.style.borderRadius = '8px';
        clone.style.boxShadow = '0 4px 14px rgb(0 0 0 / 0.18)';
        const ghost = document.createElement('div');
        // ⚠️ 别给 ghost 上 transform：那会让它自己变成合成层，文字又糊回去。
        // left/top 按 dragover 的 clientX/Y 直接定位，代价是一次极小范围的重排。
        ghost.style.cssText =
          'position:fixed;left:0;top:0;z-index:2147483647;pointer-events:none;';
        ghost.appendChild(clone);
        document.body.appendChild(ghost);
        dragGhost = ghost;
        if (!ghostListenersOn) {
          // capture：即使落点自己 stopPropagation，也先更新位置；只改位置，不拦截事件。
          document.addEventListener('dragover', followDragGhost, true);
          document.addEventListener('dragend', removeDragGhost, true);
          document.addEventListener('drop', removeDragGhost, true);
          ghostListenersOn = true;
        }
        followDragGhost(e);
      }
    }
  } catch {
    /* 拖影造不出来就用默认快照 */
  }
}

let dragGhost: HTMLElement | null = null;
let blankDragImg: HTMLImageElement | null = null;
let ghostListenersOn = false;

/// 跟随光标：以克隆的**实际渲染尺寸**居中，不能用源元素的 rect —— 文档标题是 `flex:1`
/// 撑满整行的 `<span>`，源 rect 宽几百 px，克隆脱离 flex 后只剩文字那点宽（11-18 用户报）。
function followDragGhost(e: DragEvent) {
  const g = dragGhost;
  if (!g) return;
  g.style.left = `${Math.round(e.clientX - g.offsetWidth / 2)}px`;
  g.style.top = `${Math.round(e.clientY - g.offsetHeight / 2)}px`;
}

function removeDragGhost() {
  if (!ghostListenersOn) return;
  document.removeEventListener('dragover', followDragGhost, true);
  document.removeEventListener('dragend', removeDragGhost, true);
  document.removeEventListener('drop', removeDragGhost, true);
  ghostListenersOn = false;
  dragGhost?.remove();
  dragGhost = null;
}

/** chip 类别 ↔ 草稿里那个中文字（`[终端 3]` 里那两个字）。
 *
 * ⚠️ **这是唯一一份**：占位符怎么数（`Composer.extractText`）、怎么认回来
 *    （`Composer.buildFromDom`、气泡回显 `ChatPanel.displayParts`）都从这里派生。
 *    原先各处各写一份字符串，加一类要改五处，还漏过 —— `chips` 里那个平行实现的
 *    提示词拼装函数就是这么烂掉的（它只认 `[终端]`，认不了实际在用的 `[终端 3]`）。
 *
 * ⚠️ 每一项都得是 ChipKind，加一类只改这一份；`file` 放最后 —— 它是「认不出类别」的
 *    兜底（老记录里的裸路径 chip）。
 */
export const CHIP_KINDS = [
  { kind: 'task', cn: '任务' },
  { kind: 'project', cn: '项目' },
  { kind: 'dir', cn: '目录' },
  { kind: 'image', cn: '图片' },
  { kind: 'msg', cn: '消息' },
  { kind: 'el', cn: '元素' },
  { kind: 'console', cn: '控制台' },
  { kind: 'term', cn: '终端' },
  { kind: 'skill', cn: '技能' },
  { kind: 'doc', cn: '文档' },
  { kind: 'wiki', cn: '知识库' },
  { kind: 'quote', cn: '引用' },
  { kind: 'file', cn: '文件' }
] as const satisfies { kind: ChipKind; cn: string }[];

/** 这一类在草稿里的占位符名字：`[终端 3]` 里那两个字。 */
export function chipCn(kind: ChipKind): string {
  return CHIP_KINDS.find((k) => k.kind === kind)?.cn ?? '文件';
}

/** 认一个中文类别名 ⇒ `ChipKind`；不是我们的字 ⇒ null。 */
export function chipKindOfCn(cn: string): ChipKind | null {
  return CHIP_KINDS.find((k) => k.cn === cn)?.kind ?? null;
}

/** 占位符正则 `\[([任务|…])\s*(\d+)?\]`（带 `g`；每次调用给新对象，`lastIndex` 不会被上一次用坏）。 */
export function placeholderRe(): RegExp {
  return new RegExp(`\\[(${CHIP_KINDS.map((k) => k.cn).join('|')})(?:\\s*(\\d+))?\\]`, 'g');
}

/** 一枚「选中元素」在提示词里的结构化描述。 */
export function elementBlock(c: Chip): string {
  const e = c.el;
  if (!e) return `[元素] ${c.label}`;
  const lines = [`[元素] ${c.label}`];
  if (e.url) lines.push(`页面: ${e.url}`);
  if (e.selector) lines.push(`选择器: ${e.selector}`);
  const r = e.rect;
  if (r) {
    const vp = r.vw && r.vh ? `（视口 ${r.vw}×${r.vh}）` : '';
    lines.push(`位置: ${r.x},${r.y} ${r.w}×${r.h}${vp}`);
  }
  if (e.text) lines.push(`文本: ${e.text}`);
  const attrs = e.attrs ? Object.entries(e.attrs) : [];
  if (attrs.length) lines.push(`属性: ${attrs.map(([k, v]) => `${k}="${v}"`).join(' ')}`);
  const styles = e.styles ? Object.entries(e.styles) : [];
  if (styles.length) lines.push(`样式: ${styles.map(([k, v]) => `${k}=${v}`).join('; ')}`);
  if (e.ancestors?.length) lines.push(`祖先: ${e.ancestors.join(' > ')}`);
  if (e.html) lines.push(`HTML: ${e.html}`);
  if (e.src_hint) lines.push(`源码线索: ${e.src_hint}`);
  return lines.join('\n');
}

/** 一组「选中元素」的提示词附录：整段追加在用户原话后面，不打断正文。 */
export function elementsSection(list: Chip[]): string {
  const blocks = list.filter((c) => c.kind === 'el').map(elementBlock);
  if (!blocks.length) return '';
  return ['以下是我在右侧内置浏览器里选中的页面元素：', ...blocks].join('\n\n');
}

/** 一枚「控制台报错」在提示词里的结构化描述。 */
export function consoleBlock(c: Chip): string {
  const list = c.logs ?? [];
  if (!list.length) return `[控制台] ${c.label}（没有报错）`;
  // chip 标签本身就是「控制台 · N 条报错」，别再拼一遍
  const title = c.label.startsWith('控制台') ? '' : ` ${c.label}`;
  const lines = [`[控制台]${title}`];
  list.forEach((e, i) => {
    const times = e.count && e.count > 1 ? ` ×${e.count}` : '';
    lines.push(`${i + 1}. ${e.level || 'error'}${times}: ${e.text}`);
    if (e.src) lines.push(`   位置: ${e.src}`);
    if (e.stack) lines.push(`   栈: ${e.stack}`);
  });
  return lines.join('\n');
}

/** 一组「控制台报错」的提示词附录。 */
export function consoleSection(list: Chip[]): string {
  const blocks = list.filter((c) => c.kind === 'console').map(consoleBlock);
  if (!blocks.length) return '';
  return ['以下是右侧内置浏览器页面控制台里的报错（多半需要修）：', ...blocks].join('\n\n');
}

/** 「一行标题 + 一段原文」在提示词里的样子：整段用代码块包起来，保留换行和对齐。
 *  终端输出 / 对话引用 / 文档片段共用这一份，差别只在标题那一行。 */
function textBlock(head: string, body: string): string {
  const t = (body ?? '').replace(/\s+$/, '');
  if (!t) return head;
  // 原文里可能自带 ``` （选中的正好是代码块）—— 换更长的围栏，别把块提前截断
  const fence = t.includes('```') ? '````' : '```';
  return `${head}\n${fence}\n${t}\n${fence}`;
}

/** 一枚「终端选中内容」在提示词里的描述。 */
export function termBlock(c: Chip): string {
  return textBlock(`[终端] ${c.label}`, c.text ?? '');
}

/** 一组「终端选中内容」的提示词附录。 */
export function termSection(list: Chip[]): string {
  const blocks = list.filter((c) => c.kind === 'term').map(termBlock);
  if (!blocks.length) return '';
  return ['以下是我在右侧终端里选中的输出：', ...blocks].join('\n\n');
}

/** 一枚「对话记录里选中的内容」在提示词里的描述。 */
export function quoteBlock(c: Chip): string {
  return textBlock(`[引用] ${c.label}`, c.text ?? '');
}

/** 一组「对话记录选中内容」的提示词附录。 */
export function quoteSection(list: Chip[]): string {
  const blocks = list.filter((c) => c.kind === 'quote').map(quoteBlock);
  if (!blocks.length) return '';
  return ['以下这段是我们之前的对话内容，我选中了它：', ...blocks].join('\n\n');
}

/** 「notes.md 第 12-18 行」—— 正文占位符、文末附录和悬停预览都用这一份，别各处各拼一遍。 */
export function docWhere(c: {
  rel?: string | null;
  label: string;
  at?: string | null;
  lines?: [number, number] | null;
}): string {
  const name = c.rel ?? c.label;
  if (c.at) return `${name} ${c.at}`;
  const [a, b] = c.lines ?? [];
  if (!a) return name;
  return b && b !== a ? `${name} 第 ${a}-${b} 行` : `${name} 第 ${a} 行`;
}

/** 一枚「文件预览里选中的片段」在提示词里的描述。
 *
 * ⚠️ 行号必须带上：用户选这一段就是为了让 agent **改这几个字**，只给原文的话模型
 *    得自己去文件里搜，遇到重复段落就改错地方（2026-10-26 定的口径）。
 *
 * ⚠️ pptx 还要带上 `anchor`（OfficeCLI 的段落路径）：渲染页里只有「第 N 页」，
 *    模型拿不到段落坐标时会整页重写（2026-10-27 用户报「选第四页某一段，结果
 *    整页都被改了」）。 */
export function docBlock(c: Chip): string {
  const head = `[文档] ${docWhere(c)}`;
  const where = c.anchor
    ? `${head}\n定位: ${c.anchor}${c.anchorEnd && c.anchorEnd !== c.anchor ? ` 至 ${c.anchorEnd}` : ''}`
    : head;
  return textBlock(where, c.text ?? '');
}

/** 一组「文件预览选中片段」的提示词附录。 */
export function docSection(list: Chip[]): string {
  const docs = list.filter((c) => c.kind === 'doc');
  const blocks = docs.map(docBlock);
  if (!blocks.length) return '';
  const notes: string[] = [];
  if (docs.some((c) => c.lines)) {
    notes.push('行号是源文件里的行');
    // 这半句不是废话：markdown 预览里选中 `**加粗**` 拿到的是「加粗」，
    // 直接当 `edit_file` 的 old_string 会搜不到 —— 先按行号读源文件核对。
    notes.push('在 markdown 渲染视图里选中的文字可能少了 `**` 这类标记，按行号去源文件核对');
  }
  if (docs.some((c) => c.at)) {
    notes.push('段号 / 单元格地址是文档里的位置');
    // CSV / TSV 也有单元格地址，但它是**纯文本**，跟 Office 那套完全不是一条路
    // —— 不说清楚，模型会拿 `office` 工具去改一个 csv，然后失败。
    const plainTable = (c: Chip) => /\.(csv|tsv)$/i.test(c.rel ?? '');
    const at = docs.filter((c) => c.at);
    if (at.some((c) => !plainTable(c))) {
      // 提前说清楚，别让模型拿 write_file 去硬写（那会把 zip 容器写坏，`write_file` 也会拒）。
      // 改文档走 OfficeCLI（工具名以 `office` 开头）；没装时模型看不到那些工具。
      notes.push('改 Word / Excel / PPT 要用 `office` 那组工具，别用 write_file（会把文件写坏）');
    }
    if (at.some(plainTable)) {
      notes.push('CSV / TSV 是纯文本，直接按行列改原文就行（不是 Office 文件，别用 office 工具）');
    }
  }
  if (docs.some((c) => c.anchor)) {
    // 用户选的是**一段**，不是一整页。不说这句，模型会把「第 4 页 + 一段原文」
    // 当成「改这一页」的素材，把整页重写（2026-10-27 用户报）。
    notes.push('「定位」是 OfficeCLI 的精确段落路径：只改这几段，其余内容与排版保持原样');
    notes.push('改法：`officecli` 工具跑 `set <文件> "<定位>" --prop text="新文字"`，跨段就逐段改；别 set 整页 / 整个形状，也别重写文件');
  }
  return [`以下是我在右侧文件预览里选中的片段（${notes.join('；')}）：`, ...blocks].join('\n\n');
}

/** 一枚 wiki chip 在提示词里的描述。
 *
 * 两种语义，靠**有无 text** 区分（不新增字段 ⇒ 后端 schema / 历史回显 / 占位符计数全不动）：
 *   · 有 text —— 正文里选中的一段，要 agent **局部改**（wiki_edit_content）；
 *   · 无 text —— **整篇引用**，要 agent 自己 wiki_read_content 读全文做参考，不改。
 *
 * ⚠️ 片段那种必须带 wiki_id + 明确的「局部改」指引：选这段就是要 agent 改这几个字，
 *    只给原文的话它会全文重写；而 wiki 有别人在线编辑时，整篇覆盖会冲掉并发输入，
 *    正确通道是 `wiki_edit_content`（走 CRDT 合并，无需 base_version）。 */
export function wikiBlock(c: Chip): string {
  const id = c.wikiId ? ` (wiki_id: ${c.wikiId})` : '';
  // 整篇引用：只给定位信息，正文让 agent 自己读 —— 不把整篇文档塞进 prompt。
  if (!c.text) return `[知识库文档] ${c.label}${id}：用 wiki_read_content 读全文了解内容`;
  // ⚠️ 标题必须显式标成「文档标题」——2026-11-18 实测：只写 `[知识库] <标题>`，
  //    模型把标题当成用户选中的那句话，拿它去拼 old_string（"**知识库 ZB-9…**"），
  //    完全无视下面代码块里的真实选中内容。
  const head = `[知识库] 文档标题：${c.label}${id}`;
  return textBlock(head, c.text);
}

/** 一组 wiki chip 的提示词附录：整篇引用与片段改分开说，别让「只读参考」的指令
 *  把「要改这段」的 chip 带偏，反之亦然。 */
export function wikiSection(list: Chip[]): string {
  const all = list.filter((c) => c.kind === 'wiki');
  const refs = all.filter((c) => !c.text);
  const edits = all.filter((c) => !!c.text);
  const out: string[] = [];
  if (refs.length) {
    out.push([
      '以下是我引用参考的知识库文档（只读参考，不要修改）。用 `wiki_read_content(wiki_id=…)` 读全文后再作答；这里写的只是定位信息，正文以 wiki 里的为准。',
      ...refs.map(wikiBlock)
    ].join('\n'));
  }
  if (edits.length) {
    out.push([
      '以下是我在知识库文档里选中的原文（只改这里，其余不动）。每段的「文档标题：」行只是定位信息，不是正文；真正要改的内容只在紧随的 ``` 代码块里。',
      // 渲染选中会丢 markdown 标记；且实测模型会拿标题当选中内容，所以一句话说死：
      // 标题非正文 + 原文只在代码块 + 先读全文再局部改。
      '先 `wiki_read_content(wiki_id=…)` 核对全文对应段落（这里的选中文字可能缺 `**` 等标记），再用 `wiki_edit_content(wiki_id=…, old_string=原文, new_string=改后)` 局部改。读到全文前不要 edit，别改标题，别整篇覆盖。',
      ...edits.map(wikiBlock)
    ].join('\n\n'));
  }
  return out.join('\n\n');
}

/** 一组「指定技能」的提示词附录：说清楚要**先读正文再照做**，别只把这个名字当装饰。
 *
 * ⚠️ 自己按 kind 筛：调用方传进来的可能是**整份** chip 列表（Composer 就是这么传的），
 *    不筛的话任何 chip（文档片段 / 文件）都会被写成「本轮请按 技能 <它的 label>」。
 */
export function skillSection(list: Chip[]): string {
  const names = list
    .filter((c) => c.kind === 'skill')
    .map((c) => c.skill ?? c.label)
    .filter(Boolean);
  if (!names.length) return '';
  const which =
    names.length === 1
      ? `技能 \`${names[0]}\``
      : `这些技能：${names.map((n) => `\`${n}\``).join('、')}`;
  return `本轮请按 ${which} 执行：先用 read_skill 读取正文，再照里面的规范完成上面的要求。`;
}

function nextChipId(): string {
  return `c${++seq}`;
}

/// 加一枚 chip，返回**它本身**（占位符不用调用方操心：`extractText` 按 DOM 顺序现数）。
export function addChip(c: Omit<Chip, 'id'>): Chip {
  const chip: Chip = { ...c, id: nextChipId() };
  chips.items.push(chip);
  return chip;
}

/// 把一枚**已经造好**的 chip 登记进当前输入框（`requestAttach` 只造不登记，
/// 由 Composer 真插进 DOM 的那一刻登记 —— 见下面 attach 通道的注释）。
export function adoptChip(c: Chip) {
  if (!chips.items.some((x) => x.id === c.id)) chips.items.push(c);
}

export function removeChip(id: string) {
  const i = chips.items.findIndex((c) => c.id === id);
  if (i < 0) return;
  chips.items.splice(i, 1);
}

export function clearChips() {
  chips.items = [];
}

// ── 外部 attach 通道（右栏文件面板 / 右栏终端「添加到对话」等）──
//
// 旧实现只把 `[文件]` 占位符 append 到 `chat.draft` —— Composer 的 $effect 拿它当纯文本
// appendChild 进 contenteditable，永远变不出 chip（用户看到的「没效果」）。
// 正路：把 chip 交给 Composer 走 `insertChipEl`（和拖进来、`@` 选中同一条）。
// 队列而不是单槽：用户连点两次「添加到对话」两枚都得在。
//
// ⚠️ 右栏的任何操作都不许跨会话。队列原来是**模块级单例**：在本机 CLI 会话里点「添加到
//    对话」（中栏整块是终端、压根没有 Composer）⇒ 没人消费 ⇒ 一直挂着 ⇒ 之后新建 / 切到
//    空对话时被那个 Composer 吃掉，chip 凭空出现在一个空对话里（2026-10-26 用户报）。
//    现在每枚都盖**会话章**，Composer 只认自己那一条；没有 Composer 的会话另有落点。
export type PendingAttach = Chip & { target: string };

export const attachQueue = $state<{ items: PendingAttach[] }>({ items: [] });

/// 「添加到对话」此刻该落到哪儿 —— 由**挂载中的组件**登记，别处只读：
///   · `composer > 0`：当前会话挂着输入框（内置助手会话）⇒ 走 chip；
///   · `pty`：当前会话中栏是本机 CLI 大终端 ⇒ 直接敲进那条 PTY（终端里没有 chip，只能给文字）；
///   · 都没有（群会话只读 / 终端还没连上）⇒ 只给一句提示，**一个字节都不落**。
export const attachSink = {
  composer: 0,
  pty: null as null | ((text: string) => void)
};

/// 一枚 chip 落进真终端时该敲进去的纯文本。
export function plainTextOf(c: Omit<Chip, 'id'> | Chip): string {
  if (c.kind === 'term') return c.text ?? '';
  if (c.kind === 'el') return elementBlock(c as Chip);
  if (c.kind === 'console') return consoleBlock(c as Chip);
  if (c.kind === 'skill') return `技能 ${c.skill ?? c.label}`;
  // 落进真终端时也要带路径和行号 —— 光一段原文，模型不知道它在哪个文件
  if (c.kind === 'doc') return docBlock(c as Chip);
  if (c.kind === 'wiki') return wikiBlock(c as Chip);
  // 对话里的引用没有「文件」可对，带上是谁说的这一段
  if (c.kind === 'quote') return quoteBlock(c as Chip);
  if (c.kind === 'file' || c.kind === 'dir' || c.kind === 'image') return c.rel ?? c.label;
  return c.label;
}

/// 外部请求把一段内容加进**当前会话**。返回落成 chip 的那一枚（进了终端 / 被拒 = null）。
export function requestAttach(c: Omit<Chip, 'id'>): Chip | null {
  if (attachSink.composer > 0) {
    const chip: PendingAttach = { ...c, id: nextChipId(), target: chat.selectedId ?? '' };
    attachQueue.items.push(chip);
    return chip;
  }
  if (attachSink.pty) {
    const text = plainTextOf(c);
    if (text) attachSink.pty(text);
    return null;
  }
  toast('info', '这个会话没有输入框，加不进去');
  return null;
}

/** Composer 消费完一枚后调用。 */
export function dequeueAttach(id: string) {
  const i = attachQueue.items.findIndex((c) => c.id === id);
  if (i >= 0) attachQueue.items.splice(i, 1);
}

// ── 「一整句原样放回输入框」（撤回回填那句提问用）──
//
// 单独一条通道是因为 `attachQueue` 只会把**一枚** chip 插在光标处，铺不出
// 「把 [胶囊] 里的 line1 改成 line9」这种**夹在句子中间**的排布。文本仍走
// `chat.draft`（外部写入 → Composer 回灌 DOM），chip 的载荷搭在 `chat.draftChips`
// 上同一次交付 —— 只给文本的话占位符 `[文件 1]` 就变不成胶囊，只剩一串裸路径。

/// 一句话里占位符对应的那些 chip（历史记录回显的那份）→ 输入框用的那一枚。
/// 存的字段本来就是 `Chip` 去掉 `id`；老记录缺的是 `null` ⇒ 一律当「没有」剥掉。
export function chipFromRun(rc: RunChip): Omit<Chip, 'id'> {
  const out: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(rc)) {
    if (v !== null && v !== undefined) out[k] = v;
  }
  return out as unknown as Omit<Chip, 'id'>;
}

/// 「文字里嵌着占位符」的一串 ⇒ 文字 / chip 交替的段。
/// 第 N 个 `[文件]` ↔ `items` 里**这一类**的第 N 枚（和 `Composer.extractText` 数占位符同一套口径）。
/// 认不出类别、或这一类没有第 N 枚 chip ⇒ 那段字原样留在文字里（老记录、用户手打的 `[x]`）。
///
/// ⚠️ 这个方向（占位符 → chip）的解析**只有这一份**：气泡回显（`ChatPanel.displayParts`）
///    和撤回回填都走它。别在调用方再手写一遍按类计数 —— 那份口径漂了没人报错。
export function splitByPlaceholders<T extends { kind: string }>(
  text: string,
  items: T[]
): { text?: string; chip?: T }[] {
  const counts: Partial<Record<string, number>> = {};
  const out: { text?: string; chip?: T }[] = [];
  let last = 0;
  for (const m of text.matchAll(placeholderRe())) {
    const kind = chipKindOfCn(m[1]);
    if (!kind) continue;
    const n = (counts[kind] ?? 0) + 1;
    counts[kind] = n;
    const chip = items.filter((c) => c.kind === kind)[n - 1];
    if (!chip) continue;
    const at = m.index ?? 0;
    if (at > last) out.push({ text: text.slice(last, at) });
    out.push({ chip });
    last = at + m[0].length;
  }
  if (last < text.length) out.push({ text: text.slice(last) });
  return out;
}

/// 把一句话**原样**放回输入框：文件还是胶囊、技能还是胶囊，不是被打散的一串路径。
/// 框里已经有用户没发出去的字 ⇒ 不覆盖，另起一行接在后面（回填不能吃掉正在打的话）。
export function backfillDraft(text: string, items: RunChip[] = []) {
  if (!text.trim()) return;
  const cur = chat.draft;
  chat.draftChips = { target: chat.selectedId ?? '', items };
  chat.draft = cur.trim() ? `${cur}\n${text}` : text;
}

// ⚠️ 这里**不**建提示词：占位符 → 真值、附录怎么拼，全在 `Composer.buildFromDom`（
//    它是唯一有输入框 DOM 的地方，chip 的顺序得按 DOM 数）。这份模块只管 chip 的数据、
//    占位符名字和每一类的文末描述。

// ── 候选数据（`@` 面板 / 任务托盘共用一份缓存） ──

export const refs = $state<{
  tasks: MyTask[];
  tasksAt: number;
  tasksBusy: boolean;
  projects: ProjectOverview[];
  projectsAt: number;
  projectsBusy: boolean;
  files: FsEntry[];
  filesQ: string;
  filesBusy: boolean;
  wiki: WikiSearchHit[];
  wikiQ: string;
  wikiBusy: boolean;
  wikiConn: string;
  skills: SkillInfo[];
  skillsDir: string;
  skillsAt: number;
  skillsBusy: boolean;
}>({
  tasks: [],
  tasksAt: 0,
  tasksBusy: false,
  projects: [],
  projectsAt: 0,
  projectsBusy: false,
  files: [],
  filesQ: '',
  filesBusy: false,
  wiki: [],
  wikiQ: '',
  wikiBusy: false,
  wikiConn: '',
  skills: [],
  skillsDir: '',
  skillsAt: 0,
  skillsBusy: false
});

const TASKS_STALE_MS = 60_000;

// 缓存是按连接取的：换了活跃连接，旧连接的任务/项目一个都不能留（2026-10-22：
// hero 加了客户端选择器，切连接变高频，60s 缓存会串数据）。
let refsConn: string | null = null;
function ensureRefsConn(connection: string) {
  if (refsConn === connection) return;
  refsConn = connection;
  refs.tasks = [];
  refs.tasksAt = 0;
  refs.projects = [];
  refs.projectsAt = 0;
  refs.wiki = [];
  refs.wikiQ = '';
}

/// 拉「我的任务」（一分钟内的重复请求吃缓存）。失败**不打扰**：面板显示「拉不到」。
export async function loadRefTasks(connection: string) {
  if (!connection) return;
  ensureRefsConn(connection);
  if (refs.tasksBusy) return;
  if (refs.tasks.length && Date.now() - refs.tasksAt < TASKS_STALE_MS) return;
  refs.tasksBusy = true;
  try {
    const r = await api.myTasks(connection);
    refs.tasks = r.data?.items ?? [];
    refs.tasksAt = Date.now();
  } catch {
    /* 留着上一份，别把面板清空 */
  } finally {
    refs.tasksBusy = false;
  }
}

const PROJECTS_STALE_MS = 60_000;

/// 拉项目列表供 `@` 引用（一分钟内的重复请求吃缓存）。失败**不打扰**：留旧值。
export async function loadRefProjects(connection: string) {
  if (!connection) return;
  ensureRefsConn(connection);
  if (refs.projectsBusy) return;
  if (refs.projects.length && Date.now() - refs.projectsAt < PROJECTS_STALE_MS) return;
  refs.projectsBusy = true;
  try {
    const r = await api.projectsOverview(connection);
    // 上游挂掉是 `200 + {ok:false}`（不抛）—— 这种留旧值，真拿到才更新
    if (r.ok !== false) {
      refs.projects = r.projects ?? [];
      refs.projectsAt = Date.now();
    }
  } catch {
    /* 留旧值 */
  } finally {
    refs.projectsBusy = false;
  }
}

/// 按文件名搜工作目录里的文件/目录。`q` 空 = 不搜（文件那一组留空）。
export async function findRefFiles(dir: string, q: string) {
  const word = q.trim();
  if (!dir || !word) {
    refs.files = [];
    refs.filesQ = '';
    return;
  }
  if (refs.filesBusy && refs.filesQ === word) return;
  refs.filesBusy = true;
  refs.filesQ = word;
  try {
    const r = await api.fsFind(dir, word);
    if (refs.filesQ !== word) return; // 期间又改了词 ⇒ 这份作废
    refs.files = r.entries;
  } catch {
    refs.files = [];
  } finally {
    refs.filesBusy = false;
  }
}

/// home 九分组归一成搜索 hit 形状：空词时给 `@` / 全局搜索一个「最近文档」兜底，
/// 否则只打 `@` 而没输字时知识库组永远不出现（2026-11-18 用户实测看不到）。
/// 按 wiki_id 去重，九分组按「与人身相关性」排序，先到的优先。
export function wikiHomeHits(home: WikiHome | undefined): WikiSearchHit[] {
  const seen = new Set<string>();
  const out: WikiSearchHit[] = [];
  const groups: (keyof WikiHome)[] = [
    'granted', 'mentioned', 'managed_project', 'review_tasks', 'my_tasks',
    'created', 'edited', 'recent', 'dept'
  ];
  for (const g of groups) {
    for (const d of ((home?.[g] ?? []) as WikiHomeDoc[])) {
      if (seen.has(d.wiki_id)) continue;
      seen.add(d.wiki_id);
      out.push({
        id: d.wiki_id,
        title: d.title,
        version: 0,
        scope: d.scope,
        last_modified_at: d.last_modified_at,
        snippet: d.context ?? undefined
      });
    }
  }
  return out;
}

/// 搜知识库文档（`@` 面板的「知识库」组，全局搜索共用口径）。有词走全文搜，
/// 空词走 home 最近文档 —— 这样一打 `@` 组就在，不用先想好关键词。
/// 序号防串：期间词或连接变了这份作废。
export async function findRefWiki(connection: string, q: string) {
  const word = q.trim();
  if (!connection) {
    refs.wiki = [];
    refs.wikiQ = '';
    return;
  }
  if (refs.wikiBusy && refs.wikiQ === word && refs.wikiConn === connection) return;
  refs.wikiBusy = true;
  refs.wikiQ = word;
  refs.wikiConn = connection;
  try {
    let hits: WikiSearchHit[];
    if (word) {
      const r = await api.wikiSearch(word, connection);
      hits = r?.ok === false ? [] : (r?.data ?? []);
    } else {
      const r = await api.wikiHome(connection);
      hits = r?.ok === false ? [] : wikiHomeHits(r?.data);
    }
    if (refs.wikiQ !== word || refs.wikiConn !== connection) return; // 期间又改了词 / 换了连接
    refs.wiki = hits.slice(0, 8);
  } catch {
    refs.wiki = [];
  } finally {
    refs.wikiBusy = false;
  }
}

/// 当前工作目录能用的技能（`/` 面板）。按目录缓存 15 秒 —— 技能目录刚增删过，
/// 下一次打 `/` 就能看到，不用重开会话。
const SKILLS_STALE_MS = 15_000;
let skillsReqDir: string | null = null;

export async function loadRefSkills(dir: string) {
  if (refs.skillsBusy) return;
  if (refs.skillsDir === dir && refs.skillsAt && Date.now() - refs.skillsAt < SKILLS_STALE_MS) return;
  refs.skillsBusy = true;
  skillsReqDir = dir;
  try {
    const r = await api.skills(dir || undefined);
    if (skillsReqDir !== dir) return; // 期间切了目录 ⇒ 这份作废
    refs.skills = r.skills ?? [];
    refs.skillsDir = dir;
    refs.skillsAt = Date.now();
  } catch {
    /* 拉不到就留上一份；首次失败面板空着，不打扰 */
  } finally {
    refs.skillsBusy = false;
  }
}

/// 这个文件名看着是不是图片。
/// ⚠️ 判据比后端 `assistant::load_image` **故意宽一截**（heic / svg / ico 都算）：让「模型收不了
///    的图片」也走图片那条路，由界面/后端给一句明确的话，而不是被当成普通文件塞个路径，
///    让模型 `read_file` 撞一句莫名其妙的错。口径照抄旧 `page.html` 的 `WB_IMAGE_EXT`。
const IMAGE_EXT = ['png', 'jpg', 'jpeg', 'gif', 'webp', 'heic', 'heif', 'svg', 'bmp', 'avif', 'ico'];
export function isImage(name: string): boolean {
  const n = String(name || '').toLowerCase();
  const at = n.lastIndexOf('.');
  return at >= 0 && IMAGE_EXT.includes(n.slice(at + 1));
}

/// 从桌面/Finder 拖进来的、或粘贴的真文件：浏览器拿不到磁盘路径
/// ⇒ 先落 `.projecty/uploads/`，再成 chip。返回**新加的那些 chip**（调用方按顺序补占位符）。
///
/// ⚠️ 输入框「＋」不走这里了 —— 它弹的是系统原生多选框（`Composer.pickFiles` →
///    `/api/fs/attach`，后端直接复制文件），只有拿得到 `File` 对象的粘贴 / 拖入还在这儿。
export async function uploadChips(dir: string, files: File[]): Promise<Chip[]> {
  if (!dir || !files.length) return [];
  // ⚠️ 不再静默吞错（2026-10-21 用户报「输入框添加文件没效果」——上传失败返回 []，
  //    调用方什么都不显示，用户完全分不清是没配 workdir / 文件太大 / 后端 400）。
  //    让错误抛上去，由调用方（Composer.insertFiles）显示一句。
  const r = await api.fsUpload(dir, files);
  return chipsFromSaved(r.saved ?? []);
}

/// 后端给的 `{name, path, size}` → chip。浏览器上传（[`uploadChips`]）和
/// 「系统原生文件框」（`Composer.pickFiles` → `/api/fs/attach`）两条路共用这一份口径：
/// 图片按扩展名认成 `image`，其余是 `file`，路径一律是**相对工作目录**的那条。
export function chipsFromSaved(
  saved: { name: string; path: string; size?: number }[]
): Chip[] {
  return (saved ?? []).map((s) =>
    addChip({
      kind: isImage(s.name) ? 'image' : 'file',
      label: s.name,
      rel: s.path,
      size: s.size
    })
  );
}

/** 从 `dataTransfer` 里认出我们自己的拖拽（右栏面板拖出来的）。 */
export function readDrag(
  dt: DataTransfer | null,
  fallback: unknown
): { type: string; payload: Record<string, unknown> } | null {
  for (const [kind, mime] of Object.entries(DRAG_MIME)) {
    let raw: string | null = null;
    try {
      raw = dt?.getData(mime) ?? null;
    } catch {
      raw = null;
    }
    if (raw) {
      try {
        return { type: kind, payload: JSON.parse(raw) as Record<string, unknown> };
      } catch {
        /* 解析不了当没拖 */
      }
    }
  }
  // dataTransfer 读不到（某些浏览器 / 拖到 half 就 close）⇒ 用 JS 缓存兜底
  if (fallback && typeof fallback === 'object') {
    const f = fallback as { type?: string };
    if (f.type) return { type: f.type, payload: fallback as Record<string, unknown> };
  }
  return null;
}

/** 拖拽结束（drop 或 abort）后把缓存和跟随的 DOM 拖影一起清掉，避免下次误读上一次的。 */
export function endDrag() {
  dragCache.payload = null;
  removeDragGhost();
}
