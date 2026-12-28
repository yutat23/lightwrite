import AppKit
import LightWriteCore

struct RowKey: Hashable {
    var line: Int
    var sub: Int
    var clip: Int
}

/// Pre-positioned glyph runs for one visual row (x relative to the row's first cell).
final class RowRender {
    struct Run {
        let font: CTFont
        let color: CGColor
        let glyphs: [CGGlyph]
        let positions: [CGPoint]
    }
    var runs: [Run] = []
    var tabs: [CGFloat] = []
    var spaces: [CGFloat] = []
    var wideSpaces: [CGFloat] = []
    /// Syntax state the row was colored from; nil while it was unknown (or without a highlighter).
    var state: UInt8?
}

private let colorKey = NSAttributedString.Key("LWColor")

extension EditorView {
    private var longRowCells: Int { 4000 * cellsPerHalf }
    private var clipBlock: Int { 1024 * cellsPerHalf }

    override func draw(_ dirtyRect: NSRect) {
        guard let ctx = NSGraphicsContext.current?.cgContext else { return }
        let bg = theme.color(theme.background)
        ctx.setFillColor(bg.cgColor)
        ctx.fill(dirtyRect)

        let rows = visibleRows()
        let lastVisibleLine = layout.position(ofRow: max(rows.lowerBound, rows.upperBound - 1)).line
        // After an edit only a few line states are missing: get them now, so this frame is final.
        if let h = highlighter, h.validLines <= lastVisibleLine, h.validLines + 2000 > lastVisibleLine {
            _ = h.advance(model.table, to: lastVisibleLine, budget: 0.002)
        }
        let lh = lineHeight
        let cw = cellWidth
        let focused = window?.isKeyWindow == true && window?.firstResponder === self
        let tx = textOriginX - hScroll
        let textLeft = settings.showLineNumbers ? gutterWidth : 0

        let annotations = (delegate as? EditorWindowController)?.doc?.annotations
        let selections = visibleSelections(rows)
        // Caret lines for current-line highlight.
        var caretLines = Set<Int>()
        if settings.highlightCurrentLine && rect == nil {
            for s in selections where s.isEmpty { caretLines.insert(model.table.line(at: s.head)) }
        }

        ctx.saveGState()
        ctx.clip(to: NSRect(x: textLeft, y: dirtyRect.minY, width: bounds.width - textLeft, height: dirtyRect.height))
        ctx.textMatrix = CGAffineTransform(scaleX: 1, y: -1)

        // Box selection sits under the text.
        if let r = rect { drawRect(ctx, r, rows: rows, tx: tx, focused: focused) }

        let word = selectedWord()
        var lastLine = -1
        var lineInfo: (start: Int, end: Int, entry: EditorLayout.LineEntry)?
        for row in rows {
            let y = rowY(row)
            if y + lh < dirtyRect.minY || y > dirtyRect.maxY { continue }
            let (line, sub) = layout.position(ofRow: row)
            if line != lastLine {
                let range = model.table.lineRange(line)
                lineInfo = (range.lowerBound, range.upperBound, layout.entry(line))
                lastLine = line
            }
            guard let info = lineInfo else { continue }
            let e = info.entry
            let rr = e.layout.rowRange(sub)
            let rowCell = e.layout.rows[sub].cell
            let isLastRow = sub == e.layout.rowCount - 1

            if caretLines.contains(line) {
                ctx.setFillColor(theme.color(theme.currentLine).cgColor)
                ctx.fill(NSRect(x: textLeft, y: y, width: bounds.width - textLeft, height: lh))
            }

            if let markers = annotations?.markers, !markers.isEmpty, !rr.isEmpty {
                // Limit matching to the visible part of even a very long row, plus overlap.
                let firstCell = rowCell + max(0, Int((textLeft - tx) / cw))
                let endCell = max(firstCell, rowCell + Int((bounds.width - tx) / cw) + 1)
                for marker in markers {
                    let extra = marker.word.utf8.count
                    var start = max(0, layout.byte(e, row: sub, cell: Double(firstCell)) - extra)
                    while start > 0 && start < e.bytes.count && (e.bytes[start] & 0xC0) == 0x80 { start -= 1 }
                    let end = min(e.bytes.count, layout.byte(e, row: sub, cell: Double(endCell)) + extra)
                    guard start < end else { continue }
                    e.bytes.withUnsafeBufferPointer { buf in
                        guard let base = buf.baseAddress else { return }
                        marker.matcher.forEachMatch(base, length: buf.count, in: start..<end) { match in
                            let a = max(match.range.lowerBound, rr.lowerBound), b = min(match.range.upperBound, rr.upperBound)
                            if a < b {
                                let x = CGFloat(self.layout.cellAndRow(e, byte: a).cell - rowCell) * cw
                                let right = CGFloat(self.cellIn(e, byte: b, row: sub) - rowCell) * cw
                                ctx.setFillColor(EditorAnnotations.colors[marker.color].withAlphaComponent(0.38).cgColor)
                                ctx.fill(NSRect(x: tx + x, y: y + 1, width: max(2, right - x), height: lh - 2))
                            }
                            return true
                        }
                    }
                }
            }

            // The other places of the selected word.
            if let word, !rr.isEmpty {
                let firstCell = rowCell + max(0, Int((textLeft - tx) / cw))
                let lo = layout.byte(e, row: sub, cell: Double(firstCell))
                let hi = min(rr.upperBound, layout.byte(e, row: sub, cell: Double(max(firstCell, rowCell + Int((bounds.width - tx) / cw) + 1))) + 4)
                ctx.setFillColor(theme.color(theme.foreground).withAlphaComponent(0.12).cgColor)
                e.bytes.withUnsafeBufferPointer { buf in
                    guard let base = buf.baseAddress, lo < hi else { return }
                    word.forEachMatch(base, length: buf.count, in: lo..<hi) { match in
                        let r = match.range
                        let place = info.start + r.lowerBound..<info.start + r.upperBound
                        guard r.upperBound <= rr.upperBound, TextNavigation.wordRange(self.model.table, at: place.lowerBound) == place else { return true }
                        let x = CGFloat(self.layout.cellAndRow(e, byte: r.lowerBound).cell - rowCell) * cw
                        let right = CGFloat(self.cellIn(e, byte: r.upperBound, row: sub) - rowCell) * cw
                        ctx.fill(NSRect(x: tx + x, y: y + 1, width: right - x, height: lh - 2))
                        return true
                    }
                }
            }

            // Find matches.
            if findGeneration == model.generation && !findMatches.isEmpty {
                drawMatches(ctx, line: line, info: (info.start, info.end), e: e, sub: sub, rowCell: rowCell, y: y, tx: tx)
            }

            // Selections.
            if rect == nil {
                let selColor = theme.color(focused ? theme.selection : theme.inactiveSelection).cgColor
                ctx.setFillColor(selColor)
                for s in selections where !s.isEmpty {
                    let r = s.range
                    if r.upperBound < info.start || r.lowerBound > info.end { continue }
                    let a = max(r.lowerBound, info.start), b = min(r.upperBound, info.end)
                    let da = displayByte(line: line, modelOffset: a), db = displayByte(line: line, modelOffset: b)
                    let lo = max(da, rr.lowerBound), hi = min(db, rr.upperBound)
                    let includesNewline = isLastRow && r.upperBound > info.end
                    if lo > hi || (lo == hi && !includesNewline) { continue }
                    let x0 = CGFloat(layout.cellAndRow(e, byte: lo).cell - rowCell) * cw
                    var x1 = CGFloat(cellIn(e, byte: hi, row: sub) - rowCell) * cw
                    if includesNewline { x1 += halfWidth * 0.7 }
                    if x1 > x0 { ctx.fill(NSRect(x: tx + x0, y: y, width: x1 - x0, height: lh)) }
                }
            }

            // Text.
            let rowCells = (isLastRow ? e.layout.totalCells : e.layout.rows[sub + 1].cell) - rowCell
            var clip = 0
            if rowCells > longRowCells {
                let firstVisible = Int(max(0, hScroll) / cw)
                clip = (firstVisible / clipBlock) * clipBlock
            }
            let render = rowRender(line: line, sub: sub, entry: e, clip: clip, rowCells: rowCells)
            let baseY = y + metrics.baseline
            if settings.invisibles.marksText { drawInvisibles(ctx, render, x: tx, baseY: baseY, y: y) }
            drawRuns(ctx, render, x: tx, baseY: baseY)
            if isLastRow && settings.invisibles.newlines && line < model.table.lineFeeds {
                drawSymbol(ctx, "↵", x: tx + CGFloat(rowCells) * cw + 1, baseY: baseY)
            }
            if isLastRow && settings.invisibles.endOfFile && line == model.table.lineFeeds {
                drawSymbol(ctx, "[EOF]", x: tx + CGFloat(rowCells) * cw + 2, baseY: baseY)
            }

            // Marked text underline.
            if let m = marked, let ov = layout.overlay, ov.line == line {
                drawMarkedUnderline(ctx, m, ov: ov, e: e, sub: sub, rowCell: rowCell, y: y, tx: tx)
            }
        }


        if settings.showPageGuide {
            let x = tx + CGFloat(settings.pageGuideColumn) * halfWidth
            ctx.setFillColor(theme.color(theme.pageGuide).cgColor)
            ctx.fill(NSRect(x: floor(x), y: dirtyRect.minY, width: 1, height: dirtyRect.height))
        }

        drawBrackets(ctx, rows: rows)

        // Carets.
        if focused && caretOn {
            ctx.setFillColor(theme.color(theme.caret).cgColor)
            let w = CGFloat(settings.caretWidth)
            if let m = marked {
                let off = caretInMarked(m)
                let p = displayCaretPoint(line: model.table.line(at: m.start), display: off)
                ctx.fill(NSRect(x: p.x - w / 2, y: p.y, width: w, height: lh))
            } else if rect == nil {
                for s in selections {
                    let p = caretPoint(s.head)
                    ctx.fill(NSRect(x: round(p.x - w / 2), y: p.y, width: w, height: lh))
                }
            }
        }
        ctx.restoreGState()

        if settings.showLineNumbers { drawGutter(ctx, rows: rows, dirtyRect: dirtyRect, caretLines: caretLines) }
        scheduleHighlight(upTo: lastVisibleLine)
    }

