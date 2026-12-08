import test from 'node:test';
import assert from 'node:assert/strict';
import { absolutePathLink, chatLinkOfHref, fsPathEscapes, wikiIdFromPath } from './taskRef.ts';

const ID = 'a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d';

// 链接由 agent 自己输出，前端只认成形的站内绝对路径；裸任务号不再是链接。
test('任务 / 文档链接被识别成对应面板', () => {
  assert.deepEqual(chatLinkOfHref('/tasks/PJ-25', 'PJ-25'), {
    kind: 'task', path: '/tasks/PJ-25', label: 'PJ-25'
  });
  assert.deepEqual(chatLinkOfHref('/wiki/' + ID, '设计稿'), {
    kind: 'wiki', path: '/wiki/' + ID, label: '设计稿'
  });
});

test('本地文件链接剥掉 /fs/ 前缀，留下相对路径', () => {
  assert.deepEqual(chatLinkOfHref('/fs/docs/plans/20261118-方案.md', '方案'), {
    kind: 'file', path: 'docs/plans/20261118-方案.md', label: '方案'
  });
  assert.deepEqual(chatLinkOfHref('/fs/src/main.rs', 'main.rs'), {
    kind: 'file', path: 'src/main.rs', label: 'main.rs'
  });
});

test('带 query 的深链（定位评论 / 定位段落）整条保留', () => {
  const t = chatLinkOfHref('/tasks/PJ-25?comment=c-9', '看评论');
  assert.equal(t?.kind, 'task');
  assert.equal(t?.path, '/tasks/PJ-25?comment=c-9');
  const w = chatLinkOfHref('/wiki/' + ID + '?agentFocus=第3段', '看这段');
  assert.equal(w?.kind, 'wiki');
  assert.equal(w?.path, '/wiki/' + ID + '?agentFocus=第3段');
});

test('裸任务号 / 外链 / 锚点 / 相对路径都不认，留给原链路', () => {
  for (const href of ['PJ-25', '任务 PJ-25', 'https://example.com/tasks/PJ-25', '#', '#wiki-' + ID, 'tasks/PJ-25', '/manual/intro', '/projects/PJ-25', '/fs/', '/fs/x.md?raw=1']) {
    assert.equal(chatLinkOfHref(href, 'x'), null, href);
  }
});

test('任务号 / 文档 id 形状不对就不认', () => {
  assert.equal(chatLinkOfHref('/tasks/25', 'x'), null);
  assert.equal(chatLinkOfHref('/wiki/not-a-uuid', 'x'), null);
  // 36 位 hex/连字符看着像 UUID，但分段不对 —— 跟 openWikiDoc 的校验必须一致，
  // 否则链接被拦下来又打不开，用户点了没反应还没提示。
  assert.equal(chatLinkOfHref('/wiki/' + '-'.repeat(36), 'x'), null);
  assert.equal(chatLinkOfHref('/wiki/' + 'a'.repeat(36), 'x'), null);
});

test('wikiIdFromPath 是聊天 / 深链 / 文档内链共用的唯一 id 校验', () => {
  assert.equal(wikiIdFromPath('/wiki/' + ID), ID);
  assert.equal(wikiIdFromPath('/wiki/' + ID + '/'), ID);
  assert.equal(wikiIdFromPath('/wiki/' + ID + '?agentFocus=第3段'), ID);
  assert.equal(wikiIdFromPath('/wiki/' + '-'.repeat(36)), '');
  assert.equal(wikiIdFromPath('/wiki/not-a-uuid'), '');
  assert.equal(wikiIdFromPath('/tasks/PJ-25'), '');
});

test('agent 写出的原生绝对路径文件也被认成 file（消费点击，防整窗白屏）', () => {
  // 2026-12-06 用户报：codex 把脚本写成 `[脚本.md](/Users/.../脚本.md)`，
  // 识别层不认 ⇒ SvelteKit 拿它当路由跳走 ⇒ 白屏。绝对路径照 file 接，
  // 相对化交给出口的 relFromWorkdir。
  const abs = '/Users/you/notes/让一切趋近完美-视频脚本.md';
  assert.deepEqual(absolutePathLink(abs, '脚本'), { kind: 'file', path: abs, label: '脚本' });
  assert.deepEqual(absolutePathLink('C:\\Users\\me\\work\\script.md', 's'), {
    kind: 'file', path: 'C:\\Users\\me\\work\\script.md', label: 's'
  });
  // 无扩展名的系统路径 / 站内路径仍不认，保持原口径
  for (const href of ['/etc/hosts', '/manual/intro', '/projects/PJ-25', '/usr/bin/python3']) {
    assert.equal(absolutePathLink(href, 'x'), null, href);
  }
  // 外链 / 相对路径 / 带 query 一律不认
  for (const href of ['https://example.com/a.md', 'docs/a.md', abs + '?raw=1']) {
    assert.equal(absolutePathLink(href, 'x'), null, href);
  }
});

test('href 被 pulldown-cmark percent-encode 的中文路径能解回来（否则 fs 报 os error 2）', () => {
  // 2026-12-06 用户截图：tab 标题是正常中文，但请求路径是 %E8%A9%A9… ⇒ 文件找不到。
  const enc = (s: string) => encodeURIComponent(s).replace(/%2F/gi, '/');
  const abs = '/Users/you/notes/让一切趋近完美-视频脚本.md';
  assert.deepEqual(absolutePathLink(enc(abs), '脚本'), {
    kind: 'file', path: abs, label: '脚本'
  });
  assert.deepEqual(chatLinkOfHref(enc('/fs/docs/方案 v2.md'), '方案'), {
    kind: 'file', path: 'docs/方案 v2.md', label: '方案'
  });
  // 畸形 % 序列不抛
  assert.equal(absolutePathLink('/tmp/%ZZ.md', 'x')?.path, '/tmp/%ZZ.md');
});

test('本地文件里的 .. 分段被认成越界，在出口拦下', () => {
  for (const p of ['../../etc/passwd', 'docs/../../secret.md', 'docs\\..\\secret.md']) {
    assert.equal(fsPathEscapes(p), true, p);
  }
  for (const p of ['docs/plans/方案.md', 'src/main.rs', 'docs/..hidden/x.md']) {
    assert.equal(fsPathEscapes(p), false, p);
  }
  // 识别层仍认这类链接：必须消费掉点击，否则浏览器会拿 /fs/ 去走站内路由。
  assert.equal(chatLinkOfHref('/fs/../../etc/passwd', 'x')?.kind, 'file');
});
