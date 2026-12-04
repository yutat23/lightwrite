import CPCRE2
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

/// A compiled PCRE2 pattern (UTF-8, Unicode properties, multiline, JIT).
public final class Regex: @unchecked Sendable {
    let code: OpaquePointer
    public let captureCount: Int
    public let groupNames: [String: Int]

    static let matchLimit: UInt32 = 50_000_000
    static let depthLimit: UInt32 = 1_000_000

    public convenience init(_ pattern: String, options: SearchOptions) throws {
        var p = pattern
        if !options.regex {
            p = "\\Q" + pattern.replacingOccurrences(of: "\\E", with: "\\E\\\\E\\Q") + "\\E"
        }
        if options.wholeWord { p = "\\b(?:" + p + ")\\b" }
        try self.init(rawPattern: p, caseless: !options.caseSensitive)
    }

    public init(rawPattern: String, caseless: Bool) throws {
        // `\C` (one code unit) could match inside a character, giving ranges the editor cannot edit.
        var flags = UInt32(PCRE2_UTF | PCRE2_UCP | PCRE2_MULTILINE | PCRE2_USE_OFFSET_LIMIT | PCRE2_MATCH_INVALID_UTF | PCRE2_NEVER_BACKSLASH_C)
        if caseless { flags |= UInt32(PCRE2_CASELESS) }
        let ctx = pcre2_compile_context_create_8(nil)
        defer { pcre2_compile_context_free_8(ctx) }
        pcre2_set_newline_8(ctx, UInt32(PCRE2_NEWLINE_ANYCRLF))
        var errorCode: Int32 = 0
        var errorOffset = 0
        let utf8 = Array(rawPattern.utf8)
        let compiled = utf8.withUnsafeBufferPointer { buf in
            pcre2_compile_8(buf.baseAddress, buf.count, flags, &errorCode, &errorOffset, ctx)
        }
        guard let compiled else {
            var msg = [UInt8](repeating: 0, count: 256)
            let n = pcre2_get_error_message_8(errorCode, &msg, 256)
            throw RegexError(message: String(decoding: msg.prefix(max(0, Int(n))), as: UTF8.self), offset: errorOffset)
        }
        code = compiled
        pcre2_jit_compile_8(code, UInt32(PCRE2_JIT_COMPLETE))
        var captures: UInt32 = 0
        pcre2_pattern_info_8(code, UInt32(PCRE2_INFO_CAPTURECOUNT), &captures)
        captureCount = Int(captures)

        var names: [String: Int] = [:]
        var nameCount: UInt32 = 0, entrySize: UInt32 = 0
        var table: UnsafePointer<UInt8>?
        pcre2_pattern_info_8(code, UInt32(PCRE2_INFO_NAMECOUNT), &nameCount)
        pcre2_pattern_info_8(code, UInt32(PCRE2_INFO_NAMEENTRYSIZE), &entrySize)
        pcre2_pattern_info_8(code, UInt32(PCRE2_INFO_NAMETABLE), &table)
        if let table {
            for i in 0..<Int(nameCount) {
                let e = table + i * Int(entrySize)
                let n = Int(e[0]) << 8 | Int(e[1])
                names[String(cString: UnsafeRawPointer(e + 2).assumingMemoryBound(to: CChar.self))] = n
            }
        }
        groupNames = names
    }

    deinit { pcre2_code_free_8(code) }

    public func makeMatcher() -> Matcher { Matcher(self) }
}

/// Per-thread matching state (match data, JIT stack, limits).
public final class Matcher {
    static let unset = Int(bitPattern: UInt.max)
    let regex: Regex
    let matchData: OpaquePointer
    let context: OpaquePointer
    let jitStack: OpaquePointer?
    public private(set) var lastError: String?

    init(_ regex: Regex) {
        self.regex = regex
        matchData = pcre2_match_data_create_from_pattern_8(regex.code, nil)
        context = pcre2_match_context_create_8(nil)
        jitStack = pcre2_jit_stack_create_8(64 * 1024, 8 * 1024 * 1024, nil)
        pcre2_jit_stack_assign_8(context, nil, UnsafeMutableRawPointer(jitStack))
        pcre2_set_match_limit_8(context, Regex.matchLimit)
        pcre2_set_depth_limit_8(context, Regex.depthLimit)
    }

    deinit {
        pcre2_match_data_free_8(matchData)
        pcre2_match_context_free_8(context)
        if let jitStack { pcre2_jit_stack_free_8(jitStack) }
    }

    /// Finds the first match starting at or after `from` and starting no later than `startLimit`.
    /// `subject` is the whole text so anchors and lookbehind see real context.
    public func match(_ subject: UnsafePointer<UInt8>, length: Int, from: Int, startLimit: Int? = nil,
                      notEmptyAtStart: Bool = false) -> Match? {
        pcre2_set_offset_limit_8(context, startLimit ?? Matcher.unset)
        var opts: UInt32 = 0
        if notEmptyAtStart { opts |= UInt32(PCRE2_NOTEMPTY_ATSTART) }
        let rc = pcre2_match_8(regex.code, subject, length, from, opts, matchData, context)
        if rc < 0 {
            if rc != PCRE2_ERROR_NOMATCH {
                var msg = [UInt8](repeating: 0, count: 256)
                let n = pcre2_get_error_message_8(rc, &msg, 256)
                lastError = String(decoding: msg.prefix(max(0, Int(n))), as: UTF8.self)
            }
            return nil
        }
        let ov = pcre2_get_ovector_pointer_8(matchData)!
        var groups: [Range<Int>?] = []
        groups.reserveCapacity(regex.captureCount + 1)
        for i in 0...regex.captureCount {
            let a = ov[2 * i], b = ov[2 * i + 1]
            groups.append(a == Matcher.unset || (i >= Int(rc) && i > 0) ? nil : Int(a)..<Int(b))
        }
        return Match(groups: groups)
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
            let r = m.range
            if r.isEmpty {
                pos = r.upperBound
                notEmpty = true
            } else {
                pos = r.upperBound
                notEmpty = false
            }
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

    public init(_ template: String, regex: Bool) {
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
