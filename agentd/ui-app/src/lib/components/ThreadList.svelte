<script lang="ts">
  // 左栏任务列表：**三类任务各一组**（2026-10-22 用户拍板）——
  //   定时任务 / 机器人 / 其他任务（按工作目录分组）。
  // 组头都可折叠；搜索时三组一起过滤、并且强制展开（结果本来就少，再收起来没意义）。
  //
  // 长相（2026-10-22 第二版，用户：「分组标题前面加 icon，分组下面的任务只需要有标题，
  // 其他乱七八糟的去掉，定时任务/机器人的状态用呼吸灯颜色区分，任务右侧展示时间」）：
  //   组头 = [icon] 名字 ……… 条数 [caret]
  //   条目 = [客户端图标] 标题 ……… 时间（定时任务那条是 [呼吸灯] —— 状态比客户端更该看见）
  // 条目**只有一行** —— 状态走灯色，不再写「飞书 · 在线」「10-26 09:00 · 已停用」那种第二行。
  //
  // ⚠️ 「···」菜单（重命名 / 在 Finder 中显示 / 删除）给普通会话和群会话：两者底层都是
  //    thread，重命名 / 删除接口对 im-* 同样生效。群会话删除只清空历史，下次群里 @ 会重建 ——
  //    确认文案里已写明。定时任务的增删改仍在它自己的卡片上，别在这儿开第二套。
  //
  // ⚠️ 定时任务的专属会话被后端 `list_threads` 剔掉了（它们只该从「定时任务」进），
  //    所以这里的定时任务组是**直接读 `jobs`**，不是从会话列表里捞。
  import { onMount } from 'svelte';
  import {
    threads,
    chat,
    openThread,
    deleteThread,
    renameThread,
    newThread
  } from '$lib/stores/chat.svelte';
  import { cfg, activeConnection } from '$lib/stores/app.svelte';
  import { pathName } from '$lib/fsPath';
  import {
    centerView,
    runView,
    botCards,
    botName,
    botStatus,
    botPlatformLabel,
    jobs,
    openBotTimeline,
    openScheduleThread,
    selectSchedule,
    showBotsHub,
    showChat,
    toggleJob,
    removeJob,
    type BotCard
  } from '$lib/stores/bots.svelte';
  import { cronTone, fmtAt } from '$lib/schedule';
  import { relTime } from '$lib/time';
  import type { ImOrphanItem, Schedule, Thread } from '$lib/api/client';
  import { askConfirm, askInput } from '$lib/dialog.svelte';
  import { api } from '$lib/api/client';
  import { pushError } from '$lib/stores/errors.svelte';
  import Icon from '$lib/components/Icon.svelte';
  import Loading from '$lib/components/Loading.svelte';
  import PlatformIcon from '$lib/components/PlatformIcon.svelte';

  /** 组头图标只用到这三个，别为了一个图标去引 Icon 的联合类型。 */
  type GroupIcon = 'clock' | 'bot' | 'folder';

  let { q = '' }: { q?: string } = $props();

  // ── 组折叠：键 = 'cron' / 'bots' / 'dir:<绝对路径>'，值 = true 折叠 ──
  let collapsed = $state<Record<string, boolean>>({});
  const isCollapsed = (k: string) => !q.trim() && !!collapsed[k];
  function toggleGroup(k: string) {
    collapsed = { ...collapsed, [k]: !collapsed[k] };
  }

  // ── 目录组「查看更多」：默认只露前 5 条，多出来的收在按钮后面（2026-11-16 用户）──
  // 键 = 目录路径。搜索时不截断（跟 isCollapsed 同一口径，结果本来就少）；
  // 当前打开的那条即使在 5 条之外也强制露出，免得一进应用看不到自己在看的那条。
  const MORE_LIMIT = 5;
  let expandedDirs = $state<Record<string, boolean>>({});
  function toggleMore(dir: string) {
    expandedDirs = { ...expandedDirs, [dir]: !expandedDirs[dir] };
  }

  // ── 「···」更多操作菜单：重命名 / 在 Finder 中显示 / 删除 ──
  // 普通会话和群会话共用一份（2026-10-26 用户：群会话也要三点菜单）；
  // `im` = 群会话，删除确认要带「下次 @ 会重建」的提醒。
  let menu = $state<{
    id: string;
    title: string;
    workdir?: string;
    x: number;
    y: number;
    im?: boolean;
  } | null>(null);

  // ── 定时任务条目的「···」菜单（修改 / 启用·禁用 / 删除）──
  // 这三件事和卡片上那套是**同一批 store 函数**（toggleJob / removeJob）——
  // 确认文案和写回口径只有一份，左栏和卡片不会漂。
  // ⚠️ 机器人群条目**没有**「···」（2026-10-23 用户：机器人组平铺群任务，配置归卡片）——
  //    机器人的增删改在 hub 的卡片上，不在这里开第二套。
  let imenu = $state<{
    key: string;
    title: string;
    enabled: boolean;
    x: number;
    y: number;
  } | null>(null);

  function openIMenu(e: MouseEvent, key: string, title: string, enabled: boolean) {
    e.stopPropagation(); // 不然冒到 document，菜单刚开就被 off() 关掉
    const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
    imenu = { key, title, enabled, x: r.right, y: r.bottom + 4 };
  }

  async function iMenuAct(act: 'edit' | 'toggle' | 'del') {
    const m = imenu;
    imenu = null;
    if (!m) return;
    const j = (jobs.items ?? []).find((x) => x.id === m.key);
    if (!j) return;
    if (act === 'edit') {
      // 「修改」= 打开 hub 里的配置弹窗（`SchedulePanel` 就挂在那儿）
      selectSchedule(j.id);
      showBotsHub();
    } else if (act === 'toggle') {
      await toggleJob(j, !j.enabled);
    } else {
      await removeJob(j);
    }
  }

  // ── 工作目录分组的「···」菜单（打开文件夹 / 从列表中删除）──
  // 跟会话的「···」是两套：那个作用于**一条会话**，这个作用于**整个目录分组**。
  let gmenu = $state<{ dir: string; label: string; x: number; y: number } | null>(null);
  function openGMenu(e: MouseEvent, dir: string) {
    e.stopPropagation(); // 不然冒到 document，菜单刚开就被 off() 关掉
    const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
    gmenu = { dir, label: baseName(dir), x: r.right, y: r.bottom + 4 };
  }

  /** 分组菜单的两件事。删除 = 把这个目录下的会话全部从列表移除（磁盘文件不动）。 */
  async function groupAct(act: 'reveal' | 'del') {
    const m = gmenu;
    gmenu = null;
    if (!m) return;
    if (act === 'reveal') {
      try {
        await api.fsReveal(m.dir, '.');
      } catch (e) {
        pushError('ui', `打不开：${e instanceof Error ? e.message : e}`);
      }
      return;
    }
    const items = groups.find((g) => g.dir === m.dir)?.items ?? [];
    if (items.length === 0) return;
    const running = items.filter((t) => threads.live[t.id] === 'running').length;
    const warn = running > 0 ? `其中 ${running} 个正在执行，会先中断。` : '';
    const ok = await askConfirm(
      '从列表中删除',
      `「${m.label}」下 ${items.length} 个任务的会话历史会被删除，磁盘上的文件不受影响。${warn}`,
      { ok: '删除', danger: true }
    );
    if (!ok) return;
    // 这一批里有正在执行的 ⇒ 一次确认后统一带 force（后端会逐个停掉再删）。
    for (const t of items) await deleteThread(t.id, running > 0);
  }

  /** 在某个目录下新建任务 = 顶部「新建任务」+ 预先选中该目录。 */
  function newTaskIn(dir: string) {
    showChat();
    newThread(dir === '未设目录' ? '' : dir);
  }
  function openMenu(
    e: MouseEvent,
    t: { id: string; title: string; workdir?: string | null },
    im = false
  ) {
    e.stopPropagation(); // 不然这次点击冒到 document，菜单刚开就被关掉
    menu = {
      id: t.id,
      title: t.title,
      workdir: t.workdir ?? undefined,
      x: e.clientX,
      y: e.clientY,
      im
    };
  }
  onMount(() => {
    const off = () => {
      menu = null;
      gmenu = null;
      imenu = null;
    };
    const key = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && menu) {
        menu = null;
        e.stopPropagation();
      }
    };
    document.addEventListener('click', off);
    document.addEventListener('keydown', key, true);
    return () => {
      document.removeEventListener('click', off);
      document.removeEventListener('keydown', key, true);
    };
  });

  async function menuAct(act: 'rename' | 'reveal' | 'del') {
    const m = menu;
    menu = null;
    if (!m) return;
    if (act === 'rename') {
      const v = await askInput({ title: '重命名任务', initial: m.title });
      if (v && v !== m.title) await renameThread(m.id, v);
    } else if (act === 'reveal' && m.workdir) {
      // 「在 Finder 中显示」= 打开这条会话的工作目录。
      try {
        await api.fsReveal(m.workdir, '.');
      } catch (e) {
        pushError('ui', `打不开：${e instanceof Error ? e.message : e}`);
      }
    } else if (act === 'del') {
      await confirmDelete({ id: m.id, title: m.title }, m.im);
    }
  }

  /** 点会话 = 切回会话视图（机器人·定时任务页里点左边列表，中栏得跟着回来） */
  function open(id: string) {
    showChat();
    openThread(id);
  }

  /** 这一行要不要上那颗「有结果没看」的橙点（2026-11-06 用户）。
   *
   * 四类条目（普通会话 / 群会话 / 已解绑 / 定时任务）共用这一个判据：
   *  · `unread` —— 后端 `Thread::unread`，这一轮跑完了而你还没打开过（成功 / 失败 / 被停都算）；
   *  · `!active` —— 你**正看着**这一行就不点亮（定时任务那行的显示态挂在 job 上，
   *    点开要等下一拍任务轮询才翻，先按住不让它闪）；
   *  · `!spinning` —— 正在跑的那一拍是转圈，跑完才是橙点，同一格不叠两个标记。 */
  function showDot(unread: boolean | undefined, active: boolean, spinning: boolean): boolean {
    return !!unread && !active && !spinning;
  }

  /** 删除是不可逆的（会话历史一起没）—— 先问一句，别点错一下就没了。
      正在执行的：确认键写「中断并删除」，确认后先停再删。
      群会话：删了不拉黑群，下次 @ 会以新会话重建 —— 文案得说清（2026-10-26 用户）。 */
  async function confirmDelete(t: { id: string; title: string }, im = false) {
    const name = t.title || '未命名会话';
    // 群会话删除提醒（精简）：下次 @ 会重建，要彻底移除得解绑群。
    const imNote = im ? '下次群里 @ 机器人会重新出现，彻底移除请解绑该群。' : '';
    const live = threads.live[t.id];
    // 删的要是**中栏正开着的那条群会话**，删完得把中栏一起收掉 —— 否则左栏条目没了、
    // 中栏还挂着它的时间线（2026-10-27 用户：「选中一个会话然后删除，中栏还停留在
    // 老会话记录上」）。普通会话不用管：`deleteThread` 里 `newThread()` 已经清干净。
    const opened = im && runView.chatId !== '' && threads.im_items.some(
      (x) => x.id === t.id && x.bot === runView.bot && x.chat_id === runView.chatId
    );
    const after = (gone: boolean) => {
      if (!gone || !opened) return;
      // 先把「正在看哪个群」清掉（`showChat()` 会连 centerView 一起切 —— 用户在 hub 里
      // 顺手删的时候不该被拽回对话，所以这里只动 runView）。
      runView.bot = '';
      runView.chatId = '';
      // 对话区也清空：群时间线没了，但底下可能还压着上一条普通会话的内容。
      if (centerView.view === 'chat') newThread();
    };
    if (live === 'running') {
      const ok = await askConfirm(
        '删除会话',
        `「${name}」还在执行，会被中断。${imNote}`,
        { ok: '中断并删除', danger: true }
      );
      if (ok) after(await deleteThread(t.id, true));
      return;
    }
    const ok = await askConfirm(
      '删除会话',
      `「${name}」的会话历史会被删除。${imNote}`,
      { ok: '删除', danger: true }
    );
    if (ok) after(await deleteThread(t.id));
  }

  /** 长标题 hover 时在其自身盒子内匀速横向滚动展示（scrollLeft 动画，不改动布局，
      所以不会撑破侧栏、也不会压到右侧的删除/更多操作按钮）；离开即复位回省略号态。 */
  const titleRafs = new WeakMap<HTMLElement, number>();
  function titleEnter(e: MouseEvent) {
    const el = e.currentTarget as HTMLElement;
    const diff = el.scrollWidth - el.clientWidth;
    if (diff <= 2) return;
    el.style.textOverflow = 'clip';
    const dur = (diff / 36) * 1000; // 36px/s 匀速
    const t0 = performance.now();
    const tick = (now: number) => {
      const p = (now - t0 - 350) / dur; // 350ms 起步停顿，先看清楚开头
      if (p >= 0) el.scrollLeft = diff * Math.min(1, p);
      if (p < 1) titleRafs.set(el, requestAnimationFrame(tick));
    };
    titleRafs.set(el, requestAnimationFrame(tick));
  }
  function titleLeave(e: MouseEvent) {
    const el = e.currentTarget as HTMLElement;
    const raf = titleRafs.get(el);
    if (raf !== undefined) cancelAnimationFrame(raf);
    el.scrollLeft = 0;
    el.style.textOverflow = '';
  }

  // ── 搜索过滤：三类共用同一把尺子（标题不区分大小写包含）──
  const ql = $derived(q.trim().toLowerCase());
  const hit = (s: string) => !ql || s.toLowerCase().includes(ql);

  // 定时任务组：只看当前连接的（任务创建时就绑定一条连接，跨连接看见等于串身份），再叠标题过滤。
  // 专属会话不在 `threads` 里，所以直接读 jobs。
  const scheds = $derived(
    (jobs.items ?? []).filter((j) => j.connection === activeConnection.name && hit(j.title))
  );

  // 机器人组：**直接平铺机器人做的会话任务**（2026-10-23 用户：「机器人做的会话任务
  // 作为条目」「左侧栏除了菜单就是任务会话」）。数据源 = 后端 `threads.im_items`
  // （一群一条群会话，标题是首条派活生成的会话标题，**不是**群名 / 项目名）。
  // 状态灯读这个机器人的在线态（同一个机器人的几个群共用一盏灯）；card 用来拿
  // 机器人显示名（搜「小朴」也能命中它名下的群会话）。
  type GroupTask = {
    key: string;
    id: string;
    workdir?: string | null;
    card: BotCard | null;
    chatId: string;
    statusKey: string;
    label: string;
    /// 群名（空串 = 后端也没拿到，界面上回落显示 `label` = 会话标题）。
    /// ⚠️ 绝不拿 `chatId` 顶上（2026-10-27 用户：「一定不要在列表中直接显示 chatid」）。
    chatName: string;
    updatedAt: string;
    /// 这一行的橙点（跑完没看）—— 判据在会话上（后端 `Thread::unread`）。
    unread: boolean;
  };
  /// 左栏这一行显示什么：**群名优先，其次会话标题**。
  ///
  /// ⚠️ 两条兜底里都**没有 `chatId`**（2026-10-27 用户：「一定不要在列表中直接显示
  ///    chatid」）—— `oc_xxx` / `wr_xxx` 那串对用户是纯噪音，认不出是哪个群反而更乱。
  ///    真认不出来时显示会话标题，至少还知道那个群在聊什么。
  function shownName(g: { chatName: string; label: string }): string {
    return g.chatName || g.label;
  }

  const groupTasks = $derived.by(() => {
    const out: GroupTask[] = [];
    const cardOf = new Map(botCards().map((c) => [c.statusKey, c]));
    for (const t of threads.im_items) {
      const card = cardOf.get(t.bot) ?? null;
      const label = t.title || '未命名群会话';
      if (!hit(label) && !(card && hit(botName(card)))) continue;
      out.push({
        key: `${t.bot}::${t.chat_id}`,
        id: t.id,
        workdir: t.workdir,
        card,
        chatId: t.chat_id,
        statusKey: t.bot,
        label,
        chatName: (t.chat_name ?? '').trim(),
        updatedAt: t.updated_at,
        unread: t.unread
      });
    }
    return out;
  });

  // 会话组：搜索时平铺，平时按目录分组
  const shown = $derived(threads.items.filter((t) => hit(t.title)));

  // 机器人组底部：**已解绑**的群会话（配置里算不出它属于哪个机器人哪个群 —— 群在飞书 /
  // 企微端被解散了、机器人被删了、换了 app_id / `chat_id`、或者连接改了名）。
  // 以前后端直接静默丢掉 ⇒ 磁盘上留着垃圾、界面上看不见也删不掉；现在单列一节，带删除按钮。
  const orphans = $derived((threads.im_orphans ?? []).filter((t) => hit(t.title || '未命名会话')));

  // 无人值守的**承接会话**（`Connection.unattended_thread`）：扫描挑中的活都进这条会话执行。
  // 左栏给它一枚盾牌 + 淡底，一眼能看出「这条是自动化在用」。
  const unattendedId = $derived(
    ((cfg.data?.connection ?? []).find((c) => c.name === activeConnection.name)?.unattended_thread ?? '').trim()
  );

  // ── 按目录分组（2026-10-22 用户：「侧边栏任务列表确实需要按目录分组显示了」）──
  // 连接默认目录：会话没设任务级目录时就归到它名下（与后端 run_manual 的两级取值同一口径）。
  const connDefault = $derived(
    ((cfg.data?.connection ?? []).find((c) => c.name === activeConnection.name)?.workdir ?? '').trim()
  );

  /** 有效目录 = 会话的任务级目录优先，回落连接默认目录。 */
  function effDir(t: Thread): string {
    return (t.workdir ?? '').trim() || connDefault;
  }

  /** 组头显示名：目录 basename（完整路径放 title 上，hover 可见）。 */
  function baseName(dir: string): string {
    return dir === '未设目录' ? dir : pathName(dir);
  }

  // 组内保持后端 updated_at desc 的原相对顺序；组顺序 = 组里最新那条首次出现的顺序。
  const groups = $derived.by(() => {
    const out: { dir: string; items: Thread[] }[] = [];
    const idx = new Map<string, number>();
    for (const t of shown) {
      const d = effDir(t) || '未设目录';
      let i = idx.get(d);
      if (i === undefined) {
        i = out.length;
        idx.set(d, i);
        out.push({ dir: d, items: [] });
      }
      out[i].items.push(t);
    }
    return out;
  });

  /** 每个目录组实际显示的条目 + 被折叠数。
   *  搜索 / 展开 → 全露；否则前 5 条，外加「当前打开的那条」（哪怕排在 5 条之后）。 */
  const dirViews = $derived(
    groups.map((g) => {
      const all = g.items.length <= MORE_LIMIT;
      const open = !all && !!expandedDirs[g.dir];
      if (q.trim() || open || all) {
        return { ...g, shown: g.items, hidden: 0, open };
      }
      const shown = g.items.slice(0, MORE_LIMIT);
      // 当前打开的那条排在 5 条之外 ⇒ 补进来（避免看不到自己在看的那条）。
      const active = g.items.find((t) => t.id === chat.selectedId);
      if (active && !shown.some((t) => t.id === active.id)) shown.push(active);
      return { ...g, shown, hidden: g.items.length - shown.length, open };
    })
  );

  /** 相对时间：`刚刚` / `N 分钟前` / `N 小时前` / `N 天前` / 日期。
   *  ⚠️ 实现搬到了 `$lib/time`（全局搜索面板也要显示同一个口径），这里只留调用。 */

  /** 定时任务右缘：下次什么时候跑（跑不了 / 停用就不写 —— 灯已经说明了）。 */
  function schedWhen(j: Schedule): string {
    if (j.problem || !j.enabled) return '';
    return fmtAt(j.next_run_at);
  }

  const nothing = $derived(
    !threads.loading &&
      scheds.length === 0 &&
      groupTasks.length === 0 &&
      orphans.length === 0 &&
      shown.length === 0
  );
