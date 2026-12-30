import Foundation
import PinnaceCore
import SwiftUI

/// How phones find this Mac: the addresses on its own network, of which the person keeps those phones are given, and
/// signing in to Tailscale or Cloudflare for phones elsewhere.
struct SetupNetworkStep: View {
  let model: HostModel
  @State private var hidden = LocalMac.hiddenIPs

  var body: some View {
    // Addresses change as the Mac joins another network or gets a new lease.
    TimelineView(.periodic(from: .now, by: 2)) { _ in
      SetupStep(title: .Setup.networkTitle, detail: .Setup.networkDetail) {
        Section {
          localNetwork
        } header: {
          Text(.Setup.localNetwork)
        } footer: {
          Text(.Setup.localNetworkFooter)
        }
        if let tailscale = model.tailscale {
          Section { tailscaleRows(tailscale) } header: { Text(.Setup.tailscaleTitle) }
        }
        if let remote = model.remote {
          Section { cloudflareRows(remote) } header: { Text(.Setup.cloudflareTitle) }
        }
      }
    }
  }

  @ViewBuilder private var localNetwork: some View {
    if let failure = model.relayFailure {
      Label { Text(failure.message) } icon: { Image(systemName: "xmark.octagon.fill") }
        .foregroundStyle(.red)
    }
    LabeledContent {
      if let name = LocalMac.localName {
        Text(name).textSelection(.enabled)
        CopyButton(text: name)
      } else {
        Text(.Setup.notSet)
      }
    } label: {
      Text(.Setup.localName)
    }
    let ips = LocalMac.ips
    ForEach(ips, id: \.self) { ip in
      Toggle(isOn: Binding(get: { !hidden.contains(ip) }, set: { hide(ip, !$0) })) {
        Text(ip).monospacedDigit()
      }
      .toggleStyle(.checkbox)
    }
    if ips.isEmpty {
      Label { Text(.Setup.noNetwork) } icon: { Image(systemName: "exclamationmark.triangle.fill") }
        .foregroundStyle(.orange)
    }
  }

  private func hide(_ ip: String, _ hides: Bool) {
    if hides { hidden.insert(ip) } else { hidden.remove(ip) }
    model.hideAddresses(hidden)
  }

  @ViewBuilder private func tailscaleRows(_ tailscale: TailscaleAccess) -> some View {
    if case .off = tailscale.phase {
      intro(.tailscale, .Setup.tailscaleIntro, failure: tailscale.failure?.message) {
        Button(String(localized: .Remote.customServer)) { tailscale.configure() }
        Button(String(localized: .Setup.signInTailscale)) { tailscale.signIn(custom: false) }
      }
    } else {
      TailscaleSection(tailscale: tailscale)
    }
  }

  @ViewBuilder private func cloudflareRows(_ remote: RemoteAccess) -> some View {
    if case .off = remote.phase {
      intro(
        .cloudflare, model.cloudKitChannel != nil ? .Setup.cloudflareIntroWithICloud : .Setup.cloudflareIntro,
        failure: remote.failure
      ) {
        Button(String(localized: .Setup.signInCloudflare)) { remote.confirm() }
      }
    } else {
      RemoteSection(remote: remote)
    }
  }

  /// A service not signed in to yet: what it gives, and under that the buttons that start it.
  @ViewBuilder private func intro(
    _ service: LinkIcon.Kind, _ text: LocalizedStringResource, failure: LocalizedStringResource?,
    @ViewBuilder actions: () -> some View
  ) -> some View {
    Label { Text(text) } icon: { LinkIcon(kind: service) }
    if let failure { WarningText(text: failure) }
    HStack {
      Spacer()
      actions()
    }
  }
}
