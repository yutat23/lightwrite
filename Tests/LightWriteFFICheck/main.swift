import Foundation
import LightWriteCore
import LightWriteCoreSwift

// Loads files with the Swift core (LightWriteCoreSwift) and the Rust core (LightWriteCore) and compares
// the results, then encodes them back with every encoding / line ending / BOM and compares the bytes.
// With no arguments it checks a set of generated edge-case files; with paths it checks those files
// (all lines up to 2M lines, otherwise a sample) and prints load times.
// Build the Rust library first: scripts/build-core.sh

var failures = 0

func fail(_ msg: String) {
    failures += 1
    print("  ✗ \(msg)")
}

func check(_ path: String) {
    let url = URL(fileURLWithPath: path)
    print(path)
    let t0 = Date()
    let swiftResult = Result { try LightWriteCoreSwift.TextLoader.load(url: url) }
    let tSwift = Date().timeIntervalSince(t0)
    let t1 = Date()
    let rustResult = Result { try LightWriteCore.TextLoader.load(url: url) }
    let tRust = Date().timeIntervalSince(t1)

    guard case .success(let loaded) = swiftResult else {
        if case .success = rustResult { fail("Swift failed but Rust loaded it") } else { print("  both failed (ok)") }
        return
    }
    let r: LightWriteCore.LoadedText
    switch rustResult {
    case .success(let v): r = v
    case .failure(let e):
        fail("Rust failed: \(e.localizedDescription); Swift loaded it as \(loaded.encoding)")
        return
    }
    print(String(format: "  load: Swift %.3f s, Rust %.3f s", tSwift, tRust))
    let t = loaded.table
    if r.encoding.rawValue != loaded.encoding.rawValue { fail("encoding \(r.encoding) vs \(loaded.encoding)") }
    if r.hasBOM != loaded.hasBOM { fail("BOM \(r.hasBOM) vs \(loaded.hasBOM)") }
    if r.lineEnding.rawValue != loaded.lineEnding.rawValue { fail("line ending \(r.lineEnding) vs \(loaded.lineEnding)") }
    if r.mixedLineEndings != loaded.mixedLineEndings { fail("mixed \(r.mixedLineEndings) vs \(loaded.mixedLineEndings)") }
    if r.invalidSequences != loaded.invalidSequences { fail("invalid \(r.invalidSequences) vs \(loaded.invalidSequences)") }
    if r.table.length != t.length { fail("length \(r.table.length) vs \(t.length)") }
    if r.table.utf16Length != t.utf16Length { fail("UTF-16 length \(r.table.utf16Length) vs \(t.utf16Length)") }
    let lines = r.table.lineCount
    if lines != t.lineCount { fail("lines \(lines) vs \(t.lineCount)"); return }
    var rng = SystemRandomNumberGenerator()
    let sample: [Int] = lines <= 2_000_000 ? Array(0..<lines) : (0..<100_000).map { _ in Int.random(in: 0..<lines, using: &rng) } + [0, lines - 1]
    var mismatched = 0
    for line in sample where r.table.bytes(in: r.table.lineRange(line)) != t.bytes(in: t.lineRange(line)) {
        mismatched += 1
        if mismatched <= 3 { fail("line \(line) differs") }
    }
    if mismatched > 3 { fail("\(mismatched) lines differ in total") }
    if mismatched == 0 { print("  ✓ \(lines) lines (\(sample.count) compared), \(loaded.encoding), \(loaded.lineEnding)") }

    // Encoding back: every encoding, BOM and line ending (small files only).
    guard t.length <= 1 << 20 else { return }
    for enc in LightWriteCoreSwift.TextEncoding.allCases {
        let renc = LightWriteCore.TextEncoding(rawValue: enc.rawValue)!
        // Known difference (docs/WINDOWS-PORT.md 2c): for ISO-2022-JP the Rust core writes the `?` of an
        // unencodable character in ASCII, where iconv leaves it inside a two-byte run.
        let lossyJIS = enc == .iso2022JP && LightWriteCoreSwift.TextWriter.unencodableCount(t, encoding: enc) > 0
        for le in LightWriteCoreSwift.LineEnding.allCases {
            let rle = LightWriteCore.LineEnding(rawValue: le.rawValue)!
            for bom in enc.supportsBOM ? [false, true] : [false] {
                let a = try? LightWriteCoreSwift.TextWriter.data(t, encoding: enc, bom: bom, lineEnding: le)
                let b = try? LightWriteCore.TextWriter.data(r.table, encoding: renc, bom: bom, lineEnding: rle)
                if a != b && !lossyJIS {
                    let x = a ?? [], y = b ?? []
                    let i = zip(x, y).enumerated().first { $0.element.0 != $0.element.1 }?.offset ?? min(x.count, y.count)
                    func hex(_ v: [UInt8]) -> String { v[max(0, i - 8)..<min(v.count, i + 12)].map { String(format: "%02x", $0) }.joined(separator: " ") }
                    fail("encoded \(enc) \(le) bom=\(bom) differs at \(i) (\(x.count) vs \(y.count) bytes)\n      Swift: \(hex(x))\n      Rust:  \(hex(y))")
                }
            }
        }
        let ua = LightWriteCoreSwift.TextWriter.unencodableCount(t, encoding: enc)
        let ub = LightWriteCore.TextWriter.unencodableCount(r.table, encoding: renc)
        if ua != ub { fail("unencodable \(enc): \(ub) vs \(ua)") }
    }
}

