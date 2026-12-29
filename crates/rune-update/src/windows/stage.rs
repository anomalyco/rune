//! Streaming payload staging helpers for [`WindowsPlatform`]: zero-temp-file `.tar.zst` and binary
//! delta staging via [`crate::engine::UpdateEngine`], `.zip` extraction via `System32\tar.exe`,
//! `DeltaBase` chaining, and staged receipt finalization.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rune_core::handoff::without_relaunch_drops;
#[cfg(feature = "authenticode")]
use rune_core::time::now;

use crate::config::UpdaterConfig;
use crate::crypto::DigestProvider;
use crate::engine::UpdateEngine;
use crate::feed::FeedCandidate;
use crate::hooks::{DefaultHooks, UpdateHooks};
use crate::model::{DeltaPatch, Payload, PayloadFormat, TargetArch, UpdateError};
use crate::platform::{Report, StageStep};
use crate::store::{MemoryUpdateStore, UpdateStore};

use super::{
    SEQ, Staged, WindowsOptions, WindowsPlatform, beside, bundle, default_updates_dir, detect,
    first_start, flush, log, plain, receipt, stamp, sweep, verify_publisher_policy_supported,
};

/// Maximum attempts for the final staging-to-ready directory rename on Windows, covering brief
/// `ERROR_ACCESS_DENIED`, `ERROR_SHARING_VIOLATION`, and `ERROR_LOCK_VIOLATION` holds left behind
/// by extraction, verification, or filesystem scanners.
const STAGE_RENAME_TRIES: usize = 12;

fn rename_staged_with_retry(
    op: impl FnMut() -> std::io::Result<()>,
    mut sleep: impl FnMut(std::time::Duration),
) -> std::io::Result<()> {
    let mut backoff_ms = 25u64;
    crate::tx::windows::retry_transient(
        STAGE_RENAME_TRIES,
        crate::tx::windows::is_transient_restore_err,
        op,
        |_| {
            sleep(std::time::Duration::from_millis(backoff_ms));
            backoff_ms = (backoff_ms * 2).min(250);
        },
    )
}

