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
            name: "LightWriteCore",
            dependencies: ["CLightWriteFFI"]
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
        .target(
            name: "CLightWriteFFI",
            path: "Sources/CLightWriteFFI",
            linkerSettings: [
                .unsafeFlags(["-L", rustLibDir]),
                .linkedLibrary("lightwrite_ffi"),
            ]
        ),
        .executableTarget(
            name: "LightWriteBench",
            dependencies: ["LightWriteCore"],
            path: "Tests/LightWriteBench"
        ),
    ]
)
