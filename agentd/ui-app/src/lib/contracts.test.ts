//! 运行时契约锁：共享样本的键集合必须与前后端约定一致。
//! 编译期结构校验在同目录的 `contracts.types.ts`（由 `npm run check` 跑）。
//! 样本由 `agentd/src/contracts.rs` 的 Rust 序列化断言反向固定。

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

function fixture(name: string): Record<string, unknown> {
  const raw = readFileSync(new URL(`../../../contracts/${name}`, import.meta.url), 'utf8');
  return JSON.parse(raw) as Record<string, unknown>;
}

test('FsEntry wire fields match the Rust struct', () => {
  assert.deepEqual(Object.keys(fixture('fs_entry.json')).sort(), [
    'dir',
    'mtime',
    'name',
    'path',
    'size',
  ]);
});

test('GenerativeSettings wire fields match the Rust struct', () => {
  assert.deepEqual(Object.keys(fixture('gen_settings.json')).sort(), [
    'api_key',
    'enabled',
    'host',
    'models',
    'protocol',
    'verified_models',
  ]);
});