pub(super) fn build_inner(
    exe: &Path,
    config: UpdaterConfig,
    store: Option<Arc<dyn UpdateStore>>,
    digest: &dyn DigestProvider,
    hooks: Option<Arc<dyn UpdateHooks>>,
    opts: WindowsOptions,
    make_engine: impl FnOnce(UpdaterConfig, Arc<dyn UpdateStore>) -> Arc<UpdateEngine>,
) -> Option<Arc<WindowsPlatform>> {
    if config.validate().is_err() {
        return None;
    }
    if detect::is_externally_managed() {
        log("updater: off (MSIX package-managed install)");
        return None;
    }
    if let Some(key) = opts.policy_key.as_ref()
        && super::platform::updates_disabled_by_policy(key)
    {
        log(&format!("updater: off (DisableUpdates is set under {key})"));
        return None;
    }
    if let Err(err) = verify_publisher_policy_supported(&config.trust.windows_publisher) {
        log(&format!("updater: off: {err}"));
        return None;
    }
    #[cfg(feature = "authenticode")]
    if !matches!(
        config.trust.windows_publisher,
        crate::trust::WindowsPublisherPolicy::Disabled
    ) {
        if config.build_channel == crate::model::BuildChannel::Local {
            return None;
        }
        let started = now();
        if let Err(err) =
            crate::authenticode::verify_embedded_signer(exe, &config.trust.windows_publisher)
        {
            log(&format!(
                "updater: off: {err} (checked in {} us)",
                now().saturating_duration_since(started).as_micros()
            ));
            return None;
        }
    }

    let versioned = super::versioned::VersionedLayout::detect(exe);
    let root = match versioned.as_ref() {
        Some(layout) => layout.root().to_path_buf(),
        None => exe.parent()?.to_path_buf(),
    };
    let exe_name = exe.file_name()?.to_string_lossy().into_owned();
    let updates_dir = default_updates_dir(&root, config.updates_dir.as_deref());
    if rune_core::handoff::is_inside_install_dir(&updates_dir, &root) {
        log(&format!(
            "updater: off: updates dir {} must be outside install root {}",
            updates_dir.display(),
            root.display()
        ));
        return None;
    }
    let store: Arc<dyn UpdateStore> =
        store.unwrap_or_else(|| Arc::new(MemoryUpdateStore::default()));
    let hooks: Arc<dyn UpdateHooks> = hooks.unwrap_or_else(|| Arc::new(DefaultHooks));

    if versioned.is_none() && !root.join(&exe_name).is_file() {
        plain::repair_interrupted_with(
            &root,
            &exe_name,
            config.companion_dll.as_deref(),
            Some(store.as_ref()),
            digest,
        );
    }
    let active_dir = versioned
        .as_ref()
        .map(|l| l.current_dir().unwrap_or_else(|| l.running_version_dir().to_path_buf()));
    let _ = receipt::at_with_digest(
        active_dir.as_deref().unwrap_or(&root),
        &exe_name,
        config.companion_dll.as_deref(),
        store.as_ref(),
        digest,
    );
    sweep::sweep_with_digest(
        &root,
        &updates_dir,
        &config.current_version,
        &exe_name,
        config.companion_dll.as_deref(),
        &config.sweep_helper_prefixes,
        Some(store.as_ref()),
        None,
        digest,
    );
    if let Some(ref layout) = versioned {
        super::versioned::sweep_old_versions(layout, None);
    }

    let owned = resolve_owned(&root, &config, &opts);
    let preferred_targets = if opts.preferred_targets.is_empty() {
        default_windows_targets()
    } else {
        opts.preferred_targets
    };
    let relaunch_args = opts
        .relaunch_args
        .unwrap_or_else(|| without_relaunch_drops(std::env::args_os().skip(1).collect()));
    let external_installer_url = opts
        .external_installer_url
        .map(|u| u.trim().to_owned())
        .filter(|u| !u.is_empty());
    let engine = make_engine(config.clone(), store.clone());
    engine.set_resume_dir(updates_dir.clone());

    Some(Arc::new(WindowsPlatform {
        config,
        engine,
        store,
        hooks,
        root,
        versioned,
        exe_name,
        updates_dir,
        owned,
        preferred_targets,
        relaunch_args,
        external_installer_url,
        found: Mutex::new(None),
        staged: Mutex::new(None),
        last_install_failure: Mutex::new(None),
        last_stage_allows_fallback: AtomicBool::new(true),
    }))
}

struct DirCleanupGuard(PathBuf);

impl Drop for DirCleanupGuard {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

impl WindowsPlatform {
    pub(super) fn verify_staged_channel(&self, staged: &Staged) -> Result<(), String> {
        let active = self.engine.feed_channel();
        let in_mem_mismatch = staged
            .channel
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_some_and(|ch| ch != active.trim());
        let store_mismatch =
            receipt::staged(self.store.as_ref()).is_some_and(|r| !r.matches_channel(&active));
        #[cfg(feature = "win-install")]
        let disk_mismatch = crate::win_install::read_stage_receipt(&self.root)
            .is_some_and(|r| !r.matches_channel(&active));
        #[cfg(not(feature = "win-install"))]
        let disk_mismatch = false;
        if in_mem_mismatch || store_mismatch || disk_mismatch {
            if let Ok(mut slot) = self.staged.lock() {
                *slot = None;
            }
            receipt::clear_stage(&self.root, self.store.as_ref());
            #[cfg(feature = "win-install")]
            crate::win_install::clear_stage_receipt(&self.root, None);
            plain::retire_retrying(&staged.dir, Some(&self.exe_name)).ok();
            return Err(format!(
                "refusing to apply staged update from a different channel (active channel: '{active}')"
            ));
        }
        Ok(())
    }

