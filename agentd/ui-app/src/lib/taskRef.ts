// 回答正文里的站内链接：agent 自己写 `[标题](/tasks/KEY)` / `[标题](/wiki/UUID)` /
// `[标题](/fs/相对路径)`，后端 markdown 渲染成普通 `<a href>`；这里只从**点击命中的
// 那一个锚点**读出 href，交给统一出口开右栏。不再扫裸任务号、不再有工具行快捷签。
//
// 接线层（见 `chat-links.svelte.ts`）识别出站内链接就消费掉这次点击
// （preventDefault + stopPropagation），免得这些路径被当成 SvelteKit 路由跳走；
// 打开失败由各出口自己 toast，不靠「不拦」来回落。

export type ChatLink = { kind: 'task' | 'wiki' | 'file'; path: string; label: string };

/**
 * markdown 链接的 href 由后端 pulldown-cmark 的 `escape_href` 输出：中文/空格会被
 * percent-encode 成 `%E8%A9%A9…`（2026-12-06 用户截图实证）。浏览器自己导航时会
 * 解码，但这里把 href 拦下来直接当文件路径传给 fs 接口，必须自己解一次。
 * 畸形 `%` 序列不抛异常，原样退回。
 */
function decodeHref(href: string): string {
  const h = (href ?? '').trim();
  try {
    return decodeURIComponent(h);
  } catch {
    return h;
  }
}

/** 知识库文档 id 的唯一口径：标准 UUID（8-4-4-4-12）。openWikiDoc / openWikiPath 也用它。 */
export const WIKI_ID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

/**
 * 从 `/wiki/<id>[?query]` 剥出严格校验过的 id；不是文档路径或 id 不合法就返回空串。
 * 聊天正文识别、深链出口、知识库正文内链共用这一处 —— 别再各写各的宽正则，
 * 否则宽的那头认下链接、严的那头打不开，用户点了没反应也没提示。
 */
export function wikiIdFromPath(path: string): string {
  const s = (path ?? '').trim();
  if (!s.startsWith('/wiki/')) return '';
  const id = s.slice('/wiki/'.length).split(/[?#]/)[0].replace(/\/$/, '');
  return WIKI_ID_RE.test(id) ? id : '';
}

/** 只认 agent 写出的站内绝对路径；外链 / 锚点 / 相对路径都不碰，留给原链路。 */
export function chatLinkOfHref(href: string, label: string): ChatLink | null {
  const h = decodeHref(href);
  if (!h.startsWith('/')) return null;
  if (/^\/tasks\/[A-Za-z][A-Za-z0-9_]*-\d+(?:[?#].*)?$/.test(h)) {
    return { kind: 'task', path: h, label };
  }
  if (wikiIdFromPath(h)) {
    return { kind: 'wiki', path: h, label };
  }
  // 本地文件：相对工作目录的路径。文件路径不解码 query/片段 —— fs 接口只收纯路径。
  // 带 `..` 的仍认：必须消费掉点击，否则 `/fs/…` 会被浏览器当站内路由跳走；
  // 真正的越界拒绝放在打开出口（那里能 toast）。
  if (/^\/fs\/[^?#]+$/.test(h)) {
    return { kind: 'file', path: h.slice('/fs/'.length), label };
  }
  return null;
}

/**
 * agent 没按规范写 `/fs/<相对路径>`、而是把文件写成**原生绝对路径**时的兜底
 * （2026-12-06 用户报：点了整窗白屏。codex 写的是
 *  `[脚本.md](/Users/you/notes/脚本.md)`）。
 * 这不是「渲染器猜裸路径」：href 是 agent 自己写出的成形绝对路径，这里只认形状，
 * 相对化交给 `openChatLink` 里已有的 `relFromWorkdir`（越界/别的盘在那里 toast）。
 *
 * 边界：只认带文件扩展名的绝对路径；`/etc/hosts`、`/manual/intro` 这类没有扩展名的
 * 站内/系统路径不认（保持原有口径）。Windows `C:\…` 也认。
 */
export function absolutePathLink(href: string, label: string): ChatLink | null {
  const h = decodeHref(href);
  if (/[?#]/.test(h)) return null; // 绝对路径不解码 query/片段
  if (!/^\/|^[A-Za-z]:[\\/]/.test(h)) return null;
  // 末段必须有扩展名（.md / .rs / .png …）：排除系统路径和站内无扩展名路由。
  const last = h.split(/[\\/]/).filter(Boolean).pop() ?? '';
  if (!/\.[A-Za-z0-9]{1,8}$/.test(last)) return null;
  return { kind: 'file', path: h, label };
}

/**
 * `/fs/` 路径里有没有 `..` 分段。`..` 会爬出工作目录 —— 后端 `files::resolve`
 * 虽然有 canonicalize + 前缀校验兜底，但前端先挡掉，别让用户点开一个必然 400 的 tab。
 */
export function fsPathEscapes(p: string): boolean {
  return (p ?? '').split(/[\\/]/).includes('..');
}

/** 点击事件 → 命中的站内链接；点空白 / 普通文字 / 外链返回 null。 */
export function chatLinkFromClick(e: MouseEvent): ChatLink | null {
  const t = e.target;
  if (!(t instanceof Element)) return null;
  const a = t.closest<HTMLAnchorElement>('a[href]');
  if (!a) return null;
  const href = a.getAttribute('href') ?? '';
  const label = a.textContent ?? '';
  return chatLinkOfHref(href, label) ?? absolutePathLink(href, label);
}
