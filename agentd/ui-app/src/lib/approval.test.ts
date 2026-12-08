// 「这张卡是什么」的回归防线。
//
// 2026-11-24 用户报「这个角标为什么要倒计时」：左栏 `PendingChip` 自己写了一份
// `isAsk = !!a.options?.length`，于是拆解图卡（`options` 空、只有 `plan`）被当成
// **确认框** —— 画上时钟、「等你回答」和「拒绝 / 允许」，而那个「拒绝」对拆解图
// 就是空串 = 取消。判断收敛到 `cardKind` 之后，这条测试保证它不会再走偏。
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { cardKind, KIND_LABEL } from './approval.ts';

test('拆解图卡不是确认框：options 为空、plan 有值', () => {
  const a = { kind: 'decomposition', options: [], plan: { result: { plan: {} } } };
  assert.equal(cardKind(a), 'decomp');
});

test('确认框：没有选项也没有计划', () => {
  const a = { kind: 'approval', options: [] };
  assert.equal(cardKind(a), 'confirm');
});

test('题卡：有选项', () => {
  const a = { kind: 'ask_user', options: [{ label: 'A' }, { label: 'B' }] };
  assert.equal(cardKind(a), 'ask');
});

test('字段缺失的老快照：靠 plan 认出拆解图', () => {
  assert.equal(cardKind({ plan: { result: {} } }), 'decomp');
  assert.equal(cardKind({}), 'confirm');
});

test('云端授权 / ACP 权限卡永远判为选项卡', () => {
  for (const kind of ['cloud_write', 'acp_permission', 'acp_elicitation']) {
    assert.equal(cardKind({ kind, options: [] }), 'ask');
  }
});

test('三类都是常驻等人，各有底行文案', () => {
  assert.equal(KIND_LABEL.decomp, '等你确认');
  assert.equal(KIND_LABEL.ask, '等你回答');
  assert.equal(KIND_LABEL.confirm, '等你批准');
});
