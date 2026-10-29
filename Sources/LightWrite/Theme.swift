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

    func color(_ hex: String) -> NSColor { NSColor(hex: hex) ?? .textColor }

    func tokenColor(_ t: TokenType) -> NSColor? {
        tokens[t.rawValue].flatMap { NSColor(hex: $0) }
    }

    /// Built-in themes. The first two are the light / dark fallbacks.
    static let builtins: [Theme] = originals + popular

    static let originals: [Theme] = [
        Theme(name: "Paper", isDark: false,
              background: "#FCFCFB", foreground: "#24292F", selection: "#B4D7FF", inactiveSelection: "#DCE3EA",
              currentLine: "#F2F4F7", caret: "#1F6FEB", gutterBackground: "#F7F7F5", gutterForeground: "#A0A6AD",
              gutterCurrent: "#3B4148", gutterBorder: "#ECECEA", invisible: "#C9CDD2", findMatch: "#FFE58A99",
              findCurrent: "#FFB224", pageGuide: "#E8E8E6",
              tokens: ["keyword": "#B42A7A", "type": "#0B7A8E", "constant": "#9A5B00", "string": "#1A7F37",
                       "comment": "#8A929A", "number": "#9A5B00", "function": "#5A4FCF", "attribute": "#AA4D00",
                       "tag": "#1F5FBF", "heading": "#1F5FBF", "emphasis": "#B42A7A", "link": "#0B7A8E",
                       "operator": "#24292F", "variable": "#AA4D00", "preprocessor": "#B42A7A", "regexp": "#CF222E"]),
        Theme(name: "Midnight", isDark: true,
              background: "#1C1D22", foreground: "#D5D8DE", selection: "#2F4A72", inactiveSelection: "#33363E",
              currentLine: "#24262C", caret: "#7AB4FF", gutterBackground: "#1C1D22", gutterForeground: "#5B606B",
              gutterCurrent: "#C3C7CF", gutterBorder: "#26282E", invisible: "#40444D", findMatch: "#E5B55066",
              findCurrent: "#E5A33A", pageGuide: "#2A2C33",
              tokens: ["keyword": "#F07FB0", "type": "#5FD3E0", "constant": "#E8B36B", "string": "#9DD69A",
                       "comment": "#6C7380", "number": "#E8B36B", "function": "#A8A2FF", "attribute": "#F5A86E",
                       "tag": "#7AB4FF", "heading": "#7AB4FF", "emphasis": "#F07FB0", "link": "#5FD3E0",
                       "operator": "#D5D8DE", "variable": "#F5A86E", "preprocessor": "#F07FB0", "regexp": "#FF7B72"]),
        Theme(name: "Sepia", isDark: false,
              background: "#F7F1E3", foreground: "#433422", selection: "#E3D3AE", inactiveSelection: "#EAE0C8",
              currentLine: "#F0E8D4", caret: "#8A5A2B", gutterBackground: "#F1EAD8", gutterForeground: "#B3A182",
              gutterCurrent: "#5E4A30", gutterBorder: "#E8DFC8", invisible: "#D4C7A8", findMatch: "#F2C14E88",
              findCurrent: "#E09A2D", pageGuide: "#E8DDC4",
              tokens: ["keyword": "#A0451E", "type": "#2F6F6A", "constant": "#8C5A00", "string": "#5E7A1E",
                       "comment": "#A39274", "number": "#8C5A00", "function": "#6B4C9A", "attribute": "#A0451E",
                       "tag": "#2F5F8A", "heading": "#A0451E", "emphasis": "#8C3A5A", "link": "#2F6F6A",
                       "operator": "#433422", "variable": "#8C5A00", "preprocessor": "#A0451E", "regexp": "#B33A3A"]),
        Theme(name: "Ocean", isDark: true,
              background: "#0F1B26", foreground: "#CFDDE8", selection: "#24476A", inactiveSelection: "#1E3347",
              currentLine: "#132331", caret: "#5CC8FF", gutterBackground: "#0F1B26", gutterForeground: "#4A6175",
              gutterCurrent: "#B5CAD9", gutterBorder: "#16283A", invisible: "#2C4256", findMatch: "#3FA9F555",
              findCurrent: "#F2B544", pageGuide: "#172A3B",
              tokens: ["keyword": "#7FDBCA", "type": "#FFCB6B", "constant": "#F78C6C", "string": "#C3E88D",
                       "comment": "#56708A", "number": "#F78C6C", "function": "#82AAFF", "attribute": "#FFCB6B",
                       "tag": "#82AAFF", "heading": "#82AAFF", "emphasis": "#C792EA", "link": "#7FDBCA",
                       "operator": "#89DDFF", "variable": "#F07178", "preprocessor": "#C792EA", "regexp": "#FF5370"]),
        Theme(name: "Contrast", isDark: true,
              background: "#000000", foreground: "#FFFFFF", selection: "#264F78", inactiveSelection: "#3A3D41",
              currentLine: "#121212", caret: "#FFFFFF", gutterBackground: "#000000", gutterForeground: "#8A8A8A",
              gutterCurrent: "#FFFFFF", gutterBorder: "#2A2A2A", invisible: "#555555", findMatch: "#FFD70066",
              findCurrent: "#FF9F0A", pageGuide: "#262626",
              tokens: ["keyword": "#FF79C6", "type": "#8BE9FD", "constant": "#FFB86C", "string": "#50FA7B",
                       "comment": "#9E9E9E", "number": "#FFB86C", "function": "#BD93F9", "attribute": "#F1FA8C",
                       "tag": "#8BE9FD", "heading": "#8BE9FD", "emphasis": "#FF79C6", "link": "#8BE9FD",
                       "operator": "#FFFFFF", "variable": "#F1FA8C", "preprocessor": "#FF79C6", "regexp": "#FF5555"]),
    ]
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
