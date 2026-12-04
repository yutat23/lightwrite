import Foundation
import LightWriteCore
import LightWriteCoreSwift

// Differential fuzzer comparing LightWriteCore against the frozen Swift reference
// (LightWriteCoreSwift) through public APIs only.

typealias NewTable = LightWriteCore.PieceTable
typealias RefTable = LightWriteCoreSwift.PieceTable
typealias NewModel = LightWriteCore.TextModel
typealias RefModel = LightWriteCoreSwift.TextModel
typealias NewEdit = LightWriteCore.TextEdit
typealias RefEdit = LightWriteCoreSwift.TextEdit
typealias NewSelection = LightWriteCore.Selection
typealias RefSelection = LightWriteCoreSwift.Selection
typealias NewEditKind = LightWriteCore.EditKind
typealias RefEditKind = LightWriteCoreSwift.EditKind
typealias NewTextChange = LightWriteCore.TextChange
typealias RefTextChange = LightWriteCoreSwift.TextChange
typealias NewNav = LightWriteCore.TextNavigation
typealias RefNav = LightWriteCoreSwift.TextNavigation

// MARK: - Deterministic PRNG (SplitMix64)

struct SplitMix64 {
    var state: UInt64

    init(seed: UInt64) {
        self.state = seed
    }

    mutating func next() -> UInt64 {
        state &+= 0x9E37_79B9_7F4A_7C15
        var z = state
        z = (z ^ (z >> 30)) &* 0xBF58_476D_1CE4_E5B9
        z = (z ^ (z >> 27)) &* 0x94D0_49BB_1331_11EB
        return z ^ (z >> 31)
    }

    mutating func nextInt(_ upperBound: Int) -> Int {
        precondition(upperBound > 0)
        return Int(next() % UInt64(upperBound))
    }

    mutating func nextBool() -> Bool {
        (next() & 1) == 1
    }

    mutating func pick<T>(_ items: [T]) -> T {
        items[nextInt(items.count)]
    }
}

// MARK: - Neutral Mirror Types

struct RawSelection: Equatable, CustomStringConvertible {
    var anchor: Int
    var head: Int

    var description: String { "(\(anchor)..\(head))" }

    func toNew() -> NewSelection { NewSelection(anchor: anchor, head: head) }
    func toRef() -> RefSelection { RefSelection(anchor: anchor, head: head) }

    static func from(_ s: NewSelection) -> RawSelection { RawSelection(anchor: s.anchor, head: s.head) }
    static func from(_ s: RefSelection) -> RawSelection { RawSelection(anchor: s.anchor, head: s.head) }
}

struct RawChange: Equatable, CustomStringConvertible {
    var firstLine: Int
    var oldLastLine: Int
    var newLastLine: Int
    var lineDelta: Int

    var description: String {
        "TextChange(first:\(firstLine), oldLast:\(oldLastLine), newLast:\(newLastLine), delta:\(lineDelta))"
    }

    static func from(_ c: NewTextChange) -> RawChange {
        RawChange(firstLine: c.firstLine, oldLastLine: c.oldLastLine, newLastLine: c.newLastLine, lineDelta: c.lineDelta)
    }

    static func from(_ c: RefTextChange) -> RawChange {
        RawChange(firstLine: c.firstLine, oldLastLine: c.oldLastLine, newLastLine: c.newLastLine, lineDelta: c.lineDelta)
    }
}

struct RawEdit: CustomStringConvertible {
    var range: Range<Int>
    var text: String

    var description: String {
        let preview = text.count > 24 ? String(text.prefix(24)) + "..." : text
        return "\(range.lowerBound)..<\(range.upperBound) -> \(preview.debugDescription)"
    }

    func toNew() -> NewEdit { NewEdit(range, text) }
    func toRef() -> RefEdit { RefEdit(range, text) }
}

enum RawEditKind: CaseIterable, CustomStringConvertible {
    case typing, deleteBackward, deleteForward, other

    var description: String {
        switch self {
        case .typing: return ".typing"
        case .deleteBackward: return ".deleteBackward"
        case .deleteForward: return ".deleteForward"
        case .other: return ".other"
        }
    }

    func toNew() -> NewEditKind {
        switch self {
        case .typing: return .typing
        case .deleteBackward: return .deleteBackward
        case .deleteForward: return .deleteForward
        case .other: return .other
        }
    }

    func toRef() -> RefEditKind {
        switch self {
        case .typing: return .typing
        case .deleteBackward: return .deleteBackward
        case .deleteForward: return .deleteForward
        case .other: return .other
        }
    }
}

enum SelectionPlan: CustomStringConvertible {
    case defaultNil
    case selectInserted
    case selectInsertedReversed
    case empty
    case fixed([RawSelection])
    case spanFirstToLast

    var description: String {
        switch self {
        case .defaultNil: return "nil"
        case .selectInserted: return "ranges->Selection($0)"
        case .selectInsertedReversed: return "ranges->reversed"
        case .empty: return "[]"
        case .fixed(let s): return "fixed(\(s))"
        case .spanFirstToLast: return "spanFirstToLast"
        }
    }

    func newClosure() -> (([Range<Int>]) -> [NewSelection])? {
        switch self {
        case .defaultNil:
            return nil
        case .selectInserted:
            return { ranges in ranges.map { NewSelection($0) } }
        case .selectInsertedReversed:
            return { ranges in ranges.map { NewSelection(anchor: $0.upperBound, head: $0.lowerBound) } }
        case .empty:
            return { _ in [] }
        case .fixed(let sels):
            return { _ in sels.map { $0.toNew() } }
        case .spanFirstToLast:
            return { ranges in
                guard let first = ranges.first, let last = ranges.last else { return [] }
                return [NewSelection(anchor: last.upperBound, head: first.lowerBound)]
            }
        }
    }

    func refClosure() -> (([Range<Int>]) -> [RefSelection])? {
        switch self {
        case .defaultNil:
            return nil
        case .selectInserted:
            return { ranges in ranges.map { RefSelection($0) } }
        case .selectInsertedReversed:
            return { ranges in ranges.map { RefSelection(anchor: $0.upperBound, head: $0.lowerBound) } }
        case .empty:
            return { _ in [] }
        case .fixed(let sels):
            return { _ in sels.map { $0.toRef() } }
        case .spanFirstToLast:
            return { ranges in
                guard let first = ranges.first, let last = ranges.last else { return [] }
                return [RefSelection(anchor: last.upperBound, head: first.lowerBound)]
            }
        }
    }
}

// MARK: - Failure Reporting

func fail(
    seed: UInt64,
    step: Int,
    op: String,
    check: String,
    newVal: Any,
    refVal: Any
) -> Never {
    let msg = """
    MISMATCH
      seed: \(seed)
      step: \(step)
      op:   \(op)
      item: \(check)
      LightWriteCore:      \(newVal)
      LightWriteCoreSwift: \(refVal)
    """
    fputs(msg + "\n", stderr)
    exit(1)
}

func assertMatch<T: Equatable>(
    _ newVal: T,
    _ refVal: T,
    seed: UInt64,
    step: Int,
    op: String,
    check: String
) {
    if newVal != refVal {
        fail(seed: seed, step: step, op: op, check: check, newVal: newVal, refVal: refVal)
    }
}

// MARK: - Text Corpora and Generators

let asciiTokens = [
    "a", "b", "Z", "0", "_", " ", "\t", ".", ",", "!", "hello", "world", "foo_bar", "123", "\n", "\r\n", "\r",
]

let japaneseTokens = [
    "あ", "い", "ん", "カ", "タ", "カナ", "ｶﾀｶﾅ", "漢", "字", "日本語", "々", "〆", "　", "ＡＢ", "１２", "、", "。", "𠮷",
]

let emojiAndCombiningTokens = [
    "😀", "🚀", "𝄞", "𠮷",
    "👨‍👩‍👧", "👨‍👩‍👧‍👦", "👩‍💻", "🏳️‍🌈",
    "👍🏽", "🇯🇵", "❤️", "1️⃣",
    "e\u{0301}", "a\u{0300}\u{0301}", "か\u{3099}", "o\u{0308}", "n\u{0303}",
]

let allEditTokens: [String] = asciiTokens + japaneseTokens + emojiAndCombiningTokens + [
    "", "\n\n", "\r\n\r\n", "  \t  ", "abc\ndef", "あいう\r\n😀👍🏽\n漢字",
    "Café", "Ωαβ", "Привет", "word1 word2",
]

func makeRandomText(_ rng: inout SplitMix64, minTokens: Int, maxTokens: Int, pool: [String] = allEditTokens) -> String {
    let count = minTokens + rng.nextInt(maxTokens - minTokens + 1)
    var out = ""
    for _ in 0..<count {
        out += rng.pick(pool)
    }
    return out
}

let initialDocKindCount = 10

