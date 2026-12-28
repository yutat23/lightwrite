import CLightWriteFFI
import Foundation

func withString<T>(_ s: String, _ body: (LWStr) throws -> T) rethrows -> T {
    var s = s
    return try s.withUTF8 { try body(LWStr(ptr: $0.baseAddress, len: $0.count)) }
}

func output(_ call: (UnsafeMutableRawPointer, LWBytesCallback) -> LWStatus) throws -> Data {
    var data = Data()
    let status = withUnsafeMutablePointer(to: &data) { ctx in
        call(ctx) { ctx, bytes, count in
            if count > 0 { ctx!.assumingMemoryBound(to: Data.self).pointee = Data(bytes: bytes!, count: count) }
        }
    }
    guard status == LW_STATUS_OK else { throw CoreError.last(status) }
    return data
}

public enum TextTool: String, Sendable {
    case filter, filterNumbered, exclude, extract, count, csvToTsv, tsvToCsv, csvColumn, prettyJson, minifyJson, diff

    /// Use the snapshot's bytes directly. A large unedited file stays mapped while filtering.
    public func transform(_ table: PieceTable, range: Range<Int>? = nil, pattern: String = "", replacement: String = "",
                          options: SearchOptions = SearchOptions()) throws -> PieceTable {
        let opts = LWSearchOptions(regex: options.regex, case_sensitive: options.caseSensitive, whole_word: options.wholeWord)
        let scope = range ?? 0..<table.length
        guard scope.lowerBound >= 0, scope.upperBound <= table.length else {
            throw CoreError(status: LW_STATUS_INVALID_ARGUMENT, message: "選択範囲が正しくありません。")
        }
        let snapshot = TextSnapshot(table)
        var result: PieceTable?
        let status = withExtendedLifetime(snapshot) {
            let text = LWStr(ptr: snapshot.base + scope.lowerBound, len: scope.count)
            return withUnsafeMutablePointer(to: &result) { ctx in
                withString(rawValue) { name in
                    withString(pattern) { p in
                        withString(replacement) { r in
                            lw_transform(name, text, p, r, opts, ctx) { ctx, bytes, count in
                                ctx!.assumingMemoryBound(to: PieceTable?.self).pointee =
                                    PieceTable(bytes: UnsafeRawBufferPointer(start: bytes, count: count))
                            }
                        }
                    }
                }
            }
        }
        guard status == LW_STATUS_OK, let result else { throw CoreError.last(status) }
        return result
    }

}

public struct GrepChange: Decodable, Sendable {
    public let line: Int
    public let before, after: String
}

public struct GrepReplaceFile: Decodable, Sendable {
    private let path: String
    public var url: URL { URL(fileURLWithPath: path, isDirectory: false) }
    public let changes: [GrepChange]
}

private struct Preview: Decodable {
    let files: [GrepReplaceFile]
    let summary: GrepSummary
}

private func decode<T: Decodable>(_ type: T.Type, _ data: Data) throws -> T {
    let decoder = JSONDecoder()
    decoder.keyDecodingStrategy = .convertFromSnakeCase
    return try decoder.decode(type, from: data)
}

extension GrepSearch {
    public func previewReplace(_ replacement: String, cancel: CancelToken) throws -> GrepReplacePlan {
        var plan: OpaquePointer?
        let data = try withExtendedLifetime((self, cancel)) {
            try output { ctx, cb in
                withString(replacement) { lw_grep_preview(raw, $0, cancel.raw, &plan, ctx, cb) }
            }
        }
        guard let plan else { throw CoreError.last(LW_STATUS_INVALID_ARGUMENT) }
        do { return try GrepReplacePlan(raw: plan, preview: decode(Preview.self, data)) }
        catch { lw_grep_plan_free(plan); throw error }
    }
}

public final class GrepReplacePlan: @unchecked Sendable {
    private let raw: OpaquePointer
    public let files: [GrepReplaceFile]
    public let summary: GrepSummary

    fileprivate init(raw: OpaquePointer, preview: Preview) {
        self.raw = raw
        files = preview.files
        summary = preview.summary
    }

    deinit { lw_grep_plan_free(raw) }

    public func apply(selected: [Int], openFiles: [URL], cancel: CancelToken) throws -> GrepSummary {
        let paths = try JSONEncoder().encode(openFiles.map(\.path))
        let result = try withExtendedLifetime((self, cancel)) {
            try output { ctx, cb in
                paths.withUnsafeBytes { bytes in
                    let s = LWStr(ptr: bytes.bindMemory(to: UInt8.self).baseAddress, len: bytes.count)
                    return selected.withUnsafeBufferPointer { lw_grep_apply(raw, $0.baseAddress, $0.count, s, cancel.raw, ctx, cb) }
                }
            }
        }
        return try decode(GrepSummary.self, result)
    }
}
