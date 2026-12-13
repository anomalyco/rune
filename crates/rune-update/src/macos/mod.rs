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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use rune_core::handoff::without_relaunch_drops;

use crate::apply::{MacosApplyArgs, build_macos_apply_argv};
use crate::config::UpdaterConfig;
use crate::engine::UpdateEngine;
use crate::feed::{FeedCandidate, FeedOutcome};
use crate::hooks::{DefaultHooks, HandoffKind, UpdateHooks};
use crate::machine::Target;
use crate::model::{
    DeliveryMode, InstallKind, PayloadFormat, StagePhase, TargetArch, TargetOs, TargetPlatform,
};
use crate::platform::{Platform, Report, StageStep};
use crate::store::{FileUpdateStore, MemoryUpdateStore, UpdateStore};
use crate::trust::MacTeamPolicy;
use crate::tx::InstallLock;

pub mod bundle;
pub mod clone;
pub mod ls_fallback;
pub mod receipt;
pub mod spawn;
pub mod supervisor;
pub mod warm;

pub use self::bundle::{BundleInfo, bundle_info, bundle_root_from_exe, verify_bundle};
pub use self::ls_fallback::drain_prev_pid_asn;
pub use self::receipt::updates_disabled_by_policy;
pub use self::supervisor::{SupervisorOptions, run_if_asked, run_supervisor};
pub use self::warm::WarmConfig;

static STAGE_SEQ: AtomicU64 = AtomicU64::new(1);

/// macOS-specific tuning layered on top of [`UpdaterConfig`].
#[derive(Clone, Debug, Default)]
pub struct MacUpdateConfig {
    /// Page-cache `F_RDADVISE` prewarm lists (dylib prefix, bundle fonts, profile data files).
    pub warm: WarmConfig,
    /// Optional legacy secondary-volume staging slug to sweep/adopt alongside `app_slug`.
    pub legacy_stage_slug: Option<String>,
    /// Skip `spctl --assess` and notarization requirement (strictly for local/unsigned testing).
    pub skip_gatekeeper: bool,
    /// Optional explicit environment variable that forces `auto_install()` when set to `"1"`.
    pub auto_install_env: Option<String>,
    /// Allow constructing a platform updater even if the bundle ID differs from `config.bundle_id`.
    pub allow_any_bundle_id: bool,
}

#[derive(Clone, Debug)]
struct Staged {
    version: String,
    dir: PathBuf,
    app: PathBuf,
    sha256: String,
    meta: Option<receipt::StagedMeta>,
}

fn current_mac_platform() -> TargetPlatform {
    TargetPlatform {
        os: TargetOs::Macos,
        arch: TargetArch::current().unwrap_or(TargetArch::Aarch64),
        install: InstallKind::MacosApp,
    }
}

/// Constructs the default macOS platform updater for `exe` and `config`.
pub fn platform(exe: &Path, config: &UpdaterConfig) -> Option<Arc<dyn Platform>> {
    let updates_dir = config
        .updates_dir
        .clone()
        .unwrap_or_else(|| receipt::default_updates_dir(&config.bundle_id));
    let store: Arc<dyn UpdateStore> =
        Arc::new(FileUpdateStore::new(updates_dir.join("updater-store.json")));
    let hooks: Arc<dyn UpdateHooks> = Arc::new(DefaultHooks);
    MacPlatform::from_bundle(
        exe,
        config.clone(),
        MacUpdateConfig::default(),
        None,
        store,
        hooks,
    )
    .map(|p| Arc::new(p) as Arc<dyn Platform>)
}

/// macOS `.app` self-updater implementing [`Platform`].
pub struct MacPlatform {
    config: UpdaterConfig,
    mac_config: MacUpdateConfig,
    bundle: BundleInfo,
    exe_rel: PathBuf,
    updates_dir: PathBuf,
    engine: Option<Arc<UpdateEngine>>,
    store: Arc<dyn UpdateStore>,
    hooks: Arc<dyn UpdateHooks>,
    install_on_quit_flag: AtomicBool,
    found: Mutex<Option<FeedCandidate>>,
    staged: Mutex<Option<Staged>>,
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
        let bundle = bundle_info(&app).ok()?;

