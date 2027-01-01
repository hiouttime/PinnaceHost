//! The panel and the welcome guide (ui/*.slint), compiled to Rust with Windows' own look; their words, from the
//! string catalogs (`texts`); the executable's embedded icon and version info (`resources`); the library that shows
//! the device's camera (`camera`); a check for OpenH264's assembly (`assembly`); and the build's Cloudflare OAuth client,
//! for remote access (src/remote.rs): `PINNACE_CLOUDFLARE_CLIENT_ID` as the build runs, or else from
//! `Config/Windows/Build.env` in the repository this one sits in, as the Mac host's comes from
//! `Config/Apple/Signing.xcconfig` there. That file is private, never in Host/: a build with neither has no remote access.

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
    resources();
    camera();
    assembly();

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
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return std::fs::write(out.join("camera.dll"), []).expect("camera.dll writes");
    }
    let (target, folder) = (std::env::var("TARGET").unwrap(), out.join("camera"));
    let target_key = format!("CARGO_TARGET_{}_RUSTFLAGS", target.replace('-', "_").to_ascii_uppercase());
    let mut cmd = std::process::Command::new(std::env::var("CARGO").unwrap());
    cmd.args(["build", "--release", "--locked", "--package", "pinnace-camera", "--target", &target, "--target-dir"])
        .arg(&folder);
    if let Some(existing) = std::env::var("CARGO_ENCODED_RUSTFLAGS").ok().filter(|s| !s.is_empty()) {
        cmd.env("CARGO_ENCODED_RUSTFLAGS", format!("{existing}\x1f-Ctarget-feature=+crt-static"));
    } else if let Some(existing) = std::env::var(&target_key).ok().filter(|s| !s.is_empty()) {
        cmd.env(&target_key, format!("{existing} -Ctarget-feature=+crt-static"));
    } else {
        cmd.env("CARGO_ENCODED_RUSTFLAGS", "-Ctarget-feature=+crt-static");
    }
    let built = cmd.status().expect("cargo runs");
    assert!(built.success(), "the camera's library builds");
    let library = folder.join(target).join("release").join("pinnace_camera.dll");
    std::fs::copy(library, out.join("camera.dll")).expect("camera.dll copies");
}

