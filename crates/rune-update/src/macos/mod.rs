//! Full parameterized macOS `.app` self-updater backend.
//!
//! Zero application-specific literals or `option_env!` reads: every bundle ID, signing Team ID
//! policy, `legacy_env_prefix`, stage-root slug, `extra_warm_binaries`, prewarm file list, and
//! excluded sibling filter is injected via [`UpdaterConfig`] and [`MacUpdateConfig`].

// Workspace lints deny unsafe_code here; narrow macOS FFI leaves opt in locally.

use std::ffi::OsString;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rune_core::handoff::without_relaunch_drops;

use crate::apply::{MacosApplyArgs, build_macos_apply_argv};
use crate::config::{HandoverSpacePolicy, RestartStyle, UpdaterConfig};
use crate::engine::UpdateEngine;
use crate::feed::{FeedCandidate, FeedOutcome};
use crate::hooks::{DefaultHooks, UpdateHooks};
use crate::machine::Target;
use crate::model::{DeliveryMode, InstallKind, TargetArch, TargetOs, TargetPlatform};
use crate::platform::{Platform, Report};
use crate::store::{FileUpdateStore, UpdateStore};
pub mod bundle;
#[cfg(test)]
mod bundle_tests;
pub mod clone;
pub mod handover;
#[cfg(test)]
mod handover_tests;
pub mod ls_fallback;
#[cfg(feature = "privileged-helper")]
pub mod privileged;
pub mod receipt;
pub mod siblings;
pub mod spawn;
mod stage;
pub mod supervisor;
mod timing;
pub mod warm;

pub use self::bundle::{
    BundleInfo, DEFAULT_VERSION_KEY, ReplaceableError, bundle_info, bundle_info_with_key,
    bundle_root_from_exe, check_replaceable_reason, verify_bundle,
};
pub use self::handover::PendingSwap;
pub use self::ls_fallback::drain_prev_pid_asn;
pub use self::receipt::updates_disabled_by_policy;
pub use self::supervisor::{SupervisorOptions, run_if_asked, run_if_asked_with, run_supervisor};
#[cfg(feature = "privileged-helper")]
pub use self::privileged::{HelperApprovalStatus, check_registration_precondition, open_login_items_settings};
pub use self::warm::WarmConfig;

/// Default external manual-download target suffix on macOS (`macos-arm64-dmg` / `macos-x64-dmg`).
pub const DEFAULT_EXTERNAL_TARGET_SUFFIX: &str = "-dmg";

/// macOS-specific tuning layered on top of [`UpdaterConfig`].
#[derive(Clone, Debug)]
pub struct MacUpdateConfig {
    /// Page-cache `F_RDADVISE` prewarm lists (dylib prefix, bundle fonts, profile data files).
    pub warm: WarmConfig,
    /// Optional legacy secondary-volume staging slug to sweep/adopt alongside `app_slug`.
    pub legacy_stage_slug: Option<String>,
    /// Skip `spctl --assess` and notarization requirement (strictly for local/unsigned testing).
    pub skip_gatekeeper: bool,
    /// Explicit Gatekeeper/notarization override. When `Some(b)`, decouples Gatekeeper enforcement
    /// from `TrustPolicy::mac_team` and `skip_gatekeeper`; when `None`, Gatekeeper runs unless
    /// `skip_gatekeeper` is set or `config.trust.mac_team` does not enforce Gatekeeper by default
    /// (i.e. `Disabled`, `AppleDevelopment`, `AnyApple`, or custom `Requirement`).
    pub require_gatekeeper: Option<bool>,
    /// Optional explicit environment variable that forces `auto_install()` when set to `"1"`.
    pub auto_install_env: Option<String>,
    /// Allow constructing a platform updater even if the bundle ID differs from `config.bundle_id`.
    pub allow_any_bundle_id: bool,
    /// Additional bundle IDs accepted alongside `config.bundle_id` (e.g. sibling channel builds)
    /// while still rejecting unrelated bundle IDs.
    pub allowed_bundle_ids: Vec<String>,
    /// Optional target key preference override passed to `UpdateEngine::check_feed_required`.
    /// Defaults to empty so the configured `Feed` (e.g. `AnomalyFeed`) picks its own targets.
    pub preferred_targets: Vec<String>,
    /// Suffix appended to `macos-arm64` / `macos-x64` when resolving an external download URL
    /// for non-replaceable or translocated bundles (defaults to `"-dmg"`).
    pub external_target_suffix: String,
    /// Top-level `Info.plist` string key read as the bundle version (defaults to
    /// [`DEFAULT_VERSION_KEY`], i.e. `"CFBundleShortVersionString"`). Apps that keep
    /// `CFBundleShortVersionString` fixed (e.g. `"0.0.0"`) and carry the updater version in
    /// `"CFBundleVersion"` or another top-level string key can override this here.
    pub version_key: String,
}

