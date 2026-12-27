//! What the Rust hosts, Windows and Android, do alike, so a phone meets the same host on each: which devices are
//! trusted and how a new one pairs, walking a connection through admission up to `hello` (section 6), the limits on
//! connections not let in yet, when the host's own screens are covered, the sound's packets, the answers to what
//! they don't serve, and the remote access over Tailscale and Cloudflare (section 11). The Mac host does the same in
//! Swift, in PinnaceCore's `DeviceTrust` and `RelaySession`, in its `MacDesk` and in `Host/Mac/PinnaceHost/Remote`. A
//! host brings what differs: where its files are kept (`Vault`), how its password is checked (`LoginPassword`), whose
//! password it names, and what it is called and where it is on its network (`Surroundings`).

mod admission;
pub mod agents;
mod audio;
mod connections;
mod cover;
mod identity;
mod remote;
mod trust;
mod unserved;

pub use admission::{ADMISSION_TIMEOUT, Admission, CLOSING_TIMEOUT, Step, request_name};
pub use audio::{CHANNELS, Packets, RATE};
pub use connections::{Connected, Connections};
pub use cover::{Cover, cover};
pub use identity::load_identity;
pub use remote::{CloudflareAccess, Surroundings, TailnetAccess, TailnetPhase};
pub use trust::{Approved, Trust, Vault};
pub use unserved::unserved;
