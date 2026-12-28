//! Opt-in, crash-safe adoption of a per-user Windows installation created by a foreign installer
//! (such as Velopack, Squirrel, or NSIS) without reinstalling or moving the app folder.
//!
//! Host applications call [`adopt`] explicitly (off the UI thread) rather than embedding migration
//! side effects inside `WindowsPlatform::build`. Adoption records its progress, foreign parent
//! folder, and deferred leftovers inside `<root>\install.json` so interrupted runs resume cleanly,
//! the first successful Rune update removes leftovers, and `--uninstall` removes any remaining
//! leftovers plus the foreign parent directory once empty.

#![forbid(unsafe_code)]

use std::fs;
use std::os::windows::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

#[cfg(any(test, feature = "in-app"))]
use super::location::checked_path;
use super::location::checked_path_for;
use super::ops::{self, InstallTargets};
use super::product::ProductSpec;
#[cfg(any(test, feature = "runtime", feature = "in-app"))]
use super::receipt;
use super::receipt::{AdoptedInstall, RECEIPT};
use super::scheme::same_path;
use super::uninstall_temp::validate_plain_filename;
use super::registry;
#[cfg(feature = "runtime")]
use super::{folders, location, shortcut};

const REPARSE_ATTR: u32 = 0x0400;
#[cfg(feature = "runtime")]
const MAX_START_MENU_DEPTH: usize = 2;

/// Describes a known per-user Windows installation created by another installer (such as
/// Velopack, Squirrel, or NSIS) that [`adopt`] may take over in place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForeignInstall {
    /// Exact `HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall` subkey name (a single key
    /// component with no `\`, `/`, NUL, or control characters).
    pub uninstall_key: String,
    /// Relative subdirectory under the foreign entry's `InstallLocation` containing the app
    /// executable (for example `"current"` for Velopack, or `""` when `InstallLocation` is the app
    /// folder itself).
    pub app_subdir: String,
    /// Plain single-component file or directory names inside the foreign `InstallLocation` (for
    /// example `["Update.exe", "packages"]`) removed only after the first successful Rune update
    /// or during `--uninstall`.
    pub leftovers: Vec<String>,
}

/// Outcome of calling [`adopt`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdoptOutcome {
    /// No configured [`ForeignInstall`] matched the running executable and no pending adoption was
    /// recorded in `install.json`.
    NotMatched,
    /// The running install is already owned by `spec` with no pending adoption work.
    AlreadyOwned {
        /// Distinct `PKEY_AppUserModel_ID` values preserved from repaired shortcuts when this
        /// install was previously adopted (empty for fresh Rune installs).
        preserved_app_user_model_ids: Vec<String>,
    },
    /// The foreign install was adopted in place, or a previously interrupted adoption finished.
    Adopted {
        /// Foreign `Uninstall` subkey that was taken over.
        uninstall_key: String,
        /// Validated install root (`InstallLocation\app_subdir`).
        root: PathBuf,
        /// Validated foreign `InstallLocation` when `app_subdir` is non-empty (`None` when
        /// `InstallLocation` equals `root`).
        adopted_parent: Option<PathBuf>,
        /// Number of existing `.lnk` shortcuts updated in place.
        repaired_shortcuts: usize,
        /// Distinct non-empty `PKEY_AppUserModel_ID` values preserved on repaired shortcuts so the
        /// host can keep using a differing ID (for example via `rune_notify`) to stay grouped with
        /// existing taskbar pins.
        preserved_app_user_model_ids: Vec<String>,
    },
}

/// Takes over a matching foreign per-user Windows installation for the currently running
/// executable, or resumes an interrupted adoption recorded in `<root>\install.json`.
///
/// Adoption runs only when:
/// 1. The exact `uninstall_key` exists under `HKCU\...\Uninstall` and the running executable lives
///    at `InstallLocation\app_subdir\<spec.exe>` (or a matching pending adoption is already saved
///    in `<root>\install.json`).
/// 2. No other live registered install owns `root` or the foreign `InstallLocation`, and
///    `spec.app_id` does not already point at a different live install.
/// 3. The running executable (and companion DLL, when present) passes `publisher_policy`.
///
/// Run this off the UI thread; it performs filesystem, registry, and COM shell-link I/O.
#[cfg(feature = "runtime")]
pub fn adopt(
    spec: &ProductSpec,
    candidates: &[ForeignInstall],
    publisher_policy: &crate::trust::WindowsPublisherPolicy,
) -> Result<AdoptOutcome, String> {
    let exe = std::env::current_exe().map_err(|e| format!("locating current executable: {e}"))?;
    adopt_in_inner(
        &InstallTargets::system(),
        spec,
        &exe,
        candidates,
        publisher_policy,
    )
}

