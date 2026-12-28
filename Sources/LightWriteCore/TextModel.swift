import CLightWriteFFI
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

/// Maps offsets of the text before a batch of non-overlapping edits to the text after it.
public struct OffsetMap {
    /// Sorted by position; `delta` is the length change of all edits before this one.
    private var edits: [(range: Range<Int>, length: Int, delta: Int)] = []

    public init(_ batch: [TextEdit]) {
        edits.reserveCapacity(batch.count)
        for e in batch { edits.append((e.range, e.text.utf8.count, 0)) }
        edits.sort { ($0.range.lowerBound, $0.range.upperBound) < ($1.range.lowerBound, $1.range.upperBound) }
        var delta = 0
        for i in edits.indices {
            edits[i].delta = delta
            delta += edits[i].length - edits[i].range.count
        }
    }

    /// Where `off` ends up. An offset where text is inserted stays before it, or goes after it
    /// with `afterInsertions`; one inside a replaced range stays within the new text.
    public func map(_ off: Int, afterInsertions: Bool = false) -> Int {
        let i = edits.partitionPoint { $0.range.lowerBound < off }
        var out = off
        if i > 0 {
            let e = edits[i - 1]
            if off < e.range.upperBound { return e.range.lowerBound + e.delta + min(off - e.range.lowerBound, e.length) }
            out += e.delta + e.length - e.range.count
        }
        if afterInsertions, i < edits.count, edits[i].range == off..<off { out += edits[i].length }
        return out
    }

    public func map(_ s: Selection, afterInsertions: Bool = false) -> Selection {
        Selection(anchor: map(s.anchor, afterInsertions: afterInsertions), head: map(s.head, afterInsertions: afterInsertions))
    }
}

public enum EditKind: Equatable {
    case typing, deleteBackward, deleteForward, other
}

/// Document text plus selections and undo history, held by the Rust core.
/// Use from one thread at a time (the main thread once a window shows the document).
public final class TextModel {
    private let box: ModelBox
    private var cachedTable: PieceTable?
    private var currentSelections: [Selection] = [Selection(0)]

    /// The current text. Cheap to read repeatedly; refreshed after each change.
    public var table: PieceTable {
        if let t = cachedTable { return t }
        let t = PieceTable(raw: withExtendedLifetime(box) { lw_model_table(box.raw) })
        cachedTable = t
        return t
    }

    public var selections: [Selection] {
        get { currentSelections }
        set {
            let s = newValue.isEmpty ? [Selection(0)] : newValue
            let c = s.map { LWSelection(anchor: cSize($0.anchor), head: cSize($0.head)) }
            withExtendedLifetime(box) { _ = lw_model_set_selections(box.raw, c, c.count) }
            currentSelections = s
        }
    }

    /// Increments on every text change.
    public private(set) var generation = 0
    /// Identifies the current text state (restored by undo), for "dirty" tracking.
    public private(set) var stateID = 0
    public private(set) var canUndo = false
    public private(set) var canRedo = false
    /// Blocks all user edits, including pending replace-all work. A disk reload can still reset the model.
    public var isReadOnly = false

    public var maxUndoLevels: Int {
        get { withExtendedLifetime(box) { lw_model_max_undo_levels(box.raw) } }
        set { withExtendedLifetime(box) { lw_model_set_max_undo_levels(box.raw, cSize(newValue)) } }
    }

    public var onChange: ((TextChange) -> Void)?

    public init(table: PieceTable = PieceTable()) {
        guard let raw = table.withRaw({ lw_model_new($0) }) else { fatalError("Rust core: cannot create a model") }
        box = ModelBox(raw)
        refresh()
    }

    /// Re-reads what a change may have altered.
    private func refresh() {
        cachedTable = nil
        withExtendedLifetime(box) {
            let st = lw_model_state(box.raw)
            generation = Int(st.generation)
            stateID = Int(st.state_id)
            canUndo = st.can_undo
            canRedo = st.can_redo
            let n = lw_model_selection_count(box.raw)
            let sels = [LWSelection](unsafeUninitializedCapacity: n) { buf, count in
                count = lw_model_copy_selections(box.raw, buf.baseAddress, n)
            }
            currentSelections = sels.isEmpty ? [Selection(0)] : sels.map { Selection(anchor: $0.anchor, head: $0.head) }
        }
    }

