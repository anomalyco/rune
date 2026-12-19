//! Real-OS Windows subprocess torture suite for `rune-update` (Phase C3).
//!
//! 1. Single-`.exe` KTM TxF swap + `WinTxfUnsupported` `Mode::Plain` + `SwapThreeStepPlaceNew` + `repair_interrupted` + `BundleTx`.
//! 2. Thin-launcher (`.exe` + `.dll`) swap (`LoadLibraryW`, `hand_off_staged`, `CrossDeviceExdev`, `install_on_quit`).
//! 3. Live `120 ms` exclusive `share_mode(0)` `ERROR_SHARING_VIOLATION` quick-retry + 128-try exhaustion.
//! 4. Unprivileged NTFS junction refusal + `FILE_ATTRIBUTE_READONLY` clear + live mapped `.exe` guard.
//! 5. Multi-profile live vs dead PID `.ready-*` + dead `helper-<pid>.{exe,dll}` sweep across both prefixes.
//! 6. CJK/Unicode (`upd ü 测试 Ω`) + `WinDisableFileIdInfo` thin-DLL `BundleId` + PE DLL `bundle_version`.
//! 7. `#[ignore]` hardware/Defender tier: Defender hardlink handoff timing, real `WinVerifyTrust` + tamper reject, 200-iter churn.

#![cfg(all(windows, feature = "test-hooks"))]
#![forbid(unsafe_code)]

mod support;

use std::fs::OpenOptions;
use std::os::windows::fs::OpenOptionsExt as _;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rune_core::handoff::READY_DIR_ENV;
use rune_core::time::now;
use rune_update::{
    apply::{WindowsApplyArgs, build_windows_apply_argv},
    fault::{FaultAction, FaultLedger, FaultPlan, FaultSite, with_fault_plan},
    handoff::windows::PublishFailure,
    store::MemoryUpdateStore,
    tx::{BundleTx, TxState, windows::os_has_txf_driver},
    windows::{
        FAULT_CROSS_DEVICE_EXDEV, beside,
        bundle::{self, FAULT_WIN_DISABLE_FILE_ID_INFO},
        default_updates_dir, hand_off_staged,
        plain::{self, FAULT_SWAP_THREE_STEP_PLACE_NEW},
        receipt::{self, ApplyLog},
        supervisor::{
            self, FAULT_WIN_PUBLISH_SHARING_VIOLATION, RENAME_TRIES, SupervisorConfig,
            TEST_UNINSTALL_KEY_ENV,
        },
        sweep,
        txf::{FAULT_WIN_TXF_UNSUPPORTED, Mode},
        verify_publisher_policy_supported,
    },
};

use support::probe_builder::{ProbeSpec, patch_stamp_in_place, stamp_probe_binary};
use support::proc_inspect::{kill_and_reap, wait_child_timeout};

fn probe_bin() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_rune-update-probe"))
}
fn thin_probe_bin() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_rune-update-thin-probe"))
}
fn probe_shim_dll() -> &'static Path {
    Path::new(env!("RUNE_UPDATE_PROBE_SHIM_DLL"))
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

fn stage_probe_dir(root: &Path, tag: &str, exe: &str, ver: &str, mode: &str) -> std::path::PathBuf {
    let dir = beside(root, tag);
    std::fs::create_dir_all(&dir).unwrap();
    stamp_single_mode(&dir.join(exe), "my-app", ver, mode);
    dir
}

