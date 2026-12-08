//! 工具名归一：同一把工具，不同来源报上来的名字不一样，中文表只登记裸方法名。
//! 内置助手报裸名；ACP agent（opencode）经 MCP 报 `projecty_` 单下划线前缀；
//! 还有通用的 `mcp__<server>__` 双下划线。三种都得剥到裸名才能显示中文。

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { toolBaseName, toolLabel, toolIcon } from './toolLabels.ts';

test('裸名直接命中中文表', () => {
  assert.equal(toolBaseName('search_tasks'), 'search_tasks');
  assert.equal(toolLabel('search_tasks'), '搜任务');
  assert.equal(toolLabel('read_file'), '读文件');
});

test('通用 mcp__<server>__<method> 双下划线前缀剥掉', () => {
  assert.equal(toolBaseName('mcp__projecty__search_tasks'), 'search_tasks');
  assert.equal(toolLabel('mcp__projecty__search_tasks'), '搜任务');
  // 别的 server 名也一样，只留末段。
  assert.equal(toolBaseName('mcp__officecli__search_tasks'), 'search_tasks');
});

test('opencode 的 projecty_ 单下划线前缀剥掉（本地 agent 中文名丢失的根因）', () => {
  assert.equal(toolBaseName('projecty_search_tasks'), 'search_tasks');
  assert.equal(toolLabel('projecty_search_tasks'), '搜任务');
  assert.equal(toolLabel('projecty_update_task'), '改任务');
  assert.equal(toolLabel('projecty_me'), '我是谁');
});

test('历史行的 emoji 前缀先剥再剥 server 前缀', () => {
  assert.equal(toolBaseName('⚙️ projecty_search_tasks'), 'search_tasks');
  assert.equal(toolLabel('⚙️ projecty_get_task'), '看任务详情');
});

test('未登记的裸名原样给回，非空标签', () => {
  assert.equal(toolLabel('projecty_some_external_tool'), 'some_external_tool');
  assert.equal(toolBaseName('some_external_tool'), 'some_external_tool');
  assert.equal(toolLabel(''), '');
});

test('图标按剥前缀后的名字挑，不被 projecty_ 前缀带偏', () => {
  // projecty_search_agent 剥完是 search_agent（子代理），不能因为含 search 就成了联网图标。
  assert.equal(toolIcon('projecty_search_agent'), 'search');
  assert.equal(toolIcon('projecty_run_command'), 'command');
});

test('opencode 的空参数括号剥掉后能命中中文（2026-11-22 工具名全英文的根因）', () => {
  // live 阶段 ACP tool_call.title 带圆括号。
  assert.equal(toolBaseName('list_projects()'), 'list_projects');
  assert.equal(toolLabel('list_projects()'), '列项目');
  assert.equal(toolLabel('search_tasks ()'), '搜任务');
  assert.equal(toolLabel('get_project_summary()'), '项目统计概览');
  // 落盘的历史行带单下划线前缀 + 花括号。
  assert.equal(toolBaseName('projecty_list_projects {}'), 'list_projects');
  assert.equal(toolLabel('projecty_list_projects {}'), '列项目');
  assert.equal(toolLabel('projecty_wiki_list {}'), '列文档');
  // 双下划线前缀 + 括号也一样（取末段后再剥括号）。
  assert.equal(toolLabel('mcp__projecty__export_tasks()'), '导出任务');
  // 图标也不被括号带偏。
  assert.equal(toolIcon('search_tasks()'), 'globe');
});

test('带参数的工具名不被误剥（只认空括号）', () => {
  assert.equal(toolBaseName('some_fn(arg)'), 'some_fn(arg)');
  assert.equal(toolBaseName('foo({a:1})'), 'foo({a:1})');
});

test('Cursor 经 ACP 报来的 MCP 工具名也命中中文', () => {
  // 后端把 rawInput 的 providerIdentifier/toolName 还原成通用 MCP 命名；
  // 这一条钉住 `mcp__projecty__me` 能查到「我是谁」（冒号格式查不到）。
  assert.equal(toolLabel('mcp__projecty__me'), '我是谁');
  assert.equal(toolLabel('mcp__projecty__search_tasks'), '搜任务');
});
