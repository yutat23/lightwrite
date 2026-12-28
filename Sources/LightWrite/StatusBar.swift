import AppKit
import LightWriteCore

/// Bottom bar: caret position, selection, language, indentation, encoding and line endings.
final class StatusBar: NSView {
    static let height: CGFloat = 24
    weak var windowController: EditorWindowController?

    private let position = StatusBar.button()
    private let selection = NSTextField(labelWithString: "")
    private let message = NSTextField(labelWithString: "")
    private let language = StatusBar.button()
    private let indent = StatusBar.button()
    private let encoding = StatusBar.button()
    private let lineEnding = StatusBar.button()
    private let background = NSVisualEffectView()
    private let topLine = NSBox()
    private var messageTimer: Timer?
    private var counting: DispatchWorkItem?

    static func button() -> NSButton {
        let b = NSButton(title: "", target: nil, action: nil)
        b.isBordered = false
        b.font = .systemFont(ofSize: 11)
        b.contentTintColor = .secondaryLabelColor
        b.setButtonType(.momentaryPushIn)
        return b
    }

    init() {
        super.init(frame: .zero)
        background.material = .titlebar
        background.blendingMode = .withinWindow
        background.translatesAutoresizingMaskIntoConstraints = false
        addSubview(background)
        let sep = topLine
        sep.boxType = .custom
        sep.borderWidth = 0
        sep.titlePosition = .noTitle
        sep.fillColor = .separatorColor
        sep.translatesAutoresizingMaskIntoConstraints = false
        addSubview(sep)
        for l in [selection, message] {
            l.font = .systemFont(ofSize: 11)
            l.textColor = .secondaryLabelColor
            l.lineBreakMode = .byTruncatingTail
            l.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        }
        message.textColor = .systemOrange
        position.target = self; position.action = #selector(goToLine)
        language.target = self; language.action = #selector(languageMenu(_:))
        indent.target = self; indent.action = #selector(indentMenu(_:))
        encoding.target = self; encoding.action = #selector(encodingMenu(_:))
        lineEnding.target = self; lineEnding.action = #selector(lineEndingMenu(_:))
        position.toolTip = "指定行へ移動"
        language.toolTip = "シンタックス"
        indent.toolTip = "インデント"
        encoding.toolTip = "保存時の文字コード"
        lineEnding.toolTip = "保存時の改行コード"

        let left = NSStackView(views: [position, selection, message])
        left.spacing = 10
        let right = NSStackView(views: [language, StatusBar.divider(), indent, StatusBar.divider(), encoding, StatusBar.divider(), lineEnding])
        right.spacing = 8
        for s in [left, right] { s.translatesAutoresizingMaskIntoConstraints = false; addSubview(s) }
        NSLayoutConstraint.activate([
            background.topAnchor.constraint(equalTo: topAnchor),
            background.bottomAnchor.constraint(equalTo: bottomAnchor),
            background.leadingAnchor.constraint(equalTo: leadingAnchor),
            background.trailingAnchor.constraint(equalTo: trailingAnchor),
            sep.topAnchor.constraint(equalTo: topAnchor),
            sep.heightAnchor.constraint(equalToConstant: 1),
            sep.leadingAnchor.constraint(equalTo: leadingAnchor),
            sep.trailingAnchor.constraint(equalTo: trailingAnchor),
            left.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 10),
            left.centerYAnchor.constraint(equalTo: centerYAnchor),
            right.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -10),
            right.centerYAnchor.constraint(equalTo: centerYAnchor),
            left.trailingAnchor.constraint(lessThanOrEqualTo: right.leadingAnchor, constant: -12),
        ])
    }

    required init?(coder: NSCoder) { fatalError() }

    static func divider() -> NSView {
        let v = NSBox()
        v.boxType = .separator
        v.translatesAutoresizingMaskIntoConstraints = false
        v.heightAnchor.constraint(equalToConstant: 12).isActive = true
        return v
    }

    func update(editor: EditorView, document: Document) {
        let t = editor.model.table
        let sels = editor.model.selections
        counting?.cancel()
        if let s = sels.last {
            let line = t.line(at: s.head)
            // A proportional advance can span a fraction of a space or several.
            // Use the same text columns as Go To Line in that case.
            let column = editor.metrics.proportional
                ? t.utf16Offset(at: s.head) - t.utf16Offset(at: t.lineStart(line))
                : editor.visualPos(of: s.head).cell / editor.cellsPerHalf
            StatusBar.set(position, "行 \(line + 1), 桁 \(column + 1)")
        }
        if let r = editor.rect {
            selection.stringValue = "矩形 \(r.lines.count) 行 × \((r.cells.1 - r.cells.0 + editor.cellsPerHalf - 1) / editor.cellsPerHalf) 桁"
        } else if sels.count > 1 {
            selection.stringValue = "\(sels.count) 個のカーソル"
        } else if let s = sels.last, !s.isEmpty {
            let lines = t.line(at: s.range.upperBound) - t.line(at: s.range.lowerBound) + 1
            let show = { [selection] (chars: Int?) in
                selection.stringValue = (chars.map { "\($0) 文字選択" + (lines > 1 ? "（\(lines) 行）" : "") } ?? "\(lines) 行選択")
                    + " ・ \(s.range.count) B (UTF-8)"
            }
            if s.range.count <= 64 << 10 { show(t.string(in: s.range).count) } else {
                show(nil)
                // Counting the characters of a large selection takes longer than a frame: do it once it rests.
                if s.range.count <= 64 << 20 { count(s.range, of: t, then: show) }
            }
        } else {
            selection.stringValue = "\(t.lineCount) 行"
        }
        StatusBar.set(language, document.languageName ?? "プレーンテキスト")
        let tab = editor.layout.params.tabWidth
        StatusBar.set(indent, editor.softTabs ? "スペース: \(tab)" : "タブ: \(tab)")
        StatusBar.set(encoding, document.encoding.displayName + (document.hasBOM ? " (BOM)" : ""))
        StatusBar.set(lineEnding, document.mixedLineEndings ? "混在→\(document.lineEnding.displayName)" : document.lineEnding.displayName)
    }

    /// Setting a title lays the bar out again even if it is the same.
    private static func set(_ b: NSButton, _ title: String) {
        if b.title != title { b.title = title }
    }

    private func count(_ r: Range<Int>, of t: PieceTable, then show: @escaping (Int) -> Void) {
        var work: DispatchWorkItem!
        work = DispatchWorkItem { [weak self] in
            let n = t.string(in: r).count
            DispatchQueue.main.async { if self?.counting === work, !work.isCancelled { show(n) }; work = nil }
        }
        counting = work
        DispatchQueue.global(qos: .userInitiated).asyncAfter(deadline: .now() + 0.15, execute: work)
    }

    /// Uses the editor theme for the bar background instead of the system material.
    func apply(theme: Theme) {
        background.isHidden = true
        wantsLayer = true
        layer?.backgroundColor = theme.color(theme.gutterBackground).cgColor
        topLine.fillColor = theme.color(theme.gutterBorder)
    }


    func flash(_ text: String) {
        message.stringValue = text
        messageTimer?.invalidate()
        messageTimer = Timer.scheduledTimer(withTimeInterval: 8, repeats: false) { [weak self] _ in self?.message.stringValue = "" }
    }

    private func popUp(_ menu: NSMenu, from b: NSButton) {
        menu.popUp(positioning: nil, at: NSPoint(x: 0, y: b.bounds.height + 4), in: b)
    }

    @objc private func goToLine() { windowController?.goToLine(nil) }

    @objc private func languageMenu(_ sender: NSButton) {
        guard let wc = windowController else { return }
        let menu = NSMenu()
        let plain = menu.addItem(withTitle: "プレーンテキスト", action: #selector(EditorWindowController.selectLanguage(_:)), keyEquivalent: "")
        plain.target = wc
        plain.state = wc.doc?.languageName == nil ? .on : .off
        menu.addItem(.separator())
        for d in LanguageRegistry.definitions.sorted(by: { $0.name.localizedStandardCompare($1.name) == .orderedAscending }) {
            let item = menu.addItem(withTitle: d.name, action: #selector(EditorWindowController.selectLanguage(_:)), keyEquivalent: "")
            item.representedObject = d.name
            item.target = wc
            item.state = wc.doc?.languageName == d.name ? .on : .off
        }
        popUp(menu, from: sender)
    }

    @objc private func indentMenu(_ sender: NSButton) {
        guard let wc = windowController else { return }
        let menu = NSMenu()
        let soft = menu.addItem(withTitle: "スペースでインデント", action: #selector(toggleSoftTabs), keyEquivalent: "")
        soft.target = self
        soft.state = wc.editor.softTabs ? .on : .off
        menu.addItem(.separator())
        for w in [2, 3, 4, 8] {
            let item = menu.addItem(withTitle: "幅: \(w)", action: #selector(setTabWidth(_:)), keyEquivalent: "")
            item.tag = w
            item.target = self
            item.state = wc.editor.layout.params.tabWidth == w ? .on : .off
        }
        popUp(menu, from: sender)
    }

    @objc private func toggleSoftTabs() {
        guard let wc = windowController else { return }
        let soft = !wc.editor.softTabs
        // Kept in the settings like the tab width; the change reaches every pane from there.
        SettingsStore.shared.update { s in
            if let lang = wc.doc?.languageName { s.languageOverrides[lang, default: LanguageOverride()].softTabs = soft } else { s.softTabs = soft }
        }
        wc.updateStatus()
    }

    @objc private func setTabWidth(_ sender: NSMenuItem) {
        guard let wc = windowController else { return }
        let lang = wc.doc?.languageName ?? "_plain"
        SettingsStore.shared.update { s in
            if wc.doc?.languageName == nil { s.tabWidth = sender.tag } else {
                var o = s.languageOverrides[lang] ?? LanguageOverride()
                o.tabWidth = sender.tag
                s.languageOverrides[lang] = o
            }
        }
        wc.editor.applyLayoutParams()
        wc.updateStatus()
    }

    @objc private func encodingMenu(_ sender: NSButton) {
        guard let wc = windowController, let doc = wc.doc else { return }
        let menu = NSMenu()
        let header = menu.addItem(withTitle: "保存時の文字コード", action: nil, keyEquivalent: "")
        header.isEnabled = false
        for e in TextEncoding.allCases {
            let item = menu.addItem(withTitle: e.displayName, action: #selector(setEncoding(_:)), keyEquivalent: "")
            item.representedObject = e.rawValue
            item.target = self
            item.state = doc.encoding == e ? .on : .off
            item.isEnabled = !doc.model.isReadOnly
        }
        let bom = menu.addItem(withTitle: "BOM を付ける", action: #selector(toggleBOM), keyEquivalent: "")
        bom.target = self
        bom.state = doc.hasBOM ? .on : .off
        bom.isEnabled = !doc.model.isReadOnly && doc.encoding.supportsBOM
        menu.autoenablesItems = false
        menu.addItem(.separator())
        let reopen = menu.addItem(withTitle: "文字コードを指定して開き直す", action: nil, keyEquivalent: "")
        reopen.submenu = AppDelegate.encodingReopenMenu()
        reopen.isEnabled = doc.fileURL != nil
        popUp(menu, from: sender)
    }

    @objc private func setEncoding(_ sender: NSMenuItem) {
        guard let raw = sender.representedObject as? String, let e = TextEncoding(rawValue: raw) else { return }
        windowController?.doc?.setEncoding(e)
    }

    @objc private func toggleBOM() {
        guard let doc = windowController?.doc else { return }
        doc.setBOM(!doc.hasBOM)
    }

    @objc private func lineEndingMenu(_ sender: NSButton) {
        guard let doc = windowController?.doc else { return }
        let menu = NSMenu()
        menu.autoenablesItems = false
        for l in LineEnding.allCases {
            let title: String
            switch l {
            case .lf: title = "LF (macOS / Unix)"
            case .crlf: title = "CRLF (Windows)"
            case .cr: title = "CR (Classic Mac)"
            }
            let item = menu.addItem(withTitle: title, action: #selector(setLineEnding(_:)), keyEquivalent: "")
            item.representedObject = l.rawValue
            item.target = self
            item.state = doc.lineEnding == l ? .on : .off
            item.isEnabled = !doc.model.isReadOnly
        }
        popUp(menu, from: sender)
    }

    @objc private func setLineEnding(_ sender: NSMenuItem) {
        guard let raw = sender.representedObject as? String, let l = LineEnding(rawValue: raw) else { return }
        windowController?.doc?.setLineEnding(l)
    }
}
