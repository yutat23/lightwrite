import Foundation

/// Character-class based word boundaries (Sakura-style: runs of the same script class form a word).
public enum CharClass: Equatable {
    case space, newline, word, hiragana, katakana, kanji, fullwidthWord, symbol

    public init(_ v: UInt32) {
        switch v {
        case 10: self = .newline
        case 9, 32, 0x3000: self = .space
        case 0x30...0x39, 0x41...0x5A, 0x61...0x7A, 0x5F, 0xC0...0x24F, 0x370...0x3FF, 0x400...0x4FF: self = .word
        case 0x3041...0x309F: self = .hiragana
        case 0x30A0...0x30FF, 0xFF66...0xFF9F, 0x31F0...0x31FF: self = .katakana
        case 0x3400...0x4DBF, 0x4E00...0x9FFF, 0xF900...0xFAFF, 0x3005, 0x3006, 0x20000...0x2FFFF: self = .kanji
        case 0xFF10...0xFF19, 0xFF21...0xFF3A, 0xFF41...0xFF5A: self = .fullwidthWord
        default:
            if let s = Unicode.Scalar(v), s.properties.isAlphabetic { self = .word } else { self = .symbol }
        }
    }
}

public enum TextNavigation {
    static let window = 128

    /// Offset after the grapheme cluster starting at `offset`.
    public static func nextCharacter(_ t: PieceTable, _ offset: Int) -> Int {
        guard offset < t.length else { return t.length }
        let end = min(t.length, offset + window)
        let s = t.string(in: offset..<end)
        guard let first = s.first else { return min(t.length, offset + 1) }
        return offset + String(first).utf8.count
    }

    /// Offset of the grapheme cluster ending at `offset`.
    public static func previousCharacter(_ t: PieceTable, _ offset: Int) -> Int {
        guard offset > 0 else { return 0 }
        var start = max(0, offset - window)
        let bytes = t.bytes(in: start..<offset)
        var k = 0
        while k < bytes.count && bytes[k] & 0xC0 == 0x80 { k += 1 }
        start += k
        let s = String(decoding: bytes[k...], as: UTF8.self)
        guard let last = s.last else { return max(0, offset - 1) }
        return offset - String(last).utf8.count
    }

    /// Nearest grapheme boundary at or before `offset`.
    public static func snapToCharacter(_ t: PieceTable, _ offset: Int) -> Int {
        guard offset > 0 && offset < t.length else { return max(0, min(offset, t.length)) }
        let prev = previousCharacter(t, offset)
        let next = nextCharacter(t, prev)
        return next <= offset ? offset : prev
    }

    private static func scalars(_ t: PieceTable, _ r: Range<Int>) -> [(UInt32, Int)] {
        let bytes = t.bytes(in: r)
        var out: [(UInt32, Int)] = []
        bytes.withUnsafeBufferPointer { p in
            var i = 0
            while i < p.count {
                let (v, len) = decodeUTF8(p.baseAddress!, i, p.count)
                out.append((v, r.lowerBound + i))
                i += len
            }
        }
        return out
    }

    /// Start of the next word (skips the current run, then spaces).
    public static func nextWord(_ t: PieceTable, _ offset: Int) -> Int {
        guard offset < t.length else { return t.length }
        let line = t.line(at: offset)
        let lineEnd = t.lineEnd(line)
        if offset == lineEnd { return offset + 1 }
        let sc = scalars(t, offset..<min(lineEnd, offset + 4096))
        guard let first = sc.first else { return lineEnd }
        let cls = CharClass(first.0)
        var i = 0
        while i < sc.count && CharClass(sc[i].0) == cls { i += 1 }
        while i < sc.count && CharClass(sc[i].0) == .space && cls != .space { i += 1 }
        return i < sc.count ? sc[i].1 : min(lineEnd, offset + 4096)
    }

    /// Start of the previous word.
    public static func previousWord(_ t: PieceTable, _ offset: Int) -> Int {
        guard offset > 0 else { return 0 }
        let line = t.line(at: offset)
        let lineStart = t.lineStart(line)
        if offset == lineStart { return offset - 1 }
        var start = max(lineStart, offset - 4096)
        while start > lineStart && t.byte(at: start) & 0xC0 == 0x80 { start -= 1 }
        let sc = scalars(t, start..<offset)
        var i = sc.count - 1
        while i >= 0 && CharClass(sc[i].0) == .space { i -= 1 }
        guard i >= 0 else { return start }
        let cls = CharClass(sc[i].0)
        while i > 0 && CharClass(sc[i - 1].0) == cls { i -= 1 }
        return sc[i].1
    }

    /// Word range around `offset` (for double-click).
    public static func wordRange(_ t: PieceTable, at offset: Int) -> Range<Int> {
        let line = t.line(at: offset)
        let lr = t.lineRange(line)
        guard !lr.isEmpty else { return offset..<offset }
        let a = max(lr.lowerBound, offset - 4096), b = min(lr.upperBound, offset + 4096)
        var start = a
        while start > lr.lowerBound && t.byte(at: start) & 0xC0 == 0x80 { start -= 1 }
        let sc = scalars(t, start..<b)
        guard !sc.isEmpty else { return offset..<offset }
        var idx = sc.lastIndex { $0.1 <= offset } ?? 0
        if offset == lr.upperBound && idx > 0 { idx = sc.count - 1 }
        let cls = CharClass(sc[idx].0)
        var lo = idx, hi = idx
        while lo > 0 && CharClass(sc[lo - 1].0) == cls { lo -= 1 }
        while hi + 1 < sc.count && CharClass(sc[hi + 1].0) == cls { hi += 1 }
        let end = hi + 1 < sc.count ? sc[hi + 1].1 : b
        return sc[lo].1..<end
    }
}
