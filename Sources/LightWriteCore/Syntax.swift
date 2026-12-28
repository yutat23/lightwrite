import CLightWriteFFI
import Foundation

public enum TokenType: String, Codable, CaseIterable, Sendable {
    case plain, keyword, type, constant, string, comment, number, function, attribute, tag, heading,
         emphasis, link, `operator`, variable, preprocessor, regexp

    private static let indices = Dictionary(uniqueKeysWithValues: allCases.enumerated().map { ($1, UInt8($0)) })
    /// Position in `allCases`.
    public var index: UInt8 { TokenType.indices[self]! }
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

/// A compiled language, shared and immutable (held by the Rust core).
public final class Language: @unchecked Sendable {
    let raw: OpaquePointer
    public let definition: LanguageDefinition
    public var name: String { definition.name }

    init?(raw: OpaquePointer?) {
        guard let raw else { return nil }
        self.raw = raw
        var json = Data()
        withUnsafeMutablePointer(to: &json) { ctx in
            _ = lw_language_definition_json(raw, ctx) { ctx, p, n in
                ctx!.assumingMemoryBound(to: Data.self).pointee = Data(bytes: p!, count: n)
            }
        }
        guard let d = try? JSONDecoder().decode(LanguageDefinition.self, from: json) else {
            lw_language_free(raw)
            return nil
        }
        definition = d
    }

    deinit { lw_language_free(raw) }
}

/// Incremental per-line state cache and tokenizer for one document. Use from one thread at a time.
public final class SyntaxHighlighter {
    public let language: Language
    let raw: OpaquePointer

    public init(language: Language) {
        self.language = language
        guard let raw = lw_highlighter_new(language.raw) else { fatalError("Rust core: cannot create a highlighter") }
        self.raw = raw
    }

    deinit { lw_highlighter_free(raw) }

    public var validLines: Int { lw_highlighter_valid_lines(raw) }

    public func apply(_ change: TextChange) {
        lw_highlighter_apply(raw, LWChange(first_line: cSize(change.firstLine), old_last_line: cSize(change.oldLastLine), new_last_line: cSize(change.newLastLine)))
    }

    public func reset() { lw_highlighter_reset(raw) }

    /// Advances the state cache towards `line`, spending at most `budget` seconds. Returns true if reached.
    public func advance(_ t: PieceTable, to line: Int, budget: TimeInterval) -> Bool {
        t.withRaw { lw_highlighter_advance(raw, $0, cSize(line), budget) }
    }

    /// Start state for `line` if known.
    public func state(atLine line: Int) -> UInt8? {
        var s: UInt8 = 0
        return line >= 0 && lw_highlighter_state_at_line(raw, line, &s) ? s : nil
    }

    private static let types = TokenType.allCases

    /// Tokens of `line` (its bytes without the LF), from its cached start state (0 if unknown).
    public func tokens(_ bytes: UnsafeBufferPointer<UInt8>, line: Int) -> [Token] {
        var out: [Token] = []
        withUnsafeMutablePointer(to: &out) { ctx in
            _ = lw_highlighter_tokens(raw, bytes.baseAddress, bytes.count, cSize(line), ctx) { ctx, p, n in
                let out = ctx!.assumingMemoryBound(to: [Token].self)
                out.pointee = UnsafeBufferPointer(start: p, count: n).map {
                    Token(range: $0.start..<$0.end, type: SyntaxHighlighter.types[Int($0.token_type)])
                }
            }
        }
        return out
    }
}

/// The known languages (built-in plus user definitions), kept by the Rust core.
public enum LanguageRegistry {
    private static let lock = NSLock()
    nonisolated(unsafe) private static var cachedDefinitions: [LanguageDefinition]?

    /// Adds user definitions (overriding built-ins with the same name).
    public static func register(_ defs: [LanguageDefinition]) {
        guard !defs.isEmpty, var json = try? JSONEncoder().encode(defs) else { return }
        // Registering and invalidating under the lock, so a reader cannot publish an older list afterwards.
        lock.withLock {
            let status = json.withUnsafeMutableBytes { lw_languages_register_json($0.baseAddress?.assumingMemoryBound(to: UInt8.self), $0.count) }
            if status != LW_STATUS_OK { NSLog("LightWrite: %@", CoreError.last(status).message) }
            cachedDefinitions = nil
        }
    }

    /// All definitions, built-in first.
    public static var definitions: [LanguageDefinition] {
        lock.withLock {
            if let d = cachedDefinitions { return d }
            let d = fetchDefinitions()
            cachedDefinitions = d
            return d
        }
    }

    private static func fetchDefinitions() -> [LanguageDefinition] {
        var json = Data()
        withUnsafeMutablePointer(to: &json) { ctx in
            _ = lw_languages_json(ctx) { ctx, p, n in
                ctx!.assumingMemoryBound(to: Data.self).pointee = Data(bytes: p!, count: n)
            }
        }
        return (try? JSONDecoder().decode([LanguageDefinition].self, from: json)) ?? []
    }

    public static func language(named name: String) -> Language? {
        var name = name
        return Language(raw: name.withUTF8 { lw_language_named($0.baseAddress, $0.count) })
    }

    public static func detect(filename: String, firstLine: String) -> Language? {
        var filename = filename, firstLine = firstLine
        return Language(raw: filename.withUTF8 { f in
            firstLine.withUTF8 { l in lw_language_detect(f.baseAddress, f.count, l.baseAddress, l.count) }
        })
    }
}
