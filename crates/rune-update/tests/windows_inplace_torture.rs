//! Real-OS Windows integration torture suite for `SwapMode::InPlace`, cold holder diagnostics,
//! pinned-root post-launch crash rollback, and bounded `.ready-*` pileup cleanup.
//!
//! 1. Live Win32 directory handles pinned on `root` AND `root\i18n` with full
//!    `supervisor::run_apply_args` + relaunch.
//! 2. Post-launch crash (`crash_before_m`) rollback into a pinned `root`.
//! 3. Live `share_mode(0)` external child-process holder `[Win32 32: ERROR_SHARING_VIOLATION]`
//!    diagnostic via dynamic `rstrtmgr.dll` + ToolHelp32.
//! 4. 4-bundle `.ready-*` pileup + drained `InPlace` shell + displaced-stage cleanup.

#![cfg(all(windows, feature = "test-hooks"))]
#![forbid(unsafe_code)]

mod support;

use std::fs::OpenOptions;
use std::os::windows::fs::OpenOptionsExt as _;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use rune_update::{
    apply::WindowsApplyArgs,
    handoff::windows::PublishFailure,
    store::MemoryUpdateStore,
    tx::windows::{format_publish_error, is_dir_hold_error, publish_inplace},
    windows::{
        beside, bundle, receipt,
        supervisor::{self, SupervisorConfig},
        sweep,
    },
};

use support::probe_builder::{ProbeSpec, patch_stamp_in_place, stamp_probe_binary};
use support::proc_inspect::kill_and_reap;

fn probe_bin() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_rune-update-probe"))
}

fn thin_probe_bin() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_rune-update-thin-probe"))
}

fn probe_shim_dll() -> &'static Path {
    Path::new(env!("RUNE_UPDATE_PROBE_SHIM_DLL"))
}

fn pin_directory(dir: &Path) -> std::fs::File {
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir)
        .expect("pin Win32 directory handle")
}

fn stamp_single_mode(dst: &Path, app: &str, version: &str, mode: &str) {
    let spec = ProbeSpec {
        app,
        version,
        channel: "dev",
        mode,
        extra_u64: 0,
    };
    stamp_probe_binary(probe_bin(), dst, &spec).expect("stamp single probe");
}

fn stamp_thin_dll(dst: &Path, spec: &ProbeSpec<'_>) {
    let mut bytes = std::fs::read(probe_shim_dll()).expect("read probe_shim_dll.dll");
    patch_stamp_in_place(&mut bytes, spec).expect("patch DLL ProbeStampSlot");
    let needle: Vec<u8> = "0.0.1-probe-dll"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let mut repl_u16: Vec<u16> = spec.version.encode_utf16().collect();
    assert!(repl_u16.len() < 32);
    repl_u16.resize(32, 0);
    let repl: Vec<u8> = repl_u16.into_iter().flat_map(u16::to_le_bytes).collect();
    let (mut replaced, mut pos) = (0usize, 0usize);
    while pos + 64 <= bytes.len() {
        let Some(rel) = bytes[pos..]
            .windows(needle.len())
            .position(|w| w == needle.as_slice())
        else {
            break;
        };
        let at = pos + rel;
        bytes[at..at + 64].copy_from_slice(&repl);
        replaced += 1;
        pos = at + 64;
    }
    assert!(replaced >= 2, "patched {replaced}");
    dst.parent()
        .map(std::fs::create_dir_all)
        .transpose()
        .unwrap();
    std::fs::write(dst, bytes).expect("write stamped thin DLL");
}

fn create_thin_bundle(dir: &Path, exe: &str, dll: &str, version: &str) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::copy(thin_probe_bin(), dir.join(exe)).unwrap();
    let spec = ProbeSpec {
        app: "rune-thin-probe",
        version,
        channel: "dev",
        mode: "happy",
        extra_u64: 0,
    };
    stamp_thin_dll(&dir.join(dll), &spec);
}

