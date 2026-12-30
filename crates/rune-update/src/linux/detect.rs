//! Linux install detection (unpacked user installs, writable/read-only AppImage, single- and
//! multi-arch `.deb`, `.rpm`) and NixOS/Guix-compatible trusted binary lookup (`rpm`, `xdg-open`,
//! `gio open`) gated behind [`crate::hooks::UpdateHooks::preflight_external_url`].

#![forbid(unsafe_code)]

use std::fs;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use crate::hooks::UpdateHooks;

use crate::config::UpdaterConfig;

use super::{appimage, dirfd, unpacked};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallKind {
    /// Writable unpacked user install (`<root>/bin/<package>` + `<root>/install.json`).
    UnpackedInPlace {
        root: PathBuf,
        parent_id: (u64, u64),
    },
    /// Writable regular AppImage at `$APPIMAGE`.
    AppImageInPlace {
        path: PathBuf,
        parent_id: (u64, u64),
    },
    /// Non-writable or symlinked AppImage: offers the direct HTTPS AppImage download link.
    AppImageExternal,
    Deb,
    Rpm,
}

impl InstallKind {
    pub fn suffix(&self) -> &'static str {
        match self {
            InstallKind::UnpackedInPlace { .. } => "zst",
            InstallKind::AppImageInPlace { .. } | InstallKind::AppImageExternal => "appimage",
            InstallKind::Deb => "deb",
            InstallKind::Rpm => "rpm",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            InstallKind::UnpackedInPlace { .. } => "Unpacked (in-place)",
            InstallKind::AppImageInPlace { .. } => "AppImage (in-place)",
            InstallKind::AppImageExternal => "AppImage (download link)",
            InstallKind::Deb => "Deb (download link)",
            InstallKind::Rpm => "Rpm (download link)",
        }
    }
}

/// Returns `true` when the running binary is managed by Snap, Flatpak, or the Nix store
/// (`/nix/store/`), where in-app self-update must stay disabled (`None`).
pub fn is_externally_managed(exe: &Path) -> bool {
    if rune_core::env::var_os("SNAP").is_some()
        || rune_core::env::var_os("FLATPAK_ID").is_some()
        || Path::new("/.flatpak-info").exists()
    {
        return true;
    }
    let nix_store = Path::new("/nix/store");
    if exe.starts_with(nix_store) {
        return true;
    }
    exe.canonicalize()
        .is_ok_and(|canon| canon.starts_with(nix_store))
}

/// Resolves a system utility (`rpm`, `xdg-open`, `gio`, `update-desktop-database`) across
/// standard FHS, NixOS/Guix system profiles, and non-world-writable absolute `PATH` entries.
pub fn resolve_trusted_binary(name: &str) -> Option<PathBuf> {
    let uid = dirfd::effective_uid();
    let trusted_dir_ok = |dir: &Path| -> bool {
        dir.is_absolute()
            && fs::metadata(dir).is_ok_and(|m| {
                m.is_dir() && (m.mode() & 0o002 == 0) && (m.uid() == 0 || m.uid() == uid)
            })
    };
    let candidate_ok = |path: &Path| -> bool {
        fs::metadata(path)
            .is_ok_and(|m| m.is_file() && (m.mode() & 0o111 != 0) && (m.mode() & 0o002 == 0))
    };
    for dir in [
        "/usr/bin",
        "/bin",
        "/run/current-system/sw/bin",
        "/run/current-system/profile/bin",
    ] {
        let cand = Path::new(dir).join(name);
        if candidate_ok(&cand) {
            return Some(cand);
        }
    }
    if let Some(path_env) = rune_core::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_env) {
            if !trusted_dir_ok(&dir) {
                continue;
            }
            let cand = dir.join(name);
            if candidate_ok(&cand) {
                return Some(cand);
            }
        }
    }
    None
}

fn dpkg_arch() -> &'static str {
    if cfg!(target_arch = "x86_64") {
        "amd64"
    } else if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        std::env::consts::ARCH
    }
}

