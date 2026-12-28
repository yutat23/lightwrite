import AppKit
import LightWriteCore

/// Byte positions are only hints. A file may have changed since the session was saved.
struct DocumentPosition: Codable {
    let anchor: Int
    let head: Int
    let firstLine: Int
    let subRow: Int
    let horizontal: CGFloat

    init(_ editor: EditorView) {
        let selection = editor.model.selections.last ?? Selection(0)
        anchor = selection.anchor
        head = selection.head
        (firstLine, subRow) = editor.topVisibleLine()
        horizontal = editor.scrollOrigin.x
    }

    func restore(in controller: EditorWindowController) {
        let editor = controller.editor
        let table = editor.model.table
        func snap(_ offset: Int) -> Int { TextNavigation.snapToCharacter(table, min(table.length, max(0, offset))) }
        controller.window?.contentView?.layoutSubtreeIfNeeded()
        editor.setSelections([Selection(anchor: snap(anchor), head: snap(head))], scroll: false)
        let line = min(max(0, firstLine), table.lineFeeds)
        editor.scrollToLine(line, subOffset: min(max(0, subRow), editor.layout.rowCount(ofLine: line) - 1))
        editor.scroll(to: NSPoint(x: horizontal, y: editor.scrollOrigin.y))
    }
}

/// An explicit snapshot, independent of AppKit's normal save and discard prompts.
/// Clean files are re-opened from disk; drafts always become untitled documents.
enum EditorSession {
    private static var closed: [(URL, DocumentPosition)] = []
    static var canReopen: Bool { !closed.isEmpty }

    static func rememberClosed(_ url: URL, position: DocumentPosition) {
        closed.removeAll { $0.0 == url }
        closed.append((url, position))
        if closed.count > 32 { closed.removeFirst() }
    }

    static func reopen() {
        guard let (url, position) = closed.popLast() else { return }
        open(url, position: position)
    }

    private static func open(_ url: URL, position: DocumentPosition, entry: Entry? = nil) {
        NSDocumentController.shared.openDocument(withContentsOf: url, display: true) { document, alreadyOpen, error in
            if let error { NSApp.presentError(error); return }
            guard let doc = document as? Document, let wc = doc.editorController, !doc.isDocumentEdited else { return }
            if !alreadyOpen, let entry {
                if doc.encoding != entry.encoding { doc.reopen(with: entry.encoding) }
                doc.model.isReadOnly = entry.readOnly
                wc.diskWatch.updateLabel()
            }
            position.restore(in: wc)
        }
    }

    private struct Entry: Codable {
        let path: String?
        let position: DocumentPosition
        let encoding: TextEncoding
        let bom: Bool
        let lineEnding: LineEnding
        let draft: Bool
        let readOnly: Bool
    }

    static var directory: URL { SettingsStore.shared.supportURL.appendingPathComponent("Session", isDirectory: true) }
    private static let manifest = "session.json"
    static var hasSnapshot: Bool { FileManager.default.fileExists(atPath: directory.appendingPathComponent(manifest).path) }

    /// Stage the entire snapshot before replacing a previous one. Keep large drafts out of the JSON.
    static func save(_ documents: [Document], to directory: URL = directory) throws {
        let fm = FileManager.default
        let next = directory.deletingLastPathComponent().appendingPathComponent(UUID().uuidString, isDirectory: true)
        try fm.createDirectory(at: next, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
        defer { try? fm.removeItem(at: next) }
        var entries: [Entry] = []
        for doc in documents {
            guard let editor = doc.editorController?.editor else { continue }
            editor.unmarkText()
            let draft = doc.isDocumentEdited || doc.fileURL == nil
            if draft {
                let url = next.appendingPathComponent("\(entries.count).txt")
                try TextWriter.write(doc.model.table, to: url, encoding: .utf8, bom: true, lineEnding: .lf)
            }
            entries.append(Entry(path: doc.fileURL?.path, position: DocumentPosition(editor), encoding: doc.encoding,
                                 bom: doc.hasBOM, lineEnding: doc.lineEnding, draft: draft, readOnly: doc.model.isReadOnly))
        }
        guard !entries.isEmpty else { throw CocoaError(.fileNoSuchFile) }
        try JSONEncoder().encode(entries).write(to: next.appendingPathComponent(manifest))
        if fm.fileExists(atPath: directory.path) {
            _ = try fm.replaceItemAt(directory, withItemAt: next)
        } else {
            try fm.moveItem(at: next, to: directory)
        }
    }

    static func restore(from directory: URL = directory) throws {
        let entries = try JSONDecoder().decode([Entry].self, from: Data(contentsOf: directory.appendingPathComponent(manifest)))
        for (index, entry) in entries.enumerated() {
            if entry.draft {
                let draft = directory.appendingPathComponent("\(index).txt")
                let loaded = try TextLoader.load(url: draft, encoding: .utf8)
                guard loaded.invalidSequences == 0 else { throw CocoaError(.fileReadCorruptFile) }
                guard let doc = try NSDocumentController.shared.openUntitledDocumentAndDisplay(true) as? Document,
                      let wc = doc.editorController else { continue }
                doc.encoding = entry.encoding
                doc.hasBOM = entry.bom
                doc.lineEnding = entry.lineEnding
                doc.fileSize = loaded.table.length
                if let path = entry.path {
                    let name = URL(fileURLWithPath: path).lastPathComponent
                    doc.displayName = "\(name)（復元）"
                    doc.languageName = LanguageRegistry.detect(filename: name, firstLine: "")?.name
                }
                doc.model.reset(loaded.table)
                wc.documentDidLoad()
                entry.position.restore(in: wc)
                wc.statusBar.flash("未保存の内容を新規書類として復元しました")
            } else if let path = entry.path {
                open(URL(fileURLWithPath: path), position: entry.position, entry: entry)
            }
        }
    }
}

extension AppDelegate: NSMenuItemValidation {
    func validateMenuItem(_ item: NSMenuItem) -> Bool {
        switch item.action {
        case #selector(reopenClosed(_:)): return EditorSession.canReopen
        case #selector(saveSession(_:)): return !NSDocumentController.shared.documents.isEmpty
        case #selector(restoreSession(_:)): return EditorSession.hasSnapshot
        default: return true
        }
    }

    @objc func reopenClosed(_ sender: Any?) { EditorSession.reopen() }

    @objc func saveSession(_ sender: Any?) {
        let alert = NSAlert()
        alert.messageText = "現在のセッションを保存しますか？"
        alert.informativeText = "開いているファイルのパス、カーソル位置、未保存の本文を次のフォルダに平文で保存します。以前のセッションは置き換わります。\n\(EditorSession.directory.path)"
        alert.addButton(withTitle: "保存")
        alert.addButton(withTitle: "キャンセル")
        guard alert.runModal() == .alertFirstButtonReturn else { return }
        do {
            try EditorSession.save(NSDocumentController.shared.documents.compactMap { $0 as? Document })
            (NSApp.keyWindow?.windowController as? EditorWindowController)?.statusBar.flash("セッションを保存しました")
        } catch { NSApp.presentError(error) }
    }

    @objc func restoreSession(_ sender: Any?) {
        do { try EditorSession.restore() } catch { NSApp.presentError(error) }
    }
}