    /// Draws the glyphs of a row at `x` and its baseline. The text matrix must be flipped.
    func drawRuns(_ ctx: CGContext, _ render: RowRender, x: CGFloat, baseY: CGFloat) {
        for run in render.runs {
            ctx.textPosition = .zero  // glyph positions are relative to the text position
            ctx.setFillColor(run.color)
            withUnsafeTemporaryAllocation(of: CGPoint.self, capacity: run.positions.count) { shifted in
                // Positions are in text space; the flipped text matrix negates y.
                for (i, p) in run.positions.enumerated() { shifted.initializeElement(at: i, to: CGPoint(x: p.x + x, y: -baseY)) }
                CTFontDrawGlyphs(run.font, run.glyphs, shifted.baseAddress!, run.glyphs.count, ctx)
            }
        }
    }

    /// Finds the selected text elsewhere if it is exactly one word.
    private func selectedWord() -> Matcher? {
        guard settings.highlightSameWord, rect == nil, marked == nil, model.selections.count == 1,
              let r = model.selections.first?.range, !r.isEmpty, r.count <= 200,
              TextNavigation.wordRange(model.table, at: r.lowerBound) == r else { return nil }
        let word = model.table.string(in: r)
        if wordMatcher?.word != word {
            guard let first = word.unicodeScalars.first, first == "_" || CharacterSet.alphanumerics.contains(first),
                  let regex = try? Regex(word, options: SearchOptions(caseSensitive: true)) else { wordMatcher = nil; return nil }
            wordMatcher = (word, regex.makeMatcher())
        }
        return wordMatcher?.matcher
    }