/// Parameterized [`adopt`] operating against explicit `targets` and `running_exe` so tests can
/// verify adoption and crash recovery without touching the live user profile.
#[cfg(all(feature = "runtime", any(test, feature = "test-hooks")))]
pub fn adopt_in(
    targets: &InstallTargets,
    spec: &ProductSpec,
    running_exe: &Path,
    candidates: &[ForeignInstall],
    publisher_policy: &crate::trust::WindowsPublisherPolicy,
) -> Result<AdoptOutcome, String> {
    adopt_in_inner(targets, spec, running_exe, candidates, publisher_policy)
}

pub(crate) fn validate_uninstall_key(label: &str, key: &str) -> Result<(), String> {
    if key.is_empty()
        || key == "."
        || key == ".."
        || key
            .bytes()
            .any(|b| b < 0x20 || matches!(b, b'\\' | b'/'))
    {
        return Err(format!("invalid {label} registry key name {key:?}"));
    }
    Ok(())
}

#[cfg(feature = "runtime")]
fn validate_app_subdir(raw: &str) -> Result<(PathBuf, Option<String>), String> {
    if raw.is_empty() {
        return Ok((PathBuf::new(), None));
    }
    if raw.starts_with(['\\', '/']) || raw.ends_with(['\\', '/']) {
        return Err(format!("invalid app_subdir {raw:?}: must be relative without leading/trailing separator"));
    }
    let mut out = PathBuf::new();
    let mut first = None;
    for seg in raw.split(['\\', '/']) {
        validate_plain_filename("app_subdir", seg)?;
        if first.is_none() {
            first = Some(seg.to_owned());
        }
        out.push(seg);
    }
    Ok((out, first))
}

#[cfg(feature = "runtime")]
fn validate_leftovers(
    spec: &ProductSpec,
    leftovers: &[String],
    app_subdir_first: Option<&str>,
) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::with_capacity(leftovers.len());
    for name in leftovers {
        validate_plain_filename("leftover", name)?;
        if let Some(first) = app_subdir_first {
            if name.eq_ignore_ascii_case(first) {
                return Err(format!(
                    "invalid leftover {name:?}: overlaps app_subdir {first:?}"
                ));
            }
        } else if name.eq_ignore_ascii_case(&spec.exe)
            || name.eq_ignore_ascii_case(RECEIPT)
            || spec
                .companion_dll
                .as_deref()
                .is_some_and(|dll| name.eq_ignore_ascii_case(dll))
        {
            return Err(format!(
                "invalid leftover {name:?}: overlaps active install file"
            ));
        }
        if !out.iter().any(|existing| existing.eq_ignore_ascii_case(name)) {
            out.push(name.clone());
        }
    }
    Ok(out)
}

fn is_reparse(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink() || meta.file_attributes() & REPARSE_ATTR != 0
}

fn is_inside(path: &Path, base: &Path) -> bool {
    path.ancestors().any(|anc| same_path(anc, base))
}

fn is_strictly_inside(path: &Path, base: &Path) -> bool {
    !same_path(path, base) && is_inside(path, base)
}