/// Detects whether `exe` is a writable AppImage, read-only AppImage, unpacked user install,
/// `.deb` (single or multi-arch `:amd64`/`:arm64`), `.rpm`, or an unsupported/externally-managed
/// install (`None`).
pub fn detect_install(exe: &Path, cfg: &LinuxUpdateConfig) -> Option<InstallKind> {
    if is_externally_managed(exe) {
        return None;
    }
    if let Some(raw) = rune_core::env::var("APPIMAGE").filter(|v| !v.is_empty()) {
        let path = PathBuf::from(&raw);
        if !path.is_absolute() || raw.contains('\0') || !path.is_file() {
            return None;
        }
        return match appimage::check_writable(&path) {
            Ok(parent_id) => Some(InstallKind::AppImageInPlace { path, parent_id }),
            Err(err) => {
                eprintln!(
                    "updater: AppImage {} is not writable ({err}); falling back to download link",
                    path.display()
                );
                Some(InstallKind::AppImageExternal)
            }
        };
    }
    if let Some((root, parent_id)) = unpacked::detect_unpacked(exe, cfg) {
        return Some(InstallKind::UnpackedInPlace { root, parent_id });
    }
    let packaged_exe = PathBuf::from("/usr/bin").join(&cfg.package_name);
    let canonical = exe.canonicalize().ok();
    let is_packaged = exe == packaged_exe || canonical.as_deref() == Some(packaged_exe.as_path());
    if !is_packaged {
        return None;
    }
    let pkg = &cfg.package_name;
    let arch = dpkg_arch();
    if Path::new(&format!("/var/lib/dpkg/info/{pkg}.list")).is_file()
        || Path::new(&format!("/var/lib/dpkg/info/{pkg}:{arch}.list")).is_file()
    {
        return Some(InstallKind::Deb);
    }
    if let Some(rpm_bin) = resolve_trusted_binary("rpm") {
        let rpm = Command::new(rpm_bin)
            .args(["-q", "--quiet", pkg])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if rpm.is_ok_and(|s| s.success()) {
            return Some(InstallKind::Rpm);
        }
    }
    None
}

/// Opens an external download URL strictly after [`UpdateHooks::preflight_external_url`] accepts
/// it, trying `xdg-open` with a `gio open` fallback (or delegating to `hooks.open_external_url`
/// if the host overrides it).
pub fn open_external_url_system(trimmed: &str) -> Result<(), String> {
    if let Some(opener) = resolve_trusted_binary("xdg-open") {
        let status = Command::new(opener)
            .arg(trimmed)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if let Ok(s) = status
            && s.success()
        {
            return Ok(());
        }
    }
    if let Some(gio) = resolve_trusted_binary("gio") {
        let status = Command::new(gio)
            .args(["open", trimmed])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        return match status {
            Ok(s) if s.success() => Ok(()),
            Ok(s) => Err(format!("Could not open the download (gio open {s})")),
            Err(e) => Err(format!("Could not open the download: {e}")),
        };
    }
    Err("Could not open the download: neither xdg-open nor gio found".to_owned())
}

/// Dispatches an external download URL through [`crate::platform::open_external_with_hooks`],
/// invoking `os_opener` only when `hooks.open_external_url` returns
/// `Ok(ExternalOpen::UseSystemDefault)`.
pub fn open_external_url_with(
    url: &str,
    hooks: &dyn UpdateHooks,
    os_opener: impl FnOnce(&str) -> Result<(), String>,
) -> Result<(), String> {
    crate::platform::open_external_with_hooks(url, hooks, os_opener)
}

