<script lang="ts">
  // 一个可编辑的代码文件（CodeMirror 6，走 `/vendor/codemirror.js` 的 IIFE 包）。
  //
  // 职责**只有**「把 CM 挂到一个 div 上、把改动报给父级、把 ⌘S 转成 onSave」。
  // 高亮 / 撤销重做（⌘Z⌘⇧Z）/ 行高亮 / 括号匹配 / Tab 缩进 / VS Code 那套整行操作
  // 全部来自 `window.CM`（`codemirror-entry.js` 已经配好，照抄旧 page.html 的 `fsMountCm`）。
  import { onDestroy } from 'svelte';
  import { loadCm, type CmApi } from '$lib/cm-loader';
  import { editorMetrics } from '$lib/stores/editor-metrics.svelte';

  let {
    /// 文件名（选语言用：名字 / 扩展名；内容走 `text`）。
    filename = '',
    /// 后端给的 `lang` 标签（`PreviewData.text.lang`）。`.env` / `.gitignore` / `Makefile` 这类
    /// **给不出扩展名**的文件靠它选到专用 mode。
    lang = '',
    /// 初始内容。
    text = '',
    /// 父组件是否认为有未保存改动（挂起时用它决定「复用停下来的正文」还是「以磁盘为准」）。
    dirty = false,
    /// 挂起：销毁 CM 实例、只留宿主 div。右栏 tab 不可见时由父组件打开。
    /// ⚠️ 挂起会丢 undo 历史 ⇒ 父组件只在**没有未保存改动**时挂起。
    suspend = false,
    /// 每次内容变了（去标 dirty）。
    onChange = () => {},
    /// ⌘S / Ctrl+S。
    onSave = () => {}
  }: {
    filename?: string;
    lang?: string;
    text?: string;
    dirty?: boolean;
    suspend?: boolean;
    onChange?: () => void;
    onSave?: () => void;
  } = $props();

  let host = $state<HTMLDivElement | null>(null);
  let cmApi = $state<CmApi | null>(null);
  let view: any = null;
  /// 当前挂着的（filename + text）—— $effect 靠它判「要不要重建」。
  let mountedKey = '';
  /// 挂起时停下来的正文 / 选区 / 滚动位置；恢复时原样接回去。
  let parkedText: string | null = null;
  let parkedSel: { anchor: number; head: number } | null = null;
  let parkedScroll = 0;

  /// 销毁 CM 实例（同时把诊断计数减掉）。宿主 div 留着，恢复时重新挂。
  function destroyView() {
    if (!view) return;
    try {
      view.destroy();
    } catch {
      /* 已销毁 */
    }
    view = null;
    editorMetrics.alive = Math.max(0, editorMetrics.alive - 1);
  }

  /// 进入挂起：先把正文 / 光标 / 滚动位置存下来，再销毁实例。
  function parkView() {
    if (!view) return;
    parkedText = String(view.state.doc.toString());
    const sel = view.state.selection.main;
    parkedSel = { anchor: sel.anchor, head: sel.head };
    parkedScroll = view.scrollDOM.scrollTop;
    destroyView();
    mountedKey = '';
  }

  // CM 这个 IIFE 1MB，一进文件 tab 就拉是浪费 ⇒ **打开第一个可编辑文件时才加载**。
  $effect(() => {
    let alive = true;
    void loadCm().then((m) => {
      if (alive) cmApi = m;
    });
    return () => {
      alive = false;
    };
  });

  // 不可见的文件 tab ⇒ 把 CM 实例收掉（只留宿主 div）。右栏一次开七八个文件时，
  // 真正吃内存的是这些实例；正文 / 光标 / 滚动位置留在内存里，切回来原样接上。
  // ⚠️ 有未保存改动时父组件不挂起（undo 历史不能丢），见 `FilePanel` 的 `suspend`。
  $effect(() => {
    if (suspend) parkView();
  });

  // 文件（filename / text）变了 ⇒ 销毁旧的、挂新的。
  // ⚠️ 只挂「内容跟当前不一样的」—— 用户敲字触发的 onChange **不改 text**（父级不回流），
  //    所以这里不会把用户敲到一半的文档重挂一遍。
  $effect(() => {
    const m = cmApi;
    const el = host;
    if (!m || !el) return;
    if (suspend) return;
    // 有未保存改动 ⇒ 以停下来的那份为准；否则磁盘上的 `text` 才是事实。
    const doc = dirty ? (parkedText ?? text) : text;
    const key = `${filename}\u0000${doc.length}`;
    if (mountedKey === key && view) return;
    const resuming = parkedText !== null || parkedSel !== null || parkedScroll > 0;
    mountedKey = key;
    parkedText = null;

    destroyView();

    const extensions = [
      m.basicSetup,
      m.history(),
      m.keymap.of([
        { key: 'Mod-s', run: () => { onSave(); return true; } },
        // VS Code 习惯的整行操作（自定义键放最前，CodeMirror 按数组顺序先命中先跑）
        { key: 'Mod-x', run: m.cutLine },
        { key: 'Mod-c', run: m.copyLine },
        { key: 'Mod-y', run: m.deleteLine },
        { key: 'Mod-j', run: m.joinLines },
        { key: 'Shift-Mod-d', run: m.copyLineDown },
        { key: 'Shift-Mod-k', run: m.deleteLine },
        m.indentWithTab,
        ...m.defaultKeymap,
        ...m.historyKeymap,
        ...m.searchKeymap
      ]),
      m.langFor(filename, lang),
      m.isDark() ? m.oneDark : [],
      m.EditorView.updateListener.of((u: any) => {
        if (u.docChanged) onChange();
      })
    ];
    view = new m.EditorView({
      state: m.EditorState.create({ doc, extensions }),
      parent: el
    });
    editorMetrics.alive += 1;
    // 从挂起里回来：光标和滚动位置能还原就还原（文档长度可能已经变了，夹一下）。
    if (resuming && parkedSel) {
      const max = view.state.doc.length;
      const anchor = Math.min(Math.max(0, parkedSel.anchor), max);
      const head = Math.min(Math.max(0, parkedSel.head), max);
      view.dispatch({ selection: { anchor, head } });
    }
    if (resuming && parkedScroll > 0) {
      const top = parkedScroll;
      requestAnimationFrame(() => {
        if (view) view.scrollDOM.scrollTop = top;
      });
    }
    parkedSel = null;
    parkedScroll = 0;
    // 父级可能已经点过「跳到某行」了（CM 是异步加载的，那时 view 还不存在）
    applyPendingLine();
  });

  onDestroy(() => {
    destroyView();
  });

  /// 跳到某一行（1 起）：选中整行并滚进视野。
  /// CM 是异步加载的 —— 还没挂好就先记下来，view 建好后自动补上。
  /// ⚠️ 只 dispatch 选区，不碰文档 ⇒ 不会把文件标脏。
  let pendingLine: number | null = null;
  export function revealLine(line: number) {
    if (!Number.isFinite(line) || line < 1) return;
    pendingLine = Math.floor(line);
    applyPendingLine();
  }
  function applyPendingLine() {
    const n = pendingLine;
    if (n === null || !view) return;
    pendingLine = null;
    const doc: any = view.state.doc;
    const ln = doc.line(Math.min(Math.max(1, n), doc.lines));
    view.dispatch({ selection: { anchor: ln.from, head: ln.to }, scrollIntoView: true });
    view.focus();
  }

  /** 当前文档内容（保存时父组件来拿）。挂起时给停下来的那份。 */
  export function getText(): string {
    return view ? String(view.state.doc.toString()) : (parkedText ?? text);
  }

  /// 当前选区的起止行（1 起）+ 原文 —— 文件预览「添加到对话」要用。
  ///
  /// 返回 `null` = 没选中（只有光标）/ 还没挂起来。
  /// ⚠️ 必须走 CM 自己的 `state.selection`：`window.getSelection()` 在 CM 里拿到的是一堆
  ///    contenteditable 碎片，算不出真实行号（换行被拆成多个 div）。
  export function getSelectionLines(): { from: number; to: number; text: string } | null {
    if (!view) return null;
    const sel = view.state.selection.main;
    if (sel.empty) return null;
    const body = String(view.state.sliceDoc(sel.from, sel.to));
    if (!body.trim()) return null;
    return {
      from: view.state.doc.lineAt(sel.from).number,
      to: view.state.doc.lineAt(sel.to).number,
      text: body
    };
  }
