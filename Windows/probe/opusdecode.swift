// Decodes the probe's audio.pkts (each packet after its u32 big-endian length) with Apple's own Opus decoder, as a phone
// plays it: 48 kHz stereo, 480 samples a packet, the decoder started afresh after an empty packet. Prints what it heard
// and writes it as a WAV file.
//
//   swift opusdecode.swift audio.pkts out.wav

import AVFoundation
import Foundation

let arguments = CommandLine.arguments
guard arguments.count == 3, let data = FileManager.default.contents(atPath: arguments[1]) else {
  print("usage: swift opusdecode.swift audio.pkts out.wav")
  exit(1)
}

var packets: [Data] = []
var offset = 0
while offset + 4 <= data.count {
  let length = data[offset..<offset + 4].reduce(0) { $0 << 8 | Int($1) }
  offset += 4
  guard offset + length <= data.count else { break }
  packets.append(data[offset..<offset + length])
  offset += length
}

var description = AudioStreamBasicDescription(
  mSampleRate: 48000, mFormatID: kAudioFormatOpus, mFormatFlags: 0, mBytesPerPacket: 0, mFramesPerPacket: 480,
  mBytesPerFrame: 0, mChannelsPerFrame: 2, mBitsPerChannel: 0, mReserved: 0)
let input = AVAudioFormat(streamDescription: &description)!
let output = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: 48000, channels: 2, interleaved: false)!
var converter = AVAudioConverter(from: input, to: output)!

var left: [Float] = []
var right: [Float] = []
var decoded = 0, failed = 0, empty = 0
for packet in packets {
  if packet.isEmpty {
    empty += 1
    converter.reset()
    continue
  }
  let compressed = AVAudioCompressedBuffer(format: input, packetCapacity: 1, maximumPacketSize: max(packet.count, 1))
  packet.withUnsafeBytes { compressed.data.copyMemory(from: $0.baseAddress!, byteCount: packet.count) }
  compressed.byteLength = UInt32(packet.count)
  compressed.packetCount = 1
  compressed.packetDescriptions![0] = AudioStreamPacketDescription(
    mStartOffset: 0, mVariableFramesInPacket: 0, mDataByteSize: UInt32(packet.count))
  let pcm = AVAudioPCMBuffer(pcmFormat: output, frameCapacity: 960)!
  var given = false
  var error: NSError?
  let status = converter.convert(to: pcm, error: &error) { _, inputStatus in
    if given {
      inputStatus.pointee = .noDataNow
      return nil
    }
    given = true
    inputStatus.pointee = .haveData
    return compressed
  }
  if status == .error || pcm.frameLength == 0 {
    failed += 1
    continue
  }
  decoded += 1
  let frames = Int(pcm.frameLength)
  left.append(contentsOf: UnsafeBufferPointer(start: pcm.floatChannelData![0], count: frames))
  right.append(contentsOf: UnsafeBufferPointer(start: pcm.floatChannelData![1], count: frames))
}

let peak = left.map(abs).max() ?? 0
let rms = left.isEmpty ? 0 : sqrt(left.reduce(0) { $0 + $1 * $1 } / Float(left.count))
// The tone's pitch, from how often the loudest stretch crosses zero.
var crossings = 0
var loud = 0
for index in 1..<max(left.count, 1) where abs(left[index]) > 0.001 || abs(left[index - 1]) > 0.001 {
  loud += 1
  if (left[index - 1] < 0) != (left[index] < 0) { crossings += 1 }
}
let pitch = loud > 0 ? Double(crossings) / 2 / (Double(loud) / 48000) : 0
print(String(
  format: "packets %d: decoded %d, failed %d, empty %d; %.2f s of sound, peak %.3f, rms %.4f, about %.0f Hz",
  packets.count, decoded, failed, empty, Double(left.count) / 48000, peak, rms, pitch))

// 16-bit stereo WAV.
var wav = Data()
func append<T>(_ value: T) { withUnsafeBytes(of: value) { wav.append(contentsOf: $0) } }
let samples = left.count
wav.append("RIFF".data(using: .ascii)!)
append(UInt32(36 + samples * 4).littleEndian)
wav.append("WAVEfmt ".data(using: .ascii)!)
append(UInt32(16).littleEndian)
append(UInt16(1).littleEndian)
append(UInt16(2).littleEndian)
append(UInt32(48000).littleEndian)
append(UInt32(48000 * 4).littleEndian)
append(UInt16(4).littleEndian)
append(UInt16(16).littleEndian)
wav.append("data".data(using: .ascii)!)
append(UInt32(samples * 4).littleEndian)
for index in 0..<samples {
  append(Int16(max(-1, min(1, left[index])) * 32767).littleEndian)
  append(Int16(max(-1, min(1, right[index])) * 32767).littleEndian)
}
FileManager.default.createFile(atPath: arguments[2], contents: wav)
