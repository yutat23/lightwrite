import AppKit
import LightWriteCore

struct InvisibleSettings: Codable, Equatable {
    var tabs = true
    var spaces = false
    var fullwidthSpaces = true
    var newlines = true
    var endOfFile = false

    /// Whether any mark inside the text of a line is on.
    var marksText: Bool { tabs || spaces || fullwidthSpaces }
}

struct LanguageOverride: Codable, Equatable {
    var tabWidth: Int?
    var softTabs: Bool?
    var wrapLines: Bool?
}

enum AppearanceMode: String, Codable, CaseIterable {
    case system, light, dark
}

/// User settings, persisted as JSON. Missing keys fall back to defaults.
struct AppSettings: Codable, Equatable {
    /// Empty = system monospaced font (SF Mono).
    var fontName = ""
    /// Filters the picker without changing the active font.
    var showMonospacedFontsOnly = true
    var fontSize: Double = 13
    var lineSpacing: Double = 1.3
    var useLigatures = false
    /// Snap full-width characters to exactly two half-width columns (aligned, but wider gaps).
    var fullWidthGrid = false
    var tabWidth = 4
    var softTabs = false
    var wrapLines = false
    var autoIndent = true
    /// Typing an opening bracket or a quote also inserts its partner.
    var autoPairs = false
    /// Mark the bracket at the caret and its partner, and the other places of a selected word.
    var highlightBrackets = true
    var highlightSameWord = true
    var trimOnSave = false
    var finalNewlineOnSave = false
    var markdownOpenInPreview = false
    var showLineNumbers = true
    var highlightCurrentLine = true
    var invisibles = InvisibleSettings()
    var showPageGuide = false
    var pageGuideColumn = 80
    var caretBlink = true
    var caretWidth: Double = 2
    var lightTheme = "Paper"
    var darkTheme = "Midnight"
    var appearance = AppearanceMode.system
    var showStatusBar = true
    var openInTabs = true
    var defaultEncoding = TextEncoding.utf8
    var defaultLineEnding = LineEnding.lf
    /// Above this size (MB) syntax highlighting and wrapping start disabled.
    var largeFileThresholdMB = 64
    var scrollPastEnd = true
    var alwaysShowScrollBars = true
    var showMinimap = false
    var showRuler = true
    var languageOverrides: [String: LanguageOverride] = [
        "Makefile": LanguageOverride(tabWidth: 8, softTabs: false),
        "YAML": LanguageOverride(tabWidth: 2, softTabs: true),
        "Python": LanguageOverride(tabWidth: 4, softTabs: true),
        "Markdown": LanguageOverride(wrapLines: true),
    ]

    func font() -> NSFont {
        let size = CGFloat(fontSize)
        if !fontName.isEmpty, let f = NSFont(name: fontName, size: size) { return f }
        return NSFont.monospacedSystemFont(ofSize: size, weight: .regular)
    }

    func tabWidth(for language: String?) -> Int { language.flatMap { languageOverrides[$0]?.tabWidth } ?? tabWidth }
    func softTabs(for language: String?) -> Bool { language.flatMap { languageOverrides[$0]?.softTabs } ?? softTabs }
    func wrapLines(for language: String?) -> Bool { language.flatMap { languageOverrides[$0]?.wrapLines } ?? wrapLines }

    static func decodeMerging(_ data: Data) -> AppSettings? {
        guard let defaults = try? JSONEncoder().encode(AppSettings()),
              var base = try? JSONSerialization.jsonObject(with: defaults) as? [String: Any],
              let user = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return nil }
        for (k, v) in user {
            if let sub = v as? [String: Any], var b = base[k] as? [String: Any], k != "languageOverrides" {
                for (k2, v2) in sub { b[k2] = v2 }
                base[k] = b
            } else {
                base[k] = v
            }
        }
        guard let merged = try? JSONSerialization.data(withJSONObject: base) else { return nil }
        return try? JSONDecoder().decode(AppSettings.self, from: merged)
    }
}

extension Notification.Name {
    static let settingsChanged = Notification.Name("LightWriteSettingsChanged")
}

/// Loads/saves settings.json and user themes/syntaxes, and watches the settings file for edits.
final class SettingsStore {
    static let shared = SettingsStore()

