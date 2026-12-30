import CoreImage.CIFilterBuiltins
import Foundation
import PinnaceProtocol
import SwiftUI

/// Getting the first phone in: where to download the client, the phones on this Mac's accounts and those already let
/// in, and adding one by hand. Offers to open at login and to update by itself.
struct SetupClientsStep: View {
  let model: HostModel
  let permissions: HostPermissions
  let updater: HostUpdater
  @State private var opensAtLogin = true

  var body: some View {
    SetupStep(title: .Setup.clientsTitle, detail: .Setup.clientsDetail) {
      Section { download }
      if let trust = model.trust {
        Section {
          clients(trust)
        } header: {
          Text(.Setup.clientsSection)
        } footer: {
          Text(manualGuide)
        }
      } else {
        Label { Text(.Setup.keyUnavailable) } icon: { Image(systemName: "xmark.octagon.fill") }
          .foregroundStyle(.red)
      }
      Section {
        Toggle(String(localized: .Setup.openAtLogin), isOn: $opensAtLogin)
        Toggle(String(localized: .Setup.keepUpdated), isOn: Bindable(updater).automaticallyUpdates)
      }
    }
    // A phone that joined the account since shows up here within seconds: setup is shown seldom and briefly, so the
    // frequent looks cost little.
    .task {
      while !Task.isCancelled {
        await model.trust?.syncAccount()
        try? await Task.sleep(for: .seconds(3))
      }
    }
    // A form choice, on by default, applied on leaving the step: Done closing setup leaves it too.
    .onDisappear { permissions.setLaunchesAtLogin(opensAtLogin) }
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
      }
    }
  }

  @ViewBuilder private func clients(_ trust: DeviceTrust) -> some View {
    ForEach(model.listedDevices) { device in
      LabeledContent {
        WayIcons(ways: device.ways)
      } label: {
        Label { Text(device.name) } icon: {
          DeviceIcon(kind: device.kind)
            .foregroundStyle(.secondary)
            .frame(width: 18, height: 18)
        }
      }
    }
    let services = model.services
    if !services.isEmpty {
      Label {
        Text(.Setup.lookingForDevices(services: services.map(\.name).formatted(.list(type: .and))))
          .foregroundStyle(.secondary)
      } icon: {
        ProgressView().controlSize(.small)
          .frame(width: 18, height: 18)
      }
    }
    if trust.containerIdentifier != nil, let failure = trust.accountFailure {
      WarningText(text: failure)
    }
    if trust.isPairingOpen, let window = trust.pairingWindow {
      PairingView(trust: trust, window: window)
    } else {
      Button(String(localized: .Devices.addNewDevice), systemImage: "plus") { trust.openPairingWindow() }
    }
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
