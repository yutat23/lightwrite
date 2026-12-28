import AppKit
import LightWriteCore

/// Find state shared by all windows (like the system find pasteboard).
final class SharedFindState {
    static let shared = SharedFindState()
    var query = ""
    var replacement = ""
    var options = SearchOptions()
    var inSelection = false

    func publishQuery() {
        let pb = NSPasteboard(name: .find)
        pb.clearContents()
        pb.setString(query, forType: .string)
    }

    func readFindPasteboard() {
        if let s = NSPasteboard(name: .find).string(forType: .string), !s.isEmpty { query = s }
    }
}

/// Inline find / replace bar shown above the editor.
final class FindBar: NSView, NSSearchFieldDelegate, NSTextFieldDelegate {
    weak var controller: FindController?

    let findField = NSSearchField()
    let replaceField = NSTextField()
    let caseButton = FindBar.toggle("Aa", tip: "大文字と小文字を区別")
    let wordButton = FindBar.toggle("W", tip: "単語単位")
    let regexButton = FindBar.toggle(".*", tip: "正規表現")
    let countLabel = NSTextField(labelWithString: "")
    let prevButton = FindBar.iconButton("chevron.up", tip: "前を検索 (⇧⌘G)")
    let nextButton = FindBar.iconButton("chevron.down", tip: "次を検索 (⌘G)")
    let doneButton = NSButton(title: "完了", target: nil, action: nil)
    let replaceButton = NSButton(title: "置換", target: nil, action: nil)
    let replaceAllButton = NSButton(title: "すべて置換", target: nil, action: nil)
    let selectionCheck = NSButton(checkboxWithTitle: "選択範囲内", target: nil, action: nil)
    let spinner = NSProgressIndicator()
    let modeButton = FindBar.iconButton("chevron.right", tip: "置換の表示")
    private let background = NSVisualEffectView()
    private let separator = NSBox()
    private var replaceRow: NSStackView!
    private(set) var showsReplace = false

    static let rowHeight: CGFloat = 30

    static func toggle(_ title: String, tip: String) -> NSButton {
        let b = NSButton(title: title, target: nil, action: nil)
        b.setButtonType(.pushOnPushOff)
        b.bezelStyle = .recessed
        b.font = .monospacedSystemFont(ofSize: 11, weight: .semibold)
        b.toolTip = tip
        b.controlSize = .small
        return b
    }

    static func iconButton(_ symbol: String, tip: String) -> NSButton {
        let b = NSButton(image: NSImage(systemSymbolName: symbol, accessibilityDescription: tip)!, target: nil, action: nil)
        b.bezelStyle = .recessed
        b.isBordered = false
        b.toolTip = tip
        b.controlSize = .small
        return b
    }

