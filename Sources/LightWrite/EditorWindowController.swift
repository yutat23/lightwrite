import AppKit
import LightWriteCore

/// Font metrics and width table shared by all editors (rebuilt when font settings change).
final class EditorResources {
    static let shared = EditorResources()
    private(set) var metrics: FontMetrics
    private(set) var widths: CellWidthTable
    private var key = ""

    private init() {
        let s = SettingsStore.shared.settings
        metrics = FontMetrics(font: s.font(), lineSpacing: s.lineSpacing)
        widths = CellWidthTable(metrics: metrics, fullWidthGrid: s.fullWidthGrid)
        key = "\(s.fontName)|\(s.fontSize)|\(s.lineSpacing)|\(s.fullWidthGrid)"
    }

    func refresh() {
        let s = SettingsStore.shared.settings
        let k = "\(s.fontName)|\(s.fontSize)|\(s.lineSpacing)|\(s.fullWidthGrid)"
        guard k != key else { return }
        key = k
        let old = metrics
        metrics = FontMetrics(font: s.font(), lineSpacing: s.lineSpacing)
        widths = CellWidthTable(metrics: metrics, fullWidthGrid: s.fullWidthGrid)
        _ = old
    }
}

final class EditorWindowController: NSWindowController, NSWindowDelegate, EditorViewDelegate, NSToolbarDelegate, NSMenuItemValidation {
    let editor: EditorView
    let scrollView: EditorScrollView
    let findBar: FindBar
    let statusBar: StatusBar
    let minimap: MinimapView
    let ruler: RulerView
    private var findBarHeight: NSLayoutConstraint!
    private var statusHeight: NSLayoutConstraint!
    private var minimapWidth: NSLayoutConstraint!
    private var rulerHeight: NSLayoutConstraint!
    private var scrollerObserver: Any?
    private var findController: FindController?
    private var settingsObserver: Any?
    private var scrollObserver: Any?
    private var appearanceObservation: NSKeyValueObservation?
    private var lastAppDark: Bool?

    var doc: Document? { document as? Document }

