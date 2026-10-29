import Foundation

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

    public static let defaultExcludes = [".git", ".svn", ".hg", "node_modules", ".build", "DerivedData", "Pods",
                                         "*.o", "*.a", "*.dylib", "*.so", "*.png", "*.jpg", "*.jpeg", "*.gif",
                                         "*.pdf", "*.zip", "*.gz", "*.dmg", "*.ico", "*.icns", ".DS_Store"]

    public init(folder: URL, filePatterns: [String] = [], excludePatterns: [String] = GrepOptions.defaultExcludes,
                recursive: Bool = true, search: SearchOptions = SearchOptions(), encoding: TextEncoding? = nil,
                maxHits: Int = 100_000) {
        self.folder = folder; self.filePatterns = filePatterns; self.excludePatterns = excludePatterns
        self.recursive = recursive; self.search = search; self.encoding = encoding; self.maxHits = maxHits
    }

    /// Parses "*.swift; *.txt" style lists.
    public static func parsePatterns(_ s: String) -> [String] {
        s.split(whereSeparator: { $0 == ";" || $0 == "," || $0 == " " }).map { String($0) }.filter { !$0.isEmpty && $0 != "*" && $0 != "*.*" }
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

public struct GrepSummary: Sendable {
    public var filesSearched = 0
    public var filesMatched = 0
    public var hits = 0
    public var skippedBinary = 0
    public var errors: [String] = []
    public var truncated = false
    public var cancelled = false
}

public final class GrepSearch: @unchecked Sendable {
    public let options: GrepOptions
    let regex: Regex
    private let lock = NSLock()
    private var summary = GrepSummary()

    public init(options: GrepOptions, pattern: String) throws {
        self.options = options
        regex = try Regex(pattern, options: options.search)
    }

    /// Runs synchronously (call from a background queue). Files are searched in batches while the
    /// folder is still being walked, so results stream in. Callbacks come from worker threads.
    public func run(cancel: CancelToken, onProgress: ((Int) -> Void)? = nil, onHits: @escaping ([GrepHit]) -> Void) -> GrepSummary {
        var batch: [URL] = []
        batch.reserveCapacity(256)
        let walked = walkFiles(cancel: cancel) { url in
            batch.append(url)
            if batch.count >= 256 {
                search(batch, cancel: cancel, onHits: onHits)
                batch.removeAll(keepingCapacity: true)
                onProgress?(filesSearched)
            }
            return !cancel.isCancelled && !limitReached
        }
        if walked { search(batch, cancel: cancel, onHits: onHits) }
        onProgress?(filesSearched)
        lock.lock()
        defer { lock.unlock() }
        summary.cancelled = cancel.isCancelled
        if summary.hits >= options.maxHits { summary.truncated = true }
        return summary
    }

    private var filesSearched: Int { lock.lock(); defer { lock.unlock() }; return summary.filesSearched }
    private var limitReached: Bool { lock.lock(); defer { lock.unlock() }; return summary.hits >= options.maxHits }

    private func search(_ files: [URL], cancel: CancelToken, onHits: @escaping ([GrepHit]) -> Void) {
        guard !files.isEmpty else { return }
        var next = 0
        let workers = max(1, min(ProcessInfo.processInfo.activeProcessorCount, 8, files.count))
        DispatchQueue.concurrentPerform(iterations: workers) { _ in
            let matcher = regex.makeMatcher()
            while true {
                lock.lock()
                let i = next
                next += 1
                let stop = summary.hits >= options.maxHits
                lock.unlock()
                if i >= files.count || cancel.isCancelled || stop { return }
                let hits = searchFile(files[i], matcher: matcher, cancel: cancel)
                lock.lock()
                summary.filesSearched += 1
                var found = hits
                if !hits.isEmpty {
                    summary.filesMatched += 1
                    let room = max(0, options.maxHits - summary.hits)
                    if found.count > room { found = Array(found.prefix(room)); summary.truncated = true }
                    summary.hits += found.count
                }
                lock.unlock()
                if !found.isEmpty { onHits(found) }
            }
        }
    }

    /// Walks the folder calling `visit` for each candidate file; returns false if `visit` stopped it.
    @discardableResult
    func walkFiles(cancel: CancelToken, _ visit: (URL) -> Bool) -> Bool {
        let keys: [URLResourceKey] = [.isDirectoryKey, .isRegularFileKey, .isSymbolicLinkKey]
        var opts: FileManager.DirectoryEnumerationOptions = [.skipsPackageDescendants]
        if !options.recursive { opts.insert(.skipsSubdirectoryDescendants) }
        if !options.includeHidden { opts.insert(.skipsHiddenFiles) }
        guard let e = FileManager.default.enumerator(at: options.folder, includingPropertiesForKeys: keys, options: opts,
                                                     errorHandler: { [weak self] url, error in
                                                         self?.lock.lock(); self?.summary.errors.append("\(url.path): \(error.localizedDescription)"); self?.lock.unlock()
                                                         return true
                                                     }) else { return true }
        for case let url as URL in e {
            if cancel.isCancelled { return false }
            let name = url.lastPathComponent
            let v = try? url.resourceValues(forKeys: Set(keys))
            if options.excludePatterns.contains(where: { GrepSearch.glob($0, name) }) {
                if v?.isDirectory == true { e.skipDescendants() }
                continue
            }
            guard v?.isRegularFile == true, v?.isSymbolicLink != true else { continue }
            if !options.filePatterns.isEmpty && !options.filePatterns.contains(where: { GrepSearch.glob($0, name) }) { continue }
            if GrepSearch.isDataless(url) { continue }  // iCloud placeholder: reading would download it
            if !visit(url) { return false }
        }
        return true
    }

    /// Files evicted to iCloud are "dataless"; reading them triggers a download.
    static func isDataless(_ url: URL) -> Bool {
        var st = stat()
        guard lstat(url.path, &st) == 0 else { return false }
        return st.st_flags & 0x4000_0000 != 0  // SF_DATALESS
    }

    /// All candidate files (used by tests).
    func collectFiles(cancel: CancelToken) -> [URL] {
        var out: [URL] = []
        walkFiles(cancel: cancel) { out.append($0); return true }
        return out
    }

    static func glob(_ pattern: String, _ name: String) -> Bool {
        fnmatch(pattern, name, FNM_CASEFOLD) == 0
    }

    /// Reads a file in chunks aligned to line boundaries and returns its matching lines.
    func searchFile(_ url: URL, matcher: Matcher, cancel: CancelToken) -> [GrepHit] {
        let fd = open(url.path, O_RDONLY)
        guard fd >= 0 else { return [] }
        defer { close(fd) }
        var st = stat()
        let fileSize = fstat(fd, &st) == 0 ? Int(st.st_size) : 0
        // Read buffer sized to the file (most files are small), at most 8MB per read.
        let chunkSize = max(4096, min(8 << 20, fileSize + 1))
        var raw = [UInt8](repeating: 0, count: chunkSize)
        var hits: [GrepHit] = []
        var carry: [UInt8] = []  // incomplete last line (UTF-8)
        var lineBase = 1
        var converter: IconvConverter?
        var encoding = options.encoding
        var first = true
        while !cancel.isCancelled {
            let n = raw.withUnsafeMutableBytes { read(fd, $0.baseAddress, chunkSize) }
            if n < 0 { break }
            let final = n == 0
            var chunk: [UInt8] = []
            if n > 0 {
                var start = 0
                if first {
                    first = false
                    let (detected, bom) = raw.withUnsafeBufferPointer { EncodingDetector.detect($0.baseAddress!, min(n, 1 << 20)) }
                    if encoding == nil { encoding = detected }
                    if bom && encoding == detected { start = detected.bom.count }
                    if encoding != .utf16LE && encoding != .utf16BE && raw[0..<min(n, 8192)].contains(0) {
                        lock.lock(); summary.skippedBinary += 1; lock.unlock()
                        return []
                    }
                    if encoding != .utf8 {
                        converter = IconvConverter(from: encoding!.iconvName, to: "UTF-8", replacement: [0xEF, 0xBF, 0xBD], skipUnit: encoding!.unitSize)
                    }
                }
                raw.withUnsafeBufferPointer { p in
                    let slice = UnsafeBufferPointer(rebasing: p[start..<n])
                    if let converter { converter.convert(slice, final: false) { chunk.append(contentsOf: $0) } } else { chunk.append(contentsOf: slice) }
                }
            } else if let converter {
                converter.convert(UnsafeBufferPointer(start: nil, count: 0), final: true) { chunk.append(contentsOf: $0) }
            }
            var data = carry
            data.append(contentsOf: chunk)
            carry.removeAll()
            if !final, let lastLF = data.lastIndex(of: 10) {
                carry = Array(data[(lastLF + 1)...])
                data.removeSubrange((lastLF + 1)...)
            } else if !final {
                carry = data
                continue
            }
            searchBuffer(data, url: url, lineBase: &lineBase, matcher: matcher, cancel: cancel, into: &hits)
            if final || hits.count >= options.maxHits { break }
        }
        return hits
    }

    private func searchBuffer(_ data: [UInt8], url: URL, lineBase: inout Int, matcher: Matcher, cancel: CancelToken, into hits: inout [GrepHit]) {
        data.withUnsafeBufferPointer { p in
            guard let base = p.baseAddress, p.count > 0 else { return }
            var countedTo = 0
            var line = lineBase
            var lastLineStart = -1
            matcher.forEachMatch(base, length: p.count, in: 0..<p.count, shouldStop: { cancel.isCancelled }) { m in
                let r = m.range
                if r.lowerBound >= p.count { return false }
                line += TextScan.countByte(10, base + countedTo, r.lowerBound - countedTo)
                countedTo = r.lowerBound
                var ls = r.lowerBound
                while ls > 0 && base[ls - 1] != 10 { ls -= 1 }
                var le = r.lowerBound
                while le < p.count && base[le] != 10 { le += 1 }
                let textEnd = min(le, ls + 2000)
                var textBytes = Array(UnsafeBufferPointer(start: base + ls, count: textEnd - ls))
                if textBytes.last == 13 { textBytes.removeLast() }
                let prefixU16 = String(decoding: UnsafeBufferPointer(start: base + ls, count: r.lowerBound - ls), as: UTF8.self).utf16.count
                let matchU16 = String(decoding: UnsafeBufferPointer(start: base + r.lowerBound, count: min(r.upperBound, textEnd) - r.lowerBound), as: UTF8.self).utf16.count
                let mr = prefixU16..<(prefixU16 + max(matchU16, 0))
                if ls == lastLineStart, !hits.isEmpty {
                    hits[hits.count - 1].matches.append(mr)
                } else {
                    hits.append(GrepHit(url: url, line: line, column: prefixU16 + 1,
                                        text: String(decoding: textBytes, as: UTF8.self), matches: [mr]))
                    lastLineStart = ls
                }
                return hits.count < options.maxHits
            }
            lineBase = line + TextScan.countByte(10, base + countedTo, p.count - countedTo)
        }
    }
}
