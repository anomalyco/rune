//! Writable Linux AppImage verification helpers: writability probe, fast ELF64 + SquashFS `hsqs`
//! binary pre-validation, FUSE-first `--version` + `RUNE_STAGE_WARM=1` (+ optional legacy
//! `OPENCODE_STAGE_WARM=1`) verification and cache warming with `noexec`-safe private
//! `extract-tmp` fallback, bounded non-blocking `FD_CLOEXEC` pipe drain, `sync_file_range`
//! writeback, and mode sanitization.

#![allow(unsafe_code)]

use std::ffi::OsStr;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd};
use std::os::unix::fs::{
    DirBuilderExt as _, FileTypeExt as _, MetadataExt as _, PermissionsExt as _,
};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rune_core::time::{Instant, now};

use super::LinuxUpdateConfig;
use super::dirfd::{self, VerifiedDir};
use super::env;

static PROBE_SEQ: AtomicU64 = AtomicU64::new(1);

const FUSE_VERIFY_TIMEOUT: Duration = Duration::from_secs(10);
const EXTRACT_VERIFY_TIMEOUT: Duration = Duration::from_secs(30);
const POST_EXIT_DRAIN_WINDOW: Duration = Duration::from_millis(50);
const REAP_GRACE: Duration = Duration::from_millis(200);
const REAP_KILL_WAIT: Duration = Duration::from_secs(2);
const PGID_WAIT_BUDGET: Duration = Duration::from_millis(500);
const MAX_VERIFY_OUTPUT: usize = 64 * 1024;

/// Strips setuid/setgid/sticky and group/world write bits, preserving safe read/exec bits with
/// owner `rwx` (`0700..=0755`).
pub fn sanitize_exec_mode(orig_mode: u32) -> u32 {
    (orig_mode & 0o755) | 0o700
}

/// Asynchronous writeback hint (`sync_file_range(SYNC_FILE_RANGE_WRITE)`) used every 4 MiB
/// during streaming downloads so dirty page cache stays bounded and final `fdatasync` is fast.
pub fn sync_file_range_write(file: &File, offset: u64, len: u64) {
    if len == 0 {
        return;
    }
    // SAFETY: `file.as_raw_fd()` is a valid open descriptor and `SYNC_FILE_RANGE_WRITE` is a
    // non-blocking kernel writeback hint that does not alter ownership or memory safety.
    unsafe {
        let _ = libc::sync_file_range(
            file.as_raw_fd(),
            offset as libc::off64_t,
            len as libc::off64_t,
            libc::SYNC_FILE_RANGE_WRITE,
        );
    }
}

/// Verifies that `path` is a regular (non-symlink) AppImage in a verified parent directory owned
/// by this process's effective user, probes writability through a pinned `dirfd`, and returns the
/// verified parent directory's `(dev, ino)`.
pub fn check_writable(path: &Path) -> Result<(u64, u64), String> {
    let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Err("AppImage has no parent directory".into());
    };
    let file_name = path
        .file_name()
        .ok_or_else(|| "AppImage has no file name".to_owned())?;
    let dest_name = dirfd::entry_name_cstring(file_name, "AppImage file name")?;
    let uid = dirfd::effective_uid();
    let parent_id = dirfd::check_parent_dir(parent, uid)?;
    let dir = VerifiedDir::open_pinned(parent, parent_id, uid)?;
    let meta = dir
        .stat_entry(&dest_name)
        .map_err(|e| format!("cannot inspect {}: {e}", path.display()))?;
    if !meta.is_regular {
        return Err("AppImage path is not a regular file".into());
    }
    if uid != 0 && meta.uid != uid {
        return Err(format!("{} is owned by another user", path.display()));
    }
    let seq = PROBE_SEQ.fetch_add(1, Ordering::Relaxed);
    let probe_str = format!(".rune-update-probe-{}-{seq}", std::process::id());
    let probe_name = dirfd::entry_name_cstring(OsStr::new(&probe_str), "probe file name")?;
    let probe_file = dir
        .create_new_file(&probe_name, 0o600)
        .map_err(|e| format!("{} is not writable ({e})", parent.display()))?;
    drop(probe_file);
    dir.unlink_entry(&probe_name).ok();
    dir.verify_pinned(parent, parent_id, uid)?;
    Ok(parent_id)
}

