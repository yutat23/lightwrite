// Renders the app icon (a pixel-art long-tailed tit, "shima-enaga", perched on a branch)
// into an .iconset and converts it with iconutil.
// Usage: swift scripts/make-icon.swift Resources/AppIcon.icns [preview.png]
import AppKit

// MARK: Pixel sprite

let N = 32  // sprite grid size

enum Px: Int {
    case clear = 0, outline, white, shade, wing, wingLight, tail, tailEdge, eye, beak, cheek, foot, branch, branchLight, ground
}

func rgb(_ r: Int, _ g: Int, _ b: Int, _ a: CGFloat = 1) -> NSColor {
    NSColor(srgbRed: CGFloat(r) / 255, green: CGFloat(g) / 255, blue: CGFloat(b) / 255, alpha: a)
}

let palette: [Px: NSColor] = [
    .outline: rgb(98, 70, 62),
    .white: rgb(255, 255, 255),
    .shade: rgb(236, 238, 244),
    .wing: rgb(96, 68, 60),
    .wingLight: rgb(132, 98, 88),
    .tail: rgb(70, 58, 60),
    .tailEdge: rgb(250, 250, 252),
    .eye: rgb(34, 26, 26),
    .beak: rgb(40, 32, 32),
    .cheek: rgb(248, 172, 178),
    .foot: rgb(52, 44, 46),
    .branch: rgb(132, 98, 76),
    .branchLight: rgb(168, 130, 102),
    .ground: rgb(0, 0, 0, 0),
]

func inEllipse(_ x: Double, _ y: Double, _ cx: Double, _ cy: Double, _ rx: Double, _ ry: Double) -> Bool {
    let dx = (x - cx) / rx, dy = (y - cy) / ry
    return dx * dx + dy * dy <= 1
}

func makeSprite() -> [[Px]] {
    var g = [[Px]](repeating: [Px](repeating: .clear, count: N), count: N)
    func at(_ x: Int, _ y: Int) -> Px { (x >= 0 && y >= 0 && x < N && y < N) ? g[y][x] : .clear }
    func set(_ x: Int, _ y: Int, _ p: Px) { if x >= 0 && y >= 0 && x < N && y < N { g[y][x] = p } }
    let cx = 15.5  // pixel column 15 is the center line

    // Teardrop wings hanging at both sides (narrow at the shoulder, full at the bottom),
    // drawn first so the body overlaps them.
    let wingTop = 15.5, wingBottom = 24.5
    for y in 0..<N {
        for x in 0..<N {
            let px = Double(x) + 0.5, py = Double(y) + 0.5
            guard py >= wingTop && py <= wingBottom else { continue }
            let t = (py - wingTop) / (wingBottom - wingTop)  // 0 at top, 1 at bottom
            let half = 0.5 + 1.5 * sin(t * .pi * 0.9)  // widest near the bottom
            for wx in [cx - 10.0 - 0.6 * t, cx + 10.0 + 0.6 * t] where abs(px - wx) <= half {
                let outer = (px - wx) * (wx < cx ? -1 : 1) > 0.4
                g[y][x] = outer ? .wingLight : .wing
            }
        }
    }

    // Egg-shaped body: round top, fuller bottom; a faint shade along the bottom.
    for y in 0..<N {
        for x in 0..<N {
            let px = Double(x) + 0.5, py = Double(y) + 0.5
            // Egg: wider toward the bottom.
            let rxAt = 10.0 + 0.9 * max(0, min(1, (py - 8) / 14))
            if inEllipse(px, py, cx, 15.6, rxAt, 10.4) {
                g[y][x] = py > 22.8 ? .shade : .white
            }
        }
    }

    // Face: small round eyes set wide apart, a tiny downward beak between them, pink cheeks.
    for (x, y) in [(9, 13), (10, 13), (9, 14), (10, 14), (20, 13), (21, 13), (20, 14), (21, 14)] { set(x, y, .eye) }
    for (x, y) in [(14, 14), (15, 14), (16, 14), (15, 15)] { set(x, y, .beak) }
    for (x, y) in [(6, 16), (7, 16), (8, 16), (7, 17), (22, 16), (23, 16), (24, 16), (23, 17)] { set(x, y, .cheek) }

    // 1-pixel outline around everything drawn so far.
    var out = g
    for y in 0..<N {
        for x in 0..<N where g[y][x] == .clear {
            let neighbors = [at(x - 1, y), at(x + 1, y), at(x, y - 1), at(x, y + 1)]
            if neighbors.contains(where: { $0 != .clear }) { out[y][x] = .outline }
        }
    }

    // Branch across the bottom, with the feet gripping it.
    for x in 1..<(N - 1) {
        out[28][x] = .branch
        if out[27][x] == .clear { out[27][x] = .branchLight }
    }
    // A small twig.
    for (x, y) in [(26, 26), (27, 25), (28, 24)] { out[y][x] = .branch }
    for (x, y) in [(11, 26), (10, 27), (11, 27), (12, 27), (19, 26), (18, 27), (19, 27), (20, 27)] { out[y][x] = .foot }
    return out
}

