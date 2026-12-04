// Core benchmark. The same source builds twice: LightWriteBench (the app's LightWriteCore) and
// LightWriteBenchSwift (the frozen Swift core, -D SWIFT_CORE), so the two can be compared.
//   swift run -c release LightWriteBench [--quick] [--filter name]
//   swift run -c release LightWriteBenchSwift [--quick] [--filter name]
import Foundation
#if SWIFT_CORE
import LightWriteCoreSwift
let implementation = "swift"
#else
import LightWriteCore
let implementation = "core"
#endif

let args = CommandLine.arguments
let quick = args.contains("--quick")
let filter: String? = args.firstIndex(of: "--filter").flatMap { $0 + 1 < args.count ? args[$0 + 1] : nil }
let scale = quick ? 10 : 1
let bigBytes = 100_000_000 / scale

struct Rng {
    var s: UInt64
    mutating func next() -> UInt64 {
        s ^= s << 13; s ^= s >> 7; s ^= s << 17; return s
    }
    mutating func int(_ n: Int) -> Int { Int(next() % UInt64(n)) }
}

func now() -> Double { Double(DispatchTime.now().uptimeNanoseconds) / 1e9 }

/// Runs `body` `runs` times and prints the median in milliseconds.
func bench(_ name: String, runs: Int = 3, _ body: () -> Void) {
    if let f = filter, !name.contains(f) { return }
    var times: [Double] = []
    for _ in 0..<runs {
        let t = now()
        body()
        times.append((now() - t) * 1000)
    }
    times.sort()
    let ms = String(format: "%10.2f", times[times.count / 2])
    print(name.padding(toLength: 38, withPad: " ", startingAt: 0) + ms + " ms")
}

// MARK: Data

let dir = FileManager.default.temporaryDirectory.appendingPathComponent("lightwrite-bench-\(scale)")
try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)

let kana = Array("あいうえおかきくけこさしすせそたちつてとなにぬねのはひふへほまみむめもやゆよらりるれろわをん漢字仮名交文章日本語編集試験")

func asciiLine(_ r: inout Rng) -> String {
    let n = 20 + r.int(100)
    var s = ""
    s.reserveCapacity(n)
    for _ in 0..<n { s.unicodeScalars.append(Unicode.Scalar(UInt8(r.int(26) + 97))) }
    return s
}

func japaneseLine(_ r: inout Rng) -> String {
    let n = 10 + r.int(60)
    var s = ""
    for _ in 0..<n { s.append(kana[r.int(kana.count)]) }
    return s
}

/// Writes `bytes` of lines made by `line`, joined by `eol`, unless the file already exists.
func makeFile(_ name: String, bytes: Int, eol: String, encoding: String.Encoding = .utf8,
              _ line: (inout Rng) -> String) -> URL {
    let url = dir.appendingPathComponent(name)
    if FileManager.default.fileExists(atPath: url.path) { return url }
    var r = Rng(s: 0x9E37_79B9_7F4A_7C15)
    var out = Data()
    out.reserveCapacity(bytes + 1024)
    while out.count < bytes {
        var chunk = ""
        for _ in 0..<1000 { chunk += line(&r); chunk += eol }
        out.append(chunk.data(using: encoding)!)
    }
    try! out.write(to: url)
    return url
}

let lfFile = makeFile("ascii-lf.txt", bytes: bigBytes, eol: "\n", asciiLine)
let crlfFile = makeFile("ascii-crlf.txt", bytes: bigBytes, eol: "\r\n", asciiLine)
let sjisFile = makeFile("japanese-sjis.txt", bytes: bigBytes / 4, eol: "\r\n", encoding: .shiftJIS, japaneseLine)
let jaFile = makeFile("japanese-utf8.txt", bytes: bigBytes / 4, eol: "\n", japaneseLine)
let codeFile = dir.appendingPathComponent("code.swift")
if !FileManager.default.fileExists(atPath: codeFile.path) {
    let unit = """
    /* Block comment
       spanning lines */
    func f\\(i)(_ x: Int, name: String = "text \\\\(x)") -> Int {
        let y = x * 0x1F + 42 // trailing comment
        if y > 10 { return y } else { return -1 }
    }

    """
    var s = ""
    for i in 0..<(20_000 / scale) { s += unit.replacingOccurrences(of: "\\(i)", with: String(i)) }
    try! s.write(to: codeFile, atomically: true, encoding: .utf8)
}

print("LightWrite core bench (\(implementation)), data in \(dir.path)")

