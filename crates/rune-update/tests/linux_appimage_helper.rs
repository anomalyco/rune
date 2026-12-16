//! Integration tests for staging the Linux AppImage `--apply-update` helper outside `APPDIR`
//! and reclaiming it via `flock`-guarded self-cleanup and stale-stage sweeps.

#![cfg(all(target_os = "linux", feature = "in-app"))]
#![forbid(unsafe_code)]

mod support;

use std::ffi::{OsStr, OsString};
use std::fs::{self, File, Permissions};
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use rune_core::time::now;
use rune_update::apply::{LinuxApplyArgs, build_linux_apply_argv};
use rune_update::config::UpdaterConfig;
use rune_update::linux::receipt::StagedMeta;
use rune_update::linux::{LinuxUpdateConfig, dirfd, env, receipt, spawn, supervisor};
use rune_update::model::BuildChannel;

use support::proc_inspect::{kill_and_reap, wait_child_timeout};

const CLEANUP_ENV: &str = "RUNE_UPDATE_HELPER_CLEANUP";

fn test_cfg() -> LinuxUpdateConfig {
    let u = UpdaterConfig::new("rune-app", "1.0.0").with_channels(BuildChannel::Dev, "dev");
    LinuxUpdateConfig::from_updater(&u).with_package_name("rune-app")
}

fn env_path(key: &str) -> Option<PathBuf> {
    rune_core::env::var_os(key).map(PathBuf::from)
}

fn env_str(key: &str) -> String {
    rune_core::env::var(key).unwrap_or_else(|| panic!("missing env var {key}"))
}

fn child_test_cmd(test_name: &str) -> Command {
    let exe = std::env::current_exe().expect("current test binary path");
    let mut cmd = Command::new(exe);
    cmd.args([
        "--exact",
        test_name,
        "--ignored",
        "--nocapture",
        "--test-threads=1",
    ])
    .env_remove("APPDIR")
    .env_remove(CLEANUP_ENV);
    cmd
}

fn assert_child_ok(name: &str, out: Output) {
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "{name} failed ({}):\nstdout:\n{stdout}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stderr),
    );
}

fn spawn_in_child(
    helper: &Path,
    wait_pid: u32,
    dest: &Path,
    staged: &Path,
    ready_dir: &Path,
    parent_id: (u64, u64),
    sha: &str,
    updates: &Path,
    appdir: &Path,
    cleanup_env: Option<&OsStr>,
) {
    let mut cmd = child_test_cmd("spawn_supervisor_child");
    cmd.env("RUNE_TEST_HELPER", helper)
        .env("RUNE_TEST_WAIT_PID", wait_pid.to_string())
        .env("RUNE_TEST_DEST", dest)
        .env("RUNE_TEST_STAGED", staged)
        .env("RUNE_TEST_READY_DIR", ready_dir)
        .env("RUNE_TEST_UPDATES", updates)
        .env("RUNE_TEST_SHA", sha)
        .env("RUNE_TEST_PARENT_DEV", parent_id.0.to_string())
        .env("RUNE_TEST_PARENT_INO", parent_id.1.to_string())
        .env("APPDIR", appdir);
    if let Some(val) = cleanup_env {
        cmd.env(CLEANUP_ENV, val);
    }
    let out = cmd.output().expect("run spawn_supervisor_child");
    assert_child_ok("spawn_supervisor_child", out);
}

fn supervisor_child_cmd(
    wait_pid: u32,
    dest: &Path,
    ready_dir: &Path,
    parent_id: (u64, u64),
    sha: &str,
    updates: &Path,
    cwd: &Path,
    cleanup_env: &OsStr,
) -> Command {
    let mut cmd = child_test_cmd("run_supervisor_child");
    cmd.env("RUNE_TEST_WAIT_PID", wait_pid.to_string())
        .env("RUNE_TEST_DEST", dest)
        .env("RUNE_TEST_READY_DIR", ready_dir)
        .env("RUNE_TEST_UPDATES", updates)
        .env("RUNE_TEST_CWD", cwd)
        .env("RUNE_TEST_SHA", sha)
        .env("RUNE_TEST_PARENT_DEV", parent_id.0.to_string())
        .env("RUNE_TEST_PARENT_INO", parent_id.1.to_string())
        .env(CLEANUP_ENV, cleanup_env);
    cmd
}

fn run_supervisor_in_child(
    dest: &Path,
    ready_dir: &Path,
    parent_id: (u64, u64),
    sha: &str,
    updates: &Path,
    cwd: &Path,
    cleanup_env: &OsStr,
) {
    let out = supervisor_child_cmd(
        0,
        dest,
        ready_dir,
        parent_id,
        sha,
        updates,
        cwd,
        cleanup_env,
    )
    .output()
    .expect("run run_supervisor_child");
    assert_child_ok("run_supervisor_child", out);
}

