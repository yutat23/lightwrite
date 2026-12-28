import AppKit
import LightWriteCore

private final class MarkdownTextView: NSTextView {
    override func copy(_ sender: Any?) {
        let range = selectedRange()
        guard range.length > 0, NSMaxRange(range) <= (string as NSString).length else { return }
        let pasteboard = NSPasteboard.lightWrite
        pasteboard.clearContents()
        pasteboard.setString((string as NSString).substring(with: range), forType: .string)
    }
}

/// A native, read-only text view keeps selection, copy and VoiceOver separate from the source.
final class MarkdownReader: NSView, NSTextViewDelegate, NSSearchFieldDelegate, NSMenuDelegate {
    let text: NSTextView = MarkdownTextView(frame: NSRect(x: 0, y: 0, width: 400, height: 300))
    let sourceButton = NSButton(title: "原文へ", target: nil, action: nil)
    private let scroll = NSScrollView()
    private let toc = NSButton(title: "目次 ▾", target: nil, action: nil)
    private let scale = NSButton(title: "100%", target: nil, action: nil)
    private let zoomOut = NSButton(title: "−", target: nil, action: nil)
    private let zoomIn = NSButton(title: "＋", target: nil, action: nil)
    private let searchButton = NSButton(title: "検索", target: nil, action: nil)
    let query = NSSearchField()
    private let previousHit = NSButton(title: "↑", target: nil, action: nil)
    private let nextHit = NSButton(title: "↓", target: nil, action: nil)
    private let closeFind = NSButton(title: "完了", target: nil, action: nil)
    private let pageBack = NSButton(title: "前へ", target: nil, action: nil)
    private let pageNext = NSButton(title: "次へ", target: nil, action: nil)
    private let pageCount = NSTextField(labelWithString: "")
    private var theme: Theme
    private(set) var document: MarkdownPreview?
    private(set) var page: MarkdownPreview.Page?
    private(set) var percent = 100
    private var ranges: [NSRange] = []
    private var lastWidth: CGFloat = 0
    private var wide = false
    private var searching = false
    private var rendering = false
    let images = MarkdownImages()
    private var file: URL?
    private var offsets = MarkdownImageOffsets()
    private var imageLinks: [Int: MarkdownPreview.Image] = [:]

    var focused: Bool {
        guard let r = window?.firstResponder else { return false }
        return r === text || r === query || r === query.currentEditor() || (r as? NSView)?.isDescendant(of: self) == true
    }

