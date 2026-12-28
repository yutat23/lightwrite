import AppKit
import LightWriteCore

extension SelfTest {
    static func markdownChecks() {
        let path = FileManager.default.temporaryDirectory.appendingPathComponent("lw-\(UUID().uuidString).md")
        let store = SettingsStore.shared
        let previous = store.settings.markdownOpenInPreview
        func next() {
            store.update { $0.markdownOpenInPreview = previous }
            try? FileManager.default.removeItem(at: path)
            markdownEditorChecks()
        }
        do {
            let bytes = Data("\u{FEFF}# 同名\r\n\r\n前半\r\n\r\n# 同名\r\n\r\n後半 🦉\r\n".utf8)
            try bytes.write(to: path)
            store.update { $0.markdownOpenInPreview = true }
            let doc = try Document(contentsOf: path, ofType: "public.plain-text")
            doc.makeWindowControllers()
            doc.showWindows()
            guard let wc = doc.editorController, let md = wc.markdown else {
                check(false, "detect .md"); doc.close(); next(); return
            }
            check(md.mode == .preview, "open .md directly in preview")
            waitUntil({ md.reader?.document != nil }) {
                let headings = (try? md.reader?.document?.outline()) ?? []
                check(headings.count == 2 && headings[0].start != headings[1].start, "distinct same-name headings")
                md.show(.split)
                if let reader = md.reader { checkWideTable(wc, reader) }
                md.show(.edit)
                check(!doc.isDocumentEdited && (try? Data(contentsOf: path)) == bytes && doc.hasBOM && doc.lineEnding == .crlf,
                      "switch preserves BOM, CRLF, dirty state and bytes")
                md.show(.preview)
                waitUntil({ md.reader?.document != nil }) {
                    try? Data("## 再読み込み後の本文\n".utf8).write(to: path, options: .atomic)
                    wc.reloadFromDisk(nil)
                    waitUntil({ md.reader?.text.string.contains("再読み込み後") == true }) {
                        check(md.reader?.text.string.contains("再読み込み後") == true && !doc.isDocumentEdited, "reload updates visible preview")
                        doc.close()
                        next()
                    }
                }
            }
        } catch {
            check(false, "open Markdown document \(error)")
            next()
        }
    }

    private static func checkWideTable(_ wc: EditorWindowController, _ reader: MarkdownReader) {
        let sample = """
        | 項目 | 説明 |
        | --- | --- |
        | 左端\(String(repeating: "12345", count: 28)) | 右端 |

        本文\(String(repeating: "あいうえお", count: 24))末尾
        """
        guard let preview = try? MarkdownPreview(PieceTable(string: sample), cancel: CancelToken()),
              let container = reader.text.textContainer, let manager = reader.text.layoutManager else {
            check(false, "wide table fixture"); return
        }
        reader.load(preview, source: 0)
        wc.window?.displayIfNeeded()
        func rect(_ word: String) -> NSRect {
            let range = (reader.text.string as NSString).range(of: word)
            guard range.location != NSNotFound else { return .zero }
            let glyphs = manager.glyphRange(forCharacterRange: range, actualCharacterRange: nil)
            return manager.boundingRect(forGlyphRange: glyphs, in: container)
        }
        check(rect("左端").minY == rect("右端").minY && rect("右端").minX > reader.bounds.width
              && reader.text.enclosingScrollView?.hasHorizontalScroller == true, "wide table scrolls without wrapping")
        check(rect("本文").minY < rect("末尾").minY && rect("末尾").maxX <= reader.bounds.width, "body beside table stays wrapped")
        reader.query.stringValue = "右端"
        reader.find(false)
        check(reader.text.visibleRect.minX > 0, "search reveals offscreen table column")
        snapshot(wc, "md-wide")
    }

