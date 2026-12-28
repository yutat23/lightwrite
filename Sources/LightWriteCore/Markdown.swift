import CLightWriteFFI
import Foundation

/// An immutable rendering of one generation. Keep the Rust model, decode only visible pages.
public final class MarkdownPreview: @unchecked Sendable {
    public static let autoLimit = lw_markdown_auto_limit()
    public static let maxBytes = lw_markdown_max_bytes()

    public struct Image: Decodable, Sendable {
        public let src: String
        public let remote: Bool
        public let width: Int?

        public func data(document: URL?, clicked: Bool) throws -> Data {
            try output { ctx, cb in
                withString(document?.path ?? "") { path in
                    withString(src) { lw_markdown_image(path, $0, clicked, ctx, cb) }
                }
            }
        }
    }

    public struct Span: Decodable, Sendable {
        public let start, len, style, token: Int
        public let link: String?
        public let image: Image?
    }

    public struct Block: Decodable, Sendable {
        public enum Kind: String, Decodable, Sendable {
            case paragraph, heading, code, quote, list, tableHead, tableRow, rule
        }
        public let kind: Kind
        public let start, end, level: Int
        public let text: String
        public let spans: [Span]
        public let columns: [Int]
    }

    public struct Page: Decodable, Sendable {
        public let index, count: Int
        public let blocks: [Block]
    }

    public struct Heading: Decodable, Sendable {
        public let level, start: Int
        public let title: String
    }

    public struct Hit: Decodable, Sendable {
        public let start, offset, length: Int
    }

    private let raw: OpaquePointer

    public init(_ table: PieceTable, cancel: CancelToken) throws {
        var handle: OpaquePointer?
        let status = withExtendedLifetime(cancel) {
            table.withRaw { lw_markdown_parse($0, cancel.raw, &handle) }
        }
        guard status == LW_STATUS_OK, let handle else { throw CoreError.last(status) }
        raw = handle
    }

    deinit { lw_markdown_free(raw) }

    public func pageIndex(at source: Int) -> Int {
        withExtendedLifetime(self) { lw_markdown_page_index(raw, cSize(source)) }
    }

    public func page(_ index: Int) throws -> Page {
        let data = try withExtendedLifetime(self) {
            try output { lw_markdown_page(raw, cSize(index), $0, $1) }
        }
        return try JSONDecoder().decode(Page.self, from: data)
    }

    public var headingCount: Int {
        withExtendedLifetime(self) { lw_markdown_heading_count(raw) }
    }

    public func outline(first: Int = 0, step: Int = 1, limit: Int = Int.max) throws -> [Heading] {
        let data = try withExtendedLifetime(self) {
            try output { lw_markdown_outline(raw, cSize(first), cSize(step), cSize(limit), $0, $1) }
        }
        return try JSONDecoder().decode([Heading].self, from: data)
    }

    public func find(_ text: String, source: Int, offset: Int, backwards: Bool) throws -> Hit? {
        let data = try withExtendedLifetime(self) {
            try output { ctx, cb in
                withString(text) { lw_markdown_find(raw, $0, cSize(source), cSize(offset), backwards, ctx, cb) }
            }
        }
        return try JSONDecoder().decode(Hit?.self, from: data)
    }
}

extension TextModel {
    private struct MarkdownEdit: Decodable {
        let start, end, anchor, head: Int
        let text: String
    }

    public func applyMarkdown(_ command: String) throws {
        guard !isReadOnly else { return }
        let items = selections.map { LWSelection(anchor: cSize($0.anchor), head: cSize($0.head)) }
        let data = try output { ctx, cb in
            table.withRaw { t in
                withString(command) { lw_markdown_format(t, items, items.count, $0, ctx, cb) }
            }
        }
        let plan = try JSONDecoder().decode([MarkdownEdit].self, from: data)
        apply(plan.map { TextEdit($0.start..<$0.end, $0.text) }, kind: .other) { _ in
            plan.map { Selection(anchor: $0.anchor, head: $0.head) }
        }
    }
}
