//! The device's camera as a camera of this PC, on Windows 11: a virtual one, there while a device that can film is
//! connected. Windows' camera service loads what the virtual camera's pictures come from, a library of the host's own
//! (camera/), which the installer puts beside the program and registers, and hands them to every app that films.
//!
//! The library has them from here, over a named pipe that it opens only while an app films. The device sends H.264,
//! which this decodes and fits into the camera's one size, whichever way the device is held.

#[path = "../camera/src/common.rs"]
mod common;

use std::collections::VecDeque;
use std::fs::File;
use std::io::Write;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::Path;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use openh264::decoder::{DecodedYUV, Decoder};
use openh264::formats::YUVSource;
use pinnace_protocol::codec::{CameraWant, DisplaySize, Integer, VideoCodec};
use pinnace_protocol::video::{Step, VideoStream, annex_b};
use windows::Win32::Foundation::{ERROR_PIPE_CONNECTED, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Media::MediaFoundation::{
    IMFVirtualCamera, MFCreateVirtualCamera, MFVirtualCameraAccess_AllUsers, MFVirtualCameraLifetime_Session,
    MFVirtualCameraType_SoftwareCameraSource,
};
use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::PIPE_ACCESS_OUTBOUND;
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
};
use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RegDeleteTreeW};
use windows::core::{HSTRING, w};

use crate::source::{Hold, Source};
use crate::{hardware, install, system};
use common::{CLASS, FPS, HEIGHT, PIPE, WIDTH, black};

/// The library, as the build made it from camera/, and its name beside the program.
const LIBRARY: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/camera.dll"));
pub const LIBRARY_NAME: &str = "PinnaceHost.camera.dll";
/// Where Windows looks the library up.
static CLASS_KEY: LazyLock<String> = LazyLock::new(|| format!(r"SOFTWARE\Classes\CLSID\{{{CLASS:?}}}"));

/// How long the last picture stays when no more come, before the camera goes black.
const PATIENCE: Duration = Duration::from_millis(500);
/// Between two requests for a keyframe, at least.
const KEYFRAME_GAP: Duration = Duration::from_millis(500);

static CAMERA: LazyLock<Arc<Source<Feed>>> = LazyLock::new(|| {
    let camera = Source::start("pinnace-camera", |camera| {
        let _com = hardware::Com::new();
        camera.keep_plugged(|| {
            VirtualCamera::new().inspect_err(|error| log::error!("The camera can't be made: {error}"))
        });
    });
    let filmed = Arc::clone(&camera);
    std::thread::spawn(move || {
        if let Err(error) = serve(&filmed) {
            log::error!("The camera has no pictures to give: {error}");
        }
    });
    camera
});

/// What the device sent and isn't decoded yet.
#[derive(Default)]
pub struct Feed {
    packets: VecDeque<Vec<u8>>,
    /// Whether to ask the device for a keyframe, with its next packet.
    wants_keyframe: bool,
}

/// One session's hold on the camera.
pub type Camera = Hold<Feed>;

impl Camera {
    /// Takes the camera over: `want` hears each time this session's device is to film, and how, or to stop.
    pub fn claim(want: impl Fn(Option<CameraWant>) + Send + 'static) -> Camera {
        CAMERA.claim(move |wanted| {
            want(wanted.then(|| CameraWant {
                size: DisplaySize { width: Integer(WIDTH as i64), height: Integer(HEIGHT as i64) },
                fps: FPS,
                codecs: vec![VideoCodec::H264],
            }));
        })
    }

    /// One packet of the device's pictures. Whether the device is to send a keyframe, as those that follow can't be
    /// decoded without one.
    #[must_use]
    pub fn show(&self, packet: Vec<u8>) -> bool {
        let wants_keyframe = self.push(|feed| {
            feed.packets.push_back(packet);
            std::mem::take(&mut feed.wants_keyframe)
        });
        wants_keyframe == Some(true)
    }
}

/// The camera while apps can see it: dropping this takes it away.
struct VirtualCamera(IMFVirtualCamera);

impl VirtualCamera {
    fn new() -> windows::core::Result<Self> {
        hardware::start_media_foundation()?;
        // SAFETY: plain calls, with texts that live through them.
        unsafe {
            let camera = VirtualCamera(MFCreateVirtualCamera(
                MFVirtualCameraType_SoftwareCameraSource,
                MFVirtualCameraLifetime_Session,
                MFVirtualCameraAccess_AllUsers,
                w!("Pinnace"),
                &HSTRING::from(format!("{{{CLASS:?}}}")),
                None,
            )?);
            camera.0.Start(None)?;
            Ok(camera)
        }
    }
}