pub fn open_external_url(url: &str, hooks: &dyn UpdateHooks) -> Result<(), String> {
    open_external_url_with(url, hooks, open_external_url_system)
}
/// Linux-specific updater configuration built cleanly from [`UpdaterConfig`] (zero hardcoded app
/// slugs or app-specific compile-time `option_env!` reads).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinuxUpdateConfig {
    pub updater: UpdaterConfig,
    pub package_name: String,
    pub wm_class: String,
    pub url_scheme: String,
    pub stage_root_prefix: String,
    pub legacy_stage_root_prefixes: Vec<String>,
    pub version_banner_prefix: String,
    pub managed_desktop_marker: String,
    pub legacy_desktop_markers: Vec<String>,
    pub desktop_prefix_key: String,
    pub legacy_desktop_prefix_keys: Vec<String>,
    pub user_data_sentinels: Vec<String>,
    pub forbidden_data_dirs: Vec<String>,
    pub prewarm_data_files: Vec<String>,
    pub extra_share_files: Vec<String>,
    pub appimage_inner_bin: Option<String>,
    pub legacy_stage_warm_env: Option<String>,
    pub allow_local_channel: bool,
    pub build_channel_name: Option<String>,
    pub legacy_channel_aliases: Vec<(String, String)>,
    pub legacy_xdg_data_app_dir: Option<String>,
    pub deb_in_app: bool,
}

pub(super) fn derive_legacy_stage_warm_env(legacy_env_prefix: Option<&str>) -> Option<String> {
    let trimmed = legacy_env_prefix?.trim().trim_end_matches('_');
    if trimmed.is_empty() {
        return None;
    }
    let base = trimmed.strip_suffix("_UPDATE").unwrap_or(trimmed);
    if base.is_empty() {
        return None;
    }
    Some(format!("{base}_STAGE_WARM"))
}

impl LinuxUpdateConfig {
    /// Derives safe app-agnostic Linux updater defaults from [`UpdaterConfig`].
    /// Host applications opt into any legacy markers, stage-root prefixes, or data sentinels
    /// explicitly via the builder methods below (zero hardcoded app slugs).
    pub fn from_updater(config: &UpdaterConfig) -> Self {
        let sentinels = vec![
            "storage".to_owned(),
            format!("{}.sqlite", config.app_slug),
            format!("{}.db", config.app_slug),
        ];
        Self {
            updater: config.clone(),
            package_name: config.app_slug.clone(),
            wm_class: config.bundle_id.clone(),
            url_scheme: config.app_slug.clone(),
            stage_root_prefix: config.app_slug.clone(),
            legacy_stage_root_prefixes: Vec::new(),
            version_banner_prefix: config.app_slug.clone(),
            managed_desktop_marker: "X-Rune-Managed=true".to_owned(),
            legacy_desktop_markers: Vec::new(),
            desktop_prefix_key: "X-Rune-Prefix".to_owned(),
            legacy_desktop_prefix_keys: Vec::new(),
            user_data_sentinels: sentinels,
            forbidden_data_dirs: Vec::new(),
            prewarm_data_files: Vec::new(),
            extra_share_files: Vec::new(),
            appimage_inner_bin: Some(config.app_slug.clone()),
            legacy_stage_warm_env: None,
            allow_local_channel: false,
            build_channel_name: None,
            legacy_channel_aliases: Vec::new(),
            legacy_xdg_data_app_dir: None,
            deb_in_app: true,
        }
    }

