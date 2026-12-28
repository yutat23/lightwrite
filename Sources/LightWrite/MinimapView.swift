import AppKit
import LightWriteCore

/// Miniature overview of the document beside the editor. Each line is drawn as colored blocks
/// (one block per run of non-blank characters, colored by syntax). Click or drag to scroll.
final class MinimapView: NSView {
    weak var editor: EditorView?

    static let width: CGFloat = 110
    /// Vertical pitch of one line and horizontal size of one half-width character, in points.
    private let linePitch: CGFloat = 2.5
    private let charWidth: CGFloat = 1.2
    private let maxChars = 160

    /// Runs of one color in a line: (start cell, cells, token color index; 255 = plain text).
    private typealias Blocks = [(Int32, Int32, UInt8)]
    /// Cached blocks per line, with the syntax state they were colored from.
    private var cache: [Int: (state: UInt8?, blocks: Blocks)] = [:]
    private var dragOffset: CGFloat?

    override var isFlipped: Bool { true }
    override var isOpaque: Bool { true }

    /// Keeps the lines outside an edit, under their new numbers.
    func adjust(_ change: TextChange) {
        needsDisplay = true
        if change.lineDelta == 0 {
            let changed = change.firstLine...change.newLastLine
            for line in changed.count < cache.count ? Array(changed) : cache.keys.filter(changed.contains) { cache[line] = nil }
            return
        }
        var kept: [Int: (state: UInt8?, blocks: Blocks)] = [:]
        kept.reserveCapacity(cache.count)
        for (line, e) in cache {
            if line < change.firstLine { kept[line] = e } else if line > change.oldLastLine { kept[line + change.lineDelta] = e }
        }
        cache = kept
    }

    func invalidateAll() {
        cache.removeAll()
        needsDisplay = true
    }

    // MARK: Geometry

    private var lineCount: Int { editor?.model.table.lineCount ?? 1 }
    private var capacity: Int { max(1, Int(bounds.height / linePitch)) }

    /// Editor lines visible now: (first line, number of lines).
    private func editorViewport() -> (Int, Int) {
        guard let ed = editor else { return (0, 1) }
        let rows = ed.visibleRows()
        let first = ed.layout.position(ofRow: rows.lowerBound).line
        let last = ed.layout.position(ofRow: max(rows.lowerBound, rows.upperBound - 1)).line
        return (first, max(1, last - first + 1))
    }

    /// First document line shown at the top of the minimap (scrolls proportionally for long documents).
    private func firstLine(viewport: (Int, Int)) -> Int {
        let n = lineCount
        guard n > capacity else { return 0 }
        let scrollable = max(1, n - viewport.1)
        let fraction = min(1, Double(viewport.0) / Double(scrollable))
        return Int(Double(n - capacity) * fraction)
    }

    // MARK: Drawing

    override func draw(_ dirtyRect: NSRect) {
        guard let ctx = NSGraphicsContext.current?.cgContext, let ed = editor else { return }
        let theme = ed.theme
        ctx.setFillColor(theme.color(theme.background).cgColor)
        ctx.fill(bounds)
        ctx.setFillColor(theme.color(theme.gutterBorder).cgColor)
        ctx.fill(NSRect(x: 0, y: 0, width: 1, height: bounds.height))

        let viewport = editorViewport()
        let top = firstLine(viewport: viewport)
        let end = min(lineCount, top + capacity + 1)
        // Compute syntax states for the shown lines a little at a time, then redraw with colors.
        if let hl = ed.highlighter, hl.validLines <= end,
           !hl.advance(ed.model.table, to: end, budget: 0.004) || hl.validLines > end {
            DispatchQueue.main.async { [weak self] in self?.needsDisplay = true }
        }
        let fg = theme.color(theme.foreground).withAlphaComponent(0.45).cgColor
        let palette: [CGColor] = TokenType.allCases.map {
            (theme.tokenColor($0) ?? theme.color(theme.foreground)).withAlphaComponent(0.8).cgColor
        }
        let h = max(1, linePitch - 1)
        let left: CGFloat = 6
        for line in top..<end {
            let y = CGFloat(line - top) * linePitch
            if y > dirtyRect.maxY { break }
            if y + linePitch < dirtyRect.minY { continue }
            for (start, cells, color) in blocks(line) {
                ctx.setFillColor(color == 255 ? fg : palette[Int(color)])
                ctx.fill(NSRect(x: left + CGFloat(start) * charWidth, y: y, width: max(1, CGFloat(cells) * charWidth), height: h))
            }
        }

        // Visible region.
        let vy = CGFloat(viewport.0 - top) * linePitch
        let vh = max(linePitch * 2, CGFloat(viewport.1) * linePitch)
        let region = NSRect(x: 1, y: vy, width: bounds.width - 1, height: vh)
        ctx.setFillColor(theme.color(theme.foreground).withAlphaComponent(0.08).cgColor)
        ctx.fill(region)
        ctx.setFillColor(theme.color(theme.foreground).withAlphaComponent(0.18).cgColor)
        ctx.fill(NSRect(x: 1, y: vy, width: bounds.width - 1, height: 1))
        ctx.fill(NSRect(x: 1, y: vy + vh - 1, width: bounds.width - 1, height: 1))
    }

