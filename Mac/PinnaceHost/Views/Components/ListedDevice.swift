import PinnaceProtocol

/// A device as the panel and the setup window list it.
struct ListedDevice: Identifiable {
  let id: String
  let kind: DeviceKind
  let name: String
  /// As the device calls itself.
  let ownName: String
  /// This Mac let it in, and so keeps a name and an approval of it that can be changed.
  let isApproved: Bool
  /// The accounts and networks it gets here by, besides the local network.
  let ways: [LinkIcon.Kind]
}

extension HostModel {
  /// What this Mac is signed in to that devices get here by.
  var services: [LinkIcon.Kind] {
    let onICloud = trust.map { $0.accountFailure == nil } ?? false
    let onTailscale = if case .on = tailscale?.phase { true } else { false }
    let onCloudflare = if case .on = remote?.phase { true } else { false }
    let services: [LinkIcon.Kind?] = [
      onICloud ? .icloud : nil, onTailscale ? .tailscale : nil, onCloudflare ? .cloudflare : nil,
    ]
    return services.compactMap(\.self)
  }

  /// The devices this Mac let in, then those on its iCloud account that haven't connected yet. Tailscale and Cloudflare
  /// count while this Mac is on them too, since a device gets here over them only then.
  var listedDevices: [ListedDevice] {
    guard let trust else { return [] }
    let services = services
    let onAccount = trust.accountDevices.filter { $0.role == .client }
    let approved = trust.approved.map { device in
      let ways: [LinkIcon.Kind?] = [
        onAccount.contains { $0.key == device.key } ? .icloud : nil,
        services.contains(.tailscale) && device.services.contains(.tailscale) ? .tailscale : nil,
        services.contains(.cloudflare) && device.services.contains(.cloudflare) ? .cloudflare : nil,
      ]
      return ListedDevice(
        id: device.key, kind: device.kind, name: device.name, ownName: device.ownName, isApproved: true,
        ways: ways.compactMap(\.self)
      )
    }
    let waiting = onAccount.filter { entry in !trust.approved.contains { $0.key == entry.key } }.map { entry in
      ListedDevice(
        id: entry.key, kind: entry.kind, name: entry.name, ownName: entry.name, isApproved: false, ways: [.icloud]
      )
    }
    return approved + waiting
  }
}