func makeInitialDocument(seed: UInt64, rng: inout SplitMix64) -> (name: String, text: String) {
    let kind: Int
    if seed < UInt64(initialDocKindCount) {
        kind = Int(seed)
    } else if seed % 100 == 9 {
        kind = 9
    } else {
        // Avoid generating >256 KiB indexed docs on every 10th seed; keep ~2% large docs.
        kind = rng.nextInt(initialDocKindCount - 1)
    }

    switch kind {
    case 0:
        return ("empty", "")
    case 1:
        return ("ascii", makeRandomText(&rng, minTokens: 10, maxTokens: 60, pool: asciiTokens))
    case 2:
        return ("japanese", makeRandomText(&rng, minTokens: 10, maxTokens: 60, pool: japaneseTokens + ["\n", " ", "abc"]))
    case 3:
        return ("emoji+combining", makeRandomText(&rng, minTokens: 10, maxTokens: 50, pool: emojiAndCombiningTokens + [" ", "\n", "x"]))
    case 4:
        let crPool = ["\r\n", "\r", "\n", "abc", "日本語", "😀", " ", "\t"]
        return ("with-CR", makeRandomText(&rng, minTokens: 15, maxTokens: 60, pool: crPool))
    case 5:
        // Long single line (> 4096 bytes) without LF.
        let linePool = ["word ", "abc123 ", "日本語", "カタカナ", "😀", "e\u{0301}", "👨‍👩‍👧", "\t", "　", ".,!"]
        var s = ""
        while s.utf8.count < 5000 {
            s += rng.pick(linePool)
        }
        return ("long-line", s)
    case 6:
        let nlPool = ["\n", "\n\n", "\r\n", "\r"]
        return ("newlines-only", makeRandomText(&rng, minTokens: 1, maxTokens: 25, pool: nlPool))
    case 7:
        return ("short-mixed", makeRandomText(&rng, minTokens: 1, maxTokens: 8, pool: allEditTokens))
    case 8:
        return ("mixed-multiline", makeRandomText(&rng, minTokens: 40, maxTokens: 140, pool: allEditTokens))
    default:
        // Exceeds ByteBuffer.indexThreshold (256 KiB) to exercise block-indexed rank/select paths.
        let line = "0123456789 abcdef 日本語テスト 😀👍🏽 e\u{0301} 👨‍👩‍👧\n"
        var s = ""
        s.reserveCapacity(270_000)
        while s.utf8.count < 268_000 {
            s += line
        }
        return ("indexed-large", s)
    }
}

// MARK: - UTF-8 Boundary Helpers (Public API Only)

func snapBackwardToScalar(_ t: RefTable, _ offset: Int) -> Int {
    var p = max(0, min(offset, t.length))
    while p > 0 && p < t.length && (t.byte(at: p) & 0xC0) == 0x80 {
        p -= 1
    }
    return p
}

func isScalarBoundary(_ t: RefTable, _ offset: Int) -> Bool {
    if offset < 0 || offset > t.length { return false }
    if offset == 0 || offset == t.length { return true }
    return (t.byte(at: offset) & 0xC0) != 0x80
}

func prevScalarBoundary(_ t: RefTable, _ offset: Int) -> Int {
    guard offset > 0 else { return 0 }
    var p = min(offset, t.length) - 1
    while p > 0 && (t.byte(at: p) & 0xC0) == 0x80 {
        p -= 1
    }
    return p
}

func nextScalarBoundary(_ t: RefTable, _ offset: Int) -> Int {
    guard offset < t.length else { return t.length }
    var p = max(0, offset) + 1
    while p < t.length && (t.byte(at: p) & 0xC0) == 0x80 {
        p += 1
    }
    return p
}

func randomScalarBoundary(_ t: RefTable, _ rng: inout SplitMix64) -> Int {
    if t.length == 0 { return 0 }
    let raw = rng.nextInt(t.length + 1)
    return snapBackwardToScalar(t, raw)
}

/// Checks that edits are in bounds, on UTF-8 boundaries, and valid for both implementations.
func areValidNonOverlapping(_ edits: [RawEdit], in t: RefTable) -> Bool {
    guard !edits.isEmpty else { return true }
    let order = edits.indices.sorted { edits[$0].range.lowerBound < edits[$1].range.lowerBound }
    var prevEnd = 0
    for i in order {
        let r = edits[i].range
        if r.lowerBound < 0 || r.upperBound > t.length || r.lowerBound > r.upperBound { return false }
        if r.lowerBound < prevEnd { return false }
        if !isScalarBoundary(t, r.lowerBound) || !isScalarBoundary(t, r.upperBound) { return false }
        prevEnd = r.upperBound
    }
    return true
}

// MARK: - Snapshot Tracking (Value Semantics)

struct SavedSnapshot {
    var capturedStep: Int
    var newTable: NewTable
    var refTable: RefTable
    var expectedString: String
    var expectedLength: Int
    var expectedLineFeeds: Int
    var expectedUTF16: Int
}

func verifySnapshots(
    _ snapshots: [SavedSnapshot],
    seed: UInt64,
    step: Int,
    op: String,
    rng: inout SplitMix64
) {
    for snap in snapshots {
        let tag = "snapshot(captured@\(snap.capturedStep))"
        assertMatch(snap.newTable.length, snap.refTable.length, seed: seed, step: step, op: op, check: "\(tag).length")
        assertMatch(snap.newTable.length, snap.expectedLength, seed: seed, step: step, op: op, check: "\(tag).length(immutable)")
        assertMatch(snap.newTable.lineFeeds, snap.refTable.lineFeeds, seed: seed, step: step, op: op, check: "\(tag).lineFeeds")
        assertMatch(snap.newTable.lineFeeds, snap.expectedLineFeeds, seed: seed, step: step, op: op, check: "\(tag).lineFeeds(immutable)")
        assertMatch(snap.newTable.lineCount, snap.refTable.lineCount, seed: seed, step: step, op: op, check: "\(tag).lineCount")
        assertMatch(snap.newTable.utf16Length, snap.refTable.utf16Length, seed: seed, step: step, op: op, check: "\(tag).utf16Length")
        assertMatch(snap.newTable.utf16Length, snap.expectedUTF16, seed: seed, step: step, op: op, check: "\(tag).utf16Length(immutable)")

        let newStr = snap.newTable.string
        let refStr = snap.refTable.string
        assertMatch(newStr, refStr, seed: seed, step: step, op: op, check: "\(tag).string")
        assertMatch(newStr, snap.expectedString, seed: seed, step: step, op: op, check: "\(tag).string(immutable)")

        // Spot-check queries on old snapshots.
        let len = snap.refTable.length
        let pos = len == 0 ? 0 : rng.nextInt(len + 1)
        let boundary = snapBackwardToScalar(snap.refTable, pos)
        assertMatch(snap.newTable.line(at: pos), snap.refTable.line(at: pos), seed: seed, step: step, op: op, check: "\(tag).line(at:\(pos))")
        assertMatch(snap.newTable.utf16Offset(at: pos), snap.refTable.utf16Offset(at: pos), seed: seed, step: step, op: op, check: "\(tag).utf16Offset(at:\(pos))")
        let u = snap.refTable.utf16Length == 0 ? 0 : rng.nextInt(snap.refTable.utf16Length + 1)
        assertMatch(snap.newTable.offset(atUTF16: u), snap.refTable.offset(atUTF16: u), seed: seed, step: step, op: op, check: "\(tag).offset(atUTF16:\(u))")
        assertMatch(NewNav.nextCharacter(snap.newTable, boundary), RefNav.nextCharacter(snap.refTable, boundary), seed: seed, step: step, op: op, check: "\(tag).nextCharacter(\(boundary))")
    }
}

// MARK: - Comparison and Query Verification

func compareState(
    _ newModel: NewModel,
    _ refModel: RefModel,
    newChanges: [RawChange],
    refChanges: [RawChange],
    seed: UInt64,
    step: Int,
    op: String,
    checkFullString: Bool
) {
    assertMatch(newChanges, refChanges, seed: seed, step: step, op: op, check: "onChange")

    let newSels = newModel.selections.map(RawSelection.from)
    let refSels = refModel.selections.map(RawSelection.from)
    assertMatch(newSels, refSels, seed: seed, step: step, op: op, check: "selections")
    for (idx, (ns, rs)) in zip(newModel.selections, refModel.selections).enumerated() {
        assertMatch(ns.range, rs.range, seed: seed, step: step, op: op, check: "selections[\(idx)].range")
        assertMatch(ns.isEmpty, rs.isEmpty, seed: seed, step: step, op: op, check: "selections[\(idx)].isEmpty")
    }

    assertMatch(newModel.generation, refModel.generation, seed: seed, step: step, op: op, check: "generation")
    assertMatch(newModel.stateID, refModel.stateID, seed: seed, step: step, op: op, check: "stateID")
    assertMatch(newModel.canUndo, refModel.canUndo, seed: seed, step: step, op: op, check: "canUndo")
    assertMatch(newModel.canRedo, refModel.canRedo, seed: seed, step: step, op: op, check: "canRedo")

    let nt = newModel.table
    let rt = refModel.table
    assertMatch(nt.length, rt.length, seed: seed, step: step, op: op, check: "table.length")
    assertMatch(nt.isEmpty, rt.isEmpty, seed: seed, step: step, op: op, check: "table.isEmpty")
    assertMatch(nt.lineCount, rt.lineCount, seed: seed, step: step, op: op, check: "table.lineCount")
    assertMatch(nt.lineFeeds, rt.lineFeeds, seed: seed, step: step, op: op, check: "table.lineFeeds")
    assertMatch(nt.utf16Length, rt.utf16Length, seed: seed, step: step, op: op, check: "table.utf16Length")

    if checkFullString {
        assertMatch(nt.string, rt.string, seed: seed, step: step, op: op, check: "table.string")
    }
}

