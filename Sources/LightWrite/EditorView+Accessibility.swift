import AppKit
import LightWriteCore

/// The editor as a text area for VoiceOver and other assistive apps. Ranges are in UTF-16 units of
/// the text including text being composed; lines are the rows on screen.
extension EditorView {
    /// Texts longer than this are only read range by range.
    private var wholeValueLimit: Int { 4 << 20 }

    private var markedUTF16: (start: Int, length: Int)? {
        marked.map { (model.table.utf16Offset(at: $0.start), ($0.text as NSString).length) }
    }

    private func modelOffset(utf16 units: Int) -> Int {
        guard let m = markedUTF16, units > m.start else { return model.table.offset(atUTF16: units) }
        return model.table.offset(atUTF16: max(m.start, units - m.length))
    }

    private func utf16Range(_ r: Range<Int>) -> NSRange {
        var a = model.table.utf16Offset(at: r.lowerBound), b = model.table.utf16Offset(at: r.upperBound)
        if let m = markedUTF16 {
            if a > m.start { a += m.length }
            if b >= m.start { b += m.length }
        }
        return NSRange(location: a, length: b - a)
    }

    /// Text of a visual row, with the line break that ends it.
    private func textRange(ofRow row: Int) -> Range<Int> {
        let (line, sub) = layout.position(ofRow: row)
        let e = layout.entry(line)
        let r = e.layout.rowRange(sub)
        let start = modelOffset(line: line, displayByte: r.lowerBound)
        if sub < e.layout.rowCount - 1 { return start..<max(start, modelOffset(line: line, displayByte: r.upperBound)) }
        return start..<(line < model.table.lineFeeds ? lineStart(line + 1) : model.table.length)
    }

    /// Tells assistive apps what changed; the others cost nothing.
    func postAccessibility(_ name: NSAccessibility.Notification) {
        if window?.firstResponder === self { NSAccessibility.post(element: self, notification: name) }
    }

    override func isAccessibilityElement() -> Bool { true }
    override func accessibilityRole() -> NSAccessibility.Role? { .textArea }
    override func accessibilityLabel() -> String? { "本文" }
    override func isAccessibilityEnabled() -> Bool { true }
    override func isAccessibilityFocused() -> Bool { window?.firstResponder === self }
    override func setAccessibilityFocused(_ focused: Bool) {
        if focused { window?.makeFirstResponder(self) }
    }

    override func accessibilityNumberOfCharacters() -> Int { model.table.utf16Length + (markedUTF16?.length ?? 0) }

    override func accessibilityValue() -> Any? {
        guard model.table.length <= wholeValueLimit else { return nil }
        return accessibilityString(for: NSRange(location: 0, length: accessibilityNumberOfCharacters()))
    }

    override func accessibilityString(for range: NSRange) -> String? { text(utf16: range) }

    override func accessibilityAttributedString(for range: NSRange) -> NSAttributedString? {
        NSAttributedString(string: text(utf16: range), attributes: [.accessibilityFont: [
            NSAccessibility.FontAttributeKey.fontName: metrics.font.fontName,
            .fontFamily: metrics.font.familyName ?? metrics.font.fontName,
            .fontSize: metrics.font.pointSize,
        ]])
    }

    override func accessibilitySelectedText() -> String? { text(utf16: selectedRange()) }
    override func setAccessibilitySelectedText(_ text: String?) {
        guard let text else { return }
        insertText(text.normalizedNewlines, replacementRange: NSRange(location: NSNotFound, length: 0))
    }

    override func accessibilitySelectedTextRange() -> NSRange { selectedRange() }
    override func setAccessibilitySelectedTextRange(_ range: NSRange) {
        unmarkText()
        setSelections([Selection(modelRange(utf16: range))])
    }

    override func accessibilitySelectedTextRanges() -> [NSValue]? {
        guard model.selections.count > 1 else { return [NSValue(range: selectedRange())] }
        return visibleSelections(visibleRows()).map { NSValue(range: utf16Range($0.range)) }
    }

    override func accessibilityInsertionPointLineNumber() -> Int { accessibilityLine(for: selectedRange().location) }

    override func accessibilityLine(for index: Int) -> Int {
        guard let m = markedUTF16, index > m.start, let state = marked else { return visualPos(of: modelOffset(utf16: index)).row }
        let line = model.table.line(at: state.start)
        let prefix = (state.text as NSString).substring(to: min(m.length, index - m.start)).utf8.count
        let after = index > m.start + m.length ? modelOffset(utf16: index) - state.start : 0
        return visualPos(display: min(state.start - lineStart(line) + prefix + after, layout.entry(line).bytes.count), line: line).row
    }

    override func accessibilityRange(forLine line: Int) -> NSRange {
        guard line >= 0, line < layout.totalRows else { return NSRange(location: NSNotFound, length: 0) }
        return utf16Range(textRange(ofRow: line))
    }

    override func accessibilityVisibleCharacterRange() -> NSRange {
        let rows = visibleRows()
        guard let first = rows.first, let last = rows.last else { return NSRange(location: 0, length: 0) }
        return utf16Range(textRange(ofRow: first).lowerBound..<textRange(ofRow: last).upperBound)
    }

    override func accessibilityRange(for index: Int) -> NSRange {
        let start = modelOffset(utf16: index)
        return utf16Range(start..<TextNavigation.nextCharacter(model.table, start))
    }

    override func accessibilityRange(for point: NSPoint) -> NSRange {
        let index = characterIndex(for: point)
        return index == NSNotFound ? NSRange(location: NSNotFound, length: 0) : accessibilityRange(for: index)
    }

    override func accessibilityFrame(for range: NSRange) -> NSRect {
        let first = firstRect(forCharacterRange: NSRange(location: range.location, length: 0), actualRange: nil)
        guard range.length > 0, let window else { return first }
        let last = firstRect(forCharacterRange: NSRange(location: NSMaxRange(range), length: 0), actualRange: nil)
        if abs(first.minY - last.minY) < 1 { return NSRect(x: first.minX, y: first.minY, width: max(1, last.minX - first.minX), height: first.height) }
        // Over several rows: the whole width of what is visible of them.
        let view = window.convertToScreen(convert(bounds, to: nil))
        let rows = NSRect(x: view.minX, y: last.minY, width: view.width, height: first.maxY - last.minY)
        let shown = rows.intersection(view)
        return shown.isEmpty ? first : shown
    }
}
