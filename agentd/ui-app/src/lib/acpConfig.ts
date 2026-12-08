// ACP 外部 agent 报来的 configOptions 档位：分类 + 中文标签的唯一真源。
// AcpModelChip（模型 / 思考 / 会话模式 / 协作）与 AcpPermChip（权限，加号右侧）共用，
// 免得两处各写一份判定 / 翻译、改一处漏一处。

export type AcpChoice = { value: string; name: string };
export type AcpConfig = {
  id: string;
  name: string;
  category: string;
  current: string;
  selected?: string | null;
  options: AcpChoice[];
};

export const CATEGORY_ZH: Record<string, string> = {
  model: '模型',
  mode: '模式',
  thought_level: '思考强度',
  collaboration_mode: '协作模式',
};

// 思考档：各家报法不一（thought_level / reasoning_effort / thinking）—— 按 category/id 认。
// 必须认全：漏认的档会被 AcpModeChip 当成"模式"在底栏多画一枚胶囊（2026-11-21 qwen 的
// Off 开关就是这么冒出来的），而滑轨本来就是思考的唯一入口。
export function isEffort(o: AcpConfig): boolean {
  const s = `${o.category} ${o.id}`.toLowerCase();
  return (
    s.includes('thought') ||
    s.includes('reasoning') ||
    s.includes('thinking') ||
    s.includes('effort')
  );
}

// 权限档：codex 的 mode 值为 read-only / workspace-write / agent / agent-full-access。
// 这类档挪到加号右侧的 AcpPermChip，按官方 name 译成中文（别再译成「智能体」）。
export function isPermission(o: AcpConfig): boolean {
  const vals = new Set(o.options.map((c) => c.value));
  return vals.has('read-only') || vals.has('workspace-write') || vals.has('agent-full-access');
}

export const EFFORT_ZH: Record<string, string> = {
  off: '关闭',
  none: '关闭', // qwen 官方 REASONING_EFFORT_NONE = "none"，name 是 "Thinking off"
  minimal: '极简',
  low: '低',
  medium: '中',
  high: '高',
  xhigh: '极高',
  max: '最高',
};

// 权限档中文（对应 codex 官方 name: Read-only / Workspace access / Auto review / Full access）。
export const PERMISSION_ZH: Record<string, string> = {
  'read-only': '只读',
  'workspace-write': '工作区访问',
  agent: '自动审查',
  'agent-full-access': '完全访问',
};

// 权限档说明（逐条译自 codex configOptions 里 agent 报的 description 原文，不自己加戏）。
// 原文见 docs/32 §5.7；改这里前先核对 agent 报的 description，别写「可能是……」这类解读。
export const PERMISSION_DESC_ZH: Record<string, string> = {
  'read-only': '编辑文件、访问网络都需要先获得批准。', // Requires approval to edit files and access the internet.
  'workspace-write': '可编辑工作区文件，工作区外和网络访问会先问你。', // Edit workspace files; ask before writing outside the workspace or accessing the network.
  agent: '只对识别为可能有风险的操作询问。', // Only ask for actions detected as potentially unsafe（官方 name: Auto review）
  'agent-full-access': '不受限制地访问互联网和你电脑上的任何文件。', // Unrestricted access to the internet and any file on your computer
};

// 会话/审批模式档：只用 **id 白名单** 认，不靠排除法。
//
// 2026-11-21 教训：旧版是「非 model / 非思考 / 非权限 ⇒ 模式」，qwen 上报的任何未知档
// 都会漏进来被画成底栏胶囊 —— 那个反复出现的「Off / On」开关就是这么冒出来的
// （它是 qwen 的一个独立开关键，既不是 model 也不是思考档，排除法挡不住）。
// 底栏的控件应该是**白名单**：只画我们明确知道的档，其它一律不显示。
// 已知的模式档 id：mode（opencode / cursor / kimi）、collaboration_mode（codex）。
// ⚠️ codex 的权限档 id **也叫 mode**（只是选项是 read-only/agent-full-access）⇒
// 用 isPermission 把权限档让给 AcpPermChip，别被模式胶囊抢走。
export function isSessionMode(o: AcpConfig): boolean {
  return !isPermission(o) && (o.id === 'mode' || o.id === 'collaboration_mode');
}

/// AcpModelChip 只管模型 + 思考强度。两者都按 id / category 白名单认，
/// 其它档（未知开关、权限、模式）一律不画胶囊，免得再冒出「Off」这种东西。
export function isModelChipConfig(o: AcpConfig): boolean {
  return o.category === 'model' || o.id === 'model' || isEffort(o);
}

// 模式档中文（逐家 agent 报来的 value，映射不到回落原文）。
// opencode: build/plan；cursor: agent/plan/ask；codex: default/plan；
// qwen/kimi: plan/default/auto-edit/auto/yolo —— 这一族其实是**审批模式**
// （qwen 官方 description: "Session permission mode"），不是会话行为模式。
export const MODE_ZH: Record<string, string> = {
  build: '构建',
  plan: '计划',
  agent: '智能体',
  ask: '问答',
  default: '默认',
  autoedit: '自动编辑', // qwen 报 auto-edit（连字符），查表前统一去掉分隔符。
  auto: '自动',
  yolo: '放手去做',
};

/// 模式档 value 归一化：空格 / 连字符 / 下划线视为等价。
/// qwen 官方 value=auto-edit，界面曾直接拿它查「auto edit」查不到 ⇒ 冒出英文「Auto Edit」。
function modeKey(value: string): string {
  return value.trim().toLowerCase().replace(/[\s_-]+/g, '');
}

/// 模式档的悬浮说明：只写有 agent 官方原文依据的，绝不自己解读。
/// qwen 五档逐条译自它包内 `APPROVAL_MODE_INFO`（2026-11-21 查证），
/// 其它家的档没有可靠原文 ⇒ 不写，回落空串由组件省略 title。
const MODE_DESC_ZH: Record<string, string> = {
  // qwen: "Analyze only, do not modify files or execute commands"
  plan: '只分析，不修改文件、不执行命令。',
  // qwen: "Require approval for file edits or shell commands"
  default: '改文件或执行 shell 命令前都需要批准。',
  // qwen: "Automatically approve file edits"
  autoedit: '自动批准文件编辑。',
  // qwen: "LLM classifier auto-approves safe actions, blocks risky ones"
  auto: '由 LLM 分类器判断：安全操作自动批准，有风险的拦下。',
  // qwen: "Automatically approve all tools"
  yolo: '自动批准所有工具。',
};

/// 模式档的悬浮说明，查不到就回落空串（由组件省略 title）。
export function modeDesc(value: string): string {
  return MODE_DESC_ZH[modeKey(value)] || '';
}

/// 模式档的中文名：按归一化的 value 取词表，映射不到回落原文。
export function modeLabel(value: string, fallback: string): string {
  return MODE_ZH[modeKey(value)] || fallback || value;
}

/// 选项中文名：模型档保留 agent 原文（是模型 ID，译了没法对应）；其余按类别选词表、按 value 取，
/// 映射不到回落 agent 报的 name（不硬造、不丢信息）。
export function choiceLabel(o: AcpConfig, c: AcpChoice): string {
  if (o.category === 'model') return c.name;
  const table = isEffort(o)
    ? EFFORT_ZH
    : isPermission(o)
      ? PERMISSION_ZH
      : MODE_ZH;
  return table[c.value] || c.name;
}

export function categoryLabel(o: AcpConfig): string {
  return CATEGORY_ZH[o.category] || o.name || o.id;
}
