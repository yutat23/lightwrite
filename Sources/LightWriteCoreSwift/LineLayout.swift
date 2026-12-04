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

/// True if the scalar at `i` directly follows a ZERO WIDTH JOINER (part of an emoji sequence).
@inline(__always)
func followsZWJ(_ p: UnsafePointer<UInt8>, _ i: Int) -> Bool {
    i >= 3 && p[i - 1] == 0x8D && p[i - 2] == 0x80 && p[i - 3] == 0xE2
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

/// Function giving the cell width of a scalar (0, 1 or 2). Tabs are handled by the layout.
public typealias CellWidthFunction = (UInt32) -> Int

public struct LayoutParams: Equatable {
    /// Tab width in characters.
    public var tabWidth: Int
    /// Wrap width in cells, or nil for no wrapping.
    public var wrapColumns: Int?
    /// Cells occupied by one half-width (ASCII) character. Cells are the layout's width unit.
    public var asciiWidth: Int

    public init(tabWidth: Int = 4, wrapColumns: Int? = nil, asciiWidth: Int = 1) {
        self.tabWidth = max(1, tabWidth)
        self.asciiWidth = max(1, asciiWidth)
        self.wrapColumns = wrapColumns.map { max(8, $0) }
    }
}

/// Visual structure of one logical line: wrapped rows and cell checkpoints.
public struct LineLayout {
    public struct Mark: Equatable {
        public var byte: Int  // relative to line start
        public var cell: Int  // absolute cell from line start

        public init(byte: Int, cell: Int) {
            self.byte = byte
            self.cell = cell
        }
    }

    /// Start of each visual row (at least one).
    public private(set) var rows: [Mark]
    /// Sparse (byte, cell) checkpoints for long lines, sorted, starting with (0,0).
    public private(set) var checkpoints: [Mark]
    public private(set) var byteLength: Int
    public private(set) var totalCells: Int

    static let checkpointInterval = 1024

    public init(bytes: UnsafeBufferPointer<UInt8>, params: LayoutParams, width: CellWidthFunction) {
        let n = bytes.count
        byteLength = n
        rows = [Mark(byte: 0, cell: 0)]
        checkpoints = [Mark(byte: 0, cell: 0)]
        guard let p = bytes.baseAddress, n > 0 else { totalCells = 0; return }
        let unit = params.asciiWidth
        let tab = params.tabWidth * unit
        let wrap = params.wrapColumns ?? Int.max
        var i = 0
        var cell = 0
        var rowCell = 0
        var nextCheckpoint = LineLayout.checkpointInterval
        // Last place where a row may break before (word wrap), within the current row.
        var breakByte = -1, breakCell = 0
        var prevWasSpaceOrWide = false
        let noWrap = params.wrapColumns == nil
        let tabs = TextScan.ones &* 9
        while i < n {
            // Fast path without wrapping: 8 printable ASCII bytes (no tabs) are 8 cells.
            if noWrap && i + 8 <= n && i + 8 < nextCheckpoint {
                let word = TextScan.load64(p + i)
                if word & TextScan.highs == 0 && TextScan.zeroBytes(word ^ tabs) == 0 {
                    cell += 8 * unit
                    i += 8
                    continue
                }
            }
            let b = p[i]
            var v: UInt32, len: Int, w: Int
            if b < 0x80 {
                v = UInt32(b); len = 1
                w = b == 9 ? tab - (cell % tab) : unit
            } else {
                (v, len) = decodeUTF8(p, i, n)
                w = followsZWJ(p, i) ? 0 : width(v)
            }
            let isWordChar = (v >= 0x30 && v <= 0x39) || (v >= 0x41 && v <= 0x5A) || (v >= 0x61 && v <= 0x7A) || v == 0x5F || (v >= 0xC0 && v < 0x300)
            if prevWasSpaceOrWide || !isWordChar {
                if i > rows[rows.count - 1].byte { breakByte = i; breakCell = cell }
            }
            if w > 0 && cell - rowCell + w > wrap && i > rows[rows.count - 1].byte {
                if LineLayout.isHangingPunctuation(v) && cell - rowCell + w <= wrap + 2 * unit {
                    // Kinsoku: let closing punctuation hang past the edge.
                } else if isWordChar && !prevWasSpaceOrWide && breakByte > rows[rows.count - 1].byte {
                    rows.append(Mark(byte: breakByte, cell: breakCell))
                    rowCell = breakCell
                } else {
                    rows.append(Mark(byte: i, cell: cell))
                    rowCell = cell
                }
                breakByte = -1
            }
            prevWasSpaceOrWide = !isWordChar
            cell += w
            i += len
            if i >= nextCheckpoint && i < n {
                checkpoints.append(Mark(byte: i, cell: cell))
                nextCheckpoint = i + LineLayout.checkpointInterval
            }
        }
        totalCells = cell
    }

    static func isHangingPunctuation(_ v: UInt32) -> Bool {
        switch v {
        case 0x3001, 0x3002, 0xFF0C, 0xFF0E, 0x2C, 0x2E: return true  // 、。，．,.
        default: return false
        }
    }

    public var rowCount: Int { rows.count }

    /// Byte range (relative) of row `r`.
    public func rowRange(_ r: Int) -> Range<Int> {
        rows[r].byte..<(r + 1 < rows.count ? rows[r + 1].byte : byteLength)
    }

    /// Row containing relative byte offset `b` (a row-boundary offset belongs to the next row).
    public func row(forByte b: Int) -> Int {
        var lo = 0, hi = rows.count - 1
        while lo < hi {
            let mid = (lo + hi + 1) / 2
            if rows[mid].byte <= b { lo = mid } else { hi = mid - 1 }
        }
        return lo
    }

    /// Nearest known mark at or before byte `b`.
    public func mark(beforeByte b: Int) -> Mark {
        let r = rows[row(forByte: b)]
        var lo = 0, hi = checkpoints.count - 1
        while lo < hi {
            let mid = (lo + hi + 1) / 2
            if checkpoints[mid].byte <= b { lo = mid } else { hi = mid - 1 }
        }
        let c = checkpoints[lo]
        return c.byte > r.byte ? c : r
    }

    /// Nearest known mark at or before cell `c` anywhere in the line.
    public func mark(beforeCell c: Int) -> Mark {
        var lo = 0, hi = rows.count - 1
        while lo < hi {
            let mid = (lo + hi + 1) / 2
            if rows[mid].cell <= c { lo = mid } else { hi = mid - 1 }
        }
        return mark(beforeCell: c, row: lo)
    }

    /// Nearest known mark at or before cell `c` within row `row`.
    public func mark(beforeCell c: Int, row: Int) -> Mark {
        let r = rows[row]
        var lo = 0, hi = checkpoints.count - 1
        while lo < hi {
            let mid = (lo + hi + 1) / 2
            if checkpoints[mid].cell <= c { lo = mid } else { hi = mid - 1 }
        }
        let k = checkpoints[lo]
        let end = rowRange(row).upperBound
        return (k.byte > r.byte && k.byte < end) ? k : r
    }
}

/// Scalar walking over a line's bytes with cell accounting.
public struct CellWalker {
    let p: UnsafePointer<UInt8>
    let n: Int
    let tab: Int
    let unit: Int
    let width: CellWidthFunction

    public init(bytes: UnsafeBufferPointer<UInt8>, tabWidth: Int, asciiWidth: Int = 1, width: @escaping CellWidthFunction) {
        p = bytes.baseAddress ?? UnsafePointer(bitPattern: 1)!
        n = bytes.count
        unit = max(1, asciiWidth)
        tab = max(1, tabWidth) * unit
        self.width = width
    }

    public init(bytes: UnsafeBufferPointer<UInt8>, params: LayoutParams, width: @escaping CellWidthFunction) {
        self.init(bytes: bytes, tabWidth: params.tabWidth, asciiWidth: params.asciiWidth, width: width)
    }

    /// Width of the scalar at byte `i` when it starts at `cell`.
    @inline(__always)
    public func step(_ i: Int, cell: Int) -> (scalar: UInt32, len: Int, width: Int) {
        let b = p[i]
        if b < 0x80 { return (UInt32(b), 1, b == 9 ? tab - (cell % tab) : unit) }
        let (v, len) = decodeUTF8(p, i, n)
        return (v, len, followsZWJ(p, i) ? 0 : width(v))
    }

    /// Cell at byte `target`, scanning from `mark`.
    public func cell(atByte target: Int, from mark: LineLayout.Mark) -> Int {
        var i = mark.byte, cell = mark.cell
        while i < target && i < n {
            let s = step(i, cell: cell)
            cell += s.width
            i += s.len
        }
        return cell
    }

    /// Byte boundary closest to `targetCell`, scanning from `mark` up to `limit`.
    /// Zero-width scalars stay attached to their base character.
    public func byte(nearestCell targetCell: Double, from mark: LineLayout.Mark, limit: Int) -> Int {
        var i = mark.byte, cell = mark.cell
        while i < limit {
            let s = step(i, cell: cell)
            var len = s.len
            // Absorb following zero-width scalars into this cluster.
            while i + len < limit {
                let t = step(i + len, cell: cell + s.width)
                if t.width != 0 || t.scalar == 9 { break }
                len += t.len
            }
            if s.width > 0 && targetCell < Double(cell) + Double(s.width) / 2 { return i }
            if s.width == 0 && targetCell <= Double(cell) { return i }
            cell += s.width
            i += len
        }
        return min(i, limit)
    }

    /// First byte boundary whose cell is >= `targetCell` (for clipping drawing ranges).
    public func byte(atOrAfterCell targetCell: Int, from mark: LineLayout.Mark, limit: Int) -> (byte: Int, cell: Int) {
        var i = mark.byte, cell = mark.cell
        while i < limit {
            let s = step(i, cell: cell)
            if cell + s.width > targetCell { return (i, cell) }
            cell += s.width
            i += s.len
        }
        return (min(i, limit), cell)
    }
}
