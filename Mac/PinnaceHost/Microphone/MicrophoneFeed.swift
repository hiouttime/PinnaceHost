import AVFoundation
import CoreAudio
import Foundation
import OSLog
import PinnaceHostKit
import Synchronization

nonisolated private let log = Logger.host("Microphone")

/// The phone's microphone on the Mac: plays the sound of the one session that has it into the driver's hidden
/// “Pinnace Mic Feed”, which the driver hands on as “Pinnace Microphone” to the apps recording from it. The newest
/// session to start takes it over. Its phone is asked to record only while an app records from the microphone, and to
/// stop once none does or another session takes it over. Confined to its own queue; its methods may be called from
/// any.
nonisolated final class MicrophoneFeed: @unchecked Sendable {
  static let shared = MicrophoneFeed()
  /// The driver's devices, as `Host/Mac/PinnaceMic` names them.
  static let microphoneUID = "PinnaceMic.Microphone"
  static let feedUID = "PinnaceMic.Feed"

  private let queue = DispatchQueue(label: "PinnaceHost.microphone", qos: .userInteractive)
  private var owner: Owner?
  /// The driver's microphone, once the feed listens to whether apps record from it.
  private var microphone: AudioObjectID?
  /// Plays into the driver while the owner's phone is asked to record.
  private var player: MicrophonePlayer?

  private struct Owner {
    let id: UUID
    let want: @Sendable (Bool) -> Void
  }

  /// Whether the driver is loaded, for a session's features.
  static var isInstalled: Bool { device(microphoneUID) != nil }

  /// Gives the microphone to session `id`, if the driver is loaded; `want` asks the session's phone to record, or to
  /// stop.
  func claim(_ id: UUID, want: @escaping @Sendable (Bool) -> Void) {
    queue.async { [self] in
      guard microphone != nil || listen() else {
        log.notice("No microphone to give session \(id.uuidString, privacy: .public): the driver isn't loaded")
        return
      }
      if player != nil { owner?.want(false) }
      owner = Owner(id: id, want: want)
      player = nil
      log.info("Session \(id.uuidString, privacy: .public) has the microphone")
      update()
    }
  }

  /// Plays a packet from session `id`'s phone, dropped unless that session has the microphone and its phone was asked
  /// to record, as one that was taken over or told to stop may still send a few.
  func play(_ packet: Data, from id: UUID) {
    queue.async { [self] in
      guard owner?.id == id else { return }
      player?.play(packet)
    }
  }

  /// Session `id` ended: the microphone is silent again, if that session had it.
  func leave(_ id: UUID) {
    queue.async { [self] in
      guard owner?.id == id else { return }
      log.info("Session \(id.uuidString, privacy: .public) no longer has the microphone")
      owner = nil
      player = nil
    }
  }

  /// Listens to whether apps record from the driver's microphone, if it is loaded.
  private func listen() -> Bool {
    guard let device = Self.device(Self.microphoneUID) else { return false }
    var address = AudioObjectPropertyAddress(
      mSelector: kAudioDevicePropertyDeviceIsRunningSomewhere, mScope: kAudioObjectPropertyScopeGlobal,
      mElement: kAudioObjectPropertyElementMain)
    AudioObjectAddPropertyListenerBlock(device, &address, queue) { [weak self] _, _ in self?.update() }
    microphone = device
    return true
  }

  /// Asks the owner's phone to record once an app records from the microphone, and to stop once they all have. A new
  /// recording starts a new player, and with it a new decoder, as the protocol has it.
  private func update() {
    guard let owner, let microphone else { return }
    var address = AudioObjectPropertyAddress(
      mSelector: kAudioDevicePropertyDeviceIsRunningSomewhere, mScope: kAudioObjectPropertyScopeGlobal,
      mElement: kAudioObjectPropertyElementMain)
    var running: UInt32 = 0
    var size = UInt32(MemoryLayout<UInt32>.size)
    AudioObjectGetPropertyData(microphone, &address, 0, nil, &size, &running)
    guard (running != 0) != (player != nil) else { return }
    log.info("Apps \(running != 0 ? "started" : "stopped", privacy: .public) recording from the microphone")
    player = running != 0 ? Self.device(Self.feedUID).flatMap(MicrophonePlayer.init) : nil
    if running != 0, player == nil { return log.error("The microphone's feed won't play") }
    owner.want(running != 0)
  }

  /// The device with `uid`, among those Core Audio has loaded.
  static func device(_ uid: String) -> AudioObjectID? {
    var address = AudioObjectPropertyAddress(
      mSelector: kAudioHardwarePropertyTranslateUIDToDevice, mScope: kAudioObjectPropertyScopeGlobal,
      mElement: kAudioObjectPropertyElementMain)
    var uid = uid as CFString
    var device = AudioObjectID(kAudioObjectUnknown)
    var size = UInt32(MemoryLayout<AudioObjectID>.size)
    let status = withUnsafeMutablePointer(to: &uid) {
      AudioObjectGetPropertyData(
        AudioObjectID(kAudioObjectSystemObject), &address, UInt32(MemoryLayout<CFString>.size), $0, &size, &device)
    }
    return status == noErr && device != kAudioObjectUnknown ? device : nil
  }
}

