import AppKit
import LightWriteCore

/// Multi-file search window with results grouped by file.
final class GrepWindowController: NSWindowController, NSOutlineViewDataSource, NSOutlineViewDelegate, NSWindowDelegate, NSTextFieldDelegate {
    static let shared = GrepWindowController()

    final class FileNode {
        let url: URL
        var hits: [HitBox] = []
        var planIndex: Int?
        var changes: [ChangeBox] = []
        init(url: URL) { self.url = url }
    }

    final class ChangeBox: NSObject {
        let change: GrepChange
        init(_ change: GrepChange) { self.change = change }
    }

    private final class Issue: NSObject {
        let text: String
        init(_ text: String) { self.text = text }
    }

    /// Each streaming search owns its own queue. A cancelled search can still deliver a
    /// batch while a replacement preview or a different search is already running.
    private final class PendingHits: @unchecked Sendable {
        private let lock = NSLock()
        private var hits: [GrepHit] = []
        private var searched = 0
        func append(_ batch: [GrepHit]) { lock.withLock { hits += batch } }
        func progress(_ n: Int) { lock.withLock { searched = n } }
        func take() -> ([GrepHit], Int) {
            lock.withLock {
                defer { hits = [] }
                return (hits, searched)
            }
        }
    }

    private struct Conditions: Equatable {
        let pattern, replacement, folder, files, exclude: String
        let options: SearchOptions
        let recursive, hidden: Bool
        let encoding: TextEncoding?
    }

    private let patternField = NSTextField()
    private let replacementField = NSTextField()
    private let folderField = NSTextField()
    private let filesField = NSTextField()
    private let excludeField = NSTextField()
    private let regexCheck = NSButton(checkboxWithTitle: "正規表現", target: nil, action: nil)
    private let caseCheck = NSButton(checkboxWithTitle: "大文字と小文字を区別", target: nil, action: nil)
    private let wordCheck = NSButton(checkboxWithTitle: "単語単位", target: nil, action: nil)
    private let recursiveCheck = NSButton(checkboxWithTitle: "サブフォルダも検索", target: nil, action: nil)
    private let hiddenCheck = NSButton(checkboxWithTitle: "隠しファイルも検索", target: nil, action: nil)
    private let encodingPopup = NSPopUpButton()
    private let chooseButton = NSButton(title: "選択…", target: nil, action: nil)
    private let searchButton = NSButton(title: "検索", target: nil, action: nil)
    private let previewButton = NSButton(title: "置換プレビュー", target: nil, action: nil)
    private let applyButton = NSButton(title: "置換を実行…", target: nil, action: nil)
    private let stopButton = NSButton(title: "中止", target: nil, action: nil)
    private let statusLabel = NSTextField(labelWithString: "")
    private let spinner = NSProgressIndicator()
    private let outline = NSOutlineView()

    private var files: [FileNode] = []
    private var byURL: [URL: FileNode] = [:]
    private var issues: [Issue] = []
    private var pendingHits = PendingHits()
    private var flushTimer: Timer?
    private var token: CancelToken?
    private var started = Date()
    private var hitCount = 0
    private var rootFolder: URL?
    private var previewConditions: Conditions?
    private var plan: GrepReplacePlan?
    private var selectedFiles = IndexSet()
    private var selectedHits = 0
    private(set) var applying = false
    private let defaults: UserDefaults

    private var fields: [NSTextField] { [patternField, replacementField, folderField, filesField, excludeField] }
    private var checkboxes: [NSButton] { [regexCheck, caseCheck, wordCheck, recursiveCheck, hiddenCheck] }
    private var conditions: Conditions {
        let enc = encodingPopup.indexOfSelectedItem
        return Conditions(pattern: patternField.stringValue, replacement: replacementField.stringValue,
                          folder: folderField.stringValue, files: filesField.stringValue, exclude: excludeField.stringValue,
                          options: SearchOptions(regex: regexCheck.state == .on, caseSensitive: caseCheck.state == .on,
                                                 wholeWord: wordCheck.state == .on),
                          recursive: recursiveCheck.state == .on, hidden: hiddenCheck.state == .on,
                          encoding: enc > 0 ? TextEncoding.allCases[enc - 1] : nil)
    }