    init() {
        super.init(frame: .zero)
        background.material = .headerView
        background.blendingMode = .withinWindow
        background.translatesAutoresizingMaskIntoConstraints = false
        addSubview(background)
        separator.boxType = .custom
        separator.borderWidth = 0
        separator.titlePosition = .noTitle
        separator.fillColor = .separatorColor
        separator.translatesAutoresizingMaskIntoConstraints = false
        addSubview(separator)

        findField.placeholderString = "検索"
        findField.delegate = self
        findField.sendsSearchStringImmediately = false
        findField.sendsWholeSearchString = true
        findField.controlSize = .regular
        replaceField.placeholderString = "置換後の文字列（正規表現では $1, \\n など）"
        replaceField.delegate = self
        replaceField.bezelStyle = .roundedBezel
        countLabel.font = .monospacedDigitSystemFont(ofSize: 11, weight: .regular)
        countLabel.textColor = .secondaryLabelColor
        countLabel.lineBreakMode = .byTruncatingTail
        countLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        doneButton.bezelStyle = .recessed
        doneButton.controlSize = .small
        for b in [replaceButton, replaceAllButton] { b.bezelStyle = .rounded; b.controlSize = .small }
        selectionCheck.controlSize = .small
        spinner.style = .spinning
        spinner.controlSize = .small
        spinner.isDisplayedWhenStopped = false

        let findRow = NSStackView(views: [modeButton, findField, caseButton, wordButton, regexButton, countLabel, prevButton, nextButton, doneButton])
        findRow.spacing = 6
        findRow.edgeInsets = NSEdgeInsets(top: 0, left: 8, bottom: 0, right: 10)
        findRow.setCustomSpacing(10, after: regexButton)
        let spacer = NSView()
        spacer.translatesAutoresizingMaskIntoConstraints = false
        spacer.widthAnchor.constraint(equalToConstant: 20).isActive = true
        replaceRow = NSStackView(views: [spacer, replaceField, replaceButton, replaceAllButton, selectionCheck, spinner])
        replaceRow.spacing = 6
        replaceRow.edgeInsets = NSEdgeInsets(top: 0, left: 8, bottom: 0, right: 10)
        let column = NSStackView(views: [findRow, replaceRow])
        column.orientation = .vertical
        column.alignment = .leading
        column.spacing = 4
        column.translatesAutoresizingMaskIntoConstraints = false
        addSubview(column)
        findField.widthAnchor.constraint(greaterThanOrEqualToConstant: 220).isActive = true
        replaceField.widthAnchor.constraint(equalTo: findField.widthAnchor).isActive = true
        findRow.widthAnchor.constraint(equalTo: column.widthAnchor).isActive = true
        replaceRow.widthAnchor.constraint(equalTo: column.widthAnchor).isActive = true
        NSLayoutConstraint.activate([
            background.topAnchor.constraint(equalTo: topAnchor),
            background.bottomAnchor.constraint(equalTo: bottomAnchor),
            background.leadingAnchor.constraint(equalTo: leadingAnchor),
            background.trailingAnchor.constraint(equalTo: trailingAnchor),
            separator.leadingAnchor.constraint(equalTo: leadingAnchor),
            separator.trailingAnchor.constraint(equalTo: trailingAnchor),
            separator.bottomAnchor.constraint(equalTo: bottomAnchor),
            separator.heightAnchor.constraint(equalToConstant: 1),
            column.leadingAnchor.constraint(equalTo: leadingAnchor),
            column.trailingAnchor.constraint(equalTo: trailingAnchor),
            column.centerYAnchor.constraint(equalTo: centerYAnchor),
        ])
        replaceRow.isHidden = true
    }

    required init?(coder: NSCoder) { fatalError() }

    var preferredHeight: CGFloat { showsReplace ? FindBar.rowHeight * 2 + 10 : FindBar.rowHeight + 8 }

    func setShowsReplace(_ on: Bool) {
        showsReplace = on
        replaceRow.isHidden = !on
        modeButton.image = NSImage(systemSymbolName: on ? "chevron.down" : "chevron.right", accessibilityDescription: nil)
    }

    /// Uses the editor theme for the bar background instead of the system material.
    func apply(theme: Theme) {
        background.isHidden = true
        wantsLayer = true
        layer?.backgroundColor = theme.color(theme.gutterBackground).cgColor
        separator.fillColor = theme.color(theme.gutterBorder)
    }

    // Esc in fields closes the bar; Return / Shift-Return search.
    func control(_ control: NSControl, textView: NSTextView, doCommandBy sel: Selector) -> Bool {
        switch sel {
        case #selector(NSResponder.cancelOperation(_:)):
            controller?.hide()
            return true
        case #selector(NSResponder.insertNewline(_:)):
            if control === replaceField {
                controller?.replaceOne()
            } else {
                controller?.findNext(backwards: NSApp.currentEvent?.modifierFlags.contains(.shift) == true)
            }
            return true
        case #selector(NSResponder.insertTab(_:)) where control === findField && showsReplace:
            window?.makeFirstResponder(replaceField)
            return true
        default:
            return false
        }
    }

    func controlTextDidChange(_ obj: Notification) {
        if (obj.object as? NSControl) === findField { controller?.queryChanged() } else { controller?.replacementChanged() }
    }
}

