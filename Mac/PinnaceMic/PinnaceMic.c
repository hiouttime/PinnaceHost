// PinnaceMic: a CoreAudio AudioServerPlugIn that lets the iPhone be the Mac's microphone.
//
// It publishes two devices on one clock. The Host app plays the phone's decoded audio into "Pinnace Mic Feed", a
// hidden output, and apps record from "Pinnace Microphone", a visible input. Both use one ring buffer indexed by sample
// time, so what the Feed is given at sample time T comes out of the Microphone at sample time T.
//
// The driver runs inside coreaudiod's driver service, so it must never call the client HAL API. DoIOOperation and
// GetZeroTimeStamp run on real-time IO threads, so they neither lock nor allocate.

#include <CoreAudio/AudioHardware.h> // only for kAudioDevicePropertyDeviceIsRunningSomewhere
#include <CoreAudio/AudioServerPlugIn.h>
#include <dispatch/dispatch.h>
#include <mach/mach_time.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <string.h>

// Each device owns one stream, the object right after it.
enum { kPlugIn = kAudioObjectPlugInObject, kMicrophone, kMicrophoneStream, kFeed, kFeedStream };

enum {
    kSampleRate = 48000,
    kRingFrames = kSampleRate, // a second
    kZeroTimeStampPeriod = 16384,
    kClockDomain = 'pnmc',
};

// kDevices[i] is the device with object ID kMicrophone + 2 * i.
typedef struct {
    CFStringRef name, uid, modelUID;
    bool isInput;
    UInt32 terminalType;
} Device;

static const Device kDevices[] = {
    { CFSTR("Pinnace Microphone"), CFSTR("PinnaceMic.Microphone"), CFSTR("PinnaceMic.Model"), true,
      kAudioStreamTerminalTypeMicrophone },
    { CFSTR("Pinnace Mic Feed"), CFSTR("PinnaceMic.Feed"), CFSTR("PinnaceMic.FeedModel"), false,
      kAudioStreamTerminalTypeSpeaker },
};

static const AudioStreamBasicDescription kFormat = {
    .mSampleRate = kSampleRate,
    .mFormatID = kAudioFormatLinearPCM,
    .mFormatFlags = kAudioFormatFlagsNativeFloatPacked,
    .mBytesPerPacket = sizeof(Float32),
    .mFramesPerPacket = 1,
    .mBytesPerFrame = sizeof(Float32),
    .mChannelsPerFrame = 1,
    .mBitsPerChannel = 32,
};

static AudioServerPlugInHostRef gHost;
static _Atomic ULONG gRefCount = 1;
static Float64 gTicksPerFrame;
// Guards gIOCount and the writes to gAnchorHostTime.
static pthread_mutex_t gMutex = PTHREAD_MUTEX_INITIALIZER;
static UInt32 gIOCount[2]; // clients doing IO, by device
// The host time of sample time 0 on both devices' time line.
static _Atomic UInt64 gAnchorHostTime;
static Float32 gRing[kRingFrames];

typedef union {
    UInt32 number;
    Float64 rate;
    CFStringRef string;
    AudioObjectID objects[2];
    UInt32 channels[2];
    AudioValueRange range;
    AudioStreamBasicDescription format;
    AudioStreamRangedDescription rangedFormat;
    AudioChannelLayout layout;
} Value;

