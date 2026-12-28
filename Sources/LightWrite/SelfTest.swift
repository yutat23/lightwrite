import AppKit
import LightWriteCore

/// In-app scenario tests and benchmarks, run with `LIGHTWRITE_SELFTEST=1` (optionally
/// `LIGHTWRITE_BENCH_FILE=/path` and `LIGHTWRITE_SNAPSHOT_DIR=/dir`). Prints results and exits.
enum SelfTest {
    static var failures = 0

    static func check(_ c: Bool, _ msg: String) {
        if !c { failures += 1; print("  ✗ \(msg)") } else { print("  ✓ \(msg)") }
    }

    static func section(_ name: String) {
        print("\(name)  [footprint \(String(format: "%.1f", footprintMB())) MB]")
    }

    static func footprintMB() -> Double {
        var info = task_vm_info_data_t()
        var count = mach_msg_type_number_t(MemoryLayout<task_vm_info_data_t>.size / MemoryLayout<integer_t>.size)
        let kr = withUnsafeMutablePointer(to: &info) {
            $0.withMemoryRebound(to: integer_t.self, capacity: Int(count)) { task_info(mach_task_self_, task_flavor_t(TASK_VM_INFO), $0, &count) }
        }
        return kr == KERN_SUCCESS ? Double(info.phys_footprint) / 1_048_576 : -1
    }

    static func snapshot(_ wc: EditorWindowController, _ name: String) {
        guard let view = wc.window?.contentView else { return }
        snapshot(view, name, in: view.bounds)
    }

    static func snapshot(_ view: NSView, _ name: String, in rect: NSRect) {
        guard let dir = ProcessInfo.processInfo.environment["LIGHTWRITE_SNAPSHOT_DIR"] else { return }
        view.layoutSubtreeIfNeeded()
        guard let rep = view.bitmapImageRepForCachingDisplay(in: rect) else { return }
        view.cacheDisplay(in: rect, to: rep)
        try? rep.representation(using: .png, properties: [:])?.write(to: URL(fileURLWithPath: dir).appendingPathComponent("\(name).png"))
    }

    static func runIfRequested() {
        let env = ProcessInfo.processInfo.environment
        guard env["LIGHTWRITE_SELFTEST"] != nil else { return }
        setvbuf(stdout, nil, _IONBF, 0)
        print("startup footprint: \(String(format: "%.1f", footprintMB())) MB")
        DispatchQueue.main.async {
            if let path = env["LIGHTWRITE_MD_BENCH"] {
                markdownBench(path)
            } else if env["LIGHTWRITE_SELFTEST"] == "markdown" {
                markdownChecks()
            } else if env["LIGHTWRITE_SELFTEST"] == "fonts" {
                fontPickerChecks()
                print(failures == 0 ? "ALL PASSED" : "\(failures) FAILURES")
                exit(failures == 0 ? 0 : 1)
            } else if let path = env["LIGHTWRITE_BENCH_FILE"] { bench(path) }
            else { GrepWindowController.testReplacement { documentScenarios(then: scenarios) } }
        }
    }

    static func newEditor() -> (Document, EditorWindowController, EditorView) {
        let doc = try! NSDocumentController.shared.openUntitledDocumentAndDisplay(true) as! Document
        let wc = doc.editorController!
        wc.window?.makeKeyAndOrderFront(nil)
        wc.window?.makeFirstResponder(wc.editor)
        return (doc, wc, wc.editor)
    }