    private(set) var settings = AppSettings()
    private(set) var themes: [Theme] = Theme.builtins
    private var watcher: DispatchSourceFileSystemObject?
    private var lastWritten: Data?

    let supportURL: URL = {
        if let dir = ProcessInfo.processInfo.environment["LIGHTWRITE_SUPPORT_DIR"] { return URL(fileURLWithPath: dir, isDirectory: true) }
        let base = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
        return base.appendingPathComponent("LightWrite", isDirectory: true)
    }()
    var settingsURL: URL { supportURL.appendingPathComponent("settings.json") }
    var themesURL: URL { supportURL.appendingPathComponent("Themes", isDirectory: true) }
    var syntaxesURL: URL { supportURL.appendingPathComponent("Syntaxes", isDirectory: true) }

    private init() {
        let fm = FileManager.default
        try? fm.createDirectory(at: themesURL, withIntermediateDirectories: true)
        try? fm.createDirectory(at: syntaxesURL, withIntermediateDirectories: true)
        if let data = try? Data(contentsOf: settingsURL), let s = AppSettings.decodeMerging(data) {
            settings = s
        } else {
            save()
        }
        loadUserThemes()
        loadUserSyntaxes()
        watch()
    }

    func update(_ change: (inout AppSettings) -> Void) {
        var s = settings
        change(&s)
        guard s != settings else { return }
        settings = s
        save()
        NotificationCenter.default.post(name: .settingsChanged, object: nil)
    }

    private func save() {
        let enc = JSONEncoder()
        enc.outputFormatting = [.prettyPrinted, .sortedKeys]
        guard let data = try? enc.encode(settings) else { return }
        lastWritten = data
        try? data.write(to: settingsURL, options: .atomic)
    }

    private func watch() {
        watcher?.cancel()
        let fd = open(supportURL.path, O_EVTONLY)
        guard fd >= 0 else { return }
        let src = DispatchSource.makeFileSystemObjectSource(fileDescriptor: fd, eventMask: [.write, .rename], queue: .main)
        src.setEventHandler { [weak self] in self?.reloadFromDisk() }
        src.setCancelHandler { close(fd) }
        src.resume()
        watcher = src
    }

    private func reloadFromDisk() {
        guard let data = try? Data(contentsOf: settingsURL), data != lastWritten,
              let s = AppSettings.decodeMerging(data), s != settings else { return }
        settings = s
        NotificationCenter.default.post(name: .settingsChanged, object: nil)
    }

    func loadUserThemes() {
        var all = Theme.builtins
        let files = (try? FileManager.default.contentsOfDirectory(at: themesURL, includingPropertiesForKeys: nil)) ?? []
        for url in files where url.pathExtension == "json" {
            if let data = try? Data(contentsOf: url), let t = try? JSONDecoder().decode(Theme.self, from: data) {
                all.removeAll { $0.name == t.name }
                all.append(t)
            }
        }
        themes = all
    }

    func loadUserSyntaxes() {
        let files = (try? FileManager.default.contentsOfDirectory(at: syntaxesURL, includingPropertiesForKeys: nil)) ?? []
        var defs: [LanguageDefinition] = []
        for url in files where url.pathExtension == "json" {
            if let data = try? Data(contentsOf: url), let d = try? JSONDecoder().decode(LanguageDefinition.self, from: data) {
                defs.append(d)
            }
        }
        LanguageRegistry.register(defs)
    }

    /// Theme for the given appearance.
    func theme(dark: Bool) -> Theme {
        let name = dark ? settings.darkTheme : settings.lightTheme
        return themes.first { $0.name == name } ?? (dark ? Theme.builtins[1] : Theme.builtins[0])
    }

    func writeSampleThemeIfNeeded() -> URL {
        let url = themesURL.appendingPathComponent("MyTheme.json")
        if !FileManager.default.fileExists(atPath: url.path) {
            var t = Theme.builtins[1]
            t.name = "My Theme"
            let enc = JSONEncoder()
            enc.outputFormatting = [.prettyPrinted, .sortedKeys]
            try? enc.encode(t).write(to: url)
        }
        return url
    }
}
