import CLightWriteFFI
import Foundation

/// Calls `call` with a context and a callback that collects each string it receives.
func collectStrings(_ call: (UnsafeMutableRawPointer, LWBytesCallback) -> LWStatus) -> [String] {
    var out: [String] = []
    _ = withUnsafeMutablePointer(to: &out) { ctx in
        call(ctx) { ctx, p, n in
            ctx!.assumingMemoryBound(to: [String].self).pointee.append(String(decoding: UnsafeBufferPointer(start: p, count: n), as: UTF8.self))
        }
    }
    return out
}

public struct GrepOptions: Sendable {
    public var folder: URL
    /// Glob patterns for file names (`*.swift`). Empty means all files.
    public var filePatterns: [String]
    /// Glob patterns for file or folder names to skip.
    public var excludePatterns: [String]
    public var recursive: Bool
    public var search: SearchOptions
    /// nil = auto-detect per file.
    public var encoding: TextEncoding?
    public var maxHits: Int
    /// Also search hidden files and folders (dot files).
    public var includeHidden = false

    public static let defaultExcludes: [String] = collectStrings { lw_grep_default_excludes($0, $1) }

    public init(folder: URL, filePatterns: [String] = [], excludePatterns: [String] = GrepOptions.defaultExcludes,
                recursive: Bool = true, search: SearchOptions = SearchOptions(), encoding: TextEncoding? = nil,
                maxHits: Int = 100_000) {
        self.folder = folder; self.filePatterns = filePatterns; self.excludePatterns = excludePatterns
        self.recursive = recursive; self.search = search; self.encoding = encoding; self.maxHits = maxHits
    }

    /// Parses "*.swift; *.txt" style lists.
    public static func parsePatterns(_ s: String) -> [String] {
        var s = s
        return s.withUTF8 { p in collectStrings { lw_grep_parse_patterns(p.baseAddress, p.count, $0, $1) } }
    }
}

public struct GrepHit: Sendable {
    public var url: URL
    public var line: Int  // 1-based
    public var column: Int  // 1-based, in characters
    public var text: String  // the line (trimmed if very long)
    /// Match ranges in `text` (UTF-16 offsets), for highlighting.
    public var matches: [Range<Int>]
}

public struct GrepSummary: Decodable, Sendable {
    public var filesSearched = 0
    public var filesMatched = 0
    public var hits = 0
    public var skippedBinary = 0
    public var errors: [String] = []
    public var truncated = false
    public var cancelled = false
}

/// A prepared folder search, held by the Rust core.
public final class GrepSearch: @unchecked Sendable {
    public let options: GrepOptions
    let raw: OpaquePointer

    public init(options: GrepOptions, pattern: String) throws {
        self.options = options
        var out: OpaquePointer?
        var offset = 0
        let status = Self.withCOptions(options) { o in
            var pattern = pattern
            return pattern.withUTF8 { p in withUnsafePointer(to: o) { lw_grep_new($0, p.baseAddress, p.count, &out, &offset) } }
        }
        guard status == LW_STATUS_OK, let out else {
            throw RegexError(message: CoreError.last(status).message, offset: offset)
        }
        raw = out
    }

    deinit { lw_grep_free(raw) }

