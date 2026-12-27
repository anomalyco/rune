//! Unicode-normalized case-folded path keys and on-disk symlink chain confinement shared by
//! [`crate::tar_zst`] and [`crate::delta`].

#![forbid(unsafe_code)]

#[cfg(unix)]
use std::collections::VecDeque;
#[cfg(unix)]
use std::ffi::OsString;
#[cfg(unix)]
use std::io;
#[cfg(any(unix, feature = "delta"))]
use std::path::Path;
#[cfg(unix)]
use std::path::Component;

/// Maximum UTF-8 byte length permitted for a single relative archive or patch path.
pub(crate) const MAX_REL_PATH_BYTES: usize = 4_096;
/// Maximum number of `'/'`-separated components permitted in a relative archive or patch path.
pub(crate) const MAX_REL_PATH_DEPTH: usize = 64;

/// Maximum number of symlink dereferences permitted while resolving a chain (matches POSIX `SYMLOOP_MAX`).
#[cfg(unix)]
pub(crate) const MAX_SYMLINK_HOPS: usize = 40;
/// Maximum number of path-component steps permitted while resolving a chain.
#[cfg(unix)]
pub(crate) const MAX_CHAIN_STEPS: usize = 2048;

/// Single-character Unicode `CaseFolding.txt` status `C` foldings missed by `char::to_lowercase`
/// (following `crates/rune-kit-core/src/search.rs::fold_single` and
/// `crates/rune-markdown/src/util.rs`).
#[cfg(any(unix, feature = "delta"))]
fn fold_single(c: char) -> char {
    match c {
        '\u{00B5}' => '\u{03BC}',
        '\u{017F}' => 's',
        '\u{0345}' | '\u{1FBE}' => '\u{03B9}',
        '\u{03C2}' => '\u{03C3}',
        '\u{03D0}' => '\u{03B2}',
        '\u{03D1}' => '\u{03B8}',
        '\u{03D5}' => '\u{03C6}',
        '\u{03D6}' => '\u{03C0}',
        '\u{03F0}' => '\u{03BA}',
        '\u{03F1}' => '\u{03C1}',
        '\u{03F5}' => '\u{03B5}',
        '\u{1C80}' => '\u{0432}',
        '\u{1C81}' => '\u{0434}',
        '\u{1C82}' => '\u{043E}',
        '\u{1C83}' => '\u{0441}',
        '\u{1C84}' | '\u{1C85}' => '\u{0442}',
        '\u{1C86}' => '\u{044A}',
        '\u{1C87}' => '\u{0463}',
        '\u{1C88}' => '\u{A64B}',
        _ => c,
    }
}

/// Appends the case-folded, UAX #15 NFD-normalized form of a single path segment to `out`.
///
/// Matches both case-insensitive and normalization-insensitive filesystems (such as macOS APFS,
/// where `"caf\u{00e9}"` NFC and `"cafe\u{0301}"` NFD refer to the same directory entry).
#[cfg(any(unix, feature = "delta"))]
pub(crate) fn fold_segment_into(seg: &str, out: &mut String) {
    if seg.is_ascii() {
        let start = out.len();
        out.push_str(seg);
        out[start..].make_ascii_lowercase();
        return;
    }
    let nfd = rune_unicode::to_nfd(seg);
    let mut lowered = String::with_capacity(nfd.len());
    for ch in nfd.chars() {
        for lc in ch.to_lowercase() {
            lowered.push(fold_single(lc));
        }
    }
    out.push_str(&rune_unicode::to_nfd(&lowered));
}

/// Returns the `'/'`-joined case-folded + NFD-normalized key for a sequence of path segments.
#[cfg(all(unix, feature = "tar-zst"))]
pub(crate) fn fold_segments(segments: &[String]) -> String {
    let cap = segments.iter().map(String::len).sum::<usize>() + segments.len().saturating_sub(1);
    let mut out = String::with_capacity(cap);
    for (i, seg) in segments.iter().enumerate() {
        if i > 0 {
            out.push('/');
        }
        fold_segment_into(seg, &mut out);
    }
    out
}

/// Writes the `'/'`-joined case-folded + NFD-normalized key for a slash-delimited relative path
/// into `out` (clearing `out` first).
#[cfg(feature = "delta")]
pub(crate) fn fold_rel_path_into(path: &str, out: &mut String) {
    out.clear();
    if path.is_ascii() {
        out.push_str(path);
        out.make_ascii_lowercase();
        return;
    }
    for (i, seg) in path.split('/').enumerate() {
        if i > 0 {
            out.push('/');
        }
        fold_segment_into(seg, out);
    }
}

/// Returns the `'/'`-joined case-folded + NFD-normalized key for a slash-delimited relative path.
#[cfg(feature = "delta")]
pub(crate) fn fold_rel_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    fold_rel_path_into(path, &mut out);
    out
}

