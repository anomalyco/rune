//! The FileChooser portal's argument and reply formats, kept free of D-Bus so they're tested on
//! every Unix host.
use super::filter::{FilterPattern, parse_filter_pattern};
use super::{FileDialogError, FileDialogOptions};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

/// The portal's `parent_window`: the focused X11 window, else the focused Wayland window's
/// xdg-foreign handle, else none.
pub(super) fn parent_window(xid: u32, wayland: Option<&str>) -> String {
    match (xid, wayland) {
        (0, Some(handle)) if !handle.is_empty() => format!("wayland:{handle}"),
        (0, _) => String::new(),
        (xid, _) => format!("x11:{xid:x}"),
    }
}

pub(super) type Filter = (String, Vec<(u32, String)>);
/// Portal filters are glob (0) or MIME (1) patterns; Rune's filters accept both extensions
/// and MIME patterns (such as `"image/*"` or `"image/png"`).
/// The portal rejects filters with an empty name or an empty pattern list.
pub(super) fn filters(options: &FileDialogOptions) -> Vec<Filter> {
    options.filters.iter().filter_map(|(name, extensions)| {
        let patterns: Vec<_> = extensions.iter().filter_map(|ext| match parse_filter_pattern(ext)? {
            FilterPattern::Wildcard => Some((0, "*".into())),
            FilterPattern::Mime(mime) => Some((1, mime)),
            FilterPattern::Extension(e) => Some((0, format!("*.{e}"))),
        }).collect();
        if patterns.is_empty() { return None; }
        let label = if name.is_empty() {
            patterns.iter().map(|(_, g)| g.as_str()).collect::<Vec<_>>().join(", ")
        } else {
            name.clone()
        };
        Some((label, patterns))
    }).collect()
}

/// The portal takes folders as NUL-terminated bytes with no interior NULs.
pub(super) fn path_bytes(path: &Path) -> Option<Vec<u8>> {
    let bytes = path.as_os_str().as_bytes();
    (!bytes.is_empty() && !bytes.contains(&0)).then(|| {
        let mut out = Vec::with_capacity(bytes.len() + 1);
        out.extend_from_slice(bytes);
        out.push(0);
        out
    })
}

/// The `Response` signal: 0 is a choice, 1 a cancelled dialog, 2 a dialog that ended another
/// way (for example closed with its parent), which is also no choice.
pub(super) fn outcome(status: u32, uris: &[String]) -> Result<Option<PathBuf>, FileDialogError> {
    match status {
        0 => uris.first().map(|uri| uri_path(uri)).transpose(),
        1 | 2 => Ok(None),
        n => Err(FileDialogError(format!("file dialog portal response {n}"))),
    }
}

/// Multi-file `Response` signal: decodes every `file://` URI in `uris`, returning `Ok(None)` on
/// cancellation or an empty choice and failing if any URI is non-local.
pub(super) fn outcome_many(status: u32, uris: &[String]) -> Result<Option<Vec<PathBuf>>, FileDialogError> {
    match status {
        0 if uris.is_empty() => Ok(None),
        0 => uris.iter().map(|uri| uri_path(uri)).collect::<Result<Vec<_>, _>>().map(Some),
        1 | 2 => Ok(None),
        n => Err(FileDialogError(format!("file dialog portal response {n}"))),
    }
}

