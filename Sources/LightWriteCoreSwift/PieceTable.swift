import Foundation

/// A span of a `ByteBuffer` with cached line-feed and UTF-16 counts.
public struct Piece {
    public let buffer: ByteBuffer
    public var start: Int
    public var length: Int
    public var lineFeeds: Int
    public var utf16: Int

    init(buffer: ByteBuffer, start: Int, length: Int) {
        self.buffer = buffer
        self.start = start
        self.length = length
        let r = start..<(start + length)
        self.lineFeeds = buffer.lineFeeds(in: r)
        self.utf16 = buffer.utf16Count(in: r)
    }

    init(buffer: ByteBuffer, start: Int, length: Int, lineFeeds: Int, utf16: Int) {
        self.buffer = buffer
        self.start = start
        self.length = length
        self.lineFeeds = lineFeeds
        self.utf16 = utf16
    }

    var range: Range<Int> { start..<(start + length) }
    var pointer: UnsafePointer<UInt8> { UnsafePointer(buffer.base + start) }

    /// Sub-piece `offset..<offset+len` (relative), computing counts from the cheaper side.
    func slice(_ offset: Int, _ len: Int) -> Piece {
        if len == length { return self }
        if len * 2 > length {
            // Count the removed part(s) instead.
            var lf = lineFeeds, u = utf16
            if offset > 0 {
                let r = start..<(start + offset)
                lf -= buffer.lineFeeds(in: r); u -= buffer.utf16Count(in: r)
            }
            let tail = length - offset - len
            if tail > 0 {
                let r = (start + offset + len)..<(start + length)
                lf -= buffer.lineFeeds(in: r); u -= buffer.utf16Count(in: r)
            }
            return Piece(buffer: buffer, start: start + offset, length: len, lineFeeds: lf, utf16: u)
        }
        return Piece(buffer: buffer, start: start + offset, length: len)
    }
}

/// Append-only storage for inserted text. Shared by all snapshots of one document.
public final class AddStore: @unchecked Sendable {
    static let chunkSize = 1 << 20
    private var chunk: ByteBuffer?

    public init() {}

    func store(_ bytes: UnsafeRawBufferPointer) -> Piece {
        let n = bytes.count
        let lf = TextScan.countByte(10, bytes.baseAddress!.assumingMemoryBound(to: UInt8.self), n)
        let u = TextScan.countUTF16(bytes.baseAddress!.assumingMemoryBound(to: UInt8.self), n)
        if n > AddStore.chunkSize / 4 {
            let b = ByteBuffer.copying(bytes)
            return Piece(buffer: b, start: 0, length: n, lineFeeds: lf, utf16: u)
        }
        if chunk == nil || chunk!.remaining < n {
            chunk = ByteBuffer.appendable(capacity: AddStore.chunkSize)
        }
        let start = chunk!.append(bytes)
        return Piece(buffer: chunk!, start: start, length: n, lineFeeds: lf, utf16: u)
    }

    /// True if `piece` ends exactly at the write head of the current chunk (so it can be extended).
    func isTail(_ piece: Piece) -> Bool {
        guard let c = chunk else { return false }
        return piece.buffer === c && piece.start + piece.length == c.count
    }
}

struct Leaf {
    var pieces: [Piece]
    var bytes = 0
    var lineFeeds = 0
    var utf16 = 0

    init(_ pieces: [Piece]) {
        self.pieces = pieces
        recount()
    }

    mutating func recount() {
        bytes = 0; lineFeeds = 0; utf16 = 0
        for p in pieces { bytes += p.length; lineFeeds += p.lineFeeds; utf16 += p.utf16 }
    }
}

/// Text as a sequence of pieces in a two-level chunked array. A value type: copies are O(leaves)
/// snapshots that share piece storage, used for undo and background work.
public struct PieceTable {
    var leaves: [Leaf] = []
    public private(set) var length = 0
    public private(set) var lineFeeds = 0
    public private(set) var utf16Length = 0

    static let maxLeaf = 128

    public init() {}

