//! Linux AppImage & desktop environment scrubbing, dual-prefix `RUNE_UPDATE_*` + legacy prefix
//! stripping, `--appimage-extract-and-run` launch detection, `X_OK` safe CWD escaping, and
//! `noexec` `TMPDIR` fallback for update verification and relaunch.

#![forbid(unsafe_code)]

use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, File, Permissions};
use std::io;
use std::os::fd::AsFd as _;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::Ordering;

use crate::apply::LinuxApplyArgs;
use crate::config::UpdaterConfig;

use super::LinuxUpdateConfig;
use super::dirfd::{self, VerifiedDir};
use super::receipt;

/// Environment variable carrying the staged `--apply-update` helper copy path so the supervisor
/// can hold a shared lock on it and unlink it when exiting.
pub(super) const HELPER_CLEANUP_ENV: &str = "RUNE_UPDATE_HELPER_CLEANUP";
const STAGED_HELPER_PREFIX: &str = ".apply-helper-";

/// Environment variables unconditionally stripped before invoking a staged or swapped payload.
const SCRUB_KEYS: &[&str] = &[
    "APPIMAGE",
    "APPDIR",
    "ARGV0",
    "OWD",
    "APPIMAGE_COMMAND",
    "TARGET_APPIMAGE",
    "APPIMAGE_UUID",
    "APPIMAGE_EXIT_AFTER_INSTALL",
    "DESKTOP_STARTUP_ID",
    "RUNE_INSTANCE_HANDED",
    "GIO_LAUNCHED_DESKTOP_FILE",
    "GIO_LAUNCHED_DESKTOP_FILE_PID",
    "RUNE_UPDATE_READY_FD",
    "RUNE_UPDATE_WAIT_FD",
    "RUNE_UPDATE_PREV_PID",
    "RUNE_UPDATE_WARMED",
    "RUNE_UPDATE_STDERR_PIPE",
    "RUNE_UPDATE_HELPER_CLEANUP",
    "RUNE_STAGE_WARM",
    "RUNE_UPDATE_LEGACY_PREFIX",
    "RUNE_UPDATE_GUI_EXES",
    "RUNE_UPDATE_EXCLUDED_SIBLINGS",
    "RUNE_UPDATE_PREWARM_FILES",
    "RUNE_UPDATE_STAGE_ROOT_PREFIX",
    "RUNE_UPDATE_LEGACY_STAGE_ROOTS",
    "RUNE_UPDATE_APP_NAME",
    "RUNE_UPDATE_PACKAGE_NAME",
    "RUNE_UPDATE_WM_CLASS",
    "RUNE_UPDATE_URL_SCHEME",
    "RUNE_UPDATE_MANAGED_MARKER",
    "RUNE_UPDATE_LEGACY_MARKERS",
    "RUNE_UPDATE_DESKTOP_PREFIX_KEY",
    "RUNE_UPDATE_LEGACY_PREFIX_KEYS",
    "RUNE_UPDATE_APPIMAGE_INNER_BIN",
    "OPENCODE_UPDATE_READY_FD",
    "OPENCODE_UPDATE_WAIT_FD",
    "OPENCODE_UPDATE_PREV_PID",
    "OPENCODE_UPDATE_WARMED",
    "OPENCODE_UPDATE_STDERR_PIPE",
    "OPENCODE_STAGE_WARM",
];

/// Suffixes scrubbed for any configured `legacy_env_prefix` (e.g. `OPENCODE_UPDATE`).
const HANDOFF_SUFFIXES: &[&str] = &["READY_FD", "WAIT_FD", "PREV_PID", "WARMED", "STDERR_PIPE"];

/// Colon-delimited search path variables from which `$OLD_APPDIR` segments must be stripped.
/// (`LD_PRELOAD` is handled separately because `ld.so(8)` splits it on both `:` and whitespace.)
const PATH_LIST_KEYS: &[&str] = &[
    "LD_LIBRARY_PATH",
    "PATH",
    "XDG_DATA_DIRS",
    "QT_PLUGIN_PATH",
    "GST_PLUGIN_SYSTEM_PATH",
];

