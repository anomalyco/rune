//! Unit tests for `MacPlatform::begin_swap` (`PendingSwap`) and live macOS handover execution.

#![forbid(unsafe_code)]

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune_core::handover::{HandoverWindow, MAX_HANDOVER_STATE_BYTES, is_input_frozen, set_input_frozen};

use crate::config::{RestartStyle, UpdaterConfig};
use crate::hooks::DefaultHooks;
use crate::platform::Platform;
use crate::store::{ApplyFailureKind, MemoryUpdateStore};
use crate::tx::macos::DestDirLock;

use super::handover::run_handover_with_window;
use super::{MacPlatform, MacUpdateConfig, Staged, receipt};

static SEQ: AtomicU64 = AtomicU64::new(1);
static FREEZE_LOCK: Mutex<()> = Mutex::new(());

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(label: &str) -> Self {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-update-handover-{label}-{}-{n}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp root");
        Self(dir)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

fn write_app(app: &Path, version: &str, script: &str) -> PathBuf {
    let macos = app.join("Contents/MacOS");
    fs::create_dir_all(&macos).expect("create Contents/MacOS");
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>app.handover.test</string>
<key>CFBundleExecutable</key><string>demo</string>
<key>CFBundleShortVersionString</key><string>{version}</string>
</dict></plist>
"#
    );
    fs::write(app.join("Contents/Info.plist"), plist).expect("write Info.plist");
    fs::write(app.join("Contents/version.txt"), version).expect("write marker");
    let exe = macos.join("demo");
    fs::write(&exe, script).expect("write exe script");
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).expect("chmod exe");
    exe
}

fn setup_platform(root: &Path, new_script: &str) -> (MacPlatform, PathBuf) {
    let install_dir = root.join("Applications");
    let updates_dir = root.join("updates");
    fs::create_dir_all(&install_dir).unwrap();
    fs::create_dir_all(&updates_dir).unwrap();

    let live_app = install_dir.join("Demo.app");
    let live_exe = write_app(&live_app, "1.0.0", "#!/bin/sh\nexit 0\n");

    let mut cfg = UpdaterConfig::new("Demo", "1.0.0")
        .with_updates_dir(&updates_dir)
        .with_restart_style(RestartStyle::Handover);
    cfg.bundle_id = "app.handover.test".to_owned();
    let mac_cfg = MacUpdateConfig {
        skip_gatekeeper: true,
        ..MacUpdateConfig::default()
    };
    let store = Arc::new(MemoryUpdateStore::default());
    let platform = MacPlatform::from_bundle(
        &live_exe,
        cfg,
        mac_cfg,
        None,
        store,
        Arc::new(DefaultHooks),
    )
    .expect("construct MacPlatform");

    // Create the staged bundle after startup sweep so it is not treated as a stale leftover.
    let ready_dir = updates_dir.join("ready-2.0.0");
    fs::create_dir_all(&ready_dir).unwrap();
    fs::set_permissions(&ready_dir, fs::Permissions::from_mode(0o700)).unwrap();
    let staged_app = ready_dir.join("Demo.app");
    let staged_exe = write_app(&staged_app, "2.0.0", new_script);
    let meta = receipt::staged_meta(&staged_app, &staged_exe).expect("staged_meta");

    *platform.staged.lock().unwrap() = Some(Staged {
        version: "2.0.0".to_owned(),
        dir: ready_dir,
        app: staged_app,
        sha256: "deadbeef".to_owned(),
        meta: Some(meta),
        channel: Some("stable".to_owned()),
    });
    (platform, live_app)
}

fn live_version(app: &Path) -> String {
    fs::read_to_string(app.join("Contents/version.txt")).expect("read live version")
}

fn sample_window() -> HandoverWindow {
    HandoverWindow {
        window_number: 101,
        x: 50.0,
        y: 60.0,
        width: 1024.0,
        height: 768.0,
        was_active: true,
    }
}

#[test]
fn pending_swap_commit_replaces_bundle_and_holds_lock() {
    let tmp = TempRoot::new("commit");
    let (platform, live_app) = setup_platform(&tmp.0, "#!/bin/sh\nexit 0\n");

    let pending = platform.begin_swap().expect("begin_swap");
    assert_eq!(live_version(&live_app), "2.0.0");
    let backup = pending.backup_path().expect("backup path").to_path_buf();
    assert!(backup.is_dir(), "displaced bundle must remain until commit");
    assert!(
        DestDirLock::acquire(&live_app, false).is_err(),
        "DestDirLock must stay held while PendingSwap is alive"
    );

    pending.commit().expect("commit");
    assert_eq!(live_version(&live_app), "2.0.0");
    assert!(!backup.exists(), "displaced bundle removed on commit");
    assert!(!platform.has_staged());
    assert!(
        DestDirLock::acquire(&live_app, false).is_ok(),
        "DestDirLock released after commit"
    );
}