</script>

<div class="threads">
  <div class="th-list">
    {#if threads.loading && threads.items.length === 0 && !jobs.items}
      <div class="th-hint"><Loading /></div>
    {:else if threads.error}
      <div class="th-hint err">{threads.error}</div>
    {:else if nothing}
      <div class="th-empty">
        <span class="th-empty-ico"><Icon name={ql ? 'search' : 'chat-plus'} size={14} /></span>
        <span class="th-empty-t">{ql ? '没有匹配的任务' : '还没有任务'}</span>
      </div>
    {:else}
      <!-- ── 1. 定时任务 ── -->
      {#if scheds.length}
        {@render groupHead('cron', 'clock', '定时任务')}
        {#if !isCollapsed('cron')}
          {#each scheds as j (j.id)}
            {@render schedItem(j)}
          {/each}
        {/if}
      {/if}

      <!-- ── 2. 机器人：直接平铺群任务（一条 = 某机器人的一个群）── -->
      {#if groupTasks.length || orphans.length}
        {@render groupHead('bots', 'bot', '机器人')}
        {#if !isCollapsed('bots')}
          {#each groupTasks as g (g.key)}
            {@render botGroupItem(g)}
          {/each}
          {#if orphans.length}
            <div class="th-sub" title="这些群会话在当前机器人配置里已经找不到对应的群了">
              已解绑 {orphans.length}
            </div>
            {#each orphans as o (o.id)}
              {@render orphanItem(o)}
            {/each}
          {/if}
        {/if}
      {/if}

      <!-- ── 3. 其他任务：按工作目录分组 ── -->
      {#each dirViews as g (g.dir)}
        {@render groupHead(`dir:${g.dir}`, 'folder', baseName(g.dir), g.dir, g.dir)}
        {#if !isCollapsed(`dir:${g.dir}`)}
          {#each g.shown as t (t.id)}
            {@render threadItem(t)}
          {/each}
          {#if !q.trim() && (g.hidden > 0 || g.open)}
            <button
              class="th-more-row"
              onclick={() => toggleMore(g.dir)}
              title={g.open ? '收起多出来的会话' : `还有 ${g.hidden} 条会话`}
            >
              {g.open ? '收起' : `查看更多 (${g.hidden})`}
            </button>
          {/if}
        {/if}
      {/each}
    {/if}
  </div>
</div>

<!-- 组头：[图标/▾] 名字 ……… [···] [＋]
     · 箭头在**最前面**且**只在 hover 时**出现：它和左边的图标**共用同一个 14px 槽**
       （图标淡出、箭头淡入）。这样名字不会被顶来顶去，静止态跟条目/菜单还是同一条左缘。
     · 右侧两枚动作钮同样 hover 才出；`pointer-events` 跟着一起切，别让看不见的钮还能点到。
     · ⚠️ 图标槽和条目的呼吸灯槽**同宽同 gap**，组头名字和条目标题才落在同一条左缘上。 -->
{#snippet groupHead(key: string, icon: GroupIcon, label: string, title?: string, dir?: string)}
  <div class="th-group-h">
    <button
      class="th-group-toggle"
      onclick={() => toggleGroup(key)}
      aria-expanded={!isCollapsed(key)}
      title={title ?? label}
    >
      <span class="th-group-ico">
        <span class="th-ico-on"><Icon name={icon} size={12} /></span>
        <span class="th-caret" class:open={!isCollapsed(key)}>
          <Icon name="chevron-down" size={11} />
        </span>
      </span>
      <span class="th-group-name">{label}</span>
    </button>
    {#if dir}
      <!-- 目录分组才有的两枚：更多 / 在此目录新建任务 -->
      <button
        class="th-gact"
        onclick={(e) => openGMenu(e, dir)}
        title="更多"
        aria-label="{label} 更多操作"
      >
        <Icon name="more" size={14} />
      </button>
      <button
        class="th-gact"
        onclick={() => newTaskIn(dir)}
        title="在此目录新建任务"
        aria-label="在 {label} 新建任务"
      >
        <Icon name="chat-plus" size={14} />
      </button>
    {/if}
  </div>
{/snippet}

<!-- 定时任务：点本体进它的专属会话（那本身就是执行记录） -->
{#snippet schedItem(j: Schedule)}
  {@const tone = cronTone(j)}
  {@const spinning = threads.live[j.thread_id] === 'running'}
  {@const active = centerView.view === 'chat' && chat.selectedId === j.thread_id}
  <div
    class="th-item"
    class:active={active}
    role="listitem"
  >
    <button class="th-open" onclick={() => openScheduleThread(j)} title={j.title}>
      <span class="th-lead"><span class="th-dot {tone}"></span></span>
      <span class="th-title">{j.title}</span>
      <span class="th-time">{schedWhen(j)}</span>
    </button>
    {#if spinning}<span class="th-spin" title="执行中" aria-label="执行中"></span>{/if}
    {#if showDot(j.unread, active, spinning)}
      <span class="th-unread" title="有跑完的结果没看" aria-label="有跑完的结果没看"></span>
    {/if}
    <button
      class="th-more"
      onclick={(e) => openIMenu(e, j.id, j.title, j.enabled)}
      title="更多操作"
      aria-label="更多操作 {j.title}"
    >
      <Icon name="more" size={14} />
    </button>
  </div>
{/snippet}

<!-- 机器人组下的**会话任务条目**（2026-10-23 用户：「机器人做的会话任务作为条目」，
     「左侧栏除了菜单就是任务会话」）。点它 = 进那个群的群会话（这个群每一轮派活对话的
     时间线，chat 视图形态）。标题 = 这条群会话的会话标题（首条派活生成、可改，**不是**
     群名 / 项目名）；title 上带机器人名，同名会话能分清是谁的。 -->
{#snippet botGroupItem(g: {
  key: string;
  id: string;
  workdir?: string | null;
  card: BotCard | null;
  chatId: string;
  statusKey: string;
  label: string;
  chatName: string;
  updatedAt: string;
  unread: boolean;
})}
  {@const st = g.card ? botStatus(g.card) : { tone: 'off', text: '离线', short: '离线' }}
  {@const botLabel = g.card ? botName(g.card) : g.statusKey}
  <!-- ⚠️ 这条以前漏了 `spinning` —— 群里正在跑任务时，左栏这条**一点动静都没有**
       （2026-10-27 用户报「机器人的群会话没有进行中的状态，即使里面正在执行任务」）。
       普通会话 / 定时任务 / 孤儿群会话三条都有转圈，只有这条没有，纯漏写。 -->
  {@const spinning = threads.live[g.id] === 'running'}
  {@const active =
    centerView.view === 'chat' && runView.bot === g.statusKey && runView.chatId === g.chatId}
  {@const platform = g.card?.platform ?? 'feishu'}
  {@const platLabel = g.card ? botPlatformLabel(g.card.platform) : '未知平台'}
  <div
    class="th-item"
    class:active={active}
    role="listitem"
  >
    <button
      class="th-open"
      onclick={() => openBotTimeline(g.statusKey, g.chatId)}
      title="{platLabel} · {botLabel} · {shownName(g)}"
    >
      <!-- 灯槽放**平台徽标**（2026-10-27 用户：「很难看出机器人的平台，是哪个群」）：
           品牌色本身就是答案，比一个说不出是谁的绿点有用。机器人活不活改由徽标右下角
           那颗 5px 小点表达（绿 / 黄 / 红 / 灰），两条信息塞在同一个 14px 槽里。 -->
      <span class="th-lead">
        <span class="th-plat" title="{platLabel} · {st.text}">
          <PlatformIcon platform={platform} size={14} />
          <i class="th-plat-dot {st.tone}"></i>
        </span>
      </span>
      <span class="th-title">{shownName(g)}</span>
      <span class="th-time">{relTime(g.updatedAt)}</span>
    </button>
    {#if spinning}<span class="th-spin" title="执行中" aria-label="执行中"></span>{/if}
    {#if showDot(g.unread, active, spinning)}
      <span class="th-unread" title="有跑完的结果没看" aria-label="有跑完的结果没看"></span>
    {/if}
    <!-- 群会话也给三点菜单（重命名 / Finder / 删除），跟普通会话同一套；删除只清空历史，
         下次群里 @ 会以新会话重建。 -->
    <button
      class="th-more"
      onclick={(e) =>
        openMenu(e, { id: g.id, title: g.label, workdir: g.workdir ?? undefined }, true)}
      title="更多操作"
      aria-label="更多操作 {g.label}"
    >
      <Icon name="more" size={14} />
    </button>
  </div>
{/snippet}

<!-- 已解绑的群会话（2026-10-26 用户：「把左侧的孤儿群会话也展示出来，方便用户删除吧，
     确实有可能在飞书/企微端直接解散群」）。
     它没有 `bot` / `chat_id` 可进群时间线 ⇒ 点开走**普通会话**视图；删除就是删会话本身
     （`confirmDelete` 自带二次确认 + 「还在跑就先中断」）。灰灯 + 淡底表示「这个群已经
     不在配置里了」，别让人以为机器人还活着。 -->
{#snippet orphanItem(o: ImOrphanItem)}
  {@const spinning = threads.live[o.id] === 'running'}
  {@const active = chat.selectedId === o.id}
  <div class="th-item orph" class:active={active} role="listitem">
    <button
      class="th-open"
      onclick={() => open(o.id)}
      title="{o.title || '未命名会话'} · 已解绑：机器人配置里找不到这个群了"
    >
      <span class="th-lead"><span class="th-dot off"></span></span>
      <span class="th-title">{o.title || '未命名会话'}</span>
      <span class="th-time">{relTime(o.updated_at)}</span>
    </button>
    {#if spinning}<span class="th-spin" title="执行中" aria-label="执行中"></span>{/if}
    {#if showDot(o.unread, active, spinning)}
      <span class="th-unread" title="有跑完的结果没看" aria-label="有跑完的结果没看"></span>
    {/if}
    <button
      class="th-more"
      onclick={(e) => {
        e.stopPropagation(); // 不然这次点击冒到 document，顺手把会话也打开了
        void confirmDelete(o, true);
      }}
      title="删除这条群会话"
      aria-label="删除 {o.title || '未命名会话'}"
    >
      <Icon name="delete" size={14} />
    </button>
  </div>
{/snippet}

<!-- 单条会话 -->
{#snippet threadItem(t: Thread)}
  {@const spinning = threads.live[t.id] === 'running'}
  {@const active = chat.selectedId === t.id}
  {@const unattended = !!unattendedId && t.id === unattendedId}
  <div
    class="th-item"
    class:active={active}
    class:unatt={unattended}
    role="listitem"
  >
    <button
      class="th-open"
      onclick={() => open(t.id)}
      title={unattended ? `${t.title || '未命名会话'} · 无人值守承接会话` : t.title}
    >
      <!-- 状态标记移到最左侧的空槽（原先 agent 图标的位置，2026-11-21 用户）：
           执行中转圈 / 跑完没看的橙点共用这一格、互斥。跟定时任务 / 机器人 / 孤儿群
           条目（状态灯本就在 th-lead）结构一致，标题左缘不变。 -->
      <span class="th-lead">
        {#if spinning}
          <span class="th-state-spin" title="执行中" aria-label="执行中"></span>
        {:else if showDot(t.unread, active, spinning)}
          <span class="th-state-unread" title="有跑完的结果没看" aria-label="有跑完的结果没看"></span>
        {/if}
      </span>
      <span class="th-title" onmouseenter={titleEnter} onmouseleave={titleLeave}
        >{t.title || '未命名会话'}</span
      >
      {#if unattended}
        <span class="th-unatt-mark" title="无人值守：主动干的活都在这条会话里执行">
          <Icon name="shield" size={11} />
        </span>
      {/if}
      <span class="th-time">{relTime(t.updated_at)}</span>
    </button>
    <button
      class="th-more"
      onclick={(e) => openMenu(e, t)}
      title="更多操作"
      aria-label="更多操作 {t.title}"
    >
      <Icon name="more" size={14} />
    </button>
  </div>
{/snippet}

<!-- 定时任务 / 机器人条目的「···」菜单：修改 / 启用·禁用 / 删除 -->
{#if imenu}
  <div
    class="ctx-menu"
    style="left:{Math.max(6, Math.min(imenu.x - 168, (typeof window !== 'undefined' ? window.innerWidth : 400) - 176))}px;top:{imenu.y}px"
    role="menu"
  >
    <button class="ctx-item" role="menuitem" onclick={() => iMenuAct('edit')}>
      <Icon name="edit" size={12} /><span>修改</span>
    </button>
    <button class="ctx-item" role="menuitem" onclick={() => iMenuAct('toggle')}>
      {#if imenu.enabled}
        <Icon name="stop" size={12} /><span>禁用</span>
      {:else}
        <Icon name="check" size={12} /><span>启用</span>
      {/if}
    </button>
    <div class="ctx-sep"></div>
    <button class="ctx-item danger" role="menuitem" onclick={() => iMenuAct('del')}>
      <Icon name="delete" size={12} /><span>删除</span>
    </button>
  </div>
{/if}

<!-- 工作目录分组的「···」菜单：打开文件夹 / 从列表中删除 -->
{#if gmenu}
  <div
    class="ctx-menu"
    style="left:{Math.max(6, Math.min(gmenu.x - 168, (typeof window !== 'undefined' ? window.innerWidth : 400) - 176))}px;top:{gmenu.y}px"
    role="menu"
  >
    {#if gmenu.dir !== '未设目录'}
      <button class="ctx-item" role="menuitem" onclick={() => groupAct('reveal')}>
        <Icon name="folder" size={12} /><span>打开文件夹</span>
      </button>
    {/if}
    <button class="ctx-item danger" role="menuitem" onclick={() => groupAct('del')}>
      <Icon name="delete" size={12} /><span>从列表中删除</span>
    </button>
  </div>
{/if}

<!-- 「···」更多操作菜单（fixed 浮层，点别处 / Esc 关） -->
{#if menu}
  <div
    class="ctx-menu"
    style="left:{Math.min(menu.x, (typeof window !== 'undefined' ? window.innerWidth : 400) - 176)}px;top:{Math.min(menu.y, (typeof window !== 'undefined' ? window.innerHeight : 600) - 180)}px"
    role="menu"
  >
    <button class="ctx-item" role="menuitem" onclick={() => menuAct('rename')}>
      <Icon name="edit" size={12} /><span>重命名</span>
    </button>
    {#if menu.workdir}
      <button class="ctx-item" role="menuitem" onclick={() => menuAct('reveal')}>
        <Icon name="reveal" size={12} /><span>在 Finder 中显示</span>
      </button>
    {/if}
    <div class="ctx-sep"></div>
    <button class="ctx-item danger" role="menuitem" onclick={() => menuAct('del')}>
      <Icon name="delete" size={12} /><span>{menu.im ? '删除会话' : '删除任务'}</span>
    </button>
  </div>
{/if}

<style>
  .threads {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
  }

  .th-list {
    flex: 1;
    overflow-y: auto;
    overflow-x: hidden; /* 长标题只许纵向滚，横向一律裁掉，不给侧栏带出横向滚动条 */
    min-height: 0;
    /* 左右不留 padding：外层 `.left-list` 已经有 8px margin（和 `.left-menu` 同一条 gutter），
       这里再加就会比上面「新建任务」那几行往里缩一截。 */
    padding: 0 0 8px;
  }
  .th-hint {
    padding: 20px 12px;
    text-align: center;
    font-size: 12px;
    color: var(--color-text-muted);
  }
  .th-hint.err {
    color: var(--color-danger);
  }

  /* 空态：跟条目同一条左缘（8 + 14 图标槽 + 8），顶上排、不居中飘着 ——
     原来那一行居中的灰字在空栏里看着像报错（2026-11-08 用户：「这个空状态有点丑」）。 */
  .th-empty {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 12px 12px 12px 8px;
  }
  .th-empty-ico {
    flex: none;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 14px;
    height: 18px;
    color: var(--color-text-muted);
    opacity: 0.7;
  }
  .th-empty-t {
    font-size: 12.5px;
    color: var(--color-text-secondary);
  }

  /* 组头：[图标/▾] 名字 ……… [···] [＋]
     ⚠️ 容器左右**不留 padding**（只留左侧 8px 给图标），盒子和 `.menu-item` 同一条边；
     图标槽 14px + gap 8 ⇒ 名字落在 38px，跟菜单文字（8+8+14+8）同一条左缘。 */
  .th-group-h {
    display: flex;
    align-items: center;
    gap: 2px;
    width: 100%;
    /* 组与组之间要能一眼分开（2026-10-22 用户：「间距大一点」）——
       这个上内边距就是「上一组最后一条 → 这一组标题」的全部间距 */
    padding: 16px 0 2px;
    font-size: 11px;
    color: var(--color-text-muted);
    white-space: nowrap;
    overflow: hidden;
  }
  .th-group-h:hover {
    color: var(--color-text-secondary);
  }
  .th-group-h:first-child {
    padding-top: 6px; /* 列表最上面那组不用留那么大的组间距 */
  }
  /* 名字那一段是可点的折叠热区（撑满剩余宽度） */
  .th-group-toggle {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 2px 4px 2px 8px;
    border: none;
    background: transparent;
    font-family: inherit;
    font-size: 11px;
    color: inherit;
    text-align: left;
    white-space: nowrap;
    overflow: hidden;
    cursor: pointer;
    user-select: none;
  }
  /* 组头右侧的小动作钮（更多 / 新建）：**只在 hover 组头时出现**。
     占位一直留着（不 display:none），否则鼠标一挪过去按钮冒出来会把名字挤一下。 */
  .th-gact {
    flex: none;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 20px;
    height: 20px;
    padding: 0;
    border: none;
    border-radius: 4px;
    background: transparent;
    color: var(--color-text-muted);
    opacity: 0;
    pointer-events: none;
    cursor: pointer;
    transition:
      opacity var(--transition-fast),
      background var(--transition-fast);
  }
  .th-group-h:hover .th-gact,
  .th-gact:focus-visible {
    opacity: 1;
    pointer-events: auto;
  }
  .th-gact:hover {
    background: var(--color-press);
    color: var(--color-text);
  }
  /* 图标槽：与条目的 `.th-lead` 同宽（14px），组头名字和条目标题才对齐。
     图标和折叠箭头**叠在同一个槽**里 —— hover 时图标淡出、箭头淡入，名字一动不动。 */
  .th-group-ico {
    position: relative;
    flex: none;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 14px;
    height: 14px;
  }
  .th-ico-on {
    display: inline-flex;
    opacity: 0.75;
    transition: opacity var(--transition-fast);
  }
  .th-group-h:hover .th-ico-on {
    opacity: 0;
  }
  .th-caret {
    position: absolute;
    inset: 0;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    color: var(--color-text-muted);
    opacity: 0; /* 静止态不显示，hover 组头才浮出来 */
    transform: rotate(-90deg); /* 折叠：箭头朝右 */
    transition:
      opacity var(--transition-fast),
      transform var(--transition-fast);
  }
  .th-caret.open {
    transform: none; /* 展开：朝下 */
  }
  .th-group-h:hover .th-caret {
    opacity: 1;
  }
  .th-group-name {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .th-item {
    position: relative; /* 「···」按钮 absolute 定位，不占位，右侧时间才对得齐 */
    display: flex;
    align-items: center;
    margin-bottom: 1px;
    border-radius: 5px;
    transition: background var(--transition-fast);
  }
  /* 无人值守承接会话：**左侧一条 accent 竖条** + 标题右侧盾牌（见 `.th-unatt-mark`）。
     ⚠️ 2026-10-27 之前这里铺的是整块 `--color-primary-soft` 底色 —— 那跟选中态
        （`.th-item.active` 的 `--color-hover` 整块底）在视觉上是同一个东西，于是
        「一条自动化的会话」被读成「它一直是被选中的」（用户报「无人值守的任务好像
        一直是选中状态」）。底色只该属于「当前打开的这条」，状态标记用竖条表达。 */
  .th-item.unatt {
    box-shadow: inset 2px 0 0 var(--color-primary);
  }
  /* 机器人组里的「已解绑 N」小标题：说明下面那几条为什么是灰的。
     左内边距 22 = 灯槽 14 + gap 8 ⇒ 和条目标题落在同一条左缘。 */
  .th-sub {
    padding: 8px 4px 2px 22px;
    font-size: 11px;
    color: var(--color-text-muted);
    opacity: 0.8;
    white-space: nowrap;
  }
  /* 目录组「查看更多 (N) / 收起」：左缘跟条目标题对齐（22 = 灯槽 14 + gap 8），
     文字淡一档，hover 才回到常规色 —— 它是个展开入口，不该看着像一条会话。 */
  .th-more-row {
    display: block;
    width: 100%;
    padding: 5px 8px 5px 22px;
    border: none;
    background: transparent;
    color: var(--color-text-muted);
    font-family: inherit;
    font-size: 11.5px;
    text-align: left;
    cursor: pointer;
    transition: color var(--transition-fast);
  }
  .th-more-row:hover {
    color: var(--color-text-secondary);
  }
  /* 已解绑的群会话：字色淡一档 —— 群已经不在配置里了，别看着像还活着。
     hover / 选中照样回到常规色（要能看清自己点的是哪条）。 */
  .th-item.orph .th-open {
    color: var(--color-text-muted);
  }
  .th-item.orph:hover .th-open,
  .th-item.orph.active .th-open {
    color: var(--color-text);
  }
  .th-item:hover {
    background: var(--color-hover);
  }
  .th-item.active {
    background: var(--color-hover);
  }
  /* 条目只有一行：[灯] 标题 ……… 时间 */
  .th-open {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    display: flex;
    align-items: center;
    gap: 8px; /* 8 = 组头的 gap：灯槽 14 + 8 ⇒ 标题落在 38px，跟组头名字同一左缘 */
    padding: 5px 30px 5px 8px; /* 右边 30px 留给「···」按钮，三类条目时间右缘一致 */
    border: none;
    background: transparent;
    color: var(--color-text-secondary);
    text-align: left;
    cursor: pointer;
  }
  .th-item:hover .th-open,
  .th-item.active .th-open {
    color: var(--color-text);
  }
  .th-title {
    flex: 1;
    min-width: 0;
    font-size: 13px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  /* 无人值守的盾牌挂标题右侧 —— 它是用户要看的信号，不该被时间盖掉。 */
  .th-unatt-mark {
    flex: none;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    color: var(--color-primary);
  }
  .th-item.active .th-title {
    font-weight: 500;
  }

  /* ── 呼吸灯：定时任务 / 机器人的状态靠颜色区分，不再写第二行字 ──
     on = 正常（呼吸）/ mid = 连接中（呼吸快一点）/ bad = 坏了（常亮红，坏了不该像活的）/ off = 灰 */
  .th-lead {
    flex: none;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 14px;
  }
  /* 普通会话的状态标记（2026-11-21 用户移到最左侧空槽）：转圈 = 正在跑，橙点 = 跑完
     没看。两者互斥共用一个 14px 槽，静态居中（不 absolute，右侧不再占位）。hover 时
     不再淡出 —— 它们现在在左侧，不会挡右侧的「···」。 */
  .th-state-unread {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--color-warning);
  }
  .th-state-spin {
    width: 10px;
    height: 10px;
    border-radius: 50%;
    border: 1.5px solid transparent;
    border-top-color: var(--color-primary);
    border-right-color: var(--color-primary);
    animation: th-spin-rotate 0.8s linear infinite;
  }
  @media (prefers-reduced-motion: reduce) {
    .th-state-spin {
      animation: none;
    }
  }
  .th-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--color-text-muted);
    opacity: 0.4;
  }
  .th-dot.on {
    background: var(--color-success);
    opacity: 1;
    animation: th-breathe 2.2s ease-in-out infinite;
  }

  /* 机器人条目的灯槽：平台徽标（14px 品牌色方块）+ 右下角状态点。
     ⚠️ 槽宽跟普通会话的客户端图标槽一样是 14px ⇒ 标题左缘、和组头名字的对齐关系不动。 */
  .th-plat {
    position: relative;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 14px;
    height: 14px;
  }
  /* 机器人活不活：绿=在线 / 黄=连接中 / 红=连接失败 / 灰=停用或未连接。
     描边用列表底色 —— 压在徽标上才看得出是「一颗点」而不是徽标画脏了。
     hover 时底色变半透明，描边略有色差但可接受（不值得为此多一层伪元素）。 */
  .th-plat-dot {
    position: absolute;
    right: -2px;
    bottom: -2px;
    width: 5px;
    height: 5px;
    border-radius: 50%;
    background: var(--color-text-faint);
    box-shadow: 0 0 0 1.5px var(--color-bg);
  }
  .th-plat-dot.on {
    background: var(--color-success);
  }
  .th-plat-dot.mid {
    background: var(--color-warning);
  }
  .th-plat-dot.bad {
    background: var(--color-danger);
  }
  .th-dot.mid {
    background: var(--color-warning);
    opacity: 1;
    animation: th-breathe 1.2s ease-in-out infinite;
  }
  .th-dot.bad {
    background: var(--color-danger);
    opacity: 1;
  }
  @keyframes th-breathe {
    0%,
    100% {
      opacity: 1;
    }
    50% {
      opacity: 0.3;
    }
  }
  @media (prefers-reduced-motion: reduce) {
    .th-dot.on,
    .th-dot.mid {
      animation: none;
    }
  }

  .th-time {
    flex: none;
    font-size: 11px;
    color: var(--color-text-muted);
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }

  /* 条目右缘的「执行中」转圈：`threads.live[id] === 'running'` 时出现
     （后端 `Status::live_thread_states`：running 的轮 + 正在干活的裸 PTY，
     定时任务 / 群机器人触发的后台轮也算）。CLI 终端右上角那颗状态标读的是同一份。

     ⚠️ 位置 = **「···」那一格**（right:4 + 22px 宽的中心），压在按钮上层；hover 时淡出让位。
     这样时间右缘不受影响，转圈永远贴在最右侧，不再夹在标题和时间中间。 */
  .th-spin {
    position: absolute;
    right: 10px;
    /* 垂直居中用 top 算，**不用 translateY**：keyframes 里的 rotate 会把 transform
       整个覆盖掉，translateY 一丢元素就往下掉半格（2026-10-24 用户报「icon 往下动」）。 */
    top: calc(50% - 5px);
    z-index: 1; /* 压在「···」上层（按钮默认 z-index:auto） */
    pointer-events: none;
    width: 10px;
    height: 10px;
    border-radius: 50%;
    /* 透明环 + 两段主色弧：10px 的小圈上转起来看得出（同色全环等于没转）。 */
    border: 1.5px solid transparent;
    border-top-color: var(--color-primary);
    border-right-color: var(--color-primary);
    animation: th-spin-rotate 0.8s linear infinite;
    transition: opacity var(--transition-fast);
  }
  .th-item:hover .th-spin {
    opacity: 0; /* hover 时让位给操作按钮 */
  }
  @keyframes th-spin-rotate {
    to {
      transform: rotate(360deg);
    }
  }
  @media (prefers-reduced-motion: reduce) {
    .th-spin {
      animation: none;
    }
  }

  /* 「有跑完的结果没看」的橙点（2026-11-06 用户：「如果人没有打开这个会话，它新的执行完成，
     右侧可以有一个橙点告诉用户」）。
     ⚠️ 占的是 `.th-spin` **同一格**：转圈 = 正在跑，橙点 = 跑完了你没看 —— 同一件事的前后两拍，
        位置也该是同一个，所以两者互斥（判据见 `showDot()`），hover 时同样淡出让位给「···」。
     颜色用 warning（橙），不用主色：主色在这一栏已经是「执行中 / 选中」的颜色。 */
  .th-unread {
    position: absolute;
    right: 14px;
    top: calc(50% - 3px);
    z-index: 1;
    pointer-events: none;
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--color-warning);
    transition: opacity var(--transition-fast);
  }
  .th-item:hover .th-unread {
    opacity: 0;
  }

  .th-more {
    position: absolute;
    right: 4px;
    top: 50%;
    transform: translateY(-50%);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 22px;
    height: 22px;
    border: none;
    border-radius: 4px;
    background: transparent;
    color: var(--color-text-muted);
    cursor: pointer;
    opacity: 0;
    transition: opacity var(--transition-fast);
  }
  .th-item:hover .th-more {
    opacity: 1;
  }
  .th-more:hover {
    background: var(--color-press);
    color: var(--color-text);
  }

  /* 「···」菜单浮层（与 FilePanel 右键菜单同一套样式） */
  .ctx-menu {
    position: fixed;
    z-index: 1650;
    display: flex;
    flex-direction: column;
    min-width: 168px;
    padding: 4px;
    background: var(--color-surface-raised);
    border-radius: 8px;
    box-shadow: var(--shadow-popover);
  }
  .ctx-item {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 100%;
    padding: 5px 8px;
    border: none;
    border-radius: 5px;
    background: transparent;
    color: var(--color-text-secondary);
    font-size: 12px;
    text-align: left;
    cursor: pointer;
  }
  .ctx-item:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }
  .ctx-item.danger {
    color: var(--color-danger);
  }
  .ctx-item.danger:hover {
    background: var(--color-danger-soft, var(--color-hover));
  }
  .ctx-sep {
    height: 1px;
    margin: 4px 6px;
    background: var(--color-border-weak);
  }
</style>
