//! In-app Linux `.deb` staging, verification, `pkexec` + `dpkg` installation, and post-exit
//! relaunch helpers.
//!
//! Standalone `.deb` installs (not backed by a configured APT repository) download and verify the
//! package into a private `0700` staging directory, re-verify ownership, `ar` header, and full
//! SHA-256 immediately before invoking root-owned `dpkg` (directly when `euid == 0`, or via
//! root-owned `pkexec` in a graphical session), and keep the running app open during authorization
//! so dismissing the polkit prompt returns cleanly to `Ready` without quitting or recording a
//! failure strike. All subprocess calls use strict `argv` vectors with zero shell interpolation.

#![forbid(unsafe_code)]

mod stage;

use std::ffi::OsString;
use std::fs;
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::feed::FeedCandidate;
use crate::machine::{QUIT_CANCELLED, Target};
use crate::model::{Checksum, DeliveryMode, Payload, PayloadFormat};
use crate::platform::{LastApplyFailure, Report};
use crate::store::{ApplyFailureKind, UpdateStore};

use self::stage::{stage_deb_attempt, validate_staged_deb_path, verify_staged_deb_full};
pub(super) use self::stage::{verify_staged_deb_quick, verify_staged_deb_quick_named};
use super::dirfd;
use super::receipt::{self, StagedKind};
use super::{Linux, LinuxUpdateConfig, ReuseOutcome, channel, spawn};

/// Fixed filename written inside each private `0700` `ready-*` directory for staged `.deb` updates.
pub const DEB_PAYLOAD_NAME: &str = "update.deb";

/// Early-`main` CLI flag intercepted by [`crate::apply::run_if_asked_with`] to wait for the old
/// process to exit after `dpkg` replaces `/usr/bin/<package>` and then `exec` the new binary.
pub(crate) const RELAUNCH_AFTER_FLAG: &str = "--rune-relaunch-after";

const MAX_STDERR_CAPTURE: usize = 4096;
const MAX_STDERR_SUMMARY_CHARS: usize = 240;
const MAX_APT_POLICY_BYTES: usize = 64 * 1024;
const RELAUNCH_WAIT_TIMEOUT: Duration = Duration::from_secs(60);
const SYSTEM_BIN_DIRS: [&str; 4] = ["/usr/bin", "/bin", "/usr/sbin", "/sbin"];
const PKEXEC_EXIT_DISMISSED: i32 = 126;
const PKEXEC_EXIT_ERROR: i32 = 127;

impl LinuxUpdateConfig {
    /// Enables or disables in-app `.deb` updates via `pkexec` + `dpkg` (defaults to `true`).
    ///
    /// Even when enabled, `rune-update` falls back to [`Target::External`] for packages with a
    /// configured APT repository origin, when `dpkg` or `pkexec` (or a graphical session for
    /// non-root callers) is unavailable, or after a version is marked mechanism-blocked. `.deb`
    /// installs never run via `install_on_quit` or `auto_install_on_ready` so authorization
    /// prompts only appear after an explicit user action.
    pub fn with_deb_in_app(mut self, enabled: bool) -> Self {
        self.deb_in_app = enabled;
        self
    }
}

/// Resolved, shell-free `.deb` installation command plan using root-owned system binaries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DebInstallerPlan {
    /// Direct `dpkg --install` when already executing as `euid == 0`.
    Direct { dpkg: PathBuf },
    /// Elevated `pkexec <dpkg> --install` for unprivileged graphical desktop sessions.
    Pkexec { pkexec: PathBuf, dpkg: PathBuf },
}

impl DebInstallerPlan {
    /// Builds the exact `(program, argv)` pair for installing `deb_path` without a shell.
    pub fn command_argv(&self, deb_path: &Path) -> Result<(PathBuf, Vec<OsString>), String> {
        validate_staged_deb_path(deb_path)?;
        let mut args = Vec::with_capacity(6);
        let program = match self {
            Self::Direct { dpkg } => dpkg.clone(),
            Self::Pkexec { pkexec, dpkg } => {
                args.push(dpkg.as_os_str().to_os_string());
                pkexec.clone()
            }
        };
        args.push(OsString::from("--install"));
        args.push(OsString::from("--force-confdef"));
        args.push(OsString::from("--force-confold"));
        args.push(OsString::from("--"));
        args.push(deb_path.as_os_str().to_os_string());
        Ok((program, args))
    }

