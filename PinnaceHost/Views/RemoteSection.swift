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
      case .on(let accountName):
        usage
          .task { remote.refreshUsage() }
        HStack {
          Toggle(String(localized: .Remote.paysForWorkers), isOn: $remote.paysForWorkers)
            .toggleStyle(.checkbox)
            .controlSize(.small)
            .font(.caption)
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
      if let failure = remote.failure {
        Text(failure)
          .font(.caption)
          .foregroundStyle(.orange)
          .fixedSize(horizontal: false, vertical: true)
          .textSelection(.enabled)
      }
    }
  }

  private var disclosure: some View {
    VStack(alignment: .leading, spacing: 8) {
      Text(.Remote.permissionsIntro)
        .font(.system(size: 11, weight: .medium))
        .foregroundStyle(.secondary)

      VStack(alignment: .leading, spacing: 6) {
        ForEach(CloudflareOAuth.permissions, id: \.symbol) { item in
          HStack(alignment: .top, spacing: 7) {
            Image(systemName: item.symbol)
              .font(.system(size: 11.5, weight: .medium))
              .foregroundStyle(.secondary)
              .frame(width: 14, alignment: .center)
              .padding(.top, 1.5)
            VStack(alignment: .leading, spacing: 1.5) {
              Text(item.title)
                .font(.system(size: 11.5, weight: .medium))
                .foregroundStyle(.primary)
              Text(item.detail)
                .font(.system(size: 10.5))
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            }
          }
        }
      }

      Divider()

      HStack(alignment: .top, spacing: 7) {
        Image(systemName: "checkmark.shield")
          .font(.system(size: 11.5, weight: .medium))
          .foregroundStyle(.green)
          .frame(width: 14, alignment: .center)
          .padding(.top, 1)
        Text(CloudflareOAuth.freeTierSummary)
          .font(.system(size: 10.5))
          .foregroundStyle(.secondary)
          .fixedSize(horizontal: false, vertical: true)
      }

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
      .padding(.top, 1)
    }
    .font(.caption)
  }

  @ViewBuilder private var usage: some View {
    switch remote.usage {
    case nil:
      Text(.Remote.readingUsage)
        .font(.caption)
        .foregroundStyle(.secondary)
    case .failure(let error):
      Text(.Remote.usageFailed(detail: String(localized: error.message)))
        .font(.caption)
        .foregroundStyle(.secondary)
        .fixedSize(horizontal: false, vertical: true)
    case .success(let usage):
      VStack(alignment: .leading, spacing: 6) {
        ForEach(Array(usage.meters(paysForWorkers: remote.paysForWorkers).enumerated()), id: \.offset) { _, item in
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
      .font(.caption)
    }
  }

  private func progress(_ text: LocalizedStringResource, cancellable: Bool) -> some View {
    HStack(spacing: 8) {
      ProgressView().controlSize(.small)
      Text(text)
        .font(.caption)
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