/// Detects whether this process was launched in AppImage extract-and-run mode (either via
/// `APPIMAGE_EXTRACT_AND_RUN` env or CLI `--appimage-extract-and-run`, which sets `APPDIR` to
/// `.../appimage_extracted_<hash>`).
pub fn launched_extracted() -> bool {
    if rune_core::env::var_os("APPIMAGE_EXTRACT_AND_RUN")
        .is_some_and(|v| !v.is_empty() && v != "0" && v != "false")
    {
        return true;
    }
    rune_core::env::var_os("APPDIR")
        .and_then(|v| {
            PathBuf::from(v)
                .file_name()
                .map(|n| n.as_bytes().starts_with(b"appimage_extracted_"))
        })
        .unwrap_or(false)
}

fn trim_trailing_slashes(bytes: &[u8]) -> &[u8] {
    let mut end = bytes.len();
    while end > 1 && bytes[end - 1] == b'/' {
        end -= 1;
    }
    &bytes[..end]
}

pub(super) fn path_is_inside(candidate: &Path, root: &Path) -> bool {
    let cand = trim_trailing_slashes(candidate.as_os_str().as_bytes());
    let base = trim_trailing_slashes(root.as_os_str().as_bytes());
    if base.is_empty() {
        return false;
    }
    if cand == base {
        return true;
    }
    cand.len() > base.len() && cand.starts_with(base) && cand[base.len()] == b'/'
}

/// Strips any colon-delimited segment pointing inside `old_appdir`. Returns `None` when no
/// segments remain (so `LD_LIBRARY_PATH` is removed rather than set to `""`).
fn strip_appdir_segments(val: &OsStr, old_appdir: &Path) -> Option<OsString> {
    let raw = val.as_bytes();
    let mut kept: Vec<&[u8]> = Vec::new();
    for seg in raw.split(|&b| b == b':') {
        if seg.is_empty() {
            continue;
        }
        if path_is_inside(Path::new(OsStr::from_bytes(seg)), old_appdir) {
            continue;
        }
        kept.push(seg);
    }
    if kept.is_empty() {
        return None;
    }
    let total_len: usize =
        kept.iter().map(|s| s.len()).sum::<usize>() + kept.len().saturating_sub(1);
    let mut out = Vec::with_capacity(total_len);
    for (i, seg) in kept.iter().enumerate() {
        if i > 0 {
            out.push(b':');
        }
        out.extend_from_slice(seg);
    }
    Some(OsString::from(OsStr::from_bytes(&out)))
}

/// Strips `$OLD_APPDIR` entries from `LD_PRELOAD`, splitting on both `:` and ASCII whitespace
/// (`ld.so(8)` treats spaces/tabs as delimiters in `LD_PRELOAD`). Returns `None` when empty.
fn strip_appdir_ld_preload(val: &OsStr, old_appdir: &Path) -> Option<OsString> {
    let raw = val.as_bytes();
    let mut kept: Vec<&[u8]> = Vec::new();
    for seg in raw.split(|&b| b == b':' || b.is_ascii_whitespace()) {
        if seg.is_empty() {
            continue;
        }
        if path_is_inside(Path::new(OsStr::from_bytes(seg)), old_appdir) {
            continue;
        }
        kept.push(seg);
    }
    if kept.is_empty() {
        return None;
    }
    let total_len: usize =
        kept.iter().map(|s| s.len()).sum::<usize>() + kept.len().saturating_sub(1);
    let mut out = Vec::with_capacity(total_len);
    for (i, seg) in kept.iter().enumerate() {
        if i > 0 {
            out.push(b':');
        }
        out.extend_from_slice(seg);
    }
    Some(OsString::from(OsStr::from_bytes(&out)))
}

