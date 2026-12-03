#!/usr/bin/env python3
"""Generates benchmark inputs: a ~100MB mixed Japanese/ASCII log, a ~1GB file and a 10MB single line."""
import os
import random
import sys

out = sys.argv[1] if len(sys.argv) > 1 else "."
os.makedirs(out, exist_ok=True)
rng = random.Random(1)
words = ["lorem", "ipsum", "dolor", "sit", "amet", "日本語", "テキスト", "エディタ", "高速", "表示",
         "function", "return", "value", "検索", "置換", "needle42", "INFO", "WARN", "ERROR"]


def write_lines(path, target, eol="\n"):
    with open(path, "w", encoding="utf-8", newline="") as f:
        n = 0
        i = 0
        chunk = []
        while n < target:
            line = f"2026-10-30 12:{i % 60:02d}:{i % 60:02d} [{i}] " + " ".join(rng.choice(words) for _ in range(rng.randint(3, 14))) + eol
            chunk.append(line)
            n += len(line.encode("utf-8"))
            i += 1
            if len(chunk) >= 10000:
                f.write("".join(chunk))
                chunk = []
        f.write("".join(chunk))


which = sys.argv[2:] or ["100mb", "longline"]
if "100mb" in which:
    write_lines(os.path.join(out, "bench-100mb.log"), 100 << 20)
if "1gb" in which:
    write_lines(os.path.join(out, "bench-1gb.log"), 1 << 30)
if "longline" in which:
    with open(os.path.join(out, "bench-longline.json"), "w", encoding="utf-8") as f:
        f.write("[" + ",".join('{"id":%d,"name":"項目%d","v":"%s"}' % (i, i, rng.choice(words)) for i in range(220000)) + "]\n")
if "1gb-crlf" in which:
    write_lines(os.path.join(out, "bench-1gb-crlf.log"), 1 << 30, eol="\r\n")
print("done")