// MARK: Load / save

func load(_ url: URL) -> LoadedText { try! TextLoader.load(url: url) }

bench("load ascii LF") { _ = load(lfFile) }
bench("load ascii CRLF") { _ = load(crlfFile) }
bench("load Shift_JIS CRLF") { _ = load(sjisFile) }
let lf = load(lfFile)
let ja = load(jaFile)

bench("save UTF-8 LF") {
    try! TextWriter.write(lf.table, to: dir.appendingPathComponent("out-lf.txt"), encoding: .utf8, bom: false, lineEnding: .lf)
}
bench("save UTF-8 CRLF") {
    try! TextWriter.write(lf.table, to: dir.appendingPathComponent("out-crlf.txt"), encoding: .utf8, bom: false, lineEnding: .crlf)
}
bench("save Shift_JIS") {
    try! TextWriter.write(ja.table, to: dir.appendingPathComponent("out-sjis.txt"), encoding: .shiftJIS, bom: false, lineEnding: .crlf)
}

// MARK: Line access (what drawing does)

bench("200k random lines: range+bytes") {
    let t = lf.table
    var r = Rng(s: 1)
    var sum = 0
    for _ in 0..<200_000 {
        let line = r.int(t.lineCount)
        let range = t.lineRange(line)
        sum &+= t.bytes(in: range).count
    }
    if sum == -1 { print(sum) }
}
bench("20k line(at:) + utf16 round trip") {
    let t = lf.table
    var r = Rng(s: 2)
    var sum = 0
    for _ in 0..<20_000 {
        let off = r.int(t.length)
        sum &+= t.line(at: off)
        sum &+= t.offset(atUTF16: t.utf16Offset(at: off))
    }
    if sum == -1 { print(sum) }
}
bench("visible 60 lines x 2000 frames") {
    let t = lf.table
    var sum = 0
    for frame in 0..<2000 {
        let first = (frame * 997) % max(1, t.lineCount - 60)
        for line in first..<(first + 60) {
            let s = t.lineStart(line), e = t.lineEnd(line)
            sum &+= t.string(in: s..<e).utf8.count
        }
    }
    if sum == -1 { print(sum) }
}

// MARK: Editing

bench("typing 10k chars, read table", runs: 1) {
    let m = TextModel(table: lf.table)
    var pos = lf.table.lineStart(lf.table.lineCount / 2)
    var sum = 0
    for i in 0..<10_000 {
        m.apply([TextEdit(pos..<pos, i % 50 == 49 ? "\n" : "a")], kind: .typing)
        pos += 1
        sum &+= m.table.lineCount &+ m.table.length
    }
    if sum == -1 { print(sum) }
}
bench("10k scattered edits + undo all", runs: 1) {
    let m = TextModel(table: lf.table)
    var r = Rng(s: 3)
    for _ in 0..<10_000 {
        let off = m.table.lineStart(r.int(m.table.lineCount))
        m.apply([TextEdit(off..<off, "xyz\n")], kind: .other)
    }
    while m.canUndo { m.undo() }
}
bench("500 carets x 200 keystrokes", runs: 1) {
    let m = TextModel(table: ja.table)
    m.selections = (0..<500).map { Selection(m.table.lineStart($0 * 50)) }
    for _ in 0..<200 {
        m.apply(m.selections.map { TextEdit($0.range, "字") }, kind: .typing)
    }
}

// MARK: Search

let regex = try! Regex("[xyz]q[a-e]", options: SearchOptions(regex: true, caseSensitive: true))
bench("snapshot of edited text", runs: 3) {
    let m = TextModel(table: lf.table)
    m.apply([TextEdit(10..<10, "x")], kind: .other)
    _ = TextSnapshot(m.table)
}
let snap = TextSnapshot(lf.table)
bench("find all (regex)") { _ = TextSearch.findAll(regex, in: snap) }
bench("find next x 1000") {
    let m = regex.makeMatcher()
    var from = 0
    for _ in 0..<1000 {
        guard let r = TextSearch.findNext(m, in: snap, from: from, wrap: true) else { break }
        from = r.upperBound
    }
}
bench("replace all (regex)", runs: 1) {
    _ = try! TextSearch.replaceAll(regex, template: ReplacementTemplate("<$0>", regex: true), in: snap)
}

// MARK: Syntax

