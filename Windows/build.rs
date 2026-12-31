//! The panel and the welcome guide (ui/*.slint), compiled to Rust with Windows' own look; their words, from the
//! string catalogs (`texts`); the library that shows the device's camera (`camera`); and the build's Cloudflare OAuth
//! client, for remote access (src/remote.rs): `PINNACE_CLOUDFLARE_CLIENT_ID` as the build runs, or else from
//! `Config/Windows/Build.env` in the repository this one sits in, as the Mac host's comes from
//! `Config/Apple/Signing.xcconfig` there. That file is private, never in Host/: a build with neither has no remote
//! access.

use std::collections::HashSet;
use std::fmt::Write;
use std::path::{Path, PathBuf};

const KEY: &str = "PINNACE_CLOUDFLARE_CLIENT_ID";

/// The columns of src/i18n.rs's `Language`, in its order.
const LANGUAGES: [&str; 6] = ["en", "zh-Hans", "zh-Hant", "ja", "ru", "tr"];

fn main() {
    slint_build::compile_with_config(
        "ui/host.slint",
        slint_build::CompilerConfiguration::new().with_style("fluent".into()),
    )
    .expect("the panel's .slint compiles");
    texts();
    camera();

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

/// `$OUT_DIR/camera.dll`, from camera/, which the program carries (src/camera.rs): with the C runtime in it, as
/// Windows' camera service loads it on PCs that may not have one. Another system than Windows, which only checks the
/// types, gets an empty one.
fn camera() {
    println!("cargo:rerun-if-changed=camera");
    // Windows 10 doesn't have this library, and the program is to start there all the same.
    println!("cargo:rustc-link-arg=/DELAYLOAD:mfsensorgroup.dll");
    println!("cargo:rustc-link-arg=delayimp.lib");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    if !cfg!(windows) {
        return std::fs::write(out.join("camera.dll"), []).expect("camera.dll writes");
    }
    let (target, folder) = (std::env::var("TARGET").unwrap(), out.join("camera"));
    let built = std::process::Command::new(std::env::var("CARGO").unwrap())
        .args(["build", "--release", "--locked", "--package", "pinnace-camera", "--target", &target, "--target-dir"])
        .arg(&folder)
        .env("CARGO_ENCODED_RUSTFLAGS", "-Ctarget-feature=+crt-static")
        .status()
        .expect("cargo runs");
    assert!(built.success(), "the camera's library builds");
    let library = folder.join(target).join("release").join("pinnace_camera.dll");
    std::fs::copy(library, out.join("camera.dll")).expect("camera.dll copies");
}

/// `$OUT_DIR/texts.rs`, the rows of src/i18n.rs's `texts!`: every string in Windows.xcstrings and in the catalogs the
/// Mac host uses, the first catalog with a key giving it, so Windows' own wording wins over the Mac's.
fn texts() {
    let mut mac: Vec<PathBuf> = std::fs::read_dir("../Mac/PinnaceHost/Localization")
        .expect("the Mac host's catalogs sit beside this one")
        .map(|entry| entry.expect("a catalog").path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "xcstrings"))
        .collect();
    mac.sort();
    let catalogs = [PathBuf::from("Windows.xcstrings")]
        .into_iter()
        .chain(mac)
        .chain([
            PathBuf::from("../Mac/PinnaceHostKit/Sources/PinnaceHostKit/Resources/HostKit.xcstrings"),
            PathBuf::from("../Apple/PinnaceProtocol/Sources/PinnaceCloudflare/Resources/Cloudflare.xcstrings"),
            PathBuf::from("../Apple/PinnaceProtocol/Sources/PinnaceProtocol/Resources/Failures.xcstrings"),
            PathBuf::from("../Apple/PinnaceProtocol/Sources/PinnaceProtocol/Resources/ServiceStatus.xcstrings"),
        ]);
    println!("cargo:rerun-if-changed=../Mac/PinnaceHost/Localization");
    let mut seen = HashSet::new();
    let mut rows = String::from("texts! {\n");
    for catalog in catalogs {
        println!("cargo:rerun-if-changed={}", catalog.display());
        let json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&catalog).expect("a catalog reads")).expect("a catalog is JSON");
        for (key, entry) in json["strings"].as_object().expect("a catalog has strings") {
            let localizations = &entry["localizations"];
            // A plural has no one string to show, and the panel says none.
            let Some(en) = localizations["en"]["stringUnit"]["value"].as_str() else { continue };
            if !seen.insert(key.clone()) {
                continue;
            }
            let cells = LANGUAGES
                .map(|language| format!("{:?}", plain(localizations[language]["stringUnit"]["value"].as_str().unwrap_or(en))));
            let variant = key[..1].to_uppercase() + &key[1..];
            writeln!(rows, "    {variant} {key:?} => [{}],", cells.join(", ")).unwrap();
        }
    }
    rows.push_str("}\n");
    std::fs::write(Path::new(&std::env::var("OUT_DIR").unwrap()).join("texts.rs"), rows).expect("texts.rs writes");
}

/// `text` as the panel shows it: what the Mac fills in (`%1$(name)@`, `%1$(count)lld`) as the `{}` `tf` fills, and no
/// Markdown bold, which the Mac's SwiftUI draws and Slint would print.
fn plain(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let name = rest[start..].find(')').expect("a placeholder is named") + start;
        let end = rest[name..].find(['@', 'd']).expect("a placeholder ends in @ or d") + name;
        out.push_str("{}");
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out.replace("**", "")
}