    pub(super) fn switch_feed_channel_impl(
        &self,
        channel: &str,
        switch: crate::feed::ChannelSwitch,
        feed: Option<std::sync::Arc<dyn crate::feed::Feed>>,
    ) -> Result<(), String> {
        let previous = self.engine.feed_channel();
        self.engine
            .set_feed_channel(channel, switch, feed)
            .map_err(|e| e.to_string())?;
        let next = self.engine.feed_channel();
        if let Ok(mut slot) = self.found.lock() {
            *slot = None;
        }
        let switched = previous.trim() != next.trim();
        let prev = self.staged.lock().ok().and_then(|mut slot| {
            let drop_it = slot.as_ref().is_some_and(|st| {
                switched
                    || st
                        .channel
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .is_some_and(|ch| ch != next.trim())
            });
            drop_it.then(|| slot.take()).flatten()
        });
        if let Some(st) = prev {
            plain::retire_retrying(&st.dir, Some(&self.exe_name)).ok();
        }
        if let Some(r) = receipt::staged(self.store.as_ref())
            && (switched || !r.matches_channel(&next))
        {
            let path = r.staged_path(&self.root);
            receipt::clear_stage(&self.root, self.store.as_ref());
            plain::retire_retrying(&path, Some(&self.exe_name)).ok();
        }
        #[cfg(feature = "win-install")]
        if let Some(disk) = crate::win_install::read_stage_receipt(&self.root)
            && (switched || !disk.matches_channel(&next))
        {
            crate::win_install::clear_stage_receipt(&self.root, Some(&disk.dir));
            if let Some(parent) = self.root.parent() {
                plain::retire_retrying(&parent.join(&disk.dir), Some(&self.exe_name)).ok();
            }
        }
        Ok(())
    }

    pub(super) fn current_delta_base(&self) -> Option<(String, String, PathBuf)> {
        if let Some(st) = self.staged.lock().ok().and_then(|s| s.clone())
            && st.dir.is_dir()
        {
            return Some((st.sha256, st.version, st.dir));
        }
        let r = receipt::staged(self.store.as_ref())?;
        let path = r.staged_path(&self.root);
        bundle::matches_id_for_version_with(
            &path,
            &self.exe_name,
            self.config.companion_dll.as_deref(),
            &r.bundle,
            &r.version,
            self.engine.digest_provider().as_ref(),
        )
        .then_some((r.sha256, r.version, path))
    }