#[ignore = "subprocess helper for linux_appimage_helper integration tests"]
#[test]
fn spawn_supervisor_child() {
    let Some(helper) = env_path("RUNE_TEST_HELPER") else {
        return;
    };
    let wait_pid: u32 = env_str("RUNE_TEST_WAIT_PID").parse().unwrap();
    let dest = env_path("RUNE_TEST_DEST").unwrap();
    let staged = env_path("RUNE_TEST_STAGED").unwrap();
    let ready_dir = env_path("RUNE_TEST_READY_DIR").unwrap();
    let updates = env_path("RUNE_TEST_UPDATES").unwrap();
    let sha = env_str("RUNE_TEST_SHA");
    let parent_dev: u64 = env_str("RUNE_TEST_PARENT_DEV").parse().unwrap();
    let parent_ino: u64 = env_str("RUNE_TEST_PARENT_INO").parse().unwrap();
    spawn::spawn_supervisor_with_exe(
        &helper,
        wait_pid,
        &dest,
        &staged,
        &ready_dir,
        (parent_dev, parent_ino),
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
    .expect("spawn helper in isolated child");
}

#[ignore = "subprocess helper for linux_appimage_helper integration tests"]
#[test]
fn run_supervisor_child() {
    let Some(dest) = env_path("RUNE_TEST_DEST") else {
        return;
    };
    let wait: u32 = env_str("RUNE_TEST_WAIT_PID").parse().unwrap();
    let ready_dir = env_path("RUNE_TEST_READY_DIR").unwrap();
    let updates = env_path("RUNE_TEST_UPDATES").unwrap();
    let cwd = env_path("RUNE_TEST_CWD").unwrap();
    let sha = env_str("RUNE_TEST_SHA");
    let parent_dev: u64 = env_str("RUNE_TEST_PARENT_DEV").parse().unwrap();
    let parent_ino: u64 = env_str("RUNE_TEST_PARENT_INO").parse().unwrap();
    let argv = build_linux_apply_argv(&LinuxApplyArgs {
        wait,
        dest,
        ready_dir,
        staged_name: "update.AppImage".to_owned(),
        parent_dev,
        parent_ino,
        version: "2.0.0".to_owned(),
        sha256: sha,
        updates,
        cwd,
        ctrl_fd: -1,
        ..LinuxApplyArgs::default()
    });
    assert_eq!(supervisor::run_with_argv(&argv, None, Some(&test_cfg())), 1);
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

fn can_lock_exclusive(path: &Path) -> bool {
    File::open(path).is_ok_and(|f| f.try_lock().is_ok())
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

    spawn_in_child(
        &helper, my_pid, &dest, &staged, &ready_dir, parent_id, &sha, &updates, &appdir, None,
    );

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
    assert_eq!(
        wait_for_file(&done, Duration::from_secs(5)).trim(),
        "survived"
    );
    assert!(staged_exe.exists());

    // Confirm `supervisor::run_with_argv` holds a shared flock while running and unlinks on exit.
    let mut sleeper = Command::new("/bin/sh")
        .args(["-c", "sleep 15"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let missing_ready = updates.join("ready-missing");
    let mut sup_child = supervisor_child_cmd(
        sleeper.id(),
        &dest,
        &missing_ready,
        parent_id,
        &sha,
        &updates,
        &sb,
        staged_exe.as_os_str(),
    )
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .spawn()
    .unwrap();
    wait_until(
        Duration::from_secs(5),
        || !can_lock_exclusive(&staged_exe),
        "supervisor shared flock on staged helper",
    );
    receipt::sweep_old_stages(&updates, &updates);
    assert!(staged_exe.exists());
    kill_and_reap(&mut sleeper);
    let Some(status) = wait_child_timeout(&mut sup_child, Duration::from_secs(10)).unwrap() else {
        kill_and_reap(&mut sup_child);
        panic!("timed out waiting for run_supervisor_child");
    };
    assert!(status.success(), "run_supervisor_child failed: {status}");
    assert!(!staged_exe.exists());

    // A cleanup path outside `updates` and accepted target-volume roots must never be unlinked.
    let outside_decoy = sb.join(".apply-helper-999-1");
    fs::write(&outside_decoy, b"keep").unwrap();
    run_supervisor_in_child(
        &dest,
        &missing_ready,
        parent_id,
        &sha,
        &updates,
        &sb,
        outside_decoy.as_os_str(),
    );
    assert!(outside_decoy.exists());

    fs::remove_dir_all(&sb).ok();
}

#[test]
fn helper_staging_and_cleanup_align_on_accepted_stage_roots() {
    let sb = support::unique_sandbox("appimage-helper-roots");
    let appdir = sb.join("mount.AppDir");
    let helper = appdir.join("usr/bin/rune-app");
    let updates = sb.join("updates");
    let stray_root = sb.join("stray-0700");
    let cfg = test_cfg();
    let uid = dirfd::effective_uid();
    let tv_root = sb.join(receipt::target_volume_root_name(
        &cfg.stage_root_prefix,
        uid,
    ));
    let dest = sb.join("Demo.AppImage");
    let sha = "e".repeat(64);
    let my_pid = std::process::id();
    let stray_ready = stray_root.join(format!("ready-{sha}-{my_pid}-1"));
    let tv_ready = tv_root.join(format!("ready-{sha}-{my_pid}-2"));
    let out_stray = sb.join("stray.txt");
    let out_tv = sb.join("tv.txt");
    for dir in [&updates, &stray_root, &stray_ready, &tv_root, &tv_ready] {
        mk_dir(dir, 0o700);
    }
    let parent_id = dirfd::check_parent_dir(&sb, uid).unwrap();

    let script = |out: &Path| {
        format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$0\" > '{o}.tmp'\n\
             mv '{o}.tmp' '{o}'\n",
            o = out.display(),
        )
    };

    // An arbitrary private `0700` `ready_dir.parent()` is rejected for both staging and cleanup.
    write_exec(&helper, &script(&out_stray));
    spawn_in_child(
        &helper,
        my_pid,
        &dest,
        &stray_ready.join("update.AppImage"),
        &stray_ready,
        parent_id,
        &sha,
        &updates,
        &appdir,
        None,
    );
    let stray_staged = PathBuf::from(wait_for_file(&out_stray, Duration::from_secs(5)).trim());
    assert_eq!(stray_staged.parent(), Some(updates.as_path()));
    let stray_decoy = stray_root.join(".apply-helper-999-1");
    fs::write(&stray_decoy, b"keep").unwrap();
    run_supervisor_in_child(
        &dest,
        &stray_ready,
        parent_id,
        &sha,
        &updates,
        &sb,
        stray_decoy.as_os_str(),
    );
    assert!(stray_decoy.exists());

    // A recognized target-volume stage root beside `dest` is accepted for both staging and cleanup.
    write_exec(&helper, &script(&out_tv));
    spawn_in_child(
        &helper,
        my_pid,
        &dest,
        &tv_ready.join("update.AppImage"),
        &tv_ready,
        parent_id,
        &sha,
        &updates,
        &appdir,
        None,
    );
    let tv_staged = PathBuf::from(wait_for_file(&out_tv, Duration::from_secs(5)).trim());
    assert_eq!(tv_staged.parent(), Some(tv_root.as_path()));
    run_supervisor_in_child(
        &dest,
        &tv_root.join("ready-missing"),
        parent_id,
        &sha,
        &updates,
        &sb,
        tv_staged.as_os_str(),
    );
    assert!(!tv_staged.exists());

    fs::remove_dir_all(&sb).ok();
}

#[test]
fn exe_outside_appdir_is_not_copied_even_when_appdir_env_is_set() {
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
    spawn_in_child(
        &outside_helper,
        my_pid,
        &dest,
        &staged,
        &ready_dir,
        parent_id,
        &sha,
        &updates,
        &appdir,
        Some(OsStr::new("/tmp/stale-helper")),
    );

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

    for p in [
        &live_unlocked,
        &dead_locked,
        &dead_unlocked,
        &target,
        &malformed,
        &unrelated,
    ] {
        fs::write(p, b"x").unwrap();
    }
    symlink(&target, &dead_symlink).unwrap();

    let held = File::open(&dead_locked).unwrap();
    assert!(held.try_lock_shared().is_ok());

    receipt::sweep_old_stages(&updates, &updates);
    assert!(live_unlocked.exists(), "live-PID helper must survive sweep");
    assert!(
        dead_locked.exists(),
        "locked dead-PID helper must survive sweep"
    );
    assert!(
        !dead_unlocked.exists(),
        "unlocked dead-PID helper must be reaped"
    );
    assert!(fs::symlink_metadata(&dead_symlink).is_ok());
    assert!(target.exists());
    assert!(malformed.exists());
    assert!(unrelated.exists());

    drop(held);
    receipt::sweep_old_stages(&updates, &updates);
    assert!(
        !dead_locked.exists(),
        "unlocked helper must be reaped once lock drops"
    );

    fs::remove_dir_all(&sb).ok();
}
