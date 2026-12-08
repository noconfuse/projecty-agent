//! MCP tool 定义: 把 Projecty Open API 端点翻译成 Agent 能调用的 tool。

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Map, Value, json};

use crate::client::ApiClient;

pub fn all_tools() -> Vec<Value> {
    vec![
        td(
            "list_projects",
            "列出当前账户可访问的项目 (project_key/名称/id/描述), 分页返回。需要某项目的状态列表与成员等详情再用 get_project; 按关键词找项目也可用 search_all。",
            obj(
                &[
                    ("page", sp("可选, 页码, 从 1 开始")),
                    ("page_size", sp("可选, 每页条数, 默认 30, 最大 100")),
                ],
                &[],
            ),
        ),
        td(
            "get_project",
            "获取项目详情: 状态列表 (statuses[].id/name/category) 与成员 (用户 UUID、项目角色)。transition_task 的 status_id、成员 UUID 等写操作取值都出自这里; 看板列的增删改/排序用 create_status/update_status/delete_status/reorder_statuses; 只要完成率/工时等统计概览用 get_project_summary。",
            obj(
                &[("project_key", sp("项目标识, 如 PROJ"))],
                &["project_key"],
            ),
        ),
        td(
            "create_project",
            "创建新项目。project_key 必须大写字母+数字且全局唯一, 创建后不可改, 命名要慎重 (如 PROJ/WEB)。primary_department_id 是项目的主责部门 (UUID, 来自 list_departments) —— 建完部门树再建项目时带上, 会给该部门一条成员级授权; 不传则项目暂无主责部门。想从现成结构 (状态列/字段) 建项目改用 create_project_from_template。",
            obj(
                &[
                    ("name", sp("项目名")),
                    ("project_key", sp("项目 Key, 大写字母数字")),
                    (
                        "primary_department_id",
                        sp("可选, 主责部门 UUID, 来自 list_departments"),
                    ),
                    ("description", sp("可选, 项目描述")),
                ],
                &["name", "project_key"],
            ),
        ),
        td(
            "update_project",
            "修改项目名称 / 描述 / 主责部门, 未传字段保持原值。project_key 来自 list_projects / get_project。项目 Key 创建后不可改。primary_department_id 传 null 表示清除主责部门 (UUID 来自 list_departments)。",
            obj(
                &[
                    ("project_key", sp("项目标识, 如 PROJ")),
                    (
                        "expected_updated_at",
                        sp("乐观锁: 先 get_project 读到的 updated_at, 原样回传"),
                    ),
                    ("name", sp("新项目名")),
                    ("description", sp("新描述")),
                    (
                        "primary_department_id",
                        json!({"type": ["string", "null"], "description": "主责部门 UUID (来自 list_departments), 传 null 清除"}),
                    ),
                ],
                &["project_key", "expected_updated_at"],
            ),
        ),
        td(
            "add_project_member",
            "为项目添加成员。user_id 需用户 UUID, 用 search_people 按名字查 (超管也可用 list_users); role 三选一 (manager 管项目/member 可写/viewer 只读)。需项目 manager 权限。",
            obj(
                &[
                    ("project_key", sp("项目标识, 如 PROJ")),
                    ("user_id", sp("目标用户 UUID")),
                    ("role", enum_schema(&["manager", "member", "viewer"])),
                ],
                &["project_key", "user_id", "role"],
            ),
        ),
        // —— 看板列 (状态) 管理 ——
        td(
            "create_status",
            "在项目下新增看板列 (状态)。category 五选一: todo(待处理)/active(进行中)/review(评审中)/done(已完成)/canceled(已取消), 决定列的语义与统计归类, 不是显示名。新列追加到看板末尾, 调位置用 reorder_statuses; 现有列查看用 get_project 的 statuses。需项目 manager 权限; 列名重复会 400。",
            obj(
                &[
                    ("project_key", sp("项目标识, 如 PROJ")),
                    ("name", sp("列名, 如 待验证")),
                    (
                        "category",
                        enum_schema(&["todo", "active", "review", "done", "canceled"]),
                    ),
                ],
                &["project_key", "name", "category"],
            ),
        ),
        td(
            "update_status",
            "修改看板列的名称或类别 (category 取值同 create_status), 未传字段保持原值。只调列顺序用 reorder_statuses。需项目 manager 权限。",
            obj(
                &[
                    ("project_key", sp("项目标识, 如 PROJ")),
                    (
                        "status_id",
                        sp("列 UUID, 来自 get_project 的 statuses[].id"),
                    ),
                    (
                        "expected_updated_at",
                        sp("乐观锁: 先 get_project 读到的该列 updated_at, 原样回传"),
                    ),
                    ("name", sp("新列名")),
                    (
                        "category",
                        enum_schema(&["todo", "active", "review", "done", "canceled"]),
                    ),
                ],
                &["project_key", "status_id", "expected_updated_at"],
            ),
        ),
        td(
            "delete_status",
            "删除看板列。默认列不可删; 列上还有任务时不可删 (400 会返回任务数量, 需先用 transition_task 把任务移到别的列再删)。需项目 manager 权限。",
            obj(
                &[
                    ("project_key", sp("项目标识, 如 PROJ")),
                    (
                        "status_id",
                        sp("列 UUID, 来自 get_project 的 statuses[].id"),
                    ),
                ],
                &["project_key", "status_id"],
            ),
        ),
        td(
            "reorder_statuses",
            "调整看板列顺序 (看板从左到右)。status_ids 必须按目标顺序包含项目全部列的 UUID (先 get_project 取 statuses[].id), 只传部分列或漏列会 400。需项目 manager 权限。",
            obj(
                &[
                    ("project_key", sp("项目标识, 如 PROJ")),
                    ("status_ids", ap("全部列 UUID 按目标顺序排列")),
                ],
                &["project_key", "status_ids"],
            ),
        ),
        td(
            "create_task",
            "在项目下创建主任务。单个创建用本工具; 一次要建两张以上、或要跟人定分工和依赖, 先调 propose_decomposition 出整体计划让人确认。任务要进「评审中」必须有评审人: 指派给别人又没填 reviewer_id 时, 系统把创建者设为评审人; 指派给自己或没定负责人则不补, 这类任务走到「评审中」会被拒, 得显式给。创建后处于项目初始状态, 后续流转用 transition_task, 加子任务用 create_subtask。period_ids 留空 = 待办池(不进任何周期); 要进周期就传 list_periods 的 UUID。",
            obj(
                &[
                    ("project_key", sp("项目标识, 如 PROJ")),
                    ("title", sp("任务标题")),
                    ("description", sp("可选, 任务描述")),
                    (
                        "priority",
                        enum_schema(&["urgent", "high", "medium", "low", "none"]),
                    ),
                    ("start_at", sp("ISO 8601, 如 2026-09-20T00:00:00Z")),
                    ("due_at", sp("ISO 8601")),
                    (
                        "assignee_id",
                        sp("负责人 UUID, 来自 get_project 的 members[].user_id 或 search_people"),
                    ),
                    (
                        "reviewer_id",
                        sp("评审人 UUID, 来自 get_project 的 members[].user_id 或 search_people"),
                    ),
                    (
                        "task_type",
                        enum_schema(&[
                            "feature",
                            "bug",
                            "design",
                            "revert",
                            "improvement",
                            "refactor",
                            "docs",
                            "chore",
                        ]),
                    ),
                    ("milestone_id", sp("里程碑 UUID, 来自 list_milestones")),
                    ("estimated_hours", np("预估工时, 数字")),
                    (
                        "period_ids",
                        ap("周期 UUID 数组, 来自 list_periods; 留空 = 待办池, 不进任何周期"),
                    ),
                    (
                        "client_request_id",
                        sp(
                            "可选幂等键: 同一次创建重试时传同一个值, 后端不会重复建 (重复会返回 409 + 已存在 task_key)",
                        ),
                    ),
                ],
                &["project_key", "title"],
            ),
        ),
        td(
            "create_subtask",
            "为已有任务创建子任务 (把大任务拆成可执行的小块)。父任务用 task_key 指定 (如 PROJ-1); 建独立主任务用 create_task, 一次要建多块就先调 propose_decomposition 出整体计划。子任务的周期自动跟随父任务, 无需也不能指定。指派给别人 (assignee_id 不是自己) 又没给 reviewer_id 时, 系统会把当前账号设为评审人, 不想自己验就显式给。提缺陷就是建在执行验证任务下的子任务: task_type=bug, description 写清环境/步骤/预期/实际。",
            obj(
                &[
                    ("task_key", sp("父任务标识, 如 PROJ-1")),
                    ("title", sp("任务标题")),
                    ("description", sp("可选; 提缺陷时写环境/步骤/预期/实际")),
                    (
                        "priority",
                        enum_schema(&["urgent", "high", "medium", "low", "none"]),
                    ),
                    (
                        "task_type",
                        enum_schema(&[
                            "feature",
                            "bug",
                            "design",
                            "revert",
                            "improvement",
                            "refactor",
                            "docs",
                            "chore",
                        ]),
                    ),
                    ("assignee_id", sp("负责人 UUID")),
                    (
                        "reviewer_id",
                        sp("评审人 UUID; 指派给别人又没给时, 创建者会被设为评审人"),
                    ),
                    ("start_at", sp("ISO 8601")),
                    ("due_at", sp("ISO 8601")),
                    ("estimated_hours", np("预估工时, 数字")),
                    (
                        "client_request_id",
                        sp(
                            "可选幂等键: 同一次创建重试时传同一个值, 后端不会重复建 (重复会返回 409 + 已存在 task_key)",
                        ),
                    ),
                ],
                &["task_key", "title"],
            ),
        ),
        td(
            "delete_task",
            "逻辑删除一张任务（进回收站，不是彻底删除；彻底删除只能超管在 Web 端做）。高风险操作：只有项目管理员或该任务创建人能删，父任务还有未删除子任务时会被拒；删后任务从看板消失、相关待审批单作废、写操作日志并通知相关人。调用前必须先向用户确认，不要连续批量删；需要恢复走 Web 回收站。",
            obj(
                &[
                    ("task_key", sp("任务标识, 如 PROJ-42")),
                    ("reason", sp("可选; 为什么删, 会写进任务日志和通知")),
                ],
                &["task_key"],
            ),
        ),
        // —— 阶段链 ——
        td(
            "list_task_chain_templates",
            "列出可用的阶段链模板: 模板 key/名称/各阶段 (标题后缀/任务类型/阶段目标)。阶段固定、前后依赖的流程性工作 (如标准研发链: 需求→方案→研发→测试) 用 create_task_chain 按模板一次生成, 而不是逐条 create_task。",
            obj(&[], &[]),
        ),
        td(
            "create_task_chain",
            "在项目下按阶段链模板一次创建整条任务链 (对应 Web 端新建任务的「阶段链」模式; 零散独立任务用 create_task)。template 取 list_task_chain_templates 返回的模板 key (standard_dev 标准研发链 / acceptance 验收链); 各阶段任务标题 = 「title_prefix · 阶段后缀」。assignee_id/reviewer_id 对整链统一生效, 生成后可按阶段用 update_task 再调; 未指定评审人的任务无法进入「评审中」。链任务同为根任务: period_ids 留空 = 待办池, 不进任何周期; 要进周期就传 list_periods 的 UUID。client_request_id 为整链幂等键: 同一次创建重试时传同一个值, 重试/重放时首任务即 409 并报出已建 task_key。",
            obj(
                &[
                    ("project_key", sp("项目标识, 如 PROJ")),
                    (
                        "template",
                        sp(
                            "链模板 key, 来自 list_task_chain_templates (standard_dev / acceptance 等)",
                        ),
                    ),
                    (
                        "title_prefix",
                        sp("标题前缀, 各阶段任务标题 = 「前缀 · 阶段后缀」"),
                    ),
                    (
                        "milestone_id",
                        sp("可选, 整链统一挂载的里程碑 UUID, 来自 list_milestones"),
                    ),
                    (
                        "period_ids",
                        ap("周期 UUID 数组, 来自 list_periods; 留空 = 待办池, 不进任何周期"),
                    ),
                    (
                        "assignee_id",
                        sp("可选, 整链统一负责人 UUID, 来自 get_project 的 members[].user_id 或 search_people"),
                    ),
                    (
                        "reviewer_id",
                        sp("可选, 整链统一评审人 UUID; 留空时每棒由建链者当评审人"),
                    ),
                    (
                        "client_request_id",
                        sp("可选整链幂等键: 重试时传同一个值, 首任务即 409 + 已建 task_key"),
                    ),
                ],
                &["project_key", "template", "title_prefix"],
            ),
        ),
        td(
            "propose_decomposition",
            "把需求切成结构化任务计划并校验, **不落库**。打算产出两张以上任务、或要跟人确认分工和依赖, 就先调本工具: 界面把计划摊成「拆解图」, 人改成员和依赖, 确认后才批量建任务。需求只是根节点, 不落库。nodes 每项至少 local_id(唯一, 如 n1) 和 title; 可选 parent_local_id(子任务挂一级下)、assignee_id、depends_on、其余字段见参数说明。**要进周期的一级节点传 period_ids(来自 list_periods 的 UUID); 留空 = 待办池, 不进任何周期; 子任务不传, 跟随父任务。** 最多 50 节点, 不许依赖环。固定阶段流程用 create_task_chain。",
            obj(
                &[
                    ("project_key", sp("项目标识, 如 PROJ")),
                    ("requirement", sp("被拆的需求名: 一句话, 30 字以内。只作拆解图的根节点和确认卡的标题, 不落成任务。别把周期 / 里程碑 / 版本号写进来 —— 那些属于任务字段, 塞进标题会把图和卡片撑爆")),
                    (
                        "nodes",
                        json!({
                            "type": "array",
                            "description": "拆解出的任务/子任务节点数组",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "local_id": sp("本次计划内唯一 id, 如 n1"),
                                    "title": sp("任务标题"),
                                    "parent_local_id": sp("可选, 父节点 local_id; 留空为一级任务"),
                                    "assignee_id": sp("可选, 建议负责人 UUID, 来自 get_project 的 members[].user_id"),
                                    "period_ids": ap("可选, 周期 UUID 数组, 来自 list_periods 的 id, 不是周期名。留空 = 待办池, 任务不进任何周期; 要进 Sprint 才填。子任务不要传, 周期自动跟随父任务"),
                                    "description": sp("可选, 任务描述"),
                                    "task_type": sp("可选, feature/design/improvement 等"),
                                    "reason": sp("可选, 为什么拆出这块"),
                                    "depends_on": ap("可选, 依赖的 local_id 数组, 表达交付物门槛")
                                },
                                "required": ["local_id", "title"]
                            }
                        }),
                    ),
                ],
                &["project_key", "requirement", "nodes"],
            ),
        ),
        td(
            "get_task",
            "获取任务详情 (状态/负责人/优先级/起止时间/子任务数)。blocked_by_open_count>0 表示有未完成前置任务、本任务被阻塞, 要先推它的前置 (具体前置用 list_task_dependencies 查); blocks_open_count>0 表示有后续任务在等它。已知 task_key 时用本工具; 不知道 key 先用 search_tasks 按标题搜。注意: transition_task 需要的 status_id 不在本响应里, 要调 get_project 取 statuses[].id。",
            obj(&[("task_key", sp("任务标识, 如 PROJ-42"))], &["task_key"]),
        ),
        td(
            "update_task",
            "修改任务字段 (标题/负责人/评审人/描述/起止时间/优先级/里程碑/预估工时/周期/关闭结论), 未传的字段保持原值。resolution 只对位于完成列的 bug 有效, 用于修正关闭结论, 清空由离开完成列自动完成。改状态不用本工具, 用 transition_task (会校验项目流转规则)。成功时响应附 change_receipt (旧值 → 新值), 原样转告发起人。API Key 开了高危变更审批时, 改负责人/截止时间/预估工时只挂单不生效: 响应带 pending_change_id, 用 get_pending_change 查结果。",
            obj(
                &[
                    ("task_key", sp("任务标识, 如 PROJ-42")),
                    (
                        "expected_updated_at",
                        sp("乐观锁: 先 get_task 读到的 updated_at, 原样回传"),
                    ),
                    ("title", sp("新标题")),
                    (
                        "assignee_id",
                        sp("负责人 UUID, 来自 get_project 的 members[].user_id 或 search_people"),
                    ),
                    ("reviewer_id", sp("评审人 UUID, 来源同上")),
                    ("description", sp("新描述")),
                    ("start_at", sp("ISO 8601")),
                    ("due_at", sp("ISO 8601")),
                    (
                        "priority",
                        enum_schema(&["urgent", "high", "medium", "low", "none"]),
                    ),
                    ("milestone_id", sp("里程碑 UUID, 来自 list_milestones")),
                    ("estimated_hours", np("预估工时, 数字")),
                    (
                        "resolution",
                        enum_schema(&[
                            "fixed",
                            "deferred",
                            "wontfix",
                            "duplicate",
                            "unreproducible",
                        ]),
                    ),
                    (
                        "period_ids",
                        ap(
                            "周期 UUID 数组, 整组替换, 来自 list_periods; 仅根任务可传, 子任务传了 400 (子任务周期跟随主任务)",
                        ),
                    ),
                ],
                &["task_key", "expected_updated_at"],
            ),
        ),
        td(
            "get_pending_change",
            "查询一张高危变更审批单的状态与明细 (change_id 来自 update_task 返回的 pending_change_id)。status: pending=仍待审批 / approved=已批准且变更已落库 / rejected=已被拒绝, 变更未生效 / expired=已过期, 变更未生效 / superseded=被同一任务上字段重叠的新审批单取代, 本单不再生效 (看新单即可) / cancelled=所属项目或任务已删除, 本单已作废。审批/拒绝用 approve_pending_change / reject_pending_change。",
            obj(
                &[(
                    "change_id",
                    sp("审批单 UUID, 来自 update_task 的 pending_change_id"),
                )],
                &["change_id"],
            ),
        ),
        td(
            "approve_pending_change",
            "批准一张高危变更审批单 (change_id 来自 update_task 或 get_pending_change)。批准后变更立即落库生效, 可用 get_task 核对。仅当你是审批人 (API Key 属主或项目管理员) 时才能批; 非审批人调用会 403。本单要改的字段在挂单后已被改过时返回 409 (冲突文案会点名字段), 此时拒绝本单并重新 get_task 后再发起。",
            obj(
                &[("change_id", sp("审批单 UUID")), ("note", sp("可选备注"))],
                &["change_id"],
            ),
        ),
        td(
            "reject_pending_change",
            "拒绝一张高危变更审批单 (change_id 来自 update_task 或 get_pending_change)。拒绝后变更不生效, 任务保持原状。仅当你是审批人时能拒; 非审批人调用会 403。",
            obj(
                &[("change_id", sp("审批单 UUID")), ("note", sp("可选备注"))],
                &["change_id"],
            ),
        ),
        td(
            "transition_task",
            "把任务流转到目标状态。status_id 必须是 get_project 返回的 statuses[].id (UUID), 不要传状态名称; 改标题/负责人等字段用 update_task。被规则拦截时改用允许的目标状态, 或让管理员调规则。⚠️ 主任务进「评审中」有三道门槛: 任务上得有评审人 (没有会被拒); 未关闭的子任务必须先全部完工 (缺陷挂在执行验证任务下, 没清完过不去); 有交接单规则时还需本轮单据的「## 交付内容」填齐。出「评审中」需评审人在「## 评审结果」写结论; 被拦时错误文本说明缺哪一步。转入完成类状态: actual_hours 报本次实际投入, 不传则按预估工时自动补一条并标为自动补录 (仅当该任务还没有工时记录), 记在负责人名下; 是 bug 时必须给 resolution 关闭结论。",
            obj(
                &[
                    ("task_key", sp("任务标识, 如 PROJ-42")),
                    ("status_id", sp("目标状态 UUID")),
                    (
                        "expected_updated_at",
                        sp("乐观锁: 先 get_task 读到的 updated_at, 原样回传"),
                    ),
                    (
                        "actual_hours",
                        np("转入完成列时汇报的实际投入工时; 不传按预估工时落账"),
                    ),
                    ("work_log_note", sp("自动落账工时的说明, 可选")),
                    (
                        "resolution",
                        enum_schema(&[
                            "fixed",
                            "deferred",
                            "wontfix",
                            "duplicate",
                            "unreproducible",
                        ]),
                    ),
                ],
                &["task_key", "status_id", "expected_updated_at"],
            ),
        ),
        // —— 交接单（主任务交付-评审）——
        td(
            "list_handovers",
            "列出任务的交接单轮次 (第几轮 round_no / 单据文档 wiki_id+标题 / 是否已评审 outcome approved|rejected / 交付内容与评审结果各自填没填)。主任务进 / 出「评审中」有交接单门槛, 先看这里确认缺哪一步; 新建用 create_handover。",
            obj(&[("task_key", sp("任务标识, 如 PROJ-42"))], &["task_key"]),
        ),
        td(
            "create_handover",
            "为任务新建**本轮**交接单 (一轮一张, 单据是一篇项目文档)。返回的 wiki_id 用 wiki_read_content / wiki_write_content 读写: 交付方在「## 交付内容」小节写本次交付内容 (进「评审中」前必填), 评审方在「## 评审结果」小节写结论 (出「评审中」前必填)。上一轮还没评审完会被拒绝 (先走完, 或用 delete_handover 删掉再建)。子任务不需要交接单。",
            obj(&[("task_key", sp("任务标识, 如 PROJ-42"))], &["task_key"]),
        ),
        td(
            "delete_handover",
            "删除任务的**最新一轮**交接单 (建错了用), 单据文档一并软删。只能删最新一轮; 删掉后同一轮次号可以重建。",
            obj(
                &[
                    ("task_key", sp("任务标识, 如 PROJ-42")),
                    ("handover_id", sp("交接单 id, 来自 list_handovers")),
                ],
                &["task_key", "handover_id"],
            ),
        ),
        // —— 任务附件 (文件字节一律本地落盘/读盘, 不进模型上下文) ——
        td(
            "list_task_attachments",
            "列出任务附件 (id / 文件名 / 类型 / 大小 / 上传人 / 时间)。下载用 download_task_attachment (直接落本地磁盘), 上传用 upload_task_attachment。",
            obj(&[("task_key", sp("任务标识, 如 PROJ-42"))], &["task_key"]),
        ),
        td(
            "download_task_attachment",
            "把任务附件**直接下载到本地磁盘** (默认 ~/Downloads, 可用 path 指定目录), 返回保存路径与文件大小; 文件内容不进模型上下文 —— 需要看内容时再用你自己的文件读取工具处理落盘文件。attachment_id 来自 list_task_attachments。",
            obj(
                &[
                    ("task_key", sp("任务标识, 如 PROJ-42")),
                    ("attachment_id", sp("附件 id, 来自 list_task_attachments")),
                    ("path", sp("可选, 保存目录 (支持 ~ 前缀), 默认 ~/Downloads")),
                ],
                &["task_key", "attachment_id"],
            ),
        ),
        td(
            "upload_task_attachment",
            "把**本机文件**上传为任务附件 (file_paths 传本机文件路径数组, 适配器直接读盘上传, 文件字节不经模型上下文)。单文件 ≤50MB, 空文件拒绝; 分片续传协议, 同一文件重传自动续上已传分片。返回每个文件的附件 id 与 url (url 可写进评论/描述)。新建任务要带附件: 先 create_task 拿 task_key 再调本工具。",
            obj(
                &[
                    ("task_key", sp("任务标识, 如 PROJ-42")),
                    ("file_paths", ap("本机文件路径数组 (绝对路径)")),
                ],
                &["task_key", "file_paths"],
            ),
        ),
        td(
            "search_tasks",
            "跨项目搜索任务: keyword 模糊匹配标题或编号; 可按 project_key 收窄到单个项目、按 priority 精确筛。scope=assignee (默认, 我负责的) / reporter (我创建的) / reviewer (我评审的) / all (可见项目全部)。overdue=true 只看逾期, due_soon=true 只看 7 天内到期, blocked=true 只看有未完成前置的。不支持按状态 / 负责人筛。每项带 blocked_by_open_count (未完成前置数): >0 表示被阻塞, 先推它的前置任务而非它本身 (具体前置用 list_task_dependencies 查)。已知 task_key 要完整详情直接用 get_task。",
            obj(
                &[
                    ("keyword", sp("标题或编号模糊匹配")),
                    ("project_key", sp("可选, 只搜这个项目")),
                    (
                        "scope",
                        enum_schema(&["assignee", "reporter", "reviewer", "all"]),
                    ),
                    (
                        "priority",
                        enum_schema(&["urgent", "high", "medium", "low", "none"]),
                    ),
                    ("overdue", bp("只看已逾期")),
                    ("due_soon", bp("只看 7 天内到期")),
                    ("blocked", bp("true=只看被阻塞, false=只看可推进")),
                ],
                &[],
            ),
        ),
        td(
            "list_comments",
            "列出任务的评论, 分页返回, **最新在前**。写评论用 comment_task; 任务字段本身用 get_task。",
            obj(
                &[
                    ("task_key", sp("任务标识, 如 PROJ-42")),
                    ("page", sp("可选, 页码, 从 1 开始")),
                    ("page_size", sp("可选, 每页条数, 默认 30, 最大 100")),
                ],
                &["task_key"],
            ),
        ),
        td(
            "comment_task",
            "给任务添加评论 (纯文本或 Markdown), 用于汇报进展、说明阻塞原因、记录结论。查看已有评论用 list_comments。注意: 评论不改变任务状态, 推进状态要用 transition_task。",
            obj(
                &[("task_key", sp("任务标识, 如 PROJ-42")), ("body", sp("评论内容"))],
                &["task_key", "body"],
            ),
        ),
        // —— 任务依赖 ——
        td(
            "list_task_dependencies",
            "列出任务的依赖关系 (被谁阻塞/阻塞谁), 每条依赖带 dependency_id (remove_task_dependency 的必填参数)。添加用 add_task_dependency。",
            obj(&[("task_key", sp("任务标识, 如 PROJ-42"))], &["task_key"]),
        ),
        td(
            "add_task_dependency",
            "添加依赖: task_key 被 depends_on_task_key 阻塞 (如 PROJ-3 依赖 PROJ-1)。两任务须同项目, 都用任务 key; 查看/移除用 list_task_dependencies / remove_task_dependency。",
            obj(
                &[
                    ("task_key", sp("任务标识, 如 PROJ-42")),
                    ("depends_on_task_key", sp("前置任务 key")),
                ],
                &["task_key", "depends_on_task_key"],
            ),
        ),
        td(
            "remove_task_dependency",
            "移除任务的一条依赖。dependency_id 是依赖关系的 id (来自 list_task_dependencies), 不是任务 key。添加用 add_task_dependency。",
            obj(
                &[
                    ("task_key", sp("任务标识, 如 PROJ-42")),
                    (
                        "dependency_id",
                        sp("依赖记录 UUID, 来自 list_task_dependencies"),
                    ),
                ],
                &["task_key", "dependency_id"],
            ),
        ),
        // —— 通知 ——
        td(
            "list_notifications",
            "列出我的站内通知 (@我/分配给我/状态变更等), 分页返回, 默认只看未读, 全部通知传 unread_only=false。想知道「有什么跟我相关、接下来该做什么」从这里开始。标记已读用 mark_notification_read / mark_all_notifications_read。",
            obj(
                &[
                    ("unread_only", sp("true/false, 默认 true")),
                    ("page", sp("可选, 页码, 从 1 开始")),
                    ("page_size", sp("可选, 每页条数, 默认 30, 最大 100")),
                ],
                &[],
            ),
        ),
        td(
            "mark_notification_read",
            "把指定通知标记为已读。notification_id 来自 list_notifications (UUID); 批量已读用 mark_all_notifications_read。",
            obj(&[("notification_id", sp("通知 UUID, 来自 list_notifications"))], &["notification_id"]),
        ),
        td(
            "mark_all_notifications_read",
            "把我的全部未读通知标记为已读, 无参数。只处理个别通知用 mark_notification_read。",
            obj(&[], &[]),
        ),
        // —— 统计与工时 ——
        td(
            "get_project_summary",
            "获取项目统计概览: 任务数、状态分布、逾期数 (overdue_count)、完成率、成员数、预估工时 vs 实际工时。状态列表/成员 UUID 等写操作所需详情在 get_project; 按人看负载用 get_project_efficiency 的 member_load。",
            obj(&[("project_key", sp("项目标识, 如 PROJ"))], &["project_key"]),
        ),
        td(
            "get_project_efficiency",
            "获取项目效能统计: ① 周期漏斗 stage_cycle —— 已完成任务在 待处理/进行中/评审中 各列的平均停留天数 (avg_days, 不足 1 天是小数, count=样本段数), 哪列最长哪里就是瓶颈; ② 成员负载 member_load —— 每人 进行中 in_progress / 未完成 open / 逾期 overdue 数量, 谁过载谁闲置一眼可见; ③ 交付趋势 delivery_trend —— 近 12 周每周 新增 created / 完成 done 数, 看团队节奏; ④ 质量卡 quality —— bug_total / bug_done / bug_trend (近 12 周新增与关闭) / avg_fix_days (创建到最终关闭, 重开过按最后关闭算) / resolution_dist / first_pass_rate (首轮交接单通过率) / reopen_rate (重开率) / bug_orphan (无父任务 bug 数) / by_parent / by_stage (父任务标题「 · 」尾段解析出的阶段)。回答「项目卡在哪、谁负荷重、质量在变好还是变差」时用; 只要完成率/工时快照用 get_project_summary。",
            obj(
                &[("project_key", sp("项目标识, 如 PROJ"))],
                &["project_key"],
            ),
        ),
        td(
            "list_work_logs",
            "列出工时记录, 分页返回, 最新在前; **total_hours 是筛选条件下的全部工时合计**, 做汇总用它。可按项目/任务/用户/日期范围组合筛选; 不传参数默认返回我自己的, 但传了 project_key/project_id/task_key 而不传 user_id 时返回该项目/任务的**全部成员**工时(与 get_project_summary 的同口径)。记录会越积越多——查历史务必带日期范围 (date_from/date_to) 或任务/项目筛选。录入工时用 set_work_log。",
            obj(
                &[
                    ("project_key", sp("可选, 推荐用这个代替 project_id")),
                    ("project_id", sp("可选, UUID")),
                    ("task_key", sp("可选, 如 PROJ-42")),
                    ("user_id", sp("可选, UUID, 超管可查他人")),
                    ("date_from", sp("可选, YYYY-MM-DD")),
                    ("date_to", sp("可选, YYYY-MM-DD")),
                    ("page", sp("可选, 页码, 从 1 开始")),
                    ("page_size", sp("可选, 每页条数, 默认 30, 最大 100")),
                ],
                &[],
            ),
        ),
        td(
            "set_work_log",
            "录入一条工时, date (YYYY-MM-DD) 与 hours (数字) 必填。推荐带 task_key 关联到具体任务; 没有对应任务时用 project_key 记项目级工时。查询或核对已录工时用 list_work_logs。",
            obj(
                &[
                    ("task_key", sp("任务标识, 如 PROJ-42, 推荐")),
                    ("project_key", sp("项目标识, 当没有 task_key 时用")),
                    ("date", sp("日期, YYYY-MM-DD, 必填")),
                    ("hours", sp("工时, 数字, 必填")),
                    ("description", sp("可选备注")),
                ],
                &["date", "hours"],
            ),
        ),
        // —— 项目模板 ——
        td(
            "list_project_templates",
            "列出所有项目模板 (内置 + 用户自定义) 及模板 UUID。从模板建项目用 create_project_from_template; 空白项目用 create_project。",
            obj(&[], &[]),
        ),
        td(
            "create_project_from_template",
            "从模板创建新项目 (自带状态列/字段等结构)。template_id 来自 list_project_templates; project_key 大写字母+数字且唯一, 创建后不可改。空白项目用 create_project。",
            obj(
                &[
                    ("template_id", sp("模板 UUID, 来自 list_project_templates")),
                    ("name", sp("新项目名")),
                    ("project_key", sp("新项目 Key, 大写字母数字")),
                    ("description", sp("可选, 项目描述")),
                ],
                &["template_id", "name", "project_key"],
            ),
        ),
        // —— 自定义字段 ——
        td(
            "list_custom_fields",
            "列出项目的自定义字段定义 (field_key/类型/可选值)。写字段值用 set_task_custom_fields, field_key 取自这里。",
            obj(&[("project_key", sp("项目标识, 如 PROJ"))], &["project_key"]),
        ),
        td(
            "set_task_custom_fields",
            "设置任务的自定义字段值。field_key 来自 list_custom_fields; values_json 是 JSON 字符串 (如 {\"severity\":\"P0\"}), 不是嵌套对象。基础字段 (优先级/负责人等) 用 update_task。",
            obj(
                &[
                    ("task_key", sp("如 PROJ-42")),
                    (
                        "values_json",
                        sp("JSON 字符串, 如 {\"severity\": \"P0\", \"story_points\": 3}"),
                    ),
                ],
                &["task_key", "values_json"],
            ),
        ),
        td(
            "create_custom_field",
            "为项目新增一个自定义字段定义 (需项目 manager 权限)。field_type 四选一: text(文本)/number(数字)/single_select(单选)/multi_select(多选); select 类型用 options 传允许值数组 (如 [\"P0\",\"P1\"])。field_key 1-64 位字母数字下划线, 建后不可改, 同名会 400。给任务填值用 set_task_custom_fields。",
            obj(
                &[
                    ("project_key", sp("项目标识, 如 PROJ")),
                    (
                        "field_key",
                        sp("字段标识, 1-64 位字母数字下划线, 建后不可改"),
                    ),
                    ("field_name", sp("字段显示名")),
                    (
                        "field_type",
                        enum_schema(&["text", "number", "single_select", "multi_select"]),
                    ),
                    (
                        "options",
                        ap("可选, 仅 select 类型: 允许的选项数组, 如 [\"P0\",\"P1\"]"),
                    ),
                    ("is_required", bp("可选, 是否必填, 默认 false")),
                    ("sort_order", np("可选, 排序序号")),
                ],
                &["project_key", "field_key", "field_name", "field_type"],
            ),
        ),
        // —— 状态流转规则 ——
        td(
            "list_transition_rules",
            "列出项目的状态流转规则 (按优先级从高到低)。规则按优先级匹配, 第一条命中的决定是否允许流转, 最后一条兜底规则始终拒绝。改规则前先看这里拿 rule_id。",
            obj(
                &[("project_key", sp("项目标识, 如 PROJ"))],
                &["project_key"],
            ),
        ),
        td(
            "create_transition_rule",
            "新增一条状态流转规则 (需项目 manager 权限)。条件字段留空 = 不限; action 二选一: allow(允许)/block(拒绝); priority 越大越先匹配。改规则用 update_transition_rule, 先看现状用 list_transition_rules。存量规则里可能见到 action=require_approval, 按 block 理解, 不要再用这个值。",
            obj(
                &[
                    ("project_key", sp("项目标识, 如 PROJ")),
                    (
                        "action",
                        enum_schema(&["allow", "block"]),
                    ),
                    ("priority", np("优先级, 整数, 越大越先匹配")),
                    (
                        "from_category",
                        enum_schema(&["todo", "active", "review", "done", "canceled"]),
                    ),
                    (
                        "to_category",
                        enum_schema(&["todo", "active", "review", "done", "canceled"]),
                    ),
                    (
                        "project_role",
                        enum_schema(&["manager", "member", "viewer"]),
                    ),
                    (
                        "task_relation",
                        enum_schema(&["assignee", "reviewer", "reporter"]),
                    ),
                ],
                &["project_key", "action", "priority"],
            ),
        ),
        td(
            "update_transition_rule",
            "修改一条状态流转规则 (需项目 manager 权限)。rule_id 来自 list_transition_rules; 只传要改的字段即可, 未传的条件保持原值。",
            obj(
                &[
                    ("project_key", sp("项目标识, 如 PROJ")),
                    ("rule_id", sp("规则 UUID, 来自 list_transition_rules")),
                    (
                        "action",
                        enum_schema(&["allow", "block"]),
                    ),
                    ("priority", np("优先级, 整数")),
                    (
                        "from_category",
                        enum_schema(&["todo", "active", "review", "done", "canceled"]),
                    ),
                    (
                        "to_category",
                        enum_schema(&["todo", "active", "review", "done", "canceled"]),
                    ),
                    (
                        "project_role",
                        enum_schema(&["manager", "member", "viewer"]),
                    ),
                    (
                        "task_relation",
                        enum_schema(&["assignee", "reviewer", "reporter"]),
                    ),
                ],
                &["project_key", "rule_id"],
            ),
        ),
        td(
            "delete_transition_rule",
            "删除一条状态流转规则 (需项目 manager 权限)。rule_id 来自 list_transition_rules。",
            obj(
                &[("rule_id", sp("规则 UUID, 来自 list_transition_rules"))],
                &["rule_id"],
            ),
        ),
        // —— CSV 导入导出 ——
        td(
            "export_tasks",
            "把项目全部任务导出为 CSV **直接下载到本地磁盘** (默认 ~/Downloads, 可用 path 指定目录), 返回保存路径与行数; CSV 内容不进上下文 —— 表落在磁盘上, 要看内容还得另外读文件。查任务明细用 search_tasks, 要统计口径用 get_project_summary。",
            obj(
                &[
                    ("project_key", sp("项目标识, 如 PROJ")),
                    ("path", sp("可选, 保存目录 (支持 ~ 前缀), 默认 ~/Downloads")),
                ],
                &["project_key"],
            ),
        ),
        td(
            "search_people",
            "按姓名或账号找人, 返回 id / display_name / account, 分页返回。分配负责人或评审人、评论里 @ 人、需要某人 UUID 时用它 —— 普通账户也能调。项目内成员也可直接从 get_project 的 members 取; 要系统角色、停用状态这类管理信息才用 list_users (仅超管)。",
            obj(
                &[
                    ("keyword", sp("姓名或账号的关键字, 模糊匹配; 不传则按姓名顺序返回前 20 人")),
                    ("page", sp("可选, 页码, 从 1 开始")),
                    ("page_size", sp("可选, 每页条数, 默认 20, 最大 50")),
                ],
                &[],
            ),
        ),
        td(
            "list_users",
            "列出系统用户 (账号/姓名/UUID/角色), 分页返回, 仅超级管理员可用 (普通账户 403)。只想找人派活、看 UUID 用 search_people —— 登录即可, 字段也更窄。查当前账户自己的信息用 me。",
            obj(
                &[
                    ("page", sp("可选, 页码, 从 1 开始")),
                    ("page_size", sp("可选, 每页条数, 默认 30, 最大 100")),
                ],
                &[],
            ),
        ),
        td(
            "me",
            "获取当前 API Key 对应的账户信息 (用户 UUID、账号、姓名、系统角色) 与所属部门 departments[].id/name/code/path_names。写部门文档时用这里的部门 id 作为 wiki_create 的 department_id; 为空表示账户未加入部门。查其他用户用 search_people, 查可用项目用 list_projects。",
            obj(&[], &[]),
        ),
        // —— 邮件通知偏好 (docs/21: 邮件 = 站内通知外发) ——
        td(
            "list_my_notification_settings",
            "读自己的邮件通知偏好 (已绑定的 email / 是否接收邮件 email_notify_enabled / 系统是否配了 SMTP)。配合 update_my_notification_settings 使用。",
            obj(&[], &[]),
        ),
        td(
            "update_my_notification_settings",
            "写自己的邮件通知偏好: email_notify_enabled 传 true/false (boolean)。需先绑定邮箱 —— 邮箱只能在网站「个人设置」里改, 这里没有对应工具。开启后, 你收到的所有站内通知 (范围与站内一致, 不分事件类型) 都会同步发邮件到你的邮箱。",
            obj(
                &[(
                    "email_notify_enabled",
                    json!({"type":"boolean","description":"是否接收邮件通知"}),
                )],
                &["email_notify_enabled"],
            ),
        ),
        // —— 组织架构 (搭建期的 agent 代劳入口, 均需超管) ——
        // 注: 成员账号创建 (POST /users) 属身份治理, 后端原则性不放给 API Key, 故不提供 create_user 工具;
        // 邀请成员走管理端 UI (用户页新建, 创建成功一键复制账号信息转交同事)。
        td(
            "list_departments",
            "列出组织架构部门 (id/parent_id/名称/code/sort_order/path_names 层级路径)。搭建组织架构先调本工具看现状, 再按需 create_department; parent_id 取值也来自这里。",
            obj(&[], &[]),
        ),
        td(
            "create_department",
            "创建部门, 仅超级管理员可用。code 全局唯一 (如 DEV/QA); parent_id 可选 (不传=顶级部门), 取自 list_departments 的 id。搭建组织架构时建议先建顶级部门再逐层建子部门。",
            obj(
                &[
                    ("name", sp("部门名")),
                    ("code", sp("部门编码, 全局唯一")),
                    ("parent_id", sp("可选, 父部门 UUID, 来自 list_departments")),
                    ("sort_order", ip("可选, 同级排序, 越小越靠前")),
                ],
                &["name", "code"],
            ),
        ),
        td(
            "update_department",
            "修改部门名称/编码/同级排序, 未传字段保持原值, 仅超级管理员可用。department_id 来自 list_departments。调整层级 (换父部门) 暂不支持, 需删除后重建。",
            obj(
                &[
                    ("department_id", sp("部门 UUID, 来自 list_departments")),
                    ("name", sp("新名称")),
                    ("code", sp("新编码")),
                    ("sort_order", ip("同级排序")),
                ],
                &["department_id"],
            ),
        ),
        td(
            "delete_department",
            "删除部门 (软删, 操作留痕), 仅超级管理员可用。department_id 来自 list_departments; reason 可选。删除是逻辑删除, 误删需联系管理员从数据侧恢复。",
            obj(
                &[
                    ("department_id", sp("部门 UUID, 来自 list_departments")),
                    ("reason", sp("可选, 删除原因")),
                ],
                &["department_id"],
            ),
        ),
        // —— 邀请链接 ——
        // ⚠️ 生成/查看/吊销邀请链接只是「发一个自助注册链接」(建号走公开注册页、固定 user 角色、
        //    自己设密码), 与「创建成员」不是一回事; 普通成员本来就能生成自己部门的邀请。
        //    权限沿后端口径: 超管→任意部门; 普通成员→只能邀自己所属部门。
        td(
            "create_invite_link",
            "为某个部门生成一个自助注册邀请链接 (7 天有效、不限次数)。拿到链接的人走公开注册页建号 (固定 user 角色、自己设密码)。需先有部门: 用 list_departments 取 department_id。权限: 超管可邀任意部门, 普通成员只能邀自己所属部门。返回含 token 与 department/有效期/use_count —— 把链接拼成 /invite/<token> 发给对方 (如 http://服务器/invite/ab12cd...)。",
            obj(
                &[
                    ("department_id", sp("部门 UUID, 来自 list_departments")),
                    ("label", sp("可选, 备注标签, 如 '销售组 2026Q4'")),
                ],
                &["department_id"],
            ),
        ),
        td(
            "list_invite_links",
            "列出当前用户可见的邀请链接 (普通成员只看自己创建的, 超管看全部), 含 link/token/label/部门/有效期/use_count/是否已吊销。生成后用本工具核对链接, 吊销用 revoke_invite_link。",
            obj(&[], &[]),
        ),
        td(
            "revoke_invite_link",
            "吊销一个邀请链接 (创建者本人或超管, 幂等)。invite_id 来自 list_invite_links。吊销后该链接立即失效, 已建号用户不受影响。",
            obj(
                &[("invite_id", sp("邀请链接 UUID, 来自 list_invite_links"))],
                &["invite_id"],
            ),
        ),
        // —— Wiki 文档 (屏蔽 CRDT, 读写纯 Markdown) ——
        td(
            "wiki_list",
            "列出 Wiki 文档元信息 (id/标题/版本号/最近修改时间, 按最近修改倒序; 元信息很小, **返回全量**), 返回的 id 即其他 wiki 工具的 wiki_id。归属三选一且互斥: 两个参数都不传 = 你的个人文档; 传 project_key = 该项目下的文档; 传 department_id = 你所属的某个部门文档 (id 来自 me 的 departments)。按内容找文档用 wiki_search。",
            obj(
                &[
                    ("project_key", sp("可选, 项目标识, 如 PROJ")),
                    ("department_id", sp("可选, 部门 UUID, 来自 me 的 departments[].id")),
                ],
                &[],
            ),
        ),
        td(
            "wiki_get",
            "Wiki 文档元信息 (标题/版本号/可见性等), 不含正文。正文在 wiki_read_content (其返回的 version 是 wiki_write_content 的必填 base_version)。",
            obj(&[("wiki_id", sp("文档 UUID"))], &["wiki_id"]),
        ),
        td(
            "wiki_create",
            "创建 Wiki 文档, 可选初始 Markdown 内容 (source), 返回新文档 id 和 version。归属三选一且互斥: 两个参数都不传 = 个人文档; 传 project_key = 项目文档; 传 department_id = 部门文档 (id 来自 me 的 departments[].id, 只能是你所属的部门)。想按现成模板 (会议纪要/周报/PRD 等) 写, 先 list_doc_templates 看结构, 再照它把内容填好、一次性写进 source。修改已有文档用 wiki_write_content。正文只用 Markdown 原生语义, 不写 HTML 标签/style 属性/改字号的 span: Markdown 没有字号语法, 强调就用标题层级或 **加粗**。",
            obj(
                &[
                    ("project_key", sp("可选, 项目标识, 如 PROJ")),
                    ("department_id", sp("可选, 部门 UUID, 来自 me 的 departments[].id")),
                    ("title", sp("文档标题")),
                    ("source", sp("可选, 初始 Markdown 内容 (只用原生语义, 不写 HTML)")),
                ],
                &["title"],
            ),
        ),
        td(
            "list_doc_templates",
            "列出全公司共享的文档模板 (id/标题/说明/正文 source), 无参数。想按模板写文档先调本工具: 取模板正文当结构参考 (标题层级/小节/表格列), 把内容填好写出完整 Markdown, 再交给 wiki_create 的 source (改已有文档则 wiki_write_content)。注意: 模板正文是空骨架 (空小节/空表格), 只作参考、别原样照抄; 模板不属任何项目, 与 list_project_templates (项目模板) 是两回事。",
            obj(&[], &[]),
        ),
        td(
            "wiki_read_content",
            "读取 Wiki 文档正文 (纯 Markdown) 与当前版本号 version, 返回**完整内容**。写文档前必须先调本工具: 返回的 version 是 wiki_write_content 必填的 base_version。只要标题/版本号等元信息用 wiki_get。",
            obj(&[("wiki_id", sp("文档 UUID"))], &["wiki_id"]),
        ),
        td(
            "wiki_write_content",
            "整篇覆盖写入 Wiki 文档 (Markdown)。base_version 必填, 取 wiki_read_content 刚返回的 version; 409 时重读最新版, 把两边改动合并后再写。只改局部且文档可能有人在线编辑时, 改用 wiki_edit_content (整篇覆盖会冲掉别人的并发输入)。重要修改前可先 wiki_create_bookmark 打书签留快照。正文只用 Markdown 原生语义, 不写 HTML 标签/style 属性/改字号的 span: Markdown 没有字号语法, 强调就用标题层级或 **加粗**。",
            obj(
                &[
                    ("wiki_id", sp("文档 UUID")),
                    ("content", sp("完整 Markdown 正文 (整篇替换, 只用原生语义, 不写 HTML)")),
                    (
                        "base_version",
                        ip("基于的版本号, 来自 wiki_read_content 返回的 version"),
                    ),
                ],
                &["wiki_id", "content", "base_version"],
            ),
        ),
        td(
            "wiki_edit_content",
            "局部修改 Wiki 文档: 把正文中**唯一一处** old_string 替换为 new_string, 走协同编辑通道 (CRDT) 合并——**有人在线编辑时必须用它**, 整篇覆盖 (wiki_write_content) 会冲掉别人的并发输入。无需 base_version。old_string 必须恰好只出现一次: 找不到 (0 处) 先 wiki_read_content 读最新内容; 多处命中就扩大上下文 (多带几行前后内容) 让它唯一。整篇重写/全文替换才用 wiki_write_content。正文只用 Markdown 原生语义, 不写 HTML 标签/style 属性/改字号的 span: Markdown 没有字号语法, 强调就用标题层级或 **加粗**。",
            obj(
                &[
                    ("wiki_id", sp("文档 UUID")),
                    (
                        "old_string",
                        sp("要被替换掉的原文片段, 必须在文档中恰好出现一次"),
                    ),
                    ("new_string", sp("替换后的新内容 (只用 Markdown 原生语义, 不写 HTML)")),
                ],
                &["wiki_id", "old_string", "new_string"],
            ),
        ),
        td(
            "wiki_update_title",
            "只修改 Wiki 文档标题, 不动正文, 无需 base_version。改正文用 wiki_write_content。",
            obj(
                &[("wiki_id", sp("文档 UUID")), ("title", sp("新标题"))],
                &["wiki_id", "title"],
            ),
        ),
        // —— Wiki 行内批注 ——
        td(
            "wiki_list_annotations",
            "列出 Wiki 文档上的行内批注 (id/锚文本 anchor_text/批注正文 body/作者/是否已解决 resolved_at), 按创建时间正序。收到「文档里你写的行被批注」事件后用它看批注详情; 处理完 (按批注改了文档) 用 wiki_resolve_annotation 标记解决。",
            obj(&[("wiki_id", sp("文档 UUID"))], &["wiki_id"]),
        ),
        td(
            "wiki_resolve_annotation",
            "把一条行内批注标记为已解决 (annotation_id 来自 wiki_list_annotations)。一般流程: 按批注内容改完文档后调它收尾; 解决后批注作者会收到站内回告, 无需再单独通知。仅能解决自己有权限的批注 (作者本人或有文档写权限)。",
            obj(
                &[("annotation_id", sp("批注 UUID, 来自 wiki_list_annotations"))],
                &["annotation_id"],
            ),
        ),
        // —— Wiki 搜索与版本历史 ——
        td(
            "wiki_search",
            "全文搜索 Wiki 文档 (标题+正文), 返回命中列表 (id/标题/版本号/上下文片段); project_key 可选限定项目范围。同时要搜任务/项目/用户用 search_all。",
            obj(
                &[
                    ("keyword", sp("搜索关键字")),
                    ("project_key", sp("可选, 限定项目")),
                ],
                &["keyword"],
            ),
        ),
        // —— 全局搜索 ——
        td(
            "search_all",
            "全局搜索: 一次调用同时查项目/任务/用户/部门 (全局) 和 Wiki 全文, 分组返回合并结果; 任务/项目只回关键字段避免上下文膨胀。project_key 可选限定 Wiki 搜索范围。",
            obj(
                &[
                    ("keyword", sp("搜索关键字")),
                    ("project_key", sp("可选, 限定 Wiki 搜索项目")),
                ],
                &["keyword"],
            ),
        ),
        td(
            "wiki_list_versions",
            "列出 Wiki 文档的版本, 分页返回, **最新在前**。只含元信息, **不带正文** (正文用 wiki_get_version 按需读)。version_id 供 wiki_get_version / wiki_restore_version 使用。",
            obj(
                &[
                    ("wiki_id", sp("文档 UUID")),
                    ("page", sp("可选, 页码, 从 1 开始")),
                    ("page_size", sp("可选, 每页条数, 默认 30, 最大 100")),
                ],
                &["wiki_id"],
            ),
        ),
        td(
            "wiki_get_version",
            "读取 Wiki 某历史版本的正文 (Markdown, **完整内容**), version_id 来自 wiki_list_versions。回滚用 wiki_restore_version; 读当前正文用 wiki_read_content。",
            obj(
                &[
                    ("wiki_id", sp("文档 UUID")),
                    ("version_id", sp("版本 UUID")),
                ],
                &["wiki_id", "version_id"],
            ),
        ),
        td(
            "wiki_create_bookmark",
            "给 Wiki 文档当前内容创建书签快照 (不改正文), 供之后回滚定位。回滚用 wiki_restore_version。",
            obj(
                &[
                    ("wiki_id", sp("文档 UUID")),
                    ("commit_message", sp("可选, 书签说明")),
                ],
                &["wiki_id"],
            ),
        ),
        td(
            "wiki_restore_version",
            "把 Wiki 文档回滚到指定历史版本 (整篇替换, 版本号+1)。version_id 来自 wiki_list_versions, 可先 wiki_get_version 确认内容。",
            obj(
                &[
                    ("wiki_id", sp("文档 UUID")),
                    ("version_id", sp("版本 UUID")),
                ],
                &["wiki_id", "version_id"],
            ),
        ),
        // —— 里程碑 ——
        td(
            "list_milestones",
            "列出项目的里程碑, 分页返回。每条含 id/名称/到期日/是否达成/owner/进度百分比/计算状态 on_track|at_risk|delayed/reached。返回的 id 用于 update_milestone 及任务的 milestone_id。",
            obj(
                &[
                    ("project_key", sp("项目标识, 如 PROJ")),
                    ("page", sp("可选, 页码, 从 1 开始")),
                    ("page_size", sp("可选, 每页条数, 默认 30, 最大 100")),
                ],
                &["project_key"],
            ),
        ),
        td(
            "create_milestone",
            "为项目创建里程碑 (阶段目标节点, 如 v1.0 发布)。due_date 格式 YYYY-MM-DD。owner_user_id 可选 (UUID), 不传时后续 list 会 fallback 到项目 manager。需项目 manager 权限。把任务挂到里程碑用 create_task/update_task 的 milestone_id。",
            obj(
                &[
                    ("project_key", sp("项目标识, 如 PROJ")),
                    ("name", sp("里程碑名, 如 v1.0")),
                    ("due_date", sp("YYYY-MM-DD")),
                    ("owner_user_id", sp("可选, 负责人 UUID")),
                ],
                &["project_key", "name"],
            ),
        ),
        td(
            "update_milestone",
            "修改里程碑: 改名/改到期日/标记达成 (is_reached=true)/改负责人 (owner_user_id, 传 null 清除), 未传字段保持原值。milestone_id 来自 list_milestones。",
            obj(
                &[
                    ("milestone_id", sp("里程碑 UUID")),
                    (
                        "expected_updated_at",
                        sp("乐观锁: 先 list_milestones 读到的 updated_at, 原样回传"),
                    ),
                    ("name", sp("新名称")),
                    ("due_date", sp("YYYY-MM-DD")),
                    (
                        "is_reached",
                        json!({"type": "boolean", "description": "true=标记达成"}),
                    ),
                    (
                        "owner_user_id",
                        json!({"type": ["string", "null"], "description": "负责人 UUID, null 清除"}),
                    ),
                ],
                &["milestone_id", "expected_updated_at"],
            ),
        ),
        // —— 迭代周期 ——
        td(
            "list_periods",
            "列出项目的迭代周期, 分页返回。每条含 id/名称/状态 planned|active|closed/起止日期/任务总数/完成数/进度百分比/时间流逝百分比/健康度 on_track|at_risk|off_track/剩余天数。返回的 id 用于 start_period/close_period 及任务的 period_ids。",
            obj(
                &[
                    ("project_key", sp("项目标识, 如 PROJ")),
                    ("page", sp("可选, 页码, 从 1 开始")),
                    ("page_size", sp("可选, 每页条数, 默认 30, 最大 100")),
                ],
                &["project_key"],
            ),
        ),
        td(
            "create_period",
            "为项目创建迭代周期 (如 Sprint 1), 初始状态 planned。start_date/end_date 格式 YYYY-MM-DD。需项目 manager 权限。把任务排入周期用 create_task/update_task 的 period_ids。",
            obj(
                &[
                    ("project_key", sp("项目标识, 如 PROJ")),
                    ("name", sp("周期名, 如 Sprint 1")),
                    ("start_date", sp("YYYY-MM-DD")),
                    ("end_date", sp("YYYY-MM-DD")),
                ],
                &["project_key", "name"],
            ),
        ),
        td(
            "start_period",
            "启动周期 (planned→active)。全项目同时仅一个 active 周期: 已有 active 时调用会失败, 需先 close_period 关闭旧周期。period_id 来自 list_periods 或 create_period 返回 (UUID, 不是周期名)。",
            obj(&[("period_id", sp("周期 UUID"))], &["period_id"]),
        ),
        td(
            "close_period",
            "关闭周期 (active→closed)。周期内还有未完成任务时会被拒绝, 先完成或用 defer_period_tasks 整体顺延。period_id 来自 list_periods 或 create_period 返回 (UUID, 不是周期名)。启动新周期用 start_period。",
            obj(&[("period_id", sp("周期 UUID"))], &["period_id"]),
        ),
        td(
            "defer_period_tasks",
            "把周期内所有未完成的任务连同其子任务批量顺延到最早的 planned 周期, 顺延后该周期即可关闭。仅 active 周期可调用, 项目下必须已有 planned 周期 (先 create_period)。需项目 manager 权限。返回被顺延的任务数 deferred。只挪个别任务用 update_task 改 period_ids。",
            obj(&[("period_id", sp("周期 UUID"))], &["period_id"]),
        ),
        // —— 任务-文档关联 ——
        td(
            "list_task_wiki_links",
            "列出任务关联的 Wiki 文档 (wiki_id/标题/关联时版本), 用于追溯任务的需求/设计出处。子任务会自动继承父任务的关联: 返回里 source=direct 是本任务直接关联, source=inherited 是沿父链继承 (source_task_key 标注关联所在任务, 解除需到该任务上操作)。建立关联用 link_task_wiki。",
            obj(&[("task_key", sp("任务标识, 如 PROJ-42"))], &["task_key"]),
        ),
        td(
            "link_task_wiki",
            "把任务关联到 Wiki 文档 (如 PRD/设计稿)。wiki_id 来自 wiki_list 或 wiki_search; 仅限同项目的项目级文档, 跨项目或个人文档会报错。解除关联用 unlink_task_wiki。",
            obj(
                &[("task_key", sp("任务标识, 如 PROJ-42")), ("wiki_id", sp("文档 UUID"))],
                &["task_key", "wiki_id"],
            ),
        ),
        td(
            "unlink_task_wiki",
            "解除任务与某 Wiki 文档的关联。wiki_id 来自 list_task_wiki_links。",
            obj(
                &[("task_key", sp("任务标识, 如 PROJ-42")), ("wiki_id", sp("文档 UUID"))],
                &["task_key", "wiki_id"],
            ),
        ),
        td(
            "report_code_work",
            "完成一轮代码工作后声明它归属哪条任务, 让团队在任务活动流里看到这次改动。在你 push 成功之后调用: task_key 填本轮改的那条任务 (自己找活时从 get_task 读到的 key), commit_hash 填刚推上去的提交 hash (可用 git rev-parse HEAD 取), summary 用一句话说清改了什么。同一 commit_hash 重复声明只会记一条, 重试安全。没 push 或还没确定归属时不要调用 —— 宁可不报也不要报错任务。task_key 不存在或你无权访问会明确报错, 那时别重试, 核对 key 再报。",
            obj(
                &[
                    ("task_key", sp("本轮代码工作归属的任务标识, 如 PROJ-42")),
                    ("commit_hash", sp("已 push 的提交 hash; 省略则记为描述性工作声明、不做幂等")),
                    ("summary", sp("一句话说明这轮改了什么, 给人看的")),
                    ("branch", sp("可选: 分支名")),
                    ("files_changed", np("可选: 改动文件数")),
                ],
                &["task_key", "summary"],
            ),
        ),
    ]
}

