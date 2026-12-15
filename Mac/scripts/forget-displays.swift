// Forgets the displays ColorSync keeps registered that aren't connected, named Pinnace or any name given, and the
// profile each left in /Library/ColorSync/Profiles/Displays. ColorSync registers a display for good for every new serial
// number, and a few dozen make apps hang for seconds coming forward after any display change. Only root may change the
// registry, so without sudo this only lists what it would forget.
// Run from the repository: sudo swift Mac/scripts/forget-displays.swift [more names…]
import ColorSync
import CoreGraphics
import Foundation

final class Found { var devices: [String: (id: CFUUID, name: String)] = [:] }
let found = Found()
ColorSyncIterateDeviceProfiles({ info, context in
  let entry = info! as NSDictionary
  guard (entry[kColorSyncDeviceClass.takeUnretainedValue()] as? String)
    == (kColorSyncDisplayDeviceClass.takeUnretainedValue() as String),
    let id = entry[kColorSyncDeviceID.takeUnretainedValue()]
  else { return true }
  let uuid = id as! CFUUID
  Unmanaged<Found>.fromOpaque(context!).takeUnretainedValue().devices[CFUUIDCreateString(nil, uuid) as String] =
    (uuid, (entry[kColorSyncDeviceDescription.takeUnretainedValue()] as? String) ?? "?")
  return true
}, Unmanaged.passUnretained(found).toOpaque())

var online = [CGDirectDisplayID](repeating: 0, count: 32)
var count: UInt32 = 0
CGGetOnlineDisplayList(32, &online, &count)
let connected = Set(
  online.prefix(Int(count)).compactMap { CGDisplayCreateUUIDFromDisplayID($0)?.takeRetainedValue() }
    .map { CFUUIDCreateString(nil, $0) as String }
)
let names = Set(["Pinnace"] + CommandLine.arguments.dropFirst())
let disconnected = found.devices.filter { !connected.contains($0.key) }
let stale = disconnected.filter { names.contains($0.value.name) }

print("\(found.devices.count) displays registered, \(connected.count) connected. Disconnected, by name:")
for (name, list) in Dictionary(grouping: disconnected.values, by: \.name).sorted(by: { $0.value.count > $1.value.count }) {
  print("  \(list.count)\t\(name)\(names.contains(name) ? "\t(to forget)" : "")")
}
guard geteuid() == 0 else {
  print("Not root, so nothing changed. Run with sudo to forget the \(stale.count) marked; add other names as arguments.")
  exit(0)
}
setvbuf(stdout, nil, _IOLBF, 0)
for (index, (uuid, device)) in stale.enumerated() {
  let forgotten = ColorSyncUnregisterDevice(kColorSyncDisplayDeviceClass.takeUnretainedValue(), device.id)
  if forgotten { try? FileManager.default.removeItem(atPath: "/Library/ColorSync/Profiles/Displays/\(device.name)-\(uuid).icc") }
  print("\(index + 1)/\(stale.count) \(device.name) \(uuid): \(forgotten ? "forgotten" : "FAILED")")
}
