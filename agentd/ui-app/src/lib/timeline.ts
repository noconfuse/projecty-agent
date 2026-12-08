// 一轮对话的「过程 / 正文」拆分与回显 —— 内置会话（`ChatPanel`）和群会话
// （`BotTimeline`）是**同一条规则**，两个文件只留各自的壳（编号 / 合并工具行）。
//
// ⚠️ 别在组件里再写一份：一边改了另一边没跟，两种会话就会长得不一样
//    （2026-10-24 用户：「群会话的 Agent 输出跟内置助手会话显示差别很大」）。

import { toolLabel } from './toolLabels';
import type { RunStep } from './api/types';

/// 拆成「过程」和「最终正文」两段：
/// 过程 = **最后一条过程行及之前的所有行**（含中间过渡正文），最终 = 它之后的正文。
/// 两段拼起来仍是严格的时间顺序 —— 别把正文从中间捞出来统一堆到最下面。
export function splitAtLastProc<T>(
  lines: T[],
  isProc: (line: T) => boolean
): { procs: T[]; final: T[] } {
  let last = -1;
  lines.forEach((l, i) => {
    if (isProc(l)) last = i;
  });
  if (last < 0) return { procs: [], final: lines };
  return { procs: lines.slice(0, last + 1), final: lines.slice(last + 1) };
}

/// 纯正文拼成一段可复制的文本：只收 `kind === 'text'` 的行，逐行 trim、空行丢掉、段间空一行。
export function joinText<T extends { kind: string; text: string }>(rows: T[]): string {
  return rows
    .filter((r) => r.kind === 'text')
    .map((r) => r.text.trim())
    .filter(Boolean)
    .join('\n\n');
}

/// 流式正文在 markdown 防抖窗口里用 `.md-plain`（`white-space: pre-wrap`）垫底。
/// 模型增量常带 `"\n\n"` 前后缀（`StreamParser` 逐段 push 的原样文本），pre-wrap
/// 会把它们画成**选不中的幽灵空行**；等 html 到了又消失 —— 用户看到的就是回复时
/// 一段一段空白（2026-11-18 用户报）。只削首尾**空行**，正文行自己的缩进不能动
/// （代码块第一行的空格是内容），也别用 `trim()` 顺手吃掉它。
export function trimBlankEdges(s: string): string {
  return (s ?? '')
    .replace(/^(?:[ \t]*\r?\n)+/, '')
    .replace(/(?:\r?\n[ \t]*)+$/, '');
}

/// 「可复制的回复正文」：正常轮 = 最终正文；纯过程轮 = 全部正文行。
/// `running` 时最终正文还在长，直接给全部（跟旧口径一致）。
export function replyTextOf<T extends { kind: string; text: string }>(
  lines: T[],
  isProc: (line: T) => boolean,
  running = false
): string {
  const all = joinText(lines);
  if (running) return all;
  return joinText(splitAtLastProc(lines, isProc).final) || all;
}

/// token 数量的紧凑写法：1234 → `1.2k`。小数目原样，别让折叠条变长。
export function formatTokens(n: number): string {
  if (n < 1000) return String(n);
  const k = n / 1000;
  return `${k >= 100 ? Math.round(k) : k.toFixed(1).replace(/\.0$/, '')}k`;
}

/// 把一行正文的 markdown 渲染结果按**顶层块**切开 —— 流式正文的稳定前缀渲染。
///
/// 为什么必须有：正文流式时后端每拍（120ms 防抖）都重渲染**整行**全量 html，组件用
/// `{@html}` 落地 ⇒ **整块 DOM 每拍销毁重建**：已完成段落跟着重排、块里的图片/图表
/// 重建、选区丢失 —— 用户看到的就是「回复时整体抖动」（2026-11-15）。
/// 通行做法是稳定前缀：切成顶层块各自铺，已完成块的 html 字符串不再变化 ⇒ Svelte
/// 对那一块跳过 DOM 更新，每拍只重建还在生长的尾块。
///
/// 用 DOMParser 切（`md_to_html` 的产物永远是补全过的合法 html，流式中的半截围栏
/// 也会闭合）；切不出顶层块（空 / 纯文本）就原样返回，调用方行为退回整块 `{@html}`。
export function htmlBlocks(html: string): string[] {
  if (!html) return [];
  const doc = new DOMParser().parseFromString(html, 'text/html');
  const kids = Array.from(doc.body.children);
  if (kids.length === 0) return [html];
  return kids.map((el) => el.outerHTML);
}

// 生长中尾块的「剥块级、留行内」纯逻辑在 `inline-html.ts`（零依赖、可单测）。
// 组件从 `$lib/timeline` 取这两个符号，这里转出一份，保持调用方 import 不改。
export { inlineOnlyHtml, INLINE_STRIP_BLOCK_TAGS } from './inline-html';