fn txf_off_plan(kind: &str) -> FaultPlan {
    FaultPlan::default().with_rule(
        FaultSite::Custom(FAULT_WIN_TXF_UNSUPPORTED.to_owned()),
        FaultAction::Fail(kind.to_owned()),
    )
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

fn quiet_cmd(exe: &Path, args: &[impl AsRef<std::ffi::OsStr>]) -> Command {
    let mut c = Command::new(exe);
    c.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    c
}
fn spawn_quiet(exe: &Path, args: &[&str]) -> Child {
    quiet_cmd(exe, args).spawn().expect("spawn")
}
fn isolated_reg_key(tag: &str) -> String {
    format!(r"Software\RuneUpdateTest\{tag}-{}", std::process::id())
}
fn isolated_cfg(_reg_base: &str) -> SupervisorConfig {
    #[cfg(feature = "win-install")]
    return SupervisorConfig {
        registry_base: Some(_reg_base.to_owned()),
        ..Default::default()
    };
    #[cfg(not(feature = "win-install"))]
    SupervisorConfig::default()
}

fn run_helper_cmd(
    helper: &Path,
    argv: &[std::ffi::OsString],
    cwd: &Path,
    ready_dir: Option<&Path>,
    reg_base: &str,
) {
    let mut cmd = quiet_cmd(helper, argv);
    cmd.current_dir(cwd).env(TEST_UNINSTALL_KEY_ENV, reg_base);
    if let Some(dir) = ready_dir {
        cmd.env(READY_DIR_ENV, dir);
    }
    let mut child = cmd.spawn().expect("spawn helper");
    assert!(
        wait_child_timeout(&mut child, Duration::from_secs(15))
            .unwrap()
            .unwrap()
            .success()
    );
}

fn run_version(exe: &Path) -> String {
    let out = Command::new(exe)
        .arg("--version")
        .output()
        .expect("run --version");
    assert!(out.status.success(), "{} --version failed", exe.display());
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn mk_apply_args(
    wait: u32,
    root: &Path,
    staged: &Path,
    exe: &str,
    version: &str,
    updates: &Path,
    cwd: &Path,
    relaunch: bool,
) -> WindowsApplyArgs {
    WindowsApplyArgs {
        wait,
        root: root.to_path_buf(),
        staged: staged.to_path_buf(),
        exe: exe.to_owned(),
        version: version.to_owned(),
        sha256: "2".repeat(64),
        updates: updates.to_path_buf(),
        cwd: cwd.to_path_buf(),
        relaunch,
        rest: Vec::new(),
    }
}

#[test]
fn windows_single_exe_transacted_and_plain_swap_relaunch() {
    let sandbox = support::unique_sandbox("win-single-tx");
    let root = sandbox.join("MyApp");
    let updates = sandbox.join("updates");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&updates).unwrap();

    let exe_name = "my-app.exe";
    stamp_single_mode(&root.join(exe_name), "my-app", "1.0.0", "happy");
    assert_eq!(run_version(&root.join(exe_name)), "my-app 1.0.0 (dev)");

    // (a) BundleTx direct lock + KTM TxF swap + rollback (or plain-fallback when unsupported).
    let expected_mode = if os_has_txf_driver() { "transacted" } else { "plain-fallback" };
    let tx_stage = stage_probe_dir(&root, "ready-tx-0", exe_name, "1.1.0", "happy");
    let mut tx = BundleTx::new(&root);
    tx.acquire_lock(false).expect("acquire InstallLock");
    assert_eq!(tx.state(), TxState::Locked);
    assert_eq!(tx.swap(&tx_stage).unwrap().strategy, expected_mode);
    assert_eq!(run_version(&root.join(exe_name)), "my-app 1.1.0 (dev)");
    tx.rollback().expect("BundleTx::rollback");
    assert_eq!(tx.state(), TxState::RolledBack);
    assert_eq!(run_version(&root.join(exe_name)), "my-app 1.0.0 (dev)");
    drop(tx);
    std::fs::remove_dir_all(&tx_stage).ok();

    // (b) Full supervisor KTM TxF swap + isolated HKCU DisplayVersion auto-refresh + relaunch.
    let staged_v2 = stage_probe_dir(&root, "ready-v2", exe_name, "2.0.0", "happy");

    let test_reg_base = isolated_reg_key("c3-single");
    let iso_cfg = isolated_cfg(&test_reg_base);
    #[cfg(feature = "win-install")]
    let spec =
        rune_update::win_install::ProductSpec::new("MyApp", "test.myapp.c3", exe_name, "1.0.0");
    #[cfg(feature = "win-install")]
    rune_update::win_install::registry::write_entry_under(&test_reg_base, &spec, &root, 128)
        .expect("seed isolated HKCU entry");

    // Verify default_updates_dir resolves strictly outside <root> (never locking <root>), and
    // hand_off_staged refuses an updates_dir inside <root>.
    let def_upd = default_updates_dir(&root, None);
    let inside_upd = default_updates_dir(&root, Some(&root.join(".updates")));
    assert!(!rune_core::handoff::is_inside_install_dir(&def_upd, &root));
    assert!(!rune_core::handoff::is_inside_install_dir(&inside_upd, &root));
    assert!(
        hand_off_staged(
            &root,
            &staged_v2,
            &root.join(".updates"),
            exe_name,
            None,
            "rune-update-helper-",
            "2.0.0",
            &"2".repeat(64),
            false,
            &[]
        )
        .is_err()
    );
    // Verify fail-closed publisher policy check when `authenticode` feature is compiled out.
    #[cfg(not(feature = "authenticode"))]
    assert!(
        verify_publisher_policy_supported(&rune_update::trust::WindowsPublisherPolicy::AnyOf(
            vec!["Example Publisher".to_owned()]
        ))
        .is_err()
    );
    #[cfg(feature = "authenticode")]
    assert!(
        verify_publisher_policy_supported(&rune_update::trust::WindowsPublisherPolicy::AnyOf(
            vec!["Example Publisher".to_owned()]
        ))
        .is_ok()
    );

    // Leave `cfg.product = None` (with install.json present) to prove production auto-discovery
    // of the registered HKCU entry refreshes `DisplayVersion` without caller injection!
    #[cfg(feature = "win-install")]
    rune_update::win_install::write_receipt(&spec, &root).expect("write install.json");

    let args_v2 = mk_apply_args(
        0, &root, &staged_v2, exe_name, "2.0.0", &updates, &sandbox, true,
    );
    assert_eq!(supervisor::run_apply_args(&args_v2, &iso_cfg), 0);
    assert!(
        !updates
            .join(format!("ready-{}", std::process::id()))
            .exists()
    );
    assert_eq!(run_version(&root.join(exe_name)), "my-app 2.0.0 (dev)");
    assert!(
        std::fs::read_to_string(updates.join("apply.log"))
            .unwrap()
            .contains(&format!("2.0.0 is in place ({expected_mode})"))
    );
    #[cfg(feature = "win-install")]
    assert_eq!(
        rune_update::win_install::registry::read_display_version_under(
            &test_reg_base,
            &spec.app_id
        )
        .as_deref(),
        Some("2.0.0")
    );

    // (c) WinTxfUnsupported -> Mode::Plain swap (relaunch=false updates HKCU to 3.0.0).
    let staged_v3 = stage_probe_dir(&root, "ready-v3", exe_name, "3.0.0", "happy");
    let args_v3 = mk_apply_args(
        0, &root, &staged_v3, exe_name, "3.0.0", &updates, &sandbox, false,
    );
    assert_eq!(
        with_fault_plan(txf_off_plan("enlist"), || {
            supervisor::run_apply_args(&args_v3, &iso_cfg)
        }),
        0
    );
    assert_eq!(run_version(&root.join(exe_name)), "my-app 3.0.0 (dev)");
    assert!(
        std::fs::read_to_string(updates.join("apply.log"))
            .unwrap()
            .contains("3.0.0 is in place (plain-fallback)")
    );

    // (d) SwapThreeStepPlaceNew Fail -> automatic RestoreOld leaves root intact.
    let staged_v4 = stage_probe_dir(&root, "ready-v4", exe_name, "4.0.0", "happy");
    let old_aside = beside(&root, "old-999999");
    let place_site = FaultSite::Custom(FAULT_SWAP_THREE_STEP_PLACE_NEW.to_owned());
    let fail_place =
        txf_off_plan("create").with_rule(place_site.clone(), FaultAction::Fail("place err".into()));
    let (_, status) =
        with_fault_plan(fail_place, || plain::publish(&root, &staged_v4, &old_aside)).unwrap_err();
    assert_eq!(status, PublishFailure::Restored);
    assert_eq!(run_version(&root.join(exe_name)), "my-app 3.0.0 (dev)");

    // (e) SwapThreeStepPlaceNew Crash -> leaves root absent at OldAside -> repair_interrupted restores!
    let crash_place = txf_off_plan("create").with_rule(place_site, FaultAction::Crash(9));
    let (_, status) = with_fault_plan(crash_place, || {
        plain::publish(&root, &staged_v4, &old_aside)
    })
    .unwrap_err();
    assert_eq!(status, PublishFailure::Unrestored);
    assert!(!root.exists() && old_aside.exists());
    let store = MemoryUpdateStore::default();
    assert!(plain::repair_interrupted(
        &root,
        exe_name,
        None,
        Some(&store)
    ));
    assert_eq!(run_version(&root.join(exe_name)), "my-app 3.0.0 (dev)");
    assert!(!old_aside.exists());

    // (f) Post-swap early-crash AND exit-0-without-receipt rollback: retires crashed discard
    // without moving it back to `st`, dual-writes `apply-failed.json`, and keeps HKCU at 3.0.0!
    for (tag, ver, mode) in [
        ("ready-v5-crash", "5.0.0", "crash_before_m"),
        ("ready-v5-no-receipt", "5.1.0", "install_on_quit"),
    ] {
        let st = stage_probe_dir(&root, tag, exe_name, ver, mode);
        let a = mk_apply_args(0, &root, &st, exe_name, ver, &updates, &sandbox, true);
        assert_eq!(supervisor::run_apply_args(&a, &iso_cfg), 1);
        assert!(!st.exists(), "crashed bundle must not loop back into stage");
        assert!(updates.join(receipt::LEGACY_APPLY_FAILED_FILE).is_file());
        assert_eq!(run_version(&root.join(exe_name)), "my-app 3.0.0 (dev)");
        let msg = receipt::take_apply_failure(&updates, "3.0.0", None).expect("apply-error.json");
        assert!(
            msg.contains(ver) && msg.contains("before signaling ready"),
            "got: {msg}"
        );
        assert!(
            !updates
                .join(format!("ready-{}", std::process::id()))
                .exists()
        );
        #[cfg(feature = "win-install")]
        assert_eq!(
            rune_update::win_install::registry::read_display_version_under(
                &test_reg_base,
                &spec.app_id
            )
            .as_deref(),
            Some("3.0.0")
        );
    }

    // (g) PublishFailed preserves `.ready-*` (`retire_stage=false`) and dual-writes apply errors.
    let staged_bad = beside(&root, "ready-v6-keep");
    std::fs::create_dir_all(&staged_bad).unwrap();
    std::fs::write(staged_bad.join("not-the-exe.txt"), b"incomplete").unwrap();
    let args_bad = mk_apply_args(
        0,
        &root,
        &staged_bad,
        exe_name,
        "6.0.0",
        &updates,
        &sandbox,
        false,
    );
    assert_eq!(supervisor::run_apply_args(&args_bad, &iso_cfg), 1);
    assert!(staged_bad.exists(), "PublishFailed must preserve stage");
    assert!(updates.join(receipt::APPLY_ERROR_FILE).is_file());
    assert!(updates.join(receipt::LEGACY_APPLY_FAILED_FILE).is_file());
    #[cfg(feature = "win-install")]
    {
        rune_update::win_install::registry::remove_entry_under(&test_reg_base, &spec.app_id);
        if let Err(e) = rune_core::win_reg::CURRENT_USER.remove_tree(&test_reg_base) {
            assert_eq!(e.code(), 0x8007_0002_u32 as i32, "remove_tree: {e:?}");
        }
    }
    std::fs::remove_dir_all(&sandbox).ok();
}

#[test]
fn windows_thin_launcher_exe_plus_dll_swap_and_helper_dll() {
    let sandbox = support::unique_sandbox("win-thin-dll");
    let (root, updates, ready_dir) = (
        sandbox.join("ThinApp"),
        sandbox.join("updates"),
        sandbox.join("ready"),
    );
    for d in [&updates, &ready_dir] {
        std::fs::create_dir_all(d).unwrap();
    }

    let (exe_name, dll_name) = ("thin-app.exe", "thin-app.dll");
    create_thin_bundle(&root, exe_name, dll_name, "1.0.0");
    assert_eq!(
        run_version(&root.join(exe_name)),
        "rune-thin-probe 1.0.0 (dev)"
    );
    #[cfg(feature = "win-install")]
    {
        assert_eq!(
            rune_update::win_install::read_pe_version(&root.join(exe_name)).as_deref(),
            Some("1.1.0")
        );
        assert_eq!(
            rune_update::win_install::bundle_version(&root, exe_name, Some(dll_name)).as_deref(),
            Some("1.0.0")
        );
    }

    let staged_v2 = beside(&root, "ready-thin-v2");
    create_thin_bundle(&staged_v2, exe_name, dll_name, "2.0.0");

    // Pre-seed stale helper .dll + exercise CrossDeviceExdev copy fallback in hand_off_staged.
    let prefix = "rune-update-helper-";
    let helper_exe = updates.join(format!("{prefix}{}.exe", std::process::id()));
    let helper_dll = helper_exe.with_extension("dll");
    std::fs::write(&helper_dll, b"stale-dll-bytes").unwrap();
    let exdev = FaultPlan::default().with_rule(
        FaultSite::Custom(FAULT_CROSS_DEVICE_EXDEV.to_owned()),
        FaultAction::Fail("EXDEV".to_owned()),
    );
    if let Ok(mut c) = with_fault_plan(exdev, || {
        hand_off_staged(
            &root,
            &staged_v2,
            &updates,
            exe_name,
            Some(dll_name),
            prefix,
            "2.0.0",
            &"2".repeat(64),
            false,
            &[],
        )
    }) {
        kill_and_reap(&mut c);
    }
    assert_eq!(
        std::fs::read(&helper_dll).unwrap(),
        std::fs::read(staged_v2.join(dll_name)).unwrap()
    );

    // Delete helper_dll so `rune-update-thin-probe` proves its own `link_staged_before_load` + `LoadLibraryW` path!
    std::fs::remove_file(&helper_dll).unwrap();
    let mut dummy_parent = spawn_quiet(probe_bin(), &["--grandchild-sleep", "60"]);
    let argv = build_windows_apply_argv(&mk_apply_args(
        dummy_parent.id(),
        &root,
        &staged_v2,
        exe_name,
        "2.0.0",
        &updates,
        &sandbox,
        true,
    ));
    let thin_reg = isolated_reg_key("c3-thin");
    run_helper_cmd(&helper_exe, &argv, &updates, Some(&ready_dir), &thin_reg);
    let _parent_exit = dummy_parent.wait().expect("reap dummy_parent");
    assert!(helper_dll.is_file());
    assert_eq!(
        run_version(&root.join(exe_name)),
        "rune-thin-probe 2.0.0 (dev)"
    );
    // Inherited RUNE_READY_DIR must be ignored; supervisor uses its own `updates\ready-<pid>`.
    assert!(std::fs::read_dir(&ready_dir).unwrap().next().is_none());
    assert!(
        std::fs::read_to_string(updates.join("apply.log"))
            .unwrap()
            .contains("replacement process ready")
    );

    // install_on_quit (relaunch: false): v2.0.0 -> v3.0.0 with zero relaunched child.
    let ready_ioq = sandbox.join("ready-ioq");
    std::fs::create_dir_all(&ready_ioq).unwrap();
    let staged_v3 = beside(&root, "ready-thin-v3");
    create_thin_bundle(&staged_v3, exe_name, dll_name, "3.0.0");
    let argv_ioq = build_windows_apply_argv(&mk_apply_args(
        0, &root, &staged_v3, exe_name, "3.0.0", &updates, &sandbox, false,
    ));
    run_helper_cmd(
        &helper_exe,
        &argv_ioq,
        &updates,
        Some(&ready_ioq),
        &thin_reg,
    );
    assert_eq!(
        run_version(&root.join(exe_name)),
        "rune-thin-probe 3.0.0 (dev)"
    );
    assert!(std::fs::read_dir(&ready_ioq).unwrap().next().is_none());
    std::fs::remove_dir_all(&sandbox).ok();
}

#[test]
fn windows_live_sharing_violation_120ms_hold_quick_retry_succeeds() {
    let sandbox = support::unique_sandbox("win-share-retry");
    let root = sandbox.join("LockApp");
    let staged = beside(&root, "ready-v2");
    let old = beside(&root, "old-live");
    let updates = sandbox.join("updates");
    for d in [&root, &staged, &updates] {
        std::fs::create_dir_all(d).unwrap();
    }
    let held_file = root.join("held.bin");
    std::fs::write(&held_file, b"v1-data").unwrap();
    std::fs::write(staged.join("held.bin"), b"v2-data").unwrap();

    let locked = Arc::new(AtomicBool::new(false));
    let (l2, p2) = (locked.clone(), held_file.clone());
    let holder = std::thread::spawn(move || {
        let _g = OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&p2)
            .unwrap();
        l2.store(true, Ordering::Release);
        std::thread::sleep(Duration::from_millis(120));
    });
    while !locked.load(Ordering::Acquire) {
        std::thread::yield_now();
    }

    let log = ApplyLog::new(&updates);
    let started = now();
    let mode = supervisor::publish_with_retry(&root, &staged, &old, &log)
        .expect("quick retry must succeed");
    let elapsed = now().saturating_duration_since(started);
    holder.join().unwrap();
    assert!(matches!(mode, Mode::Transacted | Mode::Plain));
    assert_eq!(std::fs::read(root.join("held.bin")).unwrap(), b"v2-data");
    assert!(elapsed >= Duration::from_millis(90) && elapsed < Duration::from_secs(3));
    let log_text = std::fs::read_to_string(updates.join("apply.log")).unwrap();
    assert!(
        log_text.contains("swap refused at try 1") && log_text.contains("folders swapped at try")
    );

    // Sub-case: 128-try exhaustion via WinPublishSharingViolation.
    let staged_v3 = beside(&root, "ready-v3");
    let old_v3 = beside(&root, "old-v3");
    std::fs::create_dir_all(&staged_v3).unwrap();
    std::fs::write(staged_v3.join("held.bin"), b"v3-data").unwrap();
    let ledger = updates.join("sharing-ledger.jsonl");
    let exhaust = FaultPlan::default().with_ledger(&ledger).with_rule(
        FaultSite::Custom(FAULT_WIN_PUBLISH_SHARING_VIOLATION.to_owned()),
        FaultAction::Fail("ERROR_SHARING_VIOLATION".to_owned()),
    );
    let (err, status) = with_fault_plan(exhaust, || {
        supervisor::publish_with_retry(&root, &staged_v3, &old_v3, &log)
    })
    .unwrap_err();
    assert_eq!(err.raw_os_error(), Some(32));
    assert_eq!(status, PublishFailure::Unchanged);
    assert_eq!(std::fs::read(root.join("held.bin")).unwrap(), b"v2-data");
    assert_eq!(
        FaultLedger::new(&ledger).read_all().unwrap().len(),
        RENAME_TRIES as usize
    );
    std::fs::remove_dir_all(&sandbox).ok();
}

