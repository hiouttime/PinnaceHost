#import "SimulatorBridge.h"

#import <IOKit/IOCFSerialize.h>
#import <dlfcn.h>
#import <mach/mach.h>
#import <xpc/xpc.h>

// The private interfaces used, under names of their own: a second protocol called `SimScreen` could stand in for the
// real one where CoreSimulator makes its proxies from the runtime's.
@protocol PNServiceContext <NSObject>
+ (id)sharedServiceContextForDeveloperDir:(NSString *)directory error:(NSError **)error;
- (id)defaultDeviceSetWithError:(NSError **)error;
@end

@protocol PNDeviceSet <NSObject>
- (unsigned long long)registerNotificationHandlerOnQueue:(dispatch_queue_t)queue
                                                 handler:(void (^)(NSDictionary *notification))handler;
@end

@protocol PNDevice <NSObject>
- (mach_port_t)lookup:(NSString *)service error:(NSError **)error;
- (BOOL)postDarwinNotification:(NSString *)name error:(NSError **)error;
- (BOOL)darwinNotificationSetState:(uint64_t)state name:(NSString *)name error:(NSError **)error;
- (BOOL)darwinNotificationGetState:(uint64_t *)state name:(NSString *)name error:(NSError **)error;
- (BOOL)simulateMemoryWarningWithError:(NSError **)error;
- (NSInteger)currentUIInterfaceStyle;
- (BOOL)setUIInterfaceStyle:(NSInteger)style error:(NSError **)error;
- (NSInteger)currentContentSizeCategory;
- (BOOL)setContentSizeCategory:(NSInteger)category error:(NSError **)error;
@end

@protocol PNPort <NSObject>
- (NSArray *)ioPorts;
- (id)descriptor;
@end

@protocol PNScreenProperties <NSObject>
@property(readonly) NSString *name;
@property(readonly) uint32_t screenID;
@property(readonly) NSString *chromeIdentifier;
@property(readonly) NSURL *maskPDF;
@property(readonly) uint32_t uiOrientation;
@property(readonly) unsigned long long screenType;
@property(readonly) CGSize pixelSize;
@end

@protocol PNScreen <NSObject>
@property(readonly) id<PNScreenProperties> screenProperties;
- (void)registerScreenCallbacksWithUUID:(NSUUID *)uuid
                          callbackQueue:(dispatch_queue_t)queue
                          frameCallback:(void (^)(void))frame
                surfacesChangedCallback:(void (^)(id unmasked, id masked))surfaces
              propertiesChangedCallback:(void (^)(id<PNScreenProperties> properties))properties;
- (void)unregisterScreenCallbacksWithUUID:(NSUUID *)uuid;
@end

@protocol PNScreenAdapter <NSObject>
- (void)enumerateScreensWithCompletionQueue:(dispatch_queue_t)queue
                          completionHandler:(void (^)(NSArray *screens, NSError *error))handler;
@end

// What libxpc has for a connection from the Mac to a service inside a simulator.
extern xpc_object_t xpc_endpoint_create_mach_port_4sim(mach_port_t, uint64_t, uint64_t)
  __attribute__((weak_import, ns_returns_retained));
extern void xpc_connection_enable_sim2host_4sim(xpc_connection_t) __attribute__((weak_import));

/// The service that takes the touches and buttons of Xcode's own windows. It turns SimulatorKit's older way in off as it
/// starts, and touches sent that way are then lost after some boots, or reach a foldable's other screen.
static const char *const inputService = "com.apple.coredevice.feature.remote.hid.digitizer";

static id orNil(id (^read)(void)) {
  @try {
    return read();
  } @catch (NSException *exception) {
    NSLog(@"A simulator interface changed: %@", exception);
    return nil;
  }
}

/// Whether `act` was done, logging why it wasn't.
static BOOL did(NSString *what, BOOL (^act)(NSError **error)) {
  return [orNil(^id {
    NSError *error;
    BOOL done = act(&error);
    if (!done) NSLog(@"The simulator didn't take %@: %@", what, error);
    return @(done);
  }) boolValue];
}

static xpc_object_t inputPoint(CGPoint point) {
  xpc_object_t place = xpc_dictionary_create(NULL, NULL, 0);
  xpc_dictionary_set_double(place, "x", point.x);
  xpc_dictionary_set_double(place, "y", point.y);
  return place;
}

static xpc_object_t inputMessage(const char *type, xpc_object_t payload) {
  xpc_object_t message = xpc_dictionary_create(NULL, NULL, 0);
  xpc_dictionary_set_string(message, "messageType", type);
  xpc_dictionary_set_string(message, "featureIdentifier", inputService);
  xpc_dictionary_set_bool(message, "isBarrier", false);
  xpc_dictionary_set_value(message, "payload", payload);
  return message;
}

