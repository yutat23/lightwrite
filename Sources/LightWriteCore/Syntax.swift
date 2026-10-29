import Foundation

public enum TokenType: String, Codable, CaseIterable, Sendable {
    case plain, keyword, type, constant, string, comment, number, function, attribute, tag, heading,
         emphasis, link, `operator`, variable, preprocessor, regexp
}

/// A delimited span: comments, strings, headings… An empty `end` means "until end of line".
public struct SpanRule: Codable, Sendable {
    public var begin: String
    public var end: String
    public var token: TokenType
    public var escape: String?
    /// May continue across lines.
    public var multiline: Bool?
    /// Only matches at the first non-blank position of a line.
    public var lineStart: Bool?

    public init(_ begin: String, _ end: String, _ token: TokenType, escape: String? = nil, multiline: Bool = false, lineStart: Bool = false) {
        self.begin = begin; self.end = end; self.token = token; self.escape = escape
        self.multiline = multiline; self.lineStart = lineStart
    }
}

public struct PatternRule: Codable, Sendable {
    public var pattern: String
    public var token: TokenType
    public init(_ pattern: String, _ token: TokenType) { self.pattern = pattern; self.token = token }
}

/// Declarative language definition (also loadable from user JSON files).
public struct LanguageDefinition: Codable, Sendable {
    public var name: String
    public var extensions: [String]
    public var filenames: [String]?
    public var shebangs: [String]?
    public var spans: [SpanRule]
    public var keywords: [String]?
    public var types: [String]?
    public var constants: [String]?
    public var caseInsensitive: Bool?
    public var patterns: [PatternRule]?
    /// Extra characters allowed inside identifiers (e.g. "-" for CSS, "$" for JS).
    public var identifierChars: String?
    /// Line comment prefix used by "toggle comment".
    public var commentPrefix: String?

    public init(name: String, extensions: [String], filenames: [String]? = nil, shebangs: [String]? = nil,
                spans: [SpanRule], keywords: [String]? = nil, types: [String]? = nil, constants: [String]? = nil,
                caseInsensitive: Bool? = nil, patterns: [PatternRule]? = nil, identifierChars: String? = nil,
                commentPrefix: String? = nil) {
        self.name = name; self.extensions = extensions; self.filenames = filenames; self.shebangs = shebangs
        self.spans = spans; self.keywords = keywords; self.types = types; self.constants = constants
        self.caseInsensitive = caseInsensitive; self.patterns = patterns; self.identifierChars = identifierChars
        self.commentPrefix = commentPrefix
    }
}

public struct Token: Equatable, Sendable {
    public var range: Range<Int>  // relative to line start
    public var type: TokenType
}

/// Compiled, immutable form of a language definition.
public final class Language: @unchecked Sendable {
    public let definition: LanguageDefinition
    public var name: String { definition.name }

    struct CompiledSpan {
        var begin: [UInt8]
        var end: [UInt8]
        var token: TokenType
        var escape: UInt8?
        var multiline: Bool
        var lineStart: Bool
    }
    let spans: [CompiledSpan]
    let words: [String: TokenType]
    let caseInsensitive: Bool
    let patterns: [(Matcher, TokenType)]
    var identExtra = [Bool](repeating: false, count: 128)
    /// Bytes that can start a span (fast rejection).
    var spanStart = [Bool](repeating: false, count: 256)

    public init(_ d: LanguageDefinition) {
        definition = d
        spans = d.spans.map {
            CompiledSpan(begin: Array($0.begin.utf8), end: Array($0.end.utf8), token: $0.token,
                         escape: $0.escape?.utf8.first, multiline: $0.multiline ?? false, lineStart: $0.lineStart ?? false)
        }
        caseInsensitive = d.caseInsensitive ?? false
        var w: [String: TokenType] = [:]
        for k in d.constants ?? [] { w[caseInsensitive ? k.lowercased() : k] = .constant }
        for k in d.types ?? [] { w[caseInsensitive ? k.lowercased() : k] = .type }
        for k in d.keywords ?? [] { w[caseInsensitive ? k.lowercased() : k] = .keyword }
        words = w
        patterns = (d.patterns ?? []).compactMap { rule in
            (try? Regex(rawPattern: rule.pattern, caseless: d.caseInsensitive ?? false)).map { ($0.makeMatcher(), rule.token) }
        }
        for c in (d.identifierChars ?? "").utf8 where c < 128 { identExtra[Int(c)] = true }
        for s in spans where !s.begin.isEmpty { spanStart[Int(s.begin[0])] = true }
    }