    /// Marks the bracket at the caret and its partner.
    private func drawBrackets(_ ctx: CGContext, rows: Range<Int>) {
        guard settings.highlightBrackets, rect == nil, marked == nil, model.selections.count == 1,
              let s = model.selections.first, s.isEmpty else { return }
        if bracketCache?.generation != model.generation || bracketCache?.caret != s.head {
            // Looked up on every move of the caret: not too far.
            bracketCache = (model.generation, s.head, BracketPair.matching(model.table, at: s.head, limit: 256 << 10))
        }
        guard let pair = bracketCache?.pair else { return }
        let color = theme.color(theme.foreground)
        for r in [pair.open, pair.close] {
            let v = visualPos(of: r.lowerBound)
            guard rows.contains(v.row) else { continue }
            let e = layout.entry(v.line)
            let end = cellIn(e, byte: r.upperBound - lineStart(v.line), row: v.sub)
            let box = NSRect(x: textOriginX + CGFloat(v.cellInRow) * cellWidth - hScroll, y: rowY(v.row) + 1,
                             width: CGFloat(end - v.cell) * cellWidth, height: lineHeight - 2)
            ctx.setFillColor(color.withAlphaComponent(0.14).cgColor)
            ctx.fill(box)
            ctx.setStrokeColor(color.withAlphaComponent(0.4).cgColor)
            ctx.setLineWidth(1)
            ctx.stroke(box.insetBy(dx: 0.5, dy: 0.5))
        }
    }

