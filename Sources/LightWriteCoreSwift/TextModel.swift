import Foundation

public struct Selection: Equatable, Sendable {
    public var anchor: Int
    public var head: Int

    public init(_ offset: Int) { anchor = offset; head = offset }
    public init(anchor: Int, head: Int) { self.anchor = anchor; self.head = head }
    public init(_ r: Range<Int>) { anchor = r.lowerBound; head = r.upperBound }

    public var range: Range<Int> { min(anchor, head)..<max(anchor, head) }
    public var isEmpty: Bool { anchor == head }
}

/// Lines `firstLine...oldLastLine` of the previous text became `firstLine...newLastLine`.
public struct TextChange: Sendable {
    public var firstLine: Int
    public var oldLastLine: Int
    public var newLastLine: Int
    public var lineDelta: Int { newLastLine - oldLastLine }
}

public struct TextEdit {
    public var range: Range<Int>
    public var text: String
    public init(_ range: Range<Int>, _ text: String) { self.range = range; self.text = text }
}

public enum EditKind: Equatable {
    case typing, deleteBackward, deleteForward, other
}

/// Document text plus selections and undo history.
public final class TextModel {
    public private(set) var table: PieceTable
    public let store = AddStore()
    public var selections: [Selection] = [Selection(0)] {
        didSet { if selections.isEmpty { selections = [Selection(0)] } }
    }
    /// Increments on every text change.
    public private(set) var generation = 0
    /// Identifies the current text state (restored by undo), for "dirty" tracking.
    public private(set) var stateID = 0
    private var nextStateID = 1

    struct UndoRecord {
        var table: PieceTable
        var selections: [Selection]
        var stateID: Int
    }
    private var undoStack: [UndoRecord] = []
    private var redoStack: [UndoRecord] = []
    private var lastKind: EditKind?
    private var lastSelectionsAfterEdit: [Selection] = []
    public var maxUndoLevels = 10_000

    public var onChange: ((TextChange) -> Void)?

    public init(table: PieceTable = PieceTable()) {
        self.table = table
    }

    public var canUndo: Bool { !undoStack.isEmpty }
    public var canRedo: Bool { !redoStack.isEmpty }

    /// Ends typing coalescing so the next edit starts a new undo step.
    public func breakUndoCoalescing() { lastKind = nil }

    /// Replaces the whole text (e.g. revert) and clears history.
    public func reset(_ table: PieceTable) {
        let old = self.table
        self.table = table
        undoStack.removeAll()
        redoStack.removeAll()
        lastKind = nil
        selections = [Selection(0)]
        generation += 1
        stateID = nextStateID; nextStateID += 1
        onChange?(TextChange(firstLine: 0, oldLastLine: old.lineFeeds, newLastLine: table.lineFeeds))
    }

    /// Applies non-overlapping edits atomically. Returns each edit's inserted range in new coordinates
    /// (same order as `edits`).
    @discardableResult
    public func apply(_ edits: [TextEdit], kind: EditKind = .other, selectionsAfter: (([Range<Int>]) -> [Selection])? = nil) -> [Range<Int>] {
        guard !edits.isEmpty else { return [] }
        let order = edits.indices.sorted { edits[$0].range.lowerBound < edits[$1].range.lowerBound }
        // New-coordinate ranges, computed in ascending order.
        var inserted = [Range<Int>](repeating: 0..<0, count: edits.count)
        var delta = 0
        for i in order {
            let e = edits[i]
            let start = e.range.lowerBound + delta
            let n = e.text.utf8.count
            inserted[i] = start..<(start + n)
            delta += n - e.range.count
        }
        let noop = edits.allSatisfy { $0.range.isEmpty && $0.text.isEmpty }
        if noop { return inserted }

        let old = table
        let coalesce = kind != .other && kind == lastKind && selections == lastSelectionsAfterEdit && !undoStack.isEmpty
        if !coalesce {
            undoStack.append(UndoRecord(table: old, selections: selections, stateID: stateID))
            if undoStack.count > maxUndoLevels { undoStack.removeFirst(undoStack.count - maxUndoLevels) }
        }
        redoStack.removeAll()

        let firstOffset = edits[order.first!].range.lowerBound
        let lastOffset = edits[order.last!].range.upperBound
        let firstLine = old.line(at: firstOffset)
        let oldLastLine = old.line(at: lastOffset)

        var t = table
        for i in order.reversed() {
            let e = edits[i]
            t.delete(e.range)
            if !e.text.isEmpty { t.insert(e.text, at: e.range.lowerBound, store: store) }
        }
        table = t
        generation += 1
        stateID = nextStateID; nextStateID += 1
        if let selectionsAfter {
            selections = selectionsAfter(inserted)
        } else {
            selections = inserted.map { Selection($0.upperBound) }
        }
        lastKind = kind
        lastSelectionsAfterEdit = selections
        onChange?(TextChange(firstLine: firstLine, oldLastLine: oldLastLine,
                             newLastLine: oldLastLine + (table.lineFeeds - old.lineFeeds)))
        return inserted
    }

