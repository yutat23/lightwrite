# Windows 対応とコアの Rust 化 — 実装方針

状態: 確定(2026-12-03)。Gemini 4 Neon と GPT-6.2-Sol のレビューを反映済み。以後の変更はこの文書を更新して記録する。

## 目的と前提

- LightWrite を Windows でも使えるようにする。Mac 版の性能(1GB を 1.1 秒で開く、入力→描画 2.6 ms、メモリ 27 MB)と機能は落とさない。
- **UI 非依存のコア(現 `LightWriteCore`、Swift 約 3,000 行)を Rust に書き換え**、Mac / Windows の両方がそれを使う。
  UI は OS ごとにネイティブ(Mac = Swift + AppKit のまま、Windows = Rust + Win32 / DirectWrite)。
- Electron / WebView / クロスプラットフォーム GUI ツールキット(egui, iced 等)は使わない(IME 品質・軽さの要件)。
- 対象: Windows 10/11(x64 と ARM64)。開発確認は Parallels 上の Windows 11 ARM64。描画品質(ClearType・高リフレッシュレート)は最終的に x64 実機の GPU でも確認する。

## v0.3.0 の Markdown

原文には既存の Win32 ビューを使い、Markdown を選んだフレームだけに切り替えボタンを追加した。プレビューを開くときにシステムの Rich Edit を読み込む。Rust コアの表示用データから、プレーンテキスト部分をエスケープした RTF を 1 ページずつ生成する。リンク先を RTF に埋め込まず、明示的な操作時に読み手の位置と照合する。

通常の参照ペインは Markdown の分割中に隠し、原文編集に戻ったときに復帰させる。[使い方](MARKDOWN.md)と[版間の比較](MARKDOWN-PERFORMANCE.md)を参照。

## 段階

| 段階 | 内容 | 完了条件 |
|---|---|---|
| 1a. 描画・IME 試作(捨てる前提) | Rust + Win32 の最小エディタ。格子揃えの文字描画と IMM32 のインライン変換 | 下記「1a の確認項目」をすべて Windows で確認 |
| 1b. コアの縦切り | Rust で 読み込み(私有コピー + 改行正規化)→ 並列索引 → 行取得 まで。ベンチ付き | 1GB(LF / CRLF)の読み込み時間・メモリを Mac と Windows で計測し、Swift 版と比較(CP932 は段階 2) |
| 2. Rust コア | 残りのコアを移植。既存テストとベンチも移植。早い段階で最小の FFI 結合を Mac で通す | Rust 側テスト全通過、ベンチが Swift 版と同等以上 |
| 3. Mac を Rust コアへ | Swift から C ABI 経由で Rust コアを使う。差分テストが通るまで Swift 版は残す | 既存 SelfTest 全通過、性能同等、その後 Swift コアを削除 |
| 4. Windows 本体 | 1a の知見で Windows UI を作る | 段階的に機能を揃える |

1a と 1b は並行して進める(1a: Claude、1b: Neon に分担。レビューは GPT-6.2-Sol)。
1a で IME または描画に解決困難な問題が出た場合は、段階 2 以降を見直す。

## 段階 1a: 描画・IME 試作

場所: `proto/windows/`(単独の Cargo プロジェクト。workspace には入れない)。

### 描画

- Direct2D `ID2D1HwndRenderTarget` + DirectWrite(試作はこれで十分。本番の D3D11 + DXGI フリップモデル +
  `ID2D1DeviceContext` への移行は段階 4 で描画計測を見て決める)。
- **自前の `IDWriteTextRenderer` を `IDWriteTextLayout::Draw` に渡す方式**(レビューで `SetCharacterSpacing` 方式は不採用):
  - 整形とフォントフォールバックは DirectWrite に任せ、`DrawGlyphRun` で受け取ったグリフの位置を、
    `clusterMap` を使ってクラスタ単位でセル位置へ置き直し、`ID2D1RenderTarget::DrawGlyphRun` で描く。
    Mac 版(CTLine で整形 → グリフ位置をセル位置へ置き直す)と対称。
  - セルは Mac 版と同じ「半角の 1/6」単位。各文字のセル数はフォント実測の送り幅から決める
    (Mac の `CellWidthTable` と同じ規則。設定「全角を半角 2 文字分にそろえる」相当の切り替えも試す)。
  - 自然幅がセル幅を超えるグリフ(絵文字・記号)はセル内に中央寄せし、重なりの有無を確認する。
  - カラー絵文字は `IDWriteFactory2::TranslateColorGlyphRun` でレイヤーに分けて描く。
  - タブは描画用文字列では空白に置き換え、原文 UTF-16 位置との対応表を保持する。
  - 行の高さは固定(フォールバックフォントによる行高のばらつきを防ぐ)。
  - キャレット位置・ヒットテストは自前のセル累積値から計算する。
- `D2DERR_RECREATE_TARGET` 後に描画資源を作り直す。DPI 変更(`WM_DPICHANGED`)に追従する。

### IME(IMM32 で開始)

- `WM_IME_SETCONTEXT` で `ISC_SHOWUICOMPOSITIONWINDOW` を外し、既定の変換窓を出さない。
- `WM_IME_COMPOSITION`: **`GCS_RESULTSTR` を先に処理**してから `GCS_COMPSTR` を処理する(同じ通知に両方来る)。
  `GCS_COMPSTR` / `GCS_RESULTSTR` は取得長がバイト単位、`GCS_CURSORPOS` は UTF-16 単位、`GCS_COMPATTR` は UTF-16 単位ごとに 1 バイト。
  どの GCS フラグも無い通知(取り消し)では未確定文字列を消す。`DefWindowProc` へ渡さない(`WM_IME_CHAR` の二重入力防止)。
- 未確定文字列は文書に入れず、行内に重ねて描く(注目文節は太下線)。
- 候補窓の位置: `ImmSetCompositionWindow(CFS_POINT)` と `ImmSetCandidateWindow(CFS_EXCLUDE)` はクライアント座標(物理ピクセル)、
  `WM_IME_REQUEST / IMR_QUERYCHARPOSITION` はスクリーン座標(物理ピクセル、文字の左上 + 行高 + 文書矩形)で返す。
  スクロール後・DPI 変更後も追従させる。
- クリック・フォーカス喪失時は `ImmNotifyIME(NI_COMPOSITIONSTR, CPS_COMPLETE)` で確定する。これは同期的に
  `WM_IME_COMPOSITION` を送るため、状態の借用中には呼ばない。
- **再入対策**: アプリ状態は `thread_local` の `RefCell` に置き、Imm API / `SetWindowPos` など同期的にメッセージを送る API は
  借用を解放してから呼ぶ。`try_borrow_mut` が失敗したら `DefWindowProc` に任せる。
- IMM32 で不合格の項目(選択範囲の置換、部分確定、フォーカス喪失、二重入力など)が出たら、TSF(`ITextStoreACP`)を試作する。
  再変換は TSF で対応する前提で、試作の対象外。

### 1a の確認項目

- 日本語変換(文節移動・注目文節の表示・確定・取り消し)、候補窓の位置(スクロール後・DPI 変更後を含む)。
- 半角・全角・半角カナ・タブ・全角空白・結合文字・サロゲートペア(𠮷)・カラー絵文字・双方向文字の描画と桁揃え。
- 描画時間(行のキャッシュを捨てながら全行スクロール)。
- 自動確認: 環境変数で (a) 起動時に IME をオン(ひらがな)、(b) IME イベントと確定文字列をログ出力、(c) 描画ベンチ。
  キー入力は Win32 `SendInput`(仮想キーコード)で送る(.NET の `SendKeys` は IME のローマ字変換を通らないことがある)。
  画面は `prlctl capture` で確認。最終的には人の手での変換操作も確認する。

### 1a の結果(2026-12-03、Parallels 上の Windows 11 ARM64、MS-IME)

結論: **IMM32 + 自前 `IDWriteTextRenderer` の方式で進めてよい**。TSF は現時点で不要。

| 項目 | 結果 |
|---|---|
| 日本語変換(ローマ字入力・変換・候補選択・確定) | OK。ホストから `prlctl send-key-event` で実キー入力して確認 |
| 複数文節(文節属性・注目文節の移動) | OK。`GCS_COMPATTR` で注目文節を太下線 + 背景で表示 |
| 取り消し(Esc) | OK。GCS フラグ無しの `WM_IME_COMPOSITION` で未確定文字列を消去 |
| 候補窓・予測候補窓の位置 | OK。注目文節の直下に出る。スクロール後・文節移動後も追従(`IMR_QUERYCHARPOSITION` に応答) |
| 桁揃え(半角・全角・タブ・全角空白・半角カナ) | OK。「全角を半角 2 文字分」モードでも格子に一致 |
| サロゲートペア・結合文字(é, ä)・カラー絵文字 | OK(`TranslateColorGlyphRun`)。国旗は Windows のフォントに無く「JP」表示(OS の仕様) |
| 描画時間(10MB・11.7 万行、15px、1 画面 28 行) | 新ページを毎フレーム: 平均 2.74 ms(行レイアウト 1.81 ms)/ 1 行スクロール: 平均 1.02 ms |

分かったこと(本番で対応する):
- **日本語のフォールバック先**: Consolas などの欧文フォントに対する Windows 標準のフォールバックはプロポーショナルな
  Yu Gothic UI になり、全角幅が半角の約 1.36 倍になってタブ位置も崩れる。`IDWriteFontFallbackBuilder` で CJK の範囲を
  等幅の日本語フォント(既定 BIZ UDゴシック → MS ゴシック)へ振り分けて解決。本番では「日本語フォント」を設定項目にする。
- 結合用濁点(U+3099)は BIZ UDゴシックが合成できず点線丸が出る。フォールバック範囲から結合文字を外すなどで対処する。
- 右から左に書く文字列(ヘブライ語・アラビア語)はセル配置の対象外にして DirectWrite の配置のまま描いた。本番で扱いを決める。
- フォーカスが移ると MS-IME は未確定文字列を確定する(`GCS_RESULTSTR` が届く)。

未確認(本番前に確認する): DPI 変更時の追従、描画先の喪失(`D2DERR_RECREATE_TARGET`)からの復帰、
変換中のマウスクリック(`CPS_COMPLETE`)、x64 実機の GPU での描画品質、人の手による変換操作。

## 段階 1b: コアの縦切り

場所: Cargo workspace(リポジトリ直下 `Cargo.toml`)の `core/`(`lightwrite-core`)。

- **読み込み**: 原本は mmap しない(Windows ではマップ中のファイルを他プロセスや自分の保存で置換・切り詰めできないため)。
  - 文字コード判定 → 私有一時ファイルへのストリーミング書き出し(UTF-8 化・不正バイト修復・改行の LF 正規化を同時に行う)→ その一時ファイルを mmap。
    Windows ではどのみち私有コピーが必要なので、CRLF の正規化はコピーと同じ 1 パスで済ませる(Neon 指摘: Windows のファイルはほぼ CRLF)。
  - Mac で LF のみの UTF-8 は現行どおり clonefile(COW)+ mmap。Windows の ReFS / Dev Drive では
    `FSCTL_DUPLICATE_EXTENTS_TO_FILE` による COW 複製を将来検討する。
  - 小さいファイル(閾値未満)はメモリに読み込んで即閉じる。
  - 一時ファイルは異常終了時に残らないよう、Windows では `FILE_FLAG_DELETE_ON_CLOSE`、Unix では作成直後に unlink する。
  - コピー中の原本更新・空き容量不足を検出する。
- **索引**: 64KB ブロックごとの改行数・UTF-16 長を **並列に**構築(`rayon` + `memchr`)。Swift 版の `concurrentPerform` 相当。
- **計測**: ベンチ用バイナリで 1GB(LF / CRLF / CP932)の読み込み時間・ピークメモリ・ランダム行取得時間を Mac と Windows で計測する。
  Windows では Defender のスキャンの影響も記録する。目標に届かない場合は「先頭を即表示して残りを裏で処理」を検討する。

### 1b の結果(2026-12-03)

実装: `core/`(`lightwrite-core`。読み込み・UTF-8 修復・改行正規化・並列索引・行取得)と `core/examples/bench_load.rs`。
Neon が実装し、GPT-6.2-Sol のレビュー指摘のうち 3 件(macOS のクローンを自分専用の一時ディレクトリで作り unlink 成功時のみマップ、
UTF-8 判定を Swift と同じ規則に、LF 検索の桁あふれ)を修正済み。テスト 15 件。CP932 等の変換は段階 2 で実装するため、1b では UTF-8 のみ計測した。

1GB(1,170 万行)の読み込み + 索引構築:

| 環境 | LF | CRLF | 備考 |
|---|---|---|---|
| Mac(Swift 版、開いて最初の表示まで) | 1.51 s | 2.61 s | 比較の基準 |
| Mac(Rust 版) | 0.97〜1.16 s | 1.60 s | LF は clonefile + mmap、CRLF は私有一時ファイルへ正規化 |
| Windows 11 ARM64 / Parallels(Rust 版) | 6.1〜8.9 s | 5.9〜8.4 s | どちらも私有一時ファイルへコピー |

Windows が遅い原因: 同じ VM で 1GB を読むだけで 1.62 s、単純コピーで 3.91 s かかる(仮想ディスクの速度 + Defender のリアルタイム保護)。
私有コピー方式は「1GB を書き出す」こと自体が支配的なので、実機の NVMe でも Mac の目標(約 1 秒)には届かない見込み。
→ 読み込み方式は下記「Windows での大きなファイルの読み込み方式」で決定。

残った課題(段階 2 で扱う):
- 読み込み中の原本更新の検出が、サイズと更新時刻の比較だけでは不完全(同じ長さで上書きされ、更新時刻が変わらない場合を見逃す。Windows は書き込み中の更新時刻が遅れる)。
- 短い CRLF 行が密集したファイルでは、単一スレッドの改行正規化が律速になりうる。
- ~~1GB の CP932 ファイルの計測~~ → 2c で計測(Swift 22.6 s、Rust 3.6 s)。

### Windows での大きなファイルの読み込み方式

**決定(2026-12-03): 当面は 3(私有コピーのまま)**。1GB で数秒かかることを許容し、必要になったら 1 を検討する。

検討した候補:
1. **先頭を即表示し、残りを裏で処理**: 先頭数 MB を読んで即表示し、私有コピーと索引は裏で作る(行数・末尾ジャンプは完成待ち)。
   DESIGN.md の「索引はバックグラウンドで構築」と同じ考え方。体感は速いが、作りが複雑になる。
2. **原本を読み取り専用でマップ(LF のみの UTF-8 に限る)**: コピーしないので速い。ただしマップ中は他プロセスが切り詰め・置換できず、
   ログの書き手や自分の保存(`ReplaceFileW`)と衝突しうる。
3. **私有コピーのまま(現状)**: 単純で安全。1GB で数秒かかることを許容する。

## 段階 2〜3: Rust コアの設計

### クレート構成(Cargo workspace)

```
core/        lightwrite-core   UI 非依存のエンジン(純 Rust の API)
ffi/         lightwrite-ffi    C ABI(staticlib)。cbindgen でヘッダ生成。Swift から使う
win/         lightwrite-win    Windows アプリ(段階 4)
proto/windows                  試作(段階 1a、workspace 外。のちに削除)
```

### 移植対象と方針

| Swift | Rust | 方針 |
|---|---|---|
| ByteBuffer(mmap / 追加バッファ / 改行ブロック索引) | `buffer` | `memmap2`。索引は並列構築 |
| AddStore(追加バッファ) | `buffer` | 固定サイズのチャンクを連結し、一度書いた領域は不変。公開済みの長さは `AtomicUsize`、内部は `UnsafeCell<MaybeUninit<u8>>`。チャンクは再配置しない |
| PieceTable(2 段のチャンク配列、値型で軽くコピー) | `piece` | まず現行の 2 段構造を `Arc` 共有で移植。永続木への変更は編集・Undo の実測で判断。ropey は全文をメモリに持つため不採用 |
| TextModel(編集・Undo・選択) | `model` | 同じ意味論。`TextChange` を返す |
| LineLayout / CellWalker | `layout` | 幅は「スカラー → セル数」のテーブルで受け取る。未登録スカラーはまとめて UI 側へ実測を依頼するバッチ API(1 文字ごとのコールバックはしない) |
| アプリ側 EditorLayout の行⇔表示行索引 | `layout` | UI 非依存部分をコアへ移す(Windows でも使うため) |
| Regex / Search / ReplacementTemplate | `search` | PCRE2(JIT)を継続。既存の `Sources/CPCRE2` の C ソースを `cc` でビルドして共用(移行中に二重リンクしない) |
| Grep | `grep` | `std::thread` / `rayon` + チャネル。キャンセル可。現行の除外規則を移植 |
| Syntax / BuiltinLanguages | `syntax` | 現行の JSON 定義形式をそのまま読む(serde) |
| TextEncoding / 検出 / iconv 変換 | `encoding` | **変換表を自前で持つ**(下記) |
| TextIO(読み込み・保存) | `io` | 保存は同一ボリュームの一時ファイル → Mac は rename、Windows は `ReplaceFileW`(リトライ付き)。共有違反で失敗しても編集内容を失わない |
| TextNavigation | `nav` | そのまま移植 |

### 文字コード

- `encoding_rs` は使わない(EUC-JP は JIS X 0212 を再符号化できず eucJP-ms の拡張も無い。UTF-16 の符号化も無い)。
- CP932 / eucJP-ms / ISO-2022-JP / Windows-1252 の変換表を、Mac の現行 iconv から生成してコアに静的配列として内蔵する。
  UTF-8 / UTF-16 は自前実装。
