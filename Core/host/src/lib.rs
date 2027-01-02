//! What every host does alike, so a device meets the same host on each: which devices are trusted and how a new one
//! pairs, one connection from its first byte to its end (`session`), who operates the host while others watch
//! (`Viewers`), the limits on connections not let in yet, when the host's own screens are covered, the sound's packets,
//! the coding agents, and the remote access over Tailscale and Cloudflare (section 11). A platform brings what differs:
//! what it shows and does (`Host`, `Session`), where its files are kept (`Vault`), how its password is checked
//! (`LoginPassword`), and what it is called and where it is on its network (`Surroundings`).

mod admission;
pub mod agents;
mod audio;
mod connections;
mod cover;
mod files;
mod identity;
mod remote;
mod reply;
mod server;
mod session;
mod trust;
mod viewers;

pub use admission::{ADMISSION_TIMEOUT, Admission, CLOSING_TIMEOUT, Step, request_name};
pub use audio::{CHANNELS, Packets, RATE};
pub use connections::{Connected, Connections};
pub use cover::{Cover, cover};
pub use files::{Downloads, Files, new_folder};
pub use identity::load_identity;
pub use remote::{CloudflareAccess, Surroundings, TailnetAccess, TailnetPhase};
pub use reply::{Reply, missing_icons};
pub use server::{listen, serve};
pub use session::{Bridge, Common, Host, Link, Media, Session, Start, Tell, Told};
pub use trust::{Approved, Service, Trust, Vault};
pub use viewers::{Viewer, Viewers};
