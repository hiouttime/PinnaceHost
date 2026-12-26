//! The build's Cloudflare OAuth client, for connections from afar (src/main.rs): `PINNACE_CLOUDFLARE_CLIENT_ID` as the build
//! runs, or else from `Config/Android/Build.env` in the repository this one sits in, as the Windows host's comes from
//! `Config/Windows/Build.env` there. That file is private, never in Host/: a build with neither offers no sign-in to
//! Cloudflare.

use std::path::Path;

const KEY: &str = "PINNACE_CLOUDFLARE_CLIENT_ID";

fn main() {
    println!("cargo:rerun-if-env-changed={KEY}");
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../Config/Android/Build.env");
    // Watching a file that isn't there would run this on every build.
    let watched = if file.exists() { file.as_path() } else { Path::new("build.rs") };
    println!("cargo:rerun-if-changed={}", watched.display());
    if std::env::var_os(KEY).is_some() {
        return;
    }
    let Ok(text) = std::fs::read_to_string(&file) else { return };
    let id = text
        .lines()
        .filter_map(|line| line.split_once('='))
        .find(|(key, _)| key.trim() == KEY)
        .map(|(_, value)| value.trim())
        .filter(|id| !id.is_empty());
    if let Some(id) = id {
        println!("cargo:rustc-env={KEY}={id}");
    }
}
