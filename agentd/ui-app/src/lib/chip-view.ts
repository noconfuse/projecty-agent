// 一枚 chip 的**展示**逻辑（图标 / 类别 / 悬停预览文案 / 内联 svg）。
//
// 输入框里的 `Chip` 和对话气泡里回显的 `RunChip` 都用这一份 —— 两处各写一套就会漂：
// 2026-10-27 用户报「气泡里的 chip hover 只有文件名，输入框里能看到选中的原文」。
//
// ⚠️ 这里只认**数据字段**，不带任何 store / 组件状态：预览组件两处共用同一个。

import type { ConsoleEntry, PickedElement } from '$lib/api/types';

/** 画 chip / 做预览只关心这些字段：`Chip` 与 `RunChip` 都满足。 */
export type ChipLike = {
  kind: string;
  label: string;
  rel?: string | null;
  size?: number | null;
  taskKey?: string | null;
  title?: string | null;
  projectKey?: string | null;
  skill?: string | null;
  text?: string | null;
  at?: string | null;
  lines?: [number, number] | null;
  el?: PickedElement | null;
  logs?: ConsoleEntry[] | null;
};

/** 按扩展名归一个**类别**（图标 / 底色 / 预览共用这份映射）。 */
export function fileCat(name: string): string {
  const ext = (name.split('.').pop() ?? '').toLowerCase();
  if (['doc', 'docx'].includes(ext)) return 'word';
  if (['ppt', 'pptx'].includes(ext)) return 'slides';
  if (['xls', 'xlsx', 'csv'].includes(ext)) return 'sheet';
  if (['zip', 'tar', 'gz', 'rar', '7z'].includes(ext)) return 'zip';
  if (ext === 'pdf') return 'pdf';
  if (['png', 'jpg', 'jpeg', 'gif', 'webp', 'svg', 'bmp', 'heic'].includes(ext)) return 'image';
  if (['txt', 'md', 'markdown', 'log'].includes(ext)) return 'text';
  if (['js', 'ts', 'jsx', 'tsx', 'svelte', 'vue', 'rs', 'py', 'go', 'java', 'c', 'cpp', 'h', 'hpp', 'css', 'html', 'json', 'yaml', 'yml', 'toml', 'sh', 'sql'].includes(ext)) return 'code';
  return '';
}

/** 按扩展名给文件一个**人话**类型名（`docx` ⇒ `Word 文档`，没认出来就 `文件`）。 */
export function fileKindLabel(name: string): string {
  switch (fileCat(name)) {
    case 'word': return 'Word 文档';
    case 'slides': return 'PowerPoint';
    case 'sheet': return 'Excel 表格';
    case 'zip': return '压缩包';
    case 'pdf': return 'PDF';
    case 'text': return '文本';
    case 'image': return '图片';
    default: return '文件';
  }
}

/** 这枚 chip 用哪个图标（名字是 `iconSvg` 的 key）。 */
export function chipIcon(c: ChipLike): string {
  if (c.kind === 'task') return 'check';
  if (c.kind === 'project') return 'grid';
  if (c.kind === 'dir') return 'folder';
  if (c.kind === 'msg') return 'msg';
  if (c.kind === 'el') return 'pointer';
  if (c.kind === 'console') return 'alert';
  if (c.kind === 'term') return 'terminal';
  if (c.kind === 'skill') return 'wrench';
  if (c.kind === 'quote') return 'quote';
  // wiki 碎片（有 text）用引用图标；整篇引用（无 text）用文件图标，一眼区分「改这段」和「引用整篇」
  if (c.kind === 'wiki') return c.text ? 'quote' : 'file';
  // 文档片段按**路径**判类别：label 里带「· 第 12 行」，拿它取扩展名会取错
  if (c.kind === 'doc') return fileCat(c.rel ?? c.label) || 'code';
  const cat = c.kind === 'image' ? 'image' : fileCat(c.label);
  return cat || 'code';
}

/** 预览浮层的副标题：一行 `类型 · 大小`。**不显示路径**（2026-10-22 用户）。 */
export function pvMeta(c: ChipLike): string {
  if (c.kind === 'task') return c.taskKey ? `任务 · ${c.taskKey}` : '任务';
  if (c.kind === 'project') return c.projectKey ? `项目 · ${c.projectKey}` : '项目';
  if (c.kind === 'msg') return '待处理消息';
  if (c.kind === 'dir') return '目录';
  if (c.kind === 'skill') return '技能';
  // 引用的是对话里的哪一段：label 已经写了「谁 · 第几轮」，这里只报类别和行数
  if (c.kind === 'quote') {
    const n = (c.text ?? '').split('\n').filter((s) => s.trim()).length;
    return n > 1 ? `对话引用 · ${n} 行` : '对话引用';
  }
  if (c.kind === 'wiki') {
    if (!c.text) return '知识库文档';
    const n = c.text.split('\n').filter((s) => s.trim()).length;
    return n > 1 ? `知识库片段 · ${n} 行` : '知识库片段';
  }
  if (c.kind === 'el') return '页面元素';
  if (c.kind === 'console') return '控制台报错';
  if (c.kind === 'term') return '终端输出';
  const kind = pvIsImage(c) ? '图片' : fileKindLabel(c.label);
  return typeof c.size === 'number' && c.size > 0 ? `${kind} · ${fmtBytes(c.size)}` : kind;
}

/** 这枚 chip 是不是图片（`kind` 是 image，或按扩展名认出来的图片文件）。 */
function pvIsImage(c: ChipLike): boolean {
  return c.kind === 'image' || (c.kind === 'file' && fileCat(c.label) === 'image');
}

