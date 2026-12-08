<script lang="ts">
  // MCP 服务的**配置弹窗**：编辑区用官方 mcp.json 形态（`mcpServers` 下每个 key 一条），
  // 保存时转成后端 `assistant.mcp_servers` 数组（每条带 name）。
  //
  // 为什么用官方格式（2026-11-16 用户拍板）：各 MCP server 的官方文档给的就是
  // `{"mcpServers": {"名字": {...}}}`，Claude Code / Cursor / WorkBuddy 全让你粘这段。
  // 让用户对着自己粘进来的东西改，而不是逼他把官方配置翻译成我们内部的数组。
  //
  // 编辑区接受三种输入：官方全文 / mcpServers 的 map / 旧数组；输出一律是数组。
  // 保存走 `PUT /api/config` **整份**替换；关掉弹窗后由调用方触发探测（热重载）。
  import { cfg } from '$lib/stores/app.svelte';
  import { api } from '$lib/api/client';
  import type { McpServerSettings } from '$lib/api/client';
  import Icon from '$lib/components/Icon.svelte';

  // editIndex = null（顶部/空态入口）⇒ 整份编辑；传 index（某张卡片的配置按钮）⇒ 只改这一条。
  let {
    onclose,
    onsaved,
    editIndex = null
  }: { onclose: () => void; onsaved?: () => void; editIndex?: number | null } = $props();

  const clone = <T,>(v: T): T => JSON.parse(JSON.stringify(v)) as T;

  const PLACEHOLDER = `{
  "mcpServers": {
    "exa": {
      "command": "npx",
      "args": ["-y", "exa-mcp-server"],
      "env": { "EXA_API_KEY": "..." }
    },
    "remote": { "url": "https://mcp.example.com/sse" }
  }
}`;

  type One = McpServerSettings;

  /// 后端数组 → 官方形态给用户看：name 提到 key，其余字段原样留下。
  function toEditorText(list: One[]): string {
    const map: Record<string, unknown> = {};
    for (const s of list) {
      const { name, ...rest } = s;
      const key = name?.trim() || s.url || s.command || '未命名';
      map[key] = rest;
    }
    return JSON.stringify({ mcpServers: map }, null, 2);
  }

  const all = (cfg.data?.assistant?.mcp_servers ?? []) as One[];
  const one = editIndex !== null ? all[editIndex] : undefined;
  /// 单条编辑：编辑区只放这一条（仍用官方 mcpServers 形态，key 就是它的 name）。
  let draft = $state(toEditorText(one ? [one] : all));
  let err = $state('');
  let busy = $state(false);

  /// 解析编辑区：成功返回数组，失败返回错误文案。
  function parse(text: string): One[] | string {
    let obj: unknown;
    try {
      obj = JSON.parse(text);
    } catch (e) {
      return e instanceof Error ? e.message : 'JSON 解析失败';
    }

    let list: One[];
    if (Array.isArray(obj)) {
      // 兼容旧数组（我们自己保存过的格式）。
      list = obj as One[];
    } else if (obj && typeof obj === 'object') {
      const root = obj as Record<string, unknown>;
      const map = (root.mcpServers ?? root) as Record<string, unknown> | null;
      if (!map || typeof map !== 'object' || Array.isArray(map)) {
        return '得是 { "mcpServers": { "名字": {...} } } 这样的对象';
      }
      list = Object.entries(map)
        .filter(([, v]) => !!v && typeof v === 'object' && !Array.isArray(v))
        .map(([name, v]) => ({ ...(v as object), name }) as One);
    } else {
      return '得是一个 JSON 对象';
    }

    for (let i = 0; i < list.length; i++) {
      const one = list[i];
      const label = one.name?.trim() || `第 ${i + 1} 条`;
      const hasCmd = typeof one.command === 'string' && one.command.trim().length > 0;
      const hasUrl = typeof one.url === 'string' && one.url.trim().length > 0;
      if (!hasCmd && !hasUrl) return `${label}既没填 command 也没填 url`;
      if (hasCmd && hasUrl) return `${label}同时填了 command 和 url（只能二选一）`;
    }
    return list;
  }

  async function save() {
    if (!cfg.data) return;
    const parsed = parse(draft);
    if (typeof parsed === 'string') {
      err = parsed;
      return;
    }
    err = '';
    busy = true;
    const body = clone(cfg.data);
    if (editIndex !== null) {
      // 单条编辑：只替换这一条，其余原样（含 name / disabled 都由编辑区带回）。
      const next = [...(body.assistant.mcp_servers ?? [])];
      next[editIndex] = parsed[0];
      body.assistant.mcp_servers = next;
    } else {
      body.assistant.mcp_servers = parsed;
    }
    try {
      await api.putConfig(body);
      cfg.data = body;
      onsaved?.();
      onclose();
    } catch (e) {
      err = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
    }
  }
