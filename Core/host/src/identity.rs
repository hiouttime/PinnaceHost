use std::sync::Arc;

use pinnace_core::identity::Identity;
use serde::{Deserialize, Serialize};

use crate::Vault;

const FILE: &str = "identity";

#[derive(Serialize, Deserialize)]
struct Saved {
    certificate: String,
    private_key: String,
}

/// The host's device key (section 1), made once and kept in `vault`. One that won't parse is replaced: the host then
/// has a new key, and its devices pair with it again.
pub fn load_identity(vault: &dyn Vault) -> anyhow::Result<Arc<Identity>> {
    if let Some(bytes) = vault.read(FILE) {
        let restored = serde_json::from_slice::<Saved>(&bytes).ok().and_then(|saved| {
            Identity::from_der(hex::decode(saved.certificate).ok()?, hex::decode(saved.private_key).ok()?).ok()
        });
        match restored {
            Some(identity) => return Ok(Arc::new(identity)),
            None => log::error!("The saved device key can't be read; making a new one"),
        }
    }
    let identity = Arc::new(Identity::generate()?);
    let saved = Saved { certificate: hex::encode(identity.certificate()), private_key: hex::encode(identity.private_key_der()) };
    vault.write(FILE, &serde_json::to_vec(&saved)?)?;
    log::info!("Made the device key {}", identity.key());
    Ok(identity)
}