#[cfg(unix)]
pub(crate) enum OnDiskChainError {
    EscapesRoot,
    TooManyHops,
    TooManySteps,
    Io(io::Error),
}

#[cfg(unix)]
enum PathStep {
    Parent,
    Normal(OsString),
}

#[cfg(unix)]
fn push_rel_components(path: &Path, out: &mut Vec<PathStep>) -> Result<(), OnDiskChainError> {
    out.clear();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => out.push(PathStep::Parent),
            Component::Normal(seg) => out.push(PathStep::Normal(seg.to_os_string())),
            Component::RootDir | Component::Prefix(_) => {
                return Err(OnDiskChainError::EscapesRoot);
            }
        }
    }
    Ok(())
}

/// Resolves `rel_from_root` component-by-component beneath an already-canonicalized real directory
/// `confine_root`, following symlinks on disk via `symlink_metadata` + `read_link` so the host
/// filesystem performs every lookup (including APFS case-insensitive and NFC/NFD-insensitive
/// lookups) and dangling targets whose final components do not exist yet are still confined.
#[cfg(unix)]
pub(crate) fn validate_on_disk_symlink_chain(
    confine_root: &Path,
    rel_from_root: &Path,
) -> Result<(), OnDiskChainError> {
    let mut step_scratch = Vec::new();
    push_rel_components(rel_from_root, &mut step_scratch)?;
    let mut pending: VecDeque<PathStep> = step_scratch.drain(..).collect();
    let mut cur = confine_root.to_path_buf();
    let mut missing_depth = 0usize;
    let mut hops = 0usize;
    let mut steps = 0usize;

    while let Some(step) = pending.pop_front() {
        steps += 1;
        if steps > MAX_CHAIN_STEPS {
            return Err(OnDiskChainError::TooManySteps);
        }
        match step {
            PathStep::Parent => {
                if missing_depth > 0 {
                    cur.pop();
                    missing_depth -= 1;
                } else if cur == confine_root || !cur.pop() || !cur.starts_with(confine_root) {
                    return Err(OnDiskChainError::EscapesRoot);
                }
            }
            PathStep::Normal(seg) => {
                if missing_depth > 0 {
                    cur.push(seg);
                    missing_depth += 1;
                    continue;
                }
                let next = cur.join(&seg);
                match std::fs::symlink_metadata(&next) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        hops += 1;
                        if hops > MAX_SYMLINK_HOPS {
                            return Err(OnDiskChainError::TooManyHops);
                        }
                        let target = std::fs::read_link(&next).map_err(OnDiskChainError::Io)?;
                        if target.as_os_str().is_empty() {
                            return Err(OnDiskChainError::EscapesRoot);
                        }
                        push_rel_components(&target, &mut step_scratch)?;
                        for tstep in step_scratch.drain(..).rev() {
                            pending.push_front(tstep);
                        }
                    }
                    Ok(_) => {
                        cur = next;
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                        ) =>
                    {
                        cur = next;
                        missing_depth = 1;
                    }
                    Err(e) => return Err(OnDiskChainError::Io(e)),
                }
            }
        }
    }

    if !cur.starts_with(confine_root) {
        return Err(OnDiskChainError::EscapesRoot);
    }
    if missing_depth == 0
        && let Ok(canon_target) = std::fs::canonicalize(&cur)
        && !canon_target.starts_with(confine_root)
    {
        return Err(OnDiskChainError::EscapesRoot);
    }
    Ok(())
}

/// Validates every created symlink beneath `out_dir` on disk (including dangling targets).
#[cfg(all(unix, feature = "delta"))]
pub(crate) fn validate_on_disk_symlinks(
    out_dir: &Path,
    symlinks: &[(&str, &str)],
) -> Result<(), String> {
    if symlinks.is_empty() {
        return Ok(());
    }
    let canon_out = std::fs::canonicalize(out_dir)
        .map_err(|e| format!("could not canonicalize output root: {e}"))?;
    for &(path, _) in symlinks {
        match validate_on_disk_symlink_chain(&canon_out, Path::new(path)) {
            Ok(()) => {}
            Err(OnDiskChainError::EscapesRoot) => {
                return Err(format!("symlink {path} escapes bundle root on disk"));
            }
            Err(OnDiskChainError::TooManyHops) => {
                return Err(format!(
                    "symlink {path} exceeds max resolution depth ({MAX_SYMLINK_HOPS})"
                ));
            }
            Err(OnDiskChainError::TooManySteps) => {
                return Err(format!(
                    "symlink {path} exceeds max resolution steps ({MAX_CHAIN_STEPS})"
                ));
            }
            Err(OnDiskChainError::Io(e)) => {
                return Err(format!("could not inspect symlink chain {path}: {e}"));
            }
        }
    }
    Ok(())
}

#[cfg(all(not(unix), feature = "delta"))]
pub(crate) fn validate_on_disk_symlinks(
    _out_dir: &Path,
    _symlinks: &[(&str, &str)],
) -> Result<(), String> {
    Ok(())
}
