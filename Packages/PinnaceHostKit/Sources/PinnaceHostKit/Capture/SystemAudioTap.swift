import CoreAudio
@preconcurrency import AVFoundation
import Foundation
import os

private let log = Logger.host("SystemAudioTap")

/// The Mac's sound as it plays, read by a Core Audio process tap. While the tap is up the Mac's own output is muted, so
/// the sound reaches the phone and not the speakers. Stopping the tap, or freeing it, sets the output back.
///
/// `onBuffer` gets each buffer on `queue`, in the order the Mac played it. The tap is read through the Mac's output, so
/// when another becomes the default, as when AirPods go, it starts again on that one.
final class SystemAudioTap: @unchecked Sendable {
  private let queue: DispatchQueue
  private let onBuffer: @Sendable (AVAudioPCMBuffer) -> Void
  private var tap = AudioObjectID(kAudioObjectUnknown)
  private var aggregate = AudioObjectID(kAudioObjectUnknown)
  private var procID: AudioDeviceIOProcID?
  /// Follows the default output; nil once stopped, which a change already on `queue` then finds.
  private var listener: AudioObjectPropertyListenerBlock?
  private static let defaultOutput = AudioObjectPropertyAddress(
    mSelector: kAudioHardwarePropertyDefaultOutputDevice, mScope: kAudioObjectPropertyScopeGlobal,
    mElement: kAudioObjectPropertyElementMain
  )

  init(queue: DispatchQueue, onBuffer: @escaping @Sendable (AVAudioPCMBuffer) -> Void) {
    self.queue = queue
    self.onBuffer = onBuffer
  }

  /// Also covers a `start` that failed part way, which would otherwise leave the Mac muted.
  deinit { stop() }

  /// Creates the tap and starts reading the sound. Throws when the Mac refuses the tap.
  func start() throws {
    try open()
    let listener: AudioObjectPropertyListenerBlock = { [weak self] _, _ in
      guard let self, self.listener != nil else { return }
      log.notice("The Mac's output changed; tapping its sound there")
      close()
      if (try? open()) == nil { log.error("The Mac refused the tap on its new output; its sound isn't streamed") }
    }
    var address = Self.defaultOutput
    guard AudioObjectAddPropertyListenerBlock(AudioObjectID(kAudioObjectSystemObject), &address, queue, listener) == noErr
    else { return log.error("Can't follow the Mac's output; its sound stops should it change") }
    self.listener = listener
  }

  func stop() {
    if let listener {
      var address = Self.defaultOutput
      AudioObjectRemovePropertyListenerBlock(AudioObjectID(kAudioObjectSystemObject), &address, queue, listener)
      self.listener = nil
    }
    close()
  }

  private func open() throws {
    let excluded = Self.ownProcess().map { [$0] } ?? []
    let description = CATapDescription(stereoGlobalTapButExcludeProcesses: excluded)
    description.muteBehavior = .mutedWhenTapped
    description.isPrivate = true
    let tapped = AudioHardwareCreateProcessTap(description, &tap)
    guard tapped == noErr else { throw Self.refused("making the tap", tapped) }
    guard var streamDescription = Self.get(tap, kAudioTapPropertyFormat, AudioStreamBasicDescription()),
          let format = AVAudioFormat(streamDescription: &streamDescription)
    else { throw Self.refused("reading the tap's format", noErr) }
    guard let output = Self.get(AudioObjectID(kAudioObjectSystemObject), kAudioHardwarePropertyDefaultOutputDevice, AudioObjectID(kAudioObjectUnknown)),
          let outputUID = Self.uid(of: output)
    else { throw Self.refused("finding the Mac's output", noErr) }
    // How the output is attached, Bluetooth, USB or a virtual device, as a four-letter code; its UID would name it.
    let transport = Self.get(output, kAudioDevicePropertyTransportType, UInt32(0)).map(Self.fourCharacters) ?? "?"
    // The tap sits in a private aggregate device on the output, the only way to read a tap.
    let aggregateDescription: [String: Any] = [
      kAudioAggregateDeviceNameKey: "Pinnace System Audio",
      kAudioAggregateDeviceUIDKey: UUID().uuidString,
      kAudioAggregateDeviceMainSubDeviceKey: outputUID,
      kAudioAggregateDeviceIsPrivateKey: true,
      kAudioAggregateDeviceTapAutoStartKey: true,
      kAudioAggregateDeviceSubDeviceListKey: [[kAudioSubDeviceUIDKey: outputUID]],
      kAudioAggregateDeviceTapListKey: [
        [kAudioSubTapDriftCompensationKey: true, kAudioSubTapUIDKey: description.uuid.uuidString],
      ],
    ]
    let aggregated = AudioHardwareCreateAggregateDevice(aggregateDescription as CFDictionary, &aggregate)
    guard aggregated == noErr else { throw Self.refused("making the aggregate on a \(transport) output", aggregated) }
    // `copy` reads the input's first buffers as the tap's. An output that also records, as a headset or a meeting app's
    // virtual device does, brings its own inputs into the aggregate, which may come first: then the phone would get
    // its microphone, or silence, in place of the Mac's sound. Not seen yet, so only told.
    let channels = Self.inputChannels(of: aggregate)
    if channels.count != (format.isInterleaved ? 1 : Int(format.channelCount)) {
      log.error("The aggregate on a \(transport, privacy: .public) output reads buffers of \(channels, privacy: .public) channels, not only the tap's \(format.channelCount)")
    }
    let queue = self.queue
    let onBuffer = self.onBuffer
    let created = AudioDeviceCreateIOProcIDWithBlock(&procID, aggregate, nil) { _, input, _, _, _ in
      guard let copy = Self.copy(input, format) else { return }
      queue.async { onBuffer(copy) }
    }
    guard created == noErr else { throw Self.refused("reading the aggregate", created) }
    let started = AudioDeviceStart(aggregate, procID)
    guard started == noErr else { throw Self.refused("starting the aggregate on a \(transport) output", started) }
    log.notice("Tapping the Mac's sound on a \(transport, privacy: .public) output; it is muted while the tap is up")
  }