func runQueries(
    _ nt: NewTable,
    _ rt: RefTable,
    seed: UInt64,
    step: Int,
    op: String,
    rng: inout SplitMix64
) {
    let len = rt.length
    let lines = rt.lineCount
    let u16Len = rt.utf16Length

    // 1. line(at:) and utf16Offset(at:) — include boundaries, mid-UTF-8 bytes, and past-end offsets.
    var byteOffsets: [Int] = [0, len, len + 1, len + 64]
    if len > 0 {
        for _ in 0..<8 {
            byteOffsets.append(rng.nextInt(len + 1))
        }
    }
    for off in byteOffsets {
        assertMatch(nt.line(at: off), rt.line(at: off), seed: seed, step: step, op: op, check: "line(at:\(off))")
        assertMatch(nt.utf16Offset(at: off), rt.utf16Offset(at: off), seed: seed, step: step, op: op, check: "utf16Offset(at:\(off))")
    }

    // 2. lineStart / lineEnd / lineRange — include 0, last valid line, random lines, and out-of-bounds lines.
    var lineProbes: [Int] = [0, rt.lineFeeds, lines, lines + 1, lines + 10]
    for _ in 0..<6 {
        lineProbes.append(rng.nextInt(lines + 2))
    }
    for line in lineProbes {
        assertMatch(nt.lineStart(line), rt.lineStart(line), seed: seed, step: step, op: op, check: "lineStart(\(line))")
        assertMatch(nt.lineEnd(line), rt.lineEnd(line), seed: seed, step: step, op: op, check: "lineEnd(\(line))")
        assertMatch(nt.lineRange(line), rt.lineRange(line), seed: seed, step: step, op: op, check: "lineRange(\(line))")
    }

    // 3. offset(atUTF16:) — include 0, end, past-end, random units, and explicit mid-surrogate units.
    var u16Probes: [Int] = [0, u16Len, u16Len + 1, u16Len + 64]
    if u16Len > 0 {
        for _ in 0..<8 {
            u16Probes.append(rng.nextInt(u16Len + 1))
        }
        // Scan a small window for a 4-byte UTF-8 sequence (surrogate pair in UTF-16) and probe its midpoint.
        let scanStart = len > 256 ? rng.nextInt(len - 256) : 0
        let scanEnd = min(len, scanStart + 256)
        let sample = rt.bytes(in: scanStart..<scanEnd)
        for i in 0..<sample.count where sample[i] >= 0xF0 {
            let u = rt.utf16Offset(at: scanStart + i)
            u16Probes.append(u)
            u16Probes.append(u + 1)
            u16Probes.append(u + 2)
            break
        }
    }
    for u in u16Probes {
        assertMatch(nt.offset(atUTF16: u), rt.offset(atUTF16: u), seed: seed, step: step, op: op, check: "offset(atUTF16:\(u))")
    }

    // 4. bytes(in:), string(in:), and forEachSpan(in:) — valid ranges in 0...len, including empty and mid-UTF-8 splits.
    var ranges: [Range<Int>] = [0..<0, len..<len]
    if len > 0 {
        for _ in 0..<6 {
            let a = rng.nextInt(len + 1)
            let span = min(len - a, rng.nextInt(min(len, 512) + 1))
            ranges.append(a..<(a + span))
        }
    }
    for r in ranges {
        let nb = nt.bytes(in: r)
        let rb = rt.bytes(in: r)
        assertMatch(nb, rb, seed: seed, step: step, op: op, check: "bytes(in:\(r))")
        assertMatch(nt.string(in: r), rt.string(in: r), seed: seed, step: step, op: op, check: "string(in:\(r))")

        var nSpanBytes: [UInt8] = []
        nt.forEachSpan(in: r) { nSpanBytes.append(contentsOf: $0); return true }
        var rSpanBytes: [UInt8] = []
        rt.forEachSpan(in: r) { rSpanBytes.append(contentsOf: $0); return true }
        assertMatch(nSpanBytes, rSpanBytes, seed: seed, step: step, op: op, check: "forEachSpan(in:\(r))")
        assertMatch(nSpanBytes, nb, seed: seed, step: step, op: op, check: "forEachSpan==bytes(in:\(r))")
    }

    // 5. byte(at:) — strictly in 0..<len (including mid-UTF-8 continuation bytes).
    if len > 0 {
        var byteIdx = [0, len - 1]
        for _ in 0..<6 {
            byteIdx.append(rng.nextInt(len))
        }
        for idx in byteIdx {
            assertMatch(nt.byte(at: idx), rt.byte(at: idx), seed: seed, step: step, op: op, check: "byte(at:\(idx))")
        }
    }

    // 6. TextNavigation — all public functions in TextNavigation.swift.
    // Use UTF-8 scalar boundaries in 0...len (which includes mid-grapheme boundaries such as
    // inside ZWJ emoji, combining sequences, and between CR and LF).
    var navOffsets: [Int] = [0, len]
    if len > 0 {
        for _ in 0..<8 {
            let p = randomScalarBoundary(rt, &rng)
            navOffsets.append(p)
            // Also probe the next scalar boundary to hit inside multi-scalar grapheme clusters.
            if p < len {
                navOffsets.append(nextScalarBoundary(rt, p))
            }
        }
    }
    for off in navOffsets {
        assertMatch(NewNav.nextCharacter(nt, off), RefNav.nextCharacter(rt, off), seed: seed, step: step, op: op, check: "nextCharacter(\(off))")
        assertMatch(NewNav.previousCharacter(nt, off), RefNav.previousCharacter(rt, off), seed: seed, step: step, op: op, check: "previousCharacter(\(off))")
        assertMatch(NewNav.snapToCharacter(nt, off), RefNav.snapToCharacter(rt, off), seed: seed, step: step, op: op, check: "snapToCharacter(\(off))")
        assertMatch(NewNav.nextWord(nt, off), RefNav.nextWord(rt, off), seed: seed, step: step, op: op, check: "nextWord(\(off))")
        assertMatch(NewNav.previousWord(nt, off), RefNav.previousWord(rt, off), seed: seed, step: step, op: op, check: "previousWord(\(off))")
        assertMatch(NewNav.wordRange(nt, at: off), RefNav.wordRange(rt, at: off), seed: seed, step: step, op: op, check: "wordRange(at:\(off))")
    }
    // Past-end probes for navigation functions that clamp safely in Swift.
    let pastEnd = len + 1
    assertMatch(NewNav.nextCharacter(nt, pastEnd), RefNav.nextCharacter(rt, pastEnd), seed: seed, step: step, op: op, check: "nextCharacter(\(pastEnd))")
    assertMatch(NewNav.snapToCharacter(nt, pastEnd), RefNav.snapToCharacter(rt, pastEnd), seed: seed, step: step, op: op, check: "snapToCharacter(\(pastEnd))")
    assertMatch(NewNav.nextWord(nt, pastEnd), RefNav.nextWord(rt, pastEnd), seed: seed, step: step, op: op, check: "nextWord(\(pastEnd))")
}

// MARK: - One-Time Sanity Checks (Empty PieceTable & Navigation Classes)

func runStaticChecks() {
    let nt = NewTable()
    let rt = RefTable()
    assertMatch(nt.length, rt.length, seed: 0, step: -1, op: "PieceTable()", check: "length")
    assertMatch(nt.isEmpty, rt.isEmpty, seed: 0, step: -1, op: "PieceTable()", check: "isEmpty")
    assertMatch(nt.lineCount, rt.lineCount, seed: 0, step: -1, op: "PieceTable()", check: "lineCount")
    assertMatch(nt.lineFeeds, rt.lineFeeds, seed: 0, step: -1, op: "PieceTable()", check: "lineFeeds")
    assertMatch(nt.utf16Length, rt.utf16Length, seed: 0, step: -1, op: "PieceTable()", check: "utf16Length")
    assertMatch(nt.string, rt.string, seed: 0, step: -1, op: "PieceTable()", check: "string")

    // Exercise every TextNavigation function at every scalar boundary of a multi-script sample.
    let sample = "abc_123 \t　Café Ωαβ Привет\r\nひらがなカタカナｶﾀｶﾅ漢字々〆𠮷ＡＢ１２.,!、。\n😀👍🏽 👨‍👩‍👧‍👦 🇯🇵 e\u{0301} か\u{3099}\n"
    let sNew = NewTable(string: sample)
    let sRef = RefTable(string: sample)
    var off = 0
    while true {
        assertMatch(NewNav.nextCharacter(sNew, off), RefNav.nextCharacter(sRef, off), seed: 0, step: -1, op: "staticNav", check: "nextCharacter(\(off))")
        assertMatch(NewNav.previousCharacter(sNew, off), RefNav.previousCharacter(sRef, off), seed: 0, step: -1, op: "staticNav", check: "previousCharacter(\(off))")
        assertMatch(NewNav.snapToCharacter(sNew, off), RefNav.snapToCharacter(sRef, off), seed: 0, step: -1, op: "staticNav", check: "snapToCharacter(\(off))")
        assertMatch(NewNav.nextWord(sNew, off), RefNav.nextWord(sRef, off), seed: 0, step: -1, op: "staticNav", check: "nextWord(\(off))")
        assertMatch(NewNav.previousWord(sNew, off), RefNav.previousWord(sRef, off), seed: 0, step: -1, op: "staticNav", check: "previousWord(\(off))")
        assertMatch(NewNav.wordRange(sNew, at: off), RefNav.wordRange(sRef, at: off), seed: 0, step: -1, op: "staticNav", check: "wordRange(at:\(off))")
        if off == sRef.length { break }
        off = nextScalarBoundary(sRef, off)
    }
}

// MARK: - Random Edit Builders

func makeGeneralEdits(_ rt: RefTable, _ rng: inout SplitMix64) -> [RawEdit] {
    // Occasionally emit an empty batch.
    if rng.nextInt(30) == 0 {
        return []
    }
    // Occasionally emit an all-no-op batch (1..3 empty-range empty-text edits).
    if rng.nextInt(14) == 0 {
        let count = 1 + rng.nextInt(3)
        var pts = (0..<count).map { _ in randomScalarBoundary(rt, &rng) }
        pts.sort()
        return pts.map { RawEdit(range: $0..<$0, text: "") }
    }

    let count = rng.nextInt(3) == 0 ? (2 + rng.nextInt(5)) : 1
    var pts = (0..<(count * 2)).map { _ in randomScalarBoundary(rt, &rng) }
    pts.sort()

    var edits: [RawEdit] = []
    edits.reserveCapacity(count)
    for i in 0..<count {
        let a = pts[2 * i]
        let b = pts[2 * i + 1]
        // Keep edit ranges compact most of the time so documents stay varied.
        let r: Range<Int>
        let mode = rng.nextInt(4)
        if mode == 0 {
            // Pure insertion (empty range)
            r = a..<a
        } else if a < b && (b - a) > 128 && rng.nextInt(4) != 0 {
            let capped = snapBackwardToScalar(rt, a + 1 + rng.nextInt(min(b - a, 64)))
            r = a..<max(a, capped)
        } else {
            r = a..<b
        }

        let text: String
        switch rng.nextInt(6) {
        case 0:
            // Deletion or no-op (when r is empty)
            text = ""
        case 1:
            text = rng.pick(allEditTokens)
        case 2:
            text = makeRandomText(&rng, minTokens: 1, maxTokens: 4, pool: emojiAndCombiningTokens + ["\n", "\r\n", "あ"])
        case 3:
            text = makeRandomText(&rng, minTokens: 1, maxTokens: 4, pool: japaneseTokens + ["\n", " "])
        default:
            text = makeRandomText(&rng, minTokens: 1, maxTokens: 5, pool: allEditTokens)
        }
        edits.append(RawEdit(range: r, text: text))
    }

    // Shuffle edits when lowerBounds are strictly distinct to verify unsorted-input handling.
    if edits.count > 1 && rng.nextBool() {
        var distinctStarts = true
        for i in 0..<(edits.count - 1) {
            if edits[i].range.lowerBound == edits[i + 1].range.lowerBound {
                distinctStarts = false
                break
            }
        }
        if distinctStarts {
            for i in stride(from: edits.count - 1, through: 1, by: -1) {
                let j = rng.nextInt(i + 1)
                edits.swapAt(i, j)
            }
        }
    }

    return edits
}