    private init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 820, height: 620),
                              styleMask: [.titled, .closable, .miniaturizable, .resizable], backing: .buffered, defer: false)
        window.title = "Grep"
        window.minSize = NSSize(width: 560, height: 360)
        if defaults === UserDefaults.standard { window.setFrameAutosaveName("GrepWindow") }
        super.init(window: window)
        window.delegate = self
        buildUI()
        let d = defaults
        filesField.stringValue = d.string(forKey: "grep.files") ?? "*"
        excludeField.stringValue = d.string(forKey: "grep.exclude") ?? GrepOptions.defaultExcludes.joined(separator: "; ")
        regexCheck.state = d.bool(forKey: "grep.regex") ? .on : .off
        caseCheck.state = d.bool(forKey: "grep.case") ? .on : .off
        wordCheck.state = d.bool(forKey: "grep.word") ? .on : .off
        recursiveCheck.state = d.object(forKey: "grep.recursive") as? Bool ?? true ? .on : .off
        hiddenCheck.state = d.bool(forKey: "grep.hidden") ? .on : .off
    }

    required init?(coder: NSCoder) { fatalError() }

    func show(folder: URL?, pattern: String?) {
        if applying {
            window?.makeKeyAndOrderFront(nil)
            return
        }
        if let folder { folderField.stringValue = folder.path }
        if folderField.stringValue.isEmpty {
            folderField.stringValue = defaults.string(forKey: "grep.folder") ?? ""
        }
        if let pattern, !pattern.isEmpty { patternField.stringValue = pattern }
        conditionsChanged()
        showWindow(nil)
        window?.makeKeyAndOrderFront(nil)
        window?.makeFirstResponder(patternField)
    }

    private func label(_ s: String) -> NSTextField {
        let l = NSTextField(labelWithString: s)
        l.alignment = .right
        return l
    }

    private func buildUI() {
        guard let content = window?.contentView else { return }
        patternField.placeholderString = "検索する文字列"
        replacementField.placeholderString = "置換後の文字列（空欄で削除）"
        folderField.placeholderString = "検索するフォルダ"
        filesField.placeholderString = "*.swift; *.txt（空欄または * ですべて）"
        excludeField.placeholderString = ".git; node_modules"
        chooseButton.target = self
        chooseButton.action = #selector(chooseFolder)
        chooseButton.bezelStyle = .rounded
        for e in fields {
            e.lineBreakMode = .byTruncatingHead
            e.delegate = self
            e.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
            e.setContentHuggingPriority(.defaultLow, for: .horizontal)
        }
        patternField.target = self
        patternField.action = #selector(startSearch)
        replacementField.target = self
        replacementField.action = #selector(startPreview)

        encodingPopup.addItem(withTitle: "文字コード: 自動判別")
        for e in TextEncoding.allCases { encodingPopup.addItem(withTitle: e.displayName) }
        encodingPopup.controlSize = .small
        encodingPopup.target = self
        encodingPopup.action = #selector(conditionsChanged)

        previewButton.target = self
        previewButton.action = #selector(startPreview)
        applyButton.target = self
        applyButton.action = #selector(confirmReplacement)
        applyButton.isEnabled = false
        searchButton.bezelStyle = .rounded
        searchButton.keyEquivalent = "\r"
        searchButton.target = self
        searchButton.action = #selector(startSearch)
        stopButton.bezelStyle = .rounded
        stopButton.target = self
        stopButton.action = #selector(stopSearch)
        stopButton.isEnabled = false
        spinner.style = .spinning
        spinner.controlSize = .small
        spinner.isDisplayedWhenStopped = false
        statusLabel.textColor = .secondaryLabelColor
        statusLabel.font = .systemFont(ofSize: 11)
        statusLabel.lineBreakMode = .byTruncatingTail
        statusLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)

        let folderRow = NSStackView(views: [folderField, chooseButton])
        let replaceRow = NSStackView(views: [replacementField, previewButton, applyButton])
        let grid = NSGridView(views: [
            [label("検索:"), patternField],
            [label("置換:"), replaceRow],
            [label("フォルダ:"), folderRow],
            [label("ファイル:"), filesField],
            [label("除外:"), excludeField],
        ])
        grid.rowSpacing = 8
        grid.columnSpacing = 8
        grid.column(at: 0).xPlacement = .trailing
        for c in checkboxes {
            c.controlSize = .small
            c.target = self
            c.action = #selector(conditionsChanged)
        }
        let options = NSStackView(views: checkboxes)
        options.spacing = 10
        let buttons = NSStackView(views: [encodingPopup, spinner, statusLabel, NSView(), stopButton, searchButton])
        buttons.spacing = 8

        let column = NSTableColumn(identifier: .init("main"))
        column.resizingMask = .autoresizingMask
        outline.addTableColumn(column)
        outline.outlineTableColumn = column
        outline.headerView = nil
        outline.dataSource = self
        outline.delegate = self
        outline.rowSizeStyle = .custom
        outline.style = .inset
        outline.usesAlternatingRowBackgroundColors = false
        outline.target = self
        outline.doubleAction = #selector(openSelected)
        outline.allowsMultipleSelection = false
        let scroll = NSScrollView()
        scroll.documentView = outline
        scroll.hasVerticalScroller = true
        scroll.borderType = .noBorder

        let top = NSStackView(views: [grid, options, buttons])
        top.orientation = .vertical
        top.alignment = .leading
        top.spacing = 10
        top.edgeInsets = NSEdgeInsets(top: 14, left: 16, bottom: 10, right: 16)
        for v in [top, scroll] as [NSView] { v.translatesAutoresizingMaskIntoConstraints = false; content.addSubview(v) }
        let sep = NSBox()
        sep.boxType = .separator
        sep.translatesAutoresizingMaskIntoConstraints = false
        content.addSubview(sep)
        NSLayoutConstraint.activate([
            top.topAnchor.constraint(equalTo: content.topAnchor),
            top.leadingAnchor.constraint(equalTo: content.leadingAnchor),
            top.trailingAnchor.constraint(equalTo: content.trailingAnchor),
            grid.widthAnchor.constraint(equalTo: top.widthAnchor, constant: -32),
            buttons.widthAnchor.constraint(equalTo: top.widthAnchor, constant: -32),
            patternField.widthAnchor.constraint(greaterThanOrEqualToConstant: 360),
            sep.topAnchor.constraint(equalTo: top.bottomAnchor),
            sep.leadingAnchor.constraint(equalTo: content.leadingAnchor),
            sep.trailingAnchor.constraint(equalTo: content.trailingAnchor),
            scroll.topAnchor.constraint(equalTo: sep.bottomAnchor),
            scroll.leadingAnchor.constraint(equalTo: content.leadingAnchor),
            scroll.trailingAnchor.constraint(equalTo: content.trailingAnchor),
            scroll.bottomAnchor.constraint(equalTo: content.bottomAnchor),
        ])
    }

    @objc private func chooseFolder() {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.allowsMultipleSelection = false
        if !folderField.stringValue.isEmpty { panel.directoryURL = URL(fileURLWithPath: folderField.stringValue) }
        panel.beginSheetModal(for: window!) { [weak self] r in
            if r == .OK, let url = panel.url {
                self?.folderField.stringValue = url.path
                self?.conditionsChanged()
            }
        }
    }

    func controlTextDidChange(_ obj: Notification) { conditionsChanged() }

    @objc private func conditionsChanged() {
        guard let previewConditions, previewConditions != conditions, !applying else { return }
        clearResults()
        setStatus("条件が変わりました。もう一度プレビューしてください")
    }

    private func setStatus(_ text: String) {
        statusLabel.stringValue = text
        statusLabel.toolTip = text
    }

    private func clearResults() {
        token?.cancel()
        token = nil
        flushTimer?.invalidate()
        flushTimer = nil
        pendingHits = PendingHits()
        files = []
        byURL = [:]
        issues = []
        hitCount = 0
        plan = nil
        previewConditions = nil
        selectedFiles = []
        selectedHits = 0
        applyButton.isEnabled = false
        stopButton.isEnabled = false
        spinner.stopAnimation(nil)
        outline.reloadData()
    }

    private func beginOperation(_ status: String) -> CancelToken {
        clearResults()
        let t = CancelToken()
        token = t
        started = Date()
        spinner.startAnimation(nil)
        stopButton.isEnabled = true
        setStatus(status)
        return t
    }

    private func endOperation() {
        token = nil
        spinner.stopAnimation(nil)
        stopButton.isEnabled = false
    }

    @objc func startSearch() { startLookup(preview: false) }
    @objc private func startPreview() { startLookup(preview: true) }

    private func startLookup(preview: Bool) {
        guard !applying else { return }
        let input = conditions
        guard !input.pattern.isEmpty else { NSSound.beep(); return }
        let folder = URL(fileURLWithPath: (input.folder as NSString).expandingTildeInPath, isDirectory: true)
        var isDir: ObjCBool = false
        guard !input.folder.isEmpty, FileManager.default.fileExists(atPath: folder.path, isDirectory: &isDir), isDir.boolValue else {
            setStatus("フォルダが見つかりません")
            return
        }
        defaults.set(input.files, forKey: "grep.files")
        defaults.set(input.exclude, forKey: "grep.exclude")
        defaults.set(input.options.regex, forKey: "grep.regex")
        defaults.set(input.options.caseSensitive, forKey: "grep.case")
        defaults.set(input.options.wholeWord, forKey: "grep.word")
        defaults.set(input.recursive, forKey: "grep.recursive")
        defaults.set(input.hidden, forKey: "grep.hidden")
        defaults.set(folder.path, forKey: "grep.folder")

        var opts = GrepOptions(folder: folder, filePatterns: GrepOptions.parsePatterns(input.files),
                               excludePatterns: GrepOptions.parsePatterns(input.exclude), recursive: input.recursive,
                               search: input.options, encoding: input.encoding)
        opts.includeHidden = input.hidden
        let search: GrepSearch
        do { search = try GrepSearch(options: opts, pattern: input.pattern) } catch {
            setStatus("⚠︎ \(error.localizedDescription)")
            return
        }
        let t = beginOperation(preview ? "置換のプレビューを作成中…" : "検索中…")
        rootFolder = folder.resolvingSymlinksInPath()
        if preview {
            previewConditions = input
            DispatchQueue.global(qos: .userInitiated).async { [weak self] in
                let result = Result { try search.previewReplace(input.replacement, cancel: t) }
                DispatchQueue.main.async { self?.previewFinished(result, token: t) }
            }
            return
        }
        flushTimer = Timer.scheduledTimer(withTimeInterval: 0.15, repeats: true) { [weak self] _ in self?.flush() }
        let queue = pendingHits
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let summary = search.run(cancel: t, onProgress: queue.progress, onHits: queue.append)
            DispatchQueue.main.async { self?.finished(summary, token: t) }
        }
    }

    @objc private func stopSearch() {
        token?.cancel()
        stopButton.isEnabled = false
        if applying { setStatus("中止しています。処理済みの変更は残ります…") }
    }

    func windowShouldClose(_ sender: NSWindow) -> Bool {
        if applying {
            stopSearch()
            return false
        }
        return true
    }

    func windowWillClose(_ notification: Notification) {
        if !applying {
            clearResults()
            setStatus("")
        }
    }

    private func flush() {
        let (hits, searched) = pendingHits.take()
        setStatus("検索中… \(hitCount + hits.count) 件（\(searched) ファイル）")
        guard !hits.isEmpty else { return }
        for h in hits {
            if let f = byURL[h.url] { f.hits.append(HitBox(h)) } else {
                let f = FileNode(url: h.url)
                f.hits.append(HitBox(h))
                byURL[h.url] = f
                files.append(f)
            }
        }
        hitCount += hits.count
        outline.reloadData()
    }

    private func finished(_ s: GrepSummary, token t: CancelToken) {
        guard t === token else { return }
        flushTimer?.invalidate()
        flushTimer = nil
        flush()
        files.sort { $0.url.path.localizedStandardCompare($1.url.path) == .orderedAscending }
        for f in files { f.hits.sort { $0.hit.line < $1.hit.line } }
        outline.reloadData()
        if files.count <= 30 { outline.expandItem(nil, expandChildren: true) }
        endOperation()
        let secs = String(format: "%.2f", Date().timeIntervalSince(started))
        var text = "\(s.hits) 件（\(s.filesMatched) / \(s.filesSearched) ファイル） \(secs) 秒"
        if s.truncated { text += " ・上限に達しました" }
        if s.cancelled { text += " ・中止しました" }
        if s.skippedBinary > 0 { text += " ・バイナリ \(s.skippedBinary) 件をスキップ" }
        setStatus(text)
    }

    // MARK: Grep replacement

    private func previewFinished(_ result: Result<GrepReplacePlan, Error>, token t: CancelToken) {
        guard t === token else { return }
        endOperation()
        guard previewConditions == conditions else { conditionsChanged(); return }
        guard !t.isCancelled else { setStatus("プレビューを中止しました"); return }
        do {
            let candidate = try result.get()
            let summary = candidate.summary
            issues = summary.errors.map(Issue.init)
            if summary.cancelled || summary.truncated || candidate.files.isEmpty {
                let status = summary.cancelled ? "プレビューを中止しました"
                    : summary.truncated ? "上限に達しました。条件を絞って再度プレビューしてください" : "置換する箇所はありません"
                setStatus(status + issueStatus(summary))
                outline.reloadData()
                return
            }
            plan = candidate
            selectedFiles = IndexSet(integersIn: candidate.files.indices)
            selectedHits = summary.hits
            files = candidate.files.enumerated().map { index, file in
                let node = FileNode(url: file.url)
                node.planIndex = index
                node.changes = file.changes.map(ChangeBox.init)
                return node
            }
            updateSelection()
            outline.reloadData()
            if files.count <= 30 && summary.hits <= 1000 { outline.expandItem(nil, expandChildren: true) }
            outline.scrollRowToVisible(0)
        } catch {
            showError(error)
        }
    }

    private func issueStatus(_ summary: GrepSummary) -> String {
        var text = ""
        if summary.skippedBinary > 0 { text += " ・バイナリ \(summary.skippedBinary) 件をスキップ" }
        if !issues.isEmpty { text += " ・スキップ／エラー \(issues.count) 件" }
        return text
    }

    private func showError(_ error: Error) {
        issues = [Issue(error.localizedDescription)]
        setStatus("⚠︎ \(error.localizedDescription)")
        outline.reloadData()
    }

    @objc private func toggleFile(_ sender: NSButton) {
        let index = sender.tag
        guard let plan, plan.files.indices.contains(index) else { return }
        if sender.state == .on && !selectedFiles.contains(index) {
            selectedFiles.insert(index)
            selectedHits += plan.files[index].changes.count
        } else if sender.state == .off && selectedFiles.contains(index) {
            selectedFiles.remove(index)
            selectedHits -= plan.files[index].changes.count
        }
        updateSelection()
    }

    private func updateSelection() {
        guard let plan else { return }
        setStatus("\(selectedFiles.count) ファイル・\(selectedHits) 件を選択中" + issueStatus(plan.summary))
        applyButton.isEnabled = !selectedFiles.isEmpty
    }

    @objc private func confirmReplacement() {
        applyPreview { question, detail in
            let alert = NSAlert()
            alert.alertStyle = .warning
            alert.messageText = question
            alert.informativeText = detail
            alert.addButton(withTitle: "キャンセル")
            alert.addButton(withTitle: "置換を実行").hasDestructiveAction = true
            return alert.runModal() == .alertSecondButtonReturn
        }
    }

    private func applyPreview(confirm: (String, String) -> Bool) {
        conditionsChanged()
        guard !applying, let current = plan, let input = previewConditions, !selectedFiles.isEmpty else { return }
        let selected = selectedFiles
        let question = "\(selected.count) ファイルの \(selectedHits) 件を置換しますか？"
        var detail = "対象フォルダ: \(input.folder)\n"
        if input.replacement.isEmpty { detail += "置換後の文字列が空のため、一致した部分を削除します。\n" }
        detail += "元ファイルと同じ場所に .lightwrite.bak のバックアップを作成します。開いているファイルやプレビュー後に変更されたファイルはスキップします。中止しても処理済みの変更は残ります。"
        guard confirm(question, detail), current === plan, selected == selectedFiles, input == conditions else { return }
        let openFiles = NSDocumentController.shared.documents.compactMap(\.fileURL) + Document.loadingURLs
        let t = beginOperation("置換中…")
        setApplying(true)
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let result = Result { try current.apply(selected: Array(selected), openFiles: openFiles, cancel: t) }
            DispatchQueue.main.async { self?.applyFinished(result, token: t) }
        }
    }

    private func setApplying(_ value: Bool) {
        applying = value
        for c in fields { c.isEnabled = !value }
        for c in checkboxes + [searchButton, previewButton, chooseButton] { c.isEnabled = !value }
        encodingPopup.isEnabled = !value
    }

    private func applyFinished(_ result: Result<GrepSummary, Error>, token t: CancelToken) {
        guard t === token else { return }
        endOperation()
        setApplying(false)
        do {
            let s = try result.get()
            issues = s.errors.map(Issue.init)
            let prefix = s.cancelled ? "中止しました ・" : ""
            setStatus("\(prefix)\(s.filesMatched) ファイルで \(s.hits) 件を置換しました" + issueStatus(s))
            outline.reloadData()
            if !issues.isEmpty { outline.scrollRowToVisible(0) }
        } catch {
            showError(error)
        }
    }

    // MARK: Outline

    func outlineView(_ outlineView: NSOutlineView, numberOfChildrenOfItem item: Any?) -> Int {
        if item == nil { return issues.count + files.count }
        guard let file = item as? FileNode else { return 0 }
        return file.planIndex == nil ? file.hits.count : file.changes.count
    }

    func outlineView(_ outlineView: NSOutlineView, child index: Int, ofItem item: Any?) -> Any {
        if item == nil {
            if index < issues.count { return issues[index] }
            return files[index - issues.count]
        }
        let file = item as! FileNode
        if file.planIndex != nil { return file.changes[index] }
        return file.hits[index]
    }

    func outlineView(_ outlineView: NSOutlineView, isItemExpandable item: Any) -> Bool { item is FileNode }

    func outlineView(_ outlineView: NSOutlineView, heightOfRowByItem item: Any) -> CGFloat {
        if item is ChangeBox { return 42 }
        return item is FileNode ? 24 : 20
    }

    private func displayPath(_ url: URL) -> String {
        let full = url.resolvingSymlinksInPath().path
        guard let rootFolder else { return full }
        let prefix = rootFolder.path == "/" ? "/" : rootFolder.path + "/"
        return full.hasPrefix(prefix) ? String(full.dropFirst(prefix.count)) : full
    }

    private func changeView(_ change: GrepChange) -> NSView {
        let id = NSUserInterfaceItemIdentifier("change")
        let stack = (outline.makeView(withIdentifier: id, owner: self) as? NSStackView) ?? {
            let fields = [NSTextField(labelWithString: ""), NSTextField(labelWithString: "")]
            let view = NSStackView(views: fields)
            view.identifier = id
            view.orientation = .vertical
            view.spacing = 2
            view.alignment = .leading
            for field in fields {
                field.font = .monospacedSystemFont(ofSize: 11.5, weight: .regular)
                field.lineBreakMode = .byTruncatingTail
                field.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
                field.widthAnchor.constraint(equalTo: view.widthAnchor).isActive = true
            }
            return view
        }()
        let before = "\(change.line) 行  変更前  \(change.before)"
        let after  = "\(change.line) 行  変更後  \(change.after)"
        (stack.arrangedSubviews[0] as? NSTextField)?.stringValue = before
        (stack.arrangedSubviews[1] as? NSTextField)?.stringValue = after
        stack.toolTip = before + "\n" + after
        return stack
    }

    func outlineView(_ outlineView: NSOutlineView, viewFor tableColumn: NSTableColumn?, item: Any) -> NSView? {
        if let node = item as? FileNode, let index = node.planIndex {
            let id = NSUserInterfaceItemIdentifier("replaceFile")
            let check = (outlineView.makeView(withIdentifier: id, owner: self) as? NSButton)
                ?? NSButton(checkboxWithTitle: "", target: self, action: #selector(toggleFile(_:)))
            check.identifier = id
            check.tag = index
            check.title = "\(displayPath(node.url))   \(node.changes.count) 件"
            check.toolTip = node.url.path
            check.state = selectedFiles.contains(index) ? .on : .off
            check.cell?.lineBreakMode = .byTruncatingMiddle
            return check
        }
        if let row = item as? ChangeBox { return changeView(row.change) }
        let id = NSUserInterfaceItemIdentifier(item is FileNode ? "file" : "hit")
        let cell = (outlineView.makeView(withIdentifier: id, owner: self) as? NSTableCellView) ?? {
            let c = NSTableCellView()
            c.identifier = id
            let tf = NSTextField(labelWithString: "")
            tf.lineBreakMode = .byTruncatingTail
            tf.maximumNumberOfLines = 1
            tf.cell?.wraps = false
            tf.cell?.truncatesLastVisibleLine = true
            tf.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
            tf.translatesAutoresizingMaskIntoConstraints = false
            c.addSubview(tf)
            c.textField = tf
            if id.rawValue == "file" {
                let iv = NSImageView()
                iv.translatesAutoresizingMaskIntoConstraints = false
                c.addSubview(iv)
                c.imageView = iv
                NSLayoutConstraint.activate([
                    iv.leadingAnchor.constraint(equalTo: c.leadingAnchor),
                    iv.centerYAnchor.constraint(equalTo: c.centerYAnchor),
                    iv.widthAnchor.constraint(equalToConstant: 16),
                    iv.heightAnchor.constraint(equalToConstant: 16),
                    tf.leadingAnchor.constraint(equalTo: iv.trailingAnchor, constant: 6),
                ])
            } else {
                tf.leadingAnchor.constraint(equalTo: c.leadingAnchor).isActive = true
            }
            NSLayoutConstraint.activate([
                tf.trailingAnchor.constraint(equalTo: c.trailingAnchor),
                tf.centerYAnchor.constraint(equalTo: c.centerYAnchor),
            ])
            return c
        }()
        cell.toolTip = nil
        if let f = item as? FileNode {
            cell.imageView?.image = NSWorkspace.shared.icon(forFile: f.url.path)
            let s = NSMutableAttributedString(string: displayPath(f.url), attributes: [.font: NSFont.systemFont(ofSize: 12, weight: .medium)])
            s.append(NSAttributedString(string: "  \(f.hits.count)", attributes: [.font: NSFont.systemFont(ofSize: 11), .foregroundColor: NSColor.secondaryLabelColor]))
            cell.textField?.attributedStringValue = s
        } else if let h = (item as? HitBox)?.hit {
            cell.textField?.attributedStringValue = hitString(h)
        } else if let issue = item as? Issue {
            cell.textField?.attributedStringValue = NSAttributedString(string: "⚠︎  " + issue.text,
                attributes: [.font: NSFont.systemFont(ofSize: 11.5), .foregroundColor: NSColor.labelColor])
            cell.toolTip = issue.text
        }
        return cell
    }

    private func hitString(_ h: GrepHit) -> NSAttributedString {
        let mono = NSFont.monospacedSystemFont(ofSize: 11.5, weight: .regular)
        let s = NSMutableAttributedString(string: String(format: "%6d  ", h.line), attributes: [.font: mono, .foregroundColor: NSColor.tertiaryLabelColor])
        let text = h.text as NSString
        var trim = 0
        while trim < text.length, let c = Unicode.Scalar(text.character(at: trim)), c == " " || c == "\t" { trim += 1 }
        let shown = text.substring(from: trim)
        let body = NSMutableAttributedString(string: shown, attributes: [.font: mono, .foregroundColor: NSColor.labelColor])
        for m in h.matches {
            let r = NSRange(location: m.lowerBound - trim, length: m.count)
            if r.location >= 0 && NSMaxRange(r) <= body.length {
                body.addAttributes([.backgroundColor: NSColor.systemYellow.withAlphaComponent(0.35),
                                    .font: NSFont.monospacedSystemFont(ofSize: 11.5, weight: .bold)], range: r)
            }
        }
        s.append(body)
        let para = NSMutableParagraphStyle()
        para.lineBreakMode = .byTruncatingTail
        s.addAttribute(.paragraphStyle, value: para, range: NSRange(location: 0, length: s.length))
        return s
    }

    @objc private func openSelected() {
        let item = outline.item(atRow: outline.clickedRow)
        if let issue = item as? Issue {
            let alert = NSAlert()
            alert.messageText = "Grep 置換"
            alert.informativeText = issue.text
            alert.runModal()
            return
        }
        if let change = (item as? ChangeBox)?.change, let file = outline.parent(forItem: item) as? FileNode {
            let alert = NSAlert()
            alert.messageText = "\(displayPath(file.url))（\(change.line) 行目）"
            alert.informativeText = "変更前\n\(change.before)\n\n変更後\n\(change.after)"
            alert.runModal()
            return
        }
        if let f = item as? FileNode {
            if outline.isItemExpanded(f) { outline.collapseItem(f) } else { outline.expandItem(f) }
            return
        }
        guard let h = (item as? HitBox)?.hit else { return }
        let length = h.matches.first?.count ?? 0
        NSDocumentController.shared.openDocument(withContentsOf: h.url, display: true) { doc, _, _ in
            (doc as? Document)?.editorController?.goTo(line: h.line, column: h.column, length: length)
        }
    }

    /// Reference wrapper so outline items have identity.
    final class HitBox: NSObject {
        let hit: GrepHit
        init(_ h: GrepHit) { hit = h }
    }
}

