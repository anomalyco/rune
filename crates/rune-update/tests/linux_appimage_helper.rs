//! Integration tests for staging the Linux AppImage `--apply-update` helper outside `APPDIR`
//! and reclaiming it via `flock`-guarded self-cleanup and stale-stage sweeps.

#![cfg(all(target_os = "linux", feature = "in-app"))]
#![allow(unsafe_code)]

mod support;

use std::ffi::{OsStr, OsString};
use std::fs::{self, File, Permissions};
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use rune_core::time::now;
use rune_update::apply::{LinuxApplyArgs, build_linux_apply_argv};
use rune_update::config::UpdaterConfig;
use rune_update::linux::receipt::StagedMeta;
use rune_update::linux::{LinuxUpdateConfig, dirfd, env, receipt, spawn, supervisor};
use rune_update::model::BuildChannel;

use support::proc_inspect::kill_and_reap;

const CLEANUP_ENV: &str = "RUNE_UPDATE_HELPER_CLEANUP";
static ENV_LOCK: Mutex<()> = Mutex::new(());

struct EnvGuard {
    key: &'static str,
    prev: Option<OsString>,
}

impl EnvGuard {
    fn set(key: &'static str, val: &OsStr) -> Self {
        let prev = rune_core::env::var_os(key);
        // SAFETY: callers hold `ENV_LOCK`, serializing process-env edits across test threads.
        unsafe { std::env::set_var(key, val) };
        Self { key, prev }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match self.prev.as_deref() {
            // SAFETY: callers hold `ENV_LOCK` for the lifetime of `EnvGuard`.
            Some(v) => unsafe { std::env::set_var(self.key, v) },
            // SAFETY: callers hold `ENV_LOCK` for the lifetime of `EnvGuard`.
            None => unsafe { std::env::remove_var(self.key) },
        }
    }
}

fn test_cfg() -> LinuxUpdateConfig {
    let u = UpdaterConfig::new("rune-app", "1.0.0").with_channels(BuildChannel::Dev, "dev");
    LinuxUpdateConfig::from_updater(&u).with_package_name("rune-app")
}

fn mk_dir(path: &Path, mode: u32) {
    fs::create_dir_all(path).unwrap();
    fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}

fn write_exec(path: &Path, body: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, body).unwrap();
    fs::set_permissions(path, Permissions::from_mode(0o755)).unwrap();
}

