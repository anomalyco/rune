//! Parameterized Linux self-updater backend supporting unpacked user installs, writable
//! AppImages, `.deb` (single & multi-arch), and `.rpm` installs with zero hardcoded app literals.

// Workspace lints deny `unsafe_code`; narrow Linux FFI lives in `appimage`, `spawn`, and `supervisor`.

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

use crate::engine::{DeltaBase, UpdateEngine};
use crate::feed::{Feed, FeedCandidate, FeedOutcome};
use crate::hooks::UpdateHooks;
use crate::machine::Target;
use crate::model::{BuildChannel, DeltaPatch, Payload, PayloadFormat, UpdateError};
use crate::platform::{Platform, Report};
use crate::store::UpdateStore;
use crate::transport::Transport;

pub mod appimage;
pub mod clone;
pub mod delta;
pub mod detect;
pub mod dirfd;
pub mod env;
pub mod install_cli;
pub mod receipt;
pub mod spawn;
pub mod supervisor;
pub mod swap;
pub mod unpacked;
pub mod xdg;

pub use self::detect::{InstallKind, LinuxUpdateConfig, detect_install, resolve_trusted_binary};
use self::receipt::{StagedKind, StagedMeta};

pub(super) const PAYLOAD_NAME: &str = "update.AppImage";
pub(super) const SYNC_RANGE_STEP: u64 = 4 * 1024 * 1024;
pub(super) static STAGE_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone)]
pub(super) struct Staged {
    pub(super) kind: StagedKind,
    pub(super) version: String,
    pub(super) dir: PathBuf,
    pub(super) path: PathBuf,
    pub(super) sha256: String,
    pub(super) meta: StagedMeta,
    pub(super) needs_extract_and_run: bool,
}

enum ReuseOutcome {
    AlreadyReady,
    NeedStage {
        preferred_base: Option<(String, String, PathBuf)>,
        persisted_ready_dir: Option<PathBuf>,
    },
}

/// Blocking Linux [`Platform`] backend for unpacked installs, AppImages, `.deb`, and `.rpm`.
pub struct Linux {
    cfg: LinuxUpdateConfig,
    engine: Arc<UpdateEngine>,
    hooks: Arc<dyn UpdateHooks>,
    updates: PathBuf,
    kind: InstallKind,
    target_key: String,
    legacy_target_key: String,
    appimage_fallback_key: String,
    legacy_appimage_fallback_key: String,
    launched_extracted: bool,
    last_candidate: Mutex<Option<FeedCandidate>>,
    staged: Mutex<Option<Staged>>,
    last_install_failure: Mutex<Option<crate::platform::LastApplyFailure>>,
    helper_exe_override: Option<PathBuf>,
}

impl Linux {
    /// Builds a Linux updater backend sharing an injected [`UpdateEngine`] (including its feed,
    /// transport, store, and authoritative [`crate::config::UpdaterConfig`]) and host
    /// [`UpdateHooks`]. Returns `None` for `BuildChannel::Local` (unless `cfg.allow_local_channel`
    /// is set) or non-updatable Linux installs.
    pub fn with_engine(
        exe: &Path,
        mut cfg: LinuxUpdateConfig,
        engine: Arc<UpdateEngine>,
        hooks: Arc<dyn UpdateHooks>,
    ) -> Option<Self> {
        // Treat `engine.config()` as the single authoritative `UpdaterConfig` across channel
        // gating, startup housekeeping, feed checks, and staging.
        cfg.updater = engine.config().clone();
        if cfg.updater.build_channel == BuildChannel::Local && !cfg.allow_local_channel {
            return None;
        }
        let kind = detect_install(exe, &cfg)?;
        let updates = detect::default_updates_dir(&cfg.updater)?;
        let prefix = detect::linux_target_prefix();
        let legacy_prefix = detect::legacy_linux_target_prefix();
        let target_key = format!("{prefix}-{}", kind.suffix());
        let legacy_target_key = format!("{legacy_prefix}-{}", kind.suffix());
        let appimage_fallback_key = format!("{prefix}-appimage");
        let legacy_appimage_fallback_key = format!("{legacy_prefix}-appimage");
        let launched_extracted = env::launched_extracted();

        detect::startup_housekeeping(&kind, &updates, &cfg, engine.store().as_ref());

        Some(Self {
            cfg,
            engine,
            hooks,
            updates,
            kind,
            target_key,
            legacy_target_key,
            appimage_fallback_key,
            legacy_appimage_fallback_key,
            launched_extracted,
            last_candidate: Mutex::new(None),
            staged: Mutex::new(None),
            last_install_failure: Mutex::new(None),
            helper_exe_override: None,
        })
    }

