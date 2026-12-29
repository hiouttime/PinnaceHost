import PinnaceCore
import SwiftUI

/// The STUN and TURN servers of the person's own, one to a line, in `HostPanel`'s network status row.
struct ServersSection: View {
  let servers: HostServers
  @State private var saved = ""
  @State private var text = ""
  /// The line that isn't a server, as last saved.
  @State private var invalid: String?

  var body: some View {
    VStack(alignment: .leading, spacing: 5) {
      Text(.Panel.servers)
        .font(.caption.weight(.medium))
      TextEditor(text: $text)
        .font(.caption.monospaced())
        .scrollContentBackground(.hidden)
        .padding(4)
        .frame(height: 54)
        .background(.quaternary.opacity(0.5), in: .rect(cornerRadius: 5))
      Text(.Panel.serversHint)
        .font(.caption)
        .foregroundStyle(.secondary)
        .fixedSize(horizontal: false, vertical: true)
      if let invalid {
        Text(.Panel.serversInvalid(line: invalid))
          .font(.caption)
          .foregroundStyle(.orange)
          .fixedSize(horizontal: false, vertical: true)
      }
      HStack {
        Spacer()
        Button(String(localized: .Panel.serversSave)) {
          invalid = servers.set(text: text)
          if invalid == nil { saved = text }
        }
        .controlSize(.small)
        .disabled(text == saved)
      }
    }
    .onAppear {
      saved = servers.lines().joined(separator: "\n")
      text = saved
    }
  }
}
