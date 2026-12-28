# LightWrite v0.3.0 の軽量性の検証

同じマシンで v0.2.0 と v0.3.0 の配布用ビルドを交互に起動し、通常のログ編集、Markdown 原文の編集、分割プレビューの負荷を分けて測定した。

**通常編集の入力応答と起動時メモリはほぼ維持できた。** ログの入力と描画にかかる時間の中央値の差は、全条件で 0.06 ms 以内だった。Windows で 1 GiB を開く時間は中央値で 3〜5% 延びた。プレビューの表示中と、閉じた直後には追加のメモリを使う。本文だけを書く場合の初期表示は「編集」とした。

## 測定環境

- Mac は Apple M4、メモリ 24 GiB、macOS 27.2.1。Windows は同じ Mac 上の Parallels、4 vCPU、16 GiB、Windows 11 Pro 10.0.26300。Windows ARM64 版はネイティブ、x64 版は ARM 上でのエミュレーション実行。
- いずれも各 OS のローカルディスクに置いた同一内容のファイルを使った。試行ごとに新しいプロセスを起動した。ディスクキャッシュを消す操作はしていない。
- 表の矢印は **v0.2.0 → v0.3.0**。時間の単位は ms、メモリは MiB。Mac は `phys_footprint`、Windows はプライベートバイトを示す。計測位置とメモリ指標が異なるため、各環境内で版を比較する。

## 起動時と配布サイズ

| 環境 | 起動時間 | 起動時のメモリ | ZIP のバイト数 | ZIP の増加 |
|---|---:|---:|---:|---:|
| Mac | 153.3 → 155.3 | 10.8 → 10.8 | 2,391,341 → 2,645,002 | 247.7 KiB |
| Windows ARM64 | 61.8 → 61.8 | 19.2 → 19.2 | 2,301,520 → 2,510,044 | 203.6 KiB |
| Windows x64 | 83.0 → 84.9 | 31.4 → 31.5 | 2,442,710 → 2,664,927 | 217.0 KiB |

起動時間は外部から実行する直前を起点に各 10 回測った。Mac はテスト用に空の `.txt` を指定し、標準出力の初回描画完了ログを受け取るまで。Windows はファイル指定なしで `WaitForInputIdle` が完了し、メインウィンドウのハンドルを取得できるまで。OS による初回検査やインストール時間は対象外とした。

起動時メモリは別の試行で測った。Mac はログのテスト起動時、書類ウィンドウを開く前に計測した。Windows は空のウィンドウが表示され、入力待ちになってから約 500 ms 後に各 10 回計測した。通常編集の CSV の Windows 起動時メモリは、各回の共通の値を 2 種類のファイルの行に記載した。

[起動時間の全試行](measurements/v0.3.0/startup.csv)

## 通常のログ編集

100 MiB は 1,154,907 行、1 GiB は 11,697,211 行。折り返しはオフ。Mac は各 5 回、Windows は各 10 回の中央値。スクロールと入力は各プロセス内の中央値を取り、その中央値を示す。

| 環境 | ファイル | 開く時間 | 開いた直後のメモリ | スクロールと描画 | 入力と描画 |
|---|---|---:|---:|---:|---:|
| Mac | 100 MiB | 134 → 137 | 68.60 → 66.90 | 1.61 → 1.61 | 2.38 → 2.37 |
| Mac | 1 GiB | 902 → 903 | 89.10 → 87.50 | 1.63 → 1.63 | 2.37 → 2.34 |
| Windows ARM64 | 100 MiB | 347 → 342 | 21.45 → 21.50 | 2.06 → 2.06 | 1.94 → 1.96 |
| Windows ARM64 | 1 GiB | 2,514 → 2,628 | 23.05 → 23.35 | 2.09 → 2.04 | 2.10 → 2.12 |
| Windows x64 | 100 MiB | 350 → 349 | 34.35 → 34.70 | 2.99 → 2.93 | 2.35 → 2.38 |
| Windows x64 | 1 GiB | 2,728 → 2,813 | 37.30 → 36.75 | 2.92 → 2.84 | 2.81 → 2.87 |

- Mac は [初回表示が済むまで](../Sources/LightWrite/SelfTest.swift)を計測。スクロールは 7 行ずつ 120 回、入力は 1 文字ずつ 50 回。
- Windows は [タイマーで読み込み完了を検知するまで](../win/src/selftest.rs)を計測。最初は 100 ms、以降は約 50 ms 間隔で確認する。40 行ずつ 100 回スクロールしてから 1 行ずつ 100 回測定。入力は 1 文字ずつ 200 回。読み込み完了ログを約 50 ms 間隔で確認し、検出時にメモリを採取した。
- Windows の 1 GiB の読み込み時間は ARM64 で 1.99〜3.67 秒 → 2.03〜5.27 秒、x64 で 2.39〜3.05 秒 → 2.34〜3.43 秒。測定ごとの振れが大きく、今回の結果からは遅延の原因を特定できない。
- Windows のワーキングセットにはマッピングしたファイルのページも含む。1 GiB 読み込み時は ARM64 で 1,073.1 → 1,073.5 MiB、x64 で 1,082.0 → 1,082.0 MiB だった。表のプライベートバイトだけで物理メモリの使用量を判断しないこと。

