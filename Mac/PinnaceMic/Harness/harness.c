// Loads a built PinnaceMic.driver the way coreaudiod does, through CFPlugIn, and drives it without installing it: its
// objects and properties, StartIO and StopIO with their notifications, and a 1 kHz sine fed into the Feed and read back
// out of the Microphone. Run by Mac/scripts/check-mic-driver.sh.

#include <CoreAudio/AudioHardware.h>
#include <CoreAudio/AudioServerPlugIn.h>
#include <math.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdio.h>
#include <unistd.h>

enum { kFrames = 512 };

static const AudioStreamBasicDescription kFormat = {
    .mSampleRate = 48000,
    .mFormatID = kAudioFormatLinearPCM,
    .mFormatFlags = kAudioFormatFlagsNativeFloatPacked,
    .mBytesPerPacket = 4,
    .mFramesPerPacket = 1,
    .mBytesPerFrame = 4,
    .mChannelsPerFrame = 1,
    .mBitsPerChannel = 32,
};

static const struct {
    const char *name, *uid;
    UInt32 isInput;
} kExpected[] = { { "Pinnace Microphone", "PinnaceMic.Microphone", 1 }, { "Pinnace Mic Feed", "PinnaceMic.Feed", 0 } };

static AudioServerPlugInDriverRef gDriver;
static int gFailures;
// PropertiesChanged calls naming IsRunningSomewhere, by object ID.
static _Atomic int gRunningSomewhereChanges[16];
static _Atomic int gConfigurationChangeRequests;

static void Check(bool ok, const char *format, ...) {
    va_list arguments;
    va_start(arguments, format);
    printf("%s  ", ok ? "PASS" : "FAIL");
    vprintf(format, arguments);
    printf("\n");
    va_end(arguments);
    gFailures += !ok;
}

static OSStatus PropertiesChanged(AudioServerPlugInHostRef host, AudioObjectID object, UInt32 count,
                                  const AudioObjectPropertyAddress *addresses) {
    for (UInt32 i = 0; i < count; i++)
        if (addresses[i].mSelector == kAudioDevicePropertyDeviceIsRunningSomewhere && object < 16)
            gRunningSomewhereChanges[object]++;
    return noErr;
}

static OSStatus CopyFromStorage(AudioServerPlugInHostRef host, CFStringRef key, CFPropertyListRef *data) {
    *data = NULL;
    return kAudioHardwareUnspecifiedError;
}

static OSStatus WriteToStorage(AudioServerPlugInHostRef host, CFStringRef key, CFPropertyListRef data) {
    return kAudioHardwareUnspecifiedError;
}

static OSStatus DeleteFromStorage(AudioServerPlugInHostRef host, CFStringRef key) {
    return kAudioHardwareUnspecifiedError;
}

static OSStatus RequestDeviceConfigurationChange(AudioServerPlugInHostRef host, AudioObjectID device, UInt64 action,
                                                 void *info) {
    gConfigurationChangeRequests++;
    return kAudioHardwareUnspecifiedError;
}

static const AudioServerPlugInHostInterface kHost = {
    PropertiesChanged, CopyFromStorage, WriteToStorage, DeleteFromStorage, RequestDeviceConfigurationChange,
};

// True when the object has the property, its size is exactly size, and its value fits in out.
static bool Get(AudioObjectID object, AudioObjectPropertySelector selector, AudioObjectPropertyScope scope, UInt32 size,
                void *out) {
    AudioObjectPropertyAddress address = { selector, scope, kAudioObjectPropertyElementMain };
    UInt32 reported = 0;
    if (!(*gDriver)->HasProperty(gDriver, object, 0, &address)) return false;
    if ((*gDriver)->GetPropertyDataSize(gDriver, object, 0, &address, 0, NULL, &reported) || reported != size)
        return false;
    return (*gDriver)->GetPropertyData(gDriver, object, 0, &address, 0, NULL, size, &reported, out) == noErr &&
           reported == size;
}

static UInt32 Number(AudioObjectID object, AudioObjectPropertySelector selector, AudioObjectPropertyScope scope) {
    UInt32 value = 0;
    return Get(object, selector, scope, sizeof value, &value) ? value : 0xDEADBEEF;
}