/** 元素 chip 预览里挑几行最说明问题的样式。 */
const EL_PV_STYLE_KEYS = ['display', 'font-size', 'font-weight', 'color', 'background-color', 'padding', 'border-radius', 'gap'];
export function elStyleRows(e: PickedElement): [string, string][] {
  const s = e.styles ?? {};
  const out: [string, string][] = [];
  for (const k of EL_PV_STYLE_KEYS) if (s[k]) out.push([k, s[k]]);
  return out.slice(0, 5);
}

export function fmtBytes(n: number): string {
  if (!Number.isFinite(n) || n < 0) return '';
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / 1024 / 1024).toFixed(1)} MB`;
}

/** 小 SVG 图标（contenteditable 里塞不了 Svelte 组件，用内联 SVG）。
 *  ⚠️ `chipIcon` 能返回的名字这儿都得有一例：缺一个不报错，静悄悄落到 `default`
 *     （代码钩）—— 终端 / 技能 chip 画成 `</>` 就是这么来的。 */
export function iconSvg(name: string): string {
  const attrs = 'width="11" height="11" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"';
  switch (name) {
    case 'check': // 任务
      return `<svg ${attrs}><polyline points="20 6 9 17 4 12"/></svg>`;
    case 'grid': // 项目（田字格）
      return `<svg ${attrs}><rect x="3.5" y="3.5" width="7" height="7" rx="1.5"/><rect x="13.5" y="3.5" width="7" height="7" rx="1.5"/><rect x="3.5" y="13.5" width="7" height="7" rx="1.5"/><rect x="13.5" y="13.5" width="7" height="7" rx="1.5"/></svg>`;
    case 'folder': // 目录
      return `<svg ${attrs}><path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z"/></svg>`;
    case 'msg': // 待处理消息
      return `<svg ${attrs}><path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z"/></svg>`;
    case 'pointer': // 选中的页面元素（光标箭头）
      return `<svg ${attrs}><path d="m4 3 7.5 17 2.2-6.4L20 11.4z"/></svg>`;
    case 'alert': // 控制台报错（三角叹号）
      return `<svg ${attrs}><path d="M12 4.2 21.2 20H2.8z"/><path d="M12 10v4.4M12 17.3v.1"/></svg>`;
    case 'quote': // 对话引用（一对引号）
      return `<svg ${attrs}><path d="M10 11.5H6.2a2.2 2.2 0 0 1-2.2-2.2V7.2A2.2 2.2 0 0 1 6.2 5h1.6A2.2 2.2 0 0 1 10 7.2v4.9c0 2-1.2 3.3-3 3.9"/><path d="M20 11.5h-3.8a2.2 2.2 0 0 1-2.2-2.2V7.2A2.2 2.2 0 0 1 16.2 5h1.6A2.2 2.2 0 0 1 20 7.2v4.9c0 2-1.2 3.3-3 3.9"/></svg>`;
    case 'terminal': // 终端选中输出
      return `<svg ${attrs}><rect x="3" y="4.5" width="18" height="15" rx="2"/><path d="m7 9.5 2.5 2.5L7 14.5"/><path d="M12.5 14.5H16"/></svg>`;
    case 'wrench': // 技能（扳手）
      return `<svg ${attrs}><path d="M14.7 6.3a4.5 4.5 0 0 0-6 6L3 18l3 3 5.7-5.7a4.5 4.5 0 0 0 6-6L14 13l-3-3 3.7-3.7z"/></svg>`;
    case 'image': // 图片
      return `<svg ${attrs}><rect x="3" y="3" width="18" height="18" rx="2"/><circle cx="8.5" cy="8.5" r="1.5"/><path d="M21 15l-5-5L5 21"/></svg>`;
    case 'pdf': // PDF（文档轮廓 + 顶部一道横 = 版式感）
      return `<svg ${attrs}><path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z"/><polyline points="14 2 14 8 20 8"/><line x1="8" y1="13" x2="16" y2="13"/><line x1="8" y1="17" x2="13" y2="17"/></svg>`;
    case 'word': // Word（文档 + 折角）
      return `<svg ${attrs}><path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z"/><polyline points="14 2 14 8 20 8"/><path d="M9 13l1.5 4L12 14l1.5 3L15 13"/></svg>`;
    case 'sheet': // 表格（田字格）
      return `<svg ${attrs}><rect x="3" y="3" width="18" height="18" rx="2"/><line x1="3" y1="9" x2="21" y2="9"/><line x1="3" y1="15" x2="21" y2="15"/><line x1="9" y1="3" x2="9" y2="21"/><line x1="15" y1="3" x2="15" y2="21"/></svg>`;
    case 'slides': // 演示（投影幕）
      return `<svg ${attrs}><line x1="3" y1="3" x2="21" y2="3"/><rect x="4" y="3" width="16" height="12" rx="1"/><line x1="12" y1="15" x2="12" y2="21"/><line x1="8" y1="21" x2="16" y2="21"/></svg>`;
    case 'zip': // 压缩包（竖拉链）
      return `<svg ${attrs}><rect x="4" y="2" width="16" height="20" rx="2"/><line x1="12" y1="2" x2="12" y2="6"/><line x1="10" y1="6" x2="14" y2="6"/><line x1="10" y1="10" x2="14" y2="10"/></svg>`;
    case 'text': // 纯文本（几行横线）
      return `<svg ${attrs}><path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z"/><polyline points="14 2 14 8 20 8"/><line x1="8" y1="13" x2="16" y2="13"/><line x1="8" y1="17" x2="16" y2="17"/></svg>`;
    default: // code（代码 / 兜底）
      return `<svg ${attrs}><polyline points="16 18 22 12 16 6"/><polyline points="8 6 2 12 8 18"/></svg>`;
  }
}
