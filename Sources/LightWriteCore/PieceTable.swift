import CLightWriteFFI
import Foundation

/// Immutable document text, held by the Rust core. A value: copies share the text, and a table
/// taken from a model keeps its contents after later edits.
public struct PieceTable: @unchecked Sendable {
    let box: TableBox
    public let length: Int
    public let lineFeeds: Int
    public let utf16Length: Int

    init(box: TableBox) {
        self.box = box
        let info = lw_table_info(box.raw)
        length = info.length
        lineFeeds = info.line_feeds
        utf16Length = info.utf16_length
    }

    init(raw: OpaquePointer?) {
        guard let raw else { fatalError("Rust core: \(CoreError.last(LW_STATUS_PANIC).message)") }
        self.init(box: TableBox(raw))
    }

    public init() { self.init(raw: lw_table_new_empty()) }

    /// A table holding a copy of `bytes` (UTF-8).
    public init(bytes: UnsafeRawBufferPointer) {
        var raw: OpaquePointer?
        let status = lw_table_from_bytes(bytes.baseAddress?.assumingMemoryBound(to: UInt8.self), bytes.count, &raw)
        precondition(status == LW_STATUS_OK, CoreError.last(status).message)
        self.init(raw: raw)
    }

    public init(buffer: ByteBuffer) {
        self.init(bytes: UnsafeRawBufferPointer(start: buffer.base, count: buffer.count))
    }

    public init(buffer: ByteBuffer, range: Range<Int>) {
        self.init(bytes: UnsafeRawBufferPointer(start: buffer.base + range.lowerBound, count: range.count))
    }

    public init(string: String) {
        var s = string
        self = s.withUTF8 { PieceTable(bytes: UnsafeRawBufferPointer($0)) }
    }

    public var lineCount: Int { lineFeeds + 1 }
    public var isEmpty: Bool { length == 0 }

    /// Calls `body` with the table handle, keeping the table alive meanwhile.
    @inline(__always)
    func withRaw<R>(_ body: (OpaquePointer) -> R) -> R {
        withExtendedLifetime(box) { body(box.raw) }
    }

    /// The whole text as one contiguous span, if it is one: valid while `owner` lives.
    var singleSpan: (base: UnsafePointer<UInt8>, owner: AnyObject)? {
        var p: UnsafePointer<UInt8>?
        var n = 0
        guard withRaw({ lw_table_single_span($0, &p, &n) }), let p else { return nil }
        return (p, box)
    }

    // MARK: Reading

    /// Calls `body` with contiguous spans covering `r`, in order. Return false to stop.
    public func forEachSpan(in r: Range<Int>, _ body: (UnsafeBufferPointer<UInt8>) -> Bool) {
        guard !r.isEmpty else { return }
        withoutActuallyEscaping(body) { body in
            var f = body
            withUnsafeMutablePointer(to: &f) { ctx in
                _ = withRaw { raw in
                    lw_table_for_each_span(raw, cSize(r.lowerBound), cSize(r.upperBound), ctx) { ctx, bytes, len in
                        let f = ctx!.assumingMemoryBound(to: ((UnsafeBufferPointer<UInt8>) -> Bool).self).pointee
                        return f(UnsafeBufferPointer(start: bytes, count: len))
                    }
                }
            }
        }
    }

    /// Bytes in `r` (clamped to the text).
    public func bytes(in r: Range<Int>) -> [UInt8] {
        let n = max(0, min(r.upperBound, length) - max(0, r.lowerBound))
        return [UInt8](unsafeUninitializedCapacity: n) { buf, count in
            count = withRaw { lw_table_copy($0, cSize(r.lowerBound), cSize(r.upperBound), buf.baseAddress, n) }
        }
    }

    /// Text in `r` (clamped); invalid UTF-8 becomes U+FFFD.
    public func string(in r: Range<Int>) -> String {
        let n = max(0, min(r.upperBound, length) - max(0, r.lowerBound))
        if n == 0 { return "" }
        return String(unsafeUninitializedCapacity: n) { buf in
            withRaw { lw_table_copy($0, cSize(r.lowerBound), cSize(r.upperBound), buf.baseAddress, n) }
        }
    }

    public var string: String { string(in: 0..<length) }

    /// The byte at `offset`, or 0 outside the text.
    public func byte(at offset: Int) -> UInt8 {
        offset < 0 ? 0 : withRaw { lw_table_byte_at($0, offset) }
    }

    // MARK: Lines

    /// Byte offset where 0-based `line` starts.
    public func lineStart(_ line: Int) -> Int {
        line <= 0 ? 0 : withRaw { lw_table_line_start($0, line) }
    }

    /// Byte offset of the end of `line` (excluding the LF).
    public func lineEnd(_ line: Int) -> Int {
        withRaw { lw_table_line_end($0, cSize(line)) }
    }

    public func lineRange(_ line: Int) -> Range<Int> {
        var s = 0, e = 0
        withRaw { lw_table_line_range($0, cSize(line), &s, &e) }
        return s..<e
    }

    /// 0-based line containing `offset`.
    public func line(at offset: Int) -> Int {
        withRaw { lw_table_line_at($0, cSize(offset)) }
    }

    // MARK: UTF-16 coordinates

    public func utf16Offset(at offset: Int) -> Int {
        withRaw { lw_table_utf16_offset_at($0, cSize(offset)) }
    }

    public func offset(atUTF16 units: Int) -> Int {
        withRaw { lw_table_offset_at_utf16($0, cSize(units)) }
    }
}