fn run_version(exe: &Path) -> String {
    let out = Command::new(exe)
        .arg("--version")
        .output()
        .expect("run --version");
    assert!(out.status.success(), "{} --version failed", exe.display());
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn isolated_cfg(tag: &str) -> SupervisorConfig {
    #[cfg(feature = "win-install")]
    return SupervisorConfig {
        registry_base: Some(format!(
            r"Software\RuneUpdateTest\inplace-{tag}-{}",
            std::process::id()
        )),
        ..Default::default()
    };
    #[cfg(not(feature = "win-install"))]
    {
        let _ = tag;
        SupervisorConfig::default()
    }
}

fn mk_apply_args(
    root: &Path,
    staged: &Path,
    exe: &str,
    version: &str,
    updates: &Path,
    cwd: &Path,
    relaunch: bool,
) -> WindowsApplyArgs {
    WindowsApplyArgs {
        wait: 0,
        root: root.to_path_buf(),
        staged: staged.to_path_buf(),
        exe: exe.to_owned(),
        version: version.to_owned(),
        sha256: "3".repeat(64),
        updates: updates.to_path_buf(),
        cwd: cwd.to_path_buf(),
        relaunch,
        rest: Vec::new(),
    }
}

fn spawn_quiet(exe: &Path, args: &[&str]) -> Child {
    Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn child")
}

#[test]
fn windows_pinned_root_and_subdir_inplace_swap_and_relaunch() {
    let sandbox = support::unique_sandbox("win-inplace-pinned");
    let root = sandbox.join("PinnedApp");
    let updates = sandbox.join("updates");
    let exe_name = "pinned-app.exe";
    std::fs::create_dir_all(root.join("i18n")).unwrap();
    std::fs::create_dir_all(&updates).unwrap();

    stamp_single_mode(&root.join(exe_name), "pinned-app", "1.0.0", "happy");
    std::fs::write(root.join("i18n").join("en.json"), b"{\"v\":1}").unwrap();
    std::fs::write(root.join("install.json"), br#"{"app":"pinned"}"#).unwrap();

    let staged = beside(&root, &format!("ready-{}-{}-1", "c".repeat(64), std::process::id()));
    std::fs::create_dir_all(staged.join("i18n")).unwrap();
    stamp_single_mode(&staged.join(exe_name), "pinned-app", "2.0.0", "happy");
    std::fs::write(staged.join("i18n").join("en.json"), b"{\"v\":2}").unwrap();

    // Hold real Win32 directory handles (without FILE_SHARE_DELETE) on BOTH root and root\i18n
    // across the entire supervisor publish + relaunch cycle.
    let pin_root = pin_directory(&root);
    let pin_i18n = pin_directory(&root.join("i18n"));
    assert!(is_dir_hold_error(
        &std::fs::rename(&root, beside(&root, "probe-rename")).unwrap_err()
    ));
    assert!(is_dir_hold_error(
        &std::fs::rename(root.join("i18n"), root.join("i18n-probe")).unwrap_err()
    ));

    let cfg = isolated_cfg("pinned");
    let args = mk_apply_args(&root, &staged, exe_name, "2.0.0", &updates, &sandbox, true);
    assert_eq!(supervisor::run_apply_args(&args, &cfg), 0);

    // Keep handles live until AFTER assertions verify the flat layout updated in place.
    assert_eq!(run_version(&root.join(exe_name)), "pinned-app 2.0.0 (dev)");
    assert_eq!(
        std::fs::read(root.join("i18n").join("en.json")).unwrap(),
        b"{\"v\":2}"
    );
    assert_eq!(
        std::fs::read(root.join("install.json")).unwrap(),
        br#"{"app":"pinned"}"#
    );
    assert!(!staged.exists(), "drained staged dir must be removed");
    let log_text = std::fs::read_to_string(updates.join("apply.log")).unwrap();
    assert!(
        log_text.contains("2.0.0 is in place (in-place-fallback)"),
        "apply.log: {log_text}"
    );

    drop(pin_i18n);
    drop(pin_root);
    std::fs::remove_dir_all(&sandbox).ok();
}

#[test]
fn windows_post_launch_crash_rollback_into_pinned_root() {
    let sandbox = support::unique_sandbox("win-inplace-rollback");
    let root = sandbox.join("CrashApp");
    let updates = sandbox.join("updates");
    let exe_name = "crash-app.exe";
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&updates).unwrap();

    stamp_single_mode(&root.join(exe_name), "crash-app", "1.0.0", "happy");
    let staged = beside(&root, &format!("ready-{}-{}-1", "d".repeat(64), std::process::id()));
    std::fs::create_dir_all(&staged).unwrap();
    stamp_single_mode(&staged.join(exe_name), "crash-app", "2.0.0", "crash_before_m");

    let pin_root = pin_directory(&root);
    let cfg = isolated_cfg("rollback");
    let args = mk_apply_args(&root, &staged, exe_name, "2.0.0", &updates, &sandbox, true);
    assert_eq!(supervisor::run_apply_args(&args, &cfg), 1);

    assert_eq!(run_version(&root.join(exe_name)), "crash-app 1.0.0 (dev)");
    let log_text = std::fs::read_to_string(updates.join("apply.log")).unwrap();
    assert!(
        log_text.contains("2.0.0 is in place (in-place-fallback)"),
        "apply.log: {log_text}"
    );
    assert!(
        log_text.contains("rollback restored previous install"),
        "apply.log: {log_text}"
    );
    assert!(updates.join(receipt::APPLY_ERROR_FILE).is_file());
    assert!(updates.join(receipt::LEGACY_APPLY_FAILED_FILE).is_file());

    drop(pin_root);
    std::fs::remove_dir_all(&sandbox).ok();
}

#[test]
fn windows_live_share_mode_zero_child_holder_diagnostic() {
    let sandbox = support::unique_sandbox("win-holder-diag");
    let root = sandbox.join("LockedApp");
    let staged = beside(&root, "ready-v2");
    let old_dir = beside(&root, "old-holder");
    let updates = sandbox.join("updates");
    for d in [&root, &staged, &updates] {
        std::fs::create_dir_all(d).unwrap();
    }
    let exe_name = "locked-app.exe";
    let target_exe = root.join(exe_name);
    std::fs::write(&target_exe, b"v1-locked-exe").unwrap();
    std::fs::write(staged.join(exe_name), b"v2-replacement-exe").unwrap();

    let marker = sandbox.join("holder-ready.txt");
    let mut holder = Command::new(probe_bin())
        .arg("--hold-file")
        .arg(&target_exe)
        .arg(&marker)
        .arg("15000")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn external share_mode(0) holder");
    let holder_pid = holder.id();

    let mut ready = false;
    for _ in 0..200 {
        if marker.is_file() {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(ready, "holder child never signaled lock acquisition");

    let (err, status) =
        publish_inplace(&root, &staged, &old_dir, Some(exe_name), None).unwrap_err();
    assert_eq!(status, PublishFailure::Unchanged);
    assert_eq!(err.phase, "evacuate");
    assert_eq!(err.io.raw_os_error(), Some(32));

    let diag = format_publish_error(err.phase, &err.path, &root, exe_name, None, &err.io);
    kill_and_reap(&mut holder);

    assert!(
        diag.starts_with(&format!("evacuate '{exe_name}' blocked:")),
        "diag: {diag}"
    );
    assert!(
        diag.contains("[Win32 32: ERROR_SHARING_VIOLATION]"),
        "diag: {diag}"
    );
    assert!(
        diag.contains(&format!("pid {holder_pid}")) && diag.contains("rune-update-probe.exe"),
        "expected Restart Manager holder pid/name in diag: {diag}"
    );
    let lower = diag.to_ascii_lowercase();
    assert!(!lower.contains("refused"), "diag: {diag}");
    assert!(!lower.contains("timeout"), "diag: {diag}");
    assert!(!lower.contains("timed out"), "diag: {diag}");

    receipt::record_apply_failure(&updates, "2.0.0", &diag);
    let toast = receipt::take_apply_failure(&updates, "1.0.0", None).expect("apply-error toast");
    assert_eq!(
        toast.matches("2.0.0").count(),
        1,
        "toast must not repeat version prefix: {toast}"
    );
    assert!(toast.contains("[Win32 32: ERROR_SHARING_VIOLATION]"));

    std::fs::remove_dir_all(&sandbox).ok();
}

#[test]
fn windows_ready_pileup_bounded_sweep_drained_shell_and_displaced_stage() {
    let sandbox = support::unique_sandbox("win-ready-pileup");
    let root = sandbox.join("PileupApp");
    let updates = sandbox.join("updates");
    std::fs::create_dir_all(&updates).unwrap();
    let (exe_name, dll_name) = ("pileup-app.exe", "pileup-app.dll");
    create_thin_bundle(&root, exe_name, dll_name, "1.0.0");

    let mut exited = spawn_quiet(probe_bin(), &["--version"]);
    let dead_pid = exited.id();
    assert!(exited.wait().expect("reap exited probe").success());
    assert!(bundle::process_gone(dead_pid));

    let sha_a = "a".repeat(64);
    let sha_b = "b".repeat(64);
    let sha_c = "c".repeat(64);
    let sha_d = "d".repeat(64);
    let sha_e = "e".repeat(64);

    let r_v20 = beside(&root, &format!("ready-{sha_a}-{dead_pid}-1"));
    let r_v21 = beside(&root, &format!("ready-{sha_b}-{dead_pid}-2"));
    let r_v22_old = beside(&root, &format!("ready-{sha_c}-{dead_pid}-3"));
    let r_v22_new = beside(&root, &format!("ready-{sha_d}-{dead_pid}-4"));
    let r_drained = beside(&root, &format!("ready-{sha_e}-{dead_pid}-5"));

    create_thin_bundle(&r_v20, exe_name, dll_name, "2.0.0");
    create_thin_bundle(&r_v21, exe_name, dll_name, "2.1.0");
    create_thin_bundle(&r_v22_old, exe_name, dll_name, "2.2.0");
    std::thread::sleep(Duration::from_millis(25));
    create_thin_bundle(&r_v22_new, exe_name, dll_name, "2.2.0");
    // Drained InPlace shell: dead-PID .ready-* directory lacking a regular `<exe>` file.
    std::fs::create_dir_all(r_drained.join("i18n")).unwrap();

    let store = MemoryUpdateStore::default();
    sweep::sweep(
        &root,
        &updates,
        "1.0.0",
        exe_name,
        Some(dll_name),
        &[],
        Some(&store),
        None,
    );

    #[cfg(feature = "win-install")]
    {
        assert!(!r_v20.exists(), "older v2.0.0 ready bundle must be retired");
        assert!(!r_v21.exists(), "older v2.1.0 ready bundle must be retired");
        assert!(
            !r_v22_old.exists(),
            "duplicate older v2.2.0 ready bundle must be retired"
        );
        assert!(
            !r_drained.exists(),
            "drained dead-PID ready shell lacking exe must be retired"
        );
        assert!(
            r_v22_new.is_dir(),
            "single newest highest-version ready bundle must survive"
        );
    }

    // Staging a newer bundle via stage_with_channel immediately retires the displaced ready dir.
    let sha_f = "f".repeat(64);
    let r_v23 = beside(&root, &format!("ready-{sha_f}-{}-6", std::process::id()));
    create_thin_bundle(&r_v23, exe_name, dll_name, "2.3.0");
    receipt::stage_with_channel(
        &root,
        &r_v22_new,
        exe_name,
        Some(dll_name),
        "2.2.0",
        &sha_d,
        Some("dev"),
        &store,
    )
    .expect("stage v2.2.0");
    receipt::stage_with_channel(
        &root,
        &r_v23,
        exe_name,
        Some(dll_name),
        "2.3.0",
        &sha_f,
        Some("dev"),
        &store,
    )
    .expect("stage v2.3.0");
    assert!(
        !r_v22_new.exists(),
        "displaced dead-PID v2.2.0 bundle must be retired on stage_with_channel"
    );
    assert!(r_v23.is_dir(), "new v2.3.0 staged bundle must remain");

    std::fs::remove_dir_all(&sandbox).ok();
}

#[test]
fn windows_ready_sweep_rejects_dll_only_winner_and_caps_unpinned_with_pinned_receipt() {
    let sandbox = support::unique_sandbox("win-ready-capped");
    let root = sandbox.join("CapApp");
    let updates = sandbox.join("updates");
    std::fs::create_dir_all(&updates).unwrap();
    let (exe_name, dll_name) = ("cap-app.exe", "cap-app.dll");
    create_thin_bundle(&root, exe_name, dll_name, "1.0.0");

    let mut exited = spawn_quiet(probe_bin(), &["--version"]);
    let dead_pid = exited.id();
    assert!(exited.wait().expect("reap exited probe").success());
    assert!(bundle::process_gone(dead_pid));

    // Sub-case A: DLL-only drained dir at higher version (2.9.0) MUST NOT win over complete 2.2.0.
    let r_dll_only = beside(&root, &format!("ready-{}-{dead_pid}-1", "1".repeat(64)));
    let r_v21 = beside(&root, &format!("ready-{}-{dead_pid}-2", "2".repeat(64)));
    let r_v22 = beside(&root, &format!("ready-{}-{dead_pid}-3", "3".repeat(64)));
    create_thin_bundle(&r_dll_only, exe_name, dll_name, "2.9.0");
    std::fs::remove_file(r_dll_only.join(exe_name)).unwrap();
    create_thin_bundle(&r_v21, exe_name, dll_name, "2.1.0");
    create_thin_bundle(&r_v22, exe_name, dll_name, "2.2.0");

    let store = MemoryUpdateStore::default();
    sweep::sweep(
        &root,
        &updates,
        "1.0.0",
        exe_name,
        Some(dll_name),
        &[],
        Some(&store),
        None,
    );
    #[cfg(feature = "win-install")]
    {
        assert!(
            !r_dll_only.exists(),
            "DLL-only drained directory must never win retention"
        );
        assert!(!r_v21.exists(), "older v2.1.0 must be retired");
        assert!(r_v22.is_dir(), "complete highest v2.2.0 must survive");
    }

    // Sub-case B: Even with an older pinned stage (1.5.0), extra unpinned dead-PID bundles
    // (2.0.0, 2.1.0) are retired while keeping pinned 1.5.0 + at most 1 highest valid unpinned (2.2.0).
    let r_pinned = beside(&root, &format!("ready-{}-{dead_pid}-4", "4".repeat(64)));
    let r_extra_a = beside(&root, &format!("ready-{}-{dead_pid}-5", "5".repeat(64)));
    let r_extra_b = beside(&root, &format!("ready-{}-{dead_pid}-6", "6".repeat(64)));
    create_thin_bundle(&r_pinned, exe_name, dll_name, "1.5.0");
    create_thin_bundle(&r_extra_a, exe_name, dll_name, "2.0.0");
    create_thin_bundle(&r_extra_b, exe_name, dll_name, "2.1.0");

    sweep::sweep(
        &root,
        &updates,
        "1.0.0",
        exe_name,
        Some(dll_name),
        &[],
        Some(&store),
        Some((&r_pinned, "1.5.0")),
    );
    #[cfg(feature = "win-install")]
    {
        assert!(r_pinned.is_dir(), "pinned stage must survive");
        assert!(r_v22.is_dir(), "single highest valid unpinned v2.2.0 must survive");
        assert!(!r_extra_a.exists(), "extra unpinned v2.0.0 must be retired");
        assert!(!r_extra_b.exists(), "extra unpinned v2.1.0 must be retired");
    }

    std::fs::remove_dir_all(&sandbox).ok();
}

#[test]
fn windows_ready_sweep_total_order_retires_incomparable_cross_channel_prereleases() {
    let sandbox = support::unique_sandbox("win-ready-xchan");
    let root = sandbox.join("XChanApp");
    let updates = sandbox.join("updates");
    std::fs::create_dir_all(&updates).unwrap();
    let (exe_name, dll_name) = ("xchan-app.exe", "xchan-app.dll");
    create_thin_bundle(&root, exe_name, dll_name, "0.0.0-dev-500");

    let mut exited = spawn_quiet(probe_bin(), &["--version"]);
    let dead_pid = exited.id();
    assert!(exited.wait().expect("reap exited probe").success());
    assert!(bundle::process_gone(dead_pid));

    // Incomparable cross-channel prerelease tags (`0.0.0-dev-610` older mtime vs `0.0.0-canary-99`
    // newer mtime) plus an older same-track `0.0.0-dev-600`: total order must keep ONLY ONE
    // surviving bundle (newest mtime across incomparable tracks) and retire all others.
    let r_dev_old = beside(&root, &format!("ready-{}-{dead_pid}-1", "7".repeat(64)));
    let r_dev_new = beside(&root, &format!("ready-{}-{dead_pid}-2", "8".repeat(64)));
    let r_canary = beside(&root, &format!("ready-{}-{dead_pid}-3", "9".repeat(64)));
    create_thin_bundle(&r_dev_old, exe_name, dll_name, "0.0.0-dev-600");
    create_thin_bundle(&r_dev_new, exe_name, dll_name, "0.0.0-dev-610");
    std::thread::sleep(Duration::from_millis(30));
    create_thin_bundle(&r_canary, exe_name, dll_name, "0.0.0-canary-99");

    let store = MemoryUpdateStore::default();
    sweep::sweep(
        &root,
        &updates,
        "0.0.0-dev-500",
        exe_name,
        Some(dll_name),
        &[],
        Some(&store),
        None,
    );

    #[cfg(feature = "win-install")]
    {
        let survivors: Vec<_> = [&r_dev_old, &r_dev_new, &r_canary]
            .into_iter()
            .filter(|p| p.is_dir())
            .collect();
        assert_eq!(
            survivors.len(),
            1,
            "cross-channel incomparable prereleases must cap to 1 survivor, got: {survivors:?}"
        );
        assert!(
            r_canary.is_dir(),
            "newest mtime cross-channel candidate (0.0.0-canary-99) must win tie-break"
        );
        assert!(!r_dev_old.exists() && !r_dev_new.exists());
    }

    std::fs::remove_dir_all(&sandbox).ok();
}

#[test]
fn windows_double_crash_phase2_restore_and_intact_unrelated_stage_preserved() {
    use rune_update::fault::{FaultAction, FaultPlan, FaultSite, with_fault_plan};
    use rune_update::tx::windows::{EVACUATION_COMPLETE_MARKER, FAULT_WIN_INPLACE_MID_POPULATE};
    use rune_update::windows::plain;

    let sandbox = support::unique_sandbox("win-double-crash");

    // 1. Double-crash mid-Phase-2 restore: marker is removed BEFORE draining old_dc so a second
    //    crash falls back to non-destructive merge and preserves already-restored v1 files!
    let root_dc = sandbox.join("DoubleCrashApp");
    let old_dc = beside(&root_dc, "old-999995");
    std::fs::create_dir_all(&root_dc).unwrap();
    std::fs::create_dir_all(&old_dc).unwrap();
    std::fs::write(root_dc.join("v2-junk.dat"), b"partial-v2").unwrap();
    std::fs::write(old_dc.join("app.exe"), b"v1-exe").unwrap();
    std::fs::write(old_dc.join("assets.dat"), b"v1-assets").unwrap();
    std::fs::write(old_dc.join(EVACUATION_COMPLETE_MARKER), b"").unwrap();

    let pin_dc = pin_directory(&root_dc);
    let crash_plan = FaultPlan::default().with_rule(
        FaultSite::Custom(FAULT_WIN_INPLACE_MID_POPULATE.to_owned()),
        FaultAction::Crash(9),
    );
    assert!(!with_fault_plan(crash_plan, || {
        plain::repair_interrupted(&root_dc, "app.exe", None, None)
    }));
    // Marker MUST already be gone before the first file moved out of old_dc!
    assert!(!old_dc.join(EVACUATION_COMPLETE_MARKER).exists());
    assert!(root_dc.join("assets.dat").is_file());
    assert!(old_dc.join("app.exe").is_file() && !root_dc.join("app.exe").is_file());
    assert!(!root_dc.join("v2-junk.dat").exists());

    // Second startup repair merges remaining old_dc into root_dc with zero data loss!
    assert!(plain::repair_interrupted(&root_dc, "app.exe", None, None));
    assert_eq!(std::fs::read(root_dc.join("app.exe")).unwrap(), b"v1-exe");
    assert_eq!(
        std::fs::read(root_dc.join("assets.dat")).unwrap(),
        b"v1-assets"
    );
    assert!(!old_dc.exists());
    drop(pin_dc);

    // 2. Phase-2 restore must NEVER retire/clear a valid, intact unrelated staged bundle!
    let root_u = sandbox.join("UnrelatedStageApp");
    let old_u = beside(&root_u, "old-999994");
    let sha_u = "a".repeat(64);
    let intact_stage = beside(&root_u, &format!("ready-{sha_u}-{}-1", std::process::id()));
    std::fs::create_dir_all(&root_u).unwrap();
    std::fs::create_dir_all(&old_u).unwrap();
    std::fs::create_dir_all(&intact_stage).unwrap();
    std::fs::write(root_u.join("v2-junk.dat"), b"partial-v2").unwrap();
    std::fs::write(old_u.join("app.exe"), b"v1-exe").unwrap();
    std::fs::write(old_u.join(EVACUATION_COMPLETE_MARKER), b"").unwrap();
    std::fs::write(intact_stage.join("app.exe"), b"v3-unrelated-intact").unwrap();

    let store_u = MemoryUpdateStore::default();
    receipt::stage(
        &root_u,
        &intact_stage,
        "app.exe",
        None,
        "3.0.0",
        &sha_u,
        &store_u,
    )
    .expect("stage intact v3");

    let pin_u = pin_directory(&root_u);
    assert!(plain::repair_interrupted(
        &root_u,
        "app.exe",
        None,
        Some(&store_u)
    ));
    assert_eq!(std::fs::read(root_u.join("app.exe")).unwrap(), b"v1-exe");
    assert!(
        intact_stage.join("app.exe").is_file(),
        "intact unrelated staged bundle must be preserved"
    );
    assert!(
        receipt::staged(&store_u).is_some(),
        "intact unrelated staged receipt must be preserved"
    );
    drop(pin_u);

    // 3. Single-exe mid-populate crash (exe STILL present & verifiable in stage, but
    //    `STAGE_DRAINING_MARKER` is present): repair_interrupted MUST retire the partially drained
    //    stage and clear its receipt!
    let root_s = sandbox.join("SingleExeDrainApp");
    let old_s = beside(&root_s, "old-999993");
    let sha_s = "b".repeat(64);
    let drain_stage = beside(&root_s, &format!("ready-{sha_s}-{}-2", std::process::id()));
    std::fs::create_dir_all(root_s.join("i18n")).unwrap();
    std::fs::create_dir_all(drain_stage.join("i18n")).unwrap();
    std::fs::write(root_s.join("app.exe"), b"v1-exe").unwrap();
    std::fs::write(root_s.join("i18n").join("en.txt"), b"v1-en").unwrap();
    std::fs::write(drain_stage.join("app.exe"), b"v2-single-exe").unwrap();
    std::fs::write(drain_stage.join("i18n").join("en.txt"), b"v2-en").unwrap();

    let store_s = MemoryUpdateStore::default();
    receipt::stage(
        &root_s,
        &drain_stage,
        "app.exe",
        None,
        "2.0.0",
        &sha_s,
        &store_s,
    )
    .expect("stage single-exe v2");
    let pin_s = pin_directory(&root_s);
    let crash_s = FaultPlan::default().with_rule(
        FaultSite::Custom(FAULT_WIN_INPLACE_MID_POPULATE.to_owned()),
        FaultAction::Crash(9),
    );
    let _ = with_fault_plan(crash_s, || {
        publish_inplace(&root_s, &drain_stage, &old_s, Some("app.exe"), None)
    })
    .unwrap_err();
    assert!(drain_stage.join("app.exe").is_file());
    assert!(drain_stage.join(rune_update::tx::windows::STAGE_DRAINING_MARKER).is_file());
    assert!(plain::repair_interrupted(
        &root_s,
        "app.exe",
        None,
        Some(&store_s)
    ));
    assert_eq!(std::fs::read(root_s.join("app.exe")).unwrap(), b"v1-exe");
    assert_eq!(
        std::fs::read(root_s.join("i18n").join("en.txt")).unwrap(),
        b"v1-en"
    );
    assert!(
        receipt::staged(&store_s).is_none() && !drain_stage.exists(),
        "draining single-exe stage must be cleared & retired even though exe still verified"
    );
    drop(pin_s);

    std::fs::remove_dir_all(&sandbox).ok();
}