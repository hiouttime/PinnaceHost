import PinnaceProtocol
import Testing
@testable import PinnaceHostKit

/// A display that ended up smaller than the phone asked for (another remote-desktop app's saved display configuration
/// can leave it at 1024x768) must shrink the stage uniformly: the phone then sees the whole desktop at the right
/// shape, instead of part of it stretched and touches landing elsewhere.
@Test func stageFitsTheDisplayItReallyGot() {
  let usable = DisplaySize(width: 1024, height: 706)
  let fitted = VirtualDisplay.fit(DisplaySize(width: 660, height: 1194), within: usable)
  #expect(fitted.width <= usable.width)
  #expect(fitted.height <= usable.height)
  let asked = 660.0 / 1194.0
  let got = Double(fitted.width) / Double(fitted.height)
  #expect(abs(got - asked) < 0.01)
}

/// When the display holds the phone's size, the stage stays exactly as the phone asked; nothing is scaled.
@Test func stageKeepsThePhoneSizeWhenTheDisplayHoldsIt() {
  let asked = DisplaySize(width: 660, height: 1194)
  let fitted = VirtualDisplay.fit(asked, within: DisplaySize(width: 1193, height: 1226))
  #expect(fitted.width == asked.width)
  #expect(fitted.height == asked.height)
}

/// Fitting never enlarges past the display it is given, whichever side is short.
@Test func stageNeverGrowsPastTheDisplay() {
  for bounds in [DisplaySize(width: 400, height: 400), DisplaySize(width: 2000, height: 300)] {
    let fitted = VirtualDisplay.fit(DisplaySize(width: 660, height: 1194), within: bounds)
    #expect(fitted.width <= bounds.width)
    #expect(fitted.height <= bounds.height)
    #expect(fitted.width >= 2 && fitted.height >= 2)
  }
}

/// The serial that worked last time is tried first, so a serial carrying a saved configuration doesn't cost every new
/// session its two-second trial; an unset or out-of-range value leaves the plain order.
@Test func serialOrderStartsWithTheOneThatWorkedLastTime() {
  #expect(VirtualDisplay.serialOrder(preferring: 2) == [2, 1, 3, 4])
  #expect(VirtualDisplay.serialOrder(preferring: nil) == [1, 2, 3, 4])
  #expect(VirtualDisplay.serialOrder(preferring: 9) == [1, 2, 3, 4])
}
