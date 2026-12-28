import AppKit
import LightWriteCore

/// File identity matters when a logger rotates files or a save replaces the original.
struct DiskStamp: Equatable, Sendable {
    let device: dev_t
    let inode: ino_t
    let size: Int
    let modified: Date

    init?(_ url: URL) {
        var s = stat()
        guard url.withUnsafeFileSystemRepresentation({ $0.map { stat($0, &s) } }) == 0,
              (s.st_mode & S_IFMT) == S_IFREG, let size = Int(exactly: s.st_size) else { return nil }
        device = s.st_dev
        inode = s.st_ino
        self.size = size
        modified = Date(timeIntervalSince1970: Double(s.st_mtimespec.tv_sec) + Double(s.st_mtimespec.tv_nsec) / 1e9)
    }
}

/// Watches the path, not a single open file handle. A missing file during rotation is retried.
final class DocumentWatch {
    private weak var owner: EditorWindowController?
    private var timer: Timer?
    private var checking = false
    private var presenting = false
    private var wasReadOnly = false
    private var addedLines = 0
    private var notice = ""
    private(set) var following = false
    private(set) var paused = false

    deinit { timer?.invalidate() }

    func start(_ owner: EditorWindowController) {
        self.owner = owner
        timer?.invalidate()
        if following { setFollowing(false) }
        notice = ""
        updateLabel()
        guard owner.doc?.fileURL != nil else { return }
        let t = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in
            guard let self, self.following || self.owner?.window?.isKeyWindow == true else { return }
            self.check()
        }
        t.tolerance = 0.2
        timer = t
    }

    func setFollowing(_ on: Bool) {
        guard let owner, let doc = owner.doc, following != on else { return }
        if on {
            owner.editor.unmarkText()
            guard doc.fileURL != nil, !doc.isDocumentEdited else {
                owner.statusBar.flash("ログ追従を開始するには、先にファイルを保存してください")
                return
            }
            wasReadOnly = doc.model.isReadOnly
        }
        following = on
        paused = false
        addedLines = 0
        doc.model.isReadOnly = on || wasReadOnly
        if on {
            owner.editor.setSelections([Selection(doc.model.table.length)], scroll: false)
            showEnd()
            check()
        }
        updateLabel()
    }

    func togglePause() {
        guard following else { return }
        paused.toggle()
        addedLines = 0
        if !paused { showEnd() }
        updateLabel()
    }

    func scrolled() {
        guard !presenting, following, !paused, let editor = owner?.editor else { return }
        if editor.visibleRows().upperBound < editor.layout.totalRows { togglePause() }
    }

    private func showEnd() {
        guard let editor = owner?.editor else { return }
        let y = CGFloat(editor.layout.totalRows) * editor.lineHeight + editor.topInset * 2 - editor.bounds.height
        editor.scroll(to: NSPoint(x: editor.scrollOrigin.x, y: max(0, y)))
    }

    func updateLabel() {
        guard let owner else { return }
        var labels: [String] = []
        if following { labels.append(paused ? "追従を一時停止中（+\(addedLines) 行）" : "ログ追従中") }
        if owner.editor.model.isReadOnly { labels.append("読み取り専用") }
        if !notice.isEmpty { labels.append(notice) }
        let title = labels.joined(separator: " ・ ")
        if owner.window?.subtitle != title { owner.window?.subtitle = title }
    }

    func check() {
        guard !checking, let doc = owner?.doc, let url = doc.fileURL else { return }
        checking = true
        let old = doc.diskStamp
        let canFollow = following && !doc.isDocumentEdited
        let generation = doc.model.generation
        let table = doc.model.table
        let encoding = doc.encoding
        let ending = doc.lineEnding
        let bom = doc.hasBOM
        let canAppend = encoding == .utf8 && !doc.mixedLineEndings && doc.invalidSequences == 0
        DispatchQueue.global(qos: .utility).async { [weak self, weak doc] in
            let now = DiskStamp(url)
            let update = Result { () throws -> (contents: LoadedText, appended: Bool)? in
                guard canFollow, let now, now != old else { return nil }
                if canAppend, let old, var appended = try Self.append(to: table, ending: ending, at: url, old: old, now: now) {
                    appended.hasBOM = bom
                    return (appended, true)
                }
                let loaded = try TextLoader.load(url: url, encoding: encoding)
                guard DiskStamp(url) == now else { throw TextIOError.modifiedDuringLoad(url.path) }
                return (loaded, false)
            }
            DispatchQueue.main.async {
                guard let self else { return }
                self.checking = false
                guard let doc, self.owner?.doc === doc, doc.fileURL == url, doc.diskStamp == old else { return }
                defer { self.updateLabel() }
                guard let now else { self.notice = "ファイルが見つかりません"; return }
                guard now != old else { self.notice = ""; return }
                guard let owner = self.owner, self.following, canFollow, doc.model.isReadOnly,
                      !doc.isDocumentEdited, doc.model.generation == generation else {
                    self.notice = "外部で変更されました（⌘R で再読み込み）"
                    return
                }
                guard case .success(let value?) = update else {
                    self.notice = "読み込みを再試行中"
                    return
                }
                self.notice = ""
                self.presenting = true
                defer { self.presenting = false }
                let wasLarge = doc.isLarge
                let sels = doc.model.selections
                let origin = owner.editor.scrollOrigin
                let newTable = value.contents.table
                doc.acceptDiskContents(value.contents, stamp: now)
                // Only a full read verifies every byte. Keep AppKit's overwrite warning for
                // edits after incremental following, which checks just the previous tail.
                if !value.appended { doc.fileModificationDate = now.modified }
                if !wasLarge && doc.isLarge {
                    owner.languageDidChange()
                    for pane in owner.panes { pane.wrapEnabled = false }
                }
                if self.paused { self.addedLines += max(0, newTable.lineCount - table.lineCount) }
                if !self.paused && sels.allSatisfy(\.isEmpty) {
                    owner.editor.setSelections([Selection(newTable.length)], scroll: false)
                } else {
                    let keep = value.appended ? sels : [Selection(TextNavigation.snapToCharacter(newTable, min(newTable.length, sels.last?.head ?? 0)))]
                    owner.editor.setSelections(keep, scroll: false)
                }
                if self.paused { owner.editor.scroll(to: origin) } else { self.showEnd() }
            }
        }
    }

    /// Read only the new bytes of an ordinary UTF-8 log. Check the previous tail so truncate-and-
    /// regrow on the same inode is not mistaken for an append. Other encodings use the full loader.
    static func append(to table: PieceTable, ending: LineEnding, at url: URL, old: DiskStamp, now: DiskStamp) throws -> LoadedText? {
        let length = now.size - old.size
        guard old.device == now.device, old.inode == now.inode, length > 0, length <= 8 << 20 else { return nil }
        let handle = try FileHandle(forReadingFrom: url)
        defer { try? handle.close() }
        let overlap = min(old.size, 4096)
        try handle.seek(toOffset: UInt64(old.size - overlap))
        let data = try handle.read(upToCount: overlap + length) ?? Data()
        guard data.count == overlap + length, let current = DiskStamp(url),
              current.device == now.device, current.inode == now.inode, current.size >= now.size else { return nil }
        if overlap > 0 {
            let prior = data.prefix(overlap)
            guard prior.last != 13 else { return nil } // a CRLF may straddle the two reads
            let head = prior.drop(while: { $0 & 0xc0 == 0x80 })
            let tail = try TextLoader.load(data: Array(head), encoding: .utf8)
            let n = tail.table.length
            guard n <= table.length, tail.invalidSequences == 0,
                  tail.table.bytes(in: 0..<n) == table.bytes(in: (table.length - n)..<table.length) else { return nil }
        }
        var extra = try TextLoader.load(data: Array(data.suffix(length)), encoding: .utf8)
        guard extra.invalidSequences == 0, !extra.hasBOM, !extra.mixedLineEndings else { return nil }
        if table.lineFeeds > 0 {
            guard extra.table.lineFeeds == 0 || extra.lineEnding == ending else { return nil }
            extra.lineEnding = ending
        }
        let temp = TextModel(table: table)
        temp.apply([TextEdit(table.length..<table.length, extra.table.string)])
        extra.table = temp.table
        return extra
    }
}

