//! Windows self-updater backend supporting both single-`.exe` and thin-launcher (`.exe` + `.dll`)
//! per-user installations.
//!
//! All executable names, companion DLL names, publisher CNs, policy keys, helper prefixes, and
//! channels come from [`UpdaterConfig`] and [`WindowsOptions`] — zero hardcoded app constants or
//! `option_env!` reads.

// Workspace lints deny unsafe_code here; narrow Win32 FFI leaf functions opt in locally.

pub mod bundle;
pub mod detect;
pub mod handoff_spawn;
mod handover;
pub mod plain;
mod platform;
pub(crate) mod progress;
mod publish;
pub mod receipt;
pub(crate) mod recovery;
mod stage;
pub(crate) mod stamp;
pub mod supervisor;
pub mod sweep;
mod timing;
pub mod txf;
pub mod versioned;
pub mod warm;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::config::UpdaterConfig;
use crate::crypto::ShaDigestProvider;
use crate::engine::{DeltaBase, UpdateEngine};
use crate::feed::{Feed, FeedCandidate, FeedOutcome};
use crate::hooks::UpdateHooks;
use crate::machine::Target;
use crate::model::{DeliveryMode, InstallKind, TargetArch, TargetOs, TargetPlatform};
use crate::platform::{Platform, Report};
use crate::store::UpdateStore;
use crate::transport::Transport;

pub use bundle::{
    StandbyWarmGuard, first_start, flush, verify_version_banner,
    verify_version_banner_with_options, warm_standby_image_pages,
};
pub use detect::{is_externally_managed, verify_publisher_policy_supported};
pub use handoff_spawn::{FAULT_CROSS_DEVICE_EXDEV, hand_off_staged};
pub use handover::PendingVersion;
pub use supervisor::{run_if_asked, run_if_asked_with, run_if_asked_with_digest};
#[cfg(feature = "win-install")]
pub use supervisor::{run_if_asked_with_ui, run_if_asked_with_ui_and_digest};

pub(super) static SEQ: AtomicU64 = AtomicU64::new(1);
/// Thin-launcher executables are small stubs (< 4 MiB) that load a companion DLL; legacy
/// standalone single-file executables are >= 4 MiB.
pub(super) const THIN_LAUNCHER_MAX_BYTES: u64 = 4 * 1024 * 1024;

