// swift-tools-version: 5.9
import Foundation
import PackageDescription

let packageDir = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
let xcframeworkPath = packageDir.appendingPathComponent("RuneView.xcframework").path
let hasXCFramework = FileManager.default.fileExists(atPath: xcframeworkPath)

var runeViewDependencies: [Target.Dependency] = ["CRuneView"]
if hasXCFramework {
    runeViewDependencies.append(.target(name: "RuneViewBinary", condition: .when(platforms: [.iOS])))
}

var targets: [Target] = [
    .target(
        name: "CRuneView",
        path: "Sources/CRuneView",
        publicHeadersPath: "include"
    ),
    .target(
        name: "RuneView",
        dependencies: runeViewDependencies,
        path: "Sources/RuneView",
        linkerSettings: [
            .linkedFramework("UIKit", .when(platforms: [.iOS])),
            .linkedFramework("UniformTypeIdentifiers", .when(platforms: [.iOS])),
            .linkedFramework("PhotosUI", .when(platforms: [.iOS])),
            .linkedFramework("AuthenticationServices", .when(platforms: [.iOS])),
            .linkedFramework("SafariServices", .when(platforms: [.iOS])),
            .linkedFramework("QuartzCore", .when(platforms: [.iOS])),
            .linkedFramework("Metal", .when(platforms: [.iOS])),
            .linkedFramework("CoreText", .when(platforms: [.iOS])),
            .linkedFramework("CoreGraphics", .when(platforms: [.iOS])),
            .linkedFramework("CoreFoundation", .when(platforms: [.iOS])),
        ]
    ),
    .testTarget(
        name: "RuneViewTests",
        dependencies: ["RuneView"],
        path: "Tests/RuneViewTests"
    ),
]

if hasXCFramework {
    targets.append(
        .binaryTarget(
            name: "RuneViewBinary",
            path: "RuneView.xcframework"
        )
    )
}

let package = Package(
    name: "RuneView",
    platforms: [
        .iOS(.v15),
    ],
    products: [
        .library(
            name: "RuneView",
            targets: ["RuneView"]
        ),
    ],
    targets: targets
)
