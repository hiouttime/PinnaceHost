import Foundation
import PinnaceCore
import PinnaceProtocol
import SwiftUI

/// Inline 6-digit pairing code box shown while the pairing window is open.
struct PairingView: View {
  let trust: DeviceTrust
  let window: PairingWindow
  var showsHeader = true

  var body: some View {
    VStack(spacing: 8) {
      if showsHeader {
        HStack {
          Text(.Devices.addNewDevice).font(.headline)
          Spacer()
          Text(timerInterval: Date.now...max(window.end, .now), countsDown: true)
            .font(.subheadline)
            .monospacedDigit()
            .foregroundStyle(.secondary)
          Button(String(localized: .Common.cancel), systemImage: "xmark.circle.fill") { trust.closePairingWindow() }
            .labelStyle(.iconOnly)
            .buttonStyle(.borderless)
            .foregroundStyle(.secondary)
        }
      }
      let device = window.typingClient?.name
      if let checking = trust.checking {
        HStack(spacing: 8) {
          ProgressView().controlSize(.small)
          Text(.Devices.verifying(name: checking.name))
            .font(.subheadline)
            .foregroundStyle(.secondary)
        }
        .frame(maxWidth: .infinity, minHeight: 52)
      } else if window.codePassed {
        Label {
          Text(device.map { LocalizedStringResource.Devices.enterPasswordOn(name: $0) } ?? .Devices.enterPassword)
        } icon: {
          Image(systemName: "lock.iphone")
        }
        .font(.subheadline)
        .foregroundStyle(.secondary)
        .frame(maxWidth: .infinity, minHeight: 52)
      } else {
        CodeView(window: window)
        Text(device.map { LocalizedStringResource.Devices.typing(name: $0) } ?? .Devices.enterCode)
          .font(.subheadline)
          .foregroundStyle(.secondary)
      }
    }
  }
}

/// The six digits in two groups of three, over how long they last.
private struct CodeView: View {
  let window: PairingWindow

  var body: some View {
    VStack(spacing: 7) {
      Text(verbatim: "\(window.code.prefix(3)) \(window.code.suffix(3))")
        .font(.largeTitle.weight(.semibold))
        .monospacedDigit()
        .speechSpellsOutCharacters()
        .contentTransition(.numericText())
        .animation(.snappy, value: window.code)
      ProgressView(
        timerInterval: window.codeUntil.addingTimeInterval(-pairingCodeInterval())...window.codeUntil
      ) {
      } currentValueLabel: {
      }
      .controlSize(.mini)
    }
    .frame(maxWidth: .infinity)
  }
}