// Every property of every object, so HasProperty, GetPropertyDataSize and GetPropertyData can't disagree. Fills in the
// value, its size and, for lists, the size of one item (0 for anything else). Strings are constants, which need no
// retain for the caller to release. The qualifier is only needed for the value itself, not to ask about the property.
static OSStatus Property(AudioObjectID object, const AudioObjectPropertyAddress *address, UInt32 qualifierSize,
                         const void *qualifier, Value *value, UInt32 *size, UInt32 *item) {
    *size = sizeof(UInt32);
    *item = 0;
    if (object == kPlugIn) {
        switch (address->mSelector) {
        case kAudioObjectPropertyBaseClass: value->number = kAudioObjectClassID; break;
        case kAudioObjectPropertyClass: value->number = kAudioPlugInClassID; break;
        case kAudioObjectPropertyOwner: value->number = kAudioObjectUnknown; break;
        case kAudioObjectPropertyManufacturer: value->string = CFSTR("Pinnace"); *size = sizeof(CFStringRef); break;
        case kAudioPlugInPropertyResourceBundle: value->string = CFSTR(""); *size = sizeof(CFStringRef); break;
        case kAudioObjectPropertyOwnedObjects:
        case kAudioPlugInPropertyDeviceList:
            value->objects[0] = kMicrophone;
            value->objects[1] = kFeed;
            *size = sizeof(value->objects);
            *item = sizeof(AudioObjectID);
            break;
        case kAudioPlugInPropertyTranslateUIDToDevice:
            value->number = kAudioObjectUnknown;
            if (qualifierSize < sizeof(CFStringRef)) break;
            for (UInt32 i = 0; i < 2; i++)
                if (CFEqual(*(const CFStringRef *)qualifier, kDevices[i].uid)) value->number = kMicrophone + 2 * i;
            break;
        default: return kAudioHardwareUnknownPropertyError;
        }
        return noErr;
    }

    if (object < kMicrophone || object > kFeedStream) return kAudioHardwareBadObjectError;
    UInt32 index = (object - kMicrophone) / 2;
    const Device *device = &kDevices[index];
    AudioObjectID deviceID = kMicrophone + 2 * index;
    AudioObjectPropertyScope scope = device->isInput ? kAudioObjectPropertyScopeInput : kAudioObjectPropertyScopeOutput;
    if (object == deviceID) {
        switch (address->mSelector) {
        case kAudioObjectPropertyBaseClass: value->number = kAudioObjectClassID; break;
        case kAudioObjectPropertyClass: value->number = kAudioDeviceClassID; break;
        case kAudioObjectPropertyOwner: value->number = kPlugIn; break;
        case kAudioObjectPropertyName: value->string = device->name; *size = sizeof(CFStringRef); break;
        case kAudioObjectPropertyManufacturer: value->string = CFSTR("Pinnace"); *size = sizeof(CFStringRef); break;
        case kAudioDevicePropertyDeviceUID: value->string = device->uid; *size = sizeof(CFStringRef); break;
        case kAudioDevicePropertyModelUID: value->string = device->modelUID; *size = sizeof(CFStringRef); break;
        case kAudioObjectPropertyOwnedObjects:
        case kAudioDevicePropertyStreams:
            value->objects[0] = deviceID + 1;
            *size = address->mScope == kAudioObjectPropertyScopeGlobal || address->mScope == scope
                        ? sizeof(AudioObjectID)
                        : 0;
            *item = sizeof(AudioObjectID);
            break;
        case kAudioObjectPropertyControlList: *size = 0; *item = sizeof(AudioObjectID); break;
        case kAudioDevicePropertyRelatedDevices: value->objects[0] = deviceID; *item = sizeof(AudioObjectID); break;
        case kAudioDevicePropertyTransportType: value->number = kAudioDeviceTransportTypeVirtual; break;
        case kAudioDevicePropertyClockDomain: value->number = kClockDomain; break;
        case kAudioDevicePropertyDeviceIsAlive: value->number = 1; break;
        case kAudioDevicePropertyDeviceIsRunning:
        case kAudioDevicePropertyDeviceIsRunningSomewhere:
            pthread_mutex_lock(&gMutex);
            value->number = gIOCount[index] > 0;
            pthread_mutex_unlock(&gMutex);
            break;
        // Only the Microphone can be picked, as an input. The Feed is the Host app's alone, so it's hidden as well.
        case kAudioDevicePropertyDeviceCanBeDefaultDevice: value->number = device->isInput; break;
        case kAudioDevicePropertyDeviceCanBeDefaultSystemDevice: value->number = 0; break;
        case kAudioDevicePropertyIsHidden: value->number = !device->isInput; break;
        case kAudioDevicePropertyLatency:
        case kAudioDevicePropertySafetyOffset: value->number = 0; break;
        case kAudioDevicePropertyNominalSampleRate: value->rate = kSampleRate; *size = sizeof(Float64); break;
        case kAudioDevicePropertyAvailableNominalSampleRates:
            value->range = (AudioValueRange){ kSampleRate, kSampleRate };
            *size = *item = sizeof(AudioValueRange);
            break;
        case kAudioDevicePropertyZeroTimeStampPeriod: value->number = kZeroTimeStampPeriod; break;
        case kAudioDevicePropertyPreferredChannelsForStereo:
            // Mono: both sides of a stereo pair are channel 1.
            value->channels[0] = value->channels[1] = 1;
            *size = sizeof(value->channels);
            break;
        case kAudioDevicePropertyPreferredChannelLayout:
            value->layout = (AudioChannelLayout){
                .mChannelLayoutTag = kAudioChannelLayoutTag_UseChannelDescriptions,
                .mNumberChannelDescriptions = 1,
                .mChannelDescriptions = { { .mChannelLabel = kAudioChannelLabel_Mono } },
            };
            *size = sizeof(AudioChannelLayout);
            break;
        default: return kAudioHardwareUnknownPropertyError;
        }
        return noErr;
    }

    switch (address->mSelector) {
    case kAudioObjectPropertyBaseClass: value->number = kAudioObjectClassID; break;
    case kAudioObjectPropertyClass: value->number = kAudioStreamClassID; break;
    case kAudioObjectPropertyOwner: value->number = deviceID; break;
    case kAudioObjectPropertyOwnedObjects: *size = 0; *item = sizeof(AudioObjectID); break;
    case kAudioStreamPropertyIsActive: value->number = 1; break;
    case kAudioStreamPropertyDirection: value->number = device->isInput; break;
    case kAudioStreamPropertyTerminalType: value->number = device->terminalType; break;
    case kAudioStreamPropertyStartingChannel: value->number = 1; break;
    case kAudioStreamPropertyLatency: value->number = 0; break;
    case kAudioStreamPropertyVirtualFormat:
    case kAudioStreamPropertyPhysicalFormat: value->format = kFormat; *size = sizeof(kFormat); break;
    case kAudioStreamPropertyAvailableVirtualFormats:
    case kAudioStreamPropertyAvailablePhysicalFormats:
        value->rangedFormat = (AudioStreamRangedDescription){ kFormat, { kSampleRate, kSampleRate } };
        *size = *item = sizeof(AudioStreamRangedDescription);
        break;
    default: return kAudioHardwareUnknownPropertyError;
    }
    return noErr;
}