    public init(buffer: ByteBuffer) {
        if buffer.count > 0 {
            leaves = [Leaf([Piece(buffer: buffer, start: 0, length: buffer.count)])]
        }
        recount()
    }

    public init(buffer: ByteBuffer, range: Range<Int>) {
        if !range.isEmpty {
            leaves = [Leaf([Piece(buffer: buffer, start: range.lowerBound, length: range.count)])]
        }
        recount()
    }

    public init(string: String) {
        let b = ByteBuffer.copying(Array(string.utf8))
        self.init(buffer: b)
    }

    public var lineCount: Int { lineFeeds + 1 }
    public var isEmpty: Bool { length == 0 }

    /// The single piece covering the whole text, if the text is one contiguous span.
    public var singlePiece: (buffer: ByteBuffer, start: Int)? {
        guard leaves.count == 1, leaves[0].pieces.count == 1 else { return nil }
        let p = leaves[0].pieces[0]
        return (p.buffer, p.start)
    }

    public var pieceCount: Int { leaves.reduce(0) { $0 + $1.pieces.count } }

    private mutating func recount() {
        length = 0; lineFeeds = 0; utf16Length = 0
        for l in leaves { length += l.bytes; lineFeeds += l.lineFeeds; utf16Length += l.utf16 }
    }

    // MARK: Location

    /// (leaf, piece, offset in piece). For `offset == length` returns the end position of the last leaf.
    private func locate(_ offset: Int) -> (leaf: Int, piece: Int, inner: Int) {
        var pos = 0
        for li in leaves.indices {
            let l = leaves[li]
            if offset < pos + l.bytes {
                var p = pos
                for pi in l.pieces.indices {
                    let len = l.pieces[pi].length
                    if offset < p + len { return (li, pi, offset - p) }
                    p += len
                }
            }
            pos += l.bytes
        }
        let last = leaves.count - 1
        return (last, last >= 0 ? leaves[last].pieces.count : 0, 0)
    }

    // MARK: Editing

    public mutating func insert(_ bytes: UnsafeRawBufferPointer, at offset: Int, store: AddStore) {
        precondition(offset >= 0 && offset <= length)
        guard bytes.count > 0 else { return }
        let n = bytes.count
        if leaves.isEmpty {
            leaves = [Leaf([store.store(bytes)])]
            recount()
            return
        }
        var (li, pi, inner) = locate(offset)
        if inner == 0 {
            // Insertion between pieces: try to extend the preceding piece in place.
            var pli = li, ppi = pi - 1
            if ppi < 0 && li > 0 { pli = li - 1; ppi = leaves[pli].pieces.count - 1 }
            if ppi >= 0, store.isTail(leaves[pli].pieces[ppi]) && n <= AddStore.chunkSize / 4 {
                let prev = leaves[pli].pieces[ppi]
                let piece = store.store(bytes)
                if piece.buffer === prev.buffer && piece.start == prev.start + prev.length {
                    leaves[pli].pieces[ppi].length += n
                    leaves[pli].pieces[ppi].lineFeeds += piece.lineFeeds
                    leaves[pli].pieces[ppi].utf16 += piece.utf16
                    leaves[pli].recount()
                    recount()
                    return
                }
                leaves[li].pieces.insert(piece, at: pi)
            } else {
                leaves[li].pieces.insert(store.store(bytes), at: pi)
            }
        } else {
            let old = leaves[li].pieces[pi]
            let left = old.slice(0, inner)
            let right = Piece(buffer: old.buffer, start: old.start + inner, length: old.length - inner,
                              lineFeeds: old.lineFeeds - left.lineFeeds, utf16: old.utf16 - left.utf16)
            let piece = store.store(bytes)
            leaves[li].pieces.replaceSubrange(pi...pi, with: [left, piece, right])
        }
        leaves[li].recount()
        splitIfNeeded(li)
        recount()
    }

    public mutating func insert(_ string: String, at offset: Int, store: AddStore) {
        var s = string
        s.withUTF8 { insert(UnsafeRawBufferPointer($0), at: offset, store: store) }
    }