    private static func fontPickerChecks() {
        section("Font picker")
        let model = SettingsModel()
        let original = model.s
        defer { model.s = original }
        model.s = AppSettings()
        check(model.s.showMonospacedFontsOnly, "default filter is on")
        let legacy = AppSettings.decodeMerging(Data(#"{"fontName":"Helvetica"}"#.utf8))
        check(legacy?.showMonospacedFontsOnly == true && legacy?.fontName == "Helvetica", "old settings keep their font")
        let filtered = Set(model.fontChoices)
        model.s.showMonospacedFontsOnly = false
        check(Set(model.fontChoices) == Set(NSFontManager.shared.availableFontFamilies), "all installed families")
        check(filtered.isStrictSubset(of: Set(model.fontChoices)), "font filter narrows the list")
        guard let name = ["Niji Type", "Helvetica", "Arial"].first(where: { model.fontChoices.contains($0) && !filtered.contains($0) }) else {
            check(false, "proportional font available")
            return
        }
        let (doc, wc, ed) = newEditor()
        defer { doc.updateChangeCount(.changeCleared); doc.close() }
        let sample = "WWWiii 0123456789"
        let text = sample + "\ni\tW\n\(name)  日本語と英数字 ABC abc 123\nLightWrite v0.3.0"
        ed.insertText(text, replacementRange: NSRange(location: NSNotFound, length: 0))
        let fixed = ed.layout.entry(0).layout.totalCells
        ed.wrapEnabled = true
        model.s.useLigatures = true
        model.fontFamily = name
        let selected = model.s.font()
        check(selected.familyName == name && model.fontFamily == name, "selected \(name) resolves to \(selected.fontName)")
        wc.window?.displayIfNeeded()
        check(ed.metrics.proportional && ed.layout.params.proportional, "switching fonts updates wrap parameters")
        let entry = ed.layout.entry(0)
        let row = ed.rowRender(line: 0, sub: 0, entry: entry, clip: 0, rowCells: entry.layout.totalCells)
        let xs = row.runs.flatMap { $0.positions.map(\.x) }
        var expected: [CGFloat] = [0]
        for ch in sample {
            let line = CTLineCreateWithAttributedString(NSAttributedString(string: String(ch), attributes: [.font: selected]))
            expected.append(expected.last! + CTLineGetTypographicBounds(line, nil, nil, nil))
        }
        let actual = CGFloat(entry.layout.totalCells) * ed.cellWidth
        print(String(format: "  %@  %.3f pt (Core Text %.3f pt)", sample, actual, expected.last!))
        check(abs(actual - expected.last!) < 0.05, "natural advances without a fixed ASCII gap")
        check(xs.count == sample.count && zip(xs, expected).allSatisfy { abs($0 - $1) < 0.05 }, "glyph origins match advances")
        let origin = ed.caretPoint(0)
        check(expected.enumerated().allSatisfy { i, x in
            let point = ed.caretPoint(i)
            return abs(point.x - origin.x - x) < 0.05 && ed.offset(at: NSPoint(x: point.x, y: point.y + 1)) == i
        }, "every caret and mouse position round-trips")
        check(ed.layout.cellAndRow(ed.layout.entry(1), byte: 2).cell == ed.cellsPerHalf * 4, "tab aligns to four spaces")
        let box = ed.layout.byteRange(entry, cells: ed.visualPos(of: 3).cell, ed.visualPos(of: 6).cell)
        check(box.0 == 3..<6, "rectangular selection covers the three narrow letters")
        ed.setSelections([Selection(anchor: 3, head: 3)])
        let buttons = wc.statusBar.subviews.compactMap { $0 as? NSStackView }.flatMap(\.arrangedSubviews).compactMap { $0 as? NSButton }
        check(buttons.contains { $0.title == "行 1, 桁 4" }, "status follows text columns")
        ed.setSelections([Selection(anchor: text.utf8.count, head: text.utf8.count)])
        snapshot(ed, "proportional", in: NSRect(x: 0, y: 0, width: 336, height: ed.rowY(4) + 6))
        model.s.fullWidthGrid = true
        check(ed.layout.entry(0).layout.totalCells == entry.layout.totalCells, "full-width grid leaves ASCII advances intact")
        model.s.fullWidthGrid = false
        let mixed = ed.layout.entry(2)
        let line = CTLineCreateWithAttributedString(NSAttributedString(string: String(decoding: mixed.bytes, as: UTF8.self), attributes: [.font: selected, .kern: 0, .ligature: 0]))
        check(abs(CGFloat(mixed.layout.totalCells) * ed.cellWidth - CTLineGetTypographicBounds(line, nil, nil, nil)) < 0.2, "mixed Japanese and Latin advances")
        let data = try? Data(contentsOf: SettingsStore.shared.settingsURL)
        check(data.flatMap(AppSettings.decodeMerging) == model.s, "selected face and filter persist together")
        model.s.showMonospacedFontsOnly = true
        check(!model.fontChoices.contains(name) && model.s.fontName == selected.fontName, "filter does not change the font")
        model.fontFamily = ""
        check(model.s.fontName.isEmpty, "system font restored")
        check(!ed.layout.params.proportional && ed.layout.entry(0).layout.totalCells == fixed, "fixed grid restored")
    }

    static func scenarios() {
        fontPickerChecks()
        let (doc, wc, ed) = newEditor()
        let none = NSRange(location: NSNotFound, length: 0)
        let u = Double(FontMetrics.cellsPerHalf)
        var text: String { ed.model.table.string }

        section("Typing and IME")
        ed.insertText("hello", replacementRange: none)
        check(text == "hello", "typed text")
        ed.setMarkedText("にほんご", selectedRange: NSRange(location: 4, length: 0), replacementRange: none)
        check(text == "hello" && ed.hasMarkedText(), "marked text kept out of the buffer")
        check(ed.markedRange() == NSRange(location: 5, length: 4), "markedRange in document UTF-16")
        check(ed.selectedRange() == NSRange(location: 9, length: 0), "selectedRange at end of composition")
        check(ed.attributedSubstring(forProposedRange: NSRange(location: 3, length: 6), actualRange: nil)?.string == "loにほんご", "virtual document substring")
        let rect = ed.firstRect(forCharacterRange: NSRange(location: 9, length: 0), actualRange: nil)
        check(rect.width > 0 && rect.origin.x > 0, "firstRect for candidate window")
        ed.setMarkedText("日本語", selectedRange: NSRange(location: 0, length: 3), replacementRange: none)
        ed.insertText("日本語", replacementRange: none)
        check(text == "hello日本語" && !ed.hasMarkedText(), "composition committed")
        ed.undo(nil)
        check(text == "hello", "undo removes committed text")
        ed.redo(nil)
        check(text == "hello日本語", "redo")
        // Reconversion: IME replaces the selected word.
        ed.setSelections([Selection(anchor: 5, head: 14)])
        ed.setMarkedText("にほんご", selectedRange: NSRange(location: 4, length: 0), replacementRange: NSRange(location: 5, length: 3))
        ed.insertText("ニホンゴ", replacementRange: none)
        check(text == "helloニホンゴ", "reconversion replaces the range")

        section("Editing commands")
        ed.selectAll(nil)
        ed.insertText("    abc", replacementRange: none)
        ed.insertNewline(nil)
        check(text == "    abc\n    ", "auto indent")
        ed.selectAll(nil)
        ed.insertText("abc\ndef\nghi", replacementRange: none)
        ed.setSelections([Selection(1), Selection(5), Selection(9)])
        ed.insertText("_", replacementRange: none)
        check(text == "a_bc\nd_ef\ng_hi", "multi-cursor typing")
        ed.deleteBackward(nil)
        check(text == "abc\ndef\nghi", "multi-cursor delete")
        ed.setSelections([Selection(5)])
        ed.moveLineUp(nil)
        check(text == "def\nabc\nghi", "move line up")
        ed.duplicateLine(nil)
        check(text == "def\ndef\nabc\nghi", "duplicate line")
        ed.deleteLine(nil)
        check(text == "def\nabc\nghi", "delete line")
        ed.undo(nil); ed.undo(nil); ed.undo(nil)
        check(text == "abc\ndef\nghi", "undo line operations")

        section("Brackets, occurrences and lines")
        func set(_ s: String, _ sels: [Selection]) {
            ed.selectAll(nil)
            ed.insertText(s, replacementRange: none)
            ed.setSelections(sels)
        }
        let ranges = { ed.model.selections.map(\.range) }
        set("f(a, [b]) f x", [Selection(1)])
        ed.goToBracket(nil)
        check(ranges() == [8..<8], "go to the partner")
        ed.goToBracket(nil)
        check(ranges() == [1..<1], "and back")
        ed.setSelections([Selection(6)])
        ed.selectInBrackets(nil)
        check(ranges() == [6..<7], "select between the brackets")
        ed.selectInBrackets(nil)
        ed.selectInBrackets(nil)
        check(ranges() == [2..<8], "grow to the pair around it")
        ed.setSelections([Selection(anchor: 10, head: 11)])
        ed.selectAllOccurrences(nil)
        check(Set(ranges()) == [0..<1, 10..<11], "select every occurrence")
        ed.insertText("go", replacementRange: none)
        check(text == "go(a, [b]) go x", "and type over them all")
        set("a a a a", [Selection(anchor: 0, head: 1)])
        for _ in 0..<3 { ed.selectNextOccurrence(nil) }
        check(ranges().count == 4, "add the next occurrence past those selected")
        set("one\n  two\nthree", [Selection(0)])
        ed.joinLines(nil)
        check(text == "one two\nthree", "join lines")
        set("b\nc\na", [])
        ed.selectAll(nil)
        ed.sortLinesDescending(nil)
        check(text == "c\nb\na", "sort descending")
        ed.selectAll(nil)
        ed.reverseLines(nil)
        check(text == "a\nb\nc", "reverse lines")
        let tab = ed.layout.params.tabWidth
        set("\tx\ty\n" + String(repeating: " ", count: tab + 1) + "z", [])
        ed.selectAll(nil)
        ed.tabsToSpaces(nil)
        let spaces = String(repeating: " ", count: tab)
        check(text == spaces + "x\ty\n" + spaces + " z", "indent with spaces, tabs in the text kept")
        ed.selectAll(nil)
        ed.spacesToTabs(nil)
        check(text == "\tx\ty\n\t z", "indent with tabs")
        SettingsStore.shared.update { $0.autoPairs = true }
        set("", [])
        for c in ["(", "\"", "a", "\"", ")"] { ed.insertText(c, replacementRange: none) }
        check(text == "(\"a\")" && ranges() == [5..<5], "automatic pairs")
        set("", [])
        ed.insertText("[", replacementRange: none)
        ed.deleteBackward(nil)
        check(text.isEmpty, "backspace in an empty pair")
        SettingsStore.shared.update { $0.autoPairs = false }
        ed.insertText("(", replacementRange: none)
        check(text == "(", "no pairs when turned off")
        check("a\r\nb\rc\n".normalizedNewlines == "a\nb\nc\n", "dropped text has LF only")
        set("abc\ndef\nghi", [])

        set(String(repeating: "[1, 2], ", count: 10_000), [Selection(0)])
        wc.setLanguage("JSON")
        ed.display()
        let cached = ed.rowCache.values.first.map(ObjectIdentifier.init)
        ed.display()
        check(cached != nil && ed.rowCache.values.first.map(ObjectIdentifier.init) == cached, "a row too long to be colored is shaped once")
        wc.setLanguage(nil)
        set("abc\ndef\nghi", [])

        section("Box selection")
        ed.setRect(RectSelection(anchorLine: 0, anchorCell: 1 * u, headLine: 2, headCell: 2 * u))
        check(ed.model.selections.count == 3, "box creates one range per line")
        ed.copy(nil)
        check(NSPasteboard.lightWrite.string(forType: .string) == "b\ne\nh", "box copy")
        ed.insertText("XY", replacementRange: none)
        check(text == "aXYc\ndXYf\ngXYi", "box typing replaces each line")
        ed.insertText("!", replacementRange: none)
        check(text == "aXY!c\ndXY!f\ngXY!i", "box keeps a column caret")
        ed.deleteBackward(nil)
        check(text == "aXYc\ndXYf\ngXYi", "box backspace")
        ed.selectAll(nil)
        ed.insertText("ab\na\nabcd", replacementRange: none)
        ed.setRect(RectSelection(anchorLine: 0, anchorCell: 3 * u, headLine: 2, headCell: 3 * u))
        ed.insertText("|", replacementRange: none)
        check(text == "ab |\na  |\nabc|d", "virtual space padding")
        ed.selectAll(nil)
        ed.insertText("漢字abc\nabcdef", replacementRange: none)
        ed.setRect(RectSelection(anchorLine: 0, anchorCell: 1 * u, headLine: 1, headCell: 3 * u))
        ed.copy(nil)
        check(NSPasteboard.lightWrite.string(forType: .string) == "漢字\nbc", "box includes partially covered wide chars")
        ed.cancelOperation(nil)

        section("Clipboard")
        ed.selectAll(nil)
        ed.insertText("one\ntwo", replacementRange: none)
        ed.setSelections([Selection(5)])
        ed.copy(nil)
        ed.paste(nil)
        check(text == "one\ntwo\ntwo", "whole-line copy/paste without selection")

        section("Accessibility")
        set("日本語 one\ntwo", [Selection(anchor: 10, head: 13)])
        check(ed.accessibilityRole() == .textArea && ed.accessibilityValue() as? String == text, "text area with its text")
        check(ed.accessibilitySelectedText() == "one" && ed.accessibilitySelectedTextRange() == NSRange(location: 4, length: 3), "selection in UTF-16")
        check(ed.accessibilityLine(for: 9) == 1 && ed.accessibilityRange(forLine: 0) == NSRange(location: 0, length: 8), "lines")
        check(ed.accessibilityRange(forLine: 1) == NSRange(location: 8, length: 3), "last line without a line break")
        check(ed.accessibilityVisibleCharacterRange() == NSRange(location: 0, length: 11), "visible text")
        let word = ed.accessibilityFrame(for: NSRange(location: 4, length: 3))
        check(abs(word.width - ed.halfWidth * 3) < 0.5 && ed.accessibilityRange(for: NSPoint(x: word.minX + 1, y: word.midY)) == NSRange(location: 4, length: 1),
              "frame and position of a word")
        ed.setAccessibilitySelectedTextRange(NSRange(location: 8, length: 3))
        ed.setAccessibilitySelectedText("三")
        check(text == "日本語 one\n三", "replaced from outside")
        ed.setMarkedText("よん", selectedRange: NSRange(location: 2, length: 0), replacementRange: none)
        check(ed.accessibilityValue() as? String == "日本語 one\n三よん" && ed.accessibilityRange(forLine: 1) == NSRange(location: 8, length: 3), "composed text included")
        check(ed.accessibilityLine(for: 11) == 1, "line of composed text")
        ed.insertText("", replacementRange: none)
        func inTree(_ element: Any, _ depth: Int = 0) -> Bool {
            if element as AnyObject === ed { return true }
            guard depth < 12, let e = element as? NSAccessibilityProtocol else { return false }
            return (e.accessibilityChildren() ?? []).contains { inTree($0, depth + 1) }
        }
        check(wc.window.map { inTree($0) } == true, "the editor is reachable from its window")

        section("Printing")
        printChecks()

        section("Find and replace")
        ed.selectAll(nil)
        ed.insertText("2024-01-15 foo 2025-12-31 foo", replacementRange: none)
        SharedFindState.shared.query = "(\\d+)-(\\d+)-(\\d+)"
        SharedFindState.shared.replacement = "$3/$2/$1"
        SharedFindState.shared.options = SearchOptions(regex: true)
        SharedFindState.shared.inSelection = false
        let fc = wc.findBar.controller!
        fc.replaceAll()
        waitUntil({ text.hasPrefix("15/") }) {
            check(text == "15/01/2024 foo 31/12/2025 foo", "regex replace all")
            ed.undo(nil)
            check(text == "2024-01-15 foo 2025-12-31 foo", "undo replace all")
            SharedFindState.shared.query = "foo"
            SharedFindState.shared.options = SearchOptions()
            ed.setSelections([Selection(0)])
            fc.findNext(backwards: false)
            check(ed.model.selections.last?.range == 11..<14, "find next")
            fc.findNext(backwards: false)
            check(ed.model.selections.last?.range == 26..<29, "find next again")
            fc.findNext(backwards: false)
            check(ed.model.selections.last?.range == 11..<14, "find wraps around")
            set("foo\nx\nfoo", [Selection(4)])
            wc.showFind(nil)
            waitUntil({ ed.findMatches.count == 2 }) {
                ed.insertText("ab", replacementRange: none)
                check(ed.findMatches == [0..<3, 8..<11], "highlights follow the text while typing")
                ed.undo(nil)
                fc.hide()
                wrapAndSave()
            }
        }

        func wrapAndSave() {
            section("Wrapping")
            ed.selectAll(nil)
            ed.insertText(String(repeating: "word ", count: 400) + "\n" + String(repeating: "あ", count: 300), replacementRange: none)
            wc.window?.setContentSize(NSSize(width: 800, height: 600))
            ed.wrapEnabled = true
            check(ed.layout.totalRows > 10, "wrapped rows (\(ed.layout.totalRows))")
            ed.setSelections([Selection(0)])
            ed.moveDown(nil)
            let v = ed.visualPos(of: ed.model.selections.last!.head)
            check(v.line == 0 && v.sub == 1, "move down within wrapped line")
            snapshot(wc, "wrap")
            // A new line before measured wrapped lines must not change their row counts.
            let rowsBefore = ed.layout.totalRows
            let secondRows = ed.layout.rowCount(ofLine: 1)
            ed.setSelections([Selection(0)])
            ed.insertText("x\n", replacementRange: none)
            check(ed.layout.rowCount(ofLine: 2) == secondRows, "row count kept after a line insert (\(ed.layout.rowCount(ofLine: 2)) vs \(secondRows))")
            check(ed.layout.totalRows == rowsBefore + 1, "total rows after a line insert (\(ed.layout.totalRows) vs \(rowsBefore + 1))")
            ed.wrapEnabled = false
            check(ed.layout.totalRows == 3, "unwrapped rows")

            section("Save round trip")
            let url = URL(fileURLWithPath: NSTemporaryDirectory()).appendingPathComponent("lw-selftest-\(UUID().uuidString).txt")
            ed.selectAll(nil)
            ed.insertText("保存テスト\n二行目", replacementRange: none)
            doc.encoding = .shiftJIS
            doc.lineEnding = .crlf
            doc.save(to: url, ofType: "public.plain-text", for: .saveAsOperation) { err in
                check(err == nil, "save as Shift_JIS / CRLF")
                let data = (try? Data(contentsOf: url)) ?? Data()
                let expected = try! TextWriter.data(PieceTable(string: "保存テスト\n二行目"), encoding: .shiftJIS, bom: false, lineEnding: .crlf)
                check(Array(data) == expected, "saved bytes")
                check(!doc.isDocumentEdited, "document clean after save")
                SettingsStore.shared.update { $0.trimOnSave = true; $0.finalNewlineOnSave = true }
                set("a  \n\tb\t", [Selection(3)])
                doc.tidyForSave()
                check(text == "a\n\tb\n" && ranges() == [1..<1], "tidy before saving")
                ed.undo(nil)
                check(text == "a  \n\tb\t", "tidying is one undo step")
                SettingsStore.shared.update { $0.trimOnSave = false; $0.finalNewlineOnSave = false }
                doc.tidyForSave()
                check(text == "a  \n\tb\t", "saving leaves the text alone by default")
                try? FileManager.default.removeItem(at: url)
                sampleSnapshots(wc, ed)
                print("\nfootprint: \(String(format: "%.1f", footprintMB())) MB")
                print(failures == 0 ? "ALL PASSED" : "\(failures) FAILURES")
                doc.updateChangeCount(.changeCleared)
                // Optionally keep windows open so an outside tool can capture them.
                let hold = Double(ProcessInfo.processInfo.environment["LIGHTWRITE_HOLD"] ?? "") ?? 0
                if hold > 0 {
                    SettingsWindowController.shared.showWindow(nil)
                    print("WINDOW editor \(wc.window?.windowNumber ?? 0)")
                    print("WINDOW settings \(SettingsWindowController.shared.window?.windowNumber ?? 0)")
                    if let dir = ProcessInfo.processInfo.environment["LIGHTWRITE_GREP_DIR"] {
                        GrepWindowController.shared.show(folder: URL(fileURLWithPath: dir), pattern: "func ")
                        GrepWindowController.shared.startSearch()
                        print("WINDOW grep \(GrepWindowController.shared.window?.windowNumber ?? 0)")
                    }
                    if ProcessInfo.processInfo.environment["LIGHTWRITE_DARK"] != nil { SettingsStore.shared.update { $0.appearance = .dark } }
                    if let t = ProcessInfo.processInfo.environment["LIGHTWRITE_THEME"] { SettingsStore.shared.update { $0.lightTheme = t; $0.darkTheme = t } }
                    if ProcessInfo.processInfo.environment["LIGHTWRITE_MINIMAP"] != nil { SettingsStore.shared.update { $0.showMinimap = true } }
                    if let path = ProcessInfo.processInfo.environment["LIGHTWRITE_OPEN_FILE"] {
                        NSDocumentController.shared.openDocument(withContentsOf: URL(fileURLWithPath: path), display: true) { d, _, _ in
                            if let w = (d as? Document)?.editorController { w.goTo(line: 120); print("WINDOW file \(w.window?.windowNumber ?? 0)"); let sv = w.scrollView; print("SCROLLER", sv.scrollerStyle.rawValue, sv.verticalScroller.map { "\($0.frame) hidden=\($0.isHidden) alpha=\($0.alphaValue) knob=\($0.knobProportion) val=\($0.doubleValue)" } ?? "nil", sv.subviews.map { "\(type(of: $0))" }) }
                        }
                    }
                    wc.window?.makeKeyAndOrderFront(nil)
                }
                DispatchQueue.main.asyncAfter(deadline: .now() + hold) { exit(failures == 0 ? 0 : 1) }
            }
        }
    }

    static func sampleSnapshots(_ wc: EditorWindowController, _ ed: EditorView) {
        let u = Double(FontMetrics.cellsPerHalf)
        ed.selectAll(nil)
        ed.insertText("""
        // サンプル: 日本語と English の混在
        func greet(_ name: String) -> String {
        \treturn "こんにちは、\\(name)！"　// 全角スペース
        }
        let 絵文字 = "😀👨‍👩‍👧 ①②③ ｶﾀｶﾅ"
        """, replacementRange: NSRange(location: NSNotFound, length: 0))
        wc.setLanguage("Swift")
        SettingsStore.shared.update { $0.invisibles = InvisibleSettings(tabs: true, spaces: false, fullwidthSpaces: true, newlines: true, endOfFile: true) }
        ed.setSelections([Selection(anchor: 3, head: 9)])
        wc.showFind(nil)
        snapshot(wc, "editor")
        ed.setRect(RectSelection(anchorLine: 1, anchorCell: 5 * u, headLine: 3, headCell: 12 * u))
        snapshot(wc, "box")
        wc.findBar.controller?.hide()
        let source = ed.model.table.string as NSString
        let at = { (s: String) in ed.model.table.offset(atUTF16: source.range(of: s).location) }
        ed.setSelections([Selection(at("(_ name"))])
        snapshot(wc, "brackets")
        ed.setSelections([Selection(anchor: at("name:"), head: at("name:") + 4)])
        snapshot(wc, "same-word")
        if let dir = ProcessInfo.processInfo.environment["LIGHTWRITE_SNAPSHOT_DIR"], let doc = wc.doc {
            let v = SaveOptionsView(document: doc)
            print("save options size", v.frame.size)
            if let rep = v.bitmapImageRepForCachingDisplay(in: v.bounds) {
                v.cacheDisplay(in: v.bounds, to: rep)
                try? rep.representation(using: .png, properties: [:])?.write(to: URL(fileURLWithPath: dir + "/saveoptions.png"))
            }
        }
        if ProcessInfo.processInfo.environment["LIGHTWRITE_THEME_GALLERY"] != nil {
            wc.findBar.controller?.hide()
            ed.setSelections([Selection(anchor: 3, head: 9)])
            for t in Theme.builtins {
                ed.theme = t
                snapshot(wc, "theme-" + t.name.replacingOccurrences(of: " ", with: "_"))
            }
        }
    }

    private static func printChecks() {
        let (doc, _, ed) = newEditor()
        defer { doc.updateChangeCount(.changeCleared); doc.close() }
        let long = String(repeating: "長い行は用紙の幅で折り返します。", count: 12)
        let code = (0..<150).map { "func f\($0)() { return \"値 \($0)\" } // コメント" }.joined(separator: "\n")
        ed.model.apply([TextEdit(0..<0, long + "\n" + code)])
        doc.languageName = "Swift"
        let url = FileManager.default.temporaryDirectory.appendingPathComponent("lw-print-\(UUID().uuidString).pdf")
        defer { try? FileManager.default.removeItem(at: url) }
        let started = Date()
        guard let operation = try? doc.printOperation(withSettings: [.jobDisposition: NSPrintInfo.JobDisposition.save, .jobSavingURL: url]),
              let view = operation.view as? PrintView else { return check(false, "print operation") }
        operation.showsPrintPanel = false
        operation.showsProgressPanel = false
        check(operation.run(), "printed to a PDF")
        let pdf = CGPDFDocument(url as CFURL)
        print("  \(view.pageCount) pages in \(Int(Date().timeIntervalSince(started) * 1000)) ms")
        check(view.pageCount > 1 && pdf?.numberOfPages == view.pageCount, "every page is there")
        guard let dir = ProcessInfo.processInfo.environment["LIGHTWRITE_SNAPSHOT_DIR"], let pdf else { return }
        for n in [1, pdf.numberOfPages] {
            guard let page = pdf.page(at: n) else { continue }
            let size = page.getBoxRect(.mediaBox).size
            guard let ctx = CGContext(data: nil, width: Int(size.width) * 2, height: Int(size.height) * 2, bitsPerComponent: 8, bytesPerRow: 0,
                                      space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { continue }
            ctx.setFillColor(.white)
            ctx.fill(CGRect(x: 0, y: 0, width: ctx.width, height: ctx.height))
            ctx.scaleBy(x: 2, y: 2)
            ctx.drawPDFPage(page)
            guard let image = ctx.makeImage() else { continue }
            try? NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:])?
                .write(to: URL(fileURLWithPath: dir).appendingPathComponent(n == 1 ? "print-first.png" : "print-last.png"))
        }
    }

    static func waitUntil(_ cond: @escaping () -> Bool, timeout: TimeInterval = 10, then: @escaping () -> Void) {
        let start = Date()
        func poll() {
            if cond() || Date().timeIntervalSince(start) > timeout { then(); return }
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.02, execute: poll)
        }
        poll()
    }

