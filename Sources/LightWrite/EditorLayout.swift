import AppKit
import LightWriteCore

/// Fixed-pitch fonts use the compact six-cell grid. Proportional fonts use
/// the font's design units so advances stay accurate even on long lines.
struct FontMetrics {
    static let cellsPerHalf = 6

    let font: NSFont
    let ctFont: CTFont
    let proportional: Bool
    let cellsPerSpace: Int
    let digitWidth: CGFloat
    /// Reference width for tabs, padding and the ruler.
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
        // Some coding fonts have identical ASCII advances but lack the fixed-pitch flag.
        let chars: [UniChar] = font.isFixedPitch ? [0x30] : Array(0x20...0x7E)
        var glyphs = [CGGlyph](repeating: 0, count: chars.count)
        var advances = [CGSize](repeating: .zero, count: chars.count)
        CTFontGetGlyphsForCharacters(ctFont, chars, &glyphs, chars.count)
        CTFontGetAdvancesForGlyphs(ctFont, .horizontal, glyphs, &advances, chars.count)
        let zero = font.isFixedPitch ? 0 : 0x30 - 0x20
        let reference = glyphs[zero] != 0 ? max(1, advances[zero].width) : max(1, font.pointSize / 2)
        proportional = !font.isFixedPitch && glyphs.indices.contains {
            glyphs[$0] == 0 || abs(advances[$0].width - reference) > 0.001
        }
        if proportional {
            let em = max(1, Int(CTFontGetUnitsPerEm(ctFont)))
            let scale = font.pointSize / CGFloat(em)
            let space = glyphs[0] == 0 ? reference : max(1, advances[0].width)
            cellsPerSpace = min(16384, max(1, Int((space / scale).rounded())))
            cellWidth = scale
            halfWidth = CGFloat(cellsPerSpace) * scale
            digitWidth = max(reference, advances[zero..<(zero + 10)].map { $0.width }.max() ?? reference)
        } else {
            cellsPerSpace = Self.cellsPerHalf
            halfWidth = reference
            digitWidth = reference
            cellWidth = reference / CGFloat(Self.cellsPerHalf)
        }
        ascent = CTFontGetAscent(ctFont)
        descent = CTFontGetDescent(ctFont)
        let natural = ascent + descent + CTFontGetLeading(ctFont)
        lineHeight = ceil(natural * CGFloat(max(1, lineSpacing)))
        baseline = floor((lineHeight - (ascent + descent)) / 2 + ascent)

        // A font without digits (symbols) numbers its lines in the font CoreText falls back to.
        let numerals = Array("0123456789".utf16)
        var digitGlyphs = [CGGlyph](repeating: 0, count: 10)
        var digitAdvances = [CGSize](repeating: .zero, count: 10)
        digitFont = ctFont
        if !CTFontGetGlyphsForCharacters(digitFont, numerals, &digitGlyphs, 10) {
            digitFont = CTFontCreateForString(ctFont, "0123456789" as CFString, CFRange(location: 0, length: 10))
            CTFontGetGlyphsForCharacters(digitFont, numerals, &digitGlyphs, 10)
        }
        CTFontGetAdvancesForGlyphs(digitFont, .horizontal, digitGlyphs, &digitAdvances, 10)
        digits = zip(digitGlyphs, digitAdvances).map { ($0, $1.width) }
    }

    /// Glyphs and advances of 0–9 for line numbers, in `digitFont`.
    private(set) var digits: [(glyph: CGGlyph, advance: CGFloat)] = []
    private(set) var digitFont: CTFont

    func params(tabWidth: Int, wrapColumns: Int? = nil) -> LayoutParams {
        LayoutParams(tabWidth: tabWidth, wrapColumns: wrapColumns, asciiWidth: cellsPerSpace, proportional: proportional)
    }
}

/// Character widths in cells, measured against the actual font (with fallback fonts). The Rust core
/// keeps the table; CoreText measures only scalars it does not know yet, once each.
/// The optional full-width grid aligns wide characters to two digit widths.
final class CellWidthTable {
    let font: CTFont
    let halfWidth: CGFloat
    let cellWidth: CGFloat
    let fullWidthGrid: Bool
    private let half: Int
    private let proportional: Bool
    private let wideCells: Int
    /// The Rust table; use from the main thread.
    private(set) var table: WidthTable!

    init(metrics: FontMetrics, fullWidthGrid: Bool) {
        font = metrics.ctFont
        halfWidth = metrics.halfWidth
        cellWidth = metrics.cellWidth
        self.fullWidthGrid = fullWidthGrid
        half = metrics.cellsPerSpace
        proportional = metrics.proportional
        wideCells = Int((2 * metrics.digitWidth / metrics.cellWidth).rounded())
        let measure: (UInt32) -> Int = { [unowned self] in self.measure($0) }
        table = proportional ? WidthTable(spaceWidth: half, measure: measure)
                             : WidthTable(fullWidthGrid: fullWidthGrid, measure: measure)
    }