    /// Runs of non-blank characters in a line, in half-width character columns.
    private func blocks(_ line: Int) -> Blocks {
        guard let ed = editor else { return [] }
        let state = ed.highlighter?.state(atLine: line)
        // Without a known state the old colors stay until it is computed.
        if let e = cache[line], state == nil || e.state == state { return e.blocks }
        let t = ed.model.table
        let r = t.lineRange(line)
        let bytes = t.bytes(in: r.lowerBound..<min(r.upperBound, r.lowerBound + maxChars * 3))
        var tokens: [Token] = []
        if let hl = ed.highlighter, state != nil {
            tokens = bytes.withUnsafeBufferPointer { hl.tokens($0, line: line) }
        }
        let tab = ed.layout.params.tabWidth
        var out: Blocks = []
        var col = 0
        var runStart = -1
        var runColor: UInt8 = 255
        var tk = 0
        bytes.withUnsafeBufferPointer { p in
            guard let base = p.baseAddress else { return }
            var i = 0
            while i < p.count && col < maxChars {
                let (v, len) = decodeUTF8(base, i, p.count)
                while tk < tokens.count && tokens[tk].range.upperBound <= i { tk += 1 }
                var color: UInt8 = 255
                if tk < tokens.count && tokens[tk].range.lowerBound <= i {
                    color = tokens[tk].type.index
                }
                let w = v == 9 ? tab - col % tab : (CharWidth.isWide(v) ? 2 : (CharWidth.isZeroWidth(v) ? 0 : 1))
                let blank = v == 32 || v == 9 || v == 0x3000
                if blank || color != runColor {
                    if runStart >= 0 { out.append((Int32(runStart), Int32(col - runStart), runColor)) }
                    runStart = blank ? -1 : col
                    runColor = color
                } else if runStart < 0 {
                    runStart = col
                }
                col += w
                i += len
            }
        }
        if runStart >= 0 { out.append((Int32(runStart), Int32(col - runStart), runColor)) }
        // Lines whose highlight state is not computed yet are redrawn later with colors.
        if ed.highlighter != nil && state == nil { return out }
        if cache.count > 20_000 { cache.removeAll() }
        cache[line] = (state, out)
        return out
    }

    // MARK: Mouse

    override func mouseDown(with event: NSEvent) {
        let p = convert(event.locationInWindow, from: nil)
        let viewport = editorViewport()
        let top = firstLine(viewport: viewport)
        let vy = CGFloat(viewport.0 - top) * linePitch
        let vh = CGFloat(viewport.1) * linePitch
        if p.y >= vy && p.y <= vy + vh {
            dragOffset = p.y - vy  // grab the visible region
        } else {
            dragOffset = vh / 2  // jump so the clicked line is centered
            scrollEditor(toRegionTop: p.y - vh / 2)
        }
    }

    override func mouseDragged(with event: NSEvent) {
        guard let off = dragOffset else { return }
        let p = convert(event.locationInWindow, from: nil)
        scrollEditor(toRegionTop: p.y - off)
    }

    override func mouseUp(with event: NSEvent) { dragOffset = nil }

    /// Scrolls the editor so the visible-region box starts at minimap y `regionTop`.
    private func scrollEditor(toRegionTop regionTop: CGFloat) {
        guard let ed = editor else { return }
        let viewport = editorViewport()
        let n = lineCount
        var line: Int
        if n <= capacity {
            line = Int(regionTop / linePitch)
        } else {
            // Invert the proportional mapping: region top = (first - top) * pitch, top = (n - cap) * first / (n - vis).
            let scrollable = Double(max(1, n - viewport.1))
            let k = Double(n - capacity) / scrollable
            line = Int((Double(regionTop) / Double(linePitch)) / max(0.0001, 1 - k))
        }
        line = max(0, min(n - 1, line))
        ed.scrollToLine(line, subOffset: 0)
        needsDisplay = true
    }

    override func scrollWheel(with event: NSEvent) {
        editor?.scrollWheel(with: event)
    }
}