fn td(n: &str, d: &str, s: Value) -> Value {
    json!({ "name": n, "description": d, "inputSchema": s })
}
fn obj(props: &[(&str, Value)], req: &[&str]) -> Value {
    let m: serde_json::Map<String, Value> = props
        .iter()
        .map(|(k, v)| ((*k).into(), v.clone()))
        .collect();
    let mut v = json!({ "type": "object", "properties": m });
    if !req.is_empty() {
        v["required"] = Value::Array(req.iter().map(|s| Value::String(s.to_string())).collect());
    }
    v
}
fn sp(d: &str) -> Value {
    json!({ "type": "string", "description": d })
}
fn ip(d: &str) -> Value {
    json!({ "type": "integer", "description": d })
}
fn np(d: &str) -> Value {
    json!({ "type": "number", "description": d })
}
fn ap(d: &str) -> Value {
    json!({ "type": "array", "items": { "type": "string" }, "description": d })
}
fn bp(d: &str) -> Value {
    json!({ "type": "boolean", "description": d })
}
fn enum_schema(v: &[&str]) -> Value {
    json!({ "type": "string", "enum": v.iter().map(|s| Value::String(s.to_string())).collect::<Vec<_>>() })
}

// ---------- Dispatch ----------

macro_rules! sarg {
    ($a:expr, $k:expr) => {
        $a.get($k)
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("missing param: {}", $k))?
            .to_string()
    };
}
macro_rules! oarg {
    ($a:expr, $k:expr) => {
        $a.get($k).and_then(|v| v.as_str()).map(|s| s.to_string())
    };
}