    /// Builds a fully configured Linux updater backend with explicit `feed`, `transport`, `store`,
    /// and `hooks`. Returns `None` if `exe` is not a supported/updatable Linux install.
    pub fn new(
        exe: &Path,
        cfg: LinuxUpdateConfig,
        feed: Arc<dyn Feed>,
        transport: Arc<dyn Transport>,
        store: Arc<dyn UpdateStore>,
        hooks: Arc<dyn UpdateHooks>,
    ) -> Option<Self> {
        let engine = Arc::new(UpdateEngine::new(
            cfg.updater.clone(),
            feed,
            transport,
            store,
        ));
        Self::with_engine(exe, cfg, engine, hooks)
    }

    /// Overrides the `--apply-update` supervisor executable path (defaults to `/proc/self/exe`).
    pub fn with_helper_exe(mut self, helper_exe: PathBuf) -> Self {
        self.helper_exe_override = Some(helper_exe);
        self
    }

    pub fn install_kind(&self) -> &InstallKind {
        &self.kind
    }

    pub fn updates_dir(&self) -> &Path {
        &self.updates
    }

    fn is_in_place(&self) -> bool {
        matches!(
            self.kind,
            InstallKind::AppImageInPlace { .. } | InstallKind::UnpackedInPlace { .. }
        )
    }

    fn installed_exe_path(&self) -> Option<PathBuf> {
        match &self.kind {
            InstallKind::AppImageInPlace { path, .. } => Some(path.clone()),
            InstallKind::UnpackedInPlace { root, .. } => {
                Some(root.join("bin").join(&self.cfg.package_name))
            }
            InstallKind::AppImageExternal | InstallKind::Deb | InstallKind::Rpm => None,
        }
    }

    fn check_reusable_stage(
        &self,
        kind: StagedKind,
        want_version: &str,
        want_sha: &str,
        uid: u32,
    ) -> ReuseOutcome {
        let in_mem = self
            .staged
            .lock()
            .ok()
            .and_then(|s| s.as_ref().filter(|st| st.kind == kind).cloned());
        let mut in_mem_base: Option<(String, String, PathBuf)> = None;
        if let Some(st) = &in_mem {
            let ok = match kind {
                StagedKind::AppImage => {
                    receipt::verify_ready_meta(&st.dir, PAYLOAD_NAME, st.meta, uid).is_ok()
                }
                StagedKind::Unpacked => receipt::verify_ready_unpacked(
                    &st.dir,
                    unpacked::UNPACKED_SUBDIR,
                    &self.cfg.package_name,
                    st.meta,
                    uid,
                )
                .is_ok(),
            };
            if ok {
                if st.version == want_version && st.sha256.eq_ignore_ascii_case(want_sha) {
                    return ReuseOutcome::AlreadyReady;
                }
                in_mem_base = Some((st.sha256.clone(), st.version.clone(), st.path.clone()));
            }
        }
        match receipt::inspect_persisted_stage(
            &self.updates,
            kind,
            &self.cfg.package_name,
            want_version,
            want_sha,
            in_mem.as_ref().map(|st| st.dir.as_path()),
            uid,
        ) {
            receipt::PersistedLookup::ExactMatch(adopted) => {
                if let Some(prev) = self.staged.lock().ok().and_then(|mut s| s.replace(adopted)) {
                    fs::remove_dir_all(prev.dir).ok();
                }
                ReuseOutcome::AlreadyReady
            }
            receipt::PersistedLookup::DeltaBase {
                sha256,
                version,
                path,
                ready_dir,
            } => ReuseOutcome::NeedStage {
                preferred_base: in_mem_base.or(Some((sha256, version, path))),
                persisted_ready_dir: Some(ready_dir),
            },
            receipt::PersistedLookup::None => ReuseOutcome::NeedStage {
                preferred_base: in_mem_base,
                persisted_ready_dir: None,
            },
        }
    }

