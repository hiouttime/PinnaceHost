<div align="center">

<img src=".github/icon.png" width="128" height="128" alt="Pinnace Host icon">

# Pinnace Host

**The remote desktop server behind [Pinnace](https://pinnace.app), for Mac, Windows and Android.**

English | [简体中文](README.zh-CN.md)

[![License](https://img.shields.io/badge/license-Apache%202.0-blue)](LICENSE)
![macOS 15+](https://img.shields.io/badge/macOS-15%2B-black?logo=apple)
![Apple silicon | Intel](https://img.shields.io/badge/Mac-Apple%20silicon%20%7C%20Intel-555)
![Swift 6.2](https://img.shields.io/badge/Swift-6.2-F05138?logo=swift&logoColor=white)
![Rust](https://img.shields.io/badge/Rust-stable-B7410E?logo=rust)

</div>

Pinnace Host is the desktop server for the [Pinnace App](https://pinnace.app). It runs on Mac, Windows and Android. The
Mac host is the most complete, and the only one with released builds; see [Platforms](#platforms).

Pinnace is remote desktop software built around touch, from pocket screens to tablets and foldables. Its interactions
and interface make working on your computer from a mobile device feel natural rather than cramped.

We open-sourced Pinnace Host and its wire protocol so you can use it with peace of mind, knowing that we don't, and
never will, capture or collect your screen or what you do. Audit every line, or build and run it yourself.

## Platforms

Only the Mac host has released builds. The Windows and Android hosts are built from source for now.

| | Mac | Windows | Android |
| --- | --- | --- | --- |
| Status | [Released](https://github.com/hiouttime/PinnaceHost/releases) | Built from source; no release yet | Built from source; no release yet; not yet tested on a real phone |
| Requires | macOS 15 or later | Windows 10 or 11 | Android 14 or later, no root |
| Video | HEVC; HDR and 4:4:4 on Apple silicon | H.264 or HEVC on the GPU; H.264 in software as a fallback | H.264 or HEVC |
| Sound | ✓ | ✓ (Opus) | ✓ |
| Text input | ✓ | ✓ | ✓ |
| Clipboard (text) | ✓ | ✓ | ✓ |
| Launcher | ✓ | ✓ | ✓ |
| Menu bar | ✓ | ✓ | — |
| Privacy cover | ✓ | ✓ | ✓ |
| Unlock | ✓ | ✓ when available | ✓ |
| Microphone | ✓ | ✓ when a loopback device is installed | — |
| Camera, files, Touch Bar, coding agents | ✓ | — | — |
| Remote access | iCloud, Tailscale / Headscale, Cloudflare | Cloudflare, Tailscale | Not yet |

## Features on Mac

- **1:1 Retina display for each session.** The host makes a virtual display fitted to your device's viewport and
  streams it in low-latency HEVC (up to HDR and 4:4:4 chroma on Apple silicon), so text is sharp without pinch-zooming,
  terminal columns wrap to your screen, and your desk monitors keep their layout. In Picture in Picture, the stream
  steps down smoothly to 1 fps without reconfiguring capture while keeping audio live.
- **Windowed, full-screen and extended.** Windowed shows the stream in a window below the menu bar. Full screen shows
  the whole Mac desktop and covers the Mac's own displays. Extended shows the same desktop with the Mac's displays left
  in view.
- **Quick rail and modifier keys.** ⌘C and ⌘V a tap away, plus the full ⌃ ⌥ ⌘ row for shortcuts, ⌃C in a terminal, or
  stepping through code.
- **Clipboard.** Text copied on the Mac goes to the device, and text copied on the device lands on the Mac, up to
  128 KiB each way.
- **Native menus, Dock menus and Touch Bar.** The front app's menu bar, Dock right-click menus, and Touch Bar (buttons,
  sliders and tab previews) come across as native touch controls.
- **Native input and dictation.** Type with your device's own keyboard, autocorrect, voice dictation and input methods,
  中文 and 日本語 included; the keyboard follows text focus on the Mac automatically, and text lands straight in the
  focused field.
- **Pointer drawn on the device.** The stream leaves the pointer out. The device draws it where the pointer is, in the
  Mac's own shape.
- **Windows and Dock in one drawer.** Live thumbnails of every open window beside the Dock; tap one and it fills your
  screen.
- **Coding agents without streaming a screen.** Browse and drive **Codex** and **Claude Code** threads directly over a
  lightweight encrypted connection — read diffs and command output, send prompts, answer questions, and approve tool
  calls from your phone or tablet.
- **Sound.** The Mac's system audio plays on your device while muting the Mac's own speakers.
- **Files from the device.** Files sent from the device are kept in the Mac's Downloads folder, numbered if the name
  is taken.
- **The device as the Mac's microphone.** An optional "Pinnace Microphone" driver is installed from the setup window,
  with an administrator's password. Core Audio restarts when it is installed, so the Mac's sound stops for a moment. The
  device records only while a Mac app is recording from it.
- **Unlock and approve prompts from your device.** Unlock a locked Mac remotely, and answer macOS Touch ID / password
  prompts (including Safari and Passwords lock prompts) straight from your device with Face ID. Leaving a session
  restores windows and locks the Mac at once; a dropped connection stays covered for a minute so you can reconnect
  seamlessly.
- **Privacy screen.** While you are connected, the Mac's physical displays switch to a pure black privacy screen so no
  one at the desk sees your session.
- **iPhone as a camera.** The optional "Pinnace Camera" system extension puts your iPhone's lenses into FaceTime, Zoom
  and every other camera app on the Mac.
- **Connects from anywhere.** On the same network your device finds the Mac automatically. Away from home, devices
  connect directly via P2P hole-punching over your iCloud account, through an embedded userspace **Tailscale /
  Headscale** node (no system VPN required, with official or custom DERP fallback), or via a mailbox and TURN relay in
  your own **Cloudflare** account.
- **Signed idle & remote updates.** Checks GitHub Releases when idle, verifies the Apple designated code-signing
  requirement against itself before replacing the app, and lets an already-trusted device trigger a one-tap host update
  remotely when versions differ.

## Install on Mac

1. Download `PinnaceHost-<version>.dmg` from [Releases](https://github.com/hiouttime/PinnaceHost/releases), open it,
   and drag Pinnace Host to Applications.
2. Open Pinnace Host and follow its setup window (see [Getting started](#getting-started)).

Requires a Mac running macOS 15 or later, Apple silicon or Intel. An Intel Mac streams SDR 4:2:0 HEVC (without HDR or
4:4:4 chroma).

Releases come in two channels. A `vX.Y.Z` release is stable. A `vX.Y.Z-beta.N` release is a test build, marked as a
pre-release. Each build updates itself only within its own channel: a test build installs newer test builds, and a
stable build installs newer stable releases. There is no switch, so to change channel, install a DMG from the other
channel by hand.

## Getting started

The first time Pinnace Host opens on the Mac, its setup window walks through three steps:

1. **Grant permissions.**
   - **Accessibility**, to click, scroll and type, track text focus, read menus and the Touch Bar, and place windows.
   - **Screen Recording**, to stream your device's virtual display and show window previews.
   - **Audio capture**, to send the Mac's sound to your device.

   The setup window opens each pane in System Settings with a small drag source for Pinnace Host. The same step offers
   two optional extras: the camera extension, which you allow in System Settings › General › Login Items & Extensions,
   and the microphone driver, which asks for an administrator's password.
2. **Add a device.** Install Pinnace from [pinnace.app](https://pinnace.app) and pair it with this Mac. It asks for
   the Mac's login password once; devices signed in to the same iCloud account or Tailnet user are trusted without
   typing a pairing code.
3. **Choose how to connect.** The local network works out of the box, and devices on the same iCloud account try direct
   P2P hole-punching automatically. For reliable access across strict networks and firewalls, sign in to **Tailscale**
   (or a self-hosted **Headscale** server) right inside Pinnace Host, or connect your own **Cloudflare** account (the
   host shows the exact D1 mailbox and Realtime TURN resources it creates before signing in).

After that Pinnace Host lives in the menu bar, where you can see connected devices, check for updates, pair a new
device, or reopen setup.

## Privacy

Your devices talk to each other directly, and every remote channel runs inside an account of your own — with zero
Pinnace accounts or central servers.

- **Encrypted end to end.** Device and Mac talk TLS 1.3 or QUIC on port 5988 (with hybrid post-quantum key exchange)
  and accept each other only by device key, pinned at pairing. Every byte of video, audio, input, camera and coding
  agent threads travels inside that encrypted channel, relayed or not.
- **Your password stays between your devices.** A trusted device sends the Mac's login password inside the encrypted
  channel to unlock the screen or fill a macOS authentication prompt; the Mac verifies it against macOS login services
  and never stores plaintext on disk. Wrong passwords are slowed down. When pairing, three wrong passwords in a row from
  all devices together stop further checks until Pinnace Host is relaunched. When unlocking, three wrong passwords from
  one device make that device wait 10 seconds, and each further wrong one doubles the wait, up to an hour.
- **Your own iCloud.** Trusted device keys and P2P wakeup signals live in the CloudKit *private* database of your
  personal Apple Account, readable only by your own devices.
- **Your own Tailscale or Headscale.** The embedded userspace Tailnet node connects directly to your Tailscale account
  or Headscale server without installing a system-wide VPN, falling back to DERP relays with end-to-end encryption
  intact.
- **Your own Cloudflare.** When enabled, remote signaling (a D1 database) and TURN relay credentials (Realtime TURN)
  live inside *your* Cloudflare account via OAuth + PKCE, with tokens kept in the Mac's Keychain. Direct NAT traversal
  queries public STUN servers only for external address mappings.
- **Camera only when used.** Your iPhone's camera turns on strictly while a Mac app is actively reading "Pinnace
  Camera".
- **Visible at the Mac.** While connected, the privacy screen informs anyone at the desk that the Mac is in remote use,
  and the menu bar shows active connections.

## Development

### Mac

You need Xcode 27.2 or later and Rust stable from [rustup](https://rustup.rs), with the Apple targets (both Mac targets
for the universal host binary, and the iOS targets for the shared `PinnaceCore` package):

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin aarch64-apple-ios aarch64-apple-ios-sim
git clone https://github.com/hiouttime/PinnaceHost.git
cd PinnaceHost
Mac/scripts/install.sh
```

`install.sh` builds the Rust core and the app, installs it to `/Applications/PinnaceHost.app`, and launches it. Running
it again replaces the app in place with the same signature so macOS permissions carry over. `Mac/scripts/package.sh`
builds a Developer ID signed, notarized universal DMG in `Mac/.build/`.

To work in Xcode, run `Core/ffi/build-apple.sh` once first (and again after changing `Core/`), since `PinnaceCore`'s
`xcframework` and generated Swift bindings are build outputs. Then open `Mac/PinnaceHost.xcodeproj`. If `xcode-select`
points at the Command Line Tools, prefix Xcode and SwiftPM commands with
`DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer`; the scripts already do this.

### Signing (Mac)

Put your own Apple team in `Mac/Config/Local.xcconfig` (gitignored):

```
DEVELOPMENT_TEAM = ABCDE12345
PINNACE_BUNDLE_ID_PREFIX = com.yourname
PINNACE_HOST_ENTITLEMENTS = $(SRCROOT)/Config/Local.entitlements
PINNACE_CLOUDFLARE_CLIENT_ID = …
```

The last two are optional, enabling capabilities tied to your own developer and cloud accounts:

- `com.apple.developer.system-extension.install` in your entitlements installs the camera extension. It requires a paid
  Apple Developer team whose provisioning profile includes System Extension; `install.sh` passes
  `-allowProvisioningUpdates` so Xcode can provision it automatically.
- An iCloud container with CloudKit (`com.apple.developer.icloud-container-identifiers` and
  `com.apple.developer.icloud-services`) enables zero-code trust and P2P signaling across devices on your iCloud
  account.
- `PINNACE_CLOUDFLARE_CLIENT_ID` enables Cloudflare OAuth sign-in with an OAuth client of your own; see
  `Mac/Config/PinnaceHost.xcconfig`. (Embedded Tailscale / Headscale sign-in works without extra build flags.) The
  Windows host takes it from the environment instead, as it is built or run.

### Windows

In `Windows/`, run `cargo build --release` on a Windows PC with Rust stable. Set `PINNACE_CLOUDFLARE_CLIENT_ID` in the
environment, as the build or the host runs, to enable Cloudflare sign-in; Tailscale and Headscale sign-in need nothing
extra. The virtual display uses the SudoVDA driver in `Windows/drivers/sudovda/`. Without it, the host streams the PC's
own monitor.

### Android

One APK, built with Gradle and cargo-ndk. You need the Android SDK with NDK 30.0.16248370, cargo-ndk, and the
`aarch64-linux-android` Rust target. In `Android/`, run `./gradlew :app:assembleDebug`, then `scripts/run.sh` to start
the host; `scripts/run.sh --pair` also opens a pairing window. The host runs as the shell user, started through Shizuku
or the phone's own wireless debugging, so the phone needs no root. It has not been tested on a real phone yet.

### Tests

```sh
(cd Apple/PinnaceProtocol && swift test)         # Swift protocol wrappers and Cloudflare client
(cd Mac/PinnaceHostKit && swift test)            # Mac-side display, input, windowing and agent pieces
(cd Core && cargo test)                          # Rust transport, Tailnet and codec against shared vectors
```

### Protocol

[`Protocol/v1.md`](Protocol/v1.md) is the wire protocol between client and Mac, and it is authoritative: where an
implementation disagrees with it, the spec wins. Control messages use CBOR alongside dedicated video, audio, input,
report and blob channels, plus a `version = 0` bootstrap stream for signed remote host updates.

Every message and payload is encoded and decoded by one shared implementation — the codec in the Rust core
(`Core/ffi/src/codec`), called via UniFFI — except for video packet NAL units, which each end parses directly without
extra copies (section 7 of the spec). [`Protocol/vectors/v1.json`](Protocol/vectors/v1.json) holds canonical examples
of every wire form and of every message case, written by the Rust codec
(`PINNACE_WRITE_VECTORS=1 cargo test -p pinnace-ffi --test vectors vectors_file_is_what_the_encoders_write` in `Core`)
and verified by both Swift and Rust test suites. [`Core/README.md`](Core/README.md) documents the Rust core.

### Camera extension

`Mac/PinnaceCamera/` is a Core Media I/O camera system extension bundled inside the app. The host feeds it decoded
frames through its sink stream; when idle, it renders a placeholder frame. It installs only on request from the setup
window:

- the app must run from `/Applications` (`install.sh` places it there; DerivedData builds cannot install system
  extensions);
- macOS upgrades an installed system extension only when `CURRENT_PROJECT_VERSION` increases, which `install.sh` stamps
  automatically. A replaced or removed extension may remain loaded until macOS restarts.

Run `systemextensionsctl list` to inspect installed extensions; view extension logs in Console.app.

### Layout

```
Core/                         pinnace-core in safe Rust: frames, P-256 keys, TLS 1.3 / QUIC, ICE, PathGroup and
                              embedded userspace Tailscale / Headscale; ffi/ exposes UniFFI bindings and the CBOR codec
  host/                       pinnace-host-common: trust, pairing, admission, connection limits, the privacy cover
                              rule and Opus sound, shared by the Windows and Android hosts (the Mac host does the same in Swift)
Protocol/                     wire protocol v1 specification and shared test vectors
Apple/                        Swift packages shared by the Mac host and the Apple clients
  PinnaceCore/                the Rust core packaged for Swift by Core/ffi/build-apple.sh
  PinnaceProtocol/            Swift wrappers around the wire protocol and Cloudflare signaling/TURN
    PinnaceProtocol/          re-exported codec types, pairing schedule, device identity and mailbox models
    PinnaceCloudflare/        Cloudflare OAuth, D1 signaling mailbox and Realtime TURN credentials
Mac/                          the macOS host
  PinnaceHost.xcodeproj       the menu bar app's Xcode project
  PinnaceHost/                the macOS app
    App/                      app lifecycle, menu bar scene, setup window and HostUpdater
    Session/                  HostModel, MacDesk, StageWindows, StagePointer, FrontAppFeed, AuthPromptFeed and PasteboardFeed
    Relay/                    the listener on port 5988, one isolated RelaySession per connected device, and FileInbox
    Remote/                   remote connectivity across iCloud CloudKit, Tailscale / Headscale and Cloudflare
    Camera/                   installing the camera extension and feeding it incoming video frames
    Microphone/               installing the microphone driver
    Trust/                    device trust, rotating pairing codes, login password verification and local identity
    Permissions/              Accessibility, Screen Recording and audio capture permission tracking
    Views/                    menu bar panel, pairing view, Tailscale / Cloudflare sections and setup wizard
  PinnaceCamera/              Core Media I/O camera system extension
  PinnaceMic/                 CoreAudio plug-in that makes the device a Mac microphone (Harness/ tests it without installing it)
  PinnaceHostKit/             Mac capabilities independent of the app's UI
    Display/                  virtual displays, privacy screen, screen lock control and Dock hold
    Capture/                  ScreenCaptureKit capture, adaptive HEVC & AAC-ELD encoding, system audio tap, previews
    Input/                    pointer and its shape, keyboard events and layout mapping
    Windows/                  app & window enumeration, virtual-display window placement, SkyLight notifications
    Accessibility/            focus tracking, text input tracking, menu bars, Dock menus and auth prompt autofill
    TouchBar/                 simulated Touch Bar reading, presses and continuous sliders
    Agents/                   Codex and Claude Code thread discovery, live transcripts, prompts and approvals
    System/                   logging and centralized private macOS declarations
  Config/                     xcconfig files, Info.plists and entitlements
  scripts/                    install.sh, package.sh, build-dmg.sh, check-mic-driver.sh, forget-displays.swift, check-localization.py, dmg/
Windows/                      the Windows host, in Rust on Core/
  src/                        sessions, remote access, the tray, install and updates
  ui/                         the tray panel and welcome guide, in Slint
  drivers/sudovda/            the SudoVDA virtual display driver
  probe/                      a stand-in phone for testing a host over the network
Android/                      the Android host (Gradle project)
  app/                        the Compose app and the input method
  core/                       the Rust host
  platform/                   a Java process that app_process starts as the shell user
  scripts/                    run.sh
```

Inside the repository, the Windows and Android hosts build on `Core/` and `Core/host/`. The Mac app uses the Swift
packages, `PinnaceHostKit` uses `PinnaceProtocol`, and `PinnaceProtocol` depends only on `PinnaceCore` and Apple system
frameworks.

### Private system interfaces

The host relies on several unpublished macOS interfaces, so it cannot be sandboxed or distributed on the Mac App Store.
They are declared in `Mac/PinnaceHostKit/Sources/CGVirtualDisplay` and
`Mac/PinnaceHostKit/Sources/PinnaceHostKit/System/PrivateAPI.swift`, or where they are used:

- `CGVirtualDisplay` (CoreGraphics) for per-session virtual Retina displays.
- SkyLight window notifications, window queries and off-screen window thumbnails.
- `CGSCurrentCursorSeed` and `CGSSetConnectionProperty` (SkyLight) to read the pointer's shape, which the device then draws.
- `CoreDockSetAutoHideEnabled` and the other `CoreDock` calls, to hold the Dock's settings for a session.
- `_AXUIElementGetWindow` to map Accessibility elements to `CGWindowID`.
- `TCCAccessPreflight` and `TCCAccessRequest` (TCC) for system audio capture permission.
- `DFRTouchBarSimulatorCreate` (DFRFoundation) so apps populate Touch Bar items on Macs without hardware Touch Bars.
- `SACLockScreenImmediate` (login) to relock the Mac cleanly when a session ends.

Every virtual display reuses one of four fixed serial numbers so ColorSync never accumulates stale display profiles;
`sudo swift Mac/scripts/forget-displays.swift` cleans up leftover profiles created by other virtual-display tools.

## Contributing

Bug reports, ideas and pull requests are welcome. Please read [CONTRIBUTING.md](CONTRIBUTING.md) first; in short:

- Open an [issue](https://github.com/hiouttime/PinnaceHost/issues) before a large change so we can align on the design.
- Any wire protocol change starts in `Protocol/v1.md`, with the examples in `Core/ffi/tests/vectors.rs`, the
  regenerated `Protocol/vectors/v1.json` and both Rust and Swift sides updated in the same pull request.
- Run all three test suites above before opening a pull request.

## Contributors

Thanks to everyone who has helped build Pinnace Host.

<a href="https://github.com/hiouttime/PinnaceHost/graphs/contributors">
  <img src="https://contrib.rocks/image?repo=hiouttime/PinnaceHost" alt="Contributors">
</a>

## Acknowledgements

- [snug](https://github.com/zephyr4123/snug): special thanks for the inspiration this project gave me. Its author
  redefined what remote access means to me.
- [PermissionFlow](https://github.com/jaywcjlove/PermissionFlow): elegant, intuitive permission onboarding, and a joy
  to use!

## License

Apache License 2.0; see [LICENSE](LICENSE). The vendored crates under `Core/vendor/` keep their own licenses.