impl Drop for VirtualCamera {
    fn drop(&mut self) {
        // SAFETY: a plain call, the last one on it.
        if let Err(error) = unsafe { self.0.Shutdown() } {
            log::info!("The camera was gone already: {error}");
        }
    }
}

/// Gives the library the device's pictures whenever it has the pipe open, for as long as the host runs.
fn serve(camera: &Source<Feed>) -> windows::core::Result<()> {
    let mut pipe = open_pipe()?;
    let handle = HANDLE(pipe.as_raw_handle());
    loop {
        // SAFETY: the pipe's own handle, which lives as long as this. The library may have come before the call.
        if let Err(error) = unsafe { ConnectNamedPipe(handle, None) }
            && error.code() != ERROR_PIPE_CONNECTED.to_hresult()
        {
            return Err(error);
        }
        camera.set_used(true);
        if let Err(error) = film(camera, &mut pipe) {
            log::info!("No app films any more: {error}");
        }
        camera.set_used(false);
        // SAFETY: as above.
        unsafe { DisconnectNamedPipe(handle)? };
    }
}

/// The pipe's end here, which only the system may open and Windows' camera service, a local service, may read.
fn open_pipe() -> windows::core::Result<File> {
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: the descriptor the conversion allocates is freed once the pipe is made, whose handle is the file's alone.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            w!("D:P(A;;GA;;;SY)(A;;GR;;;LS)"),
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )?;
        let security = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            ..Default::default()
        };
        let pipe = CreateNamedPipeW(
            &HSTRING::from(PIPE),
            PIPE_ACCESS_OUTBOUND,
            PIPE_TYPE_BYTE | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            black().len() as u32,
            0,
            0,
            Some(&security),
        );
        let made = if pipe.is_invalid() { Err(windows::core::Error::from_win32()) } else { Ok(pipe) };
        LocalFree(Some(HLOCAL(descriptor.0)));
        Ok(File::from_raw_handle(made?.0))
    }
}

/// Writes a picture for each packet of the device, the last one again where a packet has none, and black ones while no
/// packets come, until the library closes the pipe: only writing tells.
fn film(camera: &Source<Feed>, pipe: &mut File) -> anyhow::Result<()> {
    let mut decoder = Decoder::new()?;
    let mut video = VideoStream::new(VideoCodec::H264);
    let mut asked = Instant::now();
    let mut picture = black();
    loop {
        pipe.write_all(&picture)?;
        let waits = |feed: &Feed| !feed.packets.is_empty();
        let packet = camera.wait(PATIENCE, |state| state.stream.as_ref().is_some_and(waits)).stream.as_mut().and_then(
            |feed| {
                if video.needs_keyframe() && asked.elapsed() >= KEYFRAME_GAP {
                    feed.wants_keyframe = true;
                    asked = Instant::now();
                }
                feed.packets.pop_front()
            },
        );
        picture = match packet {
            Some(packet) => decode(&mut video, &mut decoder, &packet).unwrap_or(picture),
            None => black(),
        };
    }
}

fn decode(video: &mut VideoStream, decoder: &mut Decoder, packet: &[u8]) -> Option<Vec<u8>> {
    let Step::Frame { header, pictures, .. } = video.accept(packet) else { return None };
    let sets = if header.keyframe { &video.parameter_sets()[..2] } else { &[] };
    match decoder.decode(&annex_b(sets.iter().map(Vec::as_slice).chain(pictures))) {
        Ok(decoded) => {
            video.mark_decoded();
            decoded.map(|decoded| fit(&decoded))
        }
        Err(error) => {
            log::debug!("An unreadable camera picture: {error}");
            video.require_keyframe();
            None
        }
    }
}

/// The device's picture in the middle of a black one of the camera's size, as large as it fits: NV12, in the colours
/// the device sent, BT.709 in video range.
fn fit(decoded: &DecodedYUV) -> Vec<u8> {
    let (width, height) = decoded.dimensions();
    let wide = width * HEIGHT > height * WIDTH;
    let (across, down) = if wide { (WIDTH, WIDTH * height / width) } else { (HEIGHT * width / height, HEIGHT) };
    // By halves, as the colours are: a colour is that of two by two pixels.
    let (across, down) = (across / 2, down / 2);
    let (left, top) = ((WIDTH / 2 - across) / 2, (HEIGHT / 2 - down) / 2);
    let (y_stride, u_stride, v_stride) = decoded.strides();
    let halves = decoded.dimensions_uv();
    let mut picture = black();
    let (luma, chroma) = picture.split_at_mut(WIDTH * HEIGHT);
    scale(decoded.y(), y_stride, (width, height), (across * 2, down * 2), |x, y, value| {
        luma[(top * 2 + y) * WIDTH + left * 2 + x] = value;
    });
    for (plane, stride, at) in [(decoded.u(), u_stride, 0), (decoded.v(), v_stride, 1)] {
        scale(plane, stride, halves, (across, down), |x, y, value| {
            chroma[(top + y) * WIDTH + (left + x) * 2 + at] = value;
        });
    }
    picture
}

