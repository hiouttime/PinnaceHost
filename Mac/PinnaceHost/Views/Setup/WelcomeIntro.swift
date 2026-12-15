import SwiftUI

/// Little boats drifting across the welcome page as on pinnace.app, each in its own colours, size and speed, rocking as
/// they go.
struct SailingBoats: View {
  @Environment(\.accessibilityReduceMotion) private var reduceMotion

  var body: some View {
    GeometryReader { geometry in
      TimelineView(.animation(paused: reduceMotion)) { context in
        let time = context.date.timeIntervalSinceReferenceDate
        ForEach(Self.boats.indices, id: \.self) { index in
          let boat = Self.boats[index]
          let along = ((time + boat.delay) / boat.duration).truncatingRemainder(dividingBy: 1)
          let rock = sin((time + Double(index)) * 2 * .pi / 3.4)
          ZStack {
            Sail(.back).fill(boat.back)
            Sail(.front).fill(boat.front)
          }
          .frame(width: boat.size, height: boat.size * 520 / 490)
          .rotationEffect(.degrees(rock * -3), anchor: .bottom)
          .offset(y: rock * -boat.size * 0.06)
          // Fainter than on the website, as they pass under the welcome's text.
          .opacity(boat.opacity * 0.6)
          .position(x: (along * 1.16 - 0.08) * geometry.size.width, y: boat.y * geometry.size.height)
        }
      }
    }
    .allowsHitTesting(false)
    .accessibilityHidden(true)
  }

  private struct Boat {
    let back: Color
    let front: Color
    let size: CGFloat
    let y: Double
    let duration: Double
    let delay: Double
    let opacity: Double
  }

  private static func hex(_ value: UInt32) -> Color {
    Color(red: Double(value >> 16 & 0xFF) / 255, green: Double(value >> 8 & 0xFF) / 255, blue: Double(value & 0xFF) / 255)
  }

  /// The website's fleet.
  private static let boats = [
    Boat(back: hex(0xFF7A2F), front: hex(0xFFD166), size: 46, y: 0.14, duration: 38, delay: 4, opacity: 0.55),
    Boat(back: hex(0x3AA0FF), front: hex(0xA5DCFF), size: 28, y: 0.24, duration: 52, delay: 30, opacity: 0.35),
    Boat(back: hex(0x19C3B1), front: hex(0xB6F3E0), size: 64, y: 0.34, duration: 30, delay: 18, opacity: 0.6),
    Boat(back: hex(0xFF5D73), front: hex(0xFFC2CC), size: 34, y: 0.44, duration: 44, delay: 10, opacity: 0.42),
    Boat(back: hex(0x8B6CFF), front: hex(0xD9D0FF), size: 52, y: 0.55, duration: 34, delay: 25, opacity: 0.5),
    Boat(back: hex(0xFFB020), front: hex(0xFFF0B3), size: 24, y: 0.63, duration: 60, delay: 40, opacity: 0.3),
    Boat(back: hex(0x5FD4FF), front: hex(0xFF7A2F), size: 40, y: 0.20, duration: 47, delay: 36, opacity: 0.4),
  ]
}

/// One sail of Pinnace's icon, from the SVGs its Icon Composer file is made of, with the part of their 1024-point space
/// the sails take up, as the website draws its boats, fitted into the frame.
nonisolated struct Sail: Shape {
  enum Layer {
    /// The porcelain mainsail.
    case back
    /// The glass foresail.
    case front
  }

  let layer: Layer

  init(_ layer: Layer) {
    self.layer = layer
  }

  func path(in rect: CGRect) -> Path {
    let canvas = CGRect(x: 262, y: 238, width: 490, height: 520)
    let scale = min(rect.width / canvas.width, rect.height / canvas.height)
    let transform = CGAffineTransform(translationX: rect.midX, y: rect.midY)
      .scaledBy(x: scale, y: scale)
      .translatedBy(x: -canvas.midX, y: -canvas.midY)
    let path = switch layer {
    case .back: Self.back
    case .front: Self.front
    }
    return path.applying(transform)
  }

  private static let back = svg(
    "M 392.98 260.43 A 25 25 0 0 1 436.90 250.51 A 726.16 726.16 0 0 1 594.81 711.16 A 26 26 0 0 1 567.76 736.83 A 3446.50 3446.50 0 0 0 298.90 736.42 A 26 26 0 0 1 273.10 702.71 A 6187.17 6187.17 0 0 0 392.98 260.43 Z"
  )
  private static let front = svg(
    "M 491.12 433.15 A 23 23 0 0 1 526.73 415.96 A 514.68 514.68 0 0 1 740.22 713.83 A 26 26 0 0 1 714.03 746.44 A 3005.12 3005.12 0 0 0 469.90 746.52 A 24 24 0 0 1 445.56 717.04 A 1989 1989 0 0 0 491.12 433.15 Z"
  )
  /// Reads the icon's paths, which are only `M`, circular `A` without rotation, and `Z`.
  private static func svg(_ data: String) -> Path {
    var tokens = data.split(separator: " ").makeIterator()
    let number = { Double(tokens.next()!)! }
    var path = Path()
    var current = CGPoint.zero
    while let command = tokens.next() {
      switch command {
      case "M":
        current = CGPoint(x: number(), y: number())
        path.move(to: current)
      case "A":
        let radius = number()
        _ = number()
        _ = number()
        let large = number() == 1
        let sweep = number() == 1
        let end = CGPoint(x: number(), y: number())
        addArc(to: &path, from: current, to: end, radius: radius, large: large, sweep: sweep)
        current = end
      default:
        path.closeSubpath()
      }
    }
    return path
  }

  /// An SVG arc from its end points, as the circle through them (SVG 1.1 appendix F.6.5).
  private static func addArc(to path: inout Path, from start: CGPoint, to end: CGPoint, radius: Double, large: Bool, sweep: Bool) {
    let half = CGPoint(x: (start.x - end.x) / 2, y: (start.y - end.y) / 2)
    let squared = half.x * half.x + half.y * half.y
    // A radius too small to reach is scaled up until it does, as SVG does.
    let radius = max(radius, squared.squareRoot())
    let factor = (large == sweep ? -1 : 1) * max(0, (radius * radius - squared) / squared).squareRoot()
    let center = CGPoint(x: factor * half.y + (start.x + end.x) / 2, y: -factor * half.x + (start.y + end.y) / 2)
    path.addArc(
      center: center, radius: radius,
      startAngle: .radians(atan2(start.y - center.y, start.x - center.x)),
      endAngle: .radians(atan2(end.y - center.y, end.x - center.x)),
      clockwise: !sweep
    )
  }
}