    @inline(__always) func isIdent(_ b: UInt8) -> Bool {
        (b >= 0x30 && b <= 0x39) || (b >= 0x41 && b <= 0x5A) || (b >= 0x61 && b <= 0x7A) || b == 0x5F || b >= 0x80
            || (b < 128 && identExtra[Int(b)])
    }

    /// Tokenizes one line (without its LF). `state` is 0 or 1 + index of an open multiline span.
    /// Returns the state at the end of the line. Pass `tokens: nil` to only compute state.
    public func tokenize(_ p: UnsafeBufferPointer<UInt8>, state: UInt8, tokens: UnsafeMutablePointer<[Token]>?) -> UInt8 {
        let n = p.count
        guard let base = p.baseAddress, n > 0 else {
            if state > 0 && !spans[Int(state) - 1].multiline { return 0 }
            return state
        }
        var i = 0
        func emit(_ r: Range<Int>, _ t: TokenType) {
            if r.count > 0 { tokens?.pointee.append(Token(range: r, type: t)) }
        }
        // Continue an open span.
        if state > 0 {
            let s = spans[Int(state) - 1]
            let (end, closed) = scanSpanEnd(base, n, from: 0, s)
            emit(0..<end, s.token)
            if !closed { return state }
            i = end
        }
        var firstNonBlank = true
        while i < n {
            let b = base[i]
            if b == 32 || b == 9 { i += 1; continue }
            let atLineStart = firstNonBlank
            firstNonBlank = false
            if spanStart[Int(b)] {
                var matched = false
                for (k, s) in spans.enumerated() where (!s.lineStart || atLineStart) && hasPrefix(base, n, i, s.begin) {
                    let (end, closed) = scanSpanEnd(base, n, from: i + s.begin.count, s)
                    emit(i..<end, s.token)
                    if !closed && s.multiline { return UInt8(k + 1) }
                    i = end
                    matched = true
                    break
                }
                if matched { continue }
            }
            // Pattern rules and keyword lookup only matter when producing tokens.
            if tokens != nil, !patterns.isEmpty, let (end, type) = matchPattern(base, n, at: i) {
                emit(i..<end, type)
                i = end
                continue
            }
            if b >= 0x30 && b <= 0x39 && (i == 0 || !isIdent(base[i - 1])) {
                var j = i + 1
                while j < n && (isIdent(base[j]) || base[j] == 0x2E) { j += 1 }
                emit(i..<j, .number)
                i = j
                continue
            }
            if isIdent(b) {
                var j = i + 1
                while j < n && isIdent(base[j]) { j += 1 }
                if tokens != nil && !words.isEmpty {
                    var w = String(decoding: UnsafeBufferPointer(start: base + i, count: j - i), as: UTF8.self)
                    if caseInsensitive { w = w.lowercased() }
                    if let t = words[w] { emit(i..<j, t) }
                }
                i = j
                continue
            }
            i += 1
        }
        return 0
    }

    private func hasPrefix(_ p: UnsafePointer<UInt8>, _ n: Int, _ i: Int, _ s: [UInt8]) -> Bool {
        if s.isEmpty || i + s.count > n { return false }
        for k in 0..<s.count where p[i + k] != s[k] {
            if caseInsensitive, p[i + k] | 0x20 == s[k] | 0x20, s[k] >= 0x41 { continue }
            return false
        }
        return true
    }

    private func scanSpanEnd(_ p: UnsafePointer<UInt8>, _ n: Int, from: Int, _ s: CompiledSpan) -> (Int, Bool) {
        if s.end.isEmpty { return (n, true) }
        var j = from
        while j < n {
            if let e = s.escape, p[j] == e { j += 2; continue }
            if hasPrefix(p, n, j, s.end) { return (j + s.end.count, true) }
            j += 1
        }
        // Unterminated single-line span ends at end of line.
        return (n, !s.multiline)
    }