    // MARK: Benchmark

    static func bench(_ path: String) {
        let url = URL(fileURLWithPath: path)
        let size = (try? url.resourceValues(forKeys: [.fileSizeKey]).fileSize) ?? 0
        print("file: \(path) (\(size / 1_048_576) MB)")
        let t0 = Date()
        NSDocumentController.shared.openDocument(withContentsOf: url, display: true) { doc, _, error in
            guard let doc = doc as? Document, let wc = doc.editorController else { print("open failed: \(String(describing: error))"); exit(1) }
            let ed = wc.editor
            wc.window?.displayIfNeeded()
            let tOpen = Date().timeIntervalSince(t0)
            print(String(format: "open + first display: %.3f s, lines: %d, footprint: %.1f MB", tOpen, ed.model.table.lineCount, footprintMB()))

            func time(_ label: String, _ body: () -> Void) {
                let s = Date()
                body()
                print(String(format: "%@: %.1f ms", label, Date().timeIntervalSince(s) * 1000))
            }
            if ProcessInfo.processInfo.environment["LIGHTWRITE_BENCH_WRAP"] != nil {
                time("enable wrap (estimate + visible rows)") { ed.wrapEnabled = true; ed.display() }
                let ws = Date()
                while Date().timeIntervalSince(ws) < 60 && ed.layout.isMeasuringWrap {
                    RunLoop.main.run(until: Date().addingTimeInterval(0.05))
                }
                print(String(format: "wrap measured: %d rows in %.2f s (wrap at %d cells)", ed.layout.totalRows,
                             Date().timeIntervalSince(ws), ed.layout.params.wrapColumns ?? 0))
            }
            time("jump to end + draw") { ed.moveToEndOfDocument(nil); wc.window?.displayIfNeeded() }
            time("jump to middle line + draw") { wc.goTo(line: ed.model.table.lineCount / 2); wc.window?.displayIfNeeded() }
            var frames: [Double] = []
            for _ in 0..<120 {
                let s = Date()
                ed.scrollRows(7)
                ed.display()
                frames.append(Date().timeIntervalSince(s) * 1000)
            }
            frames.sort()
            print(String(format: "scroll frame: median %.2f ms, p95 %.2f ms, max %.2f ms", frames[60], frames[114], frames[119]))
            // Cold: no cached rows or line layouts, so every frame lays out and shapes its lines again.
            frames.removeAll()
            for _ in 0..<120 {
                let s = Date()
                ed.rowCache.removeAll()
                ed.layout.clearCache()
                ed.scrollRows(7)
                ed.display()
                frames.append(Date().timeIntervalSince(s) * 1000)
            }
            frames.sort()
            print(String(format: "cold scroll frame: median %.2f ms, p95 %.2f ms, max %.2f ms", frames[60], frames[114], frames[119]))
            var keys: [Double] = []
            for _ in 0..<50 {
                let s = Date()
                ed.insertText("x", replacementRange: NSRange(location: NSNotFound, length: 0))
                ed.display()
                keys.append(Date().timeIntervalSince(s) * 1000)
            }
            keys.sort()
            print(String(format: "type + draw: median %.2f ms, max %.2f ms", keys[25], keys[49]))
            time("insert newline mid-file") { ed.insertNewline(nil); ed.display() }
            time("undo") { ed.undo(nil); ed.display() }
            // Interaction with a large selection and with many carets (rows outside the window included).
            func median(_ label: String, _ n: Int, _ body: () -> Void) {
                var t: [Double] = []
                for _ in 0..<n {
                    let s = Date()
                    body()
                    t.append(Date().timeIntervalSince(s) * 1000)
                }
                t.sort()
                print(String(format: "%@: median %.2f ms, max %.2f ms", label, t[n / 2], t[n - 1]))
            }
            let table = ed.model.table
            let mid = table.lineStart(table.lineCount / 2)
            let far = TextNavigation.snapToCharacter(table, min(table.length, mid + 3 << 20))
            ed.setSelections([Selection(anchor: mid, head: far)])
            median("extend a 3 MB selection + draw", 11) { ed.moveRightAndModifySelection(nil); ed.display() }
            let first = max(0, table.lineCount / 2 - 1000), carets = min(2000, table.lineCount - first)
            ed.setSelections((first..<(first + carets)).map { Selection(table.lineStart($0)) })
            median("type with \(carets) carets + draw", 11) {
                ed.insertText("x", replacementRange: NSRange(location: NSNotFound, length: 0)); ed.display()
            }
            median("redraw with \(carets) carets", 11) { ed.display() }
            median("indent with \(carets) carets + draw", 3) { ed.shiftRight(nil); ed.display() }
            ed.setSelections([Selection(mid)])
            let snapStart = Date()
            let snap = TextSnapshot(ed.model.table)
            print(String(format: "snapshot (materialize edited text): %.1f ms", Date().timeIntervalSince(snapStart) * 1000))
            if let r = try? Regex("needle\\d+", options: SearchOptions(regex: true)) {
                time("regex find all") { _ = TextSearch.findAll(r, in: snap) }
            }
            if let r = try? Regex("e", options: SearchOptions()) {
                time("find all 'e' (dense)") { print("  matches:", TextSearch.findAll(r, in: snap).total) }
            }
            print(String(format: "footprint after work: %.1f MB", footprintMB()))
            doc.updateChangeCount(.changeCleared)
            exit(0)
        }
    }
}
