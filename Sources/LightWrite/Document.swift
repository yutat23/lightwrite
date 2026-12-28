import AppKit
import LightWriteCore
import UniformTypeIdentifiers

@objc(Document)
final class Document: NSDocument {
    // AppKit may load a file off the main thread before it appears in `documents`.
    private static let openingLock = NSLock()
    private static var opening: [UUID: URL] = [:]
    private let openingID = UUID()
    static var loadingURLs: [URL] { openingLock.withLock { Array(opening.values) } }

    let model = TextModel()
    let annotations = EditorAnnotations()
    var encoding: TextEncoding = SettingsStore.shared.settings.defaultEncoding
    var hasBOM = false
    var lineEnding: LineEnding = SettingsStore.shared.settings.defaultLineEnding
    var mixedLineEndings = false
    var invalidSequences = 0
    var fileSize = 0
    var languageName: String?
    private(set) var savedStateID = 0
    private(set) var diskStamp: DiskStamp?
    private var loading = false

    var editorController: EditorWindowController? { windowControllers.first as? EditorWindowController }
    var isLarge: Bool { fileSize > SettingsStore.shared.settings.largeFileThresholdMB << 20 }

    override init() {
        super.init()
        hasUndoManager = false
    }

    override class var autosavesInPlace: Bool { false }
    override class func canConcurrentlyReadDocuments(ofType typeName: String) -> Bool { true }

    override func makeWindowControllers() {
        addWindowController(EditorWindowController(document: self))
        Self.openingLock.withLock { Self.opening[openingID] = nil }
    }

    deinit { Self.openingLock.withLock { Self.opening[openingID] = nil } }

    // MARK: Reading

    override func read(from url: URL, ofType typeName: String) throws {
        let opening = editorController == nil
        if opening { Self.openingLock.withLock { Self.opening[openingID] = url } }
        do { try load(url: url, encoding: nil) }
        catch {
            if opening { Self.openingLock.withLock { Self.opening[openingID] = nil } }
            throw error
        }
    }

    func load(url: URL, encoding forced: TextEncoding?) throws {
        let stamp = DiskStamp(url)
        let loaded = try TextLoader.load(url: url, encoding: forced)
        let firstLine = loaded.table.string(in: 0..<min(loaded.table.length, loaded.table.lineEnd(0), 256))
        let language = LanguageRegistry.detect(filename: url.lastPathComponent, firstLine: firstLine)?.name
        let apply = {
            self.languageName = language
            self.acceptDiskContents(loaded, stamp: stamp)
            self.editorController?.documentDidLoad()
        }
        if editorController == nil || Thread.isMainThread { apply() } else { DispatchQueue.main.sync(execute: apply) }
    }

    /// A clean reload (or an append in follow mode) is not an undoable user edit.
    func acceptDiskContents(_ loaded: LoadedText, stamp: DiskStamp?) {
        loading = true
        defer { loading = false }
        encoding = loaded.encoding
        hasBOM = loaded.hasBOM
        lineEnding = loaded.lineEnding
        mixedLineEndings = loaded.mixedLineEndings
        invalidSequences = loaded.invalidSequences
        fileSize = stamp?.size ?? loaded.table.length
        diskStamp = stamp
        model.reset(loaded.table)
        savedStateID = model.stateID
    }

    func reopen(with enc: TextEncoding) {
        guard let url = fileURL else { return }
        if isDocumentEdited {
            let alert = NSAlert()
            alert.messageText = "変更を破棄して \(enc.displayName) で開き直しますか？"
            alert.informativeText = "保存されていない変更は失われます。"
            alert.addButton(withTitle: "開き直す")
            alert.addButton(withTitle: "キャンセル")
            guard alert.runModal() == .alertFirstButtonReturn else { return }
        }
        do {
            try load(url: url, encoding: enc)
            updateChangeCount(.changeCleared)
        } catch {
            presentError(error)
        }
    }

