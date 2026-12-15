import AppKit
import PinnaceProtocol
import SwiftUI

/// Monochrome device icon matching SF Symbols optical weight for each `DeviceKind` (`Host/Protocol/v1.md`, section 5.3).
struct DeviceIcon: View {
  let kind: DeviceKind

  private static let duoSymbol: String = {
    NSImage(systemSymbolName: "iphone.duo", accessibilityDescription: nil) != nil
      ? "iphone.duo"
      : "rectangle.split.2x1"
  }()

  var body: some View {
    switch kind {
    case .iphone:
      Image(systemName: "iphone")
        .font(.system(size: 13))
    case .ipad:
      Image(systemName: "ipad")
        .font(.system(size: 13))
    case .duo:
      Image(systemName: Self.duoSymbol)
        .font(.system(size: 13))
    case .android:
      AndroidVectorMark()
        .frame(width: 15, height: 15)
    case .harmony:
      HarmonyVectorMark()
        .frame(width: 14, height: 14)
    case .mac:
      Image(systemName: "macbook")
        .font(.system(size: 13))
    case .pc:
      Image(systemName: "display")
        .font(.system(size: 13))
    }
  }
}

/// Monochrome Android head silhouette (`viewBox 0 0 24 24`).
private struct AndroidVectorMark: View {
  var body: some View {
    Canvas { context, size in
      let s = min(size.width, size.height) / 24
      var head = Path()
      head.addArc(
        center: CGPoint(x: 12 * s, y: 17.4 * s),
        radius: 8.2 * s,
        startAngle: .degrees(180),
        endAngle: .degrees(0),
        clockwise: false
      )
      head.closeSubpath()

      let eyeR = 1.05 * s
      head.addEllipse(in: CGRect(x: 8.4 * s - eyeR, y: 13.6 * s - eyeR, width: eyeR * 2, height: eyeR * 2))
      head.addEllipse(in: CGRect(x: 15.6 * s - eyeR, y: 13.6 * s - eyeR, width: eyeR * 2, height: eyeR * 2))
      context.fill(head, with: .foreground, style: FillStyle(eoFill: true))

      var antennae = Path()
      antennae.move(to: CGPoint(x: 7.6 * s, y: 10.6 * s))
      antennae.addLine(to: CGPoint(x: 5.3 * s, y: 6.8 * s))
      antennae.move(to: CGPoint(x: 16.4 * s, y: 10.6 * s))
      antennae.addLine(to: CGPoint(x: 18.7 * s, y: 6.8 * s))
      context.stroke(antennae, with: .foreground, style: StrokeStyle(lineWidth: 1.75 * s, lineCap: .round))
    }
  }
}

/// Monochrome HarmonyOS "旦" emblem (`O` ring above horizon bar, `viewBox 0 0 24 24`).
private struct HarmonyVectorMark: View {
  var body: some View {
    Canvas { context, size in
      let s = min(size.width, size.height) / 24
      let ring = Path(ellipseIn: CGRect(x: 5.6 * s, y: 3.0 * s, width: 12.8 * s, height: 12.8 * s))
      context.stroke(ring, with: .foreground, style: StrokeStyle(lineWidth: 2.15 * s))

      var bar = Path()
      bar.move(to: CGPoint(x: 6.2 * s, y: 19.8 * s))
      bar.addLine(to: CGPoint(x: 17.8 * s, y: 19.8 * s))
      context.stroke(bar, with: .foreground, style: StrokeStyle(lineWidth: 2.15 * s, lineCap: .round))
    }
  }
}