/// Hands `put` each sample of `plane` brought from one size to another, between the four nearest.
fn scale(
    plane: &[u8],
    stride: usize,
    from: (usize, usize),
    to: (usize, usize),
    mut put: impl FnMut(usize, usize, u8),
) {
    // The two samples nearest to each new one along a side, and how near the second is, of 256.
    let nearest = |from: usize, to: usize| -> Vec<(usize, usize, u32)> {
        let place = |at| {
            let place = ((at as f32 + 0.5) * from as f32 / to as f32 - 0.5).max(0.0);
            (place as usize, (place as usize + 1).min(from - 1), (place.fract() * 256.0) as u32)
        };
        (0..to).map(place).collect()
    };
    let columns = nearest(from.0, to.0);
    for (y, (above, below, down)) in nearest(from.1, to.1).into_iter().enumerate() {
        let (above, below) = (&plane[above * stride..], &plane[below * stride..]);
        for (x, &(left, right, across)) in columns.iter().enumerate() {
            let along = |row: &[u8]| u32::from(row[left]) * (256 - across) + u32::from(row[right]) * across;
            put(x, y, ((along(above) * (256 - down) + along(below) * down) >> 16) as u8);
        }
    }
}

/// Whether this Windows has virtual cameras: Windows 10 has none.
pub fn is_supported() -> bool {
    let build = system::registry_text(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion", "CurrentBuildNumber");
    build.and_then(|build| build.parse().ok()) >= Some(22_000)
}

/// Whether the library is there for Windows to load, for `hello` to offer the camera.
pub fn is_installed() -> bool {
    system::registry_text(&format!(r"{}\InprocServer32", *CLASS_KEY), "").is_some()
}

/// Puts the library into the program's `folder` and registers it, where Windows has virtual cameras. Needs an
/// administrator.
pub fn install(folder: &Path) -> anyhow::Result<()> {
    if !is_supported() {
        return Ok(());
    }
    let library = folder.join(LIBRARY_NAME);
    if std::fs::read(&library).ok().as_deref() != Some(LIBRARY) {
        install::move_aside(&library)?;
        std::fs::write(&library, LIBRARY)?;
    }
    let path = library.display().to_string();
    install::write_key(&format!(r"{}\InprocServer32", *CLASS_KEY), &[("", &path), ("ThreadingModel", "Both")], &[])?;
    Ok(())
}

/// Windows finds the library no more; the file goes with the program's.
pub fn uninstall() {
    // SAFETY: a plain call. Not there is fine.
    let _ = unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, &HSTRING::from(&*CLASS_KEY)) };
}

#[cfg(test)]
mod tests {
    use openh264::encoder::Encoder;
    use openh264::formats::YUVBuffer;
    use pinnace_protocol::codec::VideoHeader;

    use super::*;

    #[test]
    fn a_picture_taken_upright_stands_in_the_middle() {
        let (width, height) = (360, 640);
        let sent = [vec![200; width * height], vec![90; width * height / 4], vec![160; width * height / 4]].concat();
        let picture = Encoder::new().unwrap().encode(&YUVBuffer::from_vec(sent, width, height)).unwrap().to_vec();
        let mut packet = VideoHeader { keyframe: true, sequence: 0, sent_at: 0 }.encode().to_vec();
        packet.extend(pinnace_protocol::video::pack(VideoCodec::H264, &picture));

        let mut video = VideoStream::new(VideoCodec::H264);
        let shown = decode(&mut video, &mut Decoder::new().unwrap(), &packet).unwrap();
        assert!(!video.needs_keyframe());
        // 404 of the camera's 1280 across, from 438 on.
        let at = |x: usize, y: usize| {
            let colour = WIDTH * HEIGHT + y / 2 * WIDTH + x / 2 * 2;
            [shown[y * WIDTH + x], shown[colour], shown[colour + 1]]
        };
        for (x, y) in [(436, 360), (842, 360)] {
            assert_eq!(at(x, y), [16, 128, 128], "{x}, {y}");
        }
        for (x, y) in [(438, 0), (640, 360), (841, 719)] {
            let near = at(x, y).iter().zip([200, 90, 160]).all(|(&is, sent)| is.abs_diff(sent) < 4);
            assert!(near, "{x}, {y}: {:?}", at(x, y));
        }
    }
}