    func cells(_ v: UInt32) -> Int { table.cells(v) }

    /// The core handles spaces, control codes and zero-width characters.
    private func measure(_ v: UInt32) -> Int {
        if proportional && fullWidthGrid && CharWidth.isWide(v) { return wideCells }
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
        if proportional { return max(1, Int((adv.width / cellWidth).rounded())) }
        if fullWidthGrid { return adv.width > halfWidth * 1.4 ? half * 2 : half }
        // Natural advance, clamped to 1…2 half-width characters.
        return min(half * 2, max(half / 2, Int((adv.width / cellWidth).rounded())))
    }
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

    /// Wrap index (only when wrapping).
    private var rows: RowIndex?
    private var measureScheduled = false
    /// Runs each step of the progressive wrap measurement, which may change the rows of any line.
    var onMeasure: ((_ measure: () -> Void) -> Void)?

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
    var isMeasuringWrap: Bool { rows.map { $0.measuredUpTo < model.table.lineCount } ?? false }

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
        let layout = bytes.withUnsafeBufferPointer { LineLayout(bytes: $0, params: params, widths: widths.table) }
        if layout.totalCells > maxCells { maxCells = layout.totalCells }
        if let rows, overlay?.line != line, line < model.table.lineCount, rows.rowCount(ofLine: line) != layout.rowCount {
            rows.setRowCount(line, layout.rowCount)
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
        if delta == 0 {
            let changed = change.firstLine...change.newLastLine
            for line in changed.count < cache.count ? Array(changed) : cache.keys.filter(changed.contains) {
                if let e = cache.removeValue(forKey: line) { cacheBytes -= e.bytes.count + 64 }
            }
            applyToRows(change)
            return
        }
        var newCache: [Int: LineEntry] = [:]
        newCache.reserveCapacity(cache.count)
        cacheBytes = 0
        for (line, e) in cache {
            if line < change.firstLine { newCache[line] = e } else if line > change.oldLastLine { newCache[line + delta] = e } else { continue }
            cacheBytes += e.bytes.count + 64
        }
        cache = newCache
        applyToRows(change)
    }

    private func applyToRows(_ change: TextChange) {
        guard let rows else { return }
        rows.apply(change, table: model.table, params: params, widths: widths.table)
        if isMeasuringWrap { scheduleMeasure() }
    }

    // MARK: Rows

    var totalRows: Int { rows?.totalRows ?? model.table.lineCount }

    func rowCount(ofLine line: Int) -> Int { rows?.rowCount(ofLine: line) ?? 1 }

    func firstRow(ofLine line: Int) -> Int { rows?.firstRow(ofLine: line) ?? line }

    /// (line, sub-row) for a visual row.
    func position(ofRow row: Int) -> (line: Int, sub: Int) {
        guard let rows else { return (min(max(0, row), model.table.lineFeeds), 0) }
        return rows.position(ofRow: max(0, row))
    }

    private func rebuildWrapIndex() {
        guard isWrapping else {
            rows = nil
            return
        }
        let index = RowIndex(lineCount: model.table.lineCount)
        // Configured before use, so counts that drawing sets before the first measuring are kept.
        index.configure(params: params, widths: widths.table)
        rows = index
        if model.table.length < 4 << 20 {
            index.measure(table: model.table, params: params, widths: widths.table)
        } else {
            scheduleMeasure()
        }
    }

    /// Measures every line now, for printing.
    func measureAll() {
        rows?.measure(table: model.table, params: params, widths: widths.table)
    }

    private func scheduleMeasure() {
        guard !measureScheduled else { return }
        measureScheduled = true
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            self.measureScheduled = false
            guard let rows = self.rows else { return }
            let measure = { _ = rows.measure(table: self.model.table, params: self.params, widths: self.widths.table, budget: 0.012) }
            if let onMeasure = self.onMeasure { onMeasure(measure) } else { measure() }
            if self.isMeasuringWrap { self.scheduleMeasure() }
        }
    }

    // MARK: Geometry helpers

    /// Cell (absolute within line) and sub-row of a relative byte offset in a line entry.
    func cellAndRow(_ e: LineEntry, byte rel: Int) -> (cell: Int, row: Int) {
        e.bytes.withUnsafeBufferPointer { e.layout.cellAndRow($0, params: params, widths: widths.table, byte: rel) }
    }

    /// Relative byte offset closest to a (fractional) cell within a sub-row.
    func byte(_ e: LineEntry, row: Int, cell: Double) -> Int {
        e.bytes.withUnsafeBufferPointer { e.layout.byte($0, params: params, widths: widths.table, row: row, cell: cell) }
    }

    /// Relative byte range covering cells [c0, c1) in a line, including partially covered characters.
    func byteRange(_ e: LineEntry, cells c0: Int, _ c1: Int) -> (Range<Int>, startCell: Int, endCell: Int) {
        e.bytes.withUnsafeBufferPointer { e.layout.byteRange($0, params: params, widths: widths.table, cells: c0, c1) }
    }
}
