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
    SetupItemRow(symbol: symbol, title: title, detail: status == .needsRelaunch ? .Setup.needsRelaunch : detail) {
      switch status {
      case .granted:
        SetupItemDone(text: .Setup.allowed)
      case .needsRelaunch:
        Button(String(localized: .Setup.reopenApp), action: relaunch)
      case .missing:
        Button(String(localized: .Setup.allow), action: request)
      }
    }
  }
}
