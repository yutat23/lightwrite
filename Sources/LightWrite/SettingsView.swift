import AppKit
import LightWriteCore
import SwiftUI

/// Enumerate only while the preferences UI is in use. The saved name identifies
/// a face (e.g. NijiType-Bold), while the picker lists families (Niji Type).
struct FontFamilies {
    let all: [String]
    let monospaced: [String]

    init() {
        let manager = NSFontManager.shared
        all = manager.availableFontFamilies.sorted { $0.localizedStandardCompare($1) == .orderedAscending }
        monospaced = all.filter { family in
            guard let font = Self.face(for: family) else { return false }
            // Some coding fonts with fixed ASCII widths lack the fixed-pitch flag.
            return font.isFixedPitch || family.contains("Mono") || family.contains("Code") || family.contains("等幅")
        }
    }

    static func face(for family: String) -> NSFont? {
        NSFontManager.shared.font(withFamily: family, traits: [], weight: 5, size: 13)
            ?? NSFontManager.shared.availableMembers(ofFontFamily: family)?.first.flatMap {
                guard let name = $0.first as? String else { return nil }
                return NSFont(name: name, size: 13)
            }
    }
}

final class SettingsModel: ObservableObject {
    @Published var s: AppSettings {
        didSet { if s != SettingsStore.shared.settings { SettingsStore.shared.update { $0 = s } } }
    }
    @Published var themes: [Theme] = SettingsStore.shared.themes
    @Published var fonts = FontFamilies()
    private var observer: Any?

    init() {
        s = SettingsStore.shared.settings
        observer = NotificationCenter.default.addObserver(forName: .settingsChanged, object: nil, queue: .main) { [weak self] _ in
            guard let self else { return }
            if self.s != SettingsStore.shared.settings { self.s = SettingsStore.shared.settings }
        }
    }

    deinit {
        if let observer { NotificationCenter.default.removeObserver(observer) }
    }

    func reloadThemes() {
        SettingsStore.shared.loadUserThemes()
        themes = SettingsStore.shared.themes
        NotificationCenter.default.post(name: .settingsChanged, object: nil)
    }

    var fontFamily: String {
        get { s.fontName.isEmpty ? "" : (NSFont(name: s.fontName, size: 13)?.familyName ?? s.fontName) }
        set { s.fontName = newValue.isEmpty ? "" : (FontFamilies.face(for: newValue)?.fontName ?? newValue) }
    }

    var fontChoices: [String] {
        s.showMonospacedFontsOnly ? fonts.monospaced : fonts.all
    }
}

struct SettingsView: View {
    @StateObject private var model = SettingsModel()

    var body: some View {
        TabView {
            AppearancePane(model: model).tabItem { Label("外観", systemImage: "paintpalette") }
            EditorPane(model: model).tabItem { Label("エディタ", systemImage: "text.cursor") }
            FilesPane(model: model).tabItem { Label("ファイル", systemImage: "doc") }
            AdvancedPane(model: model).tabItem { Label("詳細", systemImage: "gearshape.2") }
        }
        .frame(width: 600, height: 620)
        .padding(.vertical, 8)
        .onReceive(NotificationCenter.default.publisher(for: NSFont.fontSetChangedNotification)) { _ in
            model.fonts = FontFamilies()
        }
    }
}

private struct AppearancePane: View {
    @ObservedObject var model: SettingsModel