    pub(super) fn stage_one(
        &self,
        cand: &FeedCandidate,
        payload: &Payload,
        delta: Option<(&DeltaPatch, &Path)>,
        report: Report<'_>,
    ) -> Result<Staged, UpdateError> {
        let cancel_gen = self.engine.cancellation_generation();
        self.engine.check_cancelled(cancel_gen)?;
        let pid = std::process::id();
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let unpack = beside(&self.root, &format!("staging-{pid}-{seq}"));
        let _unpack_guard = DirCleanupGuard(unpack.clone());
        std::fs::create_dir_all(&unpack)
            .map_err(|e| UpdateError::io(format!("could not create unpack dir: {e}")))?;

        let target_sha = payload.checksum.to_hex();
        let (app, verified_stamp) = if let Some((patch, base_dir)) = delta {
            #[cfg(feature = "delta")]
            {
                self.engine
                    .stream_and_apply_delta(base_dir, patch, &unpack, None, report)?;
                report(StageStep::Verifying, 0, 0);
                let verified_stamp = self.verify_dir_and_stamp(&unpack)?;
                let allow_any_channel = matches!(
                    self.config.trust.windows_publisher,
                    crate::trust::WindowsPublisherPolicy::Disabled
                );
                bundle::verify_version_banner_with_options(
                    &unpack.join(&self.exe_name),
                    &self.config.app_slug,
                    &self.config.app_name,
                    &cand.offer.version,
                    self.config.build_channel,
                    allow_any_channel,
                )
                .map_err(UpdateError::verification)?;
                (unpack.clone(), verified_stamp)
            }
            #[cfg(not(feature = "delta"))]
            {
                let _ = (patch, base_dir);
                return Err(UpdateError::unsupported(
                    "binary delta support is disabled in this build",
                ));
            }
        } else {
            self.unpack_full_payload(payload, &unpack, pid, seq, report)?;
            let app = bundle::locate(&unpack, &self.exe_name).map_err(UpdateError::verification)?;
            report(StageStep::Verifying, 0, 0);
            let verified_stamp = self.verify_dir_and_stamp(&app)?;
            (app, verified_stamp)
        };

        let had_companion_dll = verify_companion_dll_if_needed(
            &app,
            &self.exe_name,
            self.config.companion_dll.as_deref(),
            false,
        )
        .map_err(UpdateError::verification)?;

        self.engine.check_cancelled(cancel_gen)?;
        let dest = beside(&self.root, &format!("ready-{target_sha}-{pid}-{seq}"));
        if std::fs::symlink_metadata(&dest).is_ok() {
            return Err(UpdateError::io(format!(
                "could not stage the update: {} already exists",
                dest.display()
            )));
        }
        rename_staged_with_retry(|| std::fs::rename(&app, &dest), std::thread::sleep)
            .map_err(|e| UpdateError::io(format!("could not stage the update: {e}")))?;
        let stage_channel = if cand.channel.trim().is_empty() {
            self.engine.feed_channel()
        } else {
            cand.channel.clone()
        };
        if let Err(e) = receipt::stage_with_channel_and_digest(
            &self.root,
            &dest,
            &self.exe_name,
            self.config.companion_dll.as_deref(),
            &cand.offer.version,
            &target_sha,
            Some(&stage_channel),
            self.store.as_ref(),
            self.engine.digest_provider().as_ref(),
        ) {
            plain::retire_retrying(&dest, Some(&self.exe_name)).ok();
            return Err(UpdateError::io(e));
        }
        flush(&dest);
        if self.config.prewarm {
            first_start(&dest.join(&self.exe_name));
        }
        Ok(Staged {
            version: cand.offer.version.clone(),
            sha256: target_sha,
            dir: dest,
            had_companion_dll,
            channel: Some(stage_channel),
            verified_stamp: verified_stamp.filter(|b| b.dll.is_some() == had_companion_dll),
        })
    }

    pub(super) fn capture_policy_stamp(&self, dir: &Path) -> Option<stamp::BundleStamp> {
        #[cfg(feature = "authenticode")]
        {
            if !matches!(
                &self.config.trust.windows_publisher,
                crate::trust::WindowsPublisherPolicy::AnyOf(allowed) if !allowed.is_empty()
            ) {
                return None;
            }
            stamp::stamp_bundle(dir, &self.exe_name, self.config.companion_dll.as_deref())
        }
        #[cfg(not(feature = "authenticode"))]
        {
            let _ = dir;
            None
        }
    }

    fn verify_dir_and_stamp(&self, app: &Path) -> Result<Option<stamp::BundleStamp>, UpdateError> {
        let before = self.capture_policy_stamp(app);
        self.verify_dir(app).map_err(UpdateError::verification)?;
        let after = self.capture_policy_stamp(app);
        Ok(before.filter(|b| after.as_ref() == Some(b)))
    }

    pub(super) fn verify_dir(&self, app: &Path) -> Result<(), String> {
        let files = bundle::validate_and_collect_binaries(app)?;
        if !bundle::has_regular_file(&app.join(&self.exe_name))? {
            return Err(format!("the update has no {}", self.exe_name));
        }
        verify_publisher_policy_supported(&self.config.trust.windows_publisher)
            .map_err(|e| e.to_string())?;
        #[cfg(feature = "authenticode")]
        if !matches!(
            self.config.trust.windows_publisher,
            crate::trust::WindowsPublisherPolicy::Disabled
        ) {
            for file in &files {
                crate::authenticode::verify_file(file, &self.config.trust.windows_publisher)
                    .map_err(|e| e.to_string())?;
            }
        }
        #[cfg(not(feature = "authenticode"))]
        let _ = files;
        Ok(())
    }