        if !mac_config.allow_any_bundle_id
            && !config.bundle_id.is_empty()
            && bundle.id != config.bundle_id
        {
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
        })
    }

    /// Creates a [`MacPlatform`] wired to an explicit [`UpdateEngine`] and in-memory store.
    pub fn with_engine(
        exe: &Path,
        config: UpdaterConfig,
        mac_config: MacUpdateConfig,
        engine: Arc<UpdateEngine>,
        hooks: Arc<dyn UpdateHooks>,
    ) -> Option<Self> {
        Self::from_bundle(
            exe,
            config,
            mac_config,
            Some(engine),
            Arc::new(MemoryUpdateStore::default()),
            hooks,
        )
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

    fn check_gatekeeper(&self) -> bool {
        !self.mac_config.skip_gatekeeper
            && !matches!(self.config.trust.mac_team, MacTeamPolicy::Disabled)
    }

    /// Chooses the staging root: stages in a `0700` `.{app_slug}.updates-<uid>/` directory on the
    /// bundle's volume when it differs from `updates_dir` so `RENAME_SWAP` stays same-volume O(1).
    pub fn stage_root(&self) -> PathBuf {
        receipt::resolve_stage_root(&self.bundle.path, &self.updates_dir, &self.config.app_slug)
    }

    fn verify_quick(&self, staged: &Staged) -> Result<(), String> {
        receipt::verify_quick_stage(
            &staged.dir,
            &staged.app,
            &self.exe_rel,
            staged.meta,
            &self.bundle.id,
            &staged.version,
        )
    }

    fn verify_full_with_version(
        &self,
        app: &Path,
        expected_version: &str,
        check_gatekeeper: bool,
    ) -> Result<(), String> {
        verify_bundle(
            app,
            &self.bundle.id,
            &self.config.trust.mac_team,
            check_gatekeeper,
        )?;
        let info = bundle_info(app)?;
        if info.version != expected_version {
            return Err(format!(
                "staged bundle version {} did not match expected {expected_version}",
                info.version
            ));
        }
        Ok(())
    }

    fn verify_staged(&self, staged: &Staged, check_gatekeeper: bool) -> Result<(), String> {
        match self.verify_quick(staged) {
            Ok(()) => Ok(()),
            Err(why) => {
                eprintln!("updater: fast receipt check fell back to full verification ({why})");
                self.verify_full_with_version(&staged.app, &staged.version, check_gatekeeper)
            }
        }
    }

    /// Stages a local `.zip` archive directly (useful for local installers and tests).
    pub fn stage_local_zip(
        &self,
        version: &str,
        sha256: &str,
        zip_path: &Path,
    ) -> Result<(), String> {
        bundle::check_replaceable(&self.bundle.path, &self.config.app_name)?;
        let staged = self.stage_in_dir(version, sha256, |_dir, unpacked| {
            bundle::unpack_zip(zip_path, unpacked)?;
            let app = bundle::find_app_bundle(unpacked)?;
            self.verify_full_with_version(&app, version, self.check_gatekeeper())?;
            Ok(app)
        })?;
        self.install_staged_slot(staged);
        Ok(())
    }

    /// Attempts to adopt a verified `staged-bundle.json` already on disk for `(version, sha256)`.
    pub fn adopt_persisted_stage(&self, version: &str, sha256: &str) -> Result<bool, String> {
        let Some(r) = receipt::read_staged_receipt(&self.updates_dir) else {
            return Ok(false);
        };
        let Some(ready_dir) = r.ready_dir(&self.updates_dir) else {
            receipt::clear_staged_receipt(&self.updates_dir);
            return Ok(false);
        };
        let verified_app = bundle::find_app_bundle(&ready_dir.join("unpacked"))
            .ok()
            .filter(|app| {
                receipt::file_id(&app.join(&self.exe_rel)) == Some((r.exe_dev, r.exe_ino))
                    && verify_bundle(
                        app,
                        &self.bundle.id,
                        &self.config.trust.mac_team,
                        self.check_gatekeeper(),
                    )
                    .is_ok()
                    && bundle_info(app).is_ok_and(|info| info.version == r.version)
            });
        match verified_app {
            Some(app) if r.version == version && r.sha256 == sha256 => {
                let meta = receipt::ensure_private_dir(&ready_dir)
                    .ok()
                    .and_then(|()| receipt::staged_meta(&app, &app.join(&self.exe_rel)))
                    .or_else(|| r.meta());
                if self.config.prewarm {
                    let (warm_app, warm_exe_rel, extras) = (
                        app.clone(),
                        self.exe_rel.clone(),
                        self.config.extra_warm_binaries.clone(),
                    );
                    std::thread::Builder::new()
                        .name("updater-adopt-warm".into())
                        .spawn(move || {
                            bundle::warm_staged_bundle(&warm_app, &warm_exe_rel, &extras)
                        })
                        .ok();
                }
                self.install_staged_slot(Staged {
                    version: version.to_owned(),
                    dir: ready_dir,
                    app,
                    sha256: r.sha256,
                    meta,
                });
                Ok(true)
            }
            Some(_) => Ok(false),
            None => {
                receipt::clear_staged_receipt(&self.updates_dir);
                std::fs::remove_dir_all(&ready_dir).ok();
                Ok(false)
            }
        }
    }

    fn install_staged_slot(&self, staged: Staged) {
        let keep_dir = staged.dir.clone();
        let stage_root = keep_dir.parent().map(Path::to_path_buf);
        let prev = self
            .staged
            .lock()
            .ok()
            .and_then(|mut slot| slot.replace(staged));
        if let Some(prev) = prev
            && prev.dir != keep_dir
        {
            std::fs::remove_dir_all(prev.dir).ok();
        }
        receipt::sweep_old_stages(&self.updates_dir, &self.updates_dir);
        if let Some(root) = stage_root
            && !receipt::same_dir(&root, &self.updates_dir)
        {
            receipt::sweep_old_stages(&root, &self.updates_dir);
        }
    }

    /// Synchronously swaps the staged bundle into place without spawning a relaunch helper.
    pub fn apply_sync(&self) -> Result<(), String> {
        let staged = self
            .staged
            .lock()
            .ok()
            .and_then(|mut s| s.take())
            .ok_or_else(|| "No staged update ready to install.".to_owned())?;
        if let Err(e) = self.verify_staged(&staged, self.check_gatekeeper()) {
            receipt::clear_staged_receipt(&self.updates_dir);
            std::fs::remove_dir_all(&staged.dir).ok();
            return Err(e);
        }
        let _install_lock =
            InstallLock::acquire(&self.bundle.path, false).map_err(|e| e.to_string())?;
        bundle::swap(&staged.app, &self.bundle.path)?;
        receipt::clear_staged_receipt(&self.updates_dir);
        receipt::write_installed_receipt(
            &self.updates_dir,
            &self.bundle.path.join(&self.exe_rel),
            &staged.version,
            &staged.sha256,
        );
        receipt::record_installed_in_store(self.store.as_ref(), staged.version, staged.sha256);
        std::fs::remove_dir_all(&staged.dir).ok();
        Ok(())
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
        rune_core::marks::mark("update.handoff.start");
        let staged = self
            .staged
            .lock()
            .ok()
            .and_then(|s| s.clone())
            .ok_or_else(|| "No staged update ready to install.".to_owned())?;
        if let Err(e) = self.verify_staged(&staged, relaunch && self.check_gatekeeper()) {
            receipt::clear_staged_receipt(&self.updates_dir);
            std::fs::remove_dir_all(&staged.dir).ok();
            if let Ok(mut slot) = self.staged.lock() {
                *slot = None;
            }
            return Err(e);
        }
        rune_core::marks::mark("update.handoff.verified");
        self.hooks.on_before_handoff(if relaunch {
            HandoffKind::Relaunch
        } else {
            HandoffKind::InstallOnQuit
        });

        let apply_args = self.build_handoff_args(relaunch, std::process::id())?;
        let argv = build_macos_apply_argv(&apply_args);
        let mut cmd = Command::new(staged.app.join(&self.exe_rel));
        cmd.args(&argv)
            .current_dir("/")
            .env_remove("RUNE_RELAUNCH_AFTER")
            .env_remove("RUNE_INSTANCE_HANDED")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);

        warm::propagate_helper_env(&mut cmd, &self.config, &self.mac_config.warm);
        cmd.spawn()
            .map(drop)
            .map_err(|e| format!("could not start the update helper: {e}"))?;
        if let Ok(mut slot) = self.staged.lock() {
            *slot = None;
        }
        rune_core::marks::mark("update.handoff.spawned");
        Ok(())
    }

    #[cfg(feature = "delta")]
    fn try_stage_delta(
        &self,
        engine: &UpdateEngine,
        cand: &FeedCandidate,
        dir: &Path,
        unpacked: &Path,
        report: Report<'_>,
    ) -> Option<PathBuf> {
        let base_sha = self.store.load().ok()?.installed_release?.sha256;
        let payload = cand.offer.payload.as_ref()?;
        let patch = payload.deltas.iter().find(|p| p.from_sha256 == base_sha)?;
        engine.verify_delta(cand, patch).ok()?;
        let patch_payload = crate::model::Payload {
            format: PayloadFormat::RawBinary,
            url: patch.url.clone(),
            size: patch.size,
            checksum: patch.checksum,
            signature: patch.signature.clone(),
            deltas: Vec::new(),
        };
        let patch_file = engine
            .download_verified_payload(&patch_payload, dir, "update.patch", |ph| {
                if let StagePhase::Downloading { downloaded, total } = ph {
                    report(
                        StageStep::Downloading { delta: true },
                        downloaded,
                        total.unwrap_or(0),
                    );
                }
            })
            .ok()?;
        let app = unpacked.join(self.bundle.path.file_name()?);
        report(StageStep::Patching, 0, 0);
        let clone_hook: crate::delta::CloneFileFn<'_> = &clone::try_clone_regular_file;
        let ok = std::fs::File::open(&patch_file).ok().is_some_and(|f| {
            crate::delta::apply_patch_reader_with(
                &self.bundle.path,
                f,
                &app,
                Some(base_sha.as_str()),
                Some(patch.to_sha256.as_str()),
                crate::delta::ApplyHooks {
                    on_progress: None,
                    clone_file: Some(clone_hook),
                },
            )
            .is_ok()
        });
        std::fs::remove_file(&patch_file).ok();
        if ok {
            report(StageStep::Verifying, 0, 0);
            if verify_bundle(
                &app,
                &self.bundle.id,
                &self.config.trust.mac_team,
                self.check_gatekeeper(),
            )
            .is_ok()
                && bundle_info(&app).is_ok_and(|info| info.version == cand.offer.version)
            {
                return Some(app);
            }
        }
        std::fs::remove_dir_all(&app).ok();
        None
    }

    fn stage_in_dir(
        &self,
        version: &str,
        sha256: &str,
        build: impl FnOnce(&Path, &Path) -> Result<PathBuf, String>,
    ) -> Result<Staged, String> {
        let root = self.stage_root();
        std::fs::create_dir_all(&root).map_err(|e| format!("could not create update dir: {e}"))?;
        let pid = std::process::id();
        let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = root.join(format!("stage-{pid}-{seq}"));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).map_err(|e| format!("could not create stage dir: {e}"))?;
        receipt::ensure_private_dir(&dir)?;
        let ready_name = format!("ready-{sha256}-{pid}-{seq}");
        let ready_dir = root.join(&ready_name);
        let mut promoted = false;
        let result = (|| {
            let unpacked = dir.join("unpacked");
            std::fs::create_dir_all(&unpacked)
                .map_err(|e| format!("could not create unpack dir: {e}"))?;
            let app = build(&dir, &unpacked)?;
            if self.config.prewarm {
                bundle::warm_staged_bundle(&app, &self.exe_rel, &self.config.extra_warm_binaries);
            }
            let app_rel = app
                .strip_prefix(&dir)
                .map_err(|_| "staged app bundle escaped stage directory".to_owned())?
                .to_path_buf();
            if std::fs::symlink_metadata(&ready_dir).is_ok() {
                return Err(format!(
                    "could not promote staged bundle: {} already exists",
                    ready_dir.display()
                ));
            }
            std::fs::rename(&dir, &ready_dir)
                .map_err(|e| format!("could not promote staged bundle: {e}"))?;
            promoted = true;
            receipt::ensure_private_dir(&ready_dir)?;
            let ready_app = ready_dir.join(app_rel);
            let meta = receipt::staged_meta(&ready_app, &ready_app.join(&self.exe_rel))
                .ok_or_else(|| {
                    format!("could not inspect staged bundle {}", ready_app.display())
                })?;
            receipt::write_staged_receipt(
                &self.updates_dir,
                &root,
                &ready_name,
                meta,
                version,
                sha256,
            )?;
            Ok(Staged {
                version: version.to_owned(),
                dir: ready_dir.clone(),
                app: ready_app,
                sha256: sha256.to_owned(),
                meta: Some(meta),
            })
        })();
        if result.is_err() {
            std::fs::remove_dir_all(if promoted { &ready_dir } else { &dir }).ok();
        }
        result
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
        let outcome = engine
            .check_feed(plat, &[plat.target_key()])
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
        if let Err(why) = bundle::check_replaceable(&self.bundle.path, &self.config.app_name) {
            eprintln!("updater: {why}; offering the download instead");
            let url = cand
                .fallback
                .as_ref()
                .or(cand.offer.payload.as_ref())
                .map(|p| p.url.clone())
                .unwrap_or_default();
            return Ok(Some(Target::External { version, url }));
        }
        if let Ok(mut slot) = self.found.lock() {
            *slot = Some(*cand);
        }
        Ok(Some(Target::Restart(version)))
    }

    fn stage(&self, report: Report<'_>) -> Result<(), String> {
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
        let payload = cand
            .offer
            .payload
            .as_ref()
            .ok_or_else(|| "Update offer has no downloadable payload".to_owned())?;
        let target_sha = payload.checksum.to_hex();

        if let Ok(slot) = self.staged.lock()
            && let Some(st) = slot.as_ref()
            && st.version == cand.offer.version
            && st.sha256 == target_sha
            && st.app.exists()
        {
            return Ok(());
        }
        if target_sha.len() == 64 && self.adopt_persisted_stage(&cand.offer.version, &target_sha)? {
            return Ok(());
        }
        bundle::check_replaceable(&self.bundle.path, &self.config.app_name)?;

        let staged = self.stage_in_dir(&cand.offer.version, &target_sha, |dir, unpacked| {
            #[cfg(feature = "delta")]
            if let Some(app) = self.try_stage_delta(engine, &cand, dir, unpacked, report) {
                return Ok(app);
            }
            let filename = match payload.format {
                PayloadFormat::TarZst => "update.tar.zst",
                _ => "update.zip",
            };
            let archive = engine
                .download_verified_payload(payload, dir, filename, |ph| {
                    if let StagePhase::Downloading { downloaded, total } = ph {
                        report(
                            StageStep::Downloading { delta: false },
                            downloaded,
                            total.unwrap_or(0),
                        );
                    }
                })
                .map_err(|e| e.to_string())?;
            report(StageStep::Unpacking, 0, 0);
            match payload.format {
                PayloadFormat::TarZst => {
                    #[cfg(feature = "tar-zst")]
                    {
                        crate::tar_zst::unpack_file(
                            &archive,
                            unpacked,
                            crate::tar_zst::Policy::default(),
                        )
                        .map_err(|e| format!("could not unpack tar.zst archive: {e}"))?;
                    }
                    #[cfg(not(feature = "tar-zst"))]
                    {
                        return Err("tar.zst unpacking is disabled in this build".to_owned());
                    }
                }
                _ => bundle::unpack_zip(&archive, unpacked)?,
            }
            std::fs::remove_file(&archive).ok();
            let app = bundle::find_app_bundle(unpacked)?;
            report(StageStep::Verifying, 0, 0);
            self.verify_full_with_version(&app, &cand.offer.version, self.check_gatekeeper())?;
            Ok(app)
        })?;
        self.install_staged_slot(staged);
        Ok(())
    }

    fn install(&self) -> Result<(), String> {
        self.hand_off(true)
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
        self.hooks.preflight_external_url(url)?;
        if self.hooks.open_external_url(url).is_ok() {
            return Ok(());
        }
        match Command::new("/usr/bin/open").arg(url).status() {
            Ok(s) if s.success() => Ok(()),
            Ok(s) => Err(format!("Could not open the download (open {s})")),
            Err(e) => Err(format!("Could not open the download: {e}")),
        }
    }
    fn has_staged(&self) -> bool {
        self.staged.lock().ok().is_some_and(|s| s.is_some())
    }
    fn take_last_error(&self) -> Option<String> {
        receipt::take_apply_failure(&self.updates_dir)
    }
}
