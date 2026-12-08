// 会话状态:左栏列表 + 当前选中 + 发消息。
//
// ⚠️ 必须是 `.svelte.ts` 才能用 runes。
// 跟 `app.svelte.ts` 的分工:那边管「配置 / 连接 / 右栏 tab」,这里管「会话」这条主干。

import { api, ApiError, isDelta, runState, type RunDetail, type RunDisplay, type RunSteer, type Thread, type ImThreadItem, type ImOrphanItem, type LiveLine, type ToolCallRecord, type ToolEvent } from '$lib/api/client';
import type { RunChip } from '$lib/api/types';
import { applyStreamFrame, followRunStream } from '$lib/stream';
import { pushError } from '$lib/stores/errors.svelte';
import { askConfirm } from '$lib/dialog.svelte';
import { activeConnection, cfg, rightTabs, openTab, onConnectionChange } from '$lib/stores/app.svelte';
import { webUrlFor } from '$lib/webopen';
import { jsonField } from '$lib/feedEntity';
import { layout } from '$lib/stores/layout.svelte';
import { openWikiDoc, refreshWikiDoc } from '$lib/stores/wiki-doc.svelte';
import { ingestBrowserCmds } from '$lib/stores/browserCmds.svelte';
import { ingestPendingAsks } from '$lib/stores/pending.svelte';
import { registerPoll } from '$lib/polling';
import { atMs } from '$lib/time';
import { closeStream, openStream, reloadRun } from './chatStream.svelte';

// ── 左栏:会话列表 ──

export const threads = $state<{
  items: Thread[];
  /// 群会话（机器人组下的「会话任务」条目；2026-10-23 用户：「机器人做的会话任务
  /// 作为条目」）。主 `items` 不含它们（自动化专属会话都剔出去了），左栏机器人组
  /// 按这份平铺，标题用 `title`（首条派活生成、可改），不是群名 / 项目名。
  im_items: ImThreadItem[];
  /// **解绑**了的群会话（配置里算不出它属于哪个机器人哪个群：群被解散 / 机器人被删 /
  /// 换了 app_id / `chat_id` 改了 / 连接改了名）。后端以前直接静默丢掉，于是磁盘上留着
  /// 垃圾而用户看不见、也删不掉（2026-10-26 用户：「把左侧的孤儿群会话也展示出来，
  /// 方便用户删除」）。没有 `bot` / `chat_id` ⇒ 只能当普通会话打开。
  im_orphans: ImOrphanItem[];
  loading: boolean;
  /// 这条连接的第一趟列表拉取**已经落定**（拿到数据、或明确失败）。
  /// `loading` 只在它还是 false 时置真 —— 5 秒一拍的轮询不再翻 loading，
  /// 否则空列表每拍都在「还没有任务」和空白之间闪一下（2026-11-08 用户报）。
  loaded: boolean;
  error: string | null;
  /// 每条会话**此刻的真实状态**：`'running'`（正在干活）/ `'idle'`（进程活着等你输入）。
  /// **没有条目** = 没有活进程 ⇒ 界面回落到记录里的状态（stopped / ok / failed）。
  ///
  /// 唯一出口是后端 `Status::live_thread_states`：左栏转圈和 CLI 终端右上角那颗状态标
  /// 都读它 —— 两处各算一份就会出现「左边转圈、右上角已停止」（2026-10-23 用户报）。
  live: Record<string, string>;
}>({
  items: [],
  im_items: [],
  im_orphans: [],
  loading: false,
  loaded: false,
  error: null,
  live: {}
});

// ── 当前打开的会话 ──
//
// `selectedId` = 左栏点中的 thread id;`detail` = `/api/runs?thread=1` 拉的最后一轮详情
// (含 `thread[]` 上文)。界面把 `detail.thread` 平铺成对话流。

export const chat = $state<{
  /// 选中的会话 id(null = 没选,显示空态)
  selectedId: string | null;
  /// 当前会话最后一轮的详情(带上文)
  detail: RunDetail | null;
  loading: boolean;
  error: string | null;
  /// 正在跑的那一轮的 run_id(决定输入框是「发送」还是「停止」)
  runningRunId: string | null;
  /// 输入框草稿（**当前会话**的；切会话时由 drafts 仓库换入）
  draft: string;
  /// 输入框草稿的实时快照（文字 + chip），由 Composer 在每次 syncDraft 时喂进来。
  /// store 切会话时靠它把上一条会话的草稿 stash 进 drafts —— store 本身拿不到
  /// Composer 的 DOM / chips 登记表，只能靠这份纯数据中转（避免 store ↔ chips 循环依赖）。
  draftSnapshot: { text: string; chips: RunChip[] };
  /// 每条会话各自的输入框草稿（2026-11-26 用户：「输入框应该是各会话独立的」）。
  /// key = thread id，空会话 = ''。切走时存、切回时还原，互不串。
  drafts: Record<string, { text: string; chips: RunChip[] }>;
  /// 外部回填（撤回那句提问）搭在这一拍里的 chip 载荷：`draft` 的文本带着占位符
  /// （`[文件 1]`），Composer 回灌 DOM 时靠它把占位符还原成**真胶囊**，回灌完即清。
  /// ⚠️ 盖着当时那条会话的章、只有同一条会话才认 —— 队列/槽位不认会话就会飘进
  ///    另一条空对话（同 `attachQueue` 那条 2026-10-26 的教训）。
  draftChips: { target: string; items: RunChip[] };
  /// 完全访问开关(输入框底栏)
  fullAccess: boolean;
  /// 上面那段上文**还有更早的没拉**（界面画「加载更早」；拉到底了就 false）
  earlierAvailable: boolean;
  /// 正在往上补更早的轮次
  loadingEarlier: boolean;
  /// hero 目录选择器给**下一条新会话**选的目录（'' = 用连接默认目录）。
  /// 首条消息时带给后端落库；打开已有会话 / 新建会话时清掉，不会串。
  pendingDir: string;
  /// hero 客户端选择器给**下一条新会话**选的客户端（'' = 还没挑，后端兜底内置助手）。
  /// 与 pendingDir 同口径：首条消息落库后锁定，打开已有会话 / 新建会话时清掉。
  pendingClient: string;
  /// hero 里给**下一条新会话**选的 ACP 配置覆盖：键是协议 configId
  /// （`model` / `thought_level`），值是选中的 value。首条消息带给后端落库；
  /// 打开已有会话 / 新建会话时清掉，不会串（与 pendingClient 同口径）。
  pendingAcpConfig: Record<string, string>;
  /// 正在**删除**哪条会话（`null` = 没在删）。
  ///
  /// ⚠️ 删除要把那条 CLI 终端一起收掉，后端杀 PTY 会给界面补一个「进程退出」事件；
  ///    `ExecTerm` 的 `onExit` 分不清「人敲了 exit」和「我们把它删了」，会照着
  ///    「退出 ⇒ 挂回终端」那条路再拉起一次 ⇒ 会话已经被删/没记 id 的两个假错误
  ///    （2026-11-14 用户：「CLI 会话一删就弹奇奇怪怪的提示」）。删除期间禁止 resume。
  deleting: string | null;
}>({
  selectedId: null,
  detail: null,
  loading: false,
  error: null,
  runningRunId: null,
  draft: '',
  draftSnapshot: { text: '', chips: [] },
  drafts: {},
  draftChips: { target: '', items: [] },
  fullAccess: false,
  earlierAvailable: false,
  loadingEarlier: false,
  pendingDir: '',
  pendingClient: '',
  pendingAcpConfig: {},
  deleting: null
});

// ── 插话在时间线里的落点 ──────────────────────────────────────────────
//
// 运行中插话**不是**贴在提问气泡下面的一枚注脚：它发生在执行到一半，
// 就该落在那一刻的时间线上（用户右边一条独立气泡，后面才是 agent 接着干的活）。
//
// 后端记录只给 `text / at / applied`，没有「落在第几行」。所以这里在**发送那一刻**
// 记下当时的行数（`chat.detail.lines.length`），渲染按它把气泡插进流里。
// 5 秒轮询会把 `chat.detail` 整份换掉，这份旁路记忆得留着 —— 否则气泡会跳回顶部。
//
// 只对**本进程发出的**插话有效；重启 / 恢复历史时按工具调用的 `at` 近似（见 ChatPanel）。
const steerAnchors = new Map<string, { text: string; anchor: number }[]>();

/// 记下一条插话落在本轮第几行之后（`anchor` = 发送时已经渲染的行数）。
export function noteSteerAnchor(runId: string, text: string, anchor: number) {
  const list = steerAnchors.get(runId) ?? [];
  list.push({ text, anchor: Math.max(0, anchor) });
  steerAnchors.set(runId, list);
}

/// 这一轮在本进程里发过的插话落点（旧 → 新）。没有 = 历史会话，渲染时走近似。
export function steerAnchorNotes(runId: string): { text: string; anchor: number }[] {
  return steerAnchors.get(runId) ?? [];
}

