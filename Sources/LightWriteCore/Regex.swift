import CLightWriteFFI
import Foundation

public struct SearchOptions: Codable, Equatable, Sendable {
    public var regex = false
    public var caseSensitive = false
    public var wholeWord = false

    public init(regex: Bool = false, caseSensitive: Bool = false, wholeWord: Bool = false) {
        self.regex = regex
        self.caseSensitive = caseSensitive
        self.wholeWord = wholeWord
    }
}

public struct RegexError: LocalizedError {
    public let message: String
    public let offset: Int
    public var errorDescription: String? { message }
}

/// A compiled PCRE2 pattern (UTF-8, Unicode properties, multiline, JIT), held by the Rust core.
public final class Regex: @unchecked Sendable {
    let raw: OpaquePointer
    public let captureCount: Int
    public let groupNames: [String: Int]

    public convenience init(_ pattern: String, options: SearchOptions) throws {
        var o = LWSearchOptions(regex: options.regex, case_sensitive: options.caseSensitive, whole_word: options.wholeWord)
        try self.init { out, offset in
            var p = pattern
            return p.withUTF8 { lw_regex_new($0.baseAddress, $0.count, &o, &out, &offset) }
        }
    }

    public convenience init(rawPattern: String, caseless: Bool) throws {
        try self.init { out, offset in
            var p = rawPattern
            return p.withUTF8 { lw_regex_new_raw($0.baseAddress, $0.count, caseless, &out, &offset) }
        }
    }

    private init(compile: (inout OpaquePointer?, inout Int) -> LWStatus) throws {
        var out: OpaquePointer?
        var offset = 0
        let status = compile(&out, &offset)
        guard status == LW_STATUS_OK, let out else {
            throw RegexError(message: CoreError.last(status).message, offset: offset)
        }
        raw = out
        captureCount = lw_regex_capture_count(out)
        var names: [String: Int] = [:]
        withUnsafeMutablePointer(to: &names) { ctx in
            lw_regex_group_names(out, ctx) { ctx, name, len, group in
                let names = ctx!.assumingMemoryBound(to: [String: Int].self)
                names.pointee[String(decoding: UnsafeBufferPointer(start: name, count: len), as: UTF8.self)] = group
            }
        }
        groupNames = names
    }

    deinit { lw_regex_free(raw) }

    public func makeMatcher() -> Matcher { Matcher(self) }
}

/// Per-thread matching state (match data, JIT stack, limits).
public final class Matcher {
    let regex: Regex
    let raw: OpaquePointer
    public internal(set) var lastError: String?
    private var groups: [LWRange]

    init(_ regex: Regex) {
        self.regex = regex
        guard let raw = lw_matcher_new(regex.raw) else { fatalError("Rust core: cannot create a matcher") }
        self.raw = raw
        groups = [LWRange](repeating: LWRange(start: 0, end: 0), count: regex.captureCount + 1)
    }

    deinit { lw_matcher_free(raw) }

    /// Finds the first match starting at or after `from` and starting no later than `startLimit`.
    /// `subject` is the whole text so anchors and lookbehind see real context.
    public func match(_ subject: UnsafePointer<UInt8>, length: Int, from: Int, startLimit: Int? = nil,
                      notEmptyAtStart: Bool = false) -> Match? {
        let n = groups.count
        let rc = groups.withUnsafeMutableBufferPointer { g in
            lw_matcher_find(raw, subject, length, cSize(from), startLimit.map(cSize) ?? Int(bitPattern: UInt.max),
                            notEmptyAtStart, g.baseAddress, n)
        }
        lastError = nil
        guard rc == LW_FOUND else {
            if rc == LW_MATCH_ERROR { lastError = CoreError.last(LW_STATUS_REGEX).message }
            return nil
        }
        let unset = Int(bitPattern: UInt.max)
        return Match(groups: groups.map { $0.start == unset ? nil : $0.start..<$0.end })
    }

