import Foundation

public enum TextIOError: LocalizedError {
    case cannotOpen(String)
    case unsupportedEncoding(TextEncoding)
    case unencodable(count: Int, encoding: TextEncoding)

    public var errorDescription: String? {
        switch self {
        case .cannotOpen(let path): return "ファイルを開けません: \(path)"
        case .unsupportedEncoding(let e): return "文字コード \(e.displayName) はサポートされていません。"
        case .unencodable(let n, let e): return "\(n) 文字を \(e.displayName) に変換できません。別の文字コードを選んでください。"
        }
    }
}

/// Collects output bytes in memory, spilling to an unlinked temporary file when large.
final class OutputSink {
    static let memoryLimit = 32 << 20
    private var mem: UnsafeMutablePointer<UInt8>
    private var cap: Int
    private var count = 0
    private var fd: Int32 = -1
    private var fileLength = 0

    init(capacityHint: Int = 64 * 1024) {
        cap = max(min(capacityHint, OutputSink.memoryLimit), 4096)
        mem = malloc(cap)!.assumingMemoryBound(to: UInt8.self)
    }

    deinit {
        free(mem)
        if fd >= 0 { close(fd) }
    }

    var totalCount: Int { fileLength + count }

    func write(_ p: UnsafeBufferPointer<UInt8>) {
        guard p.count > 0 else { return }
        if count + p.count > cap {
            if fd < 0 && count + p.count <= OutputSink.memoryLimit {
                var newCap = cap
                while newCap < count + p.count { newCap *= 2 }
                newCap = min(newCap, OutputSink.memoryLimit)
                mem = realloc(mem, newCap)!.assumingMemoryBound(to: UInt8.self)
                cap = newCap
            } else {
                spill()
                if p.count > cap { writeFile(p.baseAddress!, p.count); return }
            }
        }
        memcpy(mem + count, p.baseAddress!, p.count)
        count += p.count
    }

    func write(_ bytes: [UInt8]) { bytes.withUnsafeBufferPointer { write($0) } }

    private func spill() {
        if fd < 0 {
            var template = Array((NSTemporaryDirectory() + "lightwrite.XXXXXX").utf8CString)
            fd = mkstemp(&template)
            precondition(fd >= 0, "cannot create temporary file")
            unlink(String(cString: template))
        }
        writeFile(mem, count)
        count = 0
    }

    private func writeFile(_ p: UnsafePointer<UInt8>, _ n: Int) {
        var off = 0
        while off < n {
            let w = Darwin.write(fd, p + off, n - off)
            precondition(w > 0, "write failed")
            off += w
        }
        fileLength += n
    }

    func finish() throws -> ByteBuffer {
        if fd < 0 {
            let p = mem
            mem = malloc(1)!.assumingMemoryBound(to: UInt8.self)
            let b = ByteBuffer.adopting(realloc(p, max(count, 1))!.assumingMemoryBound(to: UInt8.self), count: count)
            count = 0
            return b
        }
        spill()
        let b = try ByteBuffer.mapping(fd: fd, length: fileLength)
        b.buildIndex(validate: false)
        return b
    }
}

/// Converts CRLF / CR to LF while counting each kind.
struct NewlineNormalizer {
    var pendingCR = false
    var crlf = 0
    var cr = 0

    mutating func process(_ input: UnsafeBufferPointer<UInt8>, into out: OutputSink) {
        guard let base = input.baseAddress, input.count > 0 else { return }
        var i = 0
        let n = input.count
        var lf: UInt8 = 10
        if pendingCR {
            pendingCR = false
            if base[0] == 10 { crlf += 1; i = 1 } else { cr += 1 }
            withUnsafePointer(to: &lf) { out.write(UnsafeBufferPointer(start: $0, count: 1)) }
        }
        var start = i
        while i < n {
            guard let hit = memchr(base + i, 13, n - i) else { break }
            let j = UnsafeRawPointer(hit).assumingMemoryBound(to: UInt8.self) - base
            out.write(UnsafeBufferPointer(start: base + start, count: j - start))
            if j + 1 == n {
                pendingCR = true
                return
            }
            if base[j + 1] == 10 { crlf += 1; i = j + 2 } else { cr += 1; i = j + 1 }
            withUnsafePointer(to: &lf) { out.write(UnsafeBufferPointer(start: $0, count: 1)) }
            start = i
        }
        out.write(UnsafeBufferPointer(start: base + start, count: n - start))
    }

