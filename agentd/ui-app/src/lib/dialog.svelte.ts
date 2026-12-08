// 轻量「输入名字 / 确认删除」小弹窗 —— 给文件树右键菜单用。
//
// ⚠️ 必须是 `.svelte.ts` 才能用 runes。
// ⚠️ 不要 `window.prompt` / `window.confirm`：agentd 的 WKWebView（wry 0.57）**没实现**这两个，
//    点了什么都不弹（旧 page.html 就踩过 ⇒ 那边也是自己画的 `fs_prompt` / `fs_confirm`）。

export interface AskInputOpts {
  /// 弹窗标题（如「新建文件」）。
  title: string;
  /// 输入框初始值（重命名时带当前名字）。
  initial?: string;
  /// 提交时校验（返回错误文案；null/undefined = 通过）。
  validate?: (v: string) => string | null | undefined;
}

export interface AskConfirmOpts {
  /// 确认按钮的文字（「删除」）。
  ok?: string;
  /// true = 红色确认按钮（不可逆操作）。
  danger?: boolean;
}

/// 「将要写哪些文件」里的一行。
export interface ConsentItem {
  /// 左侧小标签（「配置」「授权」）。
  label: string;
  /// 右侧主体（文件路径 / 要并进去的那一条），等宽显示。
  value: string;
  /// 值下面的补充说明（「新建」「已存在，会先备份」）。
  note?: string;
  /// true = 这条标黄（有冲突 / 会失败）。
  warn?: boolean;
}

/// 写入前的告知 + 同意。**比 `askConfirm` 多两件事**：能逐条列路径（长路径不折成一团），
/// 能折叠展开「要写进去的片段」。
///
/// 为什么要单独一类（2026-10-25 用户）：「不管是写入 mcp-adapter 还是写入白名单，
/// 需要弹窗让用户同意或拒绝」—— 改的是用户本机的配置文件，不能点一下就静默写。
export interface AskConsentOpts {
  title: string;
  /// 一句话说清总共动几处。
  lead: string;
  items: ConsentItem[];
  /// 将写入的片段（折叠在「看要写进去的内容」里）。
  snippet?: string;
  /// 确认按钮的文字。
  ok?: string;
}

export const dialog = $state<{
  /// 起名弹窗。`res` 是 Promise 的 resolve（确定 ⇒ 值，取消/空 ⇒ null）。
  input: { opts: AskInputOpts; value: string; err: string | null; res: (v: string | null) => void } | null;
  /// 确认弹窗。
  confirm: { title: string; body: string; opts: AskConfirmOpts; res: (ok: boolean) => void } | null;
  /// 写入前的告知弹窗。
  consent: { opts: AskConsentOpts; res: (ok: boolean) => void } | null;
  /// 危险操作的风险确认弹窗（勾选「我已了解」才放行）。`ack` = 勾选状态，留在宿主里。
  risk: { opts: AskRiskOpts; res: (ok: boolean) => void } | null;
}>({ input: null, confirm: null, consent: null, risk: null });

/// 要一行输入（新建文件/文件夹/重命名共用）。**返回 null = 用户取消或留空**。
export function askInput(opts: AskInputOpts): Promise<string | null> {
  // 上一个还没关 ⇒ 先当「取消」收掉（两个起名框叠着没意义）。
  if (dialog.input) dialog.input.res(null);
  return new Promise((res) => {
    dialog.input = { opts, value: opts.initial ?? '', err: null, res };
  });
}

/** 二次确认（删除这类不可逆操作）。返回 true = 用户点了确认。
 *
 * 文案口径（这一类共用一份）：**标题说动作**（「删除定时任务」），正文只回显
 * 「作用对象」+ 一句不明显的连带后果。不再写「会被删掉」「这个操作不能撤销」——
 * 动作在标题上、危险在红色确认键上，正文重复一遍就是啰嗦（2026-11-08 用户）。 */