static PNSimulatorOrientation known(uint32_t orientation) {
  return orientation >= 1 && orientation <= 4 ? orientation : PNSimulatorOrientationUpright;
}

/// The Mac's simulators, by the Xcode first asked with: CoreSimulator can't be unloaded to take another's.
static id deviceSet(NSURL *xcode) {
  static id set;
  static dispatch_once_t once;
  dispatch_once(&once, ^{
    dlopen("/Library/Developer/PrivateFrameworks/CoreSimulator.framework/CoreSimulator", RTLD_NOW);
    set = orNil(^id {
      NSError *error;
      Class<PNServiceContext> contexts = NSClassFromString(@"SimServiceContext");
      id<PNServiceContext> context = [contexts
        sharedServiceContextForDeveloperDir:[xcode.path stringByAppendingPathComponent:@"Contents/Developer"] error:&error];
      id devices = [context defaultDeviceSetWithError:&error];
      if (!devices) NSLog(@"CoreSimulator gave no devices: %@", error);
      return devices;
    });
  });
  return set;
}

@implementation PNSimulatorScreen {
  id<PNScreen> _screen;
  NSUUID *_registration;
}

- (instancetype)initWithScreen:(id<PNScreen>)screen {
  self = [super init];
  _screen = screen;
  id<PNScreenProperties> properties = screen.screenProperties;
  _number = properties.screenID;
  _pixelSize = properties.pixelSize;
  NSString *body = orNil(^{ return properties.chromeIdentifier.pathExtension; });
  _body = body.length ? body : nil;
  _shape = orNil(^{ return properties.maskPDF; });
  return self;
}

- (PNSimulatorOrientation)orientation {
  return known([orNil(^{ return @(self->_screen.screenProperties.uiOrientation); }) unsignedIntValue]);
}

- (void)startOnQueue:(dispatch_queue_t)queue
               frame:(void (^)(IOSurfaceRef))frame
              turned:(void (^)(PNSimulatorOrientation))turned {
  _registration = [NSUUID UUID];
  __block id surface;
  orNil(^id {
    [self->_screen registerScreenCallbacksWithUUID:self->_registration
      callbackQueue:queue
      frameCallback:^{
        if (surface) frame((__bridge IOSurfaceRef)surface);
      }
      surfacesChangedCallback:^(id unmasked, id masked) {
        surface = unmasked;
        if (surface) frame((__bridge IOSurfaceRef)surface);
      }
      propertiesChangedCallback:^(id<PNScreenProperties> properties) {
        turned(known(properties.uiOrientation));
      }];
    return nil;
  });
}

- (void)stop {
  if (!_registration) return;
  orNil(^id {
    [self->_screen unregisterScreenCallbacksWithUUID:self->_registration];
    return nil;
  });
  _registration = nil;
}

@end

@implementation PNSimulator {
  id _device;
  /// Made for the first touch or press and kept: a new one takes about 200 ms to answer.
  xpc_connection_t _input;
}

+ (NSArray<PNSimulator *> *)simulatorsOfXcode:(NSURL *)xcode {
  id set = deviceSet(xcode);
  NSMutableArray *simulators = [NSMutableArray array];
  for (id device in orNil(^{ return [[set valueForKey:@"devicesByUDID"] allValues]; })) {
    PNSimulator *simulator = orNil(^id {
      return [[device valueForKey:@"available"] boolValue] ? [[PNSimulator alloc] initWithDevice:device] : nil;
    });
    if (simulator) [simulators addObject:simulator];
  }
  return simulators;
}

+ (void)followSimulatorsOfXcode:(NSURL *)xcode queue:(dispatch_queue_t)queue changed:(void (^)(void))changed {
  id<PNDeviceSet> set = deviceSet(xcode);
  orNil(^id {
    [set registerNotificationHandlerOnQueue:queue handler:^(NSDictionary *notification) { changed(); }];
    return nil;
  });
}

- (instancetype)initWithDevice:(id)device {
  self = [super init];
  _device = device;
  _identifier = [device valueForKey:@"UDID"];
  _name = [device valueForKey:@"name"];
  _system = [device valueForKeyPath:@"runtime.name"];
  _isBooted = [[device valueForKey:@"stateString"] isEqual:@"Booted"];
  _wasUsed = orNil(^{ return [device valueForKey:@"lastUsedAt"]; }) != nil;
  return self;
}

