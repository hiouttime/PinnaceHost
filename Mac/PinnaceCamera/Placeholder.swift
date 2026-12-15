import CoreGraphics
import CoreText
import CoreVideo
import Foundation

/// What the camera shows while no picture comes from the phone: the Pinnace logo, the app icon's two sails over its
/// name, drifting about on black and taking another color each time it meets an edge, as an old DVD player's did, so
/// a frozen picture can't pass for it.
struct Placeholder {
  /// The logo's coverage, 0 to 255, one byte a pixel, top row first.
  private let mask: [UInt8]
  private let width: Int
  private let height: Int
  /// The logo's top left corner in the frame, and how far it moves a frame.
  private var x: Double
  private var y: Double
  private var dx = 2.5
  private var dy = 2.0
  private var color = 0

  /// Bright enough to read on black, the icon's cyan and orange first.
  private static let colors = [
    (0.26, 0.86, 1.0), (1.0, 0.54, 0.14), (1.0, 1.0, 1.0), (1.0, 0.36, 0.66), (0.46, 0.95, 0.46),
    (1.0, 0.86, 0.2), (0.62, 0.52, 1.0),
  ].map(videoRange)

  init(frameWidth: Int, frameHeight: Int) {
    let logo = Self.drawLogo()
    mask = logo.mask
    width = logo.width
    height = logo.height
    x = Double(frameWidth - width) / 2
    y = Double(frameHeight - height) / 2
  }

  /// Moves the logo on a step, turning it back and to the next color at an edge, and draws it into `image`, a 4:2:0
  /// video range frame.
  mutating func draw(into image: CVPixelBuffer) {
    let frameWidth = CVPixelBufferGetWidthOfPlane(image, 0)
    let frameHeight = CVPixelBufferGetHeightOfPlane(image, 0)
    let bounced = [Self.step(across: frameWidth - width, &x, &dx), Self.step(across: frameHeight - height, &y, &dy)]
    if bounced.contains(true) { color = (color + 1) % Self.colors.count }
    CVPixelBufferLockBaseAddress(image, [])
    defer { CVPixelBufferUnlockBaseAddress(image, []) }
    let lumaStride = CVPixelBufferGetBytesPerRowOfPlane(image, 0)
    let luma = CVPixelBufferGetBaseAddressOfPlane(image, 0)!.assumingMemoryBound(to: UInt8.self)
    let chromaStride = CVPixelBufferGetBytesPerRowOfPlane(image, 1)
    let chroma = CVPixelBufferGetBaseAddressOfPlane(image, 1)!.assumingMemoryBound(to: UInt8.self)
    memset(luma, 16, lumaStride * frameHeight)
    memset(chroma, 128, chromaStride * CVPixelBufferGetHeightOfPlane(image, 1))
    // On even pixels, for each chroma sample to cover the same four of the logo's as of the frame's.
    let left = Int(x) & ~1
    let top = Int(y) & ~1
    let (lumaValue, cb, cr) = Self.colors[color]
    for row in 0..<height {
      let line = luma + (top + row) * lumaStride + left
      for column in 0..<width {
        let coverage = Int(mask[row * width + column])
        if coverage > 0 { line[column] = UInt8(16 + (lumaValue - 16) * coverage / 255) }
      }
    }
    for row in 0..<height / 2 {
      let line = chroma + (top / 2 + row) * chromaStride + left
      for column in 0..<width / 2 {
        let at = row * 2 * width + column * 2
        let coverage = (Int(mask[at]) + Int(mask[at + 1]) + Int(mask[at + width]) + Int(mask[at + width + 1])) / 4
        guard coverage > 0 else { continue }
        line[column * 2] = UInt8(128 + (cb - 128) * coverage / 255)
        line[column * 2 + 1] = UInt8(128 + (cr - 128) * coverage / 255)
      }
    }
  }

  /// Moves `position` on by `delta` within 0 through `room`, turning back as it gets there. Returns whether it did.
  private static func step(across room: Int, _ position: inout Double, _ delta: inout Double) -> Bool {
    position += delta
    guard position < 0 || position > Double(room) else { return false }
    position = min(max(position, 0), Double(room))
    delta = -delta
    return true
  }

