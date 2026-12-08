<script lang="ts">
  // 全局搜索面板（⌘K）——一个框搜全应用。
  //
  // 搜什么（2026-10-26 用户：「现在搜索仅仅是搜索会话，但其实我想要做成一个弹窗面板，可以全局搜索」）：
  //   群会话 / 定时任务 / 机器人 / 项目 / 云端任务 / 文档 / 当前工作目录里的文件。
  //   ⚠️ 不列本地会话：以前它叫「任务」分组，跟云端任务歧义（2026-11-18 用户删）。
  // 面板本身不展示内容，只负责「找到并打开」——每一项都直接跳到它该去的地方。
  //
  // ⚠️ Esc 必须在**捕获阶段**截住：Dropdown / DirPicker / SchedulePanel / FilePanel / DialogHost
  //    都在 window 冒泡阶段挂了 Esc 监听，不截就是一次 Esc 关两层（面板关了、底下那个也跟着关）。
  // ⚠️ 文件搜索是异步的（后端走盘：200 条上限、12 层深），必须防抖 + 序号防串——
  //    慢响应回来不能覆盖新查询的结果。
  // ⚠️ Enter 要看 `isComposing`：中文输入法选词那一下也是 Enter，不看就会把「正在拼的字」当成确认。
  // ⚠️ 行的点击不能抢走输入框焦点（`onmousedown` 里 preventDefault）：焦点一跑，接着打字就没地方落了。
  import Icon from '$lib/components/Icon.svelte';
  import Empty from '$lib/components/Empty.svelte';
  import { api, type FsEntry, type CloudHit, type WikiSearchHit } from '$lib/api/client';
  import { activeConnection, isConnected, openSetupModal, openTab } from '$lib/stores/app.svelte';
  import { webUrlFor } from '$lib/webopen';
  import { openWebDoc } from '$lib/stores/webDoc.svelte';
  import { activeWorkdir, threads } from '$lib/stores/chat.svelte';
  import { wikiHomeHits } from '$lib/chips.svelte';
  import { openWikiDoc } from '$lib/stores/wiki-doc.svelte';
  import { openTaskDoc } from '$lib/stores/task-doc.svelte';
  import {
    botCards,
    botName,
    botPlatformLabel,
    botStatus,
    hubTab,
    jobs,
    openBotTimeline,
    openScheduleThread,
    selectBot,
    selectSchedule,
    showBotsHub
  } from '$lib/stores/bots.svelte';
  import { closePalette, palette } from '$lib/stores/search.svelte';
  import { fmtAt } from '$lib/schedule';
  import { relTime } from '$lib/time';

  /// 只列用得到的几个，别去 import Icon 的联合类型（那个是从组件里导出的，不稳）。
  type PIcon = 'chat' | 'bot' | 'clock' | 'file' | 'check' | 'grid';

  // ⌘K 只做「搜索」，不当命令面板（2026-10-26 用户定的）：没有「操作」组，也没有
  // 「打开右栏面板 / 新建任务 / 切主题」这类命令 —— 那些走左栏「+」/顶栏/设置入口。
  // 面板纯受 `palette` store 驱动，无 props。

  interface PItem {
    id: string;
    title: string;
    /// 右缘灰字（时间 / 目录 / 状态）
    hint?: string;
    icon: PIcon;
    /// 额外可搜的词（目录、客户端名、机器人名…），**不显示**，只参与匹配
    keys?: string;
    run: () => void;
  }

  let inputEl = $state<HTMLInputElement | undefined>();
  let panelEl = $state<HTMLDivElement | undefined>();

  // ── 最近搜索（空查询时显示，保留 3 个）──
  // 记一笔的时机 = `go()`（打开一条结果）：搜了**并选中了**才算「搜过」，纯打字不算。
  // 持久化到 localStorage，最新在前、去重、最多 3 个。点了 = 把这个词填回输入框继续搜。
  const RECENT_KEY = 'projecty.recent-searches';
  const RECENT_MAX = 3;
  let recent = $state<string[]>([]);

  function loadRecent() {
    try {
      const raw = localStorage.getItem(RECENT_KEY);
      const arr = raw ? JSON.parse(raw) : [];
      recent = Array.isArray(arr) ? arr.filter((s) => typeof s === 'string').slice(0, RECENT_MAX) : [];
    } catch {
      recent = [];
    }
  }
  function saveRecent() {
    try {
      localStorage.setItem(RECENT_KEY, JSON.stringify(recent.slice(0, RECENT_MAX)));
    } catch {
      /* 隐私模式写不进就算了 */
    }
  }
  function pushRecent(q: string) {
    const s = q.trim();
    if (!s) return;
    recent = [s, ...recent.filter((x) => x !== s)].slice(0, RECENT_MAX);
    saveRecent();
  }
  // 打开面板时刷新一次（面板是 `{#if}` 挂的，`palette.open` 变 true 时跑）
  $effect(() => {
    if (palette.open) loadRecent();
  });

  // ── 匹配：空格分词，每个词都必须在标题或附加词里出现 ──
  const tokens = $derived(
    palette.q
      .trim()
      .toLowerCase()
      .split(/\s+/)
      .filter((s) => s.length > 0)
  );
  const typed = $derived(tokens.length > 0);

  /// 命中得分；-1 = 没命中。
  /// 位置越靠前越相关，词首（开头 / 分隔符之后）再加权——「文档」优先于「我的旧文档」。
  function hitScore(text: string, ts: string[]): number {
    const low = text.toLowerCase();
    let s = 0;
    for (const t of ts) {
      const at = low.indexOf(t);
      if (at < 0) return -1;
      s += at === 0 ? 6 : /[\s/._-]/.test(low[at - 1]) ? 4 : 1;
    }
    return s;
  }

  /// 过滤 + 按得分排序 + 截断。空查询按原始顺序取前 N（后端已按 updated_at desc 给）。
  function pick<T>(list: T[], key: (x: T) => string, cap: number): T[] {
    if (!typed) return list.slice(0, cap);
    return list
      .map((x) => ({ x, s: hitScore(key(x), tokens) }))
      .filter((r) => r.s >= 0)
      .sort((a, b) => b.s - a.s) // 稳定排序 ⇒ 同分保持原有先后
      .slice(0, cap)
      .map((r) => r.x);
  }

  // ── 文件：异步、防抖、只搜当前任务的工作目录 ──
  let files = $state<FsEntry[]>([]);
  let fileBusy = $state(false);
  let fileSeq = 0;

  $effect(() => {
    const dir = activeWorkdir();
    const needle = palette.q.trim();
    if (!palette.open || needle.length < 2 || !dir) {
      // ⚠️ 这里**不能读** `files`（哪怕是 `if (files.length)`）——
      // 一旦读成依赖，异步回来的结果会让 effect 自己再跑一遍，抖成死循环。
      files = [];
      fileBusy = false;
      return;
    }
    const seq = ++fileSeq;
    fileBusy = true;
    const t = setTimeout(() => {
      api
        .fsFind(dir, needle)
        .then((r) => {
          if (seq !== fileSeq) return; // 慢响应回来时查询已经变了 ⇒ 丢掉
          files = r.entries.filter((e) => !e.dir).slice(0, 8);
        })
        .catch(() => {
          if (seq === fileSeq) files = [];
        })
        .finally(() => {
          if (seq === fileSeq) fileBusy = false;
        });
    }, 220);
    return () => clearTimeout(t);
  });

  // ── 云端搜索（「项目 / 云端任务」两组）：异步、防抖、序号防串 ──
  //
  // 跟文件搜索同一套（血的教训见上面那个 effect 的注释），但⚠️**必须分成两个 effect**：
  // 同一个 effect 里做两件异步，一边的结果回来会让另一边重跑（§4.4）。
  // 空查询不出云端组（`typed` false 时整组不渲染）：云端空 `q` 本来就回全空，
  // 而且点开面板先打一次后端没必要 —— 「最近用了什么」保持纯本地、零延迟（§4.3）。
  let cloudProjects = $state<CloudHit[]>([]);
  let cloudTasks = $state<CloudHit[]>([]);
  let cloudErr = $state<string>('');
  let cloudBusy = $state(false);
  let cloudSeq = 0;

  $effect(() => {
    const needle = palette.q.trim();
    // 「本机」没有身份：云端两组不请求（本地文件 / 会话照搜）。
    if (!palette.open || needle.length < 2 || !isConnected()) {
      // ⚠️ 这里**不能读** cloud*（哪怕是 `if (cloudProjects.length)`）—— 读了就成依赖，
      // 异步回来的结果会让 effect 自己再跑一遍，抖成死循环。
      cloudProjects = [];
      cloudTasks = [];
      cloudErr = '';
      cloudBusy = false;
      return;
    }
    const seq = ++cloudSeq;
    cloudBusy = true;
    const t = setTimeout(() => {
      api
        .search(needle)
        .then((r) => {
          if (seq !== cloudSeq) return; // 慢响应回来时查询已经变了 ⇒ 丢掉
          if (r.ok === false) {
            // 上游挂了（API Key 无效 / 后端偏旧 / 连不上）—— 显示灰字，不是静默空列表
            cloudErr = r.error || '搜不到云端';
            cloudProjects = [];
            cloudTasks = [];
            return;
          }
          cloudErr = '';
          cloudProjects = (r.data?.projects ?? []).slice(0, 8);
          cloudTasks = (r.data?.tasks ?? []).slice(0, 8);
        })
        .catch(() => {
          if (seq === cloudSeq) {
            cloudErr = '网络不通，搜不到云端';
            cloudProjects = [];
            cloudTasks = [];
          }
        })
        .finally(() => {
          if (seq === cloudSeq) cloudBusy = false;
        });
    }, 250);
    return () => clearTimeout(t);
  });

  // ── 知识库文档搜索（异步、防抖、序号防串）──
  // 独立于云端 effect（同一个 effect 里做两件异步会互相让对方重跑）。
  // 有词走全文搜，空词走 home 最近文档 —— 一打开 ⌘K 就能看到「文档」组。
  let wikiDocs: WikiSearchHit[] = $state([]);
  let wikiSeq = 0;

  $effect(() => {
    const needle = palette.q.trim();
    if (!palette.open || !isConnected()) {
      // ⚠️ 不能读 wikiDocs：读了就成依赖，异步结果回来会让 effect 自己再跑
      wikiDocs = [];
      return;
    }
    const seq = ++wikiSeq;
    const t = setTimeout(() => {
      const conn = activeConnection.name ?? undefined;
      const req = needle ? api.wikiSearch(needle, conn) : api.wikiHome(conn);
      req
        .then((r) => {
          if (seq !== wikiSeq) return;
          if (r?.ok === false) {
            wikiDocs = [];
            return;
          }
          const hits = needle ? (r?.data as WikiSearchHit[] | undefined) : wikiHomeHits(r?.data as Parameters<typeof wikiHomeHits>[0]);
          wikiDocs = (hits ?? []).slice(0, 6);
        })
        .catch(() => {
          if (seq === wikiSeq) wikiDocs = [];
        });
    }, needle ? 250 : 0);
    return () => clearTimeout(t);
  });

  /// 点一条文档结果：直接打开（统一出口，右栏知识库就地展开），不是加入输入框。
  /// 走统一出口而非新开页面 —— 跟 agent 写文档 / 动态 / 通知深链同一条路。
  function openDocResult(id: string, title: string) {
    openWikiDoc(id, { title, mode: 'preview' });
  }

  /// 点一条云端结果：换票拼出免登录地址 → 开全屏浮层。
  /// `openWebDoc` 内部先 `closePalette()`（§4.3）。
  async function openCloudDoc(to: string, label: string) {
    const url = await webUrlFor(to);
    openWebDoc(url, label, to);
  }

  // ── 分组（本地会话不在此列，见文件头） ──
  const groups = $derived.by(() => {
    const out: { label: string; items: PItem[] }[] = [];
    const cap = typed ? 8 : 6;

    // 1. 云端搜索（项目 / 云端任务）。只在有词时出（空查询整组不渲染，§4.3）。
    //     行 id 用 `cloud:` 前缀，跟本地 `thread:`/`im:` 分开（§4.3）。点了进全屏浮层。
    if (typed && !isConnected()) {
      out.push({
        label: '云端',
        items: [
          {
            id: 'cloud:off',
            title: '未接入Projecty — 项目 / 云端任务搜不了',
            hint: '点这里添加员工',
            icon: 'grid' as const,
            run: () => openSetupModal()
          }
        ]
      });
    } else if (typed) {
      if (cloudErr) {
        out.push({
          label: '云端',
          items: [
            {
              id: 'cloud:err',
              title: `搜不到云端：${cloudErr}`,
              icon: 'grid' as const,
              run: () => {}
            }
          ]
        });
      } else {
        if (cloudProjects.length) {
          out.push({
            label: '项目',
            items: cloudProjects.map((p) => {
              const key = p.project_key ?? '';
              return {
                id: `cloud:project:${key}`,
                title: p.name || key,
                hint: p.snippet || key,
                icon: 'grid' as const,
                run: () => void openCloudDoc(`/projects/${key}`, p.name || key)
              };
            })
          });
        }
        if (cloudTasks.length) {
          out.push({
            label: '云端任务',
            items: cloudTasks.map((t) => {
              const key = t.task_key ?? '';
              return {
                id: `cloud:task:${key}`,
                title: t.title || key,
                hint: t.snippet || key,
                icon: 'check' as const,
                run: () => openTaskDoc(key, { title: t.title || key })
              };
            })
          });
        }
      }
    }

    // 2. 群会话（机器人在飞书/企微群里做的那些）——搜机器人名字也能命中它名下的群
    const cards = botCards();
    const cardOf = new Map(cards.map((c) => [c.statusKey, c]));
    const im = pick(
      threads.im_items,
      (t) => {
        const c = cardOf.get(t.bot);
        return `${t.title} ${t.chat_id} ${c ? botName(c) : t.bot}`;
      },
      typed ? 5 : 4
    );
    if (im.length) {
      out.push({
        label: '群会话',
        items: im.map((t) => ({
          id: `im:${t.bot}::${t.chat_id}`,
          title: t.title || t.chat_id,
          hint: relTime(t.updated_at),
          icon: 'chat' as const,
          keys: `${t.chat_id} ${cardOf.get(t.bot) ? botName(cardOf.get(t.bot)!) : t.bot}`,
          run: () => openBotTimeline(t.bot, t.chat_id)
        }))
      });
    }

    // 3. 定时任务（只搜当前连接的，跟左栏 / hub 一个口径）
    const js = pick(
      (jobs.items ?? []).filter((j) => j.connection === activeConnection.name),
      (j) => `${j.title} ${j.prompt}`,
      typed ? 5 : 3
    );
    if (js.length) {
      out.push({
        label: '定时任务',
        items: js.map((j) => {
          const next = j.enabled && !j.problem ? fmtAt(j.next_run_at) : '';
          return {
            id: `cron:${j.id}`,
            title: j.title || '未命名定时任务',
            hint: j.problem ? '跑不了' : !j.enabled ? '已停用' : next ? `下次 ${next}` : '',
            icon: 'clock' as const,
            keys: j.prompt,
            // 还没跑过的定时任务没有专属会话 ⇒ 退到它的配置弹窗，别点了没反应
            run: () => {
              if (j.thread_id) {
                openScheduleThread(j);
              } else {
                selectSchedule(j.id);
                hubTab.tab = 'cron';
                showBotsHub();
              }
            }
          };
        })
      });
    }

    // 4. 机器人
    const bs = pick(
      cards,
      (c) => `${botName(c)} ${c.id} ${botPlatformLabel(c.platform)}`,
      typed ? 5 : 3
    );
    if (bs.length) {
      out.push({
        label: '机器人',
        items: bs.map((c) => ({
          id: `bot:${c.statusKey}`,
          title: botName(c),
          hint: `${botPlatformLabel(c.platform)} · ${botStatus(c).short}`,
          icon: 'bot' as const,
          keys: `${c.id} ${c.connection} ${botPlatformLabel(c.platform)}`,
          run: () => {
            selectBot(c.id, c.platform);
            hubTab.tab = 'bots';
            showBotsHub();
          }
        }))
      });
    }

    // 4.5 知识库文档（云端全文搜）：点一条 = 整篇引用进当前对话
    if (typed && !isConnected()) {
      out.push({
        label: '文档',
        items: [
          {
            id: 'wiki:off',
            title: '未接入Projecty — 知识库文档搜不了',
            hint: '点这里添加员工',
            icon: 'file' as const,
            run: () => openSetupModal()
          }
        ]
      });
    } else if (wikiDocs.length) {
      out.push({
        label: '文档',
        items: wikiDocs.map((w) => ({
          id: `wiki:${w.id}`,
          title: w.title || w.id,
          hint: w.snippet || (w.scope === 'project' ? '项目文档' : w.scope === 'global' ? '全局文档' : ''),
          icon: 'file' as const,
          run: () => openDocResult(w.id, w.title || w.id)
        }))
      });
    }

    // 5. 文件（只在当前任务的工作目录里找）
    if (files.length) {
      out.push({
        label: '文件',
        items: files.map((f) => {
          const cut = f.path.lastIndexOf('/');
          return {
            id: `file:${f.path}`,
            title: f.name,
            hint: cut > 0 ? f.path.slice(0, cut) : '',
            icon: 'file' as const,
            run: () =>
              openTab({
                id: `files-${Date.now()}`,
                kind: 'files',
                label: f.name,
                payload: f.path
              })
          };
        })
      });
    }

    // ⚠️ 「操作」组（新建任务 / 打开面板 / 切主题这类命令）2026-10-26 用户去掉了：
    //    ⌘K 只做「搜索」，不当命令面板。打开右栏面板走左栏「+」/顶栏，新建任务走左栏。
    return out;
  });

  /// 键盘选中是**跨分组连续**的 ⇒ 摊平后按下标走，渲染时再按 id 认回来。
  const flat = $derived(groups.flatMap((g) => g.items));
  const at = $derived(new Map(flat.map((it, i) => [it.id, i] as const)));
  const selId = $derived(flat[palette.sel]?.id ?? '');

  // 面板是 `{#if}` 挂上去的 ⇒ DOM 更新完 effect 才跑，这里拿得到 inputEl
  $effect(() => {
    if (palette.open && inputEl) inputEl.focus();
  });

  // 查询词一变，选中项回到第一行（否则还停在上一次的第 7 项，回车打开的是别的东西）
  $effect(() => {
    palette.q;
    palette.sel = 0;
  });

  // 结果变少时把选中项夹回范围内
  $effect(() => {
    const n = flat.length;
    if (palette.sel > n - 1) palette.sel = Math.max(0, n - 1);
  });

  // 选中行滚进视野（`.sp-row.sel` 是刚渲染完的，effect 在 DOM 更新之后跑）
  $effect(() => {
    selId;
    panelEl?.querySelector('.sp-row.sel')?.scrollIntoView({ block: 'nearest' });
  });

  // Esc：捕获阶段截住，别让底下的 Dropdown / 面板也收到（见文件头）
  $effect(() => {
    if (!palette.open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return;
      e.preventDefault();
      e.stopPropagation();
      closePalette();
    };
    window.addEventListener('keydown', onKey, true);
    return () => window.removeEventListener('keydown', onKey, true);
  });

  function go(it: PItem) {
    pushRecent(palette.q); // 搜了并选中了才算「搜过」（最近搜索，保留 3 个）
    closePalette();
    it.run();
  }

  function runSel() {
    const it = flat[palette.sel];
    if (it) go(it);
  }

  function onKey(e: KeyboardEvent) {
    const n = flat.length;
    if (e.key === 'ArrowDown' || (e.key === 'Tab' && !e.shiftKey)) {
      e.preventDefault();
      if (n) palette.sel = (palette.sel + 1) % n;
    } else if (e.key === 'ArrowUp' || (e.key === 'Tab' && e.shiftKey)) {
      e.preventDefault();
      if (n) palette.sel = (palette.sel - 1 + n) % n;
    } else if (e.key === 'Enter') {
      if (e.isComposing) return; // 输入法选词
      e.preventDefault();
      runSel();
    }
  }

  /// 把命中的那段（第一个词）挑出来加粗——不标一下就跟普通列表没区别了。
  function hl(text: string): { s: string; m: boolean }[] {
    const t = tokens[0];
    if (!t) return [{ s: text, m: false }];
    const low = text.toLowerCase();
    const out: { s: string; m: boolean }[] = [];
    let i = 0;
    while (i < text.length) {
      const hit = low.indexOf(t, i);
      if (hit < 0) {
        out.push({ s: text.slice(i), m: false });
        break;
      }
      if (hit > i) out.push({ s: text.slice(i, hit), m: false });
      out.push({ s: text.slice(hit, hit + t.length), m: true });
      i = hit + t.length;
    }
    return out;
  }
