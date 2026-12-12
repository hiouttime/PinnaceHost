// Decodes a probe's video through VideoToolbox, the decoder the phone uses, and says how it went.
//
//   swift vtdecode.swift IN.pkts [OUT.png]
//
// IN.pkts holds packets as the probe wrote them: a u32 length, then that packet's units, each after its u32 length (the
// stream's own format, which is AVCC's). A packet's parameter sets make the format, the rest is one picture: SPS and PPS
// (types 7, 8) for H.264, VPS, SPS and PPS (types 32 to 34) for HEVC, told apart by the first packet's first unit.
// Prints one line per failure and a summary; writes the last picture to OUT.png when given.

import CoreImage
import CoreMedia
import Foundation
import ImageIO
import UniformTypeIdentifiers
import VideoToolbox

func be32(_ data: Data, _ at: Int) -> Int {
    data[data.startIndex + at..<data.startIndex + at + 4].reduce(0) { $0 << 8 | Int($1) }
}

let arguments = CommandLine.arguments
guard arguments.count >= 2, let input = FileManager.default.contents(atPath: arguments[1]) else {
    print("usage: swift vtdecode.swift IN.pkts [OUT.png]")
    exit(2)
}
let output = arguments.count >= 3 ? arguments[2] : nil

var format: CMVideoFormatDescription?
var session: VTDecompressionSession?
var vps = Data(), sps = Data(), pps = Data()
var hevc: Bool?
var decoded = 0, failed = 0, packets = 0
var lastPicture: CVPixelBuffer?
var size = (0, 0)

func makeSession() -> Bool {
    if let session { VTDecompressionSessionInvalidate(session) }
    session = nil
    format = nil
    let sets = hevc == true ? [vps, sps, pps] : [sps, pps]
    let copies = sets.map { set -> UnsafeMutablePointer<UInt8> in
        let copy = UnsafeMutablePointer<UInt8>.allocate(capacity: set.count)
        set.copyBytes(to: copy, count: set.count)
        return copy
    }
    defer { copies.forEach { $0.deallocate() } }
    let pointers = copies.map { UnsafePointer($0) }
    let sizes = sets.map(\.count)
    let made = hevc == true
        ? CMVideoFormatDescriptionCreateFromHEVCParameterSets(
            allocator: nil, parameterSetCount: 3, parameterSetPointers: pointers, parameterSetSizes: sizes,
            nalUnitHeaderLength: 4, extensions: nil, formatDescriptionOut: &format)
        : CMVideoFormatDescriptionCreateFromH264ParameterSets(
            allocator: nil, parameterSetCount: 2, parameterSetPointers: pointers, parameterSetSizes: sizes,
            nalUnitHeaderLength: 4, formatDescriptionOut: &format)
    guard made == noErr, let format else {
        print("format: error \(made)")
        return false
    }
    let dimensions = CMVideoFormatDescriptionGetDimensions(format)
    size = (Int(dimensions.width), Int(dimensions.height))
    let attributes: [CFString: Any] = [kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_32BGRA]
    let status = VTDecompressionSessionCreate(
        allocator: nil, formatDescription: format, decoderSpecification: nil,
        imageBufferAttributes: attributes as CFDictionary, outputCallback: nil, decompressionSessionOut: &session)
    if status != noErr { print("session: error \(status)") }
    return status == noErr
}

var offset = 0
while offset + 4 <= input.count {
    let length = be32(input, offset)
    offset += 4
    guard offset + length <= input.count else { print("packet \(packets): cut short"); break }
    let packet = input.subdata(in: input.startIndex + offset..<input.startIndex + offset + length)
    offset += length
    var picture = Data()
    var newParameters = false
    var at = 0
    while at + 4 <= packet.count {
        let unitLength = be32(packet, at)
        let unit = packet.subdata(in: packet.startIndex + at + 4..<packet.startIndex + at + 4 + unitLength)
        if hevc == nil { hevc = unit.first! >> 1 & 0x3F == 32 }
        // Each parameter set's type, the same for both codecs once mapped: 0 VPS, 1 SPS, 2 PPS.
        let kind = hevc! ? Int(unit.first! >> 1 & 0x3F) - 32 : Int(unit.first! & 0x1F) - 6
        switch kind {
        case 0 where hevc!: if unit != vps { vps = unit; newParameters = true }
        case 1: if unit != sps { sps = unit; newParameters = true }
        case 2: if unit != pps { pps = unit; newParameters = true }
        default: picture.append(packet.subdata(in: packet.startIndex + at..<packet.startIndex + at + 4 + unitLength))
        }
        at += 4 + unitLength
    }
    if newParameters || session == nil {
        if !sps.isEmpty && !pps.isEmpty && (hevc != true || !vps.isEmpty) && !makeSession() {
            failed += 1; packets += 1; continue
        }
    }
    guard let session, let format, !picture.isEmpty else { packets += 1; continue }
    var block: CMBlockBuffer?
    var sample: CMSampleBuffer?
    let bytes = UnsafeMutableRawPointer.allocate(byteCount: picture.count, alignment: 16)
    picture.copyBytes(to: bytes.assumingMemoryBound(to: UInt8.self), count: picture.count)
    CMBlockBufferCreateWithMemoryBlock(
        allocator: nil, memoryBlock: bytes, blockLength: picture.count, blockAllocator: kCFAllocatorDefault,
        customBlockSource: nil, offsetToData: 0, dataLength: picture.count, flags: 0, blockBufferOut: &block)
    var sampleSize = picture.count
    CMSampleBufferCreateReady(
        allocator: nil, dataBuffer: block, formatDescription: format, sampleCount: 1, sampleTimingEntryCount: 0,
        sampleTimingArray: nil, sampleSizeEntryCount: 1, sampleSizeArray: &sampleSize, sampleBufferOut: &sample)
    let index = packets
    let status = VTDecompressionSessionDecodeFrame(
        session, sampleBuffer: sample!, flags: [], infoFlagsOut: nil
    ) { status, _, image, _, _ in
        if status == noErr, let image {
            decoded += 1
            lastPicture = image
        } else {
            failed += 1
            print("packet \(index): decode error \(status)")
        }
    }
    if status != noErr {
        failed += 1
        print("packet \(index): decode call error \(status)")
    }
    VTDecompressionSessionWaitForAsynchronousFrames(session)
    packets += 1
}

print("\(hevc == true ? "HEVC" : "H.264"): packets \(packets), pictures \(decoded), failures \(failed), size \(size.0)x\(size.1)")
if let output, let lastPicture {
    let image = CIImage(cvPixelBuffer: lastPicture)
    let context = CIContext()
    if let cgImage = context.createCGImage(image, from: image.extent),
        let destination = CGImageDestinationCreateWithURL(
            URL(fileURLWithPath: output) as CFURL, UTType.png.identifier as CFString, 1, nil)
    {
        CGImageDestinationAddImage(destination, cgImage, nil)
        CGImageDestinationFinalize(destination)
        print("wrote \(output)")
    }
}
exit(failed == 0 && decoded > 0 ? 0 : 1)