/// 手工录一条工时的请求体。
///
/// ⚠️ 工具入参叫 `date`（模型习惯），后端字段是 `work_date`（`CreateWorkLogRequest`）——
///    映射只在这里做一次。原来把 `date` 原样发过去，后端 422「missing field `work_date`」：
///    2026-10-30 用户报无人值守执行时工时一直没登进去，跟 PJ-41 那次同一个原因。
fn work_log_body(args: &Map<String, Value>) -> Value {
    let mut b = json!({ "hours": args["hours"], "work_date": args["date"] });
    if let Some(v) = oarg!(args, "task_key") {
        b["task_key"] = json!(v);
    }
    if let Some(v) = oarg!(args, "project_key") {
        b["project_key"] = json!(v);
    }
    if let Some(v) = oarg!(args, "description") {
        b["description"] = json!(v);
    }
    b
}

/// 流转任务的请求体。
///
/// `actual_hours` / `work_log_note` / `resolution` 后端早就支持
/// (`TransitionTaskRequest`)，但这里漏传了三个字段：结果每一条进完成列的
/// 工时都按预估落账、每个关闭的 bug 都记成 fixed，质量卡的关闭结论分布恒定失真。
fn transition_body(args: &Map<String, Value>) -> anyhow::Result<Value> {
    let mut b = json!({
        "status_id": sarg!(args, "status_id"),
        "expected_updated_at": sarg!(args, "expected_updated_at"),
    });
    if let Some(v) = args.get("actual_hours").filter(|v| v.is_number()) {
        b["actual_hours"] = v.clone();
    }
    if let Some(v) = oarg!(args, "work_log_note") {
        b["work_log_note"] = json!(v);
    }
    if let Some(v) = oarg!(args, "resolution") {
        b["resolution"] = json!(v);
    }
    Ok(b)
}

