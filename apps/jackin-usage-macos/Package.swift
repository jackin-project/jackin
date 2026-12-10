// swift-tools-version: 6.2
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation
import PackageDescription

// The environment variable asks for the FFI targets; they load only when what they point at exists, so the variable alone
// never stops the package from resolving.
let ffiArtifacts = ["Sources/JackinUsageBindings", "../../target/xcframework/JackinUsageFFI.xcframework"]
let ffiEnabled = Context.environment["JACKIN_USAGE_FFI"] != nil
    && ffiArtifacts.allSatisfy { FileManager.default.fileExists(atPath: "\(Context.packageDirectory)/\($0)") }

let ffiTargets: [Target] = ffiEnabled
    ? [
        .binaryTarget(
            name: "JackinUsageFFIBinary",
            path: "../../target/xcframework/JackinUsageFFI.xcframework"
        ),
        .target(
            name: "JackinUsageBindings",
            dependencies: ["JackinUsageFFIBinary"],
            path: "Sources/JackinUsageBindings",
            swiftSettings: [.swiftLanguageMode(.v5)]
        )
    ]
    : []

let ffiDependencies: [Target.Dependency] = ffiEnabled ? ["JackinUsageBindings"] : []

let package = Package(
    name: "JackinUsage",
    platforms: [
        .macOS(.v15)
    ],
    products: [
        .library(name: "JackinUsage", targets: ["JackinUsage"]),
        .executable(name: "JackinUsageApp", targets: ["JackinUsageApp"])
    ],
    dependencies: [
        .package(url: "https://github.com/sindresorhus/KeyboardShortcuts", from: "3.1.0")
    ],
    targets: ffiTargets + [
        .target(
            name: "JackinUsage",
            dependencies: ffiDependencies + [
                .product(name: "KeyboardShortcuts", package: "KeyboardShortcuts")
            ],
            path: "Sources/JackinUsage",
            resources: [.process("Resources")]
        ),
        .executableTarget(
            name: "JackinUsageApp",
            dependencies: ["JackinUsage"],
            path: "Sources/JackinUsageApp"
        ),
        .testTarget(
            name: "JackinUsageTests",
            dependencies: ["JackinUsage"],
            path: "Tests/JackinUsageTests"
        )
    ],
    swiftLanguageModes: [.v6]
)
