# Contributing to Pinnace Host

Thanks for helping. Issues and pull requests are welcome in English or Chinese (欢迎使用中文或英文).

## Reporting a bug

Open an [issue](https://github.com/hiouttime/PinnaceHost/issues) with:

- your Mac model and macOS version, and the phone and Pinnace app version;
- how the phone connects: same network, or from elsewhere through Cloudflare;
- what you did, what you expected, and what happened;
- the host's log, if you can: in Console, filter by the process `PinnaceHost` (for camera problems, also the
  extension's process, whose name ends in `.pinnace.host.camera`).

Logs can carry device names and network addresses; look them over before you post them.

**Security issues** — anything that lets a device connect, pair or unlock without the user's say — please don't
report in a public issue. Email [hello@pinnace.app](mailto:hello@pinnace.app) instead.

## Sending a change

1. For anything bigger than a small fix, open an issue first, so we can agree on the approach before you put in the
   work.
2. Fork the repository and build it as the [README](README.md#build-from-source) describes. Sign with your own team in
   `Mac/Config/Local.xcconfig`; never commit it, or a team ID, bundle id or Cloudflare client of your own.
3. Keep a pull request to one change, and say in its description what it changes and how you checked it.
4. Run the tests:

   ```sh
   (cd Apple/PinnaceProtocol && swift test)
   (cd Mac/PinnaceHostKit && swift test)
   (cd Core && cargo test)
   ```

   For anything the phone sees, also try it with a real phone: tests don't cover streaming, input or windows.

### Protocol changes

[`Protocol/v1.md`](Protocol/v1.md) is the source of truth for what goes between client and host. A change to the wire
format updates, in the same pull request:

- the spec;
- the Rust codec in `Core/` (`ffi/src/codec`, `src/wire.rs`), with the Swift and Kotlin bindings regenerated;
- the examples in `Core/ffi/tests/vectors.rs`, one for every new case, and the test vectors regenerated from them with
  `PINNACE_WRITE_VECTORS=1 cargo test -p pinnace-ffi --test vectors vectors_file_is_what_the_encoders_write` in `Core/`;
- whatever in `Apple/PinnaceProtocol` wraps the change, so `cargo test` and `swift test` both pass against the new vectors.

### Text and languages

The host follows the Mac's language; there is no picker in the app. English is the source language and the fallback.
It ships in English, Simplified Chinese, Traditional Chinese, Japanese, Russian and Turkish.

- Interface text lives in String Catalogs, one table per feature: `Mac/PinnaceHost/Localization/<Table>.xcstrings`, and
  `Sources/<Target>/Resources/` in a package. Add a string by hand in Xcode with a lowerCamelCase key, and use the
  symbol Xcode generates: `Text(.Panel.remoteAccess)`, or `String(localized: .Panel.remoteAccess)` where an API
  takes a `String`. Placeholders are named, `%1$(name)@`, which makes the symbol a function `.Panel.key(name:)`.
- A package's symbols are internal to it. What another target shows goes out as a `public var message:
  LocalizedStringResource`, as `Failure.message` does.
- The host never words a message for the phone. It sends a case (`Failure`, `ThreadState`), and each app words it
  in its own language. The Mac's own text (app, window and menu names, an agent's words, a system error's detail) is
  passed through as it is.
- Logs stay in English.
- `Mac/scripts/check-localization.py` checks the catalogs and the Swift sources: every string in every language, the
  same placeholders in each, no interface text left in a literal, and every `.Table.key` used exists. Run it before
  you send a change that touches text.

### Code style

- Follow the code around you: Swift 6 strict concurrency, two-space indentation, lines of about 120 columns at most.
- Doc comments say what a type or function is for and anything surprising about it, not how the code reads.
- Calls into private system interfaces go in `Mac/PinnaceHostKit/Sources/PinnaceHostKit/System/PrivateAPI.swift`
  (or the `CGVirtualDisplay` module), and the README's list of them is kept up to date.
- Don't add analytics, telemetry or any server of our own: the host talks only to the user's devices and the user's
  own accounts.

## License

By contributing, you agree that your contributions are licensed under the [Apache License 2.0](LICENSE), the same as
the project.