static bool StringIs(AudioObjectID object, AudioObjectPropertySelector selector, const char *expected) {
    CFStringRef value = NULL;
    if (!Get(object, selector, kAudioObjectPropertyScopeGlobal, sizeof value, &value)) return false;
    CFStringRef wanted = CFStringCreateWithCString(NULL, expected, kCFStringEncodingUTF8);
    bool same = CFEqual(value, wanted);
    CFRelease(wanted);
    CFRelease(value);
    return same;
}

static AudioObjectID Translate(const char *uid) {
    AudioObjectPropertyAddress address = { kAudioPlugInPropertyTranslateUIDToDevice, kAudioObjectPropertyScopeGlobal,
                                           kAudioObjectPropertyElementMain };
    CFStringRef string = CFStringCreateWithCString(NULL, uid, kCFStringEncodingUTF8);
    AudioObjectID device = 0xDEADBEEF;
    UInt32 size = 0;
    (*gDriver)->GetPropertyData(gDriver, kAudioObjectPlugInObject, 0, &address, sizeof string, &string, sizeof device,
                                &size, &device);
    CFRelease(string);
    return device;
}

// The notifications are sent from a queue, so they arrive a moment after StartIO and StopIO return.
static bool WaitForChanges(AudioObjectID device, int count) {
    for (int i = 0; i < 1000 && gRunningSomewhereChanges[device] < count; i++) usleep(1000);
    usleep(10000); // and no extra ones
    return gRunningSomewhereChanges[device] == count;
}

static OSStatus Transfer(AudioObjectID device, AudioObjectID stream, UInt32 operation, Float64 sampleTime,
                         Float32 *samples) {
    AudioServerPlugInIOCycleInfo cycle = { .mIOCycleCounter = 1, .mNominalIOBufferFrameSize = kFrames };
    cycle.mInputTime.mSampleTime = cycle.mOutputTime.mSampleTime = sampleTime;
    cycle.mInputTime.mFlags = cycle.mOutputTime.mFlags = kAudioTimeStampSampleTimeValid;
    (*gDriver)->BeginIOOperation(gDriver, device, 0, operation, kFrames, &cycle);
    OSStatus status = (*gDriver)->DoIOOperation(gDriver, device, stream, 0, operation, kFrames, &cycle, samples, NULL);
    (*gDriver)->EndIOOperation(gDriver, device, 0, operation, kFrames, &cycle);
    return status;
}

