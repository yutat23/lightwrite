# LightWrite

[ダウンロード](https://github.com/yutat23/lightwrite/releases/latest) · [English](README.en.md) · [変更履歴](CHANGELOG.md) · [セキュリティ報告](SECURITY.md)

<img src="docs/icon-preview.png" width="128" alt="LightWrite icon">

軽量・高速な macOS / Windows 用テキストエディタ。巨大ファイル（1GB 級）の編集、正規表現検索・置換、矩形選択、複数ファイルの Grep 置換、ログ追従に対応します。

[v0.3.1](https://github.com/yutat23/lightwrite/releases/tag/v0.3.1) から、[Markdown の分割表示とプレビュー](docs/MARKDOWN.md#画像)で画像を確認できます。[軽量性の検証結果](docs/MARKDOWN-IMAGES-PERFORMANCE.md)と[ロードマップ](docs/ROADMAP.md)も参照できます。

- Mac は Swift + AppKit、Windows は Rust + Win32 / Direct2D のネイティブアプリ（Electron / WebView なし）。テキストエンジンは両方で同じ Rust コア
- 独自テキストエンジン（Piece Table + mmap）と、セル格子に文字を並べる独自描画
- 正規表現は PCRE2（JIT）を静的に組み込み
- macOS 14 以降 / Apple Silicon、Windows 10 / 11（x64 / ARM64）

## 画面

### macOS

![Mac で Markdown の原文とプレビューを並べて編集](docs/screenshots/mac.png)

### Windows

![Windows のダークテーマで Markdown の表とタスクリストを確認](docs/screenshots/windows.png)

## 入手方法

お使いの環境に合う ZIP をダウンロードし、展開してからアプリを開いてください。[v0.3.1 のリリースノート](https://github.com/yutat23/lightwrite/releases/tag/v0.3.1)

| 環境 | ダウンロード（v0.3.1） | 起動するファイル |
|---|---|---|
| Mac（Apple Silicon） | [`macos-arm64.zip`](https://github.com/yutat23/lightwrite/releases/download/v0.3.1/LightWrite-0.3.1-macos-arm64.zip) | `LightWrite.app` |
| Windows（Intel・AMD） | [`windows-x64.zip`](https://github.com/yutat23/lightwrite/releases/download/v0.3.1/LightWrite-0.3.1-windows-x64.zip) | `lightwrite.exe` |
| Windows（Arm） | [`windows-arm64.zip`](https://github.com/yutat23/lightwrite/releases/download/v0.3.1/LightWrite-0.3.1-windows-arm64.zip) | `lightwrite.exe` |

Mac 版は ad-hoc 署名で、Apple の公証は受けていません。Windows 版も発行元のコード署名はありません。OS が初回起動を制限する場合があります。

## ビルド

Xcode は不要です（Command Line Tools と Rust（cargo）があれば可）。`bundle.sh` が先に Rust コアの静的ライブラリを作ります。
Rust コアの C API（`ffi/`）を変えるときは、ヘッダーを作り直すために cbindgen 0.29.4 も入れてください（`cargo install cbindgen --version 0.29.4 --locked`）。ない場合はリポジトリに入っているヘッダーをそのまま使います。

```sh
scripts/bundle.sh            # build/LightWrite.app を生成（release）
scripts/package-macos.sh     # build/LightWrite-0.3.1-macos-arm64.zip を生成
open build/LightWrite.app
```

### インストールと Finder の右クリックメニュー

```sh
scripts/install.sh           # /Applications にインストールし、Launch Services とサービスに登録
```

- **このアプリケーションで開く**: Finder やほかのファイラで右クリック →「このアプリケーションで開く」→ LightWrite。拡張子ごとに既定にしたい場合は、ファイルの「情報を見る」（⌘I）→「このアプリケーションで開く」で LightWrite を選び、「すべてを変更…」を押します。
- **サービス**: 右クリックメニューの下部（項目が多い場合は「サービス」の中）に「LightWriteで開く」（ファイル）と「LightWriteでGrep」（フォルダ）が出ます。表示されないときは「システム設定 → キーボード → キーボードショートカット → サービス → ファイルとフォルダ」でオンにします。ここでショートカットキーも割り当てられます。
- **Finder のツールバー**: ⌘ を押しながら LightWrite.app を Finder のツールバーへドラッグしておくと、ファイルをそのボタンにドロップして開けます。

### テスト

```sh
scripts/build-core.sh                                                        # Rust コアの静的ライブラリ（Swift のビルドの前に）
swift build --product LightWriteTests && .build/debug/LightWriteTests      # コア（バッファ・文字コード・検索・Grep など）
LIGHTWRITE_SELFTEST=1 build/LightWrite.app/Contents/MacOS/LightWrite        # アプリ内シナリオ（IME・矩形選択・置換・保存など）
LIGHTWRITE_SELFTEST=markdown build/LightWrite.app/Contents/MacOS/LightWrite # Markdown の操作、表示、再読み込み
cargo test --workspace --locked                                              # Rust の全テスト
python3 scripts/make-bench-files.py /tmp/lw 100mb longline                   # ベンチマーク用ファイル生成
LIGHTWRITE_SELFTEST=1 LIGHTWRITE_BENCH_FILE=/tmp/lw/bench-100mb.log build/LightWrite.app/Contents/MacOS/LightWrite
```

### Windows 版

Windows 上で Rust（MSVC ツールチェーン）と Visual Studio の C++ ビルドツールを用意して、次を実行します。

```powershell
cargo build --release -p lightwrite-win          # target\release\lightwrite.exe
scripts\package-windows.ps1                       # build\LightWrite-0.3.1-windows-{arm64,x64}.zip（ポータブル版）
```

zip は、Rust のターゲット（`aarch64-pc-windows-msvc` / `x86_64-pc-windows-msvc`）が入っているアーキテクチャの分だけ作られます（ないものは警告して飛ばします）。

- `lightwrite.exe --register` で、エクスプローラーの「プログラムから開く」と右クリックの「LightWriteで開く」「LightWriteでGrep」を登録します（HKCU のみ、管理者権限は不要）。`--unregister` で外します。
- アプリ内の自動テストは `LIGHTWRITE_SELFTEST=1` を付けて起動します。`isolated` を指定するとテスト用クリップボードで実行します。`markdown` で Markdown の操作を個別に確認できます。
- 設計と各段階の記録は [docs/WINDOWS-PORT.md](docs/WINDOWS-PORT.md) にあります。

## 性能（v0.3.0、Apple M4・実測）

macOS 27.2.1 上で各 5 回、ログを折り返しなしで開いたときの中央値です。

| 項目 | 100MB（115 万行） | 1GB（1170 万行） |
|---|---|---|
| 開いて表示するまで | 0.137 秒 | 0.903 秒 |
| 開いた直後のメモリ（phys_footprint） | 66.9 MiB | 87.5 MiB |
| スクロール 1 フレームの描画 | 1.61 ms | 1.63 ms |
| 1 文字入力 → 描画 | 2.37 ms | 2.34 ms |

起動直後（ウインドウなし）は 10.8 MiB でした。[v0.2.0 との比較と測定条件](docs/MARKDOWN-PERFORMANCE.md)に Windows の結果と Markdown プレビューの負荷も記載しています。

## 主な機能とショートカット

| 機能 | 操作 |
|---|---|
| 検索 / 置換バー | ⌘F / ⌥⌘F（Aa: 大文字小文字、W: 単語単位、.*: 正規表現、選択範囲内置換） |
| 次 / 前を検索 | ⌘G / ⇧⌘G、選択文字列を検索に使う ⌘E |
| 置換文字列 | `$1` `\1` `${name}` `$&`、`\n` `\t` |
| Grep（複数ファイル検索） | ⇧⌘F（フォルダ・ファイルパターン・除外・文字コード自動判別、ダブルクリックで該当行へ） |
| 指定行へ移動 | ⌘L（`行:桁` 形式も可） |
| 矩形選択 | ⌥ + ドラッグ、⌥⇧↑↓（拡張後は ⌥⇧←→ で幅を変更）。入力・削除・貼り付けは全行に適用 |
| マルチカーソル | ⌘ + クリック、⌘D（次の一致を選択に追加）、⌃⌘G（すべての一致を選択）、Esc で解除 |
| 括弧 | 対応する括弧へ移動 ⌃⌘B、括弧の中を選択 ⇧⌘M（繰り返すと外側へ） |
| 行操作 | 複製 ⇧⌘D、削除 ⇧⌘K、移動 ⌥↑ / ⌥↓、結合 ⇧⌘J、インデント ⌘] / ⌘[、コメント切替 ⌘/ |
| 変換 | 大文字 ⇧⌘U、小文字 ⌥⇧⌘U、全角 ↔ 半角、行ソート（昇順・降順）、順序の反転、重複行削除、行末空白削除、インデントのタブ ↔ 空白 |
| 表示 | 折り返し ⌥⌘W、不可視文字 ⌥⌘I、ルーラ ⌃⌘R、ミニマップ ⌃⌘M、文字サイズ ⌘+ / ⌘- / ⌘0 |
| 文字コード / 改行 | ステータスバーで変更、「ファイル → 文字コードを指定して開き直す」 |
| 印刷 | ⌘P（Mac のみ） |

Windows では、すべての一致を選択が Ctrl+Shift+L、対応する括弧へ移動が Ctrl+M、括弧の中を選択が Ctrl+Shift+M、行の結合が Ctrl+Shift+J です。

選択なしで ⌘C / ⌘X すると行全体が対象になり、貼り付けはカーソル行の上に挿入されます。

### Markdown

`.md` ファイルを開くか、新規書類の言語を Markdown に設定すると、上部に「編集」「分割」「プレビュー」が表示されます。Mac では ⌥⌘1 / 2 / 3、Windows では Ctrl+Alt+1 / 2 / 3 で切り替えられます。

- **編集**では「書式」から見出し、太字、リンク、表などを入力できます。Enter でリストを続け、空の項目で Enter を押すと抜けます。
- **分割**では未保存の変更を隣に表示します。狭いウィンドウでは上下に並びます。別の段落を読みながら書くときは「追従」をオフにします。
- **プレビュー**には目次、検索、表示倍率、選択コピーがあります。直したい段落を選んで「原文へ」を押すと、分割表示でその箇所を編集できます。

初期表示は編集です。プレビューを開くまで Markdown の表示用解析や組版は始まりません。1 MiB を超える文書は手動更新、8 MiB を超える文書は原文表示です。保存済みの Markdown ファイルと同じフォルダとその配下の画像を表示します。外部画像は「画像を読み込む」をクリックしたときだけ取得します。[使い方と制限](docs/MARKDOWN.md)・[画像表示の負荷と通常編集への影響](docs/MARKDOWN-IMAGES-PERFORMANCE.md)

### ログの調査とデータ加工

- 「表示 → ログの末尾に追従」で保存済みのファイルを読み取り専用で監視します。上にスクロールすると末尾への移動を一時停止し、追記された行数を表示します。「表示」から追従を再開できます。通常の編集時は外部変更を通知し、⌘R / Ctrl+R で再読み込みできます。
- 「検索」から一致行、元の行番号を付けた一致行、不一致行を新規書類に出力できます。出力した書類でも検索や絞り込みができます。検索・置換履歴は起動中の直近20件です。
- 「検索 → 一致文字列を抽出／集計」では置換欄に抽出したい文字列の書式を指定します。たとえば正規表現 `camera=(\w+)` と置換欄 `$1` でカメラ名を取り出せます。空欄なら一致全体が対象です。集計結果は件数の多い順にタブ区切りで出力します。
- 「検索」から選択文字列に5色のマーカーを設定できます。同じ色を再度選ぶと解除します。ブックマークを切り替えるには ⌘F2 / Ctrl+F2、次へ移動するには F2、前へは ⇧F2 を使います。
- 「編集」から CSV と TSV の相互変換、CSV の列抽出（先頭は1列目）、JSON の整形と圧縮を実行できます。選択中は選択範囲、それ以外は全文が対象です。結果は新規書類で開きます。ステータスバーの選択バイト数は内部表現（UTF-8、改行 LF）での値です。
- 保存済みの内容や別ファイルとの比較は Mac では「表示」、Windows では「ファイル」から選びます。差分は新規書類で開き、比較元を `-`、現在の文書を `+` で表示します。画面分割は「表示」から、Mac は上下の両方で編集でき、Windows は左が編集用、右が参照用です。

### Grep 置換

1. Grep で検索語、対象フォルダ、ファイル名のパターン、必要なら除外条件と文字コードを指定します。
2. 置換欄に入力して「置換プレビュー」を押します。空の置換欄は一致部分の削除です。正規表現では通常の置換と同じ後方参照を使えます。
3. 変更前後と件数を確認し、変更しないファイルのチェックを外します。実行ボタンを押し、確認画面で承認します。

各ファイルの更新前に、同じフォルダへ `元の名前.lightwrite.bak` を作成します。同名のバックアップがあれば連番を付けます。アプリで開いているファイル、プレビュー後に内容が変わったファイル、混在改行や変換不能文字があるファイルなどはスキップします。プレビューが上限を超えた場合は条件を絞ってください。**中止しても更新済みファイルは元に戻りません。** 必要に応じてバックアップから復元してください。

### 作業の再開

「ファイル」からパスのコピー、閉じたファイルを開き直す操作（⇧⌘T / Ctrl+Shift+T）、セッションの保存・復元ができます。セッションは明示的に保存した時点のスナップショットです。保存済みのファイルはディスクから開き、未保存の編集は新規書類として復元します。未保存の本文もローカルに平文で残ります。保存場所は Mac では `~/Library/Application Support/LightWrite/Session/`、Windows では `%APPDATA%\LightWrite\session.json` です。

### アップデート

Mac は「LightWrite」、Windows は「ヘルプ」に「アップデートを確認…」と「起動時にアップデートを自動確認」があります。自動確認は初期状態ではオフです。[GitHub Releases](https://github.com/yutat23/lightwrite/releases/latest) の最新の正式版を確認し、利用者が承認すると該当する OS・CPU の ZIP を取得します。GitHub が返したサイズと SHA-256、アプリの版数などを照合し、通常終了時に入れ替えます。反映は次回起動時です。

更新にはシステムの curl と、アプリを置いたフォルダへの書き込み権限が必要です。非公開リポジトリや公開リリースのない状態では取得できません。配布元の信頼は GitHub とリポジトリの公開権限に依存します。Mac の ad-hoc 署名は配布者の身元を証明しません。

## 対応文字コード

UTF-8（BOM 有無）、UTF-16 LE/BE、Shift_JIS（CP932）、EUC-JP（eucJP-ms）、ISO-2022-JP、Windows-1252。読み込み時に自動判別し、保存時は元の文字コード・BOM・改行コード（LF / CRLF / CR）で書き戻します。変換できない文字やバイトがある場合は警告します。

## カスタマイズ

- **設定画面**（⌘,）: 外観モード、テーマ、フォント、サイズ、行間、タブ幅、ソフトタブ、折り返し、行番号、カーソル行強調、括弧と同じ語の強調、括弧と引用符の自動入力、ページガイド、不可視文字、保存時の整形（行末の空白、最終行の改行）、新規書類の文字コードなど
- **フォント一覧**は「設定 → 外観 → 等幅フォントのみ表示」をオフにすると、Niji Type など OS が認識するすべてのフォントファミリーから選べます。Windows では日本語フォントの一覧も切り替わります。初期状態はオンです。再びオンにしても選択中のフォントは「使用中」として残り、チェック状態と選択は次回起動時にも引き継がれます。
- **文字幅**は選んだフォントに合わせて自動で切り替わります。等幅フォントでは英数字の桁がそろい、プロポーショナルフォントでは `i` は狭く `W` は広く表示されます。タブ位置はスペースの幅が基準です。「全角文字を半角2文字分の幅にそろえる」をオンにしても英数字の幅は変わりません。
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

## ライセンスと報告窓口

LightWrite の独自コードは [MIT License](LICENSE) で提供します。PCRE2、SLJIT、Rust の依存ライブラリなどには、それぞれの[ライセンスと著作権表示](THIRD-PARTY-NOTICES.txt)が適用されます。

通常の不具合や改善提案は [Issues](https://github.com/yutat23/lightwrite/issues) へお願いします。脆弱性については [セキュリティ報告手順](SECURITY.md)をご覧ください。
