import AppKit
import LightWriteCore

extension NSPasteboard {
    /// Test runs must not replace the user's clipboard.
    static let lightWrite = ProcessInfo.processInfo.environment["LIGHTWRITE_SELFTEST"] == nil
        ? NSPasteboard.general : NSPasteboard.withUniqueName()
}

extension String {
    /// The document model holds LF only.
    var normalizedNewlines: String {
        guard utf8.contains(13) else { return self }
        return replacingOccurrences(of: "\r\n", with: "\n").replacingOccurrences(of: "\r", with: "\n")
    }
}

extension NSPasteboard.PasteboardType {
    static let lightwriteRect = NSPasteboard.PasteboardType("com.lightwrite.rectangular")
    static let lightwriteLine = NSPasteboard.PasteboardType("com.lightwrite.fullline")
    /// Type used by other editors (e.g. MSDEVColumnSelect) for box selections.
    static let columnSelect = NSPasteboard.PasteboardType("MSDEVColumnSelect")
}

extension EditorView: NSMenuItemValidation {
    private var table: PieceTable { model.table }

    func validateMenuItem(_ item: NSMenuItem) -> Bool {
        if model.isReadOnly {
            switch item.action {
            case #selector(undo(_:)), #selector(redo(_:)), #selector(cut(_:)), #selector(paste(_:)), #selector(delete(_:)),
                 #selector(shiftLeft(_:)), #selector(shiftRight(_:)), #selector(toggleComment(_:)),
                 #selector(duplicateLine(_:)), #selector(deleteLine(_:)), #selector(moveLineUp(_:)), #selector(moveLineDown(_:)),
                 #selector(joinLines(_:)), #selector(sortLinesDescending(_:)), #selector(reverseLines(_:)),
                 #selector(tabsToSpaces(_:)), #selector(spacesToTabs(_:)),
                 #selector(sortLines(_:)), #selector(removeDuplicateLines(_:)), #selector(trimTrailingWhitespace(_:)),
                 #selector(uppercaseWord(_:)), #selector(lowercaseWord(_:)), #selector(capitalizeWord(_:)),
                 #selector(toHalfWidth(_:)), #selector(toFullWidth(_:)): return false
            default: break
            }
        }
        switch item.action {
        case #selector(undo(_:)): return model.canUndo && marked == nil
        case #selector(redo(_:)): return model.canRedo && marked == nil
        case #selector(cut(_:)), #selector(copy(_:)): return true
        case #selector(paste(_:)): return NSPasteboard.lightWrite.string(forType: .string) != nil
        case #selector(toggleComment(_:)): return highlighter?.language.definition.commentPrefix != nil
        default: return true
        }
    }

    // MARK: Undo

    @objc func undo(_ sender: Any?) {
        guard marked == nil else { return }
        rect = nil
        model.undo()
        afterEdit()
    }

    @objc func redo(_ sender: Any?) {
        guard marked == nil else { return }
        rect = nil
        model.redo()
        afterEdit()
    }

    // MARK: Clipboard

    @objc func copy(_ sender: Any?) {
        let pb = NSPasteboard.lightWrite
        pb.clearContents()
        if let r = rect {
            let text = rectSelections(r).map { table.string(in: $0.range) }.joined(separator: "\n")
            pb.declareTypes([.string, .lightwriteRect, .columnSelect], owner: nil)
            pb.setString(text, forType: .string)
            pb.setData(Data(), forType: .lightwriteRect)
            pb.setData(Data(), forType: .columnSelect)
            return
        }
        if model.selections.allSatisfy(\.isEmpty) {
            // Copy whole lines when nothing is selected.
            let text = lineBlocks().map { b in table.string(in: lineStart(b.lowerBound)..<min(table.length, table.lineEnd(b.upperBound) + 1)) }
            var joined = text.joined()
            if !joined.hasSuffix("\n") { joined += "\n" }
            pb.declareTypes([.string, .lightwriteLine], owner: nil)
            pb.setString(joined, forType: .string)
            pb.setData(Data(), forType: .lightwriteLine)
            return
        }
        let parts = model.selections.sorted { $0.range.lowerBound < $1.range.lowerBound }.map { table.string(in: $0.range) }
        pb.declareTypes([.string], owner: nil)
        pb.setString(parts.joined(separator: "\n"), forType: .string)
    }

