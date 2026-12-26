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
  /// Sessions whose phone can record for the Mac, while they are connected.
  private var recordingPhones: Set<UUID> = []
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
  /// Whether the Mac's default input moves to the driver while a recording phone is connected. On unless turned off.
  static var switchesInput: Bool { UserDefaults.standard.object(forKey: switchesInputKey) as? Bool ?? true }
  static let switchesInputKey = "microphoneSwitchesInput"
  /// The UID of the input the Mac had before the switch, kept until the switch is given back, so a Host that quits or
  /// crashes while the switch holds gives it back at its next launch.
  private static let savedInputKey = "microphoneInputBeforeSwitch"

  /// Gives the microphone to session `id`, if the driver is loaded; `want` asks the session's phone to record, or to
  /// stop. A phone that can record takes the Mac's default input while it stays connected, if the setting allows.
  func claim(_ id: UUID, phoneRecords: Bool, want: @escaping @Sendable (Bool) -> Void) {
    queue.async { [self] in
      guard microphone != nil || listen() else {
        log.notice("No microphone to give session \(id.uuidString, privacy: .public): the driver isn't loaded")
        return
      }
      if phoneRecords {
        recordingPhones.insert(id)
        if Self.switchesInput { switchInput() }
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

  /// Session `id` ended: the microphone is silent again, if that session had it, and the Mac's default input goes back
  /// once no phone that can record is connected.
  func leave(_ id: UUID) {
    queue.async { [self] in
      recordingPhones.remove(id)
      if recordingPhones.isEmpty { restore() }
      guard owner?.id == id else { return }
      log.info("Session \(id.uuidString, privacy: .public) no longer has the microphone")
      owner = nil
      player = nil
    }
  }

  /// The setting changed: a phone connected now takes the input, or the input goes back.
  func settingChanged() {
    queue.sync { [self] in
      if Self.switchesInput, !recordingPhones.isEmpty { return switchInput() }
      restore()
    }
  }

  /// Gives back a switch that still holds, at quit and at launch: a session isn't always stopped before the process
  /// exits, and a switch left by a Host that quit or crashed is given back here.
  func restoreInput() {
    queue.sync { [self] in restore() }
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

  /// Makes the driver the Mac's default input, keeping the input it replaces unless a switch already holds.
  private func switchInput() {
    guard let driver = Self.device(Self.microphoneUID), let current = Self.defaultInputUID(), current != Self.microphoneUID
    else { return }
    if UserDefaults.standard.string(forKey: Self.savedInputKey) == nil {
      UserDefaults.standard.set(current, forKey: Self.savedInputKey)
    }
    log.info("Switching the default input to the microphone")
    Self.setDefaultInput(driver)
  }

  /// Gives the default input back to the one the switch replaced. If the input was changed by hand meanwhile, that
  /// stands. If the replaced input isn't connected, the switch holds for the next time.
  private func restore() {
    guard let saved = UserDefaults.standard.string(forKey: Self.savedInputKey) else { return }
    guard Self.defaultInputUID() == Self.microphoneUID else {
      return UserDefaults.standard.removeObject(forKey: Self.savedInputKey)
    }
    guard let original = Self.device(saved) else {
      return log.notice("The input from before the switch isn't connected, so the switch holds")
    }
    log.info("Giving the default input back")
    Self.setDefaultInput(original)
    UserDefaults.standard.removeObject(forKey: Self.savedInputKey)
  }

  /// The UID of the Mac's default input, if there is one.
  private static func defaultInputUID() -> String? {
    var address = AudioObjectPropertyAddress(
      mSelector: kAudioHardwarePropertyDefaultInputDevice, mScope: kAudioObjectPropertyScopeGlobal,
      mElement: kAudioObjectPropertyElementMain)
    var device = AudioObjectID(kAudioObjectUnknown)
    var size = UInt32(MemoryLayout<AudioObjectID>.size)
    guard AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &address, 0, nil, &size, &device) == noErr
    else { return nil }
    address.mSelector = kAudioDevicePropertyDeviceUID
    var uid: CFString?
    size = UInt32(MemoryLayout<CFString?>.size)
    guard AudioObjectGetPropertyData(device, &address, 0, nil, &size, &uid) == noErr else { return nil }
    return uid as String?
  }

  private static func setDefaultInput(_ device: AudioObjectID) {
    var address = AudioObjectPropertyAddress(
      mSelector: kAudioHardwarePropertyDefaultInputDevice, mScope: kAudioObjectPropertyScopeGlobal,
      mElement: kAudioObjectPropertyElementMain)
    var device = device
    let status = AudioObjectSetPropertyData(
      AudioObjectID(kAudioObjectSystemObject), &address, 0, nil, UInt32(MemoryLayout<AudioObjectID>.size), &device)
    if status != noErr { log.error("Setting the default input failed with \(status)") }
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
