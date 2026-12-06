# LightWrite

<img src="docs/icon-preview.png" width="128" alt="LightWrite icon">

軽量・高速な macOS / Windows 用テキストエディタ。巨大ファイル（1GB 級）でも軽快に動き、サクラエディタ相当の正規表現検索・置換、矩形選択、複数ファイル Grep を備えます。

- Mac は Swift + AppKit、Windows は Rust + Win32 / Direct2D のネイティブアプリ（Electron / WebView なし）。テキストエンジンは両方で同じ Rust コア
- 独自テキストエンジン（Piece Table + mmap）と、セル格子に文字を並べる独自描画
- 正規表現は PCRE2（JIT）を静的に組み込み
- macOS 14 以降 / Apple Silicon、Windows 10 / 11（x64 / ARM64）

## ビルド

Xcode は不要です（Command Line Tools と Rust（cargo）があれば可）。`bundle.sh` が先に Rust コアの静的ライブラリを作ります。
Rust コアの C API（`ffi/`）を変えるときは、ヘッダーを作り直すために cbindgen 0.29.4 も入れてください（`cargo install cbindgen --version 0.29.4 --locked`）。ない場合はリポジトリに入っているヘッダーをそのまま使います。

```sh
scripts/bundle.sh            # build/LightWrite.app を生成（release）
open build/LightWrite.app
```

### インストールと Finder の右クリックメニュー

```sh
scripts/install.sh           # /Applications にインストールし、Launch Services とサービスに登録
```

- **このアプリケーションで開く**: Finder やほかのファイラで右クリック →「このアプリケーションで開く」→ LightWrite。拡張子ごとに既定にしたい場合は、ファイルの「情報を見る」（⌘I）→「このアプリケーションで開く」で LightWrite を選び、「すべてを変更…」を押します。
- **サービス**: 右クリックメニューの下部（項目が多い場合は「サービス」の中）に「LightWriteで開く」（ファイル）と「LightWriteでGrep」（フォルダ）が出ます。表示されないときは「システム設定 → キーボード → キーボードショートカット → サービス → ファイルとフォルダ」でオンにします。ここでショートカットキーも割り当てられます。
- **Finder のツールバー**: ⌘ を押しながら LightWrite.app を Finder のツールバーへドラッグしておくと、ファイルをそのボタンにドロップして開けます。

ad-hoc 署名のため、初回起動時に確認が出た場合は右クリック →「開く」を選んでください。

### テスト

```sh
scripts/build-core.sh                                                        # Rust コアの静的ライブラリ（Swift のビルドの前に）
swift build --product LightWriteTests && .build/debug/LightWriteTests      # コア（バッファ・文字コード・検索・Grep など）
LIGHTWRITE_SELFTEST=1 build/LightWrite.app/Contents/MacOS/LightWrite        # アプリ内シナリオ（IME・矩形選択・置換・保存など）
cargo test                                                                   # Rust コア(core/, ffi/)
python3 scripts/make-bench-files.py /tmp/lw 100mb longline                   # ベンチマーク用ファイル生成
LIGHTWRITE_SELFTEST=1 LIGHTWRITE_BENCH_FILE=/tmp/lw/bench-100mb.log build/LightWrite.app/Contents/MacOS/LightWrite
```

### Windows 版

Windows 上で Rust（MSVC ツールチェーン）と Visual Studio の C++ ビルドツールを用意して、次を実行します。

```powershell
cargo build --release -p lightwrite-win          # target\release\lightwrite.exe
scripts\package-windows.ps1                       # build\LightWrite-1.0-windows-{arm64,x64}.zip（ポータブル版）
```

zip は、Rust のターゲット（`aarch64-pc-windows-msvc` / `x86_64-pc-windows-msvc`）が入っているアーキテクチャの分だけ作られます（ないものは警告して飛ばします）。

- `lightwrite.exe --register` で、エクスプローラーの「プログラムから開く」と右クリックの「LightWriteで開く」「LightWriteでGrep」を登録します（HKCU のみ、管理者権限は不要）。`--unregister` で外します。
- アプリ内の自動テストは `LIGHTWRITE_SELFTEST=1` を付けて起動します。
- 設計と各段階の記録は [docs/WINDOWS-PORT.md](docs/WINDOWS-PORT.md) にあります。

## 性能（Apple Silicon・実測）

| 項目 | 100MB（115 万行） | 1GB（1170 万行） |
|---|---|---|
| 開いて表示するまで | 0.23 秒 | 1.1 秒 |
| 開いた直後のメモリ（phys_footprint） | 26 MB | 27 MB |
| スクロール 1 フレームの描画 | 1.7 ms | 1.7 ms |
| 1 文字入力 → 描画 | 2.6 ms | 2.6 ms |

