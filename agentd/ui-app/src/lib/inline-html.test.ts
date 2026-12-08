// 正文流式渲染的回归防线（2026-11-22）。
//
// `inlineOnlyHtml` 负责「正在逐字生长的尾块」：剥掉块级标签、保留行内格式。
// 它既要是用户要的「流式期间就有 markdown 格式」，又不能把半截 markdown 的块类型
// 跳变（`<p>`→`<h2>`/`<ul>`/`<pre>`）带进 DOM —— 那正是 `d93ac28` 之前贴底抖动的根源。
//
// 这里只测不依赖浏览器 DOM 的部分：标签剥离集合的边界 + 用最小 DOM 桩验证实际输出。
// 桩只实现 `inlineOnlyHtml` 用到的 API，零依赖，node --experimental-strip-types 直跑。
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { INLINE_STRIP_BLOCK_TAGS, inlineOnlyHtml } from './inline-html.ts';

// ── 最小 DOM 桩 ──────────────────────────────────────────────────────────
type Node = El | string;
type El = {
  tagName: string;
  startTag: string;
  childNodes: Node[];
  parent: El | null;
  replaceWith: (...nodes: Node[]) => void;
};

function makeEl(tag: string, parent: El | null = null, startTag = ''): El {
  const node: El = {
    tagName: tag,
    startTag: startTag || tag.toLowerCase(),
    childNodes: [],
    parent,
    replaceWith(...replacements: Node[]) {
      const p = this.parent;
      if (!p) return;
      const i = p.childNodes.indexOf(this);
      if (i < 0) return;
      replacements.forEach((r) => { if (typeof r !== 'string') r.parent = p; });
      p.childNodes.splice(i, 1, ...replacements);
    }
  };
  return node;
}

function allElements(root: El): El[] {
  const out: El[] = [];
  const walk = (n: El) => {
    for (const c of n.childNodes) if (typeof c !== 'string') { out.push(c); walk(c); }
  };
  walk(root);
  return out;
}

function serialize(nodes: Node[]): string {
  return nodes
    .map((n) => (typeof n === 'string' ? n : `<${n.startTag}>${serialize(n.childNodes)}</${n.tagName.toLowerCase()}>`))
    .join('');
}

/// 装一个只够 `inlineOnlyHtml` 用的 DOMParser；返回恢复原全局的函数。
/// md_to_html 的产物标签规范、无自闭合歧义，栈式解析够用。
function installStub(): () => void {
  const g = globalThis as Record<string, unknown>;
  const Original = g.DOMParser;
  const parse = (html: string) => {
    const root = makeEl('BODY');
    const stack = [root];
    const re = /<(\/?)([a-z0-9]+)[^>]*>|([^<]+)/gi;
    let m: RegExpExecArray | null;
    while ((m = re.exec(html))) {
      const top = stack[stack.length - 1];
      if (m[3] !== undefined) top.childNodes.push(m[3]);
      else if (m[1] === '/') { if (stack.length > 1) stack.pop(); }
      else {
        const child = makeEl(m[2].toUpperCase(), top, m[0].slice(1, -1));
        top.childNodes.push(child);
        stack.push(child);
      }
    }
    return {
      body: {
        querySelectorAll: (_s: string) => allElements(root),
        get innerHTML() { return serialize(root.childNodes); }
      }
    };
  };
  g.DOMParser = class { parseFromString(h: string) { return parse(h); } } as never;
  return () => { if (Original === undefined) delete g.DOMParser; else g.DOMParser = Original; };
}

// ── 用例 ─────────────────────────────────────────────────────────────────

test('剥离集合：块级标签在内，行内标签不在内', () => {
  for (const tag of ['P', 'H1', 'H2', 'H6', 'UL', 'OL', 'LI', 'PRE', 'BLOCKQUOTE', 'TABLE', 'HR']) {
    assert.ok(INLINE_STRIP_BLOCK_TAGS.has(tag), `块级 ${tag} 必须在剥离集合里（否则跳变带进 DOM ⇒ 抖动）`);
  }
  for (const tag of ['STRONG', 'EM', 'CODE', 'A', 'DEL', 'IMG', 'SPAN', 'BR']) {
    assert.ok(!INLINE_STRIP_BLOCK_TAGS.has(tag), `行内 ${tag} 不能在剥离集合里（否则流式期间丢格式）`);
  }
});

test('inlineOnlyHtml：剥块级、留行内', () => {
  const restore = installStub();
  try {
    const out = inlineOnlyHtml('<p>看 <strong>这里</strong> 和 <code>x</code>，<a href="#">链接</a></p>');
    assert.ok(!out.toLowerCase().includes('<p>'), `块级 p 应被剥离：${out}`);
    assert.ok(out.toLowerCase().includes('<strong>这里</strong>'), `行内 strong 应保留：${out}`);
    assert.ok(out.toLowerCase().includes('<code>x</code>'), `行内 code 应保留：${out}`);
    assert.ok(out.toLowerCase().includes('<a href="#">链接</a>'), `行内 a 应保留：${out}`);
    assert.ok(out.includes('看'), `正文文本应保留：${out}`);
  } finally {
    restore();
  }
});

test('inlineOnlyHtml：半截标题/列表/代码块剥成行内，吸收块类型跳变', () => {
  const restore = installStub();
  try {
    assert.equal(inlineOnlyHtml('<h2>结论</h2>'), '结论');
    assert.equal(inlineOnlyHtml('<ul><li>一</li><li>二</li></ul>'), '一二');
    assert.equal(inlineOnlyHtml('<pre><code>let x = 1;</code></pre>'), '<code>let x = 1;</code>');
  } finally {
    restore();
  }
});

test('inlineOnlyHtml：空输入返回空串', () => {
  assert.equal(inlineOnlyHtml(''), '');
});
