import AppKit
import LightWriteCore

protocol EditorViewDelegate: AnyObject {
    func editorDidFocus(_ editor: EditorView)
    func editorDidChangeText(_ editor: EditorView, change: TextChange)
    func editorDidChangeSelection(_ editor: EditorView)
}

/// Rectangular (box) selection in line / cell coordinates.
struct RectSelection: Equatable {
    var anchorLine: Int
    var anchorCell: Double
    var headLine: Int
    var headCell: Double

    var lines: ClosedRange<Int> { min(anchorLine, headLine)...max(anchorLine, headLine) }
    var cells: (Int, Int) {
        let a = Int(min(anchorCell, headCell).rounded()), b = Int(max(anchorCell, headCell).rounded())
        return (a, b)
    }
}

/// IME composition state. `start` is the model byte offset where the composition is shown.
struct MarkedState {
    var text: String
    var selected: NSRange  // UTF-16, relative to `text`
    var start: Int
    var clauses: [NSRange] = []
}

/// Document scroll view: an empty, sized document view for scrolling plus the editor drawn on top.
final class EditorScrollView: NSScrollView {
    let sizer = FlippedView()
    weak var editor: EditorView?

    override init(frame: NSRect) {
        super.init(frame: frame)
        documentView = sizer
        hasVerticalScroller = true
        hasHorizontalScroller = true
        autohidesScrollers = true
        scrollerStyle = .overlay
        drawsBackground = false
        contentView.postsBoundsChangedNotifications = true
        automaticallyAdjustsContentInsets = false
        contentInsets = NSEdgeInsetsZero
        horizontalScrollElasticity = .automatic
    }

    required init?(coder: NSCoder) { fatalError() }

    func install(_ editor: EditorView) {
        self.editor = editor
        addSubview(editor, positioned: .above, relativeTo: contentView)
        editor.scrollView = self
    }

    override func tile() {
        super.tile()
        if let editor {
            // Keep the editor above the clip view but below the scrollers (AppKit may re-add them on top).
            if let scroller = verticalScroller ?? horizontalScroller,
               let ei = subviews.firstIndex(of: editor), let si = subviews.firstIndex(of: scroller), ei > si {
                let focused = window?.firstResponder === editor
                addSubview(editor, positioned: .below, relativeTo: scroller)
                if focused { window?.makeFirstResponder(editor) }
            }
            editor.frame = contentView.frame
            editor.viewportDidResize()
        }
    }
}

final class FlippedView: NSView {
    override var isFlipped: Bool { true }
}

final class EditorView: NSView {
    let model: TextModel
    let layout: EditorLayout
    weak var scrollView: EditorScrollView?
    weak var delegate: EditorViewDelegate?

    var highlighter: SyntaxHighlighter? {
        didSet { rowCache.removeAll(); highlightPending = false; needsDisplay = true }
    }
    private(set) var settings = SettingsStore.shared.settings
    var theme: Theme = SettingsStore.shared.theme(dark: false) {
        didSet {
            rowCache.removeAll()
            symbolCache.removeAll()
            tokenPalette = EditorView.palette(theme)
            needsDisplay = true
        }
    }
    /// Colors of `TokenType.allCases`.
    private(set) lazy var tokenPalette = EditorView.palette(theme)
    private static func palette(_ theme: Theme) -> [CGColor] {
        TokenType.allCases.map { (theme.tokenColor($0) ?? theme.color(theme.foreground)).cgColor }
    }
    var languageName: String?
    var softTabs = false
    var wrapEnabled = false {
        didSet { if wrapEnabled != oldValue { applyLayoutParams() } }
    }

    // Selection extras
    var rect: RectSelection?
    var verticalGoal: [Double]?
    var marked: MarkedState?

    // Search highlights
    var findMatches: [Range<Int>] = []
    var findGeneration = -1
    var currentFindMatch: Range<Int>?

    /// The pair of brackets at the caret, for the text and caret it was looked up for.
    var bracketCache: (generation: Int, caret: Int, pair: BracketPair?)?
    /// Finds the selected word elsewhere, for the text it was made from.
    var wordMatcher: (word: String, matcher: Matcher)?

    // Caret blink
    var caretOn = true
    private var blinkTimer: Timer?

    // Rendering
    var rowCache: [RowKey: RowRender] = [:]
    var symbolCache: [String: CTLine] = [:]
    var highlightPending = false
    let topInset: CGFloat = 4
    let textInset: CGFloat = 8
    private(set) var gutterWidth: CGFloat = 0

    // Mouse drag state
    var dragAnchor: Selection?
    var dragGranularity = 1
    var dragMode: DragMode = .none
    var autoscrollTimer: Timer?
    var lastDragEvent: NSEvent?

