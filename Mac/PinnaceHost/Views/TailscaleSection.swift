import Foundation
import PinnaceCore
import SwiftUI

/// Embedded Tailscale / Headscale configuration and status view shared by `HostPanel` and `SetupNetworkStep`.
struct TailscaleSection: View {
  @Bindable var tailscale: TailscaleAccess
  var showsIPAddress = true

  var body: some View {
    VStack(alignment: .leading, spacing: 7) {
      switch tailscale.phase {
      case .off:
        HStack(spacing: 8) {
          Button(String(localized: .Remote.customServer)) {
            withAnimation(.snappy(duration: 0.2, extraBounce: 0)) {
              tailscale.configure()
            }
          }
          .controlSize(.small)

          Spacer()

          Button(String(localized: .Common.signIn)) { tailscale.signIn(custom: false) }
            .buttonStyle(.borderedProminent)
            .controlSize(.small)
        }
      case .configuring:
        configuration
      case .signingIn:
        HStack(spacing: 8) {
          ProgressView().controlSize(.small)
          Text(tailscale.hasAuthURL ? LocalizedStringResource.Remote.waitingForBrowser : .Remote.connecting)
            .font(.caption)
            .foregroundStyle(.secondary)
          Spacer()
          if tailscale.hasAuthURL {
            Button(String(localized: .Remote.reopenPage)) { tailscale.reopenAuthURL() }
              .controlSize(.small)
          }
          Button(String(localized: .Common.cancel)) { tailscale.cancel() }
            .controlSize(.small)
        }
      case .on(let status):
        if showsIPAddress, !status.ipv4.isEmpty {
          HStack(spacing: 6) {
            Text(.Remote.nodeIP).font(.caption).foregroundStyle(.secondary)
            CopyableText(text: status.ipv4)
          }
        }
        HStack(spacing: 8) {
          statusSummary(status)
            .font(.caption)
            .foregroundStyle(.secondary)
            .lineLimit(1)
            .truncationMode(.middle)
          Spacer()
          Button(String(localized: .Common.signOut)) { tailscale.signOut() }
            .controlSize(.small)
        }
      }
      if let failure = tailscale.failure {
        Text(failure.message)
          .font(.caption)
          .foregroundStyle(.orange)
          .fixedSize(horizontal: false, vertical: true)
          .textSelection(.enabled)
      }
    }
  }

  private func statusSummary(_ status: TailnetStatus) -> Text {
    if !status.connected { return Text(.Remote.reconnecting) }
    if !status.account.isEmpty { return Text(verbatim: status.account) }
    return Text(.Remote.onlinePeers(count: Int(status.peerCount)))
  }

  private var configuration: some View {
    let usesAuthKey = !tailscale.authKey.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    return VStack(alignment: .leading, spacing: 6) {
      TextField(String(localized: .Remote.controlServerPrompt), text: $tailscale.customControlURL)
        .textFieldStyle(.roundedBorder)
        .controlSize(.small)
      SecureField(String(localized: .Remote.authKeyPrompt), text: $tailscale.authKey)
        .textFieldStyle(.roundedBorder)
        .controlSize(.small)
      HStack {
        Button(String(localized: .Common.back)) {
          withAnimation(.snappy(duration: 0.2, extraBounce: 0)) {
            tailscale.cancel()
          }
        }
        .controlSize(.small)
        Spacer()
        Button(usesAuthKey ? String(localized: .Remote.signInWithKey) : String(localized: .Common.signIn)) {
          tailscale.signIn(custom: true)
        }
          .buttonStyle(.borderedProminent)
          .controlSize(.small)
          .keyboardShortcut(.defaultAction)
      }
    }
    .font(.caption)
  }
}
