import Foundation
@testable import LightWriteCoreSwift

/// Reference implementation helpers over a plain byte array.
private func refLineStarts(_ b: [UInt8]) -> [Int] {
    var starts = [0]
    for (i, c) in b.enumerated() where c == 10 { starts.append(i + 1) }
    return starts
}

private func refUTF16(_ b: ArraySlice<UInt8>) -> Int {
    String(decoding: Array(b), as: UTF8.self).utf16.count
}

private func verify(_ t: PieceTable, _ ref: [UInt8], _ ctx: String) {
    checkEqual(t.length, ref.count, "length \(ctx)")
    checkEqual(t.bytes(in: 0..<t.length), ref, "content \(ctx)")
    let starts = refLineStarts(ref)
    checkEqual(t.lineCount, starts.count, "lineCount \(ctx)")
    checkEqual(t.utf16Length, refUTF16(ref[...]), "utf16 \(ctx)")
    // Sample some lines and offsets.
    let probes = Set([0, starts.count / 2, starts.count - 1, min(3, starts.count - 1)])
    for line in probes {
        checkEqual(t.lineStart(line), starts[line], "lineStart(\(line)) \(ctx)")
        checkEqual(t.line(at: starts[line]), line, "line(at:) \(ctx)")
    }
    // Character boundary offsets for UTF-16 round trip.
    var boundaries: [Int] = []
    var i = 0
    while i <= ref.count {
        boundaries.append(i)
        if i == ref.count { break }
        let c = ref[i]
        i += c < 0x80 ? 1 : c < 0xE0 ? 2 : c < 0xF0 ? 3 : 4
    }
    for off in boundaries.enumerated().filter({ $0.offset % max(1, boundaries.count / 7) == 0 }).map(\.element) + [ref.count] {
        let u = t.utf16Offset(at: off)
        checkEqual(u, refUTF16(ref[0..<off]), "utf16Offset(\(off)) \(ctx)")
        checkEqual(t.offset(atUTF16: u), off, "offset(atUTF16:) \(ctx)")
    }
}

func bufferTests() {
    run("TextScan counts") {
        let s = Array("a\nb😀\nあい\n".utf8)
        s.withUnsafeBufferPointer { p in
            checkEqual(TextScan.countByte(10, p.baseAddress!, p.count), 3)
            checkEqual(TextScan.countUTF16(p.baseAddress!, p.count), "a\nb😀\nあい\n".utf16.count)
            checkEqual(TextScan.positionOfNthByte(10, 1, p.baseAddress!, p.count), 7)
        }
        let long = Array(String(repeating: "x😀\nあ", count: 1000).utf8)
        long.withUnsafeBufferPointer { p in
            checkEqual(TextScan.countUTF16(p.baseAddress!, p.count), String(repeating: "x😀\nあ", count: 1000).utf16.count)
            checkEqual(TextScan.countByte(10, p.baseAddress!, p.count), 1000)
        }
    }

    run("PieceTable basic edits") {
        let store = AddStore()
        var t = PieceTable(string: "hello\nworld")
        t.insert(", ", at: 5, store: store)
        checkEqual(t.string, "hello, \nworld")
        t.insert("!", at: t.length, store: store)
        t.insert("?", at: t.length, store: store)
        checkEqual(t.string, "hello, \nworld!?")
        checkEqual(t.pieceCount, 4, "typing at end extends the tail piece")
        t.delete(5..<7)
        checkEqual(t.string, "hello\nworld!?")
        checkEqual(t.lineCount, 2)
        checkEqual(t.lineRange(1), 6..<13)
        t.delete(0..<t.length)
        checkEqual(t.length, 0)
        checkEqual(t.lineCount, 1)
        t.insert("x", at: 0, store: store)
        checkEqual(t.string, "x")
    }

    run("PieceTable random edits vs reference") {
        var rng = SplitMix(state: 42)
        let alphabet: [String] = ["a", "b", "\n", "あ", "😀", "é", " ", "漢字", "\n\n"]
        let store = AddStore()
        var t = PieceTable(string: "start\n")
        var ref = Array("start\n".utf8)
        for step in 0..<3000 {
            if ref.isEmpty || rng.next() % 3 != 0 {
                var s = ""
                for _ in 0..<(1 + Int(rng.next() % 5)) { s += alphabet[Int(rng.next() % UInt64(alphabet.count))] }
                let at = charBoundary(ref, Int(rng.next() % UInt64(ref.count + 1)))
                t.insert(s, at: at, store: store)
                ref.insert(contentsOf: Array(s.utf8), at: at)
            } else {
                let a = charBoundary(ref, Int(rng.next() % UInt64(ref.count)))
                let b = charBoundary(ref, min(ref.count, a + Int(rng.next() % 12)))
                t.delete(a..<b)
                ref.removeSubrange(a..<b)
            }
            if step % 250 == 0 { verify(t, ref, "step \(step)") }
        }
        verify(t, ref, "final")
        check(t.leaves.count > 1, "multiple leaves exercised")
    }

    run("PieceTable snapshots are independent") {
        let store = AddStore()
        var t = PieceTable(string: "abc")
        let snap = t
        t.insert("X", at: 1, store: store)
        t.insert("Y", at: 4, store: store)
        checkEqual(snap.string, "abc")
        checkEqual(t.string, "aXbcY")
    }

    run("Indexed buffer (large)") {
        var rng = SplitMix(state: 7)
        var bytes: [UInt8] = []
        let parts = ["line ", "テキスト", "😀", "\n", "abc\n", "長い行の内容"].map { Array($0.utf8) }
        while bytes.count < 600_000 { bytes += parts[Int(rng.next() % UInt64(parts.count))] }
        let buf = ByteBuffer.copying(bytes)
        check(buf.hasIndex, "index built")
        var t = PieceTable(buffer: buf)
        verify(t, bytes, "large initial")
        let store = AddStore()
        var ref = bytes
        for i in 0..<200 {
            let at = charBoundary(ref, Int(rng.next() % UInt64(ref.count + 1)))
            if i % 2 == 0 {
                t.insert("挿入\n", at: at, store: store)
                ref.insert(contentsOf: Array("挿入\n".utf8), at: at)
            } else {
                let b = charBoundary(ref, min(ref.count, at + Int(rng.next() % 20_000)))
                t.delete(at..<b)
                ref.removeSubrange(at..<b)
            }
        }
        verify(t, ref, "large edited")
    }
}

func charBoundary(_ b: [UInt8], _ i: Int) -> Int {
    var i = min(i, b.count)
    while i < b.count && b[i] & 0xC0 == 0x80 { i += 1 }
    return i
}
