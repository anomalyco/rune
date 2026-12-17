//! Real-OS macOS subprocess & APFS torture suite for `rune-update`.
//!
//! All synthetic `.app` bundles set `LSUIElement = true` in `Info.plist` (zero Dock bounce) and
//! are ad-hoc signed via `/usr/bin/codesign --force --deep --sign -`. Never touches `/Applications`
//! or user Dock pins; every sandbox, child process, and mounted APFS DMG is cleaned up via RAII
//! `Drop` guards.

#![cfg(all(target_os = "macos", feature = "test-hooks"))]
#![forbid(unsafe_code)]

mod support;

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use rune_core::handoff::READY_DIR_ENV;
use rune_core::time::now;
use rune_update::apply::{MacosApplyArgs, build_macos_apply_argv};
use rune_update::config::UpdaterConfig;
use rune_update::fault::{FaultAction, FaultPlan, FaultSite, with_fault_plan};
use rune_update::hooks::DefaultHooks;
use rune_update::machine::Target;
use rune_update::macos::bundle::{
    bundle_info, check_replaceable, read_plist_identity, verify_bundle, warm_staged_bundle,
};
use rune_update::macos::clone::{FAULT_MAC_CLONE, try_clone_regular_file};
use rune_update::macos::receipt::{self, read_installed_receipt, read_staged_receipt};
use rune_update::macos::spawn::{
    FAULT_MAC_POSIX_SPAWN_ERROR, SpawnPlan, spawn_direct, terminate_and_reap,
    terminate_stale_siblings, wait_for_first_frame, wait_for_main,
};
use rune_update::macos::supervisor::{SupervisorOptions, run_supervisor};
use rune_update::macos::warm::{WarmConfig, warm_bundle_sync};
use rune_update::macos::{MacPlatform, MacUpdateConfig};
use rune_update::platform::Platform as _;
use rune_update::store::MemoryUpdateStore;
use rune_update::trust::{MacTeamPolicy, SignatureMode, TrustPolicy};
use rune_update::tx::macos::{
    FAULT_ROLLBACK_RENAME, FAULT_SWAP_EXCHANGE, FAULT_SWAP_THREE_STEP_PLACE_NEW,
    STRATEGY_RENAME_FALLBACK, STRATEGY_RENAME_SWAP, move_bundle, poll_ready_receipt,
};
use rune_update::tx::{BundleTx, InstallLock, TxState};

use support::probe_builder::{ProbeSpec, stamp_probe_binary};
use support::proc_inspect::{kill_and_reap, wait_child_timeout};

const PROBE_BIN: &str = env!("CARGO_BIN_EXE_rune-update-probe");

struct SandboxGuard(PathBuf);
impl SandboxGuard {
    fn new(prefix: &str) -> Self {
        Self(support::unique_sandbox(prefix))
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for SandboxGuard {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

struct ChildGuard(Option<Child>);
impl ChildGuard {
    fn new(child: Child) -> Self {
        Self(Some(child))
    }
    fn id(&self) -> u32 {
        self.0.as_ref().map_or(0, Child::id)
    }
    fn child_mut(&mut self) -> Option<&mut Child> {
        self.0.as_mut()
    }
}
impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(ref mut c) = self.0 {
            kill_and_reap(c);
        }
    }
}

struct DmgMountGuard {
    dmg_path: PathBuf,
    mount_dir: PathBuf,
    attached: bool,
}
impl Drop for DmgMountGuard {
    fn drop(&mut self) {
        if self.attached {
            Command::new("/usr/bin/hdiutil")
                .args(["detach", "-force"])
                .arg(&self.mount_dir)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .ok();
        }
        std::fs::remove_file(&self.dmg_path).ok();
        std::fs::remove_dir_all(&self.mount_dir).ok();
    }
}

fn spec<'a>(app: &'a str, version: &'a str, mode: &'a str, extra_u64: u64) -> ProbeSpec<'a> {
    ProbeSpec {
        app,
        version,
        channel: "dev",
        mode,
        extra_u64,
    }
}

fn apply_args(
    wait: u32,
    dest: PathBuf,
    staged: PathBuf,
    ready_dir: PathBuf,
    exe: &str,
    ver: &str,
    sha_ch: &str,
    updates: PathBuf,
) -> MacosApplyArgs {
    MacosApplyArgs {
        wait,
        dest,
        staged,
        ready_dir,
        exe_rel: PathBuf::from("Contents/MacOS").join(exe),
        version: ver.to_owned(),
        sha256: sha_ch.repeat(64),
        updates,
        relaunch: true,
        no_activate: true,
        rest: Vec::new(),
    }
}