    private static func markdownEditorChecks() {
        let (doc, wc, ed) = newEditor()
        let sample = """
        # LightWrite の使い方

        日本語の文章と **太字**、~~取り消し線~~、`inline code` を表示します。

        ## 作業リスト

        - [x] 原稿を書く
        - [ ] [リンク](https://example.org) を確認する
        - 分割で仕上がりを確認する

        | 項目 | 内容 | 状態 |
        | --- | --- | --- |
        | 文字 | 日本語 🦉 | 完了 |
        | 保存 | UTF-8 | 確認中 |

        > 原文の文字コードと改行を保持します。

        ```rust
        fn main() { println!("LightWrite"); }
        ```
        """
        let end = NSRange(location: NSNotFound, length: 0)
        let model = ed.model
        func finish() {
            doc.updateChangeCount(.changeCleared)
            doc.close()
            print(failures == 0 ? "ALL PASSED" : "\(failures) FAILURES")
            exit(failures == 0 ? 0 : 1)
        }
        check(wc.markdown == nil, "ordinary text has no Markdown controller")
        wc.setLanguage("Markdown")
        guard let md = wc.markdown else { check(false, "Markdown toolbar"); finish(); return }
        ed.insertText("- [x] 完了", replacementRange: end)
        ed.insertNewline(nil)
        check(model.table.string == "- [x] 完了\n- [ ] ", "continue an unchecked task")
        ed.insertNewline(nil)
        check(model.table.string == "- [x] 完了\n", "exit an empty item")
        ed.setMarkedText("漢字", selectedRange: NSRange(location: 2, length: 0), replacementRange: end)
        ed.insertNewline(nil)
        check(model.table.string.hasSuffix("漢字"), "confirm IME without a new item")
        ed.selectAll(nil)
        ed.insertText(sample, replacementRange: end)
        ed.setSelections([Selection(2..<12)])
        md.performCommand("bold")
        check(model.table.string.hasPrefix("# **LightWrite**"), "format selection")
        ed.undo(nil)
        check(model.table.string == sample, "one undo")
        ed.setSelections([Selection(0)])
        check(md.mode == .edit && md.reader == nil, "edit only has no preview")
        wc.window?.displayIfNeeded()
        snapshot(wc, "md-edit")
        let initial = model.stateID
        wc.toggleSplit(nil)
        md.show(.split)
        waitUntil({ md.reader?.document != nil }) {
            guard let reader = md.reader, let first = reader.document else {
                check(false, "reader created"); finish(); return
            }
            wc.window?.displayIfNeeded()
            check(reader.text.string.contains("☑ 原稿を書く") && !reader.text.string.contains("**太字**"), "display task and bold text")
            check((try? first.outline().count) == 2 && !reader.text.isEditable && reader.text.isSelectable, "outline and selectable reader")
            func column(_ value: String) -> CGFloat {
                let target = (reader.text.string as NSString).range(of: value)
                guard let manager = reader.text.layoutManager, let container = reader.text.textContainer, target.location != NSNotFound else { return -1 }
                let glyphs = manager.glyphRange(forCharacterRange: target, actualCharacterRange: nil)
                return manager.boundingRect(forGlyphRange: glyphs, in: container).minX
            }
            let columns = ["状態", "完了", "確認中"].map(column)
            check(columns[0] > 0 && columns.allSatisfy { abs($0-columns[0]) < 1 }, "aligned table after emoji")
            snapshot(wc, "md-split")
            let original = SettingsStore.shared.settings.appearance
            SettingsStore.shared.update { $0.appearance = .dark }
            wc.window?.displayIfNeeded()
            snapshot(wc, "md-dark")
            SettingsStore.shared.update { $0.appearance = original }
            md.show(.preview)
            wc.window?.displayIfNeeded()
            snapshot(wc, "md-preview")
            reader.zoom(1)
            check(reader.percent == 110 && ed.metrics.font.pointSize == EditorResources.shared.metrics.font.pointSize, "independent zoom")
            reader.zoom(0)
            reader.query.stringValue = "リンク"
            reader.find(false)
            check((reader.text.string as NSString).substring(with: reader.text.selectedRange()) == "リンク", "find rendered text")
            reader.text.copy(nil)
            check(NSPasteboard.lightWrite.string(forType: .string) == "リンク", "copy preview without Markdown syntax")
            md.jumpToSource()
            let head = model.selections.last!.head
            check(md.mode == .split && model.table.string(in: head..<min(head+5,model.table.length)) == "- [ ]", "jump from selection to source")
            check(model.stateID == initial && model.table.string == sample, "switches preserve source")
            md.show(.edit)
            check(wc.panes.count == 2 && wc.panes.allSatisfy { $0.window != nil }, "restore split")
            wc.toggleSplit(nil)
            md.show(.split)
            let current = wc.editor
            current.setSelections([Selection(model.table.length)])
            let start = Date()
            for s in ["\n\n未", "保", "存", "の変更"] { current.insertText(s, replacementRange: end) }
            waitUntil({ md.reader?.text.string.contains("未保存の変更") == true }) {
                wc.window?.displayIfNeeded()
                print(String(format: "markdown typing to visible %.1f ms", Date().timeIntervalSince(start)*1000))
                check(md.reader?.text.string.contains("未保存の変更") == true, "latest unsaved generation")
                md.performCommand("follow")
                check(!md.following, "disable synchronisation")
                model.isReadOnly = true
                let state = model.stateID
                md.performCommand("bold")
                check(model.stateID == state, "read only")
                model.isReadOnly = false
                wc.window?.setContentSize(NSSize(width: 560, height: 680))
                wc.window?.displayIfNeeded()
                snapshot(wc, "md-narrow")
                if let reader = md.reader {
                    check(reader.bounds.width > 520 && reader.bounds.height < 400, "narrow view stacks vertically")
                }
                md.show(.edit)
                wc.window?.setContentSize(NSSize(width: 960, height: 680))
                let long = String(repeating: sample + "\n\n", count: 1_050_000/sample.utf8.count + 1)
                model.reset(PieceTable(string: long))
                md.show(.split)
                check(md.reader?.document == nil && md.reader?.text.string.contains("手動更新") == true, "manual before snapshot")
                md.refresh()
                waitUntil({ md.reader?.document != nil }) {
                    check((md.reader?.page?.count ?? 0) > 1, "explicit refresh produces bounded pages")
                    md.show(.edit)
                    model.reset(PieceTable(string: String(repeating: String(repeating: "x", count: 1023) + "\n", count: MarkdownPreview.maxBytes/1024+1)))
                    md.show(.preview)
                    check(md.mode == .edit && md.reader == nil, "skip oversized preview")
                    model.reset(PieceTable(string: String(repeating: sample + "\n\n", count: 102_400/sample.utf8.count+1)))
                    wc.window?.displayIfNeeded()
                    DispatchQueue.main.asyncAfter(deadline: .now()+0.1) {
                        section("markdown 100 KiB edit")
                        func cycle(_ n: Int) {
                            let start = Date()
                            md.show(.split)
                            waitUntil({ md.reader?.document != nil }) {
                                wc.window?.displayIfNeeded()
                                print(String(format: "markdown cycle %d open %.1f ms, %.1f MiB", n, Date().timeIntervalSince(start)*1000, footprintMB()))
                                let old = md.reader
                                md.show(.edit)
                                wc.window?.displayIfNeeded()
                                DispatchQueue.main.asyncAfter(deadline: .now()+0.08) { [weak old] in
                                    check(old == nil && md.reader == nil, "release preview \(n)")
                                    section("markdown cycle \(n) closed")
                                    if n < 5 { cycle(n+1); return }
                                    md.show(.split)
                                    md.refresh()
                                    wc.setLanguage(nil)
                                    waitUntil({ wc.markdown == nil }) {
                                        check(md.reader == nil && wc.markdown == nil, "cancel on language change")
                                        finish()
                                    }
                                }
                            }
                        }
                        cycle(1)
                    }
                }
            }
        }
    }
}

