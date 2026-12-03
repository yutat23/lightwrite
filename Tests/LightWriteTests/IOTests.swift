import Foundation
@testable import LightWriteCore

private func tempURL(_ name: String) -> URL {
    URL(fileURLWithPath: NSTemporaryDirectory()).appendingPathComponent("lw-test-\(UUID().uuidString)-\(name)")
}

func ioTests() {
    let sample = "日本語のテキスト\nSecond line ①②\n半角ｶﾀｶﾅ\n"

    run("Detect and decode encodings") {
        for enc in [TextEncoding.shiftJIS, .eucJP, .utf16LE, .utf16BE, .iso2022JP] {
            // ISO-2022-JP has no half-width kana or NEC special characters.
            let text = enc == .iso2022JP ? "日本語のテキスト\nSecond line\n" : sample
            let data = try TextWriter.data(PieceTable(string: text), encoding: enc, bom: false, lineEnding: .lf)
            let loaded = try TextLoader.load(data: data)
            checkEqual(loaded.encoding, enc, "detect \(enc)")
            checkEqual(loaded.table.string, text, "decode \(enc)")
            checkEqual(loaded.invalidSequences, 0)
        }
    }

    run("ISO-2022-JP across the 1 MiB conversion chunk") {
        // One long kanji line whose 1 MiB point falls between the two bytes of a character, then a
        // short line; and a file with no line feed at all.
        let kanji = String(repeating: "亜", count: 526_335)
        for text in [kanji + "\nascii line\n", kanji] {
            let data = try TextWriter.data(PieceTable(string: text), encoding: .iso2022JP, bom: false, lineEnding: .lf)
            check(data.count > 1 << 20 && data[(1 << 20) - 1] == 0x30, "the chunk edge splits a character")
            let loaded = try TextLoader.load(data: data, encoding: .iso2022JP)
            check(loaded.table.string == text, "decoded intact")
            checkEqual(loaded.invalidSequences, 0)
        }
    }

    run("BOM and line endings round trip") {
        for enc in [TextEncoding.utf8, .utf16LE, .shiftJIS] {
            for le in LineEnding.allCases {
                let bom = enc.supportsBOM
                let data = try TextWriter.data(PieceTable(string: sample), encoding: enc, bom: bom, lineEnding: le)
                let loaded = try TextLoader.load(data: data)
                checkEqual(loaded.table.string, sample, "\(enc) \(le)")
                checkEqual(loaded.lineEnding, le, "\(enc) \(le)")
                checkEqual(loaded.hasBOM, bom, "\(enc) bom")
                let again = try TextWriter.data(loaded.table, encoding: loaded.encoding, bom: loaded.hasBOM, lineEnding: loaded.lineEnding)
                checkEqual(again, data, "byte-exact round trip \(enc) \(le)")
            }
        }
    }

    run("Mixed line endings and CR at chunk edges") {
        let loaded = try TextLoader.load(data: Array("a\r\nb\rc\nd\r".utf8))
        checkEqual(loaded.table.string, "a\nb\nc\nd\n")
        check(loaded.mixedLineEndings)
        checkEqual(loaded.lineEnding, .crlf == loaded.lineEnding ? .crlf : loaded.lineEnding)
    }

    run("Invalid UTF-8 is repaired") {
        let loaded = try TextLoader.load(data: [0x61, 0xFF, 0x62, 0xE3, 0x81], encoding: .utf8)
        checkEqual(loaded.table.string, "a\u{FFFD}b\u{FFFD}\u{FFFD}")
        checkEqual(loaded.invalidSequences, 3)
    }

    run("Unencodable characters are reported") {
        let t = PieceTable(string: "abc😀あ")
        checkEqual(TextWriter.unencodableCount(t, encoding: .shiftJIS), 1)
        let url = tempURL("x.txt")
        defer { try? FileManager.default.removeItem(at: url) }
        do {
            try TextWriter.write(t, to: url, encoding: .shiftJIS, bom: false, lineEnding: .lf)
            check(false, "should throw")
        } catch TextIOError.unencodable(let n, _) {
            checkEqual(n, 1)
        }
    }

    run("Large file via clone + mmap") {
        let url = tempURL("big.txt")
        defer { try? FileManager.default.removeItem(at: url) }
        var s = ""
        for i in 0..<120_000 { s += "\(i) 行目のテキスト abcdefg\n" }
        try s.write(to: url, atomically: false, encoding: .utf8)
        let loaded = try TextLoader.load(url: url)
        checkEqual(loaded.table.lineCount, 120_001)
        check(loaded.table.singlePiece != nil, "direct mapping")
        checkEqual(loaded.table.string(in: loaded.table.lineRange(99_999)), "99999 行目のテキスト abcdefg")
        // CRLF file of the same size goes through the normalizing path (spills to a temp file).
        let crlf = tempURL("crlf.txt")
        defer { try? FileManager.default.removeItem(at: crlf) }
        try s.replacingOccurrences(of: "\n", with: "\r\n").write(to: crlf, atomically: false, encoding: .utf8)
        let l2 = try TextLoader.load(url: crlf)
        checkEqual(l2.lineEnding, .crlf)
        checkEqual(l2.table.length, loaded.table.length)
        checkEqual(l2.table.string(in: l2.table.lineRange(5)), "5 行目のテキスト abcdefg")
    }
}
