//! The porthole onto Xcode's simulators, which a client draws in place of Device Hub (`Host/Protocol/v1.md`,
//! section 5.4). Its messages are CBOR in the control messages' own form. A change to any type here raises the revision
//! in `simulators_porthole` and leaves the rest of the protocol as it is.

use serde::{Deserialize, Serialize};

use super::{Failure, PortholeInfo, cbor};

/// The porthole as this build speaks it: a host with simulators lists it in `hello`, and a client opens it on a host
/// that lists the very same.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn simulators_porthole() -> PortholeInfo {
    PortholeInfo { id: "simulators".into(), revision: 1 }
}

/// What a client asks of the simulators.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(deny_unknown_fields)]
pub enum SimulatorsRequest {
    /// Lists them, answered with `listed`, now and whenever the list changes while the session runs.
    List {},
    /// Does `control` to the simulator `udid`, which needs no window on the host; only the operating session's is heard.
    /// Answered with `failed` when it can't be done.
    Control { udid: String, control: SimulatorControl },
}

/// What the host tells of them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(deny_unknown_fields)]
pub enum SimulatorsResponse {
    /// The simulators, booted ones first, and the one whose screen this session's stream shows (its UDID), absent while
    /// the stream shows the display. Follows whenever either changes.
    // Not `List`, which would hide Kotlin's own `List` within the bindings.
    Listed {
        simulators: Vec<SimulatorInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shown: Option<String>,
    },
    /// A `control` could not be done.
    Failed { failure: Failure },
    /// A screenshot or recording was saved in the host's Downloads, as `file`.
    Saved { file: String },
    /// The body of the simulator whose screen the stream shows: a PNG to lay over the picture, clear where the screen
    /// shows through, turned the way the picture is. Goes on the blob channel.
    Body {
        udid: String,
        screen: FramedScreen,
        #[serde(with = "cbor::bytes")]
        png: Vec<u8>,
    },
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl SimulatorsRequest {
    pub fn encode(&self) -> Vec<u8> {
        cbor::to_vec(self).expect("a message the profile holds")
    }
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl SimulatorsResponse {
    pub fn encode(&self) -> Vec<u8> {
        cbor::to_vec(self).expect("a message the profile holds")
    }
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn decode_simulators_request(message: Vec<u8>) -> Option<SimulatorsRequest> {
    cbor::from_slice(&message).ok()
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn decode_simulators_response(message: Vec<u8>) -> Option<SimulatorsResponse> {
    cbor::from_slice(&message).ok()
}

/// A simulator on the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct SimulatorInfo {
    pub udid: String,
    pub name: String,
    /// The system and its version, such as "iOS 27.2".
    pub system: String,
    /// It runs, so a stream can show its screen.
    pub is_booted: bool,
    /// Which of the controls that switch something have it on now: `record`, `appearance`, `biometrics` and
    /// `slowAnimations`, and for a device that folds, while a stream shows it, the one of the three poses it is in.
    /// Empty while it isn't booted.
    pub on: Vec<SimulatorControl>,
}

/// What `SimulatorsRequest.control` does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum SimulatorControl {
    /// Starts the device, without opening a window for it.
    Boot,
    /// Goes to the device's Home Screen.
    Home,
    /// Turns the device on its side, or upright again.
    Rotate,
    /// Saves a picture of the screen in the host's Downloads, answered with `saved`.
    Screenshot,
    /// Starts recording the screen, or ends the recording and saves it in the host's Downloads, answered with
    /// `saved`.
    Record,
    /// Opens the app switcher.
    AppSwitcher,
    /// Presses the side button: the device sleeps and locks, or wakes.
    Lock,
    VolumeUp,
    VolumeDown,
    /// Holds the action button as long as it takes to do what it is set to.
    ActionButton,
    Shake,
    /// Switches between the light appearance and the dark one, which counts as on.
    Appearance,
    /// Makes the system's text one step larger, up to the largest accessibility size.
    TextLarger,
    /// Makes it one step smaller.
    TextSmaller,
    /// Enrols a face or a finger, or forgets it.
    Biometrics,
    /// Answers an app that asks for the face or the finger with the one enrolled.
    BiometricMatch,
    /// Answers it with another one.
    BiometricMismatch,
    /// Tells the apps that memory runs short.
    MemoryWarning,
    /// Slows the system's animations down, or lets them run as usual again.
    SlowAnimations,
    ShutDown,
    /// Closes a device that folds: its outer screen lights up, and the stream shows that one.
    FoldClosed,
    /// Leaves it half open, on the inner screen.
    FoldHalf,
    /// Opens it flat, on the inner screen.
    FoldOpen,
}

/// Where the stream's picture goes under a `SimulatorsResponse.body`, in the PNG's pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(deny_unknown_fields)]
pub struct FramedScreen {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
    /// The radius to round each corner of the picture by, which would otherwise stick out of a body rounder than it;
    /// 0 where the body covers the corner.
    pub top_left: u16,
    pub top_right: u16,
    pub bottom_right: u16,
    pub bottom_left: u16,
}