/// Computes a safe working directory outside `old_appdir` requiring `X_OK` (searchable): keeps
/// `current_dir` when outside `old_appdir`, otherwise falls back to `OWD` -> `$HOME` ->
/// `fallback_dir` -> `/`.
pub fn safe_cwd(
    old_appdir: Option<&Path>,
    owd: Option<&Path>,
    fallback_dir: Option<&Path>,
) -> PathBuf {
    let usable = |p: &Path| {
        p.is_dir()
            && crate::tx::sys::access_exec_ok(p)
            && !old_appdir.is_some_and(|ad| path_is_inside(p, ad))
    };
    if let Ok(cwd) = std::env::current_dir()
        && usable(&cwd)
    {
        return cwd;
    }
    if let Some(owd) = owd
        && usable(owd)
    {
        return owd.to_path_buf();
    }
    if let Some(home) = rune_core::env::var_os("HOME").map(PathBuf::from)
        && usable(&home)
    {
        return home;
    }
    if let Some(fb) = fallback_dir
        && usable(fb)
    {
        return fb.to_path_buf();
    }
    PathBuf::from("/")
}

fn matches_legacy_scrub(key: &str, legacy_prefix: Option<&str>) -> bool {
    let Some(prefix) = legacy_prefix
        .map(|p| p.trim_end_matches('_'))
        .filter(|p| !p.is_empty())
    else {
        return false;
    };
    if super::detect::derive_legacy_stage_warm_env(Some(prefix)).as_deref() == Some(key) {
        return true;
    }
    let Some(rest) = key.strip_prefix(prefix).and_then(|s| s.strip_prefix('_')) else {
        return false;
    };
    HANDOFF_SUFFIXES.contains(&rest)
}

/// Produces a completely scrubbed environment vector from `base_env`, preserving
/// `XDG_ACTIVATION_TOKEN` (if present), setting `APPIMAGELAUNCHER_DISABLE=1`, unsetting all
/// stale AppImage/desktop launcher keys and dual-prefix update handoff keys, and stripping
/// `$OLD_APPDIR` segments from loader paths (`LD_PRELOAD` split on both `:` and ASCII whitespace).
pub fn scrub_appimage_env_vars(
    base_env: &[(OsString, OsString)],
    old_appdir: Option<&Path>,
    legacy_env_prefix: Option<&str>,
) -> Vec<(OsString, OsString)> {
    let mut out = Vec::with_capacity(base_env.len() + 2);
    let mut has_ail_disable = false;
    for (k, v) in base_env {
        let key_str = k.to_str();
        if let Some(ks) = key_str {
            if SCRUB_KEYS.contains(&ks) || matches_legacy_scrub(ks, legacy_env_prefix) {
                continue;
            }
            if ks == "APPIMAGELAUNCHER_DISABLE" {
                has_ail_disable = true;
                out.push((k.clone(), OsString::from("1")));
                continue;
            }
            if ks == "LD_PRELOAD"
                && let Some(ad) = old_appdir
            {
                if let Some(cleaned) = strip_appdir_ld_preload(v, ad) {
                    out.push((k.clone(), cleaned));
                }
                continue;
            }
            if PATH_LIST_KEYS.contains(&ks)
                && let Some(ad) = old_appdir
            {
                if let Some(cleaned) = strip_appdir_segments(v, ad) {
                    out.push((k.clone(), cleaned));
                }
                continue;
            }
        }
        out.push((k.clone(), v.clone()));
    }
    if !has_ail_disable {
        out.push((
            OsString::from("APPIMAGELAUNCHER_DISABLE"),
            OsString::from("1"),
        ));
    }
    out
}

/// Applies the full AppImage & desktop environment scrub onto `cmd` (`env_clear` + scrubbed env).
pub fn apply_scrubbed_env(
    cmd: &mut Command,
    old_appdir: Option<&Path>,
    legacy_env_prefix: Option<&str>,
) {
    let base: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    let scrubbed = scrub_appimage_env_vars(&base, old_appdir, legacy_env_prefix);
    cmd.env_clear();
    for (k, v) in scrubbed {
        cmd.env(k, v);
    }
}