    fn prepare_stage_root(
        &self,
        dest: &Path,
        expected_parent: (u64, u64),
        is_unpacked: bool,
        uid: u32,
        _version: &str,
    ) -> Result<PathBuf, String> {
        let check = if is_unpacked {
            unpacked::check_writable(dest, &self.cfg)
        } else {
            appimage::check_writable(dest)
        };
        let fail = |e: String| e;
        match check {
            Ok(id) if id == expected_parent => {}
            Ok(_) => return Err(fail("target parent directory changed since launch".into())),
            Err(e) => return Err(fail(e)),
        }
        let dest_parent = dest
            .parent()
            .ok_or_else(|| fail("install target has no parent directory".into()))?;
        receipt::choose_stage_root(&self.updates, dest_parent, expected_parent, uid, &self.cfg)
            .map_err(fail)
    }

    fn stage_in_place(
        &self,
        kind: StagedKind,
        dest: &Path,
        expected_parent: (u64, u64),
        cand: &FeedCandidate,
        payload: &Payload,
        report: Report<'_>,
    ) -> Result<(), String> {
        let uid = dirfd::effective_uid();
        let target_sha = payload.checksum.to_hex();
        let (preferred_base, persisted_ready_dir) =
            match self.check_reusable_stage(kind, &cand.offer.version, &target_sha, uid) {
                ReuseOutcome::AlreadyReady => return Ok(()),
                ReuseOutcome::NeedStage {
                    preferred_base,
                    persisted_ready_dir,
                } => (preferred_base, persisted_ready_dir),
            };
        let is_unpacked = kind == StagedKind::Unpacked;
        let stage_root =
            self.prepare_stage_root(dest, expected_parent, is_unpacked, uid, &cand.offer.version)?;
        let allow_any = cfg!(debug_assertions) && crate::feed::is_loopback_http(&payload.url);

        let res = if is_unpacked {
            if payload.format != PayloadFormat::TarZst {
                return Err(format!(
                    "release {} does not publish {}",
                    cand.offer.version, self.target_key
                ));
            }
            let staged_base = preferred_base.as_ref().map(|(sha, ver, path)| DeltaBase {
                sha256: sha.as_str(),
                version: ver.as_str(),
                root: path.as_path(),
            });
            // Keep `.AppImage` in `cand.fallback` strictly for external download fallback, never
            // as a `.tar.zst` archive replacement during in-place unpacked staging.
            let mut stage_cand = cand.clone();
            if stage_cand
                .fallback
                .as_ref()
                .is_some_and(|fb| fb.format != PayloadFormat::TarZst)
            {
                stage_cand.fallback = None;
                stage_cand.fallback_target_key = None;
            }
            self.engine
                .stage_candidate(&stage_cand, Some(dest), staged_base, |pl, delta_opt| {
                    delta::stage_unpacked_attempt(
                        &self.engine,
                        &self.cfg,
                        &self.updates,
                        dest,
                        &stage_root,
                        uid,
                        allow_any,
                        &stage_cand,
                        pl,
                        delta_opt,
                        report,
                    )
                    .map_err(UpdateError::io)
                })
                .map_err(|e| e.to_string())
        } else {
            let target_mode = appimage::sanitize_exec_mode(
                fs::symlink_metadata(dest)
                    .map(|m| m.mode())
                    .unwrap_or(0o755),
            );
            let try_one = |delta_arg: Option<(&DeltaPatch, &Path)>| {
                delta::stage_appimage_attempt(
                    &self.engine,
                    self.engine.transport().as_ref(),
                    &self.cfg,
                    &self.updates,
                    &stage_root,
                    target_mode,
                    uid,
                    allow_any,
                    cand,
                    payload,
                    delta_arg,
                    report,
                )
            };
            let mut out: Option<Result<Staged, String>> = None;
            if let Some((base_sha, base_ver, base_path)) = &preferred_base
                && let Some(patch) = payload.select_delta(Some(base_sha), base_ver)
                && let Ok(staged) = try_one(Some((patch, base_path)))
            {
                out = Some(Ok(staged));
            }
            if out.is_none()
                && let Some(patch) = delta::select_running_appimage_patch(
                    payload,
                    dest,
                    self.engine.store().as_ref(),
                    &self.cfg.updater.current_version,
                )
                && let Ok(staged) = try_one(Some((&patch, dest)))
            {
                out = Some(Ok(staged));
            }
            out.unwrap_or_else(|| try_one(None))
        };
        self.finalize_stage_result(res, &stage_root, persisted_ready_dir, &cand.offer.version)
    }

