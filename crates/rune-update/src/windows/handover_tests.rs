//! Deterministic unit and subprocess tests for the opt-in versioned Windows layout and live
//! `RestartStyle::Handover` runner. Never touches the Windows registry or opens GUI windows.

#![forbid(unsafe_code)]

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::os::windows::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune_core::handover::{
    HANDOVER_PIPE_ENV, HandoverPipe, HandoverWindow, MAX_HANDOVER_STATE_BYTES, SIGNAL_MAIN,
    SIGNAL_PROMOTE, SIGNAL_PROMOTED_ACK, SIGNAL_READY, is_input_frozen, set_input_frozen,
};

use crate::config::{RestartStyle, UpdaterConfig};
use crate::feed::{CheckCtx, Feed, FeedOutcome};
use crate::model::UpdateError;
use crate::platform::Platform;
use crate::store::{ApplyFailureKind, MemoryUpdateStore, UpdateStore};
use crate::transport::{HttpRequest, HttpResponse, Transport, TransportError};

use super::super::versioned::{
    CURRENT_FILE, VERSIONS_DIR, VersionedLayout, choose_target_slot, is_valid_version_slot,
    read_current, resolve_current_exe, stable_launcher_exe, sweep_old_versions,
    write_current_atomic,
};
use super::super::{Staged, WindowsOptions, WindowsPlatform, beside};
use super::{PendingVersion, install_versioned_standard, run_handover_with_window};

static SEQ: AtomicU64 = AtomicU64::new(1);
static FREEZE_LOCK: Mutex<()> = Mutex::new(());

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(label: &str) -> Self {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-win-handover-{label}-{}-{n}",
            std::process::id()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).expect("create temp root");
        Self(dir)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

struct NoopFeed;
impl Feed for NoopFeed {
    fn id(&self) -> &str {
        "noop-feed"
    }

    fn check(&self, _ctx: &CheckCtx<'_>) -> Result<FeedOutcome, UpdateError> {
        Ok(FeedOutcome::UpToDate)
    }
}

struct NoopTransport;
impl Transport for NoopTransport {
    fn get(&self, _req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        Ok(HttpResponse {
            status: 200,
            headers: Vec::new(),
            body: Box::new(std::io::Cursor::new(Vec::new())),
        })
    }
}

fn sample_window() -> HandoverWindow {
    HandoverWindow {
        window_number: 0x1234,
        x: 100.0,
        y: 80.0,
        width: 1280.0,
        height: 800.0,
        was_active: false,
    }
}

fn make_versioned_install(base: &Path, version: &str) -> (PathBuf, PathBuf, PathBuf) {
    let root = base.join("Demo");
    let updates = base.join("updates");
    let ver_dir = root.join(VERSIONS_DIR).join(version);
    fs::create_dir_all(&ver_dir).unwrap();
    fs::create_dir_all(&updates).unwrap();
    fs::write(root.join("Demo.exe"), b"launcher-stub").unwrap();
    let ver_exe = ver_dir.join("Demo.exe");
    fs::write(&ver_exe, b"v1-binary").unwrap();
    write_current_atomic(&root, version).unwrap();
    (root, ver_exe, updates)
}

fn build_test_platform(
    ver_exe: &Path,
    updates: &Path,
    version: &str,
    relaunch_args: Vec<OsString>,
) -> (Arc<WindowsPlatform>, Arc<MemoryUpdateStore>) {
    let cfg = UpdaterConfig::new("Demo", version)
        .with_updates_dir(updates)
        .with_restart_style(RestartStyle::Handover);
    let store = Arc::new(MemoryUpdateStore::default());
    let opts = WindowsOptions {
        force_owned: true,
        relaunch_args: Some(relaunch_args),
        ..WindowsOptions::default()
    };
    let platform = WindowsPlatform::build(
        ver_exe,
        cfg,
        Arc::new(NoopFeed),
        Arc::new(NoopTransport),
        Some(store.clone()),
        None,
        opts,
    )
    .expect("build WindowsPlatform");
    (platform, store)
}

