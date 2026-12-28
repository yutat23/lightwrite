import AppKit
import LightWriteCore

enum LightWriteUpdate {
    private static let key = "checkForUpdatesOnLaunch"
    private static var busy = false
    private static var pending: PreparedUpdate?

    static var automatic: Bool {
        get { UserDefaults.standard.bool(forKey: key) }
        set { UserDefaults.standard.set(newValue, forKey: key) }
    }

    static func start() {
        guard ProcessInfo.processInfo.environment["LIGHTWRITE_SELFTEST"] == nil else { return }
        NotificationCenter.default.addObserver(forName: NSApplication.willTerminateNotification, object: nil, queue: .main) { _ in
            do { try pending?.install() } catch { NSAlert(error: error).runModal() }
        }
        if automatic { check(manual: false) }
    }

    private static func message(_ title: String) {
        let alert = NSAlert()
        alert.messageText = title
        alert.runModal()
    }

    static func check(manual: Bool) {
        guard pending == nil else { message("更新を準備しました。終了時に反映します。"); return }
        guard !busy else { if manual { message("更新の確認またはダウンロード中です。") }; return }
        busy = true
        DispatchQueue.global(qos: .utility).async {
            let result = Result { try ReleaseUpdate() }
            DispatchQueue.main.async {
                busy = false
                switch result {
                case .failure(let error):
                    if manual { NSAlert(error: error).runModal() }
                case .success(nil):
                    if manual { message("LightWrite は最新です。") }
                case .success(let update?):
                    let alert = NSAlert()
                    alert.messageText = "LightWrite \(update.version) に更新しますか？"
                    alert.informativeText = "GitHub Releases からダウンロードし、通常終了時に入れ替えます。"
                    alert.addButton(withTitle: "ダウンロードして更新")
                    alert.addButton(withTitle: "後で")
                    if alert.runModal() == .alertFirstButtonReturn { prepare(update) }
                }
            }
        }
    }

    private static func prepare(_ update: ReleaseUpdate) {
        busy = true
        DispatchQueue.global(qos: .utility).async {
            let result = Result { try update.prepare() }
            DispatchQueue.main.async {
                busy = false
                do {
                    pending = try result.get()
                    message("更新を準備しました。次の起動から新しいバージョンになります。")
                } catch { NSAlert(error: error).runModal() }
            }
        }
    }
}
