import AppKit
import LightWriteCore

extension EditorView: NSTextInputClient {
    override func keyDown(with event: NSEvent) {
        let flags = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
        if marked == nil, flags.contains(.option), flags.contains(.shift), !flags.contains(.command), let key = event.specialKey {
            switch key {
            case .upArrow: extendRect(dLine: -1, dCell: 0); return
            case .downArrow: extendRect(dLine: 1, dCell: 0); return
            case .leftArrow where rect != nil: extendRect(dLine: 0, dCell: -1); return
            case .rightArrow where rect != nil: extendRect(dLine: 0, dCell: 1); return
            default: break
            }
        }
        NSCursor.setHiddenUntilMouseMoves(true)
        interpretKeyEvents([event])
    }

    // MARK: NSTextInputClient

    func insertText(_ string: Any, replacementRange: NSRange) {
        guard !model.isReadOnly else { NSSound.beep(); return }
        let text = (string as? NSAttributedString)?.string ?? (string as? String) ?? ""
        if marked != nil {
            // A committed composition is its own undo step.
            clearMarked()
            model.breakUndoCoalescing()
            replaceSelections(with: text, kind: .typing)
            model.breakUndoCoalescing()
        } else if replacementRange.location != NSNotFound {
            let r = modelRange(utf16: replacementRange)
            model.apply([TextEdit(r, text)], kind: .typing)
            afterEdit()
        } else if settings.autoPairs && rect == nil && !text.isEmpty && model.typePairs(text) {
            afterEdit()
        } else {
            replaceSelections(with: text, kind: .typing)
        }
        inputContext?.invalidateCharacterCoordinates()
    }

    func setMarkedText(_ string: Any, selectedRange: NSRange, replacementRange: NSRange) {
        guard !model.isReadOnly else { inputContext?.discardMarkedText(); return }
        let attr = string as? NSAttributedString
        let text = attr?.string ?? (string as? String) ?? ""
        if marked == nil {
            if replacementRange.location != NSNotFound {
                let r = modelRange(utf16: replacementRange)
                model.apply([TextEdit(r, "")], kind: .other)
                model.selections = [Selection(r.lowerBound)]
            } else if rect != nil {
                if let r = rect, r.cells.0 != r.cells.1 { rectReplace("") }
            } else if model.selections.contains(where: { !$0.isEmpty }) {
                model.apply(model.selections.map { TextEdit($0.range, "") }, kind: .other)
            }
        }
        guard !text.isEmpty else {
            clearMarked()
            needsDisplay = true
            return
        }
        let start = marked?.start ?? (rect.map { rectCaretOffset($0) } ?? model.selections.last!.head)
        var clauses: [NSRange] = []
        attr?.enumerateAttribute(.underlineStyle, in: NSRange(location: 0, length: attr!.length)) { _, r, _ in clauses.append(r) }
        if clauses.count <= 1 { clauses = [] }
        marked = MarkedState(text: text, selected: selectedRange, start: start, clauses: clauses)
        let line = model.table.line(at: start)
        layout.setOverlay((line, start - lineStart(line), Array(text.utf8)))
        scrollToVisible(start)
        caretOn = true
        needsDisplay = true
    }

    func unmarkText() {
        guard let m = marked else { return }
        clearMarked()
        replaceSelections(with: m.text, kind: .typing)
    }

    func clearMarked() {
        marked = nil
        layout.setOverlay(nil)
        needsDisplay = true
    }

    func selectedRange() -> NSRange {
        if let m = marked {
            return NSRange(location: model.table.utf16Offset(at: m.start) + m.selected.location, length: m.selected.length)
        }
        let s = rect.map { Selection(rectCaretOffset($0)) } ?? model.selections.last ?? Selection(0)
        let a = model.table.utf16Offset(at: s.range.lowerBound)
        let b = s.isEmpty ? a : model.table.utf16Offset(at: s.range.upperBound)
        return NSRange(location: a, length: b - a)
    }

