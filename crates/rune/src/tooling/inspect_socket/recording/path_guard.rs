//! Output path validation, filesystem target guards, and race-free guarded file writes for
//! `--inspect-socket` (`record.start`, `snap`, and `capture.save`).

use std::path::{Component, Path, PathBuf, Prefix};

use super::RecordFormat;

/// Whether `raw` begins with a URL / `ffmpeg` protocol prefix (e.g. `file:`, `http:`, `tcp:`)
/// before any path separator. Single-letter Windows drive prefixes (`C:`) are excluded.
pub(crate) fn has_url_scheme_prefix(raw: &str) -> bool {
    let first = raw.split(['/', '\\']).next().unwrap_or("");
    let Some(colon) = first.find(':') else {
        return false;
    };
    colon >= 2
        && first.as_bytes()[..colon]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

/// Formats `path` as an `ffmpeg` output argument that `ffmpeg` can only interpret as a local
/// filesystem file (never as a CLI option starting with `-` or a URL protocol like `file:` /
/// `http:`). Strips simple Windows `\\?\X:\` verbatim prefixes so `ffmpeg` accepts canonical paths.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn ffmpeg_local_output_arg(path: &Path) -> String {
    let raw = path.display().to_string();
    #[cfg(windows)]
    if let Some(rest) = raw.strip_prefix(r"\\?\")
        && rest.len() >= 3
        && rest.as_bytes()[0].is_ascii_alphabetic()
        && &rest.as_bytes()[1..3] == br":\"
    {
        return rest.to_owned();
    }
    if path.is_relative() && !raw.starts_with("./") && !raw.starts_with(".\\") {
        let first = raw.split(['/', '\\']).next().unwrap_or("");
        let needs_prefix = raw.starts_with('-')
            || has_url_scheme_prefix(&raw)
            || (!cfg!(windows) && first.contains(':'));
        if needs_prefix {
            return format!("./{raw}");
        }
    }
    raw
}

fn is_reserved_device_name(stem: &str) -> bool {
    let base = stem.split('.').next().unwrap_or(stem);
    matches!(
        base.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn format_allowed_extensions(allowed_exts: &[&str]) -> String {
    match allowed_exts {
        [] => String::new(),
        [only] => format!(".{only}"),
        [a, b] => format!(".{a} or .{b}"),
        many => {
            let mut out = String::new();
            for (idx, ext) in many.iter().enumerate() {
                if idx > 0 {
                    out.push_str(if idx + 1 == many.len() { ", or " } else { ", " });
                }
                out.push('.');
                out.push_str(ext);
            }
            out
        }
    }
}

/// Validates an `--inspect-socket` output file path (`record.start`, `snap`, `capture.save`)
/// against empty strings, NUL/control characters, `..` traversal, UNC/device/verbatim prefixes,
/// drive-relative paths, URL/protocol prefixes, reserved device names, and disallowed extensions.
pub(crate) fn validate_output_path(
    raw: &str,
    method: &str,
    allowed_exts: &[&str],
) -> Result<(PathBuf, String), String> {
    if raw.is_empty() {
        return Err(format!("{method} \"path\" must be non-empty"));
    }
    if raw.contains('\0') {
        return Err(format!("{method} \"path\" must not contain NUL bytes"));
    }
    if raw.chars().any(char::is_control) {
        return Err(format!(
            "{method} \"path\" must not contain control characters"
        ));
    }
    if raw.starts_with(r"\\?\")
        || raw.starts_with(r"\\.\")
        || raw.starts_with("//?/")
        || raw.starts_with("//./")
        || raw.starts_with(r"\\")
    {
        return Err(format!(
            "{method} \"path\" must not use a device or UNC path: {raw:?}"
        ));
    }
    if raw.split(['/', '\\']).any(|seg| seg == "..") {
        return Err(format!(
            "{method} \"path\" must not contain parent-directory (..) traversal: {raw:?}"
        ));
    }
    let path = Path::new(raw);
    let mut has_prefix = false;
    let mut has_root = false;
    for comp in path.components() {
        match comp {
            Component::ParentDir => {
                return Err(format!(
                    "{method} \"path\" must not contain parent-directory (..) traversal: {raw:?}"
                ));
            }
            Component::Prefix(prefix) => {
                if !matches!(prefix.kind(), Prefix::Disk(_)) {
                    return Err(format!(
                        "{method} \"path\" must not use a device or UNC prefix: {raw:?}"
                    ));
                }
                has_prefix = true;
            }
            Component::RootDir => has_root = true,
            #[cfg(windows)]
            Component::Normal(seg) => {
                if seg.to_string_lossy().contains(':') {
                    return Err(format!(
                        "{method} \"path\" must not contain alternate data stream colons: {raw:?}"
                    ));
                }
            }
            _ => {}
        }
    }
    if has_prefix && !has_root {
        return Err(format!(
            "{method} \"path\" must not be a drive-relative path: {raw:?}"
        ));
    }
    if !has_prefix && has_url_scheme_prefix(raw) {
        return Err(format!(
            "{method} \"path\" must be a local file path, not a URL or protocol prefix: {raw:?}"
        ));
    }
    if raw.ends_with('/') || raw.ends_with('\\') {
        return Err(format!(
            "{method} \"path\" must name a file, not a directory: {raw:?}"
        ));
    }
    let Some(stem) = path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
    else {
        return Err(format!(
            "{method} \"path\" must have a non-empty file name: {raw:?}"
        ));
    };
    if stem == "." || stem == ".." || is_reserved_device_name(stem) {
        return Err(format!("{method} \"path\" has invalid file name: {raw:?}"));
    }
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return Err(format!(
            "{method} \"path\" must end with {}",
            format_allowed_extensions(allowed_exts)
        ));
    };
    let lower = ext.to_ascii_lowercase();
    if !allowed_exts.iter().any(|allowed| *allowed == lower) {
        return Err(format!(
            "{method} \"path\" extension .{ext} is unsupported; use {}",
            format_allowed_extensions(allowed_exts)
        ));
    }
    Ok((path.to_path_buf(), lower))
}

/// Validates a live recording output path against traversal, control characters, URL prefixes,
/// device paths, and unsupported extensions.
pub(crate) fn validate_recording_path(raw: &str) -> Result<(PathBuf, RecordFormat), String> {
    let (path, ext) = validate_output_path(raw, "record.start", &["mp4", "mov", "webm", "gif"])?;
    let Some(format) = RecordFormat::from_extension(&ext) else {
        return Err(format!(
            "record.start \"path\" extension .{ext} is unsupported; use .mp4, .mov, .webm, or .gif"
        ));
    };
    Ok((path, format))
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(feature = "tooling", feature = "hot", debug_assertions, test)), allow(dead_code))]
#[cfg_attr(target_os = "android", allow(dead_code))]
fn is_symlink_or_reparse(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(feature = "tooling", feature = "hot", debug_assertions, test)), allow(dead_code))]
#[cfg_attr(target_os = "android", allow(dead_code))]
fn check_output_target_inner(
    path: &Path,
    method: &str,
) -> Result<(PathBuf, Vec<std::ffi::OsString>, std::ffi::OsString), String> {
    for comp in path.components() {
        match comp {
            Component::ParentDir => {
                return Err(format!(
                    "{method} \"path\" must not contain parent-directory (..) traversal: {}",
                    path.display()
                ));
            }
            Component::Prefix(prefix)
                if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) =>
            {
                return Err(format!(
                    "{method} \"path\" must not use a device or UNC prefix: {}",
                    path.display()
                ));
            }
            _ => {}
        }
    }
    let raw_cwd = std::env::current_dir().ok();
    let canon_cwd = raw_cwd.as_ref().and_then(|d| std::fs::canonicalize(d).ok());
    let raw_temp = std::env::temp_dir();
    let canon_temp = std::fs::canonicalize(&raw_temp).ok();
    if canon_cwd.is_none() && canon_temp.is_none() {
        return Err(format!(
            "{method} could not determine allowed output directories"
        ));
    }

    // Start component walks after OS-managed allowed root prefixes (e.g. macOS `/var` ->
    // `/private/var` inside `temp_dir()`) while checking every component inside those roots
    // and every component of paths outside them with `symlink_metadata`.
    let (base, tail): (PathBuf, PathBuf) = if path.is_relative() && !path.has_root() {
        let Some(base) = canon_cwd.clone() else {
            return Err(format!(
                "{method} could not resolve current working directory"
            ));
        };
        (base, path.to_path_buf())
    } else {
        let mut matched: Option<(usize, PathBuf, PathBuf)> = None;
        let candidates = [
            canon_cwd.as_deref().map(|c| (c, c)),
            canon_temp.as_deref().map(|c| (c, c)),
            raw_cwd.as_deref().zip(canon_cwd.as_deref()),
            canon_temp.as_deref().map(|c| (raw_temp.as_path(), c)),
        ];
        for (prefix, canon_base) in candidates.into_iter().flatten() {
            if let Ok(rest) = path.strip_prefix(prefix) {
                let depth = prefix.components().count();
                if matched.as_ref().is_none_or(|(best, _, _)| depth > *best) {
                    matched = Some((depth, canon_base.to_path_buf(), rest.to_path_buf()));
                }
            }
        }
        match matched {
            Some((_, canon_base, rest)) => (canon_base, rest),
            None => (PathBuf::new(), path.to_path_buf()),
        }
    };

    let components: Vec<Component<'_>> = tail
        .components()
        .filter(|c| !matches!(c, Component::CurDir))
        .collect();
    if components.is_empty() {
        return Err(format!(
            "{method} output path {} must name a file inside the allowed directory",
            path.display()
        ));
    }

    let mut cur = base.clone();
    let mut deepest_existing = (!base.as_os_str().is_empty()).then_some(base);
    let last_idx = components.len() - 1;
    let mut first_missing_idx = components.len();
    for (idx, comp) in components.iter().enumerate() {
        cur.push(comp.as_os_str());
        if matches!(comp, Component::Prefix(_) | Component::RootDir) {
            deepest_existing = Some(cur.clone());
            continue;
        }
        let is_leaf = idx == last_idx;
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if is_symlink_or_reparse(&meta) {
                    return Err(format!(
                        "{method} refuses symlink path component {}",
                        cur.display()
                    ));
                }
                if is_leaf {
                    if meta.is_dir() {
                        return Err(format!(
                            "{method} output path {} is a directory",
                            path.display()
                        ));
                    }
                    return Err(format!(
                        "{method} refuses to overwrite existing file {}",
                        path.display()
                    ));
                }
                if !meta.is_dir() {
                    return Err(format!(
                        "{method} parent {} is not a directory",
                        cur.display()
                    ));
                }
                deepest_existing = Some(cur.clone());
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                first_missing_idx = idx;
                break;
            }
            Err(err) => return Err(format!("failed to inspect {}: {err}", cur.display())),
        }
    }

    let Some(existing_dir) = deepest_existing else {
        return Err(format!(
            "{method} output path {} has no existing parent directory",
            path.display()
        ));
    };
    let canon_parent = std::fs::canonicalize(&existing_dir).map_err(|err| {
        format!(
            "failed to canonicalize parent {}: {err}",
            existing_dir.display()
        )
    })?;
    let inside_cwd = canon_cwd
        .as_deref()
        .is_some_and(|root| canon_parent.starts_with(root));
    let inside_temp = canon_temp
        .as_deref()
        .is_some_and(|root| canon_parent.starts_with(root));
    if !inside_cwd && !inside_temp {
        return Err(format!(
            "{method} output path {} must be inside the current working directory or temp directory",
            path.display()
        ));
    }

    let Component::Normal(leaf) = components[last_idx] else {
        return Err(format!(
            "{method} output path {} must end with a file name",
            path.display()
        ));
    };
    let mut missing_dirs = Vec::new();
    if first_missing_idx < last_idx {
        for comp in &components[first_missing_idx..last_idx] {
            let Component::Normal(seg) = comp else {
                return Err(format!(
                    "{method} output path {} has invalid parent component",
                    path.display()
                ));
            };
            missing_dirs.push((*seg).to_os_string());
        }
    }
    Ok((canon_parent, missing_dirs, leaf.to_os_string()))
}

