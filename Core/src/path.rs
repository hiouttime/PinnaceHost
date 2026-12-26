//! OS-agnostic remote path and workspace helpers.
//!
//! A client on iOS, Android, macOS, or Windows receives remote paths (`cwd`, `app_path`, edited `files`) from hosts
//! running any operating system. `std::path::Path` parses according to the local target OS—treating `\` as a filename
//! character on Unix—so remote paths are parsed explicitly here for both POSIX and Windows/UNC conventions.

/// Flavor of a remote path after stripping Windows extended-length prefixes (`\\?\`, `\??\`, `\\?\UNC\`).
#[derive(Debug, Clone, PartialEq, Eq)]
enum RemotePath {
    /// `/Users/alice/project` or `/`
    PosixAbs(Vec<String>),
    /// `src/main.rs` or `~/project`
    PosixRel(Vec<String>),
    /// `C:\Users\alice\project` or `C:\` (drive letter normalized to ASCII uppercase)
    Drive { letter: char, segments: Vec<String> },
    /// `\\server\share\project`
    Unc { server: String, share: Option<String>, segments: Vec<String> },
    /// `src\main.rs` or `~\project`
    WinRel(Vec<String>),
}

fn strip_extended_prefix(trimmed: &str) -> (&str, bool) {
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 8
        && matches!(bytes[0], b'\\' | b'/')
        && matches!(bytes[1], b'\\' | b'/')
        && bytes[2] == b'?'
        && matches!(bytes[3], b'\\' | b'/')
        && bytes[4..7].eq_ignore_ascii_case(b"UNC")
        && matches!(bytes[7], b'\\' | b'/')
    {
        return (&trimmed[8..], true);
    }
    if bytes.len() >= 4
        && ((matches!(bytes[0], b'\\' | b'/') && matches!(bytes[1], b'\\' | b'/') && bytes[2] == b'?')
            || (bytes[0] == b'\\' && bytes[1] == b'?' && bytes[2] == b'?'))
        && matches!(bytes[3], b'\\' | b'/')
    {
        return (&trimmed[4..], false);
    }
    (trimmed, false)
}

fn resolve_segments<'a>(parts: impl Iterator<Item = &'a str>, rooted: bool) -> Vec<String> {
    let mut stack: Vec<String> = Vec::new();
    for part in parts {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            if let Some(last) = stack.last() {
                if last != ".." && (rooted || last != "~") {
                    stack.pop();
                    continue;
                }
                if !rooted && last == "~" {
                    continue;
                }
            }
            if !rooted {
                stack.push("..".to_owned());
            }
            continue;
        }
        stack.push(part.to_owned());
    }
    stack
}

impl RemotePath {
    fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let (body, forced_unc) = strip_extended_prefix(trimmed);
        if body.is_empty() {
            return None;
        }
        let bytes = body.as_bytes();

        if forced_unc || body.starts_with("\\\\") {
            let rest = body.trim_start_matches(['\\', '/']);
            let mut iter = rest.split(['\\', '/']).filter(|s| !s.is_empty());
            let server = iter.next()?.to_owned();
            let share = iter.next().map(str::to_owned);
            let segments = if share.is_some() { resolve_segments(iter, true) } else { Vec::new() };
            return Some(Self::Unc { server, share, segments });
        }

        if bytes.len() >= 2
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes.len() == 2 || matches!(bytes[2], b'\\' | b'/'))
        {
            let letter = (bytes[0] as char).to_ascii_uppercase();
            let rest = &body[2..];
            let segments = resolve_segments(rest.split(['\\', '/']), true);
            return Some(Self::Drive { letter, segments });
        }

        if body.starts_with('/') {
            let segments = resolve_segments(body.split('/'), true);
            return Some(Self::PosixAbs(segments));
        }

        if body.contains('\\') {
            let segments = resolve_segments(body.split(['\\', '/']), false);
            return (!segments.is_empty()).then_some(Self::WinRel(segments));
        }

        let segments = resolve_segments(body.split('/'), false);
        (!segments.is_empty()).then_some(Self::PosixRel(segments))
    }

    fn segments(&self) -> &[String] {
        match self {
            Self::PosixAbs(s)
            | Self::PosixRel(s)
            | Self::Drive { segments: s, .. }
            | Self::Unc { segments: s, .. }
            | Self::WinRel(s) => s,
        }
    }
}

