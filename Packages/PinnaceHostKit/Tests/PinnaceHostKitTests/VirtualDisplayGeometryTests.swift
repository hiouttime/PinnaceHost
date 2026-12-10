import PinnaceProtocol
import Testing
@testable import PinnaceHostKit

/// A display locked to a smaller saved mode by WindowServer shrinks `areaSize` uniformly so the phone sees the full
/// desktop at its true aspect ratio with aligned touch input.
@Test func stageFitsWithinConstrainedDisplayPreservingAspect() {
  let usable = DisplaySize(width: 1024, height: 706)
  let fitted = VirtualDisplay.fit(DisplaySize(width: 660, height: 1194), within: usable)
  #expect(fitted == DisplaySize(width: 390, height: 706))
}

/// When the display accommodates the requested viewport, `fit` leaves the stage dimensions untouched.
@Test func stageKeepsRequestedSizeWhenDisplayHoldsIt() {
  let asked = DisplaySize(width: 660, height: 1194)
  #expect(VirtualDisplay.fit(asked, within: DisplaySize(width: 1194, height: 1226)) == asked)
}

/// Fitting hits the tighter axis exactly without IEEE-754 truncation and never drops below 2x2 points.
@Test func stageNeverExceedsConstrainedBounds() {
  #expect(VirtualDisplay.fit(DisplaySize(width: 660, height: 1194), within: DisplaySize(width: 400, height: 400))
    == DisplaySize(width: 221, height: 400))
  #expect(VirtualDisplay.fit(DisplaySize(width: 980, height: 700), within: DisplaySize(width: 700, height: 700))
    == DisplaySize(width: 700, height: 500))
  #expect(VirtualDisplay.fit(DisplaySize(width: 660, height: 1194), within: DisplaySize(width: 1, height: 1))
    == DisplaySize(width: 2, height: 2))
}

/// Ring rotation starts at the remembered clean serial in `1...4` and falls back to `1` when unset or out of range.
@Test func serialOrderRotatesThroughBoundedPool() {
  #expect(VirtualDisplay.serialOrder(startingAt: 0) == [1, 2, 3, 4])
  #expect(VirtualDisplay.serialOrder(startingAt: 1) == [1, 2, 3, 4])
  #expect(VirtualDisplay.serialOrder(startingAt: 2) == [2, 3, 4, 1])
  #expect(VirtualDisplay.serialOrder(startingAt: 4) == [4, 1, 2, 3])
  #expect(VirtualDisplay.serialOrder(startingAt: 9) == [1, 2, 3, 4])
}
