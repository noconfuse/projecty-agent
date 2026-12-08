// 「拼出可直接给 iframe / 浏览器 tab 用的免登录网页端地址」的唯一出口。
//
// 这里只负责**拿到 URL**，**不负责打开** ——
// 打开方式有两类：老的三处（任务/项目面板、铃铛）开右栏浏览器 tab；
// 搜索面板开**全屏浮层**（`WebDocOverlay`）。把「打开」塞进来会逼着新代码走错容器。
//
// 这个模块把散在 TasksPanel / ProjectsPanel / NotificationBell / chat.svelte.ts
// 四份逐字相同的 `webBase()` 收敛成一份（§3.3），并把「换票 → 拼 URL」也从三份复制收过来。
import { api } from '$lib/api/client';
import { cfg, activeConnection } from '$lib/stores/app.svelte';

/// 网页端基址：`web_url` → 该连接的 `api_url` → 顶层 `api_url` → `http://localhost:8080`。
export function webBase(): string {
  const w = String(cfg.data?.web_url ?? '').trim().replace(/\/+$/, '');
  if (w) return w;
  const conn = (cfg.data?.connection ?? []).find((c) => c.name === activeConnection.name);
  const b = String(conn?.api_url ?? cfg.data?.api_url ?? '').trim().replace(/\/+$/, '');
  return b || 'http://localhost:8080';
}

/// 当前助手端主题（`dark` / `light`），读 `documentElement.dataset.theme`
/// （跟 `app.html` 首帧同源，已是解析后的具体档 —— 「跟随系统」不会出现在这里，
/// 落到 iframe 的必须是实际生效的档位）。拿不到（SSR / 首帧前）就回落 `dark`
/// （两端默认都是暗色）。
function currentTheme(): string {
  if (typeof document === 'undefined') return 'dark';
  return document.documentElement.dataset.theme === 'light' ? 'light' : 'dark';
}

/**
 * 换一次票，拼出**可直接给 iframe 用**的网页端地址（免登录）。
 * `to` 是同源路径（如 `/tasks/PJ-1-3`）。
 *
 * ⚠️ URL 里的是**一次性票据**不是 access_token —— 票只活 5 分钟、用一次即焚；api_key 不出后端。
 * ⚠️ 落地页是 `/agent` 不是 `/auth/agent`（`(auth)` 是路由组不进 URL）。
 * ⚠️ 带 `theme` 参数让网页端跟随助手端主题（浮层 iframe 与网页端**同 origin**，直接写
 *    localStorage 会覆盖用户在网页端自己选的主题 ⇒ 只传参数，落地页只设 `dataset.theme`
 *    不落盘）。换不到票就退回裸地址（最坏是让人登一次，不是打不开）—— 调用方不用 catch。
 */
export async function webUrlFor(to: string): Promise<string> {
  const base = webBase();
  const theme = currentTheme();
  const fallback = `${base}${to}${to.includes('?') ? '&' : '?'}theme=${theme}`;
  try {
    const r = await api.agentTicket(activeConnection.name ?? '');
    if (r?.ticket) {
      const q = `ticket=${encodeURIComponent(r.ticket)}&to=${encodeURIComponent(to)}&theme=${theme}`;
      return `${base}/agent?${q}`;
    }
    return fallback;
  } catch {
    return fallback;
  }
}
