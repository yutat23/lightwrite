import AppKit
import LightWriteCore

/// Multi-file search window with results grouped by file.
final class GrepWindowController: NSWindowController, NSOutlineViewDataSource, NSOutlineViewDelegate, NSWindowDelegate {
    static let shared = GrepWindowController()

    final class FileNode {
        let url: URL
        var hits: [HitBox] = []
        init(url: URL) { self.url = url }
    }

    private let patternField = NSTextField()
    private let folderField = NSTextField()
    private let filesField = NSTextField()
    private let excludeField = NSTextField()
    private let regexCheck = NSButton(checkboxWithTitle: "正規表現", target: nil, action: nil)
    private let caseCheck = NSButton(checkboxWithTitle: "大文字と小文字を区別", target: nil, action: nil)
    private let wordCheck = NSButton(checkboxWithTitle: "単語単位", target: nil, action: nil)
    private let recursiveCheck = NSButton(checkboxWithTitle: "サブフォルダも検索", target: nil, action: nil)
    private let hiddenCheck = NSButton(checkboxWithTitle: "隠しファイルも検索", target: nil, action: nil)
    private let encodingPopup = NSPopUpButton()
    private let searchButton = NSButton(title: "検索", target: nil, action: nil)
    private let stopButton = NSButton(title: "中止", target: nil, action: nil)
    private let statusLabel = NSTextField(labelWithString: "")
    private let spinner = NSProgressIndicator()
    private let outline = NSOutlineView()

    private var files: [FileNode] = []
    private var byURL: [URL: FileNode] = [:]
    private var pendingHits: [GrepHit] = []
    private let lock = NSLock()
    private var flushTimer: Timer?
    private var token: CancelToken?
    private var started = Date()
    private var hitCount = 0
    private var searchedFiles = 0
    private var rootFolder: URL?

