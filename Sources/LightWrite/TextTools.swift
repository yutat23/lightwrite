import AppKit
import LightWriteCore

/// Annotations are shared by both views of the same document.
final class EditorAnnotations {
    static let colors: [NSColor] = [.systemRed, .systemBlue, .systemGreen, .systemYellow, .systemPurple]
    struct Marker {
        let word: String
        let color: Int
        let matcher: Matcher
    }
    var markers: [Marker] = []
    var bookmarks: Set<Int> = []
    var processing = false

    func adjust(_ change: TextChange) {
        guard !bookmarks.isEmpty, change.lineDelta != 0 else { return }
        bookmarks = Set(bookmarks.map { line in
            if line <= change.firstLine { return line }
            return line > change.oldLastLine ? line + change.lineDelta : min(line, change.newLastLine)
        })
    }

    func toggle(_ word: String, color: Int) {
        if let i = markers.firstIndex(where: { $0.word == word }) {
            if markers.remove(at: i).color == color { return }
        }
        guard let regex = try? Regex(word, options: SearchOptions(caseSensitive: true)) else { return }
        markers.append(Marker(word: word, color: color, matcher: regex.makeMatcher()))
    }
}

extension AppDelegate {
    @objc private func checkUpdates(_ sender: Any?) { LightWriteUpdate.check(manual: true) }

    @objc private func toggleUpdates(_ sender: NSMenuItem) {
        LightWriteUpdate.automatic.toggle()
        sender.state = LightWriteUpdate.automatic ? .on : .off
    }