/// Search logic for one editor window: background match collection, navigation, replace.
final class FindController {
    weak var editor: EditorView?
    weak var bar: FindBar?
    weak var windowController: EditorWindowController?
    private var token: CancelToken?
    private var replaceToken: CancelToken?
    private var pending: DispatchWorkItem?
    private var snapshot: (TextSnapshot, Int)?
    private var regex: Regex?
    private var compiledFor: (String, SearchOptions)?
    private var regexError: String?
    private var truncated = false
    private var total = 0
    /// Matches kept across an edit until the text is searched again; those on the edited lines are missing.
    private var provisional = false
    /// Length of the text the matches are for.
    private var matchedLength = 0
    private var originOffset = 0

    var query: String { SharedFindState.shared.query }
    private var state: SharedFindState { SharedFindState.shared }

    init(editor: EditorView, bar: FindBar, window: EditorWindowController) {
        self.editor = editor
        self.bar = bar
        windowController = window
        bar.findField.target = self
        bar.findField.action = #selector(fieldAction)
        bar.caseButton.target = self; bar.caseButton.action = #selector(optionsChanged)
        bar.wordButton.target = self; bar.wordButton.action = #selector(optionsChanged)
        bar.regexButton.target = self; bar.regexButton.action = #selector(optionsChanged)
        bar.prevButton.target = self; bar.prevButton.action = #selector(prev)
        bar.nextButton.target = self; bar.nextButton.action = #selector(next)
        bar.doneButton.target = self; bar.doneButton.action = #selector(done)
        bar.replaceButton.target = self; bar.replaceButton.action = #selector(replaceAction)
        bar.replaceAllButton.target = self; bar.replaceAllButton.action = #selector(replaceAllAction)
        bar.selectionCheck.target = self; bar.selectionCheck.action = #selector(optionsChanged)
        bar.modeButton.target = self; bar.modeButton.action = #selector(toggleMode)
    }

    private func syncUI() {
        guard let bar else { return }
        if bar.findField.stringValue != state.query { bar.findField.stringValue = state.query }
        if bar.replaceField.stringValue != state.replacement { bar.replaceField.stringValue = state.replacement }
        bar.caseButton.state = state.options.caseSensitive ? .on : .off
        bar.wordButton.state = state.options.wholeWord ? .on : .off
        bar.regexButton.state = state.options.regex ? .on : .off
        bar.selectionCheck.state = state.inSelection ? .on : .off
    }

    func show(replace: Bool, useSelection: Bool = true) {
        guard let bar, let editor else { return }
        if state.query.isEmpty { state.readFindPasteboard() }
        if useSelection, let s = editor.model.selections.last, !s.isEmpty, s.range.count < 1000, !editor.model.table.string(in: s.range).contains("\n") {
            state.query = editor.model.table.string(in: s.range)
            if state.options.regex { state.query = NSRegularExpression.escapedPattern(for: state.query) }
        }
        bar.setShowsReplace(replace || bar.showsReplace && !bar.isHidden)
        windowController?.setFindBarVisible(true, height: bar.preferredHeight)
        syncUI()
        originOffset = editor.model.selections.last?.range.lowerBound ?? 0
        bar.window?.makeFirstResponder(bar.findField)
        bar.findField.currentEditor()?.selectAll(nil)
        bar.countLabel.stringValue = ""  // of the last search
        recompute(select: false)
    }

    func hide() {
        guard let bar, let editor else { return }
        cancelAll()
        windowController?.setFindBarVisible(false, height: 0)
        editor.findMatches = []
        editor.currentFindMatch = nil
        editor.needsDisplay = true
        bar.window?.makeFirstResponder(editor)
    }

    @objc private func done() { hide() }
    @objc private func prev() { findNext(backwards: true) }
    @objc private func next() { findNext(backwards: false) }
    @objc private func fieldAction() {}
    @objc private func replaceAction() { replaceOne() }
    @objc private func replaceAllAction() { replaceAll() }

    @objc private func toggleMode() {
        guard let bar else { return }
        bar.setShowsReplace(!bar.showsReplace)
        windowController?.setFindBarVisible(true, height: bar.preferredHeight)
    }

    @objc private func optionsChanged() {
        guard let bar else { return }
        state.options.caseSensitive = bar.caseButton.state == .on
        state.options.wholeWord = bar.wordButton.state == .on
        state.options.regex = bar.regexButton.state == .on
        state.inSelection = bar.selectionCheck.state == .on
        recompute(select: false)
    }

