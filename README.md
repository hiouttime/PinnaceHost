<div align="center">

<img src=".github/icon.png" width="128" height="128" alt="Pinnace Host icon">

# Pinnace Host

**The remote desktop and coding-agent host behind [Pinnace](https://pinnace.app), for Mac, Windows, and Android.**

English | [简体中文](README.zh-CN.md)

[![License](https://img.shields.io/badge/license-Apache%202.0-blue)](LICENSE)
![macOS 15+](https://img.shields.io/badge/macOS-15%2B-black?logo=apple)
![Windows 10/11](https://img.shields.io/badge/Windows-10%20%7C%2011-0078D4?logo=windows)
![Android 14+](https://img.shields.io/badge/Android-14%2B-3DDC84?logo=android&logoColor=white)
![Swift 6.2](https://img.shields.io/badge/Swift-6.2-F05138?logo=swift&logoColor=white)
![Rust](https://img.shields.io/badge/Rust-stable-B7410E?logo=rust)

</div>

Pinnace Host is the server behind the [Pinnace App](https://pinnace.app), running on Mac, Windows, and Android.

Pinnace is remote desktop and coding-agent software built around touch—from phones to tablets and foldables. Its interactions and interface make working on your computer from a mobile device feel natural rather than cramped, while connecting directly to official coding-agent clients on your computer so models work at their full capability.

We open-sourced Pinnace Host and its wire protocol so you can use it with peace of mind, knowing that we don't—and never will—capture or collect your screen or what you do. Audit every line, or build and run it yourself.

## Platforms

| | Mac | Windows | Android |
| --- | --- | --- | --- |
| **System** | macOS 15+ (Apple silicon & Intel) | Windows 10 or 11 (`x64` & `arm64`) | Android 14+ (`arm64-v8a`, no root) |
| **Video** | HEVC (HDR & 4:4:4 on Apple silicon; SDR 4:2:0 on Intel) | GPU H.264 / HEVC (4:4:4 on Intel & NVIDIA GPUs that encode it; OpenH264 fallback) | H.264 / HEVC |
| **Audio** | ✓ (AAC-ELD) | ✓ (Opus) | ✓ |
| **Text input & clipboard** | ✓ | ✓ | ✓ |
| **App launcher** | ✓ | ✓ | ✓ |
| **Menu bar** | ✓ | ✓ | — |
| **Privacy screen & unlock** | ✓ | ✓ | ✓ |
| **Microphone** | ✓ (`PinnaceMic` driver) | ✓ (emulated USB microphone) | — |
| **Camera** | ✓ (Camera Extension) | ✓ (Windows 11) | — |
| **File transfer** | ✓ | ✓ | — |
| **Touch Bar, Simulators** | ✓ | — | — |
| **Coding agents** | ✓ | ✓ | — |
| **Remote access** | iCloud, Tailscale / Headscale, Cloudflare | Tailscale / Headscale, Cloudflare | Tailscale / Headscale, Cloudflare |

## Features

- **A display fitted to your device.** On desktop hosts, Pinnace creates a virtual display sized to your device's screen (with Window, Mirror, and Extend modes), so text stays sharp without pinch-zooming, terminal lines wrap naturally, and your physical monitors keep their layout. In Picture in Picture, video steps down smoothly to 1 fps while keeping audio live.
- **Menus, windows, and Simulators.** The front app's menu bar, Dock menus, open window thumbnails, Touch Bar controls, and running Xcode Simulators come across as native touch controls on your device. The cursor is omitted from the video stream and drawn locally by the client in the host's own cursor shape.
- **Native input and clipboard.** Type with your device's own keyboard, autocorrect, voice dictation, and CJK input methods; keyboard focus follows text fields automatically, and copied text syncs both ways. Files sent from your device land straight in Downloads, and from the Mac client you can drag, copy, and paste files and folders both ways with a Mac or Windows host.
- **Official coding-agent clients.** Connects directly to official coding-agent clients installed on your Mac or PC, keeping their own prompt harnesses, local tools, workspace context, and sign-ins intact while letting you read diffs, answer questions, and approve actions from anywhere.
- **Camera, microphone, and unlock.** Use your phone's lenses and microphone as a webcam and audio input on your computer—turned on strictly while an app is actively recording. Unlock a locked screen remotely, autofill macOS Touch ID / password prompts with Face ID, and keep physical monitors blacked out with a privacy screen while connected.
- **Connect from anywhere.** Devices find each other automatically on the local network. Away from home, connect over iCloud P2P hole-punching, an embedded userspace **Tailscale / Headscale** node (no system VPN required), or a mailbox and TURN relay in your own **Cloudflare** account. Where a network drops or slows UDP, it connects directly over TCP or relays over TLS instead.

## Install & Getting Started (Mac)

1. Download `PinnaceHost-<version>.dmg` from [Releases](https://github.com/hiouttime/PinnaceHost/releases), open it, and drag **Pinnace Host** to **Applications**.
2. Open **Pinnace Host** and follow the three-step setup window:
   - **Grant permissions:** Enable **Accessibility** (input, menus, Touch Bar, window placement), **Screen Recording** (virtual display and window previews), and **Audio Capture** (system sound). The same step optionally installs the **Camera Extension** and **Microphone Driver**.
   - **Pair a device:** Install Pinnace from [pinnace.app](https://pinnace.app) and pair by verifying your computer's login password once inside the encrypted channel. Devices on the same iCloud account or Tailnet user trust each other without typing a pairing code. A computer whose account has no password asks for none: the pairing code, or that trust, is enough.
   - **Set up remote access:** Local network and iCloud P2P work out of the box. For strict firewalls and NATs, sign in to **Tailscale / Headscale** or connect your **Cloudflare** account right inside Pinnace Host.

Releases use two channels: `vX.Y.Z` (stable) and `vX.Y.Z-beta.N` (pre-release). Each build auto-updates only within its own channel; install a DMG from the other channel manually to switch.

## Privacy

Your devices talk directly to each other, and every remote channel runs inside accounts of your own—with no Pinnace accounts and no central servers.

- **End-to-end encrypted.** Client and host talk TLS 1.3 or QUIC on port `5988` (with `X25519MLKEM768` post-quantum hybrid key exchange) and authenticate strictly by device public key, pinned at pairing. Video, audio, input, camera, files, and coding-agent threads all travel inside this encrypted tunnel, relayed or direct.
- **Passwords stay between your devices.** Your login password is sent inside the encrypted channel and checked directly against the host OS login service—never saved in plaintext on disk, with rate limiting and lockouts against repeated wrong attempts.
- **Your own accounts.** iCloud signaling and your list of devices live in your Apple Account's *private* iCloud storage; the embedded Tailnet node connects directly to your Tailscale or Headscale account; Cloudflare OAuth + PKCE creates the D1 mailbox and Realtime TURN credentials inside *your* Cloudflare account.
- **Active only when used.** Remote cameras and microphones turn on strictly while a host app is reading from them, and physical displays show a privacy screen whenever a remote device is connected.

## Development & Contributing

Issues and pull requests are welcome in English or Chinese. For architecture details, repository layout, wire protocol specifications, macOS private interfaces, and instructions on building from source for Mac, Windows, and Android, see **[CONTRIBUTING.md](CONTRIBUTING.md)** ([简体中文](CONTRIBUTING.zh-CN.md)).

Please report security vulnerabilities privately through [GitHub Security Advisories](https://github.com/hiouttime/PinnaceHost/security/advisories/new) rather than in public issues.

## Contributors

Thanks to everyone who has helped build Pinnace Host.

<a href="https://github.com/hiouttime/PinnaceHost/graphs/contributors">
  <img src="https://contrib.rocks/image?repo=hiouttime/PinnaceHost" alt="Contributors">
</a>

## Acknowledgements

- [snug](https://github.com/zephyr4123/snug): special thanks for the inspiration this project gave me. Its author redefined what remote access means to me.
- [PermissionFlow](https://github.com/jaywcjlove/PermissionFlow): elegant, intuitive permission onboarding, and a joy to use!
- [@Lakr233](https://github.com/Lakr233)'s [ListViewKit](https://github.com/Lakr233/ListViewKit), [MarkdownView](https://github.com/Lakr233/MarkdownView), [Litext](https://github.com/Lakr233/Litext), and [DisplayLink](https://github.com/Lakr233/DisplayLink): smooth high-refresh list layout, streaming Markdown rendering, and rich-text components across Pinnace.
- [AirBuild](https://air.build): streamlined build, simulator testing, crash/feedback collection, and release workflows.

## License

Apache License 2.0; see [LICENSE](LICENSE). Vendored crates under `Core/vendor/` keep their own licenses.
