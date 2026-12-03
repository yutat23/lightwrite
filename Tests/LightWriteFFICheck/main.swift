import CLightWriteFFI
import Foundation
import LightWriteCore

// Loads files with both the Swift core and the Rust core (through the C ABI) and compares the results.
// With no arguments it checks a set of generated edge-case files; with paths it checks those files
// (all lines up to 2M lines, otherwise a sample) and prints load times.
// Build the Rust library first: scripts/build-core.sh

var failures = 0

func fail(_ msg: String) {
    failures += 1
    print("  ✗ \(msg)")
}

final class Collector {
    var bytes: [UInt8] = []
}

func rustLine(_ doc: OpaquePointer, _ line: Int) -> [UInt8] {
    let c = Collector()
    let ctx = Unmanaged.passUnretained(c).toOpaque()
    let status = lw_document_with_line(doc, line, ctx) { ctx, p, n in
        let c = Unmanaged<Collector>.fromOpaque(ctx!).takeUnretainedValue()
        if let p { c.bytes = Array(UnsafeBufferPointer(start: p, count: n)) }
    }
    if status != LW_STATUS_OK { fail("line \(line): status \(status)") }
    return c.bytes
}

func check(_ path: String) {
    let url = URL(fileURLWithPath: path)
    print(path)
    let t0 = Date()
    let swiftResult = Result { try TextLoader.load(url: url) }
    let tSwift = Date().timeIntervalSince(t0)
    var doc: OpaquePointer?
    let t1 = Date()
    let status = Array(path.utf8).withUnsafeBufferPointer { lw_document_load_file($0.baseAddress, $0.count, &doc) }
    let tRust = Date().timeIntervalSince(t1)
    defer { lw_document_free(doc) }

    guard case .success(let loaded) = swiftResult else {
        if status == LW_STATUS_OK { fail("Swift failed but Rust loaded it") } else { print("  both failed (ok)") }
        return
    }
    guard status == LW_STATUS_OK, let doc else {
        let message = lw_last_error_message().map { String(cString: $0) } ?? ""
        if status == LW_STATUS_UNSUPPORTED_ENCODING && loaded.encoding != .utf8 {
            // Non-UTF-8 conversion is not in the Rust core yet (stage 2).
            print("  - skipped: Swift loaded it as \(loaded.encoding); Rust: \(message)")
            return
        }
        fail("Rust failed (\(status)): \(message); Swift loaded it as \(loaded.encoding)")
        return
    }
    print(String(format: "  load: Swift %.3f s, Rust %.3f s", tSwift, tRust))
    let info = lw_document_info(doc)
    let t = loaded.table
    let expectedEncoding = TextEncoding.allCases.firstIndex(of: loaded.encoding)!
    let expectedEnding = LineEnding.allCases.firstIndex(of: loaded.lineEnding)!
    if Int(info.encoding) != expectedEncoding { fail("encoding \(info.encoding) vs \(loaded.encoding)") }
    if info.has_bom != loaded.hasBOM { fail("BOM \(info.has_bom) vs \(loaded.hasBOM)") }
    if Int(info.line_ending) != expectedEnding { fail("line ending \(info.line_ending) vs \(loaded.lineEnding)") }
    if info.mixed_line_endings != loaded.mixedLineEndings { fail("mixed \(info.mixed_line_endings) vs \(loaded.mixedLineEndings)") }
    if Int(info.invalid_sequences) != loaded.invalidSequences { fail("invalid \(info.invalid_sequences) vs \(loaded.invalidSequences)") }
    if lw_document_length(doc) != t.length { fail("length \(lw_document_length(doc)) vs \(t.length)") }
    let lines = lw_document_line_count(doc)
    if lines != t.lineCount { fail("lines \(lines) vs \(t.lineCount)"); return }
    var rng = SystemRandomNumberGenerator()
    let sample: [Int] = lines <= 2_000_000 ? Array(0..<lines) : (0..<100_000).map { _ in Int.random(in: 0..<lines, using: &rng) } + [0, lines - 1]
    var mismatched = 0
    for line in sample where rustLine(doc, line) != t.bytes(in: t.lineRange(line)) {
        mismatched += 1
        if mismatched <= 3 { fail("line \(line) differs") }
    }
    if mismatched > 3 { fail("\(mismatched) lines differ in total") }
    if mismatched == 0 { print("  ✓ \(lines) lines (\(sample.count) compared), \(loaded.encoding), \(loaded.lineEnding)") }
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
