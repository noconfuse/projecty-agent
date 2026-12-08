<script lang="ts">
  // 右栏「云端变更」：云端写门阀卡上点「查看」时打开的那一份预览。
  //
  // 这是一次工具调用的**意图**，不是执行结果，也不是后端拉回来的实时数据 ——
  // 卡片自带 preview 载荷（中文操作名 + 参数表 + 批量清单），点开只把它塞进右栏 tab。
  // 同一个 tab 复用：再点另一张卡的「查看」就地换内容，不堆一溜 tab。
  import type { CloudWritePreview } from '$lib/api/client';
  import Empty from './Empty.svelte';
  // 富文本字段（评论 / 文档正文 / 任务描述）走项目统一的 markdown 内核 ——
  // 跟 wiki 正文、附件预览同一份规则，不在这里另起一套 marked 配置（2026-11-25）。
  import { Marked } from 'marked';
  import hljs from 'highlight.js/lib/common';
  import DOMPurify from 'dompurify';
  import {
    makeRenderers,
    makeHighlighter,
    SANITIZE_CONFIG
  } from '$lib/wiki-render/core';
  import { webBase } from '$lib/webopen';

  let { payload = '', active = true }: { payload?: string; active?: boolean } = $props();

  const preview = $derived.by(() => {
    void active;
    if (!payload) return null;
    try {
      return JSON.parse(payload) as CloudWritePreview;
    } catch {
      return null;
    }
  });

  function value(v: unknown): string {
    if (v === null || v === undefined || v === '') return '（空）';
    if (typeof v === 'boolean') return v ? '是' : '否';
    if (typeof v === 'object') return JSON.stringify(v);
    return String(v);
  }

  type Row = { label: string; value: string; raw?: string; markdown: boolean };

  /** 后端两条路径（内置助手 / 外部 MCP companion）产出同一形状，界面只渲染：
   *  字段中文标签 + 人话值；UUID 已换成名字、ISO 已转本地时间，原值留 `raw` 悬停可查。
   *  `markdown` 由后端按字段名标记（body / description / comment），前端不猜。 */
  const rows = $derived.by((): Row[] =>
    (preview?.fields ?? []).map((f) => ({
      label: f.label,
      value: value(f.value),
      raw: f.raw,
      markdown: f.markdown === true,
    }))
  );

  // 唯一的 markdown 管线：渲染规则来自共享内核，只注入桌面端差异（webBase / 外链）。
  const md = new Marked();
  md.use({
    renderer: makeRenderers({
      highlight: makeHighlighter(hljs),
      resolveHref: (href) => (href.startsWith('/') ? `${webBase()}${href}` : href),
      externalLinkTarget: true
    })
  });
  function markdownHtml(text: string): string {
    return DOMPurify.sanitize(String(md.parse(text)), SANITIZE_CONFIG);
  }
</script>