fn stage_dummy(platform: &WindowsPlatform, version: &str, sha: &str, copy_self: Option<&str>) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = beside(platform.root(), &format!("ready-{sha}-{}-{n}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let exe = dir.join("Demo.exe");
    if let Some(mode) = copy_self {
        fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        fs::write(dir.join("handover-mode.txt"), mode).unwrap();
    } else {
        fs::write(&exe, format!("binary-{version}")).unwrap();
    }
    *platform.staged.lock().unwrap() = Some(Staged {
        version: version.to_owned(),
        sha256: sha.to_owned(),
        dir: dir.clone(),
        had_companion_dll: false,
        channel: None,
        verified_stamp: None,
    });
    dir
}

/// Subprocess helper invoked only when this test binary is copied into a staged `versions\<ver>\`
/// folder alongside `handover-mode.txt` and launched by `run_handover_with_window`.
#[test]
fn handover_child_entrypoint() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(dir) = exe.parent() else {
        return;
    };
    let Ok(mode) = fs::read_to_string(dir.join("handover-mode.txt")) else {
        return;
    };
    match mode.trim() {
        "crash" => std::process::exit(17),
        "hang" => {
            std::thread::sleep(Duration::from_secs(30));
        }
        "ok" => {
            let pipe_name = std::env::var(HANDOVER_PIPE_ENV).expect("pipe env");
            let pipe = HandoverPipe::connect(&pipe_name).expect("connect pipe");
            let env = pipe.read_envelope(Duration::from_secs(5)).expect("read env");
            fs::write(dir.join("received-state.bin"), &env.state).expect("write state");
            pipe.write_all_timeout(&[SIGNAL_MAIN], None, Duration::from_secs(2))
                .expect("write M");
            pipe.write_all_timeout(&[SIGNAL_READY], None, Duration::from_secs(2))
                .expect("write R");
            let mut sig = [0u8; 1];
            pipe.read_exact_timeout(&mut sig, None, Duration::from_secs(5))
                .expect("read P");
            assert_eq!(sig[0], SIGNAL_PROMOTE);
            pipe.write_all_timeout(&[SIGNAL_PROMOTED_ACK], None, Duration::from_secs(2))
                .expect("write K");
            fs::write(dir.join("promoted.ok"), b"1").expect("write promoted marker");
        }
        other => panic!("unknown test child mode: {other}"),
    }
}

fn child_test_args() -> Vec<OsString> {
    vec![
        OsString::from("--exact"),
        OsString::from("windows::handover::tests::handover_child_entrypoint"),
        OsString::from("--nocapture"),
    ]
}

#[test]
fn version_slot_validation_rejects_traversal_and_reserved_names() {
    for ok in ["1.0.0", "1.5.0-beta.2", "2026.12.29+build.1", "1.0.0-abcdef012345"] {
        assert!(is_valid_version_slot(ok), "expected valid: {ok}");
    }
    for bad in [
        "",
        ".",
        "..",
        ".hidden",
        "1.0.",
        "1.0 ",
        "1..0",
        "1.0/2",
        r"1.0\2",
        "1.0:ads",
        "CON",
        "nul.1",
        "com1",
        "LPT9",
        "a*b",
        "a\0b",
    ] {
        assert!(!is_valid_version_slot(bad), "expected invalid: {bad:?}");
    }
}

#[test]
fn detect_and_resolve_versioned_layout_and_atomic_current_switch() {
    let tmp = TempRoot::new("detect");
    let (root, ver_exe, _updates) = make_versioned_install(&tmp.0, "1.4.0");
    let launcher = root.join("Demo.exe");

    // Flat launcher itself is not detected as a running versioned child.
    assert!(VersionedLayout::detect(&launcher).is_none());
    assert_eq!(stable_launcher_exe(&launcher), launcher);

    let layout = VersionedLayout::detect(&ver_exe).expect("detect versioned layout");
    assert_eq!(layout.root(), root.as_path());
    assert_eq!(layout.running_slot(), "1.4.0");
    assert_eq!(layout.current_slot().as_deref(), Some("1.4.0"));
    assert_eq!(stable_launcher_exe(&ver_exe), launcher);
    assert_eq!(resolve_current_exe(&launcher).unwrap(), ver_exe);

    // Same-version rebuild chooses a non-colliding sha-suffixed slot.
    let sha = "abcdef0123456789".repeat(4);
    let same_slot = choose_target_slot(&layout, "1.4.0", &sha).unwrap();
    assert_eq!(same_slot, "1.4.0-abcdef012345");
    assert_eq!(choose_target_slot(&layout, "1.5.0", &sha).unwrap(), "1.5.0");

    // Atomic `current` switch rejects traversal and updates cleanly.
    assert!(write_current_atomic(&root, r"..\evil").is_err());
    assert_eq!(read_current(&root).unwrap(), "1.4.0");
    let v15 = root.join(VERSIONS_DIR).join("1.5.0");
    fs::create_dir_all(&v15).unwrap();
    fs::write(v15.join("Demo.exe"), b"v15").unwrap();
    write_current_atomic(&root, "1.5.0").unwrap();
    assert_eq!(resolve_current_exe(&launcher).unwrap(), v15.join("Demo.exe"));
}

