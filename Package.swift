// swift-tools-version:5.10
import Foundation
import PackageDescription

/// Rust static library from scripts/build-core.sh (linked by CLightWriteFFI).
let rustLibDir = URL(fileURLWithPath: #filePath).deletingLastPathComponent().appendingPathComponent("target/swift/release").path

let package = Package(
    name: "LightWrite",
    platforms: [.macOS(.v14)],
    targets: [
        .target(
            name: "CPCRE2",
            path: "Sources/CPCRE2",
            exclude: ["LICENCE.md", "deps"],
            sources: ["src"],
            publicHeadersPath: "include",
            cSettings: [
                .define("HAVE_CONFIG_H"),
                .define("PCRE2_CODE_UNIT_WIDTH", to: "8"),
                .define("PCRE2_STATIC"),
                .define("SUPPORT_UNICODE"),
                .define("SUPPORT_JIT"),
                .define("HAVE_STDINT_H"),
                .define("HAVE_INTTYPES_H"),
                .define("HAVE_LIMITS_H"),
                .define("HAVE_STRING_H"),
                .define("HAVE_STDLIB_H"),
                .define("HAVE_UNISTD_H"),
                .define("HAVE_BUILTIN_MUL_OVERFLOW"),
                .unsafeFlags(["-w"]),
            ]
        ),
        .target(
            name: "LightWriteCore",
            dependencies: ["CPCRE2", "CLightWriteFFI"],
            linkerSettings: [.linkedLibrary("iconv")]
        ),
        // The original Swift core, frozen: the reference for differential tests, benchmarks and
        // fixture generators while LightWriteCore moves onto the Rust core (docs/WINDOWS-PORT.md, stage 3).
        .target(
            name: "LightWriteCoreSwift",
            dependencies: ["CPCRE2"],
            linkerSettings: [.linkedLibrary("iconv")]
        ),
        .executableTarget(
            name: "LightWrite",
            dependencies: ["LightWriteCore"]
        ),
        .executableTarget(
            name: "LightWriteTests",
            dependencies: ["LightWriteCore"],
            path: "Tests/LightWriteTests"
        ),
        .executableTarget(
            name: "LightWriteCoreSwiftTests",
            dependencies: ["LightWriteCoreSwift"],
            path: "Tests/LightWriteCoreSwiftTests"
        ),
        .target(
            name: "CLightWriteFFI",
            path: "Sources/CLightWriteFFI",
            linkerSettings: [
                .unsafeFlags(["-L", rustLibDir]),
                .linkedLibrary("lightwrite_ffi"),
                .linkedLibrary("iconv"),
            ]
        ),
        .executableTarget(
            name: "LightWriteFFICheck",
            dependencies: ["LightWriteCore", "LightWriteCoreSwift"],
            path: "Tests/LightWriteFFICheck"
        ),
        .executableTarget(
            name: "SyntaxFixtures",
            dependencies: ["LightWriteCoreSwift"],
            path: "Tests/SyntaxFixtures"
        ),
        .executableTarget(
            name: "LightWriteBench",
            dependencies: ["LightWriteCore"],
            path: "Tests/LightWriteBench"
        ),
        // Same source as LightWriteBench (a symlink), built against the frozen Swift core.
        .executableTarget(
            name: "LightWriteBenchSwift",
            dependencies: ["LightWriteCoreSwift"],
            path: "Tests/LightWriteBenchSwift",
            swiftSettings: [.define("SWIFT_CORE")]
        ),
        .executableTarget(
            name: "LayoutFixtures",
            dependencies: ["LightWriteCoreSwift"],
            path: "Tests/LayoutFixtures"
        ),
        // Random edit sequences on LightWriteCore (Rust-backed) and LightWriteCoreSwift, compared step by step.
        .executableTarget(
            name: "LightWriteDiffTests",
            dependencies: ["LightWriteCore", "LightWriteCoreSwift"],
            path: "Tests/LightWriteDiffTests"
        ),
    ]
)