    // MARK: Writing

    override func write(to url: URL, ofType typeName: String) throws {
        try TextWriter.write(model.table, to: url, encoding: encoding, bom: hasBOM && encoding.supportsBOM, lineEnding: lineEnding)
    }

    override func save(to url: URL, ofType typeName: String, for saveOperation: NSDocument.SaveOperationType,
                       completionHandler: @escaping (Error?) -> Void) {
        guard !model.isReadOnly || saveOperation == .saveToOperation else {
            editorController?.statusBar.flash("読み取り専用です")
            completionHandler(CocoaError(.userCancelled))
            return
        }
        if saveOperation == .saveOperation || saveOperation == .saveAsOperation { tidyForSave() }
        let state = model.stateID
        super.save(to: url, ofType: typeName, for: saveOperation) { error in
            if error == nil && saveOperation != .saveToOperation {
                self.savedStateID = state
                self.diskStamp = DiskStamp(url)
                if let owner = self.editorController { owner.diskWatch.start(owner) }
                self.mixedLineEndings = false
                self.updateDirtyState()
                if self.languageName == nil {
                    self.languageName = LanguageRegistry.detect(filename: url.lastPathComponent, firstLine: "")?.name
                    self.editorController?.languageDidChange()
                }
            }
            self.editorController?.updateStatus()
            completionHandler(error)
        }
    }

    /// Removes blanks at line ends and ends the text with a line break, as the settings ask.
    func tidyForSave() {
        let s = SettingsStore.shared.settings
        // Markdown keeps the blanks: two of them at the end of a line break it.
        let trim = s.trimOnSave && languageName != "Markdown"
        guard trim || s.finalNewlineOnSave else { return }
        editorController?.editor.unmarkText()
        model.breakUndoCoalescing()
        if model.tidy(trim: trim, finalNewline: s.finalNewlineOnSave) { editorController?.editor.rect = nil }
    }

    override func writableTypes(for saveOperation: NSDocument.SaveOperationType) -> [String] {
        var types = [UTType.plainText.identifier]
        if let t = fileType, !types.contains(t) { types.insert(t, at: 0) }
        return types
    }

    override func fileNameExtension(forType typeName: String, saveOperation: NSDocument.SaveOperationType) -> String? {
        fileURL == nil ? "txt" : nil
    }

    override func prepareSavePanel(_ savePanel: NSSavePanel) -> Bool {
        savePanel.allowsOtherFileTypes = true
        savePanel.isExtensionHidden = false
        savePanel.allowedContentTypes = []
        savePanel.accessoryView = SaveOptionsView(document: self)
        return true
    }

    @objc func showInFinder(_ sender: Any?) {
        guard let url = fileURL else { NSSound.beep(); return }
        NSWorkspace.shared.activateFileViewerSelecting([url])
    }

    override func validateUserInterfaceItem(_ item: NSValidatedUserInterfaceItem) -> Bool {
        if model.isReadOnly, item.action == #selector(save(_:)) || item.action == #selector(saveAs(_:)) { return false }
        return super.validateUserInterfaceItem(item)
    }

    func updateDirtyState() {
        guard !loading else { return }
        updateChangeCount(model.stateID == savedStateID ? .changeCleared : .changeDone)
    }

    /// Characters that cannot be saved in `enc` (0 if all fit).
    func unencodableCount(_ enc: TextEncoding) -> Int {
        TextWriter.unencodableCount(model.table, encoding: enc)
    }

    func setEncoding(_ enc: TextEncoding) {
        guard !model.isReadOnly, enc != encoding else { return }
        let bad = unencodableCount(enc)
        if bad > 0 {
            let alert = NSAlert()
            alert.messageText = "\(enc.displayName) で表せない文字が \(bad) 個あります。"
            alert.informativeText = "このまま保存すると失敗します。文字コードを変更しますか？"
            alert.addButton(withTitle: "変更する")
            alert.addButton(withTitle: "キャンセル")
            guard alert.runModal() == .alertFirstButtonReturn else { return }
        }
        encoding = enc
        if !enc.supportsBOM { hasBOM = false }
        updateChangeCount(.changeDone)
        editorController?.updateStatus()
    }

