import AppKit
import OSLog
import PinnaceCore
import PinnaceHostKit
import PinnaceProtocol
import UniformTypeIdentifiers

private let log = Logger.host("Drag")

/// Lets files be dragged between the operating phone's screen and the stage as if both were one Mac's: a drag that comes
/// over the stage goes on as one of this Mac's own, and the phone hears which files are dragged here, to go on with them
/// once they leave the stage.
@MainActor
final class DragFeed {
  private let pointer: StagePointer
  /// The drag pasteboard's count as the phone's left button went down, and whether that press drags files; nil while the
  /// button is up.
  private var press: (count: Int, dragsFiles: Bool)?
  /// The drag the phone carries, or the last one it did.
  private var carried: CarriedDrag?
  /// The phone's own files among those it carries: all of them, or none when they are this Mac's, coming back.
  private var promised: [PromisedFile] = []
  /// Drags what nothing took as promised once more; cancelled as the person goes on to something else.
  private var retry: Task<Void, Never>?

  init(pointer: StagePointer) {
    self.pointer = pointer
  }

  /// Begins a drag at `location` of `items`: the phone's own, still to come by its session's `files`, or this Mac's, coming
  /// back. The phone shows them at `frames`. All in global display points.
  func enter(at location: CGPoint, items: [DragItem], frames: [CGRect], files: HostFiles) {
    press = nil
    retry?.cancel()
    promised = []
    let writers = items.map { item -> any NSPasteboardWriting in
      if let path = files.offered(transfer: item.transfer) { return NSURL(fileURLWithPath: path) }
      // What took a file may ask for it once the phone is gone.
      let file = PromisedFile(item) { [weak files] place in
        await files?.fetch(transfer: item.transfer, path: place?.path(percentEncoded: false))
      }
      promised.append(file)
      return file.provider
    }
    carried = CarriedDrag(
      of: Array(zip(writers, frames.map { $0.offsetBy(dx: -location.x, dy: -location.y) })), at: location, with: pointer,
      after: carried)
  }

  /// Drops what the phone carries at `location`. What takes a file of the phone's gets it to where it wants it.
  ///
  /// Many apps take only files that are there already. If nothing takes these, they are fetched to Downloads and dragged
  /// from there to the same place, and stay there if nothing takes them then either.
  func drop(at location: CGPoint) {
    guard let drag = carried, drag.isHeld else { return }
    drag.drop(at: location) { [weak self, promised] in
      self?.retry = Task {
        // Asked for all at once, so the phone lists them all.
        let fetches = promised.map { file in Task { await file.fetch(nil) } }
        var files: [NSURL] = []
        for fetch in fetches {
          if let name = await fetch.value { files.append(URL.downloadsDirectory.appending(path: name) as NSURL) }
        }
        guard let self, !files.isEmpty, files.count == promised.count, !Task.isCancelled else { return }
        let again = CarriedDrag(
          of: Array(zip(files, drag.files.map(\.frame))), at: location, with: self.pointer, after: self.carried)
        self.carried = again
        again.drop(at: location)
      }
    }
  }

  /// The person does something else here, which files still on their way aren't to be dropped into.
  func acted() {
    retry?.cancel()
  }

  /// Lets go of whatever the pointer holds. Files it drags are dropped nowhere: a phone gone mid-drag would otherwise move
  /// them into the folder that happens to be under it.
  func leave() {
    retry?.cancel()
    if let carried, !carried.isOver { return carried.leave() }
    guard press?.dragsFiles == true, let location = CGEvent(source: nil)?.location else { return pointer.releaseButtons() }
    press = nil
    carried = CarriedDrag(underWayAt: location, with: pointer)
    carried?.leave()
  }

  /// What was under the carried files moves, so they are dropped nowhere.
  func stageWillResize() {
    retry?.cancel()
    carried?.leave()
  }

