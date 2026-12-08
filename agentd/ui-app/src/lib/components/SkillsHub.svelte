<script lang="ts">
  // 「技能」中心：中栏的一个**独立界面**（左栏任务列表照常留着，跟「自动化」同一口径）。
  //
  // 两个屏 + 一个弹窗（2026-10-26 用户：「先展示技能列表，点击进入菜单式技能详情」）：
  //   list    —— 技能列表（卡片），按 项目级 / 用户级 分组，占满左栏以外全部；
  //   detail  —— 一个技能的详情：左边包内文件当菜单，右边看内容；顶栏放操作；
  //   安装    —— 上传 zip 的表单，弹窗承接。
  //
  // 技能 = 一个目录包（入口 SKILL.md + 可选 scripts / references / assets），
  // 不是一个能在线编辑的文本文件。这里只做三件事：看包里的内容、装一个 zip、删 / 还原。
  // 想改内容就在磁盘上改（用户级在 ~/.projecty/skills，项目级在 .projecty/skills），
  // 下次打开这里会重新扫出来。
  //
  // ⚠️ 内置技能**不在这里出现**：那是助手自带的作业方法论，模型按描述自己读，
  //    用户既不选也不管（2026-10-28 用户拍板）。过滤在后端 `/api/skills`（`ui::list_skills`）。
  //
  // ⚠️ 写操作只传 `tier + id`：id 是磁盘目录名 / 内置 key，路径由后端自己扫出来。
  //    界面不知道、也不该传真实路径（否则等于给 UI 开了个任意删目录的口子）。
  import { onDestroy, onMount, tick, untrack } from 'svelte';
  import { activeWorkdir, chat, newThread } from '$lib/stores/chat.svelte';
  import { cfg } from '$lib/stores/app.svelte';
  import { layout } from '$lib/stores/layout.svelte';
  import { showChat, skillsHubState } from '$lib/stores/bots.svelte';
  import { requestAttach } from '$lib/chips.svelte';
  import { api, type McpServerProbe } from '$lib/api/client';
  import type { SkillInfo, SkillDetail, SkillFileResp } from '$lib/api/types';
  import { askConfirm } from '$lib/dialog.svelte';
  import { toast } from '$lib/toast.svelte';
  import { pushError } from '$lib/stores/errors.svelte';
  import { pathName } from '$lib/fsPath';
  import Icon from '$lib/components/Icon.svelte';
  import GenToolModal from '$lib/components/GenToolModal.svelte';
  import McpServerModal from '$lib/components/McpServerModal.svelte';
  import UnattendedHub from '$lib/components/UnattendedHub.svelte';
  import NotificationBell from '$lib/components/NotificationBell.svelte';
  import Switch from '$lib/components/Switch.svelte';

  const workdir = $derived(activeWorkdir());

  /// 当前屏。`list` 是入口 —— 打开技能中心先看到列表，不是某个技能的正文。
  let view = $state<'list' | 'detail'>('list');
  // 顶栏三 tab（2026-11-16 用户拍板：参考自动化 hub 的结构）：技能 / 工具 / MCP。
  // MCP 从工具 tab 里独立出来 —— 它是「助手额外连的外部服务」，跟生图生视频不是一类。
  let listTab = $state<'skills' | 'tools' | 'mcp'>('skills');
  /// 装 zip 的表单走弹窗承接（2026-10-26 用户：「安装按钮点击使用弹窗来承接上传技能的表单」），
  /// 不占一屏 —— 关掉就回到列表 / 详情原地。
  let installOpen = $state(false);
  /// 详情里的技能说明默认只三行（长描述会把正文挤出屏幕），点开看全文。
  let descOpen = $state(false);
  /// 详情左侧的「包内文件」目录栏：默认展开，可收成一条窄缝（点窄缝再展开）。
  let treeOpen = $state(true);

  let items = $state<SkillInfo[]>([]);
  let loading = $state(false);
  let loadErr = $state('');

  let sel = $state<{ tier: SkillInfo['tier']; id: string } | null>(null);
  let detail = $state<SkillDetail | null>(null);
  let detailLoading = $state(false);
  let detailErr = $state('');
  let detailReq = 0;

  // 当前预览的文件。SKILL.md 直接用详情里已经剥好 frontmatter / 标题的渲染结果；
  // 别的文件按需拉 `skill_file`（.md 渲染、其余原文）。
  let curFile = $state('SKILL.md');
  let file = $state<SkillFileResp | null>(null);
  let fileErr = $state('');
  let fileLoading = $state(false);
  let fileReq = 0;
  let imgUrl = $state<string | null>(null);

  /// 当前打开的卡片菜单（技能 id）；空 = 没开。点别处 / 选一项就收起来。
  let menuOpen = $state<string | null>(null);
  let menuEl = $state<HTMLDivElement | null>(null);

  interface PkgNode {
    name: string;
    path: string;
    dir: boolean;
    size: number;
    children: PkgNode[];
  }

  /// 包内文件按目录组织成树 —— 技能本来就是目录，界面就照目录的样子给。
  const pkgTree = $derived.by(() => {
    const root: PkgNode[] = [];
    for (const f of detail?.files ?? []) {
      const parts = f.path.split('/');
      let list = root;
      let acc = '';
      parts.forEach((name, i) => {
        acc = acc ? `${acc}/${name}` : name;
        if (i === parts.length - 1) {
          list.push({ name, path: f.path, dir: false, size: f.size, children: [] });
          return;
        }
        let d = list.find((n) => n.dir && n.name === name);
        if (!d) {
          d = { name, path: acc, dir: true, size: 0, children: [] };
          list.push(d);
        }
        list = d.children;
      });
    }
    const sort = (nodes: PkgNode[]) => {
      nodes.sort((a, b) => (a.dir === b.dir ? a.name.localeCompare(b.name) : a.dir ? -1 : 1));
      nodes.forEach((n) => n.dir && sort(n.children));
    };
    sort(root);
    const entry = root.findIndex((n) => !n.dir && n.name === 'SKILL.md');
    if (entry > 0) root.unshift(...root.splice(entry, 1));
    return root;
  });

  const curSize = $derived(detail?.files.find((f) => f.path === curFile)?.size ?? 0);

  /// 说明到底有没有被两行裁掉 —— 量出来，不按字数猜（短描述不该带「可点开」的手感）。
  let descEl = $state<HTMLButtonElement | null>(null);
  let descOver = $state(false);

  const IMG_EXT = ['png', 'jpg', 'jpeg', 'gif', 'webp', 'avif', 'bmp', 'ico', 'svg'];
  function isImg(path: string): boolean {
    return IMG_EXT.includes(path.split('.').pop()?.toLowerCase() ?? '');
  }

  function clearImg() {
    if (imgUrl) URL.revokeObjectURL(imgUrl);
    imgUrl = null;
  }

  // 安装屏（`view === 'install'`）的表单状态。
  let iTier = $state<'user' | 'project'>('user');
  let iFile = $state<File | null>(null);
  /// 系统原生文件框选出来的路径（WKWebView 的 `<input type=file>` 面板只有英文，
  /// 原生框走的是带中文本地化的 helper .app）。
  let iPick = $state<{ path: string; name: string; size: number } | null>(null);
  let iReplace = $state(false);
  let iErr = $state('');
  let iBusy = $state(false);
  /// 原生文件框开着时不要再弹第二个（它一直阻塞到用户点完）。
  let iPicking = $state(false);
  /// 原生框调不起来 ⇒ 下一次点击直接开浏览器文件框。
  /// ⚠️ 不能在接口返回后自己 `input.click()`：那次 await 已经把用户手势用掉了，
  ///    浏览器会**静默忽略**（DOM 事件照发，文件框不弹）。必须等用户下一次真点击。
  let iFallback = $state(false);
  let iDrag = $state(false);
  let fileInput = $state<HTMLInputElement | null>(null);

  const hasPicked = $derived(!!iPick || !!iFile);
  const pickedName = $derived(iPick?.name ?? iFile?.name ?? '');
  const pickedSize = $derived(iPick?.size ?? iFile?.size ?? 0);

  /// 空分组不渲染：项目级 / 用户级没东西时不该占一行标题。
  const groups = $derived.by(() => {
    const by = (t: SkillInfo['tier']) => items.filter((s) => s.tier === t);
    return [
      { tier: 'project' as const, label: '项目级', items: by('project') },
      { tier: 'user' as const, label: '用户级', items: by('user') }
    ].filter((g) => g.items.length > 0);
  });

  function msg(e: unknown): string {
    return e instanceof Error ? e.message : String(e);
  }

  function tierLabel(t: SkillInfo['tier']): string {
    return t === 'project' ? '项目级' : t === 'user' ? '用户级' : '内置';
  }

  function fmtSize(n: number): string {
    return n >= 1024 * 1024
      ? `${(n / 1024 / 1024).toFixed(1)} MB`
      : n >= 1024
        ? `${Math.round(n / 1024)} KB`
        : `${n} B`;
  }

  // ── 技能·工具（2026-11-16）：生图改图 / 生视频两组全局工具，配置从设置弹窗搬到这里 ──
  // 开关 = 工具注册的总闸（关了 generate_image / edit_image / generate_video 从工具集消失）；
  // 配置（独立 api_key / host / 模型名单）在点卡片弹出的 GenToolModal 里 —— 不复用对话 provider 的 key。
  // 改图跟生图共用一份配置，所以是同一张卡而不是第三张卡。
  const GEN_TOOLS: { key: GenToolKey; label: string; icon: 'image' | 'video' }[] = [
    { key: 'image_gen', label: '生图 / 改图', icon: 'image' },
    { key: 'video_gen', label: '生视频', icon: 'video' }
  ];
  type GenToolKey = 'image_gen' | 'video_gen';
  /// 打开配置弹窗的工具；null = 没开。
  let genToolOpen = $state<GenToolKey | null>(null);

  function genSeg(key: GenToolKey) {
    return cfg.data?.assistant?.[key];
  }

  // ── MCP 服务（独立 tab）──
  // 配置在 cfg.data.assistant.mcp_servers；状态靠 /api/assistant/mcp-servers 现连现报。
  // 探测数组跟配置数组一一对应（含停用条目），所以卡片按 index 就能编辑 / 切开关。
  let mcpEdit = $state(false);
  /// 点某张卡片的「配置」时记下它的 index：弹窗只编辑这一条；空态 / 顶部那个入口 = null（整份编辑）。
  let mcpEditIndex = $state<number | null>(null);
  let mcpProbes = $state<McpServerProbe[]>([]);
  let mcpProbing = $state(false);
  const mcpServers = $derived(cfg.data?.assistant?.mcp_servers ?? []);

  function openMcpEdit(index: number | null = null) {
    mcpEditIndex = index;
    mcpEdit = true;
  }

  async function probeMcp() {
    mcpProbing = true;
    try {
      mcpProbes = await api.assistantMcpServers();
    } catch (e) {
      pushError('ui', `检测 MCP 服务失败：${e instanceof Error ? e.message : String(e)}`);
    } finally {
      mcpProbing = false;
    }
  }

  async function toggleMcpServer(index: number, off: boolean) {
    if (!cfg.data) return;
    const body = JSON.parse(JSON.stringify(cfg.data)) as NonNullable<typeof cfg.data>;
    const list = [...(body.assistant.mcp_servers ?? [])];
    if (!list[index]) return;
    list[index] = { ...list[index], disabled: off };
    body.assistant.mcp_servers = list;
    try {
      await api.putConfig(body);
      cfg.data = body;
      await probeMcp();
    } catch (e) {
      pushError('ui', `切换 MCP 服务失败：${e instanceof Error ? e.message : String(e)}`);
    }
  }

  async function removeMcpServer(index: number) {
    if (!cfg.data) return;
    const one = mcpServers[index];
    const label = one?.name?.trim() || one?.url || one?.command || '这条';
    if (!(await askConfirm(`删除「${label}」？`, '删除后下次不会再连接助手。'))) return;
    const body = JSON.parse(JSON.stringify(cfg.data)) as NonNullable<typeof cfg.data>;
    const list = [...(body.assistant.mcp_servers ?? [])];
    list.splice(index, 1);
    body.assistant.mcp_servers = list;
    try {
      await api.putConfig(body);
      cfg.data = body;
      await probeMcp();
    } catch (e) {
      pushError('ui', `删除 MCP 服务失败：${e instanceof Error ? e.message : String(e)}`);
    }
  }

  async function toggleGenTool(key: GenToolKey, on: boolean) {
    if (!cfg.data) return;
    const body = JSON.parse(JSON.stringify(cfg.data)) as NonNullable<typeof cfg.data>;
    body.assistant[key] = { ...(body.assistant[key] ?? {}), enabled: on };
    try {
      await api.putConfig(body);
      cfg.data = body;
    } catch {
      // 落盘失败不弹窗 —— 重新进来会读真值
    }
  }

  async function load() {
    loading = true;
    loadErr = '';
    try {
      const r = await api.skills(workdir || undefined);
      items = r.skills ?? [];
      if (sel && !items.some((s) => s.tier === sel?.tier && s.id === sel?.id)) {
        sel = null;
        detail = null;
        view = 'list';
      }
      // ⚠️ 不自动选中：这一屏是**列表**，进详情得点一下（2026-10-26 用户：
      //    「先展示技能列表，点击进入菜单式技能详情」）。
    } catch (e) {
      loadErr = msg(e);
    } finally {
      loading = false;
    }
  }

  async function select(s: SkillInfo) {
    view = 'detail';
    descOpen = false;
    sel = { tier: s.tier, id: s.id };
    detail = null;
    detailErr = '';
    detailLoading = true;
    curFile = 'SKILL.md';
    file = null;
    fileErr = '';
    fileLoading = false;
    clearImg();
    const my = ++detailReq;
    ++fileReq;
    try {
      const d = await api.skillDetail(workdir || undefined, s.tier, s.id);
      if (my !== detailReq) return;
      detail = d;
    } catch (e) {
      if (my !== detailReq) return;
      detailErr = msg(e);
    } finally {
      if (my === detailReq) detailLoading = false;
    }
  }

  /// 切包内文件：SKILL.md 用详情里的渲染结果，图片走 raw 字节，别的按需拉。
  async function openFile(path: string) {
    if (!detail) return;
    curFile = path;
    file = null;
    fileErr = '';
    fileLoading = false;
    clearImg();
    const my = ++fileReq;
    if (path === 'SKILL.md') return;
    fileLoading = true;
    try {
      if (isImg(path)) {
        const url = await api.skillRaw(
          workdir || undefined,
          detail.skill.tier,
          detail.skill.id,
          path
        );
        if (my !== fileReq) {
          URL.revokeObjectURL(url);
          return;
        }
        imgUrl = url;
      } else {
        const r = await api.skillFile(
          workdir || undefined,
          detail.skill.tier,
          detail.skill.id,
          path
        );
        if (my !== fileReq) return;
        file = r;
      }
    } catch (e) {
      if (my !== fileReq) return;
      fileErr = msg(e);
    } finally {
      if (my === fileReq) fileLoading = false;
    }
  }

  // 切了工作目录 ⇒ 项目级那一组整个换掉，旧的选中/详情不能留着。
  let lastWd = untrack(() => workdir);
  onMount(() => void load());
  onDestroy(clearImg);
  $effect(() => {
    if (workdir !== lastWd) {
      lastWd = workdir;
      untrack(() => {
        sel = null;
        detail = null;
        view = 'list';
        void load();
      });
    }
  });
  // 重新点「技能」菜单 ⇒ 回到列表（2026-10-26 用户：「详情 topbar 不要返回按钮」，
  // 所以得给用户一个回到列表的路径 —— 再点一次菜单）。
  let lastSeq = untrack(() => skillsHubState.seq);
  $effect(() => {
    if (skillsHubState.seq !== lastSeq) {
      lastSeq = skillsHubState.seq;
      untrack(() => {
        sel = null;
        detail = null;
        view = 'list';
        closeMenu();
      });
    }
  });

  // 换技能 ⇒ 说明重新收起，并量一次它到底超不超两行。
  // ⚠️ 先按「限两行」渲染一次再量（`scrollHeight` 是被裁后的值才说明真裁到了），
  //    没裁到就把 clamp 撤掉 —— 短描述不该带「可点开」的手感。
  $effect(() => {
    const d = detail;
    untrack(async () => {
      descOpen = false;
      if (!d) {
        descOver = false;
        return;
      }
      descOver = true;
      await tick();
      const el = descEl;
      if (el && d === detail) descOver = el.scrollHeight > el.clientHeight + 1;
    });
  });

  function startInstall() {
    installOpen = true;
    iTier = workdir ? 'project' : 'user';
    iFile = null;
    iPick = null;
    iReplace = false;
    iErr = '';
    iDrag = false;
    iFallback = false;
  }
  function cancelInstall() {
    installOpen = false;
    iFile = null;
    iPick = null;
    iErr = '';
    iFallback = false;
  }

  /// 顶栏左上的返回钮：详情屏回列表；列表屏没有返回钮（本来就没跳出工作台）。
  function back() {
    clearImg();
    view = 'list';
  }

  function pickFile(f: File | null | undefined) {
    if (!f) return;
    iErr = '';
    if (!/\.zip$/i.test(f.name)) {
      iErr = '只接受 .zip 技能包';
      return;
    }
    if (f.size > 8 * 1024 * 1024) {
      iErr = '技能包超过 8 MB';
      return;
    }
    iFile = f;
    iPick = null;
  }

  /// 点「选择 .zip」：先走系统原生文件框（helper .app 带中文本地化）；
  /// 调不起来（或请求出错）才退回浏览器文件框 —— 后者能用，只是面板英文。
  async function chooseZip() {
    if (iBusy || iPicking) return;
    if (iFallback) {
      // 用户这次点击还在手势里 —— 同步开文件框才会真弹出来。
      fileInput?.click();
      return;
    }
    iPicking = true;
    iErr = '';
    try {
      const r = await api.pickZip();
      if (r.cancelled) return;
      if (r.reason || !r.path) {
        iFallback = true;
        iErr = '系统文件框打不开，再点一次直接选文件，或把 zip 拖进来';
        return;
      }
      if (!/\.zip$/i.test(r.path)) {
        iErr = '只接受 .zip 技能包';
        return;
      }
      iPick = {
        path: r.path,
        name: r.name ?? (pathName(r.path) || r.path),
        size: r.size ?? 0
      };
      iFile = null;
      iFallback = false;
    } catch {
      iFallback = true;
      iErr = '系统文件框打不开，再点一次直接选文件，或把 zip 拖进来';
    } finally {
      iPicking = false;
    }
  }

  function onDrop(e: DragEvent) {
    e.preventDefault();
    iDrag = false;
    pickFile(e.dataTransfer?.files?.[0]);
  }

  async function install() {
    if (!iFile && !iPick) {
      iErr = '先选一个 .zip 技能包';
      return;
    }
    iBusy = true;
    iErr = '';
    try {
      // 原生框选出来的走路径（后端直接读盘）；拖进来的 / 兜底文件框的走 multipart。
      const r = iPick
        ? await api.skillImportPath(workdir || undefined, iTier, iPick.path, iReplace)
        : await api.skillImport(workdir || undefined, iTier, iFile!, iReplace);
      installOpen = false;
      iFile = null;
      iPick = null;
      await load();
      const made =
        items.find((s) => s.tier === r.skill.tier && s.id === r.skill.id) ?? r.skill;
      await select(made);
      toast('ok', '技能已安装');
    } catch (e) {
      iErr = msg(e);
    } finally {
      iBusy = false;
    }
  }

  /// 切一个技能的启用/禁用（按 `name` 找 —— 跟 `scan` 去重用的 key 一致）。
  async function toggleEnabled(s: SkillInfo, next: boolean) {
    try {
      await api.skillToggle(s.name, next);
      await load();
    } catch (e) {
      pushError('ui', `切换技能状态失败：${msg(e)}`);
    }
  }

  /// 在 Finder 里打开技能目录（只读查看）。
  /// 「改」不走这里：User/Project 技能走「迭代」（开空对话让 agent 改）。
  async function openSkill(s: SkillInfo) {
    try {
      await api.skillOpen(workdir || undefined, s.tier, s.id, 'reveal');
    } catch (e) {
      pushError('ui', `打开技能失败：${msg(e)}`);
    }
  }

  /// 开空对话 + 把这个技能选中成输入框里的一枚 chip（走 `requestAttach`，跟「去对话」
  /// / 右栏文件面板同一条通路）。`guide` 是预填进草稿的引导句（**不自动发送**，用户看着改），
  /// 让 agent 一上来就知道这次要干啥。
  async function openChatWith(s: SkillInfo, guide = '') {
    showChat();
    newThread(workdir);
    // ⚠️ 等中栏真的换成「新会话的输入框」再交 chip：`requestAttach` 按**此刻挂载着的落点**
    //    决定这枚 chip 走哪儿（输入框 / 本机 CLI 大终端）。切换那一帧新输入框还没挂上、
    //    旧会话的本机 CLI 终端也还没销毁 ⇒ 直接调会把 chip 敲进上一条会话的终端里。
    await tick();
    requestAttach({ kind: 'skill', label: s.title || s.name, skill: s.name });
    if (guide) chat.draft = guide;
  }

  /// 「去对话」：只带技能 chip，不预填。
  function goToChat(s: SkillInfo) {
    openChatWith(s);
  }

  /// 「迭代」：开空对话让 **agent 改这个技能**（2026-10-26 用户：「编辑 = 自动调空对话，
  /// 让 agent 自我迭代」，不是用系统编辑器打开）。引导句**别啰嗦**：chip 发送时
  /// `skillSection` 已经会拼「先用 read_skill 读取正文」（见 chips.svelte.ts），
  /// 引导句不用再写一遍；「会自动备份」是给**用户**看的说明、不是发给 agent 的，也不写。
  function iterateSkill(s: SkillInfo) {
    openChatWith(
      s,
      `帮我迭代这个技能：我说改哪你就改哪，改完用 write_skill 写回。要改的是：`
    );
  }

  /// 点卡片外的地方 ⇒ 收菜单。
  function closeMenu() {
    menuOpen = null;
  }

  async function remove(s: SkillInfo) {
    const ok = await askConfirm(
      '卸载技能',
      `「${s.title}」会从磁盘删除。`,
      { ok: '卸载', danger: true }
    );
    if (!ok) return;
    try {
      await api.skillDelete(workdir || undefined, s.tier, s.id);
      if (sel?.tier === s.tier && sel?.id === s.id) {
        sel = null;
        detail = null;
        clearImg();
        view = 'list';
      }
      toast('ok', '技能已卸载');
      await load();
    } catch (e) {
      pushError('ui', `删除技能失败：${msg(e)}`);
    }
  }