    enum DragMode { case none, text, rect, gutter }

    init(model: TextModel, metrics: FontMetrics, widths: CellWidthTable) {
        self.model = model
        layout = EditorLayout(model: model, metrics: metrics, widths: widths, params: metrics.params(tabWidth: SettingsStore.shared.settings.tabWidth))
        super.init(frame: .zero)
        wantsLayer = true
        layerContentsRedrawPolicy = .onSetNeedsDisplay
        layout.onMeasure = { [weak self] in self?.measureRows($0) }
        registerForDraggedTypes([.fileURL, .string])
        updateGutterWidth()
    }

    required init?(coder: NSCoder) { fatalError() }

    deinit {
        blinkTimer?.invalidate()
        autoscrollTimer?.invalidate()
    }

    override var isFlipped: Bool { true }
    override var isOpaque: Bool { true }
    override var acceptsFirstResponder: Bool { true }
    override func becomeFirstResponder() -> Bool {
        delegate?.editorDidFocus(self)
        restartBlink()
        needsDisplay = true
        return true
    }
    override func resignFirstResponder() -> Bool { blinkTimer?.invalidate(); caretOn = true; needsDisplay = true; return true }

    // MARK: Configuration

    var metrics: FontMetrics { layout.metrics }
    var lineHeight: CGFloat { layout.metrics.lineHeight }
    var cellWidth: CGFloat { layout.metrics.cellWidth }
    var halfWidth: CGFloat { layout.metrics.halfWidth }
    var cellsPerHalf: Int { layout.params.asciiWidth }

    func apply(settings s: AppSettings, metrics: FontMetrics, widths: CellWidthTable, dark: Bool) {
        settings = s
        theme = SettingsStore.shared.theme(dark: dark)
        softTabs = s.softTabs(for: languageName)
        if widths !== layout.widths {
            verticalGoal = nil
            // Keep the selected byte ranges if a font change invalidates the box's x coordinates.
            if metrics.proportional || layout.metrics.proportional { rect = nil }
        }
        layout.configure(metrics: metrics, widths: widths, params: currentParams(using: metrics))
        rowCache.removeAll()
        symbolCache.removeAll()
        updateGutterWidth()
        updateDocumentSize()
        restartBlink()
        needsDisplay = true
    }

    func currentParams(using newMetrics: FontMetrics? = nil) -> LayoutParams {
        let m = newMetrics ?? metrics
        let tab = settings.tabWidth(for: languageName)
        guard wrapEnabled else { return m.params(tabWidth: tab) }
        let w = bounds.width - textOriginX - textInset - 14
        return m.params(tabWidth: tab, wrapColumns: max(20 * m.cellsPerSpace, Int(w / m.cellWidth)))
    }

    func applyLayoutParams() {
        let anchor = topVisibleLine()
        layout.configure(metrics: layout.metrics, widths: layout.widths, params: currentParams())
        rowCache.removeAll()
        updateDocumentSize()
        scrollToLine(anchor.line, subOffset: 0)
        needsDisplay = true
    }

    func viewportDidResize() {
        if wrapEnabled && !inLiveResize && currentParams() != layout.params {
            applyLayoutParams()
        } else {
            updateDocumentSize()
        }
        needsDisplay = true
    }

    override func viewDidEndLiveResize() {
        super.viewDidEndLiveResize()
        if wrapEnabled && currentParams() != layout.params { applyLayoutParams() }
    }

    // MARK: Geometry

    var scrollOrigin: NSPoint { scrollView?.contentView.bounds.origin ?? .zero }
    var textOriginX: CGFloat { (settings.showLineNumbers ? gutterWidth : 0) + textInset }
    /// Horizontal scroll applied to text (none when wrapping).
    var hScroll: CGFloat { wrapEnabled ? 0 : scrollOrigin.x }

    func updateGutterWidth() {
        let digits = max(3, String(model.table.lineCount).count)
        let w = ceil((CGFloat(digits) + 2.2) * metrics.digitWidth)
        if w != gutterWidth {
            gutterWidth = w
            if wrapEnabled && currentParams() != layout.params { applyLayoutParams() }
        }
    }

    func updateDocumentSize() {
        guard let sv = scrollView else { return }
        let visible = sv.contentView.bounds.size
        var h = CGFloat(layout.totalRows) * lineHeight + topInset * 2
        if settings.scrollPastEnd { h += max(0, visible.height - lineHeight * 3) }
        let w = wrapEnabled ? visible.width : max(visible.width, textOriginX + CGFloat(layout.maxCells) * cellWidth + halfWidth * 4 + textInset)
        let size = NSSize(width: w, height: max(h, visible.height))
        if sv.sizer.frame.size != size { sv.sizer.setFrameSize(size) }
    }

