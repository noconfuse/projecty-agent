//! 运行生命周期：构造 / 额度 / 记录 / 完成 / 转向 / 追踪。
//!
//! 从 `status.rs` 机械拆出，公开接口与单测不变；private 方法提为 `pub(super)`
//! 以便同组其它 impl 块与测试模块互调（可见性仍限于 `status` 模块内）。

use super::*;

impl Status {
    pub fn new(names: &[String]) -> Self {
        Self {
            inner: Mutex::new(names.iter().map(|n| ConnectionStatus::empty(n)).collect()),
            run_home: Arc::new(Mutex::new(HashMap::new())),
            version: Mutex::new(VersionInfo::default()),
            artifacts: Mutex::new(HashMap::new()),
            feeds: Mutex::new(HashMap::new()),
            tool_events: Mutex::new(HashMap::new()),
            turns: Mutex::new(HashMap::new()),
            term_bindings: Mutex::new(HashMap::new()),
            ingest: Mutex::new(None),
            tool_calls: Mutex::new(HashMap::new()),
            live: Mutex::new(HashMap::new()),
            dirty_lines: Mutex::new(HashSet::new()),
            live_tx: broadcast::channel(LIVE_CH).0,
            sub_tx: broadcast::channel(LIVE_CH).0,
            approvals: Mutex::new(HashMap::new()),
            approval_memory: Mutex::new(HashSet::new()),
            cloud_allow: Mutex::new(HashMap::new()),
            task_creates: Mutex::new(HashMap::new()),
            browser_cmds: Mutex::new(HashMap::new()),
            sems: Mutex::new(HashMap::new()),
            global: Mutex::new((Semaphore::MAX_PERMITS, None)),
            pending_web_urls: Mutex::new(Vec::new()),
            pty: crate::pty::PtyManager::default(),
            liveness: Arc::new(Mutex::new(LiveTable::default())),
            waiting: Mutex::new(Waiting::default()),
            phases: Mutex::new(HashMap::new()),
            traces: Mutex::new(HashMap::new()),
            started: Instant::now(),
        }
    }

    /// poll 回来的版本信息落进 Status —— 下次 snapshot() 就能吐给 UI 和 runner 里的 warn 节流用。
    pub fn update_version(&self, info: VersionInfo) {
        if let Ok(mut v) = self.version.lock() {
            *v = info;
        }
    }

    /// 配置变了：按新名单重建。**同名连接保留已有记录** —— 界面不会因为一次保存就突然清空。
    ///
    /// ⚠️⚠️ **不在新名单里、但还有执行在跑的连接也要留下**：改个名字 / 临时把连接从
    ///     配置里删掉，那个 agent 进程**不会因此停**（它自己活着）。把连接整条删掉 =
    ///     执行视图 404、跑完也没地方落。所以这种情况留个空壳，等它跑完，
    ///     下一次 reset 发现「没有活执行了」再收走。
    pub fn reset(&self, names: &[String]) {
        let mut kept_names: Vec<String> = Vec::new();
        if let Ok(mut list) = self.inner.lock() {
            let old = std::mem::take(&mut *list);
            let mut kept: Vec<ConnectionStatus> = names
                .iter()
                .map(|n| {
                    old.iter()
                        .find(|c| &c.name == n)
                        .cloned()
                        .unwrap_or_else(|| ConnectionStatus::empty(n))
                })
                .collect();
            for c in old {
                if !names.iter().any(|n| *n == c.name) && c.runs.iter().any(|r| r.is_active()) {
                    tracing::info!(
                        connection = %c.name,
                        "连接不在新配置里，但还有执行在跑 —— 暂时保留（跑完再收）"
                    );
                    kept.push(c);
                }
            }
            kept_names = kept.iter().map(|c| c.name.clone()).collect();
            *list = kept;
        }
        // ⚠️ 并发闸也换新的：`max_concurrent` 可能刚被改过，旧额度不能留着。
        //    （正在跑的会话握的是**旧**信号量的许可，不受影响 —— 换闸只影响之后新起的。）
        if let Ok(mut m) = self.sems.lock() {
            m.clear();
        }
        // 「动态」流按连接名 keyed：跟连接同生死 —— 连接被收走的，它的 feed 也收走
        // （孤儿连接只要还留在 list 里，feed 就留）。
        if let Ok(mut m) = self.feeds.lock() {
            m.retain(|name, _| kept_names.iter().any(|n| n == name));
        }
        if let Ok(mut m) = self.tool_events.lock() {
            m.retain(|name, _| kept_names.iter().any(|n| n == name));
        }
    }

    /// 取（或建）这个连接的并发闸。`limit` = 配置里的 `max_concurrent`。
    ///
    /// ⚠️⚠️ **唯一出口**：`runner::run_connection`（自动执行）与 `ui::run_manual`
    ///     （工作台点「开始」）都必须走它 —— 两边各 `Semaphore::new` 一个就等于各有
    ///     一份额度，「这个连接最多同时跑几个 agent」这句话就不成立了。
    pub fn semaphore_for(&self, name: &str, limit: usize) -> Arc<Semaphore> {
        let mut m = match self.sems.lock() {
            Ok(m) => m,
            Err(e) => e.into_inner(),
        };
        // `Semaphore::new(0)` 会永久卡死，配置校验虽然拦了 0，这儿再兜一层。
        m.entry(name.to_owned())
            .or_insert_with(|| Arc::new(Semaphore::new(limit.max(1))))
            .clone()
    }

    /// 启动 / 配置重载时安装全局并发额度（配置 `global_max_concurrent`）。
    /// 换一把新闸 —— 正在跑的握**旧**票，不受影响；之后新起的按新额度来。
    pub fn set_global_limit(&self, limit: usize) {
        let mut g = match self.global.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        // `Semaphore::new(0)` 会永久卡死，配置校验虽然拦了 0，这儿再兜一层（同 `semaphore_for`）。
        *g = (limit.max(1), None); // 闸留空 ⇒ 下次取用按新额度懒建
    }

    /// 取（或按当前额度懒建）全局闸。连额度一起返回 —— 报错文案要用。
    pub(super) fn  global_gate(&self) -> (Arc<Semaphore>, usize) {
        let mut g = match self.global.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        let (limit, sem) = &mut *g;
        let s = sem
            .get_or_insert_with(|| Arc::new(Semaphore::new((*limit).max(1))))
            .clone();
        (s, *limit)
    }