    func markedRange() -> NSRange {
        guard let m = marked else { return NSRange(location: NSNotFound, length: 0) }
        return NSRange(location: model.table.utf16Offset(at: m.start), length: (m.text as NSString).length)
    }

    func hasMarkedText() -> Bool { marked != nil }

    func validAttributesForMarkedText() -> [NSAttributedString.Key] {
        [.underlineStyle, .underlineColor, .markedClauseSegment]
    }

    func attributedSubstring(forProposedRange range: NSRange, actualRange: NSRangePointer?) -> NSAttributedString? {
        let total = model.table.utf16Length + (marked.map { ($0.text as NSString).length } ?? 0)
        let loc = max(0, min(range.location, total))
        let end = min(total, loc + min(range.length, 20_000))
        actualRange?.pointee = NSRange(location: loc, length: end - loc)
        return NSAttributedString(string: text(utf16: NSRange(location: loc, length: end - loc)), attributes: [.font: metrics.font])
    }

    /// Text of a range in the document with the marked text in it.
    func text(utf16 range: NSRange) -> String {
        let total = model.table.utf16Length + (marked.map { ($0.text as NSString).length } ?? 0)
        let loc = max(0, min(range.location, total))
        let end = min(total, loc + range.length)
        var s = ""
        if let m = marked {
            let ms = model.table.utf16Offset(at: m.start)
            let ml = (m.text as NSString).length
            if loc < ms { s += modelString(utf16: loc..<min(end, ms)) }
            if end > ms && loc < ms + ml {
                s += (m.text as NSString).substring(with: NSRange(location: max(loc, ms) - ms, length: min(end, ms + ml) - max(loc, ms)))
            }
            if end > ms + ml { s += modelString(utf16: max(loc, ms + ml) - ml..<end - ml) }
        } else {
            s = modelString(utf16: loc..<end)
        }
        return s
    }

    func firstRect(forCharacterRange range: NSRange, actualRange: NSRangePointer?) -> NSRect {
        actualRange?.pointee = range
        var line: Int
        var rel: Int
        if let m = marked {
            let ms = model.table.utf16Offset(at: m.start)
            let ml = (m.text as NSString).length
            line = model.table.line(at: m.start)
            if range.location >= ms && range.location <= ms + ml {
                let prefix = ((m.text as NSString).substring(to: range.location - ms) as String).utf8.count
                rel = m.start - lineStart(line) + prefix
            } else {
                let u = range.location > ms ? range.location - ml : range.location
                let off = model.table.offset(atUTF16: u)
                line = model.table.line(at: off)
                rel = displayByte(line: line, modelOffset: off)
            }
        } else {
            let off = model.table.offset(atUTF16: range.location)
            line = model.table.line(at: off)
            rel = displayByte(line: line, modelOffset: off)
        }
        let p = displayCaretPoint(line: line, display: rel)
        let r = NSRect(x: p.x, y: p.y, width: halfWidth, height: lineHeight)
        guard let window else { return r }
        return window.convertToScreen(convert(r, to: nil))
    }

    func characterIndex(for point: NSPoint) -> Int {
        guard let window else { return NSNotFound }
        let local = convert(window.convertPoint(fromScreen: point), from: nil)
        let off = offset(at: local)
        var u = model.table.utf16Offset(at: off)
        if let m = marked, off >= m.start { u += (m.text as NSString).length }
        return u
    }

    override func doCommand(by selector: Selector) {
        if responds(to: selector) {
            perform(selector, with: nil)
        } else {
            nextResponder?.tryToPerform(selector, with: nil)
        }
    }

    private func modelString(utf16 r: Range<Int>) -> String {
        guard !r.isEmpty else { return "" }
        let a = model.table.offset(atUTF16: r.lowerBound), b = model.table.offset(atUTF16: r.upperBound)
        return model.table.string(in: a..<b)
    }

    func modelRange(utf16 r: NSRange) -> Range<Int> {
        let a = model.table.offset(atUTF16: r.location)
        let b = model.table.offset(atUTF16: r.location + r.length)
        return a..<max(a, b)
    }

