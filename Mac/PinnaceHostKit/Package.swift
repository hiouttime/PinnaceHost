// swift-tools-version: 6.2
import PackageDescription

let swiftSettings: [SwiftSetting] = [
  .enableUpcomingFeature("NonisolatedNonsendingByDefault"),
  .enableUpcomingFeature("InferIsolatedConformances"),
  .enableUpcomingFeature("MemberImportVisibility"),
]

// Mac-only host capabilities. Part of the open-source host, so it depends only on packages inside Host/.
let package = Package(
  name: "PinnaceHostKit",
  defaultLocalization: "en",
  platforms: [.macOS(.v15)],
  products: [
    .library(name: "PinnaceHostKit", targets: ["PinnaceHostKit"]),
  ],
  dependencies: [
    .package(path: "../../Apple/PinnaceCore"),
    .package(path: "../../Apple/PinnaceProtocol"),
  ],
  targets: [
    // CoreGraphics' private virtual display interfaces.
    .target(name: "CGVirtualDisplay"),
    // CoreSimulator's private interfaces, loaded when used.
    .target(name: "SimulatorBridge", linkerSettings: [.linkedFramework("IOKit")]),
    // Virtual display, screen capture and encoding, input, Touch Bar and window control.
    .target(
      name: "PinnaceHostKit",
      dependencies: [
        "CGVirtualDisplay",
        "SimulatorBridge",
        .product(name: "PinnaceCore", package: "PinnaceCore"),
        .product(name: "PinnaceProtocol", package: "PinnaceProtocol"),
      ],
      resources: [.process("Resources")],
      swiftSettings: swiftSettings
    ),
    .testTarget(
      name: "PinnaceHostKitTests",
      dependencies: [
        "PinnaceHostKit",
        .product(name: "PinnaceCore", package: "PinnaceCore"),
        .product(name: "PinnaceProtocol", package: "PinnaceProtocol"),
      ],
      swiftSettings: swiftSettings
    ),
  ]
)
