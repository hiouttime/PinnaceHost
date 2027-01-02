//! One session as it runs on the PC: the screen and its sound out, input in, and the desktop as the device works it.
//! The connection, admission and who may operate are the shared host's (`pinnace_host_common`).

use std::path::PathBuf;
use std::sync::Arc;

use pinnace_host_common::agents::AgentReplySink;
use pinnace_host_common::{Files, Link, Start};
use pinnace_protocol::codec::{
    AudioCodec, Blob, CaptureSource, ControlRequest, ControlResponse, DisplayMode, Failure, FileMessage, InputEvent,
    MenuRequest, MenuSource, ReceiverReport, SessionOptions, SessionRole, StageRequest, StreamOptions, UnlockTarget,
};

use crate::audio::Audio;
use crate::camera::Camera;
use crate::capture::Stage;
use crate::desk::{self, Desk};
use crate::encode::Chosen;
use crate::files::TheirDownloads;
use crate::host::Pc;
use crate::hub::Joined;
use crate::input::Injector;
use crate::microphone::Microphone;
use crate::stream::{self, Streamer};

/// What the session hears from the rest of the host.
pub enum Event {
    /// The stage is `stage` now, shown as `mode`. `resized` when its shape in points changed, which every device hears
    /// as `display`.
    Stage { stage: Stage, mode: DisplayMode, resized: bool },
    /// Text or files were copied on the PC, for the operating session's device.
    Pasteboard(String, Vec<PathBuf>),
    /// The pointer's shape as PNG, whenever the screen says it changed.
    Pointer(Vec<u8>),
}

pub struct Session {
    pc: Arc<Pc>,
    link: Link<Event>,
    stage: Stage,
    mode: DisplayMode,
    options: StreamOptions,
    video: Chosen,
    /// Whether the device decodes 4:4:4.
    full_chroma: bool,
    /// Whether the device takes Opus, the only sound this host sends: AAC-ELD has no encoder on Windows.
    opus: bool,
    /// Whether the device has a microphone to give, and this PC the controller to plug it into.
    gives_microphone: bool,
    /// Whether the device has a camera to give, and this PC the library that shows it.
    gives_camera: bool,
    operating: bool,
    streamer: Option<Streamer>,
    injector: Option<Injector>,
    audio: Option<Audio>,
    microphone: Option<Microphone>,
    camera: Option<Camera>,
    desk: Option<Desk>,
    /// What crosses the connection as files, either way.
    files: Arc<Files>,
    /// The buttons the device's pointer last held, to tell a press.
    buttons: u8,
    /// The pointer's shape as the screen last showed it, which the operating device is sent (`Blob.cursor`).
    pointer: Option<Vec<u8>>,
}

fn fps(options: &StreamOptions) -> i64 {
    options.max_fps.map_or(60, |fps| fps.0)
}

impl Session {
    pub async fn begin(
        pc: Arc<Pc>,
        link: Link<Event>,
        options: SessionOptions,
        role: SessionRole,
    ) -> Result<(Session, Start), Failure> {
        let SessionOptions { display, stream, video_codecs, audio_codecs, captures, full_chroma, .. } = options;
        let opus = audio_codecs.contains(&AudioCodec::Opus);
        if !opus && !audio_codecs.contains(&AudioCodec::AacEld) {
            return Err(Failure::UnsupportedCodecs {});
        }
        // Tries the GPU's encoders, which takes a moment.
        let chosen = tokio::task::spawn_blocking(move || crate::encode::choose_codec(&video_codecs)).await;
        let video = chosen.ok().flatten().ok_or(Failure::UnsupportedCodecs {})?;
        log::info!("Client {} gets {:?} from {}", link.id, video.codec, video.encoder);
        let rate = fps(&stream).clamp(30, 240) as u32;
        let Joined { stage, fixed, mode, controller } = Arc::clone(&pc.hub)
            .join(&link, display, video.most_pixels(), rate, role == SessionRole::Control)
            .await
            .map_err(|detail| Failure::Other { detail })?;
        let start = Start {
            display: stage.points(),
            video_codec: video.codec,
            audio_codec: if opus { AudioCodec::Opus } else { AudioCodec::AacEld },
            fixed_display: fixed,
            controller,
        };
        let files = Arc::new(Files::new(link.id, link.reply.clone(), Arc::new(TheirDownloads)));
        let session = Session {
            pc,
            link,
            stage,
            mode,
            options: stream,
            video,
            full_chroma,
            opus,
            gives_microphone: captures.contains(&CaptureSource::Microphone) && crate::microphone::is_installed(),
            gives_camera: captures.contains(&CaptureSource::Camera) && crate::camera::is_installed(),
            operating: false,
            streamer: None,
            injector: None,
            audio: None,
            microphone: None,
            camera: None,
            desk: None,
            files,
            buttons: 0,
            pointer: None,
        };
        Ok((session, start))
    }