/// Decodes the phone's Opus packets, 480 samples of 48 kHz mono each, and plays them into the driver's feed. Packets
/// come in bursts over the network, so it starts playing once 40 ms wait, and again after the queue runs dry; beyond
/// 150 ms queued, packets are dropped, which bounds the delay apps hear. Confined to the feed's queue; only the atomic
/// `queued` is touched from the player's own thread.
nonisolated private final class MicrophonePlayer: @unchecked Sendable {
  private static let prebuffer = 4
  private static let limit = 15

  private let engine = AVAudioEngine()
  private let player = AVAudioPlayerNode()
  private let opus: AVAudioFormat
  private let pcm = AVAudioFormat(standardFormatWithSampleRate: 48000, channels: 1)!
  private let decoder: AVAudioConverter
  /// Packets handed to the player and not yet rendered.
  private let queued = Atomic<Int>(0)
  /// Packets held back after the queue ran dry, until there are enough to ride out the next burst.
  private var waiting: [AVAudioPCMBuffer] = []

  init?(feed: AudioObjectID) {
    var description = AudioStreamBasicDescription(
      mSampleRate: 48000, mFormatID: kAudioFormatOpus, mFormatFlags: 0, mBytesPerPacket: 0, mFramesPerPacket: 480,
      mBytesPerFrame: 0, mChannelsPerFrame: 1, mBitsPerChannel: 0, mReserved: 0)
    var feed = feed
    guard let opus = AVAudioFormat(streamDescription: &description),
      let decoder = AVAudioConverter(from: opus, to: pcm),
      let output = engine.outputNode.audioUnit,
      AudioUnitSetProperty(
        output, kAudioOutputUnitProperty_CurrentDevice, kAudioUnitScope_Global, 0, &feed,
        UInt32(MemoryLayout<AudioObjectID>.size)) == noErr
    else { return nil }
    self.opus = opus
    self.decoder = decoder
    engine.attach(player)
    engine.connect(player, to: engine.mainMixerNode, format: pcm)
    engine.prepare()
    guard (try? engine.start()) != nil else { return nil }
    player.play()
  }

  deinit {
    player.stop()
    engine.stop()
  }

  func play(_ payload: Data) {
    guard !payload.isEmpty, let buffer = decode(payload) else { return }
    let pending = queued.load(ordering: .relaxed)
    guard pending < Self.limit else { return }
    waiting.append(buffer)
    guard pending > 0 || waiting.count >= Self.prebuffer else { return }
    waiting.forEach { buffer in
      queued.add(1, ordering: .relaxed)
      player.scheduleBuffer(buffer, completionCallbackType: .dataRendered) { [weak self] _ in
        self?.queued.subtract(1, ordering: .relaxed)
      }
    }
    waiting = []
  }

  private func decode(_ payload: Data) -> AVAudioPCMBuffer? {
    let packet = AVAudioCompressedBuffer(format: opus, packetCapacity: 1, maximumPacketSize: payload.count)
    payload.withUnsafeBytes { packet.data.copyMemory(from: $0.baseAddress!, byteCount: $0.count) }
    packet.byteLength = UInt32(payload.count)
    packet.packetCount = 1
    packet.packetDescriptions?.pointee = AudioStreamPacketDescription(
      mStartOffset: 0, mVariableFramesInPacket: 0, mDataByteSize: UInt32(payload.count))
    guard let buffer = AVAudioPCMBuffer(pcmFormat: pcm, frameCapacity: 480) else { return nil }
    var supplied = false
    let status = decoder.convert(to: buffer, error: nil) { _, inputStatus in
      guard !supplied else {
        inputStatus.pointee = .noDataNow
        return nil
      }
      supplied = true
      inputStatus.pointee = .haveData
      return packet
    }
    return status != .error && buffer.frameLength > 0 ? buffer : nil
  }
}
