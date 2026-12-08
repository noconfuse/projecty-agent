//! 实时侧：live 推送、审批问答、feed / 产物、工具记录、轮次标记与清理。
//!
//! 从 `status.rs` 机械拆出，公开接口与单测不变；private 方法提为 `pub(super)`
//! 以便同组其它 impl 块与测试模块互调（可见性仍限于 `status` 模块内）。

use super::*;

impl Status {
    /// 收一步 **AI 输出**（`runner` 边读子进程 stdout 边喂进来）。
    ///
    /// ⚠️ 这里**不判断 run 还在不在**：子进程被停掉之后读线程可能还会吐最后几行，
    /// 那几行是有价值的（往往正是报错原因），丢掉反而更难查。清理由 `prune` 负责。
    /// 启动时把每个连接的历史加载进内存（**只留最近 `RUNS_KEPT_MEM` 条**）。
    ///
    /// ⚠️⚠️ **不能整份覆盖**：内存里还活着但盘上那条被清掉 / 还没写进来的执行
    ///     （`clear` 会连 running 行一起删）会被 `c.runs = recs` 抹掉 —— 于是 reload 一次
    ///     就让执行视图报 404「这次执行已经不在列表里了」，直到它自己跑完才回来。
    ///     所以：**落盘记录为准，内存里还活着的记录并回来**（见 `merge_disk_records`）。
    ///
    /// ⚠️⚠️ **读的是瘦身轮次行 + 截断**，不是全量输出：内存里的 `c.runs` 只服务
    ///     `/api/status` 与「执行记录」弹窗，那两处本来就只显示最近 `RUNS_KEPT_MEM`(20)
    ///     条。2026-11-02 起重做后**盘上那份本来就是瘦的**（一行一轮，原始输出在
    ///     `logs/<执行 id>.json`）⇒ 不用再区分「瘦身副本 / 全量」，也没有「一次扫配置
    ///     把几百 MB 灌进内存」这回事。会话列表翻页**不靠这里**（走 `/api/runs/list`
    ///     直翻磁盘），点开老会话也**不靠这里**（`run_detail` 有 `history::find` 兜底）。
    pub fn push_live(&self, run_id: &str, step: Step) {
        // Push（工具行 / 「等你确认」）不频繁，落完盘用户就退应用也来得及；
        // Append 是一个 token 一次，只在内存追加，交给后台每秒那一拍统一 flush。
        let flush_now = matches!(&step, Step::Push(_));
        // apply 与通知在**同一把锁**里：订阅者看到的事件序与 apply 序严格一致，
        // 不会出现「先收到增量、后收到快照」的倒插。
        let Ok(mut m) = self.live.lock() else { return };
        let buf = m.entry(run_id.to_owned()).or_default();
        let lines_before = buf.lines.len();
        buf.push(step.clone());
        // ⚠️ `Step::Append` 在 `stream::apply` 里可能**升格成新行**：上一行是工具 / 错误 /
        //    原始行时不能接（Cursor 经 ACP「正文 → 工具 → 正文」就是这条）。后端明明另起了
        //    text 行，却还发 `append: true`，前端就会把这段正文接到它本地最后一行（那条 tool
        //    行）后面 —— 截图里的「正文贴在 MCP: tool 后面、且没有 markdown」正是这么来的：
        //    tool 行没有 html，`html_now()` 也只给 text 行出 html。帧的 append 必须按
        //    **apply 之后的事实**决定（2026-11-25）。
        let really_appended = matches!(&step, Step::Append(_)) && buf.lines.len() == lines_before;
        let ev = match &step {
            Step::Append(delta) => LiveEvent {
                run_id: run_id.to_owned(),
                v: buf.version,
                n: buf.lines.len(),
                append: really_appended,
                k: buf.lines.last().map(|l| l.kind.clone()).unwrap_or_default(),
                t: delta.clone(),
                h: buf.html_now(),
                end: None,
            },
            Step::Push(line) => LiveEvent {
                run_id: run_id.to_owned(),
                v: buf.version,
                n: buf.lines.len(),
                append: false,
                k: line.kind.clone(),
                t: line.text.clone(),
                // Push 不频繁（不是一个 token 一次），正文 / 压缩摘要行每次都带上渲染结果。
                h: (line.kind == KIND_TEXT || line.kind == KIND_COMPACT)
                    .then(|| crate::files::md_to_html(&line.text)),
                end: None,
            },
        };
        // 没人订阅（界面没开 SSE）时 send 返回 Err —— 正常，忽略。
        let _ = self.live_tx.send(ev);
        drop(m);
        // 落盘在锁外：`rendered_lines` 自己也要拿 `live` 这把锁，嵌套会死锁。
        if flush_now {
            self.flush_lines(run_id);
        } else if let Ok(mut d) = self.dirty_lines.lock() {
            d.insert(run_id.to_owned());
        }
    }

    /// 把这一轮**渲染后的时间线**写到 `logs/<id>-lines.json`（tmp + rename，
    /// 读的人永远看到一份完整的）。不是新格式 —— 收尾时 `finish_run` 写的就是这份，
    /// 这里只是把同一份提前写出来，重启对账后直接可读。
    pub fn flush_lines(&self, run_id: &str) {
        let Some((lines, truncated)) = self.rendered_lines(run_id) else { return };
        if lines.is_empty() {
            return;
        }
        // 2026-11-25 实机：外部 MCP 的云端门阀卡在轮次收尾后才答，卡片推的两行
        // 落进一个新建的 live buffer，随后整份覆盖 `*-lines.json` —— 盘上 17 个
        // 工具调用只剩「等你审核 / 你选了」两行。已收尾的轮次只许**追加**，不许覆盖。
        if self.is_live(run_id) {
            if let Err(e) = crate::history::save_lines(run_id, &lines, truncated) {
                tracing::warn!(run = run_id, error = %format!("{e:#}"), "进行中时间线落盘失败");
            }
            return;
        }
        let saved = match crate::history::read_lines(run_id) {
            Ok(Some(old)) => {
                let mut merged = old.lines;
                for line in lines {
                    if !merged.contains(&line) {
                        merged.push(line);
                    }
                }
                (merged, truncated || old.truncated)
            }
            Ok(None) => (lines, truncated),
            Err(e) => {
                // 读不到旧文件就别写：宁可晚一拍，也不能拿两行新卡盖掉整轮回显。
                tracing::warn!(run = run_id, error = %format!("{e:#}"), "已收尾时间线读取失败，跳过追加");
                return;
            }
        };
        if let Err(e) = crate::history::save_lines(run_id, &saved.0, saved.1) {
            tracing::warn!(run = run_id, error = %format!("{e:#}"), "收尾后追加时间线失败");
        }
    }

    /// 后台每秒一拍：把攒着的 token 增量统一落盘。
    pub fn flush_dirty_lines(&self) {
        let ids = std::mem::take(&mut *self.dirty_lines.lock().unwrap_or_else(|e| e.into_inner()));
        for id in ids {
            self.flush_lines(&id);
        }
    }