/// 建任务/建子任务共用的字段（后端 `CreateTaskRequest` 的字段超集）。
///
/// 原来两条 dispatch 各拼一份，缺的还不一样：`create_subtask` 只传了
/// title/priority/client_request_id，于是「把缺陷挂成子任务并写明复现步骤、指给研发」
/// 在工具上做不到——建完还得 update_task 补四五个字段。`reviewer_id` 两条都没传，
/// 而上层铁律又要求建任务就带评审人。
fn task_create_body(args: &Map<String, Value>) -> anyhow::Result<Value> {
    let mut b = json!({ "title": sarg!(args, "title") });
    for key in [
        "description",
        "priority",
        "task_type",
        "start_at",
        "due_at",
        "assignee_id",
        "reviewer_id",
        "milestone_id",
        "client_request_id",
    ] {
        if let Some(v) = oarg!(args, key) {
            b[key] = json!(v);
        }
    }
    if let Some(v) = args.get("estimated_hours").filter(|v| v.is_number()) {
        b["estimated_hours"] = v.clone();
    }
    Ok(b)
}

/// 给 JSON 值追加 `url` 字段 (前端可访问的资源地址)。
fn with_web_url(mut v: Value, web_base: &str, resource: &str) -> Value {
    v["url"] = Value::String(format!("{web_base}{resource}"));
    v
}