    func rowY(_ row: Int) -> CGFloat { CGFloat(row) * lineHeight + topInset - scrollOrigin.y }

    func lineStart(_ line: Int) -> Int { model.table.lineStart(line) }

    /// Relative byte in the displayed line for a model offset (accounting for marked text).
    func displayByte(line: Int, modelOffset: Int) -> Int {
        var rel = modelOffset - lineStart(line)
        if let ov = layout.overlay, ov.line == line, rel >= ov.at { rel += ov.bytes.count }
        return rel
    }

    func modelOffset(line: Int, displayByte rel: Int) -> Int {
        var r = rel
        if let ov = layout.overlay, ov.line == line {
            if r >= ov.at + ov.bytes.count { r -= ov.bytes.count } else if r > ov.at { r = ov.at }
        }
        return min(model.table.length, lineStart(line) + r)
    }

    struct VisualPos {
        var line: Int
        var row: Int  // visual row
        var sub: Int
        var cell: Int  // absolute cell in line
        var cellInRow: Int
    }

    func visualPos(display rel: Int, line: Int) -> VisualPos {
        let e = layout.entry(line)
        let (cell, sub) = layout.cellAndRow(e, byte: rel)
        return VisualPos(line: line, row: layout.firstRow(ofLine: line) + sub, sub: sub, cell: cell,
                         cellInRow: cell - e.layout.rows[sub].cell)
    }

    func visualPos(of offset: Int) -> VisualPos {
        let line = model.table.line(at: offset)
        return visualPos(display: displayByte(line: line, modelOffset: offset), line: line)
    }

    /// Point (view coordinates) of the caret position for `offset`.
    func caretPoint(_ offset: Int) -> NSPoint {
        let v = visualPos(of: offset)
        return NSPoint(x: textOriginX + CGFloat(v.cellInRow) * cellWidth - hScroll, y: rowY(v.row))
    }

    /// Visual row and fractional cell (relative to the row start) under a view point.
    func rowAndCell(at p: NSPoint) -> (row: Int, cell: Double) {
        let docY = p.y + scrollOrigin.y - topInset
        let row = max(0, min(layout.totalRows - 1, Int(floor(docY / lineHeight))))
        let cell = Double((p.x + hScroll - textOriginX) / cellWidth)
        return (row, cell)
    }

    /// Model offset closest to a view point.
    func offset(at p: NSPoint) -> Int {
        let docY = p.y + scrollOrigin.y - topInset
        if docY < 0 { return 0 }
        if Int(floor(docY / lineHeight)) >= layout.totalRows { return model.table.length }
        let (row, cell) = rowAndCell(at: p)
        let (line, sub) = layout.position(ofRow: row)
        let e = layout.entry(line)
        let rel = layout.byte(e, row: sub, cell: max(0, cell) + Double(e.layout.rows[sub].cell))
        return modelOffset(line: line, displayByte: rel)
    }

    /// Line and absolute cell under a point (for rectangular selection).
    func lineAndCell(at p: NSPoint) -> (line: Int, cell: Double) {
        let (row, cell) = rowAndCell(at: p)
        let (line, sub) = layout.position(ofRow: row)
        let e = layout.entry(line)
        return (line, max(0, cell) + Double(e.layout.rows[sub].cell))
    }

    func visibleRows() -> Range<Int> {
        let y = scrollOrigin.y - topInset
        let first = max(0, Int(floor(y / lineHeight)))
        let last = min(layout.totalRows, Int(ceil((y + bounds.height) / lineHeight)) + 1)
        return first..<max(first, last)
    }

    func topVisibleLine() -> (line: Int, sub: Int) {
        layout.position(ofRow: visibleRows().lowerBound)
    }

    // MARK: Scrolling

    func scroll(to p: NSPoint) {
        guard let sv = scrollView else { return }
        let maxY = max(0, sv.sizer.frame.height - sv.contentView.bounds.height)
        let maxX = max(0, sv.sizer.frame.width - sv.contentView.bounds.width)
        let q = NSPoint(x: max(0, min(maxX, p.x)), y: max(0, min(maxY, p.y)))
        sv.contentView.scroll(to: q)
        sv.reflectScrolledClipView(sv.contentView)
        needsDisplay = true
    }

    func scrollToLine(_ line: Int, subOffset: Int) {
        let row = layout.firstRow(ofLine: min(line, model.table.lineFeeds)) + subOffset
        scroll(to: NSPoint(x: scrollOrigin.x, y: CGFloat(row) * lineHeight))
    }

