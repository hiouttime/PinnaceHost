import Compression
import CoreGraphics
import CryptoKit
import Foundation
@testable import PinnaceProtocol
import Testing

/// The shared vectors, `Host/Protocol/vectors/v1.json`: one encoded example of each wire form in `v1.md`, which the Rust
/// core checks too. Regenerate after a deliberate protocol change with `PINNACE_WRITE_VECTORS=1 swift test`.
private let vectorsFile = URL(filePath: #filePath)
  .deletingLastPathComponent()
  .appending(path: "../../../../Protocol/vectors/v1.json")
  .standardizedFileURL

@Test func vectorsFileIsWhatTheEncodersWrite() throws {
  let expected = try Vectors.make()
  let encoder = JSONEncoder()
  encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
  if ProcessInfo.processInfo.environment["PINNACE_WRITE_VECTORS"] != nil {
    try encoder.encode(expected).write(to: vectorsFile)
  }
  #expect(try JSONDecoder().decode(Vectors.self, from: Data(contentsOf: vectorsFile)) == expected)
}

private struct Vectors: Codable, Equatable {
  struct Frame: Codable, Equatable {
    var channel: String
    var frame: String
  }

  struct Message: Codable, Equatable {
    var direction: String
    var cbor: String
  }

  struct Deflated: Codable, Equatable {
    var frame: String
    var payload: String
  }

  struct Payload: Codable, Equatable {
    var payload: String
  }

  struct Identity: Codable, Equatable {
    var point: String
    var key: String
  }

  struct Code: Codable, Equatable {
    var index: UInt64
    var code: String
  }

  struct PairingCommitment: Codable, Equatable {
    var role: UInt8
    var ownKey: String
    var peerKey: String
    var round: Int
    var bit: UInt8
    var nonce: String
    var commitment: String
  }

  struct PairingVectors: Codable, Equatable {
    var secret: String
    var codes: [Code]
    var commitments: [PairingCommitment]
  }

  var version: Int
  var preamble: String
  var frames: [Frame]
  var messages: [Message]
  var deflated: [Deflated]
  var inputs: [Payload]
  var blobs: [Payload]
  var videoPackets: [Payload]
  var identities: [Identity]
  var pairing: PairingVectors

  static func make() throws -> Vectors {
    let secret = Data((0..<32).map { UInt8($0) })
    let nonce = Data(repeating: 0x11, count: 16)
    let phoneKey = String(repeating: "cd", count: 32)
    let hostKey = String(repeating: "ab", count: 32)
    let code = "042917"
    // A real P-256 public key, as the 65-byte uncompressed point the Keychain gives: 04, X, Y.
    let point = try P256.Signing.PrivateKey(rawRepresentation: Data((1...32).map { UInt8($0) }))
      .publicKey.x963Representation
    let keyframe = VideoPacket(
      keyframe: true, sequence: 0x0A0B_0C0D, sentAt: 0x0102_0304_0506_0708,
      nalUnits: nalUnit(Data([0x40, 0x01, 0x0C])) + nalUnit(Data([0x26, 0x01, 0xAF, 0x09]))
    )
    let delta = VideoPacket(keyframe: false, sequence: 0x0A0B_0C0E, sentAt: 42, nalUnits: nalUnit(Data([0x02, 0x01, 0xD0])))

    let frames: [(Channel, Data)] = [
      (.control, ControlResponse.hello(host: HostInfo(
        computerName: "Studio", platform: .macos, version: "0.1.7", features: [.launcher, .menuBar],
        agentProviders: [], locked: MacUser(name: "Ann", picture: nil, computerName: "Studio")
      )).encode()),
      (.video, keyframe.encode()),
      (.audio, Data(repeating: 0x7A, count: 12)),
      (.input, InputEvent.key(keysym: Keysym.commandLeft, down: true).encode()),
      (.blob, Blob.preview(jpeg: Data([0xFF, 0xD8, 0xFF])).encode()),
      (.ping, Data([0, 0, 0, 0, 0, 0, 0, 1])),
      (.pong, Data([0, 0, 0, 0, 0, 0, 0, 1])),
      (.report, ReceiverReport(
        bytes: 120_000, milliseconds: 250, queueDelay: 4, capacity: 180_000_000
      ).encode()),
      (.videoPart, Data(repeating: 0x5A, count: 6)),
      (.file, FileMessage.offer(transfer: 1, size: 1024, name: "a.txt").encode()),
      (.bottle, Data("BN · fair winds — Bitnil".utf8)),
    ]

    let requests: [ControlRequest] = [
      .takeControl,
      .requestCode(client: ClientInfo(name: "iPhone", kind: .iphone)),
      .requestCode(client: ClientInfo(name: "iPad", kind: .ipad)),
      .requestCode(client: ClientInfo(name: "Duo", kind: .duo)),
      .requestCode(client: ClientInfo(name: "Pixel", kind: .android)),
      .requestCode(client: ClientInfo(name: "Mate", kind: .harmony)),
      .requestCode(client: ClientInfo(name: "Mac", kind: .mac)),
      .requestCode(client: ClientInfo(name: "PC", kind: .pc)),
      .authenticate(password: "pw", client: ClientInfo(name: "iPad", kind: .ipad)),
      .beginSession(options: SessionOptions(
        display: DisplayRequest(size: DisplaySize(width: 1180, height: 2556), mode: .windowed, scale: 2),
        stream: StreamOptions(maxBitrate: 20_000_000, frameSpread: 1, fitsContent: true, audio: true),
        fullChroma: true, hdr: false, videoCodecs: [.hevc, .h264], audioCodecs: [.aacEld, .opus]
      ), role: .control),
      .resizeDisplay(DisplayRequest(size: DisplaySize(width: 1180, height: 2556), mode: .fullScreen, scale: 2)),
      .resizeDisplay(DisplayRequest(size: DisplaySize(width: 1640, height: 2360), mode: .extended, scale: 1.15)),
      .setStream(StreamOptions(maxBitrate: 20_000_000, frameSpread: 1, fitsContent: true, audio: true)),
      .setStream(StreamOptions(maxBitrate: 1_500_000, maxFps: 1, frameSpread: 4, fitsContent: false, audio: false)),
      .passkeyCommit(round: 0, commitment: Data(repeating: 0xAB, count: 32)),
      .unlock(password: "pw", target: .screen),
      .unlock(password: "hunter2", target: .prompt),
      .captureFailed(source: .microphone, reason: .background),
      .captureFailed(source: .camera, reason: .off),
      .showWindow(id: 4242),
      .closeWindow(id: 4242),
      .closeWindow(),
      .fetchMenu(source: .bar(pid: 501, index: 2)),
      .pressMenuItem(source: .bar(pid: 501, index: 2), item: [3, 0]),
      .fetchMenu(source: .dock(path: "/Applications/Safari.app")),
      .pressMenuItem(source: .dock(path: "/Applications/Safari.app"), item: [0, 1]),
      .touchBarItem(pid: 501, path: [0, 1], action: .press),
      .touchBarItem(pid: 501, path: [0, 2], action: .setValue(value: 0.5)),
      .fetchThreads(provider: nil),
      .fetchThreads(provider: "codex"),
      .startThread(provider: "codex", cwd: "/tmp"),
      .fetchModels(provider: "codex"),
    ] + [
      .watch,
      .unwatch,
      .prompt(text: "fix it", images: [Data([0x89, 0x50]), Data()], settings: AgentSettings(
        model: "gpt-5", effort: "high", tier: "fast", approval: .onRequest
      )),
      .answer(request: "req_1", decision: .allowAlways, text: nil, answers: [["yes"], ["a", "b"]]),
      .answer(request: "req_2", decision: .deny, text: "no", answers: []),
      .interrupt,
      .rename(title: "Fix build"),
      .fork,
      .revert(beforeItem: "item_3"),
      .compact,
      .review(target: AgentReviewTarget(kind: .branch, text: "main")),
      .fetchImage(path: "/tmp/a.png"),
      .terminalInput(item: "item_4", text: "y\n"),
    ].map { ControlRequest.thread(provider: "codex", id: "thr_1", action: $0) } + [
      .leave,
      .setPasteboard(text: "从手机复制"),
      .bridgeDevice(
        PairingAdvert(
          name: "6A1C2E0B-5D7F-4E8A-9B3C-2F1D0E4A7C9B", port: 49152,
          txt: ["identifier=6A1C2E0B-5D7F-4E8A-9B3C-2F1D0E4A7C9B", "authTag=k3Vq9xZa", "ver=26"]
        )
      ),
    ]
    let responses: [ControlResponse] = [
      .sessionReady(display: DisplaySize(width: 1180, height: 2556), videoCodec: .hevc, audioCodec: .aacEld),
      .textInputFocus(state: nil),
      .controller(controller: .other(name: "iPad"), showsWindow: false),
      .screenLock(user: MacUser(name: "Ann", picture: nil, computerName: "Studio")),
      .screenLock(user: nil),
      .unlockFailed(reason: .wrongPassword),
      .unlockFailed(reason: .tooManyAttempts),
      .unlockFailed(reason: .promptGone),
      .authPrompt(text: "“Safari”正在尝试自动填充密码。"),
      .authPrompt(text: nil),
      .pasteboard(text: "Copied on the Mac"),
      .captureWanted(
        camera: CameraWant(size: DisplaySize(width: 1280, height: 720), fps: 30, codecs: [.hevc, .h264]), microphone: false
      ),
      .captureWanted(camera: nil, microphone: true),
      .requestCameraKeyframe,
      .menu(source: .bar(pid: 501, index: 2), items: [MenuItem(title: "New Tab")]),
      .menu(source: .dock(path: "/Applications/Safari.app"), items: [
        MenuItem(title: "Options", submenu: [MenuItem(title: "Open at Login", mark: "✓")]),
        MenuItem(title: "", isEnabled: false),
        MenuItem(title: "Quit"),
      ]),
      .touchBar(pid: 501, items: [
        .buttons([TouchBarButton(path: [0, 0], symbol: "paintpalette", color: 0xFF2600, isSelected: true)]),
        .slider(TouchBarSlider(path: [0, 1], title: "R", value: 0.5, color: 0xFF383C)),
      ]),
      .closeButton(rect: WireRect(CGRect(x: 0.025, y: 0.015, width: 0.09, height: 0.02))),
      .closeButton(rect: nil),
      .hello(host: HostInfo(
        computerName: "Studio", platform: .macos, version: "0.1.7", features: [.launcher],
        agentProviders: ["codex"]
      )),
      .threads(threads: [
        AgentThread(
          provider: "codex", id: "thr_1", title: "Fix build", cwd: "/tmp", updatedAt: 1_700_000_000,
          appPath: "/Applications/ChatGPT.app", readOnly: false,
          settings: AgentSettings(model: "gpt-5", effort: "high", tier: nil, approval: .never),
          status: AgentStatus(
            state: .running,
            current: AgentItem(id: "item_2", kind: .command, state: .running, text: "cargo test", files: [], images: [], todos: []),
            requests: []
          )
        )
      ]),
      .threadStarted(thread: AgentThread(
        provider: "codex", id: "thr_2", title: "New", updatedAt: 1_700_000_100, readOnly: true,
        settings: AgentSettings(), status: AgentStatus(state: .idle, requests: [])
      )),
      .models(provider: "codex", models: [
        AgentModel(id: "gpt-5", name: "GPT-5", isDefault: true, efforts: ["low", "high"], defaultEffort: "high", tiers: [
          AgentTier(id: "fast", name: "Fast"),
        ]),
      ]),
      .threadUpdate(
        thread: AgentThread(
          provider: "codex", id: "thr_1", title: "Fix build", cwd: "/tmp", updatedAt: 1_700_000_000, readOnly: false,
          settings: AgentSettings(model: "gpt-5", effort: "high", tier: "fast", approval: .onRequest),
          status: AgentStatus(
            state: .waiting,
            requests: [
              AgentRequest(
                id: "call_1", kind: .command, itemId: "item_4", text: "rm -rf build", targets: ["/tmp/build"],
                decisions: [.allow, .allowSession, .deny], questions: []
              ),
              AgentRequest(
                id: "req_3", kind: .question, text: "Which target?", targets: [], decisions: [.allow, .cancel],
                questions: [AgentQuestion(
                  kind: .choice, header: "Target", text: "Which target?",
                  options: [AgentChoice(label: "Debug", value: "debug")],
                  multiple: false, other: true, secret: false, required: true
                )]
              ),
            ],
            usage: AgentUsage(used: 1_200, window: 200_000),
            goal: AgentGoal(objective: "Ship", status: "active", tokensUsed: 10)
          )
        ),
        reset: false,
        items: [
          AgentItem(id: "u", kind: .user, state: .done, text: "hi", files: [], images: [], todos: []),
          AgentItem(id: "a", kind: .assistant, state: .done, text: "done", files: [], images: [], todos: []),
          AgentItem(id: "r", kind: .reasoning, state: .running, text: "checking", files: [], images: [], todos: []),
          AgentItem(
            id: "c", kind: .command, state: .done, text: "swift test", detail: "/tmp", output: "ok", files: [],
            images: [], exitCode: 0, todos: []
          ),
          AgentItem(
            id: "e", kind: .edit, state: .done, text: "Edit", files: ["App.swift"], images: ["/tmp/a.png"], todos: []
          ),
          AgentItem(
            id: "p", kind: .todo, state: .done, text: "Plan", files: [], images: [],
            todos: [AgentTodo(text: "Build", state: .done)]
          ),
        ]
      ),
      .threadError(provider: "codex", id: "thr_1", failure: .readOnly),
      .threadError(provider: "claude", id: nil, failure: .requestGone),
    ]
    let messages = requests.map { Message(direction: "request", cbor: hex($0.encode())) }
      + responses.map { Message(direction: "response", cbor: hex($0.encode())) }
    let launcher = ControlResponse.launcher(contents: LauncherContents(
      windows: [],
      dock: [],
      apps: ["Calendar", "Mail", "Maps", "Music", "Notes", "Photos", "Reminders", "Safari"].map {
        LauncherApp(path: "/System/Applications/\($0).app", name: $0, fileName: $0)
      }
    )).encode()

    let inputs: [InputEvent] = [
      .pointer(x: 0.25, y: 1, buttons: PointerButtons.left.rawValue),
      .scroll(x: 0.5, y: 0.5, dx: 0, dy: -0.125, phase: .changed),
      .scroll(x: 0.5, y: 0.5, dx: 0, dy: 0.5, phase: .momentumBegan),
      .magnify(x: 0.5, y: 0.5, amount: -0.5, phase: .ended),
      .key(keysym: Keysym.returnKey, down: false),
    ]
    let blobs: [Blob] = [
      .appIcon(path: "/System/Applications/Notes.app", png: Data([0x89, 0x50, 0x4E, 0x47])),
      .windowThumbnail(id: 4242, jpeg: Data([0xFF, 0xD8])),
      .preview(jpeg: Data()),
      .touchBarPreview(title: "新标签页", jpeg: Data([0xFF])),
      .agentImage(path: "/tmp/a.png", data: Data([0x89, 0x50])),
      .cursor(png: Data([0x89, 0x50])),
    ]

    let codes = [0, 1, 1_000_000].map { UInt64($0) }
    let commitments = try [0, 19].map { round in
      let bit = try #require(Passkey.bit(round, of: code))
      return PairingCommitment(
        role: PasskeyRole.phone.rawValue, ownKey: phoneKey, peerKey: hostKey, round: round, bit: bit,
        nonce: hex(nonce), commitment: hex(Passkey.commitment(
          role: .phone, ownKey: phoneKey, peerKey: hostKey, round: round, nonce: nonce, bit: bit
        ))
      )
    }

    return Vectors(
      version: 1,
      preamble: hex(magic),
      frames: frames.map { Frame(channel: String(describing: $0.0), frame: hex(framed($0.0, $0.1))) },
      messages: messages,
      deflated: [Deflated(frame: hex(deflatedControl(launcher)), payload: hex(launcher))],
      inputs: inputs.map { Payload(payload: hex($0.encode())) },
      blobs: blobs.map { Payload(payload: hex($0.encode())) },
      videoPackets: [keyframe, delta].map { Payload(payload: hex($0.encode())) },
      identities: [Identity(point: hex(point), key: hex(Data(SHA256.hash(data: point))))],
      pairing: PairingVectors(
        secret: hex(secret),
        codes: codes.map { Code(index: $0, code: Pairing.code(secret: secret, index: $0)) },
        commitments: commitments
      )
    )
  }
}

private let magic = Data([0x42, 0x4E, 1, 0])

/// `[channel][length: u32 BE][payload]`, as the core frames it, the channel numbered as section 4 has it.
private func framed(_ channel: Channel, _ payload: Data) -> Data {
  let number: UInt8 = switch channel {
  case .control: 0x01
  case .video: 0x02
  case .audio: 0x03
  case .input: 0x04
  case .blob: 0x05
  case .ping: 0x06
  case .pong: 0x07
  case .report: 0x08
  case .videoPart: 0x09
  case .tunnel: 0x0A
  case .file: 0x0B
  case .bottle: 0x42
  }
  return frame(number, payload)
}

private func frame(_ channel: UInt8, _ payload: Data) -> Data {
  var data = Data([channel])
  withUnsafeBytes(of: UInt32(payload.count).bigEndian) { data.append(contentsOf: $0) }
  return data + payload
}

/// A control frame whose payload is raw deflate, flagged by the channel byte's top bit.
private func deflatedControl(_ payload: Data) -> Data {
  let source = Array(payload)
  let output = [UInt8](unsafeUninitializedCapacity: source.count) { buffer, count in
    count = compression_encode_buffer(buffer.baseAddress!, buffer.count, source, source.count, nil, COMPRESSION_ZLIB)
  }
  return frame(0x01 | 0x80, Data(output))
}

private func nalUnit(_ unit: Data) -> Data {
  var data = Data()
  withUnsafeBytes(of: UInt32(unit.count).bigEndian) { data.append(contentsOf: $0) }
  data.append(unit)
  return data
}

private func hex(_ data: Data) -> String {
  data.map { String(format: "%02x", $0) }.joined()
}