impl Default for MacUpdateConfig {
    fn default() -> Self {
        Self {
            warm: WarmConfig::default(),
            legacy_stage_slug: None,
            skip_gatekeeper: false,
            require_gatekeeper: None,
            auto_install_env: None,
            allow_any_bundle_id: false,
            allowed_bundle_ids: Vec::new(),
            preferred_targets: Vec::new(),
            external_target_suffix: DEFAULT_EXTERNAL_TARGET_SUFFIX.to_owned(),
            version_key: DEFAULT_VERSION_KEY.to_owned(),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Staged {
    pub(crate) version: String,
    pub(crate) dir: PathBuf,
    pub(crate) app: PathBuf,
    pub(crate) sha256: String,
    pub(crate) meta: Option<receipt::StagedMeta>,
    pub(crate) channel: Option<String>,
}

fn current_mac_platform() -> TargetPlatform {
    TargetPlatform {
        os: TargetOs::Macos,
        arch: TargetArch::current().unwrap_or(TargetArch::Aarch64),
        install: InstallKind::MacosApp,
    }
}

/// Constructs the default macOS [`Platform`] backend for [`crate::platform::make_platform`].
///
/// Requires a configured feed/transport via [`crate::platform::make_platform_with`],
/// [`crate::platform::PlatformBuilder`], or [`MacPlatform::with_engine`]; returns `None` when
/// called without a feed.
pub fn platform(_exe: &Path, _config: &UpdaterConfig) -> Option<Arc<dyn Platform>> {
    None
}

pub(crate) fn platform_with(
    exe: &Path,
    config: UpdaterConfig,
    mac_config: Option<MacUpdateConfig>,
    feed: Arc<dyn crate::feed::Feed>,
    transport: Arc<dyn crate::transport::Transport>,
    store: Option<Arc<dyn UpdateStore>>,
    hooks: Option<Arc<dyn UpdateHooks>>,
) -> Option<Arc<dyn Platform>> {
    let mac_config = mac_config.unwrap_or_default();
    // Validate bundle eligibility and admin policy before constructing `UpdateEngine`, which can
    // migrate persisted anti-rollback state in `store`.
    let exe_canon = exe.canonicalize().ok()?;
    let app = bundle_root_from_exe(&exe_canon)?;
    let _ = exe_canon.strip_prefix(&app).ok()?;
    let bundle = bundle_info_with_key(&app, &mac_config.version_key).ok()?;
    let bundle_id_allowed = mac_config.allow_any_bundle_id
        || config.bundle_id.is_empty()
        || bundle.id == config.bundle_id
        || mac_config.allowed_bundle_ids.iter().any(|allowed| allowed == &bundle.id);
    if !bundle_id_allowed || updates_disabled_by_policy(&bundle.id) {
        return None;
    }
    let store: Arc<dyn UpdateStore> = match store {
        Some(store) => store,
        None => {
            let updates_dir = config
                .updates_dir
                .clone()
                .unwrap_or_else(|| receipt::default_updates_dir(&bundle.id));
            Arc::new(FileUpdateStore::new(updates_dir.join("updater-store.json")))
        }
    };
    let hooks: Arc<dyn UpdateHooks> = hooks.unwrap_or_else(|| Arc::new(DefaultHooks));
    let engine = Arc::new(UpdateEngine::new(config.clone(), feed, transport, store));
    MacPlatform::with_engine(exe, config, mac_config, engine, hooks)
        .map(|p| Arc::new(p) as Arc<dyn Platform>)
}

/// macOS `.app` self-updater implementing [`Platform`].
pub struct MacPlatform {
    pub(super) config: UpdaterConfig,
    pub(super) mac_config: MacUpdateConfig,
    pub(super) bundle: BundleInfo,
    pub(super) exe_rel: PathBuf,
    pub(super) updates_dir: PathBuf,
    engine: Option<Arc<UpdateEngine>>,
    store: Arc<dyn UpdateStore>,
    hooks: Arc<dyn UpdateHooks>,
    install_on_quit_flag: AtomicBool,
    found: Mutex<Option<FeedCandidate>>,
    pub(crate) staged: Mutex<Option<Staged>>,
    last_install_failure: Mutex<Option<crate::platform::LastApplyFailure>>,
    pub(super) last_stage_allows_fallback: AtomicBool,
    #[cfg(feature = "privileged-helper")]
    privileged: Option<privileged::PrivilegedClientState>,
}

impl MacPlatform {
    /// Inspects `exe` inside a `.app` bundle, sweeps dead stages/swap leftovers, syncs
    /// `installed-bundle.json`, and builds a configured [`MacPlatform`].
    pub fn from_bundle(
        exe: &Path,
        config: UpdaterConfig,
        mac_config: MacUpdateConfig,
        engine: Option<Arc<UpdateEngine>>,
        store: Arc<dyn UpdateStore>,
        hooks: Arc<dyn UpdateHooks>,
    ) -> Option<Self> {
        let exe_canon = exe.canonicalize().ok()?;
        let app = bundle_root_from_exe(&exe_canon)?;
        let exe_rel = exe_canon.strip_prefix(&app).ok()?.to_path_buf();
        let bundle = bundle_info_with_key(&app, &mac_config.version_key).ok()?;

        let bundle_id_allowed = mac_config.allow_any_bundle_id
            || config.bundle_id.is_empty()
            || bundle.id == config.bundle_id
            || mac_config
                .allowed_bundle_ids
                .iter()
                .any(|allowed| allowed == &bundle.id);
        if !bundle_id_allowed {
            return None;
        }
        if updates_disabled_by_policy(&bundle.id) {
            return None;
        }

        let updates_dir = config
            .updates_dir
            .clone()
            .unwrap_or_else(|| receipt::default_updates_dir(&bundle.id));

        receipt::sweep_startup_workspace(
            &app,
            &updates_dir,
            &config.app_slug,
            mac_config.legacy_stage_slug.as_deref(),
        );
        receipt::sync_installed_receipt(
            &updates_dir,
            &exe_canon,
            &app.join(&exe_rel),
            store.as_ref(),
        );

        if let Some(ref engine) = engine {
            engine.set_resume_dir(updates_dir.clone());
        }
        let install_on_quit = config.install_on_quit;
        Some(Self {
            config,
            mac_config,
            bundle,
            exe_rel,
            updates_dir,
            engine,
            store,
            hooks,
            install_on_quit_flag: AtomicBool::new(install_on_quit),
            found: Mutex::new(None),
            staged: Mutex::new(None),
            last_install_failure: Mutex::new(None),
            last_stage_allows_fallback: AtomicBool::new(true),
            #[cfg(feature = "privileged-helper")]
            privileged: None,
        })
    }

    /// Creates a [`MacPlatform`] wired to an explicit [`UpdateEngine`], sharing `engine.store()`.
    pub fn with_engine(
        exe: &Path,
        config: UpdaterConfig,
        mac_config: MacUpdateConfig,
        engine: Arc<UpdateEngine>,
        hooks: Arc<dyn UpdateHooks>,
    ) -> Option<Self> {
        let store = engine.store().clone();
        Self::from_bundle(exe, config, mac_config, Some(engine), store, hooks)
    }

    pub fn bundle(&self) -> &BundleInfo {
        &self.bundle
    }
    pub fn updates_dir(&self) -> &Path {
        &self.updates_dir
    }
    pub fn set_install_on_quit(&self, enabled: bool) {
        self.install_on_quit_flag.store(enabled, Ordering::Release);
    }
    /// Checks whether the running `.app` bundle can be replaced in place by the current user,
    /// returning a typed [`ReplaceableError`] explaining why a manual download is required.
    pub fn replaceability(&self) -> Result<(), ReplaceableError> {
        bundle::check_replaceable_reason(&self.bundle.path, &self.config.app_name)
    }

    pub(super) fn can_use_privileged_for(&self, err: &ReplaceableError) -> bool {
        #[cfg(feature = "privileged-helper")]
        {
            err.is_permission_denied()
                && self.privileged.as_ref().is_some_and(|p| {
                    p.refresh_status(&self.bundle.path) == HelperApprovalStatus::Approved
                })
        }
        #[cfg(not(feature = "privileged-helper"))]
        {
            let _ = err;
            false
        }
    }

    pub(super) fn active_feed_channel(&self) -> String {
        self.engine
            .as_ref()
            .map(|e| e.feed_channel())
            .unwrap_or_else(|| self.config.feed_channel.clone())
    }

    fn verify_staged_channel(&self, staged: &Staged) -> Result<(), String> {
        let active = self.active_feed_channel();
        let in_mem_mismatch = staged
            .channel
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_some_and(|ch| ch != active.trim());
        let disk_mismatch = receipt::read_staged_receipt(&self.updates_dir)
            .is_some_and(|r| !r.matches_channel(&active));
        if in_mem_mismatch || disk_mismatch {
            if let Ok(mut slot) = self.staged.lock() {
                *slot = None;
            }
            receipt::clear_staged_receipt(&self.updates_dir);
            std::fs::remove_dir_all(&staged.dir).ok();
            return Err(format!(
                "refusing to apply staged update from a different channel (active channel: '{active}')"
            ));
        }
        Ok(())
    }

    pub(super) fn check_gatekeeper(&self) -> bool {
        self.config.trust.mac_team.should_check_gatekeeper(
            self.mac_config.require_gatekeeper,
            self.mac_config.skip_gatekeeper,
        )
    }

    fn external_target_slug(&self, plat: TargetPlatform) -> String {
        let prefix = match plat.arch {
            TargetArch::Aarch64 => "macos-arm64",
            TargetArch::X86_64 => "macos-x64",
        };
        format!("{prefix}{}", self.mac_config.external_target_suffix.trim())
    }

    /// Chooses the staging root: stages in a `0700` `.{app_slug}.updates-<uid>/` directory on the
    /// bundle's volume when it differs from `updates_dir` so `RENAME_SWAP` stays same-volume O(1).
    pub fn stage_root(&self) -> PathBuf {
        #[cfg(feature = "privileged-helper")]
        if self.uses_privileged_helper() {
            return self.updates_dir.clone();
        }
        receipt::resolve_stage_root(&self.bundle.path, &self.updates_dir, &self.config.app_slug)
    }

    fn verify_quick(&self, staged: &Staged) -> Result<(), String> {
        receipt::verify_quick_stage_with_key(
            &staged.dir,
            &staged.app,
            &self.exe_rel,
            staged.meta,
            &self.bundle.id,
            &staged.version,
            &self.mac_config.version_key,
        )
    }

    pub(super) fn verify_full_with_version(
        &self,
        app: &Path,
        expected_version: &str,
        check_gatekeeper: bool,
    ) -> Result<(), crate::model::UpdateError> {
        verify_bundle(
            app,
            &self.bundle.id,
            &self.config.trust.mac_team,
            check_gatekeeper,
        )
        .map_err(crate::model::UpdateError::verification)?;
        let info = bundle_info_with_key(app, &self.mac_config.version_key)
            .map_err(crate::model::UpdateError::verification)?;
        if info.version != expected_version {
            return Err(crate::model::UpdateError::verification(format!(
                "staged bundle version {} did not match expected {expected_version}",
                info.version
            )));
        }
        Ok(())
    }

    fn verify_staged(
        &self,
        staged: &Staged,
        check_gatekeeper: bool,
    ) -> Result<(), crate::model::UpdateError> {
        match self.verify_quick(staged) {
            Ok(()) => Ok(()),
            Err(why) => {
                eprintln!("updater: fast receipt check fell back to full verification ({why})");
                self.verify_full_with_version(&staged.app, &staged.version, check_gatekeeper)
            }
        }
    }

    /// Verifies the staged bundle, acquires the destination install lock, and atomically swaps
    /// the staged bundle into place while keeping the displaced previous bundle for rollback.
    ///
    /// Call [`PendingSwap::commit`] to finalize and remove the displaced bundle, or
    /// [`PendingSwap::rollback`] to restore it. Dropping the handle without committing rolls back
    /// on a best-effort basis.
    pub fn begin_swap(&self) -> Result<PendingSwap<'_>, String> {
        PendingSwap::begin(self).map_err(|(_, msg)| msg)
    }

    /// Synchronously swaps the staged bundle into place without spawning a relaunch helper.
    pub fn apply_sync(&self) -> Result<(), String> {
        self.begin_swap()?.commit()
    }

    /// Builds the frozen `v1`-compatible [`MacosApplyArgs`] for the currently staged bundle.
    pub fn build_handoff_args(
        &self,
        relaunch: bool,
        wait_pid: u32,
    ) -> Result<MacosApplyArgs, String> {
        let staged = self
            .staged
            .lock()
            .ok()
            .and_then(|s| s.clone())
            .ok_or_else(|| "No staged update ready to install.".to_owned())?;
        let rest: Vec<OsString> = if relaunch {
            without_relaunch_drops(std::env::args_os().skip(1).collect())
                .into_iter()
                .filter(|a| !a.to_str().is_some_and(|s| s.starts_with("-psn_")))
                .collect()
        } else {
            Vec::new()
        };
        Ok(MacosApplyArgs {
            wait: wait_pid,
            dest: self.bundle.path.clone(),
            staged: staged.app,
            ready_dir: staged.dir,
            exe_rel: self.exe_rel.clone(),
            version: staged.version,
            sha256: staged.sha256,
            updates: self.updates_dir.clone(),
            relaunch,
            no_activate: relaunch && !ls_fallback::current_app_is_active(),
            rest,
        })
    }

    fn hand_off(&self, relaunch: bool) -> Result<(), String> {
        self.hand_off_at(relaunch, crate::apply::handoff_click_epoch_us(relaunch))
    }

    fn hand_off_at(&self, relaunch: bool, click_epoch_us: Option<u64>) -> Result<(), String> {
        rune_core::marks::mark("update.handoff.start");
        let staged = self
            .staged
            .lock()
            .ok()
            .and_then(|s| s.clone())
            .ok_or_else(|| "No staged update ready to install.".to_owned())?;
        self.verify_staged_channel(&staged)?;
        let verify_began = rune_core::time::now();
        if let Err(e) = self.verify_staged(&staged, relaunch && self.check_gatekeeper()) {
            let msg = e.to_string();
            if let Ok(mut slot) = self.last_install_failure.lock() {
                *slot = Some(crate::platform::LastApplyFailure {
                    version: staged.version.clone(),
                    digest: Some(staged.sha256.clone()),
                    kind: crate::store::ApplyFailureKind::VerificationFailed,
                    message: msg.clone(),
                });
            }
            receipt::clear_staged_receipt(&self.updates_dir);
            std::fs::remove_dir_all(&staged.dir).ok();
            if let Ok(mut slot) = self.staged.lock() {
                *slot = None;
            }
            return Err(msg);
        }
        let verify_quick_us = crate::apply::elapsed_us_since(verify_began);
        rune_core::marks::mark("update.handoff.verified");

        let apply_args = self.build_handoff_args(relaunch, std::process::id())?;
        let argv = build_macos_apply_argv(&apply_args);
        let mut cmd = Command::new(staged.app.join(&self.exe_rel));
        cmd.args(&argv)
            .current_dir("/")
            .env_remove("RUNE_RELAUNCH_AFTER")
            .env_remove("RUNE_INSTANCE_HANDED")
            .env_remove("RUNE_OPEN_INACTIVE")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);

        #[cfg(feature = "privileged-helper")]
        self.configure_privileged_handoff(&mut cmd, &staged.dir)?;
        warm::propagate_helper_env(&mut cmd, &self.config, &self.mac_config.warm);
        crate::apply::set_telemetry_env(&mut cmd, click_epoch_us, Some(verify_quick_us));
        cmd.spawn()
            .map(drop)
            .map_err(|e| format!("could not start the update helper: {e}"))?;
        if apply_args.relaunch && !apply_args.no_activate {
            ls_fallback::yield_activation_to_bundle(&self.bundle.id);
        }
        if let Ok(mut slot) = self.staged.lock() {
            *slot = None;
        }
        rune_core::marks::mark("update.handoff.spawned");
        Ok(())
    }
}

impl Platform for MacPlatform {
    fn version(&self) -> &str {
        &self.bundle.version
    }