    mutating func finish(into out: OutputSink) {
        if pendingCR {
            pendingCR = false
            cr += 1
            out.write([10])
        }
    }
}

public struct LoadedText {
    public var table: PieceTable
    public var encoding: TextEncoding
    public var hasBOM: Bool
    public var lineEnding: LineEnding
    public var mixedLineEndings: Bool
    /// Number of byte sequences replaced with U+FFFD while decoding.
    public var invalidSequences: Int
}

public enum TextLoader {
    static let smallFile = 4 << 20

    public static func load(url: URL, encoding forced: TextEncoding? = nil) throws -> LoadedText {
        let source = try snapshot(url)
        return try decode(source, forcedEncoding: forced)
    }

    public static func load(data: [UInt8], encoding forced: TextEncoding? = nil) throws -> LoadedText {
        try decode(ByteBuffer.copying(data), forcedEncoding: forced)
    }

    static func decode(_ source: ByteBuffer, forcedEncoding forced: TextEncoding?) throws -> LoadedText {
        let base = UnsafePointer(source.base)
        let n = source.count
        var (encoding, bom) = EncodingDetector.detect(base, min(n, 1 << 20))
        if let forced {
            encoding = forced
            let b = forced.bom
            bom = !b.isEmpty && n >= b.count && (0..<b.count).allSatisfy { base[$0] == b[$0] }
        }
        let bomLen = bom ? encoding.bom.count : 0

        if encoding == .utf8 {
            let info = source.buildIndex(validate: true)
            if info.validUTF8 && info.crCount == 0 {
                let table = PieceTable(buffer: source, range: bomLen..<n)
                return LoadedText(table: table, encoding: .utf8, hasBOM: bom, lineEnding: .lf,
                                  mixedLineEndings: false, invalidSequences: 0)
            }
            let sink = OutputSink(capacityHint: n)
            var norm = NewlineNormalizer()
            var invalid = 0
            repairUTF8(base + bomLen, n - bomLen, invalid: &invalid) { norm.process($0, into: sink) }
            norm.finish(into: sink)
            return try finish(sink, norm, encoding: .utf8, bom: bom, invalid: invalid)
        }

        let replacement: [UInt8] = [0xEF, 0xBF, 0xBD]
        guard let conv = IconvConverter(from: encoding.iconvName, to: "UTF-8", replacement: replacement, skipUnit: encoding.unitSize) else {
            throw TextIOError.unsupportedEncoding(encoding)
        }
        let sink = OutputSink(capacityHint: n * 3 / 2)
        var norm = NewlineNormalizer()
        let chunk = 1 << 20
        var off = bomLen
        repeat {
            var len = min(chunk, n - off)
            if encoding == .iso2022JP && off + len < n {
                // When a call ends inside a character, iconv resets the ISO-2022 shift state and reads
                // the rest of the line as ASCII. End chunks after a line feed instead: it never occurs
                // inside a character or an escape sequence.
                if let lf = UnsafeBufferPointer(start: base + off, count: len).lastIndex(of: 0x0A) {
                    len = lf + 1
                } else if let lf = UnsafeBufferPointer(start: base + off + len, count: n - off - len).firstIndex(of: 0x0A) {
                    len += lf + 1
                } else {
                    len = n - off
                }
            }
            conv.convert(UnsafeBufferPointer(start: base + off, count: len), final: off + len >= n) {
                norm.process($0, into: sink)
            }
            off += len
        } while off < n
        norm.finish(into: sink)
        return try finish(sink, norm, encoding: encoding, bom: bom, invalid: conv.errors)
    }

    private static func finish(_ sink: OutputSink, _ norm: NewlineNormalizer, encoding: TextEncoding, bom: Bool, invalid: Int) throws -> LoadedText {
        let buffer = try sink.finish()
        let table = PieceTable(buffer: buffer)
        let lf = table.lineFeeds - norm.crlf - norm.cr
        let kinds = [(LineEnding.lf, lf), (.crlf, norm.crlf), (.cr, norm.cr)]
        let present = kinds.filter { $0.1 > 0 }
        let ending = present.max { $0.1 < $1.1 }?.0 ?? .lf
        return LoadedText(table: table, encoding: encoding, hasBOM: bom, lineEnding: ending,
                          mixedLineEndings: present.count > 1, invalidSequences: invalid)
    }