    fn build_command(&self, deb_path: &Path) -> Result<Command, String> {
        let (program, args) = self.command_argv(deb_path)?;
        let mut cmd = Command::new(program);
        cmd.args(args)
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        Ok(cmd)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DebInstallOutcome {
    Installed,
    Cancelled,
    Failed(String),
}

/// Returns `true` when `name` is a valid Debian binary package name (Debian Policy §5.6.1).
pub fn is_valid_deb_package_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.len() < 2 {
        return false;
    }
    if !(bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit()) {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.'))
}

pub(super) fn packaged_exe_path(package_name: &str) -> Option<PathBuf> {
    is_valid_deb_package_name(package_name).then(|| PathBuf::from("/usr/bin").join(package_name))
}

pub(crate) fn is_deb_candidate(cand: &FeedCandidate) -> bool {
    if cand.offer.delivery != DeliveryMode::InAppRestart {
        return false;
    }
    cand.offer
        .payload
        .as_ref()
        .is_some_and(|payload| is_deb_payload(&cand.target_key, payload))
}

pub(crate) fn is_deb_payload(target_key: &str, payload: &Payload) -> bool {
    payload.size > 0
        && matches!(payload.checksum, Checksum::Sha256(_))
        && (payload.format == PayloadFormat::Installer
            || (payload.format == PayloadFormat::RawBinary && target_key.ends_with("-deb")))
}

/// Resolves `name` strictly inside fixed FHS system directories owned by `root` (never searching
/// user-controlled `PATH` entries, because `dpkg` is invoked with elevated privileges via `pkexec`).
pub(crate) fn resolve_root_system_binary(name: &str) -> Option<PathBuf> {
    resolve_system_binary_in(name, &SYSTEM_BIN_DIRS, Some(0))
}

pub(crate) fn resolve_system_binary_in(
    name: &str,
    dirs: &[&str],
    expected_uid: Option<u32>,
) -> Option<PathBuf> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains(['/', '\\', '\0'])
    {
        return None;
    }
    for dir_str in dirs {
        let dir = Path::new(dir_str);
        if !dir.is_absolute() {
            continue;
        }
        let Ok(dir_meta) = fs::metadata(dir) else {
            continue;
        };
        if !dir_meta.is_dir()
            || (dir_meta.mode() & 0o022) != 0
            || expected_uid.is_some_and(|u| dir_meta.uid() != u)
        {
            continue;
        }
        let cand = dir.join(name);
        let Ok(meta) = fs::metadata(&cand) else {
            continue;
        };
        if meta.is_file()
            && (meta.mode() & 0o111) != 0
            && (meta.mode() & 0o022) == 0
            && expected_uid.is_none_or(|u| meta.uid() == u)
        {
            return Some(cand);
        }
    }
    None
}

fn has_graphical_session() -> bool {
    rune_core::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
        || rune_core::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
}

pub(crate) fn select_installer_plan(
    uid: u32,
    dpkg: Option<PathBuf>,
    pkexec: Option<PathBuf>,
    graphical: bool,
) -> Result<DebInstallerPlan, &'static str> {
    let Some(dpkg) = dpkg else {
        return Err("trusted dpkg binary not found");
    };
    if uid == 0 {
        return Ok(DebInstallerPlan::Direct { dpkg });
    }
    let Some(pkexec) = pkexec else {
        return Err("trusted pkexec binary not found");
    };
    if !graphical {
        return Err("no graphical session available for polkit authorization");
    }
    Ok(DebInstallerPlan::Pkexec { pkexec, dpkg })
}

pub(crate) fn resolve_deb_installer(uid: u32) -> Result<DebInstallerPlan, &'static str> {
    let dpkg = resolve_root_system_binary("dpkg");
    let pkexec = if uid == 0 {
        None
    } else {
        resolve_root_system_binary("pkexec")
    };
    select_installer_plan(uid, dpkg, pkexec, uid == 0 || has_graphical_session())
}