- 生成した表は、現行 iconv との双方向比較テスト(全コードポイント・拡張文字・重複写像・不正列)で検証する。

### Swift との境界(段階 3)

- **手書きの C ABI**(`extern "C"`、不透明ハンドル、cbindgen でヘッダ生成)。UniFFI は呼び出しごとの直列化コストが描画のホットパスに合わないため不採用。
- 行バイト列の受け渡しは、同期コールバック(`with_line_bytes(doc, line, ctx, cb)`)か呼び出し側が渡すバッファで行う。
  文書ごとの共有スクラッチは使わない(複数行の同時参照や再入で上書きされるため)。
- 並行処理(検索・Grep)には不変の `Arc` スナップショットを渡す。
- panic は境界を越えさせない(`catch_unwind` してエラーコードで返す)。
- Swift 側に薄いラッパーを置き、現在の公開 API 名をなるべく保ってアプリ側の変更を減らす。
- ビルド: `swift build` / テストが Cargo の成果物に依存するため、共通のビルド手順(スクリプト)を用意し、
  SwiftPM は C モジュール(ヘッダ)+ リンカ設定で静的ライブラリをリンクする。`bundle.sh` の依存ライブラリ検査は維持する。

### 検証

- Swift の既存テスト(`Tests/LightWriteTests`)を Rust の `#[test]` へ移植。
- 差分テスト: ランダムな編集列を Swift 版と Rust 版に流して結果(本文・行数・UTF-16 長)を比較する。Swift 版はこれが通るまで残す。
- ベンチ(`LightWriteBench`)を Rust に移植。温/冷キャッシュ、CRLF、CP932、10MB の 1 行ファイル、編集後の検索を含めて Swift 版と比較する。

## 段階 2 の進捗

### 2a: C ABI(2026-12-03)

`ffi/`(`lightwrite-ffi`、staticlib)と `Sources/CLightWriteFFI`(ヘッダ)。読み込み・行数・行バイト列(同期コールバック)だけ。
`Tests/LightWriteFFICheck` が同じファイルを Swift と Rust で読み、エンコーディング・BOM・改行・置換数・全行を比較する。

### 2b: 編集用テキスト構造(2026-12-04)

`piece`(AddStore / PieceTable)、`model`(TextModel)、`nav`、`snapshot`(TextSnapshot)。Swift から変えた点:

- 変更通知はコールバックではなく戻り値(`ApplyResult` / `TextChange`)。
- 編集バッチは、範囲外・重なり・UTF-8 の文字の途中を、本文と履歴に触る前に検査して panic する(モデルは変わらない)。
  Swift は呼び出し側がこれを守る前提で、守られないと途中まで適用された状態になる。
- `TextSnapshot::new` は `io::Result`。32 MiB 超の書き出しに失敗したとき、メモリ上での作り直し(全文の二重確保)はしない。

1GB(1,169 万行)での計測(Mac、release): 中央への 1 文字挿入 0.12 µs/回、Undo 0.1〜7 µs、
未編集のスナップショット 0.2 µs(ゼロコピー)、編集後のスナップショット 0.38 s(LF)/ 0.54 s(CRLF)(一時ファイルへ全量書き出し)。

レビュー(GPT-6.2-Sol)で見送った点:

- 葉の探索は葉数に比例し、全文削除は葉数の二乗になり得る(Swift と同じ 2 段構造)。分散した大量編集後の行・UTF-16 検索と大範囲削除を計測してから、累積値を持つ木にするか決める。
- 文字・単語移動は固定窓で見るため、結合文字が 60 個以上続くような病的な入力では Swift と止まる位置が数バイト違う(どちらも書記素の途中で止まり得る)。
- Undo 上限 0 のときの全置換の扱いが Swift と異なる(Swift は Undo できる)。
- 編集後の検索のたびにスナップショットを全量書き出す。同じ世代の再利用はアプリ側(段階 3)で行う。

### 2c: 文字コード変換(2026-12-04)

`encoding`(`Decoder` / `Encoder`)と `core/data/` の変換表。表は `scripts/gen-encoding-tables.c` が Mac の iconv から生成する
(デコードは 256 分木、エンコードはスカラー順の対応表。合わせて約 0.7 MB)。読み込み(`load`)は非 UTF-8 をこれで変換する。

iconv(macOS 14 以降は FreeBSD 由来の citrus)の挙動のうち:

- 符号化できない文字(`?` に置換)の後は、iconv がシフト状態を「直前の 1 文字の前」に戻す。当初はこれに合わせたが、
  `?` が JIS X 0208 の中に書かれて次の文字と組になり化けるため、2f で `?` を常に ASCII で書くよう改めた(下記)。