    var body: some View {
        Form {
            Section {
                Picker("外観モード", selection: $model.s.appearance) {
                    Text("システムに合わせる").tag(AppearanceMode.system)
                    Text("ライト").tag(AppearanceMode.light)
                    Text("ダーク").tag(AppearanceMode.dark)
                }
                .pickerStyle(.segmented)
                Picker("ライト用テーマ", selection: $model.s.lightTheme) {
                    ForEach(model.themes.filter { !$0.isDark }, id: \.name) { Text($0.name).tag($0.name) }
                }
                Picker("ダーク用テーマ", selection: $model.s.darkTheme) {
                    ForEach(model.themes.filter { $0.isDark }, id: \.name) { Text($0.name).tag($0.name) }
                }
                ThemePreview(theme: SettingsStore.shared.theme(dark: NSApp.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua),
                             font: model.s.font(), lineSpacing: model.s.lineSpacing)
                    .id("\(model.s.lightTheme)\(model.s.darkTheme)\(model.s.fontName)\(model.s.fontSize)\(model.s.lineSpacing)\(model.s.appearance)")
            }
            Section("フォント") {
                Toggle("等幅フォントのみ表示", isOn: $model.s.showMonospacedFontsOnly)
                    .toggleStyle(.checkbox)
                    .help("オフにするとすべてのフォントを選べます。プロポーショナルフォントでは文字ごとの幅で表示します")
                Picker("フォント", selection: $model.fontFamily) {
                    Text("SF Mono（システム等幅）").tag("")
                    let current = model.fontFamily
                    if !current.isEmpty && !model.fontChoices.contains(current) {
                        Text("\(current)（使用中）").tag(current)
                    }
                    Divider()
                    ForEach(model.fontChoices, id: \.self) { Text($0).tag($0) }
                }
                HStack {
                    Text("サイズ")
                    Spacer()
                    TextField("", value: $model.s.fontSize, format: .number).frame(width: 50).multilineTextAlignment(.trailing)
                    Stepper("", value: $model.s.fontSize, in: 8...48, step: 1).labelsHidden()
                }
                HStack {
                    Text("行間")
                    Slider(value: $model.s.lineSpacing, in: 1.0...2.0, step: 0.05)
                    Text(String(format: "%.2f", model.s.lineSpacing)).monospacedDigit().frame(width: 40)
                }
                Toggle("リガチャを使う", isOn: $model.s.useLigatures)
                Toggle("全角文字を半角2文字分の幅にそろえる", isOn: $model.s.fullWidthGrid)
                    .help("オンにすると桁がそろいますが、等幅でない日本語フォントでは文字の間隔が広がります")
            }
        }
        .formStyle(.grouped)
    }
}

private struct ThemePreview: View {
    let theme: Theme
    let font: NSFont
    let lineSpacing: Double

    var body: some View {
        let f = Font(font as CTFont)
        let c = { (t: TokenType) in Color(nsColor: theme.tokenColor(t) ?? theme.color(theme.foreground)) }
        let fg = Color(nsColor: theme.color(theme.foreground))
        VStack(alignment: .leading, spacing: CGFloat(lineSpacing - 1) * font.pointSize) {
            (Text("// 日本語のコメント").foregroundColor(c(.comment)))
            (Text("func ").foregroundColor(c(.keyword)) + Text("greet").foregroundColor(c(.function)) + Text("(name: ").foregroundColor(fg)
                + Text("String").foregroundColor(c(.type)) + Text(") {").foregroundColor(fg))
            (Text("    let ").foregroundColor(c(.keyword)) + Text("n = ").foregroundColor(fg) + Text("42").foregroundColor(c(.number)))
            (Text("    print(").foregroundColor(fg) + Text(verbatim: "\"こんにちは、\\(name)\"").foregroundColor(c(.string)) + Text(")").foregroundColor(fg))
            Text("}").foregroundColor(fg)
        }
        .font(f)
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(10)
        .background(RoundedRectangle(cornerRadius: 6).fill(Color(nsColor: theme.color(theme.background))))
        .overlay(RoundedRectangle(cornerRadius: 6).stroke(Color(nsColor: theme.color(theme.gutterBorder))))
    }
}

private struct EditorPane: View {
    @ObservedObject var model: SettingsModel

    var body: some View {
        Form {
            Section("インデント") {
                Stepper("タブ幅: \(model.s.tabWidth)", value: $model.s.tabWidth, in: 1...16)
                Toggle("タブの代わりにスペースを入力", isOn: $model.s.softTabs)
                Toggle("自動インデント", isOn: $model.s.autoIndent)
                Toggle("括弧と引用符を対で入力", isOn: $model.s.autoPairs)
            }
            Section("表示") {
                Toggle("右端で折り返す", isOn: $model.s.wrapLines)
                Toggle("行番号を表示", isOn: $model.s.showLineNumbers)
                Toggle("ルーラを表示", isOn: $model.s.showRuler)
                Toggle("カーソル行を強調", isOn: $model.s.highlightCurrentLine)
                Toggle("対応する括弧を強調", isOn: $model.s.highlightBrackets)
                Toggle("選択した単語と同じ語を強調", isOn: $model.s.highlightSameWord)
                HStack {
                    Toggle("ページガイドを表示", isOn: $model.s.showPageGuide)
                    Spacer()
                    Stepper("\(model.s.pageGuideColumn) 桁", value: $model.s.pageGuideColumn, in: 20...400, step: 10)
                        .disabled(!model.s.showPageGuide)
                }
                Toggle("最終行より下までスクロール", isOn: $model.s.scrollPastEnd)
                Toggle("スクロールバーを常に表示", isOn: $model.s.alwaysShowScrollBars)
                Toggle("ミニマップを表示", isOn: $model.s.showMinimap)
                Toggle("カーソルを点滅", isOn: $model.s.caretBlink)
                Picker("カーソルの太さ", selection: $model.s.caretWidth) {
                    Text("細い").tag(1.0); Text("標準").tag(2.0); Text("太い").tag(3.0)
                }
            }
            Section("不可視文字") {
                Toggle("タブ", isOn: $model.s.invisibles.tabs)
                Toggle("半角スペース", isOn: $model.s.invisibles.spaces)
                Toggle("全角スペース", isOn: $model.s.invisibles.fullwidthSpaces)
                Toggle("改行", isOn: $model.s.invisibles.newlines)
                Toggle("[EOF]", isOn: $model.s.invisibles.endOfFile)
            }
        }
        .formStyle(.grouped)
    }
}