/// L1 变更回执: update_task 响应里后端附带的 change_receipt (Vec<{label, value}>)
/// 提成一段置顶可读文本, Agent 不用再从任务 JSON 里拼明细, 直接原样转告发起人。
fn with_change_receipt(mut v: Value) -> Value {
    let Some(items) = v.get("change_receipt").and_then(|x| x.as_array()).cloned() else {
        return v;
    };
    if let Some(o) = v.as_object_mut() {
        o.remove("change_receipt");
    }
    if items.is_empty() {
        return v;
    }
    let lines: Vec<String> = items
        .iter()
        .filter_map(|it| {
            let label = it.get("label")?.as_str()?;
            let value = it.get("value")?.as_str()?;
            Some(format!("- {label}: {value}"))
        })
        .collect();
    json!({
        "change_receipt": format!("变更已生效, 实际变更明细 (请原样转告发起人):\n{}", lines.join("\n")),
        "task": v,
    })
}

/// L2 高危变更审批: 无人值守 key (开启审批开关) 改高危字段时, update_task 响应带
/// pending_change ({id, status, risk_fields, items: [{label, value}], expires_at}), 变更未落库。
/// 提成一段置顶可读文本, 明确告诉 Agent「未生效、别重试、可轮询」。
fn with_pending_change(mut v: Value) -> Value {
    let Some(pc) = v.get("pending_change").cloned() else {
        return v;
    };
    if pc.is_null() {
        return v;
    }
    if let Some(o) = v.as_object_mut() {
        o.remove("pending_change");
    }
    let change_id = pc
        .get("id")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_owned();
    let expires_at = pc.get("expires_at").and_then(|x| x.as_str()).unwrap_or("");
    let fields = pc
        .get("risk_fields")
        .and_then(|x| x.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|f| f.as_str())
                .collect::<Vec<_>>()
                .join("、")
        })
        .unwrap_or_default();
    let lines: Vec<String> = pc
        .get("items")
        .and_then(|x| x.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|it| {
                    let label = it.get("label")?.as_str()?;
                    let value = it.get("value")?.as_str()?;
                    Some(format!("- {label}: {value}"))
                })
                .collect()
        })
        .unwrap_or_default();
    json!({
        "pending_approval": format!(
            "本次变更涉及高危字段 ({fields}), 未生效。已创建审批单 {change_id} 并通知审批人 (API Key 属主与项目管理员), 审批通过后变更才会落库, 截止时间 {expires_at}。请勿以相同参数重试; 用 get_pending_change 查询审批结果, 并把「待审批」状态原样转告发起人。注意: 若同一任务上之后又发起改同一字段的申请, 本单会被新单取代 (status=superseded), 以新单为准, 不要重复发起。待审批明细:\n{}",
            lines.join("\n")
        ),
        "pending_change_id": change_id,
        "task": v,
    })
}