func generatedCases() -> [String] {
    let dir = FileManager.default.temporaryDirectory.appendingPathComponent("lw-ffi-check-\(getpid())")
    try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    var cases: [(String, [UInt8])] = [
        ("empty", []),
        ("lf", Array("a\nbc\n日本語\n".utf8)),
        ("crlf", Array("a\r\nbc\r\n日本語".utf8)),
        ("cr", Array("a\rbc\r".utf8)),
        ("mixed", Array("a\r\nb\nc\rd\r\n".utf8)),
        ("bom", [0xEF, 0xBB, 0xBF] + Array("bom\nline".utf8)),
        ("bom-only", [0xEF, 0xBB, 0xBF]),
        ("invalid", Array("ok\n".utf8) + [0xE3, 0x81, 0x41, 0x0A, 0xFF, 0x0A] + Array("ア".utf8)),
        ("no-final-newline", Array("x\ny".utf8)),
        ("emoji", Array("😀👍🏽\n𠮷\n".utf8)),
    ]
    // Larger than the 16 MiB threshold, so the private-copy path runs; CRLF and a few invalid bytes.
    var big: [UInt8] = []
    big.reserveCapacity(18 << 20)
    var i = 0
    while big.count < 18 << 20 {
        big += Array("\(i) テキスト line \(i % 97)\r\n".utf8)
        if i % 100_000 == 99_999 { big += [0xC3, 0x0A] }
        i += 1
    }
    cases.append(("big-crlf", big))

    // Other encodings (Foundation's encoders; close to, not always equal to, iconv's).
    let japanese = "日本語のテキスト ｶﾀｶﾅ ①② ～〜 ¥\\ 髙﨑\r\n二行目\r\nABC\r\n"
    let encoded: [(String, String.Encoding, [UInt8])] = [
        ("sjis", .shiftJIS, []),
        ("euc", .japaneseEUC, []),
        ("jis", .iso2022JP, []),
        ("utf16le-bom", .utf16LittleEndian, [0xFF, 0xFE]),
        ("utf16be-bom", .utf16BigEndian, [0xFE, 0xFF]),
        ("cp1252", .windowsCP1252, []),
    ]
    for (name, encoding, bom) in encoded {
        let text = encoding == .windowsCP1252 ? "Café crème – “quotes” €\r\nœuvre\n" : japanese
        guard let data = String(repeating: text, count: 20).data(using: encoding, allowLossyConversion: true) else { continue }
        cases.append((name, bom + Array(data)))
    }
    // Shift_JIS with invalid bytes, and a Shift_JIS file over the 16 MiB threshold.
    cases.append(("sjis-invalid", Array("テキスト\n".data(using: .shiftJIS)!) + [0x81, 0x20, 0x0A, 0xFD, 0x0A, 0x82]))
    var bigSJIS: [UInt8] = []
    let sjisLine = Array("行 テキスト ｶﾅ line\r\n".data(using: .shiftJIS)!)
    while bigSJIS.count < 18 << 20 { bigSJIS += sjisLine }
    cases.append(("big-sjis", bigSJIS))
    // ISO-2022-JP whose kanji run crosses the 1 MiB conversion chunk of the Swift loader: the chunk
    // boundary falls between the two bytes of a character.
    var jis: [UInt8] = [0x1B, 0x24, 0x42]
    while jis.count < (1 << 20) + 4096 { jis += [0x30, 0x21] }
    jis += [0x1B, 0x28, 0x42, 0x0A] + Array("ascii line\n".utf8)
    cases.append(("jis-chunk-boundary", jis))
    return cases.map { name, bytes in
        let url = dir.appendingPathComponent(name + ".txt")
        FileManager.default.createFile(atPath: url.path, contents: Data(bytes))
        return url.path
    }
}

let args = Array(CommandLine.arguments.dropFirst())
for path in args.isEmpty ? generatedCases() : args { check(path) }
print(failures == 0 ? "ALL MATCH" : "\(failures) FAILURES")
exit(failures == 0 ? 0 : 1)