/// Optional Windows-specific backend knobs supplied alongside [`UpdaterConfig`].
#[derive(Clone, Debug, Default)]
pub struct WindowsOptions {
    /// Optional Group Policy registry subkey checked for `DisableUpdates != 0` under HKLM/HKCU.
    pub policy_key: Option<String>,
    /// Optional product spec for checking `install.json` / setup ownership.
    #[cfg(feature = "win-install")]
    pub product: Option<crate::win_install::ProductSpec>,
    /// Preferred feed target keys in descending priority order (empty uses arch defaults).
    pub preferred_targets: Vec<String>,
    /// Override relaunch args (defaults to current process args filtered by `without_relaunch_drops`).
    pub relaunch_args: Option<Vec<OsString>>,
    /// Optional fallback manual installer URL used when the configured feed has no external
    /// `<target>-setup` artifact URL.
    pub external_installer_url: Option<String>,
    /// Force `owned = true` (e.g. for loopback integration tests without `install.json`).
    pub force_owned: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct Staged {
    pub(crate) version: String,
    pub(crate) sha256: String,
    pub(crate) dir: PathBuf,
    pub(crate) had_companion_dll: bool,
    pub(crate) channel: Option<String>,
    /// Handle-bound stamp captured immediately around full Authenticode verification under an
    /// active `WindowsPublisherPolicy::AnyOf` (`None` when unverified, under `Disabled`, or when
    /// `FileIdInfo` / `FILE_BASIC_INFO` timestamps are unavailable).
    pub(crate) verified_stamp: Option<stamp::BundleStamp>,
}

/// Full Windows [`Platform`] implementation driven by [`crate::service::UpdaterService`].
pub struct WindowsPlatform {
    pub(super) config: UpdaterConfig,
    pub(super) engine: Arc<UpdateEngine>,
    pub(super) store: Arc<dyn UpdateStore>,
    hooks: Arc<dyn UpdateHooks>,
    pub(super) root: PathBuf,
    pub(super) versioned: Option<versioned::VersionedLayout>,
    pub(super) exe_name: String,
    pub(super) updates_dir: PathBuf,
    owned: bool,
    preferred_targets: Vec<String>,
    relaunch_args: Vec<OsString>,
    external_installer_url: Option<String>,
    found: Mutex<Option<FeedCandidate>>,
    pub(crate) staged: Mutex<Option<Staged>>,
    last_install_failure: Mutex<Option<crate::platform::LastApplyFailure>>,
    last_stage_allows_fallback: AtomicBool,
}

pub use platform::platform;
pub(crate) use platform::platform_with;

impl WindowsPlatform {
    /// Builds a Windows updater backend wired to explicit `feed`, `transport`, `store`, and `hooks`.
    pub fn build(
        exe: &Path,
        config: UpdaterConfig,
        feed: Arc<dyn Feed>,
        transport: Arc<dyn Transport>,
        store: Option<Arc<dyn UpdateStore>>,
        hooks: Option<Arc<dyn UpdateHooks>>,
        opts: WindowsOptions,
    ) -> Option<Arc<Self>> {
        stage::build_inner(
            exe,
            config,
            store,
            &ShaDigestProvider,
            hooks,
            opts,
            |cfg, st| Arc::new(UpdateEngine::new(cfg, feed, transport, st)),
        )
    }