const _activeWorkdir = $derived(
  (threads.items.find((t) => t.id === chat.selectedId)?.workdir ?? '').trim() ||
    // 会话还没落目录（hero 空会话 / 首条消息刚发、线程没建出来）⇒ 用 hero 目录
    // 选择器选的待选目录。已有会话打开时 openThread 把它清了，串不到老会话上。
    chat.pendingDir.trim() ||
    (cfg.data?.connection ?? []).find((c) => c.name === activeConnection.name)?.workdir?.trim() ||
    ''
);

/// 当前会话**生效的工作目录**：会话自己存的任务级目录优先（「···」菜单里改的），
/// 然后是新会话的待选目录（hero 选择器），最后回落连接的默认目录。
/// 文件面板 / 终端 / 代码变更 / 输入框附件 都按这个口径走 ——
/// 执行权限的目录边界也是它（后端 run_manual 同一套三级取值，2026-10-22）。
///
/// ⚠️ 必须是**函数**：Svelte 5 不让从 `.svelte.ts` 导出 `$derived`
///    （`derived_invalid_export`，编译期直接把 build 打挂）。响应式追踪会穿透函数调用，
///    所以 `$derived(activeWorkdir())` 照样是活的。
/// 视图里打开的那条会话（hero / 新会话 = `null`）。**档位绑会话**（2026-11-16 用户
/// 拍板：模型 / 思考强度 / 上下文档位是一整套，跟着会话走）的读写都按它定位。
///
/// ⚠️ 必须是**函数**：Svelte 5 不让从 `.svelte.ts` 导出 `$derived`
///    （同 `activeWorkdir` 那条注释）。响应式追踪会穿透函数调用。
export function sessionThread(): Thread | null {
  return chat.selectedId ? (threads.items.find((t) => t.id === chat.selectedId) ?? null) : null;
}

/// 当前**生效**的（provider, model）：会话覆盖优先，回落全局 —— 次序照后端
/// `caps::effective_provider` / `effective_model` 抄（active 留空 = 第一套**配了 key**
/// 的 provider 按字典序；active_model 留空 = verified_models[0] → models[0]）。
/// 界面上所有「现在用哪个模型」的读数（模型胶囊 / 上下文档位分母）都吃这一个，
/// 别再各自从 cfg 摸 —— 各摸各的就会跟执行那头对不上。
export function effectiveModelSel(): { provider: string; model: string } {
  const t = sessionThread();
  if (t?.model_provider && t?.model) {
    return { provider: t.model_provider, model: t.model };
  }
  const a = cfg.data?.assistant;
  const p =
    (a?.active_provider ?? '').trim() ||
    Object.keys(a?.keys ?? {})
      .filter((k) => (a?.keys?.[k]?.api_key ?? '').trim() !== '')
      .sort()[0] ||
    '';
  const key = a?.keys?.[p];
  const m =
    (a?.active_model ?? '').trim() || key?.verified_models?.[0] || key?.models?.[0] || '';
  return { provider: p, model: m };
}

/// 内置助手有没有一把可用的模型 Key —— **只用于发送前的硬拦截**：
/// 一把都没有 ⇒ 后端 `build_model` 必然失败，别先建会话再撤（2026-11-17 用户）。
/// 有 Key 但没选模型不算：后端会按 provider 的出厂默认模型跑，拦了就是误伤。
export function assistantHasKey(): boolean {
  const keys = cfg.data?.assistant.keys ?? {};
  return Object.values(keys).some((k) => (k?.api_key ?? '').trim() !== '');
}

export function activeWorkdir(): string {
  return _activeWorkdir;
}

const _activeClient = $derived(
  (threads.items.find((t) => t.id === chat.selectedId)?.client ?? '').trim() ||
    // 会话还没落客户端（hero 空会话 / 首条消息刚发）⇒ 用 hero 客户端选择器选的待选值
    chat.pendingClient.trim() ||
    'assistant'
);

/// 当前会话**生效的客户端**：会话自己存的优先（起会话时定下的，之后锁定 —— 客户端
/// 跟着会话走，连接上不再有 client 一说；后端 run_manual 同一套两级取值，2026-10-22），
/// 然后是新会话待选值（hero 选择器），都没有 ⇒ 内置助手。
/// 「本机 CLI 会话」的判定（隐藏 Composer 那排胶囊 / 换内嵌终端）都按它走。
export function activeClient(): string {
  return _activeClient;
}

// ── 上文的**分页**口径 ──
//
// 一次拉全量（后端 30 轮上限）能到 1.75MB ⇒ 打开先取一页，滚近顶部自动补页
// （2026-11-15 用户：按钮去掉；4/6 的一页太短，感知上等于没有分页 —— 页提到 15，
//   重会话两页就到后端上限，轻会话一页装下根本见不到补页）。
// 「更早的一页」锚在**当前最早那一轮的 run_id** 上问：后端 `thread_candidates` 按
// `list_key <= 锚` 筛，再取尾部 N 轮 ⇒ 拿回来的正好是「锚之前的那几轮」，最后一项还是锚自己。
// 占用估算（那个圆圈）不受影响 —— ui.rs 里 `usage_turns` 恒用全量口径。
export const INITIAL_TURNS = 15;
export const EARLIER_PAGE = 15;

/// 平铺出来的对话行:每一轮 = 用户那句 + AI 那几行。
///
/// 工具行额外带 `toolCall`（名字 / hint / 在跑-成-败 / diff）—— 2026-10-20 用户：
/// 「工具调用、命令执行等等，都要在前面有不同含义的 icon，然后有 loading」+
/// 「文件名需要可点击……diff 数量需要可点击」。`is_error===null` = 在跑 ⇒ spinner。
/// 关联口径：`tool_line` 拼的文本是 `{name} · {hint}`，跟 `ToolCallRecord.name/hint` 对上。
export interface ChatTurn {
  /// 这一轮的 run(拿 id / status / at / prompt)
  run: {
    id: string;
    at: string;
    status: string;
    /// 触发来源：`manual.run` = 人开口；其余（schedule.run / unattended.* /
    /// task.mentioned / doc.mentioned / im.*）= 自动化轮。样式据此区分（2026-11-26 用户）。
    event_type?: string | null;
    /// 自动化轮的事件标题（「定时任务 · xxx」/ actor_name），徽标上显示。
    trigger_summary?: string | null;
    trigger_actor?: string | null;
    prompt?: string | null;
    /// 这一轮附带的文件（相对工作目录，按放置顺序）—— 气泡里画 chip 用
    attachments?: string[] | null;
    /// 输入框里原样（文字 + chip）—— 气泡按它回显；老记录没有
    display?: RunDisplay | null;
    /// 外部 CLI 在真终端里跑（`terminal: true`）⇒ 中栏内嵌终端实时显示
    terminal?: boolean;
    /// 这一轮走 ACP（外部 CLI 的结构化流）⇒ 按内置助手那样画消息列表 + 输入框，不是终端
    acp?: boolean;
    /// ⚠️ 已结束终端的 scrollback 原文（含 ANSI）**不在这一轮里** —— 由 `ExecTerm`
    /// 按 run id 自己去 `/api/runs/output` 取。轮次是瘦的：平铺几十轮不该背着几百 KB。
    /// 这一轮组装上文时**压缩掉了几轮**（后端 `RunRecord.compressed_dropped`）。
    /// 只当「压缩发生过」的标记用：时间线画一行居中淡字，不显示数字（2026-10-28 用户）。
    compressed_dropped?: number | null;
    /// 压出来的那份摘要正文 —— 上面那行「上下文已压缩」点开看的就是它。
    compressed_summary?: string | null;
    /// 摘要正文的 markdown 渲染结果（HTML），后端读时现渲 —— 卡片按它走 md-body。
    compressed_summary_html?: string | null;
    /// 这一轮**连不上的 MCP server**（一条一句，后端 `RunRecord.mcp_errors`）——
    /// 轮次顶上那一行「MCP 没连上」读它，点开才是原文。
    mcp_errors?: string[] | null;
    /// 这一轮的过程**没写进会话链**时的原因（后端 `RunRecord.chain_error`）——
    /// 轮次顶上那条告警黄条读它（后果不是这一轮失败，而是下一轮不记得这一段）。
    chain_error?: string | null;
    /// 这一轮花掉的 token（只有内置助手有；外部 CLI 没有）。
    input_tokens?: number | null;
    output_tokens?: number | null;
    /// 上面那笔输入里有多少是读缓存（模型商报的；没报 = 缺省）。
    cached_input_tokens?: number | null;
    /// 最后一次发出去的那次请求的输入 token（上下文有多满看它）。
    peak_input_tokens?: number | null;
    /// 这一轮的结果说明（`RunRecord.detail`）—— 失败时是**唯一**能看到原因的地方：
    /// CLI 会话点开是终端，失败原因没有第二个落点，只能靠这条（2026-10-28 用户：
    /// 「无人值守失败要提示」，那 11 轮额度超限当时界面上只有「退出码 1」）。
    detail?: string | null;
    /// 这一轮**是谁在干活**：内置助手 ⇒ `builtin: true`；ACP ⇒ `program` 是 client id；
    /// 老的外置 CLI 记录 ⇒ `program` 是命令名。回复底部那行按它画 agent 标识。
    builtin?: boolean;
    program?: string;
    /// 这一轮实际用的模型 id（内置 / ACP 都有；老记录缺省）—— 回复底部那行标它。
    model?: string | null;
    /// 这一轮**执行中**用户插的话（后端 `RunRecord.steers`）—— 按发送时刻插进
    /// 这一轮的时间线里（右边独立气泡），`applied=false` 时带「待生效 / 未生效」标记。
    steers?: RunSteer[] | null;
  };
  /// AI 输出行
  lines: {
    kind: string;
    text: string;
    html?: string | null;
    /// 只有 kind==='tool' 且能对上结构化记录时才有
    toolCall?: ToolCallRecord;
  }[];
}

