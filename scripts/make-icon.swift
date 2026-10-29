// Renders the app icon into an .iconset and converts it with iconutil.
// Usage: swift scripts/make-icon.swift Resources/AppIcon.icns
import AppKit

func render(_ size: CGFloat) -> NSBitmapImageRep {
    let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: Int(size), pixelsHigh: Int(size), bitsPerSample: 8,
                               samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
    let ctx = NSGraphicsContext.current!.cgContext
    let s = size / 1024

    // Squircle background with a deep blue → teal gradient.
    let inset = 100 * s
    let rect = CGRect(x: inset, y: inset, width: size - inset * 2, height: size - inset * 2)
    let bg = CGPath(roundedRect: rect, cornerWidth: 185 * s, cornerHeight: 185 * s, transform: nil)
    ctx.saveGState()
    ctx.setShadow(offset: CGSize(width: 0, height: -10 * s), blur: 28 * s, color: NSColor.black.withAlphaComponent(0.35).cgColor)
    ctx.addPath(bg)
    ctx.setFillColor(NSColor.black.cgColor)
    ctx.fillPath()
    ctx.restoreGState()
    ctx.saveGState()
    ctx.addPath(bg)
    ctx.clip()
    let colors = [NSColor(srgbRed: 0.10, green: 0.16, blue: 0.32, alpha: 1).cgColor,
                  NSColor(srgbRed: 0.07, green: 0.42, blue: 0.55, alpha: 1).cgColor]
    let grad = CGGradient(colorsSpace: CGColorSpaceCreateDeviceRGB(), colors: colors as CFArray, locations: [0, 1])!
    ctx.drawLinearGradient(grad, start: CGPoint(x: rect.minX, y: rect.maxY), end: CGPoint(x: rect.maxX, y: rect.minY), options: [])

    // Soft highlight.
    let glow = CGGradient(colorsSpace: CGColorSpaceCreateDeviceRGB(),
                          colors: [NSColor.white.withAlphaComponent(0.18).cgColor, NSColor.white.withAlphaComponent(0).cgColor] as CFArray,
                          locations: [0, 1])!
    ctx.drawRadialGradient(glow, startCenter: CGPoint(x: rect.midX - 120 * s, y: rect.maxY - 80 * s), startRadius: 0,
                           endCenter: CGPoint(x: rect.midX - 120 * s, y: rect.maxY - 80 * s), endRadius: 620 * s, options: [])

    // Text lines.
    let lineX = rect.minX + 150 * s
    let widths: [CGFloat] = [470, 360, 520, 300, 420]
    let lineColors: [NSColor] = [
        NSColor(srgbRed: 0.98, green: 0.55, blue: 0.75, alpha: 0.95),
        NSColor.white.withAlphaComponent(0.85),
        NSColor(srgbRed: 0.55, green: 0.90, blue: 0.70, alpha: 0.95),
        NSColor.white.withAlphaComponent(0.85),
        NSColor(srgbRed: 0.55, green: 0.80, blue: 1.0, alpha: 0.95),
    ]
    for (i, w) in widths.enumerated() {
        let y = rect.maxY - 205 * s - CGFloat(i) * 112 * s
        let indent: CGFloat = (i == 1 || i == 2) ? 60 * s : 0
        let r = CGRect(x: lineX + indent, y: y, width: w * s, height: 44 * s)
        ctx.addPath(CGPath(roundedRect: r, cornerWidth: 22 * s, cornerHeight: 22 * s, transform: nil))
        ctx.setFillColor(lineColors[i].cgColor)
        ctx.fillPath()
    }

    // Glowing caret after the last line.
    let caretX = lineX + 420 * s + 38 * s
    let caretY = rect.maxY - 205 * s - 4 * 112 * s - 28 * s
    ctx.setShadow(offset: .zero, blur: 30 * s, color: NSColor(srgbRed: 0.5, green: 0.85, blue: 1, alpha: 1).cgColor)
    ctx.setFillColor(NSColor.white.cgColor)
    ctx.fill(CGRect(x: caretX, y: caretY, width: 22 * s, height: 100 * s))
    ctx.restoreGState()

    NSGraphicsContext.restoreGraphicsState()
    return rep
}

let out = CommandLine.arguments.count > 1 ? CommandLine.arguments[1] : "AppIcon.icns"
let iconset = NSTemporaryDirectory() + "AppIcon.iconset"
try? FileManager.default.removeItem(atPath: iconset)
try FileManager.default.createDirectory(atPath: iconset, withIntermediateDirectories: true)
for base in [16, 32, 128, 256, 512] {
    for scale in [1, 2] {
        let px = CGFloat(base * scale)
        let name = scale == 1 ? "icon_\(base)x\(base).png" : "icon_\(base)x\(base)@2x.png"
        let data = render(px).representation(using: .png, properties: [:])!
        try data.write(to: URL(fileURLWithPath: iconset + "/" + name))
    }
}
let p = Process()
p.executableURL = URL(fileURLWithPath: "/usr/bin/iconutil")
p.arguments = ["-c", "icns", iconset, "-o", out]
try p.run()
p.waitUntilExit()
print(p.terminationStatus == 0 ? "Wrote \(out)" : "iconutil failed")
