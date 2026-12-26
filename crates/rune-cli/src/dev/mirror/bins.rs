//! Resolves and touches the mirrored binary entry files so each hot-patch launch relinks.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rune_toml::Value;

use crate::CliError;
use crate::args::error_fmt;
use crate::glob;
use crate::watch::Snapshot;

use super::fs_safe::{
    is_symlink_open_error, is_symlink_or_reparse, open_read_no_follow,
    resolve_mirror_existing_file_no_symlink,
};
use super::{atomic_write, is_missing_or_dir};

/// Finds the mirrored crate key owning `package`, falling back to `default_crate_key`.
pub fn resolve_package_crate_key(
    default_crate_key: &str,
    snapshot: &Snapshot,
    package: Option<&str>,
) -> String {
    resolve_package_crate_key_map(default_crate_key, snapshot, package)
}

pub(crate) fn resolve_package_crate_key_map<V: AsRef<[u8]>>(
    default_crate_key: &str,
    snapshot: &BTreeMap<String, V>,
    package: Option<&str>,
) -> String {
    let default_key = default_crate_key.trim_end_matches('/');
    let Some(target_pkg) = package else {
        return default_key.to_string();
    };
    if manifest_package_name(snapshot, &[default_key, "/Cargo.toml"].concat()).as_deref()
        == Some(target_pkg)
    {
        return default_key.to_string();
    }
    for key in snapshot.keys() {
        let Some(pkg_key) = key.strip_suffix("/Cargo.toml") else {
            continue;
        };
        if manifest_package_name(snapshot, key).as_deref() == Some(target_pkg) {
            return pkg_key.to_string();
        }
    }
    default_key.to_string()
}

/// Resolves the mirrored entry source file key(s) for the target binary in `crate_key`.
///
/// Honors explicit `[[bin]]` targets (with explicit or Cargo-inferred paths),
/// `[package].default-run`, `[package].autobins`, and Cargo's standard `src/main.rs`,
/// `src/bin/<name>.rs`, and `src/bin/<name>/main.rs` locations.
pub fn resolve_bin_entry_keys(
    crate_key: &str,
    snapshot: &Snapshot,
    bin: Option<&str>,
) -> Vec<String> {
    resolve_bin_entry_keys_map(crate_key, snapshot, bin)
}

fn resolve_bin_entry_keys_map<V: AsRef<[u8]>>(
    crate_key: &str,
    snapshot: &BTreeMap<String, V>,
    bin: Option<&str>,
) -> Vec<String> {
    let prefix = crate_key.trim_end_matches('/');
    let manifest_key = [prefix, "/Cargo.toml"].concat();
    let doc = snapshot
        .get(&manifest_key)
        .and_then(|bytes| std::str::from_utf8(bytes.as_ref()).ok())
        .and_then(|text| rune_toml::parse(text).ok());

    let pkg_table = doc
        .as_ref()
        .and_then(|d| d.get("package"))
        .filter(|v| v.is_table());
    let pkg_name = pkg_table.and_then(|p| p.get("name")).and_then(Value::as_str);
    let default_run = pkg_table.and_then(|p| p.get("default-run")).and_then(Value::as_str);
    let autobins = pkg_table
        .and_then(|p| p.get("autobins"))
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let mut candidates: Vec<(Option<&str>, String)> = Vec::new();
    let mut seen_keys: BTreeSet<String> = BTreeSet::new();

    if let Some(bins) = doc
        .as_ref()
        .and_then(|d| d.get("bin"))
        .and_then(Value::as_array)
    {
        for tbl in bins.iter().filter(|v| v.is_table()) {
            let name = tbl.get("name").and_then(Value::as_str);
            let explicit_path = tbl.get("path").and_then(Value::as_str);
            let key = if let Some(rel) = explicit_path {
                let norm = glob::normalize_rel(rel);
                let full = [prefix, "/", norm.as_str()].concat();
                snapshot.contains_key(&full).then_some(full)
            } else if let Some(bin_name) = name {
                infer_named_bin_key(prefix, snapshot, pkg_name, bin_name)
            } else {
                None
            };
            if let Some(entry_key) = key {
                seen_keys.insert(entry_key.clone());
                candidates.push((name, entry_key));
            }
        }
    }

    if autobins {
        let main_key = [prefix, "/src/main.rs"].concat();
        if snapshot.contains_key(&main_key) && seen_keys.insert(main_key.clone()) {
            candidates.push((pkg_name, main_key));
        }
        let bin_dir_prefix = [prefix, "/src/bin/"].concat();
        for key in snapshot.keys() {
            let Some(rest) = key.strip_prefix(&bin_dir_prefix) else {
                continue;
            };
            let inferred_name = if !rest.contains('/') {
                rest.strip_suffix(".rs")
            } else if let Some((dir, file)) = rest.split_once('/')
                && file == "main.rs"
                && !dir.contains('/')
            {
                Some(dir)
            } else {
                None
            };
            if let Some(bin_name) = inferred_name
                && seen_keys.insert(key.clone())
            {
                candidates.push((Some(bin_name), key.clone()));
            }
        }
    }

    if let Some(target) = bin.or(default_run)
        && candidates.iter().any(|(name, _)| *name == Some(target))
    {
        candidates.retain(|(name, _)| *name == Some(target));
    }

    if !candidates.is_empty() {
        let mut all: Vec<String> = candidates.into_iter().map(|(_, key)| key).collect();
        rune_core::sort::small_sort_unstable_by(&mut all, |a, b| a < b);
        all.dedup();
        return all;
    }

    let fallback = [prefix, "/src/main.rs"].concat();
    if snapshot.contains_key(&fallback) {
        vec![fallback]
    } else {
        Vec::new()
    }
}