func makeSelectionPlan(edits: [RawEdit], oldLen: Int, rng: inout SplitMix64) -> SelectionPlan {
    var delta = 0
    for e in edits {
        delta += e.text.utf8.count - e.range.count
    }
    let newLen = oldLen + delta
    switch rng.nextInt(6) {
    case 0, 1:
        return .defaultNil
    case 2:
        return .selectInserted
    case 3:
        return .empty
    case 4:
        return rng.nextBool() ? .selectInsertedReversed : .spanFirstToLast
    default:
        let fixedKind = rng.nextInt(3)
        if fixedKind == 0 {
            return .fixed([RawSelection(anchor: 0, head: 0)])
        } else if fixedKind == 1 {
            return .fixed([RawSelection(anchor: newLen, head: newLen)])
        } else {
            return .fixed([RawSelection(anchor: newLen, head: 0)])
        }
    }
}

func makeSelections(_ rt: RefTable, _ rng: inout SplitMix64, allowOutOfBounds: Bool = false) -> [RawSelection] {
    switch rng.nextInt(5) {
    case 0:
        return []
    case 1:
        let p = randomScalarBoundary(rt, &rng)
        return [RawSelection(anchor: p, head: p)]
    case 2:
        let a = randomScalarBoundary(rt, &rng)
        let b = randomScalarBoundary(rt, &rng)
        return [RawSelection(anchor: a, head: b)]
    case 3:
        let count = 2 + rng.nextInt(4)
        var out: [RawSelection] = []
        for _ in 0..<count {
            let a = randomScalarBoundary(rt, &rng)
            let b = rng.nextBool() ? a : randomScalarBoundary(rt, &rng)
            out.append(RawSelection(anchor: a, head: b))
        }
        return out
    default:
        if allowOutOfBounds {
            return [
                RawSelection(anchor: rt.length + 10, head: rt.length + 50),
                RawSelection(anchor: rt.length + 5, head: 0),
            ]
        }
        let end = rt.length
        return [RawSelection(anchor: end, head: end)]
    }
}

// MARK: - Single Seed Runner