    func queryChanged() {
        guard let bar else { return }
        state.query = bar.findField.stringValue
        state.publishQuery()
        pending?.cancel()
        let work = DispatchWorkItem { [weak self] in self?.recompute(select: true) }
        pending = work
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.12, execute: work)
    }

    func replacementChanged() {
        state.replacement = bar?.replaceField.stringValue ?? ""
    }

    func useSelection() {
        guard let editor, let s = editor.model.selections.last, !s.isEmpty else { return }
        var q = editor.model.table.string(in: s.range)
        if state.options.regex { q = NSRegularExpression.escapedPattern(for: q) }
        state.query = q
        state.publishQuery()
        syncUI()
        if bar?.isHidden == false { recompute(select: false) }
    }

    /// Follows an edit, or a switch to another pane (nil).
    func textDidChange(_ change: TextChange? = nil) {
        snapshot = nil
        if let change { keepMatches(outside: change) }
        guard bar?.isHidden == false, !query.isEmpty else { return }
        pending?.cancel()
        let work = DispatchWorkItem { [weak self] in self?.recompute(select: false) }
        pending = work
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.25, execute: work)
    }

    /// Moves the matches along with the text, so the highlights do not flicker while typing.
    private func keepMatches(outside change: TextChange) {
        guard let editor, !editor.findMatches.isEmpty else { return }
        let t = editor.model.table
        let delta = t.length - matchedLength
        let start = t.lineStart(change.firstLine), oldEnd = t.lineEnd(change.newLastLine) - delta
        let matches = editor.findMatches
        let before = matches.partitionPoint { $0.upperBound < start }
        let after = max(before, matches.partitionPoint { $0.lowerBound <= oldEnd })
        editor.findMatches.replaceSubrange(before..<after, with: [])
        if delta != 0 {
            for i in before..<editor.findMatches.count {
                let m = editor.findMatches[i]
                editor.findMatches[i] = (m.lowerBound + delta)..<(m.upperBound + delta)
            }
        }
        editor.currentFindMatch = nil
        editor.findGeneration = editor.model.generation
        matchedLength = t.length
        provisional = true
    }

    private func cancelAll() {
        token?.cancel()
        pending?.cancel()
    }

    private func compile() -> Regex? {
        regex = nil
        regexError = nil
        compiledFor = (query, state.options)
        guard !query.isEmpty else { return nil }
        do { regex = try Regex(query, options: state.options) } catch { regexError = error.localizedDescription }
        return regex
    }

    /// The compiled pattern for the current shared query (recompiled if another window changed it).
    private func currentRegex() -> Regex? {
        if let c = compiledFor, c.0 == query, c.1 == state.options { return regex }
        return compile()
    }

    /// Collects all matches in the background and updates highlights / counter.
    private func recompute(select: Bool) {
        guard let editor, let bar else { return }
        token?.cancel()
        let last = compiledFor
        let compiled = compile()
        if compiled == nil || last?.0 != query || last?.1 != state.options || editor.findGeneration != editor.model.generation {
            editor.findMatches = []
            editor.currentFindMatch = nil
        }
        guard let regex = compiled else {
            bar.countLabel.stringValue = regexError.map { "⚠︎ \($0)" } ?? ""
            bar.countLabel.textColor = regexError == nil ? .secondaryLabelColor : .systemRed
            editor.needsDisplay = true
            return
        }
        bar.countLabel.textColor = .secondaryLabelColor
        let t = CancelToken()
        token = t
        // Most searches are over before a notice could be read.
        let notice = DispatchWorkItem { if !t.isCancelled { bar.countLabel.stringValue = "検索中…" } }
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.15, execute: notice)
        let table = editor.model.table
        let gen = editor.model.generation
        let cached = snapshot?.1 == gen ? snapshot?.0 : nil
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let snap = cached ?? TextSnapshot(table)
            let res = TextSearch.findAll(regex, in: snap, limit: 500_000, cancel: t)
            DispatchQueue.main.async {
                notice.cancel()
                guard let self, let editor = self.editor, !t.isCancelled, editor.model.generation == gen else { return }
                self.snapshot = (snap, gen)
                self.total = res.total
                self.truncated = res.total > res.ranges.count
                editor.findMatches = res.ranges
                editor.findGeneration = gen
                self.matchedLength = table.length
                self.provisional = false
                if let e = res.error {
                    bar.countLabel.stringValue = "⚠︎ \(e)"
                    bar.countLabel.textColor = .systemRed
                } else {
                    self.showCount(at: editor.model.selections.last?.range)
                }
                if select, !res.ranges.isEmpty {
                    let i = res.ranges.partitionPoint { $0.lowerBound < self.originOffset }
                    self.select(res.ranges[i < res.ranges.count ? i : 0])
                }
                editor.needsDisplay = true
            }
        }
    }

    private func currentSnapshot() -> TextSnapshot? {
        guard let editor else { return nil }
        if let s = snapshot, s.1 == editor.model.generation { return s.0 }
        let snap = TextSnapshot(editor.model.table)
        snapshot = (snap, editor.model.generation)
        return snap
    }

    private func select(_ r: Range<Int>) {
        guard let editor else { return }
        editor.currentFindMatch = r
        editor.setSelections([Selection(r)], scroll: false)
        editor.scrollToVisible(r.lowerBound)
        if !provisional && editor.findGeneration == editor.model.generation && !editor.findMatches.isEmpty { showCount(at: r) }
    }

    /// Shows the number of matches, and which of them `r` is.
    private func showCount(at r: Range<Int>?) {
        guard let matches = editor?.findMatches else { return }
        var text = total == 0 ? "見つかりません" : "\(total) 件"
        if let r {
            let i = matches.partitionPoint { $0.lowerBound < r.lowerBound }
            if i < matches.count && matches[i] == r { text = "\(i + 1) / \(text)" }
        }
        bar?.countLabel.stringValue = text
    }

    func findNext(backwards: Bool) {
        FindHistory.shared.remember()
        guard let editor else { return }
        if bar?.isHidden ?? true, query.isEmpty { state.readFindPasteboard() }
        guard let regex = currentRegex() else { NSSound.beep(); return }
        let sel = editor.model.selections.last ?? Selection(0)
        let matches = editor.findMatches
        var found: Range<Int>?
        if editor.findGeneration == editor.model.generation && !matches.isEmpty && !truncated && !provisional {
            let start = sel.range.lowerBound
            if backwards {
                let i = matches.partitionPoint { $0.lowerBound < start }
                found = i > 0 ? matches[i - 1] : matches.last
            } else {
                let i = matches.partitionPoint { sel.isEmpty ? $0.lowerBound < start : $0.lowerBound <= start }
                found = i < matches.count ? matches[i] : matches.first
            }
        } else if let snap = currentSnapshot() {
            let m = regex.makeMatcher()
            if backwards {
                found = TextSearch.findPrevious(m, in: snap, before: sel.range.lowerBound, wrap: true)
            } else {
                var from = sel.isEmpty ? sel.head : sel.range.lowerBound + 1
                while from < snap.length && snap.base[from] & 0xC0 == 0x80 { from += 1 }
                found = TextSearch.findNext(m, in: snap, from: min(from, snap.length), wrap: true)
            }
        }
        if let found { select(found) } else {
            NSSound.beep()
            bar?.countLabel.stringValue = "見つかりません"
        }
    }

    func replaceOne() {
        FindHistory.shared.remember()
        guard editor?.model.isReadOnly != true else { bar?.countLabel.stringValue = "読み取り専用"; return }
        guard let editor, let regex = currentRegex(), let snap = currentSnapshot() else { return }
        let sel = editor.model.selections.last ?? Selection(0)
        let m = regex.makeMatcher()
        if let match = m.match(snap.base, length: snap.length, from: sel.range.lowerBound, startLimit: sel.range.lowerBound),
           match.range == sel.range {
            let template = ReplacementTemplate(state.replacement, regex: state.options.regex)
            let bytes = template.expand(match, subject: snap.base, length: snap.length, regex: regex)
            editor.model.apply([TextEdit(sel.range, String(decoding: bytes, as: UTF8.self))], kind: .other)
            editor.afterEdit()
        }
        snapshot = nil
        findNext(backwards: false)
    }

    func replaceAll() {
        FindHistory.shared.remember()
        guard editor?.model.isReadOnly != true else { bar?.countLabel.stringValue = "読み取り専用"; return }
        guard let editor, let bar, let regex = currentRegex() else { NSSound.beep(); return }
        replaceToken?.cancel()
        let t = CancelToken()
        replaceToken = t
        let table = editor.model.table
        let gen = editor.model.generation
        let scope = state.inSelection ? editor.model.selections.last.map(\.range) : nil
        let template = ReplacementTemplate(state.replacement, regex: state.options.regex)
        let caret = editor.model.selections.last?.head ?? 0
        bar.spinner.startAnimation(nil)
        bar.replaceAllButton.isEnabled = false
        bar.countLabel.stringValue = "置換中…"
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let snap = TextSnapshot(table)
            let result = Result { try TextSearch.replaceAll(regex, template: template, in: snap, range: scope, cancel: t) }
            DispatchQueue.main.async {
                guard let self, let editor = self.editor else { return }
                bar.spinner.stopAnimation(nil)
                bar.replaceAllButton.isEnabled = true
                guard !t.isCancelled else { return }
                switch result {
                case .failure(let e):
                    bar.countLabel.stringValue = "⚠︎ \(e.localizedDescription)"
                case .success(nil):
                    bar.countLabel.stringValue = "見つかりません"
                    NSSound.beep()
                case .success(let r?):
                    guard !editor.model.isReadOnly else { bar.countLabel.stringValue = "読み取り専用"; return }
                    guard editor.model.generation == gen else {
                        bar.countLabel.stringValue = "編集されたため中止しました"
                        return
                    }
                    let newTable = r.table
                    editor.rect = nil
                    editor.model.replaceAll(with: newTable, selections: [Selection(min(caret, newTable.length))])
                    editor.afterEdit()
                    self.snapshot = nil
                    bar.countLabel.stringValue = "\(r.count) 件置換しました"
                }
            }
        }
    }
}