    @objc func cut(_ sender: Any?) {
        guard !model.isReadOnly else { return }
        copy(sender)
        if rect != nil { rectReplace(""); return }
        if model.selections.allSatisfy(\.isEmpty) {
            deleteLine(sender)
        } else {
            deleteRanges(model.selections.map(\.range), kind: .other)
        }
    }

    @objc func paste(_ sender: Any?) {
        guard !model.isReadOnly else { return }
        let pb = NSPasteboard.lightWrite
        guard let text = pb.string(forType: .string)?.normalizedNewlines else { return }
        let types = pb.types ?? []
        if types.contains(.lightwriteRect) || types.contains(.columnSelect) {
            rectPaste(text)
            return
        }
        if rect != nil {
            rectReplace(text)
            return
        }
        let sels = model.selections
        if types.contains(.lightwriteLine) && sels.allSatisfy(\.isEmpty) {
            // Whole-line paste goes above the caret line.
            let edits = Set(sels.map { lineStart(table.line(at: $0.head)) }).sorted().map { TextEdit($0..<$0, text) }
            let map = OffsetMap(edits)
            let newSels = sels.map { map.map($0, afterInsertions: true) }
            model.apply(edits, kind: .other) { _ in newSels }
            afterEdit()
            return
        }
        let lines = text.components(separatedBy: "\n")
        if sels.count > 1 && lines.count == sels.count {
            // Distribute one line per caret.
            let ordered = sels.indices.sorted { sels[$0].range.lowerBound < sels[$1].range.lowerBound }
            var edits = [TextEdit](repeating: TextEdit(0..<0, ""), count: sels.count)
            for (k, i) in ordered.enumerated() { edits[i] = TextEdit(sels[i].range, lines[k]) }
            model.apply(edits, kind: .other)
        } else {
            model.apply(sels.map { TextEdit($0.range, text) }, kind: .other)
        }
        afterEdit()
    }

    @objc func delete(_ sender: Any?) { deleteForward(sender) }

    // MARK: Line operations

    /// Merged line ranges touched by the selections. A selection ending at column 0 excludes that line.
    func lineBlocks() -> [ClosedRange<Int>] {
        let ranges = model.selections.map { s -> ClosedRange<Int> in
            let l0 = table.line(at: s.range.lowerBound)
            var l1 = table.line(at: s.range.upperBound)
            if l1 > l0 && s.range.upperBound == lineStart(l1) { l1 -= 1 }
            return l0...l1
        }.sorted { $0.lowerBound < $1.lowerBound }
        var out: [ClosedRange<Int>] = []
        for r in ranges {
            if let last = out.last, r.lowerBound <= last.upperBound + 1 {
                out[out.count - 1] = last.lowerBound...max(last.upperBound, r.upperBound)
            } else { out.append(r) }
        }
        return out
    }

    /// Applies edits and maps the current selections through them.
    func applyMapping(_ edits: [TextEdit]) {
        guard !edits.isEmpty else { return }
        let sels = model.selections
        let map = OffsetMap(edits)
        let mapped = sels.map { map.map($0) }
        model.apply(edits, kind: .other) { _ in mapped }
        afterEdit()
    }

    @objc func deleteLine(_ sender: Any?) {
        rect = nil
        let edits = lineBlocks().map { b -> TextEdit in
            let a = lineStart(b.lowerBound)
            var end = table.lineEnd(b.upperBound)
            if end < table.length { end += 1 } else if a > 0 { return TextEdit((a - 1)..<end, "") }
            return TextEdit(a..<end, "")
        }
        model.apply(edits, kind: .other) { ranges in ranges.map { Selection($0.lowerBound) } }
        afterEdit()
    }

    @objc func duplicateLine(_ sender: Any?) {
        rect = nil
        let blocks = lineBlocks()
        var edits: [TextEdit] = []
        for b in blocks {
            let a = lineStart(b.lowerBound), end = table.lineEnd(b.upperBound)
            edits.append(TextEdit(a..<a, table.string(in: a..<end) + "\n"))
        }
        let map = OffsetMap(edits)
        let mapped = model.selections.map { s -> Selection in
            let shift = map.map(s.range.lowerBound, afterInsertions: true) - s.range.lowerBound
            return Selection(anchor: s.anchor + shift, head: s.head + shift)
        }
        model.apply(edits, kind: .other) { _ in mapped }
        afterEdit()
    }

    @objc func moveLineUp(_ sender: Any?) { moveLines(up: true) }
    @objc func moveLineDown(_ sender: Any?) { moveLines(up: false) }