</script>

{#snippet treeNodes(n: PkgNode, depth: number)}
  {#if n.dir}
    <div class="tree-dir" style={`--d:${depth}`}>{n.name}/</div>
    {#each n.children as c (c.path)}
      {@render treeNodes(c, depth + 1)}
    {/each}
  {:else}
    <button
      class="tree-file"
      class:on={curFile === n.path}
      style={`--d:${depth}`}
      title={`${n.path} · ${fmtSize(n.size)}`}
      onclick={() => void openFile(n.path)}
    >
      {n.name}
    </button>
  {/if}
{/snippet}

<div class="hub" onclick={closeMenu}>
  <!-- 中栏里的一个界面：左栏（会话列表）照常留着，三色灯只在左栏收起时才需要让位。 -->
  <div class="hub-bar" class:clear-lights={!layout.leftOpen}>
    {#if view === 'list'}
      <!-- 顶栏 tab（跟自动化 hub 同一条 40px 口径）：技能 / 工具 / MCP。 -->
      <div class="hub-tabs" role="tablist" aria-label="技能·工具">
        <button
          role="tab"
          aria-selected={listTab === 'skills'}
          class:on={listTab === 'skills'}
          onclick={() => (listTab = 'skills')}
        >
          技能
        </button>
        <button
          role="tab"
          aria-selected={listTab === 'tools'}
          class:on={listTab === 'tools'}
          onclick={() => (listTab = 'tools')}
        >
          工具
        </button>
        <button
          role="tab"
          aria-selected={listTab === 'mcp'}
          class:on={listTab === 'mcp'}
          onclick={() => {
            listTab = 'mcp';
            void probeMcp();
          }}
        >
          MCP
        </button>
      </div>
      <span class="hub-sp"></span>
    {:else}
      <span class="hub-title">
        <Icon name="wrench" size={14} />
        <span>技能 · 工具</span>
      </span>
      <span class="hub-sp"></span>
    {/if}
    <UnattendedHub compact />
    <NotificationBell compact />
  </div>

  {#if view === 'list'}
    <!-- 第一屏：tab 切换 —— 工具（生图改图 / 生视频）与技能列表各占一个 tab，点卡进详情 / 配置。 -->
    {#if listTab === 'tools'}
        <!-- 工具 tab：通栏贴边（自动化 hub-body 同款 padding）。不进 .scroller ——
             它自带 var(--pad) 侧边距，跟 tool-body 的 16px 会叠成双层。 -->
        <div class="tool-body">
          <!-- 卡片结构对齐自动化 hub（bot-card 同款）：头部图标+名+开关，中间模型 chip，底栏配置。 -->
          <div class="hub-grid">
            {#each GEN_TOOLS as t (t.key)}
              {@const on = genSeg(t.key)?.enabled !== false}
              {@const ms = genSeg(t.key)?.models ?? []}
              <div class="tool-card" class:disabled={!on}>
                <span class="tc-top">
                  <span class="tc-ico"><Icon name={t.icon} size={14} /></span>
                  <span class="tc-head">
                    <span class="tc-name">{t.label}</span>
                  </span>
                  <Switch
                    checked={on}
                    title={on ? '已启用' : '已停用'}
                    onchange={(next) => void toggleGenTool(t.key, next)}
                  />
                </span>
                <span class="tc-chips">
                  {#each ms as m (m)}
                    <span class="tc-chip" title={m}>{m}</span>
                  {:else}
                    <span class="tc-chip none">还没配模型</span>
                  {/each}
                </span>
                <!-- 配置只走底栏（2026-11-16 用户拍板：卡片本体不响应点击） -->
                <span class="tc-foot">
                  <button class="tc-act" type="button" title="修改配置" onclick={() => (genToolOpen = t.key)}>
                    <Icon name="settings" size={12} />
                    <span>配置</span>
                  </button>
                </span>
              </div>
            {/each}
          </div>
        </div>
      {:else if listTab === 'mcp'}
        <!-- MCP 服务：助手额外连的外部 server（Projecty自己那条由后端注入，不在这里列）。
             卡片结构照工具 tab（hub-grid / tool-card），每张卡片底栏有自己的「配置」+「删除」；
             添加入口是网格里最后一张同尺寸的「+」空卡片（有数据时也能继续加）。 -->
        <div class="tool-body">
          <div class="hub-grid">
            {#each mcpServers as s, i (i)}
              {@const isHttp = !!s.url?.trim()}
              {@const probe = mcpProbes[i]}
              {@const disabled = s.disabled === true}
              {@const state = disabled
                ? '已停用'
                : mcpProbing
                  ? '检测中'
                  : probe?.ok
                    ? `已连接 · ${probe.tools} 个工具`
                    : probe
                      ? '连接失败'
                      : '未检测'}
              <div class="tool-card" class:disabled={disabled}>
                <span class="tc-top">
                  <span class="tc-ico"><Icon name="link" size={14} /></span>
                  <span class="tc-head">
                    <span class="tc-name" title={s.name || s.url || s.command || ''}>
                      {s.name?.trim() || s.url || s.command || '未命名'}
                    </span>
                    <span
                      class="tc-st"
                      class:st-ok={!disabled && probe?.ok}
                      class:st-bad={!disabled && probe && !probe.ok}
                      title={probe?.error || ''}
                    >
                      <span class="st-dot"></span>{state}
                    </span>
                  </span>
                  <Switch
                    checked={!disabled}
                    title={disabled ? '已停用' : '已启用'}
                    onchange={(next) => void toggleMcpServer(i, !next)}
                  />
                </span>
                <span class="tc-chips">
                  <span class="tc-chip" title={isHttp ? s.url : s.command}>
                    {isHttp ? s.url : s.command}
                  </span>
                </span>
                <span class="tc-foot">
                  <button
                    class="tc-act"
                    type="button"
                    title="配置这一条"
                    onclick={() => openMcpEdit(i)}
                  >
                    <Icon name="settings" size={12} />
                    <span>配置</span>
                  </button>
                  <button
                    class="tc-act danger"
                    type="button"
                    title="删除这一条"
                    onclick={() => void removeMcpServer(i)}
                  >
                    <Icon name="trash" size={12} />
                  </button>
                </span>
              </div>
            {/each}
            <button class="tool-card add-card" type="button" title="添加一个 MCP 服务" onclick={() => openMcpEdit()}>
              <Icon name="plus" size={18} />
              <span>配置 MCP 服务</span>
            </button>
          </div>
        </div>
      {:else}
        <!-- 技能 tab：卡片结构照工具 / MCP（hub-grid / tool-card）。tier 由卡片上的标签承载，
             不再单列分组标题；添加入口是网格里最后一张同尺寸的「+」空卡片。 -->
        <div class="tool-body">
          {#if loadErr}
            <div class="cat-err">{loadErr}</div>
          {:else if loading && !items.length}
            <div class="cat-hint">加载中…</div>
          {:else}
            <div class="hub-grid">
              {#each groups.flatMap((g) => g.items) as s (s.tier + ':' + s.id)}
                {@const enabled = s.enabled !== false}
                <div class="tool-card skill-card" class:disabled={!enabled} onclick={() => void select(s)}>
                  <span class="tc-top">
                    <span class="tc-ico" style={`--tier-color:var(--color-tier-${s.tier})`}>
                      {s.title.charAt(0)}
                    </span>
                    <span class="tc-head">
                      <span class="tc-name">{s.title}</span>
                      <span class="tc-st">
                        {tierLabel(s.tier)}{s.internal ? ' · 自动' : ''}
                      </span>
                    </span>
                    <span onclick={(e) => e.stopPropagation()}>
                      <Switch
                        checked={enabled}
                        title={enabled ? '已启用' : '已禁用'}
                        onchange={(next) => void toggleEnabled(s, next)}
                      />
                    </span>
                  </span>
                  <span class="tc-skill-desc" title={s.description}>{s.description}</span>
                  <span class="tc-foot" onclick={(e) => e.stopPropagation()}>
                    <div class="menu-wrap">
                      <button
                        class="tc-act"
                        title="更多操作"
                        onclick={(e) => {
                          e.stopPropagation();
                          menuOpen = menuOpen === s.id ? null : s.id;
                        }}
                      >
                        <Icon name="more-vertical" size={14} />
                        <span>更多</span>
                      </button>
                      {#if menuOpen === s.id}
                        <div class="menu" bind:this={menuEl}>
                          <button class="menu-item" onclick={() => { goToChat(s); closeMenu(); }}>
                            <Icon name="message-square" size={13} />
                            <span>去对话</span>
                          </button>
                          <button class="menu-item" onclick={() => { iterateSkill(s); closeMenu(); }} title="开一个空对话，让 agent 改这个技能">
                            <Icon name="edit" size={13} />
                            <span>迭代</span>
                          </button>
                          <button class="menu-item" onclick={() => { openSkill(s); closeMenu(); }}>
                            <Icon name="folder" size={13} />
                            <span>打开文件夹</span>
                          </button>
                          <button class="menu-item danger" onclick={() => { closeMenu(); void remove(s); }}>
                            <Icon name="trash" size={13} />
                            <span>卸载</span>
                          </button>
                        </div>
                      {/if}
                    </div>
                  </span>
                </div>
              {/each}
              <button class="tool-card add-card" type="button" title="安装一个 zip 技能包" onclick={startInstall}>
                <Icon name="plus" size={18} />
                <span>安装技能</span>
              </button>
            </div>
          {/if}
        </div>
      {/if}
  {:else}
    <!-- 第二屏：详情。左边「包内文件」当菜单，右边看内容；说明默认只三行。 -->
    <div class="detail">
      {#if detailLoading && !detail}
        <div class="state"><span>加载中…</span></div>
      {:else if detailErr}
        <div class="state err">
          <span class="state-ico"><Icon name="alert" size={16} /></span>
          <span>{detailErr}</span>
        </div>
      {:else if detail}
        <header class="d-head">
          <div class="d-title-row">
            <h1 class="d-title">{detail.skill.title}</h1>
            <span class="d-meta">
              <span class="doc-tier">{tierLabel(detail.skill.tier)}</span>
              {#if detail.shadowed_builtin}
                <span class="doc-sep">·</span>
                <span title="这个副本盖住了同名内置技能（内置技能模型按描述自己读，不在这里列）">覆盖内置</span>
              {/if}
              {#if detail.skill.internal}
                <span class="doc-sep">·</span>
                <span title="自动执行时读取，输入框 / 面板里不列">自动执行时读取</span>
              {/if}
              {#if detail.skill.name !== detail.skill.title}
                <code class="doc-key">/{detail.skill.name}</code>
              {/if}
            </span>
          </div>
          <button
            type="button"
            class="d-desc clamp"
            class:open={descOpen}
            bind:this={descEl}
            title={descOver ? (descOpen ? '收起' : '看全文') : undefined}
            onclick={() => {
              if (descOver) descOpen = !descOpen;
            }}
          >
            {detail.skill.description}
          </button>
          {#if descOver}
            <button type="button" class="d-desc-toggle" onclick={() => descOpen = !descOpen}>
              {descOpen ? '收起' : '展开'}
            </button>
          {/if}
        </header>

        <div class="d-body" class:tree-shut={!treeOpen}>
          {#if detail.files.length > 1}
            <!-- 目录栏可折叠（2026-10-26 用户）：展开是文件菜单，收起只剩一条 26px 窄缝，
                 点窄缝再展开。窄缝上放一个朝右的箭头当提示。 -->
            {#if treeOpen}
              <nav class="tree" aria-label="包内文件">
                <div class="tree-root" title={detail.skill.id}>
                  <Icon name="folder" size={11} />
                  <span class="tree-root-name">{detail.skill.id}/</span>
                  <span class="tree-n">{detail.files.length}</span>
                  <button
                    class="tree-fold"
                    title="收起目录"
                    aria-label="收起目录"
                    onclick={() => (treeOpen = false)}
                  >
                    <Icon name="chevron-left" size={12} />
                  </button>
                </div>
                {#each pkgTree as node (node.path)}
                  {@render treeNodes(node, 1)}
                {/each}
              </nav>
            {:else}
              <button
                class="tree-rail"
                title="展开目录"
                aria-label="展开目录"
                onclick={() => (treeOpen = true)}
              >
                <Icon name="chevron-right" size={12} />
              </button>
            {/if}
          {/if}

          <div class="pane">
            <div class="pane-bar">
              <span class="pane-path" title={curFile}>{curFile}</span>
              <span class="pane-size">{fmtSize(curSize)}</span>
            </div>
            <div class="scroller">
              {#if curFile === 'SKILL.md'}
                <div class="doc-body pj-selectable"><div class="md">{@html detail.html}</div></div>
              {:else if fileLoading}
                <div class="state"><span>加载中…</span></div>
              {:else if fileErr}
                <div class="state err">
                  <span class="state-ico"><Icon name="alert" size={16} /></span>
                  <span>{fileErr}</span>
                </div>
              {:else if imgUrl}
                <div class="doc-body pj-selectable">
                  <div class="img-wrap">
                    <img src={imgUrl} alt={curFile} />
                  </div>
                </div>
              {:else if file?.html}
                <div class="doc-body pj-selectable"><div class="md">{@html file.html}</div></div>
              {:else if file}
                <div class="doc-body pj-selectable"><pre class="file-text">{file.text}</pre></div>
              {/if}
            </div>
          </div>
        </div>
      {/if}
    </div>
  {/if}
</div>

{#if installOpen}
  <!-- 安装表单：弹窗承接（2026-10-26 用户），关掉回到列表 / 详情原地。
       外壳对齐「添加连接」弹窗那一套（backdrop + modal-head/body/foot）。 -->
  <div
    class="backdrop pj-in-fade"
    role="presentation"
    onclick={(e) => {
      if (e.target === e.currentTarget) cancelInstall();
    }}
  >
    <div class="modal pj-in-modal" role="dialog" aria-modal="true" aria-labelledby="skill-install-title">
      <div class="modal-head">
        <h2 id="skill-install-title">安装技能</h2>
        <button class="close" onclick={cancelInstall} aria-label="关闭">
          <Icon name="close" size={15} />
        </button>
      </div>

      <div class="modal-body">
        <p class="f-desc">
          技能是给助手的做法说明：一个目录，入口 <code>SKILL.md</code>，按 Agent Skills 规范打包成 zip。
        </p>

        <div class="field">
          <span>放在哪</span>
          <div class="seg" role="group" aria-label="技能层级">
            <button type="button" class:on={iTier === 'user'} onclick={() => (iTier = 'user')}>
              用户级
            </button>
            <button
              type="button"
              class:on={iTier === 'project'}
              disabled={!workdir}
              title={workdir ? workdir : '当前会话还没绑工作目录'}
              onclick={() => (iTier = 'project')}
            >
              项目级
            </button>
          </div>
        </div>

        <div class="field">
          <span>技能包</span>
          <div
            class="drop"
            class:drag={iDrag}
            class:picked={hasPicked}
            role="button"
            tabindex="0"
            onclick={() => void chooseZip()}
            onkeydown={(e) => {
              if (e.key === 'Enter' || e.key === ' ') {
                e.preventDefault();
                void chooseZip();
              }
            }}
            ondragover={(e) => {
              e.preventDefault();
              iDrag = true;
            }}
            ondragleave={() => (iDrag = false)}
            ondrop={onDrop}
          >
            {#if hasPicked}
              <Icon name="file" size={15} />
              <span class="drop-name">{pickedName}</span>
              <span class="drop-size">{fmtSize(pickedSize)}</span>
              <button
                type="button"
                class="act"
                title="换一个文件"
                onclick={(e) => {
                  e.stopPropagation();
                  iPick = null;
                  iFile = null;
                }}
              >
                <Icon name="close" size={11} />
              </button>
            {:else}
              <Icon name="file" size={15} />
              <span class="drop-name">选择 .zip 技能包</span>
              <span class="drop-size">或拖进来 · 上限 8 MB</span>
            {/if}
          </div>
          <input
            bind:this={fileInput}
            type="file"
            accept=".zip,application/zip"
            hidden
            onchange={(e) => {
              pickFile((e.currentTarget as HTMLInputElement).files?.[0]);
              (e.currentTarget as HTMLInputElement).value = '';
            }}
          />
        </div>

        <label class="check">
          <input type="checkbox" bind:checked={iReplace} />
          <span>覆盖同名技能（整包替换）</span>
        </label>

        <div class="spec">
          <div class="spec-head">包格式</div>
          <pre class="spec-tree">{`my-skill/
├─ SKILL.md         必须：frontmatter 写 description
├─ scripts/         可选：脚本、命令
├─ references/      可选：参考资料
└─ assets/          可选：图片等素材`}</pre>
          <p class="spec-note">
            只放一个技能目录，<code>SKILL.md</code> 直接在根上也行。
            上传会校验格式，不合格不落盘；同名技能整包替换。
          </p>
        </div>

        {#if iErr}<div class="form-err">{iErr}</div>{/if}
      </div>

      <div class="modal-foot">
        <button type="button" class="dlg-btn" onclick={cancelInstall}>取消</button>
        <button
          type="button"
          class="dlg-btn primary"
          disabled={iBusy || !hasPicked}
          onclick={() => void install()}
        >
          {iBusy ? '安装中…' : '安装'}
        </button>
      </div>
    </div>
  </div>
{/if}

<!-- 生图 / 生视频的工具配置弹窗（点工具卡进来；保存走整份 PUT /api/config） -->
{#if genToolOpen}
  <GenToolModal tool={genToolOpen} onclose={() => (genToolOpen = null)} />
{/if}
{#if mcpEdit}
  <McpServerModal
    editIndex={mcpEditIndex}
    onclose={() => (mcpEdit = false)}
    onsaved={() => void probeMcp()}
  />
{/if}

<style>
  /* 中栏里的一个界面（跟 ChatPanel / BotsHub 同一层级），不是盖住整窗的浮层：
     左栏的任务列表照常在手边，这里只占「技能」这一块。 */
  .hub {
    --pad: clamp(16px, 2.6vw, 28px);
    --tree-w: clamp(150px, 18%, 210px);
    --color-tier-user: var(--color-success, #22c55e);
    --color-tier-project: var(--color-warning, #f59e0b);
    flex: 1 1 auto;
    min-width: 0;
    min-height: 0;
    display: flex;
    flex-direction: column;
    background: var(--color-bg);
  }

  /* 顶栏：跟 BotsHub / 中栏 `.chat-bar` 同一条 40px 口径 */
  .hub-bar {
    flex: 0 0 auto;
    display: flex;
    align-items: center;
    gap: 10px;
    height: 40px;
    padding: 0 14px;
    border-bottom: 1px solid var(--color-border-weak);
    background: var(--color-surface-sunken);
  }
  :global(html.plat-mac-projecty) .hub-bar {
    -webkit-app-region: drag;
    app-region: drag;
  }
  :global(html.plat-mac-projecty) .hub-bar.clear-lights {
    padding-left: 112px;
  }
  :global(html.plat-mac-projecty .app.fullscreen .hub-bar.clear-lights) {
    padding-left: 42px;
  }
  :global(html.plat-mac-projecty) .hub-bar button {
    -webkit-app-region: no-drag;
    app-region: no-drag;
  }
  .hub-title {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    font-size: 12.5px;
    font-weight: 600;
    color: var(--color-text);
  }
  .hub-count {
    font-family: var(--font-mono);
    font-size: 10.5px;
    font-weight: 400;
    color: var(--color-text-faint);
    font-variant-numeric: tabular-nums;
  }
  /* 详情/安装屏在标题后面接一小截面包屑，表明「这是技能列表点进来的下一屏」。 */
  .crumb {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    max-width: 40ch;
    font-weight: 500;
    color: var(--color-text-secondary);
  }
  .hub-title > .crumb::before {
    content: '/';
    margin-right: 7px;
    color: var(--color-text-faint);
    font-weight: 400;
  }
  .hub-sp {
    flex: 1;
  }
  /* tab：文字 + 选中下划线（自动化 hub .hub-tabs 同款） */
  .hub-tabs {
    display: flex;
    align-items: center;
    gap: 2px;
    height: 100%;
  }
  .hub-tabs button {
    align-self: stretch;
    padding: 0 12px;
    border: none;
    border-bottom: 2px solid transparent;
    background: transparent;
    color: var(--color-text-muted);
    font-size: 12.5px;
    cursor: pointer;
    transition:
      color var(--transition-fast),
      border-color var(--transition-fast);
  }
  .hub-tabs button:hover {
    color: var(--color-text);
  }
  .hub-tabs button.on {
    color: var(--color-text);
    font-weight: 600;
    border-bottom-color: var(--color-primary);
  }

  /* ── 工具 / MCP tab：通栏贴边（自动化 hub-body 同款 padding），卡片对齐 bot-card 结构 ── */
  .tool-body {
    padding: 16px 16px 48px;
  }
  .hub-grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(230px, 1fr));
    gap: 12px;
  }
  .tool-card {
    display: flex;
    flex-direction: column;
    gap: 6px;
    min-height: 112px;
    padding: 12px 14px;
    border: 1px solid var(--color-border-weak);
    border-radius: 8px;
    background: var(--color-surface);
    transition: border-color var(--transition-fast);
  }
  .tool-card.disabled {
    opacity: 0.55;
  }
  /* 技能卡：图标沿用档位色（项目级 / 用户级），整张卡可点进详情。 */
  .skill-card {
    cursor: pointer;
  }
  .skill-card:hover {
    border-color: var(--color-border-strong);
    background: var(--color-surface-raised);
  }
  .skill-card .tc-ico {
    background: color-mix(in srgb, var(--tier-color) 12%, transparent);
    color: var(--tier-color);
  }
  /* 技能描述在卡片里两行截断，完整版靠 title。 */
  .tc-skill-desc {
    display: -webkit-box;
    -webkit-box-orient: vertical;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    min-width: 0;
    overflow: hidden;
    font-size: 11.5px;
    line-height: 1.5;
    color: var(--color-text-muted);
    overflow-wrap: anywhere;
  }
  /* 「+」空卡片：和别的卡同尺寸、虚线边，做三个 tab 统一的添加入口。 */
  .add-card {
    align-items: center;
    justify-content: center;
    gap: 6px;
    border-style: dashed;
    background: transparent;
    color: var(--color-text-muted);
    font-size: 12px;
    cursor: pointer;
    transition:
      border-color var(--transition-fast),
      color var(--transition-fast),
      background var(--transition-fast);
  }
  .add-card:hover {
    border-color: var(--color-primary);
    color: var(--color-primary);
    background: color-mix(in srgb, var(--color-primary) 5%, transparent);
  }
  .tc-top {
    display: flex;
    align-items: center;
    gap: 9px;
    min-width: 0;
  }
  .tc-ico {
    flex: none;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 28px;
    height: 28px;
    border-radius: 7px;
    background: color-mix(in srgb, var(--color-primary) 12%, transparent);
    color: var(--color-primary);
    font-size: 14px;
    font-weight: 600;
  }
  .tc-head {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 1px;
  }
  .tc-name {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 12.5px;
    font-weight: 600;
    color: var(--color-text);
  }
  .tc-st {
    font-size: 11.5px;
    color: var(--color-text-secondary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  /* MCP 卡片的连接状态：一个点 + 一句话，颜色只给成功 / 失败，检测中留默认色。 */
  .tc-st .st-dot {
    display: inline-block;
    width: 6px;
    height: 6px;
    margin-right: 5px;
    border-radius: 50%;
    background: var(--color-text-muted);
    vertical-align: 1px;
  }
  .tc-st.st-ok {
    color: var(--color-success);
  }
  .tc-st.st-ok .st-dot {
    background: var(--color-success);
  }
  .tc-st.st-bad {
    color: var(--color-danger);
  }
  .tc-st.st-bad .st-dot {
    background: var(--color-danger);
  }
  .tc-chips {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
    min-width: 0;
  }
  .tc-chip {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    max-width: 100%;
    padding: 1px 7px;
    border-radius: 999px;
    background: var(--color-surface-sunken);
    color: var(--color-text-muted);
    font-family: var(--font-mono);
    font-size: 10.5px;
    line-height: 1.6;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .tc-chip.none {
    font-family: inherit;
  }
  /* 底栏：负边距顶到卡片内边（padding 12px 14px ⇒ -14/-12），同 bot-card 口径 */
  .tc-foot {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: 2px;
    margin: auto -14px -12px;
    padding: 5px 7px;
    border-top: 1px solid var(--color-border-weak);
    border-radius: 0 0 7px 7px;
    background: var(--color-surface-sunken);
  }
  .tc-act {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    height: 22px;
    padding: 0 6px;
    border: none;
    border-radius: 5px;
    background: transparent;
    color: var(--color-text-muted);
    font-size: 11.5px;
    cursor: pointer;
    transition:
      background var(--transition-fast),
      color var(--transition-fast);
  }
  .tc-act:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .tc-act.danger:hover {
    background: color-mix(in srgb, var(--color-danger) 12%, transparent);
    color: var(--color-danger);
  }

  /* 详情屏自己滚；宽度封顶，正文不至于拉成一条横贯全屏的带子。 */
  .scroller {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    overflow-x: clip;
    padding: 0 var(--pad);
  }

  .cat-hint {
    padding: 16px 4px;
    font-size: 12px;
    color: var(--color-text-muted);
  }
  .cat-err {
    margin: 14px 0;
    padding: 7px 9px;
    border-radius: 6px;
    background: color-mix(in srgb, var(--color-danger) 10%, transparent);
    color: var(--color-danger);
    font-size: 11.5px;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .menu-wrap {
    position: relative;
  }
  .menu {
    position: absolute;
    top: 100%;
    right: 0;
    margin-top: 4px;
    min-width: 140px;
    padding: 4px;
    border: 1px solid var(--color-border-weak);
    border-radius: 8px;
    background: var(--color-surface);
    box-shadow: 0 4px 12px rgb(0 0 0 / 0.08);
    z-index: 100;
  }
  .menu-item {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 100%;
    padding: 6px 10px;
    border: none;
    border-radius: 6px;
    background: transparent;
    color: var(--color-text);
    font-size: 12px;
    text-align: left;
    cursor: pointer;
    transition: background var(--transition-fast);
  }
  .menu-item:hover {
    background: var(--color-surface-raised);
  }
  .menu-item.danger:hover {
    background: color-mix(in srgb, var(--color-danger) 10%, transparent);
    color: var(--color-danger);
  }

  /* ── 第二屏：详情（头部压扁 + 文件菜单 + 正文） ── */
  .detail {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
  }
  .d-head {
    flex: 0 0 auto;
    padding: 11px var(--pad) 9px;
    border-bottom: 1px solid var(--color-border-weak);
  }
  .d-title-row {
    display: flex;
    align-items: baseline;
    flex-wrap: wrap;
    gap: 4px 10px;
    min-width: 0;
  }
  .d-title {
    margin: 0;
    font-size: 15.5px;
    font-weight: 600;
    line-height: 1.35;
    color: var(--color-text);
  }
  .d-meta {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 5px;
    font-size: 10.5px;
    letter-spacing: 0.04em;
    color: var(--color-text-muted);
  }
  .doc-tier {
    color: var(--color-text-secondary);
  }
  .doc-sep {
    color: var(--color-text-faint);
  }
  .doc-key {
    font-family: var(--font-mono);
    font-size: 10.5px;
    letter-spacing: 0;
    color: var(--color-text-muted);
  }
  /* 说明默认裁三行：长描述会把正文整块顶出屏幕（2026-10-26 用户：「顶部占的空间太大」）。
     ⚠️ `.d-desc` 基类**不能写 `display:block`** —— 那会把 `.d-desc.clamp` 的 `-webkit-box`
     盖掉（特异度相同、基类写在后），clamp 失效、描述整个铺开。装得下时不加 `clamp`，
     看起来就是一段普通文字（`display` 回落到 button 默认的 inline-block，独占一行靠 `width:100%`）。 */
  .d-desc {
    width: 100%;
    margin: 4px 0 0;
    padding: 0;
    border: none;
    background: none;
    text-align: left;
    font-family: inherit;
    max-width: 92ch;
    font-size: 12px;
    line-height: 1.55;
    color: var(--color-text-secondary);
  }
  /* 最多三行，超出省略号裁掉。`.open` 时 `display` 回到基类 ⇒ 展开成全文。 */
  .d-desc.clamp:not(.open) {
    display: -webkit-box;
    -webkit-box-orient: vertical;
    -webkit-line-clamp: 3;
    line-clamp: 3;
    overflow: hidden;
    white-space: normal;
    overflow-wrap: anywhere;
    cursor: pointer;
  }
  .d-desc.clamp:not(.open):hover {
    color: var(--color-text);
  }
  .d-desc-toggle {
    margin: 2px 0 0;
    padding: 0;
    border: none;
    background: none;
    font-size: 11px;
    color: var(--color-primary);
    cursor: pointer;
  }
  .d-desc-toggle:hover {
    color: var(--color-primary-strong);
  }

  .d-body {
    flex: 1;
    min-height: 0;
    display: flex;
  }

  /* 紧凑操作：22px 高、无边框，hover 才起底色 */
  .act {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    height: 22px;
    padding: 0 6px;
    border: 1px solid transparent;
    border-radius: 5px;
    background: transparent;
    color: var(--color-text-muted);
    font-size: 11px;
    white-space: nowrap;
    cursor: pointer;
    transition:
      color var(--transition-fast),
      background var(--transition-fast);
  }
  .act:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .act:disabled {
    opacity: 0.45;
    cursor: default;
  }

  /* ── 包内容：文件菜单 + 预览 ── */
  .tree {
    flex: 0 0 var(--tree-w);
    min-height: 0;
    overflow-y: auto;
    overflow-x: clip;
    padding: 10px 0 16px;
    border-right: 1px solid var(--color-border-weak);
    background: var(--color-surface-aside);
    scrollbar-width: thin;
  }
  .tree-root {
    display: flex;
    align-items: center;
    gap: 5px;
    padding: 0 10px 7px;
    color: var(--color-text-muted);
  }
  .tree-root :global(.ico) {
    flex: none;
  }
  .tree-root-name {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-family: var(--font-mono);
    font-size: 10.5px;
  }
  .tree-n {
    flex: none;
    margin-left: auto;
    font-family: var(--font-mono);
    font-size: 9.5px;
    color: var(--color-text-faint);
    font-variant-numeric: tabular-nums;
  }
  /* 目录栏折叠钮：贴在 tree-root 右缘，hover 才浮出来 */
  .tree-fold {
    flex: none;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 18px;
    height: 18px;
    margin-left: 4px;
    border: none;
    border-radius: 4px;
    background: transparent;
    color: var(--color-text-faint);
    cursor: pointer;
    opacity: 0;
    transition: opacity var(--transition-fast), background var(--transition-fast);
  }
  .tree-root:hover .tree-fold,
  .tree-fold:focus-visible {
    opacity: 1;
  }
  .tree-fold:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  /* 收起后只剩的窄缝：整条可点，再展开 */
  .tree-rail {
    flex: 0 0 26px;
    min-height: 0;
    display: flex;
    align-items: flex-start;
    justify-content: center;
    padding: 10px 0 0;
    border: none;
    border-right: 1px solid var(--color-border-weak);
    background: var(--color-surface-aside);
    color: var(--color-text-faint);
    cursor: pointer;
    transition: background var(--transition-fast), color var(--transition-fast);
  }
  .tree-rail:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .tree-dir {
    padding: 5px 10px 3px calc(10px + var(--d) * 12px);
    font-family: var(--font-mono);
    font-size: 10.5px;
    color: var(--color-text-faint);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .tree-file {
    display: block;
    width: calc(100% - 10px);
    max-width: calc(100% - 10px);
    margin: 0 5px;
    padding: 4px 5px 4px calc(5px + var(--d) * 12px);
    border: none;
    border-radius: 4px;
    background: transparent;
    color: var(--color-text-muted);
    font-family: var(--font-mono);
    font-size: 11px;
    line-height: 15px;
    text-align: left;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
    cursor: pointer;
    transition:
      background var(--transition-fast),
      color var(--transition-fast);
  }
  .tree-file:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .tree-file.on {
    background: var(--color-surface-raised);
    color: var(--color-primary-strong);
  }

  .pane {
    flex: 1;
    min-width: 0;
    min-height: 0;
    display: flex;
    flex-direction: column;
  }
  .pane-bar {
    flex: none;
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 7px var(--pad);
    border-bottom: 1px solid var(--color-border-weak);
    font-family: var(--font-mono);
    font-size: 10.5px;
    color: var(--color-text-muted);
  }
  .pane-path {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .pane-size {
    flex: none;
    margin-left: auto;
    color: var(--color-text-faint);
    font-variant-numeric: tabular-nums;
  }
  .img-wrap {
    display: flex;
    justify-content: center;
    padding: 24px 0;
  }
  .img-wrap img {
    max-width: 100%;
    max-height: calc(100vh - 300px);
    border: 1px solid var(--color-border-weak);
    border-radius: 6px;
    background: var(--color-surface-sunken);
    object-fit: contain;
  }

  .doc-body {
    max-width: 880px;
    margin: 0 auto;
    padding: 20px 0 56px;
  }
  .file-text {
    max-width: 880px;
    margin: 0;
    font-family: var(--font-mono);
    font-size: 11.5px;
    line-height: 1.65;
    color: var(--color-text-secondary);
    white-space: pre-wrap;
    word-break: break-word;
  }

  /* ── 渲染后的正文 ── */
  /* 正文行宽比 880 的列窄，但左对齐同一列，不居中错位 */
  .md {
    max-width: 760px;
    font-size: 13.5px;
    line-height: 1.78;
    color: var(--color-text);
    word-break: break-word;
  }
  .md :global(p) {
    margin: 0 0 12px;
  }
  .md :global(p:last-child) {
    margin-bottom: 0;
  }
  .md :global(h1) {
    margin: 26px 0 10px;
    font-size: 18px;
    font-weight: 600;
    line-height: 1.35;
  }
  .md :global(h2) {
    margin: 30px 0 10px;
    padding-top: 14px;
    border-top: 1px solid var(--color-border-weak);
    font-size: 15px;
    font-weight: 600;
    line-height: 1.45;
  }
  .md :global(h2:first-child) {
    margin-top: 0;
    padding-top: 0;
    border-top: 0;
  }
  .md :global(h3) {
    margin: 22px 0 8px;
    font-size: 13.5px;
    font-weight: 600;
    line-height: 1.45;
  }
  .md :global(h4) {
    margin: 18px 0 6px;
    font-size: 13px;
    font-weight: 600;
  }
  .md :global(strong) {
    font-weight: 600;
  }
  .md :global(ul),
  .md :global(ol) {
    margin: 0 0 12px;
    padding-left: 22px;
  }
  .md :global(li) {
    margin: 3px 0;
  }
  .md :global(li > p) {
    margin: 0;
  }
  .md :global(code) {
    padding: 1px 5px;
    border: 1px solid var(--color-border-weak);
    border-radius: 4px;
    background: var(--color-surface-sunken);
    font-family: var(--font-mono);
    font-size: 11.5px;
    color: var(--color-text-secondary);
  }
  .md :global(pre) {
    margin: 12px 0;
    padding: 12px 14px;
    border: 1px solid var(--color-border-weak);
    border-radius: 6px;
    background: var(--color-surface-sunken);
    overflow-x: auto;
  }
  .md :global(pre code) {
    padding: 0;
    border: 0;
    background: none;
    font-size: 11.5px;
    line-height: 1.6;
    color: var(--color-text-secondary);
  }
  .md :global(blockquote) {
    margin: 12px 0;
    padding: 2px 0 2px 14px;
    border-left: 2px solid var(--color-border-strong);
    color: var(--color-text-secondary);
  }
  .md :global(hr) {
    margin: 22px 0;
    border: 0;
    border-top: 1px solid var(--color-border-weak);
  }
  .md :global(table) {
    width: 100%;
    margin: 12px 0;
    border-collapse: collapse;
    font-size: 12.5px;
  }
  .md :global(th),
  .md :global(td) {
    padding: 6px 10px;
    border: 1px solid var(--color-border-weak);
    text-align: left;
    vertical-align: top;
  }
  .md :global(th) {
    background: var(--color-surface-raised);
    font-weight: 600;
  }
  .md :global(a) {
    color: var(--color-primary);
    text-decoration: underline;
    text-underline-offset: 2px;
  }
  .md :global(img) {
    max-width: 100%;
    border-radius: 4px;
  }

  /* ── 安装弹窗（外壳对齐「添加连接」那一套） ── */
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
    max-width: 460px;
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
    width: 24px;
    height: 24px;
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--color-text-muted);
    cursor: pointer;
    transition:
      background var(--transition-fast),
      color var(--transition-fast);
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
    gap: 14px;
    padding: 18px;
  }
  .modal-foot {
    flex: none;
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: 8px;
    padding: 14px 18px;
    border-top: 1px solid var(--color-border-weak);
  }
  .f-desc {
    margin: 0;
    font-size: 12px;
    line-height: 1.6;
    color: var(--color-text-secondary);
  }
  .modal-body code {
    padding: 1px 5px;
    border: 1px solid var(--color-border-weak);
    border-radius: 4px;
    background: var(--color-surface-sunken);
    font-family: var(--font-mono);
    font-size: 11px;
    color: var(--color-text-secondary);
  }
  .field {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .field > span {
    font-size: 11.5px;
    color: var(--color-text-muted);
  }
  .seg {
    display: inline-flex;
    gap: 2px;
    padding: 2px;
    border: 1px solid var(--color-border-weak);
    border-radius: 7px;
    background: var(--color-surface-sunken);
    align-self: flex-start;
  }
  .seg button {
    height: 24px;
    padding: 0 12px;
    border: none;
    border-radius: 5px;
    background: transparent;
    color: var(--color-text-muted);
    font-size: 11.5px;
    cursor: pointer;
  }
  .seg button.on {
    background: var(--color-surface-raised);
    color: var(--color-text);
  }
  .seg button:disabled {
    opacity: 0.4;
    cursor: default;
  }

  /* 拖放区：虚线框在「等待输入」时才有意义；选好后是实底 + 文件名 */
  .drop {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
    height: 46px;
    padding: 0 12px;
    border: 1px dashed var(--color-border);
    border-radius: 7px;
    background: var(--color-surface-sunken);
    color: var(--color-text-muted);
    font-size: 12px;
    cursor: pointer;
    transition:
      border-color var(--transition-fast),
      background var(--transition-fast);
  }
  .drop:hover,
  .drop.drag {
    border-color: var(--color-primary);
    color: var(--color-text-secondary);
  }
  .drop.picked {
    border-style: solid;
    border-color: var(--color-border-weak);
    background: var(--color-surface);
  }
  .drop-name {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--color-text);
  }
  .drop-size {
    flex: none;
    margin-left: auto;
    font-family: var(--font-mono);
    font-size: 10.5px;
    color: var(--color-text-faint);
  }
  .drop .act {
    flex: none;
    margin-right: -4px;
  }
  .check {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    font-size: 11.5px;
    color: var(--color-text-secondary);
    cursor: pointer;
    align-self: flex-start;
  }
  .check input {
    accent-color: var(--color-primary);
  }

  /* 格式说明：代码块同一套观感，注释用淡一档的字 */
  .spec {
    border: 1px solid var(--color-border-weak);
    border-radius: 7px;
    background: var(--color-surface-sunken);
    overflow: hidden;
  }
  .spec-head {
    padding: 7px 12px;
    border-bottom: 1px solid var(--color-border-weak);
    font-size: 10.5px;
    letter-spacing: 0.08em;
    color: var(--color-text-muted);
  }
  .spec-tree {
    margin: 0;
    padding: 11px 12px;
    font-family: var(--font-mono);
    font-size: 11px;
    line-height: 1.75;
    color: var(--color-text-secondary);
    overflow-x: auto;
  }
  .spec-note {
    margin: 0;
    padding: 0 12px 11px;
    font-size: 11px;
    line-height: 1.65;
    color: var(--color-text-muted);
  }

  .form-err {
    padding: 7px 9px;
    border-radius: 6px;
    background: color-mix(in srgb, var(--color-danger) 10%, transparent);
    color: var(--color-danger);
    font-size: 11.5px;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }

  /* ── 空 / 加载 / 错误 ── */
  .state {
    flex: 1;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 9px;
    padding: 32px;
    font-size: 12.5px;
    color: var(--color-text-muted);
    text-align: center;
  }
  .state.err {
    color: var(--color-danger);
  }
  /* 图标：原来是一圈 1px 细边的 38px 圆圈，图标又细又小，读起来像占位符（2026-11-14 用户：「icon 很丑」）。
     改成一块琥珀圆角砖 —— 品牌色淡底 + 同色描边 + 22px 琥珀线条，像一枚封泥，比圆圈有分量。 */
  .state-ico {
    display: grid;
    place-items: center;
    width: 52px;
    height: 52px;
    margin-bottom: 14px;
    border: 1px solid color-mix(in srgb, var(--color-primary) 26%, transparent);
    border-radius: 15px;
    background: var(--color-primary-soft);
    color: var(--color-primary);
  }
  .state.err .state-ico {
    border-color: color-mix(in srgb, var(--color-danger) 26%, transparent);
    background: color-mix(in srgb, var(--color-danger) 9%, transparent);
    color: var(--color-danger);
  }

  .card:focus-visible,
  .act:focus-visible,
  .bar-btn:focus-visible,
  .tree-file:focus-visible,
  .seg button:focus-visible,
  .drop:focus-visible {
    outline: none;
    box-shadow: var(--color-focus-ring);
  }

  /* 中栏窄了（窗口小 / 左栏拖宽）：文件菜单和留白一起收，正文不被挤成一条。 */
  @media (max-width: 1180px) {
    .hub {
      --pad: 14px;
      --tree-w: 148px;
    }
  }
  @media (max-width: 980px) {
    .doc-body,
    .file-text {
      padding-bottom: 40px;
    }
  }
</style>