    /// Builds a Windows updater backend sharing an explicit [`UpdateEngine`] (including its
    /// config, feed, transport, store, [`crate::SignatureVerifier`], and [`crate::DigestProvider`]).
    pub fn with_engine(
        exe: &Path,
        engine: Arc<UpdateEngine>,
        hooks: Option<Arc<dyn UpdateHooks>>,
        opts: WindowsOptions,
    ) -> Option<Arc<Self>> {
        let config = engine.config().clone();
        let store = engine.store().clone();
        let digest = engine.digest_provider().clone();
        stage::build_inner(
            exe,
            config,
            Some(store),
            digest.as_ref(),
            hooks,
            opts,
            |_, _| engine,
        )
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Returns the detected opt-in per-version layout, or `None` for a flat install.
    pub fn versioned_layout(&self) -> Option<&versioned::VersionedLayout> {
        self.versioned.as_ref()
    }

    fn delta_root(&self) -> &Path {
        self.versioned.as_ref().map_or(&self.root, versioned::VersionedLayout::running_version_dir)
    }
    fn active_bundle_dir(&self) -> PathBuf {
        self.versioned.as_ref().and_then(versioned::VersionedLayout::current_dir).unwrap_or_else(|| self.delta_root().to_path_buf())
    }

    pub fn updates_dir(&self) -> &Path {
        &self.updates_dir
    }

    pub fn staged_dir(&self) -> Option<PathBuf> {
        self.staged
            .lock()
            .ok()
            .and_then(|s| s.as_ref().map(|st| st.dir.clone()))
    }

    /// Hands off the currently staged bundle to the out-of-process `--apply-update` helper and
    /// returns `Ok(Some(child))`, or `Ok(None)` when the staged bundle is already installed at
    /// `root`.
    pub fn hand_off_child(&self, relaunch: bool) -> Result<Option<Child>, String> {
        self.hand_off_child_at(relaunch, crate::apply::handoff_click_epoch_us(relaunch))
    }

    fn hand_off_child_at(
        &self,
        relaunch: bool,
        click_epoch_us: Option<u64>,
    ) -> Result<Option<Child>, String> {
        if let Some(ref layout) = self.versioned {
            return handover::install_versioned_standard(self, layout, relaunch);
        }
        let staged = self
            .staged
            .lock()
            .ok()
            .and_then(|s| s.clone())
            .ok_or_else(|| "No staged update ready to install.".to_owned())?;
        self.verify_staged_channel(&staged)?;
        let digest = self.engine.digest_provider().as_ref();
        if receipt::at_with_digest(
            &self.root,
            &self.exe_name,
            self.config.companion_dll.as_deref(),
            self.store.as_ref(),
            digest,
        )
        .is_some_and(|r| {
            r.version == staged.version
                && r.sha256 == staged.sha256
                && bundle::matches_id_with(
                    &self.root,
                    &self.exe_name,
                    self.config.companion_dll.as_deref(),
                    &r.bundle,
                    digest,
                )
        }) {
            return Ok(None);
        }
        let verify_began = rune_core::time::now();
        if let Err(e) = self.verify_quick_inner(
            &staged.dir,
            staged.had_companion_dll,
            staged.verified_stamp.as_ref(),
        ) {
            if let Ok(mut slot) = self.last_install_failure.lock() {
                *slot = Some(crate::platform::LastApplyFailure {
                    version: staged.version.clone(),
                    digest: Some(staged.sha256.clone()),
                    kind: crate::store::ApplyFailureKind::VerificationFailed,
                    message: e.clone(),
                });
            }
            return Err(e);
        }
        let verify_quick_us = crate::apply::elapsed_us_since(verify_began);
        handoff_spawn::hand_off_staged_with_telemetry(
            &self.root,
            &staged.dir,
            &self.updates_dir,
            &self.exe_name,
            self.config.companion_dll.as_deref(),
            &self.config.helper_prefix,
            &staged.version,
            &staged.sha256,
            relaunch,
            &self.relaunch_args,
            click_epoch_us,
            Some(verify_quick_us),
        )
        .map(Some)
    }

    /// Resolves **strictly** the canonical Windows installer URL (`<arch>-setup` or explicit
    /// non-blank host `external_installer_url`), never substituting a `.tar.zst` archive payload.
    fn canonical_installer_url(&self) -> Option<String> {
        let setup_slug = format!("{}-setup", stage::windows_target_prefix());
        self.engine
            .external_installer_url_strict(&setup_slug)
            .or_else(|| {
                self.external_installer_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|u| !u.is_empty())
                    .map(str::to_owned)
            })
    }

    fn resolve_external_url(&self, cand: Option<&FeedCandidate>) -> Option<String> {
        if let Some(url) = self.canonical_installer_url() {
            return Some(url);
        }
        let setup_slug = format!("{}-setup", stage::windows_target_prefix());
        self.engine
            .external_download_url_for(cand, &setup_slug, true)
            .map(|u| u.trim().to_owned())
            .filter(|u| !u.is_empty())
    }

    fn verify_quick_inner(
        &self,
        dir: &Path,
        require_companion_dll: bool,
        verified_stamp: Option<&stamp::BundleStamp>,
    ) -> Result<bool, String> {
        let has_companion_dll = stage::verify_companion_dll_if_needed(
            dir,
            &self.exe_name,
            self.config.companion_dll.as_deref(),
            require_companion_dll,
        )?;
        verify_publisher_policy_supported(&self.config.trust.windows_publisher)
            .map_err(|e| e.to_string())?;
        #[cfg(feature = "authenticode")]
        if !matches!(
            self.config.trust.windows_publisher,
            crate::trust::WindowsPublisherPolicy::Disabled
        ) {
            let dll_name = has_companion_dll
                .then_some(self.config.companion_dll.as_deref())
                .flatten();
            verify_staged_authenticode(
                dir,
                &self.exe_name,
                dll_name,
                verified_stamp,
                |path| {
                    crate::authenticode::verify_embedded_signer(
                        path,
                        &self.config.trust.windows_publisher,
                    )
                    .is_ok()
                },
                |path| {
                    crate::authenticode::verify_file(path, &self.config.trust.windows_publisher)
                        .map_err(|e| e.to_string())
                },
            )?;
        }
        #[cfg(not(feature = "authenticode"))]
        let _ = verified_stamp;
        Ok(has_companion_dll)
    }