</script>

<div
  class="backdrop"
  role="presentation"
  onclick={(e) => {
    if (e.target === e.currentTarget) onclose();
  }}
>
  <div class="modal pj-in-modal" role="dialog" aria-modal="true" aria-labelledby="mcp-server-title">
    <div class="modal-head">
      <h2 id="mcp-server-title">
        {editIndex !== null
          ? `配置 · ${one?.name?.trim() || one?.url || one?.command || '未命名'}`
          : 'MCP 服务配置'}
      </h2>
      <button class="close" onclick={onclose} aria-label="关闭">
        <Icon name="close" size={15} />
      </button>
    </div>

    <div class="modal-body">
      <textarea
        aria-label="MCP 服务配置 JSON"
        placeholder={PLACEHOLDER}
        bind:value={draft}
        disabled={busy}
        spellcheck="false"
        autocapitalize="off"
        aria-invalid={!!err}
        oninput={() => (err = '')}
      ></textarea>
      {#if err}<div class="err" role="alert">{err}</div>{/if}
    </div>

    <div class="modal-foot">
      <span class="foot-sp"></span>
      <button type="button" class="dlg-btn" onclick={onclose}>取消</button>
      <button type="button" class="dlg-btn primary" onclick={() => void save()} disabled={busy}>
        {busy ? '保存中…' : '保存并检测'}
      </button>
    </div>
  </div>
</div>

<style>
  .backdrop {
    position: fixed;
    inset: 0;
    z-index: 1000;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 24px;
    background: var(--color-scrim);
  }
  .modal {
    display: flex;
    flex-direction: column;
    width: 100%;
    max-width: 620px;
    max-height: calc(100vh - 48px);
    border: 1px solid var(--color-border);
    border-radius: var(--radius-lg);
    background: var(--color-surface);
    box-shadow: var(--shadow-modal);
  }
  .modal-head {
    flex: none;
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 14px 18px;
    border-bottom: 1px solid var(--color-border-weak);
  }
  .modal-head h2 {
    margin: 0;
    font-size: 14.5px;
    font-weight: 600;
    color: var(--color-text);
  }
  .close {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 26px;
    height: 26px;
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--color-text-muted);
    cursor: pointer;
  }
  .close:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .modal-body {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    padding: 18px;
  }
  textarea {
    display: block;
    box-sizing: border-box;
    width: 100%;
    min-height: 320px;
    resize: vertical;
    padding: 10px 12px;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-md);
    outline: none;
    background: var(--color-surface-sunken);
    color: var(--color-text);
    font-family: var(--font-mono);
    font-size: 12px;
    line-height: 1.65;
    tab-size: 2;
  }
  textarea::placeholder {
    color: var(--color-text-faint);
    line-height: 1.65;
  }
  textarea:focus {
    border-color: var(--color-primary);
  }
  textarea[aria-invalid='true'] {
    border-color: var(--color-danger);
  }
  .err {
    margin: 8px 0 0;
    font-size: 11.5px;
    line-height: 1.6;
    color: var(--color-danger);
    word-break: break-word;
  }
  .modal-foot {
    flex: none;
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 14px 18px;
    border-top: 1px solid var(--color-border-weak);
  }
  .foot-sp {
    flex: 1;
  }
</style>