    // MARK: Movement commands

    private var table: PieceTable { model.table }

    func moveSelections(extend: Bool, _ f: (Selection) -> Int) {
        verticalGoal = nil
        let out = model.selections.map { s -> Selection in
            let h = f(s)
            return extend ? Selection(anchor: s.anchor, head: h) : Selection(h)
        }
        setSelections(out)
    }

    override func moveLeft(_ sender: Any?) {
        moveSelections(extend: false) { $0.isEmpty ? TextNavigation.previousCharacter(self.table, $0.head) : $0.range.lowerBound }
    }
    override func moveRight(_ sender: Any?) {
        moveSelections(extend: false) { $0.isEmpty ? TextNavigation.nextCharacter(self.table, $0.head) : $0.range.upperBound }
    }
    override func moveLeftAndModifySelection(_ sender: Any?) {
        moveSelections(extend: true) { TextNavigation.previousCharacter(self.table, $0.head) }
    }
    override func moveRightAndModifySelection(_ sender: Any?) {
        moveSelections(extend: true) { TextNavigation.nextCharacter(self.table, $0.head) }
    }
    override func moveBackward(_ sender: Any?) { moveLeft(sender) }
    override func moveForward(_ sender: Any?) { moveRight(sender) }
    override func moveBackwardAndModifySelection(_ sender: Any?) { moveLeftAndModifySelection(sender) }
    override func moveForwardAndModifySelection(_ sender: Any?) { moveRightAndModifySelection(sender) }

    override func moveWordLeft(_ sender: Any?) { moveSelections(extend: false) { TextNavigation.previousWord(self.table, $0.head) } }
    override func moveWordRight(_ sender: Any?) { moveSelections(extend: false) { TextNavigation.nextWord(self.table, $0.head) } }
    override func moveWordLeftAndModifySelection(_ sender: Any?) { moveSelections(extend: true) { TextNavigation.previousWord(self.table, $0.head) } }
    override func moveWordRightAndModifySelection(_ sender: Any?) { moveSelections(extend: true) { TextNavigation.nextWord(self.table, $0.head) } }
    override func moveWordBackward(_ sender: Any?) { moveWordLeft(sender) }
    override func moveWordForward(_ sender: Any?) { moveWordRight(sender) }
    override func moveWordBackwardAndModifySelection(_ sender: Any?) { moveWordLeftAndModifySelection(sender) }
    override func moveWordForwardAndModifySelection(_ sender: Any?) { moveWordRightAndModifySelection(sender) }

    override func moveUp(_ sender: Any?) { moveVertical(-1, extend: false) }
    override func moveDown(_ sender: Any?) { moveVertical(1, extend: false) }
    override func moveUpAndModifySelection(_ sender: Any?) { moveVertical(-1, extend: true) }
    override func moveDownAndModifySelection(_ sender: Any?) { moveVertical(1, extend: true) }

    func moveVertical(_ delta: Int, extend: Bool) {
        rect = nil
        let sels = model.selections
        let goals = (verticalGoal?.count == sels.count ? verticalGoal : nil) ?? sels.map { s -> Double in
            let from = !extend && !s.isEmpty ? (delta < 0 ? s.range.lowerBound : s.range.upperBound) : s.head
            return Double(visualPos(of: from).cellInRow)
        }
        let total = layout.totalRows
        var out: [Selection] = []
        for (i, s) in sels.enumerated() {
            let from = !extend && !s.isEmpty ? (delta < 0 ? s.range.lowerBound : s.range.upperBound) : s.head
            let v = visualPos(of: from)
            let target = v.row + delta
            var head: Int
            if target < 0 {
                head = 0
            } else if target >= total {
                head = table.length
            } else {
                let (line, sub) = layout.position(ofRow: target)
                let e = layout.entry(line)
                let rel = layout.byte(e, row: sub, cell: goals[i] + Double(e.layout.rows[sub].cell))
                head = modelOffset(line: line, displayByte: rel)
            }
            out.append(extend ? Selection(anchor: s.anchor, head: head) : Selection(head))
        }
        model.selections = normalized(out)
        model.breakUndoCoalescing()
        verticalGoal = model.selections.count == goals.count ? goals : nil
        scrollToCaret()
        selectionDidChange()
    }

