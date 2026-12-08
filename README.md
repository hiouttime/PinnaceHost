<div align="center">

<img src=".github/icon.png" width="128" height="128" alt="Pinnace Host icon">

# Pinnace Host

**The remote desktop server for the Mac behind [Pinnace](https://pinnace.app).**

English | [简体中文](README.zh-CN.md)

[![License](https://img.shields.io/badge/license-Apache%202.0-blue)](LICENSE)
![macOS 15+](https://img.shields.io/badge/macOS-15%2B-black?logo=apple)
![Apple silicon | Intel](https://img.shields.io/badge/Mac-Apple%20silicon%20%7C%20Intel-555)
![Swift 6.2](https://img.shields.io/badge/Swift-6.2-F05138?logo=swift&logoColor=white)
![Rust](https://img.shields.io/badge/Rust-stable-B7410E?logo=rust)

</div>

Pinnace Host is the desktop server for the [Pinnace App](https://pinnace.app).

Pinnace is remote desktop software that reshapes the touch experience. Its carefully designed interactions and
interface make using your computer from a mobile device far more comfortable.

We open-sourced the Pinnace Host server and its protocol so you can use it with peace of mind, knowing that we don't,
and never will, capture or collect your screen or what you do. Audit it as much as you like, and you're welcome to help
build it too.

## Features

- **A 1:1 Retina display for your device.** The host makes a virtual display at your device's size and shape and
  streams it in HEVC, so text is sharp without pinch-zooming, terminal columns wrap at the phone's width, and your desk
  monitors keep their arrangement.
- **Quick rail and modifier keys.** ⌘C and ⌘V a tap away, plus the full ⌃ ⌥ ⌘ row for shortcuts, ⌃C in a terminal, or
  approving a Claude Code tool call.
- **Native menus and Touch Bar.** The front app's menu bar and Touch Bar come across as touch controls: File, Edit,
  Review and every app's own commands, a finger away.
- **Native input and dictation.** Type with your device's own keyboard, autocorrect, dictation and input methods,
  中文 and 日本語 included; the text goes straight into the focused field on the Mac.
- **Windows and Dock in one drawer.** Live thumbnails of every window, grouped by app, and the Dock beside them; tap
  one and it fills your screen.
- **Sound.** The Mac's own audio plays on your device.
- **Unlock from your device.** A locked Mac can be unlocked from a device that knows its login password, and locks
  again when the session ends.
- **Privacy screen.** While you are connected, the Mac's own displays are covered, so no one at the desk sees the
  session.
- **iPhone as a camera.** The optional "Pinnace 摄像头" camera puts your iPhone's camera in FaceTime, Zoom and every
  other camera app on the Mac.
- **Connects from anywhere.** On the same network your device finds the Mac by itself. From afar the two connect
  directly through NATs, with a relay in your own Cloudflare account to fall back on.

## Install

1. Download `PinnaceHost-<version>.dmg` from [Releases](https://github.com/hiouttime/PinnaceHost/releases), open it,
   and drag Pinnace Host to Applications.
2. Open Pinnace Host and follow its setup window (see [Getting started](#getting-started)).

It needs a Mac with macOS 15 or later, Apple silicon or Intel. An Intel Mac streams SDR only, without HDR or full 4:4:4
color. Releases are previews for now, and may still have rough edges.

## Getting started

The first time Pinnace Host opens, its setup window walks through three steps:

1. **Grant permissions.**
   - **Accessibility**, to click, scroll and type, read menus and the Touch Bar, and place windows.
   - **Screen Recording**, to stream your device's display and show window previews.
   - **Audio capture**, to send the Mac's sound to your device.

   The setup window opens each one's pane in System Settings, with a panel to drag Pinnace Host into the list from.
   The same step offers the **optional camera**: click Install, then allow it in System Settings › General ›
   Login Items & Extensions.
2. **Add a device.** Install Pinnace from [pinnace.app](https://pinnace.app) and pair it with this Mac. It asks for
   the Mac's login password once; devices signed in to the same iCloud account are trusted without pairing.
3. **Choose how to connect.** The local network works out of the box. To connect from elsewhere, sign in to your
   Cloudflare account; before you do, the host shows what it will create there.

After that Pinnace Host lives in the menu bar, where you can see who is connected, pair another device, or reopen
setup.

## Privacy

Your devices talk to each other directly, and everything else the host uses is an account of your own.

- **Encrypted end to end.** Phone and Mac talk TLS 1.3 or QUIC on port 5988 and accept each other only by device key,
  pinned at pairing. Every byte of screen, sound, input and camera travels inside that channel, relayed or not.
- **Your password stays between your devices.** A device sends the Mac's login password once, inside the encrypted
  channel, so it can unlock the Mac later; the Mac checks it the way the login window does and doesn't store it.
  Only a device that typed the code the Mac shows, or is on its iCloud account, gets that far, and the Mac takes at
  most three wrong passwords every 15 minutes.
- **Your own iCloud.** Trusted devices are listed in the CloudKit *private* database of your iCloud account, which
  only you can read.
- **Your own Cloudflare.** Remote connections use resources in *your* Cloudflare account (a D1 database as a mailbox
  for connection requests, and a Realtime TURN key), signed in to with OAuth and PKCE. The tokens stay in the Mac's
  keychain. Finding a direct path also asks public STUN servers for the Mac's public address.
- **Camera only when used.** The iPhone's camera is on only while an app on the Mac is using "Pinnace 摄像头".
- **Visible at the Mac.** While a device is connected, the privacy screen tells anyone at the Mac that it is in use
  remotely, and the menu bar shows how many devices are connected.

## Development

### Build from source

You need Xcode 27.2 or later and Rust stable from [rustup](https://rustup.rs), with the Apple targets (both Mac ones
because the app is universal, the iOS ones because the same `PinnaceCore` package also serves the phone app):

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin aarch64-apple-ios aarch64-apple-ios-sim
git clone https://github.com/hiouttime/PinnaceHost.git
cd PinnaceHost
scripts/install.sh
```

`install.sh` builds the Rust core and the app, puts it in `/Applications/PinnaceHost.app` and opens it. Running it
again replaces the app in place and keeps its signature, so the permissions you granted carry over.
`scripts/package.sh` builds a Developer ID signed, notarized DMG in `.build/` instead, with one universal app for
Apple silicon and Intel Macs.

To work in Xcode, run `Core/ffi/build-apple.sh` once first (and again after changing `Core/`), as the `PinnaceCore`
package's binary and generated Swift are build output. Then open `PinnaceHost.xcodeproj`. If `xcode-select` points at
the Command Line Tools, prefix Xcode and SwiftPM commands with `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer`;
the scripts already do this.

### Signing

Put your own Apple team in `Config/Local.xcconfig` (gitignored):

```
DEVELOPMENT_TEAM = ABCDE12345
PINNACE_BUNDLE_ID_PREFIX = com.yourname
PINNACE_HOST_ENTITLEMENTS = $(SRCROOT)/Config/Local.entitlements
PINNACE_CLOUDFLARE_CLIENT_ID = …
```

The last two are optional, and turn on what needs a capability of your own:

- `com.apple.developer.system-extension.install` in your entitlements installs the camera. It needs a paid Apple
  Developer team whose provisioning profile includes the System Extension capability; `install.sh` passes
  `-allowProvisioningUpdates` so Xcode can add it.
- An iCloud container with CloudKit (`com.apple.developer.icloud-container-identifiers` and
  `com.apple.developer.icloud-services`) trusts the devices of your iCloud account without pairing. The host reads the
  container back from its own signature; the phone must name the same container.
- `PINNACE_CLOUDFLARE_CLIENT_ID` turns on remote connections, with an OAuth client of your own Cloudflare account;
  `Config/PinnaceHost.xcconfig` says what the client needs.

### Tests

```sh
(cd Packages/PinnaceProtocol && swift test)      # the Swift around the protocol, and the Cloudflare client
(cd Packages/PinnaceHostKit && swift test)       # the host's Mac-side pieces
(cd Core && cargo test)                          # the Rust core and the protocol's codec, against the same vectors
```

### Protocol

[`Protocol/v1.md`](Protocol/v1.md) is the wire protocol between phone and Mac, and it is authoritative: where an
implementation disagrees with it, the spec wins. Control messages are CBOR, beside the video, audio and input
channels.

Every message and payload is encoded and decoded by one implementation, the codec in the Rust core
(`Core/ffi/src/codec`), which the apps call through UniFFI; a client on another platform uses the same one. The one exception is a video
packet's NAL units, which each app checks itself, as the spec's section 7 says.
[`Protocol/vectors/v1.json`](Protocol/vectors/v1.json) holds one example of each wire form. The Swift package writes it
through the codec (`PINNACE_WRITE_VECTORS=1 swift test --filter vectorsFileIsWhatTheEncodersWrite`), and both the
Swift package and the Rust core read it back. [`Core/README.md`](Core/README.md) describes the Rust core.

### Camera extension

`PinnaceCamera/` is a Core Media I/O camera extension, carried inside the app as a system extension. The host feeds
it the phone's frames through its sink stream; with no phone sending, it shows a placeholder. It installs only when
asked, from the setup window, and:

- the app must run from `/Applications` (`install.sh` puts it there; a build in DerivedData can't install it);
- macOS replaces an installed extension only with a different version, so `install.sh` gives every build its own
  `CURRENT_PROJECT_VERSION`. A replaced or removed extension may stay loaded until the Mac restarts.

`systemextensionsctl list` shows what is installed. The extension's logs are in Console, not Xcode.

### Layout

```
PinnaceHost.xcodeproj         the menu bar app's project
PinnaceHost/                  the app
  App/                        the app's scenes: menu bar panel and setup window
  Session/                    HostModel runs the sessions; StageWindows, StagePointer and FrontAppFeed do what
                              happens on the phone's display: windows, pointer, menus, Touch Bar, text focus
  Relay/                      the listener on port 5988 and one RelaySession per connected phone
  Remote/                     remote connections over Cloudflare
  Camera/                     installing the camera extension and feeding it the phone's camera
  Trust/                      which phones may connect, pairing, the login password check, this Mac's name and addresses
  Permissions/                Accessibility, Screen Recording and audio capture, as they stand
  Views/                      the menu bar panel, pairing and setup
PinnaceCamera/                the camera extension
Packages/PinnaceProtocol/     the Swift around the wire format between phone and Mac, with its tests
  PinnaceProtocol/            the codec's messages re-exported, pairing schedule, identity, signaling
  PinnaceCloudflare/          the Cloudflare account, mailbox and TURN credentials remote connections use
Packages/PinnaceCore/         the Rust core as a Swift package, built by Core/ffi/build-apple.sh: transport, and the
                              protocol's messages and their codec
Packages/PinnaceHostKit/      what the host does on the Mac, without any UI
  Display/                    the virtual display, the privacy screen, the lock screen
  Capture/                    ScreenCaptureKit capture, HEVC and AAC-ELD encoding, system audio, previews
  Input/                      pointer, keys, keyboard layout
  Windows/                    listing apps and windows, moving a window onto the phone's display, window server events
  Accessibility/              focus, focused text, menu bars
  TouchBar/                   reading an app's Touch Bar
  System/                     logging, and the private system calls in one place
Core/                         pinnace-core, the protocol in Rust: frames, keys and the carriers (TLS over a stream,
                              QUIC, ICE); ffi/ binds it for the apps, with the messages' codec and pairing; vendor/
                              holds two patched crates, see Core/Cargo.toml
Protocol/                     the wire protocol, v1: the spec and the shared test vectors
Config/                       build settings, Info.plists and entitlements
scripts/                      install.sh, package.sh, forget-displays.swift
```

Dependencies run one way: the app uses the packages, `PinnaceHostKit` uses `PinnaceProtocol`, and `PinnaceProtocol`
uses only `PinnaceCore` and Apple's frameworks, so a client can depend on those two alone.

### Private system interfaces

The host relies on a few interfaces macOS doesn't publish, so it can't be sandboxed or shipped on the Mac App Store.
They are declared in `Packages/PinnaceHostKit/Sources/CGVirtualDisplay` and
`Packages/PinnaceHostKit/Sources/PinnaceHostKit/System/PrivateAPI.swift`, or loaded by name where they are used:

- `CGVirtualDisplay` (CoreGraphics) for the phone's display.
- SkyLight's window notifications, window queries and off-screen window capture.
- `_AXUIElementGetWindow` to tell which window an Accessibility element is.
- `TCCAccessPreflight` and `TCCAccessRequest` (TCC) for the audio capture permission.
- `DFRTouchBarSimulatorCreate` (DFRFoundation) so apps build their Touch Bar on Macs without one.
- `SACLockScreenImmediate` (login) to lock the Mac again after a session that found it locked.

Every virtual display uses one of four fixed serial numbers. ColorSync registers a device for good for each new
serial, and a few dozen leftovers make apps hang for seconds when they come forward;
`sudo swift scripts/forget-displays.swift` removes leftovers that other tools made.

## Contributing

Bug reports, ideas and pull requests are welcome. Please read [CONTRIBUTING.md](CONTRIBUTING.md) first; in short:

- Open an [issue](https://github.com/hiouttime/PinnaceHost/issues) before a large change, so we can agree on the
  approach.
- A change to the wire protocol starts in `Protocol/v1.md`, with the vectors and both implementations updated in the
  same pull request.
- Run the tests above before you send it.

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