[各試行の測定値と描画の p95](measurements/v0.3.0/text-editing.csv)

## Markdown を原文だけで開く場合

日本語、英字、絵文字、短い見出し、表、タスク、引用、リンク、Rust のコードを含む節を繰り返した。表中の 100 KiB、1 MiB、5 MiB はそれぞれ 102,054、1,048,034、5,242,500 バイト。以降も同じ内容を使用した。

`.md` のまま各 5 回開き、ログと同じ手順で測定した。v0.3.0 では「編集」を使用し、プレビューを開かなかった。Mac では初回表示に 8〜10 ms 多くかかった。入力と描画の中央値の差は全条件で 0.1 ms 以内だった。

| 環境 | 文書 | 開く時間 | 開いた直後のメモリ | スクロールと描画 | 入力と描画 |
|---|---|---:|---:|---:|---:|
| Mac | 100 KiB | 131 → 141 | 67.5 → 66.4 | 1.33 → 1.26 | 1.62 → 1.55 |
| Mac | 1 MiB | 136 → 145 | 68.9 → 67.7 | 1.19 → 1.12 | 1.82 → 1.76 |
| Mac | 5 MiB | 134 → 142 | 72.6 → 71.5 | 1.19 → 1.14 | 1.87 → 1.78 |
| Windows ARM64 | 100 KiB | 132.1 → 132.8 | 20.7 → 20.5 | 1.50 → 1.45 | 1.18 → 1.16 |
| Windows ARM64 | 1 MiB | 132.9 → 136.7 | 22.3 → 21.8 | 1.22 → 1.19 | 1.53 → 1.54 |
| Windows ARM64 | 5 MiB | 136.9 → 132.5 | 30.1 → 29.6 | 1.21 → 1.18 | 1.44 → 1.40 |
| Windows x64 | 100 KiB | 162.2 → 170.1 | 32.8 → 32.5 | 2.18 → 2.13 | 1.49 → 1.46 |
| Windows x64 | 1 MiB | 158.3 → 154.1 | 35.9 → 35.2 | 1.60 → 1.56 | 2.20 → 2.19 |
| Windows x64 | 5 MiB | 163.9 → 167.5 | 42.5 → 42.0 | 1.61 → 1.57 | 2.14 → 2.06 |

[原文だけの測定値](measurements/v0.3.0/markdown-source.csv)

## 分割プレビューの応答

v0.3.0 で各環境・ファイルサイズごとに 3 プロセスを起動し、1 プロセスで 5 回ずつ開閉した。合計 135 回。新規書類のバッファに原文をセットし、約 300 ms 待ってから測定を開始した。「初回」は各プロセスの 1 回目だけの中央値、「全回」は 15 回の中央値。

| 環境 | 文書 | 初回の分割表示 | 全回の分割表示 | 原文に入力・描画 | 入力から反映まで |
|---|---|---:|---:|---:|---:|
| Mac | 100 KiB | 55 | 60 | 0.47 | 214 |
| Mac | 1 MiB | 77 | 85 | 0.40 | 239 |
| Mac | 5 MiB | 207 | 181 | 0.42 | 129 |
| Windows ARM64 | 100 KiB | 82 | 80 | 2.40 | 249 |
| Windows ARM64 | 1 MiB | 137 | 137 | 2.12 | 295 |
| Windows ARM64 | 5 MiB | 354 | 368 | 1.89 | 330 |
| Windows x64 | 100 KiB | 96 | 92 | 2.43 | 263 |
| Windows x64 | 1 MiB | 214 | 234 | 2.31 | 394 |
| Windows x64 | 5 MiB | 841 | 856 | 2.17 | 809 |

先頭の見出しに「改訂」と回数を挿入し、原文を描画した時点と、表示中のページにその文字列が現れた時点を測った。これらはアプリ内での経過時間で、キーボードやディスプレイの遅延は含まない。原文側の描画方法と入力内容はログのベンチマークと異なる。

- 100 KiB と 1 MiB は **自動更新**。確定入力後の約 180 ms の待ち時間を含む。
- 5 MiB は **手動更新**。開いた直後と入力直後に「手動更新」を実行した。待ち時間がないため、自動更新より短い数値になることがある。Windows ARM64 では一度、5 MiB の反映に 1,905 ms かかった。