int main(int argc, char **argv) {
    if (argc != 2) {
        fprintf(stderr, "usage: %s path/to/PinnaceMic.driver\n", argv[0]);
        return 2;
    }

    CFURLRef url = CFURLCreateFromFileSystemRepresentation(NULL, (const UInt8 *)argv[1], strlen(argv[1]), true);
    CFPlugInRef plugIn = CFPlugInCreate(NULL, url);
    CFArrayRef factories = plugIn ? CFPlugInFindFactoriesForPlugInTypeInPlugIn(kAudioServerPlugInTypeUUID, plugIn) : NULL;
    Check(factories && CFArrayGetCount(factories) == 1, "Info.plist registers one factory for kAudioServerPlugInTypeUUID");
    if (!factories || CFArrayGetCount(factories) != 1) return 1;
    CFUUIDRef factory = CFArrayGetValueAtIndex(factories, 0);
    char factoryString[40] = "";
    CFStringGetCString(CFUUIDCreateString(NULL, factory), factoryString, sizeof factoryString, kCFStringEncodingUTF8);
    printf("      factory %s\n", factoryString);
    IUnknownVTbl **unknown = CFPlugInInstanceCreate(NULL, factory, kAudioServerPlugInTypeUUID);
    Check(unknown != NULL, "the factory function makes the driver");
    if (!unknown) return 1;
    HRESULT result = (*unknown)->QueryInterface(unknown, CFUUIDGetUUIDBytes(kAudioServerPlugInDriverInterfaceUUID),
                                                (LPVOID *)&gDriver);
    void *none = NULL;
    Check((*unknown)->QueryInterface(unknown, CFUUIDGetUUIDBytes(kAudioServerPlugInTypeUUID), &none) == E_NOINTERFACE &&
              none == NULL,
          "QueryInterface refuses other interfaces");
    (*unknown)->Release(unknown);
    Check(result == S_OK && gDriver, "QueryInterface gives the driver interface");
    if (!gDriver) return 1;
    Check((*gDriver)->Initialize(gDriver, &kHost) == noErr, "Initialize");

    AudioObjectID devices[2] = { 0 }, owned[2] = { 0 };
    Check(Get(kAudioObjectPlugInObject, kAudioPlugInPropertyDeviceList, kAudioObjectPropertyScopeGlobal,
              sizeof devices, devices),
          "the device list has two devices: %u, %u", devices[0], devices[1]);
    Check(Get(kAudioObjectPlugInObject, kAudioObjectPropertyOwnedObjects, kAudioObjectPropertyScopeGlobal, sizeof owned,
              owned) && !memcmp(owned, devices, sizeof owned),
          "the plug-in owns those two devices and nothing else");
    Check(Number(kAudioObjectPlugInObject, kAudioObjectPropertyClass, kAudioObjectPropertyScopeGlobal) ==
              kAudioPlugInClassID,
          "the plug-in's class");

    UInt32 clockDomains[2] = { 0 }, periods[2] = { 0 };
    AudioObjectID streams[2] = { 0 };
    for (int i = 0; i < 2; i++) {
        AudioObjectID device = devices[i];
        const char *name = kExpected[i].name;
        AudioObjectPropertyScope scope = kExpected[i].isInput ? kAudioObjectPropertyScopeInput
                                                              : kAudioObjectPropertyScopeOutput;
        AudioObjectPropertyScope otherScope = kExpected[i].isInput ? kAudioObjectPropertyScopeOutput
                                                                   : kAudioObjectPropertyScopeInput;
        Check(StringIs(device, kAudioObjectPropertyName, name), "device %u is named \"%s\"", device, name);
        Check(StringIs(device, kAudioDevicePropertyDeviceUID, kExpected[i].uid), "%s: UID %s", name, kExpected[i].uid);
        Check(StringIs(device, kAudioObjectPropertyManufacturer, "Pinnace"), "%s: manufacturer Pinnace", name);
        Check(Number(device, kAudioObjectPropertyClass, kAudioObjectPropertyScopeGlobal) == kAudioDeviceClassID,
              "%s: device class", name);
        Check(Number(device, kAudioDevicePropertyIsHidden, kAudioObjectPropertyScopeGlobal) == !kExpected[i].isInput,
              "%s: hidden %u", name, !kExpected[i].isInput);
        Check(Number(device, kAudioDevicePropertyDeviceCanBeDefaultDevice, scope) == kExpected[i].isInput,
              "%s: can be the default device %u", name, kExpected[i].isInput);
        Check(Number(device, kAudioDevicePropertyDeviceCanBeDefaultSystemDevice, scope) == 0,
              "%s: can't be the default system device", name);
        Check(Number(device, kAudioDevicePropertyTransportType, kAudioObjectPropertyScopeGlobal) ==
                  kAudioDeviceTransportTypeVirtual,
              "%s: virtual transport", name);
        Check(Number(device, kAudioDevicePropertyDeviceIsRunningSomewhere, kAudioObjectPropertyScopeGlobal) == 0,
              "%s: not running before StartIO", name);
        Float64 rate = 0;
        Check(Get(device, kAudioDevicePropertyNominalSampleRate, kAudioObjectPropertyScopeGlobal, sizeof rate, &rate) &&
                  rate == 48000,
              "%s: nominal rate 48000", name);
        clockDomains[i] = Number(device, kAudioDevicePropertyClockDomain, kAudioObjectPropertyScopeGlobal);
        periods[i] = Number(device, kAudioDevicePropertyZeroTimeStampPeriod, kAudioObjectPropertyScopeGlobal);
        Check(Get(device, kAudioObjectPropertyControlList, kAudioObjectPropertyScopeGlobal, 0, NULL),
              "%s: no controls", name);
        Check(Number(device, kAudioDevicePropertyLatency, scope) == 0 &&
                  Number(device, kAudioDevicePropertySafetyOffset, scope) == 0,
              "%s: no latency or safety offset", name);

        Check(Get(device, kAudioDevicePropertyStreams, kAudioObjectPropertyScopeGlobal, sizeof streams[i], &streams[i]) &&
                  Get(device, kAudioDevicePropertyStreams, scope, sizeof streams[i], &streams[i]) &&
                  Get(device, kAudioDevicePropertyStreams, otherScope, 0, NULL),
              "%s: one stream, %u, in its own scope only", name, streams[i]);
        AudioObjectID stream = streams[i];
        Check(Number(stream, kAudioObjectPropertyOwner, kAudioObjectPropertyScopeGlobal) == device,
              "%s: the stream's owner is the device", name);
        Check(Number(stream, kAudioStreamPropertyDirection, kAudioObjectPropertyScopeGlobal) == kExpected[i].isInput,
              "%s: stream direction %u (%s)", name, kExpected[i].isInput, kExpected[i].isInput ? "input" : "output");
        AudioStreamBasicDescription virtual = { 0 }, physical = { 0 };
        Check(Get(stream, kAudioStreamPropertyVirtualFormat, kAudioObjectPropertyScopeGlobal, sizeof virtual, &virtual) &&
                  !memcmp(&virtual, &kFormat, sizeof kFormat) &&
                  Get(stream, kAudioStreamPropertyPhysicalFormat, kAudioObjectPropertyScopeGlobal, sizeof physical,
                      &physical) &&
                  !memcmp(&physical, &kFormat, sizeof kFormat),
              "%s: virtual and physical format 48 kHz, mono, packed native Float32", name);
        AudioStreamRangedDescription available[2] = { 0 };
        Check(Get(stream, kAudioStreamPropertyAvailableVirtualFormats, kAudioObjectPropertyScopeGlobal,
                  sizeof available[0], &available[0]) &&
                  Get(stream, kAudioStreamPropertyAvailablePhysicalFormats, kAudioObjectPropertyScopeGlobal,
                      sizeof available[1], &available[1]) &&
                  !memcmp(&available[0].mFormat, &kFormat, sizeof kFormat) &&
                  !memcmp(&available[1].mFormat, &kFormat, sizeof kFormat) &&
                  available[0].mSampleRateRange.mMinimum == 48000 && available[0].mSampleRateRange.mMaximum == 48000,
              "%s: that format is the only one available", name);
    }
    Check(StringIs(devices[0], kAudioDevicePropertyModelUID, "PinnaceMic.Model"), "the Microphone's model UID");
    UInt32 size = 0;
    AudioObjectPropertyAddress name = { kAudioObjectPropertyName, kAudioObjectPropertyScopeGlobal,
                                        kAudioObjectPropertyElementMain };
    Check((*gDriver)->GetPropertyDataSize(gDriver, 99, 0, &name, 0, NULL, &size) == kAudioHardwareBadObjectError,
          "an object the driver doesn't have is refused");
    Check(clockDomains[0] != 0 && clockDomains[0] != 0xDEADBEEF && clockDomains[0] == clockDomains[1],
          "both devices are in clock domain 0x%08x", clockDomains[0]);
    Check(periods[0] == 16384 && periods[1] == 16384, "both devices' zero time stamp period is 16384");

    AudioObjectID microphone = devices[0], feed = devices[1];
    Check(Translate("PinnaceMic.Microphone") == microphone && Translate("PinnaceMic.Feed") == feed &&
              Translate("PinnaceMic.Nothing") == kAudioObjectUnknown,
          "TranslateUIDToDevice");

    Check((*gDriver)->StartIO(gDriver, microphone, 1) == noErr && (*gDriver)->StartIO(gDriver, feed, 2) == noErr,
          "StartIO on both devices");
    Check(WaitForChanges(microphone, 1), "PropertiesChanged told of the Microphone's IsRunningSomewhere once");
    Check(Number(microphone, kAudioDevicePropertyDeviceIsRunningSomewhere, kAudioObjectPropertyScopeGlobal) == 1 &&
              Number(microphone, kAudioDevicePropertyDeviceIsRunning, kAudioObjectPropertyScopeGlobal) == 1,
          "the Microphone is running somewhere");
    Check((*gDriver)->StartIO(gDriver, microphone, 3) == noErr && WaitForChanges(microphone, 1),
          "a second client starting the Microphone sends no notification");
    Float64 sampleTimes[2];
    UInt64 hostTimes[2], seed;
    for (int i = 0; i < 2; i++) (*gDriver)->GetZeroTimeStamp(gDriver, devices[i], 0, &sampleTimes[i], &hostTimes[i], &seed);
    Check(sampleTimes[0] == sampleTimes[1] && hostTimes[0] == hostTimes[1],
          "both devices give the same zero time stamp (sample %.0f, host %llu)", sampleTimes[0], hostTimes[0]);

    Boolean willDo = false, inPlace = false;
    (*gDriver)->WillDoIOOperation(gDriver, microphone, 0, kAudioServerPlugInIOOperationReadInput, &willDo, &inPlace);
    Check(willDo && inPlace, "the Microphone does ReadInput in place");
    (*gDriver)->WillDoIOOperation(gDriver, feed, 0, kAudioServerPlugInIOOperationWriteMix, &willDo, &inPlace);
    Check(willDo && inPlace, "the Feed does WriteMix in place");

    // One time well inside the ring, one across its end, and one before the anchor.
    const Float64 times[] = { 1000, 3 * 48000 - 200, -100 };
    for (int t = 0; t < 3; t++) {
        Float32 sine[kFrames], fed[kFrames], heard[kFrames], zeros[kFrames] = { 0 };
        for (int i = 0; i < kFrames; i++) sine[i] = 0.5f * sinf(2 * (float)M_PI * 1000 * (float)(i + t * kFrames) / 48000);
        memcpy(fed, sine, sizeof sine);
        Check(Transfer(feed, streams[1], kAudioServerPlugInIOOperationWriteMix, times[t], fed) == noErr,
              "WriteMix of a 1 kHz sine to the Feed at sample time %.0f", times[t]);
        memset(heard, 0xFF, sizeof heard);
        Check(Transfer(microphone, streams[0], kAudioServerPlugInIOOperationReadInput, times[t], heard) == noErr &&
                  !memcmp(heard, sine, sizeof sine),
              "ReadInput from the Microphone at %.0f gives the same samples", times[t]);
        Transfer(microphone, streams[0], kAudioServerPlugInIOOperationReadInput, times[t], heard);
        Check(!memcmp(heard, zeros, sizeof zeros), "reading %.0f again gives silence", times[t]);
    }

    Check((*gDriver)->StopIO(gDriver, microphone, 3) == noErr && WaitForChanges(microphone, 1) &&
              Number(microphone, kAudioDevicePropertyDeviceIsRunningSomewhere, kAudioObjectPropertyScopeGlobal) == 1,
          "the Microphone keeps running while one client still does IO");
    Check((*gDriver)->StopIO(gDriver, feed, 2) == noErr && (*gDriver)->StopIO(gDriver, microphone, 1) == noErr,
          "StopIO on both devices");
    Check(WaitForChanges(microphone, 2), "PropertiesChanged told of the Microphone's IsRunningSomewhere again");
    Check(WaitForChanges(feed, 2), "and of the Feed's, once when it started and once when it stopped");
    Check(Number(microphone, kAudioDevicePropertyDeviceIsRunningSomewhere, kAudioObjectPropertyScopeGlobal) == 0 &&
              Number(microphone, kAudioDevicePropertyDeviceIsRunning, kAudioObjectPropertyScopeGlobal) == 0,
          "the Microphone isn't running anywhere");
    Check((*gDriver)->StopIO(gDriver, microphone, 1) == kAudioHardwareNotRunningError,
          "StopIO on a stopped device fails");
    Check(gConfigurationChangeRequests == 0, "the driver never asked for a configuration change");

    printf(gFailures ? "\n%d checks failed\n" : "\nall checks passed\n", gFailures);
    return gFailures ? 1 : 0;
}