    /// Inserts an existing piece list (used when restoring copied spans without copying bytes).
    mutating func insert(pieces: [Piece], at offset: Int) {
        guard !pieces.isEmpty else { return }
        if leaves.isEmpty {
            leaves = [Leaf(pieces)]
            splitIfNeeded(0)
            recount()
            return
        }
        let (li, pi, inner) = locate(offset)
        if inner == 0 {
            leaves[li].pieces.insert(contentsOf: pieces, at: pi)
        } else {
            let old = leaves[li].pieces[pi]
            let left = old.slice(0, inner)
            let right = Piece(buffer: old.buffer, start: old.start + inner, length: old.length - inner,
                              lineFeeds: old.lineFeeds - left.lineFeeds, utf16: old.utf16 - left.utf16)
            leaves[li].pieces.replaceSubrange(pi...pi, with: [left] + pieces + [right])
        }
        leaves[li].recount()
        splitIfNeeded(li)
        recount()
    }

    private mutating func splitIfNeeded(_ li: Int) {
        guard leaves[li].pieces.count > PieceTable.maxLeaf else { return }
        let all = leaves[li].pieces
        var chunks: [Leaf] = []
        let half = PieceTable.maxLeaf / 2
        var i = 0
        while i < all.count {
            chunks.append(Leaf(Array(all[i..<min(i + half, all.count)])))
            i += half
        }
        leaves.replaceSubrange(li...li, with: chunks)
    }

    public mutating func delete(_ r: Range<Int>) {
        precondition(r.lowerBound >= 0 && r.upperBound <= length)
        guard !r.isEmpty else { return }
        var pos = 0
        var li = 0
        while li < leaves.count && pos < r.upperBound {
            let leafLen = leaves[li].bytes
            if pos + leafLen <= r.lowerBound { pos += leafLen; li += 1; continue }
            var kept: [Piece] = []
            kept.reserveCapacity(leaves[li].pieces.count + 1)
            var p = pos
            for piece in leaves[li].pieces {
                let ps = p, pe = p + piece.length
                p = pe
                if pe <= r.lowerBound || ps >= r.upperBound { kept.append(piece); continue }
                if ps < r.lowerBound { kept.append(piece.slice(0, r.lowerBound - ps)) }
                if pe > r.upperBound { kept.append(piece.slice(r.upperBound - ps, pe - r.upperBound)) }
            }
            pos += leafLen
            if kept.isEmpty {
                leaves.remove(at: li)
            } else {
                leaves[li] = Leaf(kept)
                li += 1
            }
        }
        mergeSmallLeaves()
        recount()
    }

    public mutating func replace(_ r: Range<Int>, with string: String, store: AddStore) {
        delete(r)
        insert(string, at: r.lowerBound, store: store)
    }

    private mutating func mergeSmallLeaves() {
        guard leaves.count > 1 else { return }
        var i = 0
        while i + 1 < leaves.count {
            if leaves[i].pieces.count + leaves[i + 1].pieces.count <= PieceTable.maxLeaf / 2 {
                let merged = Leaf(leaves[i].pieces + leaves[i + 1].pieces)
                leaves.replaceSubrange(i...(i + 1), with: [merged])
            } else {
                i += 1
            }
        }
    }

    /// Pieces covering `r` (sliced at the edges).
    func pieces(in r: Range<Int>) -> [Piece] {
        var out: [Piece] = []
        var pos = 0
        for l in leaves {
            if pos + l.bytes <= r.lowerBound { pos += l.bytes; continue }
            if pos >= r.upperBound { break }
            for piece in l.pieces {
                let ps = pos, pe = pos + piece.length
                pos = pe
                if pe <= r.lowerBound { continue }
                if ps >= r.upperBound { break }
                let a = max(ps, r.lowerBound), b = min(pe, r.upperBound)
                out.append(piece.slice(a - ps, b - a))
            }
        }
        return out
    }

    // MARK: Reading

