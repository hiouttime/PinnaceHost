//! The connected device's camera as Windows sees it: a Media Foundation source of 1280×720 pictures, 30 a second, that
//! Windows' camera service loads as the host makes the camera (`MFCreateVirtualCamera`), and hands to every app that
//! films with it.
//!
//! The pictures come from the host over a named pipe, whole NV12 ones back to back, and go to the apps at the pace they
//! come. The pipe is open only while an app films, which is how the host knows to ask the device for its camera.
#![cfg(windows)]
#![allow(non_snake_case)]

mod common;

use std::collections::VecDeque;
use std::ffi::c_void;
use std::fs::File;
use std::io::Read;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_NOTIMPL, ERROR_SET_NOT_FOUND, S_FALSE, S_OK,
};
use windows::Win32::Media::KernelStreaming::{IKsControl, IKsControl_Impl, KSIDENTIFIER, PINNAME_VIDEO_CAPTURE};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows::core::{
    BOOL, ComObject, GUID, HRESULT, IUnknown, IUnknownImpl, Interface, PCWSTR, PWSTR, Ref, Result, implement,
};

use common::{CLASS, FPS, HEIGHT, PIPE, WIDTH, black};

const NONE: GUID = GUID::zeroed();

#[unsafe(no_mangle)]
extern "system" fn DllGetClassObject(class: *const GUID, interface: *const GUID, object: *mut *mut c_void) -> HRESULT {
    if unsafe { *class } != CLASS {
        return CLASS_E_CLASSNOTAVAILABLE;
    }
    unsafe { IClassFactory::from(Factory).query(interface, object) }
}

/// Never: a thread that reads the pipe may outlive the last object by a moment.
#[unsafe(no_mangle)]
extern "system" fn DllCanUnloadNow() -> HRESULT {
    S_FALSE
}

#[implement(IClassFactory)]
struct Factory;

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Ref<IUnknown>, interface: *const GUID, object: *mut *mut c_void) -> Result<()> {
        if outer.is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let mut attributes = None;
        unsafe {
            MFCreateAttributes(&mut attributes, 1)?;
            let attributes = attributes.expect("MFCreateAttributes gives a store");
            IMFActivate::from(Activate { attributes }).query(interface, object).ok()
        }
    }

    fn LockServer(&self, _lock: BOOL) -> Result<()> {
        Ok(())
    }
}

/// What the camera service makes the camera with, each time apps start to film: it asks for nothing else, and sets the
/// camera's attributes on it, such as its name.
#[implement(IMFActivate)]
struct Activate {
    attributes: IMFAttributes,
}

impl IMFActivate_Impl for Activate_Impl {
    fn ActivateObject(&self, interface: *const GUID, object: *mut *mut c_void) -> Result<()> {
        unsafe { IMFMediaSourceEx::from(Source::new(self.attributes.clone())?).query(interface, object).ok() }
    }

    fn ShutdownObject(&self) -> Result<()> {
        Ok(())
    }

    fn DetachObject(&self) -> Result<()> {
        Ok(())
    }
}

/// Methods of `IMFAttributes` that `attributes` answers, by its own table of functions, which takes what these are
/// given as it is.
macro_rules! asks_attributes {
    ($($name:ident($($given:ident: $kind:ty),*) $(-> $answer:ident: $answers:ty)?;)*) => {$(
        fn $name(&self, $($given: $kind),*) -> Result<($($answers)?)> {
            unsafe {
                $(let mut $answer = std::mem::zeroed::<$answers>();)?
                (self.attributes.vtable().$name)(
                    self.attributes.as_raw(),
                    $(std::mem::transmute_copy(&$given),)*
                    $(&mut $answer)?
                )
                .ok()?;
                Ok(($($answer)?))
            }
        }
    )*};
}

