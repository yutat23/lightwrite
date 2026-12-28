import AppKit
import LightWriteCore

final class AppDelegate: NSObject, NSApplicationDelegate, NSMenuDelegate {
    private var languageMenu = NSMenu(title: "シンタックス")
    private var themeMenu = NSMenu(title: "テーマ")

    func applicationWillFinishLaunching(_ notification: Notification) {
        _ = SettingsStore.shared
        NSApp.mainMenu = buildMainMenu()
        NSApp.servicesProvider = self
        NSUpdateDynamicServices()
        applyAppearance()
        NotificationCenter.default.addObserver(forName: .settingsChanged, object: nil, queue: .main) { [weak self] _ in self?.applyAppearance() }
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.activate(ignoringOtherApps: true)
        LightWriteUpdate.start()
        SelfTest.runIfRequested()
    }

    func applicationShouldOpenUntitledFile(_ sender: NSApplication) -> Bool {
        ProcessInfo.processInfo.environment["LIGHTWRITE_SELFTEST"] == nil
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        // Let the current file finish safely and show which changes have already been applied.
        for window in sender.windows {
            if let grep = window.windowController as? GrepWindowController, grep.applying {
                _ = grep.windowShouldClose(window)
                window.makeKeyAndOrderFront(nil)
                return .terminateCancel
            }
        }
        return .terminateNow
    }
    func applicationSupportsSecureRestorableState(_ app: NSApplication) -> Bool { true }

    private func applyAppearance() {
        let wanted: NSAppearance?
        switch SettingsStore.shared.settings.appearance {
        case .system: wanted = nil
        case .light: wanted = NSAppearance(named: .aqua)
        case .dark: wanted = NSAppearance(named: .darkAqua)
        }
        // Assigning (even the same value) notifies effectiveAppearance observers.
        if NSApp.appearance?.name != wanted?.name { NSApp.appearance = wanted }
    }

    // MARK: Services (Finder / file manager context menu)