- (NSArray<PNSimulatorScreen *> *)screens {
  return orNil(^id {
    id<PNScreenAdapter> adapter;
    for (id<PNPort> port in [(id<PNPort>)[self->_device valueForKey:@"io"] ioPorts]) {
      if ([[port descriptor] conformsToProtocol:NSProtocolFromString(@"SimScreenAdapter")]) adapter = [port descriptor];
    }
    if (!adapter) return nil;
    __block NSArray *listed;
    dispatch_semaphore_t answered = dispatch_semaphore_create(0);
    [adapter enumerateScreensWithCompletionQueue:dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0)
                               completionHandler:^(NSArray *screens, NSError *error) {
      listed = screens;
      dispatch_semaphore_signal(answered);
    }];
    // One shutting down may never answer.
    dispatch_semaphore_wait(answered, dispatch_time(DISPATCH_TIME_NOW, 3 * NSEC_PER_SEC));
    NSMutableArray *own = [NSMutableArray array];
    for (id<PNScreen> screen in listed) {
      if (screen.screenProperties.screenType == 0) [own addObject:[[PNSimulatorScreen alloc] initWithScreen:screen]];
    }
    return own;
  }) ?: @[];
}

- (BOOL)turnTo:(PNSimulatorOrientation)orientation {
  return [orNil(^id {
    NSError *error;
    mach_port_t port = [(id<PNDevice>)self->_device lookup:@"PurpleWorkspacePort" error:&error];
    if (!port) {
      NSLog(@"The simulator can't be turned: %@", error);
      return @NO;
    }
    // What the simulator's own windows send: a GraphicsServices event for a device orientation, which counts the two
    // sideways ones the other way round from the picture's.
    uint32_t turned = orientation == PNSimulatorOrientationTopAtRight ? 3
      : orientation == PNSimulatorOrientationTopAtLeft ? 4 : orientation;
    char bytes[108] = {0};
    mach_msg_header_t *header = (mach_msg_header_t *)bytes;
    header->msgh_bits = MACH_MSGH_BITS(MACH_MSG_TYPE_COPY_SEND, 0);
    header->msgh_size = sizeof(bytes);
    header->msgh_remote_port = port;
    header->msgh_id = 0x7B;
    *(uint32_t *)(bytes + 0x18) = 50 | 0x20000;
    *(uint32_t *)(bytes + 0x48) = sizeof(turned);
    *(uint32_t *)(bytes + 0x4C) = turned;
    kern_return_t sent = mach_msg(header, MACH_SEND_MSG | MACH_SEND_TIMEOUT, sizeof(bytes), 0, 0, 1000, 0);
    if (sent != KERN_SUCCESS) NSLog(@"The simulator wasn't turned: %s", mach_error_string(sent));
    return @(sent == KERN_SUCCESS);
  }) boolValue];
}

/// Where touches and buttons are sent, nil while the device has no place for them.
- (xpc_connection_t)input {
  if (!xpc_endpoint_create_mach_port_4sim || !xpc_connection_enable_sim2host_4sim) return nil;
  // Touches and buttons come on queues of their own.
  @synchronized(self) {
    if (_input) return _input;
    mach_port_t port = [orNil(^id {
      NSError *error;
      mach_port_t found = [(id<PNDevice>)self->_device lookup:@(inputService) error:&error];
      if (!found) NSLog(@"The simulator takes no input: %@", error);
      return @(found);
    }) unsignedIntValue];
    if (!port) return nil;
    _input = xpc_connection_create_from_endpoint(xpc_endpoint_create_mach_port_4sim(port, 0, 0));
    xpc_connection_enable_sim2host_4sim(_input);
    // An interrupted connection is made again by the next message.
    xpc_connection_set_event_handler(_input, ^(xpc_object_t event) {});
    xpc_connection_resume(_input);
    return _input;
  }
}

- (void)touch:(PNSimulatorTouch)touch
              at:(CGPoint)point
          second:(const CGPoint *)second
        fromEdge:(PNSimulatorEdge)edge
        onScreen:(uint32_t)number {
  xpc_connection_t input = [self input];
  if (!input) return;
  xpc_object_t event = xpc_dictionary_create(NULL, NULL, 0);
  xpc_dictionary_set_value(event, "pointOne", inputPoint(point));
  if (second) xpc_dictionary_set_value(event, "pointTwo", inputPoint(*second));
  xpc_dictionary_set_uint64(event, "eventType", touch);
  xpc_dictionary_set_uint64(event, "edge", edge);
  // The first screen goes by 0 here: a device with one screen ignores touches on 1.
  xpc_dictionary_set_uint64(event, "target", number == 1 ? 0 : number);
  xpc_connection_send_message(input, inputMessage("IndigoDigitizerEvent", event));
}

