"""Create the same UTF-8 inputs for the native Markdown benchmarks on both platforms."""
from pathlib import Path
import shutil
import sys


def main(folder: Path) -> None:
    folder.mkdir(exist_ok=True, parents=True)
    section = """# LightWrite の使い方

これは **日本語** と English、`inline code`、~~取り消し線~~ を含む段落です。

## 作業項目

- [x] 原文を編集する
- [ ] [リンク](https://example.org)を確認する

| 項目 | 詳細 | 状態 |
| :--- | :--- | ---: |
| 原文 | UTF-8 🦉 | 完了 |
| 表示 | 見出しと段落 | 確認中 |

> 原文の文字コードと改行を維持します。

```rust
fn main() { println!("LightWrite"); }
```

""".encode("utf-8")
    for name, limit in [("100k", 100 * 1024), ("1m", 1024 * 1024), ("5m", 5 * 1024 * 1024)]:
        # Leave room for five edits without crossing the automatic update threshold.
        data = section * ((limit - 128) // len(section))
        (folder / f"markdown-{name}.md").write_bytes(data)
        print(f"{name} {len(data)} bytes")

    if "--images" in sys.argv[2:]:
        source = Path(__file__).resolve().parents[1] / "docs/screenshots"
        for name in ("mac.png", "windows.png"):
            shutil.copyfile(source / name, folder / name)
        (folder / "images.md").write_bytes("""# LightWrite プレビュー

![Mac](mac.png)

画像の後の本文 [案内](https://example.org)

![Windows](windows.png)

![取得しない外部画像](https://example.invalid/no.png)

![見つからない画像](missing.png)
""".encode("utf-8"))


if __name__ == "__main__":
    main(Path(sys.argv[1]))
