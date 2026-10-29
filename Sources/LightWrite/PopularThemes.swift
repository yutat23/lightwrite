import Foundation

/// Token colors by role; roles left out fall back to related ones.
private struct Palette {
    var keyword: String
    var type: String
    var constant: String
    var string: String
    var comment: String
    var number: String
    var function: String
    var attribute: String? = nil
    var tag: String? = nil
    var heading: String? = nil
    var emphasis: String? = nil
    var link: String? = nil
    var op: String? = nil
    var variable: String? = nil
    var preprocessor: String? = nil
    var regexp: String? = nil

    func tokens(fg: String) -> [String: String] {
        [
            "keyword": keyword, "type": type, "constant": constant, "string": string, "comment": comment,
            "number": number, "function": function,
            "attribute": attribute ?? type, "tag": tag ?? keyword, "heading": heading ?? function,
            "emphasis": emphasis ?? keyword, "link": link ?? type, "operator": op ?? fg,
            "variable": variable ?? fg, "preprocessor": preprocessor ?? keyword, "regexp": regexp ?? string,
        ]
    }
}

private func theme(_ name: String, dark: Bool, bg: String, fg: String, selection: String, line: String,
                   gutterFg: String, accent: String, border: String? = nil, inactive: String? = nil,
                   invisible: String? = nil, find: String? = nil, _ p: Palette) -> Theme {
    Theme(name: name, isDark: dark,
          background: bg, foreground: fg, selection: selection, inactiveSelection: inactive ?? line,
          currentLine: line, caret: accent, gutterBackground: bg, gutterForeground: gutterFg,
          gutterCurrent: fg, gutterBorder: border ?? line, invisible: invisible ?? gutterFg,
          findMatch: (find ?? accent) + "55", findCurrent: find ?? accent, pageGuide: border ?? line,
          tokens: p.tokens(fg: fg))
}