#[cfg(feature = "runtime")]
fn verify_publisher(
    spec: &ProductSpec,
    safe_root: &Path,
    safe_exe: &Path,
    policy: &crate::trust::WindowsPublisherPolicy,
) -> Result<(), String> {
    if matches!(policy, crate::trust::WindowsPublisherPolicy::Disabled) {
        return Ok(());
    }
    #[cfg(not(feature = "authenticode"))]
    {
        let _ = (spec, safe_root, safe_exe);
        Err("Windows publisher verification requires the `authenticode` feature".to_owned())
    }
    #[cfg(feature = "authenticode")]
    {
        crate::authenticode::verify_file(safe_exe, policy).map_err(|e| e.to_string())?;
        if let Some(ref dll) = spec.companion_dll {
            let dll_path = safe_root.join(dll);
            if let Ok(meta) = fs::symlink_metadata(&dll_path) {
                if is_reparse(&meta) || !meta.is_file() {
                    return Err(format!("{} is not a regular file", dll_path.display()));
                }
                crate::authenticode::verify_file(&dll_path, policy).map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }
}

#[cfg(feature = "runtime")]
struct ValidatedCandidate {
    uninstall_key: String,
    subdir: PathBuf,
    leftovers: Vec<String>,
}

#[cfg(feature = "runtime")]
fn adopt_in_inner(
    targets: &InstallTargets,
    spec: &ProductSpec,
    running_exe: &Path,
    candidates: &[ForeignInstall],
    publisher_policy: &crate::trust::WindowsPublisherPolicy,
) -> Result<AdoptOutcome, String> {
    validate_uninstall_key("app_id", &spec.app_id)?;
    validate_plain_filename("exe", &spec.exe)?;
    if let Some(ref dll) = spec.companion_dll {
        validate_plain_filename("companion_dll", dll)?;
    }

    let mut validated_candidates = Vec::with_capacity(candidates.len());
    for cand in candidates {
        validate_uninstall_key("uninstall_key", &cand.uninstall_key)?;
        let (subdir, first) = validate_app_subdir(&cand.app_subdir)?;
        let leftovers = validate_leftovers(spec, &cand.leftovers, first.as_deref())?;
        validated_candidates.push(ValidatedCandidate {
            uninstall_key: cand.uninstall_key.clone(),
            subdir,
            leftovers,
        });
    }

    let exe_meta = fs::symlink_metadata(running_exe)
        .map_err(|e| format!("inspecting {}: {e}", running_exe.display()))?;
    if is_reparse(&exe_meta) || !exe_meta.is_file() {
        return Err(format!(
            "refusing to adopt {}: executable is not a regular file",
            running_exe.display()
        ));
    }
    let exe_name_ok = running_exe
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case(&spec.exe));
    if !exe_name_ok {
        return Ok(AdoptOutcome::NotMatched);
    }
    let raw_root = running_exe
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", running_exe.display()))?;
    let safe_root = checked_path_for(spec, raw_root)?;
    let safe_exe = safe_root.join(&spec.exe);
    let safe_exe_meta = fs::symlink_metadata(&safe_exe)
        .map_err(|e| format!("inspecting {}: {e}", safe_exe.display()))?;
    if is_reparse(&safe_exe_meta) || !safe_exe_meta.is_file() {
        return Err(format!(
            "refusing to adopt {}: executable is not a regular file",
            safe_exe.display()
        ));
    }

    let receipt_path = safe_root.join(RECEIPT);
    let (mut record, safe_parent) = if fs::symlink_metadata(&receipt_path).is_ok() {
        if !receipt::has_receipt(spec, &safe_root) {
            return Err(format!(
                "refusing to adopt {}: {RECEIPT} belongs to another app or channel",
                safe_root.display()
            ));
        }
        let Some(existing) = receipt::read_receipt_adoption(&safe_root) else {
            return Ok(AdoptOutcome::AlreadyOwned {
                preserved_app_user_model_ids: Vec::new(),
            });
        };
        if !existing.pending {
            return Ok(AdoptOutcome::AlreadyOwned {
                preserved_app_user_model_ids: existing.preserved_aumids,
            });
        }
        validate_uninstall_key("adopted uninstall_key", &existing.uninstall_key)?;
        let parent = match existing.parent.as_deref() {
            Some(raw_parent) => {
                let checked = checked_path_for(spec, Path::new(raw_parent))?;
                if !is_strictly_inside(&safe_root, &checked) {
                    return Err(format!(
                        "refusing to resume adoption: recorded parent {} does not contain {}",
                        checked.display(),
                        safe_root.display()
                    ));
                }
                Some(checked)
            }
            None => None,
        };
        let first_seg = parent
            .as_deref()
            .and_then(|p| first_relative_component(&safe_root, p));
        let clean_leftovers = validate_leftovers(spec, &existing.leftovers, first_seg.as_deref())?;
        let mut rec = existing;
        rec.leftovers = clean_leftovers;
        (rec, parent)
    } else {
        let Some((cand, parent)) =
            match_candidate(targets, spec, &safe_root, &validated_candidates)?
        else {
            return Ok(AdoptOutcome::NotMatched);
        };
        let rec = AdoptedInstall {
            uninstall_key: cand.uninstall_key,
            parent: parent.as_ref().map(|p| p.to_string_lossy().into_owned()),
            leftovers: cand.leftovers,
            pending: true,
            preserved_aumids: Vec::new(),
        };
        (rec, parent)
    };

    // Ensure no other live registered install owns `safe_root` or the foreign parent folder.
    if let Some(owner) = location::owned_by_other_install_excluding_under(
        &targets.uninstall_key,
        spec,
        &safe_root,
        Some(&record.uninstall_key),
    ) {
        return Err(format!(
            "refusing to adopt {}: belongs to another registered install ({owner})",
            safe_root.display()
        ));
    }
    if let Some(ref parent) = safe_parent
        && let Some(owner) = location::owned_by_other_install_excluding_under(
            &targets.uninstall_key,
            spec,
            parent,
            Some(&record.uninstall_key),
        )
    {
        return Err(format!(
            "refusing to adopt {}: parent {} belongs to another registered install ({owner})",
            safe_root.display(),
            parent.display()
        ));
    }

    // Refuse to overwrite an existing `spec.app_id` entry pointing at a different live install.
    let same_key = record.uninstall_key.eq_ignore_ascii_case(&spec.app_id);
    if let Some(existing_loc) = registry::entry_root_under(&targets.uninstall_key, &spec.app_id) {
        let matches_root = same_path(&existing_loc, &safe_root);
        let matches_foreign_parent = same_key
            && safe_parent
                .as_deref()
                .is_some_and(|p| same_path(&existing_loc, p));
        if !matches_root && !matches_foreign_parent && existing_loc.join(&spec.exe).is_file() {
            return Err(format!(
                "refusing to adopt {}: {} is already registered at {}",
                safe_root.display(),
                spec.app_id,
                existing_loc.display()
            ));
        }
    }

    verify_publisher(spec, &safe_root, &safe_exe, publisher_policy)?;

    // Step 1: persist `install.json` with `pending: true` so a crash at any subsequent step
    // resumes cleanly on the next `adopt` call while keeping `root` recognizable to `--uninstall`.
    record.pending = true;
    receipt::write_receipt_with_adoption(spec, &safe_root, Some(&record))?;

    // Step 2: write the new `spec.app_id` Uninstall entry first, then remove the old foreign key
    // only when its `InstallLocation` still matches the adopted location.
    registry::write_entry_under(
        &targets.uninstall_key,
        spec,
        &safe_root,
        ops::size_kb(&safe_root),
    )?;
    if !same_key {
        let expected_foreign_loc = safe_parent.as_deref().unwrap_or(&safe_root);
        registry::remove_entry_if_ours_under(
            &targets.uninstall_key,
            &record.uninstall_key,
            expected_foreign_loc,
        );
    }
    registry::write_identity_under(&targets.classes_key, spec, &safe_root)?;

    // Step 3: repair existing `.lnk` shortcuts pointing into the foreign install folder in place,
    // preserving any existing `PKEY_AppUserModel_ID` so taskbar pins stay grouped.
    let old_base = safe_parent.as_deref().unwrap_or(&safe_root);
    let workdir = folders::profile().unwrap_or_else(|| safe_root.clone());
    let (repaired_shortcuts, newly_preserved) =
        repair_shortcuts_in(targets, spec, old_base, &safe_exe, &workdir)?;
    for id in newly_preserved {
        if !record.preserved_aumids.iter().any(|existing| existing == &id) {
            record.preserved_aumids.push(id);
        }
    }
    record.preserved_aumids.sort();
    if targets.notify_shell && repaired_shortcuts > 0 {
        folders::associations_changed();
    }

    // Step 4: mark adoption complete while retaining `parent` and `leftovers` until the first
    // successful Rune update (or `--uninstall`).
    record.pending = false;
    receipt::write_receipt_with_adoption(spec, &safe_root, Some(&record))?;

    Ok(AdoptOutcome::Adopted {
        uninstall_key: record.uninstall_key,
        root: safe_root,
        adopted_parent: safe_parent,
        repaired_shortcuts,
        preserved_app_user_model_ids: record.preserved_aumids,
    })
}

#[cfg(feature = "runtime")]
fn match_candidate(
    targets: &InstallTargets,
    spec: &ProductSpec,
    safe_root: &Path,
    candidates: &[ValidatedCandidate],
) -> Result<Option<(ValidatedCandidate, Option<PathBuf>)>, String> {
    for cand in candidates {
        let Some(raw_loc) = registry::entry_root_under(&targets.uninstall_key, &cand.uninstall_key)
        else {
            continue;
        };
        let expected_raw = if cand.subdir.as_os_str().is_empty() {
            raw_loc.clone()
        } else {
            raw_loc.join(&cand.subdir)
        };
        if !same_path(&expected_raw, safe_root) {
            // Also compare after canonicalizing `raw_loc` (e.g. 8.3 short paths) while still
            // requiring an exact directory match.
            let Ok(safe_loc) = checked_path_for(spec, &raw_loc) else {
                continue;
            };
            let expected = if cand.subdir.as_os_str().is_empty() {
                safe_loc
            } else {
                safe_loc.join(&cand.subdir)
            };
            if !same_path(&expected, safe_root) {
                continue;
            }
        }
        let safe_loc = checked_path_for(spec, &raw_loc)?;
        let parent = if cand.subdir.as_os_str().is_empty() {
            if !same_path(&safe_loc, safe_root) {
                continue;
            }
            None
        } else {
            if !is_strictly_inside(safe_root, &safe_loc) {
                continue;
            }
            Some(safe_loc)
        };
        return Ok(Some((
            ValidatedCandidate {
                uninstall_key: cand.uninstall_key.clone(),
                subdir: cand.subdir.clone(),
                leftovers: cand.leftovers.clone(),
            },
            parent,
        )));
    }
    Ok(None)
}

#[cfg(feature = "runtime")]
fn first_relative_component(child: &Path, ancestor: &Path) -> Option<String> {
    let rel = child.strip_prefix(ancestor).ok()?;
    rel.components()
        .next()
        .and_then(|c| c.as_os_str().to_str())
        .map(str::to_owned)
}

#[cfg(feature = "runtime")]
fn collect_lnk_files(dir: &Path, max_depth: usize, out: &mut Vec<PathBuf>) {
    let mut stack = vec![(dir.to_path_buf(), 0usize)];
    while let Some((cur, depth)) = stack.pop() {
        let Ok(entries) = fs::read_dir(&cur) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if is_reparse(&meta) {
                continue;
            }
            if meta.is_dir() {
                if depth < max_depth {
                    stack.push((path, depth + 1));
                }
            } else if meta.is_file()
                && path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
            {
                out.push(path);
            }
        }
    }
}