    /// The selections touching the visible rows; there can be many thousands in all.
    func visibleSelections(_ rows: Range<Int>) -> [Selection] {
        guard model.selections.count > 1 else { return model.selections }
        let first = lineStart(layout.position(ofRow: rows.lowerBound).line)
        let last = model.table.lineEnd(layout.position(ofRow: max(rows.lowerBound, rows.upperBound - 1)).line)
        return model.selections.filter { max($0.anchor, $0.head) >= first && min($0.anchor, $0.head) <= last }
    }

    func cellIn(_ e: EditorLayout.LineEntry, byte: Int, row: Int) -> Int {
        // Cell of `byte`, treating a row-end offset as the end of `row` (not the start of the next).
        let rr = e.layout.rowRange(row)
        if byte >= rr.upperBound && row < e.layout.rowCount - 1 {
            return e.layout.rows[row + 1].cell
        }
        return layout.cellAndRow(e, byte: byte).cell
    }

    private func drawMatches(_ ctx: CGContext, line: Int, info: (start: Int, end: Int), e: EditorLayout.LineEntry,
                             sub: Int, rowCell: Int, y: CGFloat, tx: CGFloat) {
        // First match ending after the line start.
        var lo = 0, hi = findMatches.count
        while lo < hi {
            let mid = (lo + hi) / 2
            if findMatches[mid].upperBound <= info.start && !(findMatches[mid].isEmpty && findMatches[mid].lowerBound == info.start) { lo = mid + 1 } else { hi = mid }
        }
        let rr = e.layout.rowRange(sub)
        var i = lo
        while i < findMatches.count && findMatches[i].lowerBound <= info.end {
            let m = findMatches[i]
            i += 1
            let da = displayByte(line: line, modelOffset: max(m.lowerBound, info.start))
            let db = displayByte(line: line, modelOffset: min(m.upperBound, info.end))
            let a = max(da, rr.lowerBound), b = min(db, rr.upperBound)
            if a > b || (a == b && !m.isEmpty) { continue }
            let x0 = CGFloat(layout.cellAndRow(e, byte: a).cell - rowCell) * cellWidth
            var x1 = CGFloat(cellIn(e, byte: b, row: sub) - rowCell) * cellWidth
            if m.upperBound > info.end { x1 += halfWidth * 0.5 }
            let isCurrent = m == currentFindMatch
            ctx.setFillColor(theme.color(isCurrent ? theme.findCurrent : theme.findMatch).cgColor)
            let r = NSRect(x: tx + x0, y: y + 1, width: max(2, x1 - x0), height: lineHeight - 2)
            ctx.addPath(CGPath(roundedRect: r, cornerWidth: 2.5, cornerHeight: 2.5, transform: nil))
            ctx.fillPath()
        }
    }