#[test]
fn windows_reparse_point_junction_refusal_and_readonly_clear() {
    let sandbox = support::unique_sandbox("win-reparse-ro");
    let target_dir = sandbox.join("victim-target");
    std::fs::create_dir_all(&target_dir).unwrap();
    let sentinel = target_dir.join("do-not-delete.txt");
    std::fs::write(&sentinel, b"untouched").unwrap();

    let bundle_junc = sandbox.join("old-with-junc");
    std::fs::create_dir_all(&bundle_junc).unwrap();
    let junction = bundle_junc.join("sub-junction");
    let ok = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&junction)
        .arg(&target_dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("mklink /J");
    assert!(ok.success());
    assert!(
        plain::retire(&bundle_junc, None)
            .unwrap_err()
            .to_string()
            .contains("reparse")
    );
    assert!(
        bundle::remove_file_safe(&junction)
            .unwrap_err()
            .to_string()
            .contains("reparse")
    );
    assert_eq!(std::fs::read(&sentinel).unwrap(), b"untouched");
    assert!(
        Command::new("cmd")
            .args(["/C", "rmdir"])
            .arg(&junction)
            .status()
            .expect("rmdir")
            .success()
    );

    // FILE_ATTRIBUTE_READONLY cleared via FileBasicInfo.
    let ro_bundle = sandbox.join("old-readonly");
    let nested = ro_bundle.join("assets");
    std::fs::create_dir_all(&nested).unwrap();
    let (ro_exe, ro_asset) = (ro_bundle.join("app.exe"), nested.join("data.bin"));
    std::fs::write(&ro_exe, b"exe").unwrap();
    std::fs::write(&ro_asset, b"asset").unwrap();
    for p in [&ro_exe, &ro_asset] {
        let mut perms = std::fs::metadata(p).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(p, perms).unwrap();
    }
    plain::retire(&ro_bundle, Some("app.exe")).expect("retire clears READONLY");
    assert!(!ro_bundle.exists());

    // Live mapped `.exe` guard keeps sibling assets intact until exit.
    let live_bundle = sandbox.join("old-mapped-live");
    std::fs::create_dir_all(&live_bundle).unwrap();
    let (live_exe, sibling) = (
        live_bundle.join("mapped-app.exe"),
        live_bundle.join("important.pak"),
    );
    std::fs::copy(probe_bin(), &live_exe).unwrap();
    std::fs::write(&sibling, b"keep-me-intact").unwrap();
    let mut running = spawn_quiet(&live_exe, &["--grandchild-sleep", "5000"]);
    std::thread::sleep(Duration::from_millis(50));
    assert!(plain::retire(&live_bundle, Some("mapped-app.exe")).is_err());
    assert!(
        sibling.is_file(),
        "mapped-exe guard must leave sibling assets intact"
    );
    kill_and_reap(&mut running);
    plain::retire_retrying(&live_bundle, Some("mapped-app.exe")).expect("retire after exit");
    assert!(!live_bundle.exists());
    std::fs::remove_dir_all(&sandbox).ok();
}

