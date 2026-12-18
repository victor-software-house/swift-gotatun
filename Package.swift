// swift-tools-version: 6.4
import PackageDescription

// The compiler settings every target of this package shares.
// A target passes swiftSettings: sharedSwiftSettings, or appends its own settings to it.
let sharedSwiftSettings: [SwiftSetting] = [
    .enableUpcomingFeature("NonisolatedNonsendingByDefault"),
    .enableUpcomingFeature("InferIsolatedConformances"),
    .enableUpcomingFeature("ExistentialAny"),
    .enableUpcomingFeature("MemberImportVisibility"),
    .strictMemorySafety(),
    .treatAllWarnings(as: .error),
]

let package = Package(
    name: "swift-gotatun",
    platforms: [.macOS(.v26)],
    products: [
        .library(name: "GotaTun", targets: ["GotaTun"]),
    ],
    targets: [
        .binaryTarget(
            name: "CGotaTun",
            url: "https://github.com/victor-software-house/swift-gotatun/releases/download/core-94c1b5310ac7/CGotaTun.xcframework.zip",
            checksum: "fdefe9f3f2fa7cbf7b0721bb650f18fb6b8c2ec9d7d32db020e7ce9cab5f5286"
        ),
        .binaryTarget(
            name: "CGotaTunLinux",
            url: "https://github.com/victor-software-house/swift-gotatun/releases/download/core-94c1b5310ac7-musl/CGotaTunLinux.artifactbundle.zip",
            checksum: "1877c008c2f7287f394358d9c87a662b39342c4b1d1f7f8d0f1682d89f1ac604"
        ),
        .target(
            name: "GotaTun",
            dependencies: [
                .target(name: "CGotaTun", condition: .when(platforms: [.macOS])),
                .target(name: "CGotaTunLinux", condition: .when(platforms: [.linux])),
            ],
            swiftSettings: sharedSwiftSettings
        ),
        .testTarget(
            name: "GotaTunTests",
            dependencies: ["GotaTun"],
            swiftSettings: sharedSwiftSettings
        ),
    ]
)