    pub(crate) fn verify_quick(
        &self,
        dir: &Path,
        require_companion_dll: bool,
    ) -> Result<(), String> {
        self.verify_quick_inner(dir, require_companion_dll, None)
            .map(|_| ())
    }

    fn run_sweep(&self, keep: Option<(&Path, &str)>) {
        sweep::sweep_with_digest(
            &self.root,
            &self.updates_dir,
            &self.config.current_version,
            &self.exe_name,
            self.config.companion_dll.as_deref(),
            &self.config.sweep_helper_prefixes,
            Some(self.store.as_ref()),
            keep,
            self.engine.digest_provider().as_ref(),
        );
        if let Some(ref layout) = self.versioned {
            versioned::sweep_old_versions(layout, keep.map(|(_, v)| v));
        }
    }
}

impl Platform for WindowsPlatform {
    fn version(&self) -> &str {
        &self.config.current_version
    }

    fn check(&self) -> Result<Option<Target>, String> {
        let active_staged = self
            .staged
            .lock()
            .ok()
            .and_then(|s| s.as_ref().map(|st| (st.dir.clone(), st.version.clone())));
        self.run_sweep(
            active_staged
                .as_ref()
                .map(|(d, v)| (d.as_path(), v.as_str())),
        );
        if let Some(installed) = receipt::at_with_digest(
            &self.active_bundle_dir(),
            &self.exe_name,
            self.config.companion_dll.as_deref(),
            self.store.as_ref(),
            self.engine.digest_provider().as_ref(),
        ) && installed.version != self.config.current_version
        {
            return Ok(Some(Target::Installed(installed.version)));
        }

        let target_refs: Vec<&str> = self.preferred_targets.iter().map(String::as_str).collect();
        let platform = TargetPlatform {
            os: TargetOs::Windows,
            arch: TargetArch::current().unwrap_or(TargetArch::X86_64),
            install: if self.config.companion_dll.is_some() {
                InstallKind::WindowsThinBundle
            } else {
                InstallKind::WindowsBundle
            },
        };
        let outcome = self
            .engine
            .check_feed_required(platform, &target_refs)
            .map_err(|e| e.to_string())?;
        match outcome {
            FeedOutcome::UpToDate
            | FeedOutcome::NotModified
            | FeedOutcome::NoTarget
            | FeedOutcome::RolloutDeferred { .. } => Ok(None),
            FeedOutcome::Available(cand) => {
                let version = cand.offer.version.clone();
                let delivery = cand.offer.delivery.clone();
                let external_url = self.resolve_external_url(Some(&cand));
                if let Ok(mut slot) = self.found.lock() {
                    *slot = Some(*cand);
                }
                let missing_url = || {
                    format!(
                        "no external installer download URL available for target {}-setup",
                        stage::windows_target_prefix()
                    )
                };
                match delivery {
                    DeliveryMode::AlreadyInstalled => Ok(Some(Target::Installed(version))),
                    DeliveryMode::ExternalDownload { url } => {
                        let resolved = Some(url.trim().to_owned())
                            .filter(|u| !u.is_empty())
                            .or(external_url)
                            .ok_or_else(missing_url)?;
                        Ok(Some(Target::External {
                            version,
                            url: resolved,
                        }))
                    }
                    DeliveryMode::InAppRestart => {
                        if !self.owned || plain::check_replaceable(&self.root).is_err() {
                            let url = external_url.ok_or_else(missing_url)?;
                            return Ok(Some(Target::External { version, url }));
                        }
                        if self
                            .store
                            .load()
                            .ok()
                            .is_some_and(|d| d.is_mechanism_blocked(&version))
                            && self.root.join(&self.exe_name).is_file()
                            && let Some(url) = self.canonical_installer_url()
                        {
                            return Ok(Some(Target::External { version, url }));
                        }
                        Ok(Some(Target::Restart(version)))
                    }
                }
            }
        }
    }

