//! 动态面板实体卡的 diff 规则：谁算「新增」（才配绿底和 `+`）。
//! 以前写在 Svelte 组件里，抽成纯函数后逐个钉死。
//! 跨卡抽共同改动 / 批量折叠已按用户要求撤掉，相关规则不再保留。

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { diffRows } from './feedDiff.ts';

const detail = (rows: unknown[]) => ({ diff_display: rows });

test('只有新值才算新增；有旧值的改动是中性，不给绿底', () => {
  const rows = diffRows(
    detail([
      { label: '标题', value: '修复登录' },
      { label: '状态', value: '待办 → 进行中' },
      { label: '负责人', value: '张三 → 未设置' },
      { label: '截止日期', value: '未设置' }
    ])
  );
  assert.deepEqual(
    rows.map((r) => [r.label, r.before, r.after, r.neutral]),
    [
      ['标题', null, '修复登录', false],
      ['状态', '待办', '进行中', true],
      ['负责人', '张三', '未设置', true],
      ['截止日期', null, '未设置', true]
    ]
  );
});

test('正文不按箭头拆，保留后端渲染的 html', () => {
  const rows = diffRows(
    detail([{ label: '内容', value: 'A → B 是常见写法', html: '<p>A → B</p>' }])
  );
  assert.equal(rows.length, 1);
  assert.equal(rows[0].before, null);
  assert.equal(rows[0].after, 'A → B 是常见写法');
  assert.equal(rows[0].html, '<p>A → B</p>');
});

test('空值和空 diff 不产生行', () => {
  assert.deepEqual(diffRows(detail([{ label: '备注', value: '' }])), []);
  assert.deepEqual(diffRows(null), []);
  assert.deepEqual(diffRows({ diff_display: 'not-an-array' }), []);
});
