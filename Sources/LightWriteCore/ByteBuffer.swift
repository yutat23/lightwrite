import Foundation

/// Byte storage referenced by pieces. Contents in `0..<count` never change once written,
/// so pieces (and snapshots / undo records holding them) stay valid for the buffer's lifetime.
public final class ByteBuffer: @unchecked Sendable {
    public let base: UnsafeMutablePointer<UInt8>
    public let capacity: Int
    /// Bytes written so far. Grows only for append-only add chunks.
    public private(set) var count: Int

    private enum Ownership { case malloc, mapped(Int) }
    private let ownership: Ownership

    // Block index: prefix sums of LF / UTF-16 counts per block. Present only for large sealed buffers.
    static let blockShift = 16
    static let blockSize = 1 << blockShift
    private var lfPrefix: [Int] = []
    private var u16Prefix: [Int] = []
    public var hasIndex: Bool { !lfPrefix.isEmpty }

    /// Buffers at least this large get a block index when sealed.
    static let indexThreshold = 256 * 1024

    private init(base: UnsafeMutablePointer<UInt8>, capacity: Int, count: Int, ownership: Ownership) {
        self.base = base
        self.capacity = capacity
        self.count = count
        self.ownership = ownership
    }

    deinit {
        switch ownership {
        case .malloc: free(base)
        case .mapped(let len): munmap(base, len)
        }
    }

    /// Empty append-only buffer.
    static func appendable(capacity: Int) -> ByteBuffer {
        let p = malloc(max(capacity, 1))!.assumingMemoryBound(to: UInt8.self)
        return ByteBuffer(base: p, capacity: capacity, count: 0, ownership: .malloc)
    }

    /// Takes ownership of a malloc'd block.
    public static func adopting(_ p: UnsafeMutablePointer<UInt8>, count: Int) -> ByteBuffer {
        let b = ByteBuffer(base: p, capacity: count, count: count, ownership: .malloc)
        b.buildIndexIfLarge()
        return b
    }

    public static func copying(_ bytes: UnsafeRawBufferPointer) -> ByteBuffer {
        let p = malloc(max(bytes.count, 1))!.assumingMemoryBound(to: UInt8.self)
        if bytes.count > 0 { memcpy(p, bytes.baseAddress!, bytes.count) }
        return adopting(p, count: bytes.count)
    }

    public static func copying(_ bytes: [UInt8]) -> ByteBuffer {
        bytes.withUnsafeBytes { copying($0) }
    }

    /// Maps a whole file read-only. The caller may unlink the file afterwards.
    public static func mapping(fd: Int32, length: Int) throws -> ByteBuffer {
        if length == 0 { return appendable(capacity: 0) }
        let p = mmap(nil, length, PROT_READ, MAP_PRIVATE, fd, 0)
        guard let p, p != MAP_FAILED else { throw POSIXError(.init(rawValue: errno) ?? .EIO) }
        madvise(p, length, MADV_SEQUENTIAL)
        return ByteBuffer(base: p.assumingMemoryBound(to: UInt8.self), capacity: length, count: length, ownership: .mapped(length))
    }

    // MARK: Append (add chunks only)

    var remaining: Int { capacity - count }

    func append(_ bytes: UnsafeRawBufferPointer) -> Int {
        precondition(bytes.count <= remaining)
        let start = count
        memcpy(base + start, bytes.baseAddress!, bytes.count)
        count += bytes.count
        return start
    }

    // MARK: Index

    struct IndexInfo {
        var validUTF8: Bool
        var crCount: Int
    }

    func buildIndexIfLarge() {
        if count >= ByteBuffer.indexThreshold && !hasIndex { _ = buildIndex(validate: false) }
    }

    /// Scans the whole buffer in parallel, building the block index; optionally validates UTF-8 and counts CRs.
    @discardableResult
    func buildIndex(validate: Bool) -> IndexInfo {
        let blocks = (count + ByteBuffer.blockSize - 1) >> ByteBuffer.blockShift
        var lf = [Int](repeating: 0, count: blocks)
        var u16 = [Int](repeating: 0, count: blocks)
        var valid = [Bool](repeating: true, count: blocks)
        var cr = [Int](repeating: 0, count: blocks)
        let base = UnsafePointer(self.base)
        let count = self.count
        lf.withUnsafeMutableBufferPointer { lfp in
            u16.withUnsafeMutableBufferPointer { up in
                valid.withUnsafeMutableBufferPointer { vp in
                    cr.withUnsafeMutableBufferPointer { cp in
                        DispatchQueue.concurrentPerform(iterations: blocks) { i in
                            let s = i << ByteBuffer.blockShift
                            let n = min(ByteBuffer.blockSize, count - s)
                            lfp[i] = TextScan.countByte(10, base + s, n)
                            up[i] = TextScan.countUTF16(base + s, n)
                            if validate {
                                cp[i] = TextScan.countByte(13, base + s, n)
                                vp[i] = TextScan.validateUTF8Block(base, count: count, start: s, end: s + n)
                            }
                        }
                    }
                }
            }
        }
        var lp = [Int](repeating: 0, count: blocks + 1)
        var upx = [Int](repeating: 0, count: blocks + 1)
        for i in 0..<blocks {
            lp[i + 1] = lp[i] + lf[i]
            upx[i + 1] = upx[i] + u16[i]
        }
        lfPrefix = lp
        u16Prefix = upx
        return IndexInfo(validUTF8: !valid.contains(false), crCount: cr.reduce(0, +))
    }