/// OpenH264 takes two to three times as long without its assembly, which its own build leaves out without a word where
/// it finds no NASM. This build fails then, and at its end too if OpenH264 was built before NASM was there: nothing but
/// the assembly has the symbol the linker is told to include.
fn assembly() {
    for variable in ["NASM", "PATH"] {
        println!("cargo:rerun-if-env-changed={variable}");
    }
    let target = |what| std::env::var(format!("CARGO_CFG_TARGET_{what}")).unwrap_or_default();
    if target("ARCH") != "x86_64" {
        return;
    }
    let nasm = std::env::var_os("NASM").unwrap_or("nasm".into());
    let runs = std::process::Command::new(nasm).arg("-v").output().is_ok_and(|output| output.status.success());
    assert!(
        runs,
        "NASM isn't on PATH or at $NASM, and OpenH264 is far too slow without it. Install it, then run \
         `cargo clean --release -p openh264-sys2`"
    );
    if target("ENV") == "msvc" {
        println!("cargo:rustc-link-arg-bins=/INCLUDE:WelsCPUIdVerify");
    }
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

/// `$OUT_DIR/host.res`, linked into `PinnaceHost.exe`: the multi-size app icon (`RT_ICON` + `RT_GROUP_ICON`, rendered
/// from `../.github/icon.png`) for Explorer, Start menu shortcuts, Settings › Apps, `pinnace-host://` and UAC, plus
/// `VS_VERSION_INFO` (`RT_VERSION`) matching `CARGO_PKG_VERSION`. Written directly as a 32-bit `.res` object so builds
/// do not depend on finding `rc.exe` on `PATH`.
fn resources() {
    const ICON_PATH: &str = "../.github/icon.png";
    const SIZES: [u32; 9] = [256, 128, 64, 48, 40, 32, 24, 20, 16];
    const RT_ICON: u16 = 3;
    const RT_GROUP_ICON: u16 = 14;
    const RT_VERSION: u16 = 16;

    println!("cargo:rerun-if-changed={ICON_PATH}");
    let png_bytes = std::fs::read(ICON_PATH).expect("the repository's icon.png sits in Host/.github/");
    let mut decoder = png::Decoder::new(std::io::Cursor::new(&png_bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
    let mut reader = decoder.read_info().expect("icon.png header decodes");
    let mut rgba = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut rgba).expect("icon.png frame decodes");
    rgba.truncate(info.buffer_size());
    assert_eq!(info.color_type, png::ColorType::Rgba);
    assert_eq!(info.width, info.height);
    let side = info.width as usize;

    let mut res = Vec::new();
    // 32-byte null preamble identifying a 32-bit Windows .res file.
    write_res_record(&mut res, 0, 0, 0, 0, &[]);

    let mut group = Vec::with_capacity(6 + SIZES.len() * 14);
    group.extend_from_slice(&0u16.to_le_bytes()); // idReserved
    group.extend_from_slice(&1u16.to_le_bytes()); // idType = ICON
    group.extend_from_slice(&(SIZES.len() as u16).to_le_bytes()); // idCount

    for (index, size) in SIZES.into_iter().enumerate() {
        let id = (index + 1) as u16;
        let scaled = scale_icon(&rgba, side, size);
        let payload = if size == 256 { encode_png(&scaled, size) } else { encode_dib(&scaled, size) };
        write_res_record(&mut res, RT_ICON, id, 0x1010, 0x0409, &payload);

        let dim = if size >= 256 { 0u8 } else { size as u8 };
        group.push(dim); // bWidth
        group.push(dim); // bHeight
        group.push(0); // bColorCount
        group.push(0); // bReserved
        group.extend_from_slice(&1u16.to_le_bytes()); // wPlanes
        group.extend_from_slice(&32u16.to_le_bytes()); // wBitCount
        group.extend_from_slice(&(payload.len() as u32).to_le_bytes()); // dwBytesInRes
        group.extend_from_slice(&id.to_le_bytes()); // nID
    }
    write_res_record(&mut res, RT_GROUP_ICON, 1, 0x1030, 0x0409, &group);
    write_res_record(&mut res, RT_VERSION, 1, 0x1030, 0x0409, &version_info(env!("CARGO_PKG_VERSION")));

    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("host.res");
    std::fs::write(&out, &res).expect("host.res writes");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rustc-link-arg-bins={}", out.display());
    }
}

fn write_res_record(out: &mut Vec<u8>, kind: u16, name: u16, flags: u16, lang: u16, data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_le_bytes()); // DataSize
    out.extend_from_slice(&32u32.to_le_bytes()); // HeaderSize
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&kind.to_le_bytes()); // Ordinal Type
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&name.to_le_bytes()); // Ordinal Name
    out.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    out.extend_from_slice(&flags.to_le_bytes()); // MemoryFlags
    out.extend_from_slice(&lang.to_le_bytes()); // LanguageId
    out.extend_from_slice(&0u32.to_le_bytes()); // Version
    out.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    out.extend_from_slice(data);
    while out.len() % 4 != 0 {
        out.push(0);
    }
}

