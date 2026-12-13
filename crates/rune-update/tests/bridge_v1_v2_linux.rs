//! Linux `v1 <-> v2` mixed-version compatibility bridge tests (`R-01`, `R-02`, `R-05`, `R-12`, `R-14`):
//! - `v1_supervisor_to_v2_child`: only `OPENCODE_UPDATE_*` set -> `'M'` -> `'G'` -> `'R'` AND
//!   abort-EOF `_exit(0)` zero-side-effect exit.
//! - `v2_supervisor_to_v1_child`: mock `v1` child reading ONLY `OPENCODE_UPDATE_*` driven by the
//!   real `v2` supervisor -> full `'M'`/`'G'`/`'R'` overlapped swap with zero rollback.
//! - Frozen `v1` `staged-linux.json`, `installed-appimage.json`, `X-OpenCode-Managed=true`, and
//!   `.opencode-rune.updates-<uid>` stage-root adoption.

#![cfg(all(target_os = "linux", feature = "in-app"))]
#![allow(unsafe_code)]

mod support;

use std::fs::{self, Permissions};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
#[cfg(feature = "test-hooks")]
use std::path::PathBuf;
use std::time::Duration;

use rune_update::config::UpdaterConfig;
use rune_update::linux::LinuxUpdateConfig;
use rune_update::linux::dirfd;
use rune_update::linux::receipt::{
    self, LEGACY_INSTALLED_RECEIPT, StagedKind, choose_stage_root, read_installed_receipt,
    read_staged_receipt, stat_staged_payload, sync_installed_receipt, write_installed_receipt,
};
use rune_update::linux::xdg::{XdgPaths, desktop_owned_by_prefix, refresh_xdg_registration_in};
use rune_update::model::BuildChannel;
use rune_update::store::{MemoryUpdateStore, UpdateStore as _};

#[cfg(feature = "test-hooks")]
use rune_update::fault::{FaultPlan, Timeouts, with_fault_plan};
#[cfg(feature = "test-hooks")]
use rune_update::linux::spawn::spawn_supervisor_with_exe;
#[cfg(feature = "test-hooks")]
use std::os::unix::process::CommandExt as _;
#[cfg(feature = "test-hooks")]
use std::process::{Command, Stdio};

#[cfg(feature = "test-hooks")]
fn probe_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_rune-update-probe"))
}

#[cfg(feature = "test-hooks")]
fn pipe_pair() -> (libc::c_int, libc::c_int) {
    let mut fds = [-1 as libc::c_int; 2];
    // SAFETY: valid 2-element array for pipe2.
    assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
    (fds[0], fds[1])
}

#[cfg(feature = "test-hooks")]
fn read_byte_timeout(fd: libc::c_int, timeout_ms: libc::c_int) -> Option<u8> {
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: valid single pollfd struct.
    let n = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
    if n <= 0 {
        return None;
    }
    let mut b = [0u8; 1];
    // SAFETY: reading 1 byte from open pipe read end.
    let r = unsafe { libc::read(fd, b.as_mut_ptr().cast(), 1) };
    (r == 1).then_some(b[0])
}

