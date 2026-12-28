import AppKit
import LightWriteCore

enum MarkdownMode: String, CaseIterable {
    case edit, split, preview
}

/// Created only for Markdown. The reader and parser exist only while the preview is visible.
final class MarkdownController: NSObject {
    private weak var owner: EditorWindowController?
    private let bar: NSView
    private let modes = NSSegmentedControl(labels: ["編集", "分割", "プレビュー"], trackingMode: .selectOne, target: nil, action: nil)
    private let formatMenu = NSPopUpButton(frame: .zero, pullsDown: true)
    private let followButton = NSButton(checkboxWithTitle: "追従", target: nil, action: nil)
    private let updateButton = NSButton(title: "更新", target: nil, action: nil)
    private let state = NSTextField(labelWithString: "")
    private let stack = NSStackView()
    private var pending: DispatchWorkItem?
    private var cancel: CancelToken?
    private var work: DispatchQueue?
    private var shownGeneration: Int?
    private var slow = false
    private(set) var mode = MarkdownMode.edit
    private(set) var reader: MarkdownReader?
    var following: Bool { followButton.state == .on }
    var reading: Bool { mode == .preview || reader?.focused == true }

    private static let formats = [
        ("見出し 1", "h1", "1"), ("見出し 2", "h2", "2"), ("見出し 3", "h3", "3"),
        ("見出し 4", "h4", "4"), ("見出し 5", "h5", "5"), ("見出し 6", "h6", "6"),
        ("太字", "bold", "b"), ("斜体", "italic", "i"), ("取り消し線", "strike", ""),
        ("リンク", "link", "k"), ("インラインコード", "code", ""), ("コードブロック", "fence", ""),
        ("引用", "quote", ""), ("箇条書き", "bullet", ""), ("番号付きリスト", "number", ""),
        ("タスクリスト", "task", ""), ("表を挿入", "table", ""), ("表の列幅を整える", "alignTable", "")
    ]