#[test]
fn sweep_old_versions_keeps_current_running_and_locked_and_cleans_stale() {
    let tmp = TempRoot::new("sweep");
    let (root, ver_exe, _updates) = make_versioned_install(&tmp.0, "1.4.0");
    let versions = root.join(VERSIONS_DIR);
    for v in ["1.2.0", "1.3.0", "1.5.0", ".retire-4294967290-1", ".pending-4294967290-2"] {
        let d = versions.join(v);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("Demo.exe"), v.as_bytes()).unwrap();
    }
    fs::write(root.join(".current.tmp-4294967290-1"), b"1.3.0\n").unwrap();
    write_current_atomic(&root, "1.5.0").unwrap();

    // Hold an exclusive open handle inside 1.3.0 so Windows treats it as still in use.
    let held = OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(versions.join("1.3.0").join("Demo.exe"))
        .unwrap();

    let layout = VersionedLayout::detect(&ver_exe).unwrap();
    sweep_old_versions(&layout, None);

    assert!(!versions.join("1.2.0").exists(), "stale 1.2.0 must be removed");
    assert!(versions.join("1.3.0").exists(), "locked 1.3.0 must remain intact");
    assert!(versions.join("1.4.0").exists(), "running 1.4.0 must remain");
    assert!(versions.join("1.5.0").exists(), "current 1.5.0 must remain");
    assert!(!versions.join(".retire-4294967290-1").exists());
    assert!(!versions.join(".pending-4294967290-2").exists());
    assert!(!root.join(".current.tmp-4294967290-1").exists());

    // Once released, the next sweep removes 1.3.0.
    drop(held);
    sweep_old_versions(&layout, None);
    assert!(!versions.join("1.3.0").exists());

    // Corrupted `current` fails closed and never deletes remaining version folders.
    fs::create_dir_all(versions.join("1.1.0")).unwrap();
    fs::write(root.join(CURRENT_FILE), b"..\\bad\n").unwrap();
    sweep_old_versions(&layout, None);
    assert!(versions.join("1.1.0").exists());
}

#[test]
fn pending_version_rollback_and_drop_preserve_current() {
    let tmp = TempRoot::new("pending");
    let (root, ver_exe, updates) = make_versioned_install(&tmp.0, "1.0.0");
    let (platform, store) = build_test_platform(&ver_exe, &updates, "1.0.0", Vec::new());
    let layout = platform.versioned_layout().expect("versioned").clone();
    let sha = "a".repeat(64);

    stage_dummy(&platform, "2.0.0", &sha, None);
    {
        let pending = PendingVersion::begin(&platform, &layout).expect("begin");
        assert!(pending.version_dir().is_dir());
        assert_eq!(read_current(&root).unwrap(), "1.0.0");
        // Drop without committing -> rollback.
    }
    assert_eq!(read_current(&root).unwrap(), "1.0.0");
    assert!(!root.join(VERSIONS_DIR).join("2.0.0").exists());
    assert!(platform.staged_dir().is_none());

    // Standard swap-free install_on_quit (relaunch = false) updates `current` without clobbering
    // the stable root launcher.
    stage_dummy(&platform, "2.0.0", &sha, None);
    let child = install_versioned_standard(&platform, &layout, false).expect("install on quit");
    assert!(child.is_none());
    assert_eq!(read_current(&root).unwrap(), "2.0.0");
    assert_eq!(fs::read(root.join("Demo.exe")).unwrap(), b"launcher-stub");
    assert_eq!(
        store.load().unwrap().installed_release.unwrap().version,
        "2.0.0"
    );
}

