// swift-tools-version: 6.2
import PackageDescription

// The Rust core (Host/Core) for Swift: the static libraries Core/ffi/build-apple.sh builds, and the Swift UniFFI
// generates to call them, with the protocol's messages and their codec. Run that script before the first build.
let package = Package(
  name: "PinnaceCore",
  platforms: [.iOS(.v26), .macOS(.v15)],
  products: [
    .library(name: "PinnaceCore", targets: ["PinnaceCore"]),
  ],
  targets: [
    .binaryTarget(name: "pinnace_ffiFFI", path: "pinnace_ffiFFI.xcframework"),
    .target(name: "PinnaceProtocolFFI", dependencies: ["pinnace_ffiFFI"]),
    .target(name: "PinnaceCore", dependencies: ["pinnace_ffiFFI", "PinnaceProtocolFFI"]),
    .testTarget(name: "PinnaceCoreTests", dependencies: ["PinnaceCore"]),
  ]
)