extension SelfTest {
    /// Run in a fresh process, without the large-document rejection or screenshot scenarios.
    static func markdownBench(_ path: String) {
        guard let sample = try? String(contentsOfFile: path, encoding: .utf8) else { exit(1) }
        let (doc, wc, ed) = newEditor()
        doc.fileURL = URL(fileURLWithPath: path)
        let model = ed.model
        model.reset(PieceTable(string: sample))
        wc.setLanguage("Markdown")
        ed.setSelections([Selection(0)])
        wc.window?.displayIfNeeded()
        guard let md = wc.markdown else { exit(1) }
        func onceDisplayed(_ start: Date, _ ready: @escaping () -> Bool, _ done: @escaping (Double) -> Void) {
            func poll() {
                if ready() {
                    wc.window?.displayIfNeeded()
                    done(Date().timeIntervalSince(start) * 1000)
                } else if Date().timeIntervalSince(start) > 12 { print("timeout"); exit(1) }
                else { DispatchQueue.main.asyncAfter(deadline: .now()+0.002, execute: poll) }
            }
            poll()
        }
        func cycle(_ i: Int) {
            let start = Date()
            md.show(.split)
            if sample.utf8.count > MarkdownPreview.autoLimit { md.refresh() }
            onceDisplayed(start, { md.reader?.document != nil && md.reader?.images.pending == false }) { elapsed in
                if let expected = ProcessInfo.processInfo.environment["LIGHTWRITE_EXPECT_IMAGES"].flatMap(Int.init),
                   let reader = md.reader {
                    let count = reader.text.string.filter { $0 == "\u{fffc}" }.count
                    guard count == expected, reader.images.thumbnails.count == expected else {
                        print("image count mismatch", count, reader.images.thumbnails.count); exit(1)
                    }
                    if i == 1 {
                        snapshot(reader, "markdown-images", in: reader.bounds)
                        if let loc = reader.text.string.range(of: "画像の後の本文") {
                            reader.query.stringValue = "画像の後の本文"
                            reader.find(false)
                            guard reader.text.selectedRange() == NSRange(loc, in: reader.text.string) else {
                                print("search after image failed"); exit(1)
                            }
                        }
                    }
                }
                print(String(format: "md open %d %.2f ms %.2f MiB", i, elapsed, footprintMB()))
                let typed = Date()
                let label = "改訂\(i)"
                ed.setSelections([Selection(2)])
                ed.insertText(label, replacementRange: NSRange(location: NSNotFound, length: 0))
                wc.window?.displayIfNeeded()
                let input = Date().timeIntervalSince(typed)*1000
                if model.table.length > MarkdownPreview.autoLimit { md.refresh() }
                onceDisplayed(typed, { md.reader?.text.string.contains(label) == true }) { total in
                    print(String(format: "md input %d %.2f ms %.2f ms %.2f MiB", i, input, total, footprintMB()))
                    let old = md.reader
                    let cache = old?.images
                    let image = cache?.thumbnails.values.first
                    md.show(.edit)
                    wc.window?.displayIfNeeded()
                    DispatchQueue.main.asyncAfter(deadline: .now()+0.5) { [weak old, weak image, weak cache] in
                        print(String(format: "md closed %d %.2f MiB", i, footprintMB()))
                        guard old == nil, md.reader == nil, cache == nil, image == nil else {
                            print("retained reader", old != nil, "cache", cache != nil, "image", image != nil)
                            exit(1)
                        }
                        if i < 5 { cycle(i+1); return }
                        doc.updateChangeCount(.changeCleared)
                        doc.close()
                        print("ALL PASSED")
                        exit(0)
                    }
                }
            }
        }
        DispatchQueue.main.asyncAfter(deadline: .now()+0.3) {
            print(String(format: "md edit %d bytes %.2f MiB", sample.utf8.count, footprintMB()))
            cycle(1)
        }
    }
}