    private func changed(_ c: LWChange) {
        refresh()
        onChange?(TextChange(firstLine: c.first_line, oldLastLine: c.old_last_line, newLastLine: c.new_last_line))
    }

    /// Ends typing coalescing so the next edit starts a new undo step.
    public func breakUndoCoalescing() {
        withExtendedLifetime(box) { lw_model_break_undo_coalescing(box.raw) }
    }

    /// Replaces the whole text (e.g. revert) and clears history.
    public func reset(_ table: PieceTable) {
        var c = LWChange()
        let status = withExtendedLifetime(box) { table.withRaw { lw_model_reset(box.raw, $0, &c) } }
        precondition(status == LW_STATUS_OK, CoreError.last(status).message)
        changed(c)
    }

    /// Applies non-overlapping edits atomically. Returns each edit's inserted range in new coordinates
    /// (same order as `edits`).
    @discardableResult
    public func apply(_ edits: [TextEdit], kind: EditKind = .other, selectionsAfter: (([Range<Int>]) -> [Selection])? = nil) -> [Range<Int>] {
        guard !isReadOnly, !edits.isEmpty else { return [] }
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
        if edits.allSatisfy({ $0.range.isEmpty && $0.text.isEmpty }) { return inserted }

        var text: [UInt8] = []
        var batch: [LWEdit] = []
        batch.reserveCapacity(edits.count)
        for e in edits {
            precondition(e.range.lowerBound >= 0, "negative edit range")
            let offset = text.count
            text.append(contentsOf: e.text.utf8)
            batch.append(LWEdit(start: e.range.lowerBound, end: e.range.upperBound, text_offset: offset, text_len: text.count - offset))
        }
        // The app's closures only map the inserted ranges, so they can run before the edit is applied.
        let after = selectionsAfter.map { $0(inserted) }
        let sels = (after ?? []).map { LWSelection(anchor: cSize($0.anchor), head: cSize($0.head)) }
        var c = LWChange()
        var didChange = false
        let status = withExtendedLifetime(box) {
            lw_model_apply(box.raw, batch, batch.count, text, text.count, kind.code, sels, sels.count, after != nil, &c, &didChange)
        }
        guard status == LW_STATUS_OK else {
            // Overlapping ranges or a range inside a character: the model is unchanged.
            let message = CoreError.last(status).message
            assertionFailure("edit rejected: \(message)")
            NSLog("LightWrite: edit rejected: %@", message)
            return inserted
        }
        if didChange { changed(c) }
        return inserted
    }

    /// Replaces the whole text with a prebuilt table as one undoable step (used by replace-all).
    public func replaceAll(with newTable: PieceTable, selections newSelections: [Selection]) {
        guard !isReadOnly else { return }
        let sels = newSelections.map { LWSelection(anchor: cSize($0.anchor), head: cSize($0.head)) }
        var c = LWChange()
        let status = withExtendedLifetime(box) { newTable.withRaw { lw_model_replace_all(box.raw, $0, sels, sels.count, &c) } }
        precondition(status == LW_STATUS_OK, CoreError.last(status).message)
        changed(c)
    }

    public func undo() {
        guard !isReadOnly else { return }
        var c = LWChange()
        var didChange = false
        _ = withExtendedLifetime(box) { lw_model_undo(box.raw, &c, &didChange) }
        if didChange { changed(c) }
    }

    public func redo() {
        guard !isReadOnly else { return }
        var c = LWChange()
        var didChange = false
        _ = withExtendedLifetime(box) { lw_model_redo(box.raw, &c, &didChange) }
        if didChange { changed(c) }
    }
}

extension EditKind {
    var code: UInt8 {
        switch self {
        case .typing: UInt8(LW_EDIT_TYPING)
        case .deleteBackward: UInt8(LW_EDIT_DELETE_BACKWARD)
        case .deleteForward: UInt8(LW_EDIT_DELETE_FORWARD)
        case .other: UInt8(LW_EDIT_OTHER)
        }
    }
}