func runSeed(seed: UInt64, steps: Int) {
    var rng = SplitMix64(seed: seed)
    let (docKind, initialText) = makeInitialDocument(seed: seed, rng: &rng)

    let newModel = NewModel(table: NewTable(string: initialText))
    let refModel = RefModel(table: RefTable(string: initialText))

    var newChanges: [RawChange] = []
    var refChanges: [RawChange] = []
    // A wrapped-row index kept up to date edit by edit, checked against fresh reference layouts.
    let rowGrid = seed % 2 == 0
    let rowParams = LightWriteCore.LayoutParams(tabWidth: 4, wrapColumns: [8, 13, 40, 120][Int(seed % 4)] * 6, asciiWidth: 6)
    let rowWidths = LightWriteCore.WidthTable(fullWidthGrid: rowGrid) { fakeMeasure($0, grid: rowGrid) }
    let rowIndex = LightWriteCore.RowIndex(lineCount: newModel.table.lineCount)
    rowIndex.measure(table: newModel.table, params: rowParams, widths: rowWidths)
    newModel.onChange = {
        newChanges.append(RawChange.from($0))
        rowIndex.apply($0, table: newModel.table, params: rowParams, widths: rowWidths)
    }
    func checkRows(step: Int, op: String) {
        rowIndex.measure(table: newModel.table, params: rowParams, widths: rowWidths)  // lines left for later
        let t = refModel.table
        let rp = LightWriteCoreSwift.LayoutParams(tabWidth: 4, wrapColumns: rowParams.wrapColumns, asciiWidth: 6)
        var first = 0
        var firsts: [Int] = []
        for line in 0..<t.lineCount {
            let bytes = t.bytes(in: t.lineStart(line)..<t.lineEnd(line))
            let want = bytes.withUnsafeBufferPointer { LightWriteCoreSwift.LineLayout(bytes: $0, params: rp, width: { tableWidth($0, grid: rowGrid) }).rowCount }
            assertMatch(rowIndex.rowCount(ofLine: line), want, seed: seed, step: step, op: op, check: "RowIndex rowCount(ofLine: \(line))")
            firsts.append(first)
            first += want
        }
        assertMatch(rowIndex.totalRows, first, seed: seed, step: step, op: op, check: "RowIndex totalRows")
        for _ in 0..<5 {
            let line = rng.nextInt(t.lineCount)
            assertMatch(rowIndex.firstRow(ofLine: line), firsts[line], seed: seed, step: step, op: op, check: "RowIndex firstRow(\(line))")
            let row = rng.nextInt(first)
            let want = (firsts.lastIndex { $0 <= row })!
            let got = rowIndex.position(ofRow: row)
            assertMatch([got.line, got.sub], [want, row - firsts[want]], seed: seed, step: step, op: op, check: "RowIndex position(ofRow: \(row))")
        }
    }
    refModel.onChange = { refChanges.append(RawChange.from($0)) }

    compareState(newModel, refModel, newChanges: [], refChanges: [], seed: seed, step: 0, op: "init(\(docKind))", checkFullString: true)
    runQueries(newModel.table, refModel.table, seed: seed, step: 0, op: "init(\(docKind))", rng: &rng)
    runSearchChecks(newModel.table, refModel.table, seed: seed, step: 0, op: "init(\(docKind))", rng: &rng)

    let isLargeDoc = initialText.utf8.count > 64_000
    let maxSnapshots = isLargeDoc ? 2 : 6
    let stringCheckInterval = isLargeDoc ? 50 : 10
    let queryInterval = isLargeDoc ? 25 : 10

    var snapshots: [SavedSnapshot] = []
    func captureSnapshot(step: Int) {
        let nt = newModel.table
        let rt = refModel.table
        let snap = SavedSnapshot(
            capturedStep: step,
            newTable: nt,
            refTable: rt,
            expectedString: rt.string,
            expectedLength: rt.length,
            expectedLineFeeds: rt.lineFeeds,
            expectedUTF16: rt.utf16Length
        )
        if snapshots.count < maxSnapshots {
            snapshots.append(snap)
        } else {
            // Keep index 0 (initial table) and rotate the rest.
            let slot = 1 + rng.nextInt(maxSnapshots - 1)
            snapshots[slot] = snap
        }
    }
    captureSnapshot(step: 0)

    func executeApply(
        edits: [RawEdit],
        kind: RawEditKind,
        plan: SelectionPlan,
        step: Int,
        label: String
    ) {
        newChanges.removeAll(keepingCapacity: true)
        refChanges.removeAll(keepingCapacity: true)

        let newInserted = newModel.apply(edits.map { $0.toNew() }, kind: kind.toNew(), selectionsAfter: plan.newClosure())
        let refInserted = refModel.apply(edits.map { $0.toRef() }, kind: kind.toRef(), selectionsAfter: plan.refClosure())

        let op = "\(label)(edits:\(edits.count) \(edits.prefix(2)), kind:\(kind), selAfter:\(plan))"
        assertMatch(newInserted, refInserted, seed: seed, step: step, op: op, check: "apply.returnValue")
        let fullStr = (step % stringCheckInterval == 0) || (step == steps)
        compareState(newModel, refModel, newChanges: newChanges, refChanges: refChanges, seed: seed, step: step, op: op, checkFullString: fullStr)
    }

    // Track the previous coalescible op so consecutive streaks occur frequently.
    var lastBurstOp: Int? = nil

    for step in 1..<(steps + 1) {
        // Capture a pre-mutation snapshot periodically to test value semantics after edits/undos.
        if step % 31 == 1 {
            captureSnapshot(step: step - 1)
        }

        let roll: Int
        if let burst = lastBurstOp, rng.nextInt(100) < 35 {
            roll = burst
        } else {
            roll = rng.nextInt(100)
        }
        lastBurstOp = nil
        var opDesc = ""
        var forceStringCheck = (step % stringCheckInterval == 0) || (step == steps)

        if roll < 28 {
            // Consecutive typing at current selections (strongly exercises undo coalescing).
            let sels = refModel.selections
            let edits = sels.map { sel in
                RawEdit(range: sel.range, text: rng.pick(allEditTokens))
            }
            if areValidNonOverlapping(edits, in: refModel.table) {
                executeApply(edits: edits, kind: .typing, plan: .defaultNil, step: step, label: "typeAtSelection")
                opDesc = "typeAtSelection"
                lastBurstOp = 0
            } else {
                let fallback = makeGeneralEdits(refModel.table, &rng)
                let plan = makeSelectionPlan(edits: fallback, oldLen: refModel.table.length, rng: &rng)
                executeApply(edits: fallback, kind: .typing, plan: plan, step: step, label: "applyFallback")
                opDesc = "applyFallback"
            }
        } else if roll < 38 {
            // Consecutive deleteBackward at current selections.
            let rt = refModel.table
            let useGrapheme = rng.nextBool()
            let edits: [RawEdit] = refModel.selections.map { sel in
                if !sel.isEmpty {
                    return RawEdit(range: sel.range, text: "")
                }
                let head = sel.head
                if head <= 0 || head > rt.length {
                    return RawEdit(range: 0..<0, text: "")
                }
                let prev = useGrapheme ? RefNav.previousCharacter(rt, head) : prevScalarBoundary(rt, head)
                let safePrev = max(0, min(prev, head))
                return RawEdit(range: safePrev..<head, text: "")
            }
            if areValidNonOverlapping(edits, in: rt) {
                executeApply(edits: edits, kind: .deleteBackward, plan: .defaultNil, step: step, label: "deleteBackward")
                opDesc = "deleteBackward"
                lastBurstOp = 30
            } else {
                let fallback = makeGeneralEdits(rt, &rng)
                executeApply(edits: fallback, kind: .deleteBackward, plan: .defaultNil, step: step, label: "deleteBackwardFallback")
                opDesc = "deleteBackwardFallback"
            }
        } else if roll < 46 {
            // Consecutive deleteForward at current selections.
            let rt = refModel.table
            let useGrapheme = rng.nextBool()
            let edits: [RawEdit] = refModel.selections.map { sel in
                if !sel.isEmpty {
                    return RawEdit(range: sel.range, text: "")
                }
                let head = sel.head
                if head < 0 || head >= rt.length {
                    return RawEdit(range: rt.length..<rt.length, text: "")
                }
                let next = useGrapheme ? RefNav.nextCharacter(rt, head) : nextScalarBoundary(rt, head)
                let safeNext = max(head, min(next, rt.length))
                return RawEdit(range: head..<safeNext, text: "")
            }
            if areValidNonOverlapping(edits, in: rt) {
                executeApply(edits: edits, kind: .deleteForward, plan: .defaultNil, step: step, label: "deleteForward")
                opDesc = "deleteForward"
                lastBurstOp = 40
            } else {
                let fallback = makeGeneralEdits(rt, &rng)
                executeApply(edits: fallback, kind: .deleteForward, plan: .defaultNil, step: step, label: "deleteForwardFallback")
                opDesc = "deleteForwardFallback"
            }
        } else if roll < 68 {
            // General multi-edit apply with varied kinds and selectionsAfter closures.
            let edits = makeGeneralEdits(refModel.table, &rng)
            let kind = rng.pick(RawEditKind.allCases)
            let plan = makeSelectionPlan(edits: edits, oldLen: refModel.table.length, rng: &rng)
            executeApply(edits: edits, kind: kind, plan: plan, step: step, label: "apply")
            opDesc = "apply"
        } else if roll < 76 {
            // Assign selections (including empty array and occasionally identical re-assignment).
            newChanges.removeAll(keepingCapacity: true)
            refChanges.removeAll(keepingCapacity: true)
            let rawSels: [RawSelection]
            if rng.nextInt(5) == 0 {
                rawSels = refModel.selections.map(RawSelection.from)
            } else {
                rawSels = makeSelections(refModel.table, &rng)
            }
            newModel.selections = rawSels.map { $0.toNew() }
            refModel.selections = rawSels.map { $0.toRef() }
            opDesc = "setSelections(\(rawSels))"
            compareState(newModel, refModel, newChanges: newChanges, refChanges: refChanges, seed: seed, step: step, op: opDesc, checkFullString: forceStringCheck)
        } else if roll < 85 {
            // undo()
            newChanges.removeAll(keepingCapacity: true)
            refChanges.removeAll(keepingCapacity: true)
            newModel.undo()
            refModel.undo()
            opDesc = "undo()"
            compareState(newModel, refModel, newChanges: newChanges, refChanges: refChanges, seed: seed, step: step, op: opDesc, checkFullString: forceStringCheck)
        } else if roll < 91 {
            // redo()
            newChanges.removeAll(keepingCapacity: true)
            refChanges.removeAll(keepingCapacity: true)
            newModel.redo()
            refModel.redo()
            opDesc = "redo()"
            compareState(newModel, refModel, newChanges: newChanges, refChanges: refChanges, seed: seed, step: step, op: opDesc, checkFullString: forceStringCheck)
        } else if roll < 94 {
            // breakUndoCoalescing()
            newChanges.removeAll(keepingCapacity: true)
            refChanges.removeAll(keepingCapacity: true)
            newModel.breakUndoCoalescing()
            refModel.breakUndoCoalescing()
            opDesc = "breakUndoCoalescing()"
            compareState(newModel, refModel, newChanges: newChanges, refChanges: refChanges, seed: seed, step: step, op: opDesc, checkFullString: forceStringCheck)
        } else if roll < 96 {
            // replaceAll(with:selections:)
            newChanges.removeAll(keepingCapacity: true)
            refChanges.removeAll(keepingCapacity: true)
            let replacement = rng.nextInt(5) == 0 ? "" : makeRandomText(&rng, minTokens: 1, maxTokens: 30)
            let newTable = NewTable(string: replacement)
            let refTable = RefTable(string: replacement)
            let rawSels = makeSelections(refTable, &rng, allowOutOfBounds: true)
            newModel.replaceAll(with: newTable, selections: rawSels.map { $0.toNew() })
            refModel.replaceAll(with: refTable, selections: rawSels.map { $0.toRef() })
            opDesc = "replaceAll(len:\(replacement.utf8.count), sels:\(rawSels))"
            forceStringCheck = true
            compareState(newModel, refModel, newChanges: newChanges, refChanges: refChanges, seed: seed, step: step, op: opDesc, checkFullString: forceStringCheck)
        } else if roll < 98 {
            // reset(_:)
            newChanges.removeAll(keepingCapacity: true)
            refChanges.removeAll(keepingCapacity: true)
            let text = rng.nextInt(4) == 0 ? "" : makeRandomText(&rng, minTokens: 1, maxTokens: 30)
            newModel.reset(NewTable(string: text))
            refModel.reset(RefTable(string: text))
            opDesc = "reset(len:\(text.utf8.count))"
            forceStringCheck = true
            compareState(newModel, refModel, newChanges: newChanges, refChanges: refChanges, seed: seed, step: step, op: opDesc, checkFullString: forceStringCheck)
        } else {
            // Lower maxUndoLevels (or occasionally restore it).
            newChanges.removeAll(keepingCapacity: true)
            refChanges.removeAll(keepingCapacity: true)
            let levels = rng.pick([1, 2, 3, 5, 8, 12, 100])
            newModel.maxUndoLevels = levels
            refModel.maxUndoLevels = levels
            opDesc = "maxUndoLevels=\(levels)"
            compareState(newModel, refModel, newChanges: newChanges, refChanges: refChanges, seed: seed, step: step, op: opDesc, checkFullString: forceStringCheck)
        }

        if step % queryInterval == 0 || step == steps {
            runQueries(newModel.table, refModel.table, seed: seed, step: step, op: opDesc, rng: &rng)
            runSearchChecks(newModel.table, refModel.table, seed: seed, step: step, op: opDesc, rng: &rng)
            checkRows(step: step, op: opDesc)
        }
        if step % 25 == 0 || step == steps {
            verifySnapshots(snapshots, seed: seed, step: step, op: opDesc, rng: &rng)
        }
    }
}

// MARK: - Search (regex, find, replace-all)

let searchPatterns: [(String, LightWriteCore.SearchOptions)] = [
    ("a", .init()),
    ("ab", .init(caseSensitive: true)),
    ("the", .init(wholeWord: true)),
    ("日本", .init()),
    ("é", .init()),
    ("\\w+", .init(regex: true)),
    ("^", .init(regex: true)),
    ("$", .init(regex: true)),
    ("x*", .init(regex: true)),
    ("\\b", .init(regex: true)),
    ("(\\p{Han}+)|(\\d)", .init(regex: true, caseSensitive: true)),
    ("(?<w>[a-z])(?<d>\\d)?", .init(regex: true)),
    ("\\R", .init(regex: true)),
    ("\\X", .init(regex: true)),
    (".$", .init(regex: true)),
    ("(?<=a)b|ä", .init(regex: true)),
    ("[^\\x00-\\x7f]+", .init(regex: true, wholeWord: true)),
]

let replaceTemplates = ["", "$0", "[$1]", "${w}<${d}>", "\\n", "$$", "\\1\\t", "置換",
                        "${1}$12$&", "\\$\\\\${", "${nope}$", "\\q\\r${+1}"]

func insideCRLF(_ t: RefTable, _ offset: Int) -> Bool {
    offset > 0 && offset < t.length && t.byte(at: offset - 1) == 13 && t.byte(at: offset) == 10
}

func rangeText(_ r: Range<Int>?) -> String { r.map { "\($0.lowerBound)..<\($0.upperBound)" } ?? "nil" }

