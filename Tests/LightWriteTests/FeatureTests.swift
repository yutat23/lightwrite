import Foundation
@testable import LightWriteCore

private func layout(_ s: String, wrap: Int? = nil, tab: Int = 4) -> LineLayout {
    let bytes = Array(s.utf8)
    return bytes.withUnsafeBufferPointer { LineLayout(bytes: $0, params: LayoutParams(tabWidth: tab, wrapColumns: wrap), width: CharWidth.cells) }
}

func featureTests() {
    run("Markdown formatting and immutable paged preview through Rust ABI") {
        let original = "# 目次\n\n🦉重要\n\n" + String(repeating: "- [ ] 処理中\n", count: 600) + "\n## 末尾"
        let model = TextModel(table: PieceTable(string: original))
        let at = "# 目次\n\n🦉".utf8.count
        model.selections = [Selection(at..<at + 6)]
        try model.applyMarkdown("bold")
        check(model.table.string.contains("🦉**重要**"))
        let snapshot = model.table
        let preview = try MarkdownPreview(snapshot, cancel: CancelToken())
        model.undo()
        checkEqual(model.table.string, original)
        checkEqual(model.selections, [Selection(at..<at + 6)])
        let page = try preview.page(0)
        check(page.count > 1)
        checkEqual(page.blocks[1].spans.first?.start, 2)
        checkEqual(page.blocks[1].spans.first?.style, 1)
        let headings = try preview.outline()
        checkEqual(headings.map(\.title), ["目次", "末尾"])
        checkEqual(preview.headingCount, 2)
        let secondHeading = try preview.outline(first: 1, limit: 1)
        checkEqual(secondHeading.map(\.title), ["末尾"])
        let last = try preview.find("末尾", source: 0, offset: 0, backwards: false)
        checkEqual(last?.start, headings.last?.start)
        checkEqual(preview.pageIndex(at: last?.start ?? 0), page.count - 1)
        let missing = try preview.find("存在しない", source: 0, offset: 0, backwards: true)
        check(missing == nil)
        model.isReadOnly = true
        try model.applyMarkdown("h1")
        checkEqual(model.table.string, original)
        let cancel = CancelToken()
        cancel.cancel()
        do { _ = try MarkdownPreview(snapshot, cancel: cancel); check(false) }
        catch { check(!error.localizedDescription.isEmpty) }
        checkEqual(MarkdownPreview.autoLimit, 1 << 20)
        checkEqual(MarkdownPreview.maxBytes, 8 << 20)
        let images = try MarkdownPreview(PieceTable(string: "![図](icon.png) ![外部](https://example.org/a.png)"), cancel: CancelToken())
        let spans = try images.page(0).blocks[0].spans
        checkEqual(spans.first?.image?.src, "icon.png")
        checkEqual(spans.last?.image?.remote, true)
        if let remote = spans.last?.image {
            do { _ = try remote.data(document: nil, clicked: false); check(false) }
            catch { check(!error.localizedDescription.isEmpty) }
        }
    }

    run("Text tools through Rust ABI") {
        let input = "INFO id=1\nERR id=2\nERR id=2\n"
        let lines = try TextTool.filterNumbered.transform(PieceTable(string: input), pattern: "ERR").string
        checkEqual(lines, "2\tERR id=2\n3\tERR id=2\n")
        let counted = try TextTool.count.transform(PieceTable(string: input), pattern: #"id=(\d+)"#, replacement: "$1", options: SearchOptions(regex: true))
        checkEqual(counted.string, "2\t2\n1\t1\n")
        let column = try TextTool.csvColumn.transform(PieceTable(string: "a,\"b,c\"\n"), pattern: "2").string
        checkEqual(column, "b,c\n")
        let json = try TextTool.minifyJson.transform(PieceTable(string: #"{ "日本語": 1.00 }"#)).string
        checkEqual(json, #"{"日本語":1.00}"#)
        let diff = try TextTool.diff.transform(PieceTable(string: "a\nb\n"), pattern: "a\nc\n").string
        check(diff.contains("-c\n+b\n"))
        do { _ = try TextTool.prettyJson.transform(PieceTable(string: "{")); check(false) }
        catch { check(!error.localizedDescription.isEmpty) }
    }

    run("Regex search basics") {
        let s = TextSnapshot(PieceTable(string: "foo bar\nFoo baz\nfoobar\n"))
        let r = try Regex("foo", options: SearchOptions())
        let all = TextSearch.findAll(r, in: s)
        checkEqual(all.ranges, [0..<3, 8..<11, 16..<19])
        let word = try Regex("foo", options: SearchOptions(wholeWord: true))
        checkEqual(TextSearch.findAll(word, in: s).total, 2)
        let cs = try Regex("foo", options: SearchOptions(caseSensitive: true))
        checkEqual(TextSearch.findAll(cs, in: s).total, 2)
        let anchored = try Regex("^\\w+$", options: SearchOptions(regex: true))
        checkEqual(TextSearch.findAll(anchored, in: s).ranges, [16..<22])
        let lit = try Regex("a.r", options: SearchOptions())
        checkEqual(TextSearch.findAll(lit, in: s).total, 0, "literal mode escapes metacharacters")
        let m = r.makeMatcher()
        checkEqual(TextSearch.findNext(m, in: s, from: 1, wrap: false), 8..<11)
        checkEqual(TextSearch.findNext(m, in: s, from: 17, wrap: true), 0..<3)
        checkEqual(TextSearch.findPrevious(m, in: s, before: 8, wrap: false), 0..<3)
        checkEqual(TextSearch.findPrevious(m, in: s, before: 0, wrap: true), 16..<19)
    }

    run("Regex Japanese and multiline") {
        let text = "日本語テキスト\nBEGIN\n内容\nEND\n全角　スペース"
        let s = TextSnapshot(PieceTable(string: text))
        let r = try Regex("(?s)BEGIN.*?END", options: SearchOptions(regex: true))
        let found = TextSearch.findAll(r, in: s).ranges
        checkEqual(found.count, 1)
        checkEqual(String(decoding: Array(text.utf8)[found[0]], as: UTF8.self), "BEGIN\n内容\nEND")
        let w = try Regex("\\w+", options: SearchOptions(regex: true))
        checkEqual(TextSearch.findAll(w, in: s).ranges.first, 0..<21, "\\w matches Japanese with UCP")
        let empty = try Regex("^", options: SearchOptions(regex: true))
        checkEqual(TextSearch.findAll(empty, in: s).total, 5, "empty matches advance")
    }

    run("Replace all with templates") {
        let s = TextSnapshot(PieceTable(string: "2024-01-15 and 2025-12-31"))
        let r = try Regex("(\\d+)-(\\d+)-(?<day>\\d+)", options: SearchOptions(regex: true))
        let res = try TextSearch.replaceAll(r, template: ReplacementTemplate("${day}/$2/\\1", regex: true), in: s)
        checkEqual(res?.count, 2)
        checkEqual(res.map { $0.table.string }, "15/01/2024 and 31/12/2025")
        let lit = try TextSearch.replaceAll(try Regex("and", options: SearchOptions()), template: ReplacementTemplate("$1\\n", regex: false), in: s)
        checkEqual(lit.map { $0.table.string }, "2024-01-15 $1\\n 2025-12-31")
        let nl = try TextSearch.replaceAll(try Regex(" and ", options: SearchOptions(regex: true)), template: ReplacementTemplate("\\n", regex: true), in: s)
        checkEqual(nl.map { $0.table.string }, "2024-01-15\n2025-12-31")
        let bad = try? Regex("(", options: SearchOptions(regex: true))
        check(bad == nil, "invalid regex throws")
    }

    run("Snapshot outlives its table and model") {
        var model: TextModel? = TextModel(table: PieceTable(string: "keep the bytes\nalive"))
        let snap = TextSnapshot(model!.table)
        model = nil
        checkEqual(String(decoding: snap.bytes(0..<snap.length), as: UTF8.self), "keep the bytes\nalive")
        check((try? Regex("\\C", options: SearchOptions(regex: true))) == nil, "\\C is refused")
    }

    run("TextModel edits, coalescing and undo") {
        let model = TextModel(table: PieceTable(string: "abc\ndef"))
        var changes: [TextChange] = []
        model.onChange = { changes.append($0) }
        model.selections = [Selection(3)]
        model.apply([TextEdit(3..<3, "1")], kind: .typing)
        model.apply([TextEdit(4..<4, "2")], kind: .typing)
        checkEqual(model.table.string, "abc12\ndef")
        checkEqual(model.selections, [Selection(5)])
        model.undo()
        checkEqual(model.table.string, "abc\ndef", "typing coalesced into one undo step")
        model.redo()
        checkEqual(model.table.string, "abc12\ndef")
        // Multi-cursor edit
        model.selections = [Selection(0), Selection(6)]
        model.apply(model.selections.map { TextEdit($0.range, "#") }, kind: .other)
        checkEqual(model.table.string, "#abc12\n#def")
        checkEqual(model.selections, [Selection(1), Selection(8)])
        model.undo()
        checkEqual(model.table.string, "abc12\ndef")
        checkEqual(changes.last?.firstLine, 0)
        checkEqual(changes.last?.oldLastLine, 1)
        let id = model.stateID
        model.apply([TextEdit(0..<0, "x")])
        model.undo()
        checkEqual(model.stateID, id, "undo restores state identity")
    }

    run("Navigation") {
        let t = PieceTable(string: "hello world\nかな漢字カナ abc\n👨‍👩‍👧 e\u{301}")
        checkEqual(TextNavigation.nextWord(t, 0), 6)
        checkEqual(TextNavigation.previousWord(t, 11), 6)
        let l1 = t.lineStart(1)
        checkEqual(TextNavigation.nextWord(t, l1), l1 + 6, "hiragana run")
        checkEqual(TextNavigation.wordRange(t, at: l1 + 7), (l1 + 6)..<(l1 + 12), "kanji run")
        let l2 = t.lineStart(2)
        let family = "👨‍👩‍👧".utf8.count
        checkEqual(TextNavigation.nextCharacter(t, l2), l2 + family, "grapheme cluster")
        checkEqual(TextNavigation.previousCharacter(t, t.length), t.length - "e\u{301}".utf8.count)
    }

    run("Line layout and wrapping") {
        let l = layout("a\tbあc", tab: 4)
        checkEqual(l.totalCells, 1 + 3 + 1 + 2 + 1)
        let w = layout("hello world foo bar", wrap: 12)
        checkEqual(w.rows.map(\.byte), [0, 12], "word wrap keeps words whole")
        let jp = layout(String(repeating: "あ", count: 10), wrap: 8)
        checkEqual(jp.rows.count, 3)
        checkEqual(jp.rows.map(\.cell), [0, 8, 16])
        let bytes = Array("ab漢字cd".utf8)
        bytes.withUnsafeBufferPointer { p in
            let walker = CellWalker(bytes: p, tabWidth: 4, width: CharWidth.cells)
            let start = LineLayout.Mark(byte: 0, cell: 0)
            checkEqual(walker.cell(atByte: 5, from: start), 4)
            checkEqual(walker.byte(nearestCell: 2.9, from: start, limit: p.count), 2, "left half of wide char")
            checkEqual(walker.byte(nearestCell: 3.1, from: start, limit: p.count), 5, "right half of wide char")
            checkEqual(walker.byte(nearestCell: 4, from: start, limit: p.count), 5)
            checkEqual(walker.byte(nearestCell: 99, from: start, limit: p.count), p.count)
        }
        var long = ""
        for i in 0..<2000 { long += "word\(i) " }
        let ll = layout(long)
        check(ll.checkpoints.count > 10, "long lines get checkpoints")
        let cp = ll.checkpoints[5]
        let b2 = Array(long.utf8)
        b2.withUnsafeBufferPointer { p in
            let walker = CellWalker(bytes: p, tabWidth: 4, width: CharWidth.cells)
            checkEqual(walker.cell(atByte: cp.byte + 7, from: ll.mark(beforeByte: cp.byte + 7)), cp.cell + 7)
        }
    }

    run("Syntax tokenizer") {
        let swift = LanguageRegistry.language(named: "Swift")!
        let h = SyntaxHighlighter(language: swift)
        let t = PieceTable(string: "let x = \"str\" // c\n/* open\nstill */ func f() {}\n")
        check(h.advance(t, to: 3, budget: 1))
        checkEqual(h.state(atLine: 1), 0)
        checkEqual(h.state(atLine: 2), 1, "inside block comment")
        let line0 = t.bytes(in: t.lineRange(0))
        let toks = line0.withUnsafeBufferPointer { h.tokens($0, line: 0) }
        checkEqual(toks.map(\.type), [.keyword, .string, .comment])
        let line2 = t.bytes(in: t.lineRange(2))
        let toks2 = line2.withUnsafeBufferPointer { h.tokens($0, line: 2) }
        checkEqual(toks2.first?.type, .comment)
        checkEqual(toks2.first?.range, 0..<8)
        check(toks2.contains { $0.type == .function }, "function call pattern")
        checkEqual(LanguageRegistry.detect(filename: "Makefile", firstLine: "")?.name, "Makefile")
        checkEqual(LanguageRegistry.detect(filename: "run", firstLine: "#!/usr/bin/env python3")?.name, "Python")
    }

    run("Highlighter keeps the states below an edit") {
        let swift = LanguageRegistry.language(named: "Swift")!
        let model = TextModel(table: PieceTable(string: String(repeating: "let a = 1 /* x\ny */ let b = 2\n", count: 500)))
        let h = SyntaxHighlighter(language: swift)
        check(h.advance(model.table, to: 1000, budget: 5))
        model.onChange = { h.apply($0) }
        var rng = SplitMix(state: 7)
        for _ in 0..<200 {
            let at = Int.random(in: 0...model.table.length, using: &rng)
            let end = min(model.table.length, at + Int.random(in: 0...6, using: &rng))
            model.apply([TextEdit(at..<end, ["x", "\n", "/*", "*/", "", "\""].randomElement(using: &rng)!)], kind: .other)
            let lines = model.table.lineCount
            check(h.advance(model.table, to: lines, budget: 5))
            let fresh = SyntaxHighlighter(language: swift)
            check(fresh.advance(model.table, to: lines, budget: 5))
            check((0..<lines).allSatisfy { h.state(atLine: $0) == fresh.state(atLine: $0) }, "same states as a fresh highlighter")
        }
    }

    run("Offsets through a batch of edits") {
        let map = OffsetMap([TextEdit(8..<10, ""), TextEdit(2..<2, "abc"), TextEdit(4..<7, "Z")])
        checkEqual([0, 2, 3, 4, 5, 6, 7, 8, 9, 10, 12].map { map.map($0) }, [0, 2, 6, 7, 8, 8, 8, 9, 9, 9, 11])
        checkEqual(map.map(2, afterInsertions: true), 5)
        checkEqual(OffsetMap([]).map(9), 9)
    }

    run("Brackets") {
        let t = PieceTable(string: "f(a[1], 「日(本)」)")
        let whole = BracketPair(open: 1..<2, close: 22..<23)
        checkEqual(t.length, 23)
        checkEqual(BracketPair.matching(t, at: 1, limit: 1000), whole)
        checkEqual(BracketPair.matching(t, at: 23, limit: 1000), whole)
        checkEqual(BracketPair.matching(t, at: 8, limit: 1000), BracketPair(open: 8..<11, close: 19..<22))
        check(BracketPair.matching(t, at: 1, limit: 4) == nil, "stops at the limit")
        checkEqual(BracketPair.enclosing(t, 4..<5, limit: 1000), BracketPair(open: 3..<4, close: 5..<6))
        checkEqual(BracketPair.enclosing(t, 6..<7, limit: 1000), whole)
        check(BracketPair.enclosing(t, 0..<1, limit: 1000) == nil)
    }

    run("Automatic pairs") {
        let model = TextModel(table: PieceTable(string: ""))
        func type(_ s: String) -> Bool { model.typePairs(s) }
        check(type("("))
        checkEqual(model.table.string, "()")
        checkEqual(model.selections, [Selection(1)])
        check(type(")"))
        checkEqual(model.table.string, "()", "typing the closing bracket passes over it")
        checkEqual(model.selections, [Selection(2)])
        model.selections = [Selection(1)]
        check(type(""))
        checkEqual(model.table.string, "", "backspace removes both")
        check(!type("a"), "ordinary text is left to the editor")
        model.apply([TextEdit(0..<0, "日本 word")], kind: .other)
        model.selections = [Selection(anchor: 0, head: 6), Selection(anchor: 11, head: 7)]
        check(type("\""))
        checkEqual(model.table.string, "\"日本\" \"word\"")
        checkEqual(model.selections.map(\.range), [1..<7, 10..<14])
        model.undo()
        checkEqual(model.table.string, "日本 word")
        model.isReadOnly = true
        check(!type("("))
    }

    run("Join lines and tidy") {
        let model = TextModel(table: PieceTable(string: "one\n    two\n日本\n語\nend"))
        model.selections = [Selection(0)]
        check(model.joinLines())
        checkEqual(model.table.string, "one two\n日本\n語\nend")
        model.selections = [Selection(anchor: 8, head: 16)]
        check(model.joinLines())
        checkEqual(model.table.string, "one two\n日本語\nend")
        model.selections = [Selection(model.table.length)]
        check(!model.joinLines(), "nothing below the last line")
        let messy = TextModel(table: PieceTable(string: "a  \n\t\nb \t"))
        messy.selections = [Selection(3), Selection(9)]
        check(messy.tidy(trim: true, finalNewline: true))
        checkEqual(messy.table.string, "a\n\nb\n")
        check(messy.selections.allSatisfy { $0.head <= messy.table.length })
        check(!messy.tidy(trim: true, finalNewline: true), "already tidy")
        messy.undo()
        checkEqual(messy.table.string, "a  \n\t\nb \t")
    }

    run("Grep across files") {
        let dir = URL(fileURLWithPath: NSTemporaryDirectory()).appendingPathComponent("lw-grep-\(UUID().uuidString)")
        let fm = FileManager.default
        try fm.createDirectory(at: dir.appendingPathComponent("sub"), withIntermediateDirectories: true)
        try fm.createDirectory(at: dir.appendingPathComponent("node_modules"), withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: dir) }
        try "alpha\nbeta needle\ngamma\n".write(to: dir.appendingPathComponent("a.txt"), atomically: true, encoding: .utf8)
        try "needle at start\nnone\nneedle needle\n".write(to: dir.appendingPathComponent("sub/b.swift"), atomically: true, encoding: .utf8)
        try "needle\n".write(to: dir.appendingPathComponent("node_modules/c.txt"), atomically: true, encoding: .utf8)
        let sjis = try TextWriter.data(PieceTable(string: "日本語の針needle\n"), encoding: .shiftJIS, bom: false, lineEnding: .crlf)
        try Data(sjis).write(to: dir.appendingPathComponent("sub/sjis.txt"))
        try Data([0, 1, 2, 0x6E, 0x65, 0x65, 0x64, 0x6C, 0x65]).write(to: dir.appendingPathComponent("bin.dat"))
        let g = try GrepSearch(options: GrepOptions(folder: dir), pattern: "needle")
        var hits: [GrepHit] = []
        let lock = NSLock()
        let summary = g.run(cancel: CancelToken()) { h in lock.lock(); hits += h; lock.unlock() }
        hits.sort { ($0.url.lastPathComponent, $0.line) < ($1.url.lastPathComponent, $1.line) }
        checkEqual(hits.map { "\($0.url.lastPathComponent):\($0.line)" }, ["a.txt:2", "b.swift:1", "b.swift:3", "sjis.txt:1"])
        checkEqual(hits.first(where: { $0.url.lastPathComponent == "b.swift" && $0.line == 3 })?.matches.count, 2)
        checkEqual(hits.last.map { Array($0.text.utf8) }, Array("日本語の針needle".utf8))
        checkEqual(hits.last?.column, 6)
        checkEqual(summary.skippedBinary, 1)
        let g2 = try GrepSearch(options: GrepOptions(folder: dir, filePatterns: ["*.swift"]), pattern: "needle")
        var n2 = 0
        _ = g2.run(cancel: CancelToken()) { h in lock.lock(); n2 += h.count; lock.unlock() }
        checkEqual(n2, 2)
    }
}