// MARK: Icon rendering

func render(_ size: CGFloat, sprite: [[Px]]) -> NSBitmapImageRep {
    let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: Int(size), pixelsHigh: Int(size), bitsPerSample: 8,
                               samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
    let ctx = NSGraphicsContext.current!.cgContext
    let s = size / 1024

    // Squircle with a pale winter-sky gradient.
    let inset = 100 * s
    let rect = CGRect(x: inset, y: inset, width: size - inset * 2, height: size - inset * 2)
    let bg = CGPath(roundedRect: rect, cornerWidth: 185 * s, cornerHeight: 185 * s, transform: nil)
    ctx.saveGState()
    ctx.setShadow(offset: CGSize(width: 0, height: -10 * s), blur: 28 * s, color: NSColor.black.withAlphaComponent(0.3).cgColor)
    ctx.addPath(bg)
    ctx.setFillColor(NSColor.white.cgColor)
    ctx.fillPath()
    ctx.restoreGState()
    ctx.saveGState()
    ctx.addPath(bg)
    ctx.clip()
    let colors = [rgb(226, 238, 250).cgColor, rgb(178, 208, 236).cgColor]
    let grad = CGGradient(colorsSpace: CGColorSpaceCreateDeviceRGB(), colors: colors as CFArray, locations: [0, 1])!
    ctx.drawLinearGradient(grad, start: CGPoint(x: rect.midX, y: rect.maxY), end: CGPoint(x: rect.midX, y: rect.minY), options: [])

    // Compose all pixels into an N×N bitmap, then scale it up without smoothing (no seams).
    let pixels = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: N, pixelsHigh: N, bitsPerSample: 8, samplesPerPixel: 4,
                                  hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
    let data = pixels.bitmapData!
    let stride = pixels.bytesPerRow
    memset(data, 0, stride * N)
    func put(_ x: Int, _ y: Int, _ color: NSColor) {
        guard x >= 0, y >= 0, x < N, y < N, let c = color.usingColorSpace(.sRGB) else { return }
        let a = c.alphaComponent
        let p = data + y * stride + x * 4  // premultiplied RGBA, row 0 at the top
        p[0] = UInt8(c.redComponent * a * 255); p[1] = UInt8(c.greenComponent * a * 255)
        p[2] = UInt8(c.blueComponent * a * 255); p[3] = UInt8(a * 255)
    }
    // Falling snow.
    let snow = NSColor.white.withAlphaComponent(0.95)
    for (cx, cy) in [(3, 4), (28, 5), (29, 16)] {
        put(cx, cy, snow)
        for (dx, dy) in [(-1, 0), (1, 0), (0, -1), (0, 1)] { put(cx + dx, cy + dy, snow.withAlphaComponent(0.4)) }
    }
    for (x, y) in [(23, 1), (7, 2), (1, 12), (30, 10)] { put(x, y, snow.withAlphaComponent(0.75)) }
    for y in 0..<N {
        for x in 0..<N {
            let p = sprite[y][x]
            if p != .clear, let c = palette[p] { put(x, y, c) }
        }
    }
    let side = floor(rect.width * 0.9)
    let target = CGRect(x: floor(rect.midX - side / 2), y: floor(rect.midY - side / 2 + side * 0.02), width: side, height: side)
    ctx.interpolationQuality = .none
    ctx.draw(pixels.cgImage!, in: target)
    ctx.restoreGState()
    NSGraphicsContext.restoreGraphicsState()
    return rep
}

let sprite = makeSprite()
let out = CommandLine.arguments.count > 1 ? CommandLine.arguments[1] : "AppIcon.icns"
if CommandLine.arguments.count > 2 {
    try render(512, sprite: sprite).representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: CommandLine.arguments[2]))
}
let iconset = NSTemporaryDirectory() + "AppIcon.iconset"
try? FileManager.default.removeItem(atPath: iconset)
try FileManager.default.createDirectory(atPath: iconset, withIntermediateDirectories: true)
for base in [16, 32, 128, 256, 512] {
    for scale in [1, 2] {
        let px = CGFloat(base * scale)
        let name = scale == 1 ? "icon_\(base)x\(base).png" : "icon_\(base)x\(base)@2x.png"
        try render(px, sprite: sprite).representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: iconset + "/" + name))
    }
}
let p = Process()
p.executableURL = URL(fileURLWithPath: "/usr/bin/iconutil")
p.arguments = ["-c", "icns", iconset, "-o", out]
try p.run()
p.waitUntilExit()
print(p.terminationStatus == 0 ? "Wrote \(out)" : "iconutil failed")