    /// Calls `body` with contiguous spans covering `r`, in order. Return false to stop.
    public func forEachSpan(in r: Range<Int>, _ body: (UnsafeBufferPointer<UInt8>) -> Bool) {
        guard !r.isEmpty else { return }
        var pos = 0
        for l in leaves {
            if pos + l.bytes <= r.lowerBound { pos += l.bytes; continue }
            if pos >= r.upperBound { return }
            for piece in l.pieces {
                let ps = pos, pe = pos + piece.length
                pos = pe
                if pe <= r.lowerBound { continue }
                if ps >= r.upperBound { return }
                let a = max(ps, r.lowerBound), b = min(pe, r.upperBound)
                if !body(UnsafeBufferPointer(start: piece.pointer + (a - ps), count: b - a)) { return }
            }
        }
    }

    public func bytes(in r: Range<Int>) -> [UInt8] {
        var out = [UInt8]()
        out.reserveCapacity(r.count)
        forEachSpan(in: r) { out.append(contentsOf: $0); return true }
        return out
    }

    public func string(in r: Range<Int>) -> String {
        String(decoding: bytes(in: r), as: UTF8.self)
    }

    public var string: String { string(in: 0..<length) }

    public func byte(at offset: Int) -> UInt8 {
        var b: UInt8 = 0
        forEachSpan(in: offset..<(offset + 1)) { b = $0[0]; return false }
        return b
    }

    // MARK: Lines

    /// Offset of the `n`-th (0-based) line feed.
    public func positionOfLineFeed(_ n: Int) -> Int {
        precondition(n < lineFeeds)
        var remaining = n
        var pos = 0
        for l in leaves {
            if remaining >= l.lineFeeds { remaining -= l.lineFeeds; pos += l.bytes; continue }
            for piece in l.pieces {
                if remaining >= piece.lineFeeds { remaining -= piece.lineFeeds; pos += piece.length; continue }
                return pos + piece.buffer.positionOfLineFeed(remaining, in: piece.range) - piece.start
            }
        }
        fatalError("line feed out of range")
    }

    /// Byte offset where 0-based `line` starts.
    public func lineStart(_ line: Int) -> Int {
        if line <= 0 { return 0 }
        if line > lineFeeds { return length }
        return positionOfLineFeed(line - 1) + 1
    }

    /// Byte offset of the end of `line` (excluding the LF).
    public func lineEnd(_ line: Int) -> Int {
        if line >= lineFeeds { return length }
        return positionOfLineFeed(line)
    }

    public func lineRange(_ line: Int) -> Range<Int> { lineStart(line)..<lineEnd(line) }

    /// 0-based line containing `offset`.
    public func line(at offset: Int) -> Int {
        var lines = 0
        var pos = 0
        for l in leaves {
            if offset >= pos + l.bytes { lines += l.lineFeeds; pos += l.bytes; continue }
            for piece in l.pieces {
                if offset >= pos + piece.length { lines += piece.lineFeeds; pos += piece.length; continue }
                return lines + piece.buffer.lineFeeds(in: piece.start..<(piece.start + offset - pos))
            }
        }
        return lineFeeds
    }

    // MARK: UTF-16 coordinates

    public func utf16Offset(at offset: Int) -> Int {
        var units = 0
        var pos = 0
        for l in leaves {
            if offset >= pos + l.bytes { units += l.utf16; pos += l.bytes; continue }
            for piece in l.pieces {
                if offset >= pos + piece.length { units += piece.utf16; pos += piece.length; continue }
                return units + piece.buffer.utf16Count(in: piece.start..<(piece.start + offset - pos))
            }
        }
        return utf16Length
    }

    public func offset(atUTF16 units: Int) -> Int {
        if units <= 0 { return 0 }
        var remaining = units
        var pos = 0
        for l in leaves {
            if remaining >= l.utf16 { remaining -= l.utf16; pos += l.bytes; continue }
            for piece in l.pieces {
                if remaining >= piece.utf16 { remaining -= piece.utf16; pos += piece.length; continue }
                return pos + piece.buffer.position(afterUTF16: remaining, in: piece.range) - piece.start
            }
        }
        return length
    }
}