    init(theme: Theme, controller: MarkdownController) {
        self.theme = theme
        super.init(frame: NSRect(x: 0, y: 0, width: 420, height: 400))
        scroll.hasVerticalScroller = true
        scroll.autohidesScrollers = true
        scroll.borderType = .noBorder
        text.isEditable = false
        text.isSelectable = true
        text.isRichText = true
        text.importsGraphics = true
        images.changed = { [weak self] in self?.render() }
        text.allowsUndo = false
        text.isAutomaticLinkDetectionEnabled = false
        text.isAutomaticDataDetectionEnabled = false
        text.isAutomaticTextCompletionEnabled = false
        text.usesFindBar = false
        text.textContainerInset = NSSize(width: 20, height: 12)
        text.minSize = .zero
        text.maxSize = NSSize(width: 1_000_000, height: 10_000_000)
        text.isVerticallyResizable = true
        text.isHorizontallyResizable = false
        text.textContainer?.widthTracksTextView = true
        text.layoutManager?.allowsNonContiguousLayout = true
        text.delegate = self
        text.setAccessibilityLabel("Markdown プレビュー")
        scroll.documentView = text
        addSubview(scroll)
        query.placeholderString = "プレビュー内を検索"
        query.sendsWholeSearchString = true
        query.delegate = self
        query.target = self
        query.action = #selector(nextMatch)
        query.controlSize = .small
        addSubview(query)
        pageCount.alignment = .center
        pageCount.font = .systemFont(ofSize: 11)
        addSubview(pageCount)
        let buttons: [(NSButton, Selector, String)] = [
            (toc, #selector(outline), "見出しから移動"),
            (sourceButton, #selector(MarkdownController.jumpToSource), "選択中の段落を原文で開く"),
            (zoomOut, #selector(smaller), "プレビューを縮小"), (zoomIn, #selector(larger), "プレビューを拡大"),
            (scale, #selector(resetZoom), "プレビューの倍率を戻す"),
            (searchButton, #selector(showFind), "プレビューを検索"),
            (previousHit, #selector(previousMatch), "前の一致"), (nextHit, #selector(nextMatch), "次の一致"),
            (closeFind, #selector(hideFind), "検索を閉じる"),
            (pageBack, #selector(priorPage), "前のページ"), (pageNext, #selector(nextPage), "次のページ")
        ]
        for (button, action, description) in buttons {
            button.action = action
            button.target = button === sourceButton ? controller : self
            button.bezelStyle = .accessoryBarAction
            button.controlSize = .small
            button.toolTip = description
            button.setAccessibilityLabel(description)
            addSubview(button)
        }
        sourceButton.isEnabled = false
        apply(theme)
    }

    required init?(coder: NSCoder) { fatalError() }

    override func layout() {
        super.layout()
        let width = bounds.width, height = bounds.height
        let pages = (page?.count ?? 0) > 1
        let footer: CGFloat = pages ? 26 : 0
        let y = height - 28
        scroll.frame = NSRect(x: 0, y: footer, width: width, height: max(0, height - footer - 32))
        let compact = width < 320
        for button in [toc, sourceButton, searchButton] { button.isHidden = searching }
        for button in [zoomIn, zoomOut, scale] { button.isHidden = searching || compact }
        for control in [query, previousHit, nextHit, closeFind] as [NSControl] { control.isHidden = !searching }
        toc.frame = NSRect(x: 8, y: y, width: 56, height: 23)
        sourceButton.frame = NSRect(x: 66, y: y, width: 60, height: 23)
        searchButton.frame = NSRect(x: width - 56, y: y, width: 48, height: 23)
        zoomOut.frame = NSRect(x: width - 180, y: y, width: 28, height: 23)
        scale.frame = NSRect(x: width - 151, y: y, width: 56, height: 23)
        zoomIn.frame = NSRect(x: width - 94, y: y, width: 28, height: 23)
        query.frame = NSRect(x: 8, y: y, width: max(50, width - 134), height: 23)
        previousHit.frame = NSRect(x: width - 122, y: y, width: 30, height: 23)
        nextHit.frame = NSRect(x: width - 90, y: y, width: 30, height: 23)
        closeFind.frame = NSRect(x: width - 58, y: y, width: 50, height: 23)
        for control in [pageBack, pageCount, pageNext] as [NSControl] { control.isHidden = !pages }
        pageBack.frame = NSRect(x: width/2 - 115, y: 1, width: 50, height: 23)
        pageCount.frame = NSRect(x: width/2 - 65, y: 5, width: 130, height: 16)
        pageNext.frame = NSRect(x: width/2 + 65, y: 1, width: 50, height: 23)
        let size = scroll.contentSize.width
        if size > 0 && abs(size - lastWidth) > 1 {
            lastWidth = size
            if wide || !images.thumbnails.isEmpty || page?.blocks.contains(where: { !$0.columns.isEmpty }) == true { render() }
            else { text.setFrameSize(NSSize(width: size, height: text.frame.height)) }
        }
    }

    func apply(_ theme: Theme) {
        let changed = self.theme != theme
        self.theme = theme
        wantsLayer = true
        layer?.backgroundColor = theme.color(theme.gutterBackground).cgColor
        scroll.backgroundColor = theme.color(theme.background)
        text.backgroundColor = scroll.backgroundColor
        if document == nil { text.textColor = theme.color(theme.foreground) }
        text.linkTextAttributes = [.foregroundColor: theme.tokenColor(.link) ?? .linkColor, .underlineStyle: 1]
        if changed { render() }
    }

    func releaseImages() {
        images.reset()
        if !offsets.collapsed.isEmpty {
            text.textStorage?.setAttributedString(NSAttributedString(string: ""))
        }
    }

    func message(_ message: String) {
        images.reset()
        offsets = MarkdownImageOffsets()
        imageLinks.removeAll()
        document = nil
        page = nil
        ranges = []
        wide = false
        scroll.hasHorizontalScroller = false
        text.setFrameSize(NSSize(width: max(100, scroll.contentSize.width), height: scroll.contentSize.height))
        text.string = message
        text.font = .systemFont(ofSize: 14)
        text.textColor = theme.color(theme.foreground)
        sourceButton.isEnabled = false
        needsLayout = true
    }

    func load(_ document: MarkdownPreview, source: Int?, file: URL? = nil) {
        let at = source ?? visibleSource
        self.file = file
        self.document = document
        showPage(document.pageIndex(at: at), reset: false)
        if let source { reveal(source) }
    }

    private func showPage(_ index: Int, reset: Bool) {
        guard let document else { return }
        do { page = try document.page(index) }
        catch { message(error.localizedDescription); return }
        guard let page else { return }
        pageCount.stringValue = "\(page.index + 1) / \(page.count) ページ"
        pageBack.isEnabled = page.index > 0
        pageNext.isEnabled = page.index + 1 < page.count
        images.show(page, document: file)
        render()
        needsLayout = true
        if reset {
            text.setSelectedRange(NSRange(location: 0, length: 0))
            text.scrollToBeginningOfDocument(nil)
        }
    }

    @objc private func priorPage() { if let p = page, p.index > 0 { showPage(p.index - 1, reset: true) } }
    @objc private func nextPage() { if let p = page, p.index + 1 < p.count { showPage(p.index + 1, reset: true) } }

    @objc private func outline() {
        guard let document else { return }
        let count = document.headingCount
        guard count > 0 else { NSSound.beep(); return }
        let menu = NSMenu()
        if count > 100 {
            for (group, h) in ((try? document.outline(step: 100)) ?? []).enumerated() {
                let i = group * 100
                let label = "\(i+1)–\(min(i+100, count))  \(String(h.title.prefix(20)))"
                let item = menu.addItem(withTitle: label, action: nil, keyEquivalent: "")
                item.tag = i
                let sub = NSMenu(title: label)
                sub.delegate = self
                item.submenu = sub
            }
        } else { menuNeedsUpdate(menu) }
        menu.popUp(positioning: nil, at: NSPoint(x: 0, y: toc.bounds.maxY), in: toc)
    }

    func menuNeedsUpdate(_ menu: NSMenu) {
        let start = menu.supermenu?.items.first(where: { $0.submenu === menu })?.tag ?? 0
        guard menu.items.isEmpty, let headings = try? document?.outline(first: start, limit: 100) else { return }
        for h in headings {
            let item = menu.addItem(withTitle: h.title, action: #selector(goToHeading(_:)), keyEquivalent: "")
            item.indentationLevel = max(0, h.level-1)
            item.tag = h.start
            item.target = self
        }
    }

    @objc private func goToHeading(_ item: NSMenuItem) { reveal(item.tag, select: NSRange(location: 0, length: 0)) }
    @objc private func larger() { zoom(1) }
    @objc private func smaller() { zoom(-1) }
    @objc private func resetZoom() { zoom(0) }

    func zoom(_ step: Int) {
        let source = visibleSource
        percent = step == 0 ? 100 : min(240, max(60, percent + step * 10))
        scale.title = "\(percent)%"
        render()
        reveal(source)
    }

    @objc func showFind() {
        let range = text.selectedRange()
        if range.length > 0 && range.length < 512 { query.stringValue = (text.string as NSString).substring(with: range) }
        searching = true
        needsLayout = true
        layoutSubtreeIfNeeded()
        window?.makeFirstResponder(query)
        query.selectText(nil)
    }

    @objc private func hideFind() {
        searching = false
        needsLayout = true
        window?.makeFirstResponder(text)
    }

    func control(_ control: NSControl, textView: NSTextView, doCommandBy selector: Selector) -> Bool {
        switch selector {
        case #selector(cancelOperation(_:)): hideFind(); return true
        case #selector(insertNewline(_:)): find(NSApp.currentEvent?.modifierFlags.contains(.shift) == true); return true
        default: return false
        }
    }

    @objc private func nextMatch() { find(false) }
    @objc private func previousMatch() { find(true) }

    private func index(at position: Int) -> Int? { ranges.lastIndex { $0.location <= position } }
    private var visibleSource: Int {
        guard let page, !page.blocks.isEmpty else { return 0 }
        let top = text.characterIndexForInsertion(at: NSPoint(x: 25, y: text.visibleRect.minY + 6))
        return page.blocks[index(at: top) ?? 0].start
    }
    var sourcePosition: Int? {
        guard let page, let i = index(at: text.selectedRange().location) else { return nil }
        if text.selectedRange().length == 0 {
            let visible = text.visibleRect
            let bottom = text.characterIndexForInsertion(at: NSPoint(x: visible.maxX - 10, y: visible.maxY - 2))
            if page.blocks[i].start < visibleSource || ranges[i].location > bottom { return visibleSource }
        }
        return page.blocks[i].start
    }

    func find(_ backwards: Bool) {
        guard !query.stringValue.isEmpty, let document, let page else { showFind(); return }
        let selection = text.selectedRange()
        let location = backwards ? selection.location : NSMaxRange(selection)
        guard let i = index(at: location),
              let hit = try? document.find(query.stringValue, source: page.blocks[i].start,
                                           offset: offsets.toText(location) - offsets.toText(ranges[i].location), backwards: backwards) else {
            NSSound.beep()
            return
        }
        reveal(hit.start, select: NSRange(location: hit.offset, length: hit.length))
    }

    func reveal(_ source: Int, select: NSRange? = nil) {
        guard let document else { return }
        let target = document.pageIndex(at: source)
        if target != page?.index { showPage(target, reset: true) }
        guard let page, !page.blocks.isEmpty else { return }
        let i = page.blocks.lastIndex { $0.start <= source } ?? 0
        var range = NSRange(location: ranges[i].location, length: 0)
        if let select {
            let start = offsets.toText(range.location) + select.location
            range.location = offsets.toView(start)
            range.length = offsets.toView(start + select.length, end: true) - range.location
            guard NSMaxRange(range) <= NSMaxRange(ranges[i]) else { return }
            text.setSelectedRange(range)
            if !searching { window?.makeFirstResponder(text) }
        }
        text.scrollRangeToVisible(range)
    }

    func textView(_ textView: NSTextView, clickedOnLink link: Any, at charIndex: Int) -> Bool {
        if let url = link as? URL, url.scheme == "lightwrite-image",
           let key = Int(url.lastPathComponent), let image = imageLinks[key] {
            images.request(image, document: file, clicked: true)
            return true
        }
        if let url = link as? URL, ["https", "http"].contains(url.scheme), url.host != nil { NSWorkspace.shared.open(url) }
        return true
    }
}

private extension MarkdownReader {
    func render() {
        guard let page, !rendering else { return }
        rendering = true
        defer { rendering = false }
        let saved = scroll.contentView.bounds.origin
        let selection = text.selectedRange()
        let selectedStart = offsets.toText(selection.location)
        let selectedEnd = offsets.toText(NSMaxRange(selection))
        offsets = MarkdownImageOffsets()
        imageLinks.removeAll(keepingCapacity: true)
        var imageCount = 0
        var removed = 0
        let base = 15 * CGFloat(percent) / 100
        let mono = NSFont.monospacedSystemFont(ofSize: base * 0.92, weight: .regular)
        let unit = ("M" as NSString).size(withAttributes: [.font: mono]).width
        let viewport = max(100, scroll.contentSize.width)
        let columnWidth = page.blocks.map { $0.columns.reduce(0) { $0 + $1 + 3 } }.max() ?? 0
        let width = max(viewport, min(100_000, 64 + CGFloat(columnWidth) * unit))
        wide = width > viewport
        scroll.hasHorizontalScroller = wide
        text.setFrameSize(NSSize(width: width, height: max(scroll.contentSize.height, text.frame.height)))
        let body = NSMutableAttributedString()
        let fg = theme.color(theme.foreground)
        let codeBG = theme.color(theme.currentLine)
        let secondary = fg.blended(withFraction: 0.28, of: theme.color(theme.background)) ?? fg
        let fonts = NSFontManager.shared
        ranges.removeAll(keepingCapacity: true)
        for (index, block) in page.blocks.enumerated() {
            let style = NSMutableParagraphStyle()
            style.lineSpacing = base * 0.22
            style.paragraphSpacing = base * 0.66
            style.lineBreakMode = .byWordWrapping
            if wide { style.tailIndent = viewport - 50 }
            var font = NSFont.systemFont(ofSize: base)
            var color = fg
            var bg: NSColor?
            switch block.kind {
            case .heading:
                let factors: [CGFloat] = [1.85, 1.5, 1.25, 1.12, 1, 1]
                font = .systemFont(ofSize: base * factors[min(5, max(0, block.level-1))], weight: .semibold)
                style.paragraphSpacingBefore = index == 0 ? 0 : base * 0.7
                style.paragraphSpacing = base * 0.6
            case .list:
                style.firstLineHeadIndent = CGFloat(min(8, max(0, block.level-1))) * base * 1.4
                style.headIndent = style.firstLineHeadIndent + base * 1.25
                style.paragraphSpacing = base * 0.23
            case .quote:
                style.firstLineHeadIndent = base
                style.headIndent = base
                color = secondary
                bg = codeBG
            case .code:
                font = mono
                bg = codeBG
                style.lineSpacing = 2
                style.firstLineHeadIndent = 8
                style.headIndent = 8
            case .rule:
                color = theme.color(theme.gutterForeground)
            case .tableHead, .tableRow:
                style.tailIndent = 0
                style.lineSpacing = 2
                let last = index + 1 == page.blocks.count || page.blocks[index+1].kind != .tableRow
                style.paragraphSpacing = last ? base * 0.66 : 3
                var x: CGFloat = 0
                style.tabStops = block.columns.map { cells in
                    x += CGFloat(cells+3) * unit
                    return NSTextTab(textAlignment: .left, location: x)
                }
                font = block.kind == .tableHead ? fonts.convert(mono, toHaveTrait: .boldFontMask) : mono
                if block.kind == .tableHead { bg = theme.color(theme.inactiveSelection) }
                else if index.isMultiple(of: 2) { bg = codeBG }
            case .paragraph: break
            }
            var attrs: [NSAttributedString.Key: Any] = [.font: font, .foregroundColor: color, .paragraphStyle: style]
            if let bg { attrs[.backgroundColor] = bg }
            let start = body.length
            body.append(NSAttributedString(string: block.text, attributes: attrs))
            let range = NSRange(location: start, length: body.length - start)
            var replacements: [(NSRange, NSAttributedString)] = []
            for span in block.spans where span.start + span.len <= range.length {
                let run = NSRange(location: start + span.start, length: span.len)
                if let image = span.image {
                    imageCount += 1
                    guard imageCount <= 16 else { continue }
                    let alt = (body.string as NSString).substring(with: run)
                    if let attachment = images.attachment(image, width: max(24, viewport - 56 - style.headIndent),
                                                          zoom: CGFloat(percent)/100, alt: alt) {
                        let content = NSMutableAttributedString(attachment: attachment)
                        let unit = NSRange(location: 0, length: 1)
                        content.addAttribute(.paragraphStyle, value: style, range: unit)
                        content.addAttribute(.toolTip, value: alt, range: unit)
                        if let link = span.link, let url = URL(string: link) {
                            content.addAttribute(.link, value: url, range: unit)
                        }
                        replacements.append((run, content))
                        offsets.collapsed.append(NSRange(location: run.location + removed, length: run.length))
                    } else {
                        if image.remote {
                            imageLinks[imageCount] = image
                            let action = URL(string: "lightwrite-image://preview/\(imageCount)")!
                            body.addAttribute(.link, value: action, range: run)
                        }
                        let hint = images.failed.contains(image.src) ? "読み込めませんでした　" : ""
                        body.addAttribute(.toolTip, value: hint + image.src, range: run)
                    }
                    continue
                }
                if span.style != 0 {
                    var face = font
                    if span.style & 8 != 0 {
                        face = mono
                        body.addAttribute(.backgroundColor, value: codeBG, range: run)
                    }
                    if span.style & 1 != 0 { face = fonts.convert(face, toHaveTrait: .boldFontMask) }
                    if span.style & 2 != 0 { body.addAttribute(.obliqueness, value: 0.18, range: run) }
                    if span.style & 4 != 0 { body.addAttribute(.strikethroughStyle, value: 1, range: run) }
                    body.addAttribute(.font, value: face, range: run)
                }
                if let link = span.link, let url = URL(string: link) { body.addAttribute(.link, value: url, range: run) }
                if span.token > 0, span.token < TokenType.allCases.count,
                   let tint = theme.tokenColor(TokenType.allCases[span.token]) {
                    body.addAttribute(.foregroundColor, value: tint, range: run)
                }
            }
            for (run, value) in replacements.reversed() {
                body.replaceCharacters(in: run, with: value)
                removed += run.length - 1
            }
            ranges.append(NSRange(location: start, length: body.length - start))
            if index+1 < page.blocks.count { body.append(NSAttributedString(string: "\n", attributes: attrs)) }
        }
        text.textStorage?.setAttributedString(body)
        let first = offsets.toView(selectedStart)
        let last = offsets.toView(selectedEnd, end: selection.length > 0)
        if last <= body.length { text.setSelectedRange(NSRange(location: first, length: last - first)) }
        scroll.contentView.scroll(to: saved)
        scroll.reflectScrolledClipView(scroll.contentView)
    }
}