/// Parses `LC_ALL=C apt-cache policy <pkg>` output and returns `true` when any positive-priority
/// source in the `Version table:` comes from a repository other than `/var/lib/dpkg/status`.
pub(crate) fn apt_policy_has_repo_origin(output: &str) -> bool {
    let mut in_table = false;
    for line in output.lines() {
        let trimmed = line.trim_start_matches(' ');
        if !in_table {
            if trimmed.trim_end() == "Version table:" {
                in_table = true;
            }
            continue;
        }
        let indent = line.len() - trimmed.len();
        if indent == 0 && !trimmed.is_empty() {
            break;
        }
        // Version rows have at most 5 leading spaces (or " *** "); source rows are indented 8.
        if indent < 6 {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let (Some(prio_str), Some(source)) = (parts.next(), parts.next()) else {
            continue;
        };
        let Ok(prio) = prio_str.parse::<i32>() else {
            continue;
        };
        if prio <= 0 || source == "/var/lib/dpkg/status" {
            continue;
        }
        if source.contains("://")
            || source.starts_with("file:")
            || source.starts_with("copy:")
            || source.starts_with("cdrom:")
            || source.starts_with('/')
        {
            return true;
        }
    }
    false
}

fn is_apt_repo_managed(package_name: &str) -> bool {
    if !is_valid_deb_package_name(package_name) {
        return false;
    }
    let Some(apt_cache) = resolve_root_system_binary("apt-cache") else {
        return false;
    };
    let Ok(mut child) = Command::new(apt_cache)
        .args(["policy", "--", package_name])
        .env("LC_ALL", "C")
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let captured = match child.stdout.take() {
        Some(mut stdout) => read_bounded_to_eof(&mut stdout, MAX_APT_POLICY_BYTES),
        None => Vec::new(),
    };
    let Ok(status) = child.wait() else {
        return false;
    };
    status.success() && apt_policy_has_repo_origin(&String::from_utf8_lossy(&captured))
}

fn read_bounded_to_eof(reader: &mut dyn Read, max_bytes: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if out.len() < max_bytes {
                    let keep = (max_bytes - out.len()).min(n);
                    out.extend_from_slice(&buf[..keep]);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    out
}

pub(crate) fn sanitize_stderr_summary(raw: &str) -> String {
    let mut out = String::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push_str("; ");
        }
        for ch in trimmed.chars() {
            if out.chars().count() >= MAX_STDERR_SUMMARY_CHARS {
                return out;
            }
            out.push(if ch.is_control() { ' ' } else { ch });
        }
        if out.chars().count() >= MAX_STDERR_SUMMARY_CHARS {
            break;
        }
    }
    out
}

pub(crate) fn classify_install_status(
    plan: &DebInstallerPlan,
    code: Option<i32>,
    stderr: &str,
) -> DebInstallOutcome {
    if code == Some(0) {
        return DebInstallOutcome::Installed;
    }
    let is_pkexec = matches!(plan, DebInstallerPlan::Pkexec { .. });
    if is_pkexec && code == Some(PKEXEC_EXIT_DISMISSED) {
        return DebInstallOutcome::Cancelled;
    }
    let detail = sanitize_stderr_summary(stderr);
    let base = match (is_pkexec, code) {
        (true, Some(PKEXEC_EXIT_ERROR)) => {
            "authorization was unavailable or failed (pkexec exited 127)".to_owned()
        }
        (_, Some(c)) => format!("dpkg failed with exit code {c}"),
        (_, None) => "package installer terminated by signal".to_owned(),
    };
    if detail.is_empty() {
        DebInstallOutcome::Failed(base)
    } else {
        DebInstallOutcome::Failed(format!("{base}: {detail}"))
    }
}

fn run_deb_installer(plan: &DebInstallerPlan, deb_path: &Path) -> DebInstallOutcome {
    let mut cmd = match plan.build_command(deb_path) {
        Ok(cmd) => cmd,
        Err(err) => return DebInstallOutcome::Failed(err),
    };
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            return DebInstallOutcome::Failed(format!("could not launch package installer: {err}"));
        }
    };
    let stderr_bytes = match child.stderr.take() {
        Some(mut stderr) => read_bounded_to_eof(&mut stderr, MAX_STDERR_CAPTURE),
        None => Vec::new(),
    };
    match child.wait() {
        Ok(status) => {
            let stderr = String::from_utf8_lossy(&stderr_bytes);
            classify_install_status(plan, status.code(), &stderr)
        }
        Err(err) => DebInstallOutcome::Failed(format!("waiting for package installer failed: {err}")),
    }
}

