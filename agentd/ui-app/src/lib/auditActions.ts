// 审计枚举 → 人话。**全站唯一一份文案**：网页端审计页和 agentd 桌面端「动态」都从这里取，
// 不再各抄一张表（桌面端那份是符号链接，见 `agentd/ui-app/src/lib/auditActions.ts`）。
//
// 数据源是 backend 的 `operation_logs`（`module` / `action` / `target_type`），三个字段都是
// 稳定枚举：写入点全在 `backend/src/modules/**` 的 `write_*_log(...)` + `audit::writer::insert`
// 里，能穷举。下面按模块分组，每条后面标了后端写入点，方便后端加动作时对照。
//
// ⚠️ 后端新增 module / action / target_type 时，在这里补一条；两端的界面自动跟上。
// ⚠️ 兜底只到「模块中文 · 变更」这一层，**绝不回落到英文原文**：真的看到「变更」两个字，
//    说明这张表该补了（也是能一眼看出来的信号）。

// ── 模块（`operation_logs.module`） ────────────────────────────────
const MODULE_TEXT: Record<string, string> = {
  task: '任务',
  project: '项目',
  projects: '项目',
  milestone: '里程碑',
  period: '周期',
  department: '部门',
  users: '用户',
  auth: '认证',
  attachment: '附件',
  comment: '评论',
  work_log: '工时',
  webhook: 'Webhook',
  wiki: '文档',
  custom_fields: '自定义字段',
  transition_rules: '流转规则',
  audit: '审计',
  system: '系统'
};

export function moduleText(module: string): string {
  return MODULE_TEXT[module] ?? module;
}

// ── 目标类型（`operation_logs.target_type`） ───────────────────────
const TARGET_TYPE_TEXT: Record<string, string> = {
  task: '任务',
  subtask: '子任务',
  project: '项目',
  milestone: '里程碑',
  period: '周期',
  department: '部门',
  user: '用户',
  api_key: 'API Key',
  attachment: '附件',
  comment: '评论',
  work_log: '工时',
  webhook_subscription: 'Webhook',
  wiki: '文档',
  wiki_folder_grant: '文档授权',
  custom_field: '字段',
  project_transition_rule: '流转规则',
  export: '导出',
  alert_rule_ignore: '规则忽略'
};

export function targetTypeText(targetType: string): string {
  return TARGET_TYPE_TEXT[targetType] ?? targetType;
}

// ── 动作 ──────────────────────────────────────────────────────────
// 模块无关的通用动作：大部分模块只写 create / update / delete 这一组。
// 值只是动词，拼上模块名才是完整短语（「更新」+「任务」）。
const COMMON_ACTION_TEXT: Record<string, string> = {
  create: '新建',
  update: '更新',
  delete: '删除',
  logical_delete: '删除',
  purge: '彻底删除',
  restore: '恢复',
  revert: '撤回',
  archive: '归档',
  export: '导出'
};

