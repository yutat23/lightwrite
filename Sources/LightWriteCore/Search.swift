import Foundation

/// A contiguous, immutable view of one document generation, used for regex search.
/// Unedited documents use the original mapping directly; edited ones are materialized once.
public final class TextSnapshot: @unchecked Sendable {
    public let base: UnsafePointer<UInt8>
    public let length: Int
    private let owner: AnyObject

    public init(_ table: PieceTable) {
        length = table.length
        if let span = table.singleSpan {
            owner = span.owner
            base = span.base
        } else if table.length == 0 {
            let b = ByteBuffer.appendable(capacity: 1)
            owner = b
            base = UnsafePointer(b.base)
        } else {
            let sink = OutputSink(capacityHint: table.length)
            table.forEachSpan(in: 0..<table.length) { sink.write($0); return true }
            let b = (try? sink.finish()) ?? ByteBuffer.copying(table.bytes(in: 0..<table.length))
            owner = b
            base = UnsafePointer(b.base)
        }
    }

    public func bytes(_ r: Range<Int>) -> UnsafeBufferPointer<UInt8> {
        UnsafeBufferPointer(start: base + r.lowerBound, count: r.count)
    }
}

/// Thread-safe cancellation flag.
public final class CancelToken: @unchecked Sendable {
    private let lock = NSLock()
    private var cancelled = false
    public init() {}
    public func cancel() { lock.lock(); cancelled = true; lock.unlock() }
    public var isCancelled: Bool { lock.lock(); defer { lock.unlock() }; return cancelled }
}

public enum TextSearch {
    /// First match starting at or after `from`; wraps to the top when `wrap` is set.
    public static func findNext(_ m: Matcher, in s: TextSnapshot, from: Int, wrap: Bool) -> Range<Int>? {
        if let r = m.match(s.base, length: s.length, from: from)?.range { return r }
        if wrap && from > 0 {
            return m.match(s.base, length: s.length, from: 0, startLimit: from)?.range
        }
        return nil
    }

    /// Last match starting before `before`; wraps to the bottom when `wrap` is set.
    public static func findPrevious(_ m: Matcher, in s: TextSnapshot, before: Int, wrap: Bool) -> Range<Int>? {
        if let r = lastMatch(m, in: s, range: 0..<before) { return r }
        if wrap && before < s.length { return lastMatch(m, in: s, range: before..<s.length) }
        return nil
    }

    /// Last match whose start lies in `range`, searching backwards in growing windows.
    static func lastMatch(_ m: Matcher, in s: TextSnapshot, range: Range<Int>) -> Range<Int>? {
        guard !range.isEmpty else { return nil }
        var window = 64 * 1024
        var hi = range.upperBound
        while true {
            var lo = max(range.lowerBound, hi - window)
            while lo > range.lowerBound && s.base[lo] & 0xC0 == 0x80 { lo -= 1 }
            var last: Range<Int>?
            m.forEachMatch(s.base, length: s.length, in: lo..<(hi - 1)) { match in
                if match.range.lowerBound < hi { last = match.range }
                return match.range.lowerBound < hi
            }
            if let last { return last }
            if lo <= range.lowerBound || m.lastError != nil { return nil }
            hi = lo + 1
            window *= 2
        }
    }

    public struct FindAllResult: Sendable {
        public var ranges: [Range<Int>]
        public var total: Int
        public var error: String?
    }

    /// All matches in `range` (or the whole text). Stores up to `limit` ranges but counts all.
    public static func findAll(_ regex: Regex, in s: TextSnapshot, range: Range<Int>? = nil, limit: Int = 1_000_000,
                               cancel: CancelToken? = nil) -> FindAllResult {
        let m = regex.makeMatcher()
        let r = range ?? 0..<s.length
        var out: [Range<Int>] = []
        var total = 0
        m.forEachMatch(s.base, length: s.length, in: r, shouldStop: { cancel?.isCancelled ?? false }) { match in
            if match.range.upperBound > r.upperBound { return false }
            total += 1
            if out.count < limit { out.append(match.range) }
            return true
        }
        return FindAllResult(ranges: out, total: total, error: m.lastError)
    }

    public struct ReplaceAllResult {
        public var buffer: ByteBuffer
        public var count: Int
    }

    /// Builds the replaced text into a new buffer. Returns nil if cancelled or nothing matched.
    public static func replaceAll(_ regex: Regex, template: ReplacementTemplate, in s: TextSnapshot,
                                  range: Range<Int>? = nil, cancel: CancelToken? = nil,
                                  progress: ((Double) -> Void)? = nil) throws -> ReplaceAllResult? {
        let m = regex.makeMatcher()
        let r = range ?? 0..<s.length
        let sink = OutputSink(capacityHint: s.length)
        var pos = 0
        var count = 0
        var scratch: [UInt8] = []
        var nextReport = 4 << 20
        m.forEachMatch(s.base, length: s.length, in: r, shouldStop: { cancel?.isCancelled ?? false }) { match in
            let mr = match.range
            if mr.upperBound > r.upperBound { return false }
            sink.write(s.bytes(pos..<mr.lowerBound))
            scratch.removeAll(keepingCapacity: true)
            template.expand(match, subject: s.base, names: regex.groupNames, into: &scratch)
            sink.write(scratch)
            pos = mr.upperBound
            count += 1
            if pos >= nextReport {
                progress?(Double(pos) / Double(max(1, s.length)))
                nextReport = pos + (4 << 20)
            }
            return true
        }
        if cancel?.isCancelled == true || count == 0 { return nil }
        if let e = m.lastError { throw RegexError(message: e, offset: 0) }
        sink.write(s.bytes(pos..<s.length))
        return ReplaceAllResult(buffer: try sink.finish(), count: count)
    }
}