    /// Returns the explicit `legacy_stage_warm_env` or auto-derives `<BASE>_STAGE_WARM` from
    /// `updater.legacy_env_prefix` (for example `ACME_UPDATE` -> `ACME_STAGE_WARM`).
    pub fn effective_legacy_stage_warm_env(&self) -> Option<String> {
        self.legacy_stage_warm_env
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| derive_legacy_stage_warm_env(self.updater.legacy_env_prefix.as_deref()))
    }

    pub fn with_forbidden_data_dirs(mut self, dirs: Vec<String>) -> Self {
        self.forbidden_data_dirs = dirs;
        self
    }

    pub fn with_forbidden_data_dir(mut self, dir: impl Into<String>) -> Self {
        let d = dir.into();
        if !d.is_empty() && !self.forbidden_data_dirs.contains(&d) {
            self.forbidden_data_dirs.push(d);
        }
        self
    }

    pub fn with_allow_local_channel(mut self, allow: bool) -> Self {
        self.allow_local_channel = allow;
        self
    }

    pub fn with_legacy_desktop_prefix_key(mut self, key: impl Into<String>) -> Self {
        let k = key.into();
        if !k.is_empty() && !self.legacy_desktop_prefix_keys.contains(&k) {
            self.legacy_desktop_prefix_keys.push(k);
        }
        self
    }

    pub fn with_legacy_stage_warm_env(mut self, env_key: impl Into<String>) -> Self {
        let k = env_key.into();
        if !k.is_empty() {
            self.legacy_stage_warm_env = Some(k);
        }
        self
    }

    pub fn with_user_data_sentinel(mut self, sentinel: impl Into<String>) -> Self {
        let s = sentinel.into();
        if !s.is_empty() && !self.user_data_sentinels.contains(&s) {
            self.user_data_sentinels.push(s);
        }
        self
    }

    pub fn with_package_name(mut self, name: impl Into<String>) -> Self {
        self.package_name = name.into();
        self
    }

    pub fn with_wm_class(mut self, wm_class: impl Into<String>) -> Self {
        self.wm_class = wm_class.into();
        self
    }

    pub fn with_url_scheme(mut self, scheme: impl Into<String>) -> Self {
        self.url_scheme = scheme.into();
        self
    }

    pub fn with_stage_root_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.stage_root_prefix = prefix.into();
        self
    }

    pub fn with_legacy_stage_root_prefix(mut self, prefix: impl Into<String>) -> Self {
        let p = prefix.into();
        if !p.is_empty() && !self.legacy_stage_root_prefixes.contains(&p) {
            self.legacy_stage_root_prefixes.push(p);
        }
        self
    }

    pub fn with_version_banner_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.version_banner_prefix = prefix.into();
        self
    }

    pub fn with_managed_desktop_marker(mut self, marker: impl Into<String>) -> Self {
        self.managed_desktop_marker = marker.into();
        self
    }

    pub fn with_legacy_desktop_marker(mut self, marker: impl Into<String>) -> Self {
        let m = marker.into();
        if !m.is_empty() && !self.legacy_desktop_markers.contains(&m) {
            self.legacy_desktop_markers.push(m);
        }
        self
    }

    pub fn with_prewarm_data_files(mut self, files: Vec<String>) -> Self {
        self.prewarm_data_files = files;
        self
    }

    pub fn with_appimage_inner_bin(mut self, inner: Option<String>) -> Self {
        self.appimage_inner_bin = inner;
        self
    }

    pub fn with_build_channel_name(mut self, name: impl Into<String>) -> Self {
        let s = name.into();
        let trimmed = s.trim();
        self.build_channel_name = (!trimmed.is_empty()).then(|| trimmed.to_owned());
        self
    }

    pub fn with_legacy_channel_alias(
        mut self,
        from: impl Into<String>,
        to: impl Into<String>,
    ) -> Self {
        let (f, t) = (from.into(), to.into());
        if !f.is_empty() && !t.is_empty() {
            self.legacy_channel_aliases.push((f, t));
        }
        self
    }

    pub fn with_legacy_channel_aliases(mut self, aliases: Vec<(String, String)>) -> Self {
        self.legacy_channel_aliases = aliases;
        self
    }

    pub fn with_legacy_xdg_data_app_dir(mut self, dir: impl Into<String>) -> Self {
        let s = dir.into();
        let trimmed = s.trim();
        self.legacy_xdg_data_app_dir = (!trimmed.is_empty()).then(|| trimmed.to_owned());
        self
    }

    /// Effective build channel name for `install.json` ownership checks (defaults to
    /// `self.updater.build_channel.as_str()`).
    pub fn effective_build_channel(&self) -> &str {
        self.build_channel_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.updater.build_channel.as_str())
    }

    /// Normalizes a receipt or build channel name via `legacy_channel_aliases`.
    pub fn normalize_channel<'a>(&'a self, raw: &'a str) -> &'a str {
        let trimmed = raw.trim();
        for (from, to) in &self.legacy_channel_aliases {
            if !from.is_empty() && !to.is_empty() && from.eq_ignore_ascii_case(trimmed) {
                return to.as_str();
            }
        }
        trimmed
    }

    /// Returns `true` when a receipt's normalized `channel` matches this build's channel.
    pub fn receipt_matches_channel(&self, receipt_channel: &str) -> bool {
        let rec = self.normalize_channel(receipt_channel);
        if rec.eq_ignore_ascii_case(self.normalize_channel(self.effective_build_channel())) {
            return true;
        }
        self.allow_local_channel
            && self.build_channel_name.is_none()
            && self.updater.build_channel == crate::model::BuildChannel::Local
            && rec.eq_ignore_ascii_case(self.normalize_channel(&self.updater.feed_channel))
    }
}

