//! Windows updater sibling cleanup and post-apply sweeping:
//! - dead-PID `download-<pid>-*` folders inside `updates/`
//! - dead-PID `<helper_prefix><pid>.exe` AND `<helper_prefix><pid>.dll` across both
//!   `rune-update-helper-` and `opencode-update-helper-` (plus configured prefixes, case-insensitive,
//!   removing `.exe` before `.dll`)
//! - dead-PID `.{name}.old-<pid>` and `.{name}.staging-<pid>-*` siblings beside `root`
//! - superseded `.{name}.ready-*` and legacy `.{name}.staged` siblings via conservative retention.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::crypto::{DigestProvider, ShaDigestProvider};
use crate::store::UpdateStore;

#[cfg(feature = "win-install")]
use super::receipt;
use super::{bundle, dir_name, parse_pid_prefix, plain, strip_prefix_ci, strip_suffix_ci};

/// Built-in helper filename prefixes always swept alongside any configured prefixes (`R-07`).
pub const BUILTIN_SWEEP_HELPER_PREFIXES: &[&str] =
    &["rune-update-helper-", "opencode-update-helper-"];

fn collect_prefixes(extra: &[String]) -> Vec<String> {
    let mut out: Vec<String> = BUILTIN_SWEEP_HELPER_PREFIXES
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    for p in extra {
        if !p.is_empty() && !out.iter().any(|existing| existing.eq_ignore_ascii_case(p)) {
            out.push(p.clone());
        }
    }
    out
}

#[cfg(feature = "win-install")]
fn active_receipt_keep(
    root: &Path,
    exe_name: &str,
    companion_dll: Option<&str>,
    reference_version: &str,
    store: Option<&dyn UpdateStore>,
    prune_superseded: bool,
    digest: &dyn DigestProvider,
) -> Option<(String, String)> {
    if let Some(store) = store
        && let Some(st) = receipt::staged(store)
    {
        let path = st.staged_path(root);
        let matches = bundle::matches_id_for_version_with(
            &path,
            exe_name,
            companion_dll,
            &st.bundle,
            &st.version,
            digest,
        );
        if !matches
            || (prune_superseded
                && crate::win_install::is_superseded_version(&st.version, reference_version))
        {
            receipt::clear_stage(root, store);
        } else if let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) {
            return Some((name, st.version));
        }
    }
    let disk = crate::win_install::read_stage_receipt(root)?;
    if prune_superseded
        && crate::win_install::is_superseded_version(&disk.version, reference_version)
    {
        crate::win_install::clear_stage_receipt(root, Some(&disk.dir));
        return None;
    }
    Some((disk.dir, disk.version))
}

/// Sweeps stale downloads, exited helper `.exe`/`.dll` pairs, dead `.old-*`/`.staging-*` siblings,
/// and superseded `.ready-*`/`.staged` bundles beside `root`.
pub fn sweep(
    root: &Path,
    updates: &Path,
    running_version: &str,
    exe_name: &str,
    companion_dll: Option<&str>,
    helper_prefixes: &[String],
    store: Option<&dyn UpdateStore>,
    active_staged: Option<(&Path, &str)>,
) {
    sweep_with_digest(
        root,
        updates,
        running_version,
        exe_name,
        companion_dll,
        helper_prefixes,
        store,
        active_staged,
        &ShaDigestProvider,
    );
}