/// 把 `detail.thread`(每轮 run + lines)转成界面用的对话流。
/// 没有 `thread`(第一轮 / 没带 `?thread=1`)时退化成「只有当前这一轮」。
///
/// ⚠️ **撤回占位行（`revoked`）不进对话流**：它只留着 prompt、没有任何输出，画出来就是
/// 「你的问题 + 等待输出…」的幽灵轮次（2026-10-24 用户报）。占位行是给机器人时间线画
/// 「已撤回」卡用的，对话这边撤回 = 这轮不存在。
export function turns(): ChatTurn[] {
  const d = chat.detail;
  if (!d) return [];
  const list = d.thread && d.thread.length > 0 ? d.thread : [{ run: d, lines: d.lines }];
  return list.filter((t) => !t.run.revoked).map((t) => {
    // 2026-10-21：tool_calls 落盘后**每轮都带**（`ThreadTurn.tool_calls`），回显也能对上记录、
    // 展开看入参/出参/diff。最后一轮优先用 `d.tool_calls`（实时那份更全，比如还在跑的工具）。
    const calls = t.run.id === d.id ? (d.tool_calls ?? t.tool_calls ?? []) : (t.tool_calls ?? []);
    const used = new Array(calls.length).fill(false);
    const findCall = (text: string): ToolCallRecord | undefined => {
      for (let i = 0; i < calls.length; i++) {
        if (used[i]) continue;
        const c = calls[i];
        if (text === c.name || text.startsWith(`${c.name} · `)) {
          used[i] = true;
          return c;
        }
      }
      return undefined;
    };
    return {
      run: {
        id: t.run.id,
        at: t.run.at,
        status: runState(t.run),
        event_type: t.run.event_type,
        trigger_summary: t.run.trigger?.summary,
        trigger_actor: t.run.trigger?.actor_name,
        prompt: t.run.prompt,
        attachments: t.run.attachments,
        display: t.run.display,
        terminal: t.run.terminal,
        acp: t.run.acp,
        // 压缩标记要搬过来：模板读的是 `turn.run.compressed_dropped`（不是 `t.run`）
        compressed_dropped: t.run.compressed_dropped,
        // 摘要正文同一条路：模板读 `turn.run.compressed_summary`
        compressed_summary: t.run.compressed_summary,
        compressed_summary_html: t.run.compressed_summary_html,
        // 「这一轮少连了哪几条 MCP」同一条路：模板读 `turn.run.mcp_errors`
        mcp_errors: t.run.mcp_errors,
        // 同一件事的另一半：过程没进会话链时的原因（模板读 `turn.run.chain_error`）
        chain_error: t.run.chain_error,
        // 每轮真实用量：回复底部那行「输入 / 输出」读的就是这几格（`turnUsage`）。
        // ⚠️ 这里不搬，模板永远读到 `undefined` ⇒ 一个 token 都不显示。
        input_tokens: t.run.input_tokens,
        output_tokens: t.run.output_tokens,
        cached_input_tokens: t.run.cached_input_tokens,
        peak_input_tokens: t.run.peak_input_tokens,
        // 失败原因同理：模板读 `turn.run.detail`
        detail: t.run.detail,
        // 「这一轮是谁在干活」：执行中那句状态独白要按它选主语（内置 ⇒ Projecty，
        // 外部 CLI ⇒ 它的命令名）。漏了这两项，那句话就只剩占位符。
        builtin: t.run.builtin,
        program: t.run.program,
        // 这一轮用的模型 id：回复底部那行（`.ai-meta`）的第一个标签。
        model: t.run.model,
        // 插话同 tool_calls 一条路：最后一轮优先用 `d` 上那份（刚送达的先在内存里）。
        steers: t.run.id === d.id ? (d.steers ?? t.run.steers) : t.run.steers
      },
      lines: t.lines.map((l) =>
        l.kind === 'tool'
          ? { kind: l.kind, text: l.text, html: l.html, toolCall: findCall(l.text) }
          : { kind: l.kind, text: l.text, html: l.html }
      )
    };
  });
}

// ── 加载 ──

/// `quiet` = 轮询拉取（5 秒一趟）：拉失败保持上一拍，不弹错误弹窗 —— 不然
/// 轮询每次失败都刷一个弹窗（同 bots.svelte.ts pollImStatus 的「别吵」口径）。
export async function loadThreads(quiet = false) {
  const conn = activeConnection.name;
  if (!conn) {
    threads.items = [];
    threads.im_items = [];
    threads.im_orphans = [];
    threads.live = {};
    return;
  }
  if (!threads.loaded) threads.loading = true;
  threads.error = null;
  try {
    const r = await api.threads(conn);
    // 这期间切了连接 ⇒ 这份是上一条身份的，别写进新连接的作用域。
    if (conn !== activeConnection.name) return;
    threads.items = r.items;
    threads.im_items = r.im_items ?? [];
    threads.im_orphans = r.im_orphans ?? [];
    threads.live = r.live ?? {};
    threads.loaded = true;
  } catch (e) {
    if (quiet) return;
    if (conn !== activeConnection.name) return;
    threads.error = e instanceof Error ? e.message : String(e);
    threads.loaded = true; // 失败也算落定：别再转圈，把错误摆出来
    pushError('promise', `会话列表加载失败:${threads.error}`);
  } finally {
    if (conn === activeConnection.name) threads.loading = false;
  }
}

/// 人打开了这条会话 ⇒ 消掉左栏那颗「有结果没看」的橙点。**唯一的清标点**。
///
/// 两个入口都走这里：[`openThread`]（普通会话 / 已解绑的群会话 / 定时任务的专属会话）、
/// `openBotTimeline`（群会话不进 `openThread`，它自己认「正在看哪个群」）。
/// 本地先抹、再发请求：橙点当场没了，不等下一拍列表轮询（≤5s）；后端那份落了盘，
/// 重启 / 换个窗口也不会复活。
/// ⚠️ 每次都发 —— 别看本地有没有点就跳过：定时任务的专属会话**不在** `threads.items` 里
///    （后端把它从主列表剔了），只看本地会漏掉那一行的清除。后端 `mark_read` 本来就
///    「已经干净 ⇒ 不写盘」，多发一次不脏数据。
export function markThreadRead(threadId: string) {
  const conn = activeConnection.name;
  if (!conn || !threadId) return;
  const lit = (x: { id: string; unread?: boolean }) => x.id === threadId && !!x.unread;
  // 本地有点才改写列表（点开一条本来就没点的会话不该让整个左栏重排一次）。
  if (
    threads.items.some(lit) ||
    threads.im_items.some(lit) ||
    threads.im_orphans.some(lit)
  ) {
    const clear = <T extends { id: string; unread?: boolean }>(xs: T[]) =>
      xs.map((x) => (lit(x) ? { ...x, unread: false } : x));
    threads.items = clear(threads.items);
    threads.im_items = clear(threads.im_items);
    threads.im_orphans = clear(threads.im_orphans);
  }
  void api.readThread(conn, threadId).catch(() => {});
}

// ── 输入框草稿：按会话各自记住（2026-11-26 用户）────────────────────────
//
// 「输入框是各会话独立的」：在 A 拖入的消息 / 打的字，切到 B 看不到，切回 A 还在。
// `drafts` 是仓库，key = thread id（空会话 = ''）；`chat.draft` 只是**当前**那一份的镜像。
// Composer 每次输入把 {文字 + chip} 快照喂进 `draftSnapshot`（它拿得到 DOM / chips，
// store 拿不到），切会话时 store 靠这份快照 stash，再通过 `draftChips`（带 target 会话章）
// 把目标会话那份回灌给重建后的 Composer —— 沿用撤回回填那套已验证的回灌通道。