/// Validates that `path` has no symlink components anywhere along its existing ancestor chain,
/// does not already exist (refusing to overwrite existing files, symlinks, or directories),
/// and resolves strictly inside either `std::env::current_dir()` or `std::env::temp_dir()`.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(feature = "tooling", feature = "hot", debug_assertions, test)), allow(dead_code))]
#[cfg_attr(target_os = "android", allow(dead_code))]
pub(crate) fn check_output_target_for(path: &Path, method: &str) -> Result<(), String> {
    check_output_target_inner(path, method).map(|_| ())
}

/// Recording-specific shorthand for [`check_output_target_for`].
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) fn check_output_target(path: &Path) -> Result<(), String> {
    check_output_target_for(path, "record.start")
}

/// Validates `path`, creates any missing subdirectories step-by-step without traversing symlinks,
/// re-validates the complete parent chain, and returns the canonical absolute target file path.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(feature = "tooling", feature = "hot", debug_assertions, test)), allow(dead_code))]
#[cfg_attr(target_os = "android", allow(dead_code))]
pub(crate) fn prepare_guarded_output_path(path: &Path, method: &str) -> Result<PathBuf, String> {
    let (mut dir, missing_dirs, leaf) = check_output_target_inner(path, method)?;
    for seg in &missing_dirs {
        dir.push(seg);
        match std::fs::create_dir(&dir) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                let meta = std::fs::symlink_metadata(&dir).map_err(|e| {
                    format!("failed to inspect {}: {e}", dir.display())
                })?;
                if is_symlink_or_reparse(&meta) {
                    return Err(format!(
                        "{method} refuses symlink path component {}",
                        dir.display()
                    ));
                }
                if !meta.is_dir() {
                    return Err(format!(
                        "{method} parent {} is not a directory",
                        dir.display()
                    ));
                }
            }
            Err(err) => {
                return Err(format!(
                    "{method} failed to create directory {}: {err}",
                    dir.display()
                ));
            }
        }
    }
    let candidate = dir.join(&leaf);
    let (final_parent, still_missing, final_leaf) = check_output_target_inner(&candidate, method)?;
    if !still_missing.is_empty() {
        return Err(format!(
            "{method} parent directory disappeared while preparing {}",
            path.display()
        ));
    }
    Ok(final_parent.join(final_leaf))
}

/// Writes `bytes` to `path` after enforcing the full output path guard and opening the target
/// atomically with `create_new(true)` (plus `O_NOFOLLOW` on Unix) so the check cannot race the
/// write, existing files are never overwritten, and symlinks are never followed.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(feature = "tooling", feature = "hot", debug_assertions, test)), allow(dead_code))]
#[cfg_attr(target_os = "android", allow(dead_code))]
pub(crate) fn write_guarded_file(path: &Path, bytes: &[u8], method: &str) -> Result<(), String> {
    let target = prepare_guarded_output_path(path, method)?;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = opts.open(&target).map_err(|err| {
        if err.kind() == std::io::ErrorKind::AlreadyExists {
            format!("{method} refuses to overwrite existing file {}", path.display())
        } else {
            format!("{method} failed to create {}: {err}", path.display())
        }
    })?;
    if let Err(err) = std::io::Write::write_all(&mut file, bytes) {
        drop(file);
        std::fs::remove_file(&target).ok();
        return Err(format!("{method} failed to write {}: {err}", path.display()));
    }
    Ok(())
}