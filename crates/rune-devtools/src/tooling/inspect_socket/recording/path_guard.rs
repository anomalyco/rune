//! Output path validation, filesystem target guards, and race-free guarded file writes for
//! `--inspect-socket` (`record.start`, `snap`, and `capture.save`).

use std::path::{Component, Path, PathBuf, Prefix};

use super::RecordFormat;

/// Whether `raw` begins with a URL / `ffmpeg` protocol prefix (e.g. `file:`, `http:`, `tcp:`)
/// before any path separator. Single-letter Windows drive prefixes (`C:`) are excluded.
#[doc(hidden)] pub fn has_url_scheme_prefix(raw: &str) -> bool {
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
#[doc(hidden)] pub fn ffmpeg_local_output_arg(path: &Path) -> String {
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
            return ["./", raw.as_str()].concat();
        }
    }
    raw
}

fn is_reserved_device_name(stem: &str) -> bool {
    let base = stem.split('.').next().unwrap_or(stem);
    if base.eq_ignore_ascii_case("CON")
        || base.eq_ignore_ascii_case("PRN")
        || base.eq_ignore_ascii_case("AUX")
        || base.eq_ignore_ascii_case("NUL")
    {
        return true;
    }
    let bytes = base.as_bytes();
    bytes.len() == 4
        && matches!(bytes[3], b'1'..=b'9')
        && (bytes[..3].eq_ignore_ascii_case(b"COM") || bytes[..3].eq_ignore_ascii_case(b"LPT"))
}

