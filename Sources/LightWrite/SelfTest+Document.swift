import AppKit
import LightWriteCore

extension SelfTest {
    static func documentScenarios(then done: @escaping () -> Void) {
        section("Document tools")
        let (doc, wc, editor) = newEditor()
        doc.encoding = .utf8
        doc.lineEnding = .lf
        let sample = String(repeating: "日本語\n", count: 100)
        editor.model.apply([TextEdit(0..<0, sample)])
        let menuItem = NSMenuItem()
        editor.setSelections([Selection(10)])
        wc.bookmark(menuItem)
        editor.setSelections([Selection(0)])
        menuItem.tag = 1
        wc.bookmark(menuItem)
        check(editor.model.selections.last?.head == 10 && doc.annotations.bookmarks == [1], "bookmark jumps to Japanese line")
        menuItem.tag = 3
        wc.bookmark(menuItem)
        editor.setSelections([Selection(anchor: 0, head: 6)])
        menuItem.tag = 1
        wc.mark(menuItem)
        editor.display()
        check(doc.annotations.markers.first?.word == "日本", "marker uses selected text")
        wc.mark(menuItem)
        check(doc.annotations.markers.isEmpty, "same marker toggles off")
        wc.toggleSplit(nil)
        wc.window?.contentView?.layoutSubtreeIfNeeded()
        wc.editor.scrollToLine(60, subOffset: 0)
        check(wc.panes.count == 2 && wc.editor !== editor && editor.scrollOrigin.y != wc.editor.scrollOrigin.y,
              "split panes scroll independently")
        wc.editor.model.apply([TextEdit(0..<0, "先頭\n")])
        check(editor.model.table.lineCount == 102 && editor.layout.totalRows == 102, "split panes share edits and refresh layout")
        editor.undo(nil)
        check(wc.editor.model.table.string == sample, "split panes share undo history")
        wc.toggleSplit(nil)
        check(wc.panes.count == 1 && wc.editor === editor, "closing split retains the editor")
        editor.setSelections([Selection(10)])
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("lw-session-\(UUID().uuidString)")
        let url = root.appendingPathComponent("tail.log")
        let session = root.appendingPathComponent("Session")
        do {
            try FileManager.default.createDirectory(at: root, withIntermediateDirectories: false)
            try EditorSession.save([doc], to: session)
            try EditorSession.save([doc], to: session)
            try EditorSession.restore(from: session)
            let restored = NSDocumentController.shared.documents.compactMap { $0 as? Document }.first { $0 !== doc && $0.model.table.string == sample }
            check(restored?.isDocumentEdited == true && restored?.fileURL == nil && restored?.model.selections == [Selection(10)],
                  "session restores the unsaved draft and cursor as a new document")
            restored?.updateChangeCount(.changeCleared)
            restored?.close()
        } catch { check(false, "session snapshot: \(error)") }
        doc.save(to: url, ofType: "public.plain-text", for: .saveAsOperation) { error in
            guard error == nil else { check(false, "cannot create log fixture"); done(); return }
            wc.copyFilePath(nil)
            check(NSPasteboard.lightWrite.string(forType: .string) == url.path, "copy file path")
            wc.toggleReadOnly(nil)
            editor.model.apply([TextEdit(0..<0, "bad")])
            editor.model.replaceAll(with: PieceTable(string: "bad"), selections: [Selection(0)])
            editor.undo(nil)
            check(editor.model.isReadOnly && editor.model.table.string == sample && !doc.isDocumentEdited,
                  "read-only blocks edits, replace-all and undo")
            wc.toggleReadOnly(nil)
            wc.toggleFollow(nil)
            editor.scroll(to: .zero)
            check(wc.diskWatch.paused, "scrolling away from the end pauses follow")
            do {
                let out = try FileHandle(forWritingTo: url)
                defer { try? out.close() }
                try out.seekToEnd()
                try out.write(contentsOf: Data("追記\n".utf8))
            } catch { check(false, "append: \(error)") }
            wc.diskWatch.check()
            waitUntil({ editor.model.table.lineCount == 102 }, timeout: 4) {
                check(wc.diskWatch.paused && editor.model.table.string == sample + "追記\n" && !doc.isDocumentEdited,
                      "paused follow consumes appends without dirtying the file")
                wc.pauseFollow(nil)
                try? Data("rotated\n".utf8).write(to: url, options: .atomic)
                wc.diskWatch.check()
                waitUntil({ editor.model.table.lineCount == 2 }, timeout: 4) {
                    check(editor.model.table.string == "rotated\n" && !doc.isDocumentEdited, "follow reads a rotated file")
                    wc.toggleFollow(nil)
                    check(!editor.model.isReadOnly, "stopping follow restores the previous editing mode")
                    editor.setSelections([Selection(3)])
                    wc.window?.performClose(nil)
                    check(EditorSession.canReopen, "closing a file records its position")
                    EditorSession.reopen()
                    waitUntil({ NSDocumentController.shared.document(for: url)?.windowControllers.isEmpty == false }, timeout: 4) {
                        let reopened = NSDocumentController.shared.document(for: url) as? Document
                        check(reopened?.model.selections == [Selection(3)], "reopening a closed file restores the cursor")
                        guard let reopened, let window = reopened.editorController else { done(); return }
                        try? Data("変更済み\n".utf8).write(to: url, options: .atomic)
                        window.diskWatch.check()
                        waitUntil({ window.window?.subtitle.contains("外部") == true }, timeout: 4) {
                            check(window.window?.subtitle.contains("外部") == true && reopened.model.table.string == "rotated\n",
                                  "external changes are reported without replacing editor contents")
                            window.reloadFromDisk(nil)
                            check(reopened.model.table.string == "変更済み\n" && !reopened.isDocumentEdited,
                                  "manual reload accepts the external change")
                            reopened.close()
                            try? FileManager.default.removeItem(at: root)
                            done()
                        }
                    }
                }
            }
        }
    }
}
