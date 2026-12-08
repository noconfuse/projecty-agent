#!/usr/bin/env python3
"""生成 macOS 菜单栏托盘图标 `tray-icon.png`（单色模板图）。

⚠️ 这个脚本是**离线资产工具**，不参与构建 —— 改了品牌 logo 才需要重跑一次：

    python3 agentd/assets/make-tray-icon.py

图形直接取自 `frontend/src/lib/components/BrandMark.svelte` 的 SVG（32 网格）：
「朴」的极简骨架（一竖 + 一横 + 两撇）+ 右上角一点。
**故意不要那个 rx=8 的方块底** —— 菜单栏图标惯例是「黑色 + 透明」的模板图，
带个实心方块会变成一块黑疙瘩；`tray-icon` 那边再 `setTemplate(true)`，
由系统按亮/暗菜单栏自动反色，所以这里只画黑+alpha。

尺寸：44×44 像素。`tray-icon` 会把高于 22px 的图缩到 22pt 显示
（`platform_impl/macos/mod.rs` 的 `MAX_ICON_HEIGHT = 22.0`），
所以 44px 正好等于 22pt 的 2 倍图 —— Retina 上 1:1，不会糊。
图形本身只占画布高度的 72.7%，即**最终显示约 16pt 高**，
塞进 24pt 的菜单栏正好，顶到 22pt 会显得比邻居都大。
"""

import struct
import zlib
from pathlib import Path

# ── 画布与变换 ────────────────────────────────────────────────────────
SIZE = 44  # 画布边长（像素）
SS = 6     # 每像素的超采样倍数（抗锯齿）

# 图形在 32 网格里的外接框（含描边半径 1.3）：
#   x: 6.6-1.3=5.3 .. 25.65+1.3=26.95
#   y: 8.0-1.3=6.7 .. 24.5+1.3=25.8
GX0, GX1 = 5.3, 26.95
GY0, GY1 = 6.7, 25.8

# 图形占画布高度的比例：22pt × 0.727 ≈ 16pt
FILL = 0.727
SCALE = (SIZE * FILL) / (GY1 - GY0)

# 把图形中心对到画布中心
CX, CY = (GX0 + GX1) / 2, (GY0 + GY1) / 2
OX = SIZE / 2 - CX * SCALE
OY = SIZE / 2 - CY * SCALE


def to_px(gx: float, gy: float) -> tuple[float, float]:
    """32 网格坐标 → 画布像素坐标。"""
    return gx * SCALE + OX, gy * SCALE + OY


# ── 图形（与 BrandMark.svelte 同源）──────────────────────────────────
STROKE = 1.3  # 描边半宽（网格单位）；SVG 里 stroke-width 是 2.6
SEGMENTS = [
    ((12.75, 8.0), (12.75, 24.5)),    # 竖
    ((7.0, 13.5), (18.5, 13.5)),      # 横
    ((12.75, 14.8), (6.6, 21.5)),     # 左撇
    ((12.75, 14.8), (18.9, 21.5)),    # 右撇
]
DOT = ((23.0, 11.8), 2.65)


def dist_to_segment(px, py, ax, ay, bx, by) -> float:
    dx, dy = bx - ax, by - ay
    if dx == 0.0 and dy == 0.0:
        return ((px - ax) ** 2 + (py - ay) ** 2) ** 0.5
    t = ((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy)
    t = max(0.0, min(1.0, t))
    return ((px - (ax + t * dx)) ** 2 + (py - (ay + t * dy)) ** 2) ** 0.5


def covered(gx: float, gy: float) -> bool:
    """网格坐标 (gx, gy) 是否落在图形里。"""
    for (ax, ay), (bx, by) in SEGMENTS:
        if dist_to_segment(gx, gy, ax, ay, bx, by) <= STROKE:
            return True
    (cx, cy), r = DOT
    return ((gx - cx) ** 2 + (gy - cy) ** 2) ** 0.5 <= r


# ── 光栅化 ────────────────────────────────────────────────────────────
inv = 1.0 / SCALE
step = 1.0 / (SS * SCALE)  # 子采样在网格坐标里的步长
rgba = bytearray()
for py in range(SIZE):
    for px in range(SIZE):
        hits = 0
        for sy in range(SS):
            for sx in range(SS):
                # 像素坐标 → 网格坐标
                fx = (px + (sx + 0.5) / SS - OX) * inv
                fy = (py + (sy + 0.5) / SS - OY) * inv
                if covered(fx, fy):
                    hits += 1
        a = round(255 * hits / (SS * SS))
        rgba += bytes((0, 0, 0, a))  # 黑 + alpha：模板图


def write_png(path: Path, pixels: bytes) -> None:
    def chunk(tag: bytes, data: bytes) -> bytes:
        return (
            struct.pack(">I", len(data))
            + tag
            + data
            + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)
        )

    raw = b"".join(
        b"\x00" + pixels[y * SIZE * 4 : (y + 1) * SIZE * 4] for y in range(SIZE)
    )
    png = (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", SIZE, SIZE, 8, 6, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(raw, 9))
        + chunk(b"IEND", b"")
    )
    path.write_bytes(png)


out = Path(__file__).with_name("tray-icon.png")
write_png(out, bytes(rgba))

opaque = sum(1 for i in range(3, len(rgba), 4) if rgba[i] > 0)
print(f"已写出 {out}（{SIZE}×{SIZE}，不透明像素 {opaque}，{out.stat().st_size} 字节）")