/// Premultiplied-alpha box filter matching `src/ui/logo.rs`, returning straight RGBA8 at `size × size`.
fn scale_icon(source: &[u8], source_side: usize, size: u32) -> Vec<u8> {
    let size = size as usize;
    let scale = source_side as f32 / size as f32;
    let spans: Vec<Vec<(usize, f32)>> = (0..size)
        .map(|index| {
            let (start, end) = (index as f32 * scale, (index + 1) as f32 * scale);
            (start.floor() as usize..(end.ceil() as usize).min(source_side))
                .map(|src| (src, (end.min(src as f32 + 1.0) - start.max(src as f32)).max(0.0)))
                .filter(|(_, covered)| *covered > 0.0)
                .collect()
        })
        .collect();
    let mut out = vec![0u8; size * size * 4];
    for (y, rows) in spans.iter().enumerate() {
        for (x, columns) in spans.iter().enumerate() {
            let mut sum = [0f32; 4];
            let mut area = 0f32;
            for &(sy, wy) in rows {
                for &(sx, wx) in columns {
                    let weight = wx * wy;
                    let pixel = &source[(sy * source_side + sx) * 4..][..4];
                    let alpha = pixel[3] as f32 / 255.0;
                    for channel in 0..3 {
                        sum[channel] += pixel[channel] as f32 * alpha * weight;
                    }
                    sum[3] += alpha * weight;
                    area += weight;
                }
            }
            let target = &mut out[(y * size + x) * 4..][..4];
            if sum[3] > 0.0 {
                for channel in 0..3 {
                    target[channel] = (sum[channel] / sum[3]).round().clamp(0.0, 255.0) as u8;
                }
            }
            target[3] = (sum[3] / area * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
    out
}

fn encode_png(rgba: &[u8], size: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, size, size);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header().expect("icon PNG header").write_image_data(rgba).expect("icon PNG data");
    out
}

/// 32-bpp bottom-up BGRA `BITMAPINFOHEADER` DIB + DWORD-aligned 1-bpp AND mask for standard `< 256` Win32 `RT_ICON`s.
fn encode_dib(rgba: &[u8], size: u32) -> Vec<u8> {
    let side = size as usize;
    let mask_stride = side.div_ceil(32) * 4;
    let image_bytes = side * side * 4 + mask_stride * side;
    let mut dib = Vec::with_capacity(40 + image_bytes);
    dib.extend_from_slice(&40u32.to_le_bytes()); // biSize
    dib.extend_from_slice(&(size as i32).to_le_bytes()); // biWidth
    dib.extend_from_slice(&((size * 2) as i32).to_le_bytes()); // biHeight (XOR + AND)
    dib.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    dib.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    dib.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
    dib.extend_from_slice(&(image_bytes as u32).to_le_bytes()); // biSizeImage
    dib.extend_from_slice(&[0u8; 16]); // biXPelsPerMeter..biClrImportant

    for y in (0..side).rev() {
        for x in 0..side {
            let p = &rgba[(y * side + x) * 4..][..4];
            dib.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
    }
    for y in (0..side).rev() {
        let row_start = dib.len();
        dib.resize(row_start + mask_stride, 0);
        for x in 0..side {
            if rgba[(y * side + x) * 4 + 3] == 0 {
                dib[row_start + x / 8] |= 0x80 >> (x % 8);
            }
        }
    }
    dib
}

fn version_info(version: &str) -> Vec<u8> {
    let (core, prerelease) = match version.split_once('-') {
        Some((core, pre)) => (core, !pre.is_empty()),
        None => (version, false),
    };
    let mut parts = core.split('.').map(|part| part.parse::<u16>().unwrap_or(0));
    let (major, minor, patch) = (parts.next().unwrap_or(0), parts.next().unwrap_or(0), parts.next().unwrap_or(0));
    let ms = ((major as u32) << 16) | (minor as u32);
    let ls = (patch as u32) << 16;

    let mut fixed = Vec::with_capacity(52);
    for word in [
        0xFEEF_04BD, // dwSignature
        0x0001_0000, // dwStrucVersion
        ms,          // dwFileVersionMS
        ls,          // dwFileVersionLS
        ms,          // dwProductVersionMS
        ls,          // dwProductVersionLS
        0x0000_003F, // dwFileFlagsMask
        if prerelease { 0x02 } else { 0x00 },
        0x0004_0004, // VOS_NT_WINDOWS32
        0x0000_0001, // VFT_APP
        0,
        0,
        0,
    ] {
        fixed.extend_from_slice(&word.to_le_bytes());
    }

    let strings: Vec<Vec<u8>> = [
        ("CompanyName", "Pinnace"),
        ("FileDescription", "Pinnace Host"),
        ("FileVersion", version),
        ("InternalName", "PinnaceHost"),
        ("OriginalFilename", "PinnaceHost.exe"),
        ("ProductName", "Pinnace Host"),
        ("ProductVersion", version),
    ]
    .into_iter()
    .map(|(k, v)| {
        let units: Vec<u16> = v.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes: Vec<u8> = units.iter().flat_map(|u| u.to_le_bytes()).collect();
        ver_node(k, &bytes, units.len() as u16, true, &[])
    })
    .collect();

    let table = ver_node("040904B0", &[], 0, true, &strings);
    let string_info = ver_node("StringFileInfo", &[], 0, true, &[table]);
    let translation = ver_node("Translation", &[0x09, 0x04, 0xB0, 0x04], 4, false, &[]);
    let var_info = ver_node("VarFileInfo", &[], 0, true, &[translation]);
    ver_node("VS_VERSION_INFO", &fixed, fixed.len() as u16, false, &[string_info, var_info])
}

fn ver_node(key: &str, value: &[u8], value_len: u16, is_text: bool, children: &[Vec<u8>]) -> Vec<u8> {
    let mut node = Vec::new();
    node.extend_from_slice(&0u16.to_le_bytes());
    node.extend_from_slice(&value_len.to_le_bytes());
    node.extend_from_slice(&u16::from(is_text).to_le_bytes());
    for unit in key.encode_utf16().chain(std::iter::once(0)) {
        node.extend_from_slice(&unit.to_le_bytes());
    }
    while node.len() % 4 != 0 {
        node.push(0);
    }
    node.extend_from_slice(value);
    for child in children {
        while node.len() % 4 != 0 {
            node.push(0);
        }
        node.extend_from_slice(child);
    }
    let len = u16::try_from(node.len()).expect("version node fits in u16");
    node[0..2].copy_from_slice(&len.to_le_bytes());
    node
}
