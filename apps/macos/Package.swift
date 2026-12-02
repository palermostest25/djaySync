// swift-tools-version:5.9
// djaySync macOS app (SwiftUI). Built into djaySync.app by
// scripts/build-macos.sh, which also bundles the Rust background agent.
import PackageDescription

let package = Package(
    name: "djaySync",
    platforms: [.macOS(.v14)],
    targets: [
        .executableTarget(
            name: "djaySync",
            path: "Sources/djaySync"
        ),
        .testTarget(name: "djaySyncTests", dependencies: ["djaySync"], path: "Tests/djaySyncTests"),
    ]
)
