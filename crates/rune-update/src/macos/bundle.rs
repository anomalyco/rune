//! Running and staged macOS `.app` bundle inspection, XML & binary `bplist00` `Info.plist`
//! parsing, `AppTranslocation` & writability checks, `codesign`/`spctl` verification,
//! `--stage-warm` + `extra_warm_binaries` pre-warming, archive unpacking, and atomic bundle swaps.

#![forbid(unsafe_code)]

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::trust::MacTeamPolicy;
use crate::tx::SwapHandle;
use crate::tx::macos as tx_mac;

pub use crate::plist_read::{
    DEFAULT_VERSION_KEY, read_plist_identity, read_plist_identity_with_key, read_plist_string,
    validate_plist_key,
};

use super::clone::{check_writable_access, is_read_only_mount, removexattr_quarantine};
use super::siblings::wait_child_timeout;

const STAGE_WARM_TIMEOUT: Duration = Duration::from_secs(20);

/// Identity metadata read from a macOS `.app` bundle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BundleInfo {
    pub path: PathBuf,
    pub id: String,
    pub version: String,
    pub team: Option<String>,
}

/// Outlined rejection message builder to keep hot verify paths compact.
#[cold]
#[inline(never)]
fn rejected(args: fmt::Arguments<'_>) -> String {
    fmt::format(args)
}

/// Resolves `<bundle>.app` from an executable path `<bundle>.app/Contents/MacOS/<exe>`.
pub fn bundle_root_from_exe(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent()?;
    if macos.file_name().and_then(|n| n.to_str()) != Some("MacOS") {
        return None;
    }
    let contents = macos.parent()?;
    if contents.file_name().and_then(|n| n.to_str()) != Some("Contents") {
        return None;
    }
    let app = contents.parent()?;
    (app.extension().and_then(|e| e.to_str()) == Some("app")).then(|| app.to_path_buf())
}

fn plist_field(plist: &Path, key: &str) -> Result<String, String> {
    let key = validate_plist_key(key)?;
    if let Ok(val) = read_plist_string(plist, key) {
        return Ok(val);
    }
    let escaped = key.replace(' ', "\\ ");
    let out = Command::new("/usr/libexec/PlistBuddy")
        .args(["-c", &format!("Print :{escaped}")])
        .arg(plist)
        .output()
        .map_err(|e| format!("failed to run PlistBuddy: {e}"))?;
    if !out.status.success() {
        return Err(format!("Info.plist has no {key}"));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn team_of(app: &Path) -> Option<String> {
    let out = Command::new("/usr/bin/codesign")
        .args(["--display", "--verbose=4"])
        .arg(app)
        .output()
        .ok()?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    stdout.lines().chain(stderr.lines()).find_map(|line| {
        let team = line.strip_prefix("TeamIdentifier=")?.trim();
        (team != "not set" && !team.is_empty()).then(|| team.to_owned())
    })
}

/// Reads bundle ID, short version (`CFBundleShortVersionString`), and Apple signing Team ID
/// (if signed) from `app`.
pub fn bundle_info(app: &Path) -> Result<BundleInfo, String> {
    bundle_info_with_key(app, DEFAULT_VERSION_KEY)
}

/// Reads bundle ID, the configured top-level `Info.plist` `version_key`, and Apple signing Team
/// ID (if signed) from `app`.
pub fn bundle_info_with_key(app: &Path, version_key: &str) -> Result<BundleInfo, String> {
    let version_key = validate_plist_key(version_key)?;
    let (id, version) = match read_plist_identity_with_key(app, version_key) {
        Ok(pair) => pair,
        Err(_) => {
            let plist = app.join("Contents/Info.plist");
            (
                plist_field(&plist, "CFBundleIdentifier")?,
                plist_field(&plist, version_key)?,
            )
        }
    };
    Ok(BundleInfo {
        path: app.to_path_buf(),
        id,
        version,
        team: team_of(app),
    })
}

/// Why a macOS `.app` bundle cannot be replaced in place by the current user.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ReplaceableError {
    /// The bundle is running from a macOS `AppTranslocation` path.
    Translocated { app_name: String },
    /// The bundle path has no parent directory.
    NoParent,
    /// The bundle or its parent directory resides on a read-only filesystem (`EROFS` / `MNT_RDONLY`).
    ReadOnlyVolume { path: PathBuf },
    /// The current user lacks write permission on the bundle or its parent directory
    /// (`EACCES` or `EPERM`).
    PermissionDenied { path: PathBuf },
    /// Another I/O error prevented confirming write access (for example a missing path).
    NotWritable { path: PathBuf, detail: String },
}

impl ReplaceableError {
    /// Returns `true` when in-place replacement failed solely due to `EACCES`/`EPERM` on a
    /// writable volume (the only case an opt-in privileged helper could serve).
    pub fn is_permission_denied(&self) -> bool {
        matches!(self, Self::PermissionDenied { .. })
    }

    /// Returns `true` when the bundle or its parent folder is on a read-only volume.
    pub fn is_read_only_volume(&self) -> bool {
        matches!(self, Self::ReadOnlyVolume { .. })
    }

    /// Returns `true` when the bundle is running under macOS `AppTranslocation`.
    pub fn is_translocated(&self) -> bool {
        matches!(self, Self::Translocated { .. })
    }
}

impl fmt::Display for ReplaceableError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Translocated { app_name } => {
                write!(f, "Move {app_name} to Applications so it can update itself.")
            }
            Self::NoParent => f.write_str("App bundle has no parent folder."),
            Self::ReadOnlyVolume { path } => {
                write!(f, "{} is on a read-only volume.", path.display())
            }
            Self::PermissionDenied { path } => write!(f, "{} is not writable.", path.display()),
            Self::NotWritable { path, detail } => {
                write!(f, "{} is not writable: {detail}.", path.display())
            }
        }
    }
}