    private func drawRect(_ ctx: CGContext, _ r: RectSelection, rows: Range<Int>, tx: CGFloat, focused: Bool) {
        let (c0, c1) = r.cells
        ctx.setFillColor(theme.color(focused ? theme.selection : theme.inactiveSelection).cgColor)
        let firstLine = layout.position(ofRow: rows.lowerBound).line
        let lastLine = layout.position(ofRow: max(rows.lowerBound, rows.upperBound - 1)).line
        let lines = max(r.lines.lowerBound, firstLine)...max(max(r.lines.lowerBound, firstLine), min(r.lines.upperBound, lastLine))
        for line in lines where r.lines.contains(line) {
            let e = layout.entry(line)
            let row0 = layout.firstRow(ofLine: line)
            for sub in 0..<e.layout.rowCount {
                let rowCell = e.layout.rows[sub].cell
                let rowEnd = sub + 1 < e.layout.rowCount ? e.layout.rows[sub + 1].cell : Int.max
                let a = max(c0, rowCell), b = min(c1, rowEnd)
                if a > b || (a == b && (c0 != c1 || a == rowEnd)) { continue }
                let y = rowY(row0 + sub)
                let x0 = tx + CGFloat(a - rowCell) * cellWidth
                let w = max(CGFloat(b - a) * cellWidth, focused && caretOn ? CGFloat(settings.caretWidth) : 0)
                if c0 == c1 {
                    if focused && caretOn {
                        ctx.setFillColor(theme.color(theme.caret).cgColor)
                        ctx.fill(NSRect(x: x0 - w / 2, y: y, width: w, height: lineHeight))
                        ctx.setFillColor(theme.color(focused ? theme.selection : theme.inactiveSelection).cgColor)
                    }
                } else {
                    ctx.fill(NSRect(x: x0, y: y, width: w, height: lineHeight))
                }
            }
        }
    }

    private func drawMarkedUnderline(_ ctx: CGContext, _ m: MarkedState, ov: (line: Int, at: Int, bytes: [UInt8]),
                                     e: EditorLayout.LineEntry, sub: Int, rowCell: Int, y: CGFloat, tx: CGFloat) {
        let rr = e.layout.rowRange(sub)
        let segments: [(Range<Int>, Bool)] = markedSegments(m).map { ($0.0.lowerBound + ov.at..<$0.0.upperBound + ov.at, $0.1) }
        ctx.setFillColor(theme.color(theme.foreground).cgColor)
        for (r, thick) in segments {
            let a = max(r.lowerBound, rr.lowerBound), b = min(r.upperBound, rr.upperBound)
            if a >= b { continue }
            let x0 = CGFloat(layout.cellAndRow(e, byte: a).cell - rowCell) * cellWidth + 1
            let x1 = CGFloat(cellIn(e, byte: b, row: sub) - rowCell) * cellWidth - 1
            let h: CGFloat = thick ? 2 : 1
            ctx.fill(NSRect(x: tx + x0, y: y + lineHeight - h - 1, width: max(1, x1 - x0), height: h))
        }
    }

    /// Byte ranges (relative to the marked text) with "is selected clause" flags.
    func markedSegments(_ m: MarkedState) -> [(Range<Int>, Bool)] {
        let ns = m.text as NSString
        func bytes(_ u: Int) -> Int { (ns.substring(to: min(u, ns.length)) as String).utf8.count }
        var clauses = m.clauses
        if clauses.isEmpty { clauses = [NSRange(location: 0, length: ns.length)] }
        return clauses.map { c in
            let sel = m.selected.length > 0 && NSIntersectionRange(c, m.selected).length > 0
            return (bytes(c.location)..<bytes(c.location + c.length), sel)
        }
    }

    func caretInMarked(_ m: MarkedState) -> Int {
        let line = model.table.line(at: m.start)
        let ns = m.text as NSString
        let prefix = (ns.substring(to: min(m.selected.location + m.selected.length, ns.length)) as String).utf8.count
        return m.start - lineStart(line) + prefix
    }

    func displayCaretPoint(line: Int, display rel: Int) -> NSPoint {
        let v = visualPos(display: rel, line: line)
        return NSPoint(x: textOriginX + CGFloat(v.cellInRow) * cellWidth - hScroll, y: rowY(v.row))
    }

    // MARK: Gutter