    fn resolve_external_url(&self, cand: Option<&FeedCandidate>) -> Option<String> {
        let (slug, prefer_fallback) = match self.kind {
            InstallKind::UnpackedInPlace { .. } => (self.appimage_fallback_key.as_str(), true),
            InstallKind::AppImageInPlace { .. }
            | InstallKind::AppImageExternal
            | InstallKind::Deb
            | InstallKind::Rpm => (self.target_key.as_str(), false),
        };
        self.engine
            .external_download_url_for(cand, slug, prefer_fallback)
    }

    /// Resolves **strictly** the canonical external installer URL (AppImage / `.deb` / `.rpm`)
    /// without ever falling back to an in-app `.tar.zst` archive URL.
    fn canonical_installer_url(&self) -> Option<String> {
        let (primary, legacy) = match self.kind {
            InstallKind::UnpackedInPlace { .. } | InstallKind::AppImageInPlace { .. } => (
                self.appimage_fallback_key.as_str(),
                self.legacy_appimage_fallback_key.as_str(),
            ),
            InstallKind::AppImageExternal | InstallKind::Deb | InstallKind::Rpm => {
                (self.target_key.as_str(), self.legacy_target_key.as_str())
            }
        };
        self.engine
            .external_installer_url_strict(primary)
            .or_else(|| self.engine.external_installer_url_strict(legacy))
    }

    fn finalize_stage_result(
        &self,
        res: Result<Staged, String>,
        stage_root: &Path,
        persisted_ready_dir: Option<PathBuf>,
        _version: &str,
    ) -> Result<(), String> {
        let staged = res?;
        let keep_dir = staged.dir.clone();
        let prev = self
            .staged
            .lock()
            .ok()
            .and_then(|mut slot| slot.replace(staged));
        if let Some(prev) = prev
            && prev.dir != keep_dir
        {
            fs::remove_dir_all(prev.dir).ok();
        }
        if let Some(old_dir) = persisted_ready_dir
            && old_dir != keep_dir
        {
            fs::remove_dir_all(old_dir).ok();
        }
        receipt::sweep_old_stages(&self.updates, &self.updates);
        if stage_root != self.updates.as_path() {
            receipt::sweep_old_stages(stage_root, &self.updates);
        }
        Ok(())
    }

