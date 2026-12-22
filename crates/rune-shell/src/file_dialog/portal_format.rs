//! The FileChooser portal's argument and reply formats, kept free of D-Bus so filter formatting is
//! tested on every non-wasm host and raw-byte Unix path codecs are tested on every Unix host.
use super::filter::{FilterPattern, parse_filter_pattern};
use super::choice::usable_checkboxes;
use super::FileDialogOptions;
#[cfg(unix)]
use super::{FileDialogError, SaveFileChoice};
#[cfg(unix)]
use std::os::unix::ffi::{OsStrExt, OsStringExt};
#[cfg(unix)]
use std::path::{Path, PathBuf};

/// Minimum `org.freedesktop.portal.FileChooser` interface version required for the `directory`
/// option on `OpenFile` (added in `xdg-desktop-portal` 1.8.0). Older v2 portals silently ignore
/// `directory` and display a file-only picker.
#[doc(hidden)] pub const FOLDER_MIN_VERSION: u32 = 3;

/// Validates the `org.freedesktop.portal.FileChooser.version` property before opening a folder
/// dialog. Both error strings include `"XDG desktop portal FileChooser"` so callers that treat an
/// unsupported portal as unavailable can fall back to an in-app picker.
#[doc(hidden)] pub fn check_folder_version(version: Option<u32>) -> Result<(), String> {
    match version {
        Some(v) if v >= FOLDER_MIN_VERSION => Ok(()),
        Some(v) => Err(format!(
            "XDG desktop portal FileChooser version {v} does not support folder selection (requires version {FOLDER_MIN_VERSION})"
        )),
        None => Err(format!(
            "XDG desktop portal FileChooser does not advertise a valid version for folder selection (requires version {FOLDER_MIN_VERSION})"
        )),
    }
}

/// The portal's `parent_window`: the focused X11 window, else the focused Wayland window's
/// xdg-foreign handle, else none.
#[doc(hidden)] pub fn parent_window(xid: u32, wayland: Option<&str>) -> String {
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
#[doc(hidden)] pub fn extension_glob(ext: &str) -> String {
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

#[doc(hidden)] pub type Filter = (String, Vec<(u32, String)>);
/// Portal filters are glob (0) or MIME (1) patterns; Rune's filters accept both extensions
/// and MIME patterns (such as `"image/*"` or `"image/png"`). Extension globs expand ASCII letters
/// into `[aA]` classes because GTK and XDG Desktop Portal globs match case-sensitively, while
/// unnamed filters keep human-readable `*.ext` fallback labels.
/// The portal rejects filters with an empty name or an empty pattern list.
#[doc(hidden)] pub fn filters_indexed(options: &FileDialogOptions) -> Vec<(usize, Filter)> {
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

#[doc(hidden)] pub fn filters(options: &FileDialogOptions) -> Vec<Filter> {
    filters_indexed(options).into_iter().map(|(_, filter)| filter).collect()
}

/// Returns the XDG Desktop Portal `accept_label` option value when
/// [`FileDialogOptions::confirm_label`] is non-blank and free of interior NUL bytes.
#[doc(hidden)] pub fn accept_label(options: &FileDialogOptions) -> Option<&str> {
    options
        .confirm_label
        .as_deref()
        .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
}

/// XDG Desktop Portal `choices` entry: `(id, label, options, initial_selection)`.
///
/// An empty `options` array declares a boolean checkbox whose values are `"true"` and `"false"`.
#[doc(hidden)] pub type ChoiceOption = (String, String, Vec<(String, String)>, String);

/// Formats usable [`FileDialogOptions::checkboxes`] into XDG Desktop Portal `choices` boolean
/// tuples (`a(ssa(ss)s)`).
#[doc(hidden)] pub fn choices(options: &FileDialogOptions) -> Vec<ChoiceOption> {
    usable_checkboxes(&options.checkboxes)
        .into_iter()
        .map(|cb| {
            (
                cb.id.clone(),
                cb.label.clone(),
                Vec::new(),
                if cb.checked { "true".to_owned() } else { "false".to_owned() },
            )
        })
        .collect()
}

