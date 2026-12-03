import AppKit
import LightWriteCore

/// Font metrics for the layout grid. A cell is 1/`cellsPerHalf` of a half-width character, so
/// characters from fallback fonts (e.g. Japanese) can keep their natural advance.
struct FontMetrics {
    static let cellsPerHalf = 6

    let font: NSFont
    let ctFont: CTFont
    /// Advance of one half-width character.
    let halfWidth: CGFloat
    /// Width of one layout cell.
    let cellWidth: CGFloat
    let lineHeight: CGFloat
    let ascent: CGFloat
    let descent: CGFloat
    /// Distance from the top of a row to the baseline.
    let baseline: CGFloat

    init(font: NSFont, lineSpacing: Double) {
        self.font = font
        ctFont = font as CTFont
        var glyph = CGGlyph(0)
        var ch = UniChar(0x30)  // "0"
        CTFontGetGlyphsForCharacters(ctFont, &ch, &glyph, 1)
        var adv = CGSize.zero
        CTFontGetAdvancesForGlyphs(ctFont, .horizontal, &glyph, &adv, 1)
        halfWidth = max(1, adv.width)
        cellWidth = halfWidth / CGFloat(FontMetrics.cellsPerHalf)
        ascent = CTFontGetAscent(ctFont)
        descent = CTFontGetDescent(ctFont)
        let natural = ascent + descent + CTFontGetLeading(ctFont)
        lineHeight = ceil(natural * CGFloat(max(1, lineSpacing)))
        baseline = floor((lineHeight - (ascent + descent)) / 2 + ascent)
    }
}

/// Character widths in cells, measured against the actual font (with fallback fonts), cached per scalar.
/// With `fullWidthGrid` every character snaps to 1 or 2 half-width columns (Sakura-style alignment);
/// otherwise characters keep their natural advance, rounded to cells.
final class CellWidthTable: @unchecked Sendable {
    let font: CTFont
    let halfWidth: CGFloat
    let cellWidth: CGFloat
    let fullWidthGrid: Bool
    private let half = FontMetrics.cellsPerHalf
    private let table: UnsafeMutablePointer<UInt8>
    static let size = 0x110000

    init(metrics: FontMetrics, fullWidthGrid: Bool) {
        font = metrics.ctFont
        halfWidth = metrics.halfWidth
        cellWidth = metrics.cellWidth
        self.fullWidthGrid = fullWidthGrid
        table = UnsafeMutablePointer<UInt8>.allocate(capacity: CellWidthTable.size)
        table.initialize(repeating: 0, count: CellWidthTable.size)
    }

    deinit { table.deallocate() }

    @inline(__always)
    func cells(_ v: UInt32) -> Int {
        if v < 0x7F { return half }
        guard v < CellWidthTable.size else { return half }
        let cached = table[Int(v)]
        if cached != 0 { return Int(cached) - 1 }
        let w = measure(v)
        table[Int(v)] = UInt8(w + 1)
        return w
    }

    private func measure(_ v: UInt32) -> Int {
        if v < 0xA0 { return half }
        if CharWidth.isZeroWidth(v) { return 0 }
        if fullWidthGrid && CharWidth.isWide(v) { return half * 2 }
        guard let scalar = Unicode.Scalar(v) else { return half }
        let units = Array(String(Character(scalar)).utf16)
        var glyphs = [CGGlyph](repeating: 0, count: units.count)
        var f = font
        if !CTFontGetGlyphsForCharacters(font, units, &glyphs, units.count) {
            let s = String(Character(scalar)) as CFString
            f = CTFontCreateForString(font, s, CFRange(location: 0, length: units.count))
            CTFontGetGlyphsForCharacters(f, units, &glyphs, units.count)
        }
        var adv = CGSize.zero
        CTFontGetAdvancesForGlyphs(f, .horizontal, &glyphs, &adv, 1)
        if fullWidthGrid { return adv.width > halfWidth * 1.4 ? half * 2 : half }
        // Natural advance, clamped to 1…2 half-width characters.
        return min(half * 2, max(half / 2, Int((adv.width / cellWidth).rounded())))
    }

