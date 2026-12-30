import ApplicationServices
import CoreGraphics

// The private system calls the host relies on, declared in one place. `WindowServer` and `TouchBarReader` load a few
// more by name at run time, so a macOS without them leaves those features out instead of failing to launch.

/// The CGWindowID behind an AX window; private, but stable since Mac OS X 10.5 and used by every window manager.
@_silgen_name("_AXUIElementGetWindow")
func axWindowID(_ element: AXUIElement, _ id: UnsafeMutablePointer<CGWindowID>) -> AXError

@_silgen_name("CGSMainConnectionID")
func CGSMainConnectionID() -> UInt32

/// Private SkyLight call that window switchers such as AltTab use to capture windows off screen.
@_silgen_name("CGSHWCaptureWindowList")
func CGSHWCaptureWindowList(
  _ connection: UInt32, _ windows: UnsafeMutablePointer<CGWindowID>, _ count: UInt32, _ options: UInt32
) -> Unmanaged<CFArray>?

/// Ignore the global clip shape (1 << 11), at nominal rather than Retina resolution (1 << 9), full size even under
/// Stage Manager (1 << 19).
let captureOptions: UInt32 = 1 << 11 | 1 << 9 | 1 << 19

@_silgen_name("_CGSDefaultConnection")
func CGSDefaultConnection() -> Int32

/// Counts every time an app sets the pointer, read from memory WindowServer shares, so a look costs nothing.
@_silgen_name("CGSCurrentCursorSeed")
func CGSCurrentCursorSeed() -> Int32

/// Sets a property of a WindowServer connection, such as `SetsCursorInBackground`.
@_silgen_name("CGSSetConnectionProperty")
func CGSSetConnectionProperty(_ connection: Int32, _ target: Int32, _ key: CFString, _ value: CFTypeRef) -> Int32

/// What `WindowServer` asks a Metal device before it gives a 10-bit YUV picture its textures. Optional, so a macOS
/// without it reads as nil.
@objc protocol TenBitVideoSupport {
  @objc optional var supportsYCBCRFormats12: Bool { get }
}

@_silgen_name("CoreDockGetAutoHideEnabled")
func CoreDockGetAutoHideEnabled() -> DarwinBoolean

@_silgen_name("CoreDockSetAutoHideEnabled")
func CoreDockSetAutoHideEnabled(_ enabled: Bool)

@_silgen_name("CoreDockGetOrientationAndPinning")
func CoreDockGetOrientationAndPinning(
  _ orientation: UnsafeMutablePointer<Int32>, _ pinning: UnsafeMutablePointer<Int32>
)

@_silgen_name("CoreDockSetOrientationAndPinning")
func CoreDockSetOrientationAndPinning(_ orientation: Int32, _ pinning: Int32)