/// Extracts checked checkbox IDs from the portal's `choices` reply (`a(ss)`).
///
/// Any declared checkbox present in `reply` is checked when its value equals `"true"`. If the
/// portal omitted `"choices"` (or omitted an individual checkbox), that checkbox falls back to
/// its initial `checked` default.
#[doc(hidden)] pub fn checked_from_choices(
    options: &FileDialogOptions,
    reply: &[(String, String)],
) -> Vec<String> {
    let usable = usable_checkboxes(&options.checkboxes);
    if usable.is_empty() {
        return Vec::new();
    }
    usable
        .into_iter()
        .filter_map(|cb| {
            let is_on = reply
                .iter()
                .find(|(id, _)| id == &cb.id)
                .map_or(cb.checked, |(_, value)| value == "true");
            is_on.then(|| cb.id.clone())
        })
        .collect()
}

/// Matches the XDG Desktop Portal `current_filter` reply `(label, patterns)` against the indexed
/// filters submitted to `SaveFile`, returning the zero-based index into
/// [`FileDialogOptions::filters`] or `None` when unmatched.
#[doc(hidden)] pub fn match_current_filter(sent: &[(usize, Filter)], current: &Filter) -> Option<usize> {
    sent.iter()
        .find_map(|(original_index, filter)| (filter == current).then_some(*original_index))
}

/// The portal takes folders as NUL-terminated bytes with no interior NULs.
#[cfg(unix)]
#[doc(hidden)] pub fn path_bytes(path: &Path) -> Option<Vec<u8>> {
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
#[doc(hidden)] pub fn outcome(status: u32, uris: &[String]) -> Result<Option<PathBuf>, FileDialogError> {
    match status {
        0 => uris.first().map(|uri| uri_path(uri)).transpose(),
        1 | 2 => Ok(None),
        n => Err(bad_response(n)),
    }
}

/// Save-file `Response` signal: decodes the first `file://` URI and maps the portal's optional
/// `current_filter` back to its zero-based index in [`FileDialogOptions::filters`].
#[cfg(unix)]
#[doc(hidden)] pub fn outcome_save(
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
#[doc(hidden)] pub fn outcome_many(status: u32, uris: &[String]) -> Result<Option<Vec<PathBuf>>, FileDialogError> {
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
#[doc(hidden)] pub fn bad_response(status: u32) -> FileDialogError {
    FileDialogError(format!("file dialog portal response {status}"))
}

/// The dialog's choice is not a local `file://` URI.
#[cfg(unix)]
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn non_local(uri: &str) -> FileDialogError {
    FileDialogError(["file dialog returned a non-local URI: ", uri].concat())
}

/// A local `file://` URI as a path, percent-decoded to raw bytes.
#[cfg(unix)]
#[doc(hidden)] pub fn uri_path(uri: &str) -> Result<PathBuf, FileDialogError> {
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

    #[test]
    fn check_folder_version_requires_v3_and_names_portal() {
        for version in [3, 4, u32::MAX] {
            assert_eq!(check_folder_version(Some(version)), Ok(()));
        }
        for version in [0, 1, 2] {
            let err = check_folder_version(Some(version)).unwrap_err();
            assert!(err.contains(&format!("version {version} ")), "missing version {version}: {err:?}");
            assert!(
                err.contains(&format!("version {FOLDER_MIN_VERSION}")),
                "missing minimum version: {err:?}"
            );
            let lower = err.to_ascii_lowercase();
            assert!(lower.contains("xdg desktop portal"), "missing portal marker: {err:?}");
            assert!(lower.contains("portal filechooser"), "missing filechooser marker: {err:?}");
        }
        let missing = check_folder_version(None).unwrap_err();
        assert!(
            missing.contains(&format!("version {FOLDER_MIN_VERSION}")),
            "missing minimum version: {missing:?}"
        );
        let lower = missing.to_ascii_lowercase();
        assert!(lower.contains("xdg desktop portal"), "missing portal marker: {missing:?}");
        assert!(lower.contains("portal filechooser"), "missing filechooser marker: {missing:?}");
    }
}