#[test]
fn pending_swap_rollback_and_drop_restore_previous_bundle() {
    let tmp1 = TempRoot::new("rollback");
    let (p1, app1) = setup_platform(&tmp1.0, "#!/bin/sh\nexit 0\n");
    let pending = p1.begin_swap().expect("begin_swap");
    assert_eq!(live_version(&app1), "2.0.0");
    pending.rollback().expect("rollback");
    assert_eq!(live_version(&app1), "1.0.0");
    assert!(!p1.has_staged());

    let tmp2 = TempRoot::new("drop");
    let (p2, app2) = setup_platform(&tmp2.0, "#!/bin/sh\nexit 0\n");
    {
        let _pending = p2.begin_swap().expect("begin_swap");
        assert_eq!(live_version(&app2), "2.0.0");
    }
    assert_eq!(live_version(&app2), "1.0.0");
    assert!(!p2.has_staged());
}

#[test]
fn handover_succeeds_transfers_state_and_commits_swap() {
    let _guard = FREEZE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = TempRoot::new("ok");
    let out_file = tmp.0.join("received.bin");
    let sig_file = tmp.0.join("signal.bin");
    let script = format!(
        r#"#!/bin/sh
exec /usr/bin/python3 -c '
import os, struct
os.write(3, b"M")
def read_exact(fd, n):
    buf = b""
    while len(buf) < n:
        c = os.read(fd, n - len(buf))
        if not c:
            raise SystemExit(2)
        buf += c
    return buf
hdr = read_exact(4, 56)
assert hdr[:4] == b"RHO1"
slen = struct.unpack("<I", hdr[52:56])[0]
state = read_exact(4, slen)
open({out:?}, "wb").write(state)
os.write(3, b"R")
sig = read_exact(4, 1)
open({sig:?}, "wb").write(sig)
os.write(4, b"K")
'
"#,
        out = out_file.to_string_lossy(),
        sig = sig_file.to_string_lossy(),
    );
    let (platform, live_app) = setup_platform(&tmp.0, &script);
    set_input_frozen(true);
    let payload = b"v1:{\"route\":\"/workspace\"}";
    let res = run_handover_with_window(
        &platform,
        sample_window(),
        payload,
        &[],
        Duration::from_secs(5),
    );
    assert_eq!(res, Ok(()));
    assert_eq!(live_version(&live_app), "2.0.0");
    assert_eq!(fs::read(&out_file).unwrap(), payload);
    assert_eq!(fs::read(&sig_file).unwrap(), b"P");
    // Outgoing window stays frozen until the process exits; clear for subsequent tests.
    assert!(is_input_frozen());
    set_input_frozen(false);
}

#[test]
fn handover_rolls_back_and_unfreezes_when_child_crashes_before_frame() {
    let _guard = FREEZE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = TempRoot::new("crash");
    let script = "#!/bin/sh\nprintf 'M' >&3\nexit 42\n";
    let (platform, live_app) = setup_platform(&tmp.0, script);
    set_input_frozen(true);
    let res = run_handover_with_window(
        &platform,
        sample_window(),
        b"state",
        &[],
        Duration::from_secs(5),
    );
    assert!(res.is_err(), "expected failure when child exits before R");
    assert_eq!(live_version(&live_app), "1.0.0");
    assert!(!is_input_frozen(), "input must be unfrozen on abort");
    assert!(!platform.has_staged());
    let failure = platform.peek_last_apply_failure().expect("recorded failure");
    assert_eq!(failure.kind, ApplyFailureKind::ReplacementCrashed);
}

#[test]
fn handover_rolls_back_and_unfreezes_when_child_times_out() {
    let _guard = FREEZE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = TempRoot::new("timeout");
    let script = "#!/bin/sh\nprintf 'M' >&3\nexec sleep 30\n";
    let (platform, live_app) = setup_platform(&tmp.0, script);
    set_input_frozen(true);
    let res = run_handover_with_window(
        &platform,
        sample_window(),
        b"state",
        &[],
        Duration::from_millis(300),
    );
    assert!(res.is_err(), "expected timeout when child never draws");
    assert_eq!(live_version(&live_app), "1.0.0");
    assert!(!is_input_frozen(), "input must be unfrozen on timeout");
    let failure = platform.peek_last_apply_failure().expect("recorded failure");
    assert_eq!(failure.kind, ApplyFailureKind::ReplacementCrashed);
}

#[test]
fn handover_rejects_oversized_state_before_swapping() {
    let _guard = FREEZE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = TempRoot::new("oversized");
    let (platform, live_app) = setup_platform(&tmp.0, "#!/bin/sh\nexit 0\n");
    set_input_frozen(true);
    let huge = vec![0u8; MAX_HANDOVER_STATE_BYTES + 1];
    let res = run_handover_with_window(
        &platform,
        sample_window(),
        &huge,
        &[],
        Duration::from_secs(2),
    );
    assert!(res.is_err());
    assert_eq!(live_version(&live_app), "1.0.0");
    assert!(platform.has_staged(), "staged bundle untouched on pre-swap rejection");
    assert!(!is_input_frozen());
}