/// Proves a frozen `v1` supervisor (emitting ONLY `OPENCODE_UPDATE_*`, zero `RUNE_UPDATE_*`)
/// cleanly drives a `v2` child through `'M'` -> `'G'` -> `'R'` AND cleanly aborts on wait-pipe
/// EOF (`_exit(0)` with zero `$RUNE_READY_DIR` receipt written).
#[cfg(feature = "test-hooks")]
#[test]
fn v1_supervisor_to_v2_child_overlapped_and_abort_eof() {
    let sb = support::unique_sandbox("bridge-v1-to-v2");
    let child_bin = sb.join("v2-child");
    support::probe_builder::stamp_probe_binary(
        &probe_bin(),
        &child_bin,
        &support::probe_builder::ProbeSpec {
            app: "opencode-rune",
            version: "2.0.0",
            channel: "dev",
            mode: "happy",
            extra_u64: 0,
        },
    )
    .unwrap();

    // Case 1: Full v1 ('M' -> 'G' -> 'R') happy path using ONLY OPENCODE_UPDATE_* env vars!
    let ready_dir_ok = sb.join("ready-ok");
    let (ready_r, ready_w) = pipe_pair();
    let (wait_r, wait_w) = pipe_pair();
    let mut cmd = Command::new(&child_bin);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_remove("RUNE_UPDATE_READY_FD")
        .env_remove("RUNE_UPDATE_WAIT_FD")
        .env_remove("RUNE_UPDATE_WARMED")
        .env_remove("RUNE_UPDATE_STDERR_PIPE")
        .env("OPENCODE_UPDATE_READY_FD", "3")
        .env("OPENCODE_UPDATE_WAIT_FD", "4")
        .env("OPENCODE_UPDATE_WARMED", "1")
        .env("OPENCODE_UPDATE_STDERR_PIPE", "1")
        .env("RUNE_READY_DIR", &ready_dir_ok);
    // SAFETY: async-signal-safe dup2 in pre_exec.
    unsafe {
        cmd.pre_exec(move || {
            if libc::dup2(ready_w, 3) < 0 || libc::dup2(wait_r, 4) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn().expect("spawn v2 child");
    // SAFETY: closing child's ends in parent.
    unsafe {
        libc::close(ready_w);
        libc::close(wait_r);
    }
    assert_eq!(
        read_byte_timeout(ready_r, 3000),
        Some(b'M'),
        "expected 'M' from v2 child"
    );
    // Child must remain parked until 'G'.
    assert!(child.try_wait().unwrap().is_none());
    // SAFETY: writing single 'G' byte to open wait_w pipe.
    assert_eq!(unsafe { libc::write(wait_w, b"G".as_ptr().cast(), 1) }, 1);
    // SAFETY: closing wait_w after sending 'G'.
    unsafe { libc::close(wait_w) };
    assert_eq!(
        read_byte_timeout(ready_r, 3000),
        Some(b'R'),
        "expected 'R' from v2 child"
    );
    // SAFETY: closing ready_r after receiving 'R'.
    unsafe { libc::close(ready_r) };
    let st = support::proc_inspect::wait_child_timeout(&mut child, Duration::from_secs(3))
        .unwrap()
        .expect("v2 child exited");
    assert!(st.success());
    assert!(
        ready_dir_ok
            .join(format!("app.opencode-rune.{}", child.id()))
            .is_file()
    );

    // Case 2: Wait-pipe EOF before 'G' -> v2 child exits immediately via _exit(0) without writing receipt!
    let ready_dir_eof = sb.join("ready-eof");
    let (ready_r2, ready_w2) = pipe_pair();
    let (wait_r2, wait_w2) = pipe_pair();
    let mut cmd2 = Command::new(&child_bin);
    cmd2.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_remove("RUNE_UPDATE_READY_FD")
        .env_remove("RUNE_UPDATE_WAIT_FD")
        .env("OPENCODE_UPDATE_READY_FD", "3")
        .env("OPENCODE_UPDATE_WAIT_FD", "4")
        .env("RUNE_READY_DIR", &ready_dir_eof);
    // SAFETY: async-signal-safe dup2 in pre_exec.
    unsafe {
        cmd2.pre_exec(move || {
            if libc::dup2(ready_w2, 3) < 0 || libc::dup2(wait_r2, 4) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child2 = cmd2.spawn().expect("spawn v2 child eof");
    // SAFETY: closing unused ends in parent.
    unsafe {
        libc::close(ready_w2);
        libc::close(wait_r2);
    }
    assert_eq!(read_byte_timeout(ready_r2, 3000), Some(b'M'));
    // Drop wait_w2 without sending 'G' -> EOF -> immediate _exit(0)!
    // SAFETY: closing wait_w2 sends EOF to parked child.
    unsafe { libc::close(wait_w2) };
    let st2 = support::proc_inspect::wait_child_timeout(&mut child2, Duration::from_secs(3))
        .unwrap()
        .expect("v2 child exited on EOF");
    // SAFETY: closing ready_r2.
    unsafe { libc::close(ready_r2) };
    assert_eq!(st2.code(), Some(0), "aborted child must call _exit(0)");
    assert!(
        !ready_dir_eof.exists(),
        "aborted child must not write readiness receipt"
    );
    fs::remove_dir_all(&sb).ok();
}

/// Proves the real `v2` `--apply-update` supervisor (configured with `legacy_env_prefix =
/// Some("OPENCODE_UPDATE")`) dual-emits `OPENCODE_UPDATE_*` alongside `RUNE_UPDATE_*` so a mock
/// `v1` child reading ONLY `OPENCODE_UPDATE_*` completes `'M'`/`'G'`/`'R'` with zero rollback!
#[cfg(feature = "test-hooks")]
#[test]
fn v2_supervisor_to_v1_child_dual_emit_overlapped() {
    let sb = support::unique_sandbox("bridge-v2-to-v1");
    let updates = sb.join("updates");
    fs::create_dir_all(&updates).unwrap();
    fs::set_permissions(&updates, Permissions::from_mode(0o700)).unwrap();

    let dest = sb.join("OpenCode.AppImage");
    fs::write(&dest, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&dest, Permissions::from_mode(0o755)).unwrap();

    let sha = "e".repeat(64);
    let ready_dir = updates.join(format!("ready-{sha}-{}-1", std::process::id()));
    fs::create_dir_all(&ready_dir).unwrap();
    fs::set_permissions(&ready_dir, Permissions::from_mode(0o700)).unwrap();
    let staged = ready_dir.join("update.AppImage");
    let marker = sb.join("v1-child-saw-opencode-env.txt");
    // Mock v1 child reads ONLY OPENCODE_UPDATE_* env vars and speaks 'M' -> 'G' -> 'R'!
    let script = format!(
        "#!/bin/sh\n\
         set -eu\n\
         RFD=\"$OPENCODE_UPDATE_READY_FD\"\n\
         WFD=\"$OPENCODE_UPDATE_WAIT_FD\"\n\
         [ \"$OPENCODE_UPDATE_WARMED\" = \"1\" ]\n\
         [ \"$OPENCODE_UPDATE_STDERR_PIPE\" = \"1\" ]\n\
         [ -n \"$OPENCODE_UPDATE_PREV_PID\" ]\n\
         printf 'M' >&\"$RFD\"\n\
         TOK=$(dd bs=1 count=1 <&\"$WFD\" 2>/dev/null)\n\
         [ \"$TOK\" = \"G\" ]\n\
         printf 'ok:%s' \"$OPENCODE_UPDATE_PREV_PID\" > '{}'\n\
         printf 'R' >&\"$RFD\"\n",
        marker.display()
    );
    fs::write(&staged, script).unwrap();
    fs::set_permissions(&staged, Permissions::from_mode(0o755)).unwrap();

    let meta = stat_staged_payload(&ready_dir, "update.AppImage").unwrap();
    let parent_id = dirfd::check_parent_dir(&sb, dirfd::effective_uid()).unwrap();

    let u = UpdaterConfig::new("OpenCode (Rune)", "1.0.0")
        .with_channels(BuildChannel::Dev, "dev")
        .with_legacy_env_prefix("OPENCODE_UPDATE");
    let cfg = LinuxUpdateConfig::from_updater(&u);

    let mut old_p = Command::new(probe_bin())
        .args(["--grandchild-sleep", "5000"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let plan = FaultPlan {
        timeouts: Timeouts {
            exit_wait_ms: 2000,
            main_timeout_ms: 2000,
            first_frame_ms: 2000,
            fallback_survival_ms: 200,
        },
        ..FaultPlan::default()
    };
    let res = with_fault_plan(plan, || {
        spawn_supervisor_with_exe(
            &probe_bin(),
            old_p.id(),
            &dest,
            &staged,
            &ready_dir,
            parent_id,
            meta,
            "2.0.0",
            &sha,
            &updates,
            true,
            false,
            None,
            &[],
            &cfg,
        )
    });
    support::proc_inspect::kill_and_reap(&mut old_p);
    assert!(
        res.is_ok(),
        "v2 supervisor -> v1 child handoff failed: {res:?}"
    );

    let timing_path = updates.join("apply-timing.json");
    let start = rune_core::time::now();
    let mut timing: Option<serde_json::Value> = None;
    while rune_core::time::now().saturating_duration_since(start) < Duration::from_secs(4) {
        if let Ok(txt) = fs::read_to_string(&timing_path)
            && let Ok(v) = serde_json::from_str(&txt)
        {
            timing = Some(v);
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let timing = timing.expect("apply-timing.json written");
    assert_eq!(timing["ok"], true, "timing: {timing}");
    assert!(fs::read_to_string(&marker).unwrap().starts_with("ok:"));
    assert_eq!(read_installed_receipt(&updates).unwrap().version, "2.0.0");
    fs::remove_dir_all(&sb).ok();
}

/// Proves frozen `v1` receipts (`staged-linux.json`, legacy `installed-appimage.json`), legacy
/// `.opencode-rune.updates-<uid>` stage root adoption, and `X-OpenCode-Managed=true` desktop
/// ownership compatibility (`R-12`, `R-14`).
#[test]
fn frozen_v1_receipts_desktop_and_stage_root_adoption() {
    let sb = support::unique_sandbox("bridge-v1-receipts");
    let uid = dirfd::effective_uid();
    let updates = sb.join("updates");
    fs::create_dir_all(&updates).unwrap();
    fs::set_permissions(&updates, Permissions::from_mode(0o700)).unwrap();

    let u = UpdaterConfig::new("OpenCode (Rune)", "1.5.0")
        .with_channels(BuildChannel::Dev, "dev")
        .with_legacy_env_prefix("OPENCODE_UPDATE");
    let cfg = LinuxUpdateConfig::from_updater(&u)
        .with_package_name("opencode-rune")
        .with_wm_class("opencode-rune")
        .with_stage_root_prefix("rune-custom")
        .with_legacy_stage_root_prefix("opencode-rune")
        .with_legacy_desktop_marker("X-OpenCode-Managed=true")
        .with_legacy_desktop_prefix_key("X-OpenCode-Prefix")
        .with_legacy_stage_warm_env("OPENCODE_STAGE_WARM");

    // 1. Frozen v1 `.opencode-rune.updates-<uid>` root + frozen v1 `staged-linux.json`.
    let dest_parent = sb.join("install-parent");
    fs::create_dir_all(&dest_parent).unwrap();
    let legacy_root = dest_parent.join(format!(".opencode-rune.updates-{uid}"));
    fs::create_dir_all(&legacy_root).unwrap();
    fs::set_permissions(&legacy_root, Permissions::from_mode(0o700)).unwrap();

    let sha = "f".repeat(64);
    let ready_name = format!("ready-{sha}-{}-1", std::process::id());
    let ready_dir = legacy_root.join(&ready_name);
    fs::create_dir_all(&ready_dir).unwrap();
    fs::set_permissions(&ready_dir, Permissions::from_mode(0o700)).unwrap();
    fs::write(ready_dir.join("update.AppImage"), b"frozen-v1-appimage").unwrap();
    let st = stat_staged_payload(&ready_dir, "update.AppImage").unwrap();

    let frozen_staged_json = serde_json::json!({
        "kind": "appimage",
        "version": "1.6.0",
        "sha256": sha,
        "dir": ready_name,
        "payload": "update.AppImage",
        "root": legacy_root.to_str().unwrap(),
        "dev": st.dev,
        "ino": st.ino,
        "size": st.size,
        "ctime_nsec": st.ctime_nsec,
        "needs_extract_and_run": false
    });
    fs::write(
        updates.join(receipt::STAGED_RECEIPT),
        serde_json::to_vec(&frozen_staged_json).unwrap(),
    )
    .unwrap();
    let parsed = read_staged_receipt(&updates).expect("parse frozen v1 staged-linux.json");
    assert_eq!(parsed.kind, StagedKind::AppImage);
    assert_eq!(parsed.ready_dir(&updates), Some(ready_dir));

    // When updates_dir is unreadable/different, choose_stage_root adopts existing `.opencode-rune.updates-<uid>`.
    let parent_id = dirfd::check_parent_dir(&dest_parent, uid).unwrap();
    let fake_bad_updates = sb.join("symlink-updates");
    std::os::unix::fs::symlink(&dest_parent, &fake_bad_updates).unwrap();
    let chosen = choose_stage_root(&fake_bad_updates, &dest_parent, parent_id, uid, &cfg).unwrap();
    assert_eq!(
        chosen, legacy_root,
        "must adopt existing legacy .opencode-rune.updates-<uid>"
    );

    // 2. Frozen v1 `installed-appimage.json` fallback -> promoted into store, then superseded by installed-linux.json.
    let bin = dest_parent.join("OpenCode.AppImage");
    fs::write(&bin, b"running-appimage").unwrap();
    let meta = fs::symlink_metadata(&bin).unwrap();
    let legacy_installed = serde_json::json!({
        "version": "1.5.0",
        "sha256": "1".repeat(64),
        "dev": meta.dev(),
        "ino": meta.ino(),
    });
    fs::write(
        updates.join(LEGACY_INSTALLED_RECEIPT),
        serde_json::to_vec(&legacy_installed).unwrap(),
    )
    .unwrap();
    let inst = read_installed_receipt(&updates).expect("fallback to installed-appimage.json");
    assert_eq!(inst.version, "1.5.0");
    let store = MemoryUpdateStore::default();
    sync_installed_receipt(&updates, &bin, "1.5.0", &store);
    assert_eq!(
        store
            .load()
            .unwrap()
            .installed_release
            .as_ref()
            .map(|r| r.sha256.as_str()),
        Some("1".repeat(64).as_str())
    );
    write_installed_receipt(&updates, &bin, "1.6.0", &"2".repeat(64));
    assert!(!updates.join(LEGACY_INSTALLED_RECEIPT).exists());
    assert_eq!(read_installed_receipt(&updates).unwrap().version, "1.6.0");

    // 3. Frozen v1 `X-OpenCode-Managed=true` desktop entry recognized and upgraded to
    // `X-Rune-Managed=true` strictly inside an isolated sandbox XDG root (zero real $HOME writes).
    let prefix = dest_parent.join("opencode-app");
    fs::create_dir_all(prefix.join("bin")).unwrap();
    let xdg = XdgPaths::from_root(&sb);
    let apps_dir = xdg.data_home.join("applications");
    fs::create_dir_all(&apps_dir).unwrap();
    let desktop = apps_dir.join("opencode-rune.desktop");
    fs::write(
        &desktop,
        format!(
            "[Desktop Entry]\nType=Application\nName=OpenCode\nExec={}/bin/opencode-rune %U\nX-OpenCode-Managed=true\nX-OpenCode-Prefix={}\n",
            prefix.display(),
            prefix.display()
        ),
    )
    .unwrap();
    assert!(desktop_owned_by_prefix(&desktop, &prefix, &cfg, uid));
    let out = refresh_xdg_registration_in(
        &prefix,
        &[],
        &cfg,
        &xdg.data_home,
        Duration::from_millis(200),
    )
    .unwrap();
    assert!(out.xdg_registered);
    let upgraded = fs::read_to_string(&desktop).unwrap();
    assert!(upgraded.contains("X-Rune-Managed=true"));

    fs::remove_dir_all(&sb).ok();
}
