// swift-tools-version: 6.2
import PackageDescription

let package = Package(
    name: "JackinUsage",
    platforms: [
        .macOS(.v15)
    ],
    products: [
        .library(name: "JackinUsage", targets: ["JackinUsage"])
    ],
    dependencies: [
        .package(url: "https://github.com/sindresorhus/KeyboardShortcuts", from: "3.1.0")
    ],
    targets: [
        .target(
            name: "JackinUsage",
            dependencies: [
                .product(name: "KeyboardShortcuts", package: "KeyboardShortcuts")
            ],
            path: "Sources/JackinUsage",
            exclude: ["Resources/Localizable.xcstrings"]
        ),
        .testTarget(
            name: "JackinUsageTests",
            dependencies: ["JackinUsage"],
            path: "Tests/JackinUsageTests"
        )
    ],
    swiftLanguageModes: [.v6]
)