    // MARK: Rank / select

    /// Number of LFs in `0..<pos` (indexed buffers only).
    private func lfBefore(_ pos: Int) -> Int {
        let b = pos >> ByteBuffer.blockShift
        let s = b << ByteBuffer.blockShift
        return lfPrefix[b] + TextScan.countByte(10, base + s, pos - s)
    }

    private func u16Before(_ pos: Int) -> Int {
        let b = pos >> ByteBuffer.blockShift
        let s = b << ByteBuffer.blockShift
        return u16Prefix[b] + TextScan.countUTF16(base + s, pos - s)
    }

    func lineFeeds(in r: Range<Int>) -> Int {
        if !hasIndex || r.count < 2 * ByteBuffer.blockSize { return TextScan.countByte(10, base + r.lowerBound, r.count) }
        return lfBefore(r.upperBound) - lfBefore(r.lowerBound)
    }

    func utf16Count(in r: Range<Int>) -> Int {
        if !hasIndex || r.count < 2 * ByteBuffer.blockSize { return TextScan.countUTF16(base + r.lowerBound, r.count) }
        return u16Before(r.upperBound) - u16Before(r.lowerBound)
    }

    /// Absolute position of the `n`-th (0-based) LF inside `r`. Caller guarantees it exists.
    func positionOfLineFeed(_ n: Int, in r: Range<Int>) -> Int {
        if !hasIndex || r.count < 2 * ByteBuffer.blockSize {
            return r.lowerBound + TextScan.positionOfNthByte(10, n, base + r.lowerBound, r.count)
        }
        let target = lfBefore(r.lowerBound) + n  // global 0-based LF ordinal
        // Find the block whose prefix range contains target.
        var lo = 0, hi = lfPrefix.count - 1
        while lo + 1 < hi {
            let mid = (lo + hi) / 2
            if lfPrefix[mid] <= target { lo = mid } else { hi = mid }
        }
        let s = lo << ByteBuffer.blockShift
        let n = min(ByteBuffer.blockSize, count - s)
        return s + TextScan.positionOfNthByte(10, target - lfPrefix[lo], base + s, n)
    }

    /// Byte offset (absolute) inside `r` reached after `units` UTF-16 code units from `r.lowerBound`.
    func position(afterUTF16 units: Int, in r: Range<Int>) -> Int {
        if !hasIndex || r.count < 2 * ByteBuffer.blockSize {
            return r.lowerBound + TextScan.byteOffset(afterUTF16: units, base + r.lowerBound, r.count)
        }
        let target = u16Before(r.lowerBound) + units
        var lo = 0, hi = u16Prefix.count - 1
        while lo + 1 < hi {
            let mid = (lo + hi) / 2
            if u16Prefix[mid] <= target { lo = mid } else { hi = mid }
        }
        let s = max(lo << ByteBuffer.blockShift, r.lowerBound)
        let before = u16Before(s)
        return s + TextScan.byteOffset(afterUTF16: target - before, base + s, r.upperBound - s)
    }
}

/// Hot byte-scanning primitives (SWAR, 8 bytes at a time).
public enum TextScan {
    @inline(__always) static func load64(_ p: UnsafePointer<UInt8>) -> UInt64 {
        UnsafeRawPointer(p).loadUnaligned(as: UInt64.self)
    }

    static let ones: UInt64 = 0x0101_0101_0101_0101
    static let highs: UInt64 = 0x8080_8080_8080_8080
    static let lows: UInt64 = 0x7F7F_7F7F_7F7F_7F7F

    /// Mask with the high bit set in each byte equal to zero.
    @inline(__always) static func zeroBytes(_ x: UInt64) -> UInt64 {
        let t = (x & lows) &+ lows
        return ~(t | x | lows)
    }

