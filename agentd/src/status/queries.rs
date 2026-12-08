//! 查询侧：运行状态、详情、线程、分页，以及快照 / 诊断 / 启动恢复。
//!
//! 从 `status.rs` 机械拆出，公开接口与单测不变；private 方法提为 `pub(super)`
//! 以便同组其它 impl 块与测试模块互调（可见性仍限于 `status` 模块内）。

use super::*;

impl Status {
    /// 每条会话**此刻的真实状态** —— 左栏「执行中」转圈和 CLI 终端右上角那颗状态标
    /// **共用的唯一出口**（2026-10-23 用户：「这里任务右侧的运行中状态和 CLI 终端右上角的
    /// 状态不匹配……可否是一个状态」）。
    ///
    /// - `"running"` = 正在干活：有 `running` 的轮，或者裸 PTY 最近 `IDLE_SECS` 秒内有真实输出；
    /// - `"idle"` = 进程还活着但没在干活：CLI 答完停在输入框（记录是 idle，或裸 PTY 闲着）；
    /// - **没有条目** = 没有活进程 ⇒ 界面回落到记录里的状态（`stopped` / `ok` / `failed`）。
    ///
    /// ⚠️ 为什么非看裸 PTY 不可：CLI 会话「重开终端接着聊」那条 PTY **不落 RunRecord**
    ///    （2026-10-23 去轮次），种子记录永远停在它当初结束时的样子（常常是 `stopped`）
    ///    ⇒ 只看记录就会出现「左栏转圈、终端右上角已停止」这种自相矛盾的画面。
    ///
    /// 两个来源（① 记录 ② 裸 PTY），`running` 压过 `idle`。
    pub fn live_thread_states(&self, name: &str) -> Vec<(String, &'static str)> {
        let mut map: std::collections::HashMap<String, &'static str> =
            std::collections::HashMap::new();
        // ① 记录里 running / idle 的轮（内置轮、定时任务、机器人、**首次发起**的 CLI 都在这）
        //    ⚠️ 只收**真值表里还活着**的：重启残留的 `running` / `idle` 记录只是没来得及
        //       翻面，不是「还在跑」（否则左栏永远转圈）。先拷出来再查表，避免
        //       `inner` 与 `liveness` 两把锁嵌套。
        let mut from_records: Vec<(String, String, &'static str)> = Vec::new();
        if let Ok(l) = self.inner.lock()
            && let Some(c) = l.iter().find(|c| c.name == name)
        {
            for r in c.runs.iter() {
                let t = r.thread_id.clone();
                let st = if r.is_running() {
                    "running"
                } else if r.state() == IDLE {
                    "idle"
                } else {
                    continue;
                };
                from_records.push((r.id.clone(), t, st));
            }
        }
        for (id, t, st) in from_records {
            if !self.is_live(&id) {
                continue;
            }
            // 同一条会话可能有多条记录（多轮）⇒ running 压过 idle
            if map.get(&t).copied() != Some("running") {
                map.insert(t, st);
            }
        }
        // ② 裸 PTY（CLI 重开终端那条）
        for (tid, busy) in self.pty.live_resume_threads(IDLE_SECS) {
            let st = if busy { "running" } else { "idle" };
            if st == "running" || !map.contains_key(&tid) {
                map.insert(tid, st);
            }
        }
        let mut out: Vec<(String, &'static str)> = map.into_iter().collect();
        out.sort();
        out
    }

    /// 这条会话现在**能不能删**？`false` = 还占着连接（进程活着，或答完停在终端等你输入）。
    ///
    /// ⚠️ 判据只有这一处 —— 界面上的按钮样式与 `ui::delete_run` 的拦截都读它，
    ///    免得出现「按钮看着能点、点下去被后端拒」。
    ///
    /// ⚠️⚠️ **只认内存真值表，不问磁盘**。记录说 `running`/`idle` 只代表「它曾经活着」；
    ///    真正还活着的每一条都一定在 `liveness` 里（`begin_run` 在 `start_run` 之前建表，
    ///    内置 / 管道 / PTY 三种形态共用同一条，`RunGuard` 跟执行同生共死）。
    ///    表里没有 ⇒ 重启前留下的幽灵 ⇒ 放行，否则那条会话永远「还有执行在跑」、删不掉
    ///    （2026-10-25 用户：「老的使用 cursor cli 的会话，删都删不了了」）。
    ///
    ///    以前这里靠「磁盘上有没有同一 id 的结束行」来猜，每次删会话都要扫一遍 jsonl；
    ///    现在只查一张内存表 —— 结果一样，但不依赖写盘是否成功。
    pub fn can_forget(&self, name: &str, run_id: &str) -> bool {
        let mut rec = None;
        self.with_run_existing(run_id, name, |c| {
            rec = c.runs.iter().find(|r| r.id == run_id).cloned();
        });
        let Some(rec) = rec else {
            // 内存里压根没有这条 ⇒ 谈不上「在跑」（磁盘那边不归这里判）。
            return true;
        };
        if !rec.is_active() {
            return true;
        }
        !self.is_live(run_id)
    }

    /// 这条会话**此刻还活着的** run id（只看内存真值表，不问磁盘）。
    ///
    /// ⚠️ 为什么需要（`2026-11-22` 用户报「删了定时任务，浮层还挂着运行中」）：
    ///    删会话 / 删任务清 run 时一向靠 `history::runs_of_thread` 从**盘上**反查 run id，
    ///    但一条卡死 / 还没结束的 run 从不 `finish_run` ⇒ 盘上没有它 ⇒ 反查为空 ⇒
    ///    stop / forget 全被跳过，run 永远残留在内存里（浮层显示、占并发额度、动态 tab
    ///    还翻得到）。真值表 `liveness` 里才有它 —— 每条活着的 run 都带 `conn` + `thread`。
    ///    删除路径要把这个结果和盘上的取并集，才不会漏掉没落盘的活跃 run。
    pub fn live_run_ids_of_thread(&self, name: &str, thread_id: &str) -> Vec<String> {
        self.liveness
            .lock()
            .map(|t| {
                t.runs
                    .iter()
                    .filter(|(_, r)| r.conn == name && r.thread.as_deref() == Some(thread_id))
                    .map(|(id, _)| id.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// 把一条**已经结束**的会话从内存里摘掉（磁盘那半边见 `history::remove`）。
    ///
    /// ⚠️ 只摘 `inner.runs`，其余运行时状态交给 `prune()`。
    /// ⚠️ 还活着的**不许**走到这里（调用方先问 `can_forget`）。
    pub fn forget_run(&self, name: &str, run_id: &str) {
        self.with(name, |c| c.runs.retain(|r| r.id != run_id));
        self.prune();
    }

    /// 撤回用：把内存里**这条及其之后**的记录都摘掉（跟 `history::truncate_from` 对称）。
    ///
    /// ⚠️ 只清盘不清内存的话，5 秒一次的 `/api/status` 会把撤掉的对话又画回来。
    pub fn forget_from(&self, name: &str, run_id: &str) {
        let mut dropping = false;
        self.with(name, |c| {
            c.runs.retain(|r| {
                if r.id == run_id {
                    dropping = true;
                }
                !dropping
            });
        });
        self.prune();
    }

    /// 清空这个连接在内存里**已经结束**的会话（磁盘那半边见 `history::clear`）。
    ///
    /// ⚠️ **还占着连接的（`running` / `idle`）留着** —— 进程还活着却把记录摘了，
    ///    界面就再也看不到它、也停不掉它了。返回清掉的条数，界面据此报一句人话。
    pub fn forget_finished(&self, name: &str) -> usize {
        let mut ids: Vec<String> = Vec::new();
        self.with(name, |c| {
            c.runs.retain(|r| {
                if r.is_active() {
                    true
                } else {
                    ids.push(r.id.clone());
                    false
                }
            });
        });
        self.prune();
        ids.len()
    }

    /// 一次执行的**详情**（含产物卡片 + AI 实时输出）。界面点「执行视图」时读它。
    pub fn run_detail(&self, name: &str, run_id: &str) -> Option<RunDetail> {
        self.run_detail_with(name, run_id, true, true, None)
    }

    /// 跟 [`run_detail`] 一样，但知道这条执行属于哪条会话 ⇒ 老执行只读那一个历史文件，
    /// 不再扫全部会话找 run id。
    pub fn run_detail_in_thread(
        &self,
        name: &str,
        run_id: &str,
        thread_id: &str,
    ) -> Option<RunDetail> {
        self.run_detail_with(name, run_id, true, true, Some(thread_id))
    }

    /// 只要状态时的详情：**不读 / 不渲染 AI 输出行**。
    ///
    /// `/api/runs?lines=0` 是 5 秒一拍的轮询，正文由 SSE 负责；以前它照样把 live 缓冲
    /// 克隆一遍 + 整份 markdown 渲染，然后在端点里 `lines = Vec::new()` 丢掉
    /// （见 `ui::get_run`）。长回答 / 多行过程时这是白烧 CPU。这里从源头跳过。
    pub fn run_detail_status(&self, name: &str, run_id: &str) -> Option<RunDetail> {
        self.run_detail_with(name, run_id, false, true, None)
    }

    pub fn run_detail_status_in_thread(
        &self,
        name: &str,
        run_id: &str,
        thread_id: &str,
    ) -> Option<RunDetail> {
        self.run_detail_with(name, run_id, false, true, Some(thread_id))
    }

    /// 最瘦的状态详情：**不读正文，也不克隆工具调用 / 产物**。
    ///
    /// 只给 5 秒轮询用；工具调用由 SSE 的 tool 帧触发一次完整刷新补回来。
    /// 工具体（入参 / 2KB 结果 / diff）在一次长任务里能叠到几十 KB，每 5 秒克隆一遍
    /// 纯属浪费。
    pub fn run_detail_lean(&self, name: &str, run_id: &str) -> Option<RunDetail> {
        self.run_detail_with(name, run_id, false, false, None)
    }

    pub fn run_detail_lean_in_thread(
        &self,
        name: &str,
        run_id: &str,
        thread_id: &str,
    ) -> Option<RunDetail> {
        self.run_detail_with(name, run_id, false, false, Some(thread_id))
    }

    pub(super) fn  run_detail_with(
        &self,
        name: &str,
        run_id: &str,
        with_lines: bool,
        with_tool_calls: bool,
        thread_id: Option<&str>,
    ) -> Option<RunDetail> {
        // 判据见 `detail_record`：**瘦身的内存记录必须让位给磁盘**（2026-10-16 用户报
        // 「点历史会话，之前的对话记录没有回显」—— 内存里那份 stdout 被清光了）。
        let run = with_summary_html(self.detail_record(name, run_id, thread_id)?);
        let run_workdir = run.workdir.clone();
        let set = self
            .artifacts
            .lock()
            .ok()?
            .get(run_id)
            .cloned()
            .unwrap_or_default();
        // 工具调用：内存那份优先（实时、最全）；重启后内存空了 ⇒ 回退到落盘在 `run.tool_calls`
        // 里那份（2026-10-21：入参/出参落盘，旧会话回显也能展开看参数/diff/error）。
        let tool_calls = if with_tool_calls {
            self.tool_calls
                .lock()
                .ok()
                .and_then(|m| m.get(run_id).cloned())
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| run.tool_calls.clone())
        } else {
            Vec::new()
        };
        // 瀑布图：内存那份优先（正在跑的实时记），重启 / 收尾后回退落盘那份。
        // 不跟 `with_tool_calls` 挂钩 —— 它只有几十条小结构，瘦轮询也带得动。
        let trace = self
            .traces
            .lock()
            .ok()
            .and_then(|m| m.get(run_id).cloned())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| run.trace.clone());
        // AI 输出：内存里那份优先（它比落盘的原始输出完整 —— 落盘会被截到 64KB）；
        // 没有（agentd 重启过）⇒ 现读这一轮的 `logs/<执行 id>.json`。
        // ⚠️ 只要状态时**整段跳过**：读盘 / 克隆 live 缓冲 / markdown 渲染都不做。
        let (lines, lines_truncated, lines_version) = if with_lines {
            // 正文 / 思考按 markdown 渲染（判据收在 `with_markdown` 里）。
            let (lines, truncated, version) = self.lines_of(run_id);
            (with_markdown(lines), truncated, version)
        } else {
            (Vec::new(), false, self.lines_version_of(run_id))
        };
        // 终端还活着才有「空闲多久」可言（进程一退 `pty.remove` 就把它摘掉了）。
        let idle_secs = self.pty.get(run_id).map(|s| s.idle_secs());
        Some(RunDetail {
            run,
            artifacts: set.items,
            artifacts_truncated: set.truncated,
            tool_calls,
            trace,
            lines,
            lines_truncated,
            lines_version,
            approvals: self.approvals_for(run_id),
            background: if with_tool_calls {
                crate::background::list(run_workdir.as_deref())
            } else {
                // 瘦身轮询：条幅只要状态，输出尾巴由原来的日志/终端接口单独取。
                crate::background::list_brief(run_workdir.as_deref())
            },
            // ⚠️ 这里**不** drain：SSE 流（`ui::run_stream`）也调 `run_detail`，会先把它掏空，
            //    轮到轮询的 `/api/runs` 反而拿不到。由 `get_run` 端点拿到 detail 后专门 drain 覆盖。
            web_urls: Vec::new(),
            idle_secs,
            thread: Vec::new(),
            context: None,
            context_summary: None,
        })
    }

    /// `run_detail` 从**哪儿**取这条记录。判据（按优先级）：
    ///
    /// 1. 内存这份**还占着连接**（`running` / `idle`）⇒ 它是唯一的活记录（磁盘上要么
    ///    没有，要么是更旧的一条，都不能盖掉它）；
    /// 2. 否则**磁盘赢** —— 那一行是 `finish_run` 落的终态，比内存里被挤过 / 只改了
    ///    一列的那份全；
    /// 3. 磁盘没有（刚落盘失败 / 刚起跑的）⇒ 退回内存那份，都没有才算不存在（别 404）。
    ///
    /// ⚠️ 这一轮的**原始输出**不在任何一份记录里，在 `logs/<执行 id>.json`（`lines_of` 读它）
    ///    —— 所以这里不再比较「谁带着 stdout」，两份都一样瘦。
    pub(super) fn  detail_record(
        &self,
        name: &str,
        run_id: &str,
        thread_id: Option<&str>,
    ) -> Option<RunRecord> {
        // ⚠️ 按 run_id 查归属，不直接信调用方的连接名：连接列表跟配置加载 / 重载走，
        //    可能跟这一轮的实际归属不同步（2026-11-21 /api/runs 连查 404 那次）。
        let mut mem = None;
        self.with_run_existing(run_id, name, |c| {
            mem = c.runs.iter().find(|r| r.id == run_id).cloned();
        });
        if let Some(m) = &mem
            && m.is_active()
        {
            return mem;
        }
        // 内存里只留最近 `RUNS_KEPT_MEM` 条 ⇒ 更旧的得**回磁盘找**。会话列表能翻出
        // 2000 条历史，点开一条老会话要是还只认内存，就会报 404「这次执行已经不在
        // 列表里了」—— 明明它就在那儿。
        // 知道是哪条会话 ⇒ 只读那一个文件；**没命中才回落到全量找**（会话 id 给错 / 老数据
        // 没有这个字段时，不能因此 404）。
        let disk = match thread_id {
            Some(tid) => match crate::history::find_in_thread(name, tid, run_id) {
                Ok(Some(hit)) => Some(hit),
                Ok(None) | Err(_) => {
                    let hit = crate::history::find(name, run_id);
                    if let Err(e) = &hit {
                        tracing::warn!(connection = %name, run = %run_id, error = %format!("{e:#}"), "回磁盘找这条执行失败");
                    }
                    hit.ok().flatten()
                }
            },
            None => {
                let hit = crate::history::find(name, run_id);
                if let Err(e) = &hit {
                    tracing::warn!(connection = %name, run = %run_id, error = %format!("{e:#}"), "回磁盘找这条执行失败");
                }
                hit.ok().flatten()
            }
        };
        disk.or(mem)
    }

    /// 一次执行的 **AI 输出行**：live buffer 优先，其次读**渲染后时间线**
    /// （`logs/<执行 id>-lines.json`），最后才从原始 stdout 现解析一遍。
    ///
    /// - live buffer 是正在跑的那一轮，最新；
    /// - 跑完 / 重启后读落盘那份渲染行 —— 它跟界面当时看到的一模一样，**不丢中间**；
    /// - 这次改动之前落下的老日志没有那份文件，才退回解析 stdout（那份被裁过，会少中间）。
    ///
    /// ⚠️ 只有「点开这一轮」才走这里 —— 原始输出不在轮次行里，翻列表 / 拼上文都不碰它。
    /// 只要版本号、不碰正文：状态轮询对账用（SSE 帧连续性）。
    ///
    /// 不在 live 表里（跑完 / 重启后）就给 0 —— 状态轮询不带正文，前端也不需要这个版本；
    /// 真正要正文时会走 `run_detail` / SSE 快照。
    pub(super) fn  lines_version_of(&self, run_id: &str) -> u64 {
        self.live
            .lock()
            .ok()
            .and_then(|m| m.get(run_id).map(|b| b.version))
            .unwrap_or(0)
    }

    pub(super) fn  lines_of(&self, run_id: &str) -> (Vec<LiveLine>, bool, u64) {
        if let Some(buf) = self.live.lock().ok().and_then(|m| m.get(run_id).cloned()) {
            return (buf.lines.clone(), buf.truncated, buf.version);
        }
        if let Some(saved) = crate::history::read_lines(run_id).ok().flatten() {
            let v = saved.lines.len() as u64;
            return (saved.lines, saved.truncated, v);
        }
        // 老数据：没有渲染行文件 ⇒ 退回原始输出（仍可能被 `OUTPUT_CAP` 裁过）。
        let raw = crate::history::read_output(run_id)
            .ok()
            .flatten()
            .and_then(|o| o.stdout);
        let parsed = raw
            .as_deref()
            .map(crate::stream::parse_lines)
            .unwrap_or_default();
        let v = parsed.len() as u64;
        (parsed, false, v)
    }

    /// 这条会话所在的**线程**：同连接 + 同工作目录的内置会话里，选中这条**之前**的每一轮。
    ///
    /// 为什么要有：每条消息都是一次新的执行（新 `run_id`），没有这条路的话，点开一条
    /// 历史会话只能看到**最后一轮**的输出 —— 2026-10-16 用户报的「之前的对话记录没有回显」。
    ///
    /// - 升序（旧的在前），最多 `turns` 轮，**最后一轮就是选中的这条自己**（界面据此只把
    ///   前 `n-1` 轮当「上文」，最后一轮走实时输出那一栏）；
    /// - **非内置会话直接空**：「线程」是内置助手一轮轮聊出来的概念，外部 CLI 的执行
    ///   （哪怕是管道模式）跟它没有连续性，别把同连接下内置助手聊过的话当成它的上文；
    /// - **只带同一条会话**（`thread_id` 相同）：新开会话的第一轮不会把别的会话聊过的
    ///   话当上文（2026-10-20 用户报的串会话）；
    /// - 候选集 = 磁盘全量（`stdout` 全的）+ 内存那 20 条（活记录磁盘上没有）；
    ///   同 id **有 `stdout` 的赢**（内存里多半是启动时的瘦身副本）。
    ///
    /// ⚠️ 界面走的是 `thread_window_and_usage`（线程 + 占用一把出）—— 这条只给测试用。
    #[cfg(test)]
    pub fn thread(&self, name: &str, run_id: &str, turns: usize) -> Vec<ThreadTurn> {
        let Some(sel) = self.run_detail(name, run_id).map(|d| d.run) else {
            return Vec::new();
        };
        // ACP 轮（`acp: true`）虽然 builtin=false，但它是结构化流：每轮的 prompt / reply /
        // lines 都落盘，跟内置助手一样有连续的多轮对话（docs/32）。不能按「外部 CLI 无
        // 连续性」把它当成空线程 —— 那样回显只剩当前一轮、上一轮的回复会消失。
        if !sel.builtin && !sel.acp {
            return Vec::new();
        }
        let Some(all) = self.thread_candidates(name, &sel) else {
            return Vec::new();
        };
        self.thread_from(all, turns)
    }

    /// 线程 + **上下文占用**一把出（要读同一份历史，别读两遍）。
    ///
    /// 占用里的「用了多少」是**模型报回来的真实用量**（`RunRecord.peak_input_tokens`，
    /// 这条会话最近一次报数的那轮），「窗口多大」是用户配置里填的那一个 —— 进度条上
    /// 没有一个字是估出来的。压缩那一格仍走 `build_thread_for` 的同一套判据。
    /// 非内置会话 ⇒ `None`（没有「线程」这个概念，也没有这条进度）。
    /// **只数同一条会话**（`thread_id`）的轮次 —— 跟实际发给模型的同一份历史。
    ///
    /// 界面「只先看最近 N 轮、往上滚再加载更早的分页」（1.75MB 一次拉全量太贵）
    /// 时：`want` 给那一页要几轮 —— ⚠️ 它**只影响展示那一页**，占用与压缩判据永远
    /// 按整条会话算（按这一页的 4 轮算就会报「没压缩」）。
    pub fn thread_window_and_usage(
        &self,
        name: &str,
        run_id: &str,
        thread_id: Option<&str>,
        want: usize,
        settings: &crate::config::AssistantSettings,
    ) -> (Vec<ThreadTurn>, Option<crate::assistant::ContextUsage>) {
        // 只要记录本身：以前走 `run_detail`，把 AI 输出行也读/渲染了一遍再丢掉。
        let Some(sel) = self.detail_record(name, run_id, thread_id) else {
            return (Vec::new(), None);
        };
        // ACP 轮放开：它有连续的多轮对话（见 `thread()` 同处注释）。PTY / 管道 CLI 轮
        // builtin=false 且 acp=false ⇒ 仍然空，不会把别的内置会话的话串进来。
        if !sel.builtin && !sel.acp {
            return (Vec::new(), None);
        }
        let Some(all) = self.thread_candidates(name, &sel) else {
            return (Vec::new(), None);
        };
        // 模型没配上下文窗口 ⇒ 进度条不画（`None`），但那一页的轮次照常出 ——
        // 「配置缺一项」不该把对话整个变白屏；执行那头的硬报错由 `assistant::run` 报。
        // ⚠️ 摘要从会话上读（`Thread.compaction`）⇒ 界面说的「压过没有」和执行那头发出去
        //    的上文是同一件事，不是按这一页的轮数现推出来的。
        // ⚠️ 占用按**这条会话的档位**算（覆盖套在设置上，2026-11-16 绑会话）——
        //    不然浮窗里调了档、下一拍又按全局算回去，看着像没生效。
        let thread = crate::threads::find(name, &sel.thread_id);
        let settings = crate::assistant::effective_settings(settings, thread.as_ref());
        let prior = crate::threads::find(name, &sel.thread_id).and_then(|t| t.compaction);
        let usage = crate::assistant::context_usage_for(
            &all,
            name,
            &sel.thread_id,
            prior.as_ref(),
            &settings,
        )
        .ok();
        (self.thread_from(all, want), usage)
    }

    /// 这条会话的**候选记录**（升序、已过滤到内置、含选中这条自己）。
    /// `None` = 历史读不动（当成没有线程，别把界面搞炸）。
    ///
    /// ⚠️ 2026-11-02 重做：轮次**按会话分文件**存（`history/<连接名>/<会话 id>.jsonl`）
    ///    ⇒ 这里直接读选中那条自己的文件，天生只有这一条会话的轮次。
    ///    「新开的会话却接着之前的对话聊」（2026-10-20 用户报）从此不可能发生 ——
    ///    不用再在内存里按 `thread_id` 筛一遍。
    /// ⚠️ **不按工作目录筛**：一条会话中途换过目录，轮次照样连着 —— 链按会话分文件、
    ///    只认 `thread_id`，界面环和实际发给模型的天然对得上。
    pub(super) fn  thread_candidates(&self, name: &str, sel: &RunRecord) -> Option<Vec<RunRecord>> {
        let disk = match crate::history::load(name, &sel.thread_id) {
            Ok(recs) => recs,
            Err(e) => {
                tracing::warn!(connection = %name, error = %format!("{e:#}"), "读线程历史失败");
                Vec::new()
            }
        };
        // 磁盘上同一条 run 可能有多行（append-only，「同 id 后写赢」）：先收拢成每 id 一行，
        // 否则同一个 run 重复进线程，前端 keyed each 直接 each_key_duplicate（2026-10-22 真机）。
        let mut disk = dedup_last_wins(disk);
        // 执行中的那一轮还没落盘，只能从内存并进来 —— 这里若按调用方传的连接名找，
        // 名字跟实际归属不一致时它就会从对话窗口里凭空消失（SSE 找不到落点）。
        let home = self.conn_of_run(&sel.id, name);
        let live: Vec<RunRecord> = self
            .inner
            .lock()
            .ok()
            .and_then(|l| l.iter().find(|c| c.name == home).map(|c| c.runs.clone()))
            .unwrap_or_default();
        for r in live {
            // 磁盘上没有、且确实属于**这条会话**的活记录（被 clear 清过等）⇒ 并进来。
            // ACP 轮同样放开（见 `thread_window_and_usage` 同处注释）——执行中的那一轮就靠
            // 这里进 thread，前端 SSE 才有「thread 最后一轮」这个正确落点可写。
            if (r.builtin || r.acp)
                && r.is_active()
                && r.thread_id == sel.thread_id
                && !disk.iter().any(|d| d.id == r.id)
            {
                disk.push(r);
            }
        }
        let cutoff = list_key(sel);
        // 选中的那条自己也过这个筛（它是内置的，见 `thread_and_usage` 的 early return）
        // ⇒ 天然在列。
        // ⚠️ **撤回占位行不进对话流**（2026-10-24）：它留着 prompt、没有输出，界面上会变成
        //    「你的问题 + 等待输出…」这种幽灵轮次。占位行的唯一用途是机器人时间线的
        //    「已撤回」卡（走 `records_of_thread`），跟这里的对话窗口无关。
        let mut all: Vec<RunRecord> = disk
            .into_iter()
            .filter(|r| (r.builtin || r.acp) && !r.revoked && list_key(r) <= cutoff)
            .collect();
        all.sort_by(|a, b| list_key(a).cmp(&list_key(b)));
        Some(all)
    }

    /// 候选记录 ⇒ 界面要的 `ThreadTurn` 列表（取尾 `turns` 轮，最后一项就是选中这条）。
    pub(super) fn  thread_from(&self, all: Vec<RunRecord>, turns: usize) -> Vec<ThreadTurn> {
        let skip = all.len().saturating_sub(turns.max(1));
        all.into_iter()
            .skip(skip)
            .map(|run| {
                let (lines, _, _) = self.lines_of(&run.id);
                let run = with_summary_html(run);
                ThreadTurn {
                    tool_calls: run.tool_calls.clone(),
                    trace: run.trace.clone(),
                    run,
                    lines: with_markdown(lines),
                }
            })
            .collect()
    }

    /// 会话列表**翻一页**（工作台左栏「滚到底加载更多」）。
    ///
    /// ⚠️ 为什么不复用 `/api/status`：那是 5 秒一次的高频轮询，每个连接只带内存里最近
    ///    `RUNS_KEPT_MEM`(20) 条。磁盘上每连接最多 2000 条，要翻的正是更旧的那些。
    /// ⚠️ 磁盘那份 `load_conn` 把这条连接下**每条会话的文件**都读一遍 —— 轮次行本来
    ///    就瘦（原始输出在 `logs/`，不在这儿），列表要的只是元信息。
    pub fn run_page(
        &self,
        name: &str,
        thread: Option<&str>,
        before: Option<(String, String)>,
        limit: usize,
    ) -> RunPage {
        let disk = match crate::history::load_conn(name) {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(connection = %name, error = %format!("{e:#}"), "会话列表读历史失败");
                Vec::new()
            }
        };
        // 内存里那 20 条：活记录（running / idle）磁盘上**没有**，得靠它并进来。
        let live: Vec<RunRecord> = self
            .inner
            .lock()
            .ok()
            .and_then(|l| l.iter().find(|c| c.name == name).map(|c| c.runs.clone()))
            .unwrap_or_default();
        page_records(disk, &live, thread, before, limit.clamp(1, RUNS_PAGE_MAX))
    }

    /// 群会话时间线用的**带正文**出口（2026-10-27 用户：「loading 结束后 agent 回复
    /// 还异步冒出来闪一下」）。每轮 `RunRecord` 之外再带一份渲染好的 `lines`
    /// （走 `lines_of` + `with_markdown`，跟普通会话 `thread_from` 同口径）——
    /// 前端一拍画完，不再「先画用户气泡、再逐个补 agent 回复」。
    ///
    /// 返回 `(RunRecord, 这一轮的 lines)` 列表，顺序旧 → 新。
    ///
    /// ⚠️ 这是「这条会话有哪些轮次、各自什么状态」的**唯一出口**。调用方别再自己
    ///    读 `history::records_of_thread` —— 那是第二套实现，只有盘上那份，
    ///    正在跑的那一轮会凭空消失（2026-10-26 收口前 `ui.rs::im_timeline` 就是这样）。
    /// ⚠️ 轮次按会话分文件存 ⇒ 这里只读这一条会话那一份（`history::load`），
    ///    单条群会话撑死到 `MAX_TURNS_PER_THREAD`，正文再按 `LINES_TAIL` 截 ——
    ///    原始输出本来就不在轮次行里，`lines_of` 只对尾部那几轮各读一个小文件。
    /// ⚠️ 只给**最近 `LINES_TAIL` 轮**带正文：更早的轮次是折叠的历史（点开才看），
    ///    全带会让首屏响应体奔着 MB 去。更早那些 `lines` 给空、前端那一轮被点开
    ///    再单独 `api.run` 补。
    pub fn records_of_thread_with_lines(
        &self,
        name: &str,
        thread_id: &str,
    ) -> Vec<(RunRecord, Vec<crate::stream::LiveLine>)> {
        const LINES_TAIL: usize = 20; // 最近多少轮带正文（更早的点开再补）
        let disk = match crate::history::load(name, thread_id) {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(connection = %name, error = %format!("{e:#}"), "会话轮次读全量历史失败");
                Vec::new()
            }
        };
        let live: Vec<RunRecord> = self
            .inner
            .lock()
            .ok()
            .and_then(|l| l.iter().find(|c| c.name == name).map(|c| c.runs.clone()))
            .unwrap_or_default();
        let live: Vec<RunRecord> = live
            .into_iter()
            .filter(|r| r.thread_id == thread_id)
            .collect();
        let mut out: Vec<RunRecord> = merge_disk_records(disk, &live);
        out.reverse(); // 旧 → 新
        let total = out.len();
        out.into_iter()
            .enumerate()
            .map(|(i, run)| {
                // 尾部 LINES_TAIL 轮带正文；更早的留空（`lines: []`）。
                let in_tail = i + LINES_TAIL >= total;
                let lines = if in_tail {
                    let (l, _, _) = self.lines_of(&run.id);
                    with_markdown(l)
                } else {
                    Vec::new()
                };
                (with_summary_html(run), lines)
            })
            .collect()
    }

    pub fn load_history_from_disk(&self) {
        if let Ok(mut list) = self.inner.lock() {
            for c in list.iter_mut() {
                // 只要「最近 20 条」的元信息。
                match crate::history::load_conn(&c.name) {
                    Ok(recs) => {
                        // jsonl 顺序是旧→新 ⇒ 取**尾部** 20 条就是最新的 20 条。
                        // ⚠️ 这里**不能再 reverse**：`merge_disk_records` 靠文件原序做
                        //    「同一 id 后写赢」（start_run 的 running 行 + finish_run 的
                        //    终版行 / 启动对账的 interrupted 行）。反转会把旧行当终版，
                        //    界面就永远停在「运行中」。排序交给 merge 自己按 at 降序做。
                        let skip = recs.len().saturating_sub(RUNS_KEPT_MEM);
                        let recs: Vec<RunRecord> = recs.into_iter().skip(skip).collect();
                        c.runs = merge_disk_records(recs, &c.runs);
                        // merge 会把内存里的活记录并进来 ⇒ 可能超过上限，再截一次。
                        c.runs.truncate(RUNS_KEPT_MEM);
                    }
                    Err(e) => {
                        tracing::warn!(connection = %c.name, error = %format!("{e:#}"), "历史加载失败")
                    }
                }
            }
        }
    }

    /// 只带连接状态的快照（测试 / 内部用；不带额度和本机资源）。
    pub fn snapshot(&self) -> Snapshot {
        self.snapshot_with(None)
    }

    /// `/api/status` 走这条：`cfg = Some` 时把**并发额度**和**本机资源**一起带上。
    ///
    /// 额度要读配置（全局值可能写的是 `0` = 自动，连接级上限也在配置里），
    /// 所以由调用方递进来，而不是 `Status` 自己去碰磁盘。
    pub fn snapshot_with(&self, cfg: Option<&crate::config::Config>) -> Snapshot {
        // ⚠️ 锁里只做「瘦身映射」，不 clone 整份 `RunRecord`：这个接口是高频轮询，
        //    连接一多，原来那份 `l.clone()` 会在锁内把 tool_calls / reply 全拷一遍。
        let connections = match self.inner.lock() {
            Ok(l) => l.iter().map(SnapshotConnection::from).collect(),
            Err(_) => Vec::new(),
        };
        let vi = self.version.lock().map(|v| v.clone()).unwrap_or_default();
        let local = crate::version::VERSION;

        // needs_update 只在有 min_projecty_version 时才算 —— 否则给 None（ui 不显示黄色提示条）
        let needs_update = vi
            .min_projecty_version
            .as_deref()
            .map(|min| !crate::version::is_at_least(local, min));

        let (slots, host) = match cfg {
            Some(c) => (
                self.slot_usage(c),
                crate::hostinfo::snapshot(
                    c.global_max_concurrent == 0,
                    c.effective_global_limit(),
                ),
            ),
            None => (Slots::default(), None),
        };

        Snapshot {
            connections,
            slots,
            host,
            projecty_version: local.to_owned(),
            server_version: vi.server_version,
            min_projecty_version: vi.min_projecty_version,
            force_update: vi.force_update,
            needs_update,
        }
    }

    /// 诊断面板的一次采样：谁在跑、慢在工具还是模型、搜索 / 终端 / 进程各花多少。
    ///
    /// ⚠️ 只在面板打开时由 `/api/diagnostics` 调用（1 秒一拍）。**别**把它挂进
    ///    `/api/status`：那个是常驻高频轮询，这里会读工具表 + 逐进程 `ps`。
    pub fn diagnostics(&self, cfg: &crate::config::Config) -> Diagnostics {
        let now = Utc::now();
        // 先拷一份小表：阶段只有几个字符串，别把它和 inner / tool_calls 的锁叠在一起。
        let phases: HashMap<String, (String, u64)> = self
            .phases
            .lock()
            .map(|m| {
                m.iter()
                    .map(|(k, v)| {
                        (
                            k.clone(),
                            (v.phase.clone(), v.since.elapsed().as_millis() as u64),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        // 当前活着的子进程 pid（管道 / PTY）。内置助手没有子进程 ⇒ 采不到 RSS。
        let pids: HashMap<String, u32> = {
            let t = match self.liveness.lock() {
                Ok(t) => t,
                Err(e) => e.into_inner(),
            };
            t.runs
                .iter()
                .filter_map(|(id, e)| match e.kind {
                    LiveKind::Pipe(pid) => Some((id.clone(), pid)),
                    _ => None,
                })
                .collect()
        };

        let mut runs = Vec::new();
        let mut running_tools = Vec::new();
        // 工具耗时画像的样本桶：工具名 → (已完成的耗时样本, 失败数)。
        // 样本来自**内存里最近那些轮次**的工具表（`RUNS_KEPT_MEM` 条轮 × 各自的工具），
        // 不落盘不持久 —— 这是「最近还行不行」的观察窗，不是审计账本。
        let mut buckets: HashMap<String, (Vec<u64>, usize, bool)> = HashMap::new();
        {
            let inner = match self.inner.lock() {
                Ok(l) => l,
                Err(e) => e.into_inner(),
            };
            // ⚠️ 锁序：inner → tool_calls。全仓没有反过来的嵌套（`prune` 是先放开
            //    inner 再拿 tool_calls），这里跟它保持同一个方向。
            let live = match self.tool_calls.lock() {
                Ok(m) => m,
                Err(e) => e.into_inner(),
            };
            for c in inner.iter() {
                for r in &c.runs {
                    let calls: &[ToolCallRecord] = live
                        .get(&r.id)
                        .map(|v| v.as_slice())
                        .unwrap_or(&r.tool_calls);
                    let mut tool_count = 0usize;
                    let mut running_count = 0usize;
                    let mut slowest: Option<u64> = None;
                    for call in calls {
                        tool_count += 1;
                        let started = DateTime::parse_from_rfc3339(&call.at)
                            .ok()
                            .map(|d| d.with_timezone(&Utc));
                        if let Some(ms) = call.duration_ms {
                            slowest = Some(slowest.map_or(ms, |m| m.max(ms)));
                            let human = call.name == "ask_user";
                            let e = buckets.entry(call.name.clone()).or_insert((
                                Vec::new(),
                                0usize,
                                human,
                            ));
                            e.0.push(ms);
                            // 保险丝：单工具样本封顶（只留最近这段）。单轮步数有
                            // `MAX_TURNS` 封顶，正常根本到不了；真撞上了（比如某个
                            // 轻工具每轮都调几百次 × 内存里 20 条轮）也就截断窗口，
                            // 别让每秒一次的聚合陪着涨。
                            if e.0.len() > 512 {
                                e.0.drain(..e.0.len() - 512);
                            }
                            if call.is_error == Some(true) {
                                e.1 += 1;
                            }
                        } else if call.is_error.is_none() {
                            // 还在跑：给「已经等了多久」，挂住的工具一眼可见。
                            running_count += 1;
                            let ms = started
                                .map(|t| (now - t).num_milliseconds().max(0) as u64)
                                .unwrap_or(0);
                            running_tools.push(DiagTool {
                                run_id: r.id.clone(),
                                conn: c.name.clone(),
                                name: call.name.clone(),
                                at: call.at.clone(),
                                ms,
                                is_error: None,
                                running: true,
                            });
                        }
                    }
                    let started = DateTime::parse_from_rfc3339(&r.at)
                        .ok()
                        .map(|d| d.with_timezone(&Utc));
                    let elapsed_ms = match (&r.finished_at, started) {
                        (Some(f), Some(a)) => DateTime::parse_from_rfc3339(f)
                            .ok()
                            .map(|f| (f.with_timezone(&Utc) - a).num_milliseconds().max(0) as u64)
                            .unwrap_or(0),
                        (None, Some(a)) => (now - a).num_milliseconds().max(0) as u64,
                        _ => 0,
                    };
                    let state = r.state();
                    // 有真实阶段就用真实的；没有（老记录 / 外部 CLI）才按工具表估算。
                    let (phase, phase_ms) = match phases.get(&r.id) {
                        Some((p, ms)) => (p.clone(), Some(*ms)),
                        None => {
                            let est = if running_count > 0 {
                                "tool"
                            } else if state == "running" {
                                "model"
                            } else {
                                state
                            };
                            (est.to_owned(), None)
                        }
                    };
                    let pid = pids.get(&r.id).copied();
                    let title: String = r
                        .prompt
                        .as_deref()
                        .or(if r.detail.is_empty() {
                            None
                        } else {
                            Some(r.detail.as_str())
                        })
                        .map(|s| s.lines().next().unwrap_or("").chars().take(60).collect())
                        .filter(|s: &String| !s.trim().is_empty())
                        .unwrap_or_else(|| r.id.chars().take(8).collect());
                    runs.push(DiagRun {
                        id: r.id.clone(),
                        conn: c.name.clone(),
                        thread_id: r.thread_id.clone(),
                        title,
                        at: r.at.clone(),
                        finished_at: r.finished_at.clone(),
                        status: state.to_owned(),
                        elapsed_ms,
                        builtin: r.builtin,
                        program: r.program.clone(),
                        input_tokens: r.input_tokens,
                        output_tokens: r.output_tokens,
                        peak_input_tokens: r.peak_input_tokens,
                        tool_count,
                        running_tools: running_count,
                        slowest_tool_ms: slowest,
                        phase,
                        phase_ms,
                        pid,
                        rss: None,
                    });
                }
            }
        }
        // `ps` 是 fork：必须等两张锁都放开再采，别让诊断面板拖着执行状态更新。
        for r in runs.iter_mut() {
            if let Some(pid) = r.pid {
                r.rss = crate::hostinfo::rss_of(pid);
            }
        }
        running_tools.sort_by(|a, b| b.ms.cmp(&a.ms));
        running_tools.truncate(15);
        runs.sort_by(|a, b| b.at.cmp(&a.at));

        // ── 工具耗时画像：按工具聚合成分位数，排序按 P95 ÷ P50（离群倍数）──
        // 等用户的工具不进排序，排到最后单独列（人的思考时长混进来只会误导）。
        let mut tool_stats: Vec<DiagToolStat> = buckets
            .into_iter()
            .map(|(name, (mut ds, failures, human))| {
                ds.sort_unstable();
                let n = ds.len();
                // 最近邻秩分位：P50 / P95 各取那一格（样本少时退化成它自己）。
                let pick = |p: usize| ds[((p * n + 99) / 100).clamp(1, n) - 1];
                DiagToolStat {
                    name,
                    count: n,
                    failures,
                    p50: pick(50),
                    p95: pick(95),
                    max: ds[n - 1],
                    total_ms: ds.iter().sum(),
                    human_wait: human,
                }
            })
            .collect();
        tool_stats.sort_by(|a, b| {
            // 离群倍数：P95 是 P50 的几倍。×1000 用整数比，免浮点。
            let ratio = |t: &DiagToolStat| t.p95.saturating_mul(1000) / t.p50.max(1);
            // ⚠️ 名字必须是决胜键：桶是每次采样现建的 HashMap，**每次迭代顺序都不同**——
            //    倍数并列的工具（P95 = P50 的那些「稳定工具」）没有决胜键就会每秒洗一次牌，
            //    人根本没动，榜在动（2026-11-15 用户报）。名字定序，并列就永远同序。
            let rank = |t: &DiagToolStat| (t.human_wait, std::cmp::Reverse(ratio(t)), t.name.clone());
            rank(a).cmp(&rank(b))
        });

        Diagnostics {
            at: crate::status::now(),
            pid: std::process::id(),
            uptime_secs: self.started.elapsed().as_secs(),
            self_rss: crate::hostinfo::self_rss(),
            host: crate::hostinfo::snapshot(
                cfg.global_max_concurrent == 0,
                cfg.effective_global_limit(),
            ),
            slots: self.slot_usage(cfg),
            runs,
            running_tools,
            tool_stats,
            search: crate::files::last_search(),
            pty: self.pty.stats(),
        }
    }

    /// 两层闸各占了多少、各排了多少 —— 占的数的是 [`LiveTable::runs`]（真在跑的执行），
    /// 排的数的是 [`Waiting`]（等票的）。
    pub(super) fn  slot_usage(&self, cfg: &crate::config::Config) -> Slots {
        let mut per: HashMap<String, usize> = HashMap::new();
        let mut total = 0usize;
        {
            let t = match self.liveness.lock() {
                Ok(t) => t,
                Err(e) => e.into_inner(),
            };
            for r in t.runs.values() {
                total += 1;
                *per.entry(r.conn.clone()).or_default() += 1;
            }
        }
        let (global_waiting, per_waiting) = {
            let w = match self.waiting.lock() {
                Ok(w) => w,
                Err(e) => e.into_inner(),
            };
            (w.global, w.per_conn.clone())
        };
        Slots {
            global_used: total,
            global_waiting,
            global_limit: cfg.effective_global_limit(),
            global_auto: cfg.global_max_concurrent == 0,
            // 名单跟执行状态同一份：真连接 + 「本机」—— 本机的执行也占额度，
            // 不加这一行的话「运行中」里有它、额度表里却没有，两处对不上。
            connections: cfg
                .runtime_connections()
                .into_iter()
                .map(|c| SlotUsage {
                    used: per.get(&c.name).copied().unwrap_or(0),
                    waiting: per_waiting.get(&c.name).copied().unwrap_or(0),
                    name: c.name,
                    limit: c.max_concurrent,
                })
                .collect(),
        }
    }
}