func runSearchChecks(
    _ nt: NewTable,
    _ rt: RefTable,
    seed: UInt64,
    step: Int,
    op: String,
    rng: inout SplitMix64
) {
    let (pattern, options) = rng.pick(searchPatterns)
    let what = "\(pattern) \(options) len=\(rt.length)" + (rt.length < 300 ? " text=\(String(reflecting: rt.string))" : "")
    let newRegex: LightWriteCore.Regex
    let refRegex: LightWriteCoreSwift.Regex
    do {
        newRegex = try LightWriteCore.Regex(pattern, options: options)
        refRegex = try LightWriteCoreSwift.Regex(
            pattern,
            options: .init(regex: options.regex, caseSensitive: options.caseSensitive, wholeWord: options.wholeWord))
    } catch {
        fail(seed: seed, step: step, op: op, check: "compile \(what)", newVal: error, refVal: "")
    }
    assertMatch(newRegex.captureCount, refRegex.captureCount, seed: seed, step: step, op: op, check: "captureCount \(what)")
    assertMatch(newRegex.groupNames, refRegex.groupNames, seed: seed, step: step, op: op, check: "groupNames \(what)")

    let ns = LightWriteCore.TextSnapshot(nt)
    let rs = LightWriteCoreSwift.TextSnapshot(rt)
    let nm = newRegex.makeMatcher()
    let rm = refRegex.makeMatcher()
    for _ in 0..<4 {
        let pos = randomScalarBoundary(rt, &rng)
        let wrap = rng.nextBool()
        assertMatch(
            rangeText(LightWriteCore.TextSearch.findNext(nm, in: ns, from: pos, wrap: wrap)),
            rangeText(LightWriteCoreSwift.TextSearch.findNext(rm, in: rs, from: pos, wrap: wrap)),
            seed: seed, step: step, op: op, check: "findNext(\(pos), wrap: \(wrap)) \(what)")
        let newPrev = LightWriteCore.TextSearch.findPrevious(nm, in: ns, before: pos, wrap: wrap)
        let refPrev = LightWriteCoreSwift.TextSearch.findPrevious(rm, in: rs, before: pos, wrap: wrap)
        // Known differences: wrapping backwards, the Rust core also finds an empty match at the very end (`$`);
        // the Swift core can report a match between CR and LF (a PCRE2 quirk when the start limit falls there).
        if wrap, let r = newPrev, r.isEmpty, r.lowerBound == ns.length, pos < ns.length { continue }
        if let r = refPrev, insideCRLF(rt, r.lowerBound) { continue }
        assertMatch(
            rangeText(newPrev),
            rangeText(refPrev),
            seed: seed, step: step, op: op, check: "findPrevious(\(pos), wrap: \(wrap)) \(what)")
    }

    var range: Range<Int>?
    if rng.nextBool() {
        let a = randomScalarBoundary(rt, &rng), b = randomScalarBoundary(rt, &rng)
        range = min(a, b)..<max(a, b)
    }
    let limit = rng.pick([1, 3, 1_000_000])
    let nf = LightWriteCore.TextSearch.findAll(newRegex, in: ns, range: range, limit: limit)
    let rf = LightWriteCoreSwift.TextSearch.findAll(refRegex, in: rs, range: range, limit: limit)
    let check = "findAll(range: \(rangeText(range)), limit: \(limit)) \(what)"
    assertMatch(nf.ranges, rf.ranges, seed: seed, step: step, op: op, check: check + " ranges")
    assertMatch(nf.total, rf.total, seed: seed, step: step, op: op, check: check + " total")
    assertMatch(nf.error, rf.error, seed: seed, step: step, op: op, check: check + " error")

    let template = rng.pick(replaceTemplates)
    let isRegex = options.regex && rng.nextBool()
    let rcheck = "replaceAll(\(template), regex: \(isRegex), range: \(rangeText(range))) \(what)"
    do {
        let nr = try LightWriteCore.TextSearch.replaceAll(
            newRegex, template: LightWriteCore.ReplacementTemplate(template, regex: isRegex), in: ns, range: range)
        let rr = try LightWriteCoreSwift.TextSearch.replaceAll(
            refRegex, template: LightWriteCoreSwift.ReplacementTemplate(template, regex: isRegex), in: rs, range: range)
        assertMatch(nr?.count, rr?.count, seed: seed, step: step, op: op, check: rcheck + " count")
        let refText = rr.map { String(decoding: UnsafeBufferPointer(start: $0.buffer.base, count: $0.buffer.count), as: UTF8.self) }
        assertMatch(nr?.table.string, refText, seed: seed, step: step, op: op, check: rcheck + " text")
    } catch {
        fail(seed: seed, step: step, op: op, check: rcheck, newVal: error, refVal: "")
    }

    // Single replace: expand the template for one match (the reference match, so both expand the same groups).
    let from = randomScalarBoundary(rt, &rng)
    if let rm = refRegex.makeMatcher().match(rs.base, length: rs.length, from: from, startLimit: rs.length) {
        let ne = LightWriteCore.ReplacementTemplate(template, regex: isRegex)
            .expand(LightWriteCore.Match(groups: rm.groups), subject: ns.base, length: ns.length, regex: newRegex)
        let re = LightWriteCoreSwift.ReplacementTemplate(template, regex: isRegex).expand(rm, subject: rs.base, names: refRegex.groupNames)
        assertMatch(ne, re, seed: seed, step: step, op: op, check: "expand(\(template), regex: \(isRegex), match: \(rm.range)) \(what)")
    }
}

// MARK: - Syntax highlighting

let codeTokens = [
    "/*", "*/", "//", "#", "--", ";", "\"", "'", "`", "\"\"\"", "\\", "<!--", "-->", "<", ">", "</", "{", "}", "(", ")",
    "=", "$", "@", "%", "- ", "* ", "**", "[", "](", "<?php", "?>", "#!", "{{", "}}", "r\"", "0x1F", "1.5e3", "42",
    "let", "func", "def", "class", "if", "else", "return", "true", "nil", "None", "Int", "String", "SELECT", "select",
    "import", "#include", "fn", "var", "const", "end", "begin", "x", "foo-bar", "$var", "日本語", "😀", "é",
    " ", " ", "\t", "\n", "\n", "\n", "\r\n",
]

func makeCode(_ rng: inout SplitMix64, tokens: Int) -> String {
    (0..<tokens).map { _ in rng.pick(codeTokens) }.joined()
}

func syntaxSnapshot(_ t: NewTable, _ h: LightWriteCore.SyntaxHighlighter) -> [String] {
    _ = h.advance(t, to: t.lineFeeds, budget: 60)
    return (0...t.lineFeeds).map { line in
        let bytes = t.bytes(in: t.lineStart(line)..<t.lineEnd(line))
        let toks = bytes.withUnsafeBufferPointer { h.tokens($0, line: line) }
        return "\(h.state(atLine: line).map(String.init) ?? "-") " + toks.map { "\($0.range):\($0.type.rawValue)" }.joined(separator: " ")
    }
}

func syntaxSnapshot(_ t: RefTable, _ h: LightWriteCoreSwift.SyntaxHighlighter) -> [String] {
    _ = h.advance(t, to: t.lineFeeds, budget: 60)
    return (0...t.lineFeeds).map { line in
        let bytes = t.bytes(in: t.lineStart(line)..<t.lineEnd(line))
        let toks = bytes.withUnsafeBufferPointer { h.tokens($0, line: line) }
        return "\(h.state(atLine: line).map(String.init) ?? "-") " + toks.map { "\($0.range):\($0.type.rawValue)" }.joined(separator: " ")
    }
}

func runSyntaxChecks(seed: UInt64) {
    var rng = SplitMix64(seed: seed ^ 0x5EED_5717_A8)
    let names = LightWriteCoreSwift.LanguageRegistry.definitions.map(\.name)
    assertMatch(LightWriteCore.LanguageRegistry.definitions.map(\.name), names, seed: seed, step: 0, op: "syntax", check: "language names")
    for doc in 0..<3 {
        let name = rng.pick(names)
        let op = "syntax doc \(doc) \(name)"
        guard let nl = LightWriteCore.LanguageRegistry.language(named: name),
              let rl = LightWriteCoreSwift.LanguageRegistry.language(named: name) else {
            fail(seed: seed, step: 0, op: op, check: "language(named:)", newVal: "nil?", refVal: "nil?")
        }
        assertMatch(nl.definition.commentPrefix, rl.definition.commentPrefix, seed: seed, step: 0, op: op, check: "commentPrefix")
        let text = makeCode(&rng, tokens: rng.nextInt(300))
        let nh = LightWriteCore.SyntaxHighlighter(language: nl)
        let rh = LightWriteCoreSwift.SyntaxHighlighter(language: rl)
        let nm = NewModel(table: NewTable(string: text))
        let rm = RefModel(table: RefTable(string: text))
        nm.onChange = { nh.apply($0) }
        rm.onChange = { rh.apply($0) }
        for edit in 0..<5 {
            let a = syntaxSnapshot(nm.table, nh), b = syntaxSnapshot(rm.table, rh)
            if a != b {
                let i = zip(a, b).enumerated().first { $0.element.0 != $0.element.1 }?.offset ?? min(a.count, b.count)
                fail(seed: seed, step: edit, op: op, check: "line \(i) of \(String(reflecting: rm.table.string))",
                     newVal: i < a.count ? a[i] : "<none>", refVal: i < b.count ? b[i] : "<none>")
            }
            // Replace a random range with more code; the highlighters follow through onChange.
            let x = randomScalarBoundary(rm.table, &rng), y = randomScalarBoundary(rm.table, &rng)
            let insert = makeCode(&rng, tokens: rng.nextInt(12))
            _ = nm.apply([NewEdit(min(x, y)..<max(x, y), insert)])
            _ = rm.apply([RefEdit(min(x, y)..<max(x, y), insert)])
        }
    }
    for (file, first) in [("a.SWIFT", ""), ("Makefile", ""), ("x", "#!/usr/bin/env ruby"), ("y", "<?xml version"), (".bashrc", ""),
                          ("a.b.py", ""), ("Dockerfile", ""), ("z.unknown", "#!/bin/sh"), ("q.h", "")] {
        assertMatch(LightWriteCore.LanguageRegistry.detect(filename: file, firstLine: first)?.name,
                    LightWriteCoreSwift.LanguageRegistry.detect(filename: file, firstLine: first)?.name,
                    seed: seed, step: 0, op: "syntax", check: "detect(\(file), \(first))")
    }
}

// MARK: - Grep

