# 変更履歴 / Changelog

## 未リリース / Unreleased

- Windows 11 で、最大化したウィンドウの最小化・元に戻す・閉じるボタンが効かない問題を修正しました。
- macOS で、フルスクリーンの解除ボタンをタイトルバーの左端に追加しました。メニューバーを常に表示する設定では、信号ボタンが現れず画面上から戻れませんでした。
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