// Tells the host that a device started or stopped. The Host app watches the Microphone's IsRunningSomewhere to know
// when to ask the phone for its microphone. Sent from a queue, so the host isn't called back from inside its own
// StartIO or StopIO call.
static void RunningChanged(AudioObjectID device) {
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
        const AudioObjectPropertyAddress addresses[] = {
            { kAudioDevicePropertyDeviceIsRunning, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain },
            { kAudioDevicePropertyDeviceIsRunningSomewhere, kAudioObjectPropertyScopeGlobal,
              kAudioObjectPropertyElementMain },
        };
        gHost->PropertiesChanged(gHost, device, 2, addresses);
    });
}

static HRESULT QueryInterface(void *driver, REFIID uuid, LPVOID *outInterface) {
    CFUUIDRef requested = CFUUIDCreateFromUUIDBytes(NULL, uuid);
    bool known = CFEqual(requested, IUnknownUUID) || CFEqual(requested, kAudioServerPlugInDriverInterfaceUUID);
    CFRelease(requested);
    if (known) gRefCount++;
    *outInterface = known ? driver : NULL;
    return known ? S_OK : E_NOINTERFACE;
}

static ULONG AddRef(void *driver) { return ++gRefCount; }

// The driver is static data, so the last release frees nothing.
static ULONG Release(void *driver) { return --gRefCount; }

static OSStatus Initialize(AudioServerPlugInDriverRef driver, AudioServerPlugInHostRef host) {
    gHost = host;
    mach_timebase_info_data_t timebase;
    mach_timebase_info(&timebase);
    gTicksPerFrame = 1e9 * timebase.denom / timebase.numer / kSampleRate;
    return noErr;
}

static OSStatus CreateDevice(AudioServerPlugInDriverRef driver, CFDictionaryRef description,
                             const AudioServerPlugInClientInfo *client, AudioObjectID *outDevice) {
    return kAudioHardwareUnsupportedOperationError;
}

static OSStatus DestroyDevice(AudioServerPlugInDriverRef driver, AudioObjectID device) {
    return kAudioHardwareUnsupportedOperationError;
}

static OSStatus AddDeviceClient(AudioServerPlugInDriverRef driver, AudioObjectID device,
                                const AudioServerPlugInClientInfo *client) {
    return noErr;
}

static OSStatus RemoveDeviceClient(AudioServerPlugInDriverRef driver, AudioObjectID device,
                                   const AudioServerPlugInClientInfo *client) {
    return noErr;
}

// The devices never change, so they never ask the host for a configuration change.
static OSStatus PerformDeviceConfigurationChange(AudioServerPlugInDriverRef driver, AudioObjectID device,
                                                 UInt64 action, void *info) {
    return noErr;
}

static OSStatus AbortDeviceConfigurationChange(AudioServerPlugInDriverRef driver, AudioObjectID device, UInt64 action,
                                               void *info) {
    return noErr;
}

