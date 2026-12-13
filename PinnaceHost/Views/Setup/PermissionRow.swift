import Foundation
import SwiftUI

/// One permission with what it is for, and a button that asks for it, or that it is given.
struct PermissionRow: View {
  let symbol: String
  let title: LocalizedStringResource
  let detail: LocalizedStringResource
  let status: HostPermissions.Status
  let request: () -> Void
  let relaunch: () -> Void

  var body: some View {
    HStack(spacing: 14) {
      Image(systemName: symbol)
        .font(.title2)
        .foregroundStyle(.white)
        .frame(width: 36, height: 36)
        .background(.tint, in: .rect(cornerRadius: 8))
      VStack(alignment: .leading, spacing: 2) {
        Text(title).font(.headline)
        Text(status == .needsRelaunch ? LocalizedStringResource.Setup.needsRelaunch : detail)
          .font(.callout)
          .foregroundStyle(.secondary)
      }
      Spacer(minLength: 12)
      switch status {
      case .granted:
        Label { Text(.Setup.allowed) } icon: { Image(systemName: "checkmark.circle.fill") }
          .foregroundStyle(.green)
          .fontWeight(.medium)
      case .needsRelaunch:
        Button(String(localized: .Setup.reopenApp), action: relaunch)
          .buttonStyle(.borderedProminent)
      case .missing:
        Button(String(localized: .Setup.allow), action: request)
          .buttonStyle(.borderedProminent)
      }
    }
    .padding(14)
  }
}