    /// 立即试取两层票（**先全局、再连接**；工作台 / 群机器人入口）：任一层满都立刻拒，
    /// 不排队 —— 那头有人在等回话。连接层拒了，全局票随局部变量 drop 归还，不脏额度。
    pub fn try_run_slot(&self, name: &str, conn_limit: usize) -> Result<RunSlot, SlotFull> {
        let (gsem, glimit) = self.global_gate();
        let global = match gsem.try_acquire_owned() {
            Ok(p) => p,
            Err(_) => return Err(SlotFull::Global(glimit)),
        };
        let csem = self.semaphore_for(name, conn_limit);
        match csem.try_acquire_owned() {
            Ok(conn) => Ok(RunSlot {
                _global: global,
                _conn: conn,
            }),
            Err(_) => Err(SlotFull::Connection(name.to_owned(), conn_limit)),
        }
    }

    /// 等两层票（自动执行入口）：拉满就**等** —— 背压自然形成（轮询停下 = 事件不丢）。
    /// 定时任务在外面套 `timeout` 复用它（等不到就跳过这次）。
    pub async fn run_slot(&self, name: &str, conn_limit: usize) -> RunSlot {
        // ⚠️ 顺序固定：先全局、再连接（`RunSlot` 那段注释）。
        let (gsem, _) = self.global_gate();
        let global = self.acquire_slot(&gsem, None).await;
        let csem = self.semaphore_for(name, conn_limit);
        let conn = self.acquire_slot(&csem, Some(name)).await;
        RunSlot {
            _global: global,
            _conn: conn,
        }
    }

    /// 拿一张票，并且**只在真排队时**登记「我在等」。
    ///
    /// 先 `try_acquire`：拿得到说明根本没排队，不该让面板闪一个「1 个在等」出来
    /// （面板两秒一拍，这种假阳性很容易被撞见）。拿不到才挂 [`WaitGuard`]，然后等。
    async fn acquire_slot(
        &self,
        sem: &Arc<Semaphore>,
        conn: Option<&str>,
    ) -> OwnedSemaphorePermit {
        if let Ok(p) = sem.clone().try_acquire_owned() {
            return p;
        }
        let _waiting = self.begin_wait(conn);
        sem.clone().acquire_owned().await.expect("并发闸从不 close")
    }