    fn check(&self) -> Result<Option<Target>, String> {
        if let Some(r) = receipt::read_installed_receipt(&self.updates_dir)
            && receipt::file_id(&self.bundle.path.join(&self.exe_rel)) == Some((r.dev, r.ino))
            && r.version != self.bundle.version
        {
            return Ok(Some(Target::Installed(r.version)));
        }
        let Some(ref engine) = self.engine else {
            return Ok(None);
        };
        let plat = current_mac_platform();
        let preferred_refs: Vec<&str> = self
            .mac_config
            .preferred_targets
            .iter()
            .map(String::as_str)
            .collect();
        let outcome = engine
            .check_feed_required(plat, &preferred_refs)
            .map_err(|e| e.to_string())?;
        let FeedOutcome::Available(cand) = outcome else {
            return Ok(None);
        };
        let version = cand.offer.version.clone();
        if let DeliveryMode::ExternalDownload { ref url } = cand.offer.delivery {
            return Ok(Some(Target::External {
                version,
                url: url.clone(),
            }));
        }
        if let Err(why) = bundle::check_replaceable_reason(&self.bundle.path, &self.config.app_name)
            && !self.can_use_privileged_for(&why)
        {
            eprintln!("updater: {why}; offering the download instead");
            let dmg_target = self.external_target_slug(plat);
            let url = engine
                .external_download_url_for(Some(&cand), &dmg_target, true)
                .unwrap_or_default();
            return Ok(Some(Target::External { version, url }));
        }
        if self
            .store
            .load()
            .ok()
            .is_some_and(|d| d.is_mechanism_blocked(&version))
            && self.bundle.path.join(&self.exe_rel).is_file()
        {
            let dmg_target = self.external_target_slug(plat);
            if let Some(url) = engine.external_installer_url_strict(&dmg_target) {
                return Ok(Some(Target::External { version, url }));
            }
        }
        if let Ok(mut slot) = self.found.lock() {
            *slot = Some(*cand);
        }
        Ok(Some(Target::Restart(version)))
    }