    fn hand_off(&self, relaunch: bool) -> Result<(), String> {
        rune_core::marks::mark("update.handoff.start");
        let (dest, expected_parent, unpacked_bin_name) = match &self.kind {
            InstallKind::AppImageInPlace { path, parent_id } => (path.as_path(), *parent_id, None),
            InstallKind::UnpackedInPlace { root, parent_id } => (
                root.as_path(),
                *parent_id,
                Some(self.cfg.package_name.as_str()),
            ),
            InstallKind::AppImageExternal | InstallKind::Deb | InstallKind::Rpm => {
                return Err("Linux builds update from a download".to_owned());
            }
        };
        let staged = self
            .staged
            .lock()
            .ok()
            .and_then(|s| s.clone())
            .ok_or_else(|| "No staged update ready to install.".to_owned())?;

        let uid = dirfd::effective_uid();
        use crate::store::ApplyFailureKind;
        let invalidate = |kind: ApplyFailureKind, reason: String| -> Result<(), String> {
            self.hooks.on_log(
                true,
                &format!(
                    "discarding invalid staged update {}: {reason}",
                    staged.dir.display()
                ),
            );
            if let Ok(mut slot) = self.last_install_failure.lock() {
                *slot = Some(crate::platform::LastApplyFailure {
                    version: staged.version.clone(),
                    digest: Some(staged.sha256.clone()),
                    kind,
                    message: reason.clone(),
                });
            }
            receipt::clear_staged_receipt(&self.updates);
            fs::remove_dir_all(&staged.dir).ok();
            if let Ok(mut slot) = self.staged.lock() {
                *slot = None;
            }
            Err(reason)
        };

        let (check_res, moved_msg) = if unpacked_bin_name.is_some() {
            (
                unpacked::check_writable(dest, &self.cfg),
                "install parent directory changed since launch",
            )
        } else {
            (
                appimage::check_writable(dest),
                "AppImage parent directory changed since launch",
            )
        };
        let current_parent = match check_res {
            Ok(id) if id == expected_parent => id,
            Ok(_) => return invalidate(ApplyFailureKind::MechanismBlocked, moved_msg.into()),
            Err(e) => return invalidate(ApplyFailureKind::MechanismBlocked, e),
        };

        let verify_res = if let Some(bin_name) = unpacked_bin_name {
            let subdir = staged
                .path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(unpacked::UNPACKED_SUBDIR);
            receipt::verify_ready_unpacked(&staged.dir, subdir, bin_name, staged.meta, uid)
        } else {
            let payload_name = staged
                .path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(PAYLOAD_NAME);
            receipt::verify_ready_meta(&staged.dir, payload_name, staged.meta, uid)
        };
        if let Err(e) = verify_res {
            return invalidate(ApplyFailureKind::VerificationFailed, e);
        }
        rune_core::marks::mark("update.handoff.verified");

        let args: Vec<OsString> = if relaunch {
            rune_core::handoff::without_relaunch_drops(std::env::args_os().skip(1).collect())
        } else {
            Vec::new()
        };
        let extract_and_run = unpacked_bin_name.is_none()
            && (self.launched_extracted || staged.needs_extract_and_run);
        let helper_exe = self
            .helper_exe_override
            .as_deref()
            .unwrap_or_else(|| Path::new("/proc/self/exe"));

        spawn::spawn_supervisor_with_exe(
            helper_exe,
            std::process::id(),
            dest,
            &staged.path,
            &staged.dir,
            current_parent,
            staged.meta,
            &staged.version,
            &staged.sha256,
            &self.updates,
            relaunch,
            extract_and_run,
            unpacked_bin_name,
            &args,
            &self.cfg,
        )?;

        if let Ok(mut slot) = self.staged.lock() {
            *slot = None;
        }
        rune_core::marks::mark("update.handoff.spawned");
        Ok(())
    }
}

impl Platform for Linux {
    fn version(&self) -> &str {
        &self.cfg.updater.current_version
    }

    fn check(&self) -> Result<Option<Target>, String> {
        if let Some(exe_path) = self.installed_exe_path()
            && let Some(r) = receipt::read_installed_receipt(&self.updates)
            && receipt::file_id(&exe_path) == Some((r.dev, r.ino))
            && r.version != self.cfg.updater.current_version
        {
            return Ok(Some(Target::Installed(r.version)));
        }

        let platform = detect::current_target_platform(&self.kind);
        let preferred: Vec<&str> = if matches!(self.kind, InstallKind::UnpackedInPlace { .. }) {
            vec![
                self.target_key.as_str(),
                self.legacy_target_key.as_str(),
                self.appimage_fallback_key.as_str(),
                self.legacy_appimage_fallback_key.as_str(),
            ]
        } else {
            vec![self.target_key.as_str(), self.legacy_target_key.as_str()]
        };

        let outcome = self
            .engine
            .check_feed(platform, &preferred)
            .map_err(|e| e.to_string())?;
        let cand = match outcome {
            FeedOutcome::Available(c) => *c,
            FeedOutcome::UpToDate
            | FeedOutcome::NotModified
            | FeedOutcome::RolloutDeferred { .. } => return Ok(None),
            FeedOutcome::NoTarget => {
                return Err(format!(
                    "manifest for channel '{}' has no target {}",
                    self.cfg.updater.feed_channel,
                    preferred.join(" or ")
                ));
            }
        };

        let external_url = self.resolve_external_url(Some(&cand)).unwrap_or_default();
        let external = || Target::External {
            version: cand.offer.version.clone(),
            url: external_url.clone(),
        };

        let is_zst_payload = cand
            .offer
            .payload
            .as_ref()
            .is_some_and(|p| p.format == PayloadFormat::TarZst);
        if let Ok(mut slot) = self.last_candidate.lock() {
            *slot = Some(cand.clone());
        }

        if matches!(self.kind, InstallKind::UnpackedInPlace { .. }) && !is_zst_payload {
            return Ok(Some(external()));
        }
        if !self.is_in_place() {
            return Ok(Some(external()));
        }
        if self.installed_exe_path().is_some_and(|p| p.is_file())
            && self
                .engine
                .store()
                .load()
                .ok()
                .is_some_and(|d| d.is_mechanism_blocked(&cand.offer.version))
            && let Some(installer_url) = self.canonical_installer_url()
        {
            return Ok(Some(Target::External {
                version: cand.offer.version,
                url: installer_url,
            }));
        }

        let (label, path, parent_id, check_res) = match &self.kind {
            InstallKind::AppImageInPlace { path, parent_id } => (
                "AppImage",
                path.as_path(),
                *parent_id,
                appimage::check_writable(path),
            ),
            InstallKind::UnpackedInPlace { root, parent_id } => (
                "unpacked install",
                root.as_path(),
                *parent_id,
                unpacked::check_writable(root, &self.cfg),
            ),
            InstallKind::AppImageExternal | InstallKind::Deb | InstallKind::Rpm => {
                return Ok(Some(external()));
            }
        };
        match check_res {
            Ok(cur) if cur == parent_id => Ok(Some(Target::Restart(cand.offer.version))),
            Ok(_) => {
                self.hooks.on_log(
                    false,
                    &format!("{label} parent directory changed since launch; falling back to download link"),
                );
                Ok(Some(external()))
            }
            Err(err) => {
                self.hooks.on_log(
                    false,
                    &format!(
                        "{label} {} is no longer writable ({err}); falling back to download link",
                        path.display()
                    ),
                );
                Ok(Some(external()))
            }
        }
    }

