import Carbon
import Foundation

/// Keeps the Mac on a plain keyboard layout, such as ABC, while it is held, then selects again the input source that
/// was selected before.
///
/// The phone composes text with its own input method and sends it finished, so a Mac input method such as Pinyin would
/// only catch the phone's keys in a composition of its own. An app that brings its own input source forward, as
/// "Automatically switch to a document's input source" does, is switched back.
@MainActor
public final class KeyboardLayoutHold {
  private let previous = TISCopyCurrentKeyboardInputSource().takeRetainedValue()
  private let watch: Task<Void, Never>

  public init() {
    Self.selectLayout()
    watch = Task {
      let changed = Notification.Name(kTISNotifySelectedKeyboardInputSourceChanged as String)
      for await _ in DistributedNotificationCenter.default().notifications(named: changed) { Self.selectLayout() }
    }
  }

  public func release() {
    watch.cancel()
    TISSelectInputSource(previous)
  }

  /// Selects the keyboard layout input methods type ASCII with, unless a keyboard layout is already selected.
  private static func selectLayout() {
    let current = TISCopyCurrentKeyboardInputSource().takeRetainedValue()
    let type = TISGetInputSourceProperty(current, kTISPropertyInputSourceType)
      .map { Unmanaged<CFString>.fromOpaque($0).takeUnretainedValue() as String }
    guard type != kTISTypeKeyboardLayout as String else { return }
    TISSelectInputSource(TISCopyCurrentASCIICapableKeyboardLayoutInputSource().takeRetainedValue())
  }
}
