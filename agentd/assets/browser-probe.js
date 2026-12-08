// 右栏内置浏览器（iframe）的元素拾取探针。
//
// 为什么要走原生注入：右栏 iframe 是**跨域**的，SPA 的 JS 读不到它的 DOM；
// 而 agentd 自己建了这个 WKWebView（wry），可以用 user script 往**所有 frame**
// （`for_main_frame_only = false`）注入 —— 这是唯一能进去的通道。
//
// 协议（message 全是普通对象，字段 `__projecty_pick__` 标记来源）：
//   SPA → iframe: { __projecty_pick__: 'start', token } / { __projecty_pick__: 'stop' }
//                 { __projecty_pick__: 'cmd', token, id, action, selector, value } ← 助手读/动页面
//   iframe → SPA: { __projecty_pick__: 'ready', token }
//                 { __projecty_pick__: 'pick', token, element }
//                 { __projecty_pick__: 'cancel', token }
//                 { __projecty_pick__: 'cmd-result', token, id, ok, result }
// SPA 侧校验 `event.source === iframe.contentWindow` 且 token 对得上 —— 页面自己的 JS
// 拿不到 token（除了偷听 start，但也只能伪造一份元素描述，代价就是一段提示词）。
(function () {
  'use strict';

  // 主 frame 是 SPA 自己，不用装；只服务子 frame。
  if (window.top === window) return;
  if (window.__projectyProbeInstalled) return;
  window.__projectyProbeInstalled = true;

  var MSG = '__projecty_pick__';
  var STYLE_TAG_ID = '__projecty_pick_cursor';

  var state = null; // { token, last }
  var ui = null;
  var pin = null; // 点选后钉住的高亮框 { el, timer, onFollow }
  var epoch = 0; // 浮层每次重画都 +1，用来作废延迟回调

  var OVERLAY_CSS = [
    '.box{position:fixed;box-sizing:border-box;border:2px solid #e9a13b;border-radius:2px;',
    'background:rgba(233,161,59,.12);pointer-events:none;transition:background .08s}',
    '.box.pass{background:rgba(233,161,59,.03);border-style:dashed}',
    '.tip{position:fixed;max-width:70vw;padding:3px 6px;border-radius:4px;',
    'background:#1e1a14;color:#f3ead9;font:11px/1.35 ui-monospace,SFMono-Regular,Menlo,monospace;',
    'white-space:nowrap;overflow:hidden;text-overflow:ellipsis;pointer-events:none}',
    '.hint{position:fixed;left:50%;top:10px;transform:translateX(-50%);padding:5px 10px;',
    'border-radius:999px;background:rgba(30,26,20,.94);color:#f3ead9;',
    'font:11px/1 -apple-system,BlinkMacSystemFont,sans-serif;letter-spacing:.02em;pointer-events:none}',
    '.box.pinned{border-color:#3fbf7f !important;background:rgba(63,191,127,.14) !important;',
    'transition:opacity .35s}',
    '.box.pinned.leaving{opacity:0}'
  ].join('');

  // ── 工具 ──

  function clip(s, n) {
    s = String(s == null ? '' : s).replace(/\s+/g, ' ').trim();
    return s.length > n ? s.slice(0, n - 1) + '…' : s;
  }

  function classesOf(el) {
    var raw = (el.getAttribute && el.getAttribute('class')) || '';
    return raw
      .split(/\s+/)
      .filter(function (c) {
        return c && !/^(svelte-|css-|sc-)/.test(c);
      })
      .slice(0, 4);
  }

  // 人类可读的短标签：button#save.primary
  function labelOf(el) {
    var s = el.tagName ? el.tagName.toLowerCase() : '?';
    if (el.id) return s + '#' + el.id;
    var cls = classesOf(el).slice(0, 2);
    return cls.length ? s + '.' + cls.join('.') : s;
  }

  // CSS 路径：优先用 id 收口；同一父级下有同名标签才加 nth-of-type；
  // class 只取最多两个（Svelte 的 scoped class 已经滤掉了）。
  function cssPath(el) {
    var parts = [];
    var n = el;
    while (n && n.nodeType === 1 && n !== document.documentElement) {
      if (n.id) {
        parts.unshift(n.tagName.toLowerCase() + '#' + cssEscape(n.id));
        return parts.join(' > ');
      }
      var piece = n.tagName.toLowerCase();
      var parent = n.parentElement;
      if (parent) {
        var same = [];
        for (var i = 0; i < parent.children.length; i++) {
          if (parent.children[i].tagName === n.tagName) same.push(parent.children[i]);
        }
        if (same.length > 1) piece += ':nth-of-type(' + (same.indexOf(n) + 1) + ')';
      }
      var cls = classesOf(n).slice(0, 2);
      if (cls.length) piece += '.' + cls.map(cssEscape).join('.');
      parts.unshift(piece);
      n = parent;
      if (parts.length >= 8) {
        parts.unshift('…');
        break;
      }
    }
    return parts.join(' > ');
  }

  function cssEscape(s) {
    if (window.CSS && CSS.escape) return CSS.escape(s);
    return String(s).replace(/[^a-zA-Z0-9_-]/g, function (c) {
      return '\\' + c;
    });
  }

  // 唯一且短的写法：标签 + 第一个稳定 class（页面里只此一家才用）。
  function shortSelector(el) {
    var tag = el.tagName.toLowerCase();
    if (el.id) return tag + '#' + cssEscape(el.id);
    var cls = classesOf(el);
    for (var i = 0; i < cls.length; i++) {
      var sel = tag + '.' + cssEscape(cls[i]);
      try {
        if (document.querySelectorAll(sel).length === 1) return sel;
      } catch (e) {
        /* 转义失败的 class 跳过 */
      }
    }
    return '';
  }

  var STYLE_KEYS = [
    'display',
    'position',
    'width',
    'height',
    'min-width',
    'max-width',
    'padding',
    'margin',
    'gap',
    'flex-direction',
    'justify-content',
    'align-items',
    'grid-template-columns',
    'border',
    'border-radius',
    'background-color',
    'background-image',
    'color',
    'font-family',
    'font-size',
    'font-weight',
    'line-height',
    'letter-spacing',
    'text-align',
    'opacity',
    'overflow',
    'box-shadow',
    'transform',
    'z-index'
  ];
  // 这些值等于「没写」，带进提示词只是噪音。0px 例外：padding/margin 的 0 也可能有意义，
  // 但 0px 到处刷屏 —— 保留尺寸类属性本身，值 0 就省略。
  var SKIP_VALUES = {
    none: 1,
    normal: 1,
    auto: 1,
    static: 1,
    visible: 1,
    '0px': 1,
    '1': 1,
    row: 1,
    'rgba(0, 0, 0, 0)': 1,
    '': 1
  };

  function stylesOf(el) {
    var cs = window.getComputedStyle(el);
    var out = {};
    for (var i = 0; i < STYLE_KEYS.length; i++) {
      var k = STYLE_KEYS[i];
      var v = cs.getPropertyValue(k);
      if (!v || SKIP_VALUES[v] || /^0px none\b/.test(v)) continue;
      // 58.5312px 这种小数对模型没意义，保留一位
      v = v.replace(/(\d+\.\d{2,})px/g, function (_, n) {
        return Math.round(parseFloat(n) * 10) / 10 + 'px';
      });
      out[k] = clip(v, 90);
    }
    return out;
  }

  function attrsOf(el) {
    var out = {};
    var n = 0;
    for (var i = 0; i < el.attributes.length && n < 12; i++) {
      var a = el.attributes[i];
      if (!/^(id|class|role|name|type|href|src|alt|title|placeholder|value|aria-label|data-.+)$/.test(a.name)) continue;
      if (/^data-projecty-/.test(a.name)) continue;
      out[a.name] = clip(a.value, 120);
      n++;
    }
    return out;
  }

  // 源码线索：将来装 dev 侧插件（vite-plugin 之类）注入 data-pj-src 就能直接指到文件。
  function srcHint(el) {
    var n = el;
    for (var i = 0; n && i < 8; i++) {
      if (n.getAttribute) {
        var v =
          n.getAttribute('data-pj-src') ||
          n.getAttribute('data-inspector') ||
          n.getAttribute('data-loc') ||
          n.getAttribute('data-source');
        if (v) return clip(v, 120);
      }
      n = n.parentElement;
    }
    return '';
  }

  function ancestorsOf(el) {
    var out = [];
    var n = el.parentElement;
    while (n && n !== document.documentElement && out.length < 6) {
      out.unshift(labelOf(n));
      n = n.parentElement;
    }
    return out;
  }

  function describe(el) {
    var r = el.getBoundingClientRect();
    return {
      url: location.href,
      title: document.title,
      selector: cssPath(el),
      short_selector: shortSelector(el),
      tag: el.tagName ? el.tagName.toLowerCase() : '',
      id: el.id || '',
      classes: classesOf(el),
      text: clip(el.innerText || el.textContent || '', 160),
      attrs: attrsOf(el),
      rect: {
        x: Math.round(r.left),
        y: Math.round(r.top),
        w: Math.round(r.width),
        h: Math.round(r.height),
        vw: window.innerWidth,
        vh: window.innerHeight,
        dpr: window.devicePixelRatio || 1,
        scroll_x: Math.round(window.scrollX || 0),
        scroll_y: Math.round(window.scrollY || 0)
      },
      ancestors: ancestorsOf(el),
      styles: stylesOf(el),
      src_hint: srcHint(el),
      html: clip(el.outerHTML || '', 360)
    };
  }

  // ── 控制台报错采集 ──
  //
  // 探针是 document start 注入的 ⇒ 抢在页面脚本之前包住 console.error，
  // 之后再发生的报错都能收到（包括资源加载失败 / 未处理的 Promise）。
  // 只收 error 级：warn 太吵，混进提示词反而稀释重点。
  var logs = [];
  var MAX_LOGS = 40;
  var lastLog = null;
  // 每条报错一个递增号：动作前后各取一份，就能精确回答「这一下点出了哪几条新报错」——
  // 环缓存放不下时会挤掉最旧的，按数组下标比会算错，按 seq 比不会。
  var logSeq = 0;

  function formatArg(a) {
    if (a == null) return String(a);
    if (typeof a === 'string') return a;
    if (a && a.stack) return String(a.stack);
    if (typeof a === 'object') {
      try {
        return JSON.stringify(a);
      } catch (e) {
        return String(a);
      }
    }
    return String(a);
  }

  function postCount() {
    try {
      parent.postMessage({ __projecty_pick__: 'console-count', count: logs.length }, '*');
    } catch (e) {
      /* 父窗口不在（被单独打开）就算了 */
    }
  }

  function record(text, meta) {
    var t = clip(text, 500);
    if (!t) return;
    // 连续同一条（React/框架经常一帧刷十几遍）合并成计数
    if (lastLog && lastLog.text === t) {
      lastLog.count += 1;
      return;
    }
    var entry = { seq: ++logSeq, level: 'error', text: t, count: 1 };
    if (meta && meta.src) entry.src = clip(meta.src, 200);
    if (meta && meta.stack) entry.stack = clip(meta.stack, 700);
    logs.push(entry);
    if (logs.length > MAX_LOGS) logs.shift();
    lastLog = entry;
    postCount();
  }

  function installConsole() {
    var orig = console.error;
    console.error = function () {
      try {
        var parts = [];
        for (var i = 0; i < arguments.length; i++) parts.push(formatArg(arguments[i]));
        record(parts.join(' '));
      } catch (e) {
        /* 采集失败绝不能影响页面自己 */
      }
      return orig.apply(console, arguments);
    };
    window.addEventListener('error', function (e) {
      // 资源加载失败也走这个事件（e.message 为空），那种没有诊断价值
      if (!e || !e.message) return;
      try {
        // 内联脚本 / eval 没有 filename —— 别拼出一个以冒号开头的「位置: :1:114」
        var src = e.filename
          ? e.filename + (e.lineno ? ':' + e.lineno + ':' + (e.colno || 0) : '')
          : '';
        record(e.message, { src: src, stack: e.error && e.error.stack });
      } catch (err) {}
    });
    window.addEventListener('unhandledrejection', function (e) {
      try {
        record('未处理的 Promise 拒绝: ' + formatArg(e.reason));
      } catch (err) {}
    });
    postCount(); // 页面一加载先报个 0（界面据此把按钮置灰）
  }

  installConsole();

  // ── 全屏浮层（WebDocOverlay）的 Esc 透传 ──
  //
  // 问题：iframe 拿到焦点后键盘事件不再冒泡到外层 window，外层收不到 Esc ⇒ 浮层关不掉。
  // 这里在拾取态**之外**把 Escape 转发给父窗口（父窗口的浮层收到就关）。
  //   · 桌面窗口里探针是原生注入所有 frame 的 ⇒ 浮层里的 Esc 能传出来（① 的方案 A）；
  //   · dev / 浏览器环境下探针不存在 ⇒ 这条不生效，浮层退化成「关闭按钮一定好用」（① 的方案 B）。
  // 拾取态里 Escape 由 `onKey` 处理成「取消选取」，用 `!state` 隔开，不会抢。
  function onEscForward(e) {
    if (e.key === 'Escape' && !state) {
      try {
        parent.postMessage({ __projecty_esc__: 1 }, '*');
      } catch (err) {
        /* 父窗口不在就算了 */
      }
    }
  }
  document.addEventListener('keydown', onEscForward, true);

  // ── 浮层（shadow root，避免被页面 CSS 污染）──

  function ensureUi() {
    if (ui) return ui;
    var host = document.createElement('div');
    host.setAttribute('data-projecty-probe', '');
    host.style.cssText =
      'all: initial; position: fixed; inset: 0; width: 100%; height: 100%; z-index: 2147483647; pointer-events: none;';
    var root = host.attachShadow({ mode: 'closed' });
    root.innerHTML =
      '<style>' +
      OVERLAY_CSS +
      '</style><div class="box" hidden></div><div class="tip" hidden></div>' +
      '<div class="hint">点击选择元素 · Esc 取消</div>';
    (document.body || document.documentElement).appendChild(host);
    ui = {
      box: root.querySelector('.box'),
      tip: root.querySelector('.tip'),
      hint: root.querySelector('.hint')
    };
    return ui;
  }

  function placeBox(r) {
    epoch++;
    var box = ui.box;
    box.hidden = false;
    box.style.left = r.left + 'px';
    box.style.top = r.top + 'px';
    box.style.width = Math.max(r.width, 1) + 'px';
    box.style.height = Math.max(r.height, 1) + 'px';
    return box;
  }

  function placeTip(r, text) {
    var tip = ui.tip;
    tip.hidden = false;
    tip.textContent = text;
    var above = r.top > 26;
    tip.style.top = (above ? r.top - 22 : Math.min(r.bottom + 4, window.innerHeight - 22)) + 'px';
    var maxLeft = Math.max(4, window.innerWidth - tip.offsetWidth - 6);
    tip.style.left = Math.max(4, Math.min(r.left, maxLeft)) + 'px';
  }

  function draw(el) {
    if (!state || !ui) return;
    var r = el.getBoundingClientRect();
    placeBox(r).classList.toggle('pass', r.width < 2 || r.height < 2);
    placeTip(r, labelOf(el) + '  ' + Math.round(r.width) + '×' + Math.round(r.height));
  }

  function drawPinned(el) {
    if (!ui) return;
    var r = el.getBoundingClientRect();
    var box = placeBox(r);
    box.classList.remove('pass', 'leaving');
    box.classList.add('pinned');
    placeTip(r, '✓ ' + labelOf(el) + '  ' + Math.round(r.width) + '×' + Math.round(r.height));
  }

  function redraw() {
    if (state && state.last) draw(state.last);
  }

  // ── 事件 ──

  function stopPage(e) {
    if (!state) return;
    e.preventDefault();
    e.stopPropagation();
    if (e.stopImmediatePropagation) e.stopImmediatePropagation();
  }

  function onOver(e) {
    if (!state) return;
    var el = e.target;
    if (!el || el.nodeType !== 1) return;
    state.last = el;
    draw(el);
  }

  function onClick(e) {
    if (!state) return;
    stopPage(e);
    var el = e.target && e.target.nodeType === 1 ? e.target : document.body;
    var payload = describe(el);
    var token = state.token;
    // 先收监听（否则钉住期间再点一下又会选一次），浮层转成「已选中」的绿框留着。
    stop();
    pinSelection(el);
    parent.postMessage({ __projecty_pick__: 'pick', token: token, element: payload }, '*');
  }

  // 选中之后框别消失 —— 用户要靠它确认「发给助手的就是这一块」。
  // 页面滚动时跟着元素走；4.5 秒后淡出，免得一直挡视线。
  function pinSelection(el) {
    unpin();
    ensureUi();
    var myPin = { el: el, timer: 0, raf: 0 };
    pin = myPin;
    drawPinned(el);
    myPin.onFollow = function () {
      if (pin !== myPin || myPin.raf) return;
      myPin.raf = requestAnimationFrame(function () {
        myPin.raf = 0;
        if (pin === myPin) drawPinned(el);
      });
    };
    window.addEventListener('scroll', myPin.onFollow, true);
    window.addEventListener('resize', myPin.onFollow, true);
    myPin.timer = setTimeout(function () {
      if (pin === myPin) unpin();
    }, 4500);
  }

  function unpin() {
    if (!pin) return;
    var myPin = pin;
    pin = null;
    clearTimeout(myPin.timer);
    if (myPin.raf) cancelAnimationFrame(myPin.raf);
    window.removeEventListener('scroll', myPin.onFollow, true);
    window.removeEventListener('resize', myPin.onFollow, true);
    if (!ui) return;
    var myEpoch = epoch;
    ui.tip.hidden = true;
    ui.box.classList.add('leaving');
    setTimeout(function () {
      // 期间又选中/又开了一轮拾取（浮层重画过）就别动新的
      if (!ui || pin || epoch !== myEpoch) return;
      ui.box.hidden = true;
      ui.box.classList.remove('pinned', 'leaving');
      if (!state) removeUi();
    }, 360);
  }

  function onKey(e) {
    if (!state) return;
    if (e.key === 'Escape') {
      e.preventDefault();
      var token = state.token;
      stop();
      parent.postMessage({ __projecty_pick__: 'cancel', token: token }, '*');
    }
  }

  function onScroll() {
    redraw();
  }

  // 拾取期间禁用页面自己的悬停/点击反馈与文字选择（Safari 检查器同款做法）。
  function setPageBusy(on) {
    var head = document.head || document.documentElement;
    var tag = document.getElementById(STYLE_TAG_ID);
    if (on) {
      if (!tag) {
        tag = document.createElement('style');
        tag.id = STYLE_TAG_ID;
        tag.textContent =
          'html.__projecty_picking,html.__projecty_picking *{cursor:crosshair !important;' +
          'user-select:none !important;-webkit-user-select:none !important}';
        head.appendChild(tag);
      }
      document.documentElement.classList.add('__projecty_picking');
    } else {
      document.documentElement.classList.remove('__projecty_picking');
      if (tag) tag.remove();
    }
  }

  function start(token) {
    stop();
    unpin();
    ensureUi();
    state = { token: token, last: null };
    epoch++;
    ui.box.classList.remove('pinned', 'leaving', 'pass');
    ui.hint.hidden = false;
    ui.box.hidden = true;
    ui.tip.hidden = true;
    document.addEventListener('mousemove', onOver, true);
    document.addEventListener('mousedown', stopPage, true);
    document.addEventListener('mouseup', stopPage, true);
    document.addEventListener('click', onClick, true);
    document.addEventListener('keydown', onKey, true);
    window.addEventListener('scroll', onScroll, true);
    window.addEventListener('resize', onScroll, true);
    setPageBusy(true);
    parent.postMessage({ __projecty_pick__: 'ready', token: token }, '*');
  }

  function stop() {
    if (!state) return;
    state = null;
    document.removeEventListener('mousemove', onOver, true);
    document.removeEventListener('mousedown', stopPage, true);
    document.removeEventListener('mouseup', stopPage, true);
    document.removeEventListener('click', onClick, true);
    document.removeEventListener('keydown', onKey, true);
    window.removeEventListener('scroll', onScroll, true);
    window.removeEventListener('resize', onScroll, true);
    setPageBusy(false);
    if (ui) {
      ui.box.hidden = true;
      ui.tip.hidden = true;
      ui.hint.hidden = true;
    }
  }

  function removeUi() {
    var host = document.querySelector('[data-projecty-probe]');
    if (host) host.remove();
    ui = null;
  }

  // ── agent 指令：读（inspect / list / console）+ 动（click / fill / press / scroll）──
  //
  // 为什么是这条路而不是 CDP：桌面端这个内嵌浏览器（wry / WKWebView）没有对外暴露调试通道，
  // 原生注入的探针是**唯一**能进到跨域 iframe 里的东西。所以助手「看页面」是一问一答：
  //   SPA → iframe: { __projecty_pick__: 'cmd', token, id, action, selector }
  //   iframe → SPA: { __projecty_pick__: 'cmd-result', token, id, ok, result }
  // `result` 在这里就拼成**给模型读的文本**（成功是 JSON，失败是一句说清为什么的话）——
  // 界面只是搬运工，不解析结构，免得同一份页面事实两处各有一套形状。
  var MAX_LIST = 12;

  function pageTag() {
    return '《' + clip(document.title, 60) + '》 ' + location.href;
  }

  function replyCmd(token, id, ok, result) {
    try {
      parent.postMessage(
        { __projecty_pick__: 'cmd-result', token: token, id: id, ok: ok, result: result },
        '*'
      );
    } catch (e) {
      /* 父窗口不在（页面被单独打开）就算了 */
    }
  }

  // list 用的轻档案：一屏放不下 12 个完整 describe，够认身份就行。
  function summarize(el) {
    var r = el.getBoundingClientRect();
    return {
      el: labelOf(el),
      selector: cssPath(el),
      short_selector: shortSelector(el),
      x: Math.round(r.left),
      y: Math.round(r.top),
      w: Math.round(r.width),
      h: Math.round(r.height),
      text: clip(el.innerText || el.textContent || '', 80)
    };
  }

  // ── 动作：click / fill / press / scroll ──
  //
  // ⚠️ 发出去的是**合成事件**（`isTrusted=false`）：页面自己绑的 click / input / keydown 都吃这一套，
  //    但浏览器只认真实手势的那几样不吃 —— 文件选择框、`window.open`、剪贴板、支付与授权弹窗、原生拖拽。
  //    所以「点下去没反应」有两种完全不同的原因（页面本来就不响应 / 这类交互本来就无法合成），
  //    不能让模型猜：这一份回话把**现场**写全（元素还在不在、盒子、值、地址变没变、
  //    多出哪几条报错、body 子节点数），没变化就是真没变化。
  // ⚠️ 动作后等 `ACT_SETTLE` 再读：点一下通常触发取数 / 重渲染，当场读到的还是旧现场。
  var ACT_SETTLE = 300;
  var ACT_KEYS = { click: 1, fill: 1, press: 1, scroll: 1 };

  /// 选择器没命中时的一句话 —— 读和用（动作）共用一份措辞，别两处各写一套。
  function notFoundMsg(selector) {
    return (
      '`' +
      selector +
      '` 在 ' +
      pageTag() +
      ' 上没命中（readyState=' +
      document.readyState +
      '，body 下有 ' +
      (document.body ? document.body.children.length : 0) +
      ' 个子元素）。先 `list` 个宽一点的选择器看看结构，别照着猜的选择器反复试。'
    );
  }

  function boxOf(el) {
    var r = el.getBoundingClientRect();
    return {
      x: Math.round(r.left),
      y: Math.round(r.top),
      w: Math.round(r.width),
      h: Math.round(r.height)
    };
  }

  /// 这东西能不能往里写字。`input-locked:<type>` = 能选到但不能填文本（file / checkbox / radio）。
  function editableOf(el) {
    var tag = el.tagName ? el.tagName.toLowerCase() : '';
    if (tag === 'textarea') return 'textarea';
    if (tag === 'input') {
      var t = (el.getAttribute('type') || 'text').toLowerCase();
      var ok = [
        'text',
        'search',
        'url',
        'tel',
        'email',
        'password',
        'number',
        'date',
        'datetime-local',
        'time',
        'range'
      ];
      return ok.indexOf(t) >= 0 ? 'input' : 'input-locked:' + t;
    }
    if (el.isContentEditable) return 'contenteditable';
    return '';
  }

  /// 受控输入认的是「原生 value setter + input 事件」，直接赋 `el.value` 框架不当回事
  /// （React / Svelte / Vue 都一样）。
  function writeValue(el, text) {
    var kind = editableOf(el);
    if (kind === 'input' || kind === 'textarea') {
      var proto = kind === 'input' ? window.HTMLInputElement : window.HTMLTextAreaElement;
      var d = proto && Object.getOwnPropertyDescriptor(proto.prototype, 'value');
      if (d && d.set) d.set.call(el, text);
      else el.value = text;
    } else if (kind === 'contenteditable') {
      el.textContent = text;
      el.dispatchEvent(new Event('input', { bubbles: true }));
      return true;
    } else {
      return false;
    }
    el.dispatchEvent(new Event('input', { bubbles: true }));
    el.dispatchEvent(new Event('change', { bubbles: true }));
    return true;
  }

  function pressKey(el, key) {
    var code = key.length === 1 ? 'Key' + key.toUpperCase() : key;
    var opts = { key: key, code: code, bubbles: true, cancelable: true };
    el.dispatchEvent(new KeyboardEvent('keydown', opts));
    el.dispatchEvent(new KeyboardEvent('keyup', opts));
  }

  function doAct(token, id, action, selector, value) {
    var nodes = null;
    var el = null;
    try {
      if (action === 'press' && !selector) el = document.activeElement || document.body;
      else {
        nodes = document.querySelectorAll(selector);
        if (!nodes.length) {
          replyCmd(token, id, false, notFoundMsg(selector));
          return;
        }
        el = nodes[0];
      }
    } catch (e) {
      replyCmd(
        token,
        id,
        false,
        '选择器 ' + selector + ' 用不了：' + clip((e && e.message) || e, 200)
      );
      return;
    }
    // 动作前的现场：报错按 `seq` 记（环缓存放不下会挤掉最旧的，按下标比会算错），
    // 地址和 body 子节点数用来抓「跳转了」和「弹出新层」。
    var before = {
      seq: logSeq,
      url: location.href,
      body: document.body ? document.body.children.length : 0
    };
    var note = '';
    if (action === 'fill') {
      var kind = editableOf(el);
      if (kind.indexOf('input-locked') === 0) {
        replyCmd(
          token,
          id,
          false,
          labelOf(el) +
            ' 是 ' +
            kind.split(':')[1] +
            ' 这种类型的输入框，填不进文本 —— 要选就用 `click`。'
        );
        return;
      }
      if (!kind) {
        replyCmd(
          token,
          id,
          false,
          labelOf(el) + ' 不是能输入的东西（' + el.tagName + '）—— 往里写字得挑 input / textarea / contenteditable。'
        );
        return;
      }
      writeValue(el, value);
    } else if (action === 'click') {
      if (typeof el.click === 'function') el.click();
      else el.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
    } else if (action === 'press') {
      if (!value) {
        replyCmd(token, id, false, 'press 要带 value（按键名，例如 `Enter` / `Escape` / `ArrowDown`）。');
        return;
      }
      if (el.focus) el.focus();
      pressKey(el, value);
      if (value === 'Enter' && el.closest && el.closest('form')) {
        note = '合成回车不触发原生表单提交：页面没监听 keydown 就不会有任何变化。';
      }
    } else if (action === 'scroll') {
      if (el.scrollIntoView) el.scrollIntoView({ block: 'center', inline: 'nearest' });
    }
    setTimeout(function () {
      try {
        var res = {
          action: action,
          target: labelOf(el),
          selector: selector,
          via: selector ? 'selector' : 'activeElement',
          matches: nodes ? nodes.length : 0,
          url: location.href,
          url_changed: location.href !== before.url,
          title: document.title,
          connected: el.isConnected,
          rect: el.isConnected ? boxOf(el) : null,
          text: clip(el.innerText || el.textContent || '', 120),
          body_children: document.body ? document.body.children.length : 0,
          body_children_before: before.body,
          new_errors: logs
            .filter(function (x) {
              return x.seq > before.seq;
            })
            .slice(-6),
          total_errors: logs.length
        };
        if ('value' in el && typeof el.value === 'string') res.value = clip(el.value, 120);
        if (note) res.note = note;
        replyCmd(token, id, true, JSON.stringify(res));
      } catch (e) {
        replyCmd(
          token,
          id,
          false,
          '动作发出去了，但读现场时探针出错了：' + clip((e && e.message) || e, 200)
        );
      }
    }, ACT_SETTLE);
  }

  // ── 断言批量：check ──
  //
  // 一次把一组判定送进页面里**跑完**，回话只有「几条过、哪几条没过 + 没过那几条的现场」。
  // 为什么要有这一条：每份现场回到模型手上就是一次模型往返（一轮要把整段上文重放一遍），
  // 而 `inspect` 一次只讲一个元素 —— 验一份 15 个判定点的验收清单就得摊成 15 轮。
  // 判定在页面里循环是零成本，省的是往返。
  // ⚠️ 过与不过只由这里这套判据说了算，别再让模型逐条比：回话里 `ok:false` 的那几项
  //    带 `why`（期望）和 `got`（实测），过了的只留 `{n, sel, ok}` 打个勾。
  function normText(s) {
    return String(s == null ? '' : s).replace(/\s+/g, ' ').trim();
  }

  /// 看得见吗：盒子有尺寸、没被 `display:none` / `visibility:hidden` / 全透明藏掉。
  function visibleOf(el) {
    var r = el.getBoundingClientRect();
    var cs = window.getComputedStyle(el);
    return (
      r.width > 0 &&
      r.height > 0 &&
      cs.display !== 'none' &&
      cs.visibility !== 'hidden' &&
      Number(cs.opacity === '' ? '1' : cs.opacity) > 0.01
    );
  }

  /// 「看不见」得说是**哪一条**判据没过 —— 只报 rect 的话，一个铺满整屏的元素也会被说成
  /// 看不见（2026-11-05 实测：遮罩 opacity=0，模型连按两次 reload 才猜到是淡入没跑）。
  function whyHidden(el) {
    var r = el.getBoundingClientRect();
    var cs = window.getComputedStyle(el);
    var why = [];
    if (cs.display === 'none') why.push('display:none');
    if (cs.visibility !== 'visible' && cs.visibility !== '') why.push('visibility:' + cs.visibility);
    var op = Number(cs.opacity === '' ? '1' : cs.opacity);
    if (!(op > 0.01)) why.push('opacity=' + cs.opacity);
    if (!(r.width > 0) || !(r.height > 0)) {
      why.push('尺寸 ' + Math.round(r.width) + '×' + Math.round(r.height));
    }
    // 这四条就是 `visibleOf` 的全部判据 ⇒ 判成看不见时至少命中一条，不用兜底。
    return why.join('、') + '，rect=' + JSON.stringify(boxOf(el));
  }

  /// 输入区当前那个值；不是输入区回 `null`（判据那边据此说「这不是能填东西的元素」）。
  function valueOf(el) {
    var tag = el.tagName ? el.tagName.toLowerCase() : '';
    if (tag === 'input' || tag === 'textarea' || tag === 'select') {
      return String(el.value == null ? '' : el.value);
    }
    if (el.isContentEditable) return normText(el.textContent);
    return null;
  }

  /// `backgroundColor` 和 `background-color` 都认（模型两家写法都会写）。
  function styleKey(k) {
    return String(k).replace(/[A-Z]/g, function (c) {
      return '-' + c.toLowerCase();
    });
  }

  /// 跑一条判定，回 `{n, sel, ok, why[], got[], matches?, box?}`。
  /// 一条里可以同时压好几个判据（比如「在、文本对、还是 flex」），不过的那几个各自列出来。
  function runCheck(c, n) {
    var out = { n: n, sel: c.sel == null ? '' : String(c.sel), ok: true, why: [], got: [] };
    function fail(expect, actual) {
      out.ok = false;
      out.why.push(expect);
      out.got.push(actual);
    }
    // 「没命中」和「这条压根没给 sel」是两回事，后者要模型自己补 sel，别让它以为元素不存在。
    function where() {
      return out.sel ? 'sel 没命中' : '这条没给 sel';
    }
    var nodes = null;
    if (out.sel) {
      try {
        nodes = document.querySelectorAll(out.sel);
      } catch (e) {
        fail('一个用得上的 CSS 选择器', clip((e && e.message) || e, 160));
        return out;
      }
      out.matches = nodes.length;
    }
    var el = nodes && nodes.length ? nodes[0] : null;
    var cs = el ? window.getComputedStyle(el) : null;

    if (typeof c.present === 'boolean') {
      var hits = nodes ? nodes.length : 0;
      if (c.present ? hits < 1 : hits > 0) fail('present=' + c.present, nodes ? '命中 ' + hits + ' 个' : where());
    }
    if (typeof c.count === 'number') {
      if (!nodes) fail('count=' + c.count, where());
      else if (nodes.length !== c.count) fail('count=' + c.count, '命中 ' + nodes.length + ' 个');
    }
    if (typeof c.text === 'string') {
      // 两边都先把空白压平再比：页面上「已 保 存」这种排版空格 / 换行不该判成没过。
      var needle = normText(c.text);
      if (!needle) fail('text 要带要含的文本', '这条 text 是空的');
      else if (!el) fail('文本含「' + clip(needle, 60) + '」', where());
      else {
        var txt = normText(el.innerText || el.textContent || '');
        if (txt.indexOf(needle) < 0) fail('文本含「' + clip(needle, 60) + '」', txt || '（空）');
      }
    }
    if (typeof c.value === 'string') {
      if (!el) fail('值等于「' + clip(c.value, 60) + '」', where());
      else {
        var v = valueOf(el);
        if (v === null) fail('值等于「' + clip(c.value, 60) + '」', '这不是输入区');
        else if (v !== c.value) fail('值等于「' + clip(c.value, 60) + '」', '现在是「' + clip(v, 80) + '」');
      }
    }
    if (c.style && typeof c.style === 'object') {
      for (var k in c.style) {
        if (!Object.prototype.hasOwnProperty.call(c.style, k)) continue;
        var want = normText(c.style[k]);
        if (!cs) {
          fail('样式 ' + k + '=' + want, where());
          continue;
        }
        var has = normText(cs.getPropertyValue(styleKey(k)));
        if (has.toLowerCase() !== want.toLowerCase()) fail('样式 ' + k + '=' + want, '实测 ' + (has || '（空）'));
      }
    }
    if (typeof c.visible === 'boolean') {
      if (!el) fail('visible=' + c.visible, where());
      else {
        var vis = visibleOf(el);
        if (vis !== c.visible) {
          fail('visible=' + c.visible, (vis ? '看得见' : '看不见（' + whyHidden(el) + '）'));
        }
      }
    }
    if (typeof c.errors_max === 'number') {
      if (logs.length > c.errors_max) {
        var last = logs[logs.length - 1];
        fail(
          '页面报错 ≤ ' + c.errors_max,
          '现有 ' + logs.length + ' 条' + (last ? '，最近一条：' + clip(last.text, 160) : '')
        );
      }
    }
    if (out.ok) {
      delete out.why;
      delete out.got;
      if (el && (typeof c.visible === 'boolean' || typeof c.text === 'string')) out.box = boxOf(el);
    }
    return out;
  }

  function doChecks(token, id, raw, head) {
    var list;
    try {
      list = JSON.parse(String(raw || ''));
    } catch (e) {
      replyCmd(token, id, false, 'check 的判定表读不出来：' + clip((e && e.message) || e, 160));
      return;
    }
    if (!list || Object.prototype.toString.call(list) !== '[object Array]' || !list.length) {
      replyCmd(token, id, false, 'check 要带至少一条判定（`sel` + 一个判据，例如 {"sel":"#save","present":true}）。');
      return;
    }
    var items = [],
      passed = 0;
    for (var i = 0; i < list.length; i++) {
      var one = runCheck(list[i] || {}, i + 1);
      if (one.ok) passed++;
      items.push(one);
    }
    replyCmd(
      token,
      id,
      true,
      JSON.stringify(
        Object.assign(
          {
            action: 'check',
            total: items.length,
            passed: passed,
            failed: items.length - passed,
            // 全过时不用看现场；有没过的那几条，才把它们的 why/got 带回去。
            items: items
          },
          head
        )
      )
    );
  }

  function runCmd(d) {
    try {
      doRunCmd(d);
    } catch (e) {
      // 探针自己出错也**必须回话**：不回话界面只能瞎报「页面没响应」，把真因埋掉。
      replyCmd(String(d.token || ''), String(d.id || ''), false,
        '探针取这一页时自己出错了：' + clip((e && e.message) || e, 200)
      );
    }
  }

  function doRunCmd(d) {
    var token = String(d.token || '');
    var id = String(d.id || '');
    var action = String(d.action || '');
    var selector = String(d.selector || '');
    // `reload`：**先回话再刷新**。刷新会把这份文档整个换掉 —— 探针的待办、页面攒的报错
    // 都跟着没了，等「刷新后的现场」只能干等 25 秒超时。加载完的样子由下一步去取。
    if (action === 'reload') {
      replyCmd(
        token,
        id,
        true,
        JSON.stringify({
          action: 'reload',
          url: location.href,
          title: document.title,
          errors_before: logs.length,
          note: '页面开始重新加载，这一页攒的报错计数也跟着清零；加载完的样子下一步再取（`check` / `inspect` 会带 ready）。'
        })
      );
      setTimeout(function () {
        try {
          location.reload();
        } catch (e) {
          /* 刷不动就算了：现场已经回过话，下一步取到的还是旧页 */
        }
      }, 60);
      return;
    }
    if (ACT_KEYS[action]) {
      doAct(token, id, action, selector, String(d.value == null ? '' : d.value));
      return;
    }
    // 每次回话都带的顶层现场。**`vw`/`vh` 必须在**：右栏浏览器被收起时整页只有几十像素宽，
    // `html` 会量成 0×0，此时每一条 `visible` 断言都「合理地失败」—— 不报视口，模型只能
    // 读成「我写的东西没显示」，于是去找别的路（2026-11-05 那轮就是这么跑去自建无头 Chrome 的）。
    var head = {
      url: location.href,
      title: document.title,
      ready: document.readyState,
      vw: window.innerWidth,
      vh: window.innerHeight
    };
    // `check` 的判定表也搭 `value` 这一格过来（通道只有 action/selector/value 三格）。
    if (action === 'check') {
      doChecks(token, id, d.value, head);
      return;
    }
    var nodes;
    try {
      if (action === 'console') {
        // 空列表是好消息，不是失败 —— 「改完刷新，报错没了」就是要看这个。
        replyCmd(
          token,
          id,
          true,
          JSON.stringify(
            Object.assign({ action: 'console', total: logs.length }, head, {
              entries: logs.slice(-20)
            })
          )
        );
        return;
      }
      if (action !== 'inspect' && action !== 'list') {
        replyCmd(token, id, false, '不认识的动作：' + action);
        return;
      }
      if (!selector) {
        replyCmd(token, id, false, '没有给 selector（CSS 选择器，例如 `#save-btn`）');
        return;
      }
      nodes = document.querySelectorAll(selector);
    } catch (e) {
      // 语法错误由浏览器自己判 —— 原样转述，别换成一句「选择器不对」把细节抹掉。
      replyCmd(
        token,
        id,
        false,
        '选择器 ' + selector + ' 用不了：' + clip((e && e.message) || e, 200)
      );
      return;
    }
    if (action === 'list') {
      var items = [];
      for (var i = 0; i < nodes.length && i < MAX_LIST; i++) items.push(summarize(nodes[i]));
      replyCmd(
        token,
        id,
        true,
        JSON.stringify(
          Object.assign(
            { action: 'list', selector: selector, total: nodes.length, items: items },
            head
          )
        )
      );
      return;
    }
    if (nodes.length === 0) {
      replyCmd(token, id, false, notFoundMsg(selector));
      return;
    }
    var profile = describe(nodes[0]);
    profile.action = 'inspect';
    // >1 就等于「你看的可能不是模型指的那一个」—— 让它知道，自己收紧选择器。
    profile.matches = nodes.length;
    replyCmd(token, id, true, JSON.stringify(Object.assign(profile, head)));
  }

  window.addEventListener('message', function (e) {
    if (e.source !== window.parent) return;
    var d = e.data;
    if (!d || typeof d !== 'object' || !d.__projecty_pick__) return;
    var kind = d.__projecty_pick__;
    if (kind === 'start') start(String(d.token || ''));
    else if (kind === 'stop') stop();
    else if (kind === 'cmd') runCmd(d);
    else if (kind === 'console-get') {
      // 只回最近 20 条：更早的报错基本已经被新报错挤掉，给模型也是噪音。
      try {
        parent.postMessage(
          { __projecty_pick__: 'console-data', token: String(d.token || ''), entries: logs.slice(-20) },
          '*'
        );
      } catch (err) {
        /* 父窗口不在就算了 */
      }
    }
  });
})();
