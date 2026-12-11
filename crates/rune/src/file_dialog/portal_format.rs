//! The FileChooser portal's argument and reply formats, kept free of D-Bus so filter formatting is
//! tested on every non-wasm host and raw-byte Unix path codecs are tested on every Unix host.
use super::filter::{FilterPattern, parse_filter_pattern};
use super::FileDialogOptions;
#[cfg(unix)]
use super::{FileDialogError, SaveFileChoice};
#[cfg(unix)]
use std::os::unix::ffi::{OsStrExt, OsStringExt};
#[cfg(unix)]
use std::path::{Path, PathBuf};

/// The portal's `parent_window`: the focused X11 window, else the focused Wayland window's
/// xdg-foreign handle, else none.
pub(super) fn parent_window(xid: u32, wayland: Option<&str>) -> String {
    match (xid, wayland) {
        (0, Some(handle)) if !handle.is_empty() => ["wayland:", handle].concat(),
        (0, _) => String::new(),
        (xid, _) => format!("x11:{xid:x}"),
    }
}

/// Formats a normalized file extension (without a leading `*.`) as an ASCII case-insensitive
/// glob pattern for the XDG Desktop Portal `FileChooser` interface (e.g. `"ncz"` becomes
/// `"*.[nN][cC][zZ]"`). Digits, punctuation, wildcards (`*`, `?`), non-ASCII characters,
/// backslash escapes, and existing `[...]` character classes are preserved verbatim.
pub(super) fn extension_glob(ext: &str) -> String {
    let mut out = String::with_capacity(2 + ext.len().saturating_mul(4));
    out.push_str("*.");
    let mut chars = ext.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                out.push(c);
                if let Some(escaped) = chars.next() {
                    out.push(escaped);
                }
            }
            '[' => {
                out.push(c);
                if let Some(neg) = chars.next_if(|&n| n == '!' || n == '^') {
                    out.push(neg);
                }
                if let Some(close) = chars.next_if_eq(&']') {
                    out.push(close);
                }
                while let Some(inner) = chars.next() {
                    out.push(inner);
                    if inner == '\\' && let Some(escaped) = chars.next() {
                        out.push(escaped);
                    } else if inner == ']' {
                        break;
                    }
                }
            }
            _ if c.is_ascii_alphabetic() => {
                out.push('[');
                out.push(c.to_ascii_lowercase());
                out.push(c.to_ascii_uppercase());
                out.push(']');
            }
            _ => out.push(c),
        }
    }
    out
}

pub(super) type Filter = (String, Vec<(u32, String)>);
/// Portal filters are glob (0) or MIME (1) patterns; Rune's filters accept both extensions
/// and MIME patterns (such as `"image/*"` or `"image/png"`). Extension globs expand ASCII letters
/// into `[aA]` classes because GTK and XDG Desktop Portal globs match case-sensitively, while
/// unnamed filters keep human-readable `*.ext` fallback labels.
/// The portal rejects filters with an empty name or an empty pattern list.
pub(super) fn filters_indexed(options: &FileDialogOptions) -> Vec<(usize, Filter)> {
    options.filters.iter().enumerate().filter_map(|(original_index, (name, extensions))| {
        let mut patterns = Vec::with_capacity(extensions.len());
        let mut auto_label = String::new();
        let push_label = |out: &mut String, prefix: &str, part: &str| {
            if !out.is_empty() {
                out.push_str(", ");
            }
            out.push_str(prefix);
            out.push_str(part);
        };
        for ext in extensions {
            let Some(parsed) = parse_filter_pattern(ext) else { continue };
            match parsed {
                FilterPattern::Wildcard => {
                    patterns.push((0, "*".into()));
                    if name.is_empty() { push_label(&mut auto_label, "", "*"); }
                }
                FilterPattern::Mime(mime) => {
                    if name.is_empty() { push_label(&mut auto_label, "", &mime); }
                    patterns.push((1, mime));
                }
                FilterPattern::Extension(e) => {
                    if name.is_empty() { push_label(&mut auto_label, "*.", &e); }
                    patterns.push((0, extension_glob(&e)));
                }
            }
        }
        if patterns.is_empty() { return None; }
        let label = if name.is_empty() { auto_label } else { name.clone() };
        Some((original_index, (label, patterns)))
    }).collect()
}