    /// Start of the visual row; on the first row toggles between indentation and column 0.
    func rowStart(_ offset: Int, smart: Bool) -> Int {
        let line = table.line(at: offset)
        let ls = lineStart(line)
        let v = visualPos(of: offset)
        if v.sub > 0 {
            let e = layout.entry(line)
            return modelOffset(line: line, displayByte: e.layout.rows[v.sub].byte)
        }
        guard smart else { return ls }
        let bytes = table.bytes(in: ls..<min(table.lineEnd(line), ls + 4096))
        let indent = bytes.prefix { $0 == 32 || $0 == 9 }.count
        return offset == ls + indent ? ls : ls + indent
    }

    func rowEnd(_ offset: Int) -> Int {
        let line = table.line(at: offset)
        let v = visualPos(of: offset)
        let e = layout.entry(line)
        if v.sub < e.layout.rowCount - 1 {
            let next = e.layout.rows[v.sub + 1].byte
            var b = next - 1
            while b > 0 && e.bytes[b] & 0xC0 == 0x80 { b -= 1 }
            return modelOffset(line: line, displayByte: b)
        }
        return table.lineEnd(line)
    }

    override func moveToBeginningOfLine(_ sender: Any?) { moveSelections(extend: false) { self.rowStart($0.head, smart: true) } }
    override func moveToEndOfLine(_ sender: Any?) { moveSelections(extend: false) { self.rowEnd($0.head) } }
    override func moveToBeginningOfLineAndModifySelection(_ sender: Any?) { moveSelections(extend: true) { self.rowStart($0.head, smart: true) } }
    override func moveToEndOfLineAndModifySelection(_ sender: Any?) { moveSelections(extend: true) { self.rowEnd($0.head) } }
    override func moveToLeftEndOfLine(_ sender: Any?) { moveToBeginningOfLine(sender) }
    override func moveToRightEndOfLine(_ sender: Any?) { moveToEndOfLine(sender) }
    override func moveToLeftEndOfLineAndModifySelection(_ sender: Any?) { moveToBeginningOfLineAndModifySelection(sender) }
    override func moveToRightEndOfLineAndModifySelection(_ sender: Any?) { moveToEndOfLineAndModifySelection(sender) }

    override func moveToBeginningOfParagraph(_ sender: Any?) { moveSelections(extend: false) { self.lineStart(self.table.line(at: $0.head)) } }
    override func moveToEndOfParagraph(_ sender: Any?) { moveSelections(extend: false) { self.table.lineEnd(self.table.line(at: $0.head)) } }
    override func moveToBeginningOfParagraphAndModifySelection(_ sender: Any?) { moveSelections(extend: true) { self.lineStart(self.table.line(at: $0.head)) } }
    override func moveToEndOfParagraphAndModifySelection(_ sender: Any?) { moveSelections(extend: true) { self.table.lineEnd(self.table.line(at: $0.head)) } }

    override func moveToBeginningOfDocument(_ sender: Any?) { setSelections([Selection(0)]) }
    override func moveToEndOfDocument(_ sender: Any?) { setSelections([Selection(table.length)]) }
    override func moveToBeginningOfDocumentAndModifySelection(_ sender: Any?) {
        let s = model.selections.last ?? Selection(0)
        setSelections([Selection(anchor: s.anchor, head: 0)])
    }
    override func moveToEndOfDocumentAndModifySelection(_ sender: Any?) {
        let s = model.selections.last ?? Selection(0)
        setSelections([Selection(anchor: s.anchor, head: table.length)])
    }

    var pageRows: Int { max(1, Int(bounds.height / lineHeight) - 2) }