    fn unpack_full_payload(
        &self,
        payload: &Payload,
        unpack: &Path,
        pid: u32,
        seq: u64,
        report: Report<'_>,
    ) -> Result<(), UpdateError> {
        match payload.format {
            #[cfg(feature = "tar-zst")]
            PayloadFormat::TarZst | PayloadFormat::Zip => self.engine.stream_or_unpack_archive(
                payload,
                unpack,
                crate::tar_zst::Policy::default(),
                |zip, into| bundle::unpack_zip(zip, into).map_err(UpdateError::io),
                report,
            ),
            #[cfg(not(feature = "tar-zst"))]
            PayloadFormat::Zip => {
                let dl = self.updates_dir.join(format!("download-{pid}-{seq}"));
                let _dl_guard = DirCleanupGuard(dl.clone());
                let archive =
                    self.engine
                        .download_verified_payload(payload, &dl, "update.zip", |phase| {
                            if let crate::model::StagePhase::Downloading { downloaded, total } =
                                phase
                            {
                                report(
                                    StageStep::Downloading { delta: false },
                                    downloaded,
                                    total.unwrap_or(payload.size),
                                );
                            }
                        })?;
                report(StageStep::Unpacking, 0, 0);
                bundle::unpack_zip(&archive, unpack).map_err(UpdateError::io)
            }
            PayloadFormat::RawBinary => {
                let dl = self.updates_dir.join(format!("download-{pid}-{seq}"));
                let _dl_guard = DirCleanupGuard(dl.clone());
                let archive = self.engine.download_verified_payload(
                    payload,
                    &dl,
                    "payload.bin",
                    |phase| {
                        if let crate::model::StagePhase::Downloading { downloaded, total } = phase {
                            report(
                                StageStep::Downloading { delta: false },
                                downloaded,
                                total.unwrap_or(payload.size),
                            );
                        }
                    },
                )?;
                report(StageStep::Unpacking, 0, 0);
                std::fs::copy(&archive, unpack.join(&self.exe_name))
                    .map(|_| ())
                    .map_err(|e| UpdateError::io(format!("could not place raw binary: {e}")))
            }
            other => Err(UpdateError::unsupported(format!(
                "unsupported Windows payload format: {other:?}"
            ))),
        }
    }
}

pub(super) fn verify_companion_dll_if_needed(
    dir: &Path,
    exe_name: &str,
    companion_dll: Option<&str>,
    require_companion_dll: bool,
) -> Result<bool, String> {
    let exe = dir.join(exe_name);
    let exe_meta = std::fs::symlink_metadata(&exe)
        .ok()
        .filter(|m| m.file_type().is_file())
        .ok_or_else(|| format!("the staged update lost {}", exe.display()))?;
    let Some(dll_name) = companion_dll else {
        return Ok(false);
    };
    let dll = dir.join(dll_name);
    let meta = std::fs::symlink_metadata(&dll).ok();
    if meta.as_ref().is_some_and(|m| m.file_type().is_file()) {
        Ok(true)
    } else if meta.is_some()
        || require_companion_dll
        || exe_meta.len() < super::THIN_LAUNCHER_MAX_BYTES
    {
        Err(format!("the staged update lost {}", dll.display()))
    } else {
        Ok(false)
    }
}

pub(super) fn resolve_owned(root: &Path, config: &UpdaterConfig, opts: &WindowsOptions) -> bool {
    if opts.force_owned
        || matches!(
            config.trust.windows_publisher,
            crate::trust::WindowsPublisherPolicy::Disabled
        )
    {
        return true;
    }
    #[cfg(feature = "win-install")]
    if let Some(ref spec) = opts.product {
        return resolve_owned_under(root, spec, crate::win_install::UNINSTALL_KEY);
    }
    let _ = root;
    false
}

#[cfg(feature = "win-install")]
fn resolve_owned_under(
    root: &Path,
    spec: &crate::win_install::ProductSpec,
    uninstall_base: &str,
) -> bool {
    match crate::win_install::receipt::check_receipt(spec, root) {
        Some(true) => return true,
        Some(false) => {
            // Legacy receipts omit `app_id`; refuse adoption when another registered Uninstall
            // entry owns `root` and `spec` itself does not.
            return crate::win_install::registry::owned_entry_at_under(uninstall_base, spec, root)
                || !crate::win_install::registry::foreign_entry_at_under(
                    uninstall_base,
                    spec,
                    root,
                );
        }
        None => {}
    }
    if std::fs::symlink_metadata(root.join(crate::win_install::RECEIPT)).is_ok() {
        return false;
    }
    if crate::win_install::registry::owned_entry_at_under(uninstall_base, spec, root) {
        return crate::win_install::write_receipt(spec, root).is_ok();
    }
    false
}

pub(super) fn windows_target_prefix() -> &'static str {
    match TargetArch::current() {
        Some(TargetArch::Aarch64) => "windows-arm64",
        _ => "windows-x64",
    }
}

