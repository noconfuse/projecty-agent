<script lang="ts">
  // 机器人配置**弹窗**（飞书 / 企微 / 钉钉共用这一份）：点 hub 里的卡片或「新建 xx 机器人」弹出。
  //
  // 三家差异全在 `$lib/stores/bot-platforms.ts` 那张描述符表里（字段名、文案、排版、
  // robotCode、飞书 Host、群名能不能手填、选群走发现还是走 REST），这里只有一份流程：
  // 草稿 → 校验 → 白名单写回 → 保存即热加载。
  //
  // 保存口径：**显式点「保存」**——每次落盘都触发后端热加载（abort 重 spawn 事件长连接），
  // 打字途中自动存 = 连接反复重起。
  // 身份**创建时锁定**（= 当时工作台的激活身份），表单里只读展示；想换身份 = 新建机器人。
  import { onMount, onDestroy } from 'svelte';
  import { activeConnection, cfg } from '$lib/stores/app.svelte';
  import {
    backToBotList,
    botSel,
    botStatus,
    botStatusKey,
    imSt,
    persistPlatformBots,
    type BotPlatform
  } from '$lib/stores/bots.svelte';
  import { platformDesc, type AnyBotSettings } from '$lib/stores/bot-platforms';
  import {
    api,
    type DingtalkSettings,
    type FeishuSettings,
    type ImChat,
    type ImProject,
    type WecomSettings
  } from '$lib/api/client';
  import { toast } from '$lib/toast.svelte';
  import Icon from '$lib/components/Icon.svelte';
  import Dropdown from '$lib/components/Dropdown.svelte';
  import PasswordInput from '$lib/components/PasswordInput.svelte';
  import ClientSelect from '$lib/components/ClientSelect.svelte';
  import ModelSelect from '$lib/components/ModelSelect.svelte';
  import AccessSelect from '$lib/components/AccessSelect.svelte';
  import BotGuideLink from '$lib/components/BotGuideLink.svelte';
  import DiscoverChatModal from '$lib/components/bot/DiscoverChatModal.svelte';

  // 面板渲染的这张草稿同时具备三家的字段（全可选），字段名由描述符挑 ——
  // 交叉类型让 `draft[desc.idField]` 这种「按描述符取字段」写法有类型。
  type DraftBot = WecomSettings & DingtalkSettings & FeishuSettings;

  function clone<T>(v: T): T {
    return JSON.parse(JSON.stringify(v)) as T;
  }

  const desc = $derived(platformDesc(botSel.platform));
  const isDiscover = $derived(desc.chatPicker === 'discover');

  // ── 编辑中的机器人副本（点「保存」才落盘）──
  let draft = $state<DraftBot | null>(null);
  let saveErr = $state('');
  let saveBusy = $state(false);

  // 选中切换 ⇒ 重拷一份。编辑途中 cfg 变化（别处的保存）不打断手头草稿。
  let editKey = '';
  $effect(() => {
    const key = `${botSel.platform}|${botSel.creating ? '__new__' : (botSel.appId ?? '')}`;
    if (key === editKey) return;
    editKey = key;
    saveErr = '';
    if (botSel.creating) {
      // 创建时锁定身份 = 当前工作台激活连接；权限默认档
      draft = desc.blank(activeConnection.name ?? '') as unknown as DraftBot;
    } else {
      const b = desc.list().find((x) => desc.idOf(x) === botSel.appId);
      draft = b ? (clone(b) as unknown as DraftBot) : null;
    }
  });

  // ── 凭证区排版：描述符给「一行哪些字段」，`model` 只在跑内置助手时出现 ──
  const isAssistant = $derived((draft?.client || 'assistant') === 'assistant');
  const formRows = $derived.by(() =>
    desc.rows
      .map((row) => row.filter((f) => f !== 'model' || isAssistant))
      .filter((row) => row.length > 0)
  );

  const dispName = $derived(
    botSel.creating
      ? desc.labels.createTitle
      : (draft?.name?.trim() || (draft ? desc.idOf(draft as AnyBotSettings) : '') || '未命名机器人')
  );

  // 状态认的是**已保存的那台**（编辑中的 id 改了不代表连接跟着改）。
  const statusKey = $derived(botSel.appId ? botStatusKey(botSel.platform, botSel.appId) : '');
  const st = $derived.by(() =>
    botSel.creating || !draft
      ? { tone: 'off' as const, text: '', short: '' }
      : botStatus({ enabled: draft.enabled !== false, id: botSel.appId ?? '', statusKey })
  );

  // ── 群绑定的下拉数据源 ──
  // 项目 = 锁定身份下可见的项目（三家同一份）；群 = 发现弹窗里被动攒下的 seen_chats，
  // 或飞书那种有列群接口、直接下拉选的（`chatPicker` 决定走哪条）。
  let projects = $state<ImProject[]>([]);
  let projectsErr = $state('');
  let projectsBusy = $state(false);

  async function loadProjects() {
    const conn = draft?.connection?.trim() ?? '';
    if (!conn || projectsBusy) return;
    projectsBusy = true;
    try {
      const r = await api.imProjects(conn);
      if (r.ok === false) {
        projects = [];
        projectsErr = r.error ?? '拉项目列表失败';
      } else {
        projects = r.projects ?? [];
        projectsErr = '';
      }
    } catch (e) {
      projects = [];
      projectsErr = e instanceof Error ? e.message : String(e);
    } finally {
      projectsBusy = false;
    }
  }

  // 身份锁定 ⇒ 选中切换（draft 换人）时拉一次项目列表。
  // ⚠️ loadProjects 必须丢进 setTimeout：直接 `void` 调的话它同步段读的 `projectsBusy`
  //    会被 $effect 收成依赖 ⇒ busy 一翻又触发自己（死循环）。
  $effect(() => {
    const conn = draft?.connection ?? '';
    projects = [];
    projectsErr = '';
    if (!conn) return;
    const t = setTimeout(() => void loadProjects(), 0);
    return () => clearTimeout(t);
  });

  // ── 另一种选群：飞书有「列群」REST，下拉直接选（企微/钉钉没有这个接口，只能被动发现）──
  // 群列表吃**表单值** —— App ID/Secret 改了还没保存也能拉。
  let chats = $state<ImChat[]>([]);
  let chatsErr = $state('');
  let chatsBusy = $state(false);

  async function loadChats(host: string) {
    const appId = (draft?.app_id ?? '').trim();
    const secret = (draft?.app_secret ?? '').trim();
    if (!appId || !secret || chatsBusy) return;
    chatsBusy = true;
    try {
      const r = await api.imChats(appId, secret, host);
      if (r.ok === false) {
        chats = [];
        chatsErr = r.error ?? '拉群列表失败';
      } else {
        chats = r.chats ?? [];
        chatsErr = '';
      }
    } catch (e) {
      chats = [];
      chatsErr = e instanceof Error ? e.message : String(e);
    } finally {
      chatsBusy = false;
    }
  }

  // 凭证填全 ⇒ 自动拉一次（打字 debounce 400ms，别每敲一个字符发一次请求）。
  // ⚠️ 同 loadProjects：调用丢进 setTimeout，否则同步段读的 `chatsBusy` 会被 $effect
  //    收成依赖 ⇒ busy 一翻又触发自己（死循环）。
  $effect(() => {
    if (desc.chatPicker !== 'rest') return;
    const a = (draft?.app_id ?? '').trim();
    const s = (draft?.app_secret ?? '').trim();
    const host = (draft?.host ?? '').trim();
    if (!a || !s) {
      chats = [];
      chatsErr = '';
      return;
    }
    const t = setTimeout(() => void loadChats(host), 400);
    return () => clearTimeout(t);
  });

  const chatOpts = $derived(
    chats.map((c) => ({ value: c.chat_id, label: c.name || c.chat_id, hint: c.name ? c.chat_id : '' }))
  );
  const chatEmpty = $derived(
    !(draft?.app_id?.trim() && draft?.app_secret?.trim())
      ? '先填 App ID 和 App Secret'
      : chatsBusy
        ? '拉取中…'
        : chatsErr || '机器人还不在任何群里（把它拉进群再来）'
  );
  const chatEmptyIcon = $derived(
    !(draft?.app_id?.trim() && draft?.app_secret?.trim())
      ? 'settings'
      : chatsBusy
        ? 'refresh'
        : chatsErr
          ? 'alert'
          : 'chat'
  );

  const seenChats = $derived(
    !botSel.creating && statusKey ? (imSt.data?.bots[statusKey]?.seen_chats ?? []) : []
  );
  const boundIds = $derived((draft?.group ?? []).map((g) => g.chat_id.trim()));
  const projOpts = $derived(
    projects.map((p) => ({ value: p.key, label: p.name || p.key, hint: p.name ? p.key : '' }))
  );
  const projEmpty = $derived(projectsBusy ? '拉取中…' : projectsErr || '这个身份下没有可见的项目');
  const projEmptyIcon = $derived(projectsBusy ? 'refresh' : projectsErr ? 'alert' : 'folder');

  // ── 「发现群」弹窗（企微 / 钉钉：两家都没有列群 REST）──
  // 轮询、超时、删群都在 `DiscoverChatModal` 里；这儿只知道「为哪一行开的」和「回填给谁」。
  let discoverIdx = $state<number | null>(null);
  let freshId = $state(''); // 回填成功且是新发现的那一行挂「刚刚发现」标（认群用）

  function startDiscover(i: number) {
    discoverIdx = i;
  }
  function stopDiscover() {
    discoverIdx = null;
  }
  function confirmDiscover(id: string, fresh: boolean) {
    const row = discoverIdx !== null ? draft?.group?.[discoverIdx] : undefined;
    if (row) {
      row.chat_id = id;
      if (fresh && desc.rowFreshBadge) freshId = id;
    }
    stopDiscover();
  }
  // 弹窗里删掉的恰好是本行已绑定的群 ⇒ 这条绑定一起松开。
  function clearBoundRow(id: string) {
    const row = discoverIdx !== null ? draft?.group?.[discoverIdx] : undefined;
    if (row && row.chat_id.trim() === id) row.chat_id = '';
  }

  onDestroy(stopDiscover);

  function addGroup() {
    if (!draft) return;
    draft.group = [...(draft.group ?? []), { chat_id: '', project_id: '' }];
  }
  function removeGroup(i: number) {
    draft?.group?.splice(i, 1);
  }

  // ── 保存 ──
  async function save() {
    if (!draft || saveBusy) return;
    saveErr = '';
    const id = (draft[desc.idField] ?? '').trim();
    const secret = (draft[desc.secretField] ?? '').trim();
    if (!id || !secret) {
      saveErr = desc.labels.bothRequired;
      return;
    }
    if (!(draft.connection ?? '').trim()) {
      saveErr = '缺员工：机器人得挂在一位员工名下，新建时会锁定为当前员工。';
      return;
    }
    // 半条绑定（只选了群或只选了项目）不落盘 —— 跟飞书面板同一口径
    // ⚠️ `name` 必须原样带回去 —— 这里是逐字段重建，漏一个就是
    //    保存一次把已记下的群名全清掉（钉钉的 `conversationTitle` 白攒了）。
    const groups = (draft.group ?? [])
      .filter((g) => g.chat_id.trim() && g.project_id)
      .map((g) => ({
        chat_id: g.chat_id.trim(),
        project_id: g.project_id,
        name: (g.name ?? '').trim()
      }));
    const bot: DraftBot = {
      ...draft,
      enabled: draft.enabled !== false,
      name: (draft.name ?? '').trim(),
      connection: (draft.connection ?? '').trim(),
      group: groups
    };
    bot[desc.idField] = id;
    bot[desc.secretField] = secret;
    // robotCode：留空 = 字段整个不带，后端回落 client_id（非场景群自建机器人）。
    if (desc.robotCode) {
      const robotCode = (bot.robot_code ?? '').trim();
      if (robotCode) bot.robot_code = robotCode;
      else delete bot.robot_code;
    }
    // host 同理：留空 = 不写这个字段，后端按官方域名走。空串写进去会被当成域名。
    if (desc.hostField) {
      const host = (bot.host ?? '').trim();
      if (host) bot.host = host;
      else delete bot.host;
    }
    // 执行客户端：空 = 内置助手（后端 None），不写冗余字段
    const client = (draft.client ?? '').trim();
    if (client && client !== 'assistant') bot.client = client;
    else delete bot.client;
    // 模型：**provider + model 成对落**（2026-10-24：产品上没有「默认模型」，存的是具体那条）。
    const provider = (draft.provider ?? '').trim();
    const model = (draft.model ?? '').trim();
    if (provider && model) {
      bot.provider = provider;
      bot.model = model;
    } else {
      delete bot.provider;
      delete bot.model;
    }
    // 权限档（2026-10-23：三种自动化都可配）。语义同飞书侧，三家不许有差异。
    bot.access = (draft.access ?? 'workdir_write') as NonNullable<DraftBot['access']>;

    const platform = botSel.platform as BotPlatform;
    const list = [...desc.list()];
    if (botSel.creating) {
      if (list.some((x) => desc.idOf(x) === id)) {
        saveErr = desc.labels.dup;
        return;
      }
      list.push(bot);
    } else {
      const idx = list.findIndex((x) => desc.idOf(x) === botSel.appId);
      if (idx < 0) {
        saveErr = '配置里找不到这个机器人了，可能刚在别处被删。';
        return;
      }
      list[idx] = bot;
    }
    saveBusy = true;
    try {
      await persistPlatformBots(platform, list);
      toast('ok', '已保存，员工配置即时生效');
      // 保存成功就直接关掉弹窗、回到卡片列表（2026-10-22 用户）
      backToBotList();
    } catch (e) {
      saveErr = e instanceof Error ? e.message : String(e);
    } finally {
      saveBusy = false;
    }
  }

  // Esc：发现弹窗开着只关它，否则关整个配置弹窗（监听器随组件销毁）
  function onKey(e: KeyboardEvent) {
    if (e.key !== 'Escape') return;
    if (discoverIdx !== null) {
      stopDiscover();
      return;
    }
    backToBotList();
  }
  onMount(() => {
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  });
</script>

