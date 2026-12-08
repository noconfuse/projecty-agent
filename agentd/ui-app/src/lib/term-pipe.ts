/// 一条终端输入管道 —— 只在「真通了」才写字进 socket（2026-11-02 用户拍板补的）。
///
/// 原来两处终端都是 `if (ws.readyState === OPEN) ws.send(...)`，**其余情况静默扔掉**：
/// 点开 tab 那一下（HTTP 开 PTY + WS 握手，几百毫秒）打的字一个字都进不去，界面却看着
/// 一切正常 —— 和「输入法快打丢字」同一个观感，得一起堵上。
///
/// 三个时机，一条规则：
///   · 还没连上（正在开 PTY / WS 还在握手）⇒ 攒进待发队列，握手成功那一刻原样补发；
///   · 连着 ⇒ 立刻发；
///   · 已经断了 ⇒ **不攒**：界面上已经写着「连接断了」，这时候再假装收下字，等重连时
///     把半小时前敲的那串灌进一条正在跑别的事的 shell，比丢掉更危险（回车尤其致命）。
///
/// 换一条管道（重开 / 重连 / 切目录）就 `beginConnect` —— 攒的那串属于上一条管道，清掉。
export class TermPipe {
  private sock: WebSocket | null = null;
  private outbox = '';
  // 正在握手、值得攒字的那段窗口期
  private awaiting = false;

  /** 开始连一条新管道：`sock` 还没 new 出来时可以传 null（开 PTY 那一趟 HTTP 在飞）。 */
  beginConnect(sock: WebSocket | null = null): void {
    this.sock = sock;
    this.outbox = '';
    this.awaiting = true;
  }

  /** 用户打的字 / 拖进终端的那串路径：唯一入口，别再各自判 `readyState`。 */
  feed(s: string): void {
    const w = this.sock;
    if (w && w.readyState === WebSocket.OPEN) {
      w.send(new TextEncoder().encode(s));
      return;
    }
    if (this.awaiting) this.outbox += s;
  }

  /** 握手成功 ⇒ 补发攒下的输入（一帧发完，顺序不变）。 */
  markOpen(sock: WebSocket): void {
    if (this.sock !== sock) return; // 旧连接迟到的 open
    this.awaiting = false;
    const pending = this.outbox;
    this.outbox = '';
    if (pending) sock.send(new TextEncoder().encode(pending));
  }

  /** 这条管道没了（close / error / 开 PTY 失败）⇒ 不再攒字。 */
  markDown(): void {
    this.awaiting = false;
    this.outbox = '';
  }
}