    /// Scrolls minimally so that `offset` is visible (centered if far away).
    func scrollToVisible(_ offset: Int, center: Bool = false) {
        guard let sv = scrollView else { return }
        updateDocumentSize()
        let v = visualPos(of: offset)
        let vis = sv.contentView.bounds
        var origin = vis.origin
        let y = CGFloat(v.row) * lineHeight + topInset
        if center || y < vis.minY - lineHeight * 10 || y > vis.maxY + lineHeight * 10 {
            origin.y = y - vis.height / 2
        } else if y < vis.minY + topInset {
            origin.y = y - topInset
        } else if y + lineHeight > vis.maxY - topInset {
            origin.y = y + lineHeight + topInset - vis.height
        }
        if !wrapEnabled {
            let x = textOriginX + CGFloat(v.cell) * cellWidth
            let left = vis.minX + textOriginX
            let right = vis.maxX - halfWidth * 2
            if x < left { origin.x = max(0, x - textOriginX - halfWidth * 8) } else if x > right { origin.x = x - vis.width + halfWidth * 8 }
        }
        if origin != vis.origin { scroll(to: origin) }
    }

    func scrollToCaret() {
        if let s = model.selections.last { scrollToVisible(s.head) }
    }

    override func scrollWheel(with event: NSEvent) {
        scrollView?.scrollWheel(with: event)
    }

    func scrollDidChange() {
        needsDisplay = true
    }

    /// Lines measured above the view move the text: keeps its top row where it was, to the pixel.
    private func measureRows(_ measure: () -> Void) {
        let topRow = visibleRows().lowerBound
        let top = layout.position(ofRow: topRow)
        measure()
        updateDocumentSize()
        let moved = layout.firstRow(ofLine: top.line) + top.sub - topRow
        if moved != 0 { scroll(to: NSPoint(x: scrollOrigin.x, y: scrollOrigin.y + CGFloat(moved) * lineHeight)) }
        needsDisplay = true
    }

    // MARK: Changes

    func textDidChange(_ change: TextChange) {
        layout.apply(change)
        highlighter?.apply(change)
        adjustRowCache(change)
        updateGutterWidth()
        updateDocumentSize()
        restartBlink()
        needsDisplay = true
        postAccessibility(.valueChanged)
        postAccessibility(.selectedTextChanged)
        delegate?.editorDidChangeText(self, change: change)
        delegate?.editorDidChangeSelection(self)
    }

    func selectionDidChange() {
        restartBlink()
        needsDisplay = true
        postAccessibility(.selectedTextChanged)
        delegate?.editorDidChangeSelection(self)
    }

    /// Sets selections (sorted and merged) and notifies.
    func setSelections(_ sels: [Selection], keepRect: Bool = false, scroll: Bool = true) {
        if !keepRect { rect = nil }
        model.selections = normalized(sels)
        model.breakUndoCoalescing()
        if scroll { scrollToCaret() }
        selectionDidChange()
    }

    func normalized(_ sels: [Selection]) -> [Selection] {
        let len = model.table.length
        let clamped = sels.map { Selection(anchor: max(0, min($0.anchor, len)), head: max(0, min($0.head, len))) }
        guard clamped.count > 1 else { return clamped }
        let primary = clamped.last!
        var sorted = clamped.sorted { $0.range.lowerBound < $1.range.lowerBound }
        var out: [Selection] = []
        for s in sorted {
            if let last = out.last, s.range.lowerBound < last.range.upperBound || (s.range == last.range) {
                let merged = min(last.range.lowerBound, s.range.lowerBound)..<max(last.range.upperBound, s.range.upperBound)
                out[out.count - 1] = last.anchor <= last.head ? Selection(anchor: merged.lowerBound, head: merged.upperBound)
                    : Selection(anchor: merged.upperBound, head: merged.lowerBound)
            } else {
                out.append(s)
            }
        }
        // Keep the primary selection last.
        if let i = out.firstIndex(where: { $0.range.contains(primary.head) || $0.range.upperBound == primary.head }) {
            let p = out.remove(at: i)
            out.append(p)
        }
        sorted = out
        return sorted
    }

    // MARK: Caret blink

    func restartBlink() {
        blinkTimer?.invalidate()
        caretOn = true
        guard settings.caretBlink, window?.firstResponder === self else { return }
        blinkTimer = Timer.scheduledTimer(withTimeInterval: 0.55, repeats: true) { [weak self] _ in
            guard let self else { return }
            self.caretOn.toggle()
            self.invalidateCarets()
        }
    }

    func invalidateCarets() {
        let carets = visibleSelections(visibleRows())
        if carets.count > 50 { needsDisplay = true; return }
        for s in carets {
            let p = caretPoint(s.head)
            setNeedsDisplay(NSRect(x: p.x - 2, y: p.y, width: 6, height: lineHeight))
        }
    }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        if window != nil { restartBlink() }
    }
}