  /// The logo as a mask: the icon's mainsail with its foresail before it, a dark gap between the two, and the name
  /// under them.
  private static func drawLogo() -> (mask: [UInt8], width: Int, height: Int) {
    let mainsail = mainsail
    let foresail = foresail
    let bounds = [mainsail, foresail].map(\.boundingBoxOfPath).reduce(CGRect.null) { $0.union($1) }
    let scale = 160 / bounds.height
    let font = CTFontCreateUIFontForLanguage(.emphasizedSystem, 46, nil)!
    let name = CTLineCreateWithAttributedString(
      NSAttributedString(
        string: "Pinnace",
        attributes: [
          kCTFontAttributeName as NSAttributedString.Key: font, kCTKernAttributeName as NSAttributedString.Key: 1.5,
          kCTForegroundColorFromContextAttributeName as NSAttributedString.Key: true,
        ]))
    var ascent: CGFloat = 0
    var descent: CGFloat = 0
    let nameWidth = CTLineGetTypographicBounds(name, &ascent, &descent, nil)
    let gap: CGFloat = 14
    let width = (Int(max(bounds.width * scale, nameWidth)) + 4) & ~1
    let height = (Int(bounds.height * scale + gap + ascent + descent) + 4) & ~1
    let context = CGContext(
      data: nil, width: width, height: height, bitsPerComponent: 8, bytesPerRow: width,
      space: CGColorSpaceCreateDeviceGray(), bitmapInfo: CGImageAlphaInfo.none.rawValue)!
    context.setFillColor(gray: 1, alpha: 1)
    // Mirrored, as the apps mirror a camera's picture in their own preview of it, for it to read right there.
    context.translateBy(x: CGFloat(width), y: 0)
    context.scaleBy(x: -1, y: 1)
    context.textPosition = CGPoint(x: (CGFloat(width) - nameWidth) / 2, y: descent + 2)
    CTLineDraw(name, context)
    // The paths are the icon's, y down: turned upright at the top, centred.
    context.translateBy(
      x: (CGFloat(width) - bounds.width * scale) / 2 - bounds.minX * scale, y: CGFloat(height) - 2 + bounds.minY * scale)
    context.scaleBy(x: scale, y: -scale)
    context.addPath(mainsail)
    context.fillPath()
    context.addPath(foresail)
    context.setStrokeColor(gray: 0, alpha: 1)
    context.setLineWidth(10 / scale)
    context.strokePath()
    context.addPath(foresail)
    context.fillPath()
    let bytes = context.data!.assumingMemoryBound(to: UInt8.self)
    return (Array(UnsafeBufferPointer(start: bytes, count: width * height)), width, height)
  }

  /// The app icon's sails, from its SVGs: rounded triangles whose sides are arcs too.
  private static var mainsail: CGPath {
    sail(
      from: (392.98, 260.43),
      [
        (25, true, 436.90, 250.51), (726.16, true, 594.81, 711.16), (26, true, 567.76, 736.83),
        (3446.50, false, 298.90, 736.42), (26, true, 273.10, 702.71), (6187.17, false, 392.98, 260.43),
      ])
  }

  private static var foresail: CGPath {
    sail(
      from: (491.12, 433.15),
      [
        (23, true, 526.73, 415.96), (514.68, true, 740.22, 713.83), (26, true, 714.03, 746.44),
        (3005.12, false, 469.90, 746.52), (24, true, 445.56, 717.04), (1989, false, 491.12, 433.15),
      ])
  }

  /// A path of SVG arcs, each the short way round, `sweep` toward growing angles, as SVG's `A r r 0 0 sweep x y`.
  private static func sail(
    from start: (CGFloat, CGFloat), _ arcs: [(radius: CGFloat, sweep: Bool, x: CGFloat, y: CGFloat)]
  ) -> CGPath {
    let path = CGMutablePath()
    path.move(to: CGPoint(x: start.0, y: start.1))
    arcs.forEach { arc in
      let from = path.currentPoint
      let to = CGPoint(x: arc.x, y: arc.y)
      let half = hypot(to.x - from.x, to.y - from.y) / 2
      let along = CGPoint(x: (to.x - from.x) / (2 * half), y: (to.y - from.y) / (2 * half))
      // The centre is off the chord's middle, to the side the sweep curves away from.
      let offset = (arc.sweep ? 1 : -1) * (max(arc.radius * arc.radius - half * half, 0)).squareRoot()
      let center = CGPoint(x: (from.x + to.x) / 2 - offset * along.y, y: (from.y + to.y) / 2 + offset * along.x)
      path.addArc(
        center: center, radius: arc.radius, startAngle: atan2(from.y - center.y, from.x - center.x),
        endAngle: atan2(to.y - center.y, to.x - center.x), clockwise: !arc.sweep)
    }
    path.closeSubpath()
    return path
  }

  /// An R'G'B' color, 0 to 1, as BT.709 video range Y'CbCr, the camera's.
  private static func videoRange(_ color: (Double, Double, Double)) -> (Int, Int, Int) {
    let luma = 0.2126 * color.0 + 0.7152 * color.1 + 0.0722 * color.2
    return (
      Int(16 + 219 * luma), Int((128 + 224 * (color.2 - luma) / 1.8556).rounded()),
      Int((128 + 224 * (color.0 - luma) / 1.5748).rounded())
    )
  }
}
