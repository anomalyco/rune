#![forbid(unsafe_code)]

//! Loads a standalone `wasm-bindgen` web build directory for `rune preview`'s interactive mode.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::CliError;
use crate::args::error_fmt;

use super::bundle::InteractiveInput;
use super::fs_safe::{ByteBudget, check_no_symlink_dir};
use super::io::{DirEntryKind, classify_dir_entry, read_named_file};
use super::manifest::{MAX_ASSET_DEPTH, MAX_ASSETS, is_safe_path_segment};

/// Recursively loads a standalone `wasm-bindgen` web build directory, rejecting symlinks and
/// junctions at every depth, validating every path segment (including trailing dots and Windows
/// reserved device names), preserving nested relative paths such as
/// `snippets/<hash>/src/platform/web/bridge.js`, and enforcing the running [`ByteBudget`].
pub(super) fn load_interactive_dir(
    dir: &Path,
    requires_jspi: bool,
    requires_webgpu: bool,
    supports_webgl2: bool,
    budget: &mut ByteBudget,
) -> Result<InteractiveInput, CliError> {
    check_no_symlink_dir(dir)
        .map_err(|e| error_fmt(format_args!("interactive directory invalid: {e}")))?;

    let max_depth = MAX_ASSET_DEPTH.saturating_sub(1);
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    collect_interactive_files(dir, "", 1, max_depth, &mut files)?;
    rune_core::sort::small_sort_unstable_by(&mut files, |a, b| a.0 < b.0);

    let wasm_candidates: Vec<(String, PathBuf)> = files
        .iter()
        .filter(|(rel, _)| !rel.contains('/') && rel.ends_with(".wasm"))
        .cloned()
        .collect();
    let (wasm_rel, wasm_path) = match wasm_candidates.as_slice() {
        [] => {
            return Err(error_fmt(format_args!(
                "interactive directory {} contains no top-level .wasm file",
                dir.display()
            )));
        }
        [single] => single.clone(),
        many => many
            .iter()
            .find(|(n, _)| n.ends_with("_bg.wasm"))
            .cloned()
            .ok_or_else(|| {
                error_fmt(format_args!(
                    "interactive directory {} contains multiple .wasm files without a unique *_bg.wasm entry",
                    dir.display()
                ))
            })?,
    };

    let stem_base = wasm_rel
        .strip_suffix("_bg.wasm")
        .or_else(|| wasm_rel.strip_suffix(".wasm"))
        .unwrap_or("story");
    let preferred_js = [stem_base, ".js"].concat();
    let top_js: Vec<(String, PathBuf)> = files
        .iter()
        .filter(|(rel, _)| !rel.contains('/') && (rel.ends_with(".js") || rel.ends_with(".mjs")))
        .cloned()
        .collect();
    let (js_rel, js_path) = top_js
        .iter()
        .find(|(n, _)| *n == preferred_js)
        .or_else(|| top_js.iter().find(|(n, _)| n == "index.js"))
        .or_else(|| (top_js.len() == 1).then(|| &top_js[0]))
        .cloned()
        .ok_or_else(|| {
            error_fmt(format_args!(
                "interactive directory {} is missing matching top-level JS entry module (expected {preferred_js})",
                dir.display()
            ))
        })?;

    // `media_type_for_path` types these as `application/wasm` and `text/javascript`.
    let wasm = read_named_file(wasm_rel.clone(), &wasm_path, budget)?;
    let entry_js = read_named_file(js_rel.clone(), &js_path, budget)?;

    let support_files = files
        .into_iter()
        .filter(|(rel, _)| *rel != wasm_rel && *rel != js_rel)
        .map(|(rel, path)| read_named_file(rel, &path, budget))
        .collect::<Result<Vec<_>, _>>()?;

    Ok(InteractiveInput {
        entry_js,
        wasm,
        support_files,
        requires_jspi,
        requires_webgpu,
        supports_webgl2,
    })
}

fn collect_interactive_files(
    dir: &Path,
    rel_prefix: &str,
    depth: usize,
    max_depth: usize,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), CliError> {
    if depth > max_depth {
        return Err(error_fmt(format_args!(
            "interactive directory nesting exceeds maximum depth {max_depth} at {}",
            dir.display()
        )));
    }
    let entries = fs::read_dir(dir)
        .map_err(|e| error_fmt(format_args!("failed to read {}: {e}", dir.display())))?;
    let mut children: Vec<(String, PathBuf, io::Result<DirEntryKind>)> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| {
            error_fmt(format_args!(
                "failed to read entry in {}: {e}",
                dir.display()
            ))
        })?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            return Err(error_fmt(format_args!(
                "non-UTF-8 entry name inside interactive dir: {}",
                entry.path().display()
            )));
        };
        if name.starts_with('.') {
            continue;
        }
        let kind = classify_dir_entry(&entry);
        children.push((name, entry.path(), kind));
    }
    rune_core::sort::small_sort_unstable_by(&mut children, |a, b| a.0 < b.0);

    for (name, path, kind) in children {
        let kind =
            kind.map_err(|e| error_fmt(format_args!("failed to stat {}: {e}", path.display())))?;
        if kind == DirEntryKind::SymlinkOrReparse {
            return Err(error_fmt(format_args!(
                "refusing to bundle symlink or junction inside interactive dir: {}",
                path.display()
            )));
        }
        let is_top = rel_prefix.is_empty();
        if kind == DirEntryKind::File
            && (name.ends_with(".map")
                || name.ends_with(".d.ts")
                || (is_top && (name == "index.html" || name == "manifest.json")))
        {
            continue;
        }
        if !is_safe_path_segment(&name, true) {
            return Err(error_fmt(format_args!(
                "unsafe path segment {name:?} inside interactive dir {}",
                path.display()
            )));
        }
        let rel = if is_top {
            name
        } else {
            [rel_prefix, "/", name.as_str()].concat()
        };
        if kind == DirEntryKind::Dir {
            collect_interactive_files(&path, &rel, depth + 1, max_depth, out)?;
        } else if kind == DirEntryKind::File {
            out.push((rel, path));
            if out.len() > MAX_ASSETS {
                return Err(error_fmt(format_args!(
                    "interactive directory exceeds maximum {MAX_ASSETS} files"
                )));
            }
        }
    }
    Ok(())
}