/// Parses `--rune-relaunch-after <pid> /usr/bin/<pkg> [-- <args...>]`.
pub(crate) fn parse_relaunch_after_argv(
    argv: &[OsString],
    expected_package: Option<&str>,
) -> Result<(u32, PathBuf, Vec<OsString>), String> {
    if argv.first().and_then(|s| s.to_str()) != Some(RELAUNCH_AFTER_FLAG) {
        return Err("missing --rune-relaunch-after flag".to_owned());
    }
    let pid = argv
        .get(1)
        .and_then(|s| s.to_str())
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|&p| p > 0)
        .ok_or_else(|| "invalid --rune-relaunch-after PID".to_owned())?;
    let exe_os = argv
        .get(2)
        .ok_or_else(|| "missing --rune-relaunch-after executable path".to_owned())?;
    if exe_os.as_bytes().contains(&0) {
        return Err("relaunch executable path contains a NUL byte".to_owned());
    }
    let exe = PathBuf::from(exe_os);
    if !exe.is_absolute()
        || exe
            .components()
            .any(|c| matches!(c, Component::CurDir | Component::ParentDir))
        || exe.parent() != Some(Path::new("/usr/bin"))
    {
        return Err("relaunch executable must be directly under /usr/bin".to_owned());
    }
    let name = exe
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| is_valid_deb_package_name(n))
        .ok_or_else(|| "relaunch executable has an invalid package name".to_owned())?;
    if let Some(expected) = expected_package.filter(|s| !s.is_empty())
        && name != expected
    {
        return Err("relaunch executable does not match configured package name".to_owned());
    }
    let rest = match argv.get(3) {
        None => Vec::new(),
        Some(sep) if sep == "--" => argv[4..].to_vec(),
        Some(_) => return Err("expected '--' before forwarded relaunch arguments".to_owned()),
    };
    Ok((pid, exe, rest))
}

pub(super) fn run_relaunch_after_cli(cfg: Option<&LinuxUpdateConfig>) -> i32 {
    let argv: Vec<OsString> = std::env::args_os().skip(1).collect();
    let expected = cfg.map(|c| c.package_name.as_str());
    let (pid, exe, rest) = match parse_relaunch_after_argv(&argv, expected) {
        Ok(parsed) => parsed,
        Err(err) => {
            eprintln!("updater: {err}");
            return 2;
        }
    };
    if !super::appimage::wait_for_old_exit(pid, RELAUNCH_WAIT_TIMEOUT) {
        eprintln!("updater: timed out waiting for pid {pid} to exit before relaunch");
        return 1;
    }
    let err = Command::new(&exe).args(&rest).exec();
    eprintln!("updater: failed to relaunch {}: {err}", exe.display());
    1
}

pub(super) fn startup_housekeeping(
    updates: &Path,
    cfg: &LinuxUpdateConfig,
    store: &dyn UpdateStore,
) {
    if let Some(exe) = packaged_exe_path(&cfg.package_name) {
        receipt::sync_installed_receipt(updates, &exe, &cfg.updater.current_version, store);
    }
}

impl Linux {
    pub(super) fn check_deb_target(&self, cand: &FeedCandidate, external: Target) -> Target {
        if !self.cfg.deb_in_app
            || !is_valid_deb_package_name(&self.cfg.package_name)
            || !is_deb_candidate(cand)
        {
            return external;
        }
        if self
            .engine
            .store()
            .load()
            .ok()
            .is_some_and(|d| d.is_mechanism_blocked(&cand.offer.version))
        {
            return external;
        }
        if is_apt_repo_managed(&self.cfg.package_name) {
            self.hooks.on_log(
                false,
                &format!(
                    ".deb package '{}' is managed by an APT repository; falling back to download link",
                    self.cfg.package_name
                ),
            );
            return external;
        }
        if let Err(reason) = resolve_deb_installer(dirfd::effective_uid()) {
            self.hooks.on_log(
                false,
                &format!(".deb in-app install unavailable ({reason}); falling back to download link"),
            );
            return external;
        }
        Target::Restart(cand.offer.version.clone())
    }

    pub(super) fn deb_fallback_url(&self) -> Option<String> {
        if !self.cfg.deb_in_app {
            return None;
        }
        self.canonical_installer_url().or_else(|| {
            let cand = self.last_candidate.lock().ok().and_then(|g| g.clone());
            self.resolve_external_url(cand.as_ref())
        })
    }

    pub(super) fn stage_deb(
        &self,
        cand: &FeedCandidate,
        payload: &Payload,
        report: Report<'_>,
    ) -> Result<(), String> {
        if !self.cfg.deb_in_app {
            return Err("Linux .deb builds update from a download".to_owned());
        }
        if !is_deb_payload(&cand.target_key, payload) {
            return Err(format!(
                "release {} does not publish a SHA-256 .deb payload for {}",
                cand.offer.version, self.target_key
            ));
        }
        let uid = dirfd::effective_uid();
        let target_sha = payload.checksum.to_hex();
        let persisted_ready_dir = match self.check_reusable_stage(
            StagedKind::Deb,
            &cand.offer.version,
            &target_sha,
            uid,
        ) {
            ReuseOutcome::AlreadyReady => return Ok(()),
            ReuseOutcome::NeedStage {
                persisted_ready_dir,
                ..
            } => persisted_ready_dir,
        };
        let res = stage_deb_attempt(&self.engine, &self.updates, uid, cand, payload, report)
            .map_err(|e| {
                self.last_stage_allows_fallback.store(
                    crate::platform::stage_error_allows_fallback(&e),
                    Ordering::Release,
                );
                e.to_string()
            });
        channel::finalize_stage_result(
            &self.updates,
            &self.staged,
            res,
            &self.updates,
            persisted_ready_dir,
        )
    }

