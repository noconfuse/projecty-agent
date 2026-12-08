// 界面里凡是「拿一条路径做显示名，或者跟工作目录比前缀」都走这里。
//
// ⚠️ 分隔符两种都得认。`workdir` / 工具行的 `hint` / 技能包路径这些字符串是后端**原样**
//    传上来的操作系统路径，没人归一化：macOS / Linux 用 `/`，Windows 用 `\`。
//    各处各写一份 `split('/').pop()` 的后果（2026-11-07 用户 Windows 实测）：
//    · 目录列表、会话组头、机器人卡片上的标题切不动 ⇒ 整条变成全路径；
//    · 绝对路径判断写成 `startsWith('/')` ⇒ Windows 上「点开工具行里的文件」带着
//      绝对路径去调只收相对路径的 fs 接口。
//    以前这两条在四五个组件里各有一份，改一处漏一处 —— 名字收在这一个模块里。

/** 反斜杠换成斜杠（只在比较前缀时用；显示一律用原样，用户认自己系统里的写法）。 */
const toSlashes = (s: string) => s.replace(/\\/g, '/');

/** 是不是绝对路径：POSIX 的 `/x`，或 Windows 的 `C:\x` / `C:/x`。 */
function isAbsolute(s: string): boolean {
  return s.startsWith('/') || /^[A-Za-z]:[\\/]/.test(s);
}

/** 路径最后一段（目录名 / 文件名）；空路径回空串。 */
export function pathName(p?: string | null): string {
  const s = (p ?? '').trim().replace(/[/\\]+$/, '');
  if (!s) return '';
  const i = Math.max(s.lastIndexOf('/'), s.lastIndexOf('\\'));
  return i >= 0 ? s.slice(i + 1) || s : s;
}

/**
 * 绝对路径 → 工作目录里的相对路径（`/` 分隔，fs 接口只收这种）。
 * 本来就是相对路径 ⇒ 原样回；等于 workdir ⇒ `''`；剥不出去（别的盘、上一级）⇒ `null`。
 */
export function relFromWorkdir(p: string, workdir: string): string | null {
  const s = p.trim();
  if (!s) return null;
  if (!isAbsolute(s)) return s;
  const wd = workdir.trim().replace(/[/\\]+$/, '');
  if (!wd) return null;
  // Windows 的路径大小写不敏感（盘符和目录名都是），macOS / Linux 区分。
  const ci = /^[A-Za-z]:[\\/]/.test(wd);
  const n = toSlashes(s);
  const w = toSlashes(wd);
  const a = ci ? n.toLowerCase() : n;
  const b = ci ? w.toLowerCase() : w;
  if (a === b) return '';
  if (!a.startsWith(b + '/')) return null;
  return n.slice(w.length + 1);
}