/// Moves one of the controls Xcode's window has for a device that folds, by the names it sends.
- (BOOL)move:(NSString *)control type:(NSString *)type to:(id)value {
  xpc_connection_t input = [self input];
  if (!input) return NO;
  NSData *data = CFBridgingRelease(IOCFSerialize((__bridge CFTypeRef)@{
    @"provider": @"com.apple.Virtualization.VirtualMachines", @"source": control, @"type": type, @"value": value,
  }, kIOCFSerializeToBinary));
  xpc_object_t event = xpc_dictionary_create(NULL, NULL, 0);
  xpc_dictionary_set_uint64(event, "usagePage", 0xFF61);
  xpc_dictionary_set_uint64(event, "usage", 0x5B);
  xpc_dictionary_set_uint64(event, "version", 0);
  xpc_dictionary_set_data(event, "data", data.bytes, data.length);
  xpc_connection_send_message(input, inputMessage("IndigoVendorDefinedEvent", event));
  return YES;
}

- (BOOL)foldTo:(double)angle {
  return [self move:@"hinge-slider-control" type:@"range" to:@(angle)];
}

- (BOOL)holdSideways:(BOOL)sideways {
  return [self move:@"orientation-picker-control" type:@"enum" to:sideways ? @"landscape-left" : @"portrait"];
}

- (BOOL)press:(PNSimulatorButton)button times:(NSInteger)times {
  // By page and usage in the USB HID tables.
  uint64_t page = button == PNSimulatorButtonAction ? 0x0B : 0x0C;
  uint64_t usage = button == PNSimulatorButtonHome ? 0x40 : button == PNSimulatorButtonSide ? 0x30
    : button == PNSimulatorButtonVolumeUp ? 0xE9 : button == PNSimulatorButtonVolumeDown ? 0xEA : 0x2D;
  // The action button only acts once it is held.
  int64_t held = button == PNSimulatorButtonAction ? 1200 : 60;
  xpc_connection_t input = [self input];
  if (!input) return NO;
  for (int64_t step = 0; step < times * 2; step++) {
    xpc_object_t press = xpc_dictionary_create(NULL, NULL, 0);
    xpc_dictionary_set_uint64(press, "usagePage", page);
    xpc_dictionary_set_uint64(press, "usageCode", usage);
    xpc_dictionary_set_uint64(press, "state", step % 2 ? 2 : 1);
    xpc_object_t message = inputMessage("IndigoButtonEvent", press);
    int64_t after = step / 2 * (held + 100) + step % 2 * held;
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, after * NSEC_PER_MSEC), dispatch_get_global_queue(QOS_CLASS_USER_INTERACTIVE, 0), ^{
      xpc_connection_send_message(input, message);
    });
  }
  return YES;
}

- (void)dealloc {
  xpc_connection_t input = _input;
  if (!input) return;
  // A button may still be down, and cancelling drops what isn't sent yet.
  dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC), dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), ^{
    xpc_connection_cancel(input);
  });
}

- (BOOL)post:(NSString *)name {
  return did(name, ^(NSError **error) {
    return [(id<PNDevice>)self->_device postDarwinNotification:name error:error];
  });
}

- (BOOL)post:(NSString *)name state:(uint64_t)state {
  return did(name, ^(NSError **error) {
    return [(id<PNDevice>)self->_device darwinNotificationSetState:state name:name error:error];
  }) && [self post:name];
}

- (uint64_t)stateOf:(NSString *)name {
  return [orNil(^id {
    uint64_t state = 0;
    [(id<PNDevice>)self->_device darwinNotificationGetState:&state name:name error:NULL];
    return @(state);
  }) unsignedLongLongValue];
}

- (BOOL)warnOfMemory {
  return did(@"a memory warning", ^(NSError **error) {
    return [(id<PNDevice>)self->_device simulateMemoryWarningWithError:error];
  });
}

- (BOOL)isDark {
  return [orNil(^{ return @([(id<PNDevice>)self->_device currentUIInterfaceStyle]); }) integerValue] == 2;
}

- (BOOL)setDark:(BOOL)dark {
  return did(@"an appearance", ^(NSError **error) {
    return [(id<PNDevice>)self->_device setUIInterfaceStyle:dark ? 2 : 1 error:error];
  });
}

- (NSInteger)textSize {
  NSInteger size = [orNil(^{ return @([(id<PNDevice>)self->_device currentContentSizeCategory]); }) integerValue];
  return size >= 1 && size <= 12 ? size : 0;
}

- (BOOL)setTextSize:(NSInteger)size {
  return did(@"a text size", ^(NSError **error) {
    return [(id<PNDevice>)self->_device setContentSizeCategory:size error:error];
  });
}

- (NSURL *)sensorBar {
  return orNil(^{ return [self->_device valueForKeyPath:@"deviceType.sensorBarImageURL"]; });
}

- (double)scale {
  return [orNil(^{ return [self->_device valueForKeyPath:@"deviceType.mainScreenScale"]; }) doubleValue];
}

@end