static Boolean HasProperty(AudioServerPlugInDriverRef driver, AudioObjectID object, pid_t client,
                           const AudioObjectPropertyAddress *address) {
    Value value;
    UInt32 size, item;
    return Property(object, address, 0, NULL, &value, &size, &item) == noErr;
}

static OSStatus IsPropertySettable(AudioServerPlugInDriverRef driver, AudioObjectID object, pid_t client,
                                   const AudioObjectPropertyAddress *address, Boolean *outIsSettable) {
    Value value;
    UInt32 size, item;
    *outIsSettable = false;
    return Property(object, address, 0, NULL, &value, &size, &item);
}

static OSStatus GetPropertyDataSize(AudioServerPlugInDriverRef driver, AudioObjectID object, pid_t client,
                                    const AudioObjectPropertyAddress *address, UInt32 qualifierSize,
                                    const void *qualifier, UInt32 *outSize) {
    Value value;
    UInt32 item;
    return Property(object, address, qualifierSize, qualifier, &value, outSize, &item);
}

static OSStatus GetPropertyData(AudioServerPlugInDriverRef driver, AudioObjectID object, pid_t client,
                                const AudioObjectPropertyAddress *address, UInt32 qualifierSize,
                                const void *qualifier, UInt32 capacity, UInt32 *outSize, void *outData) {
    Value value;
    UInt32 size, item;
    OSStatus status = Property(object, address, qualifierSize, qualifier, &value, &size, &item);
    if (status != noErr) return status;
    // A list gives as many whole items as fit; anything else has to fit whole.
    if (capacity < size && item == 0) return kAudioHardwareBadPropertySizeError;
    if (capacity < size) size = capacity / item * item;
    memcpy(outData, &value, size);
    *outSize = size;
    return noErr;
}

static OSStatus SetPropertyData(AudioServerPlugInDriverRef driver, AudioObjectID object, pid_t client,
                                const AudioObjectPropertyAddress *address, UInt32 qualifierSize,
                                const void *qualifier, UInt32 dataSize, const void *data) {
    Value value;
    UInt32 size, item;
    OSStatus status = Property(object, address, 0, NULL, &value, &size, &item);
    return status != noErr ? status : kAudioHardwareUnsupportedOperationError;
}

static OSStatus StartIO(AudioServerPlugInDriverRef driver, AudioObjectID device, UInt32 client) {
    if (device != kMicrophone && device != kFeed) return kAudioHardwareBadObjectError;
    UInt32 index = (device - kMicrophone) / 2;
    pthread_mutex_lock(&gMutex);
    // The first device to start anchors the clock. One that starts while the other runs keeps the anchor, so a sample
    // time means the same moment on both.
    if (gIOCount[0] + gIOCount[1] == 0) gAnchorHostTime = mach_absolute_time();
    // Whatever the Feed was given while no one recorded is stale by now.
    if (device == kMicrophone && gIOCount[index] == 0) memset(gRing, 0, sizeof(gRing));
    bool started = gIOCount[index]++ == 0;
    pthread_mutex_unlock(&gMutex);
    if (started) RunningChanged(device);
    return noErr;
}

static OSStatus StopIO(AudioServerPlugInDriverRef driver, AudioObjectID device, UInt32 client) {
    if (device != kMicrophone && device != kFeed) return kAudioHardwareBadObjectError;
    UInt32 index = (device - kMicrophone) / 2;
    pthread_mutex_lock(&gMutex);
    if (gIOCount[index] == 0) {
        pthread_mutex_unlock(&gMutex);
        return kAudioHardwareNotRunningError;
    }
    bool stopped = --gIOCount[index] == 0;
    pthread_mutex_unlock(&gMutex);
    if (stopped) RunningChanged(device);
    return noErr;
}

// Like NullAudio's: a zero time stamp every kZeroTimeStampPeriod frames at the nominal rate, counted from the anchor.
// Both devices share the anchor, so they share the time line.
static OSStatus GetZeroTimeStamp(AudioServerPlugInDriverRef driver, AudioObjectID device, UInt32 client,
                                 Float64 *outSampleTime, UInt64 *outHostTime, UInt64 *outSeed) {
    UInt64 anchor = gAnchorHostTime;
    Float64 ticksPerPeriod = gTicksPerFrame * kZeroTimeStampPeriod;
    UInt64 periods = (UInt64)((Float64)(mach_absolute_time() - anchor) / ticksPerPeriod);
    *outSampleTime = (Float64)(periods * kZeroTimeStampPeriod);
    *outHostTime = anchor + (UInt64)((Float64)periods * ticksPerPeriod);
    *outSeed = 1;
    return noErr;
}

