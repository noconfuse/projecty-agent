// 纯 SPA:关掉 SSR,否则 SvelteKit 客户端启动时会去 fetch `__data.json`,
// 而 agentd 后端没有这条路由(fallback 回 index.html)⇒ 解析 JSON 失败 ⇒ 报 500。
// 这是 SvelteKit 用 adapter-static fallback 模式时的必备设置,漏了必炸。
export const ssr = false;
export const prerender = false;
export const trailingSlash = 'never';