    var function: CellWidthFunction { { [unowned self] in self.cells($0) } }
}

/// Per-document visual layout: cached line layouts and the wrapped-row index.
final class EditorLayout {
    final class LineEntry {
        let layout: LineLayout
        let bytes: [UInt8]
        init(layout: LineLayout, bytes: [UInt8]) { self.layout = layout; self.bytes = bytes }
    }

    let model: TextModel
    private(set) var metrics: FontMetrics
    private(set) var widths: CellWidthTable
    private(set) var params: LayoutParams

    private var cache: [Int: LineEntry] = [:]
    private var cacheBytes = 0
    /// Marked (IME) text shown inside a line: (line, relative byte offset, bytes).
    private(set) var overlay: (line: Int, at: Int, bytes: [UInt8])?

    // Wrap index (only when wrapping): row count per line and a Fenwick tree over it.
    private var rowCounts: [Int32] = []
    private var fenwick: [Int] = []
    private var measuredUpTo = 0
    /// Set while `apply` measures new lines: `rowCounts` still has the old line numbering then,
    /// so `makeEntry` must not write a count into it.
    private var measuringChange = false
    private var measureScheduled = false
    /// Called when total rows change asynchronously (progressive wrap measurement).
    var onRowsChanged: (() -> Void)?

    /// Widest line seen so far (cells), for the horizontal scroll range.
    private(set) var maxCells = 0

    init(model: TextModel, metrics: FontMetrics, widths: CellWidthTable, params: LayoutParams) {
        self.model = model
        self.metrics = metrics
        self.widths = widths
        self.params = params
        rebuildWrapIndex()
    }

    var isWrapping: Bool { params.wrapColumns != nil }
    var isMeasuringWrap: Bool { isWrapping && measuredUpTo < rowCounts.count }

    func configure(metrics: FontMetrics, widths: CellWidthTable, params: LayoutParams) {
        let changed = params != self.params || widths !== self.widths
        self.metrics = metrics
        self.widths = widths
        self.params = params
        if changed {
            clearCache()
            maxCells = 0
            rebuildWrapIndex()
        }
    }

    func clearCache() {
        cache.removeAll(keepingCapacity: true)
        cacheBytes = 0
    }

    // MARK: Lines

    func entry(_ line: Int) -> LineEntry {
        if let ov = overlay, ov.line == line { return makeEntry(line) }
        if let e = cache[line] { return e }
        let e = makeEntry(line)
        if cache.count > 6000 || cacheBytes > 96 << 20 { clearCache() }
        cache[line] = e
        cacheBytes += e.bytes.count + 64
        return e
    }

    private func makeEntry(_ line: Int) -> LineEntry {
        var bytes = model.table.bytes(in: model.table.lineRange(line))
        if let ov = overlay, ov.line == line {
            bytes.insert(contentsOf: ov.bytes, at: min(ov.at, bytes.count))
        }
        let layout = bytes.withUnsafeBufferPointer { LineLayout(bytes: $0, params: params, width: widths.function) }
        if layout.totalCells > maxCells { maxCells = layout.totalCells }
        if isWrapping && !measuringChange && line < rowCounts.count && Int(rowCounts[line]) != layout.rowCount && overlay?.line != line {
            setRowCount(line, layout.rowCount)
        }
        return LineEntry(layout: layout, bytes: bytes)
    }

    func setOverlay(_ ov: (line: Int, at: Int, bytes: [UInt8])?) {
        let oldLine = overlay?.line
        overlay = ov
        if let l = oldLine { cache[l] = nil }
        if let l = ov?.line { cache[l] = nil }
    }

