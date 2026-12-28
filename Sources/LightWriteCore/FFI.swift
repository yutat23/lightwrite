import CLightWriteFFI
import Foundation

/// Error reported by the Rust core (the last error message of the failing call).
public struct CoreError: LocalizedError {
    public let status: Int32
    public let message: String
    public var errorDescription: String? { message }

    /// The error for `status` with this thread's last message.
    static func last(_ status: LWStatus) -> CoreError {
        CoreError(status: status, message: lw_last_error_message().map { String(cString: $0) } ?? "error \(status)")
    }
}

/// Converts a non-negative Swift offset or count for the C ABI (negative values become 0).
@inline(__always)
func cSize(_ v: Int) -> Int { max(0, v) }

extension RandomAccessCollection where Index == Int {
    /// Index of the first element for which `isBefore` is false; those where it is true come first.
    public func partitionPoint(_ isBefore: (Element) -> Bool) -> Int {
        var lo = startIndex, hi = endIndex
        while lo < hi {
            let mid = (lo + hi) / 2
            if isBefore(self[mid]) { lo = mid + 1 } else { hi = mid }
        }
        return lo
    }
}

/// Owns one Rust table handle.
final class TableBox: @unchecked Sendable {
    let raw: OpaquePointer
    init(_ raw: OpaquePointer) { self.raw = raw }
    deinit { lw_table_free(raw) }
}

/// Owns one Rust model handle.
final class ModelBox {
    let raw: OpaquePointer
    init(_ raw: OpaquePointer) { self.raw = raw }
    deinit { lw_model_free(raw) }
}
