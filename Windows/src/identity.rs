//! This PC's device key (section 1), made once and kept sealed to this Windows user.

use std::sync::Arc;

use pinnace_ffi::Identity;
use serde::{Deserialize, Serialize};

use crate::system;

const FILE: &str = "identity";

#[derive(Serialize, Deserialize)]
struct Saved {
    certificate: String,
    private_key: String,
}

/// The saved identity, or a new one saved for next time. A saved one that won't open or parse is replaced: the PC then
/// has a new key, and its phones pair with it again.
pub fn load_or_create() -> anyhow::Result<Arc<Identity>> {
    if let Some(bytes) = system::read_sealed(FILE) {
        let restored = serde_json::from_slice::<Saved>(&bytes).ok().and_then(|saved| {
            let certificate = hex::decode(saved.certificate).ok()?;
            let private_key = hex::decode(saved.private_key).ok()?;
            Identity::from_der(certificate, private_key).ok()
        });
        match restored {
            Some(identity) => return Ok(identity),
            None => log::error!("The saved identity can't be read; making a new one"),
        }
    }
    let identity = Identity::generate()?;
    let saved = Saved { certificate: hex::encode(identity.certificate()), private_key: hex::encode(identity.private_key()) };
    system::write_sealed(FILE, &serde_json::to_vec(&saved)?)?;
    log::info!("Made this PC's device key {}", identity.key());
    Ok(identity)
}