    func setLineEnding(_ le: LineEnding) {
        guard !model.isReadOnly, le != lineEnding || mixedLineEndings else { return }
        lineEnding = le
        mixedLineEndings = false
        updateChangeCount(.changeDone)
        editorController?.updateStatus()
    }

    func setBOM(_ on: Bool) {
        guard !model.isReadOnly, on != hasBOM, encoding.supportsBOM else { return }
        hasBOM = on
        updateChangeCount(.changeDone)
        editorController?.updateStatus()
    }
}

/// Encoding / line ending / BOM choices shown in the save panel.
final class SaveOptionsView: NSView {
    private weak var document: Document?
    private let encPopup = NSPopUpButton()
    private let eolPopup = NSPopUpButton()
    private let bomCheck = NSButton(checkboxWithTitle: "BOM を付ける", target: nil, action: nil)

    init(document: Document) {
        self.document = document
        super.init(frame: NSRect(x: 0, y: 0, width: 460, height: 44))
        for e in TextEncoding.allCases { encPopup.addItem(withTitle: e.displayName); encPopup.lastItem?.representedObject = e.rawValue }
        for l in LineEnding.allCases { eolPopup.addItem(withTitle: l.displayName); eolPopup.lastItem?.representedObject = l.rawValue }
        encPopup.selectItem(at: TextEncoding.allCases.firstIndex(of: document.encoding) ?? 0)
        eolPopup.selectItem(at: LineEnding.allCases.firstIndex(of: document.lineEnding) ?? 0)
        bomCheck.state = document.hasBOM ? .on : .off
        encPopup.target = self; encPopup.action = #selector(changed)
        eolPopup.target = self; eolPopup.action = #selector(changed)
        bomCheck.target = self; bomCheck.action = #selector(changed)
        // Two compact rows so the view fits even the narrow save sheet.
        let grid = NSGridView(views: [
            [NSTextField(labelWithString: "文字コード:"), encPopup],
            [NSTextField(labelWithString: "改行:"), NSStackView(views: [eolPopup, bomCheck])],
        ])
        grid.rowSpacing = 8
        grid.columnSpacing = 8
        grid.column(at: 0).xPlacement = .trailing
        grid.rowAlignment = .firstBaseline
        grid.translatesAutoresizingMaskIntoConstraints = false
        addSubview(grid)
        let pad: CGFloat = 12
        NSLayoutConstraint.activate([
            grid.topAnchor.constraint(equalTo: topAnchor, constant: pad),
            grid.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -pad),
            grid.centerXAnchor.constraint(equalTo: centerXAnchor),
            grid.leadingAnchor.constraint(greaterThanOrEqualTo: leadingAnchor, constant: pad),
        ])
        let size = grid.fittingSize
        setFrameSize(NSSize(width: size.width + pad * 2, height: size.height + pad * 2))
        updateBOM()
    }

    required init?(coder: NSCoder) { fatalError() }

    private func updateBOM() {
        let enc = TextEncoding.allCases[max(0, encPopup.indexOfSelectedItem)]
        bomCheck.isEnabled = enc.supportsBOM
        if !enc.supportsBOM { bomCheck.state = .off }
    }

    @objc private func changed() {
        updateBOM()
        guard let d = document else { return }
        d.encoding = TextEncoding.allCases[max(0, encPopup.indexOfSelectedItem)]
        d.lineEnding = LineEnding.allCases[max(0, eolPopup.indexOfSelectedItem)]
        d.hasBOM = bomCheck.state == .on
        d.editorController?.updateStatus()
    }
}
