// swift-tools-version: 6.2
import PackageDescription

let swiftSettings: [SwiftSetting] = [
  .enableUpcomingFeature("NonisolatedNonsendingByDefault"),
  .enableUpcomingFeature("InferIsolatedConformances"),
  .enableUpcomingFeature("MemberImportVisibility"),
]

// The wire format shared by the iOS client and the Mac host. It is part of the open-source host, so it must not
// depend on anything outside Host/. The messages and their codec are the Rust core's, from PinnaceCore, which this
// package re-exports; what is here is the Swift around them.
let package = Package(
  name: "PinnaceProtocol",
  defaultLocalization: "en",
  platforms: [.iOS(.v26), .macOS(.v15)],
  products: [
    .library(name: "PinnaceProtocol", targets: ["PinnaceProtocol"]),
    .library(name: "PinnaceCloudflare", targets: ["PinnaceCloudflare"]),
    .library(name: "PinnaceSigning", targets: ["PinnaceSigning"]),
  ],
  dependencies: [
    .package(path: "../PinnaceCore"),
  ],
  targets: [
    .target(
      name: "PinnaceProtocol",
      dependencies: ["PinnaceSigning", .product(name: "PinnaceCore", package: "PinnaceCore")],
      resources: [.process("Resources")],
      swiftSettings: swiftSettings
    ),
    .testTarget(name: "PinnaceProtocolTests", dependencies: ["PinnaceProtocol"], swiftSettings: swiftSettings),
    // The words around connecting from afar through the person's own Cloudflare account: what signing in allows,
    // what the plan's allowance has left, and Cloudflare's errors. The sign-in, the mailbox and TURN are the core's.
    .target(
      name: "PinnaceCloudflare",
      dependencies: ["PinnaceProtocol"],
      resources: [.process("Resources")],
      swiftSettings: swiftSettings
    ),
    // What the app is signed for. On its own, so an app extension can read it without the core.
    .target(name: "PinnaceSigning", swiftSettings: swiftSettings),
  ]
)
