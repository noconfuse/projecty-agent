import type { Terminal } from '@xterm/xterm';

// xterm.js 的 macOS 输入法丢字符补丁（2026-11-02，右栏终端「快打丢字符」）。
//
// 症状：终端 tab 里打字快就丢字，丢掉的**永远不出现**（`npm run dev` 只剩 `np ru dv`），
// 慢打就正常。上游没修：xtermjs/xterm.js#5887（5.5 ~ 6.1 beta 全在），也没有
// `imeMode` 这类开关可退。
//
// 机制（读 `node_modules/@xterm/xterm/lib/xterm.js` 里的 `_keyDown` / `_inputEvent` /
// `CompositionHelper` 对上的）：
//  1. 任何 `keydown` 都把 `_keyDownSeen` 置真；
//  2. 输入法处理的键 `keyCode` 恒为 **229** ⇒ `CompositionHelper.keydown` 直接返回假
//     ⇒ `_keyDown` 提前返回，这一拍**不发字符**（没有 keypress 来补，229 不出 keypress）；
//  3. 紧随其后的 `input` 事件本来带着字符（`inputType:'insertText'`、`data:'m'`），
//     但 `_inputEvent` 的门是 `(!e.composed || !this._keyDownSeen)` —— 输入法插进来的文本
//     **一定是 composed**，而 1 已经把 `_keyDownSeen` 置真 ⇒ 这一次插入被吞掉；
//  4. 唯一兜底是 `CompositionHelper._handleAnyTextareaChanges()`：`setTimeout(0)` 里拿
//     textarea 的前后值做一次**字符串差分**（`newValue.replace(oldValue,'')`）。快打时它
//     自己就在竞态：好几个 0 定时器叠在一起、`oldValue` 是上一拍的、差分算出空串或算错
//     区段 ⇒ 那几个字符**从此没人再发** —— 和 3 里被吞的是同一批，所以是永久丢失。
//
// 修法就一句话：**让 `input` 事件当场把字符发出去，同时把那个事后差分的兜底关掉 ——
// 一次插入只留一个发送者。** 两个动作必须成对：只放开 3 不关 4，同一次插入会被发两遍。
//
// 为什么不会重复发（三条既有去重各自还在）：
//  · 普通键（无输入法）：`keypress` 先发、`_keyPressHandled` 置真 ⇒ `_inputEvent` 自己返回假；
//  · 特殊键（方向键 / Enter / Ctrl-C）：走 `evaluateKeyboardEvent`，textarea 里没有文本插入，
//    根本不会有 `insertText` 的 `input` 事件；
//  · 中文输入的「整段提交」：由 `compositionend` → `_finalizeComposition` 发，发之前
//    `_isSendingComposition` 同步置真 ⇒ 下面 3 的包装把这一次 `input` 挡掉（提交段只发一遍，
//    预编辑串本身是 `insertCompositionText`，本来就进不了 `_inputEvent`）。
//
// ⚠️ 碰的是 xterm 的私有字段。字段名对不上（换版本）时 `patchTerminalIme` 会**在控制台留
//    一句并放弃**，绝不静默：补丁没打上 = 用户继续丢字，那必须看得见。
// ⚠️ `_handleAnyTextareaChanges` 打在 **CompositionHelper 的原型**上，不是实例：
//    `term.reset()`（重开终端、后端推 `reset`）会重建 helper 实例，打实例上补丁就没了。

type CompositionHelper = {
  isComposing?: boolean;
  _isSendingComposition?: boolean;
  _handleAnyTextareaChanges?: () => void;
};

type XtermCore = {
  _keyDownSeen?: boolean;
  _compositionHelper?: CompositionHelper;
  _inputEvent?: (e: InputEvent) => boolean;
};

const SENT_VIA_INPUT = Symbol.for('projecty.term-ime.input-event-patched');

export function patchTerminalIme(term: Terminal): void {
  const core = (term as unknown as { _core?: XtermCore })._core;
  const helper = core?._compositionHelper;
  if (!core || !helper) {
    console.warn('[term] xterm 内部结构和这份补丁假设的不一致，输入法丢字符没修上（终端快打仍会丢字）');
    return;
  }

  // 关掉事后差分兜底（4）。它读到的 textarea 值全是「上一拍」的，快打时算错就直接永久丢字符。
  const proto = Object.getPrototypeOf(helper) as CompositionHelper | null;
  if (proto) proto._handleAnyTextareaChanges = () => {};

  if (!(core as unknown as Record<symbol, unknown>)[SENT_VIA_INPUT]) {
    // 让 `_inputEvent` 的门恒开（3）：`_keyDownSeen` 读写都吞掉，读出来永远是假。
    Object.defineProperty(core, '_keyDownSeen', {
      configurable: true,
      get: () => false,
      set: () => {}
    });
    const emitInput = core._inputEvent?.bind(core);
    if (emitInput) {
      core._inputEvent = (e: InputEvent) => {
        // 整段提交由 xterm 的 compositionend 流程发（异步补一次），这一拍的 `input` 不能再发。
        const h = core._compositionHelper;
        if (h && (h.isComposing || h._isSendingComposition)) return false;
        return emitInput(e);
      };
      (core as unknown as Record<symbol, unknown>)[SENT_VIA_INPUT] = true;
    }
  }
}
