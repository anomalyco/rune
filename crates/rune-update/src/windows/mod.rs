//! Windows self-updater backend supporting both single-`.exe` and thin-launcher (`.exe` + `.dll`)
//! per-user installations.
//!
//! All executable names, companion DLL names, publisher CNs, policy keys, helper prefixes, and
//! channels come from [`UpdaterConfig`] and [`WindowsOptions`] — zero hardcoded app constants or
//! `option_env!` reads.

// Workspace lints deny unsafe_code here; narrow Win32 FFI leaf functions opt in locally.

pub mod bundle;
pub mod plain;
pub mod receipt;
pub mod supervisor;
pub mod sweep;
pub mod txf;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use rune_core::handoff::without_relaunch_drops;
#[cfg(feature = "authenticode")]
use rune_core::time::now;

use crate::config::UpdaterConfig;
use crate::engine::UpdateEngine;
use crate::feed::{Feed, FeedCandidate, FeedOutcome};
use crate::hooks::{DefaultHooks, UpdateHooks};
use crate::machine::Target;
use crate::model::{
    DeliveryMode, DeltaPatch, InstallKind, Payload, StagePhase, TargetArch, TargetOs,
    TargetPlatform,
};
use crate::platform::{Platform, Report, StageStep};
use crate::store::{MemoryUpdateStore, UpdateStore};
use crate::transport::Transport;

pub use bundle::{first_start, flush, verify_version_banner};
pub use supervisor::{FAULT_CROSS_DEVICE_EXDEV, hand_off_staged, run_if_asked};

static SEQ: AtomicU64 = AtomicU64::new(1);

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
    /// Force `owned = true` (e.g. for loopback integration tests without `install.json`).
    pub force_owned: bool,
}

#[derive(Clone, Debug)]
struct Staged {
    version: String,
    sha256: String,
    dir: PathBuf,
}

/// Full Windows [`Platform`] implementation driven by [`crate::service::UpdaterService`].
pub struct WindowsPlatform {
    config: UpdaterConfig,
    engine: UpdateEngine,
    store: Arc<dyn UpdateStore>,
    hooks: Arc<dyn UpdateHooks>,
    root: PathBuf,
    exe_name: String,
    updates_dir: PathBuf,
    owned: bool,
    preferred_targets: Vec<String>,
    relaunch_args: Vec<OsString>,
    found: Mutex<Option<FeedCandidate>>,
    staged: Mutex<Option<Staged>>,
}