    fn stage(&self, report: Report<'_>) -> Result<(), String> {
        let cand = self
            .last_candidate
            .lock()
            .ok()
            .and_then(|s| s.clone())
            .ok_or_else(|| "No update to download".to_owned())?;
        let payload = cand
            .offer
            .payload
            .as_ref()
            .ok_or_else(|| "Selected release has no downloadable payload".to_owned())?;
        match &self.kind {
            InstallKind::AppImageInPlace { path, parent_id } => self.stage_in_place(
                StagedKind::AppImage,
                path,
                *parent_id,
                &cand,
                payload,
                report,
            ),
            InstallKind::UnpackedInPlace { root, parent_id } => self.stage_in_place(
                StagedKind::Unpacked,
                root,
                *parent_id,
                &cand,
                payload,
                report,
            ),
            InstallKind::AppImageExternal | InstallKind::Deb | InstallKind::Rpm => {
                Err("Linux builds update from a download".to_owned())
            }
        }
    }

    fn install(&self) -> Result<(), String> {
        self.hand_off(true)
    }

    fn relaunches(&self) -> bool {
        false
    }
    fn supports_install_on_quit(&self) -> bool {
        self.is_in_place()
    }
    fn installs_on_quit(&self) -> bool {
        self.is_in_place() && self.cfg.updater.install_on_quit
    }
    fn install_on_quit(&self) {
        if self.is_in_place() {
            self.hand_off(false).ok();
        }
    }
    fn auto_install(&self) -> bool {
        self.cfg.updater.auto_install_on_ready
    }
    fn external(&self) -> bool {
        true
    }
    fn external_install(&self, url: &str) -> Result<(), String> {
        detect::open_external_url(url, self.hooks.as_ref())
    }
    fn external_install_system(&self, url: &str) -> Result<(), String> {
        detect::open_external_url_system(url)
    }
    fn fallback_download_url(&self) -> Option<String> {
        self.is_in_place()
            .then(|| self.canonical_installer_url())
            .flatten()
    }
    fn has_staged(&self) -> bool {
        self.staged.lock().ok().is_some_and(|s| s.is_some())
    }
    fn is_install_intact(&self) -> bool {
        self.installed_exe_path().is_some_and(|p| p.is_file())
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
        receipt::peek_apply_failure_info(&self.updates)
    }
    fn clear_last_apply_failure(&self) {
        if let Ok(mut s) = self.last_install_failure.lock() {
            *s = None;
        }
        receipt::clear_apply_failure(&self.updates);
    }
    fn take_last_apply_failure(&self) -> Option<crate::platform::LastApplyFailure> {
        let f = self.peek_last_apply_failure();
        self.clear_last_apply_failure();
        f
    }
    fn pending_version_digest(&self) -> Option<(String, Option<String>)> {
        if let Ok(g) = self.last_candidate.lock()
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
}

pub use self::detect::platform;
pub use self::xdg::{run_if_asked, run_if_asked_with_config};
