# LightWrite

[Download](https://github.com/yutat23/lightwrite/releases/latest) · [日本語](README.md) · [Changelog](CHANGELOG.md) · [Security policy](SECURITY.md)

<img src="docs/icon-preview.png" width="128" alt="LightWrite icon">

LightWrite is a native text editor for macOS and Windows. Open large logs, edit Japanese text without losing its encoding, review replacements across files, and preview Markdown as you type. The user interface is in Japanese.

A shared Rust core handles text, encodings, search and Markdown parsing. The Mac app uses Swift and AppKit. The Windows app uses Win32, Direct2D and DirectWrite. Both display Markdown using native controls, with no embedded browser.

## Screenshots

### macOS

![Editing Japanese Markdown with the live preview on the right](docs/screenshots/mac.png)

### Windows

![A Markdown table and task list in the Windows dark theme](docs/screenshots/windows.png)

## Getting started

Download the ZIP for your system, extract it and open the application. [Read the v0.3.1 release notes](https://github.com/yutat23/lightwrite/releases/tag/v0.3.1).

| Platform | Download (v0.3.1) | Application |
|---|---|---|
| macOS 14 or newer, Apple Silicon | [`macos-arm64.zip`](https://github.com/yutat23/lightwrite/releases/download/v0.3.1/LightWrite-0.3.1-macos-arm64.zip) | `LightWrite.app` |
| Windows 10 or 11, Intel or AMD | [`windows-x64.zip`](https://github.com/yutat23/lightwrite/releases/download/v0.3.1/LightWrite-0.3.1-windows-x64.zip) | `lightwrite.exe` |
| Windows 10 or 11, Arm | [`windows-arm64.zip`](https://github.com/yutat23/lightwrite/releases/download/v0.3.1/LightWrite-0.3.1-windows-arm64.zip) | `lightwrite.exe` |

Mac builds use an ad hoc signature and are not notarized. Windows builds do not carry a publisher signature. Your operating system may restrict the first launch.

On Windows, `lightwrite.exe --register` adds Explorer integration for the current user. Use `--unregister` to remove it. Registration is optional.

## Editing

| Action | Mac | Windows |
|---|---|---|
| Find | ⌘F | Ctrl+F |
| Replace | ⌥⌘F | Ctrl+H |
| Search across files (Grep) | ⇧⌘F | Ctrl+Shift+F |
| Reload | ⌘R | Ctrl+R |
| Select all occurrences | ⌃⌘G | Ctrl+Shift+L |
| Go to matching bracket | ⌃⌘B | Ctrl+M |
| Select inside brackets | ⇧⌘M | Ctrl+Shift+M |
| Join lines | ⇧⌘J | Ctrl+Shift+J |
| Print | ⌘P | — |
| Toggle bookmark | ⌘F2 | Ctrl+F2 |
| Next / previous bookmark | F2 / ⇧F2 | F2 / Shift+F2 |
| Reopen a closed file | ⇧⌘T | Ctrl+Shift+T |

- **Large files and logs.** Follow appended lines, pause to inspect older entries, and filter lines with optional source line numbers. See the [measurements](docs/MARKDOWN-PERFORMANCE.md) for the test conditions and results.
- **Search and replace.** Use PCRE2 regular expressions. Preview cross-file replacements, choose the files to change and keep backups. A partially completed operation may have already modified some files.
- **Text and data.** Use multiple cursors and rectangular selections, compare changes, format or minify JSON, and convert between CSV and TSV.
- **Fonts.** Clear `等幅フォントのみ表示` in the appearance settings to select a proportional font. The editor uses each glyph's natural advance.
- **Encodings.** UTF-8 with or without a BOM, UTF-16 LE/BE, Shift_JIS (CP932), EUC-JP (eucJP-ms), ISO-2022-JP and Windows-1252. LightWrite preserves the original encoding, BOM and line endings when saving.

### Markdown

Open a `.md`, `.markdown`, `.mdown` or `.mkd` file. For a new document, select `表示 → シンタックス → Markdown`.

| View | Mac | Windows |
|---|---|---|
| Source (`編集`) | ⌥⌘1 | Ctrl+Alt+1 |
| Split (`分割`) | ⌥⌘2 | Ctrl+Alt+2 |
| Preview (`プレビュー`) | ⌥⌘3 | Ctrl+Alt+3 |
| Move focus between panes | ⌥⌘4 | F6 |

Source is the default. In split view, unsaved edits appear after a short pause. Use `目次` to navigate headings or `原文へ` to jump back to the source. The preview is read-only. The preview displays images referenced by relative paths within the saved document’s folder and its subfolders. Click `画像を読み込む` to fetch an individual external image. The preview does not execute HTML. See [image preview benchmarks](docs/MARKDOWN-IMAGES-PERFORMANCE.md) (Japanese).

Documents over 1 MiB use manual refresh. Documents over 8 MiB remain in source view. Slow conversions can also trigger manual refresh. See the [Markdown guide in Japanese](docs/MARKDOWN.md).

## Local data and updates

Saving a session stores unsaved text in plain text in `~/Library/Application Support/LightWrite/Session/` on Mac or `%APPDATA%\LightWrite\session.json` on Windows.

Automatic update checks are off by default. LightWrite can check GitHub Releases for newer stable versions. It asks for confirmation before downloading, verifies the size and SHA-256 reported by GitHub, then stages the update for normal application exit. The update needs system curl and write access to the application directory.

## Build and test

Install Rust with Cargo. For changes to the C API, use `cbindgen 0.29.4` to regenerate the checked-in header.

### macOS

Install Apple's Command Line Tools and run these commands from the repository root.

```sh
scripts/package-macos.sh
open build/LightWrite.app
cargo test --workspace --locked
swift build --product LightWriteTests
.build/debug/LightWriteTests
LIGHTWRITE_SELFTEST=markdown build/LightWrite.app/Contents/MacOS/LightWrite
```

### Windows

Install the Rust MSVC toolchain and Visual Studio C++ Build Tools. The packaging script builds a portable ZIP for each installed, supported target.

```powershell
cargo test --workspace --locked
.\scripts\package-windows.ps1
```

## License and support

LightWrite's original code is available under the [MIT License](LICENSE). See [third-party notices](THIRD-PARTY-NOTICES.txt) for PCRE2, SLJIT and Rust dependencies.

Use [Issues](https://github.com/yutat23/lightwrite/issues) for bugs and feature requests. Follow the [security policy](SECURITY.md) for vulnerability reports.