    init(document: Document) {
        let res = EditorResources.shared
        editor = EditorView(model: document.model, metrics: res.metrics, widths: res.widths)
        scrollView = EditorScrollView(frame: .zero)
        findBar = FindBar()
        statusBar = StatusBar()
        minimap = MinimapView()
        ruler = RulerView()
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 960, height: 680),
                              styleMask: [.titled, .closable, .miniaturizable, .resizable],
                              backing: .buffered, defer: false)
        window.minSize = NSSize(width: 420, height: 240)
        window.tabbingIdentifier = "LightWriteEditor"
        window.tabbingMode = SettingsStore.shared.settings.openInTabs ? .preferred : .automatic
        window.toolbarStyle = .unifiedCompact
        window.titlebarSeparatorStyle = .line
        super.init(window: window)
        window.delegate = self
        shouldCascadeWindows = true
        setupContent()
        setupToolbar()
        editor.delegate = self
        findController = FindController(editor: editor, bar: findBar, window: self)
        findBar.controller = findController
        statusBar.windowController = self
        minimap.editor = editor
        ruler.editor = editor
        scrollerObserver = NotificationCenter.default.addObserver(forName: NSScroller.preferredScrollerStyleDidChangeNotification, object: nil, queue: .main) { [weak self] _ in
            self?.applyScrollerStyle()
        }

        settingsObserver = NotificationCenter.default.addObserver(forName: .settingsChanged, object: nil, queue: .main) { [weak self] _ in
            self?.applySettings()
        }
        appearanceObservation = NSApp.observe(\.effectiveAppearance) { [weak self] _, _ in
            DispatchQueue.main.async {
                guard let self else { return }
                // Only react to a real light/dark switch (KVO also fires on no-op changes).
                let dark = NSApp.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
                if dark != self.lastAppDark { self.applySettings() }
            }
        }
        scrollObserver = NotificationCenter.default.addObserver(forName: NSView.boundsDidChangeNotification, object: scrollView.contentView, queue: .main) { [weak self] _ in
            self?.editor.scrollDidChange()
            self?.minimap.needsDisplay = true
            self?.ruler.needsDisplay = true
        }
        window.center()
    }

    override var document: AnyObject? {
        didSet { if document != nil { documentDidLoad() } }
    }

    required init?(coder: NSCoder) { fatalError() }

    deinit {
        if let o = settingsObserver { NotificationCenter.default.removeObserver(o) }
        if let o = scrollObserver { NotificationCenter.default.removeObserver(o) }
        if let o = scrollerObserver { NotificationCenter.default.removeObserver(o) }
    }

    private func setupContent() {
        guard let content = window?.contentView else { return }
        scrollView.install(editor)
        scrollView.wantsLayer = true
        scrollView.layer?.masksToBounds = true
        minimapWidth = minimap.widthAnchor.constraint(equalToConstant: 0)
        rulerHeight = ruler.heightAnchor.constraint(equalToConstant: 0)
        for v in [ruler, scrollView, minimap, statusBar, findBar] as [NSView] {
            v.translatesAutoresizingMaskIntoConstraints = false
            content.addSubview(v)
        }
        findBarHeight = findBar.heightAnchor.constraint(equalToConstant: 0)
        statusHeight = statusBar.heightAnchor.constraint(equalToConstant: StatusBar.height)
        NSLayoutConstraint.activate([
            findBar.topAnchor.constraint(equalTo: content.safeAreaLayoutGuide.topAnchor),
            findBar.leadingAnchor.constraint(equalTo: content.leadingAnchor),
            findBar.trailingAnchor.constraint(equalTo: content.trailingAnchor),
            findBarHeight,
            ruler.topAnchor.constraint(equalTo: findBar.bottomAnchor),
            ruler.leadingAnchor.constraint(equalTo: content.leadingAnchor),
            ruler.trailingAnchor.constraint(equalTo: scrollView.trailingAnchor),
            rulerHeight,
            scrollView.topAnchor.constraint(equalTo: ruler.bottomAnchor),
            scrollView.leadingAnchor.constraint(equalTo: content.leadingAnchor),
            scrollView.trailingAnchor.constraint(equalTo: minimap.leadingAnchor),
            minimap.trailingAnchor.constraint(equalTo: content.trailingAnchor),
            minimap.topAnchor.constraint(equalTo: scrollView.topAnchor),
            minimap.bottomAnchor.constraint(equalTo: scrollView.bottomAnchor),
            minimapWidth,
            scrollView.bottomAnchor.constraint(equalTo: statusBar.topAnchor),
            statusBar.leadingAnchor.constraint(equalTo: content.leadingAnchor),
            statusBar.trailingAnchor.constraint(equalTo: content.trailingAnchor),
            statusBar.bottomAnchor.constraint(equalTo: content.bottomAnchor),
            statusHeight,
        ])
        findBar.isHidden = true
    }

    // MARK: Document

    func documentDidLoad() {
        guard let doc else { return }
        editor.findMatches = []
        languageDidChange()
        let s = SettingsStore.shared.settings
        editor.wrapEnabled = doc.isLarge ? false : s.wrapLines(for: doc.languageName)
        applySettings()
        editor.setSelections([Selection(0)])
        editor.scroll(to: .zero)
        updateStatus()
        if doc.invalidSequences > 0 {
            statusBar.flash("⚠︎ \(doc.encoding.displayName) として解釈できないバイトが \(doc.invalidSequences) 箇所あります")
        } else if doc.mixedLineEndings {
            statusBar.flash("改行コードが混在しています。保存時に \(doc.lineEnding.displayName) に統一されます")
        } else if doc.isLarge {
            statusBar.flash("大きなファイルのため、シンタックスハイライトと折り返しを無効にしました")
        }
    }

    func languageDidChange() {
        guard let doc else { return }
        editor.languageName = doc.languageName
        if doc.isLarge || doc.languageName == nil {
            editor.highlighter = nil
        } else if let lang = LanguageRegistry.language(named: doc.languageName!) {
            editor.highlighter = SyntaxHighlighter(language: lang)
        }
        editor.softTabs = SettingsStore.shared.settings.softTabs(for: doc.languageName)
        if editor.layout.params.tabWidth != SettingsStore.shared.settings.tabWidth(for: doc.languageName) {
            editor.applyLayoutParams()
        }
        updateStatus()
    }

    func setLanguage(_ name: String?) {
        doc?.languageName = name
        languageDidChange()
    }

    func applySettings() {
        let s = SettingsStore.shared.settings
        EditorResources.shared.refresh()
        let res = EditorResources.shared
        // NSApp.appearance is set by AppDelegate. The light/dark choice follows the app;
        // the window itself then takes the theme's look.
        let dark = NSApp.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
        lastAppDark = dark
        editor.apply(settings: s, metrics: res.metrics, widths: res.widths, dark: dark)
        statusHeight.constant = s.showStatusBar ? StatusBar.height : 0
        statusBar.isHidden = !s.showStatusBar
        minimapWidth.constant = s.showMinimap ? MinimapView.width : 0
        minimap.isHidden = !s.showMinimap
        minimap.invalidateAll()
        rulerHeight.constant = s.showRuler ? RulerView.height : 0
        ruler.isHidden = !s.showRuler
        ruler.needsDisplay = true
        applyScrollerStyle()
        applyThemeToWindow(editor.theme)
        window?.invalidateCursorRects(for: editor)
    }

    /// Colors the title bar, toolbar, find bar and status bar with the editor theme.
    private func applyThemeToWindow(_ theme: Theme) {
        guard let window else { return }
        let appearance = NSAppearance(named: theme.isDark ? .darkAqua : .aqua)
        if window.appearance?.name != appearance?.name { window.appearance = appearance }
        let bg = theme.color(theme.background)
        let chrome = theme.color(theme.gutterBackground)
        window.titlebarAppearsTransparent = true
        window.backgroundColor = chrome
        scrollView.backgroundColor = bg
        findBar.apply(theme: theme)
        statusBar.apply(theme: theme)
    }

    // MARK: EditorViewDelegate

    func editorDidChangeText(_ editor: EditorView, change: TextChange) {
        doc?.updateDirtyState()
        findBar.controller?.textDidChange()
        minimap.invalidate(from: change.firstLine)
    }

    func editorDidChangeSelection(_ editor: EditorView) {
        updateStatus()
    }

    func updateStatus() {
        guard let doc else { return }
        statusBar.update(editor: editor, document: doc)
        ruler.needsDisplay = true
    }

    // MARK: Window

    override func windowTitle(forDocumentDisplayName displayName: String) -> String { displayName }

    func windowDidBecomeKey(_ notification: Notification) {
        editor.needsDisplay = true
        editor.restartBlink()
    }

    func windowDidResignKey(_ notification: Notification) {
        editor.needsDisplay = true
    }

    override func windowDidLoad() {
        super.windowDidLoad()
        window?.makeFirstResponder(editor)
    }

    override func showWindow(_ sender: Any?) {
        super.showWindow(sender)
        window?.makeFirstResponder(editor)
    }

    func setFindBarVisible(_ visible: Bool, height: CGFloat) {
        findBar.isHidden = !visible
        findBarHeight.constant = visible ? height : 0
    }

    // MARK: Actions (responder chain)

    @objc func showFind(_ sender: Any?) { findBar.controller?.show(replace: false) }
    @objc func showReplace(_ sender: Any?) { findBar.controller?.show(replace: true) }
    @objc func findNextMatch(_ sender: Any?) { findBar.controller?.findNext(backwards: false) }
    @objc func findPreviousMatch(_ sender: Any?) { findBar.controller?.findNext(backwards: true) }
    @objc func useSelectionForFind(_ sender: Any?) { findBar.controller?.useSelection() }
    @objc func replaceAllMatches(_ sender: Any?) { findBar.controller?.replaceAll() }

    override func cancelOperation(_ sender: Any?) {
        if !findBar.isHidden { findBar.controller?.hide() }
    }

    @objc func goToLine(_ sender: Any?) {
        guard let window else { return }
        let alert = NSAlert()
        alert.messageText = "指定行へ移動"
        alert.informativeText = "行番号（1〜\(editor.model.table.lineCount)）を入力してください。「行:桁」の形式も使えます。"
        let field = NSTextField(frame: NSRect(x: 0, y: 0, width: 220, height: 24))
        let current = editor.model.table.line(at: editor.model.selections.last?.head ?? 0) + 1
        field.placeholderString = "\(current)"
        alert.accessoryView = field
        alert.addButton(withTitle: "移動")
        alert.addButton(withTitle: "キャンセル")
        alert.window.initialFirstResponder = field
        alert.beginSheetModal(for: window) { [weak self] resp in
            guard resp == .alertFirstButtonReturn, let self else { return }
            let parts = field.stringValue.split(separator: ":").compactMap { Int($0.trimmingCharacters(in: .whitespaces)) }
            guard let line = parts.first else { return }
            self.goTo(line: line, column: parts.count > 1 ? parts[1] : nil)
        }
    }

    /// Moves the caret to a 1-based line and (character) column.
    func goTo(line: Int, column: Int? = nil, length: Int = 0) {
        let t = editor.model.table
        let l = max(0, min(t.lineFeeds, line - 1))
        var off = t.lineStart(l)
        if let column, column > 1 {
            let u = t.utf16Offset(at: off) + column - 1
            off = min(t.lineEnd(l), t.offset(atUTF16: u))
        }
        var end = off
        if length > 0 { end = min(t.lineEnd(l), t.offset(atUTF16: t.utf16Offset(at: off) + length)) }
        editor.setSelections([Selection(anchor: off, head: end)], scroll: false)
        editor.scrollToVisible(off, center: true)
        window?.makeFirstResponder(editor)
    }

    @objc func toggleWrap(_ sender: Any?) {
        editor.wrapEnabled.toggle()
        editor.scrollToCaret()
        updateStatus()
    }

    @objc func toggleInvisibles(_ sender: Any?) {
        SettingsStore.shared.update { s in
            let on = s.invisibles.tabs || s.invisibles.spaces || s.invisibles.newlines
            s.invisibles = on ? InvisibleSettings(tabs: false, spaces: false, fullwidthSpaces: false, newlines: false, endOfFile: false)
                : InvisibleSettings(tabs: true, spaces: true, fullwidthSpaces: true, newlines: true, endOfFile: true)
        }
    }

    @objc func toggleLineNumbers(_ sender: Any?) { SettingsStore.shared.update { $0.showLineNumbers.toggle() } }
    @objc func toggleStatusBar(_ sender: Any?) { SettingsStore.shared.update { $0.showStatusBar.toggle() } }
    @objc func toggleMinimap(_ sender: Any?) { SettingsStore.shared.update { $0.showMinimap.toggle() } }
    @objc func toggleRuler(_ sender: Any?) { SettingsStore.shared.update { $0.showRuler.toggle() } }

    /// Always-visible (legacy) scroll bars or the system overlay style. Re-applied when the system preference changes.
    func applyScrollerStyle() {
        let always = SettingsStore.shared.settings.alwaysShowScrollBars
        scrollView.scrollerStyle = always ? .legacy : NSScroller.preferredScrollerStyle
        scrollView.autohidesScrollers = !always
        scrollView.tile()
    }

    @objc func showGrepForDocument(_ sender: Any?) {
        let folder = doc?.fileURL?.deletingLastPathComponent()
        let sel = editor.model.selections.last.map { editor.model.table.string(in: $0.range) } ?? ""
        GrepWindowController.shared.show(folder: folder, pattern: sel.contains("\n") ? nil : sel)
    }

    @objc func reopenWithEncoding(_ sender: NSMenuItem) {
        guard let raw = sender.representedObject as? String, let enc = TextEncoding(rawValue: raw) else { return }
        doc?.reopen(with: enc)
    }

    @objc func selectLanguage(_ sender: NSMenuItem) {
        setLanguage(sender.representedObject as? String)
    }

    func validateMenuItem(_ item: NSMenuItem) -> Bool {
        switch item.action {
        case #selector(toggleWrap(_:)): item.state = editor.wrapEnabled ? .on : .off
        case #selector(toggleLineNumbers(_:)): item.state = SettingsStore.shared.settings.showLineNumbers ? .on : .off
        case #selector(toggleStatusBar(_:)): item.state = SettingsStore.shared.settings.showStatusBar ? .on : .off
        case #selector(toggleMinimap(_:)): item.state = SettingsStore.shared.settings.showMinimap ? .on : .off
        case #selector(toggleRuler(_:)): item.state = SettingsStore.shared.settings.showRuler ? .on : .off
        case #selector(toggleInvisibles(_:)):
            let i = SettingsStore.shared.settings.invisibles
            item.state = i.tabs || i.spaces || i.newlines ? .on : .off
        case #selector(selectLanguage(_:)): item.state = (item.representedObject as? String) == doc?.languageName ? .on : .off
        case #selector(reopenWithEncoding(_:)): return doc?.fileURL != nil
        case #selector(findNextMatch(_:)), #selector(findPreviousMatch(_:)): return !(findBar.controller?.query.isEmpty ?? true)
        default: break
        }
        return true
    }

    // MARK: Toolbar

    private func setupToolbar() {
        let tb = NSToolbar(identifier: "LightWriteToolbar")
        tb.delegate = self
        tb.displayMode = .iconOnly
        tb.allowsUserCustomization = true
        tb.autosavesConfiguration = true
        window?.toolbar = tb
    }

    private static let items: [(String, String, String, Selector)] = [
        ("find", "検索", "magnifyingglass", #selector(showFind(_:))),
        ("replace", "置換", "arrow.left.arrow.right", #selector(showReplace(_:))),
        ("grep", "Grep", "doc.text.magnifyingglass", #selector(showGrepForDocument(_:))),
        ("wrap", "折り返し", "text.append", #selector(toggleWrap(_:))),
        ("invisibles", "不可視文字", "paragraphsign", #selector(toggleInvisibles(_:))),
        ("goto", "行へ移動", "arrow.down.to.line", #selector(goToLine(_:))),
    ]

    func toolbarDefaultItemIdentifiers(_ toolbar: NSToolbar) -> [NSToolbarItem.Identifier] {
        [.flexibleSpace, .init("wrap"), .init("invisibles"), .init("grep"), .init("find")]
    }

    func toolbarAllowedItemIdentifiers(_ toolbar: NSToolbar) -> [NSToolbarItem.Identifier] {
        EditorWindowController.items.map { .init($0.0) } + [.flexibleSpace, .space]
    }

    func toolbar(_ toolbar: NSToolbar, itemForItemIdentifier id: NSToolbarItem.Identifier, willBeInsertedIntoToolbar flag: Bool) -> NSToolbarItem? {
        guard let def = EditorWindowController.items.first(where: { $0.0 == id.rawValue }) else { return nil }
        let item = NSToolbarItem(itemIdentifier: id)
        item.label = def.1
        item.paletteLabel = def.1
        item.toolTip = def.1
        item.image = NSImage(systemSymbolName: def.2, accessibilityDescription: def.1)
        item.action = def.3
        item.target = self
        item.isBordered = true
        return item
    }
}

