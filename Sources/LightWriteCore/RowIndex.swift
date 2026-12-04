import CLightWriteFFI
import Foundation

/// Line <-> visual row index for word wrapping (row counts per line and a Fenwick tree), held by
/// the Rust core. Lines not measured yet count as one row. Use from one thread at a time.
public final class RowIndex {
    let raw: OpaquePointer

    public init(lineCount: Int) {
        guard let raw = lw_rows_new(cSize(lineCount)) else { fatalError("Rust core: cannot create a row index") }
        self.raw = raw
    }

    deinit { lw_rows_free(raw) }

    public var totalRows: Int { lw_rows_total(raw) }

    /// Lines measured so far, in order from the top.
    public var measuredUpTo: Int { lw_rows_measured_up_to(raw) }

    public func rowCount(ofLine line: Int) -> Int { lw_rows_row_count(raw, cSize(line)) }

    public func firstRow(ofLine line: Int) -> Int { lw_rows_first_row(raw, cSize(line)) }

    /// (line, sub-row) of a visual row; past the end, the last row.
    public func position(ofRow row: Int) -> (line: Int, sub: Int) {
        let p = lw_rows_position(raw, cSize(row))
        return (p.line, p.sub)
    }

    public func setRowCount(_ line: Int, _ count: Int) { lw_rows_set_row_count(raw, cSize(line), cSize(count)) }

    /// `lineCount` lines of one row, nothing measured.
    public func reset(lineCount: Int) { lw_rows_reset(raw, cSize(lineCount)) }

    /// Sets the layout parameters and widths the counts are for, so counts set before the first
    /// `measure` are kept. Forgets every count if they differ from before.
    public func configure(params: LayoutParams, widths: WidthTable) {
        var p = params.c
        _ = WidthProvider.table(widths).withSource { lw_rows_configure(raw, &p, $0) }
    }

    /// Follows an edit (`table` is the text after it): changed lines are measured now, up to
    /// 20,000; beyond that they are left to `measure`.
    public func apply(_ change: TextChange, table: PieceTable, params: LayoutParams, widths: WidthTable) {
        var p = params.c
        _ = table.withRaw { t in
            WidthProvider.table(widths).withSource {
                lw_rows_apply_change(raw, cSize(change.firstLine), cSize(change.oldLastLine), cSize(change.newLastLine), t, &p, $0)
            }
        }
    }

    /// Measures lines from `measuredUpTo`, at most `maxLines`, for about `budget` seconds (nil: no limit).
    @discardableResult
    public func measure(table: PieceTable, params: LayoutParams, widths: WidthTable, maxLines: Int = .max,
                        budget: TimeInterval? = nil) -> Int {
        var p = params.c
        return table.withRaw { t in
            WidthProvider.table(widths).withSource { lw_rows_measure(raw, t, &p, $0, cSize(maxLines), budget ?? -1) }
        }
    }
}
