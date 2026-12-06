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
    public init(groups: [Range<Int>?]) { self.groups = groups }
}

/// Replacement template: `$0` `$&` `$1`…`$99` `${name}` `\1`…`\9` and `\n` `\t` `\\` `\$`.
/// Parsed and expanded by the Rust core.
public struct ReplacementTemplate: Sendable {
    /// The template as given.
    let source: String
    let regex: Bool

    public init(_ template: String, regex: Bool) {
        source = template
        self.regex = regex
    }

    /// The replacement for `m`, whose ranges are offsets into `subject` (`length` bytes).
    public func expand(_ m: Match, subject: UnsafePointer<UInt8>, length: Int, regex r: Regex) -> [UInt8] {
        var out: [UInt8] = []
        var source = source
        let unset = Int(bitPattern: UInt.max)  // SIZE_MAX
        let groups = m.groups.map { g in g.map { LWRange(start: $0.lowerBound, end: $0.upperBound) } ?? LWRange(start: unset, end: unset) }
        _ = withExtendedLifetime(r) {
            source.withUTF8 { t in
                groups.withUnsafeBufferPointer { g in
                    withUnsafeMutablePointer(to: &out) { ctx in
                        lw_template_expand(r.raw, t.baseAddress, t.count, regex, subject, length, g.baseAddress, g.count, ctx) { ctx, p, n in
                            ctx!.assumingMemoryBound(to: [UInt8].self).pointee.append(contentsOf: UnsafeBufferPointer(start: p, count: n))
                        }
                    }
                }
            }
        }
        return out
    }
}