    /// 记一笔「我在排队」，返回的凭证 drop 时销账。
    pub(super) fn  begin_wait(&self, conn: Option<&str>) -> WaitGuard<'_> {
        let mut w = match self.waiting.lock() {
            Ok(w) => w,
            Err(e) => e.into_inner(),
        };
        match conn {
            None => w.global += 1,
            Some(name) => *w.per_conn.entry(name.to_owned()).or_default() += 1,
        }
        WaitGuard {
            status: self,
            conn: conn.map(str::to_owned),
        }
    }

    /// 按**连接名**找连接：只读 / 删除用（找不到本就没有东西可删）。
    ///
    /// ⚠️ 别用它写「一次执行的状态」—— run 记录挂在连接下，而连接名单跟配置加载 /
    ///    重载走，可能跟这一轮的实际归属不同步（见 [`Status::run_home`]）。那类写入
    ///    一律走 [`Self::with_run_or_create`]，读走 [`Self::with_run_existing`]。
    pub(super) fn with<F: FnOnce(&mut ConnectionStatus)>(&self, name: &str, f: F) {
        if let Ok(mut list) = self.inner.lock()
            && let Some(c) = list.iter_mut().find(|c| c.name == name)
        {
            f(c);
        }
    }

    /// 一条 run 现在挂在哪个连接下：先查运行时归属索引，调用方给的 `fallback` 只是兜底。
    pub(super) fn conn_of_run(&self, run_id: &str, fallback: &str) -> String {
        self.run_home
            .lock()
            .ok()
            .and_then(|m| m.get(run_id).cloned())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| fallback.to_owned())
    }

    /// 按 **run_id** 找连接并只读：索引里没有就退回调用方给的连接名，不新建任何东西。
    pub(super) fn with_run_existing<F: FnOnce(&mut ConnectionStatus)>(
        &self,
        run_id: &str,
        fallback: &str,
        f: F,
    ) {
        let name = self.conn_of_run(run_id, fallback);
        self.with(&name, f);
    }

    /// 按 **run_id** 找连接并写入：连接不在 `inner`（配置刚改过还没 reload）就先建空壳。
    ///
    /// 这是「一次执行的状态」唯一的写入出口 —— 从根上杜绝 `with` 那种「连接不在就
    /// 静默跳过」的丢记录（2026-11-21 中栏空白那次）。
    pub(super) fn with_run_or_create<F: FnOnce(&mut ConnectionStatus)>(
        &self,
        run_id: &str,
        fallback: &str,
        f: F,
    ) {
        let name = self.conn_of_run(run_id, fallback);
        if name.trim().is_empty() {
            return;
        }
        self.with_or_create(&name, f);
    }

    /// 同 [`Self::with`]，但连接不在 `inner` 里时**先建空壳再写**。
    ///
    /// 一次执行的运行时状态别直接调它 —— 走 [`Self::with_run_or_create`]：先按 run_id
    /// 找到真实归属，再落到这儿。连接名可能跟这一轮的实际归属不同步（2026-11-21 那次
    /// 就是它害得 `/api/runs` 全程 404）。这里只服务「连接级」操作（如 `begin_run`
    /// 给执行建壳）。
    pub(super) fn with_or_create<F: FnOnce(&mut ConnectionStatus)>(&self, name: &str, f: F) {
        if let Ok(mut list) = self.inner.lock() {
            if !list.iter().any(|c| c.name == name) {
                list.push(ConnectionStatus::empty(name));
            }
            if let Some(c) = list.iter_mut().find(|c| c.name == name) {
                f(c);
            }
        }
    }

    /// 一次成功的长轮询 = 心跳。
    pub fn online(&self, name: &str) {
        self.with(name, |c| {
            c.online = true;
            c.last_error = None;
            c.last_poll_at = Some(now());
        });
    }

    pub fn error(&self, name: &str, err: String) {
        self.with(name, |c| {
            c.online = false;
            c.last_error = Some(err);
        });
    }

    pub fn record_run(&self, name: &str, rec: RunRecord) {
        // 1. 更新内存（UI 表格立刻看到）
        self.with_run_or_create(&rec.id, name, |c| {
            c.runs.insert(0, rec.clone());
            c.runs.truncate(RUNS_KEPT_MEM);
        });
        // 2. 同步落盘（永久保留；条数上限由 history 模块处理）
        if let Err(e) = crate::history::append(name, &rec.thread_id, &rec) {
            tracing::warn!(connection = %name, error = %format!("{e:#}"), "历史落盘失败");
        }
    }

    /// 把一条执行**落盘**（不动内存）—— 内存侧由各调用点的 `start_run`/`finish_run` 管。
    ///
    /// ⚠️ 为什么和 `finish_run` 拆开：`finish_run` = 「更新内存这条 + 落盘」一件事；但 PTY
    ///    模式要在「跑起来」和「认领到 CLI 会话」这两个**中间时刻**也落盘（不等结束），
    ///    那时内存侧早已是这条记录（`start_run` 已插），只缺落盘。同一个 run id 会在盘上
    ///    出现**多行**（running → 补上会话 id → 终态）—— `history::append` 是纯追加，
    ///    读侧（`upsert_run` 按 id 覆盖 / 接口取同 id 一条）天然「后写赢」，正好收敛成最新。
    /// ⚠️ 这一条**只写轮次行**，不碰 `logs/<id>.json`：这几行本来就还没有输出。
    ///
    /// ⚠️ 快照继承同 `finish_run`：补 `cli_session_id` 那行的记录是新构造的（`snapshot`
    ///    是 `None`），不继承的话那一行落盘会把撤回点丢了。
    pub(super) fn  persist_run(&self, name: &str, rec: &RunRecord) {
        let mut rec = rec.clone();
        if rec.snapshot.is_none() {
            rec.snapshot = self.run_snapshot(name, &rec.id);
        }
        if let Err(e) = crate::history::append(name, &rec.thread_id, &rec) {
            tracing::warn!(connection = %name, error = %format!("{e:#}"), "历史落盘失败");
        }
    }

    /// 执行**开始**：先落一条「运行中」—— 界面立刻看得到，也才有东西可点「停止」。
    ///
    /// ⚠️ 2026-11-24 起**也落盘**（之前故意不写，怕崩了留僵尸记录）。起因：用户
    /// 卡在授权/选项卡上退出应用，这一轮连用户那句话一起整段消失。现在只写轮次行
    /// （正文写 `logs/<id>-lines.json`，见 `push_live` 的节流落盘），而「僵尸」由启动时
    /// `history::recover_running` 统一改写成 `interrupted` —— 后写赢，界面看到的是
    /// 「已中断」而不是「还在跑」，比凭空少一轮诚实得多。`finish_run` 再写一条终版。
    pub fn start_run(&self, name: &str, rec: RunRecord) {
        let rid = rec.id.clone();
        // `begin_run` 没走过的老路径 / 单测也补一份归属；已登记的以 `begin_run` 为准。
        if let Ok(mut h) = self.run_home.lock() {
            h.entry(rid.clone()).or_insert_with(|| name.to_owned());
        }
        if !rec.id.is_empty() && !rec.thread_id.is_empty() {
            if let Err(e) = crate::history::append(name, &rec.thread_id, &rec) {
                tracing::warn!(connection = %name, run = %rid, error = %format!("{e:#}"), "运行中轮次落盘失败");
            }
        }
        self.with_run_or_create(&rid, name, |c| {
            upsert_run(&mut c.runs, rec);
            c.runs.truncate(RUNS_KEPT_MEM);
        });
        self.prune();
    }

    /// 某条执行的快照 hash（内存里找；`finish_run` 靠它继承，撤回也靠它）。
    pub fn run_snapshot(&self, name: &str, run_id: &str) -> Option<String> {
        let mut out = None;
        self.with_run_existing(run_id, name, |c| {
            out = c
                .runs
                .iter()
                .find(|r| r.id == run_id)
                .and_then(|r| r.snapshot.clone());
        });
        out
    }

    /// 把后拍好的**开始快照**补进内存里那条「运行中」记录。
    ///
    /// 快照（`git add -A` + `write-tree`）在大仓库上要几百毫秒到 1 秒，而它以前排在
    /// `start_run` **前面** —— 记录没登记，界面 `/api/runs` 一直 404，用户按完回车
    /// 盯着空屏等这一秒（2026-11-01 用户报）。现在先登记、快照拍完再补这里。
    /// ⚠️ 只动内存：`start_run` 落的那行还没有这个后补的快照，`finish_run` 会用
    ///    `run_snapshot` 从内存继承这一份。执行仍要等快照拍完才真正开跑，
    ///    保证这棵树是「这一轮开始**前**」的状态。
    pub fn set_run_snapshot(&self, name: &str, run_id: &str, tree: &str) {
        self.with_run_or_create(run_id, name, |c| {
            if let Some(r) = c.runs.iter_mut().find(|r| r.id == run_id) {
                r.snapshot = Some(tree.to_owned());
            }
        });
    }

    /// 完成音的判据：有了结果（成功 / 失败）才响；手动停止不响（人刚自己点的停止）。
    /// 单独抽出来是为了能钉测试 —— 响不响的另一半（窗口焦点）在 GUI 事件循环里。
    pub(super) fn  rings_on_finish(status: Option<&str>) -> bool {
        matches!(status, Some("ok") | Some("failed"))
    }

    /// 执行**结束**：更新那条记录 + 落盘（轮次行 + 原始输出各一份，永久保留）。
    ///
    /// ⚠️ `out` 是这一轮的原始输出（`stdout`/`stderr`）：它**不进轮次行**，单独落
    ///    `logs/<执行 id>.json`（`history::save_output`）。只有点开那一轮看回显时才读它。
    pub fn finish_run(&self, name: &str, mut rec: RunRecord, out: RunOutput) {
        // 轮次到头了 ⇒ 它名下还没人答的条目先收干净（界面那张卡不该活过这一轮）。
        self.cancel_pending_for(&rec.id);
        // 阶段只描述「正在跑的那一轮」；结束就摘掉，面板别再说「等模型」。
        self.clear_phase(&rec.id);
        // ⚠️ 快照 hash 是 `start_run` 时打的，`finish_run` 构造的是**新记录**（这个字段
        //    是 `None`）⇒ 必须从内存里那条继承，否则落盘后撤回点就永久丢了。
        if rec.snapshot.is_none() {
            rec.snapshot = self.run_snapshot(name, &rec.id);
        }
        // 2026-10-21：工具调用的入参/出参**落盘**（用户：「入参和出参最后都要能回显」）。
        // 从内存 `tool_calls` 搬进记录 —— 重启后回显靠盘上这份，内存那份会被挤掉。
        if rec.tool_calls.is_empty() {
            rec.tool_calls = self
                .tool_calls
                .lock()
                .ok()
                .and_then(|m| m.get(&rec.id).cloned())
                .unwrap_or_default();
        }
        // 瀑布图同 `tool_calls`：过程中在内存边跑边记，收尾搬进记录落盘 —— 老记录回看
        // 也画得出。顺手关掉还开着的最后一段（正常路径都显式关了；这是兜底），
        // 跑挂了的轮次那根没等到结果的模型条标失败。
        if rec.trace.is_empty() {
            rec.trace = self.trace_take(&rec.id, rec.ok);
        }
        // 这一轮**说了什么**在这一刻定下来：只读内存里那份不裁的正文（`run_reply`）。
        // ⚠️ 别再从这里退回解析 `out.stdout`：那份落盘前裁过中间，长任务的收尾会被啃掉半段。
        if rec.reply.is_none() {
            rec.reply = self.run_reply(&rec.id);
        }
        // ACP 这轮实际用的模型是握手后才知道的（`set_run_model` 写进内存那条）——
        // 收尾构造的是新记录，不继承就丢了，重启后翻这一轮看不到用的什么模型。
        if rec.model.is_none() {
            rec.model = self.run_model(name, &rec.id);
        }
        // 「哪几条 MCP server 没连上」是执行**中途**写进内存那条的（`set_run_mcp_errors`），
        // 收尾构造的是新记录 ⇒ 同 `snapshot`，不继承就丢了（重启后翻这一轮看不到这句）。
        if rec.mcp_errors.is_empty() {
            rec.mcp_errors = self.run_mcp_errors(name, &rec.id);
        }
        // 步骤清单同理：跑的过程中只写进内存那条（`set_run_steps`），收尾这份新记录
        // 不继承就把长任务的「走到第几环」丢了 —— 重启后回看那一轮，界面上就再也没有清单。
        if rec.steps.is_empty() {
            rec.steps = self.run_steps(name, &rec.id);
        }
        // 插话同理：跑的时候只写进内存那条，收尾这份新记录不继承就丢了。
        if rec.steers.is_empty() {
            rec.steers = self.run_steers(name, &rec.id);
        }
        // 停止 = 停止：没生效的插话一并丢弃，不留尾巴。其它终态原样留着 ——
        // 撞顶 / 打转那轮来不及听的，界面照实标「未生效」，不静默丢话。
        if rec.status.as_deref() == Some("stopped") {
            rec.steers.retain(|s| s.applied);
        }
        // 回显落盘：把界面这一轮从头到尾的渲染行单独存一份。
        //
        // ⚠️ 2026-11-09 之前只落 stdout（落盘前掐到 64KB），跑完 LiveBuf 被挤掉之后
        //    `lines_of` 只能反解析那份残的：中间几十万字节的过程行永久丢失，界面还会
        //    多出一行「……已省略……」。现在**回显以渲染后的行为准**，stdout 只留作排查用。
        // ⚠️ 内嵌终端（`terminal: true`）不存：它的回显是「重开那个终端会话」，左侧
        //    只有一句提示，滚动缓冲原文仍走 stdout，别拿这份把它盖掉。
        // 正文此刻定稿（终帧与落盘共用这一份）。
        //
        // ⚠️ **先推终帧、再落盘**：终帧是界面「收流」的唯一信号（见 `LiveEvent::end`），
        //    落盘失败是另一回事，别让它连带把「这一轮说完了」也吞掉。
        // ⚠️ 拿不到 live buffer（`None`）就不发：那种 run 没有逐字流，界面靠详情拿正文；
        //    发一个空载荷的终帧反而会把界面上已有的正文覆盖成空。
        let rendered = self.rendered_lines(&rec.id);
        if let Some((lines, truncated)) = &rendered {
            self.push_end(&rec.id, lines.clone(), *truncated);
        }
        if !rec.terminal
            && let Some((lines, truncated)) = rendered
            && !lines.is_empty()
        {
            if let Err(e) = crate::history::save_lines(&rec.id, &lines, truncated) {
                tracing::warn!(connection = %name, run = %rec.id, error = %format!("{e:#}"), "渲染后时间线落盘失败");
            }
        }
        // 收尾已经写了终版，后台那一拍不必再写这一轮。
        if let Ok(mut d) = self.dirty_lines.lock() {
            d.remove(&rec.id);
        }
        // 会话消息链 —— **上下文唯一真源**（2026-11-14 迁移完成，读侧只认这条链）。
        // 挂在 `finish_run` 而不是三条执行路：内置 / 管道 / PTY、无人值守 / 定时 /
        // 群派活全从这里收尾，写在一处才不会漏掉某条路。
        // ⚠️ 失败绝不把 Err 抛回主链路：不能因为写盘失败就把一轮「完成」变成「失败」。
        //    但链没落上 ⇒ **下一轮我不记得这一段**，只留后台 WARN 对用户等于静默
        //    （2026-11-14 用户）⇒ 记在轮次上（`chain_error`），界面那一轮挂一条黄条。
        // ⚠️ 必须排在内存 upsert 与落盘**之前**：这个标记要跟着这份 rec 一起进内存、进盘。
        if !crate::sessions::append_from_finish(name, &rec.thread_id, &rec) {
            rec.chain_error = Some(
                "这一轮的过程没能写进会话链（多半是磁盘满 / 没有权限）—— 本轮内容仍然完整，\
                 但下一轮我不记得这一段。"
                    .to_owned(),
            );
        }
        self.with_run_or_create(&rec.id, name, |c| {
            upsert_run(&mut c.runs, rec.clone());
            c.runs.truncate(RUNS_KEPT_MEM);
        });
        if let Err(e) = crate::history::save_output(&rec.id, &out) {
            tracing::warn!(connection = %name, run = %rec.id, error = %format!("{e:#}"), "原始输出落盘失败");
        }
        self.persist_run(name, &rec);
        self.prune();
        // 无人值守那一轮跑完 ⇒ 记一笔（成功清零、失败累加、额度用完这类直接停整条）。
        //
        // ⚠️ 记账点是这里、不是 `sweep::fire`：`fire` 只负责「拉起来」，成没成得等进程结束。
        //    `finish_run` 是所有终态的唯一出口（管道 / PTY / 内置三条路都走它）。
        // ⚠️ 只认 `unattended.*` 且带 `task_key` 的轮次 —— 手动聊天 / 定时任务 / 群派活不掺和。
        // ⚠️ `stopped`（人叫停）不记账：既不是成功也不是失败，别把它算进「连挂 3 次」。
        if rec.event_type.starts_with("unattended.") {
            if let Some(key) = rec.trigger.as_ref().and_then(|t| t.task_key.as_deref()) {
                let state = rec.status.as_deref();
                if state == Some("ok") || state == Some("failed") {
                    crate::sweep::note_outcome(
                        name,
                        key,
                        state == Some("ok"),
                        out.stderr.as_deref(),
                        &rec.detail,
                    );
                }
            }
        }
        // 这一轮**有了结果** ⇒ 给那条会话盖上「有结果没看」（左栏橙点，`Thread::unread`）。
        //
        // 盖标点选这里而不是 runner 的三条收尾路：内置 / 管道 / PTY、无人值守 / 定时 /
        // 群派活最后都落到 `finish_run`，写在这儿才是一处（写在三处就会有三份口径）。
        // ⚠️ 成功、失败、被停**都盖**（2026-11-06 用户拍板）：判据只有一条 —— 结束了而
        //    人没看过。跑砸了的那轮恰恰是最不能漏的，别为它另发明一种颜色。
        // 谁清：界面打开这条会话时 `threads::mark_read`（`POST /api/threads/read`）。
        if !rec.thread_id.is_empty() {
            if let Err(e) = crate::threads::mark_unread(name, &rec.thread_id) {
                tracing::warn!(connection = %name, thread = %rec.thread_id, error = %format!("{e:#}"), "会话的「有结果没看」标盖不上");
            }
        }
        // 有了结果（成功 / 失败）⇒ 窗口不在前台时响一声（规矩同 ask_user，焦点判断在
        // GUI 侧；`--no-ui` / 单测里没人接事件，静默跳过）。手动停止不响 —— 人刚自己
        // 点的停止，不缺这声提醒。
        if Self::rings_on_finish(rec.status.as_deref()) {
            // 音色跟成败走：`failed` 另有一声（见 `gui::run_finished` 与 `runner::Tone`）。
            crate::gui::run_finished(rec.status.as_deref() == Some("ok"));
        }
    }

    /// 给一条执行记下「这一轮哪几条 MCP server 没连上」—— **只动内存**。
    ///
    /// ⚠️ 不走落盘那一步：这一轮还在跑，磁盘上根本没有这条记录；`finish_run` 收尾时
    ///    会和 `snapshot` / `tool_calls` 一样从内存继承下来（那才是重启后回显读的那份）。
    /// ⚠️ 只在**非空**时写：没失败过就别去碰内存里那条。
    pub fn set_run_mcp_errors(&self, name: &str, run_id: &str, errs: &[String]) {
        if errs.is_empty() {
            return;
        }
        self.with_run_or_create(run_id, name, |c| {
            if let Some(r) = c.runs.iter_mut().find(|r| r.id == run_id) {
                r.mcp_errors = errs.to_vec();
            }
        });
    }

    /// 内存里那条记录上「没连上的 MCP server」（`finish_run` 继承用）。
    pub(super) fn  run_mcp_errors(&self, name: &str, run_id: &str) -> Vec<String> {
        let mut out = Vec::new();
        self.with_run_existing(run_id, name, |c| {
            out = c
                .runs
                .iter()
                .find(|r| r.id == run_id)
                .map(|r| r.mcp_errors.clone())
                .unwrap_or_default();
        });
        out
    }

    /// 记下这一轮**实际用的模型** —— **只动内存**，收尾由 `finish_run` 继承落盘。
    ///
    /// 内置助手在起跑时就知道了（[`RunSeed::model`]）；ACP 要等 `session/new` 回报
    /// `configOptions` 才知道（用户没显式选模型时，用的是 agent 的当前值），所以握手后
    /// 补写这一格。没有就别写 —— 别用空串盖掉起跑时已经定下的模型。
    pub fn set_run_model(&self, name: &str, run_id: &str, model: &str) {
        if model.is_empty() {
            return;
        }
        self.with_run_or_create(run_id, name, |c| {
            if let Some(r) = c.runs.iter_mut().find(|r| r.id == run_id) {
                r.model = Some(model.to_owned());
            }
        });
    }

    /// 内存里那条记录上的模型（`finish_run` 继承用）。
    pub(super) fn run_model(&self, name: &str, run_id: &str) -> Option<String> {
        let mut out = None;
        self.with_run_existing(run_id, name, |c| {
            out = c
                .runs
                .iter()
                .find(|r| r.id == run_id)
                .and_then(|r| r.model.clone());
        });
        out
    }

    /// 把这一轮的**步骤清单**整张换掉 —— **只动内存**（同 `set_run_mcp_errors`）。
    ///
    /// `set_steps` 每次调用都交一份完整清单（改一步也重发整张），所以这里没有合并、没有增量：
    /// 一份事实源、后写赢。落盘等 `finish_run` 继承。
    /// ⚠️ 这里**允许写空**（模型清空清单是真会发生的动作），不像 `mcp_errors` 那样非空才写。
    pub fn set_run_steps(&self, name: &str, run_id: &str, steps: &[RunStep]) {
        self.with_run_or_create(run_id, name, |c| {
            if let Some(r) = c.runs.iter_mut().find(|r| r.id == run_id) {
                r.steps = steps.to_vec();
            }
        });
    }

    /// 内存里那条记录上的步骤清单。
    ///
    /// 两个读的人：`finish_run` 继承落盘，和撞顶收尾那一次（`assistant::steps_note`）——
    /// 后者要把**最后一次更新**原样摊回模型眼前，逼它逐条对上界面那一格和用户读到的结论。
    pub fn run_steps(&self, name: &str, run_id: &str) -> Vec<RunStep> {
        let mut out = Vec::new();
        self.with_run_existing(run_id, name, |c| {
            out = c
                .runs
                .iter()
                .find(|r| r.id == run_id)
                .map(|r| r.steps.clone())
                .unwrap_or_default();
        });
        out
    }

    /// 送一句**插话**进这一轮的收件箱（运行中用户回车的那条通道，`POST /api/runs/steer`）。
    ///
    /// 只认**本进程还活着的内置助手轮**：CLI 轮自己有终端可以打字，无人值守 / 群轮
    /// 没有这个入口。话先写进内存那条记录（`steers`，`applied=false`），执行循环在
    /// 段界取走注入上文（[`Self::drain_steers`]）—— 当前工具动作做完才生效，不打断。
    ///
    /// ⚠️ 起跑有一小段「占了 run id、记录还没落进表」的窗口（拼上文 / 打快照）：
    ///    等它最多 3 秒，别把「刚发出去就纠正」这句挡回去。
    pub async fn push_steer(&self, name: &str, run_id: &str, text: &str) -> Result<(), String> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            if !self.is_live(run_id) {
                return Err("这一轮已经结束了，把这句话当新消息发就行".to_owned());
            }
            if self.stop_requested(run_id) {
                return Err("这一轮正在停止，插话没送出去".to_owned());
            }
            let mut outcome = None;
            self.with_run_or_create(run_id, name, |c| {
                if let Some(r) = c.runs.iter_mut().find(|r| r.id == run_id) {
                    outcome = Some(if r.builtin {
                        r.steers.push(RunSteer {
                            text: text.to_owned(),
                            at: now(),
                            applied: false,
                        });
                        Ok(())
                    } else {
                        Err("这一轮不是内置助手跑的，不支持插话".to_owned())
                    });
                }
            });
            if let Some(r) = outcome {
                if r.is_ok() {
                    // 挂卡时用户直接打字 = 「这张卡不答了，按我这句话办」。
                    // 先收卡把工具从 wait_reply 唤醒，段界才会走到并注入刚存的插话 ——
                    // 只存话不收卡 = 卡还在、agent 一直等、插话躺在 inbox 永远不生效。
                    self.dismiss_pending_for_steer(run_id);
                }
                return r;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err("这一轮还没起跑，稍等一下再发".to_owned());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// 取走这一轮**还没被听到的插话**（段界 / 收尾各调一次）：翻 `applied`、返回原文。
    /// 取过之后再来问就是空 —— 注入只发生一次，不会把同一句话喂两遍。
    pub fn drain_steers(&self, name: &str, run_id: &str) -> Vec<String> {
        let mut out = Vec::new();
        self.with_run_or_create(run_id, name, |c| {
            if let Some(r) = c.runs.iter_mut().find(|r| r.id == run_id) {
                for s in r.steers.iter_mut().filter(|s| !s.applied) {
                    s.applied = true;
                    out.push(s.text.clone());
                }
            }
        });
        out
    }

    /// 这一轮**还有没被段界取走**的插话吗（只读、不消费）。
    ///
    /// 用途（2026-11-23）：工具被「没答」唤醒时，区分「用户是插话顶掉了这张卡」
    /// 还是「真点了 × / 超时 / 停止」。插话的时序是**先存 inbox、再收卡**（见
    /// [`Self::push_steer`]），而段界 `drain_steers` 在工具返回之后才跑 —— 所以工具
    /// 醒来时那条未消费的插话还在，正是「用户改口了」的凭据。点 × / 超时时 inbox 空，
    /// 工具仍按原来的「没答，停在这步」走。
    pub fn has_pending_steers(&self, run_id: &str) -> bool {
        let mut pending = false;
        self.with_run_existing(run_id, "", |c| {
            pending = c
                .runs
                .iter()
                .find(|r| r.id == run_id)
                .map(|r| r.steers.iter().any(|s| !s.applied))
                .unwrap_or(false);
        });
        pending
    }

    /// 内存里那条记录上的插话清单（`finish_run` 继承落盘用，同 `run_steps`）。
    pub fn run_steers(&self, name: &str, run_id: &str) -> Vec<RunSteer> {
        let mut out = Vec::new();
        self.with_run_existing(run_id, name, |c| {
            out = c
                .runs
                .iter()
                .find(|r| r.id == run_id)
                .map(|r| r.steers.clone())
                .unwrap_or_default();
        });
        out
    }

    /// 建一条执行的**存活凭证** —— **必须在 `start_run` 之前**调。
    ///
    /// 界面一看到 `running` 记录就会问「能不能删 / 能不能挂终端」，真值表里必须
    /// 已经有它，否则 `can_forget` 会把这一条当成重启残留的幽灵。
    pub fn begin_run(&self, conn: &str, run_id: &str, thread: Option<&str>) -> RunGuard {
        {
            let mut t = self.liveness.lock().unwrap_or_else(|e| e.into_inner());
            let e = t
                .runs
                .entry(run_id.to_owned())
                .or_insert_with(LiveRun::pending);
            // 先 `mark_*` 后 `begin_run` 的路径：把归属补齐，已置的策略位保留。
            if !conn.is_empty() {
                e.conn = conn.to_owned();
            }
            if e.thread.is_none() {
                e.thread = thread.map(str::to_owned);
            }
        }
        // 归属先立：之后所有按 run_id 的读写都靠它找连接，不再信调用方此刻传来的名字。
        // （连接名可能来自会话 / 前端 / 配置，跟 `inner` 的名单并不同步。）
        if !conn.trim().is_empty() {
            if let Ok(mut h) = self.run_home.lock() {
                h.insert(run_id.to_owned(), conn.to_owned());
            }
            // 一轮执行的存活不该取决于连接名单此刻刚好对得上：没登记就先建空壳。
            self.with_or_create(conn, |_| {});
        }
        RunGuard {
            liveness: self.liveness.clone(),
            home: Some(self.run_home.clone()),
            run_id: run_id.to_owned(),
            done: false,
        }
    }

    /// 这次执行现在**还活着**吗？—— 判活的唯一入口。
    pub fn is_live(&self, run_id: &str) -> bool {
        self.liveness
            .lock()
            .map(|t| t.runs.contains_key(run_id))
            .unwrap_or(false)
    }

    /// 要停这一轮：记下意图（+ 原因）并返回 pid，让调用方去发信号。
    ///
    /// 返回 `None` = 这次执行已经结束了（或还没挂上进程 / 终端，没处使劲）——
    /// 界面该刷新了。
    ///
    /// 原因要分清楚：人点的「已手动停止」跟无人值守 watchdog 的「单轮超时」，
    /// 收尾时那句 `detail` 靠它。
    pub fn request_stop_with_reason(&self, run_id: &str, reason: &str) -> Option<u32> {
        let mut t = self.liveness.lock().unwrap_or_else(|e| e.into_inner());
        let e = t.runs.get_mut(run_id)?;
        e.stop_requested = true;
        e.stop_reason = Some(reason.to_owned());
        match e.kind {
            LiveKind::Builtin => Some(0),
            LiveKind::Pipe(pid) => Some(pid),
            LiveKind::Starting => None,
        }
    }

    /// 这一轮的停止原因（没人点过 / 已结束 ⇒ `None`）。执行收尾时读它写 `detail`。
    pub fn stop_reason(&self, run_id: &str) -> Option<String> {
        self.liveness
            .lock()
            .ok()
            .and_then(|t| t.runs.get(run_id).and_then(|e| e.stop_reason.clone()))
    }

    /// 标记这次执行**无人值守**（定时任务 / 事件自动执行）。
    ///
    /// 之后 `assistant::approval::ensure_allowed` 碰到要授权的操作会直接拒，
    /// 不再挂卡等人 —— 没人可问。
    pub fn mark_unattended(&self, run_id: &str) {
        let mut t = self.liveness.lock().unwrap_or_else(|e| e.into_inner());
        t.runs
            .entry(run_id.to_owned())
            .or_insert_with(LiveRun::pending)
            .unattended = true;
    }

    /// 这次执行是不是无人值守？（只影响「要不要等人工确认」，不影响权限边界）
    pub fn is_unattended(&self, run_id: &str) -> bool {
        self.liveness
            .lock()
            .map(|t| t.runs.get(run_id).is_some_and(|e| e.unattended))
            .unwrap_or(false)
    }

    /// 标记这次执行**没人能批授权**（群机器人 + 内置助手）。
    ///
    /// 比 [`mark_unattended`] 宽一档：`ask_user` 的问答照等（群里 / Projecty里都能答），
    /// 只有「允许 / 拒绝」这种授权直接拒 —— 群里没有审批通道。
    pub fn mark_no_approver(&self, run_id: &str) {
        let mut t = self.liveness.lock().unwrap_or_else(|e| e.into_inner());
        t.runs
            .entry(run_id.to_owned())
            .or_insert_with(LiveRun::pending)
            .no_approver = true;
    }

    /// 这次执行是不是「没人能批授权」？（同上，只影响要不要等，不影响权限边界）
    pub fn is_no_approver(&self, run_id: &str) -> bool {
        self.liveness
            .lock()
            .map(|t| t.runs.get(run_id).is_some_and(|e| e.no_approver))
            .unwrap_or(false)
    }

    /// 这次执行是不是被**人**叫停的？（结束时据此写 `stopped` 而不是 `failed`）
    pub fn stop_requested(&self, run_id: &str) -> bool {
        self.liveness
            .lock()
            .map(|t| t.runs.get(run_id).is_some_and(|e| e.stop_requested))
            .unwrap_or(false)
    }

    /// 记下这一轮**当前阶段**（`model` / `tool` / `retry` / `compact`）。
    ///
    /// 同一个阶段重复上报不重置计时 —— 连续调三次工具，「工具」的时长应该接着算，
    /// 而不是每调一次就归零。换阶段才刷新 `since`。
    pub fn set_phase(&self, run_id: &str, phase: &str) {
        if run_id.trim().is_empty() || phase.trim().is_empty() {
            return;
        }
        let mut m = match self.phases.lock() {
            Ok(m) => m,
            Err(e) => e.into_inner(),
        };
        match m.get_mut(run_id) {
            Some(s) if s.phase == phase => {}
            Some(s) => {
                s.phase = phase.to_owned();
                s.since = Instant::now();
            }
            None => {
                m.insert(
                    run_id.to_owned(),
                    PhaseState {
                        phase: phase.to_owned(),
                        since: Instant::now(),
                    },
                );
            }
        }
    }

    /// 一次上下文压缩**开始**：阶段切到 `compact`，并往流里推一条实时信号。
    ///
    /// 界面拿它在压缩发生的那个位置画一条 loading 横栏 —— 压缩本身是一次几秒的模型
    /// 调用，之前这段时间界面上什么都没有，用户只看到 agent 忽然停住。压完那条
    /// `KIND_COMPACT`（带摘要正文）仍由调用方自己推；这一行会被 [`Self::rendered_lines`]
    /// 滤掉，不进终帧也不落盘（见 `stream::KIND_COMPACTING`）。
    pub fn begin_compaction(&self, run_id: &str) {
        self.set_phase(run_id, "compact");
        self.push_live_line(run_id, LiveLine::new(KIND_COMPACTING, ""));
    }

    /// 这一轮结束了 / 被回收了 ⇒ 把阶段摘掉（面板不该再显示「等模型」）。
    pub fn clear_phase(&self, run_id: &str) {
        if let Ok(mut m) = self.phases.lock() {
            m.remove(run_id);
        }
    }

    // ── 瀑布图（诊断面板「执行详情」）──────────────────────────────────────
    // 记的是「这一轮的时间都花在哪了」：每根条一段（模型调用 / 压缩 / 重试退避），
    // 工具调用由 `ToolCallRecord` 自带起止，不重复记。同一段的 begin/end 配对由调用方
    // 负责（`assistant::run` 里每个 `set_phase("model")` 的入口都配了）——
    // 这里的自动闭合只是兜底，别靠它表达语义。

    /// 开一段。⚠️ 会把**还开着**的上一段顺手关掉（正常路径都有显式 end；这里是
    /// 防御 —— 瀑布图上不该出现两根同时开着的条）。
    pub fn trace_begin(&self, run_id: &str, kind: &str, label: impl Into<String>) {
        if run_id.trim().is_empty() {
            return;
        }
        if let Ok(mut m) = self.traces.lock() {
            let v = m.entry(run_id.to_owned()).or_default();
            if let Some(last) = v.last_mut() {
                if last.finished_at.is_none() {
                    let now = now();
                    last.duration_ms = Some(rfc_diff_ms(&last.at, &now).unwrap_or(0));
                    last.finished_at = Some(now);
                }
            }
            v.push(TraceSpan {
                kind: kind.to_owned(),
                label: label.into(),
                at: now(),
                finished_at: None,
                duration_ms: None,
                input_tokens: None,
                output_tokens: None,
                cached_input_tokens: None,
                failed: false,
            });
        }
    }

    /// 关掉**最近那根模型条**（开着就关上；关了但还没用量就补上 —— rig 的
    /// `CompletionCall` 有时晚于工具事件到，两种顺序都得接得住）。
    pub fn trace_model_end(
        &self,
        run_id: &str,
        counts: Option<crate::assistant::TokenCounts>,
        failed: bool,
    ) {
        if run_id.trim().is_empty() {
            return;
        }
        if let Ok(mut m) = self.traces.lock() {
            let Some(v) = m.get_mut(run_id) else { return };
            let Some(span) = v.iter_mut().rev().find(|s| s.kind == "model") else {
                return;
            };
            if span.finished_at.is_none() {
                let now = now();
                span.duration_ms = Some(rfc_diff_ms(&span.at, &now).unwrap_or(0));
                span.finished_at = Some(now);
                span.failed = failed;
            }
            if let Some(c) = counts {
                span.input_tokens = Some(c.input);
                span.output_tokens = Some(c.output);
                span.cached_input_tokens = Some(c.cached);
            }
        }
    }

    /// 关掉**最近那根指定种类的条**（`compact` / `retry` 用；模型条走 [`Self::trace_model_end]，
    /// 它还要补用量）。开着就关上，不匹配就不动 —— 防错配。
    pub fn trace_end_kind(&self, run_id: &str, kind: &str) {
        if run_id.trim().is_empty() {
            return;
        }
        if let Ok(mut m) = self.traces.lock() {
            let Some(v) = m.get_mut(run_id) else { return };
            let Some(span) = v
                .iter_mut()
                .rev()
                .find(|s| s.kind == kind && s.finished_at.is_none())
            else {
                return;
            };
            let now = now();
            span.duration_ms = Some(rfc_diff_ms(&span.at, &now).unwrap_or(0));
            span.finished_at = Some(now);
        }
    }

    /// 收尾：关掉还开着的最后一段（`run_ok=false` 时模型段标失败 —— 跑挂了的轮次，
    /// 那根没等到 `CompletionCall` 的条就该是红的），然后**整份搬出内存**交给记录落盘。
    pub fn trace_take(&self, run_id: &str, run_ok: bool) -> Vec<TraceSpan> {
        match self.traces.lock() {
            Ok(mut m) => {
                if let Some(v) = m.get_mut(run_id) {
                    if let Some(last) = v.last_mut() {
                        if last.finished_at.is_none() {
                            let now = now();
                            last.duration_ms = Some(rfc_diff_ms(&last.at, &now).unwrap_or(0));
                            last.finished_at = Some(now);
                            if last.kind == "model" && !run_ok {
                                last.failed = true;
                            }
                        }
                    }
                }
                m.remove(run_id).unwrap_or_default()
            }
            Err(e) => e.into_inner().remove(run_id).unwrap_or_default(),
        }
    }

    /// 这个连接现在有正在跑的执行吗？（活动流轮询据此决定轮询快慢）
    ///
    /// ⚠️ 看真值表，不看记录里的 `status` —— 重启残留的 `running` 记录不是「在跑」。
    pub fn has_running(&self, name: &str) -> bool {
        self.liveness
            .lock()
            .map(|t| t.runs.values().any(|e| e.conn == name))
            .unwrap_or(false)
    }

    /// 这个连接**正在跑**的轮次所在的会话 id（左栏条目转圈用：定时任务 / 群机器人
    /// 触发的后台轮也在这里 —— 它们都按 thread_id 归会话）。
    /// 只算 `running`：idle（CLI 答完停在输入框）不算「在执行」。
    ///
    /// ⚠️ 只是 [`Status::live_thread_states`] 的一个筛选 —— **别再各写一份判据**。
    pub fn running_thread_ids(&self, name: &str) -> Vec<String> {
        self.live_thread_states(name)
            .into_iter()
            .filter(|(_, st)| *st == "running")
            .map(|(t, _)| t)
            .collect()
    }

    /// 占住「这条会话的这一轮」：已被占 / 已有轮次在跑 ⇒ `None`。
    ///
    /// ⚠️ 这是**占位 + 凭证**，不是「查一眼」：查询和拉起之间隔着拿并发票、拼上文等
    ///    好几步，两个触发（事件唤醒 + 定时扫描）完全可能同时查完 ⇒ 同一会话并行两轮
    ///    （2026-10-28 用户：同一会话同时只跑一轮是全局约束）。
    ///    凭证 drop 即放回（提前 return / panic 展开都算），所以持有者要把它**带进**
    ///    真正执行的那条任务里，而不是调用处一返回就丢掉。
    pub fn try_claim_thread(&self, name: &str, thread_id: &str) -> Option<ThreadClaim> {
        let key = LeaseKey::Thread(name.to_owned(), thread_id.to_owned());
        // 查「有没有人在用这条会话」和「占位」在**同一次加锁**里做完 —— 占位表和
        // 存活表是同一张，中间没有窗口。
        let mut t = self.liveness.lock().unwrap_or_else(|e| e.into_inner());
        if t.leases.contains(&key) || Self::busy_in(&t, name, thread_id) {
            return None;
        }
        t.leases.insert(key.clone());
        Some(ThreadClaim {
            liveness: self.liveness.clone(),
            key,
        })
    }

    pub(super) fn  busy_in(t: &LiveTable, name: &str, thread_id: &str) -> bool {
        t.runs
            .values()
            .any(|e| e.conn == name && e.thread.as_deref() == Some(thread_id))
    }

    /// 占住一条定时任务的这一轮（同一 job 不并发；不排队，避免堆积）。
    pub fn begin_job(&self, job_id: &str) -> Option<JobClaim> {
        let key = LeaseKey::Job(job_id.to_owned());
        let mut t = self.liveness.lock().unwrap_or_else(|e| e.into_inner());
        if !t.leases.insert(key.clone()) {
            return None;
        }
        Some(JobClaim {
            liveness: self.liveness.clone(),
            key,
        })
    }

}
