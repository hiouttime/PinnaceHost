import SwiftUI

/// Clean vector brand mark for each connection channel.
struct LinkIcon: View {
  enum Kind {
    case lan, icloud, tailscale, cloudflare

    var name: String {
      switch self {
      case .lan: String(localized: .Panel.localNetwork)
      case .icloud: "iCloud"
      case .tailscale: "Tailscale"
      case .cloudflare: "Cloudflare"
      }
    }
  }

  let kind: Kind
  var active = true
  var size: CGFloat = 18

  var body: some View {
    mark
      .frame(width: size, height: size)
      .saturation(active ? 1 : 0.25)
      .opacity(active ? 1 : 0.45)
  }

  @ViewBuilder private var mark: some View {
    switch kind {
    case .lan:
      LANVectorMark()
    case .icloud:
      Image("ICloud")
        .resizable()
        .scaledToFit()
        .foregroundStyle(
          .linearGradient(
            colors: [
              Color(red: 0.353, green: 0.784, blue: 0.980),
              Color(red: 0.0, green: 0.478, blue: 1.0),
            ],
            startPoint: .top,
            endPoint: .bottom
          )
        )
    case .tailscale:
      TailscaleVectorMark()
    case .cloudflare:
      Image("Cloudflare")
        .resizable()
        .scaledToFit()
    }
  }
}

/// What a device gets here by; with nothing else, the local network.
struct WayIcons: View {
  let ways: [LinkIcon.Kind]

  var body: some View {
    HStack(spacing: 7) {
      ForEach(ways.isEmpty ? [.lan] : ways, id: \.self) { way in
        // Tailscale's mark fills its square, the others are wide and low.
        LinkIcon(kind: way, size: way == .tailscale ? 10 : 15)
          .frame(height: 12)
          .help(way.name)
          .accessibilityElement()
          .accessibilityLabel(way.name)
      }
    }
  }
}

/// Local network `<•••>` vector mark matching `Server/index.html`.
private struct LANVectorMark: View {
  private static let emerald = Color(red: 0.063, green: 0.725, blue: 0.506)

  var body: some View {
    Canvas { context, size in
      let sx = size.width / 24
      let sy = size.height / 24

      var brackets = Path()
      brackets.move(to: CGPoint(x: 7.2 * sx, y: 5.2 * sy))
      brackets.addLine(to: CGPoint(x: 2.2 * sx, y: 12.0 * sy))
      brackets.addLine(to: CGPoint(x: 7.2 * sx, y: 18.8 * sy))
      brackets.move(to: CGPoint(x: 16.8 * sx, y: 5.2 * sy))
      brackets.addLine(to: CGPoint(x: 21.8 * sx, y: 12.0 * sy))
      brackets.addLine(to: CGPoint(x: 16.8 * sx, y: 18.8 * sy))
      context.stroke(
        brackets,
        with: .color(Self.emerald),
        style: StrokeStyle(lineWidth: 2.2 * min(sx, sy), lineCap: .round, lineJoin: .round)
      )

      let r = 1.45 * min(sx, sy)
      for x in [8.5, 12.0, 15.5] {
        let rect = CGRect(x: x * sx - r, y: 12.0 * sy - r, width: r * 2, height: r * 2)
        context.fill(Path(ellipseIn: rect), with: .color(Self.emerald))
      }
    }
  }
}

/// Official Tailscale 3×3 two-opacity dot-matrix vector mark (`viewBox 0 0 24 24`).
private struct TailscaleVectorMark: View {
  private static let grid: [CGFloat] = [3.2, 12.0, 20.8]

  var body: some View {
    Canvas { context, size in
      let s = min(size.width, size.height) / 24
      let r = 2.85 * s
      for (row, y) in Self.grid.enumerated() {
        for (col, x) in Self.grid.enumerated() {
          let isSolid = row == 1 || (row == 2 && col == 1)
          let rect = CGRect(x: x * s - r, y: y * s - r, width: r * 2, height: r * 2)
          context.fill(
            Path(ellipseIn: rect),
            with: .color(.primary.opacity(isSolid ? 1.0 : 0.24))
          )
        }
      }
    }
  }
}