    private func moveLines(up: Bool) {
        rect = nil
        let blocks = lineBlocks()
        guard !blocks.isEmpty else { return }
        if up && blocks[0].lowerBound == 0 { NSSound.beep(); return }
        if !up && blocks.last!.upperBound >= table.lineFeeds { NSSound.beep(); return }
        var edits: [TextEdit] = []
        var shifts: [(end: Int, shift: Int)] = []  // by block, in order
        for b in blocks {
            let a = lineStart(b.lowerBound), end = table.lineEnd(b.upperBound)
            let text = table.string(in: a..<end)
            if up {
                let pa = lineStart(b.lowerBound - 1)
                let prev = table.string(in: pa..<(a - 1))
                edits.append(TextEdit(pa..<end, text + "\n" + prev))
                shifts.append((end, -(prev.utf8.count + 1)))
            } else {
                let ne = table.lineEnd(b.upperBound + 1)
                let next = table.string(in: (end + 1)..<ne)
                edits.append(TextEdit(a..<ne, next + "\n" + text))
                shifts.append((end, next.utf8.count + 1))
            }
        }
        let mapped = model.selections.map { s -> Selection in
            let shift = shifts[shifts.partitionPoint { $0.end < s.range.lowerBound }].shift
            return Selection(anchor: s.anchor + shift, head: s.head + shift)
        }
        model.apply(edits, kind: .other) { _ in mapped }
        afterEdit()
    }

    @objc func shiftRight(_ sender: Any?) {
        let unit = softTabs ? String(repeating: " ", count: layout.params.tabWidth) : "\t"
        var edits: [TextEdit] = []
        for b in lineBlocks() {
            for l in b where !(table.lineRange(l).isEmpty && b.count > 1) {
                let s = lineStart(l)
                edits.append(TextEdit(s..<s, unit))
            }
        }
        let sels = model.selections
        // Keep selections anchored to their text; carets at line start move with the indent.
        let map = OffsetMap(edits)
        let mapped = sels.map { map.map($0, afterInsertions: true) }
        model.apply(edits, kind: .other) { _ in mapped }
        afterEdit()
    }

    @objc func shiftLeft(_ sender: Any?) {
        let tab = layout.params.tabWidth
        var edits: [TextEdit] = []
        for b in lineBlocks() {
            for l in b {
                let s = lineStart(l)
                let head = table.bytes(in: s..<min(table.lineEnd(l), s + tab))
                var n = 0
                if head.first == 9 { n = 1 } else { n = head.prefix { $0 == 32 }.count }
                if n > 0 { edits.append(TextEdit(s..<(s + n), "")) }
            }
        }
        applyMapping(edits)
    }

    @objc func toggleComment(_ sender: Any?) {
        guard let prefix = highlighter?.language.definition.commentPrefix else { NSSound.beep(); return }
        let p = prefix.hasSuffix(" ") ? prefix : prefix + " "
        let bare = prefix.trimmingCharacters(in: .whitespaces)
        var lines: [(start: Int, indent: Int, text: String)] = []
        for b in lineBlocks() {
            for l in b {
                let r = table.lineRange(l)
                let text = table.string(in: r.lowerBound..<min(r.upperBound, r.lowerBound + 4096))
                let indent = text.prefix { $0 == " " || $0 == "\t" }.utf8.count
                if indent == text.utf8.count { continue }  // blank
                lines.append((r.lowerBound, indent, text))
            }
        }
        guard !lines.isEmpty else { return }
        let allCommented = lines.allSatisfy { String($0.text.utf8.dropFirst($0.indent))!.hasPrefix(bare) }
        var edits: [TextEdit] = []
        for l in lines {
            let at = l.start + l.indent
            if allCommented {
                let rest = String(l.text.utf8.dropFirst(l.indent))!
                let n = rest.hasPrefix(p) ? p.utf8.count : bare.utf8.count
                edits.append(TextEdit(at..<(at + n), ""))
            } else {
                edits.append(TextEdit(at..<at, p))
            }
        }
        applyMapping(edits)
    }

    private func transformSelections(_ f: (String) -> String) {
        rect = nil
        var sels = model.selections
        // Carets in the same word expand to the same range: merge them (edits must not overlap).
        if sels.allSatisfy(\.isEmpty) { sels = normalized(sels.map { Selection(TextNavigation.wordRange(table, at: $0.head)) }) }
        let edits = sels.map { TextEdit($0.range, f(table.string(in: $0.range))) }
        model.apply(edits, kind: .other) { ranges in ranges.map { Selection($0) } }
        afterEdit()
    }

