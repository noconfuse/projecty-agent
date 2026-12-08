import CoreGraphics
import ImageIO
import UniformTypeIdentifiers
// 生成 Dock / .app 图标 `app-icon.png`（琥珀色圆角方块底 + 白色「朴」骨架）。
//
// ⚠️ 这个脚本是**离线资产工具**，不参与构建 —— 改了品牌 logo 才需要重跑一次：
//
//     swiftc -O agentd/assets/make-app-icon.swift -o /tmp/make-app-icon
//     /tmp/make-app-icon agentd/assets/app-icon.png
//     # 然后同步 install.sh 里的 base64（.app 的 AppIcon.png），并重新构建 agentd
//
// 图形直接取自 `frontend/src/lib/components/BrandMark.svelte` / `favicon.svg`
// 的 SVG（32 网格）：rx=8 琥珀色方块底 + 「朴」骨架 + 右上角一点，品牌色 #e9a13b。
//
// 为什么手绘而不是 qlmanage 渲染 SVG：
//   · `qlmanage -t` 会把 SVG 的透明背景填白（Dock 上图标四角发白，2026-10-18 踩过）；
//   · 手绘走 CGBitmapContext 完全控制 alpha 通道，四角透明；
//   · 色彩空间全程 sRGB，位图数值与 #e9a13b 精确一致（deviceRGB 会有色偏）。
//
// 尺寸：1024×1024，但**图形只占中间 824×824**（Apple 图标网格约定 824/1024，
// 四周透明留白）—— 撑满画布的话 Dock 上会比别的图标大一圈（2026-10-18 用户反馈）。
//
// 另一种产物：`--touch-icon <边长>` 生成 apple-touch-icon（180×180，
//  frontend/static/apple-touch-icon.png）。iOS 会自己套圆角蒙版，所以这张要
// **满 bleed 直角、不要透明**（透明区域在 iOS 主屏上会显示成黑底）。
var canvas = 1024          // 整张 PNG
var artwork = 824          // 图形区域（Apple 图标网格:824/1024）
var corner: CGFloat = 8    // 32 网格里的圆角半径（touch 模式为 0，圆角交给 iOS 蒙版）
let args = CommandLine.arguments
guard args.count > 1 else { fatalError("usage: make-app-icon <out.png> [--touch-icon <size>]") }
if args.count > 3 && args[2] == "--touch-icon" {
    guard let s = Int(args[3]) else { fatalError("--touch-icon 需要整数边长") }
    canvas = s; artwork = s; corner = 0
}
let cs = CGColorSpace(name: CGColorSpace.sRGB)!
let ctx = CGContext(data: nil, width: canvas, height: canvas, bitsPerComponent: 8,
                    bytesPerRow: 0, space: cs,
                    bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
// 把 32 网格映射到居中的 artwork 区域,再 y 轴翻成 SVG 的上原点
let inset = CGFloat(canvas - artwork) / 2
ctx.translateBy(x: inset, y: inset)
ctx.scaleBy(x: CGFloat(artwork) / 32, y: CGFloat(artwork) / 32)
ctx.translateBy(x: 0, y: 32)
ctx.scaleBy(x: 1, y: -1)
let amber = CGColor(colorSpace: cs, components: [0xE9, 0xA1, 0x3B, 255].map { CGFloat($0) / 255 })!
let white = CGColor(colorSpace: cs, components: [1, 1, 1, 1])!
// 底:rx=8 圆角方块 #e9a13b（touch 模式为直角满 bleed）
ctx.setFillColor(amber)
ctx.addPath(CGPath(roundedRect: CGRect(x: 0, y: 0, width: 32, height: 32),
                   cornerWidth: corner, cornerHeight: corner, transform: nil))
ctx.fillPath()
// 「朴」骨架:白色描边 2.6 圆头
ctx.setStrokeColor(white)
ctx.setLineWidth(2.6)
ctx.setLineCap(.round)
ctx.setLineJoin(.round)
ctx.move(to: CGPoint(x: 12.75, y: 8)); ctx.addLine(to: CGPoint(x: 12.75, y: 24.5))
ctx.move(to: CGPoint(x: 7, y: 13.5)); ctx.addLine(to: CGPoint(x: 18.5, y: 13.5))
ctx.move(to: CGPoint(x: 12.75, y: 14.8)); ctx.addLine(to: CGPoint(x: 6.6, y: 21.5))
ctx.move(to: CGPoint(x: 12.75, y: 14.8)); ctx.addLine(to: CGPoint(x: 18.9, y: 21.5))
ctx.strokePath()
// 右上角圆点
ctx.setFillColor(white)
ctx.fillEllipse(in: CGRect(x: 23 - 2.65, y: 11.8 - 2.65, width: 5.3, height: 5.3))
let image = ctx.makeImage()!
let url = URL(fileURLWithPath: CommandLine.arguments[1]) as CFURL
let dest = CGImageDestinationCreateWithURL(url, UTType.png.identifier as CFString, 1, nil)!
CGImageDestinationAddImage(dest, image, nil)
CGImageDestinationFinalize(dest)
print("wrote \(CommandLine.arguments[1])")