    fn stage(&self, report: Report<'_>) -> Result<(), String> {
        self.last_stage_allows_fallback
            .store(true, Ordering::Release);
        let engine = self
            .engine
            .as_ref()
            .ok_or_else(|| "No update feed engine configured".to_owned())?;
        let cand = self
            .found
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .ok_or_else(|| "No update to download".to_owned())?;
        self.stage_candidate_impl(engine, &cand, report)
    }

    fn install(&self) -> Result<(), String> {
        self.install_with_click_epoch_us(crate::apply::handoff_click_epoch_us(true))
    }
    fn install_with_click_epoch_us(&self, click_epoch_us: Option<u64>) -> Result<(), String> {
        if self.config.restart_style == RestartStyle::Handover {
            if self.config.handover_space_policy == HandoverSpacePolicy::WaitForActiveSpace {
                handover::wait_for_active_space_if_needed(self.hooks.as_ref());
            }
            let state = self.hooks.on_handover_save();
            let res = self.install_handover(&state, click_epoch_us);
            if let Err(ref err) = res {
                self.hooks.on_handover_abort(err);
            }
            return res;
        }
        self.hand_off_at(true, click_epoch_us)
    }
    fn install_handover(&self, state: &[u8], click_epoch_us: Option<u64>) -> Result<(), String> {
        handover::run_handover(self, state, click_epoch_us)
    }
    fn relaunches(&self) -> bool {
        false
    }
    fn supports_install_on_quit(&self) -> bool {
        true
    }
    fn installs_on_quit(&self) -> bool {
        self.install_on_quit_flag.load(Ordering::Acquire)
    }
    fn install_on_quit(&self) {
        if let Err(e) = self.hand_off(false) {
            eprintln!("updater: couldn't install on quit: {e}");
        }
    }
    fn auto_install(&self) -> bool {
        self.config.auto_install_on_ready
            || self
                .mac_config
                .auto_install_env
                .as_deref()
                .is_some_and(|k| rune_core::env::var(k).as_deref() == Some("1"))
    }
    fn external(&self) -> bool {
        true
    }
    fn external_install(&self, url: &str) -> Result<(), String> {
        crate::platform::open_external_with_hooks(url, self.hooks.as_ref(), open_external_system)
    }
    fn external_install_system(&self, url: &str) -> Result<(), String> {
        open_external_system(url)
    }
    fn fallback_download_url(&self) -> Option<String> {
        let engine = self.engine.as_ref()?;
        let dmg_target = self.external_target_slug(current_mac_platform());
        engine.external_installer_url_strict(&dmg_target)
    }
    fn has_staged(&self) -> bool {
        self.staged.lock().ok().is_some_and(|s| s.is_some())
    }
    fn is_install_intact(&self) -> bool {
        self.bundle.path.join(&self.exe_rel).is_file()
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
        receipt::peek_apply_failure_info(&self.updates_dir).map(|mut f| {
            f.message = self.hooks.format_error(&f.message);
            f
        })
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

    fn cancel_in_flight(&self) {
        if let Some(ref engine) = self.engine {
            engine.cancel_in_flight();
        }
    }

    fn resolve_feed_channel(
        &self,
        channel: &str,
        switch: crate::feed::ChannelSwitch,
        feed: Option<&Arc<dyn crate::feed::Feed>>,
    ) -> Option<Result<Arc<dyn crate::feed::Feed>, String>> {
        Some(
            self.engine
                .as_ref()
                .ok_or_else(|| "No update feed engine configured".to_owned())
                .and_then(|e| {
                    e.resolve_feed_channel(channel, switch, feed)
                        .map_err(|err| err.to_string())
                }),
        )
    }

    fn set_feed_channel(
        &self,
        channel: &str,
        switch: crate::feed::ChannelSwitch,
        feed: Option<Arc<dyn crate::feed::Feed>>,
    ) -> Result<(), String> {
        let engine = self
            .engine
            .as_ref()
            .ok_or_else(|| "No update feed engine configured".to_owned())?;
        let previous = engine.feed_channel();
        engine
            .set_feed_channel(channel, switch, feed)
            .map_err(|e| e.to_string())?;
        let next = engine.feed_channel();
        if let Ok(mut slot) = self.found.lock() {
            *slot = None;
        }
        self.discard_mismatched_stage(&previous, &next);
        Ok(())
    }
}

fn open_external_system(clean: &str) -> Result<(), String> {
    match Command::new("/usr/bin/open").arg(clean).status() {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!("Could not open the download (open {s})")),
        Err(e) => Err(format!("Could not open the download: {e}")),
    }
}