    @objc override func uppercaseWord(_ sender: Any?) { transformSelections { $0.uppercased() } }
    @objc override func lowercaseWord(_ sender: Any?) { transformSelections { $0.lowercased() } }
    @objc override func capitalizeWord(_ sender: Any?) { transformSelections { $0.capitalized } }

    @objc func toHalfWidth(_ sender: Any?) {
        transformSelections { $0.applyingTransform(.fullwidthToHalfwidth, reverse: false) ?? $0 }
    }
    @objc func toFullWidth(_ sender: Any?) {
        transformSelections { $0.applyingTransform(.fullwidthToHalfwidth, reverse: true) ?? $0 }
    }

    @objc func sortLines(_ sender: Any?) { transformLines { $0.sorted { $0.localizedStandardCompare($1) == .orderedAscending } } }
    @objc func sortLinesDescending(_ sender: Any?) {
        transformLines { $0.sorted { $0.localizedStandardCompare($1) == .orderedDescending } }
    }
    @objc func reverseLines(_ sender: Any?) { transformLines { $0.reversed() } }

    @objc func joinLines(_ sender: Any?) {
        rect = nil
        if model.joinLines() { afterEdit() } else { NSSound.beep() }
    }

    @objc func tabsToSpaces(_ sender: Any?) { reindent(tabs: false) }
    @objc func spacesToTabs(_ sender: Any?) { reindent(tabs: true) }

    /// Gives each line an indent of the same width in tabs (and spaces for the rest) or in spaces only.
    private func reindent(tabs: Bool) {
        let tab = layout.params.tabWidth
        transformLines { $0.map { line in
            let indent = line.utf8.prefix { $0 == 32 || $0 == 9 }
            let width = indent.reduce(0) { w, b in b == 9 ? (w / tab + 1) * tab : w + 1 }
            let new = tabs ? String(repeating: "\t", count: width / tab) + String(repeating: " ", count: width % tab)
                : String(repeating: " ", count: width)
            return new + line[indent.endIndex...]
        } }
    }

    @objc func removeDuplicateLines(_ sender: Any?) {
        transformLines { lines in
            var seen = Set<String>()
            return lines.filter { seen.insert($0).inserted }
        }
    }
    @objc func trimTrailingWhitespace(_ sender: Any?) {
        transformLines { $0.map { l in
            var s = Substring(l)
            while let c = s.last, c == " " || c == "\t" || c == "\u{3000}" { s.removeLast() }
            return String(s)
        } }
    }

    /// Replaces selected lines (or the whole document) by a transformed list.
    private func transformLines(_ f: ([String]) -> [String]) {
        rect = nil
        let whole = model.selections.allSatisfy(\.isEmpty)
        let blocks = whole ? [0...table.lineFeeds] : lineBlocks()
        let edits = blocks.map { b -> TextEdit in
            let r = lineStart(b.lowerBound)..<table.lineEnd(b.upperBound)
            let lines = table.string(in: r).components(separatedBy: "\n")
            return TextEdit(r, f(lines).joined(separator: "\n"))
        }
        model.apply(edits, kind: .other) { ranges in whole ? [Selection(0)] : ranges.map { Selection($0) } }
        afterEdit()
    }

    @objc func selectNextOccurrence(_ sender: Any?) {
        rect = nil
        guard let primary = model.selections.last else { return }
        if primary.isEmpty {
            let w = TextNavigation.wordRange(table, at: primary.head)
            guard !w.isEmpty else { return }
            var sels = model.selections
            sels[sels.count - 1] = Selection(w)
            setSelections(sels)
            return
        }
        let needle = table.string(in: primary.range)
        guard let regex = try? Regex(needle, options: SearchOptions(caseSensitive: true)) else { return }
        let snap = TextSnapshot(table)
        let m = regex.makeMatcher()
        var from = primary.range.upperBound
        let selected = Set(model.selections.map(\.range))
        for _ in 0...selected.count {
            guard let r = TextSearch.findNext(m, in: snap, from: from, wrap: true) else { return }
            if !selected.contains(r) {
                setSelections(model.selections + [Selection(r)])
                return
            }
            from = r.upperBound
        }
        NSSound.beep()
    }

    /// More places than this are not all selected.
    private var maxOccurrences: Int { 100_000 }