pub async fn call_tool(
    app: &crate::McpApp,
    name: &str,
    args: Map<String, Value>,
) -> Result<String> {
    let c = &app.client;
    let v: Value = match name {
        "report_code_work" => {
            let mut b = json!({
                "task_key": sarg!(args, "task_key"),
                "summary": sarg!(args, "summary"),
            });
            if let Some(h) = oarg!(args, "commit_hash") {
                b["commit_hash"] = json!(h);
            }
            if let Some(br) = oarg!(args, "branch") {
                b["branch"] = json!(br);
            }
            if let Some(n) = args.get("files_changed").filter(|v| v.is_number()) {
                b["files_changed"] = n.clone();
            }
            c.post("/agent/code-work", b).await?
        }
        "list_projects" => {
            // 分页由接口承担(默认 30/页, has_more 提示还有更多); 只挑关键字段防上下文膨胀。
            let v = c
                .get(&append_page_qs("/projects".to_owned(), &args))
                .await?;
            pick_fields_items(v, &["project_key", "name", "id", "description"])
        }
        "get_project" => {
            // 聚合详情+状态列+成员: 描述承诺的 statuses[].id (transition_task 必填)
            // 与成员 UUID 不都在 /projects/{key} 响应里, 需另取两个端点合并
            let key = sarg!(args, "project_key");
            let mut proj = c.get(&format!("/projects/{key}")).await?;
            proj["statuses"] = c.get(&format!("/projects/{key}/statuses")).await?;
            let members = c.get(&format!("/projects/{key}/members")).await?;
            proj["members"] = members.get("items").cloned().unwrap_or(members);
            proj
        }
        "create_project" => {
            let mut b =
                json!({ "name": sarg!(args, "name"), "project_key": sarg!(args, "project_key") });
            if let Some(d) = oarg!(args, "primary_department_id") {
                b["primary_department_id"] = json!(d);
            }
            if let Some(d) = oarg!(args, "description") {
                b["description"] = json!(d);
            }
            let v = c.post("/projects", b).await?;
            let pk = v
                .clone()
                .get("project_key")
                .and_then(|s| s.as_str())
                .unwrap_or("")
                .to_owned();
            with_web_url(v, c.web_base(), &format!("/projects/{pk}"))
        }
        "add_project_member" => {
            let b = json!({ "user_id": sarg!(args, "user_id"), "role": sarg!(args, "role") });
            c.post(
                &format!("/projects/{}/members", sarg!(args, "project_key")),
                b,
            )
            .await?
        }
        "update_project" => {
            let mut b = json!({ "expected_updated_at": sarg!(args, "expected_updated_at") });
            if let Some(v) = oarg!(args, "name") {
                b["name"] = json!(v);
            }
            if let Some(v) = oarg!(args, "description") {
                b["description"] = json!(v);
            }
            // 主责部门要能「传 null 清除」，所以不能用 oarg!（它遇 null 返回 None）—— 原样透传。
            if let Some(v) = args.get("primary_department_id") {
                b["primary_department_id"] = v.clone();
            }
            c.patch(&format!("/projects/{}", sarg!(args, "project_key")), b)
                .await?
        }

        // —— 看板列 (状态) 管理 ——
        "create_status" => {
            let b = json!({ "name": sarg!(args, "name"), "category": sarg!(args, "category") });
            c.post(
                &format!("/projects/{}/statuses", sarg!(args, "project_key")),
                b,
            )
            .await?
        }
        "update_status" => {
            let mut b = json!({});
            if let Some(v) = oarg!(args, "name") {
                b["name"] = json!(v);
            }
            if let Some(v) = oarg!(args, "category") {
                b["category"] = json!(v);
            }
            b["expected_updated_at"] = json!(sarg!(args, "expected_updated_at"));
            c.patch(
                &format!(
                    "/projects/{}/statuses/{}",
                    sarg!(args, "project_key"),
                    sarg!(args, "status_id")
                ),
                b,
            )
            .await?
        }
        "delete_status" => {
            c.post(
                &format!(
                    "/projects/{}/statuses/{}/delete",
                    sarg!(args, "project_key"),
                    sarg!(args, "status_id")
                ),
                json!({}),
            )
            .await?
        }
        "reorder_statuses" => {
            let ids = args
                .get("status_ids")
                .and_then(|v| v.as_array())
                .cloned()
                .ok_or_else(|| anyhow!("missing param: status_ids"))?;
            c.patch(
                &format!("/projects/{}/statuses/order", sarg!(args, "project_key")),
                json!({ "status_ids": ids }),
            )
            .await?
        }
        "create_task" => {
            let mut b = task_create_body(&args)?;
            if let Some(v) = args.get("period_ids").filter(|v| v.is_array()) {
                b["period_ids"] = v.clone();
            }
            let v = c
                .post(
                    &format!("/projects/{}/tasks", sarg!(args, "project_key")),
                    b,
                )
                .await?;
            let tk = v
                .clone()
                .get("task_key")
                .and_then(|s| s.as_str())
                .unwrap_or("")
                .to_owned();
            with_web_url(v, c.web_base(), &format!("/tasks/{tk}"))
        }
        "create_subtask" => {
            // 子任务不传 period_ids：周期跟随父任务，后端传了会 400。
            let b = task_create_body(&args)?;
            let v = c
                .post(&format!("/tasks/{}/subtasks", sarg!(args, "task_key")), b)
                .await?;
            let tk = v
                .clone()
                .get("task_key")
                .and_then(|s| s.as_str())
                .unwrap_or("")
                .to_owned();
            with_web_url(v, c.web_base(), &format!("/tasks/{tk}"))
        }
        "delete_task" => {
            let mut b = json!({});
            if let Some(v) = oarg!(args, "reason") {
                b["reason"] = json!(v);
            }
            c.post(&format!("/tasks/{}/delete", sarg!(args, "task_key")), b)
                .await?
        }
        "list_task_chain_templates" => c.get("/task-chains/templates").await?,
        "create_task_chain" => {
            let mut b = json!({ "template": sarg!(args, "template"), "title_prefix": sarg!(args, "title_prefix") });
            if let Some(v) = oarg!(args, "milestone_id") {
                b["milestone_id"] = json!(v);
            }
            if let Some(v) = oarg!(args, "assignee_id") {
                b["assignee_id"] = json!(v);
            }
            if let Some(v) = oarg!(args, "reviewer_id") {
                b["reviewer_id"] = json!(v);
            }
            if let Some(v) = oarg!(args, "client_request_id") {
                b["client_request_id"] = json!(v);
            }
            if let Some(v) = args.get("period_ids").filter(|v| v.is_array()) {
                b["period_ids"] = v.clone();
            }
            let v = c
                .post(
                    &format!(
                        "/projects/{}/task-chains/instantiate",
                        sarg!(args, "project_key")
                    ),
                    b,
                )
                .await?;
            let tk = v
                .clone()
                .get("tasks")
                .and_then(|t| t.as_array())
                .and_then(|a| a.first())
                .and_then(|t| t.get("task_key"))
                .and_then(|s| s.as_str())
                .unwrap_or("")
                .to_owned();
            with_web_url(v, c.web_base(), &format!("/tasks/{tk}"))
        }
        "propose_decomposition" => {
            // 只做校验，不建任务。拆解图的确认由助手界面调 confirm 端点完成。
            let project_key = sarg!(args, "project_key");
            let plan = json!({
                "requirement": sarg!(args, "requirement"),
                "nodes": args.get("nodes").cloned().unwrap_or_else(|| json!([]))
            });
            let validated = c
                .post(
                    &format!("/projects/{project_key}/decompositions/validate"),
                    plan.clone(),
                )
                .await?;
            let mut out = json!({
                "project_key": project_key,
                "plan": plan,
                "validated": validated
            });
            out["url"] = Value::String(format!(
                "{}/projects/{project_key}/tasks",
                c.web_base()
            ));
            out
        }
        "get_task" => {
            c.get(&format!("/tasks/{}", sarg!(args, "task_key")))
                .await?
        }
        "update_task" => {
            let mut b = json!({});
            for k in [
                "title",
                "assignee_id",
                "reviewer_id",
                "description",
                "start_at",
                "due_at",
                "priority",
                "milestone_id",
            ] {
                if let Some(v) = oarg!(args, k) {
                    b[k] = json!(v);
                }
            }
            if let Some(v) = args.get("estimated_hours").filter(|v| v.is_number()) {
                b["estimated_hours"] = v.clone();
            }
            if let Some(v) = args.get("period_ids").filter(|v| v.is_array()) {
                b["period_ids"] = v.clone();
            }
            if let Some(r) = oarg!(args, "resolution") {
                b["resolution"] = json!(r);
            }
            b["expected_updated_at"] = json!(sarg!(args, "expected_updated_at"));
            let v = c
                .patch(&format!("/tasks/{}", sarg!(args, "task_key")), b)
                .await?;
            // L2 审批挂起优先于 L1 变更回执 (挂起时变更未生效, 没有 receipt)
            let v = with_pending_change(v);
            with_change_receipt(v)
        }
        "get_pending_change" => {
            let mut v = c
                .get(&format!("/pending-changes/{}", sarg!(args, "change_id")))
                .await?;
            let status = v
                .get("status")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_owned();
            v["hint"] = json!(match status.as_str() {
                "pending" => "仍待审批, 用 approve_pending_change / reject_pending_change 处理",
                "approved" => "已批准, 变更已落库生效, 可用 get_task 核对",
                "rejected" => "已被拒绝, 变更未生效",
                "expired" => "已过期, 变更未生效; 如仍需变更, 重新 get_task 读 updated_at 后再发起",
                "superseded" =>
                    "已被同一任务上字段重叠的新审批单取代, 本单未生效; 以新单状态为准, 不要重复发起",
                "cancelled" => "所属项目或任务已被删除, 本单已作废, 变更未生效; 不要重复发起",
                _ => "未知状态",
            });
            v
        }
        "approve_pending_change" => {
            let change_id = sarg!(args, "change_id");
            let note = args.get("note").and_then(|v| v.as_str());
            let body = if let Some(n) = note {
                json!({ "note": n })
            } else {
                json!({})
            };
            let mut v = c
                .post(&format!("/pending-changes/{}/approve", change_id), body)
                .await?;
            v["hint"] = json!("已批准, 变更已落库生效, 可用 get_task 核对");
            v
        }
        "reject_pending_change" => {
            let change_id = sarg!(args, "change_id");
            let note = args.get("note").and_then(|v| v.as_str());
            let body = if let Some(n) = note {
                json!({ "note": n })
            } else {
                json!({})
            };
            let mut v = c
                .post(&format!("/pending-changes/{}/reject", change_id), body)
                .await?;
            v["hint"] = json!("已拒绝, 变更未生效, 任务保持原状");
            v
        }
        "transition_task" => {
            let b = transition_body(&args)?;
            c.post(&format!("/tasks/{}/transition", sarg!(args, "task_key")), b)
                .await?
        }
        // —— 交接单 ——
        "list_handovers" => {
            c.get(&format!("/tasks/{}/handovers", sarg!(args, "task_key")))
                .await?
        }
        "create_handover" => {
            let mut v = c
                .post(
                    &format!("/tasks/{}/handovers", sarg!(args, "task_key")),
                    json!({}),
                )
                .await?;
            if let Some(wiki_id) = v.get("wiki_id").and_then(|x| x.as_str()).map(str::to_owned) {
                v["hint"] = json!(format!(
                    "用 wiki_read_content / wiki_write_content 读写这篇单据 (wiki_id={wiki_id}): 交付方在「## 交付内容」小节写本次交付内容 (进「评审中」前必填), 评审方在「## 评审结果」小节写结论 (出「评审中」前必填)。"
                ));
            }
            v
        }
        "delete_handover" => {
            c.post(
                &format!(
                    "/tasks/{}/handovers/{}/delete",
                    sarg!(args, "task_key"),
                    sarg!(args, "handover_id")
                ),
                json!({}),
            )
            .await?
        }
        // —— 任务附件 (字节本地落盘/读盘, 不进上下文) ——
        "list_task_attachments" => {
            let v = c
                .get(&format!("/tasks/{}/attachments", sarg!(args, "task_key")))
                .await?;
            pick_fields_items(
                v,
                &[
                    "id",
                    "file_name",
                    "mime_type",
                    "byte_size",
                    "uploader_name",
                    "created_at",
                ],
            )
        }
        "download_task_attachment" => {
            // 与 export_tasks 同一套「执行即下载」约定: 字节直接落盘, 只回保存路径。
            let key = sarg!(args, "task_key");
            let att_id = sarg!(args, "attachment_id");
            let list = c.get(&format!("/tasks/{key}/attachments")).await?;
            let att = list
                .as_array()
                .and_then(|items| {
                    items
                        .iter()
                        .find(|x| x.get("id").and_then(|v| v.as_str()) == Some(att_id.as_str()))
                        .cloned()
                })
                .ok_or_else(|| {
                    anyhow!("任务 {key} 上找不到附件 {att_id} (先用 list_task_attachments 确认 id)")
                })?;
            let file_name = att
                .get("file_name")
                .and_then(|v| v.as_str())
                .unwrap_or("attachment.bin")
                .to_owned();
            let url = att
                .get("url")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("附件 {att_id} 响应缺少下载 url"))?
                .to_owned();
            let bytes = c.get_bytes(&url).await?;
            let file_path = resolve_save_dir(oarg!(args, "path"))?.join(&file_name);
            std::fs::write(&file_path, &bytes)?;
            json!({
                "saved_to": file_path.to_string_lossy().into_owned(),
                "file_name": file_name,
                "bytes": bytes.len(),
                "note": "附件已直接写入本地磁盘, 未进入模型上下文; 需要看内容时用你自己的文件工具读 saved_to。"
            })
        }
        "upload_task_attachment" => {
            let key = sarg!(args, "task_key");
            let paths: Vec<String> = args
                .get("file_paths")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(str::to_owned))
                        .collect()
                })
                .ok_or_else(|| anyhow!("missing param: file_paths"))?;
            if paths.is_empty() {
                bail!("file_paths 不能为空数组");
            }
            // 单文件失败不拖垮整批: 逐项记录 ok/error, 失败项可单独重试 (续传不丢已传分片)。
            let mut results = Vec::new();
            for p in &paths {
                match upload_one_attachment(c, &key, p).await {
                    Ok(att) => results.push(json!({ "path": p, "ok": true, "attachment": att })),
                    Err(e) => {
                        results.push(json!({ "path": p, "ok": false, "error": e.to_string() }))
                    }
                }
            }
            let uploaded = results
                .iter()
                .filter(|r| r.get("ok").and_then(|v| v.as_bool()) == Some(true))
                .count();
            json!({ "uploaded": uploaded, "failed": results.len() - uploaded, "results": results })
        }
        "search_tasks" => {
            let mut path = "/tasks?".to_owned();
            let mut sep = "";
            if let Some(k) = oarg!(args, "keyword") {
                path.push_str(&format!("{sep}keyword={}", urlenc(&k)));
                sep = "&";
            }
            let scope = oarg!(args, "scope").unwrap_or_else(|| "assignee".into());
            path.push_str(&format!("{sep}scope={scope}"));
            sep = "&";
            if let Some(p) = oarg!(args, "priority") {
                path.push_str(&format!("{sep}priority={p}"));
                sep = "&";
            }
            if let Some(k) = oarg!(args, "project_key") {
                path.push_str(&format!("{sep}project_key={}", urlenc(&k)));
                sep = "&";
            }
            for flag in ["overdue", "due_soon", "blocked"] {
                if let Some(v) = args.get(flag).and_then(|v| v.as_bool()) {
                    path.push_str(&format!("{sep}{flag}={v}"));
                    sep = "&";
                }
            }
            c.get(&path).await?
        }
        "list_comments" => {
            // 接口已分页(最新在前, has_more 提示还有更早), 直接透传。
            let path = append_page_qs(
                format!("/tasks/{}/comments", sarg!(args, "task_key")),
                &args,
            );
            c.get(&path).await?
        }
        "comment_task" => {
            let b = json!({ "body": sarg!(args, "body") });
            c.post(&format!("/tasks/{}/comments", sarg!(args, "task_key")), b)
                .await?
        }

        // —— 任务依赖 ——
        "list_task_dependencies" => {
            c.get(&format!("/tasks/{}/dependencies", sarg!(args, "task_key")))
                .await?
        }
        "add_task_dependency" => {
            let b = json!({ "depends_on_task_key": sarg!(args, "depends_on_task_key") });
            c.post(
                &format!("/tasks/{}/dependencies", sarg!(args, "task_key")),
                b,
            )
            .await?
        }
        "remove_task_dependency" => {
            c.post(
                &format!(
                    "/tasks/{}/dependencies/{}/delete",
                    sarg!(args, "task_key"),
                    sarg!(args, "dependency_id")
                ),
                json!({}),
            )
            .await?
        }

        // —— 通知 ——
        "list_notifications" => {
            let unread = oarg!(args, "unread_only").unwrap_or_else(|| "true".into());
            // 接口已分页(默认 30/页), 直接透传。
            let path = append_page_qs(format!("/notifications?unread_only={unread}"), &args);
            c.get(&path).await?
        }
        "mark_notification_read" => {
            c.post(
                &format!("/notifications/{}/read", sarg!(args, "notification_id")),
                json!({}),
            )
            .await?
        }
        "mark_all_notifications_read" => c.post("/notifications/read-all", json!({})).await?,

        // —— 统计与工时 ——
        "get_project_summary" => {
            c.get(&format!(
                "/stats/project/{}/summary",
                sarg!(args, "project_key")
            ))
            .await?
        }
        "get_project_efficiency" => {
            c.get(&format!(
                "/stats/project/{}/efficiency",
                sarg!(args, "project_key")
            ))
            .await?
        }
        "list_work_logs" => {
            let mut path = "/work-logs?".to_owned();
            let mut sep = "";
            if let Some(v) = oarg!(args, "project_key") {
                path.push_str(&format!("{sep}project_key={}", urlenc(&v)));
                sep = "&";
            }
            if let Some(v) = oarg!(args, "task_key") {
                path.push_str(&format!("{sep}task_key={}", urlenc(&v)));
                sep = "&";
            }
            if let Some(v) = oarg!(args, "project_id") {
                path.push_str(&format!("{sep}project_id={}", urlenc(&v)));
                sep = "&";
            }
            if let Some(v) = oarg!(args, "user_id") {
                path.push_str(&format!("{sep}user_id={}", urlenc(&v)));
                sep = "&";
            }
            if let Some(v) = oarg!(args, "date_from") {
                path.push_str(&format!("{sep}date_from={}", urlenc(&v)));
                sep = "&";
            }
            if let Some(v) = oarg!(args, "date_to") {
                path.push_str(&format!("{sep}date_to={}", urlenc(&v)));
            }
            if path == "/work-logs?" {
                path.truncate(path.len() - 1);
            }
            // 分页由接口承担(默认 30/页, has_more 提示还有更多, total_hours 是全量合计);
            // 使用时间长后记录会很多, 查历史务必先带日期/任务/项目筛选。
            c.get(&append_page_qs(path, &args)).await?
        }
        "set_work_log" => c.post("/work-logs", work_log_body(&args)).await?,

        // —— 项目模板 ——
        "list_project_templates" => c.get("/project-templates").await?,
        "create_project_from_template" => {
            let mut b =
                json!({ "name": sarg!(args, "name"), "project_key": sarg!(args, "project_key") });
            if let Some(v) = oarg!(args, "description") {
                b["description"] = json!(v);
            }
            c.post(
                &format!("/project-templates/{}/apply", sarg!(args, "template_id")),
                b,
            )
            .await?
        }

        // —— 自定义字段 ——
        "list_custom_fields" => {
            c.get(&format!(
                "/projects/{}/custom-fields",
                sarg!(args, "project_key")
            ))
            .await?
        }
        "set_task_custom_fields" => {
            let values: Value = serde_json::from_str(&sarg!(args, "values_json"))
                .map_err(|e| anyhow!("values_json 不是合法 JSON: {e}"))?;
            let b = json!({ "values": values });
            c.post(
                &format!("/tasks/{}/custom-fields", sarg!(args, "task_key")),
                b,
            )
            .await?
        }

        "create_custom_field" => {
            let mut b = json!({
                "field_key": sarg!(args, "field_key"),
                "field_name": sarg!(args, "field_name"),
                "field_type": sarg!(args, "field_type"),
            });
            if let Some(v) = args.get("options").filter(|v| !v.is_null()) {
                b["options"] = v.clone();
            }
            if let Some(v) = args.get("is_required").filter(|v| !v.is_null()) {
                b["is_required"] = v.clone();
            }
            if let Some(v) = args.get("sort_order").filter(|v| !v.is_null()) {
                b["sort_order"] = v.clone();
            }
            c.post(
                &format!("/projects/{}/custom-fields", sarg!(args, "project_key")),
                b,
            )
            .await?
        }

        // —— 状态流转规则 ——
        "list_transition_rules" => {
            let pid = resolve_project_id(c, &sarg!(args, "project_key")).await?;
            c.get(&format!("/projects/{pid}/transition-rules")).await?
        }
        "create_transition_rule" => {
            let pid = resolve_project_id(c, &sarg!(args, "project_key")).await?;
            let mut b = json!({
                "action": sarg!(args, "action"),
                "priority": args.get("priority").cloned().ok_or_else(|| anyhow!("missing param: priority"))?,
            });
            for k in [
                "from_category",
                "to_category",
                "project_role",
                "task_relation",
            ] {
                if let Some(v) = oarg!(args, k) {
                    b[k] = json!(v);
                }
            }
            c.post(&format!("/projects/{pid}/transition-rules"), b)
                .await?
        }
        "update_transition_rule" => {
            let pid = resolve_project_id(c, &sarg!(args, "project_key")).await?;
            let rule_id = sarg!(args, "rule_id");
            // 后端 PUT 是整条替换 (未传的条件会被清成 null), 所以先取原规则再合并
            let rules = c.get(&format!("/projects/{pid}/transition-rules")).await?;
            let cur = rules
                .as_array()
                .and_then(|a| {
                    a.iter()
                        .find(|r| r.get("id").and_then(|v| v.as_str()) == Some(rule_id.as_str()))
                })
                .ok_or_else(|| {
                    anyhow!("项目里找不到 rule_id={rule_id} 的规则, 先 list_transition_rules")
                })?
                .clone();
            let action = oarg!(args, "action")
                .or_else(|| {
                    cur.get("action")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                })
                .unwrap_or_else(|| "allow".to_string());
            let priority = args
                .get("priority")
                .cloned()
                .or_else(|| cur.get("priority").cloned())
                .unwrap_or_else(|| json!(0));
            let mut b = json!({ "action": action, "priority": priority });
            for k in [
                "from_category",
                "to_category",
                "project_role",
                "task_relation",
            ] {
                if let Some(v) = oarg!(args, k) {
                    b[k] = json!(v);
                } else if let Some(v) = cur.get(k).filter(|v| !v.is_null()) {
                    b[k] = v.clone();
                }
            }
            c.put(&format!("/transition-rules/{rule_id}"), b).await?
        }
        "delete_transition_rule" => {
            c.delete(&format!("/transition-rules/{}", sarg!(args, "rule_id")))
                .await?
        }

        // —— CSV 导入导出 ——
        "export_tasks" => {
            // 「执行即下载」: projecty-mcp 是装在本机的本地进程 ⇒ 直接调后端拿全量 CSV,
            // **写入本地磁盘** (默认 ~/Downloads, 可传 path 指定目录), 返回保存路径与行数。
            // CSV 内容不进模型上下文 —— 既不占上下文, 也真正落盘, 用户拿得到文件。
            let key = sarg!(args, "project_key");
            let csv = c
                .get_text(&format!("/projects/{}/tasks/export", key))
                .await?;
            let file_path = resolve_save_dir(oarg!(args, "path"))?
                .join(format!("{}-tasks.csv", key.to_lowercase()));
            let bytes = csv.len();
            std::fs::write(&file_path, &csv)?;
            let rows = csv.lines().count().saturating_sub(1); // 去掉表头行
            json!({
                "saved_to": file_path.to_string_lossy().into_owned(),
                "rows": rows,
                "bytes": bytes,
                "note": "任务 CSV 已直接写入本地磁盘, 未进入模型上下文。"
            })
        }
        "list_users" => {
            // 分页由接口承担(默认 30/页); 只挑关键字段防上下文膨胀。
            let v = c.get(&append_page_qs("/users".to_owned(), &args)).await?;
            pick_fields_items(
                v,
                &["account", "id", "display_name", "system_role", "is_active"],
            )
        }
        "me" => {
            let mut me = c.get("/me").await?;
            // 部门不在 `MeResponse` 里 —— 前端「我的信息」也是另调 /departments/mine 才拿到。
            // 并进来后 agent 一次调用就知道自己能往哪个部门写（后端只许挂到自己所属部门）。
            // 部门接口失败不阻塞 me：它以前只依赖 /me，别让新加的字段把老用法弄挂。
            let departments = c
                .get("/departments/mine")
                .await
                .ok()
                .and_then(|v| v.get("items").cloned())
                .unwrap_or_else(|| json!([]));
            me["departments"] = pick_fields(departments, &["id", "name", "code", "path_names"]);
            me
        }
        "search_people" => {
            let mut path = append_page_qs("/users/search".to_owned(), &args);
            if let Some(keyword) = oarg!(args, "keyword") {
                let sep = if path.contains('?') { '&' } else { '?' };
                path.push_str(&format!("{sep}keyword={}", urlenc(&keyword)));
            }
            c.get(&path).await?
        }

        // —— 邮件通知偏好 ——
        "list_my_notification_settings" => c.get("/me/notification-settings").await?,
        "update_my_notification_settings" => {
            let enabled = args
                .get("email_notify_enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            c.patch(
                "/me/notification-settings",
                json!({ "email_notify_enabled": enabled }),
            )
            .await?
        }

        // —— 组织架构 ——
        "list_departments" => c.get("/departments").await?,
        "create_department" => {
            let mut b = json!({ "name": sarg!(args, "name"), "code": sarg!(args, "code") });
            if let Some(v) = oarg!(args, "parent_id") {
                b["parent_id"] = json!(v);
            }
            if let Some(v) = args.get("sort_order").filter(|v| v.is_number()) {
                b["sort_order"] = v.clone();
            }
            c.post("/departments", b).await?
        }
        "update_department" => {
            let mut b = json!({});
            if let Some(v) = oarg!(args, "name") {
                b["name"] = json!(v);
            }
            if let Some(v) = oarg!(args, "code") {
                b["code"] = json!(v);
            }
            if let Some(v) = args.get("sort_order").filter(|v| v.is_number()) {
                b["sort_order"] = v.clone();
            }
            c.patch(&format!("/departments/{}", sarg!(args, "department_id")), b)
                .await?
        }
        "delete_department" => {
            let mut b = json!({});
            if let Some(v) = oarg!(args, "reason") {
                b["reason"] = json!(v);
            }
            c.post(
                &format!("/departments/{}/delete", sarg!(args, "department_id")),
                b,
            )
            .await?
        }

        // —— 邀请链接 ——
        "create_invite_link" => {
            let mut b = json!({ "department_id": sarg!(args, "department_id") });
            if let Some(v) = oarg!(args, "label") {
                b["label"] = json!(v);
            }
            c.post("/invites", b).await?
        }
        "list_invite_links" => c.get("/invites").await?,
        "revoke_invite_link" => {
            c.post(
                &format!("/invites/{}/revoke", sarg!(args, "invite_id")),
                json!({}),
            )
            .await?
        }

        // —— Wiki 文档 ——
        "wiki_list" => {
            let path = match wiki_scope_from_args(&args)? {
                WikiScope::Personal => "/wikis?scope=global".to_owned(),
                WikiScope::Department(did) => format!("/wikis?scope=department&scope_id={did}"),
                WikiScope::Project(pk) => {
                    let pid = resolve_project_id(c, &pk).await?;
                    format!("/wikis?scope=project&scope_id={pid}")
                }
            };
            // 文档目录树要**全量**节点(前端拼树依赖), 且单条只是元信息, 保持全量返回。
            c.get(&path).await?
        }
        "wiki_get" => strip_crdt(c.get(&format!("/wikis/{}", sarg!(args, "wiki_id"))).await?),
        "wiki_create" => {
            let (scope, scope_id) = match wiki_scope_from_args(&args)? {
                WikiScope::Personal => ("global".to_owned(), None),
                WikiScope::Department(did) => ("department".to_owned(), Some(did)),
                WikiScope::Project(pk) => {
                    ("project".to_owned(), Some(resolve_project_id(c, &pk).await?))
                }
            };
            let mut b = json!({ "scope": scope, "kind": "markdown", "title": sarg!(args, "title") });
            if let Some(id) = scope_id {
                b["scope_id"] = json!(id);
            }
            if let Some(s) = oarg!(args, "source") {
                b["source"] = json!(s);
            }
            let v = strip_crdt(c.post("/wikis", b).await?);
            // 不附 url：模型看到可点地址会自行在回复末尾写「查看已修改的文档」外链，
            // 而助手端已经统一把文档自动开在右栏知识库；前端靠结果里的 id/wiki_id 识别即可。
            v
        }
        "wiki_read_content" => {
            c.get(&format!("/wikis/{}/content", sarg!(args, "wiki_id")))
                .await?
        }
        "wiki_write_content" => {
            let bv = args
                .get("base_version")
                .and_then(|v| v.as_i64())
                .ok_or_else(|| anyhow!("missing param: base_version"))?;
            let b = json!({ "source": sarg!(args, "content"), "base_version": bv });
            let wid = sarg!(args, "wiki_id");
            let v = strip_crdt(c.patch(&format!("/wikis/{wid}/content"), b).await?);
            // 不附 url：模型看到可点地址会自行在回复末尾写「查看已修改的文档」外链，
            // 而助手端已经统一把文档自动开在右栏知识库；前端靠结果里的 id/wiki_id 识别即可。
            v
        }
        "wiki_update_title" => {
            let b = json!({ "title": sarg!(args, "title") });
            c.patch(&format!("/wikis/{}", sarg!(args, "wiki_id")), b)
                .await?
        }
        // 批注: from_pos/to_pos 是编辑器内部位置, 对 agent 无意义, 挑掉。
        "wiki_list_annotations" => pick_fields(
            c.get(&format!("/wikis/{}/annotations", sarg!(args, "wiki_id")))
                .await?,
            &[
                "id",
                "anchor_text",
                "body",
                "author_id",
                "author_name",
                "created_at",
                "resolved_at",
            ],
        ),
        "wiki_resolve_annotation" => {
            let b = json!({ "resolved": true });
            c.post(
                &format!("/annotations/{}/resolve", sarg!(args, "annotation_id")),
                b,
            )
            .await?
        }
        "wiki_edit_content" => {
            let wid = sarg!(args, "wiki_id");
            let v = crate::collab::edit_wiki_content(
                c.base_url(),
                c.api_key(),
                &wid,
                &sarg!(args, "old_string"),
                &sarg!(args, "new_string"),
            )
            .await?;
            // 不附 url：模型看到可点地址会自行在回复末尾写「查看已修改的文档」外链，
            // 而助手端已经统一把文档自动开在右栏知识库；前端靠结果里的 id/wiki_id 识别即可。
            v
        }
        // 文档模板: 全局共享 (无 project 边界), 后端 /doc-templates 已带正文 source, 直接透传
        "list_doc_templates" => c.get("/doc-templates").await?,

        // —— Wiki 搜索与版本历史 ——
        "wiki_search" => {
            let mut path = format!("/wikis/search?keyword={}", urlenc(&sarg!(args, "keyword")));
            if let Some(pk) = oarg!(args, "project_key") {
                let pid = resolve_project_id(c, &pk).await?;
                path.push_str(&format!("&scope_id={pid}"));
            }
            c.get(&path).await?
        }
        "search_all" => {
            let kw = urlenc(&sarg!(args, "keyword"));
            let global = c.get(&format!("/search?q={kw}")).await?;
            let mut wpath = format!("/wikis/search?keyword={kw}");
            if let Some(pk) = oarg!(args, "project_key") {
                let pid = resolve_project_id(c, &pk).await?;
                wpath.push_str(&format!("&scope_id={pid}"));
            }
            let wikis = c.get(&wpath).await?;
            json!({
                "projects": pick_fields(global.get("projects").cloned().unwrap_or(Value::Null),
                    &["project_key", "name", "description", "snippet"]),
                "tasks": pick_fields(global.get("tasks").cloned().unwrap_or(Value::Null),
                    &["task_key", "title", "priority", "task_type", "status_id", "assignee_id", "due_at", "project_id", "snippet"]),
                "users": global.get("users").cloned().unwrap_or(Value::Null),
                "departments": global.get("departments").cloned().unwrap_or(Value::Null),
                "wikis": wikis,
            })
        }
        "wiki_list_versions" => {
            // 接口已分页(最新在前, has_more 提示还有更早), 直接透传。
            let path = append_page_qs(format!("/wikis/{}/versions", sarg!(args, "wiki_id")), &args);
            c.get(&path).await?
        }
        "wiki_get_version" => {
            c.get(&format!(
                "/wikis/{}/versions/{}/content",
                sarg!(args, "wiki_id"),
                sarg!(args, "version_id")
            ))
            .await?
        }
        "wiki_create_bookmark" => {
            let b = json!({ "commit_message": oarg!(args, "commit_message") });
            c.post(&format!("/wikis/{}/versions", sarg!(args, "wiki_id")), b)
                .await?
        }
        "wiki_restore_version" => {
            let v = c
                .post(
                    &format!(
                        "/wikis/{}/versions/{}/restore",
                        sarg!(args, "wiki_id"),
                        sarg!(args, "version_id")
                    ),
                    json!({}),
                )
                .await?;
            // 响应含 crdt_state/AST 大字段, 只挑关键信息给 agent
            json!({ "restored": true, "wiki_id": v.get("wiki_id").cloned().unwrap_or(Value::Null), "new_version": v.get("new_version").cloned().unwrap_or(Value::Null) })
        }
        // —— 里程碑 ——
        "list_milestones" => {
            // 接口已分页(默认 30/页), 直接透传。
            let path = append_page_qs(
                format!("/projects/{}/milestones", sarg!(args, "project_key")),
                &args,
            );
            c.get(&path).await?
        }
        "create_milestone" => {
            let mut b = json!({ "name": sarg!(args, "name") });
            if let Some(v) = oarg!(args, "due_date") {
                b["due_date"] = json!(v);
            }
            if let Some(v) = oarg!(args, "owner_user_id") {
                b["owner_user_id"] = json!(v);
            }
            c.post(
                &format!("/projects/{}/milestones", sarg!(args, "project_key")),
                b,
            )
            .await?
        }
        "update_milestone" => {
            let mut b = json!({});
            if let Some(v) = oarg!(args, "name") {
                b["name"] = json!(v);
            }
            if let Some(v) = oarg!(args, "due_date") {
                b["due_date"] = json!(v);
            }
            if let Some(v) = args.get("is_reached").and_then(|v| v.as_bool()) {
                b["is_reached"] = json!(v);
            }
            // owner_user_id: 传字符串=设负责人; 传 null=清除; 都不传=不变
            if let Some(v) = args.get("owner_user_id") {
                if v.is_null() {
                    b["owner_user_id"] = Value::Null;
                } else if let Some(s) = v.as_str() {
                    b["owner_user_id"] = json!(s);
                }
            }
            b["expected_updated_at"] = json!(sarg!(args, "expected_updated_at"));
            c.patch(&format!("/milestones/{}", sarg!(args, "milestone_id")), b)
                .await?
        }

        // —— 迭代周期 ——
        "list_periods" => {
            // 接口已分页(默认 30/页), 直接透传。
            let path = append_page_qs(
                format!("/projects/{}/periods", sarg!(args, "project_key")),
                &args,
            );
            c.get(&path).await?
        }
        "create_period" => {
            let mut b = json!({ "name": sarg!(args, "name") });
            if let Some(v) = oarg!(args, "start_date") {
                b["start_date"] = json!(v);
            }
            if let Some(v) = oarg!(args, "end_date") {
                b["end_date"] = json!(v);
            }
            c.post(
                &format!("/projects/{}/periods", sarg!(args, "project_key")),
                b,
            )
            .await?
        }
        "start_period" => {
            c.post(
                &format!("/periods/{}/start", sarg!(args, "period_id")),
                json!({}),
            )
            .await?
        }
        "close_period" => {
            c.post(
                &format!("/periods/{}/close", sarg!(args, "period_id")),
                json!({}),
            )
            .await?
        }
        "defer_period_tasks" => {
            c.post(
                &format!("/periods/{}/defer-tasks", sarg!(args, "period_id")),
                json!({}),
            )
            .await?
        }

        // —— 任务-文档关联 ——
        "list_task_wiki_links" => {
            c.get(&format!("/tasks/{}/wiki-links", sarg!(args, "task_key")))
                .await?
        }
        "link_task_wiki" => {
            let b = json!({ "wiki_id": sarg!(args, "wiki_id") });
            c.post(&format!("/tasks/{}/wiki-links", sarg!(args, "task_key")), b)
                .await?
        }
        "unlink_task_wiki" => {
            c.post(
                &format!(
                    "/tasks/{}/wiki-links/{}/delete",
                    sarg!(args, "task_key"),
                    sarg!(args, "wiki_id")
                ),
                json!({}),
            )
            .await?
        }

        other => return Err(anyhow!("unknown tool: {other}")),
    };
    Ok(serde_json::to_string_pretty(&v).unwrap_or_else(|_| "{}".into()))
}