/// Positive GUI executable identity matcher parameterized by `LinuxUpdateConfig`:
/// strictly rejects any binary listed in `excluded_sibling_binaries`, matches `canonical_dest`
/// (exact unpacked `old_exe` or AppImage path) or explicit `gui_exe_names`, and matches
/// `package_name` / `appimage_inner_bin` **strictly inside** `/.mount_` or
/// `/appimage_extracted_` so standalone CLI binaries sharing `package_name` are never targeted.
pub fn is_positive_gui_exe(
    exe: &Path,
    canonical_dest: Option<&Path>,
    cfg: &LinuxUpdateConfig,
) -> bool {
    let raw = exe.to_string_lossy();
    let clean = raw.strip_suffix(" (deleted)").unwrap_or(raw.as_ref());
    let path = Path::new(clean);
    let Some(base) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if cfg
        .updater
        .excluded_sibling_binaries
        .iter()
        .any(|ex| ex == base)
    {
        return false;
    }
    if canonical_dest.is_some_and(|d| d == path) {
        return true;
    }
    if cfg.updater.gui_exe_names.iter().any(|g| g == base) {
        return true;
    }
    let in_appimage_mount = clean.contains("/.mount_") || clean.contains("/appimage_extracted_");
    if in_appimage_mount {
        if base == cfg.package_name && clean.ends_with(&format!("/usr/bin/{}", cfg.package_name)) {
            return true;
        }
        if let Some(ref inner) = cfg.appimage_inner_bin
            && base == inner
            && clean.ends_with(&format!("/usr/bin/{inner}"))
        {
            return true;
        }
    }
    false
}

/// Parses `(pgrp, session)` from `/proc/<pid>/stat` (fields 5 and 6 after `(comm)`) without
/// calling `getsid`/`getpgid` (safe even for kernel threads or foreign namespaces with 0).
fn proc_in_session_or_pgrp(proc_dir: &Path, target_id: u32) -> bool {
    let Ok(bytes) = read_bounded(&proc_dir.join("stat"), 4096) else {
        return false;
    };
    let text = String::from_utf8_lossy(&bytes);
    let Some((_, after_comm)) = text.rsplit_once(')') else {
        return false;
    };
    let mut fields = after_comm.split_whitespace();
    let _state = fields.next();
    let _ppid = fields.next();
    let pgrp = fields.next().and_then(|s| s.parse::<u32>().ok());
    let session = fields.next().and_then(|s| s.parse::<u32>().ok());
    pgrp == Some(target_id) || session == Some(target_id)
}

fn read_bounded(path: &Path, cap: usize) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;
    let f = fs::File::open(path)?;
    let mut out = Vec::new();
    f.take(cap as u64).read_to_end(&mut out)?;
    Ok(out)
}