    /// Replaces the whole text with a prebuilt table as one undoable step (used by replace-all).
    public func replaceAll(with newTable: PieceTable, selections newSelections: [Selection]) {
        undoStack.append(UndoRecord(table: table, selections: selections, stateID: stateID))
        redoStack.removeAll()
        swapIn(newTable, selections: newSelections, stateID: nextStateID)
        nextStateID += 1
        lastKind = nil
    }

    public func undo() {
        guard let rec = undoStack.popLast() else { return }
        redoStack.append(UndoRecord(table: table, selections: selections, stateID: stateID))
        swapIn(rec.table, selections: rec.selections, stateID: rec.stateID)
        lastKind = nil
    }

    public func redo() {
        guard let rec = redoStack.popLast() else { return }
        undoStack.append(UndoRecord(table: table, selections: selections, stateID: stateID))
        swapIn(rec.table, selections: rec.selections, stateID: rec.stateID)
        lastKind = nil
    }

    private func swapIn(_ newTable: PieceTable, selections newSelections: [Selection], stateID id: Int) {
        let old = table
        let (prefix, suffix) = old.commonEdges(with: newTable)
        table = newTable
        generation += 1
        stateID = id
        selections = newSelections.map { Selection(anchor: min($0.anchor, newTable.length), head: min($0.head, newTable.length)) }
        let firstLine = old.line(at: prefix)
        let oldLast = old.line(at: max(prefix, old.length - suffix))
        let newLast = newTable.line(at: max(prefix, newTable.length - suffix))
        onChange?(TextChange(firstLine: firstLine, oldLastLine: oldLast, newLastLine: newLast))
    }
}

extension PieceTable {
    /// Lengths of the identical leading and trailing spans, judged by shared pieces (cheap, conservative).
    func commonEdges(with other: PieceTable) -> (prefix: Int, suffix: Int) {
        let a = leaves.flatMap(\.pieces), b = other.leaves.flatMap(\.pieces)
        func same(_ x: Piece, _ y: Piece) -> Bool { x.buffer === y.buffer && x.start == y.start && x.length == y.length }
        var prefix = 0, i = 0
        while i < a.count && i < b.count {
            if same(a[i], b[i]) { prefix += a[i].length; i += 1; continue }
            if a[i].buffer === b[i].buffer && a[i].start == b[i].start { prefix += min(a[i].length, b[i].length) }
            break
        }
        var suffix = 0, j = 0
        let maxSuffix = min(length, other.length) - prefix
        while j < a.count && j < b.count {
            let x = a[a.count - 1 - j], y = b[b.count - 1 - j]
            if same(x, y) { suffix += x.length; j += 1; continue }
            if x.buffer === y.buffer && x.start + x.length == y.start + y.length { suffix += min(x.length, y.length) }
            break
        }
        return (prefix, max(0, min(suffix, maxSuffix)))
    }
}