fn wait_for_file(path: &Path, timeout: Duration) -> String {
    let start = now();
    while now().saturating_duration_since(start) < timeout {
        if let Ok(text) = fs::read_to_string(path) {
            return text;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for {}", path.display());
}

fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool, what: &str) {
    let start = now();
    while now().saturating_duration_since(start) < timeout {
        if pred() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for {what}");
}

fn try_flock_file(file: &File, exclusive: bool) -> bool {
    let op = if exclusive {
        libc::LOCK_EX
    } else {
        libc::LOCK_SH
    };
    // SAFETY: `file` owns a live descriptor and `op | LOCK_NB` is a valid `flock(2)` op.
    unsafe { libc::flock(file.as_raw_fd(), op | libc::LOCK_NB) == 0 }
}

fn can_lock_exclusive(path: &Path) -> bool {
    File::open(path).is_ok_and(|f| try_flock_file(&f, true))
}

fn dead_pid() -> u32 {
    for _ in 0..8 {
        let mut child = Command::new("/bin/sh")
            .args(["-c", "true"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        child.wait().unwrap();
        if !receipt::pid_alive(pid) {
            return pid;
        }
    }
    panic!("could not observe a reaped dead PID");
}

fn dummy_meta() -> StagedMeta {
    StagedMeta {
        dev: 0,
        ino: 0,
        size: 0,
        ctime_nsec: 0,
    }
}

#[test]
fn appimage_helper_copied_outside_appdir_survives_mount_removal_and_self_cleans() {
    let _env_lock = ENV_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let sb = support::unique_sandbox("appimage-helper-copy");
    let appdir = sb.join("mount.AppDir");
    let helper = appdir.join("usr/bin/rune-app");
    let updates = sb.join("updates");
    let sha = "c".repeat(64);
    let my_pid = std::process::id();
    let ready_dir = updates.join(format!("ready-{sha}-{my_pid}-1"));
    let staged = ready_dir.join("update.AppImage");
    let dest = sb.join("Demo.AppImage");
    let started = sb.join("started.txt");
    let go = sb.join("go");
    let done = sb.join("done.txt");
    mk_dir(&updates, 0o700);
    mk_dir(&ready_dir, 0o700);

    let script = format!(
        "#!/bin/sh\n\
         printf 'EXE=%s\\nAPPDIR=%s\\nCLEANUP=%s\\nARG1=%s\\n' \"$0\" \"$APPDIR\" \"${CLEANUP_ENV}\" \"$1\" > '{s}.tmp'\n\
         mv '{s}.tmp' '{s}'\n\
         i=0\n\
         while [ ! -f '{g}' ] && [ \"$i\" -lt 500 ]; do\n\
           sleep 0.01 2>/dev/null || sleep 1\n\
           i=$((i + 1))\n\
         done\n\
         if [ ! -e '{a}' ] && [ -x \"$0\" ]; then\n\
           printf 'survived\\n' > '{d}.tmp'\n\
           mv '{d}.tmp' '{d}'\n\
         fi\n",
        s = started.display(),
        g = go.display(),
        a = appdir.display(),
        d = done.display(),
    );
    write_exec(&helper, &script);
    let parent_id = dirfd::check_parent_dir(&sb, dirfd::effective_uid()).unwrap();
    let cfg = test_cfg();

    let _appdir_guard = EnvGuard::set("APPDIR", appdir.as_os_str());
    spawn::spawn_supervisor_with_exe(
        &helper,
        my_pid,
        &dest,
        &staged,
        &ready_dir,
        parent_id,
        dummy_meta(),
        "2.0.0",
        &sha,
        &updates,
        false,
        false,
        None,
        &[],
        &cfg,
    )
    .expect("spawn staged helper");

    let info = wait_for_file(&started, Duration::from_secs(5));
    let lines: Vec<&str> = info.lines().collect();
    assert_eq!(lines.len(), 4, "unexpected started info: {info:?}");
    let staged_exe = PathBuf::from(lines[0].strip_prefix("EXE=").unwrap());
    let staged_name = staged_exe.file_name().unwrap().to_str().unwrap();
    assert_eq!(staged_exe.parent(), Some(updates.as_path()));
    assert!(staged_name.starts_with(&format!(".apply-helper-{my_pid}-")));
    assert!(!staged_exe.starts_with(&appdir));
    assert_eq!(lines[1], format!("APPDIR={}", appdir.display()));
    assert_eq!(lines[2], format!("CLEANUP={}", staged_exe.display()));
    assert_eq!(lines[3], "ARG1=--apply-update");
    assert_eq!(
        fs::metadata(&staged_exe).unwrap().permissions().mode() & 0o777,
        0o700
    );

    // Remove the simulated FUSE AppDir while the staged helper is waiting and confirm it survives.
    fs::remove_dir_all(&appdir).unwrap();
    fs::write(&go, b"1").unwrap();
    assert_eq!(wait_for_file(&done, Duration::from_secs(5)).trim(), "survived");
    assert!(staged_exe.exists());

    // Confirm `supervisor::run_with_argv` holds a shared flock while running and unlinks on exit.
    let mut sleeper = Command::new("/bin/sh")
        .args(["-c", "sleep 15"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let argv = build_linux_apply_argv(&LinuxApplyArgs {
        wait: sleeper.id(),
        dest: dest.clone(),
        ready_dir: updates.join("ready-missing"),
        staged_name: "update.AppImage".to_owned(),
        parent_dev: parent_id.0,
        parent_ino: parent_id.1,
        version: "2.0.0".to_owned(),
        sha256: sha.clone(),
        updates: updates.clone(),
        cwd: sb.clone(),
        ctrl_fd: -1,
        ..LinuxApplyArgs::default()
    });
    let cleanup_guard = EnvGuard::set(CLEANUP_ENV, staged_exe.as_os_str());
    let sup_cfg = cfg.clone();
    let handle = std::thread::spawn(move || supervisor::run_with_argv(&argv, None, Some(&sup_cfg)));
    wait_until(
        Duration::from_secs(5),
        || !can_lock_exclusive(&staged_exe),
        "supervisor shared flock on staged helper",
    );
    receipt::sweep_old_stages(&updates, &updates);
    assert!(staged_exe.exists());
    kill_and_reap(&mut sleeper);
    assert_eq!(handle.join().unwrap(), 1);
    assert!(!staged_exe.exists());
    drop(cleanup_guard);

    // A cleanup path outside `updates` and accepted target-volume roots must never be unlinked.
    let outside_decoy = sb.join(".apply-helper-999-1");
    fs::write(&outside_decoy, b"keep").unwrap();
    let _decoy_guard = EnvGuard::set(CLEANUP_ENV, outside_decoy.as_os_str());
    let decoy_argv = build_linux_apply_argv(&LinuxApplyArgs {
        wait: 0,
        dest,
        ready_dir: updates.join("ready-missing"),
        staged_name: "update.AppImage".to_owned(),
        parent_dev: parent_id.0,
        parent_ino: parent_id.1,
        version: "2.0.0".to_owned(),
        sha256: sha,
        updates,
        cwd: sb.clone(),
        ctrl_fd: -1,
        ..LinuxApplyArgs::default()
    });
    assert_eq!(supervisor::run_with_argv(&decoy_argv, None, Some(&cfg)), 1);
    assert!(outside_decoy.exists());

    fs::remove_dir_all(&sb).ok();
}

#[test]
fn exe_outside_appdir_is_not_copied_even_when_appdir_env_is_set() {
    let _env_lock = ENV_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let sb = support::unique_sandbox("appimage-helper-outside");
    let appdir = sb.join("mount.AppDir");
    let inside_target = appdir.join("usr/bin/rune-app");
    let inside_link = sb.join("exe-link");
    let outside_helper = sb.join("bin/rune-app");
    let updates = sb.join("updates");
    let sha = "d".repeat(64);
    let my_pid = std::process::id();
    let ready_dir = updates.join(format!("ready-{sha}-{my_pid}-1"));
    let staged = ready_dir.join("update.AppImage");
    let dest = sb.join("Demo.AppImage");
    let out = sb.join("out.txt");
    mk_dir(&appdir, 0o755);
    mk_dir(&updates, 0o700);
    mk_dir(&ready_dir, 0o700);
    symlink(&inside_target, &inside_link).unwrap();

    let script = format!(
        "#!/bin/sh\n\
         printf 'EXE=%s\\nCLEANUP=%s\\n' \"$0\" \"${CLEANUP_ENV}\" > '{o}.tmp'\n\
         mv '{o}.tmp' '{o}'\n",
        o = out.display(),
    );
    write_exec(&outside_helper, &script);
    assert!(!env::exe_is_inside_appdir(&outside_helper, Some(&appdir)));
    assert!(!env::exe_is_inside_appdir(&inside_target, None));
    assert!(env::exe_is_inside_appdir(&inside_target, Some(&appdir)));
    assert!(env::exe_is_inside_appdir(&inside_link, Some(&appdir)));
    assert!(!env::exe_is_inside_appdir(
        &sb.join("mount.AppDir-other/usr/bin/rune-app"),
        Some(&appdir),
    ));

    let parent_id = dirfd::check_parent_dir(&sb, dirfd::effective_uid()).unwrap();
    let _appdir_guard = EnvGuard::set("APPDIR", appdir.as_os_str());
    let _stale_cleanup = EnvGuard::set(CLEANUP_ENV, OsStr::new("/tmp/stale-helper"));
    spawn::spawn_supervisor_with_exe(
        &outside_helper,
        my_pid,
        &dest,
        &staged,
        &ready_dir,
        parent_id,
        dummy_meta(),
        "2.0.0",
        &sha,
        &updates,
        false,
        false,
        None,
        &[],
        &test_cfg(),
    )
    .expect("spawn outside helper");

    let text = wait_for_file(&out, Duration::from_secs(5));
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "unexpected output: {text:?}");
    assert_eq!(lines[0], format!("EXE={}", outside_helper.display()));
    assert_eq!(lines[1], "CLEANUP=");
    let copied: Vec<_> = fs::read_dir(&updates)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(".apply-helper-"))
        .collect();
    assert!(copied.is_empty(), "unexpected copied helpers: {copied:?}");

    let scrubbed = env::scrub_appimage_env_vars(
        &[
            (OsString::from(CLEANUP_ENV), OsString::from("/tmp/x")),
            (OsString::from("KEEP_ME"), OsString::from("1")),
        ],
        Some(&appdir),
        None,
    );
    assert!(scrubbed.iter().all(|(k, _)| k != CLEANUP_ENV));
    assert!(scrubbed.iter().any(|(k, v)| k == "KEEP_ME" && v == "1"));

    fs::remove_dir_all(&sb).ok();
}

#[test]
fn sweep_old_stages_preserves_locked_live_helper_and_reaps_dead_unlocked_helper() {
    let sb = support::unique_sandbox("appimage-helper-sweep");
    let updates = sb.join("updates");
    mk_dir(&updates, 0o700);
    let live = std::process::id();
    let dead = dead_pid();

    let live_unlocked = updates.join(format!(".apply-helper-{live}-1"));
    let dead_locked = updates.join(format!(".apply-helper-{dead}-2"));
    let dead_unlocked = updates.join(format!(".apply-helper-{dead}-3"));
    let dead_symlink = updates.join(format!(".apply-helper-{dead}-4"));
    let target = sb.join("keep.txt");
    let malformed = updates.join(".apply-helper-notapid");
    let unrelated = updates.join("staged-linux.json");

    for p in [&live_unlocked, &dead_locked, &dead_unlocked, &target, &malformed, &unrelated] {
        fs::write(p, b"x").unwrap();
    }
    symlink(&target, &dead_symlink).unwrap();

    let held = File::open(&dead_locked).unwrap();
    assert!(try_flock_file(&held, false));

    receipt::sweep_old_stages(&updates, &updates);
    assert!(live_unlocked.exists(), "live-PID helper must survive sweep");
    assert!(dead_locked.exists(), "locked dead-PID helper must survive sweep");
    assert!(!dead_unlocked.exists(), "unlocked dead-PID helper must be reaped");
    assert!(fs::symlink_metadata(&dead_symlink).is_ok());
    assert!(target.exists());
    assert!(malformed.exists());
    assert!(unrelated.exists());

    drop(held);
    receipt::sweep_old_stages(&updates, &updates);
    assert!(!dead_locked.exists(), "unlocked helper must be reaped once lock drops");

    fs::remove_dir_all(&sb).ok();
}