    override func pageUp(_ sender: Any?) { scrollRows(-pageRows); moveVertical(-pageRows, extend: false) }
    override func pageDown(_ sender: Any?) { scrollRows(pageRows); moveVertical(pageRows, extend: false) }
    override func pageUpAndModifySelection(_ sender: Any?) { scrollRows(-pageRows); moveVertical(-pageRows, extend: true) }
    override func pageDownAndModifySelection(_ sender: Any?) { scrollRows(pageRows); moveVertical(pageRows, extend: true) }
    override func scrollPageUp(_ sender: Any?) { scrollRows(-pageRows) }
    override func scrollPageDown(_ sender: Any?) { scrollRows(pageRows) }
    override func scrollLineUp(_ sender: Any?) { scrollRows(-1) }
    override func scrollLineDown(_ sender: Any?) { scrollRows(1) }
    override func scrollToBeginningOfDocument(_ sender: Any?) { scroll(to: NSPoint(x: 0, y: 0)) }
    override func scrollToEndOfDocument(_ sender: Any?) { scroll(to: NSPoint(x: 0, y: CGFloat(layout.totalRows) * lineHeight)) }

    func scrollRows(_ n: Int) {
        scroll(to: NSPoint(x: scrollOrigin.x, y: scrollOrigin.y + CGFloat(n) * lineHeight))
    }

    override func centerSelectionInVisibleArea(_ sender: Any?) {
        if let s = model.selections.last { scrollToVisible(s.head, center: true) }
    }

    override func selectAll(_ sender: Any?) { setSelections([Selection(anchor: 0, head: table.length)], scroll: false) }

    override func selectLine(_ sender: Any?) {
        setSelections(model.selections.map { s in
            let l0 = table.line(at: s.range.lowerBound), l1 = table.line(at: s.range.upperBound)
            return Selection(anchor: lineStart(l0), head: min(table.length, table.lineEnd(l1) + 1))
        })
    }

    override func selectWord(_ sender: Any?) {
        setSelections(model.selections.map { Selection(TextNavigation.wordRange(table, at: $0.head)) })
    }

