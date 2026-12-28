import CLightWriteFFI
import Foundation

/// Decodes one UTF-8 scalar at `i`. Invalid bytes decode as U+FFFD with length 1.
@inline(__always)
public func decodeUTF8(_ p: UnsafePointer<UInt8>, _ i: Int, _ n: Int) -> (UInt32, Int) {
    let b0 = UInt32(p[i])
    if b0 < 0x80 { return (b0, 1) }
    if b0 < 0xE0 {
        if i + 1 < n, b0 >= 0xC2 { return ((b0 & 0x1F) << 6 | UInt32(p[i + 1] & 0x3F), 2) }
    } else if b0 < 0xF0 {
        if i + 2 < n { return ((b0 & 0x0F) << 12 | UInt32(p[i + 1] & 0x3F) << 6 | UInt32(p[i + 2] & 0x3F), 3) }
    } else if i + 3 < n {
        return ((b0 & 0x07) << 18 | UInt32(p[i + 1] & 0x3F) << 12 | UInt32(p[i + 2] & 0x3F) << 6 | UInt32(p[i + 3] & 0x3F), 4)
    }
    return (0xFFFD, 1)
}

/// Display width rules in grid cells (half-width = 1, full-width = 2).
public enum CharWidth {
    /// Unicode-based default (East Asian Width approximation).
    public static func cells(_ v: UInt32) -> Int {
        if v < 0x300 { return 1 }
        if isZeroWidth(v) { return 0 }
        if isWide(v) { return 2 }
        return 1
    }

    public static func isZeroWidth(_ v: UInt32) -> Bool {
        if v < 0x300 { return false }
        switch v {
        case 0x200B...0x200F, 0x202A...0x202E, 0x2060...0x2064, 0xFE00...0xFE0F, 0xE0100...0xE01EF, 0x1160...0x11FF, 0x1F3FB...0x1F3FF:
            return true
        default:
            guard let s = Unicode.Scalar(v) else { return false }
            let c = s.properties.generalCategory
            return c == .nonspacingMark || c == .enclosingMark
        }
    }

    public static func isWide(_ v: UInt32) -> Bool {
        switch v {
        case 0x1100...0x115F, 0x2E80...0x303E, 0x3041...0x33FF, 0x3400...0x4DBF, 0x4E00...0x9FFF,
             0xA000...0xA4CF, 0xAC00...0xD7A3, 0xF900...0xFAFF, 0xFE30...0xFE4F, 0xFF00...0xFF60,
             0xFFE0...0xFFE6, 0x1F300...0x1F64F, 0x1F680...0x1F6FF, 0x1F900...0x1FAFF,
             0x20000...0x2FFFD, 0x30000...0x3FFFD:
            return true
        default:
            return false
        }
    }
}

/// Width of a scalar in layout units. Tabs are handled by the layout.
public typealias CellWidthFunction = (UInt32) -> Int

public struct LayoutParams: Equatable {
    /// Tab width in characters.
    public var tabWidth: Int
    /// Wrap width in cells, or nil for no wrapping.
    public var wrapColumns: Int?
    /// Width of a space, in layout units.
    public var asciiWidth: Int
    public var proportional: Bool

    public init(tabWidth: Int = 4, wrapColumns: Int? = nil, asciiWidth: Int = 1, proportional: Bool = false) {
        self.tabWidth = max(1, tabWidth)
        self.asciiWidth = max(1, asciiWidth)
        self.proportional = proportional
        self.wrapColumns = wrapColumns.map { max(8, $0) }
    }

    var c: LWLayoutParams {
        LWLayoutParams(tab_width: tabWidth, wrap_columns: wrapColumns ?? 0, ascii_width: asciiWidth, proportional: proportional)
    }
}

/// Per-scalar widths in cells, kept by the Rust core. Scalars it does not know are measured once
/// with `measure` and remembered. Use from one thread at a time.
public final class WidthTable {
    let raw: OpaquePointer
    let measure: MeasureBox?