// MARK: In-app Grep scenario

extension GrepWindowController {
    static func testReplacement(completion: @escaping () -> Void) {
        SelfTest.section("Grep replacement")
        let suite = "LightWriteSelfTest-\(UUID().uuidString)"
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent(suite)
        let defaults = UserDefaults(suiteName: suite)!
        let grep = GrepWindowController(defaults: defaults)
        let a = folder.appendingPathComponent("a.txt")
        let b = folder.appendingPathComponent("b.txt")
        let c = folder.appendingPathComponent("c.txt")
        let original = "先頭行\n目標語 そのまま\n"
        let loading = Document()

        func finish() {
            grep.close()
            defaults.removePersistentDomain(forName: suite)
            try? FileManager.default.removeItem(at: folder)
            completion()
        }

        do {
            try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: false)
            for file in [a, b, c] { try original.write(to: file, atomically: true, encoding: .utf8) }
            try loading.read(from: c, ofType: "public.plain-text")
        } catch {
            SelfTest.check(false, "Grep fixture: \(error)")
            finish()
            return
        }

        grep.folderField.stringValue = folder.path
        grep.filesField.stringValue = "*.txt"
        grep.patternField.stringValue = "(目標)語"
        grep.regexCheck.state = .on
        grep.replacementField.stringValue = "$1文字"
        grep.startSearch()
        // Switching to a preview immediately must retire the ordinary search's pending hits.
        grep.startPreview()
        SelfTest.waitUntil({ grep.token == nil }) {
            let first = grep.files.first?.changes.first?.change
            SelfTest.check(first?.line == 2 && first?.before.contains("目標語") == true
                           && first?.after.contains("目標文字") == true, "Grep preview before/after and capture")
            SelfTest.check(grep.applyButton.isEnabled && grep.outline.numberOfRows == 6, "Grep file and change rows")
            grep.applyPreview { _, _ in false }
            SelfTest.check(!grep.applying && (try? String(contentsOf: a, encoding: .utf8)) == original, "Grep confirmation cancelled")
            grep.replacementField.stringValue = ""
            grep.conditionsChanged()
            SelfTest.check(!grep.applyButton.isEnabled && grep.plan == nil, "Grep edit invalidates preview")
            grep.startPreview()
            grep.stopSearch()
            SelfTest.waitUntil({ grep.token == nil }) {
                SelfTest.check(!grep.applyButton.isEnabled && grep.plan == nil, "Grep preview cancellation")
                grep.startPreview()
                SelfTest.waitUntil({ grep.token == nil }) {
                    guard let file = grep.files.first(where: { $0.url.lastPathComponent == "b.txt" }),
                          let checkbox = grep.outlineView(grep.outline, viewFor: nil, item: file) as? NSButton else {
                        SelfTest.check(false, "Grep file checkbox")
                        finish()
                        return
                    }
                    checkbox.state = .off
                    grep.toggleFile(checkbox)
                    grep.applyPreview { question, detail in
                        question.contains("2 ファイル") && detail.contains("削除") && detail.contains(".lightwrite.bak")
                    }
                    SelfTest.check(grep.applying && !grep.applyButton.isEnabled, "Grep checked files apply once")
                    SelfTest.waitUntil({ grep.token == nil }) {
                        func contents(_ url: URL) -> String? { try? String(contentsOf: url, encoding: .utf8) }
                        SelfTest.check(contents(a) == "先頭行\n そのまま\n", "Grep empty replacement deletes")
                        SelfTest.check(contents(a.appendingPathExtension("lightwrite.bak")) == original, "Grep backup")
                        SelfTest.check(contents(b) == original, "Grep unchecked file untouched")
                        SelfTest.check(contents(c) == original && grep.issues.contains { $0.text.contains("c.txt") },
                                       "Grep loading document skipped with details")
                        SelfTest.check(grep.plan == nil && !grep.applyButton.isEnabled && !grep.applying, "Grep cannot apply twice")
                        withExtendedLifetime(loading) {}
                        finish()
                    }
                }
            }
        }
    }
}
