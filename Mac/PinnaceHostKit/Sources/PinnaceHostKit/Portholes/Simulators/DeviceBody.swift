import CoreGraphics
import Foundation
import ImageIO
import OSLog
import PinnaceProtocol
import SimulatorBridge
import UniformTypeIdentifiers

private let log = Logger.host("DeviceBody")

/// The body of a simulated device around its screen, drawn from the artwork Xcode installs with its simulators. The
/// client gets the picture and where the screen is in it, so none of the artwork is in either app.
struct DeviceBody: Decodable {
  private struct Images: Decodable {
    struct Edges: Decodable {
      let leftWidth, rightWidth, topHeight, bottomHeight: Double
    }

    struct Padding: Decodable {
      let left, right, top, bottom: Double
    }

    let topLeft, top, topRight, left, right, bottomLeft, bottom, bottomRight: String
    /// The whole body in one, where the artwork has it.
    let composite: String?
    /// How far the body reaches beyond the screen, in points.
    let sizing: Edges
    /// How far the buttons reach beyond the body.
    let devicePadding: Padding
  }

  private struct Button: Decodable {
    enum Side: String, Decodable { case left, right, top, bottom }

    struct Offsets: Decodable {
      struct Offset: Decodable {
        let x, y: Double
      }

      let normal: Offset
    }

    let image: String
    let anchor: Side
    let align: String
    let onTop: Bool
    let offsets: Offsets
  }

  private struct Paths: Decodable {
    struct Border: Decodable {
      let cornerRadiusX: Double
    }

    let simpleOutsideBorder: Border
  }

  private let images: Images
  private let inputs: [Button]
  private let paths: Paths

  /// The body of `simulator` as it stands when the picture on `screen` is turned to `orientation`, or nil for a device
  /// without one. Takes some tenths of a second.
  static func picture(of simulator: Simulator, around screen: SimulatorScreen, turned orientation: SimulatorOrientation) -> Blob? {
    guard let name = screen.body, simulator.scale > 0 else { return nil }
    let artwork = URL(filePath: "/Library/Developer/DeviceKit/Chrome/\(name).devicechrome/Contents/Resources")
    do {
      let body = try JSONDecoder().decode(Self.self, from: Data(contentsOf: artwork.appending(path: "chrome.json")))
      let size = CGSize(width: screen.pixelSize.width / simulator.scale, height: screen.pixelSize.height / simulator.scale)
      // A foldable's inner screen has nothing at its top: the status bar is in a corner.
      let sensorBar = screen.number == 1 ? simulator.sensorBar : nil
      return body.draw(
        artwork, screen: size, shape: screen.shape.flatMap(page), sensorBar: sensorBar.flatMap(page), turned: orientation
      ).map {
        let body = SimulatorsResponse.body(udid: simulator.identifier.uuidString, screen: $0.screen, png: $0.png)
        return .porthole(id: simulatorsPorthole().id, message: body.encode())
      }
    } catch {
      log.error("No body for \(simulator.name, privacy: .public): \(error, privacy: .public)")
      return nil
    }
  }

  private static func page(_ file: URL) -> CGPDFPage? { CGPDFDocument(file as CFURL)?.page(at: 1) }