  /// Returns once the pointer has let go of what `leave` took from it.
  func settle() async {
    await carried?.life?.value
  }

  /// Takes the pointer events that belong to a drag the phone carries: those that hold its files, which move nothing once
  /// it let go of them, and every other until the pointer is free. Answers whether it took this one.
  func takes(_ location: CGPoint, buttons: UInt8) -> Bool {
    let holdsFiles = buttons & 1 << 3 != 0
    guard let carried, !carried.isOver else { return holdsFiles }
    if holdsFiles { carried.move(to: location) }
    return true
  }

  /// Tells the phone, by its session's `files`, once its press, moved with `buttons` held, drags some. Nothing tells of a
  /// drag beginning, but the app it begins in puts them on the drag pasteboard.
  func look(buttons: UInt8, files: HostFiles) {
    if buttons != 0 { acted() }
    let pasteboard = NSPasteboard(name: .drag)
    guard buttons & 1 != 0 else { return press = nil }
    guard let press else { return self.press = (pasteboard.changeCount, false) }
    guard !press.dragsFiles, pasteboard.changeCount != press.count, pasteboard.types?.contains(.fileURL) == true,
          let urls = pasteboard.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [NSURL],
          !urls.isEmpty
    else { return }
    self.press = (press.count, true)
    // The Finder may name them by number instead of by path.
    files.drag(paths: urls.map { ($0.filePathURL ?? $0 as URL).path(percentEncoded: false) })
  }
}

/// A file the phone carries, promised to what takes it.
@MainActor
private final class PromisedFile: NSObject, NSFilePromiseProviderDelegate {
  private let item: DragItem
  /// Gets the file to a place, or without one to Downloads, and answers its name there. The phone gives it only once it let
  /// go of it.
  let fetch: (URL?) async -> String?

  init(_ item: DragItem, fetch: @escaping (URL?) async -> String?) {
    self.item = item
    self.fetch = fetch
  }

  /// What goes on the pasteboard.
  var provider: NSFilePromiseProvider {
    let type = UTType(
      filenameExtension: (item.name as NSString).pathExtension, conformingTo: item.isFolder ? .directory : .data
    ) ?? (item.isFolder ? .folder : .data)
    let provider = NSFilePromiseProvider(fileType: type.identifier, delegate: self)
    // Something may ask for the file long after the drag, and nothing else keeps the delegate.
    provider.userInfo = self
    return provider
  }

  func filePromiseProvider(_ provider: NSFilePromiseProvider, fileNameForType fileType: String) -> String {
    (item.name as NSString).lastPathComponent
  }

  func operationQueue(for provider: NSFilePromiseProvider) -> OperationQueue { .main }

  func filePromiseProvider(_ provider: NSFilePromiseProvider, writePromiseTo url: URL) async throws {
    log.info("A file is wanted where it was dropped")
    // The phone tells of it, so nothing here has to.
    guard await fetch(url) != nil else { throw CocoaError(.userCancelled) }
  }
}

/// One drag the phone carries over the stage. Its files are dragged by the system itself, so apps show where they take
/// them and take them as from any other: a clear panel under the pointer takes a posted press and begins the drag, and
/// posted moves carry it.
///
/// The same panel ends a drag without dropping it: once the drag is over it, which takes nothing, it is let go of.
@MainActor
private final class CarriedDrag: NSView, NSDraggingSource {
  /// The phone hasn't let go of it.
  private(set) var isHeld = true
  /// The pointer let go of the files, and is anyone's again.
  private(set) var isOver = false
  /// Runs the drag from its press to its panel's end.
  private(set) var life: Task<Void, Never>?
  /// What it drags, and where that shows from the pointer, down and to the right.
  let files: [(writer: any NSPasteboardWriting, frame: CGRect)]
  private let pointer: StagePointer
  private var location: CGPoint
  /// Where the phone takes the drag; finished once it lets go.
  private let moves: AsyncStream<CGPoint>.Continuation
  /// It is let go of over what is there, not over the panel. Called if nothing there takes it.
  private var untaken: (() -> Void)?
  /// The system's drag runs.
  private var isDragging: Bool
  /// The drag came over the panel since that was last put under it.
  private var isCaught = false
  /// AppKit doesn't promise to keep a drag's source.
  private var untilEnded: CarriedDrag?