    override func cancelOperation(_ sender: Any?) {
        if rect != nil {
            let r = rect!
            rect = nil
            setSelections([Selection(rectCaretOffset(r))])
        } else if model.selections.count > 1 {
            setSelections([model.selections.last!])
        } else {
            nextResponder?.tryToPerform(#selector(cancelOperation(_:)), with: sender)
        }
    }

    // MARK: Editing commands

    func afterEdit() {
        verticalGoal = nil
        scrollToCaret()
        selectionDidChange()
    }

    func replaceSelections(with text: String, kind: EditKind) {
        if rect != nil { rectReplace(text); return }
        model.apply(model.selections.map { TextEdit($0.range, text) }, kind: kind)
        afterEdit()
    }

    /// Applies deletion ranges (merged), leaving carets at their starts.
    func deleteRanges(_ ranges: [Range<Int>], kind: EditKind) {
        let sorted = ranges.sorted { $0.lowerBound < $1.lowerBound }
        var merged: [Range<Int>] = []
        for r in sorted {
            if let last = merged.last, r.lowerBound <= last.upperBound {
                merged[merged.count - 1] = last.lowerBound..<max(last.upperBound, r.upperBound)
            } else { merged.append(r) }
        }
        guard merged.contains(where: { !$0.isEmpty }) else { NSSound.beep(); return }
        model.apply(merged.map { TextEdit($0, "") }, kind: kind)
        afterEdit()
    }

    override func deleteBackward(_ sender: Any?) {
        if rect != nil { rectDelete(backward: true); return }
        if settings.autoPairs && model.typePairs("") { afterEdit(); return }
        deleteRanges(model.selections.map { s in
            if !s.isEmpty { return s.range }
            if softTabs, let r = softTabDeletion(s.head) { return r }
            return TextNavigation.previousCharacter(table, s.head)..<s.head
        }, kind: .deleteBackward)
    }

    override func deleteBackwardByDecomposingPreviousCharacter(_ sender: Any?) { deleteBackward(sender) }

    override func deleteForward(_ sender: Any?) {
        if rect != nil { rectDelete(backward: false); return }
        deleteRanges(model.selections.map { s in
            s.isEmpty ? s.head..<TextNavigation.nextCharacter(table, s.head) : s.range
        }, kind: .deleteForward)
    }

    override func deleteWordBackward(_ sender: Any?) {
        deleteRanges(model.selections.map { $0.isEmpty ? TextNavigation.previousWord(table, $0.head)..<$0.head : $0.range }, kind: .other)
    }
    override func deleteWordForward(_ sender: Any?) {
        deleteRanges(model.selections.map { $0.isEmpty ? $0.head..<TextNavigation.nextWord(table, $0.head) : $0.range }, kind: .other)
    }
    override func deleteToBeginningOfLine(_ sender: Any?) {
        deleteRanges(model.selections.map { $0.isEmpty ? rowStart($0.head, smart: false)..<$0.head : $0.range }, kind: .other)
    }
    override func deleteToEndOfLine(_ sender: Any?) {
        deleteRanges(model.selections.map { s in
            guard s.isEmpty else { return s.range }
            let end = table.lineEnd(table.line(at: s.head))
            return s.head..<(end == s.head ? min(table.length, end + 1) : end)
        }, kind: .other)
    }
    override func deleteToEndOfParagraph(_ sender: Any?) { deleteToEndOfLine(sender) }

    /// With soft tabs, backspace in leading spaces removes back to the previous tab stop.
    private func softTabDeletion(_ head: Int) -> Range<Int>? {
        let line = table.line(at: head)
        let ls = lineStart(line)
        guard head > ls else { return nil }
        let before = table.bytes(in: max(ls, head - 64)..<head)
        guard head - ls <= 64, before.allSatisfy({ $0 == 32 }) else { return nil }
        let tab = layout.params.tabWidth
        let n = (head - ls) % tab == 0 ? tab : (head - ls) % tab
        return (head - min(n, head - ls))..<head
    }

    override func insertNewline(_ sender: Any?) {
        if languageName == "Markdown", rect == nil {
            if marked != nil { unmarkText(); return }
            guard !model.isReadOnly else { NSSound.beep(); return }
            do {
                try model.applyMarkdown(settings.autoIndent ? "enterIndent" : "enter")
                afterEdit()
                return
            } catch { /* Fall back to an ordinary newline for overlapping list edits. */ }
        }
        if rect != nil { rect = nil }
        let edits = model.selections.map { s -> TextEdit in
            var indent = ""
            if settings.autoIndent {
                let ls = lineStart(table.line(at: s.range.lowerBound))
                let bytes = table.bytes(in: ls..<min(s.range.lowerBound, ls + 1024))
                indent = String(decoding: bytes.prefix { $0 == 32 || $0 == 9 }, as: UTF8.self)
            }
            return TextEdit(s.range, "\n" + indent)
        }
        model.apply(edits, kind: .other)
        afterEdit()
    }
    override func insertLineBreak(_ sender: Any?) { insertNewline(sender) }
    override func insertNewlineIgnoringFieldEditor(_ sender: Any?) { insertNewline(sender) }

    override func insertTab(_ sender: Any?) {
        if rect == nil && model.selections.contains(where: { table.line(at: $0.range.lowerBound) != table.line(at: $0.range.upperBound) }) {
            shiftRight(sender)
            return
        }
        if softTabs {
            let tab = layout.params.tabWidth
            if rect != nil {
                rectReplace(String(repeating: " ", count: tab - (rect!.cells.0 / cellsPerHalf) % tab))
                return
            }
            model.apply(model.selections.map { s in
                let cell = visualPos(of: s.range.lowerBound).cell
                return TextEdit(s.range, String(repeating: " ", count: tab - (cell / cellsPerHalf) % tab))
            }, kind: .typing)
            afterEdit()
        } else {
            replaceSelections(with: "\t", kind: .typing)
        }
    }
    override func insertTabIgnoringFieldEditor(_ sender: Any?) { insertTab(sender) }
    override func insertBacktab(_ sender: Any?) { shiftLeft(sender) }
}