/// Composer 每次 syncDraft 时把当前 {文字 + chip} 喂进来，实时存进当前会话名下。
/// 这样草稿仓库永远和输入同步：发完消息 clearEditor 喂空 ⇒ 仓库这条也清空，
/// 切走再切回不会重现已发出去的草稿（不用额外的「发送后清仓库」钩子）。
export function updateDraftSnapshot(text: string, chips: RunChip[]) {
  chat.draftSnapshot = { text, chips: chips.map((c) => ({ ...c })) };
  const key = chat.selectedId ?? '';
  // 空草稿直接删条目，别让 drafts 里堆一堆空壳
  if (!text.trim() && !chips.length) delete chat.drafts[key];
  else chat.drafts[key] = { text, chips: chat.draftSnapshot.chips };
}

/// 把某条会话的草稿载入成当前 `chat.draft` + `chat.draftChips`，交给重建后的
/// Composer 回灌 DOM。`target` 盖目标会话章 —— 只有它认这份载荷，读完即清。
function loadDraft(key: string) {
  const saved = chat.drafts[key];
  chat.draft = saved?.text ?? '';
  chat.draftChips = { target: key, items: saved?.chips ?? [] };
}

/// 「这次打开是第几代」—— 用来作废**在途**的异步拉取。
///
/// ⚠️ 2026-10-27 用户报：「选中一个会话，然后删除它，中栏还停留在老会话记录上」。
///    真因是竞态：`openThread` 里 `api.runList` / `api.run` 要几百毫秒，这期间用户把
///    这条会话删了（`deleteThread` → `newThread()` 把 `chat.detail` 清成 null），
///    **在途的请求回来又把旧对话写了回去** ⇒ 左栏没这条了、中栏还挂着它的内容。
///    每次「打开 / 新建 / 删除」都 `++`，异步回来先比代次，不是当前代就直接认输。
let openGen = 0;

/// 打开一条会话:拉它所在线程的最后一轮(只带最近几轮上文),然后挂 SSE 跟实时输出。
export async function openThread(threadId: string) {
  const conn = activeConnection.name;
  if (!conn) return;
  // 草稿仓库由 Composer 实时同步（updateDraftSnapshot），切会话只需换入目标那份。
  // 领这一代的号 —— 下面每个 await 之后都要验一次（见 `openGen` 的注释）。
  const gen = ++openGen;
  chat.selectedId = threadId;
  loadDraft(threadId);
  // 打开 = 看过了：把左栏那颗橙点消掉（[`markThreadRead`]，唯一清标点）。
  markThreadRead(threadId);
  chat.loading = true;
  chat.error = null;
  chat.earlierAvailable = false;
  // 已有会话以自己的目录 / 客户端为准：清掉 hero 待选值，别让 activeWorkdir/activeClient 串过来
  chat.pendingDir = '';
  chat.pendingClient = '';
  chat.pendingAcpConfig = {};
  closeStream();
  // 先把上一条会话的内容收掉：拉取那几百毫秒里标题栏已经是新会话了，
  // 内容还挂着旧会话 = 「串会话」的观感（2026-10-20 用户报的同类问题）。
  chat.detail = null;
  try {
    // 拉这条会话的最新一轮：决定「是内置还是 CLI / 还在不在跑」。
    // ⚠️ 不再翻几十条历史找 cli_session_id —— 那玩意现在存在**会话**上（thread.cli_session_id），
    //    会话级、只写一次，跟「哪一轮」无关（2026-10-23：拉起终端不是一轮，id 跟会话走）。
    // ⚠️ 撤回后历史末尾是一条 revoked 占位行 ⇒ 它不配当「当前这一轮」，取最近一条真的。
    const page = await api.runList(conn, { thread: threadId, limit: 3 });
    // 这期间用户换了会话 / 删了这条 / 新建了一条 ⇒ 这次结果已经过期，别往中栏写。
    if (gen !== openGen) return;
    const latest = page.items.find((x) => !x.revoked) ?? page.items[0];
    if (!latest) {
      chat.detail = null;
      return;
    }
    await loadTurns(latest.id, INITIAL_TURNS, gen, threadId);
    if (gen !== openGen) return;
    // running 或 idle（答完停在输入框的交互式 CLI）都算「还连着」——后者随时会接着出输出。
    const st = runState(latest);
    if (st === 'running' || st === 'idle') {
      // 首次发起的那条 PTY 还活着 ⇒ 中栏连它（按 run_id）。
      chat.runningRunId = latest.id;
      openStream(latest.id);
      return;
    }
    // ACP-only：已结束的会话停在消息列表（没有 CLI 终端可重开）。
    chat.runningRunId = null;
  } catch (e) {
    chat.error = e instanceof Error ? e.message : String(e);
    pushError('promise', `会话打开失败:${chat.error}`);
  } finally {
    // 过期的那一代别去动全局 loading —— 新一代可能正开着。
    if (gen === openGen) chat.loading = false;
  }
}

/// 发现"当前会话被后台自发起了新一轮"并接上它的实时流（2026-11-26 用户）。
/// 人自己发的轮走 `sendMessage → openStream`；无人值守 / 定时任务由后端起 run，
/// 前端没有发起方 ⇒ 只能靠轮询在这里认出新的 running run，切过去再订阅 SSE。
/// 不这么做的话，中栏一直停在旧 detail，直到某次重拉整份详情才"执行完才冒出输出"。
let syncingLiveRun = false;
export async function syncLiveRun() {
  const conn = activeConnection.name;
  const tid = chat.selectedId;
  if (!conn || !tid || syncingLiveRun) return;
  // 已经有这一轮在跑 + 订阅着 ⇒ 交给它自己的轮询 / SSE，别抢
  if (chat.runningRunId) return;
  syncingLiveRun = true;
  const gen = openGen;
  try {
    const page = await api.runList(conn, { thread: tid, limit: 1 });
    if (gen !== openGen || conn !== activeConnection.name || tid !== chat.selectedId) return;
    const latest = page.items.find((x) => !x.revoked) ?? page.items[0];
    if (!latest) return;
    // 还是当前显示的那轮 / 已经结束的旧轮 ⇒ 不动。只追**新的、正在跑的**那一轮。
    if (latest.id === chat.detail?.id) return;
    if (runState(latest) !== 'running') return;
    chat.runningRunId = latest.id;
    await loadTurns(latest.id, INITIAL_TURNS, gen, tid);
    if (gen !== openGen || tid !== chat.selectedId) return;
    openStream(latest.id);
    void loadThreads();
  } catch {
    // 轮询里静默：拉不到就下一拍再试，不弹窗打断人
  } finally {
    syncingLiveRun = false;
  }
}

/// 拉某一轮 + 它前面 `n` 轮上文。拿到 `n` 轮满 = 可能还有更早的（后端是「取尾部 n 轮」）。
///
/// `gen` = 调用方那一代的号（见 `openGen`）。省略 = 不管代次（流式重拉那条路自己校验）。
async function loadTurns(runId: string, n: number, gen?: number, threadId?: string) {
  const conn = activeConnection.name;
  if (!conn) return;
  const d = await api.run(conn, runId, true, n, threadId ? { threadId } : undefined);
  if (gen !== undefined && gen !== openGen) return;
  // 拉取期间换了连接 ⇒ 这一轮属于上一条身份，不能写进新连接的中栏。
  if (conn !== activeConnection.name) return;
  chat.detail = d;
  chat.earlierAvailable = (d.thread?.length ?? 0) >= n;
}

/// 往上补一页更早的上文。锚 = 当前**最早**那一轮（它的上一页就在它前头）。
/// 后端返回的列表最后一项就是锚自己（`<= 锚` 再取尾部）⇒ 丢掉，剩下的插到最前面。
export async function loadEarlierTurns() {
  const conn = activeConnection.name;
  const d = chat.detail;
  if (!conn || !d) return;
  const first = d.thread?.[0];
  if (!first) return;
  chat.loadingEarlier = true;
  try {
    const older = await api.run(conn, first.run.id, true, EARLIER_PAGE + 1, {
      threadId: first.run.thread_id ?? chat.selectedId ?? undefined
    });
    const fresh = older.thread ?? [];
    // 拿得比要的多 ⇒ 还有更早的；刚好等于或更少 ⇒ 到底了
    chat.earlierAvailable = fresh.length > EARLIER_PAGE;
    // 后端 `thread_from` 的契约：返回列表的**最后一项就是锚自己**（选中那条）。
    // 所以无论是否到底，都必须丢掉它再往前插 —— 只有「没到底」那一支 slice 掉锚，
    // 「到底」那支（fresh <= EARLIER_PAGE）整段原样插入会把锚再插一遍：d.thread[0]
    // 本来就是这条锚，于是两个 turn 同 run.id，keyed each `(turn.run.id || ti)` 直接
    // each_key_duplicate 崩整页（2026-11-21 用户截图：往回翻对话到最顶部就报错，
    // 正是翻到最后一页走了这一支）。
    const add = fresh.slice(0, fresh.length - 1);
    if (add.length) d.thread = [...add, ...(d.thread ?? [])];
  } catch (e) {
    pushError('promise', `更早的上下文加载失败:${e instanceof Error ? e.message : String(e)}`);
  } finally {
    chat.loadingEarlier = false;
  }
}