    fn stage(&self, report: Report<'_>) -> Result<(), String> {
        self.last_stage_allows_fallback
            .store(true, Ordering::Release);
        let cand = self
            .found
            .lock()
            .ok()
            .and_then(|s| s.clone())
            .ok_or_else(|| "No update to download".to_owned())?;
        let payload = cand
            .offer
            .payload
            .as_ref()
            .ok_or_else(|| "Update candidate carries no downloadable payload".to_owned())?;
        let primary_sha = payload.checksum.to_hex();
        let verified_fallback_sha = || -> Option<String> {
            let fb = cand.fallback.as_ref()?;
            let fallback_key = cand
                .fallback_target_key
                .as_deref()
                .unwrap_or(&cand.target_key);
            self.engine
                .verify_fallback_payload(&cand, fallback_key, fb)
                .ok()
                .map(|()| fb.checksum.to_hex())
        };

        let is_quarantined_sha = |sha: &str| {
            self.store
                .load()
                .ok()
                .is_some_and(|d| d.is_quarantined(&cand.offer.version, Some(sha)))
        };

        let active_ch = self.engine.feed_channel();
        // Fast path 1: already staged in memory for this exact release & verified on disk.
        if let Some(st) = self.staged.lock().ok().and_then(|s| s.clone())
            && st.version == cand.offer.version
            && st.channel.as_deref().is_none_or(|c| c == active_ch)
            && st.dir.is_dir()
            && self
                .verify_quick_inner(&st.dir, st.had_companion_dll, st.verified_stamp.as_ref())
                .is_ok()
        {
            let primary_hit = st.sha256.eq_ignore_ascii_case(&primary_sha);
            let fallback_hit = !primary_hit
                && !is_quarantined_sha(&st.sha256)
                && verified_fallback_sha().is_some_and(|fb| st.sha256.eq_ignore_ascii_case(&fb));
            if primary_hit || fallback_hit {
                if self.config.prewarm {
                    first_start(&st.dir.join(&self.exe_name));
                }
                self.run_sweep(Some((&st.dir, &st.version)));
                return Ok(());
            }
        }

        // Fast path 2: persisted staged receipt on disk matches primary or verified fallback.
        let digest = self.engine.digest_provider().as_ref();
        let matched_persisted = receipt::staged_dir_if_matches_channel_with_digest(
            &self.root,
            &self.exe_name,
            self.config.companion_dll.as_deref(),
            &cand.offer.version,
            &primary_sha,
            Some(&active_ch),
            self.store.as_ref(),
            digest,
        )
        .map(|d| (d, primary_sha.clone()))
        .or_else(|| {
            let fb_sha = verified_fallback_sha()?;
            if is_quarantined_sha(&fb_sha) {
                return None;
            }
            receipt::staged_dir_if_matches_channel_with_digest(
                &self.root,
                &self.exe_name,
                self.config.companion_dll.as_deref(),
                &cand.offer.version,
                &fb_sha,
                Some(&active_ch),
                self.store.as_ref(),
                digest,
            )
            .map(|d| (d, fb_sha))
        });
        if let Some((staged_dir, matched_sha)) = matched_persisted {
            let stamp_before = self.capture_policy_stamp(&staged_dir);
            let had_companion_dll = match self.verify_quick_inner(&staged_dir, false, None) {
                Ok(has_dll) => has_dll,
                Err(e) => {
                    self.last_stage_allows_fallback
                        .store(false, Ordering::Release);
                    return Err(e);
                }
            };
            let stamp_after = self.capture_policy_stamp(&staged_dir);
            let verified_stamp = stamp_before.filter(|b| {
                b.dll.is_some() == had_companion_dll && stamp_after.as_ref() == Some(b)
            });
            if self.config.prewarm {
                first_start(&staged_dir.join(&self.exe_name));
            }
            let keep = staged_dir.clone();
            let prev = self.staged.lock().ok().and_then(|mut s| {
                s.replace(Staged {
                    version: cand.offer.version.clone(),
                    sha256: matched_sha,
                    dir: staged_dir,
                    had_companion_dll,
                    channel: Some(active_ch),
                    verified_stamp,
                })
            });
            if let Some(prev) = prev
                && prev.dir != keep
            {
                plain::retire_retrying(&prev.dir, Some(&self.exe_name)).ok();
            }
            self.run_sweep(Some((&keep, &cand.offer.version)));
            return Ok(());
        }

        plain::check_replaceable(&self.root)?;
        let staged_base = self.current_delta_base();
        let delta_base = staged_base.as_ref().map(|(sha, ver, dir)| DeltaBase {
            sha256: sha.as_str(),
            version: ver.as_str(),
            root: dir.as_path(),
        });
        let staged = self
            .engine
            .stage_candidate(&cand, Some(self.delta_root()), delta_base, |p, delta| {
                self.stage_one(&cand, p, delta, report)
            })
            .map_err(|e| {
                self.last_stage_allows_fallback.store(
                    crate::platform::stage_error_allows_fallback(&e),
                    Ordering::Release,
                );
                e.to_string()
            })?;
        let (keep, keep_ver) = (staged.dir.clone(), staged.version.clone());
        let prev = self.staged.lock().ok().and_then(|mut s| s.replace(staged));
        if let Some(prev) = prev
            && prev.dir != keep
        {
            plain::retire_retrying(&prev.dir, Some(&self.exe_name)).ok();
        }
        self.run_sweep(Some((&keep, &keep_ver)));
        Ok(())
    }