#[test]
fn windows_multi_profile_pid_tagged_ready_and_dead_helper_exe_dll_sweep() {
    let sandbox = support::unique_sandbox("win-sweep");
    let root = sandbox.join("SweepApp");
    let updates = sandbox.join("updates");
    std::fs::create_dir_all(&updates).unwrap();
    let (exe_name, dll_name) = ("sweep-app.exe", "sweep-app.dll");
    create_thin_bundle(&root, exe_name, dll_name, "2.0.0");

    let mut live_child = spawn_quiet(probe_bin(), &["--grandchild-sleep", "10000"]);
    let live_pid = live_child.id();
    let mut exited = spawn_quiet(probe_bin(), &["--version"]);
    let dead_pid = exited.id();
    assert!(exited.wait().expect("reap exited probe").success());
    assert!(bundle::process_gone(dead_pid) && !bundle::process_gone(live_pid));

    let sha = "a".repeat(64);
    let ready_live_old = beside(&root, &format!("ready-{sha}-{live_pid}-1"));
    let ready_dead_old = beside(&root, &format!("ready-{sha}-{dead_pid}-1"));
    let ready_dead_new = beside(&root, &format!("ready-{sha}-{dead_pid}-2"));
    let staging_dead = beside(&root, &format!("staging-{dead_pid}-1"));
    let old_dead = beside(&root, &format!("old-{dead_pid}"));
    let download_dead = updates.join(format!("download-{dead_pid}-1"));
    let ready_dir_dead = updates.join(format!("ready-{dead_pid}"));
    let ready_dir_live = updates.join(format!("ready-{live_pid}"));
    create_thin_bundle(&ready_live_old, exe_name, dll_name, "1.0.0");
    create_thin_bundle(&ready_dead_old, exe_name, dll_name, "1.0.0");
    create_thin_bundle(&ready_dead_new, exe_name, dll_name, "3.0.0");
    for d in [
        &staging_dead,
        &old_dead,
        &download_dead,
        &ready_dir_dead,
        &ready_dir_live,
    ] {
        std::fs::create_dir_all(d).unwrap();
    }

    let oc_dead_exe = updates.join(format!("opencode-update-helper-{dead_pid}.exe"));
    let oc_dead_dll = updates.join(format!("opencode-update-helper-{dead_pid}.dll"));
    let rn_dead_exe = updates.join(format!("RUNE-UPDATE-HELPER-{dead_pid}.EXE"));
    let rn_dead_dll = updates.join(format!("RUNE-UPDATE-HELPER-{dead_pid}.DLL"));
    let live_h_exe = updates.join(format!("opencode-update-helper-{live_pid}.exe"));
    let live_h_dll = updates.join(format!("opencode-update-helper-{live_pid}.dll"));
    for p in [
        &oc_dead_exe,
        &oc_dead_dll,
        &rn_dead_exe,
        &rn_dead_dll,
        &live_h_exe,
        &live_h_dll,
    ] {
        std::fs::write(p, b"helper").unwrap();
    }

    let store = MemoryUpdateStore::default();
    let prefixes = vec!["opencode-update-helper-".to_owned()];
    let run_sweep = || {
        sweep::sweep(
            &root,
            &updates,
            "2.0.0",
            exe_name,
            Some(dll_name),
            &prefixes,
            Some(&store),
            None,
        )
    };
    run_sweep();
    assert!(!oc_dead_exe.exists() && !oc_dead_dll.exists());
    assert!(!rn_dead_exe.exists() && !rn_dead_dll.exists());
    assert!(
        !download_dead.exists()
            && !ready_dir_dead.exists()
            && !staging_dead.exists()
            && !old_dead.exists()
    );
    assert!(ready_dir_live.is_dir() && live_h_exe.is_file() && live_h_dll.is_file());

    // Remove live helper files so `helper_running == false` while `live_pid` still owns `ready_live_old`.
    std::fs::remove_file(&live_h_exe).unwrap();
    std::fs::remove_file(&live_h_dll).unwrap();
    run_sweep();
    assert!(ready_live_old.is_dir() && ready_dead_new.is_dir());
    #[cfg(feature = "win-install")]
    assert!(!ready_dead_old.exists());

    kill_and_reap(&mut live_child);
    run_sweep();
    #[cfg(feature = "win-install")]
    assert!(!ready_live_old.exists());
    assert!(ready_dead_new.is_dir());
    std::fs::remove_dir_all(&sandbox).ok();
}