private struct FilesPane: View {
    @ObservedObject var model: SettingsModel

    var body: some View {
        Form {
            Section("新規書類") {
                Picker("文字コード", selection: $model.s.defaultEncoding) {
                    ForEach(TextEncoding.allCases, id: \.self) { Text($0.displayName).tag($0) }
                }
                Picker("改行コード", selection: $model.s.defaultLineEnding) {
                    ForEach(LineEnding.allCases, id: \.self) { Text($0.displayName).tag($0) }
                }
            }
            Section("保存時") {
                Toggle("行末の空白を削除（Markdown 以外）", isOn: $model.s.trimOnSave)
                Toggle("最終行の終わりに改行を付ける", isOn: $model.s.finalNewlineOnSave)
            }
            Section("ウインドウ") {
                Toggle("書類をタブで開く", isOn: $model.s.openInTabs)
                Toggle("ステータスバーを表示", isOn: $model.s.showStatusBar)
            }
            Section {
                Stepper("大きなファイルの基準: \(model.s.largeFileThresholdMB) MB", value: $model.s.largeFileThresholdMB, in: 1...2048, step: 16)
            } footer: {
                Text("これより大きなファイルは、軽快さを保つためシンタックスハイライトと折り返しをオフにして開きます。")
                    .font(.caption).foregroundStyle(.secondary)
            }
        }
        .formStyle(.grouped)
    }
}

private struct AdvancedPane: View {
    @ObservedObject var model: SettingsModel

    var body: some View {
        Form {
            Section {
                Button("settings.json を開く") {
                    NSDocumentController.shared.openDocument(withContentsOf: SettingsStore.shared.settingsURL, display: true) { _, _, _ in }
                }
                Text("すべての設定は JSON で編集でき、保存すると即座に反映されます。言語ごとの設定（languageOverrides）もここで変更できます。")
                    .font(.caption).foregroundStyle(.secondary)
            }
            Section("テーマ") {
                HStack {
                    Button("テーマフォルダを開く") { NSWorkspace.shared.open(SettingsStore.shared.themesURL) }
                    Button("サンプルテーマを作成") {
                        let url = SettingsStore.shared.writeSampleThemeIfNeeded()
                        model.reloadThemes()
                        NSDocumentController.shared.openDocument(withContentsOf: url, display: true) { _, _, _ in }
                    }
                    Button("再読み込み") { model.reloadThemes() }
                }
            }
            Section("シンタックス定義") {
                HStack {
                    Button("シンタックスフォルダを開く") { NSWorkspace.shared.open(SettingsStore.shared.syntaxesURL) }
                    Button("再読み込み") { SettingsStore.shared.loadUserSyntaxes() }
                }
                Text("JSON で言語定義（spans / keywords / patterns）を追加できます。同名の定義は組み込みを上書きします。")
                    .font(.caption).foregroundStyle(.secondary)
            }
            Section {
                Button("すべての設定を初期値に戻す") { model.s = AppSettings() }
            }
        }
        .formStyle(.grouped)
    }
}

final class SettingsWindowController: NSWindowController {
    static let shared = SettingsWindowController()

    private init() {
        let host = NSHostingController(rootView: SettingsView())
        let window = NSWindow(contentViewController: host)
        window.title = "設定"
        window.styleMask = [.titled, .closable]
        window.setFrameAutosaveName("SettingsWindow")
        super.init(window: window)
    }

    required init?(coder: NSCoder) { fatalError() }
}