// ── 发消息 ──

/// 发一条消息。`threadId` 为空 = 新建会话(前端生成 id)。
///
/// `attachments` = 这一轮附带的文件（相对工作目录，按放置顺序）—— **只进记录**：
/// 气泡据此把 prompt 里的裸路径还原成 chip。喂给模型的仍然是 prompt 里的路径。
///
/// 返回 `false` = 这一轮没发出去：调用方据此**别清输入框**，草稿和 chip 原样还给用户。
export async function sendMessage(
  prompt: string,
  threadId?: string,
  images: string[] = [],
  attachments: string[] = [],
  display?: RunDisplay
): Promise<boolean> {
  const conn = activeConnection.name;
  if (!conn) return false;
  const text = prompt.trim();
  if (!text) return false;

  // ── 运行中插话：不另起一轮 ──────────────────────────────────────────
  // 正在跑 + 中栏摆着的正是这一轮 + 内置助手 ⇒ 回车是「插话纠正」：送进这一轮的
  // 收件箱，执行循环做完当前步骤在段界注入。CLI 轮自己有终端能打字；切去了别的
  // 会话（detail 对不上）⇒ 走下面的正常发送。
  const steerId = chat.runningRunId;
  if (steerId && chat.detail?.id === steerId && activeClient() === 'assistant') {
    if (images.length) {
      pushError('promise', '运行中的插话只支持文字，要发图片先停止这一轮');
      return false;
    }
    chat.draft = '';
    // 落点 = 发送这一刻时间线上已有的行数。气泡先摆在这儿，agent 之后吐的字接在它下面。
    const anchor = chat.detail?.lines?.length ?? 0;
    try {
      await api.steerRun(conn, steerId, text);
      noteSteerAnchor(steerId, text, anchor);
      // 气泡立刻摆出来，不等下一拍轮询；轮询拿到后端那份（含 applied 翻转）自然对上。
      if (chat.detail?.id === steerId) {
        chat.detail.steers = [
          ...(chat.detail.steers ?? []),
          { text, at: new Date().toISOString(), applied: false }
        ];
        // 插话即「这些卡不答了」：后端 push_steer 已按没答收掉这一轮挂着的卡，
        // 这里本地同步摘掉，跟 ApprovalBar 点按钮后那一拍一样，别等下一轮轮询
        // （用户报的就是「卡出来后插话，卡不走」——要当场消失）。
        chat.detail.approvals = [];
      }
      return true;
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      // 这一轮恰好刚结束 ⇒ 这句话当新消息发出去（不让人再敲一次回车）。
      const ended = e instanceof ApiError && e.status === 409 && msg.includes('已经结束了');
      if (!ended) {
        pushError('promise', `插话失败:${msg}`);
        return false;
      }
      chat.runningRunId = null;
    }
  }

  // 没配模型 Key ⇒ 别发出去：后端会先建一轮、失败再撤，界面一闪而过。
  // 入口直接拦：不生成 thread id、不清草稿、不动任何会话状态，只弹一次统一错误框。
  // CLI 会话不需要模型 Key（跑的是本机命令行），只拦内置助手。
  if (cfg.data && activeClient() === 'assistant' && !assistantHasKey()) {
    pushError('ui', '还没配模型，先去设置里配一把');
    return false;
  }

  // 新建会话:生成 id(后端 `threads::ensure` 会用这个 id 建元信息)
  const tid = threadId || crypto.randomUUID();
  // 换了会话(新建 / 从别的会话跳过来)。
  // ⚠️ **先不要**把 `chat.selectedId` 切到新 id：中栏是 `{#if !selectedId && !detail}`
  //    画的 hero，一写就整块重挂 —— 发送失败时输入框和 chip 已经没了，「草稿还给你」
  //    也还不回去（2026-10-26 实测）。等 `POST /api/run` 真拿到 run_id 再切。
  const switched = tid !== chat.selectedId;

  chat.draft = '';
  try {
    const r = await api.send({
      connection: conn,
      prompt: text,
      thread_id: tid,
      full_access: chat.fullAccess,
      // 新会话（没传 threadId）：hero 目录选择器选的目录，后端三级解析后落库成
      // 这条会话的任务级目录。已有会话不带 —— 它以自己存的目录为准。
      workdir: !threadId && chat.pendingDir.trim() ? chat.pendingDir.trim() : undefined,
      // 新会话的客户端（hero 客户端选择器）：与 workdir 同口径，首条消息落库后锁定。
      client: !threadId && chat.pendingClient.trim() ? chat.pendingClient.trim() : undefined,
      // 本地待生效的 ACP 配置档（模型 / 思考档）：只要选了就带上，由后端按显式选择落库。
      // 不再以 !threadId 为条件 —— "界面已显示会话、chips 还没刷新出会话"的窗口里，选择
      // 会先落进 pendingAcpConfig，若这里因 threadId 有值而不带，后端就拿不到（2026-11-21
      // 模型不同步那次）。前端已保证已有会话的后续修改走 setThreadAcpConfig 直接写后端，
      // 不会进 pending，所以带它不会冲掉已有会话的配置。
      acp_config:
        Object.keys(chat.pendingAcpConfig).length ? chat.pendingAcpConfig : undefined,
      // 拖进来的图片：相对工作目录的路径（后端 `load_image` 自己拼）
      images: images.length ? images : undefined,
      // 附件清单（文件 + 图片，按放置顺序）：只给记录用，气泡里画 chip
      attachments: attachments.length ? attachments : undefined,
      // 输入框里原样（文字 + chip）：只给记录用，气泡按它回显
      display: display && (display.text.trim() || display.chips?.length) ? display : undefined
    });
    if (r.run_id) {
      // 本地待生效的 ACP 配置已经随这条消息带给后端落库，清掉便签：下一轮以会话存的
      // 为准，免得旧值一直挂着、切走再回来又把它当"这次的选择"重发一次。
      chat.pendingAcpConfig = {};
      // 这期间用户切了连接 ⇒ 这一轮属于上一条身份，不能挂到新连接的中栏上
      // （消息已经发出去了，执行会在原来那条连接上继续）。
      if (conn !== activeConnection.name) return true;
      // ⚠️ `POST /api/run` 只回 run_id,执行是后台起的,**起跑前还要打快照** ⇒
      //    头一小段 `/api/runs` 必然 404。这里记「刚发的那轮」,静默重试等它出现。
      if (switched) {
        // 真的发出去才切会话（清旧 history 的时机也挪到这里，见 `switched` 的注释）
        chat.selectedId = tid;
        chat.detail = null;
        chat.earlierAvailable = false;
      }
      chat.runningRunId = r.run_id;
      await waitForRun(r.run_id);
      // 连流优先：会话列表拉取（要读盘、可能几百 ms）放到连流之后，
      // 让 SSE 尽早接上 —— 模型的逐字增量推得比想象中早，晚一拍就只剩快照，
      // 用户看到的就是「先空白、再整轮冒出来」。
      openStream(r.run_id);
      void loadThreads();
    }
  } catch (e) {
    pushError('promise', `发送失败:${e instanceof Error ? e.message : String(e)}`);
    // 没发出去就别留痕迹：新建会话这一条后端**根本没落库**（`threads::ensure` 排在
    // 并发闸之后），界面也不该停在一个不存在的会话 id 上（2026-10-23 用户报「左栏多一条空会话」）。
    // 草稿由调用方保留（这里只有拼好的 `text`，回填会把元素/控制台附录塞回输入框）。
    if (switched) {
      chat.selectedId = null;
      chat.detail = null;
    }
    return false;
  }
  return true;
}

