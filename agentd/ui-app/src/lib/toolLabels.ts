// 工具调用行的中文名 —— 「这一步在干什么」的唯一一份说法。
//
// 为什么要中文：`read_file`、`comment_task` 这种标识符只有写它的人认得，用户看到的是一排行
// 看不懂的英文（2026-11-05 用户：「大部分工具调用名称没有中文对应，包括Projecty的 mcp 名称也都没有」）。
//
// ⚠️ 名字来自两处，中文只写这**一处**：
//      · 内置助手的工具：agentd 里 `ToolName::new("…")`（`src/assistant/*`）
//      · Projecty MCP 的工具：`mcp-adapter/src/tools.rs` 里 `td("…")`
//    加完工具没在这儿登记，`tool_labels_cover_every_registered_tool` 那条测试直接红 ——
//    宁可编译期报错，也不要界面上又冒一个没人看得懂的名字。
//
// 同一个工具**报上来的名字**可能带命名空间前缀（见下方 `toolBaseName`）：内置报裸名，
// ACP agent 经 MCP 报 `mcp__<server>__` 或 `projecty_`。那是传输层的包装，不是工具本名，
// 查表前剥掉；中文表只登记裸名这一份，别为前缀再抄一份。
//
// 外部 CLI（Claude / codex 那些）自己报什么名字我们钉不住，所以没登记的**原样给回**：
// 行上看不到中文时，鼠标悬停的原始名就是它没登记这件事的证据（不是猜出来的空标签）。

/// 内置助手自己的工具（agentd 进程里实现的那些）。
const BUILTIN: Record<string, string> = {
  read_file: '读文件',
  write_file: '写文件',
  edit_file: '改文件',
  list_dir: '列目录',
  glob: '找文件',
  grep: '搜代码',
  run_command: '执行命令',
  web_search: '联网搜索',
  web_fetch: '读网页',
  generate_image: '生图',
  edit_image: '改图',
  generate_video: '生视频',
  check_video: '查视频任务',
  search_agent: '派子代理',
  ask_user: '向你提问',
  open_browser: '打开页面',
  browser_probe: '看页面',
  browser_act: '操作页面',
  read_skill: '读技能',
  write_skill: '写技能',
  create_skill: '建技能',
  read_memory: '读记忆',
  write_memory: '写记忆',
  organize_memory: '整理记忆',
  set_steps: '记步骤',
  im_fetch_history: '翻群记录',
  schedule_list: '看定时任务',
  schedule_create: '建定时任务',
  schedule_update: '改定时任务',
  schedule_delete: '删定时任务',
  schedule_run_now: '立刻跑一次'
};

/// Projecty MCP（`projecty-mcp`）的工具，按业务分块。
const PUJIE: Record<string, string> = {
  // 项目
  list_projects: '列项目',
  get_project: '看项目详情',
  create_project: '建项目',
  update_project: '改项目',
  add_project_member: '加项目成员',
  get_project_summary: '项目统计概览',
  get_project_efficiency: '项目效能',
  list_project_templates: '列项目模板',
  create_project_from_template: '模板建项目',
  search_all: '全局搜索',
  // 看板列
  create_status: '建看板列',
  update_status: '改看板列',
  delete_status: '删看板列',
  reorder_statuses: '排看板列',
  // 任务
  create_task: '建任务',
  create_subtask: '建子任务',
  delete_task: '删任务',
  get_task: '看任务详情',
  update_task: '改任务',
  transition_task: '流转任务',
  search_tasks: '搜任务',
  export_tasks: '导出任务',
  list_task_chain_templates: '列阶段链模板',
  create_task_chain: '建任务链',
  propose_decomposition: '拆需求计划',
  // 高危变更审批
  get_pending_change: '看变更审批单',
  approve_pending_change: '批准变更',
  reject_pending_change: '拒绝变更',
  // 交接单
  list_handovers: '列交接单',
  create_handover: '建交接单',
  delete_handover: '删交接单',
  // 附件
  list_task_attachments: '列任务附件',
  download_task_attachment: '下载附件',
  upload_task_attachment: '上传附件',
  // 评论
  list_comments: '列评论',
  comment_task: '写评论',
  // 依赖
  list_task_dependencies: '列依赖',
  add_task_dependency: '加依赖',
  remove_task_dependency: '删依赖',
  // 通知
  list_notifications: '列通知',
  mark_notification_read: '通知标已读',
  mark_all_notifications_read: '全部通知标已读',
  // 工时
  list_work_logs: '列工时',
  set_work_log: '记工时',
  report_code_work: '报代码工作',
  // 自定义字段
  list_custom_fields: '列自定义字段',
  set_task_custom_fields: '填自定义字段',
  create_custom_field: '建自定义字段',
  // 状态流转规则
  list_transition_rules: '列流转规则',
  create_transition_rule: '建流转规则',
  update_transition_rule: '改流转规则',
  delete_transition_rule: '删流转规则',
  // 账户与偏好
  list_users: '列用户',
  search_people: '按名字找人',
  me: '我是谁',
  list_my_notification_settings: '看邮件通知设置',
  update_my_notification_settings: '改邮件通知设置',
  // 部门
  list_departments: '列部门',
  create_department: '建部门',
  update_department: '改部门',
  delete_department: '删部门',
  // 邀请链接
  create_invite_link: '建邀请链接',
  list_invite_links: '列邀请链接',
  revoke_invite_link: '吊销邀请链接',
  // 里程碑
  list_milestones: '列里程碑',
  create_milestone: '建里程碑',
  update_milestone: '改里程碑',
  // 迭代周期
  list_periods: '列迭代周期',
  create_period: '建迭代周期',
  start_period: '启动迭代周期',
  close_period: '关闭迭代周期',
  defer_period_tasks: '顺延周期任务',
  // Wiki 文档
  wiki_list: '列文档',
  wiki_get: '看文档信息',
  wiki_create: '建文档',
  wiki_read_content: '读文档正文',
  wiki_write_content: '整篇写文档',
  wiki_edit_content: '改文档段落',
  wiki_update_title: '改文档标题',
  wiki_list_annotations: '列文档批注',
  wiki_resolve_annotation: '解决文档批注',
  wiki_search: '搜文档',
  wiki_list_versions: '列文档版本',
  wiki_get_version: '读历史版本',
  wiki_create_bookmark: '存文档书签',
  wiki_restore_version: '回滚文档版本',
  list_doc_templates: '列文档模板',
  // 任务 ↔ 文档
  list_task_wiki_links: '列任务关联文档',
  link_task_wiki: '关联文档到任务',
  unlink_task_wiki: '解除文档关联'
};

