import AppKit
import LightWriteCore

/// Editor color theme. Colors are "#RRGGBB" or "#RRGGBBAA".
struct Theme: Codable, Equatable {
    var name: String
    var isDark: Bool
    var background: String
    var foreground: String
    var selection: String
    var inactiveSelection: String
    var currentLine: String
    var caret: String
    var gutterBackground: String
    var gutterForeground: String
    var gutterCurrent: String
    var gutterBorder: String
    var invisible: String
    var findMatch: String
    var findCurrent: String
    var pageGuide: String
    var tokens: [String: String]

    /// Parsed colors by their text: drawing asks for the same few many times per frame.
    /// Used on the main thread only, like all drawing.
    private static var parsed: [String: NSColor?] = [:]

    private static func parse(_ hex: String) -> NSColor? {
        if let known = parsed[hex] { return known }
        let color = NSColor(hex: hex)
        parsed[hex] = .some(color)
        return color
    }

    func color(_ hex: String) -> NSColor { Theme.parse(hex) ?? .textColor }

    func tokenColor(_ t: TokenType) -> NSColor? {
        tokens[t.rawValue].flatMap { Theme.parse($0) }
    }

    /// Built-in themes loaded from `editor/data/themes.json` (bundled as `themes.json` in `.app`).
    /// The first two are the light / dark fallbacks (`Paper` and `Midnight`).
    static let builtins: [Theme] = loadBuiltins()

    private static func loadBuiltins() -> [Theme] {
        var candidates = [Bundle.main.url(forResource: "themes", withExtension: "json")]
        #if !LIGHTWRITE_BUNDLE
        // A standalone SwiftPM executable has no app resources. Never ship its source path.
        let repoURL = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .appendingPathComponent("editor/data/themes.json")
        candidates.append(repoURL)
        #endif
        for url in candidates.compactMap({ $0 }) {
            if let data = try? Data(contentsOf: url),
               let themes = try? JSONDecoder().decode([Theme].self, from: data),
               themes.count >= 2 {
                return themes
            }
        }
        preconditionFailure("Failed to load built-in themes from themes.json")
    }
}

extension NSColor {
    convenience init?(hex: String) {
        var s = hex.trimmingCharacters(in: .whitespaces)
        if s.hasPrefix("#") { s.removeFirst() }
        guard s.count == 6 || s.count == 8, let v = UInt64(s, radix: 16) else { return nil }
        let r, g, b, a: CGFloat
        if s.count == 6 {
            r = CGFloat((v >> 16) & 0xFF) / 255; g = CGFloat((v >> 8) & 0xFF) / 255; b = CGFloat(v & 0xFF) / 255; a = 1
        } else {
            r = CGFloat((v >> 24) & 0xFF) / 255; g = CGFloat((v >> 16) & 0xFF) / 255; b = CGFloat((v >> 8) & 0xFF) / 255; a = CGFloat(v & 0xFF) / 255
        }
        self.init(srgbRed: r, green: g, blue: b, alpha: a)
    }
}
