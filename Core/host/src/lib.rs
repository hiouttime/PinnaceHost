//! What the Rust hosts, Windows and Android, do alike, so a phone meets the same host on each: which devices are
//! trusted and how a new one pairs, walking a connection through admission up to `hello` (section 6), the limits on
//! connections not let in yet, when the host's own screens are covered, the sound's packets, and the answers to what
//! they don't serve. The Mac host does the same in Swift, in PinnaceCore's `DeviceTrust` and `RelaySession`, and in its
//! `MacDesk`. A host brings what differs: where its files are kept (`Vault`), how its password is checked
//! (`LoginPassword`), and whose password it names.

mod admission;
mod audio;
mod connections;
mod cover;
mod identity;
mod trust;
mod unserved;

pub use admission::{ADMISSION_TIMEOUT, Admission, CLOSING_TIMEOUT, Step, request_name};
pub use audio::Packets;
pub use connections::{Connected, Connections};
pub use cover::{Cover, cover};
pub use identity::load_identity;
pub use trust::{Approved, Trust, Vault};
pub use unserved::unserved;