    fn install(&self) -> Result<(), String> {
        self.hand_off_child(true).map(|_| ())
    }

    fn install_with_click_epoch_us(&self, click_epoch_us: Option<u64>) -> Result<(), String> {
        self.hand_off_child_at(true, click_epoch_us).map(|_| ())
    }

    fn install_handover(&self, state: &[u8], click_epoch_us: Option<u64>) -> Result<(), String> {
        handover::run_handover(self, state, click_epoch_us)
    }

    /// Always `false`: the out-of-process `--apply-update --relaunch` helper relaunches the
    /// swapped binary after the parent exits, so `Tx::relaunch()` must never spawn the old
    /// `root\<exe>` mid-swap.
    fn relaunches(&self) -> bool {
        false
    }

    fn supports_install_on_quit(&self) -> bool {
        self.owned
    }

    fn installs_on_quit(&self) -> bool {
        self.owned && self.config.install_on_quit
    }

    fn install_on_quit(&self) {
        if let Err(e) = self.hand_off_child(false) {
            log(&format!("updater: couldn't install on quit: {e}"));
        }
    }

    fn fallback_download_url(&self) -> Option<String> {
        self.canonical_installer_url()
    }
    fn is_install_intact(&self) -> bool {
        self.root.join(&self.exe_name).is_file()
            && self.versioned.as_ref().is_none_or(|l| l.current_exe().is_some_and(|p| p.is_file()))
    }
    fn take_last_error(&self) -> Option<String> {
        self.take_last_apply_failure().map(|f| f.message)
    }
    fn peek_last_apply_failure(&self) -> Option<crate::platform::LastApplyFailure> {
        if let Some(local) = self
            .last_install_failure
            .lock()
            .ok()
            .and_then(|s| s.clone())
        {
            return Some(local);
        }
        let installed = receipt::at_with_digest(
            &self.active_bundle_dir(),
            &self.exe_name,
            self.config.companion_dll.as_deref(),
            self.store.as_ref(),
            self.engine.digest_provider().as_ref(),
        );
        let installed_sha = self
            .store
            .load()
            .ok()
            .and_then(|d| {
                d.installed_sha256_for(&self.config.current_version)
                    .map(str::to_owned)
            })
            .or_else(|| {
                installed
                    .as_ref()
                    .filter(|r| r.version == self.config.current_version && !r.sha256.is_empty())
                    .map(|r| r.sha256.clone())
            });
        receipt::peek_apply_failure_info_with_digest(
            &self.updates_dir,
            &self.config.current_version,
            installed.as_ref().map(|r| r.version.as_str()),
            installed_sha.as_deref(),
            Some(self.hooks.as_ref()),
        )
    }
    fn clear_last_apply_failure(&self) {
        if let Ok(mut s) = self.last_install_failure.lock() {
            *s = None;
        }
        receipt::clear_apply_failure(&self.updates_dir);
    }
    fn take_last_apply_failure(&self) -> Option<crate::platform::LastApplyFailure> {
        let f = self.peek_last_apply_failure();
        self.clear_last_apply_failure();
        f
    }
    fn pending_version_digest(&self) -> Option<(String, Option<String>)> {
        if let Ok(g) = self.found.lock()
            && let Some(ref c) = *g
        {
            let sha = c.offer.payload.as_ref().map(|p| p.checksum.to_hex());
            return Some((c.offer.version.clone(), sha));
        }
        let g = self.staged.lock().ok()?;
        let s = g.as_ref()?;
        Some((s.version.clone(), Some(s.sha256.clone())))
    }
    fn staged_digest(&self) -> Option<String> {
        self.staged.lock().ok()?.as_ref().map(|s| s.sha256.clone())
    }
    fn stage_allows_external_fallback(&self) -> bool {
        self.last_stage_allows_fallback.load(Ordering::Acquire)
    }