    /// Streams the stage's pictures from now on, in place of those of the stage before.
    fn start_streaming(&mut self) {
        if let Some(streamer) = self.streamer.take() {
            streamer.stop();
        }
        self.streamer = Some(stream::start(stream::Config {
            stage: self.stage,
            codec: self.video.codec,
            software: self.video.software,
            full_chroma: self.full_chroma,
            max_bitrate: self.options.max_bitrate.0,
            max_fps: fps(&self.options),
            media: self.link.media.clone(),
            reply: self.link.reply.clone(),
            tell: self.link.tell.clone(),
        }));
    }

    fn tell_desk(&self, request: desk::Request) {
        if let Some(desk) = &self.desk {
            desk.request(request);
        }
    }

    /// `frame_spread` paces a frame's packets across frame intervals, and `fits_content` holds the bitrate back once the
    /// picture looks right; this host sends each frame as it comes, at the bitrate the network allows.
    fn set_stream(&mut self, options: StreamOptions) {
        if let Some(streamer) = &self.streamer {
            streamer.set_max_bitrate(options.max_bitrate.0);
        }
        if let Some(audio) = &self.audio {
            audio.set_on(options.audio);
        }
        let paced = fps(&options) != fps(&self.options);
        self.options = options;
        // A new frame rate needs a new encoder.
        if paced {
            self.start_streaming();
        }
    }

    /// Types the password into the lock screen; the screen unlocking is the answer, which the desktop tells. No prompt
    /// the phone is told of takes a password: UAC's asks for a yes.
    fn unlock(&self, target: UnlockTarget, password: String) {
        let reply = self.link.reply.clone();
        let user = self.pc.locked_user();
        match target {
            UnlockTarget::Prompt => reply.control(ControlResponse::AuthPrompt { prompt: None }),
            UnlockTarget::Screen if user.is_some() => {
                let (trust, key) = (Arc::clone(&self.pc.common.trust), self.link.key.clone());
                tokio::spawn(async move {
                    if let Err(reason) = trust.check_unlock(&key, password).await {
                        reply.control(ControlResponse::UnlockFailed { reason });
                    }
                });
            }
            UnlockTarget::Screen => reply.control(ControlResponse::ScreenLock { user }),
        }
    }

    /// The pointer's shape goes to the device operating: a watching one is sent it when it takes control.
    fn send_pointer(&self) {
        if let (true, Some(png)) = (self.operating, &self.pointer) {
            self.link.reply.blob(Blob::Cursor { png: png.clone() });
        }
    }
}

impl pinnace_host_common::Session for Session {
    type Event = Event;

    fn started(&mut self) {
        if self.opus {
            self.audio = Some(Audio::start(self.options.audio, self.link.media.clone()));
        }
        if self.gives_microphone {
            let tell = self.link.tell.clone();
            self.microphone = Some(Microphone::claim(move |wanted| tell.want_microphone(wanted)));
        }
        if self.gives_camera {
            let tell = self.link.tell.clone();
            self.camera = Some(Camera::claim(move |wanted| tell.want_camera(wanted)));
        }
        self.desk = Some(Desk::start(self.stage, self.mode, self.pc.signed_in_user(), &self.link));
        self.start_streaming();
    }

    fn operate(&mut self, operating: bool) {
        self.operating = operating;
        // Whatever the one before held is let go, so it isn't held under the new one's fingers.
        if let Some(injector) = self.injector.take() {
            injector.stop();
        }
        self.injector = operating.then(|| Injector::start(self.stage, Arc::clone(&self.files)));
        self.tell_desk(desk::Request::Controlling(operating));
        self.send_pointer();
    }

