<script lang="ts">
  // 「接入教程」入口：跳到Projecty网页端内置的公开手册（`/manual/desktop`）。
  //
  // 用系统浏览器打开，不在 agentd 窗口里导航：手册是网页端的公开页，不该把工作台
  // 自己顶掉。`/api/open-url` 的白名单在 `ui.rs::ENTITY_PATH_PREFIXES`（含 `/manual/`）。
  import { api } from '$lib/api/client';
  import { webBase } from '$lib/webopen';
  import { pushError } from '$lib/stores/errors.svelte';
  import Icon from './Icon.svelte';

  type Platform = 'feishu' | 'wecom' | 'dingtalk';

  let { platform }: { platform: Platform } = $props();

  /// 公开手册里三个平台的章节标题（`PublicManualView` 按文本包含匹配滚到对应章节）。
  const HASH: Record<Platform, string> = {
    feishu: '飞书群机器人',
    wecom: '企微群机器人',
    dingtalk: '钉钉群机器人'
  };

  async function openGuide() {
    const url = `${webBase()}/manual/desktop#${encodeURIComponent(HASH[platform])}`;
    try {
      await api.openUrl(url);
    } catch (e) {
      pushError('ui', `打开接入教程失败：${e instanceof Error ? e.message : String(e)}`);
    }
  }
</script>

<button type="button" class="guide" onclick={openGuide} title="在浏览器打开Projecty公开文档">
  <span>接入教程</span>
  <Icon name="external" size={11} />
</button>

<style>
  .guide {
    display: inline-flex;
    align-items: center;
    gap: 3px;
    padding: 0;
    border: 0;
    background: none;
    color: var(--color-primary);
    font: inherit;
    font-size: 11.5px;
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }
  .guide:hover {
    text-decoration: underline;
  }
</style>