#[test]
fn windows_cjk_unicode_paths_non_file_id_dll_bundle_id_and_pe_dll_version() {
    let sandbox = support::unique_sandbox("win-unicode");
    let root = sandbox.join("upd ü 测试 Ω").join("App Ω");
    let (exe_name, dll_name) = ("app-unicode.exe", "app-unicode.dll");
    create_thin_bundle(&root, exe_name, dll_name, "2.4.0");
    assert_eq!(
        run_version(&root.join(exe_name)),
        "rune-thin-probe 2.4.0 (dev)"
    );

    let no_fid = FaultPlan::default().with_rule(
        FaultSite::Custom(FAULT_WIN_DISABLE_FILE_ID_INFO.to_owned()),
        FaultAction::Fail("no file_id".to_owned()),
    );
    let id = with_fault_plan(no_fid.clone(), || {
        bundle::identify(&root, exe_name, Some(dll_name)).expect("identify under Unicode")
    });
    assert!(id.file_id.is_none() && id.dll_len.is_some() && id.dll_sha256.is_some());
    assert!(with_fault_plan(no_fid.clone(), || bundle::matches_id(
        &root,
        exe_name,
        Some(dll_name),
        &id
    )));

    let orig = std::fs::read(root.join(dll_name)).unwrap();
    let mut bad = orig.clone();
    *bad.last_mut().unwrap() ^= 0xFF;
    std::fs::write(root.join(dll_name), &bad).unwrap();
    assert!(!with_fault_plan(no_fid, || bundle::matches_id(
        &root,
        exe_name,
        Some(dll_name),
        &id
    )));
    std::fs::write(root.join(dll_name), &orig).unwrap();

    #[cfg(feature = "win-install")]
    {
        use rune_update::win_install::{ProductSpec, bundle_version, has_receipt, write_receipt};
        assert_eq!(
            bundle_version(&root, exe_name, Some(dll_name)).as_deref(),
            Some("2.4.0")
        );
        std::fs::remove_file(root.join(dll_name)).unwrap();
        std::fs::create_dir(root.join(dll_name)).unwrap();
        assert_eq!(bundle_version(&root, exe_name, Some(dll_name)), None);
        std::fs::remove_dir(root.join(dll_name)).unwrap();
        assert_eq!(
            bundle_version(&root, exe_name, Some(dll_name)).as_deref(),
            Some("1.1.0")
        );

        let spec = ProductSpec::new("App Ω", "app.omega.beta", exe_name, "2.4.0-beta.1")
            .with_app_artifact("omega", "desktop")
            .with_channels("beta", "dev");
        write_receipt(&spec, &root).expect("write install.json");
        assert!(has_receipt(&spec, &root));
    }
    std::fs::remove_dir_all(&sandbox).ok();
}

