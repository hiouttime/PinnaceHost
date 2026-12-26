//! The answers to requests a Rust host doesn't serve (yet), so a client that asks anyway hears back instead of waiting.

use pinnace_protocol::codec::{ControlRequest, ControlResponse, Failure, MenuRequest, MenuSource, TouchBarRequest};

/// The answer to `request` if this host serves none of it, else `None`: no Touch Bar and no Dock menus.
pub fn unserved(request: ControlRequest) -> Option<ControlResponse> {
    match request {
        ControlRequest::TouchBar(TouchBarRequest::Fetch {}) => {
            Some(ControlResponse::TouchBar { pid: 0, items: vec![] })
        }
        ControlRequest::TouchBar(_) => Some(ControlResponse::ActionFailed {
            failure: Failure::Other { detail: "this host has no Touch Bar".into() },
        }),
        ControlRequest::Menu(MenuRequest::Fetch { source: source @ MenuSource::Dock { .. } }) => {
            Some(ControlResponse::Menu { source, items: vec![], failure: Some(Failure::NotInDock {}) })
        }
        ControlRequest::Menu(MenuRequest::Press { source: MenuSource::Dock { .. }, .. }) => {
            Some(ControlResponse::ActionFailed { failure: Failure::NotInDock {} })
        }
        _ => None,
    }
}