/// Validates 64-bit little-endian ELF magic and host `e_machine` (`EM_X86_64` / `EM_AARCH64`),
/// returning the open file, total length, and 64-byte ELF header.
pub fn validate_elf64_host_header(
    path: &Path,
    label: &str,
) -> Result<(File, u64, [u8; 64]), String> {
    let mut f =
        File::open(path).map_err(|e| format!("could not open {label} for header check: {e}"))?;
    let file_len = f
        .metadata()
        .map_err(|e| format!("could not stat {label}: {e}"))?
        .len();
    if file_len < 64 {
        return Err(format!("{label} is too small to be an ELF64 executable"));
    }
    let mut ehdr = [0u8; 64];
    f.read_exact(&mut ehdr)
        .map_err(|e| format!("could not read {label} ELF64 header: {e}"))?;
    if &ehdr[0..4] != b"\x7fELF" {
        return Err(format!("{label} is missing ELF magic"));
    }
    if ehdr[4] != 2 || ehdr[5] != 1 {
        return Err(format!("{label} is not a 64-bit little-endian ELF"));
    }
    let e_machine = u16::from_le_bytes([ehdr[18], ehdr[19]]);
    let expected_machine: u16 = if cfg!(target_arch = "x86_64") {
        62 // EM_X86_64
    } else if cfg!(target_arch = "aarch64") {
        183 // EM_AARCH64
    } else {
        e_machine
    };
    if e_machine != expected_machine {
        return Err(format!(
            "{label} ELF machine {e_machine} does not match host {expected_machine}"
        ));
    }
    Ok((f, file_len, ehdr))
}

/// Validates outer ELF64 magic, little-endian host `e_machine`, and SquashFS `hsqs` magic at the
/// end of the Type-2 AppImage ELF runtime before executing anything.
pub fn validate_appimage_header(path: &Path) -> Result<(), String> {
    let (mut f, file_len, ehdr) = validate_elf64_host_header(path, "staged AppImage")?;
    if file_len < 68 {
        return Err("staged AppImage is too small to be an ELF64 Type-2 AppImage".into());
    }
    let read_u64 = |b: &[u8]| u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
    let e_phoff = read_u64(&ehdr[32..40]);
    let e_shoff = read_u64(&ehdr[40..48]);
    let e_phentsize = u64::from(u16::from_le_bytes([ehdr[54], ehdr[55]]));
    let e_phnum = u64::from(u16::from_le_bytes([ehdr[56], ehdr[57]]));
    let e_shentsize = u64::from(u16::from_le_bytes([ehdr[58], ehdr[59]]));
    let e_shnum = u64::from(u16::from_le_bytes([ehdr[60], ehdr[61]]));

    let sh_end = if e_shoff > 0 && e_shnum > 0 {
        e_shoff.saturating_add(e_shnum.saturating_mul(e_shentsize))
    } else {
        0
    };
    let ph_end = if e_phoff > 0 && e_phnum > 0 {
        e_phoff.saturating_add(e_phnum.saturating_mul(e_phentsize))
    } else {
        0
    };
    let mut max_end = sh_end.max(ph_end).max(64);
    if e_shoff > 0 && e_shnum > 0 && e_shentsize >= 64 && e_shnum <= 512 && sh_end <= file_len {
        let mut sh = [0u8; 64];
        for i in 0..e_shnum {
            let off = e_shoff + i * e_shentsize;
            if f.seek(SeekFrom::Start(off)).is_ok() && f.read_exact(&mut sh).is_ok() {
                let sh_type = u32::from_le_bytes([sh[4], sh[5], sh[6], sh[7]]);
                if sh_type != 8 {
                    let sh_offset = read_u64(&sh[24..32]);
                    let sh_size = read_u64(&sh[32..40]);
                    max_end = max_end.max(sh_offset.saturating_add(sh_size));
                }
            }
        }
    }

    let check_hsqs = |f: &mut File, off: u64| -> bool {
        if off < 64 || off.saturating_add(4) > file_len {
            return false;
        }
        let mut magic = [0u8; 4];
        f.seek(SeekFrom::Start(off)).is_ok()
            && f.read_exact(&mut magic).is_ok()
            && &magic == b"hsqs"
    };
    if check_hsqs(&mut f, sh_end) || check_hsqs(&mut f, max_end) {
        return Ok(());
    }
    Err("staged AppImage is missing SquashFS (hsqs) payload after ELF runtime".into())
}