#[cfg(feature = "runtime")]
fn repair_shortcuts_in(
    targets: &InstallTargets,
    spec: &ProductSpec,
    old_base: &Path,
    safe_exe: &Path,
    workdir: &Path,
) -> Result<(usize, Vec<String>), String> {
    let mut links = Vec::new();
    if let Some(ref start) = targets.start_menu_dir {
        collect_lnk_files(start, MAX_START_MENU_DEPTH, &mut links);
    }
    if let Some(ref desktop) = targets.desktop_dir {
        collect_lnk_files(desktop, 0, &mut links);
    }
    if let Some(ref pins) = targets.taskbar_pins_dir {
        collect_lnk_files(pins, 0, &mut links);
    }
    links.sort();

    let clsid = spec.toast_activator();
    let mut repaired = 0usize;
    let mut preserved = Vec::new();
    for link in links {
        let Some(current_target) = shortcut::target_of(&link) else {
            continue;
        };
        if !is_inside(&current_target, old_base) {
            continue;
        }
        let outcome = shortcut::repair_for_adopt(
            &link,
            safe_exe,
            workdir,
            &spec.app_id,
            clsid.as_str(),
        )?;
        if let Some(info) = outcome {
            if info.modified {
                repaired += 1;
            }
            if let Some(aumid) = info.preserved_app_id
                && !preserved.iter().any(|existing| existing == &aumid)
            {
                preserved.push(aumid);
            }
        }
    }
    Ok((repaired, preserved))
}