  private func draw(
    _ artwork: URL, screen points: CGSize, shape: CGPDFPage?, sensorBar: CGPDFPage?, turned orientation: SimulatorOrientation
  ) -> (screen: FramedScreen, png: Data)? {
    var pages: [String: CGPDFPage] = [:]
    func page(_ image: String) -> CGPDFPage? {
      if let page = pages[image] { return page }
      let page = Self.page(artwork.appending(path: image + ".pdf"))
      pages[image] = page
      return page
    }
    func size(_ image: String) -> CGSize { page(image)?.getBoxRect(.mediaBox).size ?? .zero }
    let edges = images.sizing, padding = images.devicePadding
    // The body in one may be drawn smaller than the device's points, as the one around a foldable's inner screen, whose
    // pieces are mere placeholders. It is the right one if the screen fits it at any scale, and everything is then
    // measured as it is. Otherwise it was made for another device, and the pieces are put together around the screen.
    let composite = images.composite.map(size) ?? .zero
    let inside = CGSize(
      width: composite.width - edges.leftWidth - edges.rightWidth, height: composite.height - edges.topHeight - edges.bottomHeight)
    let isWhole = inside.width > 0 && abs(inside.width / points.width * points.height - inside.height) < 1
    let screen = isWhole ? inside : points
    let body = CGSize(
      width: screen.width + edges.leftWidth + edges.rightWidth, height: screen.height + edges.topHeight + edges.bottomHeight)
    let whole = CGSize(width: body.width + padding.left + padding.right, height: body.height + padding.top + padding.bottom)
    // As sharp as a phone shows it: an iPad's is drawn smaller than it is.
    let scale = max(whole.width, whole.height) > 1100 ? 2.0 : 3.0
    // From the upright body, its origin at the bottom left, to the pixels of the picture as it is turned.
    let turn = switch orientation {
    case .upright: CGAffineTransform.identity
    case .upsideDown: CGAffineTransform(a: -1, b: 0, c: 0, d: -1, tx: whole.width, ty: whole.height)
    case .topAtLeft: CGAffineTransform(a: 0, b: -1, c: 1, d: 0, tx: 0, ty: whole.width)
    case .topAtRight: CGAffineTransform(a: 0, b: 1, c: -1, d: 0, tx: whole.height, ty: 0)
    }
    let place = CGAffineTransform(translationX: padding.left, y: padding.bottom).concatenating(turn)
      .concatenating(CGAffineTransform(scaleX: scale, y: scale))
    let canvas = CGRect(origin: .zero, size: whole).applying(turn).size
    guard
      let space = CGColorSpace(name: CGColorSpace.sRGB),
      let context = CGContext(
        data: nil, width: Int((canvas.width * scale).rounded()), height: Int((canvas.height * scale).rounded()),
        bitsPerComponent: 8, bytesPerRow: 0, space: space, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
    else { return nil }
    context.concatenate(place)

    // Cut to `rect`, which the pieces draw beyond.
    func draw(_ page: CGPDFPage?, in rect: CGRect, blending: CGBlendMode = .normal) {
      guard let page, !rect.isEmpty else { return }
      let box = page.getBoxRect(.mediaBox)
      context.saveGState()
      context.clip(to: rect)
      context.setBlendMode(blending)
      context.beginTransparencyLayer(auxiliaryInfo: nil)
      context.translateBy(x: rect.minX, y: rect.minY)
      context.scaleBy(x: rect.width / box.width, y: rect.height / box.height)
      context.translateBy(x: -box.minX, y: -box.minY)
      context.drawPDFPage(page)
      context.endTransparencyLayer()
      context.restoreGState()
    }
    // Offsets count from the body's top-left corner, or from the far end of the side it is aligned with. A button's middle
    // is at its side of the body, except for the one on the front, whose top is at its offset.
    func drawButtons(onTop: Bool) {
      for button in inputs where button.onTop == onTop {
        let size = size(button.image), offset = button.offsets.normal
        let isTrailing = button.align == "trailing"
        let along = isTrailing ? body.height - size.height : 0
        let origin = switch button.anchor {
        case .left: CGPoint(x: offset.x - size.width / 2, y: along + offset.y)
        case .right: CGPoint(x: body.width + offset.x - size.width / 2, y: along + offset.y)
        case .top: CGPoint(x: (isTrailing ? body.width - size.width : 0) + offset.x, y: offset.y - size.height / 2)
        case .bottom: CGPoint(x: (body.width - size.width) / 2 + offset.x, y: body.height + offset.y)
        }
        draw(page(button.image), in: CGRect(x: origin.x, y: body.height - origin.y - size.height, width: size.width, height: size.height))
      }
    }

    drawButtons(onTop: false)
    if isWhole, let image = images.composite {
      draw(page(image), in: CGRect(origin: .zero, size: body))
    } else {
      let topLeft = size(images.topLeft), topRight = size(images.topRight)
      let bottomLeft = size(images.bottomLeft), bottomRight = size(images.bottomRight)
      let top = size(images.top).height, bottom = size(images.bottom).height
      let left = size(images.left).width, right = size(images.right).width
      let pieces = [
        (images.top, CGRect(x: topLeft.width, y: body.height - top, width: body.width - topLeft.width - topRight.width, height: top)),
        (images.bottom, CGRect(x: bottomLeft.width, y: 0, width: body.width - bottomLeft.width - bottomRight.width, height: bottom)),
        (images.left, CGRect(x: 0, y: bottomLeft.height, width: left, height: body.height - topLeft.height - bottomLeft.height)),
        (images.right, CGRect(
          x: body.width - right, y: bottomRight.height, width: right, height: body.height - topRight.height - bottomRight.height)),
        (images.topLeft, CGRect(origin: CGPoint(x: 0, y: body.height - topLeft.height), size: topLeft)),
        (images.topRight, CGRect(origin: CGPoint(x: body.width - topRight.width, y: body.height - topRight.height), size: topRight)),
        (images.bottomLeft, CGRect(origin: .zero, size: bottomLeft)),
        (images.bottomRight, CGRect(origin: CGPoint(x: body.width - bottomRight.width, y: 0), size: bottomRight)),
      ]
      for (image, rect) in pieces { draw(page(image), in: rect) }
    }

    // The body is solid so far. Where it doesn't reach a corner of the picture, being rounder than it, the client rounds
    // the picture by enough to stay behind the body, and by less than the shape cut out of it.
    let opening = CGRect(x: edges.leftWidth, y: edges.bottomHeight, width: screen.width, height: screen.height)
    let shown = opening.applying(place)
    let radius = 0.6 * (paths.simpleOutsideBorder.cornerRadiusX - min(edges.leftWidth, edges.topHeight)) * scale
    func corner(_ x: Double, _ y: Double) -> UInt16 {
      guard let pixels = context.data else { return 0 }
      let column = Int(x), row = context.height - 1 - Int(y)
      let alpha = pixels.load(fromByteOffset: row * context.bytesPerRow + column * 4 + 3, as: UInt8.self)
      return alpha == 255 ? 0 : UInt16(max(radius, 0).rounded())
    }
    let framed = FramedScreen(
      x: UInt16(shown.minX.rounded()), y: UInt16((Double(context.height) - shown.maxY).rounded()),
      width: UInt16(shown.width.rounded()), height: UInt16(shown.height.rounded()),
      topLeft: corner(shown.minX, shown.maxY - 1), topRight: corner(shown.maxX - 1, shown.maxY - 1),
      bottomRight: corner(shown.maxX - 1, shown.minY), bottomLeft: corner(shown.minX, shown.minY))
    if shape == nil { context.clear(opening) }
    draw(shape, in: opening, blending: .destinationOut)
    let bar = sensorBar?.getBoxRect(.mediaBox).size ?? .zero
    draw(sensorBar, in: CGRect(
      x: opening.midX - bar.width / 2, y: opening.maxY - bar.height, width: bar.width, height: bar.height))
    drawButtons(onTop: true)

    let png = NSMutableData()
    guard
      let image = context.makeImage(),
      let file = CGImageDestinationCreateWithData(png, UTType.png.identifier as CFString, 1, nil)
    else { return nil }
    CGImageDestinationAddImage(file, image, nil)
    return CGImageDestinationFinalize(file) ? (framed, png as Data) : nil
  }
}