fn write_info_plist(app: &Path, bundle_id: &str, version: &str, exe_name: &str) {
    let plist = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>{bundle_id}</string><key>CFBundleName</key><string>{exe_name}</string><key>CFBundleExecutable</key><string>{exe_name}</string><key>CFBundleShortVersionString</key><string>{version}</string><key>CFBundleVersion</key><string>{version}</string><key>CFBundlePackageType</key><string>APPL</string><key>LSUIElement</key><true/></dict></plist>\n"
    );
    std::fs::write(app.join("Contents/Info.plist"), plist).expect("write Info.plist");
}

fn codesign_adhoc(app: &Path) {
    let status = Command::new("/usr/bin/codesign")
        .args(["--force", "--deep", "--sign", "-"])
        .arg(app)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("run codesign");
    assert!(status.success(), "codesign failed for {}", app.display());
}

fn build_probe_app(app_dir: &Path, bundle_id: &str, exe_name: &str, p: &ProbeSpec<'_>) -> PathBuf {
    let macos_dir = app_dir.join("Contents/MacOS");
    std::fs::create_dir_all(&macos_dir).expect("create Contents/MacOS");
    write_info_plist(app_dir, bundle_id, p.version, exe_name);
    let exe_path = macos_dir.join(exe_name);
    stamp_probe_binary(Path::new(PROBE_BIN), &exe_path, p).expect("stamp probe");
    codesign_adhoc(app_dir);
    exe_path
}

fn spawn_sleeper(exe: &Path, ms: &str) -> ChildGuard {
    ChildGuard::new(
        Command::new(exe)
            .args(["--grandchild-sleep", ms])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleeper"),
    )
}

fn make_zip(app_dir: &Path, out_zip: &Path) {
    let status = Command::new("/usr/bin/ditto")
        .args(["-c", "-k", "--keepParent"])
        .arg(app_dir)
        .arg(out_zip)
        .status()
        .expect("ditto zip");
    assert!(status.success(), "ditto zip failed");
}

fn sha256_file(path: &Path) -> String {
    let digest = rune_sha::Sha256::digest(std::fs::read(path).expect("read file"));
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn fast_supervisor_opts(main_ms: u64, frame_ms: u64) -> SupervisorOptions {
    SupervisorOptions {
        main_timeout: Duration::from_millis(main_ms),
        first_frame_timeout: Duration::from_millis(frame_ms),
        fallback_survival_window: Duration::from_millis(250),
        ..SupervisorOptions::default()
    }
}

fn make_mac_platform(
    exe: &Path,
    bundle_id: &str,
    app_name: &str,
    updates: &Path,
    install_on_quit: bool,
) -> MacPlatform {
    let mut cfg = UpdaterConfig::new(app_name, "1.0.0")
        .with_updates_dir(updates)
        .with_trust(TrustPolicy {
            signature_mode: SignatureMode::Disabled,
            mac_team: MacTeamPolicy::Disabled,
            ..TrustPolicy::default()
        });
    cfg.bundle_id = bundle_id.to_owned();
    cfg.install_on_quit = install_on_quit;
    MacPlatform::from_bundle(
        exe,
        cfg,
        MacUpdateConfig {
            skip_gatekeeper: true,
            ..MacUpdateConfig::default()
        },
        None,
        Arc::new(MemoryUpdateStore::default()),
        Arc::new(DefaultHooks),
    )
    .expect("construct MacPlatform")
}

fn setup_case(
    root: &Path,
    tag: &str,
    app_dir_name: &str,
    bundle_id: &str,
    exe_name: &str,
    v1_app: &str,
    v2_spec: Option<&ProbeSpec<'_>>,
) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let updates = root.join(format!("u-{tag}"));
    let stage = updates.join(format!("ready-{tag}"));
    std::fs::create_dir_all(&stage).unwrap();
    let dest = root.join(app_dir_name);
    let staged = stage.join(app_dir_name);
    build_probe_app(
        &dest,
        bundle_id,
        exe_name,
        &spec(v1_app, "1.0.0", "happy", 0),
    );
    if let Some(s) = v2_spec {
        build_probe_app(&staged, bundle_id, exe_name, s);
    }
    (updates, stage, dest, staged)
}

