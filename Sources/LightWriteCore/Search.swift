import CLightWriteFFI
import Foundation

/// A contiguous, immutable view of one document generation, used for regex search.
/// Unedited documents share the original text; edited ones are copied once.
public final class TextSnapshot: @unchecked Sendable {
    let raw: OpaquePointer
    /// Valid while the snapshot lives.
    public let base: UnsafePointer<UInt8>
    public let length: Int

    public init(_ table: PieceTable) {
        guard let raw = table.withRaw({ lw_snapshot_new($0) }) else { fatalError("Rust core: cannot snapshot the text") }
        self.raw = raw
        var p: UnsafePointer<UInt8>?
        var n = 0
        lw_snapshot_bytes(raw, &p, &n)
        base = p!
        length = n
    }

    deinit { lw_snapshot_free(raw) }

    public func bytes(_ r: Range<Int>) -> UnsafeBufferPointer<UInt8> {
        UnsafeBufferPointer(start: base + r.lowerBound, count: r.count)
    }
}

/// Thread-safe cancellation flag.
public final class CancelToken: @unchecked Sendable {
    let raw: OpaquePointer
    public init() {
        guard let raw = lw_cancel_new() else { fatalError("Rust core: cannot create a cancel token") }
        self.raw = raw
    }
    deinit { lw_cancel_free(raw) }
    public func cancel() { lw_cancel(raw) }
    public var isCancelled: Bool { lw_cancel_is_cancelled(raw) }
}

public enum TextSearch {
    /// First match starting at or after `from`; wraps to the top when `wrap` is set.
    public static func findNext(_ m: Matcher, in s: TextSnapshot, from: Int, wrap: Bool) -> Range<Int>? {
        find(m) { lw_find_next(m.raw, s.raw, cSize(from), wrap, &$0, &$1) }
    }

    /// Last match starting before `before`; wraps to the bottom when `wrap` is set.
    public static func findPrevious(_ m: Matcher, in s: TextSnapshot, before: Int, wrap: Bool) -> Range<Int>? {
        find(m) { lw_find_previous(m.raw, s.raw, cSize(before), wrap, &$0, &$1) }
    }

    private static func find(_ m: Matcher, _ call: (inout Int, inout Int) -> Int32) -> Range<Int>? {
        var a = 0, b = 0
        let rc = withExtendedLifetime(m) { call(&a, &b) }
        m.lastError = rc == LW_MATCH_ERROR ? CoreError.last(LW_STATUS_REGEX).message : nil
        return rc == LW_FOUND ? a..<b : nil
    }

    public struct FindAllResult: Sendable {
        public var ranges: [Range<Int>]
        public var total: Int
        public var error: String?
    }

    /// All matches in `range` (or the whole text). Stores up to `limit` ranges but counts all.
    public static func findAll(_ regex: Regex, in s: TextSnapshot, range: Range<Int>? = nil, limit: Int = 1_000_000,
                               cancel: CancelToken? = nil) -> FindAllResult {
        var ranges: [Range<Int>] = []
        var total = 0
        var failed = false
        let status = withExtendedLifetime((regex, s, cancel)) {
            withUnsafeMutablePointer(to: &ranges) { ctx in
                lw_find_all(regex.raw, s.raw, range != nil, cSize(range?.lowerBound ?? 0), cSize(range?.upperBound ?? 0),
                                cSize(limit), cancel?.raw, ctx, { ctx, p, n in
                    let out = ctx!.assumingMemoryBound(to: [Range<Int>].self)
                    out.pointee = UnsafeBufferPointer(start: p, count: n).map { $0.start..<$0.end }
                }, &total, &failed)
            }
        }
        if status != LW_STATUS_OK { return FindAllResult(ranges: [], total: 0, error: CoreError.last(status).message) }
        return FindAllResult(ranges: ranges, total: total, error: failed ? CoreError.last(LW_STATUS_REGEX).message : nil)
    }

    public struct ReplaceAllResult {
        public var table: PieceTable
        public var count: Int
    }

    /// Builds the replaced text. Returns nil if cancelled or nothing matched.
    public static func replaceAll(_ regex: Regex, template: ReplacementTemplate, in s: TextSnapshot,
                                  range: Range<Int>? = nil, cancel: CancelToken? = nil,
                                  progress: ((Double) -> Void)? = nil) throws -> ReplaceAllResult? {
        var out: OpaquePointer?
        var count = 0
        var report = progress
        var source = template.source
        let status = withExtendedLifetime((regex, s, cancel)) {
            source.withUTF8 { t in
                withUnsafeMutablePointer(to: &report) { ctx in
                    lw_replace_all(regex.raw, t.baseAddress, t.count, template.regex, s.raw, range != nil,
                                   cSize(range?.lowerBound ?? 0), cSize(range?.upperBound ?? 0), cancel?.raw, ctx,
                                   progress == nil ? nil : { ctx, f in
                                       ctx!.assumingMemoryBound(to: Optional<(Double) -> Void>.self).pointee?(f)
                                   }, &out, &count)
                }
            }
        }
        switch status {
        case LW_STATUS_OK:
            guard let out else { return nil }
            return ReplaceAllResult(table: PieceTable(raw: out), count: count)
        case LW_STATUS_REGEX:
            throw RegexError(message: CoreError.last(status).message, offset: 0)
        default:
            throw CoreError.last(status)
        }
    }
}