/// Constructs the default [`Platform`] backend for [`crate::platform::make_platform`].
///
/// Requires a configured feed/transport via [`WindowsPlatform::build`] for network updates;
/// returns `None` when called without a feed.
pub fn platform(_exe: &Path, _config: &UpdaterConfig) -> Option<Arc<dyn Platform>> {
    None
}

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
        if config.validate().is_err() {
            return None;
        }
        #[cfg(feature = "win-install")]
        if let Some(ref key) = opts.policy_key
            && crate::win_install::updates_disabled_by_policy(key)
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

        let root = exe.parent()?.to_path_buf();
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

        if !root.join(&exe_name).is_file() {
            plain::repair_interrupted(
                &root,
                &exe_name,
                config.companion_dll.as_deref(),
                Some(store.as_ref()),
            );
        }
        let _ = receipt::at(
            &root,
            &exe_name,
            config.companion_dll.as_deref(),
            store.as_ref(),
        );
        sweep::sweep(
            &root,
            &updates_dir,
            &config.current_version,
            &exe_name,
            config.companion_dll.as_deref(),
            &config.sweep_helper_prefixes,
            Some(store.as_ref()),
            None,
        );

        let owned = resolve_owned(&root, &config, &opts);
        let preferred_targets = if opts.preferred_targets.is_empty() {
            default_windows_targets()
        } else {
            opts.preferred_targets
        };
        let relaunch_args = opts
            .relaunch_args
            .unwrap_or_else(|| without_relaunch_drops(std::env::args_os().skip(1).collect()));
        let engine = UpdateEngine::new(config.clone(), feed, transport, store.clone());

        Some(Arc::new(Self {
            config,
            engine,
            store,
            hooks,
            root,
            exe_name,
            updates_dir,
            owned,
            preferred_targets,
            relaunch_args,
            found: Mutex::new(None),
            staged: Mutex::new(None),
        }))
    }

    pub fn root(&self) -> &Path {
        &self.root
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
    /// returns the spawned helper [`Child`] handle.
    pub fn hand_off_child(&self, relaunch: bool) -> Result<Child, String> {
        let staged = self
            .staged
            .lock()
            .ok()
            .and_then(|s| s.clone())
            .ok_or_else(|| "No staged update ready to install.".to_owned())?;
        if receipt::at(
            &self.root,
            &self.exe_name,
            self.config.companion_dll.as_deref(),
            self.store.as_ref(),
        )
        .is_some_and(|r| {
            r.version == staged.version
                && r.sha256 == staged.sha256
                && bundle::matches_id(
                    &self.root,
                    &self.exe_name,
                    self.config.companion_dll.as_deref(),
                    &r.bundle,
                )
        }) {
            return Err("Staged update is already installed at root.".to_owned());
        }
        self.verify_quick(&staged.dir)?;
        hand_off_staged(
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
        )
    }

    fn verify_dir(&self, app: &Path) -> Result<(), String> {
        if !app.join(&self.exe_name).is_file() {
            return Err(format!("the update has no {}", self.exe_name));
        }
        verify_publisher_policy_supported(&self.config.trust.windows_publisher)
            .map_err(|e| e.to_string())?;
        #[cfg(feature = "authenticode")]
        if !matches!(
            self.config.trust.windows_publisher,
            crate::trust::WindowsPublisherPolicy::Disabled
        ) {
            let mut files = Vec::new();
            bundle::binaries(app, &mut files);
            for file in &files {
                crate::authenticode::verify_file(file, &self.config.trust.windows_publisher)
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }

    fn verify_quick(&self, dir: &Path) -> Result<(), String> {
        let exe = dir.join(&self.exe_name);
        if !exe.is_file() {
            return Err(format!("the staged update lost {}", exe.display()));
        }
        verify_publisher_policy_supported(&self.config.trust.windows_publisher)
            .map_err(|e| e.to_string())?;
        #[cfg(feature = "authenticode")]
        if !matches!(
            self.config.trust.windows_publisher,
            crate::trust::WindowsPublisherPolicy::Disabled
        ) {
            crate::authenticode::verify_file(&exe, &self.config.trust.windows_publisher)
                .map_err(|e| e.to_string())?;
            if let Some(ref dll_name) = self.config.companion_dll {
                let dll = dir.join(dll_name);
                if dll.is_file() {
                    crate::authenticode::verify_file(&dll, &self.config.trust.windows_publisher)
                        .map_err(|e| e.to_string())?;
                }
            }
        }
        Ok(())
    }

    fn stage_payload(
        &self,
        cand: &FeedCandidate,
        payload: &Payload,
        delta: Option<(&DeltaPatch, PathBuf)>,
        report: Report<'_>,
    ) -> Result<Staged, String> {
        std::fs::create_dir_all(&self.updates_dir)
            .map_err(|e| format!("could not create update dir: {e}"))?;
        let pid = std::process::id();
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let download = self.updates_dir.join(format!("download-{pid}-{seq}"));
        let unpack = beside(&self.root, &format!("staging-{pid}-{seq}"));
        let target_sha = payload.checksum.to_hex();

        let res: Result<Staged, String> = (|| {
            std::fs::create_dir_all(&download)
                .map_err(|e| format!("could not create download dir: {e}"))?;
            std::fs::create_dir_all(&unpack)
                .map_err(|e| format!("could not create unpack dir: {e}"))?;

            let app = if let Some((patch, source_dir)) = delta {
                self.apply_delta_into(cand, patch, &source_dir, &download, &unpack, report)?;
                unpack.clone()
            } else {
                let archive = self
                    .engine
                    .download_verified_payload(payload, &download, "payload.bin", |phase| {
                        forward_phase(phase, false, report);
                    })
                    .map_err(|e| e.to_string())?;
                report(StageStep::Unpacking, 0, 0);
                bundle::unpack_payload(payload.format, &archive, &unpack, &self.exe_name)?;
                let app = bundle::locate(&unpack, &self.exe_name)?;
                report(StageStep::Verifying, 0, 0);
                self.verify_dir(&app)?;
                app
            };

            let dest = beside(&self.root, &format!("ready-{target_sha}-{pid}-{seq}"));
            if std::fs::symlink_metadata(&dest).is_ok() {
                return Err(format!(
                    "could not stage the update: {} already exists",
                    dest.display()
                ));
            }
            std::fs::rename(&app, &dest).map_err(|e| format!("could not stage the update: {e}"))?;
            if let Err(e) = receipt::stage(
                &self.root,
                &dest,
                &self.exe_name,
                self.config.companion_dll.as_deref(),
                &cand.offer.version,
                &target_sha,
                self.store.as_ref(),
            ) {
                plain::retire_retrying(&dest, Some(&self.exe_name)).ok();
                return Err(e);
            }
            flush(&dest);
            if self.config.prewarm {
                first_start(&dest.join(&self.exe_name));
            }
            Ok(Staged {
                version: cand.offer.version.clone(),
                sha256: target_sha,
                dir: dest,
            })
        })();

        std::fs::remove_dir_all(&download).ok();
        std::fs::remove_dir_all(&unpack).ok();
        res
    }

    fn apply_delta_into(
        &self,
        cand: &FeedCandidate,
        patch: &DeltaPatch,
        source_dir: &Path,
        download: &Path,
        unpack: &Path,
        report: Report<'_>,
    ) -> Result<(), String> {
        #[cfg(feature = "delta")]
        {
            self.engine
                .verify_delta(cand, patch)
                .map_err(|e| e.to_string())?;
            let patch_payload = Payload {
                format: crate::model::PayloadFormat::RawBinary,
                url: patch.url.clone(),
                size: patch.size,
                checksum: patch.checksum,
                signature: patch.signature.clone(),
                deltas: Vec::new(),
            };
            let patch_file = self
                .engine
                .download_verified_payload(&patch_payload, download, "delta.patch", |phase| {
                    forward_phase(phase, true, report);
                })
                .map_err(|e| e.to_string())?;
            report(StageStep::Patching, 0, 0);
            crate::delta::apply_patch(source_dir, &patch_file, unpack, None, None, None)
                .map_err(|e| format!("delta patch failed: {e}"))?;
            report(StageStep::Verifying, 0, 0);
            self.verify_dir(unpack)?;
            verify_version_banner(
                &unpack.join(&self.exe_name),
                &self.config.app_slug,
                &self.config.app_name,
                &cand.offer.version,
                self.config.build_channel,
            )
        }
        #[cfg(not(feature = "delta"))]
        {
            let _ = (cand, patch, source_dir, download, unpack, report);
            Err("binary delta support is disabled in this build".to_owned())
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
        sweep::sweep(
            &self.root,
            &self.updates_dir,
            &self.config.current_version,
            &self.exe_name,
            self.config.companion_dll.as_deref(),
            &self.config.sweep_helper_prefixes,
            Some(self.store.as_ref()),
            active_staged
                .as_ref()
                .map(|(d, v)| (d.as_path(), v.as_str())),
        );
        if let Some(installed) = receipt::at(
            &self.root,
            &self.exe_name,
            self.config.companion_dll.as_deref(),
            self.store.as_ref(),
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
            .check_feed(platform, &target_refs)
            .map_err(|e| e.to_string())?;
        match outcome {
            FeedOutcome::UpToDate
            | FeedOutcome::NotModified
            | FeedOutcome::NoTarget
            | FeedOutcome::RolloutDeferred { .. } => Ok(None),
            FeedOutcome::Available(cand) => {
                let version = cand.offer.version.clone();
                let delivery = cand.offer.delivery.clone();
                if let Ok(mut slot) = self.found.lock() {
                    *slot = Some(*cand);
                }
                match delivery {
                    DeliveryMode::AlreadyInstalled => Ok(Some(Target::Installed(version))),
                    DeliveryMode::ExternalDownload { url } => {
                        Ok(Some(Target::External { version, url }))
                    }
                    DeliveryMode::InAppRestart => {
                        if !self.owned || check_replaceable(&self.root).is_err() {
                            return Ok(Some(Target::External {
                                version,
                                url: String::new(),
                            }));
                        }
                        Ok(Some(Target::Restart(version)))
                    }
                }
            }
        }
    }

    fn stage(&self, report: Report<'_>) -> Result<(), String> {
        let cand = self
            .found
            .lock()
            .ok()
            .and_then(|s| s.clone())
            .ok_or_else(|| "No update to download".to_owned())?;
        let payload = cand
            .offer
            .payload
            .clone()
            .ok_or_else(|| "Update candidate carries no downloadable payload".to_owned())?;
        let target_sha = payload.checksum.to_hex();

        if let Some(staged_dir) = receipt::staged_dir_if_matches(
            &self.root,
            &self.exe_name,
            self.config.companion_dll.as_deref(),
            &cand.offer.version,
            &target_sha,
            self.store.as_ref(),
        ) {
            self.verify_quick(&staged_dir)?;
            if self.config.prewarm {
                first_start(&staged_dir.join(&self.exe_name));
            }
            let keep = staged_dir.clone();
            let prev = self.staged.lock().ok().and_then(|mut s| {
                s.replace(Staged {
                    version: cand.offer.version.clone(),
                    sha256: target_sha,
                    dir: staged_dir,
                })
            });
            if let Some(prev) = prev
                && prev.dir != keep
            {
                plain::retire_retrying(&prev.dir, Some(&self.exe_name)).ok();
            }
            return Ok(());
        }

        check_replaceable(&self.root)?;
        let installed_sha = self
            .store
            .load()
            .ok()
            .and_then(|d| d.installed_release.map(|r| r.sha256));
        let delta = installed_sha.as_deref().and_then(|base_sha| {
            payload
                .deltas
                .iter()
                .find(|p| p.from_sha256.eq_ignore_ascii_case(base_sha))
                .map(|p| (p, self.root.clone()))
        });
        let has_delta = delta.is_some();
        let staged = match self.stage_payload(&cand, &payload, delta, report) {
            Ok(s) => s,
            Err(_) if has_delta => self.stage_payload(&cand, &payload, None, report)?,
            Err(e) => return Err(e),
        };
        let (keep, keep_ver) = (staged.dir.clone(), staged.version.clone());
        let prev = self.staged.lock().ok().and_then(|mut s| s.replace(staged));
        if let Some(prev) = prev
            && prev.dir != keep
        {
            plain::retire_retrying(&prev.dir, Some(&self.exe_name)).ok();
        }
        sweep::sweep(
            &self.root,
            &self.updates_dir,
            &self.config.current_version,
            &self.exe_name,
            self.config.companion_dll.as_deref(),
            &self.config.sweep_helper_prefixes,
            Some(self.store.as_ref()),
            Some((&keep, &keep_ver)),
        );
        Ok(())
    }

    fn install(&self) -> Result<(), String> {
        self.hand_off_child(true).map(|_| ())
    }

    fn relaunches(&self) -> bool {
        self.owned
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

    fn take_last_error(&self) -> Option<String> {
        let installed = receipt::at(
            &self.root,
            &self.exe_name,
            self.config.companion_dll.as_deref(),
            self.store.as_ref(),
        )
        .map(|r| r.version);
        receipt::take_apply_failure(
            &self.updates_dir,
            &self.config.current_version,
            installed.as_deref(),
        )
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
}

fn open_external_system(clean: &str) -> Result<(), String> {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let rundll32 = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("System32")
        .join("rundll32.exe");
    match std::process::Command::new(rundll32)
        .arg("url.dll,FileProtocolHandler")
        .arg(clean)
        .creation_flags(CREATE_NO_WINDOW)
        .status()
    {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!("Could not open the download ({s})")),
        Err(e) => Err(format!("Could not open the download: {e}")),
    }
}

/// Fails closed when `policy` requires Windows Authenticode verification but this build was
/// compiled without the `authenticode` feature.
pub fn verify_publisher_policy_supported(
    policy: &crate::trust::WindowsPublisherPolicy,
) -> Result<(), crate::model::UpdateError> {
    #[cfg(not(feature = "authenticode"))]
    if !matches!(policy, crate::trust::WindowsPublisherPolicy::Disabled) {
        return Err(crate::model::UpdateError::verification(
            "Windows publisher verification requires the `authenticode` feature",
        ));
    }
    #[cfg(feature = "authenticode")]
    let _ = policy;
    Ok(())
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

pub(crate) fn dir_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub(crate) fn parse_pid_prefix(rest: &str) -> Option<u32> {
    rest.split_once('-')?.0.parse().ok()
}

pub(crate) fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let len = prefix.len();
    s.is_char_boundary(len)
        .then(|| s[..len].eq_ignore_ascii_case(prefix).then_some(&s[len..]))
        .flatten()
}

pub(crate) fn strip_suffix_ci<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    let start = s.len().checked_sub(suffix.len())?;
    s.is_char_boundary(start)
        .then(|| {
            s[start..]
                .eq_ignore_ascii_case(suffix)
                .then_some(&s[..start])
        })
        .flatten()
}

fn resolve_owned(root: &Path, config: &UpdaterConfig, opts: &WindowsOptions) -> bool {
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
        if crate::win_install::has_receipt(spec, root) {
            return true;
        }
        if crate::win_install::installed_by_setup(spec, root) {
            return crate::win_install::write_receipt(spec, root).is_ok();
        }
        return false;
    }
    let _ = root;
    false
}

fn default_windows_targets() -> Vec<String> {
    let keys: &[&str] = match TargetArch::current() {
        Some(TargetArch::Aarch64) => &["windows-arm64-zst", "windows-aarch64", "windows-arm64"],
        _ => &["windows-x64-zst", "windows-x86_64", "windows-x64"],
    };
    keys.iter().map(|s| (*s).to_owned()).collect()
}

fn check_replaceable(root: &Path) -> Result<(), String> {
    let parent = root
        .parent()
        .ok_or_else(|| "The install folder has no parent folder.".to_owned())?;
    let probe = parent.join(format!(
        ".rune-update-write-probe-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::File::create(&probe).map_err(|_| format!("{} is not writable.", parent.display()))?;
    std::fs::remove_file(&probe).ok();
    Ok(())
}

fn forward_phase(phase: StagePhase, delta: bool, report: Report<'_>) {
    match phase {
        StagePhase::Downloading { downloaded, total } => {
            report(
                StageStep::Downloading { delta },
                downloaded,
                total.unwrap_or(0),
            );
        }
        StagePhase::Verifying => report(StageStep::Verifying, 0, 0),
        StagePhase::ApplyingDelta { written, total } => report(StageStep::Patching, written, total),
        StagePhase::Unpacking { read_bytes, total } => {
            report(StageStep::Unpacking, read_bytes, total.unwrap_or(0));
        }
        StagePhase::Idle | StagePhase::Warming | StagePhase::Ready => {}
    }
}

pub(crate) fn log(message: &str) {
    eprintln!("{message}");
}