    final class MeasureBox {
        let body: (UInt32) -> Int
        init(_ body: @escaping (UInt32) -> Int) { self.body = body }
    }

    /// `measure` gets scalars the core rules do not settle (it must not use this table).
    /// Without it, unknown scalars get an estimate (1 or 2 half-widths).
    public init(fullWidthGrid: Bool, measure: ((UInt32) -> Int)? = nil) {
        guard let raw = lw_widths_new(fullWidthGrid) else { fatalError("Rust core: cannot create a width table") }
        self.raw = raw
        self.measure = measure.map(MeasureBox.init)
    }

    /// Measure printable characters in font units, keeping the given tab reference width.
    public init(spaceWidth: Int, measure: @escaping (UInt32) -> Int) {
        guard let raw = lw_widths_new_proportional(max(1, spaceWidth)) else { fatalError("Rust core: cannot create a width table") }
        self.raw = raw
        self.measure = MeasureBox(measure)
    }

    deinit { lw_widths_free(raw) }

    /// Changes when a width that layouts may have used changes.
    public var revision: UInt64 { lw_widths_revision(raw) }

    public func clearMeasured() { lw_widths_clear_measured(raw) }

    /// Width of `v` in cells (measuring it if needed).
    public func cells(_ v: UInt32) -> Int {
        WidthProvider.table(self).withSource { lw_widths_cells($0, v) }
    }
}

/// A width table or a function providing advances for measured scalars.
public enum WidthProvider {
    case table(WidthTable)
    case function(CellWidthFunction)

    private static let trampoline: LWMeasureCallback = { ctx, v in
        let box = Unmanaged<WidthTable.MeasureBox>.fromOpaque(ctx!).takeUnretainedValue()
        return max(0, box.body(v))
    }

    func withSource<R>(_ body: (UnsafePointer<LWWidthSource>) -> R) -> R {
        switch self {
        case .table(let t):
            return withExtendedLifetime(t) {
                var src = LWWidthSource(widths: t.raw, ctx: t.measure.map { Unmanaged.passUnretained($0).toOpaque() },
                                        measure: t.measure == nil ? nil : WidthProvider.trampoline)
                return body(&src)
            }
        case .function(let f):
            let box = WidthTable.MeasureBox(f)
            return withExtendedLifetime(box) {
                var src = LWWidthSource(widths: nil, ctx: Unmanaged.passUnretained(box).toOpaque(), measure: WidthProvider.trampoline)
                return body(&src)
            }
        }
    }
}

/// Visual structure of one logical line: wrapped rows and cell checkpoints (held by the Rust core).
public struct LineLayout {
    public struct Mark: Equatable {
        public var byte: Int  // relative to line start
        public var cell: Int  // absolute cell from line start

        public init(byte: Int, cell: Int) {
            self.byte = byte
            self.cell = cell
        }

        init(_ m: LWMark) { self.init(byte: m.byte, cell: m.cell) }
        var c: LWMark { LWMark(byte: byte, cell: cell) }
    }

    final class Box {
        let raw: OpaquePointer
        init(_ raw: OpaquePointer) { self.raw = raw }
        deinit { lw_line_layout_free(raw) }
    }

    let box: Box
    /// Start of each visual row (at least one).
    public let rows: [Mark]
    public let byteLength: Int
    public let totalCells: Int

    public init(bytes: UnsafeBufferPointer<UInt8>, params: LayoutParams, widths: WidthTable) {
        self.init(bytes: bytes, params: params, provider: .table(widths))
    }

    public init(bytes: UnsafeBufferPointer<UInt8>, params: LayoutParams, width: @escaping CellWidthFunction) {
        self.init(bytes: bytes, params: params, provider: .function(width))
    }