    public static func countByte(_ byte: UInt8, _ p: UnsafePointer<UInt8>, _ n: Int) -> Int {
        var i = 0, c = 0
        let pattern = ones &* UInt64(byte)
        while i + 8 <= n {
            c += zeroBytes(load64(p + i) ^ pattern).nonzeroBitCount
            i += 8
        }
        while i < n { if p[i] == byte { c += 1 }; i += 1 }
        return c
    }

    /// UTF-16 code units encoded by valid UTF-8 bytes: every non-continuation byte is one unit,
    /// 4-byte lead bytes add a second (surrogate) unit.
    public static func countUTF16(_ p: UnsafePointer<UInt8>, _ n: Int) -> Int {
        var i = 0, c = 0
        while i + 8 <= n {
            let w = load64(p + i)
            if w & highs == 0 { c += 8 } else {
                let cont = w & ~(w << 1) & highs
                let four = w & (w << 1) & (w << 2) & (w << 3) & highs
                c += 8 - cont.nonzeroBitCount + four.nonzeroBitCount
            }
            i += 8
        }
        while i < n {
            let b = p[i]
            if b & 0xC0 != 0x80 { c += 1 }
            if b >= 0xF0 { c += 1 }
            i += 1
        }
        return c
    }

    /// Offset of the `nth` (0-based) occurrence of `byte`, or `n` if absent.
    public static func positionOfNthByte(_ byte: UInt8, _ nth: Int, _ p: UnsafePointer<UInt8>, _ n: Int) -> Int {
        var remaining = nth
        var i = 0
        let pattern = ones &* UInt64(byte)
        while i + 8 <= n {
            let k = zeroBytes(load64(p + i) ^ pattern).nonzeroBitCount
            if k > remaining { break }
            remaining -= k
            i += 8
        }
        while i < n {
            if p[i] == byte {
                if remaining == 0 { return i }
                remaining -= 1
            }
            i += 1
        }
        return n
    }

    /// Byte offset after consuming `units` UTF-16 units (stops at a character boundary).
    public static func byteOffset(afterUTF16 units: Int, _ p: UnsafePointer<UInt8>, _ n: Int) -> Int {
        var u = 0, i = 0
        while i < n && u < units {
            let b = p[i]
            if b & 0xC0 == 0x80 { i += 1; continue }  // continuation bytes carry no units
            let len = b < 0x80 ? 1 : b < 0xE0 ? 2 : b < 0xF0 ? 3 : 4
            let w = b >= 0xF0 ? 2 : 1
            if u + w > units { break }
            u += w
            i += len
        }
        while i < n && p[i] & 0xC0 == 0x80 { i += 1 }
        return min(i, n)
    }

    /// Validates the UTF-8 sequences starting in `start..<end`; a sequence may run past `end` (up to `count`).
    static func validateUTF8Block(_ p: UnsafePointer<UInt8>, count: Int, start: Int, end: Int) -> Bool {
        var i = start
        // Skip continuation bytes belonging to a sequence started in the previous block.
        if start > 0 {
            var k = 0
            while i < end && p[i] & 0xC0 == 0x80 && k < 3 { i += 1; k += 1 }
        }
        while i < end {
            if i + 8 <= end && load64(p + i) & highs == 0 { i += 8; continue }
            let b = p[i]
            if b < 0x80 { i += 1; continue }
            let len: Int
            if b >= 0xC2 && b <= 0xDF { len = 2 }
            else if b >= 0xE0 && b <= 0xEF { len = 3 }
            else if b >= 0xF0 && b <= 0xF4 { len = 4 }
            else { return false }
            if i + len > count { return false }
            for k in 1..<len where p[i + k] & 0xC0 != 0x80 { return false }
            let b1 = p[i + 1]
            if b == 0xE0 && b1 < 0xA0 { return false }
            if b == 0xED && b1 > 0x9F { return false }
            if b == 0xF0 && b1 < 0x90 { return false }
            if b == 0xF4 && b1 > 0x8F { return false }
            i += len
        }
        return true
    }

    /// Validates a sample; a truncated sequence at the very end is accepted.
    public static func isValidUTF8Sample(_ p: UnsafePointer<UInt8>, _ n: Int) -> Bool {
        var end = n
        // Trim a possibly truncated trailing sequence.
        var k = n - 1, back = 0
        while k >= 0 && back < 3 && p[k] & 0xC0 == 0x80 { k -= 1; back += 1 }
        if k >= 0 && p[k] >= 0xC0 {
            let b = p[k]
            let len = b < 0xE0 ? 2 : b < 0xF0 ? 3 : 4
            if k + len > n { end = k }
        }
        return validateUTF8Block(p, count: end, start: 0, end: end)
    }
}