  private let panel: NSPanel = {
    let panel = NSPanel(
      contentRect: CGRect(x: 0, y: 0, width: 40, height: 40), styleMask: [.borderless, .nonactivatingPanel],
      backing: .buffered, defer: false)
    // Above every app, but below the picture of what is dragged: a drag only sees windows under that.
    panel.level = NSWindow.Level(rawValue: Int(CGWindowLevelForKey(.draggingWindow)) - 1)
    panel.collectionBehavior = [.canJoinAllSpaces, .stationary, .ignoresCycle, .fullScreenAuxiliary]
    panel.backgroundColor = .clear
    panel.isOpaque = false
    panel.hasShadow = false
    panel.hidesOnDeactivate = false
    panel.isReleasedWhenClosed = false
    panel.animationBehavior = .none
    return panel
  }()

  /// Begins a drag of `files` at `location`, in global display points, once the one before it is over.
  convenience init(
    of files: [(any NSPasteboardWriting, CGRect)], at location: CGPoint, with pointer: StagePointer, after previous: CarriedDrag?
  ) {
    self.init(files, at: location, with: pointer, isDragging: false, after: previous?.life)
  }

  /// Takes over the drag an app here began under the phone's pointer.
  convenience init(underWayAt location: CGPoint, with pointer: StagePointer) {
    self.init([], at: location, with: pointer, isDragging: true, after: nil)
  }

  private init(
    _ files: [(any NSPasteboardWriting, CGRect)], at location: CGPoint, with pointer: StagePointer, isDragging: Bool,
    after previous: Task<Void, Never>?
  ) {
    self.files = files.map { (writer: $0, frame: $1) }
    (self.location, self.pointer, self.isDragging) = (location, pointer, isDragging)
    let (stream, moves) = AsyncStream.makeStream(of: CGPoint.self)
    self.moves = moves
    super.init(frame: CGRect(x: 0, y: 0, width: 40, height: 40))
    // What isn't asked about a drag isn't what it is over.
    registerForDraggedTypes([.fileURL] + NSFilePromiseReceiver.readableDraggedTypes.map { NSPasteboard.PasteboardType($0) })
    panel.contentView = self
    life = Task {
      await previous?.value
      await run(stream)
    }
  }

  required init?(coder: NSCoder) { nil }

  func move(to location: CGPoint) {
    moves.yield(location)
  }

  /// Lets go of it at `location`, over what is there. `untaken` is called if nothing there takes it.
  func drop(at location: CGPoint, untaken: @escaping () -> Void = {}) {
    self.untaken = untaken
    move(to: location)
    leave()
  }

  /// Lets go of it over nothing, unless it is being dropped.
  func leave() {
    isHeld = false
    moves.finish()
  }

  private func run(_ moves: AsyncStream<CGPoint>) async {
    if !isDragging { await begin() }
    for await to in moves where isDragging {
      location = to
      pointer.move(to: location, buttons: 1)
    }
    if untaken != nil, isDragging {
      await uncover()
    } else {
      await cover()
      untaken?()
    }
    pointer.move(to: location, buttons: 0)
    // One that began in another app doesn't tell its end, so it gets all the time this waits.
    await wait { !self.isDragging }
    if untilEnded != nil { log.error("A drag goes on after it was let go of") }
    isOver = true
    // A release that ended no drag reaches the panel on its own time, and must not find it gone.
    try? await Task.sleep(for: .milliseconds(100))
    panel.orderOut(nil)
  }