#[test]
fn handover_succeeds_and_rolls_back_on_crash_timeout_and_oversized_state() {
    let _guard = FREEZE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = TempRoot::new("e2e");
    let (root, ver_exe, updates) = make_versioned_install(&tmp.0, "1.0.0");
    let args = child_test_args();
    let (platform, store) = build_test_platform(&ver_exe, &updates, "1.0.0", args.clone());
    let layout = platform.versioned_layout().expect("versioned").clone();

    // 1. Oversized state fails before placing anything and unfreezes input.
    let sha_big = "1".repeat(64);
    let staged_big = stage_dummy(&platform, "1.1.0", &sha_big, None);
    set_input_frozen(true);
    let err = run_handover_with_window(
        &platform,
        &layout,
        sample_window(),
        &vec![0u8; MAX_HANDOVER_STATE_BYTES + 1],
        &args,
        Duration::from_secs(5),
    )
    .expect_err("oversized state must fail");
    assert!(err.contains("limit"), "{err}");
    assert!(!is_input_frozen());
    assert!(staged_big.exists());
    assert_eq!(read_current(&root).unwrap(), "1.0.0");

    // 2. Crashing child wakes immediately, rolls back, leaves `current` at 1.0.0, unfreezes input.
    let sha_crash = "2".repeat(64);
    stage_dummy(&platform, "1.2.0", &sha_crash, Some("crash"));
    set_input_frozen(true);
    let began = rune_core::time::now();
    let err = run_handover_with_window(
        &platform,
        &layout,
        sample_window(),
        b"state",
        &args,
        Duration::from_secs(15),
    )
    .expect_err("crashing child must fail");
    let elapsed = rune_core::time::now().saturating_duration_since(began);
    assert!(elapsed < Duration::from_secs(10), "crash wait too slow: {elapsed:?} ({err})");
    assert!(!is_input_frozen());
    assert_eq!(read_current(&root).unwrap(), "1.0.0");
    let fail = platform.take_last_apply_failure().expect("recorded failure");
    assert_eq!(fail.kind, ApplyFailureKind::ReplacementCrashed);
    assert_eq!(fail.version, "1.2.0");

    // 3. Hanging child times out, is terminated, leaves `current` at 1.0.0, unfreezes input.
    let sha_hang = "3".repeat(64);
    stage_dummy(&platform, "1.3.0", &sha_hang, Some("hang"));
    set_input_frozen(true);
    run_handover_with_window(
        &platform,
        &layout,
        sample_window(),
        b"state",
        &args,
        Duration::from_millis(300),
    )
    .expect_err("hanging child must time out");
    assert!(!is_input_frozen());
    assert_eq!(read_current(&root).unwrap(), "1.0.0");
    let fail = platform.take_last_apply_failure().expect("recorded timeout failure");
    assert_eq!(fail.kind, ApplyFailureKind::ReplacementCrashed);

    // 4. Healthy child receives state, sends M/R, gets P, sends K, switches `current` to 2.0.0.
    let sha_ok = "4".repeat(64);
    let payload = b"v1:{\"route\":\"/workspace\",\"scroll\":42}";
    stage_dummy(&platform, "2.0.0", &sha_ok, Some("ok"));
    set_input_frozen(true);
    run_handover_with_window(
        &platform,
        &layout,
        sample_window(),
        payload,
        &args,
        Duration::from_secs(15),
    )
    .expect("healthy handover must succeed");
    assert!(is_input_frozen(), "input stays frozen until outgoing process exits");
    set_input_frozen(false);
    assert_eq!(read_current(&root).unwrap(), "2.0.0");
    let v2_dir = root.join(VERSIONS_DIR).join("2.0.0");
    assert_eq!(fs::read(v2_dir.join("received-state.bin")).unwrap(), payload);
    assert_eq!(
        store.load().unwrap().installed_release.unwrap().version,
        "2.0.0"
    );
    assert_eq!(fs::read(root.join("Demo.exe")).unwrap(), b"launcher-stub");
    // Give the detached child a brief moment to finish exiting so `TempRoot` cleans up cleanly.
    for _ in 0..40 {
        if v2_dir.join("promoted.ok").is_file() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(v2_dir.join("promoted.ok").is_file());
}
