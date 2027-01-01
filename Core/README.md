# pinnace-core

The shared Rust workspace backing Pinnace Protocol v1 (`../Protocol/v1.md`). Where any crate here and `v1.md` disagree, the spec wins.

## Workspace Crates

- **`pinnace-core` (`.` — `#![forbid(unsafe_code)]`)**: Wire framing (including `version = 0` signed update streams), P-256 device identities, TLS 1.3 pinning with `X25519MLKEM768` post-quantum hybrid key exchange, stream (TCP) and QUIC carriers, `PathGroup` multi-path racing and live migration, ICE NAT traversal, the embedded userspace Tailscale / Headscale node (`tailnet/`), Cloudflare API primitives (`cloudflare/`), and OS-agnostic remote path utilities (`path.rs`).
- **`pinnace-protocol` (`protocol/`)**: Deterministic CBOR codec (`codec/`) for all control messages, input events, blobs, video headers, receiver reports, tunnels, and files; SPAKE2 pairing commitment exchange (`trust.rs`); receiver-driven bitrate control (`rate.rs`); NAT mapping probe (`nat.rs`); and Cloudflare D1 mailbox / Realtime TURN state machine (`cloudflare.rs`).
- **`pinnace-host-common` (`host/`)**: Shared host runtime logic across platforms—the one driver that runs every connection, pairing and session (`session.rs`), device trust & admission, privacy cover rules, Opus audio framing, Tailscale / Cloudflare remote access orchestration, and the cross-platform `AgentHub` & official coding-agent adapters (`agents/`).
- **`pinnace-ffi` (`ffi/`)**: UniFFI binding crate exporting `pinnace-core`, `pinnace-protocol`, the client's engine (`client/`: ways to a host, relay, admission, status checks, the saved devices, sessions, conversations), and, with the default feature `host`, `pinnace-host-common`'s driver for hosts written on the bindings (`host.rs`). Runs on its own Tokio runtime.
- **`pinnace-bindgen` (`bindgen/`)**: Standalone `uniffi-bindgen` binary used to generate Swift and Kotlin bindings without linking generator dependencies into shipped libraries.

## Testing & Vectors

```sh
export PATH="$HOME/.cargo/bin:$PATH"
cargo test
cargo clippy --all-targets
```

- `tests/vectors.rs` and `ffi/tests/vectors.rs` verify every wire frame and message case against `../Protocol/vectors/v1.json`.
- Regenerate `../Protocol/vectors/v1.json` after an intentional `../Protocol/v1.md` update:
  ```sh
  PINNACE_WRITE_VECTORS=1 cargo test -p pinnace-ffi --test vectors vectors_file_is_what_the_encoders_write
  ```

## Building Apple Bindings

`ffi/build-apple.sh [debug|quick|release] [client] [universal|mac|ios|sim ...]` compiles `pinnace-ffi` into `../Apple/PinnaceCore/pinnace_ffiFFI.xcframework` alongside generated Swift bindings (`PinnaceFFI.swift`). Both outputs are gitignored—run `ffi/build-apple.sh` after fresh checkouts or `Core/` changes before building in Xcode. `release` is for the builds people download and links slowly; `quick` is for builds to try locally; `client` leaves out the host's part for an app that is only a client.