  /// Presses the panel, and nothing else: without it under the pointer there is no drag.
  private func begin() async {
    await cover()
    if isCovered {
      pointer.move(to: location, buttons: 1)
      await wait { self.isDragging }
    }
    log.info("\(self.isDragging ? "Began" : "Couldn't begin", privacy: .public) a drag of \(self.files.count) files")
  }

  /// Puts the panel under the pointer, and the drag, if one runs, over it.
  private func cover() async {
    let point = cocoaLocation
    panel.setFrameOrigin(CGPoint(x: point.x - 20, y: point.y - 20))
    panel.ignoresMouseEvents = false
    panel.orderFrontRegardless()
    await wait { self.isCovered }
    guard isDragging else { return pointer.move(to: location, buttons: 0) }
    isCaught = false
    // A drag sees what is under it as it moves, and the app it began in may be slow to look.
    for step in 1...100 where isDragging && !isCaught {
      pointer.move(to: CGPoint(x: location.x + CGFloat(step % 2), y: location.y), buttons: 1)
      try? await Task.sleep(for: .milliseconds(20))
    }
    if isDragging, !isCaught { log.error("A drag to be let go of over nothing didn't come over the panel, under the pointer: \(self.isCovered)") }
  }

  /// Puts the drag over what is under the panel, which has to see it come before it can take it, and doesn't tell.
  private func uncover() async {
    panel.ignoresMouseEvents = true
    await wait { !self.isCovered }
    for offset in [2.0, 1, 0] {
      pointer.move(to: CGPoint(x: location.x - offset, y: location.y), buttons: 1)
      try? await Task.sleep(for: .milliseconds(100))
    }
  }

  /// Whether a press at the pointer would come to the panel.
  private var isCovered: Bool {
    NSWindow.windowNumber(at: cocoaLocation, belowWindowWithWindowNumber: 0) == panel.windowNumber
  }

  private var cocoaLocation: CGPoint {
    CGPoint(x: location.x, y: CGDisplayBounds(CGMainDisplayID()).height - location.y)
  }

  /// Waits up to half a second for `condition`: the window server doesn't tell when it is done.
  private func wait(until condition: () -> Bool) async {
    for _ in 0..<50 where !condition() { try? await Task.sleep(for: .milliseconds(10)) }
  }

  // MARK: - The system's drag

  override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

  override func mouseDown(with event: NSEvent) {
    guard !isDragging, !isOver, !files.isEmpty else { return }
    let session = beginDraggingSession(with: files.map { writer, frame in
      let item = NSDraggingItem(pasteboardWriter: writer)
      // The phone shows the files itself. What an app here shows for them, or places them by, is to be where that is.
      item.setDraggingFrame(
        CGRect(x: bounds.midX + frame.minX, y: bounds.midY - frame.maxY, width: frame.width, height: frame.height),
        contents: nil)
      return item
    }, event: event, source: self)
    session.animatesToStartingPositionsOnCancelOrFail = false
    isDragging = true
    untilEnded = self
    // What is under the panel is what the files are over from here on.
    panel.ignoresMouseEvents = true
  }

  func draggingSession(_ session: NSDraggingSession, sourceOperationMaskFor context: NSDraggingContext) -> NSDragOperation {
    [.copy, .move, .generic]
  }

  func draggingSession(_ session: NSDraggingSession, endedAt screenPoint: NSPoint, operation: NSDragOperation) {
    log.info("A drag ended \(self.untaken == nil ? "left" : "dropped", privacy: .public), taken as \(operation.rawValue)")
    isDragging = false
    untilEnded = nil
    if operation.isEmpty { untaken?() }
  }

  // MARK: - Over the panel

  override func draggingEntered(_ sender: any NSDraggingInfo) -> NSDragOperation { draggingUpdated(sender) }

  override func draggingUpdated(_ sender: any NSDraggingInfo) -> NSDragOperation {
    isCaught = true
    return []
  }
}