extension Theme {
    /// Well-known community color schemes.
    static let popular: [Theme] = [
        theme("Solarized Light", dark: false, bg: "#FDF6E3", fg: "#586E75", selection: "#E9E1C8", line: "#EEE8D5",
              gutterFg: "#93A1A1", accent: "#268BD2", border: "#EEE8D5", inactive: "#EEE8D5", invisible: "#D3CBB7", find: "#B58900",
              Palette(keyword: "#859900", type: "#B58900", constant: "#2AA198", string: "#2AA198", comment: "#93A1A1",
                      number: "#D33682", function: "#268BD2", attribute: "#B58900", tag: "#268BD2", heading: "#CB4B16",
                      emphasis: "#D33682", link: "#6C71C4", variable: "#CB4B16", preprocessor: "#CB4B16", regexp: "#DC322F")),
        theme("Solarized Dark", dark: true, bg: "#002B36", fg: "#839496", selection: "#0E4757", line: "#073642",
              gutterFg: "#586E75", accent: "#268BD2", invisible: "#2A4F59", find: "#B58900",
              Palette(keyword: "#859900", type: "#B58900", constant: "#2AA198", string: "#2AA198", comment: "#586E75",
                      number: "#D33682", function: "#268BD2", attribute: "#B58900", tag: "#268BD2", heading: "#CB4B16",
                      emphasis: "#D33682", link: "#6C71C4", variable: "#CB4B16", preprocessor: "#CB4B16", regexp: "#DC322F")),
        theme("Monokai", dark: true, bg: "#272822", fg: "#F8F8F2", selection: "#49483E", line: "#3E3D32",
              gutterFg: "#90908A", accent: "#F8F8F0", invisible: "#5B5A4E", find: "#E6DB74",
              Palette(keyword: "#F92672", type: "#66D9EF", constant: "#AE81FF", string: "#E6DB74", comment: "#75715E",
                      number: "#AE81FF", function: "#A6E22E", attribute: "#A6E22E", tag: "#F92672", heading: "#A6E22E",
                      emphasis: "#FD971F", link: "#66D9EF", op: "#F92672", variable: "#FD971F", preprocessor: "#F92672", regexp: "#E6DB74")),
        theme("Dracula", dark: true, bg: "#282A36", fg: "#F8F8F2", selection: "#44475A", line: "#343746",
              gutterFg: "#6272A4", accent: "#F8F8F2", border: "#3A3C4E", invisible: "#424450", find: "#FFB86C",
              Palette(keyword: "#FF79C6", type: "#8BE9FD", constant: "#BD93F9", string: "#F1FA8C", comment: "#6272A4",
                      number: "#BD93F9", function: "#50FA7B", attribute: "#50FA7B", tag: "#FF79C6", heading: "#BD93F9",
                      emphasis: "#FFB86C", link: "#8BE9FD", op: "#FF79C6", variable: "#FFB86C", preprocessor: "#FF79C6", regexp: "#FF5555")),
        theme("Nord", dark: true, bg: "#2E3440", fg: "#D8DEE9", selection: "#434C5E", line: "#3B4252",
              gutterFg: "#4C566A", accent: "#88C0D0", invisible: "#4C566A", find: "#EBCB8B",
              Palette(keyword: "#81A1C1", type: "#8FBCBB", constant: "#81A1C1", string: "#A3BE8C", comment: "#616E88",
                      number: "#B48EAD", function: "#88C0D0", attribute: "#8FBCBB", tag: "#81A1C1", heading: "#88C0D0",
                      emphasis: "#B48EAD", link: "#88C0D0", op: "#81A1C1", variable: "#D8DEE9", preprocessor: "#5E81AC", regexp: "#EBCB8B")),
        theme("One Dark", dark: true, bg: "#282C34", fg: "#ABB2BF", selection: "#3E4451", line: "#2C313C",
              gutterFg: "#495162", accent: "#528BFF", border: "#2F343F", invisible: "#3B4048", find: "#D19A66",
              Palette(keyword: "#C678DD", type: "#E5C07B", constant: "#D19A66", string: "#98C379", comment: "#5C6370",
                      number: "#D19A66", function: "#61AFEF", attribute: "#D19A66", tag: "#E06C75", heading: "#E06C75",
                      emphasis: "#C678DD", link: "#61AFEF", op: "#56B6C2", variable: "#E06C75", preprocessor: "#C678DD", regexp: "#56B6C2")),
        theme("One Light", dark: false, bg: "#FAFAFA", fg: "#383A42", selection: "#E5E5E6", line: "#F2F2F2",
              gutterFg: "#9D9D9F", accent: "#526FFF", border: "#EAEAEB", invisible: "#D3D3D4", find: "#C18401",
              Palette(keyword: "#A626A4", type: "#C18401", constant: "#986801", string: "#50A14F", comment: "#A0A1A7",
                      number: "#986801", function: "#4078F2", attribute: "#986801", tag: "#E45649", heading: "#E45649",
                      emphasis: "#A626A4", link: "#4078F2", op: "#0184BC", variable: "#E45649", preprocessor: "#A626A4", regexp: "#0184BC")),
        theme("Gruvbox Dark", dark: true, bg: "#282828", fg: "#EBDBB2", selection: "#504945", line: "#32302F",
              gutterFg: "#7C6F64", accent: "#EBDBB2", border: "#3C3836", invisible: "#504945", find: "#FABD2F",
              Palette(keyword: "#FB4934", type: "#FABD2F", constant: "#D3869B", string: "#B8BB26", comment: "#928374",
                      number: "#D3869B", function: "#B8BB26", attribute: "#8EC07C", tag: "#83A598", heading: "#FE8019",
                      emphasis: "#FE8019", link: "#83A598", op: "#8EC07C", variable: "#83A598", preprocessor: "#8EC07C", regexp: "#FE8019")),
        theme("Gruvbox Light", dark: false, bg: "#FBF1C7", fg: "#3C3836", selection: "#EBDBB2", line: "#F2E5BC",
              gutterFg: "#A89984", accent: "#3C3836", border: "#EBDBB2", invisible: "#D5C4A1", find: "#B57614",
              Palette(keyword: "#9D0006", type: "#B57614", constant: "#8F3F71", string: "#79740E", comment: "#928374",
                      number: "#8F3F71", function: "#79740E", attribute: "#427B58", tag: "#076678", heading: "#AF3A03",
                      emphasis: "#AF3A03", link: "#076678", op: "#427B58", variable: "#076678", preprocessor: "#427B58", regexp: "#AF3A03")),
        theme("Tokyo Night", dark: true, bg: "#1A1B26", fg: "#C0CAF5", selection: "#283457", line: "#1F2335",
              gutterFg: "#3B4261", accent: "#C0CAF5", border: "#202330", invisible: "#363B54", find: "#E0AF68",
              Palette(keyword: "#BB9AF7", type: "#2AC3DE", constant: "#FF9E64", string: "#9ECE6A", comment: "#565F89",
                      number: "#FF9E64", function: "#7AA2F7", attribute: "#73DACA", tag: "#F7768E", heading: "#7AA2F7",
                      emphasis: "#BB9AF7", link: "#7DCFFF", op: "#89DDFF", variable: "#E0AF68", preprocessor: "#BB9AF7", regexp: "#B4F9F8")),
        theme("GitHub Light", dark: false, bg: "#FFFFFF", fg: "#1F2328", selection: "#B6E3FF", line: "#F6F8FA",
              gutterFg: "#8C959F", accent: "#0969DA", border: "#EAEEF2", invisible: "#D0D7DE", find: "#BF8700",
              Palette(keyword: "#CF222E", type: "#953800", constant: "#0550AE", string: "#0A3069", comment: "#6E7781",
                      number: "#0550AE", function: "#8250DF", attribute: "#0550AE", tag: "#116329", heading: "#0550AE",
                      emphasis: "#CF222E", link: "#0969DA", variable: "#953800", preprocessor: "#CF222E", regexp: "#116329")),
        theme("GitHub Dark", dark: true, bg: "#0D1117", fg: "#E6EDF3", selection: "#1F4A7A", line: "#161B22",
              gutterFg: "#6E7681", accent: "#2F81F7", border: "#21262D", invisible: "#30363D", find: "#D29922",
              Palette(keyword: "#FF7B72", type: "#FFA657", constant: "#79C0FF", string: "#A5D6FF", comment: "#8B949E",
                      number: "#79C0FF", function: "#D2A8FF", attribute: "#79C0FF", tag: "#7EE787", heading: "#79C0FF",
                      emphasis: "#FF7B72", link: "#58A6FF", variable: "#FFA657", preprocessor: "#FF7B72", regexp: "#7EE787")),
        theme("Catppuccin Latte", dark: false, bg: "#EFF1F5", fg: "#4C4F69", selection: "#CCD0DA", line: "#E6E9EF",
              gutterFg: "#9CA0B0", accent: "#DC8A78", border: "#DCE0E8", invisible: "#BCC0CC", find: "#DF8E1D",
              Palette(keyword: "#8839EF", type: "#DF8E1D", constant: "#FE640B", string: "#40A02B", comment: "#8C8FA1",
                      number: "#FE640B", function: "#1E66F5", attribute: "#DF8E1D", tag: "#1E66F5", heading: "#D20F39",
                      emphasis: "#EA76CB", link: "#04A5E5", op: "#04A5E5", variable: "#E64553", preprocessor: "#EA76CB", regexp: "#EA76CB")),
        theme("Catppuccin Mocha", dark: true, bg: "#1E1E2E", fg: "#CDD6F4", selection: "#45475A", line: "#28283D",
              gutterFg: "#6C7086", accent: "#F5E0DC", border: "#313244", invisible: "#45475A", find: "#F9E2AF",
              Palette(keyword: "#CBA6F7", type: "#F9E2AF", constant: "#FAB387", string: "#A6E3A1", comment: "#7F849C",
                      number: "#FAB387", function: "#89B4FA", attribute: "#F9E2AF", tag: "#89B4FA", heading: "#F38BA8",
                      emphasis: "#F5C2E7", link: "#89DCEB", op: "#89DCEB", variable: "#EBA0AC", preprocessor: "#F5C2E7", regexp: "#F5C2E7")),
    ]
}