/// Trims whitespace, strips Windows extended-length device prefixes (`\\?\`), and removes redundant trailing slashes
/// while preserving valid remote OS syntax (suitable for passing back to the remote host as `cwd`).
pub fn clean_remote_path(path: &str) -> Option<String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (body, forced_unc) = strip_extended_prefix(trimmed);
    if body.is_empty() {
        return None;
    }
    if forced_unc {
        let rest = body.trim_start_matches(['\\', '/']).trim_end_matches(['\\', '/']);
        return (!rest.is_empty()).then(|| format!("\\\\{}", rest.replace('/', "\\")));
    }
    if body.starts_with("\\\\") {
        let rest = body[2..].trim_end_matches(['\\', '/']);
        return (!rest.is_empty()).then(|| format!("\\\\{rest}"));
    }
    let bytes = body.as_bytes();
    if bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || matches!(bytes[2], b'\\' | b'/'))
    {
        let sep = if bytes.get(2) == Some(&b'/') { '/' } else { '\\' };
        let rest = body[2..].trim_end_matches(['\\', '/']);
        return if rest.is_empty() {
            Some(format!("{}:{sep}", bytes[0] as char))
        } else {
            Some(format!("{}:{rest}", bytes[0] as char))
        };
    }
    if body.starts_with('/') {
        let stripped = body.trim_end_matches('/');
        return Some(if stripped.is_empty() { "/".to_owned() } else { stripped.to_owned() });
    }
    let stripped = body.trim_end_matches(['\\', '/']);
    (!stripped.is_empty()).then(|| stripped.to_owned())
}

/// Canonical normalized path key for workspace equality on a single host.
///
/// Resolves `.` / `..` and duplicate separators, and case-folds Windows paths (NTFS/ReFS are case-insensitive by
/// default) while preserving POSIX case.
pub fn canonical_remote_path(path: &str) -> Option<String> {
    match RemotePath::parse(path)? {
        RemotePath::PosixAbs(segments) => {
            Some(if segments.is_empty() { "/".to_owned() } else { format!("/{}", segments.join("/")) })
        }
        RemotePath::PosixRel(segments) => Some(segments.join("/")),
        RemotePath::Drive { letter, segments } => {
            let drive = letter.to_ascii_lowercase();
            if segments.is_empty() {
                Some(format!("{drive}:\\"))
            } else {
                Some(format!("{drive}:\\{}", segments.join("\\").to_lowercase()))
            }
        }
        RemotePath::Unc { server, share, segments } => {
            let mut out = format!("\\\\{}", server.to_lowercase());
            if let Some(sh) = share {
                out.push('\\');
                out.push_str(&sh.to_lowercase());
                if !segments.is_empty() {
                    out.push('\\');
                    out.push_str(&segments.join("\\").to_lowercase());
                }
            }
            Some(out)
        }
        RemotePath::WinRel(segments) => Some(segments.join("\\").to_lowercase()),
    }
}

/// Stable workspace identifier scoped to `(device_id, canonical_cwd)`, or `"ungrouped"` when `cwd` is absent.
pub fn remote_workspace_id(device_id: &str, cwd: Option<&str>) -> String {
    let device = device_id.trim();
    if device.is_empty() {
        return "ungrouped".to_owned();
    }
    match cwd.and_then(canonical_remote_path) {
        Some(canon) => format!("ws:{device}:{canon}"),
        None => "ungrouped".to_owned(),
    }
}

/// Whether `path` refers to a bare filesystem or share root (`/`, `C:\`, `\\server\share`) rather than a subfolder.
pub fn remote_path_is_root(path: &str) -> bool {
    match RemotePath::parse(path) {
        Some(
            RemotePath::PosixAbs(segments)
            | RemotePath::Drive { segments, .. }
            | RemotePath::Unc { segments, .. },
        ) => segments.is_empty(),
        _ => false,
    }
}

/// Display basename (final folder or file name) of any POSIX, Windows drive, or UNC path.
pub fn remote_path_name(path: &str) -> String {
    let Some(parsed) = RemotePath::parse(path) else {
        return String::new();
    };
    if let Some(last) = parsed.segments().last() {
        return last.clone();
    }
    match parsed {
        RemotePath::PosixAbs(_) => "/".to_owned(),
        RemotePath::Drive { letter, .. } => format!("{letter}:\\"),
        RemotePath::Unc { share: Some(share), .. } => share,
        RemotePath::Unc { server, share: None, .. } => format!("\\\\{server}"),
        RemotePath::PosixRel(_) | RemotePath::WinRel(_) => String::new(),
    }
}