#[test]
fn macos_happy_path_rename_swap_posix_spawn_mgr_and_fallback_swap() {
    let sb = SandboxGuard::new("mac-happy");
    let root = sb.path();
    let updates = root.join("updates");
    let ready_receipt_dir = root.join("ready-receipts");
    let ready_stage_dir = updates.join("ready-stage");
    std::fs::create_dir_all(&ready_receipt_dir).unwrap();
    std::fs::create_dir_all(&ready_stage_dir).unwrap();

    let (bundle_id, exe_name) = ("app.rune-probe", "rune-probe-gui");
    let dest = root.join("RuneProbe.app");
    let staged = ready_stage_dir.join("RuneProbe.app");
    let old_exe = build_probe_app(
        &dest,
        bundle_id,
        exe_name,
        &spec("rune-probe", "1.0.0", "happy", 0),
    );
    let staged_exe = build_probe_app(
        &staged,
        bundle_id,
        exe_name,
        &spec("rune-probe", "2.0.0", "happy", 0),
    );

    let mut parent = spawn_sleeper(&old_exe, "50");
    let args = apply_args(
        parent.id(),
        dest.clone(),
        staged,
        ready_stage_dir.clone(),
        exe_name,
        "2.0.0",
        "a",
        updates.clone(),
    );
    let mut helper = ChildGuard::new(
        Command::new(&staged_exe)
            .args(build_macos_apply_argv(&args))
            .env(READY_DIR_ENV, &ready_receipt_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn --apply-update helper"),
    );

    let status = wait_child_timeout(helper.child_mut().unwrap(), Duration::from_secs(10))
        .expect("wait helper")
        .expect("helper must finish within 10s");
    assert!(status.success(), "happy-path helper exited {status}");
    wait_child_timeout(parent.child_mut().unwrap(), Duration::from_secs(2)).ok();

    assert_eq!(bundle_info(&dest).unwrap().version, "2.0.0");
    let timing: rune_json::Value =
        rune_json::parse_owned(&std::fs::read_to_string(updates.join("apply-timing.json")).unwrap())
            .unwrap();
    assert_eq!(timing["ok"].as_bool(), Some(true));
    assert_eq!(timing["swapped_via"].as_str(), Some(STRATEGY_RENAME_SWAP));
    assert_eq!(timing["launched_via"].as_str(), Some("posix_spawn"));
    for mark in [
        "helper.old_exited",
        "helper.swapped",
        "helper.ready_main",
        "helper.ready_frame",
        "helper.ls_registered",
    ] {
        assert!(
            timing["marks_delta_us"][mark].as_u64().is_some(),
            "missing timing mark {mark}"
        );
    }

    let receipt_path =
        poll_ready_receipt(&ready_receipt_dir, bundle_id, None, Duration::from_secs(2))
            .expect("RUNE_READY_DIR receipt written by replacement");
    assert!(
        std::fs::read_to_string(receipt_path)
            .unwrap()
            .contains("\"2.0.0\"")
    );
    let installed = read_installed_receipt(&updates).expect("installed-bundle.json");
    assert_eq!(installed.version, "2.0.0");
    assert!(!ready_stage_dir.exists(), "ready_dir cleaned up");

    // Verify 3-step fallback swap + place-new failure recovery + 3-step rollback via FaultSite.
    let (fb_live, fb_v2, fb_v3) = (
        root.join("Fb.app"),
        root.join("Fb2.app"),
        root.join("Fb3.app"),
    );
    for (p, v) in [(&fb_live, "1.0.0"), (&fb_v2, "2.0.0"), (&fb_v3, "3.0.0")] {
        std::fs::create_dir_all(p.join("Contents")).unwrap();
        std::fs::write(p.join("Contents/ver"), v).unwrap();
    }
    let plan_fail = FaultPlan::default()
        .with_rule(
            FaultSite::Custom(FAULT_SWAP_EXCHANGE.to_owned()),
            FaultAction::Fail("ENOTSUP".to_owned()),
        )
        .with_rule(
            FaultSite::Custom(FAULT_SWAP_THREE_STEP_PLACE_NEW.to_owned()),
            FaultAction::Fail("place fail".to_owned()),
        );
    with_fault_plan(plan_fail, || {
        let mut tx = BundleTx::new(&fb_live);
        tx.acquire_lock(false).unwrap();
        assert!(tx.swap(&fb_v2).is_err());
        assert_eq!(tx.state(), TxState::Failed);
    });
    assert_eq!(
        std::fs::read_to_string(fb_live.join("Contents/ver")).unwrap(),
        "1.0.0"
    );

    let plan_fb = FaultPlan::default()
        .with_rule(
            FaultSite::Custom(FAULT_SWAP_EXCHANGE.to_owned()),
            FaultAction::Fail("ENOTSUP".to_owned()),
        )
        .with_rule(
            FaultSite::Custom(FAULT_ROLLBACK_RENAME.to_owned()),
            FaultAction::Fail("ENOTSUP".to_owned()),
        );
    with_fault_plan(plan_fb, || {
        let mut tx = BundleTx::new(&fb_live);
        tx.acquire_lock(false).unwrap();
        assert_eq!(tx.swap(&fb_v3).unwrap().strategy, STRATEGY_RENAME_FALLBACK);
        assert_eq!(
            std::fs::read_to_string(fb_live.join("Contents/ver")).unwrap(),
            "3.0.0"
        );
        tx.rollback().unwrap();
        assert_eq!(tx.state(), TxState::RolledBack);
    });
    assert_eq!(
        std::fs::read_to_string(fb_live.join("Contents/ver")).unwrap(),
        "1.0.0"
    );
}

#[test]
fn macos_pre_m_corrupt_macho_and_posix_spawn_fallback_or_rollback() {
    let sb = SandboxGuard::new("mac-pre-m");
    let root = sb.path();
    let exe = "rune-pre-m";

    // Part A: injected posix_spawn fault -> enters NSWorkspace fallback (committing v2 if
    // Launch Services returns a live PID that survives 250ms, or atomically rolling back to v1
    // in non-AppKit / headless Launch Services environments).
    let v2_a = spec("rune-pre-m", "2.0.0", "happy", 1_500);
    let (u_a, s_a, d_a, st_a) = setup_case(
        root,
        "a",
        "FallbackApp.app",
        "app.rune-pre-m",
        exe,
        "rune-pre-m",
        Some(&v2_a),
    );
    let plan_a = FaultPlan::default().with_rule(
        FaultSite::Custom(FAULT_MAC_POSIX_SPAWN_ERROR.to_owned()),
        FaultAction::Fail("EPERM".to_owned()),
    );
    let args_a = apply_args(0, d_a.clone(), st_a, s_a, exe, "2.0.0", "b", u_a.clone());
    let code_a = with_fault_plan(plan_a, || {
        run_supervisor(&args_a, &fast_supervisor_opts(2_000, 1_000), None)
    });
    let timing_a: rune_json::Value =
        rune_json::parse_owned(&std::fs::read_to_string(u_a.join("apply-timing.json")).unwrap())
            .unwrap();
    assert!(timing_a["marks_delta_us"]["helper.asn_cleared"].as_u64().is_some());
    assert!(timing_a["marks_delta_us"]["helper.ls_registered"].as_u64().is_some());
    if code_a == 0 {
        assert_eq!(bundle_info(&d_a).unwrap().version, "2.0.0");
        assert_eq!(timing_a["launched_via"].as_str(), Some("nsworkspace_fallback"));
    } else {
        assert_eq!(code_a, 1);
        assert_eq!(bundle_info(&d_a).unwrap().version, "1.0.0");
        assert!(timing_a["marks_delta_us"]["helper.rolled_back"].as_u64().is_some());
        assert!(receipt::take_apply_failure(&u_a).unwrap().contains("2.0.0"));
    }
    // Part B: corrupt Mach-O -> posix_spawn ENOEXEC -> NSWorkspace fails -> atomic rollback to v1.
    let (u_b, s_b, d_b, st_b) = setup_case(
        root,
        "b",
        "CorruptApp.app",
        "app.rune-corrupt",
        exe,
        "rune-corrupt",
        None,
    );
    std::fs::create_dir_all(st_b.join("Contents/MacOS")).unwrap();
    write_info_plist(&st_b, "app.rune-corrupt", "2.1.0", exe);
    let bad_exe = st_b.join("Contents/MacOS").join(exe);
    std::fs::write(&bad_exe, b"NOT_A_VALID_MACHO_EXECUTABLE_PAYLOAD").unwrap();
    std::fs::set_permissions(&bad_exe, std::fs::Permissions::from_mode(0o755)).unwrap();

    let args_b = apply_args(0, d_b.clone(), st_b, s_b, exe, "2.1.0", "c", u_b.clone());
    assert_eq!(
        run_supervisor(&args_b, &fast_supervisor_opts(800, 800), None),
        1
    );
    assert_eq!(bundle_info(&d_b).unwrap().version, "1.0.0");
    assert!(receipt::take_apply_failure(&u_b).unwrap().contains("2.1.0"));
}

#[test]
fn macos_post_m_pre_r_crash_and_hang_kqueue_watchdog_rollback() {
    let sb = SandboxGuard::new("mac-post-m");
    let root = sb.path();
    let exe = "rune-watchdog";
    let opts = fast_supervisor_opts(2_000, 500);

    // Part A: crash after 'M' before 'R' -> immediate rollback (no NSWorkspace retry).
    let v2_crash = spec("rune-crash", "2.0.0-crash", "crash_after_g_before_r", 0);
    let (u_c, s_c, d_c, st_c) = setup_case(
        root,
        "crash",
        "CrashApp.app",
        "app.rune-crash",
        exe,
        "rune-crash",
        Some(&v2_crash),
    );
    let a_c = apply_args(
        0,
        d_c.clone(),
        st_c,
        s_c,
        exe,
        "2.0.0-crash",
        "d",
        u_c.clone(),
    );
    assert_eq!(run_supervisor(&a_c, &opts, None), 1);
    assert_eq!(bundle_info(&d_c).unwrap().version, "1.0.0");
    assert!(
        receipt::take_apply_failure(&u_c)
            .unwrap()
            .contains("2.0.0-crash")
    );
    let t_c: rune_json::Value =
        rune_json::parse_owned(&std::fs::read_to_string(u_c.join("apply-timing.json")).unwrap())
            .unwrap();
    assert_eq!(t_c["ok"].as_bool(), Some(false));
    assert!(t_c["marks_delta_us"]["helper.ready_main"].as_u64().is_some());
    assert!(t_c["marks_delta_us"]["helper.rolled_back"].as_u64().is_some());

    // Part B: hang after 'M' ignoring SIGTERM -> kqueue watchdog SIGTERM->150ms->SIGKILL->rollback.
    let v2_hang = spec(
        "rune-hang",
        "2.0.0-hang",
        "hang_after_g_before_r:ignore_sigterm",
        0,
    );
    let (u_h, s_h, d_h, st_h) = setup_case(
        root,
        "hang",
        "HangApp.app",
        "app.rune-hang",
        exe,
        "rune-hang",
        Some(&v2_hang),
    );
    let a_h = apply_args(
        0,
        d_h.clone(),
        st_h,
        s_h,
        exe,
        "2.0.0-hang",
        "e",
        u_h.clone(),
    );
    let t0 = now();
    assert_eq!(run_supervisor(&a_h, &opts, None), 1);
    assert!(now().saturating_duration_since(t0) < Duration::from_secs(6));
    assert_eq!(bundle_info(&d_h).unwrap().version, "1.0.0");
    assert!(
        receipt::take_apply_failure(&u_h)
            .unwrap()
            .contains("timed out")
    );
}

#[test]
fn macos_stale_sibling_gui_sweep_preserves_cli_and_other_bundles() {
    let sb = SandboxGuard::new("mac-siblings");
    let root = sb.path();
    let (dest, old_b, other_b) = (
        root.join("Primary.app"),
        root.join(".Primary.app.old"),
        root.join("Other.app"),
    );
    let primary_gui = build_probe_app(
        &dest,
        "app.primary",
        "primary-gui",
        &spec("primary", "1.0.0", "happy", 0),
    );
    std::fs::create_dir_all(dest.join("Contents/Resources")).unwrap();
    let sidecar_cli = dest.join("Contents/Resources/opencode-cli");
    stamp_probe_binary(
        Path::new(PROBE_BIN),
        &sidecar_cli,
        &spec("cli", "1.0.0", "happy", 0),
    )
    .unwrap();
    let other_gui = build_probe_app(
        &other_b,
        "app.other",
        "primary-gui",
        &spec("other", "1.0.0", "happy", 0),
    );
    std::fs::create_dir_all(old_b.join("Contents/MacOS")).unwrap();

    let mut stale_gui = spawn_sleeper(&primary_gui, "5000");
    let mut cli_proc = spawn_sleeper(&sidecar_cli, "5000");
    let mut other_proc = spawn_sleeper(&other_gui, "5000");
    std::thread::sleep(Duration::from_millis(40));

    let killed = terminate_stale_siblings(
        0,
        &dest,
        &old_b,
        Path::new("Contents/MacOS/primary-gui"),
        &["primary-gui".to_owned()],
        &["opencode-cli".to_owned()],
    );
    assert_eq!(killed, 1);
    assert!(
        wait_child_timeout(stale_gui.child_mut().unwrap(), Duration::from_secs(2))
            .unwrap()
            .is_some()
    );
    assert!(
        cli_proc.child_mut().unwrap().try_wait().unwrap().is_none(),
        "CLI sidecar must survive"
    );
    assert!(
        other_proc
            .child_mut()
            .unwrap()
            .try_wait()
            .unwrap()
            .is_none(),
        "other bundle must survive"
    );
}

#[test]
fn macos_apfs_fclonefileat_cow_quarantine_strip_and_install_lock() {
    let sb = SandboxGuard::new("mac-apfs-lock");
    let root = sb.path();

    // 1. APFS CoW clone + com.apple.quarantine strip + mode normalization.
    let (src_path, dst_path) = (root.join("src.bin"), root.join("cloned.bin"));
    std::fs::write(&src_path, b"apfs-cow-payload-0123456789abcdef").unwrap();
    assert!(
        Command::new("/usr/bin/xattr")
            .args(["-w", "com.apple.quarantine", "0081;00000000;Test;"])
            .arg(&src_path)
            .status()
            .unwrap()
            .success()
    );
    let src_file = std::fs::File::open(&src_path).unwrap();
    let cloned = try_clone_regular_file(&src_file, &dst_path, 0o755)
        .unwrap()
        .expect("APFS clone");
    drop(cloned);
    assert_eq!(
        std::fs::read(&dst_path).unwrap(),
        b"apfs-cow-payload-0123456789abcdef"
    );
    assert_eq!(
        std::fs::metadata(&dst_path).unwrap().permissions().mode() & 0o777,
        0o755
    );
    assert!(
        !Command::new("/usr/bin/xattr")
            .args(["-p", "com.apple.quarantine"])
            .arg(&dst_path)
            .output()
            .unwrap()
            .status
            .success()
    );

    // 2. FaultSite::Custom("mac_clone") ENOTSUP cleans up partial dst and returns Ok(None).
    let fb_dst = root.join("fallback.bin");
    std::fs::write(&fb_dst, b"partial-leftover").unwrap();
    let plan = FaultPlan::default().with_rule(
        FaultSite::Custom(FAULT_MAC_CLONE.to_owned()),
        FaultAction::Fail("ENOTSUP".to_owned()),
    );
    with_fault_plan(plan, || {
        assert!(
            try_clone_regular_file(&src_file, &fb_dst, 0o644)
                .unwrap()
                .is_none()
        )
    });
    assert!(
        !fb_dst.exists(),
        "partial dst must be removed on clone fallback"
    );

    // 3. Persistent sibling InstallLock exclusivity without unlink on drop.
    let app = root.join("LockTest.app");
    std::fs::create_dir_all(app.join("Contents")).unwrap();
    let lock1 = InstallLock::acquire(&app, false).expect("first lock");
    let lock_path = lock1.path().to_path_buf();
    assert!(InstallLock::acquire(&app, false).is_err());
    drop(lock1);
    assert!(lock_path.exists());
    let _lock2 = InstallLock::acquire(&app, false).expect("re-acquire after release");

    // 4. Native binary bplist00 Info.plist parsing (zero subprocesses).
    write_info_plist(&app, "app.rune.bplist", "3.4.5", "rune-bin");
    let plist_path = app.join("Contents/Info.plist");
    assert!(
        Command::new("/usr/bin/plutil")
            .args(["-convert", "binary1"])
            .arg(&plist_path)
            .status()
            .unwrap()
            .success()
    );
    assert!(std::fs::read(&plist_path).unwrap().starts_with(b"bplist00"));
    assert_eq!(
        read_plist_identity(&app).unwrap(),
        ("app.rune.bplist".to_owned(), "3.4.5".to_owned())
    );
}

#[test]
fn macos_cjk_bundle_path_install_on_quit_and_ready_adoption() {
    let sb = SandboxGuard::new("mac-cjk");
    let root = sb.path();
    let updates = root.join("updates");
    let app_dir = root.join("日本語 アプリ.app");
    let (bundle_id, exe) = ("app.rune.cjk", "rune-cjk");

    let exe_v1 = build_probe_app(
        &app_dir,
        bundle_id,
        exe,
        &spec("rune-cjk", "1.0.0", "happy", 0),
    );
    let v2_app = root.join("build-v2/日本語 アプリ.app");
    build_probe_app(
        &v2_app,
        bundle_id,
        exe,
        &spec("rune-cjk", "2.0.0", "happy", 0),
    );
    let zip_path = root.join("v2.zip");
    make_zip(&v2_app, &zip_path);
    let zip_sha = sha256_file(&zip_path);

    let plat1 = make_mac_platform(&exe_v1, bundle_id, "Rune CJK", &updates, true);
    assert!(plat1.supports_install_on_quit() && plat1.installs_on_quit());
    plat1
        .stage_local_zip("2.0.0", &zip_sha, &zip_path)
        .expect("stage CJK zip");
    assert!(plat1.has_staged() && read_staged_receipt(&updates).is_some());

    // Version mismatch must be rejected even on full verification (not only verify_quick).
    assert!(
        plat1
            .stage_local_zip("9.9.9-wrong", &zip_sha, &zip_path)
            .is_err()
    );

    // Fresh MacPlatform adopts persisted staged-bundle.json and respects InstallLock in supervisor.
    let plat2 = make_mac_platform(&exe_v1, bundle_id, "Rune CJK", &updates, true);
    assert!(plat2.adopt_persisted_stage("2.0.0", &zip_sha).unwrap());
    let quit_args = plat2.build_handoff_args(false, 0).unwrap();
    assert!(!quit_args.relaunch);
    let app_parent_lock = InstallLock::lock_path_for(&app_dir).unwrap();
    // 1. BundleTx::acquire_lock contends on the same destination-directory flock as run_supervisor
    //    and apply_sync while creating zero dotfiles beside the .app bundle.
    {
        let mut tx = BundleTx::new(&app_dir);
        tx.acquire_lock(false).expect("BundleTx DestDirLock");
        assert_eq!(
            run_supervisor(&quit_args, &SupervisorOptions::default(), None),
            1,
            "run_supervisor must contend with BundleTx::acquire_lock"
        );
        let other_updates = root.join("updates-admin-2");
        let plat_other = make_mac_platform(&exe_v1, bundle_id, "Rune CJK", &other_updates, false);
        plat_other
            .stage_local_zip("2.0.0", &zip_sha, &zip_path)
            .unwrap();
        assert!(
            plat_other.apply_sync().is_err(),
            "apply_sync from a distinct updates_dir must contend with BundleTx DestDirLock"
        );
        // Unrelated sibling bundle in the exact same parent directory must NEVER contend,
        // while a fallback parent-LOCK_EX acquisition MUST contend with normal LOCK_SH holders.
        let sibling_app = root.join("SiblingApp.app");
        let _sibling_lock = rune_update::tx::macos::DestDirLock::acquire(&sibling_app, false)
            .expect("distinct bundle in same parent dir must not contend on DestDirLock");
        let ro_lock_dir = root.join("ro-lock-dir");
        std::fs::create_dir_all(&ro_lock_dir).unwrap();
        std::fs::set_permissions(&ro_lock_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        assert!(
            rune_update::tx::macos::DestDirLock::acquire_with_lock_dir(
                &app_dir,
                &ro_lock_dir,
                false
            )
            .is_err(),
            "fallback parent LOCK_EX must contend while normal LOCK_SH holder is active"
        );
        std::fs::set_permissions(&ro_lock_dir, std::fs::Permissions::from_mode(0o755)).ok();
        assert!(
            !InstallLock::lock_path_for(&sibling_app).unwrap().exists(),
            "sibling DestDirLock must leave zero lock dotfiles in parent dir"
        );
    }
    // Reverse direction: fallback parent LOCK_EX held -> normal path LOCK_SH must contend.
    {
        let ro_lock_dir = root.join("ro-lock-dir");
        std::fs::set_permissions(&ro_lock_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let fb_lock = rune_update::tx::macos::DestDirLock::acquire_with_lock_dir(
            &app_dir,
            &ro_lock_dir,
            false,
        )
        .expect("fallback parent LOCK_EX succeeds when idle");
        assert!(
            rune_update::tx::macos::DestDirLock::acquire(&app_dir, false).is_err(),
            "normal DestDirLock must contend while fallback parent LOCK_EX is held"
        );
        drop(fb_lock);
        std::fs::set_permissions(&ro_lock_dir, std::fs::Permissions::from_mode(0o755)).ok();
    }
    assert!(
        !app_parent_lock.exists(),
        "BundleTx / run_supervisor / apply_sync must leave zero lock dotfiles beside .app"
    );
    assert_eq!(bundle_info(&app_dir).unwrap().version, "1.0.0");
    assert_eq!(
        run_supervisor(&quit_args, &SupervisorOptions::default(), None),
        0
    );
    assert!(
        !app_parent_lock.exists(),
        "run_supervisor must leave zero lock dotfiles beside the .app bundle"
    );
    assert_eq!(bundle_info(&app_dir).unwrap().version, "2.0.0");
    assert!(read_staged_receipt(&updates).is_none());
    assert_eq!(
        plat2.check().unwrap(),
        Some(Target::Installed("2.0.0".to_owned()))
    );

    // AppTranslocation paths must fail check_replaceable (-> Target::External).
    assert!(
        check_replaceable(
            Path::new("/private/var/folders/xx/AppTranslocation/UUID/d/Rune.app"),
            "Rune CJK"
        )
        .is_err()
    );
}

#[test]
#[ignore = "air hardware tier: mounts a temporary APFS DMG volume and benchmarks warm posix_spawn"]
fn air_hardware_dmg_volume_notarized_spctl_and_warm_bench() {
    let sb = SandboxGuard::new("mac-air-hw");
    let root = sb.path();
    let (dmg_path, mount_dir) = (root.join("rune-hw-test.dmg"), root.join("mnt"));
    std::fs::create_dir_all(&mount_dir).unwrap();
    let mut dmg_guard = DmgMountGuard {
        dmg_path: dmg_path.clone(),
        mount_dir: mount_dir.clone(),
        attached: false,
    };

    let mk = Command::new("/usr/bin/hdiutil")
        .args([
            "create",
            "-fs",
            "APFS",
            "-size",
            "64m",
            "-volname",
            "RuneUpdHW",
            "-ov",
        ])
        .arg(&dmg_path)
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(mk.success(), "hdiutil create failed");
    let at = Command::new("/usr/bin/hdiutil")
        .args(["attach", "-nobrowse", "-mountpoint"])
        .arg(&mount_dir)
        .arg(&dmg_path)
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(at.success(), "hdiutil attach failed");
    dmg_guard.attached = true;

    // 1. Cross-volume staging root selection & EXDEV -> ditto move_bundle.
    let (bundle_id, exe) = ("app.rune.hw", "rune-hw");
    let dmg_app = mount_dir.join("HwApp.app");
    let dmg_exe = build_probe_app(
        &dmg_app,
        bundle_id,
        exe,
        &spec("rune-hw", "1.0.0", "happy", 0),
    );
    let plat = make_mac_platform(
        &dmg_exe,
        bundle_id,
        "Rune HW",
        &root.join("updates-tmp"),
        false,
    );
    let chosen_root = plat.stage_root();
    assert_eq!(
        chosen_root.parent(),
        Some(mount_dir.canonicalize().unwrap().as_path())
    );
    assert!(
        chosen_root
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with(".rune-hw.updates-")
    );

    let (cross_src, cross_dst) = (
        root.join("CrossVol.app"),
        mount_dir.join("CrossVolMoved.app"),
    );
    build_probe_app(
        &cross_src,
        bundle_id,
        exe,
        &spec("rune-hw", "1.1.0", "happy", 0),
    );
    move_bundle(&cross_src, &cross_dst).expect("EXDEV -> ditto cross-volume move");
    assert!(cross_dst.exists() && !cross_src.exists());

    // 2. Real codesign verify + TeamId/spctl policy rejection + 1-byte tamper rejection.
    verify_bundle(&cross_dst, bundle_id, &MacTeamPolicy::Disabled, false)
        .expect("ad-hoc codesign passes");
    assert!(
        verify_bundle(
            &cross_dst,
            bundle_id,
            &MacTeamPolicy::TeamId("5NZ4Q7NXJ4".to_owned()),
            true
        )
        .is_err()
    );
    let mut tampered = std::fs::read(cross_dst.join("Contents/MacOS").join(exe)).unwrap();
    let mid = tampered.len() / 2;
    tampered[mid] ^= 0xff;
    std::fs::write(cross_dst.join("Contents/MacOS").join(exe), tampered).unwrap();
    assert!(verify_bundle(&cross_dst, bundle_id, &MacTeamPolicy::Disabled, false).is_err());

    // 3. --stage-warm + F_RDADVISE + posix_spawn -> 'M' latency benchmark.
    let exe_rel = Path::new("Contents/MacOS").join(exe);
    warm_staged_bundle(&dmg_app, &exe_rel, &[]);
    let (warmed_bytes, files_advised) =
        warm_bundle_sync(&dmg_app, &exe_rel, None, &WarmConfig::default());
    assert!(warmed_bytes > 0 && files_advised >= 1);

    let plan = SpawnPlan {
        dest: &dmg_app,
        exe_rel: &exe_rel,
        args: &[],
        wait_pid: 0,
        no_activate: true,
        warmed: true,
        legacy_env_prefix: None,
        main_timeout: Duration::from_secs(3),
        first_frame_timeout: Duration::from_secs(3),
    };
    let t0 = now();
    let (mut child, mut pipe) = spawn_direct(&plan).expect("warm posix_spawn");
    wait_for_main(&mut child, &mut pipe).expect("receive 'M'");
    let m_ms = now().saturating_duration_since(t0).as_secs_f64() * 1_000.0;
    wait_for_first_frame(&mut child, &mut pipe).expect("receive 'R'");
    let r_ms = now().saturating_duration_since(t0).as_secs_f64() * 1_000.0;
    assert!(terminate_and_reap(&mut child));
    eprintln!(
        "[air_hw_bench] warmed={warmed_bytes}B ({files_advised} files) posix_spawn->'M'={m_ms:.2}ms 'R'={r_ms:.2}ms"
    );
    assert!(
        m_ms < 500.0,
        "warmed posix_spawn -> 'M' unexpectedly slow: {m_ms:.2}ms"
    );
    drop(dmg_guard);
}