<div class="cc">
  {#if !preview}
    <Empty
      icon="globe"
      text="没有可看的云端变更"
      note="在云端写门阀卡上点「查看」，这次准备写入什么会显示在这里。"
    />
  {:else}
    <div class="cc-inner">
      <div class="cc-op">{preview.operation}</div>
      {#if rows.length > 0}
        <div class="cc-block">
          <div class="cc-cap">本次参数</div>
          <div class="cc-fields">
            {#each rows as row}
              {#if row.markdown}
                <!-- 富文本单独占整行：表格 / 代码块需要宽度，塞在 84px 标签右边会被挤变形。 -->
                <div class="cc-row cc-row-md">
                  <span class="cc-k">{row.label}</span>
                  <div class="cc-md" title={row.raw ? `原值：${row.raw}` : undefined}>
                    {@html markdownHtml(row.value)}
                  </div>
                </div>
              {:else}
                <div class="cc-row">
                  <span class="cc-k">{row.label}</span>
                  <span class="cc-v" title={row.raw ? `原值：${row.raw}` : undefined}>{row.value}</span>
                </div>
              {/if}
            {/each}
          </div>
        </div>
      {/if}
      {#if preview.items && preview.items.length > 0}
        <div class="cc-block">
          <div class="cc-cap">将创建 {preview.items.length} 项</div>
          <div class="cc-items">
            {#each preview.items as item, i}
              <div class="cc-item">
                <span class="cc-idx">{String(i + 1).padStart(2, '0')}</span>
                <span class="cc-title">{item.title || '（未命名任务）'}</span>
                <span class="cc-meta">负责人：{item.assignee || '未指定'}</span>
                {#if item.depends_on && item.depends_on > 0}
                  <span class="cc-meta">前置 {item.depends_on} 条</span>
                {/if}
              </div>
            {/each}
          </div>
        </div>
      {/if}
    </div>
  {/if}
</div>

<style>
  .cc {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    background: var(--color-bg);
  }
  .cc-inner {
    flex: 1;
    min-height: 0;
    padding: 12px 14px 20px;
    overflow-y: auto;
  }
  .cc-op {
    padding-bottom: 10px;
    border-bottom: 1px solid var(--color-border-weak);
    font-size: 13px;
    font-weight: 500;
    color: var(--color-text);
  }
  .cc-block { margin-top: 14px; }
  .cc-cap {
    margin-bottom: 6px;
    font-size: 11px;
    color: var(--color-text-muted);
  }
  .cc-fields {
    display: flex;
    flex-direction: column;
  }
  .cc-row {
    display: grid;
    grid-template-columns: 84px 1fr;
    gap: 10px;
    padding: 6px 0;
    border-bottom: 0.5px solid var(--color-border-weak);
    font-size: 11.5px;
  }
  .cc-k { color: var(--color-text-muted); }
  .cc-v {
    color: var(--color-text);
    word-break: break-word;
    white-space: pre-wrap;
  }
  /* 富文本值（后端标 markdown 的字段）：用共享内核渲染，样式只做紧凑化 ——
     这是变更预览不是文档页，标题 / 表格 / 代码都要比 wiki 正文收一档。 */
  .cc-row-md {
    display: block;
    padding: 8px 0 10px;
  }
  .cc-row-md .cc-k {
    display: block;
    margin-bottom: 5px;
  }
  .cc-md {
    color: var(--color-text);
    font-size: 11.5px;
    line-height: 1.6;
    word-break: break-word;
    overflow-wrap: anywhere;
  }
  .cc-md :global(h1),
  .cc-md :global(h2),
  .cc-md :global(h3),
  .cc-md :global(h4) {
    margin: 10px 0 5px;
    font-size: 12px;
    font-weight: 500;
    color: var(--color-text);
  }
  .cc-md :global(h1:first-child),
  .cc-md :global(h2:first-child),
  .cc-md :global(h3:first-child),
  .cc-md :global(h4:first-child) {
    margin-top: 0;
  }
  .cc-md :global(p) {
    margin: 5px 0;
  }
  .cc-md :global(ul),
  .cc-md :global(ol) {
    margin: 5px 0;
    padding-left: 20px;
  }
  .cc-md :global(li) {
    margin: 2px 0;
  }
  .cc-md :global(table) {
    width: 100%;
    margin: 8px 0;
    border-collapse: collapse;
    font-size: 11px;
  }
  .cc-md :global(th),
  .cc-md :global(td) {
    border: 0.5px solid var(--color-border-weak);
    padding: 4px 7px;
    text-align: left;
    vertical-align: top;
  }
  .cc-md :global(th) {
    background: var(--color-surface-sunken);
    font-weight: 500;
    color: var(--color-text-secondary);
  }
  .cc-md :global(code) {
    font-family: var(--font-mono);
    font-size: 11px;
    padding: 1px 3px;
    border-radius: 3px;
    background: var(--color-surface-sunken);
  }
  .cc-md :global(pre) {
    margin: 8px 0;
    padding: 8px;
    overflow-x: auto;
    border: 0.5px solid var(--color-border-weak);
    border-radius: var(--radius-sm);
    background: var(--color-surface-sunken);
  }
  .cc-md :global(pre code) {
    padding: 0;
    background: none;
  }
  .cc-md :global(a) {
    color: var(--color-primary);
  }
  .cc-md :global(hr) {
    margin: 8px 0;
    border: 0;
    border-top: 0.5px solid var(--color-border-weak);
  }
  .cc-items {
    display: flex;
    flex-direction: column;
    gap: 5px;
  }
  .cc-item {
    display: grid;
    grid-template-columns: 22px 1fr auto auto;
    align-items: center;
    gap: 7px;
    padding: 7px 8px;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-sm);
    background: var(--color-surface-sunken);
    font-size: 11.5px;
  }
  .cc-idx { color: var(--color-text-faint); }
  .cc-title {
    color: var(--color-text);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .cc-meta { color: var(--color-text-muted); font-size: 11px; }
</style>