    /// Updates caches after a text change.
    func apply(_ change: TextChange) {
        let delta = change.lineDelta
        var newCache: [Int: LineEntry] = [:]
        newCache.reserveCapacity(cache.count)
        cacheBytes = 0
        for (line, e) in cache {
            if line < change.firstLine { newCache[line] = e } else if line > change.oldLastLine { newCache[line + delta] = e } else { continue }
            cacheBytes += e.bytes.count + 64
        }
        cache = newCache
        guard isWrapping else { return }
        let lineCount = model.table.lineCount
        let first = min(change.firstLine, rowCounts.count)
        let oldLast = min(change.oldLastLine, rowCounts.count - 1)
        let newCount = change.newLastLine - change.firstLine + 1
        var fresh = [Int32](repeating: 1, count: max(0, newCount))
        if newCount <= 20_000 {
            measuringChange = true
            defer { measuringChange = false }
            for i in 0..<newCount { fresh[i] = Int32(entry(change.firstLine + i).layout.rowCount) }
        } else {
            measuredUpTo = min(measuredUpTo, change.firstLine)
            scheduleMeasure()
        }
        if first <= oldLast {
            rowCounts.replaceSubrange(first...oldLast, with: fresh)
        } else {
            rowCounts.insert(contentsOf: fresh, at: first)
        }
        if rowCounts.count != lineCount {
            // Defensive resync.
            rowCounts = [Int32](repeating: 1, count: lineCount)
            measuredUpTo = 0
            scheduleMeasure()
        }
        if measuredUpTo > change.oldLastLine { measuredUpTo += delta }
        buildFenwick()
    }

    // MARK: Rows

    var totalRows: Int {
        isWrapping ? prefix(rowCounts.count) : model.table.lineCount
    }

    func rowCount(ofLine line: Int) -> Int {
        isWrapping ? Int(rowCounts[min(line, rowCounts.count - 1)]) : 1
    }

    func firstRow(ofLine line: Int) -> Int {
        isWrapping ? prefix(min(line, rowCounts.count)) : line
    }

    /// (line, sub-row) for a visual row.
    func position(ofRow row: Int) -> (line: Int, sub: Int) {
        guard isWrapping else { return (min(max(0, row), model.table.lineFeeds), 0) }
        let r = max(0, row)
        // Fenwick descent: largest line index whose prefix <= r.
        var pos = 0
        var remaining = r
        var step = 1
        while step * 2 <= fenwick.count - 1 { step *= 2 }
        while step > 0 {
            let next = pos + step
            if next < fenwick.count && fenwick[next] <= remaining {
                pos = next
                remaining -= fenwick[next]
            }
            step /= 2
        }
        let line = min(pos, rowCounts.count - 1)
        if pos >= rowCounts.count { return (line, Int(rowCounts[line]) - 1) }
        return (line, min(remaining, Int(rowCounts[line]) - 1))
    }

    private func prefix(_ n: Int) -> Int {
        var i = n, s = 0
        while i > 0 { s += fenwick[i]; i -= i & -i }
        return s
    }

    private func setRowCount(_ line: Int, _ count: Int) {
        let delta = count - Int(rowCounts[line])
        rowCounts[line] = Int32(count)
        var i = line + 1
        while i < fenwick.count { fenwick[i] += delta; i += i & -i }
    }

    private func buildFenwick() {
        let n = rowCounts.count
        fenwick = [Int](repeating: 0, count: n + 1)
        for i in 0..<n { fenwick[i + 1] = Int(rowCounts[i]) }
        for i in 1...max(1, n) where i <= n {
            let j = i + (i & -i)
            if j <= n { fenwick[j] += fenwick[i] }
        }
    }

    private func rebuildWrapIndex() {
        guard isWrapping else {
            rowCounts = []
            fenwick = []
            return
        }
        let n = model.table.lineCount
        rowCounts = [Int32](repeating: 1, count: n)
        measuredUpTo = 0
        if model.table.length < 4 << 20 {
            measure(budget: .infinity)
        } else {
            buildFenwick()
            scheduleMeasure()
        }
    }