    func addToolMenus(edit: NSMenu, find: NSMenu, view: NSMenu, app: NSMenu) {
        let check = app.insertItem(withTitle: "アップデートを確認…", action: #selector(checkUpdates(_:)), keyEquivalent: "", at: 1)
        check.target = self
        let automatic = app.insertItem(withTitle: "起動時にアップデートを自動確認", action: #selector(toggleUpdates(_:)), keyEquivalent: "", at: 2)
        automatic.target = self
        automatic.state = LightWriteUpdate.automatic ? .on : .off

        func submenu(_ parent: NSMenu, _ title: String) -> NSMenu {
            let menu = NSMenu(title: title)
            parent.addItem(withTitle: title, action: nil, keyEquivalent: "").submenu = menu
            return menu
        }
        func operation(_ menu: NSMenu, _ name: String, _ tool: TextTool, saved: Bool = false) {
            let item = menu.addItem(withTitle: name, action: #selector(EditorWindowController.runTool(_:)), keyEquivalent: "")
            item.representedObject = tool.rawValue
            item.tag = saved ? 1 : 0
        }
        find.addItem(.separator())
        submenu(find, "検索・置換履歴").delegate = FindHistory.shared
        operation(find, "一致行を元の行番号付きで表示", .filterNumbered)
        operation(find, "一致する行を新規書類に抽出", .filter)
        operation(find, "一致する行を除いて抽出", .exclude)
        operation(find, "一致文字列を抽出", .extract)
        operation(find, "一致文字列を集計", .count)
        find.addItem(.separator())
        let f2 = String(UnicodeScalar(NSF2FunctionKey)!)
        for (index, name) in ["ブックマークの切り替え", "次のブックマーク", "前のブックマーク", "ブックマークをすべて解除"].enumerated() {
            let item = find.addItem(withTitle: name, action: #selector(EditorWindowController.bookmark(_:)), keyEquivalent: index == 3 ? "" : f2)
            item.keyEquivalentModifierMask = index == 0 ? .command : index == 2 ? .shift : []
            item.tag = index
        }
        let markers = submenu(find, "選択文字列にマーカーを付ける")
        for (index, name) in ["赤", "青", "緑", "黄", "紫", "すべて解除"].enumerated() {
            markers.addItem(withTitle: name, action: #selector(EditorWindowController.mark(_:)), keyEquivalent: "").tag = index
        }
        let data = submenu(edit, "データ加工")
        operation(data, "CSV を TSV に変換", .csvToTsv)
        operation(data, "TSV を CSV に変換", .tsvToCsv)
        operation(data, "CSV の列を抽出…", .csvColumn)
        data.addItem(.separator())
        operation(data, "JSON を整形", .prettyJson)
        operation(data, "JSON を圧縮", .minifyJson)
        view.addItem(.separator())
        operation(view, "最後に保存した内容と比較", .diff, saved: true)
        operation(view, "別のファイルと比較…", .diff)
    }
}

extension EditorWindowController {
    @objc func bookmark(_ item: NSMenuItem) {
        guard let marks = doc?.annotations else { return }
        let line = editor.model.table.line(at: editor.model.selections.last?.head ?? 0)
        let sorted = marks.bookmarks.sorted()
        switch item.tag {
        case 0:
            if !marks.bookmarks.insert(line).inserted { marks.bookmarks.remove(line) }
        case 1, 2:
            let next = item.tag == 1 ? sorted.first { $0 > line } ?? sorted.first : sorted.last { $0 < line } ?? sorted.last
            guard let next else { statusBar.flash("ブックマークがありません"); return }
            goTo(line: next + 1)
        default: marks.bookmarks.removeAll()
        }
        for pane in panes { pane.needsDisplay = true }
    }

    @objc func mark(_ item: NSMenuItem) {
        guard let marks = doc?.annotations else { return }
        if EditorAnnotations.colors.indices.contains(item.tag) {
            guard let selection = editor.model.selections.last, !selection.isEmpty, selection.range.count <= 4096 else {
                statusBar.flash("マーカーを付ける文字列を選択してください（最大4096バイト）"); return
            }
            let word = editor.model.table.string(in: selection.range)
            guard !word.contains("\n") else { statusBar.flash("1行の中で選択してください"); return }
            guard marks.markers.count < 32 || marks.markers.contains(where: { $0.word == word }) else {
                statusBar.flash("マーカーは32個まで設定できます"); return
            }
            marks.toggle(word, color: item.tag)
        } else { marks.markers.removeAll() }
        for pane in panes { pane.needsDisplay = true }
    }

    @objc func runTool(_ sender: NSMenuItem) {
        guard let raw = sender.representedObject as? String, let tool = TextTool(rawValue: raw), let doc else { return }
        guard !doc.annotations.processing else { statusBar.flash("処理の終了を待ってください"); return }
        let search = SharedFindState.shared
        var pattern = search.query
        let usesFind = [.filter, .filterNumbered, .exclude, .extract, .count].contains(tool)
        if usesFind && pattern.isEmpty {
            findBar.controller?.show(replace: tool == .extract || tool == .count)
            statusBar.flash("検索条件を入力してからもう一度実行してください")
            return
        }
        if usesFind { FindHistory.shared.remember() }
        var comparison: URL?
        if tool == .diff {
            if sender.tag == 1 {
                guard let url = doc.fileURL else { statusBar.flash("保存先がありません"); return }
                comparison = url
            } else {
                let panel = NSOpenPanel()
                panel.message = "比較するファイルを選択してください。"
                guard panel.runModal() == .OK, let url = panel.url else { return }
                comparison = url
            }
        } else if tool == .csvColumn {
            let alert = NSAlert()
            alert.messageText = "CSV の列番号（先頭は 1）"
            let field = NSTextField(frame: NSRect(x: 0, y: 0, width: 200, height: 24))
            field.stringValue = "1"
            alert.accessoryView = field
            alert.window.initialFirstResponder = field
            alert.addButton(withTitle: "抽出")
            alert.addButton(withTitle: "キャンセル")
            guard alert.runModal() == .alertFirstButtonReturn else { return }
            pattern = field.stringValue
        }
        let table = editor.model.table
        var range = 0..<table.length
        if !usesFind && tool != .diff, let s = editor.model.selections.last, !s.isEmpty { range = s.range }
        let (scope, query, compare) = (range, pattern, comparison)
        let (replacement, options) = (search.replacement, search.options)
        let title = sender.title
        doc.annotations.processing = true
        statusBar.flash("処理中…")
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let result = Result { () throws -> PieceTable in
                let value = try compare.map { try TextLoader.load(url: $0).table.string } ?? query
                return try tool.transform(table, range: scope, pattern: value, replacement: replacement, options: options)
            }
            DispatchQueue.main.async {
                guard let self, let doc = self.doc else { return }
                doc.annotations.processing = false
                do {
                    let output = try result.get()
                    if output.isEmpty { self.statusBar.flash("抽出結果は空です"); return }
                    guard let d = try NSDocumentController.shared.openUntitledDocumentAndDisplay(true) as? Document else { return }
                    d.displayName = title
                    d.fileSize = output.length
                    if tool == .diff { d.languageName = "Diff" }
                    if tool == .prettyJson || tool == .minifyJson { d.languageName = "JSON" }
                    d.model.reset(output)
                    d.editorController?.documentDidLoad()
                    d.updateChangeCount(.changeDone)
                } catch { NSAlert(error: error).runModal() }
            }
        }
    }
}