// 专用动作：一个动作在不同模块语义不同，或通用动词说不清（状态流转、文档 save、
// 越界留痕、审批单据…）。key 一律 `module:action`。
const SPECIFIC_ACTION_TEXT: Record<string, string> = {
  // ── task（tasks/service.rs::write_task_log）──
  'task:status_transition': '变更状态',
  'task:transition': '流转被拦截',
  'task:move': '移动任务',
  'task:copy': '复制任务',
  'task:defer': '暂缓任务',
  'task:label_added': '加标签',
  'task:label_removed': '删标签',
  'task:dependency_added': '加依赖',
  'task:dependency_removed': '删依赖',
  'task:override_assignee': '越界改派',
  'task:override_status': '越界改状态',
  'task:task_imported_created': '导入创建',
  'task:task_imported_update': '导入更新',
  'task:update_pending_approval': '申请变更审批',
  'task:pending_change_approved': '变更审批通过',
  'task:pending_change_rejected': '变更审批驳回',
  'task:work_log_created': '登记工时',

  // ── project（projects/service.rs::write_project_log）──
  'project:member_add': '加成员',
  'project:member_update': '改成员',
  'project:member_revoke': '移除成员',
  'project:department_grant': '授权部门',
  'project:department_revoke': '收回部门授权',

  // ── milestone（milestones/service.rs::write_log：状态和里程碑共用一条日志）──
  'milestone:status_created': '新建状态',
  'milestone:status_updated': '编辑状态',
  'milestone:status_deleted': '删除状态',
  'milestone:status_reordered': '重排状态',
  'milestone:milestone_created': '新建里程碑',
  'milestone:milestone_updated': '编辑里程碑',
  'milestone:milestone_deleted': '删除里程碑',

  // ── period（periods/service.rs::write_log）──
  'period:period_created': '新建周期',
  'period:period_updated': '编辑周期',
  'period:period_started': '开始周期',
  'period:period_closed': '关闭周期',
  'period:period_deferred': '延期周期',
  'period:period_deleted': '删除周期',

  // ── users（users/service.rs::write_user_log）──
  'users:self_update': '更新资料',
  'users:notification_settings_updated': '改通知设置',

  // ── auth（auth/api_keys_service.rs::write_auth_log）──
  'auth:api_key_created': '创建 Key',
  'auth:api_key_revoked': '吊销 Key',
  'auth:api_key_deleted': '删除 Key',
  'auth:api_key_require_approval_changed': '改审批要求',

  // ── attachment（attachments/service.rs）──
  'attachment:upload': '上传附件',
  'attachment:delete': '删除附件',

  // ── comment（comments/service.rs）──
  'comment:comment_created': '发表评论',
  'comment:comment_deleted': '删除评论',

  // ── work_log（work_logs/service.rs + tasks/service.rs）──
  'work_log:work_log_created': '登记工时',
  'work_log:work_log_updated': '修改工时',
  'work_log:work_log_deleted': '删除工时',

  // ── webhook（webhooks/service.rs）──
  'webhook:webhook_created': '新建 Webhook',
  'webhook:webhook_updated': '编辑 Webhook',
  'webhook:webhook_deleted': '删除 Webhook',

  // ── wiki（wiki/service.rs::write_wiki_log / write_wiki_op_log / write_folder_op_log，
  //          wiki_links/service.rs::write_link_log / write_unlink_log，
  //          wiki/versions.rs）──
  'wiki:save': '保存文档',
  'wiki:create': '新建文档',
  'wiki:update': '更新文档',
  'wiki:delete': '删除文档',
  'wiki:export': '导出文档',
  'wiki:grant_created': '授权文档',
  'wiki:grant_updated': '改文档授权',
  'wiki:grant_revoked': '收回文档授权',
  'wiki:link': '关联文档',
  'wiki:unlink': '取消关联',
  'wiki:version_bookmark': '标记版本',
  // 旧数据：改名前的审计行仍是 version_milestone，哈希链不能改，只在展示层翻译
  'wiki:version_milestone': '标记版本',
  'wiki:version_restore': '恢复版本',

  // ── custom_fields（custom_fields/service.rs::write_cf_log）──
  'custom_fields:field_created': '新建字段',
  'custom_fields:field_updated': '编辑字段',
  'custom_fields:field_deleted': '删除字段',
  'custom_fields:values_upserted': '填字段值',
  'custom_fields:cascade_delete_values': '级联删除字段值',

  // ── transition_rules（transition_rules/service.rs）──
  'transition_rules:rule_create': '新建规则',
  'transition_rules:rule_update': '编辑规则',
  'transition_rules:rule_delete': '删除规则',
  'transition_rules:rule_matrix_apply': '应用规则矩阵',

  // ── audit（audit/service.rs::write_export_log，audit/rule_ignores.rs）──
  'audit:project_logs_export': '导出项目日志',
  'audit:task_logs_export': '导出任务日志',
  'audit:admin_logs_export': '导出全局日志',
  'audit:rule_ignore_created': '忽略规则',
  'audit:rule_ignore_deleted': '恢复规则',

  // ── system（email/service.rs）──
  'system:smtp_config_updated': '改邮件配置'
};

/// `task.update` / `comment.comment_created` → 「更新任务」/「发表评论」。
///
/// 顺序：专用 → 通用动词 + 模块名 → 「模块中文 · 变更」（兜底，永远不返回英文）。
export function auditActionText(action: string): string {
  const raw = String(action ?? '').trim();
  const i = raw.indexOf('.');
  const mod = i >= 0 ? raw.slice(0, i) : raw;
  const act = i >= 0 ? raw.slice(i + 1) : '';
  const specific = SPECIFIC_ACTION_TEXT[`${mod}:${act}`];
  if (specific) return specific;
  const verb = COMMON_ACTION_TEXT[act];
  if (verb) return `${verb}${MODULE_TEXT[mod] ?? ''}`;
  const noun = MODULE_TEXT[mod];
  return noun ? `${noun} · 变更` : '变更';
}

// 两端共用：审计页要按「通用 / 专用」两层查图标，桌面端只要 `auditActionText()`。
export { COMMON_ACTION_TEXT, SPECIFIC_ACTION_TEXT, MODULE_TEXT, TARGET_TYPE_TEXT };
