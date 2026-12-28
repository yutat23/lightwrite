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
    /// The focused pane owns the shared selection and drives find, the ruler and the minimap.
    private(set) var editor: EditorView
    private let split = NSSplitView()
    private let source = NSView()
    private let workspace = NSSplitView()
    private let markdownBar = NSView()
    private var markdownHeight: NSLayoutConstraint!
    private(set) var markdown: MarkdownController?
    private var suspendedSplit: (inactive: EditorScrollView, divider: CGFloat, origin: NSPoint)?
    private var secondScrollView: EditorScrollView?
    private var secondScrollObserver: Any?
    let diskWatch = DocumentWatch()
    var panes: [EditorView] { [scrollView.editor, secondScrollView?.editor].compactMap { $0 } }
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
    private(set) var fullScreenExit: NSTitlebarAccessoryViewController?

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
        document.model.onChange = { [weak self] change in
            guard let self else { return }
            if self.secondScrollView != nil {
                for pane in self.panes where pane !== self.editor { pane.textDidChange(change) }
            }
            self.editor.textDidChange(change)
        }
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
        scrollObserver = observeScroll(scrollView)
        window.center()
    }

    override var document: AnyObject? {
        didSet { if document != nil { documentDidLoad() } }
    }

    required init?(coder: NSCoder) { fatalError() }

    deinit {
        if let o = settingsObserver { NotificationCenter.default.removeObserver(o) }
        if let o = scrollObserver { NotificationCenter.default.removeObserver(o) }
        if let o = secondScrollObserver { NotificationCenter.default.removeObserver(o) }
        if let o = scrollerObserver { NotificationCenter.default.removeObserver(o) }
    }

    private func setupContent() {
        guard let content = window?.contentView else { return }
        split.isVertical = false
        split.dividerStyle = .thin
        workspace.dividerStyle = .thin
        workspace.addArrangedSubview(source)
        markdownHeight = markdownBar.heightAnchor.constraint(equalToConstant: 0)
        markdownBar.isHidden = true
        installPane(editor, in: scrollView)
        minimapWidth = minimap.widthAnchor.constraint(equalToConstant: 0)
        rulerHeight = ruler.heightAnchor.constraint(equalToConstant: 0)
        for v in [workspace, markdownBar, statusBar, findBar] as [NSView] {
            v.translatesAutoresizingMaskIntoConstraints = false
            content.addSubview(v)
        }
        for v in [ruler, split, minimap] as [NSView] {
            v.translatesAutoresizingMaskIntoConstraints = false
            source.addSubview(v)
        }
        findBarHeight = findBar.heightAnchor.constraint(equalToConstant: 0)
        statusHeight = statusBar.heightAnchor.constraint(equalToConstant: StatusBar.height)
        NSLayoutConstraint.activate([
            findBar.topAnchor.constraint(equalTo: content.safeAreaLayoutGuide.topAnchor),
            findBar.leadingAnchor.constraint(equalTo: content.leadingAnchor),
            findBar.trailingAnchor.constraint(equalTo: content.trailingAnchor),
            findBarHeight,
            markdownBar.topAnchor.constraint(equalTo: findBar.bottomAnchor),
            markdownBar.leadingAnchor.constraint(equalTo: content.leadingAnchor),
            markdownBar.trailingAnchor.constraint(equalTo: content.trailingAnchor),
            markdownHeight,
            workspace.topAnchor.constraint(equalTo: markdownBar.bottomAnchor),
            workspace.leadingAnchor.constraint(equalTo: content.leadingAnchor),
            workspace.trailingAnchor.constraint(equalTo: content.trailingAnchor),
            workspace.bottomAnchor.constraint(equalTo: statusBar.topAnchor),
            ruler.topAnchor.constraint(equalTo: source.topAnchor),
            ruler.leadingAnchor.constraint(equalTo: source.leadingAnchor),
            ruler.trailingAnchor.constraint(equalTo: split.trailingAnchor),
            rulerHeight,
            split.topAnchor.constraint(equalTo: ruler.bottomAnchor),
            split.leadingAnchor.constraint(equalTo: source.leadingAnchor),
            split.trailingAnchor.constraint(equalTo: minimap.leadingAnchor),
            minimap.trailingAnchor.constraint(equalTo: source.trailingAnchor),
            minimap.topAnchor.constraint(equalTo: split.topAnchor),
            minimap.bottomAnchor.constraint(equalTo: split.bottomAnchor),
            minimapWidth,
            split.bottomAnchor.constraint(equalTo: source.bottomAnchor),
            statusBar.leadingAnchor.constraint(equalTo: content.leadingAnchor),
            statusBar.trailingAnchor.constraint(equalTo: content.trailingAnchor),
            statusBar.bottomAnchor.constraint(equalTo: content.bottomAnchor),
            statusHeight,
        ])
        findBar.isHidden = true
    }

    private func installPane(_ pane: EditorView, in scroll: EditorScrollView) {
        scroll.install(pane)
        scroll.wantsLayer = true
        scroll.layer?.masksToBounds = true
        split.addArrangedSubview(scroll)
    }

    private func observeScroll(_ scroll: EditorScrollView) -> Any {
        NotificationCenter.default.addObserver(forName: NSView.boundsDidChangeNotification, object: scroll.contentView,
                                               queue: .main) { [weak self, weak scroll] _ in
            guard let self, let pane = scroll?.editor else { return }
            pane.scrollDidChange()
            if pane === self.editor {
                self.minimap.needsDisplay = true
                self.ruler.needsDisplay = true
                self.diskWatch.scrolled()
                self.markdown?.sourceMoved(scrolling: true)
            }
        }
    }

    @objc func toggleSplit(_ sender: Any?) {
        if let markdown, markdown.mode != .edit { markdown.show(.edit); return }
        editor.unmarkText()
        let origin = editor.scrollOrigin
        if let secondScrollView, let first = scrollView.editor {
            if let observer = secondScrollObserver { NotificationCenter.default.removeObserver(observer) }
            secondScrollObserver = nil
            editorDidFocus(first)
            secondScrollView.removeFromSuperview()
            self.secondScrollView = nil
            split.adjustSubviews()
            first.scroll(to: origin)
            window?.makeFirstResponder(first)
        } else {
            let res = EditorResources.shared
            let pane = EditorView(model: editor.model, metrics: res.metrics, widths: res.widths)
            pane.delegate = self
            let scroll = EditorScrollView(frame: scrollView.frame)
            secondScrollView = scroll
            installPane(pane, in: scroll)
            secondScrollObserver = observeScroll(scroll)
            languageDidChange()
            pane.wrapEnabled = editor.wrapEnabled
            applySettings()
            split.adjustSubviews()
            split.setPosition(split.bounds.height / 2, ofDividerAt: 0)
            pane.scroll(to: origin)
            window?.makeFirstResponder(pane)
        }
    }

    // MARK: Markdown

    @objc func markdownAction(_ sender: NSMenuItem) {
        if let command = sender.representedObject as? String { markdown?.performCommand(command) }
    }

    func displayMarkdown(_ mode: MarkdownMode, reader: MarkdownReader?) {
        let origin = editor.scrollOrigin
        if mode != .edit, let secondScrollView, suspendedSplit == nil {
            let inactive = scrollView.editor === editor ? secondScrollView : scrollView
            suspendedSplit = (inactive, scrollView.frame.height, inactive.editor?.scrollOrigin ?? .zero)
            inactive.removeFromSuperview()
            split.adjustSubviews()
        }
        if mode == .preview {
            if !findBar.isHidden { findController?.hide() }
            source.removeFromSuperview()
        } else if source.superview == nil { workspace.insertArrangedSubview(source, at: 0) }
        if mode == .edit {
            reader?.removeFromSuperview()
        } else if let reader, reader.superview == nil {
            workspace.addArrangedSubview(reader)
        }
        window?.contentView?.layoutSubtreeIfNeeded()
        arrangeMarkdown(reset: true)
        if mode == .edit, let saved = suspendedSplit {
            suspendedSplit = nil
            split.insertArrangedSubview(saved.inactive, at: saved.inactive === scrollView ? 0 : 1)
            split.adjustSubviews()
            split.setPosition(saved.divider, ofDividerAt: 0)
            saved.inactive.editor?.scroll(to: saved.origin)
        }
        if mode != .preview {
            editor.scroll(to: origin)
            window?.makeFirstResponder(editor)
        } else { markdown?.focusReader() }
    }

    func windowDidResize(_ notification: Notification) { arrangeMarkdown(reset: false) }

    private func arrangeMarkdown(reset: Bool) {
        guard workspace.arrangedSubviews.count == 2 else {
            if reset { workspace.adjustSubviews() }
            return
        }
        let wide = workspace.bounds.width >= 780
        guard reset || workspace.isVertical != wide else { return }
        workspace.isVertical = wide
        workspace.adjustSubviews()
        workspace.setPosition((wide ? workspace.bounds.width : workspace.bounds.height) / 2, ofDividerAt: 0)
    }

    // MARK: Document

    func documentDidLoad() {
        guard let doc else { return }
        languageDidChange(opening: true)
        let s = SettingsStore.shared.settings
        for pane in panes {
            pane.findMatches = []
            pane.rect = nil
            pane.clearMarked()
            pane.wrapEnabled = doc.isLarge ? false : s.wrapLines(for: doc.languageName)
            pane.scroll(to: .zero)
        }
        applySettings()
        editor.setSelections([Selection(0)])
        diskWatch.start(self)
        updateStatus()
        if doc.invalidSequences > 0 {
            statusBar.flash("⚠︎ \(doc.encoding.displayName) として解釈できないバイトが \(doc.invalidSequences) 箇所あります")
        } else if doc.mixedLineEndings {
            statusBar.flash("改行コードが混在しています。保存時に \(doc.lineEnding.displayName) に統一されます")
        } else if doc.isLarge {
            statusBar.flash("大きなファイルのため、シンタックスハイライトと折り返しを無効にしました")
        }
    }

    func languageDidChange(opening: Bool = false) {
        guard let doc else { return }
        for pane in panes {
            pane.languageName = doc.languageName
            if !doc.isLarge, let name = doc.languageName, let lang = LanguageRegistry.language(named: name) {
                pane.highlighter = SyntaxHighlighter(language: lang)
            } else {
                pane.highlighter = nil
            }
            pane.softTabs = SettingsStore.shared.settings.softTabs(for: doc.languageName)
            if pane.layout.params.tabWidth != SettingsStore.shared.settings.tabWidth(for: doc.languageName) {
                pane.applyLayoutParams()
            }
        }
        if doc.languageName == "Markdown" {
            if markdown == nil {
                markdownHeight.constant = 36
                markdownBar.isHidden = false
                markdown = MarkdownController(self, bar: markdownBar)
                if opening, SettingsStore.shared.settings.markdownOpenInPreview, doc.fileURL != nil {
                    markdown?.show(.preview)
                }
            }
        } else if let current = markdown {
            current.show(.edit)
            current.remove()
            markdown = nil
            markdownBar.isHidden = true
            markdownHeight.constant = 0
        }
        updateStatus()
    }

    func setLanguage(_ name: String?) {
        let wasMarkdown = doc?.languageName == "Markdown"
        doc?.languageName = name
        languageDidChange()
        if wasMarkdown != (name == "Markdown"), doc?.isLarge == false {
            for pane in panes { pane.wrapEnabled = SettingsStore.shared.settings.wrapLines(for: name) }
        }
    }

    func applySettings() {
        let s = SettingsStore.shared.settings
        EditorResources.shared.refresh()
        let res = EditorResources.shared
        // NSApp.appearance is set by AppDelegate. The light/dark choice follows the app;
        // the window itself then takes the theme's look.
        let dark = NSApp.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
        lastAppDark = dark
        for pane in panes {
            pane.apply(settings: s, metrics: res.metrics, widths: res.widths, dark: dark)
            window?.invalidateCursorRects(for: pane)
        }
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
        updateStatus()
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
        secondScrollView?.backgroundColor = bg
        findBar.apply(theme: theme)
        statusBar.apply(theme: theme)
        markdown?.apply(theme)
    }

    // MARK: EditorViewDelegate

    func editorDidFocus(_ pane: EditorView) {
        guard editor !== pane else { return }
        editor.unmarkText()
        editor.rect = nil
        pane.verticalGoal = nil
        editor.findMatches = []
        editor.currentFindMatch = nil
        editor = pane
        findController?.editor = pane
        findController?.textDidChange()
        minimap.editor = pane
        minimap.invalidateAll()
        ruler.editor = pane
        updateStatus()
    }

    func editorDidChangeText(_ editor: EditorView, change: TextChange) {
        guard editor === self.editor else { return }
        doc?.annotations.adjust(change)
        doc?.updateDirtyState()
        findBar.controller?.textDidChange()
        minimap.invalidate(from: change.firstLine)
        markdown?.changed()
    }

    func editorDidChangeSelection(_ editor: EditorView) {
        guard editor === self.editor else { return }
        markdown?.sourceMoved(scrolling: false)
        if secondScrollView != nil {
            for pane in panes where pane !== editor { pane.needsDisplay = true }
        }
        updateStatus()
    }

    func updateStatus() {
        guard let doc else { return }
        statusBar.update(editor: editor, document: doc)
        ruler.needsDisplay = true
    }

    // MARK: Window

    override func windowTitle(forDocumentDisplayName displayName: String) -> String { displayName }

    func windowDidEnterFullScreen(_ notification: Notification) { updateFullScreenExit() }
    func windowWillExitFullScreen(_ notification: Notification) { updateFullScreenExit(leaving: true) }
    func windowDidExitFullScreen(_ notification: Notification) { updateFullScreenExit() }
    func windowDidFailToExitFullScreen(_ window: NSWindow) { updateFullScreenExit() }

    /// With the menu bar set to stay visible in full screen, macOS never shows the window buttons
    /// of a window with a toolbar, so full screen gets its own button to leave it.
    private func updateFullScreenExit(leaving: Bool = false) {
        guard let window else { return }
        let wanted = !leaving && window.styleMask.contains(.fullScreen)
        guard wanted != (fullScreenExit != nil) else { return }
        if wanted {
            let image = NSImage(systemSymbolName: "arrow.down.right.and.arrow.up.left", accessibilityDescription: "フルスクリーンを解除")!
            let button = NSButton(image: image, target: window, action: #selector(NSWindow.toggleFullScreen(_:)))
            button.isBordered = false
            button.toolTip = "フルスクリーンを解除（⌃⌘F）"
            button.frame = NSRect(x: 0, y: 0, width: 36, height: 28)
            let accessory = NSTitlebarAccessoryViewController()
            accessory.view = button
            accessory.layoutAttribute = .leading
            window.addTitlebarAccessoryViewController(accessory)
            fullScreenExit = accessory
        } else {
            fullScreenExit?.removeFromParent()
            fullScreenExit = nil
        }
    }

    func windowDidBecomeKey(_ notification: Notification) {
        // A tab opened in, or left out of, full screen may not have been told.
        updateFullScreenExit()
        diskWatch.check()
        editor.needsDisplay = true
        editor.restartBlink()
    }

    func windowDidResignKey(_ notification: Notification) {
        editor.needsDisplay = true
    }

    func windowWillClose(_ notification: Notification) {
        markdown?.remove()
        markdown = nil
        if let url = doc?.fileURL ?? window?.representedURL {
            EditorSession.rememberClosed(url, position: DocumentPosition(editor))
        }
    }

    override func windowDidLoad() {
        super.windowDidLoad()
        window?.makeFirstResponder(editor)
    }

    override func showWindow(_ sender: Any?) {
        super.showWindow(sender)
        if let markdown, markdown.mode == .preview { markdown.focusReader() }
        else { window?.makeFirstResponder(editor) }
    }

    func setFindBarVisible(_ visible: Bool, height: CGFloat) {
        findBar.isHidden = !visible
        findBarHeight.constant = visible ? height : 0
    }

    // MARK: Actions (responder chain)

    @objc func showFind(_ sender: Any?) {
        if let md = markdown, md.reading { md.reader?.showFind() }
        else { findBar.controller?.show(replace: false) }
    }
    @objc func showReplace(_ sender: Any?) {
        if markdown?.mode == .preview { markdown?.show(.split) }
        findBar.controller?.show(replace: true)
    }
    @objc func findNextMatch(_ sender: Any?) { findMatch(false) }
    @objc func findPreviousMatch(_ sender: Any?) { findMatch(true) }
    private func findMatch(_ backwards: Bool) {
        if let md = markdown, md.reading { md.reader?.find(backwards) }
        else { findBar.controller?.findNext(backwards: backwards) }
    }
    @objc func useSelectionForFind(_ sender: Any?) {
        if let md = markdown, md.reading { md.reader?.showFind() }
        else { findBar.controller?.useSelection() }
    }
    @objc func replaceAllMatches(_ sender: Any?) {
        guard markdown?.reading != true else { return }
        findBar.controller?.replaceAll()
    }

    @objc func copyFilePath(_ sender: Any?) {
        guard let url = doc?.fileURL else { return }
        NSPasteboard.lightWrite.clearContents()
        NSPasteboard.lightWrite.setString(url.path, forType: .string)
        statusBar.flash("ファイルのパスをコピーしました")
    }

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
        if markdown?.mode == .preview { markdown?.show(.split) }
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
        let enabled = !editor.wrapEnabled
        for pane in panes { pane.wrapEnabled = enabled }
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
        for scroll in [scrollView, secondScrollView].compactMap({ $0 }) {
            scroll.scrollerStyle = always ? .legacy : NSScroller.preferredScrollerStyle
            scroll.autohidesScrollers = !always
            scroll.tile()
        }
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
        case #selector(toggleSplit(_:)):
            item.title = secondScrollView == nil ? "上下に分割" : "分割を解除"
            return markdown == nil || markdown?.mode == .edit
        case #selector(markdownAction(_:)):
            guard let markdown, let key = item.representedObject as? String else { return false }
            return markdown.validate(item, key)
        case #selector(copyFilePath(_:)), #selector(reloadFromDisk(_:)): return doc?.fileURL != nil
        case #selector(toggleReadOnly(_:)):
            item.state = editor.model.isReadOnly ? .on : .off
            return !diskWatch.following
        case #selector(toggleFollow(_:)):
            item.state = diskWatch.following ? .on : .off
            return doc?.fileURL != nil
        case #selector(pauseFollow(_:)):
            item.title = diskWatch.paused ? "ログ追従を再開" : "ログ追従を一時停止"
            return diskWatch.following
        case #selector(replaceAllMatches(_:)): return !editor.model.isReadOnly && markdown?.reading != true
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
        case #selector(findNextMatch(_:)), #selector(findPreviousMatch(_:)):
            return markdown?.reading == true || !(findBar.controller?.query.isEmpty ?? true)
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

