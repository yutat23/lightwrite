import AppKit

/// Column ruler above the editor. One column is one half-width character (the page-guide unit);
/// a number marks every tenth column boundary. Follows horizontal scroll and highlights the caret column.
final class RulerView: NSView {
    static let height: CGFloat = 18
    weak var editor: EditorView?

    override var isFlipped: Bool { true }
    override var isOpaque: Bool { true }

    override func draw(_ dirtyRect: NSRect) {
        guard let editor, let ctx = NSGraphicsContext.current?.cgContext else { return }
        let theme = editor.theme
        let h = bounds.height
        ctx.setFillColor(theme.color(theme.gutterBackground).cgColor)
        ctx.fill(dirtyRect)
        ctx.setFillColor(theme.color(theme.gutterBorder).cgColor)
        ctx.fill(NSRect(x: 0, y: h - 1, width: bounds.width, height: 1))

        let textLeft = editor.settings.showLineNumbers ? editor.gutterWidth : 0
        if textLeft > 0 { ctx.fill(NSRect(x: textLeft - 1, y: 0, width: 1, height: h)) }

        ctx.saveGState()
        ctx.clip(to: NSRect(x: textLeft, y: 0, width: max(0, bounds.width - textLeft), height: h))

        let hw = editor.halfWidth
        let origin = editor.textOriginX - editor.hScroll  // x of column boundary 0

        // Caret column: the half-width column the next character would occupy.
        if let caretX = caretX(editor) {
            ctx.setFillColor(theme.color(theme.selection).cgColor)
            ctx.fill(NSRect(x: round(caretX), y: 0, width: max(1, round(hw)), height: h - 1))
        }

        let first = max(0, Int(floor((dirtyRect.minX - origin) / hw)) - 1)
        let last = Int(ceil((dirtyRect.maxX - origin) / hw)) + 1
        guard last >= first else { ctx.restoreGState(); return }
        let fg = theme.color(theme.gutterForeground)
        ctx.setFillColor(fg.cgColor)
        for col in first...last {
            let x = floor(origin + CGFloat(col) * hw)
            let len: CGFloat = col % 10 == 0 ? h - 3 : col % 5 == 0 ? 6 : 3
            ctx.fill(NSRect(x: x, y: h - 1 - len, width: 1, height: len))
        }

        // Labels at every tenth boundary (drawn right of the tick).
        ctx.textMatrix = CGAffineTransform(scaleX: 1, y: -1)
        let font = NSFont.monospacedDigitSystemFont(ofSize: 9, weight: .regular)
        let attrs: [NSAttributedString.Key: Any] = [.font: font, .foregroundColor: fg]
        let baseline = 2 + font.ascender
        // Start a little left of the dirty region: a label is wider than one column.
        var col = max(10, ((first - 4) / 10) * 10)
        while col <= last + 10 {
            let x = floor(origin + CGFloat(col) * hw)
            let line = CTLineCreateWithAttributedString(NSAttributedString(string: String(col), attributes: attrs))
            ctx.textPosition = CGPoint(x: x + 2, y: baseline)
            CTLineDraw(line, ctx)
            col += 10
        }
        ctx.restoreGState()
    }

    private func caretX(_ editor: EditorView) -> CGFloat? {
        if let r = editor.rect {
            return editor.textOriginX + CGFloat(r.headCell.rounded()) * editor.cellWidth - editor.hScroll
        }
        guard let s = editor.model.selections.last else { return nil }
        return editor.caretPoint(s.head).x
    }
}