</script>

{#if palette.open}
  <!-- ⚠️ 遮罩**不要**加 `transition:fade`：Svelte 的退场靠 rAF，窗口被最小化/遮挡时
       rAF 会停 ⇒ 退场永远走不完 ⇒ 这块 `position:fixed; inset:0` 的遮罩会留在 DOM 里
       变成一层看不见、却拦住全屏点击的浮层（2026-10-26 在 headless 里实测到）。
       面板本来就是「瞬间弹出」才跟手，不需要过渡。 -->
  <div class="sp-mask pj-in-fade" role="presentation" onclick={closePalette}></div>
  <div class="sp pj-in-modal" bind:this={panelEl} role="dialog" aria-modal="true" aria-label="全局搜索">
    <div class="sp-head">
      <Icon name="search" size={15} />
      <input autocapitalize="off" autocorrect="off"
        bind:this={inputEl}
        bind:value={palette.q}
        onkeydown={onKey}
        type="text"
        placeholder="搜索项目、云端任务、机器人、文档、文件…"
        aria-label="全局搜索"
        spellcheck="false"
        autocomplete="off"
      />
      {#if palette.q}
        <button class="sp-x" onclick={() => (palette.q = '')} title="清空" aria-label="清空">
          <Icon name="close" size={12} />
        </button>
      {/if}
      <kbd class="sp-kbd">esc</kbd>
    </div>

    <div class="sp-body">
      {#if flat.length === 0}
        {#if !typed && recent.length}
          <!-- 空查询：最近搜索（保留 3 个）。点了把词填回输入框继续搜，不抢焦点。 -->
          <div class="sp-group">
            <div class="sp-glabel">最近搜索</div>
            {#each recent as r (r)}
              <button
                class="sp-row"
                onmousedown={(e) => e.preventDefault()}
                onclick={() => {
                  palette.q = r;
                  inputEl?.focus();
                }}
              >
                <span class="sp-ico"><Icon name="clock" size={13} /></span>
                <span class="sp-title">{r}</span>
              </button>
            {/each}
          </div>
        {:else}
          <Empty icon="search" text={typed ? '没有匹配的结果' : '输入关键词开始搜索'} size="sm" />
        {/if}
      {:else}
        {#each groups as g (g.label)}
          <div class="sp-group">
            <div class="sp-glabel">{g.label}</div>
            {#each g.items as it (it.id)}
              <button
                class="sp-row"
                class:sel={it.id === selId}
                onmousedown={(e) => e.preventDefault()}
                onmouseenter={() => {
                  const i = at.get(it.id);
                  if (i !== undefined) palette.sel = i;
                }}
                onclick={() => go(it)}
              >
                <span class="sp-ico"><Icon name={it.icon} size={13} /></span>
                <span class="sp-title">
                  {#each hl(it.title) as p}<span class:mk={p.m}>{p.s}</span>{/each}
                </span>
                {#if it.hint}<span class="sp-hint">{it.hint}</span>{/if}
              </button>
            {/each}
          </div>
        {/each}
      {/if}
    </div>

    <div class="sp-foot">
      <span class="sp-keys"><kbd class="sp-kbd">↑</kbd><kbd class="sp-kbd">↓</kbd></span>
      <span>选择</span>
      <kbd class="sp-kbd">↵</kbd>
      <span>打开</span>
      <span class="sp-grow"></span>
      {#if fileBusy}
        <span>搜索文件中…</span>
      {:else if typed}
        <span>{flat.length} 项</span>
      {/if}
    </div>
  </div>
{/if}

<style>
  .sp-mask {
    position: fixed;
    inset: 0;
    /* 高于下拉浮层(1400)、低于弹窗(1600)——弹窗和 toast 永远在上面 */
    z-index: 1580;
    background: var(--color-scrim);
  }
  .sp {
    position: fixed;
    left: 50%;
    top: 12vh;
    transform: translateX(-50%);
    z-index: 1581;
    display: flex;
    flex-direction: column;
    width: 620px;
    max-width: calc(100vw - 32px);
    max-height: min(560px, 72vh);
    overflow: hidden;
    background: var(--color-surface-raised);
    border-radius: var(--radius-lg);
    box-shadow: var(--shadow-popover);
  }

  .sp-head {
    display: flex;
    align-items: center;
    gap: 9px;
    flex: 0 0 auto;
    height: 46px;
    padding: 0 12px;
    color: var(--color-text-muted);
    border-bottom: 1px solid var(--color-border-weak);
  }
  /* 全局 input 有底色/边框/内阴影，这里要一条干净的输入线 ⇒ 全部压掉 */
  .sp-head input {
    flex: 1;
    min-width: 0;
    padding: 0;
    background: transparent;
    border: 0;
    border-radius: 0;
    box-shadow: none;
    font-size: 14px;
    color: var(--color-text);
  }
  .sp-head input:focus,
  .sp-head input:focus-visible {
    border-color: transparent;
    outline: none;
    box-shadow: none;
  }
  .sp-x {
    display: flex;
    align-items: center;
    justify-content: center;
    width: 18px;
    height: 18px;
    padding: 0;
    background: transparent;
    border: 0;
    border-radius: 50%;
    color: var(--color-text-muted);
    cursor: pointer;
  }
  .sp-x:hover {
    background: var(--color-hover);
    color: var(--color-text);
  }

  .sp-body {
    flex: 1 1 auto;
    min-height: 0;
    overflow-y: auto;
    overscroll-behavior: contain;
    padding: 4px 6px 6px;
  }
  .sp-group + .sp-group {
    margin-top: 2px;
  }
  .sp-glabel {
    padding: 8px 8px 3px;
    font-size: 10.5px;
    font-weight: 600;
    letter-spacing: 0.03em;
    color: var(--color-text-muted);
  }

  .sp-row {
    display: flex;
    align-items: center;
    gap: 9px;
    width: 100%;
    padding: 7px 8px;
    background: transparent;
    border: 0;
    border-radius: var(--radius-md);
    color: var(--color-text);
    font-size: 13px;
    text-align: left;
    cursor: pointer;
  }
  .sp-row:hover {
    background: var(--color-hover);
  }
  .sp-row.sel {
    background: var(--color-primary-soft);
    box-shadow: inset 2px 0 0 var(--color-primary);
  }
  .sp-ico {
    display: flex;
    flex: 0 0 auto;
    color: var(--color-text-muted);
  }
  .sp-row.sel .sp-ico {
    color: var(--color-primary);
  }
  .sp-title {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    white-space: nowrap;
    text-overflow: ellipsis;
  }
  .sp-title .mk {
    color: var(--color-primary-strong);
    font-weight: 600;
  }
  .sp-hint {
    flex: 0 0 auto;
    max-width: 46%;
    overflow: hidden;
    white-space: nowrap;
    text-overflow: ellipsis;
    font-size: 11px;
    color: var(--color-text-muted);
  }

  
  .sp-foot {
    display: flex;
    align-items: center;
    gap: 6px;
    flex: 0 0 auto;
    padding: 7px 12px;
    border-top: 1px solid var(--color-border-weak);
    font-size: 11px;
    color: var(--color-text-muted);
  }
  .sp-foot .sp-grow {
    flex: 1;
  }
  .sp-keys {
    display: flex;
    gap: 2px;
  }

  .sp-kbd {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    min-width: 15px;
    padding: 2px 4px;
    border: 1px solid var(--color-border-weak);
    border-radius: 4px;
    background: var(--color-hover);
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    font-size: 10px;
    line-height: 1.3;
    color: var(--color-text-muted);
  }
</style>