/// Returns `true` when `/dev/fuse` is a real FUSE character device (`major 10, minor 229`)
/// accessible for read/write (returns `false` when masked with `/dev/null`, `chmod 000`, or absent).
pub fn has_usable_fuse() -> bool {
    let Ok(f) = OpenOptions::new().read(true).write(true).open("/dev/fuse") else {
        return false;
    };
    let Ok(meta) = f.metadata() else {
        return false;
    };
    if !meta.file_type().is_char_device() {
        return false;
    }
    let rdev = meta.rdev();
    libc::major(rdev) == 10 && libc::minor(rdev) == 229
}

pub(super) struct RemoveDirGuard(pub(super) PathBuf);

impl Drop for RemoveDirGuard {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

enum VerifyOutcome {
    Matched,
    VersionMismatch(String),
    ExecFailed(String),
}

fn set_cloexec_nonblock(fd: RawFd) -> io::Result<()> {
    // SAFETY: `fd` is an open pipe read end owned by `run_version_probe`. Setting `FD_CLOEXEC`
    // guarantees no grandchild inherits capture pipes and `O_NONBLOCK` keeps drains bounded.
    unsafe {
        if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) < 0 {
            return Err(io::Error::last_os_error());
        }
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        if libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Drains `fd` non-blockingly into `out` up to `MAX_VERIFY_OUTPUT` bytes while respecting
/// `deadline` on every read iteration. Returns `true` on EOF or fatal error.
fn drain_pipe_bounded(fd: RawFd, out: &mut Vec<u8>, deadline: Instant) -> bool {
    let mut buf = [0u8; 4096];
    loop {
        if now() >= deadline {
            return false;
        }
        // SAFETY: `fd` is an open non-blocking pipe read descriptor.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n > 0 {
            let take = (n as usize).min(MAX_VERIFY_OUTPUT.saturating_sub(out.len()));
            out.extend_from_slice(&buf[..take]);
            continue;
        }
        if n == 0 {
            return true;
        }
        match io::Error::last_os_error().raw_os_error() {
            Some(libc::EINTR) => continue,
            Some(libc::EAGAIN) => return false,
            _ => return true,
        }
    }
}

pub(super) fn pgid_gone(pgid: libc::pid_t) -> bool {
    if pgid <= 0 {
        return true;
    }
    // SAFETY: `kill(-pgid, 0)` only probes whether any member of the process group still exists.
    let rc = unsafe { libc::kill(-pgid, 0) };
    rc != 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

pub(super) fn wait_pgid_gone(pgid: libc::pid_t, deadline: Instant) -> bool {
    loop {
        if pgid_gone(pgid) {
            return true;
        }
        let rem = deadline.saturating_duration_since(now());
        if rem.is_zero() {
            return false;
        }
        std::thread::sleep(rem.min(Duration::from_millis(5)));
    }
}

/// Forcefully terminates the child's entire process group (`-pgid`) and waits (strictly bounded)
/// for both leader reap (via `pidfd_open`) and `kill(-pgid, 0) == ESRCH`.
fn kill_and_drain_pgrp(child: &mut Child, pgid: libc::pid_t) {
    if pgid > 0 {
        // SAFETY: `child` was spawned with `.process_group(0)`, so `-pgid` is its isolated pgrp.
        unsafe { libc::kill(-pgid, libc::SIGKILL) };
    }
    let deadline = now() + PGID_WAIT_BUDGET;
    wait_child_timeout(child, PGID_WAIT_BUDGET).ok();
    wait_pgid_gone(pgid, deadline);
}

/// Best-effort bounded warm-up for an optional bundled companion binary (from
/// `UpdaterConfig::extra_warm_binaries`). Runs with scrubbed display/AppImage env, null stdio,
/// isolated process group, and hard deadline; never propagates errors.
pub(super) fn warm_optional_binary(
    bin: &Path,
    cwd: &Path,
    legacy_env_prefix: Option<&str>,
    timeout: Duration,
) {
    let old_appdir = rune_core::env::var_os("APPDIR").map(PathBuf::from);
    let mut cmd = Command::new(bin);
    cmd.arg("--version")
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    env::apply_scrubbed_env(&mut cmd, old_appdir.as_deref(), legacy_env_prefix);
    cmd.env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY");
    let Ok(mut child) = cmd.spawn() else {
        return;
    };
    let pgid = child.id() as libc::pid_t;
    let exited = matches!(wait_child_timeout(&mut child, timeout), Ok(Some(_)));
    if !exited || !pgid_gone(pgid) {
        kill_and_drain_pgrp(&mut child, pgid);
    }
}

#[derive(Clone, Copy)]
struct VersionSpec<'a> {
    banner_prefix: &'a str,
    version: &'a str,
    channel: &'a str,
    allow_any_channel: bool,
    prewarm: bool,
    legacy_env_prefix: Option<&'a str>,
    legacy_stage_warm_env: Option<&'a str>,
}

fn run_version_probe(
    staged: &Path,
    stage_dir: &Path,
    spec: VersionSpec<'_>,
    extract_tmp: Option<&Path>,
    timeout: Duration,
) -> VerifyOutcome {
    let old_appdir = rune_core::env::var_os("APPDIR").map(PathBuf::from);
    let mut cmd = Command::new(staged);
    cmd.arg("--version")
        .current_dir(stage_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    env::apply_scrubbed_env(&mut cmd, old_appdir.as_deref(), spec.legacy_env_prefix);
    // Opt into rollback-safe single-launch Linux cache warming via `RUNE_STAGE_WARM=1` (plus any
    // configured legacy stage-warm var such as `OPENCODE_STAGE_WARM=1`) paired with `--version`.
    if spec.prewarm {
        cmd.env("RUNE_STAGE_WARM", "1");
        if let Some(legacy_warm) = spec.legacy_stage_warm_env
            && !legacy_warm.is_empty()
        {
            cmd.env(legacy_warm, "1");
        }
    }
    cmd.env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY");
    if let Some(tmp) = extract_tmp {
        cmd.env("APPIMAGE_EXTRACT_AND_RUN", "1");
        cmd.env("TMPDIR", tmp);
    } else {
        cmd.env_remove("APPIMAGE_EXTRACT_AND_RUN");
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return VerifyOutcome::ExecFailed(format!(
                "could not run staged binary --version: {e}"
            ));
        }
    };
    let pgid = child.id() as libc::pid_t;
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    if let Some(ref f) = stdout_pipe
        && let Err(e) = set_cloexec_nonblock(f.as_raw_fd())
    {
        kill_and_drain_pgrp(&mut child, pgid);
        return VerifyOutcome::ExecFailed(format!("could not configure stdout pipe: {e}"));
    }
    if let Some(ref f) = stderr_pipe
        && let Err(e) = set_cloexec_nonblock(f.as_raw_fd())
    {
        kill_and_drain_pgrp(&mut child, pgid);
        return VerifyOutcome::ExecFailed(format!("could not configure stderr pipe: {e}"));
    }

    let mut stdout_buf = Vec::new();
    let mut stderr_buf = Vec::new();
    let deadline = now() + timeout;
    let mut exit_status = None;
    let mut post_exit_deadline: Option<Instant> = None;

    loop {
        let drain_deadline = post_exit_deadline.map_or(deadline, |d| d.min(deadline));
        if let Some(ref f) = stdout_pipe
            && drain_pipe_bounded(f.as_raw_fd(), &mut stdout_buf, drain_deadline)
        {
            stdout_pipe = None;
        }
        if let Some(ref f) = stderr_pipe
            && drain_pipe_bounded(f.as_raw_fd(), &mut stderr_buf, drain_deadline)
        {
            stderr_pipe = None;
        }

        if exit_status.is_none() {
            match child.try_wait() {
                Ok(Some(status)) => {
                    exit_status = Some(status);
                    post_exit_deadline = Some(now() + POST_EXIT_DRAIN_WINDOW);
                }
                Ok(None) => {}
                Err(e) => {
                    kill_and_drain_pgrp(&mut child, pgid);
                    return VerifyOutcome::ExecFailed(format!(
                        "failed waiting on staged binary --version: {e}"
                    ));
                }
            }
        }

        let cur = now();
        if let Some(status) = exit_status {
            let pipes_done = stdout_pipe.is_none() && stderr_pipe.is_none();
            let drain_expired = post_exit_deadline.is_some_and(|d| cur >= d);
            if pipes_done || drain_expired || cur >= deadline {
                if !pgid_gone(pgid) {
                    kill_and_drain_pgrp(&mut child, pgid);
                }
                if !status.success() {
                    let err_raw = String::from_utf8_lossy(&stderr_buf);
                    let detail = err_raw.trim();
                    let msg = if detail.is_empty() {
                        format!("staged binary --version exited with {status}")
                    } else {
                        format!("staged binary --version exited with {status}: {detail}")
                    };
                    return VerifyOutcome::ExecFailed(msg);
                }
                let raw = String::from_utf8_lossy(&stdout_buf);
                let reported = raw.trim();
                let expected =
                    format!("{} {} ({})", spec.banner_prefix, spec.version, spec.channel);
                let matches = if spec.allow_any_channel {
                    reported == expected
                        || reported
                            .starts_with(&format!("{} {} (", spec.banner_prefix, spec.version))
                } else {
                    reported == expected
                };
                if !matches {
                    return VerifyOutcome::VersionMismatch(format!(
                        "staged binary reported '{reported}', expected '{expected}'"
                    ));
                }
                return VerifyOutcome::Matched;
            }
        } else if cur >= deadline {
            kill_and_drain_pgrp(&mut child, pgid);
            return VerifyOutcome::ExecFailed("staged binary --version timed out".into());
        }

        let cap_deadline = post_exit_deadline.map_or(deadline, |d| d.min(deadline));
        let rem_ms = cap_deadline
            .saturating_duration_since(cur)
            .as_millis()
            .clamp(1, 10) as libc::c_int;
        let mut pfds = [
            libc::pollfd {
                fd: stdout_pipe.as_ref().map_or(-1, |f| f.as_raw_fd()),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: stderr_pipe.as_ref().map_or(-1, |f| f.as_raw_fd()),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: `pfds` is a valid 2-element `pollfd` array.
        let _ = unsafe { libc::poll(pfds.as_mut_ptr(), 2, rem_ms) };
    }
}

/// Verifies and warms an unpacked native ELF binary via `--version` with `RUNE_STAGE_WARM=1`
/// (+ optional legacy warm env) under a scrubbed environment, isolated process group, and
/// deadline-bounded `poll()` drain.
pub fn probe_binary_version(
    staged_bin: &Path,
    cwd: &Path,
    cfg: &LinuxUpdateConfig,
    expected_version: &str,
    allow_any_channel: bool,
) -> Result<(), String> {
    validate_elf64_host_header(staged_bin, "staged binary")?;
    let legacy_warm = cfg.effective_legacy_stage_warm_env();
    let spec = VersionSpec {
        banner_prefix: &cfg.version_banner_prefix,
        version: expected_version,
        channel: cfg.updater.build_channel.as_str(),
        allow_any_channel,
        prewarm: cfg.updater.prewarm,
        legacy_env_prefix: cfg.updater.legacy_env_prefix.as_deref(),
        legacy_stage_warm_env: legacy_warm.as_deref(),
    };
    match run_version_probe(staged_bin, cwd, spec, None, FUSE_VERIFY_TIMEOUT) {
        VerifyOutcome::Matched => Ok(()),
        VerifyOutcome::VersionMismatch(err) | VerifyOutcome::ExecFailed(err) => Err(err),
    }
}

/// Validates the staged AppImage binary header (`ELF64` + host arch + SquashFS `hsqs`), then
/// verifies and warms caches via FUSE natively (`--version` + `RUNE_STAGE_WARM=1`) when
/// `/dev/fuse` is usable. Falls back to `APPIMAGE_EXTRACT_AND_RUN=1` inside a private `0700`
/// `stage_dir/extract-tmp` (cleaned unconditionally via RAII drop guard) only when FUSE is
/// unavailable or fails, returning `Ok(needs_extract_and_run)`.
pub fn verify_version(
    staged: &Path,
    stage_dir: &Path,
    cfg: &LinuxUpdateConfig,
    expected_version: &str,
    allow_any_channel: bool,
) -> Result<bool, String> {
    validate_appimage_header(staged)?;
    let legacy_warm = cfg.effective_legacy_stage_warm_env();
    let spec = VersionSpec {
        banner_prefix: &cfg.version_banner_prefix,
        version: expected_version,
        channel: cfg.updater.build_channel.as_str(),
        allow_any_channel,
        prewarm: cfg.updater.prewarm,
        legacy_env_prefix: cfg.updater.legacy_env_prefix.as_deref(),
        legacy_stage_warm_env: legacy_warm.as_deref(),
    };

    if has_usable_fuse() && !env::launched_extracted() {
        match run_version_probe(staged, stage_dir, spec, None, FUSE_VERIFY_TIMEOUT) {
            VerifyOutcome::Matched => return Ok(false),
            VerifyOutcome::VersionMismatch(err) => return Err(err),
            VerifyOutcome::ExecFailed(err) => {
                eprintln!(
                    "updater: AppImage FUSE verification failed ({err}); falling back to APPIMAGE_EXTRACT_AND_RUN=1"
                );
            }
        }
    }

    let extract_tmp = stage_dir.join("extract-tmp");
    let mut b = DirBuilder::new();
    b.mode(0o700);
    if fs::symlink_metadata(&extract_tmp).is_err() {
        b.create(&extract_tmp)
            .map_err(|e| format!("could not create private extract-tmp: {e}"))?;
    }
    fs::set_permissions(&extract_tmp, Permissions::from_mode(0o700))
        .map_err(|e| format!("could not secure extract-tmp: {e}"))?;
    let _cleanup = RemoveDirGuard(extract_tmp.clone());

    match run_version_probe(
        staged,
        stage_dir,
        spec,
        Some(&extract_tmp),
        EXTRACT_VERIFY_TIMEOUT,
    ) {
        VerifyOutcome::Matched => Ok(true),
        VerifyOutcome::VersionMismatch(err) | VerifyOutcome::ExecFailed(err) => Err(err),
    }
}
/// Reaps the process group leader and terminates any lingering descendants (`SIGTERM` -> `200 ms`
/// -> `SIGKILL` + `waitpid` + bounded wait until `kill(-pgid, 0)` returns `ESRCH`).
pub(super) fn reap_or_kill_child(child: &mut Child, prefix: &str) -> String {
    let pgid = child.id() as libc::pid_t;
    let mut leader_status = child.try_wait().ok().flatten();
    let format_status = |status: Option<ExitStatus>| match status {
        Some(st) => format!("{prefix} ({st})"),
        None => prefix.to_owned(),
    };
    if leader_status.is_some() && pgid_gone(pgid) {
        return format_status(leader_status);
    }
    if pgid > 0 {
        // SAFETY: `child` was spawned with `setsid()`, so `-pgid` is its isolated process group.
        unsafe { libc::kill(-pgid, libc::SIGTERM) };
        let deadline = now() + REAP_GRACE;
        if leader_status.is_none() {
            leader_status = wait_child_timeout(child, REAP_GRACE).ok().flatten();
        }
        if leader_status.is_some() && wait_pgid_gone(pgid, deadline) {
            return format_status(leader_status);
        }
        // SAFETY: forceful kill of unresponsive replacement process group.
        unsafe { libc::kill(-pgid, libc::SIGKILL) };
        if leader_status.is_none() {
            leader_status = wait_child_timeout(child, REAP_KILL_WAIT).ok().flatten();
        }
        wait_pgid_gone(pgid, now() + PGID_WAIT_BUDGET);
    }
    format_status(leader_status)
}

pub(super) enum PidfdOpen {
    Opened(OwnedFd),
    AlreadyGone,
    Unsupported,
}

pub(super) fn pidfd_open(pid: u32) -> PidfdOpen {
    // SAFETY: `SYS_pidfd_open(pid, 0)` returns a new fd on success or `-1` with errno.
    let rc = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0 as libc::c_uint) };
    if rc >= 0 {
        // SAFETY: `rc` is a newly opened pidfd owned by this caller.
        return PidfdOpen::Opened(unsafe { OwnedFd::from_raw_fd(rc as RawFd) });
    }
    match io::Error::last_os_error().raw_os_error() {
        Some(libc::ESRCH) => PidfdOpen::AlreadyGone,
        _ => PidfdOpen::Unsupported,
    }
}

/// Waits up to `timeout` for a direct `child` to exit via `pidfd_open` + `poll(POLLIN)` (retrying
/// `EINTR`), falling back to bounded `try_wait` polling only when `pidfd_open` is unavailable
/// (e.g. `ENOSYS`, `EPERM`, `EMFILE`, `ENFILE`) or `poll` fails.
pub(super) fn wait_child_timeout(
    child: &mut Child,
    timeout: Duration,
) -> io::Result<Option<ExitStatus>> {
    if let Some(status) = child.try_wait()? {
        return Ok(Some(status));
    }
    if timeout.is_zero() {
        return Ok(None);
    }
    let start = now();
    let pfd = match pidfd_open(child.id()) {
        PidfdOpen::Opened(fd) => fd,
        PidfdOpen::AlreadyGone => return child.try_wait(),
        PidfdOpen::Unsupported => return wait_child_poll(child, start, timeout),
    };
    let mut pollfd = libc::pollfd {
        fd: pfd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        let rem = timeout.saturating_sub(now().saturating_duration_since(start));
        if rem.is_zero() {
            return child.try_wait();
        }
        let ms = rem.as_millis().clamp(1, i32::MAX as u128) as libc::c_int;
        // SAFETY: `pollfd` is a valid 1-element `pollfd` referencing open `pfd`.
        let n = unsafe { libc::poll(&raw mut pollfd, 1, ms) };
        if n > 0 {
            if let Some(status) = child.try_wait()? {
                return Ok(Some(status));
            }
            return wait_child_poll(child, start, timeout);
        }
        if n < 0 && io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return wait_child_poll(child, start, timeout);
        }
    }
}