impl std::error::Error for ReplaceableError {}

pub(super) fn classify_write_error(
    path: &Path,
    err: &io::Error,
    read_only_mount: bool,
) -> ReplaceableError {
    if read_only_mount
        || err.raw_os_error() == Some(libc::EROFS)
        || err.kind() == io::ErrorKind::ReadOnlyFilesystem
    {
        return ReplaceableError::ReadOnlyVolume {
            path: path.to_path_buf(),
        };
    }
    if matches!(err.raw_os_error(), Some(libc::EACCES | libc::EPERM))
        || err.kind() == io::ErrorKind::PermissionDenied
    {
        return ReplaceableError::PermissionDenied {
            path: path.to_path_buf(),
        };
    }
    ReplaceableError::NotWritable {
        path: path.to_path_buf(),
        detail: err.to_string(),
    }
}

fn probe_writable_dir_io(dir: &Path) -> io::Result<()> {
    let probe = dir.join(format!(
        ".rune-update-write-probe-{}-{}",
        std::process::id(),
        tx_mac::next_swap_seq()
    ));
    let file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&probe)?;
    drop(file);
    std::fs::remove_file(&probe).ok();
    Ok(())
}

/// Probes whether `dir` is writable by creating and immediately removing a hidden temp file.
pub fn probe_writable_dir(dir: &Path) -> Result<(), String> {
    probe_writable_dir_io(dir).map_err(|e| format!("{} is not writable: {e}", dir.display()))
}

/// Verifies `app` is not running under macOS `AppTranslocation` and that both its parent folder
/// and bundle root are writable by this user, returning a typed [`ReplaceableError`] on failure.
///
/// The parent folder is probed with a short-lived hidden file; the `.app` root is checked via
/// `faccessat(W_OK, AT_EACCESS)` so a signed bundle directory is never mutated during a check.
pub fn check_replaceable_reason(app: &Path, app_name: &str) -> Result<(), ReplaceableError> {
    if app
        .components()
        .any(|c| c.as_os_str() == "AppTranslocation")
    {
        return Err(ReplaceableError::Translocated {
            app_name: app_name.to_owned(),
        });
    }
    let parent = app.parent().ok_or(ReplaceableError::NoParent)?;
    if let Err(err) = probe_writable_dir_io(parent) {
        return Err(classify_write_error(
            parent,
            &err,
            is_read_only_mount(parent),
        ));
    }
    if let Err(err) = check_writable_access(app) {
        return Err(classify_write_error(app, &err, is_read_only_mount(app)));
    }
    Ok(())
}