## 分割プレビューのメモリ

単位は MiB。各プロセスの初期状態、1 回目・5 回目の終了後は各 3 サンプル、分割時・入力反映時は各 15 サンプルの中央値。閉じた後は 500 ms 待って計測した。

| 環境 | 文書 | 開く前 | 分割時 | 入力反映時 | 1 回閉じた後 | 5 回閉じた後 |
|---|---|---:|---:|---:|---:|---:|
| Mac | 100 KiB | 126.30 | 162.22 | 188.47 | 149.81 | 150.89 |
| Mac | 1 MiB | 128.55 | 174.35 | 200.35 | 161.63 | 163.11 |
| Mac | 5 MiB | 137.94 | 207.13 | 234.25 | 168.24 | 171.30 |
| Windows ARM64 | 100 KiB | 21.24 | 27.65 | 28.29 | 26.28 | 26.34 |
| Windows ARM64 | 1 MiB | 24.23 | 44.07 | 50.34 | 29.70 | 49.29 |
| Windows ARM64 | 5 MiB | 34.63 | 70.07 | 94.32 | 83.22 | 40.93 |
| Windows x64 | 100 KiB | 33.41 | 40.27 | 40.73 | 40.77 | 41.18 |
| Windows x64 | 1 MiB | 36.95 | 59.18 | 61.24 | 44.08 | 53.67 |
| Windows x64 | 5 MiB | 46.77 | 81.37 | 86.19 | 55.47 | 55.87 |

- 約 100 KiB の原文で、分割前から入力反映時までの中央値の差は Mac で約 62 MiB、Windows で約 7 MiB。Mac では分割を閉じた後にも約 25 MiB の差が残った。
- 5 回の開閉それぞれで [Mac のビューへの弱参照](../Sources/LightWrite/MarkdownChecks.swift)が空になり、[Windows の表示用コントロールと表示状態](../win/src/selftest/markdown.rs)が破棄されたことを確認した。メモリの採取値はプロセス全体の各時点の値で、瞬間的な最大使用量や解放済み領域の内訳は測定していない。
- これらの値は新規書類を準備して表示を安定させた後に測った。ディスク上の Markdown を開いて最初の描画直後に採った値との差は、プレビューの追加コストとはみなせない。

[開閉ごとの測定値](measurements/v0.3.0/markdown.csv)

## 30 回の開閉と負荷の高い入力の追加確認

約 1 MiB の文書で開閉後のメモリを 30 回追跡した。各条件につき 1 プロセスの補足測定。単位は MiB、開始前以外の列は閉じて 500 ms 後の採取値。

| 環境・操作 | 開始前 | 1 回目 | 5 回目 | 10 回目 | 20 回目 | 30 回目 | 1〜30 回の範囲 |
|---|---:|---:|---:|---:|---:|---:|---:|
| Mac・入力 | 126.34 | 158.42 | 160.08 | 142.81 | 124.50 | 124.89 | 124.00〜160.64 |
| Windows ARM64・閲覧 | 21.81 | 26.88 | 32.68 | 33.07 | 33.59 | 26.99 | 26.54〜34.11 |
| Windows ARM64・入力と Undo | 21.75 | 37.83 | 38.18 | 39.07 | 29.05 | 39.94 | 28.90〜48.46 |
| Windows x64・閲覧 | 36.19 | 42.10 | 42.40 | 42.66 | 47.16 | 45.46 | 41.85〜47.16 |
| Windows x64・入力と Undo | 36.09 | 43.95 | 53.41 | 55.73 | 58.45 | 47.56 | 43.95〜58.59 |

- Mac は計測の繰り返し回数のみ 30 回に変更して別にビルドした。入力内容は毎回保持した。閉じた後に別途 `vmmap -summary` で採った `IOSurface` の常駐分は 1 回目が 110.7 MiB、30 回目が 37.5 MiB で、描画用メモリ自体に変動があった。
- Windows は ZIP 内の実行ファイルで、ディスク上のテスト文書を開いた。閲覧のみと、原文に 1 文字入力してプレビューに反映してから編集に戻り Undo する条件を別に測った。閉じた後に Rich Edit の子ウィンドウが消えていることを毎回確認した。入力を含む条件の GDI オブジェクト数は 74〜75、USER オブジェクト数は 73 だった。
- 各条件で値は上下した。開閉に比例して増え続ける挙動は確認されなかったが、長時間動作や他の文書でのメモリ使用量は変わりうる。

[30 回の採取値](measurements/v0.3.0/cycles.csv)