/// Trailing `components` (at least 1) non-root segments joined by `/`, useful for disambiguating same-named project
/// folders on the same host (e.g. `"ClientA/app"` vs `"ClientB/app"`).
pub fn remote_path_short(path: &str, components: usize) -> String {
    let count = components.max(1);
    let Some(parsed) = RemotePath::parse(path) else {
        return String::new();
    };
    let segs = parsed.segments();
    if segs.is_empty() {
        return remote_path_name(path);
    }
    let start = segs.len().saturating_sub(count);
    segs[start..].join("/")
}

/// Abbreviates user home directories across macOS (`/Users/<user>`), Linux (`/home/<user>`), and Windows
/// (`<Drive>:\Users\<user>`) to `~`.
pub fn remote_path_abbreviate(path: &str) -> String {
    match RemotePath::parse(path) {
        Some(RemotePath::PosixAbs(segments))
            if segments.len() >= 2 && matches!(segments[0].as_str(), "Users" | "home") =>
        {
            if segments.len() == 2 {
                "~".to_owned()
            } else {
                format!("~/{}", segments[2..].join("/"))
            }
        }
        Some(RemotePath::Drive { segments, .. })
            if segments.len() >= 2 && segments[0].eq_ignore_ascii_case("users") =>
        {
            if segments.len() == 2 {
                "~".to_owned()
            } else {
                format!("~\\{}", segments[2..].join("\\"))
            }
        }
        _ => clean_remote_path(path).unwrap_or_default(),
    }
}

