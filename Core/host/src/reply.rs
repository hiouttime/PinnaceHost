//! What a host sends one connected device.

use pinnace_core::wire::{Channel, Frame};
use pinnace_protocol::codec::{
    Blob, ControlRequest, ControlResponse, Failure, FileMessage, LauncherContents, MenuRequest, MenuSource, TouchBarRequest,
};
use tokio::sync::mpsc;

use crate::agents::AgentReplySink;

/// Queues control messages and pictures to one device, in the order they are sent, ahead of its sound and video. What
/// is sent once the device has gone is dropped.
#[derive(Clone)]
pub struct Reply(mpsc::UnboundedSender<Frame>);

impl AgentReplySink for Reply {
    fn control(&self, response: ControlResponse) {
        self.send(Channel::Control, response.encode());
    }

    fn blob(&self, blob: Blob) {
        self.send(Channel::Blob, blob.encode());
    }
}

impl Reply {
    /// With the end that takes what is sent.
    pub fn channel() -> (Self, mpsc::UnboundedReceiver<Frame>) {
        let (sender, queue) = mpsc::unbounded_channel();
        (Reply(sender), queue)
    }

    /// Whether the device has gone, so nothing more needs putting together for it.
    pub fn is_gone(&self) -> bool {
        self.0.is_closed()
    }

    /// How far the host took a file the device sends.
    pub fn file(&self, message: FileMessage) {
        self.send(Channel::File, message.encode());
    }

    pub fn failed(&self, failure: Failure) {
        self.control(ControlResponse::ActionFailed { failure });
    }

    /// Answers a request this host doesn't serve, no Touch Bar and no Dock menus, so a client that asks anyway hears
    /// back instead of waiting.
    pub fn unserved(&self, request: ControlRequest) {
        match request {
            ControlRequest::TouchBar(TouchBarRequest::Fetch {}) => {
                self.control(ControlResponse::TouchBar { pid: 0, items: vec![] });
            }
            ControlRequest::TouchBar(_) => {
                self.failed(Failure::Other { detail: "this host has no Touch Bar".into() });
            }
            ControlRequest::Menu(MenuRequest::Fetch { source: source @ MenuSource::Dock { .. } }) => {
                self.control(ControlResponse::Menu { source, items: vec![], failure: Some(Failure::NotInDock {}) });
            }
            ControlRequest::Menu(MenuRequest::Press { source: MenuSource::Dock { .. }, .. }) => {
                self.failed(Failure::NotInDock {});
            }
            _ => {}
        }
    }

    fn send(&self, channel: Channel, payload: Vec<u8>) {
        match Frame::new(channel, payload) {
            Ok(frame) => drop(self.0.send(frame)),
            Err(error) => log::error!("Not sent: {error}"),
        }
    }
}

/// The apps whose icons a launcher still needs, each once and in the order it shows them: the windows' apps, the Dock,
/// the grid. The device keeps those in `cached`.
pub fn missing_icons(contents: &LauncherContents, cached: Vec<String>) -> Vec<String> {
    let mut seen: std::collections::HashSet<String> = cached.into_iter().collect();
    (contents.windows.iter().filter_map(|window| window.app_path.as_ref()))
        .chain(contents.dock.iter().map(|app| &app.path))
        .chain(contents.apps.iter().map(|app| &app.path))
        .filter(|path| seen.insert((*path).clone()))
        .cloned()
        .collect()
}