#[cfg_attr(not(feature = "win-install"), allow(unused_assignments))]
pub(super) fn sweep_with_digest(
    root: &Path,
    updates: &Path,
    running_version: &str,
    exe_name: &str,
    companion_dll: Option<&str>,
    helper_prefixes: &[String],
    store: Option<&dyn UpdateStore>,
    active_staged: Option<(&Path, &str)>,
    digest: &dyn DigestProvider,
) {
    let mut root_intact = root.join(exe_name).is_file();
    if !root_intact
        && plain::repair_interrupted_with(root, exe_name, companion_dll, store, digest)
    {
        root_intact = root.join(exe_name).is_file();
    }
    let self_pid = std::process::id();
    let prefixes = collect_prefixes(helper_prefixes);
    #[cfg_attr(
        not(feature = "win-install"),
        allow(unused_variables, unused_assignments)
    )]
    let mut helper_running = false;
    // Keyed by `(prefix_index, pid)` so each prefix's `.exe` is removed strictly before its `.dll`.
    let mut helpers: BTreeMap<(usize, u32), (Option<PathBuf>, Option<PathBuf>)> = BTreeMap::new();

    if let Ok(entries) = std::fs::read_dir(updates) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name
                .strip_prefix("download-")
                .and_then(parse_pid_prefix)
                .is_some_and(|pid| pid != self_pid && bundle::process_gone(pid))
            {
                plain::retire_retrying(&entry.path(), None).ok();
                continue;
            }
            if name
                .strip_prefix("ready-")
                .and_then(parse_ready_dir_pid)
                .is_some_and(|pid| pid != 0 && pid != self_pid && bundle::process_gone(pid))
            {
                plain::retire_retrying(&entry.path(), None).ok();
                continue;
            }
            for (idx, prefix) in prefixes.iter().enumerate() {
                let Some(rest) = strip_prefix_ci(&name, prefix) else {
                    continue;
                };
                if let Some(pid) = strip_suffix_ci(rest, ".exe")
                    .and_then(|s| s.parse::<u32>().ok())
                    .filter(|&p| p != 0)
                {
                    helpers.entry((idx, pid)).or_default().0 = Some(entry.path());
                } else if let Some(pid) = strip_suffix_ci(rest, ".dll")
                    .and_then(|s| s.parse::<u32>().ok())
                    .filter(|&p| p != 0)
                {
                    helpers.entry((idx, pid)).or_default().1 = Some(entry.path());
                }
                break;
            }
        }
    }

    for ((_, pid), (exe, dll)) in helpers {
        if pid != self_pid && !bundle::process_gone(pid) {
            helper_running = true;
            continue;
        }
        // Remove the helper `.exe` before its companion `.dll` so a newly launched helper whose
        // `.exe` is already mapped before `LoadLibraryW` maps the `.dll` fails the `.exe` unlink
        // first and never loses its `.dll` mid-startup.
        if let Some(exe) = exe
            && bundle::remove_file_safe(&exe).is_err()
        {
            helper_running = true;
            continue;
        }
        if let Some(dll) = dll
            && bundle::remove_file_safe(&dll).is_err()
        {
            helper_running = true;
        }
    }

    let name = dir_name(root);
    let Some(parent) = root.parent() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };

    let (old_prefix, failed_prefix, staging_prefix, ready_prefix, legacy_staged) = (
        format!(".{name}.old-"),
        format!(".{name}.failed-"),
        format!(".{name}.staging-"),
        format!(".{name}.ready-"),
        format!(".{name}.staged"),
    );
    let entries: Vec<(String, PathBuf)> = entries
        .flatten()
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .collect();
    #[cfg_attr(not(feature = "win-install"), allow(unused_variables))]
    let swap_in_progress = entries.iter().any(|(n, _)| {
        strip_prefix_ci(n, &old_prefix)
            .and_then(|pid| pid.parse::<u32>().ok())
            .is_some_and(|pid| !bundle::process_gone(pid))
    });

    #[cfg(feature = "win-install")]
    let pinned_ready: Option<(String, String)> = active_staged
        .and_then(|(p, v)| Some((p.file_name()?.to_string_lossy().into_owned(), v.to_owned())))
        .or_else(|| {
            active_receipt_keep(
                root,
                exe_name,
                companion_dll,
                running_version,
                store,
                true,
                digest,
            )
        });
    #[cfg(feature = "win-install")]
    let best_unpinned = crate::win_install::pick_highest_ready_candidate(
        &entries,
        &ready_prefix,
        running_version,
        exe_name,
        companion_dll,
        self_pid,
        pinned_ready.as_ref().map(|(n, v)| (n.as_str(), v.as_str())),
    );
    #[cfg(feature = "win-install")]
    let effective_keep = best_unpinned.as_ref().or(pinned_ready.as_ref());
    #[cfg(feature = "win-install")]
    let ctx = crate::win_install::ReadySweepContext {
        current_version: running_version,
        exe: exe_name,
        companion_dll,
        keep_ready: effective_keep.map(|(n, v)| (n.as_str(), v.as_str())),
        self_pid,
    };
    #[cfg(not(feature = "win-install"))]
    let _ = (
        running_version,
        active_staged,
        &ready_prefix,
        &legacy_staged,
    );

    for (entry_name, path) in &entries {
        let retire_old = root_intact
            && strip_prefix_ci(entry_name, &old_prefix)
                .and_then(|p| p.parse::<u32>().ok())
                .is_some_and(bundle::process_gone);
        let retire_failed = root_intact
            && strip_prefix_ci(entry_name, &failed_prefix)
                .and_then(|p| p.parse::<u32>().ok())
                .is_some_and(|pid| pid != self_pid && bundle::process_gone(pid));
        let retire_staging = strip_prefix_ci(entry_name, &staging_prefix)
            .and_then(parse_pid_prefix)
            .is_some_and(|pid| pid != self_pid && bundle::process_gone(pid));
        #[cfg(feature = "win-install")]
        let is_kept = pinned_ready
            .as_ref()
            .is_some_and(|(n, _)| n.eq_ignore_ascii_case(entry_name))
            || best_unpinned
                .as_ref()
                .is_some_and(|(n, _)| n.eq_ignore_ascii_case(entry_name));
        #[cfg(feature = "win-install")]
        let retire_ready = root_intact
            && !swap_in_progress
            && !helper_running
            && !is_kept
            && ((entry_name.eq_ignore_ascii_case(&legacy_staged)
                && crate::win_install::should_retire_legacy_staged(entry_name, path, &ctx))
                || strip_prefix_ci(entry_name, &ready_prefix).is_some_and(|rest| {
                    crate::win_install::should_retire_ready(entry_name, path, rest, &ctx)
                        || crate::win_install::is_retirable_dead_pid_ready(
                            path, rest, exe_name, self_pid,
                        )
                }));
        #[cfg(not(feature = "win-install"))]
        let retire_ready = false;

        if retire_old || retire_failed || retire_staging || retire_ready {
            plain::retire_retrying(path, Some(exe_name)).ok();
        }
    }
}