/// A local `file://` URI as a path, percent-decoded to raw bytes.
pub(super) fn uri_path(uri: &str) -> Result<PathBuf, FileDialogError> {
    let invalid = || FileDialogError(format!("file dialog returned a non-local URI: {uri}"));
    let rest = uri.strip_prefix("file://").ok_or_else(invalid)?;
    let path = match rest.find('/') {
        Some(0) => rest,
        Some(at) if rest[..at].eq_ignore_ascii_case("localhost") => &rest[at..],
        _ => return Err(invalid()),
    };
    let bytes = path.split(['?', '#']).next().unwrap_or_default().as_bytes();
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
            out.push(hi << 4 | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Ok(PathBuf::from(std::ffi::OsString::from_vec(out)))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn uris(list: &[&str]) -> Vec<String> { list.iter().map(|s| (*s).into()).collect() }
    #[test]
    fn chosen_uris_become_percent_decoded_paths() {
        assert_eq!(outcome(0, &uris(&["file:///home/a/My%20Export%20%E5%BD%95.csv"])).unwrap(),
            Some(PathBuf::from("/home/a/My Export 录.csv")));
        assert_eq!(outcome(0, &uris(&["file://localhost/tmp/a%2fb", "file:///tmp/second"])).unwrap(),
            Some(PathBuf::from("/tmp/a/b")));
        assert_eq!(outcome(0, &uris(&["file://LOCALHOST/tmp/a"])).unwrap(), Some(PathBuf::from("/tmp/a")));
        assert_eq!(outcome(0, &[]).unwrap(), None);
        // A malformed or truncated escape stays literal.
        assert_eq!(uri_path("file:///tmp/100%").unwrap(), PathBuf::from("/tmp/100%"));
        assert_eq!(uri_path("file:///tmp/1%2").unwrap(), PathBuf::from("/tmp/1%2"));
        assert_eq!(uri_path("file:///tmp/%zz").unwrap(), PathBuf::from("/tmp/%zz"));
        // Non-UTF-8 names survive as bytes.
        assert_eq!(uri_path("file:///tmp/%FF").unwrap().as_os_str().as_bytes(), b"/tmp/\xff");
        assert!(uri_path("file://server/share/a").is_err());
        assert!(uri_path("https://example.com/a").is_err());
    }
    #[test]
    fn outcome_many_decodes_all_uris_and_rejects_non_local_ones() {
        assert_eq!(
            outcome_many(0, &uris(&["file:///home/a/My%20Export%20%E5%BD%95.csv", "file://localhost/tmp/a%2fb"])).unwrap(),
            Some(vec![PathBuf::from("/home/a/My Export 录.csv"), PathBuf::from("/tmp/a/b")])
        );
        assert_eq!(outcome_many(0, &[]).unwrap(), None);
        assert!(outcome_many(0, &uris(&["file:///tmp/ok", "https://example.com/bad"])).is_err());
        assert!(outcome_many(0, &uris(&["file://server/share/a"])).is_err());
        assert_eq!(outcome_many(1, &uris(&["file:///tmp/a"])).unwrap(), None);
        assert_eq!(outcome_many(2, &[]).unwrap(), None);
        assert!(outcome_many(3, &[]).is_err());
    }
    #[test]
    fn cancelled_or_ended_dialog_is_no_choice() {
        assert_eq!(outcome(1, &uris(&["file:///tmp/a"])).unwrap(), None);
        assert_eq!(outcome(2, &[]).unwrap(), None);
        assert!(outcome(3, &[]).is_err());
    }
    #[test]
    fn filters_folders_and_parents_use_portal_formats() {
        let options = FileDialogOptions::default()
            .filter("Exports", &["csv", ".json", "*.txt"])
            .filter("Empty", &[])
            .filter("", &["wav"])
            .filter("All files", &["*"]);
        assert_eq!(filters(&options), vec![
            ("Exports".to_string(), vec![(0, "*.csv".to_string()), (0, "*.json".to_string()), (0, "*.txt".to_string())]),
            ("*.wav".to_string(), vec![(0, "*.wav".to_string())]),
            ("All files".to_string(), vec![(0, "*".to_string())]),
        ]);
        let mime_options = FileDialogOptions::new()
            .filter("Images", &["image/*", "png", "image/"])
            .filter("", &["IMAGE/PNG"])
            .filter("All MIME", &["*/*"])
            .filter("Invalid", &["/png", "text/plain; charset=utf-8"]);
        assert_eq!(filters(&mime_options), vec![
            ("Images".to_string(), vec![(1, "image/*".to_string()), (0, "*.png".to_string())]),
            ("image/png".to_string(), vec![(1, "image/png".to_string())]),
            ("All MIME".to_string(), vec![(0, "*".to_string())]),
        ]);
        assert_eq!(path_bytes(Path::new("/home/a/Downloads")).as_deref(), Some(&b"/home/a/Downloads\0"[..]));
        assert_eq!(path_bytes(Path::new("")), None);
        assert_eq!(path_bytes(Path::new("/tmp/a\0b")), None);
        assert_eq!(parent_window(0, None), "");
        assert_eq!(parent_window(0x3a0000f, None), "x11:3a0000f");
        assert_eq!(parent_window(0, Some("7f2d3a1e-9b")), "wayland:7f2d3a1e-9b");
        assert_eq!(parent_window(0, Some("")), "");
        assert_eq!(parent_window(0x3a0000f, Some("7f2d3a1e-9b")), "x11:3a0000f", "a focused X11 window stays the parent");
    }
}
