//! Output path validation and filesystem target guards for live `--inspect-socket` recordings.

use std::path::{Component, Path, PathBuf};

use super::RecordFormat;

/// Validates a live recording output path against traversal, control characters, and unsupported
/// extensions.
pub(crate) fn validate_recording_path(raw: &str) -> Result<(PathBuf, RecordFormat), String> {
    if raw.is_empty() {
        return Err("record.start \"path\" must be non-empty".into());
    }
    if raw.contains('\0') {
        return Err("record.start \"path\" must not contain NUL bytes".into());
    }
    if raw.chars().any(char::is_control) {
        return Err("record.start \"path\" must not contain control characters".into());
    }
    if raw.split(['/', '\\']).any(|seg| seg == "..") {
        return Err(format!(
            "record.start \"path\" must not contain parent-directory (..) traversal: {raw:?}"
        ));
    }
    let path = Path::new(raw);
    let mut has_prefix = false;
    let mut has_root = false;
    for comp in path.components() {
        match comp {
            Component::ParentDir => {
                return Err(format!(
                    "record.start \"path\" must not contain parent-directory (..) traversal: {raw:?}"
                ));
            }
            Component::Prefix(_) => has_prefix = true,
            Component::RootDir => has_root = true,
            _ => {}
        }
    }
    if has_prefix && !has_root {
        return Err(format!(
            "record.start \"path\" must not be a drive-relative path: {raw:?}"
        ));
    }
    if raw.ends_with('/') || raw.ends_with('\\') {
        return Err(format!(
            "record.start \"path\" must name a file, not a directory: {raw:?}"
        ));
    }
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()).filter(|s| !s.is_empty()) else {
        return Err(format!(
            "record.start \"path\" must have a non-empty file name: {raw:?}"
        ));
    };
    if stem == "." || stem == ".." {
        return Err(format!("record.start \"path\" has invalid file name: {raw:?}"));
    }
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return Err("record.start \"path\" must end with .mp4, .mov, .webm, or .gif".into());
    };
    let Some(format) = RecordFormat::from_extension(ext) else {
        return Err(format!(
            "record.start \"path\" extension .{ext} is unsupported; use .mp4, .mov, .webm, or .gif"
        ));
    };
    Ok((path.to_path_buf(), format))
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

/// Validates that `path` has no symlink components anywhere along its existing ancestor chain,
/// does not already exist (refusing to overwrite existing files, symlinks, or directories),
/// and resolves strictly inside either `std::env::current_dir()` or `std::env::temp_dir()`.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(feature = "tooling", feature = "hot", debug_assertions, test)), allow(dead_code))]
#[cfg_attr(target_os = "android", allow(dead_code))]
pub(crate) fn check_output_target(path: &Path) -> Result<(), String> {
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(format!(
            "record.start \"path\" must not contain parent-directory (..) traversal: {}",
            path.display()
        ));
    }
    let raw_cwd = std::env::current_dir().ok();
    let canon_cwd = raw_cwd.as_ref().and_then(|d| std::fs::canonicalize(d).ok());
    let raw_temp = std::env::temp_dir();
    let canon_temp = std::fs::canonicalize(&raw_temp).ok();
    if canon_cwd.is_none() && canon_temp.is_none() {
        return Err("record.start could not determine allowed output directories".into());
    }

    // Start component walks after OS-managed allowed root prefixes (e.g. macOS `/var` ->
    // `/private/var` inside `temp_dir()`) while checking every component inside those roots
    // and every component of paths outside them with `symlink_metadata`.
    let (base, tail): (PathBuf, PathBuf) = if path.is_relative() && !path.has_root() {
        let Some(base) = canon_cwd.clone() else {
            return Err("record.start could not resolve current working directory".into());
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
            "record.start output path {} must name a file inside the allowed directory",
            path.display()
        ));
    }

    let mut cur = base.clone();
    let mut deepest_existing = (!base.as_os_str().is_empty()).then_some(base);
    let last_idx = components.len() - 1;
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
                        "record.start refuses symlink path component {}",
                        cur.display()
                    ));
                }
                if is_leaf {
                    if meta.is_dir() {
                        return Err(format!(
                            "record.start output path {} is a directory",
                            path.display()
                        ));
                    }
                    return Err(format!(
                        "record.start refuses to overwrite existing file {}",
                        path.display()
                    ));
                }
                if !meta.is_dir() {
                    return Err(format!(
                        "record.start parent {} is not a directory",
                        cur.display()
                    ));
                }
                deepest_existing = Some(cur.clone());
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
            Err(err) => return Err(format!("failed to inspect {}: {err}", cur.display())),
        }
    }

    let Some(existing_dir) = deepest_existing else {
        return Err(format!(
            "record.start output path {} has no existing parent directory",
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
            "record.start output path {} must be inside the current working directory or temp directory",
            path.display()
        ));
    }
    Ok(())
}
