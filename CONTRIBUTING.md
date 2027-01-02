# Development & Contributing Guide

English | [简体中文](CONTRIBUTING.zh-CN.md)

Thanks for helping build Pinnace Host. Issues and pull requests are welcome in English or Chinese.

## Reporting Bugs & Security Issues

Open an [issue](https://github.com/hiouttime/PinnaceHost/issues) with:
- Host OS/version and device/app version;
- How the devices connect (same network, iCloud, Tailscale / Headscale, or Cloudflare);
- Steps taken, expected behavior, and actual behavior;
- Host logs if available (on macOS, filter Console.app by `PinnaceHost`; for camera issues, also `.pinnace.host.camera`). Review logs before posting, as they may contain device names and network addresses.

**Security issues** — anything that allows unauthorized pairing, connection, or screen unlock — must not be posted in public issues. Report them privately through [GitHub Security Advisories](https://github.com/hiouttime/PinnaceHost/security/advisories/new) instead.

---

## Architecture & Repository Layout

### Module Graph

```text
Protocol/v1.md (+ vectors/v1.json)
  │
  ▼
Core/ (pinnace-core — #![forbid(unsafe_code)])
  │   frames · P-256 identity · TLS 1.3 / QUIC (X25519MLKEM768) · ICE · PathGroup
  │   userspace Tailscale/Headscale · cross-platform remote path utilities
  ▼
Core/protocol/ (pinnace-protocol)
  │   deterministic CBOR codec · SPAKE2 pairing · bitrate control · NAT probe · Cloudflare D1/TURN
  ▼
Core/host/ (pinnace-host-common)
  │   connections, pairing & sessions for every host · trust · privacy cover · Opus audio
  │   cross-platform AgentHub & official coding-agent adapters (agents/)
  ├──► Windows/   Rust + Slint tray/setup UI + SudoVDA virtual display and usbip-win2 USB controller drivers
  ├──► Android/   Rust host daemon + Jetpack Compose APK/IME + app_process Java service
  ▼
Core/ffi/ (pinnace-ffi — UniFFI bindings)
  └──► Apple/     PinnaceCore (xcframework + Swift bindings) & PinnaceProtocol (+ PinnaceCloudflare)
         └──► Mac/   PinnaceHost menu bar app · PinnaceHostKit · PinnaceCamera · PinnaceMic
```

### Directory Structure

```text
Protocol/                     Authoritative wire protocol v1 specification (v1.md) & test vectors (vectors/v1.json)
Core/                         pinnace-core safe Rust transport, tailnet, ICE/QUIC, and path utilities
  protocol/                   pinnace-protocol: CBOR wire codec, SPAKE2 pairing, bitrate control, NAT & Cloudflare
  host/                       pinnace-host-common: shared session driver, trust, audio, remote access, and AgentHub
  ffi/                        pinnace-ffi: UniFFI bindings for Swift and Kotlin (build-apple.sh builds Apple xcframework)
  bindgen/                    Standalone uniffi-bindgen CLI crate
Apple/                        Shared Swift packages
  PinnaceCore/                Generated Swift package & xcframework wrapping pinnace-ffi
  PinnaceProtocol/            Swift protocol helpers, pairing schedule, the iCloud account (device list and signaling) & PinnaceCloudflare
Mac/                          macOS Host
  PinnaceHost.xcodeproj       Universal macOS menu bar app project (Apple silicon + Intel)
  PinnaceHost/                App lifecycle, MacSession, remote connectivity, device trust, setup & menu bar UI
  PinnaceHostKit/             Virtual displays, ScreenCaptureKit HEVC/AAC-ELD capture, input, menus, Touch Bar,
                              Xcode Simulator streaming (Portholes/Simulators/ + SimulatorBridge/), macOS agent hooks
  PinnaceCamera/              Core Media I/O camera system extension
  PinnaceMic/                 CoreAudio virtual microphone plug-in (with standalone test Harness/)
  Config/  scripts/           xcconfigs/entitlements; install.sh, package.sh, check-mic-driver.sh,
                              forget-displays.swift, check-localization.py
Windows/                      Windows Host in Rust + Slint UI, SudoVDA and usbip-win2 drivers, camera/
                              (the virtual camera's media source), network test probe/
Android/                      Android Host Gradle project: app/ (Compose + IME), core/ (Rust), platform/ (app_process)
```

Dependencies flow strictly one way: `Windows/` and `Android/` build on `Core/`, `Core/protocol/`, and `Core/host/`; on Apple platforms, `PinnaceHost` uses `PinnaceHostKit` and `PinnaceProtocol`, and `PinnaceProtocol` depends only on `PinnaceCore` and Apple system frameworks.

---

## Building from Source

### macOS

Requires **Xcode 27.2+** (Swift 6.2) and **Rust stable** from [rustup](https://rustup.rs):

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin aarch64-apple-ios aarch64-apple-ios-sim
git clone https://github.com/hiouttime/PinnaceHost.git
cd PinnaceHost
Mac/scripts/install.sh
```

- `Mac/scripts/install.sh` compiles the Rust core and macOS app, replaces `/Applications/PinnaceHost.app` in place with a consistent signature so macOS permissions carry over, and opens it.
- To build directly in Xcode, run `Core/ffi/build-apple.sh` once first (and after any `Core/` change) to generate `Apple/PinnaceCore`, then open `Mac/PinnaceHost.xcodeproj`. If `xcode-select` points to Command Line Tools, prefix raw `xcodebuild` and `swift` commands with `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` (scripts do this automatically).
- `Mac/scripts/package.sh` builds a Developer ID signed, notarized universal DMG in `Mac/.build/`.

**Local Signing (`Mac/Config/Local.xcconfig`, gitignored):**

Put your own signing team in `Mac/Config/Local.xcconfig`—never commit your personal team ID, bundle ID prefix, or OAuth client ID:

```xcconfig
DEVELOPMENT_TEAM = ABCDE12345
PINNACE_BUNDLE_ID_PREFIX = com.yourname
PINNACE_HOST_ENTITLEMENTS = $(SRCROOT)/Config/Local.entitlements
PINNACE_CLOUDFLARE_CLIENT_ID = your_oauth_client_id
```

- `com.apple.developer.system-extension.install` in your entitlements enables installing `PinnaceCamera` (requires a paid Apple Developer team and running the app from `/Applications`; macOS upgrades installed system extensions only when `CURRENT_PROJECT_VERSION` increases, which `install.sh` increments automatically). Check extension status via `systemextensionsctl list`.
- CloudKit container entitlements (`com.apple.developer.icloud-container-identifiers` and `com.apple.developer.icloud-services`) enable same-account iCloud trust; with the key-value store's (`com.apple.developer.ubiquity-kvstore-identifier`, the same value as the client's) they also enable iCloud P2P signaling.
- `PINNACE_CLOUDFLARE_CLIENT_ID` enables Cloudflare OAuth sign-in (embedded Tailscale / Headscale requires no extra flags).

### Windows

On Windows 10 or 11 with Rust stable and [NASM](https://www.nasm.us) on `PATH`, or at `$env:NASM`:

```powershell
winget install NASM.NASM   # then add its folder to PATH: C:\Program Files\NASM
cd Windows
cargo build --release
```

NASM builds the assembly of OpenH264, which encodes on PCs whose GPU doesn't; without it each picture takes two to three times as long, so an x86-64 build fails. OpenH264 isn't built again by itself once NASM is there: when the build stops for want of NASM, or at the end over the symbol `WelsCPUIdVerify`, run `cargo clean --release -p openh264-sys2` and build again.

The host runs only as its system service, which the virtual display, the lock screen and UAC prompts take. Opened as it is, the program shows the panel of the host installed on the PC, or the guide that installs it; `target\release\pinnace-host.exe --install` (as administrator) installs what was built without the guide. For tests alone, a build with `--features probe` also runs the host from a console, in your own session: `pinnace-host --console [--port N] [--pair] [--data-dir DIR] [--test-password PASSWORD]`, which `probe/` pairs with.

Set `PINNACE_CLOUDFLARE_CLIENT_ID` in the build or runtime environment to enable Cloudflare sign-in. Virtual displays use the SudoVDA driver in `Windows/drivers/sudovda/`; without it, the host captures the physical monitor. The device's microphone is an emulated USB microphone, plugged into the virtual USB controller in `Windows/drivers/usbip/`; without that, the host offers no microphone. `--install-drivers` installs both (as administrator). On Windows 11 the device's camera is a virtual camera, which needs no driver: its pictures come from the library in `Windows/camera/`, which the build puts inside the host and `--install` registers; without that, the host offers no camera.

To try a change, `cargo build --profile quick` runs as fast and builds again much faster; `--release` is for the builds people download (see `.cargo/config.toml`).

### Android

Requires Android SDK, NDK `30.0.16248370`, `cargo-ndk`, JDK 21, and `rustup target add aarch64-linux-android`:

```sh
cd Android
./gradlew :app:assembleDebug
scripts/run.sh --pair
```

The host runs without root as the `shell` user, started on-device via Wireless Debugging / Shizuku or over ADB with `scripts/run.sh`. Set `PINNACE_CLOUDFLARE_CLIENT_ID` at build time to enable Cloudflare sign-in.

---

## Wire Protocol & Testing

### Protocol Changes

[`Protocol/v1.md`](Protocol/v1.md) is authoritative: where an implementation disagrees with the spec, the spec wins. Except for video NAL units (parsed in place without extra copies, section 7), all messages and payloads use the single deterministic CBOR codec in `Core/protocol/src/codec`. See [`Core/README.md`](Core/README.md) for crate internals.

Any wire format change must update all of the following in the same pull request:
1. `Protocol/v1.md`;
2. The Rust codec in `Core/protocol/src/codec` (and `Core/src/wire.rs`), with Swift/Kotlin UniFFI bindings rebuilt;
3. Canonical examples in `Core/ffi/tests/vectors.rs` and regenerated `Protocol/vectors/v1.json`:
   ```sh
   (cd Core && PINNACE_WRITE_VECTORS=1 cargo test -p pinnace-ffi --test vectors vectors_file_is_what_the_encoders_write)
   ```
4. `Apple/PinnaceProtocol` wrappers and all host consumers.

### Running Tests

```sh
(cd Core && cargo test)                          # Rust transport, tailnet, codec, host admission & AgentHub
(cd Apple/PinnaceCore && swift test)             # Generated UniFFI Swift bindings
(cd Apple/PinnaceProtocol && swift test)         # Swift protocol wrappers & Cloudflare client
(cd Mac/PinnaceHostKit && swift test)            # macOS display, input, windowing & agent integration
Mac/scripts/check-mic-driver.sh                  # Test PinnaceMic CoreAudio plug-in without installing it
python3 Mac/scripts/check-localization.py        # Verify all 6 languages across String Catalogs and Swift files
```

For user-visible streaming, input, or windowing changes, test with a real client device as well.

---

## Code Conventions & Private macOS Interfaces

### Text & Localization

The host follows the system language with English as source and fallback, shipping in six languages: `en`, `zh-Hans`, `zh-Hant`, `ja`, `ru`, and `tr`.

- Keep interface strings in String Catalogs (`Mac/PinnaceHost/Localization/<Table>.xcstrings` or `Sources/<Target>/Resources/`) using manual `lowerCamelCase` keys and named placeholders (`%1$(name)@`), referenced via generated Swift symbols (`Text(.Panel.remoteAccess)`).
- Hosts never pre-word error prose for clients: send typed protocol cases (`Failure`, `ThreadState`) and let each app localize them. Pass host content (app/window/menu titles, agent output, OS error details) through as-is.
- Keep log messages in English, and run `python3 Mac/scripts/check-localization.py` before submitting text changes.

### Code Style

- Follow surrounding code: Swift 6 strict concurrency, 2-space indentation, ~120-column line target; `pinnace-core` forbids `unsafe` code.
- Write doc comments explaining *what* a type or function is for and anything non-obvious, rather than restating the code.
- Do not add analytics, telemetry, or first-party servers: Pinnace Host talks only to the user's devices and the user's own accounts.
- For anything larger than a small fix, open an issue first to align on the design, and keep each pull request focused on a single change.

### Private macOS System Interfaces

The macOS host relies on several unpublished system interfaces (declared in `Mac/PinnaceHostKit/Sources/CGVirtualDisplay`, `SimulatorBridge`, and `Mac/PinnaceHostKit/Sources/PinnaceHostKit/System/PrivateAPI.swift`), so it cannot be sandboxed or distributed on the Mac App Store. Keep this list updated when adding or removing private calls:

- `CGVirtualDisplay` (CoreGraphics) — per-session virtual Retina displays. Every virtual display reuses one of four fixed serial numbers so ColorSync never accumulates stale profiles (`sudo swift Mac/scripts/forget-displays.swift` cleans up profiles left by other tools).
- `SkyLight` — window notifications, window queries, off-screen window thumbnails, and `CGSCurrentCursorSeed` / `CGSSetConnectionProperty` to read hardware cursor shapes.
- `CoreDock` (`CoreDockSetAutoHideEnabled` and related calls) — holding Dock settings during a session.
- `_AXUIElementGetWindow` — mapping Accessibility elements to `CGWindowID`.
- `TCC` (`TCCAccessPreflight`, `TCCAccessRequest`) — checking and requesting system audio capture permission.
- `DFRFoundation` (`DFRTouchBarSimulatorCreate`) — populating Touch Bar items on Macs without a physical Touch Bar.
- `CoreSimulator` (`SimulatorBridge`) — headless Xcode Simulator framebuffer capture and direct touch/button injection.
- `login` (`SACLockScreenImmediate`) — relocking the Mac cleanly when a session ends.

## License

By contributing, you agree that your contributions are licensed under the [Apache License 2.0](LICENSE).