    private func drawGutter(_ ctx: CGContext, rows: Range<Int>, dirtyRect: NSRect, caretLines: Set<Int>) {
        let gw = gutterWidth
        guard dirtyRect.minX < gw else { return }
        ctx.setFillColor(theme.color(theme.gutterBackground).cgColor)
        ctx.fill(NSRect(x: 0, y: dirtyRect.minY, width: gw, height: dirtyRect.height))
        ctx.setFillColor(theme.color(theme.gutterBorder).cgColor)
        ctx.fill(NSRect(x: gw - 1, y: dirtyRect.minY, width: 1, height: dirtyRect.height))
        var activeLines = caretLines
        if activeLines.isEmpty, let s = model.selections.last { activeLines.insert(model.table.line(at: s.head)) }
        let bookmarks = (delegate as? EditorWindowController)?.doc?.annotations.bookmarks ?? []
        // The numbers of all rows are drawn at once, those of the caret lines in their own color.
        var glyphs: (normal: [CGGlyph], current: [CGGlyph]) = ([], [])
        var positions: (normal: [CGPoint], current: [CGPoint]) = ([], [])
        let digits = metrics.digits
        let right = gw - metrics.digitWidth * 1.1
        for row in rows {
            let (line, sub) = layout.position(ofRow: row)
            guard sub == 0 else { continue }
            let y = rowY(row)
            if y + lineHeight < dirtyRect.minY || y > dirtyRect.maxY { continue }
            if bookmarks.contains(line) {
                ctx.setFillColor(NSColor.controlAccentColor.cgColor)
                ctx.fillEllipse(in: NSRect(x: 3, y: y + lineHeight / 2 - 3.5, width: 7, height: 7))
            }
            let active = activeLines.contains(line)
            var x = right
            var n = line + 1
            while n > 0 {
                let d = digits[n % 10]
                x -= d.advance
                let p = CGPoint(x: x, y: -(y + metrics.baseline))
                if active { glyphs.current.append(d.glyph); positions.current.append(p) } else { glyphs.normal.append(d.glyph); positions.normal.append(p) }
                n /= 10
            }
        }
        // Positions are in text space; the flipped text matrix negates y.
        ctx.textMatrix = CGAffineTransform(scaleX: 1, y: -1)
        ctx.textPosition = .zero
        ctx.setFillColor(theme.color(theme.gutterForeground).cgColor)
        CTFontDrawGlyphs(metrics.digitFont, glyphs.normal, positions.normal, glyphs.normal.count, ctx)
        ctx.setFillColor(theme.color(theme.gutterCurrent).cgColor)
        CTFontDrawGlyphs(metrics.digitFont, glyphs.current, positions.current, glyphs.current.count, ctx)
    }

    // MARK: Invisibles

    private func drawInvisibles(_ ctx: CGContext, _ r: RowRender, x: CGFloat, baseY: CGFloat, y: CGFloat) {
        let color = theme.color(theme.invisible).cgColor
        let cw = halfWidth
        ctx.setStrokeColor(color)
        ctx.setFillColor(color)
        if settings.invisibles.tabs {
            ctx.setLineWidth(1)
            for tx in r.tabs {
                let mx = x + tx + cw * 0.25, my = y + lineHeight / 2
                ctx.move(to: CGPoint(x: mx, y: my - cw * 0.3))
                ctx.addLine(to: CGPoint(x: mx + cw * 0.35, y: my))
                ctx.addLine(to: CGPoint(x: mx, y: my + cw * 0.3))
            }
            ctx.strokePath()
        }
        if settings.invisibles.spaces {
            for sx in r.spaces {
                let d: CGFloat = max(1.5, cw * 0.18)
                ctx.fillEllipse(in: NSRect(x: x + sx + cw / 2 - d / 2, y: y + lineHeight / 2 - d / 2, width: d, height: d))
            }
        }
        if settings.invisibles.fullwidthSpaces {
            ctx.setLineWidth(1)
            for sx in r.wideSpaces {
                let s = cw * 1.3
                ctx.stroke(NSRect(x: x + sx + cw - s / 2 + 0.5, y: y + (lineHeight - s) / 2 + 0.5, width: s - 1, height: s - 1))
            }
        }
    }

    private func drawSymbol(_ ctx: CGContext, _ s: String, x: CGFloat, baseY: CGFloat) {
        let line: CTLine
        if let known = symbolCache[s] { line = known } else {
            let font = NSFont.systemFont(ofSize: metrics.font.pointSize * 0.8)
            line = CTLineCreateWithAttributedString(NSAttributedString(string: s, attributes: [.font: font, .foregroundColor: theme.color(theme.invisible)]))
            symbolCache[s] = line
        }
        ctx.textPosition = CGPoint(x: x, y: baseY)
        CTLineDraw(line, ctx)
    }