fn format_allowed_extensions(allowed_exts: &[&str]) -> String {
    match allowed_exts {
        [] => String::new(),
        [only] => [".", *only].concat(),
        [a, b] => [".", *a, " or .", *b].concat(),
        many => {
            // Each entry adds ".ext" and at most ", or ".
            let mut out = String::with_capacity(many.iter().map(|ext| ext.len() + 6).sum());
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

/// `{method} "path" {what}: {raw:?}`, the rejection shared by [`validate_output_path`]'s checks.
#[cold]
#[inline(never)]
fn path_err(method: &str, what: &str, raw: &str) -> String {
    format!("{method} \"path\" {what}: {raw:?}")
}

/// Validates an `--inspect-socket` output file path (`record.start`, `snap`, `capture.save`)
/// against empty strings, NUL/control characters, `..` traversal, UNC/device/verbatim prefixes,
/// drive-relative paths, URL/protocol prefixes, reserved device names, and disallowed extensions.
#[doc(hidden)] pub fn validate_output_path(
    raw: &str,
    method: &str,
    allowed_exts: &[&str],
) -> Result<(PathBuf, String), String> {
    if raw.is_empty() {
        return Err([method, " \"path\" must be non-empty"].concat());
    }
    if raw.contains('\0') {
        return Err([method, " \"path\" must not contain NUL bytes"].concat());
    }
    if raw.chars().any(char::is_control) {
        return Err([method, " \"path\" must not contain control characters"].concat());
    }
    if raw.starts_with(r"\\?\")
        || raw.starts_with(r"\\.\")
        || raw.starts_with("//?/")
        || raw.starts_with("//./")
        || raw.starts_with(r"\\")
    {
        return Err(path_err(method, "must not use a device or UNC path", raw));
    }
    if raw.split(['/', '\\']).any(|seg| seg == "..") {
        return Err(path_err(method, "must not contain parent-directory (..) traversal", raw));
    }
    let path = Path::new(raw);
    let mut has_prefix = false;
    let mut has_root = false;
    for comp in path.components() {
        match comp {
            Component::ParentDir => {
                return Err(path_err(method, "must not contain parent-directory (..) traversal", raw));
            }
            Component::Prefix(prefix) => {
                if !matches!(prefix.kind(), Prefix::Disk(_)) {
                    return Err(path_err(method, "must not use a device or UNC prefix", raw));
                }
                has_prefix = true;
            }
            Component::RootDir => has_root = true,
            #[cfg(windows)]
            Component::Normal(seg) => {
                if seg.to_string_lossy().contains(':') {
                    return Err(path_err(method, "must not contain alternate data stream colons", raw));
                }
            }
            _ => {}
        }
    }
    if has_prefix && !has_root {
        return Err(path_err(method, "must not be a drive-relative path", raw));
    }
    if !has_prefix && has_url_scheme_prefix(raw) {
        return Err(path_err(method, "must be a local file path, not a URL or protocol prefix", raw));
    }
    if raw.ends_with('/') || raw.ends_with('\\') {
        return Err(path_err(method, "must name a file, not a directory", raw));
    }
    let Some(stem) = path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
    else {
        return Err(path_err(method, "must have a non-empty file name", raw));
    };
    if stem == "." || stem == ".." || is_reserved_device_name(stem) {
        return Err(path_err(method, "has invalid file name", raw));
    }
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return Err(format!(
            "{method} \"path\" must end with {}",
            format_allowed_extensions(allowed_exts)
        ));
    };
    let Some(&canonical) = allowed_exts.iter().find(|allowed| ext.eq_ignore_ascii_case(allowed))
    else {
        return Err(format!(
            "{method} \"path\" extension .{ext} is unsupported; use {}",
            format_allowed_extensions(allowed_exts)
        ));
    };
    Ok((path.to_path_buf(), canonical.to_owned()))
}

/// Validates a live recording output path against traversal, control characters, URL prefixes,
/// device paths, and unsupported extensions.
#[doc(hidden)] pub fn validate_recording_path(raw: &str) -> Result<(PathBuf, RecordFormat), String> {
    let (path, ext) = validate_output_path(raw, "record.start", &["mp4", "mov", "webm", "gif"])?;
    let Some(format) = RecordFormat::from_extension(&ext) else {
        return Err(format!(
            "record.start \"path\" extension .{ext} is unsupported; use .mp4, .mov, .webm, or .gif"
        ));
    };
    Ok((path, format))
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")), allow(dead_code))]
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
#[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")), allow(dead_code))]
#[cfg_attr(target_os = "android", allow(dead_code))]
fn allowed_output_roots() -> (Option<PathBuf>, Vec<(PathBuf, PathBuf)>) {
    let mut roots = Vec::with_capacity(6);
    let raw_cwd = std::env::current_dir().ok();
    let canon_cwd = raw_cwd.as_ref().and_then(|d| std::fs::canonicalize(d).ok());
    if let Some(canon) = canon_cwd.as_ref() {
        roots.push((canon.clone(), canon.clone()));
        if let Some(raw) = raw_cwd.as_ref()
            && raw != canon
        {
            roots.push((raw.clone(), canon.clone()));
        }
    }
    let raw_temp = std::env::temp_dir();
    if let Ok(canon_temp) = std::fs::canonicalize(&raw_temp) {
        roots.push((canon_temp.clone(), canon_temp.clone()));
        if raw_temp != canon_temp {
            roots.push((raw_temp, canon_temp));
        }
    }
    // On macOS, `/tmp` is an OS-managed SIP symlink to `/private/tmp` even when `TMPDIR` points
    // `std::env::temp_dir()` at `/var/folders/.../T/`. Match `/tmp` as an allowed temp root while
    // still strictly enforcing zero symlinks on every component below `/private/tmp`.
    #[cfg(target_os = "macos")]
    {
        let mac_tmp = Path::new("/tmp");
        let mac_private_tmp = Path::new("/private/tmp");
        if let Ok(canon_tmp) = std::fs::canonicalize(mac_tmp)
            && canon_tmp == mac_private_tmp
        {
            if !roots.iter().any(|(raw, _)| raw.as_path() == canon_tmp.as_path()) {
                roots.push((canon_tmp.clone(), canon_tmp.clone()));
            }
            if !roots.iter().any(|(raw, _)| raw.as_path() == mac_tmp) {
                roots.push((mac_tmp.to_path_buf(), canon_tmp));
            }
        }
    }
    (canon_cwd, roots)
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")), allow(dead_code))]
#[cfg_attr(target_os = "android", allow(dead_code))]
fn check_output_target_with_roots(
    path: &Path,
    method: &str,
    canon_cwd: Option<&Path>,
    roots: &[(PathBuf, PathBuf)],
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
    if roots.is_empty() {
        return Err(format!(
            "{method} could not determine allowed output directories"
        ));
    }

    // Match OS-managed allowed root prefixes first (e.g. macOS `/var` -> `/private/var` inside
    // `temp_dir()` and `/tmp` -> `/private/tmp`), then check every component strictly below the
    // matched root with `symlink_metadata`.
    let (base, tail): (PathBuf, PathBuf) = if path.is_relative() && !path.has_root() {
        let Some(base) = canon_cwd else {
            return Err(format!(
                "{method} could not resolve current working directory"
            ));
        };
        (base.to_path_buf(), path.to_path_buf())
    } else {
        let mut matched: Option<(usize, PathBuf, PathBuf)> = None;
        for (prefix, canon_base) in roots {
            if let Ok(rest) = path.strip_prefix(prefix) {
                let depth = prefix.components().count();
                if matched.as_ref().is_none_or(|(best, _, _)| depth > *best) {
                    matched = Some((depth, canon_base.clone(), rest.to_path_buf()));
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
    let inside_allowed = roots.iter().any(|(_, canon)| canon_parent.starts_with(canon));
    if !inside_allowed {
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

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")), allow(dead_code))]
#[cfg_attr(target_os = "android", allow(dead_code))]
fn check_output_target_inner(
    path: &Path,
    method: &str,
) -> Result<(PathBuf, Vec<std::ffi::OsString>, std::ffi::OsString), String> {
    let (canon_cwd, roots) = allowed_output_roots();
    check_output_target_with_roots(path, method, canon_cwd.as_deref(), &roots)
}

#[cfg(all(any(test, feature = "test-hooks"), unix, not(target_arch = "wasm32")))]
#[doc(hidden)] pub fn check_output_target_with_roots_for_test(
    path: &Path,
    method: &str,
    roots: &[(PathBuf, PathBuf)],
) -> Result<PathBuf, String> {
    let (mut dir, missing, leaf) = check_output_target_with_roots(path, method, None, roots)?;
    for seg in missing {
        dir.push(seg);
    }
    Ok(dir.join(leaf))
}

/// Validates that `path` has no symlink components anywhere along its existing ancestor chain,
/// does not already exist (refusing to overwrite existing files, symlinks, or directories),
/// and resolves strictly inside either `std::env::current_dir()` or `std::env::temp_dir()`.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")), allow(dead_code))]
#[cfg_attr(target_os = "android", allow(dead_code))]
#[doc(hidden)] pub fn check_output_target_for(path: &Path, method: &str) -> Result<(), String> {
    check_output_target_inner(path, method).map(|_| ())
}

/// Recording-specific shorthand for [`check_output_target_for`].
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
#[doc(hidden)] pub fn check_output_target(path: &Path) -> Result<(), String> {
    check_output_target_for(path, "record.start")
}

/// Validates `path`, creates any missing subdirectories step-by-step without traversing symlinks,
/// re-validates the complete parent chain, and returns the canonical absolute target file path.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")), allow(dead_code))]
#[cfg_attr(target_os = "android", allow(dead_code))]
#[doc(hidden)] pub fn prepare_guarded_output_path(path: &Path, method: &str) -> Result<PathBuf, String> {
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

/// Atomically reserves a brand-new output file at `path` after enforcing the full output path
/// guard, opening it with `create_new(true)` (plus `O_NOFOLLOW` on Unix) so no symlink swap or
/// overwrite race can occur between validation and open.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")), allow(dead_code))]
#[cfg_attr(target_os = "android", allow(dead_code))]
#[doc(hidden)] pub fn open_new_guarded_file(
    path: &Path,
    method: &str,
) -> Result<(PathBuf, std::fs::File), String> {
    let target = prepare_guarded_output_path(path, method)?;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts.open(&target).map_err(|err| {
        if err.kind() == std::io::ErrorKind::AlreadyExists {
            format!("{method} refuses to overwrite existing file {}", path.display())
        } else {
            format!("{method} failed to create {}: {err}", path.display())
        }
    })?;
    Ok((target, file))
}

/// Writes `bytes` to `path` after enforcing the full output path guard and opening the target
/// atomically with `create_new(true)` (plus `O_NOFOLLOW` on Unix) so the check cannot race the
/// write, existing files are never overwritten, and symlinks are never followed.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")), allow(dead_code))]
#[cfg_attr(target_os = "android", allow(dead_code))]
#[doc(hidden)] pub fn write_guarded_file(path: &Path, bytes: &[u8], method: &str) -> Result<(), String> {
    let (target, mut file) = open_new_guarded_file(path, method)?;
    if let Err(err) = std::io::Write::write_all(&mut file, bytes) {
        drop(file);
        std::fs::remove_file(&target).ok();
        return Err(format!("{method} failed to write {}: {err}", path.display()));
    }
    Ok(())
}

/// Fresh owner-only (`0o700` on Unix) temporary staging directory removed automatically on drop.
///
/// Used by `record.start` so `ffmpeg` encodes seekable containers (`.mp4 -movflags +faststart`,
/// `.mov`, `.webm`, `.gif`) inside a private directory unreachable by other local users before
/// bytes are copied into the already-open guarded destination file handle.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")), allow(dead_code))]
#[cfg_attr(target_os = "android", allow(dead_code))]
#[doc(hidden)] pub struct PrivateStagingDir {
    dir: PathBuf,
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")), allow(dead_code))]
#[cfg_attr(target_os = "android", allow(dead_code))]
impl PrivateStagingDir {
    #[doc(hidden)] pub fn create(prefix: &str) -> Result<Self, String> {
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::time::UNIX_EPOCH;

        static SEQ: AtomicU64 = AtomicU64::new(0);

        let raw_temp = std::env::temp_dir();
        let base = std::fs::canonicalize(&raw_temp).unwrap_or(raw_temp);
        let pid = std::process::id();
        #[cfg(unix)]
        let builder = {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = std::fs::DirBuilder::new();
            builder.mode(0o700);
            builder
        };
        #[cfg(not(unix))]
        let builder = std::fs::DirBuilder::new();
        for _ in 0..64 {
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let nanos = rune_core::time::system_now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos() as u64);
            let candidate = base.join(format!("{prefix}-{pid}-{seq}-{nanos:x}"));
            match builder.create(&candidate) {
                Ok(()) => return Ok(Self { dir: candidate }),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    return Err(format!(
                        "failed to create private staging directory {}: {err}",
                        candidate.display()
                    ));
                }
            }
        }
        Err("failed to allocate unique private staging directory".to_owned())
    }

    #[doc(hidden)] pub fn path(&self) -> &Path {
        &self.dir
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for PrivateStagingDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.dir).ok();
    }
}