pub(super) fn default_windows_targets() -> Vec<String> {
    let keys: &[&str] = match TargetArch::current() {
        Some(TargetArch::Aarch64) => &["windows-arm64-zst", "windows-aarch64", "windows-arm64"],
        _ => &["windows-x64-zst", "windows-x86_64", "windows-x64"],
    };
    keys.iter().map(|s| (*s).to_owned()).collect()
}

const MAX_BUNDLE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

pub(super) fn validate_and_collect_binaries(root: &Path) -> Result<Vec<PathBuf>, String> {
    bundle::ensure_real_dir(root, "bundle directory")?;
    let mut stack = vec![root.to_path_buf()];
    let mut binaries = Vec::new();
    let mut entries_seen = 0usize;
    let mut total_bytes = 0u64;
    while let Some(dir) = stack.pop() {
        let entries = std::fs::read_dir(&dir)
            .map_err(|e| format!("could not read bundle dir {}: {e}", dir.display()))?;
        for entry in entries {
            let path = entry
                .map_err(|e| format!("could not read bundle entry in {}: {e}", dir.display()))?
                .path();
            let meta = std::fs::symlink_metadata(&path)
                .map_err(|e| format!("could not inspect {}: {e}", path.display()))?;
            if bundle::is_reparse_or_symlink(&meta) {
                return Err(bundle::reparse_err(&path));
            }
            entries_seen = entries_seen
                .checked_add(1)
                .ok_or_else(|| "staged bundle entry count overflow".to_string())?;
            if entries_seen > bundle::MAX_BUNDLE_ENTRIES {
                return Err(format!(
                    "bundle exceeds {} entries",
                    bundle::MAX_BUNDLE_ENTRIES
                ));
            }
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                total_bytes = total_bytes
                    .checked_add(meta.len())
                    .filter(|&n| n <= MAX_BUNDLE_BYTES)
                    .ok_or_else(|| format!("bundle exceeds {MAX_BUNDLE_BYTES} bytes"))?;
                if bundle::has_binary_ext(&path) {
                    binaries.push(path);
                }
            } else {
                return Err(format!(
                    "refusing unsupported bundle entry: {}",
                    path.display()
                ));
            }
        }
    }
    Ok(binaries)
}

#[cfg(all(test, feature = "ed25519-sign"))]
#[path = "stage_tests.rs"]
mod tests;

#[cfg(all(test, feature = "win-install"))]
mod ownership_tests {
    use std::sync::atomic::Ordering;

    use rune_core::win_reg::CURRENT_USER;

    use super::{DirCleanupGuard, SEQ, resolve_owned_under};
    use crate::win_install::{ProductSpec, RECEIPT, has_receipt, registry, write_receipt};

    struct RegCleanupGuard(String);

    impl Drop for RegCleanupGuard {
        fn drop(&mut self) {
            CURRENT_USER.remove_tree(&self.0).ok();
        }
    }