さらに Mac 上で、リリース用の Rust ライブラリから `lw_markdown_parse` と `lw_markdown_free` を 16 回繰り返した。4 列・5 万行の表でプロセスの最大 `phys_footprint` は 11.22 MiB、5 万項目の番号付きリストは 11.13 MiB、先頭に参照リンク、末尾に定義を加えた約 5 MiB の文書は 38.77 MiB。これらは解析処理だけの確認で、画面表示を含まない。

## 動作確認の範囲

- Mac は Rust の 184 件、Swift の 154 項目、アプリ内の既存機能 85 項目、Markdown 36 項目、フォント 18 項目が成功した。Niji Type の英数字の幅も Core Text と照合した。
- Windows の ARM64 版・x64 版はそれぞれ Rust の 172 件、アプリ内の既存機能 1,189 項目、Markdown 33 項目が成功した。既存機能のテストにはテスト用クリップボードを使った。
- 3 種類の ZIP の内容を検査し、各版の更新テストを一時ディレクトリで別途実施した。GitHub からのダウンロード、Windows x64 の実機動作、実際の日本語 IME やスクリーンリーダーを用いた手動操作は今回の検証に含まない。

## 再測定

配布 ZIP を版ごとに別のディレクトリへ展開する。既定設定でテストするため、作業中の書類と設定を分離する。Windows のテストはほかの LightWrite が起動していない状態で行う。コード中のファイル名を変えて各サイズで繰り返す。

### 入力の作成

リポジトリ直下で生成して各 OS のディスクへコピーする。Windows では入力を `%TEMP%\LightWriteBench` に置く。ログ生成時に乱数の開始状態をそろえるため、100 MiB と 1 GiB は別に実行する。

```sh
work="$(mktemp -d)"
python3 scripts/make-bench-files.py "$work" 100mb
python3 scripts/make-bench-files.py "$work" 1gb
python3 scripts/make-markdown-bench.py "$work"
```

### Mac

例は `scripts/bundle.sh` で作成した場合のパス。ZIP を展開した場合は `app` を展開先に合わせる。3 件目のプレビュー測定は v0.3.0 で実行する。

```sh
app=build/LightWrite.app/Contents/MacOS/LightWrite
env LIGHTWRITE_SUPPORT_DIR="$work/profile" LIGHTWRITE_SELFTEST=1 \
    LIGHTWRITE_BENCH_FILE="$work/bench-100mb.log" "$app"
env LIGHTWRITE_SUPPORT_DIR="$work/profile" LIGHTWRITE_SELFTEST=1 \
    LIGHTWRITE_BENCH_FILE="$work/markdown-1m.md" "$app"
env LIGHTWRITE_SUPPORT_DIR="$work/profile" LIGHTWRITE_SELFTEST=markdown \
    LIGHTWRITE_MD_BENCH="$work/markdown-1m.md" "$app"
```

### Windows

PowerShell の新しいセッションで、入力を `$work` に、検証する版の `lightwrite.exe` をカレントディレクトリに置く。3 件目のプレビュー測定は v0.3.0 で実行する。

```powershell
$work = Join-Path $env:TEMP "LightWriteBench"
$exe = (Resolve-Path .\lightwrite.exe).Path
$env:APPDATA = Join-Path $work "profile"
New-Item -ItemType Directory -Path $env:APPDATA -Force | Out-Null
$env:LIGHTWRITE_SELFTEST = $null
$env:LIGHTWRITE_MD_BENCH = $null
foreach ($name in @("bench-100mb.log", "markdown-1m.md")) {
    $env:LIGHTWRITE_LOG = Join-Path $work "$name-$([Guid]::NewGuid()).txt"
    $env:LIGHTWRITE_BENCH_FILE = Join-Path $work $name
    Start-Process -FilePath $exe -Wait
    Get-Content -LiteralPath $env:LIGHTWRITE_LOG -Encoding utf8
}
$env:LIGHTWRITE_BENCH_FILE = $null
$env:LIGHTWRITE_SELFTEST = "markdown"
$env:LIGHTWRITE_MD_BENCH = Join-Path $work "markdown-1m.md"
$env:LIGHTWRITE_LOG = Join-Path $work "preview-$([Guid]::NewGuid()).txt"
Start-Process -FilePath $exe -Wait
Get-Content -LiteralPath $env:LIGHTWRITE_LOG -Encoding utf8
```

Windows の通常編集ではメモリ量を外部から採取した。上記の `Start-Process` に `-Wait` の代わりに `-PassThru` を指定してプロセスを取得し、ログの `lines, open` が出たら `Refresh()` 後の `PrivateMemorySize64` と `WorkingSet64` を読み取る。プレビュー測定はアプリ側で `PrivateUsage` を記録する。

[Markdown の操作ガイド](MARKDOWN.md)