    init(bytes: UnsafeBufferPointer<UInt8>, params: LayoutParams, provider: WidthProvider) {
        var p = params.c
        let raw = provider.withSource { lw_line_layout_new(bytes.baseAddress, bytes.count, &p, $0) }
        guard let raw else { fatalError("Rust core: " + CoreError.last(LW_STATUS_INVALID_ARGUMENT).message) }
        box = Box(raw)
        let info = lw_line_layout_info(raw)
        byteLength = info.byte_length
        totalCells = info.total_cells
        rows = [LWMark](unsafeUninitializedCapacity: info.row_count) { buf, n in
            n = lw_line_layout_rows(raw, buf.baseAddress, buf.count)
        }.map(Mark.init)
    }

    /// Wrapped row count of a line, without keeping its layout.
    public static func countRows(bytes: UnsafeBufferPointer<UInt8>, params: LayoutParams, widths: WidthTable) -> Int {
        var p = params.c
        return WidthProvider.table(widths).withSource { lw_layout_count_rows(bytes.baseAddress, bytes.count, &p, $0) }
    }

    /// Sparse (byte, cell) checkpoints for long lines, sorted, starting with (0, 0).
    public var checkpoints: [Mark] {
        let n = lw_line_layout_checkpoints(box.raw, nil, 0)
        return [LWMark](unsafeUninitializedCapacity: n) { buf, count in
            count = lw_line_layout_checkpoints(box.raw, buf.baseAddress, buf.count)
        }.map(Mark.init)
    }

    public var rowCount: Int { rows.count }

    /// Byte range of row `r` (relative to line start).
    public func rowRange(_ r: Int) -> Range<Int> {
        rows[r].byte..<(r + 1 < rows.count ? rows[r + 1].byte : byteLength)
    }

    public func row(forByte b: Int) -> Int { lw_line_layout_row_for_byte(box.raw, cSize(b)) }

    /// Nearest checkpoint or row start at or before byte `b`.
    public func mark(beforeByte b: Int) -> Mark { Mark(lw_line_layout_mark_before_byte(box.raw, cSize(b))) }

    /// Nearest checkpoint or row start at or before cell `c`.
    public func mark(beforeCell c: Int) -> Mark {
        Mark(lw_line_layout_mark_before_cell(box.raw, cSize(c), Int(bitPattern: UInt.max)))
    }

    /// Like `mark(beforeCell:)` but never before the start of `row`.
    public func mark(beforeCell c: Int, row: Int) -> Mark {
        Mark(lw_line_layout_mark_before_cell(box.raw, cSize(c), cSize(row)))
    }

    /// Absolute cell and sub-row of relative byte `rel` (`bytes` is the line this layout was made from).
    public func cellAndRow(_ bytes: UnsafeBufferPointer<UInt8>, params: LayoutParams, widths: WidthTable, byte rel: Int) -> (cell: Int, row: Int) {
        var p = params.c
        var cell = 0, row = 0
        _ = WidthProvider.table(widths).withSource {
            lw_line_layout_cell_and_row(box.raw, bytes.baseAddress, bytes.count, &p, $0, cSize(rel), &cell, &row)
        }
        return (cell, row)
    }

    /// Relative byte closest to a (fractional) absolute cell within sub-row `row`.
    public func byte(_ bytes: UnsafeBufferPointer<UInt8>, params: LayoutParams, widths: WidthTable, row: Int, cell: Double) -> Int {
        var p = params.c
        return WidthProvider.table(widths).withSource {
            lw_line_layout_byte_at_row_cell(box.raw, bytes.baseAddress, bytes.count, &p, $0, cSize(row), cell)
        }
    }

    /// Relative byte range covering cells [c0, c1), including partly covered characters.
    public func byteRange(_ bytes: UnsafeBufferPointer<UInt8>, params: LayoutParams, widths: WidthTable,
                          cells c0: Int, _ c1: Int) -> (Range<Int>, startCell: Int, endCell: Int) {
        var p = params.c
        var r = LWRange(start: 0, end: 0)
        var s = 0, e = 0
        _ = WidthProvider.table(widths).withSource {
            lw_line_layout_byte_range_for_cells(box.raw, bytes.baseAddress, bytes.count, &p, $0, cSize(c0), cSize(c1), &r, &s, &e)
        }
        return (r.start..<max(r.start, r.end), s, e)
    }
}