    #[test]
    fn resolve_owned_rejects_suffix_prefix_and_foreign_receipts() {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let sb = std::env::temp_dir().join(format!("rune-update-owned-{pid}-{seq}"));
        std::fs::remove_dir_all(&sb).ok();
        let _dir_guard = DirCleanupGuard(sb.clone());
        let reg_base = format!(r"Software\RuneUpdateTest\StageOwned-{pid}-{seq}");
        CURRENT_USER.remove_tree(&reg_base).ok();
        let _reg_guard = RegCleanupGuard(reg_base.clone());

        let stable_root = sb.join("Stable");
        let test_root = sb.join("Test");
        let beta_root = sb.join("Beta");
        let unreg_root = sb.join("Unreg");
        let legacy_root = sb.join("Legacy");
        for dir in [
            &stable_root,
            &test_root,
            &beta_root,
            &unreg_root,
            &legacy_root,
        ] {
            std::fs::create_dir_all(dir).unwrap();
        }

        let stable = ProductSpec::new("Demo", "com.example.demo", "demo.exe", "1.0.0")
            .with_channels("stable", "stable");
        let test_ch = ProductSpec::new("Demo Test", "com.example.demo.test", "demo.exe", "1.0.0")
            .with_channels("test", "test");
        let legacy = ProductSpec::new("Demo Legacy", "com.example.legacy", "demo.exe", "0.9.0");
        registry::write_entry_under(&reg_base, &stable, &stable_root, 100).unwrap();
        registry::write_entry_under(&reg_base, &test_ch, &test_root, 100).unwrap();
        registry::write_entry_under(&reg_base, &legacy, &legacy_root, 100).unwrap();

        // Default spec and explicit prefix-only family must never adopt a `.test` channel root.
        assert!(!resolve_owned_under(&test_root, &stable, &reg_base));
        assert!(!test_root.join(RECEIPT).exists());
        let prefixed = stable.clone().with_family("com.example.demo", Vec::new());
        assert!(!resolve_owned_under(&test_root, &prefixed, &reg_base));
        assert!(!test_root.join(RECEIPT).exists());

        // An existing foreign receipt blocks adoption even when listed explicitly in `family_ids`.
        write_receipt(&test_ch, &test_root).unwrap();
        let explicit_test = stable
            .clone()
            .with_family("", vec!["com.example.demo.test".to_owned()]);
        assert!(!resolve_owned_under(&test_root, &explicit_test, &reg_base));
        assert!(has_receipt(&test_ch, &test_root));
        assert!(!has_receipt(&stable, &test_root));

        // Exact `app_id` and explicit legacy `family_ids` without a receipt backfill cleanly.
        let with_legacy = stable
            .clone()
            .with_family("", vec!["com.example.legacy".to_owned()]);
        assert!(resolve_owned_under(&legacy_root, &with_legacy, &reg_base));
        assert!(has_receipt(&with_legacy, &legacy_root));
        assert!(resolve_owned_under(&stable_root, &stable, &reg_base));
        assert!(has_receipt(&stable, &stable_root));

        // Same app/artifact/channel differing only by `.beta` `app_id` must not accept each other.
        let same_beta = stable.clone().with_app_id("com.example.demo.beta");
        registry::write_entry_under(&reg_base, &same_beta, &beta_root, 100).unwrap();
        write_receipt(&same_beta, &beta_root).unwrap();
        assert!(!resolve_owned_under(&beta_root, &stable, &reg_base));
        assert!(!resolve_owned_under(&beta_root, &prefixed, &reg_base));
        assert!(has_receipt(&same_beta, &beta_root));

        // Legacy receipt omitting `app_id` is rejected when another Uninstall entry owns `root`,
        // but remains accepted when unregistered or owned by `spec`.
        for (dir, want) in [
            (&beta_root, false),
            (&unreg_root, true),
            (&stable_root, true),
        ] {
            let legacy_json = rune_json::json!({
                "app": "demo",
                "artifact": "demo",
                "channel": "stable",
                "method": "direct",
                "root": dir.to_string_lossy().into_owned(),
            });
            std::fs::write(dir.join(RECEIPT), rune_json::to_vec(&legacy_json).unwrap()).unwrap();
            assert_eq!(
                resolve_owned_under(dir, &stable, &reg_base),
                want,
                "{dir:?}"
            );
        }
    }
}
