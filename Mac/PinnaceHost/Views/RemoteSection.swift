import Foundation
import PinnaceCloudflare
import PinnaceCore
import SwiftUI

/// Cloudflare remote relay controls, OAuth permission breakdown, and quota meters shared by `HostPanel` and `SetupNetworkStep`.
struct RemoteSection: View {
  @Bindable var remote: RemoteAccess

  var body: some View {
    VStack(alignment: .leading, spacing: 7) {
      switch remote.phase {
      case .off:
        HStack {
          Spacer()
          Button(String(localized: .Common.signIn)) {
            withAnimation(.snappy(duration: 0.2, extraBounce: 0)) {
              remote.confirm()
            }
          }
          .buttonStyle(.borderedProminent)
          .controlSize(.small)
        }
      case .confirming:
        disclosure
      case .signingIn:
        progress(.Remote.waitingForBrowser, cancellable: true)
      case .settingUp:
        progress(.Remote.settingUpResources, cancellable: false)
      case .on(let accountName, _):
        usage
          .task { remote.refreshUsage() }
        HStack {
          Toggle(String(localized: .Remote.paysForWorkers), isOn: $remote.paysForWorkers)
            .toggleStyle(.checkbox)
            .controlSize(.small)
          Spacer()
          Menu(String(localized: .Remote.turnOffMenu)) {
            Button(String(localized: .Remote.turnOff)) { remote.turnOff(deletingDatabase: false) }
            Button(String(localized: .Remote.turnOffAndDelete), role: .destructive) {
              remote.turnOff(deletingDatabase: true)
            }
          }
          .controlSize(.small)
          .fixedSize()
        }
        .help(accountName)
      case .turningOff:
        progress(.Remote.turningOff, cancellable: false)
      }
      if let failure = remote.failure { WarningText(text: failure) }
    }
    .font(.subheadline)
  }

  private var disclosure: some View {
    VStack(alignment: .leading, spacing: 8) {
      Text(.Remote.permissionsIntro)
        .foregroundStyle(.secondary)

      ForEach(CloudflareOAuth.permissions, id: \.symbol) { item in
        Label {
          VStack(alignment: .leading, spacing: 2) {
            Text(item.title)
            Text(item.detail)
              .foregroundStyle(.secondary)
          }
        } icon: {
          Image(systemName: item.symbol)
            .foregroundStyle(.secondary)
        }
      }

      Divider()

      Label { Text(CloudflareOAuth.freeTierSummary) } icon: {
        Image(systemName: "checkmark.shield")
          .foregroundStyle(.green)
      }
      .foregroundStyle(.secondary)

      HStack {
        Button(String(localized: .Common.cancel)) {
          withAnimation(.snappy(duration: 0.2, extraBounce: 0)) {
            remote.cancel()
          }
        }
        .controlSize(.small)
        Spacer()
        Button(String(localized: .Remote.continueSignIn)) { remote.turnOn() }
          .buttonStyle(.borderedProminent)
          .controlSize(.small)
          .keyboardShortcut(.defaultAction)
      }
    }
    .fixedSize(horizontal: false, vertical: true)
  }

  @ViewBuilder private var usage: some View {
    switch remote.usage {
    case nil:
      Text(.Remote.readingUsage)
        .foregroundStyle(.secondary)
    case .failure(let error):
      Text(.Remote.usageFailed(detail: String(localized: error.message)))
        .foregroundStyle(.secondary)
        .fixedSize(horizontal: false, vertical: true)
    case .success(let usage):
      VStack(alignment: .leading, spacing: 6) {
        ForEach(remote.paysForWorkers ? usage.workersPaid : usage.free, id: \.kind) { item in
          VStack(alignment: .leading, spacing: 3) {
            HStack {
              Text(item.title).foregroundStyle(.secondary)
              Spacer()
              Text(item.summaryText)
                .monospacedDigit()
                .foregroundStyle(.tertiary)
            }
            ProgressView(value: item.fraction)
              .controlSize(.mini)
              .tint(item.fraction >= 0.8 ? .orange : .accentColor)
          }
          .help(item.detailTooltip)
        }
      }
    }
  }

  private func progress(_ text: LocalizedStringResource, cancellable: Bool) -> some View {
    HStack(spacing: 8) {
      ProgressView().controlSize(.small)
      Text(text)
        .foregroundStyle(.secondary)
        .fixedSize(horizontal: false, vertical: true)
      Spacer()
      if cancellable {
        Button(String(localized: .Common.cancel)) { remote.cancel() }
          .controlSize(.small)
      }
    }
  }
}