/// Process-local history. Explicit searches only; typing a query does not save partial text.
final class FindHistory: NSObject, NSMenuDelegate {
    static let shared = FindHistory()
    private struct Entry: Equatable {
        let query, replacement: String
        let options: SearchOptions
    }
    private var entries: [Entry] = []

    func remember() {
        let s = SharedFindState.shared
        guard !s.query.isEmpty, s.query.utf8.count + s.replacement.utf8.count <= 8192 else { return }
        let entry = Entry(query: s.query, replacement: s.replacement, options: s.options)
        entries.removeAll { $0 == entry }
        entries.insert(entry, at: 0)
        if entries.count > 20 { entries.removeLast() }
    }

    func menuNeedsUpdate(_ menu: NSMenu) {
        menu.removeAllItems()
        if entries.isEmpty { menu.addItem(withTitle: "履歴はありません", action: nil, keyEquivalent: ""); return }
        for (i, entry) in entries.enumerated() {
            let label = (entry.options.regex ? ".*  " : "") + entry.query + (entry.replacement.isEmpty ? "" : " → " + entry.replacement)
            let item = menu.addItem(withTitle: String(label.prefix(80)), action: #selector(choose(_:)), keyEquivalent: "")
            item.target = self
            item.tag = i
        }
        menu.addItem(.separator())
        menu.addItem(withTitle: "履歴を消去", action: #selector(clear), keyEquivalent: "").target = self
    }

    @objc private func clear() { entries.removeAll() }

    @objc private func choose(_ item: NSMenuItem) {
        guard entries.indices.contains(item.tag), let wc = NSApp.mainWindow?.windowController as? EditorWindowController else { return }
        let entry = entries[item.tag]
        let state = SharedFindState.shared
        state.query = entry.query
        state.replacement = entry.replacement
        state.options = entry.options
        wc.findBar.controller?.show(replace: !entry.replacement.isEmpty, useSelection: false)
    }
}