    /// 工具结果回来了（**不新增输出行**）：给 SSE 推一个只用于「该拉完整详情了」的信号。
    ///
    /// 5 秒轮询的瘦身版不带工具调用；工具行要从「调用中」翻成「完成 / 失败」必须有人
    /// 提醒前端补一拍。工具**调用**本来就会推一行 tool 行，结果是无声的 —— 这里补上。
    /// 不碰 `v` / `n` / 文本：前端看到 `k == "tool-result"` 只做一次完整刷新，不叠行。
    pub fn notify_tool_result(&self, run_id: &str) {
        let _ = self.live_tx.send(LiveEvent {
            run_id: run_id.to_owned(),
            v: 0,
            n: 0,
            append: false,
            k: "tool-result".to_owned(),
            t: String::new(),
            h: None,
            end: None,
        });
    }

    /// 订一份 live 增量（SSE 端点用）。
    ///
    /// ⚠️ 调用方必须**先订阅、再快照**：广播从订阅那一刻开始缓冲，二者之间到的
    ///    增量按版本号过滤重放，不丢不重（与 `pty::PtySession::subscribe` 同一套路）。
    pub fn subscribe_live(&self) -> broadcast::Receiver<LiveEvent> {
        self.live_tx.subscribe()
    }

    /// 订子代理步骤的逐字增量（右栏「子代理」的独立 SSE）。
    pub fn subscribe_sub_steps(&self) -> broadcast::Receiver<SubStepEvent> {
        self.sub_tx.subscribe()
    }

    /// 子代理吐出一步：只广播给界面，落盘由 `Recorder` 自己按批写。
    pub fn notify_sub_step(&self, run_id: &str, id: &str, task: &str, kind: &str, text: &str) {
        let _ = self.sub_tx.send(SubStepEvent {
            run_id: run_id.to_owned(),
            id: id.to_owned(),
            task: task.to_owned(),
            kind: kind.to_owned(),
            text: text.to_owned(),
        });
    }

    /// 收一行**原始**输出（stderr 走这条：它不是事件流，一行就是一行）。
    pub fn push_live_line(&self, run_id: &str, line: LiveLine) {
        self.push_live(run_id, Step::Push(line));
    }

    /// 推**终帧**（见 `LiveEvent::end`）—— 这一轮的正文到此定稿。
    ///
    /// 只该由 `finish_run` 调（它是终态的唯一出口）。载荷直接拿**此刻**那份不裁的
    /// 完整行，而不是让订阅端事后再去查：`finish_run` 末尾会 `prune`，等到端点读
    /// 的时候 live buffer 可能已经没了，那时从盘上读回来的东西跟流里推过的未必同源。
    pub(super) fn  push_end(&self, run_id: &str, lines: Vec<LiveLine>, truncated: bool) {
        // ⚠️⚠️ 必须补上 markdown → HTML 的渲染。`rendered_lines()` 拼的是 `LiveLine::new`
        //    （裸文本，`html` 是 None），原样推下去客户端会拿它**整份覆盖**掉已经渲染好的
        //    正文 —— 流式时是格式化过的、说完那一刻突然变回裸 `**` / 表格管道 / ``` 代码块
        //    （2026-11-14 用户截图报的就是这个）。
        let lines = with_markdown(lines);
        let _ = self.live_tx.send(LiveEvent {
            run_id: run_id.to_owned(),
            v: self.lines_version_of(run_id),
            n: lines.len(),
            append: false,
            k: "end".to_owned(),
            t: String::new(),
            h: None,
            end: Some(EndBody { lines, truncated }),
        });
    }

    /// 这次执行到现在 agent 说出来的**正文**（`text` 行按序拼起来）。
    ///
    /// 给**群机器人流式卡**轮询用（`im::stream`）：卡片那边要的是「AI 说了什么」，
    /// 工具行 / 思考过程都不往上推。为什么是轮询而不是订 `subscribe_live`：
    /// 那是一条广播通道（`LIVE_CH` 格缓冲），订阅者推卡有节流 ⇒ 高频增量下可能
    /// `Lagged` **丢字**；而飞书 / 企微的流式卡都吃**全量文本**（diff 在客户端算），
    /// 轮询当前快照既不会丢、又天然限了频。
    ///
    /// ⚠️ 只在内存里那份有：跑完落盘后 live buffer 会被挤掉，那时回空串
    ///    （流式卡在跑完前就该收尾，见 `im::stream::pump`）。
    pub fn live_text(&self, run_id: &str) -> String {
        self.run_reply(run_id).unwrap_or_default()
    }

    /// 这一轮增量流的版本号（每 `push_live` 一步 +1，含往最后一行续字）。
    ///
    /// 给 runner 的 ACP 静默看门狗当**心跳**：用它而不是 `lines.len()` —— 逐字流式时
    /// 行数不变、版本号一直在涨，拿行数当心跳会误杀正常输出。
    pub fn live_version(&self, run_id: &str) -> u64 {
        self.lines_version_of(run_id)
    }

    /// 这一轮**说过的正文**（`stream::KIND_TEXT` 那几行按顺序拼，不裁）。
    ///
    /// ⚠️ 这是 `RunRecord::reply` 唯一的来源：原始输出落盘前会从**中间**裁
    ///    （`history::truncate_output`），live 那份 `lines` 也会从最前面丢，只有 `LiveBuf::prose`
    ///    是有边的整段 —— 从裁过的东西里重算正文，丢的正是最后那段结论。
    /// 一行正文都没有 ⇒ `None`（这一轮确实没说话，不是解析失败）。
    pub fn run_reply(&self, run_id: &str) -> Option<String> {
        let prose = self
            .live
            .lock()
            .ok()?
            .get(run_id)
            .map(|b| b.prose.clone())
            .unwrap_or_default();
        (!prose.trim().is_empty()).then_some(prose)
    }

    /// 落盘用的**完整渲染后时间线**（界面那份 + 被上限挤掉的行）。
    /// `None` = 这一轮内存里根本没有缓冲（例如外部终端那一路没走解析视图）。
    pub fn rendered_lines(&self, run_id: &str) -> Option<(Vec<LiveLine>, bool)> {
        self.live
            .lock()
            .ok()
            .and_then(|m| m.get(run_id).map(|b| b.full_lines()))
    }

    /// 群机器人流式卡的正文 + **保序的简短工具进度**。
    /// 原始思考、工具参数和结果原文不进群；工具调用位置保留，避免多轮正文直接粘在一起。
    pub fn live_text_with_progress(&self, run_id: &str) -> String {
        let lines = self
            .live
            .lock()
            .ok()
            .and_then(|m| m.get(run_id).map(|b| b.lines.clone()))
            .unwrap_or_default();
        let calls = self
            .tool_calls
            .lock()
            .ok()
            .and_then(|m| m.get(run_id).cloned())
            .unwrap_or_default();
        progress_text(&lines, &calls)
    }

    // ── 人工确认（AI 想动手 ⇒ 挂起等人） ────────────────────────────────

    /// 挂起一个待确认操作，返回 `(id, 等人的接收端)`。
    ///
    /// 同时往这次执行的 AI 输出里落一行「等你确认」—— 不然用户只看到
    /// 「它不动了」，不知道是在等自己点头。
    pub fn request_approval(
        &self,
        root: &Path,
        run_id: &str,
        kind: &str,
        key: &str,
        summary: String,
    ) -> (String, oneshot::Receiver<bool>) {
        let (id, rx) =
            self.request_pending(root, run_id, kind, key, summary, Vec::new(), "等你确认", None, None, None);
        // String 通道还原成 bool（"true" = 放行，其它一律拒）。
        let (tx2, rx2) = oneshot::channel();
        tokio::spawn(async move {
            let v = rx.await.map(|s| s == "true").unwrap_or(false);
            let _ = tx2.send(v);
        });
        (id, rx2)
    }

