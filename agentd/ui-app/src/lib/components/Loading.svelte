<script lang="ts">
  // 全站唯一的 loading 标记（2026-10-25 用户：只要 loading 状态、不要文字，要统一且有设计感）。
  // 2026-11-18 定为方案 01「逐笔写出」：取 logo 的米字星芒（六笔 + 右上一点），**不要方块底**。
  //   每笔 pathLength=1 ⇒ dashoffset 1→0→-1 = 画出→停留→擦除，六笔错开相位形成流动；
  //   右上圆点最后回弹弹出。笔画用 --color-primary（跟随主题的琥珀色）。
  // 大小：sm = 行内（时间线、弹层），lg = 整块空白区（面板首屏、终端拉起）。
  let { size = 'sm', label = '加载中' }: { size?: 'sm' | 'lg'; label?: string } = $props();
</script>

<span class="load-mark {size}" role="status" aria-label={label}>
  <svg viewBox="0 0 24 24" aria-hidden="true" focusable="false">
    <g class="lm-glyph">
      <path class="lm-s" style="--n:0" pathLength="1" d="M11.5 4V10" />
      <path class="lm-s" style="--n:1" pathLength="1" d="M11.5 11.2V19.5" />
      <path class="lm-s" style="--n:2" pathLength="1" d="M4.5 10.6H10.5" />
      <path class="lm-s" style="--n:3" pathLength="1" d="M12.5 10.6H18.5" />
      <path class="lm-s" style="--n:4" pathLength="1" d="M9.5 13.4L6.5 18.3" />
      <path class="lm-s" style="--n:5" pathLength="1" d="M13.5 13.4L16.5 18.3" />
      <circle class="lm-dot" cx="18" cy="5.5" r="1.7" />
    </g>
  </svg>
</span>