/// Rewrites the mirrored binary entry file(s) with identical bytes and advances their mtime so
/// Cargo always recompiles and relinks the target binary on each `dx serve --hot-patch` launch.
///
/// Without a fresh link step, `dx` never intercepts `rustc` into `dx/.captured-args` and fails
/// with `Missing rustc capture` on a warm `CARGO_TARGET_DIR`. Dependencies stay cached.
pub fn touch_bin_entries(
    mirror_dir: &Path,
    crate_key: &str,
    snapshot: &Snapshot,
    package: Option<&str>,
    bin: Option<&str>,
) -> Result<Vec<PathBuf>, CliError> {
    touch_bin_entries_map(mirror_dir, crate_key, snapshot, package, bin)
}

pub(crate) fn touch_bin_entries_map<V: AsRef<[u8]>>(
    mirror_dir: &Path,
    crate_key: &str,
    snapshot: &BTreeMap<String, V>,
    package: Option<&str>,
    bin: Option<&str>,
) -> Result<Vec<PathBuf>, CliError> {
    let target_crate = resolve_package_crate_key_map(crate_key, snapshot, package);
    let keys = resolve_bin_entry_keys_map(&target_crate, snapshot, bin);
    let mut touched = Vec::with_capacity(keys.len());
    for key in keys {
        let Some(dest) = resolve_mirror_existing_file_no_symlink(mirror_dir, &key)? else {
            continue;
        };
        if touch_mirror_file(&dest)? {
            touched.push(dest);
        }
    }
    Ok(touched)
}

fn touch_mirror_file(path: &Path) -> Result<bool, CliError> {
    let mut file = match open_read_no_follow(path) {
        Ok(file) => file,
        Err(err) if is_symlink_open_error(&err) => {
            return Err(error_fmt(format_args!(
                "refusing to touch symlink {}",
                path.display()
            )));
        }
        Err(err) if is_missing_or_dir(&err, path) => return Ok(false),
        Err(err) => {
            return Err(error_fmt(format_args!(
                "failed to read {}: {err}",
                path.display()
            )));
        }
    };
    let meta = file.metadata().ok();
    if meta.as_ref().is_some_and(is_symlink_or_reparse) {
        return Err(error_fmt(format_args!(
            "refusing to touch symlink {}",
            path.display()
        )));
    }
    if meta.as_ref().is_some_and(|m| !m.is_file()) {
        return Ok(false);
    }
    let old_mtime = meta.as_ref().and_then(|m| m.modified().ok());
    let mut bytes = Vec::with_capacity(
        meta.as_ref()
            .and_then(|m| usize::try_from(m.len()).ok())
            .unwrap_or(0),
    );
    file.read_to_end(&mut bytes)
        .map_err(|err| error_fmt(format_args!("failed to read {}: {err}", path.display())))?;
    // Close the read handle before replacing the file via rename on Windows.
    drop(file);
    atomic_write(path, &bytes)?;
    let new_mtime = fs::symlink_metadata(path)
        .ok()
        .filter(|m| !is_symlink_or_reparse(m))
        .and_then(|m| m.modified().ok());
    if let (Some(old), Some(new)) = (old_mtime, new_mtime)
        && new <= old
    {
        for bump in [Duration::from_millis(10), Duration::from_secs(1)] {
            if let Some(target) = old.checked_add(bump) {
                let mut opts = fs::OpenOptions::new();
                opts.write(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    opts.custom_flags(libc::O_NOFOLLOW);
                }
                #[cfg(windows)]
                {
                    use std::os::windows::fs::OpenOptionsExt;
                    opts.custom_flags(super::fs_safe::FILE_FLAG_OPEN_REPARSE_POINT);
                }
                if let Ok(file) = opts.open(path)
                    && file
                        .metadata()
                        .ok()
                        .is_some_and(|m| !is_symlink_or_reparse(&m) && m.file_type().is_file())
                    && file.set_modified(target).is_ok()
                    && file
                        .metadata()
                        .ok()
                        .and_then(|m| m.modified().ok())
                        .is_some_and(|m| m > old)
                {
                    break;
                }
            }
        }
    }
    Ok(true)
}

fn manifest_package_name<V: AsRef<[u8]>>(
    snapshot: &BTreeMap<String, V>,
    manifest_key: &str,
) -> Option<String> {
    let bytes = snapshot.get(manifest_key)?;
    let text = std::str::from_utf8(bytes.as_ref()).ok()?;
    let doc = rune_toml::parse(text).ok()?;
    doc.get_path(&["package", "name"])
        .and_then(Value::as_str)
        .map(ToString::to_string)
}

fn infer_named_bin_key<V>(
    prefix: &str,
    snapshot: &BTreeMap<String, V>,
    pkg_name: Option<&str>,
    bin_name: &str,
) -> Option<String> {
    let mut candidates = Vec::with_capacity(3);
    if pkg_name == Some(bin_name) {
        candidates.push([prefix, "/src/main.rs"].concat());
    }
    candidates.push([prefix, "/src/bin/", bin_name, ".rs"].concat());
    candidates.push([prefix, "/src/bin/", bin_name, "/main.rs"].concat());
    candidates
        .into_iter()
        .find(|key| snapshot.contains_key(key))
}
