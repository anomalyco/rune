//! Selective Cargo fingerprint invalidation after manifest or config edits.
//!
//! When `Cargo.toml`, `Cargo.lock`, or `.cargo/config*` changes during a `rune dev` session
//! (for example enabling a feature on `rune` or the app crate), clearing fingerprints for the app
//! crate and Rune crates ensures Cargo recompiles the updated feature set while keeping all
//! third-party dependencies cached.

use std::fs;
use std::path::Path;

use crate::fs_safe::{entry_is_real_dir, is_real_dir};

/// Returns `true` if any changed mirror key is a Cargo manifest, lockfile, or Cargo config file.
pub fn is_manifest_change(changed_keys: &[String]) -> bool {
    changed_keys.iter().any(|key| {
        // The last path component, and for `config` its parent, whichever separator the key uses.
        let mut parts = key.rsplit(['/', '\\']);
        match parts.next() {
            Some("Cargo.toml" | "Cargo.lock") => true,
            Some("config.toml" | "config") => parts.next() == Some(".cargo"),
            _ => false,
        }
    })
}

fn eq_crate_ident(a: &str, b: &str) -> bool {
    let norm = |c: u8| if c == b'-' { b'_' } else { c };
    a.len() == b.len() && a.bytes().zip(b.bytes()).all(|(x, y)| norm(x) == norm(y))
}

/// Returns `true` if `crate_name` is the app package itself or any `rune` / `rune-*` crate.
pub fn should_bust_crate(crate_name: &str, app_package: &str) -> bool {
    eq_crate_ident(crate_name, app_package)
        || crate_name
            .strip_prefix("rune")
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(['_', '-']))
}

/// Removes Cargo fingerprint entries for `app_package` and Rune crates under
/// `<target_dir>/<profile>`, supporting both Cargo's legacy `.fingerprint/<pkg>-<hash>`
/// layout and the newer `build/<pkg>/<hash>/fingerprint` layout while leaving third-party
/// dependencies and build-script execution units intact.
///
/// Returns the number of removed fingerprint entries.
pub fn clear_manifest_fingerprints(target_dir: &Path, profile: &str, app_package: &str) -> usize {
    let profile_dir = target_dir.join(profile);
    if !is_real_dir(&profile_dir) {
        return 0;
    }
    clear_legacy_fingerprints(&profile_dir.join(".fingerprint"), app_package)
        + clear_build_dir_fingerprints(&profile_dir.join("build"), app_package)
}

fn clear_legacy_fingerprints(fp_root: &Path, app_package: &str) -> usize {
    if !is_real_dir(fp_root) {
        return 0;
    }
    let Ok(entries) = fs::read_dir(fp_root) else {
        return 0;
    };
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Some(pkg) = strip_hex_hash_suffix(&name) else {
            continue;
        };
        if !should_bust_crate(pkg, app_package) || !entry_is_real_dir(&entry) {
            continue;
        }
        let path = entry.path();
        if !is_legacy_build_script_unit(&path)
            && is_real_dir(&path)
            && fs::remove_dir_all(&path).is_ok()
        {
            removed += 1;
        }
    }
    removed
}

fn clear_build_dir_fingerprints(build_root: &Path, app_package: &str) -> usize {
    if !is_real_dir(build_root) {
        return 0;
    }
    let Ok(pkg_entries) = fs::read_dir(build_root) else {
        return 0;
    };
    let mut removed = 0usize;
    for pkg_entry in pkg_entries.flatten() {
        let pkg = pkg_entry.file_name();
        if !should_bust_crate(&pkg.to_string_lossy(), app_package) || !entry_is_real_dir(&pkg_entry)
        {
            continue;
        }
        let Ok(hash_entries) = fs::read_dir(pkg_entry.path()) else {
            continue;
        };
        for hash_entry in hash_entries.flatten().filter(entry_is_real_dir) {
            let mut probe = hash_entry.path();
            // Cargo places a sibling `run` directory on build-script execution units; leave those
            // cached so build scripts do not re-run unnecessarily.
            probe.push("run");
            if is_real_dir(&probe) {
                continue;
            }
            probe.set_file_name("fingerprint");
            let Ok(meta) = fs::symlink_metadata(&probe) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            let ok = if meta.file_type().is_dir() {
                fs::remove_dir_all(&probe).is_ok()
            } else if meta.file_type().is_file() {
                fs::remove_file(&probe).is_ok()
            } else {
                false
            };
            if ok {
                removed += 1;
            }
        }
    }
    removed
}

fn strip_hex_hash_suffix(dir_name: &str) -> Option<&str> {
    let (prefix, suffix) = dir_name.rsplit_once('-')?;
    (!prefix.is_empty() && !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_hexdigit()))
        .then_some(prefix)
}

fn is_legacy_build_script_unit(fp_dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(fp_dir) else {
        return false;
    };
    let mut saw_any = false;
    for entry in entries.flatten() {
        saw_any = true;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !["run-build-script", "build-script-", "dep-build-script-"]
            .iter()
            .any(|p| name.starts_with(p))
            && name != "invoked.timestamp"
        {
            return false;
        }
    }
    saw_any
}