/// Extracts a human-readable application name from a remote macOS `.app` bundle (or binary inside one), Windows
/// executable (`.exe`, `.cmd`, `.bat`, `.com`, `.msi`), or POSIX binary path.
pub fn remote_app_name(app_path: &str) -> Option<String> {
    let parsed = RemotePath::parse(app_path)?;
    let segs = parsed.segments();
    if segs.is_empty() {
        return None;
    }
    if let Some(bundle) = segs
        .iter()
        .rfind(|seg| seg.len() > 4 && seg[seg.len() - 4..].eq_ignore_ascii_case(".app"))
    {
        return Some(bundle[..bundle.len() - 4].to_owned());
    }
    let leaf = segs.last()?;
    for ext in [".exe", ".cmd", ".bat", ".com", ".appimage", ".msi"] {
        if leaf.len() > ext.len() && leaf[leaf.len() - ext.len()..].eq_ignore_ascii_case(ext) {
            return Some(leaf[..leaf.len() - ext.len()].to_owned());
        }
    }
    Some(leaf.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basenames_across_posix_windows_and_unc() {
        assert_eq!(remote_path_name("/Users/alice/Developer/Pinnace"), "Pinnace");
        assert_eq!(remote_path_name("/Users/alice/Developer/Pinnace/"), "Pinnace");
        assert_eq!(remote_path_name("C:\\Users\\alice\\Developer\\Pinnace"), "Pinnace");
        assert_eq!(remote_path_name("C:\\Users\\alice\\Developer\\Pinnace\\"), "Pinnace");
        assert_eq!(remote_path_name("c:/Users/alice/Developer/Pinnace/"), "Pinnace");
        assert_eq!(remote_path_name("\\\\?\\C:\\Work\\src\\main.rs"), "main.rs");
        assert_eq!(remote_path_name("\\\\nas\\projects\\Pinnace\\"), "Pinnace");
        assert_eq!(remote_path_name("\\\\?\\UNC\\nas\\projects\\Pinnace"), "Pinnace");
        assert_eq!(remote_path_name("src\\agents\\mod.rs"), "mod.rs");
        assert_eq!(remote_path_name("/"), "/");
        assert_eq!(remote_path_name("c:\\"), "C:\\");
        assert_eq!(remote_path_name("C:"), "C:\\");
        assert_eq!(remote_path_name("\\\\nas\\share"), "share");
        assert_eq!(remote_path_name("   "), "");
    }

    #[test]
    fn short_labels_and_roots() {
        assert_eq!(remote_path_short("/Users/alice/Work/ClientA/app", 2), "ClientA/app");
        assert_eq!(remote_path_short("C:\\Work\\ClientB\\app\\", 2), "ClientB/app");
        assert_eq!(remote_path_short("C:\\app", 2), "app");
        assert!(remote_path_is_root("/"));
        assert!(remote_path_is_root("C:\\"));
        assert!(remote_path_is_root("c:/"));
        assert!(remote_path_is_root("\\\\nas\\share"));
        assert!(!remote_path_is_root("/Users/alice"));
        assert!(!remote_path_is_root("C:\\Users\\alice"));
        assert!(!remote_path_is_root("\\\\nas\\share\\repo"));
    }

    #[test]
    fn workspace_ids_scope_by_device_and_normalize_os_differences() {
        assert_eq!(remote_workspace_id("dev-1", None), "ungrouped");
        assert_eq!(remote_workspace_id("dev-1", Some("   ")), "ungrouped");

        // Windows paths fold case, slash styles, extended prefixes, and trailing slashes on the same device.
        let win_a = remote_workspace_id("pc-1", Some("C:\\Users\\Alice\\Work\\App\\"));
        let win_b = remote_workspace_id("pc-1", Some("c:/users/alice/work/./app"));
        let win_c = remote_workspace_id("pc-1", Some("\\\\?\\C:\\Users\\Alice\\Other\\..\\Work\\App"));
        assert_eq!(win_a, win_b);
        assert_eq!(win_b, win_c);

        // Distinct parent directories or distinct devices never collide even when leaf names match.
        let same_leaf_other_dir = remote_workspace_id("pc-1", Some("C:\\Users\\Alice\\Other\\App"));
        let same_path_other_device = remote_workspace_id("pc-2", Some("C:\\Users\\Alice\\Work\\App"));
        assert_ne!(win_a, same_leaf_other_dir);
        assert_ne!(win_a, same_path_other_device);

        // POSIX paths normalize redundant slashes and relative segments while keeping device isolation.
        assert_eq!(
            remote_workspace_id("mac-1", Some("/Users/alice/Work//App/")),
            remote_workspace_id("mac-1", Some("/Users/alice/Other/../Work/App")),
        );
    }

    #[test]
    fn home_abbreviation_and_clean_paths() {
        assert_eq!(remote_path_abbreviate("/Users/alice/Developer/Pinnace/"), "~/Developer/Pinnace");
        assert_eq!(remote_path_abbreviate("/Users/alice"), "~");
        assert_eq!(remote_path_abbreviate("/home/alice/repo"), "~/repo");
        assert_eq!(remote_path_abbreviate("C:\\Users\\Alice\\Developer\\Pinnace\\"), "~\\Developer\\Pinnace");
        assert_eq!(remote_path_abbreviate("c:/users/alice"), "~");
        assert_eq!(remote_path_abbreviate("/opt/work/repo/"), "/opt/work/repo");

        assert_eq!(clean_remote_path("  /Users/alice/repo/  ").as_deref(), Some("/Users/alice/repo"));
        assert_eq!(clean_remote_path("\\\\?\\C:\\Work\\repo\\").as_deref(), Some("C:\\Work\\repo"));
        assert_eq!(clean_remote_path("C:\\").as_deref(), Some("C:\\"));
        assert_eq!(clean_remote_path("/").as_deref(), Some("/"));
    }

    #[test]
    fn app_names_from_bundles_and_executables() {
        assert_eq!(remote_app_name("/Applications/Ghostty.app").as_deref(), Some("Ghostty"));
        assert_eq!(
            remote_app_name("/Applications/Visual Studio Code.app/Contents/MacOS/Electron").as_deref(),
            Some("Visual Studio Code"),
        );
        assert_eq!(
            remote_app_name("C:\\Users\\alice\\AppData\\Local\\Programs\\cursor\\Cursor.exe").as_deref(),
            Some("Cursor"),
        );
        assert_eq!(remote_app_name("C:\\Tools\\agent.CMD").as_deref(), Some("agent"));
        assert_eq!(remote_app_name("/usr/local/bin/opencode").as_deref(), Some("opencode"));
        assert_eq!(remote_app_name("/"), None);
        assert_eq!(remote_app_name("C:\\"), None);
    }
}