extension EditorWindowController {
    @objc func toggleReadOnly(_ sender: Any?) {
        guard let doc, !diskWatch.following else { return }
        editor.unmarkText()
        guard !doc.isDocumentEdited || doc.model.isReadOnly else {
            statusBar.flash("読み取り専用にするには先に保存してください")
            return
        }
        doc.model.isReadOnly.toggle()
        diskWatch.updateLabel()
    }

    @objc func toggleFollow(_ sender: Any?) { diskWatch.setFollowing(!diskWatch.following) }
    @objc func pauseFollow(_ sender: Any?) { diskWatch.togglePause() }

    @objc func reloadFromDisk(_ sender: Any?) {
        guard let doc, let url = doc.fileURL else { return }
        editor.unmarkText()
        let position = DocumentPosition(editor)
        do {
            if doc.isDocumentEdited {
                let alert = NSAlert()
                alert.messageText = "未保存の変更を破棄して再読み込みしますか？"
                alert.addButton(withTitle: "キャンセル")
                alert.addButton(withTitle: "破棄して再読み込み")
                guard alert.runModal() == .alertSecondButtonReturn else { return }
            }
            try doc.revert(toContentsOf: url, ofType: doc.fileType ?? "public.plain-text")
            position.restore(in: self)
        } catch { presentError(error) }
    }
}