    // MARK: Row rendering

    func rowRender(line: Int, sub: Int, entry e: EditorLayout.LineEntry, clip: Int, rowCells: Int) -> RowRender {
        let isOverlay = layout.overlay?.line == line
        let key = RowKey(line: line, sub: sub, clip: clip)
        let state = highlighter?.state(atLine: line)
        if highlighter != nil && state == nil { highlightPending = true }
        // A row whose line state is being computed again keeps its colors until the state is known.
        if !isOverlay, let r = rowCache[key], state == nil || r.state == state { return r }
        let r = buildRow(line: line, sub: sub, e: e, clip: clip, rowCells: rowCells)
        if !isOverlay {
            if rowCache.count > 3000 { rowCache.removeAll() }
            rowCache[key] = r
        }
        return r
    }

    /// Keeps the rows of lines outside the change, under their new line numbers.
    func adjustRowCache(_ change: TextChange) {
        if change.lineDelta == 0 {
            rowCache = rowCache.filter { $0.key.line < change.firstLine || $0.key.line > change.newLastLine }
            return
        }
        var kept: [RowKey: RowRender] = [:]
        kept.reserveCapacity(rowCache.count)
        for (key, r) in rowCache {
            if key.line < change.firstLine { kept[key] = r } else if key.line > change.oldLastLine {
                kept[RowKey(line: key.line + change.lineDelta, sub: key.sub, clip: key.clip)] = r
            }
        }
        rowCache = kept
    }

