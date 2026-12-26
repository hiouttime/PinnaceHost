// This Mac's simulators, the pictures on their screens, and touches, buttons and settings, through CoreSimulator's
// private interfaces as Xcode 27 ships them. It is loaded when first asked for: a Mac without Xcode doesn't have it. An
// interface that changed gives no simulators or no screens, never an exception.
#import <CoreGraphics/CoreGraphics.h>
#import <Foundation/Foundation.h>
#import <IOSurface/IOSurfaceRef.h>

NS_ASSUME_NONNULL_BEGIN

/// The side of a screen's surface the top of its picture is at, as the values CoreSimulator gives: the surface stays as
/// the hardware holds it, and a device turned on its side draws into it sideways.
typedef NS_CLOSED_ENUM(uint32_t, PNSimulatorOrientation) {
  PNSimulatorOrientationUpright = 1,
  PNSimulatorOrientationUpsideDown = 2,
  PNSimulatorOrientationTopAtLeft = 3,
  PNSimulatorOrientationTopAtRight = 4,
} NS_SWIFT_NAME(SimulatorOrientation);

/// One of a simulator's own screens; those it would show on a TV or over AirPlay are left out.
NS_SWIFT_NAME(SimulatorScreen) NS_SWIFT_SENDABLE
@interface PNSimulatorScreen : NSObject
/// What touches and `simctl` know it by: 1, and another for the inner screen of a device that folds.
@property(readonly) uint32_t number;
/// In the way the hardware holds it, whichever way the device is turned.
@property(readonly) CGSize pixelSize;
/// The way its picture is turned: the app in front decides, so a device on its side may still show an upright one.
@property(readonly) PNSimulatorOrientation orientation;
/// The name of the artwork Xcode draws the body around it from, as `phone11`; nil for a device without a body, as a TV.
@property(readonly, nullable) NSString *body;
/// A PDF of its shape, nil for a rectangle.
@property(readonly, nullable) NSURL *shape;

/// Calls `frame` on `queue` with the screen's surface now, and each time its picture changes: a still screen calls
/// nothing. The simulator draws the next picture into the same surface. `turned` is called when `orientation` changes.
- (void)startOnQueue:(dispatch_queue_t)queue
               frame:(void (^NS_SWIFT_SENDABLE)(IOSurfaceRef surface))frame
              turned:(void (^NS_SWIFT_SENDABLE)(PNSimulatorOrientation orientation))turned;
- (void)stop;
- (instancetype)init NS_UNAVAILABLE;
@end

/// By the values the simulator takes.
typedef NS_ENUM(uint64_t, PNSimulatorTouch) {
  PNSimulatorTouchBegan = 0,
  PNSimulatorTouchMoved = 1,
  PNSimulatorTouchEnded = 2,
} NS_SWIFT_NAME(SimulatorTouch);

/// The edge of the surface a touch began at, where the system takes it: the one at the picture's bottom goes home.
typedef NS_ENUM(uint64_t, PNSimulatorEdge) {
  PNSimulatorEdgeNone = 0,
  PNSimulatorEdgeTop = 1,
  PNSimulatorEdgeLeft = 2,
  PNSimulatorEdgeBottom = 3,
  PNSimulatorEdgeRight = 4,
} NS_SWIFT_NAME(SimulatorEdge);

typedef NS_ENUM(NSInteger, PNSimulatorButton) {
  PNSimulatorButtonHome,
  /// The one that locks the screen, or wakes it.
  PNSimulatorButtonSide,
  PNSimulatorButtonVolumeUp,
  PNSimulatorButtonVolumeDown,
  PNSimulatorButtonAction,
} NS_SWIFT_NAME(SimulatorButton);

NS_SWIFT_NAME(Simulator) NS_SWIFT_SENDABLE
@interface PNSimulator : NSObject
@property(readonly) NSUUID *identifier;
@property(readonly) NSString *name;
/// Its system and version, as `iOS 27.2`.
@property(readonly) NSString *system;
@property(readonly) BOOL isBooted;
/// Whether it was ever booted. Xcode makes one of each current model, most of which never are.
@property(readonly) BOOL wasUsed;

/// Every simulator of this Mac that can run, by the Xcode at `xcode` (`/Applications/Xcode.app`). Blocks while
/// CoreSimulator answers.
+ (NSArray<PNSimulator *> *)simulatorsOfXcode:(NSURL *)xcode;

/// Calls `changed` on `queue` from now on, whenever a simulator is made, deleted, booted or shut down, whoever did it.
+ (void)followSimulatorsOfXcode:(NSURL *)xcode
                          queue:(dispatch_queue_t)queue
                        changed:(void (^NS_SWIFT_SENDABLE)(void))changed;

/// The screens of a simulator that is running. Blocks while it answers.
- (NSArray<PNSimulatorScreen *> *)screens;

/// Turns the device so that an app which follows it draws its picture this way. Answers whether the device took it; one
/// that folds says so and stays as it is.
- (BOOL)turnTo:(PNSimulatorOrientation)orientation;

/// Opens a device that folds to `angle` degrees, from 0, closed, to 180, flat. It lights the screen that goes with it
/// about a second later. Answers whether there was something to tell.
- (BOOL)foldTo:(double)angle;
/// Holds a device that folds on its side, or as it is made to be held: upright when closed, wide when open.
- (BOOL)holdSideways:(BOOL)sideways;

/// Touches the screen `number` at `point`, in fractions of its surface, with a second finger at `second` when it isn't
/// null. `edge` stays the same for a whole touch. A device that is still starting may miss it.
- (void)touch:(PNSimulatorTouch)touch
              at:(CGPoint)point
          second:(const CGPoint *_Nullable)second
        fromEdge:(PNSimulatorEdge)edge
        onScreen:(uint32_t)number;

/// Presses `button`, `times` in quick succession, and returns before it is let go. Answers whether the device has
/// buttons; one that is still starting may miss the press all the same.
- (BOOL)press:(PNSimulatorButton)button times:(NSInteger)times;

/// Posts the Darwin notification `name` in the device. Answers whether it was taken.
- (BOOL)post:(NSString *)name;
/// Sets the state that goes with the Darwin notification `name`, and posts it.
- (BOOL)post:(NSString *)name state:(uint64_t)state;
- (uint64_t)stateOf:(NSString *)name;
- (BOOL)warnOfMemory;

@property(readonly) BOOL isDark;
- (BOOL)setDark:(BOOL)dark;
/// From 1, the smallest, over 4, the standard, to 12, the largest of the accessibility sizes; 0 when it isn't told.
@property(readonly) NSInteger textSize;
- (BOOL)setTextSize:(NSInteger)size;

/// A PDF of what covers the top of its first screen.
@property(readonly, nullable) NSURL *sensorBar;
/// Its screens' pixels to a point.
@property(readonly) double scale;
- (instancetype)init NS_UNAVAILABLE;
@end

NS_ASSUME_NONNULL_END