fn wait_child_poll(
    child: &mut Child,
    start: Instant,
    timeout: Duration,
) -> io::Result<Option<ExitStatus>> {
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        let rem = timeout.saturating_sub(now().saturating_duration_since(start));
        if rem.is_zero() {
            return Ok(None);
        }
        std::thread::sleep(rem.min(Duration::from_millis(5)));
    }
}

pub(super) fn pid_gone(pid: u32) -> bool {
    // SAFETY: `kill(pid, 0)` only probes process existence without delivering a signal.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    rc != 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

/// Waits for `old_pid` to exit via `pidfd_open` + `poll(POLLIN)` (~15-50 us wake), falling back
/// to `2 ms` `kill(old_pid, 0)` polling on kernels `< 5.3` or restricted seccomp profiles.
pub(super) fn wait_for_old_exit(old_pid: u32, timeout: Duration) -> bool {
    if old_pid == 0 {
        return true;
    }
    let deadline = now() + timeout;
    match pidfd_open(old_pid) {
        PidfdOpen::AlreadyGone => true,
        PidfdOpen::Opened(pfd) => {
            let mut pollfd = libc::pollfd {
                fd: pfd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            loop {
                let rem = deadline.saturating_duration_since(now());
                if rem.is_zero() {
                    return pid_gone(old_pid);
                }
                let ms = rem.as_millis().min(i32::MAX as u128).max(1) as libc::c_int;
                // SAFETY: `pollfd` is a valid 1-element pollfd slice.
                let n = unsafe { libc::poll(&mut pollfd, 1, ms) };
                if n > 0 {
                    return true;
                }
                if n < 0 && io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                    return wait_for_old_exit_poll(old_pid, deadline);
                }
            }
        }
        PidfdOpen::Unsupported => wait_for_old_exit_poll(old_pid, deadline),
    }
}

fn wait_for_old_exit_poll(old_pid: u32, deadline: Instant) -> bool {
    while now() < deadline {
        if pid_gone(old_pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    pid_gone(old_pid)
}