static OSStatus WillDoIOOperation(AudioServerPlugInDriverRef driver, AudioObjectID device, UInt32 client,
                                  UInt32 operation, Boolean *outWillDo, Boolean *outWillDoInPlace) {
    *outWillDo = (device == kMicrophone && operation == kAudioServerPlugInIOOperationReadInput) ||
                 (device == kFeed && operation == kAudioServerPlugInIOOperationWriteMix);
    *outWillDoInPlace = true;
    return noErr;
}

static OSStatus BeginIOOperation(AudioServerPlugInDriverRef driver, AudioObjectID device, UInt32 client,
                                 UInt32 operation, UInt32 frames, const AudioServerPlugInIOCycleInfo *cycle) {
    return noErr;
}

// The Feed's mixed output goes into the ring at its output time; the Microphone's input comes out of the ring at its
// input time, which trails the output time, and is then erased, so when the Host stops feeding the Microphone goes
// silent instead of replaying the last second.
static OSStatus DoIOOperation(AudioServerPlugInDriverRef driver, AudioObjectID device, AudioObjectID stream,
                              UInt32 client, UInt32 operation, UInt32 frames, const AudioServerPlugInIOCycleInfo *cycle,
                              void *buffer, void *secondaryBuffer) {
    bool read = device == kMicrophone && operation == kAudioServerPlugInIOOperationReadInput;
    bool write = device == kFeed && operation == kAudioServerPlugInIOOperationWriteMix;
    if (!read && !write) return noErr;
    if (frames > kRingFrames) return kAudioHardwareIllegalOperationError;
    // The input time can be a little before 0 in the first cycles after the anchor.
    SInt64 position = (SInt64)(read ? cycle->mInputTime.mSampleTime : cycle->mOutputTime.mSampleTime) % kRingFrames;
    UInt32 start = (UInt32)(position < 0 ? position + kRingFrames : position);
    UInt32 head = frames < kRingFrames - start ? frames : kRingFrames - start;
    Float32 *samples = buffer;
    if (write) {
        memcpy(gRing + start, samples, head * sizeof(Float32));
        memcpy(gRing, samples + head, (frames - head) * sizeof(Float32));
        return noErr;
    }
    memcpy(samples, gRing + start, head * sizeof(Float32));
    memcpy(samples + head, gRing, (frames - head) * sizeof(Float32));
    memset(gRing + start, 0, head * sizeof(Float32));
    memset(gRing, 0, (frames - head) * sizeof(Float32));
    return noErr;
}

static OSStatus EndIOOperation(AudioServerPlugInDriverRef driver, AudioObjectID device, UInt32 client,
                               UInt32 operation, UInt32 frames, const AudioServerPlugInIOCycleInfo *cycle) {
    return noErr;
}

static AudioServerPlugInDriverInterface gInterface = {
    .QueryInterface = QueryInterface,
    .AddRef = AddRef,
    .Release = Release,
    .Initialize = Initialize,
    .CreateDevice = CreateDevice,
    .DestroyDevice = DestroyDevice,
    .AddDeviceClient = AddDeviceClient,
    .RemoveDeviceClient = RemoveDeviceClient,
    .PerformDeviceConfigurationChange = PerformDeviceConfigurationChange,
    .AbortDeviceConfigurationChange = AbortDeviceConfigurationChange,
    .HasProperty = HasProperty,
    .IsPropertySettable = IsPropertySettable,
    .GetPropertyDataSize = GetPropertyDataSize,
    .GetPropertyData = GetPropertyData,
    .SetPropertyData = SetPropertyData,
    .StartIO = StartIO,
    .StopIO = StopIO,
    .GetZeroTimeStamp = GetZeroTimeStamp,
    .WillDoIOOperation = WillDoIOOperation,
    .BeginIOOperation = BeginIOOperation,
    .DoIOOperation = DoIOOperation,
    .EndIOOperation = EndIOOperation,
};
static AudioServerPlugInDriverInterface *gInterfacePointer = &gInterface;

// The factory the Info.plist names; coreaudiod looks it up by name, so it stays exported.
__attribute__((visibility("default"))) void *PinnaceMic_Create(CFAllocatorRef allocator, CFUUIDRef type) {
    return CFEqual(type, kAudioServerPlugInTypeUUID) ? &gInterfacePointer : NULL;
}