    /// `ask_user` 挂起：**标题 + 选项**入队，**返回的通道给选中选项的原文**。
    ///
    /// `title` 进 `summary`（卡片标题，短）；描述挂在每个选项上（2026-10-26 用户：
    /// 「选项需要描述，title 层级不需要 desc」）。
    ///
    /// `doc` 是「先立方案」范式里那份**要人看的文档**的路径原文（`None` = 不带文档），
    /// 归一成相对工作目录是前端的事。
    ///
    /// ⚠️ 只有这一个入口：2026-11-14 收起「不带 doc」的那层包装（`request_question`）——
    ///    生产区全部走带 doc 的这条，包装只剩测试在调，等于白留一个分叉。
    pub fn request_question_doc(
        &self,
        run_id: &str,
        title: &str,
        options: Vec<crate::assistant::approval::AskOption>,
        doc: Option<&str>,
    ) -> (String, oneshot::Receiver<String>) {
        self.request_pending(
            Path::new(""),
            run_id,
            "ask_user",
            title,
            title.to_owned(),
            options,
            "问你",
            doc.map(str::trim).filter(|s| !s.is_empty()),
            None,
            None,
        )
    }

    /// 云端写权限门阀（docs/36）：拦下一条要审核的云端写，挂一张 ask_user 式选项卡等人答。
    ///
    /// ⚠️ 必须是**选项卡**（带 options）而不是 allow/reject 确认框 —— 群会话里确认框被
    /// `is_no_approver` 直接拒，选项卡在三家群卡都有现成回调链路（`im/ask_card.rs`）。
    /// 前端靠 `kind=cloud_write` 把它识别成门阀卡（但渲染走选项卡分支，跟 ask_user 一样）。
    pub fn request_cloud_write(
        &self,
        run_id: &str,
        title: &str,
        detail: Option<&str>,
        allow_remember: bool,
        preview: Option<serde_json::Value>,
    ) -> (String, oneshot::Receiver<String>) {
        // 同一轮只留一张：外部客户端连续发几笔写时，旧卡没答完又叠新卡，
        // 用户手上同时有几张「允许」按钮，点哪张都不对应眼前那一步。
        // 新卡挂上等于旧卡没答 ⇒ 按拒绝收单，等待方马上拿到 deny。
        self.dismiss_cloud_writes(run_id);
        self.request_pending(
            Path::new(""),
            run_id,
            "cloud_write",
            title,
            title.to_owned(),
            crate::assistant::approval::cloud_write_options(allow_remember),
            "等你审核云端操作",
            detail.filter(|s| !s.is_empty()),
            None,
            preview,
        )
    }

    /// 拆需求计划的挂卡入口：工具产出计划后不落库，挂在这里等人确认。
    /// 带 `plan` 载荷 ⇒ 前端在浮层里展开拆解图；`options` 为空 ⇒ 不判死（跟题卡一样常驻）。
    pub fn request_decomposition(
        &self,
        run_id: &str,
        title: &str,
        plan: serde_json::Value,
    ) -> (String, oneshot::Receiver<String>) {
        self.request_pending(
            Path::new(""),
            run_id,
            "decomposition",
            title,
            title.to_owned(),
            Vec::new(),
            "拆好了，等你确认",
            None,
            Some(plan),
            None,
        )
    }

    /// ACP 外部 agent 的权限请求入队（docs/32 §5.5）：跟 `ask_user` 同一张表 /
    /// 同一套前端选项卡，只是 `kind` 用 `acp_permission` 便于区分。
    ///
    /// 返回的 `rx` 给出用户选中的**选项 label**；调用方（runner 的桥接 task）负责
    /// 按 label → ACP `optionId` 的映射回包给 agent。这里不碰 ACP 协议细节。
    pub fn request_acp_permission(
        &self,
        run_id: &str,
        title: &str,
        options: Vec<crate::assistant::approval::AskOption>,
    ) -> (String, oneshot::Receiver<String>) {
        self.request_pending(
            Path::new(""),
            run_id,
            "acp_permission",
            title,
            title.to_owned(),
            options,
            "需要授权",
            None,
            None,
            None,
        )
    }

    /// ACP 原生 form elicitation 的一道题：跟 `acp_permission` 同一套前端选项卡，
    /// 返回用户选中的选项原文 / 自写文本；空串 = 取消。
    pub fn request_acp_elicitation(
        &self,
        run_id: &str,
        title: &str,
        options: Vec<crate::assistant::approval::AskOption>,
    ) -> (String, oneshot::Receiver<String>) {
        self.request_pending(
            Path::new(""),
            run_id,
            "acp_elicitation",
            title,
            title.to_owned(),
            options,
            "问你",
            None,
            None,
            None,
        )
    }

    /// 确认卡上的 `summary` 可能**两行**（第一行为什么问、第二行命令原文）。落进输出流时压成
    /// 一行再用 ` · ` 隔开 —— 那几行是「提个醒，去卡片上批」，撑成三段会把上下文挤掉。
    /// 超长截断也在这一处：确认卡本身不限这个长度，卡片上要看得全。
    pub(super) fn  flow_line(summary: &str) -> String {
        let flat = summary
            .replace('\n', " · ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if flat.chars().count() > 120 {
            let s: String = flat.chars().take(120).collect();
            format!("{s}…")
        } else {
            flat
        }
    }