    pub(super) fn install_deb(&self) -> Result<(), String> {
        rune_core::marks::mark("update.handoff.start");
        if !self.cfg.deb_in_app {
            return Err("Linux .deb builds update from a download".to_owned());
        }
        let installed_exe = packaged_exe_path(&self.cfg.package_name)
            .ok_or_else(|| "invalid Debian package name".to_owned())?;
        let staged = self
            .staged
            .lock()
            .ok()
            .and_then(|s| s.clone())
            .filter(|s| s.kind == StagedKind::Deb)
            .ok_or_else(|| "No staged update ready to install.".to_owned())?;
        channel::verify_staged_channel(
            &self.updates,
            &staged,
            &self.staged,
            &self.engine.feed_channel(),
        )?;

        let record_failure = |kind: ApplyFailureKind, message: String| {
            if let Ok(mut slot) = self.last_install_failure.lock() {
                *slot = Some(LastApplyFailure {
                    version: staged.version.clone(),
                    digest: Some(staged.sha256.clone()),
                    kind,
                    message,
                });
            }
        };

        let uid = dirfd::effective_uid();
        let _pinned_dir = match verify_staged_deb_full(
            &staged.dir,
            staged.meta,
            &staged.sha256,
            uid,
            self.engine.digest_provider().as_ref(),
        ) {
            Ok(dir) => dir,
            Err(reason) => {
                self.hooks.on_log(
                    true,
                    &format!(
                        "discarding invalid staged .deb {}: {reason}",
                        staged.dir.display()
                    ),
                );
                record_failure(ApplyFailureKind::VerificationFailed, reason.clone());
                receipt::clear_staged_receipt(&self.updates);
                fs::remove_dir_all(&staged.dir).ok();
                if let Ok(mut slot) = self.staged.lock() {
                    *slot = None;
                }
                return Err(reason);
            }
        };
        rune_core::marks::mark("update.handoff.verified");

        let plan = match resolve_deb_installer(uid) {
            Ok(plan) => plan,
            Err(reason) => {
                let msg = format!("Could not install {}: {reason}", staged.version);
                record_failure(ApplyFailureKind::MechanismBlocked, msg.clone());
                return Err(msg);
            }
        };

        let deb_path = staged.dir.join(DEB_PAYLOAD_NAME);
        match run_deb_installer(&plan, &deb_path) {
            DebInstallOutcome::Installed => {}
            DebInstallOutcome::Cancelled => {
                if let Ok(mut slot) = self.last_install_failure.lock() {
                    *slot = None;
                }
                return Err(QUIT_CANCELLED.to_owned());
            }
            DebInstallOutcome::Failed(reason) => {
                let msg = format!("Could not install {}: {reason}", staged.version);
                self.hooks.on_log(true, &msg);
                record_failure(ApplyFailureKind::MechanismBlocked, msg.clone());
                return Err(msg);
            }
        }

        receipt::write_installed_receipt(
            &self.updates,
            &installed_exe,
            &staged.version,
            &staged.sha256,
        );
        receipt::clear_staged_receipt(&self.updates);
        fs::remove_dir_all(&staged.dir).ok();
        if let Ok(mut slot) = self.staged.lock() {
            *slot = None;
        }

        let args: Vec<OsString> =
            rune_core::handoff::without_relaunch_drops(std::env::args_os().skip(1).collect());
        let helper_exe = self
            .helper_exe_override
            .as_deref()
            .unwrap_or_else(|| Path::new("/proc/self/exe"));
        if let Err(err) =
            spawn::spawn_relaunch_after(helper_exe, std::process::id(), &installed_exe, &args)
        {
            self.hooks.on_log(
                true,
                &format!(
                    "installed .deb {} but could not spawn relaunch helper: {err}",
                    staged.version
                ),
            );
        }
        rune_core::marks::mark("update.handoff.spawned");
        Ok(())
    }
}

#[cfg(test)]
mod tests;