// The macro writes a single answer in parentheses too.
#[allow(unused_parens)]
impl IMFAttributes_Impl for Activate_Impl {
    asks_attributes! {
        GetItem(key: *const GUID, value: *mut PROPVARIANT);
        GetItemType(key: *const GUID) -> kind: MF_ATTRIBUTE_TYPE;
        CompareItem(key: *const GUID, value: *const PROPVARIANT) -> same: BOOL;
        Compare(theirs: Ref<IMFAttributes>, how: MF_ATTRIBUTES_MATCH_TYPE) -> same: BOOL;
        GetUINT32(key: *const GUID) -> value: u32;
        GetUINT64(key: *const GUID) -> value: u64;
        GetDouble(key: *const GUID) -> value: f64;
        GetGUID(key: *const GUID) -> value: GUID;
        GetStringLength(key: *const GUID) -> length: u32;
        GetString(key: *const GUID, value: PWSTR, size: u32, length: *mut u32);
        GetAllocatedString(key: *const GUID, value: *mut PWSTR, length: *mut u32);
        GetBlobSize(key: *const GUID) -> size: u32;
        GetBlob(key: *const GUID, value: *mut u8, size: u32, length: *mut u32);
        GetAllocatedBlob(key: *const GUID, value: *mut *mut u8, length: *mut u32);
        GetUnknown(key: *const GUID, interface: *const GUID, value: *mut *mut c_void);
        SetItem(key: *const GUID, value: *const PROPVARIANT);
        DeleteItem(key: *const GUID);
        DeleteAllItems();
        SetUINT32(key: *const GUID, value: u32);
        SetUINT64(key: *const GUID, value: u64);
        SetDouble(key: *const GUID, value: f64);
        SetGUID(key: *const GUID, value: *const GUID);
        SetBlob(key: *const GUID, value: *const u8, size: u32);
        SetUnknown(key: *const GUID, value: Ref<IUnknown>);
        LockStore();
        UnlockStore();
        GetCount() -> count: u32;
        GetItemByIndex(index: u32, key: *mut GUID, value: *mut PROPVARIANT);
        CopyAllItems(into: Ref<IMFAttributes>);
    }

    fn SetString(&self, key: *const GUID, value: &PCWSTR) -> Result<()> {
        unsafe { self.attributes.SetString(key, *value) }
    }
}

/// `IMFMediaEventGenerator`, by the object's `events`, which answer `MF_E_SHUTDOWN` themselves once shut down.
macro_rules! generates_events {
    ($object:ty) => {
        impl IMFMediaEventGenerator_Impl for $object {
            fn GetEvent(&self, flags: MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS) -> Result<IMFMediaEvent> {
                unsafe { self.events.GetEvent(flags.0) }
            }

            fn BeginGetEvent(&self, callback: Ref<IMFAsyncCallback>, state: Ref<IUnknown>) -> Result<()> {
                unsafe { self.events.BeginGetEvent(callback.as_ref(), state.as_ref()) }
            }

            fn EndGetEvent(&self, result: Ref<IMFAsyncResult>) -> Result<IMFMediaEvent> {
                unsafe { self.events.EndGetEvent(result.as_ref()) }
            }

            fn QueueEvent(
                &self,
                kind: u32,
                extended: *const GUID,
                status: HRESULT,
                value: *const PROPVARIANT,
            ) -> Result<()> {
                unsafe { self.events.QueueEventParamVar(kind, extended, status, value) }
            }
        }
    };
}

/// The camera, which has one stream.
#[implement(IMFMediaSourceEx, IMFGetService, IKsControl)]
struct Source {
    events: IMFMediaEventQueue,
    attributes: IMFAttributes,
    presentation: IMFPresentationDescriptor,
    stream: ComObject<Stream>,
    /// Whether the stream has been announced, which later starts only update.
    announced: AtomicBool,
}

impl Source {
    fn new(attributes: IMFAttributes) -> Result<Source> {
        let stream = ComObject::new(Stream::new()?);
        unsafe {
            let presentation = MFCreatePresentationDescriptor(Some(&[Some(stream.descriptor.clone())]))?;
            presentation.SelectStream(0)?;
            Ok(Source {
                events: MFCreateEventQueue()?,
                attributes,
                presentation,
                stream,
                announced: AtomicBool::new(false),
            })
        }
    }
}

generates_events!(Source_Impl);

impl IMFMediaSource_Impl for Source_Impl {
    fn GetCharacteristics(&self) -> Result<u32> {
        Ok(MFMEDIASOURCE_IS_LIVE.0 as u32)
    }

    fn CreatePresentationDescriptor(&self) -> Result<IMFPresentationDescriptor> {
        unsafe { self.presentation.Clone() }
    }