    /// Emits valid UTF-8 spans, replacing each invalid byte with U+FFFD.
    static func repairUTF8(_ p: UnsafePointer<UInt8>, _ n: Int, invalid: inout Int, _ emit: (UnsafeBufferPointer<UInt8>) -> Void) {
        let replacement: [UInt8] = [0xEF, 0xBF, 0xBD]
        var i = 0, start = 0
        func flush(_ end: Int) {
            if end > start { emit(UnsafeBufferPointer(start: p + start, count: end - start)) }
        }
        while i < n {
            let b = p[i]
            if b < 0x80 { i += 1; continue }
            var len = 0
            if b >= 0xC2 && b <= 0xDF { len = 2 } else if b >= 0xE0 && b <= 0xEF { len = 3 } else if b >= 0xF0 && b <= 0xF4 { len = 4 }
            var ok = len > 0 && i + len <= n
            if ok {
                for k in 1..<len where p[i + k] & 0xC0 != 0x80 { ok = false; break }
            }
            if ok {
                let b1 = p[i + 1]
                if (b == 0xE0 && b1 < 0xA0) || (b == 0xED && b1 > 0x9F) || (b == 0xF0 && b1 < 0x90) || (b == 0xF4 && b1 > 0x8F) { ok = false }
            }
            if ok { i += len; continue }
            flush(i)
            replacement.withUnsafeBufferPointer(emit)
            invalid += 1
            i += 1
            start = i
        }
        flush(n)
    }

    /// Private, immutable copy of the file contents: read for small files, APFS clone + mmap for large ones.
    static func snapshot(_ url: URL) throws -> ByteBuffer {
        let fd = open(url.path, O_RDONLY)
        guard fd >= 0 else { throw TextIOError.cannotOpen(url.path) }
        defer { close(fd) }
        var st = stat()
        guard fstat(fd, &st) == 0 else { throw TextIOError.cannotOpen(url.path) }
        let size = Int(st.st_size)
        if size < smallFile { return try readAll(fd, size: size, path: url.path) }

        let fm = FileManager.default
        if let dir = try? fm.url(for: .itemReplacementDirectory, in: .userDomainMask, appropriateFor: url, create: true) {
            defer { try? fm.removeItem(at: dir) }
            let clone = dir.appendingPathComponent("clone")
            if clonefile(url.path, clone.path, 0) == 0 {
                let cfd = open(clone.path, O_RDONLY)
                unlink(clone.path)
                if cfd >= 0 {
                    defer { close(cfd) }
                    var cst = stat()
                    fstat(cfd, &cst)
                    return try ByteBuffer.mapping(fd: cfd, length: Int(cst.st_size))
                }
            }
        }
        // No clone support: copy to a private temporary file and map it.
        let tmp = NSTemporaryDirectory() + "lightwrite-copy-\(UUID().uuidString)"
        guard copyfile(url.path, tmp, nil, copyfile_flags_t(COPYFILE_DATA)) == 0 else {
            return try readAll(fd, size: size, path: url.path)
        }
        let cfd = open(tmp, O_RDONLY)
        unlink(tmp)
        guard cfd >= 0 else { throw TextIOError.cannotOpen(url.path) }
        defer { close(cfd) }
        var cst = stat()
        fstat(cfd, &cst)
        return try ByteBuffer.mapping(fd: cfd, length: Int(cst.st_size))
    }

    private static func readAll(_ fd: Int32, size: Int, path: String) throws -> ByteBuffer {
        var cap = max(size, 1)
        var p = malloc(cap)!.assumingMemoryBound(to: UInt8.self)
        var n = 0
        while true {
            if n == cap {
                cap *= 2
                p = realloc(p, cap)!.assumingMemoryBound(to: UInt8.self)
            }
            let r = read(fd, p + n, cap - n)
            if r < 0 { free(p); throw TextIOError.cannotOpen(path) }
            if r == 0 { break }
            n += r
        }
        return ByteBuffer.adopting(p, count: n)
    }
}