func runGrepChecks(seed: UInt64) {
    var rng = SplitMix64(seed: seed ^ 0x6E_E9_0000)
    let fm = FileManager.default
    let dir = URL(fileURLWithPath: NSTemporaryDirectory()).appendingPathComponent("lw-diff-grep-\(seed)-\(getpid())")
    try? fm.removeItem(at: dir)
    defer { try? fm.removeItem(at: dir) }
    let folders = ["", "sub", "sub/deep", ".hidden", "node_modules", "pkg.app", "日本"]
    for f in folders { try! fm.createDirectory(at: dir.appendingPathComponent(f), withIntermediateDirectories: true) }

    let jaTokens = ["あ", "い", "カナ", "日本語", "漢", "字", "needle", "Needle", "日本", " ", "\n", "a", "foo_bar", "123"]
    let latinTokens = ["Café", "needle", "NEEDLE", "a", " ", "\n", "x1", "über"]
    let anyTokens = jaTokens + latinTokens + ["😀", "𠮷", "e\u{0301}", "\t", "needle needle"]
    let names = ["a.txt", "b.md", "c.swift", ".dot.txt", "d.TXT", "e.o", "f"]
    var count = 0
    for f in folders {
        for name in names where rng.nextInt(3) != 0 {
            let enc = rng.pick(LightWriteCoreSwift.TextEncoding.allCases)
            let pool: [String]
            switch enc {
            case .utf8, .utf16LE, .utf16BE: pool = anyTokens
            case .windows1252: pool = latinTokens
            default: pool = jaTokens
            }
            let text = (0..<rng.nextInt(80)).map { _ in rng.pick(pool) }.joined()
            let ending = rng.pick(LightWriteCoreSwift.LineEnding.allCases)
            let bom = enc.supportsBOM && rng.nextBool()
            var bytes = try! LightWriteCoreSwift.TextWriter.data(RefTable(string: text), encoding: enc, bom: bom, lineEnding: ending)
            if rng.nextInt(10) == 0 { bytes.insert(0, at: min(bytes.count, rng.nextInt(16))) }  // binary
            try! Data(bytes).write(to: dir.appendingPathComponent(f).appendingPathComponent(name))
            count += 1
        }
    }

    let patterns: [(String, LightWriteCore.SearchOptions)] = [
        ("needle", .init()), ("needle", .init(caseSensitive: true)), ("needle", .init(wholeWord: true)),
        ("日本", .init()), ("(?i)café|über", .init(regex: true)), ("^a", .init(regex: true)), ("\\d+", .init(regex: true)),
        ("x*", .init(regex: true)), ("e\u{0301}", .init()), ("(", .init()),
    ]
    let fileSets: [[String]] = [[], ["*.txt"], ["*.md", "*.TXT"], ["?.swift"]]
    let excludeSets: [[String]] = [LightWriteCoreSwift.GrepOptions.defaultExcludes, [], ["sub", "*.md"]]
    for round in 0..<6 {
        let (pattern, so) = rng.pick(patterns)
        let files = rng.pick(fileSets), excludes = rng.pick(excludeSets)
        let recursive = rng.nextInt(4) != 0, hidden = rng.nextBool()
        let encoding: LightWriteCoreSwift.TextEncoding? = rng.nextInt(5) == 0 ? rng.pick([.utf8, .shiftJIS]) : nil
        let op = "grep round \(round): \(pattern) \(so) files=\(files) excludes=\(excludes.count) recursive=\(recursive) hidden=\(hidden) encoding=\(encoding.map { "\($0)" } ?? "auto")"

        var no = LightWriteCore.GrepOptions(folder: dir, filePatterns: files, excludePatterns: excludes, recursive: recursive,
                                            search: so, encoding: encoding.map { LightWriteCore.TextEncoding(rawValue: $0.rawValue)! })
        no.includeHidden = hidden
        var ro = LightWriteCoreSwift.GrepOptions(folder: dir, filePatterns: files, excludePatterns: excludes, recursive: recursive,
                                                 search: .init(regex: so.regex, caseSensitive: so.caseSensitive, wholeWord: so.wholeWord),
                                                 encoding: encoding)
        ro.includeHidden = hidden
        let root = dir.resolvingSymlinksInPath().path + "/"
        func rel(_ u: URL) -> String { String(u.resolvingSymlinksInPath().path.dropFirst(root.count)) }
        // Known difference: in a line with invalid UTF-8 (shown as U+FFFD), Swift can count UTF-16
        // positions inside a broken sequence differently, so only the line itself is compared.
        func key(_ url: URL, _ line: Int, _ column: Int, _ matches: [Range<Int>], _ text: String) -> String {
            text.contains("\u{FFFD}") ? "\(rel(url)):\(line) (invalid UTF-8) \(String(reflecting: text))"
                : "\(rel(url)):\(line):\(column) \(matches) \(String(reflecting: text))"
        }
        let lock = NSLock()
        var newHits: [String] = [], refHits: [String] = []
        let ns: LightWriteCore.GrepSummary, rs: LightWriteCoreSwift.GrepSummary
        do {
            let ng = try LightWriteCore.GrepSearch(options: no, pattern: pattern)
            let rg = try LightWriteCoreSwift.GrepSearch(options: ro, pattern: pattern)
            ns = ng.run(cancel: LightWriteCore.CancelToken()) { h in
                lock.withLock { newHits += h.map { key($0.url, $0.line, $0.column, $0.matches, $0.text) } }
            }
            rs = rg.run(cancel: LightWriteCoreSwift.CancelToken()) { h in
                lock.withLock { refHits += h.map { key($0.url, $0.line, $0.column, $0.matches, $0.text) } }
            }
        } catch {
            fail(seed: seed, step: round, op: op, check: "GrepSearch(pattern:)", newVal: error, refVal: "")
        }
        newHits.sort()
        refHits.sort()
        if newHits != refHits {
            let i = zip(newHits, refHits).enumerated().first { $0.element.0 != $0.element.1 }?.offset ?? min(newHits.count, refHits.count)
            fail(seed: seed, step: round, op: op, check: "hit \(i) of \(newHits.count)/\(refHits.count)",
                 newVal: i < newHits.count ? newHits[i] : "<none>", refVal: i < refHits.count ? refHits[i] : "<none>")
        }
        assertMatch([ns.filesSearched, ns.filesMatched, ns.hits, ns.skippedBinary],
                     [rs.filesSearched, rs.filesMatched, rs.hits, rs.skippedBinary], seed: seed, step: round, op: op,
                     check: "summary (searched, matched, hits, binary) of \(count) files")
        assertMatch([ns.truncated, ns.cancelled] + [ns.errors.isEmpty], [rs.truncated, rs.cancelled] + [rs.errors.isEmpty],
                     seed: seed, step: round, op: op, check: "summary flags")
    }
}

// MARK: - Line layout

let layoutTokens = asciiTokens.filter { !$0.contains("\n") && !$0.contains("\r") } + japaneseTokens + emojiAndCombiningTokens
    + ["\t", "\t\t", "    ", "hello world", "foo-bar", "\u{200B}", "\u{FE0F}", "\u{0301}", "\u{3000}", "。", "、", "）", "Ω", "ü", "♪"]

/// Deterministic per-scalar "measured" width in cells (what CoreText would say).
func fakeMeasure(_ v: UInt32, grid: Bool) -> Int {
    let h = (v &* 2_654_435_761) >> 7
    return grid ? (h & 1 == 0 ? 6 : 12) : Int(3 + h % 10)
}

/// The widths a Rust width table gives with `fakeMeasure` (core rules first, then normalized measures).
func tableWidth(_ v: UInt32, grid: Bool) -> Int {
    if v < 0xA0 { return 6 }
    if (0xD800...0xDFFF).contains(v) { return 6 }
    if LightWriteCoreSwift.CharWidth.isZeroWidth(v) { return 0 }
    if grid && LightWriteCoreSwift.CharWidth.isWide(v) { return 12 }
    let m = fakeMeasure(v, grid: grid)
    return grid ? (m > 8 ? 12 : 6) : min(12, max(3, m))
}

