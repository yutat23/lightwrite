import CLightWriteFFI
import Foundation

public enum TextIOError: LocalizedError {
    case cannotOpen(String)
    case unsupportedEncoding(TextEncoding)
    case unencodable(count: Int, encoding: TextEncoding)
    case modifiedDuringLoad(String)
    /// A save failed after the original file started to change; the message says where the contents are.
    case interrupted(String)

    public var errorDescription: String? {
        switch self {
        case .cannotOpen(let path): return "ファイルを開けません: \(path)"
        case .unsupportedEncoding(let e): return "文字コード \(e.displayName) はサポートされていません。"
        case .unencodable(let n, let e): return "\(n) 文字を \(e.displayName) に変換できません。別の文字コードを選んでください。"
        case .modifiedDuringLoad(let path): return "読み込み中にファイルが変更されました: \(path)"
        case .interrupted(let message): return message
        }
    }
}

extension TextEncoding {
    /// Code in the C ABI (`LW_ENCODING_*`): the case order.
    var code: UInt8 { UInt8(TextEncoding.allCases.firstIndex(of: self)!) }
    init?(code: UInt8) {
        guard Int(code) < TextEncoding.allCases.count else { return nil }
        self = TextEncoding.allCases[Int(code)]
    }
}

extension LineEnding {
    /// Code in the C ABI (`LW_LINE_ENDING_*`): the case order.
    var code: UInt8 { UInt8(LineEnding.allCases.firstIndex(of: self)!) }
    init?(code: UInt8) {
        guard Int(code) < LineEnding.allCases.count else { return nil }
        self = LineEnding.allCases[Int(code)]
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

public struct LoadedText {
    public var table: PieceTable
    public var encoding: TextEncoding
    public var hasBOM: Bool
    public var lineEnding: LineEnding
    public var mixedLineEndings: Bool
    /// Number of byte sequences replaced with U+FFFD while decoding.
    public var invalidSequences: Int
}

/// Reads files into tables (decoded to UTF-8, line endings normalised to LF, BOM removed).
public enum TextLoader {
    public static func load(url: URL, encoding forced: TextEncoding? = nil) throws -> LoadedText {
        let path = url.path
        return try finish(path: path) { out, info in
            url.withUnsafeFileSystemRepresentation { p in
                lw_load_file(UnsafeRawPointer(p!).assumingMemoryBound(to: UInt8.self), strlen(p!), forced?.code ?? UInt8(LW_ENCODING_DETECT), &out, &info)
            }
        }
    }

    public static func load(data: [UInt8], encoding forced: TextEncoding? = nil) throws -> LoadedText {
        try finish(path: "") { out, info in
            lw_load_bytes(data, data.count, forced?.code ?? UInt8(LW_ENCODING_DETECT), &out, &info)
        }
    }

    private static func finish(path: String, _ load: (inout OpaquePointer?, inout LWLoadInfo) -> LWStatus) throws -> LoadedText {
        var out: OpaquePointer?
        var info = LWLoadInfo()
        let status = load(&out, &info)
        switch status {
        case LW_STATUS_OK:
            return LoadedText(table: PieceTable(raw: out), encoding: TextEncoding(code: info.encoding) ?? .utf8,
                              hasBOM: info.has_bom, lineEnding: LineEnding(code: info.line_ending) ?? .lf,
                              mixedLineEndings: info.mixed_line_endings, invalidSequences: Int(info.invalid_sequences))
        case LW_STATUS_IO: throw TextIOError.cannotOpen(path)
        case LW_STATUS_MODIFIED_DURING_LOAD: throw TextIOError.modifiedDuringLoad(path)
        default: throw CoreError.last(status)
        }
    }
}

/// Encodes tables and writes them to files.
public enum TextWriter {
    /// Writes `table` re-encoded with the given encoding / BOM / line ending, replacing the file safely.
    public static func write(_ table: PieceTable, to url: URL, encoding: TextEncoding, bom: Bool,
                             lineEnding: LineEnding, allowLossy: Bool = false) throws {
        var options = LWSaveOptions(encoding: encoding.code, bom: bom, line_ending: lineEnding.code, allow_lossy: allowLossy)
        var count = 0
        let status = table.withRaw { t in
            url.withUnsafeFileSystemRepresentation { p in
                lw_save_file(t, UnsafeRawPointer(p!).assumingMemoryBound(to: UInt8.self), strlen(p!), &options, &count)
            }
        }
        try check(status, encoding: encoding, unencodable: count)
    }

    /// Number of characters that cannot be represented in `encoding`.
    public static func unencodableCount(_ table: PieceTable, encoding: TextEncoding) -> Int {
        table.withRaw { lw_unencodable_count($0, encoding.code) }
    }

    /// The encoded bytes (characters that do not fit become `?`).
    public static func data(_ table: PieceTable, encoding: TextEncoding, bom: Bool, lineEnding: LineEnding) throws -> [UInt8] {
        var options = LWSaveOptions(encoding: encoding.code, bom: bom, line_ending: lineEnding.code, allow_lossy: true)
        var out: [UInt8] = []
        var count = 0
        let status = withUnsafeMutablePointer(to: &out) { ctx in
            table.withRaw { t in
                lw_encode(t, &options, ctx, { ctx, bytes, len in
                    let out = ctx!.assumingMemoryBound(to: [UInt8].self)
                    out.pointee.append(contentsOf: UnsafeBufferPointer(start: bytes, count: len))
                }, &count)
            }
        }
        try check(status, encoding: encoding, unencodable: count)
        return out
    }

    private static func check(_ status: LWStatus, encoding: TextEncoding, unencodable: Int) throws {
        switch status {
        case LW_STATUS_OK: return
        case LW_STATUS_UNENCODABLE: throw TextIOError.unencodable(count: unencodable, encoding: encoding)
        case LW_STATUS_INTERRUPTED: throw TextIOError.interrupted(CoreError.last(status).message)
        case LW_STATUS_IO:
            let code = lw_last_error_os_code()
            if code != 0, let c = POSIXErrorCode(rawValue: code) { throw POSIXError(c) }
            throw CoreError.last(status)
        default: throw CoreError.last(status)
        }
    }
}