    private func fileURLs(_ pboard: NSPasteboard) -> [URL] {
        (pboard.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL]) ?? []
    }

    /// 「LightWriteで開く」: opens the selected files.
    @objc func openFilesService(_ pboard: NSPasteboard, userData: String?, error: AutoreleasingUnsafeMutablePointer<NSString?>) {
        let urls = fileURLs(pboard)
        guard !urls.isEmpty else { error.pointee = "ファイルが選択されていません"; return }
        NSApp.activate(ignoringOtherApps: true)
        for url in urls {
            NSDocumentController.shared.openDocument(withContentsOf: url, display: true) { _, _, err in
                if let err { NSApp.presentError(err) }
            }
        }
    }

    /// 「LightWriteでGrep」: opens the Grep window for the selected folder.
    @objc func grepFolderService(_ pboard: NSPasteboard, userData: String?, error: AutoreleasingUnsafeMutablePointer<NSString?>) {
        guard let folder = fileURLs(pboard).first else { error.pointee = "フォルダが選択されていません"; return }
        NSApp.activate(ignoringOtherApps: true)
        GrepWindowController.shared.show(folder: folder, pattern: nil)
    }

    // MARK: Actions

    @objc func showSettings(_ sender: Any?) {
        SettingsWindowController.shared.showWindow(nil)
        SettingsWindowController.shared.window?.center()
    }

    @objc func showGrep(_ sender: Any?) {
        if let wc = NSApp.keyWindow?.windowController as? EditorWindowController {
            wc.showGrepForDocument(sender)
        } else {
            GrepWindowController.shared.show(folder: nil, pattern: nil)
        }
    }

    private var activeReader: MarkdownReader? {
        guard let md = (NSApp.keyWindow?.windowController as? EditorWindowController)?.markdown, md.reading else { return nil }
        return md.reader
    }
    @objc func increaseFontSize(_ sender: Any?) {
        if let reader = activeReader { reader.zoom(1); return }
        SettingsStore.shared.update { $0.fontSize = min(72, $0.fontSize + 1) }
    }
    @objc func decreaseFontSize(_ sender: Any?) {
        if let reader = activeReader { reader.zoom(-1); return }
        SettingsStore.shared.update { $0.fontSize = max(6, $0.fontSize - 1) }
    }
    @objc func resetFontSize(_ sender: Any?) {
        if let reader = activeReader { reader.zoom(0); return }
        SettingsStore.shared.update { $0.fontSize = AppSettings().fontSize }
    }

    @objc func selectTheme(_ sender: NSMenuItem) {
        guard let name = sender.representedObject as? String, let t = SettingsStore.shared.themes.first(where: { $0.name == name }) else { return }
        SettingsStore.shared.update { s in if t.isDark { s.darkTheme = name } else { s.lightTheme = name } }
    }

    @objc func openSettingsFile(_ sender: Any?) {
        NSDocumentController.shared.openDocument(withContentsOf: SettingsStore.shared.settingsURL, display: true) { _, _, _ in }
    }

    // MARK: Menu

    static func encodingReopenMenu() -> NSMenu {
        let m = NSMenu()
        for e in TextEncoding.allCases {
            let item = m.addItem(withTitle: e.displayName, action: #selector(EditorWindowController.reopenWithEncoding(_:)), keyEquivalent: "")
            item.representedObject = e.rawValue
        }
        return m
    }

    func menuNeedsUpdate(_ menu: NSMenu) {
        if let item = menu.items.first(where: { $0.action == #selector(NSWindow.toggleFullScreen(_:)) }) {
            let full = NSApp.keyWindow?.styleMask.contains(.fullScreen) == true
            item.title = full ? "フルスクリーンを解除" : "フルスクリーンにする"
            return
        }
        if menu === languageMenu {
            menu.removeAllItems()
            menu.addItem(withTitle: "プレーンテキスト", action: #selector(EditorWindowController.selectLanguage(_:)), keyEquivalent: "")
            menu.addItem(.separator())
            for d in LanguageRegistry.definitions.sorted(by: { $0.name.localizedStandardCompare($1.name) == .orderedAscending }) {
                let item = menu.addItem(withTitle: d.name, action: #selector(EditorWindowController.selectLanguage(_:)), keyEquivalent: "")
                item.representedObject = d.name
            }
        } else if menu === themeMenu {
            menu.removeAllItems()
            let s = SettingsStore.shared.settings
            for dark in [false, true] {
                let header = menu.addItem(withTitle: dark ? "ダーク" : "ライト", action: nil, keyEquivalent: "")
                header.isEnabled = false
                for t in SettingsStore.shared.themes where t.isDark == dark {
                    let item = menu.addItem(withTitle: t.name, action: #selector(selectTheme(_:)), keyEquivalent: "")
                    item.representedObject = t.name
                    item.target = self
                    item.state = (dark ? s.darkTheme : s.lightTheme) == t.name ? .on : .off
                    item.indentationLevel = 1
                }
            }
        }
    }

    private func item(_ title: String, _ action: Selector?, _ key: String = "", _ mods: NSEvent.ModifierFlags = .command, target: AnyObject? = nil) -> NSMenuItem {
        let i = NSMenuItem(title: title, action: action, keyEquivalent: key)
        i.keyEquivalentModifierMask = mods
        i.target = target
        return i
    }

    private func buildMainMenu() -> NSMenu {
        let main = NSMenu()
        let name = "LightWrite"

        // App
        let app = NSMenu(title: name)
        app.addItem(item("\(name) について", #selector(NSApplication.orderFrontStandardAboutPanel(_:))))
        app.addItem(.separator())
        app.addItem(item("設定…", #selector(showSettings(_:)), ",", target: self))
        app.addItem(.separator())
        let services = NSMenu(title: "サービス")
        let servicesItem = item("サービス", nil)
        servicesItem.submenu = services
        NSApp.servicesMenu = services
        app.addItem(servicesItem)
        app.addItem(.separator())
        app.addItem(item("\(name) を隠す", #selector(NSApplication.hide(_:)), "h"))
        app.addItem(item("ほかを隠す", #selector(NSApplication.hideOtherApplications(_:)), "h", [.command, .option]))
        app.addItem(item("すべてを表示", #selector(NSApplication.unhideAllApplications(_:))))
        app.addItem(.separator())
        app.addItem(item("\(name) を終了", #selector(NSApplication.terminate(_:)), "q"))
        addSubmenu(main, app)

        // File
        let file = NSMenu(title: "ファイル")
        file.addItem(item("新規", #selector(NSDocumentController.newDocument(_:)), "n"))
        file.addItem(item("開く…", #selector(NSDocumentController.openDocument(_:)), "o"))
        let recent = NSMenu(title: "最近使った項目を開く")
        recent.addItem(item("メニューを消去", #selector(NSDocumentController.clearRecentDocuments(_:))))
        let recentItem = item("最近使った項目を開く", nil)
        recentItem.submenu = recent
        file.addItem(recentItem)
        file.addItem(item("閉じたファイルを開き直す", #selector(reopenClosed(_:)), "t", [.command, .shift], target: self))
        file.addItem(.separator())
        file.addItem(item("閉じる", #selector(NSWindow.performClose(_:)), "w"))
        file.addItem(item("保存", #selector(NSDocument.save(_:)), "s"))
        file.addItem(item("別名で保存…", #selector(NSDocument.saveAs(_:)), "s", [.command, .shift]))
        file.addItem(item("複製", #selector(NSDocument.duplicate(_:))))
        file.addItem(item("最後に保存した状態に戻す", #selector(NSDocument.revertToSaved(_:))))
        file.addItem(item("再読み込み", #selector(EditorWindowController.reloadFromDisk(_:)), "r"))
        let reopen = item("文字コードを指定して開き直す", nil)
        reopen.submenu = AppDelegate.encodingReopenMenu()
        file.addItem(reopen)
        file.addItem(.separator())
        file.addItem(item("Finder で表示", #selector(Document.showInFinder(_:))))
        file.addItem(item("ファイルのパスをコピー", #selector(EditorWindowController.copyFilePath(_:))))
        file.addItem(.separator())
        file.addItem(item("ページ設定…", #selector(NSDocument.runPageLayout(_:)), "p", [.command, .shift]))
        file.addItem(item("プリント…", #selector(NSDocument.printDocument(_:)), "p"))
        file.addItem(.separator())
        file.addItem(item("セッションを保存…", #selector(saveSession(_:)), target: self))
        file.addItem(item("セッションを復元", #selector(restoreSession(_:)), target: self))
        addSubmenu(main, file)

        // Edit
        let edit = NSMenu(title: "編集")
        edit.addItem(item("取り消す", #selector(EditorView.undo(_:)), "z"))
        edit.addItem(item("やり直す", #selector(EditorView.redo(_:)), "z", [.command, .shift]))
        edit.addItem(.separator())
        edit.addItem(item("カット", #selector(EditorView.cut(_:)), "x"))
        edit.addItem(item("コピー", #selector(EditorView.copy(_:)), "c"))
        edit.addItem(item("ペースト", #selector(EditorView.paste(_:)), "v"))
        edit.addItem(item("削除", #selector(EditorView.delete(_:))))
        edit.addItem(item("すべてを選択", #selector(NSResponder.selectAll(_:)), "a"))
        edit.addItem(.separator())
        let select = NSMenu(title: "選択")
        select.addItem(item("行を選択", #selector(NSResponder.selectLine(_:)), "l", [.command, .shift]))
        select.addItem(item("単語を選択", #selector(NSResponder.selectWord(_:))))
        select.addItem(item("次の一致を選択に追加", #selector(EditorView.selectNextOccurrence(_:)), "d"))
        select.addItem(item("すべての一致を選択", #selector(EditorView.selectAllOccurrences(_:)), "g", [.command, .control]))
        select.addItem(item("括弧の中を選択", #selector(EditorView.selectInBrackets(_:)), "m", [.command, .shift]))
        select.addItem(.separator())
        let rectHelp = item("矩形選択: ⌥ ドラッグ / ⌥⇧↑↓", nil)
        rectHelp.isEnabled = false
        select.addItem(rectHelp)
        addSubmenu(edit, select)
        let lines = NSMenu(title: "行")
        lines.addItem(item("インデント", #selector(EditorView.shiftRight(_:)), "]"))
        lines.addItem(item("インデント解除", #selector(EditorView.shiftLeft(_:)), "["))
        lines.addItem(item("コメントの切り替え", #selector(EditorView.toggleComment(_:)), "/"))
        lines.addItem(.separator())
        lines.addItem(item("行を複製", #selector(EditorView.duplicateLine(_:)), "d", [.command, .shift]))
        lines.addItem(item("行を削除", #selector(EditorView.deleteLine(_:)), "k", [.command, .shift]))
        lines.addItem(item("行を上へ移動", #selector(EditorView.moveLineUp(_:)), String(UnicodeScalar(NSUpArrowFunctionKey)!), [.option]))
        lines.addItem(item("行を下へ移動", #selector(EditorView.moveLineDown(_:)), String(UnicodeScalar(NSDownArrowFunctionKey)!), [.option]))
        lines.addItem(.separator())
        lines.addItem(item("行を結合", #selector(EditorView.joinLines(_:)), "j", [.command, .shift]))
        lines.addItem(item("行をソート", #selector(EditorView.sortLines(_:))))
        lines.addItem(item("行をソート（降順）", #selector(EditorView.sortLinesDescending(_:))))
        lines.addItem(item("行の順序を反転", #selector(EditorView.reverseLines(_:))))
        lines.addItem(item("重複行を削除", #selector(EditorView.removeDuplicateLines(_:))))
        lines.addItem(item("行末の空白を削除", #selector(EditorView.trimTrailingWhitespace(_:))))
        addSubmenu(edit, lines)
        let convert = NSMenu(title: "変換")
        convert.addItem(item("大文字に", #selector(NSResponder.uppercaseWord(_:)), "u", [.command, .shift]))
        convert.addItem(item("小文字に", #selector(NSResponder.lowercaseWord(_:)), "u", [.command, .option, .shift]))
        convert.addItem(item("先頭を大文字に", #selector(NSResponder.capitalizeWord(_:))))
        convert.addItem(.separator())
        convert.addItem(item("全角 → 半角", #selector(EditorView.toHalfWidth(_:))))
        convert.addItem(item("半角 → 全角", #selector(EditorView.toFullWidth(_:))))
        convert.addItem(.separator())
        convert.addItem(item("インデントのタブ → 空白", #selector(EditorView.tabsToSpaces(_:))))
        convert.addItem(item("インデントの空白 → タブ", #selector(EditorView.spacesToTabs(_:))))
        addSubmenu(edit, convert)
        edit.addItem(.separator())
        edit.addItem(item("絵文字と記号", #selector(NSApplication.orderFrontCharacterPalette(_:)), " ", [.command, .control]))
        addSubmenu(main, edit)

        // Find
        let find = NSMenu(title: "検索")
        find.addItem(item("検索…", #selector(EditorWindowController.showFind(_:)), "f"))
        find.addItem(item("置換…", #selector(EditorWindowController.showReplace(_:)), "f", [.command, .option]))
        find.addItem(item("次を検索", #selector(EditorWindowController.findNextMatch(_:)), "g"))
        find.addItem(item("前を検索", #selector(EditorWindowController.findPreviousMatch(_:)), "g", [.command, .shift]))
        find.addItem(item("選択部分を検索に使用", #selector(EditorWindowController.useSelectionForFind(_:)), "e"))
        find.addItem(item("すべて置換", #selector(EditorWindowController.replaceAllMatches(_:))))
        find.addItem(.separator())
        find.addItem(item("Grep（複数ファイル検索）…", #selector(showGrep(_:)), "f", [.command, .shift], target: self))
        find.addItem(.separator())
        find.addItem(item("指定行へ移動…", #selector(EditorWindowController.goToLine(_:)), "l"))
        find.addItem(item("対応する括弧へ移動", #selector(EditorView.goToBracket(_:)), "b", [.command, .control]))
        addSubmenu(main, find)

        // View
        let view = NSMenu(title: "表示")
        view.addItem(item("読み取り専用", #selector(EditorWindowController.toggleReadOnly(_:))))
        view.addItem(item("ログの末尾に追従", #selector(EditorWindowController.toggleFollow(_:))))
        view.addItem(item("ログ追従を一時停止", #selector(EditorWindowController.pauseFollow(_:))))
        view.addItem(item("上下に分割", #selector(EditorWindowController.toggleSplit(_:))))
        let markdown = item("Markdown", nil)
        markdown.submenu = MarkdownController.menu()
        view.addItem(markdown)
        view.addItem(.separator())
        view.addItem(item("右端で折り返す", #selector(EditorWindowController.toggleWrap(_:)), "w", [.command, .option]))
        view.addItem(item("行番号", #selector(EditorWindowController.toggleLineNumbers(_:))))
        view.addItem(item("ルーラ", #selector(EditorWindowController.toggleRuler(_:)), "r", [.command, .control]))
        view.addItem(item("不可視文字", #selector(EditorWindowController.toggleInvisibles(_:)), "i", [.command, .option]))
        view.addItem(item("ステータスバー", #selector(EditorWindowController.toggleStatusBar(_:))))
        view.addItem(item("ミニマップ", #selector(EditorWindowController.toggleMinimap(_:)), "m", [.command, .control]))
        view.addItem(.separator())
        view.addItem(item("文字を大きく", #selector(increaseFontSize(_:)), "+", target: self))
        view.addItem(item("文字を小さく", #selector(decreaseFontSize(_:)), "-", target: self))
        view.addItem(item("標準のサイズ", #selector(resetFontSize(_:)), "0", target: self))
        view.addItem(.separator())
        languageMenu.delegate = self
        let langItem = item("シンタックス", nil)
        langItem.submenu = languageMenu
        view.addItem(langItem)
        themeMenu.delegate = self
        let themeItem = item("テーマ", nil)
        themeItem.submenu = themeMenu
        view.addItem(themeItem)
        view.addItem(.separator())
        let tb = item("ツールバーをカスタマイズ…", #selector(NSWindow.runToolbarCustomizationPalette(_:)))
        view.addItem(tb)
        view.delegate = self
        view.addItem(item("フルスクリーンにする", #selector(NSWindow.toggleFullScreen(_:)), "f", [.command, .control]))
        addSubmenu(main, view)
        addToolMenus(edit: edit, find: find, view: view, app: app)

        // Window
        let window = NSMenu(title: "ウインドウ")
        window.addItem(item("しまう", #selector(NSWindow.performMiniaturize(_:)), "m"))
        window.addItem(item("拡大/縮小", #selector(NSWindow.performZoom(_:))))
        window.addItem(.separator())
        window.addItem(item("すべてを手前に移動", #selector(NSApplication.arrangeInFront(_:))))
        NSApp.windowsMenu = window
        addSubmenu(main, window)

        // Help
        let help = NSMenu(title: "ヘルプ")
        help.addItem(item("settings.json を開く", #selector(openSettingsFile(_:)), target: self))
        NSApp.helpMenu = help
        addSubmenu(main, help)
        return main
    }

    private func addSubmenu(_ parent: NSMenu, _ menu: NSMenu) {
        let i = NSMenuItem(title: menu.title, action: nil, keyEquivalent: "")
        i.submenu = menu
        parent.addItem(i)
    }
}