const TABLE: Record<string, string> = { ...BUILTIN, ...PUJIE };

/// 行首那颗 emoji：2026-11-14 之前后端在工具行前面写过 `⚙️` / `🔎` / `⌨️` 这些，
/// 历史记录里还在。查表前剥掉，不然 `⚙️ get_task` 查不到中文名、界面上还留着那个符号。
const LEAD_EMOJI =
  /^[\u{1F300}-\u{1FAFF}\u{2600}-\u{27BF}\u{2B00}-\u{2BFF}\u{FE0F}\u{23E9}-\u{23FA}]+\s*/u;

/// Projecty MCP server 拼出来的**单下划线**前缀：opencode 等 ACP agent 经 MCP 调工具时，
/// 会把 server 名（`projecty-mcp`）拼进工具名，报成 `projecty_search_tasks` —— 跟通用的
/// `mcp__<server>__<method>` 双下划线不是一套（2026-11-21 用户：本地 agent 工具名不带中文）。
/// 中文表登记的是裸方法名，查表前得把这层剥掉。只列Projecty自己这一个：外部 server 的工具
/// 本就不在表里、剥不剥都原样；列多了反而可能误伤外部 CLI 自带下划线的工具名。
const MCP_SERVER_PREFIX = 'projecty_';

/// ACP agent（opencode）报上来的 `tool_call.title` 是「名字 + 空参数括号」：
/// live 阶段 `list_projects()`（圆括号），落盘的历史行是 `projecty_list_projects {}`
/// （花括号）。括号只是它显示调用的格式，不是工具名的一部分；中文表登记的是裸名，
/// 不剥就查不到、界面上整排英文（2026-11-22 用户截图：opencode 工具名全是英文）。
/// 只剥**空**括号，带参数的函数式名字原样留着（外部 CLI 自己的工具不该被误改）。
const EMPTY_ARGS = /\s*(?:\(\s*\)|\{\s*\})\s*$/;

/// `mcp__projecty__update_task` / `projecty_update_task` → `update_task`（只留方法名）。
/// 这层归一是所有工具行的唯一出口：live 的 `tc.name`、历史行文本、群时间线、子代理都走它。
export function toolBaseName(raw: string): string {
  let t = (raw ?? '').trim().replace(LEAD_EMOJI, '');
  // 通用 MCP 命名：各家 server 名不一样，留末段。
  const i = t.lastIndexOf('__');
  if (i >= 0) t = t.slice(i + 2);
  // Projecty MCP 的单下划线前缀（opencode 等 ACP agent）。
  if (t.startsWith(MCP_SERVER_PREFIX)) t = t.slice(MCP_SERVER_PREFIX.length);
  // opencode 的空参数括号（圆括号 / 花括号），必须在前缀之后剥：
  // `projecty_list_projects {}` 要先去前缀再去括号才得到裸名。
  return t.replace(EMPTY_ARGS, '').trim();
}

/// 工具行左边那颗图标 —— **按名字挑，不要一律扳手**（2026-11-14 用户：该用图标的地方用图标）。
/// 名字可能是原始名（`tc.name`）也可能是整行里剥出来的前半段；`toolBaseName` 已经能吃掉
/// `mcp__…` 前缀和历史 emoji。
export type ToolIcon = 'edit' | 'command' | 'globe' | 'wrench' | 'search';

export function toolIcon(raw: string): ToolIcon {
  const n = toolBaseName(raw).toLowerCase();
  if (n === 'search_agent') return 'search'; // 子代理：名字里也含 search，但它不是联网搜索，得先分出去
  if (n === 'run_command' || n.includes('shell') || n.includes('bash') || n.includes('cmd'))
    return 'command';
  if (n.includes('web') || n.includes('search') || n.includes('fetch') || n.includes('browser'))
    return 'globe';
  if (
    n.includes('read') ||
    n.includes('write') ||
    n.includes('edit') ||
    n.includes('file') ||
    n.includes('glob') ||
    n.includes('grep')
  )
    return 'edit';
  return 'wrench';
}

/// 工具名 → 中文。没登记的（外部 CLI 自己的名字）原样给回，绝不给空。
export function toolLabel(raw: string): string {
  const base = toolBaseName(raw);
  return TABLE[base] ?? base;
}
