import AppKit
import ImageIO
import LightWriteCore

/// Owned by a reader, scoped to its current page. Never retain the original image data.
final class MarkdownImages {
    typealias Image = MarkdownPreview.Image
    private static let queue: OperationQueue = {
        let q = OperationQueue()
        q.maxConcurrentOperationCount = 2
        q.qualityOfService = .userInitiated
        return q
    }()
    private var directory: URL?
    private var operations: [String: BlockOperation] = [:]
    private(set) var thumbnails: [String: CGImage] = [:]
    private(set) var failed = Set<String>()
    var pending: Bool { !operations.isEmpty }
    var changed: (() -> Void)?

    deinit { for op in operations.values { op.cancel() } }

    func reset() {
        for op in operations.values { op.cancel() }
        operations.removeAll()
        thumbnails.removeAll()
        failed.removeAll()
    }

    func show(_ page: MarkdownPreview.Page, document: URL?) {
        if directory != document?.deletingLastPathComponent() {
            reset()
            directory = document?.deletingLastPathComponent()
        }
        let images = page.blocks.lazy.flatMap(\.spans).compactMap(\.image).prefix(16)
        let wanted = Set(images.map(\.src))
        for (key, op) in operations where !wanted.contains(key) {
            op.cancel()
            operations.removeValue(forKey: key)
        }
        thumbnails = thumbnails.filter { wanted.contains($0.key) }
        failed.formIntersection(wanted)
        for image in images where !image.remote && document != nil && !failed.contains(image.src) {
            request(image, document: document, clicked: false)
        }
    }

    func request(_ image: Image, document: URL?, clicked: Bool) {
        let key = image.src
        guard clicked == image.remote, thumbnails[key] == nil, operations[key] == nil else { return }
        let op = BlockOperation()
        operations[key] = op
        op.addExecutionBlock { [weak self, weak op] in
            guard let op, !op.isCancelled else { return }
            let thumb = autoreleasepool { () -> CGImage? in
                guard let data = try? image.data(document: document, clicked: clicked), !op.isCancelled,
                      let input = CGImageSourceCreateWithData(data as CFData, nil),
                      let props = CGImageSourceCopyPropertiesAtIndex(input, 0, nil) as? [String: Any],
                      let w = props[kCGImagePropertyPixelWidth as String] as? Int,
                      let h = props[kCGImagePropertyPixelHeight as String] as? Int,
                      w > 0, h > 0, w <= 32_000_000 / h else { return nil }
                let options: [CFString: Any] = [
                    kCGImageSourceCreateThumbnailFromImageAlways: true,
                    kCGImageSourceCreateThumbnailWithTransform: true,
                    kCGImageSourceShouldCacheImmediately: true,
                    kCGImageSourceThumbnailMaxPixelSize: min(1024, max(w, h))
                ]
                return CGImageSourceCreateThumbnailAtIndex(input, 0, options as CFDictionary)
            }
            DispatchQueue.main.async { [weak self] in
                guard let self, self.operations[key] === op else { return }
                self.operations.removeValue(forKey: key)
                let used = self.thumbnails.values.reduce(0) { $0 + $1.bytesPerRow * $1.height }
                if let thumb, used + thumb.bytesPerRow * thumb.height <= 16 << 20 {
                    self.thumbnails[key] = thumb
                    self.failed.remove(key)
                } else {
                    self.failed.insert(key)
                }
                if !self.pending || clicked { self.changed?() }
            }
        }
        Self.queue.addOperation(op)
    }

    func attachment(_ image: Image, width: CGFloat, zoom: CGFloat, alt: String) -> NSTextAttachment? {
        guard let cg = thumbnails[image.src] else { return nil }
        let target = min(width, CGFloat(min(cg.width, image.width ?? cg.width)) * zoom)
        let size = NSSize(width: target, height: max(1, target * CGFloat(cg.height) / CGFloat(cg.width)))
        // AppKit can retain an attachment's drawing representation after the view closes.
        // Keep ownership of the decoded pixels confined to the current page.
        let bitmap = NSImage(size: size, flipped: false) { [weak cg] rect in
            guard let cg, let context = NSGraphicsContext.current?.cgContext else { return false }
            context.draw(cg, in: rect)
            return true
        }
        bitmap.cacheMode = .never
        bitmap.accessibilityDescription = alt
        let attachment = NSTextAttachment()
        attachment.attachmentCell = NSTextAttachmentCell(imageCell: bitmap)
        return attachment
    }
}

/// Each displayed image replaces its text fallback with one attachment character.
struct MarkdownImageOffsets {
    var collapsed: [NSRange] = []

    func toText(_ displayed: Int) -> Int {
        var pos = displayed
        for r in collapsed where pos > r.location { pos += r.length - 1 }
        return pos
    }

    func toView(_ original: Int, end: Bool = false) -> Int {
        var pos = original
        for r in collapsed where original > r.location {
            if original < NSMaxRange(r) { return pos - (original - r.location) + (end ? 1 : 0) }
            pos -= r.length - 1
        }
        return pos
    }
}