    /// Selects every place of the selected text, or of the word at the caret.
    @objc func selectAllOccurrences(_ sender: Any?) {
        rect = nil
        guard var primary = model.selections.last?.range else { return }
        if primary.isEmpty { primary = TextNavigation.wordRange(table, at: primary.lowerBound) }
        guard !primary.isEmpty, let regex = try? Regex(table.string(in: primary), options: SearchOptions(caseSensitive: true)) else {
            NSSound.beep()
            return
        }
        let found = TextSearch.findAll(regex, in: TextSnapshot(table), limit: maxOccurrences)
        guard found.total <= maxOccurrences else {
            NSSound.beep()
            (delegate as? EditorWindowController)?.statusBar.flash("一致が \(found.total) 件あります。\(maxOccurrences) 件まで選択できます")
            return
        }
        // The one selected before stays the primary selection; the view stays where it is.
        var ranges = found.ranges
        let at = ranges.partitionPoint { $0.upperBound <= primary.lowerBound }
        if at < ranges.count { ranges.append(ranges.remove(at: at)) }
        setSelections(ranges.map { Selection($0) }, scroll: false)
    }

    /// How far the commands look for a bracket's partner.
    private var bracketLimit: Int { 64 << 20 }

    /// Moves each caret at a bracket to its partner; others go to the end of the pair around them.
    @objc func goToBracket(_ sender: Any?) {
        var found = false
        let sels = model.selections.map { s -> Selection in
            let to: Int?
            if let p = BracketPair.matching(table, at: s.head, limit: bracketLimit) {
                to = s.head < p.close.lowerBound ? p.close.lowerBound : p.open.lowerBound
            } else {
                to = BracketPair.enclosing(table, s.head..<s.head, limit: bracketLimit)?.close.lowerBound
            }
            if to != nil { found = true }
            return to.map { Selection($0) } ?? s
        }
        if found { setSelections(sels) } else { NSSound.beep() }
    }

    /// Selects the text between the brackets around each selection, or with the brackets if that is selected.
    @objc func selectInBrackets(_ sender: Any?) {
        var found = false
        let sels = model.selections.map { s -> Selection in
            guard let p = BracketPair.enclosing(table, s.range, limit: bracketLimit) else { return s }
            found = true
            let inner = p.open.upperBound..<p.close.lowerBound
            return Selection(inner == s.range ? p.open.lowerBound..<p.close.upperBound : inner)
        }
        if found { setSelections(sels, scroll: false) } else { NSSound.beep() }
    }

    // MARK: Rectangular selection

    func rectSelections(_ r: RectSelection) -> [Selection] {
        let (c0, c1) = r.cells
        var out: [Selection] = []
        var primary: Selection?
        for line in r.lines {
            let e = layout.entry(line)
            let (br, _, _) = layout.byteRange(e, cells: c0, c1)
            let s = Selection(anchor: modelOffset(line: line, displayByte: br.lowerBound), head: modelOffset(line: line, displayByte: br.upperBound))
            if line == r.headLine { primary = s } else { out.append(s) }
        }
        if let primary { out.append(primary) }
        return out
    }

    func rectCaretOffset(_ r: RectSelection) -> Int {
        let e = layout.entry(r.headLine)
        let (br, _, _) = layout.byteRange(e, cells: r.cells.0, r.cells.0)
        return modelOffset(line: r.headLine, displayByte: br.lowerBound)
    }

    func setRect(_ r: RectSelection) {
        rect = r
        model.selections = rectSelections(r)
        model.breakUndoCoalescing()
        verticalGoal = nil
        selectionDidChange()
    }

    func extendRect(dLine: Int, dCell: Int) {
        var r = rect ?? {
            let s = model.selections.last ?? Selection(0)
            let v = visualPos(of: s.head)
            return RectSelection(anchorLine: v.line, anchorCell: Double(v.cell), headLine: v.line, headCell: Double(v.cell))
        }()
        r.headLine = max(0, min(table.lineFeeds, r.headLine + dLine))
        r.headCell = max(0, r.headCell.rounded() + Double(dCell * cellsPerHalf))
        setRect(r)
        let e = layout.entry(r.headLine)
        let (br, _, _) = layout.byteRange(e, cells: Int(r.headCell), Int(r.headCell))
        scrollToVisible(modelOffset(line: r.headLine, displayByte: br.lowerBound))
    }

    /// Number of half-width spaces covering `cells` (rounded up).
    private func spaces(_ cells: Int) -> Int {
        max(0, (cells + cellsPerHalf - 1) / cellsPerHalf)
    }

