//! The answers to requests a Rust host doesn't serve (yet), so a phone that asks anyway hears back instead of waiting.

use pinnace_protocol::codec::{ControlRequest, ControlResponse, Failure, MenuSource};

/// The answer to `request` if this host serves none of it, else `None`: no Touch Bar, no Dock menus, and no agent
/// provider, which `hello` offers none of.
pub fn unserved(request: ControlRequest) -> Option<ControlResponse> {
    let unknown = |provider: &String| Failure::UnknownProvider { provider: provider.clone() };
    match request {
        ControlRequest::FetchTouchBar {} => Some(ControlResponse::TouchBar { pid: 0, items: vec![] }),
        ControlRequest::TouchBarItem { .. } => {
            Some(ControlResponse::TouchBarFailed { failure: Failure::Other { detail: "this host has no Touch Bar".into() } })
        }
        ControlRequest::FetchMenu { source: MenuSource::Dock { .. } }
        | ControlRequest::PressMenuItem { source: MenuSource::Dock { .. }, .. } => {
            Some(ControlResponse::MenuFailed { failure: Failure::NotInDock {} })
        }
        ControlRequest::FetchThreads { .. } => Some(ControlResponse::Threads { threads: vec![] }),
        ControlRequest::Thread { provider, id, .. } => {
            Some(ControlResponse::ThreadError { failure: unknown(&provider), provider, id: Some(id) })
        }
        ControlRequest::StartThread { provider, .. } | ControlRequest::FetchModels { provider } => {
            Some(ControlResponse::ThreadError { failure: unknown(&provider), provider, id: None })
        }
        _ => None,
    }
}