    static func menu(formatsOnly: Bool = false, target: EditorWindowController? = nil) -> NSMenu {
        let menu = NSMenu(title: "Markdown")
        func add(_ name: String, _ key: String, _ shortcut: String = "", _ flags: NSEvent.ModifierFlags = .command) {
            let item = menu.addItem(withTitle: name, action: #selector(EditorWindowController.markdownAction(_:)), keyEquivalent: formatsOnly ? "" : shortcut)
            item.representedObject = key
            item.keyEquivalentModifierMask = flags
            item.target = target
        }
        if formatsOnly {
            menu.addItem(withTitle: "書式", action: nil, keyEquivalent: "")
        } else {
            add("編集", "edit", "1", [.command, .option])
            add("分割", "split", "2", [.command, .option])
            add("プレビュー", "preview", "3", [.command, .option])
            add("編集とプレビューの間を移動", "focus", "4", [.command, .option])
            add("原文へ", "source")
            add("プレビューを更新", "refresh")
            add("編集位置に追従", "follow")
            add("Markdown をプレビューで開く", "default")
            menu.addItem(.separator())
        }
        for (label, key, shortcut) in formats {
            if ["bold", "quote", "table"].contains(key) { menu.addItem(.separator()) }
            add(label, key, shortcut, key.hasPrefix("h") ? [.command, .control] : .command)
        }
        return menu
    }

    init(_ owner: EditorWindowController, bar: NSView) {
        self.owner = owner
        self.bar = bar
        super.init()
        modes.target = self
        modes.action = #selector(switchMode)
        modes.selectedSegment = 0
        modes.setAccessibilityLabel("Markdown 表示")
        formatMenu.menu = Self.menu(formatsOnly: true, target: owner)
        formatMenu.setAccessibilityLabel("Markdown 書式")
        followButton.state = .on
        followButton.target = self
        followButton.action = #selector(setFollow)
        followButton.toolTip = "編集位置にプレビューを追従させる"
        updateButton.target = self
        updateButton.action = #selector(refresh)
        updateButton.toolTip = "未保存の原文からプレビューを更新"
        state.font = .systemFont(ofSize: 11)
        state.lineBreakMode = .byTruncatingTail
        state.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        state.setContentHuggingPriority(.defaultLow, for: .horizontal)
        stack.orientation = .horizontal
        stack.spacing = 8
        stack.alignment = .centerY
        for control in [modes, formatMenu, state, followButton, updateButton] as [NSControl] {
            control.controlSize = .small
            stack.addArrangedSubview(control)
        }
        stack.translatesAutoresizingMaskIntoConstraints = false
        bar.addSubview(stack)
        NSLayoutConstraint.activate([
            stack.leadingAnchor.constraint(equalTo: bar.leadingAnchor, constant: 10),
            stack.trailingAnchor.constraint(equalTo: bar.trailingAnchor, constant: -10),
            stack.centerYAnchor.constraint(equalTo: bar.centerYAnchor)
        ])
        controls()
        apply(owner.editor.theme)
    }

    func apply(_ theme: Theme) {
        bar.wantsLayer = true
        bar.layer?.backgroundColor = theme.color(theme.gutterBackground).cgColor
        state.textColor = theme.color(theme.gutterForeground)
        reader?.apply(theme)
    }

    private func controls() {
        modes.selectedSegment = MarkdownMode.allCases.firstIndex(of: mode) ?? 0
        formatMenu.isHidden = mode == .preview
        followButton.isHidden = mode != .split
        updateButton.isHidden = mode == .edit
    }

    func validate(_ item: NSMenuItem, _ key: String) -> Bool {
        if let requested = MarkdownMode(rawValue: key) {
            item.state = requested == mode ? .on : .off
            return true
        }
        switch key {
        case "follow": item.state = following ? .on : .off; return mode == .split
        case "focus": return mode == .split
        case "default": item.state = SettingsStore.shared.settings.markdownOpenInPreview ? .on : .off; return true
        case "refresh": return reader != nil && updateButton.isEnabled
        case "source": return reader != nil && shownGeneration == owner?.editor.model.generation
        default:
            guard let ed = owner?.editor else { return false }
            return !reading && ed.rect == nil && !ed.model.isReadOnly && !ed.hasMarkedText()
        }
    }

    func performCommand(_ key: String) {
        guard let owner else { return }
        if let requested = MarkdownMode(rawValue: key) { show(requested); return }
        switch key {
        case "focus":
            guard mode == .split else { return }
            if reading { owner.window?.makeFirstResponder(owner.editor) }
            else { focusReader() }
        case "follow": followButton.state = following ? .off : .on; setFollow()
        case "default": SettingsStore.shared.update { $0.markdownOpenInPreview.toggle() }
        case "refresh": refresh()
        case "source": jumpToSource()
        default:
            let ed = owner.editor
            guard !reading, ed.rect == nil, !ed.hasMarkedText(), !ed.model.isReadOnly else { NSSound.beep(); return }
            do {
                try ed.model.applyMarkdown(key)
                ed.afterEdit()
                owner.window?.makeFirstResponder(ed)
            } catch { owner.statusBar.flash(error.localizedDescription); NSSound.beep() }
        }
    }

    @objc private func switchMode() { show(MarkdownMode.allCases[modes.selectedSegment]) }
    @objc private func setFollow() { if following { sourceMoved(scrolling: false) } }
    @objc func refresh() { schedule(immediate: true, forced: true) }

    func show(_ next: MarkdownMode) {
        guard let owner, mode != next else { return }
        owner.editor.unmarkText()
        if next != .edit && owner.editor.model.table.length > MarkdownPreview.maxBytes {
            owner.statusBar.flash("8 MiB を超える文書は原文のみ表示できます。")
            controls()
            return
        }
        mode = next
        controls()
        let create = next != .edit && reader == nil
        if create { reader = MarkdownReader(theme: owner.editor.theme, controller: self) }
        owner.displayMarkdown(mode, reader: reader)
        if next == .edit { clear() }
        else if create { schedule(immediate: true, forced: false) }
    }

    func focusReader() { if let reader { owner?.window?.makeFirstResponder(reader.text) } }

    private func clear() {
        cancelWork()
        reader?.releaseImages()
        reader?.removeFromSuperview()
        reader = nil
        work = nil
        shownGeneration = nil
        slow = false
        state.stringValue = ""
    }

    func remove() {
        clear()
        stack.removeFromSuperview()
    }

    private func cancelWork() {
        pending?.cancel()
        pending = nil
        cancel?.cancel()
        cancel = nil
    }

    func changed() {
        guard reader != nil else { return }
        schedule(immediate: false, forced: false)
    }

    private func schedule(immediate: Bool, forced: Bool) {
        cancelWork()
        guard let ed = owner?.editor, let reader else { return }
        let size = ed.model.table.length
        reader.sourceButton.isEnabled = false
        updateButton.isEnabled = size <= MarkdownPreview.maxBytes
        if size > MarkdownPreview.maxBytes {
            show(.edit)
            owner?.statusBar.flash("8 MiB を超えたためプレビューを閉じました。")
            return
        }
        if !forced && (size > MarkdownPreview.autoLimit || slow) {
            state.stringValue = "未反映"
            updateButton.title = "手動更新"
            if reader.document == nil { reader.message("この文書は手動更新です。「手動更新」を押すと表示します。") }
            return
        }
        updateButton.title = size > MarkdownPreview.autoLimit || slow ? "手動更新" : "更新"
        state.stringValue = "更新中…"
        let task = DispatchWorkItem { [weak self] in self?.start(forced: forced) }
        pending = task
        DispatchQueue.main.asyncAfter(deadline: .now() + (immediate ? 0 : 0.18), execute: task)
    }

    private func start(forced: Bool) {
        guard let ed = owner?.editor, reader != nil else { return }
        if ed.hasMarkedText() {
            schedule(immediate: false, forced: forced)
            return
        }
        let table = ed.model.table, generation = ed.model.generation
        let token = CancelToken()
        cancel = token
        let queue = work ?? DispatchQueue(label: "LightWrite.Markdown", qos: .userInitiated)
        work = queue
        queue.async { [weak self] in
            guard !token.isCancelled else { return }
            let start = ProcessInfo.processInfo.systemUptime
            let result = Result { try MarkdownPreview(table, cancel: token) }
            let elapsed = ProcessInfo.processInfo.systemUptime - start
            guard !token.isCancelled else { return }
            DispatchQueue.main.async { [weak self] in
                guard let self, self.cancel === token, !token.isCancelled, let reader = self.reader,
                      let editor = self.owner?.editor, editor.model.generation == generation else { return }
                self.cancel = nil
                if editor.hasMarkedText() { self.schedule(immediate: false, forced: forced); return }
                switch result {
                case .success(let document):
                    let source = self.mode == .split && self.following ? editor.model.selections.last?.head : nil
                    if forced { reader.images.reset() }
                    reader.load(document, source: source, file: self.owner?.doc?.fileURL)
                    self.shownGeneration = generation
                    self.slow = elapsed > 0.35
                    reader.sourceButton.isEnabled = true
                    self.state.stringValue = ""
                    self.updateButton.title = table.length > MarkdownPreview.autoLimit || self.slow ? "手動更新" : "更新"
                case .failure(let error):
                    self.shownGeneration = nil
                    self.state.stringValue = "表示できません"
                    reader.message(error.localizedDescription)
                }
            }
        }
    }

    func sourceMoved(scrolling: Bool) {
        guard mode == .split, following, let ed = owner?.editor, !ed.hasMarkedText(),
              shownGeneration == ed.model.generation, let reader else { return }
        let offset = scrolling ? ed.model.table.lineStart(ed.topVisibleLine().line) : (ed.model.selections.last?.head ?? 0)
        reader.reveal(offset)
    }

    @objc func jumpToSource() {
        guard let ed = owner?.editor, shownGeneration == ed.model.generation, let offset = reader?.sourcePosition else { return }
        if mode == .preview { show(.split) }
        ed.setSelections([Selection(offset)])
        ed.scrollToVisible(offset, center: true)
        owner?.window?.makeFirstResponder(ed)
    }
}