/// Post-swap helper cleanup: retires superseded `.ready-*`, dead `.staging-*`/`.old-*`, and
/// legacy `.staged` siblings once `installed_version` is live at `root`.
pub fn sweep_post_apply(
    root: &Path,
    applied_staged: &Path,
    installed_version: &str,
    exe_name: &str,
    companion_dll: Option<&str>,
    store: Option<&dyn UpdateStore>,
) -> usize {
    sweep_post_apply_with_digest(
        root,
        applied_staged,
        installed_version,
        exe_name,
        companion_dll,
        store,
        &ShaDigestProvider,
    )
}

pub(super) fn sweep_post_apply_with_digest(
    root: &Path,
    applied_staged: &Path,
    installed_version: &str,
    exe_name: &str,
    companion_dll: Option<&str>,
    store: Option<&dyn UpdateStore>,
    digest: &dyn DigestProvider,
) -> usize {
    if !root.join(exe_name).is_file() {
        return 0;
    }
    #[cfg(feature = "win-install")]
    if let Some(applied_name) = applied_staged.file_name().and_then(|n| n.to_str()) {
        crate::win_install::clear_stage_receipt(root, Some(applied_name));
    }
    #[cfg(not(feature = "win-install"))]
    let _ = applied_staged;

    let Some(parent) = root.parent() else {
        return 0;
    };
    let Ok(entries) = std::fs::read_dir(parent) else {
        return 0;
    };
    let name = dir_name(root);
    let self_pid = std::process::id();

    let (old_prefix, failed_prefix, staging_prefix, ready_prefix, legacy_staged) = (
        format!(".{name}.old-"),
        format!(".{name}.failed-"),
        format!(".{name}.staging-"),
        format!(".{name}.ready-"),
        format!(".{name}.staged"),
    );
    let entries: Vec<(String, PathBuf)> = entries
        .flatten()
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .collect();

    #[cfg(feature = "win-install")]
    let pinned_ready = active_receipt_keep(
        root,
        exe_name,
        companion_dll,
        installed_version,
        store,
        false,
        digest,
    );
    #[cfg(feature = "win-install")]
    let best_unpinned = crate::win_install::pick_highest_ready_candidate(
        &entries,
        &ready_prefix,
        installed_version,
        exe_name,
        companion_dll,
        self_pid,
        pinned_ready.as_ref().map(|(n, v)| (n.as_str(), v.as_str())),
    );
    #[cfg(feature = "win-install")]
    let effective_keep = best_unpinned.as_ref().or(pinned_ready.as_ref());
    #[cfg(feature = "win-install")]
    let ctx = crate::win_install::ReadySweepContext {
        current_version: installed_version,
        exe: exe_name,
        companion_dll,
        keep_ready: effective_keep.map(|(n, v)| (n.as_str(), v.as_str())),
        self_pid,
    };
    #[cfg(not(feature = "win-install"))]
    let _ = (installed_version, companion_dll, store, digest);

    let mut swept = 0usize;
    for (entry_name, path) in &entries {
        #[cfg(feature = "win-install")]
        let is_kept = pinned_ready
            .as_ref()
            .is_some_and(|(n, _)| n.eq_ignore_ascii_case(entry_name))
            || best_unpinned
                .as_ref()
                .is_some_and(|(n, _)| n.eq_ignore_ascii_case(entry_name));
        let retire_it = if let Some(rest) = strip_prefix_ci(entry_name, &ready_prefix) {
            #[cfg(feature = "win-install")]
            {
                !is_kept
                    && (crate::win_install::should_retire_ready(entry_name, path, rest, &ctx)
                        || crate::win_install::is_retirable_dead_pid_ready(
                            path, rest, exe_name, self_pid,
                        ))
            }
            #[cfg(not(feature = "win-install"))]
            {
                let _ = rest;
                false
            }
        } else if let Some(pid) =
            strip_prefix_ci(entry_name, &staging_prefix).and_then(parse_pid_prefix)
        {
            bundle::process_gone(pid)
        } else if let Some(pid) =
            strip_prefix_ci(entry_name, &old_prefix).and_then(|p| p.parse::<u32>().ok())
        {
            pid != self_pid && bundle::process_gone(pid)
        } else if let Some(pid) =
            strip_prefix_ci(entry_name, &failed_prefix).and_then(|p| p.parse::<u32>().ok())
        {
            pid != self_pid && bundle::process_gone(pid)
        } else if entry_name.eq_ignore_ascii_case(&legacy_staged) {
            #[cfg(feature = "win-install")]
            {
                !is_kept && crate::win_install::should_retire_legacy_staged(entry_name, path, &ctx)
            }
            #[cfg(not(feature = "win-install"))]
            {
                false
            }
        } else {
            false
        };
        if retire_it && plain::retire_retrying(path, Some(exe_name)).is_ok() {
            swept += 1;
        }
    }
    swept
}

fn parse_ready_dir_pid(rest: &str) -> Option<u32> {
    if let Ok(pid) = rest.parse::<u32>() {
        return Some(pid);
    }
    let (pid_s, seq_s) = rest.split_once('-')?;
    let _seq: u64 = seq_s.parse().ok()?;
    pid_s.parse().ok()
}