let code = load(codeFile)
let swiftLanguage = LanguageRegistry.language(named: "Swift")!
bench("syntax: states + tokens, all lines") {
    let h = SyntaxHighlighter(language: swiftLanguage)
    let t = code.table
    _ = h.advance(t, to: t.lineCount - 1, budget: 1000)
    var n = 0
    for line in 0..<t.lineCount {
        let bytes = t.bytes(in: t.lineRange(line))
        n &+= bytes.withUnsafeBufferPointer { h.tokens($0, line: line).count }
    }
    if n == -1 { print(n) }
}

// MARK: Grep

/// Many small files: 2,000 source-like files of about 4 KB in nested folders, half Shift_JIS.
let grepDir = dir.appendingPathComponent("grep-tree")
if !FileManager.default.fileExists(atPath: grepDir.path) {
    var r = Rng(s: 0x6E_E9)
    for i in 0..<2000 {
        let sub = grepDir.appendingPathComponent("d\(i % 40)/e\(i % 7)")
        try! FileManager.default.createDirectory(at: sub, withIntermediateDirectories: true)
        var lines: [String] = []
        for k in 0..<60 { lines.append(k % 2 == 0 ? asciiLine(&r) : japaneseLine(&r)) }
        if i % 5 == 0 { lines[r.int(60)] += " needle\(i)" }
        let t = PieceTable(string: lines.joined(separator: "\n"))
        let enc: TextEncoding = i % 2 == 0 ? .utf8 : .shiftJIS
        try! Data(try! TextWriter.data(t, encoding: enc, bom: false, lineEnding: .lf)).write(to: sub.appendingPathComponent("f\(i).txt"))
    }
}
func grep(_ folder: URL, _ pattern: String, regex: Bool) -> Int {
    var o = GrepOptions(folder: folder, search: SearchOptions(regex: regex))
    o.excludePatterns = ["grep-tree", "out-*"]
    let g = try! GrepSearch(options: o, pattern: pattern)
    let lock = NSLock()
    var n = 0
    _ = g.run(cancel: CancelToken()) { h in lock.lock(); n += h.count; lock.unlock() }
    return n
}
bench("grep 2000 small files (UTF-8 + SJIS)") { if grep(grepDir, "needle\\d+", regex: true) == -1 { print("") } }
bench("grep large files (regex)") { if grep(dir, "needle\\d+", regex: true) == -1 { print("") } }

// MARK: Layout

let jaLines: [[UInt8]] = (0..<min(20_000, ja.table.lineCount)).map { ja.table.bytes(in: ja.table.lineRange($0)) }
let wrapped = LayoutParams(tabWidth: 4, wrapColumns: 80, asciiWidth: 6)
#if SWIFT_CORE
let width: CellWidthFunction = { CharWidth.cells($0) * 6 }
func lineLayout(_ p: UnsafeBufferPointer<UInt8>) -> LineLayout { LineLayout(bytes: p, params: wrapped, width: width) }
/// Walks every character of a line (the drawing loop).
func walk(_ p: UnsafeBufferPointer<UInt8>) -> Int {
    let w = CellWalker(bytes: p, params: wrapped, width: width)
    var i = 0, c = 0
    while i < p.count { let s = w.step(i, cell: c); i += s.len; c += s.width }
    return c
}
#else
// As in the app: a width table (here without font measuring, so unknown scalars get estimates).
let widthTable = WidthTable(fullWidthGrid: true)
func lineLayout(_ p: UnsafeBufferPointer<UInt8>) -> LineLayout { LineLayout(bytes: p, params: wrapped, widths: widthTable) }
func walk(_ p: UnsafeBufferPointer<UInt8>) -> Int {
    var c = 0
    CellWalker(bytes: p, params: wrapped, widths: widthTable).forEachStep(from: .init(byte: 0, cell: 0), to: p.count) { _, _, w, _ in c += w }
    return c
}
#endif
bench("LineLayout 20k Japanese lines (wrap)") {
    var rows = 0
    for l in jaLines { rows &+= l.withUnsafeBufferPointer { lineLayout($0).rowCount } }
    if rows == -1 { print(rows) }
}
bench("walk 20k Japanese lines") {
    var cells = 0
    for l in jaLines { cells &+= l.withUnsafeBufferPointer { walk($0) } }
    if cells == -1 { print(cells) }
}
let longLine = Array(String(repeating: "abc\tdef漢字 ", count: 1 << 20 / 12).utf8)
bench("LineLayout 1 MiB single line (wrap)") {
    _ = longLine.withUnsafeBufferPointer { lineLayout($0).rowCount }
}