/// 轮询等这一轮出现在 `/api/runs` 里(快照期间它不在)。
///
/// ⚠️⚠️ 超时**不弹窗**（2026-11-21 用户截图后定的铁律）：错误只在会话现场的红条就地显示，
/// 绝不弹居中框把同一句话重演一遍。超时也不能留空 —— 后面的 `loadThreads()` + `openStream()`
/// 照常跑，SSE 会把这一轮（含失败态和红条）推过来。真正取不到 run 的极端情况下，中栏顶多
/// 停在空态，也好过弹一个对用户毫无帮助、还把「就地报错」破坏掉的居中框。
async function waitForRun(runId: string, tries = 20) {
  const conn = activeConnection.name;
  if (!conn) return;
  const threadId = chat.selectedId ?? undefined;
  for (let i = 0; i < tries; i++) {
    try {
      // ⚠️⚠️ 这里**绝不能带 `?thread=1`**（即 `api.run` 第 3 参必须为 false）。
      // 带 thread 会触发后端读整条会话历史 + 配置 + 算占用（`thread_window_and_usage`），
      // 老会话上要 1~2 秒，且这条 run 没落进历史文件前会 404 重试 —— 等它成功，模型
      // 早已说完，openStream 连上只拿到全量快照 ⇒ 用户看到「先空白、再整轮突现」。
      // 2026-11-21 日志铁证：首字 48.964、说完 49.827，而读历史 50.035、连流 50.107。
      // 连流只要一个「id 对得上」的骨架：用不带 thread 的轻量请求，run 一登记就返回。
      const d = await api.run(conn, runId, false, undefined, {
        lines: true,
        threadId
      });
      if (conn !== activeConnection.name) return;
      chat.detail = d;
      chat.earlierAvailable = false;

      // 上文（thread 数组 + 占用）放后台慢慢补，绝不挡 SSE 连流。补的时候**只换 thread**，
      // 并把正在流入的 live lines 接回去 —— 否则一次全量 detail 覆盖会把 SSE 刚写的正文吞掉。
      void (async () => {
        try {
          const full = await api.run(conn, runId, true, INITIAL_TURNS, { threadId });
          if (conn !== activeConnection.name) return;
          const cur = chat.detail;
          if (!cur || cur.id !== runId) return;
          // 与 liveLines 同一口径：有上文时最后一轮才是正文持有者。
          const curLast = cur.thread?.[cur.thread.length - 1];
          const live = curLast && curLast.run.id === runId ? curLast.lines : cur.lines;
          const fullLast = full.thread?.[full.thread.length - 1];
          if (fullLast && fullLast.run.id === runId) fullLast.lines = live;
          full.lines = live;
          full.lines_version = cur.lines_version;
          full.lines_truncated = cur.lines_truncated;
          if (cur.context && !full.context) full.context = cur.context;
          if (chat.detail?.id === runId) chat.detail = full;
          chat.earlierAvailable = (full.thread?.length ?? 0) >= INITIAL_TURNS;
        } catch {
          // 后台补上文失败就算了：正文不受影响，终态轮询还会兜一次。
        }
      })();
      return;
    } catch {
      await new Promise((r) => setTimeout(r, 250));
    }
  }
}

/// 停止之后**等状态真的翻过来**。
///
/// ⚠️ `api.stopRun` 只是**置一个停止意图**：内置助手没有子进程，执行循环每 200ms 自己
///    读一次 `stop_requested`（`runner::spawn_run_builtin`）—— 请求返回时状态**往往还是
///    `running`**。原来这里紧跟一次 `reloadRun`，它看到 running 就什么都不做；而
///    `runningRunId` 已经被清掉 ⇒ 5 秒轮询再也不会来，画面永久停在「正在执行中 · Ns」
///    + 思考转圈（2026-10-24 用户报）。
///
/// 所以自己盯一会儿（最多 3 秒，状态真的翻了 `reloadRun` 会顺手收流 + 收尾）；盯不到
/// （卡在长工具调用 / 模型流里出不来）就把 `runningRunId` **还回去**，让轮询接手 ——
/// 宁可慢一点，也不能假装停了。
async function settleAfterStop(runId: string, tries = 12) {
  for (let i = 0; i < tries; i++) {
    await reloadRun(runId, true);
    const d = chat.detail;
    if (!d || d.id !== runId) return;
    const st = runState(d);
    if (st !== 'running' && st !== 'idle') return;
    await new Promise((r) => setTimeout(r, 250));
  }
  // 期间用户可能又发了一条（`runningRunId` 已是新的）—— 那就别覆盖。
  if (!chat.runningRunId) chat.runningRunId = runId;
}

/// 停掉当前执行。
///
/// 防双击（2026-10-21 用户：「点了一次没反应，我又点了一次，结果弹 404」）：
/// ① 发请求前先清 `runningRunId` —— 按钮立刻变回「发送」，第二次根本点不到停止；
/// ② 后端「已经结束了」的 404 当**已经停了**处理（再拉一次详情收尾），不弹错误。
export async function stopCurrent() {
  const conn = activeConnection.name;
  const rid = chat.runningRunId;
  if (!conn || !rid) return;
  chat.runningRunId = null;
  try {
    await api.stopRun(conn, rid);
    await settleAfterStop(rid);
  } catch (e) {
    const msg = e instanceof Error ? e.message : String(e);
    if (msg.includes('404') || msg.includes('已经结束') || msg.includes('Not Found')) {
      // 已经结束了 ⇒ 拉一次最新的（状态翻成 ok/failed/stopped），别弹「停止失败」吓人。
      // 仍走 `settleAfterStop`：后端说「结束了」和详情里翻成 stopped 之间也可能差一拍。
      await settleAfterStop(rid);
      return;
    }
    // 真失败 ⇒ 把按钮还回去（还在跑），让人能再试
    chat.runningRunId = rid;
    pushError('promise', `停止失败:${msg}`);
  }
}

// ── 新建会话 ──

/**
 * 新建会话。
 * `workdir` 给了就预选成这条新会话的目录（左栏目录分组标题右侧那个「＋」用）；
 * 不给 = 未选，首条消息按**连接的默认目录**跑（顶部「新建任务」就是这个口径）。
 */
export function newThread(workdir = '') {
  // 草稿仓库由 Composer 实时同步（updateDraftSnapshot），切会话只需换入空会话那份。
  // 作废在途的 `openThread`：它回来时会把上一条会话的对话写进 `chat.detail`。
  openGen++;
  closeStream();
  chat.selectedId = null;
  loadDraft('');
  chat.detail = null;
  // 在途那次 openThread 的 `finally` 会因为代次对不上而跳过（它不该动新一代的状态），
  // 所以「还在拉」这个标志得在这里收 —— 否则新建 / 删除之后中栏一直挂着加载态。
  chat.loading = false;
  chat.error = null;
  chat.runningRunId = null;
  chat.earlierAvailable = false;
  // 目录 / 客户端选择器清回未选状态：它们是给下一条新会话的，不跟着老会话走
  chat.pendingDir = workdir.trim();
  chat.pendingClient = '';
  chat.pendingAcpConfig = {};
}

// ── 重命名会话 ──

export async function renameThread(threadId: string, title: string) {
  const conn = activeConnection.name;
  if (!conn) return;
  try {
    await api.renameThread(conn, threadId, title);
    const t = threads.items.find((t) => t.id === threadId);
    if (t) t.title = title;
    // 群会话（im-*）走的是 im_items / im_orphans，同一把也更新，别等下一趟轮询。
    const im = threads.im_items.find((t) => t.id === threadId);
    if (im) im.title = title;
    const orph = threads.im_orphans.find((t) => t.id === threadId);
    if (orph) orph.title = title;
  } catch (e) {
    pushError('promise', `重命名失败：${e instanceof Error ? e.message : String(e)}`);
  }
}

// ── 删除会话 ──

/// 删掉一条会话。**返回是否真删掉了** —— 调用方要拿它决定「中栏那条还开着的群会话
/// 要不要一起收掉」（`ThreadList::confirmDelete`）。
export async function deleteThread(threadId: string, force = false): Promise<boolean> {
  const conn = activeConnection.name;
  if (!conn) return false;
  // 从这一拍起，这条会话的终端退出**不是人敲出来的**（是我们在收它）——
  // `resumeCliTerm` 据此闭嘴（见 `chat.deleting`）。
  chat.deleting = threadId;
  try {
    await api.deleteThread(conn, threadId, force);
    threads.items = threads.items.filter((t) => t.id !== threadId);
    // 群会话在另外两个列表里，一并清掉，别等轮询。
    threads.im_items = threads.im_items.filter((t) => t.id !== threadId);
    threads.im_orphans = threads.im_orphans.filter((t) => t.id !== threadId);
    // 删的是当前选中的 ⇒ 切到「新会话」态（`newThread` 顺带作废在途的 openThread）
    if (chat.selectedId === threadId) newThread();
    return true;
  } catch (e) {
    // 界面的 `live` 最多慢 5 秒：真点了删除才发现还在跑 ⇒ 问一句，确认后带 force 重发。
    if (!force && e instanceof ApiError && e.status === 409) {
      const all = [...threads.items, ...threads.im_items, ...threads.im_orphans];
      const name = all.find((x) => x.id === threadId)?.title || '这条会话';
      const ok = await askConfirm(
        '删除会话',
        `「${name}」还在执行，会被中断。`,
        { ok: '中断并删除', danger: true }
      );
      if (ok) return await deleteThread(threadId, true);
      return false;
    }
    // ⚠️ 别静默吞：409 不是故障、是「现在不能删」，直接说原因，别套「失败」的壳。
    const msg = e instanceof Error ? e.message : String(e);
    pushError('promise', e instanceof ApiError && e.status === 409 ? msg : `删除会话失败：${msg}`);
    return false;
  } finally {
    if (chat.deleting === threadId) chat.deleting = null;
  }
}

// ── 「Projecty侧有数据变更 ⇒ 主动开对应面板」（用户 2026-10-20，#57）──
//
// 这两条**原来写在面板组件里**，但面板只在「tab 开着」时才挂载 ——
// tab 没开，盯 `chat.detail` 的逻辑根本不跑，于是「Projecty侧改了数据 ⇒ 动态跳出来」
// 「写文档 ⇒ 浏览器打开文档」都不发生（鸡生蛋）。所以上移到**全局常驻**的 watcher，
// 由 `+page.svelte` 的 onMount 启动。
//
//  ⚠️ 只在「这一轮新出现」时动作（`seenArtIds` 记基线，跟着 run_id 走）——
//     选中一条**历史**执行时不该把 tab 弹出来；当前执行的产物**逐个流入**才算「新」。