fn dir_is_writable_and_exec(dir: &Path) -> bool {
    if !dir.is_dir() || dirfd::path_is_noexec(dir) {
        return false;
    }
    let probe = dir.join(format!(".rune-exec-probe-{}", std::process::id()));
    if fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .is_ok()
    {
        fs::remove_file(&probe).ok();
        true
    } else {
        false
    }
}

/// Ensures a private `0700` executable temporary directory for `APPIMAGE_EXTRACT_AND_RUN=1` when
/// the default `TMPDIR` / `/tmp` is mounted `noexec` or unwritable. Returns `None` when the
/// current `TMPDIR` (or `/tmp`) is already writable and executable.
pub fn pick_exec_tmpdir(preferred_exec_parent: &Path) -> Option<PathBuf> {
    let current = rune_core::env::var_os("TMPDIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    if dir_is_writable_and_exec(&current) {
        return None;
    }
    let fallback = preferred_exec_parent.join("extract-tmp");
    let uid = dirfd::effective_uid();
    if fs::symlink_metadata(&fallback).is_err() {
        let mut b = DirBuilder::new();
        b.mode(0o700);
        b.create(&fallback).ok()?;
    }
    let meta = fs::symlink_metadata(&fallback).ok()?;
    if meta.file_type().is_symlink() || !meta.is_dir() || meta.uid() != uid {
        return None;
    }
    fs::set_permissions(&fallback, Permissions::from_mode(0o700)).ok()?;
    dir_is_writable_and_exec(&fallback).then_some(fallback)
}
impl super::LinuxUpdateConfig {
    /// Passes `v2` supervisor metadata to `--apply-update` via `RUNE_UPDATE_*` env vars so the
    /// frozen `v1` CLI argv before `--` needs zero new flags (`R-02`).
    pub(crate) fn apply_supervisor_env(&self, cmd: &mut Command) {
        if let Some(ref legacy) = self.updater.legacy_env_prefix {
            cmd.env("RUNE_UPDATE_LEGACY_PREFIX", legacy);
        }
        if !self.updater.gui_exe_names.is_empty() {
            cmd.env("RUNE_UPDATE_GUI_EXES", self.updater.gui_exe_names.join(":"));
        }
        if !self.updater.excluded_sibling_binaries.is_empty() {
            cmd.env(
                "RUNE_UPDATE_EXCLUDED_SIBLINGS",
                self.updater.excluded_sibling_binaries.join(":"),
            );
        }
        if !self.prewarm_data_files.is_empty() {
            cmd.env(
                "RUNE_UPDATE_PREWARM_FILES",
                self.prewarm_data_files.join(":"),
            );
        }
        cmd.env("RUNE_UPDATE_STAGE_ROOT_PREFIX", &self.stage_root_prefix)
            .env("RUNE_UPDATE_APP_NAME", &self.updater.app_name)
            .env("RUNE_UPDATE_PACKAGE_NAME", &self.package_name)
            .env("RUNE_UPDATE_WM_CLASS", &self.wm_class)
            .env("RUNE_UPDATE_URL_SCHEME", &self.url_scheme)
            .env("RUNE_UPDATE_MANAGED_MARKER", &self.managed_desktop_marker)
            .env("RUNE_UPDATE_DESKTOP_PREFIX_KEY", &self.desktop_prefix_key);
        if !self.legacy_stage_root_prefixes.is_empty() {
            cmd.env(
                "RUNE_UPDATE_LEGACY_STAGE_ROOTS",
                self.legacy_stage_root_prefixes.join(":"),
            );
        }
        if !self.legacy_desktop_markers.is_empty() {
            cmd.env(
                "RUNE_UPDATE_LEGACY_MARKERS",
                self.legacy_desktop_markers.join("\x1f"),
            );
        }
        if !self.legacy_desktop_prefix_keys.is_empty() {
            cmd.env(
                "RUNE_UPDATE_LEGACY_PREFIX_KEYS",
                self.legacy_desktop_prefix_keys.join(":"),
            );
        }
        if let Some(ref inner) = self.appimage_inner_bin {
            cmd.env("RUNE_UPDATE_APPIMAGE_INNER_BIN", inner);
        }
    }

