// 云端写权限归一化的回归防线：三档之外的值不许漏进去；
// allowed_tools 永远是去重后的非空字符串数组（老会话没这个字段也要给空数组）。
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { normalizeCloudAccess } from './cloudAccess.ts';

test('没存过配置也补成受控 + 空例外', () => {
  const cfg = normalizeCloudAccess(undefined);
  assert.deepEqual(cfg, { mode: 'guarded', allowed_tools: [] });
});

test('保留用户档位和记过的工具名', () => {
  const cfg = normalizeCloudAccess({
    mode: 'guarded',
    allowed_tools: ['create_task', 'add_task_dependency']
  });
  assert.equal(cfg.mode, 'guarded');
  assert.deepEqual(cfg.allowed_tools, ['create_task', 'add_task_dependency']);
});

test('坏档位、脏工具名不会漏进配置', () => {
  const cfg = normalizeCloudAccess({
    mode: 'oops',
    allowed_tools: ['create_task', '', '  ', 'create_task', null, 42]
  } as unknown as Parameters<typeof normalizeCloudAccess>[0]);
  assert.equal(cfg.mode, 'guarded');
  assert.deepEqual(cfg.allowed_tools, ['create_task']);
});