/// Walking a line's characters with cell accounting. `bytes` must stay valid while it is used.
public struct CellWalker {
    let bytes: UnsafeBufferPointer<UInt8>
    let params: LayoutParams
    let provider: WidthProvider

    public init(bytes: UnsafeBufferPointer<UInt8>, tabWidth: Int, asciiWidth: Int = 1, width: @escaping CellWidthFunction) {
        self.init(bytes: bytes, params: LayoutParams(tabWidth: tabWidth, asciiWidth: asciiWidth), provider: .function(width))
    }

    public init(bytes: UnsafeBufferPointer<UInt8>, params: LayoutParams, width: @escaping CellWidthFunction) {
        self.init(bytes: bytes, params: params, provider: .function(width))
    }

    public init(bytes: UnsafeBufferPointer<UInt8>, params: LayoutParams, widths: WidthTable) {
        self.init(bytes: bytes, params: params, provider: .table(widths))
    }

    init(bytes: UnsafeBufferPointer<UInt8>, params: LayoutParams, provider: WidthProvider) {
        self.bytes = bytes
        self.params = params
        self.provider = provider
    }

    private func call<R>(_ body: (UnsafePointer<UInt8>?, Int, UnsafePointer<LWLayoutParams>, UnsafePointer<LWWidthSource>) -> R) -> R {
        var p = params.c
        return provider.withSource { body(bytes.baseAddress, bytes.count, &p, $0) }
    }

    /// Scalar, UTF-8 length and width of the character at byte `i` when it starts at `cell`.
    public func step(_ i: Int, cell: Int) -> (scalar: UInt32, len: Int, width: Int) {
        let s = call { lw_walk_step($0, $1, $2, $3, cSize(i), cSize(cell)) }
        return (s.scalar, Int(s.len), s.width)
    }

    /// Cell at byte `target`, walking from `mark`.
    public func cell(atByte target: Int, from mark: LineLayout.Mark) -> Int {
        call { lw_walk_cell_at_byte($0, $1, $2, $3, cSize(target), mark.c) }
    }

    /// Byte boundary closest to `targetCell`, walking from `mark` up to `limit`.
    public func byte(nearestCell targetCell: Double, from mark: LineLayout.Mark, limit: Int) -> Int {
        call { lw_walk_byte_nearest_cell($0, $1, $2, $3, targetCell, mark.c, cSize(limit)) }
    }

    /// First byte boundary whose end cell is past `targetCell` (for clipping drawing ranges).
    public func byte(atOrAfterCell targetCell: Int, from mark: LineLayout.Mark, limit: Int) -> (byte: Int, cell: Int) {
        let m = call { lw_walk_byte_at_or_after_cell($0, $1, $2, $3, cSize(targetCell), mark.c, cSize(limit)) }
        return (m.byte, m.cell)
    }

    /// Calls `body` with every character from `mark` up to byte `end`, walked a batch at a time
    /// (so a long run of narrow characters does not need one step per byte at once).
    public func forEachStep(from mark: LineLayout.Mark, to end: Int,
                            _ body: (_ scalar: UInt32, _ len: Int, _ width: Int, _ cell: Int) -> Void) {
        let end = min(end, bytes.count)
        guard end > mark.byte else { return }
        let capacity = min(end - mark.byte, 4096)
        var steps = [LWCellStep](repeating: LWCellStep(), count: capacity)
        var (byte, cell) = (mark.byte, mark.cell)
        while byte < end {
            let from = LineLayout.Mark(byte: byte, cell: cell)
            let n = steps.withUnsafeMutableBufferPointer { buf in
                call { lw_walk_row($0, $1, $2, $3, from.c, cSize(end), buf.baseAddress, buf.count) }
            }
            if n == 0 { return }
            for s in steps[..<n] {
                body(s.scalar, Int(s.len), s.width, cell)
                cell += s.width
                byte += Int(s.len)
            }
        }
    }
}