    fn external(&self) -> bool {
        true
    }

    fn external_install(&self, url: &str) -> Result<(), String> {
        crate::platform::open_external_with_hooks(
            url,
            self.hooks.as_ref(),
            plain::open_external_system,
        )
    }

    fn external_install_system(&self, url: &str) -> Result<(), String> {
        plain::open_external_system(url)
    }

    fn cancel_in_flight(&self) {
        self.engine.cancel_in_flight();
    }

    fn resolve_feed_channel(
        &self,
        channel: &str,
        switch: crate::feed::ChannelSwitch,
        feed: Option<&Arc<dyn Feed>>,
    ) -> Option<Result<Arc<dyn Feed>, String>> {
        Some(
            self.engine
                .resolve_feed_channel(channel, switch, feed)
                .map_err(|e| e.to_string()),
        )
    }

    fn set_feed_channel(
        &self,
        channel: &str,
        switch: crate::feed::ChannelSwitch,
        feed: Option<Arc<dyn Feed>>,
    ) -> Result<(), String> {
        self.switch_feed_channel_impl(channel, switch, feed)
    }
}

/// Resolves an updates directory guaranteed to live strictly outside `root` so the out-of-process
/// helper never pins `root` with its working directory during folder swaps.
pub fn default_updates_dir(root: &Path, configured: Option<&Path>) -> PathBuf {
    if let Some(dir) = configured
        && !rune_core::handoff::is_inside_install_dir(dir, root)
    {
        return dir.to_path_buf();
    }
    let name = dir_name(root);
    if let Some(parent) = root.parent()
        && !name.is_empty()
    {
        return parent.join(format!(".{name}-updates"));
    }
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(std::env::temp_dir)
        .join("rune-updates")
}

/// `<root's parent>\.<root's name>.<what>`: sibling path on the same volume as `root`.
pub fn beside(root: &Path, what: &str) -> PathBuf {
    root.parent()
        .unwrap_or(root)
        .join(format!(".{}.{what}", dir_name(root)))
}

pub(crate) use plain::{dir_name, parse_pid_prefix, strip_prefix_ci, strip_suffix_ci};

#[cfg(any(feature = "authenticode", test))]
pub(crate) use stamp::verify_staged_authenticode;

pub(crate) fn log(message: &str) {
    eprintln!("{message}");
}