export function askConfirm(title: string, body: string, opts: AskConfirmOpts = {}): Promise<boolean> {
  if (dialog.confirm) dialog.confirm.res(false);
  return new Promise((res) => {
    dialog.confirm = { title, body, opts, res };
  });
}

/// 危险操作的风险确认（**必须勾选「我已了解」才放行**）。返回 true = 用户勾了且点了确认。
export function askRisk(opts: AskRiskOpts): Promise<boolean> {
  if (dialog.risk) dialog.risk.res(false);
  return new Promise((res) => {
    dialog.risk = { opts, res };
  });
}

/// 写入前的告知 + 同意。**返回 true 才允许写**（false = 用户拒绝，一个字节都别写）。
export function askConsent(opts: AskConsentOpts): Promise<boolean> {
  if (dialog.consent) dialog.consent.res(false);
  return new Promise((res) => {
    dialog.consent = { opts, res };
  });
}

/// 「放开这个权限意味着什么」里的一条能力。
export interface RiskItem {
  /// 能力名（「敏感文件」）。
  label: string;
  /// 一行说明（「`.env`、私钥、`.pem` 这类文件直接读，不再询问」）。
  note: string;
  /// 左侧图标 —— **产品的线条图标名**（`Icon.svelte` 的 `Name`）。
  /// ⚠️ 2026-10-28 用户：「样式似乎和主题不匹配」—— 原来这里是 emoji（📁 ⌘ 🌐），
  /// 彩色、跟随系统字体、在暗色主题里自带白边，跟全产品单色线条图标体系冲突。
  /// `trash` = 「删文件 / 丢改动」那一条（默认权限下会拦的两类破坏性动作）。
  icon: 'shield' | 'folder' | 'terminal' | 'globe' | 'file' | 'link' | 'trash';
}

/// 危险操作的风险确认弹窗（2026-10-27 用户：「开启完全访问权限时，需要有弹窗让用户确认，
/// 让他知道他放开意味着什么」）。**比 `askConfirm` 多一道勾选门控**：不勾
/// 「我已了解风险」确认键是灰的、点不动 —— 防止看都不看顺手点掉。
export interface AskRiskOpts {
  title: string;
  /// 标题下那段说明（「开启完全访问后，所有任务将减少确认步骤并直接操作您的电脑…」）。
  lead: string;
  /// 这次放开的三条能力。
  items: RiskItem[];
  /// 勾选框那句话（「我已了解风险，并对自己的数据安全负责」）。
  ackLabel: string;
  /// 确认按钮的文字（「允许完全访问」）。
  ok?: string;
}

/** 「确定」。`askInput` 会先过 validate（不过 ⇒ 留弹窗里把错误标出来，不收）。 */
export function dialogOk() {
  if (dialog.input) {
    const d = dialog.input;
    const v = d.value.trim();
    if (!v) {
      d.res(null);
      dialog.input = null;
      return;
    }
    const err = d.opts.validate?.(v) ?? null;
    if (err) {
      d.err = err;
      return;
    }
    d.res(v);
    dialog.input = null;
    return;
  }
  if (dialog.consent) {
    dialog.consent.res(true);
    dialog.consent = null;
    return;
  }
  if (dialog.risk) {
    dialog.risk.res(true);
    dialog.risk = null;
    return;
  }
  if (dialog.confirm) {
    dialog.confirm.res(true);
    dialog.confirm = null;
  }
}

/** 「取消」/ 点遮罩 / Esc。`askInput` 收 null、`askConfirm` 收 false。 */
export function dialogCancel() {
  if (dialog.input) {
    dialog.input.res(null);
    dialog.input = null;
  }
  if (dialog.consent) {
    dialog.consent.res(false);
    dialog.consent = null;
  }
  if (dialog.risk) {
    dialog.risk.res(false);
    dialog.risk = null;
  }
  if (dialog.confirm) {
    dialog.confirm.res(false);
    dialog.confirm = null;
  }
}
