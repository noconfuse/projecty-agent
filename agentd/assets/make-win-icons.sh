#!/usr/bin/env bash
# 生成 Windows 那一套图标（三件，全从 `app-icon.png` 那张 1024 的品牌图缩出来）：
#
#   tray-icon-win.png    32×32   托盘（通知区域）用，运行期内嵌解码
#   window-icon-win.png  64×64   窗口标题栏 + 任务栏按钮用，运行期内嵌解码
#   app-icon.ico         7 个尺寸  **编进 exe** 用（Explorer、快捷方式、固定到任务栏）
#
# ⚠️ 为什么三件都要，不是一件通吃：
#    · 托盘和窗口是**运行期**从二进制里的 PNG 现解（`gui.rs`），跟 exe 的资源段无关；
#    · Explorer 里那张图标、开始菜单快捷方式、用户手动「固定到任务栏」拿的是
#      **exe 的图标资源**（`.rsrc` 里的 RT_GROUP_ICON）—— 没有它，系统只会画那张
#      默认「通用 exe」图标（2026-11-07 用户 Windows 实测：窗口和任务栏都是原生的默认图）。
#      编进资源段这一步在 `agentd/build.rs`（windres），不在这里。
#    · 64×64 那张是给高 DPI 的：任务栏按钮在 100% 缩放下约 24px、150% 约 36px，
#      32×32 放大回去会糊，所以窗口/任务栏单独要一张大的。
#
# ⚠️ 必须是 **8 位 RGBA**：`gui.rs::decode_icon` 用 `png` 解码并显式校验颜色类型，
#    不对的话解出来是一片错位的花屏（而不是报错）。`sips` 默认就写 RGBA，换别的工具要复查。
# ⚠️ 只在 macOS 上跑（sips 是 macOS 自带），而交叉编 Windows 的机器本来就是 macOS。
set -euo pipefail
cd "$(dirname "$0")"
SRC=app-icon.png

sips -z 32 32 "$SRC" --out tray-icon-win.png >/dev/null
sips -z 64 64 "$SRC" --out window-icon-win.png >/dev/null
for f in tray-icon-win.png window-icon-win.png; do
  od -An -tu1 -j24 -N2 "$f" | awk -v f="$f" 'NR == 1 { print "  " f ": bit_depth=" $1 " color_type=" $2 "（要 8 / 6=RGBA）" }'
done

# ── .ico：把 7 个尺寸的 PNG **原样**塞进图标容器 ──────────────────────
# ICO 允许每个条目就是一整个 PNG（Vista 起支持），所以这里不用自己编 BMP+AND 掩码。
# 尺寸选 16/24/32/48/64/128/256：Explorer 小图标 16、任务栏 24、普通 32/48、
# 高 DPI 与「大图标」视图要 64+，256 是资源里能给的最大一张。
rm -rf .ico-tmp && mkdir .ico-tmp
for s in 16 24 32 48 64 128 256; do
  sips -z "$s" "$s" "$SRC" --out ".ico-tmp/i$s.png" >/dev/null
done
python3 - <<'PY'
import struct
from pathlib import Path

sizes = [16, 24, 32, 48, 64, 128, 256]
blobs = [Path(f".ico-tmp/i{s}.png").read_bytes() for s in sizes]
for s, b in zip(sizes, blobs):
    head = struct.unpack(">II", b[16:24])  # IHDR 的宽高
    assert head == (s, s), f"{s}px 那张的 IHDR 对不上：{head}"

offset = 6 + 16 * len(sizes)
entries = b""
for s, b in zip(sizes, blobs):
    entries += struct.pack(
        "<BBBBHHII",
        0 if s >= 256 else s,   # 256 这一档用 0 表示（规范就这么写的）
        0 if s >= 256 else s,
        0,                      # 调色板数：32 位图不查表
        0,
        1,                      # planes
        32,                     # bit count
        len(b),
        offset,
    )
    offset += len(b)            # 每张图接在上一张后面
out = Path("app-icon.ico")
out.write_bytes(
    struct.pack("<HHH", 0, 1, len(sizes)) + entries + b"".join(blobs)
)
print(f"  app-icon.ico: {len(sizes)} 个尺寸，{out.stat().st_size} 字节")
PY
rm -rf .ico-tmp

echo "已生成 Windows 三件图标（改了品牌 logo 才需要重跑这个脚本）"