    /// 私有公共核：入队一条待答，推一行 live line。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn  request_pending(
        &self,
        root: &Path,
        run_id: &str,
        kind: &str,
        key: &str,
        summary: String,
        options: Vec<crate::assistant::approval::AskOption>,
        verb: &str,
        doc: Option<&str>,
        plan: Option<serde_json::Value>,
        preview: Option<serde_json::Value>,
    ) -> (String, oneshot::Receiver<String>) {
        let id = next_approval_id();
        // 所有授权卡 / 选项卡都常驻等人，不判死。
        let info = crate::assistant::approval::ApprovalInfo {
            id: id.clone(),
            kind: kind.to_owned(),
            key: key.to_owned(),
            summary: summary.clone(),
            options,
            doc: doc.map(str::to_owned),
            plan,
            preview,
            at: now(),
        };
        self.push_live_line(
            run_id,
            LiveLine::new(
                crate::stream::KIND_TOOL,
                format!("{verb}：{}", Self::flow_line(&summary)),
            ),
        );
        let (tx, rx) = oneshot::channel();
        if let Ok(mut m) = self.approvals.lock() {
            m.insert(
                id.clone(),
                ApprovalPending {
                    run_id: run_id.to_owned(),
                    root: root.to_path_buf(),
                    info,
                    tx,
                },
            );
        }
        // 挂上 = 有人在等 ⇒ 窗口不在前台就吭一声（响一下 + Dock 图标跳）。
        // 挂在这个私有核上，确认框和问答题才不会各写一份（它们本来就是同一张表）。
        crate::gui::ask_attention();
        (id, rx)
    }

    /// 用户答完了：`allow` = 放行/拒绝；`remember` = 这一件以后不再问。
    /// 返回 `false` = 这条已经不在了（超时被收 / 重复提交），调用方当拒绝处理。
    pub fn resolve_approval(&self, id: &str, allow: bool, remember: bool) -> bool {
        let Some(p) = self.approvals.lock().ok().and_then(|mut m| m.remove(id)) else {
            return false;
        };
        if allow && remember {
            self.remember_approval(&p.root, &p.info.kind, &p.info.key);
        }
        // 决定本身落一行：回头翻这次执行时能看见「哪一下是人放的、哪一下是人拦的」。
        let verb = if allow {
            "放行了"
        } else {
            "没有放行"
        };
        self.push_live_line(
            &p.run_id,
            LiveLine::new(
                crate::stream::KIND_TOOL,
                format!("{verb}：{}", Self::flow_line(&p.info.summary)),
            ),
        );
        // 工具协程可能已经超时走掉（rx 丢了）—— send 失败无所谓，条目已经从表里摘掉。
        let _ =
            p.tx.send(if allow { "true".into() } else { "false".into() });
        true
    }

    /// 用户答完一道 `ask_user` 题：`answer` = 选中选项的原文（空串 = 点了 × / 被收掉，当「没答」）。
    /// 返回 `false` = 这条已经不在了（被收掉 / 重复提交），调用方当「没答」处理。
    pub fn resolve_question(&self, id: &str, answer: String) -> bool {
        let Some(p) = self.approvals.lock().ok().and_then(|mut m| m.remove(id)) else {
            return false;
        };
        // 落一行：回头翻这次执行时能看见「它问了什么、你选了什么」。
        // ⚠️ 没答就写「没答」，别替它记成「按它的判断继续」—— 没答之后是**停在这一步**
        //    （`prompts::PREAMBLE` 那条），不是一句「你看着办」。
        let line = if answer.is_empty() {
            "没答".to_owned()
        } else {
            format!("你选了：{answer}")
        };
        self.push_live_line(&p.run_id, LiveLine::new(crate::stream::KIND_TOOL, line));
        let _ = p.tx.send(answer);
        true
    }

    /// 挂起一条**浏览器指令**：入队 + 往这次执行的 AI 输出落一行。
    ///
    /// 那一行不只是给人看的：界面看到 tool 行有增量就会去刷 `/api/runs`，而
    /// `GET /api/browser/cmds` 是另一条 2 秒一轮的全局轮询在领活（见 `ui::browser_cmds`）——
    /// 不挂在「用户正看着这一轮」上，切去别的会话也照样执行。
    pub fn request_browser_cmd(
        &self,
        run_id: &str,
        action: &str,
        selector: &str,
        value: &str,
        url: &str,
    ) -> (String, oneshot::Receiver<String>) {
        let id = next_approval_id();
        let info = BrowserCmd {
            id: id.clone(),
            action: action.to_owned(),
            selector: selector.to_owned(),
            value: value.to_owned(),
            url: url.to_owned(),
            at: now(),
        };
        // 工具名已经在那一行的执行轨迹里，这里只说人话：读还是动、在哪一个东西上。
        // 「看」和「点」必须一眼分得开 —— 那页是用户正在用的界面，动它得看得见。
        let line = match action {
            "console" => "在右侧浏览器里看控制台报错".to_owned(),
            "inspect" | "list" => format!("在右侧浏览器里看 `{selector}`"),
            // 一次验一批（2026-11-04）：判定表在 `value` 那一格里，这里数出条数 ——
            // 「看了 15 个元素」和「看了一页」在轨迹里得是两件不同的事。
            "check" => {
                let n = serde_json::from_str::<Vec<serde_json::Value>>(value)
                    .map(|v| v.len())
                    .unwrap_or_default();
                format!("在右侧浏览器里验 {n} 条界面判定")
            }
            "click" => format!("在右侧浏览器里点 `{selector}`"),
            "fill" => format!("在右侧浏览器里往 `{selector}` 里打字"),
            "press" => format!("在右侧浏览器里按 {value}"),
            "scroll" => format!("在右侧浏览器里滚到 `{selector}`"),
            "reload" => "在右侧浏览器里重新加载这一页".to_owned(),
            _ => format!("在右侧浏览器里做 {action}"),
        };
        self.push_live_line(run_id, LiveLine::new(crate::stream::KIND_TOOL, line));
        let (tx, rx) = oneshot::channel();
        if let Ok(mut m) = self.browser_cmds.lock() {
            m.insert(
                id.clone(),
                BrowserCmdPending {
                    run_id: run_id.to_owned(),
                    info,
                    tx,
                },
            );
        }
        (id, rx)
    }

    /// 界面领活：当前所有待执行的浏览器指令（**不**取走，交活或超时才没）。
    pub fn pending_browser_cmds(&self) -> Vec<BrowserCmd> {
        self.browser_cmds
            .lock()
            .map(|m| {
                let mut v: Vec<BrowserCmd> = m.values().map(|p| p.info.clone()).collect();
                v.sort_by(|a, b| a.id.cmp(&b.id));
                v
            })
            .unwrap_or_default()
    }

    /// 界面交活：`result` = 探针那段 JSON，或一句失败原因。
    /// 返回 `false` = 这条已经不在了（工具刚超时撤掉 / 重复提交）—— 界面当无事发生。
    pub fn resolve_browser_cmd(&self, id: &str, result: String) -> bool {
        let taken = match self.browser_cmds.lock() {
            Ok(mut m) => m.remove(id),
            Err(_) => None,
        };
        let Some(p) = taken else { return false };
        // 落一行结果摘要：回头翻这一轮时能看见它到底看到了什么（失败也留痕，
        // 别让它悄悄换成另一个办法 —— 那正是「查不出为什么没生效」的形态）。
        let shown: String = result.chars().take(90).collect();
        let more = if result.chars().count() > 90 {
            "…"
        } else {
            ""
        };
        self.push_live_line(
            &p.run_id,
            LiveLine::new(
                crate::stream::KIND_TOOL,
                format!("页面回话：{shown}{more}"),
            ),
        );
        let _ = p.tx.send(result);
        true
    }

    /// 工具那侧超时/停止撤单：把条目摘掉，别让界面继续领一条没人接的活。
    pub fn cancel_browser_cmd(&self, id: &str) {
        let _ = self.browser_cmds.lock().ok().map(|mut m| m.remove(id));
    }

    /// 这次执行还在等确认的操作（界面确认框的数据源）。
    pub fn approvals_for(&self, run_id: &str) -> Vec<crate::assistant::approval::ApprovalInfo> {
        self.approvals
            .lock()
            .map(|m| {
                m.values()
                    .filter(|p| p.run_id == run_id)
                    .map(|p| p.info.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// 用户在这一轮挂着卡时**直接插了话** ⇒ 把卡按「没答」收掉，让工具从 `wait_reply` 醒来。
    ///
    /// ⚠️ 为什么必须有（2026-11-23 用户报）：插话只进 `steers` 收件箱，消费点在段界
    ///    （`assistant::mod` 的 `drain_steers`）。可卡没回话 ⇒ `ask_user` / `ensure_allowed`
    ///    的工具协程还挂在 `wait_reply` 上，段界永远走不到 ⇒ 卡不走、插话也进不了上文。
    ///    插话即「这张卡不答了」，跟题卡右上角 × / 确认框超时同口径：
    ///    - 问答题（`options`/`plan` 非空，含 ACP 权限 / elicitation / 拆需求）⇒ 回空串，
    ///      工具当「没答」返回；ACP 桥接拿到空串回 cancelled，语义正好对。
    ///    - 确认框 ⇒ 回 `false`，工具当「没批准」返回。
    ///    两种都会推一行 live line（「没答」/「没有放行」），回执和收卡在同一处完成。
    pub fn dismiss_pending_for_steer(&self, run_id: &str) {
        let cards = self.approvals_for(run_id);
        for info in cards {
            let is_question = !info.options.is_empty() || info.plan.is_some();
            if is_question {
                self.resolve_question(&info.id, String::new());
            } else {
                self.resolve_approval(&info.id, false, false);
            }
        }
    }

    /// 同一轮只保留最新一张云端写门阀卡：旧卡按「没答」收单并唤醒它的等待方。
    ///
    /// 2026-11-25 用户报「右下角后续出现多个卡片，每一个都能点」—— 那是外部 MCP
    /// 连续几笔写各挂一张卡。多张可点意味着用户可能批准一张早已过时的操作，
    /// 所以这里一律让旧卡失效，只留刚发出的这一笔。
    pub fn dismiss_cloud_writes(&self, run_id: &str) {
        let ids: Vec<String> = self
            .approvals
            .lock()
            .map(|m| {
                m.iter()
                    .filter(|(_, p)| p.run_id == run_id && p.info.kind == "cloud_write")
                    .map(|(id, _)| id.clone())
                    .collect()
            })
            .unwrap_or_default();
        // resolve_question 自己会再拿锁、推一行「没答」，所以不能在上面的锁里做。
        for id in ids {
            self.resolve_question(&id, String::new());
        }
    }

    /// 这一轮**已经结束** ⇒ 挂在它上面的待答条目全部收掉（确认框、问答题、浏览器指令）。
    ///
    /// ⚠️ 为什么要有这一步（2026-11-01）：「停止」是把执行循环整个 future **丢弃**
    ///    （`runner` 的 `select!` 一 break 就 drop），工具协程连同等回复的那半截一起没了，
    ///    它自己那句「没批就摘掉条目」的收尾**永远跑不到** ⇒ 界面留一张死卡：
    ///    记录都 `stopped` 了，卡还挂着，点下去也没人接。
    /// 收口因此放在终态出口（`finish_run`），不指望每条等待路径都记得收尾。
    pub fn cancel_pending_for(&self, run_id: &str) {
        if let Ok(mut m) = self.approvals.lock() {
            m.retain(|_, p| p.run_id != run_id);
        }
        if let Ok(mut m) = self.browser_cmds.lock() {
            m.retain(|_, p| p.run_id != run_id);
        }
    }

    /// 进程里**所有**还在等人答的条目（确认框 + 问答题），不限当前选中的那一轮。
    /// `GET /api/pending` 的数据源：界面每 2 秒领一拍，同 `/api/browser/cmds` 那个套路。
    pub fn pending_asks(&self) -> Vec<PendingAsk> {
        let live: Vec<(String, crate::assistant::approval::ApprovalInfo)> = self
            .approvals
            .lock()
            .map(|m| {
                m.values()
                    .map(|p| (p.run_id.clone(), p.info.clone()))
                    .collect()
            })
            .unwrap_or_default();
        if live.is_empty() {
            return Vec::new();
        }
        let Ok(inner) = self.inner.lock() else {
            return Vec::new();
        };
        let mut out: Vec<PendingAsk> = live
            .into_iter()
            .map(|(run_id, info)| {
                // 挂在哪一轮：连接名 + 会话 + 那一轮的原话。找不到（这一轮已经滑出内存列表）
                // ⇒ 留空 —— 条目本身照样能答，只是没法「点过去看」。
                let hit = inner.iter().find_map(|c| {
                    c.runs
                        .iter()
                        .find(|r| r.id == run_id)
                        .map(|r| (c.name.clone(), Some(r.thread_id.clone()), session_label(r)))
                });
                let (connection, thread_id, session) =
                    hit.unwrap_or_else(|| (String::new(), None, String::new()));
                PendingAsk {
                    info,
                    connection,
                    run_id,
                    thread_id,
                    session,
                }
            })
            .collect();
        // 等得最久排最前（id 是按挂上顺序递增的，见 `next_approval_id`）。
        out.sort_by(|a, b| a.info.id.cmp(&b.info.id));
        out
    }

    /// 这件事是不是已经被放行过了？（记忆键 `approval::memory_key`；工具执行前统一走
    /// `approval::ensure_allowed` —— 界面提示与后端放行永远是同一个答案。）
    pub fn approval_allows(&self, root: &Path, kind: &str, key: &str) -> bool {
        self.approval_memory
            .lock()
            .map(|m| m.contains(&crate::assistant::approval::memory_key(root, kind, key)))
            .unwrap_or(false)
    }

    pub(super) fn  remember_approval(&self, root: &Path, kind: &str, key: &str) {
        if let Ok(mut m) = self.approval_memory.lock() {
            m.insert(crate::assistant::approval::memory_key(root, kind, key));
        }
    }

    /// 云端写门阀上点过「始终允许」的那个工具，这条会话后面还要不要问（docs/36）。
    /// 高风险工具永远返回 `false`，就算历史上被写进过例外也不认。
    pub fn cloud_tool_allowed(&self, session: &str, tool: &str) -> bool {
        if crate::assistant::cloud_access::is_high_risk_tool(tool) {
            return false;
        }
        self.cloud_allow
            .lock()
            .map(|m| m.get(session).is_some_and(|s| s.contains(tool)))
            .unwrap_or(false)
    }

    /// 记一个「本次会话始终允许」的工具名。高风险工具拒记（第二道兜底）。
    pub fn remember_cloud_tool(&self, session: &str, tool: &str) {
        if crate::assistant::cloud_access::is_high_risk_tool(tool) {
            return;
        }
        if let Ok(mut m) = self.cloud_allow.lock() {
            m.entry(session.to_owned()).or_default().insert(tool.to_owned());
        }
    }

    /// 清掉这条会话记过的所有云端写例外（改档位时调用，等于「重置例外」）。
    pub fn clear_cloud_tools(&self, session: &str) {
        if let Ok(mut m) = self.cloud_allow.lock() {
            m.remove(session);
        }
    }

    /// 这一轮又建了一张任务，返回累计张数。
    ///
    /// 只用来判断「是不是已经连着建了第二张」—— 是的话在工具结果里当场点模型去调
    /// `propose_decomposition` 出整体计划。技能文档写清楚也不够：模型一口气建六张时
    /// 根本想不起来翻技能（2026-11-23 用户实测两次）。计数按 run 分键，跑完没人再看。
    pub fn note_task_created(&self, session: &str) -> u32 {
        let Ok(mut m) = self.task_creates.lock() else {
            return 0;
        };
        let n = m.entry(session.to_owned()).or_insert(0);
        *n = n.saturating_add(1);
        *n
    }

    /// 把一条产物挂到**时间窗匹配**的那次执行上。
    ///
    /// 怎么判断「属于哪次」：产物带的是后端 `operation_logs.created_at`，而每次执行
    /// 记着 `at`（开始）/ `finished_at`（结束）⇒ 取**最新的**那条覆盖了它的执行。
    /// 找不到（比如那条变更是人在网页上改的、或执行已经滑出列表）就丢掉 —— 不硬塞。
    pub fn push_artifact(&self, name: &str, art: Artifact) {
        // 「动态」流无条件全收（它是连接级的扁平时间线，不管归哪次执行）。
        self.feed_push(name, art.clone());
        let Ok(at) = DateTime::parse_from_rfc3339(&art.at) else {
            tracing::debug!(at = %art.at, "产物时间解析失败，丢弃");
            return;
        };
        let at = at.with_timezone(&Utc);

        let target = {
            let Ok(list) = self.inner.lock() else { return };
            let Some(c) = list.iter().find(|c| c.name == name) else {
                return;
            };
            // runs 是「新的在最前」⇒ 第一个命中的就是最新的那次。
            c.runs
                .iter()
                .find(|r| {
                    let Ok(start) = DateTime::parse_from_rfc3339(&r.at) else {
                        return false;
                    };
                    if start.with_timezone(&Utc) > at {
                        return false;
                    }
                    match r
                        .finished_at
                        .as_deref()
                        .and_then(|f| DateTime::parse_from_rfc3339(f).ok())
                    {
                        Some(end) => at <= end.with_timezone(&Utc),
                        // 还没结束 ⇒ 只要开始时间不晚于它，就算它的
                        None => true,
                    }
                })
                .map(|r| r.id.clone())
        };
        let Some(run_id) = target else {
            tracing::debug!(connection = %name, artifact = %art.id, "产物不属于任何一次执行，丢弃");
            return;
        };

        if let Ok(mut m) = self.artifacts.lock() {
            let set = m.entry(run_id).or_default();
            if set.items.len() >= ARTIFACTS_PER_RUN {
                set.truncated = true;
                return;
            }
            set.items.push(art);
        }
    }

    /// 记一次工具调用（内置助手 agent loop 里调的每一步）。
    ///
    /// 跟 `push_artifact` 不同：调用方（`assistant::run`）手里正攥着 `run_id`，
    /// 不用按时间窗猜归属。结果还没回来 ⇒ `is_error = None`（流程图上画「在跑」）。
    pub fn push_tool_call(&self, run_id: &str, rec: ToolCallRecord) {
        if let Ok(mut m) = self.tool_calls.lock() {
            m.entry(run_id.to_owned()).or_default().push(rec);
        }
    }

    /// 「动态」流入队：新的压尾，超 `FEED_MAX` 从最旧的丢。
    pub(super) fn  feed_push(&self, name: &str, art: Artifact) {
        if let Ok(mut m) = self.feeds.lock() {
            let v = m.entry(name.to_owned()).or_default();
            if v.len() >= FEED_MAX {
                let overflow = v.len() - FEED_MAX + 1;
                v.drain(..overflow);
            }
            v.push(art);
        }
    }

    /// 读一个连接的「动态」流：**新的在前**（UI 直接按这个顺序渲染）。
    pub fn feed(&self, name: &str) -> Vec<Artifact> {
        self.feeds
            .lock()
            .map(|m| m.get(name).cloned().unwrap_or_default())
            .unwrap_or_default()
            .into_iter()
            .rev()
            .collect()
    }

    // ── 本机工具调用上报（mcp-adapter → agentd）──────────────────────────

    /// 装配上报入口（启动时 UI 监听地址确定后调一次）。
    pub fn set_ingest(&self, url: String, token: String) {
        if let Ok(mut m) = self.ingest.lock() {
            *m = Some((url, token));
        }
    }

    /// 给 PTY 子进程注入的上报环境变量；没装配入口（`--no-ui`）就是空。
    pub fn ingest_env(
        &self,
        connection: &str,
        thread_id: Option<&str>,
        term: &str,
    ) -> Vec<(String, String)> {
        let Ok(g) = self.ingest.lock() else {
            return Vec::new();
        };
        let Some((url, token)) = g.as_ref() else {
            return Vec::new();
        };
        let mut env = vec![
            ("PROJECTY_AGENTD_EVENTS_URL".to_owned(), url.clone()),
            ("PROJECTY_AGENTD_EVENTS_TOKEN".to_owned(), token.clone()),
            (
                "PROJECTY_AGENTD_CONNECTION".to_owned(),
                connection.to_owned(),
            ),
            ("PROJECTY_AGENTD_TERM".to_owned(), term.to_owned()),
        ];
        if let Some(t) = thread_id.filter(|s| !s.trim().is_empty()) {
            env.push(("PROJECTY_AGENTD_THREAD".to_owned(), t.to_owned()));
        }
        env
    }

    /// 记一次工具调用：start / end 按 id 合并；结果晚到也能补上（乱序安全）。
    pub fn upsert_tool_event(&self, name: &str, ev: ToolEvent) {
        if ev.id.is_empty() {
            return;
        }
        if let Ok(mut m) = self.tool_events.lock() {
            let v = m.entry(name.to_owned()).or_default();
            if let Some(existing) = v.iter_mut().find(|e| e.id == ev.id) {
                if existing.at.is_empty() {
                    existing.at = ev.at.clone();
                }
                if existing.args.is_none() {
                    existing.args = ev.args.clone();
                }
                if ev.finished_at.is_some() {
                    existing.finished_at = ev.finished_at.clone();
                    existing.is_error = ev.is_error;
                    existing.result = ev.result.clone();
                    existing.error = ev.error.clone();
                    existing.duration_ms = ev.duration_ms;
                }
                if existing.thread_id.is_none() {
                    existing.thread_id = ev.thread_id.clone();
                }
                return;
            }
            if v.len() >= FEED_MAX {
                let overflow = v.len() - FEED_MAX + 1;
                v.drain(..overflow);
            }
            v.push(ev);
        }
    }

    /// 读一个连接的工具事件（按发起时间升序；上限 `FEED_MAX` 条）。
    pub fn tool_events(&self, name: &str) -> Vec<ToolEvent> {
        let mut v = self
            .tool_events
            .lock()
            .map(|m| m.get(name).cloned().unwrap_or_default())
            .unwrap_or_default();
        v.sort_by(|a, b| a.at.cmp(&b.at));
        v
    }

    /// 清空一个连接的「动态」数据（审计产物 + 本机工具事件）。供界面「清空」用。
    pub fn clear_feed(&self, name: &str) {
        if let Ok(mut m) = self.feeds.lock() {
            m.remove(name);
        }
        if let Ok(mut m) = self.tool_events.lock() {
            m.remove(name);
        }
    }

    // ── 轮次边界 ──────────────────────────────────────────────────────

    /// 登记 term → 归属（终端里按 Enter / 观察输出时定位是哪条会话）。
    ///
    /// 连接和会话都可以分开补：`runner` 起 PTY 时两者都有；重开终端的路径也一样。
    /// 只给其中一项时只更新那一项（另一项保留以前的值）。
    pub fn bind_term(&self, term: &str, connection: Option<&str>, thread_id: Option<&str>) {
        let connection = connection.map(str::trim).filter(|s| !s.is_empty());
        let thread = thread_id.map(str::trim).filter(|s| !s.is_empty());
        if connection.is_none() && thread.is_none() {
            return;
        }
        if let Ok(mut m) = self.term_bindings.lock() {
            let e = m.entry(term.to_owned()).or_default();
            if let Some(c) = connection {
                e.connection = Some(c.to_owned());
            }
            if let Some(t) = thread {
                e.thread_id = Some(t.to_owned());
            }
        }
    }

    pub fn thread_of_term(&self, term: &str) -> Option<String> {
        self.binding_of_term(term).and_then(|b| b.thread_id)
    }

    pub(super) fn  binding_of_term(&self, term: &str) -> Option<TermBinding> {
        self.term_bindings.lock().ok()?.get(term).cloned()
    }

    /// 外部工具上报的归属判定：先看它带来的 `term`（agentd 注入 env 的那条路），
    /// 再沿**进程祖先链**找 PTY（CLI 把 env 全吞掉时唯一还剩下的线索）。
    ///
    /// 返回 `(连接名, 会话 id)`；都认不出来 ⇒ `None`，调用方丢弃这条事件。
    pub fn resolve_ingest(
        &self,
        term: Option<&str>,
        pid: Option<u32>,
    ) -> Option<(String, Option<String>)> {
        if let Some(t) = term.map(str::trim).filter(|s| !s.is_empty())
            && let Some(b) = self.binding_of_term(t)
            && let Some(c) = b.connection
        {
            return Some((c, b.thread_id));
        }
        let id = self.pty.id_of_descendant(pid?)?;
        let b = self.binding_of_term(&id)?;
        Some((b.connection?, b.thread_id))
    }

    /// 开始新的一轮（终端里按 Enter / 重开终端 / 内置助手起跑时）。
    ///
    /// 同一时刻重复标记（重开终端和 runner 起跑撞在一起）只算一轮 —— 否则列表里会出现
    /// 两条起点相同、内容一条空一条有的「轮」。
    pub fn mark_turn(&self, thread_id: &str, at: &str) {
        if thread_id.trim().is_empty() {
            return;
        }
        if let Ok(mut m) = self.turns.lock() {
            let v = m.entry(thread_id.to_owned()).or_default();
            if v.last().map(|s| s == at).unwrap_or(false) {
                return;
            }
            v.push(at.to_owned());
            if v.len() > TURN_MARKS {
                let overflow = v.len() - TURN_MARKS;
                v.drain(..overflow);
            }
        }
    }

    /// 没有起点时才补一个（工具事件先到、Enter 没被识别到时兜底）。
    pub fn ensure_turn(&self, thread_id: &str, at: &str) {
        if thread_id.trim().is_empty() {
            return;
        }
        if let Ok(mut m) = self.turns.lock() {
            let v = m.entry(thread_id.to_owned()).or_default();
            if v.is_empty() {
                v.push(at.to_owned());
            }
        }
    }

    /// 这一轮从什么时候开始（RFC3339）。没有记录 ⇒ `None`（界面回落到整条 feed）。
    pub fn turn_started_at(&self, thread_id: &str) -> Option<String> {
        self.turns
            .lock()
            .ok()
            .and_then(|m| m.get(thread_id).and_then(|v| v.last().cloned()))
    }

    /// 这条会话的**全部轮次起点**（RFC3339，升序，最多 `TURN_MARKS` 个）。
    ///
    /// 「动态」靠它把工具调用切成一轮一轮（`/api/feed` 的 `turn_marks`）——
    /// 只有最后一项不够用：右侧列表要能往回点。
    pub fn turn_marks(&self, thread_id: &str) -> Vec<String> {
        self.turns
            .lock()
            .ok()
            .and_then(|m| m.get(thread_id).cloned())
            .unwrap_or_default()
    }

    /// 助手 `open_browser` 工具推一个地址进来：等界面 `/api/runs` 轮询时取走（右侧浏览器面板打开它）。
    pub fn push_web_url(&self, url: &str) {
        if let Ok(mut v) = self.pending_web_urls.lock() {
            v.push(url.to_owned());
        }
    }

    /// 界面 `/api/runs` 轮询时**取走并清空**所有待打开的地址（一次性信号，取过就忘）。
    pub fn drain_web_urls(&self) -> Vec<String> {
        self.pending_web_urls
            .lock()
            .map(|mut v| std::mem::take(&mut *v))
            .unwrap_or_default()
    }

    /// 工具结果回来了，按 rig 的调用 id 回标成败（找不到那条调用就当没说过 ——
    /// 重启 / 缓冲挤掉都可能让 result 对不上 call）。
    ///
    /// `result_json` = 工具返回的原文（成功时的 JSON 字符串）—— 文件写类工具成功的返回里
    /// 带 `diff` 字段，这里顺手抠出来存进 `rec.diff`（对话流变更卡片显示对比用）。
    pub fn mark_tool_result(
        &self,
        run_id: &str,
        call_id: &str,
        is_error: bool,
        result_json: Option<&str>,
    ) {
        let mut hit = false;
        if let Ok(mut m) = self.tool_calls.lock() {
            if let Some(v) = m.get_mut(run_id) {
                if let Some(rec) = v.iter_mut().find(|r| r.id == call_id) {
                    hit = true;
                    // 耗时只记第一次回标：同一笔结果重复回来不该把时长越算越长。
                    if rec.finished_at.is_none() {
                        let now = chrono::Utc::now();
                        rec.finished_at = Some(now.to_rfc3339());
                        rec.duration_ms = chrono::DateTime::parse_from_rfc3339(&rec.at)
                            .ok()
                            .map(|at| {
                                (now - at.with_timezone(&chrono::Utc))
                                    .num_milliseconds()
                                    .max(0) as u64
                            });
                    }
                    rec.is_error = Some(is_error);
                    rec.result = result_json.map(|s| {
                        let mut short: String = s.chars().take(2000).collect();
                        if s.chars().count() > 2000 {
                            short.push('…');
                        }
                        short
                    });
                    // 链真源要完整字节（迁移第①步）：短预览只够界面回显，链里存模型当年
                    // 收到的原文。撞上限不存 ⇒ 链侧 `complete=false`，不冒充完整。
                    if let Some(s) = result_json.filter(|s| s.chars().count() <= TOOL_RESULT_FULL_MAX) {
                        rec.full_result = Some(s.to_owned());
                    }
                    // 败了 ⇒ 把错误原文存进 `error`（对话流工具行点击展开用）。
                    if is_error {
                        rec.error = result_json.map(|s| s.chars().take(600).collect());
                    }
                    // 只在「文件写类 + 成了 + 还没存过」时抠 diff（失败 / 普通工具 / 重复回标都不动）。
                    if !is_error && rec.kind.as_deref() == Some("file") && rec.diff.is_none() {
                        if let Some(diff) = result_json.and_then(|j| extract_diff(j)) {
                            rec.diff = Some(diff);
                        }
                    }
                }
            }
        }
        if hit {
            // 工具结果没有可见行；瘦身轮询靠这个信号补一拍完整详情。
            self.notify_tool_result(run_id);
        }
    }

    /// 结果里带着图 ⇒ 记一笔「这张图在哪」（细节见 [`ToolCallRecord::image`]）。
    ///
    /// 路径**只从这次调用的参数里取**（`read_file` 的 `path`）：工具真读了哪个文件，
    /// 记录里就只能是那一个 —— 不让界面事后塞一条路径进来当读盘后门。
    /// 工具的结果里有图、参数里却没有路径（MCP 那种自带图片的工具）⇒ 不记，
    /// 界面照旧只显示文字结果。
    pub fn mark_tool_image(&self, run_id: &str, call_id: &str) {
        let path = {
            let m = match self.tool_calls.lock() {
                Ok(m) => m,
                Err(_) => return,
            };
            m.get(run_id)
                .and_then(|v| v.iter().find(|r| r.id == call_id))
                .and_then(|rec| rec.args.as_ref())
                .and_then(|a| a.get("path"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_owned()
        };
        if !path.is_empty() {
            self.set_tool_image(run_id, call_id, path);
        }
    }

    /// 工具**造**出来的产物（生图 / 生视频）：路径由工具在结果的结构化声明块里给出，
    /// assistant 主循环按 key 取到后传进来。跟 [`Self::mark_tool_image`] 的区别只在路径来源：
    /// 那条从入参 `path` 取（工具**读**了哪个文件、防读盘后门），这条是工具**造**的文件。
    /// 两者都落到同一个 `image` 指针，走 `tc.image` → `/api/runs/media` 通道，只记路径不落字节。
    pub fn mark_tool_artifact(&self, run_id: &str, call_id: &str, path: &str) {
        let path = path.trim();
        if !path.is_empty() {
            self.set_tool_image(run_id, call_id, path.to_owned());
        }
    }

    /// 把路径记进一步工具的 `image` 指针（已有就不覆盖）。两种来源共用这一处落点。
    fn set_tool_image(&self, run_id: &str, call_id: &str, path: String) {
        let mut hit = false;
        if let Ok(mut m) = self.tool_calls.lock() {
            if let Some(rec) = m
                .get_mut(run_id)
                .and_then(|v| v.iter_mut().find(|r| r.id == call_id))
                && rec.image.is_none()
            {
                let mime = crate::files::raw_mime(std::path::Path::new(&path)).to_owned();
                rec.image = Some(ToolImage { path, mime });
                hit = true;
            }
        }
        if hit {
            self.notify_tool_result(run_id);
        }
    }

    /// 一步工具带出来的图：`(路径, mime, 这条会话的工作目录)`。
    ///
    /// 给 `GET /api/runs/media` 用：相对路径由它拼上工作目录，绝对路径（会话调试目录里的
    /// 截图就是这种）直接用。
    pub fn tool_image(
        &self,
        name: &str,
        run_id: &str,
        call_id: &str,
    ) -> Option<(String, String, Option<String>)> {
        let run = self.detail_record(name, run_id, None)?;
        let workdir = run.workdir.clone();
        let rec = self
            .tool_calls
            .lock()
            .ok()
            .and_then(|m| {
                m.get(run_id)
                    .and_then(|v| v.iter().find(|r| r.id == call_id).cloned())
            })
            .or_else(|| run.tool_calls.iter().find(|r| r.id == call_id).cloned())?;
        let img = rec.image?;
        Some((img.path, img.mime, workdir))
    }

    /// 把已经不在任何连接的历史列表里的 run 的内存态（pid / 产物）清掉。
    /// 每次 start / finish 后跑一遍 —— 列表很短（每连接 ≤ `RUNS_KEPT_MEM` 条），
    /// 代价可以忽略；好处是不用给 `with()` 加返回值去追「刚被挤掉的是哪几条」。
    pub(super) fn  prune(&self) {
        let live: std::collections::HashSet<String> = match self.inner.lock() {
            Ok(list) => list
                .iter()
                .flat_map(|c| c.runs.iter().map(|r| r.id.clone()))
                .collect(),
            Err(_) => return,
        };
        if let Ok(mut m) = self.artifacts.lock() {
            m.retain(|id, _| live.contains(id));
        }
        if let Ok(mut m) = self.tool_calls.lock() {
            m.retain(|id, _| live.contains(id));
        }
        if let Ok(mut m) = self.traces.lock() {
            m.retain(|id, _| live.contains(id));
        }
        if let Ok(mut m) = self.phases.lock() {
            m.retain(|id, _| live.contains(id));
        }
        if let Ok(mut m) = self.live.lock() {
            m.retain(|id, _| live.contains(id));
        }
        // 归属索引同生共死：记录被挤出列表 ⇒ 索引也不留。仍在起跑窗口（`begin_run`
        // 已登记、`start_run` 还没写进 inner）的不能被误清，所以也看一眼真值表。
        let active: std::collections::HashSet<String> = self
            .liveness
            .lock()
            .map(|t| t.runs.keys().cloned().collect())
            .unwrap_or_default();
        if let Ok(mut m) = self.run_home.lock() {
            m.retain(|id, _| live.contains(id) || active.contains(id));
        }
        // 「标了无人值守 / 没人能批，但一直没起跑」的残留：run id 不会再复用，超过
        // `PENDING_TTL` 还挂着就只可能是中途放弃的路径漏了 Drop（不该有，但兜一层，
        // 否则那条 run id 永远「活着」，将来万一复用就误判）。
        if let Ok(mut t) = self.liveness.lock() {
            t.runs.retain(|id, e| {
                live.contains(id)
                    || e.started.elapsed() < PENDING_TTL
                    || e.kind != LiveKind::Starting
            });
        }
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cursor 经 ACP「正文 → 工具 → 正文」时，最后那段正文的 `Step::Append`
    /// 撞上工具行，`stream::apply` 会把它升格成新 text 行。SSE 帧必须跟着改成
    /// `append: false`，否则前端会把正文接到本地那条 tool 行后面，而且 tool 行
    /// 没有 html ⇒ 截图里的「正文贴工具调用 + 没有 markdown」（2026-11-25）。
    #[test]
    fn append_after_a_tool_line_is_emitted_as_a_push() {
        let st = Status::new(&[]);
        let run = "r-acp-after-tool";
        let mut rx = st.subscribe_live();

        st.push_live_line(run, LiveLine::new(crate::stream::KIND_TOOL, "MCP: tool"));
        st.push_live(run, Step::Append("**正文**".to_owned()));

        let tool_frame = rx.try_recv().expect("工具行那一帧");
        assert_eq!(tool_frame.k, crate::stream::KIND_TOOL);
        assert!(!tool_frame.append);

        let text_frame = rx.try_recv().expect("正文那一帧");
        assert!(
            !text_frame.append,
            "工具行之后的正文必须另起一行，不能发 append=true 让前端接到工具行上"
        );
        assert_eq!(text_frame.k, KIND_TEXT);
        assert!(
            text_frame.h.as_deref().is_some_and(|h| h.contains("<strong>")),
            "新起的正文行要带即时 markdown：{:?}",
            text_frame.h
        );

        let (lines, _) = st.rendered_lines(run).expect("这一轮有缓冲");
        assert_eq!(lines.len(), 2, "工具行 / 正文行各一行：{lines:?}");
        assert_eq!(lines[0].kind, crate::stream::KIND_TOOL);
        assert_eq!(lines[1].kind, KIND_TEXT);
        assert_eq!(lines[1].text, "**正文**");
    }

    /// 同类续字不能被上面的修正误伤：正文后面继续 append 还是 append 帧。
    #[test]
    fn append_after_a_text_line_still_appends() {
        let st = Status::new(&[]);
        let run = "r-acp-after-text";
        let mut rx = st.subscribe_live();

        st.push_live(run, Step::Push(LiveLine::new(KIND_TEXT, "甲")));
        st.push_live(run, Step::Append("乙".to_owned()));

        let _ = rx.try_recv().expect("正文首帧");
        let ev = rx.try_recv().expect("续字帧");
        assert!(ev.append, "同种类续字仍是 append");
        assert_eq!(ev.k, KIND_TEXT);

        let (lines, _) = st.rendered_lines(run).expect("这一轮有缓冲");
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "甲乙");
    }
}