10MB の 1 行 JSON でも入力 → 描画は約 11 ms です。起動直後（ウインドウなし）のメモリは約 12 MB です。

## 主な機能とショートカット

| 機能 | 操作 |
|---|---|
| 検索 / 置換バー | ⌘F / ⌥⌘F（Aa: 大文字小文字、W: 単語単位、.*: 正規表現、選択範囲内置換） |
| 次 / 前を検索 | ⌘G / ⇧⌘G、選択文字列を検索に使う ⌘E |
| 置換文字列 | `$1` `\1` `${name}` `$&`、`\n` `\t` |
| Grep（複数ファイル検索） | ⇧⌘F（フォルダ・ファイルパターン・除外・文字コード自動判別、ダブルクリックで該当行へ） |
| 指定行へ移動 | ⌘L（`行:桁` 形式も可） |
| 矩形選択 | ⌥ + ドラッグ、⌥⇧↑↓（拡張後は ⌥⇧←→ で幅を変更）。入力・削除・貼り付けは全行に適用 |
| マルチカーソル | ⌘ + クリック、⌘D（次の一致を選択に追加）、Esc で解除 |
| 行操作 | 複製 ⇧⌘D、削除 ⇧⌘K、移動 ⌥↑ / ⌥↓、インデント ⌘] / ⌘[、コメント切替 ⌘/ |
| 変換 | 大文字 ⇧⌘U、小文字 ⌥⇧⌘U、全角 ↔ 半角、行ソート、重複行削除、行末空白削除 |
| 表示 | 折り返し ⌥⌘W、不可視文字 ⌥⌘I、ルーラ ⌃⌘R、ミニマップ ⌃⌘M、文字サイズ ⌘+ / ⌘- / ⌘0 |
| 文字コード / 改行 | ステータスバーで変更、「ファイル → 文字コードを指定して開き直す」 |

選択なしで ⌘C / ⌘X すると行全体が対象になり、貼り付けはカーソル行の上に挿入されます。

## 対応文字コード

UTF-8（BOM 有無）、UTF-16 LE/BE、Shift_JIS（CP932）、EUC-JP（eucJP-ms）、ISO-2022-JP、Windows-1252。読み込み時に自動判別し、保存時は元の文字コード・BOM・改行コード（LF / CRLF / CR）で書き戻します。変換できない文字やバイトがある場合は警告します。

## カスタマイズ

- **設定画面**（⌘,）: 外観モード、テーマ、フォント、サイズ、行間、タブ幅、ソフトタブ、折り返し、行番号、カーソル行強調、ページガイド、不可視文字、新規書類の文字コードなど
- **settings.json**（`~/Library/Application Support/LightWrite/settings.json`）: すべての設定を JSON で編集でき、保存すると即座に反映されます。`languageOverrides` で言語ごとのタブ幅・ソフトタブ・折り返しを指定できます
- **テーマ**: `Themes/*.json` に追加（設定 → 詳細 →「サンプルテーマを作成」で雛形を作れます）。組み込み: ライト = Paper, Sepia, Solarized Light, One Light, Gruvbox Light, GitHub Light, Catppuccin Latte ／ ダーク = Midnight, Ocean, Contrast, Solarized Dark, Monokai, Dracula, Nord, One Dark, Gruvbox Dark, Tokyo Night, GitHub Dark, Catppuccin Mocha。「表示 → テーマ」メニューか設定画面で切り替えます
- **シンタックス定義**: `Syntaxes/*.json` に `LanguageDefinition` 形式で追加（同名の定義は組み込みを上書き）。組み込みは Swift, C, C++/Obj-C, C#, Java, Kotlin, Go, Rust, JavaScript, TypeScript, Python, Ruby, PHP, Shell, Batch, PowerShell, SQL, HTML, XML, CSS, JSON, YAML, TOML, INI, Markdown, Makefile, Dockerfile, Lua, Perl, Diff, Log

## 構成

```
core/                   Rust コア（バッファ、文字コード、レイアウト、検索、シンタックス、Grep）
core/pcre2/             PCRE2 10.49（同梱・Rust コアに静的ビルド）
ffi/                    Rust コアの C ABI（Mac アプリが静的ライブラリとしてリンク）
Sources/LightWriteCore/ Rust コアの Swift ラッパー
Sources/LightWrite/     AppKit アプリ（エディタビュー、ウインドウ、検索バー、Grep、設定）
editor/                 Windows 版のエディタ共通ロジック（編集コマンド、設定 JSON、テーマ、検索、Grep の整形）
win/                    Windows 版（Rust + Win32 / Direct2D / DirectWrite）
Tests/                  自前のテストランナーとベンチマーク
docs/DESIGN.md          設計方針
docs/WINDOWS-PORT.md    Windows 版の計画と記録
```
