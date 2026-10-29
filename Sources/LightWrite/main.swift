import AppKit

// Self tests must never touch the user's real settings.
if ProcessInfo.processInfo.environment["LIGHTWRITE_SELFTEST"] != nil,
   ProcessInfo.processInfo.environment["LIGHTWRITE_SUPPORT_DIR"] == nil {
    setenv("LIGHTWRITE_SUPPORT_DIR", NSTemporaryDirectory() + "lightwrite-selftest-\(getpid())", 1)
}

let app = NSApplication.shared
let delegate = AppDelegate()
app.delegate = delegate
app.setActivationPolicy(.regular)
app.run()
