import Foundation

/// SWAR helpers (8 bytes at a time) for the Swift line layout; removed with it in 3f1.
enum TextScan {
    @inline(__always) static func load64(_ p: UnsafePointer<UInt8>) -> UInt64 {
        UnsafeRawPointer(p).loadUnaligned(as: UInt64.self)
    }

    static let ones: UInt64 = 0x0101_0101_0101_0101
    static let highs: UInt64 = 0x8080_8080_8080_8080
    static let lows: UInt64 = 0x7F7F_7F7F_7F7F_7F7F

    /// Mask with the high bit set in each byte equal to zero.
    @inline(__always) static func zeroBytes(_ x: UInt64) -> UInt64 {
        let t = (x & lows) &+ lows
        return ~(t | x | lows)
    }
}