</script>

<div class="cm-host pj-selectable" bind:this={host} role="textbox" aria-multiline="true" aria-label="编辑文件内容">
  {#if !cmApi}
    <pre class="cm-fallback">{text}</pre>
  {/if}
</div>

<style>
  .cm-host {
    height: 100%;
    min-height: 0;
    overflow: hidden;
    display: flex;
    flex-direction: column;
  }
  /* CM 自己撑满宿主 */
  .cm-host :global(.cm-editor) {
    height: 100%;
    min-height: 0;
    font-size: 11.5px;
  }
  .cm-host :global(.cm-scroller) {
    font-family: var(--font-mono);
    line-height: 1.55;
    overflow: auto;
  }
  .cm-host :global(.cm-content) {
    padding: 4px 0 20px;
  }
  .cm-host :global(.cm-gutters) {
    background: var(--color-surface-sunken);
    color: var(--color-text-muted);
    border: none;
  }
  .cm-host :global(.cm-activeLine) {
    background: var(--color-hover);
  }
  /* CM 没加载到时兜底（纯只读 pre，至少能看到内容） */
  .cm-fallback {
    margin: 0;
    padding: 4px 10px 20px;
    overflow: auto;
    font-family: var(--font-mono);
    font-size: 11.5px;
    line-height: 1.55;
    color: var(--color-text-secondary);
    white-space: pre;
  }
</style>