    private func scheduleMeasure() {
        guard !measureScheduled else { return }
        measureScheduled = true
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            self.measureScheduled = false
            guard self.isWrapping else { return }
            self.measure(budget: 0.012)
            self.onRowsChanged?()
            if self.measuredUpTo < self.rowCounts.count { self.scheduleMeasure() }
        }
    }

    /// Measures row counts sequentially from `measuredUpTo`, within a time budget.
    private func measure(budget: TimeInterval) {
        let table = model.table
        let n = rowCounts.count
        guard measuredUpTo < n else { buildFenwick(); return }
        let deadline = Date().addingTimeInterval(budget)
        var line = measuredUpTo
        var lineBuf: [UInt8] = []
        let width = widths.function
        let params = self.params
        var done = false
        var counter = 0
        func finishLine() {
            let rows = lineBuf.withUnsafeBufferPointer { LineLayout(bytes: $0, params: params, width: width).rowCount }
            if line < n { rowCounts[line] = Int32(rows) }
            line += 1
            lineBuf.removeAll(keepingCapacity: true)
            counter += 1
            if counter & 127 == 0 && Date() > deadline { done = true }
        }
        let start = table.lineStart(line)
        table.forEachSpan(in: start..<table.length) { span in
            var s = 0
            let base = span.baseAddress!
            while s < span.count {
                if let hit = memchr(base + s, 10, span.count - s) {
                    let j = UnsafeRawPointer(hit).assumingMemoryBound(to: UInt8.self) - base
                    lineBuf.append(contentsOf: UnsafeBufferPointer(start: base + s, count: j - s))
                    finishLine()
                    s = j + 1
                    if done { return false }
                } else {
                    lineBuf.append(contentsOf: UnsafeBufferPointer(start: base + s, count: span.count - s))
                    s = span.count
                }
            }
            return true
        }
        if !done && line < n { finishLine() }  // last line (no trailing LF)
        measuredUpTo = done ? line : n
        buildFenwick()
    }

    // MARK: Geometry helpers

    /// Cell (absolute within line) and sub-row of a relative byte offset in a line entry.
    func cellAndRow(_ e: LineEntry, byte rel: Int) -> (cell: Int, row: Int) {
        let r = e.layout.row(forByte: rel)
        let cell = e.bytes.withUnsafeBufferPointer { p in
            CellWalker(bytes: p, params: params, width: widths.function)
                .cell(atByte: rel, from: e.layout.mark(beforeByte: rel))
        }
        return (cell, r)
    }

    /// Relative byte offset closest to a (fractional) cell within a sub-row.
    func byte(_ e: LineEntry, row: Int, cell: Double) -> Int {
        let rr = e.layout.rowRange(row)
        let isLastRow = row == e.layout.rowCount - 1
        let mark = e.layout.mark(beforeCell: max(0, Int(cell)), row: row)
        let b = e.bytes.withUnsafeBufferPointer { p in
            CellWalker(bytes: p, params: params, width: widths.function)
                .byte(nearestCell: cell, from: mark, limit: rr.upperBound)
        }
        // On a wrapped row, the row-end offset belongs to the next row; stay before it.
        if !isLastRow && b >= rr.upperBound && rr.upperBound > rr.lowerBound {
            return previousBoundary(e.bytes, rr.upperBound)
        }
        return b
    }

    /// Relative byte range covering cells [c0, c1) in a line, including partially covered characters.
    func byteRange(_ e: LineEntry, cells c0: Int, _ c1: Int) -> (Range<Int>, startCell: Int, endCell: Int) {
        e.bytes.withUnsafeBufferPointer { p in
            let w = CellWalker(bytes: p, params: params, width: widths.function)
            let s = w.byte(atOrAfterCell: c0, from: e.layout.mark(beforeCell: c0), limit: p.count)
            var eb = w.byte(atOrAfterCell: c1, from: e.layout.mark(beforeCell: c1), limit: p.count)
            if eb.cell < c1 && eb.byte < p.count {
                let st = w.step(eb.byte, cell: eb.cell)
                eb = (eb.byte + st.len, eb.cell + st.width)
            }
            return (s.byte..<max(s.byte, eb.byte), s.cell, eb.cell)
        }
    }

    private func previousBoundary(_ bytes: [UInt8], _ i: Int) -> Int {
        var j = i - 1
        while j > 0 && bytes[j] & 0xC0 == 0x80 { j -= 1 }
        return max(0, j)
    }
}