pub(super) fn filters(options: &FileDialogOptions) -> Vec<Filter> {
    filters_indexed(options).into_iter().map(|(_, filter)| filter).collect()
}

/// Returns the XDG Desktop Portal `accept_label` option value when
/// [`FileDialogOptions::confirm_label`] is non-blank and free of interior NUL bytes.
pub(super) fn accept_label(options: &FileDialogOptions) -> Option<&str> {
    options
        .confirm_label
        .as_deref()
        .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
}

/// Matches the XDG Desktop Portal `current_filter` reply `(label, patterns)` against the indexed
/// filters submitted to `SaveFile`, returning the zero-based index into
/// [`FileDialogOptions::filters`] or `None` when unmatched.
pub(super) fn match_current_filter(sent: &[(usize, Filter)], current: &Filter) -> Option<usize> {
    sent.iter()
        .find_map(|(original_index, filter)| (filter == current).then_some(*original_index))
}

/// The portal takes folders as NUL-terminated bytes with no interior NULs.
#[cfg(unix)]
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
#[cfg(unix)]
pub(super) fn outcome(status: u32, uris: &[String]) -> Result<Option<PathBuf>, FileDialogError> {
    match status {
        0 => uris.first().map(|uri| uri_path(uri)).transpose(),
        1 | 2 => Ok(None),
        n => Err(bad_response(n)),
    }
}

/// Save-file `Response` signal: decodes the first `file://` URI and maps the portal's optional
/// `current_filter` back to its zero-based index in [`FileDialogOptions::filters`].
#[cfg(unix)]
pub(super) fn outcome_save(
    status: u32,
    uris: &[String],
    current: Option<&Filter>,
    sent: &[(usize, Filter)],
) -> Result<Option<SaveFileChoice>, FileDialogError> {
    let Some(path) = outcome(status, uris)? else {
        return Ok(None);
    };
    let filter_index = current.and_then(|cf| match_current_filter(sent, cf));
    Ok(Some(SaveFileChoice { path, filter_index }))
}

/// Multi-file `Response` signal: decodes every `file://` URI in `uris`, returning `Ok(None)` on
/// cancellation or an empty choice and failing if any URI is non-local.
#[cfg(unix)]
pub(super) fn outcome_many(status: u32, uris: &[String]) -> Result<Option<Vec<PathBuf>>, FileDialogError> {
    match status {
        0 if uris.is_empty() => Ok(None),
        0 => uris.iter().map(|uri| uri_path(uri)).collect::<Result<Vec<_>, _>>().map(Some),
        1 | 2 => Ok(None),
        n => Err(bad_response(n)),
    }
}

/// A `Response` status the portal doesn't define.
#[cfg(unix)]
#[cold]
#[inline(never)]
fn bad_response(status: u32) -> FileDialogError {
    FileDialogError(format!("file dialog portal response {status}"))
}

/// The dialog's choice is not a local `file://` URI.
#[cfg(unix)]
#[cold]
#[inline(never)]
fn non_local(uri: &str) -> FileDialogError {
    FileDialogError(["file dialog returned a non-local URI: ", uri].concat())
}