// 「文档查阅/编辑」的动静已经在右栏知识库面板实时可见（预览态就地渲染、云端 iframe
// 协同），这两条自动打开链路不该再因为它把「动态」tab 顶到用户面前 —— 动态**照常写**
// （后端 operation_logs 一条不少），只是表现上不抢 tab。判定口径：
//   · 工具事件：wiki_* 前缀（读/写/搜索/版本…）—— 与 toolLabels.ts 的 wiki 分组一致；
//   · 产物：target_type=wiki。
// 只要这一拍/这一轮里**混入了任何非文档类**的新东西，照旧激活动态 tab（不误伤真变更）。

/** 是不是知识库文档类工具调用（wiki_list/get/read_content/edit_content/…）。 */
function isDocToolEvent(e: ToolEvent): boolean {
  return String(e.tool ?? '').startsWith('wiki_');
}

/** 是不是知识库文档类变更产物。 */
function isDocArtifact(a: { target_type?: string }): boolean {
  return String(a.target_type ?? '') === 'wiki';
}

let feedWatchStarted = false;

/** 启动「动态 / 文档」自动打开的盯梢。幂等（重复调不重复挂）。 */
export function startFeedAutoOpen() {
  if (feedWatchStarted) return;
  feedWatchStarted = true;

  let lastRunKey = '';
  let seenArtIds = new Set<string>();
  let autoOpened = new Set<string>();
  let seenWebUrls = new Set<string>();

  $effect.root(() => {
    $effect(() => {
      const d = chat.detail;
      const runKey = d?.id ?? '';
      // 换了一轮执行 ⇒ 重置基线，以**这一拍已有的**产物为旧（之后的增量才算「新」）。
      if (runKey && runKey !== lastRunKey) {
        lastRunKey = runKey;
        seenArtIds = new Set((d?.artifacts ?? []).map((a) => String(a.id)));
        autoOpened = new Set();
        seenWebUrls = new Set(d?.web_urls ?? []);
        return;
      }
      if (!d) return;

      // ⓪ 助手 `open_browser` 推来的地址 ⇒ 右栏开一个浏览器 tab（每个地址只自动开一次）。
      //    ⚠️ 后端 `/api/runs` 是「取走即清」的一次性信号、SSE 又不带 ⇒ 全靠这一轮轮询抢到才
      //    有 `web_urls`，所以**不**靠 BrowserPanel 自己盯（它没挂载 = tab 没开就永远收不到），
      //    跟「写文档自动开 tab」同一个全局常驻 watcher（2026-10-21 用户：「open_browser 右侧没打开」）。
      for (const u of d.web_urls ?? []) {
        if (!u || seenWebUrls.has(u)) continue;
        seenWebUrls.add(u);
        openBrowserTab(u);
      }

      for (const a of d.artifacts ?? []) {
        const id = String(a.id);
        if (seenArtIds.has(id)) continue;
        seenArtIds.add(id);

        // ① Projecty侧有数据变更（新产物流入）⇒ 「动态」tab 主动跳出来。
        //    「主动跳出来」= tab 没开就开 + 提到最前；已经开着就不动（别把用户正在看的顶掉）。
        //    触发源是**产物**不是工具调用：动态面板展示的是数据变更，调了工具但没改数据
        //    （只读查询）不该把它弹出来（2026-10-22 执行视图回归「动态」的设计）。
        //    文档类变更例外（2026-11-18 用户）：文档已在右栏知识库实时可见，动态照常写、
        //    但表现上不再顶出动态 tab。其它实体的变更照旧弹出。
        if (!isDocArtifact(a)) ensureFeedTab();

        // ② 写文档类产物（wiki 的写操作）⇒ 主动把那个文档在右栏知识库 tab 打开，
        //    后续编辑用户能实时看到。同一文档只自动开一次。
        if (!isDocArtifact(a)) continue;
        const wid = String(((a.detail ?? {}) as Record<string, unknown>).target_id ?? '');
        if (!wid || autoOpened.has(wid)) continue;
        autoOpened.add(wid);
        void openWikiDocTab(wid, String(a.label ?? a.human_summary ?? '文档'));
      }
    });
  });

  // ② CLI 终端这一轮的工具调用（不产生 RunRecord 产物，必须靠 /api/feed 轮询）
  registerPoll({ id: 'chat.turnFeed', everyMs: 2000, run: pollCurrentTurnFeed });

  // ③ 助手 `browser_probe` 的活儿：后端挂着等回话，界面**必须有人接**，
  //    所以跟上面两条一样放全局常驻（挂在 BrowserPanel 上 = 那个 tab 没开就永远没人接）。
  //    2s 一拍；工具那侧等 25s，界面自己 12s 就交一份失败，不会让模型干等。
  registerPoll({ id: 'chat.browserCmds', everyMs: 2000, run: pollBrowserCmds });

  // ④ 全局「等你答」队列：别的会话里卡住的那一条也要看得见（见 `stores/pending.svelte.ts`）。
  //    跟③同节拍，只读不取走 —— 答复走 `/api/approvals/resolve` / `/api/ask/resolve`。
  registerPoll({ id: 'chat.pendingAsks', everyMs: 2000, run: pollPendingAsks });
}

/// 领浏览器指令：新出现的先在右栏把那一页开出来（tab 是单例，已经开着就提到前面），
/// 之后交给挂着那个地址的 `BrowserPanel` 执行。**只在第一次看见时开 tab** ——
/// 每拍都顶一次的话，用户在这一轮里连别的 tab 都点不动。
async function pollBrowserCmds() {
  try {
    const resp = await api.browserCmds();
    for (const cmd of ingestBrowserCmds(resp.items ?? [])) openBrowserTab(cmd.url);
  } catch {
    /* 后端不在 / 网络抖一下：下一拍再来 */
  }
}

async function pollPendingAsks() {
  try {
    const resp = await api.pendingAsks();
    ingestPendingAsks(resp.items ?? []);
  } catch {
    /* 同上：这一拍没领到，下一拍再来 */
  }
}

// ② 当前会话的**工具调用**实时盯梢。
//
// CLI 终端里的 MCP 调用不产生 RunRecord 产物，只看 `chat.detail.artifacts` 永远等不到 ——
// 这就是「CLI 里调了 mcp-adapter，动态 tab 压根不自动激活」的根因（2026-10-25）。
// 全局每 2 秒问一次 `/api/feed?thread=`（面板没挂载也要跑），发现**这一轮**新出现
// 工具调用 / 云端变更就把「动态」提上来。
//
// 轮次边界（终端按回车 / 重开终端）变了：把起点之前的旧数据记为基线，这一轮已有的
// 调用也算「新」—— 不然新一轮的第一条工具调用会在切窗口的那一拍被当成旧数据吞掉。
let pollThread = '';
let seenTurn = '';
let seenToolIds = new Set<string>();
let seenFeedIds = new Set<string>();
/// 这一轮已经自动在右栏打开过的文档（按 wiki id）。**每轮重置** —— 新一轮再写同一篇，
/// 要重新打开并定位到这次改动（同一轮里的后续编辑就靠已开的文档实时合并）。
let openedWikiDocs = new Set<string>();
/// 已经为「写完」推过刷新的工具事件（按 tool event id 去重：2s 一拍会重复看到同一条）。
let refreshedWikiEvents = new Set<string>();
let feedPolling = false;