/// 「这一轮没连上的工具」那行的固定话术 —— 和 `COMPACT_LABEL` 一样：话术只有一处，
/// 后端只给「哪条 server + 原始错误」，「没连上」这个判断由界面固定。
/// ⚠️ 界面上不说「MCP」：用户不知道那是什么（2026-11-04 用户），原始错误点开才看得到 server 名。
export const MCP_LABEL = '工具没连上';
/// 「上文压过一次」的固定话术 —— 阶段横栏、轮顶落库标记、群时间线共用这一个字符串。
export const COMPACT_LABEL = '上下文已压缩';
/// 中栏右上角那枚悬浮 chip 的字（`RunRecord.steps`）。话术同样只有一处：
/// 后端只给「整张清单 + 每步三态」，「步骤」这个名字由界面固定 —— 它**不叫「待办」**，
/// 因为那是模型自己报的进度，没人验证过那步真做完了。
export const STEPS_LABEL = '步骤';

/// 步骤清单的那一行话（群会话卡片用它；中栏那枚 chip 自己拼 `N/M` 和列表）。
///
/// ⚠️ 句子和后端搭在工具返回里的那行**完全同一个措辞**（`local.rs::progress_line`
///    回的是「步骤 N/M · 当前：X」）—— 一个概念一个名字，界面上不发明「进度」这种第二叫法。
/// 没建清单 ⇒ 空串，那轮不画这一行（三步以内的活绝大多数没有表）。
/// 跑完了却还挂着一步「在做」⇒ 说「停在」，别说「当前」：那一轮已经结束，
/// 「当前」会把一件不再发生的事说成还在发生。
export function stepsLine(steps: RunStep[] | null | undefined, running: boolean): string {
  if (!steps || steps.length === 0) return '';
  const done = steps.filter((s) => s.status === 'done').length;
  const head = `${STEPS_LABEL} ${done}/${steps.length}`;
  const cur = steps.find((s) => s.status === 'doing')?.text?.trim();
  if (!cur) return head;
  return `${head} · ${running ? '当前' : '停在'}：${cur}`;
}

/// 过程折叠条的标题：`N 个工具` 优先、`M 段思考` 顺带 —— 内置会话与群会话同口径。
/// 只认 `kind` 是 `tool` / `think` 的行；`count` 给合并过的行用（群会话把连续同名工具并成一条）。
/// 压缩、重试都是**阶段边界 / 瞬时状态**（各有自己的横栏或 loading，不落盘），不进过程条。
/// `tokens` = 这一轮输入 + 输出 token（内置助手才有；外部 CLI 传 0 不显示）。
export function procLabel(rows: { kind: string; count?: number }[], tokens = 0): string {
  let tools = 0;
  let thinks = 0;
  for (const r of rows) {
    const c = r.count ?? 1;
    if (r.kind === 'tool') tools += c;
    else if (r.kind === 'think') thinks += c;
  }
  const parts: string[] = [];
  if (tools > 0) parts.push(`${tools} 个工具`);
  if (thinks > 0) parts.push(`${thinks} 段思考`);
  if (tokens > 0) parts.push(`${formatTokens(tokens)} tokens`);
  return parts.length > 0 ? `过程 · ${parts.join(' · ')}` : '过程';
}

/// 工具行的名字 = `name · 参数` 里 ` · ` 之前那段（同后端 `stream::tool_line` 的口径）。
/// 回显态只有这行原文、没有结构化 `ToolCallRecord`，名字得从它剥出来。
/// 行首的历史 emoji（`⚙️ get_task` 这种老记录）：名字要能对上中文表、界面上也不该留着它。
const LEAD_EMOJI =
  /^[\u{1F300}-\u{1FAFF}\u{2600}-\u{27BF}\u{2B00}-\u{2BFF}\u{FE0F}\u{23E9}-\u{23FA}]+\s*/u;

export function toolNameFromLine(text: string): string {
  const t = text ?? '';
  const i = t.indexOf(' · ');
  return (i > 0 ? t.slice(0, i) : t).replace(LEAD_EMOJI, '').trim();
}

/// 整行 `名称 · hint` → `中文名称 · hint`：只换名字，hint（路径 / 命令 / 参数）原样留着。
/// 群时间线和子代理详情手里只有后端写死的整行文本（没有结构化的名字），就在这儿就地换。
/// 中文表本身在 `$lib/toolLabels`（内置会话、群时间线、动态、子代理四处共用一份）。
///
/// ⚠️ 按**分隔符位置**拼，不按 `name.length` 偏移：名字可能被剥过前缀 / 换过中文，
///    拿长度去切原文会切歪半截（那边剥了 emoji，这边还在按原长度切）。
export function toolLineLabel(line: string): string {
  const text = line ?? '';
  const i = text.indexOf(' · ');
  if (i <= 0) return toolLabel(text);
  return toolLabel(text.slice(0, i)) + text.slice(i);
}