    /// Iterates matches in `range` (match starts inside it), handling empty matches.
    /// Searches in windows so `shouldStop` is consulted regularly.
    public func forEachMatch(_ subject: UnsafePointer<UInt8>, length: Int, in range: Range<Int>,
                             shouldStop: () -> Bool = { false }, _ body: (Match) -> Bool) {
        var pos = range.lowerBound
        var notEmpty = false
        let window = 4 << 20
        while pos <= range.upperBound {
            if shouldStop() { return }
            let limit = min(range.upperBound, pos + window)
            guard let m = match(subject, length: length, from: pos, startLimit: limit, notEmptyAtStart: notEmpty) else {
                if lastError != nil || limit >= range.upperBound { return }
                pos = limit
                while pos < length && subject[pos] & 0xC0 == 0x80 { pos += 1 }
                notEmpty = false
                continue
            }
            if !body(m) { return }
            pos = m.range.upperBound
            notEmpty = m.range.isEmpty
        }
    }
}

public struct Match: Sendable {
    public var groups: [Range<Int>?]
    public var range: Range<Int> { groups[0]! }
}

/// Replacement template: `$0` `$&` `$1`…`$99` `${name}` `\1`…`\9` and `\n` `\t` `\\` `\$`.
public struct ReplacementTemplate: Sendable {
    enum Part: Sendable { case literal([UInt8]), group(Int), named(String) }
    let parts: [Part]
    public let isLiteral: Bool
    /// The template as given, for the Rust core's replace-all.
    let source: String
    let regex: Bool

    public init(_ template: String, regex: Bool) {
        source = template
        self.regex = regex
        guard regex else {
            parts = [.literal(Array(template.utf8))]
            isLiteral = true
            return
        }
        var parts: [Part] = []
        var lit: [UInt8] = []
        let s = Array(template.utf8)
        var i = 0
        func flush() { if !lit.isEmpty { parts.append(.literal(lit)); lit = [] } }
        func digits(_ j: Int, max: Int) -> (Int, Int)? {
            var k = j, v = 0
            while k < s.count && k - j < max, s[k] >= 0x30 && s[k] <= 0x39 { v = v * 10 + Int(s[k] - 0x30); k += 1 }
            return k > j ? (v, k) : nil
        }
        while i < s.count {
            let c = s[i]
            if c == UInt8(ascii: "$") && i + 1 < s.count {
                let n = s[i + 1]
                if n == UInt8(ascii: "&") { flush(); parts.append(.group(0)); i += 2; continue }
                if n == UInt8(ascii: "$") { lit.append(c); i += 2; continue }
                if n == UInt8(ascii: "{"), let close = s[(i + 2)...].firstIndex(of: UInt8(ascii: "}")) {
                    let name = String(decoding: s[(i + 2)..<close], as: UTF8.self)
                    flush()
                    parts.append(Int(name).map { .group($0) } ?? .named(name))
                    i = close + 1
                    continue
                }
                if let (v, k) = digits(i + 1, max: 2) { flush(); parts.append(.group(v)); i = k; continue }
            } else if c == UInt8(ascii: "\\") && i + 1 < s.count {
                let n = s[i + 1]
                switch n {
                case UInt8(ascii: "n"): lit.append(10); i += 2; continue
                case UInt8(ascii: "t"): lit.append(9); i += 2; continue
                case UInt8(ascii: "r"): lit.append(13); i += 2; continue
                case UInt8(ascii: "\\"), UInt8(ascii: "$"): lit.append(n); i += 2; continue
                case UInt8(ascii: "0")...UInt8(ascii: "9"): flush(); parts.append(.group(Int(n - 0x30))); i += 2; continue
                default: break
                }
            }
            lit.append(c)
            i += 1
        }
        flush()
        self.parts = parts
        isLiteral = parts.allSatisfy { if case .literal = $0 { return true } else { return false } }
    }

    public func expand(_ m: Match, subject: UnsafePointer<UInt8>, names: [String: Int], into out: inout [UInt8]) {
        for part in parts {
            switch part {
            case .literal(let b): out.append(contentsOf: b)
            case .group(let g):
                if g < m.groups.count, let r = m.groups[g] { out.append(contentsOf: UnsafeBufferPointer(start: subject + r.lowerBound, count: r.count)) }
            case .named(let n):
                if let g = names[n], g < m.groups.count, let r = m.groups[g] {
                    out.append(contentsOf: UnsafeBufferPointer(start: subject + r.lowerBound, count: r.count))
                }
            }
        }
    }

    public func expand(_ m: Match, subject: UnsafePointer<UInt8>, names: [String: Int]) -> [UInt8] {
        var out: [UInt8] = []
        expand(m, subject: subject, names: names, into: &out)
        return out
    }
}
