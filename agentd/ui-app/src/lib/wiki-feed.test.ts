import test from 'node:test';
import assert from 'node:assert/strict';
import { wikiToolArtifact, wikiToolArtifacts } from './wiki-feed.ts';
import type { Artifact, ToolEvent } from './api/types.ts';

const ID = 'a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d';

function ev(patch: Partial<ToolEvent> = {}): ToolEvent {
  return {
    id: 'evt-1',
    at: '2026-11-18T08:00:00Z',
    tool: 'wiki_edit_content',
    args: JSON.stringify({ wiki_id: ID, old_string: '端口 8080', new_string: '端口 9090' }),
    finished_at: '2026-11-18T08:00:05Z',
    ...patch
  };
}

test('局部改文档 → 一条带正文 diff 的变更行', () => {
  const a = wikiToolArtifact(ev());
  assert.ok(a);
  assert.equal(a.target_type, 'wiki');
  assert.equal(a.action, 'wiki:update');
  assert.equal(a.label, '文档');
  assert.deepEqual(a.detail?.diff_display, [{ label: '正文段落', value: '端口 8080 → 端口 9090' }]);
  assert.equal((a.detail as Record<string, unknown>).target_id, ID);
});

test('读工具 / 失败调用不产生变更行', () => {
  assert.equal(wikiToolArtifact(ev({ tool: 'wiki_read_content' })), null);
  assert.equal(wikiToolArtifact(ev({ is_error: true })), null);
  assert.equal(wikiToolArtifact(ev({ args: '{}' })), null);
});

test('标题从截断的参数里抓得到，整篇写入与新建各有自己的摘要', () => {
  const title = wikiToolArtifact(
    ev({ tool: 'wiki_write_content', args: `{"wiki_id":"${ID}","title":"部署手册","source":"# 部署` })
  );
  assert.ok(title);
  assert.equal(title.label, '部署手册');
  assert.equal(title.human_summary, '整篇写入');
  assert.equal(title.detail?.diff_display, undefined);

  const created = wikiToolArtifact(
    ev({ tool: 'wiki_create', args: '{}', result: JSON.stringify({ id: ID, title: '新文档' }) })
  );
  assert.ok(created);
  assert.equal(created.action, 'wiki:create');
  assert.equal(created.label, '新文档');
});

test('同一轮真实 feed 已有这篇文档 ⇒ 不再合成重复卡；别的文档照常合成', () => {
  const real: Artifact[] = [{ id: 'real-1', target_type: 'wiki', detail: { target_id: ID } }];
  assert.deepEqual(wikiToolArtifacts([ev()], real), []);

  const otherId = '11111111-2222-4333-8444-555555555555';
  const other = wikiToolArtifacts([ev({ id: 'evt-2', args: JSON.stringify({ wiki_id: otherId, old_string: 'a', new_string: 'b' }) })], real);
  assert.equal(other.length, 1);
});

test('同一条工具事件重复 poll 只合成一次', () => {
  assert.equal(wikiToolArtifacts([ev(), ev()], []).length, 1);
});