    fn Start(&self, _: Ref<IMFPresentationDescriptor>, _: *const GUID, _: *const PROPVARIANT) -> Result<()> {
        let announced = self.announced.swap(true, Ordering::Relaxed);
        let news = if announced { MEUpdatedStream } else { MENewStream };
        *lock(&self.stream.source) = Some(self.to_interface::<IMFMediaSourceEx>().cast()?);
        unsafe {
            self.events.QueueEventParamUnk(news.0 as u32, &NONE, S_OK, &self.stream.to_interface::<IUnknown>())?;
            self.stream.start();
            self.stream.events.QueueEventParamVar(MEStreamStarted.0 as u32, &NONE, S_OK, ptr::null())?;
            self.events.QueueEventParamVar(MESourceStarted.0 as u32, &NONE, S_OK, &MFGetSystemTime().into())
        }
    }

    fn Stop(&self) -> Result<()> {
        self.stream.stop();
        unsafe {
            self.stream.events.QueueEventParamVar(MEStreamStopped.0 as u32, &NONE, S_OK, ptr::null())?;
            self.events.QueueEventParamVar(MESourceStopped.0 as u32, &NONE, S_OK, ptr::null())
        }
    }

    fn Pause(&self) -> Result<()> {
        Err(MF_E_INVALID_STATE_TRANSITION.into())
    }

    fn Shutdown(&self) -> Result<()> {
        self.stream.stop();
        *lock(&self.stream.source) = None;
        unsafe {
            self.stream.events.Shutdown()?;
            self.events.Shutdown()
        }
    }
}

impl IMFMediaSourceEx_Impl for Source_Impl {
    fn GetSourceAttributes(&self) -> Result<IMFAttributes> {
        Ok(self.attributes.clone())
    }

    fn GetStreamAttributes(&self, _stream: u32) -> Result<IMFAttributes> {
        self.stream.descriptor.cast()
    }

    fn SetD3DManager(&self, _manager: Ref<IUnknown>) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
}

impl IMFGetService_Impl for Source_Impl {
    fn GetService(&self, _: *const GUID, _: *const GUID, _: *mut *mut c_void) -> Result<()> {
        Err(MF_E_UNSUPPORTED_SERVICE.into())
    }
}

/// The camera has no settings, such as zoom or exposure.
impl IKsControl_Impl for Source_Impl {
    fn KsProperty(&self, _: *const KSIDENTIFIER, _: u32, _: *mut c_void, _: u32, _: *mut u32) -> Result<()> {
        Err(ERROR_SET_NOT_FOUND.into())
    }

    fn KsMethod(&self, _: *const KSIDENTIFIER, _: u32, _: *mut c_void, _: u32, _: *mut u32) -> Result<()> {
        Err(ERROR_SET_NOT_FOUND.into())
    }

    fn KsEvent(&self, _: *const KSIDENTIFIER, _: u32, _: *mut c_void, _: u32, _: *mut u32) -> Result<()> {
        Err(ERROR_SET_NOT_FOUND.into())
    }
}

#[implement(IMFMediaStream2)]
struct Stream {
    events: IMFMediaEventQueue,
    descriptor: IMFStreamDescriptor,
    /// The camera this is the stream of, from its start until it is shut down.
    source: Mutex<Option<IMFMediaSource>>,
    /// While the stream runs.
    requests: Mutex<Option<Arc<Requests>>>,
}

/// The samples asked of a running stream and not given yet, by the tokens they go back with, and where they go.
struct Requests {
    tokens: Mutex<VecDeque<Option<IUnknown>>>,
    events: IMFMediaEventQueue,
}

// SAFETY: Media Foundation's objects are used from any thread, and the tokens are only handed back.
unsafe impl Send for Requests {}
unsafe impl Sync for Requests {}

impl Stream {
    fn new() -> Result<Stream> {
        let pair = |high: u32, low: u32| u64::from(high) << 32 | u64::from(low);
        unsafe {
            let format = MFCreateMediaType()?;
            format.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            format.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            format.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            format.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
            format.SetUINT32(&MF_MT_AVG_BITRATE, (WIDTH * HEIGHT * 3 / 2 * 8) as u32 * FPS)?;
            format.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
            format.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
            format.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
            format.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
            format.SetUINT64(&MF_MT_FRAME_SIZE, pair(WIDTH as u32, HEIGHT as u32))?;
            format.SetUINT64(&MF_MT_FRAME_RATE, pair(FPS, 1))?;
            format.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
            let descriptor = MFCreateStreamDescriptor(0, &[Some(format.clone())])?;
            descriptor.GetMediaTypeHandler()?.SetCurrentMediaType(&format)?;
            descriptor.SetGUID(&MF_DEVICESTREAM_STREAM_CATEGORY, &PINNAME_VIDEO_CAPTURE)?;
            descriptor.SetUINT32(&MF_DEVICESTREAM_STREAM_ID, 0)?;
            descriptor.SetUINT32(&MF_DEVICESTREAM_FRAMESERVER_SHARED, 1)?;
            descriptor.SetUINT32(&MF_DEVICESTREAM_ATTRIBUTE_FRAMESOURCE_TYPES, MFFrameSourceTypes_Color.0 as u32)?;
            Ok(Stream {
                events: MFCreateEventQueue()?,
                descriptor,
                source: Mutex::default(),
                requests: Mutex::default(),
            })
        }
    }