    private static func withCOptions<R>(_ o: GrepOptions, _ body: (LWGrepOptions) -> R) -> R {
        let folder = o.folder.withUnsafeFileSystemRepresentation { p in
            p.map { Array(UnsafeBufferPointer(start: UnsafeRawPointer($0).assumingMemoryBound(to: UInt8.self), count: strlen($0))) } ?? []
        }
        // Every string in one buffer, so all the views are made (and used) inside a single borrow.
        let patterns = o.filePatterns + o.excludePatterns
        var storage: [UInt8] = folder
        var spans: [Range<Int>] = []
        for p in patterns {
            let start = storage.count
            storage.append(contentsOf: p.utf8)
            spans.append(start..<storage.count)
        }
        return storage.withUnsafeBufferPointer { buf in
            let views = spans.map { r in LWStr(ptr: buf.baseAddress.map { $0 + r.lowerBound }, len: r.count) }
            return views.withUnsafeBufferPointer { v in
                let files = UnsafeBufferPointer(rebasing: v[0..<o.filePatterns.count])
                let excludes = UnsafeBufferPointer(rebasing: v[o.filePatterns.count...])
                return body(LWGrepOptions(
                    folder: LWStr(ptr: buf.baseAddress, len: folder.count),
                    file_patterns: files.baseAddress, file_pattern_count: files.count,
                    exclude_patterns: excludes.baseAddress, exclude_pattern_count: excludes.count,
                    recursive: o.recursive, include_hidden: o.includeHidden,
                    search: LWSearchOptions(regex: o.search.regex, case_sensitive: o.search.caseSensitive,
                                            whole_word: o.search.wholeWord),
                    encoding: o.encoding?.code ?? UInt8(LW_ENCODING_DETECT), max_hits: cSize(o.maxHits)))
            }
        }
    }

    private final class Callbacks {
        let onProgress: ((Int) -> Void)?
        let onHits: ([GrepHit]) -> Void
        var errors: [String] = []
        init(_ onProgress: ((Int) -> Void)?, _ onHits: @escaping ([GrepHit]) -> Void) {
            self.onProgress = onProgress
            self.onHits = onHits
        }
    }

    /// Runs synchronously (call it from a background queue). Files are searched by worker threads
    /// while the folder is still being walked; every callback comes on the calling thread, one
    /// file's hits at a time. Run each search once.
    public func run(cancel: CancelToken, onProgress: ((Int) -> Void)? = nil, onHits: @escaping ([GrepHit]) -> Void) -> GrepSummary {
        let callbacks = Callbacks(onProgress, onHits)
        var s = LWGrepSummary()
        let status = withExtendedLifetime((self, cancel, callbacks)) {
            lw_grep_run(raw, cancel.raw, Unmanaged.passUnretained(callbacks).toOpaque(),
                        { ctx, n in
                            Unmanaged<Callbacks>.fromOpaque(ctx!).takeUnretainedValue().onProgress?(n)
                        },
                        { ctx, path, pathLen, hits, n in
                            let c = Unmanaged<Callbacks>.fromOpaque(ctx!).takeUnretainedValue()
                            var cPath = [CChar](repeating: 0, count: pathLen + 1)
                            cPath.withUnsafeMutableBytes { $0.copyMemory(from: UnsafeRawBufferPointer(start: path, count: pathLen)) }
                            let url = URL(fileURLWithFileSystemRepresentation: cPath, isDirectory: false, relativeTo: nil)
                            c.onHits(UnsafeBufferPointer(start: hits, count: n).map { h in
                                GrepHit(url: url, line: h.line, column: h.column,
                                        text: String(decoding: UnsafeBufferPointer(start: h.text, count: h.text_len), as: UTF8.self),
                                        matches: UnsafeBufferPointer(start: h.matches, count: h.match_count).map { $0.start..<$0.end })
                            })
                        },
                        { ctx, p, n in
                            Unmanaged<Callbacks>.fromOpaque(ctx!).takeUnretainedValue().errors
                                .append(String(decoding: UnsafeBufferPointer(start: p, count: n), as: UTF8.self))
                        },
                        &s)
        }
        var summary = GrepSummary()
        if status != LW_STATUS_OK {
            summary.errors = [CoreError.last(status).message]
            return summary
        }
        summary.filesSearched = s.files_searched
        summary.filesMatched = s.files_matched
        summary.hits = s.hits
        summary.skippedBinary = s.skipped_binary
        summary.errors = callbacks.errors
        summary.truncated = s.truncated
        summary.cancelled = s.cancelled
        return summary
    }
}
