// Writes the built-in language definitions and reference tokenization for the Rust core:
//   swift run -c release SyntaxFixtures core
// reads core/tests/fixtures/syntax-corpus.txt and writes core/data/languages.json and
// core/tests/fixtures/syntax.json.
import Foundation
import LightWriteCoreSwift

let args = CommandLine.arguments
guard args.count == 2 else {
    FileHandle.standardError.write("usage: SyntaxFixtures <core-dir>\n".data(using: .utf8)!)
    exit(2)
}
let core = URL(fileURLWithPath: args[1])
let encoder = JSONEncoder()
encoder.outputFormatting = [.sortedKeys]

let definitions = LanguageRegistry.definitions
try encoder.encode(definitions).write(to: core.appendingPathComponent("data/languages.json"))

let corpus = try String(contentsOf: core.appendingPathComponent("tests/fixtures/syntax-corpus.txt"), encoding: .utf8)
let table = PieceTable(string: corpus)
let typeIndex = Dictionary(uniqueKeysWithValues: TokenType.allCases.enumerated().map { ($1, $0) })

struct LanguageResult: Encodable {
    /// State at the start of each line, then at the end of the text.
    var states: [UInt8]
    /// Per line: start, end, type index, start, end, type index, …
    var tokens: [[Int]]
    /// State returned by the token-producing pass for each line.
    var ends: [UInt8]
}

var results: [String: LanguageResult] = [:]
for d in definitions {
    let language = LanguageRegistry.language(named: d.name)!
    let highlighter = SyntaxHighlighter(language: language)
    _ = highlighter.advance(table, to: table.lineFeeds, budget: 1e9)
    var r = LanguageResult(states: [], tokens: [], ends: [])
    for line in 0...table.lineFeeds {
        r.states.append(highlighter.state(atLine: line)!)
        let bytes = table.bytes(in: table.lineRange(line))
        let tokens = bytes.withUnsafeBufferPointer { highlighter.tokens($0, line: line) }
        r.tokens.append(tokens.flatMap { [$0.range.lowerBound, $0.range.upperBound, typeIndex[$0.type]!] })
        var scratch: [Token] = []
        r.ends.append(bytes.withUnsafeBufferPointer { p in
            withUnsafeMutablePointer(to: &scratch) { language.tokenize(p, state: highlighter.state(atLine: line)!, tokens: $0) }
        })
    }
    results[d.name] = r
}

let names = ["main.swift", "a.C", "x.h", "Makefile", "makefile", "GNUmakefile", "build.mk", ".bashrc", ".ZSHRC",
             "Gemfile", "notes.MD", "archive.tar.gz", "file.", "noext", ".git.ignore", "Dockerfile", "app.dockerfile",
             "a.b.json", "readme", "script", "x.swift/.", "a.c/", "..", ".", "..md", "...md", "a..md", ".a.md", "a.m d", "ÄÖ.Swift", "data.xml", "page.vue", "style.scss", "conf.ini", ".gitconfig", "x.ts"]
let firstLines = ["", "#!/bin/bash", "#!/usr/bin/env python3", "#!/usr/bin/env node", "#!/usr/bin/ruby -w",
                  "<?xml version=\"1.0\"?>", "#!/usr/bin/perl", "# not a shebang"]
var detect: [[String?]] = []
for n in names {
    for f in firstLines {
        detect.append([n, f, LanguageRegistry.detect(filename: n, firstLine: f)?.name])
    }
}

struct Fixture: Encodable {
    var tokenTypes: [String]
    var languages: [String: LanguageResult]
    var detect: [[String?]]
}
let fixture = Fixture(tokenTypes: TokenType.allCases.map(\.rawValue), languages: results, detect: detect)
try encoder.encode(fixture).write(to: core.appendingPathComponent("tests/fixtures/syntax.json"))
print("wrote \(definitions.count) languages, \(table.lineFeeds + 1) corpus lines")