    fn start(&self) {
        lock(&self.requests).get_or_insert_with(|| {
            let requests = Arc::new(Requests { tokens: Mutex::default(), events: self.events.clone() });
            let running = Arc::downgrade(&requests);
            std::thread::spawn(move || give_pictures(&running));
            requests
        });
    }

    fn stop(&self) {
        *lock(&self.requests) = None;
    }
}

generates_events!(Stream_Impl);

impl IMFMediaStream_Impl for Stream_Impl {
    fn GetMediaSource(&self) -> Result<IMFMediaSource> {
        lock(&self.source).clone().ok_or(MF_E_SHUTDOWN.into())
    }

    fn GetStreamDescriptor(&self) -> Result<IMFStreamDescriptor> {
        Ok(self.descriptor.clone())
    }

    fn RequestSample(&self, token: Ref<IUnknown>) -> Result<()> {
        let requests = lock(&self.requests);
        lock(&requests.as_ref().ok_or(MF_E_INVALIDREQUEST)?.tokens).push_back(token.cloned());
        Ok(())
    }
}

impl IMFMediaStream2_Impl for Stream_Impl {
    fn SetStreamState(&self, state: MF_STREAM_STATE) -> Result<()> {
        match state {
            MF_STREAM_STATE_RUNNING => self.start(),
            MF_STREAM_STATE_STOPPED => self.stop(),
            _ => return Err(MF_E_INVALID_STATE_TRANSITION.into()),
        }
        Ok(())
    }

    fn GetStreamState(&self) -> Result<MF_STREAM_STATE> {
        let running = lock(&self.requests).is_some();
        Ok(if running { MF_STREAM_STATE_RUNNING } else { MF_STREAM_STATE_STOPPED })
    }
}

/// Answers one request with each of the host's pictures, until the stream stops, which lets go of `running`. The host
/// writes a picture at least twice a second, so this notices soon. Without the host the pictures are black.
fn give_pictures(running: &Weak<Requests>) {
    let mut pipe = File::open(PIPE);
    let mut picture = black();
    loop {
        if !pipe.as_mut().is_ok_and(|pipe| pipe.read_exact(&mut picture).is_ok()) {
            std::thread::sleep(Duration::from_millis(100));
            picture = black();
            pipe = File::open(PIPE);
        }
        let Some(requests) = running.upgrade() else { return };
        let Some(token) = lock(&requests.tokens).pop_front() else { continue };
        let Ok(sample) = sample(&picture, token) else { continue };
        // Fails only once the queue is shut down, after the stream stopped.
        let _ = unsafe { requests.events.QueueEventParamUnk(MEMediaSample.0 as u32, &NONE, S_OK, &sample) };
    }
}

fn sample(picture: &[u8], token: Option<IUnknown>) -> Result<IMFSample> {
    unsafe {
        let buffer = MFCreateMemoryBuffer(picture.len() as u32)?;
        let mut bytes = ptr::null_mut();
        buffer.Lock(&mut bytes, None, None)?;
        ptr::copy_nonoverlapping(picture.as_ptr(), bytes, picture.len());
        buffer.Unlock()?;
        buffer.SetCurrentLength(picture.len() as u32)?;
        let sample = MFCreateSample()?;
        sample.AddBuffer(&buffer)?;
        sample.SetSampleTime(MFGetSystemTime())?;
        sample.SetSampleDuration(10_000_000 / i64::from(FPS))?;
        if let Some(token) = token {
            sample.SetUnknown(&MFSampleExtension_Token, &token)?;
        }
        Ok(sample)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}
