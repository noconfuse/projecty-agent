// CodeMirror（挂 `window.CM` 的 IIFE 包）的**懒加载器**。
//
// 后端 `ui.rs` 的 `/vendor/codemirror.js` 就是旧 `page.html` 用的那一份
// （esbuild 打的 IIFE，全部导出挂 `window.CM`，含 `langFor` / `isDark` / `cutLine` 等）。
// ui-app 的文件编辑器直接复用它 —— 不往 npm 依赖里再塞一份 1MB 的 CodeMirror。
//
// ⚠️ **只在真的打开「能编辑的文件」时才加载**（文件 tab 日常是树，一进来就拉 1MB 是浪费）。

export interface CmApi {
  EditorView: any;
  EditorState: any;
  basicSetup: any;
  keymap: { of: (v: any) => any };
  history: () => any;
  defaultKeymap: any[];
  historyKeymap: any[];
  searchKeymap: any[];
  indentWithTab: any;
  cutLine: (v: any) => boolean;
  copyLine: (v: any) => boolean;
  joinLines: (v: any) => boolean;
  deleteLine: (v: any) => boolean;
  copyLineDown: (v: any) => boolean;
  langFor: (filename: string, tag?: string) => any;
  isDark: () => boolean;
  oneDark: any;
}

declare global {
  interface Window {
    CM?: CmApi;
  }
}

let pending: Promise<CmApi | null> | null = null;

/** 拉 `/vendor/codemirror.js`（幂等 —— 已挂 window.CM 就直接返回，正在拉就等同一个 Promise）。 */
export function loadCm(): Promise<CmApi | null> {
  if (typeof window === 'undefined') return Promise.resolve(null);
  if (window.CM?.EditorView) return Promise.resolve(window.CM);
  if (pending) return pending;
  pending = new Promise<CmApi | null>((resolve) => {
    const s = document.createElement('script');
    s.src = '/vendor/codemirror.js';
    s.onload = () => resolve(window.CM ?? null);
    s.onerror = () => {
      pending = null;
      resolve(null);
    };
    document.head.appendChild(s);
  });
  return pending;
}