    private init() {
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 820, height: 620),
                              styleMask: [.titled, .closable, .miniaturizable, .resizable], backing: .buffered, defer: false)
        window.title = "Grep"
        window.minSize = NSSize(width: 560, height: 360)
        window.setFrameAutosaveName("GrepWindow")
        super.init(window: window)
        window.delegate = self
        buildUI()
        let d = UserDefaults.standard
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
        if let folder { folderField.stringValue = folder.path }
        if folderField.stringValue.isEmpty {
            folderField.stringValue = UserDefaults.standard.string(forKey: "grep.folder") ?? ""
        }
        if let pattern, !pattern.isEmpty { patternField.stringValue = pattern }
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
        folderField.placeholderString = "検索するフォルダ"
        filesField.placeholderString = "*.swift; *.txt（空欄または * ですべて）"
        excludeField.placeholderString = ".git; node_modules"
        let choose = NSButton(title: "選択…", target: self, action: #selector(chooseFolder))
        choose.bezelStyle = .rounded
        for e in [patternField, folderField, filesField, excludeField] { e.lineBreakMode = .byTruncatingHead }
        patternField.target = self
        patternField.action = #selector(startSearch)

        encodingPopup.addItem(withTitle: "文字コード: 自動判別")
        for e in TextEncoding.allCases { encodingPopup.addItem(withTitle: e.displayName) }
        encodingPopup.controlSize = .small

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

        let folderRow = NSStackView(views: [folderField, choose])
        let grid = NSGridView(views: [
            [label("検索:"), patternField],
            [label("フォルダ:"), folderRow],
            [label("ファイル:"), filesField],
            [label("除外:"), excludeField],
        ])
        grid.rowSpacing = 8
        grid.columnSpacing = 8
        grid.column(at: 0).xPlacement = .trailing
        for c in [regexCheck, caseCheck, wordCheck, recursiveCheck, hiddenCheck] { c.controlSize = .small }
        let options = NSStackView(views: [regexCheck, caseCheck, wordCheck, recursiveCheck, hiddenCheck, encodingPopup])
        options.spacing = 14
        let buttons = NSStackView(views: [spinner, statusLabel, NSView(), stopButton, searchButton])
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
            if r == .OK, let url = panel.url { self?.folderField.stringValue = url.path }
        }
    }

    @objc func startSearch() {
        let pattern = patternField.stringValue
        guard !pattern.isEmpty else { NSSound.beep(); return }
        let folder = URL(fileURLWithPath: (folderField.stringValue as NSString).expandingTildeInPath, isDirectory: true)
        var isDir: ObjCBool = false
        guard FileManager.default.fileExists(atPath: folder.path, isDirectory: &isDir), isDir.boolValue else {
            statusLabel.stringValue = "フォルダが見つかりません"
            return
        }
        let d = UserDefaults.standard
        d.set(filesField.stringValue, forKey: "grep.files")
        d.set(excludeField.stringValue, forKey: "grep.exclude")
        d.set(regexCheck.state == .on, forKey: "grep.regex")
        d.set(caseCheck.state == .on, forKey: "grep.case")
        d.set(wordCheck.state == .on, forKey: "grep.word")
        d.set(recursiveCheck.state == .on, forKey: "grep.recursive")
        d.set(hiddenCheck.state == .on, forKey: "grep.hidden")
        d.set(folder.path, forKey: "grep.folder")

        let enc = encodingPopup.indexOfSelectedItem > 0 ? TextEncoding.allCases[encodingPopup.indexOfSelectedItem - 1] : nil
        let opts = GrepOptions(folder: folder,
                               filePatterns: GrepOptions.parsePatterns(filesField.stringValue),
                               excludePatterns: GrepOptions.parsePatterns(excludeField.stringValue),
                               recursive: recursiveCheck.state == .on,
                               search: SearchOptions(regex: regexCheck.state == .on, caseSensitive: caseCheck.state == .on, wholeWord: wordCheck.state == .on),
                               encoding: enc)
        var opts2 = opts
        opts2.includeHidden = hiddenCheck.state == .on
        let search: GrepSearch
        do { search = try GrepSearch(options: opts2, pattern: pattern) } catch {
            statusLabel.stringValue = "⚠︎ \(error.localizedDescription)"
            return
        }
        stopSearch()
        files = []
        byURL = [:]
        hitCount = 0
        rootFolder = folder.resolvingSymlinksInPath()
        outline.reloadData()
        let t = CancelToken()
        token = t
        started = Date()
        spinner.startAnimation(nil)
        stopButton.isEnabled = true
        statusLabel.stringValue = "検索中…"
        flushTimer = Timer.scheduledTimer(withTimeInterval: 0.15, repeats: true) { [weak self] _ in self?.flush() }
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let summary = search.run(cancel: t, onProgress: { n in
                guard let self else { return }
                self.lock.lock(); self.searchedFiles = n; self.lock.unlock()
            }) { hits in
                guard let self else { return }
                self.lock.lock(); self.pendingHits += hits; self.lock.unlock()
            }
            DispatchQueue.main.async { self?.finished(summary, token: t) }
        }
    }

    @objc private func stopSearch() {
        token?.cancel()
    }

    private func flush() {
        lock.lock()
        let hits = pendingHits
        let searched = searchedFiles
        pendingHits.removeAll()
        lock.unlock()
        if token?.isCancelled == false || flushTimer != nil {
            statusLabel.stringValue = "検索中… \(hitCount + hits.count) 件（\(searched) ファイル）"
        }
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
        spinner.stopAnimation(nil)
        stopButton.isEnabled = false
        let secs = String(format: "%.2f", Date().timeIntervalSince(started))
        var text = "\(s.hits) 件（\(s.filesMatched) / \(s.filesSearched) ファイル） \(secs) 秒"
        if s.truncated { text += " ・上限に達しました" }
        if s.cancelled { text += " ・中止しました" }
        if s.skippedBinary > 0 { text += " ・バイナリ \(s.skippedBinary) 件をスキップ" }
        statusLabel.stringValue = text
    }

    // MARK: Outline

    func outlineView(_ outlineView: NSOutlineView, numberOfChildrenOfItem item: Any?) -> Int {
        if item == nil { return files.count }
        return (item as? FileNode)?.hits.count ?? 0
    }

    func outlineView(_ outlineView: NSOutlineView, child index: Int, ofItem item: Any?) -> Any {
        if item == nil { return files[index] }
        return (item as! FileNode).hits[index]
    }

    func outlineView(_ outlineView: NSOutlineView, isItemExpandable item: Any) -> Bool { item is FileNode }

    func outlineView(_ outlineView: NSOutlineView, heightOfRowByItem item: Any) -> CGFloat { item is FileNode ? 24 : 20 }

    func outlineView(_ outlineView: NSOutlineView, viewFor tableColumn: NSTableColumn?, item: Any) -> NSView? {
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
        if let f = item as? FileNode {
            cell.imageView?.image = NSWorkspace.shared.icon(forFile: f.url.path)
            let full = f.url.resolvingSymlinksInPath().path
            let rel = rootFolder.flatMap { root in full.hasPrefix(root.path + "/") ? String(full.dropFirst(root.path.count + 1)) : nil } ?? f.url.path
            let s = NSMutableAttributedString(string: rel, attributes: [.font: NSFont.systemFont(ofSize: 12, weight: .medium)])
            s.append(NSAttributedString(string: "  \(f.hits.count)", attributes: [.font: NSFont.systemFont(ofSize: 11), .foregroundColor: NSColor.secondaryLabelColor]))
            cell.textField?.attributedStringValue = s
        } else if let h = (item as? HitBox)?.hit {
            cell.textField?.attributedStringValue = hitString(h)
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
