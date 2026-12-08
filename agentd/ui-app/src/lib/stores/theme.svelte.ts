// 主题状态:两档(碳面暗色 / 奶油浅色) + 跟随系统。
//
// localStorage 键与网页端一致(`projecty.theme`,两端各自的 origin 各存一份),
// 存的是**偏好**(可能是 system),不是解析结果 —— 存结果的话用户选过「跟随系统」
// 之后就再也回不到跟随了。
const THEME_KEY = 'projecty.theme';

export type Theme = 'dark' | 'light';
export type ThemePreference = Theme | 'system';

const DARK_QUERY = '(prefers-color-scheme: dark)';

export const theme = $state<{ preference: ThemePreference; resolved: Theme }>({
  preference: 'dark',
  resolved: 'dark'
});

/** 按钮循环的顺序:从暗到亮,最后一个是跟随系统(它不是一种配色,是选择方式)。 */
export const THEME_OPTIONS: { value: ThemePreference; label: string; hint: string }[] = [
  { value: 'dark', label: '暗色', hint: '碳面 + 琥珀' },
  { value: 'light', label: '浅色', hint: '奶油卡面' },
  { value: 'system', label: '跟随系统', hint: '随系统明暗自动切换' }
];

const THEMES: Theme[] = ['dark', 'light'];

function isTheme(value: unknown): value is Theme {
  return typeof value === 'string' && (THEMES as string[]).includes(value);
}

function isPreference(value: unknown): value is ThemePreference {
  return value === 'system' || isTheme(value);
}

/** 系统当前偏好。拿不到 matchMedia 时按暗色兜底(产品默认档)。 */
function systemTheme(): Theme {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return 'dark';
  return window.matchMedia(DARK_QUERY).matches ? 'dark' : 'light';
}

function resolve(preference: ThemePreference): Theme {
  return preference === 'system' ? systemTheme() : preference;
}

/** 把解析后的档位落到 <html> 上。 */
export function applyTheme(next: Theme) {
  if (typeof document === 'undefined') return;
  document.documentElement.dataset.theme = next;
}

function readStored(): ThemePreference | null {
  try {
    const value = localStorage.getItem(THEME_KEY);
    return isPreference(value) ? value : null;
  } catch {
    return null;
  }
}

function persist(preference: ThemePreference) {
  try {
    localStorage.setItem(THEME_KEY, preference);
  } catch {
    // 隐私模式等场景下写入失败,仅保留本次会话的选择。
  }
}

let media: MediaQueryList | null = null;

function onSystemChange() {
  if (theme.preference !== 'system') return;
  theme.resolved = systemTheme();
  applyTheme(theme.resolved);
}

/**
 * 从 documentElement 同步初始状态(app.html 防闪烁脚本已经先设好 data-theme)。
 * 在 +page.svelte onMount 调一次;纯 SPA(ssr=false),不会在服务端跑。
 */
export function initTheme() {
  if (typeof document === 'undefined') return;
  // 优先信 localStorage,其次信脚本已经写在 <html> 上的档位。
  const stored = readStored();
  const fromDocument = document.documentElement.dataset.theme;
  const preference: ThemePreference = stored ?? (isTheme(fromDocument) ? fromDocument : 'dark');

  theme.preference = preference;
  theme.resolved = resolve(preference);
  applyTheme(theme.resolved);

  if (typeof window.matchMedia === 'function') {
    media = window.matchMedia(DARK_QUERY);
    // addEventListener 在老 WebKit 不存在;这类环境跟随系统只生效一次,不会崩。
    media.addEventListener?.('change', onSystemChange);
  }
}

export function setThemePreference(preference: ThemePreference) {
  theme.preference = preference;
  theme.resolved = resolve(preference);
  applyTheme(theme.resolved);
  persist(preference);
}