- CP1252 などには互換分解でのフォールバックがある(U+FB01 → `fi`、全角英数 → 半角)。表にそのまま入れた。
- **再現しないもの**: iconv は 1 回の呼び出しの中で、直前の文字の文字集合を優先する(EUC-JP-MS の 鷗 の後の Ⅰ が 0x8F 側、
  ISO-2022-JP の漢字の後の `\` が 0x2140)。ただし 32 文字のバッチの区切りと呼び出しの区切りで途切れるため、
  Swift 版の保存結果はピースの切れ目(編集履歴)で変わり、ISO-2022-JP の `\` は読み直すと `＼`(U+FF3C)になる。
  Rust は文脈によらず、1 文字ずつ変換したときのバイト列にする(Swift 版との差は、この優先が効く文字だけ)。

検証(`core/tests/encoding_iconv.rs`、Mac のみ): Swift の `IconvConverter` と同じ駆動(置換・読み飛ばし単位)で iconv と比べる。
CP932 / EUC-JP-MS / CP1252 / UTF-16 はランダムなバイト列(不正列・途中切れを含む)のデコード、
全形式でランダムな文字列と U+0000〜U+1FFFF 全スカラーのエンコードが、iconv に 1 文字ずつ渡した結果と一致。分割して流した場合も同じ結果。
`LightWriteFFICheck` に Shift_JIS / EUC / JIS / UTF-16 / CP1252 / 不正列 / 18 MB の Shift_JIS を加え、Swift と全行一致。

意図して合わせていないもの: **不正な ISO-2022-JP のデコード**。iconv は 32 文字ずつ変換し、途中の文字が途中切れか変換不能だと
シフト状態を ASCII に戻して続きを ASCII として読む(結果がバッチと呼び出しの区切り位置で変わる)。Rust は状態を保つ。
正しい ISO-2022-JP、JIS X 0201 片仮名(ESC ( I)の指示、改訂通知(ESC & @ ESC $ B)は iconv と同じ結果になる。

これを調べる途中で Swift 版の不具合が見つかり修正した: ISO-2022-JP を 1 MiB ずつ iconv に渡すとき、境界が漢字の 2 バイトの間に来ると、
それ以降の行が ASCII として化けていた(区切りを改行の直後に合わせた)。

1GB の CP932(CRLF、1,720 万行)の読み込み(Mac、release): Swift 22.6 s、Rust 3.6 s(変換は 1 スレッド)。

レビュー(GPT-6.2-Sol)を受けて直した点: 上記の優先の扱い、改訂通知、長い ASCII 区間を変換用バッファへ丸ごと複写しない、
生成器の書き込み失敗の検出。CP1252 の自動判定は Swift と同じく Shift_JIS 寄りなので、FFI チェックの cp1252 ケースは
判定の一致の確認にとどまる(変換自体は `encoding_iconv` で検証)。

### 2d: 検索(2026-12-04)

`search`: `Regex.swift` / `Search.swift` の移植。PCRE2 は Swift と同じ `Sources/CPCRE2` を `core/build.rs` が `cc` でビルドする
(機能 `bundled-pcre2`、既定で有効)。Mac アプリが使う FFI クレートはこの機能を切り、SwiftPM の CPCRE2 とだけリンクする
(`liblightwrite_ffi.a` の `pcre2_*` は未定義シンボル)。ワークスペース全体の `cargo build` は機能が合算されて PCRE2 が入るため、
`scripts/build-core.sh` は専用の `target/swift` に出力し、`Package.swift` もそこを見る。
Windows を Mac から `cargo check` するときは C コンパイラがないので `LIGHTWRITE_SKIP_PCRE2=1` を付ける(リンクはできない)。

- `Regex`(`Send + Sync`)と `Matcher`(スレッドごと、JIT スタック付き)、`find_next` / `find_previous` / `find_all` / `replace_all`、
  置換テンプレート(`$1` `${name}` `\1` `\n` など)、キャンセル。`replace_all` の出力は 32 MiB を超えると一時ファイルへ逃がしてマップする。
- Swift のテスト 3 件を移植し、空マッチ、4 MiB の窓をまたぐマッチ、後方検索の窓拡大、テンプレートの端のケース、32 MiB 超の置換、
  範囲外オフセット、スレッド間共有を加えた(`core/tests/search_tests.rs`)。
- Swift との差: `${-1}` のような負の番号は Swift では範囲外アクセスになるが、Rust は空にする。後方検索の折り返しは末尾の空マッチ
  (`$` など)も対象にする。名前付きグループの名前の Unicode 正規化(Swift の文字列比較は正準等価)は再現しない。

レビュー(GPT-6.2-Sol)を受けて直した点: 範囲外オフセットを PCRE2 に渡さない、PCRE2 の確保失敗、上記の PCRE2 二重リンクと
クロスビルド時の黙ったスキップ、前回のエラーが次の検索に残る件。

### 2e: 表示レイアウト(2026-12-04、実装は Neon)

`layout`: `LineLayout.swift` の移植(UTF-8 の解読、文字幅、折り返しと禁則・ぶら下げ、セル位置、byte⇔cell)。`rows`: アプリ側
`EditorLayout.swift` の UI に依存しない部分(文字幅のキャッシュ表と、折り返し時の行⇔表示行の索引)。

- 幅関数はジェネリクスで受ける(描画のホットパスでインライン化)。ASCII と規則で決まる幅は表に事前に入れ、UI は未登録の文字を
  まとめて受け取って実測値を一括登録する(`MissingScalarCollector`)。`full_width_grid` では 6 か 12、そうでなければ 3〜12 に丸める。
- 行索引は「各行の追加行数」の Fenwick 木。未計測・折り返さない行は 0 なので、1000 万行の初期化はほぼ一瞬(Mac 0.02 ms)。
  段階的な計測は結果をためてから一括で反映し、幅関数が panic しても索引が食い違わない。レイアウト設定・幅表のリビジョン・
  幅の提供元(表か生の関数か)が変わると計測し直す(生の関数を差し替えるときは呼び出し側が `invalidate`)。
- ゼロ幅(Mn / Me)と単語の文字(`isAlphabetic`)の表は `scripts/gen-unicode-tables.swift` が Swift から生成する。
  Swift の `isAlphabetic` は Rust の `char::is_alphabetic` と私用領域の 35 文字で違うので、`nav` の文字分類もこの表に替えた。
- 検証: `Tests/LayoutFixtures`(`swift run -c release LayoutFixtures core/tests/fixtures/layout.json`)が Swift の `LineLayout` /
  `CellWalker` の結果(全行マーク、全バイト位置の byte→cell、cell→byte など 46 ケース、3 種の幅規則)を書き出し、Rust と完全一致。
  文字幅は全スカラーのハッシュで Swift と一致。行索引は素朴な配列による参照実装とランダム編集で比較。
- 1 MiB の 1 行のレイアウト(Mac、release): ASCII 0.09 ms、日本語混じり 0.74 ms、80 桁折り返し 1.4〜2.2 ms。
  1000 万行(うち 10 万行が折り返し)での改行の挿入・削除は約 20 ms(Fenwick 木を作り直す。Swift 版も編集ごとに作り直している)。
- 残る制限: 幅関数が極端な値(`usize::MAX` など)を返すと、飽和した位置で以降の折り返しがずれる(panic はしない)。

これを調べる途中で Swift 版の不具合が見つかり修正した: 折り返し表示で、計測済みの行の前に行を挿入すると、
後続の行の表示行数が別の行の値で上書きされていた(`EditorLayout.apply`。自己テストに再現シナリオを追加)。

レビュー(GPT-6.2-Sol、2 回)を受けて直した点: 設定・幅表・幅の提供元が変わったときの索引の無効化、巨大なタブ幅や幅での panic、
幅関数の panic 後の不整合、幅の登録の検証、未登録文字の収集の二乗時間、Swift 由来の固定データ、計測の予算の overflow。

### 2f: 保存(2026-12-04)

`save`: `TextWriter` の移植(文字コード・BOM・改行の変換)と、安全なファイルの置き換え。Swift 版は `NSDocument` の安全な保存に任せていた部分。

- 同じフォルダーに作業ファイルを作って書き、`fsync` してから置き換える。Mac は `rename`(後でフォルダーも `fsync`)、
  Windows は `ReplaceFileW`(バックアップ名を指定。属性・ACL・作成日時を引き継ぐ)。新規ファイルは上書きしない `MoveFileExW`。
  共有違反などは約 2 秒リトライする。失敗しても原本は元のまま、テキストはメモリーに残る。
  `ReplaceFileW` が原本をバックアップ名へ動かした後で失敗したときは戻し、戻せなければ両方の場所をエラーで知らせる。
- 符号化できない文字があると(`allow_lossy` でなければ)何も書かずに失敗する(Swift 版は書いてからエラーにしていた)。
- Mac: 作業ファイルは 0600 で作り、原本の所有者・グループ・モード・ACL・拡張属性を移す。移せない(他人のファイル)ときと
  ハードリンクがあるときは、原本の複製を作ってから作業ファイルの内容で原本を上書きする(途中で失敗したら両方を残して場所を知らせる)。
  シンボリックリンクは連鎖をたどってリンク先に書く(リンクは残る。ループはエラー)。FIFO などの特殊ファイルには書かない。
- 新規保存は、その間に別のプロセスが同じ名前のファイルを作っていたら上書きせず失敗する(Mac は `renamex_np(RENAME_EXCL)`)。
- 作業ファイルとバックアップは短い名前(`.lw-<乱数>.tmp`)なので、上限に近い長さのファイル名でも保存できる。
  Windows の Win32 呼び出しには `\\?\` 付きのパスを渡す(MAX_PATH を超えても動くことを VM で確認)。
- 残る制限: 書き込み中の作業ファイルはフォルダーの継承 ACL を受ける(Windows、Mac の継承 ACL)。
  Linux では ACL・拡張属性を移さない。置き換え後のフォルダーの `fsync` の失敗は報告しない。
- 大きなピースも 1 MiB ずつ処理するので、保存時のメモリーは文書の大きさによらない。
- ISO-2022-JP: 符号化できない文字の `?` を常に ASCII で書く(iconv と Swift 版は直前の文字集合のまま書くため、
  JIS X 0208 の中では次のバイトと組になって化ける)。`encoding_iconv` の比較は、`?` をあらかじめ入れた文字列を iconv に通した結果と比べる。
- テスト(`core/tests/save_tests.rs`): 改行・BOM、ピースの切れ目によらない出力、変換不能、権限・ハードリンク・リンクの連鎖・拡張属性、
  FIFO、長い名前、大きな EUC-JP の往復。Windows(VM、ARM64)では隠し属性の維持、排他で開かれている間の待機と失敗、
  読み取り専用、MAX_PATH 超え。

### 2g: Grep(2026-12-04)

`grep`: `Grep.swift` の移植。フォルダーを呼び出し元のスレッドでたどり、256 ファイルごとに最大 8 スレッドで検索して結果を逐次返す。
ファイルは最大 8 MiB ずつ読み、改行で切って必要なら UTF-8 に変換する。列とハイライト範囲は Swift と同じく UTF-16 単位。

- 除外パターン、隠しファイル(Mac は `UF_HIDDEN`、Windows は隠し属性も)、iCloud / OneDrive のクラウド専用ファイルとフォルダー
  (Mac は `SF_DATALESS`、Windows は `RECALL_ON_*` / オフライン属性)を飛ばす。属性はフォルダーの列挙結果から読むので、
  クラウド専用ファイルを開いてダウンロードさせることはない。シンボリックリンクとジャンクションはたどらない。
- `glob` は Mac の `fnmatch(FNM_CASEFOLD)`(C ロケール)と ASCII の名前で同じ結果になることをテストで確かめた
  (POSIX クラス `[[:digit:]]` を含む。閉じていない `[` は何にも一致しない)。大文字小文字の同一視は ASCII だけ。
  ただし `?` は 1 バイトではなく 1 文字に一致する。
- 1 行にマッチが密集しても線形時間(行の範囲と UTF-16 位置を前のマッチから続けて数える)。ハイライト範囲はプレビュー(2,000 バイト)に収める。
- Swift との差: パッケージ(`.app` など)の中に入らない判定は拡張子で行う。行が 2,000 バイトを超えた先のマッチで Swift は落ちるが、
  Rust は列を保ったままハイライトをプレビューの末尾に置く。フォルダー内の順序は名前順(Swift は列挙順)。
- Swift から引き継いだ制限(未対応): 読み込みの区切り(最大 8 MiB、改行で切る)をまたぐ正規表現は一致しない。
  CR だけの改行のファイルでは行番号を LF で数える。件数の上限で止まった行は、その行の残りのハイライトが欠ける。

レビュー(GPT-6.2-Sol)を受けて直した点(保存と Grep): 上書き保存前の原本の複製、新規保存の上書き競合、特殊ファイル、長い名前と長いパス、
Windows のクラウド専用ファイル、長い行での二乗時間、ハイライト範囲、大きなフォルダーの列挙中のキャンセル、POSIX クラス。

### 2h: 構文ハイライト(2026-12-04)

`syntax`: `Syntax.swift` の移植(言語定義、1 行ずつのトークン化と複数行スパンの状態、行ごとの状態キャッシュ、言語の判定とユーザー定義の登録)。

- 組み込みの言語定義は Swift の `BuiltinLanguages` を JSON に書き出した `core/data/languages.json` を埋め込む(手で写さない)。
  ユーザー定義の JSON は Swift の `Codable` と同じ形で読める。
- 書き出しは `Tests/SyntaxFixtures`(`swift run -c release SyntaxFixtures core`)。同時に、全言語の構文要素を集めたコーパス
  (`core/tests/fixtures/syntax-corpus.txt`)を Swift でトークン化した結果と言語判定の結果を `core/tests/fixtures/syntax.json` に書き、
  Rust のテストが完全一致を確かめる(31 言語 × 106 行の状態とトークン、ファイル名 × 1 行目の判定)。
- パターン規則は PCRE2 の `Matcher` がスレッドごとに要るので、共有できる `Language` と、マッチャーを持つ `Tokenizer` に分けた。
- Swift との差(Swift では落ちるか描画側にあったもの): 定義にない状態値は「開いたスパンなし」として扱う。256 番目以降の複数行スパンは
  行末で閉じる(状態は 1 バイト)。64 KiB を超える行はトークンを返さない(Swift は描画側で同じ上限)。
- Swift から引き継いだ制限: 状態の計算はパターン規則を見ないので、パターンがスパンの開始記号を含む行では次の行の色がずれうる。
  キーワードや言語名の比較は Unicode 正規化しない(Swift の文字列比較は正準等価)。

レビュー(GPT-6.2-Sol)を受けて直した点: 上記の状態値と 256 個超のスパン、64 KiB の上限、拡張子の解析を Foundation に合わせた
(`..md` や空白を含むものは拡張子なし)、大小無視の言語でキーワードを引くたびの文字列確保、行末の状態も Swift と比べる。

## 段階 3: Mac アプリを Rust コアで動かす

方針は Neon と GPT-6.2-Sol に相談して決めた(2026-12-04)。

### 進め方

- Swift のモジュール名 `LightWriteCore` と公開型の名前はそのまま残し、中身を `CLightWriteFFI` の薄いラッパーに置き換える(アプリ側の変更を減らす)。
  実行時の切り替えはしない(描画のホットパスに間接呼び出しが入り、性能比較も歪むため)。
- 旧 Swift 実装は `LightWriteCoreSwift` に移し、差分テスト・ベンチ・固定データ生成(`SyntaxFixtures` / `LayoutFixtures` / `LightWriteFFICheck`)だけが使う。
  Swift 内部に触る白箱テスト(`@testable`)もそちらへ移す。公開 API のテスト(`LightWriteTests`)は Rust 版に対して毎段階で走らせる。
- 段階ごとに: SelfTest(`scripts/bundle.sh` → `LIGHTWRITE_SELFTEST=1 build/LightWrite.app/Contents/MacOS/LightWrite`)、`swift run LightWriteTests`、
  `cargo test`、ヘッダ検査を通してからコミットする。

### 境界の決まり

- 不透明ハンドル 1 つに Swift の final class 1 つ(`deinit` で解放)。ハンドルは `withExtendedLifetime` 越しにだけ渡す(ARC の早期解放対策)。
- `PieceTable` は不変の `LWTable`(Rust の `PieceTable` の複製、`Send + Sync`)を包む値型。長さ・改行数・UTF-16 長は作成時に Swift 側へ持つ。
  `TextModel.table` は Swift 側で変更のたびに捨て、次に読まれたときだけ複製し直す(毎回 FFI で世代を確かめない)。
  古い `PieceTable` を持ち続けても読める(今の値型の意味と同じ)。
- 編集: 挿入後の範囲は今どおり Swift で計算し、`selectionsAfter` も Swift で評価してから、編集と結果の選択範囲をまとめて Rust に渡す
  (アプリの `selectionsAfter` はどれもモデルを読まないので順序を入れ替えて問題ない)。Rust は範囲外・重なり・UTF-8 の途中・不正な UTF-8 を
  panic でなくエラーで返す。`selectionsAfter` なし(NULL)と空の結果は区別する。何も変えない編集は今どおり何もしない。
- バイト列は Swift が確保したバッファに Rust が書く(`bytes(in:)` / `string(in:)` は 1 回のコピー)。行の範囲は 1 回の呼び出しで両端を返す。
  `TextSnapshot` のバイト列だけはハンドルの寿命の間貸す。それ以外は同期コールバックの間だけ貸す。
- 長さ 0 のスライスは NULL で来うるので、FFI 側で `(NULL, 0)` を空として扱う共通関数を通す。負の `Int` は Swift 側で弾く。
- すべての入口で `catch_unwind`。Swift のコールバックは投げない形(結果コードで返す)。コールバック中の同じハンドルへの再入は FFI 側で検出してエラーにする。
- Grep の結果は呼び出したスレッドでだけコールバックする(ワーカーは有界チャネルに送り、呼び出し側が取り出す)。1 ファイル分をまとめて渡す。
- 構文トークンは 1 行分を 1 回のコールバックで渡す。描画の 1 行分の文字送り(今の `CellWalker.step` を 1 文字ずつ呼ぶ処理)は、
  1 行(表示行)を 1 回の呼び出しで配列に書き出す API にする。ミニマップは Swift 側の小さな ASCII/全角判定を残してよい。
- 文字幅(Mac): Rust の `CellWidthTable` に無いスカラーだけ、Swift のコールバックで CoreText 実測する(1 スカラーにつき最初の 1 回だけ、メインスレッド)。
  時間制限つきの折り返し計測と相性がよく、行を 2 回なめずに済む。Windows 用のまとめて集める API(`MissingScalarCollector`)は残す。
  あわせてコアを直す: 未登録だったスカラーの登録では幅表のリビジョンを上げない(既存の値の上書き・`clear_measured`・推定値を返した後の登録のときだけ上げる)。
  今のままだと新しい漢字に出会うたびに `RowIndex` が全部計り直しになる。
- ヘッダは cbindgen で生成してコミットし(バージョン固定)、検査スクリプトで生成し直した結果と一致するか確かめる。SwiftPM は `.a` の更新を追わないので、
  `build-core.sh` は静的ライブラリが変わったら `Sources/CLightWriteFFI/shim.c` に触れて再リンクさせる。

### 順番

| 段 | 内容 |
|---|---|
| 3a | 土台: `LightWriteCoreSwift` への分離、ベンチ(`LightWriteBench`)を両実装に対して書き基準値を取る、cbindgen とヘッダ検査、ハンドルの共通部品 |
| 3b1 | `PieceTable` / `TextModel` / `TextNavigation` と、ランダム編集列の差分テスト |
| 3b2 | 読み込み・保存・文字コード(iconv のリンクをやめる) |
| 3c | 検索(`Regex` / `Matcher` / `TextSnapshot` / `TextSearch` / `ReplacementTemplate` / `CancelToken`)。置換結果は `PieceTable` で返す |
| 3d | 構文ハイライト(言語の登録表は FFI 側に 1 つ) |
| 3e | Grep |
| 3f0 | コアの修正: 幅表のリビジョン(上記) |
| 3f1 | 文字幅・`LineLayout`・`CellWalker`(1 行分をまとめて書き出す API) |
| 3f2 | `EditorLayout` の行索引を `RowIndex` に |
| 3g | Swift コアの削除 |
| 3h | PCRE2 を Rust の静的ライブラリ側だけに(SwiftPM の `CPCRE2` を外す) |

### 3a: 土台(2026-12-04)

- `Sources/LightWriteCoreSwift`: 旧 Swift コアの凍結コピー。`LightWriteFFICheck` / `SyntaxFixtures` / `LayoutFixtures` はこちらを使う。
- ヘッダ: `scripts/gen-header.sh`(cbindgen 0.29.4、`ffi/cbindgen.toml`)。`--check` で差分検査。`build-core.sh` が毎回生成し直し、
  静的ライブラリが変わったら `shim.c` に触れて SwiftPM に再リンクさせる。
- ベンチ: `Tests/LightWriteBench`(`LightWriteCore` 版)と `LightWriteBenchSwift`(同じソースへのリンク、`LightWriteCoreSwift` 版)。
  `swift run -c release LightWriteBench[Swift] [--quick] [--filter 名前]`。データは一時ディレクトリに作って再利用する。
  アプリ全体の計測は SelfTest のベンチ(`LIGHTWRITE_SELFTEST=1 LIGHTWRITE_BENCH_FILE=… [LIGHTWRITE_BENCH_WRAP=1]`)。
  行の描画結果とレイアウトのキャッシュを毎フレーム捨てる「cold scroll」を足した。

基準値(Swift コア、M 系 Mac、release、中央値):

| 項目 | ms |
|---|---|
| 読み込み 95MB ASCII LF / CRLF | 81 / 216 |
| 読み込み 24MB Shift_JIS CRLF | 527 |
| 保存 95MB UTF-8 LF / CRLF、24MB 相当 Shift_JIS | 28 / 61 / 179 |
| 20 万行をランダムに: 範囲 + バイト列 | 910 |
| 2 万回 `line(at:)` + UTF-16 往復 | 676 |
| 60 行 × 2000 フレームの `string(in:)` | 520 |
| 1 万字入力(毎回 `table` を読む) | 6.3 |
| 1 万か所の編集 + 全部 Undo | 1202 |
| 500 カーソル × 200 打鍵 | 126 |
| 編集後のスナップショット(95MB) | 21 |
| 正規表現で全件検索 / 全置換 | 106 / 133 |
| 構文: 状態 + トークン(14 万行) | 818 |
| `LineLayout` 日本語 2 万行(折り返し) / `CellWalker` | 28 / 22 |
| `LineLayout` 1 MiB の 1 行 | 7.1 |

アプリ(95MB ASCII、折り返しなし / あり): 開いて初回描画 0.23 s、スクロール中央値 1.05 / 0.82 ms、cold 1.75 / 1.28 ms、
入力 + 描画 1.24 / 10.1 ms、折り返し計測 0.82 s。日本語 23MB: スクロール 1.11 ms、cold 1.83 ms、入力 1.42 / 2.59 ms、折り返し計測 0.17 s。

### 3b1: 本文・編集・カーソル移動(2026-12-04)

`LightWriteCore` の `PieceTable` / `TextModel` / `TextNavigation` を Rust(`ffi/src/table.rs` / `model.rs`)のラッパーにした。
`Selection` / `TextEdit` / `TextChange` / `EditKind` / `CharClass` は Swift の値型のまま。

- `PieceTable` は不変の表ハンドル + 長さ・改行数・UTF-16 長。`TextModel.table` は変更のたびに捨て、次に読むときに 1 回だけ取り直す。
  選択範囲・世代・`stateID`・Undo/Redo の可否も変更後に 1 回読んで Swift 側に持つ(読むたびに FFI を呼ばない)。
- 公開しなくなったもの: `PieceTable` の直接編集(`insert` / `delete` / `replace`)、`AddStore`、`TextModel.store`、`singlePiece` / `pieceCount`
  (アプリは使っていない)。内部の白箱テストは `LightWriteCoreSwiftTests` に移した。
- コアの `TextModel::try_apply`: 範囲外・重なり・UTF-8 の途中を panic でなくエラーで返す(FFI は `LW_STATUS_INVALID_ARGUMENT`、モデルは変えない)。
  Swift のラッパーはデバッグビルドで assert、リリースでは何もしない。
- Swift に合わせた点: `maxUndoLevels` を下げても履歴はすぐには削らず、次の(結合されない)編集で削る。全置換は履歴を削らない。
- 移行中の仮の経路: 読み込みはまだ Swift なので、読んだ本文を Rust に 1 回コピーする(メモリが本文 1 つ分増える、3b2 で解消)。
  検索のスナップショットは、編集前の 1 片の本文なら Rust の領域をそのまま借り、それ以外は span のコールバックで集める(3c で Rust の `TextSnapshot` に置換)。
- 差分テスト `LightWriteDiffTests`(Neon 作): 10 種の初期文書に、入力の連続・複数箇所の編集・選択の代入・Undo/Redo・reset・全置換・
  `maxUndoLevels` の変更を乱数で流し、毎手、戻り値・`TextChange`・選択・世代・`stateID`・Undo/Redo の可否・長さ類を、数手ごとに
  行・UTF-16 変換・バイト列・カーソル移動の照会と、古い `PieceTable` が変わらないことを比べる。3000 シード × 800 手で一致。
- コアの高速化: UTF-16 単位数 → バイト位置の変換(`scan::byte_offset_after_utf16`)を 8 バイトずつ読み飛ばすようにした(2 万回で 1.67 s → 39 ms)。

ベンチ(Swift コア → この段階): 20 万行の範囲 + バイト列 910 → 551 ms、`line(at:)` + UTF-16 往復 676 → 約 100 ms、
60 行 × 2000 フレーム 520 → 306 ms、1 万か所編集 + Undo 1202 → 284 ms、500 カーソル 126 → 100 ms、構文 818 → 511 ms(本文の読み出しが速くなった分)。
遅くなったもの: 編集後のスナップショット 21 → 27 ms(仮の経路)、CRLF 保存 61 → 77 ms(Swift の保存が span をコールバックで読むため、3b2 で置換)。
アプリ: スクロール・cold スクロールは同等。入力 + 描画は 95MB ASCII で 1.24 → 1.31 ms、折り返しあり 10.1 → 11.5 ms、日本語 1.42 → 1.69 ms
(3f2 の後にまとめて見直す)。メモリは上記のコピー分増える。

レビュー(GPT-6.2-Sol)を受けて直した点: Swift が未初期化のまま渡す出力バッファを Rust が初期化済みのスライスとして扱っていた
(`MaybeUninit` で書くだけにした)。複数カーソルが同じ単語にあると「単語の大文字化」が重なった編集になり Rust に拒否された
(アプリ側で範囲をまとめる)。正規表現の `\C` が文字の途中に一致し、その範囲の置換が拒否された(`\C` をコンパイル時に禁止。
Swift 版の PCRE2 も同じ設定にした)。拒否された編集はリリースビルドでもログに出す。全置換の結果を主スレッドで丸ごとコピーする点は 3c で直す。

### 3b2: 読み込み・保存・文字コード(2026-12-04)

`TextLoader` / `TextWriter` を Rust(`ffi/src/io.rs`: `lw_load_file` / `lw_load_bytes` / `lw_save_file` / `lw_encode` / `lw_unencodable_count`)にした。
読み込んだ本文は Rust の表になり、3b1 の仮のコピーは無くなった。

- `TextIOError` に `modifiedDuringLoad`(読み込み中の変更)と `interrupted`(元のファイルが変わり始めた後の保存失敗。新しい内容と元の
  ファイルの場所を文面に含む)を足した。保存の入出力エラーは `errno` を `POSIXError` で返す(`lw_last_error_os_code`)。
  読み込みの入出力エラーは今どおり `cannotOpen(path)`。
- 保存は段階 2f の方式(一時ファイル → 置き換え、`fsync` あり)。アプリでは NSDocument が一時フォルダの新しいファイルに書かせるので、
  そこへの新規作成になる。
- Swift の `EncodingDetector` と iconv は、まだ Swift の Grep が使うので 3e まで残す。
- `LightWriteFFICheck` は `LightWriteCore`(Rust)と `LightWriteCoreSwift` の `TextLoader` を比べ、さらに全文字コード × 改行 × BOM で
  `TextWriter.data` と `unencodableCount` を比べる。既知の差(2c): ISO-2022-JP で変換できない文字の `?` を Rust は ASCII に戻してから書く
  (iconv は 2 バイトの並びの中に書いてしまう)ので、その場合だけバイト比較を外す。

ベンチ(Swift → Rust): 読み込み 95MB LF 81 → 95 ms、CRLF 216 → 102 ms、24MB Shift_JIS 527 → 87 ms。
保存 95MB UTF-8 LF 28 → 92 ms、CRLF 61 → 140 ms(`fsync` の分。2f で決めた耐久性のため)、Shift_JIS 179 → 91 ms。
メモリ(`footprint` で日本語 23MB を開いた状態): Swift 181 MB、Rust 180 MB。

### 3c: 検索(2026-12-04)

`Regex` / `Matcher` / `TextSnapshot` / `CancelToken` / `TextSearch` を Rust(`ffi/src/search.rs`)の包みにした。
PCRE2 は Rust 側のものを使う。構文ハイライトと Grep が使う Swift の API(`match` / `forEachMatch`)は形を変えていない。

- `lw_regex_new` / `lw_regex_new_raw`(コンパイルエラーは `LW_STATUS_REGEX` と位置)、`lw_matcher_find`(グループは呼び出し側の配列へ。
  未設定は `{SIZE_MAX, SIZE_MAX}`)、`lw_snapshot_new` / `lw_snapshot_bytes`(ハンドルが生きている間だけ有効)、`lw_find_next` /
  `lw_find_previous` / `lw_find_all` / `lw_replace_all`、`lw_cancel_*`。
- `replaceAll` は新しい本文を Rust の表として返す(`ReplaceAllResult.table`)。表は裏のスレッドで出来上がるので、3b1 のレビューで
  指摘された「全置換の結果をメインスレッドでコピーする」件はこれで無くなった。Swift の `OutputSink` と `PieceTable(buffer:)` は削除。
- 置換テンプレートは Swift でも解釈を残す(1 件ずつの置換と Grep が使う。3e で見直す)。Rust には元の文字列を渡す。
- `LightWriteDiffTests` に検索を足した: 各段階でランダムなパターン(リテラル、単語単位、`^` `$` `\b` `\R` `\X`、名前付きグループ、
  後読み)について `findNext` / `findPrevious` / `findAll`(範囲・上限つき)/ `replaceAll`(テンプレート 8 種)を Swift と比べる。
  既知の差は 2 つで、比較から外す: 後方検索の折り返しで Rust は末尾の空マッチも見つける(2d)、Swift は開始位置の上限が CR と LF の
  間に来ると PCRE2 の都合でそこ(CRLF の途中)に `^` を報告することがある。3000 × 800 で一致。

ベンチ(Swift → Rust、負荷のある状態で交互に 3 回の最良): 編集後のスナップショット 26.8 → 19.9 ms(3b1 の後退は解消)、
全件検索 192 → 184 ms、次を検索 ×1000 2.3 → 2.4 ms、全置換 240 → 241 ms。
アプリ(95MB、編集後): スナップショット 19.8 → 15 ms、正規表現の全件検索(疎)5.3 → 8.5 ms、`e` の全件検索(密)270 → 145 ms。
疎な検索の差は、スナップショットの書き出しが速くなった分を検索中のページフォールトで払っている形で、両方の合計は同等以上
(`MADV_SEQUENTIAL` を付けても変わらなかった)。

### 3d: 構文ハイライト(2026-12-04)

`Language` / `SyntaxHighlighter` / `LanguageRegistry` を Rust(`ffi/src/syntax.rs`)の包みにした。言語の登録表は FFI 側に 1 つ
(プロセス全体の `RwLock<LanguageRegistry>`)。

- 定義の型(`LanguageDefinition` など、`Codable`)は Swift に残す。登録は JSON の配列で渡し(`lw_languages_register_json`)、
  一覧(メニュー用)と各言語の定義(コメント切り替え用)は JSON で受け取る。Swift の `BuiltinLanguages.swift` は削除
  (組み込み定義は `core/data/languages.json`)。
- トークンは 1 行分を 1 回のコールバックで渡す(`LWToken`: 行頭からのバイト位置と `TokenType` の宣言順の番号)。
  コールバックの前にハイライターの借用を終えるので、コールバックから同じハンドルを使っても安全。
- `SyntaxHighlighter.apply` は変更の最初の行だけを渡す(`lw_highlighter_invalidate`)。
- `LightWriteDiffTests` に構文を足した: 各シードで全言語から選んだ言語の、コードらしい部品を並べた文書について、行ごとの状態と
  トークンを Swift と比べる。モデルで 4 回編集し、`onChange` から無効化してからも比べる。言語名の一覧、コメント記号、判定
  (`a.SWIFT` `Makefile` シバン `<?xml` `.bashrc` など)も比べる。2000 × 300 で一致。

ベンチ(Swift → Rust、交互に 3 回の最良): 構文(状態 + 全行のトークン)917 → 606 ms。

### 3e: Grep(2026-12-04)

`GrepSearch` を Rust(`ffi/src/grep.rs`)の包みにした。`GrepOptions` / `GrepHit` / `GrepSummary` は Swift の値型のまま。

- `lw_grep_run` は呼び出したスレッドで止まって待つ。中で別スレッドが `GrepSearch::run`(フォルダーの列挙と最大 8 スレッドの検索)を
  動かし、結果は有界チャネル(64 件)で呼び出し側へ送る。コールバック(1 ファイル分のヒット、検索済みファイル数、最後にエラー文)は
  すべて呼び出したスレッドで呼ぶ。キャンセルは今どおり `CancelToken`。
- パスは C の構造体(`LWStr` の配列)で渡し、ヒットのパスはファイルシステム表現のバイト列で返す。
- 既定の除外パターンとパターン列の分割(`*.swift; *.txt`)は Rust のものを使う(`lw_grep_default_excludes` / `lw_grep_parse_patterns`)。
- これで Swift の `EncodingDetector` / iconv / `ByteBuffer` を使う所が無くなったので削除し、アプリは libiconv をリンクしなくなった。
  `TextScan` は Swift の行レイアウトが使う SWAR の部品だけを残す(3f1 で消える)。
- `LightWriteDiffTests` に Grep を足した(10 シードに 1 回): 入れ子のフォルダー(隠しフォルダー、`node_modules`、`.app`、日本語名)に
  7 種の文字コード × 改行 × BOM の、ときどき NUL 入り(バイナリ)のファイルを作り、パターン・ファイル名パターン・除外・再帰・
  隠しファイル・文字コード指定を変えて、ヒット(相対パス、行、列、UTF-16 の範囲、行の文字列)と集計を比べる。
  既知の差: 文字コードを指定して不正な UTF-8 として読んだ行(U+FFFD を含む行)では、Swift は壊れた並びの途中で切って UTF-16 の
  位置を数えるので列と範囲がずれることがある。その行は行番号と文字列だけ比べる。3000 シード(Grep は 300 回 × 6 通り)で一致。

ベンチ(Swift → Rust): 小さなファイル 2,000 個(UTF-8 と Shift_JIS 半々)50 → 26 ms、大きなファイル(計 250 MB)470 → 72 ms。

レビュー(GPT-6.2-Sol、3c〜3e)を受けて直した点: Grep のパターンの文字列を借用の外で C に渡していた(1 つのバッファにまとめ、
その借用の中で呼ぶ)、`lw_matcher_find` で対象と出力の参照が重なりうる(出力は照合の後で借りる)、名前付きグループの
コールバック中にハンドルが解放されても読めるよう `Arc` を持つ、同じ Grep の同時・再入の実行を拒む、コアの Grep が進捗の
コールバックを集計のロックを持ったまま呼んでいた、言語一覧のキャッシュの競合、範囲の開始が末尾より後だと末尾の空マッチが
見つかっていた(Swift どおり何も無し。`LightWriteDiffTests` に末尾より後の範囲・開始位置の比較を追加)、全件検索の失敗が
「見つかりません」になっていた、最後の進捗のコールバックで中止しても `cancelled` にならないことがある、パターンの
コンパイルエラーの状態値を `LW_STATUS_REGEX` に(文書どおりに)。
直さないもの(既知の差として 2g・2h に記載済み): Grep の `?` は 1 文字に一致する、構文の名前とキーワードを Unicode 正規化しない。

### 3f0: 幅表のリビジョン(2026-12-04)

`CellWidthTable` は、スカラーごとに「未計測のまま `cells` が推定値を返したか」を 1 ビットで覚える(原子的なビット列、約 136 KB。
`cells` は `&self` のまま)。リビジョンを上げるのは、計測済みの値を上書きしたとき、`clear_measured`、推定値を返したスカラーを
推定と違う値で登録したときだけ。誰も尋ねていないスカラーの初登録では上げないので、新しい漢字に出会っても `RowIndex` の計測は
捨てられない。複製は印も写す。テスト: `width_revision_changes_only_when_a_used_width_changes`(`core/tests/layout_tests.rs`)。

### 3f1: 文字幅・行レイアウト・文字送り(2026-12-04)

`LineLayout` / `CellWalker` と文字幅を Rust(`ffi/src/layout.rs`)の包みにした。

- 幅は `LWWidthSource` から取る: Rust の幅表(`WidthTable`、中身は `CellWidthTable`)に先に聞き、知らないスカラーだけ計測の
  コールバック(アプリでは CoreText)を呼んで表に登録する(1 スカラーにつき 1 回)。3f0 により初登録ではリビジョンが変わらない。
  表なしで関数だけ渡す形(テスト用、非 ASCII は毎回コールバック)も残す。
- アプリの `CellWidthTable`(EditorLayout.swift)は Rust の表と CoreText の計測だけになった。ASCII・C1・ゼロ幅・全角グリッドの
  全角はコアの規則が決めるので、計測は残りのスカラーにだけ来る。
- `LineLayout` はハンドルを持ち、行の先頭(`rows`)だけ Swift に写す。`mark(before…)`、`row(forByte:)`、エディタの位置計算
  (`cellAndRow` / `byte(row:cell:)` / `byteRange`、元は EditorLayout にあった)は Rust の同名の処理を呼ぶ。
  折り返しの行数だけ要るときは `LineLayout.countRows`。
- 描画の 1 行分の文字送りは `CellWalker.forEachStep`(`lw_walk_row`)で、表示行を 1 回の呼び出しで配列に書き出してから Swift で回す。
  ミニマップは Swift の `decodeUTF8` / `CharWidth` の小さな判定を残す(決めどおり)。Swift の `TextScan` は削除。
- `LightWriteDiffTests` に行レイアウトを足した: タブ・絵文字・ZWJ・結合文字・全角を含む行を、タブ幅・折り返し幅・半角幅・
  全角グリッドを変えて、(a) 幅関数、(b) 決まった偽の計測を持つ幅表、の 2 通りで Swift の参照実装と比べる。行の先頭、
  チェックポイント、全セル数、1 行分の文字送り、`row(forByte:)`、`mark(before…)`、`cell(atByte:)`、`byte(nearestCell:)`、
  `byte(atOrAfterCell:)`、`step`、エディタの位置計算 3 つ、`countRows`。2000 シードで一致。

ベンチ(Swift → Rust): 日本語 2 万行のレイアウト 27 → 8 ms、2 万行の文字送り 22 → 4 ms(Rust は 1 行 1 回の呼び出し)、
1 MiB の 1 行 7 → 2.2 ms。アプリ(95MB): 折り返しなしで打鍵 + 描画 1.24 → 1.3 ms、スクロール 1.05 → 0.97 ms、
折り返しありで打鍵 + 描画 10.1 → 10.3 ms(大半は Swift の折り返し索引。3f2 で見直す)、スクロール 0.82 → 0.77 ms、
折り返しの計測 0.82 → 0.52 s。

### 3f2: 折り返しの行索引(2026-12-04)

`EditorLayout` の折り返し索引(行ごとの表示行数の配列とフェニック木、計測の進み具合)を Rust の `RowIndex`(`ffi/src/rows.rs`、
Swift では `RowIndex`)に置き換えた。

- 編集は `lw_rows_apply_change` に渡し、変わった行は Rust がその場で数える(2 万行まで。超えた分は残して、今どおりメインスレッドで
  12 ms ずつ `lw_rows_measure`)。表示のために作った行レイアウトの行数が違えば `setRowCount` で直す(今どおり)。
- 幅は 3f1 の幅表と CoreText のコールバックで数える。そのためにコアの `RowIndex` に、幅の関数と幅表のリビジョンを一緒に受ける
  `apply_change_with_revision` / `measure_chunk_with_revision` を公開した(`_with_table` 版は推定値しか使えないため)。
- `LightWriteDiffTests`: 各シードで折り返しの行索引を編集ごとに更新し、問い合わせの間隔ごとに、Swift の参照実装の行レイアウトで
  数え直した各行の行数、全行数、`firstRow`、`position(ofRow:)` と比べる。1500 × 300 で一致。

アプリ(95MB、折り返しあり): 打鍵 + 描画 10.1 → 1.0 ms、折り返しを有効にする 13.7 → 1.7 ms、全体の計測 0.82 → 0.28 s、
途中での改行 10.5 → 4.8 ms、スクロール 0.82 → 0.78 ms(行数は同じ 1,914,875)。

### 3f3: 置換テンプレート(2026-12-04)

検索バーの「置換」(1 件)で使うテンプレートの展開も Rust に移した(`lw_template_expand`)。Swift の
`ReplacementTemplate` は元の文字列と正規表現かどうかを持つだけになった。`LightWriteDiffTests` で参照実装の一致 1 件を
両方で展開して比べる(テンプレートに `${1}$12$&`、`\$\\${`、`${nope}$`、`\q\r${+1}` を追加)。

レビュー(GPT-6.2-Sol、3f0〜3f2)を受けて直した点:

- 幅のコールバックから同じ幅表・行索引に戻ってこられた(Rust が `&mut` で借りている最中の読み書きと解放)。幅表と行索引に
  「使用中」の印を持たせ、コールバックを呼ぶ呼び出しの間は同じハンドルへの他の呼び出しを断り(エラーを設定して既定値)、
  解放は外側の呼び出しが終わるまで待つ(`ffi/src/lib.rs` の `Busy`)。行レイアウトは読むだけなので、解放しない決まりを文書化。
- 大きな文書(4 MiB 以上)では、最初の計測が始まる前に描画で記録した行数が、最初の計測での設定で消えていた。
  `lw_rows_configure` を足し、索引を表に出す前に設定する。
- 複製した幅表が同じリビジョンのまま別々に変わりえた。複製は新しいリビジョンで始める。
- 呼び出しの途中で幅表のリビジョンが変わる(前に推定値で数えた文字を、今回のコールバックで違う幅に測る)と、推定と実測の
  行数が混ざったまま計測済みになった。呼び出しの前後でリビジョンを比べ、変わっていれば新しいリビジョンで数え直しにする。
- 描画の文字送りで、行の切り出しのバイト数ぶんの `LWCellStep` を一度に確保していた。4096 件ずつ繰り返す。
- 矩形貼り付けのキャレット位置で、1 文字ごとに幅を FFI で聞いていた。`CellWalker` で 1 回にまとめた(幅の決まりは
  描画と同じになり、ZWJ の後の文字は 0 幅になる)。

### 3g: Swift コアの削除(2026-12-04)

凍結していた Swift コア(`LightWriteCoreSwift`)と、それを参照実装として使っていたものを削除した: `LightWriteCoreSwiftTests`、
`LightWriteDiffTests`、`LightWriteFFICheck`、`LightWriteBenchSwift`、`SyntaxFixtures`、`LayoutFixtures`。削除の直前に
`LightWriteDiffTests` を 400 シード × 150 ステップで回し、すべて一致した。

以後の検証: Rust 側のテスト(`cargo test`。Swift コアが書いたフィクスチャ `core/tests/fixtures/` との一致を含む)、
`LightWriteTests`(Swift のラッパー)、アプリの SelfTest、`LightWriteBench`。組み込みの言語定義は
`core/data/languages.json` を直接編集する。Swift 版との性能比較の数値は、この文書の各段の記録を参照。

### 3h: PCRE2 を Rust 側だけに(2026-12-04)

PCRE2 の C ソースを `Sources/CPCRE2` から `core/pcre2` に移し、Rust コアが常に組み込む(`bundled-pcre2` 機能は廃止)。
SwiftPM の `CPCRE2` ターゲットを外し、アプリは FFI の静的ライブラリ経由でだけ PCRE2 を持つ(アプリのバイナリで
`pcre2_compile_8` は 1 つ)。`scripts/build-core.sh` は `MACOSX_DEPLOYMENT_TARGET=14.0` を設定する(cc は既定でこの Mac の
OS 版向けに C をビルドし、macOS 14 向けのリンクで警告が出たため)。検索・置換・Grep・構文ハイライトのベンチは変化なし。

これで段階 3 を完了とする: SelfTest 全通過、性能は同等以上、Swift コアは削除済み。

## 段階 4: Windows 本体

状態: 実装中(方針は Neon と GPT-6.2-Sol のレビューを反映、2026-12-04)。4a〜4h 完了。4i を進めている。

### 目標

今の Mac 版と同じように使える Windows 版。下の「受け入れ表」の機能を、Windows の作法(Ctrl キー、Windows のダイアログ、
エクスプローラー連携)で揃える。性能の目標は Mac 版の表(1GB を開く、入力 → 描画、スクロール)。1GB の読み込みは 1b の
決定どおり私有コピーで数秒を許容する。

対象外(段階 4 の後で検討): タブ、TSF(再変換。ただし IMM32 で確定や候補窓が安定しなければ 4b で TSF を評価する)、
インストーラー(MSIX など)、自動更新、ツールバー、Mac 版のエディタ部分の Rust 化。

### クレート構成

| クレート | 内容 | 動く場所 |
|---|---|---|
| `core`(既存) | テキスト、文字コード、検索、Grep、構文、レイアウト、行索引 | 両 OS |
| `editor`(新規、`lightwrite-editor`) | 今 Swift のアプリ側にある OS 非依存の処理(下記) | 両 OS(Mac で `cargo test`) |
| `win`(新規、`lightwrite-win`、実行ファイル) | Win32 の UI。Windows 以外ではビルドだけ通る空の `main` | Windows |

`editor` に入れるもの: 編集コマンド(行の複製・削除・移動、インデント・逆インデント、コメント切替、大文字・小文字・先頭大文字、
全角 ↔ 半角、行ソート、重複行削除、行末空白削除、次の一致を選択に追加、選択なしの切り取り・コピーと行単位の貼り付け、
マルチカーソルへの貼り付けの分配、自動インデント、ソフトタブの削除)、矩形選択と矩形の編集、行の折り返し表示のための
行レイアウトキャッシュと `RowIndex` の駆動(計測の時間配分は呼び出し側)、設定(`AppSettings` の JSON、言語ごとの上書き)、
テーマ(組み込みと JSON)、文書の状態(変更あり、文字コード、BOM、改行、不正バイトや改行混在の警告)、「行:桁」の解析、
ステータスバーの文言。`core` の `TextModel::apply_with_selections`、`LineLayout`、`RowIndex` をそのまま使う。

`editor` に入れないもの: フォントの実測、IME、クリップボード、ファイルの監視、ダイアログ、描画(すべて `win`)。

- Swift の実装の動作を変えずに移す。OS の API に頼っている変換(全角 ↔ 半角、自然順ソート、先頭大文字)は、Mac 版の出力を
  テストの期待値にして仕様を決める。
- Mac 版は当面 Swift のままなので二重実装になる。同じ入力と期待値(README と `SelfTest.swift` のシナリオ)を両方のテストに置き、
  ずれを検出する。組み込みテーマは JSON(`editor/data/themes.json`)にして Mac 版もそれを読む(Mac 側の変更は小さい)。
- 試作(`proto/windows`)のコードは `win` に移して整理し、試作自体は削除する。

### Windows の UI の決まり

- **ウィンドウと状態**: 文書ごとに 1 つのトップレベルウィンドウ。状態はウィンドウごとに持つ(`GWLP_USERDATA`)。最後の文書を
  閉じたら終了。2 つ目の起動は既存のプロセスにファイルを渡す(`WM_COPYDATA`)。エディタ本体は子ウィンドウ(親は
  `WS_CLIPCHILDREN`)で、検索バー・ステータスバー・ルーラー・ミニマップはその兄弟。
- **借用**: ウィンドウの状態は `RefCell` に置き、`ImmNotifyIME`・`SetFocus`・`SetWindowPos`・ダイアログの `Show()` など同期的に
  メッセージを送る呼び出しは借用を解放してから行う。
- **コマンド**: メニュー、アクセラレータ、ショートカットは 1 つのコマンド表から作る。変換中(`VK_PROCESSKEY` と変換中フラグ)は
  アクセラレータを通さない。検索欄などの子コントロールにフォーカスがあるとき、Ctrl+A/C/V/Z はそちらへ、Tab/Enter/Esc は
  検索欄と IME の状態で振り分ける(`IsDialogMessage` は使わずに判定する)。
- **座標**: スクロール位置は `(先頭の表示行: usize, 行内の px: f32)` で持ち、行から px への変換は f64 で行う(1GB で f32 は桁落ち
  する)。スクロールバーは 16bit で飽和するので `SIF_TRACKPOS` と縮尺で扱う。文字の位置・幅は `core` の `LineLayout` と
  `CellWidthTable` だけを基準にし(Mac 版と同じ)、DirectWrite には表示する行の、見えている範囲だけを渡す(10MB の 1 行対策、
  Mac の `clipBlock` 相当)。結合文字はフォールバックの振り分けから外す(1a の U+3099)。
- **DPI**: Per-Monitor V2。`WM_DPICHANGED` の推奨矩形でリサイズし、フォント、子コントロールのフォント、幅表(DPI ごと)を作り直す。
  125/150/200% で確認する。
- **描画**: 試作の方式(`ID2D1HwndRenderTarget` + DirectWrite + 自前 `IDWriteTextRenderer`)。`D2DERR_RECREATE_TARGET` では
  ブラシなどデバイス依存の資源を捨てて作り直す(連続失敗で再描画を繰り返さない)。最小化中の 0×0 には何もしない。
  D3D11 + DXGI フリップへの移行は計測で必要になったときだけ。
- **色(ダークモード)**: エディタ、ルーラー、ミニマップ、ステータスバーは D2D で自前描画してテーマの色を使う。検索バーの入力欄は
  `WM_CTLCOLOREDIT` で色を合わせる。Grep の一覧は仮想 ListView の `NM_CUSTOMDRAW`。メニュー・設定ダイアログ・ファイル
  ダイアログは OS の見た目のまま(タイトルバーは `DWMWA_USE_IMMERSIVE_DARK_MODE`)。外観モードのシステム追従は `WM_SETTINGCHANGE`。
- **スレッド**: UI は 1 スレッド。読み込み、スナップショットの作成、検索の全件、全置換、Grep は裏で行い、結果はチャネルに積んで
  `PostMessage` は起こすだけにする。結果には文書 ID・要求 ID・`TextModel` の世代を付け、閉じた文書や古い結果は捨てる。
  折り返しの計測は Mac と同じく UI スレッドで 12 ms ずつ(`RowIndex` は幅の計測に DirectWrite を使うため)。
- **IME**: 試作の IMM32 処理に加えて: クリックでは借用を解放して `CPS_COMPLETE` してから(確定で折り返しが変わった後に)
  ヒットテストする、フォーカスが外れたら明示的に確定する(MS-IME 以外のため)、`WM_CHAR` で 2 回に分かれて届くサロゲート
  ペアを結合する、変換開始時の選択削除と確定を別の取り消し単位にする(Mac と同じ)、候補窓の位置は未確定文字列を含む
  レイアウトから求める(横・縦スクロール、折り返し、キャレットが画面外、異なる DPI のモニター間の移動)。
- **ファイルダイアログ**: `IFileDialog`(所有ウィンドウ付き、STA)。保存時の文字コード・改行・BOM は `IFileDialogCustomize`。
- **Grep**: 別ウィンドウ。結果は仮想 ListView(`LVS_OWNERDATA`)に、ファイル名の見出し行と該当行を並べる(Mac のファイル別の
  折りたたみは見出し行のクリックで開閉)。一致部分の強調は `NM_CUSTOMDRAW`。
- **新規文書の改行**: 設定の既定値を Windows では CRLF にする(Mac は LF)。
- **キー割り当て**: ⌘ を Ctrl に置き換え、Windows で慣用のものに合わせる(検索の次・前 F3 / Shift+F3、置換 Ctrl+H、
  指定行へ移動 Ctrl+G、Grep Ctrl+Shift+F、矩形選択 Alt + ドラッグ・Alt+Shift+矢印、マルチカーソル Ctrl+クリック、
  文字サイズ Ctrl+ホイール)。一覧は 4a でコマンド表と一緒に確定する。
- **エクスプローラー連携**: 「プログラムから開く」と、右クリックメニューの「LightWriteで開く」「LightWriteでGrep」。HKCU に書く
  (管理者権限なし)。`--register` / `--unregister`。
- **配布**: x64 と ARM64 の実行ファイルを zip で(ポータブル)。

### 受け入れ表(Mac 版から)

README の機能表に加えて、Mac 版の実装にある次のものも揃える。

- ファイル: 新規、開く、最近使った項目、保存、名前を付けて保存(文字コード・改行・BOM)、最後に保存した状態に戻す、複製、
  文字コードを指定して開き直す、エクスプローラーで表示、ファイルとテキストのドラッグ & ドロップ、未保存の確認、
  変換できない文字の警告、64MB 超での重い機能の自動無効化、不正バイト・改行混在の警告。
- 編集: 行番号の部分のクリック・ドラッグで行選択、ドラッグ中の自動スクロール、I ビームと矢印のカーソル切り替え、
  ダブルクリックで単語・トリプルクリックで行の選択、Esc で段階的に解除(矩形 → マルチカーソル → 選択)、
  上の `editor` の各コマンド。
- 表示: 折り返し、不可視文字、ルーラー、ミニマップ、行番号、カーソル行強調、ページガイド、文字サイズ(Ctrl + +/-/0)、
  日本語フォントの設定、合字、全角を半角 2 文字分にそろえる、最終行より下へのスクロール、カーソルの点滅と太さ。
- ステータスバー: 位置、文字コード・改行・BOM・言語・タブ幅・ソフトタブの表示と変更。
- 検索: 検索・置換バー(大文字小文字、単語単位、正規表現、選択範囲内置換、置換文字列の後方参照とエスケープ)、
  次・前を検索、選択文字列を検索に使う、検索語をウィンドウ間で共有、指定行へ移動。
- Grep: フォルダー・ファイルパターン・除外・文字コード自動判別、条件の保存、今の文書のフォルダーと選択語の引き継ぎ、
  ダブルクリックで該当行へ。
- 設定: 設定ダイアログ、settings.json(`%APPDATA%\LightWrite\settings.json`、Mac と同じ形式、監視して即反映)、言語ごとの上書き、
  ユーザーのテーマ・構文定義、サンプルテーマの作成、外観モード。

### 順番と分担

Claude と Neon で分担する。Neon は自分のワークツリー(`target/` の下)とブランチで作業し、Claude が `windows-port` に取り込む。
各段の後で GPT-6.2-Sol がレビューする。使用量を見て比重を変える(Claude の残りが少なければ Neon に寄せる)。

| 順 | 段 | 内容 | 担当 |
|---|---|---|---|
| 1 | 4a | 土台: `win` クレート、複数ウィンドウとウィンドウごとの状態、エディタの子ウィンドウ、コマンド表(メニュー・アクセラレータ)、試作の描画の移植(座標・クリップ・DPI・デバイス喪失の決まりどおり)、ファイルを開いて表示、スクロール、キャレット、キー入力と編集、取り消し、クリップボード、アプリ内の自動テスト(`LIGHTWRITE_SELFTEST=1`)とベンチの枠。最初に `win` と `editor` の契約(文書の状態、編集 API、座標)を決めて文書にする | Claude |
| 1 | 4e0 | `editor` クレート(4a と並行。契約が決まり次第) | Neon |
| 2 | 4b | IME の本番化(上の IME の項目すべて) | Claude |
| 2 | 4c | ファイル(受け入れ表のファイルの項目)、ステータスバーの最小版、テーマの土台 | Neon |
| 3 | 4d | マウス、折り返し、矩形選択、マルチカーソル、編集コマンドのメニュー接続 | Claude |
| 3 | 4f | Grep ウィンドウ | Neon |
| 3 | 4h | 設定ダイアログと settings.json、言語ごとの上書き、ユーザーのテーマ・構文定義(4f の後) | Neon |
| 4 | 4e | 検索・置換バー、指定行へ移動 | Neon |
| 4 | 4g | 構文ハイライトの色、ルーラー、ミニマップ、不可視文字、行番号、カーソル行強調、ページガイド、ステータスバーの全項目 | Claude |
| 5 | 4i | 端から端までの確認(実キー・IME・DPI)、ベンチの仕上げ、エクスプローラー連携、zip 配布、x64 実機での確認 | Claude(x64 実機はユーザー) |

同じ順の段は並行に進める。`WndProc`・メニュー・アクセラレータはコマンド表とウィンドウごとのモジュールに分け、段どうしで
同じファイルを触らないようにする。

### 4a の結果(2026-12-04)

`win` クレート(`win/src`)と `editor/src/layout.rs` ができた。VM でビルドし、アプリ内の自動テスト 29 項目が通る。

| モジュール | 役割 |
|---|---|
| `app` | プロセス: D2D/DirectWrite の共有物、開いているウィンドウの数、変換中フラグ、メッセージループとアクセラレータの振り分け |
| `frame` | 文書のトップレベルウィンドウ(メニュー、タイトル、子の配置、`WM_DPICHANGED`)。後の段のバー類はここに兄弟として足す |
| `view` | エディタの子ウィンドウ: 文書(`TextModel`)、レイアウト、スクロール、キャレット、キー、マウス、IME、描画 |
| `commands` | コマンド表(メニューとアクセラレータの元) |
| `render` / `text` | 行の文字列とセルの対応(`RowText`)、自前 `IDWriteTextRenderer`、フォントとフォールバック、幅の実測 |
| `clipboard` | `CF_UNICODETEXT`(出すときは CRLF、入れるときは LF) |
| `selftest` | `LIGHTWRITE_SELFTEST=1` と `LIGHTWRITE_BENCH_FILE`(ログは `LIGHTWRITE_LOG`) |
| `editor::layout` | `Widths`(幅表 + 未知の文字の実測)、`EditorLayout`(行のキャッシュ、IME の重ね書き、折り返しの `RowIndex`) |

`win` と `editor` の契約:

- 文書の状態は `view::View` が持つ(`model`、`path`、`file`(文字コード・BOM・改行)、保存時の `state_id`)。後の段は
  `view::with_view(hwnd, |v| ...)` で触る。`with_view` は終わったあとに、メッセージを送る仕事(スクロールバー、タイトル)を
  借用を解放してから行う。ウィンドウの状態を借りたまま `SetFocus` やダイアログを呼ばない。
- 編集は `View::insert_text(text, EditKind)`(すべての選択を置き換え)、`View::command(Command)`、`View::key(vk, ctrl, shift)`。
  テキストの変更は必ず `TextModel::apply` を通し、返った `TextChange` で `EditorLayout::apply` を呼ぶ(`after_change`)。
- 座標: 表示行は `usize`、行内のセル位置は `f64`(半角 = `CELLS_PER_HALF` = 6 セル)。スクロールは `(scroll_row, scroll_sub)`。
  `visual_of(offset) -> (row, cell)` と `offset_at(row, cell)` が文書の位置と表示の位置の変換。
- 新しい文書の改行は CRLF(4c で設定から読む)。

キー(4a の分。表は `win/src/commands.rs`): 新規 Ctrl+N、閉じる Ctrl+W、取り消し Ctrl+Z、やり直し Ctrl+Y / Ctrl+Shift+Z、
切り取り・コピー・貼り付け・すべて選択 Ctrl+X/C/V/A、折り返し Alt+Z、文字サイズ Ctrl++ / Ctrl+- / Ctrl+0 / Ctrl+ホイール。
矢印、Ctrl+左右(単語)、Home/End、Ctrl+Home/End、PageUp/Down(Shift で選択を伸ばす)、Back、Delete、Enter、Tab。

ベンチ(VM、137MB・40 万行、1 行平均 340 バイト、日本語まじり): 開く 0.31 s、折り返しの全体の計測 0.25 s(140 万行)。
`EndDraw` までの時間は 1 ページ送り 7.7 ms、入力 6.8 ms(p95 10〜12 ms)。`EndDraw` を含めると 1 フレーム 60 ms 前後だが、
同じ時に試作も 60〜70 ms(以前は 2.7 ms)で、VM の画面が消灯していた(スクリーンショットも黒)。画面が出ている状態で 4i で測り直す。
終了時のアクセス違反: スレッドローカルに置いた COM オブジェクトがプロセス終了中(D2D/DirectWrite の解放後)に解放されていた。
メッセージループの後で明示的に解放して直した。

### 4b の結果(2026-12-04)

IME(IMM32)の処理を `win/src/ime.rs` にまとめた。

- `WM_IME_COMPOSITION` は結果(確定)を先に、続けて未確定文字列を扱う。`GCS_CURSORPOS` / `GCS_COMPATTR` だけの通知は文字列を
  変えずにカーソルと文節だけ更新し、フラグなし(取り消し)と結果だけの通知で未確定文字列を消す。
- 選択がある状態で変換を始めると、選択の削除を先に別の取り消し単位として行う(Mac と同じ)。
- 未確定文字列を含む行の折り返し行数を `RowIndex` にも反映する(`EditorLayout::set_overlay` が数え直す)。総行数、後続行の位置、
  スクロールバー、キャレットが表示と一致する。
- クリックは確定(`CPS_COMPLETE`)してからヒットテストする。IME が確定しなければ取り消す(`CPS_CANCEL`)。表示上の位置から
  文書の位置へは未確定文字列の分を差し引いて戻す(文字の途中に入らない)。
- 注目文節の背景は文字の前に、文節の下線は後に描く。候補窓・`IMR_QUERYCHARPOSITION` の位置は、キャレットが画面外のとき
  見えている範囲の端に寄せる。
- アプリ内の自動テストに変換の流れ(開始、部分更新、クリック位置、確定、取り消し単位、折り返し)を加えた(計 49 項目)。
  実際の IME とキー入力での確認(`SendInput`)は VM の画面が消灯していたため 4i に回す。

### 4d の結果(2026-12-04)

- 編集コマンド(`win/src/edit.rs`)は `editor` の計画(`EditPlan`)を適用するだけにした。メニューは編集の下に「選択」「行」「変換」の
  サブメニュー(コマンド表の `SUBMENUS` / `SEPARATED`)。キー: 行を選択 Ctrl+L、次の一致を選択に追加 Ctrl+D、インデント Ctrl+]、
  インデント解除 Ctrl+[、コメントの切り替え Ctrl+/、行を複製 Ctrl+Shift+D、行を削除 Ctrl+Shift+K、行を上へ・下へ Alt+↑↓、
  大文字に Ctrl+Shift+U、小文字に Ctrl+U(Visual Studio と同じ)、矩形選択 Alt+Shift+矢印。
- Enter は自動インデント、Tab / Shift+Tab は複数行の選択でインデント、Backspace はソフトタブの削除、Ctrl+Backspace / Delete は
  単語単位、Esc は 矩形 → 余分なカーソル → 選択 の順に解除。矩形がある間の入力・削除・Tab・貼り付けは各行に行う。
- クリップボード: 選択なしのコピー・切り取りは行単位、矩形は矩形として。印は Visual Studio と同じ登録形式
  (`MSDEVLineSelect`、`MSDEVColumnSelect`)で、行単位の貼り付けはキャレットの行の上に入る。複数カーソルへの分配も Mac と同じ。
- マウス(`win/src/mouse.rs`): クリック、Shift+クリック、ダブルクリック(単語)・トリプルクリック(行)とその単位でのドラッグ、
  行番号の部分のクリック・ドラッグ(行選択)、Ctrl+クリック(カーソルを追加)、Alt+ドラッグ(矩形)、ウィンドウの外へのドラッグで
  自動スクロール(40 ms ごと、Mac と同じ速さ)。
- 4a のレビューの残り: 横方向の位置を f64 で持ち、描画するときだけ画面内の座標を f32 にする(1GB の 1 行)。横スクロールバーは
  32bit に収まるよう縮尺する。横スクロールは最も長い行の幅までに制限し、描画で長い行が見つかったら範囲を広げる。
  選択の描画は見えている範囲の位置から歩く(長い 1 行の全選択で毎回行頭から歩かない)。折り返し幅が変わっても先頭に見えていた
  文字の位置を保ち、文書の末尾を越えたスクロール位置は描画前に直す。
- 自動テストは 77 項目(編集コマンド、自動インデント、複数カーソル、矩形、行単位のコピーと貼り付け、マウスのクリックの種類)。
- 4d のレビューで直したもの: 矩形への貼り付けで消した部分のレイアウトの作り直し、Ctrl+ドラッグで重なった選択の統合、
  ドラッグ中の編集でドラッグを終える、取り消し・やり直しで矩形を解除、メニューの削除を矩形に対応、普通の文字列を矩形へ貼ると
  各行に入る、自動スクロールのタイマーを張り直さない、Shift+行番号ドラッグの起点、入力でカーソルの順序(主カーソル)を保つ、
  横スクロールを幅に合わせて戻す、クリップボードの文字列と印を 1 回で読む、修飾キー付きのクリックは連続クリックに数えない。
- レビューで後に回したもの: 変換中の矩形(確定は先頭のカーソルだけに入る)、4MB 超の折り返しの計測中に幅を変えたときの
  先頭位置(計測が進むと少しずれる)、行の外まで広がる矩形の描画とスクロール(4g)、Visual Studio の行コピーのもう一つの印
  (`VisualStudioEditorOperationsLineCutCopyClipboardTag`)、記号キーのショートカットは US / JIS 配列の仮想キー前提(ドイツ語配列
  などは 4i で検討)。
- 残り: コメントの切り替えは言語(構文定義)が要るので 4g でつなぐ。テキストのドラッグ & ドロップ(OLE)は 4i で。
  右から左に書く文字列の描画とヒットテストのずれ(4a のレビュー 12)は対象外のまま(試作の決定どおり)。

### 4c の結果(2026-12-04、Neon)

- ファイル(`win/src/file.rs`): 開く・保存・別名で保存(文字コード、改行、BOM を選ぶ)、最近使ったファイル(Mac と同じ
  `editor::recent`)、元に戻す(保存した状態に)、複製、文字コードを指定して開き直す、エクスプローラーで表示、ドロップされた
  ファイル、未保存の確認と読み込みの警告。新しい文書の改行は CRLF。
- 読み込みは別スレッドで行い、結果を返す前にウィンドウが閉じていたら捨てる。2 つ目の起動は `WM_COPYDATA`
  (`SendMessageTimeoutW`)でファイルを既存のプロセスに渡し、受け取った側は `WM_APP_OPEN_PATHS` を投げ直して開く。
- 状態表示(`win/src/statusbar.rs`): 位置、文字コード、改行、BOM。全項目の状態表示は 4g で。
- 設定(`win/src/settings.rs`): `settings.json` から色のテーマ(Mac と同じ JSON)、タブ幅、ソフトタブ、自動インデントを読む。
  編集コマンドのタブ幅・ソフトタブ・自動インデントは取り込み時にこの設定へつないだ。設定の画面と変更の監視は 4h。
- 確認のダイアログはまだ `MessageBoxW`(ComCtl v6 のマニフェストを入れていないため TaskDialog は使わない)。
- 自動テストは 4d と合わせて 376 項目、全通過。
- レビュー(GPT-6.2-Sol)を受けて直した点(2026-12-05、Neon): 読み込み中の保存を止める、読み込みの間に文書が変わったら結果を捨てる、
  同じファイル(読み込み中を含む。大文字小文字・`\\?\`・`/` の違いを吸収)は既存のウィンドウを前面に出す、内容のある複製は
  最初の保存まで変更ありにする、「元に戻す」は最後に読み書きした文字コードと BOM で読み直す、単一インスタンスのミューテックスを
  正しく所有・解放する、受け渡しはプロセスに 1 つのメッセージ専用ウィンドウ(`HWND_MESSAGE`)が受け、最後のウィンドウを閉じても
  受け取り済みの要求を処理してから終わる、`WM_COPYDATA` は長さ付きの UTF-16 で厳しく検査する(相対パスは拒否)、パスの `\\?\` は
  中では保ち表示でだけ外す、コマンドラインのパスは起動した場所を基準に絶対パスにする、読み直しの失敗でパスを失わない。
  保存前にディスク上の変更を調べる処理は未対応(PR 全体のレビューの後に対応)。

### 4f の結果(2026-12-05、Neon)

- Grep ウィンドウ(`win/src/grep.rs`、アプリで 1 つ、検索メニューの Grep Ctrl+Shift+F): 検索語、フォルダー(参照はフォルダー選択の
  `IFileOpenDialog`)、ファイルパターン、除外、文字コード(自動判別と各文字コード)、正規表現・大文字小文字・単語単位・サブフォルダー・
  隠しファイル。検索は裏のスレッドで `core::grep` を動かし、ファイル単位で結果を受け取る。新しい検索・閉じる・終了で中止する。
- 結果は仮想 ListView(`LVS_OWNERDATA`)にファイルの見出し行と該当行を並べ、`NM_CUSTOMDRAW` で一致部分を強調する。見出し行は折りたためる。
  ダブルクリックか Enter で、開いているウィンドウを前面に出すか読み込んでから該当の範囲を選択する。
- 呼び出したときの文書のフォルダーと選択語(1 行以内)を引き継ぎ、条件は `%APPDATA%\LightWrite\grep.json` に保存する
  (Mac の UserDefaults の grep.* と同じ項目)。保存形式と表示の整形は `editor/src/grep.rs`(Mac でもテスト)。
- ボタンはクラシックの描画のまま(ComCtl v6 のマニフェストは 4i で検討)。自動テストは 4g と合わせて 477 項目。
- レビュー(GPT-6.2-Sol)を受けて直した点(2026-12-05): ジャンクション越しの検索で表示用の相対パスを文字の途中で切って落ちる
  (検索と表示で同じ根を使い、切る位置は文字の境界を確かめる)、大文字小文字を区別するフォルダーの `Foo.txt` と `foo.txt` を
  同じファイルとみなす(開いているかどうかはファイルの識別子(ボリュームとファイル番号)で比べる)、起こす `PostMessageW` が
  失敗すると結果が残る(検索中は UI のタイマーでも取り出す。続きはタイマーで取り出し、入力と描画を先に通す)、別の読み込みに
  置き換わった後に古い移動先を使う(移動は読み込みの要求番号に結び付ける)、並べ替えと折りたたみで選択行が別の結果を指す
  (行の結果(ファイルと行)で選択とフォーカスを付け直す)、文書が変わっていると別の文字列を選ぶ(一致した文字列を確かめ、
  ずれていれば同じ行で最も近い位置を選び、無ければ行頭へ移ってステータスバーに出す)、プレビュー(2,000 バイト)より後ろの一致を
  選べない(一致の長さを `GrepHit::match_len` で持つ)、長い行の多数の一致を描画のたびに全部たどる(表示する範囲で止める)、
  読み込みが終わったときに利用者が移った後でもフォーカスを奪う(そのウィンドウが前面のときだけ)、`LVN_GETDISPINFOW` で
  サロゲートの片割れを書く・初期化されていない領域をスライスにする、子ウィンドウを作れなかったときにフォントやブラシが残る、
  `grep.json` の書き込みの途中で失敗すると条件が消える(一時ファイルに書いて置き換える)。
  直さないもの: Grep の文字コードを文書の読み込みに引き継ぐこと(移動先の確認とずれの補正で代える)、止めた検索のスレッドの
  終了を待つこと(スレッドは COM もウィンドウも使わない)。

### 4g の結果(2026-12-05)

- 構文の色(`win/src/decor.rs`): 文書の言語(読み込み時に判定、表示 → シンタックス、ステータスバーで変更)で `SyntaxHighlighter` を作り、
  各行の開始状態をタイマーで少しずつ(8 ms ずつ)計算する。色はテーマのトークン色を DirectWrite の描画効果(ブラシ)として範囲に付け、
  文字送りの描画(`render.rs`)がその色で描く。64MB 超の文書では付けない。コメントの切り替えは言語の `commentPrefix` を使う。
- 表示の設定: 行番号、カーソル行の強調(空の選択のある行すべて)、不可視文字(タブ・空白・全角空白・改行 ↵・[EOF])、ページガイド、
  キャレットの太さ、キャレットの点滅(システムの点滅間隔、フォーカスがないときは消す)、選択色(フォーカスがないときは非アクティブ色)。
  表示メニューの切り替え(折り返し、行番号、ルーラー、不可視文字、ステータスバー、ミニマップ、シンタックス、テーマ)は
  `settings::update` で settings.json に書き、全ウィンドウに反映する(Mac の `SettingsStore.update` と同じ)。
- ルーラーとミニマップ(`win/src/overview.rs`): エディタのウィンドウ自身が上端の帯と右端の列に描く。ルーラーは半角 1 文字単位の目盛りと
  10 ごとの数字、キャレットの桁。ミニマップは行ごとの文字の並びを構文の色で描き、見えている範囲の枠をドラッグ・クリックしてスクロールする。
- ステータスバー: 言語とインデントを足し、言語・インデント(スペース、幅 2/3/4/8 は言語ごとの設定に書く)・文字コード(BOM、開き直し)・
  改行をクリックでメニューから変える。表せない文字がある文字コードへの変更は確認する。位置のクリック(指定行へ移動)は 4e でつなぐ。
- 矩形選択は桁で塗り、短い行の行末より右も塗る。空の矩形は各行にキャレットを描く。
- 自動テストの間は `%APPDATA%` を一時フォルダーに向ける(設定や最近使った項目を書き換えないため)。自動テストは 424 項目。
- 4c のレビューのうち直したもの: マウスや矩形での選択でステータスバーを更新、矩形の大きさを表示、読み込みで古い矩形とドラッグを解除。
- Mac 版との違い: Mac は不可視文字の設定が既定値と同じときタブなどの印を描かない(`settings.invisibles != InvisibleSettings()` の判定)。
  Windows はどれかが有効なら描く。
- 残り: 矩形が最も長い行より右にあるときの横スクロールの範囲(4i で対応済み)。

### 4i の結果(途中、2026-12-05)

- エクスプローラー連携(`win/src/shell.rs`): `lightwrite.exe --register` が `HKCU\Software\Classes` に書く(管理者権限なし)。
  「プログラムから開く」(`Applications\lightwrite.exe` と `*\OpenWithList`)、ファイルの右クリック「LightWriteで開く」
  (`*\shell\LightWrite.Open`、15 件の制限を外す `MultiSelectModel=Player`)、フォルダーとフォルダーの背景の「LightWriteでGrep」
  (`--grep "%1"` / `"%V"`)。`--unregister` は自分の書いたキーだけを消す。どちらも結果をメッセージで出す(`--quiet` で出さない)。
  Windows 11 では「その他のオプションを確認」の中に出る(新しいメニューに出すにはパッケージ化した `IExplorerCommand` が要る)。
  実行ファイルを動かしたら登録し直す。自動テストは専用のキーの下で登録と解除を往復する。
- マニフェスト(`win/res/lightwrite.manifest`、`build.rs` がリンカーに渡す): コモンコントロール 6、モニターごとの DPI(V2)、
  長いパス、`asInvoker`。アイコンは Mac の `AppIcon.icns` から作った `win/res/lightwrite.ico`(`scripts/make-windows-icon.sh`)を、
  `build.rs` が .res に組んでリンクする(リソースコンパイラーは使わない)。ウィンドウとエクスプローラーに出る。
- 配布: `scripts/package-windows.ps1` が `build\LightWrite-<version>-windows-arm64.zip` と `-x64.zip` を作る(実行ファイルと README.txt)。
  C ランタイムは静的にリンクする(Visual C++ 再頒布可能パッケージが要らない。依存はシステムの DLL だけ)。
  VM の Rust は MSI 版(rustup なし)なので、`C:\lw\rust-1.93` に複製して x64 の rust-std(1.93.0、公式配布物、SHA-256 を確認)を足し、
  その `bin` を PATH の先頭にして両方を作る(2026-12-05)。x64 版も ARM64 の VM のエミュレーションで自動テストが全部通る。
- テキストのドラッグ & ドロップ(`win/src/dnd.rs`、OLE): 選択範囲を押してドラッグすると移動(Ctrl でコピー)。同じ文書の中の移動は
  1 回の編集(1 回で取り消せる)。ほかのウィンドウやほかのアプリへも渡せ、移動なら元から消す(その間に文書が変わっていたら消さない)。
  ほかのアプリからのテキストのドロップは、落とした位置に入れて選択する。ドラッグ中は落とす位置にキャレットを出し、上端・下端で
  スクロールする。ファイルのドロップは開く。選択の上を押してそのまま離すとそこにキャレットを置く。`OleInitialize` にした。
- 矩形が最も長い行より右にあるときも、横スクロールの範囲を矩形の右端まで広げ、動く角が見えるようにスクロールする。
- `--grep <フォルダー>`: Grep ウィンドウだけを開く(エクスプローラーの「LightWriteでGrep」)。動いているプロセスがあれば
  そちらに渡す(`WM_COPYDATA` の種類を分けた)。Grep ウィンドウだけが開いているときもプロセスは終わらず、閉じると終わる。
  VM で、起動中の別プロセスへの受け渡し、単独での起動と終了、`--register` / `--unregister` の往復(実際の HKCU)を確かめた。
- 自動テストは 634 項目(4c・4f のレビューの修正を含む)。
- レビュー(GPT-6.2-Sol)を受けて直した点(2026-12-05): NUL を含む選択を移動すると `CF_UNICODETEXT` で NUL の後ろが落ちて元から
  全部消える(NUL を含むときはコピーだけにし、自分へのドロップは元の文字列を使う)、ドラッグの間に元の文書が読み直されると古い位置を
  消す(文書の世代を確かめて断る)、変換中の IME の確定がドロップした文字列を置き換える(ドロップの前に確定する)、受け渡しに
  失敗した 2 つ目のプロセスも同じ名前の受け口を出す(受け口はミューテックスを持つプロセスだけ。待ち時間を 10 秒に)、
  別名で保存のダイアログの間に別のファイルが読み込まれると、それを保存する(読み込みの要求番号で確かめて取りやめる)、
  Grep の移動先の補正が長い行で 2 乗の時間がかかる(1 回の走査で、重なる一致も含めて最も近い位置)、開いているかの判定で
  関係のないネットワーク上のファイルまで調べて止まる(名前が同じものだけ調べる)、識別子が片方だけあるときに大文字小文字を
  畳んだ比較で別のファイルとみなす・ReFS で 64 ビットの番号が重なる(128 ビットの `FileIdInfo`、片方だけなら別のファイル)、
  読み込み完了の `PostMessageW` が失敗すると保存できないまま(読み込みの間はタイマーでも取り出す)、プレビューより後ろの一致を
  確かめられない(一致した文字列を 1,024 バイトまで `GrepHit::match_text` に持つ。途中までなら補正しない)、`--grep` の
  `\\?\Volume{GUID}\` を表示用に外して失う、背景の「LightWriteでGrep」でドライブの直下が `C:"` になる、終了で Grep が残る、
  登録の解除で同じ名前のほかのアプリの登録を消す・改名前の登録が残る(登録した名前を `Software\LightWrite` に覚え、
  `FriendlyAppName` で自分のものか確かめる)、配布の `CARGO_ENCODED_RUSTFLAGS` で C ランタイムが動的になる(外して、できた
  実行ファイルを確かめる)、パスの `[` `]` をワイルドカードとみなす(`-LiteralPath`)。自動テストは 647 項目。

### 4e の結果(2026-12-05、Neon)

- 検索・置換バー(`win/src/findbar.rs`、検索の処理は `editor/src/find.rs`): エディタの上端に出す。検索(Ctrl+F)と置換(Ctrl+H)、
  次へ・前へ(F3 / Shift+F3、Enter / Shift+Enter)、1 件置換(置換欄で Enter)、すべて置換(1 回で取り消せる)、正規表現・大文字小文字・
  単語単位、件数の表示、正規表現の誤りは赤字。入力から 250 ms 後に検索し直す。Esc で閉じてエディタに戻る。Mac の `FindBar.swift` に合わせた。
- 指定行へ移動(Ctrl+G、ステータスバーの位置のクリック): フレームを持ち主にした小さなポップアップ(モーダルのループを使わない)。
- アクセラレーターは `IsDialogMessageW` より先に通し、バーの中でも Ctrl+F などが効く。IME の変換中のキーは素通しする。
- 自動テストは 743 項目(4i のレビューの修正と合わせて)。
- レビュー(GPT-6.2-Sol)を受けて直した点(2026-12-05、Neon): すべて置換の後に文字の途中のキャレットで入力すると落ちる(文字の境界に寄せる)、
  検索語を変えた直後の次へで前の検索語の結果を使う(一致の控えと裏の検索を文書の世代と検索条件に結び付ける)、すべて置換の間に変えた
  検索語の結果が消える(検索し直す)、空の一致と同じ位置の一致を 1 件置換できない(選択とちょうど同じ一致を探す
  `Matcher::find_exact`)、大きな文書の次へ・前へで UI が止まる(256 KiB を超えたら裏で、4 MiB ごとに中止を確かめる)、一致の多い
  長い行の描画が重い(見えている範囲の一致を二分探索で)、狭いウィンドウでボタンが重なる(入らないものを隠す)、指定行へ移動の
  ボタンの下が欠ける、作成の失敗で残るもの、何も変わらないすべて置換を変更として記録する、置換欄の Shift+Enter(Mac と同じく置換)、
  検索メニューに「すべて置換」。自動テストは 931 項目(4h のレビューの修正と合わせて)。

### 4h の結果(2026-12-05、Neon)

- 設定のウィンドウ(`win/src/prefs.rs`、アプリで 1 つ、ファイル → 設定 Ctrl+,): 外観・エディタ・ファイル・詳細の 4 つのタブ
  (`SysTabControl32`)。項目は Mac の `SettingsView.swift` と同じ(タブで開く・スクロールバーを常に表示は除く)。日本語フォントは
  Windows だけの項目(`japaneseFontName`。Mac は知らないキーを読み飛ばす)。変更はその場で `settings.json` に書き、全ウィンドウに反映する。
- `%APPDATA%\LightWrite` を裏のスレッド(`FindFirstChangeNotificationW`、下のフォルダーも)で監視し、`settings.json`・`themes`・
  `syntaxes` が外で変わったら読み直す。壊れた JSON では今の設定のまま(書きかけに備えて 100 ms 後に 1 回だけ読み直す)。
- ユーザーのテーマ(`themes\*.json`、同じ名前は組み込みを上書き)と構文定義(`syntaxes\*.json`)。「サンプルテーマを作成」は Mac と
  同じ内容。言語ごとの上書き(タブ幅・ソフトタブ・折り返し)。合字(DirectWrite は既定で合字を使うので、切のときは
  `liga`・`clig`・`dlig`・`calt` を止める)と最終行より下までのスクロール(Mac と同じく最終行が上から 3 行目まで)。
- レビュー(GPT-6.2-Sol)を受けて直した点(2026-12-05): ファイルの大きすぎるタブ幅でインデントすると落ちる(1〜16 に収める)、
  テーマと構文定義のフォルダーを監視していない、外で保存した直後に設定を変えると外の変更を上書きする(書く前にディスクの内容を
  取り込む)、監視を始める前の保存を取りこぼす(始めたときに 1 回読み直す)、Tab で通るだけで 12.5 のフォントサイズが 13 になる、
  通知の `PostMessageW` の失敗で以後の通知が止まる・書き込みが続くと終了で待たされる、知らないキーを保存で消す(残す)、
  子ウィンドウの作成の失敗で残るもの、開くたびにフォントを全部調べる(1 回だけ)。
  直さないもの: 言語を変えたときに言語ごとの折り返しを使わない(Mac も同じ)、高 DPI の小さな画面で下が切れる(スクロールは付けない)、
  外観のテーマのプレビュー、Mac 版が `japaneseFontName` を保存で消すこと(Mac 版は変えない)。自動テストは 876 項目。

### 検証

- `editor`: Mac で `cargo test`(Mac 版の挙動を期待値にする)。
- `win`: VM(Parallels、Windows 11 ARM64)でビルドする。4a から次の 2 種類を回す。
  - アプリ内の自動テスト(`LIGHTWRITE_SELFTEST=1`): 関数を直接呼び、本文・選択・取り消し・保存したバイトを判定してログと終了コードで
    返す(Mac の `SelfTest.swift` のシナリオを移す)。
  - 端から端までの確認: `SendInput` で実際のキー経路、IME(実キー入力)、DPI の変更、変換中のクリック・スクロール・ショートカット、
    `D2DERR_RECREATE_TARGET` からの復帰(強制)、処理中に閉じる、保存の失敗、日本語のパスと `MAX_PATH` 超え、
    `--register` / `--unregister` の往復。画面は `prlctl capture`。
- ベンチ: 100MB / 1GB の初回表示(冷えた状態と温まった状態)、10MB の 1 行、CRLF、入力 → 描画の p95、スクロール 1 フレーム、
  折り返しの計測中の打鍵、ピークメモリ(`GetProcessMemoryInfo`)、一時ディスク、GDI / USER ハンドル数(`GetGuiResources`、
  漏れの検出)。`EndDraw` までの時間と画面に出るまでの時間は分けて記録する。Mac 版の表と並べる。
- 最後に人の手で一通り使う確認(日本語入力、ファイルの往復、Grep)と、x64 実機での描画品質の確認。

## 段階 5: 見た目(2026-12-06〜)

### 目標と方針

段階 4 の Windows 版は機能はそろったが、エディタ本体(Direct2D)の周りが Win32 の標準コントロールを並べただけで古く見え、
ダークモードではメニュー・ボタン・スクロールバー・設定が白いまま、Grep のチェックボックスの文字が読めなかった。
軽さ(exe 1 本、ランタイムなし、起動とメモリ)を保ったまま、Windows 11 らしい見た目にする。

Gemini 4 Neon、GPT-6.2-Sol、GPT-6.2-Astra に選択肢を評価してもらい、次のように決めた。

- 採用: 混合。見た目を決める部分(検索バーの枠やアイコン、ステータスバー)は Direct2D で描き、文字入力(EDIT)・大量の一覧
  (仮想 ListView)・右クリックメニュー・ファイルダイアログは標準のまま使う(IME・キー操作・読み上げを作り直さない)。
  ボタンやチェックボックスも、まず標準のコントロールのまま描き方だけ変える(フォーカス・Tab 移動・読み上げの名前が残る)。
- 不採用: WinUI 3(exe 1 本で配れない、展開 70 MB 超、メモリ +50〜100 MB)、WebView2(メモリ +80〜200 MB、複数プロセス)、
  XAML Islands(素の外観は Windows 10 世代、Rust から使う手間)、Slint・gpui などの Rust GUI(Direct2D のエディタ・IMM32 と
  同じウィンドウに同居させにくい)、入力欄まで Direct2D で自作(IME・読み上げ・絵文字パネルを作り直すことになる)。
- 決まり:
  - ダークモードの非公開 API(uxtheme の序数 133 / 135 / 136 / 104)は `win/src/darkmode.rs` だけで扱う。序数 135 は 1809 と
    1903 で意味が違うので、ビルド番号で分ける。使えない環境とハイコントラストでは何もしない(標準の見た目)。
  - 自前で描く部品は、作ったその段で名前・状態・フォーカス順(読み上げ)を確かめる。後回しにしない。
  - 段ごとに exe の大きさ、起動から最初の表示まで、メモリ、入力 → 描画の p95 を前の版と比べる。

### 順番

| 段 | 内容 |
|---|---|
| 5a | ダークモードで崩れている部分を全部直す: メニューバー(`WM_UAHDRAWMENU*` で描く)、ポップアップメニュー、スクロールバー、ボタン、チェックボックスの文字(`NM_CUSTOMDRAW`)、入力欄、コンボ、Grep の一覧、設定ウィンドウ(タブを左の一覧に、グループ枠を見出しに) |
| 5b | 検索バーを作り直す: Direct2D の角丸の枠の中に枠なしの EDIT、アイコンのボタン(Segoe Fluent Icons、Windows 10 は Segoe MDL2 Assets)、件数を欄の中に。日本語 IME の確定で置換が走らない、変換の取り消しでバーが閉じないことを確かめる |
| 5c | タイトルバーとメニューバーを 1 段に(VS Code と同じ形): アイコン・メニュー・タイトル・最小化 / 最大化 / 閉じるを自前で描く。スナップレイアウト、Alt / F10 / Alt+文字は残す |
| 5d | 設定と Grep の配置(見出しと余白、結果がないときの案内)、`TaskDialog` |
| 5e | エディタのスクロールバーを自前で描く(細い角丸のつまみ。「スクロールバーを常に表示」を切ると文字に重ねて、スクロールしたときだけ出す) |
| 5f | タイトルバーの Mica(Windows 11 22621 以降、見えている余白だけ)、AccessKit で自前部品(タイトルバーのメニュー、スクロールバー、ステータス バー)の読み上げ |

### 5a の結果(2026-12-06、Grep と設定は Neon)

- `win/src/darkmode.rs`: 非公開 API の解決(`RtlGetNtVersionNumbers` でビルド番号を見る)、アプリ全体の外観
  (`SetPreferredAppMode` の ForceDark / ForceLight、1809 は `AllowDarkModeForApp`)、コントロールごとのテーマ
  (`DarkMode_Explorer` / `DarkMode_CFD` / `DarkMode_ItemsView`)、チェックボックスとラジオボタンの描画、メニューバーの描画。
  外観はエディタのテーマ(`ThemeColors::is_dark`)に合わせる。
- 適用: メニューバー、ポップアップメニュー、エディタのスクロールバー、検索バー、指定行へ移動(説明文を 2 行に分けた)、
  Grep(一覧の外枠はダークのとき親が 1px で描く)、設定ウィンドウ(タブを左の一覧(自前描画の LISTBOX)に、グループ枠を
  見出しの STATIC に。Ctrl+Tab / Ctrl+Shift+Tab と上下キーで切り替え)。自動テストは 952 項目。
- 残るもの: メッセージボックス(`MessageBoxW`)とファイルダイアログはシステムの外観のまま(5c で `TaskDialog`)。

### 5b の結果(2026-12-06)

- `win/src/chrome.rs`: カスタムドローの HDC に Direct2D の DC レンダーターゲットを結び付けて描く。アイコンのボタン、オン・オフの
  ボタン、押しボタン、入力欄の枠(フォーカス中は下にアクセントの線)、ツールチップ。色はエディタのテーマから、ハイコントラストでは
  システムの色の組(面と文字、ウィンドウと文字、強調と強調の文字)だけを使う。
- 検索バー: 並びは Mac 版と同じまま、枠なしの EDIT を描いた枠の中に、前へ・次へ・閉じる・置換の表示はアイコン
  (Segoe Fluent Icons、なければ Segoe MDL2 Assets)。ボタンのウィンドウテキストは説明的な名前(読み上げとツールチップ)。
- レビュー(GPT-6.2-Sol)を受けて直した点: 序数 133 と 1809 の序数 135 の型(C++ の `bool` は 1 バイトで、`BOOL` ではない)、
  ハイコントラストで検索バーのボタンが文字の切れた標準のボタンになる・入力欄の文字が背景と同じ色になる・コントラストテーマを
  変えても配色が古いまま(`WM_SYSCOLORCHANGE` で作り直す)・Grep の選択行がフォーカスを外すと読めない、Direct2D の描画に
  失敗したときにボタンや枠が欠ける(標準の描画か GDI に戻し、ターゲットを作り直して描き直す。続けて失敗したらやめる)、
  チェックボックスのテーマ部品を描けないとオン・オフが見えない(標準の描画か `DrawFrameControl` に戻す)。

### 5c の結果(2026-12-06)

5a・5b の後も、標準のタイトルバーとその下のメニューバーの 2 段が古く見えたため、1 段にまとめた。

- `win/src/titlebar.rs`: フレームの一番上の子ウィンドウ(高さ 32 DIP)。左からアイコン、メニュー(`ファイル` `編集` `検索`
  `表示`、`(&F)` などは表示から外し、キー操作にだけ使う)、タイトル(収まれば窓の中央、収まらなければメニューの右から省略記号付き)、
  最小化 / 最大化(元に戻す)/ 閉じる(幅 46 DIP、閉じるのホバーは赤)。非アクティブの窓では文字を淡くする。
- フレーム(`frame.rs`):
  - `WM_NCCALCSIZE` で標準のキャプションを外す(左右と下の枠、影、角丸はシステムのまま)。最大化中は画面外にはみ出す枠の分だけ
    クライアントの上を下げる。
  - `WM_NCHITTEST` で場所を答える: 上端の帯(最大化していないとき)はサイズ変更、空いたところは `HTCAPTION`(ドラッグ、
    ダブルクリックで最大化、Aero Snap)、ボタンは `HTMINBUTTON` / `HTMAXBUTTON` / `HTCLOSE`(Windows 11 は最大化ボタンの上で
    スナップレイアウトを出す)、アイコンは `HTSYSMENU`。タイトルバーの子ウィンドウはメニューの上だけ自分で受け、ほかは
    `HTTRANSPARENT` でフレームに回す。
  - ボタンの押下は `WM_NCLBUTTONDOWN` / `UP` を自分で処理する(システムに渡すと古い形のボタンを描く)。ホバーは
    `WM_NCHITTEST` から取る(最大化ボタンの上では Windows 11 がスナップレイアウトのために `WM_NCMOUSEMOVE` を送らない)。
- メニュー: メニューバーは窓に付けず(`GetMenu` は空)、同じ `HMENU` を `TrackPopupMenuEx` でタイトルの下に開く。
  `WM_INITMENUPOPUP` と `WM_COMMAND` はこれまでどおりフレームに届く。開いている間はメッセージフィルターのフック
  (`WH_MSGFILTER`)で、別のタイトルにマウスが乗る・左右キーを押すと隣のメニューに移る(メニューバーと同じ動き)。
- キー: Alt か F10 だけで最初のタイトルを選ぶ(左右で移動、下・Enter で開く、Esc か Alt でエディタに戻る)。Alt+文字で
  そのメニューを開き、最初の項目を選ぶ。Alt+Space はシステムメニュー。
- 狭い窓: メニュー名がボタンの手前に収まらないときは「≡」1 つにまとめ、押すと 4 つのメニューをサブメニューにした
  ポップアップを出す(Alt+文字は「≡」の下にそのメニューを開く)。メニュー名がボタンに重なって、ボタンを押したつもりで
  メニューが開くことはない。
- ショートカット(アクセラレーター)はメニューの有効・無効を見なくなった(窓にメニューが付いていないため)。保存(読み込み中)、
  元に戻す(パスなし)、エクスプローラーで表示(パスなし)はコマンドの側で確かめていた。次を検索・前を検索・すべて置換は、
  検索語が空なら何もしないようにした(メニューでは無効だった)。
- 自動テストに 48 項目を足した(合計 1000): メニューバーがない、ニーモニック、各点のヒットテスト(フレームとタイトルバーの
  子ウィンドウの両方)、エディタがタイトルバーの下、Alt で入って Alt で戻る、最大化ボタンで最大化してクライアントの上が
  作業領域の上と一致、ボタンを押したまま外へ出て戻ってから離すと動く・外で離すと動かない、狭い窓でまとまり、どの点でも
  メニュー名がボタンに重ならない。スナップレイアウト・ホバー・メニューの移動・F10 と左右キー・「≡」は実機の画面で確かめた。
- レビュー(GPT-6.2-Sol)を受けて直した点: 狭い窓でメニュー名がボタンに重なる(上の「≡」)、ボタンを押したまま外へ出ると
  押下が消える(押している間はフレームがマウスをキャプチャし、離した位置で決める)、メニューを開いている間に Alt+文字が
  同期で届くと二重に開いてフックが漏れる(開いている間は開かない)、ハイコントラストでキー操作の選択枠が背景と同じ色
  (強調の文字色で 2px)、作成の途中で失敗するとフレームとメニューが残る、最大化中に自動で隠れるタスクバーが出せなくなる
  (その辺に 1px 残す。Chromium と同じ)。
- 残るもの: タイトルバーのメニューは UI オートメーションにメニュー項目として見えない(5f の AccessKit で対応)。それまでの
  つなぎとして、F10 / Alt で選んでいるメニュー名をタイトルバーのウィンドウ名にし、左右で変えたら名前の変更を通知する
  (ナレーターが「編集」などと読む)。開いたメニュー自体は標準のポップアップとして読まれる。自動で隠れるタスクバー・
  DPI の違う 2 枚目のモニターでの最大化は実機で確かめていない。

### 5d の結果(2026-12-06)

- Grep:
  - 入力欄(検索・フォルダー・ファイル・除外)は枠なしの EDIT を、窓が描く角丸の枠(検索バーと同じ `chrome::draw_field`。
    フォーカス中は下にアクセントの線)の中に置いた。結果の一覧も角丸の枠に入れた(ライトでも沈んだ枠を使わない)。
  - オプションのチェックボックスは文字の幅に合わせて等間隔に並べ(狭いと折り返す)、文字コード・状態・中止・検索を 1 行にまとめた。
  - Enter で押されるボタン(ふだんは検索、フォーカスのある押しボタン)はアクセント色で塗る(`chrome::Look::Primary`。文字は
    白と黒のうちコントラスト比の高い方。ハイコントラストでは強調色と強調の文字色)。ほかは検索バーと同じ角丸のボタン。
  - 入力欄は枠のどこをクリックしても入力できる(EDIT は枠より内側にあるため、窓がクリックを受けて EDIT にフォーカスを移す)。
    最小の高さは、オプションの折り返しを含めて結果の一覧が残るように、配置から求める。
  - 結果が空のときは一覧の中央に案内を出す: 検索前は「検索する文字列とフォルダーを入れて、Enter で検索します。」、検索中は
    「検索しています…」、0 件は「見つかりませんでした。」、中止は「中止しました。」。一覧のサブクラスで、一覧が自分を描いた後に
    描く(一覧自身の空の表示 `LVN_GETEMPTYMARKUP` は最初に 1 回聞くだけで、検索が終わっても変わらなかった)。
- 設定: 左の一覧は Windows 11 の設定アプリと同じく、選んだページを角丸の背景と短いアクセントの縦線で示し、キー操作の
  フォーカスは角丸の枠(点線の枠はやめた)。
- 確認: 閉じるときの保存確認、元に戻す、文字コードを指定して開き直す、変換できない文字の置き換え、文字コードの変更は
  `TaskDialog`(`win/src/dialog.rs`)にした。問いを大きく、補足をその下に、ボタンは「はい / いいえ」ではなくすることの名前
  (「保存」「保存しない」「キャンセル」など)。何かを失う確認(変更の破棄、文字の置き換え)は Enter でキャンセル(以前の
  「いいえ」と同じ。メッセージボックスに戻ったときも)。エラーも同じ形(見出しと理由)。タスクダイアログはダークにならない(Windows に
  テーマがない)ので、メッセージボックス・ファイルダイアログと同じくシステムの外観のまま。出せないときはメッセージボックスで聞く。
- 自動テストに 22 項目(合計 1022): Grep の配置(沈んだ枠がない、EDIT が枠の中、オプションが重ならず右端を越えない、
  文字コード・状態・ボタンが重ならない。最小幅でも)、空の一覧の案内、全テーマで検索ボタンの文字のコントラスト比 4 以上。
  空の一覧の案内が検索の後に変わることは実機の画面で確かめた。
- レビュー(GPT-6.2-Sol)を受けて直した点: 破棄する確認が Enter で実行される(キャンセルを既定に)、枠の内側でも EDIT の外を
  クリックすると入力できない、最小の大きさで結果の一覧が切れる、One Dark などで検索ボタンの文字のコントラストが低い
  (WCAG の相対輝度で白と黒を選ぶ)、検索後も空の一覧の案内が変わらない、フォーカスのある押しボタンが Enter で押されるのに
  検索ボタンだけ塗られている、ハイコントラストで検索ボタンの押下が見えない、Direct2D が使えないときフォーカス中の欄が分からない。
  クリップボードが開けないときの待ち(最大約 90ms)はそのまま。
- あわせて直したもの: クリップボードを開けないとき(クリップボード管理ソフトや仮想マシンの共有が直後に開いている)、
  コピーと貼り付けが黙って何もしなかった。10ms おきに 10 回まで開き直す。自動テストの「行の貼り付け」がときどき失敗していた原因。

### 5e の結果(2026-12-06)

- エディタのスクロールバーを標準のもの(`WS_VSCROLL` / `WS_HSCROLL`)から、エディタが文字と一緒に描くもの
  (`win/src/scrollbar.rs`)に替えた。矢印のボタンはなく、角丸のつまみだけ。マウスを載せるとつまみが太くなり、溝が薄く出る
  (Windows 11 のアプリと同じ)。色は背景と文字色の中間なので、どのテーマでもなじむ。
- 設定の「エディタ」に「スクロールバーを常に表示」を足した(Mac と同じ設定 `alwaysShowScrollBars`、既定はオン)。
  - オン: 右と下にバーの帯(12 DIP)をとり、文字には重ならない。帯は背景色で塗り、行番号の欄は下の帯まで続ける(右下の
    灰色の角は出ない)。折り返し中は横の帯をとらない。
  - オフ: 帯をとらず文字に重ねる。スクロールした後 1.3 秒だけ出て、最後の 0.3 秒で薄れて消える(Mac の重ねるスクロールバー)。
    右端・下端に近づけると出る。
- 溝をクリックするとその向きに 1 画面、つまみはドラッグした量に比例して動く(縦は行の途中まで滑らかに)。
- 自動テストに 20 項目(標準のスクロールバーの 1 項目と置き換え。合計 1041): 帯の幅と文字の右端、最後の行までスクロールしたときつまみが溝の端に届く、つまみ・溝・
  文字の当たり判定、溝のクリックで 1 画面、つまみのドラッグで端まで行って戻る、重ねる表示で帯がなくスクロールで出る。
  帯・重ねる表示・薄れて消えることは実機の画面で確かめた。
- レビュー(GPT-6.2-Sol)を受けて直した点: 帯に文字列をドロップすると本文に入る(帯ではドロップを受けない)、帯のうち
  溝の外(ルーラーの横)を押すとミニマップや本文が反応する(帯の中の押下はバーが受けて何もしない)、重ねるバーが
  Shift+クリック・Alt+ドラッグ(選択の延長・矩形選択)を横取りする(重ねるバーは見えているときの修飾キーなしの押下だけ
  受ける)、バーを押すと日本語の変換が確定する(バーの判定を先にし、以前の標準のバーと同じく変換はそのまま)、重ねる
  バーにマウスを置いたままにすると 50ms ごとに全体を描き直し続ける(載せている間・ドラッグ中はタイマーを止める。折り返し
  などでバーがなくなったら載せた状態を外す)、溝がつまみより短いと 1 ピクセルのドラッグで端まで飛ぶ(動かさない)。
  自動テストは 10 項目増えて合計 1051。
- 残るもの: 標準のスクロールバーがなくなったので、UI オートメーションにスクロールバーが見えない(5f の AccessKit で
  スクロールの位置を出す)。

### 5f の結果(2026-12-06)

- Mica(`win/src/backdrop.rs`): Windows 11 22H2(22621)以降で、ハイコントラストでなければ、タイトルバーの何も描いていない
  ところにシステムの背景素材(デスクトップの色がうっすら透ける)を出す。本文から下はテーマの色のまま(メモ帳と同じ分け方)。
  - フレームのクライアント領域をタイトルバーの高さだけ枠に広げ(`DwmExtendFrameIntoClientArea`)、
    `DWMWA_SYSTEMBACKDROP_TYPE` を `DWMSBT_MAINWINDOW` にする。タイトルバーはバッファ付き描画(32 ビットの DIB)に
    アルファ付きの Direct2D で描き、背景は透明のまま残す。文字はグレースケールのアンチエイリアス(ClearType は不透明な
    背景が要る)。文字とホバーの色は Windows 11 が背景素材の上で使う黒 / 白とその薄い重ね。
  - 枠を広げると、Windows がその中に自分の最小化・最大化・閉じるボタンを描く(自前のボタンの下に重なって見えた)。
    Microsoft の文書どおり、Mica の間はボタンを Windows のものにした: フレームはまず `DwmDefWindowProc` に聞き、
    ボタンの当たり判定・ホバー・押下・スナップレイアウト・ツールチップは Windows がする。タイトルバーはボタンを描かない。
    ただし最大化中は `DwmDefWindowProc` がボタンの当たり判定を返さない(描画はされる)ので、その間だけタイトルバーが
    `DWMWA_CAPTION_BUTTON_BOUNDS` の位置で当たり判定・押下・ホバーを受け持つ(`titlebar::owns_buttons`)。
  - Windows 10、22H2 より前、ハイコントラスト、DWM が断ったときは、これまでどおりテーマの色で自前のボタンを描く。
    ハイコントラストの切り替えで行き来する。非アクティブのときは Windows が背景素材を単色にし、文字は薄くする。
- AccessKit(`win/src/access.rs`、accesskit 0.25 / accesskit_windows 0.35。`windows` 0.62 は本体と同じ版を共有する):
  自前で描いている 3 つの窓が `WM_GETOBJECT` に UI オートメーションの木を返す。標準のコントロール(入力欄・一覧・ボタン)は
  これまでどおりシステムのもの。
  - タイトルバー: ウィンドウ名、メニュー バーとメニュー名(展開で開く、閉じる)、最小化・最大化(最大化中は「元に戻す」)・
    閉じるのボタン。Alt / F10 のキー操作では選んでいるメニュー名にフォーカスが移る(5c のつなぎ、ウィンドウ名を変えて
    通知するやり方はやめた)。
  - エディタ: スクロールバー(縦は行、横は DIP の位置と範囲)。AccessKit はスクロールバーを読み取り専用で出すので、支援技術
    から位置は読めるが動かせない(UI オートメーションのスクロールのパターンもない)。本文の文字はまだ出していない。
  - ステータス バー: 位置・言語・インデント・文字コード・改行をボタン(押すとクリックと同じメニューや「行へ移動」)、
    選択の行数を文字、読み込み中や警告を丁寧な(polite)ライブ リージョンとして出す(出たときに読み上げられる)。
  - 支援技術からの操作は別のスレッドで来ることがあるので、いったん溜めて窓に投げ、窓のスレッドで行う。木は画面に描いた後に
    作り直し、何も聞かれていない間は作らない。
- 確認: UI オートメーションのクライアント(PowerShell の `System.Windows.Automation`)で、木(名前・種類・位置・パターン)、
  「編集」の展開で開いて Esc で閉じる、F10 で「ファイル」、右で「編集」にフォーカス、ステータス バーの「UTF-8」を押して
  メニューが開くことを確かめた。自動テストに 19 項目(合計 1070): Mica が使えるところで使っている、Mica の間の Windows の
  ボタンの当たり判定、木の名前と種類、キー操作のフォーカス、スクロールバーの値と範囲、ステータス バーのボタン。
- レビュー(GPT-6.2-Sol)を受けて直した点: F10 のまま窓を狭めてメニュー名が「≡」に畳まれると、木にないメニュー名に
  フォーカスが残ってプログラムが止まる(畳む・広げるときに選択を見えている項目へ移し、木を作るときもフォーカスが木に
  なければ根にする)、ステータス バーのボタンの番号が並びの位置で決まり、幅が変わると別の項目を押し得る(項目ごとに固定の
  番号、押すときに見えていることを確かめる)、エディタへのフォーカスの要求を受けていない、溜めた操作が窓の破棄後に残り
  同じハンドルの別の窓で行われ得る(エディタでフォーカスを受ける、溜める先を窓ごとにして破棄で捨てる)、メニューの
  モーダル ループの間に後の操作が止まり、遅れた「閉じる」が別のメニューを閉じ得る(1 通に 1 つずつ取り出し、開閉は
  そのときに開いているメニューと照らす)、Mica 用の描画に失敗するとメニュー名が消える(不透明な描画でやり直す)、
  Mica の間のボタンの位置を自前の幅で出していた(DWM の `DWMWA_CAPTION_BUTTON_BOUNDS` を使う)、DWM の設定が途中で
  失敗したときに片方だけ残る(両方を戻す)、窓の破棄を UI オートメーションに伝えていない(`WM_DESTROY` で
  `UiaReturnRawElementProvider` に知らせる)。
- 画面での確認で見つけて直した点: 支援技術がメニュー名を展開すると、エディタのフォーカスがタイトルバーに移ったまま
  戻らない。クライアントは展開の前にメニュー名へのフォーカスを求め、UI オートメーションはそのたびに(展開の前とは
  限らず、メニューが開いている間のこともある)タイトルバーの窓へ Windows のフォーカスを移す。タイトルバーがフォーカスを
  持つのはキー操作のメニュー モードの間だけ、という決まりにした: フォーカスを受けるとそのモードに入り(元の窓を覚える)、
  メニュー名へのフォーカスの要求はその名前を選ぶ。展開・Esc・F10 で抜けるとエディタに戻る。自動テストは 1080 項目。
- 重さ(5e と比べて): exe 4.30 MB → 4.74 MB(+0.44 MB)、起動から最初の表示まで 72〜114 ms → 93〜94 ms(ばらつきの範囲)、
  プライベートメモリ 18.5 MB → 19.3 MB。起動時に UIAutomationCore.dll を読み込む(AccessKit が UI オートメーションを
  先に始めておく必要がある)。

## PR 全体のレビュー(2026-12-06)

段階ごとのレビューの後、PR #1 全体を GPT-6.2-Sol に見てもらった(段階をまたぐ不具合、Mac への影響、マージできる状態か、
データを失う・落ちる・セキュリティ)。直した点:

- 別のウィンドウで開いているファイルに「名前を付けて保存」すると、両方のウィンドウが同じパスを持ち、古いほうの Ctrl+S が
  黙って上書きする。開くときと同じ判定で、ほかのウィンドウで開いている(読み込み中を含む)ファイルへの保存は断る。
- `scripts/bundle.sh` が Rust コアを作らず、新しく取得した状態では Mac 版のリンクに失敗する(Rust だけ直したときは古いコアが
  入る)。先に `scripts/build-core.sh` を呼ぶ。
- 日本語の変換中にタイトルバーの × や支援技術から閉じると、未確定の文字が文書に入らないまま変更の有無を見るので、保存の
  確認なしに捨てる。閉じる確認と保存の前に変換を確定する。
- 設定ファイルの書き換えで折り返し幅が変わっても(スクロールバーの帯、フォント)、変換の候補窓を動かさない。動かす。
- 非表示にしたステータス バーの項目を、支援技術が持っていた要素から押せる。見えているときだけ受ける。
- `--unregister` が `HKCU\Software\LightWrite` を中身ごと消す。登録した名前の値だけを消し、ほかに何もなければキーも消す。
- README に Windows 版の説明がない。ビルド・登録・自動テストと、この文書への案内を足した。

修正の確認(同じく Sol)を受けてさらに直した点:

- 「名前を付けて保存」の判定をすり抜ける経路: 変換できない文字の確認が出ている間に、そのファイルがほかのウィンドウで開かれる
  (確認の後、書く直前にもう一度見る)。
- 別の名前のリンク(シンボリック リンク、ハード リンク)で開いているファイルへの「名前を付けて保存」は、同じファイルとは
  見分けない。開くときも同じで、照合はファイル名が一致するものだけをディスクで確かめる(新しく開くファイルの名前はリンクを
  解いた名前でも照らすので、本体を先に開いていればリンクから開いても前に出るが、リンクを先に開いていると別のウィンドウに
  なる)。読み込みと保存のときにリンクを解いたパスを覚える方法は、リンクの付け替えで元のファイルを開けなくなる、ネットワーク
  上のファイルで UI のスレッドが待つ、読み込み中はすり抜ける、の問題があり、やめた。代わりに次の確認で上書きを防ぐ。
- 保存の前に、ディスク上のファイルが開いた後(または前に保存した後)に変わっていないかを確かめる(4c から残っていたもの)。
  読み込みの前(バックグラウンドのスレッド)と保存の直後に、ファイルの最終更新日時と大きさを覚え、上書き保存の前に比べる。
  変わっていれば「「名前」はほかで変更されています。上書きしますか？」(キャンセルが既定)。書く直前(変換できない文字の確認の後)にも
  もう一度比べ、上書きを認めた後にまた変わっていれば聞き直す。「名前を付けて保存」では、名前を選んだときのファイル(なければ
  ないこと)を基準に同じく確かめる。既にあるファイルの上書きは、保存ダイアログの `OnOverwrite` の中で LightWrite が
  聞く(先にファイルを記録してから聞き、「上書き」のときだけその記録を基準にする。キャンセルはダイアログに戻り、設定を保った
  まま名前を選び直せる)。聞かれなかった名前は「なかった」が基準で、保存までに作られていれば聞く。ほかのウィンドウで開いているファイルは、上書きを聞く前に
  `OnOverwrite` で断り、ダイアログに留まる。ほかのウィンドウで開いているかも、確認のたびに書く直前まで見直す。最後の確認から実際の置き換えまで(一時ファイルへの書き出しの間)の変更は見ない。リンクやほかのアプリでの変更、別名保存で重なったウィンドウの
  どれでも、黙って上書きしない。ただし大きさが同じで最終更新日時まで元に戻された変更は見分けない(中身は比べない)。
  ファイルがなくなっていれば確かめずに作る。VM の画面で、確認が出る、
  キャンセルで書かない、上書きで書く、続けての保存は確認なし、を確かめた。
- `bundle.sh` が cbindgen 0.29.4 を求めて止まる。アプリのビルドではヘッダーを作り直せないとき(ない、版が違う、起動できない)
  警告してリポジトリのものを使う(`gen-header.sh --if-available`。`--check` はこれまでどおり失敗する)。README に cbindgen と、zip がターゲットの入っている
  アーキテクチャの分だけできることを書いた。
- 候補窓の更新が、設定の反映のうち折り返しを変える部分(`prefs::apply_view_settings`)より前にあった。全部の後にした。
- 残したもの: `--unregister` がキーが空かを確かめてから消すまでの間に、別のプロセス(別の名前の LightWrite の `--register` を
  含む)が同じキーに値を書くと、それも消える。登録と解除を同時に走らせたときだけ起きる。

自動テストは 1094 項目。

## レビューの要点(2026-12-03)

| 論点 | Neon | GPT-6.2-Sol | 決定 |
|---|---|---|---|
| 描画方式 | `SetCharacterSpacing` 反対。自前 `IDWriteTextRenderer` で送り幅を書き換え | 本採用は保留。ずれるなら `IDWriteTextRenderer` | 自前 `IDWriteTextRenderer` |
| 描画先 | 本番は D3D11 + DXGI フリップ | 計測で必要になってから | 試作は HwndRenderTarget、段階 4 で計測して決める |
| IME | IMM32 で開始に賛成。`SendKeys` ではなく `SendInput` | IMM32 で開始に賛成。不合格なら TSF を試作 | IMM32 で開始、TSF は条件付きで試作 |
| FFI | C ABI 賛成。共有スクラッチ・追記バッファの UB・幅コールバックに注意 | C ABI 賛成。panic 境界、ビルド統合、PCRE2 二重リンクに注意 | C ABI + 上記の対策 |
| 文字コード | 自前の静的表 | iconv と比較のうえ差分表か libiconv | 自前の静的表(iconv から生成して比較検証) |
| mmap | 原本マップ反対。CRLF 正規化で 1GB が遅くなる点を指摘 | 私有コピー賛成。`CopyFile2` / `ReplaceFileW` | 私有コピー + 改行正規化を 1 パスで。1b で計測 |
| 順序 | 1GB CRLF 検証と FFI 最小結合を前倒し | Windows 試作と並行してコアの縦切りを通す | 1a と 1b を並行、FFI 最小結合は段階 2 の初めに |