public enum TextWriter {
    /// Writes `table` re-encoded with the given encoding / BOM / line ending.
    public static func write(_ table: PieceTable, to url: URL, encoding: TextEncoding, bom: Bool,
                             lineEnding: LineEnding, allowLossy: Bool = false) throws {
        let fd = open(url.path, O_WRONLY | O_CREAT | O_TRUNC, 0o644)
        guard fd >= 0 else { throw TextIOError.cannotOpen(url.path) }
        defer { close(fd) }
        var failed = false
        let errors = try encode(table, encoding: encoding, bom: bom, lineEnding: lineEnding) { chunk in
            var off = 0
            while off < chunk.count && !failed {
                let w = Darwin.write(fd, chunk.baseAddress! + off, chunk.count - off)
                if w <= 0 { failed = true } else { off += w }
            }
        }
        if failed { throw POSIXError(.init(rawValue: errno) ?? .EIO) }
        if errors > 0 && !allowLossy { throw TextIOError.unencodable(count: errors, encoding: encoding) }
    }

    /// Number of characters that cannot be represented in `encoding`.
    public static func unencodableCount(_ table: PieceTable, encoding: TextEncoding) -> Int {
        if encoding == .utf8 || encoding == .utf16LE || encoding == .utf16BE { return 0 }
        return (try? encode(table, encoding: encoding, bom: false, lineEnding: .lf) { _ in }) ?? 0
    }

    public static func data(_ table: PieceTable, encoding: TextEncoding, bom: Bool, lineEnding: LineEnding) throws -> [UInt8] {
        var out: [UInt8] = []
        _ = try encode(table, encoding: encoding, bom: bom, lineEnding: lineEnding) { out.append(contentsOf: $0) }
        return out
    }

    static func encode(_ table: PieceTable, encoding: TextEncoding, bom: Bool, lineEnding: LineEnding,
                       sink: (UnsafeBufferPointer<UInt8>) -> Void) throws -> Int {
        var buffered: [UInt8] = []
        buffered.reserveCapacity(1 << 20)
        func flush() {
            if !buffered.isEmpty { buffered.withUnsafeBufferPointer(sink); buffered.removeAll(keepingCapacity: true) }
        }
        func emit(_ p: UnsafeBufferPointer<UInt8>) {
            buffered.append(contentsOf: p)
            if buffered.count >= 1 << 20 { flush() }
        }
        if bom && encoding.supportsBOM { buffered.append(contentsOf: encoding.bom) }

        var conv: IconvConverter?
        if encoding != .utf8 {
            let question: [UInt8] = encoding == .utf16LE ? [0x3F, 0] : encoding == .utf16BE ? [0, 0x3F] : [0x3F]
            guard let c = IconvConverter(from: "UTF-8", to: encoding.iconvName, replacement: question, skipUnit: 0) else {
                throw TextIOError.unsupportedEncoding(encoding)
            }
            conv = c
        }
        let eol = lineEnding.bytes
        var lineBuf: [UInt8] = []
        func output(_ p: UnsafeBufferPointer<UInt8>, final: Bool) {
            if let conv { conv.convert(p, final: final, into: emit) } else { emit(p) }
        }
        table.forEachSpan(in: 0..<table.length) { span in
            if lineEnding == .lf {
                output(span, final: false)
            } else {
                lineBuf.removeAll(keepingCapacity: true)
                var start = 0
                let base = span.baseAddress!
                while start < span.count {
                    guard let hit = memchr(base + start, 10, span.count - start) else {
                        lineBuf.append(contentsOf: UnsafeBufferPointer(start: base + start, count: span.count - start))
                        break
                    }
                    let j = UnsafeRawPointer(hit).assumingMemoryBound(to: UInt8.self) - base
                    lineBuf.append(contentsOf: UnsafeBufferPointer(start: base + start, count: j - start))
                    lineBuf.append(contentsOf: eol)
                    start = j + 1
                }
                lineBuf.withUnsafeBufferPointer { output($0, final: false) }
            }
            return true
        }
        output(UnsafeBufferPointer(start: nil, count: 0), final: true)
        flush()
        return conv?.errors ?? 0
    }
}
