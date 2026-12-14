//! Running and staged macOS `.app` bundle inspection, XML & binary `bplist00` `Info.plist`
//! parsing, `AppTranslocation` & writability checks, `codesign`/`spctl` verification,
//! `--stage-warm` + `extra_warm_binaries` pre-warming, archive unpacking, and atomic bundle swaps.

#![forbid(unsafe_code)]

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use rune_core::time::now;

use crate::trust::MacTeamPolicy;
use crate::tx::SwapHandle;
use crate::tx::macos as tx_mac;

pub use crate::plist_read::{
    DEFAULT_VERSION_KEY, read_plist_identity, read_plist_identity_with_key, read_plist_string,
    validate_plist_key,
};

use super::clone::removexattr_quarantine;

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

/// Builds a macOS `codesign --verify -R` designated requirement matching `bundle_id`, Developer ID
/// anchor, one or more allowed Team IDs, and optional Apple notarization.
fn update_requirement(bundle_id: &str, teams: &[&str], notarized: bool) -> String {
    let team_clause = if teams.len() == 1 {
        format!("certificate leaf[subject.OU] = \"{}\"", teams[0])
    } else {
        let parts: Vec<String> = teams
            .iter()
            .map(|t| format!("certificate leaf[subject.OU] = \"{t}\""))
            .collect();
        format!("({})", parts.join(" or "))
    };
    let base = format!(
        "anchor apple generic and identifier \"{bundle_id}\" and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and {team_clause}"
    );
    if notarized {
        format!("{base} and notarized")
    } else {
        base
    }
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

/// Probes whether `dir` is writable by creating and immediately removing a hidden temp file.
pub fn probe_writable_dir(dir: &Path) -> Result<(), String> {
    let probe = dir.join(format!(
        ".rune-update-write-probe-{}-{}",
        std::process::id(),
        tx_mac::next_swap_seq()
    ));
    let file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&probe)
        .map_err(|e| format!("{} is not writable: {e}", dir.display()))?;
    drop(file);
    std::fs::remove_file(&probe).ok();
    Ok(())
}

/// Verifies `app` is not running under macOS `AppTranslocation` and that both its parent folder
/// and bundle root are writable by this user.
pub fn check_replaceable(app: &Path, app_name: &str) -> Result<(), String> {
    if app
        .components()
        .any(|c| c.as_os_str() == "AppTranslocation")
    {
        return Err(format!(
            "Move {app_name} to Applications so it can update itself."
        ));
    }
    let parent = app
        .parent()
        .ok_or_else(|| "App bundle has no parent folder.".to_owned())?;
    probe_writable_dir(parent).map_err(|_| format!("{} is not writable.", parent.display()))?;
    if !Command::new("/bin/test")
        .arg("-w")
        .arg(app)
        .status()
        .is_ok_and(|s| s.success())
    {
        return Err(format!("{} is not writable.", app.display()));
    }
    Ok(())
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
    let start = now();
    while matches!(child.try_wait(), Ok(None)) {
        if now().saturating_duration_since(start) >= STAGE_WARM_TIMEOUT {
            child.kill().ok();
            child.wait().ok();
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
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
    let plist = app.join("Contents/Info.plist");
    let id = plist_field(&plist, "CFBundleIdentifier")?;
    if id != expected_id {
        return Err(rejected(format_args!(
            "update bundle ID {id} did not match {expected_id}"
        )));
    }

    let allowed_teams: Vec<&str> = match team_policy {
        MacTeamPolicy::Disabled => Vec::new(),
        MacTeamPolicy::TeamId(t) => vec![t.as_str()],
        MacTeamPolicy::AnyOf(ts) => ts.iter().map(String::as_str).collect(),
    };

    let mut codesign = Command::new("/usr/bin/codesign");
    codesign.args(["--verify", "--strict", "--deep"]);
    if !allowed_teams.is_empty() {
        codesign.arg(format!(
            "-R={}",
            update_requirement(expected_id, &allowed_teams, check_gatekeeper)
        ));
    }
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

    if !allowed_teams.is_empty() {
        let team = team_of(app);
        let team_ok = team.as_deref().is_some_and(|t| allowed_teams.contains(&t));
        if !team_ok {
            return Err(rejected(format_args!(
                "update signing team {team:?} did not match policy {allowed_teams:?}"
            )));
        }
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