    fn request(&mut self, request: ControlRequest) {
        match request {
            // Every device hears the new stage; the PC's own monitor keeps its size, and the one asking hears it as it is.
            ControlRequest::ResizeDisplay(request) => {
                let rate = fps(&self.options).clamp(30, 240) as u32;
                if let Some(stage) = self.pc.hub.resize(self.link.id, request, self.video.most_pixels(), rate) {
                    self.link.reply.control(ControlResponse::Display(stage.points()));
                }
            }
            ControlRequest::RequestKeyframe {} => {
                if let Some(streamer) = &self.streamer {
                    streamer.request_keyframe();
                }
            }
            ControlRequest::SetStream(options) => self.set_stream(options),
            ControlRequest::Text(text) => {
                if let Some(injector) = &self.injector {
                    injector.text(text);
                    self.tell_desk(desk::Request::Acted);
                }
            }
            ControlRequest::CopyFiles { transfers } => {
                if let Some(injector) = &self.injector {
                    injector.copy_files(transfers);
                }
            }
            ControlRequest::Drag(request) => {
                if let Some(injector) = &self.injector {
                    injector.drag(request);
                }
            }
            ControlRequest::TakeControl {} => self.pc.hub.take_control(self.link.id),
            ControlRequest::Stage(StageRequest::OpenApp { path }) => self.tell_desk(desk::Request::OpenApp(path)),
            ControlRequest::Stage(StageRequest::ShowWindow { id }) => self.tell_desk(desk::Request::ShowWindow(id)),
            ControlRequest::Stage(StageRequest::CloseWindow { id }) => self.tell_desk(desk::Request::CloseWindow(id)),
            ControlRequest::Menu(MenuRequest::Fetch { source: MenuSource::Bar { pid, index } }) => {
                self.tell_desk(desk::Request::FetchMenu { pid, index: index.0.max(0) as usize });
            }
            // The item's path starts in its top-level menu; the desk's starts at the menu bar.
            ControlRequest::Menu(MenuRequest::Press { source: MenuSource::Bar { pid, index }, item }) => {
                let path = std::iter::once(index).chain(item).map(|index| index.0.max(0) as usize).collect();
                self.tell_desk(desk::Request::PressMenuItem { pid, path });
            }
            ControlRequest::LeaveTextInput {} => self.tell_desk(desk::Request::LeaveTextInput),
            ControlRequest::SetPasteboard { text } => {
                tokio::task::spawn_blocking(move || {
                    if !crate::clipboard::set_text(&text) {
                        log::info!("The clipboard was busy: the device's text isn't on it");
                    }
                });
            }
            ControlRequest::Unlock { target, password } => self.unlock(target, password),
            ControlRequest::ApprovePrompt {} => self.tell_desk(desk::Request::ApprovePrompt),
            request => self.link.reply.unserved(request),
        }
    }

    fn input(&mut self, event: InputEvent) {
        match event {
            InputEvent::Pointer { buttons, .. } => {
                if (buttons != 0) != (self.buttons != 0) {
                    self.tell_desk(desk::Request::Pressing(buttons != 0));
                }
                self.buttons = buttons;
            }
            InputEvent::Key { down: true, .. } => self.tell_desk(desk::Request::Acted),
            _ => {}
        }
        if let Some(injector) = &self.injector {
            injector.event(event);
        }
    }

    fn report(&mut self, report: ReceiverReport) {
        if let Some(streamer) = &self.streamer {
            streamer.report(report);
        }
    }

    fn microphone(&mut self, packet: Vec<u8>, lost: u32) {
        // Sound still on its way after a newer session took the microphone over is dropped there.
        if let Some(microphone) = &self.microphone {
            microphone.play(&packet, lost);
        }
    }

    fn camera(&mut self, packet: Vec<u8>) {
        if self.camera.as_ref().is_some_and(|camera| camera.show(packet)) {
            self.link.reply.control(ControlResponse::RequestCameraKeyframe {});
        }
    }

    fn file(&mut self, message: FileMessage) {
        self.files.receive(message);
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Stage { stage, mode, resized } => {
                if self.stage != stage {
                    self.stage = stage;
                    if let Some(injector) = self.injector.take() {
                        injector.stop();
                        self.injector = Some(Injector::start(stage, Arc::clone(&self.files)));
                    }
                    self.start_streaming();
                }
                self.tell_desk(desk::Request::Restage(stage, mode));
                if resized {
                    self.link.reply.control(ControlResponse::Display(stage.points()));
                }
            }
            Event::Pasteboard(text, files) => {
                if self.operating {
                    self.files.copy(text, files);
                }
            }
            Event::Pointer(png) => {
                if self.pointer.as_ref() != Some(&png) {
                    self.pointer = Some(png);
                    self.send_pointer();
                }
            }
        }
    }

    fn end(self, left: bool) {
        self.files.stop();
        if let Some(streamer) = self.streamer {
            streamer.stop();
        }
        if let Some(injector) = self.injector {
            injector.stop();
        }
        // The desktop puts the windows it moved back as its thread ends; the stage stays a while as the spare, unless the
        // device left on purpose.
        drop(self.desk);
        self.pc.hub.leave(self.link.id, !left);
    }
}