    private func buildRow(line: Int, sub: Int, e: EditorLayout.LineEntry, clip: Int, rowCells: Int) -> RowRender {
        let render = RowRender()
        let rr = e.layout.rowRange(sub)
        let rowCell = e.layout.rows[sub].cell
        let cw = cellWidth
        let params = layout.params
        let widths = layout.widths.table!

        var tokens: [Token] = []
        render.state = highlighter?.state(atLine: line)  // also for a line too long to be colored
        if let h = highlighter, e.bytes.count <= 64 * 1024 {
            tokens = e.bytes.withUnsafeBufferPointer { h.tokens($0, line: line) }
        }

        var units: [UniChar] = []
        // Absolute positions on very long lines and tab advances in font units
        // can exceed Int32 and Int8 respectively.
        var unitCell: [Int] = []
        var unitWidth: [Int] = []
        var unitColor: [UInt8] = []
        units.reserveCapacity(min(4096, rr.count))

        e.bytes.withUnsafeBufferPointer { p in
            let walker = CellWalker(bytes: p, params: params, widths: widths)
            var i = rr.lowerBound
            var cell = rowCell
            var end = rr.upperBound
            if clip > 0 || rowCells > longRowCells {
                let startCell = rowCell + clip
                let s = walker.byte(atOrAfterCell: startCell, from: e.layout.mark(beforeCell: startCell, row: sub), limit: rr.upperBound)
                (i, cell) = (s.byte, s.cell)
                let endCell = startCell + clipBlock * 2 + Int(bounds.width / cw) + 2 * cellsPerHalf
                end = walker.byte(atOrAfterCell: endCell, from: LineLayout.Mark(byte: i, cell: cell), limit: rr.upperBound).byte
            }
            var tk = tokens.partitionPoint { $0.range.upperBound <= i }
            var tokenColor = tokens.indices.contains(tk) ? tokens[tk].type.index : 0
            walker.forEachStep(from: LineLayout.Mark(byte: i, cell: cell), to: end) { scalar, len, width, cell in
                let st = (scalar: scalar, len: len, width: width)
                while tk < tokens.count && tokens[tk].range.upperBound <= i {
                    tk += 1
                    if tk < tokens.count { tokenColor = tokens[tk].type.index }
                }
                let color = tk < tokens.count && tokens[tk].range.lowerBound <= i ? tokenColor : 0
                let x = CGFloat(cell - rowCell) * cw
                let v = st.scalar
                func push(_ u: UniChar) {
                    units.append(u); unitCell.append(cell); unitWidth.append(st.width); unitColor.append(color)
                }
                if v == 9 {
                    render.tabs.append(x); push(32)
                } else if v < 0x20 || v == 0x7F {
                    push(UniChar(v == 0x7F ? 0x2421 : 0x2400 + v))
                } else if v == 0x20 {
                    render.spaces.append(x); push(32)
                } else if v == 0x3000 {
                    render.wideSpaces.append(x); push(0x3000)
                } else if v < 0x10000 {
                    push(UniChar(v))
                } else {
                    let s = v - 0x10000
                    push(UniChar(0xD800 + (s >> 10)))
                    push(UniChar(0xDC00 + (s & 0x3FF)))
                }
                i += st.len
            }
        }
        guard !units.isEmpty else { return render }

        let string = String(utf16CodeUnits: units, count: units.count)
        let attr = NSMutableAttributedString(string: string, attributes: [
            .font: metrics.font,
            .ligature: settings.useLigatures ? 1 : 0,
        ])
        var runStart = 0
        for k in 1...units.count {
            if k == units.count || unitColor[k] != unitColor[runStart] {
                attr.addAttribute(colorKey, value: Int(unitColor[runStart]), range: NSRange(location: runStart, length: k - runStart))
                runStart = k
            }
        }
        let ctLine = CTLineCreateWithAttributedString(attr)
        let fg = theme.color(theme.foreground).cgColor
        let palette = tokenPalette
        let runs = CTLineGetGlyphRuns(ctLine) as! [CTRun]
        var lastBaseX: CGFloat = 0, lastBasePos: CGFloat = 0, lastIndex = -1
        for run in runs {
            let n = CTRunGetGlyphCount(run)
            guard n > 0 else { continue }
            let attrs = CTRunGetAttributes(run) as NSDictionary
            let font = attrs[kCTFontAttributeName as String].map { $0 as! CTFont } ?? metrics.ctFont
            let colorIndex = (attrs[colorKey.rawValue] as? Int) ?? 0
            var glyphs = [CGGlyph](repeating: 0, count: n)
            var pos = [CGPoint](repeating: .zero, count: n)
            var adv = [CGSize](repeating: .zero, count: n)
            var idx = [CFIndex](repeating: 0, count: n)
            CTRunGetGlyphs(run, CFRange(location: 0, length: n), &glyphs)
            CTRunGetPositions(run, CFRange(location: 0, length: n), &pos)
            CTRunGetAdvances(run, CFRange(location: 0, length: n), &adv)
            CTRunGetStringIndices(run, CFRange(location: 0, length: n), &idx)
            var out = [CGPoint](repeating: .zero, count: n)
            for g in 0..<n {
                let si = min(idx[g], units.count - 1)
                let w = unitWidth[si]
                if w == 0 || si == lastIndex {
                    out[g] = CGPoint(x: lastBaseX + (pos[g].x - lastBasePos), y: 0)
                } else {
                    let cellX = CGFloat(unitCell[si] - rowCell) * cw
                    let slack = CGFloat(w) * cw - adv[g].width
                    let x = cellX + (!metrics.proportional && abs(slack) > 0.5 ? slack / 2 : 0)
                    out[g] = CGPoint(x: x, y: 0)
                    lastBaseX = x
                    lastBasePos = pos[g].x
                }
                lastIndex = si
            }
            let color = palette.indices.contains(colorIndex) ? palette[colorIndex] : fg
            render.runs.append(RowRender.Run(font: font, color: color, glyphs: glyphs, positions: out))
        }
        return render
    }

    // MARK: Highlight scheduling

    func scheduleHighlight(upTo line: Int) {
        guard let h = highlighter, highlightPending || h.validLines <= line else { return }
        DispatchQueue.main.async { [weak self] in
            guard let self, let h = self.highlighter else { return }
            let target = self.layout.position(ofRow: max(0, self.visibleRows().upperBound - 1)).line
            if h.advance(self.model.table, to: target, budget: 0.008) {
                if self.highlightPending {
                    // Rows colored from another state are built again when drawn.
                    self.highlightPending = false
                    self.needsDisplay = true
                }
            } else {
                self.highlightPending = true
                self.scheduleHighlight(upTo: target)
            }
        }
    }
}