    /// Applies any explicitly set `RUNE_UPDATE_*` environment overrides onto `self` while
    /// preserving compiled-in host configuration for unset variables (so `v1 -> v2` handoffs
    /// inherit 100% of host settings and `v2 -> v2` honors explicit env overrides).
    pub fn merge_supervisor_env(&mut self, fallback_bin_name: &str) {
        self.merge_supervisor_env_with(fallback_bin_name, rune_core::env::var);
    }

    /// Same as [`Self::merge_supervisor_env`] using an injected environment lookup closure.
    pub fn merge_supervisor_env_with(
        &mut self,
        fallback_bin_name: &str,
        get_env: impl Fn(&str) -> Option<String>,
    ) {
        if let Some(app_name) = get_env("RUNE_UPDATE_APP_NAME").filter(|s| !s.is_empty()) {
            self.updater.app_name = app_name;
        }
        if let Some(legacy) = get_env("RUNE_UPDATE_LEGACY_PREFIX").filter(|s| !s.is_empty()) {
            self.updater.legacy_env_prefix = Some(legacy);
        }
        if let Some(raw) = get_env("RUNE_UPDATE_GUI_EXES") {
            self.updater.gui_exe_names = split_colon(&raw);
        }
        if let Some(raw) = get_env("RUNE_UPDATE_EXCLUDED_SIBLINGS") {
            self.updater.excluded_sibling_binaries = split_colon(&raw);
        }
        if let Some(pkg) = get_env("RUNE_UPDATE_PACKAGE_NAME").filter(|s| !s.is_empty()) {
            self.package_name = pkg;
        } else if self.package_name.is_empty() && !fallback_bin_name.is_empty() {
            self.package_name = fallback_bin_name.to_owned();
        }
        if let Some(wm) = get_env("RUNE_UPDATE_WM_CLASS").filter(|s| !s.is_empty()) {
            self.wm_class = wm;
        }
        if let Some(scheme) = get_env("RUNE_UPDATE_URL_SCHEME").filter(|s| !s.is_empty()) {
            self.url_scheme = scheme;
        }
        if let Some(p) = get_env("RUNE_UPDATE_STAGE_ROOT_PREFIX").filter(|s| !s.is_empty()) {
            self.stage_root_prefix = p;
        }
        if let Some(raw) = get_env("RUNE_UPDATE_LEGACY_STAGE_ROOTS") {
            self.legacy_stage_root_prefixes = split_colon(&raw);
        }
        if let Some(m) = get_env("RUNE_UPDATE_MANAGED_MARKER").filter(|s| !s.is_empty()) {
            self.managed_desktop_marker = m;
        }
        if let Some(raw) = get_env("RUNE_UPDATE_LEGACY_MARKERS") {
            self.legacy_desktop_markers = raw
                .split('\x1f')
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
        }
        if let Some(k) = get_env("RUNE_UPDATE_DESKTOP_PREFIX_KEY").filter(|s| !s.is_empty()) {
            self.desktop_prefix_key = k;
        }
        if let Some(raw) = get_env("RUNE_UPDATE_LEGACY_PREFIX_KEYS") {
            self.legacy_desktop_prefix_keys = split_colon(&raw);
        }
        if let Some(raw) = get_env("RUNE_UPDATE_PREWARM_FILES") {
            self.prewarm_data_files = split_colon(&raw);
        }
        if let Some(inner) = get_env("RUNE_UPDATE_APPIMAGE_INNER_BIN").filter(|s| !s.is_empty()) {
            self.appimage_inner_bin = Some(inner);
        }
    }

