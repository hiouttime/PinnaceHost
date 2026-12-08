import CoreImage.CIFilterBuiltins
import Foundation
import PinnaceProtocol
import SwiftUI

/// Getting the first phone in: where to download the client, the phones on this Mac's accounts and those already let
/// in, and adding one by hand. Offers to open at login.
struct SetupClientsStep: View {
  let trust: DeviceTrust?
  let remote: RemoteAccess?
  let permissions: HostPermissions

  var body: some View {
    VStack(alignment: .leading, spacing: 20) {
      SetupHeader(title: .Setup.clientsTitle, detail: .Setup.clientsDetail)
      download
      if let trust {
        clients(trust)
      } else {
        Label { Text(.Setup.keyUnavailable) } icon: { Image(systemName: "xmark.octagon.fill") }
          .foregroundStyle(.red)
      }
      Spacer(minLength: 0)
      Toggle(
        String(localized: .Setup.openAtLogin),
        isOn: Binding(get: { permissions.launchesAtLogin }, set: { permissions.setLaunchesAtLogin($0) })
      )
    }
  }

  private var download: some View {
    HStack(spacing: 16) {
      if let code = Self.downloadCode {
        Image(nsImage: code)
          .interpolation(.none)
          .resizable()
          .frame(width: 84, height: 84)
          .padding(6)
          .background(.white, in: .rect(cornerRadius: 8))
      }
      VStack(alignment: .leading, spacing: 4) {
        Text(.Setup.downloadTitle).font(.headline)
        // The localized sentence marks the address bold in Markdown.
        Text(AttributedString(localized: .Setup.downloadDetail))
          .foregroundStyle(.secondary)
          .fixedSize(horizontal: false, vertical: true)
      }
      Spacer(minLength: 0)
    }
    .padding(14)
    .background(.background.secondary, in: .rect(cornerRadius: 12))
  }

  private func clients(_ trust: DeviceTrust) -> some View {
    let onAccount = trust.accountDevices.filter { entry in
      entry.role == .client && !trust.approved.contains { $0.key == entry.key }
    }
    return SetupSection(title: .Setup.clientsSection, footer: manualGuide) {
      ForEach(trust.approved) { device in
        client(trust.displayName(for: device.key, fallback: device.name), kind: device.kind, state: .Setup.allowed)
        Divider()
      }
      ForEach(onAccount, id: \.key) { entry in
        client(trust.displayName(for: entry.key, fallback: entry.name), kind: entry.kind, state: .Setup.sameICloud)
        Divider()
      }
      if trust.approved.isEmpty, onAccount.isEmpty {
        SetupRow {
          ProgressView().controlSize(.small)
          Text(accountNote(trust))
            .foregroundStyle(.secondary)
            .fixedSize(horizontal: false, vertical: true)
        }
        .padding(.vertical, 6)
        Divider()
      }
      if trust.isPairingOpen, let window = trust.pairingWindow {
        PairingView(trust: trust, window: window)
          .padding(14)
      } else {
        Button(String(localized: .Devices.addNewDevice), systemImage: "plus") { trust.openPairingWindow() }
          .buttonStyle(.borderless)
          .frame(maxWidth: .infinity, minHeight: 40)
      }
    }
    // A phone that joined the account since shows up here within seconds: setup is shown seldom and briefly, so the
    // frequent looks cost little.
    .task {
      while !Task.isCancelled {
        await trust.syncAccount()
        try? await Task.sleep(for: .seconds(3))
      }
    }
  }

  private func client(_ name: String, kind: DeviceKind, state: LocalizedStringResource) -> some View {
    SetupRow {
      DeviceIcon(kind: kind)
        .foregroundStyle(.secondary)
        .frame(width: 18, height: 18)
      Text(name)
      Spacer()
      Label { Text(state) } icon: { Image(systemName: "checkmark.circle.fill") }
        .foregroundStyle(.green)
    }
  }

  private func accountNote(_ trust: DeviceTrust) -> LocalizedStringResource {
    if let failure = trust.accountFailure { return failure }
    if case .on = remote?.phase { return .Setup.accountNoteBoth }
    return .Setup.accountNoteICloud
  }

  /// What to type on a phone that finds this Mac neither on its account nor on the network.
  private var manualGuide: LocalizedStringResource {
    let address = LocalMac.addresses.first { !$0.hasSuffix(".local") } ?? LocalMac.localName
      ?? String(localized: .Setup.thisMacIP)
    return .Setup.manualGuide(address: address)
  }

  /// The download page as a QR code, drawn once.
  private static let downloadCode: NSImage? = {
    let filter = CIFilter.qrCodeGenerator()
    filter.message = Data("https://pinnace.app".utf8)
    filter.correctionLevel = "M"
    guard let output = filter.outputImage,
          let image = CIContext().createCGImage(output, from: output.extent)
    else { return nil }
    return NSImage(cgImage: image, size: output.extent.size)
  }()
}