  /// Logs which step of `open` the Mac refused, and with what status, which the phone's message can't tell.
  private static func refused(_ step: String, _ status: OSStatus) -> StreamerError {
    log.error("The Mac refused the tap \(step, privacy: .public): \(fourCharacters(UInt32(bitPattern: status)), privacy: .public) (\(status))")
    return .audioTapUnavailable
  }

  /// A Core Audio code, such as a status or a transport type, as its four characters where it has them.
  private static func fourCharacters(_ code: UInt32) -> String {
    let bytes = withUnsafeBytes(of: code.bigEndian, Array.init)
    return bytes.allSatisfy { (0x20...0x7E).contains($0) } ? String(decoding: bytes, as: UTF8.self) : String(code)
  }

  /// The channels of each buffer `device` reads, in the order its IO block gets them.
  private static func inputChannels(of device: AudioObjectID) -> [UInt32] {
    var address = AudioObjectPropertyAddress(
      mSelector: kAudioDevicePropertyStreamConfiguration, mScope: kAudioObjectPropertyScopeInput,
      mElement: kAudioObjectPropertyElementMain
    )
    var size: UInt32 = 0
    guard AudioObjectGetPropertyDataSize(device, &address, 0, nil, &size) == noErr, size > 0 else { return [] }
    let list = UnsafeMutableRawPointer.allocate(byteCount: Int(size), alignment: MemoryLayout<AudioBufferList>.alignment)
    defer { list.deallocate() }
    let buffers = list.bindMemory(to: AudioBufferList.self, capacity: 1)
    guard AudioObjectGetPropertyData(device, &address, 0, nil, &size, buffers) == noErr else { return [] }
    return UnsafeMutableAudioBufferListPointer(buffers).map(\.mNumberChannels)
  }

  private func close() {
    if let procID {
      AudioDeviceStop(aggregate, procID)
      AudioDeviceDestroyIOProcID(aggregate, procID)
      self.procID = nil
    }
    if aggregate != AudioObjectID(kAudioObjectUnknown) {
      AudioHardwareDestroyAggregateDevice(aggregate)
      aggregate = AudioObjectID(kAudioObjectUnknown)
    }
    if tap != AudioObjectID(kAudioObjectUnknown) {
      AudioHardwareDestroyProcessTap(tap)
      tap = AudioObjectID(kAudioObjectUnknown)
      log.notice("Released the Mac's sound; its output is back")
    }
  }

  /// The Host's own process, which the tap leaves out so a sound the Host makes itself is not streamed.
  private static func ownProcess() -> AudioObjectID? {
    var address = AudioObjectPropertyAddress(
      mSelector: kAudioHardwarePropertyTranslatePIDToProcessObject,
      mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain
    )
    var pid = getpid()
    var process = AudioObjectID(kAudioObjectUnknown)
    var size = UInt32(MemoryLayout<AudioObjectID>.size)
    let status = AudioObjectGetPropertyData(
      AudioObjectID(kAudioObjectSystemObject), &address, UInt32(MemoryLayout<pid_t>.size), &pid, &size, &process
    )
    return status == noErr ? process : nil
  }

  private static func get<Value: BitwiseCopyable>(
    _ object: AudioObjectID, _ selector: AudioObjectPropertySelector, _ initial: Value
  ) -> Value? {
    var address = AudioObjectPropertyAddress(
      mSelector: selector, mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain
    )
    var value = initial
    var size = UInt32(MemoryLayout<Value>.size)
    guard AudioObjectGetPropertyData(object, &address, 0, nil, &size, &value) == noErr else { return nil }
    return value
  }

  private static func uid(of device: AudioObjectID) -> String? {
    var address = AudioObjectPropertyAddress(
      mSelector: kAudioDevicePropertyDeviceUID, mScope: kAudioObjectPropertyScopeGlobal,
      mElement: kAudioObjectPropertyElementMain
    )
    var copied: Unmanaged<CFString>?
    var size = UInt32(MemoryLayout<Unmanaged<CFString>?>.size)
    guard AudioObjectGetPropertyData(device, &address, 0, nil, &size, &copied) == noErr, let uid = copied else {
      return nil
    }
    return uid.takeRetainedValue() as String
  }

  /// A copy of what Core Audio read, which it reuses once the read returns. Works for interleaved and planar alike.
  private static func copy(_ input: UnsafePointer<AudioBufferList>, _ format: AVAudioFormat) -> AVAudioPCMBuffer? {
    let frames = Int(input.pointee.mBuffers.mDataByteSize) / Int(format.streamDescription.pointee.mBytesPerFrame)
    guard frames > 0, let copy = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(frames))
    else { return nil }
    copy.frameLength = AVAudioFrameCount(frames)
    let sources = UnsafeMutableAudioBufferListPointer(UnsafeMutablePointer(mutating: input))
    let targets = UnsafeMutableAudioBufferListPointer(copy.mutableAudioBufferList)
    zip(sources, targets).forEach { source, target in
      guard let from = source.mData, let to = target.mData else { return }
      memcpy(to, from, Int(source.mDataByteSize))
    }
    return copy
  }
}