/// project_key → 项目 UUID (Wiki / 状态流转规则端点只认 UUID, 不收短键)
/// Wiki 文档的三种归属。project_key / department_id 互斥，都不传 = 个人文档（scope=global）。
///
/// 后端 `CreateWikiInput` 本来就支持 global(个人) / department / project 三种 scope
/// （`backend/src/modules/wiki/service.rs::create`），MCP 层以前写死 project + 必填 project_key，
/// agent 想存一份不属于任何项目的报告时只能瞎挑一个项目挂上去。2026-11-22 补上另两种。
#[derive(Debug, PartialEq, Eq)]
enum WikiScope {
    Personal,
    Project(String),
    Department(String),
}

fn wiki_scope_from_args(args: &Map<String, Value>) -> Result<WikiScope> {
    let project = oarg!(args, "project_key");
    let department = oarg!(args, "department_id");
    match (project, department) {
        (Some(_), Some(_)) => {
            bail!("project_key 和 department_id 不能同时传：一份文档只能有一个归属")
        }
        (Some(pk), None) => Ok(WikiScope::Project(pk)),
        (None, Some(did)) => Ok(WikiScope::Department(did)),
        (None, None) => Ok(WikiScope::Personal),
    }
}

async fn resolve_project_id(c: &ApiClient, project_key: &str) -> Result<String> {
    let v = c.get(&format!("/projects/{project_key}")).await?;
    v.get("id")
        .and_then(|x| x.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| anyhow!("project {project_key} 响应缺少 id 字段"))
}

/// 剔除响应里的 CRDT 二进制字段, 避免字节数组撑爆 agent 上下文
fn strip_crdt(mut v: Value) -> Value {
    if let Some(o) = v.as_object_mut() {
        o.remove("crdt_state");
        o.remove("state_vector");
    }
    v
}

/// 从对象数组里只挑指定字段 (search_all 用: 模型全字段含 description 等大字段, 撑爆上下文)
fn pick_fields(v: Value, keys: &[&str]) -> Value {
    match v.as_array() {
        Some(items) => Value::Array(
            items
                .iter()
                .map(|it| {
                    let mut m = Map::new();
                    if let Some(o) = it.as_object() {
                        for k in keys {
                            if let Some(fv) = o.get(*k) {
                                m.insert((*k).into(), fv.clone());
                            }
                        }
                    }
                    Value::Object(m)
                })
                .collect(),
        ),
        None => v.clone(),
    }
}

/// 把 `page` / `page_size` 追加到请求路径的 query 上（没有 query 则自动加 `?`）。
/// 分页由**后端接口**承担（默认 30/页，响应带 `has_more`/`total`），MCP 不做适配器层截断。
fn append_page_qs(mut path: String, args: &Map<String, Value>) -> String {
    let mut sep = if path.contains('?') { '&' } else { '?' };
    for key in ["page", "page_size"] {
        if let Some(v) = args.get(key).and_then(|v| v.as_str()) {
            path.push_str(&format!("{sep}{key}={v}"));
            sep = '&';
        }
    }
    path
}

/// 对「数组」或「{items:[...]}」里的每个对象统一挑字段 (list_projects / list_users 用)。
fn pick_fields_items(v: Value, keys: &[&str]) -> Value {
    if v.is_array() {
        return pick_fields(v, keys);
    }
    if let Some(o) = v.as_object()
        && let Some(arr) = o.get("items").cloned()
    {
        let mut out = o.clone();
        out.insert("items".into(), pick_fields(arr, keys));
        return Value::Object(out);
    }
    v
}

fn urlenc(s: &str) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => {
                let _ = write!(out, "%{:02X}", b);
            }
        }
    }
    out
}

/// 展开保存目录的 `~` 前缀并确保存在 (export_tasks / download_task_attachment 共用)。
fn resolve_save_dir(path_arg: Option<String>) -> Result<std::path::PathBuf> {
    let mut dir = path_arg.unwrap_or_else(|| "~/Downloads".into());
    if dir == "~" || dir.starts_with("~/") {
        let home = std::env::var("HOME").unwrap_or_default();
        dir = if dir == "~" {
            home
        } else {
            format!("{}/{}", home, &dir[2..])
        };
    }
    let p = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&p)?;
    Ok(p)
}

fn sha256_hex(data: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// 断点续传指纹: 与前端 fileFingerprint 同构 (大小:改动时间:编码后文件名;
/// ≤128 且全可打印 ASCII 时直接用, 否则 FNV-1a 折叠)。
fn file_fingerprint(size: u64, mtime_secs: u64, file_name: &str) -> String {
    let raw = format!("{size}:{mtime_secs}:{}", urlenc(file_name));
    if raw.len() <= 128 && raw.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        return raw;
    }
    let mut hash: u32 = 0x811c_9dc5;
    for b in raw.bytes() {
        hash ^= b as u32;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    format!("fnv1a-{hash:x}-{}", raw.len())
}

/// 常见扩展名的 MIME 猜测; 猜不到给 None (后端按 application/octet-stream 处理)。
fn guess_mime(file_name: &str) -> Option<&'static str> {
    Some(
        match file_name.rsplit('.').next()?.to_ascii_lowercase().as_str() {
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "gif" => "image/gif",
            "webp" => "image/webp",
            "svg" => "image/svg+xml",
            "pdf" => "application/pdf",
            "txt" | "log" => "text/plain",
            "md" => "text/markdown",
            "csv" => "text/csv",
            "json" => "application/json",
            "zip" => "application/zip",
            _ => return None,
        },
    )
}