async function pollCurrentTurnFeed() {
  if (feedPolling) return;
  const conn = activeConnection.name;
  if (!conn) return;
  const thread = chat.selectedId ?? '';
  feedPolling = true;
  try {
    const j = await api.feed(conn, thread || null);
    const turn = String(j.turn_started_at ?? '');
    const events = j.tool_events ?? [];
    const items = j.items ?? [];

    if (thread !== pollThread) {
      // 切会话（含首次）：以当前快照为基线，不把历史当「新」。
      pollThread = thread;
      seenTurn = turn;
      seenToolIds = new Set(events.map((e) => e.id));
      seenFeedIds = new Set(items.map((a) => String(a.id)));
      openedWikiDocs = new Set();
      refreshedWikiEvents = new Set();
      return;
    }
    const turnAt = atMs(turn);
    if (turn !== seenTurn) {
      // 同一会话换了一轮：只把起点之前的记为已见，这一轮已有的调用待会儿要触发。
      seenTurn = turn;
      openedWikiDocs = new Set();
      refreshedWikiEvents = new Set();
      seenToolIds = new Set(
        events.filter((e) => turn && e.at && atMs(e.at) < turnAt).map((e) => e.id)
      );
      seenFeedIds = new Set(
        items.filter((a) => turn && a.at && atMs(a.at) < turnAt).map((a) => String(a.id))
      );
    }

    // 写文档的 MCP 调用（wiki_edit_content 等）⇒ 右栏打开这篇文档，编辑落库时用户正看着它。
    // ⚠️ 不能只靠上面的「产物」watcher：wiki_edit_content 走协作通道，后端**刻意不写
    //    operation_logs**（见 backend/src/modules/wiki/collab.rs 的会话收尾注释）⇒ 永远不会
    //    产生 target_type=wiki 的 artifact，自动打开就永远不触发（2026-10-25 用户报）。
    // ⚠️ start 帧就要开（args 里已有 wiki_id），别等 end —— 文档加载完编辑多半已经合并进去了。
    if (turn) {
      for (const e of events) {
        if (!e.at || atMs(e.at) < turnAt) continue;
        maybeOpenWikiDoc(e);
        // 写完才推刷新：start 帧时 CRDT 编辑还没落，拉回来还是旧正文。
        // wiki_edit_content 走 collab，服务端 5s 周期才 flush 到库，WikiPanel 侧会重试收敛。
        maybeRefreshWikiDoc(e);
      }
    }

    // 本轮只要出现**任何非文档类**的新动静就激活动态 tab；全是 wiki 查阅/编辑的话
    // 不激活 —— 文档已在右栏知识库实时可见，动态记录照写，只是不抢 tab（2026-11-18 用户）。
    let freshNonDoc = false;
    for (const e of events) {
      if (seenToolIds.has(e.id)) continue;
      seenToolIds.add(e.id);
      if ((!turn || !e.at || atMs(e.at) >= turnAt) && !isDocToolEvent(e)) freshNonDoc = true;
    }
    for (const a of items) {
      const id = String(a.id);
      if (seenFeedIds.has(id)) continue;
      seenFeedIds.add(id);
      if ((!turn || !a.at || atMs(a.at) >= turnAt) && !isDocArtifact(a)) freshNonDoc = true;
    }
    if (freshNonDoc) ensureFeedTab();
  } catch {
    // 单拍失败不报（后端没起 / 连接刚切）；下一拍再试。
  } finally {
    feedPolling = false;
  }
}

/** 「动态」tab 没开就开 + 提到最前（不抢：已经开着就只切过去）。 */
function ensureFeedTab() {
  const exist = rightTabs.tabs.find((t) => t.kind === 'feed');
  if (exist) {
    rightTabs.activeId = exist.id;
  } else {
    openTab({ id: 'feed', kind: 'feed', label: '动态' });
  }
  // 右栏收着的话拉开 —— 「主动跳出来」得真的看得见，不是默默加个 tab。
  if (!layout.rightOpen) layout.rightOpen = true;
}

/** 会改文档正文/标题的 MCP 工具 —— 只有这些值得把文档拉到眼前。 */
const WIKI_WRITE_TOOLS = new Set(['wiki_edit_content', 'wiki_write_content', 'wiki_create', 'wiki_update_title']);

const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

/** 定位串：取新内容的第一行够长文本（编辑落库后这段一定在正文里）。 */
function focusOf(raw: string): string {
  for (const line of raw.split('\n')) {
    const s = line.trim();
    if (s.replace(/[^\p{L}\p{N}]/gu, '').length >= 4) return s.slice(0, 40);
  }
  return '';
}

/** 工具事件 → 要打开的文档（wiki_create 的 id 只在 end 帧的 result 里）。 */
function wikiTargetOf(e: ToolEvent): { id: string; focus: string } | null {
  if (!WIKI_WRITE_TOOLS.has(e.tool)) return null;
  const args = String(e.args ?? '');
  const result = String(e.result ?? '');
  let id = jsonField(args, 'wiki_id');
  if (!UUID_RE.test(id)) {
    const fromUrl = result.match(/\/wiki\/([0-9a-f-]{36})/i);
    id = fromUrl?.[1] ?? jsonField(result, 'wiki_id');
    if (!UUID_RE.test(id) && e.tool === 'wiki_create') id = jsonField(result, 'id');
  }
  if (!UUID_RE.test(id)) return null;
  // 只有局部编辑带「改哪儿」的线索；整篇写入的 source 首行是标题，定位到那儿没意义。
  const focus = e.tool === 'wiki_edit_content' ? focusOf(jsonField(args, 'new_string')) : '';
  return { id, focus };
}

/** 这一轮第一次写某篇文档 ⇒ 右栏浏览器打开它（新一轮再写会重新打开并定位）。 */
function maybeOpenWikiDoc(e: ToolEvent) {
  const target = wikiTargetOf(e);
  if (!target || openedWikiDocs.has(target.id)) return;
  openedWikiDocs.add(target.id);
  void openWikiDocTab(target.id, '文档', target.focus);
}

/** 写文档的工具**结束**帧 ⇒ 给统一出口发「这篇正文变了」信号。
 *  预览态没有 collab WS，只能靠这条信号 + 低频轮询跟着变；云端 iframe 自己实时，
 *  收到信号也不受影响（WikiPanel 只在前台是 preview 时重拉）。 */
function maybeRefreshWikiDoc(e: ToolEvent) {
  if (!e.finished_at || e.is_error || refreshedWikiEvents.has(e.id)) return;
  const target = wikiTargetOf(e);
  if (!target) return;
  refreshedWikiEvents.add(e.id);
  refreshWikiDoc(target.id);
}

/** agent 写完文档 ⇒ 在右栏「知识库」tab 打开它。
 *  ⚠️ 用预览态，不再切云端 iframe（2026-11-18 用户）：预览有 B+A 静默跟着正文变，
 *     停留在本机好看的只读渲染；想进协同编辑用户自己点顶栏切换。
 *     `focus` 仍传下去（预览不定位，但用户手动切云端时能接着高亮那段）。
 *  ⚠️ 不再另开 browser tab：所有文档入口都收口到知识库面板，
 *     那里的预览/云端、选中注入、免登录票据由 WikiPanel 一处管。 */
async function openWikiDocTab(wid: string, label: string, focus = '') {
  openWikiDoc(wid, { title: label, mode: 'preview', focus });
}

/** 把助手 `open_browser` 推来的地址在右栏开一个浏览器 tab。
 *  ⚠️ 每个地址一个 tab id（同地址复用、不同端口各开一个 —— 跟工具描述「不同的端口会在
 *     右侧各开一个浏览器标签页」对齐）；右栏收着拉开。 */
function openBrowserTab(url: string) {
  const id = `browser-open-${url}`;
  const existing = rightTabs.tabs.find((t) => t.id === id);
  let label = url;
  try {
    label = new URL(url).host;
  } catch {
    /* 不是合法 URL 就用原文当标题 */
  }
  if (existing) {
    rightTabs.activeId = id;
  } else {
    openTab({ id, kind: 'browser', label: label.slice(0, 16) || '网页', payload: url });
  }
  if (!layout.rightOpen) layout.rightOpen = true;
}

// ── 切连接：整套会话状态作废 ──
//
// `chat` / `threads` 都是**一份**全局状态，可里面每条会话都属于某个连接
// （盘上也是 `threads/<连接名>.jsonl` 分开存）。切连接不清 ⇒ 中栏还挂着上一个身份的
// 对话，看起来像「还在接着刚才那条聊」—— 串身份比丢状态危险得多（2026-11-05 用户报）。
//
// 收在 `setActiveConnection` 的回调里而不是 effect：切换必须**同步作废**，因为
// 「先切连接、紧接着 openThread」的入口（定时任务 / 群会话跳转）不能被随后才跑的
// effect 清掉刚打开的那条会话。界面任何入口换连接都走同一个 setter。
function resetThreadsForConnection() {
  // 作废在途的 openThread / loadTurns：它们回来时不该写进新连接的中栏。
  openGen++;
  closeStream();
  chat.selectedId = null;
  chat.detail = null;
  chat.loading = false;
  chat.error = null;
  chat.runningRunId = null;
  chat.draft = '';
  // 草稿仓库按 thread id 索引，跨连接可能撞 id ⇒ 整套作废，别把上个身份的草稿带过来
  chat.drafts = {};
  chat.draftSnapshot = { text: '', chips: [] };
  chat.draftChips = { target: '', items: [] };
  chat.earlierAvailable = false;
  chat.loadingEarlier = false;
  chat.pendingDir = '';
  chat.pendingClient = '';
  chat.pendingAcpConfig = {};
  threads.items = [];
  threads.im_items = [];
  threads.im_orphans = [];
  threads.live = {};
  threads.error = null;
  threads.loading = false;
  threads.loaded = false;
  // 动态 / 文档盯梢的基线也跟着作废：新连接的第一条工具调用要重新算「新」。
  pollThread = '';
  seenTurn = '';
  seenToolIds = new Set();
  seenFeedIds = new Set();
  openedWikiDocs = new Set();
  refreshedWikiEvents = new Set();
}

onConnectionChange(() => resetThreadsForConnection());
