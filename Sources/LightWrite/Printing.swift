import AppKit
import LightWriteCore

/// The text of a document wrapped to the width of the paper, in the colors of the light theme.
final class PrintView: NSView {
    /// Lays out and shapes the rows; it is never in a window.
    private let source: EditorView
    private let settings: AppSettings
    private var rowsPerPage = 1
    private var page = NSSize.zero

    init(document: Document) {
        var s = SettingsStore.shared.settings
        s.fontSize = min(s.fontSize, 10)  // 80 columns or so on A4
        s.scrollPastEnd = false
        settings = s
        let metrics = FontMetrics(font: s.font(), lineSpacing: s.lineSpacing)
        let widths = CellWidthTable(metrics: metrics, fullWidthGrid: s.fullWidthGrid)
        // A snapshot: the document can be edited while it prints.
        source = EditorView(model: TextModel(table: document.model.table), metrics: metrics, widths: widths)
        super.init(frame: .zero)
        source.languageName = document.languageName
        source.apply(settings: s, metrics: metrics, widths: widths, dark: false)
        if !document.isLarge, let name = document.languageName, let language = LanguageRegistry.language(named: name) {
            source.highlighter = SyntaxHighlighter(language: language)
        }
    }

    required init?(coder: NSCoder) { fatalError() }

    override var isFlipped: Bool { true }

    // MARK: Pages

    private func paginate(_ info: NSPrintInfo) {
        let scale = max(0.01, info.scalingFactor)
        let size = NSSize(width: floor((info.paperSize.width - info.leftMargin - info.rightMargin) / scale),
                          height: floor((info.paperSize.height - info.topMargin - info.bottomMargin) / scale))
        guard size != page else { return }
        page = size
        rowsPerPage = max(1, Int(size.height / source.lineHeight))
        source.frame = NSRect(origin: .zero, size: size)
        source.wrapEnabled = true
        source.applyLayoutParams()
        source.layout.measureAll()
    }

    var pageCount: Int { (source.layout.totalRows + rowsPerPage - 1) / rowsPerPage }

    override func knowsPageRange(_ range: NSRangePointer) -> Bool {
        paginate(NSPrintOperation.current?.printInfo ?? .shared)
        range.pointee = NSRange(location: 1, length: pageCount)
        setFrameSize(NSSize(width: page.width, height: page.height * CGFloat(pageCount)))
        return true
    }

    override func rectForPage(_ n: Int) -> NSRect {
        NSRect(x: 0, y: CGFloat(n - 1) * page.height, width: page.width, height: page.height)
    }

    override func draw(_ dirtyRect: NSRect) {
        guard let ctx = NSGraphicsContext.current?.cgContext, page.height > 0 else { return }
        let first = max(0, Int(dirtyRect.minY / page.height)), last = min(pageCount, Int(ceil(dirtyRect.maxY / page.height)))
        for n in first..<max(first, last) { drawPage(ctx, n) }
    }

    private func drawPage(_ ctx: CGContext, _ n: Int) {
        let layout = source.layout, metrics = source.metrics
        let rows = n * rowsPerPage..<min(layout.totalRows, (n + 1) * rowsPerPage)
        guard !rows.isEmpty else { return }
        _ = source.highlighter?.advance(source.model.table, to: layout.position(ofRow: rows.upperBound - 1).line, budget: 600)
        ctx.textMatrix = CGAffineTransform(scaleX: 1, y: -1)
        for row in rows {
            let (line, sub) = layout.position(ofRow: row)
            let e = layout.entry(line)
            let end = sub == e.layout.rowCount - 1 ? e.layout.totalCells : e.layout.rows[sub + 1].cell
            let render = source.rowRender(line: line, sub: sub, entry: e, clip: 0, rowCells: end - e.layout.rows[sub].cell)
            let baseY = CGFloat(n) * page.height + CGFloat(row - rows.lowerBound) * metrics.lineHeight + metrics.baseline
            source.drawRuns(ctx, render, x: source.textOriginX, baseY: baseY)
            guard settings.showLineNumbers, sub == 0 else { continue }
            var x = source.gutterWidth - metrics.digitWidth * 1.1, number = line + 1
            var glyphs: [CGGlyph] = [], positions: [CGPoint] = []
            while number > 0 {
                let d = metrics.digits[number % 10]
                x -= d.advance
                glyphs.append(d.glyph)
                positions.append(CGPoint(x: x, y: -baseY))
                number /= 10
            }
            ctx.textPosition = .zero
            ctx.setFillColor(source.theme.color(source.theme.gutterForeground).cgColor)
            CTFontDrawGlyphs(metrics.digitFont, glyphs, positions, glyphs.count, ctx)
        }
    }
}

extension Document {
    override func printOperation(withSettings settings: [NSPrintInfo.AttributeKey: Any]) throws -> NSPrintOperation {
        editorController?.editor.unmarkText()
        let info = printInfo.copy() as! NSPrintInfo
        info.dictionary().addEntries(from: settings)
        // The header and the footer are drawn in the margins.
        (info.leftMargin, info.rightMargin, info.topMargin, info.bottomMargin) = (36, 36, 54, 54)
        info.isHorizontallyCentered = false
        info.isVerticallyCentered = false
        info.dictionary()[NSPrintInfo.AttributeKey.headerAndFooter] = true
        let operation = NSPrintOperation(view: PrintView(document: self), printInfo: info)
        operation.jobTitle = displayName
        operation.printPanel.options.formUnion([.showsPaperSize, .showsOrientation, .showsScaling])
        return operation
    }
}