{#if draft}
  <div
    class="mask pj-in-fade"
    role="presentation"
    onclick={(e) => {
      if (e.target === e.currentTarget) backToBotList();
    }}
  >
    <div class="card pj-in-modal" role="dialog" aria-modal="true" aria-label={desc.labels.dialogAria}>
      <div class="head">
        <strong>{dispName}</strong>
        {#if !botSel.creating}
          <span class="bp-st" class:bad={st.tone === 'bad'} title={st.text}>
            <span class="bp-dot" class:on={st.tone === 'on'} class:mid={st.tone === 'mid'} class:bad={st.tone === 'bad'}></span>
            {st.text}
          </span>
        {/if}
        <span class="spacer"></span>
        <button class="ghost" onclick={backToBotList} title="关闭" aria-label="关闭">
          <Icon name="close" size={15} />
        </button>
      </div>

      <div class="bp-body">
        <!-- 凭证与身份 -->
        <div class="bp-sec">
          <h5 class="bp-h">
            <span>凭证与身份</span>
            <BotGuideLink platform={botSel.platform} />
          </h5>
          <!-- 启用开关不在这儿（2026-10-22 用户）：归卡片右上角，弹窗里只配凭证 -->
          {#each formRows as row (row.join('+'))}
            <div class="fld-row" class:one={row.length === 1}>
              {#each row as f (f)}
                {#if f === 'id'}
                  <label class="fld">
                    <span>{desc.labels.idField}</span>
                    <input autocapitalize="off" autocorrect="off"
                      bind:value={draft[desc.idField]}
                      placeholder={desc.labels.idPlaceholder}
                      spellcheck="false"
                    />
                  </label>
                {:else if f === 'secret'}
                  <div class="fld">
                    <span>{desc.labels.secretField}</span>
                    <PasswordInput
                      bind:value={draft[desc.secretField]}
                      label={desc.labels.secretField}
                      placeholder={desc.labels.secretPlaceholder}
                    />
                  </div>
                {:else if f === 'robot_code' && desc.robotCode}
                  <div class="fld">
                    <span>{desc.robotCode.label}</span>
                    <input autocapitalize="off" autocorrect="off" bind:value={draft.robot_code} placeholder={desc.robotCode.placeholder} spellcheck="false" />
                  </div>
                {:else if f === 'connection'}
                  <div class="fld">
                    <span>身份</span>
                    <div class="bp-lock">
                      <Icon name="shield" size={13} />
                      <span class="bp-lock-name">{draft.connection || '（未指定）'}</span>
                    </div>
                  </div>
                {:else if f === 'client'}
                  <div class="fld">
                    <span>执行客户端</span>
                    <!-- 语义同飞书侧（三家不许有差异）：真值在这儿，每轮同步进这个群那条会话。 -->
                    <ClientSelect
                      value={draft.client || 'assistant'}
                      onchange={(id) => (draft!.client = id === 'assistant' ? '' : id)}
                    />
                  </div>
                {:else if f === 'model'}
                  <div class="fld">
                    <span>模型</span>
                    <ModelSelect
                      provider={draft.provider ?? ''}
                      model={draft.model ?? ''}
                      onchange={(p, m) => {
                        if (draft) {
                          draft.provider = p;
                          draft.model = m;
                        }
                      }}
                    />
                  </div>
                {:else if f === 'access'}
                  <div class="fld">
                    <span>权限</span>
                    <!-- 三档口径见 `AccessSelect`；描述性小字按 2026-10-24 用户要求去掉。 -->
                    <AccessSelect value={draft.access ?? 'workdir_write'} onchange={(v) => (draft!.access = v)} />
                  </div>
                {/if}
              {/each}
            </div>
          {/each}
          <!-- 私有化部署才要的非常规项（只有飞书有 host），收进「高级」默认不展开 -->
          {#if desc.hostField}
            <details class="adv">
              <summary>高级</summary>
              <label class="fld">
                <span>{desc.hostField.label}</span>
                <input autocapitalize="off" autocorrect="off" bind:value={draft.host} placeholder={desc.hostField.placeholder} spellcheck="false" />
              </label>
            </details>
          {/if}
        </div>

        <!-- 群绑定 -->
        <div class="bp-sec">
          <h5>群绑定</h5>
          {#each draft.group ?? [] as g, i (i)}
            <div class="bp-grp">
              <div class="bp-grp-row">
                {#if isDiscover}
                  <!-- 只读展示：点框不弹窗，只有点放大镜才开「发现群」弹窗 -->
                  <div class="bp-chat" class:empty={!g.chat_id}>
                    <span class="bp-chat-id">{g.chat_id || '选群'}</span>
                    <button
                      class="bp-mag"
                      disabled={botSel.creating}
                      title={botSel.creating
                        ? '先保存并连上机器人，再来发现群'
                        : '发现群：机器人见过的群都在弹窗里，新群 @ 它一句就会出现'}
                      aria-label="发现群"
                      onclick={() => startDiscover(i)}
                    >
                      <Icon name="search" size={13} />
                    </button>
                  </div>
                  {#if g.chat_id && g.chat_id === freshId}
                    <span class="bp-fresh">刚刚发现</span>
                  {/if}
                {:else}
                  <!-- 这一家有「列群」接口：群名直接来自平台，选了就是它 -->
                  <Dropdown
                    class="grow"
                    value={g.chat_id}
                    options={chatOpts}
                    placeholder="选群"
                    emptyText={chatEmpty}
                    emptyIcon={chatEmptyIcon}
                    onpick={(v) => (g.chat_id = v)}
                  />
                {/if}
                <Dropdown
                  class="grow"
                  value={g.project_id}
                  options={projOpts}
                  placeholder="选项目"
                  emptyText={projEmpty}
                  emptyIcon={projEmptyIcon}
                  onpick={(v) => (g.project_id = v)}
                />
                <button class="ghost" onclick={() => removeGroup(i)} title="删除这条绑定" aria-label="删除这条绑定">
                  <Icon name="close" size={14} />
                </button>
              </div>
              <!-- 群名：只有企微给手填 —— 官方回调帧里只有 chatid，「获取内部群信息」也只返
                   创建人/成员，没有群名（客户群才有 groupchat/get）。钉钉/飞书的名字后端自己攒。
                   左栏「这是哪个群」显示它；空 = 回落显示会话标题（不会显示 chatid）。 -->
              {#if desc.groupNameEditable}
                <input autocapitalize="off" autocorrect="off"
                  class="bp-grp-name"
                  placeholder="群名（选填，左栏显示它）"
                  spellcheck="false"
                  value={g.name ?? ''}
                  oninput={(e) => (g.name = e.currentTarget.value)}
                />
              {/if}
            </div>
          {/each}
          <div class="bp-grp-ops">
            <button class="bp-lite" onclick={addGroup}>
              <Icon name="plus" size={13} />
              <span>添加绑定</span>
            </button>
          </div>
        </div>

        {#if saveErr}
          <p class="bp-err">{saveErr}</p>
        {/if}
      </div>

      <!-- 底部操作条：只留「保存」，靠右（删除已挪到卡片列表上，2026-10-22 用户） -->
      <div class="foot">
        <span class="spacer"></span>
        <button class="bp-save" disabled={saveBusy} onclick={() => void save()}>
          {saveBusy ? '保存中…' : '保存'}
        </button>
      </div>
    </div>
  </div>

  {#if discoverIdx !== null}
    <DiscoverChatModal
      statusKey={statusKey}
      seenChats={seenChats}
      boundIds={boundIds}
      current={draft.group?.[discoverIdx]?.chat_id.trim() ?? ''}
      onclose={stopDiscover}
      onconfirm={confirmDiscover}
      onforgetbound={clearBoundRow}
    />
  {/if}
{/if}

<style>
  /* 弹窗：跟 SettingsModal 同一套口径（遮罩 / 居中卡 / z-index 1100）。
     ⚠️ 别加 backdrop-filter —— WKWebView 里开下拉必卡死（见 SettingsModal 的注释）。 */
  .mask {
    position: fixed;
    inset: 0;
    z-index: 1100;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 24px;
    background: rgba(0, 0, 0, 0.42);
  }
  .card {
    display: flex;
    flex-direction: column;
    width: 100%;
    max-width: 560px;
    max-height: 78vh;
    background: var(--color-surface);
    border: 1px solid var(--color-border);
    border-radius: var(--radius-lg);
    box-shadow: 0 24px 64px rgba(0, 0, 0, 0.4);
    overflow: hidden;
  }
  .head {
    flex: 0 0 auto;
    display: flex;
    align-items: center;
    gap: 10px;
    height: 46px;
    padding: 0 12px 0 16px;
    border-bottom: 1px solid var(--color-border-weak);
    font-size: 13px;
    color: var(--color-text);
  }
  .head strong {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-weight: 600;
  }
  .spacer {
    flex: 1;
  }
  .bp-st {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 11.5px;
    color: var(--color-text-muted);
  }
  .bp-st.bad {
    color: var(--color-danger);
  }
  .bp-dot {
    flex: none;
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--color-text-muted);
  }
  .bp-dot.on {
    background: var(--color-success);
  }
  .bp-dot.mid {
    background: var(--color-warning);
  }
  .bp-dot.bad {
    background: var(--color-danger);
  }
  /* 「高级」折叠（只有带 hostField 的那家用）：非常规配置收进来，默认不展开 */
  .adv summary {
    font-size: 11px;
    color: var(--color-text-muted);
    cursor: pointer;
    user-select: none;
  }
  .adv[open] summary {
    margin-bottom: 8px;
  }
  .bp-save {
    flex: 0 0 auto;
    height: 30px;
    padding: 0 14px;
    border: none;
    border-radius: 6px;
    background: var(--color-primary);
    color: var(--color-on-primary);
    font-size: 12px;
    font-weight: 600;
    cursor: pointer;
    transition: background var(--transition-fast);
  }
  .bp-save:hover:not(:disabled) {
    background: var(--color-primary-strong);
  }
  .bp-save:disabled {
    opacity: 0.6;
    cursor: default;
  }

  .bp-body {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 16px;
  }
  .bp-sec {
    max-width: 560px;
    margin-bottom: 22px;
  }
  h5 {
    margin: 0 0 10px;
    font-size: 12.5px;
    font-weight: 600;
    color: var(--color-text);
  }
  h5.bp-h {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
  }

  /* 表单控件：全仓定稿规格 36px / border-weak / radius-md / surface-sunken / 12.5px，
     容器不做色块（裸 label 模式） */
  .fld {
    display: flex;
    flex-direction: column;
    gap: 4px;
    margin-bottom: 10px;
  }
  /* 一行两列：凭证 / 身份+客户端 / 模型+权限 并排，压缩弹窗高度（2026-10-26 用户）。
     `.one` = 描述符那一行只剩一个字段（钉钉的客户端/模型/权限），独占整行。 */
  .fld-row {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 10px;
  }
  .fld-row.one {
    grid-template-columns: 1fr;
  }
  .fld-row .fld {
    margin-bottom: 10px;
    min-width: 0;
  }
  .fld > span {
    font-size: 11px;
    color: var(--color-text-muted);
  }
  .fld input {
    height: 36px;
    padding: 0 10px;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-md);
    background: var(--color-surface-sunken);
    color: var(--color-text);
    font-size: 12.5px;
    outline: none;
  }
  .fld input:focus {
    border-color: var(--color-primary);
  }

  /* 锁定身份：只读展示，不是输入框 */
  .bp-lock {
    display: flex;
    align-items: center;
    gap: 8px;
    height: 36px;
    padding: 0 10px;
    border: 1px dashed var(--color-border-weak);
    border-radius: var(--radius-md);
    color: var(--color-text-muted);
  }
  .bp-lock-name {
    font-size: 12.5px;
    color: var(--color-text-secondary);
  }

  .bp-grp {
    display: flex;
    flex-direction: column;
    gap: 6px;
    margin-bottom: 10px;
  }
  /* 群名输入框（第二行，仅企微手填）：跟 `.fld input` 同一套外观，但更矮一点 —— 它是绑定的
     附属信息，不该抢上面「选群 / 选项目」的视觉重心。 */
  .bp-grp-name {
    height: 32px;
    padding: 0 10px;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-md);
    background: var(--color-surface-sunken);
    color: var(--color-text);
    font-size: 12.5px;
    outline: none;
  }
  .bp-grp-name:focus {
    border-color: var(--color-primary);
  }
  .bp-grp-name::placeholder {
    color: var(--color-text-muted);
  }
  .bp-grp-row {
    display: flex;
    align-items: center;
    gap: 6px;
  }
  /* 回填成功的「刚刚发现」标（绑定行上的那颗，仅企微）：认群用 —— wr_xxx 乱码分不清谁是谁 */
  .bp-fresh {
    flex: none;
    align-self: center;
    padding: 2px 6px;
    border-radius: var(--radius-sm);
    background: var(--color-success-bg, rgba(46, 160, 67, 0.12));
    color: var(--color-success, #2ea043);
    font-size: 10.5px;
    white-space: nowrap;
  }

  /* 选群框：纯只读展示 chatid（企微 / 钉钉都没有列群接口，不给手输），点框不弹窗 ——
     只有右侧放大镜按钮才开「发现群」弹窗。 */
  .bp-chat {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: center;
    height: 36px;
    padding: 0 4px 0 10px;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-md);
    background: var(--color-surface-sunken);
    font-size: 12.5px;
  }
  .bp-chat-id {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--color-text);
  }
  .bp-chat.empty .bp-chat-id {
    color: var(--color-text-muted);
  }
  /* 放大镜：发现群的唯一入口 */
  .bp-mag {
    flex: none;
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
    transition:
      background var(--transition-fast),
      color var(--transition-fast);
  }
  .bp-mag:hover:not(:disabled) {
    background: var(--color-hover);
    color: var(--color-text-secondary);
  }
  .bp-mag:disabled {
    opacity: 0.5;
    cursor: default;
  }

  .bp-grp-ops {
    display: flex;
    gap: 8px;
    margin-top: 8px;
  }
  .bp-lite {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    height: 28px;
    padding: 0 10px;
    border: 1px solid var(--color-border-weak);
    border-radius: var(--radius-md);
    background: transparent;
    color: var(--color-text-secondary);
    font-size: 12px;
    cursor: pointer;
    transition:
      background var(--transition-fast),
      color var(--transition-fast);
  }
  .bp-lite:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }

  .ghost {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex: 0 0 auto;
    width: 28px;
    height: 28px;
    padding: 0;
    border: none;
    border-radius: 6px;
    background: transparent;
    color: var(--color-text-muted);
    cursor: pointer;
    transition:
      background var(--transition-fast),
      color var(--transition-fast);
  }
  .ghost:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }

  .bp-err {
    max-width: 560px;
    margin: 0;
    font-size: 12px;
    line-height: 1.6;
    color: var(--color-danger);
    white-space: pre-wrap;
  }

  /* 底部操作条 */
  .foot {
    flex: 0 0 auto;
    display: flex;
    align-items: center;
    gap: 10px;
    height: 52px;
    padding: 0 16px;
    border-top: 1px solid var(--color-border-weak);
  }
</style>