/// A local `file://` URI as a path, percent-decoded to raw bytes.
#[cfg(unix)]
pub(super) fn uri_path(uri: &str) -> Result<PathBuf, FileDialogError> {
    let invalid = || non_local(uri);
    let rest = uri.strip_prefix("file://").ok_or_else(invalid)?;
    let path = match rest.find('/') {
        Some(0) => rest,
        Some(at) if rest[..at].eq_ignore_ascii_case("localhost") => &rest[at..],
        _ => return Err(invalid()),
    };
    let bytes = path.split_once(['?', '#']).map_or(path, |(p, _)| p).as_bytes();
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
    #[cfg(unix)]
    fn uris(list: &[&str]) -> Vec<String> { list.iter().map(|s| (*s).into()).collect() }
    #[cfg(unix)]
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
    #[cfg(unix)]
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
    #[cfg(unix)]
    #[test]
    fn cancelled_or_ended_dialog_is_no_choice() {
        assert_eq!(outcome(1, &uris(&["file:///tmp/a"])).unwrap(), None);
        assert_eq!(outcome(2, &[]).unwrap(), None);
        assert!(outcome(3, &[]).is_err());
    }
    #[test]
    fn extension_glob_folds_ascii_letters_and_preserves_other_syntax() {
        // Lowercase, uppercase, and mixed-case ASCII all normalize identically.
        assert_eq!(extension_glob("ncz"), "*.[nN][cC][zZ]");
        assert_eq!(extension_glob("NCZ"), "*.[nN][cC][zZ]");
        assert_eq!(extension_glob("NcZ"), "*.[nN][cC][zZ]");
        assert_eq!(extension_glob("GeoJSON"), "*.[gG][eE][oO][jJ][sS][oO][nN]");
        // Multi-dot compound extensions.
        assert_eq!(extension_glob("tar.gz"), "*.[tT][aA][rR].[gG][zZ]");
        assert_eq!(extension_glob("d.ts"), "*.[dD].[tT][sS]");
        // Digits and punctuation stay literal.
        assert_eq!(extension_glob("mp4"), "*.[mM][pP]4");
        assert_eq!(extension_glob("7z"), "*.7[zZ]");
        assert_eq!(extension_glob("001"), "*.001");
        assert_eq!(extension_glob("c++"), "*.[cC]++");
        assert_eq!(extension_glob("foo-bar_1"), "*.[fF][oO][oO]-[bB][aA][rR]_1");
        // Inline wildcards stay literal.
        assert_eq!(extension_glob("doc*"), "*.[dD][oO][cC]*");
        assert_eq!(extension_glob("jpe?g"), "*.[jJ][pP][eE]?[gG]");
        // Non-ASCII characters are preserved verbatim (no locale-dependent/multi-char folding).
        assert_eq!(extension_glob("café"), "*.[cC][aA][fF]é");
        assert_eq!(extension_glob("döß"), "*.[dD]öß");
        assert_eq!(extension_glob("İ"), "*.İ");
        assert_eq!(extension_glob("录"), "*.录");
        assert_eq!(extension_glob("тест"), "*.тест");
        // Existing bracket character classes and escapes are preserved without double-wrapping.
        assert_eq!(extension_glob("[nN][cC][zZ]"), "*.[nN][cC][zZ]");
        assert_eq!(extension_glob("r[0-9][0-9]"), "*.[rR][0-9][0-9]");
        assert_eq!(extension_glob("[a-z]"), "*.[a-z]");
        assert_eq!(extension_glob("[]a]x"), "*.[]a][xX]");
        assert_eq!(extension_glob("[!a]x"), "*.[!a][xX]");
        assert_eq!(extension_glob("[!]a]x"), "*.[!]a][xX]");
        assert_eq!(extension_glob("[^]a]x"), "*.[^]a][xX]");
        assert_eq!(extension_glob("foo[bar"), "*.[fF][oO][oO][bar");
        assert_eq!(extension_glob("foo]bar"), "*.[fF][oO][oO]][bB][aA][rR]");
        assert_eq!(extension_glob(r"a\nb"), r"*.[aA]\n[bB]");
        assert_eq!(extension_glob(r"a\[b"), r"*.[aA]\[[bB]");
        assert_eq!(extension_glob(r"[\]]a"), r"*.[\]][aA]");
        assert_eq!(extension_glob(r"a\"), r"*.[aA]\");
    }
    #[test]
    fn filters_folders_and_parents_use_portal_formats() {
        let options = FileDialogOptions::default()
            .filter("Exports", &["csv", ".json", "*.txt"])
            .filter("Empty", &[])
            .filter("", &["wav"])
            .filter("", &["ncz", "image/*"])
            .filter("All files", &["*"])
            .filter("Any", &["*.*"]);
        assert_eq!(filters(&options), vec![
            ("Exports".to_string(), vec![
                (0, "*.[cC][sS][vV]".to_string()),
                (0, "*.[jJ][sS][oO][nN]".to_string()),
                (0, "*.[tT][xX][tT]".to_string()),
            ]),
            ("*.wav".to_string(), vec![(0, "*.[wW][aA][vV]".to_string())]),
            ("*.ncz, image/*".to_string(), vec![
                (0, "*.[nN][cC][zZ]".to_string()),
                (1, "image/*".to_string()),
            ]),
            ("All files".to_string(), vec![(0, "*".to_string())]),
            ("Any".to_string(), vec![(0, "*".to_string())]),
        ]);
        let case_options = FileDialogOptions::new()
            .filter("NCZ", &["ncz", ".NCZ", "*.NcZ"])
            .filter("Archives", &["tar.gz", "mp4"])
            .filter("Unicode", &["café"])
            .filter("", &["*"]);
        assert_eq!(filters(&case_options), vec![
            ("NCZ".to_string(), vec![
                (0, "*.[nN][cC][zZ]".to_string()),
                (0, "*.[nN][cC][zZ]".to_string()),
                (0, "*.[nN][cC][zZ]".to_string()),
            ]),
            ("Archives".to_string(), vec![
                (0, "*.[tT][aA][rR].[gG][zZ]".to_string()),
                (0, "*.[mM][pP]4".to_string()),
            ]),
            ("Unicode".to_string(), vec![(0, "*.[cC][aA][fF]é".to_string())]),
            ("*".to_string(), vec![(0, "*".to_string())]),
        ]);
        let mime_options = FileDialogOptions::new()
            .filter("Images", &["image/*", "png", "image/"])
            .filter("", &["IMAGE/PNG"])
            .filter("All MIME", &["*/*"])
            .filter("Invalid", &["/png", "text/plain; charset=utf-8"]);
        assert_eq!(filters(&mime_options), vec![
            ("Images".to_string(), vec![(1, "image/*".to_string()), (0, "*.[pP][nN][gG]".to_string())]),
            ("image/png".to_string(), vec![(1, "image/png".to_string())]),
            ("All MIME".to_string(), vec![(0, "*".to_string())]),
        ]);
        #[cfg(unix)]
        {
            assert_eq!(path_bytes(Path::new("/home/a/Downloads")).as_deref(), Some(&b"/home/a/Downloads\0"[..]));
            assert_eq!(path_bytes(Path::new("")), None);
            assert_eq!(path_bytes(Path::new("/tmp/a\0b")), None);
        }
        assert_eq!(parent_window(0, None), "");
        assert_eq!(parent_window(0x3a0000f, None), "x11:3a0000f");
        assert_eq!(parent_window(0, Some("7f2d3a1e-9b")), "wayland:7f2d3a1e-9b");
        assert_eq!(parent_window(0, Some("")), "");
        assert_eq!(parent_window(0x3a0000f, Some("7f2d3a1e-9b")), "x11:3a0000f", "a focused X11 window stays the parent");
    }
    #[test]
    fn match_current_filter_maps_portal_reply_to_original_index() {
        let options = FileDialogOptions::new()
            .filter("Empty", &[])
            .filter("HRT", &["hrt"])
            .filter("Invalid", &["image/", "/png"])
            .filter("NCZ", &["ncz"])
            .filter("", &["dxf"])
            .filter("PNG MIME", &["image/png"])
            .filter("Duplicate", &["csv"])
            .filter("Duplicate", &["csv"]);

        let sent = filters_indexed(&options);
        assert_eq!(sent.iter().map(|(i, _)| *i).collect::<Vec<_>>(), vec![1, 3, 4, 5, 6, 7]);

        // Exact matches including ASCII case-insensitive globs from #4157.
        let ncz = ("NCZ".to_owned(), vec![(0u32, "*.[nN][cC][zZ]".to_owned())]);
        assert_eq!(match_current_filter(&sent, &ncz), Some(3));
        // Unnamed filter keeps its human-readable `*.dxf` label paired with case-folded glob.
        let dxf = ("*.dxf".to_owned(), vec![(0u32, "*.[dD][xX][fF]".to_owned())]);
        assert_eq!(match_current_filter(&sent, &dxf), Some(4));
        // MIME filter match.
        let png = ("PNG MIME".to_owned(), vec![(1u32, "image/png".to_owned())]);
        assert_eq!(match_current_filter(&sent, &png), Some(5));
        // Duplicate filters resolve deterministically to the first index.
        let dup = ("Duplicate".to_owned(), vec![(0u32, "*.[cC][sS][vV]".to_owned())]);
        assert_eq!(match_current_filter(&sent, &dup), Some(6));
        // Mismatched pattern with same label does not falsely match.
        let wrong_glob = ("NCZ".to_owned(), vec![(0u32, "*.ncz".to_owned())]);
        assert_eq!(match_current_filter(&sent, &wrong_glob), None);
        // Unknown label / empty sent list return None.
        let unknown = ("PDF".to_owned(), vec![(0u32, "*.[pP][dD][fF]".to_owned())]);
        assert_eq!(match_current_filter(&sent, &unknown), None);
        assert_eq!(match_current_filter(&[], &ncz), None);
    }
    #[cfg(unix)]
    #[test]
    fn outcome_save_pairs_decoded_path_with_matched_filter_index() {
        let options = FileDialogOptions::new()
            .filter("Empty", &[])
            .filter("HRT", &["hrt"])
            .filter("DXF", &["dxf"]);
        let sent = filters_indexed(&options);
        let dxf = ("DXF".to_owned(), vec![(0u32, "*.[dD][xX][fF]".to_owned())]);
        let unknown = ("Other".to_owned(), vec![(0u32, "*.[xX]".to_owned())]);

        assert_eq!(
            outcome_save(0, &uris(&["file:///tmp/my%20part.dxf"]), Some(&dxf), &sent).unwrap(),
            Some(SaveFileChoice { path: PathBuf::from("/tmp/my part.dxf"), filter_index: Some(2) })
        );
        assert_eq!(
            outcome_save(0, &uris(&["file:///tmp/part"]), Some(&unknown), &sent).unwrap(),
            Some(SaveFileChoice { path: PathBuf::from("/tmp/part"), filter_index: None })
        );
        assert_eq!(
            outcome_save(0, &uris(&["file:///tmp/part"]), None, &sent).unwrap(),
            Some(SaveFileChoice { path: PathBuf::from("/tmp/part"), filter_index: None })
        );
        assert_eq!(outcome_save(0, &[], Some(&dxf), &sent).unwrap(), None);
        assert_eq!(outcome_save(1, &uris(&["file:///tmp/part.dxf"]), Some(&dxf), &sent).unwrap(), None);
        assert_eq!(outcome_save(2, &[], Some(&dxf), &sent).unwrap(), None);
        assert!(outcome_save(3, &[], Some(&dxf), &sent).is_err());
        assert!(outcome_save(0, &uris(&["https://example.com/a.dxf"]), Some(&dxf), &sent).is_err());
    }
    #[test]
    fn accept_label_forwards_non_blank_and_rejects_empty_whitespace_or_nul() {
        assert_eq!(accept_label(&FileDialogOptions::default()), None);
        assert_eq!(accept_label(&FileDialogOptions::new().confirm_label("")), None);
        assert_eq!(accept_label(&FileDialogOptions::new().confirm_label("   \t\n")), None);
        assert_eq!(accept_label(&FileDialogOptions::new().confirm_label("bad\0label")), None);
        assert_eq!(
            accept_label(&FileDialogOptions::new().confirm_label("Öffnen")),
            Some("Öffnen")
        );
        assert_eq!(
            accept_label(&FileDialogOptions::new().confirm_label("_Export")),
            Some("_Export")
        );
    }
}