func runLayoutChecks(seed: UInt64) {
    var rng = SplitMix64(seed: seed ^ 0x1A_E0_07)
    for round in 0..<20 {
        let n = rng.pick([0, 1, 5, 30, 200, 3000])
        let text = (0..<rng.nextInt(n + 1)).map { _ in rng.pick(layoutTokens) }.joined()
        let bytes = Array(text.utf8)
        let useTable = rng.nextBool()
        let grid = rng.nextBool()
        let unit = useTable ? 6 : rng.pick([1, 6])
        let wrap: Int? = rng.nextInt(3) == 0 ? nil : rng.pick([1, 8, 13, 40, 80, 200]) * unit
        let tab = rng.pick([1, 2, 4, 8])
        let np = LightWriteCore.LayoutParams(tabWidth: tab, wrapColumns: wrap, asciiWidth: unit)
        let rp = LightWriteCoreSwift.LayoutParams(tabWidth: tab, wrapColumns: wrap, asciiWidth: unit)
        let refWidth: (UInt32) -> Int = useTable ? { tableWidth($0, grid: grid) } : { LightWriteCoreSwift.CharWidth.cells($0) * unit }
        let table = LightWriteCore.WidthTable(fullWidthGrid: grid) { fakeMeasure($0, grid: grid) }
        let op = "layout round \(round) table=\(useTable) grid=\(grid) tab=\(tab) wrap=\(wrap.map(String.init) ?? "nil") unit=\(unit) text=\(String(reflecting: String(text.prefix(300))))"
        bytes.withUnsafeBufferPointer { p in
            let nl = useTable ? LightWriteCore.LineLayout(bytes: p, params: np, widths: table)
                : LightWriteCore.LineLayout(bytes: p, params: np, width: { LightWriteCore.CharWidth.cells($0) * unit })
            let rl = LightWriteCoreSwift.LineLayout(bytes: p, params: rp, width: refWidth)
            func m(_ x: LightWriteCore.LineLayout.Mark) -> [Int] { [x.byte, x.cell] }
            func m(_ x: LightWriteCoreSwift.LineLayout.Mark) -> [Int] { [x.byte, x.cell] }
            func check<T: Equatable>(_ a: T, _ b: T, _ what: String) { assertMatch(a, b, seed: seed, step: round, op: op, check: what) }
            check(nl.rows.map(m), rl.rows.map(m), "rows")
            check(nl.checkpoints.map(m), rl.checkpoints.map(m), "checkpoints")
            check([nl.byteLength, nl.totalCells], [rl.byteLength, rl.totalCells], "byteLength, totalCells")
            let nw = useTable ? LightWriteCore.CellWalker(bytes: p, params: np, widths: table)
                : LightWriteCore.CellWalker(bytes: p, params: np, width: { LightWriteCore.CharWidth.cells($0) * unit })
            let rw = LightWriteCoreSwift.CellWalker(bytes: p, params: rp, width: refWidth)

            // Whole-row walks against stepping the reference walker.
            for r in 0..<rl.rowCount {
                var got: [[Int]] = []
                let rr = rl.rowRange(r)
                nw.forEachStep(from: nl.rows[r], to: rr.upperBound) { v, len, w, cell in got.append([Int(v), len, w, cell]) }
                var want: [[Int]] = []
                var i = rr.lowerBound, cell = rl.rows[r].cell
                while i < rr.upperBound {
                    let st = rw.step(i, cell: cell)
                    want.append([Int(st.scalar), st.len, st.width, cell])
                    i += st.len
                    cell += st.width
                }
                check(got, want, "walk row \(r)")
            }
            for _ in 0..<6 {
                var b = rng.nextInt(bytes.count + 1)
                while b < bytes.count && bytes[b] & 0xC0 == 0x80 { b += 1 }
                let c = rng.nextInt(rl.totalCells + 20)
                let row = rng.nextInt(rl.rowCount)
                check(nl.row(forByte: b), rl.row(forByte: b), "row(forByte: \(b))")
                check(m(nl.mark(beforeByte: b)), m(rl.mark(beforeByte: b)), "mark(beforeByte: \(b))")
                check(m(nl.mark(beforeCell: c)), m(rl.mark(beforeCell: c)), "mark(beforeCell: \(c))")
                check(m(nl.mark(beforeCell: c, row: row)), m(rl.mark(beforeCell: c, row: row)), "mark(beforeCell: \(c), row: \(row))")
                let mk = rl.mark(beforeByte: b)
                let nmk = LightWriteCore.LineLayout.Mark(byte: mk.byte, cell: mk.cell)
                check(nw.cell(atByte: b, from: nmk), rw.cell(atByte: b, from: mk), "cell(atByte: \(b))")
                let fc = Double(c) + rng.pick([0, 0.25, 0.5, 0.75])
                let cm = rl.mark(beforeCell: c)
                let ncm = LightWriteCore.LineLayout.Mark(byte: cm.byte, cell: cm.cell)
                check(nw.byte(nearestCell: fc, from: ncm, limit: bytes.count), rw.byte(nearestCell: fc, from: cm, limit: bytes.count),
                      "byte(nearestCell: \(fc))")
                let a = nw.byte(atOrAfterCell: c, from: ncm, limit: bytes.count)
                let e = rw.byte(atOrAfterCell: c, from: cm, limit: bytes.count)
                check([a.byte, a.cell], [e.byte, e.cell], "byte(atOrAfterCell: \(c))")
                if b < bytes.count {
                    let s1 = nw.step(b, cell: c), s2 = rw.step(b, cell: c)
                    check([Int(s1.scalar), s1.len, s1.width], [Int(s2.scalar), s2.len, s2.width], "step(\(b), cell: \(c))")
                }
                if useTable {
                    // The editor's geometry helpers (EditorLayout before 3f1) on the reference walker.
                    let (cell, crow) = nl.cellAndRow(p, params: np, widths: table, byte: b)
                    check([cell, crow], [rw.cell(atByte: b, from: rl.mark(beforeByte: b)), rl.row(forByte: b)], "cellAndRow(\(b))")
                    let rr = rl.rowRange(row)
                    var want = rw.byte(nearestCell: fc, from: rl.mark(beforeCell: max(0, Int(fc)), row: row), limit: rr.upperBound)
                    if row != rl.rowCount - 1 && want >= rr.upperBound && rr.upperBound > rr.lowerBound {
                        var j = rr.upperBound - 1
                        while j > 0 && bytes[j] & 0xC0 == 0x80 { j -= 1 }
                        want = max(0, j)
                    }
                    check(nl.byte(p, params: np, widths: table, row: row, cell: fc), want, "byte(row: \(row), cell: \(fc))")
                    let c1 = c + rng.nextInt(40)
                    let s = rw.byte(atOrAfterCell: c, from: rl.mark(beforeCell: c), limit: p.count)
                    var eb = rw.byte(atOrAfterCell: c1, from: rl.mark(beforeCell: c1), limit: p.count)
                    if eb.cell < c1 && eb.byte < p.count {
                        let st = rw.step(eb.byte, cell: eb.cell)
                        eb = (eb.byte + st.len, eb.cell + st.width)
                    }
                    let got = nl.byteRange(p, params: np, widths: table, cells: c, c1)
                    check([got.0.lowerBound, got.0.upperBound, got.startCell, got.endCell],
                          [s.byte, max(s.byte, eb.byte), s.cell, eb.cell], "byteRange(\(c), \(c1))")
                    check(LightWriteCore.LineLayout.countRows(bytes: p, params: np, widths: table), rl.rowCount, "countRows")
                }
            }
        }
    }
}

// MARK: - Search edge cases

/// Scopes and starts past the end of the text (the differential runs only use valid offsets).
func runSearchEdgeChecks() {
    for (text, pattern, regex) in [("abc", "$", true), ("abc\n", "^", true), ("abc", "c", false), ("", "x*", true)] {
        let nt = NewTable(string: text), rt = RefTable(string: text)
        let ns = LightWriteCore.TextSnapshot(nt), rs = LightWriteCoreSwift.TextSnapshot(rt)
        let nr = try! LightWriteCore.Regex(pattern, options: .init(regex: regex))
        let rr = try! LightWriteCoreSwift.Regex(pattern, options: .init(regex: regex))
        let len = rt.length
        let op = "edge \(String(reflecting: text)) /\(pattern)/"
        for range in [len + 1..<len + 2, len..<len + 5, len + 3..<len + 3] {
            let a = LightWriteCore.TextSearch.findAll(nr, in: ns, range: range)
            let b = LightWriteCoreSwift.TextSearch.findAll(rr, in: rs, range: range)
            assertMatch(a.ranges, b.ranges, seed: 0, step: 0, op: op, check: "findAll(\(range)) ranges")
            assertMatch(a.total, b.total, seed: 0, step: 0, op: op, check: "findAll(\(range)) total")
            let tmpl = "!"
            let x = try! LightWriteCore.TextSearch.replaceAll(nr, template: .init(tmpl, regex: regex), in: ns, range: range)
            let y = try! LightWriteCoreSwift.TextSearch.replaceAll(rr, template: .init(tmpl, regex: regex), in: rs, range: range)
            assertMatch(x?.count, y?.count, seed: 0, step: 0, op: op, check: "replaceAll(\(range)) count")
        }
        for from in [len + 1, len + 7] {
            for wrap in [false, true] {
                let a = LightWriteCore.TextSearch.findNext(nr.makeMatcher(), in: ns, from: from, wrap: wrap)
                let b = LightWriteCoreSwift.TextSearch.findNext(rr.makeMatcher(), in: rs, from: from, wrap: wrap)
                assertMatch(rangeText(a), rangeText(b), seed: 0, step: 0, op: op, check: "findNext(\(from), wrap: \(wrap))")
            }
        }
    }
}

// MARK: - CLI Entrypoint

struct Config {
    var startSeed: UInt64 = 0
    var seedCount: Int = 200
    var steps: Int = 500
}

func parseArgs() -> Config {
    var cfg = Config()
    var sawSeeds = false
    var sawSeed = false
    let args = Array(CommandLine.arguments.dropFirst())
    var i = 0
    while i < args.count {
        let arg = args[i]
        func nextValue() -> String {
            i += 1
            guard i < args.count else {
                fputs("Missing value for \(arg)\n", stderr)
                exit(1)
            }
            return args[i]
        }
        switch arg {
        case "--seeds":
            guard let n = Int(nextValue()), n > 0 else {
                fputs("Invalid --seeds value\n", stderr)
                exit(1)
            }
            cfg.seedCount = n
            sawSeeds = true
        case "--steps":
            guard let m = Int(nextValue()), m >= 0 else {
                fputs("Invalid --steps value\n", stderr)
                exit(1)
            }
            cfg.steps = m
        case "--seed":
            guard let s = UInt64(nextValue()) else {
                fputs("Invalid --seed value\n", stderr)
                exit(1)
            }
            cfg.startSeed = s
            sawSeed = true
        case "--help", "-h":
            print("Usage: LightWriteDiffTests [--seeds N] [--steps M] [--seed S]")
            exit(0)
        default:
            fputs("Unknown argument: \(arg)\n", stderr)
            exit(1)
        }
        i += 1
    }
    if sawSeed && !sawSeeds {
        cfg.seedCount = 1
    }
    return cfg
}

let config = parseArgs()
runStaticChecks()
runSearchEdgeChecks()

for offset in 0..<config.seedCount {
    runSeed(seed: config.startSeed &+ UInt64(offset), steps: config.steps)
    runSyntaxChecks(seed: config.startSeed &+ UInt64(offset))
    if offset % 10 == 0 { runGrepChecks(seed: config.startSeed &+ UInt64(offset)) }
    runLayoutChecks(seed: config.startSeed &+ UInt64(offset))
}

print("\(config.seedCount) seeds, \(config.steps) steps, ALL MATCH")
exit(0)