/// Sweeps any stale same-UID desktop GUI siblings: for AppImage installs, matches
/// `APPIMAGE=<dest>` in `/proc/<pid>/environ` plus positive GUI exe identity; for unpacked
/// installs, matches `/proc/<pid>/exe` pointing to the displaced old binary (`unpacked_old_exe`),
/// strictly preserving `excluded_sibling_binaries`, user terminals, and `--apply-update`.
pub fn sweep_stale_siblings(
    old_pid: u32,
    child_pid: u32,
    dest: &Path,
    unpacked_old_exe: Option<&Path>,
    cfg: &LinuxUpdateConfig,
) -> usize {
    use std::os::unix::ffi::OsStrExt as _;
    use std::time::Duration;

    let Ok(entries) = fs::read_dir("/proc") else {
        return 0;
    };
    let self_pid = std::process::id();
    let uid = dirfd::effective_uid();
    let canonical_dest = dest.canonicalize().ok();
    let canonical_old = unpacked_old_exe.and_then(|p| p.canonicalize().ok());
    let mut needle = Vec::with_capacity(9 + dest.as_os_str().as_bytes().len());
    needle.extend_from_slice(b"APPIMAGE=");
    needle.extend_from_slice(dest.as_os_str().as_bytes());

    let mut targets: Vec<libc::pid_t> = Vec::new();
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if pid == 0 || pid == self_pid || pid == old_pid || pid == child_pid {
            continue;
        }
        let Ok(rpid) = libc::pid_t::try_from(pid) else {
            continue;
        };
        let proc_dir = entry.path();
        if fs::metadata(&proc_dir).map_or(true, |m| m.uid() != uid) {
            continue;
        }
        let Ok(exe) = fs::read_link(proc_dir.join("exe")) else {
            continue;
        };
        if child_pid != 0 && proc_in_session_or_pgrp(&proc_dir, child_pid) {
            continue;
        }
        if let Some(old_exe) = unpacked_old_exe {
            let raw = exe.to_string_lossy();
            let clean = Path::new(raw.strip_suffix(" (deleted)").unwrap_or(raw.as_ref()));
            let matched_dest = if clean == old_exe {
                Some(old_exe)
            } else if canonical_old.as_deref() == Some(clean) {
                canonical_old.as_deref()
            } else {
                None
            };
            if matched_dest.is_none() || !is_positive_gui_exe(&exe, matched_dest, cfg) {
                continue;
            }
        } else {
            if !is_positive_gui_exe(&exe, canonical_dest.as_deref(), cfg) {
                continue;
            }
            let Ok(env_bytes) = read_bounded(&proc_dir.join("environ"), 64 * 1024) else {
                continue;
            };
            if !env_bytes
                .split(|&b| b == 0)
                .any(|kv| kv == needle.as_slice())
            {
                continue;
            }
        }
        if let Ok(cmd_bytes) = read_bounded(&proc_dir.join("cmdline"), 8 * 1024) {
            let mut parts = cmd_bytes.split(|&b| b == 0);
            let argv0 = parts.next().unwrap_or_default();
            let excluded_argv0 = cfg
                .updater
                .excluded_sibling_binaries
                .iter()
                .any(|ex| argv0.ends_with(ex.as_bytes()));
            if excluded_argv0 || parts.any(|a| a == b"--apply-update") {
                continue;
            }
        }
        targets.push(rpid);
    }

    if targets.is_empty() {
        return 0;
    }
    for &rpid in &targets {
        crate::tx::sys::kill_sigterm(rpid);
    }
    let deadline = rune_core::time::now() + Duration::from_millis(200);
    while rune_core::time::now() < deadline {
        if targets.iter().all(|&rpid| crate::tx::sys::pid_is_gone(rpid)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    targets.len()
}

pub(super) fn default_updates_dir(cfg: &UpdaterConfig) -> Option<PathBuf> {
    if let Some(ref dir) = cfg.updates_dir {
        return Some(dir.clone());
    }
    if let Some(cache) = rune_core::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(cache).join(&cfg.app_slug).join("updates"));
    }
    rune_core::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(|h| {
            PathBuf::from(h)
                .join(".cache")
                .join(&cfg.app_slug)
                .join("updates")
        })
}

pub(super) fn linux_target_prefix() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "linux-arm64"
    } else {
        "linux-x64"
    }
}

pub(super) fn legacy_linux_target_prefix() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "linux-aarch64"
    } else {
        "linux-x86_64"
    }
}

pub(super) fn current_target_platform(kind: &InstallKind) -> crate::model::TargetPlatform {
    let pkg = match kind {
        InstallKind::UnpackedInPlace { .. } => crate::model::LinuxPkgKind::Unpacked,
        InstallKind::AppImageInPlace { .. } | InstallKind::AppImageExternal => {
            crate::model::LinuxPkgKind::AppImage
        }
        InstallKind::Deb => crate::model::LinuxPkgKind::Deb,
        InstallKind::Rpm => crate::model::LinuxPkgKind::Rpm,
    };
    crate::model::TargetPlatform {
        os: crate::model::TargetOs::Linux,
        arch: crate::model::TargetArch::current().unwrap_or(crate::model::TargetArch::X86_64),
        install: crate::model::InstallKind::Linux(pkg),
    }
}