/// Removes validated foreign-installer leftovers recorded in `<root>\install.json` after a Rune
/// update succeeds, keeping `parent` recorded so `--uninstall` can still remove it once empty.
#[cfg(any(test, feature = "in-app"))]
pub(crate) fn cleanup_adopted_leftovers_after_update(root: &Path) -> Vec<String> {
    let Ok(safe_root) = checked_path(root) else {
        return Vec::new();
    };
    let Some(mut adopted) = receipt::read_receipt_adoption(&safe_root) else {
        return Vec::new();
    };
    if adopted.pending || adopted.leftovers.is_empty() {
        return Vec::new();
    }
    let base = match adopted.parent.as_deref() {
        Some(raw_parent) => {
            let Ok(checked) = checked_path(Path::new(raw_parent)) else {
                return Vec::new();
            };
            if !is_strictly_inside(&safe_root, &checked) {
                return Vec::new();
            }
            checked
        }
        None => safe_root.clone(),
    };
    let (removed, remaining) = remove_leftovers_under(&base, &safe_root, &adopted.leftovers);
    if remaining.len() != adopted.leftovers.len() {
        adopted.leftovers = remaining;
        receipt::update_receipt_adoption(&safe_root, Some(&adopted)).ok();
    }
    removed
}

/// Removes any leftover foreign-installer `Uninstall` key (when adoption was still pending),
/// recorded leftovers, and empty ancestor folders up to and including the adopted parent directory
/// after `--uninstall` has already removed `safe_root`.
pub(crate) fn cleanup_adopted_on_uninstall(
    spec: &ProductSpec,
    safe_root: &Path,
    adopted: &AdoptedInstall,
    targets: &InstallTargets,
) {
    let safe_parent = adopted.parent.as_deref().and_then(|raw| {
        let checked = checked_path_for(spec, Path::new(raw)).ok()?;
        is_strictly_inside(safe_root, &checked).then_some(checked)
    });

    if adopted.pending
        && !adopted.uninstall_key.eq_ignore_ascii_case(&spec.app_id)
        && validate_uninstall_key("adopted uninstall_key", &adopted.uninstall_key).is_ok()
    {
        let expected_loc = safe_parent.as_deref().unwrap_or(safe_root);
        registry::remove_entry_if_ours_under(
            &targets.uninstall_key,
            &adopted.uninstall_key,
            expected_loc,
        );
    }

    let Some(parent) = safe_parent else {
        return;
    };
    let _ = remove_leftovers_under(&parent, safe_root, &adopted.leftovers);

    // Walk from `safe_root.parent()` up to `parent` inclusive, removing only empty non-reparse
    // directories.
    let mut cur = safe_root.parent();
    while let Some(dir) = cur {
        if !is_inside(dir, &parent) {
            break;
        }
        let Ok(meta) = fs::symlink_metadata(dir) else {
            if same_path(dir, &parent) {
                break;
            }
            cur = dir.parent();
            continue;
        };
        if is_reparse(&meta) || !meta.is_dir() || fs::remove_dir(dir).is_err() {
            break;
        }
        if same_path(dir, &parent) {
            break;
        }
        cur = dir.parent();
    }
}

