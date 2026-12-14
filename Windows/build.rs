//! The panel and the welcome guide (ui/*.slint), compiled to Rust with Windows' own look; and the build's Cloudflare
//! OAuth client, for remote access (src/remote.rs): `PINNACE_CLOUDFLARE_CLIENT_ID` as the build runs, or else from
//! `Config/Windows/Build.env` in the repository this one sits in, as the Mac host's comes from
//! `Config/Apple/Signing.xcconfig` there. That file is private, never in Host/: a build with neither has no remote access.

use std::path::{Path, PathBuf};

const KEY: &str = "PINNACE_CLOUDFLARE_CLIENT_ID";

fn main() {
    slint_build::compile_with_config(
        "ui/host.slint",
        slint_build::CompilerConfiguration::new().with_style("fluent".into()),
    )
    .expect("the panel's .slint compiles");

    println!("cargo:rerun-if-env-changed={KEY}");
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Config/Windows/Build.env");
    // Watching a file that isn't there would run this on every build.
    let watched = if file.exists() { file.clone() } else { PathBuf::from("build.rs") };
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