    /// Width of `s` in cells laid out from cell 0 (tab stops from there), walked by the core in one call.
    private func textCells(_ s: String) -> Int {
        var s = s
        return s.withUTF8 { p in
            CellWalker(bytes: p, params: layout.params, widths: layout.widths.table).cell(atByte: p.count, from: LineLayout.Mark(byte: 0, cell: 0))
        }
    }

    /// Replaces the box contents on every line with `text` (lines distributed if counts match).
    func rectReplace(_ text: String) {
        guard !model.isReadOnly, let r = rect else { return }
        let (c0, c1) = r.cells
        let lines = Array(r.lines)
        let parts = text.components(separatedBy: "\n")
        let perLine = parts.count == lines.count ? parts : nil
        var edits: [TextEdit] = []
        for (k, line) in lines.enumerated() {
            let piece = perLine?[k] ?? text
            let e = layout.entry(line)
            let ls = lineStart(line)
            if e.layout.totalCells < c0 {
                if piece.isEmpty { continue }
                let end = table.lineEnd(line)
                edits.append(TextEdit(end..<end, String(repeating: " ", count: spaces(c0 - e.layout.totalCells)) + piece))
            } else {
                let (br, _, _) = layout.byteRange(e, cells: c0, c1)
                edits.append(TextEdit((ls + br.lowerBound)..<(ls + br.upperBound), piece))
            }
        }
        let newCell = Double(c0 + textCells(perLine?.last ?? text))
        model.apply(edits, kind: .typing)
        let nr = RectSelection(anchorLine: r.anchorLine, anchorCell: newCell, headLine: r.headLine, headCell: newCell)
        setRect(nr)
        scrollToVisible(rectCaretOffset(nr))
    }

    func rectDelete(backward: Bool) {
        guard !model.isReadOnly, let r = rect else { return }
        let (c0, c1) = r.cells
        if c0 != c1 { rectReplace(""); return }
        if backward && c0 == 0 { NSSound.beep(); return }
        var edits: [TextEdit] = []
        var newCell = c0
        for line in r.lines {
            let e = layout.entry(line)
            if e.layout.totalCells < (backward ? c0 : c0 + 1) { continue }
            let (br, sc, _) = backward ? layout.byteRange(e, cells: c0 - 1, c0) : layout.byteRange(e, cells: c0, c0 + 1)
            if br.isEmpty { continue }
            let ls = lineStart(line)
            edits.append(TextEdit((ls + br.lowerBound)..<(ls + br.upperBound), ""))
            if backward && line == r.headLine { newCell = sc }
        }
        if backward && newCell == c0 { newCell = max(0, c0 - cellsPerHalf) }
        guard !edits.isEmpty else {
            if backward { setRect(RectSelection(anchorLine: r.anchorLine, anchorCell: Double(newCell), headLine: r.headLine, headCell: Double(newCell))) }
            return
        }
        model.apply(edits, kind: backward ? .deleteBackward : .deleteForward)
        setRect(RectSelection(anchorLine: r.anchorLine, anchorCell: Double(newCell), headLine: r.headLine, headCell: Double(newCell)))
    }

    /// Pastes box text: one line per row starting at the caret column, extending the document if needed.
    func rectPaste(_ text: String) {
        if let r = rect, r.cells.0 != r.cells.1 { rectReplace("") }
        var parts = text.components(separatedBy: "\n")
        if parts.count > 1 && parts.last == "" { parts.removeLast() }
        let head = rect.map { rectCaretOffset($0) } ?? (model.selections.last?.head ?? 0)
        let v = visualPos(of: head)
        let col = v.cell
        var edits: [TextEdit] = []
        var appended = ""
        for (k, piece) in parts.enumerated() {
            let line = v.line + k
            if line > table.lineFeeds {
                appended += "\n" + String(repeating: " ", count: spaces(col)) + piece
                continue
            }
            let e = layout.entry(line)
            if e.layout.totalCells < col {
                let end = table.lineEnd(line)
                edits.append(TextEdit(end..<end, String(repeating: " ", count: spaces(col - e.layout.totalCells)) + piece))
            } else {
                let (br, _, _) = layout.byteRange(e, cells: col, col)
                let at = lineStart(line) + br.lowerBound
                edits.append(TextEdit(at..<at, piece))
            }
        }
        if !appended.isEmpty { edits.append(TextEdit(table.length..<table.length, appended)) }
        rect = nil
        model.apply(edits, kind: .other) { ranges in [Selection(ranges.first?.upperBound ?? head)] }
        afterEdit()
    }
}
