import AppKit
import LightWriteCore

extension EditorView {
    override func resetCursorRects() {
        let textLeft = settings.showLineNumbers ? gutterWidth : 0
        addCursorRect(NSRect(x: textLeft, y: 0, width: bounds.width - textLeft, height: bounds.height), cursor: .iBeam)
        if textLeft > 0 { addCursorRect(NSRect(x: 0, y: 0, width: textLeft, height: bounds.height), cursor: .arrow) }
    }

    override func mouseDown(with event: NSEvent) {
        window?.makeFirstResponder(self)
        if marked != nil {
            inputContext?.discardMarkedText()
            unmarkText()
        }
        let p = convert(event.locationInWindow, from: nil)
        let flags = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
        verticalGoal = nil

        if settings.showLineNumbers && p.x < gutterWidth {
            let (row, _) = rowAndCell(at: p)
            let line = layout.position(ofRow: row).line
            dragMode = .gutter
            dragAnchor = Selection(anchor: lineStart(line), head: min(model.table.length, model.table.lineEnd(line) + 1))
            if flags.contains(.shift), let s = model.selections.last {
                setSelections([Selection(anchor: s.anchor, head: dragAnchor!.head)], scroll: false)
            } else {
                setSelections([dragAnchor!], scroll: false)
            }
            return
        }

        if flags.contains(.option) {
            let (line, cell) = lineAndCell(at: p)
            dragMode = .rect
            if flags.contains(.shift), let r = rect {
                setRect(RectSelection(anchorLine: r.anchorLine, anchorCell: r.anchorCell, headLine: line, headCell: cell))
            } else {
                setRect(RectSelection(anchorLine: line, anchorCell: cell, headLine: line, headCell: cell))
            }
            return
        }

        let off = offset(at: p)
        dragGranularity = min(event.clickCount, 3)
        var range: Range<Int>
        switch dragGranularity {
        case 2: range = TextNavigation.wordRange(model.table, at: off)
        case 3:
            let line = model.table.line(at: off)
            range = lineStart(line)..<min(model.table.length, model.table.lineEnd(line) + 1)
        default: range = off..<off
        }
        dragMode = .text
        if flags.contains(.shift), let s = model.selections.last, rect == nil {
            dragAnchor = Selection(s.anchor)
            var sels = model.selections
            sels[sels.count - 1] = Selection(anchor: s.anchor, head: off >= s.anchor ? range.upperBound : range.lowerBound)
            setSelections(sels, scroll: false)
        } else if flags.contains(.command) && rect == nil {
            dragAnchor = Selection(range)
            setSelections(model.selections + [Selection(range)], scroll: false)
        } else {
            dragAnchor = Selection(range)
            setSelections([Selection(range)], scroll: false)
        }
    }

    override func mouseDragged(with event: NSEvent) {
        lastDragEvent = event
        updateDrag(event)
        let p = convert(event.locationInWindow, from: nil)
        if p.y < 0 || p.y > bounds.height || p.x < 0 || p.x > bounds.width {
            if autoscrollTimer == nil {
                autoscrollTimer = Timer.scheduledTimer(withTimeInterval: 0.04, repeats: true) { [weak self] _ in self?.autoscrollTick() }
            }
        } else {
            autoscrollTimer?.invalidate()
            autoscrollTimer = nil
        }
    }

    override func mouseUp(with event: NSEvent) {
        autoscrollTimer?.invalidate()
        autoscrollTimer = nil
        dragMode = .none
        lastDragEvent = nil
    }

    private func autoscrollTick() {
        guard let event = lastDragEvent, dragMode != .none else {
            autoscrollTimer?.invalidate(); autoscrollTimer = nil
            return
        }
        let p = convert(event.locationInWindow, from: nil)
        var dy: CGFloat = 0, dx: CGFloat = 0
        if p.y < 0 { dy = p.y } else if p.y > bounds.height { dy = p.y - bounds.height }
        if !wrapEnabled { if p.x < textOriginX { dx = p.x - textOriginX } else if p.x > bounds.width { dx = p.x - bounds.width } }
        let speed: (CGFloat) -> CGFloat = { d in (d < 0 ? -1 : 1) * min(abs(d) * 0.6 + 4, 300) }
        scroll(to: NSPoint(x: scrollOrigin.x + (dx == 0 ? 0 : speed(dx)), y: scrollOrigin.y + (dy == 0 ? 0 : speed(dy))))
        updateDrag(event)
    }

    private func updateDrag(_ event: NSEvent) {
        var p = convert(event.locationInWindow, from: nil)
        p.y = max(-1, min(bounds.height + 1, p.y))
        switch dragMode {
        case .none:
            return
        case .rect:
            guard var r = rect else { return }
            let (line, cell) = lineAndCell(at: p)
            r.headLine = line
            r.headCell = cell
            if r != rect { setRect(r) }
        case .gutter:
            guard let a = dragAnchor else { return }
            let line = layout.position(ofRow: rowAndCell(at: p).row).line
            let s = lineStart(line), e = min(model.table.length, model.table.lineEnd(line) + 1)
            let sel = s >= a.anchor ? Selection(anchor: a.anchor, head: e) : Selection(anchor: a.head, head: s)
            setSelections([sel], scroll: false)
        case .text:
            guard let a = dragAnchor else { return }
            let off = offset(at: p)
            var head = off
            var anchor = a.anchor
            switch dragGranularity {
            case 2:
                let w = TextNavigation.wordRange(model.table, at: off)
                if off >= a.range.lowerBound { anchor = a.range.lowerBound; head = max(w.upperBound, a.range.upperBound) } else { anchor = a.range.upperBound; head = w.lowerBound }
            case 3:
                let line = model.table.line(at: off)
                let ls = lineStart(line), le = min(model.table.length, model.table.lineEnd(line) + 1)
                if off >= a.range.lowerBound { anchor = a.range.lowerBound; head = max(le, a.range.upperBound) } else { anchor = a.range.upperBound; head = ls }
            default:
                break
            }
            var sels = model.selections
            sels[sels.count - 1] = Selection(anchor: anchor, head: head)
            model.selections = sels
            selectionDidChange()
        }
    }

    // MARK: Drag and drop

    override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation {
        let files = sender.draggingPasteboard.canReadObject(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true])
        return files || !model.isReadOnly ? .copy : []
    }

    override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
        let pb = sender.draggingPasteboard
        if let urls = pb.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL], !urls.isEmpty {
            for url in urls {
                NSDocumentController.shared.openDocument(withContentsOf: url, display: true) { _, _, _ in }
            }
            return true
        }
        if !model.isReadOnly, let s = pb.string(forType: .string)?.normalizedNewlines {
            let off = offset(at: convert(sender.draggingLocation, from: nil))
            model.apply([TextEdit(off..<off, s)], kind: .other) { r in [Selection(r[0])] }
            afterEdit()
            return true
        }
        return false
    }
}
