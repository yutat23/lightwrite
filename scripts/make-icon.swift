// Renders the app icon (a pixel-art long-tailed tit, "shima-enaga") into an .iconset and converts it with iconutil.
// Usage: swift scripts/make-icon.swift Resources/AppIcon.icns [preview.png]
import AppKit

// MARK: Pixel sprite

let N = 32  // sprite grid size

enum Px: Int {
    case clear = 0, outline, white, shade, wing, wingPink, tail, eye, glint, beak, cheek, foot, ground
}

func rgb(_ r: Int, _ g: Int, _ b: Int, _ a: CGFloat = 1) -> NSColor {
    NSColor(srgbRed: CGFloat(r) / 255, green: CGFloat(g) / 255, blue: CGFloat(b) / 255, alpha: a)
}

let palette: [Px: NSColor] = [
    .outline: rgb(92, 104, 122),
    .white: rgb(255, 255, 255),
    .shade: rgb(232, 238, 246),
    .wing: rgb(58, 54, 60),
    .wingPink: rgb(214, 168, 166),
    .tail: rgb(52, 50, 58),
    .eye: rgb(28, 26, 30),
    .glint: rgb(255, 255, 255),
    .beak: rgb(60, 58, 64),
    .cheek: rgb(250, 178, 188),
    .foot: rgb(110, 98, 104),
    .ground: rgb(40, 70, 110, 0.14),
]

func inEllipse(_ x: Double, _ y: Double, _ cx: Double, _ cy: Double, _ rx: Double, _ ry: Double) -> Bool {
    let dx = (x - cx) / rx, dy = (y - cy) / ry
    return dx * dx + dy * dy <= 1
}

func makeSprite() -> [[Px]] {
    var g = [[Px]](repeating: [Px](repeating: .clear, count: N), count: N)
    func at(_ x: Int, _ y: Int) -> Px { (x >= 0 && y >= 0 && x < N && y < N) ? g[y][x] : .clear }
    func set(_ x: Int, _ y: Int, _ p: Px) { if x >= 0 && y >= 0 && x < N && y < N { g[y][x] = p } }

    // Long tail first (drawn under the body), sweeping down to the right.
    for t in 0...7 {
        let x = 18 + t / 2, y = 22 + t
        set(x, y, .tail); set(x + 1, y, .tail)
    }

    // Round fluffy body, softly shaded toward the lower right.
    let cx = 14.0, cy = 15.0, rx = 10.6, ry = 10.0
    for y in 0..<N {
        for x in 0..<N {
            let px = Double(x) + 0.5, py = Double(y) + 0.5
            guard inEllipse(px, py, cx, cy, rx, ry) else { continue }
            let shadeLine = (px - cx) * 0.45 + (py - cy)  // grows toward lower right
            g[y][x] = shadeLine > 8.0 ? .shade : .white
        }
    }
    // A little tuft of fluff on the head.
    // (round head, no tuft)

    // Wings on both sides: dark with a soft pink shoulder.
    for y in 0..<N {
        for x in 0..<N {
            let px = Double(x) + 0.5, py = Double(y) + 0.5
            for wx in [5.6, 22.4] where inEllipse(px, py, wx, 19.5, 1.7, 3.6) && g[y][x] != .clear {
                g[y][x] = py < 18.0 ? .wingPink : .wing
            }
        }
    }

    // Face: beady eyes with glints, tiny beak, blush.
    for (x, y) in [(9, 12), (10, 12), (9, 13), (10, 13), (17, 12), (18, 12), (17, 13), (18, 13)] { set(x, y, .eye) }
    // (solid beady eyes)
    for (x, y) in [(13, 14), (14, 14)] { set(x, y, .beak) }
    // (tiny beak)
    for (x, y) in [(7, 15), (8, 15), (19, 15), (20, 15)] { set(x, y, .cheek) }

    // Tiny feet.
    for (x, y) in [(11, 25), (11, 26), (16, 25), (16, 26)] { set(x, y, .foot) }

    // 1-pixel outline around the silhouette.
    var out = g
    for y in 0..<N {
        for x in 0..<N where g[y][x] == .clear {
            let neighbors = [at(x - 1, y), at(x + 1, y), at(x, y - 1), at(x, y + 1)]
            if neighbors.contains(where: { $0 != .clear }) { out[y][x] = .outline }
        }
    }
    // Ground shadow.
    for x in 5...22 where out[28][x] == .clear { out[28][x] = .ground }
    for x in 8...19 where out[29][x] == .clear { out[29][x] = .ground }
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

    // Squircle with a winter-sky gradient.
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
    let colors = [rgb(206, 233, 252).cgColor, rgb(140, 192, 238).cgColor]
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
    let snow = NSColor.white.withAlphaComponent(0.9)
    for (cx, cy) in [(3, 4), (27, 6), (29, 15), (2, 21)] {
        put(cx, cy, snow)
        for (dx, dy) in [(-1, 0), (1, 0), (0, -1), (0, 1)] { put(cx + dx, cy + dy, snow.withAlphaComponent(0.4)) }
    }
    for (x, y) in [(23, 2), (6, 9), (30, 24), (25, 11)] { put(x, y, snow.withAlphaComponent(0.7)) }
    for y in 0..<N {
        for x in 0..<N {
            let p = sprite[y][x]
            if p != .clear, let c = palette[p] { put(x, y, c) }
        }
    }
    let side = floor(rect.width * 0.86)
    let target = CGRect(x: floor(rect.midX - side / 2), y: floor(rect.midY - side / 2), width: side, height: side)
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