    private func matchPattern(_ p: UnsafePointer<UInt8>, _ n: Int, at i: Int) -> (Int, TokenType)? {
        for (m, t) in patterns {
            if let r = m.match(p, length: n, from: i, startLimit: i)?.range, r.lowerBound == i, r.upperBound > i {
                return (r.upperBound, t)
            }
        }
        return nil
    }
}

/// Incremental per-line state cache for one document.
public final class SyntaxHighlighter {
    public let language: Language
    /// State at the start of line i, valid for i < states.count.
    private var states: [UInt8] = [0]

    public init(language: Language) { self.language = language }

    public var validLines: Int { states.count }

    public func apply(_ change: TextChange) {
        let keep = change.firstLine + 1
        if states.count > keep { states.removeSubrange(keep...) }
    }

    public func reset() { states = [0] }

    /// Advances the state cache towards `line`, spending at most `budget` seconds. Returns true if reached.
    public func advance(_ t: PieceTable, to line: Int, budget: TimeInterval) -> Bool {
        let target = min(line, t.lineFeeds)
        if states.count > target { return true }
        let deadline = Date().addingTimeInterval(budget)
        var l = states.count - 1
        var state = states[l]
        var offset = t.lineStart(l)
        var checked = 0
        while l < target {
            let end = t.lineEnd(l)
            state = lineState(t, offset..<end, state)
            states.append(state)
            offset = end + 1
            l += 1
            checked += 1
            if checked & 255 == 0 && Date() > deadline { return false }
        }
        return true
    }

    private func lineState(_ t: PieceTable, _ r: Range<Int>, _ state: UInt8) -> UInt8 {
        // Huge lines (minified data) are not highlighted; assume they close any open span.
        if r.count > 256 * 1024 { return 0 }
        var result = state
        var single = true
        t.forEachSpan(in: r) { span in
            if span.count == r.count {
                result = language.tokenize(span, state: state, tokens: nil)
            } else { single = false }
            return false
        }
        if !single || r.isEmpty {
            let bytes = t.bytes(in: r)
            result = bytes.withUnsafeBufferPointer { language.tokenize($0, state: state, tokens: nil) }
        }
        return result
    }

    /// Start state for `line` if known.
    public func state(atLine line: Int) -> UInt8? { line < states.count ? states[line] : nil }

    public func tokens(_ bytes: UnsafeBufferPointer<UInt8>, line: Int) -> [Token] {
        var out: [Token] = []
        let st = state(atLine: line) ?? 0
        _ = withUnsafeMutablePointer(to: &out) { language.tokenize(bytes, state: st, tokens: $0) }
        return out
    }
}

public enum LanguageRegistry {
    nonisolated(unsafe) private static var compiled: [String: Language] = [:]
    nonisolated(unsafe) public private(set) static var definitions: [LanguageDefinition] = BuiltinLanguages.all

    /// Adds user definitions (overriding built-ins with the same name).
    public static func register(_ defs: [LanguageDefinition]) {
        for d in defs {
            definitions.removeAll { $0.name == d.name }
            definitions.append(d)
            compiled[d.name] = nil
        }
    }

    public static func language(named name: String) -> Language? {
        if let l = compiled[name] { return l }
        guard let d = definitions.first(where: { $0.name == name }) else { return nil }
        let l = Language(d)
        compiled[name] = l
        return l
    }

    public static func detect(filename: String, firstLine: String) -> Language? {
        let lower = filename.lowercased()
        let ext = (lower as NSString).pathExtension
        for d in definitions.reversed() {
            if d.filenames?.contains(where: { $0.lowercased() == lower }) == true { return language(named: d.name) }
        }
        if !ext.isEmpty {
            for d in definitions.reversed() where d.extensions.contains(ext) { return language(named: d.name) }
        }
        if firstLine.hasPrefix("#!") {
            for d in definitions.reversed() {
                if d.shebangs?.contains(where: { firstLine.contains($0) }) == true { return language(named: d.name) }
            }
        }
        if firstLine.hasPrefix("<?xml") { return language(named: "XML") }
        return nil
    }
}
