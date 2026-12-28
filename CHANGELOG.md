# 変更履歴 / Changelog

## 未リリース / Unreleased

### 追加

- **すべての一致を選択**（⌃⌘G / Ctrl+Shift+L）。選択した文字列、またはカーソル位置の単語を文書全体で選択し、まとめて編集できます。
- **括弧**　カーソル位置の括弧と対になる括弧を強調します。対応する括弧への移動（⌃⌘B / Ctrl+M）と、括弧の中の選択（⇧⌘M / Ctrl+Shift+M、繰り返すと外側へ）に対応しました。「」や（）も対象です。
- 単語を選択すると、画面内の同じ語を強調します。括弧の強調とともに設定でオフにできます。
- **行の操作**　行を結合（⇧⌘J / Ctrl+Shift+J。全角文字どうしは空白を入れずにつなぎます）、降順のソート、順序の反転、インデントのタブと空白の相互変換。
- 設定に「括弧と引用符を対で入力」「保存時に行末の空白を削除」「保存時に最終行の終わりに改行を付ける」を追加しました。初期状態はオフです。Markdown の行末の空白は残します。
- Mac で印刷（⌘P）に対応しました。用紙の幅で折り返し、行番号とシンタックスの色を付けます。
- Mac の VoiceOver などの支援技術から、本文の読み取り、カーソル移動、選択、入力ができます。

### 高速化

- 1 文字入力やスクロールの描画、多数のカーソルでの編集、全文検索を速くしました。編集してもその下のシンタックスの色を計算し直さず、検索結果の強調も入力中に消えません。

### 修正

- Mac で、不可視文字の設定が初期状態のままだと、タブと全角空白の記号が表示されない問題を修正しました。
- Mac で、CRLF の文字列をドラッグ＆ドロップすると余分な改行コードが混ざる問題を修正しました。
- Mac で、「次の一致を選択に追加」が選択済みの箇所の先へ進まないことがある問題を修正しました。
- 大きなファイルの折り返しを計算している間に、表示中の行が動く問題を修正しました。
- ステータスバーで切り替えた「スペースでインデント」を設定に保存するようにしました。
- Windows 11 で、最大化したウィンドウの最小化・元に戻す・閉じるボタンが効かない問題を修正しました。
- macOS で、フルスクリーンの解除ボタンをタイトルバーの左端に追加しました。メニューバーを常に表示する設定では、信号ボタンが現れず画面上から戻れませんでした。

### English

- Select every occurrence of the selection or the word at the caret (⌃⌘G / Ctrl+Shift+L).
- Matching brackets are marked. Go to the partner (⌃⌘B / Ctrl+M) or select the text between them (⇧⌘M / Ctrl+Shift+M).
- Other places of a selected word on screen are marked.
- Join lines (⇧⌘J / Ctrl+Shift+J), sort in descending order, reverse lines, and convert indents between tabs and spaces.
- Optional: insert brackets and quotes in pairs, trim line ends on save, and end the file with a line break on save.
- Printing on macOS (⌘P), with line numbers and syntax colors.
- VoiceOver and other assistive apps can read, navigate and edit the text on macOS.
- Faster typing, scrolling, editing with many carets and searching. Search highlights stay while you type.
- Fixed on macOS: marks for tabs and full-width spaces not drawn with the default settings, stray carriage returns in dropped text, and adding the next occurrence stopping at places already selected.
- Fixed the view moving while the wrapping of a large file is measured, and the indent style chosen in the status bar not being saved.
- Fixed the minimize, restore and close buttons not responding in maximized windows on Windows 11.
- Added a button to leave full screen on macOS, where the window buttons stay hidden if the menu bar is always visible.

## [v0.3.1](https://github.com/yutat23/lightwrite/releases/tag/v0.3.1) — 2026-12-28

- Markdown の分割・プレビューで、同じフォルダとその配下の PNG、JPEG、GIF を表示します。外部画像はクリックしたものだけ取得します。[画像の使い方](docs/MARKDOWN.md#画像)
- The split and preview modes now display local PNG, JPEG and GIF images. Remote images load only when clicked.

## [v0.3.0](https://github.com/yutat23/lightwrite/releases/tag/v0.3.0) — 2026-12-28

LightWrite の初回リリースです。v0.1.0 から v0.2.0 までは開発上の区切りです。

- **Markdown**　原文編集、ライブプレビュー付き分割、閲覧表示を切り替えられます。見出し・リスト・表の入力支援、目次、検索、原文への移動に対応しました。[操作ガイド](docs/MARKDOWN.md)
- **検索と置換**　正規表現、複数ファイルの Grep、変更内容を確認してから実行する Grep 置換、バックアップを利用できます。
- **編集と表示**　大容量ファイル、矩形選択、複数カーソル、行ブックマーク、可変幅フォント、セッション復元に対応しました。
- **ログとデータ**　ログ追従、行フィルター、CSV・TSV、JSON 整形、差分表示を追加しました。
- **更新**　GitHub Releases で新しい通常版を確認し、利用者の承認後に取得します。自動確認は既定でオフです。

### English

This is the first public release of LightWrite. Versions v0.1.0 through v0.2.0 were internal milestones.

- Edit Markdown in source, split or reading mode. Navigate headings, search rendered text and jump back to the source.
- Search across files with regular expressions. Review replacements and keep backups.
- Edit large files with multiple cursors, rectangular selections, bookmarks and proportional fonts. Save and restore sessions.
- Follow logs, filter lines, transform CSV and TSV, format JSON and compare changes.
- Check GitHub Releases for stable updates. Automatic checks are off by default. Downloads require confirmation.
