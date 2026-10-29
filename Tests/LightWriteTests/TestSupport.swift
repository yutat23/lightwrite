import Foundation

/// Minimal test harness (XCTest / swift-testing are unavailable with CommandLineTools only).
final class TestContext {
    static var failures = 0
    static var checks = 0
    static var current = ""
}

func check(_ condition: @autoclosure () -> Bool, _ message: @autoclosure () -> String = "",
           file: StaticString = #fileID, line: UInt = #line) {
    TestContext.checks += 1
    if !condition() {
        TestContext.failures += 1
        print("  ✗ [\(TestContext.current)] \(file):\(line) \(message())")
    }
}

func checkEqual<T: Equatable>(_ a: @autoclosure () -> T, _ b: @autoclosure () -> T, _ message: String = "",
                              file: StaticString = #fileID, line: UInt = #line) {
    let x = a(), y = b()
    check(x == y, "\(x) != \(y) \(message)", file: file, line: line)
}

func run(_ name: String, _ body: () throws -> Void) {
    TestContext.current = name
    let before = TestContext.failures
    let t0 = Date()
    do { try body() } catch {
        TestContext.failures += 1
        print("  ✗ [\(name)] threw \(error)")
    }
    let ms = Int(Date().timeIntervalSince(t0) * 1000)
    print(TestContext.failures == before ? "✓ \(name) (\(ms)ms)" : "✗ \(name)")
}

/// Deterministic PRNG for reproducible random tests.
struct SplitMix: RandomNumberGenerator {
    var state: UInt64
    mutating func next() -> UInt64 {
        state &+= 0x9E37_79B9_7F4A_7C15
        var z = state
        z = (z ^ (z >> 30)) &* 0xBF58_476D_1CE4_E5B9
        z = (z ^ (z >> 27)) &* 0x94D0_49BB_1331_11EB
        return z ^ (z >> 31)
    }
}