/// Verifies `app` is not running under macOS `AppTranslocation` and that both its parent folder
/// and bundle root are writable by this user.
pub fn check_replaceable(app: &Path, app_name: &str) -> Result<(), String> {
    check_replaceable_reason(app, app_name).map_err(|e| e.to_string())
}

/// Strips `com.apple.quarantine` from the staged bundle root, main executable, and any
/// configured extra warm binaries so fallback or Finder launches never trigger AppTranslocation.
fn strip_quarantine(app: &Path, exe_rel: &Path, extra_warm_binaries: &[String]) {
    removexattr_quarantine(app);
    removexattr_quarantine(&app.join(exe_rel));
    for spec in extra_warm_binaries {
        let (rel, _) = parse_warm_spec(spec);
        let path = app.join(rel);
        if path.is_file() {
            removexattr_quarantine(&path);
        }
    }
}

fn parse_warm_spec(spec: &str) -> (&str, &str) {
    match spec.trim().split_once(' ') {
        Some((rel, arg)) if !arg.trim().is_empty() => (rel.trim(), arg.trim()),
        _ => (spec.trim(), "--version"),
    }
}

/// Runs `<staged.app>/<exe_rel> --stage-warm` and any configured `extra_warm_binaries` in
/// parallel so macOS AMFI/syspolicyd and Metal PSO caches warm during background staging rather
/// than on the critical restart path.
pub fn warm_staged_bundle(app: &Path, exe_rel: &Path, extra_warm_binaries: &[String]) {
    strip_quarantine(app, exe_rel, extra_warm_binaries);
    let exe = app.join(exe_rel);
    let extras: Vec<(PathBuf, String)> = extra_warm_binaries
        .iter()
        .filter_map(|spec| {
            let (rel, arg) = parse_warm_spec(spec);
            let path = app.join(rel);
            path.is_file().then(|| (path, arg.to_owned()))
        })
        .collect();

    if extras.is_empty() {
        first_run_arg(&exe, "--stage-warm");
        return;
    }

    match std::thread::Builder::new()
        .name("updater-extra-warm".into())
        .spawn(move || {
            for (bin, arg) in extras {
                first_run_arg(&bin, &arg);
            }
        }) {
        Ok(handle) => {
            first_run_arg(&exe, "--stage-warm");
            handle.join().ok();
        }
        Err(_) => {
            first_run_arg(&exe, "--stage-warm");
        }
    }
}

fn first_run_arg(exe: &Path, arg: &str) {
    let Ok(mut child) = Command::new(exe)
        .arg(arg)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    if matches!(wait_child_timeout(&mut child, STAGE_WARM_TIMEOUT), Ok(None)) {
        child.kill().ok();
        child.wait().ok();
    }
}