// Windows-only: `set_readonly(false)` clears `FILE_ATTRIBUTE_READONLY`, not Unix permissions.
#[allow(clippy::permissions_set_readonly_false)]
fn remove_leftovers_under(
    base: &Path,
    safe_root: &Path,
    leftovers: &[String],
) -> (Vec<String>, Vec<String>) {
    let mut removed = Vec::new();
    let mut remaining = Vec::new();
    for name in leftovers {
        if validate_plain_filename("leftover", name).is_err() {
            continue;
        }
        let target = base.join(name);
        if is_inside(safe_root, &target)
            || (same_path(base, safe_root) && name.eq_ignore_ascii_case(RECEIPT))
        {
            continue;
        }
        let meta = match fs::symlink_metadata(&target) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                remaining.push(name.clone());
                continue;
            }
        };
        if is_reparse(&meta) {
            // Never traverse or delete symlinks/junctions as leftovers.
            continue;
        }
        let ok = if meta.is_dir() {
            ops::remove_dir(&target)
        } else {
            match fs::remove_file(&target) {
                Ok(()) => true,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
                Err(_) => {
                    let mut perms = meta.permissions();
                    if perms.readonly() {
                        perms.set_readonly(false);
                        fs::set_permissions(&target, perms).ok();
                    }
                    fs::remove_file(&target).is_ok()
                }
            }
        };
        if ok {
            removed.push(name.clone());
        } else {
            remaining.push(name.clone());
        }
    }
    (removed, remaining)
}