/// 整行 `名称 · hint` 里的 **hint**（没有就空串）：名字要换中文，hint 不能跟着换。
export function toolHintFromLine(line: string): string {
  const text = line ?? '';
  const i = text.indexOf(' · ');
  return i > 0 ? text.slice(i + 3) : '';
}

/// 折叠着的那一行露出来的**第一行有效内容**（2026-11-05 用户：「工具调用和思考都干巴巴只显示名字」）。
/// 空行跳过；``` 那两行（裸围栏、```python 这种只写语言的）也跳过 —— 它们不是内容，
/// 露在行上就是三个反引号。全首是围栏 ⇒ 空串，行上退回只显示名字，不硬凑。
export function firstLine(text: string): string {
  for (const raw of (text ?? '').split('\n')) {
    const l = raw.trim();
    if (!l || /^`{3,}\w*$/.test(l)) continue;
    return l;
  }
  return '';
}

/// 思考展开正文里，折叠标题已经露过第一行；正文再画一遍就是重复。
/// Codex 的思考块是 `\n\n**标题**` 这种单行标题：折叠行露出标题，展开又是同一行，
/// 前导两个换行还在界面上顶出一段空行。正文首个**非空行**跟 head 完全相同就去掉它，
/// 连同紧随的空行一起吃掉。
/// ⚠️ 不沿用 `firstLine` 的「跳过围栏」判据：思考以代码块开头时，那个标题其实是
///    块内第一行，按围栏跳过再删会把 ``` 开栏留下、内容删掉，代码结构就毁了。
/// 返回可能是空串 —— 说明这段思考**只有标题**：调用方据此收掉展开 affordance，
/// 别让人点开看一片空白（见 `ChatPanel` 的 `collapsible`）。
export function withoutHeadLine(text: string, head: string): string {
  if (!head) return text;
  const src = text ?? '';
  const lines = src.split('\n');
  const at = lines.findIndex((l) => !!l.trim());
  if (at < 0 || lines[at].trim() !== head) return src;
  return lines
    .slice(at + 1)
    .join('\n')
    .replace(/^(?:[ \t]*\r?\n)+/, '');
}

/// 过程文本（思考行）里的代码切段：只认 ``` 围栏和行内 `` `x` ``，其余原样。
///
/// 切出来的是**一段段纯文本**，交给调用方画 `<pre>` / `<code>` —— 绝不走 `{@html}`：
/// 思考原文里出现 `<button>`、`<div>` 是常事（模型在琢磨 DOM），当 HTML 解析会凭空长出
/// 能点的控件。用户要的是「代码看得出是代码」，是排版，不是渲染能力（2026-11-03）。
///
/// 流式友好：围栏没闭合时（只有开头的 ```），后半段直接当代码 —— 比「等闭合了再整体变样」稳。
///
/// ⚠️ `live` = 这段还在长（正在流）。这时候**一律不切**，原样一段纯文本摊出去：切段算的是
///    「整串」，多来一个反引号就可能在同一个下标上换型（普通字 ↔ `<code>` 元素，两者字宽不
///    一样）⇒ 每一行重新折一次，肉眼就是停不下来的重排（2026-11-04 用户报的展开思考那块）。
///    写完那一拍再排版，只重排一次 —— 正文那边本来就是这规矩（html 还没到先按纯文本垫着）。
export type CodePart = { kind: 'text' | 'inline' | 'block'; text: string };

export function codeParts(src: string, live = false): CodePart[] {
  const out: CodePart[] = [];
  if (live) return src ? [{ kind: 'text', text: src }] : out;
  // 行内代码：`split` 带捕获组 ⇒ 奇数下标就是反引号里的内容。
  const inline = (s: string) => {
    s.split(/`([^`\n]+)`/g).forEach((piece, i) => {
      if (piece) out.push({ kind: i % 2 ? 'inline' : 'text', text: piece });
    });
  };
  const fence = /```[^\n]*\n?([\s\S]*?)(?:```|$)/g;
  let from = 0;
  for (let m = fence.exec(src); m; m = fence.exec(src)) {
    inline(src.slice(from, m.index));
    const body = (m[1] ?? '').replace(/\n+$/, '');
    if (body) out.push({ kind: 'block', text: body });
    from = fence.lastIndex;
  }
  inline(src.slice(from));
  return out;
}