#[test]
#[ignore = "blade hardware tier: live Defender timing, real WinVerifyTrust, and 200-iter handle churn"]
fn blade_defender_authenticode_and_non_txf_volume_stress() {
    let sandbox = support::unique_sandbox("blade-stress");
    let root = sandbox.join("StressApp");
    let updates = sandbox.join("updates");
    std::fs::create_dir_all(&updates).unwrap();

    // 1. Live Defender-scanned folder hardlink handoff timing.
    let (exe_name, dll_name) = ("stress-app.exe", "stress-app.dll");
    create_thin_bundle(&root, exe_name, dll_name, "1.0.0");
    let staged = beside(&root, "ready-stress-v2");
    create_thin_bundle(&staged, exe_name, dll_name, "2.0.0");
    rune_update::windows::flush(&staged);
    rune_update::windows::first_start(&staged.join(exe_name));

    let started = now();
    let helper_exe = updates.join(format!("rune-update-helper-{}.exe", std::process::id()));
    let helper_dll = helper_exe.with_extension("dll");
    std::fs::hard_link(staged.join(exe_name), &helper_exe).unwrap();
    std::fs::hard_link(staged.join(dll_name), &helper_dll).unwrap();
    let argv = build_windows_apply_argv(&mk_apply_args(
        0, &root, &staged, exe_name, "2.0.0", &updates, &sandbox, false,
    ));
    let stress_reg = isolated_reg_key("c3-stress");
    run_helper_cmd(&helper_exe, &argv, &updates, None, &stress_reg);
    let handoff_ms = now().saturating_duration_since(started).as_millis();
    assert_eq!(
        run_version(&root.join(exe_name)),
        "rune-thin-probe 2.0.0 (dev)"
    );
    eprintln!("[blade] thin-launcher hardlink handoff + swap: {handoff_ms} ms");

    // 2. Real WinVerifyTrust + embedded_signer on signed system binary + 1-byte tamper rejection.
    #[cfg(feature = "authenticode")]
    {
        use rune_update::authenticode;
        use rune_update::trust::WindowsPublisherPolicy;
        let pf = std::env::var_os("ProgramFiles").map_or_else(
            || std::path::PathBuf::from(r"C:\Program Files"),
            std::path::PathBuf::from,
        );
        let pf86 = std::env::var_os("ProgramFiles(x86)").map_or_else(
            || std::path::PathBuf::from(r"C:\Program Files (x86)"),
            std::path::PathBuf::from,
        );
        let signed = [
            pf86.join(r"Microsoft\Edge\Application\msedge.exe"),
            pf.join(r"PowerShell\7\pwsh.exe"),
            pf.join(r"Git\cmd\git.exe"),
            pf.join(r"Windows Defender\MpCmdRun.exe"),
        ]
        .into_iter()
        .find(|p| p.is_file() && authenticode::signer(p).is_ok())
        .expect("find signed Windows system binary");
        let cn = authenticode::signer(&signed).unwrap();
        let emb_start = now();
        let embedded = authenticode::embedded_signer(&signed)
            .expect("embedded_signer must return Some(CN) on embedded-signed binary");
        assert_eq!(
            embedded, cn,
            "embedded_signer CN must match WinVerifyTrust signer"
        );
        eprintln!(
            "[blade] WinVerifyTrust signer='{cn}', embedded='{embedded}' ({} us)",
            now().saturating_duration_since(emb_start).as_micros()
        );
        let policy = WindowsPublisherPolicy::AnyOf(vec!["Other".into(), cn.clone()]);
        authenticode::verify_file(&signed, &policy).unwrap();
        assert_eq!(
            authenticode::verify_embedded_signer(&signed, &policy)
                .expect("verify_embedded_signer must accept matching CN")
                .as_deref(),
            Some(cn.as_str())
        );
        assert!(
            authenticode::verify_file(
                &signed,
                &WindowsPublisherPolicy::AnyOf(vec!["Other".into()])
            )
            .is_err()
        );

        let tampered = sandbox.join("tampered-system.exe");
        let mut raw = std::fs::read(&signed).unwrap();
        let mid = raw.len() / 2;
        raw[mid] ^= 0x01;
        std::fs::write(&tampered, &raw).unwrap();
        assert!(authenticode::signer(&tampered).is_err());
        assert!(authenticode::signer(probe_bin()).is_err());
    }

    // 3. 200-iter concurrent handle-churn stress alternating TxF and Mode::Plain.
    let churn_root = sandbox.join("ChurnApp");
    let (churn_stage, churn_old) = (
        beside(&churn_root, "ready-churn"),
        beside(&churn_root, "old-churn"),
    );
    for d in [&churn_root, &churn_stage] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(churn_root.join("ver.txt"), b"0").unwrap();
    std::fs::write(churn_stage.join("ver.txt"), b"1").unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let churners: Vec<_> = (0..2)
        .map(|_| {
            let (s, t) = (stop.clone(), churn_root.join("ver.txt"));
            std::thread::spawn(move || {
                while !s.load(Ordering::Acquire) {
                    if let Err(e) = OpenOptions::new().read(true).share_mode(7).open(&t) {
                        assert!(
                            matches!(e.raw_os_error(), Some(2 | 3 | 5 | 32 | 33 | 6700..=6899)),
                            "churn: {e:?}"
                        );
                    }
                }
            })
        })
        .collect();
    let (log, txf_off) = (ApplyLog::new(&updates), txf_off_plan("enlist"));
    let churn_start = now();
    for iter in 0..200u32 {
        let tag = format!("{}", iter + 1);
        std::fs::write(churn_stage.join("ver.txt"), tag.as_bytes()).unwrap();
        let mode = if iter % 2 == 0 {
            supervisor::publish_with_retry(&churn_root, &churn_stage, &churn_old, &log).unwrap()
        } else {
            with_fault_plan(txf_off.clone(), || {
                supervisor::publish_with_retry(&churn_root, &churn_stage, &churn_old, &log)
            })
            .unwrap()
        };
        if iter % 2 == 1 {
            assert_eq!(mode, Mode::Plain);
        }
        assert_eq!(
            std::fs::read_to_string(churn_root.join("ver.txt")).unwrap(),
            tag
        );
        for try_i in 0..50 {
            match std::fs::rename(&churn_old, &churn_stage) {
                Ok(()) => break,
                Err(_) if try_i < 49 => std::thread::sleep(Duration::from_millis(5)),
                Err(e) => panic!("recycle churn_old -> churn_stage failed: {e}"),
            }
        }
    }
    stop.store(true, Ordering::Release);
    churners.into_iter().for_each(|h| h.join().unwrap());
    eprintln!(
        "[blade] 200-iter alternating TxF/Plain handle-churn swaps: {} ms",
        now().saturating_duration_since(churn_start).as_millis()
    );
    std::fs::remove_dir_all(&sandbox).ok();
}