/// 与后端分片上传协议对齐 (attachments/routes.rs): init → 5MB 分片 PUT → complete。
async fn init_upload_session(
    c: &ApiClient,
    task_key: &str,
    file_name: &str,
    size: u64,
    client_file_key: &str,
    sha: &str,
) -> Result<Value> {
    c.post(
        &format!("/tasks/{task_key}/attachments/uploads"),
        json!({
            "file_name": file_name,
            "mime_type": guess_mime(file_name),
            "total_bytes": size,
            "client_file_key": client_file_key,
            "sha256": sha,
        }),
    )
    .await
}

/// upload_task_attachment 的单文件实现。
/// 同指纹重传会复用服务端 24h 内的会话并跳过已收分片 (断点续传);
/// 会话若已被清理 (PUT 返回 404) 按同指纹重建一次, 已传分片仍不丢。
async fn upload_one_attachment(c: &ApiClient, task_key: &str, path: &str) -> Result<Value> {
    const MAX_BYTES: u64 = 52_428_800; // 与 backend config.rs UPLOAD_MAX_BYTES 一致
    let p = std::path::Path::new(path);
    let meta = std::fs::metadata(p).with_context(|| format!("读不到文件: {path}"))?;
    if !meta.is_file() {
        bail!("不是普通文件: {path}");
    }
    let size = meta.len();
    if size == 0 {
        bail!("空文件不上传: {path}");
    }
    if size > MAX_BYTES {
        bail!("文件超过 50MB 上限 ({size} 字节): {path}");
    }
    let file_name = p
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow!("路径取不到文件名: {path}"))?
        .to_owned();
    let data = std::fs::read(p).with_context(|| format!("读取文件失败: {path}"))?;
    let file_sha = sha256_hex(&data);
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let client_file_key = file_fingerprint(size, mtime, &file_name);

    let mut session =
        init_upload_session(c, task_key, &file_name, size, &client_file_key, &file_sha).await?;
    let mut upload_id = session
        .get("upload_id")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_owned();
    let mut chunk_size = session
        .get("chunk_size")
        .and_then(|v| v.as_u64())
        .unwrap_or(5_242_880) as usize;
    let mut total_chunks = session
        .get("total_chunks")
        .and_then(|v| v.as_u64())
        .unwrap_or(data.len().div_ceil(chunk_size) as u64);
    let mut received: std::collections::HashSet<u64> = session
        .get("received_chunks")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_u64()).collect())
        .unwrap_or_default();
    let mut reinit_left = 1;
    let mut index: u64 = 0;
    while index < total_chunks {
        if received.contains(&index) {
            index += 1;
            continue;
        }
        let start = index as usize * chunk_size;
        let chunk = data[start..(start + chunk_size).min(data.len())].to_vec();
        let checksum = sha256_hex(&chunk);
        let r = c
            .put_bytes(
                &format!("/attachments/uploads/{upload_id}/chunks/{index}"),
                chunk.clone(),
                &checksum,
            )
            .await;
        if let Err(e) = r {
            // 错误消息以状态码开头 (client.rs 约定); 404 = 会话被清理, 重建一次再继续。
            if reinit_left > 0 && e.to_string().starts_with("404") {
                reinit_left -= 1;
                session =
                    init_upload_session(c, task_key, &file_name, size, &client_file_key, &file_sha)
                        .await?;
                upload_id = session
                    .get("upload_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_owned();
                chunk_size = session
                    .get("chunk_size")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(5_242_880) as usize;
                total_chunks = session
                    .get("total_chunks")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(data.len().div_ceil(chunk_size) as u64);
                received = session
                    .get("received_chunks")
                    .and_then(|v| v.as_array())
                    .map(|a| a.iter().filter_map(|x| x.as_u64()).collect())
                    .unwrap_or_default();
                continue;
            }
            return Err(e);
        }
        index += 1;
    }
    let att = c
        .post(
            &format!("/attachments/uploads/{upload_id}/complete"),
            json!({}),
        )
        .await?;
    Ok(json!({
        "id": att.get("id").cloned().unwrap_or(Value::Null),
        "file_name": att.get("file_name").cloned().unwrap_or(json!(file_name)),
        "byte_size": att.get("byte_size").cloned().unwrap_or(json!(size)),
        "url": att.get("url").cloned().unwrap_or(Value::Null),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 拆解工具按**形态**触发（要产出几张、要不要定分工），不按用户措辞触发。
    ///
    /// 曾经在这里堆过十几个「拆需求 / 规划任务 / 排期 / 给我看整体计划…」的词表，
    /// 那是过拟合：长尾表达永远列不完（「帮我理一下这版要做啥」照样漏），而且同一件事
    /// 说了两遍，把工具描述撑到四百多字。形态条件是可判定的，任何措辞都能命中。
    #[test]
    fn propose_decomposition_triggers_on_shape_not_wording() {
        let t = all_tools()
            .into_iter()
            .find(|t| t["name"] == "propose_decomposition")
            .expect("拆解工具没注册");
        let desc = t["description"].as_str().unwrap();
        for kw in ["两张以上", "不落库", "分工", "依赖", "确认后才批量建任务"] {
            assert!(desc.contains(kw), "拆解工具描述没讲清「{kw}」：{desc}");
        }
        // 反面：不许再退回「用户会说哪些词」的清单。
        for banned in ["拆成几块 / 分工", " / 排期", " / 安排一下", " / 规划任务"] {
            assert!(
                !desc.contains(banned),
                "拆解工具描述又在堆措辞词表（「{banned}」）：{desc}"
            );
        }
        assert!(
            desc.chars().count() < 400,
            "拆解工具描述又长回去了（{} 字）：长描述会稀释重点",
            desc.chars().count()
        );
    }

    /// 模型决定建卡时读的是 `create_task` 的描述，所以「要多张就先出计划」得写在这里。
    ///
    /// 这里踩过两次：① 原描述写「批量创建改用 import_tasks」，而那是 CSV 迁移工具，
    /// 会把「一次建多张」导去 CSV、绕开拆解图；② 后来改成「import_tasks 不是批量建卡的
    /// 替代」，仍是拿一个不存在的路子解释 —— 2026-11-23 用户拍板「import_tasks 是迁移用的，
    /// 完全交给人」，工具本身已从 adapter 删除，描述里也就不该再出现这个名字。
    #[test]
    fn create_task_points_multi_task_work_at_the_plan_tool() {
        let t = all_tools()
            .into_iter()
            .find(|t| t["name"] == "create_task")
            .expect("建卡工具没注册");
        let desc = t["description"].as_str().unwrap();
        assert!(
            desc.contains("propose_decomposition"),
            "create_task 描述没把「多张」指回整体计划：{desc}"
        );
        assert!(
            !desc.contains("import_tasks"),
            "import_tasks 已下架（迁移交给人做），描述里不该再提：{desc}"
        );
    }

    /// `import_tasks` 是**迁移**用的（把别的系统的任务搬进来），不是助手的日常建卡路径：
    /// 它绕开流转规则、交接单门槛和通知。2026-11-23 用户拍板下架，改由人在 Web 端导入。
    #[test]
    fn import_tasks_is_not_exposed_to_the_assistant() {
        let names: Vec<String> = all_tools()
            .into_iter()
            .map(|t| t["name"].as_str().unwrap_or_default().to_owned())
            .collect();
        assert!(
            !names.iter().any(|n| n == "import_tasks"),
            "import_tasks 不该再注册给助手：{names:?}"
        );
        // 导出是只读、留在助手这边有用（助手要给人一份全量明细）。
        assert!(names.iter().any(|n| n == "export_tasks"), "export_tasks 应保留");
    }

    /// 删除任务是高风险逻辑删除：必须登记中文高亮，参数只有 task_key 必填 + 可选 reason。
    #[test]
    fn delete_task_tool_is_registered_as_logical_delete() {
        let t = all_tools()
            .into_iter()
            .find(|t| t["name"] == "delete_task")
            .expect("删任务工具没注册");
        let desc = t["description"].as_str().unwrap();
        assert!(desc.contains("高风险"), "描述要让人先确认再删");
        assert!(desc.contains("回收站"), "要说清是逻辑删除不是彻底删除");
        let schema = &t["inputSchema"];
        assert_eq!(schema["required"], json!(["task_key"]));
        let props = schema["properties"].as_object().unwrap();
        assert!(props.contains_key("reason"), "删除原因要能写进日志");
    }

    /// 后端字段是 `work_date`：模型传的是 `date`，发出去的必须是 `work_date`
    /// （PJ-41 和 2026-10-30 两次工时没登进去，都是这里漏了映射）。
    #[test]
    fn work_log_body_uses_the_backend_field_name() {
        let args = json!({
            "date": "2026-10-30",
            "hours": 0.3,
            "task_key": "PJ-41",
            "description": "排查工时",
        });
        let b = work_log_body(args.as_object().unwrap());
        assert_eq!(b["work_date"], json!("2026-10-30"));
        assert_eq!(b["hours"], json!(0.3));
        assert_eq!(b["task_key"], json!("PJ-41"));
        assert_eq!(b["description"], json!("排查工时"));
        assert!(b.get("date").is_none(), "别把工具侧的名字原样发过去");
    }

    /// 关闭结论和实际工时后端都收，漏传的后果是静默的：
    /// 工时按预估落账、关闭结论固定成 fixed。这里把三个字段钉住。
    #[test]
    fn transition_body_forwards_completion_fields() {
        let args = json!({
            "task_key": "PJ-41",
            "status_id": "0199aaaa-0000-7000-8000-000000000001",
            "expected_updated_at": "2026-11-13T09:00:00Z",
            "actual_hours": 3.5,
            "work_log_note": "复现+修复",
            "resolution": "duplicate",
        });
        let b = transition_body(args.as_object().unwrap()).unwrap();
        assert_eq!(b["actual_hours"], json!(3.5));
        assert_eq!(b["work_log_note"], json!("复现+修复"));
        assert_eq!(b["resolution"], json!("duplicate"));
    }

    /// 没传的字段不能以 null 出现：`resolution: null` 会被后端当成「手动清空」而拒。
    #[test]
    fn transition_body_omits_absent_fields() {
        let args = json!({
            "task_key": "PJ-41",
            "status_id": "0199aaaa-0000-7000-8000-000000000001",
            "expected_updated_at": "2026-11-13T09:00:00Z",
        });
        let b = transition_body(args.as_object().unwrap()).unwrap();
        let keys: Vec<&str> = b.as_object().unwrap().keys().map(|k| k.as_str()).collect();
        assert_eq!(keys.len(), 2, "只有 status_id 和 expected_updated_at: {keys:?}");
        assert!(b.get("resolution").is_none());
        assert!(b.get("actual_hours").is_none());
    }

    /// 建任务/建子任务共用的字段：建缺陷时一次带全，不用建完再 update_task 补。
    ///
    /// `create_subtask` 原来只转发 title/priority/client_request_id，
    /// 于是「把缺陷挂成子任务、写明复现步骤、指给研发」在工具上做不完整。
    #[test]
    fn task_create_body_forwards_subtask_fields() {
        let args = json!({
            "task_key": "PJ-41",
            "title": "登录页点提交闪退",
            "description": "环境: iOS 17 / 步骤: 1.输入正确密码 2.点提交 / 预期: 进首页 / 实际: 闪退",
            "task_type": "bug",
            "assignee_id": "0199aaaa-0000-7000-8000-000000000002",
            "reviewer_id": "0199aaaa-0000-7000-8000-000000000003",
            "due_at": "2026-11-20T00:00:00Z",
            "estimated_hours": 2.0,
        });
        let b = task_create_body(args.as_object().unwrap()).unwrap();
        assert_eq!(b["title"], json!("登录页点提交闪退"));
        assert_eq!(b["task_type"], json!("bug"));
        assert_eq!(b["reviewer_id"], json!("0199aaaa-0000-7000-8000-000000000003"));
        assert_eq!(b["estimated_hours"], json!(2.0));
        assert!(b["description"].as_str().unwrap().contains("闪退"));
        assert!(b.get("task_key").is_none(), "父任务标识在 URL 里, 不进请求体");
        assert!(b.get("period_ids").is_none(), "子任务周期跟随父任务, 传了会 400");
    }

    /// 只传标题时，可选字段一个都不能出现在请求体里（免得被后端当成显式置空）。
    #[test]
    fn task_create_body_omits_absent_fields() {
        let args = json!({ "title": "只有标题" });
        let b = task_create_body(args.as_object().unwrap()).unwrap();
        let keys: Vec<&str> = b.as_object().unwrap().keys().map(|k| k.as_str()).collect();
        assert_eq!(keys, vec!["title"], "只该有 title: {keys:?}");
    }

    /// 工具描述不许复述跨工具铁律。
    ///
    /// 这三件事各自只有一个家：「改前先读、409 重读」在 `skills/instructions.md` 第 1 条
    /// 加 `expected_updated_at` 参数描述，「被拒不换参数重试」在第 2 条，「分页默认值」
    /// 在 page/page_size 参数里。正文再抄一遍就是同一件事两个家 —— 改一处必然漏一处
    /// （2026-11 清理过一次，这条防回流）。
    #[test]
    fn tool_descriptions_do_not_restate_the_cross_tool_rules() {
        let banned = [
            "勿以相同参数重试",
            "写前必须先",
            "期间已被他人修改会 409",
            "可传 page/page_size 翻页",
        ];
        let tools = all_tools();
        for t in tools {
            let name = t["name"].as_str().unwrap();
            let desc = t["description"].as_str().unwrap();
            assert!(!desc.is_empty(), "{name} 没有描述");
            for b in banned {
                assert!(!desc.contains(b), "{name} 复述了跨工具铁律「{b}」");
            }
        }
    }

    /// 个人 / 项目 / 部门三种归属：两个归属参数互斥，都不传 = 个人文档。
    #[test]
    fn wiki_scope_is_exclusive_and_defaults_to_personal() {
        let empty = Map::new();
        assert_eq!(wiki_scope_from_args(&empty).unwrap(), WikiScope::Personal);

        let project = json!({ "project_key": "PJ" });
        assert_eq!(
            wiki_scope_from_args(project.as_object().unwrap()).unwrap(),
            WikiScope::Project("PJ".to_owned())
        );

        let dept = json!({ "department_id": "dept-uuid" });
        assert_eq!(
            wiki_scope_from_args(dept.as_object().unwrap()).unwrap(),
            WikiScope::Department("dept-uuid".to_owned())
        );

        let both = json!({ "project_key": "PJ", "department_id": "dept-uuid" });
        assert!(wiki_scope_from_args(both.as_object().unwrap()).is_err());
    }

    /// schema 要把「不传归属参数 = 个人文档」表达清楚：project_key 不能再必填，
    /// department_id 必须出现，title 仍是 wiki_create 唯一必填项。
    #[test]
    fn wiki_create_and_list_schemas_allow_personal_and_department() {
        let tools = all_tools();
        for name in ["wiki_create", "wiki_list"] {
            let t = tools.iter().find(|t| t["name"] == name).unwrap();
            let schema = &t["inputSchema"];
            let props = schema["properties"].as_object().unwrap();
            assert!(props.contains_key("project_key"), "{name} 少了 project_key");
            assert!(props.contains_key("department_id"), "{name} 少了 department_id");
            let required = schema["required"].as_array();
            for owner in ["project_key", "department_id"] {
                assert!(
                    required.is_none_or(|r| !r.iter().any(|v| v.as_str() == Some(owner))),
                    "{name} 不该把 {owner} 设为必填：{required:?}"
                );
            }
            assert!(
                t["description"].as_str().unwrap().contains("个人文档"),
                "{name} 描述没说清不传 = 个人文档"
            );
        }
        let create = tools.iter().find(|t| t["name"] == "wiki_create").unwrap();
        assert_eq!(
            create["inputSchema"]["required"], json!(["title"]),
            "wiki_create 只该必填 title"
        );
        let me = tools.iter().find(|t| t["name"] == "me").unwrap();
        assert!(
            me["description"].as_str().unwrap().contains("departments"),
            "me 描述要说清返回里带部门，agent 才知道去哪取 department_id"
        );
    }
}