    /// Reconstructs supervisor metadata from `RUNE_UPDATE_*` env vars (falling back cleanly when
    /// invoked by a `v1` parent that set none of them).
    pub(crate) fn from_supervisor_env(fallback_bin_name: &str) -> Self {
        let app_name = rune_core::env::var("RUNE_UPDATE_APP_NAME")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if fallback_bin_name.is_empty() {
                    "rune-app".to_owned()
                } else {
                    fallback_bin_name.to_owned()
                }
            });
        let updater = UpdaterConfig::new(app_name, "0.0.0");
        let mut cfg = Self::from_updater(&updater);
        if !fallback_bin_name.is_empty() {
            cfg.package_name = fallback_bin_name.to_owned();
        }
        cfg.merge_supervisor_env(fallback_bin_name);
        cfg
    }
}

fn split_colon(raw: &str) -> Vec<String> {
    raw.split(':')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

pub(super) struct UnconfiguredFeed;

impl crate::feed::Feed for UnconfiguredFeed {
    fn id(&self) -> &str {
        "unconfigured"
    }
    fn check(
        &self,
        _ctx: &crate::feed::CheckCtx<'_>,
    ) -> Result<crate::feed::FeedOutcome, crate::model::UpdateError> {
        Err(crate::model::UpdateError::unsupported(
            "no feed/transport configured; construct Linux via Linux::new(...)",
        ))
    }
}

pub(super) struct UnconfiguredTransport;

impl crate::transport::Transport for UnconfiguredTransport {
    fn get(
        &self,
        _req: &crate::transport::HttpRequest,
    ) -> Result<crate::transport::HttpResponse, crate::transport::TransportError> {
        Err(crate::transport::TransportError::Policy(
            "no HTTP transport configured for default Linux platform".into(),
        ))
    }
}

pub(super) fn prepare_stage_root(
    updates: &std::path::Path,
    cfg: &super::LinuxUpdateConfig,
    dest: &std::path::Path,
    expected_parent: (u64, u64),
    is_unpacked: bool,
    uid: u32,
) -> Result<std::path::PathBuf, String> {
    let check = if is_unpacked {
        super::unpacked::check_writable(dest, cfg)
    } else {
        super::appimage::check_writable(dest)
    };
    match check {
        Ok(id) if id == expected_parent => {}
        Ok(_) => return Err("target parent directory changed since launch".into()),
        Err(e) => return Err(e),
    }
    let dest_parent = dest
        .parent()
        .ok_or_else(|| "install target has no parent directory".to_owned())?;
    super::receipt::choose_stage_root(updates, dest_parent, expected_parent, uid, cfg)
}

/// Returns `true` when `helper_exe` (or its `readlink` or canonical target, with any trailing
/// `" (deleted)"` procfs suffix stripped) resides inside `appdir`.
pub fn exe_is_inside_appdir(helper_exe: &Path, appdir: Option<&Path>) -> bool {
    let Some(appdir) = appdir.filter(|p| !p.as_os_str().is_empty()) else {
        return false;
    };
    let appdir_canon = appdir.canonicalize().ok();
    let inside = |p: &Path| {
        path_is_inside(p, appdir)
            || appdir_canon
                .as_deref()
                .is_some_and(|ac| path_is_inside(p, ac))
    };
    if inside(helper_exe) {
        return true;
    }
    if let Ok(link) = fs::read_link(helper_exe) {
        let raw = link.as_os_str().as_bytes();
        let trimmed = raw.strip_suffix(b" (deleted)").unwrap_or(raw);
        if inside(Path::new(OsStr::from_bytes(trimmed))) {
            return true;
        }
    }
    helper_exe
        .canonicalize()
        .is_ok_and(|canon| inside(&canon))
}

/// Returns `true` when `parent` is `updates` or a recognized target-volume stage root beside
/// `dest` for `uid` (the only roots accepted for helper staging, cleanup, and startup sweeps).
fn is_accepted_helper_stage_root(
    parent: &Path,
    updates: &Path,
    dest: &Path,
    uid: u32,
    cfg: &LinuxUpdateConfig,
) -> bool {
    if parent.as_os_str().is_empty() {
        return false;
    }
    if parent == updates {
        return true;
    }
    let accepted = receipt::accepted_target_volume_root_names(
        &cfg.stage_root_prefix,
        &cfg.legacy_stage_root_prefixes,
        uid,
    );
    dest.parent()
        .filter(|dp| !dp.as_os_str().is_empty())
        .is_some_and(|dp| accepted.iter().any(|root| dp.join(root) == parent))
}

/// Copies `helper_exe` into a private `0700` executable staging directory outside `appdir` when
/// `helper_exe` resides inside `appdir` (such as an AppImage FUSE mount that disappears once the
/// old process exits). Returns `Ok(None)` when `helper_exe` is already outside `appdir`.
pub(super) fn stage_helper_outside_appdir(
    helper_exe: &Path,
    appdir: Option<&Path>,
    wait_pid: u32,
    ready_dir: &Path,
    updates: &Path,
    dest: &Path,
    expected_parent: (u64, u64),
    cfg: &LinuxUpdateConfig,
) -> Result<Option<PathBuf>, String> {
    let Some(ad) = appdir.filter(|p| !p.as_os_str().is_empty()) else {
        return Ok(None);
    };
    if !exe_is_inside_appdir(helper_exe, Some(ad)) {
        return Ok(None);
    }
    let uid = dirfd::effective_uid();
    let is_exec_outside = |p: &Path| !dirfd::path_is_noexec(p) && !exe_is_inside_appdir(p, Some(ad));
    let stage_root = if let Some(rp) = ready_dir.parent().filter(|p| !p.as_os_str().is_empty())
        && is_accepted_helper_stage_root(rp, updates, dest, uid, cfg)
        && receipt::is_private_owned_dir(rp, uid)
        && is_exec_outside(rp)
    {
        rp.to_path_buf()
    } else if !exe_is_inside_appdir(updates, Some(ad))
        && receipt::ensure_private_dir(updates, uid).is_ok()
        && is_exec_outside(updates)
    {
        updates.to_path_buf()
    } else {
        let dest_parent = dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| "install target has no parent directory".to_owned())?;
        let cand = receipt::choose_stage_root(updates, dest_parent, expected_parent, uid, cfg)?;
        if !is_exec_outside(&cand) {
            return Err(format!(
                "no executable private stage directory outside APPDIR (got {})",
                cand.display()
            ));
        }
        cand
    };
    let dir = VerifiedDir::open_private_0700(&stage_root, uid)?;
    if dir.is_noexec() {
        return Err(format!(
            "helper stage directory {} is mounted noexec",
            stage_root.display()
        ));
    }
    let mut src = File::open(helper_exe).map_err(|e| {
        format!(
            "could not open update helper {} for staging: {e}",
            helper_exe.display()
        )
    })?;
    let mut created = None;
    for _ in 0..1024 {
        let seq = super::STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
        let name = format!("{STAGED_HELPER_PREFIX}{wait_pid}-{seq}");
        let cname = dirfd::entry_name_cstring(OsStr::new(&name), "staged helper")?;
        match dir.create_new_file(&cname, 0o700) {
            Ok(file) => {
                created = Some((name, cname, file));
                break;
            }
            Err(e) if e.raw_os_error() == Some(libc::EEXIST) => continue,
            Err(e) => return Err(format!("could not create staged helper {name}: {e}")),
        }
    }
    let Some((file_name, cname, mut out)) = created else {
        return Err("could not allocate unique staged helper filename".to_owned());
    };
    let write_res = io::copy(&mut src, &mut out)
        .and_then(|_| crate::tx::sys::fchmod(out.as_fd(), 0o700))
        .and_then(|()| out.sync_data());
    drop(out);
    if let Err(e) = write_res {
        dir.unlink_entry(&cname).ok();
        return Err(format!("could not stage update helper {file_name}: {e}"));
    }
    Ok(Some(stage_root.join(file_name)))
}

