import Dispatch
import Foundation
import os
import PinnaceCore
import PinnaceHostKit
import PinnaceProtocol

private nonisolated let log = Logger.host("FileInbox")

/// The files a phone sends over its session (`Host/Protocol/v1.md`, section 8), kept in the user's Downloads folder.
/// Each is written to a temporary file while it comes, and moved into Downloads under its own name, numbered if the
/// folder has a file by that name already, once the phone's `end` says it is whole.
///
/// Files are written on a queue of their own, never the session's: the first look into Downloads may wait for the
/// person to allow it on the Mac, while the phone's input goes on.
nonisolated final class FileInbox: @unchecked Sendable {
  private struct Transfer {
    let name: String
    let size: UInt64
    let partial: URL
    let handle: FileHandle
    var taken: UInt64 = 0
    /// What the last `took` said.
    var told: UInt64 = 0
  }

  private let queue = DispatchQueue(label: "PinnaceHost.files", qos: .utility)
  private let send: @Sendable (FileMessage) -> Void
  private var transfers: [UInt32: Transfer] = [:]

  /// `send` puts a step back to the phone on its way, from any thread.
  init(send: @escaping @Sendable (FileMessage) -> Void) {
    self.send = send
  }

  /// Takes an offer, data, end or cancel from the phone.
  func receive(_ message: FileMessage) {
    queue.async { [self] in
      switch message {
      case .offer(let transfer, let size, let name):
        guard transfers[transfer] == nil else { return }
        // Looks into Downloads now, not once the file is whole: a Mac that won't let the app in refuses the file up front.
        guard (try? FileManager.default.contentsOfDirectory(atPath: URL.downloadsDirectory.path)) != nil
        else { return send(.cancel(transfer: transfer)) }
        let partial = FileManager.default.temporaryDirectory.appending(path: "Pinnace-\(UUID().uuidString)")
        guard FileManager.default.createFile(atPath: partial.path, contents: nil),
              let handle = try? FileHandle(forWritingTo: partial)
        else { return send(.cancel(transfer: transfer)) }
        transfers[transfer] = Transfer(name: name, size: size, partial: partial, handle: handle)
      case .data(let transfer, let bytes):
        guard var file = transfers[transfer] else { return }
        guard file.taken + UInt64(bytes.count) <= file.size, (try? file.handle.write(contentsOf: bytes)) != nil else {
          return cancel(transfer)
        }
        file.taken += UInt64(bytes.count)
        if file.taken - file.told >= fileTookEvery() || file.taken == file.size {
          file.told = file.taken
          send(.took(transfer: transfer, bytes: file.taken))
        }
        transfers[transfer] = file
      case .end(let transfer):
        guard let file = transfers[transfer] else { return }
        guard file.taken == file.size, let kept = keep(file) else { return cancel(transfer) }
        transfers[transfer] = nil
        log.notice("Kept a file of \(file.size) bytes from the phone in Downloads")
        send(.kept(transfer: transfer, name: kept.lastPathComponent))
        // Bounces the Downloads stack in the Dock, as a browser's finished download does.
        DistributedNotificationCenter.default().post(name: .init("com.apple.DownloadFileFinished"), object: kept.path)
      case .cancel(let transfer):
        drop(transfer)
      case .took, .kept:
        // Only a phone sends files; the session refuses these from one.
        return
      }
    }
  }

  /// Drops every file still coming, as the connection ended.
  func stop() {
    queue.async { [self] in transfers.keys.forEach(drop) }
  }

  private func cancel(_ transfer: UInt32) {
    drop(transfer)
    send(.cancel(transfer: transfer))
  }

  private func drop(_ transfer: UInt32) {
    guard let file = transfers.removeValue(forKey: transfer) else { return }
    try? file.handle.close()
    try? FileManager.default.removeItem(at: file.partial)
  }

  /// Moves a whole file into Downloads under the first of its name, "name 2.ext", "name 3.ext"… that is free, and
  /// answers where it went.
  private func keep(_ file: Transfer) -> URL? {
    guard (try? file.handle.close()) != nil else { return nil }
    let stem = (file.name as NSString).deletingPathExtension
    let suffix = (file.name as NSString).pathExtension
    let target = (1...).lazy
      .map { number in
        let name = number == 1 ? file.name : suffix.isEmpty ? "\(stem) \(number)" : "\(stem) \(number).\(suffix)"
        return URL.downloadsDirectory.appending(path: name, directoryHint: .notDirectory)
      }
      .first { !FileManager.default.fileExists(atPath: $0.path) }
    guard let target, (try? FileManager.default.moveItem(at: file.partial, to: target)) != nil else { return nil }
    return target
  }
}