pub(super) fn startup_housekeeping(
    kind: &InstallKind,
    updates: &Path,
    cfg: &LinuxUpdateConfig,
    store: &dyn crate::store::UpdateStore,
) {
    use super::receipt;
    receipt::sweep_old_stages(updates, updates);
    let uid = dirfd::effective_uid();
    let root_names = receipt::accepted_target_volume_root_names(
        &cfg.stage_root_prefix,
        &cfg.legacy_stage_root_prefixes,
        uid,
    );
    match kind {
        InstallKind::AppImageInPlace { path, parent_id } => {
            if let Some(parent) = path.parent() {
                for root_name in &root_names {
                    receipt::sweep_old_stages(&parent.join(root_name), updates);
                }
            }
            receipt::sweep_swap_leftovers(path, *parent_id);
            receipt::sync_installed_receipt(updates, path, &cfg.updater.current_version, store);
        }
        InstallKind::UnpackedInPlace { root, parent_id } => {
            if let Some(parent) = root.parent() {
                for root_name in &root_names {
                    receipt::sweep_old_stages(&parent.join(root_name), updates);
                }
            }
            receipt::sweep_swap_leftovers(root, *parent_id);
            let installed_bin = root.join("bin").join(&cfg.package_name);
            receipt::sync_installed_receipt(
                updates,
                &installed_bin,
                &cfg.updater.current_version,
                store,
            );
        }
        InstallKind::Deb => super::deb::startup_housekeeping(updates, cfg, store),
        InstallKind::AppImageExternal | InstallKind::Rpm => {}
    }
}

/// Constructs the default Linux [`Platform`] backend for [`crate::platform::make_platform`].
///
/// Requires a configured feed/transport via [`crate::platform::make_platform_with`],
/// [`crate::platform::PlatformBuilder`], [`super::Linux::new`], or [`super::Linux::with_engine`];
/// returns `None` when called without a feed.
pub fn platform(
    _exe: &Path,
    _config: &UpdaterConfig,
) -> Option<std::sync::Arc<dyn crate::platform::Platform>> {
    None
}

pub(crate) fn platform_with(
    exe: &Path,
    config: UpdaterConfig,
    linux_cfg: Option<LinuxUpdateConfig>,
    feed: Arc<dyn crate::feed::Feed>,
    transport: Arc<dyn crate::transport::Transport>,
    store: Option<Arc<dyn crate::store::UpdateStore>>,
    hooks: Option<Arc<dyn crate::hooks::UpdateHooks>>,
) -> Option<Arc<dyn crate::platform::Platform>> {
    let mut linux_cfg = linux_cfg.unwrap_or_else(|| LinuxUpdateConfig::from_updater(&config));
    linux_cfg.updater = config;
    // Short-circuit before constructing the default `FileUpdateStore` and `UpdateEngine`
    // (mirrors `Linux::with_engine`).
    if linux_cfg.updater.build_channel == crate::model::BuildChannel::Local
        && !linux_cfg.allow_local_channel
    {
        return None;
    }
    let _ = detect_install(exe, &linux_cfg)?;
    let updates = default_updates_dir(&linux_cfg.updater)?;
    let store: Arc<dyn crate::store::UpdateStore> = store.unwrap_or_else(|| {
        Arc::new(crate::store::FileUpdateStore::new(
            updates.join("store.json"),
        ))
    });
    let hooks: Arc<dyn crate::hooks::UpdateHooks> =
        hooks.unwrap_or_else(|| Arc::new(crate::hooks::DefaultHooks));
    let engine = Arc::new(crate::engine::UpdateEngine::new(
        linux_cfg.updater.clone(),
        feed,
        transport,
        store,
    ));
    let backend = super::Linux::with_engine(exe, linux_cfg, engine, hooks)?;
    Some(Arc::new(backend))
}
