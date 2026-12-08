// 编辑器运行时计数（Svelte 5 runes）。
//
// 只为回答一个问题：右栏开了很多文件 tab 之后，到底有几个 CodeMirror 实例活着。
// `CodeEditor` 在挂 view 时 +1、销毁时 -1；诊断控制台直接读。
// ⚠️ 不是业务状态，别拿它做任何渲染分支。

export const editorMetrics = $state<{ alive: number }>({ alive: 0 });
