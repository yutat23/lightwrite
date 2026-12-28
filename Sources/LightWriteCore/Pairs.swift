import CLightWriteFFI
import Foundation

/// Byte ranges of an opening bracket and the one closing it.
public struct BracketPair: Equatable, Sendable {
    public var open: Range<Int>
    public var close: Range<Int>

    /// The pair one of whose brackets touches `caret`, searching up to `limit` bytes.
    public static func matching(_ t: PieceTable, at caret: Int, limit: Int) -> BracketPair? {
        pair { out in t.withRaw { lw_pairs_matching($0, cSize(caret), cSize(limit), out) } }
    }

    /// The innermost pair with `r` between its brackets, searching up to `limit` bytes each way.
    public static func enclosing(_ t: PieceTable, _ r: Range<Int>, limit: Int) -> BracketPair? {
        pair { out in t.withRaw { lw_pairs_enclosing($0, cSize(r.lowerBound), cSize(r.upperBound), cSize(limit), out) } }
    }

    private static func pair(_ find: (UnsafeMutablePointer<LWBracketPair>) -> Bool) -> BracketPair? {
        var p = LWBracketPair()
        return find(&p) ? BracketPair(open: p.open_start..<p.open_end, close: p.close_start..<p.close_end) : nil
    }
}

/// Edits planned by the core, with the selections after them.
private struct PlannedEdits: Decodable {
    struct Edit: Decodable {
        let start, end: Int
        let text: String
        init(from decoder: Decoder) throws {
            var c = try decoder.unkeyedContainer()
            (start, end, text) = try (c.decode(Int.self), c.decode(Int.self), c.decode(String.self))
        }
    }
    let edits: [Edit]
    let selections: [[Int]]
}

extension TextModel {
    /// Types `text` with automatic pairs; empty means backspace. False (nothing done) if it is an
    /// ordinary edit.
    public func typePairs(_ text: String) -> Bool {
        apply(kind: text.isEmpty ? .deleteBackward : .typing) { t, sels, n, ctx, cb in
            withString(text) { lw_pairs_type(t, sels, n, $0, ctx, cb) }
        }
    }

    /// Joins the selected lines, or each caret's line with the next. False if there is nothing to join.
    public func joinLines() -> Bool {
        apply(kind: .other) { lw_lines_join($0, $1, $2, $3, $4) }
    }

    /// Removes blanks at line ends and adds a line break at the end of the text. False if the text
    /// is already so.
    @discardableResult
    public func tidy(trim: Bool, finalNewline: Bool) -> Bool {
        apply(kind: .other) { lw_lines_tidy($0, $1, $2, trim, finalNewline, $3, $4) }
    }

    private func apply(kind: EditKind, _ plan: (OpaquePointer, [LWSelection], Int, UnsafeMutableRawPointer?, LWBytesCallback?) -> LWStatus) -> Bool {
        guard !isReadOnly else { return false }
        let items = selections.map { LWSelection(anchor: cSize($0.anchor), head: cSize($0.head)) }
        guard let data = try? output({ ctx, cb in table.withRaw { plan($0, items, items.count, ctx, cb) } }),
              let planned = try? JSONDecoder().decode(PlannedEdits?.self, from: data) else { return false }
        let after = planned.selections.map { Selection(anchor: $0[0], head: $0[1]) }
        if planned.edits.isEmpty {
            selections = after  // only carets move, over a closing bracket
        } else {
            apply(planned.edits.map { TextEdit($0.start..<$0.end, $0.text) }, kind: kind) { _ in after }
        }
        return true
    }
}
