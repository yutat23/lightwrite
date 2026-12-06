import CLightWriteFFI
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

/// Caret movement by characters (grapheme clusters) and words, computed by the Rust core.
public enum TextNavigation {
    /// Offset after the grapheme cluster starting at `offset`.
    public static func nextCharacter(_ t: PieceTable, _ offset: Int) -> Int {
        t.withRaw { lw_nav_next_character($0, cSize(offset)) }
    }

    /// Offset of the grapheme cluster before `offset`.
    public static func previousCharacter(_ t: PieceTable, _ offset: Int) -> Int {
        t.withRaw { lw_nav_previous_character($0, cSize(offset)) }
    }

    /// Nearest grapheme cluster boundary at or before `offset`.
    public static func snapToCharacter(_ t: PieceTable, _ offset: Int) -> Int {
        t.withRaw { lw_nav_snap_to_character($0, cSize(offset)) }
    }

    public static func nextWord(_ t: PieceTable, _ offset: Int) -> Int {
        t.withRaw { lw_nav_next_word($0, cSize(offset)) }
    }

    public static func previousWord(_ t: PieceTable, _ offset: Int) -> Int {
        t.withRaw { lw_nav_previous_word($0, cSize(offset)) }
    }

    /// The word (or run of spaces / symbols) around `offset`.
    public static func wordRange(_ t: PieceTable, at offset: Int) -> Range<Int> {
        var s = 0, e = 0
        t.withRaw { lw_nav_word_range($0, cSize(offset), &s, &e) }
        return s..<e
    }
}