/// Unpacks a `.zip` bundle archive using `/usr/bin/ditto -x -k` (preserving symlinks, xattrs,
/// and macOS Mach-O signatures).
pub fn unpack_zip(zip: &Path, into: &Path) -> Result<(), String> {
    let out = Command::new("/usr/bin/ditto")
        .args(["-x", "-k"])
        .arg(zip)
        .arg(into)
        .output()
        .map_err(|e| format!("failed to run ditto: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "could not unpack update archive: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

/// Locates the single non-symlink top-level `.app` directory inside `into`.
pub fn find_app_bundle(into: &Path) -> Result<PathBuf, String> {
    let entries =
        std::fs::read_dir(into).map_err(|e| format!("could not read unpacked dir: {e}"))?;
    let apps: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| {
            e.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink())
                && Path::new(&e.file_name())
                    .extension()
                    .and_then(|ext| ext.to_str())
                    == Some("app")
        })
        .map(|e| e.path())
        .collect();
    if apps.len() != 1 {
        return Err(rejected(format_args!(
            "expected 1 .app in update archive, found {}",
            apps.len()
        )));
    }
    apps.into_iter()
        .next()
        .ok_or_else(|| "expected 1 .app in update archive, found 0".to_owned())
}

/// Verifies `app`'s bundle ID, `codesign --verify --strict --deep`, Apple signing Team ID
/// according to `team_policy`, and (when `check_gatekeeper` is true) notarization + `spctl`.
pub fn verify_bundle(
    app: &Path,
    expected_id: &str,
    team_policy: &MacTeamPolicy,
    check_gatekeeper: bool,
) -> Result<(), String> {
    let plan = team_policy.codesign_plan(expected_id, check_gatekeeper)?;

    let plist = app.join("Contents/Info.plist");
    let id = plist_field(&plist, "CFBundleIdentifier")?;
    if id != expected_id {
        return Err(rejected(format_args!(
            "update bundle ID {id} did not match {expected_id}"
        )));
    }

    let mut codesign = Command::new("/usr/bin/codesign");
    codesign.args(plan.codesign_verify_args());
    let cs = codesign
        .arg(app)
        .output()
        .map_err(|e| format!("failed to run codesign: {e}"))?;
    if !cs.status.success() {
        return Err(rejected(format_args!(
            "update code signature verification failed: {}",
            String::from_utf8_lossy(&cs.stderr).trim()
        )));
    }

    if !plan.allowed_teams.is_empty() {
        let team = team_of(app);
        plan.check_team_membership(team.as_deref())?;
    }

    if check_gatekeeper {
        let gk = Command::new("/usr/sbin/spctl")
            .args(["--assess", "--type", "execute"])
            .arg(app)
            .output()
            .map_err(|e| format!("failed to run spctl: {e}"))?;
        if !gk.status.success() {
            return Err(rejected(format_args!(
                "Gatekeeper rejected update: {}",
                String::from_utf8_lossy(&gk.stderr).trim()
            )));
        }
    }
    Ok(())
}

/// Atomically swaps `staged` into `dest` via [`crate::tx::macos::swap`].
pub fn swap_atomic(staged: &Path, dest: &Path) -> Result<SwapHandle, String> {
    tx_mac::swap(dest, staged).map_err(|e| e.to_string())
}

/// Like [`swap_atomic`], returning a typed [`crate::store::ApplyFailureKind`] so failed rollbacks
/// and verification rejections are never collapsed into `MechanismBlocked`.
pub fn swap_atomic_typed(
    staged: &Path,
    dest: &Path,
) -> Result<SwapHandle, (crate::store::ApplyFailureKind, String)> {
    tx_mac::swap(dest, staged).map_err(|e| {
        let kind = match e.kind() {
            crate::model::UpdateErrorKind::RollbackFailed(_) => {
                crate::store::ApplyFailureKind::RollbackFailed
            }
            crate::model::UpdateErrorKind::Verification(_) => {
                crate::store::ApplyFailureKind::VerificationFailed
            }
            _ => crate::store::ApplyFailureKind::MechanismBlocked,
        };
        (kind, e.to_string())
    })
}

/// Reverses an uncommitted swap via [`crate::tx::macos::rollback`].
pub fn rollback_swap(swapped: &SwapHandle) -> Result<(), String> {
    tx_mac::rollback(swapped).map_err(|e| e.to_string())
}

/// Synchronous atomic swap + immediate cleanup of the displaced bundle.
pub fn swap(staged: &Path, dest: &Path) -> Result<(), String> {
    let swapped = swap_atomic(staged, dest)?;
    tx_mac::commit(&swapped).map_err(|e| e.to_string())
}