/// Holds a shared `flock` on the staged `--apply-update` helper copy and unlinks it on exit while
/// the lock is still held so concurrent stage sweeps cannot remove it early.
#[derive(Default)]
pub(super) struct StagedHelperGuard {
    path: Option<PathBuf>,
    _lock: Option<File>,
}

impl Drop for StagedHelperGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            fs::remove_file(path).ok();
        }
    }
}

/// Claims cleanup ownership of `RUNE_UPDATE_HELPER_CLEANUP` when it points to a user-owned
/// regular `.apply-helper-*` file inside `a.updates` or an accepted `0700` target-volume stage
/// root beside `a.dest` and a non-blocking shared `flock` succeeds.
pub(super) fn claim_staged_helper_cleanup(
    a: &LinuxApplyArgs,
    cfg: &LinuxUpdateConfig,
) -> StagedHelperGuard {
    let Some(raw) = rune_core::env::var_os(HELPER_CLEANUP_ENV).filter(|v| !v.is_empty()) else {
        return StagedHelperGuard::default();
    };
    let path = PathBuf::from(raw);
    let Some(name_os) = path.file_name() else {
        return StagedHelperGuard::default();
    };
    let Some(name) = name_os.to_str() else {
        return StagedHelperGuard::default();
    };
    if !name.starts_with(STAGED_HELPER_PREFIX)
        || name.contains(['/', '\\', '\0'])
        || name.contains("..")
    {
        return StagedHelperGuard::default();
    }
    let Some(parent) = path.parent() else {
        return StagedHelperGuard::default();
    };
    let uid = dirfd::effective_uid();
    if !is_accepted_helper_stage_root(parent, &a.updates, &a.dest, uid, cfg) {
        return StagedHelperGuard::default();
    }
    let Ok(dir) = VerifiedDir::open_private_0700(parent, uid) else {
        return StagedHelperGuard::default();
    };
    let Ok(cname) = dirfd::entry_name_cstring(name_os, "staged helper") else {
        return StagedHelperGuard::default();
    };
    let Ok(file) = dir.open_regular_ro(&cname) else {
        return StagedHelperGuard::default();
    };
    let Ok(st) = crate::tx::sys::fstat(file.as_fd()) else {
        return StagedHelperGuard::default();
    };
    if !crate::tx::sys::is_regular(st.st_mode) || st.st_uid != uid {
        return StagedHelperGuard::default();
    }
    if !crate::tx::sys::try_flock(file.as_fd(), false) {
        return StagedHelperGuard::default();
    }
    StagedHelperGuard {
        path: Some(parent.join(name_os)),
        _lock: Some(file),
    }
}

/// Unlinks `path` when it is a user-owned regular, non-symlink `.apply-helper-<pid>-<seq>` file
/// whose originating PID has exited and that can be exclusively `flock`-locked. Keeps the
/// `LOCK_EX | LOCK_NB` descriptor open across `remove_file` so a concurrent supervisor cannot
/// acquire `LOCK_SH` between the lock probe and unlink.
pub(super) fn sweep_staged_helper_if_dead(path: &Path, name_str: &str) {
    let Some(rest) = name_str.strip_prefix(STAGED_HELPER_PREFIX) else {
        return;
    };
    if !receipt::parse_pid_prefix(rest).is_some_and(|pid| !receipt::pid_alive(pid)) {
        return;
    }
    let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
    let Ok(lock_fd) = crate::tx::sys::open(path, flags, 0) else {
        return;
    };
    let Ok(st) = crate::tx::sys::fstat(lock_fd.as_fd()) else {
        return;
    };
    let uid = dirfd::effective_uid();
    if crate::tx::sys::is_regular(st.st_mode)
        && (uid == 0 || st.st_uid == uid)
        && crate::tx::sys::try_flock(lock_fd.as_fd(), true)
    {
        fs::remove_file(path).ok();
        drop(lock_fd);
    }
}
